mod capture;
mod engine;
mod json;
mod llm;
mod macos_wifi;
mod model;
mod rfmath;
mod server;
mod store;

use std::env;
use std::net::{TcpListener, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::{
    detect_wireless_interfaces, is_valid_udp_addr, validate_source_wifi_interface,
};
use crate::json::Json;
use crate::model::SourceMode;
use crate::rfmath::round2;
use crate::server::{AppServer, ServerConfig, is_loopback_listen_addr};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("emit-udp") {
        run_udp_emitter(&args[2..]);
        return;
    }

    let mut listen_addr = "127.0.0.1:8080".to_string();
    let mut data_dir = "./data".to_string();
    let mut mode_str = "auto".to_string();
    let mut iface = String::new();
    let mut udp_addr = "127.0.0.1:5500".to_string();
    let mut hz: u64 = 8;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" | "-listen" => {
                if let Some(v) = args.get(i + 1) {
                    listen_addr = v.clone();
                    i += 1;
                }
            }
            "--data-dir" | "-data-dir" => {
                if let Some(v) = args.get(i + 1) {
                    data_dir = v.clone();
                    i += 1;
                }
            }
            "--mode" | "-mode" => {
                if let Some(v) = args.get(i + 1) {
                    mode_str = v.clone();
                    i += 1;
                }
            }
            "--iface" | "-iface" => {
                if let Some(v) = args.get(i + 1) {
                    iface = v.clone();
                    i += 1;
                }
            }
            "--udp-addr" | "-udp-addr" => {
                if let Some(v) = args.get(i + 1) {
                    udp_addr = v.clone();
                    i += 1;
                }
            }
            "--hz" | "-hz" => {
                if let Some(v) = args.get(i + 1) {
                    hz = v.parse::<u64>().unwrap_or(8);
                    i += 1;
                }
            }
            "--help" | "-h" => {
                print_usage();
                return;
            }
            _ => {}
        }
        i += 1;
    }

    let mode = resolve_mode(&mode_str);
    hz = hz.clamp(1, 60);
    if !is_valid_udp_addr(&udp_addr) {
        eprintln!("invalid --udp-addr '{udp_addr}': expected host:port or :port");
        std::process::exit(1);
    }
    if !iface.trim().is_empty() && !iface.trim().eq_ignore_ascii_case("auto") {
        if let Err(msg) = validate_source_wifi_interface(mode, &iface) {
            eprintln!("WARNING: {msg}");
        }
    }
    let bind_addr = if listen_addr.starts_with(':') {
        format!("0.0.0.0{listen_addr}")
    } else {
        listen_addr.clone()
    };
    let loopback_only = is_loopback_listen_addr(&bind_addr);
    if !loopback_only {
        eprintln!(
            "SECURITY WARNING: binding unauthenticated HTTP API to {bind_addr}; prefer 127.0.0.1:8080 or protect with a firewall/reverse proxy."
        );
    }
    if mode == SourceMode::UdpCsi && !is_loopback_listen_addr(&udp_addr) {
        eprintln!(
            "SECURITY WARNING: binding unauthenticated UDP CSI ingest to non-loopback address {udp_addr}; restrict with a firewall or bind to 127.0.0.1:5500."
        );
    }
    let display_url = if listen_addr.starts_with(':') {
        format!("http://localhost{listen_addr}")
    } else {
        format!("http://{listen_addr}")
    };

    let srv = match AppServer::new(ServerConfig {
        data_dir,
        initial_mode: mode,
        interface: iface,
        udp_addr,
        broadcast_hz: hz,
        loopback_only,
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to initialize WaveMap Rust server: {e}");
            std::process::exit(1);
        }
    };

    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {bind_addr}: {e}");
            std::process::exit(1);
        }
    };

    eprintln!(
        "WaveMap (Rust backend) Wi-Fi Room Mapper & Movement Tracker starting on {display_url} (mode={}, os={}/{})",
        mode.as_str(),
        env::consts::OS,
        env::consts::ARCH
    );

    srv.serve_listener(listener);
}

