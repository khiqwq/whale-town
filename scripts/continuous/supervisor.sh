#!/usr/bin/env bash
# WHA-1 supervisor: 20s cycle, single instance (flock), restarts any worker
# whose pid/cmdline no longer validates.
#
# Safety rules:
#  * Never crash on unset variables (env-lib.sh + ${X:-default} everywhere).
#  * Only ever signals processes whose /proc/<pid>/cmdline contains a script
#    path under $ROOT/scripts/continuous or $RUNTIME, and that are not one of
#    this supervisor's live workers.
#  * Never touches interactive `dsh` agents (their cmdline has no
#    dsh-worker-loop.sh), the sandbox supervisor ("sand-supervisor") or any
#    "dsh"-named harness helper.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/env-lib.sh" ]]; then
  source "$ROOT/scripts/continuous/env-lib.sh"
else
  source "$RUNTIME/env-lib.sh"
fi
whale_load_env "$ROOT"
export DSH_PERMISSION_MODE="${DSH_PERMISSION_MODE:-danger-full-access}"
<<<<<<< HEAD
# A bare `export DSH_RETRY_ON_ERROR` (unset upstream) yields an EMPTY value that
# every worker inherits; dsh-worker-loop.sh tests it with `!= 0`, so empty used
# to mean "never retry a transient model error".  Pin the documented default.
export DSH_RETRY_ON_ERROR="${DSH_RETRY_ON_ERROR:-1}"
=======
>>>>>>> wha1/we1

mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

# Single supervisor only.  Children close fd 8 so the lock is released when
# this process exits even if a worker is still shutting down.
exec 8>"$RUNTIME/supervisor.lock"
if ! flock -n 8; then
  echo "$(date -Is) another supervisor holds $RUNTIME/supervisor.lock; exiting" >>"$RUNTIME/logs/supervisor.log"
  exit 0
fi
# We own the lock: a pidfile left by a dead/replaced supervisor is stale and
# would make start-all/status point at the wrong process.
if [[ -f "$RUNTIME/supervisor.pid" ]]; then
  old_pid=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
  if [[ "$old_pid" != "$$" ]] && ! { [[ "$old_pid" =~ ^[0-9]+$ ]] && kill -0 "$old_pid" 2>/dev/null; }; then
    rm -f "$RUNTIME/supervisor.pid" 2>/dev/null || true
  fi
fi
echo $$ >"$RUNTIME/supervisor.pid"

N_ANALYZE="${DSH_ANALYZE_WORKERS:-6}"
N_EDIT="${DSH_EDIT_WORKERS:-2}"
export RPM_HAMMER_CONCURRENCY="${RPM_HAMMER_CONCURRENCY:-220}"
export RPM_TARGET="${RPM_TARGET:-5000}"
export RPM_STATS_PATH="${RPM_STATS_PATH:-$RUNTIME/rpm-stats.json}"
export RPM_INSIGHTS_PATH="${RPM_INSIGHTS_PATH:-$RUNTIME/rpm-insights.json}"
export RPM_ADVISORY_DIR="${RPM_ADVISORY_DIR:-$RUNTIME/rpm}"
export RPM_PLAYBOOK_PATH="${RPM_PLAYBOOK_PATH:-$ROOT/state/mingyue/playbook.md}"
export RPM_FOCUS_PATH="${RPM_FOCUS_PATH:-$RUNTIME/dsh-focus.md}"
<<<<<<< HEAD
# Global bound on worker CodeFlow consults (one request per consult).  A dsh
# worker can spawn subagents and every respawned loop consults again, so
# without a fleet-wide ceiling "unlimited subagents" means unbounded CodeFlow
# spend.  Workers skip consults at the cap; 0 disables the cap.
export DSH_CONSULT_MAX_TOTAL="${DSH_CONSULT_MAX_TOTAL:-5000}"
=======
>>>>>>> wha1/we1
# RPM_PAUSED mirror: the hammer polls the sentinel file every 5s, but a pause
# exported only through .runtime/env (e.g. `RPM_PAUSED=1 ./start-all.sh`) must
# also create the file so it survives this shell and is visible in status.
if [[ -e "$RUNTIME/RPM_PAUSED" ]]; then
  export RPM_PAUSED=1
