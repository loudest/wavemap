use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, RwLock};
#[cfg(target_os = "macos")]
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::time::Instant;

#[cfg(target_os = "macos")]
const MACOS_IFACE_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_REDACTED_SLOTS_PER_BUCKET: usize = 64;
const MAX_REDACTED_TOTAL_SLOTS: usize = 512;
const MAX_REDACTED_PAIRS: usize = 4096;

#[cfg(target_os = "macos")]
static MACOS_IFACE_CACHE: OnceLock<Mutex<Option<(Instant, Vec<String>)>>> = OnceLock::new();

#[cfg(any(target_os = "macos", test))]
use crate::capture::is_valid_interface_name;
use crate::capture::{SourceHealth, sanitize_untrusted_text};
use crate::json;
#[cfg(target_os = "macos")]
use crate::model::SourceMode;
use crate::model::{SignalFrame, SignalSample, now_ms};
use crate::rfmath::rssi_to_quality;

/// Converts Wi-Fi channel number and band hint ("2.4GHz", "5GHz", "6GHz") to MHz.
pub fn channel_to_freq_mhz(ch: i32, band_hint: &str) -> i32 {
    if ch <= 0 {
        return 0;
    }
    if band_hint.contains("6GHz") || band_hint == "6g" {
        return if ch == 2 { 5935 } else { 5950 + ch * 5 };
    }
    if band_hint.contains("5GHz") || band_hint == "5g" || ch > 14 {
        return 5000 + ch * 5;
    }
    if ch == 14 {
        2484
    } else {
        2407 + ch * 5
    }
}

fn band_short_tag(band: &str) -> &'static str {
    if band.contains("6GHz") {
        "6g"
    } else if band.contains("5GHz") {
        "5g"
    } else {
        "2g"
    }
}

pub fn parse_phy_mode_str(raw: &str, band: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.is_empty() || low == "none" {
        return String::new();
    }
    // Check token boundaries or slash-delimited IEEE 802.11 PHY lists (e.g. "802.11a/b/g/n/ac/ax/be/bn").
    let has_tok = |tok: &str| {
        low.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| part == tok || part.ends_with(&format!("11{tok}")))
    };
    let has_80211 = low.contains("802.11") || low.contains("11");
    let is_24g = band.contains("2.4") || band.contains("2GHz");
    let is_5g = band.contains("5GHz") || band.contains("5g");
    let is_6g = band.contains("6GHz") || band.contains("6g");

    if has_tok("bn") || has_tok("uhr") || low.contains("wi-fi 8") || low.contains("wifi 8") {
        "Wi-Fi 8".to_string()
    } else if has_tok("be") || has_tok("eht") || low.contains("wi-fi 7") || low.contains("wifi 7") {
        "Wi-Fi 7".to_string()
    } else if has_tok("ax") || low.contains("wi-fi 6") || low.contains("wifi 6") {
        if is_6g {
            "Wi-Fi 6E".to_string()
        } else {
            "Wi-Fi 6".to_string()
        }
    } else if has_tok("ac") || low.contains("wi-fi 5") || low.contains("wifi 5") {
        // IEEE 802.11ac (Wi-Fi 5) is strictly 5 GHz; 2.4 GHz vendor VHT/TurboQAM APs are Wi-Fi 4.
        if is_24g {
            "Wi-Fi 4".to_string()
        } else {
            "Wi-Fi 5".to_string()
        }
    } else if (has_80211 && has_tok("n")) || low.contains("wi-fi 4") || low.contains("wifi 4") {
        "Wi-Fi 4".to_string()
    } else if low.contains("wi-fi 3") || low.contains("wifi 3") {
        "Wi-Fi 3".to_string()
    } else if low.contains("wi-fi 2") || low.contains("wifi 2") {
        "Wi-Fi 2".to_string()
    } else if low.contains("wi-fi 1") || low.contains("wifi 1") {
        "Wi-Fi 1".to_string()
    } else if has_80211 {
        if is_5g {
            if has_tok("a") || has_tok("g") {
                "Wi-Fi 2".to_string()
            } else {
                String::new()
            }
        } else if has_tok("g") {
            "Wi-Fi 3".to_string()
        } else if !is_24g && has_tok("a") {
            "Wi-Fi 2".to_string()
        } else if has_tok("b") {
            "Wi-Fi 1".to_string()
        } else if has_tok("a") {
            "Wi-Fi 2".to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    }
}

/// Reads the user's preferred/saved Wi-Fi SSIDs on MacOS via `networksetup -listpreferredwirelessnetworks`.
/// Ordered most-recently-joined first by MacOS.
#[cfg(target_os = "macos")]
pub fn list_macos_preferred_ssids(iface: &str) -> Vec<String> {
    let resolved = if iface.is_empty() || iface.eq_ignore_ascii_case("auto") {
        match detect_macos_wireless_interfaces().into_iter().next() {
            Some(d) => d,
            None => return Vec::new(),
        }
    } else if is_valid_interface_name(iface) {
        iface.to_string()
    } else {
        return Vec::new();
    };
    let Ok(out) = crate::capture::run_command_with_timeout(
        "/usr/sbin/networksetup",
        &["-listpreferredwirelessnetworks", &resolved],
        Duration::from_secs(5),
    ) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_preferred_ssids(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(any(target_os = "macos", test))]
pub fn parse_preferred_ssids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if idx == 0 && line.to_ascii_lowercase().contains("preferred networks") {
            continue;
        }
        let name = sanitize_untrusted_text(line, 64);
        if name.is_empty()
            || is_redacted(&name)
            || name.starts_with("AuthorizationCreate")
            || name.starts_with("Error:")
        {
            continue;
        }
        if !out.iter().any(|x| x == &name) {
            out.push(name);
        }
    }
    out
}