fn resolve_mode(flag_val: &str) -> SourceMode {
    match flag_val {
        "simulator" => SourceMode::Simulator,
        "linux_iw" => SourceMode::LinuxIW,
        "linux_proc" => SourceMode::LinuxProc,
        "macos_wifi" => SourceMode::MacOSWifi,
        "udp_csi" => SourceMode::UdpCsi,
        _ => {
            if cfg!(target_os = "macos") && !detect_wireless_interfaces().is_empty() {
                SourceMode::MacOSWifi
            } else if cfg!(target_os = "linux") && !detect_wireless_interfaces().is_empty() {
                SourceMode::LinuxIW
            } else {
                SourceMode::Simulator
            }
        }
    }
}

fn print_usage() {
    println!(
        "WaveMap (Rust Backend) - Wi-Fi Room Mapper & Movement Tracker (Linux / macOS)\n\n\
         Usage:\n\
         \twavemap [--listen 127.0.0.1:8080] [--data-dir ./data] [--mode auto|macos_wifi|linux_iw|linux_proc|udp_csi|simulator] [--iface en0|wlan0] [--udp-addr 127.0.0.1:5500] [--hz 8]\n\
         \twavemap emit-udp [--target 127.0.0.1:5500] [--node node-west] [--bssid aa:bb:cc:11:22:01] [--duration 20s]"
    );
}

fn run_udp_emitter(args: &[String]) {
    let mut target = "127.0.0.1:5500".to_string();
    let mut node = "node-west".to_string();
    let mut bssid = "aa:bb:cc:11:22:01".to_string();
    let mut duration_secs: u64 = 20;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--target" | "-target" => {
                if let Some(v) = args.get(i + 1) {
                    target = v.clone();
                    i += 1;
                }
            }
            "--node" | "-node" => {
                if let Some(v) = args.get(i + 1) {
                    node = v.clone();
                    i += 1;
                }
            }
            "--bssid" | "-bssid" => {
                if let Some(v) = args.get(i + 1) {
                    bssid = v.clone();
                    i += 1;
                }
            }
            "--duration" | "-duration" => {
                if let Some(v) = args.get(i + 1) {
                    let clean = v.trim_end_matches('s');
                    duration_secs = clean.parse::<u64>().unwrap_or(20).clamp(1, 3600);
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let sock = UdpSocket::bind("0.0.0.0:0").expect("bind UDP client socket");
    eprintln!(
        "Emitting UDP CSI/RSSI telemetry to {target} (node={node}, bssid={bssid}) for {duration_secs}s..."
    );
    let end = Instant::now() + Duration::from_secs(duration_secs);
    let mut t = 0.0_f64;

    while Instant::now() < end {
        t += 0.25;
        let motion = if (t * 0.35).sin() > 0.1 {
            ((t * 0.35).sin() - 0.1) * 1.1
        } else {
            0.0
        };
        let rssi = -54.0 - motion * 7.5 + (t * 2.1).sin() * motion * 1.8;
        let mut csi = Vec::with_capacity(52);
        for k in 0..52 {
            let amp = 22.0
                + 4.0 * (k as f64 * 0.18).sin()
                + motion * 8.5 * (k as f64 * 0.45 + t * 2.0).sin();
            csi.push(Json::Num(round2(amp)));
        }
        let mut pkt = Json::obj();
        pkt.insert("source_node".into(), Json::Str(node.clone()));
        pkt.insert("bssid".into(), Json::Str(bssid.clone()));
        pkt.insert("ssid".into(), Json::Str("UDP-CSI-AP".into()));
        pkt.insert("freq_mhz".into(), Json::Num(5180.0));
        pkt.insert("rssi".into(), Json::Num(round2(rssi)));
        pkt.insert("csi".into(), Json::Arr(csi));
        let payload = Json::Obj(pkt).to_json_string();
        let _ = sock.send_to(payload.as_bytes(), &target);
        thread::sleep(Duration::from_millis(125));
    }
    println!("UDP emission complete.");
}
