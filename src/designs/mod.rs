//! Display layout designs for the 800x480 RGB565 dashboard.
//!
//! Each design renders a full dashboard layout using shared primitives, fonts,
//! caches, and widgets from `crate::ui`.

pub mod analog;
pub mod arc_hud;
pub mod classic;
pub mod digital_hud;
pub mod prototype;
pub mod racing_gt;

use crate::ui::{DashFonts, FbState, Frame, Theme};

/// Total number of registered display designs (`0..DESIGN_COUNT`).
pub const DESIGN_COUNT: u8 = 6;

/// Maximum valid `display_design` index (`DESIGN_COUNT - 1`).
pub const MAX_DESIGN_ID: u8 = DESIGN_COUNT - 1;

/// Classic (`0`) and Analog (`1`) keep the accent ODO / TRIP / CAN band at the bottom;
/// the other layouts use the full height (the EGT alarm banner
/// still overlays the bottom 60 px in every layout).
#[inline]
pub fn has_bottom_band(design: u8) -> bool {
    design <= 1
}

/// Applies static layout-specific decorations on top of the carbon-weave backdrop.
pub(crate) fn decorate_backdrop(design: u8, buf: &mut [u16], th: &Theme) {
    match design {
        2 => digital_hud::decorate_backdrop(buf, th),
        3 => racing_gt::decorate_backdrop(buf, th),
        4 => prototype::decorate_backdrop(buf, th),
        5 => arc_hud::decorate_backdrop(buf, th),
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
        _ => classic::render_frame(fb, fonts, th, st, full, f, cursor),
    }
}
