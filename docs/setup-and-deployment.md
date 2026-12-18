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

Copy the repository to your Ubuntu machine and run the automated installer:

```bash
chmod +x scripts/build.sh scripts/install-ubuntu.sh
# If Rust is installed in ~/.cargo/bin (which sudo omits from PATH), build first as your regular user:
./scripts/build.sh
sudo ./scripts/install-ubuntu.sh ./dist/wavemap
# Or let the installer auto-detect system-wide toolchains / pre-built dist binaries:
sudo ./scripts/install-ubuntu.sh
```

The installer automatically:

1. Verifies root execution and rejects symlink binary arguments.
2. Detects Rust (`cargo` + `rustc`) and compiles the native Rust release binary if present in root's `PATH`, otherwise uses a pre-built Rust Linux binary, or falls back to Go / pre-built static Go Linux binaries (`dist/wavemap-linux-amd64` or `dist/wavemap-linux-arm64`).
3. Installs `iw`, creates the `wavemap` system user/group, installs `/usr/local/bin/wavemap` as `root:wavemap` mode `0750` (without conflicting `setcap` file capabilities), provisions `0700` `/var/lib/wavemap`, and installs the hardened `deploy/wavemap.service` systemd unit bound to `127.0.0.1:8080`. The systemd unit grants `AmbientCapabilities=CAP_NET_ADMIN CAP_NET_RAW` + `CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW` + `NoNewPrivileges=true` so child `iw` scans work cleanly as non-root user `wavemap`.

### Remote Access via SSH Tunnel

WaveMap binds to loopback (`127.0.0.1:8080`) by default so the unauthenticated API is never exposed on untrusted networks. For remote browser access from another workstation, tunnel over SSH:

```bash
ssh -L 8080:127.0.0.1:8080 user@ubuntu-host
```

Then open `http://127.0.0.1:8080` locally.

### Running Manually on Ubuntu

WaveMap executes `/usr/sbin/iw` as a child process for active Wi-Fi scans, which requires **ambient** `CAP_NET_ADMIN` + `CAP_NET_RAW` capabilities (plain `setcap` on the `wavemap` binary does not propagate to child `iw` processes and also conflicts with `NoNewPrivileges=true` under `systemd`).

For production or multi-user hosts, prefer `sudo ./scripts/install-ubuntu.sh` so `systemd` manages `AmbientCapabilities` under the unprivileged `wavemap` user. For quick manual testing on a single-user machine, either launch with `sudo` or raise ambient capabilities via `capsh`:

```bash
sudo apt install iw
# Option A: run directly with sudo for quick local testing
sudo ./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0

# Option B: run unprivileged with ambient capabilities (requires libcap2-bin)
sudo capsh --caps="cap_net_admin,cap_net_raw+eip cap_setpcap,cap_setuid,cap_setgid+ep" \
  --keep=1 --user="$USER" --addamb="cap_net_admin,cap_net_raw" \
  -- -c "./dist/wavemap --listen 127.0.0.1:8080 --mode linux_iw --iface wlan0"
```
