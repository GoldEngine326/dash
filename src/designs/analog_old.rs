//! DESIGN 7 (original Analog), kept as it was before the layout rework.
//! DESIGN 1: Analog — twin segmented arc gauges (RPM with gear inside, speed), 2 + 4 tiles.

use std::fmt::Write;

use crate::board::LCD_WIDTH;
use crate::ui::{
    draw_arc_ring, draw_gear, draw_tapered_line_aa, fill_circle, gear_fg_color, lerp_rgb565,
    make_alpha_lut, tile, update_tiles, ArcGauge, DashFonts, FbState, Frame, StackStr, Theme,
    TileKind, TileRect, ARC_SPAN_DEG, ARC_START_DEG,
};

// Analog (design 1) gauge geometry
pub(crate) const ARC_CY: i32 = 196;
pub(crate) const ARC_RPM_CX: i32 = 166;
pub(crate) const ARC_SPD_CX: i32 = 634;
pub(crate) const ARC_R_IN: f32 = 92.0;
pub(crate) const ARC_R_OUT: f32 = 118.0;
const ARC_FACE_R: i32 = 84;
const ARC_LABEL_R: f32 = 142.0;
const ANALOG_SPD_MAX: f32 = 240.0;

const ANALOG_TILES: [TileRect; 6] = [
    tile(320, 50, 160, 118, TileKind::AduValue),
    tile(320, 184, 160, 118, TileKind::AduValue),
    tile(16, 314, 184, 98, TileKind::AduLinear),
    tile(210, 314, 184, 98, TileKind::AduLinear),
    tile(404, 314, 184, 98, TileKind::AduLinear),
    tile(598, 314, 184, 98, TileKind::AduLinear),
];

