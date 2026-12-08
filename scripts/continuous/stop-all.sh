#!/usr/bin/env bash
# Clean stop: supervisor first, then whole worker process trees.
set -euo pipefail
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
if [[ "$(basename "$HERE")" == "continuous" ]]; then
  ROOT="$(dirname "$(dirname "$HERE")")"
else
  ROOT="$(dirname "$HERE")"
fi
ROOT="${WHALE_ROOT:-$ROOT}"
RUNTIME="$ROOT/.runtime"
export WHALE_ROOT="$ROOT"
mkdir -p "$RUNTIME"

# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/env-lib.sh" ]]; then
  source "$ROOT/scripts/continuous/env-lib.sh"
else
  source "$RUNTIME/env-lib.sh"
fi
whale_load_env "$ROOT"

kill_tree() {
  local pid="$1" child
  [[ -n "$pid" && "$pid" =~ ^[0-9]+$ && "$pid" != "1" && "$pid" != "$$" ]] || return 0
  for child in $(pgrep -P "$pid" 2>/dev/null || true); do
    kill_tree "$child"
  done
  kill "$pid" 2>/dev/null || true
}

kill_pidfile() {
  local f="$1" pid
  [[ -f "$f" ]] || return 0
  pid=$(cat "$f" 2>/dev/null || true)
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill_tree "$pid"
    local i
    for i in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.2
    done
    kill -9 "$pid" 2>/dev/null || true
  fi
  rm -f "$f"
}

# stop supervisor first so it cannot respawn workers
kill_pidfile "$RUNTIME/supervisor.pid"
kill_pidfile "$RUNTIME/mingyue.pid"
for f in "$RUNTIME"/workers/*.pid; do
  [[ -f "$f" ]] || continue
  kill_pidfile "$f"
done
# stray patterns (never touch the interactive dsh agent, only .runtime loops)
pkill -f "$RUNTIME/supervisor.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/supervisor.sh" 2>/dev/null || true
pkill -f "$RUNTIME/dsh-worker-loop.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/dsh-worker-loop.sh" 2>/dev/null || true
pkill -f "$RUNTIME/rpm-hammer.py" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/rpm-hammer.py" 2>/dev/null || true
pkill -f "$RUNTIME/git-sync-loop.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/git-sync-loop.sh" 2>/dev/null || true
pkill -f "$RUNTIME/tailscale-keepalive.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/tailscale-keepalive.sh" 2>/dev/null || true
# Catch relative invocations such as `sudo bash .runtime/tailscale-keepalive.sh`.
pkill -f 'tailscale-keepalive\.sh' 2>/dev/null || true
pkill -f 'target/release/mingyue' 2>/dev/null || true

WHALE_ROOT="$ROOT" timeout 10 python3 - <<'PY' >"$RUNTIME/status.json" || true
import json, os, time
print(json.dumps({
    "ok": True,
    "phase": "stopped",
    "health": "stopped",
    "ts": int(time.time()),
    "note": "stop-all",
    "root": os.environ.get("WHALE_ROOT", ""),
}))
PY
echo "[stop-all] done"
