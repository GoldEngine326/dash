//! DESIGN 11: Digital LCD — an 80s backlit LCD cluster: rising curved RPM bar graph (green
//! backlight, lit yellow, maroon / red zone), big 7-segment speed on a green window, a vertical
//! column for slot 1, a lamp row (slot alarms + shift lamp), and a bottom row of dark LCD windows:
//! odometer, trip, an MFA window cycling through slots 2–6 (with caption chips) and digital RPM,
//! plus the gear letter.
//!
//! Static parts (unlit bar, scale, windows, ghost segments) live in the backdrop; per frame only
//! the changed bar columns, digits and lamps are redrawn. No trig / sqrt per pixel.

use std::fmt::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::state::rgb888_to_565 as c;
use crate::ui::{draw_arc_ring, draw_tapered_line_aa, fill_rect, fill_round_rect, lerp_rgb565, make_alpha_lut, DashFonts, FbState, Frame, StackStr, Theme};

// ---- palette (fixed, like the real LCD) ----
const GREEN: u16 = c(38, 170, 115);
const WIN_GREEN: u16 = c(40, 172, 118);
const YELLOW: u16 = c(232, 222, 112);
const MAROON: u16 = c(120, 14, 62);
const RED: u16 = c(240, 40, 72);
const ORANGE: u16 = c(240, 140, 30);
const DARK_WIN: u16 = c(28, 56, 43);
const GHOST: u16 = c(40, 78, 60);
const LAMP_OFF: u16 = c(34, 42, 38);
const LAMP_TXT: u16 = c(78, 94, 86);
const LINE: u16 = c(74, 84, 82);
const MFA_BG: u16 = c(150, 186, 46);
const MFA_TXT: u16 = c(236, 150, 20);

// ---- RPM bar geometry ----
const X0: i32 = 58;
const X1: i32 = 537;
const YB0: f32 = 238.0;
const YB1: f32 = 50.0;
const BAR_H: f32 = 32.0;

// ---- other elements ----
const SPEED_WIN: (usize, usize, usize, usize) = (304, 133, 210, 108);
const COL_X: usize = 724;
const COL_W: usize = 20;
const COL_Y0: usize = 55;
const COL_Y1: usize = 240;
const COL_RED_Y: usize = 92;
const LAMP_Y: usize = 266;
const LAMP_H: usize = 38;
const CHIP_Y: usize = 318;
const WIN_Y: usize = 350;
const WIN_H: usize = 62;
const ODO_WIN: (usize, usize) = (8, 156);
const TRIP_WIN: (usize, usize) = (221, 160);
const MFA_WIN: (usize, usize) = (459, 156);
const RPM_WIN: (usize, usize) = (651, 71);

/// 7-segment cell layout: (right edge of the last cell, top, cell w, cell h, stroke, pitch, cells)
#[derive(Clone, Copy)]
struct Cells {
    right: i32,
    y: i32,
    w: i32,
    h: i32,
    t: f32,
    pitch: i32,
    n: usize,
}

const SPEED_CELLS: Cells = Cells { right: 504, y: 141, w: 58, h: 92, t: 15.0, pitch: 66, n: 3 };
const ODO_CELLS: Cells = Cells { right: 158, y: 362, w: 19, h: 38, t: 5.0, pitch: 24, n: 6 };
const TRIP_CELLS: Cells = Cells { right: 372, y: 359, w: 24, h: 44, t: 6.0, pitch: 31, n: 5 };
const MFA_CELLS: Cells = Cells { right: 606, y: 359, w: 24, h: 44, t: 6.0, pitch: 31, n: 5 };
const RPM_CELLS: Cells = Cells { right: 714, y: 365, w: 12, h: 32, t: 4.0, pitch: 15, n: 4 };
const SLANT: f32 = 0.07;

static FRAMES: AtomicU32 = AtomicU32::new(0);
/// Frames each MFA slot stays on screen (~3 s at 49 FPS).
const MFA_FRAMES: u32 = 150;

#[inline(never)]
fn curve(t: f32) -> f32 {
    let u = (t / 0.7).clamp(0.0, 1.0);
    let ss = u * u * (3.0 - 2.0 * u);
    let eo = 1.0 - (1.0 - u) * (1.0 - u);
    0.5 * (ss + eo)
}

