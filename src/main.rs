//! `uadash-rs` — Optimized single-screen CAN dashboard for Waveshare ESP32-S3-Touch-LCD-7.
//!
//! Architecture:
//! - **Core 1 (APP_CPU)**: Dedicated 100% to RGB LCD `VSYNC` / GDMA bounce-buffer ISRs and
//!   `ui::run_ui_task` (hardware-synced tear-free RGB565 double buffering).
//! - **Core 0 (PRO_CPU)**: Runs `can::run_can_task` (rusEFI 500 kbps CAN + simulator),
//!   `odometer::run_odometer_task` (VSS integration + wear-protected NVS saves), and
//!   `web::start_wifi_and_web` (SoftAP + HTTP config UI + WebSocket EGT alarm push).

pub mod api;
pub mod ble;
pub mod board;
pub mod can;
pub mod designs;
pub mod logger;
pub mod odometer;
pub mod state;
pub mod touch;
pub mod ui;
pub mod web;

use board::RgbDisplay;
use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    hal::{cpu::Core, peripherals::Peripherals, task::thread::ThreadSpawnConfiguration},
    log::EspLogger,
    nvs::EspDefaultNvsPartition,
};
use esp_idf_sys as sys;
use log::{error, info};
use odometer::StorageManager;
use state::DashState;
use std::sync::Arc;
use std::time::Duration;

fn main() {
    // Link ESP-IDF runtime patches
    sys::link_patches();
    EspLogger::initialize_default();

    info!("=== Booting uDash-RS for Waveshare ESP32-S3-Touch-LCD-7 ===");

    let peripherals = Peripherals::take().expect("Failed to take Peripherals");
    let sysloop = EspSystemEventLoop::take().expect("Failed to take EspSystemEventLoop");
    let nvs_partition = EspDefaultNvsPartition::take().expect("Failed to take NVS partition");

    // 1. Initialize NVS storage and load persisted odometer + UI configuration
    let storage = Arc::new(StorageManager::init(nvs_partition.clone()));
    let initial_cfg = storage.load_config();
    let initial_odo_dm = storage.load_odometer_dm();
    let initial_brightness = initial_cfg.brightness_pct;
    let initial_bg = initial_cfg.bg_color_rgb565;
    let wifi_enabled = initial_cfg.wifi_enabled;
    let ble_pin = initial_cfg.ble_pin;

    let state = Arc::new(DashState::new(initial_cfg, initial_odo_dm));

    // 2. Initialize board I/O on Core 0 (I2C0, CH422G CAN_SEL=HIGH, LCD_RST=HIGH, LEDC PWM off)
    board::init_board_io();

    // 3. Pin RGB panel ISR allocation + UI rendering exclusively to Core 1 (APP_CPU).
    // Allocating RgbDisplay inside `ui_core1` binds both LCD VSYNC and GDMA bounce-buffer
    // interrupts to Core 1, isolating them from Wi-Fi SoftAP / lwIP / CAN interrupts on Core 0.
    // Waiting on `lcd_ready_rx` also ensures contiguous internal DMA bounce buffers are reserved
    // before Wi-Fi and HTTPD allocate internal RAM.
    let (lcd_ready_tx, lcd_ready_rx) = std::sync::mpsc::sync_channel::<()>(1);

    ThreadSpawnConfiguration {
        name: Some(b"ui_core1\0"),
        stack_size: 16384,
        priority: 18,
        pin_to_core: Some(Core::Core1),
        ..Default::default()
    }
    .set()
    .expect("Failed to configure Core 1 thread spawn");

    let state_ui = Arc::clone(&state);
    std::thread::Builder::new()
        .name("ui_core1".into())
        .stack_size(16384)
        .spawn(move || {
            let display = RgbDisplay::init(initial_brightness, initial_bg);
            let fonts = ui::DashFonts::load();
            let _ = lcd_ready_tx.send(());
            info!("UI rendering loop started on Core 1");
            ui::run_ui_task(display, fonts, state_ui);
        })
        .expect("Failed to spawn UI task on Core 1");

    let _ = lcd_ready_rx.recv();

    // 4. Pin CAN and Odometer tasks to Core 0 (PRO_CPU)
    ThreadSpawnConfiguration {
        name: Some(b"can_core0\0"),
        stack_size: 8192,
        priority: 15,
        pin_to_core: Some(Core::Core0),
        ..Default::default()
    }
    .set()
    .expect("Failed to configure Core 0 thread spawn");

    let state_can = Arc::clone(&state);
    std::thread::Builder::new()
        .name("can_core0".into())
        .stack_size(8192)
        .spawn(move || {
            can::run_can_task(state_can);
        })
        .expect("Failed to spawn CAN task");

    let state_odo = Arc::clone(&state);
    let storage_odo = Arc::clone(&storage);
    std::thread::Builder::new()
        .name("odo_core0".into())
        .stack_size(6144)
        .spawn(move || {
            odometer::run_odometer_task(state_odo, storage_odo);
        })
        .expect("Failed to spawn Odometer task");

    let logger = Arc::new(logger::LogManager::new(Arc::clone(&storage)));
    state.latest_log_id.store(
        logger.latest_file_id(),
        std::sync::atomic::Ordering::Release,
    );
    let state_log = Arc::clone(&state);
    let logger_task = Arc::clone(&logger);
    std::thread::Builder::new()
        .name("logger_core0".into())
        .stack_size(8192)
        .spawn(move || {
            logger::run_logger_task(state_log, logger_task);
        })
        .expect("Failed to spawn Logger task");

    // 5. Start Wi-Fi SoftAP + HTTP Config UI + WebSocket EGT Alarm Server on Core 0
    //    (optional: can be switched off from the phone app to leave the radio to Bluetooth)
    let _web_runtime = if wifi_enabled {
        match web::start_wifi_and_web(
            peripherals.modem,
            sysloop,
            nvs_partition,
            Arc::clone(&state),
            Arc::clone(&storage),
            Arc::clone(&logger),
        ) {
            Ok(rt) => Some(rt),
            Err(e) => {
                error!("Failed to start Wi-Fi / Web server: {:?}", e);
                None
            }
        }
    } else {
        info!("Wi-Fi panel disabled in settings (Bluetooth only)");
        None
    };

    // 6. Start Bluetooth LE configuration service (NimBLE host + controller pinned to Core 0)
    let _ble_runtime = match ble::start_ble(
        Arc::clone(&state),
        Arc::clone(&storage),
        Arc::clone(&logger),
        ble_pin,
    ) {
        Ok(rt) => Some(rt),
        Err(e) => {
            error!("Failed to start Bluetooth LE: {:?}", e);
            None
        }
    };

    // 7. Touch panel (GT911): pull down from the top edge for the brightness slider.
    //    Runs in the main task (16 KB stack already allocated) instead of a new thread, because
    //    internal RAM is too tight for one more task stack next to Wi-Fi + Bluetooth.
    touch::run_touch(Arc::clone(&state), Arc::clone(&storage));

    // Keep main task alive (only reached when no touch controller was found)
    loop {
        std::thread::sleep(Duration::from_secs(5));
    }
}
