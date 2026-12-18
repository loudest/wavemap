---
name: security-audit-wavemap
description: >-
  Use this skill when auditing WaveMap for security vulnerabilities, reviewing
  HTTP/SSE defenses, checking subprocess or FFI safety, verifying storage
  permissions and symlink protection, or running automated security regression tests.
---

# Security Audit WaveMap

Follow this checklist whenever performing a security review or validating security-sensitive changes across both the Rust and Go backends, web UI, and deployment assets.

## Audit Surface Checklist

1. **HTTP Wire Parsing, Deadlines & Request Smuggling (`rust/src/server.rs`, `internal/server/server.go`, `cmd/wavemap/main.go`)**:
   - Confirm bounded request line (`4 KiB`), header line (`8 KiB`), total headers (`16 KiB` -> `431`), header count (`64`), query parameter count (`64`), chunk count (`4096`), total request read deadline (`15s` -> `408`), and `1 MiB` request body caps (`413 Payload Too Large`).
   - Confirm Rust evaluates Host/Same-Origin guards BEFORE sending `100 Continue` or reading body, reads bodies incrementally in `8 KiB` chunks (no upfront `Content-Length` OOM), rejects non-ASCII header values, rejects `Transfer-Encoding` on `HTTP/1.0`, returns `417` on unknown `Expect`, enforces strict CRLF chunk framing and trailer caps, and sets `set_nonblocking(true)` before saturated `503` writes.
   - Confirm strict origin-form request target (`/` prefix, no control bytes), UTF-8 request body validation, ASCII-digit-only `Content-Length`, exact single `Transfer-Encoding: chunked`, `Content-Length` + `Transfer-Encoding` and duplicate `Transfer-Encoding` smuggling rejection (`400`), trailing JSON token rejection (`400`), strict optional JSON decoding (`400`/`413`) decoded BEFORE acquiring single-flight locks, and duplicate `Host`, `Origin`, and `Sec-Fetch-Site` header rejection.
   - Confirm `128` connection caps (`active_conns` in Rust, `limitListener` in Go), `32` SSE subscriber caps with `5s` rolling write deadlines, per-request deadlines in Go via `http.ResponseController`, single-flight replay load (`429`) + serialized source switches, and `--hz` clamped to `1..=60`.
2. **DNS Rebinding, CSRF & Cross-Site Telemetry Reads**:
   - Confirm loopback listeners (`127.0.0.1`, `localhost`, `[::1]`) reject non-loopback `Host` headers (`403`) on every route including `/api/stream`, explicit non-wildcard bound LAN IPs restrict `Host` to the bound IP or loopback, and non-loopback HTTP/UDP binds log startup warnings.
   - Confirm Same-Origin `Origin` and `Sec-Fetch-Site` checks (failing closed on empty `Sec-Fetch-Site`, rejecting bracketed non-IPv6 literals and malformed `Origin` syntax, and using ASCII-safe prefix matching in Rust) apply to all mutating methods (`POST`, `PUT`, `DELETE`, `PATCH`) AND all `/api/*` `GET`/`HEAD` endpoints (including `/api/health`).
   - Confirm response security headers: strict `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`.
3. **Subprocess, Interface & FFI Safety (`capture.rs`, `macos_wifi.rs`, `internal/capture/`)**:
   - Confirm zero shell invocations (`sh -c`), zero untrusted `$PATH` binary lookups (`iw`/`nmcli` resolved only from full-ancestor-verified, symlink-canonicalized, root-or-euid-owned, non-writable binaries, executing the canonical path), sanitized minimal subprocess env, separated stdout/stderr (`8 MiB` cap), isolated Unix process groups (`setpgid`) killed via `-pgid` on timeout/cancel, and 15-second TTL caching on macOS Wi-Fi interface discovery.
   - Confirm strict Wi-Fi-only interface validation (IFNAMSIZ <= 15, no traversal/flags/Ethernet), `udp_addr` syntax validation, and `500 pkt/s` UDP rate limiting with non-blocking channel delivery.
   - Confirm CoreWLAN Objective-C FFI serializes `sharedWiFiClient` with `COREWLAN_LOCK`, uses RAII drop guards so `objc_autoreleasePoolPop` runs before releasing `bg_client`, uses target-conditional ObjC `BOOL` (`bool` arm64 / `i8` x86_64), uses `respondsToSelector:`, caps `RedactedApMatcher` slots/pairs, validates `noise >= -120.0`, and bounds `NSArray` counts (`<= 64` interfaces, `<= 512` APs).