/// Bottom edge of the bar at column `x` (pixel centre).
#[inline(never)]
fn yb(x: f32) -> f32 {
    YB0 - (YB0 - YB1) * curve((x - X0 as f32) / (X1 - X0) as f32)
}

fn x_at(ratio: f32) -> i32 {
    X0 + (ratio.clamp(0.0, 1.0) * (X1 - X0) as f32).round() as i32
}

fn blend(buf: &mut [u16], i: usize, col: u16, cov: f32) {
    if cov >= 0.98 {
        buf[i] = col;
    } else if cov > 0.02 {
        buf[i] = lerp_rgb565(buf[i], col, (cov * 255.0) as u8);
    }
}

/// Paints the vertical span `[top, bot]` of column `x` with exact edge coverage.
fn span(buf: &mut [u16], x: i32, top: f32, bot: f32, col: u16) {
    if x < 0 || x >= LCD_WIDTH as i32 {
        return;
    }
    let y0 = top.floor().max(0.0) as i32;
    let y1 = (bot.ceil() as i32).min(LCD_HEIGHT as i32 - 1);
    for py in y0..=y1 {
        let cov = ((py + 1) as f32).min(bot) - (py as f32).max(top);
        blend(buf, py as usize * LCD_WIDTH + x as usize, col, cov.clamp(0.0, 1.0));
    }
}

fn bar_column(buf: &mut [u16], x: i32, col: u16) {
    let b = yb(x as f32 + 0.5);
    span(buf, x, b - BAR_H, b, col);
}

// ---- 7 segments ----
const A: u8 = 1;
const B: u8 = 2;
const C: u8 = 4;
const D: u8 = 8;
const E: u8 = 16;
const F: u8 = 32;
const G: u8 = 64;
const DIGITS: [u8; 10] = [
    A | B | C | D | E | F,
    B | C,
    A | B | D | E | G,
    A | B | C | D | G,
    B | C | F | G,
    A | C | D | F | G,
    A | C | D | E | F | G,
    A | B | C,
    A | B | C | D | E | F | G,
    A | B | C | D | F | G,
];

fn mask_of(ch: u8) -> u8 {
    match ch {
        b'0'..=b'9' => DIGITS[(ch - b'0') as usize],
        b'-' => G,
        _ => 0,
    }
}

/// One hexagonal segment: `horiz` along x from `p0` to `p1` at `q`, else along y.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn segment(buf: &mut [u16], horiz: bool, p0: f32, p1: f32, q: f32, ht: f32, base_y: f32, col: u16) {
    let (bx0, bx1, by0, by1) = if horiz {
        (p0 - ht, p1 + ht, q - ht, q + ht)
    } else {
        (q - ht, q + ht, p0 - ht, p1 + ht)
    };
    let shift_max = SLANT * (base_y - by0).max(0.0);
    let x0 = (bx0.floor() as i32).max(0);
    let x1 = ((bx1 + shift_max).ceil() as i32).min(LCD_WIDTH as i32 - 1);
    let y0 = (by0.floor() as i32).max(0);
    let y1 = (by1.ceil() as i32).min(LCD_HEIGHT as i32 - 1);
    // tips: the hexagon narrows to a point over `ht` past p0 / p1
    let (a0, a1) = (p0 + ht, p1 - ht);
    for py in y0..=y1 {
        let fy = py as f32 + 0.5;
        let sh = SLANT * (base_y - fy);
        let row = py as usize * LCD_WIDTH;
        for px in x0..=x1 {
            let fx = px as f32 + 0.5 - sh;
            let (along, across) = if horiz { (fx, fy - q) } else { (fy, fx - q) };
            let out = (a0 - along).max(along - a1).max(0.0);
            let m = across.abs() + out;
            let cov = (ht - m + 0.5).clamp(0.0, 1.0);
            blend(buf, row + px as usize, col, cov);
        }
    }
}

