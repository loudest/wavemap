use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::{
    SimulatorController, SourceHealth, detect_wireless_interfaces, is_valid_udp_addr,
    parse_udp_packet, run_linux_iw_loop, run_linux_proc_loop, run_udp_csi_loop,
    validate_source_wifi_interface,
};
use crate::macos_wifi::run_macos_wifi_loop;
use crate::engine::Mapper;
use crate::json::{self, Json};
use crate::model::{CaptureStatus, Floorplan, SignalFrame, SourceMode, TelemetrySnapshot, now_ms};
use crate::store::{Store, preset_floorplan};

const INDEX_HTML: &str = include_str!("../../internal/server/web/index.html");
const STYLES_CSS: &str = include_str!("../../internal/server/web/styles.css");
const APP_JS: &str = include_str!("../../internal/server/web/app.js");
const LLM_WORKER_JS: &str = include_str!("../../internal/server/web/llm-worker.js");

const MAX_REQUEST_LINE_BYTES: usize = 4096;
const MAX_HEADER_LINE_BYTES: usize = 8192;
const MAX_TOTAL_HEADER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_QUERY_PARAMS: usize = 64;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const READ_BODY_CHUNK_BYTES: usize = 8 * 1024;
const MAX_CHUNKS: usize = 4096;
const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(15);
const MAX_CONCURRENT_CONNS: usize = 128;
const MAX_SSE_SUBSCRIBERS: usize = 32;

const SECURITY_HEADERS: &str = "\
Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'\r\n\
X-Content-Type-Options: nosniff\r\n\
X-Frame-Options: DENY\r\n\
Referrer-Policy: no-referrer\r\n\
Cross-Origin-Resource-Policy: same-origin\r\n\
Cross-Origin-Opener-Policy: same-origin\r\n\
Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()\r\n";

const WORKER_CSP_BROWSER_LLM: &str = "\
Content-Security-Policy: default-src 'none'; script-src https://cdn.jsdelivr.net/npm/ 'wasm-unsafe-eval'; worker-src 'none'; connect-src https://cdn.jsdelivr.net/npm/ https://raw.githubusercontent.com/mlc-ai/binary-mlc-llm-libs/ https://huggingface.co https://*.huggingface.co https://hf.co https://*.hf.co data: blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\n\
X-Content-Type-Options: nosniff\r\n\
X-Frame-Options: DENY\r\n\
Referrer-Policy: no-referrer\r\n\
Cross-Origin-Resource-Policy: same-origin\r\n\
Cross-Origin-Opener-Policy: same-origin\r\n\
Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()\r\n";

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: String,
    pub initial_mode: SourceMode,
    pub interface: String,
    pub udp_addr: String,
    pub broadcast_hz: u64,
    pub loopback_only: bool,
    pub bound_addr: Option<std::net::SocketAddr>,
}

struct ActiveSourceState {
    mode: SourceMode,
    iface: String,
    udp_addr: String,
    stop: Option<Arc<AtomicBool>>,
    health: Arc<RwLock<SourceHealth>>,
    replaying: bool,
    replay_id: u64,
    replay_stop: Option<Arc<AtomicBool>>,
}

pub struct AppServer {
    cfg: ServerConfig,
    loopback_only: AtomicBool,
    bound_addr: RwLock<Option<std::net::SocketAddr>>,
    store: Arc<Store>,
    mapper: Arc<Mapper>,
    sim: Arc<SimulatorController>,
    frame_tx: SyncSender<SignalFrame>,
    switch_lock: Mutex<()>,
    source_state: Mutex<ActiveSourceState>,
    subscribers: Arc<Mutex<HashMap<u64, SyncSender<Arc<String>>>>>,
    next_sub_id: AtomicU64,
    active_conns: Arc<AtomicUsize>,
    llm_refine_inflight: Arc<AtomicBool>,
    replay_loading: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

struct InflightGuard(Arc<AtomicBool>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct SseGuard {
    id: u64,
    subs: Arc<Mutex<HashMap<u64, SyncSender<Arc<String>>>>>,
}

impl Drop for SseGuard {
    fn drop(&mut self) {
        let mut subs = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        subs.remove(&self.id);
    }
}

impl AppServer {
    pub fn new(cfg: ServerConfig) -> Result<Arc<Self>, String> {
        let store = Arc::new(Store::new(&cfg.data_dir)?);
        let fp = store.load_floorplan()?;
        let mapper = Arc::new(Mapper::new(fp));
        let sim = Arc::new(SimulatorController::new());
        let (frame_tx, frame_rx) = mpsc::sync_channel::<SignalFrame>(128);
        let shutdown = Arc::new(AtomicBool::new(false));

        let initial_loopback = cfg
            .bound_addr
            .map(|a| a.ip().is_loopback())
            .unwrap_or(cfg.loopback_only);
        let initial_bound = cfg.bound_addr;
        let srv = Arc::new(Self {
            source_state: Mutex::new(ActiveSourceState {
                mode: cfg.initial_mode,
                iface: cfg.interface.clone(),
                udp_addr: cfg.udp_addr.clone(),
                stop: None,
                health: Arc::new(RwLock::new(SourceHealth::default())),
                replaying: false,
                replay_id: 0,
                replay_stop: None,
            }),
            loopback_only: AtomicBool::new(initial_loopback),
            bound_addr: RwLock::new(initial_bound),
            cfg,
            store: store.clone(),
            mapper: mapper.clone(),
            sim,
            frame_tx,
            switch_lock: Mutex::new(()),
            subscribers: Arc::new(Mutex::new(HashMap::new())),
            next_sub_id: AtomicU64::new(1),
            active_conns: Arc::new(AtomicUsize::new(0)),
            llm_refine_inflight: Arc::new(AtomicBool::new(false)),
            replay_loading: Arc::new(AtomicBool::new(false)),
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
                            let st = worker_srv
                                .source_state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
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
        let hz = srv.cfg.broadcast_hz.clamp(1, 60);
        let interval = Duration::from_millis((1000 / hz).max(16));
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
        let mut st = self.source_state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = st.stop.take() {
            s.store(true, Ordering::Relaxed);
        }
        if let Some(s) = st.replay_stop.take() {
            s.store(true, Ordering::Relaxed);
        }
    }

    pub fn set_bound_addr(&self, addr: std::net::SocketAddr) {
        self.loopback_only
            .store(addr.ip().is_loopback(), Ordering::Release);
        let mut guard = self.bound_addr.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(addr);
    }

    fn bound_ip_and_port(&self) -> (Option<IpAddr>, u16) {
        let guard = self.bound_addr.read().unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(a) => (Some(a.ip()), a.port()),
            None => (None, 0),
        }
    }

    pub fn switch_source(self: &Arc<Self>, mode: SourceMode, iface: String, udp_addr: String) {
        let _switch_guard = self.switch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.source_state.lock().unwrap_or_else(|e| e.into_inner());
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
        let st = self.source_state.lock().unwrap_or_else(|e| e.into_inner());
        let mode = st.mode;
        let udp_addr = st.udp_addr.clone();
        let replaying = st.replaying;
        let health = st.health.read().unwrap_or_else(|e| e.into_inner()).clone();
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
            let subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            !subs.is_empty()
        };
        if !has_subs {
            return;
        }
        let payload = Arc::new(self.current_snapshot().to_json().to_json_string());
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subs.retain(|_, tx| match tx.try_send(payload.clone()) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => true, // Drop frame for slow client, keep open
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        });
    }

    /// Runs the blocking TCP HTTP/1.1 + SSE accept loop on an existing TcpListener.
    pub fn serve_listener(self: &Arc<Self>, listener: TcpListener) {
        if let Ok(local) = listener.local_addr() {
            self.set_bound_addr(local);
        }
        let _ = listener.set_nonblocking(true);
        while !self.shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    let prev = self.active_conns.fetch_add(1, Ordering::Relaxed);
                    if prev >= MAX_CONCURRENT_CONNS {
                        self.active_conns.fetch_sub(1, Ordering::Relaxed);
                        let (code, ct, body) = json_err(503, "server busy");
                        // Explicitly set non-blocking on accepted socket (Linux does not inherit O_NONBLOCK).
                        let _ = stream.set_nonblocking(true);
                        let _ = write_http_response(&mut stream, code, ct, body.as_bytes());
                        continue;
                    }
                    let guard = ConnGuard(self.active_conns.clone());
                    let srv = self.clone();
                    if thread::Builder::new()
                        .spawn(move || {
                            let _guard = guard;
                            let _ = stream.set_nonblocking(false);
                            srv.handle_connection(stream);
                        })
                        .is_err()
                    {
                        continue;
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(25));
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

        let deadline = Instant::now() + REQUEST_READ_DEADLINE;
        let req = {
            let mut reader = BufReader::new(&mut stream);
            let head = match read_http_headers(&mut reader, deadline) {
                Ok(h) => h,
                Err(HttpReadError::Closed) => return,
                Err(err) => {
                    drop(reader);
                    send_http_read_err(&mut stream, err);
                    return;
                }
            };

            // Enforce Host and same-origin guards BEFORE emitting 100 Continue or reading the body.
            if let Err((status, content_type, body)) = self.check_head_guards(&head.method, &head.path, &head.headers) {
                drop(reader);
                let _ = write_http_response(&mut stream, status, content_type, body.as_bytes());
                let _ = stream.shutdown(std::net::Shutdown::Write);
                return;
            }

            match read_http_body(&mut reader, &head, deadline) {
                Ok(body) => HttpRequest {
                    method: head.method,
                    path: head.path,
                    query: head.query,
                    headers: head.headers,
                    body,
                },
                Err(HttpReadError::Closed) => return,
                Err(err) => {
                    drop(reader);
                    send_http_read_err(&mut stream, err);
                    return;
                }
            }
        };

        if req.method == "GET" && req.path == "/api/stream" {
            self.handle_sse(stream);
            return;
        }

        if req.method == "GET" && req.path == "/llm-worker.js" {
            let cfg = self.mapper.get_wall_inference_config();
            if cfg.mode != "browser_llm" {
                let (code, ct, body) = json_err(403, "browser LLM mode is disabled");
                let _ = write_http_response(&mut stream, code, ct, body.as_bytes());
                return;
            }
            let _ = write_http_response_with_headers(
                &mut stream,
                200,
                "application/javascript; charset=utf-8",
                WORKER_CSP_BROWSER_LLM,
                LLM_WORKER_JS.as_bytes(),
            );
            return;
        }

        let (status, content_type, body) = self.route_request(&req, &peer);
        let _ = write_http_response(&mut stream, status, content_type, body.as_bytes());
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn worker_security_headers(&self) -> &'static str {
        let cfg = self.mapper.get_wall_inference_config();
        if cfg.mode == "browser_llm" {
            WORKER_CSP_BROWSER_LLM
        } else {
            SECURITY_HEADERS
        }
    }

    fn check_head_guards(
        &self,
        method: &str,
        path: &str,
        headers: &HashMap<String, String>,
    ) -> Result<(), (u16, &'static str, String)> {
        let loopback_only = self.loopback_only.load(Ordering::Acquire);
        let (bound_ip, _) = self.bound_ip_and_port();
        check_host_header(headers, loopback_only, bound_ip)?;
        let is_mutating = matches!(method, "POST" | "PUT" | "DELETE" | "PATCH");
        let is_api_read = matches!(method, "GET" | "HEAD") && path.starts_with("/api/");
        if is_mutating || is_api_read {
            check_same_origin(headers)?;
        }
        Ok(())
    }

    fn check_request_guards(&self, req: &HttpRequest) -> Result<(), (u16, &'static str, String)> {
        self.check_head_guards(&req.method, &req.path, &req.headers)
    }

    fn handle_sse(self: &Arc<Self>, mut stream: TcpStream) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let (tx, rx) = mpsc::sync_channel::<Arc<String>>(4);
        let sub_id = self.next_sub_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            if subs.len() >= MAX_SSE_SUBSCRIBERS {
                drop(subs);
                let (code, ct, body) = json_err(503, "too many active telemetry streams");
                let _ = write_http_response(&mut stream, code, ct, body.as_bytes());
                return;
            }
            subs.insert(sub_id, tx);
        }
        let _sse_guard = SseGuard {
            id: sub_id,
            subs: self.subscribers.clone(),
        };

