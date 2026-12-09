//! GT911 capacitive touch (I2C0, shared with the CH422G expander) and the on-screen
//! brightness slider.
//!
//! Gesture: put a finger on the top edge of the screen and pull down -> a panel with a
//! brightness slider slides in. Drag the knob (or tap the track) to change the backlight live.
//! The panel closes after a swipe up, a tap below it, or 5 s without touch; the new brightness
//! is then saved to NVS like a change from the phone app (`api::apply_config_value`).
//!
//! The touch thread runs on Core 0 at low priority and only publishes two atomics
//! ([`OVERLAY_OPEN`], [`OVERLAY_PCT`]); the Core 1 UI loop draws the panel from them.

use crate::api;
use crate::board::{set_backlight_pct, LCD_HEIGHT, LCD_WIDTH, PIN_TP_INT};
use crate::can::now_ms;
use crate::odometer::StorageManager;
use crate::state::DashState;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_sys as sys;
use log::{info, warn};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Brightness panel is visible.
pub static OVERLAY_OPEN: AtomicBool = AtomicBool::new(false);
/// Brightness shown on the panel (5..=100 %).
pub static OVERLAY_PCT: AtomicU8 = AtomicU8::new(85);

// ---- Panel geometry (shared with the renderer in ui.rs) ----
pub const PANEL_H: usize = 150;
pub const TRACK_X0: i32 = 130;
pub const TRACK_X1: i32 = 670;
pub const TRACK_Y: i32 = 98;
pub const TRACK_H: i32 = 14;

/// Finger must start this close to the top edge to open the panel.
const OPEN_START_MAX_Y: i32 = 90;
/// ...and travel at least this far down.
const OPEN_PULL_PX: i32 = 60;
/// Swipe up this far inside the panel to close it.
const CLOSE_PULL_PX: i32 = 50;
const AUTO_CLOSE_MS: u32 = 5000;
const POLL_MS: u64 = 20;
/// No new report for this long while "pressed" = finger lifted.
const RELEASE_TIMEOUT_MS: u32 = 120;

const I2C_PORT: sys::i2c_port_t = 0;
const GT911_ADDRS: [u8; 2] = [0x5D, 0x14];
const REG_PRODUCT_ID: u16 = 0x8140;
const REG_STATUS: u16 = 0x814E;
const REG_POINT1: u16 = 0x8150;

struct Gt911 {
    addr: u8,
}

impl Gt911 {
    fn read(&self, reg: u16, buf: &mut [u8]) -> bool {
        let r = reg.to_be_bytes();
        unsafe {
            sys::i2c_master_write_read_device(
                I2C_PORT,
                self.addr,
                r.as_ptr(),
                2,
                buf.as_mut_ptr(),
                buf.len(),
                20,
            ) == sys::ESP_OK
        }
    }

    fn write_u8(&self, reg: u16, v: u8) -> bool {
        let r = reg.to_be_bytes();
        let b = [r[0], r[1], v];
        unsafe { sys::i2c_master_write_to_device(I2C_PORT, self.addr, b.as_ptr(), b.len(), 20) == sys::ESP_OK }
    }

    fn probe() -> Option<Self> {
        for addr in GT911_ADDRS {
            let dev = Gt911 { addr };
            let mut id = [0u8; 4];
            if dev.read(REG_PRODUCT_ID, &mut id) {
                info!(
                    "Touch: GT911 at 0x{:02X}, product id '{}'",
                    addr,
                    core::str::from_utf8(&id).unwrap_or("?").trim_end_matches('\0')
                );
                return Some(dev);
            }
        }
        None
    }

    /// `Some(Some((x, y)))` = finger down, `Some(None)` = report with no finger,
    /// `None` = no new report since the last read.
    fn poll(&self) -> Option<Option<(i32, i32)>> {
        let mut st = [0u8; 1];
        if !self.read(REG_STATUS, &mut st) || st[0] & 0x80 == 0 {
            return None;
        }
        let n = st[0] & 0x0F;
        let mut res = None;
        if n > 0 && n <= 5 {
            let mut p = [0u8; 4];
            if self.read(REG_POINT1, &mut p) {
                let x = u16::from_le_bytes([p[0], p[1]]) as i32;
                let y = u16::from_le_bytes([p[2], p[3]]) as i32;
                res = Some((x.clamp(0, LCD_WIDTH as i32 - 1), y.clamp(0, LCD_HEIGHT as i32 - 1)));
            }
        }
        let _ = self.write_u8(REG_STATUS, 0);
        Some(res)
    }
}

/// Maps a finger x position on the track to 5..=100 %.
pub fn x_to_pct(x: i32) -> u8 {
    let t = (x - TRACK_X0) as f32 / (TRACK_X1 - TRACK_X0) as f32;
    (5.0 + t.clamp(0.0, 1.0) * 95.0).round() as u8
}

