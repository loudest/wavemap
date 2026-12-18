# Security & Hardening

[Back to README](../README.md)

WaveMap is designed for local loopback operation by default and enforces defense-in-depth identically across both the Rust and Go backends:

## Network & Origin Isolation

- **Loopback-Only Defaults**: HTTP listens on `127.0.0.1:8080` and UDP CSI on `127.0.0.1:5500` by default (including `deploy/wavemap.service`). Binding either HTTP or UDP CSI to any non-loopback address (including explicit LAN IPs, `0.0.0.0`, or `:port`) logs a startup security warning; `--hz` is clamped to `1..=60` and `--udp-addr` is validated at startup.
- **DNS Rebinding & Cross-Site Protection**: Loopback listeners reject non-loopback `Host` headers (`403`) on all routes including `/api/stream`. Mutating endpoints and sensitive read routes (`/api/state`, `/api/stream`, `/api/recordings`, `/api/walls/*`) enforce Same-Origin `Origin` and `Sec-Fetch-Site` validation and reject duplicate security headers.

## Browser Headers, Scoped Worker CSP & Local LLM Guards

- **Strict Default Headers**: Sets `Content-Security-Policy` (`script-src 'self'; connect-src 'self'`) on the main page and all API routes, plus `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Permissions-Policy`. All untrusted RF labels are HTML-escaped in the UI.
- **Browser 3B WebGPU Worker**: Optional WebGPU/WebLLM CDN CSP expansion is scoped exclusively to `/llm-worker.js` only when `mode == "browser_llm"`, enforces a 3-model allowlist, guards concurrent and timed-out worker calls (`180s`), and caps prompt/output sizes.
- **Local LLM Server SSRF Protection**: Optional Local LLM calls are strictly restricted to loopback (`127.0.0.1`, `localhost`, `[::1]`) with path allowlisting (`""`, `"/v1"`, `"/v1/models"`, `"/v1/chat/completions"`), direct loopback dialing, redirect blocking, `256 KiB` response cap, strict upstream HTTP/chunked framing and read deadlines, model-ID sanitization, and single-flight `429` concurrency capping on `/api/walls/llm/refine`. All LLM-proposed walls pass deterministic bounds and walked-space anti-hallucination guardrails.

## HTTP Wire, JSON & Input Limits

- **HTTP Wire Parsing**: Bounded request lines, headers, query params (`64`), `1 MiB` request bodies (`413`), chunk counts (`4096`), and total `15s` request read deadlines (`408`); strict origin-form targets, UTF-8 request validation, ASCII-digit-only `Content-Length`, exact single `Transfer-Encoding: chunked` with ASCII-hex sizes, `Content-Length` + `Transfer-Encoding` request-smuggling rejection, trailing JSON token rejection (`400`), and strict optional JSON (`400`/`413`) on calibration, recording, and LLM endpoints.
- **JSON & Telemetry Bounds**: RFC 8259 control-byte (`< 0x20`) and hex-only `\uXXXX` enforcement, JSON nesting depth (`64`) and value count (`32_768`) caps, finite-number validation, scan beacon-flood (`512`) / MLO link (`16`) / `/proc/net/wireless` (`64`) / calibration map (`512`) / frame timestamp (`2048`) caps, canonical `Wi-Fi 1..8` allowlist normalization, and full `Floorplan` / interface / `udp_addr` / RSSI sanitization.

## Privileged Binary, Subprocess & Storage Safety

- **Trusted System Paths**: Linux `iw`/`nmcli` resolve strictly from non-writable system binaries inside non-writable system directories (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`) instead of `$PATH`. MacOS `networksetup` calls enforce 5s timeouts.
- **Least-Privilege Ubuntu Install**: `scripts/install-ubuntu.sh` requires root, rejects symlink binaries, restricts `/usr/local/bin/wavemap` to `root:wavemap` mode `0750` before applying `setcap`, uses `chown -hR`, and installs a fully sandboxed `deploy/wavemap.service` (`NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `RestrictRealtime`, `MemoryDenyWriteExecute`, `UMask=0077`).
- **Symlink-Safe Private Storage**: Uses `0700` data directories, serialized atomic `O_EXCL` `0600` writes for `floorplan.json` and recordings, `O_NOFOLLOW` regular-file opens, bounded JSONL line reads (`256 KiB`), symlink-filtered recording listings (`<= 256`), and bounded replay/recording sizes.
