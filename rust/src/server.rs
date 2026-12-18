use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::{
    SimulatorController, SourceHealth, detect_wireless_interfaces, parse_udp_packet,
    run_linux_iw_loop, run_linux_proc_loop, run_udp_csi_loop, validate_source_wifi_interface,
};
use crate::macos_wifi::run_macos_wifi_loop;
use crate::engine::Mapper;
use crate::json::{self, Json};
use crate::model::{CaptureStatus, Floorplan, SignalFrame, SourceMode, TelemetrySnapshot, now_ms};
use crate::store::{Store, preset_floorplan};

const INDEX_HTML: &str = include_str!("../../internal/server/web/index.html");
const STYLES_CSS: &str = include_str!("../../internal/server/web/styles.css");
const APP_JS: &str = include_str!("../../internal/server/web/app.js");

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: String,
    pub initial_mode: SourceMode,
    pub interface: String,
    pub udp_addr: String,
    pub broadcast_hz: u64,
}

struct ActiveSourceState {
    mode: SourceMode,
    iface: String,
    udp_addr: String,
    stop: Option<Arc<AtomicBool>>,
    health: Arc<RwLock<SourceHealth>>,
    replaying: bool,
    replay_stop: Option<Arc<AtomicBool>>,
}

pub struct AppServer {
    cfg: ServerConfig,
    store: Arc<Store>,
    mapper: Arc<Mapper>,
    sim: Arc<SimulatorController>,
    frame_tx: SyncSender<SignalFrame>,
    source_state: Mutex<ActiveSourceState>,
    subscribers: Mutex<Vec<SyncSender<Arc<String>>>>,
    shutdown: Arc<AtomicBool>,
}

