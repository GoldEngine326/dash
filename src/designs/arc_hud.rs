//! DESIGN 5: Arc HUD — wide segmented RPM arch across the top, digital RPM under its crown,
//! big italic gear, slanted speed plate, 2x3 card gauges (no bottom band).

use std::fmt::Write;

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::ui::{
    draw_gear, draw_tapered_line_aa, gear_fg_color, ink_for,
    lerp_rgb565, make_alpha_lut, tile, update_tiles, DashFonts, FbState, Frame, RpmCache,
    StackStr, Theme, TileKind, TileRect,
};

/// RPM arch: ring segment of a big circle centred below the screen
const AR_CX: f32 = 400.0;
const AR_CY: f32 = 640.0;
const AR_R_IN: f32 = 556.0;
const AR_R_OUT: f32 = 596.0;
const AR_X0: f32 = 28.0;
const AR_X1: f32 = 772.0;
/// Slanted speed plate
const SP_Y0: usize = 232;
const SP_Y1: usize = 300;
const SP_XL: f32 = 544.0;
const SP_XR: f32 = 772.0;
const SP_SLANT: f32 = 0.6;
const SP_NOTCH: f32 = 10.0;

const HUD_GEAR_CX: i32 = 250;
const HUD_GEAR_BASE: i32 = 296;
const HUD_TILES: [TileRect; 6] = [
    tile(12, 306, 248, 82, TileKind::Linear),
    tile(276, 306, 248, 82, TileKind::Linear),
    tile(540, 306, 248, 82, TileKind::Linear),
    tile(12, 394, 248, 82, TileKind::Linear),
    tile(276, 394, 248, 82, TileKind::Linear),
    tile(540, 394, 248, 82, TileKind::Linear),
];

/// Arch end angles (degrees, screen coordinates: 0 = +x, negative = up).
#[inline(never)]
fn ar_ends() -> (f32, f32) {
    let r = (AR_R_IN + AR_R_OUT) * 0.5;
    let a0 = libm_acos((AR_X0 - AR_CX) / r);
    let a1 = libm_acos((AR_X1 - AR_CX) / r);
    (-a0, -a1)
}

#[inline]
fn libm_acos(v: f32) -> f32 {
    v.clamp(-1.0, 1.0).acos().to_degrees()
}

#[inline]
fn ar_segments(cache: &RpmCache) -> usize {
    ((cache.rpm_max / 200.0).round() as usize).clamp(24, 60)
}

#[inline]
fn ar_point(deg: f32, r: f32) -> (f32, f32) {
    let a = deg.to_radians();
    (AR_CX + r * a.cos(), AR_CY + r * a.sin())
}