elif [[ "${RPM_PAUSED:-}" == "1" || "${RPM_PAUSED:-}" == "true" ]]; then
  printf 'paused_at=%s reason=supervisor:RPM_PAUSED=%s\n' "$(date -Is)" "$RPM_PAUSED" >"$RUNTIME/RPM_PAUSED"
fi
SELF_PID="$$"
STRAY_REAP="${DSH_STRAY_REAP:-1}"
RPM_QUARTERS="${RPM_HAMMER_QUARTERS:-16}"

LOGF="$RUNTIME/logs/supervisor.log"
logf() {
  local f="$LOGF" tmp
  if [[ -e "$f" && ! -w "$f" ]]; then
    chmod u+w "$f" 2>/dev/null || true
  fi
  if [[ -e "$f" && ! -w "$f" ]]; then
    f="$LOGF.alternate"
    if [[ ! -f "$LOGF.alternate-note" ]]; then
      echo "$(date -Is) supervisor.log not writable; logging to $f" >>"$f" 2>/dev/null || true
      : >"$LOGF.alternate-note" 2>/dev/null || true
    fi
  fi
  printf '%s %s\n' "$(date -Is)" "$*" >>"$f" 2>/dev/null || true
}

# pick a writable log path for a background worker: $log, else $log.alternate
log_target() {
  local log="$1"
  if [[ -e "$log" && ! -w "$log" ]]; then chmod u+w "$log" 2>/dev/null || true; fi
  if [[ ! -e "$log" ]] || [[ -w "$log" ]]; then
    printf '%s' "$log"; return 0
  fi
  printf '%s' "$log.alternate"
}

log_writable() {
  local log="$1"
  if [[ -e "$log" && ! -w "$log" ]]; then return 1; fi
  local dir; dir=$(dirname "$log")
  [[ -w "$dir" ]] || return 1
  return 0
}

