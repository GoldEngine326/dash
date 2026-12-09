use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::RwLock;

#[inline]
fn now_ms_state() -> u32 {
    crate::can::now_ms()
}

/// Maximum number of configurable CAN parameters (builtin + custom).
pub const MAX_PARAMS: usize = 32;

#[inline(never)]
fn f64_to_f32_noinline(v: f64) -> f32 {
    v as f32
}

fn de_f32_via_f64<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = f64::deserialize(deserializer)?;
    Ok(f64_to_f32_noinline(v))
}

fn de_opt_f32_via_f64<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<f64>::deserialize(deserializer)?;
    Ok(v.map(f64_to_f32_noinline))
}

fn de_f32_array6_via_f64<'de, D>(deserializer: D) -> Result<[f32; 6], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let arr = <[f64; 6]>::deserialize(deserializer)?;
    Ok([
        f64_to_f32_noinline(arr[0]),
        f64_to_f32_noinline(arr[1]),
        f64_to_f32_noinline(arr[2]),
        f64_to_f32_noinline(arr[3]),
        f64_to_f32_noinline(arr[4]),
        f64_to_f32_noinline(arr[5]),
    ])
}

/// Configurable CAN parameter definition (maps a CAN frame field to a dashboard signal).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanParamDef {
    pub id: String,
    pub name: String,
    pub label: String,
    pub unit: String,
    pub can_id: u32,
    #[serde(default)]
    pub ext: bool,
    pub start_bit: u8,
    pub bit_len: u8,
    #[serde(default)]
    pub motorola: bool,
    #[serde(default)]
    pub signed: bool,
    #[serde(deserialize_with = "de_f32_via_f64")]
    pub factor: f32,
    #[serde(deserialize_with = "de_f32_via_f64")]
    pub offset: f32,
    #[serde(default)]
    pub decimals: u8,
    #[serde(default)]
    pub builtin: bool,
    /// Warning threshold: tile turns to the warning colour when the value drops BELOW it (`None` = off).
    #[serde(default, deserialize_with = "de_opt_f32_via_f64", skip_serializing_if = "Option::is_none")]
    pub warn_lo: Option<f32>,
    /// Warning threshold: tile turns to the warning colour when the value rises ABOVE it (`None` = off).
    #[serde(default, deserialize_with = "de_opt_f32_via_f64", skip_serializing_if = "Option::is_none")]
    pub warn_hi: Option<f32>,
}

impl CanParamDef {
    /// Extracts the parameter's physical value from an 8-byte CAN payload.
    ///
    /// - Byte-aligned fields (`start_bit % 8 == 0 && bit_len % 8 == 0`) are decoded directly
    ///   using Little-Endian (`!motorola`) or Big-Endian (`motorola`) byte order starting at `start_bit / 8`.
    /// - Non-byte-aligned fields use standard DBC bit numbering (Intel `@1` or Motorola `@0`).
    pub fn extract(&self, data: &[u8; 8], dlc: u8) -> Option<f32> {
        if self.bit_len == 0 || self.bit_len > 32 || self.start_bit >= 64 || dlc > 8 {
            return None;
        }

        let raw: u64 = if self.start_bit % 8 == 0 && self.bit_len % 8 == 0 {
            let start_byte = (self.start_bit / 8) as usize;
            let num_bytes = (self.bit_len / 8) as usize;
            if start_byte + num_bytes > (dlc as usize) || start_byte + num_bytes > 8 {
                return None;
            }
            let mut acc = 0u64;
            if self.motorola {
                for i in 0..num_bytes {
                    acc = (acc << 8) | (data[start_byte + i] as u64);
                }
            } else {
                for i in 0..num_bytes {
                    acc |= (data[start_byte + i] as u64) << (i * 8);
                }
            }
            acc
        } else {
            let mut acc = 0u64;
            let mut pos = self.start_bit as i32;
            let max_bit = (dlc as i32) * 8;
            for i in 0..self.bit_len {
                if pos < 0 || pos >= 64 || pos >= max_bit {
                    return None;
                }
                let byte_idx = (pos as usize) / 8;
                let bit_idx = (pos as usize) % 8;
                let bit = ((data[byte_idx] >> bit_idx) & 1) as u64;
                if self.motorola {
                    acc = (acc << 1) | bit;
                    pos = if pos % 8 == 0 { pos + 15 } else { pos - 1 };
                } else {
                    acc |= bit << (i as u32);
                    pos += 1;
                }
            }
            acc
        };

        let val_raw: f32 = if self.signed && ((raw >> (self.bit_len - 1)) & 1) != 0 {
            let shift = 64 - self.bit_len;
            ((raw << shift) as i64 >> shift) as f32
        } else {
            raw as f32
        };

        Some(val_raw * self.factor + self.offset)
    }
}

/// Returns the 13 default rusEFI Verbose CAN parameter mappings relative to `base_id` (default `0x200`).
/// Number of individual EGT channels (cylinders) offered as builtin parameters `egt1`..`egt8`.
pub const EGT_CHANNELS: usize = 8;

