//! DESIGN 4: Prototyp — LMP-style row of 15 round shift LEDs with a thin RPM line under it,
//! a centre column with the gear inside an accent ring plus speed and RPM, and 3 value tiles
//! on each side (no bottom band).

use std::fmt::Write;

use crate::board::LCD_WIDTH;
use crate::ui::{
    card_color,
    draw_circle_ring, draw_value_unit_centered, fill_circle, fill_rect, gear_fg_color, lerp_rgb565,
    make_alpha_lut, tile, update_tiles, DashFonts, FbState, Frame, StackStr, Theme, TileKind,
    TileRect,
};

const LED_N: usize = 15;
const LED_PITCH: i32 = 50;
const LED_Y: i32 = 30;
const LED_R: i32 = 15;
const LINE_X0: usize = 24;
const LINE_X1: usize = 776;
const LINE_Y: usize = 58;
const LINE_H: usize = 6;
const COL_X0: usize = 268;
const COL_X1: usize = 532;
const COL_Y0: usize = 80;
const COL_Y1: usize = 470;
const RING_CX: i32 = 400;
const RING_CY: i32 = 188;
const RING_R: f32 = 100.0;

const PROTO_TILES: [TileRect; 6] = [
    tile(14, 84, 236, 120, TileKind::Value),
    tile(14, 214, 236, 120, TileKind::Value),
    tile(14, 344, 236, 120, TileKind::Value),
    tile(550, 84, 236, 120, TileKind::Value),
    tile(550, 214, 236, 120, TileKind::Value),
    tile(550, 344, 236, 120, TileKind::Value),
];

#[inline]
fn led_cx(i: usize) -> i32 {
    (LCD_WIDTH as i32) / 2 + (i as i32 - (LED_N as i32 / 2)) * LED_PITCH
}

/// Lit LED colour: accent for the first third, amber for the middle, warning colour on top.
#[inline]
fn led_color(th: &Theme, i: usize) -> u16 {
    if th.rpm_grad {
        return th.rpm_col(i as f32 / (LED_N - 1) as f32);
    }
    if i < LED_N / 3 {
        th.accent
    } else if i < 2 * LED_N / 3 {
        crate::ui::dim_text(crate::state::rgb888_to_565(255, 170, 0))
    } else {
        th.warn
    }
}

/// Static decoration: LED sockets, RPM line track, centre face panel with outline and gear ring.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme) {
    for i in 0..LED_N {
        draw_circle_ring(buf, led_cx(i), LED_Y, (LED_R + 3) as f32, (LED_R + 1) as f32, lerp_rgb565(th.bg, th.line, 120));
        fill_circle(buf, led_cx(i), LED_Y, LED_R, lerp_rgb565(card_color(th), th.unlit, 90));
    }
    fill_rect(buf, LINE_X0, LINE_Y, LINE_X1 - LINE_X0, LINE_H, card_color(th));

    fill_rect(buf, COL_X0, COL_Y0, COL_X1 - COL_X0, COL_Y1 - COL_Y0, card_color(th));
    let edge = lerp_rgb565(th.bg, th.line, 140);
    fill_rect(buf, COL_X0, COL_Y0, COL_X1 - COL_X0, 1, edge);
    fill_rect(buf, COL_X0, COL_Y1 - 1, COL_X1 - COL_X0, 1, edge);
    fill_rect(buf, COL_X0, COL_Y0, 1, COL_Y1 - COL_Y0, edge);
    fill_rect(buf, COL_X1 - 1, COL_Y0, 1, COL_Y1 - COL_Y0, edge);
    // Accent corner marks on the centre panel
    for &(x, y) in &[(COL_X0, COL_Y0), (COL_X1 - 24, COL_Y0), (COL_X0, COL_Y1 - 3), (COL_X1 - 24, COL_Y1 - 3)] {
        fill_rect(buf, x, y, 24, 3, th.accent);
    }
    draw_circle_ring(buf, RING_CX, RING_CY, RING_R, RING_R - 6.0, th.accent);
    draw_circle_ring(buf, RING_CX, RING_CY, RING_R - 12.0, RING_R - 13.5, lerp_rgb565(card_color(th), th.line, 120));
    // Separator between speed and RPM
    fill_rect(buf, COL_X0 + 40, 404, COL_X1 - COL_X0 - 80, 1, lerp_rgb565(card_color(th), th.line, 110));
}