/// Knob x position for a brightness value.
pub fn pct_to_x(pct: u8) -> i32 {
    let t = (pct.clamp(5, 100) as f32 - 5.0) / 95.0;
    TRACK_X0 + (t * (TRACK_X1 - TRACK_X0) as f32).round() as i32
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    /// Finger went down near the top edge while the panel was closed.
    Opening { y0: i32 },
    /// Finger is on the slider.
    Slider,
    /// Finger went down elsewhere on the open panel.
    Panel { y0: i32 },
    /// Finger is busy with something we ignore until it lifts.
    Ignore,
}

pub fn start_touch(state: Arc<DashState>, storage: Arc<StorageManager>) {
    let _ = ThreadSpawnConfiguration {
        name: Some(b"touch_core0\0"),
        stack_size: 6144,
        priority: 5,
        pin_to_core: Some(Core::Core0),
        ..Default::default()
    }
    .set();

    let spawned = std::thread::Builder::new()
        .name("touch_core0".into())
        .stack_size(6144)
        .spawn(move || run(state, storage));
    if let Err(e) = spawned {
        warn!("Touch: failed to start thread: {:?}", e);
    }
}

fn run(state: Arc<DashState>, storage: Arc<StorageManager>) {
    // TP_INT was driven low during reset to pick address 0x5D; release it so GT911 can drive it.
    unsafe {
        sys::gpio_set_direction(PIN_TP_INT, sys::gpio_mode_t_GPIO_MODE_INPUT);
    }
    std::thread::sleep(Duration::from_millis(100));

    let dev = {
        let mut found = None;
        for _ in 0..5 {
            found = Gt911::probe();
            if found.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        match found {
            Some(d) => d,
            None => {
                warn!("Touch: GT911 not found on I2C (0x5D / 0x14) - brightness slider disabled");
                return;
            }
        }
    };

    let mut pressed = false;
    let mut last_report_ms = 0u32;
    let mut last_activity_ms = 0u32;
    let mut drag = Drag::None;
    let mut saved_pct: u8 = state.config.read().unwrap().brightness_pct;

    loop {
        std::thread::sleep(Duration::from_millis(POLL_MS));
        let now = now_ms();

        let point = match dev.poll() {
            Some(p) => {
                last_report_ms = now;
                p
            }
            None if pressed && now.wrapping_sub(last_report_ms) > RELEASE_TIMEOUT_MS => None,
            None => {
                // No news: keep the current state; only check auto-close.
                if OVERLAY_OPEN.load(Ordering::Relaxed)
                    && !pressed
                    && now.wrapping_sub(last_activity_ms) > AUTO_CLOSE_MS
                {
                    close(&state, &storage, &mut saved_pct);
                }
                continue;
            }
        };

        let open = OVERLAY_OPEN.load(Ordering::Relaxed);
        match point {
            Some((x, y)) => {
                last_activity_ms = now;
                if !pressed {
                    // Finger down
                    pressed = true;
                    drag = if !open {
                        if y <= OPEN_START_MAX_Y { Drag::Opening { y0: y } } else { Drag::Ignore }
                    } else if (y as usize) < PANEL_H {
                        if (y - (TRACK_Y + TRACK_H / 2)).abs() <= 45 && x >= TRACK_X0 - 40 && x <= TRACK_X1 + 40 {
                            Drag::Slider
                        } else {
                            Drag::Panel { y0: y }
                        }
                    } else {
                        // Tap below the panel closes it
                        close(&state, &storage, &mut saved_pct);
                        Drag::Ignore
                    };
                }
                match drag {
                    Drag::Opening { y0 } if y - y0 >= OPEN_PULL_PX => {
                        saved_pct = state.config.read().unwrap().brightness_pct;
                        OVERLAY_PCT.store(saved_pct, Ordering::Relaxed);
                        OVERLAY_OPEN.store(true, Ordering::Release);
                        drag = Drag::Ignore;
                    }
                    Drag::Slider => {
                        let pct = x_to_pct(x);
                        if pct != OVERLAY_PCT.load(Ordering::Relaxed) {
                            OVERLAY_PCT.store(pct, Ordering::Relaxed);
                            set_backlight_pct(pct);
                        }
                    }
                    Drag::Panel { y0 } if y0 - y >= CLOSE_PULL_PX => {
                        close(&state, &storage, &mut saved_pct);
                        drag = Drag::Ignore;
                    }
                    _ => {}
                }
            }
            None => {
                pressed = false;
                drag = Drag::None;
            }
        }
    }
}

/// Hides the panel and persists the brightness if it changed.
fn close(state: &DashState, storage: &StorageManager, saved_pct: &mut u8) {
    OVERLAY_OPEN.store(false, Ordering::Release);
    let pct = OVERLAY_PCT.load(Ordering::Relaxed);
    if pct == *saved_pct {
        return;
    }
    let mut cfg = state.config.read().unwrap().clone();
    cfg.brightness_pct = pct;
    match api::apply_config_value(state, storage, cfg) {
        Ok(()) => {
            *saved_pct = pct;
            info!("Touch: brightness set to {}%", pct);
        }
        Err(e) => warn!("Touch: saving brightness failed: {}", e.code()),
    }
}
