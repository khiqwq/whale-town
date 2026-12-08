#!/usr/bin/env bash
# Idempotent launcher for WHA-1 continuous run until 2026-12-13 Asia/Tokyo.
set -euo pipefail
SELF="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)/$(basename -- "$0")"
ROOT="${WHALE_ROOT:-$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)}"
RUNTIME="$ROOT/.runtime"
export WHALE_ROOT="$ROOT"
cd "$ROOT"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

# Neutralize a malformed inherited GIT_CONFIG_COUNT/GIT_CONFIG_KEY_n env
# (harness exports GIT_CONFIG_COUNT=1 without GIT_CONFIG_KEY_0, which breaks
# every git command) before anything else runs git.
if [[ -f "$ROOT/scripts/continuous/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$ROOT/scripts/continuous/git-env.sh"
else
  unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS 2>/dev/null || true
  export GIT_TERMINAL_PROMPT=0
  export GIT_OPTIONAL_LOCKS="${GIT_OPTIONAL_LOCKS:-0}"
fi

if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "past deadline 2026-12-13 Asia/Tokyo; refusing start" >&2
  exit 0
fi

# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access

# dsh only accepts FEEDBACK_ONLY|DISABLED; normalize every spelling and export
# it so the supervisor and every child dsh worker inherit a valid value.
case "${DSH_TELEMETRY_MODE:-}" in
  OFF|off|0|false|""|DISABLED|disabled) DSH_TELEMETRY_MODE=DISABLED ;;
  FEEDBACK_ONLY|feedback_only|1|true|ON|on) DSH_TELEMETRY_MODE=FEEDBACK_ONLY ;;
  *) DSH_TELEMETRY_MODE=DISABLED ;;
esac
export DSH_TELEMETRY_MODE

pid_matches() {
  local pid="${1:-}" marker="${2:-}"
  [[ -n "$pid" && -n "$marker" && -d "/proc/$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local cmdline
  cmdline=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
  [[ "$cmdline" == *"$marker"* ]]
}

alive() { pid_matches "${1:-}" "${2:-}"; }

# Match by regex (pgrep -f) and ignore this shell and pgrep/pkill helpers.
find_matching_pid() {
  local pattern="${1:-}" me=$$
  [[ -n "$pattern" ]] || return 1
  pgrep -f -- "$pattern" 2>/dev/null | while IFS= read -r p; do
    [[ "$p" == "$me" ]] && continue
    local cmd
    cmd=$(tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null) || continue
    [[ "$cmd" == *pgrep* || "$cmd" == *pkill* ]] && continue
    printf '%s\n' "$p"
    break
  done
}

# True if a supervisor process is alive, whether it was launched via
# .runtime/supervisor.sh (cmdline is relative: "bash .runtime/supervisor.sh")
# or via the durable scripts/continuous/supervisor.sh path.
supervisor_running() {
  local sup_pid="${1:-}" stray
  if alive "$sup_pid" "supervisor.sh"; then return 0; fi
  stray=$(find_matching_pid 'supervisor\.sh' | head -n 1 || true)
  if [[ -n "$stray" ]] && alive "$stray" "supervisor.sh"; then
    echo "$stray" >"$RUNTIME/supervisor.pid"
    echo "[start-all] supervisor already running pid=$stray (recovered from cmdline)"
    return 0
  fi
  return 1
}

start_tailscale_keepalive() {
  command -v tailscale >/dev/null 2>&1 || return 0
  local ts_script="$RUNTIME/tailscale-keepalive.sh"
  [[ -f "$ts_script" ]] || ts_script="$ROOT/scripts/continuous/tailscale-keepalive.sh"
  [[ -f "$ts_script" ]] || return 0

  local pidfile="$RUNTIME/workers/tailscale-keepalive.pid"
  local pid="" stray
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_matches "$pid" "tailscale-keepalive.sh"; then
      echo "[start-all] tailscale keepalive already running pid=$pid"
      return 0
    fi
  fi
  # Never start a second keepalive when one is already running as root and its
  # pidfile is missing/unreadable.
  stray=$(find_matching_pid 'tailscale-keepalive\.sh' | head -n 1 || true)
  if [[ -n "$stray" ]] && pid_matches "$stray" "tailscale-keepalive"; then
    echo "$stray" >"$pidfile" 2>/dev/null || true
    echo "[start-all] tailscale keepalive already running pid=$stray (not starting another)"
    return 0
  fi
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    echo "[start-all] tailscale present but sudo -n unavailable; keepalive not started"
    return 0
  fi
  nohup bash "$ts_script" >>"$RUNTIME/logs/tailscale-keepalive.out" 2>&1 &
  echo $! >"$pidfile"
  echo "[start-all] tailscale_keepalive_pid=$(cat "$pidfile")"
}

# Refresh .runtime copies first: the supervisor may be launched from either
# tree, and a stale .runtime/supervisor.sh must never pin old code.  This is
# atomic (tmp + mv) and fails loudly if a required script is missing.
if ! bash "$ROOT/scripts/continuous/sync-runtime.sh"; then
  echo "[start-all] sync-runtime.sh failed; refusing to start stale code" >&2
  exit 1
fi

# Prefer the durable tree; fall back to the freshly synced .runtime copy.
SUPERVISOR="$ROOT/scripts/continuous/supervisor.sh"
[[ -f "$SUPERVISOR" ]] || SUPERVISOR="$RUNTIME/supervisor.sh"
[[ -f "$SUPERVISOR" ]] || { echo "[start-all] supervisor.sh not found" >&2; exit 1; }

# build mingyue if missing
if [[ ! -x "$ROOT/target/release/mingyue" ]]; then
  echo "[start-all] building mingyue release..."
  cargo build --release -p mingyue-server --bin mingyue >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || true
fi

start_tailscale_keepalive || true

if [[ -f "$RUNTIME/supervisor.pid" ]]; then
  sup_pid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
  if supervisor_running "$sup_pid"; then
    echo "[start-all] supervisor already running pid=$(cat "$RUNTIME/supervisor.pid")"
    exit 0
  fi
  rm -f "$RUNTIME/supervisor.pid" 2>/dev/null || true
elif supervisor_running ""; then
  exit 0
fi

# Export the sanitized environment explicitly so the supervisor (and through it
# every worker) starts from a clean git env and a valid telemetry mode.
export WHALE_ROOT DSH_TELEMETRY_MODE DSH_PERMISSION_MODE
unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS 2>/dev/null || true
nohup bash "$SUPERVISOR" >>"$RUNTIME/logs/supervisor.log" 2>&1 &
echo $! >"$RUNTIME/supervisor.pid"
sleep 2
# A second supervisor would exit on the flock; re-check the pidfile after the
# grace period in case an existing one was already holding the lock.
if ! supervisor_running "$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)"; then
  echo "[start-all] warning: supervisor did not survive startup; see $RUNTIME/logs/supervisor.log" >&2
fi
echo "[start-all] supervisor_pid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || echo '?') via $SUPERVISOR"
echo "[start-all] telemetry=$DSH_TELEMETRY_MODE self=$SELF"
# nudge status
python3 - "$RUNTIME/status.json" <<'PY' || true
import json, sys, time
from pathlib import Path
Path(sys.argv[1]).write_text(json.dumps({"ok": True, "phase": "starting", "ts": int(time.time())}))
PY
