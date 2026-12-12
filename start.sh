#!/usr/bin/env sh
# =============================================================================
# WhaleTown · Mingyue Loose-Directory Launcher (Linux / macOS / Android Termux)
# Recommended #1 Launch Mode: keeps mingyue.json, credentials/, and dashboard/
# directly editable on disk while running the ultra-lightweight Rust engine.
# =============================================================================
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

# The Rust engine embeds mingyue/dashboard at compile time (crates/mingyue-server/build.rs)
# and silently serves a 404 web UI if it was absent. Fail fast with recovery steps instead.
if [ ! -r "$SCRIPT_DIR/mingyue/dashboard/index.html" ]; then
  echo "[mingyue] Error: mingyue/dashboard/index.html is missing or unreadable." >&2
  echo "  Fix: git checkout -- mingyue/dashboard   (re-extract the release archive, keeping mingyue/dashboard/)" >&2
  exit 1
fi

if [ -x "$SCRIPT_DIR/mingyue" ]; then
  exec "$SCRIPT_DIR/mingyue" "$@"
fi

BIN_RELEASE="$SCRIPT_DIR/target/release/mingyue"
if [ ! -x "$BIN_RELEASE" ]; then
  if command -v cargo >/dev/null 2>&1; then
    echo "[mingyue] First launch: compiling optimized native Rust release binary..."
    BUILD_TRIES="${MINGYUE_BUILD_RETRIES:-3}"
    try=1
    while :; do
      if command -v timeout >/dev/null 2>&1; then
        timeout "${MINGYUE_BUILD_TIMEOUT:-600}" cargo build --release -p mingyue-server --bin mingyue && break
      else
        cargo build --release -p mingyue-server --bin mingyue && break
      fi
      echo "[mingyue] cargo build failed (attempt $try/$BUILD_TRIES); see output above." >&2
      [ "$try" -ge "$BUILD_TRIES" ] && { echo "[mingyue] Error: build failed after $BUILD_TRIES attempts." >&2; exit 1; }
      try=$((try + 1))
      sleep 5
    done
    if [ ! -x "$BIN_RELEASE" ]; then
      echo "Error: build reported success but $BIN_RELEASE is missing." >&2
      exit 1
    fi
  else
    echo "Error: Neither ./mingyue, ./target/release/mingyue, nor cargo found." >&2
    echo "Download a prebuilt binary from GitHub Releases into this folder or install Rust (https://rustup.rs)." >&2
    exit 1
  fi
fi

exec "$BIN_RELEASE" "$@"
