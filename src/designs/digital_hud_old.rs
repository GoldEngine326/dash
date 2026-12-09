//! DESIGN 8 (original Digital HUD), kept as it was before the layout rework.
//! DESIGN 2: Digital HUD — ADU "swoosh" segmented RPM bar, big italic gear, slanted speed plate,
//! diagonal stripe decoration, 2x3 linear gauges (no bottom band).

use std::fmt::Write;

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::ui::{
    draw_circle_ring, draw_gear, draw_tapered_line_aa, fill_rect, gear_fg_color, ink_for,
    lerp_rgb565, make_alpha_lut, tile, update_tiles, DashFonts, FbState, Frame, RpmCache,
    StackStr, Theme, TileKind, TileRect,
};

const SW_X0: f32 = 18.0;
const SW_KX: f32 = 196.0;
const SW_X1: f32 = 792.0;
const SW_BASE: f32 = 168.0;
const SW_TOP_AT_X0: f32 = 238.0;
const SW_TOP_AT_K: f32 = 98.0;
const SW_TOP_AT_X1: f32 = 56.0;
const SW_BOT_AT_X0: f32 = 246.0;
const SW_BX: f32 = 150.0;
/// Diagonal cut line `y = SW_CY - (x - SW_CX) * SW_SLOPE` ending in a small ring at `(SW_CX, SW_CY)`.
const SW_CX: f32 = 372.0;
const SW_CY: f32 = 284.0;
const SW_SLOPE: f32 = 0.4;
const SW_STRIPE_W: f32 = 130.0;
const SW_LINE_GAP: f32 = 8.0;
/// Slanted speed plate
const SP_Y0: usize = 222;
const SP_Y1: usize = 292;
const SP_XL: f32 = 544.0;
const SP_XR: f32 = 772.0;
const SP_SLANT: f32 = 0.6;
const SP_NOTCH: f32 = 10.0;

const HUD_RPM_CAP_X: i32 = 662;
const HUD_RPM_BASE: i32 = 186;
const HUD_GEAR_CX: i32 = 250;
const HUD_GEAR_BASE: i32 = 296;
const HUD_TILES: [TileRect; 6] = [
    tile(12, 304, 248, 84, TileKind::AduLinear),
    tile(276, 304, 248, 84, TileKind::AduLinear),
    tile(540, 304, 248, 84, TileKind::AduLinear),
    tile(12, 392, 248, 84, TileKind::AduLinear),
    tile(276, 392, 248, 84, TileKind::AduLinear),
    tile(540, 392, 248, 84, TileKind::AduLinear),
];

// Each linear piece lives in its own non-inlined fn: selecting between `[2 x float]` constant
// pairs triggers the Xtensa LLVM "Cannot select PCREL_WRAPPER" backend bug.
#[inline(never)]
fn sw_top_diag(x: f32) -> f32 {
    SW_TOP_AT_X0 + (x - SW_X0) * (SW_TOP_AT_K - SW_TOP_AT_X0) / (SW_KX - SW_X0)
}

#[inline(never)]
fn sw_top_flat(x: f32) -> f32 {
    SW_TOP_AT_K + (x - SW_KX) * (SW_TOP_AT_X1 - SW_TOP_AT_K) / (SW_X1 - SW_KX)
}

#[inline]
fn sw_top(x: f32) -> f32 {
    if x < SW_KX {
        sw_top_diag(x)
    } else {
        sw_top_flat(x)
    }
}

#[inline]
fn sw_cut(x: f32) -> f32 {
    SW_CY - (x - SW_CX) * SW_SLOPE
}

#[inline(never)]
fn sw_bot_diag(x: f32) -> f32 {
    SW_BOT_AT_X0 + (x - SW_X0) * (SW_BASE - SW_BOT_AT_X0) / (SW_BX - SW_X0)
}

#[inline]
fn sw_bot(x: f32) -> f32 {
    let b = if x < SW_BX { sw_bot_diag(x) } else { SW_BASE };
    b.min(sw_cut(x) - 4.0)
}

#[inline]
fn sw_segments(cache: &RpmCache) -> usize {
    ((cache.rpm_max / 200.0).round() as usize).clamp(24, 60)
}

/// X position along the swoosh for an RPM value.
#[inline]
fn sw_x_at(rpm: f32, cache: &RpmCache) -> f32 {
    SW_X0 + (rpm / cache.rpm_max).clamp(0.0, 1.0) * (SW_X1 - SW_X0)
}

