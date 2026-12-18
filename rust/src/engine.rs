use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::RwLock;

use crate::model::{
    Anchor, CaptureStatus, Fingerprint, Floorplan, HeatmapGrid, HistoryPoint, LayerSummary,
    LinkState, MeshNode, MotionEvent, Point2D, RoomStatus, SignalFrame, SimulatorState,
    TelemetrySnapshot, TrackedSignal, TrackedTarget, now_ms,
};
use crate::rfmath::{
    band_from_freq_channel, band_tx_power_1m, clamp, dist, estimate_distance_m, find_room,
    fresnel_excess_path, is_24ghz_band, point_in_room, predict_rssi, round1, round2, round3,
    wall_attenuation_along_ray,
};

struct Kalman1D {
    initialized: bool,
    x: f64,
    p: f64,
    q: f64,
    r: f64,
}

impl Kalman1D {
    fn new(q: f64, r: f64) -> Self {
        Self {
            initialized: false,
            x: 0.0,
            p: 1.0,
            q,
            r,
        }
    }

    fn update(&mut self, z: f64) -> f64 {
        if !self.initialized {
            self.x = z;
            self.p = 1.0;
            self.initialized = true;
            return self.x;
        }
        self.p += self.q;
        let gain = self.p / (self.p + self.r);
        self.x += gain * (z - self.x);
        self.p *= 1.0 - gain;
        self.x
    }
}

struct Tracker2D {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    alpha: f64,
    beta: f64,
}

impl Tracker2D {
    fn new(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            alpha: 0.42,
            beta: 0.14,
        }
    }

    fn update(&mut self, mx: f64, my: f64, mut dt: f64) {
        if dt <= 0.01 {
            dt = 0.1;
        }
        let px = self.x + self.vx * dt;
        let py = self.y + self.vy * dt;
        let rx = mx - px;
        let ry = my - py;
        self.x = px + self.alpha * rx;
        self.y = py + self.alpha * ry;
        self.vx = (self.vx + (self.beta / dt) * rx) * 0.88;
        self.vy = (self.vy + (self.beta / dt) * ry) * 0.88;
    }
}

struct SignalTracker {
    key: String,
    source_node: String,
    bssid: String,
    ssid: String,
    channel: i32,
    freq_mhz: i32,
    wifi_gen: String,
    kf: Kalman1D,
    window: Vec<f64>,
    raw_rssi: f64,
    filtered_rssi: f64,
    baseline_rssi: f64,
    baseline_csi: Vec<f64>,
    last_csi: Vec<f64>,
    csi_energy: f64,
    motion_score: f64,
    std_dev: f64,
    delta_db: f64,
    last_seen_ms: i64,
}

const TRAIL_RETENTION_MS: i64 = 10 * 60 * 1000; // Keep target trails for 10 minutes

struct TargetState {
    id: String,
    label: String,
    tracker: Tracker2D,
    confidence: f64,
    method: String,
    trail: Vec<Point2D>,
    last_update_ms: i64,
    missed: i32,
}

struct FadedTrail {
    id: String,
    label: String,
    x: f64,
    y: f64,
    z: f64,
    layer: String,
    method: String,
    trail: Vec<Point2D>,
}

#[derive(Clone)]
struct LockedMeshPlacement {
    id: String,
    bssid: String,
    is_primary: bool,
    layer: String,
    x: f64,
    y: f64,
    z: f64,
    slot_rank: usize,
    last_seen_ms: i64,
}

struct MapperInner {
    floorplan: Floorplan,
    signals: HashMap<String, SignalTracker>,
    mesh_nodes: Vec<MeshNode>,
    locked_mesh: HashMap<String, LockedMeshPlacement>,
    next_mesh_slot: usize,
    auto_mesh: bool,
    max_mesh_nodes: usize,
    mesh_base_ssid: String,
    mesh_layer_overrides: HashMap<String, String>,
    targets: Vec<TargetState>,
    faded_trails: Vec<FadedTrail>,
    next_target_seq: u64,
    motion_grid: HeatmapGrid,
    coverage_grid: HeatmapGrid,
    obstruction_grid: HeatmapGrid,
    above_grid: HeatmapGrid,
    below_grid: HeatmapGrid,
    room_states: HashMap<String, RoomStatus>,
    history: Vec<HistoryPoint>,
    events: Vec<MotionEvent>,
    event_seq: u64,
    latest_csi: Vec<f64>,
    last_frame_ms: i64,
    frames_received: u64,
    frame_timestamps_ms: Vec<i64>,

    calibrating: bool,
    cal_start_ms: i64,
    cal_end_ms: i64,
    cal_sums: HashMap<String, f64>,
    cal_counts: HashMap<String, usize>,
    cal_csi_sums: HashMap<String, Vec<f64>>,
    cal_csi_counts: HashMap<String, usize>,
}

pub struct Mapper {
    inner: RwLock<MapperInner>,
}

impl Mapper {
    pub fn new(fp: Floorplan) -> Self {
        let mut inner = MapperInner {
            floorplan: fp,
            signals: HashMap::new(),
            mesh_nodes: Vec::new(),
            locked_mesh: HashMap::new(),
            next_mesh_slot: 0,
            auto_mesh: true,
            max_mesh_nodes: 7,
            mesh_base_ssid: String::new(),
            mesh_layer_overrides: HashMap::new(),
            targets: Vec::new(),
            faded_trails: Vec::new(),
            next_target_seq: 0,
            motion_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            coverage_grid: HeatmapGrid::new(25, 20, -90.0, -35.0),
            obstruction_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            above_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            below_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            room_states: HashMap::new(),
            history: Vec::new(),
            events: Vec::new(),
            event_seq: 0,
            latest_csi: Vec::new(),
            last_frame_ms: 0,
            frames_received: 0,
            frame_timestamps_ms: Vec::new(),
            calibrating: false,
            cal_start_ms: 0,
            cal_end_ms: 0,
            cal_sums: HashMap::new(),
            cal_counts: HashMap::new(),
            cal_csi_sums: HashMap::new(),
            cal_csi_counts: HashMap::new(),
        };
        inner.init_grids();
        inner.rebuild_static_grids();
        Self {
            inner: RwLock::new(inner),
        }
    }

    pub fn set_floorplan(&self, mut fp: Floorplan) {
        let mut inner = self.inner.write().unwrap();
        if fp.width_m <= 0.0 {
            fp.width_m = 14.0;
        }
        if fp.height_m <= 0.0 {
            fp.height_m = 10.0;
        }
        if fp.calibration.path_loss_exponent <= 0.0 {
            fp.calibration.path_loss_exponent = 2.65;
        }
        if fp.calibration.default_tx_power_1m == 0.0 {
            fp.calibration.default_tx_power_1m = -38.0;
        }
        if fp.calibration.motion_threshold <= 0.0 {
            fp.calibration.motion_threshold = 0.26;
        }
        if fp.calibration.baseline_alpha <= 0.0 {
            fp.calibration.baseline_alpha = 0.008;
        }
        if fp.calibration.grid_resolution_m < 0.2 {
            fp.calibration.grid_resolution_m = 0.4;
        }
        fp.updated_at_ms = now_ms();
        inner.floorplan = fp;
        inner.locked_mesh.clear();
        inner.next_mesh_slot = 0;
        inner.init_grids();
        inner.rebuild_static_grids();
    }

    pub fn get_floorplan(&self) -> Floorplan {
        self.inner.read().unwrap().floorplan.clone()
    }

    pub fn reset_signals(&self) {
        let mut inner = self.inner.write().unwrap();
        inner.signals.clear();
        inner.mesh_nodes.clear();
        inner.locked_mesh.clear();
        inner.next_mesh_slot = 0;
        inner.targets.clear();
        inner.faded_trails.clear();
        inner.latest_csi.clear();
        for v in &mut inner.motion_grid.values {
            *v = 0.0;
        }
        for v in &mut inner.above_grid.values {
            *v = 0.0;
        }
        for v in &mut inner.below_grid.values {
            *v = 0.0;
        }
    }

    pub fn update_mesh_config(
        &self,
        auto_mesh: Option<bool>,
        max_nodes: Option<usize>,
        base_ssid: Option<&str>,
        override_bssid: Option<&str>,
        override_layer: Option<&str>,
    ) {
        let mut inner = self.inner.write().unwrap();
        if let Some(am) = auto_mesh {
            inner.auto_mesh = am;
        }
        if let Some(mx) = max_nodes {
            inner.max_mesh_nodes = mx.clamp(2, 12);
        }
        if let Some(bs) = base_ssid {
            inner.mesh_base_ssid = bs.trim().to_string();
        }
        if let (Some(bssid), Some(layer)) = (override_bssid, override_layer) {
            let key = bssid.to_lowercase();
            match layer {
                "above" | "room" | "below" => {
                    inner.mesh_layer_overrides.insert(key.clone(), layer.to_string());
                    if let Some(lk) = inner.locked_mesh.get_mut(&key) {
                        lk.layer = layer.to_string();
                        lk.z = layer_elevation_z(layer, lk.is_primary, &key);
                    }
                }
                _ => {
                    inner.mesh_layer_overrides.remove(&key);
                    inner.locked_mesh.remove(&key);
                }
            }
        }
        // Trim excess locked satellites if user lowered max_mesh_nodes.
        while inner.locked_mesh.len() > inner.max_mesh_nodes {
            if let Some(drop_key) = inner
                .locked_mesh
                .values()
                .filter(|v| !v.is_primary)
                .max_by_key(|v| v.slot_rank)
                .map(|v| v.bssid.clone())
            {
                inner.locked_mesh.remove(&drop_key);
            } else {
                break;
            }
        }
        let now = now_ms();
        inner.infer_mesh_nodes(now);
        inner.update_vertical_grids();
    }

    pub fn start_calibration(&self, duration_ms: i64) {
        let mut inner = self.inner.write().unwrap();
        let now = now_ms();
        let dur = if duration_ms <= 0 { 3000 } else { duration_ms };
        inner.calibrating = true;
        inner.cal_start_ms = now;
        inner.cal_end_ms = now + dur;
        inner.cal_sums.clear();
        inner.cal_counts.clear();
        inner.cal_csi_sums.clear();
        inner.cal_csi_counts.clear();
        inner.push_event("info", "System", "Baseline calibration started (keep rooms still)", 0.0);
    }

