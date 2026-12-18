# Security & Hardening

[Back to README](../README.md)

WaveMap is designed for local loopback operation by default and enforces defense-in-depth across both the Rust and Go backends:

## Network & Origin Isolation

- **Loopback-Only Defaults**: HTTP listens on `127.0.0.1:8080` and UDP CSI on `127.0.0.1:5500` by default (including `deploy/wavemap.service`). Binding either HTTP or UDP CSI to any non-loopback address (including explicit LAN IPs, `0.0.0.0`, or `:port`) logs a startup security warning; `--hz` is clamped to `1..=60` and `--udp-addr` is validated at startup.
- **DNS Rebinding & Cross-Site Protection**: Loopback listeners reject non-loopback `Host` headers (`403`) on all routes including `/api/stream`. All mutating endpoints (`POST`, `PUT`, `DELETE`, `PATCH`) and sensitive read routes (`GET /api/state`, `/api/stream`, `/api/recordings`, `/api/walls/config`, `/api/walls/context`) enforce Same-Origin `Origin` and `Sec-Fetch-Site` validation and reject duplicate security headers.

## Browser Headers, Scoped Worker CSP & Local LLM Guards

- **Strict Default Headers**: Sets `Content-Security-Policy` (`script-src 'self'; connect-src 'self'`) on the main page and all API routes, plus `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`. All untrusted RF labels are HTML-escaped in the UI.
- **Browser 3B WebGPU Worker**: Optional WebGPU/WebLLM CDN CSP expansion is scoped exclusively to `/llm-worker.js` only when `mode == "browser_llm"`, enforces a 3-model allowlist, guards concurrent and timed-out worker calls (`180s`), and caps prompt/output sizes.
- **Local LLM Server SSRF Protection**: Optional Local LLM calls are strictly restricted to loopback (`127.0.0.1`, `localhost`, `[::1]`) with path allowlisting (`""`, `"/v1"`, `"/v1/models"`, `"/v1/chat/completions"`), direct loopback dialing, redirect blocking, `256 KiB` response cap, strict upstream HTTP/chunked framing and read deadlines, model-ID sanitization, and single-flight `429` concurrency capping on `/api/walls/llm/refine`. All LLM-proposed walls pass deterministic bounds and walked-space anti-hallucination guardrails.

## HTTP Wire, JSON & Input Limits

- **Shared Across Both Backends**: `1 MiB` request body cap (`413`), `Content-Length` + `Transfer-Encoding` and duplicate `Transfer-Encoding` smuggling rejection (`400` in Rust, `400`/`501` in Go `net/http`), trailing JSON token rejection (`400`), strict optional JSON (`400`/`413`) on calibration, recording, and LLM endpoints, RFC 8259 control-byte and hex `\uXXXX` rejection, finite-number validation, scan beacon-flood (`512`) / MLO link (`16`) / `/proc/net/wireless` (`64`) / calibration map (`512`) / frame timestamp (`2048`) caps, canonical `Wi-Fi 1..8` allowlist normalization, and full `Floorplan` / interface / `udp_addr` / RSSI sanitization.
- **Rust Custom HTTP & JSON Parser Bounds**: Bounded request lines (`4 KiB`), header lines (`8 KiB`), header count (`64`), query params (`64`), chunk counts (`4096`), total `15s` request read deadlines (`408`), strict origin-form targets, UTF-8 request body validation, ASCII-digit-only `Content-Length`, exact single `Transfer-Encoding: chunked` with ASCII-hex sizes, JSON nesting depth cap (`64`), and JSON value count cap (`32_768`).
- **Go Stdlib `net/http` & `encoding/json` Bounds**: `MaxHeaderBytes: 16 KiB`, `ReadHeaderTimeout: 10s`, `IdleTimeout: 60s`, `http.MaxBytesReader` (`1 MiB`), and Go stdlib `encoding/json` max nesting depth (`10_000`).

## Privileged Binary, Subprocess & Storage Safety

- **Trusted System Paths**: Linux `iw`/`nmcli` resolve strictly from non-writable system binaries inside non-writable system directories (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`) instead of `$PATH`. MacOS `networksetup` calls enforce 5s timeouts.
- **Least-Privilege Ubuntu Install**: `scripts/install-ubuntu.sh` requires root, rejects symlink binaries, restricts `/usr/local/bin/wavemap` to `root:wavemap` mode `0750` before applying `setcap`, uses `chown -hR`, and installs a fully sandboxed `deploy/wavemap.service` (`NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `RestrictRealtime`, `MemoryDenyWriteExecute`, `UMask=0077`).
- **Symlink-Safe Private Storage**: Uses `0700` data directories, serialized atomic `O_EXCL` `0600` writes for `floorplan.json` and recordings, `O_NOFOLLOW` regular-file opens, bounded JSONL line reads (`256 KiB`), symlink-filtered recording listings (`<= 256`), and bounded replay/recording sizes.