#[inline(never)]
fn seg7(buf: &mut [u16], x: i32, y: i32, w: i32, h: i32, t: f32, mask: u8, col: u16) {
    let ht = t * 0.5;
    let g = (t * 0.08).max(0.6);
    let (xl, xr) = (x as f32 + ht, (x + w) as f32 - ht);
    let (yt, ym, ybm) = (y as f32 + ht, y as f32 + h as f32 * 0.5, (y + h) as f32 - ht);
    let base = (y + h) as f32;
    if mask & A != 0 {
        segment(buf, true, xl + g, xr - g, yt, ht, base, col);
    }
    if mask & G != 0 {
        segment(buf, true, xl + g, xr - g, ym, ht, base, col);
    }
    if mask & D != 0 {
        segment(buf, true, xl + g, xr - g, ybm, ht, base, col);
    }
    if mask & F != 0 {
        segment(buf, false, yt + g, ym - g, xl, ht, base, col);
    }
    if mask & B != 0 {
        segment(buf, false, yt + g, ym - g, xr, ht, base, col);
    }
    if mask & E != 0 {
        segment(buf, false, ym + g, ybm - g, xl, ht, base, col);
    }
    if mask & C != 0 {
        segment(buf, false, ym + g, ybm - g, xr, ht, base, col);
    }
}

fn cell_x(cl: &Cells, k: usize) -> i32 {
    cl.right - cl.w - (cl.n - 1 - k) as i32 * cl.pitch
}

/// Ghost "8"s behind every cell (static, drawn into the backdrop).
fn ghosts(buf: &mut [u16], cl: &Cells) {
    for k in 0..cl.n {
        seg7(buf, cell_x(cl, k), cl.y, cl.w, cl.h, cl.t, 0x7F, GHOST);
    }
}

/// Right-aligned text in the cells; '.' attaches to the digit before it.
#[inline(never)]
fn draw_cells(buf: &mut [u16], cl: &Cells, text: &str, col: u16) {
    let bytes = text.as_bytes();
    let mut k = cl.n as i32 - 1;
    let mut dot = false;
    for &ch in bytes.iter().rev() {
        if ch == b'.' {
            dot = true;
            continue;
        }
        if k < 0 {
            break;
        }
        let x = cell_x(cl, k as usize);
        seg7(buf, x, cl.y, cl.w, cl.h, cl.t, mask_of(ch), col);
        if dot {
            let s = cl.t.round() as usize;
            let dx = (x + cl.w + (cl.pitch - cl.w) / 2 - s as i32 / 2).max(0) as usize;
            fill_rect(buf, dx, (cl.y + cl.h) as usize - s, s, s, col);
            dot = false;
        }
        k -= 1;
    }
}

fn restore_cells(fb: &mut [u16], fonts: &DashFonts, cl: &Cells) {
    let x0 = cell_x(cl, 0) - 2;
    let w = cl.right - x0 + 2 + (SLANT * cl.h as f32) as i32 + 8;
    fonts.bg.fill(fb, x0.max(0) as usize, (cl.y - 2) as usize, w as usize, (cl.h + 4) as usize);
}

