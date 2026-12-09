//! DESIGN 6 (original Classic), kept as it was before the layout rework.
//! DESIGN 0: Classic — smooth RPM ribbon, huge italic gear + speed, 2x3 linear gauges.

use std::fmt::Write;

use crate::ui::{
    draw_gear, draw_ribbon_bezel, draw_value_unit_centered, gear_fg_color, make_alpha_lut, tile,
    update_rpm_ribbon, update_tiles, DashFonts, FbState, Frame, StackStr, Theme, TileKind,
    TileRect,
};

const CLASSIC_TILES: [TileRect; 6] = [
    tile(16, 100, 230, 100, TileKind::AduLinear),
    tile(16, 206, 230, 100, TileKind::AduLinear),
    tile(16, 312, 230, 100, TileKind::AduLinear),
    tile(554, 100, 230, 100, TileKind::AduLinear),
    tile(554, 206, 230, 100, TileKind::AduLinear),
    tile(554, 312, 230, 100, TileKind::AduLinear),
];

#[inline(never)]
pub(crate) fn render_frame(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    st: &mut FbState,
    full: bool,
    f: &Frame,
    cursor: &mut usize,
) {
    if full {
        draw_ribbon_bezel(fb, fonts, th);
    }
    update_rpm_ribbon(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 270, 96, 260, 186);
        draw_gear(
            fb,
            &fonts.gear,
            400,
            268,
            f.gear,
            gear_fg_color(f.gear, f.cfg, f.shift_active),
            th.bg,
            29,
        );
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if full || st.disp_speed != f.disp_speed {
        fonts.bg.fill(fb, 250, 284, 300, 88);
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        draw_value_unit_centered(
            fb,
            &fonts.speed,
            &fonts.label,
            400,
            366,
            buf.as_str(),
            "km/h",
            &make_alpha_lut(th.bg, th.text),
            &make_alpha_lut(th.bg, th.dim),
        );
        st.disp_speed = f.disp_speed;
    }

    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 250, 374, 300, 38);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let col = if f.shift_active { th.warn } else { th.text };
        draw_value_unit_centered(
            fb,
            &fonts.num_md,
            &fonts.small,
            400,
            406,
            buf.as_str(),
            "RPM",
            &make_alpha_lut(th.bg, col),
            &make_alpha_lut(th.bg, th.dim),
        );
        st.disp_rpm = f.disp_rpm;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &CLASSIC_TILES, cursor);
}
