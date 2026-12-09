//! Board Support Package (BSP) for **Waveshare ESP32-S3-Touch-LCD-7**
//! Ported from `uaDASH-ref/common/board/board.c` & `ch422g.c` and Waveshare ST7262 specs.
//!
//! Hardware & anti-flicker specifics handled here:
//! - I2C Master on SDA=`GPIO8`, SCL=`GPIO9` (400 kHz)
//! - CH422G I/O Expander (`0x24` mode register, `0x38` output register):
//!   - `EXIO1`: `TP_RST` (HIGH)
//!   - `EXIO2`: `LCD_BL` switch (kept LOW during init, asserted HIGH after framebuffers are clean)
//!   - `EXIO3`: `LCD_RST` (HIGH)
//!   - `EXIO4`: `SD_CS` (HIGH = deselected)
//!   - `EXIO5`: `CAN_SEL` / `USB_SEL` (HIGH = route `GPIO19`/`GPIO20` to onboard CAN transceiver!)
//! - Backlight PWM (LEDC) on `GPIO6` @ 5 kHz, 10-bit (100% = `1024` pure DC, zero PWM strobe)
//! - 16-bit Parallel RGB565 Panel (`800x480` @ 20 MHz exact integer PCLK, ~48.8 Hz) initialized
//!   on **Core 1** so LCD `VSYNC` and GDMA `TX_EOF` bounce-buffer ISRs are isolated from Wi-Fi on Core 0.
//! - Tear-free hardware double-buffer synchronization via IRAM `on_bounce_frame_finish` ISR callback.

use core::sync::atomic::{AtomicBool, Ordering};
use esp_idf_sys as sys;
use log::{info, warn};
use std::ptr;

pub const LCD_WIDTH: usize = 800;
pub const LCD_HEIGHT: usize = 480;
pub const LCD_PIXELS: usize = LCD_WIDTH * LCD_HEIGHT;
pub const BOUNCE_BUFFER_LINES: usize = 16;
/// 20 MHz = 160 MHz PLL / 8 (exact integer divider -> 0% clock jitter, ~48.8 FPS refresh)
pub const LCD_PCLK_HZ: u32 = 20_000_000;

const I2C_PORT: sys::i2c_port_t = 0;

// Waveshare ESP32-S3-Touch-LCD-7 Pin Definitions (from uaDASH-ref/common/board/board.h)
pub const PIN_BACKLIGHT: i32 = sys::gpio_num_t_GPIO_NUM_6;
pub const PIN_CAN_RX: i32 = sys::gpio_num_t_GPIO_NUM_19;
pub const PIN_CAN_TX: i32 = sys::gpio_num_t_GPIO_NUM_20;

pub const PIN_I2C_SDA: i32 = sys::gpio_num_t_GPIO_NUM_8;
pub const PIN_I2C_SCL: i32 = sys::gpio_num_t_GPIO_NUM_9;
pub const PIN_TP_INT: i32 = sys::gpio_num_t_GPIO_NUM_4;

// RGB565 Control & Data Pins
const PIN_HENABLE: i32 = sys::gpio_num_t_GPIO_NUM_5;
const PIN_VSYNC: i32 = sys::gpio_num_t_GPIO_NUM_3;
const PIN_HSYNC: i32 = sys::gpio_num_t_GPIO_NUM_46;
const PIN_PCLK: i32 = sys::gpio_num_t_GPIO_NUM_7;

const PIN_R0: i32 = sys::gpio_num_t_GPIO_NUM_1;
const PIN_R1: i32 = sys::gpio_num_t_GPIO_NUM_2;
const PIN_R2: i32 = sys::gpio_num_t_GPIO_NUM_42;
const PIN_R3: i32 = sys::gpio_num_t_GPIO_NUM_41;
const PIN_R4: i32 = sys::gpio_num_t_GPIO_NUM_40;

const PIN_G0: i32 = sys::gpio_num_t_GPIO_NUM_39;
const PIN_G1: i32 = sys::gpio_num_t_GPIO_NUM_0;
const PIN_G2: i32 = sys::gpio_num_t_GPIO_NUM_45;
const PIN_G3: i32 = sys::gpio_num_t_GPIO_NUM_48;
const PIN_G4: i32 = sys::gpio_num_t_GPIO_NUM_47;
const PIN_G5: i32 = sys::gpio_num_t_GPIO_NUM_21;

