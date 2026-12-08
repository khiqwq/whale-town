#!/usr/bin/env bash
set -euo pipefail
ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
RUNTIME="$ROOT/.runtime"
mkdir -p "$RUNTIME"

kill_pidfile() {
  local f="$1"
  [[ -f "$f" ]] || return 0
  local pid
  pid=$(cat "$f" 2>/dev/null || true)
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    sleep 0.5
    kill -9 "$pid" 2>/dev/null || true
  fi
  rm -f "$f"
}

# stop supervisor first
kill_pidfile "$RUNTIME/supervisor.pid"
kill_pidfile "$RUNTIME/mingyue.pid"
for f in "$RUNTIME"/workers/*.pid; do
  [[ -f "$f" ]] || continue
  kill_pidfile "$f"
done
# stray patterns
pkill -f '/workspace/whale-town/.runtime/supervisor.sh' 2>/dev/null || true
pkill -f '/workspace/whale-town/.runtime/dsh-worker-loop.sh' 2>/dev/null || true
pkill -f '/workspace/whale-town/.runtime/rpm-hammer.py' 2>/dev/null || true
pkill -f '/workspace/whale-town/.runtime/git-sync-loop.sh' 2>/dev/null || true
pkill -f 'target/release/mingyue' 2>/dev/null || true

python3 - <<'PY' >"$RUNTIME/status.json"
import json,time
print(json.dumps({"ok":True,"phase":"stopped","ts":int(time.time()),"note":"stop-all"}))
PY
echo "[stop-all] done"
