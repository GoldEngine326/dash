//! Single-Screen Tear-Free Direct RGB565 Renderer (Pinned to Core 1).
//!
//! High-FPS (~49 FPS, 1:1 VSYNC locked) architecture for Waveshare ESP32-S3-Touch-LCD-7:
//! - Eliminates full-screen (`768 KB`) PSRAM clears and redundant card/label redraws by tracking
//!   per-framebuffer (`[FbState; 2]`) dirty state across the two hardware ping-pong buffers.
//! - ECUMASTER ADU-inspired visual language: carbon-weave background, flat segmented RPM bars /
//!   arcs (yellow lit, grey unlit, red redline), heavy italic gear digit, ADU linear gauges with the
//!   value printed inside the bar, and a yellow bottom band.
//! - Updates only the changed column / segment / arc-angle delta each frame (sub-pixel leading edge
//!   on straight bars; angle-sorted precomputed pixel lists for arc gauges — no per-frame trig).
//! - Renders anti-aliased 4-bpp Roboto glyphs via 16-entry RGB565 LUTs (`[u16; 16]`) on opaque
//!   regions — zero PSRAM read-modify-write stalls and zero hardware divisions per pixel.
//! - Keeps all large tables in >512 B heap `Vec`s (placed in 8 MB Octal PSRAM by ESP-IDF), keeping
//!   `ui_core1` stack frames tiny (< 512 B) and preserving internal SRAM for Wi-Fi/NVS/GDMA.

use crate::board::{set_backlight_pct, RgbDisplay, LCD_HEIGHT, LCD_WIDTH};
use crate::can::now_us;
use crate::state::{rgb888_to_565, DashConfig, DashState, MAX_PARAMS};
use std::fmt::{self, Write};
use std::sync::atomic::Ordering;
use std::sync::Arc;

// Roboto (Apache License 2.0) rendered by `tools/gen_fonts.py` — see `fonts/ROBOTO_NOTICE.txt`.
static ROBOTO_GEAR_XL_FNT: &[u8] = include_bytes!("fonts/roboto_gear_xl.fnt");
static ROBOTO_GEAR_ROUND_FNT: &[u8] = include_bytes!("fonts/roboto_gear_round.fnt");
static ROBOTO_SPEED_XL_FNT: &[u8] = include_bytes!("fonts/roboto_speed_xl.fnt");
static ROBOTO_SPEED_FNT: &[u8] = include_bytes!("fonts/roboto_speed.fnt");
static ROBOTO_SMALL_BOLD_FNT: &[u8] = include_bytes!("fonts/roboto_small_bold.fnt");
static ROBOTO_NUM_FNT: &[u8] = include_bytes!("fonts/roboto_num.fnt");
static ROBOTO_NUM_MD_FNT: &[u8] = include_bytes!("fonts/roboto_num_md.fnt");
static ROBOTO_LABEL_FNT: &[u8] = include_bytes!("fonts/roboto_label.fnt");
static ROBOTO_SMALL_FNT: &[u8] = include_bytes!("fonts/roboto_small.fnt");

/// Zero-malloc fixed-capacity ASCII string buffer for real-time text formatting.
#[derive(Clone, Copy)]
pub(crate) struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    #[inline(always)]
    pub(crate) fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    /// Appends `s` transliterating Polish diacritics to ASCII and stripping non-ASCII symbols (e.g. `°`).
    fn push_ascii_sanitized(&mut self, s: &str) {
        for ch in s.chars() {
            if self.len >= N {
                break;
            }
            let ascii = match ch {
                'ą' => 'a',
                'Ą' => 'A',
                'ć' => 'c',
                'Ć' => 'C',
                'ę' => 'e',
                'Ę' => 'E',
                'ł' => 'l',
                'Ł' => 'L',
                'ń' => 'n',
                'Ń' => 'N',
                'ó' => 'o',
                'Ó' => 'O',
                'ś' => 's',
                'Ś' => 'S',
                'ź' | 'ż' => 'z',
                'Ź' | 'Ż' => 'Z',
                '°' => continue,
                c if c.is_ascii() => c,
                _ => continue,
            };
            self.buf[self.len] = ascii as u8;
            self.len += 1;
        }
    }
}

impl<const N: usize> Write for StackStr<N> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let rem = N.saturating_sub(self.len);
        let to_copy = bytes.len().min(rem);
        self.buf[self.len..self.len + to_copy].copy_from_slice(&bytes[..to_copy]);
        self.len += to_copy;
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct GlyphMetrics {
    adv_w: i16,
    ofs_x: i16,
    ofs_y: i16,
    box_w: u16,
    box_h: u16,
    atlas_offset: u32,
}

/// Unpacked 4-bpp (0..=15 alpha) anti-aliased font loaded from an LVGL `.fnt` binary.
/// Backing vectors reside in 8 MB Octal PSRAM so `LvFont` is only 48 bytes on the stack.
pub(crate) struct LvFont {
    ascii_glyphs: Vec<Option<GlyphMetrics>>,
    atlas: Vec<u8>,
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> u32 {
        let mut val = 0u32;
        for _ in 0..n {
            let byte_idx = self.bit_pos >> 3;
            let bit_idx = 7 - (self.bit_pos & 7);
            let b = self.data.get(byte_idx).copied().unwrap_or(0);
            val = (val << 1) | (((b >> bit_idx) & 1) as u32);
            self.bit_pos += 1;
        }
        val
    }

    #[inline]
    fn read_signed(&mut self, n: u8) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = self.read_bits(n) as i32;
        if (v & (1 << (n - 1))) != 0 {
            v - (1 << n)
        } else {
            v
        }
    }
}

#[inline(always)]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline(always)]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

impl LvFont {
    #[inline(never)]
    fn from_fnt_scaled(
        data: &[u8],
        scale_x_num: usize,
        scale_x_den: usize,
        scale_y_num: usize,
        scale_y_den: usize,
    ) -> Self {
        let mut pos = 0usize;
        let mut head: &[u8] = &[];
        let mut cmap_raw: &[u8] = &[];
        let mut loca: &[u8] = &[];
        let mut glyf_raw: &[u8] = &[];

        while pos + 8 <= data.len() {
            let length = read_u32_le(data, pos) as usize;
            if length < 8 || pos + length > data.len() {
                break;
            }
            let tag = &data[pos + 4..pos + 8];
            let chunk_raw = &data[pos..pos + length];
            let chunk_body = &data[pos + 8..pos + length];
            match tag {
                b"head" => head = chunk_body,
                b"cmap" => cmap_raw = chunk_raw,
                b"loca" => loca = chunk_body,
                b"glyf" => glyf_raw = chunk_raw,
                _ => {}
            }
            pos += length;
        }

        let loc_fmt = head[26];
        let adv_fmt = head[28];
        let bpp = head[29];
        let xy_bits = head[30];
        let wh_bits = head[31];
        let adv_bits = head[32];

        let loca_count = read_u32_le(loca, 0) as usize;
        // Allocate > 512 bytes so ESP-IDF places temporary vectors in PSRAM instead of internal SRAM
        let mut offsets = Vec::with_capacity(loca_count.max(256));
        for i in 0..loca_count {
            let off = if loc_fmt == 0 {
                read_u16_le(loca, 4 + i * 2) as usize
            } else {
                read_u32_le(loca, 4 + i * 4) as usize
            };
            offsets.push(off);
        }

        let mut char_to_gid = vec![0usize; 256];
        let cmaps_count = read_u32_le(cmap_raw, 8) as usize;
        for i in 0..cmaps_count {
            let base = 12 + i * 16;
            let data_offset = read_u32_le(cmap_raw, base) as usize;
            let range_start = read_u32_le(cmap_raw, base + 4) as usize;
            let range_len = read_u16_le(cmap_raw, base + 8) as usize;
            let glyph_id_start = read_u16_le(cmap_raw, base + 10) as usize;
            let entries_count = read_u16_le(cmap_raw, base + 12) as usize;
            let fmt_type = read_u16_le(cmap_raw, base + 14);

            if fmt_type == 2 {
                for c in 0..range_len {
                    let cp = range_start + c;
                    if cp < 128 {
                        char_to_gid[cp] = glyph_id_start + c;
                    }
                }
            } else if fmt_type == 3 {
                for j in 0..entries_count {
                    let ofs = read_u16_le(cmap_raw, data_offset + j * 2) as usize;
                    let cp = range_start + ofs;
                    if cp < 128 {
                        char_to_gid[cp] = glyph_id_start + j;
                    }
                }
            }
        }

        // Capacity 128 * 16B = 2048B (> 512B -> PSRAM)
        let mut ascii_glyphs = vec![None; 128];
        let mut atlas = Vec::with_capacity(16384);
        let mut raw_buf = Vec::with_capacity(4096);

        let is_identity = scale_x_num == scale_x_den && scale_y_num == scale_y_den;

        for (cp, &gid) in char_to_gid.iter().take(128).enumerate() {
            if gid == 0 || gid >= offsets.len() {
                continue;
            }
            let start_off = offsets[gid];
            let end_off = if gid + 1 < offsets.len() {
                offsets[gid + 1]
            } else {
                glyf_raw.len()
            };
            if start_off >= end_off || end_off > glyf_raw.len() {
                continue;
            }

            let mut br = BitReader::new(&glyf_raw[start_off..end_off]);
            let mut adv = br.read_bits(adv_bits) as i32;
            if adv_fmt == 1 {
                adv = (adv + 8) >> 4;
            }
            let ox = br.read_signed(xy_bits);
            let oy = br.read_signed(xy_bits);
            let w = br.read_bits(wh_bits) as usize;
            let h = br.read_bits(wh_bits) as usize;

            raw_buf.clear();
            for _ in 0..(w * h) {
                let v = br.read_bits(bpp) as u8;
                let a4 = match bpp {
                    4 => v,
                    2 => v * 5,
                    1 => v * 15,
                    _ => v >> 4,
                };
                raw_buf.push(a4);
            }

            let atlas_offset = atlas.len() as u32;
            let (out_w, out_h, out_adv, out_ox, out_oy) = if is_identity || w == 0 || h == 0 {
                atlas.extend_from_slice(&raw_buf);
                (
                    w,
                    h,
                    ((adv * (scale_x_num as i32) + (scale_x_den as i32 / 2))
                        / (scale_x_den as i32)),
                    ((ox * (scale_x_num as i32)) / (scale_x_den as i32)),
                    ((oy * (scale_y_num as i32)) / (scale_y_den as i32)),
                )
            } else {
                let nw = (w * scale_x_num + scale_x_den / 2).max(1) / scale_x_den;
                let nh = (h * scale_y_num + scale_y_den / 2).max(1) / scale_y_den;
                for ny in 0..nh {
                    let sy_fp = ((ny * 256 + 128) * h) / nh;
                    let sy0 = (sy_fp.saturating_sub(128) >> 8).min(h - 1);
                    let sy1 = (sy0 + 1).min(h - 1);
                    let fy = if sy_fp < 128 { 0 } else { (sy_fp - 128) & 255 };

                    for nx in 0..nw {
                        let sx_fp = ((nx * 256 + 128) * w) / nw;
                        let sx0 = (sx_fp.saturating_sub(128) >> 8).min(w - 1);
                        let sx1 = (sx0 + 1).min(w - 1);
                        let fx = if sx_fp < 128 { 0 } else { (sx_fp - 128) & 255 };

                        let p00 = raw_buf[sy0 * w + sx0] as usize;
                        let p10 = raw_buf[sy0 * w + sx1] as usize;
                        let p01 = raw_buf[sy1 * w + sx0] as usize;
                        let p11 = raw_buf[sy1 * w + sx1] as usize;

                        let top = p00 * (256 - fx) + p10 * fx;
                        let bot = p01 * (256 - fx) + p11 * fx;
                        let val = (top * (256 - fy) + bot * fy + 32768) >> 16;
                        atlas.push((val as u8).min(15));
                    }
                }
                (
                    nw,
                    nh,
                    ((adv * (scale_x_num as i32) + (scale_x_den as i32 / 2))
                        / (scale_x_den as i32)),
                    ((ox * (scale_x_num as i32)) / (scale_x_den as i32)),
                    ((oy * (scale_y_num as i32)) / (scale_y_den as i32)),
                )
            };

            ascii_glyphs[cp] = Some(GlyphMetrics {
                adv_w: out_adv as i16,
                ofs_x: out_ox as i16,
                ofs_y: out_oy as i16,
                box_w: out_w as u16,
                box_h: out_h as u16,
                atlas_offset,
            });
        }

        Self {
            ascii_glyphs,
            atlas,
        }
    }

    #[inline]
    pub(crate) fn measure_str(&self, s: &str) -> i32 {
        let mut width = 0i32;
        for b in s.bytes() {
            if b >= 128 {
                continue;
            }
            if let Some(Some(g)) = self.ascii_glyphs.get(b as usize) {
                width += g.adv_w as i32;
            }
        }
        width
    }

    /// Ultra-fast write-only glyph renderer using a 16-entry pre-blended RGB565 LUT (`bg -> fg`).
    /// Performs zero PSRAM reads and zero divisions per pixel.
    #[inline]
    pub(crate) fn draw_str_lut(&self, fb: &mut [u16], x: i32, base_y: i32, s: &str, lut: &[u16; 16]) {
        self.draw_str_split(fb, x, base_y, s, i32::MAX, lut, lut);
    }

    /// Like `draw_str_lut`, but pixels left of `split_x` use `lut_l` and the rest `lut_r`
    /// (text printed across a bar's lit / unlit boundary). Returns the pen x after the string.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_str_split(
        &self,
        fb: &mut [u16],
        mut x: i32,
        base_y: i32,
        s: &str,
        split_x: i32,
        lut_l: &[u16; 16],
        lut_r: &[u16; 16],
    ) -> i32 {
        for b in s.bytes() {
            if b >= 128 {
                continue;
            }
            let Some(Some(g)) = self.ascii_glyphs.get(b as usize).copied() else {
                continue;
            };
            let gw = g.box_w as i32;
            let gh = g.box_h as i32;
            if gw > 0 && gh > 0 {
                let gx0 = x + (g.ofs_x as i32);
                let gy0 = base_y - (g.ofs_y as i32) - gh;
                let mut atlas_idx = g.atlas_offset as usize;
                let gw_usize = gw as usize;

                for row in 0..gh {
                    let py = gy0 + row;
                    if (py as usize) < LCD_HEIGHT {
                        let fb_row_start = (py as usize) * LCD_WIDTH;
                        let alpha_row = &self.atlas[atlas_idx..atlas_idx + gw_usize];
                        for (col, &a4) in alpha_row.iter().enumerate() {
                            if a4 != 0 {
                                let px = gx0 + (col as i32);
                                if (px as usize) < LCD_WIDTH {
                                    let lut = if px < split_x { lut_l } else { lut_r };
                                    fb[fb_row_start + (px as usize)] = lut[(a4 & 0x0F) as usize];
                                }
                            }
                        }
                    }
                    atlas_idx += gw_usize;
                }
            }
            x += g.adv_w as i32;
        }
        x
    }

    #[inline]
    pub(crate) fn draw_str_centered_lut(
        &self,
        fb: &mut [u16],
        center_x: i32,
        base_y: i32,
        s: &str,
        lut: &[u16; 16],
    ) {
        let w = self.measure_str(s);
        self.draw_str_lut(fb, center_x - w / 2, base_y, s, lut);
    }

    #[inline]
    pub(crate) fn draw_str_right_lut(
        &self,
        fb: &mut [u16],
        right_x: i32,
        base_y: i32,
        s: &str,
        lut: &[u16; 16],
    ) {
        let w = self.measure_str(s);
        self.draw_str_lut(fb, right_x - w, base_y, s, lut);
    }
}

/// Builds a 16-entry RGB565 alpha lookup table (`a4 = 0..=15`) using exact division-free math.
#[inline(always)]
pub(crate) fn make_alpha_lut(bg: u16, fg: u16) -> [u16; 16] {
    let bg_r = (bg >> 11) as u32 & 0x1F;
    let bg_g = (bg >> 5) as u32 & 0x3F;
    let bg_b = bg as u32 & 0x1F;

    let fg_r = (fg >> 11) as u32 & 0x1F;
    let fg_g = (fg >> 5) as u32 & 0x3F;
    let fg_b = fg as u32 & 0x1F;

    let mut lut = [0u16; 16];
    lut[0] = bg;
    let mut a = 1u32;
    while a < 15 {
        let inv = 15 - a;
        // Exact integer `/ 15` for 0..=952 via `((x * 2185) >> 15)`
        let r = ((bg_r * inv + fg_r * a + 7) * 2185) >> 15;
        let g = ((bg_g * inv + fg_g * a + 7) * 2185) >> 15;
        let b = ((bg_b * inv + fg_b * a + 7) * 2185) >> 15;
        lut[a as usize] = ((r as u16) << 11) | ((g as u16) << 5) | (b as u16);
        a += 1;
    }
    lut[15] = fg;
    lut
}

