#!/usr/bin/env bash
# Idempotent launcher for WHA-1 continuous run until 2026-12-13 Asia/Tokyo.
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
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/env-lib.sh" ]]; then
  source "$ROOT/scripts/continuous/env-lib.sh"
else
  source "$RUNTIME/env-lib.sh"
fi
whale_load_env "$ROOT"
export DSH_PERMISSION_MODE="${DSH_PERMISSION_MODE:-danger-full-access}"
# Deploy the durable scripts into .runtime (the fallback copies read when
# scripts/continuous/ is absent).  Without this the .runtime copies drift and
# can pin old code; a failed sync aborts the start instead of running mixed.
if [[ -x "$ROOT/scripts/continuous/sync-runtime.sh" || -f "$ROOT/scripts/continuous/sync-runtime.sh" ]]; then
  if ! bash "$ROOT/scripts/continuous/sync-runtime.sh" >>"$RUNTIME/logs/sync-runtime.log" 2>&1; then
    echo "[start-all] sync-runtime failed (see $RUNTIME/logs/sync-runtime.log); refusing start" >&2
    exit 1
  fi
fi
# RPM_PAUSED mirror: the hammer polls the sentinel file every 5s, but a pause
# exported only through .runtime/env (e.g. `RPM_PAUSED=1 ./start-all.sh`) must
# also create the file so it survives this shell and is visible in status.
if [[ -e "$RUNTIME/RPM_PAUSED" ]]; then
  export RPM_PAUSED=1
elif [[ "${RPM_PAUSED:-}" == "1" || "${RPM_PAUSED:-}" == "true" ]]; then
  printf 'paused_at=%s reason=start-all:RPM_PAUSED=%s\n' "$(date -Is)" "$RPM_PAUSED" >"$RUNTIME/RPM_PAUSED"
fi

if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "past deadline 2026-12-13 Asia/Tokyo; refusing start" >&2
  exit 0
fi

pid_matches() {
  local pid="${1:-}" marker="${2:-}"
  [[ -n "$pid" && -n "$marker" && -d "/proc/$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local cmdline
  cmdline=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
  [[ "$cmdline" == *"$marker"* ]]
}

alive() { pid_matches "${1:-}" "${2:-}"; }

start_tailscale_keepalive() {
  command -v tailscale >/dev/null 2>&1 || return 0
  local ts_script="$RUNTIME/tailscale-keepalive.sh"
  [[ -f "$ts_script" ]] || ts_script="$ROOT/scripts/continuous/tailscale-keepalive.sh"
  [[ -f "$ts_script" ]] || return 0

  local pidfile="$RUNTIME/workers/tailscale-keepalive.pid"
  local pid=""
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_matches "$pid" "tailscale-keepalive.sh"; then
      echo "[start-all] tailscale keepalive already running pid=$pid"
      return 0
    fi
  fi
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    echo "[start-all] tailscale present but sudo -n unavailable; keepalive not started"
    return 0
  fi
  local log="$RUNTIME/logs/tailscale-keepalive.out"
  if [[ -e "$log" && ! -w "$log" ]]; then
    chmod u+w "$log" 2>/dev/null || true
    [[ -w "$log" ]] || log="$log.alternate"
  fi
  nohup bash "$ts_script" >>"$log" 2>&1 &
  echo $! >"$pidfile"
  echo "[start-all] tailscale_keepalive_pid=$(cat "$pidfile") log=$log"
}

# build mingyue if missing
if [[ ! -x "$ROOT/target/release/mingyue" ]]; then
  echo "[start-all] building mingyue release..."
  cargo build --release -p mingyue-server --bin mingyue >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || true
fi

start_tailscale_keepalive || true

if [[ -f "$RUNTIME/supervisor.pid" ]]; then
  sup_pid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
  if alive "$sup_pid" "supervisor.sh"; then
    echo "[start-all] supervisor already running pid=$sup_pid"
    exit 0
  fi
  rm -f "$RUNTIME/supervisor.pid" 2>/dev/null || true
fi

# Prefer the durable supervisor so a stale .runtime copy can never pin old code.
SUP="$ROOT/scripts/continuous/supervisor.sh"
[[ -f "$SUP" ]] || SUP="$RUNTIME/supervisor.sh"
sup_log="$RUNTIME/logs/supervisor.log"
if [[ -e "$sup_log" && ! -w "$sup_log" ]]; then
  chmod u+w "$sup_log" 2>/dev/null || true
  [[ -w "$sup_log" ]] || sup_log="$sup_log.alternate"
fi
nohup bash "$SUP" >>"$sup_log" 2>&1 &
echo $! >"$RUNTIME/supervisor.pid"
# The supervisor rewrites supervisor.pid with its own $$; wait for that so the
# reported pid is the real one instead of a fixed sleep's stale child pid.
for _ in 1 2 3 4 5 6 7 8 9 10; do
  spid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
  if [[ -n "$spid" ]] && pid_matches "$spid" "supervisor.sh"; then break; fi
  sleep 1
done
echo "[start-all] supervisor_pid=$(cat "$RUNTIME/supervisor.pid") log=$sup_log"
echo "[start-all] rpm_paused=$(whale_rpm_paused && echo 1 || echo 0)"
# nudge status
python3 "$(if [[ -f "$ROOT/scripts/continuous/write-status.py" ]]; then printf '%s' "$ROOT/scripts/continuous/write-status.py"; else printf '%s' "$RUNTIME/write-status.py"; fi)" >/dev/null 2>&1 || true