/// Static chrome drawn into the backdrop after it is built.
#[inline(never)]
pub(crate) fn decorate_backdrop(buf: &mut [u16], fonts: &DashFonts, _th: &Theme) {
    let rpm_max = fonts.rpm_cache.rpm_max.max(1000.0);
    let rpm_shift = fonts.rpm_cache.rpm_shift;
    let x_red = x_at(rpm_shift / rpm_max);

    // unlit bar + baseline
    for x in X0..X1 {
        let red = x >= x_red;
        bar_column(buf, x, if red { MAROON } else { GREEN });
        let b = yb(x as f32 + 0.5);
        let (t0, t1) = if red { (b + 3.0, b + 7.0) } else { (b + 3.0, b + 5.0) };
        span(buf, x, t0, t1, if red { RED } else { YELLOW });
    }
    // ticks every 500 rpm, numbers every 1000
    let lut_y = make_alpha_lut(_th.bg, YELLOW);
    let lut_r = make_alpha_lut(_th.bg, RED);
    let mut v = 0.0f32;
    while v <= rpm_max + 1.0 {
        let x = x_at(v / rpm_max).min(X1 - 2);
        let b = yb(x as f32 + 0.5);
        let major = ((v / 1000.0).round() * 1000.0 - v).abs() < 1.0;
        let (len, w) = if major { (11.0, 4) } else { (7.0, 3) };
        if v > 0.0 {
            for dx in 0..w {
                span(buf, x - w / 2 + dx, b + 4.0, b + 4.0 + len, YELLOW);
            }
        }
        if major && v > 0.0 {
            let mut t = StackStr::<4>::new();
            let _ = write!(&mut t, "{}", (v / 1000.0).round() as i32);
            let lut = if v >= rpm_shift { &lut_r } else { &lut_y };
            fonts.label.draw_str_centered_lut(buf, x, (b + 38.0) as i32, t.as_str(), lut);
        }
        v += 500.0;
    }
    // zero marker under the start of the bar
    fill_rect(buf, (X0 - 2) as usize, (YB0 + 5.0) as usize, 6, 12, YELLOW);
    fonts.small_bold.draw_str_lut(buf, X0 + 24, (YB0 + 19.0) as i32, "1/MIN x1000", &lut_y);

    // maker badges
    vw_logo(buf, _th.bg, 50, 72, 27.0);
    fonts.small_bold.draw_str_centered_lut(buf, 664, 38, "VDO", &make_alpha_lut(_th.bg, c(240, 240, 240)));

    // speed window
    let (sx, sy, sw, sh) = SPEED_WIN;
    fill_round_rect(buf, sx, sy, sw, sh, 12, WIN_GREEN);
    fonts.label.draw_str_lut(buf, (sx + sw + 12) as i32, (sy + sh - 4) as i32, "KM/H", &lut_y);

    // slot-1 column: unlit column + coloured side scale
    for y in COL_Y0..COL_Y1 {
        let red = y < COL_RED_Y;
        let row = y * LCD_WIDTH;
        buf[row + COL_X..row + COL_X + COL_W].fill(if red { MAROON } else { GREEN });
        let side = if red {
            RED
        } else if y < COL_Y1 - 37 {
            YELLOW
        } else {
            ORANGE
        };
        buf[row + COL_X + COL_W + 4..row + COL_X + COL_W + 14].fill(side);
    }

    // separator lines
    fill_rect(buf, 10, LAMP_Y - 7, LCD_WIDTH - 20, 2, LINE);
    fill_rect(buf, 10, LAMP_Y + LAMP_H + 5, LCD_WIDTH - 20, 2, LINE);

    // bottom LCD windows + ghost segments
    for (x, w) in [ODO_WIN, TRIP_WIN, MFA_WIN, RPM_WIN] {
        fill_round_rect(buf, x, WIN_Y, w, WIN_H, 7, DARK_WIN);
    }
    ghosts(buf, &TRIP_CELLS);
    ghosts(buf, &MFA_CELLS);
    ghosts(buf, &RPM_CELLS);
    fonts.small_bold.draw_str_lut(buf, (ODO_WIN.0 + ODO_WIN.1 + 4) as i32, (WIN_Y + WIN_H - 4) as i32, "KM", &lut_y);
    // "KM" tag between trip and MFA windows
    let tag = c(46, 70, 58);
    fill_round_rect(buf, 404, WIN_Y + 4, 40, 22, 3, tag);
    fonts.small_bold.draw_str_centered_lut(buf, 424, (WIN_Y + 21) as i32, "KM", &make_alpha_lut(tag, YELLOW));
}

#[allow(clippy::too_many_arguments)]
/// Coolant temperature symbol (thermometer in waves), `cx` = stem centre, `by` = bottom.
/// Drawn only on full redraws.
#[inline(never)]
fn coolant_icon(fb: &mut [u16], cx: i32, by: i32) {
    let (x, y) = (cx as f32, by as f32);
    // stem + bulb
    fill_rect(fb, (cx - 2) as usize, (by - 32) as usize, 4, 22, YELLOW);
    fill_rect(fb, (cx - 4) as usize, (by - 12) as usize, 8, 6, YELLOW);
    // scale ticks
    for k in 0..3 {
        fill_rect(fb, (cx + 3) as usize, (by - 30 + k * 6) as usize, 5, 2, YELLOW);
    }
    // two waves
    for w in 0..2 {
        let wy = y - 4.0 + w as f32 * 5.0;
        let mut px = x - 14.0;
        while px < x + 12.0 {
            draw_tapered_line_aa(fb, px, wy, px + 3.5, wy - 2.0, 0.8, 0.8, YELLOW);
            draw_tapered_line_aa(fb, px + 3.5, wy - 2.0, px + 7.0, wy, 0.8, 0.8, YELLOW);
            px += 7.0;
        }
    }
}

