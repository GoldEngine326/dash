//! CAN Bus (TWAI) task with dynamic parameter mapping (500 kbps on GPIO19 RX / GPIO20 TX).
//!
//! Default frame mapping (rusEFI Verbose CAN Broadcast relative to Base ID `0x200`):
//! - `Base + 1` (`0x201`): `RPM` (bytes 0..1 LE), `VSS` (byte 6)
//! - `Base + 3` (`0x203`): `MAP` / `Boost` (bytes 0..1 LE), `CLT` (byte 2), `IAT` (byte 3), `Fuel Level` (byte 7)
//! - `Base + 4` (`0x204`): `Oil Pressure` (bytes 2..3 LE), `Oil Temp` (byte 4), `VBAT` (bytes 6..7 LE)
//! - `Base + 7` (`0x207`): `AFR` (bytes 0..1 LE), `Fuel Pressure` (bytes 4..5 LE)
//! - `Base + 9` (`0x209`): 8 channels of `EGT` (`EGT1..EGT8`, `u8` each scaled by 5 °C)
//!
//! All CAN IDs, bit offsets, endianness, scaling factors, offsets, and custom parameters
//! can be reconfigured at runtime from the Web UI and persisted in NVS.

use crate::board::{PIN_CAN_RX, PIN_CAN_TX};
use crate::state::{CanParamDef, DashConfig, DashState};
use esp_idf_sys as sys;
use log::{info, warn};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const DASH_ALIVE_EXT_ID: u32 = 0x77000F;
const DASH_ALIVE_HEADER: u8 = 0x66;

#[inline]
pub fn now_us() -> u64 {
    unsafe { sys::esp_timer_get_time() as u64 }
}

#[inline]
pub fn now_ms() -> u32 {
    (now_us() / 1000) as u32
}

pub fn run_can_task(state: Arc<DashState>) {
    let can_up = unsafe { init_twai_500k() };
    if can_up {
        info!("TWAI (CAN) started at 500 kbps on RX=GPIO19, TX=GPIO20");
    } else {
        warn!("TWAI init failed or bus disconnected; running with simulator support");
    }

    let mut heartbeat_counter: u8 = 0;
    let mut last_heartbeat_ms: u32 = 0;

    let mut cached_cfg: DashConfig = state.config.read().unwrap().clone();
    let mut cached_gen = state.config_generation.load(Ordering::Relaxed);
    let mut prev_calc_gear: i8 = 0;
    let mut mismatch_since_ms: u32 = 0;

    loop {
        let now = now_ms();
        let cur_gen = state.config_generation.load(Ordering::Relaxed);
        if cur_gen != cached_gen {
            cached_gen = cur_gen;
            cached_cfg = state.config.read().unwrap().clone();
        }
        let demo_mode = cached_cfg.demo_mode;

        if can_up {
            // Drain incoming CAN frames (both 11-bit standard and 29-bit extended)
            unsafe {
                let mut msg: sys::twai_message_t = core::mem::zeroed();
                while sys::twai_receive(&mut msg, 0) == sys::ESP_OK {
                    let is_ext = msg.__bindgen_anon_1.__bindgen_anon_1.extd() != 0;
                    let mut frame_matched = decode_can_frame(
                        &state,
                        &cached_cfg.params,
                        msg.identifier,
                        is_ext,
                        &msg.data,
                        msg.data_length_code,
                        now,
                    );
                    if !is_ext
                        && (cached_cfg.gear_mode == "emu" || cached_cfg.gear_mode == "auto")
                        && msg.identifier == (cached_cfg.emu_base_id as u32) + 4
                        && msg.data_length_code >= 1
                    {
                        let gear_i8 = (msg.data[0] as i8).clamp(-1, 8);
                        state.set_emu_gear(gear_i8, now);
                        if cached_cfg.gear_mode == "emu" {
                            frame_matched = true;
                        }
                    }
                    if frame_matched {
                        state.last_can_rx_ms.store(now, Ordering::Relaxed);
                        state.can_online.store(true, Ordering::Relaxed);
                    }
                }
            }

            // Periodic rusEFI DASH_ALIVE heartbeat (every 500 ms when not in demo mode)
            if !demo_mode && now.wrapping_sub(last_heartbeat_ms) >= 500 {
                last_heartbeat_ms = now;
                send_dash_alive(heartbeat_counter);
                heartbeat_counter = heartbeat_counter.wrapping_add(1);
            }
        }

        // Check CAN timeout (2000 ms)
        let last_rx = state.last_can_rx_ms.load(Ordering::Relaxed);
        if last_rx == 0 || now.wrapping_sub(last_rx) > 2000 {
            state.can_online.store(false, Ordering::Relaxed);
        }

        // Run telemetry generator when demo_mode is active and no live CAN frames are overriding
        if demo_mode && !state.can_online.load(Ordering::Relaxed) {
            step_demo_simulator(&state, &cached_cfg, now_us());
        }

        // Resolve active gear (Auto / CAN / EMU / Calculated from RPM, Speed & ratios)
        state.update_active_gear(&cached_cfg, now, &mut prev_calc_gear, &mut mismatch_since_ms);

        // 250 Hz CAN drain & microsecond-smooth simulator step (over 5x panel VSYNC rate)
        std::thread::sleep(Duration::from_millis(4));
    }
}

