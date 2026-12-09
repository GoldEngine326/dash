//! Bluetooth LE configuration service (NimBLE) — the same functions as the Wi-Fi panel,
//! without making the phone leave its own Wi-Fi / mobile internet.
//!
//! GATT service `5504a993-9e8f-4002-8719-98fcd08ab1dd`, advertised as `uDash-S3`:
//! - `RX`   `cb9d67ea-1e7b-4c66-92d8-42b6294f53bd` (write / write-without-response): requests
//! - `TX`   `79e6f693-f6f1-46ec-9437-efa6bbc9f210` (notify): responses
//! - `TELE` `7c5ba393-7227-4a1c-ad68-34618e064ed7` (notify): live `TelemetrySnapshot`, every 200 ms
//!
//! Framing: every message is one UTF-8 JSON object terminated by `\n`. The phone may split a
//! request over many writes; the board splits responses / telemetry into MTU-sized notifications.
//!
//! Requests (`rid` is echoed back so the phone can match answers):
//! - `{"op":"get_config","rid":1}`                         -> `{"rid":1,"ok":true,"cfg":{...DashConfig}}`
//! - `{"op":"set_config","rid":2,"cfg":{...}}`             -> `{"rid":2,"ok":true}` (sanitize + NVS + refresh)
//! - `{"op":"odometer","rid":3,"odometer_dm":N,"reset_trip":false}` -> `{"rid":3,"ok":true}`
//! - `{"op":"logs","rid":4}`                               -> `{"rid":4,"ok":true,"logs":{...}}`
//! - `{"op":"log_action","rid":5,"action":"trigger|stop|delete|clear","id":N}`
//! - `{"op":"log_read","rid":6,"id":N,"offset":0,"len":4096}` -> `{"rid":6,"ok":true,"total":T,"offset":0,"data":"csv..."}`
//! - `{"op":"info","rid":7}`                               -> firmware name/version, Wi-Fi state, uptime
//! - `{"op":"restart","rid":8}`                            -> `{"rid":8,"ok":true}`, then reboots (Wi-Fi / PIN changes)
//! Errors: `{"rid":N,"error":"invalid_json|nvs_save_failed|unknown_action|unknown_op|log_not_found|not_paired"}`.
//!
//! Security: when `DashConfig::ble_pin` != 0 the phone must pair with that 6-digit PIN
//! (bonded, MITM, LE Secure Connections). Requests and telemetry are refused until then.
//! All work runs in the `ble_core0` worker thread on Core 0 — never inside NimBLE callbacks.

use crate::api::{self, ApiError, LogActionRequest, OdometerRequest};
use crate::can::now_ms;
use crate::logger::LogManager;
use crate::odometer::StorageManager;
use crate::state::{DashConfig, DashState};
use esp32_nimble::{
    enums::{AuthReq, SecurityIOCap},
    utilities::mutex::Mutex as BleMutex,
    uuid128, BLEAdvertisementData, BLECharacteristic, BLEDevice, NimbleProperties,
};
use esp_idf_sys as sys;
use log::{info, warn};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const BLE_NAME: &str = "uDash-S3";

/// Largest request accepted from the phone (config JSON + envelope).
const MAX_REQUEST: usize = api::MAX_CONFIG_JSON + 1024;
/// Largest CSV slice returned by one `log_read`.
const MAX_LOG_CHUNK: usize = 4096;
const TELEMETRY_PERIOD_MS: u32 = 200;
const NO_CONN: u16 = 0xFFFF;

#[derive(Deserialize)]
struct Request {
    op: String,
    #[serde(default)]
    rid: u32,
    #[serde(default)]
    cfg: Option<DashConfig>,
    #[serde(default)]
    odometer_dm: Option<u32>,
    #[serde(default)]
    reset_trip: bool,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    id: Option<u32>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    len: Option<usize>,
}

