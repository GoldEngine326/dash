//! Transport-independent configuration API shared by the Wi-Fi web panel (`web.rs`)
//! and the Bluetooth LE service (`ble.rs`).
//!
//! Every operation that changes state lives here once, so both transports behave the same:
//! - [`apply_config`]   -> parse `DashConfig` JSON, `sanitize()`, save to NVS, bump `config_generation`
//! - [`apply_odometer`] -> set odometer (decimeters) and/or reset the trip meter
//! - [`log_action`]     -> logger trigger / stop / delete / clear

use crate::logger::LogManager;
use crate::odometer::StorageManager;
use crate::state::{DashConfig, DashState};
use serde::Deserialize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Largest accepted serialized `DashConfig` (matches the NVS load buffer in `StorageManager`).
pub const MAX_CONFIG_JSON: usize = 16384;

#[derive(Deserialize)]
pub struct OdometerRequest {
    /// Odometer in decimeters (1 km = 10_000 dm)
    pub odometer_dm: Option<u32>,
    #[serde(default)]
    pub reset_trip: bool,
}

#[derive(Deserialize)]
pub struct LogActionRequest {
    pub action: String,
    pub id: Option<u32>,
}

/// API error, serialized as `{"error":"<code>"}` by both transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    InvalidJson,
    NvsSaveFailed,
    UnknownAction,
}

impl ApiError {
    pub fn code(self) -> &'static str {
        match self {
            ApiError::InvalidJson => "invalid_json",
            ApiError::NvsSaveFailed => "nvs_save_failed",
            ApiError::UnknownAction => "unknown_action",
        }
    }

    /// HTTP status used by the web panel.
    pub fn http_status(self) -> u16 {
        match self {
            ApiError::NvsSaveFailed => 500,
            _ => 400,
        }
    }
}

/// Replaces the whole configuration (same semantics as `POST /api/config`).
pub fn apply_config_value(
    state: &DashState,
    storage: &StorageManager,
    mut new_cfg: DashConfig,
) -> Result<(), ApiError> {
    new_cfg.sanitize();
    if storage.save_config(&new_cfg) {
        *state.config.write().unwrap() = new_cfg;
        state.config_generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    } else {
        Err(ApiError::NvsSaveFailed)
    }
}

/// Parses and applies a `DashConfig` JSON body.
pub fn apply_config(state: &DashState, storage: &StorageManager, body: &[u8]) -> Result<(), ApiError> {
    let cfg = serde_json::from_slice::<DashConfig>(body).map_err(|_| ApiError::InvalidJson)?;
    apply_config_value(state, storage, cfg)
}

/// Sets the odometer and/or resets the trip meter (same semantics as `POST /api/odometer`).
pub fn apply_odometer_req(state: &DashState, req: &OdometerRequest) {
    if let Some(dm) = req.odometer_dm {
        state.odometer_dm.store(dm, Ordering::SeqCst);
        state.odometer_dirty_force_save.store(true, Ordering::SeqCst);
    }
    if req.reset_trip {
        state.trip_dm.store(0, Ordering::SeqCst);
    }
}

pub fn apply_odometer(state: &DashState, body: &[u8]) -> Result<(), ApiError> {
    let req = serde_json::from_slice::<OdometerRequest>(body).map_err(|_| ApiError::InvalidJson)?;
    apply_odometer_req(state, &req);
    Ok(())
}

/// Logger actions (same semantics as `POST /api/logs/action`).
pub fn log_action_req(logger: &Arc<LogManager>, req: &LogActionRequest) -> Result<(), ApiError> {
    match req.action.as_str() {
        "trigger" => logger.manual_trigger.store(true, Ordering::SeqCst),
        "stop" => logger.manual_stop.store(true, Ordering::SeqCst),
        "delete" => {
            if let Some(id) = req.id {
                logger.delete_file(id);
            }
        }
        "clear" => logger.clear_all(),
        _ => return Err(ApiError::UnknownAction),
    }
    Ok(())
}

pub fn log_action(logger: &Arc<LogManager>, body: &[u8]) -> Result<(), ApiError> {
    let req = serde_json::from_slice::<LogActionRequest>(body).map_err(|_| ApiError::InvalidJson)?;
    log_action_req(logger, &req)
}