/// Builtin per-cylinder EGT channel `n` (1-based). Default: rusEFI `Base + 9`, byte `n-1`, x5 °C.
pub fn egt_channel_param(base_id: u16, n: usize) -> CanParamDef {
    CanParamDef {
        id: format!("egt{}", n),
        name: format!("EGT cylinder {}", n),
        label: format!("EGT{}", n),
        unit: "C".into(),
        can_id: (base_id as u32) + 9,
        ext: false,
        start_bit: ((n - 1) * 8) as u8,
        bit_len: 8,
        motorola: false,
        signed: false,
        factor: 5.0,
        offset: 0.0,
        decimals: 0,
        builtin: true,
        warn_lo: None,
        warn_hi: None,
    }
}

/// `Some(0..8)` for the per-cylinder ids `egt1`..`egt8`.
pub fn egt_channel_index(id: &str) -> Option<usize> {
    let n: usize = id.strip_prefix("egt")?.parse().ok()?;
    (1..=EGT_CHANNELS).contains(&n).then(|| n - 1)
}

pub fn default_can_params_with_base(base_id: u16) -> Vec<CanParamDef> {
    let mut v = default_can_params_core(base_id);
    for n in 1..=EGT_CHANNELS {
        v.push(egt_channel_param(base_id, n));
    }
    v
}

