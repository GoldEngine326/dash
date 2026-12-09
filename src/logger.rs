//! Automatic Telemetry Parameter Logger (PSRAM 4 MB Ring Storage + Pre/Post-Trigger CSV).
//!
//! Features:
//! - Maintains a rolling pre-trigger buffer of `N` seconds (`log_pre_sec`, 1..=120 s) in PSRAM.
//! - Automatically triggers recording on EGT alarm, Shift-Light RPM, custom parameter thresholds,
//!   or manual trigger from the Web UI.
//! - Captures `N` seconds before the trigger (`PRE`), the entire alarm duration (`ALARM`), and
//!   `N` seconds after the condition clears (`POST`, `log_post_sec`).
//! - Exports standard CSV files containing all configured CAN parameters (builtin + custom)
//!   and enforces a strict 4 MB (`MAX_LOG_STORAGE_BYTES`) storage cap by overwriting the oldest files.

use crate::can::now_ms;
use crate::odometer::{PersistedLogMeta, StorageManager};
use crate::state::{CanParamDef, DashConfig, DashState, TelemetrySnapshot, MAX_PARAMS};
use log::info;
use serde::Serialize;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Maximum total memory retained for saved log files in PSRAM (4 MB).
pub const MAX_LOG_STORAGE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum size of a single log file to protect storage if an alarm stays permanently active (1 MB).
const MAX_SINGLE_LOG_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy)]
struct LogSample {
    timestamp_ms: u32,
    rpm: f32,
    speed_kph: f32,
    egt_c: f32,
    odometer_km: f32,
    egt_alarm: bool,
    param_values: [f32; MAX_PARAMS],
}

impl LogSample {
    fn from_snapshot(ts_ms: u32, snap: &TelemetrySnapshot) -> Self {
        Self {
            timestamp_ms: ts_ms,
            rpm: snap.rpm,
            speed_kph: snap.speed_kph,
            egt_c: snap.egt_max_c,
            odometer_km: snap.odometer_km as f32,
            egt_alarm: snap.egt_alarm,
            param_values: snap.param_values,
        }
    }
}

