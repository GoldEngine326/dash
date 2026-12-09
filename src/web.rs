//! Wi-Fi SoftAP + HTTP REST API + WebSocket Telemetry & EGT Alarm Server + PWA.
//!
//! Endpoints:
//! - `GET /`              -> Embedded single-page mobile configuration UI (`web_index.html`)
//! - `GET /manifest.json` -> PWA Web App Manifest
//! - `GET /sw.js`         -> PWA Service Worker (Cache-First / Stale-While-Revalidate)
//! - `GET /icon.svg`      -> App icon (SVG)
//! - `GET /favicon.ico`   -> Browser favicon (SVG)
//! - `GET /api/config`        -> Returns current `DashConfig` as JSON
//! - `POST /api/config`       -> Updates `DashConfig`, saves to NVS, and triggers immediate UI refresh
//! - `POST /api/odometer`     -> Sets vehicle odometer in `km` (and/or resets trip meter) and persists to NVS
//! - `GET /api/logs`          -> Returns logger state, memory usage, and recorded CSV log file list
//! - `GET /api/logs/download` -> Downloads a recorded CSV log file by `?id=...`
//! - `POST /api/logs/action`  -> Triggers/stops recording or deletes/clears log files
//! - `WS /ws`                 -> Streams live telemetry + instant EGT alarm notifications

use crate::api;
use crate::can::now_ms;
use crate::logger::LogManager;
use crate::odometer::StorageManager;
use crate::state::DashState;
use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    hal::modem::Modem,
    http::{
        server::{ws::EspHttpWsDetachedSender, Configuration as HttpConfig, EspHttpServer},
        Method,
    },
    io::Write,
    nvs::EspDefaultNvsPartition,
    wifi::{
        AccessPointConfiguration, AuthMethod, BlockingWifi, Configuration as WifiConfig, EspWifi,
    },
    ws::FrameType,
};
use esp_idf_sys as sys;
use log::info;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const INDEX_HTML: &str = include_str!("web_index.html");
const WIFI_SSID: &str = "uDash-S3";
const WIFI_PASS: &str = "rusefi1234";

const MANIFEST_JSON: &str = r##"{"name":"uDash-RS 7\" Panel Sterowania","short_name":"uDash-RS","start_url":"/","scope":"/","display":"standalone","background_color":"#0b0e14","theme_color":"#00d4ff","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml","purpose":"any maskable"}]}"##;

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192"><rect width="192" height="192" rx="36" fill="#0b0e14"/><path d="M36 128a68 68 0 1 1 120 0" fill="none" stroke="#1e293b" stroke-width="18" stroke-linecap="round"/><path d="M36 128a68 68 0 0 1 102-59" fill="none" stroke="#00d4ff" stroke-width="18" stroke-linecap="round"/><path d="M138 69a68 68 0 0 1 18 59" fill="none" stroke="#ff2a2a" stroke-width="18" stroke-linecap="round"/><circle cx="96" cy="116" r="10" fill="#f0f4ff"/><path d="M96 116l36-38" stroke="#00d4ff" stroke-width="8" stroke-linecap="round"/><text x="96" y="162" text-anchor="middle" font-family="sans-serif" font-weight="800" font-size="24" fill="#f0f4ff">uDash</text></svg>"##;

const SW_JS: &str = r#"const CACHE_NAME="udash-rs-pwa-v1";
const ASSETS=["/","/manifest.json","/icon.svg"];
self.addEventListener("install",(ev)=>{
  ev.waitUntil(caches.open(CACHE_NAME).then((c)=>c.addAll(ASSETS)).then(()=>self.skipWaiting()));
});
self.addEventListener("activate",(ev)=>{
  ev.waitUntil(caches.keys().then((ks)=>Promise.all(ks.filter((k)=>k!==CACHE_NAME).map((k)=>caches.delete(k)))).then(()=>self.clients.claim()));
});
self.addEventListener("fetch",(ev)=>{
  const req=ev.request;
  if(req.method!=="GET")return;
  const url=new URL(req.url);
  if(url.origin!==self.location.origin)return;
  if(url.pathname.startsWith("/api/")||url.pathname==="/ws")return;
  if(req.mode==="navigate"||ASSETS.includes(url.pathname)){
    const key=req.mode==="navigate"?"/":url.pathname;
    ev.respondWith(caches.open(CACHE_NAME).then(async(cache)=>{
      const cached=await cache.match(key);
      const net=fetch(req).then((res)=>{if(res&&res.ok)cache.put(key,res.clone());return res;}).catch(()=>null);
      return cached||(await net)||new Response("Offline",{status:503});
    }));
  }
});"#;

