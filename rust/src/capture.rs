use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_SAMPLES_PER_FRAME: usize = 256;
const MAX_SCAN_SAMPLES: usize = 512;
const MAX_MLO_LINKS: usize = 16;
const MAX_PROC_IFACES: usize = 64;
const MAX_CSI_SUBCARRIERS: usize = 512;
const MAX_CSI_AMPLITUDE: f64 = 1_000_000.0;
const MAX_UDP_PACKET_BYTES: usize = 65_535;
const MAX_UDP_PACKETS_PER_SEC: u64 = 500;
const MAX_CMD_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;

#[cfg(unix)]
unsafe extern "C" {
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Runs an external command with a sanitized environment, isolated process group,
/// wall-clock timeout, and bounded stdout/stderr capture.
/// Kills the entire child process group and reaps the child if it exceeds `timeout`.
pub fn run_command_with_timeout(
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<Output> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/sbin:/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                setpgid(0, 0);
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn()?;
    let child_pid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stdout_pipe {
            let _ = p.take(MAX_CMD_OUTPUT_BYTES).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stderr_pipe {
            let _ = p.take(MAX_CMD_OUTPUT_BYTES).read_to_end(&mut buf);
        }
        buf
    });

    let kill_child_group = |child: &mut std::process::Child| {
        #[cfg(unix)]
        {
            const SIGKILL: i32 = 9;
            if child_pid > 0 && child_pid <= i32::MAX as u32 {
                unsafe {
                    kill(-(child_pid as i32), SIGKILL);
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = out_handle.join().unwrap_or_default();
                let stderr = err_handle.join().unwrap_or_default();
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_child_group(&mut child);
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("{prog} timed out after {}ms", timeout.as_millis()),
                    ));
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::sleep(rem.min(Duration::from_millis(15)));
            }
            Err(e) => {
                kill_child_group(&mut child);
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(e);
            }
        }
    }
}

/// Normalizes an untrusted Wi-Fi generation string against the canonical Wi-Fi 1..8 allowlist.
pub fn normalize_wifi_gen(raw: &str) -> String {
    let clean = sanitize_untrusted_text(raw, 24);
    match clean.as_str() {
        "Wi-Fi 1" | "Wi-Fi 2" | "Wi-Fi 3" | "Wi-Fi 4" | "Wi-Fi 5" | "Wi-Fi 6" | "Wi-Fi 6E"
        | "Wi-Fi 7" | "Wi-Fi 8" => clean,
        _ => String::new(),
    }
}

/// Validates strict network interface syntax (IFNAMSIZ <= 15, leading alphanumeric,
/// no path separators, traversal sequences, NUL bytes, whitespace, or leading dashes).
pub fn is_valid_interface_name(iface: &str) -> bool {
    let name = iface.trim();
    if name.is_empty() || name.len() > 15 || name.contains("..") {
        return false;
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates a UDP bind/listen address (`:port`, `ip:port`, `[ipv6]:port`, or `localhost:port`)
/// without performing DNS resolution.
pub fn is_valid_udp_addr(addr: &str) -> bool {
    let trimmed = addr.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return false;
    };
    if port_str.is_empty() || port_str.parse::<u16>().is_err() {
        return false;
    }
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.starts_with('[') || host.ends_with(']') {
        let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        return inner.parse::<Ipv6Addr>().is_ok();
    }
    if host.contains(':') {
        return false;
    }
    host.parse::<Ipv4Addr>().is_ok()
}

/// Checks that a candidate binary is an absolute path to a regular, executable file
/// whose ancestor directories (both original and canonical) are trusted and non-writable
/// by group/others, and is not group- or world-writable itself.
pub fn is_trusted_executable_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        let my_uid = unsafe { geteuid() };
        let allowed_uid = |uid: u32| uid == 0 || uid == my_uid;

        let check_ancestors = |target: &Path| -> bool {
            let mut cur = target.parent();
            let mut depth = 0usize;
            while let Some(dir) = cur {
                let Ok(dmeta) = fs::metadata(dir) else {
                    return false;
                };
                if !dmeta.is_dir() || !allowed_uid(dmeta.uid()) {
                    return false;
                }
                let dmode = dmeta.permissions().mode();
                let sticky = (dmode & 0o1000) != 0;
                if (dmode & 0o022) != 0 && (depth == 0 || !sticky) {
                    return false;
                }
                depth += 1;
                let next = dir.parent();
                if next == Some(dir) {
                    break;
                }
                cur = next;
            }
            depth > 0
        };

        if !check_ancestors(path) {
            return false;
        }
        let Ok(canon) = fs::canonicalize(path) else {
            return false;
        };
        let Ok(meta) = fs::metadata(&canon) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let mode = meta.permissions().mode();
        if (mode & 0o111) == 0 || (mode & 0o022) != 0 || !allowed_uid(meta.uid()) {
            return false;
        }
        check_ancestors(&canon)
    }
    #[cfg(not(unix))]
    {
        let Ok(canon) = fs::canonicalize(path) else {
            return false;
        };
        let Ok(meta) = fs::metadata(&canon) else {
            return false;
        };
        meta.is_file()
    }
}

/// Resolves the first trusted system binary from a fixed list of absolute paths
/// and returns its canonical path so callers execute the exact verified target.
pub fn resolve_trusted_binary(candidates: &[&str]) -> Option<String> {
    for &cand in candidates {
        let p = Path::new(cand);
        if is_trusted_executable_path(p) {
            if let Ok(canon) = fs::canonicalize(p) {
                if let Some(s) = canon.to_str() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

const TRUSTED_IW_PATHS: &[&str] = &["/usr/sbin/iw", "/sbin/iw", "/usr/bin/iw", "/bin/iw"];
const TRUSTED_NMCLI_PATHS: &[&str] = &["/usr/bin/nmcli", "/bin/nmcli", "/usr/sbin/nmcli", "/sbin/nmcli"];

/// Strips ASCII control characters and bounds untrusted external labels (SSIDs, nodes, BSSIDs).
pub fn sanitize_untrusted_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| c >= ' ' && c != '\x7f')
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

use crate::model::{
    Anchor, Floorplan, Point2D, SignalFrame, SignalSample, SimPerson, SimulatorState, SourceMode,
    now_ms,
};
use crate::rfmath::{
    clamp, dist, freq_mhz_to_channel, fresnel_excess_path, predict_rssi, round1, round2,
    rssi_to_quality, wall_attenuation_along_ray,
};

/// Discovers wireless network interfaces on the active OS (Linux sysfs or macOS CoreWLAN).
pub fn detect_wireless_interfaces() -> Vec<String> {
    if cfg!(target_os = "macos") {
        return crate::macos_wifi::detect_macos_wireless_interfaces();
    }
    detect_linux_wireless_interfaces()
}

/// Checks whether a Linux interface under `sys_net_dir` (normally `/sys/class/net`)
/// is a real IEEE 802.11 Wi-Fi interface and NOT Ethernet, loopback, bridge, or virtual.
pub fn is_linux_sysfs_wifi(sys_net_dir: &Path, iface: &str) -> bool {
    let name = iface.trim();
    if !is_valid_interface_name(name) || name == "lo" {
        return false;
    }
    let base = sys_net_dir.join(name);
    if !base.exists() {
        return false;
    }
    if let Ok(uevent) = fs::read_to_string(base.join("uevent")) {
        for line in uevent.lines() {
            if let Some(devtype) = line.trim().strip_prefix("DEVTYPE=") {
                let dt = devtype.trim().to_ascii_lowercase();
                if dt == "wlan" {
                    return true;
                }
                if matches!(
                    dt.as_str(),
                    "bridge" | "vlan" | "bond" | "wwan" | "dsa" | "veth" | "tun" | "tap" | "dummy" | "wireguard"
                ) {
                    return false;
                }
            }
        }
    }
    base.join("wireless").exists() || base.join("phy80211").exists()
}

fn classify_linux_non_wifi(sys_net_dir: &Path, iface: &str) -> String {
    if !is_valid_interface_name(iface) {
        return "invalid interface name".to_string();
    }
    let base = sys_net_dir.join(iface);
    if base.exists() {
        if let Ok(uevent) = fs::read_to_string(base.join("uevent")) {
            for line in uevent.lines() {
                if let Some(devtype) = line.trim().strip_prefix("DEVTYPE=") {
                    let dt = devtype.trim();
                    if !dt.is_empty() {
                        return format!("non-wireless ({dt})");
                    }
                }
            }
        }
        if let Ok(t) = fs::read_to_string(base.join("type")) {
            match t.trim() {
                "772" => return "loopback".to_string(),
                "1" => return "Ethernet".to_string(),
                _ => {}
            }
        }
        return "non-wireless".to_string();
    }
    let low = iface.to_ascii_lowercase();
    if low.starts_with("eth") || low.starts_with("enp") || low.starts_with("eno") || low.starts_with("ens") {
        "Ethernet".to_string()
    } else if low == "lo" {
        "loopback".to_string()
    } else {
        "not a Wi-Fi interface".to_string()
    }
}

/// Discovers verified Wi-Fi interfaces under a sysfs net directory (excluding Ethernet).
pub fn detect_linux_wireless_interfaces_in(sys_net_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(sys_net_dir) else {
        return Vec::new();
    };
    let mut ifaces = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_linux_sysfs_wifi(sys_net_dir, &name) {
            ifaces.push(name);
        }
    }
    ifaces.sort_by(|a, b| {
        let rank = |s: &str| -> u8 {
            let low = s.to_ascii_lowercase();
            if low.starts_with("p2p") || low.starts_with("mon") || low.starts_with("ap") {
                1
            } else {
                0
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
    });
    ifaces
}

/// Validates that a requested (or auto-selected) Linux interface under `sys_net_dir`
/// is a Wi-Fi interface and NOT Ethernet or another wired/virtual device.
pub fn validate_linux_wifi_interface_in(sys_net_dir: &Path, requested: &str) -> Result<String, String> {
    let req = requested.trim();
    let wifi_ifaces = detect_linux_wireless_interfaces_in(sys_net_dir);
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
            "no Wi-Fi interface detected on Linux (Ethernet interfaces cannot scan Wi-Fi RF)"
                .to_string(),
        );
    }

    if !is_valid_interface_name(req) {
        return Err("invalid Wi-Fi interface name".to_string());
    }

    if is_linux_sysfs_wifi(sys_net_dir, req) {
        return Ok(req.to_string());
    }

    let kind = classify_linux_non_wifi(sys_net_dir, req);
    if kind == "not a Wi-Fi interface" {
        Err(format!(
            "interface '{req}' is not a Linux Wi-Fi interface (detected Wi-Fi: {avail_hint})"
        ))
    } else {
        Err(format!(
            "interface '{req}' is {kind}, not Wi-Fi; select a Wi-Fi interface instead (detected Wi-Fi: {avail_hint})"
        ))
    }
}

/// Discovers wireless network interfaces on Linux via /sys/class/net/*/{wireless,phy80211,uevent}.
pub fn detect_linux_wireless_interfaces() -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    detect_linux_wireless_interfaces_in(Path::new("/sys/class/net"))
}

/// Validates that the requested (or auto-selected) Linux interface is Wi-Fi and NOT Ethernet.
pub fn validate_linux_wifi_interface(requested: &str) -> Result<String, String> {
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "Linux Wi-Fi capture requires Linux (current OS: {})",
            std::env::consts::OS
        ));
    }
    validate_linux_wifi_interface_in(Path::new("/sys/class/net"), requested)
}