    pub fn capture_fingerprint(&self, x: f64, y: f64, label: &str) -> Result<Fingerprint, String> {
        let mut inner = self.inner.write().unwrap();
        let now = now_ms();
        let mut sums: BTreeMap<String, f64> = BTreeMap::new();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for st in inner.signals.values() {
            if now - st.last_seen_ms > 15_000 {
                continue;
            }
            *sums.entry(st.bssid.clone()).or_insert(0.0) += st.filtered_rssi;
            *counts.entry(st.bssid.clone()).or_insert(0) += 1;
        }
        if sums.is_empty() {
            return Err("no live Wi-Fi signals available yet to record a fingerprint".into());
        }
        let mut signals = BTreeMap::new();
        let mut total = 0.0;
        for (bssid, s) in &sums {
            let avg = round1(s / counts[bssid] as f64);
            signals.insert(bssid.clone(), avg);
            total += avg;
        }
        let fp = Fingerprint {
            id: format!("fp-{}", now_ms()),
            label: label.trim().to_string(),
            x: round2(x),
            y: round2(y),
            mean_rssi: round1(total / signals.len() as f64),
            sample_size: signals.len(),
            signals,
            recorded_at_ms: now,
        };
        inner.floorplan.fingerprints.push(fp.clone());
        inner.floorplan.updated_at_ms = now;
        inner.rebuild_static_grids();
        inner.refine_locked_mesh_from_fingerprints();
        let room_name = find_room(x, y, &inner.floorplan.rooms)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "Floorplan".into());
        inner.push_event(
            "info",
            &room_name,
            &format!(
                "Recorded RF survey point at ({:.1}m, {:.1}m): {:.1} dBm across {} APs",
                x, y, fp.mean_rssi, fp.sample_size
            ),
            0.0,
        );
        Ok(fp)
    }

    pub fn capture_simulated_fingerprint_at(&self, x: f64, y: f64, label: &str) -> Fingerprint {
        let mut inner = self.inner.write().unwrap();
        let now = now_ms();
        let mut signals = BTreeMap::new();
        let mut sum = 0.0;
        let path_loss = inner.floorplan.calibration.path_loss_exponent.max(1.5);
        for a in &inner.floorplan.anchors {
            if a.role == "sensor" {
                continue;
            }
            let tx = if a.tx_power_1m != 0.0 {
                a.tx_power_1m
            } else {
                inner.floorplan.calibration.default_tx_power_1m
            };
            let d = dist(a.x, a.y, x, y);
            let wall_loss = wall_attenuation_along_ray(a.x, a.y, x, y, &inner.floorplan.walls);
            let rssi = round1(predict_rssi(tx, path_loss, d, wall_loss));
            let key = if a.bssid.is_empty() {
                a.id.clone()
            } else {
                a.bssid.to_lowercase()
            };
            signals.insert(key, rssi);
            sum += rssi;
        }
        let mean_rssi = if signals.is_empty() {
            -65.0
        } else {
            round1(sum / signals.len() as f64)
        };
        let fp = Fingerprint {
            id: format!("fp-{}", now_ms()),
            label: label.trim().to_string(),
            x: round2(x),
            y: round2(y),
            mean_rssi,
            sample_size: signals.len(),
            signals,
            recorded_at_ms: now,
        };
        inner.floorplan.fingerprints.push(fp.clone());
        inner.floorplan.updated_at_ms = now;
        inner.rebuild_static_grids();
        inner.refine_locked_mesh_from_fingerprints();
        let room_name = find_room(x, y, &inner.floorplan.rooms)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "Floorplan".into());
        inner.push_event(
            "info",
            &room_name,
            &format!("Surveyed ({:.1}m, {:.1}m): mean {:.1} dBm", x, y, mean_rssi),
            0.0,
        );
        fp
    }

    pub fn clear_fingerprints(&self, id: &str) {
        let mut inner = self.inner.write().unwrap();
        if id.is_empty() {
            inner.floorplan.fingerprints.clear();
        } else {
            inner.floorplan.fingerprints.retain(|fp| fp.id != id);
        }
        inner.floorplan.updated_at_ms = now_ms();
        inner.rebuild_static_grids();
    }

    pub fn process_frame(&self, frame: SignalFrame) {
        let mut inner = self.inner.write().unwrap();
        let now = if frame.timestamp_ms > 0 {
            frame.timestamp_ms
        } else {
            now_ms()
        };
        let mut dt = if inner.last_frame_ms > 0 {
            (now - inner.last_frame_ms) as f64 / 1000.0
        } else {
            0.15
        };
        if dt <= 0.0 || dt > 2.0 {
            dt = 0.15;
        }
        inner.last_frame_ms = now;
        inner.frames_received += 1;

        inner.frame_timestamps_ms.push(now);
        let cutoff = now - 5000;
        inner.frame_timestamps_ms.retain(|&t| t >= cutoff);

        if inner.calibrating && now >= inner.cal_end_ms {
            let cal_sums = std::mem::take(&mut inner.cal_sums);
            let cal_counts = std::mem::take(&mut inner.cal_counts);
            let cal_csi_sums = std::mem::take(&mut inner.cal_csi_sums);
            let cal_csi_counts = std::mem::take(&mut inner.cal_csi_counts);

            for (key, sum) in cal_sums {
                if let (Some(st), Some(&cnt)) = (inner.signals.get_mut(&key), cal_counts.get(&key)) {
                    if cnt > 0 {
                        st.baseline_rssi = sum / cnt as f64;
                    }
                }
            }
            for (key, csi_sum) in cal_csi_sums {
                if let (Some(st), Some(&cnt)) =
                    (inner.signals.get_mut(&key), cal_csi_counts.get(&key))
                {
                    if cnt > 0 {
                        st.baseline_csi = csi_sum.into_iter().map(|v| v / cnt as f64).collect();
                    }
                }
            }
            inner.calibrating = false;
            inner.locked_mesh.clear();
            inner.next_mesh_slot = 0;
            inner.push_event("info", "System", "Calm room baseline calibrated (Mesh anchors re-locked)", 0.0);
        }

        let alpha = inner.floorplan.calibration.baseline_alpha.max(0.001);
        let calibrating = inner.calibrating;
        let mut best_csi_energy = 0.0;
        let mut best_csi_spectrum: Vec<f64> = Vec::new();
        let mut seen_in_frame: HashSet<String> = HashSet::with_capacity(frame.samples.len());

        for sm in &frame.samples {
            let node = if sm.source_node.is_empty() {
                "local".to_string()
            } else {
                sm.source_node.clone()
            };
            let bssid = sm.bssid.to_lowercase();
            let key = format!("{node}|{bssid}");
            seen_in_frame.insert(key.clone());

            let st = inner.signals.entry(key.clone()).or_insert_with(|| SignalTracker {
                key: key.clone(),
                source_node: node,
                bssid,
                ssid: String::new(),
                channel: 0,
                freq_mhz: 0,
                wifi_gen: String::new(),
                kf: Kalman1D::new(0.22, 1.1),
                window: Vec::with_capacity(20),
                raw_rssi: sm.rssi,
                filtered_rssi: sm.rssi,
                baseline_rssi: sm.rssi,
                baseline_csi: Vec::new(),
                last_csi: Vec::new(),
                csi_energy: 0.0,
                motion_score: 0.0,
                std_dev: 0.0,
                delta_db: 0.0,
                last_seen_ms: now,
            });

            if !sm.ssid.is_empty() {
                st.ssid = sm.ssid.clone();
            }
            if sm.channel > 0 {
                st.channel = sm.channel;
            }
            if sm.freq_mhz > 0 {
                st.freq_mhz = sm.freq_mhz;
            }
            if !sm.wifi_gen.is_empty() {
                st.wifi_gen = sm.wifi_gen.clone();
            }
            st.raw_rssi = sm.rssi;
            st.filtered_rssi = st.kf.update(sm.rssi);
            st.last_seen_ms = now;

            st.window.push(sm.rssi);
            if st.window.len() > 18 {
                st.window.remove(0);
            }
            st.std_dev = compute_std_dev(&st.window);

            if !sm.csi.is_empty() {
                if st.baseline_csi.len() != sm.csi.len() {
                    st.baseline_csi = sm.csi.clone();
                }
                let mut sq_diff = 0.0;
                let mut base_sq = 0.0;
                let mut frame_diff = 0.0;
                for (i, &amp) in sm.csi.iter().enumerate() {
                    let d = amp - st.baseline_csi[i];
                    sq_diff += d * d;
                    base_sq += st.baseline_csi[i] * st.baseline_csi[i] + 1.0;
                    if st.last_csi.len() == sm.csi.len() {
                        let fd = amp - st.last_csi[i];
                        frame_diff += fd * fd;
                    }
                }
                let rel_dev = (sq_diff / base_sq).sqrt();
                let rel_step = (frame_diff / base_sq).sqrt();
                let csi_e = clamp((rel_dev - 0.025) * 2.1 + (rel_step - 0.02) * 1.8, 0.0, 1.0);
                st.last_csi = sm.csi.clone();
                st.csi_energy = 0.55 * st.csi_energy + 0.45 * csi_e;

                if !calibrating && st.motion_score < 0.16 {
                    for (i, &amp) in sm.csi.iter().enumerate() {
                        st.baseline_csi[i] = (1.0 - alpha) * st.baseline_csi[i] + alpha * amp;
                    }
                }

                if st.csi_energy >= best_csi_energy {
                    best_csi_energy = st.csi_energy;
                    best_csi_spectrum = sm.csi.clone();
                }
            } else {
                st.csi_energy *= 0.85;
            }

            st.delta_db = (st.filtered_rssi - st.baseline_rssi).abs();
            let raw_motion = if sm.csi.is_empty() && st.csi_energy < 0.01 {
                // RSSI-only capture (Linux iw/proc, macOS Wi-Fi): band-aware scaling.
                // 2.4 GHz (12.5 cm wavelength) diffracts around the human body more readily
                // than 5/6 GHz, producing smaller (2-4 dB) dips while staying calm under idle jitter.
                let (delta_term, var_term) = if is_24ghz_band(st.freq_mhz, st.channel) {
                    (
                        clamp((st.delta_db - 0.75) / 3.1, 0.0, 1.0),
                        clamp((st.std_dev - 0.55) / 1.45, 0.0, 1.0),
                    )
                } else {
                    (
                        clamp((st.delta_db - 0.9) / 4.2, 0.0, 1.0),
                        clamp((st.std_dev - 0.65) / 1.85, 0.0, 1.0),
                    )
                };
                clamp(delta_term * 0.62 + var_term * 0.38, 0.0, 1.0)
            } else {
                let delta_term = clamp((st.delta_db - 0.85) / 6.2, 0.0, 1.0);
                let var_term = clamp((st.std_dev - 0.55) / 2.4, 0.0, 1.0);
                clamp(
                    delta_term * 0.44 + var_term * 0.26 + st.csi_energy * 0.42,
                    0.0,
                    1.0,
                )
            };
            st.motion_score = 0.45 * st.motion_score + 0.55 * raw_motion;

            // Asymmetric calm baseline recovery: recover upward when human body leaves beam.
            if !calibrating {
                if st.filtered_rssi > st.baseline_rssi + 0.6 && st.std_dev < 1.3 {
                    st.baseline_rssi = 0.88 * st.baseline_rssi + 0.12 * st.filtered_rssi;
                } else if st.motion_score < 0.16 && st.std_dev < 0.9 {
                    st.baseline_rssi = (1.0 - alpha) * st.baseline_rssi + alpha * st.filtered_rssi;
                }
            }

            if calibrating {
                *inner.cal_sums.entry(key.clone()).or_insert(0.0) += sm.rssi;
                *inner.cal_counts.entry(key.clone()).or_insert(0) += 1;
                if !sm.csi.is_empty() {
                    let entry = inner
                        .cal_csi_sums
                        .entry(key.clone())
                        .or_insert_with(|| vec![0.0; sm.csi.len()]);
                    if entry.len() != sm.csi.len() {
                        *entry = vec![0.0; sm.csi.len()];
                    }
                    for (i, &amp) in sm.csi.iter().enumerate() {
                        entry[i] += amp;
                    }
                    *inner.cal_csi_counts.entry(key).or_insert(0) += 1;
                }
            }
        }

        // Gently decay motion_score for signals not refreshed in this frame once > 1.5s old
        // so transient neighbor scan spikes settle back to calm instead of freezing for 15s.
        let decay = (-dt / 2.2).exp();
        for (key, st) in inner.signals.iter_mut() {
            if !seen_in_frame.contains(key) && now - st.last_seen_ms > 1500 && st.motion_score > 0.0
            {
                st.motion_score *= decay;
                if st.motion_score < 0.005 {
                    st.motion_score = 0.0;
                }
            }
        }

        if !best_csi_spectrum.is_empty() {
            inner.latest_csi = best_csi_spectrum;
        }

        inner.infer_mesh_nodes(now);
        let links = inner.build_links(now);
        let (global_motion, mean_rssi, max_csi) = inner.compute_global_metrics(now, &links);
        inner.update_motion_grid(&links, global_motion);
        inner.update_vertical_grids();
        inner.update_targets(now, dt, &links);
        inner.update_rooms_and_events(now);

        inner.history.push(HistoryPoint {
            ts: now,
            motion: round3(global_motion),
            rssi: round1(mean_rssi),
            csi: round3(max_csi),
        });
        if inner.history.len() > 160 {
            let drop_n = inner.history.len() - 160;
            inner.history.drain(0..drop_n);
        }
    }

    pub fn snapshot(
        &self,
        mut cap_status: CaptureStatus,
        sim_state: SimulatorState,
    ) -> TelemetrySnapshot {
        let inner = self.inner.read().unwrap();
        let now = now_ms();

        if inner.frame_timestamps_ms.len() >= 2 {
            let span_ms =
                inner.frame_timestamps_ms[inner.frame_timestamps_ms.len() - 1] - inner.frame_timestamps_ms[0];
            if span_ms > 100 {
                let rate = (inner.frame_timestamps_ms.len() - 1) as f64 / (span_ms as f64 / 1000.0);
                cap_status.sample_rate_hz = round1(rate);
            }
        }
        cap_status.frames_received = inner.frames_received;
        cap_status.calibrating = inner.calibrating;
        if inner.calibrating {
            let total = (inner.cal_end_ms - inner.cal_start_ms) as f64;
            let elapsed = (now - inner.cal_start_ms) as f64;
            if total > 0.0 {
                cap_status.calibrate_pct = clamp((elapsed / total) * 100.0, 0.0, 100.0) as i32;
            }
        }

        let ap_map = inner.index_ap_anchors();
        let path_loss = inner.floorplan.calibration.path_loss_exponent;
        let default_tx = inner.floorplan.calibration.default_tx_power_1m;

        let base_override = inner.mesh_base_ssid.clone();
        if cap_status.connected_ssid.is_empty() {
            if !base_override.is_empty() {
                cap_status.connected_ssid = base_override.clone();
            } else if let Some(prim) = inner.mesh_nodes.iter().find(|n| n.is_primary) {
                cap_status.connected_ssid = prim.ssid.clone();
            }
        } else if !base_override.is_empty() {
            cap_status.connected_ssid = base_override.clone();
        }

        let mut signals: Vec<TrackedSignal> = inner
            .signals
            .values()
            .filter(|st| now - st.last_seen_ms <= 25_000)
            .map(|st| {
                let band_tx = band_tx_power_1m(default_tx, st.freq_mhz, st.channel);
                let (anchor_id, tx) = match ap_map.get(&st.bssid) {
                    Some(ap) => (
                        ap.id.clone(),
                        if ap.tx_power_1m != 0.0 {
                            ap.tx_power_1m
                        } else {
                            band_tx
                        },
                    ),
                    None => (String::new(), band_tx),
                };
                let mut display_ssid = st.ssid.clone();
                if !base_override.is_empty()
                    && (st.bssid.contains(":connected")
                        || st.ssid.to_ascii_lowercase().contains("(connected)"))
                {
                    display_ssid = format!("{base_override} (connected)");
                }
                TrackedSignal {
                    key: st.key.clone(),
                    source_node: st.source_node.clone(),
                    bssid: st.bssid.clone(),
                    ssid: display_ssid,
                    channel: st.channel,
                    freq_mhz: st.freq_mhz,
                    wifi_gen: st.wifi_gen.clone(),
                    raw_rssi: round1(st.raw_rssi),
                    filtered_rssi: round1(st.filtered_rssi),
                    baseline_rssi: round1(st.baseline_rssi),
                    delta_db: round1(st.delta_db),
                    std_dev: round2(st.std_dev),
                    csi_energy: round3(st.csi_energy),
                    motion_score: round3(st.motion_score),
                    est_distance_m: round1(estimate_distance_m(st.filtered_rssi, tx, path_loss)),
                    anchor_id,
                    last_seen_ms: st.last_seen_ms,
                }
            })
            .collect();
        signals.sort_by(|a, b| {
            b.motion_score
                .total_cmp(&a.motion_score)
                .then_with(|| b.filtered_rssi.total_cmp(&a.filtered_rssi))
        });

        let links = inner.build_links(now);
        let layers = inner.compute_layer_summaries();

        let mut targets: Vec<TrackedTarget> = inner
            .targets
            .iter()
            .map(|tg| {
                let (room_id, room_name) = find_room(tg.tracker.x, tg.tracker.y, &inner.floorplan.rooms)
                    .map(|r| (r.id.clone(), r.name.clone()))
                    .unwrap_or_default();
                let (tz, tlayer) = inner.estimate_target_elevation(tg.tracker.x, tg.tracker.y);
                TrackedTarget {
                    id: tg.id.clone(),
                    label: tg.label.clone(),
                    active: true,
                    x: round2(tg.tracker.x),
                    y: round2(tg.tracker.y),
                    z: tz,
                    layer: tlayer,
                    vx: round2(tg.tracker.vx),
                    vy: round2(tg.tracker.vy),
                    speed_mps: round2(tg.tracker.vx.hypot(tg.tracker.vy)),
                    confidence: round2(tg.confidence),
                    room_id,
                    room_name,
                    method: tg.method.clone(),
                    trail: tg.trail.clone(),
                }
            })
            .collect();

        // Include archived 10-minute trails (active: false) so movement paths remain visible for 10m.
        let trail_cutoff = now - TRAIL_RETENTION_MS;
        for ft in &inner.faded_trails {
            let valid_pts: Vec<Point2D> = ft
                .trail
                .iter()
                .copied()
                .filter(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff)
                .collect();
            if valid_pts.len() < 2 {
                continue;
            }
            targets.push(TrackedTarget {
                id: ft.id.clone(),
                label: ft.label.clone(),
                active: false,
                x: ft.x,
                y: ft.y,
                z: ft.z,
                layer: ft.layer.clone(),
                vx: 0.0,
                vy: 0.0,
                speed_mps: 0.0,
                confidence: 0.0,
                room_id: String::new(),
                room_name: String::new(),
                method: ft.method.clone(),
                trail: valid_pts,
            });
        }

        let rooms = inner
            .floorplan
            .rooms
            .iter()
            .map(|r| {
                inner.room_states.get(&r.id).cloned().unwrap_or(RoomStatus {
                    room_id: r.id.clone(),
                    room_name: r.name.clone(),
                    motion_level: 0.0,
                    state: "calm".into(),
                    occupied: false,
                    target_count: 0,
                    mean_signal_dbm: -70.0,
                    last_motion_ms: 0,
                })
            })
            .collect();

        let (global_motion, _, _) = inner.compute_global_metrics(now, &links);
        let motion_state = inner.classify_motion(global_motion).to_string();

        TelemetrySnapshot {
            timestamp_ms: now,
            capture: cap_status,
            simulator: sim_state,
            motion_index: round3(global_motion),
            motion_state,
            auto_mesh: inner.auto_mesh,
            signals,
            mesh_nodes: inner.mesh_nodes.clone(),
            layers,
            links,
            targets,
            rooms,
            motion_grid: inner.motion_grid.clone(),
            coverage_grid: inner.coverage_grid.clone(),
            obstruction_grid: inner.obstruction_grid.clone(),
            above_grid: inner.above_grid.clone(),
            below_grid: inner.below_grid.clone(),
            csi_spectrum: inner.latest_csi.clone(),
            history: inner.history.clone(),
            events: inner.events.clone(),
            fingerprint_count: inner.floorplan.fingerprints.len(),
        }
    }
}