        let headers = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/event-stream\r\n\
             Cache-Control: no-cache\r\n\
             Connection: keep-alive\r\n\
             X-Accel-Buffering: no\r\n\
             {SECURITY_HEADERS}\r\n"
        );
        if stream.write_all(headers.as_bytes()).is_err() {
            return;
        }

        // Send initial snapshot immediately.
        let init_json = self.current_snapshot().to_json().to_json_string();
        if write!(stream, "data: {init_json}\n\n").is_err() || stream.flush().is_err() {
            return;
        }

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
        if let Err(resp) = self.check_request_guards(req) {
            return resp;
        }
        if req.method == "OPTIONS" {
            return (204, "text/plain; charset=utf-8", String::new());
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/") | ("GET", "/index.html") => (200, "text/html; charset=utf-8", INDEX_HTML.into()),
            ("GET", "/styles.css") => (200, "text/css; charset=utf-8", STYLES_CSS.into()),
            ("GET", "/app.js") => (200, "application/javascript; charset=utf-8", APP_JS.into()),
            ("GET", "/llm-worker.js") => {
                let cfg = self.mapper.get_wall_inference_config();
                if cfg.mode != "browser_llm" {
                    json_err(403, "browser LLM mode is disabled")
                } else {
                    (200, "application/javascript; charset=utf-8", LLM_WORKER_JS.into())
                }
            }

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
                if self.store.save_floorplan(&saved).is_err() {
                    return json_err(500, "failed to save floorplan");
                }
                (200, "application/json", saved.to_json().to_json_string())
            }

            ("POST", "/api/floorplan/preset") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let preset = j.get_str("preset").unwrap_or("room");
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
                if !x.is_finite() || !y.is_finite() {
                    return json_err(400, "invalid fingerprint coordinates");
                }
                let label = j.get_str("label").unwrap_or("");
                let mode = self.source_state.lock().unwrap_or_else(|e| e.into_inner()).mode;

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
                let trail_min_f = j.get_f64("trail_retention_min");
                if let Some(t) = thresh {
                    if !t.is_finite() {
                        return json_err(400, "invalid motion_threshold");
                    }
                }
                if let Some(pl) = path_loss {
                    if !pl.is_finite() {
                        return json_err(400, "invalid path_loss_exponent");
                    }
                }
                let trail_min = if let Some(tm) = trail_min_f {
                    if !tm.is_finite() || tm < 1.0 || tm > 60.0 {
                        return json_err(400, "trail_retention_min must be between 1 and 60");
                    }
                    Some(tm.round() as i32)
                } else {
                    None
                };
                if thresh.is_some() || path_loss.is_some() || trail_min.is_some() {
                    self.mapper.update_calibration(thresh, path_loss, trail_min);
                    let _ = self.store.save_floorplan(&self.mapper.get_floorplan());
                }
                if let Some(mode_str) = j.get_str("mode").filter(|s| !s.is_empty()) {
                    let Some(mode) = SourceMode::from_str(mode_str) else {
                        return json_err(400, "invalid capture mode");
                    };
                    let raw_iface = j.get_str("interface").unwrap_or("").trim().to_string();
                    let udp = j.get_str("udp_addr").unwrap_or("").trim().to_string();
                    if !udp.is_empty() && !is_valid_udp_addr(&udp) {
                        return json_err(400, "invalid udp_addr");
                    }
                    // Reject non-Wi-Fi (e.g. Ethernet) or syntactically invalid interfaces immediately with HTTP 400.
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
                let parsed = if req.body.trim().is_empty() {
                    None
                } else {
                    match json::parse(&req.body) {
                        Ok(j) => Some(j),
                        Err(_) => return json_err(400, "invalid JSON"),
                    }
                };
                let dur_sec = parsed
                    .and_then(|j| j.get_f64("duration_sec"))
                    .filter(|&d| d.is_finite() && d > 0.0 && d <= 15.0)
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
                    j.get_i64("max_nodes").map(|n| n.max(0) as usize),
                    j.get_str("base_ssid"),
                    j.get_str("override_bssid"),
                    j.get_str("override_layer"),
                );
                let snap = self.current_snapshot();
                let mut m = Json::obj();
                m.insert("max_mesh_nodes".into(), Json::Num(snap.max_mesh_nodes as f64));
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
                let parsed = if req.body.trim().is_empty() {
                    None
                } else {
                    match json::parse(&req.body) {
                        Ok(j) => Some(j),
                        Err(_) => return json_err(400, "invalid JSON"),
                    }
                };
                let label = parsed
                    .and_then(|j| j.get_str("label").map(str::to_string))
                    .unwrap_or_default();
                match self.store.start_recording(&label) {
                    Ok(name) => {
                        let mut m = Json::obj();
                        m.insert("recording".into(), Json::Bool(true));
                        m.insert("name".into(), Json::Str(name));
                        (200, "application/json", Json::Obj(m).to_json_string())
                    }
                    Err(_) => json_err(500, "failed to start recording"),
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
                if self
                    .replay_loading
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return json_err(429, "recording replay load already in progress");
                }
                let _load_guard = InflightGuard(self.replay_loading.clone());
                let name = j.get_str("name").unwrap_or("");
                let frames = match self.store.load_recording(name) {
                    Ok(f) => f,
                    Err(_) => return json_err(404, "recording not found"),
                };
                if frames.is_empty() {
                    return json_err(400, "recording has no frames");
                }
                let frame_count = frames.len();
                let replay_stop = Arc::new(AtomicBool::new(false));
                let _switch_guard = self.switch_lock.lock().unwrap_or_else(|e| e.into_inner());
                let my_replay_id = {
                    let mut st = self.source_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(s) = st.stop.take() {
                        s.store(true, Ordering::Relaxed);
                    }
                    if let Some(s) = st.replay_stop.take() {
                        s.store(true, Ordering::Relaxed);
                    }
                    st.replay_id = st.replay_id.wrapping_add(1);
                    st.replaying = true;
                    st.replay_stop = Some(replay_stop.clone());
                    st.replay_id
                };
                self.mapper.reset_signals();
                drop(_switch_guard);

                let srv = self.clone();
                thread::spawn(move || {
                    for i in 0..frames.len() {
                        if replay_stop.load(Ordering::Relaxed)
                            || srv.shutdown.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        let mut delay_ms = 120u64;
                        if i + 1 < frames.len() {
                            let delta = frames[i + 1].timestamp_ms.saturating_sub(frames[i].timestamp_ms);
                            if delta > 20 && delta < 1500 {
                                delay_ms = delta as u64;
                            }
                        }
                        let mut fr = frames[i].clone();
                        fr.timestamp_ms = now_ms();
                        let _ = srv.frame_tx.try_send(fr);
                        let mut remaining = delay_ms;
                        while remaining > 0 {
                            if replay_stop.load(Ordering::Relaxed)
                                || srv.shutdown.load(Ordering::Relaxed)
                            {
                                break;
                            }
                            let step = remaining.min(25);
                            thread::sleep(Duration::from_millis(step));
                            remaining -= step;
                        }
                    }
                    if let Ok(mut st) = srv.source_state.lock() {
                        if st.replay_id == my_replay_id {
                            st.replaying = false;
                        }
                    }
                });

                let mut m = Json::obj();
                m.insert("replaying".into(), Json::Bool(true));
                m.insert("frames".into(), Json::Num(frame_count as f64));
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("GET", "/api/walls/config") => {
                let snap = self.current_snapshot();
                (200, "application/json", snap.wall_inference.to_json().to_json_string())
            }

            ("POST", "/api/walls/config") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let auto_sec = if let Some(v) = j.get_f64("auto_refine_sec") {
                    if !v.is_finite() {
                        return json_err(400, "invalid auto_refine_sec");
                    }
                    Some(v.round() as i32)
                } else {
                    None
                };
                match self.mapper.update_wall_inference_config(
                    j.get_str("mode"),
                    j.get_str("browser_model"),
                    j.get_str("local_endpoint"),
                    j.get_str("local_model"),
                    auto_sec,
                ) {
                    Ok(status) => {
                        let _ = self.store.save_floorplan(&self.mapper.get_floorplan());
                        (200, "application/json", status.to_json().to_json_string())
                    }
                    Err(msg) => json_err(400, &msg),
                }
            }

            ("GET", "/api/walls/context") => {
                let (ctx, _, _) = self.mapper.build_wall_llm_context();
                let status = self.current_snapshot().wall_inference;
                let mut m = Json::obj();
                m.insert("context".into(), ctx);
                m.insert("status".into(), status.to_json());
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("POST", "/api/walls/clear") => {
                let status = self.mapper.clear_llm_walls();
                (200, "application/json", status.to_json().to_json_string())
            }

            ("POST", "/api/walls/refined") => {
                let Ok(j) = json::parse(&req.body) else {
                    return json_err(400, "invalid JSON");
                };
                let source = match j.get_str("source").unwrap_or("").trim() {
                    "" | "browser_llm" => "browser_llm",
                    "local_llm" => "local_llm",
                    _ => return json_err(400, "invalid refinement source"),
                };
                let cfg = self.mapper.get_wall_inference_config();
                if cfg.mode != source {
                    return json_err(409, "wall inference mode does not match refinement source");
                }
                let model_label = j.get_str("model").unwrap_or("");
                let proposed = match crate::llm::parse_proposed_walls_json(&j) {
                    Ok(w) => w,
                    Err(msg) => return json_err(400, &msg),
                };
                let (accepted, rejected, status) =
                    self.mapper.apply_llm_refined_walls(source, &proposed, model_label);
                let mut m = Json::obj();
                m.insert("ok".into(), Json::Bool(true));
                m.insert("source".into(), Json::Str(source.into()));
                m.insert("accepted".into(), Json::Num(accepted.len() as f64));
                m.insert("rejected".into(), Json::Num(rejected as f64));
                m.insert(
                    "walls".into(),
                    Json::Arr(accepted.iter().map(|w| w.to_json()).collect()),
                );
                m.insert("status".into(), status.to_json());
                (200, "application/json", Json::Obj(m).to_json_string())
            }

            ("POST", "/api/walls/llm/test") => {
                let parsed_req = if req.body.trim().is_empty() {
                    None
                } else {
                    match json::parse(&req.body) {
                        Ok(j) => Some(j),
                        Err(_) => return json_err(400, "invalid JSON"),
                    }
                };
                let cfg = self.mapper.get_wall_inference_config();
                let req_ep = parsed_req
                    .as_ref()
                    .and_then(|j| j.get_str("local_endpoint").map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(cfg.local_endpoint);
                let ep = match crate::llm::parse_loopback_endpoint(&req_ep) {
                    Ok(e) => e,
                    Err(msg) => return json_err(400, &msg),
                };
                let (_, bound_port) = self.bound_ip_and_port();
                if bound_port != 0 && ep.connect_addr.port() == bound_port {
                    return json_err(400, "local LLM endpoint cannot target WaveMap's own listen port");
                }
                if self
                    .llm_refine_inflight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return json_err(429, "local LLM request already in progress");
                }
                let _inflight = InflightGuard(self.llm_refine_inflight.clone());
                if cfg.mode != "local_llm" {
                    return json_err(409, "local LLM mode is not enabled");
                }
                match crate::llm::probe_local_llm_models(&req_ep) {
                    Ok((endpoint, models)) => {
                        let mut m = Json::obj();
                        m.insert("ok".into(), Json::Bool(true));
                        m.insert("endpoint".into(), Json::Str(endpoint));
                        m.insert(
                            "models".into(),
                            Json::Arr(models.into_iter().map(Json::Str).collect()),
                        );
                        (200, "application/json", Json::Obj(m).to_json_string())
                    }
                    Err(msg) => {
                        eprintln!("local LLM probe failed: {msg}");
                        json_err(502, "local LLM server unreachable or returned an invalid response")
                    }
                }
            }

            ("POST", "/api/walls/llm/refine") => {
                let parsed_req = if req.body.trim().is_empty() {
                    None
                } else {
                    match json::parse(&req.body) {
                        Ok(j) => Some(j),
                        Err(_) => return json_err(400, "invalid JSON"),
                    }
                };
                let cfg = self.mapper.get_wall_inference_config();
                let req_ep = parsed_req
                    .as_ref()
                    .and_then(|j| j.get_str("local_endpoint").map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(cfg.local_endpoint);
                let req_model = parsed_req
                    .as_ref()
                    .and_then(|j| j.get_str("local_model").map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(cfg.local_model);

                let ep = match crate::llm::parse_loopback_endpoint(&req_ep) {
                    Ok(e) => e,
                    Err(msg) => return json_err(400, &msg),
                };
                let (_, bound_port) = self.bound_ip_and_port();
                if bound_port != 0 && ep.connect_addr.port() == bound_port {
                    return json_err(400, "local LLM endpoint cannot target WaveMap's own listen port");
                }
                if self
                    .llm_refine_inflight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return json_err(429, "local LLM refinement already in progress");
                }
                let _inflight = InflightGuard(self.llm_refine_inflight.clone());
                if cfg.mode != "local_llm" {
                    return json_err(409, "local LLM mode is not enabled");
                }
                let (_, system_prompt, user_prompt) = self.mapper.build_wall_llm_context();
                match crate::llm::refine_walls_via_local_llm(
                    &req_ep,
                    &req_model,
                    &system_prompt,
                    &user_prompt,
                ) {
                    Ok((used_model, proposals, _raw)) => {
                        let (accepted, rejected, status) = self.mapper.apply_llm_refined_walls(
                            "local_llm",
                            &proposals,
                            &used_model,
                        );
                        let mut m = Json::obj();
                        m.insert("ok".into(), Json::Bool(true));
                        m.insert("source".into(), Json::Str("local_llm".into()));
                        m.insert("model".into(), Json::Str(used_model));
                        m.insert("accepted".into(), Json::Num(accepted.len() as f64));
                        m.insert("rejected".into(), Json::Num(rejected as f64));
                        m.insert(
                            "walls".into(),
                            Json::Arr(accepted.iter().map(|w| w.to_json()).collect()),
                        );
                        m.insert("status".into(), status.to_json());
                        (200, "application/json", Json::Obj(m).to_json_string())
                    }
                    Err(msg) => {
                        eprintln!("local LLM refine failed: {msg}");
                        json_err(502, "local LLM refinement failed or returned an invalid response")
                    }
                }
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

struct HttpHead {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    version: String,
    content_length: Option<usize>,
    is_chunked: bool,
    expect_continue: bool,
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: String,
}

enum HttpReadError {
    Closed,
    BadRequest,
    PayloadTooLarge,
    HeaderTooLarge,
    RequestTimeout,
    ExpectationFailed,
}

fn send_http_read_err(stream: &mut TcpStream, err: HttpReadError) {
    let (code, ct, body) = match err {
        HttpReadError::PayloadTooLarge => json_err(413, "request body too large"),
        HttpReadError::HeaderTooLarge => json_err(431, "request headers too large"),
        HttpReadError::RequestTimeout => json_err(408, "request timeout"),
        HttpReadError::ExpectationFailed => json_err(417, "expectation failed"),
        HttpReadError::BadRequest | HttpReadError::Closed => {
            json_err(400, "malformed HTTP request")
        }
    };
    let _ = write_http_response(stream, code, ct, body.as_bytes());
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]") {
        return true;
    }
    let bare = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    bare.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Returns true when a server listen/bind address targets only loopback interfaces.
pub fn is_loopback_listen_addr(addr: &str) -> bool {
    let a = addr.trim();
    if a.is_empty() || a.starts_with(':') {
        return false;
    }
    match split_host_port_opts(a, "80", true) {
        Some((h, _)) => is_loopback_host(&h),
        None => false,
    }
}

fn check_host_header(
    headers: &HashMap<String, String>,
    loopback_only: bool,
    bound_ip: Option<IpAddr>,
) -> Result<(), (u16, &'static str, String)> {
    match headers.get("host") {
        Some(host_hdr) => {
            let Some((h_host, _)) = split_host_port(host_hdr, "80") else {
                return Err(json_err(403, "invalid Host header"));
            };
            if loopback_only {
                if !is_loopback_host(&h_host) {
                    return Err(json_err(403, "host header not allowed on loopback listener"));
                }
            } else if let Some(ip) = bound_ip.filter(|ip| !ip.is_unspecified()) {
                let bare = h_host
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(&h_host);
                let matches_bound = bare.parse::<IpAddr>().map(|parsed| parsed == ip).unwrap_or(false);
                if !matches_bound && !is_loopback_host(&h_host) {
                    return Err(json_err(403, "host header does not match bound address"));
                }
            }
            Ok(())
        }
        None => {
            if loopback_only || bound_ip.map(|ip| !ip.is_unspecified()).unwrap_or(false) {
                Err(json_err(403, "missing Host header"))
            } else {
                Ok(())
            }
        }
    }
}

fn split_host_port(authority: &str, default_port: &str) -> Option<(String, String)> {
    split_host_port_opts(authority, default_port, false)
}

fn split_host_port_opts(
    authority: &str,
    default_port: &str,
    allow_zero_port: bool,
) -> Option<(String, String)> {
    let a = authority.trim();
    if a.is_empty()
        || a.bytes().any(|b| {
            b <= 0x20 || b >= 0x7f || matches!(b, b'/' | b'@' | b'?' | b'#' | b'\\')
        })
    {
        return None;
    }
    let valid_port = |p: &str| -> bool {
        !p.is_empty()
            && p.len() <= 5
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>()
                .map(|n| allow_zero_port || n >= 1)
                .unwrap_or(false)
    };
    if let Some(rest) = a.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        if ip.is_empty() || ip.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let port = if let Some(p) = after.strip_prefix(':') {
            if !valid_port(p) {
                return None;
            }
            p
        } else if after.is_empty() {
            default_port
        } else {
            return None;
        };
        return Some((format!("[{}]", ip.to_ascii_lowercase()), port.to_string()));
    }
    if a.contains('[') || a.contains(']') {
        return None;
    }
    if let Some((h, p)) = a.rsplit_once(':') {
        if h.contains(':') || h.is_empty() || !valid_port(p) {
            return None;
        }
        return Some((h.to_ascii_lowercase(), p.to_string()));
    }
    Some((a.to_ascii_lowercase(), default_port.to_string()))
}

fn check_same_origin(headers: &HashMap<String, String>) -> Result<(), (u16, &'static str, String)> {
    if let Some(sfs) = headers.get("sec-fetch-site") {
        let v = sfs.trim().to_ascii_lowercase();
        if v != "same-origin" && v != "none" {
            return Err(json_err(403, "cross-origin request blocked"));
        }
    }
    if let Some(origin) = headers.get("origin") {
        let o = origin.trim();
        let bytes = o.as_bytes();
        let (scheme_port, rest) = if bytes
            .get(..7)
            .map(|p| p.eq_ignore_ascii_case(b"http://"))
            .unwrap_or(false)
            && bytes.len() > 7
        {
            ("80", &o[7..])
        } else if bytes
            .get(..8)
            .map(|p| p.eq_ignore_ascii_case(b"https://"))
            .unwrap_or(false)
            && bytes.len() > 8
        {
            ("443", &o[8..])
        } else {
            return Err(json_err(403, "invalid Origin header"));
        };
        if rest.bytes().any(|b| matches!(b, b'/' | b'?' | b'#' | b'\\' | b'@')) {
            return Err(json_err(403, "invalid Origin header"));
        }
        let Some((o_host, o_port)) = split_host_port(rest, scheme_port) else {
            return Err(json_err(403, "invalid Origin header"));
        };
        let Some(host_hdr) = headers.get("host") else {
            return Err(json_err(403, "missing Host header"));
        };
        // WaveMap's direct listener serves plain HTTP, so an omitted Host port defaults to 80 (never Origin's 443).
        let Some((h_host, h_port)) = split_host_port(host_hdr, "80") else {
            return Err(json_err(403, "invalid Host header"));
        };
        let same_host = o_host == h_host || (is_loopback_host(&o_host) && is_loopback_host(&h_host));
        if !same_host || o_port != h_port {
            return Err(json_err(403, "cross-origin request blocked"));
        }
    }
    Ok(())
}

trait DeadlineRead: Read {
    fn set_deadline_timeout(&mut self, _dur: Duration) {}
    fn send_continue_100(&mut self) {}
}

impl DeadlineRead for &mut TcpStream {
    fn set_deadline_timeout(&mut self, dur: Duration) {
        let _ = self.set_read_timeout(Some(dur.max(Duration::from_millis(1))));
    }
    fn send_continue_100(&mut self) {
        let _ = self.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = self.flush();
    }
}

impl DeadlineRead for &[u8] {}

fn is_http_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn read_bounded_line<R: DeadlineRead>(
    reader: &mut BufReader<R>,
    max_len: usize,
    deadline: Instant,
    too_large_err: HttpReadError,
) -> Result<Option<String>, HttpReadError> {
    let mut buf = Vec::with_capacity(128);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(HttpReadError::RequestTimeout);
        }
        reader
            .get_mut()
            .set_deadline_timeout(deadline.saturating_duration_since(now));
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(HttpReadError::RequestTimeout);
            }
            Err(_) => return Err(HttpReadError::Closed),
        };
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            // Reject truncated lines lacking a newline terminator.
            return Err(HttpReadError::BadRequest);
        }
        if let Some(nl) = available.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if buf.len() + take > max_len {
                return Err(too_large_err);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        } else {
            let take = available.len();
            if buf.len() + take > max_len {
                return Err(too_large_err);
            }
            buf.extend_from_slice(available);
            reader.consume(take);
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| HttpReadError::BadRequest)
}

