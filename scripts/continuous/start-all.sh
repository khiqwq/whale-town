#!/usr/bin/env bash
# Idempotent launcher for WHA-1 continuous run until 2026-12-13 Asia/Tokyo.
set -euo pipefail
ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
RUNTIME="$ROOT/.runtime"
export WHALE_ROOT="$ROOT"
cd "$ROOT"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "past deadline 2026-12-13 Asia/Tokyo; refusing start" >&2
  exit 0
fi

# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access

alive() { [[ -n "${1:-}" ]] && kill -0 "$1" 2>/dev/null; }

# build mingyue if missing
if [[ ! -x "$ROOT/target/release/mingyue" ]]; then
  echo "[start-all] building mingyue release..."
  cargo build --release -p mingyue-server --bin mingyue >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || true
fi

if [[ -f "$RUNTIME/supervisor.pid" ]] && alive "$(cat "$RUNTIME/supervisor.pid")"; then
  echo "[start-all] supervisor already running pid=$(cat "$RUNTIME/supervisor.pid")"
  exit 0
fi

nohup "$RUNTIME/supervisor.sh" >>"$RUNTIME/logs/supervisor.log" 2>&1 &
echo $! >"$RUNTIME/supervisor.pid"
sleep 2
echo "[start-all] supervisor_pid=$(cat "$RUNTIME/supervisor.pid")"
# nudge status
python3 - <<'PY' >"$RUNTIME/status.json" || true
import json,time,pathlib
p=pathlib.Path('/workspace/whale-town/.runtime/status.json')
print(json.dumps({"ok":True,"phase":"starting","ts":int(time.time())}))
PY