impl MapperInner {
    fn init_grids(&mut self) {
        let res = if self.floorplan.calibration.grid_resolution_m < 0.2 {
            0.4
        } else {
            self.floorplan.calibration.grid_resolution_m
        };
        let cols = (self.floorplan.width_m / res).ceil().clamp(10.0, 64.0) as usize;
        let rows = (self.floorplan.height_m / res).ceil().clamp(8.0, 48.0) as usize;
        self.motion_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.coverage_grid = HeatmapGrid::new(cols, rows, -90.0, -35.0);
        self.obstruction_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.above_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.below_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
    }

    fn rebuild_static_grids(&mut self) {
        let cols = self.coverage_grid.cols;
        let rows = self.coverage_grid.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        let cell_w = self.floorplan.width_m / cols as f64;
        let cell_h = self.floorplan.height_m / rows as f64;
        let path_loss = self.floorplan.calibration.path_loss_exponent;
        let default_tx = self.floorplan.calibration.default_tx_power_1m;

        let aps: Vec<&Anchor> = self
            .floorplan
            .anchors
            .iter()
            .filter(|a| a.role != "sensor")
            .collect();
        let fps = &self.floorplan.fingerprints;

        for r in 0..rows {
            let cy = (r as f64 + 0.5) * cell_h;
            for c in 0..cols {
                let cx = (c as f64 + 0.5) * cell_w;
                let mut model_best = -92.0_f64;
                for ap in &aps {
                    let tx = if ap.tx_power_1m != 0.0 {
                        ap.tx_power_1m
                    } else {
                        default_tx
                    };
                    let d = dist(ap.x, ap.y, cx, cy);
                    let w_loss = wall_attenuation_along_ray(ap.x, ap.y, cx, cy, &self.floorplan.walls);
                    model_best = model_best.max(predict_rssi(tx, path_loss, d, w_loss));
                }

                let final_rssi = if !fps.is_empty() {
                    let mut w_sum = 0.0;
                    let mut val_sum = 0.0;
                    let mut min_dist = 999.0_f64;
                    for fp in fps {
                        let d = dist(fp.x, fp.y, cx, cy);
                        min_dist = min_dist.min(d);
                        let w = 1.0 / (d * d + 0.25);
                        w_sum += w;
                        val_sum += w * fp.mean_rssi;
                    }
                    let idw = val_sum / w_sum;
                    if aps.is_empty() {
                        idw
                    } else {
                        let sw = (-min_dist / 3.5).exp();
                        sw * idw + (1.0 - sw) * model_best
                    }
                } else {
                    model_best
                };
                self.coverage_grid.values[r * cols + c] = round1(final_rssi);
            }
        }

        for v in &mut self.obstruction_grid.values {
            *v = 0.0;
        }
        if !fps.is_empty() && !aps.is_empty() {
            for fp in fps {
                for ap in &aps {
                    let bssid = ap.bssid.to_lowercase();
                    let measured = fp.signals.get(&bssid).or_else(|| fp.signals.get(&ap.id));
                    let Some(&meas) = measured else {
                        continue;
                    };
                    let tx = if ap.tx_power_1m != 0.0 {
                        ap.tx_power_1m
                    } else {
                        default_tx
                    };
                    let d = dist(ap.x, ap.y, fp.x, fp.y);
                    let free_space = predict_rssi(tx, 2.2, d, 0.0);
                    let excess = free_space - meas;
                    if excess <= 4.0 {
                        continue;
                    }
                    let intensity = clamp((excess - 4.0) / 14.0, 0.0, 1.0);
                    let steps = (d / 0.3).max(6.0) as usize;
                    for s in 1..steps {
                        let t = s as f64 / steps as f64;
                        let px = ap.x + (fp.x - ap.x) * t;
                        let py = ap.y + (fp.y - ap.y) * t;
                        let c = (px / cell_w) as isize;
                        let r = (py / cell_h) as isize;
                        if c >= 0 && (c as usize) < cols && r >= 0 && (r as usize) < rows {
                            let idx = r as usize * cols + c as usize;
                            if intensity > self.obstruction_grid.values[idx] {
                                self.obstruction_grid.values[idx] = round3(intensity);
                            }
                        }
                    }
                }
            }
        }
    }

    fn index_ap_anchors(&self) -> HashMap<String, Anchor> {
        let mut out = HashMap::new();
        for a in &self.floorplan.anchors {
            if a.role != "sensor" && !a.bssid.is_empty() {
                out.insert(a.bssid.to_lowercase(), a.clone());
            }
        }
        out
    }

    fn index_sensor_anchors(&self) -> HashMap<String, Anchor> {
        let mut out = HashMap::new();
        for a in &self.floorplan.anchors {
            if a.role == "sensor" {
                if !a.node_id.is_empty() {
                    out.insert(a.node_id.clone(), a.clone());
                }
                out.insert(a.id.clone(), a.clone());
            }
        }
        out
    }

    fn host_sensor_pos(&self) -> (f64, f64, f64) {
        let host = self
            .floorplan
            .anchors
            .iter()
            .find(|a| a.role == "sensor" && (a.node_id == "local" || a.node_id.is_empty()))
            .or_else(|| self.floorplan.anchors.iter().find(|a| a.role == "sensor"));
        match host {
            Some(a) => (a.x, a.y, 1.1),
            None => (self.floorplan.width_m * 0.5, self.floorplan.height_m * 0.5, 1.1),
        }
    }