fn read_exact_incremental<R: DeadlineRead>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    expected_len: usize,
    deadline: Instant,
) -> Result<(), HttpReadError> {
    let mut remaining = expected_len;
    let mut scratch = [0u8; READ_BODY_CHUNK_BYTES];
    while remaining > 0 {
        let now = Instant::now();
        if now >= deadline {
            return Err(HttpReadError::RequestTimeout);
        }
        reader
            .get_mut()
            .set_deadline_timeout(deadline.saturating_duration_since(now));
        let want = remaining.min(scratch.len());
        match reader.read(&mut scratch[..want]) {
            Ok(0) => return Err(HttpReadError::BadRequest),
            Ok(n) => {
                out.extend_from_slice(&scratch[..n]);
                remaining -= n;
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(HttpReadError::RequestTimeout);
            }
            Err(_) => return Err(HttpReadError::BadRequest),
        }
    }
    Ok(())
}

fn read_http_headers<R: DeadlineRead>(
    reader: &mut BufReader<R>,
    deadline: Instant,
) -> Result<HttpHead, HttpReadError> {
    let Some(req_line) = read_bounded_line(
        reader,
        MAX_REQUEST_LINE_BYTES,
        deadline,
        HttpReadError::HeaderTooLarge,
    )? else {
        return Err(HttpReadError::Closed);
    };
    let mut total_header_bytes = req_line.len();
    if total_header_bytes > MAX_TOTAL_HEADER_BYTES {
        return Err(HttpReadError::HeaderTooLarge);
    }
    let clean_req = req_line
        .strip_suffix("\r\n")
        .or_else(|| req_line.strip_suffix('\n'))
        .ok_or(HttpReadError::BadRequest)?;
    if clean_req.contains('\r') {
        return Err(HttpReadError::BadRequest);
    }
    let mut parts = clean_req.split(' ');
    let (Some(method_raw), Some(raw_target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpReadError::BadRequest);
    };
    if method_raw.is_empty()
        || !method_raw.bytes().all(is_http_tchar)
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || !raw_target.starts_with('/')
        || raw_target.bytes().any(|b| b < 0x21 || b >= 0x7f)
    {
        return Err(HttpReadError::BadRequest);
    }
    let method = method_raw.to_string();
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), parse_query(q)),
        None => (raw_target.to_string(), HashMap::new()),
    };

    let mut headers = HashMap::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expect_continue = false;
    let mut header_count = 0;
    loop {
        let Some(line) = read_bounded_line(
            reader,
            MAX_HEADER_LINE_BYTES,
            deadline,
            HttpReadError::HeaderTooLarge,
        )? else {
            // EOF before terminating blank line must be rejected, never executed.
            return Err(HttpReadError::BadRequest);
        };
        total_header_bytes = total_header_bytes.saturating_add(line.len());
        if total_header_bytes > MAX_TOTAL_HEADER_BYTES {
            return Err(HttpReadError::HeaderTooLarge);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(HttpReadError::BadRequest);
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(HttpReadError::HeaderTooLarge);
        }
        let clean_line = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .ok_or(HttpReadError::BadRequest)?;
        if clean_line.contains('\r') {
            return Err(HttpReadError::BadRequest);
        }
        let Some((k, v)) = clean_line.split_once(':') else {
            return Err(HttpReadError::BadRequest);
        };
        // RFC 9112 section 5.1: reject whitespace or non-tchar in header field-name and non-ASCII bytes in values.
        if k.is_empty() || !k.bytes().all(is_http_tchar) {
            return Err(HttpReadError::BadRequest);
        }
        if v.bytes().any(|b| (b < 0x20 && b != b'\t') || b >= 0x7f) {
            return Err(HttpReadError::BadRequest);
        }
        let key = k.to_ascii_lowercase();
        let val = v.trim_matches(|c| c == ' ' || c == '\t');
        if key == "content-length" {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HttpReadError::BadRequest);
            }
            let parsed = val.parse::<usize>().map_err(|_| HttpReadError::BadRequest)?;
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err(HttpReadError::BadRequest);
                }
            }
            if parsed > MAX_BODY_BYTES {
                return Err(HttpReadError::PayloadTooLarge);
            }
            content_length = Some(parsed);
        } else if key == "transfer-encoding" {
            if version != "HTTP/1.1" || is_chunked || !val.eq_ignore_ascii_case("chunked") {
                return Err(HttpReadError::BadRequest);
            }
            is_chunked = true;
        } else if key == "expect" {
            if val.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            } else if !val.is_empty() {
                return Err(HttpReadError::ExpectationFailed);
            }
        } else if matches!(key.as_str(), "host" | "origin" | "sec-fetch-site" | "content-type") {
            if key != "content-type" && headers.contains_key(&key) {
                return Err(HttpReadError::BadRequest);
            }
            headers.insert(key, val.to_string());
        }
    }

    if version == "HTTP/1.1" && !headers.contains_key("host") {
        return Err(HttpReadError::BadRequest);
    }

    // Reject HTTP request smuggling attempts carrying both Transfer-Encoding and Content-Length.
    if is_chunked && content_length.is_some() {
        return Err(HttpReadError::BadRequest);
    }

    Ok(HttpHead {
        method,
        path,
        query,
        headers,
        version: version.to_string(),
        content_length,
        is_chunked,
        expect_continue,
    })
}