/// Division-free 8-bit (`0..=255`) linear interpolation between two RGB565 colors.
#[inline(always)]
pub(crate) fn lerp_rgb565(c0: u16, c1: u16, t: u8) -> u16 {
    let a = t as u32;
    let inv = 255 - a;

    let r0 = (c0 >> 11) as u32 & 0x1F;
    let g0 = (c0 >> 5) as u32 & 0x3F;
    let b0 = c0 as u32 & 0x1F;

    let r1 = (c1 >> 11) as u32 & 0x1F;
    let g1 = (c1 >> 5) as u32 & 0x3F;
    let b1 = c1 as u32 & 0x1F;

    // Exact integer `/ 255` for 0..65535 via `(((x + 1) * 257) >> 16)`
    let r = ((r0 * inv + r1 * a + 128) * 257) >> 16;
    let g = ((g0 * inv + g1 * a + 128) * 257) >> 16;
    let b = ((b0 * inv + b1 * a + 128) * 257) >> 16;

    ((r as u16) << 11) | ((g as u16) << 5) | (b as u16)
}

/// Scales RGB565 brightness by `factor` (where 256 = 100%).
#[inline(always)]
pub(crate) fn scale_rgb565(c: u16, factor: u32) -> u16 {
    let r = (((c >> 11) as u32 & 0x1F) * factor) >> 8;
    let g = (((c >> 5) as u32 & 0x3F) * factor) >> 8;
    let b = ((c as u32 & 0x1F) * factor) >> 8;
    ((r.min(0x1F) as u16) << 11) | ((g.min(0x3F) as u16) << 5) | (b.min(0x1F) as u16)
}

#[inline]
fn stabilize_u32(prev: u32, raw: f32, deadband: f32) -> u32 {
    let clamped = raw.max(0.0);
    if (clamped - (prev as f32)).abs() >= (0.5 + deadband) {
        clamped.round() as u32
    } else {
        prev
    }
}

/// OEM-style digital RPM stabilizer: quantizes digital text readout to clean 10-RPM increments
/// with hysteresis while the top ribbon bar renders continuous 1-RPM sub-pixel motion.
#[inline]
fn stabilize_rpm_10(prev: u32, raw: f32) -> u32 {
    let clamped = raw.max(0.0);
    if (clamped - (prev as f32)).abs() >= 7.5 {
        ((clamped * 0.1).round() as u32) * 10
    } else {
        prev
    }
}

