---
name: deploy-ubuntu
description: >-
  Use this skill when installing, configuring, or troubleshooting WaveMap 3D on
  Ubuntu Linux with non-root Wi-Fi scanning capabilities, systemd service setup,
  or multi-node UDP CSI sensor streaming.
---

# Deploy WaveMap 3D on Ubuntu Linux

Deploy WaveMap 3D as a hardened, non-root Linux systemd service preferring the native Rust binary.

## Steps

1. Prepare binaries or source on the Ubuntu host:
   - Recommended: copy this repository to the Ubuntu machine and let the installer compile the native Rust release binary if `cargo`/`rustc` are installed.
   - Pre-built fallback: build Linux binaries locally via `./scripts/build.sh --linux` (`dist/wavemap-linux-amd64`, `dist/wavemap-linux-arm64`).
2. Run the Ubuntu installer:
   ```bash
   chmod +x scripts/build.sh scripts/install-ubuntu.sh
   sudo ./scripts/install-ubuntu.sh
   ```
   The installer installs `iw` and `libcap2-bin`, builds or selects the best binary (Rust preferred over Go), installs it to `/usr/local/bin/wavemap`, grants `cap_net_admin,cap_net_raw+eip`, and enables `deploy/wavemap.service`.
3. Verify the running service:
   ```bash
   sudo systemctl status wavemap
   curl -s http://127.0.0.1:8080/api/health
   ```
4. Optional multi-node UDP CSI ingest:
   - Send JSON RSSI/CSI frames to UDP `:5500` or `POST /api/ingest`.
   - Test with the built-in generator:
     ```bash
     /usr/local/bin/wavemap emit-udp --target 127.0.0.1:5500 --node node-west --bssid aa:bb:cc:11:22:01 --duration 15
     ```

## Validation

- `GET /api/health` returns `{"status":"ok","backend":"rust","os":"linux",...}` (or `"go"` if Rust is absent).
- `iw dev` lists an active wireless interface and `wavemap` scans without running as root.
