//! DESIGN 10: Classic gauges — two big needle dials (speed left, RPM right) with a 270° sweep,
//! white ticks and numbers, red zone on the RPM dial, digital speed and gear in the bottom gap of
//! each dial, and a centre column of 6 compact readouts.
//!
//! The static dial chrome (faces, ticks, numbers) lives in the backdrop, so a needle is erased by
//! restoring its bounding box from PSRAM. Needles never enter the bottom 90° gap (only their short
//! tail can), so the digital readouts there only need redrawing when an erased box touches them.

use std::fmt::Write;

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::ui::{
    draw_gear, draw_tapered_line_aa, fill_circle, gear_fg_color, lerp_rgb565, make_alpha_lut, tile, update_tiles,
    DashFonts, FbState, Frame, StackStr, Theme, TileKind, TileRect,
};

pub(crate) const CY: i32 = 238;
pub(crate) const SPD_CX: i32 = 174;
pub(crate) const RPM_CX: i32 = 626;
pub(crate) const R: i32 = 168;
/// Sweep: 135° (lower left) clockwise through the top to 45° (lower right), screen angles.
const START_DEG: f32 = 135.0;
const SPAN_DEG: f32 = 270.0;
const SPD_MAX: f32 = 240.0;
const NEEDLE_TIP: f32 = (R - 26) as f32;
const NEEDLE_TAIL: f32 = 24.0;
const HUB_R: i32 = 15;

/// Digital readout boxes in the bottom gap of each dial: (x, y, w, h).
const SPD_BOX: (i32, i32, i32, i32) = (SPD_CX - 46, CY + 56, 92, 74);
const GEAR_BOX: (i32, i32, i32, i32) = (RPM_CX - 44, CY + 40, 88, 106);

const TILES: [TileRect; 6] = [
    tile(352, 14, 96, 62, TileKind::Mini),
    tile(352, 82, 96, 62, TileKind::Mini),
    tile(352, 150, 96, 62, TileKind::Mini),
    tile(352, 218, 96, 62, TileKind::Mini),
    tile(352, 286, 96, 62, TileKind::Mini),
    tile(352, 354, 96, 62, TileKind::Mini),
];

#[inline(never)]
fn deg_at(ratio: f32) -> f32 {
    START_DEG + SPAN_DEG * ratio.clamp(0.0, 1.0)
}

/// Static chrome drawn into the backdrop buffer: faces, rims, ticks, numbers, red zone.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], fonts: &DashFonts, th: &Theme) {
    let rpm_max = fonts.rpm_cache.rpm_max.max(1000.0);
    let rpm_shift = fonts.rpm_cache.rpm_shift;
    dial(buf, fonts, th, SPD_CX, SPD_MAX, 10.0, 20.0, 1.0, None, "");
    dial(buf, fonts, th, RPM_CX, rpm_max, 250.0, 1000.0, 1000.0, Some(rpm_shift), "x1000 1/min");
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dial(
    buf: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    cx: i32,
    max: f32,
    minor: f32,
    label_step: f32,
    label_div: f32,
    red_from: Option<f32>,
    caption: &str,
) {
    let face = lerp_rgb565(th.bg, 0x0000, 110);
    let bezel = lerp_rgb565(th.bg, th.text, 60);
    // bezel ring + face (AA edge comes from the 1 px darker ring)
    fill_circle(buf, cx, CY, R + 6, lerp_rgb565(th.bg, 0x0000, 60));
    fill_circle(buf, cx, CY, R + 4, bezel);
    fill_circle(buf, cx, CY, R, face);
    let face_mid = face;

    let r_out = (R - 6) as f32;
    // red zone band inside the ticks
    if let Some(rf) = red_from {
        let a0 = deg_at(rf / max);
        let a1 = START_DEG + SPAN_DEG;
        let mut a = a0;
        while a < a1 {
            let rad = a.to_radians();
            let (s, c) = rad.sin_cos();
            draw_tapered_line_aa(
                buf,
                cx as f32 + (r_out - 24.0) * c,
                CY as f32 + (r_out - 24.0) * s,
                cx as f32 + (r_out - 14.0) * c,
                CY as f32 + (r_out - 14.0) * s,
                1.6,
                1.6,
                th.warn,
            );
            a += 0.5;
        }
    }

    let n = (max / minor + 1e-3).floor() as usize;
    let per_label = (label_step / minor).round().max(1.0) as usize;
    let half = (per_label / 2).max(1);
    for k in 0..=n {
        let v = k as f32 * minor;
        let (s, c) = deg_at(v / max).to_radians().sin_cos();
        let major = k % per_label == 0;
        let mid = k % half == 0;
        let len = if major { 22.0 } else if mid { 15.0 } else { 9.0 };
        let w = if major { 2.6 } else if mid { 1.6 } else { 1.0 };
        let red = red_from.map(|rf| v >= rf).unwrap_or(false);
        let col = th.text;
        draw_tapered_line_aa(
            buf,
            cx as f32 + (r_out - len) * c,
            CY as f32 + (r_out - len) * s,
            cx as f32 + r_out * c,
            CY as f32 + r_out * s,
            w,
            w,
            col,
        );
        if major {
            let lr = r_out - 40.0;
            let lx = cx + (lr * c).round() as i32;
            let ly = CY + (lr * s).round() as i32 + 8;
            let mut t = StackStr::<8>::new();
            let _ = write!(&mut t, "{}", (v / label_div).round() as i32);
            let lut = make_alpha_lut(face_mid, if red { th.warn } else { th.text });
            fonts.label.draw_str_centered_lut(buf, lx, ly, t.as_str(), &lut);
        }
    }
    let dim = make_alpha_lut(face_mid, th.dim);
    fonts.small.draw_str_centered_lut(buf, cx, CY - 52, caption, &dim);
}

