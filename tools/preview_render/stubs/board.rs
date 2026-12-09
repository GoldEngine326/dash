pub const LCD_WIDTH: usize = 800;
pub const LCD_HEIGHT: usize = 480;
pub const LCD_PIXELS: usize = LCD_WIDTH * LCD_HEIGHT;
pub fn set_backlight_pct(_p: u8) {}
pub struct RgbDisplay;
impl RgbDisplay {
    pub fn back_buffer_with_idx(&mut self) -> (usize, &mut [u16]) { unimplemented!() }
    pub fn present(&mut self) {}
}
