#!/data/data/com.termux/files/usr/bin/sh
# =============================================================================
# WhaleTown · Mingyue Native Android (Termux) One-Step Setup & Low-Power Runner
# Runs the native ARM64 Rust engine (<12 MB RAM, ~0% idle CPU) directly on Android!
# =============================================================================
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
cd "$SCRIPT_DIR"

echo "[1/3] Checking Termux Rust toolchain..."
if ! command -v cargo >/dev/null 2>&1; then
  pkg update -y
  pkg install -y rust git binutils
fi

echo "[2/3] Building native aarch64-linux-android release binary..."
cargo build --release -p mingyue-server --bin mingyue

if command -v termux-wake-lock >/dev/null 2>&1; then
  echo "[3/3] Acquiring Termux background wake-lock (low-power event-driven mode)..."
  termux-wake-lock || true
fi

PORT="${MINGYUE_PORT:-8787}"
echo "================================================================="
echo "  Mingyue Rust Hub is starting on http://127.0.0.1:${PORT}"
echo "  Open Chrome/Firefox on Android -> Add to Home Screen (PWA)!"
echo "================================================================="

if command -v termux-open-url >/dev/null 2>&1; then
  (sleep 1 && termux-open-url "http://127.0.0.1:${PORT}") &
fi

exec "$SCRIPT_DIR/target/release/mingyue" --no-browser --port "$PORT" "$@"