#[inline]
fn stabilize_i32(prev: i32, raw: f32, deadband: f32) -> i32 {
    if (raw - (prev as f32)).abs() >= (0.5 + deadband) {
        raw.round() as i32
    } else {
        prev
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotBarKind {
    Egt,
    TempC,
    PressKpa,
    Afr,
    BoostKpa,
    MapKpa,
    Volt,
    Pct,
    Generic,
}

#[derive(Clone, Copy)]
struct ResolvedSlot {
    param_idx: usize,
    label: StackStr<12>,
    unit: StackStr<8>,
    decimals: u8,
    is_egt: bool,
    bar_kind: SlotBarKind,
    /// Warning thresholds pre-scaled to the slot's integer display units (`value * 10^decimals`),
    /// so the per-frame check is a plain integer comparison.
    warn_lo: Option<i32>,
    warn_hi: Option<i32>,
}

/// Converts a physical threshold to the slot's scaled integer units (done once per config change).
#[inline(never)]
fn scale_threshold(v: Option<f32>, decimals: u8) -> Option<i32> {
    let v = v?;
    if !v.is_finite() {
        return None;
    }
    let mul = match decimals {
        1 => 10.0f32,
        2 => 100.0f32,
        _ => 1.0f32,
    };
    Some((v * mul).round().clamp(-2.0e9, 2.0e9) as i32)
}

impl ResolvedSlot {
    /// `true` when the scaled value is outside the user's warning thresholds.
    #[inline]
    fn out_of_range(&self, scaled_val: i32) -> bool {
        if self.param_idx == usize::MAX {
            return false;
        }
        self.warn_lo.is_some_and(|lo| scaled_val < lo) || self.warn_hi.is_some_and(|hi| scaled_val > hi)
    }
}

fn classify_slot_bar(id: &str, unit: &str) -> SlotBarKind {
    match id {
        "egt" | "egt1" | "egt2" | "egt3" | "egt4" | "egt5" | "egt6" | "egt7" | "egt8" => SlotBarKind::Egt,
        "coolant" | "oil_temp" | "iat" => SlotBarKind::TempC,
        "oil_press" | "fuel_press" => SlotBarKind::PressKpa,
        "afr" => SlotBarKind::Afr,
        "boost" => SlotBarKind::BoostKpa,
        "map" => SlotBarKind::MapKpa,
        "vbat" => SlotBarKind::Volt,
        "fuel_level" => SlotBarKind::Pct,
        _ => match unit {
            "%" => SlotBarKind::Pct,
            "V" | "v" => SlotBarKind::Volt,
            "C" | "°C" => SlotBarKind::TempC,
            "kPa" | "kpa" | "bar" | "PSI" | "psi" => SlotBarKind::PressKpa,
            _ => SlotBarKind::Generic,
        },
    }
}

fn resolve_slots(cfg: &DashConfig) -> [ResolvedSlot; 6] {
    core::array::from_fn(|i| {
        let slot_id = cfg.slots[i].as_str();
        if let Some((idx, param)) = cfg
            .params
            .iter()
            .enumerate()
            .find(|(_, p)| p.id == slot_id)
        {
            let mut label = StackStr::<12>::new();
            label.push_ascii_sanitized(&param.label);
            if label.len == 0 {
                label.push_ascii_sanitized("PARAM");
            }
            let mut unit = StackStr::<8>::new();
            unit.push_ascii_sanitized(&param.unit);
            let decimals = param.decimals.min(2);
            ResolvedSlot {
                param_idx: idx.min(MAX_PARAMS - 1),
                label,
                unit,
                decimals,
                // Combined EGT follows the global EGT alarm; each cylinder tile turns red on its own
                // when it passes the EGT alarm limit (unless it has its own upper threshold).
                is_egt: param.id == "egt",
                bar_kind: classify_slot_bar(&param.id, &param.unit),
                warn_lo: scale_threshold(param.warn_lo, decimals),
                warn_hi: scale_threshold(
                    if crate::state::egt_channel_index(&param.id).is_some() {
                        param.warn_hi.or(Some(cfg.egt_alarm_c as f32))
                    } else {
                        param.warn_hi
                    },
                    decimals,
                ),
            }
        } else {
            let mut label = StackStr::<12>::new();
            label.push_ascii_sanitized(slot_id);
            if label.len == 0 {
                label.push_ascii_sanitized("--");
            }
            ResolvedSlot {
                param_idx: usize::MAX,
                label,
                unit: StackStr::<8>::new(),
                decimals: 0,
                is_egt: false,
                bar_kind: SlotBarKind::Generic,
                warn_lo: None,
                warn_hi: None,
            }
        }
    })
}

// ============================================================================
// ECUMASTER ADU-style theme & caches
// ============================================================================

/// Colours used by every layout, derived from the user-editable `DashConfig` palette:
/// `bg` = background, `primary` = lit segments / accent band (ECUMASTER yellow),
/// `warning` = redline / alarms, `text` = digits & scale, `panel` = unlit segments & bar tracks.
#[derive(Clone, Copy)]
pub(crate) struct Theme {
    pub(crate) bg: u16,
    pub(crate) face: u16,
    pub(crate) text: u16,
    pub(crate) dim: u16,
    pub(crate) line: u16,
    pub(crate) accent: u16,
    pub(crate) warn: u16,
    pub(crate) unlit: u16,
    pub(crate) unlit_red: u16,
    pub(crate) flash: u16,
    /// RPM colour gradient (low -> high below the shift point), off = plain accent
    pub(crate) rpm_grad: bool,
    pub(crate) rpm_lo: u16,
    pub(crate) rpm_hi: u16,
    /// `DashConfig::bg_style`
    pub(crate) bg_style: u8,
}

#[inline]
fn luma565(c: u16) -> u32 {
    let r = ((c >> 11) & 0x1F) as u32 * 255 / 31;
    let g = ((c >> 5) & 0x3F) as u32 * 255 / 63;
    let b = (c & 0x1F) as u32 * 255 / 31;
    (r * 77 + g * 150 + b * 29) >> 8
}

/// Black ink on bright fills (yellow / grey bars), white ink on dark fills.
#[inline]
pub(crate) fn ink_for(fill: u16) -> u16 {
    if luma565(fill) >= 128 {
        rgb888_to_565(14, 14, 14)
    } else {
        dim_white()
    }
}

/// Brightness factor for text and white ink (256 = 100 %), set by `dimmed_cfg`.
/// Text dims more gently than the rest of the screen so it stays easy to read.
static TEXT_DIM: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(256);

/// Any fixed text colour at the current brightness.
#[inline]
pub(crate) fn dim_text(c: u16) -> u16 {
    scale_rgb565(c, TEXT_DIM.load(Ordering::Relaxed))
}

/// White text / ink at the current brightness.
#[inline]
pub(crate) fn dim_white() -> u16 {
    scale_rgb565(0xFFFF, TEXT_DIM.load(Ordering::Relaxed))
}

impl Theme {
    fn from_cfg(cfg: &DashConfig) -> Self {
        let bg = cfg.bg_color_rgb565;
        let text = cfg.text_color_rgb565;
        // Original layouts keep the bright grey unlit segments; the new ones use a darker grey
        let unlit = if crate::designs::is_original(cfg.display_design) {
            cfg.panel_color_rgb565
        } else {
            lerp_rgb565(bg, cfg.panel_color_rgb565, 120)
        };
        let warn = cfg.warning_color_rgb565;
        Self {
            bg,
            face: scale_rgb565(bg, 110),
            text,
            dim: lerp_rgb565(bg, text, 150),
            line: lerp_rgb565(bg, text, 215),
            accent: cfg.primary_color_rgb565,
            warn,
            unlit,
            unlit_red: lerp_rgb565(scale_rgb565(unlit, 120), warn, 70),
            flash: lerp_rgb565(warn, 0xFFFF, 80),
            rpm_grad: cfg.rpm_gradient,
            rpm_lo: cfg.rpm_color_lo_rgb565,
            rpm_hi: cfg.rpm_color_hi_rgb565,
            bg_style: cfg.bg_style,
        }
    }

    /// Lit RPM colour at `t` = position on the RPM scale (0 = idle, 1 = max). Accent when off.
    #[inline]
    pub(crate) fn rpm_col(&self, t: f32) -> u16 {
        if self.rpm_grad {
            lerp_rgb565(self.rpm_lo, self.rpm_hi, (t.clamp(0.0, 1.0) * 255.0) as u8)
        } else {
            self.accent
        }
    }
}

/// Full-screen static background of the active layout (carbon weave + layout decorations such as
/// the Digital HUD diagonal stripe or the Racing GT accent panel), kept in PSRAM (768 KB) so any
/// rectangle can be restored with plain `memcpy`s during partial redraws.
const BG_PERIOD: usize = 8;

pub(crate) struct Backdrop {
    buf: Vec<u16>,
    /// `(config generation, display design)` the buffer was rendered for.
    key: (u32, u8),
}

impl Backdrop {
    #[inline(never)]
    fn new() -> Self {
        Self {
            buf: vec![0u16; LCD_WIDTH * LCD_HEIGHT],
            key: (u32::MAX, u8::MAX),
        }
    }

    #[inline(never)]
    fn build(&mut self, th: &Theme, design: u8, key: (u32, u8)) {
        let style = match th.bg_style {
            0 if crate::designs::is_original(design) => 2,
            0 => 1,
            s => s,
        };
        match style {
            2 => self.carbon(th.bg),
            3..=5 | 7..=10 => self.periodic_relief(th.bg, style),
            6 => self.tunnel(th.bg),
            11 => self.neon_floor(th.bg, th.accent),
            12 => self.low_poly(th.bg),
            13 => self.wire_terrain(th.bg, th.accent),
            14 => self.planet(th.bg, th.accent),
            15 => self.warp(th.bg, th.accent),
            16 => self.cubes(th.bg, th.accent),
            _ => self.buf.fill(th.bg),
        }
        crate::designs::decorate_backdrop(design, &mut self.buf, th);
        self.key = key;
    }

    /// 2x2 twill: 4 px fibre bundles alternating horizontal / vertical (original layouts).
    #[inline(never)]
    fn carbon(&mut self, bg: u16) {
        const RAMP: [u8; 4] = [0, 9, 14, 6];
        for ty in 0..BG_PERIOD {
            for x in 0..LCD_WIDTH {
                let horiz = (((x >> 2) ^ (ty >> 2)) & 1) == 0;
                let t = if horiz { RAMP[ty & 3] } else { RAMP[x & 3] };
                self.buf[ty * LCD_WIDTH + x] = lerp_rgb565(bg, 0xFFFF, t);
            }
        }
        for y in BG_PERIOD..LCD_HEIGHT {
            let src = (y % BG_PERIOD) * LCD_WIDTH;
            self.buf.copy_within(src..src + LCD_WIDTH, y * LCD_WIDTH);
        }
    }

    /// Embossed textures lit from the top-left, computed once per tile period and repeated
    /// (built only on config changes, never per frame). Signed shade: + highlight, - shadow.
    #[inline(never)]
    fn periodic_relief(&mut self, bg: u16, style: u8) {
        let (pw, ph) = match style {
            3 => (28usize, 48usize), // honeycomb: inradius 7 px, rows 12 px apart
            4 => (10, 10),           // perforated metal
            7 => (24, 36),           // isometric cubes
            8 => (16, 16),           // corrugated sheet
            9 => (16, 16),           // pyramid studs
            10 => (14, 14),          // spheres
            _ => (24, 24),           // diamond plate
        };
        // Light from the top-left (unit vector pointing towards the light)
        let (lx, ly) = (-0.7071f32, -0.7071f32);
        for ty in 0..ph {
            for tx in 0..pw {
                let (x, y) = (tx as f32 + 0.5, ty as f32 + 0.5);
                let shade: f32 = match style {
                    3 => hex_shade(x, y, lx, ly),
                    4 => {
                        // round hole: inner wall facing the light is in shadow, the far wall lit
                        let (dx, dy) = (x - 5.0, y - 5.0);
                        let d2 = dx * dx + dy * dy;
                        if d2 < 9.0 {
                            let d = d2.sqrt().max(0.01);
                            let wall = (dx * lx + dy * ly) / d; // >0 = wall nearer the light
                            -0.55 - 0.45 * wall * (d / 3.0)
                        } else if d2 < 12.25 {
                            0.25 // rim catches the light
                        } else {
                            0.0
                        }
                    }
                    7 => cube_shade(x, y),
                    8 => {
                        // horizontal ridges: slope facing up is lit, facing down in shadow
                        let ph = (y / 16.0) * core::f32::consts::TAU;
                        -ph.sin() * 0.75
                    }
                    9 => pyramid_shade(x, y),
                    10 => sphere_shade(x, y),
                    _ => diamond_shade(x, y, lx, ly),
                };
                let c = if shade >= 0.0 {
                    lerp_rgb565(bg, 0xFFFF, (shade * 34.0) as u8)
                } else {
                    lerp_rgb565(bg, 0x0000, (-shade * 150.0) as u8)
                };
                self.buf[ty * LCD_WIDTH + tx] = c;
            }
            for x in pw..LCD_WIDTH {
                self.buf[ty * LCD_WIDTH + x] = self.buf[ty * LCD_WIDTH + x % pw];
            }
        }
        for y in ph..LCD_HEIGHT {
            let src = (y % ph) * LCD_WIDTH;
            self.buf.copy_within(src..src + LCD_WIDTH, y * LCD_WIDTH);
        }
        self.vignette();
    }

    /// Perspective tunnel: wall grid (frames evenly spaced in depth + lines running towards the
    /// vanishing point), brighter near the viewer and fading into the distance.
    #[inline(never)]
    fn tunnel(&mut self, bg: u16) {
        const VX: f32 = 400.0;
        const VY: f32 = 210.0;
        const HW: f32 = 400.0;
        for y in 0..LCD_HEIGHT {
            for x in 0..LCD_WIDTH {
                let dx = (x as f32 + 0.5 - VX) / HW;
                let dy = (y as f32 + 0.5 - VY) / HW;
                let (adx, ady) = (dx.abs(), dy.abs());
                let m = adx.max(ady).max(1e-3);
                // Depth frames: z = 1/m, one every 0.5 depth units; distance in screen px
                let fz = (1.0 / m / 0.5).fract();
                let d_frame = (0.5 - (fz - 0.5).abs()) * 0.5 * m * m * HW;
                // Lines along the walls towards the vanishing point, 6 per wall half
                let w = if ady >= adx { dx / ady } else { dy / adx };
                let fw = (w * 6.0).fract().abs();
                let d_line = (0.5 - (fw - 0.5).abs()) / 6.0 * m * HW;
                // Corner seams
                let d_seam = (adx - ady).abs() * HW;
                let d = d_frame.min(d_line).min(d_seam * 0.8);
                let line = (1.2 - d).clamp(0.0, 1.0);
                // Near walls (large m) bright, far ones fade; the far end itself is darker
                let near = (m * 1.6).min(1.0);
                let base = lerp_rgb565(0x0000, bg, (150.0 + 105.0 * near) as u8);
                self.buf[y * LCD_WIDTH + x] = lerp_rgb565(base, 0xFFFF, (line * 30.0 * near) as u8);
            }
        }
    }

    /// Synthwave floor: perspective grid in the accent colour below a glowing horizon.
    #[inline(never)]
    fn neon_floor(&mut self, bg: u16, accent: u16) {
        const HY: f32 = 190.0;
        for y in 0..LCD_HEIGHT {
            let yf = y as f32 + 0.5;
            for x in 0..LCD_WIDTH {
                let xf = x as f32 + 0.5 - 400.0;
                let c = if yf < HY {
                    // sky: faint glow rising from the horizon
                    let g = ((1.0 - (HY - yf) / 120.0).max(0.0)).powi(2);
                    lerp_rgb565(bg, accent, (g * 40.0) as u8)
                } else {
                    let dy = yf - HY;
                    // depth Z = 600 / dy (a line every 1 unit); world X = x / dy (a line every 0.3)
                    let zf = (600.0 / dy).fract();
                    let d_across = (0.5 - (zf - 0.5).abs()) * dy * dy / 600.0;
                    let xw = xf / dy / 0.3;
                    let xr = (xw - xw.round()).abs();
                    let d_along = xr * 0.3 * dy;
                    let line = (1.3 - d_across.min(d_along)).clamp(0.0, 1.0);
                    let near = (dy / 200.0).min(1.0);
                    let floor = lerp_rgb565(bg, 0x0000, (90.0 * (1.0 - near)) as u8);
                    let glow = if dy < 3.0 { 1.0 } else { line * (0.35 + 0.65 * near) };
                    lerp_rgb565(floor, accent, (glow * 150.0) as u8)
                };
                self.buf[y * LCD_WIDTH + x] = c;
            }
        }
    }

    /// Low-poly facets: 40 px cells split into two triangles along a random diagonal, each with
    /// its own pseudo-random tilt towards / away from the light.
    #[inline(never)]
    fn low_poly(&mut self, bg: u16) {
        const C: usize = 40;
        let hash = |i: u32, j: u32, k: u32| -> f32 {
            let mut h = i.wrapping_mul(0x9E37_79B1) ^ j.wrapping_mul(0x85EB_CA77) ^ k.wrapping_mul(0xC2B2_AE3D);
            h ^= h >> 15;
            h = h.wrapping_mul(0x2C1B_3C6D);
            h ^= h >> 12;
            (h & 0xFFFF) as f32 / 65535.0
        };
        for y in 0..LCD_HEIGHT {
            for x in 0..LCD_WIDTH {
                let (i, j) = ((x / C) as u32, (y / C) as u32);
                let (u, v) = ((x % C) as f32 / C as f32, (y % C) as f32 / C as f32);
                let flip = hash(i, j, 7) > 0.5;
                let tri = if flip { u + v > 1.0 } else { u > v };
                let shade = (hash(i, j, tri as u32) - 0.45) * 0.9;
                // thin facet edges catch a little light
                let edge = if flip { (u + v - 1.0).abs() } else { (u - v).abs() };
                let shade = if edge * C as f32 * 0.7 < 0.7 || u * (C as f32) < 1.0 || v * (C as f32) < 1.0 {
                    shade + 0.25
                } else {
                    shade
                };
                self.buf[y * LCD_WIDTH + x] = if shade >= 0.0 {
                    lerp_rgb565(bg, 0xFFFF, (shade * 40.0) as u8)
                } else {
                    lerp_rgb565(bg, 0x0000, (-shade * 170.0) as u8)
                };
            }
        }
        self.vignette();
    }

    /// Blends `col` into one pixel with weight `a` (0..255); clipped to the screen.
    #[inline]
    fn plot(&mut self, x: i32, y: i32, col: u16, a: u8) {
        if x >= 0 && y >= 0 && (x as usize) < LCD_WIDTH && (y as usize) < LCD_HEIGHT {
            let i = y as usize * LCD_WIDTH + x as usize;
            self.buf[i] = lerp_rgb565(self.buf[i], col, a);
        }
    }

    /// Simple DDA line (scene backgrounds, built once).
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, col: u16, a: u8) {
        let n = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as i32;
        if n > 4000 {
            return;
        }
        for k in 0..=n {
            let t = k as f32 / n as f32;
            self.plot((x0 + (x1 - x0) * t) as i32, (y0 + (y1 - y0) * t) as i32, col, a);
        }
    }

    /// Hashed pseudo-random 0..1 (deterministic, for scene layout).
    fn rnd(k: u32) -> f32 {
        let mut h = k.wrapping_mul(0x9E37_79B1) ^ 0x5bd1_e995;
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        (h & 0xFFFF) as f32 / 65535.0
    }

    /// Wireframe wave landscape seen in perspective, fading into the distance.
    #[inline(never)]
    fn wire_terrain(&mut self, bg: u16, accent: u16) {
        const HY: f32 = 150.0;
        const F: f32 = 420.0;
        const H: f32 = 2.4;
        for y in 0..LCD_HEIGHT {
            let g = (1.0 - (y as f32 - HY).abs() / 140.0).max(0.0);
            let c = lerp_rgb565(bg, accent, (g * g * 26.0) as u8);
            self.buf[y * LCD_WIDTH..(y + 1) * LCD_WIDTH].fill(c);
        }
        let hgt = |x: f32, z: f32| 0.9 * (0.45 * x + 0.3 * z).sin() + 0.7 * (0.3 * z - 0.2 * x).cos();
        let proj = |x: f32, z: f32| (400.0 + x / z * F, HY + (H - hgt(x, z)) / z * F);
        let (z0, z1, dz) = (1.6f32, 40.0f32, 0.8f32);
        let (x0, x1, dx) = (-34.0f32, 34.0f32, 1.6f32);
        let mut z = z0;
        while z < z1 {
            let a = ((1.0 - z / z1) * 150.0) as u8;
            let mut x = x0;
            while x < x1 {
                let (ax, ay) = proj(x, z);
                let (bx, by) = proj(x + dx, z);
                let (cx, cy) = proj(x, z + dz);
                self.line(ax, ay, bx, by, accent, a);
                self.line(ax, ay, cx, cy, accent, a);
                x += dx;
            }
            z += dz;
        }
    }

    /// Big lit planet rising from the bottom-right with an atmosphere glow, on a star field.
    #[inline(never)]
    fn planet(&mut self, bg: u16, accent: u16) {
        const CX: f32 = 600.0;
        const CY: f32 = 560.0;
        const R: f32 = 400.0;
        let space = lerp_rgb565(bg, 0x0000, 90);
        self.buf.fill(space);
        for k in 0..260u32 {
            let x = (Self::rnd(k * 3) * LCD_WIDTH as f32) as i32;
            let y = (Self::rnd(k * 3 + 1) * LCD_HEIGHT as f32) as i32;
            let b = (40.0 + Self::rnd(k * 3 + 2) * 150.0) as u8;
            self.plot(x, y, 0xFFFF, b);
        }
        let (lx, ly, lz) = (-0.62f32, -0.62, 0.48);
        let surface = lerp_rgb565(bg, accent, 120);
        for y in 0..LCD_HEIGHT {
            for x in 0..LCD_WIDTH {
                let (dx, dy) = ((x as f32 + 0.5 - CX) / R, (y as f32 + 0.5 - CY) / R);
                let d2 = dx * dx + dy * dy;
                let i = y * LCD_WIDTH + x;
                if d2 < 1.0 {
                    let nz = (1.0 - d2).sqrt();
                    let lam = (dx * lx + dy * ly + nz * lz).max(0.0);
                    // latitude bands, bent by the sphere
                    let band = (dy * 5.0 + dx * 0.8).sin() * 0.05;
                    let k = (lam * 0.95 + band + 0.04).clamp(0.0, 1.0);
                    let lit = lerp_rgb565(0x0000, surface, (k * 255.0) as u8);
                    // anti-aliased limb
                    let edge = ((1.0 - d2.sqrt()) * R).min(1.0);
                    self.buf[i] = lerp_rgb565(self.buf[i], lit, (edge * 255.0) as u8);
                } else {
                    let d = (d2.sqrt() - 1.0) * R;
                    if d < 26.0 {
                        let lam = ((dx * lx + dy * ly) / d2.sqrt()).max(0.0);
                        let g = (1.0 - d / 26.0).powi(2) * (0.25 + 0.75 * lam);
                        self.buf[i] = lerp_rgb565(self.buf[i], accent, (g * 170.0) as u8);
                    }
                }
            }
        }
    }

    /// Hyperspace: star streaks flying out of the centre, longer and brighter when closer.
    #[inline(never)]
    fn warp(&mut self, bg: u16, accent: u16) {
        const CX: f32 = 400.0;
        const CY: f32 = 210.0;
        self.buf.fill(lerp_rgb565(bg, 0x0000, 70));
        for y in 0..LCD_HEIGHT {
            for x in 0..LCD_WIDTH {
                let (dx, dy) = (x as f32 - CX, y as f32 - CY);
                let g = (1.0 - (dx * dx + dy * dy).sqrt() / 220.0).max(0.0);
                if g > 0.0 {
                    let i = y * LCD_WIDTH + x;
                    self.buf[i] = lerp_rgb565(self.buf[i], accent, (g * g * 60.0) as u8);
                }
            }
        }
        for k in 0..520u32 {
            let ang = Self::rnd(k * 4) * core::f32::consts::TAU;
            let z = Self::rnd(k * 4 + 1); // 0 = near, 1 = far
            let r0 = 30.0 + (1.0 - z) * (1.0 - z) * 520.0;
            let len = 6.0 + (1.0 - z) * 70.0;
            let (c, s) = (ang.cos(), ang.sin());
            let col = if Self::rnd(k * 4 + 2) > 0.7 { accent } else { 0xFFFF };
            let a = (60.0 + (1.0 - z) * 190.0) as u8;
            self.line(CX + c * r0, CY + s * r0, CX + c * (r0 + len), CY + s * (r0 + len), col, a);
        }
    }

    /// Floating shaded cubes at different depths (flat-shaded faces, fog, accent edges).
    #[inline(never)]
    fn cubes(&mut self, bg: u16, accent: u16) {
        const F: f32 = 520.0;
        const CX: f32 = 400.0;
        const CY: f32 = 230.0;
        let back = lerp_rgb565(bg, 0x0000, 60);
        for y in 0..LCD_HEIGHT {
            let c = lerp_rgb565(back, bg, (255 * y / LCD_HEIGHT) as u8);
            self.buf[y * LCD_WIDTH..(y + 1) * LCD_WIDTH].fill(c);
        }
        // (x, y, z, size, rotation around Y, rotation around X), far ones first
        const CUBES: [(f32, f32, f32, f32, f32, f32); 9] = [
            (-7.0, -3.0, 26.0, 1.3, 0.5, 0.4),
            (8.0, -4.0, 24.0, 1.2, 1.1, 0.6),
            (1.5, 3.5, 22.0, 1.1, 0.2, 0.9),
            (-10.0, 3.5, 19.0, 1.0, 0.9, 0.3),
            (9.5, 3.0, 17.0, 1.0, 0.4, 1.0),
            (-4.0, -3.5, 15.0, 0.8, 1.3, 0.5),
            (4.5, -1.5, 13.0, 0.7, 0.7, 0.8),
            (-8.0, 0.5, 11.0, 0.7, 0.3, 0.6),
            (7.5, 3.5, 10.0, 0.6, 1.0, 0.2),
        ];
        const FACES: [[usize; 4]; 6] = [[0, 1, 2, 3], [5, 4, 7, 6], [4, 0, 3, 7], [1, 5, 6, 2], [4, 5, 1, 0], [3, 2, 6, 7]];
        let (lx, ly, lz) = (-0.5f32, -0.7, -0.5);
        for &(px, py, pz, sz, ry, rx) in CUBES.iter() {
            let (sy, cy) = ry.sin_cos();
            let (sx, cx) = rx.sin_cos();
            let mut v = [(0.0f32, 0.0f32, 0.0f32); 8];
            for (k, vk) in v.iter_mut().enumerate() {
                // order: 0(-,-,-) 1(+,-,-) 2(+,+,-) 3(-,+,-) 4..7 same with +z
                let (x, y) = match k & 3 {
                    0 => (-sz, -sz),
                    1 => (sz, -sz),
                    2 => (sz, sz),
                    _ => (-sz, sz),
                };
                let z = if k & 4 == 0 { -sz } else { sz };
                // rotate around Y then X
                let (x1, z1) = (x * cy + z * sy, -x * sy + z * cy);
                let (y2, z2) = (y * cx - z1 * sx, y * sx + z1 * cx);
                *vk = (x1 + px, y2 + py, z2 + pz);
            }
            let fog = ((pz - 5.0) / 20.0).clamp(0.0, 1.0);
            let base = lerp_rgb565(lerp_rgb565(bg, 0xFFFF, 46), bg, (fog * 200.0) as u8);
            for f in FACES.iter() {
                let (a, b, c) = (v[f[0]], v[f[1]], v[f[2]]);
                let (ux, uy, uz) = (b.0 - a.0, b.1 - a.1, b.2 - a.2);
                let (wx, wy, wz) = (c.0 - a.0, c.1 - a.1, c.2 - a.2);
                let (nx, ny, nz) = (uy * wz - uz * wy, uz * wx - ux * wz, ux * wy - uy * wx);
                // visible if facing the camera (camera at origin)
                if nx * a.0 + ny * a.1 + nz * a.2 >= 0.0 {
                    continue;
                }
                let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                let lam = ((nx * lx + ny * ly + nz * lz) / nl).max(0.0);
                let col = lerp_rgb565(lerp_rgb565(base, 0x0000, 150), lerp_rgb565(base, 0xFFFF, 60), (lam * 255.0) as u8);
                let pts: [(f32, f32); 4] = core::array::from_fn(|k| {
                    let p = v[f[k]];
                    (CX + p.0 / p.2 * F, CY + p.1 / p.2 * F)
                });
                self.fill_quad(&pts, col);
                let ea = (150.0 * (1.0 - fog)) as u8;
                for k in 0..4 {
                    let (p, q) = (pts[k], pts[(k + 1) % 4]);
                    self.line(p.0, p.1, q.0, q.1, accent, ea);
                }
            }
        }
    }

    /// Fills a convex quad (any winding) with a flat colour.
    fn fill_quad(&mut self, p: &[(f32, f32); 4], col: u16) {
        let x0 = p.iter().map(|q| q.0).fold(f32::MAX, f32::min).max(0.0) as i32;
        let x1 = p.iter().map(|q| q.0).fold(f32::MIN, f32::max).min(LCD_WIDTH as f32 - 1.0) as i32;
        let y0 = p.iter().map(|q| q.1).fold(f32::MAX, f32::min).max(0.0) as i32;
        let y1 = p.iter().map(|q| q.1).fold(f32::MIN, f32::max).min(LCD_HEIGHT as f32 - 1.0) as i32;
        let area: f32 = (0..4).map(|k| { let (a, b) = (p[k], p[(k + 1) % 4]); a.0 * b.1 - b.0 * a.1 }).sum();
        let sgn = if area >= 0.0 { 1.0 } else { -1.0 };
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let inside = (0..4).all(|k| {
                    let (a, b) = (p[k], p[(k + 1) % 4]);
                    ((b.0 - a.0) * (fy - a.1) - (b.1 - a.1) * (fx - a.0)) * sgn >= 0.0
                });
                if inside {
                    self.buf[y as usize * LCD_WIDTH + x as usize] = col;
                }
            }
        }
    }

    /// Soft dark corners so the textured surface looks lit from the centre.
    #[inline(never)]
    fn vignette(&mut self) {
        for y in 0..LCD_HEIGHT {
            let dy = (y as f32 - 240.0) / 240.0;
            for x in 0..LCD_WIDTH {
                let dx = (x as f32 - 400.0) / 400.0;
                let r2 = dx * dx + dy * dy;
                if r2 > 0.35 {
                    let k = ((r2 - 0.35) * 70.0).min(110.0) as u8;
                    let i = y * LCD_WIDTH + x;
                    self.buf[i] = lerp_rgb565(self.buf[i], 0x0000, k);
                }
            }
        }
    }

    #[inline]
    fn blit_all(&self, fb: &mut [u16]) {
        fb.copy_from_slice(&self.buf);
    }

    #[inline]
    pub(crate) fn fill(&self, fb: &mut [u16], x: usize, y: usize, w: usize, h: usize) {
        let x_end = (x + w).min(LCD_WIDTH);
        let y_end = (y + h).min(LCD_HEIGHT);
        if x >= x_end || y >= y_end {
            return;
        }
        for row in y..y_end {
            let o = row * LCD_WIDTH;
            fb[o + x..o + x_end].copy_from_slice(&self.buf[o + x..o + x_end]);
        }
    }
}

/// Honeycomb relief (pointy-top hexes, inradius 7 px, 1 px dark gaps, bevelled edges).
fn hex_shade(x: f32, y: f32, lx: f32, ly: f32) -> f32 {
    const A: f32 = 7.0;
    const ROW: f32 = 12.0;
    let row = (y / ROW).round() as i32;
    let mut best = (f32::MAX, 0.0f32, 0.0f32);
    for r in (row - 1)..=(row + 1) {
        let off = if r.rem_euclid(2) == 1 { A } else { 0.0 };
        let col = ((x - off) / (2.0 * A)).round() as i32;
        for c in (col - 1)..=(col + 1) {
            let cx = c as f32 * 2.0 * A + off;
            let cy = r as f32 * ROW;
            let (dx, dy) = (x - cx, y - cy);
            let d2 = dx * dx + dy * dy;
            if d2 < best.0 {
                best = (d2, dx, dy);
            }
        }
    }
    let (_, dx, dy) = best;
    // Distance to the hex edge along the closest of the 6 edge normals
    let mut h = 0.0f32;
    let mut n = (1.0f32, 0.0f32);
    for k in 0..6 {
        let a = (k as f32) * core::f32::consts::FRAC_PI_3;
        let (nx, ny) = (a.cos(), a.sin());
        let p = dx * nx + dy * ny;
        if p > h {
            h = p;
            n = (nx, ny);
        }
    }
    let edge = A - h; // 0 at the hex border
    if edge < 0.9 {
        -0.9 // gap between cells
    } else if edge < 2.6 {
        // bevel: faces towards the light are bright, away dark
        let lit = n.0 * lx + n.1 * ly;
        lit * 0.9
    } else {
        0.08 - 0.04 * (dy / A) // flat top, very slightly brighter at the top
    }
}

