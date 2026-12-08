#!/usr/bin/env bash
# Durable, idempotent supervisor for the WHA-1 continuous run.
# - single-instance flock (no duplicate supervisors after a crash)
# - PID files validated against /proc cmdline (no PID-reuse surprises)
# - bounded log rotation (no multi-hundred-MB worker logs)
# - keeps mingyue + dsh + RPM hammer + git sync + Tailscale keepalive alive
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access
export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-OFF}"
export CODEFLOW_UA="${CODEFLOW_UA:-Mozilla/5.0 (compatible; whale-supervisor/2.0)}"
umask 022

mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees" "$RUNTIME/rpm"

# One supervisor per runtime directory. The lock is held for the process lifetime.
exec 9>"$RUNTIME/supervisor.lock"
if ! flock -n 9; then
  echo "[supervisor] another supervisor holds $RUNTIME/supervisor.lock; exiting" >&2
  exit 0
fi
echo $$ > "$RUNTIME/supervisor.pid"

N_ANALYZE="${DSH_ANALYZE_WORKERS:-3}"
N_EDIT="${DSH_EDIT_WORKERS:-2}"
export RPM_HAMMER_CONCURRENCY="${RPM_HAMMER_CONCURRENCY:-220}"
export RPM_TARGET="${RPM_TARGET:-5000}"
export RPM_STATS_PATH="$RUNTIME/rpm-stats.json"

alive() { [[ -n "${1:-}" ]] && kill -0 "$1" 2>/dev/null; }

cmdline() {
  [[ -r "/proc/$1/cmdline" ]] || return 1
  tr '\0' ' ' <"/proc/$1/cmdline" 2>/dev/null || true
}

pid_ok() {
  local pid="${1:-}" needle="${2:-}"
  alive "$pid" || return 1
  local cmd
  cmd=$(cmdline "$pid") || return 1
  [[ -n "$cmd" ]] || return 1
  [[ -z "$needle" ]] || [[ "$cmd" == *"$needle"* ]]
}

rotate_log() {
  local log="$1" limit="${2:-8388608}"
  local size
  size=$(stat -c%s "$log" 2>/dev/null || echo 0)
  if [[ "$size" -gt "$limit" ]]; then
    mv -f "$log" "$log.1" 2>/dev/null || true
  fi
}

start_bg() {
  local name="$1" needle="$2"; shift 2
  local pidfile="$RUNTIME/workers/${name}.pid"
  local log="$RUNTIME/logs/${name}.log"
  if [[ -f "$pidfile" ]]; then
    local pid
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_ok "$pid" "$needle"; then
      return 0
    fi
    rm -f "$pidfile"
  fi
  rotate_log "$log"
  nohup "$@" >>"$log" 2>&1 &
  echo $! >"$pidfile"
}

ensure_mingyue() {
  local bin="$ROOT/target/release/mingyue"
  local pidfile="$RUNTIME/mingyue.pid"
  if [[ -f "$pidfile" ]] && pid_ok "$(cat "$pidfile" 2>/dev/null || true)" "target/release/mingyue"; then
    return 0
  fi
  if [[ ! -x "$bin" ]]; then
    rotate_log "$RUNTIME/logs/build-mingyue.log"
    echo "[supervisor] building mingyue..." >>"$RUNTIME/logs/supervisor.log"
    (cd "$ROOT" && cargo build --release -p mingyue-server --bin mingyue) >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || return 0
  fi
  if pgrep -f "$bin" >/dev/null 2>&1; then
    pgrep -f "$bin" | head -1 >"$pidfile" || true
    return 0
  fi
  rotate_log "$RUNTIME/logs/mingyue.log"
  nohup "$bin" --live --no-browser >>"$RUNTIME/logs/mingyue.log" 2>&1 &
  echo $! >"$pidfile"
}

ensure_tailscale() {
  local script="$RUNTIME/tailscale-keepalive.sh"
  [[ -x "$script" ]] || script="$ROOT/scripts/continuous/tailscale-keepalive.sh"
  [[ -f "$script" ]] || return 0
  start_bg tailscale-keepalive tailscale-keepalive.sh bash "$script"
}

ensure_workers() {
  local i=0
  while [[ $i -lt $N_ANALYZE ]]; do
    start_bg "dsh-analyze-$i" "dsh-worker-loop.sh" bash "$RUNTIME/dsh-worker-loop.sh" "a$i" analyze
    i=$((i+1))
  done
  i=0
  while [[ $i -lt $N_EDIT ]]; do
    start_bg "dsh-edit-$i" "dsh-worker-loop.sh" bash "$RUNTIME/dsh-worker-loop.sh" "e$i" edit
    i=$((i+1))
  done
  start_bg rpm-hammer rpm-hammer.py python3 "$RUNTIME/rpm-hammer.py"
  start_bg git-sync git-sync-loop.sh bash "$RUNTIME/git-sync-loop.sh"
  ensure_tailscale
}

echo "$(date -Is) supervisor start n_analyze=$N_ANALYZE n_edit=$N_EDIT hammer=$RPM_HAMMER_CONCURRENCY target=$RPM_TARGET" >>"$RUNTIME/logs/supervisor.log"
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    python3 "$RUNTIME/write-status.py" >/dev/null 2>&1 || true
    echo "$(date -Is) deadline reached; stopping" >>"$RUNTIME/logs/supervisor.log"
    bash "$RUNTIME/stop-all.sh" || true
    exit 0
  fi
  ensure_mingyue || true
  ensure_workers || true
  python3 "$RUNTIME/write-status.py" >/dev/null 2>&1 || true
  sleep 20
done