pub fn decode_can_frame(
    state: &DashState,
    params: &[CanParamDef],
    id: u32,
    is_ext: bool,
    data: &[u8; 8],
    dlc: u8,
    now_ms: u32,
) -> bool {
    let mut matched = false;
    for (idx, param) in params.iter().enumerate() {
        if param.can_id != id || param.ext != is_ext {
            continue;
        }
        let Some(mut val) = param.extract(data, dlc) else {
            continue;
        };

        // Preserve 8-channel rusEFI EGT maximum scan for default 0x209 EGT layout
        if param.id == "egt"
            && !is_ext
            && param.start_bit == 0
            && param.bit_len == 8
            && (param.factor - 5.0).abs() < 1e-3
            && param.offset.abs() < 1e-3
        {
            let mut max_egt_c = if val < 1300.0 { val } else { 0.0 };
            for &b in data.iter().take((dlc as usize).min(8)) {
                let egt_c = (b as f32) * 5.0;
                if egt_c > max_egt_c && egt_c < 1300.0 {
                    max_egt_c = egt_c;
                }
            }
            if max_egt_c > 0.0 {
                val = max_egt_c;
            } else {
                continue;
            }
        }

        state.set_param_value(idx, &param.id, val);
        if param.id == "gear" {
            state.set_can_gear_stamp(now_ms);
        }
        matched = true;
    }
    matched
}

