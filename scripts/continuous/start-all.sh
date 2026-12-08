#!/usr/bin/env bash
# Idempotent launcher for the continuous run until 2026-12-13 Asia/Tokyo.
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
cd "$ROOT"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "past deadline 2026-12-13 Asia/Tokyo; refusing start" >&2
  exit 0
fi

# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
# shellcheck disable=SC1091
source "$ROOT/scripts/continuous/git-env.sh"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access
case "${DSH_TELEMETRY_MODE:-DISABLED}" in
  OFF|off|0|"") export DSH_TELEMETRY_MODE=DISABLED ;;
esac

# Durable scripts -> .runtime (atomic); supervisor self-heals too.
bash "$ROOT/scripts/continuous/sync-runtime.sh"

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
# nudge a fresh status snapshot
timeout 10 python3 "$RUNTIME/write-status.py" >/dev/null 2>&1 || true