/// Needle bounding box (x, y, w, h) for an angle in degrees, clipped to the screen.
fn needle_box(cx: i32, deg: f32) -> (usize, usize, usize, usize) {
    let (s, c) = deg.to_radians().sin_cos();
    let (tx, ty) = (cx as f32 + NEEDLE_TIP * c, CY as f32 + NEEDLE_TIP * s);
    let (bx, by) = (cx as f32 - NEEDLE_TAIL * c, CY as f32 - NEEDLE_TAIL * s);
    let pad = 6.0;
    let x0 = (tx.min(bx) - pad).max(0.0) as usize;
    let y0 = (ty.min(by) - pad).max(0.0) as usize;
    let x1 = ((tx.max(bx) + pad) as usize).min(LCD_WIDTH);
    let y1 = ((ty.max(by) + pad) as usize).min(LCD_HEIGHT);
    (x0, y0, x1 - x0, y1 - y0)
}

fn overlaps(a: (usize, usize, usize, usize), b: (i32, i32, i32, i32)) -> bool {
    let (ax, ay, aw, ah) = (a.0 as i32, a.1 as i32, a.2 as i32, a.3 as i32);
    ax < b.0 + b.2 && b.0 < ax + aw && ay < b.1 + b.3 && b.1 < ay + ah
}

/// Tapered anti-aliased needle without per-pixel sqrt: perpendicular distance from the cross
/// product scaled by the precomputed 1/length.
#[inline(never)]
fn draw_needle(fb: &mut [u16], cx: i32, deg: f32, col: u16) {
    let (s, c) = deg.to_radians().sin_cos();
    let (x0, y0) = (cx as f32 - NEEDLE_TAIL * c, CY as f32 - NEEDLE_TAIL * s);
    let len = NEEDLE_TIP + NEEDLE_TAIL;
    let (hw0, hw1) = (4.2f32, 1.1f32);
    let (bx, by, bw, bh) = needle_box(cx, deg);
    for py in by..by + bh {
        let row = py * LCD_WIDTH;
        let ry = py as f32 + 0.5 - y0;
        for px in bx..bx + bw {
            let rx = px as f32 + 0.5 - x0;
            let t = rx * c + ry * s; // along the needle
            if t < -1.0 || t > len + 1.0 {
                continue;
            }
            let d = (rx * s - ry * c).abs(); // across
            let hw = hw0 + (hw1 - hw0) * (t / len).clamp(0.0, 1.0);
            let end = if t > len { t - len } else if t < 0.0 { -t } else { 0.0 };
            let cov = (hw + 0.5 - d).min(1.0 - end).clamp(0.0, 1.0);
            if cov > 0.03 {
                let i = row + px;
                fb[i] = if cov >= 0.97 { col } else { lerp_rgb565(fb[i], col, (cov * 255.0) as u8) };
            }
        }
    }
}