fn step_demo_simulator(state: &DashState, cfg: &DashConfig, now_us: u64) {
    let t = now_us as f64 * 1e-6;
    let cycle = ((t * 0.35).sin() * 0.5 + 0.5) as f32;
    let speed_kph = (cycle * 208.0 - 4.0).max(0.0);

    let gear_count = cfg.gear_count.clamp(4, 6) as i8;
    let demo_gear: i8 = if speed_kph < 1.5 {
        0
    } else if speed_kph < 48.0 {
        1
    } else if speed_kph < 86.0 {
        2
    } else if speed_kph < 126.0 {
        3
    } else if speed_kph < 166.0 {
        4
    } else if speed_kph < 192.0 || gear_count < 6 {
        5.min(gear_count)
    } else {
        6.min(gear_count)
    };

    let rpm = if demo_gear == 0 {
        920.0 + ((t * 2.5).sin() as f32) * 35.0
    } else {
        let ratio = cfg.gear_ratios[(demo_gear - 1) as usize].max(0.3);
        let calc_rpm = (speed_kph * cfg.final_drive * ratio) / (cfg.tire_circ_m * 0.06);
        calc_rpm.clamp(950.0, (cfg.rpm_max as f32) * 0.96)
    };

    let load = (rpm / (cfg.rpm_max.max(1000) as f32)).clamp(0.0, 1.0);
    let map_kpa = 45.0 + load * 145.0;
    let egt_wave = ((t * 0.25).sin() * 0.5 + 0.5) as f32;
    let egt_c = 480.0 + egt_wave * 415.0;

    for (idx, param) in cfg.params.iter().enumerate() {
        let val = match param.id.as_str() {
            "rpm" => rpm,
            "speed" => speed_kph,
            "gear" => demo_gear as f32,
            "egt" => egt_c,
            // Per-cylinder EGT: same wave, each cylinder a little hotter / colder
            id if crate::state::egt_channel_index(id).is_some() => {
                let ch = crate::state::egt_channel_index(id).unwrap_or(0) as f32;
                egt_c - 30.0 + ch * 9.0 + ((t * 0.9 + ch as f64).sin() as f32) * 6.0
            }
            "coolant" => 89.0 + ((t * 0.05).sin() as f32) * 3.0,
            "iat" => 34.0 + load * 12.0,
            "map" => map_kpa,
            "boost" => map_kpa - 101.3,
            "oil_press" => 180.0 + load * 320.0,
            "oil_temp" => 95.0 + ((t * 0.04).cos() as f32) * 4.0,
            "vbat" => 14.2,
            "afr" => 14.7 - load * 2.4,
            "fuel_press" => 300.0 + load * 120.0,
            "fuel_level" => 75.0,
            _ => {
                let phase = ((t * 0.35 + (idx as f64) * 0.7).sin() * 0.5 + 0.5) as f32;
                let raw_span = if param.bit_len <= 8 { 100.0 } else { 1000.0 };
                (phase * raw_span) * param.factor + param.offset
            }
        };
        state.set_param_value(idx, &param.id, val);
    }
}

unsafe fn init_twai_500k() -> bool {
    let g_config = sys::twai_general_config_t {
        mode: sys::twai_mode_t_TWAI_MODE_NORMAL,
        tx_io: PIN_CAN_TX,
        rx_io: PIN_CAN_RX,
        clkout_io: sys::gpio_num_t_GPIO_NUM_NC,
        bus_off_io: sys::gpio_num_t_GPIO_NUM_NC,
        tx_queue_len: 8,
        rx_queue_len: 64,
        alerts_enabled: sys::TWAI_ALERT_NONE,
        clkout_divider: 0,
        intr_flags: sys::ESP_INTR_FLAG_LEVEL1 as i32,
        controller_id: 0,
    };

    let t_config = sys::twai_timing_config_t {
        clk_src: sys::soc_periph_twai_clk_src_t_TWAI_CLK_SRC_DEFAULT,
        quanta_resolution_hz: 0,
        brp: 8,
        tseg_1: 15,
        tseg_2: 4,
        sjw: 3,
        triple_sampling: false,
    };

    let f_config = sys::twai_filter_config_t {
        acceptance_code: 0,
        acceptance_mask: 0xFFFFFFFF,
        single_filter: true,
    };

    if sys::twai_driver_install(&g_config, &t_config, &f_config) != sys::ESP_OK {
        return false;
    }
    sys::twai_start() == sys::ESP_OK
}

fn send_dash_alive(counter: u8) {
    unsafe {
        let mut msg: sys::twai_message_t = core::mem::zeroed();
        msg.identifier = DASH_ALIVE_EXT_ID;
        msg.__bindgen_anon_1.__bindgen_anon_1.set_extd(1);
        msg.data_length_code = 5;
        msg.data[0] = DASH_ALIVE_HEADER;
        msg.data[1] = 0x00;
        msg.data[2] = 0x55;
        msg.data[3] = 0xAA;
        msg.data[4] = counter;
        let _ = sys::twai_transmit(&msg, 2);
    }
}
