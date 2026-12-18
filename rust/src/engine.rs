use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::RwLock;

use crate::json::Json;
use crate::model::{
    Anchor, CaptureStatus, DEFAULT_BROWSER_LLM_MODEL, DEFAULT_LOCAL_LLM_ENDPOINT,
    DensePoseProfile, Fingerprint, Floorplan, HeatmapGrid, HistoryPoint, InferredWall,
    LayerSummary, LinkState, MeshNode, MotionEvent, Point2D, ProposedWall, RoomStatus,
    SignalFrame, SimulatorState, TelemetrySnapshot, TrackedSignal, TrackedTarget,
    WallInferenceConfig, WallInferenceStatus, is_allowed_browser_llm_model, now_ms,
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
        let denom = self.p + self.r;
        if denom <= 0.0 || !denom.is_finite() {
            self.x = z;
            return self.x;
        }
        let gain = self.p / denom;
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

    fn update(&mut self, mx: f64, my: f64, dt: f64) {
        let dt = clamp(dt, 0.05, 1.0);
        let px = self.x + self.vx * dt;
        let py = self.y + self.vy * dt;
        let rx = mx - px;
        let ry = my - py;
        self.x = px + self.alpha * rx;
        self.y = py + self.alpha * ry;
        let damp = (-dt / 0.95).exp();
        self.vx = (self.vx + (self.beta / dt) * rx) * damp;
        self.vy = (self.vy + (self.beta / dt) * ry) * damp;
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

const DEFAULT_TRAIL_RETENTION_MIN: i32 = 10;
const MIN_TRAIL_RETENTION_MIN: i32 = 1;
const MAX_TRAIL_RETENTION_MIN: i32 = 60;
const MAX_TRAIL_POINTS: usize = 900;
const MAX_FADED_TRAILS: usize = 8;
const TARGET_IDENTITY_RETENTION_MS: i64 = 24 * 60 * 60 * 1000; // Retain resting target identity across long pauses
const TARGET_REACQUIRE_GATE_M: f64 = 4.8; // Spatial match radius for resuming a stationary target
const MAX_TRACKED_SIGNALS: usize = 512;
const SIGNAL_EVICT_AGE_MS: i64 = 5 * 60 * 1000;
const MAX_FLOORPLAN_ROOMS: usize = 128;
const MAX_FLOORPLAN_WALLS: usize = 256;
const MAX_FLOORPLAN_ANCHORS: usize = 128;
const MAX_FLOORPLAN_FINGERPRINTS: usize = 512;
const MAX_FINGERPRINT_SIGNALS: usize = 64;
const MAX_MESH_OVERRIDES: usize = MAX_TRACKED_SIGNALS;

// RF DensePose-inspired person Re-ID parameters
const DENSEPOSE_DIM: usize = 12;
const DENSEPOSE_PARTS: usize = 6;
const DENSEPOSE_CSI_STRONG_SIM: f64 = 0.86;
const DENSEPOSE_SPATIAL_MIN_SIM: f64 = 0.60;
const DENSEPOSE_CROSSING_FREEZE_M: f64 = 1.6;

#[derive(Debug, Clone)]
struct DensePoseObs {
    valid: bool,
    has_csi: bool,
    embedding: [f64; DENSEPOSE_DIM],
    body_parts: [f64; DENSEPOSE_PARTS],
    shadow_db: f64,
    gait_hz: f64,
    height_est_m: f64,
}

impl DensePoseObs {
    fn empty() -> Self {
        Self {
            valid: false,
            has_csi: false,
            embedding: [0.0; DENSEPOSE_DIM],
            body_parts: [1.0 / 6.0; DENSEPOSE_PARTS],
            shadow_db: 0.0,
            gait_hz: 0.0,
            height_est_m: 1.70,
        }
    }
}

#[derive(Debug, Clone)]
struct DensePoseState {
    signature_id: String,
    has_csi: bool,
    obs_count: u32,
    ema_embedding: [f64; DENSEPOSE_DIM],
    ema_parts: [f64; DENSEPOSE_PARTS],
    shadow_db: f64,
    gait_hz: f64,
    height_est_m: f64,
    reid_confidence: f64,
    reid_matches: u32,
    sig_locked: bool,
    last_reid_event_ms: i64,
}

impl DensePoseState {
    fn default_for_id(target_id: &str) -> Self {
        Self {
            signature_id: compute_signature_id(target_id, &[0.0; DENSEPOSE_DIM], false),
            has_csi: false,
            obs_count: 0,
            ema_embedding: [0.0; DENSEPOSE_DIM],
            ema_parts: [1.0 / 6.0; DENSEPOSE_PARTS],
            shadow_db: 0.0,
            gait_hz: 0.0,
            height_est_m: 1.70,
            reid_confidence: 0.0,
            reid_matches: 0,
            sig_locked: false,
            last_reid_event_ms: 0,
        }
    }

    fn from_obs(target_id: &str, obs: &DensePoseObs) -> Self {
        if !obs.valid {
            return Self::default_for_id(target_id);
        }
        Self {
            signature_id: compute_signature_id(target_id, &obs.embedding, obs.has_csi),
            has_csi: obs.has_csi,
            obs_count: 1,
            ema_embedding: obs.embedding,
            ema_parts: obs.body_parts,
            shadow_db: obs.shadow_db,
            gait_hz: obs.gait_hz,
            height_est_m: obs.height_est_m,
            reid_confidence: if obs.has_csi { 0.86 } else { 0.72 },
            reid_matches: 0,
            sig_locked: false,
            last_reid_event_ms: 0,
        }
    }

    fn update(&mut self, target_id: &str, obs: &DensePoseObs, similarity: f64, frozen: bool) {
        if !obs.valid {
            return;
        }
        self.obs_count = self.obs_count.saturating_add(1);
        if obs.has_csi && !self.has_csi {
            // Upgrade from RSSI-only fallback to full CSI DensePose signature.
            self.has_csi = true;
            self.ema_embedding = obs.embedding;
            self.ema_parts = obs.body_parts;
            self.shadow_db = obs.shadow_db;
            self.gait_hz = obs.gait_hz;
            self.height_est_m = obs.height_est_m;
            self.reid_confidence = clamp(similarity.max(0.84), 0.0, 1.0);
            self.signature_id = compute_signature_id(target_id, &self.ema_embedding, true);
            self.sig_locked = false;
            return;
        }

        let alpha = if frozen {
            0.03
        } else if self.obs_count <= 3 {
            0.42
        } else {
            0.18
        };
        for i in 0..DENSEPOSE_DIM {
            self.ema_embedding[i] = (1.0 - alpha) * self.ema_embedding[i] + alpha * obs.embedding[i];
        }
        normalize_vec12(&mut self.ema_embedding);

        let mut part_sum = 0.0;
        for b in 0..DENSEPOSE_PARTS {
            self.ema_parts[b] = (1.0 - alpha) * self.ema_parts[b] + alpha * obs.body_parts[b];
            part_sum += self.ema_parts[b];
        }
        if part_sum > 1e-6 {
            for b in 0..DENSEPOSE_PARTS {
                self.ema_parts[b] /= part_sum;
            }
        }
        self.shadow_db = (1.0 - alpha) * self.shadow_db + alpha * obs.shadow_db;
        self.gait_hz = (1.0 - alpha) * self.gait_hz + alpha * obs.gait_hz;
        self.height_est_m = clamp(
            (1.0 - alpha) * self.height_est_m + alpha * obs.height_est_m,
            1.48,
            2.02,
        );
        if similarity.is_finite() && similarity > 0.0 {
            self.reid_confidence = clamp(0.55 * self.reid_confidence + 0.45 * similarity, 0.0, 1.0);
        }
        if !self.sig_locked && self.obs_count >= 3 {
            self.signature_id = compute_signature_id(target_id, &self.ema_embedding, self.has_csi);
            self.sig_locked = true;
        }
    }

    fn to_profile(&self, active: bool, speed_mps: f64) -> DensePoseProfile {
        let mode = if self.has_csi {
            "csi_densepose"
        } else {
            "rssi_gait_profile"
        };
        let posture = if !active {
            "stationary"
        } else if speed_mps >= 1.95 {
            "running"
        } else if speed_mps >= 0.28 {
            "walking"
        } else if self.has_csi
            && self.shadow_db > 1.2
            && (self.ema_parts[0] + self.ema_parts[1]) < 0.34
        {
            "crouching"
        } else {
            "standing"
        };
        let mut parts = [0.0; DENSEPOSE_PARTS];
        for b in 0..DENSEPOSE_PARTS {
            parts[b] = round3(clamp(self.ema_parts[b], 0.0, 1.0));
        }
        let emb: Vec<f64> = self.ema_embedding.iter().map(|&v| round3(v)).collect();
        DensePoseProfile {
            signature_id: self.signature_id.clone(),
            mode: mode.to_string(),
            posture: posture.to_string(),
            reid_confidence: round2(clamp(self.reid_confidence, 0.0, 1.0)),
            reid_matches: self.reid_matches,
            height_est_m: round2(clamp(self.height_est_m, 1.48, 2.02)),
            gait_hz: round2(clamp(self.gait_hz, 0.0, 3.5)),
            body_parts: parts,
            embedding: emb,
        }
    }
}

fn normalize_vec12(v: &mut [f64; DENSEPOSE_DIM]) {
    let mut sq = 0.0;
    for &x in v.iter() {
        if x.is_finite() {
            sq += x * x;
        }
    }
    let norm = sq.sqrt();
    if norm > 1e-9 && norm.is_finite() {
        for x in v.iter_mut() {
            *x = if x.is_finite() { *x / norm } else { 0.0 };
        }
    } else {
        for x in v.iter_mut() {
            *x = 0.0;
        }
    }
}

fn cosine_sim12(a: &[f64; DENSEPOSE_DIM], b: &[f64; DENSEPOSE_DIM]) -> f64 {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for i in 0..DENSEPOSE_DIM {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    let denom = (na * nb).sqrt();
    if denom <= 1e-9 || !denom.is_finite() {
        return 0.0;
    }
    clamp(dot / denom, 0.0, 1.0)
}

fn compute_signature_id(seed_id: &str, emb: &[f64; DENSEPOSE_DIM], has_csi: bool) -> String {
    let mut has_energy = false;
    let mut h: u64 = 14695981039346656037;
    let mode_byte = if has_csi { b'C' } else { b'R' };
    h ^= mode_byte as u64;
    h = h.wrapping_mul(1099511628211);
    for &x in emb.iter() {
        if x.abs() > 1e-4 {
            has_energy = true;
        }
        let q = clamp(x * 12.0, -16.0, 16.0).round() as i32;
        h ^= (q as u32) as u64;
        h = h.wrapping_mul(1099511628211);
    }
    if !has_energy {
        h = stable_hash(seed_id);
    }
    format!("dp-{:08x}", (h & 0xffff_ffff) as u32)
}

fn estimate_rssi_cadence_hz(window: &[f64], sample_rate_hz: f64) -> f64 {
    if window.len() < 4 {
        return 0.0;
    }
    let mean = window.iter().sum::<f64>() / window.len() as f64;
    let mut state: i8 = 0;
    let mut transitions = 0usize;
    for &v in window {
        let diff = v - mean;
        if diff >= 0.32 {
            if state == -1 {
                transitions += 1;
            }
            state = 1;
        } else if diff <= -0.32 {
            if state == 1 {
                transitions += 1;
            }
            state = -1;
        }
    }
    let dur_s = (window.len() - 1) as f64 / clamp(sample_rate_hz, 1.0, 30.0);
    if dur_s <= 1e-4 {
        return 0.0;
    }
    clamp((transitions as f64 * 0.5) / dur_s, 0.0, 3.5)
}

/// Solves exact maximum-cardinality, minimum-total-cost assignment for small bipartite graphs
/// (active targets <= 3, resting gallery <= 8, candidate peaks <= 3).
fn solve_optimal_assignment(costs: &[Vec<Option<f64>>]) -> Vec<Option<usize>> {
    let rows = costs.len();
    if rows == 0 {
        return Vec::new();
    }
    let cols = costs[0].len();
    if cols == 0 {
        return vec![None; rows];
    }

    // Iterate over the smaller dimension so recursion depth is bounded by min(rows, cols) <= 3.
    if rows <= cols {
        let mut best_match = vec![None; rows];
        let mut best_count = 0usize;
        let mut best_cost = f64::INFINITY;
        let mut cur = vec![None; rows];
        let mut used_col = vec![false; cols];

        fn dfs_rows(
            r: usize,
            rows: usize,
            cols: usize,
            costs: &[Vec<Option<f64>>],
            used_col: &mut [bool],
            cur: &mut [Option<usize>],
            matched: usize,
            cost_sum: f64,
            best_count: &mut usize,
            best_cost: &mut f64,
            best_match: &mut [Option<usize>],
        ) {
            if matched + (rows - r) < *best_count {
                return;
            }
            if r == rows {
                if matched > *best_count || (matched == *best_count && cost_sum + 1e-9 < *best_cost)
                {
                    *best_count = matched;
                    *best_cost = cost_sum;
                    best_match.copy_from_slice(cur);
                }
                return;
            }
            for c in 0..cols {
                if !used_col[c] {
                    if let Some(edge_cost) = costs[r][c] {
                        used_col[c] = true;
                        cur[r] = Some(c);
                        dfs_rows(
                            r + 1,
                            rows,
                            cols,
                            costs,
                            used_col,
                            cur,
                            matched + 1,
                            cost_sum + edge_cost,
                            best_count,
                            best_cost,
                            best_match,
                        );
                        cur[r] = None;
                        used_col[c] = false;
                    }
                }
            }
            // Also consider leaving row r unmatched.
            dfs_rows(
                r + 1,
                rows,
                cols,
                costs,
                used_col,
                cur,
                matched,
                cost_sum,
                best_count,
                best_cost,
                best_match,
            );
        }

        dfs_rows(
            0,
            rows,
            cols,
            costs,
            &mut used_col,
            &mut cur,
            0,
            0.0,
            &mut best_count,
            &mut best_cost,
            &mut best_match,
        );
        best_match
    } else {
        // Transpose: search over columns (cols < rows) and map back to row -> Option<col>.
        let mut t_costs = vec![vec![None; rows]; cols];
        for r in 0..rows {
            for c in 0..cols {
                t_costs[c][r] = costs[r][c];
            }
        }
        let col_to_row = solve_optimal_assignment(&t_costs);
        let mut row_to_col = vec![None; rows];
        for (c, maybe_r) in col_to_row.into_iter().enumerate() {
            if let Some(r) = maybe_r {
                row_to_col[r] = Some(c);
            }
        }
        row_to_col
    }
}

fn sanitize_hex_color(raw: &str, fallback: &str) -> String {
    let s = raw.trim();
    let ok = (s.len() == 4 || s.len() == 7)
        && s.starts_with('#')
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        s.to_ascii_lowercase()
    } else {
        fallback.to_string()
    }
}

fn sanitize_wall_material(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "drywall" | "concrete" | "glass" | "wood" | "brick" | "metal" | "exterior" => low,
        _ => "drywall".to_string(),
    }
}

fn sanitize_wall_inference_config(cfg: &mut WallInferenceConfig) {
    cfg.mode = match cfg.mode.trim() {
        "browser_llm" => "browser_llm".to_string(),
        "local_llm" => "local_llm".to_string(),
        _ => "edge".to_string(),
    };
    let clean_bm = crate::capture::sanitize_untrusted_text(&cfg.browser_model, 128);
    cfg.browser_model = if is_allowed_browser_llm_model(&clean_bm) {
        clean_bm
    } else {
        DEFAULT_BROWSER_LLM_MODEL.to_string()
    };
    cfg.local_endpoint = match crate::llm::parse_loopback_endpoint(&cfg.local_endpoint) {
        Ok(ep) => ep.display_base,
        Err(_) => DEFAULT_LOCAL_LLM_ENDPOINT.to_string(),
    };
    cfg.local_model = crate::capture::sanitize_untrusted_text(&cfg.local_model, 128);
    cfg.auto_refine_sec = if cfg.auto_refine_sec <= 0 {
        0
    } else {
        cfg.auto_refine_sec.clamp(15, 300)
    };
}

fn sanitize_floorplan(fp: &mut Floorplan) {
    let clean_name = crate::capture::sanitize_untrusted_text(&fp.name, 80);
    fp.name = if clean_name.is_empty() {
        "WaveMap Floorplan".to_string()
    } else {
        clean_name
    };
    if !fp.width_m.is_finite() || fp.width_m <= 0.0 {
        fp.width_m = 14.0;
    } else {
        fp.width_m = clamp(fp.width_m, 2.0, 200.0);
    }
    if !fp.height_m.is_finite() || fp.height_m <= 0.0 {
        fp.height_m = 10.0;
    } else {
        fp.height_m = clamp(fp.height_m, 2.0, 200.0);
    }
    if !fp.calibration.path_loss_exponent.is_finite() || fp.calibration.path_loss_exponent <= 0.0 {
        fp.calibration.path_loss_exponent = 2.65;
    } else {
        fp.calibration.path_loss_exponent = clamp(fp.calibration.path_loss_exponent, 1.2, 6.0);
    }
    if !fp.calibration.default_tx_power_1m.is_finite() || fp.calibration.default_tx_power_1m == 0.0 {
        fp.calibration.default_tx_power_1m = -38.0;
    } else {
        fp.calibration.default_tx_power_1m = clamp(fp.calibration.default_tx_power_1m, -90.0, 0.0);
    }
    if !fp.calibration.motion_threshold.is_finite() || fp.calibration.motion_threshold <= 0.0 {
        fp.calibration.motion_threshold = 0.26;
    } else {
        fp.calibration.motion_threshold = clamp(fp.calibration.motion_threshold, 0.03, 0.95);
    }
    if !fp.calibration.baseline_alpha.is_finite() || fp.calibration.baseline_alpha <= 0.0 {
        fp.calibration.baseline_alpha = 0.008;
    } else {
        fp.calibration.baseline_alpha = clamp(fp.calibration.baseline_alpha, 0.001, 0.25);
    }
    if !fp.calibration.grid_resolution_m.is_finite() || fp.calibration.grid_resolution_m < 0.2 {
        fp.calibration.grid_resolution_m = 0.4;
    } else {
        fp.calibration.grid_resolution_m = clamp(fp.calibration.grid_resolution_m, 0.2, 2.0);
    }
    if fp.calibration.trail_retention_min <= 0 {
        fp.calibration.trail_retention_min = DEFAULT_TRAIL_RETENTION_MIN;
    } else {
        fp.calibration.trail_retention_min = fp
            .calibration
            .trail_retention_min
            .clamp(MIN_TRAIL_RETENTION_MIN, MAX_TRAIL_RETENTION_MIN);
    }
    sanitize_wall_inference_config(&mut fp.calibration.wall_inference);

    let w_lim = fp.width_m;
    let h_lim = fp.height_m;

    fp.rooms.truncate(MAX_FLOORPLAN_ROOMS);
    fp.rooms.retain_mut(|r| {
        if !r.x.is_finite() || !r.y.is_finite() || !r.w.is_finite() || !r.h.is_finite() {
            return false;
        }
        if r.w <= 0.0 || r.h <= 0.0 {
            return false;
        }
        r.id = crate::capture::sanitize_untrusted_text(&r.id, 64);
        if r.id.is_empty() {
            r.id = "rm".to_string();
        }
        r.name = crate::capture::sanitize_untrusted_text(&r.name, 64);
        if r.name.is_empty() {
            r.name = "Room".to_string();
        }
        r.x = clamp(r.x, 0.0, (w_lim - 0.1).max(0.0));
        r.y = clamp(r.y, 0.0, (h_lim - 0.1).max(0.0));
        r.w = clamp(r.w, 0.1, (w_lim - r.x).max(0.1));
        r.h = clamp(r.h, 0.1, (h_lim - r.y).max(0.1));
        r.color = sanitize_hex_color(&r.color, "#06b6d4");
        true
    });

    fp.walls.truncate(MAX_FLOORPLAN_WALLS);
    fp.walls.retain_mut(|w| {
        if !w.x1.is_finite() || !w.y1.is_finite() || !w.x2.is_finite() || !w.y2.is_finite() {
            return false;
        }
        w.id = crate::capture::sanitize_untrusted_text(&w.id, 64);
        if w.id.is_empty() {
            w.id = "w".to_string();
        }
        w.x1 = clamp(w.x1, 0.0, w_lim);
        w.y1 = clamp(w.y1, 0.0, h_lim);
        w.x2 = clamp(w.x2, 0.0, w_lim);
        w.y2 = clamp(w.y2, 0.0, h_lim);
        w.material = sanitize_wall_material(&w.material);
        w.attenuation_db = if w.attenuation_db.is_finite() {
            clamp(w.attenuation_db, 0.0, 40.0)
        } else {
            3.5
        };
        true
    });

    fp.anchors.truncate(MAX_FLOORPLAN_ANCHORS);
    fp.anchors.retain_mut(|a| {
        if !a.x.is_finite() || !a.y.is_finite() {
            return false;
        }
        a.id = crate::capture::sanitize_untrusted_text(&a.id, 64);
        if a.id.is_empty() {
            a.id = "anchor".to_string();
        }
        a.label = crate::capture::sanitize_untrusted_text(&a.label, 64);
        a.role = if a.role.eq_ignore_ascii_case("sensor") {
            "sensor".to_string()
        } else {
            "ap".to_string()
        };
        a.bssid = crate::capture::sanitize_untrusted_text(&a.bssid, 64).to_lowercase();
        a.node_id = crate::capture::sanitize_untrusted_text(&a.node_id, 64);
        a.x = clamp(a.x, 0.0, w_lim);
        a.y = clamp(a.y, 0.0, h_lim);
        a.tx_power_1m = if a.tx_power_1m.is_finite() && a.tx_power_1m != 0.0 {
            clamp(a.tx_power_1m, -90.0, 0.0)
        } else {
            0.0
        };
        true
    });

    fp.fingerprints.truncate(MAX_FLOORPLAN_FINGERPRINTS);
    fp.fingerprints.retain_mut(|f| {
        if !f.x.is_finite() || !f.y.is_finite() {
            return false;
        }
        f.id = crate::capture::sanitize_untrusted_text(&f.id, 64);
        if f.id.is_empty() {
            f.id = "fp".to_string();
        }
        f.label = crate::capture::sanitize_untrusted_text(&f.label, 64);
        f.x = clamp(f.x, 0.0, w_lim);
        f.y = clamp(f.y, 0.0, h_lim);
        f.mean_rssi = if f.mean_rssi.is_finite() {
            clamp(f.mean_rssi, -120.0, 0.0)
        } else {
            -70.0
        };
        let mut clean_sigs = BTreeMap::new();
        for (k, &v) in &f.signals {
            if clean_sigs.len() >= MAX_FINGERPRINT_SIGNALS {
                break;
            }
            let ck = crate::capture::sanitize_untrusted_text(k, 64).to_lowercase();
            if !ck.is_empty() && v.is_finite() && (-120.0..=0.0).contains(&v) {
                clean_sigs.insert(ck, v);
            }
        }
        f.signals = clean_sigs;
        f.sample_size = f.signals.len();
        true
    });
}

/// Bounds a target's trail to `max_len` points by iteratively decimating the oldest half,
/// preserving the start point, the full 60-minute path envelope, and recent high-resolution points.
fn thin_trail(trail: &mut Vec<Point2D>, max_len: usize) {
    if trail.len() <= max_len || max_len < 4 {
        return;
    }
    while trail.len() > max_len {
        let split = trail.len() / 2;
        let mut thinned = Vec::with_capacity(trail.len() - split / 2);
        for (idx, pt) in trail.iter().enumerate() {
            if idx < split {
                if idx == 0 || idx % 2 == 0 {
                    thinned.push(*pt);
                }
            } else {
                thinned.push(*pt);
            }
        }
        if thinned.len() >= trail.len() {
            break;
        }
        *trail = thinned;
    }
}

fn normalize_target_layer(layer: &str) -> &'static str {
    match layer {
        "above" => "above",
        "below" => "below",
        _ => "room",
    }
}

fn target_z_for_layer(layer: &str) -> f64 {
    match layer {
        "above" => 4.55,
        "below" => -1.85,
        _ => 1.2,
    }
}

struct PeakCandidate {
    x: f64,
    y: f64,
    confidence: f64,
    method: &'static str,
    obs: DensePoseObs,
    z: f64,
    layer: &'static str,
}

struct TargetState {
    id: String,
    label: String,
    tracker: Tracker2D,
    z: f64,
    layer: String,
    prev_vx: f64,
    prev_vy: f64,
    confidence: f64,
    method: String,
    trail: Vec<Point2D>,
    last_update_ms: i64,
    missed: i32,
    densepose: DensePoseState,
}

