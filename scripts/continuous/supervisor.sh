#!/usr/bin/env bash
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access
export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-OFF}"
export CODEFLOW_UA="${CODEFLOW_UA:-Mozilla/5.0 (compatible; whale-supervisor/1.0)}"

mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"
echo $$ > "$RUNTIME/supervisor.pid"

N_ANALYZE="${DSH_ANALYZE_WORKERS:-6}"
N_EDIT="${DSH_EDIT_WORKERS:-2}"
export RPM_HAMMER_CONCURRENCY="${RPM_HAMMER_CONCURRENCY:-220}"
export RPM_TARGET="${RPM_TARGET:-5000}"
export RPM_STATS_PATH="$RUNTIME/rpm-stats.json"

alive() { [[ -n "${1:-}" ]] && kill -0 "$1" 2>/dev/null; }

start_bg() {
  local name="$1"; shift
  local pidfile="$RUNTIME/workers/${name}.pid"
  local log="$RUNTIME/logs/${name}.log"
  if [[ -f "$pidfile" ]] && alive "$(cat "$pidfile" 2>/dev/null || true)"; then
    return 0
  fi
  nohup "$@" >>"$log" 2>&1 &
  echo $! >"$pidfile"
}

ensure_mingyue() {
  local bin="$ROOT/target/release/mingyue"
  if [[ ! -x "$bin" ]]; then
    echo "[supervisor] building mingyue..." >>"$RUNTIME/logs/supervisor.log"
    (cd "$ROOT" && cargo build --release -p mingyue-server --bin mingyue) >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || return 0
  fi
  local pidfile="$RUNTIME/mingyue.pid"
  if [[ -f "$pidfile" ]] && alive "$(cat "$pidfile")"; then return 0; fi
  # also detect stray
  if pgrep -f "$bin" >/dev/null 2>&1; then
    pgrep -f "$bin" | head -1 >"$pidfile" || true
    return 0
  fi
  if [[ -x "$bin" ]]; then
    nohup "$bin" --live --no-browser >>"$RUNTIME/logs/mingyue.log" 2>&1 &
    echo $! >"$pidfile"
  fi
}

ensure_workers() {
  local i=0
  while [[ $i -lt $N_ANALYZE ]]; do
    start_bg "dsh-analyze-$i" bash "$RUNTIME/dsh-worker-loop.sh" "a$i" analyze
    i=$((i+1))
  done
  i=0
  while [[ $i -lt $N_EDIT ]]; do
    start_bg "dsh-edit-$i" bash "$RUNTIME/dsh-worker-loop.sh" "e$i" edit
    i=$((i+1))
  done
  start_bg rpm-hammer python3 "$RUNTIME/rpm-hammer.py"
  start_bg git-sync bash "$RUNTIME/git-sync-loop.sh"
}

echo "$(date -Is) supervisor start n_analyze=$N_ANALYZE n_edit=$N_EDIT hammer=$RPM_HAMMER_CONCURRENCY" >>"$RUNTIME/logs/supervisor.log"
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    python3 "$RUNTIME/write-status.py" >/dev/null || true
    echo "$(date -Is) deadline reached; stopping" >>"$RUNTIME/logs/supervisor.log"
    bash "$RUNTIME/stop-all.sh" || true
    exit 0
  fi
  ensure_mingyue || true
  ensure_workers || true
  python3 "$RUNTIME/write-status.py" >/dev/null || true
  sleep 20
done
