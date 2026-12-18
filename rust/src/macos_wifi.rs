use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::SourceHealth;
use crate::json;
use crate::model::{SignalFrame, SignalSample, SourceMode, now_ms};
use crate::rfmath::rssi_to_quality;

/// Converts Wi-Fi channel number and band hint ("2GHz", "5GHz", "6GHz") to MHz.
pub fn channel_to_freq_mhz(ch: i32, band_hint: &str) -> i32 {
    if ch <= 0 {
        return 0;
    }
    if band_hint.contains("6GHz") || band_hint == "6g" {
        return 5950 + ch * 5;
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

/// Reads the user's preferred/saved Wi-Fi SSIDs on macOS via `networksetup -listpreferredwirelessnetworks`.
/// Ordered most-recently-joined first by macOS.
pub fn list_macos_preferred_ssids(iface: &str) -> Vec<String> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let dev = if iface.is_empty() || iface == "auto" {
        "en0"
    } else {
        iface
    };
    let Ok(out) = Command::new("networksetup")
        .args(["-listpreferredwirelessnetworks", dev])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_preferred_ssids(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_preferred_ssids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if idx == 0 && line.to_ascii_lowercase().contains("preferred networks") {
            continue;
        }
        let name = line.trim();
        if name.is_empty()
            || is_redacted(name)
            || name.starts_with("AuthorizationCreate")
            || name.starts_with("Error:")
        {
            continue;
        }
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Checks `networksetup -getairportnetwork` and `ipconfig getsummary` for an unredacted active SSID.
pub fn detect_macos_active_ssid(iface: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let dev = if iface.is_empty() || iface == "auto" {
        "en0"
    } else {
        iface
    };
    if let Ok(out) = Command::new("networksetup")
        .args(["-getairportnetwork", dev])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some((_, rhs)) = text.split_once("Current Wi-Fi Network:") {
                let s = rhs.trim();
                if !s.is_empty() && !is_redacted(s) {
                    return Some(s.to_string());
                }
            }
        }
    }
    if let Ok(out) = Command::new("ipconfig").args(["getsummary", dev]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("SSID :") {
                    let s = rest.trim();
                    if !s.is_empty() && !is_redacted(s) {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Discovers macOS wireless interface names (CoreWLAN on macOS, empty on other OSes).
pub fn detect_macos_wireless_interfaces() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let mut names = corewlan::list_interfaces();
        if names.is_empty() {
            names = detect_macos_interfaces_networksetup();
        }
        if names.is_empty() {
            names.push("en0".to_string());
        }
        return names;
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_interfaces_networksetup() -> Vec<String> {
    let Ok(out) = Command::new("networksetup")
        .arg("-listallhardwareports")
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ifaces = Vec::new();
    let mut saw_wifi = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Hardware Port:") {
            let lower = trimmed.to_ascii_lowercase();
            saw_wifi = lower.contains("wi-fi") || lower.contains("airport");
        } else if saw_wifi {
            if let Some(dev) = trimmed.strip_prefix("Device:") {
                let d = dev.trim();
                if !d.is_empty() {
                    ifaces.push(d.to_string());
                }
                saw_wifi = false;
            }
        }
    }
    ifaces
}

/// Parses `system_profiler SPAirPortDataType -json` output into SignalSample records.
/// Handles macOS 14+/27+ privacy redaction (`<redacted>`) by assigning deterministic
/// channel/band/width/security keys so every nearby AP is uniquely tracked.
pub fn parse_system_profiler_json(
    raw: &str,
    filter_iface: &str,
    source_node: &str,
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
            if !filter_iface.is_empty() && filter_iface != "auto" && iface_name != filter_iface {
                continue;
            }
            chosen_iface = iface_name.to_string();

            // 1. Connected network information
            if let Some(cur) = iface_obj.get("spairport_current_network_information") {
                if let Some((rssi, noise)) = parse_signal_noise(cur.get_str("spairport_signal_noise").unwrap_or("")) {
                    let ch_str = cur.get_str("spairport_network_channel").unwrap_or("");
                    let (ch, band, width) = parse_channel_spec(ch_str);
                    let freq = channel_to_freq_mhz(ch, &band);
                    let raw_name = cur.get_str("_name").unwrap_or("");
                    let bssid = cur
                        .get_str("spairport_network_bssid")
                        .filter(|s| !s.is_empty() && !is_redacted(s))
                        .map(|s| s.to_lowercase())
                        .unwrap_or_else(|| format!("mac:{iface_name}:connected:ch{ch}"));
                    let ssid = if raw_name.is_empty() || is_redacted(raw_name) {
                        format!("Connected AP (Ch{ch} {band})")
                    } else {
                        format!("{raw_name} (connected)")
                    };
                    let _ = width;
                    samples.push(SignalSample {
                        bssid,
                        ssid,
                        channel: ch,
                        freq_mhz: freq,
                        rssi,
                        noise,
                        link_quality: rssi_to_quality(rssi),
                        csi: Vec::new(),
                        source_node: node.to_string(),
                    });
                }
            }

            // 2. Nearby scanned wireless networks
            if let Some(others) = iface_obj
                .get("spairport_airport_other_local_wireless_networks")
                .and_then(|v| v.as_arr())
            {
                let mut parsed_others: Vec<(i32, String, String, String, String, String, f64, f64)> =
                    Vec::new();
                for net in others {
                    let Some((rssi, noise)) =
                        parse_signal_noise(net.get_str("spairport_signal_noise").unwrap_or(""))
                    else {
                        continue;
                    };
                    let ch_str = net.get_str("spairport_network_channel").unwrap_or("");
                    let (ch, band, width) = parse_channel_spec(ch_str);
                    let raw_name = net.get_str("_name").unwrap_or("").to_string();
                    let raw_bssid = net.get_str("spairport_network_bssid").unwrap_or("").to_lowercase();
                    let sec = short_security(net.get_str("spairport_security_mode").unwrap_or(""));
                    parsed_others.push((ch, band, width, sec, raw_name, raw_bssid, rssi, noise));
                }

                // Sort deterministically by (channel, security, strongest RSSI) so synthetic ranks remain stable.
                parsed_others.sort_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| a.3.cmp(&b.3))
                        .then_with(|| b.6.total_cmp(&a.6))
                });

                let mut group_counts: BTreeMap<String, usize> = BTreeMap::new();
                for (ch, band, width, sec, raw_name, raw_bssid, rssi, noise) in parsed_others {
                    let freq = channel_to_freq_mhz(ch, &band);
                    let sig_group = format!("ch{ch}-{band}-{width}-{sec}");
                    let rank = group_counts.entry(sig_group.clone()).or_insert(0);
                    *rank += 1;
                    let idx = *rank;

                    let bssid = if !raw_bssid.is_empty() && !is_redacted(&raw_bssid) {
                        raw_bssid
                    } else {
                        format!("mac:{sig_group}:{idx}").to_lowercase()
                    };
                    let ssid = if !raw_name.is_empty() && !is_redacted(&raw_name) {
                        raw_name
                    } else if idx > 1 {
                        format!("AP Ch{ch} ({band} {sec}) #{idx}")
                    } else {
                        format!("AP Ch{ch} ({band} {sec})")
                    };
                    samples.push(SignalSample {
                        bssid,
                        ssid,
                        channel: ch,
                        freq_mhz: freq,
                        rssi,
                        noise,
                        link_quality: rssi_to_quality(rssi),
                        csi: Vec::new(),
                        source_node: node.to_string(),
                    });
                }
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
    let noise = rhs
        .trim()
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(-95.0);
    if rssi == 0.0 || rssi < -110.0 || rssi > -5.0 {
        return None;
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
    let width = if raw.contains("160MHz") {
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

/// Runs the macOS CoreWLAN + system_profiler Wi-Fi capture loop until `stop` becomes true.
pub fn run_macos_wifi_loop(
    iface_in: String,
    stop: Arc<AtomicBool>,
    health: Arc<RwLock<SourceHealth>>,
    tx: SyncSender<SignalFrame>,
) {
    let iface = if !iface_in.is_empty() && iface_in != "auto" {
        iface_in
    } else {
        detect_macos_wireless_interfaces()
            .into_iter()
            .next()
            .unwrap_or_else(|| "en0".to_string())
    };
    set_health(&health, false, &iface, "initializing macOS CoreWLAN driver");

    if !cfg!(target_os = "macos") {
        set_health(
            &health,
            false,
            &iface,
            &format!(
                "macos_wifi requires macOS (current OS: {}); switch to Linux iw or Simulator mode",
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
        let mut cached_scan: Vec<SignalSample> = Vec::new();
        let mut last_scan = Instant::now() - Duration::from_secs(30);
        let mut scan_source_label = "CoreWLAN";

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

        while !stop.load(Ordering::Relaxed) {
            // 1. Periodic full nearby AP discovery (~4.5s interval) via native CoreWLAN,
            // falling back to `system_profiler SPAirPortDataType -json`.
            if last_scan.elapsed() >= Duration::from_millis(4500) || cached_scan.is_empty() {
                if detected_active_ssid.is_none() {
                    detected_active_ssid = detect_macos_active_ssid(&iface);
                }
                let mut found = corewlan::scan_nearby_aps(&iface);
                scan_source_label = "CoreWLAN";

                if found.is_empty() {
                    if let Ok(out) = Command::new("/usr/sbin/system_profiler")
                        .args(["SPAirPortDataType", "-json"])
                        .output()
                    {
                        if out.status.success() {
                            let text = String::from_utf8_lossy(&out.stdout);
                            let (_, parsed) = parse_system_profiler_json(&text, &iface, "local");
                            if !parsed.is_empty() {
                                found = parsed;
                                scan_source_label = "system_profiler";
                            }
                        }
                    }
                }

                if !found.is_empty() {
                    cached_scan = found;
                    last_scan = Instant::now();
                } else {
                    last_scan = Instant::now();
                }
            }

            // 2. High-rate (~4 Hz) live connected AP RSSI & noise poll via CoreWLAN FFI (<1ms).
            let mut merged = cached_scan.clone();
            let live_conn = corewlan::poll_connected_link(&iface);
            let mut active_ssid_redacted = false;
            if let Some(mut conn) = live_conn {
                // If CoreWLAN redacted the active SSID, use real CLI SSID if available,
                // otherwise fall back to the top saved preferred network name from macOS.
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

                let mut replaced = false;
                for s in &mut merged {
                    if s.bssid.eq_ignore_ascii_case(&conn.bssid)
                        || (s.bssid.contains(":connected") && conn.bssid.contains(":connected"))
                    {
                        s.ssid = conn.ssid.clone();
                        s.rssi = conn.rssi;
                        s.noise = conn.noise;
                        s.link_quality = conn.link_quality;
                        if conn.channel > 0 {
                            s.channel = conn.channel;
                            s.freq_mhz = conn.freq_mhz;
                        }
                        replaced = true;
                        break;
                    }
                }
                if !replaced {
                    merged.insert(0, conn);
                }
            }

            let any_redacted = active_ssid_redacted
                || merged
                    .iter()
                    .any(|s| s.ssid.starts_with("AP Ch") || s.ssid.starts_with("Connected AP"));
            let display_conn_ssid = detected_active_ssid
                .clone()
                .or_else(|| known_ssids.first().cloned())
                .unwrap_or_default();

            if merged.is_empty() {
                set_health(
                    &health,
                    false,
                    &iface,
                    &format!(
                        "macOS CoreWLAN returned 0 APs on {iface} (ensure Wi-Fi is on and app is not sandboxed)"
                    ),
                );
            } else {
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
                        "macOS {scan_source_label}: {} APs on {iface}{base_note}",
                        merged.len()
                    );
                }
                let _ = tx.try_send(SignalFrame {
                    timestamp_ms: now_ms(),
                    source_mode: SourceMode::MacOSWifi,
                    interface: iface.clone(),
                    samples: merged,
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
    use std::collections::BTreeMap;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::mem::transmute;

    use super::{channel_to_freq_mhz, is_redacted};
    use crate::model::SignalSample;
    use crate::rfmath::rssi_to_quality;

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
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8 =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) != 0 }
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

    unsafe fn nsstring_from_str(s: &str) -> *mut c_void {
        let ns_cls = unsafe { cls("NSString") };
        if ns_cls.is_null() {
            return std::ptr::null_mut();
        }
        let c = CString::new(s).unwrap();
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

    unsafe fn get_cw_interface(iface_name: &str) -> *mut c_void {
        let client_cls = unsafe { cls("CWWiFiClient") };
        if client_cls.is_null() {
            return std::ptr::null_mut();
        }
        let client = unsafe { msg0_ptr(client_cls, "sharedWiFiClient") };
        if client.is_null() {
            return std::ptr::null_mut();
        }
        if !iface_name.is_empty() && iface_name != "auto" {
            let ns_name = unsafe { nsstring_from_str(iface_name) };
            let iface = unsafe { msg1_ptr(client, "interfaceWithName:", ns_name) };
            if !iface.is_null() {
                return iface;
            }
        }
        unsafe { msg0_ptr(client, "interface") }
    }

    fn channel_band_label(band: isize, ch: i32) -> &'static str {
        match band {
            1 => "2.4GHz",
            2 => "5GHz",
            3 => "6GHz",
            _ if ch > 14 => "5GHz",
            _ => "2.4GHz",
        }
    }

    fn channel_width_label(width: isize) -> &'static str {
        match width {
            1 => "20MHz",
            2 => "40MHz",
            3 => "80MHz",
            4 => "160MHz",
            _ => "20MHz",
        }
    }

    pub fn list_interfaces() -> Vec<String> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut out = Vec::new();
            let client_cls = cls("CWWiFiClient");
            let client = msg0_ptr(client_cls, "sharedWiFiClient");
            let names = msg0_ptr(client, "interfaceNames");
            if !names.is_null() {
                let count = msg0_usize(names, "count");
                for i in 0..count {
                    let item = msg1_usize_ptr(names, "objectAtIndex:", i);
                    if let Some(s) = nsstring_to_string(item) {
                        if !s.is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
            objc_autoreleasePoolPop(pool);
            out.sort();
            out
        }
    }

    pub fn poll_connected_link(iface_name: &str) -> Option<SignalSample> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let result = (|| {
                let iface = get_cw_interface(iface_name);
                if iface.is_null() || !msg0_bool(iface, "powerOn") {
                    return None;
                }
                let rssi = msg0_isize(iface, "rssiValue") as f64;
                if rssi == 0.0 || rssi < -110.0 || rssi > -5.0 {
                    return None;
                }
                let mut noise = msg0_isize(iface, "noiseMeasurement") as f64;
                if noise == 0.0 || noise > -20.0 {
                    noise = -95.0;
                }
                let real_iface = nsstring_to_string(msg0_ptr(iface, "interfaceName"))
                    .unwrap_or_else(|| iface_name.to_string());
                let chan_obj = msg0_ptr(iface, "wlanChannel");
                let ch = msg0_isize(chan_obj, "channelNumber") as i32;
                let band_num = msg0_isize(chan_obj, "channelBand");
                let band = channel_band_label(band_num, ch);
                let freq = channel_to_freq_mhz(ch, band);

                let raw_ssid = nsstring_to_string(msg0_ptr(iface, "ssid")).unwrap_or_default();
                let raw_bssid = nsstring_to_string(msg0_ptr(iface, "bssid"))
                    .unwrap_or_default()
                    .to_lowercase();

                let bssid = if !raw_bssid.is_empty() && !is_redacted(&raw_bssid) {
                    raw_bssid
                } else {
                    format!("mac:{real_iface}:connected:ch{ch}")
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
                    rssi,
                    noise,
                    link_quality: rssi_to_quality(rssi),
                    csi: Vec::new(),
                    source_node: "local".to_string(),
                })
            })();
            objc_autoreleasePoolPop(pool);
            result
        }
    }

    pub fn scan_nearby_aps(iface_name: &str) -> Vec<SignalSample> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut samples = Vec::new();
            let iface = get_cw_interface(iface_name);
            if !iface.is_null() && msg0_bool(iface, "powerOn") {
                let mut err_ptr: *mut c_void = std::ptr::null_mut();
                let scan_fn: unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> *mut c_void = transmute(objc_msgSend as *const ());
                let set = scan_fn(
                    iface,
                    sel("scanForNetworksWithName:error:"),
                    std::ptr::null_mut(),
                    &mut err_ptr,
                );
                if !set.is_null() {
                    let arr = msg0_ptr(set, "allObjects");
                    let count = msg0_usize(arr, "count");
                    let mut raw_list: Vec<(i32, &str, &str, isize, String, String, f64, f64)> =
                        Vec::with_capacity(count);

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
                        if noise == 0.0 || noise > -20.0 {
                            noise = -95.0;
                        }
                        let chan_obj = msg0_ptr(net, "wlanChannel");
                        let ch = msg0_isize(chan_obj, "channelNumber") as i32;
                        let band = channel_band_label(msg0_isize(chan_obj, "channelBand"), ch);
                        let width = channel_width_label(msg0_isize(chan_obj, "channelWidth"));
                        let beacon = msg0_isize(net, "beaconInterval");
                        let raw_ssid = nsstring_to_string(msg0_ptr(net, "ssid")).unwrap_or_default();
                        let raw_bssid = nsstring_to_string(msg0_ptr(net, "bssid"))
                            .unwrap_or_default()
                            .to_lowercase();
                        raw_list.push((ch, band, width, beacon, raw_ssid, raw_bssid, rssi, noise));
                    }

                    // Sort deterministically by channel, width, beacon interval, strongest RSSI.
                    raw_list.sort_by(|a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.2.cmp(b.2))
                            .then_with(|| a.3.cmp(&b.3))
                            .then_with(|| b.6.total_cmp(&a.6))
                    });

                    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
                    for (ch, band, width, beacon, raw_ssid, raw_bssid, rssi, noise) in raw_list {
                        let freq = channel_to_freq_mhz(ch, band);
                        let gkey = format!("ch{ch}-{band}-{width}-b{beacon}");
                        let rank = groups.entry(gkey.clone()).or_insert(0);
                        *rank += 1;
                        let idx = *rank;

                        let bssid = if !raw_bssid.is_empty() && !is_redacted(&raw_bssid) {
                            raw_bssid
                        } else {
                            format!("mac:{gkey}:{idx}").to_lowercase()
                        };
                        let ssid = if !raw_ssid.is_empty() && !is_redacted(&raw_ssid) {
                            raw_ssid
                        } else if idx > 1 {
                            format!("AP Ch{ch} ({band} {width}) #{idx}")
                        } else {
                            format!("AP Ch{ch} ({band} {width})")
                        };

                        samples.push(SignalSample {
                            bssid,
                            ssid,
                            channel: ch,
                            freq_mhz: freq,
                            rssi,
                            noise,
                            link_quality: rssi_to_quality(rssi),
                            csi: Vec::new(),
                            source_node: "local".to_string(),
                        });
                    }
                }
            }
            objc_autoreleasePoolPop(pool);
            samples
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
        assert_eq!(samples[1].channel, 10);
        assert_eq!(samples[1].rssi, -36.0);
        assert_eq!(samples[2].bssid, "aa:bb:cc:11:22:33");
        assert_eq!(samples[2].ssid, "Studio5G");
    }

    #[test]
    fn test_parse_preferred_ssids() {
        let raw = "Preferred networks on en0:\n\tloudest\n\tThe Shop\n\t<redacted>\n\tloudest\n";
        let got = parse_preferred_ssids(raw);
        assert_eq!(got, vec!["loudest".to_string(), "The Shop".to_string()]);
    }
}