/// Checks `networksetup -getairportnetwork` and `ipconfig getsummary` for an unredacted active SSID.
#[cfg(target_os = "macos")]
pub fn detect_macos_active_ssid(iface: &str) -> Option<String> {
    let resolved = if iface.is_empty() || iface.eq_ignore_ascii_case("auto") {
        detect_macos_wireless_interfaces().into_iter().next()?
    } else if is_valid_interface_name(iface) {
        iface.to_string()
    } else {
        return None;
    };
    if let Ok(out) = crate::capture::run_command_with_timeout(
        "/usr/sbin/networksetup",
        &["-getairportnetwork", &resolved],
        Duration::from_secs(5),
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some((_, rhs)) = text.split_once("Current Wi-Fi Network:") {
                let s = sanitize_untrusted_text(rhs, 64);
                if !s.is_empty() && !is_redacted(&s) {
                    return Some(s);
                }
            }
        }
    }
    if let Ok(out) = crate::capture::run_command_with_timeout(
        "/usr/sbin/ipconfig",
        &["getsummary", &resolved],
        Duration::from_secs(5),
    ) {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("SSID :") {
                    let s = sanitize_untrusted_text(rest, 64);
                    if !s.is_empty() && !is_redacted(&s) {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacHardwarePort {
    pub port_name: String,
    pub device: String,
    pub is_wifi: bool,
}

#[cfg(any(target_os = "macos", test))]
fn has_ascii_word(lower: &str, word: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == word)
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_wifi_port(port_name: &str, device: &str) -> bool {
    let dev = device.trim().to_ascii_lowercase();
    if dev.is_empty()
        || dev.starts_with("awdl")
        || dev.starts_with("llw")
        || dev.starts_with("bridge")
        || dev.starts_with("utun")
        || dev.starts_with("lo")
        || dev.starts_with("anpi")
        || dev.starts_with("ap")
    {
        return false;
    }
    let low = port_name.to_ascii_lowercase();
    let looks_wifi = low.contains("wi-fi")
        || low.contains("wifi")
        || low.contains("airport")
        || low.contains("802.11")
        || low.contains("wireless lan")
        || has_ascii_word(&low, "wlan");
    let looks_wired_or_virtual = low.contains("ethernet")
        || (has_ascii_word(&low, "lan") && !low.contains("wireless lan"))
        || low.contains("thunderbolt")
        || low.contains("bridge")
        || low.contains("bluetooth")
        || low.contains("firewire")
        || low.contains("modem")
        || has_ascii_word(&low, "vpn");
    looks_wifi && !looks_wired_or_virtual
}

/// Parses `networksetup -listallhardwareports` into structured ports distinguishing Wi-Fi from Ethernet.
#[cfg(any(target_os = "macos", test))]
pub fn parse_macos_hardware_ports(raw: &str) -> Vec<MacHardwarePort> {
    let mut ports = Vec::new();
    let mut cur_port: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("Hardware Port:") {
            cur_port = Some(name.trim().to_string());
        } else if let Some(dev) = trimmed.strip_prefix("Device:") {
            let device = dev.trim().to_string();
            if let Some(port_name) = cur_port.take() {
                if !device.is_empty() {
                    let is_wifi = is_macos_wifi_port(&port_name, &device);
                    ports.push(MacHardwarePort {
                        port_name,
                        device,
                        is_wifi,
                    });
                }
            }
        }
    }
    ports
}

#[cfg(any(target_os = "macos", test))]
fn collect_macos_wifi_ifaces(corewlan_ifaces: &[String], ports: &[MacHardwarePort]) -> Vec<String> {
    let mut out = Vec::new();
    for dev in corewlan_ifaces {
        let d = dev.trim();
        if !is_valid_interface_name(d) || d.starts_with("awdl") || d.starts_with("llw") {
            continue;
        }
        // If networksetup explicitly classifies this device as non-Wi-Fi (e.g. Ethernet), skip it.
        if ports.iter().any(|p| p.device == d && !p.is_wifi) {
            continue;
        }
        if !out.iter().any(|x| x == d) {
            out.push(d.to_string());
        }
    }
    for p in ports {
        if p.is_wifi && is_valid_interface_name(&p.device) && !out.iter().any(|x| x == &p.device) {
            out.push(p.device.clone());
        }
    }
    out
}

/// Pure testable validator ensuring a MacOS capture interface is Wi-Fi and NOT Ethernet.
#[cfg(any(target_os = "macos", test))]
pub fn validate_macos_wifi_interface_with(
    requested: &str,
    corewlan_ifaces: &[String],
    ports: &[MacHardwarePort],
) -> Result<String, String> {
    let req = requested.trim();
    let wifi_ifaces = collect_macos_wifi_ifaces(corewlan_ifaces, ports);
    let avail_hint = if wifi_ifaces.is_empty() {
        "none detected".to_string()
    } else {
        wifi_ifaces.join(", ")
    };

    if req.is_empty() || req.eq_ignore_ascii_case("auto") {
        if let Some(first) = wifi_ifaces.into_iter().next() {
            return Ok(first);
        }
        return Err(
            "no Wi-Fi interface detected on MacOS (Ethernet interfaces are not supported for Wi-Fi scanning)"
                .to_string(),
        );
    }

    if !is_valid_interface_name(req) {
        return Err("invalid Wi-Fi interface name".to_string());
    }

    if wifi_ifaces.iter().any(|w| w == req) {
        return Ok(req.to_string());
    }

    if let Some(port) = ports.iter().find(|p| p.device == req) {
        return Err(format!(
            "interface '{req}' is not Wi-Fi ({}); select a Wi-Fi interface instead (detected Wi-Fi: {avail_hint})",
            port.port_name
        ));
    }

    Err(format!(
        "interface '{req}' is not a MacOS Wi-Fi interface (detected Wi-Fi: {avail_hint})"
    ))
}

#[cfg(target_os = "macos")]
fn list_macos_hardware_ports() -> Vec<MacHardwarePort> {
    let Ok(out) = crate::capture::run_command_with_timeout(
        "/usr/sbin/networksetup",
        &["-listallhardwareports"],
        Duration::from_secs(5),
    ) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_macos_hardware_ports(&String::from_utf8_lossy(&out.stdout))
}

/// Discovers verified MacOS Wi-Fi interface names (excluding Ethernet/Thunderbolt/bridges).
/// Results are cached for 15 seconds so high-rate telemetry ticks do not repeatedly fork `networksetup`.
pub fn detect_macos_wireless_interfaces() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let cache = MACOS_IFACE_CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((at, ref ifaces)) = *guard {
                if at.elapsed() < MACOS_IFACE_CACHE_TTL {
                    return ifaces.clone();
                }
            }
        }
        let cw = corewlan::list_interfaces();
        let ports = list_macos_hardware_ports();
        let ifaces = collect_macos_wifi_ifaces(&cw, &ports);
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), ifaces.clone()));
        }
        return ifaces;
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Validates that the requested (or auto-selected) MacOS interface is a real Wi-Fi interface,
/// never Ethernet or a non-wireless adapter.
pub fn validate_macos_wifi_interface(requested: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let cw = corewlan::list_interfaces();
        let ports = list_macos_hardware_ports();
        return validate_macos_wifi_interface_with(requested, &cw, &ports);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = requested;
        Err(format!(
            "macos_wifi requires MacOS (current OS: {})",
            std::env::consts::OS
        ))
    }
}

/// Parses `system_profiler SPAirPortDataType -json` output into SignalSample records.
/// Handles macOS 14+/27+ privacy redaction (`<redacted>`) by assigning deterministic
/// channel/band/width/security keys so every nearby AP is uniquely tracked.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_system_profiler_json(
    raw: &str,
    filter_iface: &str,
    source_node: &str,
) -> (String, Vec<SignalSample>) {
    let mut matcher = RedactedApMatcher::new();
    parse_system_profiler_json_with_matcher(raw, filter_iface, source_node, &mut matcher, None, now_ms())
}

