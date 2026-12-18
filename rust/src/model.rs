use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::Json;

/// Formats a UTC timestamp in RFC3339 format with millisecond precision (e.g. "2026-12-18T09:05:14.125Z").
pub fn format_rfc3339(ts_ms: i64) -> String {
    let secs = ts_ms.div_euclid(1000);
    let ms = ts_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{ms:03}Z")
}

/// Parses an RFC3339 UTC/offset timestamp string into Unix milliseconds (for cross-backend JSONL replay).
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let parse_num = |lo: usize, hi: usize| -> Option<i64> {
        let slice = b.get(lo..hi)?;
        if !slice.iter().all(|c| c.is_ascii_digit()) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse::<i64>().ok()
    };
    let year = parse_num(0, 4)?;
    let month = parse_num(5, 7)?;
    let day = parse_num(8, 10)?;
    let hour = parse_num(11, 13)?;
    let min = parse_num(14, 16)?;
    let sec = parse_num(17, 19)?;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut pos = 19;
    let mut ms: i64 = 0;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let fstart = pos;
        while pos < b.len() && b[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = std::str::from_utf8(&b[fstart..pos]).ok()?;
        if !frac.is_empty() {
            let mut scaled = String::with_capacity(3);
            for ch in frac.chars().take(3) {
                scaled.push(ch);
            }
            while scaled.len() < 3 {
                scaled.push('0');
            }
            ms = scaled.parse::<i64>().ok()?;
        }
    }
    let tz_offset_sec: i64 = match b.get(pos) {
        Some(b'Z') | Some(b'z') => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let tzh = parse_num(pos + 1, pos + 3)?;
            let tzm = if b.get(pos + 3) == Some(&b':') {
                parse_num(pos + 4, pos + 6)?
            } else {
                parse_num(pos + 3, pos + 5)?
            };
            if tzh > 23 || tzm > 59 {
                return None;
            }
            let mag = tzh * 3600 + tzm * 60;
            if sign == b'+' { mag } else { -mag }
        }
        _ => return None,
    };
    // Howard Hinnant days-from-civil algorithm
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = (month + if month > 2 { -3 } else { 9 }) as u64;
    let doy = (153 * m_adj + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let total_secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_sec;
    Some(total_secs * 1000 + ms)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceMode {
    Simulator,
    LinuxIW,
    LinuxProc,
    MacOSWifi,
    UdpCsi,
}

impl SourceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceMode::Simulator => "simulator",
            SourceMode::LinuxIW => "linux_iw",
            SourceMode::LinuxProc => "linux_proc",
            SourceMode::MacOSWifi => "macos_wifi",
            SourceMode::UdpCsi => "udp_csi",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "simulator" => Some(SourceMode::Simulator),
            "linux_iw" => Some(SourceMode::LinuxIW),
            "linux_proc" => Some(SourceMode::LinuxProc),
            "macos_wifi" => Some(SourceMode::MacOSWifi),
            "udp_csi" => Some(SourceMode::UdpCsi),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SignalSample {
    pub bssid: String,
    pub ssid: String,
    pub channel: i32,
    pub freq_mhz: i32,
    pub wifi_gen: String,
    pub rssi: f64,
    pub noise: f64,
    pub link_quality: f64,
    pub csi: Vec<f64>,
    pub source_node: String,
}

impl SignalSample {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("bssid".into(), Json::Str(self.bssid.clone()));
        m.insert("ssid".into(), Json::Str(self.ssid.clone()));
        m.insert("channel".into(), Json::Num(self.channel as f64));
        m.insert("freq_mhz".into(), Json::Num(self.freq_mhz as f64));
        if !self.wifi_gen.is_empty() {
            m.insert("wifi_gen".into(), Json::Str(self.wifi_gen.clone()));
        }
        m.insert("rssi".into(), Json::Num(self.rssi));
        m.insert("noise".into(), Json::Num(self.noise));
        m.insert("link_quality".into(), Json::Num(self.link_quality));
        if !self.csi.is_empty() {
            m.insert(
                "csi".into(),
                Json::Arr(self.csi.iter().map(|&v| Json::Num(v)).collect()),
            );
        }
        m.insert("source_node".into(), Json::Str(self.source_node.clone()));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        let bssid = crate::capture::sanitize_untrusted_text(j.get_str("bssid")?, 64).to_lowercase();
        if bssid.is_empty() {
            return None;
        }
        let rssi = j.get_f64("rssi")?;
        if !rssi.is_finite() || rssi < -120.0 || rssi >= 0.0 {
            return None;
        }
        let csi = j
            .get("csi")
            .and_then(|v| v.as_arr())
            .map(|arr| {
                arr.iter()
                    .take(512)
                    .filter_map(|x| x.as_f64())
                    .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1_000_000.0)
                    .collect()
            })
            .unwrap_or_default();
        let raw_ch = j.get_i64("channel").unwrap_or(0);
        let channel = if (0..=300).contains(&raw_ch) {
            raw_ch as i32
        } else {
            0
        };
        let raw_freq = j.get_i64("freq_mhz").unwrap_or(0);
        let freq_mhz = if (0..=10_000).contains(&raw_freq) {
            raw_freq as i32
        } else {
            0
        };
        let mut noise = j.get_f64("noise").unwrap_or(-95.0);
        if !noise.is_finite() || noise == 0.0 || noise < -120.0 || noise > -10.0 {
            noise = -95.0;
        }
        let mut link_quality = j.get_f64("link_quality").unwrap_or(0.0);
        if !link_quality.is_finite() {
            link_quality = 0.0;
        } else {
            link_quality = link_quality.clamp(0.0, 1.0);
        }
        Some(Self {
            bssid,
            ssid: crate::capture::sanitize_untrusted_text(j.get_str("ssid").unwrap_or(""), 64),
            channel,
            freq_mhz,
            wifi_gen: crate::capture::normalize_wifi_gen(j.get_str("wifi_gen").unwrap_or("")),
            rssi,
            noise,
            link_quality,
            csi,
            source_node: crate::capture::sanitize_untrusted_text(
                j.get_str("source_node").unwrap_or(""),
                64,
            ),
        })
    }
}

