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
import http.client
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
    assert "ROUTER LOCATION (FROM CENTER)" in js, "app.js missing Router Location HUD text"
    assert "drawCenterRedDot2D" in js and "drawCenterRedDot3D" in js, "app.js missing Center red dot renderers"
    assert "swatch-center-dot" in html and ".swatch-center-dot" in css, "missing Center red dot legend swatch"
    assert "TRAIL_TTL_MS" in js, "app.js missing 10m trail constant"
    assert "auto2DFromLayers" in js, "app.js missing auto 2D switch when Above/Below disabled"
    assert "inferred_walls" in js, "app.js missing inferred_walls renderer"
    assert "autoOrbit" in js and "pan2d" in js, "app.js missing 3D auto-orbit or 2D pan/center state"
    assert "detectBrowserOS" in js and "applySourceModeOptions" in js, "app.js missing browser OS source filtering"
    assert "gen-8" in js and "gen-legacy" in js, "app.js missing Wi-Fi 8 / legacy Wi-Fi 1-3 badge classes"
    assert ">PEOPLE<" in html and "People (" in html, "index.html must use People label instead of Targets"
    assert 'data-layer="pose"' in html and 'id="people-list"' in html, "index.html missing DensePose Pose toggle or Tracked People list"
    assert 'data-layer="nodes"' in html, "index.html missing Wi-Fi / Mesh visibility toggle"
    assert "drawDensePoseOverlay2D" in js and "drawDensePoseOverlay3D" in js, "app.js missing DensePose 2D/3D overlays"
    assert "btn-auto-orbit" in html and "btn-center-2d" in html, "index.html missing Auto Orbit or Center button"
    assert "slider-trail-ttl" in html and 'max="60"' in html, "index.html missing custom 1-60m trail slider"
    assert "wall-mode-group" in html and 'data-wall-mode="edge"' in html and 'data-wall-mode="browser_llm"' in html and 'data-wall-mode="local_llm"' in html, (
        "index.html missing 3-mode Wall Inference toggle"
    )
    assert "browser-source-group" not in html, "index.html must not contain removed self-hosted model selector"
    assert html.index('data-cam="top"') < html.index('data-cam="side"') < html.index('data-cam="iso"'), (
        "camera buttons must be ordered 2D -> Side -> 3D Orbit"
    )
    assert ".mesh-hud" in css and ".wifi-gen-badge.gen-8" in css and ".wifi-gen-badge.gen-legacy" in css, (
        "styles.css missing .mesh-hud or Wi-Fi 1-3/8 badge styles"
    )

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
                assert str(tg.get("label", "")).startswith("Person "), (
                    f"expected friendly 'Person N' label, got {tg.get('label')!r}"
                )
                dp = tg.get("densepose")
                assert isinstance(dp, dict), f"expected densepose profile on active person, got {tg}"
                assert str(dp.get("signature_id", "")).startswith("dp-"), f"invalid signature_id: {dp}"
                assert dp.get("mode") == "csi_densepose", f"expected csi_densepose in simulator, got {dp}"
                assert len(dp.get("body_parts", [])) == 6, f"expected 6 body_parts, got {dp}"
                assert len(dp.get("embedding", [])) == 12, f"expected 12-D embedding, got {dp}"
                assert 0.0 <= float(dp.get("reid_confidence", -1)) <= 1.0, f"invalid reid_confidence: {dp}"
                saw_active_trail = True
                break
        if saw_active_trail:
            break
        time.sleep(0.35)
    assert saw_active_trail, "did not observe active target with timestamped trail in simulator"

    req_json("POST", "/api/simulator/control", {"person_count": 0})
    active_after = []
    archived_after = []
    targets_after = []
    calm_deadline = time.time() + 6.0
    while time.time() < calm_deadline:
        st_after = req_json("GET", "/api/state")["telemetry"]
        targets_after = st_after.get("targets", [])
        active_after = [t for t in targets_after if t.get("active", True)]
        archived_after = [t for t in targets_after if t.get("active") is False and len(t.get("trail", [])) >= 2]
        if len(active_after) == 0 and len(archived_after) >= 1:
            break
        time.sleep(0.35)
    assert len(active_after) == 0, f"expected 0 active targets after walkers=0, got {len(active_after)}"
    assert len(archived_after) >= 1, f"expected >=1 archived 10m trail after walkers=0, got {targets_after}"
    orig_archived_ids = {t.get("id") for t in archived_after}
    print(f"  10m trail persistence ok ({len(archived_after)} archived trail(s) retained)")

    # 5b. Resume movement after stop and verify original target identity is kept (not a brand new target)
    req_json("POST", "/api/simulator/control", {"person_count": 1, "auto_walk": True, "speed_scale": 1.6})
    resumed_ids = set()
    resume_deadline = time.time() + 6.0
    while time.time() < resume_deadline:
        st_res = req_json("GET", "/api/state")["telemetry"]
        act = [t for t in st_res.get("targets", []) if t.get("active", True)]
        if act:
            resumed_ids = {t.get("id") for t in act}
            break
        time.sleep(0.3)
    assert resumed_ids and resumed_ids.issubset(orig_archived_ids), (
        f"expected resumed movement to keep original target ID from {orig_archived_ids}, got {resumed_ids}"
    )
    resumed_dp = [
        t.get("densepose", {})
        for t in st_res.get("targets", [])
        if t.get("active", True) and t.get("id") in resumed_ids
    ]
    assert any(int(d.get("reid_matches", 0)) >= 1 for d in resumed_dp), (
        f"expected densepose.reid_matches >= 1 after resume, got {resumed_dp}"
    )
    print(f"  target identity + DensePose Re-ID persistence on resume ok ({sorted(resumed_ids)})")

    # 5c. Custom visible dotted trails timeframe (default 10m, configurable up to 60m)
    st_trail_def = req_json("GET", "/api/state")
    assert st_trail_def["telemetry"].get("trail_retention_min") == 10, (
        f"expected default trail_retention_min=10, got {st_trail_def['telemetry'].get('trail_retention_min')}"
    )
    req_json("POST", "/api/source", {"trail_retention_min": 45})
    st_trail_45 = req_json("GET", "/api/state")
    assert st_trail_45["telemetry"].get("trail_retention_min") == 45
    assert st_trail_45["floorplan"]["calibration"].get("trail_retention_min") == 45
    req_json("POST", "/api/source", {"trail_retention_min": 10})
    print("  custom trail timeframe (10m default, up to 60m) ok")

    # 6. Survey fingerprint round-trip
    fp_res = req_json("POST", "/api/fingerprints", {"x": 3.0, "y": 4.0, "label": "SmokePt"})
    assert fp_res.get("fingerprint", {}).get("label") == "SmokePt"
    req_json("DELETE", "/api/fingerprints")
    print("  fingerprints api ok")

    # 7. Security & vulnerability checks (headers, DNS rebinding, CSRF, cross-site reads, body cap, JSON depth, interface traversal)
    with urllib.request.urlopen(base_url + "/", timeout=5.0) as sec_resp:
        hdrs = {k.lower(): v for k, v in sec_resp.headers.items()}
        assert "script-src 'self'" in hdrs.get("content-security-policy", ""), f"missing CSP: {hdrs}"
        assert hdrs.get("x-content-type-options", "").lower() == "nosniff", f"missing nosniff: {hdrs}"
        assert hdrs.get("x-frame-options", "").upper() == "DENY", f"missing X-Frame-Options: {hdrs}"
        assert hdrs.get("referrer-policy", "").lower() == "no-referrer", f"missing Referrer-Policy: {hdrs}"
        assert hdrs.get("cross-origin-resource-policy", "").lower() == "same-origin", f"missing CORP: {hdrs}"
        assert hdrs.get("cross-origin-opener-policy", "").lower() == "same-origin", f"missing COOP: {hdrs}"

    def expect_status(method, path, raw_body, extra_headers, expected_code):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5.0)
        try:
            hdrs = dict(extra_headers)
            if raw_body:
                hdrs["Content-Length"] = str(len(raw_body))
            try:
                conn.request(method, path, body=raw_body if raw_body else None, headers=hdrs)
            except (BrokenPipeError, ConnectionResetError):
                pass
            resp = conn.getresponse()
            resp.read()
            got = resp.status
        finally:
            conn.close()
        assert got == expected_code, f"{method} {path} expected HTTP {expected_code}, got {got}"

    expect_status("GET", "/api/state", b"", {"Host": f"attacker.example:{port}"}, 403)
    expect_status("GET", "/api/stream", b"", {"Host": f"attacker.example:{port}"}, 403)
    expect_status("GET", "/api/health", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("HEAD", "/api/state", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("GET", "/api/state", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("GET", "/api/stream", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("GET", "/api/walls/config", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("GET", "/api/walls/context", b"", {"Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("GET", "/api/state", b"", {"Sec-Fetch-Site": ""}, 403)
    expect_status("GET", "/api/state", b"", {"Host": f"[127.0.0.1]:{port}"}, 403)
    expect_status("POST", "/api/source", b'{"mode":"simulator"}', {"Content-Type": "application/json", "Origin": "https://evil.example"}, 403)
    expect_status("POST", "/api/source", b'{"mode":"simulator"}', {"Content-Type": "application/json", "Sec-Fetch-Site": "cross-site"}, 403)
    expect_status("POST", "/api/source", b'{"mode":"linux_iw","interface":"../etc/passwd"}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/source", b'{"trail_retention_min":61}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/source", b'{"trail_retention_min":0}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/ingest", ("[" * 120 + "]" * 120).encode("utf-8"), {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/ingest", b'{"a":"' + (b"x" * (1024 * 1024 + 1024)) + b'"}', {"Content-Type": "application/json"}, 413)
    expect_status("POST", "/api/ingest", b'{"source_node":"n1","samples":[{"bssid":"aa:bb:cc:11:22:01"}]}', {"Content-Type": "application/json"}, 400)
    # Non-ASCII 17-byte BSSID (byte 8 mid-UTF-8 char) + extreme CSI amplitude must never crash or produce NaN.
    expect_status("POST", "/api/ingest", '{"source_node":"n1","bssid":"aa:bb:x\u00e9xxxxxxxx","rssi":-55.0,"csi":[1e300,25.0]}'.encode("utf-8"), {"Content-Type": "application/json"}, 202)
    expect_status("PUT", "/api/floorplan", b'"not-an-object"', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/source", b'{"mode":"simulator"}{"evil":1}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/calibration/baseline", b'{bad json', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/recordings/start", b'{bad json', {"Content-Type": "application/json"}, 400)

    # Raw socket check: duplicate Transfer-Encoding must be rejected (400 in Rust, 501 in Go net/http).
    with socket.create_connection(("127.0.0.1", port), timeout=5.0) as raw_sock:
        raw_sock.sendall(
            f"POST /api/source HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n".encode("ascii")
        )
        raw_head = raw_sock.recv(1024).decode("ascii", errors="replace")
        status_line = raw_head.splitlines()[0] if raw_head else ""
        assert (" 400 " in status_line or " 501 " in status_line), (
            f"expected HTTP 400 or 501 on duplicate Transfer-Encoding, got {raw_head!r}"
        )

    # 7b. Wall inference mode default, worker 403 gating, tightened worker CSP, SSRF + own-port loop guard, mode gates, model allowlist, and guardrails
    wcfg = req_json("GET", "/api/walls/config")
    assert wcfg.get("mode") == "edge", f"expected default wall inference mode=edge, got {wcfg}"
    expect_status("GET", "/llm-worker.js", b"", {}, 403)
    expect_status("POST", "/api/walls/refined", b'{"source":"browser_llm","walls":[]}', {"Content-Type": "application/json"}, 409)
    expect_status("POST", "/api/walls/llm/test", b'{"local_endpoint":"http://127.0.0.1:1234"}', {"Content-Type": "application/json"}, 409)
    expect_status("POST", "/api/walls/llm/test", f'{{"local_endpoint":"http://127.0.0.1:{port}"}}'.encode("ascii"), {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/config", b'{"mode":"local_llm","local_endpoint":"http://169.254.169.254:80"}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/config", b'{"mode":"local_llm","local_endpoint":"http://127.0.0.1:8080/api/floorplan"}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/config", b'{"mode":"browser_llm","browser_model":"evil-untrusted-model"}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/llm/test", b'{"local_endpoint":"http://evil.example:1234"}', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/llm/test", b'{bad json', {"Content-Type": "application/json"}, 400)
    expect_status("POST", "/api/walls/llm/refine", b'{bad json', {"Content-Type": "application/json"}, 400)
    req_json("POST", "/api/walls/config", {"mode": "browser_llm"})
    with urllib.request.urlopen(base_url + "/llm-worker.js", timeout=5.0) as wresp2:
        whdrs2 = {k.lower(): v for k, v in wresp2.headers.items()}
        wcsp = whdrs2.get("content-security-policy", "")
        assert "default-src 'none'" in wcsp, f"browser_llm worker CSP must set default-src 'none': {whdrs2}"
        assert "https://cdn.jsdelivr.net/npm/" in wcsp and "huggingface.co" in wcsp and "https://hf.co" in wcsp and "data:" in wcsp, (
            f"browser_llm missing scoped worker CSP directives: {whdrs2}"
        )
        assert "esm.run" not in wcsp and "'self'" not in wcsp, f"browser_llm worker CSP must omit esm.run and 'self': {whdrs2}"
        assert "frame-ancestors 'none'" in wcsp, f"browser_llm worker CSP must set frame-ancestors 'none': {whdrs2}"
        assert whdrs2.get("x-frame-options", "").upper() == "DENY", f"worker missing X-Frame-Options DENY: {whdrs2}"
        assert "camera=()" in whdrs2.get("permissions-policy", ""), f"worker missing Permissions-Policy: {whdrs2}"
    with urllib.request.urlopen(base_url + "/", timeout=5.0) as main_resp:
        mh = {k.lower(): v for k, v in main_resp.headers.items()}
        assert "huggingface" not in mh.get("content-security-policy", ""), f"main page CSP must stay strict: {mh}"
    ref_ok = req_json("POST", "/api/walls/refined", {
        "source": "browser_llm",
        "model": "Qwen2.5-3B-Instruct-q4f16_1-MLC",
        "walls": [{"x1": 1.0, "y1": 0.6, "x2": 5.0, "y2": 0.6, "kind": "boundary", "material": "drywall", "confidence": 0.85}],
    })
    assert ref_ok.get("accepted") == 1, f"expected 1 accepted wall, got {ref_ok}"
    req_json("POST", "/api/walls/config", {"mode": "edge"})

    assert req_json("GET", "/api/health").get("status") == "ok", "server unhealthy after security probes"
    print("  security & vuln checks ok")

finally:
    proc.terminate()
    try:
        proc.wait(timeout=4)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=2)
    shutil.rmtree(data_dir, ignore_errors=True)
PY