/// Validates a user-requested interface for a capture mode on the current OS so Ethernet
/// or syntactically invalid interfaces are rejected cleanly before switching capture sources.
pub fn validate_source_wifi_interface(mode: SourceMode, iface: &str) -> Result<String, String> {
    let trimmed = iface.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") && !is_valid_interface_name(trimmed)
    {
        return Err("invalid Wi-Fi interface name".to_string());
    }
    match mode {
        SourceMode::MacOSWifi if cfg!(target_os = "macos") => {
            crate::macos_wifi::validate_macos_wifi_interface(trimmed)
        }
        SourceMode::LinuxIW | SourceMode::LinuxProc if cfg!(target_os = "linux") => {
            validate_linux_wifi_interface(trimmed)
        }
        _ => Ok(trimmed.to_string()),
    }
}

#[derive(Debug, Clone)]
pub struct SourceHealth {
    pub healthy: bool,
    pub message: String,
    pub iface_name: String,
    pub connected_ssid: String,
    pub known_ssids: Vec<String>,
    pub ssid_redacted: bool,
}

impl Default for SourceHealth {
    fn default() -> Self {
        Self {
            healthy: false,
            message: "initializing".to_string(),
            iface_name: String::new(),
            connected_ssid: String::new(),
            known_ssids: Vec::new(),
            ssid_redacted: false,
        }
    }
}

fn wifi_gen_from_rank(rank: u8, freq_mhz: i32) -> String {
    match rank {
        8 => "Wi-Fi 8".to_string(),
        7 => "Wi-Fi 7".to_string(),
        6 => {
            if (5925..=7125).contains(&freq_mhz) {
                "Wi-Fi 6E".to_string()
            } else {
                "Wi-Fi 6".to_string()
            }
        }
        5 => {
            if (2400..3000).contains(&freq_mhz) {
                "Wi-Fi 4".to_string()
            } else {
                "Wi-Fi 5".to_string()
            }
        }
        4 => "Wi-Fi 4".to_string(),
        3 => {
            if (5925..=7125).contains(&freq_mhz) {
                "Wi-Fi 6E".to_string()
            } else if freq_mhz >= 5000 {
                "Wi-Fi 2".to_string()
            } else {
                "Wi-Fi 3".to_string()
            }
        }
        2 => "Wi-Fi 2".to_string(),
        1 => "Wi-Fi 1".to_string(),
        _ => String::new(),
    }
}

fn wifi_gen_rank(wifi_gen: &str) -> u8 {
    match wifi_gen {
        "Wi-Fi 8" => 80,
        "Wi-Fi 7" => 70,
        "Wi-Fi 6E" => 65,
        "Wi-Fi 6" => 60,
        "Wi-Fi 5" => 50,
        "Wi-Fi 4" => 40,
        "Wi-Fi 3" => 30,
        "Wi-Fi 2" => 20,
        "Wi-Fi 1" => 10,
        _ => 0,
    }
}

fn is_legacy_ofdm_rate(mbps: f64) -> bool {
    const OFDM_RATES: [f64; 8] = [6.0, 9.0, 12.0, 18.0, 24.0, 36.0, 48.0, 54.0];
    OFDM_RATES.iter().any(|&r| (mbps - r).abs() <= 0.05)
}

fn is_legacy_dsss_rate(mbps: f64) -> bool {
    const DSSS_RATES: [f64; 4] = [1.0, 2.0, 5.5, 11.0];
    DSSS_RATES.iter().any(|&r| (mbps - r).abs() <= 0.05)
}

fn scan_legacy_rate_flags(trimmed: &str) -> (bool, bool) {
    let low = trimmed.to_ascii_lowercase();
    let rest = if let Some(v) = low.strip_prefix("supported rates:") {
        v
    } else if let Some(v) = low.strip_prefix("extended supported rates:") {
        v
    } else {
        return (false, false);
    };
    let mut has_ofdm = false;
    let mut has_dsss = false;
    for tok in rest.split_whitespace() {
        let clean = tok.trim_end_matches('*');
        if let Ok(rate) = clean.parse::<f64>() {
            if is_legacy_ofdm_rate(rate) {
                has_ofdm = true;
            } else if is_legacy_dsss_rate(rate) {
                has_dsss = true;
            }
        }
    }
    (has_ofdm, has_dsss)
}

fn detect_iw_scan_gen_rank(trimmed: &str) -> u8 {
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("uhr capabilities")
        || low.starts_with("uhr operation")
        || low.starts_with("uhr mac capabilities")
        || low.starts_with("uhr phy capabilities")
        || low.starts_with("elr capabilities")
        || low.starts_with("npca:")
        || low.starts_with("npca ")
    {
        8
    } else if low.starts_with("eht capabilities")
        || low.starts_with("eht operation")
        || low.starts_with("eht mac capabilities")
        || low.starts_with("eht phy capabilities")
        || low.starts_with("multi-link:")
    {
        7
    } else if low.starts_with("he capabilities")
        || low.starts_with("he operation")
        || low.starts_with("he mac capabilities")
        || low.starts_with("he phy capabilities")
    {
        6
    } else if low.starts_with("vht capabilities") || low.starts_with("vht operation") {
        5
    } else if low.starts_with("ht capabilities") || low.starts_with("ht operation") {
        4
    } else if low.starts_with("erp:") {
        3
    } else {
        0
    }
}

fn detect_iw_bitrate_gen_rank(line: &str) -> u8 {
    let mut best = 0u8;
    for tok in line.split_whitespace() {
        let u = tok.to_ascii_uppercase();
        if u.starts_with("UHR-MCS") || u.starts_with("UHR-NSS") {
            return 8;
        } else if u.starts_with("EHT-MCS") || u.starts_with("EHT-NSS") || u == "320MHZ" {
            best = best.max(7);
        } else if u.starts_with("HE-MCS") || u.starts_with("HE-NSS") {
            best = best.max(6);
        } else if u.starts_with("VHT-MCS") || u.starts_with("VHT-NSS") {
            best = best.max(5);
        } else if u == "MCS" {
            best = best.max(4);
        }
    }
    best
}

fn parse_iw_legacy_bitrate_flags(trimmed: &str) -> (bool, bool) {
    let rest = if let Some(v) = trimmed.strip_prefix("tx bitrate:") {
        v
    } else if let Some(v) = trimmed.strip_prefix("rx bitrate:") {
        v
    } else {
        return (false, false);
    };
    let Some(first) = rest.split_whitespace().next() else {
        return (false, false);
    };
    let Ok(rate) = first.parse::<f64>() else {
        return (false, false);
    };
    (is_legacy_ofdm_rate(rate), is_legacy_dsss_rate(rate))
}

fn resolve_legacy_rank(gen_rank: u8, saw_ofdm: bool, saw_dsss: bool, freq_mhz: i32) -> u8 {
    if gen_rank > 0 {
        return gen_rank;
    }
    if (5925..=7125).contains(&freq_mhz) {
        return 6;
    }
    if freq_mhz >= 5000 && (saw_ofdm || saw_dsss) {
        2
    } else if saw_ofdm {
        3
    } else if saw_dsss {
        1
    } else {
        0
    }
}

fn is_hidden_iw_ssid(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.is_empty() || trimmed.replace("\\x00", "").trim().is_empty()
}

fn extract_inline_freq_signal(trimmed: &str) -> (Option<i32>, Option<f64>) {
    let mut freq = None;
    let mut sig = None;
    if let Some(pos) = trimmed.find("freq:") {
        let rest = &trimmed[pos + 5..];
        if let Some(tok) = rest.split_whitespace().next() {
            if let Ok(f) = tok.parse::<f64>() {
                if f.is_finite() && (2000.0..=10_000.0).contains(&f) {
                    freq = Some(f.round() as i32);
                }
            }
        }
    }
    if let Some(pos) = trimmed.find("signal:") {
        let rest = &trimmed[pos + 7..];
        if let Some(tok) = rest.split_whitespace().next() {
            if let Ok(s) = tok.parse::<f64>() {
                if s.is_finite() && (-120.0..=0.0).contains(&s) {
                    sig = Some(s);
                }
            }
        }
    }
    (freq, sig)
}

fn extract_link_bssid(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with("Link ") {
        return None;
    }
    let idx = trimmed.find("BSSID")?;
    let after = trimmed[idx + 5..].trim_start_matches(|c: char| c.is_whitespace() || c == ':');
    let mac: String = after.chars().take(17).collect::<String>().to_lowercase();
    if is_mac_address(&mac) {
        Some(mac)
    } else {
        None
    }
}

/// Parses output from `iw dev <iface> scan` or `iw dev <iface> scan dump` across
/// 2.4 GHz, 5 GHz, and 6 GHz bands (Wi-Fi 1 through Wi-Fi 8).
pub fn parse_iw_scan(raw: &str, source_node: &str) -> Vec<SignalSample> {
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let mut samples = Vec::new();
    let mut cur: Option<SignalSample> = None;
    let mut has_rssi = false;
    let mut cur_gen_rank: u8 = 0;
    let mut saw_ofdm_legacy = false;
    let mut saw_dsss_legacy = false;

    let flush = |cur: &mut Option<SignalSample>,
                 has_rssi: &mut bool,
                 gen_rank: &mut u8,
                 saw_ofdm: &mut bool,
                 saw_dsss: &mut bool,
                 out: &mut Vec<SignalSample>| {
        if let Some(mut s) = cur.take() {
            if !s.bssid.is_empty() && *has_rssi && out.len() < MAX_SCAN_SAMPLES {
                if s.channel == 0 && s.freq_mhz > 0 {
                    s.channel = freq_mhz_to_channel(s.freq_mhz);
                }
                if s.ssid.is_empty() {
                    s.ssid = "<hidden>".to_string();
                }
                let final_rank = resolve_legacy_rank(*gen_rank, *saw_ofdm, *saw_dsss, s.freq_mhz);
                if final_rank > 0 {
                    s.wifi_gen = wifi_gen_from_rank(final_rank, s.freq_mhz);
                }
                s.noise = -95.0;
                s.link_quality = rssi_to_quality(s.rssi);
                out.push(s);
            }
        }
        *has_rssi = false;
        *gen_rank = 0;
        *saw_ofdm = false;
        *saw_dsss = false;
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("BSS ") {
            let bssid: String = rest
                .trim_start()
                .chars()
                .take(17)
                .collect::<String>()
                .to_lowercase();
            if is_mac_address(&bssid) {
                flush(
                    &mut cur,
                    &mut has_rssi,
                    &mut cur_gen_rank,
                    &mut saw_ofdm_legacy,
                    &mut saw_dsss_legacy,
                    &mut samples,
                );
                cur = Some(SignalSample {
                    bssid,
                    ssid: String::new(),
                    channel: 0,
                    freq_mhz: 0,
                    wifi_gen: String::new(),
                    rssi: -95.0,
                    noise: -95.0,
                    link_quality: 0.0,
                    csi: Vec::new(),
                    source_node: node.to_string(),
                });
                continue;
            }
        }

        let Some(ref mut s) = cur else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("freq:") {
            if let Ok(freq) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                if freq.is_finite() && (2000.0..=10_000.0).contains(&freq) {
                    s.freq_mhz = freq.round() as i32;
                }
            }
        } else if let Some(v) = trimmed.strip_prefix("signal:") {
            if let Ok(sig) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                if sig.is_finite() && (-120.0..=0.0).contains(&sig) {
                    s.rssi = sig;
                    has_rssi = true;
                }
            }
        } else if let Some(v) = trimmed.strip_prefix("SSID:") {
            let clean = sanitize_untrusted_text(v, 64);
            s.ssid = if is_hidden_iw_ssid(&clean) {
                String::new()
            } else {
                clean
            };
        } else if let Some(v) = trimmed.strip_prefix("DS Parameter set: channel") {
            if let Ok(ch) = v.trim().split_whitespace().next().unwrap_or("").parse::<i32>() {
                s.channel = ch;
            }
        } else if let Some(v) = trimmed.strip_prefix("* primary channel:") {
            if s.channel == 0 {
                if let Ok(ch) = v.trim().split_whitespace().next().unwrap_or("").parse::<i32>() {
                    s.channel = ch;
                }
            }
        } else {
            let r = detect_iw_scan_gen_rank(trimmed);
            if r > cur_gen_rank {
                cur_gen_rank = r;
            }
            let (ofdm, dsss) = scan_legacy_rate_flags(trimmed);
            saw_ofdm_legacy |= ofdm;
            saw_dsss_legacy |= dsss;
        }
    }
    flush(
        &mut cur,
        &mut has_rssi,
        &mut cur_gen_rank,
        &mut saw_ofdm_legacy,
        &mut saw_dsss_legacy,
        &mut samples,
    );
    dedup_samples(samples)
}