pub fn parse_system_profiler_json_with_matcher(
    raw: &str,
    filter_iface: &str,
    source_node: &str,
    matcher: &mut RedactedApMatcher,
    external_conn_hint: Option<&SignalSample>,
    ts_ms: i64,
) -> (String, Vec<SignalSample>) {
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let Ok(root) = json::parse(raw) else {
        return (String::new(), Vec::new());
    };
    let Some(items) = root.get("SPAirPortDataType").and_then(|v| v.as_arr()) else {
        return (String::new(), Vec::new());
    };

    let mut chosen_iface = String::new();
    let mut samples = Vec::new();

    for entry in items {
        let Some(ifaces) = entry
            .get("spairport_airport_interfaces")
            .and_then(|v| v.as_arr())
        else {
            continue;
        };

        for iface_obj in ifaces {
            let iface_name = iface_obj.get_str("_name").unwrap_or("");
            if iface_name.is_empty() || iface_name.starts_with("awdl") || iface_name.starts_with("llw") {
                continue;
            }
            if !filter_iface.is_empty()
                && !filter_iface.eq_ignore_ascii_case("auto")
                && iface_name != filter_iface
            {
                continue;
            }
            chosen_iface = iface_name.to_string();

            // 1. Connected network information
            let mut conn_sample: Option<SignalSample> = None;
            if let Some(cur) = iface_obj.get("spairport_current_network_information") {
                if let Some((rssi, noise)) = parse_signal_noise(cur.get_str("spairport_signal_noise").unwrap_or("")) {
                    let ch_str = cur.get_str("spairport_network_channel").unwrap_or("");
                    let (ch, band, _width) = parse_channel_spec(ch_str);
                    let freq = channel_to_freq_mhz(ch, &band);
                    let wifi_gen = parse_phy_mode_str(
                        cur.get_str("spairport_network_phymode").unwrap_or(""),
                        &band,
                    );
                    let raw_name = sanitize_untrusted_text(cur.get_str("_name").unwrap_or(""), 64);
                    let btag = band_short_tag(&band);
                    let bssid = cur
                        .get_str("spairport_network_bssid")
                        .map(|s| sanitize_untrusted_text(s, 64))
                        .filter(|s| !s.is_empty() && !is_redacted(s))
                        .map(|s| s.to_lowercase())
                        .unwrap_or_else(|| format!("mac:{iface_name}:connected:{btag}:ch{ch}"));
                    let ssid = if raw_name.is_empty() || is_redacted(&raw_name) {
                        format!("Connected AP (Ch{ch} {band})")
                    } else {
                        format!("{raw_name} (connected)")
                    };
                    let cs = SignalSample {
                        bssid,
                        ssid,
                        channel: ch,
                        freq_mhz: freq,
                        wifi_gen,
                        rssi,
                        noise,
                        link_quality: rssi_to_quality(rssi),
                        csi: Vec::new(),
                        source_node: node.to_string(),
                    };
                    conn_sample = Some(cs.clone());
                    samples.push(cs);
                }
            }

            // 2. Nearby scanned wireless networks routed through RedactedApMatcher for slot stability & dedup.
            if let Some(others) = iface_obj
                .get("spairport_airport_other_local_wireless_networks")
                .and_then(|v| v.as_arr())
            {
                let mut raw_others: Vec<RawMacAp> = Vec::new();
                for net in others {
                    if raw_others.len() >= 512 {
                        break;
                    }
                    let Some((rssi, noise)) =
                        parse_signal_noise(net.get_str("spairport_signal_noise").unwrap_or(""))
                    else {
                        continue;
                    };
                    let ch_str = net.get_str("spairport_network_channel").unwrap_or("");
                    let (ch, band, width) = parse_channel_spec(ch_str);
                    let wifi_gen = parse_phy_mode_str(
                        net.get_str("spairport_network_phymode").unwrap_or(""),
                        &band,
                    );
                    let raw_name = sanitize_untrusted_text(net.get_str("_name").unwrap_or(""), 64);
                    let raw_bssid = sanitize_untrusted_text(
                        net.get_str("spairport_network_bssid").unwrap_or(""),
                        64,
                    )
                    .to_lowercase();
                    let _sec = short_security(net.get_str("spairport_security_mode").unwrap_or(""));
                    raw_others.push(RawMacAp {
                        channel: ch,
                        band,
                        width,
                        wifi_gen,
                        beacon_interval: 100,
                        raw_ssid: raw_name,
                        raw_bssid,
                        rssi,
                        noise,
                    });
                }
                let hint = conn_sample.as_ref().or(external_conn_hint);
                let mut matched = matcher.assign(raw_others, hint, ts_ms);
                for s in &mut matched {
                    s.source_node = node.to_string();
                }
                samples.extend(matched);
            }

            if !samples.is_empty() {
                return (chosen_iface, samples);
            }
        }
    }

    (chosen_iface, samples)
}

fn is_redacted(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.is_empty() || lower == "<redacted>" || lower == "redacted" || lower == "(null)"
}

fn parse_signal_noise(raw: &str) -> Option<(f64, f64)> {
    let (lhs, rhs) = raw.split_once('/')?;
    let rssi = lhs.trim().split_whitespace().next()?.parse::<f64>().ok()?;
    if !rssi.is_finite() || rssi == 0.0 || rssi < -110.0 || rssi > -5.0 {
        return None;
    }
    let mut noise = rhs
        .trim()
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(-95.0);
    if !noise.is_finite() || noise == 0.0 || noise < -120.0 || noise > -10.0 {
        noise = -95.0;
    }
    Some((rssi, noise))
}

fn parse_channel_spec(raw: &str) -> (i32, String, String) {
    // Examples: "161 (5GHz, 80MHz)", "1 (2GHz, 20MHz)", "36"
    let ch = raw
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    let band = if raw.contains("6GHz") {
        "6GHz"
    } else if raw.contains("5GHz") || ch > 14 {
        "5GHz"
    } else {
        "2.4GHz"
    };
    let width = if raw.contains("320MHz") {
        "320MHz"
    } else if raw.contains("160MHz") {
        "160MHz"
    } else if raw.contains("80MHz") {
        "80MHz"
    } else if raw.contains("40MHz") {
        "40MHz"
    } else {
        "20MHz"
    };
    (ch, band.to_string(), width.to_string())
}

fn short_security(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("wpa3") {
        "WPA3".into()
    } else if lower.contains("wpa2") {
        "WPA2".into()
    } else if lower.contains("wpa") {
        "WPA".into()
    } else if lower.contains("none") || lower.contains("open") {
        "Open".into()
    } else {
        "WiFi".into()
    }
}

/// Raw nearby AP observation before persistent redacted-slot assignment.
#[derive(Debug, Clone)]
pub struct RawMacAp {
    pub channel: i32,
    pub band: String,
    pub width: String,
    pub wifi_gen: String,
    pub beacon_interval: isize,
    pub raw_ssid: String,
    pub raw_bssid: String,
    pub rssi: f64,
    pub noise: f64,
}

#[derive(Debug, Clone)]
struct RedactedSlot {
    idx: usize,
    rssi_ema: f64,
    last_seen_ms: i64,
}

/// Assigns stable synthetic BSSIDs to macOS privacy-redacted APs across scans using
/// nearest-RSSI matching within each (channel, band, width, beacon) bucket instead of
/// volatile sort-rank indices. Also strips the duplicate scan row for the connected AP.
#[derive(Debug, Default)]
pub struct RedactedApMatcher {
    slots: BTreeMap<String, Vec<RedactedSlot>>,
    next_idx: BTreeMap<String, usize>,
}

