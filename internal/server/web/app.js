(() => {
  "use strict";

  const DEFAULT_TRAIL_MIN = 10;
  const MAX_TRAIL_MIN = 60;
  const TRAIL_TTL_MS = DEFAULT_TRAIL_MIN * 60 * 1000; // Default visible target trail window (10m, configurable 1-60m)
  const UDP_CSI_UI_ENABLED = false; // Toggle to true to re-enable UDP CSI controls & spectrum in UI

  const state = {
    floorplan: null,
    telemetry: null,
    camPreset: "top",
    last3DCamPreset: "iso",
    auto2DFromLayers: true,
    autoMesh: true,
    meshMaxNodes: 0, // 0 = all detected Wi-Fi signals
    meshMaxLockUntil: 0,
    meshDetectedCount: 0,
    meshToggleLockUntil: 0,
    trailRetentionMin: DEFAULT_TRAIL_MIN,
    trailSliderLockUntil: 0,
    drawerOpen: false,
    drawerTab: "setup",
    layers: {
      above: false,
      room: true,
      below: false,
      pose: true,
      walls: true,
      wireframe: true,
      heatmap: true,
      nodes: true,
      links: true,
      sweep: true,
    },
    cam: {
      yaw: 0.0,
      pitch: Math.PI / 2,
      zoom: 1.0,
    },
    camTarget: null,
    autoOrbit: false,
    pan2d: { x: 0, y: 0 },
    panTarget: null,
    lastAnimMs: 0,
    orbitDrag: null,
    hoverWorld: null,
    hoveredWall: null,
    sweepPhase: 0,
    frameTick: 0,
    toastTimer: null,
    wallInference: {
      mode: "edge",
      active_source: "edge",
      browser_model: "Qwen2.5-3B-Instruct-q4f16_1-MLC",
      local_endpoint: "http://127.0.0.1:1234",
      local_model: "",
      auto_refine_sec: 0,
      status_message: "Edge detection active (no LLM)",
    },
    wallConfigLockUntil: 0,
    llmWorker: null,
    llmBusy: false,
    browserLlmUnloaded: false,
    autoRefineTimer: null,
    sse: null,
    sseReconnectTimer: null,
    sseBackoffMs: 1500,
    initRetryTimer: null,
    lastServerOs: "",
    domCache: {
      ifaceHtml: "",
      ssidHtml: "",
      meshHudHtml: "",
      strataHtml: "",
      meshListHtml: "",
      signalHtml: "",
      peopleHtml: "",
      eventHtml: "",
    },
  };

  // Canvas & Context References
  const floorCanvas = document.getElementById("floor-canvas");
  const floorCtx = floorCanvas.getContext("2d");
  const waveCanvas = document.getElementById("waveform-canvas");
  const waveCtx = waveCanvas.getContext("2d");
  const csiCanvas = document.getElementById("csi-canvas");
  const csiCtx = csiCanvas ? csiCanvas.getContext("2d") : null;

  const el = {
    motionPill: document.getElementById("global-motion-pill"),
    motionLabel: document.getElementById("global-motion-label"),
    motionVal: document.getElementById("global-motion-val"),
    headerTargets: document.getElementById("header-targets"),
    headerWalls: document.getElementById("header-walls"),
    headerWallsChip: document.querySelector(".metric-chip-walls"),
    headerRate: document.getElementById("header-rate"),
    btnTopbarCalibrate: document.getElementById("btn-topbar-calibrate"),
    topbarCalLabel: document.getElementById("topbar-cal-label"),
    btnAutoOrbit: document.getElementById("btn-auto-orbit"),
    btnCenter2d: document.getElementById("btn-center-2d"),
    btnSettingsDrawer: document.getElementById("btn-settings-drawer"),
    settingsHealthDot: document.getElementById("settings-health-dot"),
    sseBadge: document.getElementById("sse-badge"),
    sseText: document.getElementById("sse-text"),
    drawerBackdrop: document.getElementById("drawer-backdrop"),
    settingsDrawer: document.getElementById("settings-drawer"),
    btnCloseDrawer: document.getElementById("btn-close-drawer"),
    drawerTabSetup: document.getElementById("drawer-tab-setup"),
    drawerTabSignals: document.getElementById("drawer-tab-signals"),
    osBadge: document.getElementById("os-badge"),
    captureModePill: document.getElementById("capture-mode-pill"),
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
    sliderTrailTtl: document.getElementById("slider-trail-ttl"),
    valTrailTtl: document.getElementById("val-trail-ttl"),
    legendTrail3d: document.getElementById("legend-trail-3d"),
    legendTrail2d: document.getElementById("legend-trail-2d"),
    btnCalibrate: document.getElementById("btn-calibrate"),
    calWrap: document.getElementById("cal-progress-wrap"),
    calBar: document.getElementById("cal-progress-bar"),
    strataList: document.getElementById("strata-list"),
    btnMeshToggle: document.getElementById("btn-mesh-toggle"),
    meshToggleDesc: document.getElementById("mesh-toggle-desc"),
    drawerMeshCount: document.getElementById("drawer-mesh-count"),
    drawerLinksTag: document.getElementById("drawer-links-tag"),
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
    cursorReadout: document.getElementById("cursor-readout"),
    legend3d: document.getElementById("legend-3d"),
    legend2d: document.getElementById("legend-2d"),
    chartRssiVal: document.getElementById("chart-rssi-val"),
    csiBinsTag: document.getElementById("csi-bins-tag"),
    signalCountTag: document.getElementById("signal-count-tag"),
    signalTbody: document.getElementById("signal-tbody"),
    denseposeModeTag: document.getElementById("densepose-mode-tag"),
    peopleList: document.getElementById("people-list"),
    eventCountTag: document.getElementById("event-count-tag"),
    eventList: document.getElementById("event-list"),
    toast: document.getElementById("toast"),
    proxWifi: document.getElementById("prox-wifi"),
    proxDist: document.getElementById("prox-dist"),
    proxRssi: document.getElementById("prox-rssi"),
    wallsHud: document.getElementById("walls-hud"),
    wallsHudText: document.getElementById("walls-hud-text"),
    meshHud: document.getElementById("mesh-locations-hud"),
    meshHudTitle: document.getElementById("mesh-hud-title"),
    meshHudRows: document.getElementById("mesh-hud-rows"),
    wallModeBadge: document.getElementById("wall-mode-badge"),
    wallModeGroup: document.getElementById("wall-mode-group"),
    wallModeDesc: document.getElementById("wall-mode-desc"),
    wallBrowserControls: document.getElementById("wall-browser-controls"),
    browserGpuBadge: document.getElementById("browser-gpu-badge"),
    browserLlmModel: document.getElementById("browser-llm-model"),
    browserAutoRefine: document.getElementById("browser-auto-refine"),
    btnBrowserRefine: document.getElementById("btn-browser-refine"),
    btnBrowserUnload: document.getElementById("btn-browser-unload"),
    browserLlmProgressWrap: document.getElementById("browser-llm-progress-wrap"),
    browserLlmProgressBar: document.getElementById("browser-llm-progress-bar"),
    browserLlmStatus: document.getElementById("browser-llm-status"),
    wallLocalControls: document.getElementById("wall-local-controls"),
    localLlmEndpoint: document.getElementById("local-llm-endpoint"),
    localLlmModel: document.getElementById("local-llm-model"),
    localLlmModelList: document.getElementById("local-llm-model-list"),
    localAutoRefine: document.getElementById("local-auto-refine"),
    btnLocalTest: document.getElementById("btn-local-test"),
    btnLocalRefine: document.getElementById("btn-local-refine"),
    localLlmStatus: document.getElementById("local-llm-status"),
  };

  function showToast(msg) {
    el.toast.textContent = msg;
    el.toast.classList.remove("hidden");
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => el.toast.classList.add("hidden"), 2600);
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

  // ---------- Settings & Signals Slide-Over Drawer ----------
  function setDrawerOpen(open) {
    state.drawerOpen = Boolean(open);
    el.settingsDrawer.classList.toggle("open", state.drawerOpen);
    el.settingsDrawer.setAttribute("aria-hidden", String(!state.drawerOpen));
    el.drawerBackdrop.classList.toggle("hidden", !state.drawerOpen);
    el.btnSettingsDrawer.setAttribute("aria-expanded", String(state.drawerOpen));
    if (state.drawerOpen) {
      updateDashboardDOM();
      if (state.drawerTab === "signals") {
        renderCSISpectrum();
      }
    }
  }

  function setDrawerTab(tab) {
    state.drawerTab = tab === "signals" ? "signals" : "setup";
    document.querySelectorAll(".drawer-tab").forEach((btn) => {
      const active = btn.dataset.tab === state.drawerTab;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    });
    el.drawerTabSetup.classList.toggle("hidden", state.drawerTab !== "setup");
    el.drawerTabSignals.classList.toggle("hidden", state.drawerTab !== "signals");
    if (state.drawerOpen) {
      updateDashboardDOM();
    }
    if (state.drawerTab === "signals") {
      renderCSISpectrum();
    }
  }

  // ---------- 3D / 2D Perspective Projection Engine ----------
  function clampPan2d(px, py) {
    const fp = state.floorplan || { width_m: 10, height_m: 8 };
    const maxX = Math.max(2.5, fp.width_m * 0.65);
    const maxY = Math.max(2.5, fp.height_m * 0.65);
    return {
      x: Math.max(-maxX, Math.min(maxX, px)),
      y: Math.max(-maxY, Math.min(maxY, py)),
    };
  }

  function makeCamera(rect) {
    const fp = state.floorplan || { width_m: 10, height_m: 8 };
    const mode2d = is2DMode();
    const cx = fp.width_m * 0.5 + (mode2d ? state.pan2d.x : 0);
    const cy = fp.height_m * 0.5 + (mode2d ? state.pan2d.y : 0);
    let cz = 0.0;
    let screenCYFrac = 0.52;
    if (!mode2d) {
      if (state.layers.above && !state.layers.below) {
        cz = 1.65;
        screenCYFrac = 0.56;
      } else if (!state.layers.above && state.layers.below) {
        cz = 0.1;
        screenCYFrac = 0.50;
      } else {
        cz = 0.65;
        screenCYFrac = 0.55;
      }
    }

    // Fit cleanly inside any viewport size while leaving comfortable room for HUD badges
    const baseScale =
      Math.min((rect.width * 0.78) / Math.max(4, fp.width_m), (rect.height * 0.74) / Math.max(4, fp.height_m)) *
      state.cam.zoom;
    const cosY = Math.cos(state.cam.yaw);
    const sinY = Math.sin(state.cam.yaw);
    const cosP = Math.cos(state.cam.pitch);
    const sinP = Math.sin(state.cam.pitch);
    const screenCX = rect.width * 0.5;
    const screenCY = rect.height * screenCYFrac;
    const camDist = 28.0;

    function project(wx, wy, wz) {
      const dx = wx - cx;
      const dy = wy - cy;
      const dz = wz - cz;

      const rx = dx * cosY - dy * sinY;
      const ry = dx * sinY + dy * cosY;

      const px = rx;
      const py = ry * sinP - dz * cosP;
      const pz = -(ry * cosP + dz * sinP);

      const persp = camDist / Math.max(4.0, camDist + pz);
      return {
        x: screenCX + px * baseScale * persp,
        y: screenCY + py * baseScale * persp,
        depth: pz,
        persp,
      };
    }

    function unprojectFloorRaw(sx, sy) {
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
      return { x: wx, y: wy };
    }

    function unprojectFloor(sx, sy) {
      const raw = unprojectFloorRaw(sx, sy);
      return {
        x: Math.max(0, Math.min(fp.width_m, Math.round(raw.x * 20) / 20)),
        y: Math.max(0, Math.min(fp.height_m, Math.round(raw.y * 20) / 20)),
      };
    }

    return { project, unprojectFloor, unprojectFloorRaw, baseScale };
  }

  // ---------- Color Maps for Heatmaps & Strata ----------
  function roomHeatFill(sigNorm, motVal, alpha) {
    if (motVal > 0.14) {
      const t = Math.min(1, motVal);
      if (t < 0.5) {
        const k = t * 2;
        return `rgba(${Math.round(6 + k * 239)}, ${Math.round(182 - k * 24)}, ${Math.round(212 - k * 201)}, ${alpha.toFixed(3)})`;
      }
      const k = (t - 0.5) * 2;
      return `rgba(244, ${Math.round(158 - k * 95)}, ${Math.round(11 + k * 83)}, ${(alpha + 0.16).toFixed(3)})`;
    }
    const t = Math.max(0, Math.min(1, sigNorm));
    if (t < 0.5) {
      const k = t * 2;
      return `rgba(${Math.round(14 - k * 8)}, ${Math.round(35 + k * 145)}, ${Math.round(88 + k * 124)}, ${(alpha * 0.78).toFixed(3)})`;
    }
    const k = (t - 0.5) * 2;
    return `rgba(${Math.round(6 + k * 10)}, ${Math.round(180 + k * 15)}, ${Math.round(212 - k * 83)}, ${(alpha + 0.06).toFixed(3)})`;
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
    const cols = Math.max(1, grid.cols || 20);
    const rows = Math.max(1, grid.rows || 16);
    const sampleCols = Math.min(cols, 32);
    const sampleRows = Math.min(rows, 24);

    const sxList = [];
    for (let i = 0; i <= sampleCols; i++) {
      const v = Math.round((i / sampleCols) * cols);
      if (sxList.length === 0 || sxList[sxList.length - 1] !== v) sxList.push(v);
    }

    const syList = [];
    for (let i = 0; i <= sampleRows; i++) {
      const v = Math.round((i / sampleRows) * rows);
      if (syList.length === 0 || syList[syList.length - 1] !== v) syList.push(v);
    }

    const nx = sxList.length;
    const ny = syList.length;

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
        ctx.lineWidth = opts.wireWidth || 0.75;
        ctx.stroke();
      }
    }

    const lp = cam.project(0.4, fp.height_m + 0.35, opts.baseZ);
    ctx.save();
    ctx.font = "700 10px ui-monospace, monospace";
    ctx.fillStyle = opts.labelColor;
    ctx.fillText(opts.label, lp.x, lp.y);
    ctx.restore();
  }

  // ---------- Room Perimeter, Drafting Grid & Static Floorplan Walls ----------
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

    // Crisp 1-meter drafting grid in 2D mode so spatial layout stays readable even with Heatmap off
    if (mode2d) {
      ctx.strokeStyle = "rgba(56, 189, 248, 0.08)";
      ctx.lineWidth = 1;
      for (let gx = Math.ceil(x0); gx < x1; gx += 1) {
        const a = cam.project(gx, y0, 0);
        const b = cam.project(gx, y1, 0);
        ctx.beginPath();
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);
        ctx.stroke();
      }
      for (let gy = Math.ceil(y0); gy < y1; gy += 1) {
        const a = cam.project(x0, gy, 0);
        const b = cam.project(x1, gy, 0);
        ctx.beginPath();
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);
        ctx.stroke();
      }
    }

    // Floor perimeter outline
    ctx.strokeStyle = mode2d ? "rgba(56, 189, 248, 0.55)" : "rgba(56, 189, 248, 0.38)";
    ctx.lineWidth = mode2d ? 1.6 : 1.3;
    ctx.beginPath();
    ctx.moveTo(f0.x, f0.y);
    ctx.lineTo(f1.x, f1.y);
    ctx.lineTo(f2.x, f2.y);
    ctx.lineTo(f3.x, f3.y);
    ctx.closePath();
    ctx.stroke();

    // Existing static floorplan walls (subtle slate blueprint lines, distinct from inferred walls)
    for (const w of fp.walls || []) {
      const a0 = cam.project(w.x1, w.y1, 0);
      const b0 = cam.project(w.x2, w.y2, 0);
      ctx.beginPath();
      ctx.moveTo(a0.x, a0.y);
      ctx.lineTo(b0.x, b0.y);
      ctx.strokeStyle = "rgba(148, 163, 184, 0.42)";
      ctx.lineWidth = 1.6;
      ctx.stroke();
    }

    if (mode2d) {
      // Cardinal compass indicators around room perimeter
      const midX = (x0 + x1) * 0.5;
      const midY = (y0 + y1) * 0.5;
      ctx.font = "700 10px ui-monospace, monospace";
      ctx.fillStyle = "rgba(148, 163, 184, 0.72)";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      const pn = cam.project(midX, y0 - 0.35, 0);
      const ps = cam.project(midX, y1 + 0.35, 0);
      const pe = cam.project(x1 + 0.35, midY, 0);
      const pw = cam.project(x0 - 0.35, midY, 0);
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

    ctx.strokeStyle = "rgba(56, 189, 248, 0.26)";
    ctx.setLineDash([5, 4]);
    ctx.beginPath();
    ctx.moveTo(c0.x, c0.y);
    ctx.lineTo(c1.x, c1.y);
    ctx.lineTo(c2.x, c2.y);
    ctx.lineTo(c3.x, c3.y);
    ctx.closePath();
    ctx.stroke();
    ctx.setLineDash([]);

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
      const top = cam.project(cx, cy, state.layers.above ? 3.4 : ceilZ);

      ctx.beginPath();
      ctx.moveTo(flr.x, flr.y);
      ctx.lineTo(clg.x, clg.y);
      ctx.strokeStyle = "rgba(56, 189, 248, 0.34)";
      ctx.lineWidth = 1.15;
      ctx.stroke();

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

    const zMarks = [
      { z: 3.4, label: "+3.4m ABOVE", col: "#c084fc", show: state.layers.above },
      { z: 3.2, label: "+3.2m CEILING", col: "#64748b", show: true },
      { z: 0.0, label: " 0.0m FLOOR", col: "#38bdf8", show: true },
      { z: -3.0, label: "-3.0m BELOW", col: "#fbbf24", show: state.layers.below },
    ];
    ctx.font = "10px ui-monospace, monospace";
    for (const zm of zMarks) {
      if (!zm.show) continue;
      const zp = cam.project(x1 + 0.35, y0, zm.z);
      ctx.fillStyle = zm.col;
      ctx.fillText(zm.label, zp.x, zp.y + 3);
    }

    ctx.restore();
  }

  // ---------- Movement-Inferred Wall Rendering (2D Blueprint + 3D Translucent Planes) ----------
  function wallStyleForKind(kind) {
    if (kind === "partition") {
      return {
        rgb: "251, 146, 60",
        edgeHex: "#fdba74",
        coreHex: "#ffedd5",
        planeRgb: "249, 115, 22",
      };
    }
    if (kind === "attenuation") {
      return {
        rgb: "226, 232, 240",
        edgeHex: "#f59e0b",
        coreHex: "#fef3c7",
        planeRgb: "245, 158, 11",
      };
    }
    // Default "boundary" architectural amber-gold
    return {
      rgb: "245, 158, 11",
      edgeHex: "#fbbf24",
      coreHex: "#fef3c7",
      planeRgb: "245, 158, 11",
    };
  }

  function drawInferredWalls2D(ctx, cam, walls) {
    if (!state.layers.walls || !walls || walls.length === 0) return;

    ctx.save();
    for (const w of walls) {
      const conf = Math.max(0.25, Math.min(1.0, Number(w.confidence) || 0.25));
      const isSolid = conf >= 0.5;
      const isHovered = state.hoveredWall && state.hoveredWall.id === w.id;
      const pal = wallStyleForKind(w.kind);

      const p1 = cam.project(w.x1, w.y1, 0);
      const p2 = cam.project(w.x2, w.y2, 0);

      // Subtle architectural blueprint glow behind wall
      ctx.save();
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(p1.x, p1.y);
      ctx.lineTo(p2.x, p2.y);
      ctx.strokeStyle = `rgba(${pal.rgb}, ${(isHovered ? 0.42 : isSolid ? 0.22 + conf * 0.14 : 0.14).toFixed(2)})`;
      ctx.lineWidth = isHovered ? 12 : isSolid ? 9.5 : 6.5;
      ctx.stroke();

      if (!isSolid) {
        // Emerging / low-confidence (< 0.5) wall: crisp dashed stroke
        ctx.setLineDash([7, 5]);
        ctx.beginPath();
        ctx.moveTo(p1.x, p1.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.strokeStyle = `rgba(${pal.rgb}, ${(0.58 + conf * 0.4).toFixed(2)})`;
        ctx.lineWidth = isHovered ? 3.2 : 2.6;
        ctx.stroke();
        ctx.setLineDash([]);
      } else {
        // High-confidence (>= 0.5) solid architectural wall stroke
        // 1) Dark architectural casing for crisp contrast over heatmaps
        ctx.beginPath();
        ctx.moveTo(p1.x, p1.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.strokeStyle = "rgba(8, 14, 24, 0.9)";
        ctx.lineWidth = isHovered ? 7.0 : 6.0;
        ctx.stroke();

        // 2) Main solid wall body
        ctx.beginPath();
        ctx.moveTo(p1.x, p1.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.strokeStyle = pal.edgeHex;
        ctx.lineWidth = isHovered ? 4.4 : 3.6;
        ctx.stroke();

        // 3) Bright architectural inner highlight line
        ctx.beginPath();
        ctx.moveTo(p1.x, p1.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.strokeStyle = pal.coreHex;
        ctx.lineWidth = 1.1;
        ctx.stroke();

        // 4) Crisp architectural corner/end joints
        ctx.fillStyle = pal.coreHex;
        ctx.strokeStyle = "rgba(8, 14, 24, 0.9)";
        ctx.lineWidth = 1.2;
        for (const pt of [p1, p2]) {
          ctx.beginPath();
          ctx.rect(pt.x - 2.6, pt.y - 2.6, 5.2, 5.2);
          ctx.fill();
          ctx.stroke();
        }
      }

      if (isHovered) {
        const mx = (p1.x + p2.x) * 0.5;
        const my = (p1.y + p2.y) * 0.5 - 14;
        const kindTag = w.kind || "wall";
        drawFramedBadge(
          ctx,
          mx,
          my,
          `Wall (${kindTag}) ${Math.round(conf * 100)}%`,
          "#fef3c7",
          "rgba(15, 23, 42, 0.94)",
          "#fbbf24",
          true
        );
      }
      ctx.restore();
    }
    ctx.restore();
  }

  function drawInferredWalls3D(ctx, cam, walls) {
    if (!state.layers.walls || !walls || walls.length === 0) return;

    const wallHeightM = 2.8; // Semi-transparent vertical planes from z=0 to z=2.8m
    const projected = walls.map((w) => {
      const b1 = cam.project(w.x1, w.y1, 0.0);
      const b2 = cam.project(w.x2, w.y2, 0.0);
      const t2 = cam.project(w.x2, w.y2, wallHeightM);
      const t1 = cam.project(w.x1, w.y1, wallHeightM);
      const depth = (b1.depth + b2.depth + t1.depth + t2.depth) * 0.25;
      return { w, b1, b2, t1, t2, depth };
    });

    // Painter-sort back-to-front by camera depth
    projected.sort((a, b) => b.depth - a.depth);

    ctx.save();
    for (const item of projected) {
      const { w, b1, b2, t1, t2 } = item;
      const conf = Math.max(0.25, Math.min(1.0, Number(w.confidence) || 0.25));
      const isSolid = conf >= 0.5;
      const isHovered = state.hoveredWall && state.hoveredWall.id === w.id;
      const pal = wallStyleForKind(w.kind);

      const fillAlpha = isHovered
        ? 0.34
        : isSolid
        ? 0.14 + conf * 0.16
        : 0.07 + conf * 0.09;

      // Translucent vertical wall plane
      ctx.beginPath();
      ctx.moveTo(b1.x, b1.y);
      ctx.lineTo(b2.x, b2.y);
      ctx.lineTo(t2.x, t2.y);
      ctx.lineTo(t1.x, t1.y);
      ctx.closePath();
      ctx.fillStyle = `rgba(${pal.planeRgb}, ${fillAlpha.toFixed(3)})`;
      ctx.fill();

      // Subtle vertical stud ribs every ~1.6m for 3D depth cues
      const segLen = Math.hypot(w.x2 - w.x1, w.y2 - w.y1);
      const studs = Math.floor(segLen / 1.6);
      if (studs >= 2) {
        ctx.save();
        ctx.strokeStyle = `rgba(${pal.rgb}, ${(isSolid ? 0.22 : 0.12).toFixed(2)})`;
        ctx.lineWidth = 0.85;
        for (let i = 1; i < studs; i++) {
          const f = i / studs;
          const sx = w.x1 + (w.x2 - w.x1) * f;
          const sy = w.y1 + (w.y2 - w.y1) * f;
          const sb = cam.project(sx, sy, 0.0);
          const st = cam.project(sx, sy, wallHeightM);
          ctx.beginPath();
          ctx.moveTo(sb.x, sb.y);
          ctx.lineTo(st.x, st.y);
          ctx.stroke();
        }
        ctx.restore();
      }

      // Clean perimeter outline (top edge, vertical posts, anchored floor edge)
      ctx.save();
      if (!isSolid) {
        ctx.setLineDash([6, 4]);
      }
      ctx.strokeStyle = isSolid
        ? pal.edgeHex
        : `rgba(${pal.rgb}, ${(0.55 + conf * 0.35).toFixed(2)})`;
      ctx.lineWidth = isHovered ? 2.2 : isSolid ? 1.6 : 1.2;

      // Top edge + side posts
      ctx.beginPath();
      ctx.moveTo(b1.x, b1.y);
      ctx.lineTo(t1.x, t1.y);
      ctx.lineTo(t2.x, t2.y);
      ctx.lineTo(b2.x, b2.y);
      ctx.stroke();

      // Anchored bottom floor-contact edge (slightly heavier for spatial grounding)
      ctx.beginPath();
      ctx.moveTo(b1.x, b1.y);
      ctx.lineTo(b2.x, b2.y);
      ctx.strokeStyle = isSolid ? pal.coreHex : pal.edgeHex;
      ctx.lineWidth = isSolid ? 2.6 : 1.7;
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.restore();
    }
    ctx.restore();
  }

  function findHoveredWall(worldPt, walls) {
    if (!state.layers.walls || !worldPt || !walls || walls.length === 0) return null;
    let best = null;
    let bestDist = 0.38;
    for (const w of walls) {
      const dx = w.x2 - w.x1;
      const dy = w.y2 - w.y1;
      const lenSq = dx * dx + dy * dy;
      let t = 0;
      if (lenSq > 1e-6) {
        t = Math.max(0, Math.min(1, ((worldPt.x - w.x1) * dx + (worldPt.y - w.y1) * dy) / lenSq));
      }
      const px = w.x1 + t * dx;
      const py = w.y1 + t * dy;
      const d = Math.hypot(worldPt.x - px, worldPt.y - py);
      if (d < bestDist) {
        bestDist = d;
        best = w;
      }
    }
    return best;
  }

  // ---------- Relative Location Helper (from Center to any Mesh Node) ----------
  function getYouAnchor() {
    const fp = state.floorplan;
    if (!fp) return { id: "rx-local", label: "Center", role: "sensor", node_id: "local", x: 5.0, y: 4.0 };
    return (fp.anchors || []).find((a) => a.role === "sensor" && (a.node_id === "local" || a.id === "rx-local"))
      || (fp.anchors || []).find((a) => a.role === "sensor")
      || { id: "rx-local", label: "Center", role: "sensor", node_id: "local", x: fp.width_m * 0.5, y: fp.height_m * 0.5 };
  }

  function compassDirection(dx, dy) {
    if (Math.hypot(dx, dy) < 0.45) return "Center";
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
    const mx = Number.isFinite(Number(mn.x)) ? Number(mn.x) : you.x;
    const my = Number.isFinite(Number(mn.y)) ? Number(mn.y) : you.y;
    const mz = Number.isFinite(Number(mn.z)) ? Number(mn.z) : 0;
    const estDist = Number.isFinite(Number(mn.est_distance_m)) ? Number(mn.est_distance_m) : 0;
    const dir = compassDirection(mx - you.x, my - you.y);
    const floorLong = mn.layer === "above"
      ? `Upstairs (+${Math.abs(mz).toFixed(1)}m)`
      : mn.layer === "below"
      ? `Downstairs (-${Math.abs(mz).toFixed(1)}m)`
      : `Same Floor (+${mz.toFixed(1)}m)`;
    const floorShort = mn.layer === "above"
      ? `UP +${Math.abs(mz).toFixed(1)}m`
      : mn.layer === "below"
      ? `DN -${Math.abs(mz).toFixed(1)}m`
      : "Room";
    return {
      dir,
      floorLong,
      floorShort,
      shortTag: `~${estDist.toFixed(1)}m ${dir} (${floorShort})`,
      fullTag: `~${estDist.toFixed(1)}m ${dir}, ${floorLong} (${mx.toFixed(1)}m, ${my.toFixed(1)}m)`,
    };
  }

  function is2DMode() {
    return state.camPreset === "top" || (!state.layers.above && !state.layers.below);
  }

  function isLayerVisible(layer) {
    if (layer === "above") return Boolean(state.layers.above);
    if (layer === "below") return Boolean(state.layers.below);
    return Boolean(state.layers.room);
  }

  function getYouPanOffset() {
    const fp = state.floorplan || { width_m: 10, height_m: 8 };
    const you = getYouAnchor();
    return clampPan2d(you.x - fp.width_m * 0.5, you.y - fp.height_m * 0.5);
  }

  function syncLayerButtons() {
    document.querySelectorAll("#layer-group .layer-btn").forEach((b) => {
      const k = b.dataset.layer;
      if (k in state.layers) {
        const active = Boolean(state.layers[k]);
        b.classList.toggle("active", active);
        b.setAttribute("aria-pressed", String(active));
      }
    });
  }

  function syncCameraControlsUI() {
    const mode2d = is2DMode();
    if (el.btnAutoOrbit) {
      el.btnAutoOrbit.classList.toggle("hidden", mode2d);
      const orbitOn = !mode2d && state.autoOrbit;
      el.btnAutoOrbit.classList.toggle("active", orbitOn);
      el.btnAutoOrbit.setAttribute("aria-pressed", String(orbitOn));
    }
    if (el.btnCenter2d) {
      el.btnCenter2d.classList.toggle("hidden", !mode2d);
      const youPan = getYouPanOffset();
      const offCenter =
        Math.hypot(state.pan2d.x - youPan.x, state.pan2d.y - youPan.y) > 0.08 ||
        Math.abs(state.cam.zoom - 1.0) > 0.04;
      el.btnCenter2d.classList.toggle("has-pan", mode2d && offCenter);
    }
  }

  function syncLegendMode() {
    const mode2d = is2DMode();
    el.legend3d.classList.toggle("hidden", mode2d);
    el.legend2d.classList.toggle("hidden", !mode2d);
    syncCameraControlsUI();
  }

  // ---------- Distinct 3D vs 2D Marker Shapes ----------
  const CUBE_PALETTES = {
    primary: { top: "rgba(56, 189, 248, 0.94)", front: "rgba(14, 165, 233, 0.92)", side: "rgba(2, 132, 199, 0.92)", back: "rgba(3, 105, 161, 0.9)", stroke: "#e0f2fe", glow: "rgba(56, 189, 248, 0.7)" },
    above:   { top: "rgba(192, 132, 252, 0.94)", front: "rgba(168, 85, 247, 0.92)", side: "rgba(147, 51, 234, 0.92)", back: "rgba(107, 33, 168, 0.9)", stroke: "#f3e8ff", glow: "rgba(168, 85, 247, 0.55)" },
    room:    { top: "rgba(34, 211, 238, 0.94)", front: "rgba(6, 182, 212, 0.92)", side: "rgba(8, 145, 178, 0.92)", back: "rgba(21, 94, 117, 0.9)", stroke: "#cffafe", glow: "rgba(6, 182, 212, 0.55)" },
    below:   { top: "rgba(251, 191, 36, 0.94)", front: "rgba(245, 158, 11, 0.92)", side: "rgba(217, 119, 6, 0.92)", back: "rgba(146, 64, 14, 0.9)", stroke: "#fef3c7", glow: "rgba(245, 158, 11, 0.55)" },
  };

  function drawCenterRedDot3D(ctx, sx, sy, radius) {
    ctx.save();
    const aura = ctx.createRadialGradient(sx, sy, radius * 0.3, sx, sy, radius * 2.2);
    aura.addColorStop(0, "rgba(239, 68, 68, 0.45)");
    aura.addColorStop(1, "rgba(239, 68, 68, 0)");
    ctx.beginPath();
    ctx.arc(sx, sy, radius * 2.2, 0, Math.PI * 2);
    ctx.fillStyle = aura;
    ctx.fill();

    const grad = ctx.createRadialGradient(
      sx - radius * 0.3,
      sy - radius * 0.3,
      radius * 0.1,
      sx,
      sy,
      radius
    );
    grad.addColorStop(0, "#fecaca");
    grad.addColorStop(0.32, "#ef4444");
    grad.addColorStop(0.78, "#dc2626");
    grad.addColorStop(1, "#7f1d1d");
    ctx.beginPath();
    ctx.arc(sx, sy, radius, 0, Math.PI * 2);
    ctx.fillStyle = grad;
    ctx.shadowColor = "rgba(239, 68, 68, 0.72)";
    ctx.shadowBlur = 9;
    ctx.fill();
    ctx.shadowBlur = 0;
    ctx.strokeStyle = "#fecaca";
    ctx.lineWidth = 1.5;
    ctx.stroke();
    ctx.restore();
  }

  function drawCenterRedDot2D(ctx, sx, sy, radius) {
    ctx.save();
    ctx.beginPath();
    ctx.arc(sx, sy, radius * 1.85, 0, Math.PI * 2);
    ctx.fillStyle = "rgba(239, 68, 68, 0.2)";
    ctx.fill();
    ctx.strokeStyle = "rgba(248, 113, 113, 0.65)";
    ctx.lineWidth = 1.2;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(sx, sy, radius, 0, Math.PI * 2);
    ctx.fillStyle = "#dc2626";
    ctx.shadowColor = "rgba(239, 68, 68, 0.7)";
    ctx.shadowBlur = 8;
    ctx.fill();
    ctx.shadowBlur = 0;
    ctx.strokeStyle = "#fecaca";
    ctx.lineWidth = 1.8;
    ctx.stroke();
    ctx.restore();
  }

  function draw3DCube(ctx, cam, wx, wy, wz, halfM, pal, isPrimary) {
    const v = [
      cam.project(wx - halfM, wy - halfM, wz - halfM),
      cam.project(wx + halfM, wy - halfM, wz - halfM),
      cam.project(wx + halfM, wy + halfM, wz - halfM),
      cam.project(wx - halfM, wy + halfM, wz - halfM),
      cam.project(wx - halfM, wy - halfM, wz + halfM),
      cam.project(wx + halfM, wy - halfM, wz + halfM),
      cam.project(wx + halfM, wy + halfM, wz + halfM),
      cam.project(wx - halfM, wy + halfM, wz + halfM),
    ];
    const quad = (a, b, c, d, fill) => ({
      pts: [v[a], v[b], v[c], v[d]],
      fill,
      depth: (v[a].depth + v[b].depth + v[c].depth + v[d].depth) * 0.25,
    });
    const faces = [
      quad(0, 1, 2, 3, pal.back),
      quad(0, 1, 5, 4, pal.back),
      quad(3, 0, 4, 7, pal.side),
      quad(1, 2, 6, 5, pal.side),
      quad(2, 3, 7, 6, pal.front),
      quad(4, 5, 6, 7, pal.top),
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
      ctx.lineWidth = isPrimary ? 0.95 : 0.75;
      ctx.stroke();
    }
    ctx.restore();
  }

  function draw2DWifiSquare(ctx, sx, sy, size, fillColor, strokeColor, isPrimary) {
    const half = size * 0.5;
    ctx.save();
    if (isPrimary) {
      ctx.shadowColor = "rgba(56, 189, 248, 0.65)";
      ctx.shadowBlur = 6;
    }
    ctx.fillStyle = fillColor;
    ctx.strokeStyle = strokeColor;
    ctx.lineWidth = isPrimary ? 1.4 : 1.1;
    ctx.fillRect(sx - half, sy - half, size, size);
    ctx.strokeRect(sx - half, sy - half, size, size);
    ctx.restore();
  }

  const TARGET_PALETTES = [
    { highlight: "#fdf2f8", mid: "#f472b6", core: "#ec4899", deep: "#831843", rgb: "236, 72, 153", badge: "#fbcfe8" },
    { highlight: "#f7fee7", mid: "#a3e635", core: "#84cc16", deep: "#365314", rgb: "163, 230, 53", badge: "#d9f99d" },
    { highlight: "#fff7ed", mid: "#fdba74", core: "#fb923c", deep: "#7c2d12", rgb: "251, 146, 60", badge: "#fed7aa" },
    { highlight: "#f0fdfa", mid: "#5eead4", core: "#2dd4bf", deep: "#134e4a", rgb: "45, 212, 191", badge: "#99f6e4" },
    { highlight: "#fefce8", mid: "#fde047", core: "#facc15", deep: "#713f12", rgb: "250, 204, 21", badge: "#fef08a" },
  ];

  function formatPersonLabel(raw) {
    const s = String(raw || "").trim();
    if (!s) return "Person";
    return s.replace(/^target\b/i, "Person");
  }

  function getTargetPalette(target, fallbackIdx) {
    const m = String(target.id || "").match(/(\d+)$/);
    const idx = m ? Math.max(0, parseInt(m[1], 10) - 1) : fallbackIdx;
    return TARGET_PALETTES[idx % TARGET_PALETTES.length];
  }

  function draw3DOrb(ctx, sx, sy, radius, pal) {
    ctx.save();
    const aura = ctx.createRadialGradient(sx, sy, radius * 0.4, sx, sy, radius * 2.15);
    aura.addColorStop(0, `rgba(${pal.rgb}, 0.42)`);
    aura.addColorStop(1, `rgba(${pal.rgb}, 0)`);
    ctx.beginPath();
    ctx.arc(sx, sy, radius * 2.15, 0, Math.PI * 2);
    ctx.fillStyle = aura;
    ctx.fill();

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

  function drawDensePoseOverlay2D(ctx, sx, sy, tg, pal) {
    const dp = tg.densepose;
    if (!dp) return;
    const reid = Number.isFinite(Number(dp.reid_confidence))
      ? Math.max(0.1, Math.min(1, Number(dp.reid_confidence)))
      : 0.7;
    const parts = Array.isArray(dp.body_parts) && dp.body_parts.length === 6
      ? dp.body_parts
      : [0.16, 0.24, 0.15, 0.15, 0.15, 0.15];
    const heading = Math.hypot(tg.vx || 0, tg.vy || 0) > 0.15
      ? Math.atan2(tg.vy || 0, tg.vx || 0)
      : 0;
    const shoulderHalf = 13.5 + Math.min(5, (parts[1] || 0.2) * 14);
    const torsoDepth = 6.5;

    ctx.save();
    ctx.translate(sx, sy);

    // Outer RF DensePose biometric Re-ID confidence arc
    const ringR = 17.5;
    ctx.beginPath();
    ctx.arc(0, 0, ringR, 0, Math.PI * 2);
    ctx.strokeStyle = `rgba(${pal.rgb}, 0.20)`;
    ctx.lineWidth = 1.6;
    ctx.setLineDash([3, 3]);
    ctx.stroke();
    ctx.setLineDash([]);

    ctx.beginPath();
    ctx.arc(0, 0, ringR, -Math.PI * 0.5, -Math.PI * 0.5 + Math.PI * 2 * reid);
    ctx.strokeStyle = `rgba(${pal.rgb}, 0.88)`;
    ctx.lineWidth = 2.1;
    ctx.stroke();

    // Top-down DensePose shoulder / torso silhouette oriented along travel heading
    ctx.rotate(heading);
    ctx.beginPath();
    ctx.ellipse(0, 0, torsoDepth, shoulderHalf, 0, 0, Math.PI * 2);
    ctx.fillStyle = `rgba(${pal.rgb}, 0.14)`;
    ctx.fill();
    ctx.strokeStyle = `rgba(${pal.rgb}, 0.65)`;
    ctx.lineWidth = 1.2;
    ctx.stroke();

    // Left / right arm scatter nodes
    const lArmAlpha = Math.min(0.95, 0.35 + (parts[2] || 0.15) * 2.1);
    const rArmAlpha = Math.min(0.95, 0.35 + (parts[3] || 0.15) * 2.1);
    ctx.fillStyle = `rgba(${pal.rgb}, ${lArmAlpha.toFixed(2)})`;
    ctx.beginPath();
    ctx.arc(1, -shoulderHalf, 2.4, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = `rgba(${pal.rgb}, ${rArmAlpha.toFixed(2)})`;
    ctx.beginPath();
    ctx.arc(1, shoulderHalf, 2.4, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawDensePoseOverlay3D(ctx, cam, tg, ly, pal) {
    const dp = tg.densepose;
    if (!dp) return;
    const floorZ = ly === "above" ? 3.4 : ly === "below" ? -3.0 : 0.0;
    const rawH = Number.isFinite(Number(dp.height_est_m)) ? Number(dp.height_est_m) : 1.72;
    const crouchScale = dp.posture === "crouching" ? 0.72 : 1.0;
    const h = Math.max(1.1, Math.min(2.1, rawH * crouchScale));
    const parts = Array.isArray(dp.body_parts) && dp.body_parts.length === 6
      ? dp.body_parts
      : [0.16, 0.24, 0.15, 0.15, 0.15, 0.15];

    const spd = Math.hypot(tg.vx || 0, tg.vy || 0);
    const dirX = spd > 0.12 ? (tg.vx || 0) / spd : 1.0;
    const dirY = spd > 0.12 ? (tg.vy || 0) / spd : 0.0;
    const rightX = -dirY;
    const rightY = dirX;

    const gaitHz = Math.max(0.4, Math.min(3.0, Number(dp.gait_hz) || 1.1));
    const moving = dp.posture === "walking" || dp.posture === "running" || spd > 0.25;
    const swing = moving ? Math.sin(state.sweepPhase * gaitHz * 2.1) * (dp.posture === "running" ? 0.34 : 0.22) : 0.0;
    const bob = moving ? Math.abs(Math.cos(state.sweepPhase * gaitHz * 2.1)) * 0.05 : 0.0;

    const pt3 = (fwd, lat, zOff) => cam.project(
      tg.x + dirX * fwd + rightX * lat,
      tg.y + dirY * fwd + rightY * lat,
      floorZ + zOff + bob
    );

    const head = pt3(0, 0, h * 0.90);
    const neck = pt3(0, 0, h * 0.79);
    const pelvis = pt3(0, 0, h * 0.48);
    const lSh = pt3(0, -0.22, h * 0.77);
    const rSh = pt3(0, 0.22, h * 0.77);
    const lHand = pt3(-swing * 0.9, -0.28, h * 0.50);
    const rHand = pt3(swing * 0.9, 0.28, h * 0.50);
    const lHip = pt3(0, -0.12, h * 0.47);
    const rHip = pt3(0, 0.12, h * 0.47);
    const lFoot = pt3(swing, -0.13, 0.02);
    const rFoot = pt3(-swing, 0.13, 0.02);

    const seg = (a, b, energy, width) => {
      const alpha = Math.min(0.95, 0.40 + (energy || 0.15) * 2.2);
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.strokeStyle = `rgba(${pal.rgb}, ${alpha.toFixed(2)})`;
      ctx.lineWidth = width;
      ctx.stroke();
    };

    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    // Legs
    seg(lHip, lFoot, parts[4], 2.2);
    seg(rHip, rFoot, parts[5], 2.2);
    // Torso box & spine
    seg(neck, pelvis, parts[1], 2.8);
    seg(lSh, rSh, parts[1], 2.3);
    seg(lHip, rHip, parts[1], 2.0);
    // Arms
    seg(lSh, lHand, parts[2], 2.0);
    seg(rSh, rHand, parts[3], 2.0);
    // Head node
    const headAlpha = Math.min(0.96, 0.48 + (parts[0] || 0.15) * 2.1);
    ctx.beginPath();
    ctx.arc(head.x, head.y, 4.4, 0, Math.PI * 2);
    ctx.fillStyle = `rgba(${pal.rgb}, ${(headAlpha * 0.5).toFixed(2)})`;
    ctx.fill();
    ctx.strokeStyle = `rgba(${pal.rgb}, ${headAlpha.toFixed(2)})`;
    ctx.lineWidth = 1.6;
    ctx.stroke();
    ctx.restore();
  }

  function drawMeshNodesForLayer(ctx, cam, rect, youAnchor, mode2d, nodes, targetLayer) {
    if (!state.layers.nodes || !nodes || nodes.length === 0) return;
    const filtered = nodes.filter((mn) => {
      const ly = mn.layer === "above" || mn.layer === "below" ? mn.layer : "room";
      if (targetLayer && ly !== targetLayer) return false;
      return isLayerVisible(ly);
    });
    if (filtered.length === 0) return;

    const sortedNodes = [...filtered].sort(
      (a, b) => cam.project(b.x, b.y, mode2d ? 0 : b.z).depth - cam.project(a.x, a.y, mode2d ? 0 : a.z).depth
    );

    for (const mn of sortedNodes) {
      const pos = cam.project(mn.x, mn.y, mode2d ? 0 : mn.z);
      const foot = cam.project(mn.x, mn.y, 0);
      const loc = describeMeshLocation(mn, youAnchor);

      ctx.save();
      if (!mode2d) {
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

        ctx.fillStyle = "rgba(148, 163, 184, 0.45)";
        ctx.fillRect(foot.x - 1.5, foot.y - 1.5, 3, 3);
      }

      if (mn.is_primary && !state.autoMesh) {
        const rPulse = (mode2d ? 9 : 6) + 3 * (0.5 + 0.5 * Math.sin(state.sweepPhase * 2.0));
        ctx.beginPath();
        ctx.arc(foot.x, foot.y, rPulse, 0, Math.PI * 2);
        ctx.strokeStyle = "rgba(56, 189, 248, 0.78)";
        ctx.lineWidth = 1.4;
        ctx.stroke();
      }

      if (mode2d) {
        const fillCol = mn.is_primary
          ? "rgba(14, 165, 233, 0.92)"
          : mn.layer === "above"
          ? "rgba(168, 85, 247, 0.88)"
          : mn.layer === "below"
          ? "rgba(245, 158, 11, 0.88)"
          : "rgba(6, 182, 212, 0.88)";
        const strokeCol = mn.is_primary
          ? "#e0f2fe"
          : mn.layer === "above"
          ? "#f3e8ff"
          : mn.layer === "below"
          ? "#fef3c7"
          : "#cffafe";
        draw2DWifiSquare(ctx, pos.x, pos.y, mn.is_primary ? 10 : 8, fillCol, strokeCol, mn.is_primary);
      } else {
        const pal = mn.is_primary
          ? CUBE_PALETTES.primary
          : mn.layer === "above"
          ? CUBE_PALETTES.above
          : mn.layer === "below"
          ? CUBE_PALETTES.below
          : CUBE_PALETTES.room;
        draw3DCube(ctx, cam, mn.x, mn.y, mn.z, mn.is_primary ? 0.085 : 0.07, pal, mn.is_primary);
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
      drawBadge(ctx, pos.x + 8, pos.y - 2, tag, textCol, rect.width);
      ctx.restore();
    }
  }

  function drawTargetsForLayer(ctx, cam, rect, snap, mode2d, targetLayer) {
    if (!snap?.targets || snap.targets.length === 0) return;
    const nowMs = Date.parse(snap.timestamp) || Date.now();
    const trailTtlMs = getTrailTtlMs();
    snap.targets.forEach((tg, tgIdx) => {
      const ly = tg.layer === "above" || tg.layer === "below" ? tg.layer : "room";
      if (targetLayer && ly !== targetLayer) return;
      if (!isLayerVisible(ly)) return;

      const pal = getTargetPalette(tg, tgIdx);
      const isActive = tg.active !== false;
      const floorZ = ly === "above" ? 3.4 : ly === "below" ? -3.0 : 0.0;
      const defaultTz = ly === "room" ? 1.2 : floorZ + 1.15;
      const rawTz = Number.isFinite(Number(tg.z)) ? Number(tg.z) : defaultTz;
      const tz = mode2d
        ? 0
        : Math.max(floorZ + 0.85, Math.min(floorZ + 1.65, rawTz));
      const trailZ = mode2d ? 0 : floorZ + 0.08;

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
          if (ageMs >= trailTtlMs) continue;
          const timeFade = 1 - ageMs / trailTtlMs;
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
        const endPt = latestPt || (tg.trail && tg.trail.length > 0 ? tg.trail[tg.trail.length - 1] : null);
        if (endPt) {
          const ageMs = endPt.ts > 0 ? Math.max(0, nowMs - endPt.ts) : 0;
          if (ageMs < trailTtlMs) {
            const remainMs = trailTtlMs - ageMs;
            const remTag = remainMs >= 60000
              ? `${Math.ceil(remainMs / 60000)}m`
              : `${Math.max(1, Math.ceil(remainMs / 1000))}s`;
            const fade = Math.max(0.28, 1 - ageMs / trailTtlMs);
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
            const restSig = tg.densepose?.signature_id ? ` | ${tg.densepose.signature_id.slice(0, 7)}` : "";
            const floorTag = !mode2d && ly !== "room" ? ` [${ly.toUpperCase()}]` : "";
            drawBadge(ctx, ep.x + 8, ep.y + 3, `${formatPersonLabel(tg.label)}${floorTag} (${remTag})${restSig}`, pal.badge, rect.width);
            ctx.restore();
          }
        }
        return;
      }

      const p = cam.project(tg.x, tg.y, tz);
      const foot = cam.project(tg.x, tg.y, floorZ);

      if ((tg.speed_mps || 0) > 0.12) {
        const lead = cam.project(tg.x + (tg.vx || 0) * 0.75, tg.y + (tg.vy || 0) * 0.75, tz);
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

      if (state.layers.pose && tg.densepose) {
        if (mode2d) {
          drawDensePoseOverlay2D(ctx, p.x, p.y, tg, pal);
        } else {
          drawDensePoseOverlay3D(ctx, cam, tg, ly, pal);
        }
      }

      if (mode2d) {
        draw2DTargetCircle(ctx, p.x, p.y, 7, pal);
      } else {
        draw3DOrb(ctx, p.x, p.y, 9.5, pal);
      }

      const personLabel = formatPersonLabel(tg.label);
      const dpSig = tg.densepose?.signature_id ? tg.densepose.signature_id.slice(0, 7) : "";
      const dpPct = Number.isFinite(Number(tg.densepose?.reid_confidence)) && Number(tg.densepose.reid_confidence) > 0
        ? `${Math.round(Number(tg.densepose.reid_confidence) * 100)}%`
        : "";
      const dpTag = state.layers.pose && dpSig
        ? ` | ${dpSig}${dpPct ? " " + dpPct : ""}`
        : "";
      const labelText = mode2d
        ? `${personLabel}${dpTag}`
        : `${personLabel} [${ly.toUpperCase()}]${dpTag}`;
      drawBadge(ctx, p.x + 12, p.y + 3, labelText, pal.badge, rect.width);
      ctx.restore();
    });
  }

  // ---------- Main 2D/3D Scene Renderer ----------
  function render3DScene() {
    const fp = state.floorplan;
    const snap = state.telemetry;
    if (!fp) return;

    const dpr = window.devicePixelRatio || 1;
    const rect = floorCanvas.getBoundingClientRect();
    if (rect.width < 10 || rect.height < 10) return;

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
    const youAnchor = getYouAnchor();
    const primaryMesh = (snap?.mesh_nodes || []).find((n) => n.is_primary) || (snap?.mesh_nodes || [])[0] || null;
    const primaryVisible = Boolean(primaryMesh && isLayerVisible(primaryMesh.layer || "room"));

    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, rect.width, rect.height);

    // 1. BELOW Stratum (-3.0m Lower Floor, 3D mode only) + below-floor nodes/people
    if (!mode2d && state.layers.below && snap?.below_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.below_grid, {
        baseZ: -3.0,
        label: "BELOW (-3.0m) | LOWER FLOOR",
        labelColor: "#fbbf24",
        sampleValue: (c, r, cols) => {
          const v = snap.below_grid.values[r * cols + c];
          return Number.isFinite(v) ? v : 0;
        },
        avgVal: (a, b, c, d) => (a + b + c + d) * 0.25,
        heightFn: (v) => v * 1.15,
        fillFn: belowHeatFill,
        wireFn: (v) => `rgba(245, 158, 11, ${(0.18 + v * 0.55).toFixed(2)})`,
        wireWidth: 0.75,
      });
      drawMeshNodesForLayer(ctx, cam, rect, youAnchor, false, snap?.mesh_nodes, "below");
      drawTargetsForLayer(ctx, cam, rect, snap, false, "below");
    }

    // 2. CURRENT ROOM Stratum (0.0m Floor Heatmap & Terrain; flat in 2D mode)
    if (state.layers.room && snap?.motion_grid?.values && snap?.coverage_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.motion_grid, {
        baseZ: 0.0,
        label: mode2d
          ? `2D MOVEMENT MAP | ${fp.width_m.toFixed(0)}m x ${fp.height_m.toFixed(0)}m`
          : `CURRENT ROOM (0.0m) | ${fp.width_m.toFixed(0)}m x ${fp.height_m.toFixed(0)}m`,
        labelColor: "#38bdf8",
        sampleValue: (c, r, cols) => {
          const idx = r * cols + c;
          const rawDbm = snap.coverage_grid.values[idx];
          const dbm = Number.isFinite(rawDbm) ? rawDbm : -75;
          const sigNorm = Math.max(0, Math.min(1, (dbm + 90) / 50));
          const rawMot = snap.motion_grid.values[idx];
          const mot = Number.isFinite(rawMot) ? rawMot : 0;
          return { sigNorm, mot };
        },
        avgVal: (a, b, c, d) => ({
          sigNorm: (a.sigNorm + b.sigNorm + c.sigNorm + d.sigNorm) * 0.25,
          mot: (a.mot + b.mot + c.mot + d.mot) * 0.25,
        }),
        heightFn: (v) => (mode2d ? 0 : v.sigNorm * 0.85 + v.mot * 1.85),
        fillFn: (v) => roomHeatFill(v.sigNorm, v.mot, mode2d ? 0.30 : 0.34),
        wireFn: (v) => {
          if (v.mot > 0.22) {
            return `rgba(251, 113, 133, ${(0.35 + v.mot * 0.6).toFixed(2)})`;
          }
          return mode2d
            ? `rgba(56, 189, 248, ${(0.08 + v.sigNorm * 0.16).toFixed(2)})`
            : `rgba(56, 189, 248, ${(0.18 + v.sigNorm * 0.42).toFixed(2)})`;
        },
        wireWidth: mode2d ? 0.65 : 0.85,
      });
    }

    // 3. Room Perimeter Wireframe & Static Floorplan Walls
    drawRoomWireframeBox(ctx, cam, fp, mode2d);

    // 4. Movement-Inferred Walls (2D blueprint strokes or 3D translucent z=0..2.8m planes)
    const inferredWalls = Array.isArray(snap?.inferred_walls) ? snap.inferred_walls : [];
    if (state.layers.walls && inferredWalls.length > 0) {
      if (mode2d) {
        drawInferredWalls2D(ctx, cam, inferredWalls);
      } else {
        drawInferredWalls3D(ctx, cam, inferredWalls);
      }
    }

    // 5. Animated Volumetric Z-Scan Sweep Slice (3D mode only)
    if (!mode2d && state.layers.sweep) {
      const minZ = state.layers.below ? -3.0 : 0.0;
      const maxZ = state.layers.above ? 3.4 : 3.2;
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
      ctx.fillStyle = "rgba(6, 182, 212, 0.04)";
      ctx.fill();
      ctx.strokeStyle = "rgba(103, 232, 249, 0.44)";
      ctx.lineWidth = 1.1;
      ctx.stroke();
      ctx.restore();
    }

    // 6. RF Mesh Sensing Links
    if (state.layers.links && snap?.links) {
      for (const lk of snap.links) {
        const z1 = lk.z1 ?? 1.6;
        const z2 = lk.z2 ?? 1.1;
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
          ctx.strokeStyle = "rgba(168, 85, 247, 0.3)";
          ctx.lineWidth = 1.1;
        } else if (m > 0.32) {
          ctx.strokeStyle = `rgba(244, 63, 94, ${(0.5 + m * 0.48).toFixed(2)})`;
          ctx.lineWidth = 2.3;
        } else if (m > 0.15) {
          ctx.strokeStyle = `rgba(245, 158, 11, ${(0.38 + m * 0.42).toFixed(2)})`;
          ctx.lineWidth = 1.65;
        } else {
          ctx.strokeStyle = "rgba(6, 182, 212, 0.28)";
          ctx.lineWidth = 1.05;
        }
        ctx.stroke();
        ctx.restore();
      }
    }

    // 7. Center Marker (Red Dot in 2D and 3D) + Router Vector
    if (state.layers.nodes && primaryVisible && state.layers.room) {
      const estDist = Number.isFinite(Number(primaryMesh.est_distance_m)) ? Number(primaryMesh.est_distance_m) : 2.0;
      const ringR = Math.max(0.8, Math.min(Math.min(fp.width_m, fp.height_m) * 0.46, estDist));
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
      ctx.strokeStyle = "rgba(220, 38, 38, 0.42)";
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.restore();

      const youPos = cam.project(youAnchor.x, youAnchor.y, mode2d ? 0 : 1.1);
      const apPos = cam.project(primaryMesh.x, primaryMesh.y, mode2d ? 0 : primaryMesh.z);
      ctx.save();
      ctx.beginPath();
      ctx.moveTo(youPos.x, youPos.y);
      ctx.lineTo(apPos.x, apPos.y);
      ctx.strokeStyle = "#ef4444";
      ctx.lineWidth = 2.4;
      ctx.shadowColor = "rgba(220, 38, 38, 0.65)";
      ctx.shadowBlur = 8;
      ctx.stroke();
      ctx.shadowBlur = 0;
      ctx.restore();
    }

    for (const a of fp.anchors || []) {
      const isYou = a.role === "sensor" && a.id === youAnchor.id;
      if (!isYou && !state.layers.nodes) continue;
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
        const pulse = 6 + 3.5 * (0.5 + 0.5 * Math.sin(state.sweepPhase * 2.2));
        ctx.beginPath();
        ctx.arc(foot.x, foot.y, pulse, 0, Math.PI * 2);
        ctx.strokeStyle = "rgba(220, 38, 38, 0.55)";
        ctx.lineWidth = 1.3;
        ctx.stroke();

        ctx.beginPath();
        ctx.arc(foot.x, foot.y, 3.6, 0, Math.PI * 2);
        ctx.fillStyle = "#991b1b";
        ctx.fill();

        if (mode2d) {
          drawCenterRedDot2D(ctx, pos.x, pos.y, 7.0);
        } else {
          drawCenterRedDot3D(ctx, pos.x, pos.y, 7.0);
        }
      } else {
        if (mode2d) {
          draw2DWifiSquare(ctx, pos.x, pos.y, 8, "rgba(14, 165, 233, 0.9)", "#e0f2fe", false);
        } else {
          draw3DCube(ctx, cam, a.x, a.y, az, 0.07, CUBE_PALETTES.primary, false);
        }
        drawBadge(ctx, pos.x + 8, pos.y - 3, a.label || "AP", "#7dd3fc", rect.width);
      }
      ctx.restore();
    }

    // 8. Room-Level Mesh Nodes & Tracked People (drawn below ABOVE stratum in 3D)
    drawMeshNodesForLayer(ctx, cam, rect, youAnchor, mode2d, snap?.mesh_nodes, mode2d ? null : "room");
    drawTargetsForLayer(ctx, cam, rect, snap, mode2d, mode2d ? null : "room");

    // 9. ABOVE Stratum (+3.4m Upper Floor, 3D mode only) + above-floor nodes/people
    if (!mode2d && state.layers.above && snap?.above_grid?.values) {
      drawTopographyStratum(ctx, cam, fp, snap.above_grid, {
        baseZ: 3.4,
        label: "ABOVE (+3.4m) | UPPER FLOOR",
        labelColor: "#c084fc",
        sampleValue: (c, r, cols) => {
          const v = snap.above_grid.values[r * cols + c];
          return Number.isFinite(v) ? v : 0;
        },
        avgVal: (a, b, c, d) => (a + b + c + d) * 0.25,
        heightFn: (v) => v * 1.25,
        fillFn: aboveHeatFill,
        wireFn: (v) => `rgba(168, 85, 247, ${(0.20 + v * 0.55).toFixed(2)})`,
        wireWidth: 0.75,
      });
      drawMeshNodesForLayer(ctx, cam, rect, youAnchor, false, snap?.mesh_nodes, "above");
      drawTargetsForLayer(ctx, cam, rect, snap, false, "above");
    }

    // 10. Foreground Callouts for Center & Connected Router Distance Pill
    {
      const youPos = cam.project(youAnchor.x, youAnchor.y, mode2d ? 0 : 1.1);
      drawFramedBadge(ctx, youPos.x, youPos.y - 22, "CENTER", "#fee2e2", "rgba(127, 29, 29, 0.96)", "#f87171", true);
      if (state.layers.nodes && primaryVisible) {
        const apPos = cam.project(primaryMesh.x, primaryMesh.y, mode2d ? 0 : primaryMesh.z);
        const loc = describeMeshLocation(primaryMesh, youAnchor);
        const mx = (youPos.x + apPos.x) * 0.5 + 4;
        const my = (youPos.y + apPos.y) * 0.5 + 22;
        const wifiShort = (primaryMesh.ssid || "Wi-Fi").length > 14 ? primaryMesh.ssid.slice(0, 13) + ".." : (primaryMesh.ssid || "Wi-Fi");
        const destLabel = !state.autoMesh ? `Router (${wifiShort})` : wifiShort;
        const estDist = Number.isFinite(Number(primaryMesh.est_distance_m)) ? Number(primaryMesh.est_distance_m) : 0;
        drawFramedBadge(
          ctx,
          mx,
          my,
          `~${estDist.toFixed(1)}m ${loc.dir} -> ${destLabel}`,
          "#fee2e2",
          "rgba(127, 29, 29, 0.94)",
          "#fca5a5",
          true
        );
      }
    }

    ctx.restore();
  }

  function drawBadge(ctx, x, y, text, color, maxCanvasW) {
    ctx.save();
    ctx.font = "600 10px ui-monospace, monospace";
    const w = ctx.measureText(text).width + 8;
    let bx = x - 3;
    if (maxCanvasW && bx + w > maxCanvasW - 8) {
      bx = Math.max(8, maxCanvasW - w - 8);
    }
    ctx.fillStyle = "rgba(6, 10, 18, 0.8)";
    ctx.fillRect(bx, y - 10, w, 14);
    ctx.fillStyle = color;
    ctx.fillText(text, bx + 4, y);
    ctx.restore();
  }

  function drawFramedBadge(ctx, x, y, text, textColor, bgColor, borderColor, centered) {
    ctx.save();
    ctx.font = "700 11px ui-monospace, monospace";
    const w = ctx.measureText(text).width + 12;
    const h = 18;
    const dpr = window.devicePixelRatio || 1;
    const maxW = (ctx.canvas.width || 0) / dpr;
    const maxH = (ctx.canvas.height || 0) / dpr;
    let bx = centered ? x - w / 2 : x;
    let by = y - h / 2;
    if (maxW > 0) {
      bx = Math.max(8, Math.min(maxW - w - 8, bx));
    }
    if (maxH > 0) {
      by = Math.max(46, Math.min(maxH - h - 8, by));
    }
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

  // ---------- Smooth Animation Loop (Camera Transitions + 3D Auto Orbit + 2D Pan + Z-Scan) ----------
  function animLoop(nowTs) {
    state.frameTick += 1;
    const dt = state.lastAnimMs > 0
      ? Math.min(0.08, Math.max(0.001, (nowTs - state.lastAnimMs) / 1000))
      : 0.016;
    state.lastAnimMs = nowTs;
    let needsRender = false;

    if (state.camTarget) {
      const k = 0.3;
      const orbitActive = state.autoOrbit && !is2DMode() && !state.orbitDrag;
      const dy = orbitActive ? 0 : state.camTarget.yaw - state.cam.yaw;
      const dp = state.camTarget.pitch - state.cam.pitch;
      const dz = state.camTarget.zoom - state.cam.zoom;
      if (Math.abs(dy) < 0.004 && Math.abs(dp) < 0.004 && Math.abs(dz) < 0.004) {
        if (!orbitActive) state.cam.yaw = state.camTarget.yaw;
        state.cam.pitch = state.camTarget.pitch;
        state.cam.zoom = state.camTarget.zoom;
        state.camTarget = null;
        syncCameraControlsUI();
      } else {
        if (!orbitActive) state.cam.yaw += dy * k;
        state.cam.pitch += dp * k;
        state.cam.zoom += dz * k;
      }
      needsRender = true;
    }

    if (state.autoOrbit && !is2DMode() && !state.orbitDrag) {
      state.cam.yaw += 0.34 * dt;
      if (state.cam.yaw > Math.PI) state.cam.yaw -= Math.PI * 2;
      needsRender = true;
    }

    if (state.panTarget) {
      const k = 0.25;
      const dpx = state.panTarget.x - state.pan2d.x;
      const dpy = state.panTarget.y - state.pan2d.y;
      if (Math.abs(dpx) < 0.006 && Math.abs(dpy) < 0.006) {
        state.pan2d.x = state.panTarget.x;
        state.pan2d.y = state.panTarget.y;
        state.panTarget = null;
      } else {
        state.pan2d.x += dpx * k;
        state.pan2d.y += dpy * k;
      }
      syncCameraControlsUI();
      needsRender = true;
    }

    if (state.layers.sweep && state.frameTick % 2 === 0) {
      state.sweepPhase += 0.045;
      needsRender = true;
    }

    if (needsRender && state.floorplan) {
      render3DScene();
    }
    requestAnimationFrame(animLoop);
  }
  requestAnimationFrame(animLoop);

  // ---------- Live Motion Waveform & Optional CSI Chart ----------
  function renderWaveform() {
    const snap = state.telemetry;
    if (!snap?.history) return;
    const dpr = window.devicePixelRatio || 1;
    const rect = waveCanvas.getBoundingClientRect();
    if (rect.width < 10 || rect.height < 10) return;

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

    ctx.strokeStyle = "rgba(148, 163, 184, 0.1)";
    ctx.lineWidth = 1;
    for (let i = 1; i <= 3; i++) {
      const y = (ch / 4) * i;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(cw, y);
      ctx.stroke();
    }

    const thresh = state.floorplan?.calibration?.motion_threshold || 0.26;
    const ty = ch - thresh * (ch - 16) - 8;
    ctx.save();
    ctx.setLineDash([4, 4]);
    ctx.strokeStyle = "rgba(245, 158, 11, 0.72)";
    ctx.lineWidth = 1.25;
    ctx.beginPath();
    ctx.moveTo(0, ty);
    ctx.lineTo(cw, ty);
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.font = "600 9.5px ui-monospace, monospace";
    ctx.fillStyle = "rgba(251, 191, 36, 0.9)";
    ctx.fillText(`Thresh ${thresh.toFixed(2)}`, 6, Math.max(11, ty - 4));
    ctx.restore();

    const pts = snap.history;
    if (pts.length >= 2) {
      const step = cw / Math.max(1, pts.length - 1);
      ctx.beginPath();
      ctx.moveTo(0, ch);
      for (let i = 0; i < pts.length; i++) {
        const m = Number.isFinite(Number(pts[i].motion)) ? Number(pts[i].motion) : 0;
        ctx.lineTo(i * step, ch - m * (ch - 16) - 8);
      }
      ctx.lineTo(cw, ch);
      ctx.closePath();
      const grad = ctx.createLinearGradient(0, 0, 0, ch);
      grad.addColorStop(0, "rgba(244, 63, 94, 0.44)");
      grad.addColorStop(1, "rgba(6, 182, 212, 0.03)");
      ctx.fillStyle = grad;
      ctx.fill();

      ctx.beginPath();
      for (let i = 0; i < pts.length; i++) {
        const x = i * step;
        const m = Number.isFinite(Number(pts[i].motion)) ? Number(pts[i].motion) : 0;
        const y = ch - m * (ch - 16) - 8;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = "#f43f5e";
      ctx.lineWidth = 1.9;
      ctx.stroke();

      ctx.beginPath();
      for (let i = 0; i < pts.length; i++) {
        const x = i * step;
        const csi = Number.isFinite(Number(pts[i].csi)) ? Number(pts[i].csi) : 0;
        const y = ch - csi * (ch - 16) - 8;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = "#06b6d4";
      ctx.lineWidth = 1.15;
      ctx.stroke();

      const lastRssi = Number(pts[pts.length - 1].rssi);
      el.chartRssiVal.textContent = Number.isFinite(lastRssi) ? `${lastRssi.toFixed(1)} dBm` : "-- dBm";
    }
    ctx.restore();
  }

  function renderCSISpectrum() {
    if (!UDP_CSI_UI_ENABLED || !csiCanvas || !csiCtx) return;
    const bins = state.telemetry?.csi_spectrum || [];
    const dpr = window.devicePixelRatio || 1;
    const rect = csiCanvas.getBoundingClientRect();
    if (rect.width < 10 || rect.height < 10) return;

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
  function wifiGenBadgeClass(gen) {
    switch (String(gen || "").trim()) {
      case "Wi-Fi 8":
        return "gen-8";
      case "Wi-Fi 7":
        return "gen-7";
      case "Wi-Fi 6":
      case "Wi-Fi 6E":
        return "gen-6";
      case "Wi-Fi 5":
        return "gen-5";
      case "Wi-Fi 4":
        return "gen-4";
      case "Wi-Fi 3":
      case "Wi-Fi 2":
      case "Wi-Fi 1":
        return "gen-legacy";
      default:
        return "";
    }
  }

  function getTrailTtlMs() {
    const mins = Math.max(1, Math.min(MAX_TRAIL_MIN, Math.round(Number(state.trailRetentionMin) || DEFAULT_TRAIL_MIN)));
    return mins * 60 * 1000 || TRAIL_TTL_MS;
  }

  function syncTrailRetentionUI(mins) {
    const clamped = Math.max(1, Math.min(MAX_TRAIL_MIN, Math.round(Number(mins) || DEFAULT_TRAIL_MIN)));
    state.trailRetentionMin = clamped;
    if (el.sliderTrailTtl && document.activeElement !== el.sliderTrailTtl) {
      el.sliderTrailTtl.value = String(clamped);
    }
    if (el.valTrailTtl) {
      el.valTrailTtl.textContent = `${clamped}m`;
    }
    if (el.legendTrail2d) {
      el.legendTrail2d.textContent = `${clamped}m`;
    }
    if (el.legendTrail3d) {
      el.legendTrail3d.textContent = `${clamped}m`;
    }
  }

  function syncMeshToggleUI() {
    el.btnMeshToggle.classList.toggle("active", state.autoMesh);
    el.btnMeshToggle.textContent = state.autoMesh ? "AUTO: ON" : "AUTO: OFF";
    if (el.meshToggleDesc) {
      el.meshToggleDesc.textContent = state.autoMesh
        ? "Auto-mapping nearby mesh APs"
        : "Showing connected router only";
    }
  }

  function updateDashboardDOM() {
    const snap = state.telemetry;
    if (!snap) return;

    if (
      typeof snap.auto_mesh === "boolean" &&
      snap.auto_mesh !== state.autoMesh &&
      Date.now() > (state.meshToggleLockUntil || 0)
    ) {
      state.autoMesh = snap.auto_mesh;
      syncMeshToggleUI();
    }

    if (
      typeof snap.trail_retention_min === "number" &&
      snap.trail_retention_min >= 1 &&
      Date.now() > (state.trailSliderLockUntil || 0)
    ) {
      syncTrailRetentionUI(snap.trail_retention_min);
    }

    const ms =
      snap.motion_state === "active" || snap.motion_state === "subtle"
        ? snap.motion_state
        : "calm";
    el.motionPill.className = `motion-pill state-${ms}`;
    el.motionLabel.textContent = ms === "active" ? "ACTIVE MOVEMENT" : ms === "subtle" ? "SUBTLE MOTION" : "CALM";
    el.motionVal.textContent = (snap.motion_index || 0).toFixed(2);

    const activeTargets = (snap.targets || []).filter((t) => t.active !== false);
    el.headerTargets.textContent = String(activeTargets.length);
    el.headerRate.textContent = `${(snap.capture.sample_rate_hz || 0).toFixed(1)} Hz`;

    // Inferred Walls counters & HUD badge
    const inferredWalls = Array.isArray(snap.inferred_walls) ? snap.inferred_walls : [];
    const solidWalls = inferredWalls.filter((w) => (w.confidence || 0) >= 0.5).length;
    el.headerWalls.textContent = String(inferredWalls.length);
    if (el.headerWallsChip) {
      el.headerWallsChip.classList.toggle("has-walls", inferredWalls.length > 0);
    }
    if (snap.wall_inference && Date.now() >= state.wallConfigLockUntil) {
      syncWallInferenceUI(snap.wall_inference);
    }
    const wallSrcTag =
      snap.wall_inference?.active_source === "browser_llm"
        ? " | Browser 3B"
        : snap.wall_inference?.active_source === "local_llm"
          ? " | Local LLM"
          : "";
    if (el.wallsHud && el.wallsHudText) {
      el.wallsHud.classList.toggle("hidden", !state.layers.walls);
      el.wallsHud.classList.toggle("has-walls", inferredWalls.length > 0);
      if (inferredWalls.length === 0) {
        el.wallsHudText.textContent = "Walls: learning...";
      } else if (solidWalls > 0) {
        el.wallsHudText.textContent = `Walls: ${inferredWalls.length} (${solidWalls} solid)${wallSrcTag}`;
      } else {
        el.wallsHudText.textContent = `Walls: ${inferredWalls.length} tentative${wallSrcTag}`;
      }
    }

    const backendName = snap.capture.backend ? `${snap.capture.backend} | ` : "";
    const osName = snap.capture.os || "linux";
    el.osBadge.textContent = `${backendName}${osName}`;
    if (snap.capture.os && snap.capture.os !== state.lastServerOs) {
      state.lastServerOs = snap.capture.os;
      if (document.activeElement !== el.sourceMode) {
        const activeMode =
          snap.capture.mode && (UDP_CSI_UI_ENABLED || snap.capture.mode !== "udp_csi")
            ? snap.capture.mode
            : null;
        applySourceModeOptions(activeMode, snap.capture.os);
      }
    }
    if (el.captureModePill) {
      const modeLabel = snap.capture.mode === "simulator" ? "simulator" : (snap.capture.interface || "live");
      el.captureModePill.textContent = modeLabel;
    }

    const firstWifi = snap.capture.available_ifaces?.[0];
    el.sourceIface.placeholder = firstWifi
      ? `${firstWifi} (auto Wi-Fi)`
      : "auto (Wi-Fi)";
    if (UDP_CSI_UI_ENABLED && el.sourceUdp && snap.capture.udp_addr && document.activeElement !== el.sourceUdp) {
      el.sourceUdp.value = snap.capture.udp_addr;
    }

    el.sourceHealth.textContent = snap.capture.status_message || "";
    el.sourceHealth.className = `status-banner ${snap.capture.healthy ? "healthy" : "unhealthy"}`;
    if (el.settingsHealthDot) {
      el.settingsHealthDot.className = `settings-dot ${snap.capture.healthy ? "healthy" : "unhealthy"}`;
    }

    if (state.drawerOpen && snap.capture.available_ifaces?.length > 0) {
      const nextIfaceHtml = snap.capture.available_ifaces
        .map((iface) => `<option value="${escapeHTML(iface)}"></option>`)
        .join("");
      if (nextIfaceHtml !== state.domCache.ifaceHtml) {
        state.domCache.ifaceHtml = nextIfaceHtml;
        el.ifaceList.innerHTML = nextIfaceHtml;
      }
    }

    if (state.drawerOpen && snap.capture.known_ssids?.length > 0) {
      const nextSsidHtml = snap.capture.known_ssids
        .map((name) => `<option value="${escapeHTML(name)}"></option>`)
        .join("");
      if (nextSsidHtml !== state.domCache.ssidHtml) {
        state.domCache.ssidHtml = nextSsidHtml;
        el.knownSsidList.innerHTML = nextSsidHtml;
      }
    }
    if (snap.capture.connected_ssid && document.activeElement !== el.meshBaseSsid && !el.meshBaseSsid.dataset.userEdited) {
      el.meshBaseSsid.value = snap.capture.connected_ssid;
    }
    el.ssidRedactedHint.classList.toggle("hidden", !snap.capture.ssid_redacted);

    if (snap.capture.calibrating) {
      const calPct = Math.max(0, Math.min(100, Math.round(Number(snap.capture.calibrate_pct) || 0)));
      el.calWrap.classList.remove("hidden");
      el.calBar.style.width = `${calPct}%`;
      el.btnCalibrate.textContent = `Calibrating... ${calPct}%`;
      el.topbarCalLabel.textContent = `${calPct}%`;
    } else {
      el.calWrap.classList.add("hidden");
      el.btnCalibrate.textContent = "Calibrate Calm (3s)";
      el.topbarCalLabel.textContent = "Calibrate";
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
      const simSpeed = Number(snap.simulator.speed_scale);
      if (Number.isFinite(simSpeed) && el.sliderSimSpeed && document.activeElement !== el.sliderSimSpeed) {
        el.sliderSimSpeed.value = simSpeed.toFixed(1);
        if (el.valSimSpeed) el.valSimSpeed.textContent = `${simSpeed.toFixed(1)}x`;
      }
    }

    // Live Center <-> Connected Router Proximity HUD + Mesh / Router Location HUD
    const youAnchor = getYouAnchor();
    const nodes = snap.mesh_nodes || [];
    if (el.drawerMeshCount) {
      el.drawerMeshCount.textContent = `${nodes.length} ${nodes.length === 1 ? "node" : "nodes"}`;
    }
    if (el.drawerLinksTag) {
      const linkCount = (snap.links || []).length;
      el.drawerLinksTag.textContent = `${linkCount} ${linkCount === 1 ? "link" : "links"}`;
    }

    const primary = nodes.find((n) => n.is_primary) || nodes[0];
    if (primary) {
      const pLoc = describeMeshLocation(primary, youAnchor);
      const genTag = primary.wifi_gen ? ` | ${primary.wifi_gen}` : "";
      const pDist = Number.isFinite(Number(primary.est_distance_m)) ? Number(primary.est_distance_m).toFixed(1) : "--";
      const pRssiStr = Number.isFinite(Number(primary.rssi)) ? Number(primary.rssi).toFixed(0) : "--";
      el.proxWifi.textContent = state.autoMesh
        ? (primary.ssid || "Connected Wi-Fi")
        : `Router: ${primary.ssid || "Connected Wi-Fi"}`;
      el.proxDist.textContent = `~${pDist}m ${pLoc.dir}`;
      el.proxRssi.textContent = `${pRssiStr} dBm | Ch${primary.channel || "-"} ${primary.band}${genTag}`;
    } else {
      el.proxWifi.textContent = snap.capture.connected_ssid || "Scanning Wi-Fi...";
      el.proxDist.textContent = "-- m";
      el.proxRssi.textContent = "-- dBm";
    }

    const satellites = nodes.filter((n) => !n.is_primary);
    let nextMeshHudHtml = "";
    if (!state.autoMesh) {
      if (el.meshHudTitle) {
        el.meshHudTitle.textContent = "ROUTER LOCATION (FROM CENTER)";
      }
      if (primary) {
        const pLoc = describeMeshLocation(primary, youAnchor);
        const pxVal = Number.isFinite(Number(primary.x)) ? Number(primary.x).toFixed(1) : "0.0";
        const pyVal = Number.isFinite(Number(primary.y)) ? Number(primary.y).toFixed(1) : "0.0";
        const pzNum = Number.isFinite(Number(primary.z)) ? Number(primary.z) : 0;
        const zStr = `${pzNum >= 0 ? "+" : ""}${pzNum.toFixed(1)}m`;
        const pRssi = Number.isFinite(Number(primary.rssi)) ? Number(primary.rssi).toFixed(0) : "--";
        const pCh = Number.isFinite(Number(primary.channel)) && Number(primary.channel) > 0 ? String(Math.round(Number(primary.channel))) : "-";
        const genTag = primary.wifi_gen ? ` | ${primary.wifi_gen}` : "";
        nextMeshHudHtml = `
          <div class="mesh-hud-row">
            <span class="mesh-hud-name"><i class="mesh-hud-sq" style="background:#0ea5e9;"></i>Router (${escapeHTML(primary.ssid || "Wi-Fi")})</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.shortTag)}</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Position (X,Y,Z)</span>
            <span class="mesh-hud-loc">(${pxVal}m, ${pyVal}m, ${zStr})</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Signal</span>
            <span class="mesh-hud-loc">${pRssi} dBm | Ch${escapeHTML(pCh)} ${escapeHTML(primary.band)}${escapeHTML(genTag)}</span>
          </div>
          <div class="mesh-hud-row">
            <span class="mesh-hud-name" style="color:#94a3b8;">Elevation</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.floorLong)}</span>
          </div>
        `;
      } else {
        nextMeshHudHtml = `<div style="color:#64748b;">Locating connected router...</div>`;
      }
    } else {
      if (el.meshHudTitle) {
        el.meshHudTitle.textContent = "APPROX MESH LOCATIONS (FROM CENTER)";
      }
      if (satellites.length === 0 && primary) {
        const pLoc = describeMeshLocation(primary, youAnchor);
        nextMeshHudHtml = `
          <div class="mesh-hud-row">
            <span class="mesh-hud-name"><i class="mesh-hud-sq" style="background:#0ea5e9;"></i>Router (${escapeHTML(primary.ssid || "Wi-Fi")})</span>
            <span class="mesh-hud-loc">${escapeHTML(pLoc.shortTag)}</span>
          </div>
          <div style="color:#64748b;">Scanning for satellite mesh nodes...</div>
        `;
      } else if (satellites.length === 0) {
        nextMeshHudHtml = `<div style="color:#64748b;">Waiting for mesh nodes...</div>`;
      } else {
        const shown = satellites.slice(0, 5);
        nextMeshHudHtml = shown.map((mn, idx) => {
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
        if (satellites.length > 5) {
          nextMeshHudHtml += `
            <div class="mesh-hud-row" style="color:#94a3b8;border-top:1px solid rgba(148,163,184,0.16);margin-top:2px;padding-top:3px;">
              <span>+${satellites.length - 5} more mesh nodes</span>
              <span>Settings -&gt; Mesh</span>
            </div>
          `;
        }
      }
    }
    if (el.meshHud) {
      el.meshHud.classList.toggle("hidden", !state.layers.nodes);
    }
    if (nextMeshHudHtml !== state.domCache.meshHudHtml) {
      state.domCache.meshHudHtml = nextMeshHudHtml;
      el.meshHudRows.innerHTML = nextMeshHudHtml;
    }

    // Drawer-only panels: skip DOM rebuilds when drawer is closed or tab is hidden,
    // and memoize HTML so clicks on .layer-pill buttons are never dropped mid-click.
    const sigs = snap.signals || [];
    el.signalCountTag.textContent = String(sigs.length);

    // Sync Max Mesh Nodes slider dynamically to the total detected Wi-Fi signals (0 = All).
    const uniqueBssids = new Set();
    for (const sg of sigs) {
      if (sg && sg.bssid) uniqueBssids.add(String(sg.bssid).toLowerCase());
    }
    const detectedCount = Math.max(uniqueBssids.size, nodes.length);
    state.meshDetectedCount = detectedCount;
    if (
      typeof snap.max_mesh_nodes === "number" &&
      Date.now() > state.meshMaxLockUntil &&
      document.activeElement !== el.sliderMeshMax
    ) {
      state.meshMaxNodes = Math.max(0, Math.round(snap.max_mesh_nodes));
    }
    if (el.sliderMeshMax && document.activeElement !== el.sliderMeshMax) {
      const sliderMax = Math.max(2, detectedCount, state.meshMaxNodes > 0 ? state.meshMaxNodes : 0);
      el.sliderMeshMax.max = String(sliderMax);
      if (state.meshMaxNodes === 0) {
        el.sliderMeshMax.value = String(sliderMax);
        el.valMeshMax.textContent = detectedCount > 0 ? `All (${detectedCount})` : "All";
      } else {
        const clamped = Math.min(sliderMax, state.meshMaxNodes);
        el.sliderMeshMax.value = String(clamped);
        el.valMeshMax.textContent = detectedCount > 0 ? `${clamped} / ${detectedCount}` : String(clamped);
      }
    }

    if (state.drawerOpen && state.drawerTab === "setup") {
      const layers = snap.layers || [];
      const nextStrataHtml = layers.map((ly) => {
        const pct = Math.max(0, Math.min(100, Math.round((Number(ly.motion_level) || 0) * 100)));
        const safeLayer = ly.layer === "above" || ly.layer === "below" ? ly.layer : "room";
        const safeState = ly.state === "active" || ly.state === "subtle" ? ly.state : "calm";
        const nodeCount = Math.max(0, Math.round(Number(ly.node_count) || 0));
        const meanRssi = Number(ly.mean_rssi);
        const fillCol = safeState === "active" ? "#f43f5e" : safeState === "subtle" ? "#f59e0b" : "#10b981";
        const nodeNoun = state.autoMesh
          ? (nodeCount === 1 ? "mesh AP" : "mesh APs")
          : (nodeCount === 1 ? "router" : "routers");
        return `
          <div class="room-card layer-${safeLayer} state-${safeState}">
            <div class="room-top">
              <span class="room-name">${escapeHTML(ly.label)}</span>
              <span class="room-badge ${safeState}">${escapeHTML(safeState)}</span>
            </div>
            <div class="room-meta mono">
              <span>${nodeCount} ${nodeNoun} | Mot ${pct}%</span>
              <span>${nodeCount > 0 && Number.isFinite(meanRssi) ? meanRssi.toFixed(0) + " dBm" : "--"}</span>
            </div>
            <div class="meter"><div class="meter-fill" style="width:${pct}%;background:${fillCol};"></div></div>
          </div>
        `;
      }).join("");
      if (nextStrataHtml !== state.domCache.strataHtml) {
        state.domCache.strataHtml = nextStrataHtml;
        el.strataList.innerHTML = nextStrataHtml;
      }

      const nextMeshListHtml = nodes.length === 0
        ? `<div class="hint">Waiting for Wi-Fi signals to locate router...</div>`
        : nodes.map((mn) => {
            const loc = describeMeshLocation(mn, youAnchor);
            const sqCol = mn.is_primary ? "#0ea5e9" : mn.layer === "above" ? "#a855f7" : mn.layer === "below" ? "#f59e0b" : "#06b6d4";
            const rolePrefix = mn.is_primary ? (state.autoMesh ? "[MAIN] " : "[ROUTER] ") : "";
            const genTag = mn.wifi_gen ? ` | ${mn.wifi_gen}` : "";
            const chLabel = Number.isFinite(Number(mn.channel)) && Number(mn.channel) > 0 ? String(Math.round(Number(mn.channel))) : "-";
            const rssiLabel = Number.isFinite(Number(mn.rssi)) ? Number(mn.rssi).toFixed(0) : "--";
            return `
            <div class="mesh-card ${mn.is_primary ? "primary" : ""}">
              <div class="mesh-head">
                <span class="mesh-title" title="${escapeHTML(mn.bssid)}"><i class="mesh-hud-sq" style="display:inline-block;background:${sqCol};margin-right:5px;vertical-align:middle;"></i>${rolePrefix}${escapeHTML(mn.ssid)}</span>
                <span class="mono" style="font-size:10px;color:#7dd3fc;">${rssiLabel} dBm</span>
              </div>
              <div class="mesh-loc mono" title="${escapeHTML(loc.fullTag)}">Loc: ${escapeHTML(loc.fullTag)}</div>
              <div class="mesh-sub mono">
                <span>${escapeHTML(mn.band || "")} ch${escapeHTML(chLabel)}${escapeHTML(genTag)}</span>
                <span class="layer-pills">
                  <button class="layer-pill ${mn.layer === "above" ? "active-above" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="above">Up</button>
                  <button class="layer-pill ${mn.layer === "room" ? "active-room" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="room">Rm</button>
                  <button class="layer-pill ${mn.layer === "below" ? "active-below" : ""}" data-ov-bssid="${escapeHTML(mn.bssid)}" data-ov-layer="below">Dn</button>
                </span>
              </div>
            </div>
          `;
          }).join("");
      if (nextMeshListHtml !== state.domCache.meshListHtml && !el.meshList.matches(":active")) {
        state.domCache.meshListHtml = nextMeshListHtml;
        el.meshList.innerHTML = nextMeshListHtml;
      }
    }

    if (state.drawerOpen && state.drawerTab === "signals") {
      const sigSorted = [...sigs].sort((a, b) => {
        const aConn = a.bssid.includes(":connected") || (a.ssid || "").toLowerCase().includes("(connected)") ? 1 : 0;
        const bConn = b.bssid.includes(":connected") || (b.ssid || "").toLowerCase().includes("(connected)") ? 1 : 0;
        if (aConn !== bConn) return bConn - aConn;
        if (b.motion_score !== a.motion_score) return b.motion_score - a.motion_score;
        return b.filtered_rssi - a.filtered_rssi;
      });
      const nextSignalHtml = sigSorted.slice(0, 128).map((sg) => {
        const mScore = Number.isFinite(Number(sg.motion_score)) ? Number(sg.motion_score) : 0;
        const mPct = Math.max(0, Math.min(100, Math.round(mScore * 100)));
        const mCol = mScore > 0.35 ? "#f43f5e" : mScore > 0.16 ? "#f59e0b" : "#10b981";
        const isRealMac = sg.bssid && !sg.bssid.startsWith("mac:") && !sg.bssid.startsWith("proc:");
        const sgCh = Number.isFinite(Number(sg.channel)) && Number(sg.channel) > 0 ? Math.round(Number(sg.channel)) : 0;
        const sgFreq = Number.isFinite(Number(sg.freq_mhz)) ? Number(sg.freq_mhz) : 0;
        const sgDist = Number.isFinite(Number(sg.est_distance_m)) ? Number(sg.est_distance_m).toFixed(0) : "--";
        const sgRssi = Number.isFinite(Number(sg.filtered_rssi)) ? Number(sg.filtered_rssi).toFixed(1) : "--";
        const sgDelta = Number.isFinite(Number(sg.delta_db)) ? Number(sg.delta_db).toFixed(1) : "--";
        const band = sgFreq >= 5925 ? "6G" : (sgFreq >= 5000 || sgCh > 14) ? "5G" : "2.4G";
        const genBadge = sg.wifi_gen
          ? `<span class="wifi-gen-badge mono ${wifiGenBadgeClass(sg.wifi_gen)}">${escapeHTML(sg.wifi_gen)}</span>`
          : "";
        const subText = isRealMac
          ? `${sg.bssid.slice(0, 11)}.. | ${band} ch${sgCh || "-"} | ~${sgDist}m`
          : `ch${sgCh || "-"} ${band} | ~${sgDist}m`;
        const isConn = sg.bssid.includes(":connected") || (sg.ssid || "").toLowerCase().includes("(connected)");
        const nameStyle = isConn ? 'style="color:#38bdf8;"' : "";
        return `
          <tr>
            <td>
              <div class="sig-name-row">
                <div class="sig-name" ${nameStyle} title="${escapeHTML(sg.ssid)} (${escapeHTML(sg.bssid)})">${escapeHTML(sg.ssid || sg.bssid)}</div>
                ${genBadge}
              </div>
              <div class="sig-sub mono">${escapeHTML(subText)}</div>
            </td>
            <td class="mono">${sgRssi}</td>
            <td class="mono">${sgDelta}</td>
            <td>
              <div class="meter"><div class="meter-fill" style="width:${mPct}%;background:${mCol};"></div></div>
            </td>
          </tr>
        `;
      }).join("");
      if (nextSignalHtml !== state.domCache.signalHtml) {
        state.domCache.signalHtml = nextSignalHtml;
        el.signalTbody.innerHTML = nextSignalHtml;
      }
    }

    // Tracked People (RF DensePose Re-ID panel)
    if (el.peopleList) {
      const allPeople = Array.isArray(snap.targets) ? snap.targets : [];
      const hasCsiPose = allPeople.some((t) => t.densepose?.mode === "csi_densepose");
      const hasAnyPose = allPeople.some((t) => Boolean(t.densepose));
      if (el.denseposeModeTag) {
        if (hasCsiPose) {
          el.denseposeModeTag.textContent = "CSI Pose";
          el.denseposeModeTag.className = "tag tag-cyan mono";
        } else if (hasAnyPose) {
          el.denseposeModeTag.textContent = "RSSI Gait";
          el.denseposeModeTag.className = "tag mono";
        } else {
          el.denseposeModeTag.textContent = "Re-ID Ready";
          el.denseposeModeTag.className = "tag mono";
        }
      }
      const partLabels = ["HD", "TR", "LA", "RA", "LL", "RL"];
      const nextPeopleHtml = allPeople.length === 0
        ? `<div class="hint">No people tracked yet. RF DensePose locks person signatures on movement.</div>`
        : allPeople.slice(0, 6).map((tg, idx) => {
            const pal = getTargetPalette(tg, idx);
            const isActive = tg.active !== false;
            const dp = tg.densepose || {};
            const rawPosture = String(dp.posture || (isActive ? "standing" : "stationary")).toLowerCase();
            const safePosture =
              rawPosture === "walking" ||
              rawPosture === "running" ||
              rawPosture === "standing" ||
              rawPosture === "crouching" ||
              rawPosture === "stationary"
                ? rawPosture
                : (isActive ? "standing" : "stationary");
            const postureLabel = safePosture === "stationary" ? "Resting" : safePosture;
            const sigText = dp.signature_id ? String(dp.signature_id) : "learning...";
            const confVal = Number(dp.reid_confidence);
            const confPct = Number.isFinite(confVal) && confVal > 0 ? `${Math.round(confVal * 100)}%` : "--";
            const matches = Math.max(0, Math.round(Number(dp.reid_matches) || 0));
            const ly = tg.layer === "above" || tg.layer === "below" ? tg.layer : "room";
            const floorText = ly === "above" ? "Above +Z" : ly === "below" ? "Below -Z" : "Same Floor";
            const floorBadge = `<span class="person-floor-pill floor-${ly} mono" title="Locked floor stratum for this person">${floorText}</span>`;
            const reidBadge = matches > 0
              ? `<span class="person-reid-pill mono" title="Biometric re-identifications across pauses or crossings">Re-ID x${matches}</span>`
              : "";
            const hEst = Number.isFinite(Number(dp.height_est_m)) ? `~${Number(dp.height_est_m).toFixed(2)}m` : "";
            const gait = Number.isFinite(Number(dp.gait_hz)) && Number(dp.gait_hz) > 0.05
              ? `${Number(dp.gait_hz).toFixed(1)}Hz`
              : "";
            const physMeta = [hEst, gait].filter(Boolean).join(" | ");
            const parts = Array.isArray(dp.body_parts) && dp.body_parts.length === 6
              ? dp.body_parts
              : [0.16, 0.24, 0.15, 0.15, 0.15, 0.15];
            const barsHtml = parts.map((val, bi) => {
              const pct = Math.max(8, Math.min(100, Math.round((Number(val) || 0) * 260)));
              return `<div class="part-cell"><div class="part-track"><div class="part-fill" style="width:${pct}%;background:${pal.core};"></div></div><span class="part-lbl mono">${partLabels[bi]}</span></div>`;
            }).join("");
            return `
              <div class="person-card ${isActive ? "" : "resting"}" style="border-left-color:${pal.core};">
                <div class="person-top">
                  <span class="person-ident">
                    <i class="person-dot" style="background:${pal.core};"></i>
                    <span class="person-name">${escapeHTML(formatPersonLabel(tg.label))}</span>
                    ${floorBadge}
                    ${reidBadge}
                  </span>
                  <span class="person-posture posture-${safePosture}">${escapeHTML(postureLabel)}</span>
                </div>
                <div class="person-meta mono">
                  <span class="person-sig" title="Locked RF DensePose biometric signature">${escapeHTML(sigText)} (${escapeHTML(confPct)})</span>
                  <span>${escapeHTML(physMeta || (dp.mode === "csi_densepose" ? "CSI" : "RSSI"))}</span>
                </div>
                <div class="person-parts-bar" title="RF DensePose 6-zone energy: Head, Torso, L/R Arm, L/R Leg">${barsHtml}</div>
              </div>
            `;
          }).join("");
      if (nextPeopleHtml !== state.domCache.peopleHtml) {
        state.domCache.peopleHtml = nextPeopleHtml;
        el.peopleList.innerHTML = nextPeopleHtml;
      }
    }

    // Movement Activity Feed
    const evs = snap.events || [];
    if (el.eventCountTag) {
      el.eventCountTag.textContent = String(evs.length);
    }
    const nextEventHtml = evs.length === 0
      ? `<div class="hint">Room is calm. Movement detections will appear here.</div>`
      : evs.slice(0, 16).map((ev) => {
          const ts = new Date(ev.timestamp).toLocaleTimeString([], { hour12: false });
          const rawSev = String(ev.severity || "").toLowerCase();
          const safeSev =
            rawSev === "active" || rawSev === "alert"
              ? "active"
              : rawSev === "subtle" || rawSev === "warn"
                ? "subtle"
                : "info";
          return `
            <div class="event-item sev-${safeSev}">
              <span class="event-time mono">${escapeHTML(ts)}</span>
              <span>${escapeHTML(ev.message)}</span>
            </div>
          `;
        }).join("");
    if (nextEventHtml !== state.domCache.eventHtml) {
      state.domCache.eventHtml = nextEventHtml;
      el.eventList.innerHTML = nextEventHtml;
    }
  }

  function escapeHTML(str) {
    return String(str == null ? "" : str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;")
      .replace(/\//g, "&#x2F;");
  }

  // ---------- Camera Presets & Smooth 2D/3D Switching ----------
  function setAutoOrbit(enabled, announce) {
    const next = Boolean(enabled);
    if (next && is2DMode()) {
      setCameraPreset("iso", false);
    }
    state.autoOrbit = next;
    syncCameraControlsUI();
    if (announce) {
      showToast(state.autoOrbit ? "3D Auto Orbit enabled" : "3D Auto Orbit paused");
    }
  }

  function center2DMap(resetZoom, announce) {
    state.panTarget = getYouPanOffset();
    if (resetZoom && is2DMode()) {
      state.camTarget = { yaw: 0.0, pitch: Math.PI / 2, zoom: 1.0 };
    }
    syncCameraControlsUI();
    if (announce) {
      showToast("2D map centered");
    }
  }

  function setCameraPreset(preset, immediate) {
    state.camPreset = preset;
    let target;
    if (preset === "side") {
      state.last3DCamPreset = "side";
      state.auto2DFromLayers = false;
      if (!state.layers.above && !state.layers.below) {
        state.layers.above = true;
        state.layers.below = false;
        syncLayerButtons();
      }
      target = { yaw: -0.18, pitch: 0.19, zoom: 0.84 };
    } else if (preset === "iso") {
      state.last3DCamPreset = "iso";
      state.auto2DFromLayers = false;
      if (!state.layers.above && !state.layers.below) {
        state.layers.above = true;
        state.layers.below = false;
        syncLayerButtons();
      }
      target = { yaw: -0.58, pitch: 0.46, zoom: 0.80 };
    } else {
      state.camPreset = "top";
      state.autoOrbit = false;
      state.layers.above = false;
      state.layers.below = false;
      state.auto2DFromLayers = true;
      syncLayerButtons();
      const youPan = getYouPanOffset();
      if (immediate) {
        state.pan2d = { ...youPan };
        state.panTarget = null;
      } else {
        state.panTarget = youPan;
      }
      target = { yaw: 0.0, pitch: Math.PI / 2, zoom: 1.0 };
    }

    if (immediate) {
      state.cam = { ...target };
      state.camTarget = null;
    } else {
      state.camTarget = target;
    }

    document.querySelectorAll("#camera-group .cam-btn[data-cam]").forEach((b) => {
      b.classList.toggle("active", b.dataset.cam === state.camPreset);
    });
    if (el.cursorReadout) {
      const txt = el.cursorReadout.textContent || "";
      if (is2DMode()) {
        el.cursorReadout.textContent = txt.replace(/^3D View:/, "2D Floor:").replace(/^3D \(/, "2D (");
      } else {
        el.cursorReadout.textContent = txt.replace(/^2D Floor:/, "3D View:").replace(/^2D \(/, "3D (");
      }
    }
    syncCameraControlsUI();
    render3DScene();
  }

  // ---------- Canvas Pointer & Wheel Interaction ----------
  floorCanvas.addEventListener("pointerdown", (e) => {
    if (!state.floorplan) return;
    state.camTarget = null;
    state.panTarget = null;
    const rect = floorCanvas.getBoundingClientRect();
    const cam = makeCamera(rect);
    state.orbitDrag = {
      mode: is2DMode() ? "pan2d" : "orbit3d",
      x: e.clientX,
      y: e.clientY,
      yaw: state.cam.yaw,
      pitch: state.cam.pitch,
      panX: state.pan2d.x,
      panY: state.pan2d.y,
      scale: cam.baseScale || 40,
      moved: false,
    };
    floorCanvas.classList.add("dragging");
    floorCanvas.setPointerCapture(e.pointerId);
  });

  floorCanvas.addEventListener("pointermove", (e) => {
    if (!state.floorplan) return;
    const rect = floorCanvas.getBoundingClientRect();

    if (state.orbitDrag) {
      const dx = e.clientX - state.orbitDrag.x;
      const dy = e.clientY - state.orbitDrag.y;
      if (Math.hypot(dx, dy) > 4) state.orbitDrag.moved = true;

      if (state.orbitDrag.mode === "pan2d") {
        const nextPan = clampPan2d(
          state.orbitDrag.panX - dx / state.orbitDrag.scale,
          state.orbitDrag.panY - dy / state.orbitDrag.scale
        );
        state.pan2d.x = nextPan.x;
        state.pan2d.y = nextPan.y;
        syncCameraControlsUI();
        render3DScene();
        return;
      }

      if (state.orbitDrag.moved && state.autoOrbit) {
        state.autoOrbit = false;
        syncCameraControlsUI();
      }
      state.cam.yaw = state.orbitDrag.yaw + dx * 0.008;
      if (!state.layers.above && !state.layers.below) {
        state.cam.pitch = Math.PI / 2;
      } else {
        state.cam.pitch = Math.max(0.05, Math.min(1.42, state.orbitDrag.pitch + dy * 0.008));
        if (state.camPreset === "top" && state.cam.pitch < 1.38) {
          state.camPreset = "iso";
          state.last3DCamPreset = "iso";
          document.querySelectorAll("#camera-group .cam-btn[data-cam]").forEach((b) => {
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

    const snap = state.telemetry;
    const prevWallId = state.hoveredWall?.id || null;
    state.hoveredWall = findHoveredWall(w, snap?.inferred_walls);
    if ((state.hoveredWall?.id || null) !== prevWallId) {
      render3DScene();
    }

    let covStr = "--";
    let motStr = "--";
    if (snap?.coverage_grid?.cols > 0 && snap?.coverage_grid?.rows > 0 && Array.isArray(snap.coverage_grid.values)) {
      const c = Math.min(snap.coverage_grid.cols - 1, Math.max(0, Math.floor((w.x / state.floorplan.width_m) * snap.coverage_grid.cols)));
      const r = Math.min(snap.coverage_grid.rows - 1, Math.max(0, Math.floor((w.y / state.floorplan.height_m) * snap.coverage_grid.rows)));
      const idx = r * snap.coverage_grid.cols + c;
      const cv = snap.coverage_grid.values[idx];
      if (Number.isFinite(cv)) covStr = cv.toFixed(1);
      const mv = snap.motion_grid?.values?.[idx];
      if (Number.isFinite(mv)) motStr = mv.toFixed(2);
    }

    const wallSrcName =
      state.hoveredWall?.source === "browser_llm"
        ? "Browser 3B"
        : state.hoveredWall?.source === "local_llm"
          ? "Local LLM"
          : "Edge";
    const wallMat = state.hoveredWall?.material ? ` ${state.hoveredWall.material}` : "";
    const wallNote = state.hoveredWall
      ? ` | Wall [${state.hoveredWall.kind || "boundary"}${wallMat} | ${wallSrcName}] ${Math.round((state.hoveredWall.confidence || 0) * 100)}% (${state.hoveredWall.samples || 0} samples)`
      : "";
    el.cursorReadout.textContent = `${is2DMode() ? "2D" : "3D"} (${w.x.toFixed(1)}m, ${w.y.toFixed(1)}m) | Signal: ${covStr} dBm | Motion: ${motStr}${wallNote}`;
  });

  floorCanvas.addEventListener("pointerleave", () => {
    if (state.hoveredWall) {
      state.hoveredWall = null;
      render3DScene();
    }
  });

  floorCanvas.addEventListener("pointercancel", () => {
    state.orbitDrag = null;
    floorCanvas.classList.remove("dragging");
  });

  floorCanvas.addEventListener("pointerup", async (e) => {
    if (!state.orbitDrag) return;
    const wasClick = !state.orbitDrag.moved;
    const dragMode = state.orbitDrag.mode;
    state.orbitDrag = null;
    floorCanvas.classList.remove("dragging");

    if (!wasClick) return;
    const rect = floorCanvas.getBoundingClientRect();
    const cam = makeCamera(rect);

    // In 2D live mode (or Shift+click in simulator), clicking smoothly centers the map on the clicked point
    if (dragMode === "pan2d" && (!state.telemetry?.simulator?.active || e.shiftKey)) {
      const fp = state.floorplan || { width_m: 10, height_m: 8 };
      const raw = cam.unprojectFloorRaw(e.clientX - rect.left, e.clientY - rect.top);
      state.panTarget = clampPan2d(raw.x - fp.width_m * 0.5, raw.y - fp.height_m * 0.5);
      syncCameraControlsUI();
      return;
    }

    // In Simulator mode, a single click guides Walker A (skip dblclick second click)
    if (state.telemetry?.simulator?.active && e.detail < 2) {
      const w = cam.unprojectFloor(e.clientX - rect.left, e.clientY - rect.top);
      try {
        await api("POST", "/api/simulator/control", { move_to_x: w.x, move_to_y: w.y });
        showToast(`Guiding Walker A to (${w.x.toFixed(1)}m, ${w.y.toFixed(1)}m)`);
      } catch (err) {
        showToast(err.message);
      }
    }
  });

  floorCanvas.addEventListener("dblclick", () => {
    if (!state.floorplan) return;
    if (is2DMode()) {
      center2DMap(true, true);
    }
  });

  floorCanvas.addEventListener("wheel", (e) => {
    e.preventDefault();
    state.camTarget = null;
    const factor = e.deltaY > 0 ? 0.92 : 1.08;
    state.cam.zoom = Math.max(0.55, Math.min(2.2, state.cam.zoom * factor));
    syncCameraControlsUI();
    render3DScene();
  }, { passive: false });

  // ---------- Event Bindings ----------
  document.getElementById("camera-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".cam-btn[data-cam]");
    if (btn) setCameraPreset(btn.dataset.cam, false);
  });

  if (el.btnAutoOrbit) {
    el.btnAutoOrbit.addEventListener("click", () => {
      setAutoOrbit(!state.autoOrbit, true);
    });
  }

  if (el.btnCenter2d) {
    el.btnCenter2d.addEventListener("click", () => {
      center2DMap(true, true);
    });
  }

  document.getElementById("btn-zoom-in").addEventListener("click", () => {
    state.camTarget = null;
    state.cam.zoom = Math.min(2.4, state.cam.zoom * 1.15);
    syncCameraControlsUI();
    render3DScene();
  });

  document.getElementById("btn-zoom-out").addEventListener("click", () => {
    state.camTarget = null;
    state.cam.zoom = Math.max(0.55, state.cam.zoom * 0.87);
    syncCameraControlsUI();
    render3DScene();
  });

  document.getElementById("layer-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".layer-btn");
    if (!btn) return;
    const key = btn.dataset.layer;
    if (!key || !Object.hasOwn(state.layers, key)) return;
    state.layers[key] = !state.layers[key];
    syncLayerButtons();

    if (key === "above" || key === "below") {
      if (!state.layers.above && !state.layers.below) {
        if (state.camPreset !== "top") {
          state.last3DCamPreset = state.camPreset;
        }
        state.auto2DFromLayers = true;
        setCameraPreset("top", false);
        showToast("Above & Below off - switched to 2D view");
        return;
      }
      if (state.layers[key] && (state.auto2DFromLayers || state.camPreset === "top")) {
        state.auto2DFromLayers = false;
        setCameraPreset(state.last3DCamPreset || "iso", false);
        showToast("Vertical stratum enabled - switched to 3D view");
        return;
      }
    }

    if (key === "walls") {
      updateDashboardDOM();
      showToast(state.layers.walls ? "Inferred walls overlay shown" : "Inferred walls overlay hidden");
    }
    if (key === "nodes") {
      updateDashboardDOM();
      showToast(state.layers.nodes ? "Wi-Fi & Mesh markers shown" : "Wi-Fi & Mesh markers hidden");
    }
    render3DScene();
  });

  // Settings & Signals Drawer Bindings
  el.btnSettingsDrawer.addEventListener("click", () => setDrawerOpen(!state.drawerOpen));
  el.btnCloseDrawer.addEventListener("click", () => setDrawerOpen(false));
  el.drawerBackdrop.addEventListener("click", () => setDrawerOpen(false));
  document.querySelectorAll(".drawer-tab").forEach((btn) => {
    btn.addEventListener("click", () => setDrawerTab(btn.dataset.tab));
  });

  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && state.drawerOpen) {
      setDrawerOpen(false);
      return;
    }
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    if (
      e.target &&
      (e.target.tagName === "INPUT" ||
        e.target.tagName === "SELECT" ||
        e.target.tagName === "TEXTAREA" ||
        e.target.isContentEditable)
    ) {
      return;
    }
    if (e.key === "1") setCameraPreset("top", false);
    if (e.key === "2") setCameraPreset("side", false);
    if (e.key === "3") setCameraPreset("iso", false);
    if (e.key === "o" || e.key === "O") setAutoOrbit(!state.autoOrbit, true);
    if ((e.key === "c" || e.key === "C" || e.key === "0") && is2DMode()) center2DMap(true, true);
    if (e.key === "w" || e.key === "W") {
      state.layers.walls = !state.layers.walls;
      syncLayerButtons();
      updateDashboardDOM();
      render3DScene();
    }
  });

  // Mesh Auto-Map Toggle, Base Station Name, Max Nodes & Per-Node Elevation Override
  el.btnMeshToggle.addEventListener("click", async () => {
    const prev = state.autoMesh;
    state.autoMesh = !state.autoMesh;
    state.meshToggleLockUntil = Date.now() + 700;
    syncMeshToggleUI();
    try {
      await api("POST", "/api/mesh/config", { auto_mesh: state.autoMesh });
      updateDashboardDOM();
      render3DScene();
      showToast(state.autoMesh ? "Mesh auto-mapping enabled" : "Mesh auto-mapping off - showing Router location");
    } catch (err) {
      state.autoMesh = prev;
      syncMeshToggleUI();
      showToast(err.message);
    }
  });

  el.meshBaseSsid.addEventListener("input", () => {
    el.meshBaseSsid.dataset.userEdited = "1";
  });
  async function applyBaseSsid() {
    const val = el.meshBaseSsid.value.trim();
    delete el.meshBaseSsid.dataset.userEdited;
    try {
      await api("POST", "/api/mesh/config", { base_ssid: val });
      showToast(val ? `Base Station Wi-Fi set to "${val}"` : "Reset Base Station Wi-Fi name to auto");
    } catch (err) {
      showToast(err.message);
    }
  }
  el.btnSetBaseSsid.addEventListener("click", applyBaseSsid);
  el.meshBaseSsid.addEventListener("keydown", (e) => {
    if (e.key === "Enter") applyBaseSsid();
  });

  el.sliderMeshMax.addEventListener("input", () => {
    const v = parseInt(el.sliderMeshMax.value, 10) || 1;
    const maxV = parseInt(el.sliderMeshMax.max, 10) || 2;
    const det = state.meshDetectedCount || 0;
    if (v >= maxV) {
      el.valMeshMax.textContent = det > 0 ? `All (${det})` : "All";
    } else {
      el.valMeshMax.textContent = det > 0 ? `${v} / ${det}` : String(v);
    }
  });
  el.sliderMeshMax.addEventListener("change", async () => {
    const v = parseInt(el.sliderMeshMax.value, 10) || 1;
    const maxV = parseInt(el.sliderMeshMax.max, 10) || 2;
    state.meshMaxNodes = v >= maxV ? 0 : v;
    state.meshMaxLockUntil = Date.now() + 2000;
    try {
      await api("POST", "/api/mesh/config", { max_nodes: state.meshMaxNodes });
    } catch (err) {
      showToast(err.message);
    }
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
    const val = parseFloat(el.sliderThreshold.value);
    el.valThreshold.textContent = val.toFixed(2);
    if (state.floorplan?.calibration) {
      state.floorplan.calibration.motion_threshold = val;
      renderWaveform();
    }
  });
  el.sliderThreshold.addEventListener("change", async () => {
    const val = parseFloat(el.sliderThreshold.value);
    if (state.floorplan?.calibration) state.floorplan.calibration.motion_threshold = val;
    try {
      await api("POST", "/api/source", { motion_threshold: val });
    } catch (err) {
      showToast(err.message);
    }
  });

  el.sliderPathloss.addEventListener("input", () => {
    el.valPathloss.textContent = Number(el.sliderPathloss.value).toFixed(2);
  });
  el.sliderPathloss.addEventListener("change", async () => {
    const val = parseFloat(el.sliderPathloss.value);
    if (state.floorplan?.calibration) state.floorplan.calibration.path_loss_exponent = val;
    try {
      await api("POST", "/api/source", { path_loss_exponent: val });
    } catch (err) {
      showToast(err.message);
    }
  });

  if (el.sliderTrailTtl) {
    el.sliderTrailTtl.addEventListener("input", () => {
      const val = Math.max(1, Math.min(MAX_TRAIL_MIN, parseInt(el.sliderTrailTtl.value, 10) || DEFAULT_TRAIL_MIN));
      state.trailSliderLockUntil = Date.now() + 900;
      state.trailRetentionMin = val;
      if (el.valTrailTtl) el.valTrailTtl.textContent = `${val}m`;
      if (el.legendTrail2d) el.legendTrail2d.textContent = `${val}m`;
      if (el.legendTrail3d) el.legendTrail3d.textContent = `${val}m`;
      if (state.floorplan?.calibration) state.floorplan.calibration.trail_retention_min = val;
      render3DScene();
    });
    el.sliderTrailTtl.addEventListener("change", async () => {
      const val = Math.max(1, Math.min(MAX_TRAIL_MIN, parseInt(el.sliderTrailTtl.value, 10) || DEFAULT_TRAIL_MIN));
      state.trailSliderLockUntil = Date.now() + 900;
      syncTrailRetentionUI(val);
      if (state.floorplan?.calibration) state.floorplan.calibration.trail_retention_min = val;
      try {
        await api("POST", "/api/source", { trail_retention_min: val });
        showToast(`Visible dotted trails set to ${val}m`);
      } catch (err) {
        showToast(err.message);
      }
    });
  }

  async function triggerCalibration() {
    try {
      await api("POST", "/api/calibration/baseline", { duration_sec: 3.0 });
      showToast("Calibrating calm room baseline for 3 seconds...");
    } catch (err) {
      showToast(err.message);
    }
  }
  el.btnCalibrate.addEventListener("click", triggerCalibration);
  el.btnTopbarCalibrate.addEventListener("click", triggerCalibration);

  el.btnSimPause.addEventListener("click", async () => {
    try {
      await api("POST", "/api/simulator/control", { paused: !(state.telemetry?.simulator?.paused) });
    } catch (err) {
      showToast(err.message);
    }
  });
  el.btnSimAutowalk.addEventListener("click", async () => {
    try {
      await api("POST", "/api/simulator/control", { auto_walk: !(state.telemetry?.simulator?.auto_walk) });
    } catch (err) {
      showToast(err.message);
    }
  });
  el.simCountGroup.addEventListener("click", async (e) => {
    const btn = e.target.closest("button");
    if (!btn) return;
    try {
      await api("POST", "/api/simulator/control", { person_count: Number(btn.dataset.count) });
    } catch (err) {
      showToast(err.message);
    }
  });
  el.sliderSimSpeed.addEventListener("input", () => {
    el.valSimSpeed.textContent = `${Number(el.sliderSimSpeed.value).toFixed(1)}x`;
  });
  el.sliderSimSpeed.addEventListener("change", async () => {
    try {
      await api("POST", "/api/simulator/control", { speed_scale: parseFloat(el.sliderSimSpeed.value) });
    } catch (err) {
      showToast(err.message);
    }
  });

  // ---------- SSE Telemetry Stream ----------
  function connectSSE() {
    if (state.sseReconnectTimer) {
      clearTimeout(state.sseReconnectTimer);
      state.sseReconnectTimer = null;
    }
    if (state.sse) {
      try {
        state.sse.close();
      } catch (_) {}
      state.sse = null;
    }
    const es = new EventSource("/api/stream");
    state.sse = es;
    es.onopen = () => {
      state.sseBackoffMs = 1500;
      el.sseBadge.className = "sse-badge connected";
      el.sseText.textContent = "Live";
    };
    es.onerror = () => {
      el.sseBadge.className = "sse-badge disconnected";
      if (es.readyState === EventSource.CLOSED) {
        el.sseText.textContent = "Offline (retrying)";
        try {
          es.close();
        } catch (_) {}
        if (state.sse === es) {
          state.sse = null;
        }
        const delay = state.sseBackoffMs;
        state.sseBackoffMs = Math.min(10000, Math.round(state.sseBackoffMs * 1.6));
        state.sseReconnectTimer = setTimeout(connectSSE, delay);
      } else {
        el.sseText.textContent = "Reconnecting";
      }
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

  const SOURCE_MODE_OPTIONS = [
    { value: "macos_wifi", label: "macOS CoreWLAN / AirPort Scanner", group: "apple" },
    { value: "linux_iw", label: "Linux iw / nmcli Scanner", group: "linux" },
    { value: "linux_proc", label: "Linux /proc/net/wireless", group: "linux" },
    { value: "udp_csi", label: "UDP CSI / Multi-Node Ingest", group: "udp" },
    { value: "simulator", label: "Live RF Simulator (Movement Demo)", group: "common" },
  ];

  function detectBrowserOS() {
    const uaDataPlatform = (navigator.userAgentData && navigator.userAgentData.platform) || "";
    const platform = navigator.platform || "";
    const ua = navigator.userAgent || "";
    const combined = `${uaDataPlatform} ${platform} ${ua}`.toLowerCase();

    if (/(iphone|ipad|ipod|\bios\b|macintosh|mac os x|macos|macintel|macarm|macppc)/i.test(combined)) {
      return "apple";
    }
    if (/(linux|x11)/i.test(combined) && !/(android|cros|freebsd|openbsd|netbsd)/i.test(combined)) {
      return "linux";
    }
    return "other";
  }

  function resolveEffectiveOS(serverOs) {
    // Prioritize the WaveMap server host OS so SSH-tunneling from macOS/iOS to Ubuntu (or vice versa)
    // shows the actual capture drivers available on the host running WaveMap.
    const srv = String(serverOs || "").toLowerCase();
    if (srv === "macos" || srv === "darwin" || srv === "ios") {
      return "apple";
    }
    if (srv === "linux") {
      return "linux";
    }
    const browserOs = detectBrowserOS();
    if (browserOs === "apple" || browserOs === "linux") {
      return browserOs;
    }
    return "other";
  }

  function applySourceModeOptions(preferredMode, serverOs) {
    if (!el.sourceMode) return;
    const osKind = resolveEffectiveOS(serverOs);
    const allowed = SOURCE_MODE_OPTIONS.filter((opt) => {
      if (opt.value === "udp_csi") return UDP_CSI_UI_ENABLED;
      if (preferredMode && opt.value === preferredMode) return true;
      if (opt.group === "common") return true;
      if (osKind === "apple") return opt.group === "apple";
      if (osKind === "linux") return opt.group === "linux";
      return true;
    });

    const currentVal = preferredMode || el.sourceMode.value;
    const existingVals = Array.from(el.sourceMode.options).map((o) => o.value);
    const nextVals = allowed.map((o) => o.value);
    const sameList =
      existingVals.length === nextVals.length &&
      existingVals.every((v, idx) => v === nextVals[idx]);

    if (!sameList) {
      el.sourceMode.textContent = "";
      allowed.forEach((opt) => {
        const node = document.createElement("option");
        node.value = opt.value;
        node.textContent = opt.label;
        el.sourceMode.appendChild(node);
      });
    }

    if (currentVal && nextVals.includes(currentVal)) {
      el.sourceMode.value = currentVal;
    } else if (nextVals.length > 0 && !nextVals.includes(el.sourceMode.value)) {
      el.sourceMode.value = nextVals[0];
    }
  }

  function applyUdpCsiUiState() {
    applySourceModeOptions(null, state.telemetry?.capture?.os);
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

  // ---------- Wall Inference Modes (Edge Default | Browser 3B WebGPU | Local Server) ----------
  function wallModeDescription(mode) {
    if (mode === "browser_llm") {
      return "Hybrid mode: deterministic 4-8 Hz tracking + in-browser 3B WebGPU LLM cleanup with walked-space guardrails.";
    }
    if (mode === "local_llm") {
      return "Hybrid mode: deterministic 4-8 Hz tracking + local loopback LLM server (LM Studio or Ollama on 127.0.0.1).";
    }
    return "Deterministic movement boundary and RF attenuation edge detection. Zero extra RAM or network.";
  }

  function syncWallInferenceUI(cfg) {
    if (!cfg) return;
    const prevAuto = state.wallInference.auto_refine_sec;
    const prevMode = state.wallInference.mode;
    state.wallInference = { ...state.wallInference, ...cfg };
    const mode = state.wallInference.mode || "edge";

    if (el.wallModeBadge) {
      el.wallModeBadge.textContent =
        mode === "browser_llm" ? "BROWSER 3B" : mode === "local_llm" ? "LOCAL LLM" : "EDGE";
      el.wallModeBadge.className = `tag mono${mode === "edge" ? "" : " tag-cyan"}`;
    }
    if (el.wallModeGroup) {
      el.wallModeGroup.querySelectorAll("button[data-wall-mode]").forEach((btn) => {
        const active = btn.dataset.wallMode === mode;
        btn.classList.toggle("active", active);
        btn.setAttribute("aria-checked", String(active));
      });
    }
    if (el.wallModeDesc) {
      el.wallModeDesc.textContent = wallModeDescription(mode);
    }
    if (el.wallBrowserControls) {
      el.wallBrowserControls.classList.toggle("hidden", mode !== "browser_llm");
    }
    if (el.wallLocalControls) {
      el.wallLocalControls.classList.toggle("hidden", mode !== "local_llm");
    }
    if (el.browserLlmModel && document.activeElement !== el.browserLlmModel && state.wallInference.browser_model) {
      const optExists = Array.from(el.browserLlmModel.options).some(
        (o) => o.value === state.wallInference.browser_model
      );
      if (optExists) el.browserLlmModel.value = state.wallInference.browser_model;
    }
    if (el.localLlmEndpoint && document.activeElement !== el.localLlmEndpoint && state.wallInference.local_endpoint) {
      el.localLlmEndpoint.value = state.wallInference.local_endpoint;
    }
    if (el.localLlmModel && document.activeElement !== el.localLlmModel) {
      el.localLlmModel.value = state.wallInference.local_model || "";
    }
    const autoSec = Math.max(0, Math.round(Number(state.wallInference.auto_refine_sec) || 0));
    const autoVal = String(autoSec);
    const syncAutoSelect = (sel) => {
      if (!sel || document.activeElement === sel) return;
      if (autoSec > 0 && !Array.from(sel.options).some((o) => o.value === autoVal)) {
        const opt = document.createElement("option");
        opt.value = autoVal;
        opt.textContent = `Every ${autoSec}s`;
        sel.appendChild(opt);
      }
      sel.value = autoVal;
    };
    syncAutoSelect(el.browserAutoRefine);
    syncAutoSelect(el.localAutoRefine);

    if (!state.llmBusy && state.wallInference.status_message) {
      const hasWalls = Number(state.wallInference.llm_wall_count) > 0;
      if (mode === "browser_llm" && el.browserLlmStatus) {
        el.browserLlmStatus.textContent = state.wallInference.status_message;
        el.browserLlmStatus.className = hasWalls ? "status-banner healthy" : "status-banner";
      } else if (mode === "local_llm" && el.localLlmStatus) {
        el.localLlmStatus.textContent = state.wallInference.status_message;
        el.localLlmStatus.className = hasWalls ? "status-banner healthy" : "status-banner";
      }
    }

    if (prevMode !== mode || prevAuto !== state.wallInference.auto_refine_sec) {
      if (prevMode !== mode) {
        state.browserLlmUnloaded = false;
        if (mode !== "browser_llm" && state.llmWorker) {
          terminateLLMWorker(true);
        }
      }
      scheduleAutoWallRefine();
    }
  }

  function scheduleAutoWallRefine() {
    if (state.autoRefineTimer) {
      clearInterval(state.autoRefineTimer);
      state.autoRefineTimer = null;
    }
    const sec = Number(state.wallInference.auto_refine_sec || 0);
    const mode = state.wallInference.mode || "edge";
    if (sec < 15 || mode === "edge") return;
    if (mode === "browser_llm" && state.browserLlmUnloaded) return;
    state.autoRefineTimer = setInterval(() => {
      if (state.llmBusy || document.hidden) return;
      if (state.wallInference.mode === "browser_llm") {
        if (state.browserLlmUnloaded) return;
        runBrowserLLMRefine(true);
      } else if (state.wallInference.mode === "local_llm") {
        runLocalLLMRefine(true);
      }
    }, sec * 1000);
  }

  function terminateLLMWorker(graceful) {
    if (typeof state.llmAbort === "function") {
      const abortFn = state.llmAbort;
      state.llmAbort = null;
      abortFn(new Error("Browser LLM worker unloaded."));
    }
    const worker = state.llmWorker;
    state.llmWorker = null;
    if (!worker) return;
    if (graceful) {
      let finished = false;
      const onUnload = (ev) => {
        if (ev?.data?.type === "unloaded") {
          clearTimeout(killTimer);
          forceKill();
        }
      };
      const forceKill = () => {
        if (finished) return;
        finished = true;
        try {
          worker.removeEventListener("message", onUnload);
        } catch (_) {}
        try {
          worker.terminate();
        } catch (_) {}
      };
      const killTimer = setTimeout(forceKill, 350);
      worker.addEventListener("message", onUnload);
      try {
        worker.postMessage({ type: "unload" });
      } catch (_) {
        clearTimeout(killTimer);
        forceKill();
      }
    } else {
      try {
        worker.terminate();
      } catch (_) {}
    }
  }

  function ensureLLMWorker() {
    if (state.llmWorker) {
      return state.llmWorker;
    }
    const worker = new Worker(`/llm-worker.js?t=${Date.now()}`, {
      type: "module",
    });
    state.llmWorker = worker;
    return worker;
  }

  async function probeBrowserWebGPU() {
    if (el.browserGpuBadge) {
      if (typeof navigator === "undefined" || !navigator.gpu) {
        el.browserGpuBadge.textContent = "unavailable";
        el.browserGpuBadge.className = "tag mono";
      } else {
        try {
          const adapter = await navigator.gpu.requestAdapter();
          if (!adapter) {
            el.browserGpuBadge.textContent = "no adapter";
            el.browserGpuBadge.className = "tag mono";
          } else if (adapter.features && !adapter.features.has("shader-f16")) {
            el.browserGpuBadge.textContent = "no shader-f16";
            el.browserGpuBadge.className = "tag mono";
          } else {
            el.browserGpuBadge.textContent = "WebGPU ready";
            el.browserGpuBadge.className = "tag tag-cyan mono";
          }
        } catch (_) {
          el.browserGpuBadge.textContent = "probe error";
          el.browserGpuBadge.className = "tag mono";
        }
      }
    }
  }

  async function saveWallInferenceConfig(patch) {
    state.wallConfigLockUntil = Date.now() + 1500;
    try {
      const updated = await api("POST", "/api/walls/config", patch);
      syncWallInferenceUI(updated);
      if (updated.mode !== "browser_llm") {
        terminateLLMWorker(true);
      } else {
        probeBrowserWebGPU();
      }
      return updated;
    } catch (err) {
      showToast(`Wall settings error: ${err.message}`);
      throw err;
    }
  }

  async function runBrowserLLMRefine(silent) {
    if (state.llmBusy) return;
    if (!silent) {
      state.browserLlmUnloaded = false;
      scheduleAutoWallRefine();
    }
    state.llmBusy = true;
    if (el.btnBrowserRefine) el.btnBrowserRefine.disabled = true;
    if (el.browserLlmProgressWrap) el.browserLlmProgressWrap.classList.remove("hidden");
    if (el.browserLlmProgressBar) el.browserLlmProgressBar.style.width = "8%";
    if (el.browserLlmStatus) {
      el.browserLlmStatus.textContent = "Fetching room occupancy snapshot...";
      el.browserLlmStatus.className = "status-banner";
    }

    try {
      const modelId = el.browserLlmModel?.value || state.wallInference.browser_model;
      await saveWallInferenceConfig({
        mode: "browser_llm",
        browser_model: modelId,
      });
      if (state.browserLlmUnloaded || state.wallInference.mode !== "browser_llm") {
        return;
      }

      const ctxResp = await api("GET", "/api/walls/context");
      if (state.browserLlmUnloaded || state.wallInference.mode !== "browser_llm") {
        return;
      }
      const ctx = ctxResp.context || {};
      const worker = ensureLLMWorker();

      const workerResult = await new Promise((resolve, reject) => {
        let timer = null;
        let hardTimer = null;
        const resetTimeout = () => {
          if (timer) clearTimeout(timer);
          timer = setTimeout(() => {
            cleanup();
            terminateLLMWorker(false);
            reject(new Error("Browser LLM worker timed out after 180s of inactivity"));
          }, 180000);
        };
        const onMessage = (ev) => {
          const msg = ev.data || {};
          if (msg.type === "progress") {
            resetTimeout();
            const pct = Math.max(5, Math.min(98, Math.round((msg.progress || 0) * 100)));
            if (el.browserLlmProgressBar) el.browserLlmProgressBar.style.width = `${pct}%`;
            if (el.browserLlmStatus) el.browserLlmStatus.textContent = msg.text || "Loading 3B model...";
          } else if (msg.type === "refined") {
            cleanup();
            resolve(msg);
          } else if (msg.type === "error") {
            cleanup();
            reject(new Error(msg.error || "Browser LLM error"));
          }
        };
        const onError = (err) => {
          cleanup();
          terminateLLMWorker(false);
          reject(new Error(err?.message || "Browser LLM worker failed"));
        };
        const cleanup = () => {
          if (timer) {
            clearTimeout(timer);
            timer = null;
          }
          if (hardTimer) {
            clearTimeout(hardTimer);
            hardTimer = null;
          }
          if (state.llmAbort === onAbort) {
            state.llmAbort = null;
          }
          worker.removeEventListener("message", onMessage);
          worker.removeEventListener("error", onError);
        };
        const onAbort = (err) => {
          cleanup();
          reject(err);
        };
        state.llmAbort = onAbort;
        hardTimer = setTimeout(() => {
          cleanup();
          terminateLLMWorker(false);
          reject(new Error("Browser LLM worker exceeded 600s total timeout"));
        }, 600000);
        resetTimeout();
        worker.addEventListener("message", onMessage);
        worker.addEventListener("error", onError);
        worker.postMessage({
          type: "refine",
          modelId,
          systemPrompt: ctx.system_prompt || "",
          userPrompt: ctx.user_prompt || "",
        });
      });

      if (state.browserLlmUnloaded || state.wallInference.mode !== "browser_llm") {
        return;
      }

      if (el.browserLlmProgressBar) el.browserLlmProgressBar.style.width = "100%";
      const applied = await api("POST", "/api/walls/refined", {
        source: "browser_llm",
        model: workerResult.modelId || modelId,
        walls: workerResult.walls || [],
      });
      if (applied.status) syncWallInferenceUI(applied.status);
      const summary = `Browser 3B applied ${applied.accepted} wall(s) (${applied.rejected} filtered) in ${((workerResult.elapsedMs || 0) / 1000).toFixed(1)}s.`;
      if (el.browserLlmStatus) {
        el.browserLlmStatus.textContent = summary;
        el.browserLlmStatus.className =
          applied.accepted === 0 && applied.rejected > 0
            ? "status-banner"
            : "status-banner healthy";
      }
      if (!silent) showToast(summary);
    } catch (err) {
      if (el.browserLlmStatus) {
        el.browserLlmStatus.textContent = err.message;
        el.browserLlmStatus.className = "status-banner unhealthy";
      }
      if (!silent) showToast(`Browser 3B failed: ${err.message}`);
    } finally {
      state.llmBusy = false;
      if (el.btnBrowserRefine) el.btnBrowserRefine.disabled = false;
      setTimeout(() => {
        if (!state.llmBusy && el.browserLlmProgressWrap) {
          el.browserLlmProgressWrap.classList.add("hidden");
        }
      }, 900);
    }
  }

  async function testLocalLLMServer() {
    const endpoint = (el.localLlmEndpoint?.value || "").trim() || "http://127.0.0.1:1234";
    if (el.localLlmStatus) {
      el.localLlmStatus.textContent = `Probing ${endpoint}/v1/models...`;
      el.localLlmStatus.className = "status-banner";
    }
    try {
      await saveWallInferenceConfig({
        mode: "local_llm",
        local_endpoint: endpoint,
        local_model: (el.localLlmModel?.value || "").trim(),
      });
      const res = await api("POST", "/api/walls/llm/test", { local_endpoint: endpoint });
      const models = Array.isArray(res.models) ? res.models : [];
      if (el.localLlmModelList) {
        el.localLlmModelList.textContent = "";
        for (const m of models) {
          const opt = document.createElement("option");
          opt.value = String(m || "").slice(0, 128);
          el.localLlmModelList.appendChild(opt);
        }
      }
      const msg =
        models.length > 0
          ? `Connected to ${res.endpoint}: ${models.length} model(s) (${models[0]})`
          : `Connected to ${res.endpoint} (no models reported yet)`;
      if (el.localLlmStatus) {
        el.localLlmStatus.textContent = msg;
        el.localLlmStatus.className = "status-banner healthy";
      }
      showToast("Local LLM server connected");
    } catch (err) {
      if (el.localLlmStatus) {
        el.localLlmStatus.textContent = err.message;
        el.localLlmStatus.className = "status-banner unhealthy";
      }
      showToast(`Local server error: ${err.message}`);
    }
  }

  async function runLocalLLMRefine(silent) {
    if (state.llmBusy) return;
    const endpoint = (el.localLlmEndpoint?.value || "").trim() || "http://127.0.0.1:1234";
    const modelName = (el.localLlmModel?.value || "").trim();
    state.llmBusy = true;
    if (el.btnLocalRefine) el.btnLocalRefine.disabled = true;
    if (el.localLlmStatus) {
      el.localLlmStatus.textContent = `Refining walls via ${endpoint}...`;
      el.localLlmStatus.className = "status-banner";
    }
    try {
      await saveWallInferenceConfig({
        mode: "local_llm",
        local_endpoint: endpoint,
        local_model: modelName,
      });
      const res = await api("POST", "/api/walls/llm/refine", {
        local_endpoint: endpoint,
        local_model: modelName,
      });
      if (res.status) syncWallInferenceUI(res.status);
      const summary = `Local LLM (${res.model || "auto"}): applied ${res.accepted} wall(s) (${res.rejected} filtered).`;
      if (el.localLlmStatus) {
        el.localLlmStatus.textContent = summary;
        el.localLlmStatus.className =
          res.accepted === 0 && res.rejected > 0
            ? "status-banner"
            : "status-banner healthy";
      }
      if (!silent) showToast(summary);
    } catch (err) {
      if (el.localLlmStatus) {
        el.localLlmStatus.textContent = err.message;
        el.localLlmStatus.className = "status-banner unhealthy";
      }
      if (!silent) showToast(`Local LLM refine failed: ${err.message}`);
    } finally {
      state.llmBusy = false;
      if (el.btnLocalRefine) el.btnLocalRefine.disabled = false;
    }
  }

  if (el.wallModeGroup) {
    el.wallModeGroup.addEventListener("click", async (e) => {
      const btn = e.target.closest("button[data-wall-mode]");
      if (!btn) return;
      const mode = btn.dataset.wallMode;
      try {
        await saveWallInferenceConfig({ mode });
        const label =
          mode === "browser_llm"
            ? "Browser 3B LLM"
            : mode === "local_llm"
              ? "Local LLM Server"
              : "Edge Detection (No LLM)";
        showToast(`Wall inference: ${label}`);
      } catch (_) {
        // Error toast already displayed.
      }
    });
  }

  if (el.browserLlmModel) {
    el.browserLlmModel.addEventListener("change", () => {
      saveWallInferenceConfig({ browser_model: el.browserLlmModel.value }).catch(() => {});
    });
  }
  if (el.browserAutoRefine) {
    el.browserAutoRefine.addEventListener("change", () => {
      saveWallInferenceConfig({ auto_refine_sec: parseInt(el.browserAutoRefine.value, 10) || 0 }).catch(() => {});
    });
  }
  if (el.localAutoRefine) {
    el.localAutoRefine.addEventListener("change", () => {
      saveWallInferenceConfig({ auto_refine_sec: parseInt(el.localAutoRefine.value, 10) || 0 }).catch(() => {});
    });
  }
  if (el.btnBrowserRefine) {
    el.btnBrowserRefine.addEventListener("click", () => runBrowserLLMRefine(false));
  }
  if (el.btnBrowserUnload) {
    el.btnBrowserUnload.addEventListener("click", async () => {
      state.browserLlmUnloaded = true;
      if (state.autoRefineTimer) {
        clearInterval(state.autoRefineTimer);
        state.autoRefineTimer = null;
      }
      terminateLLMWorker(true);
      try {
        const st = await api("POST", "/api/walls/clear", {});
        syncWallInferenceUI(st);
      } catch (_) {
        // Ignore clear errors.
      }
      if (el.browserLlmStatus) {
        el.browserLlmStatus.textContent = "Browser LLM unloaded. Auto-refine paused until next Load & Refine.";
        el.browserLlmStatus.className = "status-banner";
      }
      showToast("Browser 3B model unloaded");
    });
  }
  if (el.wallLocalControls) {
    el.wallLocalControls.addEventListener("click", (e) => {
      const btn = e.target.closest("button[data-local-preset]");
      if (!btn) return;
      if (el.localLlmEndpoint) {
        el.localLlmEndpoint.value = btn.dataset.localPreset;
      }
      saveWallInferenceConfig({
        mode: "local_llm",
        local_endpoint: btn.dataset.localPreset,
      }).catch(() => {});
    });
  }
  if (el.btnLocalTest) {
    el.btnLocalTest.addEventListener("click", () => testLocalLLMServer());
  }
  if (el.btnLocalRefine) {
    el.btnLocalRefine.addEventListener("click", () => runLocalLLMRefine(false));
  }
  if (el.localLlmEndpoint) {
    el.localLlmEndpoint.addEventListener("change", () => {
      saveWallInferenceConfig({ local_endpoint: el.localLlmEndpoint.value }).catch(() => {});
    });
  }
  if (el.localLlmModel) {
    el.localLlmModel.addEventListener("change", () => {
      saveWallInferenceConfig({ local_model: el.localLlmModel.value }).catch(() => {});
    });
  }

  async function init() {
    applyUdpCsiUiState();
    syncLayerButtons();
    syncLegendMode();
    syncMeshToggleUI();
    try {
      const data = await api("GET", "/api/state");
      state.floorplan = data.floorplan;
      state.telemetry = data.telemetry;

      const initMode =
        state.telemetry?.capture?.mode && (UDP_CSI_UI_ENABLED || state.telemetry.capture.mode !== "udp_csi")
          ? state.telemetry.capture.mode
          : null;
      state.lastServerOs = state.telemetry?.capture?.os || "";
      state.pan2d = getYouPanOffset();
      applySourceModeOptions(initMode, state.telemetry?.capture?.os);
      if (state.floorplan?.calibration) {
        el.sliderThreshold.value = state.floorplan.calibration.motion_threshold;
        el.valThreshold.textContent = state.floorplan.calibration.motion_threshold.toFixed(2);
        el.sliderPathloss.value = state.floorplan.calibration.path_loss_exponent;
        el.valPathloss.textContent = state.floorplan.calibration.path_loss_exponent.toFixed(2);
        syncTrailRetentionUI(state.floorplan.calibration.trail_retention_min || DEFAULT_TRAIL_MIN);
      } else {
        syncTrailRetentionUI(DEFAULT_TRAIL_MIN);
      }
      if (state.telemetry?.wall_inference) {
        syncWallInferenceUI(state.telemetry.wall_inference);
      } else if (state.floorplan?.calibration?.wall_inference) {
        syncWallInferenceUI(state.floorplan.calibration.wall_inference);
      }
      if (state.wallInference.mode === "browser_llm") {
        probeBrowserWebGPU();
      }

      updateDashboardDOM();
      render3DScene();
      renderWaveform();
      renderCSISpectrum();
      connectSSE();
    } catch (err) {
      showToast(`Init failed (${err.message}); retrying...`);
      if (state.initRetryTimer) clearTimeout(state.initRetryTimer);
      state.initRetryTimer = setTimeout(init, 2500);
    }
  }

  window.addEventListener("resize", () => {
    render3DScene();
    renderWaveform();
    renderCSISpectrum();
  });

  init();
})();
