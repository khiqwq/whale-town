#!/usr/bin/env sh
# =============================================================================
# WhaleTown · Mingyue Loose-Directory Launcher (Linux / macOS / Android Termux)
# Recommended #1 Launch Mode: keeps mingyue.json, credentials/, and dashboard/
# directly editable on disk while running the ultra-lightweight Rust engine.
# =============================================================================
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

if [ -x "$SCRIPT_DIR/mingyue" ]; then
  exec "$SCRIPT_DIR/mingyue" "$@"
fi

BIN_RELEASE="$SCRIPT_DIR/target/release/mingyue"
if [ ! -x "$BIN_RELEASE" ]; then
  if command -v cargo >/dev/null 2>&1; then
    echo "[mingyue] First launch: compiling optimized native Rust release binary..."
    if command -v timeout >/dev/null 2>&1; then
      timeout "${MINGYUE_BUILD_TIMEOUT:-600}" cargo build --release -p mingyue-server --bin mingyue
    else
      cargo build --release -p mingyue-server --bin mingyue
    fi
  else
    echo "Error: Neither ./mingyue, ./target/release/mingyue, nor cargo found." >&2
    echo "Download a prebuilt binary from GitHub Releases into this folder or install Rust (https://rustup.rs)." >&2
    exit 1
  fi
fi

exec "$BIN_RELEASE" "$@"