impl RedactedApMatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn assign(
        &mut self,
        raw: Vec<RawMacAp>,
        conn_hint: Option<&SignalSample>,
        now_ms: i64,
    ) -> Vec<SignalSample> {
        let mut samples = Vec::with_capacity(raw.len());
        let mut redacted: Vec<RawMacAp> = Vec::new();

        let conn_bssid_low = conn_hint
            .map(|c| c.bssid.to_lowercase())
            .unwrap_or_default();
        let conn_is_redacted = conn_bssid_low.contains(":connected");

        // 1. Emit unredacted APs directly (skipping exact duplicate of connected BSSID).
        for ap in raw {
            let bssid_low = ap.raw_bssid.trim().to_lowercase();
            if !bssid_low.is_empty() && !is_redacted(&bssid_low) {
                if !conn_bssid_low.is_empty() && bssid_low == conn_bssid_low {
                    continue;
                }
                let freq = channel_to_freq_mhz(ap.channel, &ap.band);
                let ssid = if !ap.raw_ssid.trim().is_empty() && !is_redacted(&ap.raw_ssid) {
                    ap.raw_ssid.trim().to_string()
                } else {
                    format!("AP Ch{} ({} {})", ap.channel, ap.band, ap.width)
                };
                samples.push(SignalSample {
                    bssid: bssid_low,
                    ssid,
                    channel: ap.channel,
                    freq_mhz: freq,
                    wifi_gen: ap.wifi_gen,
                    rssi: ap.rssi,
                    noise: ap.noise,
                    link_quality: rssi_to_quality(ap.rssi),
                    csi: Vec::new(),
                    source_node: "local".to_string(),
                });
            } else {
                redacted.push(ap);
            }
        }

        // 2. When connected BSSID is redacted, strip the single closest same-channel and same-band
        // scan entry within <= 8 dB of the live connected link so the router is not duplicated
        // (matching band prevents 2.4 GHz Ch 1 from ever stripping a 6 GHz Ch 1 AP).
        if conn_is_redacted {
            if let Some(conn) = conn_hint {
                if conn.channel > 0 {
                    let conn_band = crate::rfmath::band_from_freq_channel(conn.freq_mhz, conn.channel);
                    let mut best_idx: Option<usize> = None;
                    let mut best_diff = 8.0_f64;
                    for (i, ap) in redacted.iter().enumerate() {
                        if ap.channel != conn.channel {
                            continue;
                        }
                        if !ap.band.is_empty() && ap.band != conn_band {
                            continue;
                        }
                        let diff = (ap.rssi - conn.rssi).abs();
                        if diff <= best_diff {
                            best_diff = diff;
                            best_idx = Some(i);
                        }
                    }
                    if let Some(rm_idx) = best_idx {
                        redacted.remove(rm_idx);
                    }
                }
            }
        }

        // 3. Prune long-absent redacted slots (> 45s unseen) and their counters.
        for slots in self.slots.values_mut() {
            slots.retain(|s| now_ms - s.last_seen_ms <= 45_000);
        }
        self.slots.retain(|_, v| !v.is_empty());
        self.next_idx.retain(|k, _| self.slots.contains_key(k));

        // 4. Bucket remaining redacted APs by (channel, band, width, wifi_gen, beacon_interval).
        let mut grouped: BTreeMap<String, Vec<RawMacAp>> = BTreeMap::new();
        for ap in redacted {
            let gen_slug = if ap.wifi_gen.is_empty() {
                "std".to_string()
            } else {
                ap.wifi_gen.to_ascii_lowercase().replace([' ', '-'], "")
            };
            let gkey = format!(
                "ch{}-{}-{}-{}-b{}",
                ap.channel, ap.band, ap.width, gen_slug, ap.beacon_interval
            )
            .to_lowercase();
            grouped.entry(gkey).or_default().push(ap);
        }

        // 5. Match observations to existing slots by minimum |RSSI diff| (<= 12 dB gate),
        // with strict caps on pairs, per-bucket slots, and total tracked slots.
        let mut total_slots: usize = self.slots.values().map(Vec::len).sum();
        for (gkey, mut obs) in grouped {
            obs.sort_by(|a, b| b.rssi.total_cmp(&a.rssi));
            if obs.len() > MAX_REDACTED_SLOTS_PER_BUCKET {
                obs.truncate(MAX_REDACTED_SLOTS_PER_BUCKET);
            }
            let slots = self.slots.entry(gkey.clone()).or_default();
            let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
            'pair_loop: for (oi, ap) in obs.iter().enumerate() {
                for (si, sl) in slots.iter().enumerate() {
                    if pairs.len() >= MAX_REDACTED_PAIRS {
                        break 'pair_loop;
                    }
                    let diff = (ap.rssi - sl.rssi_ema).abs();
                    if diff <= 12.0 {
                        pairs.push((oi, si, diff));
                    }
                }
            }
            pairs.sort_by(|a, b| a.2.total_cmp(&b.2));

            let mut obs_assigned: Vec<Option<usize>> = vec![None; obs.len()];
            let mut slot_used = vec![false; slots.len()];
            for (oi, si, _diff) in pairs {
                if obs_assigned[oi].is_none() && !slot_used[si] {
                    obs_assigned[oi] = Some(slots[si].idx);
                    slot_used[si] = true;
                    slots[si].rssi_ema = 0.75 * slots[si].rssi_ema + 0.25 * obs[oi].rssi;
                    slots[si].last_seen_ms = now_ms;
                }
            }

            let next_counter = self.next_idx.entry(gkey.clone()).or_insert(0);
            for (oi, ap) in obs.into_iter().enumerate() {
                let idx = if let Some(existing) = obs_assigned[oi] {
                    existing
                } else if total_slots >= MAX_REDACTED_TOTAL_SLOTS
                    && slots.len() < MAX_REDACTED_SLOTS_PER_BUCKET
                {
                    // Total slot budget exhausted; emit deterministic transient slot without growing state.
                    oi + 1
                } else {
                    if slots.len() >= MAX_REDACTED_SLOTS_PER_BUCKET {
                        if let Some((oldest_i, _)) = slots
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, s)| s.last_seen_ms)
                        {
                            slots.remove(oldest_i);
                            total_slots = total_slots.saturating_sub(1);
                        }
                    }
                    *next_counter += 1;
                    let fresh = *next_counter;
                    slots.push(RedactedSlot {
                        idx: fresh,
                        rssi_ema: ap.rssi,
                        last_seen_ms: now_ms,
                    });
                    total_slots += 1;
                    fresh
                };

                let freq = channel_to_freq_mhz(ap.channel, &ap.band);
                let bssid = format!("mac:{gkey}:{idx}");
                let ssid = if !ap.raw_ssid.trim().is_empty() && !is_redacted(&ap.raw_ssid) {
                    ap.raw_ssid.trim().to_string()
                } else if idx > 1 {
                    format!("AP Ch{} ({} {}) #{}", ap.channel, ap.band, ap.width, idx)
                } else {
                    format!("AP Ch{} ({} {})", ap.channel, ap.band, ap.width)
                };

                samples.push(SignalSample {
                    bssid,
                    ssid,
                    channel: ap.channel,
                    freq_mhz: freq,
                    wifi_gen: ap.wifi_gen,
                    rssi: ap.rssi,
                    noise: ap.noise,
                    link_quality: rssi_to_quality(ap.rssi),
                    csi: Vec::new(),
                    source_node: "local".to_string(),
                });
            }
        }

        samples
    }
}

