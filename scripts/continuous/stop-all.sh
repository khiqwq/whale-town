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

# git-env.sh keeps any git call working from here (stop-all itself uses none,
# but write-status helpers invoked around it might).
if [[ -f "$ROOT/scripts/continuous/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$ROOT/scripts/continuous/git-env.sh"
fi

kill_tree() {
  local pid="$1" child
  # Never signal PID 1 or this script / its ancestors.
  [[ "$pid" =~ ^[0-9]+$ ]] || return 0
  (( pid > 1 )) || return 0
  [[ "$pid" == "$$" || "$pid" == "$PPID" ]] && return 0
  for child in $(pgrep -P "$pid" 2>/dev/null || true); do
    kill_tree "$child"
  done
  kill "$pid" 2>/dev/null || true
}

# Only signal a pidfile pid if its cmdline still carries the expected marker,
# so a recycled pid belonging to an unrelated (or interactive) process is left
# alone.
kill_pidfile() {
  local f="$1" marker="${2:-}" pid cmd
  [[ -f "$f" ]] || return 0
  pid=$(cat "$f" 2>/dev/null || true)
  if [[ "$pid" =~ ^[0-9]+$ ]] && (( pid > 1 )) && kill -0 "$pid" 2>/dev/null; then
    cmd=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null || true)
    if [[ -z "$marker" || "$cmd" == *"$marker"* ]]; then
      kill_tree "$pid"
      local i
      for i in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.2
      done
      kill -9 "$pid" 2>/dev/null || true
    fi
  fi
  rm -f "$f"
}

# stop supervisor first so it cannot respawn workers
kill_pidfile "$RUNTIME/supervisor.pid" "supervisor.sh"
kill_pidfile "$RUNTIME/mingyue.pid" "mingyue"
for f in "$RUNTIME"/workers/*.pid; do
  [[ -f "$f" ]] || continue
  kill_pidfile "$f" ""
done

# Stray patterns.  Every pattern below is anchored on our own absolute paths
# (.runtime/ or scripts/continuous/), so the interactive dsh agent
# (/home/box/.local/bin/dsh --add-dir /workspace/whale-town) can never match.
for p in \
  "$RUNTIME/supervisor.sh" \
  "$ROOT/scripts/continuous/supervisor.sh" \
  'bash supervisor\.sh' \
  'bash \.runtime/supervisor\.sh' \
  "$RUNTIME/dsh-worker-loop.sh" \
  "$ROOT/scripts/continuous/dsh-worker-loop.sh" \
  "$RUNTIME/rpm-hammer.py" \
  "$ROOT/scripts/continuous/rpm-hammer.py" \
  "$RUNTIME/git-sync-loop.sh" \
  "$ROOT/scripts/continuous/git-sync-loop.sh" \
  'tailscale-keepalive\.sh' \
  'target/release/mingyue'; do
  pkill -f -- "$p" 2>/dev/null || true
done

# Give killed trees a moment, then SIGKILL anything still matching (except us).
sleep 0.3
for p in \
  "$ROOT/scripts/continuous/dsh-worker-loop.sh" \
  "$ROOT/scripts/continuous/rpm-hammer.py" \
  'tailscale-keepalive\.sh'; do
  pkill -9 -f -- "$p" 2>/dev/null || true
done

# Clear backoff state so the next start is immediate (failures/next_start
# otherwise delay workers by up to 300s).  Locks (.runtime/*.lock) are left
# alone: the supervisor may still hold one, and flock releases on exit anyway.
rm -f "$RUNTIME"/workers/*.state 2>/dev/null || true
rm -f "$RUNTIME/supervisor.pid" "$RUNTIME/mingyue.pid" 2>/dev/null || true

WHALE_ROOT="$ROOT" timeout 10 python3 - "$RUNTIME/status.json" <<'PY' || true
import json, os, sys, time
from pathlib import Path
Path(sys.argv[1]).write_text(json.dumps({
    "ok": True,
    "phase": "stopped",
    "health": "stopped",
    "ts": int(time.time()),
    "note": "stop-all",
    "root": os.environ.get("WHALE_ROOT", ""),
}))
PY
echo "[stop-all] done"
