#!/usr/bin/env bash
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH_EXTRA:-}:$PATH"
export DSH_PERMISSION_MODE=danger-full-access
case "${DSH_TELEMETRY_MODE:-DISABLED}" in
  OFF|off|0|"") export DSH_TELEMETRY_MODE=DISABLED ;;
  *) export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-DISABLED}" ;;
esac
export CODEFLOW_UA="${CODEFLOW_UA:-Mozilla/5.0 (compatible; whale-supervisor/1.0)}"

mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

# Single supervisor only.  Children close fd 8 so the lock is released when
# this process exits even if a worker is still shutting down.
exec 8>"$RUNTIME/supervisor.lock"
if ! flock -n 8; then
  echo "$(date -Is) another supervisor holds $RUNTIME/supervisor.lock; exiting" >>"$RUNTIME/logs/supervisor.log"
  exit 0
fi
echo $$ >"$RUNTIME/supervisor.pid"

N_ANALYZE="${DSH_ANALYZE_WORKERS:-6}"
N_EDIT="${DSH_EDIT_WORKERS:-2}"
export RPM_HAMMER_CONCURRENCY="${RPM_HAMMER_CONCURRENCY:-220}"
export RPM_TARGET="${RPM_TARGET:-5000}"
export RPM_STATS_PATH="$RUNTIME/rpm-stats.json"
export RPM_ADVISORY_DIR="$RUNTIME/rpm"
export RPM_PLAYBOOK_PATH="$ROOT/state/mingyue/playbook.md"
export RPM_FOCUS_PATH="$RUNTIME/dsh-focus.md"