/// Tumbling blocks: 2:1 isometric cubes, light top face, mid left face, dark right face.
fn cube_shade(x: f32, y: f32) -> f32 {
    let mut best = (f32::MAX, 0.0f32, 0.0f32);
    for r in -1..=2i32 {
        let off = if r.rem_euclid(2) == 1 { 12.0 } else { 0.0 };
        for c in -1..=2i32 {
            let (cx, cy) = (c as f32 * 24.0 + off, r as f32 * 18.0);
            let (dx, dy) = (x - cx, y - cy);
            let n = (dx.abs() / 12.0).max((dy.abs() + dx.abs() * 0.5) / 12.0);
            if n < best.0 {
                best = (n, dx, dy);
            }
        }
    }
    let (n, dx, dy) = best;
    if n > 0.95 {
        -0.85 // outline
    } else if dy < -dx.abs() * 0.5 {
        if (dy + dx.abs() * 0.5).abs() < 0.8 { -0.6 } else { 0.55 } // top face (+ inner edge)
    } else if dx < 0.0 {
        if dx.abs() < 0.8 { -0.6 } else { 0.0 } // left face
    } else {
        -0.55 // right face
    }
}

/// Square pyramid studs (16 px cells): four faces shaded by orientation.
fn pyramid_shade(x: f32, y: f32) -> f32 {
    let (dx, dy) = (x - 8.0, y - 8.0);
    if dx.abs() > 6.5 || dy.abs() > 6.5 {
        return -0.15;
    }
    if dy.abs() >= dx.abs() {
        if dy < 0.0 { 0.6 } else { -0.6 }
    } else if dx < 0.0 {
        0.25
    } else {
        -0.35
    }
}

/// Embossed spheres (14 px cells, radius 5) lit from the top-left with a drop shadow.
fn sphere_shade(x: f32, y: f32) -> f32 {
    let (dx, dy) = (x - 7.0, y - 7.0);
    let r = 5.0f32;
    let d2 = dx * dx + dy * dy;
    if d2 < r * r {
        let nz = (r * r - d2).sqrt() / r;
        let (nx, ny) = (dx / r, dy / r);
        // light (-1,-1,1.2) normalised
        let l = nx * -0.5455 + ny * -0.5455 + nz * 0.6547;
        let spec = if l > 0.93 { (l - 0.93) * 12.0 } else { 0.0 };
        (l - 0.45) * 1.1 + spec
    } else {
        let (sx, sy) = (dx - 1.5, dy - 1.5);
        if sx * sx + sy * sy < r * r { -0.45 } else { 0.0 }
    }
}

/// Diamond (tread) plate: raised lozenges, alternating / and \ every cell, lit from top-left.
fn diamond_shade(x: f32, y: f32, lx: f32, ly: f32) -> f32 {
    let mut shade = 0.0f32;
    // two lozenges per 24 px cell (checkerboard of orientations)
    for &(cx, cy, s) in &[(6.0f32, 6.0f32, 1.0f32), (18.0, 18.0, 1.0), (18.0, 6.0, -1.0), (6.0, 18.0, -1.0)] {
        let (dx, dy) = (x - cx, y - cy);
        // rotate by +-45 deg into the lozenge frame
        let u = (dx + s * dy) * 0.7071;
        let v = (dy - s * dx) * 0.7071;
        let (a, b) = (6.0f32, 2.4f32);
        let q = (u / a) * (u / a) + (v / b) * (v / b);
        if q < 1.0 {
            // ellipsoid normal (xy part), rotated back to screen space
            let (nu, nv) = (u / (a * a), v / (b * b));
            let len = (nu * nu + nv * nv).sqrt().max(1e-3);
            let (nu, nv) = (nu / len, nv / len);
            let nx = (nu - s * nv) * 0.7071;
            let ny = (s * nu + nv) * 0.7071;
            let slope = q.sqrt();
            shade = (nx * lx + ny * ly) * slope * 0.95 + 0.12;
        } else if q < 1.35 {
            // drop shadow on the lower-right side
            let (sx, sy) = (dx + 1.2, dy + 1.2);
            let su = (sx + s * sy) * 0.7071;
            let sv = (sy - s * sx) * 0.7071;
            if (su / a) * (su / a) + (sv / b) * (sv / b) < 1.0 {
                shade = shade.min(-0.35);
            }
        }
    }
    shade
}

/// Classic smooth RPM ribbon (continuous gradient, gloss rows, glowing sub-pixel needle tip).
const RPM_BAR_X: usize = 24;
const RPM_BAR_Y: usize = 14;
const RPM_BAR_W: usize = 752;
const RPM_BAR_H: usize = 44;
const RPM_GLOW_PX: usize = 18;

/// Precomputed RPM ribbon LUTs stored in PSRAM so per-frame delta updates need zero gradient math.
pub(crate) struct RpmCache {
    /// 6 * 752 u16s in PSRAM:
    /// `[0..W]` norm_core, `[W..2W]` norm_gloss, `[2W..3W]` norm_deep,
    /// `[3W..4W]` flash_core, `[4W..5W]` flash_gloss, `[5W..6W]` flash_deep.
    lit_lut: Vec<u16>,
    /// `[0..H]` track_normal, `[H..2H]` track_redline (vertical shading per row).
    track_lut: Vec<u16>,
    pub(crate) rpm_max: f32,
    pub(crate) rpm_shift: f32,
    pub(crate) shift_ratio: f32,
    shift_px: usize,
    pub(crate) max_k: usize,
    marker_col: u16,
    tick_dim: u16,
}

impl RpmCache {
    #[inline(never)]
    fn new() -> Self {
        Self {
            lit_lut: vec![0u16; RPM_BAR_W * 6],
            track_lut: vec![0u16; 512],
            rpm_max: 8000.0,
            rpm_shift: 6800.0,
            shift_ratio: 0.85,
            shift_px: 639,
            max_k: 8,
            marker_col: 0xFFFF,
            tick_dim: 0x8410,
        }
    }

    #[inline(never)]
    fn rebuild(&mut self, cfg: &DashConfig, th: &Theme) {
        let rpm_max = (cfg.rpm_max.max(1000)) as f32;
        let rpm_shift = cfg.rpm_shift as f32;
        let shift_ratio = (rpm_shift / rpm_max).clamp(0.0, 1.0);
        let pre_shift_ratio = (shift_ratio * 0.84).clamp(0.0, shift_ratio);
        let shift_px = ((shift_ratio * (RPM_BAR_W as f32)).round() as usize).min(RPM_BAR_W);
        let pre_shift_px = ((pre_shift_ratio * (RPM_BAR_W as f32)).round() as usize).min(shift_px);

        self.rpm_max = rpm_max;
        self.rpm_shift = rpm_shift;
        self.shift_ratio = shift_ratio;
        self.shift_px = shift_px;
        self.max_k = ((rpm_max / 1000.0 + 1e-3).floor() as usize).clamp(1, 15);
        self.marker_col = lerp_rgb565(th.warn, 0xFFFF, 80);

        let primary_col = th.accent;
        let warn_col = th.warn;
        let track_col = lerp_rgb565(th.bg, th.unlit, 85);
        self.tick_dim = lerp_rgb565(track_col, th.line, 90);

        let redline_track_base = lerp_rgb565(track_col, warn_col, 48);
        for dy in 0..RPM_BAR_H {
            let shade = 195 + (dy as u32 * 60) / (RPM_BAR_H as u32);
            self.track_lut[dy] = scale_rgb565(track_col, shade);
            self.track_lut[RPM_BAR_H + dy] = scale_rgb565(redline_track_base, shade);
        }

        let amber_col = rgb888_to_565(255, 140, 0);
        let low_primary = lerp_rgb565(scale_rgb565(primary_col, 175), primary_col, 90);
        let flash_low = lerp_rgb565(primary_col, warn_col, 200);
        let flash_hot = lerp_rgb565(warn_col, 0xFFFF, 110);

        for x in 0..RPM_BAR_W {
            let norm_c = if th.rpm_grad {
                // User's own colours across the whole scale: start colour at 0, end at max RPM
                th.rpm_col(x as f32 / (RPM_BAR_W - 1) as f32)
            } else if x < pre_shift_px {
                let t = ((x * 255) / pre_shift_px.max(1)) as u8;
                lerp_rgb565(low_primary, primary_col, t)
            } else if x < shift_px {
                let span = (shift_px - pre_shift_px).max(1);
                let pos = x - pre_shift_px;
                let half = span / 2;
                if pos < half {
                    let t = ((pos * 255) / half.max(1)) as u8;
                    lerp_rgb565(primary_col, amber_col, t)
                } else {
                    let t = (((pos - half) * 255) / (span - half).max(1)) as u8;
                    lerp_rgb565(amber_col, warn_col, t)
                }
            } else {
                warn_col
            };
            let flash_c = if x >= shift_px { flash_hot } else { flash_low };

            self.lit_lut[x] = norm_c;
            self.lit_lut[RPM_BAR_W + x] = lerp_rgb565(norm_c, 0xFFFF, 68);
            self.lit_lut[RPM_BAR_W * 2 + x] = scale_rgb565(norm_c, 195);
            self.lit_lut[RPM_BAR_W * 3 + x] = flash_c;
            self.lit_lut[RPM_BAR_W * 4 + x] = lerp_rgb565(flash_c, 0xFFFF, 68);
            self.lit_lut[RPM_BAR_W * 5 + x] = scale_rgb565(flash_c, 195);
        }
    }
}

// ----------------------------------------------------------------------------
// Segmented arc gauge (ADU page-1 style) with a precomputed, angle-sorted pixel list
// ----------------------------------------------------------------------------

pub(crate) const ARC_START_DEG: f32 = 150.0;
pub(crate) const ARC_SPAN_DEG: f32 = 240.0;

#[derive(Clone, Copy)]
struct ArcPx {
    idx: u32,
    /// Angle from `ARC_START_DEG`, scaled so `ARC_SPAN_DEG` = 65535.
    ang: u16,
    /// Anti-aliasing coverage (ring edges + segment gaps), 255 = solid.
    cov: u8,
}

/// Ring pixels sorted by angle (~10k entries, ~80 KB in PSRAM per gauge). A value change only
/// repaints the pixels between the old and new fill angle — no trigonometry per frame.
pub(crate) struct ArcGauge {
    pub(crate) cx: i32,
    pub(crate) cy: i32,
    r_in: f32,
    r_out: f32,
    segs: usize,
    ang_per_px: i32,
    px: Vec<ArcPx>,
}

impl ArcGauge {
    fn new(cx: i32, cy: i32, r_in: f32, r_out: f32) -> Self {
        Self {
            cx,
            cy,
            r_in,
            r_out,
            segs: 0,
            ang_per_px: 1,
            px: Vec::new(),
        }
    }

    /// Moves / resizes the ring; the pixel cache is rebuilt on the next `build` if anything changed.
    fn set_geometry(&mut self, cx: i32, cy: i32, r_in: f32, r_out: f32) {
        if self.cx != cx || self.cy != cy || self.r_in != r_in || self.r_out != r_out {
            self.cx = cx;
            self.cy = cy;
            self.r_in = r_in;
            self.r_out = r_out;
            self.segs = 0;
            self.px.clear();
        }
    }

    #[inline(never)]
    fn build(&mut self, segs: usize) {
        if self.segs == segs && !self.px.is_empty() {
            return;
        }
        self.segs = segs;
        self.px.clear();
        let r_max = self.r_out.ceil() as i32 + 1;
        let seg_deg = ARC_SPAN_DEG / (segs as f32);
        const HALF_GAP_PX: f32 = 1.6;

        for py in (self.cy - r_max).max(0)..=(self.cy + r_max).min((LCD_HEIGHT - 1) as i32) {
            for px in (self.cx - r_max).max(0)..=(self.cx + r_max).min((LCD_WIDTH - 1) as i32) {
                let dx = (px - self.cx) as f32;
                let dy = (py - self.cy) as f32;
                let d = (dx * dx + dy * dy).sqrt();
                if d < self.r_in - 0.5 || d > self.r_out + 0.5 {
                    continue;
                }
                let rel = (dy.atan2(dx).to_degrees() - ARC_START_DEG).rem_euclid(360.0);
                if rel > ARC_SPAN_DEG {
                    continue;
                }
                let cov_r = (d - (self.r_in - 0.5))
                    .clamp(0.0, 1.0)
                    .min(((self.r_out + 0.5) - d).clamp(0.0, 1.0));
                let k = (rel / seg_deg).round();
                let cov_g = if k <= 0.0 || k >= segs as f32 {
                    1.0
                } else {
                    let gap_px = (rel - k * seg_deg).abs().to_radians() * d;
                    (gap_px - HALF_GAP_PX + 0.5).clamp(0.0, 1.0)
                };
                let cov = cov_r * cov_g;
                if cov < 0.03 {
                    continue;
                }
                self.px.push(ArcPx {
                    idx: (py as u32) * (LCD_WIDTH as u32) + (px as u32),
                    ang: ((rel / ARC_SPAN_DEG) * 65535.0) as u16,
                    cov: (cov * 255.0) as u8,
                });
            }
        }
        self.px.sort_unstable_by_key(|p| p.ang);
        let r_mid = (self.r_in + self.r_out) * 0.5;
        self.ang_per_px = ((65535.0 / (ARC_SPAN_DEG.to_radians() * r_mid)) as i32).max(1);
    }

    #[inline]
    pub(crate) fn ratio_to_ang(ratio: f32) -> u16 {
        (ratio.clamp(0.0, 1.0) * 65535.0) as u16
    }

    #[inline]
    pub(crate) fn deg_at(ratio: f32) -> f32 {
        ARC_START_DEG + ratio * ARC_SPAN_DEG
    }

    /// Repaints ring pixels between `prev_ang` and `new_ang` (`prev_ang == u16::MAX` = whole ring).
    /// Pixels at or past `red_from` use the warning colours.
    #[inline(never)]
    pub(crate) fn update(&self, fb: &mut [u16], th: &Theme, prev_ang: u16, new_ang: u16, red_from: u32, flash: bool) {
        let band = (self.ang_per_px * 2) as u32;
        let (a0, a1) = if prev_ang == u16::MAX {
            (0u32, 65535u32)
        } else {
            let lo = prev_ang.min(new_ang) as u32;
            let hi = prev_ang.max(new_ang) as u32;
            (lo.saturating_sub(band), (hi + band).min(65535))
        };
        let lit_lo = if flash { th.flash } else { th.accent };
        let lit_hi = if flash { th.flash } else { th.warn };
        let start = self.px.partition_point(|p| (p.ang as u32) < a0);
        for p in &self.px[start..] {
            let a = p.ang as u32;
            if a > a1 {
                break;
            }
            let (lit, unlit) = if th.rpm_grad && !flash && red_from < 65536 {
                // Gradient over the whole dial; the redline zone keeps its red unlit track
                (th.rpm_col(a as f32 / 65535.0), if a >= red_from { th.unlit_red } else { th.unlit })
            } else if a >= red_from {
                (lit_hi, th.unlit_red)
            } else {
                (lit_lo, th.unlit)
            };
            // Anti-aliased leading edge (~1 px wide at mid radius)
            let diff = new_ang as i32 - a as i32;
            let t = ((diff * 256) / self.ang_per_px + 128).clamp(0, 255) as u8;
            let c = lerp_rgb565(unlit, lit, t);
            fb[p.idx as usize] = if p.cov == 255 {
                c
            } else {
                lerp_rgb565(th.bg, c, p.cov)
            };
        }
    }
}

/// Per-framebuffer state tracked independently for hardware ping-pong buffers `0` and `1`.
#[derive(Clone, Copy)]
pub(crate) struct FbState {
    valid: bool,
    config_gen: u32,
    display_design: u8,
    bar_px: usize,
    bar_frac: u8,
    pub(crate) bar_flash: bool,
    rpm_lit_mask: u16,
    pub(crate) seg_lit: u16,
    pub(crate) arc_rpm: u16,
    pub(crate) arc_spd: u16,
    pub(crate) disp_speed: u32,
    pub(crate) disp_rpm: u32,
    pub(crate) disp_gear: i8,
    pub(crate) peak_speed: u32,
    pub(crate) shift_active: bool,
    slot_vals: [i32; 6],
    slot_alarms: [bool; 6],
    egt_alarm: bool,
    egt_blink: bool,
    egt_val_i32: i32,
    odo_tenths: u64,
    trip_tenths: u32,
    status_mode: u8,
    /// Digital LCD layout: lit RPM bar edge, lit column px, lamp mask, MFA slot / value, odo, trip
    pub(crate) lcd_bar: u16,
    pub(crate) lcd_col: u16,
    pub(crate) lcd_lamps: u16,
    pub(crate) lcd_mfa: u8,
    pub(crate) lcd_mfa_val: i32,
    pub(crate) lcd_odo: u64,
    pub(crate) lcd_trip: u32,
    pub(crate) lcd_col_val: i32,
}