fn default_can_params_core(base_id: u16) -> Vec<CanParamDef> {
    let base = base_id as u32;
    vec![
        CanParamDef {
            id: "rpm".into(),
            name: "RPM (Obroty silnika)".into(),
            label: "RPM".into(),
            unit: "RPM".into(),
            can_id: base + 1,
            ext: false,
            start_bit: 0,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 1.0,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "speed".into(),
            name: "VSS (Prędkość km/h)".into(),
            label: "SPEED".into(),
            unit: "km/h".into(),
            can_id: base + 1,
            ext: false,
            start_bit: 48,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 1.0,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "egt".into(),
            name: "EGT (Temp. spalin)".into(),
            label: "EGT".into(),
            unit: "C".into(),
            can_id: base + 9,
            ext: false,
            start_bit: 0,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 5.0,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "coolant".into(),
            name: "CLT (Temp. wody)".into(),
            label: "CLT".into(),
            unit: "C".into(),
            can_id: base + 3,
            ext: false,
            start_bit: 16,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 1.0,
            offset: -40.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "iat".into(),
            name: "IAT (Temp. dolotu)".into(),
            label: "IAT".into(),
            unit: "C".into(),
            can_id: base + 3,
            ext: false,
            start_bit: 24,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 1.0,
            offset: -40.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "oil_press".into(),
            name: "Ciśnienie oleju".into(),
            label: "OIL P".into(),
            unit: "kPa".into(),
            can_id: base + 4,
            ext: false,
            start_bit: 16,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.0333,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "oil_temp".into(),
            name: "Temp. oleju".into(),
            label: "OIL T".into(),
            unit: "C".into(),
            can_id: base + 4,
            ext: false,
            start_bit: 32,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 1.0,
            offset: -40.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "afr".into(),
            name: "AFR / Lambda".into(),
            label: "AFR".into(),
            unit: ":1".into(),
            can_id: base + 7,
            ext: false,
            start_bit: 0,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.00147,
            offset: 0.0,
            decimals: 1,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "boost".into(),
            name: "Boost (Doładowanie)".into(),
            label: "BOOST".into(),
            unit: "kPa".into(),
            can_id: base + 3,
            ext: false,
            start_bit: 0,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.0333,
            offset: -101.3,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "map".into(),
            name: "MAP (Ciśnienie kolektora)".into(),
            label: "MAP".into(),
            unit: "kPa".into(),
            can_id: base + 3,
            ext: false,
            start_bit: 0,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.0333,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "vbat".into(),
            name: "Napięcie akumulatora (VBAT)".into(),
            label: "VBAT".into(),
            unit: "V".into(),
            can_id: base + 4,
            ext: false,
            start_bit: 48,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.001,
            offset: 0.0,
            decimals: 1,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "fuel_press".into(),
            name: "Ciśnienie paliwa".into(),
            label: "FUEL P".into(),
            unit: "kPa".into(),
            can_id: base + 7,
            ext: false,
            start_bit: 32,
            bit_len: 16,
            motorola: false,
            signed: false,
            factor: 0.0333,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "fuel_level".into(),
            name: "Poziom paliwa".into(),
            label: "FUEL".into(),
            unit: "%".into(),
            can_id: base + 3,
            ext: false,
            start_bit: 56,
            bit_len: 8,
            motorola: false,
            signed: false,
            factor: 0.5,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
        CanParamDef {
            id: "gear".into(),
            name: "Bieg (Gear CAN / EMU)".into(),
            label: "GEAR".into(),
            unit: "".into(),
            can_id: base + 1,
            ext: false,
            start_bit: 56,
            bit_len: 8,
            motorola: false,
            signed: true,
            factor: 1.0,
            offset: 0.0,
            decimals: 0,
            builtin: true,
            warn_lo: None,
            warn_hi: None,
        },
    ]
}

pub fn default_can_params() -> Vec<CanParamDef> {
    default_can_params_with_base(0x200)
}

fn default_true() -> bool {
    true
}

fn default_log_pre_sec() -> u16 {
    10
}

fn default_log_post_sec() -> u16 {
    10
}

fn default_log_interval_ms() -> u16 {
    100
}

fn default_log_trigger_mode() -> String {
    "egt_alarm".into()
}

fn default_log_trigger_param() -> String {
    "egt".into()
}

fn default_log_threshold() -> f32 {
    850.0
}

fn default_gear_mode() -> String {
    "auto".into()
}

fn default_emu_base_id() -> u16 {
    0x600
}

fn default_gear_count() -> u8 {
    6
}

fn default_final_drive() -> f32 {
    3.91
}

fn default_tire_circ_m() -> f32 {
    1.98
}

fn default_gear_ratios() -> [f32; 6] {
    [3.77, 2.18, 1.43, 1.08, 0.85, 0.70]
}

fn default_ble_pin() -> u32 {
    123456
}

fn default_rpm_color_lo() -> u16 {
    rgb888_to_565(40, 220, 90)
}

fn default_rpm_color_hi() -> u16 {
    rgb888_to_565(255, 140, 0)
}

fn default_gear_tol_pct() -> u8 {
    18
}

/// Persistent dashboard settings editable from the phone web interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashConfig {
    /// Background color in RGB565
    pub bg_color_rgb565: u16,
    /// Primary accent / RPM bar color in RGB565
    pub primary_color_rgb565: u16,
    /// Shift-light / redline color in RGB565
    pub warning_color_rgb565: u16,
    /// Main digits color in RGB565
    pub text_color_rgb565: u16,
    /// Unlit RPM segments / bargraph track color in RGB565
    pub panel_color_rgb565: u16,
    /// RPM bar colour follows the RPM: user's start colour at idle blending into the end colour
    /// at max RPM over the whole scale (shift flash still uses the warning colour)
    #[serde(default)]
    pub rpm_gradient: bool,
    /// RPM bar colour at low RPM (RGB565), used when `rpm_gradient` is on
    #[serde(default = "default_rpm_color_lo")]
    pub rpm_color_lo_rgb565: u16,
    /// RPM bar colour at max RPM (RGB565), used when `rpm_gradient` is on
    #[serde(default = "default_rpm_color_hi")]
    pub rpm_color_hi_rgb565: u16,
    /// Background texture: 0 = layout default (carbon for the original layouts, plain for the
    /// new ones), 1 = plain, 2 = carbon, 3 = honeycomb, 4 = perforated metal,
    /// 5 = diamond plate, 6 = 3D tunnel, 7 = isometric cubes, 8 = corrugated sheet,
    /// 9 = pyramid studs, 10 = spheres, 11 = neon floor, 12 = low-poly facets,
    /// 13 = wireframe terrain, 14 = planet, 15 = warp streaks, 16 = floating cubes
    #[serde(default)]
    pub bg_style: u8,
    /// Maximum RPM scale on bar
    pub rpm_max: u16,
    /// Shift-light activation threshold RPM
    pub rpm_shift: u16,
    /// EGT alarm threshold in Celsius (e.g., 850 C)
    pub egt_alarm_c: u16,
    /// EGT hysteresis in Celsius (e.g., 15 C)
    pub egt_hysteresis_c: u16,
    /// Screen brightness percentage (5..=100)
    pub brightness_pct: u8,
    /// Enable built-in telemetry simulator when ECU is not connected
    pub demo_mode: bool,
    /// Base CAN ID for rusEFI verbose broadcast (default 0x200)
    pub can_base_id: u16,
    /// Six configurable tiles shown around the central Speed/RPM view (by `CanParamDef.id`)
    pub slots: [String; 6],
    /// Configurable CAN parameters (builtin + user-defined custom parameters)
    #[serde(default = "default_can_params")]
    pub params: Vec<CanParamDef>,
    /// Enable automatic parameter logging on trigger / alarm
    #[serde(default = "default_true")]
    pub log_enabled: bool,
    /// Seconds of pre-trigger circular buffer recorded before alarm
    #[serde(default = "default_log_pre_sec")]
    pub log_pre_sec: u16,
    /// Seconds recorded after alarm condition clears
    #[serde(default = "default_log_post_sec")]
    pub log_post_sec: u16,
    /// Sampling interval in milliseconds (50..=1000)
    #[serde(default = "default_log_interval_ms")]
    pub log_interval_ms: u16,
    /// Trigger condition mode: "egt_alarm", "egt_or_shift", "param_above", "param_below"
    #[serde(default = "default_log_trigger_mode")]
    pub log_trigger_mode: String,
    /// Parameter ID for "param_above" / "param_below" trigger modes
    #[serde(default = "default_log_trigger_param")]
    pub log_trigger_param: String,
    /// Threshold value for "param_above" / "param_below" trigger modes
    #[serde(default = "default_log_threshold", deserialize_with = "de_f32_via_f64")]
    pub log_trigger_threshold: f32,
    /// Selected display layout design (implemented in `src/designs/`):
    /// 0 = Classic (Ribbon + Center Speed/RPM + 2x3 side tiles)
    /// 1 = Analog Gauges (Dual circular dial gauges + 2 center + 4 bottom parameter tiles)
    /// 2 = Digital HUD (Segmented LED bar + Dual digital cockpit + 2 side + 4 bottom tiles)
    /// 3 = Racing GT (F1 center-converging shift LEDs + RPM-dominant center + 2x3 bargraph tiles)
    #[serde(default)]
    pub display_design: u8,
    /// Gear source mode: "auto", "can", "emu", "calc"
    #[serde(default = "default_gear_mode")]
    pub gear_mode: String,
    /// Base CAN ID for Ecumaster EMU stream (default 0x600; gear frame is emu_base_id + 4 = 0x604)
    #[serde(default = "default_emu_base_id")]
    pub emu_base_id: u16,
    /// Number of forward gears for RPM/speed ratio calculation (4..=6)
    #[serde(default = "default_gear_count")]
    pub gear_count: u8,
    /// Final drive (differential) ratio (e.g. 3.91)
    #[serde(default = "default_final_drive", deserialize_with = "de_f32_via_f64")]
    pub final_drive: f32,
    /// Wheel rolling circumference in meters (e.g. 1.98 for 205/55 R16)
    #[serde(default = "default_tire_circ_m", deserialize_with = "de_f32_via_f64")]
    pub tire_circ_m: f32,
    /// Gearbox ratios for gears 1..=6
    #[serde(default = "default_gear_ratios", deserialize_with = "de_f32_array6_via_f64")]
    pub gear_ratios: [f32; 6],
    /// Ratio match tolerance percentage (5..=35%)
    #[serde(default = "default_gear_tol_pct")]
    pub gear_tol_pct: u8,
    /// Start the Wi-Fi SoftAP + web panel (`uDash-S3`). Bluetooth LE is always on.
    /// Turning Wi-Fi off frees the radio for BLE; takes effect after a restart.
    #[serde(default)]
    pub wifi_enabled: bool,
    /// 6-digit Bluetooth pairing PIN (0..=999999). Takes effect after a restart.
    #[serde(default = "default_ble_pin")]
    pub ble_pin: u32,
}