struct FadedTrail {
    id: String,
    label: String,
    x: f64,
    y: f64,
    z: f64,
    layer: String,
    method: String,
    last_seen_ms: i64,
    trail: Vec<Point2D>,
    densepose: DensePoseState,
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
    walk_grid: HeatmapGrid,
    stop_grid: HeatmapGrid,
    rf_atten_grid: HeatmapGrid,
    inferred_walls: Vec<InferredWall>,
    llm_walls: Vec<InferredWall>,
    llm_walls_source: String,
    llm_last_refined_ms: i64,
    llm_last_status: String,
    walk_samples: usize,
    wall_extract_ticks: u64,
    next_wall_seq: u64,
    mesh_coverage_sig: u64,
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
    pub fn new(mut fp: Floorplan) -> Self {
        sanitize_floorplan(&mut fp);
        let mut inner = MapperInner {
            floorplan: fp,
            signals: HashMap::new(),
            mesh_nodes: Vec::new(),
            locked_mesh: HashMap::new(),
            next_mesh_slot: 0,
            auto_mesh: true,
            max_mesh_nodes: 0, // 0 = all detected Wi-Fi signals (up to MAX_TRACKED_SIGNALS)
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
            walk_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            stop_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            rf_atten_grid: HeatmapGrid::new(25, 20, 0.0, 1.0),
            inferred_walls: Vec::new(),
            llm_walls: Vec::new(),
            llm_walls_source: String::new(),
            llm_last_refined_ms: 0,
            llm_last_status: String::new(),
            walk_samples: 0,
            wall_extract_ticks: 0,
            next_wall_seq: 0,
            mesh_coverage_sig: 0,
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
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        sanitize_floorplan(&mut fp);
        fp.updated_at_ms = now_ms();
        inner.floorplan = fp;
        inner.locked_mesh.clear();
        inner.next_mesh_slot = 0;
        inner.init_grids();
        inner.rebuild_static_grids();
    }

    /// Updates motion/RF calibration fields in-place without wiping inferred walls or mesh locks.
    pub fn update_calibration(
        &self,
        motion_threshold: Option<f64>,
        path_loss_exponent: Option<f64>,
        trail_retention_min: Option<i32>,
    ) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut rebuild_static = false;
        if let Some(t) = motion_threshold {
            if t.is_finite() {
                inner.floorplan.calibration.motion_threshold = clamp(t, 0.03, 0.95);
            }
        }
        if let Some(pl) = path_loss_exponent {
            if pl.is_finite() {
                inner.floorplan.calibration.path_loss_exponent = clamp(pl, 1.2, 6.0);
                rebuild_static = true;
            }
        }
        if let Some(mins) = trail_retention_min {
            inner.floorplan.calibration.trail_retention_min =
                mins.clamp(MIN_TRAIL_RETENTION_MIN, MAX_TRAIL_RETENTION_MIN);
        }
        inner.floorplan.updated_at_ms = now_ms();
        if rebuild_static {
            inner.rebuild_static_grids();
        }
    }

    pub fn get_wall_inference_config(&self) -> WallInferenceConfig {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.floorplan.calibration.wall_inference.clone()
    }

    pub fn update_wall_inference_config(
        &self,
        mode: Option<&str>,
        browser_model: Option<&str>,
        local_endpoint: Option<&str>,
        local_model: Option<&str>,
        auto_refine_sec: Option<i32>,
    ) -> Result<WallInferenceStatus, String> {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut cfg = inner.floorplan.calibration.wall_inference.clone();

        if let Some(m) = mode {
            match m.trim() {
                "edge" | "browser_llm" | "local_llm" => cfg.mode = m.trim().to_string(),
                _ => return Err("wall inference mode must be edge, browser_llm, or local_llm".into()),
            }
        }
        if let Some(bm) = browser_model {
            let clean = crate::capture::sanitize_untrusted_text(bm, 128);
            if !clean.is_empty() {
                if !is_allowed_browser_llm_model(&clean) {
                    return Err("unsupported browser_model; choose a supported 3B/1.5B WebLLM model".into());
                }
                cfg.browser_model = clean;
            }
        }
        if let Some(le) = local_endpoint {
            let ep = crate::llm::parse_loopback_endpoint(le)?;
            cfg.local_endpoint = ep.display_base;
        }
        if let Some(lm) = local_model {
            cfg.local_model = crate::capture::sanitize_untrusted_text(lm, 128);
        }
        if let Some(sec) = auto_refine_sec {
            cfg.auto_refine_sec = if sec <= 0 { 0 } else { sec.clamp(15, 300) };
        }

        sanitize_wall_inference_config(&mut cfg);
        let prev_mode = inner.floorplan.calibration.wall_inference.mode.clone();
        if cfg.mode != prev_mode {
            if cfg.mode == "edge" || inner.llm_walls_source != cfg.mode {
                inner.llm_walls.clear();
                inner.llm_walls_source.clear();
                inner.llm_last_refined_ms = 0;
                inner.llm_last_status.clear();
            }
        }
        inner.floorplan.calibration.wall_inference = cfg;
        inner.floorplan.updated_at_ms = now_ms();
        Ok(inner.wall_inference_status())
    }

    pub fn clear_llm_walls(&self) -> WallInferenceStatus {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.llm_walls.clear();
        inner.llm_walls_source.clear();
        inner.llm_last_refined_ms = 0;
        inner.llm_last_status.clear();
        inner.wall_inference_status()
    }

    /// Builds a compact ASCII + JSON room occupancy snapshot and prompt for 3B-8B LLM wall refinement.
    pub fn build_wall_llm_context(&self) -> (Json, String, String) {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let cols = inner.walk_grid.cols;
        let rows = inner.walk_grid.rows;
        let width = inner.floorplan.width_m;
        let height = inner.floorplan.height_m;

        let mut walked_cells = 0usize;
        let mut ascii_rows: Vec<String> = Vec::with_capacity(rows);
        if cols > 0 && rows > 0 && inner.walk_grid.values.len() == cols * rows {
            for r in 0..rows {
                let mut line = String::with_capacity(cols);
                for c in 0..cols {
                    let idx = r * cols + c;
                    let w = inner.walk_grid.values[idx];
                    let s = inner.stop_grid.values[idx];
                    let a = inner.rf_atten_grid.values[idx];
                    if w >= 0.45 {
                        walked_cells += 1;
                        line.push('W');
                    } else if w >= 0.20 {
                        walked_cells += 1;
                        line.push('w');
                    } else if s >= 0.30 {
                        line.push('S');
                    } else if a >= 0.30 {
                        line.push('A');
                    } else {
                        line.push('.');
                    }
                }
                ascii_rows.push(line);
            }
        }

        let mut anchors_json = Vec::new();
        let mut you_obj = Json::obj();
        you_obj.insert("label".into(), Json::Str("Center (sensor)".into()));
        you_obj.insert("x".into(), Json::Num(round2(width * 0.5)));
        you_obj.insert("y".into(), Json::Num(round2(height * 0.5)));
        anchors_json.push(Json::Obj(you_obj));
        for n in inner.mesh_nodes.iter().filter(|n| n.layer == "room").take(10) {
            let mut ao = Json::obj();
            ao.insert("label".into(), Json::Str(n.ssid.clone()));
            ao.insert("x".into(), Json::Num(round2(n.x)));
            ao.insert("y".into(), Json::Num(round2(n.y)));
            ao.insert("rssi".into(), Json::Num(round1(n.rssi)));
            anchors_json.push(Json::Obj(ao));
        }

        let mut edge_json = Vec::new();
        for w in inner.inferred_walls.iter().take(16) {
            let mut wo = Json::obj();
            wo.insert("x1".into(), Json::Num(round2(w.x1)));
            wo.insert("y1".into(), Json::Num(round2(w.y1)));
            wo.insert("x2".into(), Json::Num(round2(w.x2)));
            wo.insert("y2".into(), Json::Num(round2(w.y2)));
            wo.insert("kind".into(), Json::Str(w.kind.clone()));
            wo.insert("confidence".into(), Json::Num(round2(w.confidence)));
            edge_json.push(Json::Obj(wo));
        }

        let system_prompt = concat!(
            "You refine indoor room walls from Wi-Fi movement and RF attenuation maps. ",
            "Return ONLY valid JSON with no prose or markdown fences: ",
            "{\"walls\":[{\"x1\":0.0,\"y1\":0.0,\"x2\":4.0,\"y2\":0.0,\"kind\":\"boundary|partition|attenuation\",\"material\":\"drywall|wood|glass|concrete\",\"confidence\":0.8}]}. ",
            "Rules: 1) Coordinates are in meters within [0,width_m]x[0,height_m]. ",
            "2) Snap walls cleanly to horizontal or vertical (Manhattan) lines where possible and merge fragmented collinear walls. ",
            "3) NEVER draw a wall through heavily walked cells ('W'); leave doorway gaps where walking crosses a wall. ",
            "4) Return an empty walls array if there is insufficient walking evidence."
        )
        .to_string();

        let grid_block = ascii_rows.join("\n");
        let edge_compact = Json::Arr(edge_json.clone()).to_json_string();
        let user_prompt = format!(
            "Room: {width:.1}m x {height:.1}m (grid {cols}x{rows}, walked_cells={walked_cells}, samples={}).\n\
             Legend: W=walked floor, w=light walk, S=stop/turn barrier, A=RF attenuation, .=unknown.\n\
             Grid (row 0 = y:0m, last row = y:{height:.1}m; col 0 = x:0m, last col = x:{width:.1}m):\n\
             {grid_block}\n\
             Current edge-detected walls: {edge_compact}\n\
             Output ONLY the refined JSON object {{\"walls\":[...]}}.",
            inner.walk_samples
        );

        let mut ctx = Json::obj();
        ctx.insert("width_m".into(), Json::Num(width));
        ctx.insert("height_m".into(), Json::Num(height));
        ctx.insert("cols".into(), Json::Num(cols as f64));
        ctx.insert("rows".into(), Json::Num(rows as f64));
        ctx.insert("walked_cells".into(), Json::Num(walked_cells as f64));
        ctx.insert("walk_samples".into(), Json::Num(inner.walk_samples as f64));
        ctx.insert(
            "ascii_grid".into(),
            Json::Arr(ascii_rows.into_iter().map(Json::Str).collect()),
        );
        ctx.insert("anchors".into(), Json::Arr(anchors_json));
        ctx.insert("edge_walls".into(), Json::Arr(edge_json));
        ctx.insert("system_prompt".into(), Json::Str(system_prompt.clone()));
        ctx.insert("user_prompt".into(), Json::Str(user_prompt.clone()));
        (Json::Obj(ctx), system_prompt, user_prompt)
    }

    /// Validates LLM-proposed walls against deterministic bounds and walked-space anti-hallucination guardrails.
    pub fn apply_llm_refined_walls(
        &self,
        source: &str,
        proposed: &[ProposedWall],
        model_label: &str,
    ) -> (Vec<InferredWall>, usize, WallInferenceStatus) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let clean_source = match source {
            "browser_llm" => "browser_llm".to_string(),
            _ => "local_llm".to_string(),
        };
        let width = inner.floorplan.width_m;
        let height = inner.floorplan.height_m;
        let cols = inner.walk_grid.cols;
        let rows = inner.walk_grid.rows;
        let max_len = width.max(height) + 0.5;

        let mut accepted: Vec<InferredWall> = Vec::new();
        let mut rejected = 0usize;

        for pw in proposed.iter().take(64) {
            if !pw.x1.is_finite() || !pw.y1.is_finite() || !pw.x2.is_finite() || !pw.y2.is_finite()
            {
                rejected += 1;
                continue;
            }
            let x1 = round2(clamp(pw.x1, 0.0, width));
            let y1 = round2(clamp(pw.y1, 0.0, height));
            let x2 = round2(clamp(pw.x2, 0.0, width));
            let y2 = round2(clamp(pw.y2, 0.0, height));
            let seg_len = dist(x1, y1, x2, y2);
            if seg_len < 0.60 || seg_len > max_len {
                rejected += 1;
                continue;
            }

            // Anti-hallucination guardrail: reject segments slicing straight through walked space or doorways.
            if cols > 0 && rows > 0 && inner.walk_grid.values.len() == cols * rows {
                let cell_w = width / cols as f64;
                let cell_h = height / rows as f64;
                let samples = ((seg_len * 0.90) / 0.25).ceil().max(6.0) as usize;
                let mut walked_hits = 0usize;
                let mut consec_walked = 0usize;
                let mut max_consec_walked = 0usize;
                for s in 0..=samples {
                    let t = 0.05 + 0.90 * (s as f64 / samples as f64);
                    let px = x1 + (x2 - x1) * t;
                    let py = y1 + (y2 - y1) * t;
                    let c = ((px / cell_w).floor() as isize).clamp(0, cols as isize - 1) as usize;
                    let r = ((py / cell_h).floor() as isize).clamp(0, rows as isize - 1) as usize;
                    let wv = inner.walk_grid.values[r * cols + c];
                    if wv >= 0.45 {
                        walked_hits += 1;
                    }
                    if wv >= 0.35 {
                        consec_walked += 1;
                        if consec_walked > max_consec_walked {
                            max_consec_walked = consec_walked;
                        }
                    } else {
                        consec_walked = 0;
                    }
                }
                if walked_hits as f64 / (samples + 1) as f64 >= 0.35 || max_consec_walked >= 3 {
                    rejected += 1;
                    continue;
                }
            }

            let kind_norm = pw.kind.trim().to_ascii_lowercase();
            let kind = match kind_norm.as_str() {
                "boundary" | "partition" | "attenuation" => kind_norm,
                _ => "partition".to_string(),
            };
            let material = sanitize_wall_material(&pw.material);
            let conf = if pw.confidence.is_finite() && pw.confidence > 0.0 {
                round2(clamp(pw.confidence, 0.25, 0.98))
            } else {
                0.78
            };

            let candidate = InferredWall {
                id: format!("llm-{}-{}", clean_source, accepted.len() + 1),
                x1,
                y1,
                x2,
                y2,
                confidence: conf,
                kind,
                samples: inner.walk_samples.max(1),
                source: clean_source.clone(),
                material,
            };

            // Deduplicate near-identical overlapping segments.
            if wall_overlaps_any(&candidate, &accepted, 0.45) {
                rejected += 1;
                continue;
            }
            accepted.push(candidate);
            if accepted.len() >= 24 {
                break;
            }
        }

        let now = now_ms();
        let clean_model = crate::capture::sanitize_untrusted_text(model_label, 64);
        let label = if clean_source == "browser_llm" {
            "Browser 3B LLM"
        } else {
            "Local LLM"
        };
        inner.llm_walls = accepted.clone();
        inner.llm_walls_source = clean_source;
        inner.llm_last_refined_ms = now;
        inner.llm_last_status = if accepted.is_empty() {
            if rejected > 0 {
                format!("{label}: rejected {rejected} invalid wall(s), keeping edge fallback")
            } else {
                format!("{label}: returned 0 walls, keeping edge fallback")
            }
        } else if clean_model.is_empty() {
            format!("{label}: {} walls ({rejected} filtered)", accepted.len())
        } else {
            format!("{label} ({clean_model}): {} walls ({rejected} filtered)", accepted.len())
        };
        let status_copy = inner.llm_last_status.clone();
        inner.push_event("info", "Wall AI", &status_copy, 0.0);