fn read_http_body<R: DeadlineRead>(
    reader: &mut BufReader<R>,
    head: &HttpHead,
    deadline: Instant,
) -> Result<String, HttpReadError> {
    if head.expect_continue
        && head.version == "HTTP/1.1"
        && (head.is_chunked || head.content_length.unwrap_or(0) > 0)
    {
        reader.get_mut().send_continue_100();
    }

    if head.is_chunked {
        let mut buf = Vec::new();
        let mut chunk_count = 0usize;
        loop {
            let Some(size_line) = read_bounded_line(
                reader,
                128,
                deadline,
                HttpReadError::BadRequest,
            )? else {
                return Err(HttpReadError::BadRequest);
            };
            let Some(clean_size) = size_line.strip_suffix("\r\n") else {
                return Err(HttpReadError::BadRequest);
            };
            if clean_size
                .bytes()
                .any(|b| (b < 0x20 && b != b'\t') || b >= 0x7f)
            {
                return Err(HttpReadError::BadRequest);
            }
            let size_hex = clean_size
                .split(';')
                .next()
                .unwrap_or("")
                .trim_end_matches(|c| c == ' ' || c == '\t');
            if size_hex.is_empty()
                || size_hex.len() > 16
                || !size_hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(HttpReadError::BadRequest);
            }
            let size = usize::from_str_radix(size_hex, 16).map_err(|_| HttpReadError::BadRequest)?;
            if size == 0 {
                // Consume optional trailer headers and mandatory terminating CRLF blank line.
                let mut trailers = 0usize;
                let mut trailer_bytes = 0usize;
                loop {
                    let Some(tline) = read_bounded_line(
                        reader,
                        MAX_HEADER_LINE_BYTES,
                        deadline,
                        HttpReadError::BadRequest,
                    )? else {
                        return Err(HttpReadError::BadRequest);
                    };
                    trailer_bytes = trailer_bytes.saturating_add(tline.len());
                    if trailer_bytes > MAX_TOTAL_HEADER_BYTES {
                        return Err(HttpReadError::HeaderTooLarge);
                    }
                    if tline == "\r\n" {
                        break;
                    }
                    let Some(clean_trailer) = tline.strip_suffix("\r\n") else {
                        return Err(HttpReadError::BadRequest);
                    };
                    if clean_trailer
                        .bytes()
                        .any(|b| (b < 0x20 && b != b'\t') || b >= 0x7f)
                    {
                        return Err(HttpReadError::BadRequest);
                    }
                    trailers += 1;
                    if trailers > MAX_HEADERS {
                        return Err(HttpReadError::HeaderTooLarge);
                    }
                }
                break;
            }
            chunk_count += 1;
            if chunk_count > MAX_CHUNKS {
                return Err(HttpReadError::PayloadTooLarge);
            }
            if size > MAX_BODY_BYTES || buf.len().saturating_add(size) > MAX_BODY_BYTES {
                return Err(HttpReadError::PayloadTooLarge);
            }
            read_exact_incremental(reader, &mut buf, size, deadline)?;
            let Some(crlf) = read_bounded_line(
                reader,
                16,
                deadline,
                HttpReadError::BadRequest,
            )? else {
                return Err(HttpReadError::BadRequest);
            };
            if crlf != "\r\n" {
                return Err(HttpReadError::BadRequest);
            }
        }
        String::from_utf8(buf).map_err(|_| HttpReadError::BadRequest)
    } else if let Some(cl) = head.content_length.filter(|&n| n > 0) {
        let mut buf = Vec::with_capacity(cl.min(READ_BODY_CHUNK_BYTES));
        read_exact_incremental(reader, &mut buf, cl, deadline)?;
        String::from_utf8(buf).map_err(|_| HttpReadError::BadRequest)
    } else {
        Ok(String::new())
    }
}