#[inline(never)]
fn update_leds(fb: &mut [u16], fonts: &DashFonts, th: &Theme, st: &mut FbState, full: bool, smooth_rpm: f32, flash: bool) {
    let cache = &fonts.rpm_cache;
    let ratio = (smooth_rpm / cache.rpm_max).clamp(0.0, 1.0);
    // LEDs start at 40 % of the scale so the row is a real shift indicator, not a second bar.
    let start = 0.4f32;
    let shift = cache.shift_ratio.max(start + 0.05);
    let lit = if ratio <= start {
        0
    } else {
        (((ratio - start) / (shift - start)) * LED_N as f32).floor().clamp(0.0, LED_N as f32) as u16
    };
    if full || st.seg_lit != lit || st.bar_flash != flash {
        for i in 0..LED_N {
            let on = flash || (i as u16) < lit;
            let was = st.seg_lit != u16::MAX && (st.bar_flash || (i as u16) < st.seg_lit);
            if !full && on == was && st.bar_flash == flash {
                continue;
            }
            let cx = led_cx(i);
            if on {
                let col = if flash { th.flash } else { led_color(th, i) };
                fill_circle(fb, cx, LED_Y, LED_R, col);
                fill_circle(fb, cx - 5, LED_Y - 5, 4, lerp_rgb565(col, 0xFFFF, 110));
            } else {
                let r = (LED_R + 1) as usize;
                fonts.bg.fill(fb, (cx - r as i32) as usize, (LED_Y - r as i32) as usize, 2 * r + 1, 2 * r + 1);
            }
        }
        st.seg_lit = lit;
        st.bar_flash = flash;
    }

    let px = ((ratio * (LINE_X1 - LINE_X0) as f32) as usize).min(LINE_X1 - LINE_X0) as u16;
    if full || st.arc_rpm != px {
        let shift_px = (cache.shift_ratio * (LINE_X1 - LINE_X0) as f32) as usize;
        let old = if full || st.arc_rpm == u16::MAX { 0 } else { st.arc_rpm as usize };
        let (a, b) = if full { (0, LINE_X1 - LINE_X0) } else { (old.min(px as usize), old.max(px as usize)) };
        for x in a..b {
            let col = if x < px as usize {
                if th.rpm_grad {
                    th.rpm_col(x as f32 / (LINE_X1 - LINE_X0) as f32)
                } else if x >= shift_px {
                    th.warn
                } else {
                    th.accent
                }
            } else {
                card_color(th)
            };
            fill_rect(fb, LINE_X0 + x, LINE_Y, 1, LINE_H, col);
        }
        st.arc_rpm = px;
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
    update_leds(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 316, 104, 168, 168);
        crate::ui::draw_gear(
            fb,
            &fonts.gear_hud,
            RING_CX,
            RING_CY + 52,
            f.gear,
            gear_fg_color(f.gear, f.cfg, f.shift_active),
            card_color(th),
            20,
        );
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if full || st.disp_speed != f.disp_speed {
        fonts.bg.fill(fb, COL_X0 + 4, 296, COL_X1 - COL_X0 - 8, 104);
        let _ = write!(&mut buf, "{}", f.disp_speed.min(999));
        draw_value_unit_centered(
            fb,
            &fonts.speed,
            &fonts.label,
            RING_CX,
            384,
            buf.as_str(),
            "km/h",
            &make_alpha_lut(card_color(th), th.text),
            &make_alpha_lut(card_color(th), th.dim),
        );
        st.disp_speed = f.disp_speed;
    }

    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, COL_X0 + 4, 410, COL_X1 - COL_X0 - 8, 54);
        buf.clear();
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let col = if f.shift_active { th.warn } else { th.text };
        draw_value_unit_centered(
            fb,
            &fonts.num_md,
            &fonts.small,
            RING_CX,
            448,
            buf.as_str(),
            "rpm",
            &make_alpha_lut(card_color(th), col),
            &make_alpha_lut(card_color(th), th.dim),
        );
        st.disp_rpm = f.disp_rpm;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &PROTO_TILES, cursor);
}