struct Shared {
    conn: AtomicU16,
    /// `true` once the link is encrypted with the PIN (or when no PIN is configured).
    authed: AtomicBool,
    tele_subscribed: AtomicBool,
    require_pin: bool,
    rx_buf: Mutex<Vec<u8>>,
}

/// Keeps the NimBLE objects alive for the lifetime of the firmware.
pub struct BleRuntime {
    _tx: Arc<BleMutex<BLECharacteristic>>,
    _tele: Arc<BleMutex<BLECharacteristic>>,
}

pub fn start_ble(
    state: Arc<DashState>,
    storage: Arc<StorageManager>,
    logger: Arc<LogManager>,
    pin: u32,
) -> anyhow::Result<BleRuntime> {
    let device = BLEDevice::take();
    BLEDevice::set_device_name(BLE_NAME)?;
    device.set_preferred_mtu(247)?;

    let require_pin = pin != 0;
    if require_pin {
        device
            .security()
            .set_auth(AuthReq::all())
            .set_passkey(pin.min(999_999))
            .set_io_cap(SecurityIOCap::DisplayOnly)
            .resolve_rpa();
    }

    let shared = Arc::new(Shared {
        conn: AtomicU16::new(NO_CONN),
        authed: AtomicBool::new(false),
        tele_subscribed: AtomicBool::new(false),
        require_pin,
        rx_buf: Mutex::new(Vec::with_capacity(1024)),
    });

    let server = device.get_server();
    {
        let sh = Arc::clone(&shared);
        server.on_connect(move |server, desc| {
            let handle = desc.conn_handle();
            sh.conn.store(handle, Ordering::SeqCst);
            sh.authed.store(!sh.require_pin, Ordering::SeqCst);
            sh.rx_buf.lock().unwrap().clear();
            // 15–30 ms interval: fast enough to move a 16 KB config in about a second.
            let _ = server.update_conn_params(handle, 12, 24, 0, 400);
            info!("BLE: phone connected");
        });
    }
    {
        let sh = Arc::clone(&shared);
        server.on_disconnect(move |_desc, _reason| {
            sh.conn.store(NO_CONN, Ordering::SeqCst);
            sh.authed.store(false, Ordering::SeqCst);
            sh.tele_subscribed.store(false, Ordering::SeqCst);
            info!("BLE: phone disconnected");
        });
    }
    {
        let sh = Arc::clone(&shared);
        server.on_authentication_complete(move |_server, desc, result| {
            let ok = result.is_ok() && desc.encrypted();
            if sh.require_pin {
                sh.authed.store(ok, Ordering::SeqCst);
            }
            info!("BLE: pairing/encryption {}", if ok { "OK" } else { "FAILED" });
        });
    }

    let service = server.create_service(uuid128!("5504a993-9e8f-4002-8719-98fcd08ab1dd"));

    let mut rx_props = NimbleProperties::WRITE | NimbleProperties::WRITE_NO_RSP;
    if require_pin {
        rx_props |= NimbleProperties::WRITE_ENC | NimbleProperties::WRITE_AUTHEN;
    }
    let rx = service
        .lock()
        .create_characteristic(uuid128!("cb9d67ea-1e7b-4c66-92d8-42b6294f53bd"), rx_props);
    let tx = service
        .lock()
        .create_characteristic(uuid128!("79e6f693-f6f1-46ec-9437-efa6bbc9f210"), NimbleProperties::NOTIFY);
    let tele = service
        .lock()
        .create_characteristic(uuid128!("7c5ba393-7227-4a1c-ad68-34618e064ed7"), NimbleProperties::NOTIFY);

    // Complete requests go to the worker; the NimBLE host task only collects bytes.
    let (req_tx, req_rx) = sync_channel::<Vec<u8>>(2);
    {
        let sh = Arc::clone(&shared);
        rx.lock().on_write(move |args| {
            let data = args.recv_data();
            let mut buf = sh.rx_buf.lock().unwrap();
            for &b in data {
                if b == b'\n' {
                    if !buf.is_empty() {
                        let msg = core::mem::take(&mut *buf);
                        if req_tx.try_send(msg).is_err() {
                            warn!("BLE: request dropped (worker busy)");
                        }
                    }
                } else if buf.len() < MAX_REQUEST {
                    buf.push(b);
                } else {
                    // Oversized request: discard it up to the next newline.
                    buf.clear();
                }
            }
        });
    }
    {
        let sh = Arc::clone(&shared);
        tele.lock().on_subscribe(move |_chr, _desc, sub| {
            sh.tele_subscribed.store(!sub.is_empty(), Ordering::SeqCst);
        });
    }

    let adv = device.get_advertising();
    adv.lock().set_data(
        BLEAdvertisementData::new()
            .name(BLE_NAME)
            .add_service_uuid(uuid128!("5504a993-9e8f-4002-8719-98fcd08ab1dd")),
    )?;
    adv.lock().start()?;
    info!(
        "BLE: advertising as '{}' ({})",
        BLE_NAME,
        if require_pin { "PIN pairing required" } else { "no PIN" }
    );

    let tx_worker = Arc::clone(&tx);
    let tele_worker = Arc::clone(&tele);
    std::thread::Builder::new()
        .name("ble_core0".into())
        .stack_size(12288)
        .spawn(move || run_worker(state, storage, logger, shared, req_rx, tx_worker, tele_worker))?;

    Ok(BleRuntime { _tx: tx, _tele: tele })
}

