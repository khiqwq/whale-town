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

if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "past deadline 2026-12-13 Asia/Tokyo; refusing start" >&2
  exit 0
fi

# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access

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
  if ! command -v tailscale >/dev/null 2>&1; then
    echo "[start-all] tailscale CLI missing; keepalive not started"
    return 0
  fi
  local ts_script="$RUNTIME/tailscale-keepalive.sh"
  [[ -f "$ts_script" ]] || ts_script="$ROOT/scripts/continuous/tailscale-keepalive.sh"
  if [[ ! -f "$ts_script" ]]; then
    echo "[start-all] tailscale keepalive script not found; keepalive not started" >&2
    return 0
  fi

  local pidfile="$RUNTIME/workers/tailscale-keepalive.pid"
  local pid=""
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_matches "$pid" "tailscale-keepalive.sh"; then
      echo "[start-all] tailscale keepalive already running pid=$pid"
      return 0
    fi
    echo "[start-all] stale tailscale keepalive pidfile pid=${pid:-empty}; restarting"
  fi
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    echo "[start-all] tailscale present but sudo -n unavailable; keepalive not started"
    return 0
  fi
  mkdir -p "$(dirname "$pidfile")" 2>/dev/null || true
  local tmp_pidfile="${pidfile}.tmp.$$"
  nohup bash "$ts_script" >>"$RUNTIME/logs/tailscale-keepalive.out" 2>&1 &
  if echo $! >"$tmp_pidfile" 2>/dev/null; then
    mv -f "$tmp_pidfile" "$pidfile" 2>/dev/null || rm -f "$tmp_pidfile" 2>/dev/null || true
  else
    rm -f "$tmp_pidfile" 2>/dev/null || true
  fi
  # A written pidfile is not proof of life: probe /proc for a bounded window and
  # record the outcome so callers can tell "started" from "died immediately".
  local health="$RUNTIME/logs/tailscale-keepalive.health"
  local kpid
  kpid=$(cat "$pidfile" 2>/dev/null || true)
  local k_ok=0
  for _ in $(seq 1 10); do
    if pid_matches "$kpid" "tailscale-keepalive.sh"; then
      k_ok=1
      break
    fi
    sleep 0.3
  done
  if [[ "$k_ok" -eq 1 ]]; then
    printf '%s alive pid=%s\n' "$(date -Is)" "$kpid" >"$health" 2>/dev/null || true
  else
    printf '%s dead pid=%s (see tailscale-keepalive.out)\n' "$(date -Is)" "${kpid:-none}" >"$health" 2>/dev/null || true
    echo "[start-all] tailscale keepalive failed to stay up (pid=${kpid:-none}); see $RUNTIME/logs/tailscale-keepalive.out" >&2
  fi
  echo "[start-all] tailscale_keepalive_pid=$kpid"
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

nohup "$RUNTIME/supervisor.sh" >>"$RUNTIME/logs/supervisor.log" 2>&1 &
launch_pid=$!
echo "$launch_pid" >"$RUNTIME/supervisor.pid"
# supervisor.sh rewrites supervisor.pid with its own $$ after taking the lock
# (line 24).  Wait until that happens and the pid is alive; a pid that equals
# our $! may be a launcher still starting up, so don't report success on it.
ok=0
for _ in $(seq 1 20); do
  sup_pid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
  if [[ -n "$sup_pid" && "$sup_pid" != "$launch_pid" ]] && alive "$sup_pid" "supervisor.sh"; then
    ok=1
    break
  fi
  if ! kill -0 "$launch_pid" 2>/dev/null && [[ -z "$sup_pid" || "$sup_pid" == "$launch_pid" ]]; then
    break
  fi
  sleep 0.5
done
if [[ "$ok" -ne 1 ]]; then
  echo "[start-all] supervisor failed to start (see $RUNTIME/logs/supervisor.log)" >&2
  exit 1
fi
echo "[start-all] supervisor_pid=$sup_pid"
# nudge status
python3 - <<'PY' >"$RUNTIME/status.json" || true
import json,time,pathlib
p=pathlib.Path('/workspace/whale-town/.runtime/status.json')
print(json.dumps({"ok":True,"phase":"starting","ts":int(time.time())}))
PY