/// Writes `{"error":"<code>"}` with the matching HTTP status.
fn write_api_error<C: esp_idf_svc::http::server::Connection>(
    req: esp_idf_svc::http::server::Request<C>,
    e: api::ApiError,
) -> Result<(), C::Error> {
    let mut resp = req.into_status_response(e.http_status())?;
    resp.write_all(format!("{{\"error\":\"{}\"}}", e.code()).as_bytes())?;
    Ok(())
}

fn parse_query_u32(uri: &str, key: &str) -> Option<u32> {
    let (_, query) = uri.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return v.parse::<u32>().ok();
            }
        }
    }
    None
}

pub struct WebRuntime {
    _wifi: BlockingWifi<EspWifi<'static>>,
    _server: EspHttpServer<'static>,
}

pub fn start_wifi_and_web(
    modem: Modem,
    sysloop: EspSystemEventLoop,
    nvs_part: EspDefaultNvsPartition,
    state: Arc<DashState>,
    storage: Arc<StorageManager>,
    logger: Arc<LogManager>,
) -> anyhow::Result<WebRuntime> {
    // 1. Start Wi-Fi SoftAP ("uDash-S3")
    let mut wifi = BlockingWifi::wrap(
        EspWifi::new(modem, sysloop.clone(), Some(nvs_part))?,
        sysloop,
    )?;

    let ap_cfg = WifiConfig::AccessPoint(AccessPointConfiguration {
        ssid: WIFI_SSID.try_into().unwrap(),
        password: WIFI_PASS.try_into().unwrap(),
        auth_method: AuthMethod::WPA2Personal,
        channel: 6,
        max_connections: 4,
        ..Default::default()
    });
    wifi.set_configuration(&ap_cfg)?;
    wifi.start()?;
    wifi.wait_netif_up()?;
    // Disable Wi-Fi modem-sleep so SoftAP responds immediately without missed TCP SYNs
    unsafe {
        let _ = sys::esp_wifi_set_ps(sys::wifi_ps_type_t_WIFI_PS_NONE);
    }
    info!(
        "Wi-Fi SoftAP '{}' started! Connect from phone and open http://192.168.71.1",
        WIFI_SSID
    );

    // 2. Configure HTTP + WebSocket Server
    let http_cfg = HttpConfig {
        stack_size: 10240,
        max_uri_handlers: 16,
        max_open_sockets: 8,
        lru_purge_enable: true,
        session_timeout: Duration::from_secs(60),
        ..Default::default()
    };
    let mut server = EspHttpServer::new(&http_cfg)?;

    // Track detached WebSocket senders for live telemetry / EGT alarm push
    let ws_senders: Arc<Mutex<Vec<EspHttpWsDetachedSender>>> = Arc::new(Mutex::new(Vec::new()));

    // GET / -> Mobile Web App
    server.fn_handler("/", Method::Get, |req| {
        let mut resp = req.into_response(
            200,
            Some("OK"),
            &[
                ("Content-Type", "text/html; charset=utf-8"),
                ("Cache-Control", "no-cache"),
            ],
        )?;
        resp.write_all(INDEX_HTML.as_bytes())?;
        Ok::<(), anyhow::Error>(())
    })?;

    // GET /manifest.json -> PWA Web App Manifest
    server.fn_handler("/manifest.json", Method::Get, |req| {
        let mut resp = req.into_response(
            200,
            Some("OK"),
            &[
                ("Content-Type", "application/manifest+json; charset=utf-8"),
                ("Cache-Control", "public, max-age=86400"),
            ],
        )?;
        resp.write_all(MANIFEST_JSON.as_bytes())?;
        Ok::<(), anyhow::Error>(())
    })?;

    // GET /icon.svg & /favicon.ico -> App icon
    server.fn_handler("/icon.svg", Method::Get, |req| {
        let mut resp = req.into_response(
            200,
            Some("OK"),
            &[
                ("Content-Type", "image/svg+xml"),
                ("Cache-Control", "public, max-age=86400"),
            ],
        )?;
        resp.write_all(ICON_SVG.as_bytes())?;
        Ok::<(), anyhow::Error>(())
    })?;

    server.fn_handler("/favicon.ico", Method::Get, |req| {
        let mut resp = req.into_response(
            200,
            Some("OK"),
            &[
                ("Content-Type", "image/svg+xml"),
                ("Cache-Control", "public, max-age=86400"),
            ],
        )?;
        resp.write_all(ICON_SVG.as_bytes())?;
        Ok::<(), anyhow::Error>(())
    })?;

    // GET /sw.js -> PWA Service Worker
    server.fn_handler("/sw.js", Method::Get, |req| {
        let mut resp = req.into_response(
            200,
            Some("OK"),
            &[
                ("Content-Type", "application/javascript; charset=utf-8"),
                ("Cache-Control", "no-cache"),
            ],
        )?;
        resp.write_all(SW_JS.as_bytes())?;
        Ok::<(), anyhow::Error>(())
    })?;

    // GET /api/config -> Current DashConfig JSON
    {
        let state = Arc::clone(&state);
        server.fn_handler("/api/config", Method::Get, move |req| {
            let cfg = state.config.read().unwrap().clone();
            let json = serde_json::to_string(&cfg).unwrap_or_default();
            let mut resp =
                req.into_response(200, Some("OK"), &[("Content-Type", "application/json")])?;
            resp.write_all(json.as_bytes())?;
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // POST /api/config -> Update theme colors, visible slots, EGT alarm threshold, and CAN parameters
    {
        let state = Arc::clone(&state);
        let storage = Arc::clone(&storage);
        server.fn_handler("/api/config", Method::Post, move |mut req| {
            let mut body = Vec::with_capacity(4096);
            let mut chunk = [0u8; 512];
            while let Ok(n) = req.read(&mut chunk) {
                if n == 0 || body.len() + n > api::MAX_CONFIG_JSON {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }

            match api::apply_config(&state, &storage, &body) {
                Ok(()) => {
                    let mut resp = req.into_ok_response()?;
                    resp.write_all(b"{\"ok\":true}")?;
                }
                Err(e) => write_api_error(req, e)?,
            }
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // POST /api/odometer -> Set vehicle mileage from phone or reset trip
    {
        let state = Arc::clone(&state);
        server.fn_handler("/api/odometer", Method::Post, move |mut req| {
            let mut body = Vec::with_capacity(256);
            let mut chunk = [0u8; 128];
            while let Ok(n) = req.read(&mut chunk) {
                if n == 0 || body.len() + n > 1024 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }

            match api::apply_odometer(&state, &body) {
                Ok(()) => {
                    let mut resp = req.into_ok_response()?;
                    resp.write_all(b"{\"ok\":true}")?;
                }
                Err(e) => write_api_error(req, e)?,
            }
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // GET /api/logs -> Logger status, memory usage (4 MB cap), and file list
    {
        let logger = Arc::clone(&logger);
        server.fn_handler("/api/logs", Method::Get, move |req| {
            let snap = logger.status_snapshot();
            let json = serde_json::to_string(&snap).unwrap_or_default();
            let mut resp = req.into_response(
                200,
                Some("OK"),
                &[
                    ("Content-Type", "application/json"),
                    ("Cache-Control", "no-store"),
                ],
            )?;
            resp.write_all(json.as_bytes())?;
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // GET /api/logs/download?id=... -> Download recorded CSV file
    {
        let logger = Arc::clone(&logger);
        server.fn_handler("/api/logs/download", Method::Get, move |req| {
            let file_opt = parse_query_u32(req.uri(), "id").and_then(|id| logger.get_file_data(id));
            if let Some((filename, data)) = file_opt {
                let disp = format!("attachment; filename=\"{}\"", filename);
                let mut resp = req.into_response(
                    200,
                    Some("OK"),
                    &[
                        ("Content-Type", "text/csv; charset=utf-8"),
                        ("Content-Disposition", disp.as_str()),
                        ("Cache-Control", "no-store"),
                    ],
                )?;
                for chunk in data.chunks(4096) {
                    resp.write_all(chunk)?;
                }
            } else {
                let mut resp = req.into_status_response(404)?;
                resp.write_all(b"{\"error\":\"log_not_found\"}")?;
            }
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // POST /api/logs/action -> Manual trigger/stop or delete/clear logs
    {
        let logger = Arc::clone(&logger);
        server.fn_handler("/api/logs/action", Method::Post, move |mut req| {
            let mut body = Vec::with_capacity(256);
            let mut chunk = [0u8; 128];
            while let Ok(n) = req.read(&mut chunk) {
                if n == 0 || body.len() + n > 1024 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }

            match api::log_action(&logger, &body) {
                Ok(()) => {
                    let mut resp = req.into_ok_response()?;
                    resp.write_all(b"{\"ok\":true}")?;
                }
                Err(e) => write_api_error(req, e)?,
            }
            Ok::<(), anyhow::Error>(())
        })?;
    }

    // WS /ws -> Register WebSocket client for real-time telemetry & EGT alarm push
    {
        let ws_senders = Arc::clone(&ws_senders);
        let state_for_ws = Arc::clone(&state);
        server.ws_handler("/ws", move |ws| {
            if ws.is_new() {
                if let Ok(detached) = ws.create_detached_sender() {
                    let mut list = ws_senders.lock().unwrap();
                    list.retain(|s| !s.is_closed());
                    while list.len() >= 3 {
                        list.remove(0);
                    }
                    list.push(detached);
                }
                return Ok::<(), anyhow::Error>(());
            }
            if ws.is_closed() {
                let session_fd = ws.session();
                let mut list = ws_senders.lock().unwrap();
                list.retain(|s| !s.is_closed() && s.session() != session_fd);
                return Ok(());
            }
            let snap = state_for_ws.snapshot();
            if let Ok(json) = serde_json::to_string(&snap) {
                let _ = ws.send(FrameType::Text(false), json.as_bytes());
            }
            Ok(())
        })?;
    }

    // Spawn background broadcaster thread on Core 0 that pushes live telemetry & EGT alarm over WS
    let ws_senders_bcast = Arc::clone(&ws_senders);
    let state_bcast = Arc::clone(&state);

    std::thread::Builder::new()
        .name("ws_bcast".into())
        .stack_size(6144)
        .spawn(move || {
            let mut last_alarm_state = false;
            let mut last_push_ms: u32 = 0;

            loop {
                std::thread::sleep(Duration::from_millis(50));
                let now = now_ms();
                let snap = state_bcast.snapshot();

                // Push immediately if EGT alarm state transitions, or every 150 ms (~6.6 Hz) for live gauges
                let alarm_transition = snap.egt_alarm != last_alarm_state;
                if !alarm_transition && now.wrapping_sub(last_push_ms) < 150 {
                    continue;
                }
                last_alarm_state = snap.egt_alarm;
                last_push_ms = now;

                // Clone active senders under a short lock, then drop the mutex BEFORE calling
                // `sender.send(...)` (which synchronously dispatches onto the httpd task).
                let mut active: Vec<EspHttpWsDetachedSender> = {
                    let mut senders = ws_senders_bcast.lock().unwrap();
                    senders.retain(|s| !s.is_closed());
                    if senders.is_empty() {
                        continue;
                    }
                    senders.clone()
                };

                if let Ok(payload) = serde_json::to_vec(&snap) {
                    let mut dead_sessions: Vec<i32> = Vec::new();
                    for sender in &mut active {
                        if sender.is_closed()
                            || sender.send(FrameType::Text(false), &payload).is_err()
                        {
                            dead_sessions.push(sender.session());
                        }
                    }
                    if !dead_sessions.is_empty() {
                        let mut senders = ws_senders_bcast.lock().unwrap();
                        senders.retain(|s| !s.is_closed() && !dead_sessions.contains(&s.session()));
                    }
                }
            }
        })?;

    Ok(WebRuntime {
        _wifi: wifi,
        _server: server,
    })
}