impl Default for FbState {
    fn default() -> Self {
        Self {
            valid: false,
            config_gen: u32::MAX,
            display_design: u8::MAX,
            bar_px: 0,
            bar_frac: 0,
            bar_flash: false,
            rpm_lit_mask: 0,
            seg_lit: u16::MAX,
            arc_rpm: u16::MAX,
            arc_spd: u16::MAX,
            disp_speed: u32::MAX,
            disp_rpm: u32::MAX,
            disp_gear: i8::MIN,
            peak_speed: u32::MAX,
            shift_active: false,
            slot_vals: [i32::MIN; 6],
            slot_alarms: [false; 6],
            egt_alarm: false,
            egt_blink: false,
            egt_val_i32: i32::MIN,
            odo_tenths: u64::MAX,
            trip_tenths: u32::MAX,
            status_mode: u8::MAX,
            lcd_bar: u16::MAX,
            lcd_col: u16::MAX,
            lcd_lamps: u16::MAX,
            lcd_mfa: u8::MAX,
            lcd_mfa_val: i32::MIN,
            lcd_odo: u64::MAX,
            lcd_trip: u32::MAX,
            lcd_col_val: i32::MIN,
        }
    }
}

pub struct DashFonts {
    /// Roboto Regular hero speed digits for the Racing GT panel (~124 px)
    pub(crate) speed_xl: LvFont,
    /// Roboto Bold upright gear digit for the Racing GT gear disc (~61 px)
    pub(crate) gear_round: LvFont,
    /// Roboto Bold 17 px captions
    pub(crate) small_bold: LvFont,
    /// Roboto Regular speed digits (~78 px)
    pub(crate) speed: LvFont,
    /// 3/4-scale speed digits for gauge faces (~58 px)
    pub(crate) speed_md: LvFont,
    /// Roboto Regular tile / RPM digits (~42 px)
    pub(crate) num: LvFont,
    /// Compact digits for bars, odometer and digital RPM (~29 px)
    pub(crate) num_md: LvFont,
    /// Heavy italic ADU gear digit (~160 px)
    pub(crate) gear: LvFont,
    /// 5/8-scale heavy italic gear for the analog RPM face (~100 px)
    pub(crate) gear_md: LvFont,
    /// 11/16-scale heavy italic gear for the Digital HUD (~110 px)
    pub(crate) gear_hud: LvFont,
    /// Roboto 22 px labels, units and RPM scale numbers
    pub(crate) label: LvFont,
    /// Roboto 16 px captions (tile names, bar scales, band titles)
    pub(crate) small: LvFont,
    pub(crate) rpm_cache: RpmCache,
    pub(crate) bg: Backdrop,
    pub(crate) arc_rpm: ArcGauge,
    pub(crate) arc_spd: ArcGauge,
    /// Allocated with capacity >= 16 (> 512 B) so `FbState` storage also lives in PSRAM.
    fb_states: Vec<FbState>,
}

impl DashFonts {
    /// Builds the backdrop, then lets the layout draw font-based static chrome into it.
    #[inline(never)]
    pub(crate) fn build_backdrop(&mut self, th: &Theme, design: u8, key: (u32, u8)) {
        self.bg.build(th, design, key);
        let mut buf = core::mem::take(&mut self.bg.buf);
        crate::designs::decorate_backdrop_text(design, &mut buf, self, th);
        self.bg.buf = buf;
    }

    #[inline(never)]
    pub fn load() -> Self {
        use crate::designs::analog::{ARC_CY, ARC_RPM_CX, ARC_R_IN, ARC_R_OUT, ARC_SPD_CX, SPD_R_IN, SPD_R_OUT};

        let mut fb_states = Vec::with_capacity(16);
        fb_states.push(FbState::default());
        fb_states.push(FbState::default());

        Self {
            speed_xl: LvFont::from_fnt_scaled(ROBOTO_SPEED_XL_FNT, 1, 1, 1, 1),
            gear_round: LvFont::from_fnt_scaled(ROBOTO_GEAR_ROUND_FNT, 1, 1, 1, 1),
            small_bold: LvFont::from_fnt_scaled(ROBOTO_SMALL_BOLD_FNT, 1, 1, 1, 1),
            speed: LvFont::from_fnt_scaled(ROBOTO_SPEED_FNT, 1, 1, 1, 1),
            speed_md: LvFont::from_fnt_scaled(ROBOTO_SPEED_FNT, 3, 4, 3, 4),
            num: LvFont::from_fnt_scaled(ROBOTO_NUM_FNT, 1, 1, 1, 1),
            num_md: LvFont::from_fnt_scaled(ROBOTO_NUM_MD_FNT, 1, 1, 1, 1),
            gear: LvFont::from_fnt_scaled(ROBOTO_GEAR_XL_FNT, 1, 1, 1, 1),
            gear_md: LvFont::from_fnt_scaled(ROBOTO_GEAR_XL_FNT, 5, 8, 5, 8),
            gear_hud: LvFont::from_fnt_scaled(ROBOTO_GEAR_XL_FNT, 11, 16, 11, 16),
            label: LvFont::from_fnt_scaled(ROBOTO_LABEL_FNT, 1, 1, 1, 1),
            small: LvFont::from_fnt_scaled(ROBOTO_SMALL_FNT, 1, 1, 1, 1),
            rpm_cache: RpmCache::new(),
            bg: Backdrop::new(),
            arc_rpm: ArcGauge::new(ARC_RPM_CX, ARC_CY, ARC_R_IN, ARC_R_OUT),
            arc_spd: ArcGauge::new(ARC_SPD_CX, ARC_CY, SPD_R_IN, SPD_R_OUT),
            fb_states,
        }
    }

    /// Rebuilds config-dependent PSRAM caches (called at boot and after every Web UI change).
    #[inline(never)]
    fn rebuild_caches(&mut self, cfg: &DashConfig, th: &Theme) {
        self.rpm_cache.rebuild(cfg, th);
        self.bg.key = (u32::MAX, u8::MAX);
        // Analog layouts: the original one has two side-by-side dials, the new one concentric rings
        if cfg.display_design == crate::designs::ANALOG_ORIGINAL {
            use crate::designs::analog_old as a;
            self.arc_rpm.set_geometry(a::ARC_RPM_CX, a::ARC_CY, a::ARC_R_IN, a::ARC_R_OUT);
            self.arc_spd.set_geometry(a::ARC_SPD_CX, a::ARC_CY, a::ARC_R_IN, a::ARC_R_OUT);
        } else {
            use crate::designs::analog as a;
            self.arc_rpm.set_geometry(a::ARC_RPM_CX, a::ARC_CY, a::ARC_R_IN, a::ARC_R_OUT);
            self.arc_spd.set_geometry(a::ARC_SPD_CX, a::ARC_CY, a::SPD_R_IN, a::SPD_R_OUT);
        }
        self.arc_rpm.build(((self.rpm_cache.rpm_max / 500.0).round() as usize).clamp(2, 40));
        self.arc_spd.build(if cfg.display_design == crate::designs::ANALOG_ORIGINAL { 24 } else { 48 });
    }
}

/// Scale range `(min, max, show_numbers)` of a tile bargraph, per parameter kind.
fn slot_scale(kind: SlotBarKind, cfg: &DashConfig) -> (f32, f32, bool) {
    match kind {
        SlotBarKind::Egt => (0.0, if cfg.egt_alarm_c <= 950 { 1000.0 } else { 1200.0 }, true),
        SlotBarKind::TempC => (40.0, 120.0, true),
        SlotBarKind::PressKpa => (0.0, 700.0, true),
        SlotBarKind::Afr => (10.0, 18.0, true),
        SlotBarKind::BoostKpa => (-100.0, 200.0, true),
        SlotBarKind::MapKpa => (0.0, 300.0, true),
        SlotBarKind::Volt => (10.0, 16.0, true),
        SlotBarKind::Pct => (0.0, 100.0, true),
        SlotBarKind::Generic => (0.0, 100.0, false),
    }
}

#[inline]
fn slot_value_f32(slot: &ResolvedSlot, scaled_val: i32) -> f32 {
    match slot.decimals {
        1 => scaled_val as f32 * 0.1,
        2 => scaled_val as f32 * 0.01,
        _ => scaled_val as f32,
    }
}

#[inline]
fn slot_ratio(slot: &ResolvedSlot, scaled_val: i32, cfg: &DashConfig) -> f32 {
    let (lo, hi, _) = slot_scale(slot.bar_kind, cfg);
    ((slot_value_f32(slot, scaled_val) - lo) / (hi - lo)).clamp(0.0, 1.0)
}

/// Per-frame inputs shared by all display designs.
pub(crate) struct Frame<'a> {
    pub(crate) cfg: &'a DashConfig,
    slots: &'a [ResolvedSlot; 6],
    vals: &'a [i32; 6],
    pub(crate) smooth_rpm: f32,
    pub(crate) smooth_speed: f32,
    pub(crate) disp_rpm: u32,
    pub(crate) disp_speed: u32,
    pub(crate) peak_speed: u32,
    pub(crate) gear: i8,
    pub(crate) egt_alarm: bool,
    pub(crate) shift_active: bool,
    pub(crate) shift_flash: bool,
    pub(crate) odometer_km: f64,
    pub(crate) trip_km: f64,
}

/// Read-only access to the 6 resolved slots for layouts that draw them without `update_tiles`.
impl Frame<'_> {
    pub(crate) fn slot_val(&self, i: usize) -> i32 {
        self.vals[i]
    }
    /// Parameter id of a slot (e.g. `"coolant"`), empty if unknown.
    pub(crate) fn slot_id(&self, i: usize) -> &str {
        self.cfg.params.get(self.slots[i].param_idx).map(|p| p.id.as_str()).unwrap_or("")
    }
    pub(crate) fn slot_label(&self, i: usize) -> &str {
        self.slots[i].label.as_str()
    }
    pub(crate) fn slot_unit(&self, i: usize) -> &str {
        self.slots[i].unit.as_str()
    }
    pub(crate) fn slot_alarm(&self, i: usize) -> bool {
        let s = &self.slots[i];
        (self.egt_alarm && s.is_egt) || s.out_of_range(self.vals[i])
    }
    pub(crate) fn slot_ratio(&self, i: usize) -> f32 {
        slot_ratio(&self.slots[i], self.vals[i], self.cfg)
    }
    pub(crate) fn slot_text(&self, i: usize, buf: &mut StackStr<16>) {
        format_slot_value(buf, &self.slots[i], self.vals[i]);
    }
}

pub fn run_ui_task(mut display: RgbDisplay, mut fonts: DashFonts, state: Arc<DashState>) {
    let mut smooth_rpm: f32 = 0.0;
    let mut smooth_speed: f32 = 0.0;
    let mut smooth_slots: [f32; 6] = [0.0; 6];

    let mut disp_speed: u32 = 0;
    let mut disp_rpm: u32 = 0;
    let mut disp_slots_i32: [i32; 6] = [0; 6];

    // `raw_cfg` = settings as saved; `cached_cfg` = the same with colours dimmed to the brightness
    // (software dimming: this board's backlight is on/off only without a hardware mod).
    let mut raw_cfg: DashConfig = state.config.read().unwrap().clone();
    let mut applied_pct: u8 = raw_cfg.brightness_pct;
    let mut cached_cfg: DashConfig = dimmed_cfg(&raw_cfg, applied_pct);
    // Bumped on every config or dimming change: drives full redraws and the backdrop cache key
    let mut render_gen: u32 = 0;
    // Slider debounce: re-dimming rebuilds every cache (~tens of ms), so while the finger moves
    // only the panel follows it; the dash is re-dimmed once the value rests for a moment.
    let mut slider_pct: u8 = applied_pct;
    let mut slider_changed_us: u64 = 0;
    let mut resolved_slots = resolve_slots(&cached_cfg);
    let mut theme = Theme::from_cfg(&cached_cfg);
    fonts.rebuild_caches(&cached_cfg, &theme);
    let mut peak_speed: u32 = 0;
    let mut cached_gen: u32 = state.config_generation.load(Ordering::Relaxed);

    let mut prev_frame_us: u64 = now_us();
    let mut tile_cursor: usize = 0;
    // Per-framebuffer: the brightness panel was painted into it and must be cleared by a full redraw
    let mut overlay_painted: [bool; 2] = [false, false];

    loop {
        let frame_start_us = now_us();
        let dt_us = frame_start_us.wrapping_sub(prev_frame_us);
        prev_frame_us = frame_start_us;
        let dt_s = ((dt_us as f32) * 1e-6).clamp(0.002, 0.100);

        // Reload config & rebuild PSRAM caches only when changed via Web UI
        let cur_gen = state.config_generation.load(Ordering::Relaxed);
        let overlay_open = crate::touch::OVERLAY_OPEN.load(Ordering::Acquire);
        let cfg_changed = cur_gen != cached_gen;
        if cfg_changed {
            cached_gen = cur_gen;
            raw_cfg = state.config.read().unwrap().clone();
            set_backlight_pct(raw_cfg.brightness_pct);
        }
        // While the slider panel is open, follow the finger; otherwise the saved value
        let want_pct = if overlay_open {
            crate::touch::OVERLAY_PCT.load(Ordering::Relaxed)
        } else {
            raw_cfg.brightness_pct
        };
        if want_pct != slider_pct {
            slider_pct = want_pct;
            slider_changed_us = frame_start_us;
        }
        let slider_resting = !overlay_open || frame_start_us.wrapping_sub(slider_changed_us) >= 300_000;
        if cfg_changed || (want_pct != applied_pct && slider_resting) {
            applied_pct = want_pct;
            render_gen = render_gen.wrapping_add(1);
            cached_cfg = dimmed_cfg(&raw_cfg, applied_pct);
            resolved_slots = resolve_slots(&cached_cfg);
            theme = Theme::from_cfg(&cached_cfg);
            fonts.rebuild_caches(&cached_cfg, &theme);
        }

        let snap = state.snapshot();

        // Microsecond-accurate exponential smoothing for liquid-smooth ~49 FPS motion
        let alpha_rpm = 1.0 - (-26.0 * dt_s).exp();
        let alpha_fast = 1.0 - (-18.0 * dt_s).exp();
        let alpha_slow = 1.0 - (-10.0 * dt_s).exp();

        smooth_rpm += alpha_rpm * (snap.rpm - smooth_rpm);
        smooth_speed += alpha_fast * (snap.speed_kph - smooth_speed);

        for (i, slot) in resolved_slots.iter().enumerate() {
            let target = if slot.param_idx < MAX_PARAMS {
                snap.param_values[slot.param_idx]
            } else {
                0.0
            };
            smooth_slots[i] += alpha_slow * (target - smooth_slots[i]);
            let scaled = match slot.decimals {
                1 => smooth_slots[i] * 10.0,
                2 => smooth_slots[i] * 100.0,
                _ => smooth_slots[i],
            };
            disp_slots_i32[i] = stabilize_i32(disp_slots_i32[i], scaled, 0.25);
        }

        disp_speed = stabilize_u32(disp_speed, smooth_speed, 0.20);
        disp_rpm = stabilize_rpm_10(disp_rpm, smooth_rpm);
        peak_speed = peak_speed.max(disp_speed);

        let frame_ms = (frame_start_us / 1000) as u32;
        let blink_on = ((frame_ms / 220) & 1) == 0;
        let shift_light_active = smooth_rpm >= (cached_cfg.rpm_shift as f32);
        let shift_flash = shift_light_active && blink_on;

        let (buf_idx, fb) = display.back_buffer_with_idx();
        let mut fb_state = fonts.fb_states[buf_idx & 1];
        let overlay_closed_here = !overlay_open && overlay_painted[buf_idx & 1];
        overlay_painted[buf_idx & 1] = overlay_open;

        let full_redraw = overlay_closed_here
            || !fb_state.valid
            || fb_state.config_gen != render_gen
            || fb_state.display_design != cached_cfg.display_design
            || fb_state.egt_alarm != snap.egt_alarm;

        if full_redraw {
            fb_state.valid = true;
            fb_state.config_gen = render_gen;
            fb_state.display_design = cached_cfg.display_design;
            fb_state.egt_alarm = snap.egt_alarm;
            fb_state.shift_active = shift_light_active;
            let key = (render_gen, cached_cfg.display_design);
            if fonts.bg.key != key {
                fonts.build_backdrop(&theme, cached_cfg.display_design, key);
            }
            fonts.bg.blit_all(fb);
        }

        let frame = Frame {
            cfg: &cached_cfg,
            slots: &resolved_slots,
            vals: &disp_slots_i32,
            smooth_rpm,
            smooth_speed,
            disp_rpm,
            disp_speed,
            peak_speed,
            gear: snap.gear,
            egt_alarm: snap.egt_alarm,
            shift_active: shift_light_active,
            shift_flash,
            odometer_km: snap.odometer_km,
            trip_km: snap.trip_km,
        };

        crate::designs::render_frame(
            cached_cfg.display_design,
            fb,
            &fonts,
            &theme,
            &mut fb_state,
            full_redraw,
            &frame,
            &mut tile_cursor,
        );

        // Bottom ECUMASTER-style accent band or pulsing EGT ALARM banner (shared across all designs)
        if snap.egt_alarm {
            update_egt_alarm_banner(
                fb,
                &fonts,
                &theme,
                &mut fb_state,
                full_redraw,
                snap.egt_max_c,
                cached_cfg.egt_alarm_c as f32,
                blink_on,
            );
        } else if crate::designs::has_bottom_band(cached_cfg.display_design) {
            update_bottom_band(
                fb,
                &fonts,
                &theme,
                &mut fb_state,
                full_redraw,
                snap.odometer_km,
                snap.trip_km,
                snap.can_online,
                cached_cfg.demo_mode,
                cached_cfg.display_design,
            );
        }

        // Brightness slider panel (pull down from the top edge), painted over the dash
        if overlay_open {
            draw_brightness_panel(fb, &fonts, &theme, crate::touch::OVERLAY_PCT.load(Ordering::Relaxed));
        }

        fonts.fb_states[buf_idx & 1] = fb_state;

        // Present rendered back-buffer and yield Core 1 until hardware switches framebuffers
        display.present();
    }
}