const PIN_B0: i32 = sys::gpio_num_t_GPIO_NUM_14;
const PIN_B1: i32 = sys::gpio_num_t_GPIO_NUM_38;
const PIN_B2: i32 = sys::gpio_num_t_GPIO_NUM_18;
const PIN_B3: i32 = sys::gpio_num_t_GPIO_NUM_17;
const PIN_B4: i32 = sys::gpio_num_t_GPIO_NUM_10;

// CH422G synthetic 7-bit I2C addresses & output bitmasks
const CH422G_ADDR_WR_SET: u8 = 0x24;
const CH422G_ADDR_WR_IO: u8 = 0x38;

const CH422G_IO_TP_RST: u8 = 1 << 1;
const CH422G_IO_LCD_BL: u8 = 1 << 2;
const CH422G_IO_LCD_RST: u8 = 1 << 3;
const CH422G_IO_SD_CS: u8 = 1 << 4;
const CH422G_IO_CAN_SEL: u8 = 1 << 5; // HIGH routes GPIO19/20 to CAN transceiver

const CH422G_BASE_MASK: u8 =
    CH422G_IO_TP_RST | CH422G_IO_LCD_RST | CH422G_IO_SD_CS | CH422G_IO_CAN_SEL;

/// Internal-SRAM synchronization state shared with the IRAM `on_bounce_frame_finish` ISR.
/// Must be allocated with `MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT` when `CONFIG_LCD_RGB_ISR_IRAM_SAFE=y`.
#[repr(C)]
struct SyncContext {
    swap_pending: AtomicBool,
    sem_handle: sys::QueueHandle_t,
    sem_storage: sys::StaticQueue_t,
}

/// IRAM-safe ISR callback invoked by `esp_lcd` right after the last bounce buffer of the current
/// frame is filled and `panel->bb_fb_index` has switched to `panel->cur_fb_index`.
#[link_section = ".iram1"]
#[inline(never)]
unsafe extern "C" fn on_bounce_frame_finish(
    _panel: sys::esp_lcd_panel_handle_t,
    _edata: *const sys::esp_lcd_rgb_panel_event_data_t,
    user_ctx: *mut core::ffi::c_void,
) -> bool {
    if user_ctx.is_null() {
        return false;
    }
    let ctx = &*(user_ctx as *const SyncContext);
    if ctx.swap_pending.load(Ordering::Acquire) {
        ctx.swap_pending.store(false, Ordering::Release);
        let mut woken: sys::BaseType_t = 0;
        let _ = sys::xQueueGiveFromISR(ctx.sem_handle, &mut woken);
        return woken != 0;
    }
    false
}