/// VW roundel: yellow ring, dark disc, V and W strokes (backdrop, build time).
#[inline(never)]
fn vw_logo(buf: &mut [u16], bg: u16, cx: i32, cy: i32, r: f32) {
    let _ = bg;
    draw_arc_ring(buf, cx, cy, r, r * 0.84, 0.0, 360.0, YELLOW);
    let (fx, fy) = (cx as f32, cy as f32);
    let hw = r * 0.09;
    let p = |x: f32, y: f32| (fx + x * r, fy + y * r);
    let strokes: [((f32, f32), (f32, f32)); 6] = [
        // V
        (p(-0.50, -0.74), p(0.0, 0.08)),
        (p(0.0, 0.08), p(0.50, -0.74)),
        // W
        (p(-0.84, -0.34), p(-0.40, 0.74)),
        (p(-0.40, 0.74), p(0.0, 0.20)),
        (p(0.0, 0.20), p(0.40, 0.74)),
        (p(0.40, 0.74), p(0.84, -0.34)),
    ];
    for ((x0, y0), (x1, y1)) in strokes {
        draw_tapered_line_aa(buf, x0, y0, x1, y1, hw, hw, YELLOW);
    }
}

fn draw_box_text(fb: &mut [u16], fonts: &DashFonts, x: usize, y: usize, w: usize, h: usize, bg: u16, fg: u16, text: &str) {
    fill_round_rect(fb, x, y, w, h, 4, bg);
    fonts
        .small
        .draw_str_centered_lut(fb, (x + w / 2) as i32, (y + h / 2 + 6) as i32, text, &make_alpha_lut(bg, fg));
}