impl DashConfig {
    /// Moves a config saved with the old factory palette (cyan / slate) to the ECUMASTER-style
    /// defaults. The four Web-UI colours are replaced only if all of them still equal the old
    /// factory values (a user's own choice is kept); `panel` has no Web UI picker, so its old
    /// default is always replaced. Returns `true` if anything changed.
    pub fn migrate_legacy_theme(&mut self) -> bool {
        let def = DashConfig::default();
        let mut changed = false;
        let legacy_four = self.bg_color_rgb565 == rgb888_to_565(8, 10, 16)
            && self.primary_color_rgb565 == rgb888_to_565(0, 212, 255)
            && self.warning_color_rgb565 == rgb888_to_565(255, 42, 42)
            && self.text_color_rgb565 == rgb888_to_565(245, 248, 255);
        if legacy_four {
            self.bg_color_rgb565 = def.bg_color_rgb565;
            self.primary_color_rgb565 = def.primary_color_rgb565;
            self.warning_color_rgb565 = def.warning_color_rgb565;
            self.text_color_rgb565 = def.text_color_rgb565;
            changed = true;
        }
        // 6214 = Web UI fallback used when `panel_color_rgb565` was missing from the config
        if self.panel_color_rgb565 == rgb888_to_565(24, 30, 44) || self.panel_color_rgb565 == 6214 {
            self.panel_color_rgb565 = def.panel_color_rgb565;
            changed = true;
        }
        changed
    }

