//! Vehicle Odometer & NVS Persistence Manager.
//!
//! Features:
//! - Integrates vehicle speed (`VSS` in km/h from CAN or demo) every 100 ms with decimeter (0.1 m) precision.
//! - Protects Flash wear and prevents PSRAM/RGB DMA stalls by writing to NVS only:
//!   1. Every 1.0 km driven (`10_000` dm),
//!   2. When the engine stops (`RPM < 100` for 2 seconds after driving),
//!   3. Immediately when the user manually sets the odometer from the phone web panel.

use crate::can::now_ms;
use crate::state::{DashConfig, DashState};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NVS_NAMESPACE: &str = "uadash_rs";
const KEY_ODOMETER_DM: &str = "odo_dm";
const KEY_CONFIG_JSON: &str = "cfg_json";
const KEY_LAST_LOG_META: &str = "last_log_meta";
const KEY_LAST_LOG_CSV: &str = "last_log_csv";

/// Save threshold: 1.0 km = 10_000 dm
const SAVE_DISTANCE_STEP_DM: u32 = 10_000;
/// Maximum CSV payload backed up into NVS Flash per completed log (4 KB).
/// Boards flashed with `cargo run` use espflash's default partition table with only 24 KB of NVS,
/// which must also hold the config blob (twice while it is rewritten) and the BLE bonds.
const MAX_NVS_LOG_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedLogMeta {
    pub id: u32,
    pub filename: String,
    pub reason: String,
    pub uptime_s: u32,
    pub duration_s_x10: u32,
    pub samples_count: u32,
    pub peak_egt_i32: i32,
    pub peak_rpm_i32: i32,
}

pub struct StorageManager {
    nvs: Mutex<EspNvs<NvsDefault>>,
}

impl StorageManager {
    pub fn init(partition: EspDefaultNvsPartition) -> Self {
        let mut nvs =
            EspNvs::new(partition, NVS_NAMESPACE, true).expect("Failed to open NVS namespace");
        // Last-log backups from older firmware could be up to 12 KB: drop oversized ones so the
        // small default NVS partition keeps room for the settings and BLE bonds.
        if let Ok(Some(len)) = nvs.blob_len(KEY_LAST_LOG_CSV) {
            if len > MAX_NVS_LOG_BYTES + 256 {
                let _ = nvs.remove(KEY_LAST_LOG_META);
                let _ = nvs.remove(KEY_LAST_LOG_CSV);
                info!("Removed oversized last-log backup from NVS ({} bytes)", len);
            }
        }
        Self {
            nvs: Mutex::new(nvs),
        }
    }

    pub fn load_odometer_dm(&self) -> u32 {
        let nvs = self.nvs.lock().unwrap();
        match nvs.get_u32(KEY_ODOMETER_DM) {
            Ok(Some(dm)) => {
                info!("Loaded odometer from NVS: {:.1} km", (dm as f64) / 10_000.0);
                dm
            }
            _ => {
                // Default initial mileage: 125,430.0 km = 1,254,300,000 dm
                1_254_300_000
            }
        }
    }

    pub fn save_odometer_dm(&self, dm: u32) {
        if let Ok(nvs) = self.nvs.lock() {
            if let Err(e) = nvs.set_u32(KEY_ODOMETER_DM, dm) {
                warn!("Failed to write odometer to NVS: {:?}", e);
            } else {
                info!("Saved odometer to NVS: {:.1} km", (dm as f64) / 10_000.0);
            }
        }
    }

    pub fn load_config(&self) -> DashConfig {
        let nvs = self.nvs.lock().unwrap();
        let mut buf = vec![0u8; 16384];
        if let Ok(Some(bytes)) = nvs.get_blob(KEY_CONFIG_JSON, &mut buf) {
            if let Ok(mut cfg) = serde_json::from_slice::<DashConfig>(bytes) {
                cfg.sanitize();
                if cfg.migrate_legacy_theme() {
                    info!("Migrated legacy colour theme to ECUMASTER-style palette");
                }
                info!("Loaded dashboard config from NVS blob ({} bytes)", bytes.len());
                return cfg;
            }
        }
        if let Ok(Some(json_str)) = nvs.get_str(KEY_CONFIG_JSON, &mut buf) {
            if let Ok(mut cfg) = serde_json::from_str::<DashConfig>(json_str) {
                cfg.sanitize();
                cfg.migrate_legacy_theme();
                info!("Loaded legacy dashboard config from NVS string");
                return cfg;
            }
        }
        DashConfig::default()
    }

    pub fn save_config(&self, cfg: &DashConfig) -> bool {
        if let Ok(json_str) = serde_json::to_string(cfg) {
            if let Ok(mut nvs) = self.nvs.lock() {
                if let Err(e) = nvs.set_blob(KEY_CONFIG_JSON, json_str.as_bytes()) {
                    // Most likely NVS is full: the settings matter more than the backed-up last log
                    warn!("Failed to save config blob to NVS: {:?} - dropping the last-log backup and retrying", e);
                    let _ = nvs.remove(KEY_LAST_LOG_META);
                    let _ = nvs.remove(KEY_LAST_LOG_CSV);
                    if let Err(e2) = nvs.set_blob(KEY_CONFIG_JSON, json_str.as_bytes()) {
                        warn!("Failed to save config blob to NVS again: {:?}", e2);
                        return false;
                    }
                    info!("Saved dashboard config to NVS after freeing space ({} bytes)", json_str.len());
                    return true;
                } else {
                    info!("Saved dashboard config to NVS ({} bytes)", json_str.len());
                    return true;
                }
            }
        }
        false
    }

