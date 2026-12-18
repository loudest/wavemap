---
name: verify-wavemap
description: >-
  Use this skill when verifying WaveMap 3D end-to-end via the automated agent
  harness, live HTTP/SSE API smoke tests, and interactive browser UI checks
  covering 3D/2D shapes, static Mesh nodes, Router-only mode, and 10m target trails.
---

# Verify WaveMap 3D

Run deterministic backend, API/SSE, and UI verification before finishing any change.

## Steps

1. Run the complete automated harness (preflight, lint, Rust+Go tests, build, and live API/SSE smoke test):
   ```bash
   ./harness/run.sh all
   ```
   For machine-readable results in an automated agent loop, pass `--json`:
   ```bash
   ./harness/run.sh all --json
   ```
2. Review every section of [eval_rubric.md](../../../harness/eval_rubric.md).
3. When UI files (`internal/server/web/*`) or capture drivers changed, perform live browser verification:
   - Launch `./dist/wavemap --listen 127.0.0.1:8090 --mode auto` (on MacOS, live CoreWLAN scanning on `en0` requires running outside restrictive Mach IPC sandboxes; on Linux, `iw` scanning uses `CAP_NET_ADMIN` / `CAP_NET_RAW`).
   - Open `http://127.0.0.1:8090` at `1440x900` and verify zero console, page, or HTTP errors.
   - Verify `Top 2D` is active by default on initial load with `Above (+Z)` and `Below (-Z)` disabled, `YOU` as a dark red Triangle, Wi-Fi/Mesh as flat Squares, Targets as Circles, and the 2D legend visible; then enable `Above (+Z)` or click `Side Z-Slice` to confirm 3D Pyramid/Cubes/Orbs and 3D legend.
   - Toggle `AUTO: OFF` and verify the single primary Router stays mapped with `ROUTER LOCATION (FROM YOU)` (4 clean rows, zero overlap), `ROUTER:` map tag, and `[ROUTER]` sidebar card.
   - Switch to `simulator`, run 2 walkers for ~4s, then set walkers to `0` and confirm active targets drop to `0` while colored dotted trails persist with `(10m)` markers.
   - Switch back to native Wi-Fi mode and verify zero stale simulator signals remain.

## Validation

- `./harness/run.sh all` exits `0` with all stages marked `PASS`.
- Live browser session reports `0` console errors, `0` page errors, and `0` HTTP 4xx/5xx responses.
