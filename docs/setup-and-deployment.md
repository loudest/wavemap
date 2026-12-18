# Setup, Building & Deployment

[Back to README](../README.md)

## Backend Auto-Detection (Rust Preferred over Go)

WaveMap ships with feature-parity **Rust** and **Go** backends (zero external dependencies, zero Swift). Whenever `cargo` and `rustc` are installed, the build scripts and Linux installer select **Rust**, falling back to **Go** only when Rust is unavailable.

**Minimum Toolchain Requirements**:

- **Rust**: `>= 1.85` (required for `edition = "2024"` in `rust/Cargo.toml`)
- **Go**: `>= 1.24` (declared in `go.mod`, used as fallback or for static Linux cross-compilation)

Check which toolchain will be selected on your machine:

```bash
./scripts/build.sh --detect
# or
make detect
```

Build the preferred backend (`dist/wavemap`):

```bash
make build
```

Target either backend explicitly:

```bash
make build-rust   # Builds rust/ -> dist/wavemap (and dist/wavemap-rust)
make build-go     # Builds cmd/wavemap -> dist/wavemap (and dist/wavemap-go)
```

Both backends embed the exact same zero-build HTML5/Canvas/SSE frontend (`internal/server/web/*`) and share identical REST/SSE APIs, signal/wall/tracking engines, security controls, floorplan JSON format, and CLI flags. The active backend (`rust` or `go`) is returned by `GET /api/health` and displayed in Settings.

## Running Locally

```bash
make run
```

Open `http://127.0.0.1:8080` in your browser. `--mode auto` selects `macos_wifi` on **MacOS**, `linux_iw` on **Linux** when a verified Wi-Fi NIC is present, and falls back to **RF Physics Simulator** when no Wi-Fi interface is available.

### Run on MacOS

```bash
make build
./dist/wavemap --listen 127.0.0.1:8080 --mode auto
```

On MacOS, `--mode auto` selects the CoreWLAN Wi-Fi interface (e.g., `en0`) and scans 2.4 GHz, 5 GHz, and 6 GHz APs across Wi-Fi 1 through Wi-Fi 7 (plus provisional forward-compatible Wi-Fi 8 string parsing).

### Test Both Backends

```bash
make test
```

## Deploying on Linux (Ubuntu / Debian)

Copy the repository to your Ubuntu machine, build as your regular (unprivileged) user, and then run the root installer on the pre-built binary:

```bash
chmod +x scripts/build.sh scripts/install-ubuntu.sh
# 1. Build as your regular unprivileged user (auto-selects Rust over Go, offline/locked)
./scripts/build.sh
# 2. Install the verified ELF binary and hardened systemd service as root
sudo ./scripts/install-ubuntu.sh ./dist/wavemap
# (If you pre-built dist/wavemap-rust-linux-<arch> or dist/wavemap-linux-<arch>,
#  you can also omit the path argument: sudo ./scripts/install-ubuntu.sh)
```

For security, `scripts/install-ubuntu.sh` never invokes `cargo` or `go` compilers as root. The installer automatically:

1. Verifies root execution, rejects symlink paths on binaries, parent directories, unit files, and `/var/lib/wavemap`, stages the binary and unit file into a root-owned `0700` temp directory before running `apt-get`, and validates the staged ELF header.
2. Installs `iw` (`--no-install-recommends`), creates the `wavemap` system user/group, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750` (without conflicting `setcap` file capabilities), provisions `0700` `/var/lib/wavemap`, and installs/restarts the hardened `deploy/wavemap.service` systemd unit bound to `127.0.0.1:8080`.
3. Grants `AmbientCapabilities=CAP_NET_ADMIN` + `CapabilityBoundingSet=CAP_NET_ADMIN` + `NoNewPrivileges=true` (plus seccomp, IPC, keyring, and memory/task sandboxing) so child `iw` nl80211 scans work cleanly as non-root user `wavemap` without `CAP_NET_RAW`.

### Remote Access via SSH Tunnel

WaveMap binds to loopback (`127.0.0.1:8080`) by default so the unauthenticated API is never exposed on untrusted networks. For remote browser access from another workstation, tunnel over SSH:

```bash
ssh -L 8080:127.0.0.1:8080 user@ubuntu-host
```

Then open `http://127.0.0.1:8080` locally.

### Running Manually on Ubuntu

WaveMap executes `/usr/sbin/iw` as a child process for active Wi-Fi scans, which uses `AF_NETLINK` (`nl80211`) and requires **ambient** `CAP_NET_ADMIN` capability (plain `setcap` on the `wavemap` binary does not propagate to child `iw` processes and also conflicts with `NoNewPrivileges=true` under `systemd`).

For production or multi-user hosts, prefer `./scripts/build.sh && sudo ./scripts/install-ubuntu.sh ./dist/wavemap` so `systemd` manages `AmbientCapabilities=CAP_NET_ADMIN` under the unprivileged `wavemap` user. For quick manual testing on a single-user machine, either launch with `sudo` or raise ambient `cap_net_admin` via `capsh`:

```bash
sudo apt install iw
# Option A: run directly with sudo for quick local testing
sudo ./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0

# Option B: run unprivileged with ambient CAP_NET_ADMIN (requires libcap2-bin)
sudo capsh --caps="cap_net_admin+eip cap_setpcap,cap_setuid,cap_setgid+ep" \
  --keep=1 --user="$USER" --addamb="cap_net_admin" \
  -- -c "./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0"
```