/// Initializes I2C0, CH422G (`CAN_SEL=HIGH`, `LCD_RST=HIGH`, `LCD_BL=OFF`), and LEDC PWM (duty=0).
/// Call this once on Core 0 before starting CAN (TWAI) and spawning the Core 1 UI thread.
pub fn init_board_io() {
    unsafe {
        // Hold GPIO4 (GT911 TP_INT) low during CH422G reset release so GT911 selects I2C address 0x5D
        let tp_int_cfg = sys::gpio_config_t {
            pin_bit_mask: 1u64 << (PIN_TP_INT as u32),
            mode: sys::gpio_mode_t_GPIO_MODE_OUTPUT,
            pull_up_en: sys::gpio_pullup_t_GPIO_PULLUP_DISABLE,
            pull_down_en: sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE,
            intr_type: sys::gpio_int_type_t_GPIO_INTR_DISABLE,
        };
        sys::gpio_config(&tp_int_cfg);
        sys::gpio_set_level(PIN_TP_INT, 0);

        // Configure I2C0 master at 400 kHz on SDA=GPIO8, SCL=GPIO9
        let mut i2c_cfg: sys::i2c_config_t = core::mem::zeroed();
        i2c_cfg.mode = sys::i2c_mode_t_I2C_MODE_MASTER;
        i2c_cfg.sda_io_num = PIN_I2C_SDA;
        i2c_cfg.scl_io_num = PIN_I2C_SCL;
        i2c_cfg.sda_pullup_en = true;
        i2c_cfg.scl_pullup_en = true;
        i2c_cfg.__bindgen_anon_1.master.clk_speed = 400_000;

        sys::esp!(sys::i2c_param_config(I2C_PORT, &i2c_cfg)).expect("i2c_param_config failed");
        sys::esp!(sys::i2c_driver_install(I2C_PORT, i2c_cfg.mode, 0, 0, 0))
            .expect("i2c_driver_install failed");

        // 1. Write 0x01 to CH422G_ADDR_WR_SET (0x24) -> enable push-pull outputs
        let wr_set_data: [u8; 1] = [0x01];
        if let Err(e) = sys::esp!(sys::i2c_master_write_to_device(
            I2C_PORT,
            CH422G_ADDR_WR_SET,
            wr_set_data.as_ptr(),
            wr_set_data.len(),
            100
        )) {
            warn!("CH422G WR_SET write warning: {:?}", e);
        }

        // 2. Assert TP_RST | LCD_RST | SD_CS | CAN_SEL while keeping LCD_BL OFF until panel is ready
        let io_mask: [u8; 1] = [CH422G_BASE_MASK];
        if let Err(e) = sys::esp!(sys::i2c_master_write_to_device(
            I2C_PORT,
            CH422G_ADDR_WR_IO,
            io_mask.as_ptr(),
            io_mask.len(),
            100
        )) {
            warn!("CH422G WR_IO write warning: {:?}", e);
        }

        // 3. Configure 5 kHz 10-bit LEDC PWM with initial duty = 0 (off)
        init_backlight_pwm_off();

        std::thread::sleep(std::time::Duration::from_millis(100));
        info!("CH422G initialized: LCD_RST=HIGH, CAN_SEL(EXIO5)=HIGH, LCD_BL=OFF (awaiting panel)");
    }
}

pub struct RgbDisplay {
    panel_handle: sys::esp_lcd_panel_handle_t,
    fb0: *mut u16,
    fb1: *mut u16,
    active_back_idx: usize,
    sync_ctx: *mut SyncContext,
}

unsafe impl Send for RgbDisplay {}