#[derive(Debug, Clone)]
pub struct SignalFrame {
    pub timestamp_ms: i64,
    pub source_mode: SourceMode,
    pub interface: String,
    pub samples: Vec<SignalSample>,
}

impl SignalFrame {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("timestamp_ms".into(), Json::Num(self.timestamp_ms as f64));
        m.insert("timestamp".into(), Json::Str(format_rfc3339(self.timestamp_ms)));
        m.insert("source_mode".into(), Json::Str(self.source_mode.as_str().into()));
        m.insert("interface".into(), Json::Str(self.interface.clone()));
        m.insert(
            "samples".into(),
            Json::Arr(self.samples.iter().map(|s| s.to_json()).collect()),
        );
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        let samples = j
            .get("samples")?
            .as_arr()?
            .iter()
            .take(256)
            .filter_map(SignalSample::from_json)
            .collect();
        let mode = j
            .get_str("source_mode")
            .and_then(SourceMode::from_str)
            .unwrap_or(SourceMode::UdpCsi);
        let now = now_ms();
        let mut ts_ms = j
            .get_i64("timestamp_ms")
            .or_else(|| j.get_str("timestamp").and_then(parse_rfc3339_ms))
            .unwrap_or(now);
        if ts_ms <= 0 || ts_ms > now.saturating_add(60_000) {
            ts_ms = now;
        }
        let iface = crate::capture::sanitize_untrusted_text(
            j.get_str("interface").unwrap_or("replay"),
            32,
        );
        Some(Self {
            timestamp_ms: ts_ms,
            source_mode: mode,
            interface: if iface.is_empty() {
                "replay".to_string()
            } else {
                iface
            },
            samples,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub color: String,
}

impl Room {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("name".into(), Json::Str(self.name.clone()));
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        m.insert("w".into(), Json::Num(self.w));
        m.insert("h".into(), Json::Num(self.h));
        m.insert("color".into(), Json::Str(self.color.clone()));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        Some(Self {
            id: j.get_str("id").unwrap_or("rm").to_string(),
            name: j.get_str("name").unwrap_or("Room").to_string(),
            x: j.get_f64("x")?,
            y: j.get_f64("y")?,
            w: j.get_f64("w")?,
            h: j.get_f64("h")?,
            color: j.get_str("color").unwrap_or("#0ea5e9").to_string(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Wall {
    pub id: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub material: String,
    pub attenuation_db: f64,
}

impl Wall {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("x1".into(), Json::Num(self.x1));
        m.insert("y1".into(), Json::Num(self.y1));
        m.insert("x2".into(), Json::Num(self.x2));
        m.insert("y2".into(), Json::Num(self.y2));
        m.insert("material".into(), Json::Str(self.material.clone()));
        m.insert("attenuation_db".into(), Json::Num(self.attenuation_db));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        Some(Self {
            id: j.get_str("id").unwrap_or("w").to_string(),
            x1: j.get_f64("x1")?,
            y1: j.get_f64("y1")?,
            x2: j.get_f64("x2")?,
            y2: j.get_f64("y2")?,
            material: j.get_str("material").unwrap_or("drywall").to_string(),
            attenuation_db: j.get_f64("attenuation_db").unwrap_or(3.5),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Anchor {
    pub id: String,
    pub label: String,
    pub role: String,
    pub bssid: String,
    pub node_id: String,
    pub x: f64,
    pub y: f64,
    pub tx_power_1m: f64,
}

impl Anchor {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("label".into(), Json::Str(self.label.clone()));
        m.insert("role".into(), Json::Str(self.role.clone()));
        m.insert("bssid".into(), Json::Str(self.bssid.clone()));
        m.insert("node_id".into(), Json::Str(self.node_id.clone()));
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        m.insert("tx_power_1m".into(), Json::Num(self.tx_power_1m));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        Some(Self {
            id: j.get_str("id").unwrap_or("anc").to_string(),
            label: j.get_str("label").unwrap_or("Anchor").to_string(),
            role: j.get_str("role").unwrap_or("ap").to_string(),
            bssid: j.get_str("bssid").unwrap_or("").to_lowercase(),
            node_id: j.get_str("node_id").unwrap_or("").to_string(),
            x: j.get_f64("x")?,
            y: j.get_f64("y")?,
            tx_power_1m: j.get_f64("tx_power_1m").unwrap_or(0.0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Fingerprint {
    pub id: String,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub mean_rssi: f64,
    pub signals: BTreeMap<String, f64>,
    pub sample_size: usize,
    pub recorded_at_ms: i64,
}

impl Fingerprint {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        if !self.label.is_empty() {
            m.insert("label".into(), Json::Str(self.label.clone()));
        }
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        m.insert("mean_rssi".into(), Json::Num(self.mean_rssi));
        let mut sigs = Json::obj();
        for (k, v) in &self.signals {
            sigs.insert(k.clone(), Json::Num(*v));
        }
        m.insert("signals".into(), Json::Obj(sigs));
        m.insert("sample_size".into(), Json::Num(self.sample_size as f64));
        m.insert("recorded_at".into(), Json::Str(format_rfc3339(self.recorded_at_ms)));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        let mut signals = BTreeMap::new();
        if let Some(obj) = j.get("signals").and_then(|v| v.as_obj()) {
            for (k, v) in obj {
                if let Some(n) = v.as_f64() {
                    signals.insert(k.to_lowercase(), n);
                }
            }
        }
        Some(Self {
            id: j.get_str("id").unwrap_or("fp").to_string(),
            label: j.get_str("label").unwrap_or("").to_string(),
            x: j.get_f64("x")?,
            y: j.get_f64("y")?,
            mean_rssi: j.get_f64("mean_rssi").unwrap_or(-65.0),
            sample_size: j.get_i64("sample_size").unwrap_or(signals.len() as i64) as usize,
            signals,
            recorded_at_ms: now_ms(),
        })
    }
}

pub const DEFAULT_BROWSER_LLM_MODEL: &str = "Qwen2.5-3B-Instruct-q4f16_1-MLC";
pub const ALLOWED_BROWSER_LLM_MODELS: &[&str] = &[
    "Qwen2.5-3B-Instruct-q4f16_1-MLC",
    "Llama-3.2-3B-Instruct-q4f16_1-MLC",
    "Qwen2.5-1.5B-Instruct-q4f16_1-MLC",
];
pub const DEFAULT_LOCAL_LLM_ENDPOINT: &str = "http://127.0.0.1:1234";

pub fn is_allowed_browser_llm_model(m: &str) -> bool {
    ALLOWED_BROWSER_LLM_MODELS.contains(&m.trim())
}

#[derive(Debug, Clone)]
pub struct WallInferenceConfig {
    pub mode: String, // "edge" | "browser_llm" | "local_llm"
    pub browser_model: String,
    pub local_endpoint: String,
    pub local_model: String,
    pub auto_refine_sec: i32, // 0 = manual, or 15..=300
}

impl Default for WallInferenceConfig {
    fn default() -> Self {
        Self {
            mode: "edge".to_string(),
            browser_model: DEFAULT_BROWSER_LLM_MODEL.to_string(),
            local_endpoint: DEFAULT_LOCAL_LLM_ENDPOINT.to_string(),
            local_model: String::new(),
            auto_refine_sec: 0,
        }
    }
}

impl WallInferenceConfig {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("mode".into(), Json::Str(self.mode.clone()));
        m.insert("browser_model".into(), Json::Str(self.browser_model.clone()));
        m.insert("local_endpoint".into(), Json::Str(self.local_endpoint.clone()));
        m.insert("local_model".into(), Json::Str(self.local_model.clone()));
        m.insert("auto_refine_sec".into(), Json::Num(self.auto_refine_sec as f64));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Self {
        let d = Self::default();
        let mode = match j.get_str("mode").unwrap_or("edge") {
            "browser_llm" => "browser_llm".to_string(),
            "local_llm" => "local_llm".to_string(),
            _ => "edge".to_string(),
        };
        let browser_model = j
            .get_str("browser_model")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(d.browser_model);
        let local_endpoint = j
            .get_str("local_endpoint")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(d.local_endpoint);
        let local_model = j
            .get_str("local_model")
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let auto_refine_sec = match j.get_i64("auto_refine_sec").unwrap_or(0) {
            v if v <= 0 => 0,
            v => v.clamp(15, 300) as i32,
        };
        Self {
            mode,
            browser_model,
            local_endpoint,
            local_model,
            auto_refine_sec,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WallInferenceStatus {
    pub mode: String,
    pub active_source: String,
    pub browser_model: String,
    pub local_endpoint: String,
    pub local_model: String,
    pub auto_refine_sec: i32,
    pub llm_wall_count: usize,
    pub edge_wall_count: usize,
    pub last_refined_at_ms: i64,
    pub status_message: String,
}

impl WallInferenceStatus {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("mode".into(), Json::Str(self.mode.clone()));
        m.insert("active_source".into(), Json::Str(self.active_source.clone()));
        m.insert("browser_model".into(), Json::Str(self.browser_model.clone()));
        m.insert("local_endpoint".into(), Json::Str(self.local_endpoint.clone()));
        m.insert("local_model".into(), Json::Str(self.local_model.clone()));
        m.insert("auto_refine_sec".into(), Json::Num(self.auto_refine_sec as f64));
        m.insert("llm_wall_count".into(), Json::Num(self.llm_wall_count as f64));
        m.insert("edge_wall_count".into(), Json::Num(self.edge_wall_count as f64));
        let refined = if self.last_refined_at_ms > 0 {
            format_rfc3339(self.last_refined_at_ms)
        } else {
            String::new()
        };
        m.insert("last_refined_at".into(), Json::Str(refined));
        m.insert("status_message".into(), Json::Str(self.status_message.clone()));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct ProposedWall {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub kind: String,
    pub material: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct CalibrationConfig {
    pub path_loss_exponent: f64,
    pub default_tx_power_1m: f64,
    pub motion_threshold: f64,
    pub baseline_alpha: f64,
    pub grid_resolution_m: f64,
    pub trail_retention_min: i32,
    pub wall_inference: WallInferenceConfig,
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        Self {
            path_loss_exponent: 2.65,
            default_tx_power_1m: -38.0,
            motion_threshold: 0.26,
            baseline_alpha: 0.008,
            grid_resolution_m: 0.4,
            trail_retention_min: 10,
            wall_inference: WallInferenceConfig::default(),
        }
    }
}

impl CalibrationConfig {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("path_loss_exponent".into(), Json::Num(self.path_loss_exponent));
        m.insert("default_tx_power_1m".into(), Json::Num(self.default_tx_power_1m));
        m.insert("motion_threshold".into(), Json::Num(self.motion_threshold));
        m.insert("baseline_alpha".into(), Json::Num(self.baseline_alpha));
        m.insert("grid_resolution_m".into(), Json::Num(self.grid_resolution_m));
        m.insert(
            "trail_retention_min".into(),
            Json::Num(self.trail_retention_min.clamp(1, 60) as f64),
        );
        m.insert("wall_inference".into(), self.wall_inference.to_json());
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Self {
        let d = Self::default();
        let wall_inference = j
            .get("wall_inference")
            .map(WallInferenceConfig::from_json)
            .unwrap_or_default();
        Self {
            path_loss_exponent: j.get_f64("path_loss_exponent").filter(|&v| v > 0.0).unwrap_or(d.path_loss_exponent),
            default_tx_power_1m: j.get_f64("default_tx_power_1m").filter(|&v| v != 0.0).unwrap_or(d.default_tx_power_1m),
            motion_threshold: j.get_f64("motion_threshold").filter(|&v| v > 0.0).unwrap_or(d.motion_threshold),
            baseline_alpha: j.get_f64("baseline_alpha").filter(|&v| v > 0.0).unwrap_or(d.baseline_alpha),
            grid_resolution_m: j.get_f64("grid_resolution_m").filter(|&v| v >= 0.2).unwrap_or(d.grid_resolution_m),
            trail_retention_min: j
                .get_i64("trail_retention_min")
                .filter(|&v| v >= 1)
                .map(|v| v.clamp(1, 60) as i32)
                .unwrap_or(d.trail_retention_min),
            wall_inference,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Floorplan {
    pub name: String,
    pub width_m: f64,
    pub height_m: f64,
    pub rooms: Vec<Room>,
    pub walls: Vec<Wall>,
    pub anchors: Vec<Anchor>,
    pub fingerprints: Vec<Fingerprint>,
    pub calibration: CalibrationConfig,
    pub updated_at_ms: i64,
}

impl Floorplan {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("name".into(), Json::Str(self.name.clone()));
        m.insert("width_m".into(), Json::Num(self.width_m));
        m.insert("height_m".into(), Json::Num(self.height_m));
        m.insert("rooms".into(), Json::Arr(self.rooms.iter().map(|r| r.to_json()).collect()));
        m.insert("walls".into(), Json::Arr(self.walls.iter().map(|w| w.to_json()).collect()));
        m.insert("anchors".into(), Json::Arr(self.anchors.iter().map(|a| a.to_json()).collect()));
        m.insert(
            "fingerprints".into(),
            Json::Arr(self.fingerprints.iter().map(|f| f.to_json()).collect()),
        );
        m.insert("calibration".into(), self.calibration.to_json());
        m.insert("updated_at".into(), Json::Str(format_rfc3339(self.updated_at_ms)));
        Json::Obj(m)
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        if !matches!(j, Json::Obj(_)) {
            return None;
        }
        let width_m = j.get_f64("width_m").filter(|&v| v > 0.0).unwrap_or(14.0);
        let height_m = j.get_f64("height_m").filter(|&v| v > 0.0).unwrap_or(10.0);
        let rooms = j
            .get("rooms")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(Room::from_json).collect())
            .unwrap_or_default();
        let walls = j
            .get("walls")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(Wall::from_json).collect())
            .unwrap_or_default();
        let anchors = j
            .get("anchors")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(Anchor::from_json).collect())
            .unwrap_or_default();
        let fingerprints = j
            .get("fingerprints")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(Fingerprint::from_json).collect())
            .unwrap_or_default();
        let calibration = j
            .get("calibration")
            .map(CalibrationConfig::from_json)
            .unwrap_or_default();
        Some(Self {
            name: j.get_str("name").unwrap_or("Floorplan").to_string(),
            width_m,
            height_m,
            rooms,
            walls,
            anchors,
            fingerprints,
            calibration,
            updated_at_ms: now_ms(),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
    pub ts_ms: i64,
}

impl Point2D {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        if self.ts_ms > 0 {
            m.insert("ts".into(), Json::Num(self.ts_ms as f64));
        }
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct TrackedSignal {
    pub key: String,
    pub source_node: String,
    pub bssid: String,
    pub ssid: String,
    pub channel: i32,
    pub freq_mhz: i32,
    pub wifi_gen: String,
    pub raw_rssi: f64,
    pub filtered_rssi: f64,
    pub baseline_rssi: f64,
    pub delta_db: f64,
    pub std_dev: f64,
    pub csi_energy: f64,
    pub motion_score: f64,
    pub est_distance_m: f64,
    pub anchor_id: String,
    pub last_seen_ms: i64,
}

impl TrackedSignal {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("key".into(), Json::Str(self.key.clone()));
        m.insert("source_node".into(), Json::Str(self.source_node.clone()));
        m.insert("bssid".into(), Json::Str(self.bssid.clone()));
        m.insert("ssid".into(), Json::Str(self.ssid.clone()));
        m.insert("channel".into(), Json::Num(self.channel as f64));
        m.insert("freq_mhz".into(), Json::Num(self.freq_mhz as f64));
        if !self.wifi_gen.is_empty() {
            m.insert("wifi_gen".into(), Json::Str(self.wifi_gen.clone()));
        }
        m.insert("raw_rssi".into(), Json::Num(self.raw_rssi));
        m.insert("filtered_rssi".into(), Json::Num(self.filtered_rssi));
        m.insert("baseline_rssi".into(), Json::Num(self.baseline_rssi));
        m.insert("delta_db".into(), Json::Num(self.delta_db));
        m.insert("std_dev".into(), Json::Num(self.std_dev));
        m.insert("csi_energy".into(), Json::Num(self.csi_energy));
        m.insert("motion_score".into(), Json::Num(self.motion_score));
        m.insert("est_distance_m".into(), Json::Num(self.est_distance_m));
        if !self.anchor_id.is_empty() {
            m.insert("anchor_id".into(), Json::Str(self.anchor_id.clone()));
        }
        m.insert("last_seen".into(), Json::Str(format_rfc3339(self.last_seen_ms)));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct LinkState {
    pub key: String,
    pub from_id: String,
    pub to_id: String,
    pub kind: String, // "sensing" or "backhaul"
    pub x1: f64,
    pub y1: f64,
    pub z1: f64,
    pub x2: f64,
    pub y2: f64,
    pub z2: f64,
    pub motion_score: f64,
    pub delta_db: f64,
    pub rssi: f64,
}

impl LinkState {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("key".into(), Json::Str(self.key.clone()));
        m.insert("from_id".into(), Json::Str(self.from_id.clone()));
        m.insert("to_id".into(), Json::Str(self.to_id.clone()));
        m.insert("kind".into(), Json::Str(self.kind.clone()));
        m.insert("x1".into(), Json::Num(self.x1));
        m.insert("y1".into(), Json::Num(self.y1));
        m.insert("z1".into(), Json::Num(self.z1));
        m.insert("x2".into(), Json::Num(self.x2));
        m.insert("y2".into(), Json::Num(self.y2));
        m.insert("z2".into(), Json::Num(self.z2));
        m.insert("motion_score".into(), Json::Num(self.motion_score));
        m.insert("delta_db".into(), Json::Num(self.delta_db));
        m.insert("rssi".into(), Json::Num(self.rssi));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct MeshNode {
    pub id: String,
    pub bssid: String,
    pub ssid: String,
    pub is_primary: bool,
    pub layer: String, // "above" | "room" | "below"
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub rssi: f64,
    pub delta_db: f64,
    pub motion_score: f64,
    pub est_distance_m: f64,
    pub channel: i32,
    pub band: String,
    pub wifi_gen: String,
    pub confidence: f64,
}

impl MeshNode {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("bssid".into(), Json::Str(self.bssid.clone()));
        m.insert("ssid".into(), Json::Str(self.ssid.clone()));
        m.insert("is_primary".into(), Json::Bool(self.is_primary));
        m.insert("layer".into(), Json::Str(self.layer.clone()));
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        m.insert("z".into(), Json::Num(self.z));
        m.insert("rssi".into(), Json::Num(self.rssi));
        m.insert("delta_db".into(), Json::Num(self.delta_db));
        m.insert("motion_score".into(), Json::Num(self.motion_score));
        m.insert("est_distance_m".into(), Json::Num(self.est_distance_m));
        m.insert("channel".into(), Json::Num(self.channel as f64));
        m.insert("band".into(), Json::Str(self.band.clone()));
        if !self.wifi_gen.is_empty() {
            m.insert("wifi_gen".into(), Json::Str(self.wifi_gen.clone()));
        }
        m.insert("confidence".into(), Json::Num(self.confidence));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct LayerSummary {
    pub layer: String,
    pub label: String,
    pub elevation_m: f64,
    pub node_count: usize,
    pub mean_rssi: f64,
    pub motion_level: f64,
    pub state: String,
}

impl LayerSummary {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("layer".into(), Json::Str(self.layer.clone()));
        m.insert("label".into(), Json::Str(self.label.clone()));
        m.insert("elevation_m".into(), Json::Num(self.elevation_m));
        m.insert("node_count".into(), Json::Num(self.node_count as f64));
        m.insert("mean_rssi".into(), Json::Num(self.mean_rssi));
        m.insert("motion_level".into(), Json::Num(self.motion_level));
        m.insert("state".into(), Json::Str(self.state.clone()));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct DensePoseProfile {
    pub signature_id: String,
    pub mode: String,    // "csi_densepose" | "rssi_gait_profile"
    pub posture: String, // "standing" | "walking" | "running" | "crouching" | "stationary"
    pub reid_confidence: f64,
    pub reid_matches: u32,
    pub height_est_m: f64,
    pub gait_hz: f64,
    pub body_parts: [f64; 6], // [head, torso, left_arm, right_arm, left_leg, right_leg]
    pub embedding: Vec<f64>,  // 12-D L2-normalized RF DensePose Re-ID vector
}

impl DensePoseProfile {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("signature_id".into(), Json::Str(self.signature_id.clone()));
        m.insert("mode".into(), Json::Str(self.mode.clone()));
        m.insert("posture".into(), Json::Str(self.posture.clone()));
        m.insert("reid_confidence".into(), Json::Num(self.reid_confidence));
        m.insert("reid_matches".into(), Json::Num(self.reid_matches as f64));
        m.insert("height_est_m".into(), Json::Num(self.height_est_m));
        m.insert("gait_hz".into(), Json::Num(self.gait_hz));
        m.insert(
            "body_parts".into(),
            Json::Arr(self.body_parts.iter().map(|&v| Json::Num(v)).collect()),
        );
        m.insert(
            "embedding".into(),
            Json::Arr(self.embedding.iter().map(|&v| Json::Num(v)).collect()),
        );
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct TrackedTarget {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub layer: String,
    pub vx: f64,
    pub vy: f64,
    pub speed_mps: f64,
    pub confidence: f64,
    pub room_id: String,
    pub room_name: String,
    pub method: String,
    pub trail: Vec<Point2D>,
    pub densepose: Option<DensePoseProfile>,
}

impl TrackedTarget {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("label".into(), Json::Str(self.label.clone()));
        m.insert("active".into(), Json::Bool(self.active));
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        m.insert("z".into(), Json::Num(self.z));
        m.insert("layer".into(), Json::Str(self.layer.clone()));
        m.insert("vx".into(), Json::Num(self.vx));
        m.insert("vy".into(), Json::Num(self.vy));
        m.insert("speed_mps".into(), Json::Num(self.speed_mps));
        m.insert("confidence".into(), Json::Num(self.confidence));
        if !self.room_id.is_empty() {
            m.insert("room_id".into(), Json::Str(self.room_id.clone()));
        }
        if !self.room_name.is_empty() {
            m.insert("room_name".into(), Json::Str(self.room_name.clone()));
        }
        m.insert("method".into(), Json::Str(self.method.clone()));
        m.insert("trail".into(), Json::Arr(self.trail.iter().map(|p| p.to_json()).collect()));
        if let Some(dp) = &self.densepose {
            m.insert("densepose".into(), dp.to_json());
        }
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct RoomStatus {
    pub room_id: String,
    pub room_name: String,
    pub motion_level: f64,
    pub state: String,
    pub occupied: bool,
    pub target_count: usize,
    pub mean_signal_dbm: f64,
    pub last_motion_ms: i64,
}

impl RoomStatus {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("room_id".into(), Json::Str(self.room_id.clone()));
        m.insert("room_name".into(), Json::Str(self.room_name.clone()));
        m.insert("motion_level".into(), Json::Num(self.motion_level));
        m.insert("state".into(), Json::Str(self.state.clone()));
        m.insert("occupied".into(), Json::Bool(self.occupied));
        m.insert("target_count".into(), Json::Num(self.target_count as f64));
        m.insert("mean_signal_dbm".into(), Json::Num(self.mean_signal_dbm));
        if self.last_motion_ms > 0 {
            m.insert("last_motion_at".into(), Json::Str(format_rfc3339(self.last_motion_ms)));
        }
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct MotionEvent {
    pub id: String,
    pub timestamp_ms: i64,
    pub severity: String,
    pub room_name: String,
    pub message: String,
    pub energy: f64,
}

impl MotionEvent {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("timestamp".into(), Json::Str(format_rfc3339(self.timestamp_ms)));
        m.insert("severity".into(), Json::Str(self.severity.clone()));
        m.insert("room_name".into(), Json::Str(self.room_name.clone()));
        m.insert("message".into(), Json::Str(self.message.clone()));
        m.insert("energy".into(), Json::Num(self.energy));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct HeatmapGrid {
    pub cols: usize,
    pub rows: usize,
    pub min: f64,
    pub max: f64,
    pub values: Vec<f64>,
}

impl HeatmapGrid {
    pub fn new(cols: usize, rows: usize, min: f64, max: f64) -> Self {
        Self {
            cols,
            rows,
            min,
            max,
            values: vec![0.0; cols * rows],
        }
    }

    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("cols".into(), Json::Num(self.cols as f64));
        m.insert("rows".into(), Json::Num(self.rows as f64));
        m.insert("min".into(), Json::Num(self.min));
        m.insert("max".into(), Json::Num(self.max));
        m.insert(
            "values".into(),
            Json::Arr(self.values.iter().map(|&v| Json::Num(v)).collect()),
        );
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct HistoryPoint {
    pub ts: i64,
    pub motion: f64,
    pub rssi: f64,
    pub csi: f64,
}

impl HistoryPoint {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("ts".into(), Json::Num(self.ts as f64));
        m.insert("motion".into(), Json::Num(self.motion));
        m.insert("rssi".into(), Json::Num(self.rssi));
        m.insert("csi".into(), Json::Num(self.csi));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct SimPerson {
    pub id: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
}

impl SimPerson {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("name".into(), Json::Str(self.name.clone()));
        m.insert("x".into(), Json::Num(self.x));
        m.insert("y".into(), Json::Num(self.y));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct SimulatorState {
    pub active: bool,
    pub paused: bool,
    pub auto_walk: bool,
    pub speed_scale: f64,
    pub person_count: usize,
    pub people: Vec<SimPerson>,
}

impl SimulatorState {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("active".into(), Json::Bool(self.active));
        m.insert("paused".into(), Json::Bool(self.paused));
        m.insert("auto_walk".into(), Json::Bool(self.auto_walk));
        m.insert("speed_scale".into(), Json::Num(self.speed_scale));
        m.insert("person_count".into(), Json::Num(self.person_count as f64));
        if !self.people.is_empty() {
            m.insert(
                "people".into(),
                Json::Arr(self.people.iter().map(|p| p.to_json()).collect()),
            );
        }
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct CaptureStatus {
    pub backend: String,
    pub mode: SourceMode,
    pub interface: String,
    pub udp_addr: String,
    pub healthy: bool,
    pub status_message: String,
    pub sample_rate_hz: f64,
    pub frames_received: u64,
    pub available_ifaces: Vec<String>,
    pub os: String,
    pub connected_ssid: String,
    pub known_ssids: Vec<String>,
    pub ssid_redacted: bool,
    pub recording: bool,
    pub recording_name: String,
    pub replaying: bool,
    pub calibrating: bool,
    pub calibrate_pct: i32,
}

impl CaptureStatus {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("backend".into(), Json::Str(self.backend.clone()));
        m.insert("mode".into(), Json::Str(self.mode.as_str().into()));
        m.insert("interface".into(), Json::Str(self.interface.clone()));
        m.insert("udp_addr".into(), Json::Str(self.udp_addr.clone()));
        m.insert("healthy".into(), Json::Bool(self.healthy));
        m.insert("status_message".into(), Json::Str(self.status_message.clone()));
        m.insert("sample_rate_hz".into(), Json::Num(self.sample_rate_hz));
        m.insert("frames_received".into(), Json::Num(self.frames_received as f64));
        m.insert(
            "available_ifaces".into(),
            Json::Arr(self.available_ifaces.iter().map(|s| Json::Str(s.clone())).collect()),
        );
        m.insert("os".into(), Json::Str(self.os.clone()));
        if !self.connected_ssid.is_empty() {
            m.insert("connected_ssid".into(), Json::Str(self.connected_ssid.clone()));
        }
        if !self.known_ssids.is_empty() {
            m.insert(
                "known_ssids".into(),
                Json::Arr(self.known_ssids.iter().map(|s| Json::Str(s.clone())).collect()),
            );
        }
        m.insert("ssid_redacted".into(), Json::Bool(self.ssid_redacted));
        m.insert("recording".into(), Json::Bool(self.recording));
        if !self.recording_name.is_empty() {
            m.insert("recording_name".into(), Json::Str(self.recording_name.clone()));
        }
        m.insert("replaying".into(), Json::Bool(self.replaying));
        m.insert("calibrating".into(), Json::Bool(self.calibrating));
        m.insert("calibrate_pct".into(), Json::Num(self.calibrate_pct as f64));
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct InferredWall {
    pub id: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub confidence: f64,
    pub kind: String,     // "boundary" | "partition" | "attenuation"
    pub samples: usize,
    pub source: String,   // "edge" | "browser_llm" | "local_llm"
    pub material: String, // "" | "drywall" | "wood" | "glass" | "concrete"
}

impl InferredWall {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("id".into(), Json::Str(self.id.clone()));
        m.insert("x1".into(), Json::Num(self.x1));
        m.insert("y1".into(), Json::Num(self.y1));
        m.insert("x2".into(), Json::Num(self.x2));
        m.insert("y2".into(), Json::Num(self.y2));
        m.insert("confidence".into(), Json::Num(self.confidence));
        m.insert("kind".into(), Json::Str(self.kind.clone()));
        m.insert("samples".into(), Json::Num(self.samples as f64));
        if !self.source.is_empty() {
            m.insert("source".into(), Json::Str(self.source.clone()));
        }
        if !self.material.is_empty() {
            m.insert("material".into(), Json::Str(self.material.clone()));
        }
        Json::Obj(m)
    }
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub timestamp_ms: i64,
    pub capture: CaptureStatus,
    pub simulator: SimulatorState,
    pub motion_index: f64,
    pub motion_state: String,
    pub auto_mesh: bool,
    pub max_mesh_nodes: usize,
    pub trail_retention_min: i32,
    pub wall_inference: WallInferenceStatus,
    pub signals: Vec<TrackedSignal>,
    pub mesh_nodes: Vec<MeshNode>,
    pub layers: Vec<LayerSummary>,
    pub links: Vec<LinkState>,
    pub targets: Vec<TrackedTarget>,
    pub rooms: Vec<RoomStatus>,
    pub inferred_walls: Vec<InferredWall>,
    pub motion_grid: HeatmapGrid,
    pub coverage_grid: HeatmapGrid,
    pub obstruction_grid: HeatmapGrid,
    pub above_grid: HeatmapGrid,
    pub below_grid: HeatmapGrid,
    pub csi_spectrum: Vec<f64>,
    pub history: Vec<HistoryPoint>,
    pub events: Vec<MotionEvent>,
    pub fingerprint_count: usize,
}

impl TelemetrySnapshot {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("timestamp".into(), Json::Str(format_rfc3339(self.timestamp_ms)));
        m.insert("capture".into(), self.capture.to_json());
        m.insert("simulator".into(), self.simulator.to_json());
        m.insert("motion_index".into(), Json::Num(self.motion_index));
        m.insert("motion_state".into(), Json::Str(self.motion_state.clone()));
        m.insert("auto_mesh".into(), Json::Bool(self.auto_mesh));
        m.insert("max_mesh_nodes".into(), Json::Num(self.max_mesh_nodes as f64));
        m.insert(
            "trail_retention_min".into(),
            Json::Num(self.trail_retention_min.clamp(1, 60) as f64),
        );
        m.insert("wall_inference".into(), self.wall_inference.to_json());
        m.insert("signals".into(), Json::Arr(self.signals.iter().map(|s| s.to_json()).collect()));
        m.insert("mesh_nodes".into(), Json::Arr(self.mesh_nodes.iter().map(|n| n.to_json()).collect()));
        m.insert("layers".into(), Json::Arr(self.layers.iter().map(|l| l.to_json()).collect()));
        m.insert("links".into(), Json::Arr(self.links.iter().map(|l| l.to_json()).collect()));
        m.insert("targets".into(), Json::Arr(self.targets.iter().map(|t| t.to_json()).collect()));
        m.insert("rooms".into(), Json::Arr(self.rooms.iter().map(|r| r.to_json()).collect()));
        m.insert(
            "inferred_walls".into(),
            Json::Arr(self.inferred_walls.iter().map(|w| w.to_json()).collect()),
        );
        m.insert("motion_grid".into(), self.motion_grid.to_json());
        m.insert("coverage_grid".into(), self.coverage_grid.to_json());
        m.insert("obstruction_grid".into(), self.obstruction_grid.to_json());
        m.insert("above_grid".into(), self.above_grid.to_json());
        m.insert("below_grid".into(), self.below_grid.to_json());
        m.insert(
            "csi_spectrum".into(),
            Json::Arr(self.csi_spectrum.iter().map(|&v| Json::Num(v)).collect()),
        );
        m.insert("history".into(), Json::Arr(self.history.iter().map(|h| h.to_json()).collect()));
        m.insert("events".into(), Json::Arr(self.events.iter().map(|e| e.to_json()).collect()));
        m.insert("fingerprint_count".into(), Json::Num(self.fingerprint_count as f64));
        Json::Obj(m)
    }
}
