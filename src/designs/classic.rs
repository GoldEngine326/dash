//! DESIGN 0: Classic — smooth RPM ribbon, speed | gear | RPM row, 6 column gauges underneath.

use std::fmt::Write;

use crate::ui::{
    draw_gear, draw_ribbon_bezel, draw_value_unit_centered, gear_fg_color, make_alpha_lut, tile,
    update_rpm_ribbon, update_tiles, DashFonts, FbState, Frame, StackStr, Theme, TileKind,
    TileRect,
};

const CLASSIC_TILES: [TileRect; 6] = [
    tile(8, 258, 124, 154, TileKind::Column),
    tile(140, 258, 124, 154, TileKind::Column),
    tile(272, 258, 124, 154, TileKind::Column),
    tile(404, 258, 124, 154, TileKind::Column),
    tile(536, 258, 124, 154, TileKind::Column),
    tile(668, 258, 124, 154, TileKind::Column),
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
    if full {
        let dim = make_alpha_lut(th.bg, th.dim);
        fonts.small_bold.draw_str_centered_lut(fb, 140, 112, "SPEED", &dim);
        fonts.small_bold.draw_str_centered_lut(fb, 660, 112, "RPM", &dim);
    }
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 290, 84, 220, 170);
        draw_gear(
            fb,
            &fonts.gear,
            400,
            244,
            f.gear,
            gear_fg_color(f.gear, f.cfg, f.shift_active),
            th.bg,
            29,
        );
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if full || st.disp_speed != f.disp_speed {
        fonts.bg.fill(fb, 10, 120, 270, 112);
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        draw_value_unit_centered(
            fb,
            &fonts.speed,
            &fonts.label,
            140,
            214,
            buf.as_str(),
            "km/h",
            &make_alpha_lut(th.bg, th.text),
            &make_alpha_lut(th.bg, th.dim),
        );
        st.disp_speed = f.disp_speed;
    }

    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 520, 120, 270, 112);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let col = if f.shift_active { th.warn } else { th.text };
        fonts.speed.draw_str_centered_lut(fb, 660, 214, buf.as_str(), &make_alpha_lut(th.bg, col));
        st.disp_rpm = f.disp_rpm;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &CLASSIC_TILES, cursor);
}