/// Runs the macOS CoreWLAN + system_profiler Wi-Fi capture loop until `stop` becomes true.
/// Keeps 4 Hz connected-link polling non-blocking while nearby AP scans run asynchronously
/// in a background thread and only emit neighbor samples when a fresh scan completes.
pub fn run_macos_wifi_loop(
    iface_in: String,
    stop: Arc<AtomicBool>,
    health: Arc<RwLock<SourceHealth>>,
    tx: SyncSender<SignalFrame>,
) {
    let requested_display = if iface_in.is_empty() {
        "auto".to_string()
    } else {
        iface_in.clone()
    };
    set_health(&health, false, &requested_display, "initializing MacOS CoreWLAN driver");

    #[cfg(not(target_os = "macos"))]
    {
        let _ = tx;
        set_health(
            &health,
            false,
            &requested_display,
            &format!(
                "macos_wifi requires MacOS (current OS: {}); switch to Linux iw or Simulator mode",
                std::env::consts::OS
            ),
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    #[cfg(target_os = "macos")]
    {
        let iface = match validate_macos_wifi_interface(&iface_in) {
            Ok(valid) => valid,
            Err(msg) => {
                set_health(&health, false, &requested_display, &msg);
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(200));
                }
                return;
            }
        };
        set_health(&health, false, &iface, &format!("initializing MacOS Wi-Fi on {iface}"));

        struct BgMacScanState {
            seq: u64,
            samples: Vec<SignalSample>,
            source_label: &'static str,
            has_redacted: bool,
        }

        let known_ssids = list_macos_preferred_ssids(&iface);
        let mut detected_active_ssid = detect_macos_active_ssid(&iface);
        if let Ok(mut h) = health.write() {
            h.known_ssids = known_ssids.clone();
            if let Some(ref s) = detected_active_ssid {
                h.connected_ssid = s.clone();
            } else if let Some(first) = known_ssids.first() {
                h.connected_ssid = first.clone();
            }
        }

        // Seed initial connected-link hint so the very first background scan strips its duplicate.
        let initial_conn = corewlan::poll_connected_link(&iface);
        let latest_conn = Arc::new(Mutex::new(initial_conn));
        let scan_state = Arc::new(Mutex::new(BgMacScanState {
            seq: 0,
            samples: Vec::new(),
            source_label: "CoreWLAN",
            has_redacted: false,
        }));

        // Background async nearby AP scanner thread so 4 Hz live link polling never stalls.
        let bg_stop = stop.clone();
        let bg_state = scan_state.clone();
        let bg_conn = latest_conn.clone();
        let bg_iface = iface.clone();
        thread::spawn(move || {
            let mut matcher = RedactedApMatcher::new();
            while !bg_stop.load(Ordering::Relaxed) {
                let raw = corewlan::scan_nearby_aps_raw(&bg_iface);
                let conn_hint = bg_conn.lock().ok().and_then(|g| g.clone());
                let (matched, label) = if !raw.is_empty() {
                    (matcher.assign(raw, conn_hint.as_ref(), now_ms()), "CoreWLAN")
                } else {
                    let mut sp_samples = Vec::new();
                    if let Ok(out) = crate::capture::run_command_with_timeout(
                        "/usr/sbin/system_profiler",
                        &["SPAirPortDataType", "-json"],
                        Duration::from_secs(10),
                    ) {
                        if out.status.success() {
                            let text = String::from_utf8_lossy(&out.stdout);
                            let (_, parsed) = parse_system_profiler_json_with_matcher(
                                &text,
                                &bg_iface,
                                "local",
                                &mut matcher,
                                conn_hint.as_ref(),
                                now_ms(),
                            );
                            sp_samples = parsed
                                .into_iter()
                                .filter(|s| !s.bssid.contains(":connected"))
                                .collect();
                        }
                    }
                    (sp_samples, "system_profiler")
                };

                if !matched.is_empty() {
                    let any_red = matched
                        .iter()
                        .any(|s| s.ssid.starts_with("AP Ch") || s.bssid.starts_with("mac:ch"));
                    if let Ok(mut st) = bg_state.lock() {
                        st.samples = matched;
                        st.seq = st.seq.wrapping_add(1);
                        st.source_label = label;
                        st.has_redacted = any_red;
                    }
                }

                // Wait ~4.0s between active rescans in 200ms slices for fast stop response.
                for _ in 0..20 {
                    if bg_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            }
        });

        let mut last_emitted_seq: u64 = 0;
        let mut known_ap_count: usize = 0;
        let mut scan_has_redacted = false;
        let mut scan_source_label: &'static str = "CoreWLAN";

        while !stop.load(Ordering::Relaxed) {
            // 1. Collect fresh nearby APs ONLY when a new background scan completes.
            let mut frame_samples: Vec<SignalSample> = Vec::new();
            if let Ok(st) = scan_state.lock() {
                known_ap_count = st.samples.len();
                scan_source_label = st.source_label;
                scan_has_redacted = st.has_redacted;
                if st.seq != last_emitted_seq && !st.samples.is_empty() {
                    frame_samples = st.samples.clone();
                    last_emitted_seq = st.seq;
                }
            }

            // 2. High-rate (~4 Hz) non-blocking live connected AP RSSI & noise poll (<1ms).
            let live_conn = corewlan::poll_connected_link(&iface);
            let has_live_conn = live_conn.is_some();
            let mut active_ssid_redacted = false;
            if let Some(mut conn) = live_conn {
                if let Ok(mut c) = latest_conn.lock() {
                    *c = Some(conn.clone());
                }
                if conn.ssid.starts_with("Connected AP") {
                    active_ssid_redacted = true;
                    if let Some(ref real) = detected_active_ssid {
                        conn.ssid = format!("{real} (connected)");
                        active_ssid_redacted = false;
                    } else if let Some(first) = known_ssids.first() {
                        conn.ssid = format!("{first} (connected)");
                    }
                } else {
                    let clean = conn.ssid.trim_end_matches("(connected)").trim().to_string();
                    if !clean.is_empty() {
                        detected_active_ssid = Some(clean);
                    }
                }

                // Deduplicate against fresh scan samples and prepend the live reading.
                frame_samples.retain(|s| {
                    !s.bssid.eq_ignore_ascii_case(&conn.bssid)
                        && !(s.bssid.contains(":connected") && conn.bssid.contains(":connected"))
                });
                frame_samples.insert(0, conn);
            }

            let any_redacted = active_ssid_redacted
                || scan_has_redacted
                || frame_samples
                    .iter()
                    .any(|s| s.ssid.starts_with("AP Ch") || s.ssid.starts_with("Connected AP"));
            let display_conn_ssid = detected_active_ssid
                .clone()
                .or_else(|| known_ssids.first().cloned())
                .unwrap_or_default();

            if frame_samples.is_empty() && known_ap_count == 0 {
                set_health(
                    &health,
                    false,
                    &iface,
                    &format!(
                        "macOS CoreWLAN returned 0 APs on {iface} (ensure Wi-Fi is on and app is not sandboxed)"
                    ),
                );
            } else if !frame_samples.is_empty() {
                let total_aps = (known_ap_count + usize::from(has_live_conn)).max(frame_samples.len());
                let base_note = if !display_conn_ssid.is_empty() {
                    format!(" | Wi-Fi: {display_conn_ssid}")
                } else {
                    String::new()
                };
                if let Ok(mut h) = health.write() {
                    h.healthy = true;
                    h.iface_name = iface.clone();
                    h.connected_ssid = display_conn_ssid;
                    h.ssid_redacted = any_redacted;
                    h.message = format!(
                        "macOS {scan_source_label}: {total_aps} APs on {iface}{base_note}"
                    );
                }
                let _ = tx.try_send(SignalFrame {
                    timestamp_ms: now_ms(),
                    source_mode: SourceMode::MacOSWifi,
                    interface: iface.clone(),
                    samples: frame_samples,
                });
            }

            thread::sleep(Duration::from_millis(250));
        }
    }
}

fn set_health(health: &Arc<RwLock<SourceHealth>>, healthy: bool, iface: &str, msg: &str) {
    if let Ok(mut h) = health.write() {
        h.healthy = healthy;
        h.iface_name = iface.to_string();
        h.message = msg.to_string();
    }
}

/// Pure-Rust Objective-C runtime bridge to macOS CoreWLAN.framework (zero Swift, zero external crates).
#[cfg(target_os = "macos")]
mod corewlan {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::mem::transmute;
    use std::sync::Mutex;

    use super::{RawMacAp, channel_to_freq_mhz, is_redacted};
    use crate::capture::sanitize_untrusted_text;
    use crate::model::SignalSample;
    use crate::rfmath::rssi_to_quality;

    // ObjC BOOL is C99 _Bool (bool) on macOS arm64 and signed char (i8) on macOS x86_64.
    #[cfg(target_arch = "aarch64")]
    type ObjcBool = bool;
    #[cfg(not(target_arch = "aarch64"))]
    type ObjcBool = i8;

    #[cfg(target_arch = "aarch64")]
    const OBJC_YES: ObjcBool = true;
    #[cfg(not(target_arch = "aarch64"))]
    const OBJC_YES: ObjcBool = 1;

    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn objc_bool_to_rust(v: ObjcBool) -> bool {
        v
    }
    #[cfg(not(target_arch = "aarch64"))]
    #[inline]
    fn objc_bool_to_rust(v: ObjcBool) -> bool {
        v != 0
    }

    // Serializes access to CWWiFiClient.sharedWiFiClient across HTTP/SSE and capture threads.
    static COREWLAN_LOCK: Mutex<()> = Mutex::new(());

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreWLAN", kind = "framework")]
    unsafe extern "C" {}

    struct AutoreleasePoolGuard(*mut c_void);

    impl AutoreleasePoolGuard {
        unsafe fn push() -> Self {
            Self(unsafe { objc_autoreleasePoolPush() })
        }
    }

    impl Drop for AutoreleasePoolGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { objc_autoreleasePoolPop(self.0) };
            }
        }
    }

    struct ObjcReleaseGuard(*mut c_void);

    impl Drop for ObjcReleaseGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let release_fn: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        transmute(objc_msgSend as *const ());
                    release_fn(self.0, sel("release"));
                }
            }
        }
    }

    unsafe fn cls(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { objc_getClass(c.as_ptr()) }
    }

    unsafe fn sel(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { sel_registerName(c.as_ptr()) }
    }

    unsafe fn msg0_ptr(obj: *mut c_void, selector: &str) -> *mut c_void {
        if obj.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) }
    }

    unsafe fn msg0_isize(obj: *mut c_void, selector: &str) -> isize {
        if obj.is_null() {
            return 0;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) }
    }

    unsafe fn msg0_usize(obj: *mut c_void, selector: &str) -> usize {
        if obj.is_null() {
            return 0;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) }
    }

    unsafe fn msg0_bool(obj: *mut c_void, selector: &str) -> bool {
        if obj.is_null() {
            return false;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> ObjcBool =
            unsafe { transmute(objc_msgSend as *const ()) };
        objc_bool_to_rust(unsafe { f(obj, sel(selector)) })
    }

    unsafe fn msg1_ptr(obj: *mut c_void, selector: &str, arg: *mut c_void) -> *mut c_void {
        if obj.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector), arg) }
    }

    unsafe fn msg1_usize_ptr(obj: *mut c_void, selector: &str, idx: usize) -> *mut c_void {
        if obj.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector), idx) }
    }

    unsafe fn msg1_isize_bool(obj: *mut c_void, selector: &str, arg: isize) -> bool {
        if obj.is_null() {
            return false;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) -> ObjcBool =
            unsafe { transmute(objc_msgSend as *const ()) };
        objc_bool_to_rust(unsafe { f(obj, sel(selector), arg) })
    }

    unsafe fn nsstring_from_str(s: &str) -> *mut c_void {
        let ns_cls = unsafe { cls("NSString") };
        if ns_cls.is_null() {
            return std::ptr::null_mut();
        }
        let Ok(c) = CString::new(s) else {
            return std::ptr::null_mut();
        };
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(ns_cls, sel("stringWithUTF8String:"), c.as_ptr()) }
    }

    unsafe fn nsstring_to_string(ns: *mut c_void) -> Option<String> {
        if ns.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
            unsafe { transmute(objc_msgSend as *const ()) };
        let cptr = unsafe { f(ns, sel("UTF8String")) };
        if cptr.is_null() {
            return None;
        }
        Some(unsafe { CStr::from_ptr(cptr) }.to_string_lossy().into_owned())
    }

    unsafe fn responds_to_selector(obj: *mut c_void, selector: &str) -> bool {
        if obj.is_null() {
            return false;
        }
        let target_sel = unsafe { sel(selector) };
        if target_sel.is_null() {
            return false;
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> ObjcBool =
            unsafe { transmute(objc_msgSend as *const ()) };
        objc_bool_to_rust(unsafe { f(obj, sel("respondsToSelector:"), target_sel) })
    }

    unsafe fn get_cw_interface_from_client(client: *mut c_void, iface_name: &str) -> *mut c_void {
        if client.is_null() {
            return std::ptr::null_mut();
        }
        if !iface_name.is_empty() && !iface_name.eq_ignore_ascii_case("auto") {
            let ns_name = unsafe { nsstring_from_str(iface_name) };
            if ns_name.is_null() {
                return std::ptr::null_mut();
            }
            // Strict lookup: never substitute the default Wi-Fi interface when a specific name was requested.
            return unsafe { msg1_ptr(client, "interfaceWithName:", ns_name) };
        }
        unsafe { msg0_ptr(client, "interface") }
    }

    unsafe fn get_cw_interface(iface_name: &str) -> *mut c_void {
        let client_cls = unsafe { cls("CWWiFiClient") };
        if client_cls.is_null() {
            return std::ptr::null_mut();
        }
        let client = unsafe { msg0_ptr(client_cls, "sharedWiFiClient") };
        unsafe { get_cw_interface_from_client(client, iface_name) }
    }

    fn channel_band_label(band: isize, ch: i32) -> &'static str {
        match band {
            1 => "2.4GHz",
            2 => "5GHz",
            3 => "6GHz",
            _ if ch > 177 && ch <= 233 => "6GHz",
            _ if ch > 14 => "5GHz",
            _ => "2.4GHz",
        }
    }

    fn channel_width_label(width: isize) -> &'static str {
        // CWChannelWidth values in macOS CoreWLANTypes.h: 1=20MHz, 2=40MHz, 3=80MHz, 4=160MHz.
        match width {
            1 => "20MHz",
            2 => "40MHz",
            3 => "80MHz",
            4 => "160MHz",
            _ => "20MHz",
        }
    }

    // CWPHYMode enum values verified against macOS CoreWLAN/CoreWLANTypes.h:
    // 0 = None, 1 = 11a (Wi-Fi 2), 2 = 11b (Wi-Fi 1), 3 = 11g (Wi-Fi 3),
    // 4 = 11n (Wi-Fi 4), 5 = 11ac (Wi-Fi 5), 6 = 11ax (Wi-Fi 6/6E), 7 = 11be (Wi-Fi 7).
    fn phy_mode_to_wifi_gen(phy: isize, band: &str) -> &'static str {
        match phy {
            7 => "Wi-Fi 7",
            6 => {
                if band == "6GHz" {
                    "Wi-Fi 6E"
                } else {
                    "Wi-Fi 6"
                }
            }
            5 => {
                if band == "2.4GHz" {
                    "Wi-Fi 4"
                } else {
                    "Wi-Fi 5"
                }
            }
            4 => "Wi-Fi 4",
            3 => {
                if band == "5GHz" {
                    "Wi-Fi 2"
                } else {
                    "Wi-Fi 3"
                }
            }
            1 => {
                if band == "2.4GHz" {
                    ""
                } else {
                    "Wi-Fi 2"
                }
            }
            2 => "Wi-Fi 1",
            _ => "",
        }
    }

    unsafe fn detect_network_wifi_gen(net: *mut c_void, band: &str) -> &'static str {
        // Probe only official CoreWLAN CWPHYMode values (1..=7) valid for the AP's band.
        let probe: &[isize] = if band == "6GHz" {
            &[7, 6]
        } else if band == "5GHz" {
            &[7, 6, 5, 4, 1]
        } else {
            &[7, 6, 4, 3, 2]
        };
        for &phy in probe {
            if unsafe { msg1_isize_bool(net, "supportsPHYMode:", phy) } {
                let wifi_gen = phy_mode_to_wifi_gen(phy, band);
                if !wifi_gen.is_empty() {
                    return wifi_gen;
                }
            }
        }
        ""
    }

    pub fn list_interfaces() -> Vec<String> {
        let _lock = COREWLAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _pool = AutoreleasePoolGuard::push();
            let mut out = Vec::new();
            let client_cls = cls("CWWiFiClient");
            let client = msg0_ptr(client_cls, "sharedWiFiClient");
            // Guard macOS 13.0+ instance method -[CWWiFiClient interfaceNames] with respondsToSelector:,
            // falling back cleanly to class method +[CWWiFiClient interfaceNames] on macOS <= 12.
            let names = if responds_to_selector(client, "interfaceNames") {
                msg0_ptr(client, "interfaceNames")
            } else if responds_to_selector(client_cls, "interfaceNames") {
                msg0_ptr(client_cls, "interfaceNames")
            } else {
                std::ptr::null_mut()
            };
            if !names.is_null() {
                let count = msg0_usize(names, "count").min(64);
                for i in 0..count {
                    let item = msg1_usize_ptr(names, "objectAtIndex:", i);
                    if let Some(s) = nsstring_to_string(item) {
                        if !s.is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
            out.sort();
            out
        }
    }

    pub fn poll_connected_link(iface_name: &str) -> Option<SignalSample> {
        let _lock = COREWLAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _pool = AutoreleasePoolGuard::push();
            let iface = get_cw_interface(iface_name);
            if iface.is_null() || !msg0_bool(iface, "powerOn") {
                return None;
            }
            let rssi = msg0_isize(iface, "rssiValue") as f64;
            if rssi == 0.0 || rssi < -110.0 || rssi > -5.0 {
                return None;
            }
            let mut noise = msg0_isize(iface, "noiseMeasurement") as f64;
            if noise == 0.0 || noise < -120.0 || noise > -20.0 {
                noise = -95.0;
            }
            let real_iface = nsstring_to_string(msg0_ptr(iface, "interfaceName"))
                .unwrap_or_else(|| iface_name.to_string());
            let chan_obj = msg0_ptr(iface, "wlanChannel");
            let ch = msg0_isize(chan_obj, "channelNumber") as i32;
            let band_num = msg0_isize(chan_obj, "channelBand");
            let band = channel_band_label(band_num, ch);
            let freq = channel_to_freq_mhz(ch, band);
            let phy_num = msg0_isize(iface, "activePHYMode");
            let wifi_gen = phy_mode_to_wifi_gen(phy_num, band).to_string();

            let raw_ssid = sanitize_untrusted_text(
                &nsstring_to_string(msg0_ptr(iface, "ssid")).unwrap_or_default(),
                64,
            );
            let raw_bssid = sanitize_untrusted_text(
                &nsstring_to_string(msg0_ptr(iface, "bssid")).unwrap_or_default(),
                64,
            )
            .to_lowercase();

            let btag = super::band_short_tag(band);
            let bssid = if !raw_bssid.is_empty() && !is_redacted(&raw_bssid) {
                raw_bssid
            } else {
                format!("mac:{real_iface}:connected:{btag}:ch{ch}")
            };
            let ssid = if !raw_ssid.is_empty() && !is_redacted(&raw_ssid) {
                format!("{raw_ssid} (connected)")
            } else {
                format!("Connected AP (Ch{ch} {band})")
            };

            Some(SignalSample {
                bssid,
                ssid,
                channel: ch,
                freq_mhz: freq,
                wifi_gen,
                rssi,
                noise,
                link_quality: rssi_to_quality(rssi),
                csi: Vec::new(),
                source_node: "local".to_string(),
            })
        }
    }

    pub fn scan_nearby_aps_raw(iface_name: &str) -> Vec<RawMacAp> {
        unsafe {
            // Allocate dedicated CWWiFiClient BEFORE pushing the autorelease pool so reverse-order
            // RAII Drop always drains autoreleased CWInterface/CWNetwork objects BEFORE releasing bg_client.
            let client_cls = cls("CWWiFiClient");
            let alloc_client = msg0_ptr(client_cls, "alloc");
            let bg_client = msg0_ptr(alloc_client, "init");
            let _bg_client_guard = ObjcReleaseGuard(bg_client);
            let _shared_lock = if bg_client.is_null() {
                Some(COREWLAN_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
            } else {
                None
            };
            let _pool = AutoreleasePoolGuard::push();

            let mut raw_list: Vec<RawMacAp> = Vec::new();
            let iface = if !bg_client.is_null() {
                get_cw_interface_from_client(bg_client, iface_name)
            } else {
                get_cw_interface(iface_name)
            };
            if !iface.is_null() && msg0_bool(iface, "powerOn") {
                let mut err_ptr: *mut c_void = std::ptr::null_mut();
                // Guard macOS 10.13+ includeHidden: selector with respondsToSelector: to avoid ObjC exceptions.
                let mut set = if responds_to_selector(iface, "scanForNetworksWithName:includeHidden:error:") {
                    let scan_hidden_fn: unsafe extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        ObjcBool,
                        *mut *mut c_void,
                    ) -> *mut c_void = transmute(objc_msgSend as *const ());
                    scan_hidden_fn(
                        iface,
                        sel("scanForNetworksWithName:includeHidden:error:"),
                        std::ptr::null_mut(),
                        OBJC_YES,
                        &mut err_ptr,
                    )
                } else {
                    std::ptr::null_mut()
                };
                if set.is_null() && err_ptr.is_null() {
                    let scan_fn: unsafe extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        *mut *mut c_void,
                    ) -> *mut c_void = transmute(objc_msgSend as *const ());
                    set = scan_fn(
                        iface,
                        sel("scanForNetworksWithName:error:"),
                        std::ptr::null_mut(),
                        &mut err_ptr,
                    );
                }
                if !set.is_null() {
                    let arr = msg0_ptr(set, "allObjects");
                    let count = msg0_usize(arr, "count").min(512);
                    raw_list.reserve(count);

                    for i in 0..count {
                        let net = msg1_usize_ptr(arr, "objectAtIndex:", i);
                        if net.is_null() {
                            continue;
                        }
                        let rssi = msg0_isize(net, "rssiValue") as f64;
                        if rssi == 0.0 || rssi < -110.0 || rssi > -5.0 {
                            continue;
                        }
                        let mut noise = msg0_isize(net, "noiseMeasurement") as f64;
                        if noise == 0.0 || noise < -120.0 || noise > -20.0 {
                            noise = -95.0;
                        }
                        let chan_obj = msg0_ptr(net, "wlanChannel");
                        let ch = msg0_isize(chan_obj, "channelNumber") as i32;
                        let band = channel_band_label(msg0_isize(chan_obj, "channelBand"), ch);
                        let width = channel_width_label(msg0_isize(chan_obj, "channelWidth"));
                        let wifi_gen = detect_network_wifi_gen(net, band);
                        let beacon = msg0_isize(net, "beaconInterval");
                        let raw_ssid = sanitize_untrusted_text(
                            &nsstring_to_string(msg0_ptr(net, "ssid")).unwrap_or_default(),
                            64,
                        );
                        let raw_bssid = sanitize_untrusted_text(
                            &nsstring_to_string(msg0_ptr(net, "bssid")).unwrap_or_default(),
                            64,
                        )
                        .to_lowercase();
                        raw_list.push(RawMacAp {
                            channel: ch,
                            band: band.to_string(),
                            width: width.to_string(),
                            wifi_gen: wifi_gen.to_string(),
                            beacon_interval: beacon,
                            raw_ssid,
                            raw_bssid,
                            rssi,
                            noise,
                        });
                    }

                    raw_list.sort_by(|a, b| a.channel.cmp(&b.channel));
                }
            }
            raw_list
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_system_profiler_json_redacted_and_named() {
        let raw = r#"{
          "SPAirPortDataType": [
            {
              "spairport_airport_interfaces": [
                {
                  "_name": "en0",
                  "spairport_current_network_information": {
                    "_name": "<redacted>",
                    "spairport_network_channel": "161 (5GHz, 80MHz)",
                    "spairport_security_mode": "spairport_security_mode_wpa3_personal",
                    "spairport_signal_noise": "-42 dBm / -83 dBm"
                  },
                  "spairport_airport_other_local_wireless_networks": [
                    {
                      "_name": "<redacted>",
                      "spairport_network_channel": "10 (2GHz, 20MHz)",
                      "spairport_security_mode": "spairport_security_mode_wpa2_personal",
                      "spairport_signal_noise": "-36 dBm / -81 dBm"
                    },
                    {
                      "_name": "Studio5G",
                      "spairport_network_bssid": "AA:BB:CC:11:22:33",
                      "spairport_network_channel": "36 (5GHz, 80MHz)",
                      "spairport_security_mode": "spairport_security_mode_wpa3_personal",
                      "spairport_signal_noise": "-55 dBm / -89 dBm"
                    }
                  ]
                }
              ]
            }
          ]
        }"#;

        let (iface, samples) = parse_system_profiler_json(raw, "", "local");
        assert_eq!(iface, "en0");
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0].channel, 161);
        assert_eq!(samples[0].freq_mhz, 5805);
        assert_eq!(samples[0].rssi, -42.0);
        assert!(samples[0].bssid.contains("connected"));
        let ch10 = samples.iter().find(|s| s.channel == 10).expect("ch10 AP present");
        assert_eq!(ch10.rssi, -36.0);
        let studio = samples.iter().find(|s| s.bssid == "aa:bb:cc:11:22:33").expect("Studio5G present");
        assert_eq!(studio.ssid, "Studio5G");
    }

    #[test]
    fn test_parse_preferred_ssids() {
        let raw = "Preferred networks on en0:\n\tloudest\n\tThe Shop\n\t<redacted>\n\tloudest\n";
        let got = parse_preferred_ssids(raw);
        assert_eq!(got, vec!["loudest".to_string(), "The Shop".to_string()]);
    }

    #[test]
    fn test_redacted_ap_matcher_prevents_rank_shuffle_and_strips_connected_dup() {
        let mut matcher = RedactedApMatcher::new();
        let conn = SignalSample {
            bssid: "mac:en0:connected:5g:ch161".into(),
            ssid: "loudest (connected)".into(),
            channel: 161,
            freq_mhz: 5805,
            wifi_gen: "Wi-Fi 6".into(),
            rssi: -35.0,
            noise: -95.0,
            link_quality: 1.0,
            csi: Vec::new(),
            source_node: "local".into(),
        };

        // Scan 1: hears connected AP (-33) + distant neighbor (-75) on ch161.
        let s1 = matcher.assign(
            vec![
                RawMacAp { channel: 161, band: "5GHz".into(), width: "80MHz".into(), wifi_gen: "Wi-Fi 6".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -33.0, noise: -95.0 },
                RawMacAp { channel: 161, band: "5GHz".into(), width: "80MHz".into(), wifi_gen: "Wi-Fi 6".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -75.0, noise: -95.0 },
            ],
            Some(&conn),
            10_000,
        );
        // Connected duplicate (-33) is stripped; only the distant neighbor (-75) remains as slot :1.
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].bssid, "mac:ch161-5ghz-80mhz-wifi6-b100:1");
        assert_eq!(s1[0].rssi, -75.0);

        // Scan 2: a strong new AP (-48) appears alongside connected (-35) and neighbor (-74).
        // Distant neighbor (-74) MUST stay on slot :1 instead of shifting to :2 (no 37 dB jump).
        let s2 = matcher.assign(
            vec![
                RawMacAp { channel: 161, band: "5GHz".into(), width: "80MHz".into(), wifi_gen: "Wi-Fi 6".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -35.0, noise: -95.0 },
                RawMacAp { channel: 161, band: "5GHz".into(), width: "80MHz".into(), wifi_gen: "Wi-Fi 6".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -48.0, noise: -95.0 },
                RawMacAp { channel: 161, band: "5GHz".into(), width: "80MHz".into(), wifi_gen: "Wi-Fi 6".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -74.0, noise: -95.0 },
            ],
            Some(&conn),
            14_000,
        );
        assert_eq!(s2.len(), 2);
        let slot1 = s2.iter().find(|s| s.bssid == "mac:ch161-5ghz-80mhz-wifi6-b100:1").expect("slot 1 preserved");
        let slot2 = s2.iter().find(|s| s.bssid == "mac:ch161-5ghz-80mhz-wifi6-b100:2").expect("new AP gets slot 2");
        assert_eq!(slot1.rssi, -74.0);
        assert_eq!(slot2.rssi, -48.0);

        // Band isolation: connected on 2.4 GHz Ch 1 must NOT strip a 6 GHz Ch 1 Wi-Fi 7 AP.
        let conn_24 = SignalSample {
            bssid: "mac:en0:connected:2g:ch1".into(),
            ssid: "Home24 (connected)".into(),
            channel: 1,
            freq_mhz: 2412,
            wifi_gen: "Wi-Fi 4".into(),
            rssi: -42.0,
            noise: -95.0,
            link_quality: 0.9,
            csi: Vec::new(),
            source_node: "local".into(),
        };
        let s3 = matcher.assign(
            vec![
                RawMacAp { channel: 1, band: "2.4GHz".into(), width: "20MHz".into(), wifi_gen: "Wi-Fi 4".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -41.0, noise: -95.0 },
                RawMacAp { channel: 1, band: "6GHz".into(), width: "320MHz".into(), wifi_gen: "Wi-Fi 7".into(), beacon_interval: 100, raw_ssid: String::new(), raw_bssid: String::new(), rssi: -43.0, noise: -95.0 },
            ],
            Some(&conn_24),
            18_000,
        );
        assert_eq!(s3.len(), 1);
        assert_eq!(s3[0].freq_mhz, 5955);
        assert_eq!(s3[0].wifi_gen, "Wi-Fi 7");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac/ax/be", "5GHz"), "Wi-Fi 7");
        assert_eq!(parse_phy_mode_str("802.11b/g/n", "2.4GHz"), "Wi-Fi 4");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac", "5GHz"), "Wi-Fi 5");
        assert_eq!(parse_phy_mode_str("802.11ax", "6GHz"), "Wi-Fi 6E");
        assert_eq!(channel_to_freq_mhz(2, "6GHz"), 5935);
    }

    #[test]
    fn test_macos_wifi_only_rejects_ethernet() {
        let raw = "\
Hardware Port: USB 10/100/1G/2.5G LAN
Device: en8
Ethernet Address: 00:e0:4c:68:00:0f

Hardware Port: Ethernet Adapter (en4)
Device: en4
Ethernet Address: f6:19:13:d6:51:6c

Hardware Port: Thunderbolt Bridge
Device: bridge0
Ethernet Address: 36:4f:1f:d5:e9:40

Hardware Port: Ethernet
Device: en0
Ethernet Address: aa:bb:cc:dd:ee:00

Hardware Port: Wi-Fi
Device: en1
Ethernet Address: bc:d0:74:27:28:74

Hardware Port: 802.11ac USB WLAN
Device: en9
Ethernet Address: bc:d0:74:27:28:99
";
        let ports = parse_macos_hardware_ports(raw);
        assert_eq!(ports.len(), 6);
        assert!(!ports.iter().find(|p| p.device == "en0").unwrap().is_wifi);
        assert!(!ports.iter().find(|p| p.device == "en8").unwrap().is_wifi);
        assert!(!ports.iter().find(|p| p.device == "en4").unwrap().is_wifi);
        assert!(!ports.iter().find(|p| p.device == "bridge0").unwrap().is_wifi);
        assert!(ports.iter().find(|p| p.device == "en1").unwrap().is_wifi);
        assert!(ports.iter().find(|p| p.device == "en9").unwrap().is_wifi);

        // Auto picks Wi-Fi en1, NOT Ethernet en0!
        let auto = validate_macos_wifi_interface_with("", &[], &ports).expect("auto should pick en1");
        assert_eq!(auto, "en1");

        // Explicit Wi-Fi en1 and USB WLAN en9 are accepted.
        assert_eq!(
            validate_macos_wifi_interface_with("en1", &["en1".into()], &ports).unwrap(),
            "en1"
        );
        assert_eq!(
            validate_macos_wifi_interface_with("en9", &[], &ports).unwrap(),
            "en9"
        );

        // Explicit Ethernet / LAN / Thunderbolt Bridge interfaces MUST be rejected.
        let err_en0 = validate_macos_wifi_interface_with("en0", &["en1".into()], &ports).unwrap_err();
        assert!(err_en0.contains("not Wi-Fi") && err_en0.contains("Ethernet"), "unexpected err: {err_en0}");
        let err_en8 = validate_macos_wifi_interface_with("en8", &["en1".into()], &ports).unwrap_err();
        assert!(err_en8.contains("not Wi-Fi") && err_en8.contains("LAN"), "unexpected err: {err_en8}");
        assert!(validate_macos_wifi_interface_with("bridge0", &["en1".into()], &ports).is_err());

        // Ethernet-only Mac MUST NOT blindly fall back to en0.
        let eth_only = parse_macos_hardware_ports("Hardware Port: Ethernet\nDevice: en0\n");
        assert!(validate_macos_wifi_interface_with("", &[], &eth_only).is_err());
    }

    #[test]
    fn test_parse_phy_mode_wifi1_to_wifi8() {
        assert_eq!(parse_phy_mode_str("802.11b", "2.4GHz"), "Wi-Fi 1");
        assert_eq!(parse_phy_mode_str("802.11a", "5GHz"), "Wi-Fi 2");
        assert_eq!(parse_phy_mode_str("802.11b/g", "2.4GHz"), "Wi-Fi 3");
        assert_eq!(parse_phy_mode_str("802.11a/b/g", "2.4GHz"), "Wi-Fi 3");
        assert_eq!(parse_phy_mode_str("802.11a/b/g", "5GHz"), "Wi-Fi 2");
        assert_eq!(parse_phy_mode_str("802.11a/b/g/n", "2.4GHz"), "Wi-Fi 4");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac", "5GHz"), "Wi-Fi 5");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac/ax", "5GHz"), "Wi-Fi 6");
        assert_eq!(parse_phy_mode_str("802.11ax", "6GHz"), "Wi-Fi 6E");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac/ax/be", "6GHz"), "Wi-Fi 7");
        assert_eq!(parse_phy_mode_str("802.11a/n/ac/ax/be/bn", "6GHz"), "Wi-Fi 8");
        assert_eq!(parse_phy_mode_str("Wi-Fi 8 (UHR)", "5GHz"), "Wi-Fi 8");
        assert_eq!(parse_phy_mode_str("none", "5GHz"), "");
    }
}
