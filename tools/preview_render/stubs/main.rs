#![allow(dead_code, unused)]
pub mod board;
pub mod can;
pub mod designs;
pub mod state;
pub mod touch;
pub mod ui;
use std::io::Write;
fn main() {
    for d in 0..designs::DESIGN_COUNT {
        let fb = ui::render_preview(d);
        let mut out = Vec::with_capacity(fb.len() * 3);
        for px in fb {
            let r = ((px >> 11) & 0x1F) as u32; let g = ((px >> 5) & 0x3F) as u32; let b = (px & 0x1F) as u32;
            out.push((r * 255 / 31) as u8); out.push((g * 255 / 63) as u8); out.push((b * 255 / 31) as u8);
        }
        let mut f = std::fs::File::create(format!("design{}.ppm", d)).unwrap();
        write!(f, "P6\n800 480\n255\n").unwrap();
        f.write_all(&out).unwrap();
    }
}
