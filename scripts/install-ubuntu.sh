#!/usr/bin/env bash
set -euo pipefail

# Ubuntu installation script for WaveMap (Wi-Fi Room Mapper & Movement Tracker)
# Automatically detects Rust and prefers building/installing the Rust backend over Go.
# Usage: sudo ./scripts/install-ubuntu.sh [optional-path-to-wavemap-binary]

if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
  echo "This installer must be run as root (e.g. sudo ./scripts/install-ubuntu.sh)." >&2
  exit 1
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
LINUX_ARCH="amd64"
if [[ "$ARCH" == "aarch64" || "$ARCH" == "arm64" ]]; then
  LINUX_ARCH="arm64"
fi

BIN_PATH="${1:-}"

if [[ -z "$BIN_PATH" ]]; then
  # 1. Prefer building native Rust backend if Rust toolchain is detected on Ubuntu.
  if command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1 && [[ -f "$ROOT_DIR/rust/Cargo.toml" ]]; then
    echo "Detected Rust ($(rustc --version)); building preferred Rust backend natively for Ubuntu..."
    cargo build --release --manifest-path "$ROOT_DIR/rust/Cargo.toml"
    BIN_PATH="$ROOT_DIR/rust/target/release/wavemap"
  # 2. Prefer pre-built Rust Linux binary if present.
  elif [[ -f "$ROOT_DIR/dist/wavemap-rust-linux-$LINUX_ARCH" ]]; then
    echo "Using pre-built Rust Linux binary..."
    BIN_PATH="$ROOT_DIR/dist/wavemap-rust-linux-$LINUX_ARCH"
  # 3. Fallback to building Go backend if Go is installed.
  elif command -v go >/dev/null 2>&1 && [[ -f "$ROOT_DIR/go.mod" ]]; then
    echo "Rust not detected; falling back to Go ($(go version))..."
    mkdir -p "$ROOT_DIR/dist"
    (cd "$ROOT_DIR" && CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o "$ROOT_DIR/dist/wavemap-go-linux-$LINUX_ARCH" ./cmd/wavemap)
    BIN_PATH="$ROOT_DIR/dist/wavemap-go-linux-$LINUX_ARCH"
  # 4. Fallback to pre-built static Go Linux binary.
  elif [[ -f "$ROOT_DIR/dist/wavemap-linux-$LINUX_ARCH" ]]; then
    echo "Using pre-built Go Linux binary..."
    BIN_PATH="$ROOT_DIR/dist/wavemap-linux-$LINUX_ARCH"
  else
    echo "No pre-built binary found and neither Rust nor Go toolchain is installed." >&2
    echo "Install Rust (preferred): curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
    echo "Or pass a binary path: sudo ./scripts/install-ubuntu.sh ./dist/wavemap-linux-$LINUX_ARCH" >&2
    exit 1
  fi
fi

if [[ -L "$BIN_PATH" || ! -f "$BIN_PATH" ]]; then
  echo "Binary must be a regular non-symlink file: $BIN_PATH" >&2
  exit 1
fi

echo "Installing wireless utility packages (iw, libcap2-bin)..."
apt-get update -qq
apt-get install -y -qq iw libcap2-bin

if ! id -u wavemap >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /usr/sbin/nologin wavemap
fi

echo "Installing WaveMap binary ($BIN_PATH) to /usr/local/bin/wavemap (root:wavemap 0750)..."
install -o root -g wavemap -m 0750 "$BIN_PATH" /usr/local/bin/wavemap

echo "Granting CAP_NET_ADMIN and CAP_NET_RAW (restricted to root and wavemap group)..."
setcap cap_net_admin,cap_net_raw+eip /usr/local/bin/wavemap

install -d -m 0700 -o wavemap -g wavemap /var/lib/wavemap
chown -hR wavemap:wavemap /var/lib/wavemap
chmod 0700 /var/lib/wavemap

if [[ -f "$ROOT_DIR/deploy/wavemap.service" ]]; then
  echo "Installing systemd unit..."
  install -o root -g root -m 0644 "$ROOT_DIR/deploy/wavemap.service" /etc/systemd/system/wavemap.service
  systemctl daemon-reload
  systemctl enable --now wavemap.service
  echo "WaveMap service started on http://127.0.0.1:8080 (for remote access, tunnel via: ssh -L 8080:127.0.0.1:8080 user@host)"
else
  echo "Installed /usr/local/bin/wavemap. Run with: sudo -u wavemap /usr/local/bin/wavemap --listen 127.0.0.1:8080"
fi