#[derive(Clone)]
pub struct LogFile {
    pub id: u32,
    pub filename: String,
    pub reason: String,
    pub uptime_s: u32,
    pub duration_s: f32,
    pub samples_count: u32,
    pub peak_egt_c: f32,
    pub peak_rpm: f32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogFileInfo {
    pub id: u32,
    pub filename: String,
    pub reason: String,
    pub uptime_s: u32,
    pub duration_s: f32,
    pub samples_count: u32,
    pub peak_egt_c: f32,
    pub peak_rpm: f32,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoggerStatusSnapshot {
    pub enabled: bool,
    pub state: &'static str,
    pub pre_buffer_samples: usize,
    pub active_samples: u32,
    pub active_bytes: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub files: Vec<LogFileInfo>,
}

struct LogStorage {
    files: VecDeque<LogFile>,
    total_bytes: usize,
    next_id: u32,
    enabled: bool,
    state_str: &'static str,
    pre_buffer_samples: usize,
    active_samples: u32,
    active_bytes: usize,
}

impl Default for LogStorage {
    fn default() -> Self {
        Self {
            files: VecDeque::with_capacity(16),
            total_bytes: 0,
            next_id: 1,
            enabled: true,
            state_str: "idle",
            pre_buffer_samples: 0,
            active_samples: 0,
            active_bytes: 0,
        }
    }
}

pub struct LogManager {
    storage: Mutex<LogStorage>,
    nvs_storage: Arc<StorageManager>,
    pub manual_trigger: AtomicBool,
    pub manual_stop: AtomicBool,
}

impl LogManager {
    pub fn new(nvs_storage: Arc<StorageManager>) -> Self {
        let mut init_storage = LogStorage::default();
        if let Some((meta, data)) = nvs_storage.load_last_log() {
            let size = data.len();
            init_storage.next_id = meta.id.saturating_add(1).max(1);
            init_storage.total_bytes = size;
            init_storage.files.push_back(LogFile {
                id: meta.id,
                filename: meta.filename,
                reason: meta.reason,
                uptime_s: meta.uptime_s,
                duration_s: (meta.duration_s_x10 as f32) / 10.0,
                samples_count: meta.samples_count,
                peak_egt_c: meta.peak_egt_i32 as f32,
                peak_rpm: meta.peak_rpm_i32 as f32,
                data,
            });
        }
        Self {
            storage: Mutex::new(init_storage),
            nvs_storage,
            manual_trigger: AtomicBool::new(false),
            manual_stop: AtomicBool::new(false),
        }
    }

    pub fn latest_file_id(&self) -> u32 {
        self.storage
            .lock()
            .unwrap()
            .files
            .back()
            .map(|f| f.id)
            .unwrap_or(0)
    }

    pub fn allocate_id(&self) -> u32 {
        let mut st = self.storage.lock().unwrap();
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1).max(1);
        id
    }

    pub fn update_runtime_state(
        &self,
        enabled: bool,
        state_str: &'static str,
        pre_buffer_samples: usize,
        active_samples: u32,
        active_bytes: usize,
    ) {
        let mut st = self.storage.lock().unwrap();
        st.enabled = enabled;
        st.state_str = state_str;
        st.pre_buffer_samples = pre_buffer_samples;
        st.active_samples = active_samples;
        st.active_bytes = active_bytes;
    }

    /// Saves a completed log file in 4 MB PSRAM ring storage and backs up a compact copy to NVS.
    pub fn push_log_file(&self, file: LogFile) {
        if file.data.len() > MAX_LOG_STORAGE_BYTES {
            return;
        }
        let meta = PersistedLogMeta {
            id: file.id,
            filename: file.filename.clone(),
            reason: file.reason.clone(),
            uptime_s: file.uptime_s,
            duration_s_x10: (file.duration_s * 10.0).round().max(0.0) as u32,
            samples_count: file.samples_count,
            peak_egt_i32: file.peak_egt_c.round() as i32,
            peak_rpm_i32: file.peak_rpm.round() as i32,
        };
        self.nvs_storage.save_last_log(&meta, &file.data);

        let mut st = self.storage.lock().unwrap();
        while !st.files.is_empty()
            && st.total_bytes.saturating_add(file.data.len()) > MAX_LOG_STORAGE_BYTES
        {
            if let Some(oldest) = st.files.pop_front() {
                st.total_bytes = st.total_bytes.saturating_sub(oldest.data.len());
                info!(
                    "Log storage limit (4 MB): removed oldest log '{}' ({} bytes)",
                    oldest.filename,
                    oldest.data.len()
                );
            }
        }
        st.total_bytes = st.total_bytes.saturating_add(file.data.len());
        info!(
            "Saved log '{}' ({} samples, {} bytes, total {}/{} bytes)",
            file.filename,
            file.samples_count,
            file.data.len(),
            st.total_bytes,
            MAX_LOG_STORAGE_BYTES
        );
        st.files.push_back(file);
    }

    pub fn status_snapshot(&self) -> LoggerStatusSnapshot {
        let st = self.storage.lock().unwrap();
        // Return newest files first for UI convenience
        let files = st
            .files
            .iter()
            .rev()
            .map(|f| LogFileInfo {
                id: f.id,
                filename: f.filename.clone(),
                reason: f.reason.clone(),
                uptime_s: f.uptime_s,
                duration_s: f.duration_s,
                samples_count: f.samples_count,
                peak_egt_c: f.peak_egt_c,
                peak_rpm: f.peak_rpm,
                size_bytes: f.data.len(),
            })
            .collect();

        LoggerStatusSnapshot {
            enabled: st.enabled,
            state: st.state_str,
            pre_buffer_samples: st.pre_buffer_samples,
            active_samples: st.active_samples,
            active_bytes: st.active_bytes,
            used_bytes: st.total_bytes,
            max_bytes: MAX_LOG_STORAGE_BYTES,
            files,
        }
    }

    pub fn get_file_data(&self, id: u32) -> Option<(String, Vec<u8>)> {
        let st = self.storage.lock().unwrap();
        st.files
            .iter()
            .find(|f| f.id == id)
            .map(|f| (f.filename.clone(), f.data.clone()))
    }

    pub fn delete_file(&self, id: u32) -> bool {
        let mut st = self.storage.lock().unwrap();
        if let Some(pos) = st.files.iter().position(|f| f.id == id) {
            if let Some(removed) = st.files.remove(pos) {
                st.total_bytes = st.total_bytes.saturating_sub(removed.data.len());
                return true;
            }
        }
        false
    }

    pub fn clear_all(&self) {
        {
            let mut st = self.storage.lock().unwrap();
            st.files.clear();
            st.total_bytes = 0;
        }
        self.nvs_storage.clear_last_log();
    }
}

struct ActiveRecording {
    id: u32,
    filename: String,
    reason: String,
    params: Vec<CanParamDef>,
    trigger_ms: u32,
    first_sample_ms: u32,
    last_sample_ms: u32,
    post_start_ms: Option<u32>,
    samples_count: u32,
    peak_egt_c: f32,
    peak_rpm: f32,
    csv: Vec<u8>,
}

fn sanitize_csv_col(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            ',' | '\r' | '\n' | '"' => out.push('_'),
            c => out.push(c),
        }
    }
}

