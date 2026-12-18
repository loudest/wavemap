(() => {
  "use strict";

  const TRAIL_TTL_MS = 10 * 60 * 1000; // Keep target trails for 10 minutes until they disappear
  const UDP_CSI_UI_ENABLED = false; // Toggle to true to re-enable UDP CSI controls & spectrum in UI

  const state = {
    floorplan: null,
    telemetry: null,
    tool: "orbit",
    camPreset: "top",
    last3DCamPreset: "side",
    auto2DFromLayers: true,
    reliefMode: "fused", // "fused" | "motion" | "signal"
    autoMesh: true,
    meshMaxNodes: 7,
    layers: {
      above: false,
      room: true,
      below: false,
      wireframe: true,
      heatmap: true,
      links: true,
      sweep: true,
    },
    cam: {
      yaw: 0.0,
      pitch: Math.PI / 2,
      zoom: 1.16,
    },
    orbitDrag: null,
    hoverWorld: null,
    sweepPhase: 0,
    toastTimer: null,
  };

  // DOM References
  const floorCanvas = document.getElementById("floor-canvas");
  const floorCtx = floorCanvas.getContext("2d");
  const waveCanvas = document.getElementById("waveform-canvas");
  const waveCtx = waveCanvas.getContext("2d");
  const csiCanvas = document.getElementById("csi-canvas");
  const csiCtx = csiCanvas.getContext("2d");

  const el = {
    motionPill: document.getElementById("global-motion-pill"),
    motionLabel: document.getElementById("global-motion-label"),
    motionVal: document.getElementById("global-motion-val"),
    headerRate: document.getElementById("header-rate"),
    headerMeshLabel: document.getElementById("header-mesh-label"),
    headerMesh: document.getElementById("header-mesh"),
    headerLinks: document.getElementById("header-links"),
    headerTargets: document.getElementById("header-targets"),
    sseBadge: document.getElementById("sse-badge"),
    sseText: document.getElementById("sse-text"),
    osBadge: document.getElementById("os-badge"),
    sourceMode: document.getElementById("source-mode"),
    sourceIface: document.getElementById("source-iface"),
    ifaceList: document.getElementById("iface-list"),
    sourceUdp: document.getElementById("source-udp"),
    udpAddrField: document.getElementById("udp-addr-field"),
    csiPanel: document.getElementById("csi-panel"),
    sourceHealth: document.getElementById("source-health"),
    sliderThreshold: document.getElementById("slider-threshold"),
    valThreshold: document.getElementById("val-threshold"),
    sliderPathloss: document.getElementById("slider-pathloss"),
    valPathloss: document.getElementById("val-pathloss"),
    btnCalibrate: document.getElementById("btn-calibrate"),
    calWrap: document.getElementById("cal-progress-wrap"),
    calBar: document.getElementById("cal-progress-bar"),
    strataList: document.getElementById("strata-list"),
    btnMeshToggle: document.getElementById("btn-mesh-toggle"),
    meshBaseSsid: document.getElementById("mesh-base-ssid"),
    knownSsidList: document.getElementById("known-ssid-list"),
    btnSetBaseSsid: document.getElementById("btn-set-base-ssid"),
    ssidRedactedHint: document.getElementById("ssid-redacted-hint"),
    sliderMeshMax: document.getElementById("slider-mesh-max"),
    valMeshMax: document.getElementById("val-mesh-max"),
    meshList: document.getElementById("mesh-list"),
    simPanel: document.getElementById("sim-panel"),
    btnSimPause: document.getElementById("btn-sim-pause"),
    btnSimAutowalk: document.getElementById("btn-sim-autowalk"),
    simCountGroup: document.getElementById("sim-count-group"),
    sliderSimSpeed: document.getElementById("slider-sim-speed"),
    valSimSpeed: document.getElementById("val-sim-speed"),
    btnRecordToggle: document.getElementById("btn-record-toggle"),
    recordingSelect: document.getElementById("recording-select"),
    cursorReadout: document.getElementById("cursor-readout"),
    surveyCount: document.getElementById("survey-count"),
    surveyCount2d: document.getElementById("survey-count-2d"),
    legend3d: document.getElementById("legend-3d"),
    legend2d: document.getElementById("legend-2d"),
    chartRssiVal: document.getElementById("chart-rssi-val"),
    csiBinsTag: document.getElementById("csi-bins-tag"),
    signalCountTag: document.getElementById("signal-count-tag"),
    signalTbody: document.getElementById("signal-tbody"),
    eventList: document.getElementById("event-list"),
    toast: document.getElementById("toast"),
    reliefMode: document.getElementById("relief-mode"),
    proxWifi: document.getElementById("prox-wifi"),
    proxDist: document.getElementById("prox-dist"),
    proxRssi: document.getElementById("prox-rssi"),
    meshHudTitle: document.getElementById("mesh-hud-title"),
    meshHudRows: document.getElementById("mesh-hud-rows"),
  };

  function showToast(msg) {
    el.toast.textContent = msg;
    el.toast.classList.remove("hidden");
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => el.toast.classList.add("hidden"), 2800);
  }

  async function api(method, url, body) {
    const opts = { method, headers: {} };
    if (body !== undefined) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(body);
    }
    const res = await fetch(url, opts);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    return data;
  }

  // ---------- 3D Perspective Projection Engine ----------
  function makeCamera(rect) {
    const fp = state.floorplan || { width_m: 10, height_m: 8 };
    const cx = fp.width_m * 0.5;
    const cy = fp.height_m * 0.5;
    const cz = 0.35; // vertical center of the 3-stratum volume

    // Zoomed-in responsive scale that fills both standard and ultrawide viewports cleanly
    const baseScale = Math.min(rect.width * 0.072, rect.height * 0.088) * state.cam.zoom;
    const cosY = Math.cos(state.cam.yaw);
    const sinY = Math.sin(state.cam.yaw);
    const cosP = Math.cos(state.cam.pitch);
    const sinP = Math.sin(state.cam.pitch);
    const screenCX = rect.width * 0.5;
    const screenCY = rect.height * 0.52;
    const camDist = 28.0;

    function project(wx, wy, wz) {
      const dx = wx - cx;
      const dy = wy - cy;
      const dz = wz - cz;

      // Rotate around vertical Z axis (yaw)
      const rx = dx * cosY - dy * sinY;
      const ry = dx * sinY + dy * cosY;

      // Pitch tilt
      const px = rx;
      const py = ry * sinP - dz * cosP;
      const pz = ry * cosP + dz * sinP; // depth away from camera

      const persp = camDist / Math.max(4.0, camDist + pz);
      return {
        x: screenCX + px * baseScale * persp,
        y: screenCY + py * baseScale * persp,
        depth: pz,
        persp,
      };
    }

    // Invert screen (sx, sy) onto the room floor plane z = 0 via exact 2-step Gauss-Newton
    function unprojectFloor(sx, sy) {
      let wx = cx;
      let wy = cy;
      for (let iter = 0; iter < 5; iter++) {
        const p0 = project(wx, wy, 0);
        const px = project(wx + 0.05, wy, 0);
        const py = project(wx, wy + 0.05, 0);
        const j00 = (px.x - p0.x) / 0.05;
        const j01 = (py.x - p0.x) / 0.05;
        const j10 = (px.y - p0.y) / 0.05;
        const j11 = (py.y - p0.y) / 0.05;
        const det = j00 * j11 - j01 * j10;
        if (Math.abs(det) < 1e-6) break;
        const ex = sx - p0.x;
        const ey = sy - p0.y;
        wx += (j11 * ex - j01 * ey) / det;
        wy += (-j10 * ex + j00 * ey) / det;
      }
      return {
        x: Math.max(0, Math.min(fp.width_m, Math.round(wx * 20) / 20)),
        y: Math.max(0, Math.min(fp.height_m, Math.round(wy * 20) / 20)),
      };
    }

    return { project, unprojectFloor, baseScale };
  }

  // ---------- Color Maps for Volumetric Heatmaps & Wireframes ----------
  function roomHeatFill(sigNorm, motVal, alpha) {
    if (motVal > 0.14 && state.reliefMode !== "signal") {
      const t = Math.min(1, motVal);
      if (t < 0.5) {
        const k = t * 2;
        return `rgba(${Math.round(6 + k * 239)}, ${Math.round(182 - k * 24)}, ${Math.round(212 - k * 201)}, ${alpha.toFixed(3)})`;
      }
      const k = (t - 0.5) * 2;
      return `rgba(244, ${Math.round(158 - k * 95)}, ${Math.round(11 + k * 83)}, ${(alpha + 0.16).toFixed(3)})`;
    }
    // Signal coverage gradient: deep navy -> cyan -> emerald
    const t = Math.max(0, Math.min(1, sigNorm));
    if (t < 0.5) {
      const k = t * 2;
      return `rgba(${Math.round(14 - k * 8)}, ${Math.round(35 + k * 145)}, ${Math.round(88 + k * 124)}, ${(alpha * 0.85).toFixed(3)})`;
    }
    const k = (t - 0.5) * 2;
    return `rgba(${Math.round(6 + k * 10)}, ${Math.round(180 + k * 15)}, ${Math.round(212 - k * 83)}, ${(alpha + 0.08).toFixed(3)})`;
  }

  function aboveHeatFill(v) {
    const t = Math.max(0, Math.min(1, v));
    if (t < 0.05) return "rgba(139, 92, 246, 0.03)";
    if (t < 0.55) {
      const k = t / 0.55;
      return `rgba(${Math.round(99 + k * 69)}, ${Math.round(102 - k * 17)}, ${Math.round(241 + k * 6)}, ${(0.07 + k * 0.24).toFixed(3)})`;
    }
    const k = (t - 0.55) / 0.45;
    return `rgba(${Math.round(168 + k * 76)}, ${Math.round(85 - k * 22)}, ${Math.round(247 - k * 153)}, ${(0.31 + k * 0.26).toFixed(3)})`;
  }

  function belowHeatFill(v) {
    const t = Math.max(0, Math.min(1, v));
    if (t < 0.05) return "rgba(16, 185, 129, 0.03)";
    if (t < 0.55) {
      const k = t / 0.55;
      return `rgba(${Math.round(16 + k * 180)}, ${Math.round(150 + k * 20)}, ${Math.round(140 - k * 110)}, ${(0.07 + k * 0.22).toFixed(3)})`;
    }
    const k = (t - 0.55) / 0.45;
    return `rgba(${Math.round(220 + k * 25)}, ${Math.round(158 - k * 80)}, ${Math.round(20 + k * 50)}, ${(0.29 + k * 0.25).toFixed(3)})`;
  }

  // ---------- 3D Wireframe + Heatmap Terrain Surface Helper ----------
  function drawTopographyStratum(ctx, cam, fp, grid, opts) {
    const cols = grid.cols || 20;
    const rows = grid.rows || 16;
    const stepC = Math.max(1, Math.ceil(cols / 20));
    const stepR = Math.max(1, Math.ceil(rows / 16));

    const sxList = [];
    for (let c = 0; c <= cols; c += stepC) sxList.push(Math.min(cols, c));
    if (sxList[sxList.length - 1] !== cols) sxList.push(cols);

    const syList = [];
    for (let r = 0; r <= rows; r += stepR) syList.push(Math.min(rows, r));
    if (syList[syList.length - 1] !== rows) syList.push(rows);

    const nx = sxList.length;
    const ny = syList.length;

    // Sample vertex heights and project into 2D screen space
    const verts = new Array(ny);
    for (let iy = 0; iy < ny; iy++) {
      verts[iy] = new Array(nx);
      const rIdx = Math.min(rows - 1, syList[iy]);
      const wy = (syList[iy] / rows) * fp.height_m;
      for (let ix = 0; ix < nx; ix++) {
        const cIdx = Math.min(cols - 1, sxList[ix]);
        const wx = (sxList[ix] / cols) * fp.width_m;
        const val = opts.sampleValue(cIdx, rIdx, cols);
        const hDisp = opts.heightFn(val);
        const p = cam.project(wx, wy, opts.baseZ + hDisp);
        verts[iy][ix] = { p, val };
      }
    }

    // Build quads and painter-sort back-to-front by camera depth
    const quads = [];
    for (let iy = 0; iy < ny - 1; iy++) {
      for (let ix = 0; ix < nx - 1; ix++) {
        const v00 = verts[iy][ix];
        const v10 = verts[iy][ix + 1];
        const v11 = verts[iy + 1][ix + 1];
        const v01 = verts[iy + 1][ix];
        const depth = (v00.p.depth + v10.p.depth + v11.p.depth + v01.p.depth) * 0.25;
        quads.push({ v00, v10, v11, v01, depth });
      }
    }
    quads.sort((a, b) => b.depth - a.depth);

    for (const q of quads) {
      const avgVal = opts.avgVal(q.v00.val, q.v10.val, q.v11.val, q.v01.val);
      ctx.beginPath();
      ctx.moveTo(q.v00.p.x, q.v00.p.y);
      ctx.lineTo(q.v10.p.x, q.v10.p.y);
      ctx.lineTo(q.v11.p.x, q.v11.p.y);
      ctx.lineTo(q.v01.p.x, q.v01.p.y);
      ctx.closePath();

      if (state.layers.heatmap) {
        ctx.fillStyle = opts.fillFn(avgVal);
        ctx.fill();
      }
      if (state.layers.wireframe) {
        ctx.strokeStyle = opts.wireFn(avgVal);
        ctx.lineWidth = opts.wireWidth || 0.85;
        ctx.stroke();
      }
    }

    // Stratum floating label at front-left corner
    const lp = cam.project(0.2, fp.height_m + 0.3, opts.baseZ);
    ctx.save();
    ctx.font = "700 10px ui-monospace, monospace";
    ctx.fillStyle = opts.labelColor;
    ctx.fillText(opts.label, lp.x, lp.y);
    ctx.restore();
  }

  // ---------- 3D Room Architectural Wireframe Box (Flattens cleanly in 2D Mode) ----------
  function drawRoomWireframeBox(ctx, cam, fp, mode2d) {
    const padX = 0.4;
    const padY = 0.4;
    const x0 = padX;
    const y0 = padY;
    const x1 = Math.max(2, fp.width_m - padX);
    const y1 = Math.max(2, fp.height_m - padY);
    const ceilZ = 3.2;

    const f0 = cam.project(x0, y0, 0);
    const f1 = cam.project(x1, y0, 0);
    const f2 = cam.project(x1, y1, 0);
    const f3 = cam.project(x0, y1, 0);

    ctx.save();
    ctx.strokeStyle = mode2d ? "rgba(56, 189, 248, 0.62)" : "rgba(56, 189, 248, 0.42)";
    ctx.lineWidth = mode2d ? 1.8 : 1.4;

    // Floor perimeter
    ctx.beginPath();
    ctx.moveTo(f0.x, f0.y);
    ctx.lineTo(f1.x, f1.y);
    ctx.lineTo(f2.x, f2.y);
    ctx.lineTo(f3.x, f3.y);
    ctx.closePath();
    ctx.stroke();

    // Custom interior walls (for studio/apartment presets if chosen)
    for (const w of fp.walls || []) {
      const a0 = cam.project(w.x1, w.y1, 0);
      const b0 = cam.project(w.x2, w.y2, 0);
      ctx.beginPath();
      ctx.moveTo(a0.x, a0.y);
      ctx.lineTo(b0.x, b0.y);
      ctx.strokeStyle = "rgba(148, 163, 184, 0.52)";
      ctx.lineWidth = 1.6;
      ctx.stroke();
    }

    if (mode2d) {
      // Subtle 2D compass cardinal indicators around room perimeter
      const midX = (x0 + x1) * 0.5;
      const midY = (y0 + y1) * 0.5;
      ctx.font = "700 10px ui-monospace, monospace";
      ctx.fillStyle = "rgba(148, 163, 184, 0.72)";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      const pn = cam.project(midX, y0 - 0.32, 0);
      const ps = cam.project(midX, y1 + 0.32, 0);
      const pe = cam.project(x1 + 0.34, midY, 0);
      const pw = cam.project(x0 - 0.34, midY, 0);
      ctx.fillText("N", pn.x, pn.y);
      ctx.fillText("S", ps.x, ps.y);
      ctx.fillText("E", pe.x, pe.y);
      ctx.fillText("W", pw.x, pw.y);
      ctx.restore();
      return;
    }

    const c0 = cam.project(x0, y0, ceilZ);
    const c1 = cam.project(x1, y0, ceilZ);
    const c2 = cam.project(x1, y1, ceilZ);
    const c3 = cam.project(x0, y1, ceilZ);

    // Ceiling perimeter
    ctx.strokeStyle = "rgba(56, 189, 248, 0.28)";
    ctx.setLineDash([5, 4]);
    ctx.beginPath();
    ctx.moveTo(c0.x, c0.y);
    ctx.lineTo(c1.x, c1.y);
    ctx.lineTo(c2.x, c2.y);
    ctx.lineTo(c3.x, c3.y);
    ctx.closePath();
    ctx.stroke();
    ctx.setLineDash([]);

    // Vertical corner pillars (and subtle extensions down to Below and up to Above)
    const corners = [
      [x0, y0],
      [x1, y0],
      [x1, y1],
      [x0, y1],
    ];
    for (const [cx, cy] of corners) {
      const bot = cam.project(cx, cy, state.layers.below ? -3.0 : 0);
      const flr = cam.project(cx, cy, 0);
      const clg = cam.project(cx, cy, ceilZ);
      const top = cam.project(cx, cy, state.layers.above ? 3.6 : ceilZ);

      // Room corner pillar
      ctx.beginPath();
      ctx.moveTo(flr.x, flr.y);
      ctx.lineTo(clg.x, clg.y);
      ctx.strokeStyle = "rgba(56, 189, 248, 0.36)";
      ctx.lineWidth = 1.2;
      ctx.stroke();

      // Faint vertical alignment guides to Above / Below planes
      if (state.layers.below) {
        ctx.beginPath();
        ctx.moveTo(bot.x, bot.y);
        ctx.lineTo(flr.x, flr.y);
        ctx.strokeStyle = "rgba(245, 158, 11, 0.16)";
        ctx.setLineDash([3, 4]);
        ctx.stroke();
      }
      if (state.layers.above) {
        ctx.beginPath();
        ctx.moveTo(clg.x, clg.y);
        ctx.lineTo(top.x, top.y);
        ctx.strokeStyle = "rgba(168, 85, 247, 0.2)";
        ctx.setLineDash([3, 4]);
        ctx.stroke();
      }
      ctx.setLineDash([]);
    }

    // Vertical Z-axis elevation scale on front-right corner
    const zMarks = [
      { z: 3.6, label: "+3.6m ABOVE", col: "#c084fc" },
      { z: 3.2, label: "+3.2m CEILING", col: "#64748b" },
      { z: 0.0, label: " 0.0m FLOOR", col: "#38bdf8" },
      { z: -3.0, label: "-3.0m BELOW", col: "#fbbf24" },
    ];
    ctx.font = "10px ui-monospace, monospace";
    for (const zm of zMarks) {
      const zp = cam.project(x1 + 0.35, y0, zm.z);
      ctx.fillStyle = zm.col;
      ctx.fillText(zm.label, zp.x, zp.y + 3);
    }

    ctx.restore();
  }

  // ---------- Relative Location Helper (from YOU to any Mesh Node) ----------
  function getYouAnchor() {
    const fp = state.floorplan;
    if (!fp) return { id: "rx-local", label: "YOU", role: "sensor", node_id: "local", x: 5.0, y: 4.0 };
    return (fp.anchors || []).find((a) => a.role === "sensor" && (a.node_id === "local" || a.id === "rx-local"))
      || (fp.anchors || []).find((a) => a.role === "sensor")
      || { id: "rx-local", label: "YOU", role: "sensor", node_id: "local", x: fp.width_m * 0.5, y: fp.height_m * 0.5 };
  }

  function compassDirection(dx, dy) {
    if (Math.hypot(dx, dy) < 0.45) return "Center";
    // Screen/floor coords: -Y is North (back), +Y is South (front), +X is East (right), -X is West (left)
    const deg = (Math.atan2(dy, dx) * 180) / Math.PI;
    if (deg >= -22.5 && deg < 22.5) return "E";
    if (deg >= 22.5 && deg < 67.5) return "SE";
    if (deg >= 67.5 && deg < 112.5) return "S";
    if (deg >= 112.5 && deg < 157.5) return "SW";
    if (deg >= 157.5 || deg < -157.5) return "W";
    if (deg >= -157.5 && deg < -112.5) return "NW";
    if (deg >= -112.5 && deg < -67.5) return "N";
    return "NE";
  }

  function describeMeshLocation(mn, you) {
    const dir = compassDirection(mn.x - you.x, mn.y - you.y);
    const floorLong = mn.layer === "above"
      ? `Upstairs (+${Math.abs(mn.z).toFixed(1)}m)`
      : mn.layer === "below"
      ? `Downstairs (-${Math.abs(mn.z).toFixed(1)}m)`
      : `Same Floor (+${mn.z.toFixed(1)}m)`;
    const floorShort = mn.layer === "above"
      ? `UP +${Math.abs(mn.z).toFixed(1)}m`
      : mn.layer === "below"
      ? `DN -${Math.abs(mn.z).toFixed(1)}m`
      : "Room";
    return {
      dir,
      floorLong,
      floorShort,
      shortTag: `~${mn.est_distance_m.toFixed(1)}m ${dir} (${floorShort})`,
      fullTag: `~${mn.est_distance_m.toFixed(1)}m ${dir}, ${floorLong} (${mn.x.toFixed(1)}m, ${mn.y.toFixed(1)}m)`,
    };
  }

  function is2DMode() {
    return state.camPreset === "top" || state.cam.pitch >= 1.38 || (!state.layers.above && !state.layers.below);
  }

  function syncLayerButtons() {
    document.querySelectorAll("#layer-group .layer-btn").forEach((b) => {
      const k = b.dataset.layer;
      if (k in state.layers) {
        b.classList.toggle("active", Boolean(state.layers[k]));
      }
    });
  }

  function syncLegendMode() {
    const mode2d = is2DMode();
    el.legend3d.classList.toggle("hidden", mode2d);
    el.legend2d.classList.toggle("hidden", !mode2d);
  }

  // ---------- Distinct 3D vs 2D Marker Shapes ----------
  // 3D Mode: Dark Red Pyramid (YOU), Shaded 3D Cubes (Wi-Fi / Mesh), Glowing 3D Orbs (Targets)
  // 2D Mode: Dark Red Triangle (YOU), Flat Squares (Wi-Fi / Mesh), Flat Circles (Targets)

  const CUBE_PALETTES = {
    primary: { top: "rgba(56, 189, 248, 0.94)", front: "rgba(14, 165, 233, 0.92)", side: "rgba(2, 132, 199, 0.92)", back: "rgba(3, 105, 161, 0.9)", stroke: "#e0f2fe", glow: "rgba(56, 189, 248, 0.7)" },
    above:   { top: "rgba(192, 132, 252, 0.94)", front: "rgba(168, 85, 247, 0.92)", side: "rgba(147, 51, 234, 0.92)", back: "rgba(107, 33, 168, 0.9)", stroke: "#f3e8ff", glow: "rgba(168, 85, 247, 0.55)" },
    room:    { top: "rgba(34, 211, 238, 0.94)", front: "rgba(6, 182, 212, 0.92)", side: "rgba(8, 145, 178, 0.92)", back: "rgba(21, 94, 117, 0.9)", stroke: "#cffafe", glow: "rgba(6, 182, 212, 0.55)" },
    below:   { top: "rgba(251, 191, 36, 0.94)", front: "rgba(245, 158, 11, 0.92)", side: "rgba(217, 119, 6, 0.92)", back: "rgba(146, 64, 14, 0.9)", stroke: "#fef3c7", glow: "rgba(245, 158, 11, 0.55)" },
  };

  function drawDarkRedPyramid3D(ctx, cam, wx, wy, wz, halfBaseM, heightM) {
    const zBase = wz - heightM * 0.32;
    const zApex = wz + heightM * 0.78;
    const apex = cam.project(wx, wy, zApex);
    const b0 = cam.project(wx - halfBaseM, wy - halfBaseM, zBase);
    const b1 = cam.project(wx + halfBaseM, wy - halfBaseM, zBase);
    const b2 = cam.project(wx + halfBaseM, wy + halfBaseM, zBase);
    const b3 = cam.project(wx - halfBaseM, wy + halfBaseM, zBase);

    const faces = [
      { pts: [b0, b1, b2, b3], fill: "rgba(69, 10, 10, 0.92)", depth: (b0.depth + b1.depth + b2.depth + b3.depth) * 0.25 },
      { pts: [apex, b0, b1], fill: "rgba(127, 29, 29, 0.94)", depth: (apex.depth + b0.depth + b1.depth) / 3 },
      { pts: [apex, b1, b2], fill: "rgba(185, 28, 28, 0.94)", depth: (apex.depth + b1.depth + b2.depth) / 3 },
      { pts: [apex, b2, b3], fill: "rgba(153, 27, 27, 0.95)", depth: (apex.depth + b2.depth + b3.depth) / 3 },
      { pts: [apex, b3, b0], fill: "rgba(105, 20, 20, 0.94)", depth: (apex.depth + b3.depth + b0.depth) / 3 },
    ];
    faces.sort((a, b) => b.depth - a.depth);

    ctx.save();
    ctx.shadowColor = "rgba(220, 38, 38, 0.7)";
    ctx.shadowBlur = 10;
    for (const f of faces) {
      ctx.beginPath();
      ctx.moveTo(f.pts[0].x, f.pts[0].y);
      for (let i = 1; i < f.pts.length; i++) {
        ctx.lineTo(f.pts[i].x, f.pts[i].y);
      }
      ctx.closePath();
      ctx.fillStyle = f.fill;
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.strokeStyle = "#fca5a5";
      ctx.lineWidth = 1.35;
      ctx.stroke();
    }
    ctx.restore();
  }

  function draw2DDarkRedTriangle(ctx, sx, sy, size) {
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(sx, sy - size * 1.15);
    ctx.lineTo(sx + size * 0.98, sy + size * 0.8);
    ctx.lineTo(sx - size * 0.98, sy + size * 0.8);
    ctx.closePath();
    ctx.fillStyle = "#991b1b";
    ctx.shadowColor = "rgba(220, 38, 38, 0.7)";
    ctx.shadowBlur = 8;
    ctx.fill();
    ctx.shadowBlur = 0;
    ctx.strokeStyle = "#fca5a5";
    ctx.lineWidth = 1.8;
    ctx.stroke();
    ctx.restore();
  }

  function draw3DCube(ctx, cam, wx, wy, wz, halfM, pal, isPrimary) {
    const v = [
      cam.project(wx - halfM, wy - halfM, wz - halfM), // 0: bnw
      cam.project(wx + halfM, wy - halfM, wz - halfM), // 1: bne
      cam.project(wx + halfM, wy + halfM, wz - halfM), // 2: bse
      cam.project(wx - halfM, wy + halfM, wz - halfM), // 3: bsw
      cam.project(wx - halfM, wy - halfM, wz + halfM), // 4: tnw
      cam.project(wx + halfM, wy - halfM, wz + halfM), // 5: tne
      cam.project(wx + halfM, wy + halfM, wz + halfM), // 6: tse
      cam.project(wx - halfM, wy + halfM, wz + halfM), // 7: tsw
    ];
    const quad = (a, b, c, d, fill) => ({
      pts: [v[a], v[b], v[c], v[d]],
      fill,
      depth: (v[a].depth + v[b].depth + v[c].depth + v[d].depth) * 0.25,
    });
    const faces = [
      quad(0, 1, 2, 3, pal.back),  // bottom
      quad(0, 1, 5, 4, pal.back),  // north
      quad(3, 0, 4, 7, pal.side),  // west
      quad(1, 2, 6, 5, pal.side),  // east
      quad(2, 3, 7, 6, pal.front), // south
      quad(4, 5, 6, 7, pal.top),   // top
    ];
    faces.sort((a, b) => b.depth - a.depth);

    ctx.save();
    if (isPrimary) {
      ctx.shadowColor = pal.glow;
      ctx.shadowBlur = 11;
    }
    for (const f of faces) {
      ctx.beginPath();
      ctx.moveTo(f.pts[0].x, f.pts[0].y);
      ctx.lineTo(f.pts[1].x, f.pts[1].y);
      ctx.lineTo(f.pts[2].x, f.pts[2].y);
      ctx.lineTo(f.pts[3].x, f.pts[3].y);
      ctx.closePath();
      ctx.fillStyle = f.fill;
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.strokeStyle = pal.stroke;
      ctx.lineWidth = isPrimary ? 1.25 : 0.95;
      ctx.stroke();
    }
    ctx.restore();
  }

  function draw2DWifiSquare(ctx, sx, sy, size, fillColor, strokeColor, isPrimary) {
    const half = size * 0.5;
    ctx.save();
    if (isPrimary) {
      ctx.shadowColor = "rgba(56, 189, 248, 0.75)";
      ctx.shadowBlur = 9;
    }
    ctx.fillStyle = fillColor;
    ctx.strokeStyle = strokeColor;
    ctx.lineWidth = isPrimary ? 2.0 : 1.4;
    ctx.fillRect(sx - half, sy - half, size, size);
    ctx.strokeRect(sx - half, sy - half, size, size);
    ctx.restore();
  }

  const TARGET_PALETTES = [
    { highlight: "#fdf2f8", mid: "#f472b6", core: "#ec4899", deep: "#831843", rgb: "236, 72, 153", badge: "#fbcfe8" }, // Hot Pink
    { highlight: "#f7fee7", mid: "#a3e635", core: "#84cc16", deep: "#365314", rgb: "163, 230, 53", badge: "#d9f99d" }, // Electric Lime
    { highlight: "#fff7ed", mid: "#fdba74", core: "#fb923c", deep: "#7c2d12", rgb: "251, 146, 60", badge: "#fed7aa" }, // Coral Orange
    { highlight: "#f0fdfa", mid: "#5eead4", core: "#2dd4bf", deep: "#134e4a", rgb: "45, 212, 191", badge: "#99f6e4" }, // Bright Mint
    { highlight: "#fefce8", mid: "#fde047", core: "#facc15", deep: "#713f12", rgb: "250, 204, 21", badge: "#fef08a" }, // Vivid Gold
  ];

  function getTargetPalette(target, fallbackIdx) {
    const m = String(target.id || "").match(/(\d+)$/);
    const idx = m ? Math.max(0, parseInt(m[1], 10) - 1) : fallbackIdx;
    return TARGET_PALETTES[idx % TARGET_PALETTES.length];
  }

  function draw3DOrb(ctx, sx, sy, radius, pal) {
    ctx.save();
    // Outer volumetric glow aura
    const aura = ctx.createRadialGradient(sx, sy, radius * 0.4, sx, sy, radius * 2.15);
    aura.addColorStop(0, `rgba(${pal.rgb}, 0.42)`);
    aura.addColorStop(1, `rgba(${pal.rgb}, 0)`);
    ctx.beginPath();
    ctx.arc(sx, sy, radius * 2.15, 0, Math.PI * 2);
    ctx.fillStyle = aura;
    ctx.fill();

    // 3D shaded sphere body with top-left specular highlight
    const grad = ctx.createRadialGradient(
      sx - radius * 0.34,
      sy - radius * 0.36,
      radius * 0.12,
      sx,
      sy,
      radius
    );
    grad.addColorStop(0, pal.highlight);
    grad.addColorStop(0.28, pal.mid);
    grad.addColorStop(0.74, pal.core);
    grad.addColorStop(1, pal.deep);
    ctx.beginPath();
    ctx.arc(sx, sy, radius, 0, Math.PI * 2);
    ctx.fillStyle = grad;
    ctx.fill();
    ctx.strokeStyle = pal.highlight;
    ctx.lineWidth = 1.25;
    ctx.stroke();

    // Subtle 3D equatorial meridian arc
    ctx.beginPath();
    ctx.ellipse(sx, sy, radius * 0.9, radius * 0.3, -0.25, 0, Math.PI);
    ctx.strokeStyle = "rgba(255, 255, 255, 0.48)";
    ctx.lineWidth = 0.9;
    ctx.stroke();
    ctx.restore();
  }

  function draw2DTargetCircle(ctx, sx, sy, radius, pal) {
    ctx.save();
    ctx.beginPath();
    ctx.arc(sx, sy, radius * 1.85, 0, Math.PI * 2);
    ctx.fillStyle = `rgba(${pal.rgb}, 0.22)`;
    ctx.fill();
    ctx.strokeStyle = `rgba(${pal.rgb}, 0.72)`;
    ctx.lineWidth = 1.2;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(sx, sy, radius, 0, Math.PI * 2);
    ctx.fillStyle = pal.core;
    ctx.fill();
    ctx.strokeStyle = "#ffffff";
    ctx.lineWidth = 2;
    ctx.stroke();
    ctx.restore();
  }

  // ---------- Main 3D Scene Renderer ----------
  function render3DScene() {
    const fp = state.floorplan;
    const snap = state.telemetry;
    if (!fp) return;

    const dpr = window.devicePixelRatio || 1;
    const rect = floorCanvas.getBoundingClientRect();
    const targetW = Math.floor(rect.width * dpr);
    const targetH = Math.floor(rect.height * dpr);
    if (floorCanvas.width !== targetW || floorCanvas.height !== targetH) {
      floorCanvas.width = targetW;
      floorCanvas.height = targetH;
    }

    const cam = makeCamera(rect);
    const mode2d = is2DMode();
    syncLegendMode();
    const ctx = floorCtx;

    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, rect.width, rect.height);

    // 1. BELOW Stratum (-3.0m Lower Floor Wireframe + Heatmap, 3D mode only)
    if (!mode2d && state.layers.below && snap?.below_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.below_grid, {
        baseZ: -3.0,
        label: "BELOW (-3.0m) | LOWER FLOOR RF SCAN",
        labelColor: "#fbbf24",
        sampleValue: (c, r, cols) => snap.below_grid.values[r * cols + c] || 0,
        avgVal: (a, b, c, d) => (a + b + c + d) * 0.25,
        heightFn: (v) => v * 1.15,
        fillFn: belowHeatFill,
        wireFn: (v) => `rgba(245, 158, 11, ${(0.18 + v * 0.55).toFixed(2)})`,
        wireWidth: 0.75,
      });
    }

    // 2. CURRENT ROOM Stratum (0.0m Floor Wireframe Terrain + Signal/Motion Heatmap; flat in 2D mode)
    if (state.layers.room && snap?.motion_grid?.values && snap?.coverage_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.motion_grid, {
        baseZ: 0.0,
        label: mode2d
          ? `2D ROOM MAP | ${fp.width_m.toFixed(0)}m x ${fp.height_m.toFixed(0)}m`
          : `CURRENT ROOM (0.0m) | ${fp.width_m.toFixed(0)}m x ${fp.height_m.toFixed(0)}m`,
        labelColor: "#38bdf8",
        sampleValue: (c, r, cols) => {
          const idx = r * cols + c;
          const dbm = snap.coverage_grid.values[idx] ?? -75;
          const sigNorm = Math.max(0, Math.min(1, (dbm + 90) / 50));
          const mot = snap.motion_grid.values[idx] || 0;
          return { sigNorm, mot };
        },
        avgVal: (a, b, c, d) => ({
          sigNorm: (a.sigNorm + b.sigNorm + c.sigNorm + d.sigNorm) * 0.25,
          mot: (a.mot + b.mot + c.mot + d.mot) * 0.25,
        }),
        heightFn: (v) => {
          if (mode2d) return 0;
          if (state.reliefMode === "motion") return v.mot * 2.25;
          if (state.reliefMode === "signal") return v.sigNorm * 1.45;
          return v.sigNorm * 0.85 + v.mot * 1.85;
        },
        fillFn: (v) => roomHeatFill(v.sigNorm, v.mot, 0.34),
        wireFn: (v) => {
          if (v.mot > 0.22 && state.reliefMode !== "signal") {
            return `rgba(251, 113, 133, ${(0.35 + v.mot * 0.6).toFixed(2)})`;
          }
          return `rgba(56, 189, 248, ${(0.18 + v.sigNorm * 0.45).toFixed(2)})`;
        },
        wireWidth: 0.85,
      });
    }

    // 3. Single-Room Architectural Wireframe Box (2D perimeter when in 2D mode)
    drawRoomWireframeBox(ctx, cam, fp, mode2d);

    // 4. Animated Volumetric Z-Scan Sweep Slice (3D mode only)
    if (!mode2d && state.layers.sweep) {
      const minZ = state.layers.below ? -3.0 : 0.0;
      const maxZ = state.layers.above ? 3.6 : 3.2;
      const t = 0.5 - 0.5 * Math.cos(state.sweepPhase);
      const sz = minZ + t * (maxZ - minZ);
      const s0 = cam.project(0.4, 0.4, sz);
      const s1 = cam.project(fp.width_m - 0.4, 0.4, sz);
      const s2 = cam.project(fp.width_m - 0.4, fp.height_m - 0.4, sz);
      const s3 = cam.project(0.4, fp.height_m - 0.4, sz);

      ctx.save();
      ctx.beginPath();
      ctx.moveTo(s0.x, s0.y);
      ctx.lineTo(s1.x, s1.y);
      ctx.lineTo(s2.x, s2.y);
      ctx.lineTo(s3.x, s3.y);
      ctx.closePath();
      ctx.fillStyle = "rgba(6, 182, 212, 0.045)";
      ctx.fill();
      ctx.strokeStyle = "rgba(103, 232, 249, 0.48)";
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.restore();
    }

    // 5. 3D RF Mesh Links (Sensing Beams & Backhaul Topology)
    if (state.layers.links && snap?.links) {
      for (const lk of snap.links) {
        const z1 = lk.z1 ?? 1.6;
        const z2 = lk.z2 ?? 1.1;
        // Skip links connected exclusively to hidden vertical strata
        if (!state.layers.above && (z1 > 3.2 || z2 > 3.2)) continue;
        if (!state.layers.below && (z1 < -0.5 || z2 < -0.5)) continue;

        const a = cam.project(lk.x1, lk.y1, mode2d ? 0 : z1);
        const b = cam.project(lk.x2, lk.y2, mode2d ? 0 : z2);
        const m = lk.motion_score || 0;

        ctx.save();
        ctx.beginPath();
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);

        if (lk.kind === "backhaul") {
          ctx.setLineDash([4, 4]);
          ctx.strokeStyle = "rgba(168, 85, 247, 0.34)";
          ctx.lineWidth = 1.15;
        } else if (m > 0.32) {
          ctx.strokeStyle = `rgba(244, 63, 94, ${(0.5 + m * 0.48).toFixed(2)})`;
          ctx.lineWidth = 2.4;
        } else if (m > 0.15) {
          ctx.strokeStyle = `rgba(245, 158, 11, ${(0.38 + m * 0.42).toFixed(2)})`;
          ctx.lineWidth = 1.7;
        } else {
          ctx.strokeStyle = "rgba(6, 182, 212, 0.32)";
          ctx.lineWidth = 1.1;
        }
        ctx.stroke();
        ctx.restore();
      }
    }

    // 6. ABOVE Stratum (+3.6m Upper Floor Wireframe + Heatmap, 3D mode only)
    if (!mode2d && state.layers.above && snap?.above_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.above_grid, {
        baseZ: 3.6,
        label: "ABOVE (+3.4m) | UPPER FLOOR RF SCAN",
        labelColor: "#c084fc",
        sampleValue: (c, r, cols) => snap.above_grid.values[r * cols + c] || 0,
        avgVal: (a, b, c, d) => (a + b + c + d) * 0.25,
        heightFn: (v) => v * 1.25,
        fillFn: aboveHeatFill,
        wireFn: (v) => `rgba(168, 85, 247, ${(0.20 + v * 0.55).toFixed(2)})`,
        wireWidth: 0.75,
      });
    }

    // 7. Survey Fingerprints on Room Floor
    for (const pt of fp.fingerprints || []) {
      const s = cam.project(pt.x, pt.y, 0.08);
      ctx.beginPath();
      ctx.arc(s.x, s.y, 4.8, 0, Math.PI * 2);
      ctx.fillStyle = "rgba(232, 121, 249, 0.9)";
      ctx.fill();
      ctx.strokeStyle = "#fdf4ff";
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.font = "10px ui-monospace, monospace";
      ctx.fillStyle = "#f5d0fe";
      ctx.fillText(`${pt.mean_rssi.toFixed(0)}dBm`, s.x + 7, s.y + 3);
    }

    // 8. Center Computer Marker ("YOU" = Dark Red Triangle) + Approx Range Ring + Direct Vector to Connected Wi-Fi
    const primaryMesh = (snap?.mesh_nodes || []).find((n) => n.is_primary) || (snap?.mesh_nodes || [])[0] || null;
    const youAnchor = getYouAnchor();

    // Draw approximate distance range circle on floor plane around YOU when connected Wi-Fi is known
    if (primaryMesh && state.layers.room) {
      const ringR = Math.max(0.8, Math.min(Math.min(fp.width_m, fp.height_m) * 0.46, primaryMesh.est_distance_m));
      ctx.save();
      ctx.beginPath();
      const segs = 40;
      for (let i = 0; i <= segs; i++) {
        const ang = (i / segs) * Math.PI * 2;
        const rp = cam.project(youAnchor.x + Math.cos(ang) * ringR, youAnchor.y + Math.sin(ang) * ringR, 0.04);
        if (i === 0) ctx.moveTo(rp.x, rp.y);
        else ctx.lineTo(rp.x, rp.y);
      }
      ctx.setLineDash([5, 4]);
      ctx.strokeStyle = "rgba(220, 38, 38, 0.5)";
      ctx.lineWidth = 1.3;
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.restore();

      // Highlighted YOU <-> Connected Wi-Fi Range Vector Line
      const youPos = cam.project(youAnchor.x, youAnchor.y, mode2d ? 0 : 1.1);
      const apPos = cam.project(primaryMesh.x, primaryMesh.y, mode2d ? 0 : primaryMesh.z);
      ctx.save();
      ctx.beginPath();
      ctx.moveTo(youPos.x, youPos.y);
      ctx.lineTo(apPos.x, apPos.y);
      ctx.strokeStyle = "#ef4444";
      ctx.lineWidth = 2.6;
      ctx.shadowColor = "rgba(220, 38, 38, 0.7)";
      ctx.shadowBlur = 9;
      ctx.stroke();
      ctx.shadowBlur = 0;
      ctx.restore();
    }

    for (const a of fp.anchors || []) {
      const isYou = a.role === "sensor" && (a.node_id === "local" || a.id === "rx-local" || a.label === "Host Scanner" || a.label === "YOU");
      const az = mode2d ? 0 : (a.role === "sensor" ? 1.1 : 1.7);
      const foot = cam.project(a.x, a.y, 0);
      const pos = cam.project(a.x, a.y, az);

      ctx.save();
      if (!mode2d) {
        ctx.beginPath();
        ctx.moveTo(foot.x, foot.y);
        ctx.lineTo(pos.x, pos.y);
        ctx.strokeStyle = isYou ? "rgba(220, 38, 38, 0.78)" : "rgba(56, 189, 248, 0.55)";
        ctx.setLineDash([2, 3]);
        ctx.lineWidth = isYou ? 1.6 : 1.1;
        ctx.stroke();
        ctx.setLineDash([]);
      }

      if (isYou) {
        // Dark red pulsing floor locator rings + dark red triangle for YOU
        const pulse = 6 + 3.8 * (0.5 + 0.5 * Math.sin(state.sweepPhase * 2.2));
        ctx.beginPath();
        ctx.arc(foot.x, foot.y, pulse, 0, Math.PI * 2);
        ctx.strokeStyle = "rgba(220, 38, 38, 0.6)";
        ctx.lineWidth = 1.4;
        ctx.stroke();

        ctx.beginPath();
        ctx.arc(foot.x, foot.y, 3.8, 0, Math.PI * 2);
        ctx.fillStyle = "#991b1b";
        ctx.fill();

        if (mode2d) {
          draw2DDarkRedTriangle(ctx, pos.x, pos.y, 11);
        } else {
          drawDarkRedPyramid3D(ctx, cam, a.x, a.y, az, 0.34, 0.72);
        }
      } else {
        // Manually pinned Wi-Fi APs: 3D cube in 3D mode, square in 2D mode
        if (mode2d) {
          draw2DWifiSquare(ctx, pos.x, pos.y, 11, "rgba(14, 165, 233, 0.88)", "#e0f2fe", false);
        } else {
          draw3DCube(ctx, cam, a.x, a.y, az, 0.21, CUBE_PALETTES.primary, false);
        }
        drawBadge(ctx, pos.x + 12, pos.y - 4, a.label || "AP", "#7dd3fc");
      }
      ctx.restore();
    }

    // 9. Auto-Mapped 3D Mesh Wi-Fi Nodes (Squares with Approx Location from YOU)
    if (snap?.mesh_nodes) {
      const sortedNodes = [...snap.mesh_nodes].sort(
        (a, b) => cam.project(b.x, b.y, b.z).depth - cam.project(a.x, a.y, a.z).depth
      );

      for (const mn of sortedNodes) {
        if (mn.layer === "above" && !state.layers.above) continue;
        if (mn.layer === "below" && !state.layers.below) continue;
        if (mn.layer === "room" && !state.layers.room) continue;

        const pos = cam.project(mn.x, mn.y, mode2d ? 0 : mn.z);
        const foot = cam.project(mn.x, mn.y, 0);
        const loc = describeMeshLocation(mn, youAnchor);

        ctx.save();
        if (!mode2d) {
          // Elevation plumb line connecting node to room floor plane (0m)
          ctx.beginPath();
          ctx.moveTo(foot.x, foot.y);
          ctx.lineTo(pos.x, pos.y);
          ctx.setLineDash([3, 3]);
          ctx.strokeStyle = mn.is_primary
            ? "rgba(56, 189, 248, 0.72)"
            : mn.layer === "above"
            ? "rgba(168, 85, 247, 0.65)"
            : mn.layer === "below"
            ? "rgba(245, 158, 11, 0.65)"
            : "rgba(6, 182, 212, 0.62)";
          ctx.lineWidth = 1.2;
          ctx.stroke();
          ctx.setLineDash([]);

          // Floor shadow footprint square
          ctx.fillStyle = "rgba(148, 163, 184, 0.45)";
          ctx.fillRect(foot.x - 2.5, foot.y - 2.5, 5, 5);
        }
        // Pulsing beacon ring when identifying Router with Mesh OFF
        if (mn.is_primary && !state.autoMesh) {
          const rPulse = (mode2d ? 11 : 7) + 4 * (0.5 + 0.5 * Math.sin(state.sweepPhase * 2.0));
          ctx.beginPath();
          ctx.arc(foot.x, foot.y, rPulse, 0, Math.PI * 2);
          ctx.strokeStyle = "rgba(56, 189, 248, 0.78)";
          ctx.lineWidth = 1.6;
          ctx.stroke();
        }

        if (mode2d) {
          const fillCol = mn.is_primary
            ? "rgba(14, 165, 233, 0.9)"
            : mn.layer === "above"
            ? "rgba(168, 85, 247, 0.86)"
            : mn.layer === "below"
            ? "rgba(245, 158, 11, 0.86)"
            : "rgba(6, 182, 212, 0.86)";
          const strokeCol = mn.is_primary
            ? "#e0f2fe"
            : mn.layer === "above"
            ? "#f3e8ff"
            : mn.layer === "below"
            ? "#fef3c7"
            : "#cffafe";
          draw2DWifiSquare(ctx, pos.x, pos.y, mn.is_primary ? 14 : 11, fillCol, strokeCol, mn.is_primary);
        } else {
          const pal = mn.is_primary
            ? CUBE_PALETTES.primary
            : mn.layer === "above"
            ? CUBE_PALETTES.above
            : mn.layer === "below"
            ? CUBE_PALETTES.below
            : CUBE_PALETTES.room;
          draw3DCube(ctx, cam, mn.x, mn.y, mn.z, mn.is_primary ? 0.25 : 0.20, pal, mn.is_primary);
        }

        const shortName = (mn.ssid || "").length > 14 ? mn.ssid.slice(0, 13) + ".." : (mn.ssid || mn.id);
        const tag = mn.is_primary
          ? (!state.autoMesh
              ? `ROUTER: ${shortName} | ${loc.shortTag}`
              : `${shortName} [MAIN] ${loc.shortTag}`)
          : `${shortName} | ${loc.shortTag}`;
        const textCol = mn.is_primary
          ? "#7dd3fc"
          : mn.layer === "above"
          ? "#d8b4fe"
          : mn.layer === "below"
          ? "#fcd34d"
          : "#67e8f9";
        drawBadge(ctx, pos.x + 11, pos.y - 2, tag, textCol);
        ctx.restore();
      }
    }

    // 9b. Foreground Callouts for YOU (Dark Red Triangle Badge) & Connected Wi-Fi / Router Range Pill
    {
      const youPos = cam.project(youAnchor.x, youAnchor.y, mode2d ? 0 : 1.1);
      drawFramedBadge(ctx, youPos.x - 18, youPos.y - 20, "YOU", "#fee2e2", "rgba(127, 29, 29, 0.96)", "#f87171", true);
      if (primaryMesh) {
        const apPos = cam.project(primaryMesh.x, primaryMesh.y, mode2d ? 0 : primaryMesh.z);
        const loc = describeMeshLocation(primaryMesh, youAnchor);
        const mx = (youPos.x + apPos.x) * 0.5 + 4;
        const my = (youPos.y + apPos.y) * 0.5 + 22;
        const wifiShort = (primaryMesh.ssid || "Wi-Fi").length > 14 ? primaryMesh.ssid.slice(0, 13) + ".." : (primaryMesh.ssid || "Wi-Fi");
        const destLabel = !state.autoMesh ? `Router (${wifiShort})` : wifiShort;
        drawFramedBadge(ctx, mx, my, `~${primaryMesh.est_distance_m.toFixed(1)}m ${loc.dir} -> ${destLabel}`, "#fee2e2", "rgba(127, 29, 29, 0.95)", "#fca5a5", true);
      }
    }

    // 10. 3D/2D Tracked Movement Targets (Distinct Per-Target Colors + 10-Minute Dotted Movement Trails)
    if (snap?.targets) {
      const nowMs = Date.parse(snap.timestamp) || Date.now();
      snap.targets.forEach((tg, tgIdx) => {
        const pal = getTargetPalette(tg, tgIdx);
        const isActive = tg.active !== false;
        const tz = mode2d ? 0 : (tg.z ?? 1.2);
        const trailZ = mode2d ? 0 : tz * 0.65;

        // Dotted movement trail retained for 10 minutes before disappearing
        let latestPt = null;
        if (tg.trail && tg.trail.length > 1) {
          ctx.save();
          ctx.lineCap = "round";
          ctx.setLineDash([2, 6]);
          for (let i = 1; i < tg.trail.length; i++) {
            const ptA = tg.trail[i - 1];
            const ptB = tg.trail[i];
            const ptTs = ptB.ts || 0;
            const ageMs = ptTs > 0 ? Math.max(0, nowMs - ptTs) : 0;
            if (ageMs >= TRAIL_TTL_MS) continue;
            const timeFade = 1 - ageMs / TRAIL_TTL_MS;
            const posFade = 0.35 + (i / tg.trail.length) * 0.65;
            const baseAlpha = isActive ? (0.28 + timeFade * posFade * 0.72) : (0.18 + timeFade * posFade * 0.62);
            const p0 = cam.project(ptA.x, ptA.y, trailZ);
            const p1 = cam.project(ptB.x, ptB.y, trailZ);
            ctx.beginPath();
            ctx.moveTo(p0.x, p0.y);
            ctx.lineTo(p1.x, p1.y);
            ctx.strokeStyle = `rgba(${pal.rgb}, ${Math.min(1, baseAlpha).toFixed(2)})`;
            ctx.lineWidth = isActive ? 3.0 : 2.5;
            ctx.stroke();
            latestPt = ptB;
          }
          ctx.setLineDash([]);
          ctx.restore();
        }

        if (!isActive) {
          // Departed target: keep its 10-minute dotted trail and show a subtle faded last-seen ring
          const endPt = latestPt || (tg.trail && tg.trail.length > 0 ? tg.trail[tg.trail.length - 1] : null);
          if (endPt) {
            const ageMs = endPt.ts > 0 ? Math.max(0, nowMs - endPt.ts) : 0;
            if (ageMs < TRAIL_TTL_MS) {
              const remainMs = TRAIL_TTL_MS - ageMs;
              const remTag = remainMs >= 60000
                ? `${Math.ceil(remainMs / 60000)}m`
                : `${Math.max(1, Math.ceil(remainMs / 1000))}s`;
              const fade = Math.max(0.28, 1 - ageMs / TRAIL_TTL_MS);
              const ep = cam.project(endPt.x, endPt.y, trailZ);
              ctx.save();
              ctx.beginPath();
              ctx.arc(ep.x, ep.y, 4.5, 0, Math.PI * 2);
              ctx.fillStyle = `rgba(${pal.rgb}, ${(fade * 0.35).toFixed(2)})`;
              ctx.fill();
              ctx.strokeStyle = `rgba(${pal.rgb}, ${(fade * 0.9).toFixed(2)})`;
              ctx.lineWidth = 1.6;
              ctx.stroke();
              ctx.globalAlpha = Math.max(0.45, fade);
              drawBadge(ctx, ep.x + 8, ep.y + 3, `${tg.label} (${remTag})`, pal.badge);
              ctx.restore();
            }
          }
          return;
        }

        const p = cam.project(tg.x, tg.y, tz);
        const foot = cam.project(tg.x, tg.y, 0);

        // Dotted heading projection arrow when target is moving
        if (tg.speed_mps > 0.12) {
          const lead = cam.project(tg.x + tg.vx * 0.75, tg.y + tg.vy * 0.75, tz);
          ctx.save();
          ctx.lineCap = "round";
          ctx.setLineDash([2, 5]);
          ctx.beginPath();
          ctx.moveTo(p.x, p.y);
          ctx.lineTo(lead.x, lead.y);
          ctx.strokeStyle = `rgba(${pal.rgb}, 0.9)`;
          ctx.lineWidth = 2.6;
          ctx.stroke();
          ctx.setLineDash([]);
          ctx.restore();
        }

        ctx.save();
        if (!mode2d) {
          ctx.beginPath();
          ctx.moveTo(foot.x, foot.y);
          ctx.lineTo(p.x, p.y);
          ctx.strokeStyle = `rgba(${pal.rgb}, 0.6)`;
          ctx.setLineDash([2, 3]);
          ctx.lineWidth = 1.2;
          ctx.stroke();
          ctx.setLineDash([]);
        }

        // 3D Mode: glowing 3D orb; 2D Mode: flat circle (each in its unique target color)
        if (mode2d) {
          draw2DTargetCircle(ctx, p.x, p.y, 7, pal);
        } else {
          draw3DOrb(ctx, p.x, p.y, 9.5, pal);
        }

        drawBadge(ctx, p.x + 13, p.y + 3, `${tg.label} [${(tg.layer || "room").toUpperCase()}]`, pal.badge);
        ctx.restore();
      });
    }

    // 11. Hover Floor Reticle (when picking Survey / Pin AP)
    if (state.hoverWorld && state.tool !== "orbit") {
      const hp = cam.project(state.hoverWorld.x, state.hoverWorld.y, 0.05);
      ctx.save();
      ctx.beginPath();
      ctx.arc(hp.x, hp.y, 8, 0, Math.PI * 2);
      ctx.strokeStyle = "#67e8f9";
      ctx.lineWidth = 1.5;
      ctx.stroke();
      ctx.restore();
    }

    ctx.restore();
  }

  function drawBadge(ctx, x, y, text, color) {
    ctx.save();
    ctx.font = "600 10px ui-monospace, monospace";
    const w = ctx.measureText(text).width + 8;
    ctx.fillStyle = "rgba(6, 10, 18, 0.78)";
    ctx.fillRect(x - 3, y - 10, w, 14);
    ctx.fillStyle = color;
    ctx.fillText(text, x + 1, y);
    ctx.restore();
  }

  function drawFramedBadge(ctx, x, y, text, textColor, bgColor, borderColor, centered) {
    ctx.save();
    ctx.font = "700 11px ui-monospace, monospace";
    const w = ctx.measureText(text).width + 12;
    const h = 18;
    const bx = centered ? x - w / 2 : x;
    const by = y - h / 2;
    ctx.fillStyle = bgColor;
    ctx.strokeStyle = borderColor;
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    ctx.roundRect(bx, by, w, h, 4);
    ctx.fill();
    ctx.stroke();
    ctx.fillStyle = textColor;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(text, bx + w / 2, by + h / 2 + 0.5);
    ctx.restore();
  }

  // ---------- 60 FPS Animation Loop for Smooth 3D Z-Scan Sweep ----------
  function animLoop() {
    if (state.layers.sweep) {
      state.sweepPhase += 0.025;
      if (state.floorplan) {
        render3DScene();
      }
    }
    requestAnimationFrame(animLoop);
  }
  requestAnimationFrame(animLoop);

  // ---------- Waveform & CSI Mini Charts ----------
  function renderWaveform() {
    const snap = state.telemetry;
    if (!snap?.history) return;
    const dpr = window.devicePixelRatio || 1;
    const rect = waveCanvas.getBoundingClientRect();
    const w = Math.floor(rect.width * dpr);
    const h = Math.floor(rect.height * dpr);
    if (waveCanvas.width !== w || waveCanvas.height !== h) {
      waveCanvas.width = w;
      waveCanvas.height = h;
    }

    const ctx = waveCtx;
    const cw = rect.width;
    const ch = rect.height;
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, cw, ch);

    ctx.strokeStyle = "rgba(148,163,184,0.1)";
    ctx.lineWidth = 1;
    for (let i = 1; i <= 3; i++) {
      const y = (ch / 4) * i;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(cw, y);
      ctx.stroke();
    }

    const thresh = state.floorplan?.calibration?.motion_threshold || 0.26;
    const ty = ch - thresh * (ch - 14) - 7;
    ctx.save();
    ctx.setLineDash([4, 4]);
    ctx.strokeStyle = "rgba(245, 158, 11, 0.65)";
    ctx.beginPath();
    ctx.moveTo(0, ty);
    ctx.lineTo(cw, ty);
    ctx.stroke();
    ctx.restore();

    const pts = snap.history;
    if (pts.length >= 2) {
      const step = cw / Math.max(1, pts.length - 1);
      ctx.beginPath();
      ctx.moveTo(0, ch);
      for (let i = 0; i < pts.length; i++) {
        ctx.lineTo(i * step, ch - pts[i].motion * (ch - 14) - 7);
      }
      ctx.lineTo(cw, ch);
      ctx.closePath();
      const grad = ctx.createLinearGradient(0, 0, 0, ch);
      grad.addColorStop(0, "rgba(244, 63, 94, 0.42)");
      grad.addColorStop(1, "rgba(6, 182, 212, 0.04)");
      ctx.fillStyle = grad;
      ctx.fill();

      ctx.beginPath();
      for (let i = 0; i < pts.length; i++) {
        const x = i * step;
        const y = ch - pts[i].motion * (ch - 14) - 7;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = "#f43f5e";
      ctx.lineWidth = 1.8;
      ctx.stroke();

      ctx.beginPath();
      for (let i = 0; i < pts.length; i++) {
        const x = i * step;
        const y = ch - pts[i].csi * (ch - 14) - 7;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = "#06b6d4";
      ctx.lineWidth = 1.2;
      ctx.stroke();

      el.chartRssiVal.textContent = `${pts[pts.length - 1].rssi.toFixed(1)} dBm`;
    }
    ctx.restore();
  }

  function renderCSISpectrum() {
    if (!UDP_CSI_UI_ENABLED) return;
    const bins = state.telemetry?.csi_spectrum || [];
    const dpr = window.devicePixelRatio || 1;
    const rect = csiCanvas.getBoundingClientRect();
    const w = Math.floor(rect.width * dpr);
    const h = Math.floor(rect.height * dpr);
    if (csiCanvas.width !== w || csiCanvas.height !== h) {
      csiCanvas.width = w;
      csiCanvas.height = h;
    }

    const ctx = csiCtx;
    const cw = rect.width;
    const ch = rect.height;
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, cw, ch);

    if (bins.length === 0) {
      ctx.fillStyle = "#5d7290";
      ctx.font = "11px -apple-system, sans-serif";
      ctx.fillText("RSSI-only driver (connect UDP CSI for subcarriers)", 10, ch / 2 + 4);
      el.csiBinsTag.textContent = "RSSI only";
      ctx.restore();
      return;
    }

    el.csiBinsTag.textContent = `${bins.length} bins`;
    const maxAmp = Math.max(45, ...bins);
    const barW = Math.max(2, cw / bins.length - 1);
    for (let i = 0; i < bins.length; i++) {
      const norm = Math.max(0, Math.min(1, bins[i] / maxAmp));
      const bh = norm * (ch - 14);
      ctx.fillStyle = norm > 0.72 ? "#f43f5e" : norm > 0.48 ? "#06b6d4" : "#38bdf8";
      ctx.fillRect(i * (cw / bins.length), ch - bh - 4, barW, bh);
    }
    ctx.restore();
  }

  // ---------- DOM Dashboard Updates ----------
  function updateDashboardDOM() {
    const snap = state.telemetry;
    if (!snap) return;

    if (
      typeof snap.auto_mesh === "boolean" &&
      snap.auto_mesh !== state.autoMesh &&
      Date.now() > (state.meshToggleLockUntil || 0)
    ) {
      state.autoMesh = snap.auto_mesh;
      el.btnMeshToggle.classList.toggle("active", state.autoMesh);
      el.btnMeshToggle.textContent = state.autoMesh ? "AUTO: ON" : "AUTO: OFF";
    }

    const ms = snap.motion_state || "calm";
    el.motionPill.className = `motion-pill state-${ms}`;
    el.motionLabel.textContent = ms === "active" ? "ACTIVE MOVEMENT" : ms === "subtle" ? "SUBTLE MOTION" : "CALM";
    el.motionVal.textContent = (snap.motion_index || 0).toFixed(2);
    el.headerRate.textContent = `${(snap.capture.sample_rate_hz || 0).toFixed(1)} Hz`;
    if (el.headerMeshLabel) {
      el.headerMeshLabel.textContent = state.autoMesh ? "MESH" : "ROUTER";
    }
    el.headerMesh.textContent = String((snap.mesh_nodes || []).length);
    el.headerLinks.textContent = String((snap.links || []).length);
    const activeTargets = (snap.targets || []).filter((t) => t.active !== false);
    el.headerTargets.textContent = String(activeTargets.length);

    const backendName = snap.capture.backend ? `${snap.capture.backend} | ` : "";
    const osName = snap.capture.os || "linux";
    el.osBadge.textContent = `${backendName}${osName}`;
    const firstWifi = snap.capture.available_ifaces?.[0];
    el.sourceIface.placeholder = firstWifi
      ? `${firstWifi} (auto Wi-Fi)`
      : (osName === "macos" || osName === "darwin") ? "auto (Wi-Fi)" : "auto (Wi-Fi)";
    const surveyTotal = String(snap.fingerprint_count || 0);
    el.surveyCount.textContent = surveyTotal;
    if (el.surveyCount2d) el.surveyCount2d.textContent = surveyTotal;

    el.sourceHealth.textContent = snap.capture.status_message || "";
    el.sourceHealth.className = `status-banner ${snap.capture.healthy ? "healthy" : "unhealthy"}`;

    if (snap.capture.available_ifaces?.length > 0) {
      el.ifaceList.innerHTML = snap.capture.available_ifaces
        .map((iface) => `<option value="${escapeHTML(iface)}"></option>`)
        .join("");
    }

    // Populate Base Station Wi-Fi Name input & known SSIDs datalist (don't overwrite while user types)
    if (snap.capture.known_ssids?.length > 0) {
      el.knownSsidList.innerHTML = snap.capture.known_ssids
        .map((name) => `<option value="${escapeHTML(name)}"></option>`)
        .join("");
    }
    if (snap.capture.connected_ssid && document.activeElement !== el.meshBaseSsid && !el.meshBaseSsid.dataset.userEdited) {
      el.meshBaseSsid.value = snap.capture.connected_ssid;
    }
    el.ssidRedactedHint.classList.toggle("hidden", !snap.capture.ssid_redacted);

    if (snap.capture.calibrating) {
      el.calWrap.classList.remove("hidden");
      el.calBar.style.width = `${snap.capture.calibrate_pct}%`;
      el.btnCalibrate.textContent = `Calibrating... ${snap.capture.calibrate_pct}%`;
    } else {
      el.calWrap.classList.add("hidden");
      el.btnCalibrate.textContent = "Calibrate Calm Baseline (3s)";
    }

    if (snap.capture.recording) {
      el.btnRecordToggle.textContent = "Stop Recording";
      el.btnRecordToggle.classList.add("btn-danger");
    } else {
      el.btnRecordToggle.textContent = "Start Recording";
      el.btnRecordToggle.classList.remove("btn-danger");
    }

    const simActive = snap.simulator && snap.simulator.active;
    el.simPanel.classList.toggle("hidden", !simActive);
    if (simActive) {
      el.btnSimPause.textContent = snap.simulator.paused ? "Resume" : "Pause";
      el.btnSimAutowalk.textContent = snap.simulator.auto_walk ? "Auto-Walk: On" : "Auto-Walk: Off";
      el.btnSimAutowalk.classList.toggle("active", snap.simulator.auto_walk);
      el.simCountGroup.querySelectorAll("button").forEach((b) => {
        b.classList.toggle("active", Number(b.dataset.count) === snap.simulator.person_count);
      });
    }

    // Live YOU (Computer) <-> Connected Wi-Fi / Router Proximity HUD + Approx Mesh / Router Locations HUD
    const youAnchor = getYouAnchor();
    const nodes = snap.mesh_nodes || [];
    const primary = nodes.find((n) => n.is_primary) || nodes[0];
    if (primary) {
      const pLoc = describeMeshLocation(primary, youAnchor);
      const genTag = primary.wifi_gen ? ` | ${primary.wifi_gen}` : "";
      el.proxWifi.textContent = state.autoMesh
        ? (primary.ssid || "Connected Wi-Fi")
        : `Router: ${primary.ssid || "Connected Wi-Fi"}`;
      el.proxDist.textContent = `~${primary.est_distance_m.toFixed(1)}m ${pLoc.dir}`;
      el.proxRssi.textContent = `${primary.rssi.toFixed(1)} dBm | ${pLoc.floorLong} | Ch${primary.channel || "-"} ${primary.band}${genTag}`;
    } else {
      el.proxWifi.textContent = snap.capture.connected_ssid || "Scanning Wi-Fi...";
      el.proxDist.textContent = "-- m";
      el.proxRssi.textContent = "-- dBm";
    }

    const satellites = nodes.filter((n) => !n.is_primary);
    if (!state.autoMesh) {
      if (el.meshHudTitle) {
        el.meshHudTitle.textContent = "ROUTER LOCATION (FROM YOU)";
      }
      if (primary) {
        const pLoc = describeMeshLocation(primary, youAnchor);
        const zStr = `${primary.z >= 0 ? "+" : ""}${primary.z.toFixed(1)}m`;
        const genTag = primary.wifi_gen ? ` | ${primary.wifi_gen}` : "";
        el.meshHudRows.innerHTML = `
          <div class="mesh-hud-row">
            <span class="mesh-hud-name"><i class="mesh-hud-sq" style="background:#0ea5e9;"></i>Router (${escapeHTML(primary.ssid || "Wi-Fi")})</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.shortTag)}</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Position (X,Y,Z)</span>
            <span class="mesh-hud-loc">(${primary.x.toFixed(1)}m, ${primary.y.toFixed(1)}m, ${zStr})</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Signal</span>
            <span class="mesh-hud-loc">${primary.rssi.toFixed(0)} dBm | Ch${primary.channel || "-"} ${escapeHTML(primary.band)}${escapeHTML(genTag)}</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Elevation</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.floorLong)}</span>
          </div>
        `;
      } else {
        el.meshHudRows.innerHTML = `<div style="color:#64748b;">Locating connected router...</div>`;
      }
    } else {
      if (el.meshHudTitle) {
        el.meshHudTitle.textContent = "APPROX MESH LOCATIONS (FROM YOU)";
      }
      if (satellites.length === 0 && primary) {
        const pLoc = describeMeshLocation(primary, youAnchor);
        el.meshHudRows.innerHTML = `
          <div class="mesh-hud-row">
            <span class="mesh-hud-name"><i class="mesh-hud-sq" style="background:#0ea5e9;"></i>Router (${escapeHTML(primary.ssid || "Wi-Fi")})</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.shortTag)}</span>
          </div>
          <div style="color:#64748b;">Scanning for satellite mesh nodes...</div>
        `;
      } else if (satellites.length === 0) {
        el.meshHudRows.innerHTML = `<div style="color:#64748b;">Waiting for satellite mesh nodes...</div>`;
      } else {
        el.meshHudRows.innerHTML = satellites.map((mn, idx) => {
          const loc = describeMeshLocation(mn, youAnchor);
          const sqCol = mn.layer === "above" ? "#a855f7" : mn.layer === "below" ? "#f59e0b" : "#06b6d4";
          const label = `Mesh #${idx + 1} (Ch${mn.channel || "-"})`;
          return `
            <div class="mesh-hud-row">
              <span class="mesh-hud-name"><i class="mesh-hud-sq" style="background:${sqCol};"></i>${escapeHTML(label)}</span>
              <span class="mesh-hud-loc">${escapeHTML(loc.shortTag)}</span>
            </div>
          `;
        }).join("");
      }
    }

    // 3D Vertical Scan Strata Cards (Above / Room / Below)
    const layers = snap.layers || [];
    el.strataList.innerHTML = layers.map((ly) => {
      const pct = Math.min(100, Math.round((ly.motion_level || 0) * 100));
      const fillCol = ly.state === "active" ? "#f43f5e" : ly.state === "subtle" ? "#f59e0b" : "#10b981";
      const nodeNoun = state.autoMesh
        ? (ly.node_count === 1 ? "mesh AP" : "mesh APs")
        : (ly.node_count === 1 ? "router" : "routers");
      return `
        <div class="room-card layer-${ly.layer} state-${ly.state}">
          <div class="room-top">
            <span class="room-name">${escapeHTML(ly.label)}</span>
            <span class="room-badge ${ly.state}">${ly.state}</span>
          </div>
          <div class="room-meta mono">
            <span>${ly.node_count} ${nodeNoun} | Mot ${pct}%</span>
            <span>${ly.node_count > 0 ? ly.mean_rssi.toFixed(0) + " dBm" : "--"}</span>
          </div>
          <div class="meter"><div class="meter-fill" style="width:${pct}%;background:${fillCol};"></div></div>
        </div>
      `;
    }).join("");

    // Auto-Mapped Mesh Wi-Fi Nodes / Primary Router List (with explicit Approx Location + Up / Room / Down override pills)
    el.meshList.innerHTML = nodes.length === 0
      ? `<div class="hint">Waiting for Wi-Fi signals to locate router...</div>`
      : nodes.map((mn) => {
          const loc = describeMeshLocation(mn, youAnchor);
          const sqCol = mn.is_primary ? "#0ea5e9" : mn.layer === "above" ? "#a855f7" : mn.layer === "below" ? "#f59e0b" : "#06b6d4";
          const rolePrefix = mn.is_primary ? (state.autoMesh ? "[MAIN] " : "[ROUTER] ") : "";
          const genTag = mn.wifi_gen ? ` | ${mn.wifi_gen}` : "";
          return `
          <div class="mesh-card ${mn.is_primary ? "primary" : ""}">
            <div class="mesh-head">
              <span class="mesh-title" title="${escapeHTML(mn.bssid)}"><i class="mesh-hud-sq" style="display:inline-block;background:${sqCol};margin-right:5px;vertical-align:middle;"></i>${rolePrefix}${escapeHTML(mn.ssid)}</span>
              <span class="mono" style="font-size:10px;color:#7dd3fc;">${mn.rssi.toFixed(0)} dBm</span>
            </div>
            <div class="mesh-loc mono" title="${escapeHTML(loc.fullTag)}">Loc: ${escapeHTML(loc.fullTag)}</div>
            <div class="mesh-sub mono">
              <span>${mn.band} ch${mn.channel || "-"}${escapeHTML(genTag)}</span>
              <span class="layer-pills">
                <button class="layer-pill ${mn.layer === "above" ? "active-above" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="above">Up</button>
                <button class="layer-pill ${mn.layer === "room" ? "active-room" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="room">Rm</button>
                <button class="layer-pill ${mn.layer === "below" ? "active-below" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="below">Dn</button>
              </span>
            </div>
          </div>
        `;
        }).join("");

    // Detected Wi-Fi Signals Table (showing Base Station Wi-Fi Name prominently when available)
    const sigs = snap.signals || [];
    el.signalCountTag.textContent = String(sigs.length);
    const sigSorted = [...sigs].sort((a, b) => {
      const aConn = a.bssid.includes(":connected") || (a.ssid || "").toLowerCase().includes("(connected)") ? 1 : 0;
      const bConn = b.bssid.includes(":connected") || (b.ssid || "").toLowerCase().includes("(connected)") ? 1 : 0;
      if (aConn !== bConn) return bConn - aConn;
      if (b.motion_score !== a.motion_score) return b.motion_score - a.motion_score;
      return b.filtered_rssi - a.filtered_rssi;
    });
    el.signalTbody.innerHTML = sigSorted.slice(0, 22).map((sg) => {
      const mPct = Math.min(100, Math.round((sg.motion_score || 0) * 100));
      const mCol = sg.motion_score > 0.35 ? "#f43f5e" : sg.motion_score > 0.16 ? "#f59e0b" : "#10b981";
      const isRealMac = sg.bssid && !sg.bssid.startsWith("mac:") && !sg.bssid.startsWith("proc:");
      const band = sg.freq_mhz >= 5925 ? "6G" : (sg.freq_mhz >= 5000 || sg.channel > 14) ? "5G" : "2.4G";
      const genPart = sg.wifi_gen ? ` ${sg.wifi_gen}` : "";
      const subText = isRealMac
        ? `${sg.bssid.slice(0, 11)}.. | ${band}${genPart} | ~${sg.est_distance_m.toFixed(0)}m`
        : `ch${sg.channel || "-"} ${band}${genPart} | ~${sg.est_distance_m.toFixed(0)}m`;
      const isConn = sg.bssid.includes(":connected") || (sg.ssid || "").toLowerCase().includes("(connected)");
      const nameStyle = isConn ? 'style="color:#38bdf8;"' : "";
      return `
        <tr>
          <td>
            <div class="sig-name" ${nameStyle} title="${escapeHTML(sg.ssid)} (${escapeHTML(sg.bssid)})">${escapeHTML(sg.ssid || sg.bssid)}</div>
            <div class="sig-sub mono">${escapeHTML(subText)}</div>
          </td>
          <td class="mono">${sg.filtered_rssi.toFixed(1)}</td>
          <td class="mono">${sg.delta_db.toFixed(1)}</td>
          <td>
            <div class="meter"><div class="meter-fill" style="width:${mPct}%;background:${mCol};"></div></div>
          </td>
          <td>
            <button class="bind-btn" data-bind-bssid="${escapeHTML(sg.bssid)}" data-bind-ssid="${escapeHTML(sg.ssid || "AP")}" title="Pin AP on room floor">+</button>
          </td>
        </tr>
      `;
    }).join("");

    // Movement Event Log
    const evs = snap.events || [];
    el.eventList.innerHTML = evs.length === 0
      ? `<div class="hint">Waiting for movement events...</div>`
      : evs.slice(0, 12).map((ev) => {
          const ts = new Date(ev.timestamp).toLocaleTimeString([], { hour12: false });
          return `
            <div class="event-item sev-${ev.severity}">
              <span class="event-time mono">${ts}</span>
              <span>${escapeHTML(ev.message)}</span>
            </div>
          `;
        }).join("");
  }

  function escapeHTML(str) {
    return String(str || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  async function saveFloorplan() {
    if (!state.floorplan) return;
    try {
      state.floorplan = await api("PUT", "/api/floorplan", state.floorplan);
      render3DScene();
    } catch (err) {
      showToast(`Save error: ${err.message}`);
    }
  }

  // ---------- Camera Presets & Tool Switching ----------
  function setCameraPreset(preset) {
    state.camPreset = preset;
    if (preset === "side") {
      state.last3DCamPreset = "side";
      state.auto2DFromLayers = false;
      if (!state.layers.above && !state.layers.below) {
        state.layers.above = true;
        state.layers.below = true;
        syncLayerButtons();
      }
      state.cam = { yaw: -0.18, pitch: 0.19, zoom: 1.15 };
    } else if (preset === "iso") {
      state.last3DCamPreset = "iso";
      state.auto2DFromLayers = false;
      if (!state.layers.above && !state.layers.below) {
        state.layers.above = true;
        state.layers.below = true;
        syncLayerButtons();
      }
      state.cam = { yaw: -0.62, pitch: 0.48, zoom: 1.12 };
    } else if (preset === "top") {
      state.cam = { yaw: 0.0, pitch: Math.PI / 2, zoom: 1.16 };
    }
    document.querySelectorAll(".cam-btn[data-cam]").forEach((b) => {
      b.classList.toggle("active", b.dataset.cam === preset);
    });
    render3DScene();
  }

  function setTool(tool) {
    state.tool = tool;
    document.querySelectorAll(".tool-btn").forEach((b) => {
      b.classList.toggle("active", b.dataset.tool === tool);
    });
    floorCanvas.classList.toggle("tool-pick", tool !== "orbit");
    document.getElementById("opt-orbit-hint").classList.toggle("hidden", tool !== "orbit");
    document.getElementById("opt-survey").classList.toggle("hidden", tool !== "survey");
    document.getElementById("opt-anchor").classList.toggle("hidden", tool !== "anchor");
  }

  // ---------- 3D Canvas Pointer & Wheel Interaction ----------
  floorCanvas.addEventListener("pointerdown", async (e) => {
    if (!state.floorplan) return;
    const rect = floorCanvas.getBoundingClientRect();
    const sx = e.clientX - rect.left;
    const sy = e.clientY - rect.top;

    if (state.tool === "orbit" || e.button === 2) {
      state.orbitDrag = {
        x: e.clientX,
        y: e.clientY,
        yaw: state.cam.yaw,
        pitch: state.cam.pitch,
        moved: false,
      };
      floorCanvas.classList.add("dragging");
      floorCanvas.setPointerCapture(e.pointerId);
      return;
    }

    const cam = makeCamera(rect);
    const w = cam.unprojectFloor(sx, sy);

    if (state.tool === "survey") {
      const label = document.getElementById("new-survey-label").value.trim();
      try {
        const res = await api("POST", "/api/fingerprints", { x: w.x, y: w.y, label });
        state.floorplan = res.floorplan;
        render3DScene();
        showToast(`Surveyed (${w.x.toFixed(1)}m, ${w.y.toFixed(1)}m): ${res.fingerprint.mean_rssi} dBm`);
      } catch (err) {
        showToast(err.message);
      }
      return;
    }

    if (state.tool === "anchor") {
      const role = document.getElementById("new-anchor-role").value;
      const label = document.getElementById("new-anchor-label").value.trim() || (role === "sensor" ? "Host" : "AP");
      const rawId = document.getElementById("new-anchor-id").value.trim();
      const id = `${role}-${Date.now()}`;
      state.floorplan.anchors = state.floorplan.anchors || [];
      state.floorplan.anchors.push({
        id,
        label,
        role,
        bssid: role === "ap" ? rawId.toLowerCase() : "",
        node_id: role === "sensor" ? (rawId || id) : "",
        x: w.x,
        y: w.y,
        tx_power_1m: -38,
      });
      await saveFloorplan();
      showToast(`Pinned ${role.toUpperCase()} "${label}" at (${w.x.toFixed(1)}m, ${w.y.toFixed(1)}m)`);
      return;
    }

    if (state.tool === "erase") {
      await eraseNear(w.x, w.y);
    }
  });

  floorCanvas.addEventListener("pointermove", (e) => {
    if (!state.floorplan) return;
    const rect = floorCanvas.getBoundingClientRect();

    if (state.orbitDrag) {
      const dx = e.clientX - state.orbitDrag.x;
      const dy = e.clientY - state.orbitDrag.y;
      if (Math.hypot(dx, dy) > 3) state.orbitDrag.moved = true;
      state.cam.yaw = state.orbitDrag.yaw + dx * 0.008;
      if (!state.layers.above && !state.layers.below) {
        // Keep flat 2D plan view while both Above and Below layers are disabled
        state.cam.pitch = Math.PI / 2;
      } else {
        state.cam.pitch = Math.max(0.05, Math.min(Math.PI / 2, state.orbitDrag.pitch + dy * 0.008));
        if (state.camPreset === "top" && state.cam.pitch < 1.38) {
          state.camPreset = "iso";
          state.last3DCamPreset = "iso";
          document.querySelectorAll(".cam-btn[data-cam]").forEach((b) => {
            b.classList.toggle("active", b.dataset.cam === "iso");
          });
        }
      }
      render3DScene();
      return;
    }

    const cam = makeCamera(rect);
    const w = cam.unprojectFloor(e.clientX - rect.left, e.clientY - rect.top);
    state.hoverWorld = w;

    let covStr = "--";
    let motStr = "--";
    const snap = state.telemetry;
    if (snap?.coverage_grid?.cols > 0) {
      const c = Math.min(snap.coverage_grid.cols - 1, Math.max(0, Math.floor((w.x / state.floorplan.width_m) * snap.coverage_grid.cols)));
      const r = Math.min(snap.coverage_grid.rows - 1, Math.max(0, Math.floor((w.y / state.floorplan.height_m) * snap.coverage_grid.rows)));
      const idx = r * snap.coverage_grid.cols + c;
      covStr = snap.coverage_grid.values[idx].toFixed(1);
      motStr = snap.motion_grid.values[idx].toFixed(2);
    }
    el.cursorReadout.textContent = `${is2DMode() ? "2D" : "3D"} Floor: (${w.x.toFixed(2)}m, ${w.y.toFixed(2)}m) | Signal: ${covStr} dBm | Motion: ${motStr}`;
  });

  floorCanvas.addEventListener("pointerup", async (e) => {
    if (!state.orbitDrag) return;
    const wasClick = !state.orbitDrag.moved;
    state.orbitDrag = null;
    floorCanvas.classList.remove("dragging");

    // In Simulator mode, a quick click (without drag) guides Walker A to that 3D floor spot!
    if (wasClick && state.telemetry?.simulator?.active) {
      const rect = floorCanvas.getBoundingClientRect();
      const w = makeCamera(rect).unprojectFloor(e.clientX - rect.left, e.clientY - rect.top);
      try {
        await api("POST", "/api/simulator/control", { move_to_x: w.x, move_to_y: w.y });
        showToast(`Guiding Walker A to (${w.x.toFixed(1)}m, ${w.y.toFixed(1)}m)`);
      } catch (_) {}
    }
  });

  floorCanvas.addEventListener("wheel", (e) => {
    e.preventDefault();
    const factor = e.deltaY > 0 ? 0.92 : 1.08;
    state.cam.zoom = Math.max(0.55, Math.min(2.2, state.cam.zoom * factor));
    render3DScene();
  }, { passive: false });

  async function eraseNear(wx, wy) {
    const fp = state.floorplan;
    const hitRadius = 0.7;
    for (let i = (fp.anchors || []).length - 1; i >= 0; i--) {
      if (Math.hypot(fp.anchors[i].x - wx, fp.anchors[i].y - wy) < hitRadius) {
        const removed = fp.anchors.splice(i, 1)[0];
        await saveFloorplan();
        showToast(`Removed "${removed.label}"`);
        return;
      }
    }
    for (let i = (fp.fingerprints || []).length - 1; i >= 0; i--) {
      if (Math.hypot(fp.fingerprints[i].x - wx, fp.fingerprints[i].y - wy) < hitRadius) {
        state.floorplan = await api("DELETE", `/api/fingerprints?id=${encodeURIComponent(fp.fingerprints[i].id)}`);
        render3DScene();
        showToast("Removed survey point");
        return;
      }
    }
  }

  // ---------- Event Bindings ----------
  document.getElementById("camera-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".cam-btn");
    if (!btn) return;
    if (btn.id === "btn-zoom-in") {
      state.cam.zoom = Math.min(2.4, state.cam.zoom * 1.15);
      render3DScene();
      return;
    }
    if (btn.id === "btn-zoom-out") {
      state.cam.zoom = Math.max(0.55, state.cam.zoom * 0.87);
      render3DScene();
      return;
    }
    if (btn.dataset.cam) setCameraPreset(btn.dataset.cam);
  });

  document.getElementById("tool-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".tool-btn");
    if (btn) setTool(btn.dataset.tool);
  });

  document.getElementById("layer-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".layer-btn");
    if (!btn) return;
    const key = btn.dataset.layer;
    state.layers[key] = !state.layers[key];
    btn.classList.toggle("active", state.layers[key]);

    // Disabling both top (Above) and bottom (Below) layers switches cleanly into 2D mode
    if (key === "above" || key === "below") {
      if (!state.layers.above && !state.layers.below) {
        if (state.camPreset !== "top") {
          state.last3DCamPreset = state.camPreset;
        }
        state.auto2DFromLayers = true;
        setCameraPreset("top");
        showToast("Above & Below layers disabled - switched to 2D mode");
        return;
      }
      if (state.layers[key] && (state.auto2DFromLayers || state.camPreset === "top")) {
        state.auto2DFromLayers = false;
        setCameraPreset(state.last3DCamPreset || "side");
        showToast("Vertical layer enabled - switched back to 3D mode");
        return;
      }
    }
    render3DScene();
  });

  el.reliefMode.addEventListener("change", () => {
    state.reliefMode = el.reliefMode.value;
    render3DScene();
  });

  window.addEventListener("keydown", (e) => {
    if (e.target.tagName === "INPUT" || e.target.tagName === "SELECT") return;
    const map = { "1": "orbit", "2": "survey", "3": "anchor", "4": "erase" };
    if (map[e.key]) setTool(map[e.key]);
  });

  // Mesh Auto-Map Toggle, Base Station Name, Max Nodes & Per-Node Elevation Override
  el.btnMeshToggle.addEventListener("click", async () => {
    state.autoMesh = !state.autoMesh;
    state.meshToggleLockUntil = Date.now() + 700;
    el.btnMeshToggle.classList.toggle("active", state.autoMesh);
    el.btnMeshToggle.textContent = state.autoMesh ? "AUTO: ON" : "AUTO: OFF";
    await api("POST", "/api/mesh/config", { auto_mesh: state.autoMesh });
    updateDashboardDOM();
    render3DScene();
    showToast(state.autoMesh ? "Mesh Wi-Fi auto-mapping enabled" : "Mesh auto-mapping off - showing Router location");
  });

  el.meshBaseSsid.addEventListener("input", () => {
    el.meshBaseSsid.dataset.userEdited = "1";
  });
  async function applyBaseSsid() {
    const val = el.meshBaseSsid.value.trim();
    delete el.meshBaseSsid.dataset.userEdited;
    await api("POST", "/api/mesh/config", { base_ssid: val });
    showToast(val ? `Base Station Wi-Fi set to "${val}"` : "Reset Base Station Wi-Fi name to auto");
  }
  el.btnSetBaseSsid.addEventListener("click", applyBaseSsid);
  el.meshBaseSsid.addEventListener("keydown", (e) => {
    if (e.key === "Enter") applyBaseSsid();
  });

  el.sliderMeshMax.addEventListener("input", () => {
    el.valMeshMax.textContent = el.sliderMeshMax.value;
  });
  el.sliderMeshMax.addEventListener("change", async () => {
    state.meshMaxNodes = parseInt(el.sliderMeshMax.value, 10) || 7;
    await api("POST", "/api/mesh/config", { max_nodes: state.meshMaxNodes });
  });

  el.meshList.addEventListener("click", async (e) => {
    const btn = e.target.closest(".layer-pill");
    if (!btn) return;
    const bssid = btn.dataset.ovBssid;
    const layer = btn.dataset.ovLayer;
    try {
      await api("POST", "/api/mesh/config", { override_bssid: bssid, override_layer: layer });
      showToast(`Moved mesh node to ${layer.toUpperCase()} stratum`);
    } catch (err) {
      showToast(err.message);
    }
  });

  el.signalTbody.addEventListener("click", (e) => {
    const btn = e.target.closest(".bind-btn");
    if (!btn) return;
    document.getElementById("new-anchor-role").value = "ap";
    document.getElementById("new-anchor-label").value = btn.dataset.bindSsid || "Mesh-AP";
    document.getElementById("new-anchor-id").value = btn.dataset.bindBssid || "";
    setTool("anchor");
    showToast(`Click room floor to pin ${btn.dataset.bindSsid}`);
  });

  document.getElementById("btn-apply-source").addEventListener("click", async () => {
    try {
      if (!UDP_CSI_UI_ENABLED && el.sourceMode.value === "udp_csi") {
        showToast("UDP CSI is disabled in the UI");
        return;
      }
      const payload = {
        mode: el.sourceMode.value,
        interface: el.sourceIface.value.trim(),
      };
      if (UDP_CSI_UI_ENABLED && el.sourceUdp) {
        payload.udp_addr = el.sourceUdp.value.trim();
      }
      await api("POST", "/api/source", payload);
      showToast(`Switched capture source to ${el.sourceMode.value}`);
    } catch (err) {
      showToast(err.message);
    }
  });

  el.sliderThreshold.addEventListener("input", () => {
    el.valThreshold.textContent = Number(el.sliderThreshold.value).toFixed(2);
  });
  el.sliderThreshold.addEventListener("change", async () => {
    const val = parseFloat(el.sliderThreshold.value);
    if (state.floorplan) state.floorplan.calibration.motion_threshold = val;
    await api("POST", "/api/source", { motion_threshold: val });
  });

  el.sliderPathloss.addEventListener("input", () => {
    el.valPathloss.textContent = Number(el.sliderPathloss.value).toFixed(2);
  });
  el.sliderPathloss.addEventListener("change", async () => {
    const val = parseFloat(el.sliderPathloss.value);
    if (state.floorplan) state.floorplan.calibration.path_loss_exponent = val;
    await api("POST", "/api/source", { path_loss_exponent: val });
  });

  el.btnCalibrate.addEventListener("click", async () => {
    try {
      await api("POST", "/api/calibration/baseline", { duration_sec: 3.0 });
      showToast("Calibrating calm room baseline for 3 seconds...");
    } catch (err) {
      showToast(err.message);
    }
  });

  el.btnSimPause.addEventListener("click", async () => {
    await api("POST", "/api/simulator/control", { paused: !(state.telemetry?.simulator?.paused) });
  });
  el.btnSimAutowalk.addEventListener("click", async () => {
    await api("POST", "/api/simulator/control", { auto_walk: !(state.telemetry?.simulator?.auto_walk) });
  });
  el.simCountGroup.addEventListener("click", async (e) => {
    const btn = e.target.closest("button");
    if (btn) await api("POST", "/api/simulator/control", { person_count: Number(btn.dataset.count) });
  });
  el.sliderSimSpeed.addEventListener("input", () => {
    el.valSimSpeed.textContent = `${Number(el.sliderSimSpeed.value).toFixed(1)}x`;
  });
  el.sliderSimSpeed.addEventListener("change", async () => {
    await api("POST", "/api/simulator/control", { speed_scale: parseFloat(el.sliderSimSpeed.value) });
  });

  document.getElementById("preset-select").addEventListener("change", async (e) => {
    const preset = e.target.value;
    if (!preset) return;
    try {
      state.floorplan = await api("POST", "/api/floorplan/preset", { preset });
      render3DScene();
      showToast(`Loaded "${state.floorplan.name}"`);
    } catch (err) {
      showToast(err.message);
    }
    e.target.value = "";
  });

  document.getElementById("btn-export-fp").addEventListener("click", () => {
    if (!state.floorplan) return;
    const blob = new Blob([JSON.stringify(state.floorplan, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "wavemap-3d-room.json";
    a.click();
    URL.revokeObjectURL(url);
  });

  document.getElementById("input-import-fp").addEventListener("change", async (e) => {
    const file = e.target.files[0];
    if (!file) return;
    try {
      state.floorplan = await api("PUT", "/api/floorplan", JSON.parse(await file.text()));
      render3DScene();
      showToast(`Imported "${state.floorplan.name}"`);
    } catch (err) {
      showToast(`Import failed: ${err.message}`);
    }
    e.target.value = "";
  });

  function populateRecordings(list) {
    if (!list || list.length === 0) {
      el.recordingSelect.innerHTML = `<option value="">No recordings yet</option>`;
      return;
    }
    el.recordingSelect.innerHTML = list
      .map((r) => `<option value="${escapeHTML(r.name)}">${escapeHTML(r.name)} (${Math.max(1, Math.round(r.size_bytes / 1024))} KB)</option>`)
      .join("");
  }

  el.btnRecordToggle.addEventListener("click", async () => {
    try {
      if (state.telemetry?.capture?.recording) {
        const res = await api("POST", "/api/recordings/stop");
        populateRecordings(res.recordings);
        showToast(`Saved recording ${res.stopped}`);
      } else {
        const res = await api("POST", "/api/recordings/start", { label: "room3d" });
        showToast(`Recording RF frames to ${res.name}`);
      }
    } catch (err) {
      showToast(err.message);
    }
  });

  document.getElementById("btn-replay").addEventListener("click", async () => {
    const name = el.recordingSelect.value;
    if (!name) return;
    try {
      const res = await api("POST", "/api/recordings/replay", { name });
      showToast(`Replaying ${name} (${res.frames} frames)`);
    } catch (err) {
      showToast(err.message);
    }
  });

  document.getElementById("btn-clear-survey").addEventListener("click", async () => {
    try {
      state.floorplan = await api("DELETE", "/api/fingerprints");
      render3DScene();
      showToast("Cleared all RF survey points");
    } catch (err) {
      showToast(err.message);
    }
  });

  // SSE Telemetry Stream
  function connectSSE() {
    const es = new EventSource("/api/stream");
    es.onopen = () => {
      el.sseBadge.className = "sse-badge connected";
      el.sseText.textContent = "Live SSE";
    };
    es.onerror = () => {
      el.sseBadge.className = "sse-badge disconnected";
      el.sseText.textContent = "Reconnecting";
    };
    es.onmessage = (evt) => {
      try {
        state.telemetry = JSON.parse(evt.data);
        updateDashboardDOM();
        render3DScene();
        renderWaveform();
        renderCSISpectrum();
      } catch (_) {}
    };
  }

  function applyUdpCsiUiState() {
    const udpOpt = el.sourceMode?.querySelector('option[value="udp_csi"]');
    if (udpOpt) {
      udpOpt.disabled = !UDP_CSI_UI_ENABLED;
      udpOpt.hidden = !UDP_CSI_UI_ENABLED;
    }
    if (el.udpAddrField) {
      el.udpAddrField.classList.toggle("hidden", !UDP_CSI_UI_ENABLED);
    }
    if (el.sourceUdp) {
      el.sourceUdp.disabled = !UDP_CSI_UI_ENABLED;
    }
    if (el.csiPanel) {
      el.csiPanel.classList.toggle("hidden", !UDP_CSI_UI_ENABLED);
    }
  }

  async function init() {
    applyUdpCsiUiState();
    syncLayerButtons();
    syncLegendMode();
    try {
      const data = await api("GET", "/api/state");
      state.floorplan = data.floorplan;
      state.telemetry = data.telemetry;
      populateRecordings(data.recordings);

      if (state.telemetry?.capture?.mode && (UDP_CSI_UI_ENABLED || state.telemetry.capture.mode !== "udp_csi")) {
        el.sourceMode.value = state.telemetry.capture.mode;
      }
      if (state.floorplan?.calibration) {
        el.sliderThreshold.value = state.floorplan.calibration.motion_threshold;
        el.valThreshold.textContent = state.floorplan.calibration.motion_threshold.toFixed(2);
        el.sliderPathloss.value = state.floorplan.calibration.path_loss_exponent;
        el.valPathloss.textContent = state.floorplan.calibration.path_loss_exponent.toFixed(2);
      }

      updateDashboardDOM();
      render3DScene();
      renderWaveform();
      renderCSISpectrum();
      connectSSE();
    } catch (err) {
      showToast(`Init failed: ${err.message}`);
    }
  }

  window.addEventListener("resize", () => {
    render3DScene();
    renderWaveform();
    renderCSISpectrum();
  });

  init();
})();