impl RgbDisplay {
    /// Initializes the 800x480 RGB565 ST7262 panel and enables backlight once clean buffers stream.
    /// **Must be called on Core 1** (`ui_core1`) so LCD VSYNC and GDMA bounce-buffer interrupts
    /// are pinned to Core 1, isolated from Wi-Fi SoftAP / lwIP / CAN interrupts on Core 0.
    pub fn init(initial_brightness_pct: u8, initial_bg_rgb565: u16) -> Self {
        unsafe {
            let sync_ctx = sys::heap_caps_calloc(
                1,
                core::mem::size_of::<SyncContext>(),
                sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT,
            ) as *mut SyncContext;
            assert!(
                !sync_ctx.is_null(),
                "Failed to allocate RGB SyncContext in internal SRAM"
            );

            (*sync_ctx).swap_pending = AtomicBool::new(false);
            (*sync_ctx).sem_handle =
                sys::xQueueCreateCountingSemaphoreStatic(1, 0, &mut (*sync_ctx).sem_storage);
            assert!(
                !(*sync_ctx).sem_handle.is_null(),
                "Failed to create static frame sync semaphore"
            );

            let mut panel_config: sys::esp_lcd_rgb_panel_config_t = core::mem::zeroed();
            panel_config.clk_src = sys::soc_periph_lcd_clk_src_t_LCD_CLK_SRC_DEFAULT;
            // 20 MHz = 160 MHz PLL / 8 (exact integer divider -> 0% clock jitter, ~48.8 Hz refresh)
            panel_config.timings.pclk_hz = LCD_PCLK_HZ;
            panel_config.timings.h_res = LCD_WIDTH as u32;
            panel_config.timings.v_res = LCD_HEIGHT as u32;
            panel_config.timings.hsync_pulse_width = 4;
            panel_config.timings.hsync_back_porch = 8;
            panel_config.timings.hsync_front_porch = 8;
            panel_config.timings.vsync_pulse_width = 4;
            panel_config.timings.vsync_back_porch = 8;
            panel_config.timings.vsync_front_porch = 8;
            // Sitronix ST7262 polarity (Waveshare ESP32-S3-Touch-LCD-7):
            // HSYNC/VSYNC idle high (active low pulses), DE active high (idle low), sample on falling PCLK.
            panel_config.timings.flags.set_hsync_idle_low(0);
            panel_config.timings.flags.set_vsync_idle_low(0);
            panel_config.timings.flags.set_de_idle_high(0);
            panel_config.timings.flags.set_pclk_active_neg(1);
            panel_config.timings.flags.set_pclk_idle_high(0);

            panel_config.data_width = 16;
            panel_config.bits_per_pixel = 16;
            panel_config.num_fbs = 2;
            panel_config.bounce_buffer_size_px = LCD_WIDTH * BOUNCE_BUFFER_LINES;
            panel_config.sram_trans_align = 4;
            panel_config.psram_trans_align = 64;
            panel_config.hsync_gpio_num = PIN_HSYNC;
            panel_config.vsync_gpio_num = PIN_VSYNC;
            panel_config.de_gpio_num = PIN_HENABLE;
            panel_config.pclk_gpio_num = PIN_PCLK;
            panel_config.disp_gpio_num = sys::gpio_num_t_GPIO_NUM_NC;
            panel_config.data_gpio_nums = [
                PIN_B0, PIN_B1, PIN_B2, PIN_B3, PIN_B4,
                PIN_G0, PIN_G1, PIN_G2, PIN_G3, PIN_G4, PIN_G5,
                PIN_R0, PIN_R1, PIN_R2, PIN_R3, PIN_R4,
            ];
            panel_config.flags.set_fb_in_psram(1);

            let mut panel_handle: sys::esp_lcd_panel_handle_t = ptr::null_mut();
            sys::esp!(sys::esp_lcd_new_rgb_panel(&panel_config, &mut panel_handle))
                .expect("esp_lcd_new_rgb_panel failed");

            let mut fb0_void: *mut core::ffi::c_void = ptr::null_mut();
            let mut fb1_void: *mut core::ffi::c_void = ptr::null_mut();
            sys::esp!(sys::esp_lcd_rgb_panel_get_frame_buffer(
                panel_handle,
                2,
                &mut fb0_void,
                &mut fb1_void
            ))
            .expect("esp_lcd_rgb_panel_get_frame_buffer failed");

            let fb0 = fb0_void as *mut u16;
            let fb1 = fb1_void as *mut u16;
            core::slice::from_raw_parts_mut(fb0, LCD_PIXELS).fill(initial_bg_rgb565);
            core::slice::from_raw_parts_mut(fb1, LCD_PIXELS).fill(initial_bg_rgb565);

            let callbacks = sys::esp_lcd_rgb_panel_event_callbacks_t {
                on_vsync: None,
                on_bounce_empty: None,
                on_bounce_frame_finish: Some(on_bounce_frame_finish),
            };
            sys::esp!(sys::esp_lcd_rgb_panel_register_event_callbacks(
                panel_handle,
                &callbacks,
                sync_ctx as *mut core::ffi::c_void,
            ))
            .expect("esp_lcd_rgb_panel_register_event_callbacks failed");

            sys::esp!(sys::esp_lcd_panel_reset(panel_handle)).expect("esp_lcd_panel_reset failed");
            sys::esp!(sys::esp_lcd_panel_init(panel_handle)).expect("esp_lcd_panel_init failed");

            // Turn on backlight switch (CH422G EXIO2) + PWM only after clean framebuffers are streaming
            enable_backlight_output(initial_brightness_pct);

            info!(
                "Waveshare ESP32-S3-Touch-LCD-7 RGB565 initialized on Core {} (20 MHz PCLK ~49 FPS, FBs: {:p}, {:p})",
                sys::xTaskGetCoreID(ptr::null_mut()),
                fb0_void,
                fb1_void
            );

            // Hardware begins scanning fb0 (cur_fb_index=0, bb_fb_index=0), so draw first into fb1!
            Self {
                panel_handle,
                fb0,
                fb1,
                active_back_idx: 1,
                sync_ctx,
            }
        }
    }