    /// Saves the latest completed log (up to 12 KB: header + latest full CSV lines) into NVS.
    pub fn save_last_log(&self, meta: &PersistedLogMeta, csv_data: &[u8]) {
        let Ok(meta_bytes) = serde_json::to_vec(meta) else {
            return;
        };

        let truncated_buf: Vec<u8>;
        let csv_slice: &[u8] = if csv_data.len() <= MAX_NVS_LOG_BYTES {
            csv_data
        } else if let Some(hdr_end) = csv_data.iter().position(|&b| b == b'\n') {
            let header = &csv_data[..=hdr_end];
            let avail = MAX_NVS_LOG_BYTES.saturating_sub(header.len());
            let tail_min = csv_data.len().saturating_sub(avail).max(hdr_end + 1);
            let aligned_start = csv_data[tail_min..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|p| tail_min + p + 1)
                .unwrap_or(csv_data.len());
            truncated_buf = [header, &csv_data[aligned_start..]].concat();
            &truncated_buf
        } else {
            &csv_data[csv_data.len() - MAX_NVS_LOG_BYTES..]
        };

        if let Ok(mut nvs) = self.nvs.lock() {
            // Erase previous backup first so NVS doesn't need 2x space during update
            let _ = nvs.remove(KEY_LAST_LOG_CSV);
            let _ = nvs.remove(KEY_LAST_LOG_META);
            if let Err(e) = nvs.set_blob(KEY_LAST_LOG_CSV, csv_slice) {
                warn!("Failed to backup last log CSV to NVS: {:?}", e);
                let _ = nvs.remove(KEY_LAST_LOG_CSV);
                return;
            }
            if let Err(e) = nvs.set_blob(KEY_LAST_LOG_META, &meta_bytes) {
                warn!("Failed to backup last log meta to NVS: {:?}", e);
                let _ = nvs.remove(KEY_LAST_LOG_CSV);
                let _ = nvs.remove(KEY_LAST_LOG_META);
                return;
            }
            info!(
                "Backed up last log '{}' ({} bytes) to NVS",
                meta.filename,
                csv_slice.len()
            );
        }
    }

    pub fn load_last_log(&self) -> Option<(PersistedLogMeta, Vec<u8>)> {
        let nvs = self.nvs.lock().ok()?;
        let mut meta_buf = vec![0u8; 512];
        let meta_bytes = nvs.get_blob(KEY_LAST_LOG_META, &mut meta_buf).ok()??;
        let meta = serde_json::from_slice::<PersistedLogMeta>(meta_bytes).ok()?;
        let csv_len = nvs.blob_len(KEY_LAST_LOG_CSV).ok()??;
        if csv_len == 0 || csv_len > MAX_NVS_LOG_BYTES + 512 {
            return None;
        }
        let mut csv_buf = vec![0u8; csv_len];
        let got = nvs.get_blob(KEY_LAST_LOG_CSV, &mut csv_buf).ok()??;
        let data = got.to_vec();
        info!("Restored last log '{}' ({} bytes) from NVS", meta.filename, data.len());
        Some((meta, data))
    }

    pub fn clear_last_log(&self) {
        if let Ok(mut nvs) = self.nvs.lock() {
            let _ = nvs.remove(KEY_LAST_LOG_META);
            let _ = nvs.remove(KEY_LAST_LOG_CSV);
        }
    }
}

pub fn run_odometer_task(state: Arc<DashState>, storage: Arc<StorageManager>) {
    let mut last_tick_ms = now_ms();
    let mut last_saved_dm = state.odometer_dm.load(Ordering::Relaxed);
    let mut engine_was_running = false;
    let mut engine_stopped_since_ms: u32 = 0;
    let mut frac_mm_accum: f64 = 0.0;

    loop {
        std::thread::sleep(Duration::from_millis(100));

        let now = now_ms();
        let dt_ms = now.wrapping_sub(last_tick_ms);
        last_tick_ms = now;

        let speed_kph = state.speed_kph.load();
        let rpm = state.rpm.load();

        // Integrate distance when moving (speed > 0.5 km/h)
        // v [km/h] * dt [ms] / 3.6 = distance in millimeters; 100 mm = 1 dm
        if speed_kph > 0.5 && dt_ms > 0 && dt_ms < 2000 {
            frac_mm_accum += (speed_kph as f64) * (dt_ms as f64) / 3.6;
            let delta_dm = (frac_mm_accum / 100.0) as u32;
            if delta_dm > 0 {
                frac_mm_accum -= (delta_dm as f64) * 100.0;
                state.odometer_dm.fetch_add(delta_dm, Ordering::Relaxed);
                state.trip_dm.fetch_add(delta_dm, Ordering::Relaxed);
            }
        }

        let current_dm = state.odometer_dm.load(Ordering::Relaxed);

        // 1. Immediate save if user manually updated odometer via phone web app
        if state
            .odometer_dirty_force_save
            .swap(false, Ordering::SeqCst)
        {
            storage.save_odometer_dm(current_dm);
            last_saved_dm = current_dm;
            continue;
        }

        // 2. Save every 1.0 km driven
        if current_dm.saturating_sub(last_saved_dm) >= SAVE_DISTANCE_STEP_DM {
            storage.save_odometer_dm(current_dm);
            last_saved_dm = current_dm;
        }

        // 3. Save when engine stops (RPM < 100 for 2000 ms after running)
        if rpm >= 300.0 {
            engine_was_running = true;
            engine_stopped_since_ms = 0;
        } else if engine_was_running {
            if engine_stopped_since_ms == 0 {
                engine_stopped_since_ms = now;
            } else if now.wrapping_sub(engine_stopped_since_ms) >= 2000 {
                if current_dm != last_saved_dm {
                    storage.save_odometer_dm(current_dm);
                    last_saved_dm = current_dm;
                }
                engine_was_running = false;
                engine_stopped_since_ms = 0;
            }
        }
    }
}
