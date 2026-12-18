use std::fs;
use std::net::UdpSocket;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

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

/// Discovers wireless network interfaces on Linux via /sys/class/net/*/{wireless,phy80211}.
pub fn detect_linux_wireless_interfaces() -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut ifaces = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let base = Path::new("/sys/class/net").join(&name);
        if base.join("wireless").exists() || base.join("phy80211").exists() {
            ifaces.push(name);
        }
    }
    ifaces.sort();
    ifaces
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

/// Parses output from `iw dev <iface> scan` or `iw dev <iface> scan dump`.
pub fn parse_iw_scan(raw: &str, source_node: &str) -> Vec<SignalSample> {
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let mut samples = Vec::new();
    let mut cur: Option<SignalSample> = None;
    let mut has_rssi = false;

    let flush = |cur: &mut Option<SignalSample>, has_rssi: &mut bool, out: &mut Vec<SignalSample>| {
        if let Some(mut s) = cur.take() {
            if !s.bssid.is_empty() && *has_rssi {
                if s.channel == 0 && s.freq_mhz > 0 {
                    s.channel = freq_mhz_to_channel(s.freq_mhz);
                }
                if s.ssid.is_empty() {
                    s.ssid = "<hidden>".to_string();
                }
                s.noise = -95.0;
                s.link_quality = rssi_to_quality(s.rssi);
                out.push(s);
            }
        }
        *has_rssi = false;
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
                flush(&mut cur, &mut has_rssi, &mut samples);
                cur = Some(SignalSample {
                    bssid,
                    ssid: String::new(),
                    channel: 0,
                    freq_mhz: 0,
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
            if let Ok(freq) = v.trim().split_whitespace().next().unwrap_or("").parse::<i32>() {
                s.freq_mhz = freq;
            }
        } else if let Some(v) = trimmed.strip_prefix("signal:") {
            if let Ok(sig) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                s.rssi = sig;
                has_rssi = true;
            }
        } else if let Some(v) = trimmed.strip_prefix("SSID:") {
            s.ssid = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("DS Parameter set: channel") {
            if let Ok(ch) = v.trim().split_whitespace().next().unwrap_or("").parse::<i32>() {
                s.channel = ch;
            }
        }
    }
    flush(&mut cur, &mut has_rssi, &mut samples);
    samples
}

/// Parses output from `iw dev <iface> link`.
pub fn parse_iw_link(raw: &str, source_node: &str) -> Result<SignalSample, String> {
    if raw.contains("Not connected.") {
        return Err("interface not connected to an AP".to_string());
    }
    let node = if source_node.is_empty() {
        "local"
    } else {
        source_node
    };
    let mut bssid = String::new();
    let mut ssid = String::new();
    let mut freq_mhz = 0;
    let mut rssi = 0.0;
    let mut has_rssi = false;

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
                bssid = mac;
            }
        } else if let Some(v) = trimmed.strip_prefix("SSID:") {
            ssid = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("freq:") {
            if let Ok(f) = v.trim().split_whitespace().next().unwrap_or("").parse::<i32>() {
                freq_mhz = f;
            }
        } else if let Some(v) = trimmed.strip_prefix("signal:") {
            if let Ok(sig) = v.trim().split_whitespace().next().unwrap_or("").parse::<f64>() {
                rssi = sig;
                has_rssi = true;
            }
        }
    }

    if bssid.is_empty() || !has_rssi {
        return Err("incomplete iw link output".to_string());
    }
    if ssid.is_empty() {
        ssid = "<connected>".to_string();
    }
    Ok(SignalSample {
        bssid,
        ssid,
        channel: freq_mhz_to_channel(freq_mhz),
        freq_mhz,
        rssi,
        noise: -95.0,
        link_quality: rssi_to_quality(rssi),
        csi: Vec::new(),
        source_node: node.to_string(),
    })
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
        let line = line.trim();
        if line.len() < 18 {
            continue;
        }
        let bssid = line[..17].to_lowercase();
        if !is_mac_address(&bssid) || line.as_bytes().get(17) != Some(&b':') {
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
        let mut ssid = rest[..n - 3].join(":");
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
            rssi,
            noise: -95.0,
            link_quality: clamp(sig_pct / 100.0, 0.0, 1.0),
            csi: Vec::new(),
            source_node: node.to_string(),
        });
    }
    samples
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
        if idx < 2 {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let iface = lhs.trim();
        if iface.is_empty() {
            continue;
        }
        if !filter_iface.is_empty() && filter_iface != "auto" && iface != filter_iface {
            continue;
        }
        let fields: Vec<&str> = rhs.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let link_val = fields[1].trim_end_matches('.').parse::<f64>().unwrap_or(0.0);
        let Ok(mut level_val) = fields[2].trim_end_matches('.').parse::<f64>() else {
            continue;
        };
        let mut noise_val = fields[3].trim_end_matches('.').parse::<f64>().unwrap_or(-95.0);
        if level_val > 0.0 {
            level_val -= 256.0;
        }
        if noise_val > 0.0 {
            noise_val -= 256.0;
        }
        if noise_val == 0.0 {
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
    let j = crate::json::parse(payload).ok()?;
    let node = j
        .get_str("source_node")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            fallback_node
                .rsplit_once(':')
                .map(|(h, _)| h.to_string())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| fallback_node.to_string())
        });

    let mut samples = Vec::new();
    if let Some(arr) = j.get("samples").and_then(|v| v.as_arr()) {
        for item in arr {
            if let Some(mut sm) = SignalSample::from_json(item) {
                if sm.bssid.is_empty() {
                    continue;
                }
                if sm.source_node.is_empty() {
                    sm.source_node = node.clone();
                }
                if sm.noise == 0.0 {
                    sm.noise = -95.0;
                }
                if sm.channel == 0 && sm.freq_mhz > 0 {
                    sm.channel = freq_mhz_to_channel(sm.freq_mhz);
                }
                if sm.link_quality == 0.0 {
                    sm.link_quality = rssi_to_quality(sm.rssi);
                }
                samples.push(sm);
            }
        }
    } else if let (Some(bssid), Some(rssi)) = (j.get_str("bssid"), j.get_f64("rssi")) {
        let freq = j.get_i64("freq_mhz").unwrap_or(0) as i32;
        let mut ch = j.get_i64("channel").unwrap_or(0) as i32;
        if ch == 0 && freq > 0 {
            ch = freq_mhz_to_channel(freq);
        }
        let mut noise = j.get_f64("noise").unwrap_or(-95.0);
        if noise == 0.0 {
            noise = -95.0;
        }
        let ssid = j
            .get_str("ssid")
            .filter(|s| !s.is_empty())
            .unwrap_or("csi-link")
            .to_string();
        let csi = j
            .get("csi")
            .and_then(|v| v.as_arr())
            .map(|arr| arr.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default();
        samples.push(SignalSample {
            bssid: bssid.to_lowercase(),
            ssid,
            channel: ch,
            freq_mhz: freq,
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

    let iface = j
        .get_str("interface")
        .filter(|s| !s.is_empty())
        .unwrap_or("udp")
        .to_string();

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
    let iface = if !iface_in.is_empty() {
        iface_in
    } else {
        detect_linux_wireless_interfaces()
            .into_iter()
            .next()
            .unwrap_or_else(|| "wlan0".to_string())
    };
    set_health(&health, false, &iface, "initializing Linux iw scanner");

    if !cfg!(target_os = "linux") {
        set_health(
            &health,
            false,
            &iface,
            &format!(
                "linux_iw requires Linux (current OS: {}); switch to Simulator or UDP CSI mode",
                std::env::consts::OS
            ),
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    let has_iw = Command::new("iw").arg("--version").output().is_ok();
    let has_nmcli = Command::new("nmcli").arg("--version").output().is_ok();
    if !has_iw && !has_nmcli {
        set_health(
            &health,
            false,
            &iface,
            "neither 'iw' nor 'nmcli' found; install with: sudo apt install iw",
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    set_health(&health, true, &iface, &format!("scanning interface {iface}"));
    let mut cached_scan: Vec<SignalSample> = Vec::new();
    let mut last_scan = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        if last_scan.elapsed() >= Duration::from_millis(2500) || cached_scan.is_empty() {
            let mut result: Result<Vec<SignalSample>, String> = Err("no scanner available".into());
            if has_iw {
                result = scan_with_iw(&iface);
            }
            if (result.is_err() || result.as_ref().map(|v| v.is_empty()).unwrap_or(false))
                && has_nmcli
            {
                if let Ok(nm) = scan_with_nmcli(&iface) {
                    if !nm.is_empty() {
                        result = Ok(nm);
                    }
                }
            }
            match result {
                Ok(samples) => {
                    set_health(
                        &health,
                        true,
                        &iface,
                        &format!("capturing {} APs on {}", samples.len(), iface),
                    );
                    cached_scan = samples;
                    last_scan = Instant::now();
                }
                Err(e) => {
                    set_health(&health, false, &iface, &e);
                }
            }
        }

        let mut merged = cached_scan.clone();
        if has_iw {
            if let Ok(link_sample) = poll_iw_link(&iface) {
                let mut replaced = false;
                for s in &mut merged {
                    if s.bssid.eq_ignore_ascii_case(&link_sample.bssid) {
                        s.rssi = link_sample.rssi;
                        s.link_quality = link_sample.link_quality;
                        if link_sample.freq_mhz > 0 {
                            s.freq_mhz = link_sample.freq_mhz;
                            s.channel = link_sample.channel;
                        }
                        replaced = true;
                        break;
                    }
                }
                if !replaced {
                    merged.push(link_sample);
                }
                set_health(
                    &health,
                    true,
                    &iface,
                    &format!("live link + {} APs on {}", merged.len(), iface),
                );
            }
        }

        if !merged.is_empty() {
            let _ = tx.try_send(SignalFrame {
                timestamp_ms: now_ms(),
                source_mode: SourceMode::LinuxIW,
                interface: iface.clone(),
                samples: merged,
            });
        }

        thread::sleep(Duration::from_millis(250));
    }
}

fn scan_with_iw(iface: &str) -> Result<Vec<SignalSample>, String> {
    if let Ok(out) = Command::new("iw")
        .args(["dev", iface, "scan", "dump"])
        .output()
    {
        if out.status.success() {
            let samples = parse_iw_scan(&String::from_utf8_lossy(&out.stdout), "local");
            if !samples.is_empty() {
                return Ok(samples);
            }
        }
    }
    let out = Command::new("iw")
        .args(["dev", iface, "scan"])
        .output()
        .map_err(|e| format!("failed to run iw: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "iw scan failed on {iface}: {stderr} (tip: run sudo setcap cap_net_admin,cap_net_raw+eip ./wavemap)"
        ));
    }
    Ok(parse_iw_scan(&String::from_utf8_lossy(&out.stdout), "local"))
}

fn poll_iw_link(iface: &str) -> Result<SignalSample, String> {
    let out = Command::new("iw")
        .args(["dev", iface, "link"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("iw link failed".into());
    }
    parse_iw_link(&String::from_utf8_lossy(&out.stdout), "local")
}

fn scan_with_nmcli(iface: &str) -> Result<Vec<SignalSample>, String> {
    let out = Command::new("nmcli")
        .args([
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
        ])
        .output()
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
    let display_iface = if iface.is_empty() {
        "auto".to_string()
    } else {
        iface.clone()
    };
    if !cfg!(target_os = "linux") {
        set_health(
            &health,
            false,
            &display_iface,
            &format!(
                "/proc/net/wireless is Linux-only (current OS: {}); use Simulator or UDP CSI mode",
                std::env::consts::OS
            ),
        );
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        return;
    }

    while !stop.load(Ordering::Relaxed) {
        match fs::read_to_string("/proc/net/wireless") {
            Ok(raw) => {
                let samples = parse_proc_wireless(&raw, &iface, "local");
                if samples.is_empty() {
                    set_health(
                        &health,
                        false,
                        &display_iface,
                        "no active wireless links in /proc/net/wireless",
                    );
                } else {
                    set_health(
                        &health,
                        true,
                        &display_iface,
                        &format!("reading {} interface(s) from /proc/net/wireless", samples.len()),
                    );
                    let _ = tx.try_send(SignalFrame {
                        timestamp_ms: now_ms(),
                        source_mode: SourceMode::LinuxProc,
                        interface: display_iface.clone(),
                        samples,
                    });
                }
            }
            Err(e) => {
                set_health(
                    &health,
                    false,
                    &display_iface,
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
    let bind_addr = if udp_addr.starts_with(':') {
        format!("0.0.0.0{udp_addr}")
    } else if udp_addr.is_empty() {
        "0.0.0.0:5500".to_string()
    } else {
        udp_addr.clone()
    };
    let iface_label = format!("udp:{udp_addr}");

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

    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, remote)) => {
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
        let inner = self.inner.lock().unwrap();
        let st = if inner.paused { "paused" } else { "running" };
        format!(
            "RF simulator {st} ({} virtual walker(s), {:.1}x speed)",
            inner.walkers.len(),
            inner.speed_scale
        )
    }

    pub fn state(&self, active: bool) -> SimulatorState {
        let inner = self.inner.lock().unwrap();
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
        let mut inner = self.inner.lock().unwrap();
        if let Some(p) = paused {
            inner.paused = p;
        }
        if let Some(aw) = auto_walk {
            inner.auto_walk = aw;
        }
        if let Some(s) = speed_scale {
            inner.speed_scale = clamp(s, 0.2, 3.0);
        }
        if let Some(n) = person_count {
            set_person_count_inner(&mut inner, n);
        }
    }

    pub fn move_primary_walker(&self, x: f64, y: f64, immediate: bool, fp: &Floorplan) {
        let mut inner = self.inner.lock().unwrap();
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
        let mut inner = self.inner.lock().unwrap();
        inner.phase += dt * 4.5;

        if !inner.paused {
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
        let phase = inner.phase;
        let walkers_snap = inner.walkers.clone();

        let mut samples = Vec::with_capacity(aps.len() * sensors.len());
        for (ai, ap) in aps.iter().enumerate() {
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

            for (si, sensor) in sensors.iter().enumerate() {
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
                for (wi, w) in walkers_snap.iter().enumerate() {
                    let excess = fresnel_excess_path(ap.x, ap.y, sensor.x, sensor.y, w.x, w.y);
                    let speed = w.vx.hypot(w.vy);
                    let spatial_weight = (-excess / 0.26).exp();
                    let near_end = (-(dist(ap.x, ap.y, w.x, w.y).min(dist(sensor.x, sensor.y, w.x, w.y)))
                        / 0.85)
                        .exp();
                    let influence = spatial_weight.max(near_end * 0.35);

                    if influence > 0.05 {
                        let osc = 0.55
                            + 0.45
                                * (phase * (1.2 + 0.35 * wi as f64) + (ai * 3 + si) as f64).sin();
                        let mut body_drop = influence * (4.2 + 3.4 * osc);
                        if speed < 0.05 {
                            body_drop *= 0.35;
                        }
                        total_body_loss += body_drop;
                        total_doppler += influence * (0.15 + speed * 0.65);
                    }
                }

                rssi = clamp(
                    rssi - total_body_loss + inner.rng.next_normal() * (0.22 + total_doppler * 0.95),
                    -98.0,
                    -18.0,
                );

                let mut csi = Vec::with_capacity(52);
                let base_amp = 18.0 + (rssi + 95.0) * 0.45;
                for k in 0..52 {
                    let kf = k as f64 / 52.0;
                    let static_env = base_amp
                        * (0.85 + 0.25 * (kf * std::f64::consts::PI * 3.0 + (ai + si) as f64).sin());
                    let dyn_term = total_doppler
                        * 5.2
                        * (kf * std::f64::consts::PI * 7.0 + phase * 1.7 + (ai * 2 + si) as f64)
                            .sin();
                    let noise = inner.rng.next_normal() * (0.28 + total_doppler * 1.1);
                    csi.push(round2((static_env + dyn_term + noise).max(1.0)));
                }

                samples.push(SignalSample {
                    bssid: bssid.clone(),
                    ssid: ap.label.clone(),
                    channel: ch,
                    freq_mhz: freq,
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
}