#[cfg(test)]
fn read_http_request<R: DeadlineRead>(stream: R) -> Result<HttpRequest, HttpReadError> {
    let deadline = Instant::now() + REQUEST_READ_DEADLINE;
    let mut reader = BufReader::new(stream);
    let head = read_http_headers(&mut reader, deadline)?;
    let body = read_http_body(&mut reader, &head, deadline)?;
    Ok(HttpRequest {
        method: head.method,
        path: head.path,
        query: head.query,
        headers: head.headers,
        body,
    })
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&').take(MAX_QUERY_PARAMS) {
        if let Some((k, v)) = pair.split_once('=') {
            map.entry(percent_decode(k))
                .or_insert_with(|| percent_decode(v));
        }
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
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

fn write_http_response<W: Write>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write_http_response_with_headers(stream, status, content_type, SECURITY_HEADERS, body)
}

fn write_http_response_with_headers<W: Write>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    sec_headers: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        417 => "Expectation Failed",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    if status == 204 {
        write!(
            stream,
            "HTTP/1.1 204 {reason}\r\n\
             Cache-Control: no-store\r\n\
             {sec_headers}\
             Connection: close\r\n\r\n"
        )?;
        return stream.flush();
    }
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Cache-Control: no-store\r\n\
         {sec_headers}\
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
        let mut headers = HashMap::new();
        headers.insert("host".into(), "127.0.0.1:8080".into());
        HttpRequest {
            method: method.to_string(),
            path: clean_path,
            query,
            headers,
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
            loopback_only: true,
            bound_addr: None,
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

    #[test]
    fn test_rust_server_security_hardening() {
        let tmp = std::env::temp_dir().join(format!("wavemap-rust-sec-{}", now_ms()));
        let srv = AppServer::new(ServerConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            initial_mode: SourceMode::Simulator,
            interface: String::new(),
            udp_addr: "127.0.0.1:0".into(),
            broadcast_hz: 10,
            loopback_only: true,
            bound_addr: Some("127.0.0.1:8080".parse().unwrap()),
        })
        .expect("create server");

        // 1. Cross-origin CSRF via Origin header and Sec-Fetch-Site must be blocked with 403.
        let mut evil_origin = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        evil_origin.headers.insert("host".into(), "127.0.0.1:8080".into());
        evil_origin.headers.insert("origin".into(), "https://evil.example".into());
        let (code, _, _) = srv.route_request(&evil_origin, "127.0.0.1");
        assert_eq!(code, 403, "cross-origin Origin must be blocked");

        let mut evil_port = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        evil_port.headers.insert("host".into(), "127.0.0.1:8080".into());
        evil_port.headers.insert("origin".into(), "http://127.0.0.1:9999".into());
        let (code, _, _) = srv.route_request(&evil_port, "127.0.0.1");
        assert_eq!(code, 403, "cross-port loopback Origin must be blocked");

        let mut evil_fetch = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        evil_fetch.headers.insert("sec-fetch-site".into(), "cross-site".into());
        let (code, _, _) = srv.route_request(&evil_fetch, "127.0.0.1");
        assert_eq!(code, 403, "cross-site Sec-Fetch-Site must be blocked");

        let mut same_origin = mk_req("POST", "/api/calibration/baseline", r#"{"duration_sec":1}"#);
        same_origin.headers.insert("host".into(), "127.0.0.1:8080".into());
        same_origin.headers.insert("origin".into(), "http://localhost:8080".into());
        same_origin.headers.insert("sec-fetch-site".into(), "same-origin".into());
        let (code, _, _) = srv.route_request(&same_origin, "127.0.0.1");
        assert_eq!(code, 200, "same-origin loopback request must be allowed");

        // 2. Interface path traversal / flag injection and invalid UDP address rejected with 400.
        for bad_iface in ["../etc/passwd", "-listall", "en0;id", "wlan0/../../etc", "a_very_long_interface_name"] {
            let body = format!(r#"{{"mode":"linux_iw","interface":"{bad_iface}"}}"#);
            let (code, _, _) = srv.route_request(&mk_req("POST", "/api/source", &body), "127.0.0.1");
            assert_eq!(code, 400, "expected 400 for malicious interface {bad_iface}");
        }
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/source", r#"{"mode":"udp_csi","udp_addr":"bad host:99999"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "expected 400 for invalid udp_addr");

        // 3. Deeply nested JSON rejected cleanly without stack overflow.
        let deep = format!("{}{}", "[".repeat(128), "]".repeat(128));
        let (code, _, _) = srv.route_request(&mk_req("POST", "/api/ingest", &deep), "127.0.0.1");
        assert_eq!(code, 400);

        // 4. Recording traversal blocked without leaking host filesystem paths.
        let (code, _, body) = srv.route_request(
            &mk_req("POST", "/api/recordings/replay", r#"{"name":"../floorplan.json"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 404);
        assert!(!body.contains(&tmp.to_string_lossy().to_string()), "must not leak data_dir path: {body}");

        // 5. In-memory HTTP wire parser/writer tests: security headers, 413 body cap, chunked OOM, CL+TE smuggling.
        let mut resp_bytes = Vec::new();
        let (code, ct, health_body) = srv.route_request(&mk_req("GET", "/api/health", ""), "127.0.0.1");
        write_http_response(&mut resp_bytes, code, ct, health_body.as_bytes()).expect("write resp");
        let resp = String::from_utf8(resp_bytes).expect("utf8 resp");
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected health response: {resp}");
        assert!(resp.contains("Content-Security-Policy: default-src 'self'"));
        assert!(resp.contains("X-Content-Type-Options: nosniff"));
        assert!(resp.contains("X-Frame-Options: DENY"));
        assert!(resp.contains("Referrer-Policy: no-referrer"));
        assert!(resp.contains("Cross-Origin-Resource-Policy: same-origin"));
        assert!(resp.contains("Cross-Origin-Opener-Policy: same-origin"));
        assert!(resp.contains("Permissions-Policy:"));

        // 6. DNS rebinding protection on loopback listener (GET, SSE, and POST).
        let mut rebind_state = mk_req("GET", "/api/state", "");
        rebind_state.headers.insert("host".into(), "attacker.example:8080".into());
        let (code, _, _) = srv.route_request(&rebind_state, "127.0.0.1");
        assert_eq!(code, 403, "DNS rebinding Host must be blocked on /api/state");

        let mut rebind_stream = mk_req("GET", "/api/stream", "");
        rebind_stream.headers.insert("host".into(), "attacker.example:8080".into());
        assert_eq!(
            srv.check_request_guards(&rebind_stream).unwrap_err().0,
            403,
            "DNS rebinding Host must be blocked on /api/stream"
        );

        let mut rebind_post = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        rebind_post.headers.insert("host".into(), "attacker.example:8080".into());
        rebind_post.headers.insert("origin".into(), "http://attacker.example:8080".into());
        let (code, _, _) = srv.route_request(&rebind_post, "127.0.0.1");
        assert_eq!(code, 403, "DNS rebinding POST with matching foreign Origin must be blocked");

        // 7. Cross-site sensitive read probing blocked on /api/state, /api/stream, /api/recordings.
        for path in ["/api/state", "/api/stream", "/api/recordings"] {
            let mut cs_req = mk_req("GET", path, "");
            cs_req.headers.insert("sec-fetch-site".into(), "cross-site".into());
            assert_eq!(
                srv.check_request_guards(&cs_req).unwrap_err().0,
                403,
                "cross-site GET {path} must be blocked"
            );
        }

        // 8. Duplicate Host / Origin / Sec-Fetch-Site headers rejected on wire.
        let dup_host = read_http_request(
            b"GET /api/state HTTP/1.1\r\nHost: evil.example\r\nHost: 127.0.0.1:8080\r\n\r\n"
                .as_slice(),
        );
        assert!(matches!(dup_host, Err(HttpReadError::BadRequest)));

        let dup_origin = read_http_request(
            b"POST /api/source HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: https://evil.example\r\nOrigin: http://127.0.0.1:8080\r\n\r\n"
                .as_slice(),
        );
        assert!(matches!(dup_origin, Err(HttpReadError::BadRequest)));

        // 9. Listen-address loopback detector accurately distinguishes loopback vs LAN binds.
        assert!(is_loopback_listen_addr("127.0.0.1:8080"));
        assert!(is_loopback_listen_addr("localhost:8080"));
        assert!(is_loopback_listen_addr("[::1]:8080"));
        assert!(!is_loopback_listen_addr("0.0.0.0:8080"));
        assert!(!is_loopback_listen_addr(":8080"));
        assert!(!is_loopback_listen_addr("192.168.1.50:8080"));

        let oversized_cl = read_http_request(
            b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 99999999\r\n\r\n"
                .as_slice(),
        );
        assert!(matches!(oversized_cl, Err(HttpReadError::PayloadTooLarge)));

        let oversized_chunk = read_http_request(
            b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\nffffffff\r\n"
                .as_slice(),
        );
        assert!(matches!(oversized_chunk, Err(HttpReadError::PayloadTooLarge)));

        let smuggling = read_http_request(
            b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n{}"
                .as_slice(),
        );
        assert!(matches!(smuggling, Err(HttpReadError::BadRequest)));

        let signed_cl = read_http_request(
            b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: +2\r\n\r\n{}"
                .as_slice(),
        );
        assert!(matches!(signed_cl, Err(HttpReadError::BadRequest)));

        let signed_chunk = read_http_request(
            b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n+2\r\n{}\r\n0\r\n\r\n"
                .as_slice(),
        );
        assert!(matches!(signed_chunk, Err(HttpReadError::BadRequest)));

        let bad_target = read_http_request(
            b"GET http://evil.example/api/state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".as_slice(),
        );
        assert!(matches!(bad_target, Err(HttpReadError::BadRequest)));

        let long_header = format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", "a".repeat(MAX_HEADER_LINE_BYTES + 128));
        assert!(matches!(
            read_http_request(long_header.as_bytes()),
            Err(HttpReadError::HeaderTooLarge)
        ));

        // 10. Wall inference modes: default edge, SSRF-protected local_endpoint, scoped worker CSP, and loopback mock LLM refine.
        let (code, _, cfg_body) = srv.route_request(&mk_req("GET", "/api/walls/config", ""), "127.0.0.1");
        assert_eq!(code, 200);
        assert!(cfg_body.contains("\"mode\":\"edge\""), "default wall inference must be edge: {cfg_body}");
        assert!(
            srv.worker_security_headers().contains("script-src 'self';"),
            "default edge mode must keep strict worker CSP"
        );
        let (code, _, _) = srv.route_request(&mk_req("GET", "/llm-worker.js", ""), "127.0.0.1");
        assert_eq!(code, 403, "GET /llm-worker.js must return 403 when browser_llm is disabled");

        // Reject SSRF / non-loopback local_endpoint on /api/walls/config and /api/walls/llm/test.
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/config", r#"{"mode":"local_llm","local_endpoint":"http://169.254.169.254:80"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "non-loopback local_endpoint must be rejected with 400");

        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/test", r#"{"local_endpoint":"http://evil.example:1234"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "external host probe must be rejected with 400");

        // Cross-site GET probes on /api/walls/* must be blocked with 403.
        for path in ["/api/walls/config", "/api/walls/context"] {
            let mut cs_req = mk_req("GET", path, "");
            cs_req.headers.insert("sec-fetch-site".into(), "cross-site".into());
            assert_eq!(
                srv.check_request_guards(&cs_req).unwrap_err().0,
                403,
                "cross-site GET {path} must be blocked"
            );
        }

        // Scoped worker CSP expands only when browser_llm is enabled (and main page CSP remains strict).
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/config", r#"{"mode":"browser_llm"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 200);
        assert!(srv.worker_security_headers().contains("'wasm-unsafe-eval'"));
        assert!(srv.worker_security_headers().contains("https://huggingface.co"));
        assert!(srv.worker_security_headers().contains("X-Frame-Options: DENY"));
        assert!(srv.worker_security_headers().contains("Cross-Origin-Opener-Policy: same-origin"));
        assert!(srv.worker_security_headers().contains("Permissions-Policy:"));

        // Pass-5 HTTP smuggling & strict optional JSON checks.
        let dup_te = b"POST /api/source HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(read_http_request(&dup_te[..]).is_err(), "duplicate Transfer-Encoding must fail");
        let stacked_te = b"POST /api/source HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n";
        assert!(read_http_request(&stacked_te[..]).is_err(), "stacked Transfer-Encoding must fail");
        let bad_utf8 = b"POST /api/source HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nContent-Length: 2\r\n\r\n\xff\xfe";
        assert!(read_http_request(&bad_utf8[..]).is_err(), "non-UTF-8 request body must fail");

        assert!(!is_loopback_listen_addr("192.168.1.50:8080"));
        assert!(is_loopback_listen_addr("127.0.0.1:8080"));
        assert!(is_loopback_listen_addr("[::1]:8080"));

        let (code, _, _) = srv.route_request(&mk_req("POST", "/api/calibration/baseline", "{bad"), "127.0.0.1");
        assert_eq!(code, 400, "malformed JSON on /api/calibration/baseline must return 400");
        let (code, _, _) = srv.route_request(&mk_req("POST", "/api/calibration/baseline", ""), "127.0.0.1");
        assert_eq!(code, 200, "empty body on /api/calibration/baseline must use defaults");
        let (code, _, _) = srv.route_request(&mk_req("POST", "/api/recordings/start", "{bad"), "127.0.0.1");
        assert_eq!(code, 400, "malformed JSON on /api/recordings/start must return 400");

        // Unsupported browser_model rejected with 400.
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/config", r#"{"mode":"browser_llm","browser_model":"evil-untrusted-model"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "unsupported browser_model must be rejected with 400");

        // Malformed JSON on /api/walls/llm/test and /api/walls/llm/refine rejected with 400.
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/test", "{bad json"),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "malformed JSON on llm/test must return 400");
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/refine", "{bad json"),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "malformed JSON on llm/refine must return 400");

        // In-flight single-flight guard returns 429 when a refinement is already active.
        srv.llm_refine_inflight.store(true, Ordering::SeqCst);
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/refine", "{}"),
            "127.0.0.1",
        );
        srv.llm_refine_inflight.store(false, Ordering::SeqCst);
        assert_eq!(code, 429, "concurrent llm/refine must return 429");

        // Browser LLM refined walls endpoint applies guardrails cleanly.
        let (code, _, ref_body) = srv.route_request(
            &mk_req(
                "POST",
                "/api/walls/refined",
                r#"{"source":"browser_llm","model":"Qwen2.5-3B","walls":[{"x1":1.0,"y1":1.0,"x2":5.0,"y2":1.0,"kind":"boundary","material":"drywall","confidence":0.86}]}"#,
            ),
            "127.0.0.1",
        );
        assert_eq!(code, 200, "POST /api/walls/refined failed: {ref_body}");
        assert!(ref_body.contains("\"accepted\":1"));

        // Mock loopback OpenAI-compatible server for /api/walls/llm/test and /api/walls/llm/refine
        // (skipped only when the execution sandbox blocks loopback TCP connect).
        if let Ok(mock_listener) = TcpListener::bind("127.0.0.1:0") {
            let mock_addr = mock_listener.local_addr().unwrap();
            let mock_port = mock_addr.port();
            let mock_handle = thread::spawn(move || {
                for _ in 0..3 {
                    if let Ok((mut s, _)) = mock_listener.accept() {
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = s.read(&mut buf).unwrap_or(0);
                        let req_txt = String::from_utf8_lossy(&buf[..n]);
                        if n == 0 {
                            continue;
                        }
                        let body = if req_txt.starts_with("GET /v1/models") {
                            r#"{"data":[{"id":"qwen2.5-3b-instruct"}]}"#
                        } else {
                            r#"{"model":"qwen2.5-3b-instruct","choices":[{"message":{"content":"{\"walls\":[{\"x1\":2.0,\"y1\":1.5,\"x2\":7.0,\"y2\":1.5,\"kind\":\"boundary\",\"material\":\"concrete\",\"confidence\":0.9}]}"}}]}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes());
                    }
                }
            });
            if TcpStream::connect_timeout(&mock_addr, Duration::from_millis(300)).is_ok() {
                let ep = format!("http://127.0.0.1:{mock_port}");
                let (code, _, _) = srv.route_request(
                    &mk_req("POST", "/api/walls/config", &format!(r#"{{"mode":"local_llm","local_endpoint":"{ep}","local_model":"qwen2.5-3b-instruct"}}"#)),
                    "127.0.0.1",
                );
                assert_eq!(code, 200);
                let (code, _, test_body) = srv.route_request(
                    &mk_req("POST", "/api/walls/llm/test", &format!(r#"{{"local_endpoint":"{ep}"}}"#)),
                    "127.0.0.1",
                );
                assert_eq!(code, 200, "llm test failed: {test_body}");
                assert!(test_body.contains("qwen2.5-3b-instruct"));

                let (code, _, refine_body) = srv.route_request(
                    &mk_req("POST", "/api/walls/llm/refine", &format!(r#"{{"local_endpoint":"{ep}","local_model":"qwen2.5-3b-instruct"}}"#)),
                    "127.0.0.1",
                );
                assert_eq!(code, 200, "llm refine failed: {refine_body}");
                assert!(refine_body.contains("\"accepted\":1") && refine_body.contains("concrete"));
                let _ = mock_handle.join();
            }
        }

        srv.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_rust_server_pass6_security_regressions() {
        let tmp = std::env::temp_dir().join(format!("wavemap-rust-sec6-{}", now_ms()));
        let srv = AppServer::new(ServerConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            initial_mode: SourceMode::Simulator,
            interface: String::new(),
            udp_addr: "127.0.0.1:0".into(),
            broadcast_hz: 10,
            loopback_only: true,
            bound_addr: Some("127.0.0.1:8080".parse().unwrap()),
        })
        .expect("create server");

        // 1. Non-ASCII Origin header must return 403 cleanly (zero UTF-8 char-boundary panic).
        let mut utf8_origin = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        utf8_origin
            .headers
            .insert("origin".into(), "http://\u{00e9}evil".into());
        assert_eq!(srv.route_request(&utf8_origin, "127.0.0.1").0, 403);

        let mut utf8_prefix = mk_req("POST", "/api/source", r#"{"mode":"simulator"}"#);
        utf8_prefix
            .headers
            .insert("origin".into(), "\u{00e9}\u{00e9}\u{00e9}\u{00e9}12345".into());
        assert_eq!(srv.route_request(&utf8_prefix, "127.0.0.1").0, 403);

        // 2. Empty Sec-Fetch-Site fails closed (403); bracketed non-IPv6 Host/Origin rejected (403).
        let mut empty_sfs = mk_req("GET", "/api/state", "");
        empty_sfs.headers.insert("sec-fetch-site".into(), "".into());
        assert_eq!(srv.check_request_guards(&empty_sfs).unwrap_err().0, 403);

        let mut bad_bracket_host = mk_req("GET", "/api/state", "");
        bad_bracket_host.headers.insert("host".into(), "[127.0.0.1]:8080".into());
        assert_eq!(srv.check_request_guards(&bad_bracket_host).unwrap_err().0, 403);

        // 3. Cross-site GET /api/health and HEAD /api/state must be blocked with 403.
        for (m, p) in [("GET", "/api/health"), ("HEAD", "/api/state"), ("HEAD", "/api/health")] {
            let mut cs = mk_req(m, p, "");
            cs.headers.insert("sec-fetch-site".into(), "cross-site".into());
            assert_eq!(
                srv.check_request_guards(&cs).unwrap_err().0,
                403,
                "cross-site {m} {p} must be blocked"
            );
        }

        // 4. Mode gates (409 Conflict) and self-port LLM SSRF loop block (400).
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/refined", r#"{"source":"browser_llm","walls":[]}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 409, "POST /api/walls/refined in edge mode must return 409");

        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/test", r#"{"local_endpoint":"http://127.0.0.1:8080"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 400, "LLM probe targeting WaveMap own listen port must return 400");

        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/test", r#"{"local_endpoint":"http://127.0.0.1:1234"}"#),
            "127.0.0.1",
        );
        assert_eq!(code, 409, "POST /api/walls/llm/test in edge mode must return 409");

        srv.llm_refine_inflight.store(true, Ordering::SeqCst);
        let (code, _, _) = srv.route_request(
            &mk_req("POST", "/api/walls/llm/test", r#"{"local_endpoint":"http://127.0.0.1:1234"}"#),
            "127.0.0.1",
        );
        srv.llm_refine_inflight.store(false, Ordering::SeqCst);
        assert_eq!(code, 429, "concurrent llm/test must share single-flight 429 guard");

        // 5. Wire parser regressions: non-ASCII header value, HTTP/1.0 TE, unknown Expect (417), total header cap (431).
        let non_ascii_hdr = b"GET / HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nOrigin: http://\xc3\xa9evil\r\n\r\n";
        assert!(matches!(read_http_request(&non_ascii_hdr[..]), Err(HttpReadError::BadRequest)));

        let http10_te = b"POST /api/ingest HTTP/1.0\r\nHost: 127.0.0.1:8080\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(matches!(read_http_request(&http10_te[..]), Err(HttpReadError::BadRequest)));

        let unknown_expect = b"POST /api/ingest HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nExpect: bogus\r\n\r\n";
        assert!(matches!(read_http_request(&unknown_expect[..]), Err(HttpReadError::ExpectationFailed)));

        let mut big_hdrs = String::from("GET / HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n");
        for i in 0..8 {
            big_hdrs.push_str(&format!("X-Pad-{i}: {}\r\n", "a".repeat(2500)));
        }
        big_hdrs.push_str("\r\n");
        assert!(matches!(read_http_request(big_hdrs.as_bytes()), Err(HttpReadError::HeaderTooLarge)));

        // 6. Ephemeral loopback listen addresses (:0) and explicit LAN IP Host protection.
        assert!(is_loopback_listen_addr("127.0.0.1:0"));
        assert!(is_loopback_listen_addr("[::1]:0"));
        assert!(is_loopback_listen_addr("localhost:0"));

        let lan_tmp = std::env::temp_dir().join(format!("wavemap-rust-lan-{}", now_ms()));
        let lan_srv = AppServer::new(ServerConfig {
            data_dir: lan_tmp.to_string_lossy().to_string(),
            initial_mode: SourceMode::Simulator,
            interface: String::new(),
            udp_addr: "127.0.0.1:0".into(),
            broadcast_hz: 10,
            loopback_only: false,
            bound_addr: Some("192.168.1.50:8080".parse().unwrap()),
        })
        .expect("lan server");
        let mut ok_lan = mk_req("GET", "/api/health", "");
        ok_lan.headers.insert("host".into(), "192.168.1.50:8080".into());
        assert_eq!(lan_srv.route_request(&ok_lan, "192.168.1.10").0, 200);
        let mut rebind_lan = mk_req("GET", "/api/health", "");
        rebind_lan.headers.insert("host".into(), "attacker.example:8080".into());
        assert_eq!(lan_srv.route_request(&rebind_lan, "192.168.1.10").0, 403);
        lan_srv.stop();
        let _ = std::fs::remove_dir_all(&lan_tmp);

        srv.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