// ============================================================================
// Shared widgets
// ============================================================================

/// Software dimming: scales every user colour by the brightness (5..=100 %).
/// The floor keeps the dash readable at the lowest setting.
fn dimmed_cfg(cfg: &DashConfig, pct: u8) -> DashConfig {
    let mut c = cfg.clone();
    let pct = pct.clamp(5, 100) as u32;
    let factor = (pct * 256 / 100).clamp(46, 256); // ~18 % minimum
    // Text and white ink dim about half as much as the rest (~59 % at the lowest setting)
    let text_factor = (factor + 256) / 2;
    TEXT_DIM.store(text_factor, Ordering::Relaxed);
    if pct < 100 {
        c.bg_color_rgb565 = scale_rgb565(c.bg_color_rgb565, factor);
        c.primary_color_rgb565 = scale_rgb565(c.primary_color_rgb565, factor);
        c.warning_color_rgb565 = scale_rgb565(c.warning_color_rgb565, factor);
        c.text_color_rgb565 = scale_rgb565(c.text_color_rgb565, text_factor);
        c.panel_color_rgb565 = scale_rgb565(c.panel_color_rgb565, factor);
        c.rpm_color_lo_rgb565 = scale_rgb565(c.rpm_color_lo_rgb565, factor);
        c.rpm_color_hi_rgb565 = scale_rgb565(c.rpm_color_hi_rgb565, factor);
    }
    c
}

/// Brightness panel across the top of the screen: title with percentage, slider track,
/// lit part in the accent colour, round knob, and a hint how to close it.
#[inline(never)]
fn draw_brightness_panel(fb: &mut [u16], fonts: &DashFonts, th: &Theme, pct: u8) {
    use crate::touch::{pct_to_x, PANEL_H, TRACK_H, TRACK_X0, TRACK_X1, TRACK_Y};
    const PANEL_BG: u16 = 0x10A2; // near-black grey
    const WHITE: u16 = 0xFFFF;
    const TRACK_OFF: u16 = 0x4208;
    let accent = if th.accent == PANEL_BG { 0x07FF } else { th.accent };

    fill_rect(fb, 0, 0, LCD_WIDTH, PANEL_H, PANEL_BG);
    fill_rect(fb, 0, PANEL_H, LCD_WIDTH, 3, accent);

    let mut title: StackStr<24> = StackStr::new();
    let _ = write!(title, "JASNOSC  {}%", pct);
    let lut_text = make_alpha_lut(PANEL_BG, WHITE);
    fonts.label.draw_str_centered_lut(fb, (LCD_WIDTH / 2) as i32, 52, title.as_str(), &lut_text);

    // Sun icons: small on the dim end, big on the bright end
    let cy = TRACK_Y + TRACK_H / 2;
    fill_circle(fb, TRACK_X0 - 50, cy, 8, TRACK_OFF);
    fill_circle(fb, TRACK_X1 + 50, cy, 15, WHITE);

    let knob_x = pct_to_x(pct);
    let tw = (TRACK_X1 - TRACK_X0) as usize;
    fill_rect(fb, TRACK_X0 as usize, TRACK_Y as usize, tw, TRACK_H as usize, TRACK_OFF);
    fill_rect(fb, TRACK_X0 as usize, TRACK_Y as usize, (knob_x - TRACK_X0).max(0) as usize, TRACK_H as usize, accent);
    fill_circle(fb, TRACK_X0, cy, TRACK_H / 2, accent);
    fill_circle(fb, TRACK_X1, cy, TRACK_H / 2, if pct >= 100 { accent } else { TRACK_OFF });
    fill_circle(fb, knob_x, cy, 22, WHITE);
    fill_circle(fb, knob_x, cy, 9, accent);

    let lut_dim = make_alpha_lut(PANEL_BG, 0x9CF3);
    fonts.small.draw_str_centered_lut(fb, (LCD_WIDTH / 2) as i32, 143, "przesun w gore aby zamknac", &lut_dim);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TileKind {
    /// ADU linear gauge: scale numbers + ticks, value printed inside the bar, bracket with caption.
    Linear,
    /// ADU value box: caption + big value, framed segmented bar, scale numbers below.
    Value,
    /// Channel-list row: caption + unit, big right-aligned value, red row on alarm.
    List,
    /// Tall card: caption on top, value bottom-left, vertical bar filling upwards on the right.
    Column,
    /// Original layouts: linear gauge with scale numbers, value printed inside the bar, bracket.
    AduLinear,
    /// Original layouts: caption + big value, framed segmented bar, scale numbers below.
    AduValue,
    /// Compact card for narrow columns: caption + unit on top, value right-aligned below.
    Mini,
    /// `Mini` styled as a recessed black window with a thin grey frame (retro gauges).
    MiniRetro,
}

#[derive(Clone, Copy)]
pub(crate) struct TileRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    kind: TileKind,
}

pub(crate) const fn tile(x: usize, y: usize, w: usize, h: usize, kind: TileKind) -> TileRect {
    TileRect { x, y, w, h, kind }
}

/// Redraws all 6 tiles on full redraw, otherwise at most 2 changed tiles per frame (round-robin).
#[inline(never)]
pub(crate) fn update_tiles(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    st: &mut FbState,
    full: bool,
    f: &Frame,
    rects: &[TileRect; 6],
    cursor: &mut usize,
) {
    let mut updated = 0usize;
    for step in 0..6 {
        let i = (*cursor + step) % 6;
        let slot = &f.slots[i];
        let val = f.vals[i];
        let alarm = (f.egt_alarm && slot.is_egt) || slot.out_of_range(val);
        let r = rects[i];
        // Tiles under the EGT alarm banner are not drawn while it is shown
        if f.egt_alarm && r.y + r.h > BAND_Y {
            continue;
        }
        let redraw_all = full || st.slot_alarms[i] != alarm;
        if redraw_all || (st.slot_vals[i] != val && updated < 2) {
            match r.kind {
                TileKind::Linear => draw_card_tile(fb, fonts, th, f.cfg, r, slot, val, alarm, redraw_all),
                TileKind::Value => draw_card_tile(fb, fonts, th, f.cfg, r, slot, val, alarm, redraw_all),
                TileKind::Column => draw_column_tile(fb, fonts, th, f.cfg, r, slot, val, alarm, redraw_all),
                TileKind::AduLinear => draw_linear_tile(fb, fonts, th, f.cfg, r, slot, val, alarm, redraw_all),
                TileKind::AduValue => draw_value_tile(fb, fonts, th, f.cfg, r, slot, val, alarm, redraw_all),
                TileKind::Mini => draw_mini_tile(fb, fonts, th, r, slot, val, alarm, redraw_all, false),
                TileKind::MiniRetro => draw_mini_tile(fb, fonts, th, r, slot, val, alarm, redraw_all, true),
                TileKind::List => draw_list_row(fb, fonts, th, r, slot, val, alarm, redraw_all),
            }
            if !redraw_all {
                updated += 1;
            }
            st.slot_alarms[i] = alarm;
            st.slot_vals[i] = val;
        }
    }
    *cursor = (*cursor + 2) % 6;
}


/// Rounded rectangle with anti-aliased corners (blends the corner edge with what is in `fb`).
#[inline(never)]
pub(crate) fn fill_round_rect(fb: &mut [u16], x: usize, y: usize, w: usize, h: usize, r: usize, color: u16) {
    let r = r.min(w / 2).min(h / 2);
    if r == 0 {
        fill_rect(fb, x, y, w, h, color);
        return;
    }
    fill_rect(fb, x, y + r, w, h - 2 * r, color);
    let rf = r as f32;
    for dy in 0..r {
        // centre of this pixel row relative to the corner circle centre
        let cy = rf - (dy as f32 + 0.5);
        for (row, _top) in [(y + dy, true), (y + h - 1 - dy, false)] {
            if row >= LCD_HEIGHT {
                continue;
            }
            let o = row * LCD_WIDTH;
            fill_rect(fb, x + r, row, w - 2 * r, 1, color);
            for dx in 0..r {
                let cx = rf - (dx as f32 + 0.5);
                // (r^2 - d^2) / 2r ~= r - d near the edge: anti-aliasing without a per-pixel sqrt
                let cov = ((rf * rf - (cx * cx + cy * cy)) / (2.0 * rf) + 0.5).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                for px in [x + dx, x + w - 1 - dx] {
                    if px < LCD_WIDTH {
                        fb[o + px] = if cov >= 1.0 { color } else { lerp_rgb565(fb[o + px], color, (cov * 255.0) as u8) };
                    }
                }
            }
        }
    }
}

/// Card surface colour used by tiles and panels (a touch lighter than the background).
#[inline]
pub(crate) fn card_color(th: &Theme) -> u16 {
    lerp_rgb565(th.bg, th.text, 22)
}

/// Compact card (Classic gauges centre column).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_mini_tile(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
    retro: bool,
) {
    let base = if retro { lerp_rgb565(th.bg, 0x0000, 170) } else { card_color(th) };
    let card = if alarm { lerp_rgb565(base, th.warn, 90) } else { base };
    if full {
        fonts.bg.fill(fb, r.x, r.y, r.w, r.h);
        if retro {
            fill_round_rect(fb, r.x, r.y, r.w, r.h, 4, lerp_rgb565(th.bg, th.text, 70));
            fill_round_rect(fb, r.x + 2, r.y + 2, r.w - 4, r.h - 4, 3, card);
        } else {
            fill_round_rect(fb, r.x, r.y, r.w, r.h, 8, card);
        }
        let cap_lut = make_alpha_lut(card, if alarm { dim_white() } else { lerp_rgb565(card, th.text, 190) });
        let unit_lut = make_alpha_lut(card, if alarm { dim_white() } else { th.dim });
        fonts.small_bold.draw_str_lut(fb, (r.x + 8) as i32, (r.y + 19) as i32, slot.label.as_str(), &cap_lut);
        let cap_w = fonts.small_bold.measure_str(slot.label.as_str());
        let unit_w = fonts.small.measure_str(slot.unit.as_str());
        if cap_w + unit_w + 22 <= r.w as i32 {
            fonts.small.draw_str_right_lut(fb, (r.x + r.w - 7) as i32, (r.y + 19) as i32, slot.unit.as_str(), &unit_lut);
        }
    } else {
        fill_rect(fb, r.x + 4, r.y + 24, r.w - 8, r.h - 27, card);
    }
    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let lut = make_alpha_lut(card, if alarm { dim_white() } else { th.text });
    fonts.num_md.draw_str_right_lut(fb, (r.x + r.w - 7) as i32, (r.y + r.h - 7) as i32, buf.as_str(), &lut);
}

/// uDash card tile: rounded card, accent stripe on the left, caption + unit on top,
/// big right-aligned value and a thin pill bar at the bottom. Used by Linear and Value tiles.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_card_tile(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    cfg: &DashConfig,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
) {
    let base = card_color(th);
    let card = if alarm { lerp_rgb565(base, th.warn, 60) } else { base };
    let stripe = if alarm { th.warn } else { th.accent };
    let pad = 16usize;
    let bar_h = 6usize;
    let bar_y = r.y + r.h - 16;
    let bar_x0 = r.x + pad;
    let bar_w = r.w - pad - 12;

    if full {
        fonts.bg.fill(fb, r.x, r.y, r.w, r.h);
        fill_round_rect(fb, r.x, r.y, r.w, r.h, 10, card);
        fill_round_rect(fb, r.x + 6, r.y + 10, 4, r.h - 20, 2, stripe);
        let cap_lut = make_alpha_lut(card, if alarm { th.warn } else { lerp_rgb565(card, th.text, 190) });
        let unit_lut = make_alpha_lut(card, th.dim);
        fonts
            .small_bold
            .draw_str_lut(fb, (r.x + pad) as i32, (r.y + 22) as i32, slot.label.as_str(), &cap_lut);
        fonts
            .small
            .draw_str_right_lut(fb, (r.x + r.w - 12) as i32, (r.y + 22) as i32, slot.unit.as_str(), &unit_lut);
    } else {
        fill_rect(fb, r.x + pad, r.y + 27, r.w - pad - 10, bar_y - 3 - (r.y + 27), card);
    }

    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let val_lut = make_alpha_lut(card, if alarm { th.warn } else { th.text });
    let vfont = if fonts.num.measure_str(buf.as_str()) <= (r.w - pad - 14) as i32 && r.h >= 96 {
        &fonts.num
    } else {
        &fonts.num_md
    };
    vfont.draw_str_right_lut(fb, (r.x + r.w - 12) as i32, (bar_y - 8) as i32, buf.as_str(), &val_lut);

    // Thin pill bar: dim track + lit part
    let ratio = slot_ratio(slot, scaled_val, cfg);
    let fill_px = ((ratio * bar_w as f32).round() as usize).min(bar_w);
    let lit = if alarm || ratio >= 0.88 { th.warn } else { th.accent };
    let track = lerp_rgb565(card, th.unlit, 70);
    fill_rect(fb, bar_x0, bar_y, bar_w, bar_h, card);
    fill_round_rect(fb, bar_x0, bar_y, bar_w, bar_h, 3, track);
    if fill_px >= 2 {
        fill_round_rect(fb, bar_x0, bar_y, fill_px.max(6), bar_h, 3, lit);
    }
}

/// Tall column card: caption + unit on top, value bottom-left, vertical pill bar on the right.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_column_tile(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    cfg: &DashConfig,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
) {
    let base = card_color(th);
    let card = if alarm { lerp_rgb565(base, th.warn, 60) } else { base };
    let bar_w = 10usize;
    let bar_x = r.x + r.w - 12 - bar_w;
    let bar_y0 = r.y + 12;
    let bar_h = r.h - 24;
    if full {
        fonts.bg.fill(fb, r.x, r.y, r.w, r.h);
        fill_round_rect(fb, r.x, r.y, r.w, r.h, 10, card);
        let cap_lut = make_alpha_lut(card, if alarm { th.warn } else { lerp_rgb565(card, th.text, 190) });
        let unit_lut = make_alpha_lut(card, th.dim);
        fonts.small_bold.draw_str_lut(fb, (r.x + 12) as i32, (r.y + 24) as i32, slot.label.as_str(), &cap_lut);
        fonts.small.draw_str_lut(fb, (r.x + 12) as i32, (r.y + 44) as i32, slot.unit.as_str(), &unit_lut);
    } else {
        fill_rect(fb, r.x + 8, r.y + 52, bar_x - 4 - (r.x + 8), r.h - 60, card);
    }

    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let val_lut = make_alpha_lut(card, if alarm { th.warn } else { th.text });
    let room = (bar_x - 6 - (r.x + 10)) as i32;
    // Same font for every column of this width, so neighbouring values line up
    let vfont = if fonts.num.measure_str("888") <= room && fonts.num.measure_str(buf.as_str()) <= room {
        &fonts.num
    } else {
        &fonts.num_md
    };
    vfont.draw_str_lut(fb, (r.x + 10) as i32, (r.y + r.h - 14) as i32, buf.as_str(), &val_lut);

    let ratio = slot_ratio(slot, scaled_val, cfg);
    let lit_h = ((ratio * bar_h as f32).round() as usize).min(bar_h);
    let lit = if alarm || ratio >= 0.88 { th.warn } else { th.accent };
    fill_rect(fb, bar_x, bar_y0, bar_w, bar_h, card);
    fill_round_rect(fb, bar_x, bar_y0, bar_w, bar_h, 5, lerp_rgb565(card, th.unlit, 70));
    if lit_h >= 2 {
        let h = lit_h.max(10);
        fill_round_rect(fb, bar_x, bar_y0 + bar_h - h, bar_w, h, 5, lit);
    }
}