/// Fills one radial segment of the arch between `d0` and `d1` degrees (anti-aliased).
#[inline(never)]
fn draw_ar_segment(fb: &mut [u16], d0: f32, d1: f32, col: u16) {
    let pts = [ar_point(d0, AR_R_IN), ar_point(d0, AR_R_OUT), ar_point(d1, AR_R_IN), ar_point(d1, AR_R_OUT), ar_point((d0 + d1) * 0.5, AR_R_OUT)];
    let mut x0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut y0 = f32::MAX;
    let mut y1 = f32::MIN;
    for (x, y) in pts {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    // Per-pixel work is trig- and sqrt-free: radial edges use (d^2 - r^2) / 2r, the angular
    // edges are signed distances to the two segment rays (cross products with unit vectors).
    let (u0x, u0y) = (d0.to_radians().cos(), d0.to_radians().sin());
    let (u1x, u1y) = (d1.to_radians().cos(), d1.to_radians().sin());
    let (ri2, ro2) = (AR_R_IN * AR_R_IN, AR_R_OUT * AR_R_OUT);
    let (ki, ko) = (0.5 / AR_R_IN, 0.5 / AR_R_OUT);
    for py in (y0.floor().max(0.0) as usize)..=(y1.ceil() as usize).min(LCD_HEIGHT - 1) {
        let dy = py as f32 + 0.5 - AR_CY;
        for px in (x0.floor().max(0.0) as usize)..=(x1.ceil() as usize).min(LCD_WIDTH - 1) {
            let dx = px as f32 + 0.5 - AR_CX;
            let d2 = dx * dx + dy * dy;
            let cr = ((d2 - ri2) * ki + 0.5).clamp(0.0, 1.0).min(((ro2 - d2) * ko + 0.5).clamp(0.0, 1.0));
            if cr <= 0.0 {
                continue;
            }
            let s0 = u0x * dy - u0y * dx;
            let s1 = u1y * dx - u1x * dy;
            let ca = (s0 + 0.5).clamp(0.0, 1.0).min((s1 + 0.5).clamp(0.0, 1.0));
            let cov = cr.min(ca);
            if cov <= 0.0 {
                continue;
            }
            let idx = py * LCD_WIDTH + px;
            fb[idx] = if cov >= 1.0 { col } else { lerp_rgb565(fb[idx], col, (cov * 255.0) as u8) };
        }
    }
}

/// Backdrop decoration: thin rail just outside the arch.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme) {
    let (a0, a1) = ar_ends();
    let steps = 2000;
    for k in 0..steps {
        let d = a0 + (a1 - a0) * k as f32 / steps as f32;
        let (x, y) = ar_point(d, AR_R_OUT + 8.0);
        let (x, y) = (x as usize, y as usize);
        if x + 1 < LCD_WIDTH && y + 1 < LCD_HEIGHT {
            buf[y * LCD_WIDTH + x] = th.line;
            buf[(y + 1) * LCD_WIDTH + x] = lerp_rgb565(buf[(y + 1) * LCD_WIDTH + x], th.line, 110);
        }
    }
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
fn update_arch(fb: &mut [u16], fonts: &DashFonts, th: &Theme, prev: &mut FbState, full: bool, smooth_rpm: f32, flash: bool) {
    let cache = &fonts.rpm_cache;
    let n = ar_segments(cache);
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
    let (a0, a1) = ar_ends();
    let step = (a1 - a0) / n as f32;
    let gap = 0.45f32;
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
        let d0 = a0 + i as f32 * step;
        // Segments grow thicker towards the redline end: shift the inner edge in
        draw_ar_segment(fb, d0 + gap * 0.5, d0 + step - gap * 0.5, col);
    }
    prev.seg_lit = lit;
    prev.bar_flash = flash;
}

#[inline(never)]
fn draw_static_arch(fb: &mut [u16], fonts: &DashFonts, th: &Theme) {
    let cache = &fonts.rpm_cache;
    let (a0, a1) = ar_ends();
    let lut_txt = make_alpha_lut(th.bg, th.text);
    let lut_red = make_alpha_lut(th.bg, th.warn);
    let mut buf = StackStr::<8>::new();
    for k in 0..=cache.max_k {
        let rpm = k as f32 * 1000.0;
        let d = a0 + (a1 - a0) * (rpm / cache.rpm_max).clamp(0.0, 1.0);
        let red = rpm >= cache.rpm_shift;
        let (tx0, ty0) = ar_point(d, AR_R_OUT + 10.0);
        let (tx1, ty1) = ar_point(d, AR_R_OUT + 18.0);
        draw_tapered_line_aa(fb, tx0, ty0, tx1, ty1, 1.1, 1.1, if red { th.warn } else { th.line });
        let (lx, ly) = ar_point(d, AR_R_OUT + 32.0);
        buf.clear();
        let _ = write!(&mut buf, "{}", k);
        let lut = if red { &lut_red } else { &lut_txt };
        fonts.small.draw_str_centered_lut(fb, (lx as i32).clamp(10, LCD_WIDTH as i32 - 10), ly as i32 + 6, buf.as_str(), lut);
    }
    let dim = make_alpha_lut(th.bg, th.dim);
    fonts.small_bold.draw_str_centered_lut(fb, AR_CX as i32, 172, "RPM", &dim);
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
        draw_static_arch(fb, fonts, th);
    }
    update_arch(fb, fonts, th, st, full, f.smooth_rpm, f.shift_flash);

    let shift_changed = full || st.shift_active != f.shift_active;
    if shift_changed || st.disp_gear != f.gear {
        fonts.bg.fill(fb, 160, 186, 200, 116);
        draw_gear(fb, &fonts.gear_hud, HUD_GEAR_CX, HUD_GEAR_BASE, f.gear, gear_fg_color(f.gear, f.cfg, f.shift_active), th.bg, 20);
        st.disp_gear = f.gear;
    }

    let mut buf = StackStr::<16>::new();
    if shift_changed || st.disp_rpm != f.disp_rpm {
        fonts.bg.fill(fb, 300, 100, 200, 52);
        let _ = write!(&mut buf, "{}", f.disp_rpm.min(19999));
        let lut = make_alpha_lut(th.bg, if f.shift_active { th.warn } else { th.text });
        fonts.num.draw_str_centered_lut(fb, AR_CX as i32, 146, buf.as_str(), &lut);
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