    /// Automatically maps the current Wi-Fi and sibling Mesh satellites into static 3D coordinates
    /// across Above (+3.4m), Current Room (0..3.2m), and Below (-3.0m) strata.
    /// When `auto_mesh` is OFF, only the primary connected router is kept and located in the UI.
    fn infer_mesh_nodes(&mut self, now_ms: i64) {
        let path_loss = self.floorplan.calibration.path_loss_exponent.max(1.8);
        let default_tx = self.floorplan.calibration.default_tx_power_1m;
        let (hx, hy, _) = self.host_sensor_pos();
        let ap_anchors = self.index_ap_anchors();

        // Deduplicate active signals by BSSID (keep strongest tracker per BSSID).
        let mut by_bssid: HashMap<String, &SignalTracker> = HashMap::new();
        for st in self.signals.values() {
            if now_ms - st.last_seen_ms > 45_000 || st.filtered_rssi < -88.0 {
                continue;
            }
            by_bssid
                .entry(st.bssid.clone())
                .and_modify(|cur| {
                    if st.filtered_rssi > cur.filtered_rssi {
                        *cur = st;
                    }
                })
                .or_insert(st);
        }
        if by_bssid.is_empty() {
            self.mesh_nodes.clear();
            return;
        }

        // Prune locked nodes only if genuinely gone for > 60 seconds.
        self.locked_mesh
            .retain(|bssid, lk| by_bssid.contains_key(bssid) || now_ms - lk.last_seen_ms <= 60_000);

        let mut all: Vec<&SignalTracker> = by_bssid.values().copied().collect();
        all.sort_by(|a, b| b.baseline_rssi.total_cmp(&a.baseline_rssi));

        // 1. Identify Primary Connected AP (prefer already-locked primary if still present).
        let primary_bssid = if let Some(cur_prim) = self
            .locked_mesh
            .values()
            .find(|lk| lk.is_primary)
            .map(|lk| lk.bssid.clone())
            .filter(|b| by_bssid.contains_key(b))
        {
            cur_prim
        } else {
            all.iter()
                .find(|st| {
                    st.bssid.contains(":connected")
                        || st.ssid.to_ascii_lowercase().contains("(connected)")
                })
                .unwrap_or(&all[0])
                .bssid
                .clone()
        };

        let primary = by_bssid[&primary_bssid];
        let primary_base_ssid = strip_connected_suffix(&primary.ssid);
        let primary_has_real_ssid = !primary_base_ssid.is_empty()
            && !primary_base_ssid.starts_with("Connected AP")
            && !primary_base_ssid.starts_with("AP Ch")
            && primary_base_ssid != "<hidden>";
        let primary_oui = mac_oui(&primary.bssid);
        let primary_band = band_from_freq_channel(primary.freq_mhz, primary.channel);
        let primary_tx = band_tx_power_1m(default_tx, primary.freq_mhz, primary.channel);
        let primary_path_loss = primary_tx - primary.baseline_rssi;

        // 2. Ensure Primary is locked at a static position.
        let max_rx = (self.floorplan.width_m * 0.44).max(1.8);
        let max_ry = (self.floorplan.height_m * 0.44).max(1.6);

        if !self.locked_mesh.contains_key(&primary_bssid) {
            let d = estimate_distance_m(primary.baseline_rssi, primary_tx, path_loss);
            let layer = self
                .mesh_layer_overrides
                .get(&primary_bssid)
                .cloned()
                .unwrap_or_else(|| "room".to_string());
            let z = layer_elevation_z(&layer, true, &primary_bssid);
            let (nx, ny) = if let Some(ap) = ap_anchors.get(&primary_bssid) {
                (ap.x, ap.y)
            } else if let Some((fx, fy)) = self.estimate_ap_from_fingerprints(&primary_bssid) {
                (fx, fy)
            } else {
                let horiz = clamp(d * 0.85, 1.9, max_rx * 0.86);
                let angle = -0.38_f64;
                (
                    clamp(hx + angle.cos() * horiz.min(max_rx), 0.7, self.floorplan.width_m - 0.7),
                    clamp(hy + angle.sin() * horiz.min(max_ry), 0.7, self.floorplan.height_m - 0.7),
                )
            };
            self.locked_mesh.insert(
                primary_bssid.clone(),
                LockedMeshPlacement {
                    id: "mesh-0".into(),
                    bssid: primary_bssid.clone(),
                    is_primary: true,
                    layer,
                    x: round2(nx),
                    y: round2(ny),
                    z,
                    slot_rank: 0,
                    last_seen_ms: now_ms,
                },
            );
            if self.next_mesh_slot == 0 {
                self.next_mesh_slot = 1;
            }
        }

        // 3. When auto_mesh is ON, fill open satellite slots (< max_mesh_nodes).
        // When auto_mesh is OFF, skip satellites so only the primary Router is located.
        if self.auto_mesh && self.locked_mesh.len() < self.max_mesh_nodes {
            let mut candidates: Vec<(f64, &SignalTracker)> = Vec::new();
            for &st in &all {
                if self.locked_mesh.contains_key(&st.bssid) {
                    continue;
                }
                let mut score = (st.baseline_rssi + 95.0) * 0.72;
                let base_ssid = strip_connected_suffix(&st.ssid);
                if primary_has_real_ssid && !base_ssid.is_empty() && base_ssid == primary_base_ssid {
                    score += 65.0;
                }
                if let (Some(p_oui), Some(s_oui)) = (&primary_oui, &mac_oui(&st.bssid)) {
                    if p_oui == s_oui {
                        score += 45.0;
                    }
                }
                let st_band = band_from_freq_channel(st.freq_mhz, st.channel);
                if st_band == primary_band {
                    score += 4.0;
                }
                if st.channel != primary.channel && st.channel > 0 {
                    score += 5.0;
                }
                candidates.push((score, st));
            }
            candidates.sort_by(|a, b| b.0.total_cmp(&a.0));

            for (_sc, st) in candidates {
                if self.locked_mesh.len() >= self.max_mesh_nodes {
                    break;
                }
                let slot = self.next_mesh_slot.max(1);
                self.next_mesh_slot = slot + 1;

                let above_count = self
                    .locked_mesh
                    .values()
                    .filter(|v| v.layer == "above")
                    .count();
                let below_count = self
                    .locked_mesh
                    .values()
                    .filter(|v| v.layer == "below")
                    .count();

                let band = band_from_freq_channel(st.freq_mhz, st.channel);
                let st_tx = band_tx_power_1m(default_tx, st.freq_mhz, st.channel);
                let st_path_loss = st_tx - st.baseline_rssi;
                let norm_rssi = default_tx - st_path_loss;

                let layer = if let Some(ov) = self.mesh_layer_overrides.get(&st.bssid) {
                    ov.clone()
                } else {
                    let rel_loss = st_path_loss - primary_path_loss;
                    let h = stable_hash(&st.bssid);
                    if rel_loss <= 9.0 && norm_rssi >= -52.0 && slot <= 2 {
                        "room".to_string()
                    } else if above_count == 0 && slot >= 1 {
                        "above".to_string()
                    } else if below_count == 0 && slot >= 2 {
                        "below".to_string()
                    } else if rel_loss <= 14.0 && norm_rssi >= -57.0 && slot % 3 == 0 {
                        "room".to_string()
                    } else if ((band == "5GHz" || band == "6GHz") && h % 3 != 0)
                        || (above_count <= below_count && h % 2 == 0)
                    {
                        "above".to_string()
                    } else {
                        "below".to_string()
                    }
                };

                let z = layer_elevation_z(&layer, false, &st.bssid);
                let d = estimate_distance_m(st.baseline_rssi, st_tx, path_loss);

                let (nx, ny) = if let Some(ap) = ap_anchors.get(&st.bssid) {
                    (ap.x, ap.y)
                } else if let Some((fx, fy)) = self.estimate_ap_from_fingerprints(&st.bssid) {
                    (fx, fy)
                } else {
                    let h = stable_hash(&st.bssid);
                    let angle = 0.45 + (slot as f64) * 2.39996 + ((h % 17) as f64) * 0.02;
                    let dz = (z - 1.1).abs();
                    let raw_h = (d * d - dz * dz * 0.5).max(1.2).sqrt();
                    let horiz = clamp(1.6 + raw_h * 0.28, 1.8, max_rx.max(max_ry));
                    (
                        clamp(hx + angle.cos() * horiz.min(max_rx), 0.7, self.floorplan.width_m - 0.7),
                        clamp(hy + angle.sin() * horiz.min(max_ry), 0.7, self.floorplan.height_m - 0.7),
                    )
                };

                self.locked_mesh.insert(
                    st.bssid.clone(),
                    LockedMeshPlacement {
                        id: format!("mesh-{slot}"),
                        bssid: st.bssid.clone(),
                        is_primary: false,
                        layer,
                        x: round2(nx),
                        y: round2(ny),
                        z,
                        slot_rank: slot,
                        last_seen_ms: now_ms,
                    },
                );
            }
        }

        // 4. Emit static-coordinate MeshNode list enriched with live RSSI/delta/motion telemetry.
        // When auto_mesh is OFF, include ONLY the primary connected Router!
        let mut ordered: Vec<LockedMeshPlacement> = self
            .locked_mesh
            .values()
            .filter(|v| self.auto_mesh || v.is_primary)
            .cloned()
            .collect();
        ordered.sort_by_key(|v| (if v.is_primary { 0 } else { 1 }, v.slot_rank));

        let effective_base = if !self.mesh_base_ssid.is_empty() {
            self.mesh_base_ssid.clone()
        } else if primary_has_real_ssid {
            primary_base_ssid.clone()
        } else {
            String::new()
        };

        let mut nodes = Vec::with_capacity(ordered.len());
        for lk in ordered {
            let Some(&st) = by_bssid.get(&lk.bssid) else {
                continue;
            };
            if let Some(entry) = self.locked_mesh.get_mut(&lk.bssid) {
                entry.last_seen_ms = now_ms;
                // Keep synced if user explicitly pinned this BSSID as an anchor on the map.
                if let Some(ap) = ap_anchors.get(&lk.bssid) {
                    entry.x = round2(ap.x);
                    entry.y = round2(ap.y);
                }
            }
            let cur_lk = &self.locked_mesh[&lk.bssid];

            let band = band_from_freq_channel(st.freq_mhz, st.channel);
            let node_tx = ap_anchors
                .get(&st.bssid)
                .filter(|ap| ap.tx_power_1m != 0.0)
                .map(|ap| ap.tx_power_1m)
                .unwrap_or_else(|| band_tx_power_1m(default_tx, st.freq_mhz, st.channel));
            // Use calm baseline RSSI for distance readout so displayed distance stays steady too.
            let steady_d = estimate_distance_m(st.baseline_rssi, node_tx, path_loss);

            let raw_clean = strip_connected_suffix(&st.ssid);
            let is_generic = raw_clean.is_empty()
                || raw_clean.starts_with("AP Ch")
                || raw_clean.starts_with("Connected AP")
                || raw_clean == "<hidden>";

            let label = if cur_lk.is_primary {
                if !effective_base.is_empty() {
                    effective_base.clone()
                } else if !raw_clean.is_empty() {
                    raw_clean
                } else {
                    "Primary Base Station".to_string()
                }
            } else if !is_generic {
                raw_clean
            } else if !effective_base.is_empty() {
                format!("{effective_base} (Mesh Ch{})", st.channel)
            } else if !st.ssid.is_empty() {
                st.ssid.clone()
            } else {
                format!("Mesh-{}", cur_lk.slot_rank)
            };

            nodes.push(MeshNode {
                id: cur_lk.id.clone(),
                bssid: cur_lk.bssid.clone(),
                ssid: label,
                is_primary: cur_lk.is_primary,
                layer: cur_lk.layer.clone(),
                x: cur_lk.x,
                y: cur_lk.y,
                z: cur_lk.z,
                rssi: round1(st.filtered_rssi),
                delta_db: round1(st.delta_db),
                motion_score: round3(st.motion_score),
                est_distance_m: round1(steady_d),
                channel: st.channel,
                band: band.to_string(),
                wifi_gen: st.wifi_gen.clone(),
                confidence: if cur_lk.is_primary { 0.96 } else { 0.84 },
            });
        }

        self.mesh_nodes = nodes;
    }

    fn refine_locked_mesh_from_fingerprints(&mut self) {
        let keys: Vec<String> = self.locked_mesh.keys().cloned().collect();
        for bssid in keys {
            if let Some((fx, fy)) = self.estimate_ap_from_fingerprints(&bssid) {
                if let Some(lk) = self.locked_mesh.get_mut(&bssid) {
                    lk.x = round2(fx);
                    lk.y = round2(fy);
                }
            }
        }
    }

    fn estimate_ap_from_fingerprints(&self, bssid: &str) -> Option<(f64, f64)> {
        let mut wx = 0.0;
        let mut wy = 0.0;
        let mut w_sum = 0.0;
        let mut count = 0usize;
        for fp in &self.floorplan.fingerprints {
            if let Some(&rssi) = fp.signals.get(bssid) {
                let w = ((rssi + 100.0) / 10.0).max(0.1).powi(3);
                wx += fp.x * w;
                wy += fp.y * w;
                w_sum += w;
                count += 1;
            }
        }
        if count >= 3 && w_sum > 0.0 {
            Some((wx / w_sum, wy / w_sum))
        } else {
            None
        }
    }