    /// Returns `(active_back_idx, mutable_slice)` for per-framebuffer dirty-region tracking.
    #[inline]
    pub fn back_buffer_with_idx(&mut self) -> (usize, &mut [u16]) {
        let idx = self.active_back_idx;
        unsafe {
            let ptr = if idx == 0 { self.fb0 } else { self.fb1 };
            (idx, core::slice::from_raw_parts_mut(ptr, LCD_PIXELS))
        }
    }

    /// Submits the rendered back buffer to `esp_lcd`, blocks until `on_bounce_frame_finish` confirms
    /// the DMA bounce-buffer reader has switched to the new front buffer, and swaps `active_back_idx`.
    pub fn present(&mut self) {
        unsafe {
            let ptr = if self.active_back_idx == 0 {
                self.fb0
            } else {
                self.fb1
            };
            let ctx = &*self.sync_ctx;

            // Drain any stale token before arming the next frame swap
            let _ = sys::xQueueSemaphoreTake(ctx.sem_handle, 0);

            // Latch `cur_fb_index` in esp_lcd first, then arm `swap_pending` for the frame-finish ISR
            let _ = sys::esp_lcd_panel_draw_bitmap(
                self.panel_handle,
                0,
                0,
                LCD_WIDTH as i32,
                LCD_HEIGHT as i32,
                ptr as *const core::ffi::c_void,
            );
            ctx.swap_pending.store(true, Ordering::Release);

            // Block (yielding Core 1 to IDLE1) until `bb_fb_index` switches at end of frame (~20.5 ms period; 35 ticks timeout)
            if sys::xQueueSemaphoreTake(ctx.sem_handle, 35) == 0 {
                ctx.swap_pending.store(false, Ordering::Release);
            }

            self.active_back_idx ^= 1;
        }
    }
}

unsafe fn init_backlight_pwm_off() {
    let timer_cfg = sys::ledc_timer_config_t {
        speed_mode: sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
        duty_resolution: sys::ledc_timer_bit_t_LEDC_TIMER_10_BIT,
        timer_num: sys::ledc_timer_t_LEDC_TIMER_0,
        freq_hz: 5000,
        clk_cfg: sys::soc_periph_ledc_clk_src_legacy_t_LEDC_AUTO_CLK,
        deconfigure: false,
    };
    let _ = sys::ledc_timer_config(&timer_cfg);

    let ch_cfg = sys::ledc_channel_config_t {
        gpio_num: PIN_BACKLIGHT,
        speed_mode: sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
        channel: sys::ledc_channel_t_LEDC_CHANNEL_0,
        intr_type: sys::ledc_intr_type_t_LEDC_INTR_DISABLE,
        timer_sel: sys::ledc_timer_t_LEDC_TIMER_0,
        duty: 0,
        hpoint: 0,
        flags: core::mem::zeroed(),
    };
    let _ = sys::ledc_channel_config(&ch_cfg);
}

unsafe fn enable_backlight_output(pct: u8) {
    let io_mask: [u8; 1] = [CH422G_BASE_MASK | CH422G_IO_LCD_BL];
    if let Err(e) = sys::esp!(sys::i2c_master_write_to_device(
        I2C_PORT,
        CH422G_ADDR_WR_IO,
        io_mask.as_ptr(),
        io_mask.len(),
        100
    )) {
        warn!("CH422G LCD_BL enable warning: {:?}", e);
    }
    set_backlight_pct(pct);
}

pub fn set_backlight_pct(pct: u8) {
    let duty = pct_to_duty(pct);
    unsafe {
        let _ = sys::ledc_set_duty(
            sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
            sys::ledc_channel_t_LEDC_CHANNEL_0,
            duty,
        );
        let _ = sys::ledc_update_duty(
            sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
            sys::ledc_channel_t_LEDC_CHANNEL_0,
        );
    }
}

#[inline]
fn pct_to_duty(pct: u8) -> u32 {
    if pct == 0 {
        return 0;
    }
    // 10-bit LEDC: full 100% duty is 2^10 = 1024 (pure DC HIGH, zero PWM switching ripple)
    const MIN_DUTY: u32 = 180;
    const MAX_DUTY: u32 = 1024;
    let clamped = pct.clamp(5, 100) as u32;
    MIN_DUTY + (MAX_DUTY - MIN_DUTY) * clamped / 100
}