    /// Clamps and validates configuration fields and CAN parameter definitions.
    pub fn sanitize(&mut self) {
        if self.ble_pin > 999_999 {
            self.ble_pin = default_ble_pin();
        }
        self.display_design = self.display_design.min(crate::designs::MAX_DESIGN_ID);
        self.gear_mode = match self.gear_mode.trim() {
            "can" | "emu" | "calc" | "auto" => self.gear_mode.trim().to_string(),
            _ => default_gear_mode(),
        };
        self.emu_base_id = self.emu_base_id.min(0x7F0);
        self.gear_count = self.gear_count.clamp(4, 6);
        if !self.final_drive.is_finite() {
            self.final_drive = default_final_drive();
        } else {
            self.final_drive = self.final_drive.clamp(1.5, 8.0);
        }
        if !self.tire_circ_m.is_finite() {
            self.tire_circ_m = default_tire_circ_m();
        } else {
            self.tire_circ_m = self.tire_circ_m.clamp(1.0, 3.5);
        }
        let def_ratios = default_gear_ratios();
        for (i, r) in self.gear_ratios.iter_mut().enumerate() {
            if !r.is_finite() {
                *r = def_ratios[i];
            } else {
                *r = r.clamp(0.3, 8.0);
            }
        }
        self.gear_tol_pct = self.gear_tol_pct.clamp(5, 35);

        self.brightness_pct = self.brightness_pct.clamp(5, 100);
        self.rpm_max = self.rpm_max.max(1000);
        self.log_pre_sec = self.log_pre_sec.clamp(1, 120);
        self.log_post_sec = self.log_post_sec.clamp(1, 120);
        self.log_interval_ms = self.log_interval_ms.clamp(50, 1000);
        if self.log_trigger_mode.trim().is_empty() {
            self.log_trigger_mode = default_log_trigger_mode();
        }
        if self.log_trigger_param.trim().is_empty() {
            self.log_trigger_param = default_log_trigger_param();
        }
        if !self.log_trigger_threshold.is_finite() {
            self.log_trigger_threshold = self.egt_alarm_c as f32;
        }
        if self.params.is_empty() {
            self.params = default_can_params_with_base(self.can_base_id);
        }
        if self.params.iter().all(|p| p.id != "gear") && self.params.len() < MAX_PARAMS {
            self.params.push(CanParamDef {
                id: "gear".into(),
                name: "Bieg (Gear CAN / EMU)".into(),
                label: "GEAR".into(),
                unit: "".into(),
                can_id: (self.can_base_id as u32) + 1,
                ext: false,
                start_bit: 56,
                bit_len: 8,
                motorola: false,
                signed: true,
                factor: 1.0,
                offset: 0.0,
                decimals: 0,
                builtin: true,
                warn_lo: None,
                warn_hi: None,
            });
        }
        // Configs saved before the 8-channel EGT update get egt1..egt8 appended (while there is room)
        for n in 1..=EGT_CHANNELS {
            if self.params.len() >= MAX_PARAMS {
                break;
            }
            let id = format!("egt{}", n);
            if self.params.iter().all(|p| p.id != id) {
                self.params.push(egt_channel_param(self.can_base_id, n));
            }
        }
        if self.params.len() > MAX_PARAMS {
            self.params.truncate(MAX_PARAMS);
        }

        for (idx, p) in self.params.iter_mut().enumerate() {
            let trimmed_id = p.id.trim();
            if trimmed_id.is_empty() {
                p.id = format!("custom_{}", idx + 1);
            } else if trimmed_id.len() != p.id.len() {
                p.id = trimmed_id.to_string();
            }

            let trimmed_label = p.label.trim();
            if trimmed_label.is_empty() {
                p.label = if p.id.len() > 10 {
                    p.id[..10].to_uppercase()
                } else {
                    p.id.to_uppercase()
                };
            } else if trimmed_label.len() != p.label.len() {
                p.label = trimmed_label.to_string();
            }

            let trimmed_name = p.name.trim();
            if trimmed_name.is_empty() {
                p.name = p.label.clone();
            } else if trimmed_name.len() != p.name.len() {
                p.name = trimmed_name.to_string();
            }

            p.start_bit = p.start_bit.min(63);
            p.bit_len = p.bit_len.clamp(1, 32);
            p.decimals = p.decimals.min(2);
            p.can_id = if p.ext {
                p.can_id.min(0x1FFF_FFFF)
            } else {
                p.can_id.min(0x7FF)
            };
            if !p.factor.is_finite() {
                p.factor = 1.0;
            }
            if !p.offset.is_finite() {
                p.offset = 0.0;
            }
            if p.warn_lo.is_some_and(|v| !v.is_finite()) {
                p.warn_lo = None;
            }
            if p.warn_hi.is_some_and(|v| !v.is_finite()) {
                p.warn_hi = None;
            }
        }
    }
}

impl Default for DashConfig {
    fn default() -> Self {
        Self {
            bg_color_rgb565: rgb888_to_565(20, 20, 22),       // charcoal
            primary_color_rgb565: rgb888_to_565(255, 200, 0), // yellow (lit segments, accents)
            warning_color_rgb565: rgb888_to_565(235, 25, 25), // Redline / alarm red
            text_color_rgb565: rgb888_to_565(255, 255, 255),  // White digits & scales
            panel_color_rgb565: rgb888_to_565(140, 140, 144), // Grey unlit segments / bar tracks
            rpm_gradient: false,
            rpm_color_lo_rgb565: default_rpm_color_lo(),
            rpm_color_hi_rgb565: default_rpm_color_hi(),
            bg_style: 0,
            rpm_max: 8000,
            rpm_shift: 6800,
            egt_alarm_c: 850,
            egt_hysteresis_c: 15,
            brightness_pct: 85,
            demo_mode: true,
            can_base_id: 0x200,
            slots: [
                "egt".into(),
                "coolant".into(),
                "oil_press".into(),
                "afr".into(),
                "boost".into(),
                "vbat".into(),
            ],
            params: default_can_params(),
            log_enabled: true,
            log_pre_sec: 10,
            log_post_sec: 10,
            log_interval_ms: 100,
            log_trigger_mode: default_log_trigger_mode(),
            log_trigger_param: default_log_trigger_param(),
            log_trigger_threshold: 850.0,
            display_design: 0,
            gear_mode: default_gear_mode(),
            emu_base_id: default_emu_base_id(),
            gear_count: default_gear_count(),
            final_drive: default_final_drive(),
            tire_circ_m: default_tire_circ_m(),
            gear_ratios: default_gear_ratios(),
            gear_tol_pct: default_gear_tol_pct(),
            wifi_enabled: false,
            ble_pin: default_ble_pin(),
        }
    }
}

#[inline]
pub const fn rgb888_to_565(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 & 0xF8) << 8) | ((g as u16 & 0xFC) << 3) | (b as u16 >> 3)
}

/// Snapshot of live engine values for rendering and WebSocket broadcast.
/// Remains `Copy` and allocation-free for real-time 49 FPS Core 1 rendering.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct TelemetrySnapshot {
    pub rpm: f32,
    pub speed_kph: f32,
    pub egt_max_c: f32,
    pub egt_channels_c: [u16; 8],
    pub coolant_c: f32,
    pub iat_c: f32,
    pub map_kpa: f32,
    pub boost_kpa: f32,
    pub oil_press_kpa: f32,
    pub oil_temp_c: f32,
    pub vbat_v: f32,
    pub afr: f32,
    pub fuel_press_kpa: f32,
    pub fuel_level_pct: f32,
    pub odometer_km: f64,
    pub trip_km: f64,
    pub egt_alarm: bool,
    pub can_online: bool,
    pub log_recording: bool,
    pub latest_log_id: u32,
    pub gear: i8,
    pub param_values: [f32; MAX_PARAMS],
}