    fn update_vertical_grids(&mut self) {
        let cols = self.above_grid.cols;
        let rows = self.above_grid.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        let cell_w = self.floorplan.width_m / cols as f64;
        let cell_h = self.floorplan.height_m / rows as f64;
        let path_loss = self.floorplan.calibration.path_loss_exponent;
        let default_tx = self.floorplan.calibration.default_tx_power_1m;

        // Refresh room coverage grid dynamically if auto-mapped Mesh nodes exist and no manual APs exist.
        let has_manual_aps = self.floorplan.anchors.iter().any(|a| a.role != "sensor");
        let fps_empty = self.floorplan.fingerprints.is_empty();

        for r in 0..rows {
            let cy = (r as f64 + 0.5) * cell_h;
            for c in 0..cols {
                let cx = (c as f64 + 0.5) * cell_w;
                let idx = r * cols + c;

                let mut above_val = 0.0_f64;
                let mut below_val = 0.0_f64;
                let mut room_best_dbm = -88.0_f64;

                for mn in &self.mesh_nodes {
                    let d2 = dist(mn.x, mn.y, cx, cy);
                    let sig_norm = clamp((mn.rssi + 92.0) / 52.0, 0.12, 1.0);
                    let kernel = (-(d2 * d2) / 6.5).exp();
                    let energy = clamp(sig_norm * 0.62 + mn.motion_score * 0.72, 0.0, 1.0) * kernel;
                    let mn_tx = match mn.band.as_str() {
                        "2.4GHz" => default_tx + 5.0,
                        "6GHz" => default_tx - 2.0,
                        _ => default_tx,
                    };

                    match mn.layer.as_str() {
                        "above" => {
                            above_val = above_val.max(energy);
                            let d3 = d2.hypot((mn.z - 1.2).abs());
                            let bleed = predict_rssi(mn_tx, path_loss, d3, 11.0);
                            room_best_dbm = room_best_dbm.max(bleed);
                        }
                        "below" => {
                            below_val = below_val.max(energy);
                            let d3 = d2.hypot((mn.z - 1.2).abs());
                            let bleed = predict_rssi(mn_tx, path_loss, d3, 12.0);
                            room_best_dbm = room_best_dbm.max(bleed);
                        }
                        _ => {
                            // In-room APs create strong room signal + faint vertical floor/ceiling bleed.
                            above_val = above_val.max(energy * 0.24);
                            below_val = below_val.max(energy * 0.22);
                            let w_loss = wall_attenuation_along_ray(mn.x, mn.y, cx, cy, &self.floorplan.walls);
                            let rssi = predict_rssi(mn_tx, path_loss, d2, w_loss);
                            room_best_dbm = room_best_dbm.max(rssi);
                        }
                    }
                }

                // Also project live room motion subtly onto upper/lower strata (vertical Fresnel coupling).
                let rm_mot = self.motion_grid.values[idx];
                above_val = clamp(above_val.max(rm_mot * 0.28), 0.0, 1.0);
                below_val = clamp(below_val.max(rm_mot * 0.25), 0.0, 1.0);

                self.above_grid.values[idx] = round3(0.55 * self.above_grid.values[idx] + 0.45 * above_val);
                self.below_grid.values[idx] = round3(0.55 * self.below_grid.values[idx] + 0.45 * below_val);

                if !has_manual_aps && fps_empty && !self.mesh_nodes.is_empty() {
                    self.coverage_grid.values[idx] = round1(room_best_dbm);
                }
            }
        }
    }

    fn compute_layer_summaries(&self) -> Vec<LayerSummary> {
        let specs = [
            ("above", "Above (+3.4m Upper)", 3.4, &self.above_grid),
            ("room", "Current Room (0.0m)", 0.0, &self.motion_grid),
            ("below", "Below (-3.0m Lower)", -3.0, &self.below_grid),
        ];
        specs
            .into_iter()
            .map(|(layer, label, elev, grid)| {
                let nodes: Vec<&MeshNode> = self
                    .mesh_nodes
                    .iter()
                    .filter(|n| n.layer == layer)
                    .collect();
                let node_count = nodes.len();
                let mean_rssi = if node_count > 0 {
                    round1(nodes.iter().map(|n| n.rssi).sum::<f64>() / node_count as f64)
                } else {
                    -78.0
                };
                let max_node_motion = nodes
                    .iter()
                    .map(|n| n.motion_score)
                    .fold(0.0_f64, f64::max);
                let grid_peak = grid.values.iter().copied().fold(0.0_f64, f64::max);
                let motion_level = if layer == "room" {
                    round3(grid_peak.max(max_node_motion))
                } else {
                    round3(max_node_motion)
                };
                LayerSummary {
                    layer: layer.to_string(),
                    label: label.to_string(),
                    elevation_m: elev,
                    node_count,
                    mean_rssi,
                    motion_level,
                    state: self.classify_motion(motion_level).to_string(),
                }
            })
            .collect()
    }

    fn estimate_target_elevation(&self, x: f64, y: f64) -> (f64, String) {
        // Check nearest high-motion mesh node to determine whether target motion is above/room/below.
        let mut best_layer = "room";
        let mut best_z = 1.2;
        let mut best_score = 0.0;
        for mn in &self.mesh_nodes {
            let d = dist(mn.x, mn.y, x, y);
            let sc = mn.motion_score / (d + 1.0);
            if sc > best_score && mn.motion_score >= 0.22 {
                best_score = sc;
                best_layer = mn.layer.as_str();
                best_z = match best_layer {
                    "above" => 3.5,
                    "below" => -2.8,
                    _ => 1.2,
                };
            }
        }
        (best_z, best_layer.to_string())
    }

    fn build_links(&self, now_ms: i64) -> Vec<LinkState> {
        let aps = self.index_ap_anchors();
        let sensors = self.index_sensor_anchors();
        let fallback_sensor = self
            .floorplan
            .anchors
            .iter()
            .find(|a| a.role == "sensor")
            .cloned();

        let mut links = Vec::new();
        let mut covered_bssids: HashSet<String> = HashSet::new();

        for st in self.signals.values() {
            if now_ms - st.last_seen_ms > 15_000 {
                continue;
            }
            let Some(ap) = aps.get(&st.bssid) else {
                continue;
            };
            let sensor = sensors.get(&st.source_node).cloned().or_else(|| {
                if st.source_node == "local" {
                    fallback_sensor.clone()
                } else {
                    None
                }
            });
            let Some(s) = sensor else {
                continue;
            };
            covered_bssids.insert(st.bssid.clone());
            links.push(LinkState {
                key: st.key.clone(),
                from_id: ap.id.clone(),
                to_id: s.id.clone(),
                kind: "sensing".into(),
                x1: ap.x,
                y1: ap.y,
                z1: 1.8,
                x2: s.x,
                y2: s.y,
                z2: 1.1,
                motion_score: round3(st.motion_score),
                delta_db: round1(st.delta_db),
                rssi: round1(st.filtered_rssi),
            });
        }

        // Add 3D sensing links for the Primary Router (always) and Mesh satellites (when auto_mesh is ON).
        if !self.mesh_nodes.is_empty() {
            let (hx, hy, hz) = self.host_sensor_pos();
            let primary = self
                .mesh_nodes
                .iter()
                .find(|n| n.is_primary)
                .unwrap_or(&self.mesh_nodes[0]);

            for mn in &self.mesh_nodes {
                if !covered_bssids.contains(&mn.bssid) {
                    links.push(LinkState {
                        key: format!("mesh-sense|{}", mn.bssid),
                        from_id: mn.id.clone(),
                        to_id: "rx-local".into(),
                        kind: "sensing".into(),
                        x1: mn.x,
                        y1: mn.y,
                        z1: mn.z,
                        x2: hx,
                        y2: hy,
                        z2: hz,
                        motion_score: mn.motion_score,
                        delta_db: mn.delta_db,
                        rssi: mn.rssi,
                    });
                }
                if !mn.is_primary {
                    links.push(LinkState {
                        key: format!("mesh-backhaul|{}|{}", primary.id, mn.id),
                        from_id: primary.id.clone(),
                        to_id: mn.id.clone(),
                        kind: "backhaul".into(),
                        x1: primary.x,
                        y1: primary.y,
                        z1: primary.z,
                        x2: mn.x,
                        y2: mn.y,
                        z2: mn.z,
                        motion_score: round3((primary.motion_score + mn.motion_score) * 0.5),
                        delta_db: mn.delta_db,
                        rssi: mn.rssi,
                    });
                }
            }
        }

        links.sort_by(|a, b| a.key.cmp(&b.key));
        links
    }

    fn update_motion_grid(&mut self, links: &[LinkState], global_motion: f64) {
        let cols = self.motion_grid.cols;
        let rows = self.motion_grid.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        let cell_w = self.floorplan.width_m / cols as f64;
        let cell_h = self.floorplan.height_m / rows as f64;

        // Single-host fallback (e.g. Mac/Ubuntu laptop before AP anchors are pinned to the map):
        // project live global signal perturbation around the local host sensor node.
        if links.is_empty() {
            let host = self
                .floorplan
                .anchors
                .iter()
                .find(|a| a.role == "sensor" && (a.node_id == "local" || a.node_id.is_empty()))
                .or_else(|| self.floorplan.anchors.iter().find(|a| a.role == "sensor"));
            let (hx, hy) = host
                .map(|a| (a.x, a.y))
                .unwrap_or((self.floorplan.width_m * 0.5, self.floorplan.height_m * 0.5));
            for r in 0..rows {
                let cy = (r as f64 + 0.5) * cell_h;
                for c in 0..cols {
                    let cx = (c as f64 + 0.5) * cell_w;
                    let idx = r * cols + c;
                    let d = dist(hx, hy, cx, cy);
                    let val = if global_motion >= 0.06 && d < 3.6 {
                        clamp(global_motion * (-(d * d) / 4.2).exp(), 0.0, 1.0)
                    } else {
                        0.0
                    };
                    let mut blended = 0.48 * self.motion_grid.values[idx] + 0.52 * val;
                    if blended < 0.025 {
                        blended = 0.0;
                    }
                    self.motion_grid.values[idx] = round3(blended);
                }
            }
            return;
        }

        // Count active sensing links to distinguish multi-link RTI intersections from
        // single-link motion (e.g. Single-Router mode or fast connected-link perturbation).
        let mut disturbed_sensing: Vec<&LinkState> = Vec::new();
        for lk in links {
            if lk.kind != "backhaul" && lk.motion_score >= 0.14 {
                disturbed_sensing.push(lk);
            }
        }

        if disturbed_sensing.len() == 1 {
            let active_lk = disturbed_sensing[0];
            let dx = active_lk.x2 - active_lk.x1;
            let dy = active_lk.y2 - active_lk.y1;
            let len_sq = dx * dx + dy * dy;

            // Shift focus gently along the beam using signed RSSI deviation when available.
            let bssid_hint = active_lk
                .key
                .strip_prefix("mesh-sense|")
                .or_else(|| active_lk.key.split_once('|').map(|(_, b)| b))
                .unwrap_or("");
            let signed_delta = self
                .signals
                .values()
                .find(|st| st.key == active_lk.key || (!bssid_hint.is_empty() && st.bssid == bssid_hint))
                .map(|st| st.filtered_rssi - st.baseline_rssi)
                .unwrap_or(0.0);
            let t_focus = clamp(0.5 + signed_delta * 0.04, 0.24, 0.76);

            for r in 0..rows {
                let cy = (r as f64 + 0.5) * cell_h;
                for c in 0..cols {
                    let cx = (c as f64 + 0.5) * cell_w;
                    let idx = r * cols + c;

                    let excess = fresnel_excess_path(active_lk.x1, active_lk.y1, active_lk.x2, active_lk.y2, cx, cy);
                    let mut val = 0.0;
                    if excess <= 1.35 {
                        let w = (-excess / 0.28).exp();
                        let proj_t = if len_sq > 1e-6 {
                            clamp(((cx - active_lk.x1) * dx + (cy - active_lk.y1) * dy) / len_sq, 0.0, 1.0)
                        } else {
                            0.5
                        };
                        let dt_focus = proj_t - t_focus;
                        let along_focus = 0.78 + 0.22 * (-(dt_focus * dt_focus) / 0.16).exp();

                        let mut calm_den = 0.0;
                        for lk in links {
                            if lk.kind == "backhaul" || lk.key == active_lk.key {
                                continue;
                            }
                            let c_ex = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, cx, cy);
                            if c_ex <= 1.35 {
                                calm_den += (-c_ex / 0.28).exp();
                            }
                        }
                        let calm_factor = 1.0 / (1.0 + 0.10 * calm_den);
                        val = clamp(active_lk.motion_score * w * along_focus * calm_factor, 0.0, 1.0);
                    }

                    let mut blended = 0.48 * self.motion_grid.values[idx] + 0.52 * val;
                    if blended < 0.025 {
                        blended = 0.0;
                    }
                    self.motion_grid.values[idx] = round3(blended);
                }
            }
            return;
        }