/// Parses output from `iw dev <iface> link`, supporting legacy single-link (Wi-Fi 1-6E)
/// and Wi-Fi 7/8 (802.11be/bn) MLO multi-link associations across 2.4/5/6 GHz.
pub fn parse_iw_link_samples(raw: &str, source_node: &str) -> Result<Vec<SignalSample>, String> {
    if raw.trim_start().starts_with("Not connected.") {
        return Err("interface not connected to an AP".to_string());
    }
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };

    #[derive(Default)]
    struct LinkAccum {
        bssid: String,
        freq_mhz: i32,
        rssi: f64,
        has_rssi: bool,
        gen_rank: u8,
        legacy_ofdm: bool,
        legacy_dsss: bool,
    }

    let mut root_bssid = String::new();
    let mut root_ssid = String::new();
    let mut is_mld = false;
    let mut single = LinkAccum::default();
    let mut mlo_links: Vec<LinkAccum> = Vec::new();
    let mut cur_mlo: Option<LinkAccum> = None;
    let mut skip_mlo = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Connected to ") {
            let mac: String = rest
                .trim_start()
                .chars()
                .take(17)
                .collect::<String>()
                .to_lowercase();
            if is_mac_address(&mac) {
                root_bssid = mac;
            }
        } else if trimmed.starts_with("MLD addr:") {
            is_mld = true;
        } else if let Some(v) = trimmed.strip_prefix("SSID:") {
            let clean = sanitize_untrusted_text(v, 64);
            root_ssid = if is_hidden_iw_ssid(&clean) {
                String::new()
            } else {
                clean
            };
        } else if let Some(mac) = extract_link_bssid(trimmed) {
            if let Some(prev) = cur_mlo.take() {
                if mlo_links.len() < MAX_MLO_LINKS {
                    mlo_links.push(prev);
                }
            }
            if mlo_links.len() < MAX_MLO_LINKS {
                let mut acc = LinkAccum {
                    bssid: mac,
                    ..Default::default()
                };
                let (inline_freq, inline_sig) = extract_inline_freq_signal(trimmed);
                if let Some(f) = inline_freq {
                    acc.freq_mhz = f;
                }
                if let Some(s) = inline_sig {
                    acc.rssi = s;
                    acc.has_rssi = true;
                }
                cur_mlo = Some(acc);
                skip_mlo = false;
            } else {
                cur_mlo = None;
                skip_mlo = true;
            }
        } else {
            if skip_mlo {
                continue;
            }
            let target = cur_mlo.as_mut().unwrap_or(&mut single);
            if let Some(v) = trimmed.strip_prefix("freq:") {
                if let Ok(f) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                    if f.is_finite() && (2000.0..=10_000.0).contains(&f) {
                        target.freq_mhz = f.round() as i32;
                    }
                }
            } else if let Some(v) = trimmed.strip_prefix("signal:") {
                if let Ok(sig) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                    if sig.is_finite() && (-120.0..=0.0).contains(&sig) {
                        target.rssi = sig;
                        target.has_rssi = true;
                    }
                }
            } else if trimmed.starts_with("tx bitrate:") || trimmed.starts_with("rx bitrate:") {
                let r = detect_iw_bitrate_gen_rank(trimmed);
                if r > 0 {
                    target.gen_rank = target.gen_rank.max(r);
                } else {
                    let (ofdm, dsss) = parse_iw_legacy_bitrate_flags(trimmed);
                    target.legacy_ofdm |= ofdm;
                    target.legacy_dsss |= dsss;
                }
            }
        }
    }
    if let Some(prev) = cur_mlo.take() {
        if mlo_links.len() < MAX_MLO_LINKS {
            mlo_links.push(prev);
        }
    }

    let ssid = if root_ssid.is_empty() {
        "<connected>".to_string()
    } else {
        root_ssid
    };

    let mut out = Vec::new();
    for lk in mlo_links {
        if !lk.bssid.is_empty() && lk.has_rssi {
            let base_rank = resolve_legacy_rank(lk.gen_rank, lk.legacy_ofdm, lk.legacy_dsss, lk.freq_mhz);
            let rank = base_rank.max(if is_mld { 7 } else { 0 });
            out.push(SignalSample {
                bssid: lk.bssid,
                ssid: ssid.clone(),
                channel: freq_mhz_to_channel(lk.freq_mhz),
                freq_mhz: lk.freq_mhz,
                wifi_gen: wifi_gen_from_rank(rank, lk.freq_mhz),
                rssi: lk.rssi,
                noise: -95.0,
                link_quality: rssi_to_quality(lk.rssi),
                csi: Vec::new(),
                source_node: node.to_string(),
            });
        }
    }

    if !out.is_empty() {
        return Ok(out);
    }

    if root_bssid.is_empty() || !single.has_rssi {
        return Err("incomplete iw link output".to_string());
    }
    let base_rank = resolve_legacy_rank(
        single.gen_rank,
        single.legacy_ofdm,
        single.legacy_dsss,
        single.freq_mhz,
    );
    let rank = base_rank.max(if is_mld { 7 } else { 0 });
    Ok(vec![SignalSample {
        bssid: root_bssid,
        ssid,
        channel: freq_mhz_to_channel(single.freq_mhz),
        freq_mhz: single.freq_mhz,
        wifi_gen: wifi_gen_from_rank(rank, single.freq_mhz),
        rssi: single.rssi,
        noise: -95.0,
        link_quality: rssi_to_quality(single.rssi),
        csi: Vec::new(),
        source_node: node.to_string(),
    }])
}

/// Parses output from `iw dev <iface> link`, returning the primary connected link.
#[allow(dead_code)]
pub fn parse_iw_link(raw: &str, source_node: &str) -> Result<SignalSample, String> {
    parse_iw_link_samples(raw, source_node).map(|mut v| v.remove(0))
}

/// Parses output from `nmcli -t -e no -f BSSID,SSID,CHAN,FREQ,SIGNAL dev wifi list`.
pub fn parse_nmcli(raw: &str, source_node: &str) -> Vec<SignalSample> {
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let mut samples = Vec::new();
    for line in raw.lines() {
        if samples.len() >= MAX_SCAN_SAMPLES {
            break;
        }
        let line = line.trim();
        let bytes = line.as_bytes();
        if bytes.len() < 18 || bytes[17] != b':' {
            continue;
        }
        let Ok(raw_mac) = std::str::from_utf8(&bytes[..17]) else {
            continue;
        };
        let bssid = raw_mac.to_ascii_lowercase();
        if !is_mac_address(&bssid) {
            continue;
        }
        let rest: Vec<&str> = line[18..].split(':').collect();
        if rest.len() < 4 {
            continue;
        }
        let n = rest.len();
        let Ok(sig_pct) = rest[n - 1].trim().parse::<f64>() else {
            continue;
        };
        let freq = rest[n - 2]
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0);
        let mut ch = rest[n - 3].trim().parse::<i32>().unwrap_or(0);
        let mut ssid = sanitize_untrusted_text(&rest[..n - 3].join(":"), 64);
        if ssid.is_empty() {
            ssid = "<hidden>".to_string();
        }
        let rssi = -95.0 + (clamp(sig_pct, 0.0, 100.0) / 100.0) * 60.0;
        if ch == 0 && freq > 0 {
            ch = freq_mhz_to_channel(freq);
        }
        samples.push(SignalSample {
            bssid,
            ssid,
            channel: ch,
            freq_mhz: freq,
            wifi_gen: String::new(),
            rssi,
            noise: -95.0,
            link_quality: clamp(sig_pct / 100.0, 0.0, 1.0),
            csi: Vec::new(),
            source_node: node.to_string(),
        });
    }
    dedup_samples(samples)
}

fn is_placeholder_ssid(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t == "<hidden>" || t == "<connected>"
}

/// Coalesces duplicate BSSID rows emitted by `iw scan dump` or `nmcli`, preserving
/// real SSIDs over `<hidden>` placeholders and retaining valid channel/frequency metadata.
pub fn dedup_samples(samples: Vec<SignalSample>) -> Vec<SignalSample> {
    let mut out: Vec<SignalSample> = Vec::with_capacity(samples.len());
    let mut idx_by_bssid: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for sm in samples {
        let key = sm.bssid.to_lowercase();
        if let Some(&idx) = idx_by_bssid.get(&key) {
            let cur = &mut out[idx];
            let cur_placeholder = is_placeholder_ssid(&cur.ssid);
            let new_placeholder = is_placeholder_ssid(&sm.ssid);
            if cur_placeholder && !new_placeholder {
                cur.ssid = sm.ssid;
            }
            if cur.freq_mhz == 0 && sm.freq_mhz > 0 {
                cur.freq_mhz = sm.freq_mhz;
            }
            if cur.channel == 0 && sm.channel > 0 {
                cur.channel = sm.channel;
            }
            if wifi_gen_rank(&sm.wifi_gen) > wifi_gen_rank(&cur.wifi_gen) {
                cur.wifi_gen = sm.wifi_gen;
            }
            // Prefer stronger RSSI only when both have equal SSID quality or new has a real SSID.
            if (!new_placeholder || cur_placeholder) && sm.rssi > cur.rssi {
                cur.rssi = sm.rssi;
                cur.link_quality = sm.link_quality;
            }
        } else {
            let idx = out.len();
            idx_by_bssid.insert(key, idx);
            out.push(sm);
        }
    }
    out
}