pid_matches() {
  local pid="${1:-}" marker="${2:-}"
  [[ -n "$pid" && -n "$marker" && -d "/proc/$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local cmdline
  cmdline=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
  [[ "$cmdline" == *"$marker"* ]]
}

alive() { pid_matches "${1:-}" "${2:-}"; }

# The two accepted spellings of a loop script (durable tree, runtime copy).
loop_paths() {
  local name="$1"
  printf '%s\n%s\n' "$ROOT/scripts/continuous/$name" "$RUNTIME/$name"
}

# All pids whose cmdline contains one of $@ as a substring (self excluded).
pids_with_cmd() {
  local marker pid cmdline
  for pid in /proc/[0-9]*; do
    pid="${pid#/proc/}"
    [[ "$pid" == "$SELF_PID" ]] && continue
    # A process can exit between the glob and the read; redirect the whole
    # group so the supervisor log never fills with /proc/<pid>/cmdline noise.
    cmdline=$({ tr '\0' ' ' <"/proc/$pid/cmdline"; } 2>/dev/null) || continue
    [[ -n "$cmdline" ]] || continue
    # Never touch the sandbox/harness supervisor tree.
    [[ "$cmdline" == *sand-supervisor* ]] && continue
    for marker in "$@"; do
      [[ -n "$marker" ]] || continue
      if [[ "$cmdline" == *"$marker"* ]]; then
        printf '%s\n' "$pid"
        break
      fi
    done
  done
}

# Is $1 one of this supervisor's live workers (by pid file or descendant)?
is_supervised() {
  local pid="$1" f p
  [[ -n "$pid" ]] || return 1
  if [[ -f "$RUNTIME/supervisor.pid" ]]; then
    p=$(cat "$RUNTIME/supervisor.pid" 2>/dev/null || true)
    [[ "$p" == "$SELF_PID" ]] || return 1
  fi
  for f in "$RUNTIME"/workers/*.pid; do
    [[ -f "$f" ]] || continue
    p=$(cat "$f" 2>/dev/null || true)
    if [[ "$p" == "$pid" ]]; then return 0; fi
  done
  # Descendant of this supervisor?  (children close fd 8 but stay in our tree
  # until they are re-parented; ppid check covers the normal case)
  p=$(awk '{print $4}' "/proc/$pid/stat" 2>/dev/null || true)
  if [[ "$p" == "$SELF_PID" ]]; then return 0; fi
  return 1
}

# Recursively terminate a pid and its descendants (e.g. the `dsh` child of a
# worker loop).  SIGTERM first, then SIGKILL after a short grace period.
kill_tree() {
  local pid="$1" child i
  [[ -n "$pid" && "$pid" =~ ^[0-9]+$ ]] || return 0
  [[ "$pid" == "$SELF_PID" || "$pid" == "1" ]] && return 0
  for child in $(pgrep -P "$pid" 2>/dev/null || true); do
    kill_tree "$child"
  done
  kill -TERM "$pid" 2>/dev/null || true
  for i in 1 2 3 4 5 6 7 8 9 10; do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.2
  done
  kill -KILL "$pid" 2>/dev/null || true
  return 0
}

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

# Recover the pid of an already-running instance of a loop script (e.g. after
# the supervisor itself was restarted and pid files were lost).  Prints the
# pid or nothing.
recover_pid() {
  local marker="$1" pid
  while IFS= read -r pid; do
    [[ -n "$pid" ]] || continue
    printf '%s' "$pid"
    return 0
  done < <(pids_with_cmd "$marker")
  return 0
}

# Start a named background worker unless a live process with the expected
# cmdline marker already exists.  Quick repeated exits get exponential backoff.
# Extra arguments after `--` are passed to the child.
start_bg() {
  local name="$1" marker="$2"; shift 2
  local pidfile="$RUNTIME/workers/${name}.pid"
  local state="$RUNTIME/workers/${name}.state"
  local log="$RUNTIME/logs/${name}.log"
  local now pid failures last_start next_start delay target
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

  # Lost pid file / stale pid: adopt a running instance whose cmdline matches
  # the exact marker (never a bare "dsh-worker-loop.sh" substring, which would
  # make every worker adopt the same pid).
  if [[ -z "$pid" || ! -d "/proc/$pid" ]]; then
    local found
    found=$(recover_pid "$marker")
    if [[ -n "$found" ]] && pid_matches "$found" "$marker"; then
      echo "$found" >"$pidfile"
      logf "[supervisor] $name already running pid=$found (recovered from cmdline)"
      if (( last_start == 0 )); then
        state_put "$state" "failures=0" "last_start=$((now - 3600))" "next_start=0"
      fi
      return 0
    fi
  fi

  rm -f "$pidfile" 2>/dev/null || true

<<<<<<< HEAD
  # dsh worker slots: a quick exit is a crash on the current script revision,
  # not a transient.  Park the slot after DSH_REV_MAX_FAIL such exits instead
  # of respawning it forever (see rev_fail_count).
  local rev="" rev_n=0
  if [[ "$name" == dsh-* ]]; then
    rev=$(dsh_rev)
    rev_n=$(rev_fail_count "$name" "$rev")
    if (( DSH_REV_MAX_FAIL > 0 && rev_n >= DSH_REV_MAX_FAIL )); then
      if [[ "$REV_PARKED" != *" $name:$rev "* ]]; then
        logf "[supervisor] $name parked after $rev_n quick exits on rev $rev (fix dsh-worker-loop.sh; edit bumps the revision)"
        REV_PARKED="$REV_PARKED $name:$rev "
      fi
      return 0
    fi
  fi

=======
>>>>>>> wha1/we1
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
<<<<<<< HEAD
    if [[ -n "$rev" ]]; then rev_fail_bump "$name" "$rev"; fi
=======
>>>>>>> wha1/we1
    logf "[supervisor] $name quick exit; backoff ${delay}s (failures=$failures)"
    return 0
  fi

  target=$(log_target "$log")
  if [[ "$target" != "$log" ]]; then
    logf "[supervisor] $log not writable; $name logging to $target"
  fi
  if ! log_writable "$target"; then
    logf "[supervisor] $name: no writable log ($target); not starting"
    return 0
  fi
  nohup "$@" >>"$target" 2>&1 8>&- 9>&- &
  pid=$!
  echo "$pid" >"$pidfile"
  state_put "$state" "failures=$failures" "last_start=$now" "next_start=0"
  return 0
}

ensure_mingyue() {
  local bin="$ROOT/target/release/mingyue"
  local pidfile="$RUNTIME/mingyue.pid"
  local state="$RUNTIME/workers/mingyue.state"
  local log="$RUNTIME/logs/mingyue.log"
  local now pid failures last_start next_start delay healthy stray target

  if [[ ! -x "$bin" ]]; then
    logf "[supervisor] building mingyue..."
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
      logf "[supervisor] mingyue health probe failed during startup grace"
      return 0
    fi

    if (( next_start > now )); then return 0; fi
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
    logf "[supervisor] mingyue unhealthy; restart in ${delay}s (failures=$failures)"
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
    logf "[supervisor] mingyue quick exit; backoff ${delay}s (failures=$failures)"
    return 0
  fi

  target=$(log_target "$log")
  if ! log_writable "$target"; then
    logf "[supervisor] mingyue: no writable log ($target); not starting"
    return 0
  fi
  nohup "$bin" --live --no-browser >>"$target" 2>&1 8>&- 9>&- &
  pid=$!
  echo "$pid" >"$pidfile"
  state_put "$state" "failures=$failures" "last_start=$now" "next_start=0"
  logf "[supervisor] started mingyue pid=$pid"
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
    logf "[supervisor] tailscale present but sudo -n unavailable; keepalive not started"
    return 0
  fi
  start_bg "tailscale-keepalive" "$ts_script" bash "$ts_script"
}

# Durable dsh browser UI on 127.0.0.1:8788 (exposed on the tailnet by the
# keepalive's TCP forward on 8788).  The loop itself restarts dsh web.
ensure_dsh_web() {
  command -v dsh >/dev/null 2>&1 || return 0
  local web_script
  web_script=$(script_path dsh-web.sh)
  [[ -f "$web_script" ]] || return 0
  start_bg "dsh-web" "dsh-web.sh" bash "$web_script"
}

# Pause-aware RPM hammer.  While $RUNTIME/RPM_PAUSED exists (or RPM_PAUSED=1)
# the hammer is not (re)started; the pause is logged once per quarter-hour and
# again on resume, not every cycle.
RPM_PAUSE_LAST=0
RPM_PAUSE_STATE=""
ensure_rpm_hammer() {
  local rpm pidfile pid now
  rpm=$(script_path rpm-hammer.py)
  pidfile="$RUNTIME/workers/rpm-hammer.pid"
  now=$(date +%s)
  if whale_rpm_paused; then
    if [[ "$RPM_PAUSE_STATE" != "paused" ]]; then
      logf "[supervisor] RPM hammer paused ($RUNTIME/RPM_PAUSED); not starting"
      RPM_PAUSE_STATE="paused"
      RPM_PAUSE_LAST=$now
    elif (( now - RPM_PAUSE_LAST >= RPM_QUARTERS * 60 )); then
      logf "[supervisor] RPM hammer still paused ($RUNTIME/RPM_PAUSED)"
      RPM_PAUSE_LAST=$now
    fi
    pid=""
    if [[ -f "$pidfile" ]]; then pid=$(cat "$pidfile" 2>/dev/null || true); fi
    if [[ -n "$pid" ]] && pid_matches "$pid" "rpm-hammer.py"; then
      logf "[supervisor] stopping rpm-hammer pid=$pid: paused"
      kill_tree "$pid"
    fi
    rm -f "$pidfile" 2>/dev/null || true
    return 0
  fi
  if [[ "$RPM_PAUSE_STATE" == "paused" ]]; then
    logf "[supervisor] RPM hammer resumed (no $RUNTIME/RPM_PAUSED)"
    RPM_PAUSE_STATE=""
  fi
  start_bg rpm-hammer "$rpm" python3 "$rpm"
}

# dsh needs a model credential.  Without it every run dies instantly with
# MISSING_CREDENTIAL: the supervisor would restart it forever and the logs fill
# with spin.  Detect it once per cycle and pause spawning until it is fixed.
DSH_CRED_MISSING_LOGGED=0
dsh_credential_ok() {
  [[ -n "${CODEFLOW_API_KEY:-}${OPENAI_API_KEY:-}" ]] && return 0
  local home="${DSH_HOME:-$HOME/.dsh}"
  if command -v grep >/dev/null 2>&1 && grep -rls "CODEFLOW_API_KEY" "$home/storages" "$home/profiles" 2>/dev/null | grep -q .; then
    return 0
  fi
  return 1
<<<<<<< HEAD
=======
}

# ---------------------------------------------------------------------------
# Wait-for-work gate (we1)
# ---------------------------------------------------------------------------
# A dsh run costs one model turn and ~20k prompt tokens.  Spawning it when the
# insight queue is empty only produces "答完即丢" spin (and 空转 when the model
# answers something that was already settled).  Before starting any worker the
# supervisor asks rpm-consumer.py --peek whether *this* worker could claim work
# right now, and skips the start otherwise.  A worker whose pid exists is busy
# or sleeping on its own, so it is never gated.
DSH_GATE_LOGGED=""
worker_should_start() {
  local wid="$1" pidfile="$RUNTIME/workers/$2.pid" consumer pid out rc
  [[ "${DSH_GATE:-1}" == "1" ]] || return 0
  consumer=$(script_path rpm-consumer.py)
  [[ -f "$consumer" ]] || return 0
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    if pid_matches "$pid" "dsh-worker-loop.sh $wid"; then return 1; fi
  fi
  out=$(timeout 15 env WHALE_ROOT="$ROOT" DSH_ANALYZE_WORKERS="$N_ANALYZE" \
    DSH_EDIT_WORKERS="$N_EDIT" python3 "$consumer" --peek --wid "$wid" --json 2>/dev/null) || rc=$?
  rc=${rc:-0}
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    # Never let a broken peek stall the pipeline: fall back to starting.
    return 0
  fi
  local claimable waiters
  claimable=$(printf '%s' "$out" | grep -o '"claimable": *[0-9]*' | grep -o '[0-9]*$' | head -n 1)
  # waiters is a JSON array; count its elements (1 for "[]" == 0).
  waiters=$(printf '%s' "$out" | grep -o '"waiters": *\[[^]]*\]' | grep -o '"' | wc -l)
  waiters=$(( waiters / 2 ))
  claimable=${claimable:-0}
  waiters=${waiters:-0}
  if (( claimable > 0 && waiters > 0 )); then
    # Another worker already holds a claim on the only claimable insight(s).
    return 1
  fi
  if (( claimable > 0 )); then
    DSH_GATE_LOGGED=""
    return 0
  fi
  if [[ "$DSH_GATE_LOGGED" != "idle" ]]; then
    logf "[supervisor] no claimable insight; dsh workers wait (no request spent)"
    DSH_GATE_LOGGED="idle"
  fi
  return 1
>>>>>>> wha1/we1
}

ensure_workers() {
  local i=0 dsh git wid
  dsh=$(script_path dsh-worker-loop.sh)
  git=$(script_path git-sync-loop.sh)
  if ! dsh_credential_ok; then
    if (( DSH_CRED_MISSING_LOGGED == 0 )); then
      logf "[supervisor] dsh model credential missing (CODEFLOW_API_KEY); not spawning dsh workers"
      DSH_CRED_MISSING_LOGGED=1
    fi
    # Loops started by an older supervisor (e.g. from the main workspace) would
    # otherwise keep idling/erroring forever; they are ours to stop.
    local stale
    stale=$(pids_with_cmd "$ROOT/scripts/continuous/dsh-worker-loop.sh" "$RUNTIME/dsh-worker-loop.sh" | tr '\n' ' ')
    if [[ -n "${stale// /}" ]]; then
      logf "[supervisor] stopping stale dsh worker loops (no credential): $stale"
      for wid_pid in $stale; do kill_tree "$wid_pid"; done
      rm -f "$RUNTIME"/workers/dsh-*.pid 2>/dev/null || true
    fi
    ensure_rpm_hammer
    start_bg git-sync "$git" bash "$git"
    if [[ -f "$ROOT/scripts/continuous/taskboard.py" ]]; then
      timeout 20 python3 "$ROOT/scripts/continuous/taskboard.py" --once >>"$RUNTIME/logs/taskboard.log" 2>&1 || true
    fi
    return 0
  fi
  DSH_CRED_MISSING_LOGGED=0
<<<<<<< HEAD
  while [[ $i -lt $N_ANALYZE ]]; do
    wid="a$i"
    start_bg "dsh-analyze-$i" "$dsh $wid" bash "$dsh" "$wid" analyze "$RUNTIME/logs/dsh-worker-$wid.log"
=======
  # we1: wait-for-work gate (DSH_GATE=1).  A dsh run costs a model turn, so a
  # worker is only spawned when rpm-consumer.py --peek says it could claim
  # work right now; a live worker is never gated.  DSH_GATE=0 restores main's
  # "always start the loop" behaviour (the loop itself still idles when it
  # finds nothing, so this only avoids a needless process start).
  while [[ $i -lt $N_ANALYZE ]]; do
    wid="a$i"
    if worker_should_start "$wid" "dsh-analyze-$i"; then
      start_bg "dsh-analyze-$i" "$dsh $wid" bash "$dsh" "$wid" analyze "$RUNTIME/logs/dsh-worker-$wid.log"
    fi
>>>>>>> wha1/we1
    i=$((i+1))
  done
  i=0
  while [[ $i -lt $N_EDIT ]]; do
    wid="e$i"
<<<<<<< HEAD
    start_bg "dsh-edit-$i" "$dsh $wid" bash "$dsh" "$wid" edit "$RUNTIME/logs/dsh-worker-$wid.log"
=======
    if worker_should_start "$wid" "dsh-edit-$i"; then
      start_bg "dsh-edit-$i" "$dsh $wid" bash "$dsh" "$wid" edit "$RUNTIME/logs/dsh-worker-$wid.log"
    fi
>>>>>>> wha1/we1
    i=$((i+1))
  done
  ensure_rpm_hammer
  start_bg git-sync "$git" bash "$git"
  # Consume newly persisted answers into the reviewed task queue (cheap,
  # bounded, atomic; a failure must never stop the cycle).
  if [[ -f "$ROOT/scripts/continuous/taskboard.py" ]]; then
    timeout 20 python3 "$ROOT/scripts/continuous/taskboard.py" --once >>"$RUNTIME/logs/taskboard.log" 2>&1 || true
  fi
}

# Kill worker loops (and their dsh children) that are not supervised by us.
# A process qualifies only if its cmdline contains
#   $ROOT/scripts/continuous/dsh-worker-loop.sh  or  $RUNTIME/dsh-worker-loop.sh
# and it is not one of our live workers (pid files / our descendants).
# True if pid (or an ancestor within 4 hops) is a live supervised worker loop.
is_worker_descendant() {
  # Walk a generous number of hops: a worker loop -> `timeout` -> dsh -> node
  # helper can be 4+ levels deep; the walk stops at init/pid 1 anyway.
  local pid="$1" hop=0
  while [[ -n "$pid" && "$pid" =~ ^[0-9]+$ ]] && (( pid > 1 && hop < 16 )); do
    if is_supervised "$pid"; then return 0; fi
    pid=$(awk '{print $4}' "/proc/$pid/stat" 2>/dev/null || true)
    hop=$(( hop + 1 ))
  done
  return 1
}

reap_stray_workers() {
  [[ "$STRAY_REAP" == "1" ]] || return 0
  local pid ppid cmd killed=0 round
  # Two passes: kill orphan loops, then their orphaned `dsh` children (whose
  # cmdline only contains the task text, never dsh-worker-loop.sh).  Never
  # touches interactive dsh agents: those have no worker loop in their ancestry.
  for round in 1 2; do
    while IFS= read -r pid; do
      [[ -n "$pid" ]] || continue
      [[ "$pid" =~ ^[0-9]+$ ]] || continue
      [[ "$pid" == "$SELF_PID" ]] && continue
      if is_worker_descendant "$pid"; then continue; fi
      # A process belonging to another WHALE_ROOT (test sandbox, second tree)
      # is not ours to reap.
      local cwd
      cwd=$(readlink "/proc/$pid/cwd" 2>/dev/null || true)
      if [[ -n "$cwd" && "$cwd" != "$ROOT" && "$cwd" != "$ROOT"/* ]]; then continue; fi
      ppid=$(awk '{print $4}' "/proc/$pid/stat" 2>/dev/null || true)
      cmd=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null || true)
      if [[ "$round" == 1 ]]; then
        # Belt and braces: re-check both loop markers right before signalling.
        if [[ "$cmd" != *"$ROOT/scripts/continuous/dsh-worker-loop.sh"* && \
              "$cmd" != *"$RUNTIME/dsh-worker-loop.sh"* ]]; then
          continue
        fi
        if [[ "$cmd" == *sand-supervisor* || "$cmd" == *supervisor.sh* ]]; then
          continue
        fi
      else
        # Round 2: an orphaned dsh child (parent already reaped by round 1).
        if [[ "$cmd" != *" /dsh "* && "$cmd" != */bin/dsh\ * ]]; then
          continue
        fi
        if [[ "$cmd" == *sand-supervisor* || "$cmd" == *dsh-worker-loop.sh* ]]; then
          continue
        fi
      fi
      logf "[supervisor] reaping stray worker pid=$pid ppid=${ppid:-?} round=$round cmd=$(printf '%s' "$cmd" | cut -c1-160)"
      kill_tree "$pid"
      killed=$(( killed + 1 ))
    done < <(pids_with_cmd "$ROOT/scripts/continuous/dsh-worker-loop.sh" "$RUNTIME/dsh-worker-loop.sh" "/dsh --profile whale")
    sleep 1
  done
  if (( killed > 0 )); then
    logf "[supervisor] reaped $killed stray worker process(es)"
  fi
  return 0
}