fn write_csv_header(csv: &mut Vec<u8>, params: &[CanParamDef]) {
    let _ = write!(
        csv,
        "time_rel_s,phase,rpm,speed_kph,egt_c,odometer_km,egt_alarm"
    );
    let mut col = String::with_capacity(24);
    for p in params {
        col.clear();
        sanitize_csv_col(&p.id, &mut col);
        if !p.unit.trim().is_empty() {
            col.push('[');
            sanitize_csv_col(p.unit.trim(), &mut col);
            col.push(']');
        }
        let _ = write!(csv, ",{}", col);
    }
    let _ = writeln!(csv);
}

fn write_csv_row(
    csv: &mut Vec<u8>,
    sample: &LogSample,
    trigger_ms: u32,
    phase: &str,
    params: &[CanParamDef],
) {
    let rel_s = if sample.timestamp_ms >= trigger_ms && sample.timestamp_ms.wrapping_sub(trigger_ms) < 0x8000_0000 {
        (sample.timestamp_ms.wrapping_sub(trigger_ms) as f64) / 1000.0
    } else {
        -((trigger_ms.wrapping_sub(sample.timestamp_ms) as f64) / 1000.0)
    };

    let _ = write!(
        csv,
        "{:.2},{},{:.0},{:.0},{:.1},{:.2},{}",
        rel_s,
        phase,
        sample.rpm,
        sample.speed_kph,
        sample.egt_c,
        sample.odometer_km,
        if sample.egt_alarm { 1 } else { 0 }
    );

    for (i, p) in params.iter().enumerate() {
        let v = if i < MAX_PARAMS {
            let raw = sample.param_values[i];
            if raw.is_finite() {
                raw
            } else {
                0.0
            }
        } else {
            0.0
        };
        match p.decimals {
            2 => {
                let _ = write!(csv, ",{:.2}", v);
            }
            1 => {
                let _ = write!(csv, ",{:.1}", v);
            }
            _ => {
                let _ = write!(csv, ",{:.0}", v);
            }
        }
    }
    let _ = writeln!(csv);
}

