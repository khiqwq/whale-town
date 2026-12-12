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
mkdir -p "$RUNTIME"

kill_tree() {
  local pid="$1" child
  for child in $(pgrep -P "$pid" 2>/dev/null || true); do
    kill_tree "$child"
  done
  kill "$pid" 2>/dev/null || true
}

# Guard against PID reuse: act only while the pidfile still names this pid and
# /proc/<pid> is the process we recorded (not a recycled, unrelated pid).
pid_still_ours() {
  local f="$1" pid="$2" want="${3:-}" cur
  [[ -f "$f" ]] || return 1
  cur=$(cat "$f" 2>/dev/null || true)
  [[ "$cur" == "$pid" ]] || return 1
  if [[ -n "$want" ]]; then
    local cmdline
    cmdline=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
    [[ "$cmdline" == *"$want"* ]] || return 1
  fi
  kill -0 "$pid" 2>/dev/null
}

kill_pidfile() {
  local f="$1" want="${2:-}" pid
  [[ -f "$f" ]] || return 0
  pid=$(cat "$f" 2>/dev/null || true)
  if [[ -n "$pid" ]] && pid_still_ours "$f" "$pid" "$want"; then
    kill_tree "$pid"
    local i
    for i in 1 2 3 4 5 6 7 8 9 10; do
      pid_still_ours "$f" "$pid" "$want" || break
      sleep 0.2
    done
    pid_still_ours "$f" "$pid" "$want" && kill -9 "$pid" 2>/dev/null || true
  fi
  rm -f "$f"
}

# stop supervisor first so it cannot respawn workers
kill_pidfile "$RUNTIME/supervisor.pid" "supervisor.sh"
kill_pidfile "$RUNTIME/mingyue.pid" "target/release/mingyue"
for f in "$RUNTIME"/workers/*.pid; do
  [[ -f "$f" ]] || continue
  case "$(basename "$f")" in
    tailscale-keepalive.pid) kill_pidfile "$f" "tailscale-keepalive.sh" ;;
    *) kill_pidfile "$f" ;;
  esac
done
# stray patterns (never touch the interactive dsh agent, only .runtime loops)
pkill -f "$RUNTIME/supervisor.sh" 2>/dev/null || true
pkill -f "$RUNTIME/dsh-worker-loop.sh" 2>/dev/null || true
pkill -f "$RUNTIME/rpm-hammer.py" 2>/dev/null || true
pkill -f "$RUNTIME/git-sync-loop.sh" 2>/dev/null || true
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