/// Static gauge chrome: dark face, inner rim, white outer ring + red zone, ticks and numbers.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_arc_chrome(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    g: &ArcGauge,
    max_val: f32,
    minor_step: f32,
    label_step: f32,
    label_div: f32,
    red_from: Option<f32>,
) {
    let (cx, cy) = (g.cx, g.cy);
    fill_circle(fb, cx, cy, ARC_FACE_R, th.face);
    let start = ARC_START_DEG;
    let end = ARC_START_DEG + ARC_SPAN_DEG;
    let rim = lerp_rgb565(th.bg, th.line, 90);
    draw_arc_ring(fb, cx, cy, ARC_R_IN - 4.0, ARC_R_IN - 6.0, start, end, rim);
    draw_arc_ring(fb, cx, cy, ARC_R_OUT + 5.0, ARC_R_OUT + 3.0, start, end, th.line);
    if let Some(rf) = red_from {
        let rd = ArcGauge::deg_at((rf / max_val).clamp(0.0, 1.0));
        if rd < end {
            draw_arc_ring(fb, cx, cy, ARC_R_OUT + 7.0, ARC_R_OUT + 3.0, rd, end, th.warn);
        }
    }

    let is_red = |v: f32| red_from.map(|rf| v >= rf).unwrap_or(false);
    let n_minor = (max_val / minor_step + 1e-3).floor() as usize;
    let per_label = (label_step / minor_step).round().max(1.0) as usize;
    for t in 0..=n_minor {
        let v = t as f32 * minor_step;
        let rad = ArcGauge::deg_at(v / max_val).to_radians();
        let major = t % per_label == 0;
        let (r0, r1) = (ARC_R_OUT + 5.0, ARC_R_OUT + if major { 14.0 } else { 10.0 });
        let col = if is_red(v) { th.warn } else { th.line };
        let ht = if major { 1.3 } else { 0.8 };
        draw_tapered_line_aa(
            fb,
            cx as f32 + r0 * rad.cos(),
            cy as f32 + r0 * rad.sin(),
            cx as f32 + r1 * rad.cos(),
            cy as f32 + r1 * rad.sin(),
            ht,
            ht,
            col,
        );
    }

    let lut_txt = make_alpha_lut(th.bg, th.text);
    let lut_red = make_alpha_lut(th.bg, th.warn);
    let mut buf = StackStr::<8>::new();
    let n_lbl = (max_val / label_step + 1e-3).floor() as usize;
    for k in 0..=n_lbl {
        let v = k as f32 * label_step;
        let rad = ArcGauge::deg_at(v / max_val).to_radians();
        let lx = cx + (ARC_LABEL_R * rad.cos()).round() as i32;
        let ly = cy + (ARC_LABEL_R * rad.sin()).round() as i32 + 8;
        buf.clear();
        let _ = write!(&mut buf, "{}", (v / label_div).round() as i32);
        let lut = if is_red(v) { &lut_red } else { &lut_txt };
        fonts.label.draw_str_centered_lut(fb, lx, ly, buf.as_str(), lut);
    }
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
    let rpm_max = fonts.rpm_cache.rpm_max;
    let rpm_shift = fonts.rpm_cache.rpm_shift;
    if full {
        draw_arc_chrome(fb, fonts, th, &fonts.arc_rpm, rpm_max, 500.0, 1000.0, 1000.0, Some(rpm_shift));
        draw_arc_chrome(fb, fonts, th, &fonts.arc_spd, ANALOG_SPD_MAX, 10.0, 40.0, 1.0, None);
        let dim_face = make_alpha_lut(th.face, th.dim);
        fonts
            .label
            .draw_str_centered_lut(fb, ARC_SPD_CX, ARC_CY + 62, "km/h", &dim_face);
    }

    // RPM arc (flashes on shift)
    let rpm_ang = ArcGauge::ratio_to_ang(f.smooth_rpm / rpm_max);
    let red_from = (ArcGauge::ratio_to_ang(rpm_shift / rpm_max) as u32).min(65535);
    let flash_changed = st.bar_flash != f.shift_flash;
    if full || flash_changed || st.arc_rpm != rpm_ang {
        let prev = if full || flash_changed { u16::MAX } else { st.arc_rpm };
        fonts.arc_rpm.update(fb, th, prev, rpm_ang, red_from, f.shift_flash);
        st.arc_rpm = rpm_ang;
        st.bar_flash = f.shift_flash;
    }

    // Speed arc
    let spd_ang = ArcGauge::ratio_to_ang(f.smooth_speed / ANALOG_SPD_MAX);
    if full || st.arc_spd != spd_ang {
        let prev = if full { u16::MAX } else { st.arc_spd };
        fonts.arc_spd.update(fb, th, prev, spd_ang, 65536, false);
        st.arc_spd = spd_ang;
    }

    // Gear inside the RPM face
    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fill_face_rect(fb, ARC_RPM_CX, ARC_CY - 76, ARC_CY + 36, th.face);
        draw_gear(
            fb,
            &fonts.gear_md,
            ARC_RPM_CX,
            ARC_CY + 30,
            f.gear,
            gear_fg_color(f.gear, f.cfg, f.shift_active),
            th.face,
            18,
        );
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    // Digital RPM under the gear, inside the face
    if shift_changed || st.disp_rpm != f.disp_rpm {
        fill_face_rect(fb, ARC_RPM_CX, ARC_CY + 37, ARC_CY + 74, th.face);
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let lut = make_alpha_lut(th.face, if f.shift_active { th.warn } else { th.text });
        let font = if fonts.num_md.measure_str(buf.as_str()) <= 92 { &fonts.num_md } else { &fonts.label };
        font.draw_str_centered_lut(fb, ARC_RPM_CX, ARC_CY + 70, buf.as_str(), &lut);
        st.disp_rpm = f.disp_rpm;
    }

    // Digital speed inside the speed face
    if full || st.disp_speed != f.disp_speed {
        fill_face_rect(fb, ARC_SPD_CX, ARC_CY - 40, ARC_CY + 32, th.face);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        let lut = make_alpha_lut(th.face, th.text);
        fonts
            .speed_md
            .draw_str_centered_lut(fb, ARC_SPD_CX, ARC_CY + 26, buf.as_str(), &lut);
        st.disp_speed = f.disp_speed;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &ANALOG_TILES, cursor);
}

/// Clears rows `y0..=y1` of a gauge face, clipped to the face disc (same row extents as `fill_circle`).
fn fill_face_rect(fb: &mut [u16], cx: i32, y0: i32, y1: i32, color: u16) {
    let r = ARC_FACE_R;
    for py in y0.max(ARC_CY - r)..=y1.min(ARC_CY + r) {
        let dy = py - ARC_CY;
        let dx = (((r * r - dy * dy) as f32).sqrt()) as i32;
        let row = (py as usize) * LCD_WIDTH;
        fb[row + (cx - dx) as usize..=row + (cx + dx) as usize].fill(color);
    }
}