impl AppServer {
    pub fn new(cfg: ServerConfig) -> Result<Arc<Self>, String> {
        let store = Arc::new(Store::new(&cfg.data_dir)?);
        let fp = store.load_floorplan()?;
        let mapper = Arc::new(Mapper::new(fp));
        let sim = Arc::new(SimulatorController::new());
        let (frame_tx, frame_rx) = mpsc::sync_channel::<SignalFrame>(128);
        let shutdown = Arc::new(AtomicBool::new(false));

        let srv = Arc::new(Self {
            source_state: Mutex::new(ActiveSourceState {
                mode: cfg.initial_mode,
                iface: cfg.interface.clone(),
                udp_addr: cfg.udp_addr.clone(),
                stop: None,
                health: Arc::new(RwLock::new(SourceHealth::default())),
                replaying: false,
                replay_stop: None,
            }),
            cfg,
            store: store.clone(),
            mapper: mapper.clone(),
            sim,
            frame_tx,
            subscribers: Mutex::new(Vec::new()),
            shutdown: shutdown.clone(),
        });

        // Background frame ingestion worker.
        let worker_shutdown = shutdown.clone();
        let worker_srv = srv.clone();
        thread::spawn(move || {
            while !worker_shutdown.load(Ordering::Relaxed) {
                match frame_rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(frame) => {
                        let (active_mode, replaying) = {
                            let st = worker_srv.source_state.lock().unwrap();
                            (st.mode, st.replaying)
                        };
                        if !replaying
                            && frame.source_mode != active_mode
                            && frame.source_mode != SourceMode::UdpCsi
                        {
                            continue;
                        }
                        store.append_frame(&frame);
                        mapper.process_frame(frame);
                    }
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        // Start initial capture source.
        srv.switch_source(
            srv.cfg.initial_mode,
            srv.cfg.interface.clone(),
            srv.cfg.udp_addr.clone(),
        );

        // Background SSE broadcaster thread.
        let bcast_srv = srv.clone();
        let hz = srv.cfg.broadcast_hz.max(1);
        let interval = Duration::from_millis((1000 / hz).max(40));
        thread::spawn(move || {
            while !bcast_srv.shutdown.load(Ordering::Relaxed) {
                thread::sleep(interval);
                bcast_srv.broadcast_snapshot();
            }
        });

        Ok(srv)
    }

    #[allow(dead_code)]
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let mut st = self.source_state.lock().unwrap();
        if let Some(s) = st.stop.take() {
            s.store(true, Ordering::Relaxed);
        }
        if let Some(s) = st.replay_stop.take() {
            s.store(true, Ordering::Relaxed);
        }
    }

    pub fn switch_source(self: &Arc<Self>, mode: SourceMode, iface: String, udp_addr: String) {
        let mut st = self.source_state.lock().unwrap();
        if let Some(prev) = st.stop.take() {
            prev.store(true, Ordering::Relaxed);
        }
        if let Some(prev_rep) = st.replay_stop.take() {
            prev_rep.store(true, Ordering::Relaxed);
            st.replaying = false;
        }
        let trimmed_iface = iface.trim();
        if trimmed_iface.is_empty() || trimmed_iface.eq_ignore_ascii_case("auto") {
            st.iface.clear();
        } else {
            st.iface = trimmed_iface.to_string();
        }
        if !udp_addr.is_empty() {
            st.udp_addr = udp_addr;
        }
        st.mode = mode;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let health = Arc::new(RwLock::new(SourceHealth::default()));
        st.stop = Some(stop_flag.clone());
        st.health = health.clone();

        let iface_arg = st.iface.clone();
        let udp_arg = st.udp_addr.clone();
        drop(st);

        self.mapper.reset_signals();
        let tx = self.frame_tx.clone();
        let global_stop = self.shutdown.clone();

        match mode {
            SourceMode::LinuxIW => {
                thread::spawn(move || {
                    let combined = combine_stop(stop_flag, global_stop);
                    run_linux_iw_loop(iface_arg, combined, health, tx);
                });
            }
            SourceMode::LinuxProc => {
                thread::spawn(move || {
                    let combined = combine_stop(stop_flag, global_stop);
                    run_linux_proc_loop(iface_arg, combined, health, tx);
                });
            }
            SourceMode::MacOSWifi => {
                thread::spawn(move || {
                    let combined = combine_stop(stop_flag, global_stop);
                    run_macos_wifi_loop(iface_arg, combined, health, tx);
                });
            }
            SourceMode::UdpCsi => {
                thread::spawn(move || {
                    let combined = combine_stop(stop_flag, global_stop);
                    run_udp_csi_loop(udp_arg, combined, health, tx);
                });
            }
            SourceMode::Simulator => {
                let mapper = self.mapper.clone();
                let sim = self.sim.clone();
                thread::spawn(move || {
                    if let Ok(mut h) = health.write() {
                        h.healthy = true;
                        h.iface_name = "sim0 (virtual 5GHz/2.4GHz RF)".into();
                        h.message = sim.status_text();
                    }
                    let mut last = Instant::now();
                    while !stop_flag.load(Ordering::Relaxed)
                        && !global_stop.load(Ordering::Relaxed)
                    {
                        thread::sleep(Duration::from_millis(125));
                        let dt = last.elapsed().as_secs_f64().clamp(0.05, 1.0);
                        last = Instant::now();
                        let fp = mapper.get_floorplan();
                        let frame = sim.step_and_synthesize(now_ms(), dt, &fp);
                        if let Ok(mut h) = health.write() {
                            h.healthy = true;
                            h.message = sim.status_text();
                        }
                        let _ = tx.try_send(frame);
                    }
                });
            }
        }
    }

    pub fn capture_status(&self) -> CaptureStatus {
        let st = self.source_state.lock().unwrap();
        let mode = st.mode;
        let udp_addr = st.udp_addr.clone();
        let replaying = st.replaying;
        let health = st.health.read().unwrap().clone();
        drop(st);

        let (recording, recording_name) = self.store.recording_status();
        let (healthy, msg) = if replaying {
            (true, "replaying recorded session".to_string())
        } else {
            (health.healthy, health.message)
        };

        CaptureStatus {
            backend: "rust".to_string(),
            mode,
            interface: health.iface_name,
            udp_addr,
            healthy,
            status_message: msg,
            sample_rate_hz: 0.0,
            frames_received: 0,
            available_ifaces: detect_wireless_interfaces(),
            os: std::env::consts::OS.to_string(),
            connected_ssid: health.connected_ssid,
            known_ssids: health.known_ssids,
            ssid_redacted: health.ssid_redacted,
            recording,
            recording_name,
            replaying,
            calibrating: false,
            calibrate_pct: 0,
        }
    }

    pub fn current_snapshot(&self) -> TelemetrySnapshot {
        let cs = self.capture_status();
        let sim_active = cs.mode == SourceMode::Simulator && !cs.replaying;
        let sim_state = self.sim.state(sim_active);
        self.mapper.snapshot(cs, sim_state)
    }

    fn broadcast_snapshot(&self) {
        let has_subs = {
            let subs = self.subscribers.lock().unwrap();
            !subs.is_empty()
        };
        if !has_subs {
            return;
        }
        let payload = Arc::new(self.current_snapshot().to_json().to_json_string());
        let mut subs = self.subscribers.lock().unwrap();
        subs.retain(|tx| match tx.try_send(payload.clone()) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => true, // Drop frame for slow client, keep open
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        });
    }

    /// Runs the blocking TCP HTTP/1.1 + SSE accept loop on an existing TcpListener.
    pub fn serve_listener(self: &Arc<Self>, listener: TcpListener) {
        let _ = listener.set_nonblocking(true);
        while !self.shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let srv = self.clone();
                    thread::spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        srv.handle_connection(stream);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    fn handle_connection(self: &Arc<Self>, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let peer = stream
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "http-client".into());

        let Ok(req) = read_http_request(&mut stream) else {
            return;
        };

        if req.method == "GET" && req.path == "/api/stream" {
            self.handle_sse(stream);
            return;
        }

        let (status, content_type, body) = self.route_request(&req, &peer);
        let _ = write_http_response(&mut stream, status, content_type, body.as_bytes());
    }

    fn handle_sse(self: &Arc<Self>, mut stream: TcpStream) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let headers = "HTTP/1.1 200 OK\r\n\
            Content-Type: text/event-stream\r\n\
            Cache-Control: no-cache\r\n\
            Connection: keep-alive\r\n\
            X-Accel-Buffering: no\r\n\r\n";
        if stream.write_all(headers.as_bytes()).is_err() {
            return;
        }

        // Send initial snapshot immediately.
        let init_json = self.current_snapshot().to_json().to_json_string();
        if write!(stream, "data: {init_json}\n\n").is_err() || stream.flush().is_err() {
            return;
        }

        let (tx, rx) = mpsc::sync_channel::<Arc<String>>(4);
        self.subscribers.lock().unwrap().push(tx);

        let mut last_send = Instant::now();
        while !self.shutdown.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(payload) => {
                    if write!(stream, "data: {payload}\n\n").is_err() || stream.flush().is_err() {
                        break;
                    }
                    last_send = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {
                    if last_send.elapsed() >= Duration::from_secs(15) {
                        if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err()
                        {
                            break;
                        }
                        last_send = Instant::now();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn route_request(self: &Arc<Self>, req: &HttpRequest, peer: &str) -> (u16, &'static str, String) {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/") | ("GET", "/index.html") => (200, "text/html; charset=utf-8", INDEX_HTML.into()),
            ("GET", "/styles.css") => (200, "text/css; charset=utf-8", STYLES_CSS.into()),
            ("GET", "/app.js") => (200, "application/javascript; charset=utf-8", APP_JS.into()),

            ("GET", "/api/health") => {
                let mut m = Json::obj();
                m.insert("status".into(), Json::Str("ok".into()));
                m.insert("backend".into(), Json::Str("rust".into()));
                m.insert("os".into(), Json::Str(std::env::consts::OS.into()));
                m.insert("arch".into(), Json::Str(std::env::consts::ARCH.into()));
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("GET", "/api/state") => {
                let recs = self.store.list_recordings();
                let mut m = Json::obj();
                m.insert("floorplan".into(), self.mapper.get_floorplan().to_json());
                m.insert("telemetry".into(), self.current_snapshot().to_json());
                m.insert(
                    "recordings".into(),
                    Json::Arr(recs.iter().map(|r| r.to_json()).collect()),
                );
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("PUT", "/api/floorplan") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid floorplan JSON");
                };
                let Some(fp) = Floorplan::from_json(&j) else {
                    return json_err(400, "invalid floorplan fields");
                };
                self.mapper.set_floorplan(fp);
                let saved = self.mapper.get_floorplan();
                if let Err(e) = self.store.save_floorplan(&saved) {
                    return json_err(500, &e);
                }
                (200, "application/json", saved.to_json().to_json_string())
            }

            ("POST", "/api/floorplan/preset") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let preset = j.get_str("preset").unwrap_or("apartment");
                let fp = preset_floorplan(preset);
                self.mapper.set_floorplan(fp);
                let saved = self.mapper.get_floorplan();
                let _ = self.store.save_floorplan(&saved);
                (200, "application/json", saved.to_json().to_json_string())
            }

            ("POST", "/api/fingerprints") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let x = j.get_f64("x").unwrap_or(0.0);
                let y = j.get_f64("y").unwrap_or(0.0);
                let label = j.get_str("label").unwrap_or("");
                let mode = self.source_state.lock().unwrap().mode;

                let fp_res = if mode == SourceMode::Simulator {
                    Ok(self.mapper.capture_simulated_fingerprint_at(x, y, label))
                } else {
                    self.mapper.capture_fingerprint(x, y, label)
                };
                match fp_res {
                    Ok(fp) => {
                        let floorplan = self.mapper.get_floorplan();
                        let _ = self.store.save_floorplan(&floorplan);
                        let mut m = Json::obj();
                        m.insert("fingerprint".into(), fp.to_json());
                        m.insert("floorplan".into(), floorplan.to_json());
                        (200, "application/json", Json::Obj(m).to_json_string())
                    }
                    Err(e) => json_err(400, &e),
                }
            }

            ("DELETE", "/api/fingerprints") => {
                let id = req.query.get("id").map(String::as_str).unwrap_or("");
                self.mapper.clear_fingerprints(id);
                let saved = self.mapper.get_floorplan();
                let _ = self.store.save_floorplan(&saved);
                (200, "application/json", saved.to_json().to_json_string())
            }

            ("POST", "/api/source") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let thresh = j.get_f64("motion_threshold");
                let path_loss = j.get_f64("path_loss_exponent");
                if thresh.is_some() || path_loss.is_some() {
                    let mut fp = self.mapper.get_floorplan();
                    if let Some(t) = thresh {
                        fp.calibration.motion_threshold = t;
                    }
                    if let Some(pl) = path_loss {
                        fp.calibration.path_loss_exponent = pl;
                    }
                    self.mapper.set_floorplan(fp);
                    let _ = self.store.save_floorplan(&self.mapper.get_floorplan());
                }
                if let Some(mode_str) = j.get_str("mode").filter(|s| !s.is_empty()) {
                    let mode = SourceMode::from_str(mode_str).unwrap_or(SourceMode::Simulator);
                    let raw_iface = j.get_str("interface").unwrap_or("").trim().to_string();
                    let udp = j.get_str("udp_addr").unwrap_or("").to_string();
                    // Reject non-Wi-Fi (e.g. Ethernet) interfaces immediately with HTTP 400.
                    let resolved_iface = if !raw_iface.is_empty()
                        && !raw_iface.eq_ignore_ascii_case("auto")
                    {
                        match validate_source_wifi_interface(mode, &raw_iface) {
                            Ok(valid) => valid,
                            Err(msg) => return json_err(400, &msg),
                        }
                    } else {
                        raw_iface
                    };
                    self.switch_source(mode, resolved_iface, udp);
                }
                (
                    200,
                    "application/json",
                    self.capture_status().to_json().to_json_string(),
                )
            }

            ("POST", "/api/calibration/baseline") => {
                let dur_sec = json::parse(&req.body)
                    .ok()
                    .and_then(|j| j.get_f64("duration_sec"))
                    .filter(|&d| d > 0.0 && d <= 15.0)
                    .unwrap_or(3.0);
                self.mapper.start_calibration((dur_sec * 1000.0) as i64);
                let mut m = Json::obj();
                m.insert("calibrating".into(), Json::Bool(true));
                m.insert("duration_sec".into(), Json::Num(dur_sec));
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("POST", "/api/mesh/config") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                self.mapper.update_mesh_config(
                    j.get_bool("auto_mesh"),
                    j.get_i64("max_nodes").map(|n| n.max(2) as usize),
                    j.get_str("base_ssid"),
                    j.get_str("override_bssid"),
                    j.get_str("override_layer"),
                );
                let snap = self.current_snapshot();
                let mut m = Json::obj();
                m.insert(
                    "mesh_nodes".into(),
                    Json::Arr(snap.mesh_nodes.iter().map(|n| n.to_json()).collect()),
                );
                m.insert(
                    "layers".into(),
                    Json::Arr(snap.layers.iter().map(|l| l.to_json()).collect()),
                );
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("POST", "/api/simulator/control") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                self.sim.update_controls(
                    j.get_bool("paused"),
                    j.get_bool("auto_walk"),
                    j.get_f64("speed_scale"),
                    j.get_i64("person_count").map(|n| n.max(0) as usize),
                );
                if let (Some(mx), Some(my)) = (j.get_f64("move_to_x"), j.get_f64("move_to_y")) {
                    let imm = j.get_bool("immediate").unwrap_or(false);
                    let fp = self.mapper.get_floorplan();
                    self.sim.move_primary_walker(mx, my, imm, &fp);
                }
                (
                    200,
                    "application/json",
                    self.sim.state(true).to_json().to_json_string(),
                )
            }

            ("POST", "/api/ingest") => {
                let Some(frame) = parse_udp_packet(&req.body, peer) else {
                    return json_err(400, "payload requires bssid+rssi or samples[]");
                };
                let count = frame.samples.len();
                let _ = self.frame_tx.try_send(frame);
                let mut m = Json::obj();
                m.insert("accepted_samples".into(), Json::Num(count as f64));
                (202, "application/json", Json::Obj(m).to_json_string())
            }

            ("GET", "/api/recordings") => {
                let recs = self.store.list_recordings();
                (
                    200,
                    "application/json",
                    Json::Arr(recs.iter().map(|r| r.to_json()).collect()).to_json_string(),
                )
            }

            ("POST", "/api/recordings/start") => {
                let label = json::parse(&req.body)
                    .ok()
                    .and_then(|j| j.get_str("label").map(str::to_string))
                    .unwrap_or_default();
                match self.store.start_recording(&label) {
                    Ok(name) => {
                        let mut m = Json::obj();
                        m.insert("recording".into(), Json::Bool(true));
                        m.insert("name".into(), Json::Str(name));
                        (200, "application/json", Json::Obj(m).to_json_string())
                    }
                    Err(e) => json_err(500, &e),
                }
            }

            ("POST", "/api/recordings/stop") => {
                let stopped = self.store.stop_recording();
                let recs = self.store.list_recordings();
                let mut m = Json::obj();
                m.insert("recording".into(), Json::Bool(false));
                m.insert("stopped".into(), Json::Str(stopped));
                m.insert(
                    "recordings".into(),
                    Json::Arr(recs.iter().map(|r| r.to_json()).collect()),
                );
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("POST", "/api/recordings/replay") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let name = j.get_str("name").unwrap_or("");
                let frames = match self.store.load_recording(name) {
                    Ok(f) => f,
                    Err(e) => return json_err(404, &e),
                };
                if frames.is_empty() {
                    return json_err(400, "recording has no frames");
                }
                let frame_count = frames.len();
                let replay_stop = Arc::new(AtomicBool::new(false));
                {
                    let mut st = self.source_state.lock().unwrap();
                    if let Some(s) = st.stop.take() {
                        s.store(true, Ordering::Relaxed);
                    }
                    if let Some(s) = st.replay_stop.take() {
                        s.store(true, Ordering::Relaxed);
                    }
                    st.replaying = true;
                    st.replay_stop = Some(replay_stop.clone());
                }
                self.mapper.reset_signals();

                let srv = self.clone();
                thread::spawn(move || {
                    for (i, mut fr) in frames.into_iter().enumerate() {
                        if replay_stop.load(Ordering::Relaxed)
                            || srv.shutdown.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        fr.timestamp_ms = now_ms();
                        let _ = srv.frame_tx.try_send(fr);
                        let _ = i;
                        thread::sleep(Duration::from_millis(120));
                    }
                    if let Ok(mut st) = srv.source_state.lock() {
                        st.replaying = false;
                    }
                });

                let mut m = Json::obj();
                m.insert("replaying".into(), Json::Bool(true));
                m.insert("frames".into(), Json::Num(frame_count as f64));
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            _ => json_err(404, "not found"),
        }
    }
}

fn combine_stop(a: Arc<AtomicBool>, b: Arc<AtomicBool>) -> Arc<AtomicBool> {
    let out = Arc::new(AtomicBool::new(false));
    let out_c = out.clone();
    thread::spawn(move || {
        while !a.load(Ordering::Relaxed) && !b.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(80));
        }
        out_c.store(true, Ordering::Relaxed);
    });
    out
}