        let status = inner.wall_inference_status();
        (accepted, rejected, status)
    }

    pub fn get_floorplan(&self) -> Floorplan {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .floorplan
            .clone()
    }

    pub fn reset_signals(&self) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.signals.clear();
        inner.mesh_nodes.clear();
        inner.locked_mesh.clear();
        inner.next_mesh_slot = 0;
        inner.targets.clear();
        inner.faded_trails.clear();
        inner.next_target_seq = 0;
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
        inner.mesh_coverage_sig = 0;
        inner.clear_wall_inference();
    }

    pub fn update_mesh_config(
        &self,
        auto_mesh: Option<bool>,
        max_nodes: Option<usize>,
        base_ssid: Option<&str>,
        override_bssid: Option<&str>,
        override_layer: Option<&str>,
    ) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(am) = auto_mesh {
            inner.auto_mesh = am;
        }
        if let Some(mx) = max_nodes {
            inner.max_mesh_nodes = if mx == 0 {
                0
            } else {
                mx.clamp(1, MAX_TRACKED_SIGNALS)
            };
        }
        if let Some(bs) = base_ssid {
            inner.mesh_base_ssid = crate::capture::sanitize_untrusted_text(bs, 64);
        }
        if let (Some(bssid), Some(layer)) = (override_bssid, override_layer) {
            let key = crate::capture::sanitize_untrusted_text(bssid, 64).to_lowercase();
            if !key.is_empty() {
                match layer {
                    "above" | "room" | "below" => {
                        if inner.mesh_layer_overrides.len() < MAX_MESH_OVERRIDES
                            || inner.mesh_layer_overrides.contains_key(&key)
                        {
                            inner.mesh_layer_overrides.insert(key.clone(), layer.to_string());
                        }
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
        }
        // Trim excess locked satellites if user lowered max_mesh_nodes.
        let effective_max = if inner.max_mesh_nodes == 0 {
            MAX_TRACKED_SIGNALS
        } else {
            inner.max_mesh_nodes
        };
        while inner.locked_mesh.len() > effective_max {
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
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let dur = if duration_ms <= 0 { 3000 } else { duration_ms };
        inner.calibrating = true;
        inner.cal_start_ms = now;
        inner.cal_end_ms = now + dur;
        inner.cal_sums.clear();
        inner.cal_counts.clear();
        inner.cal_csi_sums.clear();
        inner.cal_csi_counts.clear();
        inner.clear_wall_inference();
        inner.push_event("info", "System", "Baseline calibration started (keep rooms still)", 0.0);
    }

    pub fn capture_fingerprint(&self, x: f64, y: f64, label: &str) -> Result<Fingerprint, String> {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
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
        let mut avg_entries: Vec<(String, f64)> = sums
            .iter()
            .map(|(bssid, s)| (bssid.clone(), round1(s / counts[bssid] as f64)))
            .collect();
        avg_entries.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        avg_entries.truncate(MAX_FINGERPRINT_SIGNALS);
        let mut signals = BTreeMap::new();
        let mut total = 0.0;
        for (bssid, avg) in avg_entries {
            signals.insert(bssid, avg);
            total += avg;
        }
        let cx = clamp(x, 0.0, inner.floorplan.width_m);
        let cy = clamp(y, 0.0, inner.floorplan.height_m);
        let fp = Fingerprint {
            id: format!("fp-{}", now_ms()),
            label: crate::capture::sanitize_untrusted_text(label, 64),
            x: round2(cx),
            y: round2(cy),
            mean_rssi: round1(total / signals.len() as f64),
            sample_size: signals.len(),
            signals,
            recorded_at_ms: now,
        };
        if inner.floorplan.fingerprints.len() >= MAX_FLOORPLAN_FINGERPRINTS {
            inner.floorplan.fingerprints.remove(0);
        }
        inner.floorplan.fingerprints.push(fp.clone());
        inner.floorplan.updated_at_ms = now;
        inner.rebuild_static_grids();
        inner.refine_locked_mesh_from_fingerprints();
        let room_name = find_room(cx, cy, &inner.floorplan.rooms)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "Floorplan".into());
        inner.push_event(
            "info",
            &room_name,
            &format!(
                "Recorded RF survey point at ({:.1}m, {:.1}m): {:.1} dBm across {} APs",
                cx, cy, fp.mean_rssi, fp.sample_size
            ),
            0.0,
        );
        Ok(fp)
    }

    pub fn capture_simulated_fingerprint_at(&self, x: f64, y: f64, label: &str) -> Fingerprint {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let cx = clamp(x, 0.0, inner.floorplan.width_m);
        let cy = clamp(y, 0.0, inner.floorplan.height_m);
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
            let d = dist(a.x, a.y, cx, cy);
            let wall_loss = wall_attenuation_along_ray(a.x, a.y, cx, cy, &inner.floorplan.walls);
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
            label: crate::capture::sanitize_untrusted_text(label, 64),
            x: round2(cx),
            y: round2(cy),
            mean_rssi,
            sample_size: signals.len(),
            signals,
            recorded_at_ms: now,
        };
        if inner.floorplan.fingerprints.len() >= MAX_FLOORPLAN_FINGERPRINTS {
            inner.floorplan.fingerprints.remove(0);
        }
        inner.floorplan.fingerprints.push(fp.clone());
        inner.floorplan.updated_at_ms = now;
        inner.rebuild_static_grids();
        inner.refine_locked_mesh_from_fingerprints();
        let room_name = find_room(cx, cy, &inner.floorplan.rooms)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "Floorplan".into());
        inner.push_event(
            "info",
            &room_name,
            &format!("Surveyed ({:.1}m, {:.1}m): mean {:.1} dBm", cx, cy, mean_rssi),
            0.0,
        );
        fp
    }

    pub fn clear_fingerprints(&self, id: &str) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if id.is_empty() {
            inner.floorplan.fingerprints.clear();
        } else {
            inner.floorplan.fingerprints.retain(|fp| fp.id != id);
        }
        inner.floorplan.updated_at_ms = now_ms();
        inner.rebuild_static_grids();
    }

    pub fn process_frame(&self, frame: SignalFrame) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let wall_now = now_ms();
        let mut now = if frame.timestamp_ms > 0 {
            frame.timestamp_ms
        } else {
            wall_now
        };
        if frame.source_mode == crate::model::SourceMode::UdpCsi && now > wall_now + 60_000 {
            now = wall_now;
        }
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
        if inner.frame_timestamps_ms.len() > 2048 {
            let drop_n = inner.frame_timestamps_ms.len() - 2048;
            inner.frame_timestamps_ms.drain(0..drop_n);
        }

        if inner.calibrating && now >= inner.cal_end_ms {
            let cal_sums = std::mem::take(&mut inner.cal_sums);
            let cal_counts = std::mem::take(&mut inner.cal_counts);
            let cal_csi_sums = std::mem::take(&mut inner.cal_csi_sums);
            let cal_csi_counts = std::mem::take(&mut inner.cal_csi_counts);

            for (key, sum) in cal_sums {
                if let (Some(st), Some(&cnt)) = (inner.signals.get_mut(&key), cal_counts.get(&key)) {
                    if cnt > 0 {
                        let mean = sum / cnt as f64;
                        st.baseline_rssi = mean;
                        st.filtered_rssi = mean;
                        st.kf.x = mean;
                        st.kf.initialized = true;
                        st.delta_db = 0.0;
                        st.motion_score = 0.0;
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
        let motion_thresh = inner.floorplan.calibration.motion_threshold.max(0.03);
        let is_macos_wifi = frame.source_mode == crate::model::SourceMode::MacOSWifi;
        let baseline_freeze = if is_macos_wifi {
            clamp(motion_thresh * 0.50, 0.04, 0.12)
        } else {
            (motion_thresh * 0.60).min(0.16)
        };
        let calibrating = inner.calibrating;
        let mut best_csi_energy = 0.0;
        let mut best_csi_spectrum: Vec<f64> = Vec::new();
        let mut seen_in_frame: HashSet<String> = HashSet::with_capacity(frame.samples.len());
        if inner.signals.len() >= MAX_TRACKED_SIGNALS {
            inner
                .signals
                .retain(|_, v| now.saturating_sub(v.last_seen_ms) <= SIGNAL_EVICT_AGE_MS);
        }

        for sm in &frame.samples {
            if !sm.rssi.is_finite() || sm.rssi < -120.0 || sm.rssi > 0.0 {
                continue;
            }
            let cleaned_node = crate::capture::sanitize_untrusted_text(&sm.source_node, 64);
            let node = if cleaned_node.is_empty() {
                "local".to_string()
            } else {
                cleaned_node
            };
            let bssid = crate::capture::sanitize_untrusted_text(&sm.bssid, 64).to_lowercase();
            if bssid.is_empty() {
                continue;
            }
            let key = format!("{node}|{bssid}");
            seen_in_frame.insert(key.clone());

            if !inner.signals.contains_key(&key) && inner.signals.len() >= MAX_TRACKED_SIGNALS {
                // Protect trusted local capture signals from eviction by untrusted non-local UDP/HTTP frames.
                let oldest_ext = inner
                    .signals
                    .iter()
                    .filter(|(_, v)| v.source_node != "local")
                    .min_by_key(|(_, v)| v.last_seen_ms)
                    .map(|(k, _)| k.clone());
                if let Some(evict_key) = oldest_ext {
                    inner.signals.remove(&evict_key);
                } else if node == "local" {
                    if let Some(oldest_key) = inner
                        .signals
                        .iter()
                        .min_by_key(|(_, v)| v.last_seen_ms)
                        .map(|(k, _)| k.clone())
                    {
                        inner.signals.remove(&oldest_key);
                    }
                } else {
                    continue;
                }
            }

            let st = inner.signals.entry(key.clone()).or_insert_with(|| SignalTracker {
                key: key.clone(),
                source_node: node,
                bssid,
                ssid: String::new(),
                channel: 0,
                freq_mhz: 0,
                wifi_gen: String::new(),
                // CoreWLAN rssiValue on Apple Silicon (M1/M2/M3/M4) is already firmware-averaged
                // and 1 dB integer-quantized; use responsive Q/R so 1-2 dB human shifts are preserved.
                kf: if is_macos_wifi {
                    Kalman1D::new(0.45, 0.35)
                } else {
                    Kalman1D::new(0.22, 1.1)
                },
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

            let clean_ssid = crate::capture::sanitize_untrusted_text(&sm.ssid, 64);
            if !clean_ssid.is_empty() {
                st.ssid = clean_ssid;
            }
            if sm.channel > 0 {
                st.channel = sm.channel;
            }
            if sm.freq_mhz > 0 {
                st.freq_mhz = sm.freq_mhz;
            }
            let clean_gen = crate::capture::normalize_wifi_gen(&sm.wifi_gen);
            if !clean_gen.is_empty() {
                st.wifi_gen = clean_gen;
            }
            let prev_raw_rssi = if st.window.is_empty() {
                sm.rssi
            } else {
                st.raw_rssi
            };
            st.raw_rssi = sm.rssi;
            st.filtered_rssi = st.kf.update(sm.rssi);
            st.last_seen_ms = now;

            st.window.push(sm.rssi);
            if st.window.len() > 18 {
                st.window.remove(0);
            }
            st.std_dev = compute_std_dev(&st.window);

            const MAX_CSI_AMPLITUDE: f64 = 1_000_000.0;
            let clean_csi: Vec<f64> = sm
                .csi
                .iter()
                .take(512)
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= MAX_CSI_AMPLITUDE)
                .collect();
            if !clean_csi.is_empty() {
                if st.baseline_csi.len() != clean_csi.len() {
                    st.baseline_csi = clean_csi.clone();
                }
                let mut sq_diff = 0.0;
                let mut base_sq = 0.0;
                let mut frame_diff = 0.0;
                for (i, &amp) in clean_csi.iter().enumerate() {
                    let d = amp - st.baseline_csi[i];
                    sq_diff += d * d;
                    base_sq += st.baseline_csi[i] * st.baseline_csi[i] + 1.0;
                    if st.last_csi.len() == clean_csi.len() {
                        let fd = amp - st.last_csi[i];
                        frame_diff += fd * fd;
                    }
                }
                let rel_dev = if sq_diff.is_finite() && base_sq > 0.0 && base_sq.is_finite() {
                    (sq_diff / base_sq).sqrt()
                } else {
                    0.0
                };
                let rel_step = if frame_diff.is_finite() && base_sq > 0.0 && base_sq.is_finite() {
                    (frame_diff / base_sq).sqrt()
                } else {
                    0.0
                };
                let csi_e = clamp(
                    (rel_dev - 0.025).max(0.0) * 2.1 + (rel_step - 0.02).max(0.0) * 1.8,
                    0.0,
                    1.0,
                );
                st.last_csi = clean_csi.clone();
                st.csi_energy = 0.55 * st.csi_energy + 0.45 * csi_e;

                if st.csi_energy >= best_csi_energy {
                    best_csi_energy = st.csi_energy;
                    best_csi_spectrum = clean_csi.clone();
                }
            } else {
                st.csi_energy *= 0.85;
            }

            st.delta_db = (st.filtered_rssi - st.baseline_rssi).abs();
            let raw_motion = if clean_csi.is_empty() && st.csi_energy < 0.01 {
                if is_macos_wifi {
                    // MacOS CoreWLAN (Apple Silicon M1/M2/M3/M4 & Intel) reports firmware-smoothed
                    // 1 dBm integer RSSI where walking often produces 1-3 dB shifts instead of
                    // 4-6 dB raw packet swings. Reject +/-1 dB idle quantization toggle
                    // (delta <= 0.48, std_dev <= 0.50, span <= 1.0) while amplifying real 1-3 dB motion.
                    let recent_start = st.window.len().saturating_sub(8);
                    let mut r_min = f64::INFINITY;
                    let mut r_max = f64::NEG_INFINITY;
                    for &v in &st.window[recent_start..] {
                        if v < r_min {
                            r_min = v;
                        }
                        if v > r_max {
                            r_max = v;
                        }
                    }
                    let recent_span = if r_max >= r_min { r_max - r_min } else { 0.0 };
                    let last_step = if st.window.len() >= 2 {
                        (sm.rssi - prev_raw_rssi).abs()
                    } else {
                        0.0
                    };
                    let (delta_term, var_term, span_term, step_term) =
                        if is_24ghz_band(st.freq_mhz, st.channel) {
                            (
                                clamp((st.delta_db - 0.45) / 1.25, 0.0, 1.0),
                                clamp((st.std_dev - 0.48) / 0.72, 0.0, 1.0),
                                clamp((recent_span - 1.0) / 1.6, 0.0, 1.0),
                                clamp((last_step - 1.0) / 1.5, 0.0, 1.0),
                            )
                        } else {
                            (
                                clamp((st.delta_db - 0.48) / 1.45, 0.0, 1.0),
                                clamp((st.std_dev - 0.50) / 0.80, 0.0, 1.0),
                                clamp((recent_span - 1.0) / 1.8, 0.0, 1.0),
                                clamp((last_step - 1.0) / 1.8, 0.0, 1.0),
                            )
                        };
                    clamp(
                        delta_term * 0.58 + var_term * 0.24 + span_term * 0.28 + step_term * 0.20,
                        0.0,
                        1.0,
                    )
                } else {
                    // RSSI-only capture (Linux iw/proc): band-aware scaling.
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
                }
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

            // Update calm baselines AFTER computing current frame's motion_score.
            // On macOS CoreWLAN, prevent baseline adaptation from erasing 1-2 dB human shifts
            // or constructive multipath walking spikes; only adapt when calm or long-term stationary.
            let upward_ok = if is_macos_wifi {
                st.filtered_rssi > st.baseline_rssi + 0.6 && st.window.len() >= 12 && st.std_dev < 0.28
            } else {
                st.filtered_rssi > st.baseline_rssi + 0.6 && st.std_dev < 1.3
            };
            let calm_adapt_ok = if is_macos_wifi {
                st.motion_score < baseline_freeze && st.delta_db < 0.75 && st.std_dev < 0.60
            } else {
                st.motion_score < baseline_freeze && st.std_dev < 0.9
            };
            if !calibrating {
                if upward_ok {
                    st.baseline_rssi = 0.94 * st.baseline_rssi + 0.06 * st.filtered_rssi;
                } else if calm_adapt_ok {
                    st.baseline_rssi = (1.0 - alpha) * st.baseline_rssi + alpha * st.filtered_rssi;
                } else if st.window.len() >= 16 && st.std_dev < 0.15 {
                    let slow = alpha * 0.5;
                    st.baseline_rssi = (1.0 - slow) * st.baseline_rssi + slow * st.filtered_rssi;
                }
                if !clean_csi.is_empty()
                    && st.motion_score < baseline_freeze
                    && st.baseline_csi.len() == clean_csi.len()
                {
                    for (i, &amp) in clean_csi.iter().enumerate() {
                        st.baseline_csi[i] = (1.0 - alpha) * st.baseline_csi[i] + alpha * amp;
                    }
                }
            }

            if calibrating
                && (inner.cal_sums.contains_key(&key)
                    || inner.cal_sums.len() < MAX_TRACKED_SIGNALS)
            {
                *inner.cal_sums.entry(key.clone()).or_insert(0.0) += sm.rssi;
                *inner.cal_counts.entry(key.clone()).or_insert(0) += 1;
                if !clean_csi.is_empty()
                    && (inner.cal_csi_sums.contains_key(&key)
                        || inner.cal_csi_sums.len() < MAX_TRACKED_SIGNALS)
                {
                    let mut reset_cnt = false;
                    {
                        let entry = inner
                            .cal_csi_sums
                            .entry(key.clone())
                            .or_insert_with(|| vec![0.0; clean_csi.len()]);
                        if entry.len() != clean_csi.len() {
                            *entry = vec![0.0; clean_csi.len()];
                            reset_cnt = true;
                        }
                        for (i, &amp) in clean_csi.iter().enumerate() {
                            entry[i] += amp;
                        }
                    }
                    if reset_cnt {
                        inner.cal_csi_counts.insert(key, 1);
                    } else {
                        *inner.cal_csi_counts.entry(key).or_insert(0) += 1;
                    }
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
        inner.update_wall_inference(dt, &links, global_motion);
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
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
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

        let trail_retention_min = inner.trail_retention_min();
        let trail_cutoff = now - inner.trail_retention_ms();
        let mut targets: Vec<TrackedTarget> = inner
            .targets
            .iter()
            .map(|tg| {
                let (room_id, room_name) = find_room(tg.tracker.x, tg.tracker.y, &inner.floorplan.rooms)
                    .map(|r| (r.id.clone(), r.name.clone()))
                    .unwrap_or_default();
                let tlayer = normalize_target_layer(&tg.layer).to_string();
                let tz = if tg.z.is_finite() {
                    tg.z
                } else {
                    target_z_for_layer(&tlayer)
                };
                let visible_trail: Vec<Point2D> = tg
                    .trail
                    .iter()
                    .copied()
                    .filter(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff)
                    .collect();
                let speed_mps = round2(tg.tracker.vx.hypot(tg.tracker.vy));
                let dp_profile = Some(tg.densepose.to_profile(true, speed_mps));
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
                    speed_mps,
                    confidence: round2(tg.confidence),
                    room_id,
                    room_name,
                    method: tg.method.clone(),
                    trail: visible_trail,
                    densepose: dp_profile,
                }
            })
            .collect();

        // Include archived visible trails (active: false) within the configured trail timeframe.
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
            let dp_profile = Some(ft.densepose.to_profile(false, 0.0));
                let ft_layer = normalize_target_layer(&ft.layer).to_string();
                let ft_z = if ft.z.is_finite() {
                    ft.z
                } else {
                    target_z_for_layer(&ft_layer)
                };
                targets.push(TrackedTarget {
                    id: ft.id.clone(),
                    label: ft.label.clone(),
                    active: false,
                    x: ft.x,
                    y: ft.y,
                    z: ft_z,
                    layer: ft_layer,
                    vx: 0.0,
                    vy: 0.0,
                    speed_mps: 0.0,
                    confidence: 0.0,
                    room_id: String::new(),
                    room_name: String::new(),
                    method: ft.method.clone(),
                    trail: valid_pts,
                    densepose: dp_profile,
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
        let wall_status = inner.wall_inference_status();
        let active_walls = if wall_status.active_source != "edge" && !inner.llm_walls.is_empty() {
            inner.llm_walls.clone()
        } else {
            inner.inferred_walls.clone()
        };

        TelemetrySnapshot {
            timestamp_ms: now,
            capture: cap_status,
            simulator: sim_state,
            motion_index: round3(global_motion),
            motion_state,
            auto_mesh: inner.auto_mesh,
            max_mesh_nodes: inner.max_mesh_nodes,
            trail_retention_min,
            wall_inference: wall_status,
            signals,
            mesh_nodes: inner.mesh_nodes.clone(),
            layers,
            links,
            targets,
            rooms,
            inferred_walls: active_walls,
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
        self.walk_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.stop_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.rf_atten_grid = HeatmapGrid::new(cols, rows, 0.0, 1.0);
        self.clear_wall_inference();
    }

    fn rebuild_static_grids(&mut self) {
        self.mesh_coverage_sig = 0;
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
                    let steps = ((d / 0.3).max(6.0) as usize).min(64);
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
            if now_ms - st.last_seen_ms > 45_000 || st.filtered_rssi < -98.0 {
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

        // 3. When auto_mesh is ON, fill open satellite slots (0 = all detected Wi-Fi signals).
        // When auto_mesh is OFF, skip satellites so only the primary Router is located.
        let effective_max = if self.max_mesh_nodes == 0 {
            MAX_TRACKED_SIGNALS
        } else {
            self.max_mesh_nodes
        };
        if self.auto_mesh && self.locked_mesh.len() < effective_max {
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
                if self.locked_mesh.len() >= effective_max {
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

            let node_conf = if ap_anchors.contains_key(&cur_lk.bssid) {
                0.95
            } else if self.estimate_ap_from_fingerprints(&cur_lk.bssid).is_some() {
                0.78
            } else if cur_lk.is_primary {
                0.28
            } else {
                0.22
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
                confidence: node_conf,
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

    fn compute_mesh_coverage_sig(&self) -> u64 {
        let mut h: u64 = 14695981039346656037;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(1099511628211);
        };
        mix(self.coverage_grid.cols as u64);
        mix(self.coverage_grid.rows as u64);
        mix(self.floorplan.width_m.to_bits());
        mix(self.floorplan.height_m.to_bits());
        mix(self.floorplan.calibration.path_loss_exponent.to_bits());
        mix(self.floorplan.calibration.default_tx_power_1m.to_bits());
        mix(self.floorplan.walls.len() as u64);
        for w in &self.floorplan.walls {
            mix(w.x1.to_bits());
            mix(w.y1.to_bits());
            mix(w.x2.to_bits());
            mix(w.y2.to_bits());
            mix(w.attenuation_db.to_bits());
        }
        mix(self.mesh_nodes.len() as u64);
        for mn in &self.mesh_nodes {
            mix(mn.x.to_bits());
            mix(mn.y.to_bits());
            mix(mn.z.to_bits());
            mix(stable_hash(&mn.layer));
            mix(stable_hash(&mn.band));
        }
        if h == 0 { 1 } else { h }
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

        // Refresh room coverage grid dynamically ONLY when no manual APs/fingerprints exist
        // AND mesh node positions or wall geometry changed (avoids per-frame wall raycast CPU DoS).
        let has_manual_aps = self.floorplan.anchors.iter().any(|a| a.role != "sensor");
        let fps_empty = self.floorplan.fingerprints.is_empty();
        let want_room_cov = !has_manual_aps && fps_empty && !self.mesh_nodes.is_empty();
        let next_cov_sig = if want_room_cov {
            self.compute_mesh_coverage_sig()
        } else {
            0
        };
        let recompute_room_cov = want_room_cov && next_cov_sig != self.mesh_coverage_sig;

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

                    match mn.layer.as_str() {
                        "above" => {
                            above_val = above_val.max(energy);
                            if recompute_room_cov {
                                let mn_tx = match mn.band.as_str() {
                                    "2.4GHz" => default_tx + 5.0,
                                    "6GHz" => default_tx - 2.0,
                                    _ => default_tx,
                                };
                                let d3 = d2.hypot((mn.z - 1.2).abs());
                                let bleed = predict_rssi(mn_tx, path_loss, d3, 11.0);
                                room_best_dbm = room_best_dbm.max(bleed);
                            }
                        }
                        "below" => {
                            below_val = below_val.max(energy);
                            if recompute_room_cov {
                                let mn_tx = match mn.band.as_str() {
                                    "2.4GHz" => default_tx + 5.0,
                                    "6GHz" => default_tx - 2.0,
                                    _ => default_tx,
                                };
                                let d3 = d2.hypot((mn.z - 1.2).abs());
                                let bleed = predict_rssi(mn_tx, path_loss, d3, 12.0);
                                room_best_dbm = room_best_dbm.max(bleed);
                            }
                        }
                        _ => {
                            // In-room APs create strong room signal + faint vertical floor/ceiling bleed.
                            above_val = above_val.max(energy * 0.24);
                            below_val = below_val.max(energy * 0.22);
                            if recompute_room_cov {
                                let mn_tx = match mn.band.as_str() {
                                    "2.4GHz" => default_tx + 5.0,
                                    "6GHz" => default_tx - 2.0,
                                    _ => default_tx,
                                };
                                let w_loss =
                                    wall_attenuation_along_ray(mn.x, mn.y, cx, cy, &self.floorplan.walls);
                                let rssi = predict_rssi(mn_tx, path_loss, d2, w_loss);
                                room_best_dbm = room_best_dbm.max(rssi);
                            }
                        }
                    }
                }

                // Also project live room motion subtly onto upper/lower strata (vertical Fresnel coupling).
                let rm_mot = self.motion_grid.values[idx];
                above_val = clamp(above_val.max(rm_mot * 0.28), 0.0, 1.0);
                below_val = clamp(below_val.max(rm_mot * 0.25), 0.0, 1.0);

                self.above_grid.values[idx] = round3(0.55 * self.above_grid.values[idx] + 0.45 * above_val);
                self.below_grid.values[idx] = round3(0.55 * self.below_grid.values[idx] + 0.45 * below_val);

                if recompute_room_cov {
                    self.coverage_grid.values[idx] = round1(room_best_dbm);
                }
            }
        }
        if recompute_room_cov {
            self.mesh_coverage_sig = next_cov_sig;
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

    fn is_same_floor_sensing_link(&self, lk: &LinkState) -> bool {
        if lk.kind == "backhaul" {
            return false;
        }
        let Some(bssid) = lk.key.strip_prefix("mesh-sense|") else {
            return true;
        };
        if lk.z1 >= -0.5 && lk.z1 <= 3.2 {
            return true;
        }
        if !self.mesh_layer_overrides.contains_key(bssid) {
            if let Some(st) = self.find_signal_for_link(&lk.key) {
                if !st.last_csi.is_empty() {
                    return true;
                }
            }
        }
        false
    }

    fn update_motion_grid(&mut self, links: &[LinkState], global_motion: f64) {
        let cols = self.motion_grid.cols;
        let rows = self.motion_grid.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        let cell_w = self.floorplan.width_m / cols as f64;
        let cell_h = self.floorplan.height_m / rows as f64;
        let thresh = self.floorplan.calibration.motion_threshold.max(0.03);
        let host_fallback_gate = clamp(thresh * 0.30, 0.015, 0.06);
        let single_link_gate = clamp(thresh * 0.55, 0.02, 0.14);
        let multi_link_gate = clamp(thresh * 0.35, 0.015, 0.08);
        let strong_hit_gate = clamp(thresh * 0.70, 0.03, 0.18);
        let grid_floor = clamp(thresh * 0.12, 0.005, 0.025);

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
                    let val = if global_motion >= host_fallback_gate && d < 3.6 {
                        clamp(global_motion * (-(d * d) / 4.2).exp(), 0.0, 1.0)
                    } else {
                        0.0
                    };
                    let mut blended = 0.48 * self.motion_grid.values[idx] + 0.52 * val;
                    if blended < grid_floor {
                        blended = 0.0;
                    }
                    self.motion_grid.values[idx] = round3(blended);
                }
            }
            return;
        }

        // Restrict the 2D room motion_grid to same-floor ("room") sensing links so upper/lower floor
        // mesh AP perturbations stay on their own strata and never pull same-floor people across floors.
        let room_links: Vec<&LinkState> = links
            .iter()
            .filter(|lk| self.is_same_floor_sensing_link(lk))
            .collect();
        if room_links.is_empty() {
            for idx in 0..self.motion_grid.values.len() {
                let mut blended = 0.48 * self.motion_grid.values[idx];
                if blended < grid_floor {
                    blended = 0.0;
                }
                self.motion_grid.values[idx] = round3(blended);
            }
            return;
        }

        // Distinguish single-receiver star topologies (1 laptop/Mac with 1..7 radial Mesh/Router
        // links meeting at Center) from multi-receiver RTI meshes (2+ spatially separated sensors).
        let mut rx_coords: Vec<(f64, f64)> = Vec::new();
        for &lk in &room_links {
            if !rx_coords.iter().any(|&(rx, ry)| dist(rx, ry, lk.x2, lk.y2) <= 0.35) {
                rx_coords.push((lk.x2, lk.y2));
            }
        }
        let is_single_rx_star = rx_coords.len() <= 1;

        let mut disturbed_sensing: Vec<&LinkState> = Vec::new();
        for &lk in &room_links {
            if lk.motion_score >= single_link_gate {
                disturbed_sensing.push(lk);
            }
        }

        if is_single_rx_star {
            // On a single-receiver star topology, all radial beams meet at Center; dividing by all
            // calm beams would crush 1-2 active links by 3x-5x. Project each active beam along its
            // Fresnel corridor and take the peak without hub dilution.
            let active_beams: Vec<(&LinkState, f64, f64, f64, f64)> = room_links
                .iter()
                .copied()
                .filter(|lk| lk.motion_score >= multi_link_gate)
                .map(|lk| {
                    let dx = lk.x2 - lk.x1;
                    let dy = lk.y2 - lk.y1;
                    let len_sq = dx * dx + dy * dy;
                    let signed_delta = self
                        .find_signal_for_link(&lk.key)
                        .map(|st| st.filtered_rssi - st.baseline_rssi)
                        .unwrap_or(0.0);
                    let t_focus = clamp(0.5 + signed_delta * 0.04, 0.24, 0.76);
                    (lk, dx, dy, len_sq, t_focus)
                })
                .collect();
            let (rx_x, rx_y) = rx_coords
                .first()
                .copied()
                .unwrap_or((self.floorplan.width_m * 0.5, self.floorplan.height_m * 0.5));

            for r in 0..rows {
                let cy = (r as f64 + 0.5) * cell_h;
                for c in 0..cols {
                    let cx = (c as f64 + 0.5) * cell_w;
                    let idx = r * cols + c;

                    let mut best_val = 0.0_f64;
                    let mut hit_count = 0usize;
                    for &(lk, dx, dy, len_sq, t_focus) in &active_beams {
                        let excess = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, cx, cy);
                        if excess > 1.35 {
                            continue;
                        }
                        let w = (-excess / 0.28).exp();
                        let proj_t = if len_sq > 1e-6 {
                            clamp(((cx - lk.x1) * dx + (cy - lk.y1) * dy) / len_sq, 0.0, 1.0)
                        } else {
                            0.5
                        };
                        let dt_focus = proj_t - t_focus;
                        let along_focus = 0.80 + 0.20 * (-(dt_focus * dt_focus) / 0.16).exp();
                        let beam_val = lk.motion_score * w * along_focus;
                        if beam_val > best_val {
                            best_val = beam_val;
                        }
                        if w > 0.25 && lk.motion_score >= strong_hit_gate {
                            hit_count += 1;
                        }
                    }

                    let mut val = 0.0;
                    if best_val > 0.0 {
                        let mut boosted = if hit_count >= 2 { best_val * 1.12 } else { best_val };
                        if dist(cx, cy, rx_x, rx_y) > 0.95 {
                            let mut calm_den = 0.0;
                            for &lk in &room_links {
                                if lk.motion_score >= multi_link_gate {
                                    continue;
                                }
                                let c_ex = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, cx, cy);
                                if c_ex <= 1.35 {
                                    calm_den += (-c_ex / 0.28).exp();
                                }
                            }
                            boosted *= 1.0 / (1.0 + 0.06 * calm_den);
                        }
                        val = clamp(boosted, 0.0, 1.0);
                    }

                    let mut blended = 0.48 * self.motion_grid.values[idx] + 0.52 * val;
                    if blended < grid_floor {
                        blended = 0.0;
                    }
                    self.motion_grid.values[idx] = round3(blended);
                }
            }
            return;
        }

        if disturbed_sensing.len() == 1 {
            let active_lk = disturbed_sensing[0];
            let dx = active_lk.x2 - active_lk.x1;
            let dy = active_lk.y2 - active_lk.y1;
            let len_sq = dx * dx + dy * dy;

            // Shift focus gently along the beam using signed RSSI deviation when available.
            let signed_delta = self
                .find_signal_for_link(&active_lk.key)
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
                        for &lk in &room_links {
                            if lk.key == active_lk.key {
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
                    if blended < grid_floor {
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
                for &lk in &room_links {
                    let excess = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, cx, cy);
                    if excess > 1.35 {
                        continue;
                    }
                    let w = (-excess / 0.28).exp();
                    // Include BOTH calm and disturbed links so calm beams suppress empty-room streaks.
                    den += w;
                    if lk.motion_score >= multi_link_gate {
                        num += w * lk.motion_score;
                        if w > 0.25 && lk.motion_score >= strong_hit_gate {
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
                if blended < grid_floor {
                    blended = 0.0;
                }
                self.motion_grid.values[idx] = round3(blended);
            }
        }
    }

    fn trail_retention_min(&self) -> i32 {
        let mins = self.floorplan.calibration.trail_retention_min;
        if mins <= 0 {
            DEFAULT_TRAIL_RETENTION_MIN
        } else {
            mins.clamp(MIN_TRAIL_RETENTION_MIN, MAX_TRAIL_RETENTION_MIN)
        }
    }

    fn trail_retention_ms(&self) -> i64 {
        (self.trail_retention_min() as i64) * 60 * 1000
    }

    fn estimated_sample_rate_hz(&self) -> f64 {
        if self.frame_timestamps_ms.len() >= 2 {
            let span_s = (*self.frame_timestamps_ms.last().unwrap()
                - *self.frame_timestamps_ms.first().unwrap()) as f64
                / 1000.0;
            if span_s > 0.1 {
                return clamp((self.frame_timestamps_ms.len() - 1) as f64 / span_s, 1.0, 30.0);
            }
        }
        7.5
    }

    fn extract_densepose_observation(
        &self,
        px: f64,
        py: f64,
        links: &[LinkState],
    ) -> DensePoseObs {
        let mut weighted: Vec<(f64, &SignalTracker)> = Vec::new();
        let mut closest_fallback: Option<(f64, &SignalTracker)> = None;

        for lk in links {
            if lk.kind == "backhaul" {
                continue;
            }
            let Some(st) = self.find_signal_for_link(&lk.key) else {
                continue;
            };
            let ex = fresnel_excess_path(lk.x1, lk.y1, lk.x2, lk.y2, px, py);
            let w = (-ex / 0.55).exp() * (0.12 + lk.motion_score);
            if w > 0.025 {
                weighted.push((w, st));
            }
            match closest_fallback {
                None => closest_fallback = Some((ex, st)),
                Some((best_ex, _)) if ex < best_ex => closest_fallback = Some((ex, st)),
                _ => {}
            }
        }
        if weighted.is_empty() {
            if let Some((_, st)) = closest_fallback {
                weighted.push((0.25, st));
            } else {
                return DensePoseObs::empty();
            }
        }

        let fps = self.estimated_sample_rate_hz();

        let mut w_sum = 0.0;
        let mut shadow_sum = 0.0;
        let mut disp_sum = 0.0;
        let mut csi_e_sum = 0.0;
        let mut cad_sum = 0.0;
        let mut csi_bands = [0.0_f64; DENSEPOSE_PARTS];
        let mut csi_w_sum = 0.0;

        for (w, st) in weighted {
            w_sum += w;
            shadow_sum += w * st.delta_db;
            disp_sum += w * st.std_dev;
            csi_e_sum += w * st.csi_energy;
            cad_sum += w * estimate_rssi_cadence_hz(&st.window, fps);

            if st.last_csi.len() >= DENSEPOSE_PARTS && st.baseline_csi.len() == st.last_csi.len() {
                let n = st.last_csi.len();
                let mut band_acc = [0.0_f64; DENSEPOSE_PARTS];
                let mut band_cnt = [0usize; DENSEPOSE_PARTS];
                for k in 0..n {
                    let b = (k * DENSEPOSE_PARTS) / n;
                    let rel = (st.last_csi[k] - st.baseline_csi[k]).abs()
                        / (st.baseline_csi[k].abs() + 4.0);
                    if rel.is_finite() {
                        band_acc[b] += rel;
                        band_cnt[b] += 1;
                    }
                }
                for b in 0..DENSEPOSE_PARTS {
                    if band_cnt[b] > 0 {
                        csi_bands[b] += w * (band_acc[b] / band_cnt[b] as f64);
                    }
                }
                csi_w_sum += w;
            }
        }
        if w_sum <= 1e-9 {
            return DensePoseObs::empty();
        }

        let shadow_db = shadow_sum / w_sum;
        let disp_db = disp_sum / w_sum;
        let csi_e = csi_e_sum / w_sum;
        let gait_hz = clamp(cad_sum / w_sum, 0.0, 3.5);

        let has_csi = csi_w_sum > 1e-6;
        let mut body_parts = [1.0 / 6.0; DENSEPOSE_PARTS];
        let height_est_m;

        if has_csi {
            let mut b_tot = 0.0;
            for b in 0..DENSEPOSE_PARTS {
                csi_bands[b] /= csi_w_sum;
                b_tot += csi_bands[b];
            }
            if b_tot > 1e-6 {
                for b in 0..DENSEPOSE_PARTS {
                    body_parts[b] = csi_bands[b] / b_tot;
                }
            }
            height_est_m = clamp(
                1.52
                    + 0.34 * clamp(shadow_db / 9.0, 0.0, 1.0)
                    + 0.30 * (body_parts[0] + body_parts[1] - 0.32),
                1.48,
                2.02,
            );
        } else {
            let shadow_norm = clamp(shadow_db / 7.5, 0.0, 1.0);
            let disp_norm = clamp(disp_db / 3.0, 0.0, 1.0);
            let cad_norm = clamp(gait_hz / 2.2, 0.0, 1.0);
            let raw = [
                0.14 + 0.10 * shadow_norm,
                0.30 + 0.16 * shadow_norm,
                0.11 + 0.08 * disp_norm,
                0.11 + 0.08 * disp_norm,
                0.17 + 0.10 * cad_norm,
                0.17 + 0.10 * cad_norm,
            ];
            let sum: f64 = raw.iter().sum();
            for b in 0..DENSEPOSE_PARTS {
                body_parts[b] = raw[b] / sum;
            }
            height_est_m = clamp(1.58 + 0.32 * clamp(shadow_db / 8.0, 0.0, 1.0), 1.52, 1.96);
        }

        let mut emb = [0.0_f64; DENSEPOSE_DIM];
        for b in 0..DENSEPOSE_PARTS {
            emb[b] = body_parts[b] * 2.4;
        }
        emb[6] = clamp(shadow_db / 10.0, 0.0, 1.2) * 0.75;
        emb[7] = clamp(disp_db / 4.0, 0.0, 1.2) * 0.55;
        emb[8] = clamp(gait_hz / 2.5, 0.0, 1.2) * 0.65;
        emb[9] = clamp(
            ((body_parts[0] + body_parts[1]) / (body_parts[4] + body_parts[5] + 0.05)) * 0.35,
            0.0,
            1.2,
        );
        emb[10] = clamp(
            ((body_parts[2] + body_parts[3]) / (body_parts[0] + body_parts[1] + 0.05)) * 0.45,
            0.0,
            1.2,
        );
        emb[11] = clamp(csi_e * 0.65, 0.0, 0.8);
        normalize_vec12(&mut emb);

        DensePoseObs {
            valid: true,
            has_csi,
            embedding: emb,
            body_parts,
            shadow_db,
            gait_hz,
            height_est_m,
        }
    }

    fn update_targets(&mut self, now_ms: i64, dt: f64, links: &[LinkState]) {
        let thresh = self.floorplan.calibration.motion_threshold.max(0.03);
        let mut peaks: Vec<PeakCandidate> = Vec::new();
        let room_links: Vec<LinkState> = links
            .iter()
            .filter(|lk| self.is_same_floor_sensing_link(lk))
            .cloned()
            .collect();

        // Method A1: Same-floor ("room") RTI peak detection from the 2D room motion grid.
        if !room_links.is_empty() {
            let mut rx_coords: Vec<(f64, f64)> = Vec::new();
            let mut any_link_csi = false;
            for lk in &room_links {
                if !rx_coords.iter().any(|&(rx, ry)| dist(rx, ry, lk.x2, lk.y2) <= 0.35) {
                    rx_coords.push((lk.x2, lk.y2));
                }
                if !any_link_csi {
                    if let Some(st) = self.find_signal_for_link(&lk.key) {
                        if !st.last_csi.is_empty() {
                            any_link_csi = true;
                        }
                    }
                }
            }
            // A single omnidirectional RSSI-only laptop cannot spatially resolve multiple simultaneous
            // people on synthetic radial mesh beams; cap same-floor peaks to 1 unless CSI or 2+ receivers exist.
            let max_room_peaks = if rx_coords.len() <= 1 && !any_link_csi { 1 } else { 3 };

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
                if peaks.len() >= max_room_peaks {
                    break;
                }
                let mut cx = (c as f64 + 0.5) * cell_w;
                let mut cy = (r as f64 + 0.5) * cell_h;
                if peaks.iter().any(|p| dist(cx, cy, p.x, p.y) < 3.0) {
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
                let obs = self.extract_densepose_observation(cx, cy, &room_links);
                peaks.push(PeakCandidate {
                    x: cx,
                    y: cy,
                    confidence: clamp(val, 0.25, 0.98),
                    method: "rti",
                    obs,
                    z: target_z_for_layer("room"),
                    layer: "room",
                });
            }
        }

        // Method B: Same-floor active device fallback (k-NN Fingerprinting or Trilateration).
        if peaks.is_empty() {
            let obs_links = if !room_links.is_empty() {
                room_links.as_slice()
            } else {
                links
            };
            if let Some((x, y, conf)) = self.localize_by_knn(now_ms) {
                let obs = self.extract_densepose_observation(x, y, obs_links);
                peaks.push(PeakCandidate {
                    x,
                    y,
                    confidence: conf,
                    method: "knn",
                    obs,
                    z: target_z_for_layer("room"),
                    layer: "room",
                });
            } else if links.iter().filter(|l| l.kind != "backhaul").count() < 2 {
                if let Some((x, y, conf)) = self.localize_by_trilateration(now_ms) {
                    let obs = self.extract_densepose_observation(x, y, obs_links);
                    peaks.push(PeakCandidate {
                        x,
                        y,
                        confidence: conf,
                        method: "trilateration",
                        obs,
                        z: target_z_for_layer("room"),
                        layer: "room",
                    });
                }
            }
        }

        // Method A2: Independent different-floor ("above" / "below") peak detection.
        // Only triggers when motion is genuinely isolated or strongly dominant on another floor,
        // and always tags that peak with its own floor so it tracks as a separate person.
        if !self.mesh_nodes.is_empty() {
            let ap_anchors = self.index_ap_anchors();
            let (hx, hy, _) = self.host_sensor_pos();
            let mut max_room_motion = self
                .motion_grid
                .values
                .iter()
                .copied()
                .fold(0.0_f64, f64::max);
            for lk in &room_links {
                max_room_motion = max_room_motion.max(lk.motion_score);
            }
            for mn in &self.mesh_nodes {
                if mn.layer == "room" {
                    max_room_motion = max_room_motion.max(mn.motion_score);
                }
            }

            let room_is_calm = max_room_motion < thresh * 0.65;
            let dominant_spawn_gate = (thresh * 1.35).max(0.32);

            for other_layer in ["above", "below"] {
                let layer_nodes: Vec<&MeshNode> = self
                    .mesh_nodes
                    .iter()
                    .filter(|mn| {
                        if mn.layer != other_layer {
                            return false;
                        }
                        let explicit_override = self
                            .mesh_layer_overrides
                            .get(&mn.bssid)
                            .map(|s| s.as_str())
                            == Some(other_layer);
                        if ap_anchors.contains_key(&mn.bssid) && !explicit_override {
                            return false;
                        }
                        if !explicit_override {
                            if let Some(st) = self.find_signal_for_link(&format!("mesh-sense|{}", mn.bssid)) {
                                if !st.last_csi.is_empty() {
                                    return false;
                                }
                            }
                        }
                        true
                    })
                    .collect();
                if layer_nodes.is_empty() {
                    continue;
                }
                let mut top_mn = layer_nodes[0];
                for &mn in &layer_nodes[1..] {
                    if mn.motion_score > top_mn.motion_score
                        || (mn.motion_score == top_mn.motion_score && mn.id < top_mn.id)
                    {
                        top_mn = mn;
                    }
                }
                let floor_max_motion = top_mn.motion_score;
                let has_active_on_layer = self.targets.iter().any(|t| t.layer == other_layer);
                let triggered = if has_active_on_layer {
                    floor_max_motion >= thresh * 0.85
                } else if room_is_calm {
                    floor_max_motion >= thresh
                } else {
                    floor_max_motion >= dominant_spawn_gate
                        && floor_max_motion >= max_room_motion * 1.45
                };
                if !triggered {
                    continue;
                }

                let mut wx = 0.0;
                let mut wy = 0.0;
                let mut w_sum = 0.0;
                for &mn in &layer_nodes {
                    if mn.motion_score >= floor_max_motion * 0.55 {
                        wx += mn.x * mn.motion_score;
                        wy += mn.y * mn.motion_score;
                        w_sum += mn.motion_score;
                    }
                }
                let (cx, cy) = if w_sum > 0.0 {
                    (wx / w_sum, wy / w_sum)
                } else {
                    (top_mn.x, top_mn.y)
                };
                let signed_delta = self
                    .find_signal_for_link(&format!("mesh-sense|{}", top_mn.bssid))
                    .map(|st| st.filtered_rssi - st.baseline_rssi)
                    .unwrap_or(0.0);
                let t_shift = clamp(0.16 + signed_delta * 0.025, 0.04, 0.34);
                let px = clamp(
                    cx + (hx - cx) * t_shift,
                    0.5,
                    (self.floorplan.width_m - 0.5).max(0.5),
                );
                let py = clamp(
                    cy + (hy - cy) * t_shift,
                    0.5,
                    (self.floorplan.height_m - 0.5).max(0.5),
                );

                let layer_bssids: HashSet<&str> =
                    layer_nodes.iter().map(|mn| mn.bssid.as_str()).collect();
                let floor_links: Vec<LinkState> = links
                    .iter()
                    .filter(|lk| {
                        lk.kind != "backhaul"
                            && lk
                                .key
                                .strip_prefix("mesh-sense|")
                                .map(|b| layer_bssids.contains(b))
                                .unwrap_or(false)
                    })
                    .cloned()
                    .collect();
                let obs = if !floor_links.is_empty() {
                    self.extract_densepose_observation(px, py, &floor_links)
                } else {
                    self.extract_densepose_observation(px, py, links)
                };
                peaks.push(PeakCandidate {
                    x: px,
                    y: py,
                    confidence: clamp(floor_max_motion, 0.25, 0.98),
                    method: "rti",
                    obs,
                    z: target_z_for_layer(other_layer),
                    layer: other_layer,
                });
            }
        }

        // Prune expired points beyond the configured visible trail window (1-60m, default 10m),
        // while retaining resting target identities and DensePose embeddings across long pauses.
        let trail_cutoff = now_ms - self.trail_retention_ms();
        let identity_cutoff = now_ms - TARGET_IDENTITY_RETENTION_MS;
        for ft in &mut self.faded_trails {
            ft.trail.retain(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff);
        }
        self.faded_trails.retain(|ft| {
            ft.trail.len() >= 2
                || (ft.last_seen_ms > 0 && ft.last_seen_ms >= identity_cutoff)
        });

        let mut old_targets = std::mem::take(&mut self.targets);
        let mut used_peak = vec![false; peaks.len()];

        // Joint same-floor spatial (velocity-predicted) + DensePose cosine optimal assignment.
        // People are strictly locked to their floor and never hop across +Z or -Z strata.
        let mut cost_matrix: Vec<Vec<Option<f64>>> = vec![vec![None; peaks.len()]; old_targets.len()];
        let mut sim_matrix: Vec<Vec<f64>> = vec![vec![0.0; peaks.len()]; old_targets.len()];
        let pred_dt = clamp(dt, 0.05, 0.65);

        for (ti, tg) in old_targets.iter().enumerate() {
            let tg_layer = normalize_target_layer(&tg.layer);
            let pred_x = tg.tracker.x + clamp(tg.tracker.vx * pred_dt, -1.2, 1.2);
            let pred_y = tg.tracker.y + clamp(tg.tracker.vy * pred_dt, -1.2, 1.2);
            for (pi, pk) in peaks.iter().enumerate() {
                if tg_layer != pk.layer {
                    continue;
                }
                let d_curr = dist(tg.tracker.x, tg.tracker.y, pk.x, pk.y);
                let d_pred = dist(pred_x, pred_y, pk.x, pk.y);
                if d_curr >= 3.8 && d_pred >= 3.8 {
                    continue;
                }
                let d_eff = 0.65 * d_pred + 0.35 * d_curr;
                let mut cost = d_eff / 3.8;
                let mut sim = 0.0;
                if tg.densepose.obs_count >= 2 && pk.obs.valid {
                    sim = cosine_sim12(&tg.densepose.ema_embedding, &pk.obs.embedding);
                    let bio_w = if tg.densepose.has_csi && pk.obs.has_csi {
                        2.4
                    } else {
                        1.1
                    };
                    cost += bio_w * (1.0 - sim);
                }
                sim_matrix[ti][pi] = sim;
                cost_matrix[ti][pi] = Some(cost);
            }
        }
        let assignments = solve_optimal_assignment(&cost_matrix);

        // Precompute proximity to same-floor peer targets so crossing Fresnel zones do not blend signatures.
        let peer_positions: Vec<(f64, f64, &'static str)> = old_targets
            .iter()
            .map(|t| (t.tracker.x, t.tracker.y, normalize_target_layer(&t.layer)))
            .collect();

        let mut alive = Vec::new();
        let mut newly_faded: Vec<FadedTrail> = Vec::new();
        for (ti, mut tg) in old_targets.drain(..).enumerate() {
            tg.trail.retain(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff);
            let tg_layer = normalize_target_layer(&tg.layer);

            if let Some(pi) = assignments.get(ti).copied().flatten() {
                used_peak[pi] = true;
                let pk = &peaks[pi];
                let sim = sim_matrix[ti][pi];
                let near_peer = peer_positions.iter().enumerate().any(|(oi, &(ox, oy, ol))| {
                    oi != ti && ol == tg_layer && dist(pk.x, pk.y, ox, oy) < DENSEPOSE_CROSSING_FREEZE_M
                });
                tg.prev_vx = tg.tracker.vx;
                tg.prev_vy = tg.tracker.vy;
                tg.tracker.update(pk.x, pk.y, dt);
                tg.confidence = 0.6 * tg.confidence + 0.4 * pk.confidence;
                tg.method = pk.method.to_string();
                tg.last_update_ms = now_ms;
                tg.missed = 0;
                tg.densepose.update(&tg.id, &pk.obs, sim, near_peer);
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
                    thin_trail(&mut tg.trail, MAX_TRAIL_POINTS);
                }
                alive.push(tg);
            } else {
                tg.missed += 1;
                tg.confidence *= 0.8;
                if tg.missed < 7 && now_ms - tg.last_update_ms < 1400 {
                    alive.push(tg);
                } else if !tg.trail.is_empty() {
                    // Archive stationary target: preserve its locked floor and elevation permanently.
                    let locked_layer = tg_layer.to_string();
                    let locked_z = target_z_for_layer(&locked_layer);
                    newly_faded.push(FadedTrail {
                        id: tg.id,
                        label: tg.label,
                        x: round2(tg.tracker.x),
                        y: round2(tg.tracker.y),
                        z: locked_z,
                        layer: locked_layer,
                        method: tg.method,
                        last_seen_ms: tg.last_update_ms.max(now_ms),
                        trail: tg.trail,
                        densepose: tg.densepose,
                    });
                }
            }
        }
        self.targets = alive;
        for ft in newly_faded {
            self.faded_trails.retain(|existing| existing.id != ft.id);
            self.faded_trails.push(ft);
            if self.faded_trails.len() > MAX_FADED_TRAILS {
                self.faded_trails.remove(0);
            }
        }

        // Re-acquire stationary/archived people on the SAME floor via joint spatial + DensePose
        // biometric matching before minting any new person ID.
        let room_was_calm = !self.targets.iter().any(|t| t.layer == "room");
        let above_was_calm = !self.targets.iter().any(|t| t.layer == "above");
        let below_was_calm = !self.targets.iter().any(|t| t.layer == "below");
        self.reacquire_resting_targets(
            &peaks,
            &mut used_peak,
            (false, false, false),
            now_ms,
            trail_cutoff,
        );
        if room_was_calm || above_was_calm || below_was_calm {
            self.reacquire_resting_targets(
                &peaks,
                &mut used_peak,
                (room_was_calm, above_was_calm, below_was_calm),
                now_ms,
                trail_cutoff,
            );
        }

        // Spawn genuinely new people for any remaining unmatched peaks, locked permanently to pk.layer.
        for (pi, pk) in peaks.iter().enumerate() {
            if used_peak[pi] || self.targets.len() >= 3 {
                continue;
            }
            used_peak[pi] = true;
            self.next_target_seq += 1;
            let seq = self.next_target_seq;
            let id = format!("target-{seq}");
            let dp = DensePoseState::from_obs(&id, &pk.obs);
            self.targets.push(TargetState {
                id,
                label: format!("Person {seq}"),
                tracker: Tracker2D::new(pk.x, pk.y),
                z: pk.z,
                layer: pk.layer.to_string(),
                prev_vx: 0.0,
                prev_vy: 0.0,
                confidence: pk.confidence,
                method: pk.method.to_string(),
                trail: vec![Point2D { x: round2(pk.x), y: round2(pk.y), ts_ms: now_ms }],
                last_update_ms: now_ms,
                missed: 0,
                densepose: dp,
            });
        }
    }

    fn reacquire_resting_targets(
        &mut self,
        peaks: &[PeakCandidate],
        used_peak: &mut [bool],
        allow_any_dist_layers: (bool, bool, bool),
        now_ms: i64,
        trail_cutoff: i64,
    ) {
        let capacity = 3usize.saturating_sub(self.targets.len());
        if capacity == 0 || self.faded_trails.is_empty() {
            return;
        }
        let unmatched_peaks: Vec<usize> = (0..peaks.len()).filter(|&pi| !used_peak[pi]).collect();
        if unmatched_peaks.is_empty() {
            return;
        }
        let eligible_faded: Vec<usize> = (0..self.faded_trails.len())
            .filter(|&fi| !self.targets.iter().any(|t| t.id == self.faded_trails[fi].id))
            .collect();
        if eligible_faded.is_empty() {
            return;
        }

        let max_room_d = self.floorplan.width_m.hypot(self.floorplan.height_m).max(6.0);
        let mut costs: Vec<Vec<Option<f64>>> =
            vec![vec![None; unmatched_peaks.len()]; eligible_faded.len()];
        let mut sims: Vec<Vec<f64>> = vec![vec![0.0; unmatched_peaks.len()]; eligible_faded.len()];

        for (ri, &fi) in eligible_faded.iter().enumerate() {
            let ft = &self.faded_trails[fi];
            let ft_layer = normalize_target_layer(&ft.layer);
            for (ci, &pi) in unmatched_peaks.iter().enumerate() {
                let pk = &peaks[pi];
                // Never cross floors during re-acquisition: a person on another floor is a different person.
                if ft_layer != pk.layer {
                    continue;
                }
                let d = dist(ft.x, ft.y, pk.x, pk.y);
                let bio_ready = ft.densepose.obs_count >= 2 && pk.obs.valid;
                let sim = if bio_ready {
                    cosine_sim12(&ft.densepose.ema_embedding, &pk.obs.embedding)
                } else {
                    0.0
                };
                sims[ri][ci] = sim;

                let both_csi = bio_ready && ft.densepose.has_csi && pk.obs.has_csi;
                let strong_csi_match = both_csi && sim >= DENSEPOSE_CSI_STRONG_SIM;
                let spatial_ok =
                    d <= TARGET_REACQUIRE_GATE_M && (!bio_ready || sim >= DENSEPOSE_SPATIAL_MIN_SIM);
                let allow_any_distance = match pk.layer {
                    "above" => allow_any_dist_layers.1,
                    "below" => allow_any_dist_layers.2,
                    _ => allow_any_dist_layers.0,
                };

                let eligible = if allow_any_distance {
                    true
                } else {
                    strong_csi_match || spatial_ok
                };
                if !eligible {
                    continue;
                }

                let norm_d = clamp(d / max_room_d, 0.0, 1.5);
                let cost = if both_csi {
                    // Prioritize DensePose biometric match over spatial distance so crossing or
                    // resuming across the room picks the exact same person.
                    2.8 * (1.0 - sim) + 0.55 * norm_d
                } else if bio_ready {
                    1.35 * (1.0 - sim) + 0.85 * norm_d
                } else {
                    norm_d
                };
                costs[ri][ci] = Some(cost);
            }
        }

        let assignment = solve_optimal_assignment(&costs);
        // Collect matched (faded_idx, peak_idx, sim) and sort by descending faded_idx for safe removal.
        let mut matched_pairs: Vec<(usize, usize, f64, f64)> = Vec::new();
        for (ri, maybe_ci) in assignment.into_iter().enumerate() {
            if let Some(ci) = maybe_ci {
                let fi = eligible_faded[ri];
                let pi = unmatched_peaks[ci];
                let cost = costs[ri][ci].unwrap_or(99.0);
                matched_pairs.push((fi, pi, sims[ri][ci], cost));
            }
        }
        matched_pairs.sort_by(|a, b| a.3.total_cmp(&b.3));
        matched_pairs.truncate(capacity);
        matched_pairs.sort_by(|a, b| b.0.cmp(&a.0));

        for (fi, pi, sim, _) in matched_pairs {
            used_peak[pi] = true;
            let pk = &peaks[pi];
            let mut ft = self.faded_trails.remove(fi);
            let locked_layer = normalize_target_layer(&ft.layer).to_string();
            let locked_z = target_z_for_layer(&locked_layer);
            ft.trail.retain(|p| p.ts_ms == 0 || p.ts_ms >= trail_cutoff);
            let pt = Point2D {
                x: round2(pk.x),
                y: round2(pk.y),
                ts_ms: now_ms,
            };
            if ft
                .trail
                .last()
                .map(|last| dist(last.x, last.y, pt.x, pt.y) >= 0.05 || now_ms - last.ts_ms >= 500)
                .unwrap_or(true)
            {
                ft.trail.push(pt);
                thin_trail(&mut ft.trail, MAX_TRAIL_POINTS);
            }
            ft.densepose.reid_matches = ft.densepose.reid_matches.saturating_add(1);
            let match_score = if sim > 0.0 {
                sim
            } else {
                clamp(pk.confidence, 0.55, 0.90)
            };
            ft.densepose.update(&ft.id, &pk.obs, match_score, false);
            ft.densepose.reid_confidence = clamp(match_score, 0.0, 1.0);

            let pause_ms = now_ms.saturating_sub(ft.last_seen_ms);
            let jump_m = dist(ft.x, ft.y, pk.x, pk.y);
            let should_log = (pause_ms >= 2000 || jump_m >= 2.5)
                && (ft.densepose.last_reid_event_ms == 0
                    || now_ms.saturating_sub(ft.densepose.last_reid_event_ms) >= 12_000);
            if should_log {
                ft.densepose.last_reid_event_ms = now_ms;
            }

            let sig_copy = ft.densepose.signature_id.clone();
            let label_copy = ft.label.clone();
            let pct = (ft.densepose.reid_confidence * 100.0).round() as i32;
            let mode_tag = if ft.densepose.has_csi {
                "CSI DensePose"
            } else {
                "RSSI Gait"
            };
            self.targets.push(TargetState {
                id: ft.id,
                label: ft.label,
                tracker: Tracker2D::new(pk.x, pk.y),
                z: locked_z,
                layer: locked_layer,
                prev_vx: 0.0,
                prev_vy: 0.0,
                confidence: pk.confidence,
                method: pk.method.to_string(),
                trail: ft.trail,
                last_update_ms: now_ms,
                missed: 0,
                densepose: ft.densepose,
            });
            if should_log {
                self.push_event(
                    "info",
                    "DensePose Re-ID",
                    &format!("Re-identified {label_copy} ({sig_copy}, {pct}% {mode_tag})"),
                    match_score,
                );
            }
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
                if normalize_target_layer(&tg.layer) == "room"
                    && point_in_room(tg.tracker.x, tg.tracker.y, r)
                {
                    t_count += 1;
                    if tg.method == "rti" && tg.missed == 0 {
                        max_motion = max_motion.max(tg.confidence);
                    }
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
        let thresh = self.floorplan.calibration.motion_threshold.max(0.03);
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

        let thresh = self.floorplan.calibration.motion_threshold.max(0.03);
        let active_gate = clamp(thresh * 0.35, 0.015, 0.08);
        let top_gate = active_gate.max(top_scores[0] * 0.45);
        let active_scores: Vec<f64> = top_scores
            .iter()
            .copied()
            .filter(|&s| s >= top_gate)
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

    fn clear_wall_inference(&mut self) {
        for v in &mut self.walk_grid.values {
            *v = 0.0;
        }
        for v in &mut self.stop_grid.values {
            *v = 0.0;
        }
        for v in &mut self.rf_atten_grid.values {
            *v = 0.0;
        }
        self.inferred_walls.clear();
        self.llm_walls.clear();
        self.llm_walls_source.clear();
        self.llm_last_refined_ms = 0;
        self.llm_last_status.clear();
        self.walk_samples = 0;
        self.wall_extract_ticks = 0;
        self.next_wall_seq = 0;
    }

    fn wall_inference_status(&self) -> WallInferenceStatus {
        let cfg = &self.floorplan.calibration.wall_inference;
        let llm_active = cfg.mode != "edge"
            && !self.llm_walls.is_empty()
            && self.llm_walls_source == cfg.mode;
        let active_source = if llm_active {
            cfg.mode.clone()
        } else {
            "edge".to_string()
        };
        let status_message = if cfg.mode == "edge" {
            "Edge detection active (no LLM)".to_string()
        } else if !self.llm_last_status.is_empty() {
            self.llm_last_status.clone()
        } else if cfg.mode == "browser_llm" {
            "Browser 3B LLM ready (showing edge walls until refined)".to_string()
        } else {
            "Local LLM server ready (showing edge walls until refined)".to_string()
        };
        WallInferenceStatus {
            mode: cfg.mode.clone(),
            active_source,
            browser_model: cfg.browser_model.clone(),
            local_endpoint: cfg.local_endpoint.clone(),
            local_model: cfg.local_model.clone(),
            auto_refine_sec: cfg.auto_refine_sec,
            llm_wall_count: self.llm_walls.len(),
            edge_wall_count: self.inferred_walls.len(),
            last_refined_at_ms: self.llm_last_refined_ms,
            status_message,
        }
    }

    fn find_signal_for_link(&self, link_key: &str) -> Option<&SignalTracker> {
        if let Some(st) = self.signals.get(link_key) {
            return Some(st);
        }
        let bssid_hint = link_key
            .strip_prefix("mesh-sense|")
            .or_else(|| link_key.split_once('|').map(|(_, b)| b))
            .unwrap_or("");
        if bssid_hint.is_empty() {
            return None;
        }
        let mut best: Option<&SignalTracker> = None;
        for st in self.signals.values() {
            if st.bssid != bssid_hint {
                continue;
            }
            match best {
                None => best = Some(st),
                Some(cur) => {
                    if st.last_seen_ms > cur.last_seen_ms
                        || (st.last_seen_ms == cur.last_seen_ms && st.key < cur.key)
                    {
                        best = Some(st);
                    }
                }
            }
        }
        best
    }

    fn update_wall_inference(&mut self, dt: f64, links: &[LinkState], global_motion: f64) {
        if self.calibrating {
            return;
        }
        let cols = self.walk_grid.cols;
        let rows = self.walk_grid.rows;
        if cols == 0 || rows == 0 || self.walk_grid.values.len() != cols * rows {
            return;
        }
        let width = self.floorplan.width_m;
        let height = self.floorplan.height_m;
        let cell_w = width / cols as f64;
        let cell_h = height / rows as f64;
        let thresh = self.floorplan.calibration.motion_threshold.max(0.03);

        // 1. Gentle long-term decay (~7 minute constant) so recent walking shapes the room.
        let walk_decay = (-dt / 420.0).exp();
        for i in 0..self.walk_grid.values.len() {
            let w = self.walk_grid.values[i] * walk_decay;
            self.walk_grid.values[i] = if w < 0.01 { 0.0 } else { w };
            let s = self.stop_grid.values[i] * walk_decay;
            self.stop_grid.values[i] = if s < 0.01 { 0.0 } else { s };
        }

        // 2. Accumulate active local RTI motion peaks (not broad link streaks) into walk_grid.
        let mut frame_motion_hits = 0usize;
        if self.motion_grid.values.len() == cols * rows {
            let grid_peak = self
                .motion_grid
                .values
                .iter()
                .copied()
                .fold(0.0_f64, f64::max);
            let peak_floor = thresh.max(grid_peak * 0.78);
            if grid_peak >= thresh {
                for r in 0..rows {
                    for c in 0..cols {
                        let idx = r * cols + c;
                        let mv = self.motion_grid.values[idx];
                        if mv < peak_floor {
                            continue;
                        }
                        let mut is_local_peak = true;
                        for dr in -1_isize..=1 {
                            for dc in -1_isize..=1 {
                                if dr == 0 && dc == 0 {
                                    continue;
                                }
                                let nr = r as isize + dr;
                                let nc = c as isize + dc;
                                if nr >= 0 && (nr as usize) < rows && nc >= 0 && (nc as usize) < cols {
                                    if self.motion_grid.values[nr as usize * cols + nc as usize] > mv + 0.04 {
                                        is_local_peak = false;
                                        break;
                                    }
                                }
                            }
                            if !is_local_peak {
                                break;
                            }
                        }
                        if is_local_peak {
                            self.walk_grid.values[idx] =
                                clamp(self.walk_grid.values[idx] + mv * 0.22, 0.0, 1.0);
                            frame_motion_hits = 1;
                        }
                    }
                }
            }
        }

        // 3. Accumulate tracked target presence, trail traversal, and turn/boundary stops.
        let mut moving_targets = 0usize;
        let target_snaps: Vec<(f64, f64, f64, f64, f64, f64, f64, i32, bool, Option<(Point2D, Point2D)>)> =
            self.targets
                .iter()
                .filter(|tg| normalize_target_layer(&tg.layer) == "room")
                .map(|tg| {
                    let seg = if tg.trail.len() >= 2 {
                        Some((tg.trail[tg.trail.len() - 2], tg.trail[tg.trail.len() - 1]))
                    } else {
                        None
                    };
                    (
                        tg.tracker.x,
                        tg.tracker.y,
                        tg.tracker.vx,
                        tg.tracker.vy,
                        tg.prev_vx,
                        tg.prev_vy,
                        tg.confidence,
                        tg.missed,
                        tg.method == "rti",
                        seg,
                    )
                })
                .collect();

        for (tx, ty, vx, vy, prev_vx, prev_vy, conf, missed, is_rti, last_seg) in target_snaps {
            let cur_spd = vx.hypot(vy);
            let prev_spd = prev_vx.hypot(prev_vy);

            if missed == 1 && cur_spd >= 0.25 {
                let dx = vx / cur_spd;
                let dy = vy / cur_spd;
                let ax = tx + dx * cell_w.max(0.4) * 0.85;
                let ay = ty + dy * cell_h.max(0.4) * 0.85;
                stamp_grid_cell(&mut self.stop_grid, width, height, ax, ay, 0.42);
                stamp_grid_cell(&mut self.stop_grid, width, height, tx, ty, 0.22);
                continue;
            }
            if missed != 0 {
                continue;
            }

            let is_moving = is_rti || global_motion >= thresh * 0.52 || cur_spd >= 0.15;
            if !is_moving {
                continue;
            }
            moving_targets += 1;
            let conf_w = clamp(conf, 0.35, 1.0);

            let tc = (tx / cell_w).floor() as isize;
            let tr = (ty / cell_h).floor() as isize;
            for dr in -1_isize..=1 {
                for dc in -1_isize..=1 {
                    let nr = tr + dr;
                    let nc = tc + dc;
                    if nr >= 0 && (nr as usize) < rows && nc >= 0 && (nc as usize) < cols {
                        let cx = (nc as f64 + 0.5) * cell_w;
                        let cy = (nr as f64 + 0.5) * cell_h;
                        let d = dist(cx, cy, tx, ty);
                        if d <= 0.65 {
                            let gain = (1.0 - d / 0.72) * 0.28 * conf_w;
                            let idx = nr as usize * cols + nc as usize;
                            self.walk_grid.values[idx] =
                                clamp(self.walk_grid.values[idx] + gain, 0.0, 1.0);
                        }
                    }
                }
            }

            if let Some((p1, p2)) = last_seg {
                let seg_d = dist(p1.x, p1.y, p2.x, p2.y);
                if (0.15..=2.5).contains(&seg_d) {
                    let steps = (seg_d / 0.25).ceil().max(2.0) as usize;
                    for s in 0..=steps {
                        let t = s as f64 / steps as f64;
                        let px = p1.x + (p2.x - p1.x) * t;
                        let py = p1.y + (p2.y - p1.y) * t;
                        stamp_grid_cell(&mut self.walk_grid, width, height, px, py, 0.16 * conf_w);
                    }
                }
            }

            if prev_spd >= 0.25 {
                let reversed = cur_spd >= 0.18
                    && (prev_vx * vx + prev_vy * vy) / (prev_spd * cur_spd) < 0.25;
                let stalled = cur_spd < prev_spd * 0.48;
                if reversed || stalled {
                    let dx = prev_vx / prev_spd;
                    let dy = prev_vy / prev_spd;
                    let ax = tx + dx * cell_w.max(0.4) * 0.85;
                    let ay = ty + dy * cell_h.max(0.4) * 0.85;
                    stamp_grid_cell(&mut self.stop_grid, width, height, ax, ay, 0.42);
                    stamp_grid_cell(&mut self.stop_grid, width, height, tx, ty, 0.22);
                }
            }
        }

        if moving_targets > 0 {
            self.walk_samples += moving_targets;
        } else if frame_motion_hits > 0 {
            self.walk_samples += 1;
        }

        // 4. Static excess RF link attenuation (calibrated/pinned anchors only, avoiding circular
        //    artifacts from clamped synthetic golden-angle auto-mesh placements).
        let default_tx = self.floorplan.calibration.default_tx_power_1m;
        let ap_anchors = self.index_ap_anchors();
        let mut frame_atten = vec![0.0_f64; cols * rows];
        for lk in links {
            if lk.kind == "backhaul" || (lk.z1 - lk.z2).abs() >= 1.8 {
                continue;
            }
            let d = dist(lk.x1, lk.y1, lk.x2, lk.y2);
            if d < 1.2 {
                continue;
            }
            let Some(st) = self.find_signal_for_link(&lk.key) else {
                continue;
            };
            let pinned_ap = ap_anchors.get(&st.bssid);
            if pinned_ap.is_none() && self.estimate_ap_from_fingerprints(&st.bssid).is_none() {
                continue;
            }
            let tx = match pinned_ap {
                Some(ap) if ap.tx_power_1m != 0.0 => ap.tx_power_1m,
                _ => band_tx_power_1m(default_tx, st.freq_mhz, st.channel),
            };
            let free_space = predict_rssi(tx, 2.0, d, 0.0);
            let excess = free_space - st.baseline_rssi;
            if excess <= 6.0 {
                continue;
            }
            let intensity = clamp((excess - 6.0) / 14.0, 0.0, 1.0);
            let step_m = cell_w.min(cell_h).max(0.2) * 0.6;
            let steps = (d / step_m).ceil().max(6.0) as usize;
            for s in 1..steps {
                let t = 0.15 + 0.70 * (s as f64 / steps as f64);
                let px = lk.x1 + (lk.x2 - lk.x1) * t;
                let py = lk.y1 + (lk.y2 - lk.y1) * t;
                let c = (px / cell_w).floor() as isize;
                let r = (py / cell_h).floor() as isize;
                if c >= 0 && (c as usize) < cols && r >= 0 && (r as usize) < rows {
                    let idx = r as usize * cols + c as usize;
                    if intensity > frame_atten[idx] {
                        frame_atten[idx] = intensity;
                    }
                }
            }
        }
        for i in 0..self.rf_atten_grid.values.len() {
            let blended = 0.78 * self.rf_atten_grid.values[i] + 0.22 * frame_atten[i];
            self.rf_atten_grid.values[i] = if blended < 0.015 { 0.0 } else { blended };
        }

        // 5. Require sufficient movement coverage before inferring walls (zero phantom walls when calm).
        let walked_cells = self.walk_grid.values.iter().filter(|&&v| v >= 0.20).count();
        if walked_cells < 6 || self.walk_samples < 10 {
            if !self.inferred_walls.is_empty() {
                self.inferred_walls.clear();
            }
            return;
        }

        // 6. Periodically extract and temporally smooth clean axis-aligned wall segments.
        self.wall_extract_ticks += 1;
        if !self.inferred_walls.is_empty() && self.wall_extract_ticks < 3 {
            return;
        }
        self.wall_extract_ticks = 0;

        self.extract_inferred_walls();
    }

    fn extract_inferred_walls(&mut self) {
        let cols = self.walk_grid.cols;
        let rows = self.walk_grid.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        let width = self.floorplan.width_m;
        let height = self.floorplan.height_m;
        let cell_w = width / cols as f64;
        let cell_h = height / rows as f64;

        let mut walk_val = self.walk_grid.values.clone();
        let mut walked: Vec<bool> = walk_val.iter().map(|&v| v >= 0.20).collect();

        // Close isolated 1-cell interior holes (surrounded on >= 3 sides by walked cells)
        // unless RF attenuation or turn/stop evidence indicates an obstacle.
        let orig_walked = walked.clone();
        for r in 1..rows.saturating_sub(1) {
            for c in 1..cols.saturating_sub(1) {
                let idx = r * cols + c;
                if orig_walked[idx] {
                    continue;
                }
                if self.rf_atten_grid.values[idx] >= 0.25 || self.stop_grid.values[idx] >= 0.25 {
                    continue;
                }
                let mut n_cnt = 0usize;
                let mut n_sum = 0.0;
                for (nr, nc) in [(r - 1, c), (r + 1, c), (r, c - 1), (r, c + 1)] {
                    let nidx = nr * cols + nc;
                    if orig_walked[nidx] {
                        n_cnt += 1;
                        n_sum += self.walk_grid.values[nidx];
                    }
                }
                if n_cnt >= 3 {
                    walked[idx] = true;
                    walk_val[idx] = (n_sum / n_cnt as f64) * 0.75;
                }
            }
        }

        let mut raw_segs: Vec<RawWallSeg> = Vec::new();

        // Scan horizontal grid lines (constant y = row_line * cell_h).
        for row_line in 0..=rows {
            let mut edges: Vec<Option<EdgeCell>> = vec![None; cols];
            let mut doorways: Vec<bool> = vec![false; cols];
            for c in 0..cols {
                let b_up = row_line > 0 && walked[(row_line - 1) * cols + c];
                let b_dn = row_line < rows && walked[row_line * cols + c];
                doorways[c] = b_up && b_dn;
                edges[c] = eval_horizontal_edge(
                    row_line,
                    c,
                    cols,
                    rows,
                    &walk_val,
                    &walked,
                    &self.stop_grid.values,
                    &self.rf_atten_grid.values,
                );
            }
            extract_line_segments(
                true,
                row_line as f64 * cell_h,
                cell_w,
                &edges,
                &doorways,
                self.walk_samples,
                &mut raw_segs,
            );
        }

        // Scan vertical grid lines (constant x = col_line * cell_w).
        for col_line in 0..=cols {
            let mut edges: Vec<Option<EdgeCell>> = vec![None; rows];
            let mut doorways: Vec<bool> = vec![false; rows];
            for r in 0..rows {
                let b_left = col_line > 0 && walked[r * cols + (col_line - 1)];
                let b_right = col_line < cols && walked[r * cols + col_line];
                doorways[r] = b_left && b_right;
                edges[r] = eval_vertical_edge(
                    col_line,
                    r,
                    cols,
                    rows,
                    &walk_val,
                    &walked,
                    &self.stop_grid.values,
                    &self.rf_atten_grid.values,
                );
            }
            extract_line_segments(
                false,
                col_line as f64 * cell_w,
                cell_h,
                &edges,
                &doorways,
                self.walk_samples,
                &mut raw_segs,
            );
        }

        let merged = dedup_raw_walls(raw_segs, cell_w, cell_h);

        // Temporally smooth candidates against previous inferred walls.
        let prev_walls = std::mem::take(&mut self.inferred_walls);
        let mut used_prev = vec![false; prev_walls.len()];
        let mut next_walls: Vec<InferredWall> = Vec::new();

        for cand in merged {
            let mut best_idx: Option<usize> = None;
            let mut best_err = f64::INFINITY;
            for (pi, pw) in prev_walls.iter().enumerate() {
                if used_prev[pi] {
                    continue;
                }
                let pw_horiz = (pw.y1 - pw.y2).abs() <= (pw.x1 - pw.x2).abs();
                if pw_horiz != cand.horiz {
                    continue;
                }
                let (p_coord, p_start, p_end) = if pw_horiz {
                    (pw.y1, pw.x1.min(pw.x2), pw.x1.max(pw.x2))
                } else {
                    (pw.x1, pw.y1.min(pw.y2), pw.y1.max(pw.y2))
                };
                let perp_err = (p_coord - cand.coord).abs();
                if perp_err > 0.85 {
                    continue;
                }
                let span_overlap = p_end.min(cand.end) - p_start.max(cand.start);
                if span_overlap < -0.5 {
                    continue;
                }
                let err = perp_err
                    + 0.25 * ((p_start - cand.start).abs() + (p_end - cand.end).abs());
                if err < best_err {
                    best_err = err;
                    best_idx = Some(pi);
                }
            }

            let kind_str = wall_kind_str(cand.kind_code).to_string();
            let (max_perp, max_along) = if cand.horiz {
                (height, width)
            } else {
                (width, height)
            };

            let wall = if let Some(pi) = best_idx {
                used_prev[pi] = true;
                let pw = &prev_walls[pi];
                let (p_coord, p_start, p_end) = if cand.horiz {
                    (pw.y1, pw.x1.min(pw.x2), pw.x1.max(pw.x2))
                } else {
                    (pw.x1, pw.y1.min(pw.y2), pw.y1.max(pw.y2))
                };
                let coord = round2(clamp(0.55 * p_coord + 0.45 * cand.coord, 0.0, max_perp));
                let start = round2(clamp(0.45 * p_start + 0.55 * cand.start, 0.0, max_along));
                let end = round2(clamp(0.45 * p_end + 0.55 * cand.end, 0.0, max_along));
                let conf = round2(clamp(0.60 * pw.confidence + 0.40 * cand.confidence, 0.25, 1.0));
                let samples = if cand.samples >= pw.samples {
                    cand.samples.max(1)
                } else {
                    ((pw.samples + cand.samples) / 2).max(1)
                };
                let (x1, y1, x2, y2) = if cand.horiz {
                    (start, coord, end, coord)
                } else {
                    (coord, start, coord, end)
                };
                InferredWall {
                    id: pw.id.clone(),
                    x1,
                    y1,
                    x2,
                    y2,
                    confidence: conf,
                    kind: kind_str,
                    samples,
                    source: "edge".to_string(),
                    material: String::new(),
                }
            } else {
                self.next_wall_seq += 1;
                let prefix = if cand.horiz { "iw-h" } else { "iw-v" };
                let coord = round2(clamp(cand.coord, 0.0, max_perp));
                let start = round2(clamp(cand.start, 0.0, max_along));
                let end = round2(clamp(cand.end, 0.0, max_along));
                let conf = round2(clamp(0.25 * 0.45 + cand.confidence * 0.55, 0.25, 1.0));
                let (x1, y1, x2, y2) = if cand.horiz {
                    (start, coord, end, coord)
                } else {
                    (coord, start, coord, end)
                };
                InferredWall {
                    id: format!("{prefix}-{}", self.next_wall_seq),
                    x1,
                    y1,
                    x2,
                    y2,
                    confidence: conf,
                    kind: kind_str,
                    samples: cand.samples.max(1),
                    source: "edge".to_string(),
                    material: String::new(),
                }
            };

            if dist(wall.x1, wall.y1, wall.x2, wall.y2) >= 0.60 {
                next_walls.push(wall);
            }
        }

        // Retain unmatched previous walls briefly with smooth decay unless walked through or superseded.
        for (pi, pw) in prev_walls.into_iter().enumerate() {
            if used_prev[pi] {
                continue;
            }
            if wall_walked_through(&pw, cols, rows, cell_w, cell_h, &walked) {
                continue;
            }
            if wall_overlaps_any(&pw, &next_walls, 0.85) {
                continue;
            }
            let decayed = round2(pw.confidence - 0.06);
            if decayed >= 0.25 && dist(pw.x1, pw.y1, pw.x2, pw.y2) >= 0.60 {
                next_walls.push(InferredWall {
                    confidence: decayed,
                    ..pw
                });
            }
        }

        next_walls.sort_by(|a, b| {
            let la = dist(a.x1, a.y1, a.x2, a.y2);
            let lb = dist(b.x1, b.y1, b.x2, b.y2);
            b.confidence
                .total_cmp(&a.confidence)
                .then_with(|| lb.total_cmp(&la))
                .then_with(|| a.id.cmp(&b.id))
        });
        next_walls.truncate(12);
        self.inferred_walls = next_walls;
    }
}

#[derive(Clone, Copy)]
struct EdgeCell {
    strength: f64,
    kind_code: u8, // 0 = boundary, 1 = partition, 2 = attenuation
    samples: usize,
    side_dir: i8, // +1 = walked on up/left side, -1 = walked on down/right side, 0 = gap/merged
}

struct RawWallSeg {
    horiz: bool,
    coord: f64,
    start: f64,
    end: f64,
    confidence: f64,
    kind_code: u8,
    samples: usize,
    side_dir: i8,
}

fn wall_kind_str(code: u8) -> &'static str {
    match code {
        2 => "attenuation",
        1 => "partition",
        _ => "boundary",
    }
}

fn stamp_grid_cell(grid: &mut HeatmapGrid, width: f64, height: f64, x: f64, y: f64, amount: f64) {
    if grid.cols == 0 || grid.rows == 0 || width <= 0.0 || height <= 0.0 {
        return;
    }
    let c = ((x / width) * grid.cols as f64).floor() as isize;
    let r = ((y / height) * grid.rows as f64).floor() as isize;
    if c >= 0 && (c as usize) < grid.cols && r >= 0 && (r as usize) < grid.rows {
        let idx = r as usize * grid.cols + c as usize;
        grid.values[idx] = clamp(grid.values[idx] + amount, 0.0, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_horizontal_edge(
    row_line: usize,
    c: usize,
    cols: usize,
    rows: usize,
    walk_val: &[f64],
    walked: &[bool],
    stop_vals: &[f64],
    atten_vals: &[f64],
) -> Option<EdgeCell> {
    let b_up = row_line > 0 && walked[(row_line - 1) * cols + c];
    let b_dn = row_line < rows && walked[row_line * cols + c];
    let w_up = if row_line > 0 { walk_val[(row_line - 1) * cols + c] } else { 0.0 };
    let w_dn = if row_line < rows { walk_val[row_line * cols + c] } else { 0.0 };

    if b_up != b_dn {
        let side_dir: i8 = if b_up { 1 } else { -1 };
        let w_in = if b_up { w_up } else { w_dn };
        let w_out = if b_up { w_dn } else { w_up };
        let contrast = w_in - w_out;
        if contrast < 0.15 {
            return None;
        }
        let walked_r = if b_up { (row_line - 1) as isize } else { row_line as isize };
        let unwalked_r = if b_up { row_line as isize } else { row_line as isize - 1 };
        let step_dir: isize = if b_up { 1 } else { -1 };

        let stop_unwalked = if unwalked_r >= 0 && (unwalked_r as usize) < rows {
            stop_vals[unwalked_r as usize * cols + c]
        } else {
            0.0
        };
        let stop_score = stop_unwalked.max(stop_vals[walked_r as usize * cols + c] * 0.7);

        let atten_unwalked = if unwalked_r >= 0 && (unwalked_r as usize) < rows {
            atten_vals[unwalked_r as usize * cols + c]
        } else {
            0.0
        };
        let atten_score = atten_unwalked.max(atten_vals[walked_r as usize * cols + c] * 0.6);

        let mut is_partition = false;
        for off in 2_isize..=4 {
            let probe_r = walked_r + step_dir * off;
            if probe_r >= 0 && (probe_r as usize) < rows && walked[probe_r as usize * cols + c] {
                is_partition = true;
                break;
            }
        }

        let kind_code = if atten_score >= 0.30 {
            2
        } else if is_partition {
            1
        } else {
            0
        };
        let strength = clamp(contrast * 0.72 + stop_score * 0.38 + atten_score * 0.42, 0.0, 1.0);
        let samples = 1
            + (w_in * 4.0).round() as usize
            + if stop_score >= 0.15 { 2 } else { 0 }
            + if atten_score >= 0.25 { 2 } else { 0 };
        return Some(EdgeCell {
            strength,
            kind_code,
            samples,
            side_dir,
        });
    }

    if !b_up && !b_dn && row_line > 0 && row_line < rows {
        let atten_score = atten_vals[(row_line - 1) * cols + c].max(atten_vals[row_line * cols + c]);
        if atten_score >= 0.30 {
            let mut walked_up = false;
            for off in 2_isize..=4 {
                let pr = row_line as isize - off;
                if pr >= 0 && (pr as usize) < rows && walked[pr as usize * cols + c] {
                    walked_up = true;
                    break;
                }
            }
            let mut walked_dn = false;
            for off in 1_isize..=3 {
                let pr = row_line as isize + off;
                if pr >= 0 && (pr as usize) < rows && walked[pr as usize * cols + c] {
                    walked_dn = true;
                    break;
                }
            }
            if walked_up && walked_dn {
                let strength = clamp(0.32 + atten_score * 0.65, 0.0, 1.0);
                let samples = 2 + (atten_score * 5.0).round() as usize;
                return Some(EdgeCell {
                    strength,
                    kind_code: 2,
                    samples,
                    side_dir: 0,
                });
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn eval_vertical_edge(
    col_line: usize,
    r: usize,
    cols: usize,
    rows: usize,
    walk_val: &[f64],
    walked: &[bool],
    stop_vals: &[f64],
    atten_vals: &[f64],
) -> Option<EdgeCell> {
    let b_left = col_line > 0 && walked[r * cols + (col_line - 1)];
    let b_right = col_line < cols && walked[r * cols + col_line];
    let w_left = if col_line > 0 { walk_val[r * cols + (col_line - 1)] } else { 0.0 };
    let w_right = if col_line < cols { walk_val[r * cols + col_line] } else { 0.0 };

    if b_left != b_right {
        let side_dir: i8 = if b_left { 1 } else { -1 };
        let w_in = if b_left { w_left } else { w_right };
        let w_out = if b_left { w_right } else { w_left };
        let contrast = w_in - w_out;
        if contrast < 0.15 {
            return None;
        }
        let walked_c = if b_left { (col_line - 1) as isize } else { col_line as isize };
        let unwalked_c = if b_left { col_line as isize } else { col_line as isize - 1 };
        let step_dir: isize = if b_left { 1 } else { -1 };

        let stop_unwalked = if unwalked_c >= 0 && (unwalked_c as usize) < cols {
            stop_vals[r * cols + unwalked_c as usize]
        } else {
            0.0
        };
        let stop_score = stop_unwalked.max(stop_vals[r * cols + walked_c as usize] * 0.7);

        let atten_unwalked = if unwalked_c >= 0 && (unwalked_c as usize) < cols {
            atten_vals[r * cols + unwalked_c as usize]
        } else {
            0.0
        };
        let atten_score = atten_unwalked.max(atten_vals[r * cols + walked_c as usize] * 0.6);

        let mut is_partition = false;
        for off in 2_isize..=4 {
            let probe_c = walked_c + step_dir * off;
            if probe_c >= 0 && (probe_c as usize) < cols && walked[r * cols + probe_c as usize] {
                is_partition = true;
                break;
            }
        }

        let kind_code = if atten_score >= 0.30 {
            2
        } else if is_partition {
            1
        } else {
            0
        };
        let strength = clamp(contrast * 0.72 + stop_score * 0.38 + atten_score * 0.42, 0.0, 1.0);
        let samples = 1
            + (w_in * 4.0).round() as usize
            + if stop_score >= 0.15 { 2 } else { 0 }
            + if atten_score >= 0.25 { 2 } else { 0 };
        return Some(EdgeCell {
            strength,
            kind_code,
            samples,
            side_dir,
        });
    }

    if !b_left && !b_right && col_line > 0 && col_line < cols && r < rows {
        let atten_score = atten_vals[r * cols + (col_line - 1)].max(atten_vals[r * cols + col_line]);
        if atten_score >= 0.30 {
            let mut walked_left = false;
            for off in 2_isize..=4 {
                let pc = col_line as isize - off;
                if pc >= 0 && (pc as usize) < cols && walked[r * cols + pc as usize] {
                    walked_left = true;
                    break;
                }
            }
            let mut walked_right = false;
            for off in 1_isize..=3 {
                let pc = col_line as isize + off;
                if pc >= 0 && (pc as usize) < cols && walked[r * cols + pc as usize] {
                    walked_right = true;
                    break;
                }
            }
            if walked_left && walked_right {
                let strength = clamp(0.32 + atten_score * 0.65, 0.0, 1.0);
                let samples = 2 + (atten_score * 5.0).round() as usize;
                return Some(EdgeCell {
                    strength,
                    kind_code: 2,
                    samples,
                    side_dir: 0,
                });
            }
        }
    }
    None
}

fn extract_line_segments(
    horiz: bool,
    coord: f64,
    step_m: f64,
    edges: &[Option<EdgeCell>],
    doorways: &[bool],
    walk_samples: usize,
    out: &mut Vec<RawWallSeg>,
) {
    let n = edges.len();
    if n < 2 {
        return;
    }

    // Bridge single-cell unwalked notches along collinear runs without crossing walked doorways.
    let mut bridged = edges.to_vec();
    for i in 1..(n - 1) {
        if bridged[i].is_none() && !doorways[i] {
            if let (Some(left), Some(right)) = (edges[i - 1], edges[i + 1]) {
                if left.side_dir == right.side_dir || left.side_dir == 0 || right.side_dir == 0 {
                    let sd = if left.side_dir != 0 { left.side_dir } else { right.side_dir };
                    bridged[i] = Some(EdgeCell {
                        strength: (left.strength + right.strength) * 0.42,
                        kind_code: left.kind_code.max(right.kind_code),
                        samples: 1,
                        side_dir: sd,
                    });
                }
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        let Some(first) = bridged[i] else {
            i += 1;
            continue;
        };
        let start_idx = i;
        let mut run_dir = first.side_dir;
        let mut str_sum = first.strength;
        let mut samp_sum = first.samples;
        let mut n_atten = usize::from(first.kind_code == 2);
        let mut n_part = usize::from(first.kind_code == 1);
        i += 1;

        while i < n {
            let Some(e) = bridged[i] else {
                break;
            };
            if run_dir != 0 && e.side_dir != 0 && run_dir != e.side_dir {
                break;
            }
            if run_dir == 0 {
                run_dir = e.side_dir;
            }
            str_sum += e.strength;
            samp_sum += e.samples;
            if e.kind_code == 2 {
                n_atten += 1;
            } else if e.kind_code == 1 {
                n_part += 1;
            }
            i += 1;
        }

        let run_len = i - start_idx;
        if run_len < 2 {
            continue;
        }
        let start_m = start_idx as f64 * step_m;
        let end_m = i as f64 * step_m;
        let seg_len_m = end_m - start_m;
        let avg_strength = str_sum / run_len as f64;
        let kind_code = if n_atten >= 2 || n_atten * 2 >= run_len {
            2
        } else if n_part >= 2 || n_part * 2 >= run_len {
            1
        } else {
            0
        };
        let length_factor = clamp((seg_len_m - 0.6) / 3.0, 0.10, 1.0);
        let coverage_factor = clamp(walk_samples as f64 / 45.0, 0.20, 1.0);
        let kind_bonus = match kind_code {
            2 => 0.10,
            1 => 0.08,
            _ => 0.0,
        };
        let confidence = clamp(
            0.18 + avg_strength * 0.38 + length_factor * 0.22 + coverage_factor * 0.18 + kind_bonus,
            0.25,
            0.98,
        );
        out.push(RawWallSeg {
            horiz,
            coord,
            start: start_m,
            end: end_m,
            confidence,
            kind_code,
            samples: samp_sum.max(1),
            side_dir: run_dir,
        });
    }
}

fn dedup_raw_walls(mut raw: Vec<RawWallSeg>, cell_w: f64, cell_h: f64) -> Vec<RawWallSeg> {
    raw.sort_by(|a, b| {
        let sa = a.confidence * (a.end - a.start).max(0.1).sqrt();
        let sb = b.confidence * (b.end - b.start).max(0.1).sqrt();
        sb.total_cmp(&sa)
            .then_with(|| a.horiz.cmp(&b.horiz))
            .then_with(|| a.coord.total_cmp(&b.coord))
            .then_with(|| a.start.total_cmp(&b.start))
    });

    let mut merged: Vec<RawWallSeg> = Vec::new();
    for seg in raw {
        let cell_perp = if seg.horiz { cell_h } else { cell_w };
        let mut matched_idx: Option<usize> = None;
        let mut merge_mode: u8 = 0; // 1 = divider collapse, 2 = touch merge, 3 = overlap dedup
        for (idx, kept) in merged.iter().enumerate() {
            if kept.horiz != seg.horiz {
                continue;
            }
            let perp_diff = (kept.coord - seg.coord).abs();
            let ov = kept.end.min(seg.end) - kept.start.max(seg.start);
            let min_len = (kept.end - kept.start).min(seg.end - seg.start).max(0.1);

            // Collapse opposite faces of a narrow unwalked divider strip (1..2 cells thick)
            // onto a single centerline partition wall; never collapse across a walked corridor.
            if kept.side_dir != 0
                && seg.side_dir != 0
                && kept.side_dir == -seg.side_dir
                && (seg.coord - kept.coord) * (kept.side_dir as f64) > 0.0
                && perp_diff <= 2.1 * cell_perp
                && ov >= 0.45 * min_len
            {
                matched_idx = Some(idx);
                merge_mode = 1;
                break;
            }

            if perp_diff > 1.25 * cell_perp {
                continue;
            }

            if ov >= 0.45 * min_len
                && (kept.side_dir == 0 || seg.side_dir == 0 || kept.side_dir == seg.side_dir)
            {
                matched_idx = Some(idx);
                merge_mode = 3;
                break;
            }

            // Merge 1-cell stairstepped collinear segments on the same side when they touch end-to-end.
            if kept.side_dir != 0
                && kept.side_dir == seg.side_dir
                && perp_diff <= 1.05 * cell_perp
                && ov >= -0.05
            {
                matched_idx = Some(idx);
                merge_mode = 2;
                break;
            }
        }
        if let Some(idx) = matched_idx {
            let kept = &mut merged[idx];
            if merge_mode == 1 {
                kept.coord = 0.5 * (kept.coord + seg.coord);
                kept.start = kept.start.min(seg.start);
                kept.end = kept.end.max(seg.end);
                kept.side_dir = 0;
                if kept.kind_code == 0 {
                    kept.kind_code = 1;
                }
                if seg.kind_code == 2 {
                    kept.kind_code = 2;
                }
                kept.confidence = clamp(kept.confidence.max(seg.confidence) + 0.06, 0.25, 0.98);
                kept.samples += seg.samples;
            } else if merge_mode == 2 {
                let lk = (kept.end - kept.start).max(0.1);
                let ls = (seg.end - seg.start).max(0.1);
                kept.coord = (kept.coord * lk + seg.coord * ls) / (lk + ls);
                kept.start = kept.start.min(seg.start);
                kept.end = kept.end.max(seg.end);
                if seg.kind_code > kept.kind_code {
                    kept.kind_code = seg.kind_code;
                }
                kept.confidence = clamp(kept.confidence.max(seg.confidence) + 0.04, 0.25, 0.98);
                kept.samples += seg.samples;
            } else {
                if seg.kind_code == 2 {
                    kept.kind_code = 2;
                }
                kept.confidence = clamp(kept.confidence.max(seg.confidence) + 0.03, 0.25, 0.98);
                kept.samples += (seg.samples / 2).max(1);
            }
        } else {
            merged.push(seg);
        }
    }
    merged
}

fn wall_walked_through(
    w: &InferredWall,
    cols: usize,
    rows: usize,
    cell_w: f64,
    cell_h: f64,
    walked: &[bool],
) -> bool {
    let horiz = (w.y1 - w.y2).abs() <= (w.x1 - w.x2).abs();
    if horiz {
        let row_line = (w.y1 / cell_h).round() as isize;
        if row_line <= 0 || row_line >= rows as isize {
            return false;
        }
        let rl = row_line as usize;
        let c_start = ((w.x1.min(w.x2) / cell_w).floor() as isize).clamp(0, cols as isize - 1) as usize;
        let c_end = ((w.x1.max(w.x2) / cell_w).ceil() as isize).clamp(0, cols as isize) as usize;
        let mut total = 0usize;
        let mut both = 0usize;
        for c in c_start..c_end {
            total += 1;
            if walked[(rl - 1) * cols + c] && walked[rl * cols + c] {
                both += 1;
            }
        }
        total > 0 && both * 10 >= total * 4
    } else {
        let col_line = (w.x1 / cell_w).round() as isize;
        if col_line <= 0 || col_line >= cols as isize {
            return false;
        }
        let cl = col_line as usize;
        let r_start = ((w.y1.min(w.y2) / cell_h).floor() as isize).clamp(0, rows as isize - 1) as usize;
        let r_end = ((w.y1.max(w.y2) / cell_h).ceil() as isize).clamp(0, rows as isize) as usize;
        let mut total = 0usize;
        let mut both = 0usize;
        for r in r_start..r_end {
            total += 1;
            if walked[r * cols + (cl - 1)] && walked[r * cols + cl] {
                both += 1;
            }
        }
        total > 0 && both * 10 >= total * 4
    }
}

fn wall_overlaps_any(w: &InferredWall, others: &[InferredWall], perp_tol: f64) -> bool {
    let wdx = w.x2 - w.x1;
    let wdy = w.y2 - w.y1;
    let wlen = wdx.hypot(wdy);
    if wlen < 1e-6 {
        return false;
    }
    let ux = wdx / wlen;
    let uy = wdy / wlen;
    for o in others {
        let odx = o.x2 - o.x1;
        let ody = o.y2 - o.y1;
        let olen = odx.hypot(ody);
        if olen < 1e-6 {
            continue;
        }
        let cos_angle = ((ux * odx + uy * ody) / olen).abs();
        if cos_angle < 0.92 {
            continue;
        }
        // Perpendicular distance of segment o endpoints to segment w's supporting line.
        let perp1 = ((o.x1 - w.x1) * (-uy) + (o.y1 - w.y1) * ux).abs();
        let perp2 = ((o.x2 - w.x1) * (-uy) + (o.y2 - w.y1) * ux).abs();
        if perp1.max(perp2) > perp_tol {
            continue;
        }
        // 1D overlap along segment w's unit direction.
        let p1 = (o.x1 - w.x1) * ux + (o.y1 - w.y1) * uy;
        let p2 = (o.x2 - w.x1) * ux + (o.y2 - w.y1) * uy;
        let os = p1.min(p2);
        let oe = p1.max(p2);
        let ov = wlen.min(oe) - 0.0_f64.max(os);
        let min_len = wlen.min(olen).max(0.1);
        if ov >= 0.45 * min_len {
            return true;
        }
    }
    false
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
    let bytes = bssid.as_bytes();
    if bytes.len() != 17 {
        return None;
    }
    for (i, &c) in bytes.iter().enumerate() {
        if i % 3 == 2 {
            if c != b':' {
                return None;
            }
        } else if !c.is_ascii_hexdigit() {
            return None;
        }
    }
    Some(bssid[..8].to_ascii_lowercase())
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
                trail_retention_min: 10,
                wall_inference: WallInferenceConfig::default(),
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
                last_seen_ms: t0 - 2 * 60 * 1000,
                trail: vec![
                    Point2D { x: 3.0, y: 3.0, ts_ms: t0 - 5 * 60 * 1000 }, // 5m old (kept)
                    Point2D { x: 4.0, y: 4.0, ts_ms: t0 - 2 * 60 * 1000 }, // 2m old (kept)
                ],
                densepose: DensePoseState::default_for_id("target-99"),
            });
            inner.faded_trails.push(FadedTrail {
                id: "target-98".into(),
                label: "Target 98".into(),
                x: 2.0,
                y: 2.0,
                z: 1.2,
                layer: "room".into(),
                method: "rti".into(),
                last_seen_ms: t0 - 11 * 60 * 1000,
                trail: vec![
                    Point2D { x: 1.0, y: 1.0, ts_ms: t0 - 12 * 60 * 1000 }, // 12m old (expired)
                    Point2D { x: 2.0, y: 2.0, ts_ms: t0 - 11 * 60 * 1000 }, // 11m old (expired)
                ],
                densepose: DensePoseState::default_for_id("target-98"),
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
        // Cap mapped mesh nodes to 7 so distant AP #8 remains unmapped for this test.
        m.update_mesh_config(None, Some(7), None, None, None);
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
                        rssi: -37.5 + jitter,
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
        // Band-aware Friis calibration: -37.5 dBm on 2.4 GHz (2437 MHz, +6.55 dB vs 5180 MHz) matches -44 dBm on 5 GHz.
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
                    rssi: -37.5 + dip,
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

    fn synth_two_room_frame(
        ts_ms: i64,
        fp: &Floorplan,
        walkers: &[(f64, f64, f64)],
        phase: f64,
    ) -> SignalFrame {
        let aps: Vec<&Anchor> = fp.anchors.iter().filter(|a| a.role != "sensor").collect();
        let sensors: Vec<&Anchor> = fp.anchors.iter().filter(|a| a.role == "sensor").collect();
        let mut samples = Vec::new();
        for (ai, ap) in aps.iter().enumerate() {
            for (si, rx) in sensors.iter().enumerate() {
                let d = dist(ap.x, ap.y, rx.x, rx.y);
                let wloss = wall_attenuation_along_ray(ap.x, ap.y, rx.x, rx.y, &fp.walls);
                let mut rssi = predict_rssi(ap.tx_power_1m, fp.calibration.path_loss_exponent, d, wloss);
                let mut body_drop = 0.0;
                let mut doppler = 0.0;
                for &(wx, wy, spd) in walkers {
                    let ex = fresnel_excess_path(ap.x, ap.y, rx.x, rx.y, wx, wy);
                    let inf = (-ex / 0.30).exp();
                    if inf > 0.05 && spd > 0.05 {
                        body_drop += inf * (5.5 + 2.0 * (phase + (ai + si) as f64).sin().abs());
                        doppler += inf * spd;
                    }
                }
                rssi = clamp(rssi - body_drop, -98.0, -20.0);
                let csi: Vec<f64> = (0..8)
                    .map(|k| {
                        let base = 22.0 + (k as f64) * 0.4;
                        let dyn_mod = doppler * 6.5 * ((k as f64) * 1.1 + phase).sin();
                        round2((base + dyn_mod).max(1.0))
                    })
                    .collect();
                samples.push(SignalSample {
                    source_node: rx.node_id.clone(),
                    bssid: ap.bssid.clone(),
                    ssid: ap.label.clone(),
                    channel: 36 + (ai as i32) * 8,
                    freq_mhz: 5180 + (ai as i32) * 40,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: round1(rssi),
                    noise: -95.0,
                    link_quality: 0.8,
                    csi,
                });
            }
        }
        SignalFrame {
            timestamp_ms: ts_ms,
            source_mode: SourceMode::Simulator,
            interface: "sim0".into(),
            samples,
        }
    }

    #[test]
    fn test_movement_wall_inference_calm_active_and_reset() {
        let mut fp = test_floorplan();
        fp.anchors.push(Anchor {
            id: "rx3".into(),
            label: "Node-East".into(),
            role: "sensor".into(),
            bssid: String::new(),
            node_id: "node-3".into(),
            x: 9.0,
            y: 7.0,
            tx_power_1m: 0.0,
        });
        fp.anchors.push(Anchor {
            id: "ap3".into(),
            label: "AP-Center".into(),
            role: "ap".into(),
            bssid: "aa:bb:cc:00:00:03".into(),
            node_id: String::new(),
            x: 5.0,
            y: 1.0,
            tx_power_1m: -38.0,
        });

        let m = Mapper::new(fp.clone());
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 1. Calm idle frames must produce 0 inferred_walls (even with static wall attenuation).
        for i in 0..12 {
            m.process_frame(synth_two_room_frame(t0 + i * 150, &fp, &[], 0.0));
        }
        let calm = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm.motion_state, "calm");
        assert!(
            calm.inferred_walls.is_empty(),
            "expected 0 inferred_walls during calm idle, got {:?}",
            calm.inferred_walls
        );
        let calm_json = calm.to_json().to_json_string();
        assert!(
            calm_json.contains("\"inferred_walls\":[]"),
            "expected empty JSON array for calm inferred_walls"
        );

        // 2. Multi-frame target movement inside both rooms separated by x=5 divider.
        let path_west = [
            (2.0, 2.2),
            (3.6, 2.2),
            (4.0, 3.8),
            (3.8, 5.6),
            (2.0, 5.6),
            (1.8, 3.8),
        ];
        let path_east = [
            (6.2, 2.2),
            (8.0, 2.2),
            (8.2, 4.0),
            (8.0, 5.8),
            (6.2, 5.6),
            (6.0, 3.8),
        ];
        for i in 0..36 {
            let p1 = path_west[i % path_west.len()];
            let p2 = path_east[i % path_east.len()];
            let frame = synth_two_room_frame(
                t0 + (12 + i as i64) * 150,
                &fp,
                &[(p1.0, p1.1, 1.2), (p2.0, p2.1, 1.2)],
                i as f64 * 0.9,
            );
            m.process_frame(frame);
        }

        let moved = m.snapshot(cs.clone(), ss.clone());
        assert!(
            !moved.inferred_walls.is_empty(),
            "expected non-empty inferred_walls after sustained movement"
        );
        assert!(
            moved.inferred_walls.len() <= 12,
            "expected inferred_walls capped at 12, got {}",
            moved.inferred_walls.len()
        );
        for w in &moved.inferred_walls {
            assert!(!w.id.is_empty());
            assert!(w.x1 >= 0.0 && w.x1 <= fp.width_m && w.x2 >= 0.0 && w.x2 <= fp.width_m);
            assert!(w.y1 >= 0.0 && w.y1 <= fp.height_m && w.y2 >= 0.0 && w.y2 <= fp.height_m);
            let axis_aligned = (w.x1 - w.x2).abs() < 1e-6 || (w.y1 - w.y2).abs() < 1e-6;
            assert!(axis_aligned, "wall {:?} must be axis-aligned", w);
            assert!(dist(w.x1, w.y1, w.x2, w.y2) >= 0.60, "wall {:?} too short", w);
            assert!(
                (0.25..=1.0).contains(&w.confidence),
                "confidence out of range: {:?}",
                w
            );
            assert!(
                matches!(w.kind.as_str(), "boundary" | "partition" | "attenuation"),
                "unexpected wall kind: {:?}",
                w
            );
            assert!(w.samples >= 1, "samples must be >= 1: {:?}", w);
        }

        let moved_json = moved.to_json().to_json_string();
        for key in ["\"inferred_walls\"", "\"x1\"", "\"y1\"", "\"x2\"", "\"y2\"", "\"confidence\"", "\"kind\"", "\"samples\""] {
            assert!(moved_json.contains(key), "missing key {key} in snapshot JSON");
        }

        // 3. Walls remain stable for several calm frames after movement stops.
        for i in 0..5 {
            m.process_frame(synth_two_room_frame(t0 + (48 + i) * 150, &fp, &[], 0.0));
        }
        let settled = m.snapshot(cs.clone(), ss.clone());
        assert!(
            !settled.inferred_walls.is_empty(),
            "inferred_walls should persist stably after movement pauses"
        );

        // 4. start_calibration() clears inferred_walls immediately.
        m.start_calibration(3000);
        let cal_snap = m.snapshot(cs.clone(), ss.clone());
        assert!(
            cal_snap.inferred_walls.is_empty(),
            "start_calibration must clear inferred_walls"
        );

        // 5. reset_signals() clears inferred_walls immediately on a fresh run (2 walkers, 5s @ 1.0x speed).
        let m2 = Mapper::new(crate::store::preset_floorplan("room"));
        let room_fp = m2.get_floorplan();
        let sim = crate::capture::SimulatorController::new();
        sim.update_controls(Some(false), Some(true), Some(1.0), Some(2));
        for i in 0..40 {
            let fr = sim.step_and_synthesize(t0 + i * 125, 0.125, &room_fp);
            m2.process_frame(fr);
        }
        let sim_snap = m2.snapshot(cs.clone(), ss.clone());
        assert!(
            !sim_snap.inferred_walls.is_empty(),
            "expected simulator 2-walker 5s run to infer walls"
        );
        for w in &sim_snap.inferred_walls {
            assert!((0.25..=1.0).contains(&w.confidence));
            assert!(w.x1 >= 0.0 && w.x1 <= room_fp.width_m && w.x2 >= 0.0 && w.x2 <= room_fp.width_m);
            assert!(w.y1 >= 0.0 && w.y1 <= room_fp.height_m && w.y2 >= 0.0 && w.y2 <= room_fp.height_m);
        }
        m2.reset_signals();
        let reset_snap = m2.snapshot(cs, ss);
        assert!(
            reset_snap.inferred_walls.is_empty(),
            "reset_signals must clear inferred_walls"
        );
    }

    #[test]
    fn test_inferred_interior_partition_and_rf_attenuation_wall() {
        let fp = Floorplan {
            name: "Two Separated Rooms".into(),
            width_m: 12.0,
            height_m: 8.0,
            rooms: vec![
                Room { id: "r1".into(), name: "West Room".into(), x: 0.0, y: 0.0, w: 6.0, h: 8.0, color: "#0ea5e9".into() },
                Room { id: "r2".into(), name: "East Room".into(), x: 6.0, y: 0.0, w: 6.0, h: 8.0, color: "#10b981".into() },
            ],
            walls: vec![Wall {
                id: "w-div".into(),
                x1: 6.0,
                y1: 0.0,
                x2: 6.0,
                y2: 8.0,
                material: "concrete".into(),
                attenuation_db: 12.0,
            }],
            anchors: vec![
                Anchor { id: "ap-w".into(), label: "AP-West".into(), role: "ap".into(), bssid: "aa:bb:cc:10:00:01".into(), node_id: String::new(), x: 1.2, y: 1.2, tx_power_1m: -38.0 },
                Anchor { id: "ap-e".into(), label: "AP-East".into(), role: "ap".into(), bssid: "aa:bb:cc:10:00:02".into(), node_id: String::new(), x: 10.8, y: 1.2, tx_power_1m: -38.0 },
                Anchor { id: "rx-w1".into(), label: "RX-W1".into(), role: "sensor".into(), bssid: String::new(), node_id: "rx-w1".into(), x: 1.2, y: 6.8, tx_power_1m: 0.0 },
                Anchor { id: "rx-w2".into(), label: "RX-W2".into(), role: "sensor".into(), bssid: String::new(), node_id: "rx-w2".into(), x: 4.0, y: 6.8, tx_power_1m: 0.0 },
                Anchor { id: "rx-e1".into(), label: "RX-E1".into(), role: "sensor".into(), bssid: String::new(), node_id: "rx-e1".into(), x: 10.8, y: 6.8, tx_power_1m: 0.0 },
                Anchor { id: "rx-e2".into(), label: "RX-E2".into(), role: "sensor".into(), bssid: String::new(), node_id: "rx-e2".into(), x: 8.0, y: 6.8, tx_power_1m: 0.0 },
            ],
            fingerprints: Vec::new(),
            calibration: CalibrationConfig {
                path_loss_exponent: 2.6,
                default_tx_power_1m: -38.0,
                motion_threshold: 0.25,
                baseline_alpha: 0.01,
                grid_resolution_m: 0.5,
                trail_retention_min: 10,
                wall_inference: WallInferenceConfig::default(),
            },
            updated_at_ms: now_ms(),
        };

        let m = Mapper::new(fp.clone());
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Calm baseline first (must infer 0 walls even with 12 dB cross-wall attenuation).
        for i in 0..10 {
            m.process_frame(synth_two_room_frame(t0 + i * 150, &fp, &[], 0.0));
        }
        assert!(m.snapshot(cs.clone(), ss.clone()).inferred_walls.is_empty());

        // Walk in West Room, then walk in East Room, without crossing the x=6 divider.
        let west_pts = [(2.0, 2.0), (3.4, 2.6), (3.6, 5.2), (2.2, 5.8), (1.8, 3.8)];
        let east_pts = [(8.6, 2.0), (10.0, 2.6), (10.2, 5.2), (8.8, 5.8), (8.4, 3.8)];
        for i in 0..24 {
            let pw = west_pts[i % west_pts.len()];
            m.process_frame(synth_two_room_frame(
                t0 + (10 + i as i64) * 150,
                &fp,
                &[(pw.0, pw.1, 1.2)],
                i as f64 * 0.85,
            ));
        }
        for i in 0..24 {
            let pe = east_pts[i % east_pts.len()];
            m.process_frame(synth_two_room_frame(
                t0 + (34 + i as i64) * 150,
                &fp,
                &[(pe.0, pe.1, 1.2)],
                i as f64 * 0.85,
            ));
        }

        let snap = m.snapshot(cs, ss);
        assert!(!snap.inferred_walls.is_empty());
        let has_divider = snap.inferred_walls.iter().any(|w| {
            (w.kind == "partition" || w.kind == "attenuation")
                && (w.x1 - w.x2).abs() < 1e-6
                && w.x1 >= 3.5
                && w.x1 <= 8.5
        });
        assert!(
            has_divider,
            "expected an inferred vertical partition/attenuation wall near the x=6 divider, got {:?}",
            snap.inferred_walls
        );
    }

    #[test]
    fn test_target_reacquires_original_identity_after_long_pause() {
        let fp = crate::store::preset_floorplan("room");
        let m = Mapper::new(fp);
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        let make_frame = |ts_ms: i64, rssi_delta: f64| SignalFrame {
            timestamp_ms: ts_ms,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![
                SignalSample {
                    source_node: "local".into(),
                    bssid: "5a:04:4f:23:ff:4d".into(),
                    ssid: "HomeMesh (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    rssi: -44.0 + rssi_delta,
                    noise: -95.0,
                    link_quality: 0.9,
                    csi: Vec::new(),
                    ..Default::default()
                },
                SignalSample {
                    source_node: "local".into(),
                    bssid: "5a:04:4f:23:ff:4e".into(),
                    ssid: "HomeMesh".into(),
                    channel: 36,
                    freq_mhz: 5180,
                    rssi: -52.0 + rssi_delta * 0.65,
                    noise: -95.0,
                    link_quality: 0.75,
                    csi: Vec::new(),
                    ..Default::default()
                },
            ],
        };

        // 1. Calm baseline -> 0 targets.
        for i in 0..8 {
            let jitter = if i % 2 == 0 { 0.0 } else { -0.4 };
            m.process_frame(make_frame(t0 + i * 250, jitter));
        }
        assert!(m.snapshot(cs.clone(), ss.clone()).targets.is_empty());

        // 2. Movement begins -> creates original target-1.
        for i in 0..10 {
            let drop = if i % 2 == 0 { -4.5 } else { -7.0 };
            m.process_frame(make_frame(t0 + (8 + i) * 250, drop));
        }
        let s1 = m.snapshot(cs.clone(), ss.clone());
        let active1: Vec<_> = s1.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active1.len(), 1, "expected 1 active target initially, got {:?}", s1.targets);
        let orig_id = active1[0].id.clone();
        let orig_label = active1[0].label.clone();
        assert_eq!(orig_id, "target-1");

        // 3. Target stops moving for ~7s -> archives cleanly (0 active, target-1 archived trail retained).
        let t_pause = t0 + 18 * 250;
        for i in 0..30 {
            m.process_frame(make_frame(t_pause + i * 250, 0.0));
        }
        let s_paused = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(
            s_paused.targets.iter().filter(|t| t.active).count(),
            0,
            "expected 0 active targets while paused, got {:?}",
            s_paused.targets
        );
        assert!(
            s_paused.targets.iter().any(|t| t.id == orig_id && !t.active),
            "expected archived target-1 trail during short pause, got {:?}",
            s_paused.targets
        );

        // 4. Target starts moving again -> MUST keep original target-1 (no target-2, no duplicate).
        let t_resume1 = t_pause + 30 * 250;
        for i in 0..10 {
            let drop = if i % 2 == 0 { -4.5 } else { -7.5 };
            m.process_frame(make_frame(t_resume1 + i * 250, drop));
        }
        let s_res1 = m.snapshot(cs.clone(), ss.clone());
        let active_res1: Vec<_> = s_res1.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active_res1.len(), 1, "expected 1 active target on resume, got {:?}", s_res1.targets);
        assert_eq!(active_res1[0].id, orig_id, "must keep original target id after pause");
        assert_eq!(active_res1[0].label, orig_label, "must keep original target label after pause");
        assert_eq!(
            s_res1.targets.iter().filter(|t| t.id == orig_id).count(),
            1,
            "must not duplicate archived entry for reactivated target"
        );

        // 5. Target stops for a LONG period (30 minutes, past 10m trail fade) and starts moving again.
        let t_pause2 = t_resume1 + 10 * 250;
        for i in 0..30 {
            m.process_frame(make_frame(t_pause2 + i * 250, 0.0));
        }
        let t_long_later = t_pause2 + 30 * 60 * 1000;
        // One calm tick at +30m expires the old 10m trail from display while keeping resting identity.
        m.process_frame(make_frame(t_long_later, 0.0));
        {
            let inner = m.inner.read().unwrap();
            assert!(!inner.faded_trails.is_empty(), "resting target identity must survive 30m pause");
            assert!(inner.faded_trails[0].trail.is_empty(), "visible trail points >10m should be pruned");
        }
        // Movement starts again at +30m -> MUST still resume original target-1 (never target-2)!
        for i in 1..=10 {
            let drop = if i % 2 == 0 { -5.0 } else { -7.8 };
            m.process_frame(make_frame(t_long_later + i * 250, drop));
        }
        let s_long = m.snapshot(cs, ss);
        let active_long: Vec<_> = s_long.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active_long.len(), 1, "expected 1 active target after 30m pause, got {:?}", s_long.targets);
        assert_eq!(
            active_long[0].id, orig_id,
            "target restarting after 30m pause must keep original id {}, got {:?}",
            orig_id, active_long[0]
        );
        assert_eq!(
            m.inner.read().unwrap().next_target_seq,
            1,
            "must never mint target-2 when original target resumes after long pause"
        );
    }

    #[test]
    fn test_custom_trail_retention_timeframe_default_10m_max_60m() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Default is 10 minutes.
        assert_eq!(m.snapshot(cs.clone(), ss.clone()).trail_retention_min, 10);

        // Inject a 25-minute-old archived trail.
        {
            let mut inner = m.inner.write().unwrap();
            inner.faded_trails.push(FadedTrail {
                id: "target-7".into(),
                label: "Target 7".into(),
                x: 4.0,
                y: 4.0,
                z: 1.2,
                layer: "room".into(),
                method: "rti".into(),
                last_seen_ms: t0 - 25 * 60 * 1000,
                trail: vec![
                    Point2D { x: 3.0, y: 3.0, ts_ms: t0 - 26 * 60 * 1000 },
                    Point2D { x: 4.0, y: 4.0, ts_ms: t0 - 25 * 60 * 1000 },
                ],
                densepose: DensePoseState::default_for_id("target-7"),
            });
        }

        // Hidden at default 10m window.
        assert!(!m.snapshot(cs.clone(), ss.clone()).targets.iter().any(|t| t.id == "target-7"));

        // Raise to 35m -> 25-minute-old trail becomes visible.
        m.update_calibration(None, None, Some(35));
        let snap35 = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap35.trail_retention_min, 35);
        assert!(snap35.targets.iter().any(|t| t.id == "target-7" && !t.active && t.trail.len() == 2));

        // Values above 60m clamp to 60m max; values below 1m clamp to 1m.
        m.update_calibration(None, None, Some(120));
        assert_eq!(m.snapshot(cs.clone(), ss.clone()).trail_retention_min, 60);
        m.update_calibration(None, None, Some(0));
        assert_eq!(m.snapshot(cs, ss).trail_retention_min, 1);
    }

    #[test]
    fn test_floorplan_sanitization_and_trail_thinning() {
        let mut fp = crate::store::preset_floorplan("room");
        fp.name = "My\x00Room\n<script>".into();
        fp.rooms.push(crate::model::Room {
            id: "bad-nan".into(),
            name: "Bad".into(),
            x: f64::NAN,
            y: 1.0,
            w: 2.0,
            h: 2.0,
            color: "#ffffff".into(),
        });
        fp.rooms.push(crate::model::Room {
            id: "xss-col".into(),
            name: "Ctrl\x07Name".into(),
            x: 1.0,
            y: 1.0,
            w: 3.0,
            h: 3.0,
            color: "red;background:url(evil)".into(),
        });
        fp.walls.push(crate::model::Wall {
            id: "w-evil".into(),
            x1: 0.0,
            y1: 0.0,
            x2: 5.0,
            y2: 5.0,
            material: "unobtainium<script>".into(),
            attenuation_db: 999.0,
        });

        let m = Mapper::new(fp);
        let out = m.get_floorplan();
        assert!(!out.name.contains('\0') && !out.name.contains('\n'));
        assert!(out.rooms.iter().all(|r| r.id != "bad-nan"), "NaN room must be dropped");
        let xss_room = out.rooms.iter().find(|r| r.id == "xss-col").expect("sanitized room");
        assert_eq!(xss_room.name, "CtrlName");
        assert_eq!(xss_room.color, "#06b6d4", "non-hex color must fall back to safe hex");
        let evil_wall = out.walls.iter().find(|w| w.id == "w-evil").expect("sanitized wall");
        assert_eq!(evil_wall.material, "drywall");
        assert_eq!(evil_wall.attenuation_db, 40.0);

        // Verify trail thinning bounds long 60m trails while keeping start and newest points.
        let mut pts = Vec::new();
        for i in 0..1500 {
            pts.push(Point2D {
                x: (i as f64) * 0.01,
                y: 2.0,
                ts_ms: 1_000_000 + i * 1000,
            });
        }
        thin_trail(&mut pts, MAX_TRAIL_POINTS);
        assert!(pts.len() <= MAX_TRAIL_POINTS, "thinned len {} exceeded cap", pts.len());
        assert_eq!(pts[0].ts_ms, 1_000_000, "start point should be preserved");
        assert_eq!(pts.last().unwrap().ts_ms, 1_000_000 + 1499 * 1000, "latest point should be preserved");
    }

    #[test]
    fn test_macos_m1_quantized_rssi_movement_and_low_threshold() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 1. Calm MacBook Pro M1 CoreWLAN 5 GHz (Ch161, -37 dBm) with occasional +/-1 dB quantization flicker.
        let calm_seq = [-37.0, -37.0, -37.0, -38.0, -37.0, -37.0, -37.0, -37.0];
        for (i, &rssi) in calm_seq.iter().enumerate() {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + (i as i64) * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![
                    SignalSample {
                        source_node: "local".into(),
                        bssid: "mac:en0:connected:5g:ch161".into(),
                        ssid: "loudest (connected)".into(),
                        channel: 161,
                        freq_mhz: 5805,
                        wifi_gen: "Wi-Fi 6".into(),
                        rssi,
                        noise: -90.0,
                        link_quality: 0.95,
                        csi: Vec::new(),
                    },
                    SignalSample {
                        source_node: "local".into(),
                        bssid: "mac:5g:ch161:1".into(),
                        ssid: "loudest (Mesh Ch161)".into(),
                        channel: 161,
                        freq_mhz: 5805,
                        wifi_gen: "Wi-Fi 6".into(),
                        rssi: -46.0,
                        noise: -90.0,
                        link_quality: 0.85,
                        csi: Vec::new(),
                    },
                ],
            });
        }
        let calm = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(calm.motion_state, "calm", "idle +/-1 dB M1 flicker must stay calm: {}", calm.motion_index);
        assert!(calm.targets.is_empty());

        // 2. Realistic MacBook Pro M1 2 dBm human movement (-37 -> -39) must trigger active movement + target at default 0.26 threshold.
        let walk_seq = [-38.0, -39.0, -39.0, -38.0, -39.0, -39.0];
        for (i, &rssi) in walk_seq.iter().enumerate() {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + 2000 + (i as i64) * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:5g:ch161".into(),
                    ssid: "loudest (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi,
                    noise: -90.0,
                    link_quality: 0.92,
                    csi: Vec::new(),
                }],
            });
        }
        let walk = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(
            walk.motion_state, "active",
            "expected active movement on M1 2 dBm shift, got {} (index={})",
            walk.motion_state, walk.motion_index
        );
        assert!(
            walk.targets.iter().any(|t| t.active),
            "expected active target on M1 2 dBm shift, got {:?}",
            walk.targets
        );

        // 3. Ultra-subtle 1 dBm sustained shift at low threshold (0.06, below legacy 0.10 floor) must also trigger active + target.
        let m2 = Mapper::new(crate::store::preset_floorplan("room"));
        m2.update_calibration(Some(0.06), None, None);
        for i in 0..6 {
            m2.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:5g:ch161".into(),
                    ssid: "loudest (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: -37.0,
                    noise: -90.0,
                    link_quality: 0.95,
                    csi: Vec::new(),
                }],
            });
        }
        for i in 6..12 {
            m2.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:5g:ch161".into(),
                    ssid: "loudest (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: -38.0,
                    noise: -90.0,
                    link_quality: 0.94,
                    csi: Vec::new(),
                }],
            });
        }
        let subtle = m2.snapshot(cs, ss);
        assert_eq!(
            subtle.motion_state, "active",
            "expected active movement at 0.06 threshold on 1 dBm shift, got {} (index={})",
            subtle.motion_state, subtle.motion_index
        );
        assert!(
            subtle.targets.iter().any(|t| t.active),
            "expected active target at 0.06 threshold on 1 dBm shift, got {:?}",
            subtle.targets
        );
    }

    #[test]
    fn test_wall_inference_modes_and_llm_guardrails() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();

        // 1. Default mode MUST be edge detection without LLM.
        let init = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(init.wall_inference.mode, "edge");
        assert_eq!(init.wall_inference.active_source, "edge");

        // Stamp a heavily walked corridor along y = 4.0m (x in 2..8m).
        {
            let mut inner = m.inner.write().unwrap();
            let cols = inner.walk_grid.cols;
            let rows = inner.walk_grid.rows;
            let w = inner.floorplan.width_m;
            let h = inner.floorplan.height_m;
            for c in 0..cols {
                let cx = (c as f64 + 0.5) * (w / cols as f64);
                for r in 0..rows {
                    let cy = (r as f64 + 0.5) * (h / rows as f64);
                    if (2.0..=8.0).contains(&cx) && (cy - 4.0).abs() <= 0.7 {
                        inner.walk_grid.values[r * cols + c] = 0.85;
                    }
                }
            }
            inner.walk_samples = 40;
        }

        // 2. Switch to browser_llm mode and submit both a valid perimeter wall and a hallucinated wall crossing walked space.
        let st = m
            .update_wall_inference_config(Some("browser_llm"), None, None, None, Some(30))
            .expect("switch to browser_llm");
        assert_eq!(st.mode, "browser_llm");
        assert_eq!(st.auto_refine_sec, 30);

        let proposed = vec![
            // Valid wall outside walked corridor (y=1.0m)
            ProposedWall {
                x1: 1.0,
                y1: 1.0,
                x2: 9.0,
                y2: 1.0,
                kind: "boundary".into(),
                material: "concrete".into(),
                confidence: 0.91,
            },
            // Hallucinated wall slicing straight through heavily walked corridor (y=4.0m) -> MUST be rejected
            ProposedWall {
                x1: 2.0,
                y1: 4.0,
                x2: 8.0,
                y2: 4.0,
                kind: "partition".into(),
                material: "drywall".into(),
                confidence: 0.88,
            },
            // Too short (< 0.6m) -> MUST be rejected
            ProposedWall {
                x1: 1.0,
                y1: 8.0,
                x2: 1.2,
                y2: 8.0,
                kind: "partition".into(),
                material: "wood".into(),
                confidence: 0.7,
            },
        ];

        let (accepted, rejected, after) =
            m.apply_llm_refined_walls("browser_llm", &proposed, "Qwen2.5-3B-Instruct");
        assert_eq!(accepted.len(), 1, "expected exactly 1 valid wall, got {:?}", accepted);
        assert_eq!(rejected, 2, "expected 2 rejected walls (hallucinated + too short)");
        assert_eq!(accepted[0].source, "browser_llm");
        assert_eq!(accepted[0].material, "concrete");
        assert_eq!(after.active_source, "browser_llm");

        let snap = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap.wall_inference.active_source, "browser_llm");
        assert_eq!(snap.inferred_walls.len(), 1);
        assert_eq!(snap.inferred_walls[0].source, "browser_llm");

        // 3. Switching back to edge mode clears LLM walls cleanly and restores edge detection.
        let back = m
            .update_wall_inference_config(Some("edge"), None, None, None, None)
            .expect("switch back to edge");
        assert_eq!(back.mode, "edge");
        assert_eq!(back.active_source, "edge");
        assert_eq!(back.llm_wall_count, 0);

        // 4. Context builder produces compact ASCII grid & prompts.
        let (ctx_json, sys_p, usr_p) = m.build_wall_llm_context();
        assert!(ctx_json.get("ascii_grid").and_then(|v| v.as_arr()).map(|a| !a.is_empty()).unwrap_or(false));
        assert!(sys_p.contains("ONLY valid JSON"));
        assert!(usr_p.contains("Legend: W=walked floor"));
    }

    #[test]
    fn test_engine_security_mac_oui_csi_overflow_and_local_eviction_protection() {
        // 1. Critical SEC-C1 regression: 17-byte UTF-8 BSSID where byte 8 splits a multi-byte char must NEVER panic.
        let evil_bssid = "aa:bb:x\u{00e9}xxxxxxxx";
        assert_eq!(evil_bssid.len(), 17);
        assert!(!evil_bssid.is_char_boundary(8));
        assert_eq!(mac_oui(evil_bssid), None);
        assert_eq!(mac_oui("AA:BB:CC:11:22:33"), Some("aa:bb:cc".into()));

        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 2. Seed a trusted local Wi-Fi AP, then send adversarial non-ASCII BSSID + extreme 1e300 CSI amplitudes.
        m.process_frame(SignalFrame {
            timestamp_ms: t0,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![SignalSample {
                source_node: "local".into(),
                bssid: "aa:bb:cc:11:22:01".into(),
                ssid: "TrustedRouter (connected)".into(),
                channel: 36,
                freq_mhz: 5180,
                wifi_gen: "Wi-Fi 6".into(),
                rssi: -46.0,
                noise: -95.0,
                link_quality: 0.9,
                csi: Vec::new(),
            }],
        });

        m.process_frame(SignalFrame {
            timestamp_ms: t0 + 100,
            source_mode: SourceMode::UdpCsi,
            interface: "udp".into(),
            samples: vec![SignalSample {
                source_node: "ext-attacker".into(),
                bssid: evil_bssid.into(),
                ssid: "Evil".into(),
                channel: 6,
                freq_mhz: 2437,
                wifi_gen: "Wi-Fi 99".into(),
                rssi: -52.0,
                noise: -95.0,
                link_quality: 0.8,
                csi: vec![1e200, 1e308, 25.0],
            }],
        });

        let snap = m.snapshot(cs.clone(), ss.clone());
        assert!(snap.motion_index.is_finite(), "motion_index must remain finite after extreme CSI");
        for s in &snap.signals {
            assert!(s.motion_score.is_finite(), "signal motion_score must stay finite");
        }

        // 3. Flood 600 unique untrusted external BSSIDs; trusted local AP must NEVER be evicted.
        let mut flood = Vec::with_capacity(200);
        for batch in 0..3 {
            flood.clear();
            for i in 0..200 {
                let id = batch * 200 + i;
                flood.push(SignalSample {
                    source_node: "ext-flood".into(),
                    bssid: format!("de:ad:{:02x}:{:02x}:{:02x}:01", (id >> 16) & 0xff, (id >> 8) & 0xff, id & 0xff),
                    ssid: "FloodAP".into(),
                    channel: 6,
                    freq_mhz: 2437,
                    wifi_gen: String::new(),
                    rssi: -60.0,
                    noise: -95.0,
                    link_quality: 0.6,
                    csi: Vec::new(),
                });
            }
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + 200 + (batch as i64) * 50,
                source_mode: SourceMode::UdpCsi,
                interface: "udp".into(),
                samples: flood.clone(),
            });
        }
        let after_flood = m.snapshot(cs, ss);
        assert!(
            after_flood
                .signals
                .iter()
                .any(|s| s.source_node == "local" && s.bssid == "aa:bb:cc:11:22:01"),
            "trusted local Wi-Fi AP must be protected from external UDP/HTTP flood eviction"
        );
    }

    #[derive(Clone, Copy)]
    struct TestBiometricWalker {
        x: f64,
        y: f64,
        speed: f64,
        body_gain: f64,
        gait_rate: f64,
        parts: [f64; 6],
    }

    fn synth_densepose_frame(
        ts_ms: i64,
        fp: &Floorplan,
        walkers: &[TestBiometricWalker],
        phase: f64,
    ) -> SignalFrame {
        let aps: Vec<&Anchor> = fp.anchors.iter().filter(|a| a.role != "sensor").collect();
        let sensors: Vec<&Anchor> = fp.anchors.iter().filter(|a| a.role == "sensor").collect();
        let mut samples = Vec::new();
        for (ai, ap) in aps.iter().enumerate() {
            for (si, rx) in sensors.iter().enumerate() {
                let d = dist(ap.x, ap.y, rx.x, rx.y);
                let wloss = wall_attenuation_along_ray(ap.x, ap.y, rx.x, rx.y, &fp.walls);
                let base_rssi = predict_rssi(ap.tx_power_1m, fp.calibration.path_loss_exponent, d, wloss);
                let mut total_loss = 0.0;
                let mut band_mod = [0.0_f64; 6];
                let mut gait_num = 0.0;
                let mut gait_den = 0.0;
                for w in walkers {
                    let ex = fresnel_excess_path(ap.x, ap.y, rx.x, rx.y, w.x, w.y);
                    let inf = (-ex / 0.28).exp();
                    if inf > 0.05 && w.speed > 0.05 {
                        let osc = 0.55 + 0.45 * (phase * w.gait_rate + (ai * 3 + si) as f64).sin();
                        total_loss += inf * w.body_gain * (4.2 + 3.0 * osc);
                        let wd = inf * (0.25 + w.speed * 0.65) * (0.82 + 0.18 * w.body_gain);
                        gait_num += wd * w.gait_rate;
                        gait_den += wd;
                        for b in 0..6 {
                            band_mod[b] += wd * (1.2 + 24.0 * w.parts[b]);
                        }
                    }
                }
                let eff_gait = if gait_den > 1e-6 { gait_num / gait_den } else { 1.2 };
                let rssi = clamp(base_rssi - total_loss, -98.0, -20.0);
                let base_amp = 22.0 + (base_rssi + 95.0) * 0.35;
                let mut csi = Vec::with_capacity(52);
                for k in 0..52 {
                    let kf = k as f64 / 52.0;
                    let band = (k * 6) / 52;
                    let static_env = base_amp * (0.88 + 0.2 * (kf * std::f64::consts::PI * 3.0 + (ai + si) as f64).sin());
                    let pol = if (k + ai) % 2 == 0 { 1.0 } else { -1.0 };
                    let env_mod = 0.62 + 0.38 * (kf * std::f64::consts::PI * 7.0 + phase * eff_gait + (ai * 2 + si) as f64).sin();
                    csi.push(round2((static_env + pol * band_mod[band] * env_mod).max(1.0)));
                }
                samples.push(SignalSample {
                    source_node: rx.node_id.clone(),
                    bssid: ap.bssid.clone(),
                    ssid: ap.label.clone(),
                    channel: 36 + (ai as i32) * 8,
                    freq_mhz: 5180 + (ai as i32) * 40,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: round1(rssi),
                    noise: -95.0,
                    link_quality: 0.8,
                    csi,
                });
            }
        }
        SignalFrame {
            timestamp_ms: ts_ms,
            source_mode: SourceMode::Simulator,
            interface: "sim0".into(),
            samples,
        }
    }

    fn densepose_test_floorplan() -> Floorplan {
        let mut fp = test_floorplan();
        fp.walls.clear();
        fp.anchors = vec![
            Anchor { id: "ap-nw".into(), label: "AP-NW".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:01".into(), node_id: String::new(), x: 1.0, y: 1.0, tx_power_1m: -38.0 },
            Anchor { id: "ap-ne".into(), label: "AP-NE".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:02".into(), node_id: String::new(), x: 9.0, y: 1.0, tx_power_1m: -38.0 },
            Anchor { id: "ap-sw".into(), label: "AP-SW".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:03".into(), node_id: String::new(), x: 1.0, y: 7.0, tx_power_1m: -38.0 },
            Anchor { id: "ap-se".into(), label: "AP-SE".into(), role: "ap".into(), bssid: "aa:bb:cc:00:00:04".into(), node_id: String::new(), x: 9.0, y: 7.0, tx_power_1m: -38.0 },
            Anchor { id: "rx-w".into(), label: "RX-W".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-w".into(), x: 2.2, y: 4.0, tx_power_1m: 0.0 },
            Anchor { id: "rx-c".into(), label: "RX-C".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-c".into(), x: 5.0, y: 4.0, tx_power_1m: 0.0 },
            Anchor { id: "rx-e".into(), label: "RX-E".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-e".into(), x: 7.8, y: 4.0, tx_power_1m: 0.0 },
        ];
        fp
    }

    #[test]
    fn test_densepose_csi_biometric_reid_across_opposite_sides() {
        let fp = densepose_test_floorplan();
        let m = Mapper::new(fp.clone());
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 1. Calm baseline.
        for i in 0..8 {
            m.process_frame(synth_densepose_frame(t0 + i * 150, &fp, &[], 0.0));
        }

        // Person A (tall, head+torso dominant) on West; Person B (compact, leg/stride dominant) on East.
        // Positioned near intersecting AP<->RX Fresnel corridors on opposite sides of the room.
        let person_a = TestBiometricWalker {
            x: 1.6,
            y: 2.5,
            speed: 1.2,
            body_gain: 1.38,
            gait_rate: 0.92,
            parts: [0.26, 0.40, 0.10, 0.10, 0.07, 0.07],
        };
        let person_b = TestBiometricWalker {
            x: 8.4,
            y: 2.5,
            speed: 1.35,
            body_gain: 0.92,
            gait_rate: 1.62,
            parts: [0.08, 0.14, 0.12, 0.12, 0.27, 0.27],
        };

        // 2. Establish both identities simultaneously so both lock distinct CSI DensePose signatures.
        for i in 0..12 {
            let sway = ((i % 3) as f64 - 1.0) * 0.22;
            let mut wa = person_a;
            wa.x = 1.6 + sway * 0.5;
            wa.y = 2.5 + sway;
            let mut wb = person_b;
            wb.x = 8.4 - sway * 0.5;
            wb.y = 2.5 - sway;
            m.process_frame(synth_densepose_frame(
                t0 + (8 + i) * 150,
                &fp,
                &[wa, wb],
                (i as f64) * 0.7,
            ));
        }

        let snap_both = m.snapshot(cs.clone(), ss.clone());
        let active_both: Vec<_> = snap_both.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active_both.len(), 2, "expected 2 active people, got {:?}", active_both);

        let west_t = active_both.iter().find(|t| t.x < 5.0).expect("west person");
        let east_t = active_both.iter().find(|t| t.x > 5.0).expect("east person");
        let dp_a = west_t.densepose.as_ref().expect("Person A densepose");
        let dp_b = east_t.densepose.as_ref().expect("Person B densepose");
        assert_eq!(dp_a.mode, "csi_densepose");
        assert_eq!(dp_b.mode, "csi_densepose");
        assert!(dp_a.signature_id.starts_with("dp-"));
        assert!(dp_b.signature_id.starts_with("dp-"));
        assert_ne!(dp_a.signature_id, dp_b.signature_id, "distinct bodies should produce distinct signatures");
        assert!(dp_a.height_est_m > dp_b.height_est_m, "torso-heavy taller body should estimate taller stature");

        let id_a = west_t.id.clone();
        let sig_a = dp_a.signature_id.clone();

        // 3. Both stop moving long enough to archive into resting faded_trails.
        let t_calm = t0 + 24 * 150;
        for i in 0..24 {
            m.process_frame(synth_densepose_frame(t_calm + i * 200, &fp, &[], 0.0));
        }
        let snap_rest = m.snapshot(cs.clone(), ss.clone());
        assert!(
            snap_rest.targets.iter().all(|t| !t.active),
            "expected both people resting after calm period"
        );

        // 4. Person A now wakes up on the EAST side (spatially RIGHT WHERE Person B rested!).
        // DensePose biometric matching must re-identify id_a rather than spatially closer id_b!
        let t_wake = t_calm + 26 * 200;
        for i in 0..8 {
            let sway = ((i % 3) as f64 - 1.0) * 0.20;
            let mut wa_east = person_a;
            wa_east.x = 8.4 + sway * 0.5;
            wa_east.y = 2.5 + sway;
            m.process_frame(synth_densepose_frame(
                t_wake + i * 150,
                &fp,
                &[wa_east],
                (i as f64) * 0.65,
            ));
        }
        let snap_reid = m.snapshot(cs, ss);
        let active_reid: Vec<_> = snap_reid.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active_reid.len(), 1, "expected 1 re-identified person, got {:?}", active_reid);
        assert_eq!(
            active_reid[0].id, id_a,
            "RF DensePose must re-identify Person A ({id_a}) even on Person B's side of the room, got {:?}",
            active_reid[0]
        );
        let dp_reid = active_reid[0].densepose.as_ref().expect("reid densepose");
        assert_eq!(dp_reid.signature_id, sig_a, "biometric signature_id must stay locked across re-ID");
        assert!(dp_reid.reid_matches >= 1, "reid_matches should increment on biometric re-acquisition");
        assert!(
            snap_reid.events.iter().any(|e| e.room_name == "DensePose Re-ID"),
            "expected DensePose Re-ID activity event"
        );
    }

    #[test]
    fn test_densepose_optimal_assignment_prevents_crossing_swap() {
        let mut emb_a = [0.0; DENSEPOSE_DIM];
        emb_a[0] = 0.55;
        emb_a[1] = 0.72;
        emb_a[6] = 0.42;
        normalize_vec12(&mut emb_a);

        let mut emb_b = [0.0; DENSEPOSE_DIM];
        emb_b[4] = 0.64;
        emb_b[5] = 0.64;
        emb_b[8] = 0.42;
        normalize_vec12(&mut emb_b);

        // Two targets cross within 0.35m; Peak 0 is slightly closer spatially to Target 1,
        // while Peak 0's DensePose signature matches Target 0 and Peak 1 matches Target 1.
        let sim_aa = cosine_sim12(&emb_a, &emb_a);
        let sim_ab = cosine_sim12(&emb_a, &emb_b);
        assert!(sim_aa > 0.99 && sim_ab < 0.25);

        let costs = vec![
            vec![
                Some(0.45 / 3.8 + 2.4 * (1.0 - sim_aa)), // Target 0 -> Peak 0 (right person)
                Some(0.30 / 3.8 + 2.4 * (1.0 - sim_ab)), // Target 0 -> Peak 1 (spatially closer, wrong person)
            ],
            vec![
                Some(0.30 / 3.8 + 2.4 * (1.0 - sim_ab)), // Target 1 -> Peak 0 (wrong person)
                Some(0.45 / 3.8 + 2.4 * (1.0 - sim_aa)), // Target 1 -> Peak 1 (right person)
            ],
        ];
        let assigned = solve_optimal_assignment(&costs);
        assert_eq!(assigned, vec![Some(0), Some(1)], "optimal biometric assignment must prevent crossing ID swap");
    }

    #[test]
    fn test_densepose_rssi_only_fallback_mode_and_bounds() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        for i in 0..8 {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:ch161".into(),
                    ssid: "OfficeWiFi (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: -46.0,
                    noise: -95.0,
                    link_quality: 0.85,
                    csi: Vec::new(),
                }],
            });
        }
        for i in 8..16 {
            let dip = if i % 2 == 0 { -2.5 } else { -4.5 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + i * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: vec![SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:ch161".into(),
                    ssid: "OfficeWiFi (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: -46.0 + dip,
                    noise: -95.0,
                    link_quality: 0.78,
                    csi: Vec::new(),
                }],
            });
        }
        let snap = m.snapshot(cs, ss);
        let active = snap.targets.iter().find(|t| t.active).expect("active RSSI-only target");
        let dp = active.densepose.as_ref().expect("RSSI-only densepose fallback");
        assert_eq!(dp.mode, "rssi_gait_profile");
        assert!(dp.signature_id.starts_with("dp-"));
        assert_eq!(dp.body_parts.len(), 6);
        assert_eq!(dp.embedding.len(), 12);
        assert!(dp.height_est_m >= 1.48 && dp.height_est_m <= 2.02);
        assert!(dp.reid_confidence >= 0.0 && dp.reid_confidence <= 1.0);
        let part_sum: f64 = dp.body_parts.iter().sum();
        assert!((part_sum - 1.0).abs() < 0.03, "body_parts must sum to ~1.0, got {part_sum}");
        assert!(dp.embedding.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn test_macos_m1_multi_mesh_star_topology_no_dilution_and_idle_rejection() {
        let mut fp = crate::store::preset_floorplan("room");
        fp.calibration.motion_threshold = 0.18;
        let m = Mapper::new(fp);
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // 7 radial Mesh/Router sensing links sharing Center (5, 4) (typical MacBook Pro M1 setup).
        let make_samples = |conn_rssi: f64, mesh3_rssi: f64| -> Vec<SignalSample> {
            vec![
                SignalSample { source_node: "local".into(), bssid: "mac:en0:connected:5g:ch161".into(), ssid: "HomeWiFi (connected)".into(), channel: 161, freq_mhz: 5805, wifi_gen: "Wi-Fi 6".into(), rssi: conn_rssi, noise: -90.0, link_quality: 0.95, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch161:1".into(), ssid: "HomeWiFi".into(), channel: 161, freq_mhz: 5805, wifi_gen: "Wi-Fi 6".into(), rssi: -31.0, noise: -90.0, link_quality: 0.95, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch10:1".into(), ssid: "HomeWiFi".into(), channel: 10, freq_mhz: 2457, wifi_gen: "Wi-Fi 6".into(), rssi: -35.0, noise: -90.0, link_quality: 0.92, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch100:1".into(), ssid: "HomeWiFi".into(), channel: 100, freq_mhz: 5500, wifi_gen: "Wi-Fi 6".into(), rssi: mesh3_rssi, noise: -90.0, link_quality: 0.85, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch161:2".into(), ssid: "HomeWiFi".into(), channel: 161, freq_mhz: 5805, wifi_gen: "Wi-Fi 6".into(), rssi: -42.0, noise: -90.0, link_quality: 0.88, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch161:3".into(), ssid: "HomeWiFi".into(), channel: 161, freq_mhz: 5805, wifi_gen: "Wi-Fi 6".into(), rssi: -44.0, noise: -90.0, link_quality: 0.86, csi: Vec::new() },
                SignalSample { source_node: "local".into(), bssid: "mac:ch161:4".into(), ssid: "HomeWiFi".into(), channel: 161, freq_mhz: 5805, wifi_gen: "Wi-Fi 6".into(), rssi: -46.0, noise: -90.0, link_quality: 0.84, csi: Vec::new() },
            ]
        };

        // 1. Idle M1 +/-1 dB quantization flicker (-34/-33) across 12 frames must stay strictly CALM (< 0.05) with 0 targets.
        let idle_seq = [-34.0, -34.0, -33.0, -34.0, -34.0, -33.0, -34.0, -34.0, -33.0, -34.0, -34.0, -34.0];
        for (i, &r) in idle_seq.iter().enumerate() {
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + (i as i64) * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: make_samples(r, -46.0),
            });
        }
        let idle = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(idle.motion_state, "calm", "idle M1 +/-1 dB flicker must stay calm, got index={}", idle.motion_index);
        assert!(idle.motion_index < 0.05, "expected idle M1 motion_index < 0.05, got {}", idle.motion_index);
        assert!(idle.targets.is_empty(), "idle M1 must produce 0 targets");

        // 2. Real M1 walking perturbing 2 of the 7 radial star links (mesh-0 by 1.5-2 dB AND mesh-3 by 2 dB):
        // Previously, 2 active star links fell into multi-link RTI division and got crushed from 0.27 to 0.03!
        for i in 0..8 {
            let conn = if i % 2 == 0 { -35.0 } else { -36.0 };
            let m3 = if i % 2 == 0 { -48.0 } else { -47.0 };
            m.process_frame(SignalFrame {
                timestamp_ms: t0 + 3000 + (i as i64) * 250,
                source_mode: SourceMode::MacOSWifi,
                interface: "en0".into(),
                samples: make_samples(conn, m3),
            });
        }
        let walk = m.snapshot(cs, ss);
        let grid_max = walk.motion_grid.values.iter().copied().fold(0.0_f64, f64::max);
        assert_eq!(walk.motion_state, "active", "expected ACTIVE on M1 2-link star walking, got idx={}", walk.motion_index);
        assert!(walk.motion_index >= 0.30, "expected non-diluted motion_index >= 0.30, got {}", walk.motion_index);
        assert!(grid_max >= 0.26, "expected non-diluted star motion_grid peak >= 0.26, got {grid_max}");
        assert!(walk.targets.iter().any(|t| t.active), "expected active person on M1 star walking, got {:?}", walk.targets);
    }

    #[test]
    fn test_person_stays_locked_to_same_floor_and_different_floor_spawns_separate_person() {
        let mut fp = crate::store::preset_floorplan("room");
        fp.calibration.motion_threshold = 0.18;
        let m = Mapper::new(fp);
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Explicitly place 3 mesh APs on room, above, and below strata.
        m.update_mesh_config(None, None, None, Some("mac:en0:connected:5g:ch161"), Some("room"));
        m.update_mesh_config(None, None, None, Some("mac:above:5g:ch100"), Some("above"));
        m.update_mesh_config(None, None, None, Some("mac:below:2g:ch6"), Some("below"));

        let make_frame = |ts: i64, room_rssi: f64, above_rssi: f64, below_rssi: f64| SignalFrame {
            timestamp_ms: ts,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples: vec![
                SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:en0:connected:5g:ch161".into(),
                    ssid: "HomeMesh (connected)".into(),
                    channel: 161,
                    freq_mhz: 5805,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: room_rssi,
                    noise: -90.0,
                    link_quality: 0.94,
                    csi: Vec::new(),
                },
                SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:above:5g:ch100".into(),
                    ssid: "HomeMesh".into(),
                    channel: 100,
                    freq_mhz: 5500,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: above_rssi,
                    noise: -90.0,
                    link_quality: 0.80,
                    csi: Vec::new(),
                },
                SignalSample {
                    source_node: "local".into(),
                    bssid: "mac:below:2g:ch6".into(),
                    ssid: "HomeMesh".into(),
                    channel: 6,
                    freq_mhz: 2437,
                    wifi_gen: "Wi-Fi 6".into(),
                    rssi: below_rssi,
                    noise: -90.0,
                    link_quality: 0.78,
                    csi: Vec::new(),
                },
            ],
        };

        // 1. Calm baseline across all 3 floors.
        for i in 0..10 {
            m.process_frame(make_frame(t0 + i * 250, -36.0, -52.0, -54.0));
        }

        // 2. Walk on SAME FLOOR (room) with mild ceiling bleed onto the above AP.
        // Person 1 must stay on "room" (z=1.2) without hopping or spawning a ghost above person.
        for i in 0..8 {
            let r = if i % 2 == 0 { -39.0 } else { -40.0 };
            let a = if i % 2 == 0 { -54.0 } else { -55.0 };
            m.process_frame(make_frame(t0 + 2500 + i * 250, r, a, -54.0));
        }
        let s1 = m.snapshot(cs.clone(), ss.clone());
        let active1: Vec<_> = s1.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active1.len(), 1, "same-floor walk with mild bleed should track 1 person, got {:?}", active1);
        assert_eq!(active1[0].layer, "room", "same-floor person must stay locked to room");
        assert!((active1[0].z - 1.2).abs() < 1e-6, "expected room z=1.2, got {}", active1[0].z);
        let id_room = active1[0].id.clone();

        // 3. Strong independent motion upstairs while room is calm:
        // First settle room into calm/resting, then trigger isolated upstairs motion.
        // Resting id_room must stay on room and NOT hop upstairs; a SEPARATE Person 2 must spawn on above!
        for i in 0..26 {
            m.process_frame(make_frame(t0 + 4500 + i * 250, -36.0, -52.0, -54.0));
        }
        let s_calm = m.snapshot(cs.clone(), ss.clone());
        assert!(s_calm.targets.iter().all(|t| !t.active), "expected room person resting, got {:?}", s_calm.targets);

        for i in 0..8 {
            let a = if i % 2 == 0 { -57.0 } else { -58.0 };
            m.process_frame(make_frame(t0 + 11000 + i * 250, -36.0, a, -54.0));
        }
        let s2 = m.snapshot(cs.clone(), ss.clone());
        let active2: Vec<_> = s2.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active2.len(), 1, "expected 1 active upstairs person, got {:?}", active2);
        assert_eq!(active2[0].layer, "above", "upstairs person must be locked to above");
        assert!((active2[0].z - 4.55).abs() < 1e-6, "expected above z=4.55, got {}", active2[0].z);
        assert_ne!(active2[0].id, id_room, "different floor motion must spawn another person, not hijack room person");
        let id_above = active2[0].id.clone();

        // 4. Now walk on room WHILE above is still active -> both people coexist on their own floors!
        for i in 0..8 {
            let r = if i % 2 == 0 { -39.0 } else { -40.0 };
            let a = if i % 2 == 0 { -57.0 } else { -58.0 };
            m.process_frame(make_frame(t0 + 13000 + i * 250, r, a, -54.0));
        }
        let s3 = m.snapshot(cs.clone(), ss.clone());
        let active3: Vec<_> = s3.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active3.len(), 2, "expected room + above people tracked simultaneously, got {:?}", active3);
        let t_rm = active3.iter().find(|t| t.id == id_room).expect("original room person re-acquired");
        let t_ab = active3.iter().find(|t| t.id == id_above).expect("upstairs person retained");
        assert_eq!(t_rm.layer, "room");
        assert!((t_rm.z - 1.2).abs() < 1e-6);
        assert_eq!(t_ab.layer, "above");
        assert!((t_ab.z - 4.55).abs() < 1e-6);

        // 5. Settle both floors, then trigger isolated below-floor motion -> spawns a 3rd separate person on below!
        for i in 0..26 {
            m.process_frame(make_frame(t0 + 15000 + i * 250, -36.0, -52.0, -54.0));
        }
        for i in 0..8 {
            let b = if i % 2 == 0 { -59.0 } else { -60.0 };
            m.process_frame(make_frame(t0 + 21500 + i * 250, -36.0, -52.0, b));
        }
        let s4 = m.snapshot(cs, ss);
        let active4: Vec<_> = s4.targets.iter().filter(|t| t.active).collect();
        assert_eq!(active4.len(), 1, "expected 1 active below-floor person, got {:?}", active4);
        assert_eq!(active4[0].layer, "below");
        assert!((active4[0].z - (-1.85)).abs() < 1e-6, "expected below z=-1.85, got {}", active4[0].z);
        assert_ne!(active4[0].id, id_room);
        assert_ne!(active4[0].id, id_above);
    }

    #[test]
    fn test_max_mesh_nodes_scales_to_all_detected_wifi_signals() {
        let m = Mapper::new(crate::store::preset_floorplan("room"));
        let (cs, ss) = dummy_status();
        let t0 = now_ms();

        // Feed 20 distinct detected Wi-Fi signals (exceeding legacy 7/12 limits and reaching -94 dBm).
        let mut samples = Vec::with_capacity(20);
        for i in 0..20 {
            let is_conn = i == 0;
            samples.push(SignalSample {
                source_node: "local".into(),
                bssid: if is_conn {
                    "mac:en0:connected:5g:ch161".into()
                } else {
                    format!("aa:bb:cc:dd:ee:{i:02x}")
                },
                ssid: if is_conn {
                    "HomeMesh (connected)".into()
                } else {
                    format!("MeshAP-{i}")
                },
                channel: if i % 2 == 0 { 161 } else { 6 },
                freq_mhz: if i % 2 == 0 { 5805 } else { 2437 },
                wifi_gen: "Wi-Fi 6".into(),
                rssi: -38.0 - (i as f64) * 2.9,
                noise: -96.0,
                link_quality: 0.7,
                csi: Vec::new(),
            });
        }
        m.process_frame(SignalFrame {
            timestamp_ms: t0,
            source_mode: SourceMode::MacOSWifi,
            interface: "en0".into(),
            samples,
        });

        let snap_all = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap_all.max_mesh_nodes, 0, "default max_mesh_nodes must be 0 (all detected signals)");
        assert_eq!(
            snap_all.mesh_nodes.len(),
            20,
            "all 20 detected Wi-Fi signals must be mapped as mesh nodes by default, got {}",
            snap_all.mesh_nodes.len()
        );

        // Lower explicit cap to 5 -> trims to 5 nodes.
        m.update_mesh_config(None, Some(5), None, None, None);
        let snap_5 = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap_5.max_mesh_nodes, 5);
        assert_eq!(snap_5.mesh_nodes.len(), 5);

        // Lower cap to 1 -> keeps primary router only.
        m.update_mesh_config(None, Some(1), None, None, None);
        let snap_1 = m.snapshot(cs.clone(), ss.clone());
        assert_eq!(snap_1.max_mesh_nodes, 1);
        assert_eq!(snap_1.mesh_nodes.len(), 1);
        assert!(snap_1.mesh_nodes[0].is_primary);

        // Restore 0 (all detected signals) -> maps all 20 again.
        m.update_mesh_config(None, Some(0), None, None, None);
        let snap_back = m.snapshot(cs, ss);
        assert_eq!(snap_back.max_mesh_nodes, 0);
        assert_eq!(snap_back.mesh_nodes.len(), 20);
    }
}