fn evaluate_trigger(cfg: &DashConfig, snap: &TelemetrySnapshot) -> (bool, Option<String>) {
    match cfg.log_trigger_mode.as_str() {
        "egt_or_shift" => {
            if snap.egt_alarm || snap.egt_max_c >= (cfg.egt_alarm_c as f32) {
                (true, Some("Alarm EGT".into()))
            } else if snap.rpm >= (cfg.rpm_shift as f32) {
                (true, Some("Shift-Light RPM".into()))
            } else {
                (false, None)
            }
        }
        "param_above" => {
            if let Some((idx, p)) = cfg
                .params
                .iter()
                .enumerate()
                .find(|(_, p)| p.id == cfg.log_trigger_param)
            {
                if idx < MAX_PARAMS && snap.param_values[idx] >= cfg.log_trigger_threshold {
                    return (
                        true,
                        Some(format!("{} >= {}", p.label, cfg.log_trigger_threshold)),
                    );
                }
            }
            (false, None)
        }
        "param_below" => {
            if let Some((idx, p)) = cfg
                .params
                .iter()
                .enumerate()
                .find(|(_, p)| p.id == cfg.log_trigger_param)
            {
                if idx < MAX_PARAMS && snap.param_values[idx] <= cfg.log_trigger_threshold {
                    return (
                        true,
                        Some(format!("{} <= {}", p.label, cfg.log_trigger_threshold)),
                    );
                }
            }
            (false, None)
        }
        _ => {
            if snap.egt_alarm || snap.egt_max_c >= (cfg.egt_alarm_c as f32) {
                (true, Some("Alarm EGT".into()))
            } else {
                (false, None)
            }
        }
    }
}

fn finalize_recording(rec: ActiveRecording, state: &DashState, logger: &LogManager) {
    let duration_s = (rec.last_sample_ms.wrapping_sub(rec.first_sample_ms) as f32) / 1000.0;
    let file_id = rec.id;
    let file = LogFile {
        id: rec.id,
        filename: rec.filename,
        reason: rec.reason,
        uptime_s: rec.trigger_ms / 1000,
        duration_s: duration_s.max(0.0),
        samples_count: rec.samples_count,
        peak_egt_c: rec.peak_egt_c,
        peak_rpm: rec.peak_rpm,
        data: rec.csv,
    };
    logger.push_log_file(file);
    state.log_recording.store(false, Ordering::Relaxed);
    state.latest_log_id.store(file_id, Ordering::Release);
}