fn draw_hub(fb: &mut [u16], th: &Theme, cx: i32) {
    fill_circle(fb, cx, CY, HUB_R, lerp_rgb565(th.bg, th.text, 70));
    fill_circle(fb, cx, CY, HUB_R - 3, lerp_rgb565(th.bg, 0x0000, 140));
}

/// Quantised needle angle for change detection (0.25° steps).
fn q(deg: f32) -> u16 {
    ((deg - START_DEG) * 4.0).round().clamp(0.0, 65000.0) as u16
}

fn deg_of(qv: u16) -> f32 {
    START_DEG + qv as f32 / 4.0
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
    let rpm_max = fonts.rpm_cache.rpm_max.max(1000.0);
    let rpm_q = q(deg_at(f.smooth_rpm / rpm_max));
    let spd_q = q(deg_at(f.smooth_speed / SPD_MAX));
    let flash_changed = st.bar_flash != f.shift_flash;
    let rpm_move = full || flash_changed || st.arc_rpm != rpm_q;
    let spd_move = full || st.arc_spd != spd_q;

    // 1. erase old needles
    let mut spd_dirty = full;
    let mut gear_dirty = full || st.shift_active != f.shift_active || st.disp_gear != f.gear;
    if spd_move && !full && st.arc_spd != u16::MAX {
        let b = needle_box(SPD_CX, deg_of(st.arc_spd));
        fonts.bg.fill(fb, b.0, b.1, b.2, b.3);
        spd_dirty |= overlaps(b, SPD_BOX);
    }
    if rpm_move && !full && st.arc_rpm != u16::MAX {
        let b = needle_box(RPM_CX, deg_of(st.arc_rpm));
        fonts.bg.fill(fb, b.0, b.1, b.2, b.3);
        gear_dirty |= overlaps(b, GEAR_BOX);
    }

    // 2. digital readouts in the dial gaps
    let face = lerp_rgb565(th.bg, 0x0000, 110);
    if spd_dirty || st.disp_speed != f.disp_speed {
        let (x, y, w, h) = SPD_BOX;
        fonts.bg.fill(fb, x as usize, y as usize, w as usize, h as usize);
        let mut buf = StackStr::<16>::new();
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        let bgc = fb[(y as usize + 20) * LCD_WIDTH + x as usize];
        fonts.num.draw_str_centered_lut(fb, SPD_CX, y + 44, buf.as_str(), &make_alpha_lut(bgc, th.text));
        fonts.small.draw_str_centered_lut(fb, SPD_CX, y + 66, "km/h", &make_alpha_lut(bgc, th.dim));
        st.disp_speed = f.disp_speed;
        spd_dirty = true;
    }
    if gear_dirty {
        let (x, y, w, h) = GEAR_BOX;
        fonts.bg.fill(fb, x as usize, y as usize, w as usize, h as usize);
        draw_gear(fb, &fonts.gear_md, RPM_CX, y + 98, f.gear, gear_fg_color(f.gear, f.cfg, f.shift_active), face, 18);
        st.disp_gear = f.gear;
    }

    // 3. new needles + hubs
    if spd_move || spd_dirty {
        draw_needle(fb, SPD_CX, deg_of(spd_q), th.accent);
        draw_hub(fb, th, SPD_CX);
        st.arc_spd = spd_q;
    }
    if rpm_move || gear_dirty {
        let ratio = f.smooth_rpm / rpm_max;
        let col = if f.shift_flash { th.flash } else if th.rpm_grad { th.rpm_col(ratio) } else { th.accent };
        draw_needle(fb, RPM_CX, deg_of(rpm_q), col);
        draw_hub(fb, th, RPM_CX);
        st.arc_rpm = rpm_q;
        st.bar_flash = f.shift_flash;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &TILES, cursor);
}