fn run_worker(
    state: Arc<DashState>,
    storage: Arc<StorageManager>,
    logger: Arc<LogManager>,
    shared: Arc<Shared>,
    req_rx: Receiver<Vec<u8>>,
    tx: Arc<BleMutex<BLECharacteristic>>,
    tele: Arc<BleMutex<BLECharacteristic>>,
) {
    let mut last_tele_ms: u32 = 0;
    let mut last_alarm = false;
    loop {
        match req_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(msg) => {
                let conn = shared.conn.load(Ordering::SeqCst);
                if conn == NO_CONN {
                    continue;
                }
                let (resp, restart) = if shared.authed.load(Ordering::SeqCst) {
                    handle_request(&state, &storage, &logger, &msg)
                } else {
                    (error_json(rid_of(&msg), "not_paired"), false)
                };
                send_framed(&tx, conn, resp.as_bytes());
                if restart {
                    std::thread::sleep(Duration::from_millis(300));
                    info!("BLE: restart requested from phone");
                    unsafe { sys::esp_restart() };
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }

        let conn = shared.conn.load(Ordering::SeqCst);
        if conn == NO_CONN
            || !shared.tele_subscribed.load(Ordering::SeqCst)
            || !shared.authed.load(Ordering::SeqCst)
        {
            continue;
        }
        let now = now_ms();
        let snap = state.snapshot();
        let alarm_transition = snap.egt_alarm != last_alarm;
        if !alarm_transition && now.wrapping_sub(last_tele_ms) < TELEMETRY_PERIOD_MS {
            continue;
        }
        last_alarm = snap.egt_alarm;
        last_tele_ms = now;
        if let Ok(json) = serde_json::to_vec(&snap) {
            send_framed(&tele, conn, &json);
        }
    }
}

/// Returns the JSON response and whether the board should restart afterwards.
fn handle_request(
    state: &Arc<DashState>,
    storage: &Arc<StorageManager>,
    logger: &Arc<LogManager>,
    msg: &[u8],
) -> (String, bool) {
    let req = match serde_json::from_slice::<Request>(msg) {
        Ok(r) => r,
        Err(_) => return (error_json(rid_of(msg), ApiError::InvalidJson.code()), false),
    };
    let rid = req.rid;
    let ok = || format!("{{\"rid\":{},\"ok\":true}}", rid);
    match req.op.as_str() {
        "get_config" => {
            let cfg = state.config.read().unwrap().clone();
            match serde_json::to_string(&cfg) {
                Ok(json) => (format!("{{\"rid\":{},\"ok\":true,\"cfg\":{}}}", rid, json), false),
                Err(_) => (error_json(rid, "serialize_failed"), false),
            }
        }
        "set_config" => match req.cfg {
            Some(cfg) => match api::apply_config_value(state, storage, cfg) {
                Ok(()) => (ok(), false),
                Err(e) => (error_json(rid, e.code()), false),
            },
            None => (error_json(rid, ApiError::InvalidJson.code()), false),
        },
        "odometer" => {
            api::apply_odometer_req(
                state,
                &OdometerRequest {
                    odometer_dm: req.odometer_dm,
                    reset_trip: req.reset_trip,
                },
            );
            (ok(), false)
        }
        "logs" => {
            let snap = logger.status_snapshot();
            match serde_json::to_string(&snap) {
                Ok(json) => (format!("{{\"rid\":{},\"ok\":true,\"logs\":{}}}", rid, json), false),
                Err(_) => (error_json(rid, "serialize_failed"), false),
            }
        }
        "log_action" => {
            let act = LogActionRequest {
                action: req.action.unwrap_or_default(),
                id: req.id,
            };
            match api::log_action_req(logger, &act) {
                Ok(()) => (ok(), false),
                Err(e) => (error_json(rid, e.code()), false),
            }
        }
        "log_read" => {
            let Some((filename, data)) = req.id.and_then(|id| logger.get_file_data(id)) else {
                return (error_json(rid, "log_not_found"), false);
            };
            let total = data.len();
            let offset = req.offset.unwrap_or(0).min(total);
            let len = req.len.unwrap_or(MAX_LOG_CHUNK).clamp(1, MAX_LOG_CHUNK);
            let end = (offset + len).min(total);
            let chunk = String::from_utf8_lossy(&data[offset..end]);
            let body = serde_json::json!({
                "rid": rid,
                "ok": true,
                "filename": filename,
                "total": total,
                "offset": offset,
                "data": chunk,
            });
            (body.to_string(), false)
        }
        "info" => {
            let cfg = state.config.read().unwrap();
            let body = serde_json::json!({
                "rid": rid,
                "ok": true,
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
                "wifi_enabled": cfg.wifi_enabled,
                "pin_enabled": cfg.ble_pin != 0,
                "uptime_ms": now_ms(),
            });
            (body.to_string(), false)
        }
        "restart" => (ok(), true),
        _ => (error_json(rid, "unknown_op"), false),
    }
}

fn error_json(rid: u32, code: &str) -> String {
    format!("{{\"rid\":{},\"error\":\"{}\"}}", rid, code)
}

/// Best-effort `rid` recovery from a request that failed to parse.
fn rid_of(msg: &[u8]) -> u32 {
    #[derive(Deserialize)]
    struct RidOnly {
        #[serde(default)]
        rid: u32,
    }
    serde_json::from_slice::<RidOnly>(msg).map(|r| r.rid).unwrap_or(0)
}

/// Sends `payload` + `\n` as a series of MTU-sized notifications.
/// Retries briefly when the NimBLE mbuf pool is full instead of dropping data.
fn send_framed(chr: &Arc<BleMutex<BLECharacteristic>>, conn: u16, payload: &[u8]) {
    let mtu = unsafe { sys::ble_att_mtu(conn) } as usize;
    let chunk_len = mtu.saturating_sub(3).clamp(20, 512);
    let mut framed = Vec::with_capacity(payload.len() + 1);
    framed.extend_from_slice(payload);
    framed.push(b'\n');
    for chunk in framed.chunks(chunk_len) {
        let mut attempts = 0;
        loop {
            let res = chr.lock().notify_with(chunk, conn);
            match res {
                Ok(()) => break,
                Err(_) if attempts < 40 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    warn!("BLE: notify failed: {:?}", e);
                    return;
                }
            }
        }
    }
}
