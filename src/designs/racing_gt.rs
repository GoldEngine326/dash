//! DESIGN 3: Racing GT — 6-row channel list on the left, dark speed panel on the right (huge
//! speed, rounded RPM bargraph, PEAK, gear disc) with an accent-striped slanted edge (no band).

use std::fmt::Write;

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::state::rgb888_to_565;
use crate::ui::{
    card_color, draw_circle_ring, fill_rect, format_gear_str, lerp_rgb565, make_alpha_lut, tile, update_tiles, DashFonts, FbState, Frame, RpmCache, StackStr, Theme,
    TileKind, TileRect,
};

/// Mirrored layout: channel list on the left, speed panel on the right.
const PANEL_X0: f32 = 280.0;
const OX: usize = 316;
const OXI: i32 = OX as i32;
const PANEL_SLOPE: f32 = 0.106;
const PB_X0: usize = 22 + OX;
const PB_X1: usize = 456 + OX;
const PB_Y: usize = 260;
const PB_H: usize = 38;
const PG_CX: i32 = 410 + OXI;
const PG_CY: i32 = 372;
const PG_R: f32 = 42.0;
const LIST_ROW_H: usize = 80;

#[inline]
fn panel_edge(y: f32) -> f32 {
    PANEL_X0 + y * PANEL_SLOPE
}

/// Backdrop decoration: dark card panel with an anti-aliased slanted edge and an accent stripe
/// along it, plus separators between the channel-list rows.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme) {
    for y in 0..LCD_HEIGHT {
        let yf = y as f32 + 0.5;
        let xe = panel_edge(yf);
        let row = y * LCD_WIDTH;
        for x in (xe.floor() as usize).saturating_sub(1)..LCD_WIDTH {
            let xf = x as f32;
            let cov = (xf + 1.0 - xe).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            // Dark card panel; accent stripe along the slanted edge
            let c = if xf - xe < 7.0 { th.accent } else { card_color(th) };
            buf[row + x] = if cov >= 1.0 { c } else { lerp_rgb565(buf[row + x], c, (cov * 255.0) as u8) };
        }
    }
    let sep = lerp_rgb565(th.bg, th.line, 50);
    for k in 1..6 {
        let y = k * LIST_ROW_H;
        let x1 = (panel_edge(y as f32) as usize).saturating_sub(10);
        buf[y * LCD_WIDTH + 8..y * LCD_WIDTH + x1].fill(sep);
    }
}

fn panel_list_rects() -> [TileRect; 6] {
    core::array::from_fn(|k| {
        let y = k * LIST_ROW_H;
        let x1 = panel_edge((y + LIST_ROW_H / 2) as f32) as usize - 22;
        tile(16, y, x1 - 16, LIST_ROW_H, TileKind::List)
    })
}

#[inline]
fn panel_segments(cache: &RpmCache) -> usize {
    ((cache.rpm_max / 250.0).round() as usize).clamp(16, 48)
}

#[inline(never)]
fn update_panel_bar(fb: &mut [u16], fonts: &DashFonts, th: &Theme, prev: &mut FbState, full: bool, smooth_rpm: f32, flash: bool) {
    let cache = &fonts.rpm_cache;
    let n = panel_segments(cache);
    let lit = ((smooth_rpm / cache.rpm_max).clamp(0.0, 1.0) * n as f32).round() as u16;
    if !full && prev.seg_lit == lit && prev.bar_flash == flash {
        return;
    }
    let (s0, s1) = if full || prev.bar_flash != flash || prev.seg_lit == u16::MAX {
        (0, n)
    } else {
        (prev.seg_lit.min(lit) as usize, (prev.seg_lit.max(lit) as usize).min(n))
    };
    let unlit = lerp_rgb565(card_color(th), th.unlit, 70);
    let shift_seg = (cache.shift_ratio * n as f32).round() as usize;
    let span = (PB_X1 - PB_X0) as f32;
    for i in s0..s1 {
        let x0 = PB_X0 + ((i as f32) * span / n as f32) as usize;
        let x1 = (PB_X0 + (((i + 1) as f32) * span / n as f32) as usize).saturating_sub(5).max(x0 + 2);
        let on = i < lit as usize;
        let col = if !on {
            unlit
        } else if flash {
            th.warn
        } else if th.rpm_grad {
            th.rpm_col(i as f32 / (n - 1).max(1) as f32)
        } else if i >= shift_seg {
            th.warn
        } else {
            th.accent
        };
        fonts.bg.fill(fb, x0, PB_Y, x1 - x0, PB_H);
        crate::ui::fill_round_rect(fb, x0, PB_Y, x1 - x0, PB_H, 3, col);
    }
    prev.seg_lit = lit;
    prev.bar_flash = flash;
}