/// Parses Linux `/proc/net/wireless` into SignalSample records.
pub fn parse_proc_wireless(raw: &str, filter_iface: &str, source_node: &str) -> Vec<SignalSample> {
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let mut samples = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if samples.len() >= MAX_PROC_IFACES {
            break;
        }
        if idx < 2 {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let iface = sanitize_untrusted_text(lhs, 32);
        if iface.is_empty() {
            continue;
        }
        if !filter_iface.is_empty()
            && !filter_iface.eq_ignore_ascii_case("auto")
            && iface != filter_iface
        {
            continue;
        }
        let fields: Vec<&str> = rhs.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let mut link_val = fields[1].trim_end_matches('.').parse::<f64>().unwrap_or(0.0);
        if !link_val.is_finite() {
            link_val = 0.0;
        }
        let Ok(mut level_val) = fields[2].trim_end_matches('.').parse::<f64>() else {
            continue;
        };
        if !level_val.is_finite() {
            continue;
        }
        let mut noise_val = fields[3].trim_end_matches('.').parse::<f64>().unwrap_or(-95.0);
        if !noise_val.is_finite() {
            noise_val = -95.0;
        }
        // Linux WEXT encodes unsigned 8-bit dBm offsets (> 64..255) as value - 256;
        // relative 1..64 scales map onto -95..-35 dBm. Disconnected 0 or invalid -256 are skipped.
        if level_val > 64.0 && level_val <= 255.0 {
            level_val -= 256.0;
        } else if level_val > 0.0 && level_val <= 64.0 {
            level_val = -95.0 + (level_val / 64.0) * 60.0;
        }
        if level_val == 0.0 || level_val < -120.0 || level_val > -5.0 {
            continue;
        }
        if noise_val > 64.0 && noise_val <= 255.0 {
            noise_val -= 256.0;
        }
        if noise_val == 0.0 || noise_val < -120.0 || noise_val > -10.0 {
            noise_val = -95.0;
        }
        let quality = if link_val > 0.0 {
            clamp(link_val / 70.0, 0.0, 1.0)
        } else {
            rssi_to_quality(level_val)
        };
        samples.push(SignalSample {
            bssid: format!("proc:{iface}"),
            ssid: format!("{iface} (active link)"),
            channel: 0,
            freq_mhz: 0,
            wifi_gen: String::new(),
            rssi: level_val,
            noise: noise_val,
            link_quality: quality,
            csi: Vec::new(),
            source_node: node.to_string(),
        });
    }
    samples
}

/// Parses a UDP or HTTP JSON telemetry packet containing a single sample or batch `samples[]`.
pub fn parse_udp_packet(payload: &str, fallback_node: &str) -> Option<SignalFrame> {
    if payload.len() > MAX_UDP_PACKET_BYTES {
        return None;
    }
    let j = crate::json::parse(payload).ok()?;
    let raw_node = j
        .get_str("source_node")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if let Ok(sock) = fallback_node.parse::<SocketAddr>() {
                sock.ip().to_string()
            } else if fallback_node.parse::<IpAddr>().is_ok() {
                fallback_node.to_string()
            } else if let Some(rest) = fallback_node.strip_prefix('[') {
                rest.split(']')
                    .next()
                    .filter(|h| !h.is_empty())
                    .unwrap_or(fallback_node)
                    .to_string()
            } else if fallback_node.matches(':').count() == 1 {
                fallback_node
                    .split_once(':')
                    .map(|(h, _)| h.to_string())
                    .filter(|h| !h.is_empty())
                    .unwrap_or_else(|| fallback_node.to_string())
            } else {
                fallback_node.to_string()
            }
        });
    let node = sanitize_untrusted_text(&raw_node, 64);
    let node = if node.is_empty() {
        "udp-node".to_string()
    } else {
        node
    };

    let mut samples = Vec::new();
    if let Some(arr) = j.get("samples").and_then(|v| v.as_arr()) {
        for item in arr.iter().take(MAX_SAMPLES_PER_FRAME) {
            if let Some(mut sm) = SignalSample::from_json(item) {
                sm.bssid = sanitize_untrusted_text(&sm.bssid, 64).to_lowercase();
                if sm.bssid.is_empty()
                    || !sm.rssi.is_finite()
                    || sm.rssi < -120.0
                    || sm.rssi >= 0.0
                {
                    continue;
                }
                sm.ssid = sanitize_untrusted_text(&sm.ssid, 64);
                sm.wifi_gen = normalize_wifi_gen(&sm.wifi_gen);
                sm.source_node = sanitize_untrusted_text(&sm.source_node, 64);
                if sm.source_node.is_empty() {
                    sm.source_node = node.clone();
                }
                if !sm.noise.is_finite() || sm.noise == 0.0 || sm.noise < -120.0 || sm.noise > -10.0 {
                    sm.noise = -95.0;
                }
                if !(0..=10_000).contains(&sm.freq_mhz) {
                    sm.freq_mhz = 0;
                }
                if !(0..=300).contains(&sm.channel) {
                    sm.channel = 0;
                }
                if sm.channel == 0 && sm.freq_mhz > 0 {
                    sm.channel = freq_mhz_to_channel(sm.freq_mhz);
                }
                sm.csi
                    .retain(|v| v.is_finite() && *v >= 0.0 && *v <= MAX_CSI_AMPLITUDE);
                if sm.csi.len() > MAX_CSI_SUBCARRIERS {
                    sm.csi.truncate(MAX_CSI_SUBCARRIERS);
                }
                if !sm.link_quality.is_finite() || sm.link_quality == 0.0 {
                    sm.link_quality = rssi_to_quality(sm.rssi);
                } else {
                    sm.link_quality = clamp(sm.link_quality, 0.0, 1.0);
                }
                samples.push(sm);
            }
        }
    } else if let (Some(bssid), Some(rssi)) = (j.get_str("bssid"), j.get_f64("rssi")) {
        let clean_bssid = sanitize_untrusted_text(bssid, 64).to_lowercase();
        if clean_bssid.is_empty() || !rssi.is_finite() || rssi < -120.0 || rssi >= 0.0 {
            return None;
        }
        let raw_freq = j.get_i64("freq_mhz").unwrap_or(0);
        let freq = if (0..=10_000).contains(&raw_freq) {
            raw_freq as i32
        } else {
            0
        };
        let raw_ch = j.get_i64("channel").unwrap_or(0);
        let mut ch = if (0..=300).contains(&raw_ch) {
            raw_ch as i32
        } else {
            0
        };
        if ch == 0 && freq > 0 {
            ch = freq_mhz_to_channel(freq);
        }
        let mut noise = j.get_f64("noise").unwrap_or(-95.0);
        if !noise.is_finite() || noise == 0.0 || noise < -120.0 || noise > -10.0 {
            noise = -95.0;
        }
        let ssid_clean = sanitize_untrusted_text(j.get_str("ssid").unwrap_or(""), 64);
        let ssid = if ssid_clean.is_empty() {
            "csi-link".to_string()
        } else {
            ssid_clean
        };
        let csi: Vec<f64> = j
            .get("csi")
            .and_then(|v| v.as_arr())
            .map(|arr| {
                arr.iter()
                    .take(MAX_CSI_SUBCARRIERS)
                    .filter_map(|x| x.as_f64())
                    .filter(|v| v.is_finite() && *v >= 0.0 && *v <= MAX_CSI_AMPLITUDE)
                    .collect()
            })
            .unwrap_or_default();
        samples.push(SignalSample {
            bssid: clean_bssid,
            ssid,
            channel: ch,
            freq_mhz: freq,
            wifi_gen: normalize_wifi_gen(j.get_str("wifi_gen").unwrap_or("")),
            rssi,
            noise,
            link_quality: rssi_to_quality(rssi),
            csi,
            source_node: node,
        });
    }

    if samples.is_empty() {
        return None;
    }

    let iface_clean = sanitize_untrusted_text(j.get_str("interface").unwrap_or(""), 32);
    let iface = if iface_clean.is_empty() {
        "udp".to_string()
    } else {
        iface_clean
    };

    Some(SignalFrame {
        timestamp_ms: now_ms(),
        source_mode: SourceMode::UdpCsi,
        interface: iface,
        samples,
    })
}

