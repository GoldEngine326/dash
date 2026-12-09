"""Generates the ECUMASTER-style Roboto `.fnt` files embedded by `src/ui.rs`.

Writes the LVGL binary font format (`lv_font_conv --format bin --bpp 4 --no-compress`)
that `LvFont::from_fnt_scaled` parses: chunks `head`, `cmap` (sparse-tiny), `loca` (u32),
`glyf` (uncompressed 4-bpp bitstream). Only ASCII (< 128) glyphs are emitted.

Requires Pillow. Roboto is licensed under the Apache License 2.0 (see src/fonts/ROBOTO_NOTICE.txt).

Usage:
    python tools/gen_fonts.py <dir containing Roboto-*.ttf>
"""

import os
import struct
import sys

from PIL import Image, ImageDraw, ImageFont

OUT_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "fonts")

DIGITS = "0123456789"
ASCII = "".join(chr(c) for c in range(0x20, 0x7F))

# (output name, ttf file, em size px, stroke px (faux-black weight), glyph set)
FONTS = [
    ("roboto_gear_xl.fnt", "Roboto-BoldItalic.ttf", 212, 5, DIGITS + "NR-"),
    ("roboto_gear_round.fnt", "Roboto-Bold.ttf", 84, 0, DIGITS + "NR-"),
    ("roboto_speed_xl.fnt", "Roboto-Regular.ttf", 172, 0, DIGITS + " -."),
    ("roboto_speed.fnt", "Roboto-Regular.ttf", 108, 0, DIGITS + " -."),
    ("roboto_small_bold.fnt", "Roboto-Bold.ttf", 17, 0, ASCII),
    ("roboto_num.fnt", "Roboto-Regular.ttf", 58, 0, DIGITS + " -.:"),
    ("roboto_num_md.fnt", "Roboto-Regular.ttf", 40, 0, DIGITS + " -.:"),
    ("roboto_label.fnt", "Roboto-Regular.ttf", 22, 0, ASCII),
    ("roboto_small.fnt", "Roboto-Regular.ttf", 16, 0, ASCII),
]


def bits_unsigned(v):
    return max(1, int(v).bit_length())


def bits_signed(lo, hi):
    n = 1
    while not (-(1 << (n - 1)) <= lo and hi <= (1 << (n - 1)) - 1):
        n += 1
    return n


class BitWriter:
    def __init__(self):
        self.out = bytearray()
        self.acc = 0
        self.n = 0

    def write(self, value, nbits):
        value &= (1 << nbits) - 1
        for i in range(nbits - 1, -1, -1):
            self.acc = (self.acc << 1) | ((value >> i) & 1)
            self.n += 1
            if self.n == 8:
                self.out.append(self.acc)
                self.acc = 0
                self.n = 0

    def flush(self):
        if self.n:
            self.out.append(self.acc << (8 - self.n))
            self.acc = 0
            self.n = 0
        return bytes(self.out)


def chunk(tag, body):
    return struct.pack("<I", len(body) + 8) + tag + body


def render_glyphs(ttf, size, stroke, chars):
    font = ImageFont.truetype(ttf, size)
    glyphs = []
    for ch in sorted(set(chars), key=ord):
        adv = int(round(font.getlength(ch))) + stroke
        x0, y0, x1, y1 = font.getbbox(ch, anchor="ls", stroke_width=stroke)
        w, h = max(0, x1 - x0), max(0, y1 - y0)
        if ch == " " or w == 0 or h == 0:
            glyphs.append((ord(ch), adv, 0, 0, 0, 0, b""))
            continue
        img = Image.new("L", (w, h), 0)
        ImageDraw.Draw(img).text(
            (-x0, -y0), ch, font=font, fill=255, anchor="ls", stroke_width=stroke, stroke_fill=255
        )
        a4 = bytes((v * 15 + 127) // 255 for v in img.tobytes())
        glyphs.append((ord(ch), adv, x0, -y1, w, h, a4))
    return font, glyphs


def build_fnt(ttf, size, stroke, chars):
    font, glyphs = render_glyphs(ttf, size, stroke, chars)
    adv_bits = bits_unsigned(max(g[1] for g in glyphs))
    xy_vals = [g[2] for g in glyphs] + [g[3] for g in glyphs]
    xy_bits = bits_signed(min(xy_vals), max(xy_vals))
    wh_bits = bits_unsigned(max(max(g[4], g[5]) for g in glyphs))

    # glyf: gid 0 is the empty "missing" glyph; offsets are relative to the raw chunk start.
    glyf_body = bytearray()
    offsets = [8]
    for _, adv, ox, oy, w, h, a4 in glyphs:
        bw = BitWriter()
        bw.write(adv, adv_bits)
        bw.write(ox, xy_bits)
        bw.write(oy, xy_bits)
        bw.write(w, wh_bits)
        bw.write(h, wh_bits)
        for a in a4:
            bw.write(a, 4)
        offsets.append(8 + len(glyf_body))
        glyf_body += bw.flush()

    loca_body = struct.pack("<I", len(offsets)) + b"".join(struct.pack("<I", o) for o in offsets)

    cps = [g[0] for g in glyphs]
    start = cps[0]
    sparse = b"".join(struct.pack("<H", cp - start) for cp in cps)
    data_off = 12 + 16  # chunk header (8) + subtable count (4) + one 16-byte subtable
    cmap_body = struct.pack("<I", 1) + struct.pack(
        "<IIHHHBB", data_off, start, cps[-1] - start + 1, 1, len(cps), 3, 0
    ) + sparse
    if len(cmap_body) % 4:
        cmap_body += b"\0" * (4 - len(cmap_body) % 4)

    ascent, descent = font.getmetrics()
    head_body = struct.pack(
        "<IHHHhhhhhhHHBBBBBBBBBBhH",
        1,  # version
        4,  # tables count
        size,
        ascent,
        -descent,
        ascent,
        -descent,
        0,  # typo line gap
        min(g[3] for g in glyphs),
        max(g[3] + g[5] for g in glyphs),
        0,  # default advance width
        16,  # kerning scale (unused)
        1,  # index_to_loc_format: u32 offsets
        0,  # glyph id format
        0,  # advance width format: integer px
        4,  # bpp
        xy_bits,
        wh_bits,
        adv_bits,
        0,  # compression: none
        0,  # subpixels
        0,  # padding
        0,  # underline position
        0,  # underline thickness
    )

    return (
        chunk(b"head", head_body)
        + chunk(b"cmap", cmap_body)
        + chunk(b"loca", loca_body)
        + chunk(b"glyf", bytes(glyf_body))
    )


def main():
    src = sys.argv[1] if len(sys.argv) > 1 else "."
    for name, ttf, size, stroke, chars in FONTS:
        data = build_fnt(os.path.join(src, ttf), size, stroke, chars)
        path = os.path.normpath(os.path.join(OUT_DIR, name))
        with open(path, "wb") as f:
            f.write(data)
        print(f"{name}: {len(data)} bytes")


if __name__ == "__main__":
    main()