#[inline(never)]
pub(crate) fn render_frame(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    st: &mut FbState,
    full: bool,
    f: &Frame,
    _cursor: &mut usize,
) {
    let frames = FRAMES.fetch_add(1, Ordering::Relaxed);
    let rpm_max = fonts.rpm_cache.rpm_max.max(1000.0);
    let rpm_shift = fonts.rpm_cache.rpm_shift;
    let x_red = x_at(rpm_shift / rpm_max);

    // ---- RPM bar ----
    let lit = x_at(f.smooth_rpm / rpm_max) as u16;
    let flash_changed = st.bar_flash != f.shift_flash;
    // restoring bar columns from the backdrop can wipe part of the speed window below the bar
    let mut speed_dirty = full;
    if full || flash_changed || st.lcd_bar != lit {
        let prev = if full || flash_changed || st.lcd_bar == u16::MAX { X0 as u16 } else { st.lcd_bar };
        if (lit as i32) < prev as i32 && !full && !flash_changed {
            // shrinking: restore the unlit columns from the backdrop
            let (a, b) = (lit as i32, prev as i32);
            let top = (yb(b as f32) - BAR_H - 1.0).max(0.0) as usize;
            let bot = (yb(a as f32) + 1.0) as usize;
            fonts.bg.fill(fb, a as usize, top, (b - a) as usize, bot - top + 1);
            speed_dirty |= b as usize > SPEED_WIN.0 && bot >= SPEED_WIN.1;
        } else {
            if flash_changed && !full {
                let top = (YB1 - BAR_H - 1.0) as usize;
                fonts.bg.fill(fb, X0 as usize, top, (X1 - X0) as usize, YB0 as usize + 2 - top);
                speed_dirty = true;
            }
            let from = if full || flash_changed { X0 } else { prev as i32 };
            for x in from..lit as i32 {
                let red = x >= x_red;
                let t = (x - X0) as f32 / (X1 - X0) as f32;
                let col = if f.shift_flash {
                    th.flash
                } else if red {
                    RED
                } else if th.rpm_grad {
                    th.rpm_col(t)
                } else {
                    YELLOW
                };
                bar_column(fb, x, col);
            }
        }
        st.lcd_bar = lit;
        st.bar_flash = f.shift_flash;
    }

    // ---- speed ----
    if speed_dirty || st.disp_speed != f.disp_speed {
        let (sx, sy, sw, sh) = SPEED_WIN;
        fonts.bg.fill(fb, sx, sy, sw, sh);
        fill_rect(fb, sx + 8, sy + 3, sw - 16, sh - 6, WIN_GREEN);
        let mut t = StackStr::<8>::new();
        let _ = write!(&mut t, "{}", f.disp_speed.min(999));
        draw_cells(fb, &SPEED_CELLS, t.as_str(), YELLOW);
        st.disp_speed = f.disp_speed;
    }

    // ---- coolant column (falls back to slot 1 when coolant is not among the slots) ----
    let cs = (0..6).find(|&i| f.slot_id(i) == "coolant").unwrap_or(0);
    let col_px = (f.slot_ratio(cs) * (COL_Y1 - COL_Y0) as f32).round() as u16;
    let v0 = f.slot_val(cs);
    if full {
        if cs == 0 && f.slot_id(0) != "coolant" {
            let lut = make_alpha_lut(th.bg, YELLOW);
            fonts.small_bold.draw_str_right_lut(fb, 718, 238, f.slot_label(0), &lut);
        } else {
            coolant_icon(fb, 704, 238);
        }
    }
    if full || st.lcd_col != col_px || st.lcd_col_val != v0 {
        for y in COL_Y0..COL_Y1 {
            let red = y < COL_RED_Y;
            let on = (COL_Y1 - y) as u16 <= col_px;
            let colr = match (red, on) {
                (true, true) => RED,
                (true, false) => MAROON,
                (false, true) => YELLOW,
                (false, false) => GREEN,
            };
            let row = y * LCD_WIDTH;
            fb[row + COL_X..row + COL_X + COL_W].fill(colr);
        }
        fonts.bg.fill(fb, 606, 176, 80, 66);
        let fg = if f.slot_alarm(cs) { RED } else { YELLOW };
        let mut t = StackStr::<16>::new();
        f.slot_text(cs, &mut t);
        fonts.num_md.draw_str_right_lut(fb, 684, 238, t.as_str(), &make_alpha_lut(th.bg, fg));
        fonts.small.draw_str_right_lut(fb, 684, 202, f.slot_unit(cs), &make_alpha_lut(th.bg, LAMP_TXT));
        st.lcd_col = col_px;
        st.lcd_col_val = v0;
    }

    // ---- MFA: cycles through the other 5 slots, jumps to an alarming one ----
    let mut others = [0usize; 5];
    let mut n = 0;
    for i in 0..6 {
        if i != cs && n < 5 {
            others[n] = i;
            n += 1;
        }
    }
    let mut pos = ((frames / MFA_FRAMES) % 5) as usize;
    if let Some(p) = (0..5).find(|&p| f.slot_alarm(others[p])) {
        pos = p;
    }
    let mfa = others[pos] as u8;

    // ---- lamp row + chips ----
    let mut lamps: u16 = 0;
    for i in 0..6 {
        if f.slot_alarm(i) {
            lamps |= 1 << i;
        }
    }
    if f.shift_active {
        lamps |= 1 << 6;
    }
    lamps |= (mfa as u16) << 8 | (cs as u16) << 12;
    if full || st.lcd_lamps != lamps {
        for i in 0..6 {
            let on = lamps & (1 << i) != 0;
            let (bg, fg) = if on { (RED, c(255, 255, 255)) } else { (LAMP_OFF, LAMP_TXT) };
            draw_box_text(fb, fonts, 12 + i * 57, LAMP_Y, 53, LAMP_H, bg, fg, f.slot_label(i));
        }
        for j in 0..5 {
            let x = 446 + j * 58;
            if j == 2 {
                let on = f.shift_active;
                let (bg, fg) = if on { (RED, c(255, 255, 255)) } else { (LAMP_OFF, LAMP_TXT) };
                draw_box_text(fb, fonts, x, LAMP_Y, 48, LAMP_H, bg, fg, "SHIFT");
            } else {
                fill_round_rect(fb, x, LAMP_Y, 48, LAMP_H, 4, LAMP_OFF);
            }
        }
        // MFA box with the shown slot number
        let mx = 446 + 5 * 58;
        fill_round_rect(fb, mx, LAMP_Y, 48, LAMP_H, 4, MFA_BG);
        let lut = make_alpha_lut(MFA_BG, MFA_TXT);
        fonts.small_bold.draw_str_centered_lut(fb, (mx + 24) as i32, (LAMP_Y + 17) as i32, "MFA", &lut);
        let mut t = StackStr::<4>::new();
        let _ = write!(&mut t, "{}", mfa + 1);
        fonts.small_bold.draw_str_centered_lut(fb, (mx + 24) as i32, (LAMP_Y + 34) as i32, t.as_str(), &lut);
        // caption chips above the MFA window
        for (p, &k) in others.iter().enumerate() {
            let x = 325 + p * 58;
            let on = p == pos;
            let (bg, fg) = if on { (c(52, 96, 74), YELLOW) } else { (c(34, 46, 40), c(95, 115, 105)) };
            draw_box_text(fb, fonts, x, CHIP_Y, 56, 24, bg, fg, f.slot_label(k));
        }
        st.lcd_lamps = lamps;
    }

    // ---- MFA window ----
    let mv = f.slot_val(mfa as usize);
    if full || st.lcd_mfa != mfa || st.lcd_mfa_val != mv {
        restore_cells(fb, fonts, &MFA_CELLS);
        let mut t = StackStr::<16>::new();
        f.slot_text(mfa as usize, &mut t);
        draw_cells(fb, &MFA_CELLS, t.as_str(), if f.slot_alarm(mfa as usize) { RED } else { YELLOW });
        st.lcd_mfa = mfa;
        st.lcd_mfa_val = mv;
    }

    // ---- odometer / trip ----
    let odo = (f.odometer_km.max(0.0) as u64).min(999_999);
    if full || st.lcd_odo != odo {
        restore_cells(fb, fonts, &ODO_CELLS);
        let mut t = StackStr::<8>::new();
        let _ = write!(&mut t, "{}", odo);
        draw_cells(fb, &ODO_CELLS, t.as_str(), YELLOW);
        st.lcd_odo = odo;
    }
    let trip = ((f.trip_km.max(0.0) * 10.0).round() as u32).min(99_999);
    if full || st.lcd_trip != trip {
        restore_cells(fb, fonts, &TRIP_CELLS);
        let mut t = StackStr::<8>::new();
        let _ = write!(&mut t, "{}.{}", trip / 10, trip % 10);
        draw_cells(fb, &TRIP_CELLS, t.as_str(), YELLOW);
        st.lcd_trip = trip;
    }

    // ---- digital RPM ----
    if full || st.disp_rpm != f.disp_rpm {
        restore_cells(fb, fonts, &RPM_CELLS);
        let mut t = StackStr::<8>::new();
        let _ = write!(&mut t, "{}", f.disp_rpm.min(9999));
        draw_cells(fb, &RPM_CELLS, t.as_str(), if f.shift_active { RED } else { YELLOW });
        st.disp_rpm = f.disp_rpm;
    }

    // ---- gear letter ----
    if full || st.disp_gear != f.gear || st.shift_active != f.shift_active {
        fonts.bg.fill(fb, 728, WIN_Y - 4, 66, WIN_H + 8);
        let mut t = StackStr::<4>::new();
        let col = match f.gear {
            g if g < 0 => {
                let _ = write!(&mut t, "R");
                RED
            }
            0 => {
                let _ = write!(&mut t, "N");
                YELLOW
            }
            g => {
                let _ = write!(&mut t, "{}", g);
                YELLOW
            }
        };
        let col = if f.shift_active { RED } else { col };
        fonts
            .speed_md
            .draw_str_centered_lut(fb, 761, (WIN_Y + WIN_H) as i32 - 2, t.as_str(), &make_alpha_lut(th.bg, col));
        st.disp_gear = f.gear;
    }
    st.shift_active = f.shift_active;
}