fn is_mac_address(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 17 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if i % 3 == 2 {
            if c != b':' {
                return false;
            }
        } else if !c.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Runs the Linux `iw` / `nmcli` capture worker until `stop` becomes true.
pub fn run_linux_iw_loop(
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
    set_health(&health, false, &requested_display, "initializing Linux iw scanner");

    if !cfg!(target_os = "linux") {
        set_health(
            &health,
            false,
            &requested_display,
            &format!(
                "linux_iw requires Linux (current OS: {}); switch to MacOS CoreWLAN or Simulator mode",
                std::env::consts::OS
            ),
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    let iface = match validate_linux_wifi_interface(&iface_in) {
        Ok(valid) => valid,
        Err(msg) => {
            set_health(&health, false, &requested_display, &msg);
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
            }
            return;
        }
    };
    set_health(&health, false, &iface, &format!("initializing Linux Wi-Fi on {iface}"));

    let iw_bin = resolve_trusted_binary(TRUSTED_IW_PATHS)
        .filter(|p| run_command_with_timeout(p, &["--version"], Duration::from_secs(2)).is_ok());
    let nmcli_bin = resolve_trusted_binary(TRUSTED_NMCLI_PATHS)
        .filter(|p| run_command_with_timeout(p, &["--version"], Duration::from_secs(2)).is_ok());
    if iw_bin.is_none() && nmcli_bin.is_none() {
        set_health(
            &health,
            false,
            &iface,
            "neither 'iw' nor 'nmcli' found in trusted system paths; install with: sudo apt install iw",
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    set_health(&health, true, &iface, &format!("scanning interface {iface}"));

    struct BgScanState {
        seq: u64,
        samples: Vec<SignalSample>,
        err: Option<String>,
    }

    // Seed immediately with a fast cached dump so APs appear right away.
    let initial_seed = seed_cached_linux_scan(&iface, iw_bin.as_deref(), nmcli_bin.as_deref());
    let scan_state = Arc::new(Mutex::new(BgScanState {
        seq: if initial_seed.is_empty() { 0 } else { 1 },
        samples: initial_seed,
        err: None,
    }));

    // Run active AP rescans asynchronously so 4 Hz connected-link polling never stalls.
    let bg_stop = stop.clone();
    let bg_state = scan_state.clone();
    let bg_iface = iface.clone();
    let bg_iw_bin = iw_bin.clone();
    let bg_nmcli_bin = nmcli_bin.clone();
    thread::spawn(move || {
        let mut iw_active_permitted = bg_iw_bin.is_some();
        while !bg_stop.load(Ordering::Relaxed) {
            let res = active_linux_scan(
                &bg_iface,
                bg_iw_bin.as_deref(),
                bg_nmcli_bin.as_deref(),
                &mut iw_active_permitted,
            );
            if let Ok(mut st) = bg_state.lock() {
                match res {
                    Ok(samples) if !samples.is_empty() => {
                        st.samples = samples;
                        st.seq = st.seq.wrapping_add(1);
                        st.err = None;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        st.err = Some(e);
                    }
                }
            }
            // Wait ~3.5s between active rescans in small slices for responsive stop.
            for _ in 0..18 {
                if bg_stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    });

    let mut last_emitted_seq: u64 = 0;
    let mut known_ap_count: usize = 0;

    while !stop.load(Ordering::Relaxed) {
        let mut fresh_scan: Option<Vec<SignalSample>> = None;
        let mut scan_err: Option<String> = None;
        let mut cached_meta: std::collections::HashMap<String, (String, String)> =
            std::collections::HashMap::new();
        if let Ok(st) = scan_state.lock() {
            known_ap_count = st.samples.len();
            for s in &st.samples {
                cached_meta.insert(
                    s.bssid.to_lowercase(),
                    (s.ssid.clone(), s.wifi_gen.clone()),
                );
            }
            if st.seq != last_emitted_seq && !st.samples.is_empty() {
                fresh_scan = Some(st.samples.clone());
                last_emitted_seq = st.seq;
            }
            scan_err = st.err.clone();
        }

        // Only emit scanned neighbor APs when a fresh scan arrives so their rolling windows
        // receive genuine RF measurements instead of repeated stale copies every 250ms.
        let mut frame_samples = fresh_scan.unwrap_or_default();
        let mut has_live_link = false;

        if let Some(iw_path) = iw_bin.as_deref() {
            if let Ok(mut link_samples) = poll_iw_link_samples(iw_path, &iface) {
                has_live_link = !link_samples.is_empty();
                let mut connected_ssid = String::new();
                for link_sample in &mut link_samples {
                    let key = link_sample.bssid.to_lowercase();
                    let meta = cached_meta.get(&key);
                    let clean_ssid = if !is_placeholder_ssid(&link_sample.ssid) {
                        link_sample.ssid.clone()
                    } else if let Some((s, _)) = meta.filter(|(s, _)| !is_placeholder_ssid(s)) {
                        s.clone()
                    } else {
                        String::new()
                    };
                    if let Some((_, cached_gen)) = meta.filter(|(_, g)| !g.is_empty()) {
                        if wifi_gen_rank(cached_gen) > wifi_gen_rank(&link_sample.wifi_gen) {
                            link_sample.wifi_gen = cached_gen.clone();
                        }
                    }
                    if !clean_ssid.is_empty() {
                        if connected_ssid.is_empty() {
                            connected_ssid = clean_ssid.clone();
                        }
                        if !clean_ssid.to_ascii_lowercase().contains("(connected)") {
                            link_sample.ssid = format!("{clean_ssid} (connected)");
                        } else {
                            link_sample.ssid = clean_ssid;
                        }
                    }
                    frame_samples.retain(|s| !s.bssid.eq_ignore_ascii_case(&link_sample.bssid));
                }

                let link_count = link_samples.len();
                link_samples.extend(frame_samples);
                frame_samples = link_samples;

                let total_aps = known_ap_count.max(frame_samples.len());
                if let Ok(mut h) = health.write() {
                    h.healthy = true;
                    h.iface_name = iface.clone();
                    h.message = if link_count > 1 {
                        format!("live MLO ({link_count} links) + {total_aps} APs on {iface}")
                    } else {
                        format!("live link + {total_aps} APs on {iface}")
                    };
                    if !connected_ssid.is_empty() {
                        h.connected_ssid = connected_ssid;
                    }
                }
            }
        }

        if !has_live_link {
            if known_ap_count > 0 {
                set_health(
                    &health,
                    true,
                    &iface,
                    &format!("capturing {known_ap_count} APs on {iface}"),
                );
            } else if let Some(e) = scan_err {
                set_health(&health, false, &iface, &e);
            }
        }

        if !frame_samples.is_empty() {
            let _ = tx.try_send(SignalFrame {
                timestamp_ms: now_ms(),
                source_mode: SourceMode::LinuxIW,
                interface: iface.clone(),
                samples: frame_samples,
            });
        }

        thread::sleep(Duration::from_millis(250));
    }
}

fn seed_cached_linux_scan(
    iface: &str,
    iw_bin: Option<&str>,
    nmcli_bin: Option<&str>,
) -> Vec<SignalSample> {
    // When `iw` is available, keep all RSSI values in true kernel dBm rather than mixing
    // with `nmcli`'s 0..100% synthetic dBm conversion (which creates false 5-10 dB jumps).
    if let Some(iw_path) = iw_bin {
        if let Ok(samples) = scan_iw_dump(iw_path, iface) {
            return samples;
        }
    }
    if let Some(nmcli_path) = nmcli_bin {
        if let Ok(samples) = scan_with_nmcli(nmcli_path, iface, false) {
            if !samples.is_empty() {
                return samples;
            }
        }
    }
    Vec::new()
}

fn active_linux_scan(
    iface: &str,
    iw_bin: Option<&str>,
    nmcli_bin: Option<&str>,
    iw_active_permitted: &mut bool,
) -> Result<Vec<SignalSample>, String> {
    if let Some(iw_path) = iw_bin.filter(|_| *iw_active_permitted) {
        let out = run_command_with_timeout(iw_path, &["dev", iface, "scan"], Duration::from_secs(4))
            .map_err(|e| format!("failed to run iw: {e}"))?;
        if out.status.success() {
            let samples = parse_iw_scan(&String::from_utf8_lossy(&out.stdout), "local");
            if !samples.is_empty() {
                return Ok(samples);
            }
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
            if stderr.contains("operation not permitted") || stderr.contains("permission denied") {
                *iw_active_permitted = false;
            }
        }
    }

    if let Some(nmcli_path) = nmcli_bin {
        if let Ok(nm_samples) = scan_with_nmcli(nmcli_path, iface, true) {
            // NetworkManager rescan refreshes the kernel BSS cache; prefer `iw scan dump`
            // for consistent true hardware dBm, filling any missing SSIDs from nmcli.
            if let Some(iw_path) = iw_bin.as_deref() {
                if let Ok(mut iw_samples) = scan_iw_dump(iw_path, iface) {
                    if !iw_samples.is_empty() {
                        let nm_ssids: std::collections::HashMap<String, String> = nm_samples
                            .iter()
                            .filter(|s| !is_placeholder_ssid(&s.ssid))
                            .map(|s| (s.bssid.to_lowercase(), s.ssid.clone()))
                            .collect();
                        for s in &mut iw_samples {
                            if is_placeholder_ssid(&s.ssid) {
                                if let Some(real) = nm_ssids.get(&s.bssid.to_lowercase()) {
                                    s.ssid = real.clone();
                                }
                            }
                        }
                        return Ok(iw_samples);
                    }
                }
            }
            if !nm_samples.is_empty() {
                return Ok(nm_samples);
            }
        }
    }

    if let Some(iw_path) = iw_bin {
        let dump = scan_iw_dump(iw_path, iface)?;
        if !dump.is_empty() {
            return Ok(dump);
        }
    }

    Err(format!(
        "iw/nmcli scan returned no APs on {iface} (tip: run via systemd AmbientCapabilities or sudo for active iw scanning)"
    ))
}

fn scan_iw_dump(iw_path: &str, iface: &str) -> Result<Vec<SignalSample>, String> {
    let out = run_command_with_timeout(
        iw_path,
        &["dev", iface, "scan", "dump"],
        Duration::from_secs(2),
    )
    .map_err(|e| format!("failed to run iw scan dump: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("iw scan dump failed on {iface}: {stderr}"));
    }
    Ok(parse_iw_scan(&String::from_utf8_lossy(&out.stdout), "local"))
}

fn poll_iw_link_samples(iw_path: &str, iface: &str) -> Result<Vec<SignalSample>, String> {
    let out = run_command_with_timeout(iw_path, &["dev", iface, "link"], Duration::from_secs(1))
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("iw link failed".into());
    }
    parse_iw_link_samples(&String::from_utf8_lossy(&out.stdout), "local")
}

fn scan_with_nmcli(nmcli_path: &str, iface: &str, rescan: bool) -> Result<Vec<SignalSample>, String> {
    let (rescan_arg, timeout) = if rescan {
        ("yes", Duration::from_secs(8))
    } else {
        ("no", Duration::from_secs(3))
    };
    let out = run_command_with_timeout(
        nmcli_path,
        &[
            "-t",
            "-e",
            "no",
            "-f",
            "BSSID,SSID,CHAN,FREQ,SIGNAL",
            "dev",
            "wifi",
            "list",
            "ifname",
            iface,
            "--rescan",
            rescan_arg,
        ],
        timeout,
    )
    .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("nmcli failed".into());
    }
    Ok(parse_nmcli(&String::from_utf8_lossy(&out.stdout), "local"))
}

/// Runs the Linux `/proc/net/wireless` high-rate reader until `stop` becomes true.
pub fn run_linux_proc_loop(
    iface: String,
    stop: Arc<AtomicBool>,
    health: Arc<RwLock<SourceHealth>>,
    tx: SyncSender<SignalFrame>,
) {
    let trimmed_iface = iface.trim().to_string();
    let display_iface = if trimmed_iface.is_empty() {
        "auto".to_string()
    } else {
        trimmed_iface.clone()
    };
    if !cfg!(target_os = "linux") {
        set_health(
            &health,
            false,
            &display_iface,
            &format!(
                "/proc/net/wireless is Linux-only (current OS: {}); use MacOS CoreWLAN or Simulator mode",
                std::env::consts::OS
            ),
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    let valid_iface = match validate_linux_wifi_interface(&trimmed_iface) {
        Ok(v) => v,
        Err(msg) => {
            set_health(&health, false, &display_iface, &msg);
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
            }
            return;
        }
    };

    while !stop.load(Ordering::Relaxed) {
        match fs::read_to_string("/proc/net/wireless") {
            Ok(raw) => {
                let samples = parse_proc_wireless(&raw, &valid_iface, "local");
                if samples.is_empty() {
                    set_health(
                        &health,
                        false,
                        &valid_iface,
                        "no active wireless links in /proc/net/wireless",
                    );
                } else {
                    set_health(
                        &health,
                        true,
                        &valid_iface,
                        &format!("reading {} interface(s) from /proc/net/wireless", samples.len()),
                    );
                    let _ = tx.try_send(SignalFrame {
                        timestamp_ms: now_ms(),
                        source_mode: SourceMode::LinuxProc,
                        interface: valid_iface.clone(),
                        samples,
                    });
                }
            }
            Err(e) => {
                set_health(
                    &health,
                    false,
                    &valid_iface,
                    &format!("cannot read /proc/net/wireless: {e}"),
                );
            }
        }
        thread::sleep(Duration::from_millis(120));
    }
}

/// Runs the UDP JSON CSI/RSSI listener until `stop` becomes true.
pub fn run_udp_csi_loop(
    udp_addr: String,
    stop: Arc<AtomicBool>,
    health: Arc<RwLock<SourceHealth>>,
    tx: SyncSender<SignalFrame>,
) {
    let trimmed = udp_addr.trim();
    let bind_addr = if trimmed.starts_with(':') {
        format!("0.0.0.0{trimmed}")
    } else if trimmed.is_empty() {
        "127.0.0.1:5500".to_string()
    } else {
        trimmed.to_string()
    };
    let iface_label = format!("udp:{bind_addr}");

    let socket = match UdpSocket::bind(&bind_addr) {
        Ok(s) => s,
        Err(e) => {
            set_health(
                &health,
                false,
                &iface_label,
                &format!("failed to bind UDP {bind_addr}: {e}"),
            );
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
            }
            return;
        }
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let actual = socket
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| bind_addr.clone());
    set_health(
        &health,
        true,
        &iface_label,
        &format!("listening on UDP {actual} (waiting for RSSI/CSI packets)"),
    );

    let mut buf = [0u8; 65535];
    let mut packets: u64 = 0;
    let mut rate_window = Instant::now();
    let mut rate_count: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, remote)) => {
                let now = Instant::now();
                if now.duration_since(rate_window) >= Duration::from_secs(1) {
                    rate_window = now;
                    rate_count = 0;
                }
                rate_count += 1;
                if rate_count > MAX_UDP_PACKETS_PER_SEC {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&buf[..n]) else {
                    continue;
                };
                if let Some(frame) = parse_udp_packet(text, &remote.to_string()) {
                    packets += 1;
                    set_health(
                        &health,
                        true,
                        &iface_label,
                        &format!("UDP {actual} active ({packets} packets received, last from {remote})"),
                    );
                    let _ = tx.try_send(frame);
                }
            }
            Err(_) => continue,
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

// ---------- Physics-Based Multi-Wall RF & OFDM CSI Simulator ----------

#[derive(Debug, Clone)]
struct SimWalker {
    id: String,
    name: String,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    body_gain: f64,
    gait_rate: f64,
    part_weights: [f64; 6], // [head, torso, left_arm, right_arm, left_leg, right_leg]
    waypoints: Vec<Point2D>,
    wp_idx: usize,
    pause_until_ms: i64,
    manual_goal: Option<Point2D>,
}

struct FastRng(u64);

impl FastRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn next_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

struct SimInner {
    paused: bool,
    auto_walk: bool,
    speed_scale: f64,
    walkers: Vec<SimWalker>,
    rng: FastRng,
    phase: f64,
}

pub struct SimulatorController {
    inner: Mutex<SimInner>,
}

impl SimulatorController {
    pub fn new() -> Self {
        let mut inner = SimInner {
            paused: false,
            auto_walk: true,
            speed_scale: 1.0,
            walkers: Vec::new(),
            rng: FastRng::new(42),
            phase: 0.0,
        };
        set_person_count_inner(&mut inner, 1);
        Self {
            inner: Mutex::new(inner),
        }
    }

    pub fn status_text(&self) -> String {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let st = if inner.paused { "paused" } else { "running" };
        format!(
            "RF simulator {st} ({} virtual walker(s), {:.1}x speed)",
            inner.walkers.len(),
            inner.speed_scale
        )
    }

    pub fn state(&self, active: bool) -> SimulatorState {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let people = inner
            .walkers
            .iter()
            .map(|w| SimPerson {
                id: w.id.clone(),
                name: w.name.clone(),
                x: round2(w.x),
                y: round2(w.y),
            })
            .collect();
        SimulatorState {
            active,
            paused: inner.paused,
            auto_walk: inner.auto_walk,
            speed_scale: inner.speed_scale,
            person_count: inner.walkers.len(),
            people,
        }
    }

    pub fn update_controls(
        &self,
        paused: Option<bool>,
        auto_walk: Option<bool>,
        speed_scale: Option<f64>,
        person_count: Option<usize>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = paused {
            inner.paused = p;
        }
        if let Some(aw) = auto_walk {
            inner.auto_walk = aw;
        }
        if let Some(s) = speed_scale {
            if s.is_finite() {
                inner.speed_scale = clamp(s, 0.2, 3.0);
            }
        }
        if let Some(n) = person_count {
            set_person_count_inner(&mut inner, n);
        }
    }

    pub fn move_primary_walker(&self, x: f64, y: f64, immediate: bool, fp: &Floorplan) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.walkers.is_empty() {
            set_person_count_inner(&mut inner, 1);
        }
        let cx = clamp(x, 0.4, (fp.width_m - 0.4).max(1.0));
        let cy = clamp(y, 0.4, (fp.height_m - 0.4).max(1.0));
        let w = &mut inner.walkers[0];
        if immediate {
            w.x = cx;
            w.y = cy;
            w.vx = 0.8;
            w.vy = 0.2;
            w.manual_goal = None;
        } else {
            w.manual_goal = Some(Point2D { x: cx, y: cy, ts_ms: 0 });
        }
    }

    pub fn step_and_synthesize(&self, now_ms: i64, dt: f64, fp: &Floorplan) -> SignalFrame {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if !inner.paused {
            inner.phase += dt * 4.5;
            let base_speed = 1.25 * inner.speed_scale;
            let auto_walk = inner.auto_walk;
            let mut pause_rolls: Vec<i64> = Vec::with_capacity(inner.walkers.len());
            for _ in 0..inner.walkers.len() {
                pause_rolls.push(600 + (inner.rng.next_u64() % 900) as i64);
            }
            for (idx, w) in inner.walkers.iter_mut().enumerate() {
                let target = if let Some(goal) = w.manual_goal {
                    Some(goal)
                } else if auto_walk && !w.waypoints.is_empty() {
                    if now_ms < w.pause_until_ms {
                        w.vx *= 0.6;
                        w.vy *= 0.6;
                        None
                    } else {
                        let wp = w.waypoints[w.wp_idx % w.waypoints.len()];
                        Some(Point2D {
                            x: clamp(wp.x * (fp.width_m / 14.0), 0.6, (fp.width_m - 0.6).max(1.0)),
                            y: clamp(wp.y * (fp.height_m / 10.0), 0.6, (fp.height_m - 0.6).max(1.0)),
                            ts_ms: 0,
                        })
                    }
                } else {
                    w.vx *= 0.5;
                    w.vy *= 0.5;
                    None
                };

                let Some(t) = target else {
                    continue;
                };
                let dx = t.x - w.x;
                let dy = t.y - w.y;
                let d = dx.hypot(dy);
                if d < 0.25 {
                    if w.manual_goal.is_some() {
                        w.manual_goal = None;
                        w.vx = 0.0;
                        w.vy = 0.0;
                    } else {
                        w.wp_idx = (w.wp_idx + 1) % w.waypoints.len();
                        w.pause_until_ms = now_ms + pause_rolls[idx];
                        w.vx = 0.0;
                        w.vy = 0.0;
                    }
                    continue;
                }
                let step = d.min(base_speed * dt);
                w.vx = (dx / d) * base_speed;
                w.vy = (dy / d) * base_speed;
                w.x = clamp(w.x + (dx / d) * step, 0.3, (fp.width_m - 0.3).max(1.0));
                w.y = clamp(w.y + (dy / d) * step, 0.3, (fp.height_m - 0.3).max(1.0));
            }
        } else {
            for w in &mut inner.walkers {
                w.vx = 0.0;
                w.vy = 0.0;
            }
        }

        let mut aps: Vec<Anchor> = fp
            .anchors
            .iter()
            .filter(|a| a.role != "sensor")
            .cloned()
            .collect();
        let mut sensors: Vec<Anchor> = fp
            .anchors
            .iter()
            .filter(|a| a.role == "sensor")
            .cloned()
            .collect();

        if aps.is_empty() {
            // Virtual Mesh Wi-Fi cluster spanning Current Room, Above (+3.4m), and Below (-3.0m)
            aps = vec![
                Anchor {
                    id: "sim-mesh-main".into(),
                    label: "HomeMesh-5G (connected)".into(),
                    role: "ap".into(),
                    bssid: "aa:bb:cc:11:22:01".into(),
                    node_id: String::new(),
                    x: fp.width_m * 0.72,
                    y: fp.height_m * 0.28,
                    tx_power_1m: -38.0,
                },
                Anchor {
                    id: "sim-mesh-up1".into(),
                    label: "HomeMesh-5G".into(),
                    role: "ap".into(),
                    bssid: "aa:bb:cc:11:22:02".into(),
                    node_id: String::new(),
                    x: fp.width_m * 0.24,
                    y: fp.height_m * 0.22,
                    tx_power_1m: -46.0,
                },
                Anchor {
                    id: "sim-mesh-down1".into(),
                    label: "HomeMesh-5G".into(),
                    role: "ap".into(),
                    bssid: "aa:bb:cc:11:22:03".into(),
                    node_id: String::new(),
                    x: fp.width_m * 0.26,
                    y: fp.height_m * 0.78,
                    tx_power_1m: -50.0,
                },
                Anchor {
                    id: "sim-mesh-room2".into(),
                    label: "HomeMesh-5G".into(),
                    role: "ap".into(),
                    bssid: "aa:bb:cc:11:22:04".into(),
                    node_id: String::new(),
                    x: fp.width_m * 0.80,
                    y: fp.height_m * 0.74,
                    tx_power_1m: -41.0,
                },
                Anchor {
                    id: "sim-mesh-up2".into(),
                    label: "HomeMesh-5G".into(),
                    role: "ap".into(),
                    bssid: "aa:bb:cc:11:22:05".into(),
                    node_id: String::new(),
                    x: fp.width_m * 0.52,
                    y: fp.height_m * 0.14,
                    tx_power_1m: -49.0,
                },
            ];
        }
        if sensors.is_empty() {
            sensors = vec![Anchor {
                id: "sim-rx-1".into(),
                label: "Ubuntu-Host".into(),
                role: "sensor".into(),
                bssid: String::new(),
                node_id: "local".into(),
                x: fp.width_m * 0.5,
                y: fp.height_m * 0.5,
                tx_power_1m: 0.0,
            }];
        }

        let path_loss = if fp.calibration.path_loss_exponent > 0.0 {
            fp.calibration.path_loss_exponent
        } else {
            2.65
        };
        let channels = [36, 44, 149, 6, 11, 1];
        let freqs = [5180, 5220, 5745, 2437, 2462, 2412];
        let gens = ["Wi-Fi 7", "Wi-Fi 6", "Wi-Fi 5", "Wi-Fi 4", "Wi-Fi 4", "Wi-Fi 3"];
        let phase = inner.phase;
        let walkers_snap = inner.walkers.clone();

        let mut samples = Vec::with_capacity((aps.len() * sensors.len()).min(MAX_SAMPLES_PER_FRAME));
        'sim_outer: for (ai, ap) in aps.iter().enumerate() {
            let bssid = if ap.bssid.is_empty() {
                format!("aa:bb:cc:11:22:{:02x}", ai + 1)
            } else {
                ap.bssid.clone()
            };
            let tx_pwr = if ap.tx_power_1m != 0.0 {
                ap.tx_power_1m
            } else if fp.calibration.default_tx_power_1m != 0.0 {
                fp.calibration.default_tx_power_1m
            } else {
                -38.0
            };
            let ch = channels[ai % channels.len()];
            let freq = freqs[ai % freqs.len()];
            let wifi_gen = gens[ai % gens.len()];

            for (si, sensor) in sensors.iter().enumerate() {
                if samples.len() >= MAX_SAMPLES_PER_FRAME {
                    break 'sim_outer;
                }
                let node_id = if sensor.node_id.is_empty() {
                    sensor.id.clone()
                } else {
                    sensor.node_id.clone()
                };

                let d = dist(ap.x, ap.y, sensor.x, sensor.y);
                let wall_loss = wall_attenuation_along_ray(ap.x, ap.y, sensor.x, sensor.y, &fp.walls);
                let mut rssi = predict_rssi(tx_pwr, path_loss, d, wall_loss);
                rssi += inner.rng.next_normal() * 0.35;

                let mut total_body_loss = 0.0;
                let mut total_doppler = 0.0;
                let mut band_mod = [0.0_f64; 6];
                let mut walker_gait_num = 0.0;
                let mut walker_gait_den = 0.0;
                for w in &walkers_snap {
                    let excess = fresnel_excess_path(ap.x, ap.y, sensor.x, sensor.y, w.x, w.y);
                    let speed = w.vx.hypot(w.vy);
                    let spatial_weight = (-excess / 0.26).exp();
                    let near_end = (-(dist(ap.x, ap.y, w.x, w.y).min(dist(sensor.x, sensor.y, w.x, w.y)))
                        / 0.85)
                        .exp();
                    let influence = spatial_weight.max(near_end * 0.35);

                    if influence > 0.05 {
                        let osc = 0.55
                            + 0.45 * (phase * w.gait_rate + (ai * 3 + si) as f64).sin();
                        let mut body_drop = influence * w.body_gain * (4.0 + 3.2 * osc);
                        if speed < 0.05 {
                            body_drop *= 0.35;
                        }
                        let w_doppler =
                            influence * (0.15 + speed * 0.65) * (0.82 + 0.18 * w.body_gain);
                        total_body_loss += body_drop;
                        total_doppler += w_doppler;
                        walker_gait_num += w_doppler * w.gait_rate;
                        walker_gait_den += w_doppler;
                        for b in 0..6 {
                            band_mod[b] += w_doppler * (1.2 + 24.0 * w.part_weights[b]);
                        }
                    }
                }
                let eff_gait = if walker_gait_den > 1e-6 {
                    walker_gait_num / walker_gait_den
                } else {
                    1.2
                };

                rssi = clamp(
                    rssi - total_body_loss + inner.rng.next_normal() * (0.22 + total_doppler * 0.95),
                    -98.0,
                    -18.0,
                );

                let mut csi = Vec::with_capacity(52);
                let base_amp = 18.0 + (rssi + 95.0) * 0.45;
                for k in 0..52 {
                    let kf = k as f64 / 52.0;
                    let band = (k * 6) / 52;
                    let static_env = base_amp
                        * (0.85 + 0.25 * (kf * std::f64::consts::PI * 3.0 + (ai + si) as f64).sin());
                    // Per-band RF DensePose scattering shift with constructive/destructive polarity
                    // plus gait-rate Doppler modulation across the 52 OFDM subcarriers.
                    let polarity = if (k + ai) % 2 == 0 { 1.0 } else { -1.0 };
                    let env_mod = 0.58
                        + 0.42
                            * (kf * std::f64::consts::PI * 7.0
                                + phase * eff_gait
                                + (ai * 2 + si) as f64)
                                .sin();
                    let dyn_term = polarity * band_mod[band] * env_mod;
                    let noise = inner.rng.next_normal() * (0.28 + total_doppler * 0.95);
                    csi.push(round2((static_env + dyn_term + noise).max(1.0)));
                }

                samples.push(SignalSample {
                    bssid: bssid.clone(),
                    ssid: ap.label.clone(),
                    channel: ch,
                    freq_mhz: freq,
                    wifi_gen: wifi_gen.to_string(),
                    rssi: round1(rssi),
                    noise: -95.0,
                    link_quality: rssi_to_quality(rssi),
                    csi,
                    source_node: node_id,
                });
            }
        }

        SignalFrame {
            timestamp_ms: now_ms,
            source_mode: SourceMode::Simulator,
            interface: "sim0 (virtual 5GHz/2.4GHz RF)".to_string(),
            samples,
        }
    }
}

fn set_person_count_inner(inner: &mut SimInner, count: usize) {
    let n = count.min(3);
    let presets = [
        SimWalker {
            id: "sim-1".into(),
            name: "Walker A".into(),
            x: 2.8,
            y: 3.2,
            vx: 0.0,
            vy: 0.0,
            body_gain: 1.28,
            gait_rate: 0.95,
            part_weights: [0.24, 0.38, 0.11, 0.11, 0.08, 0.08],
            waypoints: vec![
                Point2D { x: 3.0, y: 3.0, ts_ms: 0 },
                Point2D { x: 5.8, y: 3.2, ts_ms: 0 },
                Point2D { x: 6.8, y: 5.0, ts_ms: 0 },
                Point2D { x: 9.8, y: 3.4, ts_ms: 0 },
                Point2D { x: 11.4, y: 6.8, ts_ms: 0 },
                Point2D { x: 7.2, y: 7.4, ts_ms: 0 },
                Point2D { x: 3.2, y: 7.2, ts_ms: 0 },
            ],
            wp_idx: 0,
            pause_until_ms: 0,
            manual_goal: None,
        },
        SimWalker {
            id: "sim-2".into(),
            name: "Walker B".into(),
            x: 10.5,
            y: 2.8,
            vx: 0.0,
            vy: 0.0,
            body_gain: 0.76,
            gait_rate: 1.58,
            part_weights: [0.10, 0.18, 0.24, 0.24, 0.12, 0.12],
            waypoints: vec![
                Point2D { x: 11.2, y: 2.5, ts_ms: 0 },
                Point2D { x: 11.4, y: 7.6, ts_ms: 0 },
                Point2D { x: 7.4, y: 5.1, ts_ms: 0 },
                Point2D { x: 9.5, y: 2.6, ts_ms: 0 },
            ],
            wp_idx: 0,
            pause_until_ms: 0,
            manual_goal: None,
        },
        SimWalker {
            id: "sim-3".into(),
            name: "Walker C".into(),
            x: 3.5,
            y: 7.8,
            vx: 0.0,
            vy: 0.0,
            body_gain: 1.02,
            gait_rate: 1.26,
            part_weights: [0.10, 0.20, 0.10, 0.10, 0.25, 0.25],
            waypoints: vec![
                Point2D { x: 2.4, y: 7.6, ts_ms: 0 },
                Point2D { x: 6.5, y: 7.6, ts_ms: 0 },
                Point2D { x: 6.8, y: 2.6, ts_ms: 0 },
                Point2D { x: 2.6, y: 2.8, ts_ms: 0 },
            ],
            wp_idx: 0,
            pause_until_ms: 0,
            manual_goal: None,
        },
    ];

    while inner.walkers.len() < n {
        let idx = inner.walkers.len();
        inner.walkers.push(presets[idx].clone());
    }
    inner.walkers.truncate(n);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_iw_scan_and_link() {
        let raw = "BSS 24:a4:3c:10:22:33(on wlan0) -- associated\n\
                   \tfreq: 5180\n\
                   \tsignal: -48.00 dBm\n\
                   \tSSID: HomeMesh-5G\n\
                   BSS de:ad:be:ef:00:01(on wlan0)\n\
                   \tfreq: 5745\n\
                   \tsignal: -79.00 dBm\n\
                   \tSSID: \n";
        let got = parse_iw_scan(raw, "ubuntu-node");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].bssid, "24:a4:3c:10:22:33");
        assert_eq!(got[0].channel, 36);
        assert_eq!(got[1].ssid, "<hidden>");

        let link_raw = "Connected to 24:a4:3c:10:22:33 (on wlan0)\n\tSSID: HomeMesh-5G\n\tfreq: 5220\n\tsignal: -51 dBm\n";
        let link = parse_iw_link(link_raw, "local").expect("link parse should pass");
        assert_eq!(link.channel, 44);
        assert_eq!(link.rssi, -51.0);
        assert!(parse_iw_link("Not connected.\n", "local").is_err());

        // Verify float freq parsing (e.g. 5805.0) and duplicate BSSID deduplication.
        let dup_raw = "BSS 5a:04:4f:23:ff:4d(on wlp0s20f3) -- associated\n\
                       \tfreq: 5805.0\n\
                       \tsignal: -47.00 dBm\n\
                       \tSSID: loudest\n\
                       \tDS Parameter set: channel 161\n\
                       BSS 5a:04:4f:23:ff:4d(on wlp0s20f3)\n\
                       \tfreq: 5805.0\n\
                       \tsignal: -45.00 dBm\n\
                       \tDS Parameter set: channel 161\n";
        let deduped = parse_iw_scan(dup_raw, "local");
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].ssid, "loudest");
        assert_eq!(deduped[0].freq_mhz, 5805);
        assert_eq!(deduped[0].channel, 161);

        let float_link = parse_iw_link(
            "Connected to 5a:04:4f:23:ff:4d (on wlp0s20f3)\n\tSSID: loudest\n\tfreq: 5805.0\n\tsignal: -44 dBm\n\ttx bitrate: 1200.9 MBit/s 80MHz HE-MCS 11 HE-NSS 2\n",
            "local",
        )
        .expect("float freq iw link should parse");
        assert_eq!(float_link.freq_mhz, 5805);
        assert_eq!(float_link.channel, 161);
        assert_eq!(float_link.wifi_gen, "Wi-Fi 6");
    }

    #[test]
    fn test_parse_iw_wifi4_to_wifi7_and_mlo() {
        let scan_raw = "BSS 00:11:22:33:44:04(on wlan0)\n\
                        \tfreq: 2437\n\
                        \tsignal: -56.00 dBm\n\
                        \tSSID: Legacy24-N\n\
                        \tHT capabilities:\n\
                        \tHT operation:\n\
                        \t\t* primary channel: 6\n\
                        BSS 00:11:22:33:44:05(on wlan0)\n\
                        \tfreq: 5220.0\n\
                        \tsignal: -52.00 dBm\n\
                        \tSSID: Office5-AC\n\
                        \tHT capabilities:\n\
                        \tVHT capabilities:\n\
                        BSS 00:11:22:33:44:06(on wlan0)\n\
                        \tfreq: 5935.0\n\
                        \tsignal: -50.00 dBm\n\
                        \tSSID: Studio6E\n\
                        \tHE capabilities:\n\
                        BSS 00:11:22:33:44:07(on wlan0)\n\
                        \tfreq: 5180.0\n\
                        \tsignal: -46.00 dBm\n\
                        \tSSID: Mesh7-MLO\n\
                        \tHT capabilities:\n\
                        \tVHT capabilities:\n\
                        \tHE capabilities:\n\
                        \tEHT capabilities:\n";
        let got = parse_iw_scan(scan_raw, "local");
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].channel, 6);
        assert_eq!(got[0].wifi_gen, "Wi-Fi 4");
        assert_eq!(got[1].channel, 44);
        assert_eq!(got[1].wifi_gen, "Wi-Fi 5");
        assert_eq!(got[2].channel, 2);
        assert_eq!(got[2].wifi_gen, "Wi-Fi 6E");
        assert_eq!(got[3].channel, 36);
        assert_eq!(got[3].wifi_gen, "Wi-Fi 7");

        // Wi-Fi 4 single-link (2.4 GHz)
        let link_n = parse_iw_link(
            "Connected to 00:11:22:33:44:04 (on wlan0)\n\tSSID: Legacy24-N\n\tfreq: 2437\n\tsignal: -58 dBm\n\ttx bitrate: 144.4 MBit/s MCS 15 short GI\n",
            "local",
        )
        .expect("wifi 4 link");
        assert_eq!(link_n.channel, 6);
        assert_eq!(link_n.wifi_gen, "Wi-Fi 4");

        // Wi-Fi 7 MLO multi-link (simultaneous 2.4 GHz + 5 GHz links)
        let mlo_raw = "Connected to 24:a4:3c:10:22:00 (on wlan0)\n\
                       \tMLD addr: 24:a4:3c:10:22:00\n\
                       \tSSID: HomeMesh-7\n\
                       \tLink 0 BSSID 24:a4:3c:10:22:01\n\
                       \t\tfreq: 2437.0\n\
                       \t\tsignal: -45 dBm\n\
                       \t\ttx bitrate: 286.8 MBit/s 40MHz EHT-MCS 11 EHT-NSS 2\n\
                       \tLink 1 BSSID 24:a4:3c:10:22:02\n\
                       \t\tfreq: 5180.0\n\
                       \t\tsignal: -49 dBm\n\
                       \t\ttx bitrate: 2882.4 MBit/s 160MHz EHT-MCS 13 EHT-NSS 2\n";
        let mlo = parse_iw_link_samples(mlo_raw, "local").expect("MLO link parse");
        assert_eq!(mlo.len(), 2);
        assert_eq!(mlo[0].bssid, "24:a4:3c:10:22:01");
        assert_eq!(mlo[0].channel, 6);
        assert_eq!(mlo[0].freq_mhz, 2437);
        assert_eq!(mlo[0].wifi_gen, "Wi-Fi 7");
        assert_eq!(mlo[1].bssid, "24:a4:3c:10:22:02");
        assert_eq!(mlo[1].channel, 36);
        assert_eq!(mlo[1].freq_mhz, 5180);
        assert_eq!(mlo[1].wifi_gen, "Wi-Fi 7");
    }

    #[test]
    fn test_parse_nmcli_and_proc() {
        let nm = "24:A4:3C:10:22:33:HomeMesh-5G:36:5180 MHz:82\nAA:BB:CC:DD:EE:FF:My:Colon:SSID:6:2437 MHz:50\n";
        let got = parse_nmcli(nm, "local");
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].ssid, "My:Colon:SSID");
        assert_eq!(got[1].channel, 6);

        let proc = "Inter-| sta-| Quality | Discarded\n face | tus | link level noise | nwid\n wlp2s0: 0000 58. -52. -96. 0\n wlan1: 0000 42. 190. 161. 0\n";
        let ps = parse_proc_wireless(proc, "", "local");
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].rssi, -52.0);
        assert_eq!(ps[1].rssi, -66.0);
    }

    #[test]
    fn test_parse_udp_packet() {
        let single = r#"{"source_node":"esp32-living","bssid":"AA:BB:CC:11:22:01","ssid":"MainAP","freq_mhz":5180,"rssi":-54.5,"csi":[21.1,24.5]}"#;
        let f = parse_udp_packet(single, "192.168.1.50:9999").expect("single UDP parse");
        assert_eq!(f.samples.len(), 1);
        assert_eq!(f.samples[0].channel, 36);
        assert_eq!(f.samples[0].csi.len(), 2);

        let batch = r#"{"source_node":"rpi-office","samples":[{"bssid":"aa:bb:cc:11:22:01","rssi":-58},{"bssid":"aa:bb:cc:11:22:02","rssi":-67}]}"#;
        let f2 = parse_udp_packet(batch, "10.0.0.5:5500").expect("batch UDP parse");
        assert_eq!(f2.samples.len(), 2);
        assert_eq!(f2.samples[1].source_node, "rpi-office");
    }

    #[test]
    fn test_linux_wifi_only_rejects_ethernet() {
        let base = std::env::temp_dir().join(format!("wavemap-sysnet-test-{}", now_ms()));
        let _ = fs::remove_dir_all(&base);

        // Loopback
        fs::create_dir_all(base.join("lo")).unwrap();
        fs::write(base.join("lo/type"), "772\n").unwrap();

        // Wired Ethernet interfaces (type 1, no wireless/phy80211)
        fs::create_dir_all(base.join("eth0")).unwrap();
        fs::write(base.join("eth0/type"), "1\n").unwrap();
        fs::create_dir_all(base.join("enp3s0")).unwrap();
        fs::write(base.join("enp3s0/type"), "1\n").unwrap();

        // Bridge interface
        fs::create_dir_all(base.join("br0")).unwrap();
        fs::write(base.join("br0/type"), "1\n").unwrap();
        fs::write(base.join("br0/uevent"), "DEVTYPE=bridge\nINTERFACE=br0\n").unwrap();

        // Real Wi-Fi interfaces (wireless + DEVTYPE=wlan, and phy80211)
        fs::create_dir_all(base.join("wlp0s20f3/wireless")).unwrap();
        fs::write(base.join("wlp0s20f3/type"), "1\n").unwrap();
        fs::write(base.join("wlp0s20f3/uevent"), "DEVTYPE=wlan\nINTERFACE=wlp0s20f3\n").unwrap();
        fs::create_dir_all(base.join("wlan1/phy80211")).unwrap();
        fs::write(base.join("wlan1/type"), "1\n").unwrap();

        let detected = detect_linux_wireless_interfaces_in(&base);
        assert_eq!(detected, vec!["wlan1".to_string(), "wlp0s20f3".to_string()]);

        assert_eq!(validate_linux_wifi_interface_in(&base, "").unwrap(), "wlan1");
        assert_eq!(validate_linux_wifi_interface_in(&base, "auto").unwrap(), "wlan1");
        assert_eq!(validate_linux_wifi_interface_in(&base, "wlp0s20f3").unwrap(), "wlp0s20f3");

        let err_eth = validate_linux_wifi_interface_in(&base, "eth0").unwrap_err();
        assert!(err_eth.contains("Ethernet") && err_eth.contains("not Wi-Fi"), "unexpected err: {err_eth}");
        let err_enp = validate_linux_wifi_interface_in(&base, "enp3s0").unwrap_err();
        assert!(err_enp.contains("Ethernet") && err_enp.contains("not Wi-Fi"), "unexpected err: {err_enp}");
        let err_br = validate_linux_wifi_interface_in(&base, "br0").unwrap_err();
        assert!(err_br.contains("bridge") && err_br.contains("not Wi-Fi"), "unexpected err: {err_br}");
        assert!(validate_linux_wifi_interface_in(&base, "lo").is_err());

        // Ethernet-only host MUST NOT fall back to fake wlan0.
        let eth_only = std::env::temp_dir().join(format!("wavemap-sysnet-ethonly-{}", now_ms()));
        let _ = fs::remove_dir_all(&eth_only);
        fs::create_dir_all(eth_only.join("eth0")).unwrap();
        fs::write(eth_only.join("eth0/type"), "1\n").unwrap();
        assert!(detect_linux_wireless_interfaces_in(&eth_only).is_empty());
        assert!(validate_linux_wifi_interface_in(&eth_only, "").is_err());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&eth_only);
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_trusted_binary_rejects_world_writable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("wavemap-bin-sec-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();

        let good = dir.join("good-tool");
        fs::write(&good, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&good, fs::Permissions::from_mode(0o755)).unwrap();

        let bad_ww = dir.join("world-writable");
        fs::write(&bad_ww, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bad_ww, fs::Permissions::from_mode(0o777)).unwrap();

        let bad_noexec = dir.join("no-exec");
        fs::write(&bad_noexec, "plain").unwrap();
        fs::set_permissions(&bad_noexec, fs::Permissions::from_mode(0o644)).unwrap();

        let ww_dir = dir.join("writable-parent");
        fs::create_dir_all(&ww_dir).unwrap();
        fs::set_permissions(&ww_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let bad_parent_bin = ww_dir.join("tool");
        fs::write(&bad_parent_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bad_parent_bin, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(is_trusted_executable_path(&good));
        assert!(!is_trusted_executable_path(&bad_ww));
        assert!(!is_trusted_executable_path(&bad_noexec));
        assert!(!is_trusted_executable_path(&bad_parent_bin));
        assert!(!is_trusted_executable_path(Path::new("relative/iw")));

        let good_str = good.to_string_lossy().to_string();
        let bad_str = bad_ww.to_string_lossy().to_string();
        let expected_canon = fs::canonicalize(&good)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let picked = resolve_trusted_binary(&[bad_str.as_str(), good_str.as_str()]);
        assert_eq!(picked, Some(expected_canon));

        // Non-sticky world-writable grandparent must also be rejected.
        let nested_parent = ww_dir.join("safe-child");
        fs::create_dir_all(&nested_parent).unwrap();
        fs::set_permissions(&nested_parent, fs::Permissions::from_mode(0o755)).unwrap();
        let bad_grandparent_bin = nested_parent.join("tool");
        fs::write(&bad_grandparent_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bad_grandparent_bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_trusted_executable_path(&bad_grandparent_bin));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_iw_legacy_wifi1_to_3_and_wifi8_uhr() {
        let scan_raw = "BSS 00:11:22:33:44:01(on wlan0)\n\
                        \tfreq: 2412.0\n\
                        \tsignal: -68.00 dBm\n\
                        \tSSID: Old11b\n\
                        \tSupported rates: 1.0* 2.0* 5.5* 11.0*\n\
                        BSS 00:11:22:33:44:02(on wlan0)\n\
                        \tfreq: 5180.0\n\
                        \tsignal: -62.00 dBm\n\
                        \tSSID: Legacy11a\n\
                        \tSupported rates: 6.0* 9.0 12.0* 18.0 24.0* 36.0 48.0 54.0\n\
                        BSS 00:11:22:33:44:03(on wlan0)\n\
                        \tfreq: 2437.0\n\
                        \tsignal: -59.00 dBm\n\
                        \tSSID: Legacy11g\n\
                        \tSupported rates: 1.0* 2.0* 5.5* 11.0* 6.0 9.0 12.0 18.0\n\
                        \tERP: <no flags>\n\
                        \tExtended supported rates: 24.0 36.0 48.0 54.0\n\
                        BSS 00:11:22:33:44:08(on wlan0)\n\
                        \tfreq: 6175.0\n\
                        \tsignal: -44.00 dBm\n\
                        \tSSID: NextGen8-UHR\n\
                        \tHE capabilities:\n\
                        \tEHT capabilities:\n\
                        \tUHR capabilities:\n";
        let got = parse_iw_scan(scan_raw, "local");
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].wifi_gen, "Wi-Fi 1");
        assert_eq!(got[1].wifi_gen, "Wi-Fi 2");
        assert_eq!(got[2].wifi_gen, "Wi-Fi 3");
        assert_eq!(got[3].wifi_gen, "Wi-Fi 8");

        // Legacy 802.11b link (Wi-Fi 1)
        let link_b = parse_iw_link(
            "Connected to 00:11:22:33:44:01 (on wlan0)\n\tSSID: Old11b\n\tfreq: 2412\n\tsignal: -67 dBm\n\ttx bitrate: 11.0 MBit/s\n",
            "local",
        )
        .expect("wifi 1 link");
        assert_eq!(link_b.wifi_gen, "Wi-Fi 1");

        // Legacy 802.11a link (Wi-Fi 2, 5 GHz)
        let link_a = parse_iw_link(
            "Connected to 00:11:22:33:44:02 (on wlan0)\n\tSSID: Legacy11a\n\tfreq: 5180\n\tsignal: -60 dBm\n\ttx bitrate: 54.0 MBit/s\n",
            "local",
        )
        .expect("wifi 2 link");
        assert_eq!(link_a.wifi_gen, "Wi-Fi 2");

        // Legacy 802.11g link (Wi-Fi 3, 2.4 GHz)
        let link_g = parse_iw_link(
            "Connected to 00:11:22:33:44:03 (on wlan0)\n\tSSID: Legacy11g\n\tfreq: 2437\n\tsignal: -58 dBm\n\ttx bitrate: 54.0 MBit/s\n",
            "local",
        )
        .expect("wifi 3 link");
        assert_eq!(link_g.wifi_gen, "Wi-Fi 3");

        // Wi-Fi 8 (802.11bn UHR) MLO link
        let link_8 = parse_iw_link_samples(
            "Connected to 00:11:22:33:44:08 (on wlan0)\n\tMLD addr: 00:11:22:33:44:08\n\tSSID: NextGen8-UHR\n\tLink 0 BSSID 00:11:22:33:44:18\n\t\tfreq: 5180.0\n\t\tsignal: -42 dBm\n\t\ttx bitrate: 5764.8 MBit/s 320MHz UHR-MCS 13 UHR-NSS 2\n",
            "local",
        )
        .expect("wifi 8 link");
        assert_eq!(link_8.len(), 1);
        assert_eq!(link_8[0].wifi_gen, "Wi-Fi 8");

        // Untrusted UDP/HTTP wifi_gen values must be strictly normalized against Wi-Fi 1..8 allowlist.
        assert_eq!(normalize_wifi_gen("Wi-Fi 1"), "Wi-Fi 1");
        assert_eq!(normalize_wifi_gen("Wi-Fi 6E"), "Wi-Fi 6E");
        assert_eq!(normalize_wifi_gen("Wi-Fi 8"), "Wi-Fi 8");
        assert_eq!(normalize_wifi_gen("Wi-Fi 99"), "");
        assert_eq!(normalize_wifi_gen("<script>alert(1)</script>"), "");

        // Adversarial non-ASCII UTF-8 lines in nmcli output must never panic on byte-index slicing.
        let non_ascii_nmcli = format!("{}:EvilSSID:6:2437:80\n", "\u{00e9}".repeat(10));
        assert!(parse_nmcli(&non_ascii_nmcli, "local").is_empty());
    }
}