fn json_err(code: u16, msg: &str) -> (u16, &'static str, String) {
    let mut m = Json::obj();
    m.insert("error".into(), Json::Str(msg.into()));
    (code, "application/json", Json::Obj(m).to_json_string())
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    body: String,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    let n = reader.read_line(&mut req_line).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("empty request".into());
    }
    let parts: Vec<&str> = req_line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return Err("malformed request line".into());
    }
    let method = parts[0].to_uppercase();
    let raw_target = parts[1];
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), parse_query(q)),
        None => (raw_target.to_string(), HashMap::new()),
    };

    let mut content_length: usize = 0;
    let mut is_chunked = false;
    let mut header_count = 0;
    loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if bytes == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_count += 1;
        if header_count > 128 {
            return Err("too many headers".into());
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0).min(8 * 1024 * 1024);
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        }
    }

    let body = if is_chunked {
        let mut buf = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line).is_err() {
                break;
            }
            let size_hex = size_line.trim().split(';').next().unwrap_or("0");
            let size = usize::from_str_radix(size_hex, 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut chunk = vec![0u8; size];
            if reader.read_exact(&mut chunk).is_err() {
                break;
            }
            buf.extend_from_slice(&chunk);
            let mut crlf = String::new();
            let _ = reader.read_line(&mut crlf);
        }
        String::from_utf8_lossy(&buf).to_string()
    } else if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        String::from_utf8_lossy(&buf).to_string()
    } else {
        String::new()
    };

    Ok(HttpRequest {
        method,
        path,
        query,
        body,
    })
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(method: &str, path: &str, body: &str) -> HttpRequest {
        let (clean_path, query) = match path.split_once('?') {
            Some((p, q)) => (p.to_string(), parse_query(q)),
            None => (path.to_string(), HashMap::new()),
        };
        HttpRequest {
            method: method.to_string(),
            path: clean_path,
            query,
            body: body.to_string(),
        }
    }

    #[test]
    fn test_rust_server_routes_and_telemetry() {
        let tmp = std::env::temp_dir().join(format!("wavemap-rust-test-{}", now_ms()));
        let srv = AppServer::new(ServerConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            initial_mode: SourceMode::Simulator,
            interface: String::new(),
            udp_addr: ":0".into(),
            broadcast_hz: 10,
        })
        .expect("create server");

        thread::sleep(Duration::from_millis(350));

        // 1. Embedded HTML + static assets
        let (code, ct, body) = srv.route_request(&mk_req("GET", "/", ""), "127.0.0.1");
        assert_eq!(code, 200);
        assert!(ct.contains("text/html"));
        assert!(body.contains("WaveMap"));

        // 2. Health reports rust backend
        let (code, _, health) = srv.route_request(&mk_req("GET", "/api/health", ""), "127.0.0.1");
        assert_eq!(code, 200);
        assert!(health.contains("\"backend\":\"rust\""));

        // 3. State returns live single-room floorplan, mesh nodes & simulator signals
        let (code, _, st) = srv.route_request(&mk_req("GET", "/api/state", ""), "127.0.0.1");
        assert_eq!(code, 200);
        assert!(st.contains("Current Room") && st.contains("HomeMesh-5G") && st.contains("mesh_nodes"));

        // 4. POST /api/fingerprints records a survey point
        let (code, _, fp_resp) = srv.route_request(
            &mk_req("POST", "/api/fingerprints", r#"{"x":3.2,"y":2.8,"label":"Desk"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 200);
        assert!(fp_resp.contains("\"mean_rssi\""));

        // 5. POST /api/ingest accepts CSI/RSSI JSON
        let (code, _, ing_resp) = srv.route_request(
            &mk_req(
                "POST",
                "/api/ingest",
                r#"{"source_node":"node-west","bssid":"aa:bb:cc:11:22:01","rssi":-57.5,"csi":[20,21,22]}"#,
            ),
            "127.0.0.1",
        );
        assert_eq!(code, 202);
        assert!(ing_resp.contains("\"accepted_samples\":1"));

        // 6. Snapshot encodes valid JSON for SSE streaming
        let snap_json = srv.current_snapshot().to_json().to_json_string();
        let parsed = json::parse(&snap_json).expect("valid snapshot JSON");
        assert_eq!(parsed.get("capture").and_then(|c| c.get_str("backend")), Some("rust"));

        srv.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