pid_matches() {
  local pid="${1:-}" marker="${2:-}"
  [[ -n "$pid" && -n "$marker" && -d "/proc/$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local cmdline
  cmdline=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
  [[ "$cmdline" == *"$marker"* ]]
}

alive() { pid_matches "${1:-}" "${2:-}"; }

script_path() {
  local name="$1"
  # Prefer the durable tree so a stale .runtime copy can never pin old code.
  if [[ -f "$ROOT/scripts/continuous/$name" ]]; then
    printf '%s' "$ROOT/scripts/continuous/$name"
  else
    printf '%s' "$RUNTIME/$name"
  fi
}

state_get() {
  local file="$1" key="$2" def="${3:-0}" val=""
  if [[ -f "$file" ]]; then
    val=$(sed -n "s/^${key}=//p" "$file" 2>/dev/null | tail -n 1 || true)
  fi
  if [[ ! "$val" =~ ^[0-9]+$ ]]; then val="$def"; fi
  printf '%s' "$val"
}

state_put() {
  local file="$1"; shift
  local tmp="${file}.tmp.$$"
  if printf '%s\n' "$@" >"$tmp" 2>/dev/null; then
    mv -f "$tmp" "$file" 2>/dev/null || rm -f "$tmp" 2>/dev/null || true
  fi
  return 0
}

backoff_delay() {
  local failures="${1:-1}" base="${2:-30}" delay
  [[ "$failures" =~ ^[0-9]+$ ]] || failures=1
  if (( failures < 1 )); then failures=1; fi
  if (( failures > 5 )); then failures=5; fi
  delay=$(( base * (1 << (failures - 1)) ))
  if (( delay > 300 )); then delay=300; fi
  printf '%s' "$delay"
}

# Start a named background worker unless a live process with the expected
# cmdline marker already exists.  Quick repeated exits get exponential backoff.
start_bg() {
  local name="$1" marker="$2"; shift 2
  local pidfile="$RUNTIME/workers/${name}.pid"
  local state="$RUNTIME/workers/${name}.state"
  local log="$RUNTIME/logs/${name}.log"
  local now pid failures last_start next_start delay
  now=$(date +%s)
  pid=""
  if [[ -f "$pidfile" ]]; then pid=$(cat "$pidfile" 2>/dev/null || true); fi
  failures=$(state_get "$state" failures 0)
  last_start=$(state_get "$state" last_start 0)
  next_start=$(state_get "$state" next_start 0)

  if [[ -n "$pid" ]] && pid_matches "$pid" "$marker"; then
    if (( last_start == 0 )); then
      state_put "$state" "failures=0" "last_start=$((now - 3600))" "next_start=0"
    elif (( (failures > 0 || next_start > 0) && now - last_start > 60 )); then
      state_put "$state" "failures=0" "last_start=$last_start" "next_start=0"
    fi
    return 0
  fi

  rm -f "$pidfile" 2>/dev/null || true

  if (( next_start > 0 )); then
    if (( now < next_start )); then return 0; fi
    # Pending backoff elapsed; start with the accumulated failure count.
  elif (( last_start > 0 && now - last_start > 60 )); then
    failures=0
    next_start=0
  elif (( last_start > 0 )); then
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
    echo "[supervisor] $name quick exit; backoff ${delay}s (failures=$failures)" >>"$RUNTIME/logs/supervisor.log"
    return 0
  fi

  nohup "$@" >>"$log" 2>&1 8>&- &
  pid=$!
  echo "$pid" >"$pidfile"
  state_put "$state" "failures=$failures" "last_start=$now" "next_start=0"
}

ensure_mingyue() {
  local bin="$ROOT/target/release/mingyue"
  local pidfile="$RUNTIME/mingyue.pid"
  local state="$RUNTIME/workers/mingyue.state"
  local log="$RUNTIME/logs/mingyue.log"
  local now pid failures last_start next_start delay healthy stray

  if [[ ! -x "$bin" ]]; then
    echo "[supervisor] building mingyue..." >>"$RUNTIME/logs/supervisor.log"
    (cd "$ROOT" && cargo build --release -p mingyue-server --bin mingyue) >>"$RUNTIME/logs/build-mingyue.log" 2>&1 || true
  fi
  [[ -x "$bin" ]] || return 0

  now=$(date +%s)
  pid=""
  if [[ -f "$pidfile" ]]; then pid=$(cat "$pidfile" 2>/dev/null || true); fi
  if [[ -z "$pid" ]] || ! pid_matches "$pid" "target/release/mingyue"; then
    stray=$(pgrep -f "$bin" 2>/dev/null | head -n 1 || true)
    if [[ -n "$stray" ]]; then
      pid="$stray"
      echo "$pid" >"$pidfile"
    fi
  fi

  failures=$(state_get "$state" failures 0)
  last_start=$(state_get "$state" last_start 0)
  next_start=$(state_get "$state" next_start 0)

  if [[ -n "$pid" ]] && pid_matches "$pid" "target/release/mingyue"; then
    if (( last_start == 0 )); then
      last_start=$(( now - 3600 ))
      state_put "$state" "failures=0" "last_start=$last_start" "next_start=0"
    fi

    healthy=0
    if command -v curl >/dev/null 2>&1; then
      if curl --max-time 3 -fsS http://127.0.0.1:8787/ >/dev/null 2>&1; then
        healthy=1
      fi
    else
      healthy=1
    fi

    if (( healthy == 1 )); then
      if (( failures > 0 || next_start > 0 )); then
        state_put "$state" "failures=0" "last_start=$last_start" "next_start=0"
      fi
      return 0
    fi

    # Give a fresh process time to bind before treating a probe as fatal.
    if (( now - last_start < 60 )); then
      echo "[supervisor] mingyue health probe failed during startup grace" >>"$RUNTIME/logs/supervisor.log"
      return 0
    fi

    if (( next_start > now )); then return 0; fi
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
    echo "[supervisor] mingyue unhealthy; restart in ${delay}s (failures=$failures)" >>"$RUNTIME/logs/supervisor.log"
    kill "$pid" 2>/dev/null || true
    sleep 1
    kill -9 "$pid" 2>/dev/null || true
    rm -f "$pidfile" 2>/dev/null || true
    return 0
  fi

  # Not running (or pid was reused by an unrelated process).
  if (( next_start > now )); then return 0; fi
  if (( last_start > 0 && now - last_start > 60 )); then
    failures=0
    next_start=0
  elif (( next_start == 0 && last_start > 0 )); then
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
    echo "[supervisor] mingyue quick exit; backoff ${delay}s (failures=$failures)" >>"$RUNTIME/logs/supervisor.log"
    return 0
  fi

  nohup "$bin" --live --no-browser >>"$log" 2>&1 8>&- &
  pid=$!
  echo "$pid" >"$pidfile"
  state_put "$state" "failures=$failures" "last_start=$now" "next_start=0"
  echo "[supervisor] started mingyue pid=$pid" >>"$RUNTIME/logs/supervisor.log"
}

ensure_tailscale() {
  command -v tailscale >/dev/null 2>&1 || return 0
  local ts_script pidfile pid
  ts_script=$(script_path tailscale-keepalive.sh)
  [[ -f "$ts_script" ]] || return 0
  pidfile="$RUNTIME/workers/tailscale-keepalive.pid"
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_matches "$pid" "tailscale-keepalive.sh"; then return 0; fi
  fi
  # The keepalive may need sudo for up/serve/daemon restart; don't start it
  # where sudo would prompt interactively.
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    echo "[supervisor] tailscale present but sudo -n unavailable; keepalive not started" >>"$RUNTIME/logs/supervisor.log"
    return 0
  fi
  start_bg "tailscale-keepalive" "tailscale-keepalive.sh" bash "$ts_script"
}

ensure_workers() {
  local i=0 dsh rpm git
  dsh=$(script_path dsh-worker-loop.sh)
  rpm=$(script_path rpm-hammer.py)
  git=$(script_path git-sync-loop.sh)
  while [[ $i -lt $N_ANALYZE ]]; do
    start_bg "dsh-analyze-$i" "dsh-worker-loop.sh" bash "$dsh" "a$i" analyze
    i=$((i+1))
  done
  i=0
  while [[ $i -lt $N_EDIT ]]; do
    start_bg "dsh-edit-$i" "dsh-worker-loop.sh" bash "$dsh" "e$i" edit
    i=$((i+1))
  done
  start_bg rpm-hammer "rpm-hammer.py" python3 "$rpm"
  start_bg git-sync "git-sync-loop.sh" bash "$git"
}

echo "$(date -Is) supervisor start n_analyze=$N_ANALYZE n_edit=$N_EDIT hammer=$RPM_HAMMER_CONCURRENCY" >>"$RUNTIME/logs/supervisor.log"
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    python3 "$(script_path write-status.py)" >/dev/null || true
    echo "$(date -Is) deadline reached; stopping" >>"$RUNTIME/logs/supervisor.log"
    bash "$(script_path stop-all.sh)" || true
    exit 0
  fi
  ensure_mingyue || true
  ensure_tailscale || true
  ensure_workers || true
  python3 "$(script_path write-status.py)" >/dev/null || true
  sleep 20
done