/// --- Original-layout tiles (unchanged from the first four designs) ---
#[inline]
fn fmt_scale_num(buf: &mut StackStr<16>, v: f32) {
    buf.clear();
    let _ = write!(buf, "{}", v.round() as i32);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_linear_tile(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    cfg: &DashConfig,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
) {
    let bx0 = r.x + 8;
    let bw = r.w - 16;
    // (scale baseline, rule y, bar top, bar bottom margin, bracket line from bottom, caption baseline from bottom)
    let compact = r.h < 90;
    let (num_dy, rule_dy, bar_dy, bot_pad, line_up, cap_up) =
        if compact { (12, 15, 23, 17, 8, 2) } else { (14, 18, 28, 24, 9, 4) };
    let bar_top = r.y + bar_dy;
    let bh = r.h - bar_dy - bot_pad;

    if full {
        fonts.bg.fill(fb, r.x, r.y, r.w, r.h);
        let (lo, hi, show) = slot_scale(slot.bar_kind, cfg);

        // Scale: horizontal rule with hanging ticks, numbers above
        let rule_y = r.y + rule_dy;
        fill_rect(fb, bx0, rule_y, bw, 2, th.line);
        let (maj_h, min_h) = if compact { (5, 3) } else { (6, 3) };
        for q in 0..=4usize {
            let tx = bx0 + (q * (bw - 2)) / 4;
            let major = q % 2 == 0;
            fill_rect(fb, tx, rule_y + 2, if major { 2 } else { 1 }, if major { maj_h } else { min_h }, th.line);
        }
        if show {
            let lut = make_alpha_lut(th.bg, th.text);
            let mut buf = StackStr::<16>::new();
            let base = (r.y + num_dy) as i32;
            fmt_scale_num(&mut buf, lo);
            fonts.small.draw_str_lut(fb, bx0 as i32, base, buf.as_str(), &lut);
            fmt_scale_num(&mut buf, (lo + hi) * 0.5);
            fonts.small.draw_str_centered_lut(fb, (bx0 + bw / 2) as i32, base, buf.as_str(), &lut);
            fmt_scale_num(&mut buf, hi);
            fonts.small.draw_str_right_lut(fb, (bx0 + bw) as i32, base, buf.as_str(), &lut);
        }

        // Bracket with the caption breaking the bottom line
        let base_y = r.y + r.h - line_up;
        let lbl = slot.label.as_str();
        let lw = fonts.small.measure_str(lbl).max(0) as usize;
        let cx = r.x + r.w / 2;
        let gap0 = cx.saturating_sub(lw / 2 + 6).max(r.x + 2);
        let gap1 = (cx + lw / 2 + 6).min(r.x + r.w - 2);
        let vert_top = bar_top + bh / 2;
        fill_rect(fb, r.x, base_y, gap0 - r.x, 2, th.line);
        fill_rect(fb, gap1, base_y, r.x + r.w - gap1, 2, th.line);
        fill_rect(fb, r.x, vert_top, 2, base_y + 2 - vert_top, th.line);
        fill_rect(fb, r.x + r.w - 2, vert_top, 2, base_y + 2 - vert_top, th.line);
        let lbl_lut = make_alpha_lut(th.bg, if alarm { th.warn } else { th.text });
        fonts
            .small
            .draw_str_centered_lut(fb, cx as i32, (r.y + r.h - cap_up) as i32, lbl, &lbl_lut);
    }

    // Bar with the value printed inside (ADU style)
    let ratio = slot_ratio(slot, scaled_val, cfg);
    let fill_px = ((ratio * bw as f32).round() as usize).min(bw);
    let lit = if alarm || ratio >= 0.88 { th.warn } else { th.accent };
    fill_rect(fb, bx0, bar_top, fill_px, bh, lit);
    fill_rect(fb, bx0 + fill_px, bar_top, bw - fill_px, bh, th.unlit);

    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let unit = slot.unit.as_str();
    let big = fonts.num.measure_str(buf.as_str()) + fonts.label.measure_str(unit) + 22 <= bw as i32 && bh >= 44;
    let (vfont, vh) = if big { (&fonts.num, 42) } else { (&fonts.num_md, 29) };
    let base_y = (bar_top + (bh + vh) / 2) as i32;
    let tx = (bx0 + 8) as i32;
    let split = (bx0 + fill_px) as i32;
    let lut_lit = make_alpha_lut(lit, ink_for(lit));
    let lut_unlit = make_alpha_lut(th.unlit, ink_for(th.unlit));
    let end_x = vfont.draw_str_split(fb, tx, base_y, buf.as_str(), split, &lut_lit, &lut_unlit);
    if !unit.is_empty() {
        let ufont = if big { &fonts.label } else { &fonts.small };
        ufont.draw_str_split(fb, end_x + 5, base_y, unit, split, &lut_lit, &lut_unlit);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_value_tile(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    cfg: &DashConfig,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
) {
    let bar_top = r.y + r.h - 46;
    let bar_h = 20usize;
    let (lo, hi, show) = slot_scale(slot.bar_kind, cfg);

    if full {
        fonts.bg.fill(fb, r.x, r.y, r.w, r.h);
        let lbl_lut = make_alpha_lut(th.bg, if alarm { th.warn } else { th.text });
        let unit_lut = make_alpha_lut(th.bg, th.dim);
        fonts
            .small
            .draw_str_lut(fb, (r.x + 2) as i32, (r.y + 14) as i32, slot.label.as_str(), &lbl_lut);
        fonts
            .small
            .draw_str_right_lut(fb, (r.x + r.w - 2) as i32, (r.y + 14) as i32, slot.unit.as_str(), &unit_lut);
        // Bar frame + scale numbers
        fill_rect(fb, r.x, bar_top, r.w, bar_h, th.line);
        if show {
            let lut = make_alpha_lut(th.bg, th.text);
            let mut buf = StackStr::<16>::new();
            let base = (bar_top + bar_h + 16) as i32;
            fmt_scale_num(&mut buf, lo);
            fonts.small.draw_str_lut(fb, r.x as i32, base, buf.as_str(), &lut);
            fmt_scale_num(&mut buf, (lo + hi) * 0.5);
            fonts.small.draw_str_centered_lut(fb, (r.x + r.w / 2) as i32, base, buf.as_str(), &lut);
            fmt_scale_num(&mut buf, hi);
            fonts.small.draw_str_right_lut(fb, (r.x + r.w) as i32, base, buf.as_str(), &lut);
        }
    } else {
        fonts.bg.fill(fb, r.x, r.y + 18, r.w, bar_top - 4 - (r.y + 18));
    }

    // Big right-aligned value
    let val_lut = make_alpha_lut(th.bg, if alarm { th.warn } else { th.text });
    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let vfont = if fonts.num.measure_str(buf.as_str()) <= (r.w - 4) as i32 {
        &fonts.num
    } else {
        &fonts.num_md
    };
    vfont.draw_str_right_lut(fb, (r.x + r.w - 2) as i32, (bar_top - 8) as i32, buf.as_str(), &val_lut);

    // Framed bar: lit part + dark track, split into quarters by background-coloured gaps
    let ratio = slot_ratio(slot, scaled_val, cfg);
    let ix = r.x + 2;
    let iw = r.w - 4;
    let iy = bar_top + 2;
    let ih = bar_h - 4;
    let fill_px = ((ratio * iw as f32).round() as usize).min(iw);
    let lit = if alarm || ratio >= 0.88 { th.warn } else { th.accent };
    fill_rect(fb, ix, iy, fill_px, ih, lit);
    fill_rect(fb, ix + fill_px, iy, iw - fill_px, ih, th.face);
    for q in 1..4usize {
        fill_rect(fb, ix + (q * iw) / 4 - 1, iy, 2, ih, th.line);
    }
}

/// One channel-list row: small caption + unit, big right-aligned value; alarm = red row.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_list_row(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    r: TileRect,
    slot: &ResolvedSlot,
    scaled_val: i32,
    alarm: bool,
    full: bool,
) {
    let row_bg = if alarm { th.warn } else { th.bg };
    let x0 = r.x - 12;
    if full {
        if alarm {
            fill_rect(fb, x0, r.y + 2, r.w + 24, r.h - 3, th.warn);
        } else {
            fonts.bg.fill(fb, x0, r.y + 2, r.w + 24, r.h - 3);
        }
        let cap_lut = make_alpha_lut(row_bg, if alarm { dim_white() } else { lerp_rgb565(th.bg, th.text, 200) });
        let unit_lut = make_alpha_lut(row_bg, if alarm { dim_white() } else { th.dim });
        let end = fonts
            .small_bold
            .draw_str_split(fb, r.x as i32, (r.y + 22) as i32, slot.label.as_str(), i32::MAX, &cap_lut, &cap_lut);
        fonts.small.draw_str_lut(fb, end + 5, (r.y + 22) as i32, slot.unit.as_str(), &unit_lut);
    } else if alarm {
        fill_rect(fb, r.x, r.y + 26, r.w + 4, 52, th.warn);
    } else {
        fonts.bg.fill(fb, r.x, r.y + 26, r.w + 4, 52);
    }

    let mut buf = StackStr::<16>::new();
    format_slot_value(&mut buf, slot, scaled_val);
    let lut = make_alpha_lut(row_bg, if alarm { dim_white() } else { th.text });
    let font = if fonts.num.measure_str(buf.as_str()) <= r.w as i32 { &fonts.num } else { &fonts.num_md };
    font.draw_str_right_lut(fb, (r.x + r.w) as i32, (r.y + 72) as i32, buf.as_str(), &lut);
}

/// Draws `value` + smaller `unit` as one horizontally centred group sharing a baseline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_value_unit_centered(
    fb: &mut [u16],
    vfont: &LvFont,
    ufont: &LvFont,
    cx: i32,
    base_y: i32,
    value: &str,
    unit: &str,
    vlut: &[u16; 16],
    ulut: &[u16; 16],
) {
    let vw = vfont.measure_str(value);
    let uw = ufont.measure_str(unit);
    let gap = if unit.is_empty() { 0 } else { 8 };
    let x0 = cx - (vw + gap + uw) / 2;
    vfont.draw_str_lut(fb, x0, base_y, value, vlut);
    if !unit.is_empty() {
        ufont.draw_str_lut(fb, x0 + vw + gap, base_y, unit, ulut);
    }
}

/// Heavy italic gear digit, optically centred (compensates the italic overhang).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_gear(fb: &mut [u16], font: &LvFont, cx: i32, base_y: i32, gear: i8, col: u16, bg: u16, overhang: i32) {
    let lut = make_alpha_lut(bg, col);
    let s = format_gear_str(gear);
    let w = font.measure_str(s);
    font.draw_str_lut(fb, cx - (w + overhang) / 2, base_y, s, &lut);
}

/// Static metallic bezel around the smooth RPM ribbon.
#[inline(never)]
pub(crate) fn draw_ribbon_bezel(fb: &mut [u16], fonts: &DashFonts, th: &Theme) {
    let track = fonts.rpm_cache.track_lut[RPM_BAR_H / 2];
    fill_rect(fb, RPM_BAR_X - 2, RPM_BAR_Y - 2, RPM_BAR_W + 4, RPM_BAR_H + 4, lerp_rgb565(track, th.accent, 55));
    fill_rect(fb, RPM_BAR_X - 1, RPM_BAR_Y - 1, RPM_BAR_W + 2, RPM_BAR_H + 2, scale_rgb565(track, 150));
}

/// Smooth RPM ribbon: continuous gradient with gloss rows, an 18 px trailing glow and a
/// sub-pixel anti-aliased needle tip. Only the changed column range `[dx0..dx1)` is repainted;
/// scale numbers are redrawn only when a 1000-RPM threshold is crossed.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_rpm_ribbon(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    prev: &mut FbState,
    full_redraw: bool,
    smooth_rpm: f32,
    shift_flash: bool,
) {
    let cache = &fonts.rpm_cache;
    let rpm_max = cache.rpm_max;
    let rpm_shift = cache.rpm_shift;
    let shift_px = cache.shift_px;

    let rpm_ratio = (smooth_rpm / rpm_max).clamp(0.0, 1.0);
    let exact_px = rpm_ratio * (RPM_BAR_W as f32);
    let full_px = (exact_px as usize).min(RPM_BAR_W);
    let frac_u8 = if full_px < RPM_BAR_W {
        ((exact_px - (full_px as f32)) * 255.0).clamp(0.0, 255.0) as u8
    } else {
        0
    };

    let bar_changed = full_redraw
        || prev.bar_flash != shift_flash
        || prev.bar_px != full_px
        || prev.bar_frac != frac_u8;

    if bar_changed {
        let (dx0, dx1) = if full_redraw || prev.bar_flash != shift_flash {
            (0, RPM_BAR_W)
        } else {
            let min_px = prev.bar_px.min(full_px);
            let max_px = prev.bar_px.max(full_px);
            (min_px.saturating_sub(RPM_GLOW_PX + 2), (max_px + 4).min(RPM_BAR_W))
        };

        let lit_base = if shift_flash { RPM_BAR_W * 3 } else { 0 };
        let glow_start = full_px.saturating_sub(RPM_GLOW_PX);
        let glow_amp = (150 * full_px.min(RPM_GLOW_PX)) / RPM_GLOW_PX;

        let base_x0 = dx0.min(glow_start);
        let base_x1 = dx1.min(glow_start);
        let glow_x0 = dx0.max(glow_start).min(dx1).min(full_px);
        let glow_x1 = dx1.min(full_px);
        let glow_len = glow_x1.saturating_sub(glow_x0);

        let tip_col = if shift_flash || full_px >= shift_px {
            rgb888_to_565(255, 245, 235)
        } else {
            rgb888_to_565(255, 252, 235)
        };

        // <= 18 px trailing glow + C0-continuous sub-pixel anti-aliased needle tip (stack scratch)
        let mut glow_core = [0u16; RPM_GLOW_PX];
        let mut glow_gloss = [0u16; RPM_GLOW_PX];
        let mut glow_deep = [0u16; RPM_GLOW_PX];
        for i in 0..glow_len {
            let x = glow_x0 + i;
            let base_c = cache.lit_lut[lit_base + x];
            let dist = full_px - x;
            let glow_t = (((RPM_GLOW_PX.saturating_sub(dist)) * glow_amp) / RPM_GLOW_PX) as u8;
            let glow_c = lerp_rgb565(base_c, 0xFFFF, glow_t);

            let (core_c, gloss_c, deep_c) = if x + 1 == full_px {
                (tip_col, tip_col, tip_col)
            } else if x + 2 == full_px {
                let trail_t = 255u8.wrapping_sub(frac_u8);
                let g_gloss = lerp_rgb565(glow_c, 0xFFFF, 68);
                let g_deep = scale_rgb565(glow_c, 195);
                (
                    lerp_rgb565(glow_c, tip_col, trail_t),
                    lerp_rgb565(g_gloss, tip_col, trail_t),
                    lerp_rgb565(g_deep, tip_col, trail_t),
                )
            } else {
                (glow_c, lerp_rgb565(glow_c, 0xFFFF, 68), scale_rgb565(glow_c, 195))
            };
            glow_core[i] = core_c;
            glow_gloss[i] = gloss_c;
            glow_deep[i] = deep_c;
        }

        let has_frac_edge = full_px < RPM_BAR_W && frac_u8 > 0 && full_px >= dx0 && full_px < dx1;
        let unlit_start = if full_px < RPM_BAR_W && frac_u8 > 0 { full_px + 1 } else { full_px };
        let unlit_x0 = dx0.max(unlit_start).min(dx1);

        let lit_lut = &cache.lit_lut;
        let track = &cache.track_lut;
        for dy in 0..RPM_BAR_H {
            let row_start = (RPM_BAR_Y + dy) * LCD_WIDTH + RPM_BAR_X;
            let (src_off, glow_row): (usize, &[u16; RPM_GLOW_PX]) = if dy < 15 {
                (lit_base + RPM_BAR_W, &glow_gloss)
            } else if dy < RPM_BAR_H - 8 {
                (lit_base, &glow_core)
            } else {
                (lit_base + RPM_BAR_W * 2, &glow_deep)
            };

            if base_x0 < base_x1 {
                fb[row_start + base_x0..row_start + base_x1]
                    .copy_from_slice(&lit_lut[src_off + base_x0..src_off + base_x1]);
            }
            if glow_len > 0 {
                fb[row_start + glow_x0..row_start + glow_x1].copy_from_slice(&glow_row[..glow_len]);
            }
            if has_frac_edge {
                let track_bg = if full_px < shift_px { track[dy] } else { track[RPM_BAR_H + dy] };
                fb[row_start + full_px] = lerp_rgb565(track_bg, tip_col, frac_u8);
            }
            if unlit_x0 < dx1 {
                let norm_end = dx1.min(shift_px);
                if unlit_x0 < norm_end {
                    fb[row_start + unlit_x0..row_start + norm_end].fill(track[dy]);
                }
                let red_start = unlit_x0.max(shift_px);
                if red_start < dx1 {
                    fb[row_start + red_start..row_start + dx1].fill(track[RPM_BAR_H + dy]);
                }
            }
        }

        // Redline threshold marker line (only if overlapping `[dx0..dx1)`)
        if shift_px > 2 && shift_px < RPM_BAR_W - 2 {
            let m0 = shift_px.max(dx0);
            let m1 = (shift_px + 2).min(dx1);
            if m0 < m1 {
                fill_rect(fb, RPM_BAR_X + m0, RPM_BAR_Y, m1 - m0, RPM_BAR_H, cache.marker_col);
            }
        }

        // Bottom scale ticks every 250 RPM overlapping `[dx0..dx1)`
        let n_ticks = ((rpm_max / 250.0 + 1e-3).floor() as usize).max(1);
        for t in 0..=n_ticks {
            let bx = (((t as f32 * 250.0) / rpm_max) * (RPM_BAR_W - 1) as f32) as usize;
            let is_major = t % 4 == 0;
            let is_half = t % 2 == 0;
            let tick_w = if is_major { 2 } else { 1 };
            let bx0 = bx.saturating_sub(tick_w / 2);
            let bx1 = bx0 + tick_w;
            if bx1 <= dx0 || bx0 >= dx1 {
                continue;
            }
            let tick_h = if is_major { 8 } else if is_half { 5 } else { 3 };
            let t_col = if bx >= shift_px {
                th.warn
            } else if bx <= full_px {
                th.text
            } else {
                cache.tick_dim
            };
            fill_rect(fb, RPM_BAR_X + bx0, RPM_BAR_Y + RPM_BAR_H - tick_h, tick_w, tick_h, t_col);
        }

        prev.bar_px = full_px;
        prev.bar_frac = frac_u8;
        prev.bar_flash = shift_flash;
    }

    // Scale numbers (`0..=max_k`) below the bar — redrawn ONLY when a 1000-RPM threshold crosses
    let max_k = cache.max_k;
    let mut rpm_lit_mask: u16 = 0;
    for k in 0..=max_k {
        let k_rpm = (k as f32) * 1000.0;
        if k_rpm < rpm_shift && smooth_rpm >= k_rpm {
            rpm_lit_mask |= 1u16 << k;
        }
    }

    if full_redraw || prev.rpm_lit_mask != rpm_lit_mask {
        let diff = if full_redraw { u16::MAX } else { prev.rpm_lit_mask ^ rpm_lit_mask };
        if full_redraw {
            fonts.bg.fill(fb, 12, 60, LCD_WIDTH - 24, 28);
        }
        let lut_warn = make_alpha_lut(th.bg, th.warn);
        let lut_lit = make_alpha_lut(th.bg, th.text);
        let lut_dim = make_alpha_lut(th.bg, th.dim);

        let mut lbl_buf = StackStr::<8>::new();
        for k in 0..=max_k {
            if (diff & (1u16 << k)) == 0 {
                continue;
            }
            let tx = RPM_BAR_X + ((((k as f32) * 1000.0) / rpm_max) * (RPM_BAR_W - 1) as f32) as usize;
            let cx = (tx as i32).clamp((RPM_BAR_X + 10) as i32, (RPM_BAR_X + RPM_BAR_W - 10) as i32);
            if !full_redraw {
                fonts.bg.fill(fb, (cx - 18).max(8) as usize, 61, 36, 26);
            }
            lbl_buf.clear();
            let _ = write!(&mut lbl_buf, "{}", k);
            let k_rpm = (k as f32) * 1000.0;
            let lut = if k_rpm >= rpm_shift {
                &lut_warn
            } else if (rpm_lit_mask & (1u16 << k)) != 0 {
                &lut_lit
            } else {
                &lut_dim
            };
            fonts
                .label
                .draw_str_centered_lut(fb, cx, (RPM_BAR_Y + RPM_BAR_H + 24) as i32, lbl_buf.as_str(), lut);
        }
        prev.rpm_lit_mask = rpm_lit_mask;
    }
}

