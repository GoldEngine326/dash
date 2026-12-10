//! Display layout designs for the 800x480 RGB565 dashboard.
//!
//! Each design renders a full dashboard layout using shared primitives, fonts,
//! caches, and widgets from `crate::ui`.

pub mod analog;
pub mod analog_old;
pub mod arc_hud;
pub mod classic_gauges;
pub mod classic;
pub mod classic_old;
pub mod digital_hud;
pub mod digital_lcd;
pub mod digital_hud_old;
pub mod prototype;
pub mod racing_gt;
pub mod racing_gt_old;

use crate::ui::{DashFonts, FbState, Frame, Theme};

/// Total number of registered display designs (`0..DESIGN_COUNT`).
pub const DESIGN_COUNT: u8 = 12;

/// Maximum valid `display_design` index (`DESIGN_COUNT - 1`).
pub const MAX_DESIGN_ID: u8 = DESIGN_COUNT - 1;

/// Classic (`0`) and Analog (`1`) keep the accent ODO / TRIP / CAN band at the bottom;
/// the other layouts use the full height (the EGT alarm banner
/// still overlays the bottom 60 px in every layout).
#[inline]
pub fn has_bottom_band(design: u8) -> bool {
    design <= 1 || design == 6 || design == 7
}

/// First design id of the four original layouts (6 = Classic, 7 = Analog, 8 = Digital HUD,
/// 9 = Racing GT, kept exactly as they were: carbon backdrop, bar-gauge tiles, accent bottom band).
pub const FIRST_ORIGINAL: u8 = 6;
/// Original twin-dial Analog layout (needs the side-by-side `ArcGauge` geometry).
pub const ANALOG_ORIGINAL: u8 = 7;

#[inline]
pub fn is_original(design: u8) -> bool {
    (FIRST_ORIGINAL..=FIRST_ORIGINAL + 3).contains(&design)
}

/// Static chrome that needs fonts (dial numbers), drawn into the backdrop after it is built.
pub(crate) fn decorate_backdrop_text(design: u8, buf: &mut [u16], fonts: &crate::ui::DashFonts, th: &Theme) {
    match design {
        10 => classic_gauges::decorate_backdrop(buf, fonts, th),
        11 => digital_lcd::decorate_backdrop(buf, fonts, th),
        _ => {}
    }
}

/// Applies static layout-specific decorations on top of the carbon-weave backdrop.
pub(crate) fn decorate_backdrop(design: u8, buf: &mut [u16], th: &Theme) {
    match design {
        2 => digital_hud::decorate_backdrop(buf, th),
        3 => racing_gt::decorate_backdrop(buf, th),
        4 => prototype::decorate_backdrop(buf, th),
        5 => arc_hud::decorate_backdrop(buf, th),
        8 => digital_hud_old::decorate_backdrop(buf, th),
        9 => racing_gt_old::decorate_backdrop(buf, th),
        _ => {}
    }
}

/// Renders one frame of the selected display layout into `fb`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_frame(
    design: u8,
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    st: &mut FbState,
    full: bool,
    f: &Frame,
    cursor: &mut usize,
) {
    match design {
        1 => analog::render_frame(fb, fonts, th, st, full, f, cursor),
        2 => digital_hud::render_frame(fb, fonts, th, st, full, f, cursor),
        3 => racing_gt::render_frame(fb, fonts, th, st, full, f, cursor),
        4 => prototype::render_frame(fb, fonts, th, st, full, f, cursor),
        5 => arc_hud::render_frame(fb, fonts, th, st, full, f, cursor),
        6 => classic_old::render_frame(fb, fonts, th, st, full, f, cursor),
        7 => analog_old::render_frame(fb, fonts, th, st, full, f, cursor),
        8 => digital_hud_old::render_frame(fb, fonts, th, st, full, f, cursor),
        9 => racing_gt_old::render_frame(fb, fonts, th, st, full, f, cursor),
        10 => classic_gauges::render_frame(fb, fonts, th, st, full, f, cursor),
        11 => digital_lcd::render_frame(fb, fonts, th, st, full, f, cursor),
        _ => classic::render_frame(fb, fonts, th, st, full, f, cursor),
    }
}