        for r in 0..rows {
            let cy = (r as f64 + 0.5) * cell_h;
            for c in 0..cols {
                let cx = (c as f64 + 0.5) * cell_w;
                let idx = r * cols + c;

                let mut num = 0.0;
                let mut den = 0.0;
                let mut active_hits = 0;
                for lk in links {
                    if lk.kind == "backhaul" {
                        continue;
                    }
                    let excess = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, cx, cy);
                    if excess > 1.35 {
                        continue;
                    }
                    let w = (-excess / 0.28).exp();
                    // Include BOTH calm and disturbed links so calm beams suppress empty-room streaks.
                    den += w;
                    if lk.motion_score >= 0.08 {
                        num += w * lk.motion_score;
                        if w > 0.25 && lk.motion_score >= 0.18 {
                            active_hits += 1;
                        }
                    }
                }

                let mut val = 0.0;
                if den > 0.04 && num > 0.0 {
                    let mut base = num / (den + 0.45);
                    if active_hits >= 2 {
                        base *= 1.35;
                    } else {
                        base *= 0.72;
                    }
                    val = clamp(base, 0.0, 1.0);
                }

                let mut blended = 0.48 * self.motion_grid.values[idx] + 0.52 * val;
                if blended < 0.025 {
                    blended = 0.0;
                }
                self.motion_grid.values[idx] = round3(blended);
            }
        }
    }

    fn update_targets(&mut self, now_ms: i64, dt: f64, links: &[LinkState]) {
        let thresh = self.floorplan.calibration.motion_threshold.max(0.1);
        let mut peaks: Vec<(f64, f64, f64, &'static str)> = Vec::new();

        if !links.is_empty() {
            let cols = self.motion_grid.cols;
            let rows = self.motion_grid.rows;
            let cell_w = self.floorplan.width_m / cols as f64;
            let cell_h = self.floorplan.height_m / rows as f64;

            let mut hot: Vec<(usize, usize, f64)> = Vec::new();
            for r in 0..rows {
                for c in 0..cols {
                    let v = self.motion_grid.values[r * cols + c];
                    if v >= thresh {
                        hot.push((c, r, v));
                    }
                }
            }
            hot.sort_by(|a, b| b.2.total_cmp(&a.2));

            for (c, r, val) in hot {
                if peaks.len() >= 3 {
                    break;
                }
                let mut cx = (c as f64 + 0.5) * cell_w;
                let mut cy = (r as f64 + 0.5) * cell_h;
                if peaks.iter().any(|p| dist(cx, cy, p.0, p.1) < 3.0) {
                    continue;
                }
                let mut wx = 0.0;
                let mut wy = 0.0;
                let mut w_sum = 0.0;
                for dr in -1_isize..=1 {
                    for dc in -1_isize..=1 {
                        let nr = r as isize + dr;
                        let nc = c as isize + dc;
                        if nr >= 0 && (nr as usize) < rows && nc >= 0 && (nc as usize) < cols {
                            let v = self.motion_grid.values[nr as usize * cols + nc as usize];
                            if v > thresh * 0.5 {
                                wx += ((nc as f64 + 0.5) * cell_w) * v;
                                wy += ((nr as f64 + 0.5) * cell_h) * v;
                                w_sum += v;
                            }
                        }
                    }
                }
                if w_sum > 0.0 {
                    cx = wx / w_sum;
                    cy = wy / w_sum;
                }
                peaks.push((cx, cy, clamp(val, 0.25, 0.98), "rti"));
            }
        }

        if peaks.is_empty() {
            if let Some((x, y, conf)) = self.localize_by_knn(now_ms) {
                peaks.push((x, y, conf, "knn"));
            } else if links.iter().filter(|l| l.kind != "backhaul").count() < 2 {
                if let Some((x, y, conf)) = self.localize_by_trilateration(now_ms) {
                    peaks.push((x, y, conf, "trilateration"));
                }
            }
        }

        // Prune expired points (> 10 minutes old) from archived historical trails.
        let trail_cutoff = now_ms - TRAIL_RETENTION_MS;
        for ft in &mut self.faded_trails {
            ft.trail.retain(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff);
        }
        self.faded_trails.retain(|ft| ft.trail.len() >= 2);

        let mut used_peak = vec![false; peaks.len()];
        let mut alive = Vec::new();
        let mut newly_faded: Vec<FadedTrail> = Vec::new();
        for mut tg in std::mem::take(&mut self.targets) {
            // Keep only trail points within the 10-minute retention window.
            tg.trail.retain(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff);

            let mut best_idx = None;
            let mut best_dist = 3.8;
            for (pi, pk) in peaks.iter().enumerate() {
                if used_peak[pi] {
                    continue;
                }
                let d = dist(tg.tracker.x, tg.tracker.y, pk.0, pk.1);
                if d < best_dist {
                    best_dist = d;
                    best_idx = Some(pi);
                }
            }
            if let Some(pi) = best_idx {
                let pk = peaks[pi];
                used_peak[pi] = true;
                tg.tracker.update(pk.0, pk.1, dt);
                tg.confidence = 0.6 * tg.confidence + 0.4 * pk.2;
                tg.method = pk.3.to_string();
                tg.last_update_ms = now_ms;
                tg.missed = 0;
                let pt = Point2D {
                    x: round2(tg.tracker.x),
                    y: round2(tg.tracker.y),
                    ts_ms: now_ms,
                };
                if tg
                    .trail
                    .last()
                    .map(|last| dist(last.x, last.y, pt.x, pt.y) >= 0.18 || now_ms - last.ts_ms >= 2000)
                    .unwrap_or(true)
                {
                    tg.trail.push(pt);
                    if tg.trail.len() > 600 {
                        tg.trail.remove(0);
                    }
                }
                alive.push(tg);
            } else {
                tg.missed += 1;
                tg.confidence *= 0.8;
                if tg.missed < 7 && now_ms - tg.last_update_ms < 1400 {
                    alive.push(tg);
                } else if tg.trail.len() >= 2 {
                    // Archive departed target's trail for 10 minutes before disappearing.
                    let (tz, tlayer) = self.estimate_target_elevation(tg.tracker.x, tg.tracker.y);
                    newly_faded.push(FadedTrail {
                        id: tg.id,
                        label: tg.label,
                        x: round2(tg.tracker.x),
                        y: round2(tg.tracker.y),
                        z: tz,
                        layer: tlayer,
                        method: tg.method,
                        trail: tg.trail,
                    });
                }
            }
        }
        self.targets = alive;
        for ft in newly_faded {
            self.faded_trails.push(ft);
            if self.faded_trails.len() > 24 {
                self.faded_trails.remove(0);
            }
        }

        for (pi, pk) in peaks.iter().enumerate() {
            if used_peak[pi] || self.targets.len() >= 3 {
                continue;
            }
            self.next_target_seq += 1;
            let seq = self.next_target_seq;
            self.targets.push(TargetState {
                id: format!("target-{seq}"),
                label: format!("Target {seq}"),
                tracker: Tracker2D::new(pk.0, pk.1),
                confidence: pk.2,
                method: pk.3.to_string(),
                trail: vec![Point2D { x: pk.0, y: pk.1, ts_ms: now_ms }],
                last_update_ms: now_ms,
                missed: 0,
            });
        }
    }

    fn localize_by_knn(&self, now_ms: i64) -> Option<(f64, f64, f64)> {
        if self.floorplan.fingerprints.len() < 2 {
            return None;
        }
        let mut live = HashMap::new();
        for st in self.signals.values() {
            if now_ms - st.last_seen_ms <= 15_000 {
                live.insert(st.bssid.clone(), st.filtered_rssi);
            }
        }
        if live.is_empty() {
            return None;
        }
        let mut cands: Vec<(&Fingerprint, f64)> = Vec::new();
        for fp in &self.floorplan.fingerprints {
            let mut sq_sum = 0.0;
            let mut overlap = 0usize;
            for (bssid, &rssi) in &live {
                if let Some(&ref_rssi) = fp.signals.get(bssid) {
                    let d = rssi - ref_rssi;
                    sq_sum += d * d;
                    overlap += 1;
                }
            }
            if overlap > 0 {
                cands.push((fp, (sq_sum / overlap as f64).sqrt()));
            }
        }
        if cands.is_empty() {
            return None;
        }
        cands.sort_by(|a, b| a.1.total_cmp(&b.1));
        let k = cands.len().min(3);
        let mut wx = 0.0;
        let mut wy = 0.0;
        let mut w_sum = 0.0;
        for &(fp, d) in &cands[..k] {
            let w = 1.0 / (d + 1.0);
            wx += fp.x * w;
            wy += fp.y * w;
            w_sum += w;
        }
        let conf = clamp(1.0 - (cands[0].1 / 20.0), 0.25, 0.92);
        Some((wx / w_sum, wy / w_sum, conf))
    }

    fn localize_by_trilateration(&self, now_ms: i64) -> Option<(f64, f64, f64)> {
        let aps = self.index_ap_anchors();
        let path_loss = self.floorplan.calibration.path_loss_exponent;
        let default_tx = self.floorplan.calibration.default_tx_power_1m;
        let mut wx = 0.0;
        let mut wy = 0.0;
        let mut w_sum = 0.0;
        let mut matched = 0usize;
        for st in self.signals.values() {
            if now_ms - st.last_seen_ms > 15_000 {
                continue;
            }
            let Some(ap) = aps.get(&st.bssid) else {
                continue;
            };
            let tx = if ap.tx_power_1m != 0.0 {
                ap.tx_power_1m
            } else {
                band_tx_power_1m(default_tx, st.freq_mhz, st.channel)
            };
            let d = estimate_distance_m(st.filtered_rssi, tx, path_loss);
            let w = 1.0 / (d * d + 0.5);
            wx += ap.x * w;
            wy += ap.y * w;
            w_sum += w;
            matched += 1;
        }
        if matched < 2 || w_sum == 0.0 {
            return None;
        }
        let conf = clamp(matched as f64 * 0.24, 0.3, 0.85);
        Some((wx / w_sum, wy / w_sum, conf))
    }

    fn update_rooms_and_events(&mut self, now_ms: i64) {
        let cols = self.motion_grid.cols;
        let rows = self.motion_grid.rows;
        let cell_w = self.floorplan.width_m / cols as f64;
        let cell_h = self.floorplan.height_m / rows as f64;

        let rooms_snapshot = self.floorplan.rooms.clone();
        let mut active_ids = HashSet::new();
        let mut pending_events: Vec<(&'static str, String, String, f64)> = Vec::new();

        for r in &rooms_snapshot {
            active_ids.insert(r.id.clone());
            let mut max_motion = 0.0_f64;
            let mut cov_sum = 0.0;
            let mut cov_count = 0usize;
            for row in 0..rows {
                let cy = (row as f64 + 0.5) * cell_h;
                if cy < r.y || cy > r.y + r.h {
                    continue;
                }
                for col in 0..cols {
                    let cx = (col as f64 + 0.5) * cell_w;
                    if cx < r.x || cx > r.x + r.w {
                        continue;
                    }
                    let idx = row * cols + col;
                    max_motion = max_motion.max(self.motion_grid.values[idx]);
                    cov_sum += self.coverage_grid.values[idx];
                    cov_count += 1;
                }
            }

            let mut t_count = 0usize;
            for tg in &self.targets {
                if point_in_room(tg.tracker.x, tg.tracker.y, r) {
                    t_count += 1;
                    max_motion = max_motion.max(tg.confidence);
                }
            }

            let mut new_state = self.classify_motion(max_motion).to_string();
            if t_count > 0 && new_state == "calm" {
                new_state = "subtle".into();
            }

            let entry = self.room_states.entry(r.id.clone()).or_insert_with(|| RoomStatus {
                room_id: r.id.clone(),
                room_name: r.name.clone(),
                motion_level: 0.0,
                state: "calm".into(),
                occupied: false,
                target_count: 0,
                mean_signal_dbm: -70.0,
                last_motion_ms: 0,
            });
            let prev_state = entry.state.clone();
            entry.room_name = r.name.clone();
            entry.motion_level = round3(max_motion);
            entry.target_count = t_count;
            if cov_count > 0 {
                entry.mean_signal_dbm = round1(cov_sum / cov_count as f64);
            }
            entry.state = new_state.clone();
            entry.occupied = new_state != "calm" || t_count > 0;
            if new_state != "calm" {
                entry.last_motion_ms = now_ms;
            }

            if prev_state == "calm" && new_state == "active" {
                pending_events.push((
                    "active",
                    r.name.clone(),
                    format!("Active movement detected in {}", r.name),
                    max_motion,
                ));
            } else if prev_state == "active" && new_state == "calm" {
                pending_events.push((
                    "info",
                    r.name.clone(),
                    format!("{} returned to calm state", r.name),
                    max_motion,
                ));
            }
        }

        self.room_states.retain(|id, _| active_ids.contains(id));
        for (sev, room_name, msg, energy) in pending_events {
            self.push_event(sev, &room_name, &msg, energy);
        }
    }

    fn classify_motion(&self, level: f64) -> &'static str {
        let thresh = self.floorplan.calibration.motion_threshold.max(0.1);
        if level >= thresh {
            "active"
        } else if level >= thresh * 0.52 {
            "subtle"
        } else {
            "calm"
        }
    }

    fn compute_global_metrics(&self, now_ms: i64, links: &[LinkState]) -> (f64, f64, f64) {
        let mut rssi_sum = 0.0;
        let mut active_count = 0usize;
        let mut sig_scores: Vec<f64> = Vec::new();
        let mut max_csi = 0.0_f64;

        for st in self.signals.values() {
            if now_ms - st.last_seen_ms > 15_000 {
                continue;
            }
            rssi_sum += st.filtered_rssi;
            active_count += 1;
            sig_scores.push(st.motion_score);
            max_csi = max_csi.max(st.csi_energy);
        }
        if active_count == 0 {
            return (0.0, -90.0, 0.0);
        }

        // Prefer active sensing links (mapped Router / Mesh / pinned APs) when available
        // so distant unmapped neighbor APs cannot trigger false ACTIVE state with 0 targets.
        let mut link_scores: Vec<f64> = links
            .iter()
            .filter(|l| l.kind != "backhaul")
            .map(|l| l.motion_score)
            .collect();
        let top_scores = if !link_scores.is_empty() {
            link_scores.sort_by(|a, b| b.total_cmp(a));
            link_scores
        } else {
            sig_scores.sort_by(|a, b| b.total_cmp(a));
            sig_scores
        };

        let active_scores: Vec<f64> = top_scores
            .iter()
            .copied()
            .filter(|&s| s >= 0.08)
            .take(3)
            .collect();
        let motion_index = if active_scores.is_empty() {
            top_scores[0]
        } else {
            active_scores.iter().sum::<f64>() / active_scores.len() as f64
        };
        (clamp(motion_index, 0.0, 1.0), rssi_sum / active_count as f64, max_csi)
    }

    fn push_event(&mut self, severity: &str, room_name: &str, msg: &str, energy: f64) {
        let now = now_ms();
        if let Some(last) = self.events.first() {
            if last.message == msg && now - last.timestamp_ms < 3000 {
                return;
            }
        }
        self.event_seq += 1;
        self.events.insert(
            0,
            MotionEvent {
                id: format!("ev-{}", self.event_seq),
                timestamp_ms: now,
                severity: severity.to_string(),
                room_name: room_name.to_string(),
                message: msg.to_string(),
                energy: round2(energy),
            },
        );
        self.events.truncate(40);
    }
}