// ============================================================================
// Bottom accent band (ODO / TRIP / CAN) and EGT alarm banner
// ============================================================================

pub(crate) const BAND_Y: usize = 420;
pub(crate) const BAND_H: usize = LCD_HEIGHT - BAND_Y;

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_bottom_band(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    prev: &mut FbState,
    full: bool,
    odometer_km: f64,
    trip_km: f64,
    can_online: bool,
    demo_mode: bool,
    design: u8,
) {
    let odo_tenths = ((odometer_km.max(0.0) * 10.0).round() as u64).min(9_999_999);
    let trip_tenths = ((trip_km.max(0.0) * 10.0).round() as u32).min(99_999);
    let status_mode: u8 = if can_online {
        2
    } else if demo_mode {
        1
    } else {
        0
    };

    if !full && prev.odo_tenths == odo_tenths && prev.trip_tenths == trip_tenths && prev.status_mode == status_mode {
        return;
    }

    let original = crate::designs::is_original(design);
    let (val_y, lut, lut_warn) = if original {
        let band = th.accent;
        let ink = ink_for(band);
        fill_rect(fb, 0, BAND_Y, LCD_WIDTH, BAND_H, band);
        let lut = make_alpha_lut(band, ink);
        let lut_warn = make_alpha_lut(band, th.warn);

        let cap_y = (BAND_Y + 17) as i32;
        let val_y = (BAND_Y + 52) as i32;
        fonts.small.draw_str_lut(fb, 14, cap_y, "ODO", &lut);
        fonts.small.draw_str_lut(fb, 300, cap_y, "TRIP", &lut);
        fonts.small.draw_str_right_lut(fb, 786, cap_y, "CAN BUS", &lut);
        (val_y, lut, lut_warn)
    } else {
        // Dark strip with a thin accent rule on top; captions dimmed, values in the text colour
        let band = card_color(th);
        fill_rect(fb, 0, BAND_Y, LCD_WIDTH, BAND_H, band);
        fill_rect(fb, 0, BAND_Y, LCD_WIDTH, 2, th.accent);
        let lut = make_alpha_lut(band, th.text);
        let cap = make_alpha_lut(band, th.dim);
        let lut_warn = make_alpha_lut(band, th.warn);
        fill_rect(fb, 284, BAND_Y + 12, 1, BAND_H - 22, lerp_rgb565(band, th.line, 120));
        fill_rect(fb, 540, BAND_Y + 12, 1, BAND_H - 22, lerp_rgb565(band, th.line, 120));

        let cap_y = (BAND_Y + 19) as i32;
        let val_y = (BAND_Y + 53) as i32;
        fonts.small_bold.draw_str_lut(fb, 14, cap_y, "ODO", &cap);
        fonts.small_bold.draw_str_lut(fb, 300, cap_y, "TRIP", &cap);
        fonts.small_bold.draw_str_right_lut(fb, 786, cap_y, "CAN", &cap);
        (val_y, lut, lut_warn)
    };
    let mut buf = StackStr::<32>::new();
    let _ = write!(&mut buf, "{:06}.{}", odo_tenths / 10, odo_tenths % 10);
    let x = 14 + fonts.num_md.measure_str(buf.as_str());
    fonts.num_md.draw_str_lut(fb, 14, val_y, buf.as_str(), &lut);
    fonts.label.draw_str_lut(fb, x + 6, val_y, "km", &lut);

    buf.clear();
    let _ = write!(&mut buf, "{:03}.{}", trip_tenths / 10, trip_tenths % 10);
    let x = 300 + fonts.num_md.measure_str(buf.as_str());
    fonts.num_md.draw_str_lut(fb, 300, val_y, buf.as_str(), &lut);
    fonts.label.draw_str_lut(fb, x + 6, val_y, "km", &lut);

    let (status_str, slut) = match status_mode {
        2 => ("ONLINE 500K", &lut),
        1 => ("DEMO SIM", &lut),
        _ => ("NO SIGNAL", &lut_warn),
    };
    let sw = fonts.label.measure_str(status_str);
    fonts.label.draw_str_right_lut(fb, 786, val_y - 2, status_str, slut);
    if !original {
        let dot = if status_mode == 2 { th.accent } else { th.warn };
        fill_circle(fb, 786 - sw - 14, val_y - 10, 6, dot);
    }

    prev.odo_tenths = odo_tenths;
    prev.trip_tenths = trip_tenths;
    prev.status_mode = status_mode;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_egt_alarm_banner(
    fb: &mut [u16],
    fonts: &DashFonts,
    th: &Theme,
    prev: &mut FbState,
    full: bool,
    egt_c: f32,
    threshold_c: f32,
    blink_on: bool,
) {
    let egt_val_i32 = egt_c.round() as i32;
    let blink_changed = full || prev.egt_blink != blink_on;

    if !blink_changed && prev.egt_val_i32 == egt_val_i32 {
        return;
    }

    if blink_changed {
        // Pulsing screen-edge frame
        if blink_on {
            fill_rect(fb, 0, 0, LCD_WIDTH, 6, th.warn);
            fill_rect(fb, 0, 0, 6, BAND_Y, th.warn);
            fill_rect(fb, LCD_WIDTH - 6, 0, 6, BAND_Y, th.warn);
        } else {
            fonts.bg.fill(fb, 0, 0, LCD_WIDTH, 6);
            fonts.bg.fill(fb, 0, 0, 6, BAND_Y);
            fonts.bg.fill(fb, LCD_WIDTH - 6, 0, 6, BAND_Y);
        }
    }

    let banner_bg = if blink_on { th.warn } else { scale_rgb565(th.warn, 110) };
    let text_col = if blink_on { dim_white() } else { rgb888_to_565(255, 210, 0) };
    fill_rect(fb, 0, BAND_Y, LCD_WIDTH, BAND_H, banner_bg);
    let cap_lut = make_alpha_lut(banner_bg, dim_white());
    let text_lut = make_alpha_lut(banner_bg, text_col);

    fonts.small.draw_str_lut(fb, 14, (BAND_Y + 17) as i32, "EGT ALARM", &cap_lut);
    let mut msg = StackStr::<16>::new();
    let _ = write!(&mut msg, "{}", egt_val_i32);
    let x = 14 + fonts.num_md.measure_str(msg.as_str());
    fonts.num_md.draw_str_lut(fb, 14, (BAND_Y + 52) as i32, msg.as_str(), &text_lut);
    fonts.label.draw_str_lut(fb, x + 6, (BAND_Y + 52) as i32, "C", &text_lut);

    let mut msg = StackStr::<64>::new();
    let _ = write!(&mut msg, "LIMIT {} C - ZMNIEJSZ OBCIAZENIE!", threshold_c.round() as i32);
    fonts
        .label
        .draw_str_right_lut(fb, 786, (BAND_Y + 46) as i32, msg.as_str(), &text_lut);

    prev.egt_blink = blink_on;
    prev.egt_val_i32 = egt_val_i32;
}

// ============================================================================
// Primitives
// ============================================================================

#[inline(always)]
pub(crate) fn format_gear_str(gear: i8) -> &'static str {
    match gear {
        -1 => "R",
        0 => "N",
        1 => "1",
        2 => "2",
        3 => "3",
        4 => "4",
        5 => "5",
        6 => "6",
        7 => "7",
        8 => "8",
        _ => "N",
    }
}

#[inline(always)]
pub(crate) fn gear_fg_color(gear: i8, cfg: &DashConfig, shift_active: bool) -> u16 {
    if shift_active || gear < 0 {
        cfg.warning_color_rgb565
    } else if gear == 0 {
        dim_text(rgb888_to_565(75, 235, 145))
    } else {
        cfg.text_color_rgb565
    }
}

#[inline(always)]
pub(crate) fn fill_rect(fb: &mut [u16], x: usize, y: usize, w: usize, h: usize, color: u16) {
    let x_end = (x + w).min(LCD_WIDTH);
    let y_end = (y + h).min(LCD_HEIGHT);
    if x >= x_end || y >= y_end {
        return;
    }
    for row in y..y_end {
        let start = row * LCD_WIDTH + x;
        let end = row * LCD_WIDTH + x_end;
        fb[start..end].fill(color);
    }
}

#[inline]
fn format_slot_value(buf: &mut StackStr<16>, slot: &ResolvedSlot, scaled_val: i32) {
    buf.clear();
    let sign = if scaled_val < 0 { "-" } else { "" };
    let abs_v = scaled_val.unsigned_abs();
    match slot.decimals {
        1 => {
            let _ = write!(buf, "{}{}.{}", sign, abs_v / 10, abs_v % 10);
        }
        2 => {
            let _ = write!(buf, "{}{}.{:02}", sign, abs_v / 100, abs_v % 100);
        }
        _ => {
            let _ = write!(buf, "{}{}", sign, abs_v);
        }
    }
}

#[inline(never)]
pub(crate) fn fill_circle(fb: &mut [u16], cx: i32, cy: i32, r: i32, color: u16) {
    if r <= 0 {
        return;
    }
    let r2 = r * r;
    let y0 = (cy - r).max(0);
    let y1 = (cy + r).min((LCD_HEIGHT - 1) as i32);
    for py in y0..=y1 {
        let dy = py - cy;
        let rem = r2 - dy * dy;
        if rem < 0 {
            continue;
        }
        let dx = (rem as f32).sqrt() as i32;
        let x0 = (cx - dx).max(0) as usize;
        let x1 = (cx + dx).min((LCD_WIDTH - 1) as i32) as usize;
        if x0 <= x1 {
            let row_off = (py as usize) * LCD_WIDTH;
            fb[row_off + x0..=row_off + x1].fill(color);
        }
    }
}

#[inline(never)]
pub(crate) fn draw_circle_ring(fb: &mut [u16], cx: i32, cy: i32, r_outer: f32, r_inner: f32, color: u16) {
    let r_max = (r_outer + 1.5).ceil() as i32;
    let y0 = (cy - r_max).max(0);
    let y1 = (cy + r_max).min((LCD_HEIGHT - 1) as i32);
    let x0 = (cx - r_max).max(0);
    let x1 = (cx + r_max).min((LCD_WIDTH - 1) as i32);

    for py in y0..=y1 {
        let dy = (py - cy) as f32;
        let dy2 = dy * dy;
        let row_off = (py as usize) * LCD_WIDTH;
        for px in x0..=x1 {
            let dx = (px - cx) as f32;
            let dist = (dx * dx + dy2).sqrt();
            if dist >= r_inner - 1.0 && dist <= r_outer + 1.0 {
                let cov_in = (dist - (r_inner - 0.5)).clamp(0.0, 1.0);
                let cov_out = ((r_outer + 0.5) - dist).clamp(0.0, 1.0);
                let cov = cov_in.min(cov_out);
                if cov > 0.02 {
                    let idx = row_off + (px as usize);
                    if cov >= 0.98 {
                        fb[idx] = color;
                    } else {
                        let t = (cov * 255.0) as u8;
                        fb[idx] = lerp_rgb565(fb[idx], color, t);
                    }
                }
            }
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_arc_ring(
    fb: &mut [u16],
    cx: i32,
    cy: i32,
    r_outer: f32,
    r_inner: f32,
    start_deg: f32,
    end_deg: f32,
    color: u16,
) {
    let span = end_deg - start_deg;
    if span <= 0.1 {
        return;
    }
    let r_max = (r_outer + 1.5).ceil() as i32;
    let y0 = (cy - r_max).max(0);
    let y1 = (cy + r_max).min((LCD_HEIGHT - 1) as i32);
    let x0 = (cx - r_max).max(0);
    let x1 = (cx + r_max).min((LCD_WIDTH - 1) as i32);
    let rad_to_deg = 180.0 / core::f32::consts::PI;

    for py in y0..=y1 {
        let dy = (py - cy) as f32;
        let dy2 = dy * dy;
        let row_off = (py as usize) * LCD_WIDTH;
        for px in x0..=x1 {
            let dx = (px - cx) as f32;
            let dist = (dx * dx + dy2).sqrt();
            if dist >= r_inner - 1.0 && dist <= r_outer + 1.0 {
                let deg = dy.atan2(dx) * rad_to_deg;
                let rel = (deg - start_deg).rem_euclid(360.0);
                if rel <= span {
                    let cov_in = (dist - (r_inner - 0.5)).clamp(0.0, 1.0);
                    let cov_out = ((r_outer + 0.5) - dist).clamp(0.0, 1.0);
                    let cov = cov_in.min(cov_out);
                    if cov > 0.02 {
                        let idx = row_off + (px as usize);
                        if cov >= 0.98 {
                            fb[idx] = color;
                        } else {
                            let t = (cov * 255.0) as u8;
                            fb[idx] = lerp_rgb565(fb[idx], color, t);
                        }
                    }
                }
            }
        }
    }
}

/// Anti-aliased tapered line segment (gauge ticks).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_tapered_line_aa(
    fb: &mut [u16],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    half_thick_start: f32,
    half_thick_end: f32,
    color: u16,
) {
    let abx = x1 - x0;
    let aby = y1 - y0;
    let len_sq = abx * abx + aby * aby;
    if len_sq < 0.01 {
        return;
    }
    let pad = (half_thick_start.max(half_thick_end) + 2.0).ceil() as i32;
    let bx0 = (x0.min(x1).floor() as i32 - pad).max(0);
    let bx1 = (x0.max(x1).ceil() as i32 + pad).min((LCD_WIDTH - 1) as i32);
    let by0 = (y0.min(y1).floor() as i32 - pad).max(0);
    let by1 = (y0.max(y1).ceil() as i32 + pad).min((LCD_HEIGHT - 1) as i32);
    let inv_len_sq = 1.0 / len_sq;

    for py in by0..=by1 {
        let row_off = (py as usize) * LCD_WIDTH;
        let pyf = py as f32;
        for px in bx0..=bx1 {
            let apx = (px as f32) - x0;
            let apy = pyf - y0;
            let t = ((apx * abx + apy * aby) * inv_len_sq).clamp(0.0, 1.0);
            let dx = (px as f32) - (x0 + abx * t);
            let dy = pyf - (y0 + aby * t);
            let dist = (dx * dx + dy * dy).sqrt();
            let half_w = half_thick_start + (half_thick_end - half_thick_start) * t;
            if dist <= half_w + 0.8 {
                let cov = ((half_w + 0.8) - dist).clamp(0.0, 1.0);
                if cov > 0.04 {
                    let idx = row_off + (px as usize);
                    if cov >= 0.96 {
                        fb[idx] = color;
                    } else {
                        fb[idx] = lerp_rgb565(fb[idx], color, (cov * 255.0) as u8);
                    }
                }
            }
        }
    }
}
