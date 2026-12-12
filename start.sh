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
    cargo build --release -p mingyue-server --bin mingyue || {
      echo "[mingyue] cargo build failed" >&2
      exit 1
    }
  else
    echo "Error: Neither ./mingyue, ./target/release/mingyue, nor cargo found." >&2
    echo "Download a prebuilt binary from GitHub Releases into this folder or install Rust (https://rustup.rs)." >&2
    exit 1
  fi
fi

# Guard against a wedged server: without coreutils `timeout` (macOS / Termux)
# fall back to a plain exec. Exit 124 = killed after 30s of TERM resistance.
if command -v timeout >/dev/null 2>&1; then
  timeout --signal=TERM 30s "$BIN_RELEASE" "$@"
  rc=$?
  if [ "$rc" -eq 124 ]; then
    echo "[mingyue] Server did not exit within 30s of SIGTERM; force-killed." >&2
  fi
  exit "$rc"
fi
if [ ! -x "$BIN_RELEASE" ]; then
  echo "Error: build finished but $BIN_RELEASE is missing or not executable." >&2
  exit 1
fi
exec "$BIN_RELEASE" "$@"