4. **Input Validation, DoS Caps & Memory Bounds (`json.rs`, `model.rs`, `capture.rs`, `engine.rs`, `mapper.go`)**:
   - Confirm RFC 8259 JSON parser rejects raw `< 0x20` control bytes, enforces strict number grammar and UTF-16 surrogate pairs, enforces depth (`64`) and node (`32_768`) caps, and escapes `<`, `>`, `&`, U+2028, and U+2029 on serialization.
   - Confirm `mac_oui` / `goMacOUI` validates strict 17-byte ASCII hex+colon MACs before slicing (no UTF-8 panic), `parse_nmcli` / `ParseNMCLI` validates ASCII MACs before slicing, CSI amplitudes are capped to `0..=1e6` (no `NaN`/`+Inf` motion poisoning), local signals are protected from untrusted external eviction, mesh coverage raycasting is cached by geometry signature, obstruction ray-march is capped (`<= 64`), simulator frames are capped (`<= 256`), and fingerprints are capped (`<= 64` signals).
   - Confirm `Floorplan` sanitization rejects non-object JSON (`400`), clamps integers as `i64` before `i32` casts, validates hex colors and wall materials, normalizes `Wi-Fi 1..8` allowlist, and caps scan (`512`), MLO (`16`), proc (`64`), calibration (`512`), timestamp (`2048`), and trail (`<= 900` points, `<= 8` archived) state.
5. **Storage & Symlink Safety (`store.rs`, `store.go`)**:
   - Confirm FD-verified `0700` data/recording directories (`O_NOFOLLOW | O_DIRECTORY | O_NONBLOCK`, UID check, `fchmod`), serialized atomic `O_EXCL` `0600` + `fsync` + parent-dir `fsync` floorplan saves (`<= 2 MiB`), `O_EXCL` `0600` unique recording creation, architecture-verified `O_NOFOLLOW | O_NONBLOCK` regular-file opens (preventing FIFO hangs and symlink traversal), bounded JSONL reads (`256 KiB` lines, `<= 50_000` lines), strict recording quotas (`<= 256` files, `<= 512 MiB` total, leading-dot names rejected), and newest-256 symlink-filtered recording listings.
6. **Frontend XSS & Deployment Hygiene (`internal/server/web/app.js`, `llm-worker.js`, `deploy/wavemap.service`, `scripts/install-ubuntu.sh`, `scripts/build.sh`)**:
   - Audit every `innerHTML` sink in `app.js` for `escapeHTML(...)`, allowlisted `snap.motion_state`, `Object.hasOwn(state.layers, key)`, and `Number.isFinite(...)` formatting, and confirm `styles.css` contains zero external `url(...)` / `@import`.
   - Confirm `scripts/install-ubuntu.sh` requires root, NEVER runs `cargo` or `go` build as root, rejects symlinks on binaries/parents/units/`/var/lib/wavemap`, stages ELF-verified files into root-owned `0700` temp dir before `apt-get --no-install-recommends`, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750` WITHOUT file `setcap` bits, and restarts the service.
   - Confirm `deploy/wavemap.service` defaults to `--listen 127.0.0.1:8080`, `AmbientCapabilities=CAP_NET_ADMIN` (no `CAP_NET_RAW`), `NoNewPrivileges=true`, `StateDirectory=wavemap`, `ProtectProc=invisible`, `SystemCallFilter=@system-service`, `LimitCORE=0`, `TasksMax=64`, `MemoryMax=512M`, and `UMask=0077`.
   - Confirm `scripts/build.sh` uses `mktemp` atomic installs, rejects invalid `--backend`, and passes `--locked --offline` / `GOPROXY=off -mod=readonly`.
7. **Wall Inference LLM, Loopback SSRF & Worker CSP (`rust/src/llm.rs`, `internal/server/llm.go`, `server.rs`, `server.go`, `llm-worker.js`)**:
   - Confirm default wall inference mode is `"edge"` (no LLM), `GET /llm-worker.js` returns `403` with strict default CSP unless `mode == "browser_llm"`, and `POST /api/walls/refined` and `/api/walls/llm/*` return `409` when active mode mismatches.
   - Confirm tightened `browser_llm` worker CSP (`default-src 'none'`, no `'self'` in `script-src`/`connect-src`, scoped `cdn.jsdelivr.net/npm/`, `raw.githubusercontent.com/mlc-ai/binary-mlc-llm-libs/`, `huggingface.co`/`hf.co`, `frame-ancestors 'none'`), 3-model allowlist, `shader-f16` check, worker teardown on mode switch, `180s` inactivity + `600s` total hard timeout, and bounded `kind`/`material` strings.
   - Confirm Local LLM endpoints strictly allow `http://` on `127.0.0.1`, `localhost`, or `[::1]` excluding WaveMap's own listen port (`400`), path allowlist, zero redirects, `Accept-Encoding: identity` (`DisableCompression: true`, `MaxResponseHeaderBytes: 16 KiB`), `256 KiB` cap, cumulative write/read deadlines, single-pass `O(N)` `strip_think_blocks`, explicit coordinate requirement (`*float64`), sanitized `502` responses, and shared single-flight `429` concurrency protection on `/api/walls/llm/test` and `/api/walls/llm/refine`.

## Verification Commands

1. Run static lint, Rust tests, Go `vet`, and Go `-race` tests:
   ```bash
   ./harness/run.sh lint
   ./harness/run.sh test
   ```
2. Run live security smoke probes against both Rust and Go binaries:
   ```bash
   ./harness/run.sh build
   ./harness/run.sh smoke
   go build -o /tmp/wavemap-go-sec ./cmd/wavemap && ./harness/smoke_test.sh /tmp/wavemap-go-sec && rm -f /tmp/wavemap-go-sec
   ```
