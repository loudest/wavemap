---
name: deploy-ubuntu
description: >-
  Use this skill when installing, configuring, or troubleshooting WaveMap on
  Ubuntu Linux with non-root Wi-Fi scanning capabilities, hardened loopback
  systemd service setup, SSH port forwarding, or multi-node UDP CSI streaming.
---

# Deploy WaveMap on Ubuntu Linux

Deploy WaveMap as a hardened, non-root Linux systemd service preferring the native Rust binary and binding to loopback by default.

## Steps

1. Build the Linux binary as your regular unprivileged user (never run compilers as root):
   - Recommended on Ubuntu: build natively with `./scripts/build.sh` (auto-selects Rust over Go, `--locked --offline` / `GOPROXY=off`).
   - Pre-built cross-compile fallback from another host: `./scripts/build.sh --linux` (`dist/wavemap-linux-amd64`, `dist/wavemap-linux-arm64`).
2. Run the Ubuntu installer on the pre-built binary:
   ```bash
   chmod +x scripts/build.sh scripts/install-ubuntu.sh
   ./scripts/build.sh
   sudo ./scripts/install-ubuntu.sh ./dist/wavemap
   ```
   The installer verifies root execution, refuses to run compilers as root, rejects symlinks on source binaries, parent directories, unit files, and `/var/lib/wavemap`, stages the ELF-verified binary and unit file into a root-owned `0700` temp directory before running `apt-get install --no-install-recommends iw`, creates the `wavemap` system user/group, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750` (without conflicting file `setcap` bits), provisions `0700` `/var/lib/wavemap`, and enables/restarts the hardened [wavemap.service](../../../deploy/wavemap.service) bound to `127.0.0.1:8080`. The systemd unit grants `AmbientCapabilities=CAP_NET_ADMIN` + `NoNewPrivileges=true` cleanly to the non-root `wavemap` process and its child `iw` invocations.
3. Verify the running service locally:
   ```bash
   sudo systemctl status wavemap
   curl -s http://127.0.0.1:8080/api/health
   ```
4. Remote browser access (recommended over SSH tunnel rather than exposing `0.0.0.0:8080` directly):
   ```bash
   ssh -L 8080:127.0.0.1:8080 user@ubuntu-host
   ```
   Then open `http://127.0.0.1:8080` on your workstation. If you explicitly need LAN access on a trusted network, place an authenticated TLS reverse proxy in front of `127.0.0.1:8080` (or override `ExecStart` in a systemd drop-in only on an isolated private LAN).
5. Optional multi-node UDP CSI ingest (implemented in both backends, disabled in the web UI by default):
   - Launch with `--mode udp_csi --udp-addr 127.0.0.1:5500` (or send directly to `POST /api/ingest`) to accept JSON RSSI/CSI frames.
   - Test with the built-in generator (run as `wavemap` or `root` because `/usr/local/bin/wavemap` is mode `0750 root:wavemap`; include the `s` suffix on `--duration` for both Rust and Go compatibility):
     ```bash
     sudo -u wavemap /usr/local/bin/wavemap emit-udp --target 127.0.0.1:5500 --node node-west --bssid aa:bb:cc:11:22:01 --duration 15s
     ```

## Security Notes

- WaveMap resolves `iw` and `nmcli` strictly from full-ancestor-verified, symlink-canonicalized, root-or-euid-owned, non-writable regular binaries (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`) and executes the canonical path with a sanitized environment and isolated process group so `CAP_NET_ADMIN` cannot be hijacked via `$PATH`.
- `/usr/local/bin/wavemap` is installed `root:wavemap` mode `0750` without file `setcap` bits (Linux kernel `commoncap.c` clears `AmbientCapabilities` when file caps and `NoNewPrivileges=true` coexist).
- `deploy/wavemap.service` enables `AmbientCapabilities=CAP_NET_ADMIN`, `CapabilityBoundingSet=CAP_NET_ADMIN` (no `CAP_NET_RAW`), `NoNewPrivileges=true`, `StateDirectory=wavemap`, `StateDirectoryMode=0700`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectProc=invisible`, `ProtectClock`, `ProtectHostname`, `ProtectKernelLogs`, `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectControlGroups`, `RestrictSUIDSGID`, `RestrictRealtime`, `LockPersonality`, `RestrictNamespaces`, `MemoryDenyWriteExecute`, `RemoveIPC`, `PrivateIPC`, `KeyringMode=private`, `SystemCallArchitectures=native`, `SystemCallFilter=@system-service`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX`, `LimitCORE=0`, `TasksMax=64`, `MemoryMax=512M`, and `UMask=0077`.

## Validation

- `GET /api/health` returns `{"status":"ok","backend":"rust","os":"linux",...}` (or `"go"` if Rust is absent).
- `iw dev` lists an active Wi-Fi interface (Ethernet devices are rejected), and `wavemap` scans without running as root.