#[inline(never)]
fn draw_sw_segment(fb: &mut [u16], i: usize, n: usize, col: u16) {
    let span = SW_X1 - SW_X0;
    let x0 = (SW_X0 + (i as f32) * span / n as f32) as usize;
    let x1 = ((SW_X0 + ((i + 1) as f32) * span / n as f32) as usize).saturating_sub(5).max(x0 + 2);
    for x in x0..x1 {
        let xf = x as f32 + 0.5;
        let t = sw_top(xf).round() as usize;
        let b = sw_bot(xf).round() as usize;
        for y in t..b.min(LCD_HEIGHT) {
            fb[y * LCD_WIDTH + x] = col;
        }
    }
}

/// Backdrop decoration: soft diagonal stripe + thin cut line ending in a ring.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme) {
    for y in 0..(SW_CY as usize + 6) {
        let xa = SW_CX + (SW_CY - y as f32) / SW_SLOPE;
        let x0 = xa.max(0.0) as usize;
        let x1 = ((xa + SW_STRIPE_W).min(LCD_WIDTH as f32)) as usize;
        let fade_y = (1.0 - (y as f32 / SW_CY)).clamp(0.0, 1.0) * 0.6 + 0.4;
        for x in x0..x1 {
            let across = 1.0 - ((x as f32 - xa) / SW_STRIPE_W);
            let t = (22.0 * across * fade_y) as u8;
            let idx = y * LCD_WIDTH + x;
            buf[idx] = lerp_rgb565(buf[idx], 0xFFFF, t);
        }
    }
    let x_end = LCD_WIDTH as f32 + 4.0;
    draw_tapered_line_aa(buf, SW_CX + 4.0, sw_cut(SW_CX + 4.0), x_end, sw_cut(x_end), 0.9, 0.9, th.line);
    draw_circle_ring(buf, SW_CX as i32, SW_CY as i32, 5.0, 3.2, th.line);
}

/// Speed plate edges at row `y`: (left edge, right edge of main plate) in pixels.
#[inline]
fn sp_edges(y: f32) -> (f32, f32) {
    let d = (y - SP_Y0 as f32) * SP_SLANT;
    (SP_XL - d, SP_XR - d)
}

/// Draws the slanted speed plate. `full` renders anti-aliased edges and the notch piece; otherwise
/// only fully covered interior pixels are refilled (edge pixels stay untouched, so partial
/// redraws are pixel-identical to full ones).
#[inline(never)]
fn draw_speed_plate(fb: &mut [u16], col: u16, full: bool) {
    for y in SP_Y0..SP_Y1 {
        let (xl, xr) = sp_edges(y as f32 + 0.5);
        let row = y * LCD_WIDTH;
        let i0 = xl.ceil() as usize;
        let i1 = xr.floor() as usize;
        fb[row + i0..row + i1].fill(col);
        if full {
            let xn = xr + SP_NOTCH;
            for x in (xl.floor() as usize).saturating_sub(1)..LCD_WIDTH {
                if x >= i0 && x < i1 {
                    continue;
                }
                let xf = x as f32;
                let main = (xf + 1.0 - xl).clamp(0.0, 1.0).min((xr - xf).clamp(0.0, 1.0));
                let notch = (xf + 1.0 - xn).clamp(0.0, 1.0);
                let cov = main.max(notch);
                if cov >= 1.0 {
                    fb[row + x] = col;
                } else if cov > 0.0 {
                    fb[row + x] = lerp_rgb565(fb[row + x], col, (cov * 255.0) as u8);
                }
            }
        }
    }
}

#[inline(never)]
fn update_swoosh_bar(fb: &mut [u16], fonts: &DashFonts, th: &Theme, prev: &mut FbState, full: bool, smooth_rpm: f32, flash: bool) {
    let cache = &fonts.rpm_cache;
    let n = sw_segments(cache);
    let lit = ((smooth_rpm / cache.rpm_max).clamp(0.0, 1.0) * n as f32).round() as u16;
    if !full && prev.seg_lit == lit && prev.bar_flash == flash {
        return;
    }
    let (s0, s1) = if full || prev.bar_flash != flash || prev.seg_lit == u16::MAX {
        (0, n)
    } else {
        (prev.seg_lit.min(lit) as usize, (prev.seg_lit.max(lit) as usize).min(n))
    };
    let shift_seg = (cache.shift_ratio * n as f32).round() as usize;
    for i in s0..s1 {
        let on = i < lit as usize;
        let col = if on {
            if flash {
                th.flash
            } else if th.rpm_grad {
                // User's own colours across the whole scale: start colour at idle, end at max RPM
                th.rpm_col(i as f32 / (n - 1).max(1) as f32)
            } else if i >= shift_seg {
                th.warn
            } else {
                th.accent
            }
        } else if i >= shift_seg {
            th.unlit_red
        } else {
            th.unlit
        };
        draw_sw_segment(fb, i, n, col);
    }
    prev.seg_lit = lit;
    prev.bar_flash = flash;
}

