//! DESIGN 2: Digital HUD — tall vertical segmented RPM column on the left with a scale,
//! gear / speed / RPM stacked in the middle, 2 x 3 value cards on the right (no bottom band).

use std::fmt::Write;

use crate::ui::{
    draw_gear, draw_value_unit_centered, fill_rect, fill_round_rect, gear_fg_color, lerp_rgb565,
    make_alpha_lut, tile, update_tiles, DashFonts, FbState, Frame, RpmCache, StackStr, Theme,
    TileKind, TileRect,
};

const VB_X: usize = 18;
const VB_W: usize = 56;
const VB_Y0: usize = 14;
const VB_Y1: usize = 466;
const MID_CX: i32 = 248;

const HUD_TILES: [TileRect; 6] = [
    tile(400, 8, 192, 150, TileKind::Value),
    tile(400, 165, 192, 150, TileKind::Value),
    tile(400, 322, 192, 150, TileKind::Value),
    tile(600, 8, 192, 150, TileKind::Value),
    tile(600, 165, 192, 150, TileKind::Value),
    tile(600, 322, 192, 150, TileKind::Value),
];

#[inline]
fn segments(cache: &RpmCache) -> usize {
    ((cache.rpm_max / 250.0).round() as usize).clamp(16, 48)
}

/// Segment `i` (0 = bottom) as `(y, h)`.
#[inline]
fn seg_rect(i: usize, n: usize) -> (usize, usize) {
    let span = (VB_Y1 - VB_Y0) as f32;
    let y1 = VB_Y1 - ((i as f32) * span / n as f32) as usize;
    let y0 = VB_Y1 - (((i + 1) as f32) * span / n as f32) as usize;
    (y0, (y1 - y0).saturating_sub(4).max(2))
}

/// Static decoration: thin divider between the centre stack and the cards.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme) {
    let c = lerp_rgb565(th.bg, th.line, 60);
    fill_rect(buf, 120, 262, 256, 1, c);
}

#[inline(never)]
fn draw_scale(fb: &mut [u16], fonts: &DashFonts, th: &Theme) {
    let cache = &fonts.rpm_cache;
    let span = (VB_Y1 - VB_Y0) as f32;
    let mut buf = StackStr::<8>::new();
    let step = if cache.max_k > 10 { 2 } else { 1 };
    for k in 0..=cache.max_k {
        let y = VB_Y1 - (((k as f32 * 1000.0) / cache.rpm_max) * span) as usize;
        let red = (k as f32 * 1000.0) >= cache.rpm_shift;
        let col = if red { th.warn } else { th.line };
        fill_rect(fb, VB_X + VB_W + 4, y.saturating_sub(1).max(VB_Y0), 8, 2, col);
        if k % step == 0 {
            buf.clear();
            let _ = write!(&mut buf, "{}", k);
            let lut = make_alpha_lut(th.bg, if red { th.warn } else { th.text });
            let by = (y as i32 + 6).clamp(VB_Y0 as i32 + 12, VB_Y1 as i32);
            fonts.small.draw_str_lut(fb, (VB_X + VB_W + 16) as i32, by, buf.as_str(), &lut);
        }
    }
}

#[inline(never)]
fn update_column(fb: &mut [u16], fonts: &DashFonts, th: &Theme, st: &mut FbState, full: bool, smooth_rpm: f32, flash: bool) {
    let cache = &fonts.rpm_cache;
    let n = segments(cache);
    let lit = ((smooth_rpm / cache.rpm_max).clamp(0.0, 1.0) * n as f32).round() as u16;
    if !full && st.seg_lit == lit && st.bar_flash == flash {
        return;
    }
    let (s0, s1) = if full || st.bar_flash != flash || st.seg_lit == u16::MAX {
        (0, n)
    } else {
        (st.seg_lit.min(lit) as usize, (st.seg_lit.max(lit) as usize).min(n))
    };
    let shift_seg = (cache.shift_ratio * n as f32).round() as usize;
    for i in s0..s1 {
        let (y, h) = seg_rect(i, n);
        let on = i < lit as usize;
        let red = i >= shift_seg;
        let col = if !on {
            if red { th.unlit_red } else { th.unlit }
        } else if flash {
            th.warn
        } else if th.rpm_grad {
            th.rpm_col(i as f32 / (n - 1).max(1) as f32)
        } else if red {
            th.warn
        } else {
            th.accent
        };
        // Segments get narrower towards the bottom: a tapering column
        let inset = ((n - 1 - i) * 14 / n.max(1)) as usize;
        fonts.bg.fill(fb, VB_X, y, VB_W, h);
        fill_round_rect(fb, VB_X + inset, y, VB_W - inset, h, 3, col);
    }
    st.seg_lit = lit;
    st.bar_flash = flash;
}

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
        draw_scale(fb, fonts, th);
    }
    update_column(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 140, 20, 220, 236);
        draw_gear(fb, &fonts.gear, MID_CX, 226, f.gear, gear_fg_color(f.gear, f.cfg, f.shift_active), th.bg, 29);
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if full || st.disp_speed != f.disp_speed {
        fonts.bg.fill(fb, 120, 268, 270, 104);
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        draw_value_unit_centered(
            fb,
            &fonts.speed,
            &fonts.label,
            MID_CX,
            356,
            buf.as_str(),
            "km/h",
            &make_alpha_lut(th.bg, th.text),
            &make_alpha_lut(th.bg, th.dim),
        );
        st.disp_speed = f.disp_speed;
    }

    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 120, 384, 270, 60);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let col = if f.shift_active { th.warn } else { th.text };
        draw_value_unit_centered(
            fb,
            &fonts.num,
            &fonts.small,
            MID_CX,
            430,
            buf.as_str(),
            "rpm",
            &make_alpha_lut(th.bg, col),
            &make_alpha_lut(th.bg, th.dim),
        );
        st.disp_rpm = f.disp_rpm;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &HUD_TILES, cursor);
}