# Drop pid files whose process is gone or no longer matches, so status and
# recovery never trust a reused pid.
prune_pidfiles() {
  local f pid base marker
  for f in "$RUNTIME"/workers/*.pid; do
    [[ -f "$f" ]] || continue
    pid=$(cat "$f" 2>/dev/null || true)
    base=$(basename "$f" .pid)
    [[ -n "$pid" ]] || { rm -f "$f" 2>/dev/null || true; continue; }
    case "$base" in
      dsh-analyze-*) marker="dsh-worker-loop.sh a${base##*-} " ;;
      dsh-edit-*) marker="dsh-worker-loop.sh e${base##*-} " ;;
      rpm-hammer) marker="rpm-hammer.py" ;;
      git-sync) marker="git-sync-loop.sh" ;;
      tailscale-keepalive) marker="tailscale-keepalive.sh" ;;
      dsh-web) marker="dsh-web.sh" ;;
      *) continue ;;
    esac
    if ! pid_matches "$pid" "$marker"; then rm -f "$f" 2>/dev/null || true; fi
  done
}

<<<<<<< HEAD
# A worker that keeps dying on the same in-memory revision is a frozen defect
# (observed: analyze-5 re-ran one bash syntax error every 30s backoff for an
# hour, its log cycling once every few minutes).  Count quick exits per
# revision and park the slot at 0 spawns instead of backoff-looping; a new
# revision (edited script) clears the count, so a fix needs no restart.
DSH_REV_MAX_FAIL="${DSH_REV_MAX_FAIL:-6}"
[[ "$DSH_REV_MAX_FAIL" =~ ^[0-9]+$ ]] || DSH_REV_MAX_FAIL=6
DSH_REV_STATE="$RUNTIME/workers/.revfail"
REV_PARKED=""
rev_fail_count() {
  local name="$1" rev="$2" n
  [[ -r "$DSH_REV_STATE" ]] || { echo 0; return 0; }
  n=$(awk -v n="$name" -v r="$rev" '$1 == n && $2 == r { print $3; found = 1 } END { if (!found) print 0 }' "$DSH_REV_STATE" 2>/dev/null || echo 0)
  [[ "$n" =~ ^[0-9]+$ ]] || n=0
  echo "$n"
}
rev_fail_bump() {
  local name="$1" rev="$2" n tmp
  n=$(rev_fail_count "$name" "$rev")
  n=$(( n + 1 ))
  tmp="$DSH_REV_STATE.tmp.$$"
  { [[ -r "$DSH_REV_STATE" ]] && awk -v n="$name" -v r="$rev" '!($1 == n && $2 == r)' "$DSH_REV_STATE"
    printf '%s %s %s\n' "$name" "$rev" "$n"; } >"$tmp" 2>/dev/null && mv -f "$tmp" "$DSH_REV_STATE" 2>/dev/null || true
}
dsh_rev() {
  local rev
  rev=$(stat -c '%Y:%s' "$ROOT/scripts/continuous/dsh-worker-loop.sh" 2>/dev/null || true)
  printf '%s' "${rev:-0:0}"
}

=======
>>>>>>> wha1/we1
logf "supervisor start n_analyze=$N_ANALYZE n_edit=$N_EDIT hammer=$RPM_HAMMER_CONCURRENCY rpm_target=$RPM_TARGET telemetry=$DSH_TELEMETRY_MODE rpm_paused=$(whale_rpm_paused && echo 1 || echo 0) root=$ROOT"
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    python3 "$(script_path write-status.py)" >/dev/null || true
    logf "deadline reached; stopping"
    bash "$(script_path stop-all.sh)" || true
    exit 0
  fi
  ensure_mingyue || true
  ensure_tailscale || true
  ensure_dsh_web || true
  ensure_workers || true
  prune_pidfiles || true
  reap_stray_workers || true
  python3 "$(script_path write-status.py)" >/dev/null || true
  sleep 20
done