#[inline(never)]
fn draw_static_swoosh(fb: &mut [u16], fonts: &DashFonts, th: &Theme) {
    let cache = &fonts.rpm_cache;
    // White rail above the segments
    let lx0 = SW_X0 - 8.0;
    let lx2 = LCD_WIDTH as f32 + 2.0;
    draw_tapered_line_aa(fb, lx0, sw_top(lx0) - SW_LINE_GAP, SW_KX, sw_top(SW_KX) - SW_LINE_GAP, 1.1, 1.1, th.line);
    draw_tapered_line_aa(fb, SW_KX, sw_top(SW_KX) - SW_LINE_GAP, lx2, sw_top(lx2) - SW_LINE_GAP, 1.1, 1.1, th.line);

    // Ticks + small numbers every 1000 RPM above the rail
    let lut_txt = make_alpha_lut(th.bg, th.text);
    let lut_red = make_alpha_lut(th.bg, th.warn);
    let mut buf = StackStr::<8>::new();
    for k in 0..=cache.max_k {
        let rpm = k as f32 * 1000.0;
        let x = sw_x_at(rpm, cache);
        let y = sw_top(x) - SW_LINE_GAP;
        let red = rpm >= cache.rpm_shift;
        fill_rect(fb, x as usize, (y - 9.0) as usize, 2, 7, if red { th.warn } else { th.line });
        buf.clear();
        let _ = write!(&mut buf, "{}", k);
        let lut = if red { &lut_red } else { &lut_txt };
        let w = fonts.small.measure_str(buf.as_str());
        let lx = (x as i32 + 1 - w / 2).min(LCD_WIDTH as i32 - 3 - w);
        fonts.small.draw_str_lut(fb, lx, (y - 13.0) as i32, buf.as_str(), lut);
    }

    // Thin rule under the bar with the bold "RPM" caption
    let rule_y = SW_BASE as usize + 10;
    let rule_x0 = 146usize;
    let rule_x1 = (SW_CX + (SW_CY - rule_y as f32) / SW_SLOPE) as usize - 12;
    fill_rect(fb, rule_x0, rule_y, rule_x1 - rule_x0, 1, lerp_rgb565(th.bg, th.line, 110));
    fonts
        .small_bold
        .draw_str_lut(fb, HUD_RPM_CAP_X, HUD_RPM_BASE, "RPM", &lut_txt);

    draw_speed_plate(fb, th.accent, true);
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
        draw_static_swoosh(fb, fonts, th);
    }
    update_swoosh_bar(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 160, 180, 200, 122);
        draw_gear(fb, &fonts.gear_hud, HUD_GEAR_CX, HUD_GEAR_BASE, f.gear, gear_fg_color(f.gear, f.cfg, f.shift_active), th.bg, 20);
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 704, 164, 92, 28);
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let lut = make_alpha_lut(th.bg, if f.shift_active { th.warn } else { th.dim });
        fonts.label.draw_str_right_lut(fb, 790, HUD_RPM_BASE, buf.as_str(), &lut);
        st.disp_rpm = f.disp_rpm;
    }

    if full || st.disp_speed != f.disp_speed {
        if !full {
            draw_speed_plate(fb, th.accent, false);
        }
        buf.clear();
        let _ = write!(&mut buf, "{:03}", f.disp_speed.min(999));
        let ink = ink_for(th.accent);
        let vlut = make_alpha_lut(th.accent, ink);
        let vw = fonts.speed_md.measure_str(buf.as_str());
        // Centre inside the span that is free over the whole digit height (slanted edges)
        let base = SP_Y1 as i32 - 6;
        let (xl, _) = sp_edges((base - 58) as f32);
        let (_, xr) = sp_edges(base as f32);
        let x0 = ((xl + xr) * 0.5) as i32 - (vw + 8 + fonts.small_bold.measure_str("KM/H")) / 2;
        fonts.speed_md.draw_str_lut(fb, x0, base, buf.as_str(), &vlut);
        fonts.small_bold.draw_str_lut(fb, x0 + vw + 8, base, "KM/H", &vlut);
        st.disp_speed = f.disp_speed;
    }
    st.shift_active = f.shift_active;

    update_tiles(fb, fonts, th, st, full, f, &HUD_TILES, cursor);
}
