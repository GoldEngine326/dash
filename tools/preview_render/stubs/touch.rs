use std::sync::atomic::{AtomicBool, AtomicU8};
pub static OVERLAY_OPEN: AtomicBool = AtomicBool::new(false);
pub static OVERLAY_PCT: AtomicU8 = AtomicU8::new(85);
pub const PANEL_H: usize = 150;
pub const TRACK_X0: i32 = 130;
pub const TRACK_X1: i32 = 670;
pub const TRACK_Y: i32 = 98;
pub const TRACK_H: i32 = 14;
pub fn pct_to_x(pct: u8) -> i32 { TRACK_X0 + ((pct as i32 - 5) * (TRACK_X1 - TRACK_X0)) / 95 }