pub fn run_logger_task(state: Arc<DashState>, logger: Arc<LogManager>) {
    let mut cached_cfg: DashConfig = state.config.read().unwrap().clone();
    let mut cached_gen = state.config_generation.load(Ordering::Relaxed);

    let mut pre_buffer: VecDeque<LogSample> = VecDeque::with_capacity(256);
    let mut active: Option<ActiveRecording> = None;

    loop {
        let cur_gen = state.config_generation.load(Ordering::Relaxed);
        if cur_gen != cached_gen {
            cached_gen = cur_gen;
            cached_cfg = state.config.read().unwrap().clone();
        }

        let interval_ms = cached_cfg.log_interval_ms.clamp(50, 1000) as u64;
        std::thread::sleep(Duration::from_millis(interval_ms));

        let now = now_ms();

        if !cached_cfg.log_enabled {
            if let Some(rec) = active.take() {
                finalize_recording(rec, &state, &logger);
            }
            pre_buffer.clear();
            logger.manual_trigger.store(false, Ordering::Relaxed);
            logger.manual_stop.store(false, Ordering::Relaxed);
            state.log_recording.store(false, Ordering::Relaxed);
            logger.update_runtime_state(false, "disabled", 0, 0, 0);
            continue;
        }

        let snap = state.snapshot();
        let sample = LogSample::from_snapshot(now, &snap);
        let (cond_active, cond_reason) = evaluate_trigger(&cached_cfg, &snap);
        let manual_trig = logger.manual_trigger.swap(false, Ordering::SeqCst);
        let manual_stop = logger.manual_stop.swap(false, Ordering::SeqCst);

        if let Some(mut rec) = active.take() {
            if manual_stop {
                finalize_recording(rec, &state, &logger);
                logger.update_runtime_state(true, "idle", pre_buffer.len(), 0, 0);
                continue;
            }

            let phase = if cond_active {
                rec.post_start_ms = None;
                "ALARM"
            } else {
                if rec.post_start_ms.is_none() {
                    rec.post_start_ms = Some(now);
                }
                "POST"
            };

            write_csv_row(&mut rec.csv, &sample, rec.trigger_ms, phase, &rec.params);
            rec.last_sample_ms = now;
            rec.samples_count += 1;
            if sample.egt_c > rec.peak_egt_c {
                rec.peak_egt_c = sample.egt_c;
            }
            if sample.rpm > rec.peak_rpm {
                rec.peak_rpm = sample.rpm;
            }

            let post_elapsed = rec
                .post_start_ms
                .map(|t0| now.wrapping_sub(t0) >= (cached_cfg.log_post_sec as u32) * 1000)
                .unwrap_or(false);

            if post_elapsed || rec.csv.len() >= MAX_SINGLE_LOG_BYTES {
                finalize_recording(rec, &state, &logger);
                logger.update_runtime_state(true, "idle", pre_buffer.len(), 0, 0);
            } else {
                let state_str = if cond_active {
                    "recording_alarm"
                } else {
                    "recording_post"
                };
                state.log_recording.store(true, Ordering::Relaxed);
                logger.update_runtime_state(
                    true,
                    state_str,
                    pre_buffer.len(),
                    rec.samples_count,
                    rec.csv.len(),
                );
                active = Some(rec);
            }
        } else if cond_active || manual_trig {
            let id = logger.allocate_id();
            let filename = format!("udash_log_{:04}.csv", id);
            let reason = if cond_active {
                cond_reason.unwrap_or_else(|| "Alarm".into())
            } else {
                "Ręczny zapis".into()
            };

            let mut csv = Vec::with_capacity(32768);
            let params = cached_cfg.params.clone();
            write_csv_header(&mut csv, &params);

            let first_sample_ms = pre_buffer.front().map(|s| s.timestamp_ms).unwrap_or(now);
            let mut samples_count = 0u32;
            let mut peak_egt_c = sample.egt_c;
            let mut peak_rpm = sample.rpm;

            while let Some(pre) = pre_buffer.pop_front() {
                write_csv_row(&mut csv, &pre, now, "PRE", &params);
                samples_count += 1;
                if pre.egt_c > peak_egt_c {
                    peak_egt_c = pre.egt_c;
                }
                if pre.rpm > peak_rpm {
                    peak_rpm = pre.rpm;
                }
            }

            let first_phase = if cond_active { "ALARM" } else { "MANUAL" };
            write_csv_row(&mut csv, &sample, now, first_phase, &params);
            samples_count += 1;

            let post_start_ms = if cond_active { None } else { Some(now) };
            let state_str = if cond_active {
                "recording_alarm"
            } else {
                "recording_post"
            };
            state.log_recording.store(true, Ordering::Relaxed);
            logger.update_runtime_state(true, state_str, 0, samples_count, csv.len());

            active = Some(ActiveRecording {
                id,
                filename,
                reason,
                params,
                trigger_ms: now,
                first_sample_ms,
                last_sample_ms: now,
                post_start_ms,
                samples_count,
                peak_egt_c,
                peak_rpm,
                csv,
            });
        } else {
            state.log_recording.store(false, Ordering::Relaxed);
            let pre_window_ms = (cached_cfg.log_pre_sec as u32) * 1000;
            pre_buffer.push_back(sample);
            while pre_buffer.len() > 2500
                || pre_buffer
                    .front()
                    .map(|f| now.wrapping_sub(f.timestamp_ms) > pre_window_ms)
                    .unwrap_or(false)
            {
                pre_buffer.pop_front();
            }
            logger.update_runtime_state(true, "idle", pre_buffer.len(), 0, 0);
        }
    }
}