#[inline(never)]
fn draw_static_panel(fb: &mut [u16], fonts: &DashFonts, th: &Theme, alarm: bool) {
    let cache = &fonts.rpm_cache;
    let pc = card_color(th);
    let ink = lerp_rgb565(pc, th.text, 150);
    let ink_lut = make_alpha_lut(pc, th.text);
    let soft_lut = make_alpha_lut(pc, th.dim);

    let end = fonts.small_bold.draw_str_split(fb, 22 + OXI, 34, "SPEED", i32::MAX, &ink_lut, &ink_lut);
    fonts.small.draw_str_lut(fb, end + 6, 34, "km/h", &soft_lut);

    // Rule, ticks and numbers under the bargraph
    let rule_y = PB_Y + PB_H + 5;
    fill_rect(fb, PB_X0, rule_y, PB_X1 - 5 - PB_X0, 1, ink);
    let span = (PB_X1 - 5 - PB_X0) as f32;
    let step = if cache.max_k > 10 { 4 } else { 2 };
    let mut buf = StackStr::<8>::new();
    for k in 0..=cache.max_k {
        let x = PB_X0 + (((k as f32 * 1000.0) / cache.rpm_max) * span) as usize;
        fill_rect(fb, x, rule_y, 1, if k % step == 0 { 6 } else { 3 }, ink);
        if k % step == 0 {
            buf.clear();
            let _ = write!(&mut buf, "{}", k);
            fonts
                .small
                .draw_str_centered_lut(fb, x as i32, (rule_y + 20) as i32, buf.as_str(), &soft_lut);
        }
    }

    if !alarm {
        fonts.small_bold.draw_str_lut(fb, 22 + OXI, 452, "PEAK", &soft_lut);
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
    if full {
        draw_static_panel(fb, fonts, th, f.egt_alarm);
    }
    update_panel_bar(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let pc = card_color(th);
    let ink_lut = make_alpha_lut(pc, th.text);
    let mut buf = StackStr::<16>::new();

    if full || st.disp_speed != f.disp_speed {
        fonts.bg.fill(fb, 16 + OX, 66, 452, 148);
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        fonts.speed_xl.draw_str_centered_lut(fb, 238 + OXI, 206, buf.as_str(), &ink_lut);
        st.disp_speed = f.disp_speed;
    }

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 16 + OX, 226, 300, 28);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let lut = if f.shift_active { make_alpha_lut(pc, th.warn) } else { ink_lut };
        let end = fonts.label.draw_str_split(fb, 22 + OXI, 250, buf.as_str(), i32::MAX, &lut, &lut);
        fonts.small.draw_str_lut(fb, end + 6, 250, "rpm", &ink_lut);
        st.disp_rpm = f.disp_rpm;
    }

    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, (PG_CX - 46) as usize, (PG_CY - 46) as usize, 93, 93);
        draw_circle_ring(fb, PG_CX, PG_CY, PG_R, -2.0, th.accent);
        draw_circle_ring(fb, PG_CX, PG_CY, PG_R - 4.0, -2.0, rgb888_to_565(14, 14, 14));
        let col = if f.shift_active || f.gear < 0 {
            th.warn
        } else if f.gear == 0 {
            crate::ui::dim_text(rgb888_to_565(75, 235, 145))
        } else {
            th.accent
        };
        let lut = make_alpha_lut(rgb888_to_565(14, 14, 14), col);
        fonts
            .gear_round
            .draw_str_centered_lut(fb, PG_CX, PG_CY + 30, format_gear_str(f.gear), &lut);
        st.disp_gear = f.gear;
    }

    if !f.egt_alarm && (full || st.peak_speed != f.peak_speed) {
        fonts.bg.fill(fb, 72 + OX, 416, 260, 60);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.peak_speed.min(999));
        let end = fonts.num.draw_str_split(fb, 76 + OXI, 466, buf.as_str(), i32::MAX, &ink_lut, &ink_lut);
        fonts.label.draw_str_lut(fb, end + 8, 466, "km/h", &ink_lut);
        st.peak_speed = f.peak_speed;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &panel_list_rects(), cursor);
}