fn layer_elevation_z(layer: &str, is_primary: bool, bssid: &str) -> f64 {
    let h = stable_hash(bssid);
    match layer {
        "above" => round2(3.4 + ((h % 6) as f64) * 0.12),
        "below" => round2(-2.9 - ((h % 6) as f64) * 0.12),
        _ => {
            if is_primary {
                1.7
            } else {
                round2(1.4 + ((h % 5) as f64) * 0.25)
            }
        }
    }
}

fn strip_connected_suffix(ssid: &str) -> String {
    ssid.trim()
        .trim_end_matches("(connected)")
        .trim()
        .to_string()
}

fn mac_oui(bssid: &str) -> Option<String> {
    if bssid.len() == 17 && bssid.as_bytes()[2] == b':' && bssid.as_bytes()[5] == b':' {
        Some(bssid[..8].to_lowercase())
    } else {
        None
    }
}

fn stable_hash(s: &str) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn compute_std_dev(vals: &[f64]) -> f64 {
    if vals.len() < 2 {
        return 0.0;
    }
    let mean = vals.iter().sum::<f64>() / vals.len() as f64;
    let var = vals.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / vals.len() as f64;
    var.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CalibrationConfig, Room, SignalSample, SourceMode, Wall};

    fn test_floorplan() -> Floorplan {
        Floorplan {
            name: "Test".into(),
            width_m: 10.0,
            height_m: 8.0,
            rooms: vec![
                Room { id: "r1".into(), name: "Living Room".into(), x: 0.0, y: 0.0, w: 5.0, h: 8.0, color: "#0ea5e9".into() },
                Room { id: "r2".into(), name: "Office".into(), x: 5.0, y: 0.0, w: 5.0, h: 8.0, color: "#10b981".into() },
            ],
            walls: vec![Wall {
                id: "w1".into(),
                x1: 5.0,
                y1: 0.0,
                x2: 5.0,
                y2: 8.0,
                material: "concrete".into(),
                attenuation_db: 10.0,
            }],
            anchors: vec![
                Anchor { id: "ap1".into(), label: "AP-West".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:01".into(), node_id: String::new(), x: 1.0, y: 1.0, tx_power_1m: -38.0 },
                Anchor { id: "ap2".into(), label: "AP-East".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:02".into(), node_id: String::new(), x: 9.0, y: 1.0, tx_power_1m: -38.0 },
                Anchor { id: "rx1".into(), label: "Node-South".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-1".into(), x: 5.0, y: 7.0, tx_power_1m: 0.0 },
                Anchor { id: "rx2".into(), label: "Node-West".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-2".into(), x: 1.0, y: 7.0, tx_power_1m: 0.0 },
            ],
            fingerprints: Vec::new(),
            calibration: CalibrationConfig {
                path_loss_exponent: 2.6,
                default_tx_power_1m: -38.0,
                motion_threshold: 0.25,
                baseline_alpha: 0.01,
                grid_resolution_m: 0.5,
            },
            updated_at_ms: now_ms(),
        }
    }

    fn dummy_status() -> (CaptureStatus, SimulatorState) {
        (
            CaptureStatus {
                backend: "rust".into(),
                mode: SourceMode::Simulator,
                interface: "sim0".into(),
                udp_addr: ":5500".into(),
                healthy: true,
                status_message: "ok".into(),
                sample_rate_hz: 8.0,
                frames_received: 0,
                available_ifaces: Vec::new(),
                os: "linux".into(),
                connected_ssid: String::new(),
                known_ssids: Vec::new(),
                ssid_redacted: false,
                recording: false,
                recording_name: String::new(),
                replaying: false,
                calibrating: false,
                calibrate_pct: 0,
            },
            SimulatorState {
                active: true,
                paused: false,
                auto_walk: true,
                speed_scale: 1.0,
                person_count: 1,
                people: Vec::new(),
            },
        )
    }

    #[test]
    fn test_rti_motion_and_room_detection() {
        let m = Mapper::new(test_floorplan());
        let t0 = now_ms();
        for i in 0..10 {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 100,
                source_mode: SourceMode::Simulator,
                interface: "sim0".into(),
                samples: vec![
                    SignalSample { source_node: "node-1".into(), bssid: "aa:bb:cc:00:00:01".into(), ssid: "AP-West".into(), channel: 36, freq_mhz: 5180, rssi: -54.0, noise: -95.0, link_quality: 0.7, csi: vec![20.0, 22.0, 21.0, 20.0], ..Default::default() },
                    SignalSample { source_node: "node-2".into(), bssid: "aa:bb:cc:00:00:01".into(), ssid: "AP-West".into(), channel: 36, freq_mhz: 5180, rssi: -52.0, noise: -95.0, link_quality: 0.7, csi: vec![24.0, 25.0, 24.0, 23.0], ..Default::default() },
                    SignalSample { source_node: "node-1".into(), bssid: "aa:bb:cc:00:00:02".into(), ssid: "AP-East".into(), channel: 44, freq_mhz: 5220, rssi: -55.0, noise: -95.0, link_quality: 0.7, csi: vec![19.0, 20.0, 20.0, 21.0], ..Default::default() },
                ],
            });
        }
        let (cs, ss) = dummy_status();
        let calm = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm.motion_state, "calm");

        for i in 10..20 {
            let delta = if i % 2 == 0 { -4.0 } else { -7.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 100,
                source_mode: SourceMode::Simulator,
                interface: "sim0".into(),
                samples: vec![
                    SignalSample { source_node: "node-1".into(), bssid: "aa:bb:cc:00:00:01".into(), ssid: "AP-West".into(), channel: 36, freq_mhz: 5180, rssi: -54.0 + delta, noise: -95.0, link_quality: 0.6, csi: vec![11.0, 29.0, 13.0, 27.0], ..Default::default() },
                    SignalSample { source_node: "node-2".into(), bssid: "aa:bb:cc:00:00:01".into(), ssid: "AP-West".into(), channel: 36, freq_mhz: 5180, rssi: -52.0 + delta, noise: -95.0, link_quality: 0.6, csi: vec![14.0, 32.0, 12.0, 31.0], ..Default::default() },
                    SignalSample { source_node: "node-1".into(), bssid: "aa:bb:cc:00:00:02".into(), ssid: "AP-East".into(), channel: 44, freq_mhz: 5220, rssi: -55.0, noise: -95.0, link_quality: 0.7, csi: vec![19.0, 20.0, 20.0, 21.0], ..Default::default() },
                ],
            });
        }
        let active = m.snapshot(cs, ss);
        assert_eq!(active.motion_state, "active");
        assert!(!active.targets.is_empty());
        assert_eq!(active.targets[0].room_name, "Living Room");
    }

    #[test]
    fn test_knn_localization() {
        let mut fp = test_floorplan();
        fp.anchors.truncate(2);
        let mut s1 = BTreeMap::new();
        s1.insert("aa:bb:cc:00:00:01".into(), -44.0);
        s1.insert("aa:bb:cc:00:00:02".into(), -68.0);
        let mut s2 = BTreeMap::new();
        s2.insert("aa:bb:cc:00:00:01".into(), -69.0);
        s2.insert("aa:bb:cc:00:00:02".into(), -43.0);
        fp.fingerprints = vec![
            Fingerprint { id: "f1".into(), label: String::new(), x: 2.0, y: 4.0, mean_rssi: -56.0, signals: s1, sample_size: 2, recorded_at_ms: now_ms() },
            Fingerprint { id: "f2".into(), label: String::new(), x: 8.0, y: 4.0, mean_rssi: -56.0, signals: s2, sample_size: 2, recorded_at_ms: now_ms() },
        ];
        let m = Mapper::new(fp);
        m.process_frame(SignalFrame {
            timestamp_ms: now_ms(),
            source_mode: SourceMode::LinuxIW,
            interface: "wlan0".into(),
            samples: vec![
                SignalSample { source_node: "local".into(), bssid: "aa:bb:cc:00:00:01".into(), ssid: "AP1".into(), channel: 36, freq_mhz: 5180, rssi: -68.0, noise: -95.0, link_quality: 0.5, csi: Vec::new(), ..Default::default() },
                SignalSample { source_node: "local".into(), bssid: "aa:bb:cc:00:00:02".into(), ssid: "AP2".into(), channel: 44, freq_mhz: 5220, rssi: -44.0, noise: -95.0, link_quality: 0.8, csi: Vec::new(), ..Default::default() },
            ],
        });
        let (cs, ss) = dummy_status();
        let snap = m.snapshot(cs, ss);
        assert_eq!(snap.targets.len(), 1);
        assert_eq!(snap.targets[0].method, "knn");
        assert_eq!(snap.targets[0].room_name, "Office");
    }

    #[test]
    fn test_mesh_nodes_stay_static_under_rssi_fluctuation() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let t0 = now_ms();
        // Initial calm frame locks static Mesh node positions.
        m.process_frame(SignalFrame {
            timestamp_ms: t0,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![
                SignalSample { source_node: "local".into(), bssid: "mac:en0:connected:ch161".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -40.0, noise: -85.0, link_quality: 0.9, csi: Vec::new(), ..Default::default() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch100:1".into(), ssid: "AP Ch100".into(), channel: 100, freq_mhz: 5500, rssi: -54.0, noise: -85.0, link_quality: 0.7, csi: Vec::new(), ..Default::default() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch10:1".into(), ssid: "AP Ch10".into(), channel: 10, freq_mhz: 2457, rssi: -56.0, noise: -85.0, link_quality: 0.65, csi: Vec::new(), ..Default::default() },
            ],
        });
        let (cs, ss) = dummy_status();
        let initial = m.snapshot(cs.clone(), ss.clone()).mesh_nodes;
        assert_eq!(initial.len(), 3);

        // Feed heavy RSSI fluctuations that swap signal strengths across frames.
        for i in 1..15 {
            let jitter = if i % 2 == 0 { -9.0 } else { 5.0 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![
                    SignalSample { source_node: "local".into(), bssid: "mac:en0:connected:ch161".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -40.0 + jitter, noise: -85.0, link_quality: 0.8, csi: Vec::new(), ..Default::default() },
                    SignalSample { source_node: "local".into(), bssid: "mac:ch100:1".into(), ssid: "AP Ch100".into(), channel: 100, freq_mhz: 5500, rssi: -54.0 - jitter, noise: -85.0, link_quality: 0.6, csi: Vec::new(), ..Default::default() },
                    SignalSample { source_node: "local".into(), bssid: "mac:ch10:1".into(), ssid: "AP Ch10".into(), channel: 10, freq_mhz: 2457, rssi: -56.0 + jitter * 0.8, noise: -85.0, link_quality: 0.6, csi: Vec::new(), ..Default::default() },
                ],
            });
        }

        let after = m.snapshot(cs, ss).mesh_nodes;
        assert_eq!(after.len(), initial.len());
        for (a, b) in initial.iter().zip(after.iter()) {
            assert_eq!(a.bssid, b.bssid);
            assert_eq!(a.x, b.x, "mesh node x should stay static");
            assert_eq!(a.y, b.y, "mesh node y should stay static");
            assert_eq!(a.z, b.z, "mesh node z should stay static");
            assert_eq!(a.layer, b.layer, "mesh node layer should stay static");
        }
    }

    #[test]
    fn test_mesh_off_keeps_primary_router_and_10m_trail_retention() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let t0 = now_ms();
        m.process_frame(SignalFrame {
            timestamp_ms: t0,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![
                SignalSample { source_node: "local".into(), bssid: "mac:en0:connected:ch161".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -41.0, noise: -85.0, link_quality: 0.9, csi: Vec::new(), ..Default::default() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch100:1".into(), ssid: "AP Ch100".into(), channel: 100, freq_mhz: 5500, rssi: -55.0, noise: -85.0, link_quality: 0.7, csi: Vec::new(), ..Default::default() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch10:1".into(), ssid: "AP Ch10".into(), channel: 10, freq_mhz: 2457, rssi: -58.0, noise: -85.0, link_quality: 0.65, csi: Vec::new(), ..Default::default() },
            ],
        });

        // Turn Mesh Auto-Mapper OFF -> only the single primary Router should remain located.
        m.update_mesh_config(Some(false), None, None, None, None);
        let (cs, ss) = dummy_status();
        let snap = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap.mesh_nodes.len(), 1);
        assert!(snap.mesh_nodes[0].is_primary);
        assert_eq!(snap.mesh_nodes[0].ssid, "loudest");

        // Verify 10-minute trail retention archives & expires properly.
        {
            let mut inner = m.inner.write().unwrap();
            inner.faded_trails.push(FadedTrail {
                id: "target-99".into(),
                label: "Target 99".into(),
                x: 4.0,
                y: 4.0,
                z: 1.2,
                layer: "room".into(),
                method: "rti".into(),
                trail: vec![
                    Point2D { x: 3.0, y: 3.0, ts_ms: t0 - 5 * 60 * 1000 }, // 5m old (kept)
                    Point2D { x: 4.0, y: 4.0, ts_ms: t0 - 2 * 60 * 1000 }, // 2m old (kept)
                ],
            });
            inner.faded_trails.push(FadedTrail {
                id: "target-98".into(),
                label: "Target 98".into(),
                x: 2.0,
                y: 2.0,
                z: 1.2,
                layer: "room".into(),
                method: "rti".into(),
                trail: vec![
                    Point2D { x: 1.0, y: 1.0, ts_ms: t0 - 12 * 60 * 1000 }, // 12m old (expired)
                    Point2D { x: 2.0, y: 2.0, ts_ms: t0 - 11 * 60 * 1000 }, // 11m old (expired)
                ],
            });
        }
        let snap2 = m.snapshot(cs, ss);
        assert!(snap2.targets.iter().any(|t| t.id == "target-99" && !t.active && t.trail.len() == 2));
        assert!(!snap2.targets.iter().any(|t| t.id == "target-98"));
    }

    #[test]
    fn test_rssi_only_single_link_and_mesh_movement_creates_target() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 1. Calm RSSI-only frames with connected router + idle neighbor APs stay calm with 0 targets.
        for i in 0..8 {
            let jitter = if i % 2 == 0 { 0.0 } else { -0.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::LinuxIW,
                interface: "wlp0s20f3".into(),
                samples: vec![
                    SignalSample { source_node: "local".into(), bssid: "5a:04:4f:23:ff:4d".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -44.0 + jitter, noise: -95.0, link_quality: 0.9, csi: Vec::new(), ..Default::default() },
                    SignalSample { source_node: "local".into(), bssid: "5a:04:4f:53:ff:4c".into(), ssid: "applicant".into(), channel: 2, freq_mhz: 2417, rssi: -41.0, noise: -95.0, link_quality: 0.9, csi: Vec::new(), ..Default::default() },
                    SignalSample { source_node: "local".into(), bssid: "2a:64:1f:10:bb:2d".into(), ssid: "Soundbar".into(), channel: 161, freq_mhz: 5805, rssi: -55.0, noise: -95.0, link_quality: 0.7, csi: Vec::new(), ..Default::default() },
                ],
            });
        }
        let calm = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm.motion_state, "calm");
        assert!(calm.targets.is_empty(), "expected 0 targets when calm");

        // 2. Walking perturbation on the connected RSSI-only link with auto_mesh=true spawns a target.
        for i in 8..16 {
            let drop = if i % 2 == 0 { -3.5 } else { -6.0 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::LinuxIW,
                interface: "wlp0s20f3".into(),
                samples: vec![
                    SignalSample { source_node: "local".into(), bssid: "5a:04:4f:23:ff:4d".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -44.0 + drop, noise: -95.0, link_quality: 0.8, csi: Vec::new(), ..Default::default() },
                ],
            });
        }
        let active_mesh = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(active_mesh.motion_state, "active");
        assert!(
            active_mesh.targets.iter().any(|t| t.active),
            "expected active target during RSSI-only walking with auto_mesh=true"
        );

        // 3. Single-Router mode (auto_mesh=false, only 1 sensing link) also tracks movement targets.
        m.update_mesh_config(Some(false), None, None, None, None);
        for i in 16..24 {
            let drop = if i % 2 == 0 { -4.0 } else { -6.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::LinuxIW,
                interface: "wlp0s20f3".into(),
                samples: vec![
                    SignalSample { source_node: "local".into(), bssid: "5a:04:4f:23:ff:4d".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -44.0 + drop, noise: -95.0, link_quality: 0.78, csi: Vec::new(), ..Default::default() },
                ],
            });
        }
        let active_single = m.snapshot(cs, ss);
        assert_eq!(active_single.links.len(), 1);
        assert_eq!(active_single.motion_state, "active");
        assert!(
            active_single.targets.iter().any(|t| t.active),
            "expected active target during RSSI-only walking with auto_mesh=false"
        );
    }

    #[test]
    fn test_unmapped_neighbor_spike_does_not_trigger_false_active_or_block_macos_tracking() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Populate connected router + 6 mesh APs + 1 weak distant unmapped neighbor (#8).
        let mut base_samples = vec![
            SignalSample { source_node: "local".into(), bssid: "mac:en0:connected:ch161".into(), ssid: "loudest (connected)".into(), channel: 161, freq_mhz: 5805, rssi: -36.0, noise: -95.0, link_quality: 0.95, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch10:1".into(), ssid: "AP Ch10".into(), channel: 10, freq_mhz: 2457, rssi: -45.0, noise: -95.0, link_quality: 0.85, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch100:1".into(), ssid: "AP Ch100".into(), channel: 100, freq_mhz: 5500, rssi: -49.0, noise: -95.0, link_quality: 0.8, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch7:1".into(), ssid: "AP Ch7".into(), channel: 7, freq_mhz: 2442, rssi: -52.0, noise: -95.0, link_quality: 0.76, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch64:1".into(), ssid: "AP Ch64".into(), channel: 64, freq_mhz: 5320, rssi: -55.0, noise: -95.0, link_quality: 0.72, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch153:1".into(), ssid: "AP Ch153".into(), channel: 153, freq_mhz: 5765, rssi: -58.0, noise: -95.0, link_quality: 0.68, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:ch36:1".into(), ssid: "AP Ch36".into(), channel: 36, freq_mhz: 5180, rssi: -60.0, noise: -95.0, link_quality: 0.65, csi: Vec::new(), ..Default::default() },
            SignalSample { source_node: "local".into(), bssid: "mac:distant:99".into(), ssid: "AP Ch1 #9".into(), channel: 1, freq_mhz: 2412, rssi: -84.0, noise: -95.0, link_quality: 0.25, csi: Vec::new(), ..Default::default() },
        ];
        for i in 0..6 {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: base_samples.clone(),
            });
        }
        // Spike ONLY the unmapped distant street AP (#8) by 20 dB; mapped room links stay calm.
        base_samples[7].rssi = -62.0;
        m.process_frame(SignalFrame {
            timestamp_ms: t0 + 1750,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![base_samples[0].clone(), base_samples[7].clone()],
        });
        let calm_room = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm_room.motion_state, "calm", "unmapped distant AP must not cause false ACTIVE state");
        assert!(calm_room.targets.is_empty());

        // Now walk across the connected macOS link at 4 Hz -> active target must spawn!
        for i in 0..8 {
            let dip = if i % 2 == 0 { -4.0 } else { -6.0 };
            let mut conn = base_samples[0].clone();
            conn.rssi = -36.0 + dip;
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + 2000 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![conn],
            });
        }
        let walking = m.snapshot(cs, ss);
        assert_eq!(walking.motion_state, "active");
        assert!(walking.targets.iter().any(|t| t.active), "expected tracked target during macOS 4 Hz walking");
    }

    #[test]
    fn test_24ghz_wifi4_and_wifi7_mlo_tracking_and_distance() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Calm 2.4 GHz Wi-Fi 4 link with +/- 0.5 dB idle jitter must stay calm.
        for i in 0..8 {
            let jitter = if i % 2 == 0 { 0.0 } else { -0.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![
                    SignalSample {
                        source_node: "local".into(),
                        bssid: "mac:en0:connected:2g:ch6".into(),
                        ssid: "Home24 (connected)".into(),
                        channel: 6,
                        freq_mhz: 2437,
                        wifi_gen: "Wi-Fi 4".into(),
                        rssi: -39.0 + jitter,
                        noise: -92.0,
                        link_quality: 0.9,
                        csi: Vec::new(),
                    },
                    SignalSample {
                        source_node: "local".into(),
                        bssid: "24:a4:3c:10:22:02".into(),
                        ssid: "Home24".into(),
                        channel: 36,
                        freq_mhz: 5180,
                        wifi_gen: "Wi-Fi 7".into(),
                        rssi: -44.0,
                        noise: -92.0,
                        link_quality: 0.85,
                        csi: Vec::new(),
                    },
                ],
            });
        }
        let calm = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm.motion_state, "calm");
        assert!(calm.targets.is_empty());
        assert_eq!(calm.mesh_nodes.len(), 2);
        assert_eq!(calm.mesh_nodes[0].band, "2.4GHz");
        assert_eq!(calm.mesh_nodes[0].wifi_gen, "Wi-Fi 4");
        assert_eq!(calm.mesh_nodes[1].band, "5GHz");
        assert_eq!(calm.mesh_nodes[1].wifi_gen, "Wi-Fi 7");
        // Band-aware Friis calibration: -39 dBm on 2.4 GHz (tx=-33) matches -44 dBm on 5 GHz (tx=-38).
        assert!(
            (calm.mesh_nodes[0].est_distance_m - calm.mesh_nodes[1].est_distance_m).abs() <= 0.2,
            "2.4GHz and 5GHz Friis-calibrated distances should match: {} vs {}",
            calm.mesh_nodes[0].est_distance_m,
            calm.mesh_nodes[1].est_distance_m
        );

        // Moderate 2.4 GHz walking dip (-2.5 to -3.5 dB) should still trigger active target tracking.
        for i in 8..16 {
            let dip = if i % 2 == 0 { -2.5 } else { -3.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:2g:ch6".into(),
                    ssid: "Home24 (connected)".into(),
                    channel: 6,
                    freq_mhz: 2437,
                    wifi_gen: "Wi-Fi 4".into(),
                    rssi: -39.0 + dip,
                    noise: -92.0,
                    link_quality: 0.85,
                    csi: Vec::new(),
                }],
            });
        }
        let walk24 = m.snapshot(cs, ss);
        assert_eq!(walk24.motion_state, "active");
        assert!(
            walk24.targets.iter().any(|t| t.active),
            "expected active target on 2.4 GHz Wi-Fi 4 walking dip"
        );
    }
}