/// Lock-free atomic f32 wrapper for zero-contention cross-core telemetry updates.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub const fn new(val: f32) -> Self {
        Self(AtomicU32::new(val.to_bits()))
    }

    #[inline]
    pub fn store(&self, val: f32) {
        self.0.store(val.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

fn initial_value_for_id(id: &str) -> f32 {
    match id {
        "egt" => 320.0,
        "coolant" => 88.0,
        "iat" => 32.0,
        "map" => 100.0,
        "boost" => -1.3,
        "oil_press" => 380.0,
        "oil_temp" => 92.0,
        "vbat" => 14.1,
        "afr" => 14.7,
        "fuel_press" => 300.0,
        "fuel_level" => 75.0,
        "gear" => 0.0,
        _ => 0.0,
    }
}

/// Global shared state across Core 0 (CAN, Odometer, Wi-Fi/WebSocket) and Core 1 (60 FPS UI).
/// Uses 32-bit native atomics (`AtomicU32` / `AtomicI32`) for lock-free operation on Xtensa LX7.
pub struct DashState {
    pub rpm: AtomicF32,
    pub speed_kph: AtomicF32,
    pub egt_max_c: AtomicF32,
    pub coolant_c: AtomicF32,
    pub iat_c: AtomicF32,
    pub map_kpa: AtomicF32,
    pub oil_press_kpa: AtomicF32,
    pub oil_temp_c: AtomicF32,
    pub vbat_v: AtomicF32,
    pub afr: AtomicF32,
    pub fuel_press_kpa: AtomicF32,
    pub fuel_level_pct: AtomicF32,
    pub param_values: [AtomicF32; MAX_PARAMS],
    /// Per-cylinder EGT (°C) and the time it last arrived (ms, 0 = never).
    pub egt_ch_c: [AtomicF32; EGT_CHANNELS],
    pub egt_ch_ms: [AtomicU32; EGT_CHANNELS],
    /// Last value of the combined `egt` parameter (max scan of the rusEFI EGT frame).
    pub egt_combined_c: AtomicF32,
    pub egt_combined_ms: AtomicU32,

    /// Resolved active gear (-1 = R, 0 = N, 1..=8 = forward gear)
    pub gear: AtomicI32,
    /// Raw gear value decoded from CAN `param.id == "gear"`
    pub can_gear_raw: AtomicI32,
    pub last_can_gear_ms: AtomicU32,
    /// Raw gear value decoded from Ecumaster EMU CAN frame (`emu_base_id + 4`, byte 0)
    pub emu_gear_raw: AtomicI32,
    pub last_emu_gear_ms: AtomicU32,

    /// Total vehicle odometer in decimeters (0.1 m; 1 km = 10_000 dm, max ~429,496 km in u32)
    pub odometer_dm: AtomicU32,
    /// Session trip meter in decimeters (1 km = 10_000 dm)
    pub trip_dm: AtomicU32,
    /// Flag set when user manually edits odometer via phone UI so NVS persists immediately
    pub odometer_dirty_force_save: AtomicBool,

    /// Active EGT alarm state (with hysteresis applied)
    pub egt_alarm_active: AtomicBool,
    /// True if valid CAN frames were received within the last 2000 ms
    pub can_online: AtomicBool,
    /// Last CAN RX timestamp in ms (wrapping 32-bit counter)
    pub last_can_rx_ms: AtomicU32,

    /// True when the parameter logger is actively recording an alarm/post window
    pub log_recording: AtomicBool,
    /// ID of the most recently completed log file (0 if none)
    pub latest_log_id: AtomicU32,

    /// Configuration counter incremented whenever visual/theme/CAN settings change
    pub config_generation: AtomicU32,
    pub config: RwLock<DashConfig>,
}

impl DashState {
    pub fn new(mut initial_config: DashConfig, initial_odometer_dm: u32) -> Self {
        initial_config.sanitize();
        let param_values = core::array::from_fn(|i| {
            let init = initial_config
                .params
                .get(i)
                .map(|p| initial_value_for_id(&p.id))
                .unwrap_or(0.0);
            AtomicF32::new(init)
        });

        Self {
            rpm: AtomicF32::new(0.0),
            speed_kph: AtomicF32::new(0.0),
            egt_max_c: AtomicF32::new(320.0),
            coolant_c: AtomicF32::new(88.0),
            iat_c: AtomicF32::new(32.0),
            map_kpa: AtomicF32::new(100.0),
            oil_press_kpa: AtomicF32::new(380.0),
            oil_temp_c: AtomicF32::new(92.0),
            vbat_v: AtomicF32::new(14.1),
            afr: AtomicF32::new(14.7),
            fuel_press_kpa: AtomicF32::new(300.0),
            fuel_level_pct: AtomicF32::new(75.0),
            param_values,
            egt_ch_c: core::array::from_fn(|_| AtomicF32::new(0.0)),
            egt_ch_ms: core::array::from_fn(|_| AtomicU32::new(0)),
            egt_combined_c: AtomicF32::new(320.0),
            egt_combined_ms: AtomicU32::new(0),
            gear: AtomicI32::new(0),
            can_gear_raw: AtomicI32::new(0),
            last_can_gear_ms: AtomicU32::new(0),
            emu_gear_raw: AtomicI32::new(0),
            last_emu_gear_ms: AtomicU32::new(0),
            odometer_dm: AtomicU32::new(initial_odometer_dm),
            trip_dm: AtomicU32::new(0),
            odometer_dirty_force_save: AtomicBool::new(false),
            egt_alarm_active: AtomicBool::new(false),
            can_online: AtomicBool::new(false),
            last_can_rx_ms: AtomicU32::new(0),
            log_recording: AtomicBool::new(false),
            latest_log_id: AtomicU32::new(0),
            config_generation: AtomicU32::new(1),
            config: RwLock::new(initial_config),
        }
    }

    /// Updates a parameter's lock-free value slot and mirrors builtin signals to named atomics.
    #[inline]
    pub fn set_param_value(&self, idx: usize, id: &str, val: f32) {
        if idx < MAX_PARAMS {
            self.param_values[idx].store(val);
        }
        match id {
            "rpm" => self.rpm.store(val),
            "speed" => self.speed_kph.store(val),
            "gear" => {
                let g = (val.round() as i32).clamp(-1, 8);
                self.can_gear_raw.store(g, Ordering::Relaxed);
            }
            "egt" => {
                self.egt_combined_c.store(val);
                self.egt_combined_ms.store(now_ms_state().max(1), Ordering::Relaxed);
                self.refresh_egt_max();
            }
            _ if id.starts_with("egt") => {
                if let Some(ch) = egt_channel_index(id) {
                    self.egt_ch_c[ch].store(val);
                    self.egt_ch_ms[ch].store(now_ms_state().max(1), Ordering::Relaxed);
                    self.refresh_egt_max();
                }
            }
            "coolant" => self.coolant_c.store(val),
            "iat" => self.iat_c.store(val),
            "map" => self.map_kpa.store(val),
            "oil_press" => self.oil_press_kpa.store(val),
            "oil_temp" => self.oil_temp_c.store(val),
            "vbat" => self.vbat_v.store(val),
            "afr" => self.afr.store(val),
            "fuel_press" => self.fuel_press_kpa.store(val),
            "fuel_level" => self.fuel_level_pct.store(val),
            _ => {}
        }
    }

    #[inline]
    pub fn set_can_gear_stamp(&self, now_ms: u32) {
        self.last_can_gear_ms.store(now_ms, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_emu_gear(&self, gear: i8, now_ms: u32) {
        self.emu_gear_raw
            .store((gear as i32).clamp(-1, 8), Ordering::Relaxed);
        self.last_emu_gear_ms.store(now_ms, Ordering::Relaxed);
    }

    /// Computes active gear according to `cfg.gear_mode` (`"auto"`, `"can"`, `"emu"`, `"calc"`).
    /// Updates `self.gear` atomically for lock-free UI rendering and WebSocket broadcast.
    pub fn update_active_gear(
        &self,
        cfg: &DashConfig,
        now_ms: u32,
        prev_calc_gear: &mut i8,
        mismatch_since_ms: &mut u32,
    ) -> i8 {
        let rpm = self.rpm.load();
        let speed_kph = self.speed_kph.load();
        let can_online = self.can_online.load(Ordering::Relaxed);

        let last_can_g = self.last_can_gear_ms.load(Ordering::Relaxed);
        let can_fresh = (can_online && last_can_g != 0 && now_ms.wrapping_sub(last_can_g) <= 2500)
            || (!can_online && cfg.demo_mode);
        let can_gear = if can_fresh {
            self.can_gear_raw.load(Ordering::Relaxed).clamp(-1, 8) as i8
        } else {
            0
        };

        let last_emu_g = self.last_emu_gear_ms.load(Ordering::Relaxed);
        let emu_fresh = can_online && last_emu_g != 0 && now_ms.wrapping_sub(last_emu_g) <= 2500;
        let emu_gear = if emu_fresh {
            self.emu_gear_raw.load(Ordering::Relaxed).clamp(-1, 8) as i8
        } else {
            0
        };

        let calc_gear = Self::calculate_gear_from_ratios(
            cfg,
            rpm,
            speed_kph,
            now_ms,
            prev_calc_gear,
            mismatch_since_ms,
        );

        let resolved = match cfg.gear_mode.as_str() {
            "can" => can_gear,
            "emu" => {
                if emu_fresh {
                    emu_gear
                } else {
                    can_gear
                }
            }
            "calc" => calc_gear,
            _ => {
                // "auto": prefer live EMU/CAN non-zero gear (or R / N at standstill);
                // fall back to RPM/speed/ratio calculation whenever ECU reports 0 while driving.
                if emu_fresh && (emu_gear != 0 || speed_kph < 2.0) {
                    emu_gear
                } else if can_fresh && (can_gear != 0 || speed_kph < 2.0) {
                    can_gear
                } else {
                    calc_gear
                }
            }
        };

        self.gear.store(resolved as i32, Ordering::Relaxed);
        resolved
    }

    fn calculate_gear_from_ratios(
        cfg: &DashConfig,
        rpm: f32,
        speed_kph: f32,
        now_ms: u32,
        prev_calc_gear: &mut i8,
        mismatch_since_ms: &mut u32,
    ) -> i8 {
        if speed_kph < 1.5 || rpm < 400.0 {
            *prev_calc_gear = 0;
            *mismatch_since_ms = 0;
            return 0;
        }

        let measured_ratio = (rpm * cfg.tire_circ_m * 0.06) / (speed_kph * cfg.final_drive);
        let count = (cfg.gear_count.clamp(1, 6)) as usize;
        let tol = (cfg.gear_tol_pct as f32) * 0.01;

        let mut best_gear: i8 = 0;
        let mut best_err = f32::MAX;
        let mut prev_err = f32::MAX;

        for idx in 0..count {
            let target = cfg.gear_ratios[idx].max(0.1);
            let err = (measured_ratio - target).abs() / target;
            if (idx as i8 + 1) == *prev_calc_gear {
                prev_err = err;
            }
            if err < best_err {
                best_err = err;
                best_gear = (idx as i8) + 1;
            }
        }

        if best_err <= tol {
            *mismatch_since_ms = 0;
            if *prev_calc_gear >= 1 && *prev_calc_gear <= (count as i8) && best_gear != *prev_calc_gear {
                if prev_err <= tol * 1.15 && best_err >= prev_err * 0.75 {
                    return *prev_calc_gear;
                }
            }
            *prev_calc_gear = best_gear;
            best_gear
        } else {
            if *mismatch_since_ms == 0 {
                *mismatch_since_ms = now_ms.max(1);
            }
            if now_ms.wrapping_sub(*mismatch_since_ms) >= 250 {
                *prev_calc_gear = 0;
                0
            } else {
                *prev_calc_gear
            }
        }
    }

    /// Hottest EGT among the combined `egt` value and every per-cylinder channel heard in the
    /// last 2.5 s; drives `egt_max_c` and the EGT alarm.
    fn refresh_egt_max(&self) {
        let now = now_ms_state();
        let fresh = |ms: u32| ms != 0 && now.wrapping_sub(ms) <= 2500;
        let mut max = if fresh(self.egt_combined_ms.load(Ordering::Relaxed)) {
            self.egt_combined_c.load()
        } else {
            0.0
        };
        for ch in 0..EGT_CHANNELS {
            if fresh(self.egt_ch_ms[ch].load(Ordering::Relaxed)) {
                max = max.max(self.egt_ch_c[ch].load());
            }
        }
        self.update_egt_alarm(max);
    }

    /// Evaluates EGT alarm with hysteresis to prevent rapid flickering at threshold boundary.
    pub fn update_egt_alarm(&self, current_egt_c: f32) -> bool {
        self.egt_max_c.store(current_egt_c);
        let (threshold, hysteresis) = {
            let cfg = self.config.read().unwrap();
            (cfg.egt_alarm_c as f32, cfg.egt_hysteresis_c as f32)
        };
        let was_active = self.egt_alarm_active.load(Ordering::Relaxed);
        let now_active = if was_active {
            current_egt_c >= (threshold - hysteresis)
        } else {
            current_egt_c >= threshold
        };
        self.egt_alarm_active.store(now_active, Ordering::Relaxed);
        now_active
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let map_kpa = self.map_kpa.load();
        let odo_dm = self.odometer_dm.load(Ordering::Relaxed);
        let trip_dm = self.trip_dm.load(Ordering::Relaxed);
        let mut param_values = [0.0f32; MAX_PARAMS];
        for (dst, src) in param_values.iter_mut().zip(self.param_values.iter()) {
            *dst = src.load();
        }
        TelemetrySnapshot {
            rpm: self.rpm.load(),
            speed_kph: self.speed_kph.load(),
            egt_max_c: self.egt_max_c.load(),
            egt_channels_c: core::array::from_fn(|ch| {
                let ms = self.egt_ch_ms[ch].load(Ordering::Relaxed);
                if ms != 0 && now_ms_state().wrapping_sub(ms) <= 2500 {
                    self.egt_ch_c[ch].load().clamp(0.0, 1500.0) as u16
                } else {
                    0
                }
            }),
            coolant_c: self.coolant_c.load(),
            iat_c: self.iat_c.load(),
            map_kpa,
            boost_kpa: map_kpa - 101.3,
            oil_press_kpa: self.oil_press_kpa.load(),
            oil_temp_c: self.oil_temp_c.load(),
            vbat_v: self.vbat_v.load(),
            afr: self.afr.load(),
            fuel_press_kpa: self.fuel_press_kpa.load(),
            fuel_level_pct: self.fuel_level_pct.load(),
            odometer_km: (odo_dm as f64) / 10_000.0,
            trip_km: (trip_dm as f64) / 10_000.0,
            egt_alarm: self.egt_alarm_active.load(Ordering::Relaxed),
            can_online: self.can_online.load(Ordering::Relaxed),
            log_recording: self.log_recording.load(Ordering::Relaxed),
            latest_log_id: self.latest_log_id.load(Ordering::Acquire),
            gear: self.gear.load(Ordering::Relaxed).clamp(-1, 8) as i8,
            param_values,
        }
    }

    pub fn set_odometer_km(&self, km: f64) {
        let clamped_km = km.clamp(0.0, 400_000.0);
        let dm = (clamped_km * 10_000.0) as u32;
        self.odometer_dm.store(dm, Ordering::SeqCst);
        self.odometer_dirty_force_save.store(true, Ordering::SeqCst);
    }
}
