#!/usr/bin/env bash
set -euo pipefail

# Live API, SSE, Router-only Mesh OFF, and 10-minute target trail smoke test.
# Launches the compiled binary on an ephemeral loopback port in simulator mode.

BIN_PATH="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/dist/wavemap}"
if [[ ! -x "$BIN_PATH" ]]; then
  echo "Smoke test error: executable binary not found at $BIN_PATH" >&2
  exit 1
fi

if ! command -v python3 >/dev/null 2>&1; then
  echo "Smoke test error: python3 is required for HTTP/SSE assertions" >&2
  exit 1
fi

python3 - "$BIN_PATH" <<'PY'
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

bin_path = sys.argv[1]

# Pick an available ephemeral loopback port.
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]

base_url = f"http://127.0.0.1:{port}"
data_dir = tempfile.mkdtemp(prefix="wavemap-smoke-")
proc = subprocess.Popen(
    [bin_path, "--listen", f"127.0.0.1:{port}", "--data-dir", data_dir, "--mode", "simulator"],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

def req_json(method, path, payload=None, timeout=5.0):
    data = None
    headers = {}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(base_url + path, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        assert resp.status == 200, f"{method} {path} returned HTTP {resp.status}"
        return json.loads(resp.read().decode("utf-8"))

def req_text(path, timeout=5.0):
    with urllib.request.urlopen(base_url + path, timeout=timeout) as resp:
        assert resp.status == 200, f"GET {path} returned HTTP {resp.status}"
        return resp.read().decode("utf-8", errors="replace")

try:
    # 1. Wait for /api/health
    health = None
    last_err = None
    deadline = time.time() + 8.0
    while time.time() < deadline:
        if proc.poll() is not None:
            out, err = proc.communicate(timeout=1)
            raise RuntimeError(f"server exited early ({proc.returncode}): {out} {err}")
        try:
            health = req_json("GET", "/api/health", timeout=1.5)
            break
        except Exception as exc:
            last_err = exc
            time.sleep(0.15)
    assert health and health.get("status") == "ok", f"unhealthy server: {health} (last_err={last_err})"
    print(f"  health ok: backend={health.get('backend')} os={health.get('os')}")

    # 2. Static assets check
    html = req_text("/")
    js = req_text("/app.js")
    css = req_text("/styles.css")
    assert "WaveMap" in html, "index.html missing WaveMap title"
    assert "preset-select" not in html, "index.html should not contain removed room preset selector"
    assert "btn-export-fp" not in html, "index.html should not contain removed export button"
    assert "input-import-fp" not in html, "index.html should not contain removed import input"
    assert "btn-clear-survey" not in html, "index.html should not contain removed survey clear button"
    assert "ROUTER LOCATION (FROM YOU)" in js, "app.js missing Router Location HUD text"
    assert "TRAIL_TTL_MS" in js, "app.js missing 10m trail constant"
    assert "auto2DFromLayers" in js, "app.js missing auto 2D switch when Above/Below disabled"
    assert "inferred_walls" in js, "app.js missing inferred_walls renderer"
    assert ".mesh-hud" in css, "styles.css missing .mesh-hud styles"

    # 3. SSE stream check (read first valid data: JSON event)
    with urllib.request.urlopen(base_url + "/api/stream", timeout=5.0) as sse_resp:
        assert sse_resp.status == 200
        saw_frame = False
        for _ in range(25):
            line = sse_resp.readline().decode("utf-8", errors="replace").strip()
            if line.startswith("data: "):
                evt = json.loads(line[6:])
                assert "capture" in evt and "mesh_nodes" in evt
                saw_frame = True
                break
        assert saw_frame, "did not receive JSON telemetry frame on /api/stream"
    print("  sse stream ok")

    # 4. Wait for simulator mesh nodes, then verify Mesh OFF keeps primary router only
    time.sleep(0.8)
    st_on = req_json("GET", "/api/state")["telemetry"]
    assert st_on.get("auto_mesh") is True, f"expected auto_mesh=True, got {st_on.get('auto_mesh')}"
    assert len(st_on.get("mesh_nodes", [])) >= 2, "expected multiple mesh nodes with auto_mesh=True"

    req_json("POST", "/api/mesh/config", {"auto_mesh": False})
    st_off = req_json("GET", "/api/state")["telemetry"]
    assert st_off.get("auto_mesh") is False, "expected auto_mesh=False after toggle"
    nodes_off = st_off.get("mesh_nodes", [])
    assert len(nodes_off) == 1 and nodes_off[0].get("is_primary") is True, (
        f"expected exactly 1 primary router when auto_mesh=False, got {nodes_off}"
    )
    req_json("POST", "/api/mesh/config", {"auto_mesh": True})
    print("  mesh auto-off router location ok")

    # 5. Verify target movement + 10-minute trail persistence after walkers drop to 0
    req_json("POST", "/api/simulator/control", {"person_count": 2, "auto_walk": True, "speed_scale": 1.6})
    saw_active_trail = False
    deadline = time.time() + 7.0
    while time.time() < deadline:
        st = req_json("GET", "/api/state")["telemetry"]
        for tg in st.get("targets", []):
            trail = tg.get("trail", [])
            if tg.get("active", True) and len(trail) >= 2 and trail[-1].get("ts", 0) > 0:
                saw_active_trail = True
                break
        if saw_active_trail:
            break
        time.sleep(0.35)
    assert saw_active_trail, "did not observe active target with timestamped trail in simulator"

    req_json("POST", "/api/simulator/control", {"person_count": 0})
    time.sleep(2.4)
    st_after = req_json("GET", "/api/state")["telemetry"]
    targets_after = st_after.get("targets", [])
    active_after = [t for t in targets_after if t.get("active", True)]
    archived_after = [t for t in targets_after if t.get("active") is False and len(t.get("trail", [])) >= 2]
    assert len(active_after) == 0, f"expected 0 active targets after walkers=0, got {len(active_after)}"
    assert len(archived_after) >= 1, f"expected >=1 archived 10m trail after walkers=0, got {targets_after}"
    print(f"  10m trail persistence ok ({len(archived_after)} archived trail(s) retained)")

    # 6. Survey fingerprint round-trip
    fp_res = req_json("POST", "/api/fingerprints", {"x": 3.0, "y": 4.0, "label": "SmokePt"})
    assert fp_res.get("fingerprint", {}).get("label") == "SmokePt"
    req_json("DELETE", "/api/fingerprints")
    print("  fingerprints api ok")

finally:
    proc.terminate()
    try:
        proc.wait(timeout=4)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=2)
    shutil.rmtree(data_dir, ignore_errors=True)
PY
