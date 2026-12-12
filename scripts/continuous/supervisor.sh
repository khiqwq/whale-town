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
# A stack started from inside a dsh session inherits DSH_SESSION_ID / DSH_PROFILE
# / DSH_WEB_URL.  Workers must not look like nested dsh sessions (the loop's
# nested guard would refuse to run) and must not inherit the web profile.
unset DSH_SESSION_ID DSH_PROFILE DSH_WEB_URL 2>/dev/null || true
# Explicit, audited pause override: .runtime/env is a protected file, so the
# operator cannot simply edit RPM_PAUSED there.  RPM_PAUSED_OVERRIDE=0|1 is an
# environment-only escape hatch (never persisted): 0 removes the sentinel and
# exports RPM_PAUSED=0, 1 forces the pause.  No override -> the env/sentinel
# value wins unchanged.
if [[ "${RPM_PAUSED_OVERRIDE:-}" == "0" ]]; then
  export RPM_PAUSED=0
  rm -f "$RUNTIME/RPM_PAUSED" 2>/dev/null || true
elif [[ "${RPM_PAUSED_OVERRIDE:-}" == "1" ]]; then
  export RPM_PAUSED=1
  printf 'paused_at=%s reason=override\n' "$(date -Is)" >"$RUNTIME/RPM_PAUSED" 2>/dev/null || true
fi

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
# RPM_PAUSED mirror: the hammer polls the sentinel file every 5s, but a pause
# exported only through .runtime/env (e.g. `RPM_PAUSED=1 ./start-all.sh`) must
# also create the file so it survives this shell and is visible in status.
if [[ -e "$RUNTIME/RPM_RESUME" ]]; then
  export RPM_PAUSED=0
  rm -f "$RUNTIME/RPM_PAUSED" 2>/dev/null || true
elif [[ -e "$RUNTIME/RPM_PAUSED" ]]; then
  export RPM_PAUSED=1
elif [[ "${RPM_PAUSED:-}" == "1" || "${RPM_PAUSED:-}" == "true" ]]; then
  printf 'paused_at=%s reason=%s:RPM_PAUSED=%s\n' "$(date -Is)" "supervisor" "$RPM_PAUSED" >"$RUNTIME/RPM_PAUSED"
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
  # Skip the grace loop when the pid already exited (kill -TERM failed / gone).
  kill -0 "$pid" 2>/dev/null || return 0
  for i in 1 2 3 4 5 6 7 8 9 10; do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.2
  done
  kill -KILL "$pid" 2>/dev/null || true
  return 0
}

# ---- deploy change detection -----------------------------------------------
# start-all.sh writes $RUNTIME/workers/deploy.fingerprint after syncing; the
# files below are the ones that change supervisor/worker behaviour.  Keep this
# list and order identical to sync-runtime.sh and start-all.sh.
DEPLOY_FILES=(
  env-lib.sh
  dsh-worker-loop.sh
  supervisor.sh
  rpm-hammer.py
  rpm-consumer.py
  write-status.py
  taskboard.py
  git-sync-loop.sh
)
DEPLOY_FP_FILE="$RUNTIME/workers/deploy.fingerprint"

# Fingerprint of the LIVE $RUNTIME copies; prints nothing on any doubt.
deploy_fingerprint() {
  # A transient PATH/tool blip here would silently mask a deploy change (both
  # deploy_changed and the caller treat failure as "unknown"), so log it and
  # give sha256sum one retry before giving up.
  if ! command -v sha256sum >/dev/null 2>&1; then
    logf "[supervisor] deploy_fingerprint: sha256sum not on PATH, retrying in 1s"
    sleep 1
    command -v sha256sum >/dev/null 2>&1 || {
      logf "[supervisor] deploy_fingerprint: sha256sum still missing, skipping deploy check"
      return 1
    }
  fi
  local f fp
  for f in "${DEPLOY_FILES[@]}"; do
    [[ -f "$RUNTIME/$f" && -r "$RUNTIME/$f" ]] || return 1
  done
  # timeout: a live copy on a hung mount must not wedge the supervisor loop.
  # GNU timeout kills the pipeline member, sha256sum fails -> `|| return 1`
  # below, and deploy_changed treats that as "unknown"/unchanged.
  fp=$( (cd "$RUNTIME" && timeout 10 sha256sum "${DEPLOY_FILES[@]}") 2>/dev/null | sha256sum 2>/dev/null | cut -c1-16 ) || return 1
  [[ "$fp" =~ ^[0-9a-f]{16}$ ]] || return 1
  printf '%s' "$fp"
}

# True only when the fingerprint file exists, is readable and differs from the
# live copies.  Any doubt (missing file, no sha256sum, unreadable copy) is
# "unchanged" so the loop can never be broken by this check.
deploy_changed() {
  [[ -f "$DEPLOY_FP_FILE" && -r "$DEPLOY_FP_FILE" ]] || return 1
  local want got
  want=$(head -n 1 "$DEPLOY_FP_FILE" 2>/dev/null | awk '{print $1}' || true)
  [[ "$want" =~ ^[0-9a-f]{16}$ ]] || return 1
  got=$(deploy_fingerprint) || return 1
  [[ -n "$got" && "$got" != "$want" ]]
}

# Stop only the dsh worker loops this supervisor owns (their pid files) and
# their dsh children.  Never touches mingyue, the hammer or git-sync.
stop_dsh_worker_loops() {
  local f pid
  for f in "$RUNTIME"/workers/dsh-analyze-*.pid "$RUNTIME"/workers/dsh-edit-*.pid; do
    [[ -f "$f" ]] || continue
    pid=$(cat "$f" 2>/dev/null || true)
    if [[ "$pid" =~ ^[0-9]+$ ]]; then kill_tree "$pid"; fi
    rm -f "$f" 2>/dev/null || true
  done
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
RECOVER_TOTAL=0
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
worker_wid_from_name() {
  case "$1" in
    dsh-analyze-*) printf 'a%s' "${1##*-}" ;;
    dsh-edit-*) printf 'e%s' "${1##*-}" ;;
    *) printf '%s' "$1" ;;
  esac
}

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
      RECOVER_TOTAL=$((RECOVER_TOTAL + 1))
      logf "[supervisor] $name already running pid=$found marker=$marker source=cmdline stale_pid=${pid:-none} supervisor_recover_total=$RECOVER_TOTAL"
      if (( last_start == 0 )); then
        state_put "$state" "failures=0" "last_start=$((now - 3600))" "next_start=0"
      fi
      return 0
    fi
  fi

  rm -f "$pidfile" 2>/dev/null || true

  # A loop that exited for lack of work leaves .idle; consume it exactly once,
  # right before respawning.  The old code only cleared it on the backoff path,
  # so a loop that re-claimed work on respawn kept a stale marker and a later
  # real crash was swallowed as "idle" forever (no backoff).  Clearing it here
  # is safe: the respawned loop rewrites it if it idles again.
  local idle_file
  idle_file="$RUNTIME/workers/dsh-worker-$(worker_wid_from_name "$name").idle"
  rm -f "$idle_file" 2>/dev/null || true

  if (( next_start > 0 )); then
    if (( now < next_start )); then return 0; fi
    # Pending backoff elapsed; start with the accumulated failure count.
  elif (( last_start > 0 && now - last_start > 60 )); then
    # Long-lived: never enter the quick-exit branch next cycle.
    failures=0
    next_start=0
    last_start=0
  elif (( last_start > 0 )); then
    # A deliberate "nothing to do" exit (the loop writes an .idle marker) is
    # not a crash: retry on the next cycle without exponential backoff.  Only
    # a real quick exit (crash/MISSING_CREDENTIAL) backs off.
    local idle_ts=0
    if [[ -f "$idle_file" ]]; then
      idle_ts=$(cat "$idle_file" 2>/dev/null || echo 0)
      [[ "$idle_ts" =~ ^[0-9]+$ ]] || idle_ts=0
    fi
    if (( idle_ts > 0 && now - idle_ts < 300 )); then
      state_put "$state" "failures=0" "last_start=$(( now - 3600 ))" "next_start=0"
      if [[ "${DSH_IDLE_EXIT_LOGGED:-}" != "$name" ]]; then
        logf "[supervisor] $name idle (no claimable work); will retry when work appears"
        DSH_IDLE_EXIT_LOGGED="$name"
      fi
      return 0
    fi
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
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
  # Immediate liveness check: a launch that failed in nohup itself (bad
  # interpreter, unreadable script, exec failure) must roll back the pidfile
  # and count as a failure so backoff applies instead of recording a bogus
  # healthy start.  A child that actually ran and exited quickly (incl. the
  # deliberate .idle exit) is left to next cycle's quick-exit/idle logic.
  # nohup's exec-failure child is reaped by the parent's SIGCHLD trap within
  # the same command, so /proc/<pid> is already gone; "Z" covers the rest.
  local dead=0 rc=0
  if [[ ! -d "/proc/$pid" ]] || ! kill -0 "$pid" 2>/dev/null; then
    dead=1
  else
    local pstate
    pstate=$(awk '{print $3}' "/proc/$pid/stat" 2>/dev/null || true)
    if [[ -z "$pstate" || "$pstate" == Z || "$pstate" == X ]]; then dead=1; fi
  fi
  if (( dead )); then wait "$pid" 2>/dev/null || rc=$?; fi
  if (( dead )); then
    rm -f "$pidfile" 2>/dev/null || true
    failures=$(( failures + 1 ))
    if (( failures > 10 )); then failures=10; fi
    delay=$(backoff_delay "$failures" 30)
    next_start=$(( now + delay ))
    state_put "$state" "failures=$failures" "last_start=$last_start" "next_start=$next_start"
    logf "[supervisor] $name failed to start (pid=$pid); backoff ${delay}s (failures=$failures)"
    return 0
  fi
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
  # env-lib.sh repairs CODEFLOW_API_KEY from $RUNTIME/env at source time, so
  # the old "grep for the string CODEFLOW_API_KEY anywhere under ~/.dsh"
  # fallback (which matched the apiKeyEnv name in a profile yml, not a key)
  # is gone: it hid a missing key and every dsh run died with
  # MISSING_CREDENTIAL while the gate kept workers idle.
  whale_has_credential
}

# ---------------------------------------------------------------------------
# Wait-for-work gate (we1)
# ---------------------------------------------------------------------------
# A dsh run costs one model turn and ~20k prompt tokens.  Spawning it when the
# insight queue is empty only produces "答完即丢" spin (and 空转 when the model
# answers something that was already settled).  Before starting any worker the
# supervisor asks rpm-consumer.py --peek (once per cycle, shared by the whole
# fleet) whether any worker could claim work right now, and skips the start
# otherwise.  A worker whose pid exists is busy or sleeping on its own, so it
# is never gated.
DSH_GATE_LOGGED=""
DSH_GATE_LAST_PROBE=0
DSH_GATE_LAST_OK=0
# Readiness is the union of every consumer, so the gate never mistakes "no
# claimable job" for "nothing to do":
#   * claimable jobs  (rpm-consumer.py --peek) -- the normal reason
#   * (DSH_GATE_FRESH=1 only) fresh unread focus / playbook
# A stuck claim / ingested-but-unconsumed answer therefore keeps workers alive
# to settle it, instead of deadlocking "job in flight -> gate closed -> nobody
# commits -> job in flight".
worker_should_start() {
  local wid="$1" pidfile="$RUNTIME/workers/$2.pid" consumer pid out rc
  [[ "${DSH_GATE:-1}" == "1" ]] || return 0
  consumer=$(script_path rpm-consumer.py)
  [[ -f "$consumer" ]] || return 0
  if [[ -f "$pidfile" ]]; then
    pid=$(cat "$pidfile" 2>/dev/null || true)
    # The real cmdline is `dsh-worker-loop.sh a0 analyze ...`; a bare
    # "$wid" marker never matched, so a live worker was treated as absent and
    # a duplicate was spawned (and exited on the lock) every cycle.
    if pid_matches "$pid" "dsh-worker-loop.sh $wid "; then return 1; fi
  fi
  # One peek per cycle for the whole fleet (it is identical for every worker).
  if (( DSH_GATE_LAST_PROBE == 0 || $(date +%s) - DSH_GATE_LAST_PROBE > 30 )); then
    DSH_GATE_LAST_PROBE=$(date +%s)
    DSH_GATE_LAST_OK=0
    out=$(timeout 15 env WHALE_ROOT="$ROOT" DSH_ANALYZE_WORKERS="$N_ANALYZE" \
      DSH_EDIT_WORKERS="$N_EDIT" python3 "$consumer" --peek --wid "$wid" --json 2>/dev/null) || rc=$?
    rc=${rc:-0}
    if (( rc == 0 )) && [[ -n "$out" ]]; then
      local worker_claimable
      worker_claimable=$(printf '%s' "$out" | grep -o '"worker_claimable": *[0-9]*' | grep -o '[0-9]*$' | head -n 1)
      if [[ -z "$worker_claimable" ]]; then
        worker_claimable=$(printf '%s' "$out" | grep -o '"claimable": *[0-9]*' | grep -o '[0-9]*$' | head -n 1)
      fi
      if (( ${worker_claimable:-0} > 0 )); then DSH_GATE_LAST_OK=1; fi
    else
      # Never let a broken peek stall the pipeline: fall back to starting.
      DSH_GATE_LAST_OK=1
    fi
    # The gate opens only for a *claimable job*.  The old "fresh focus file or
    # playbook" fallback re-spawned 6 analyze workers to re-review the same
    # advice after every publish tick (a run whose verdict is already known ==
    # 空转), so the focus/playbook are no longer a spawn reason: they are
    # injected into the next run's task as context (dsh-worker-loop.sh).
    # DSH_GATE_FRESH=1 restores the old fallback.
    if (( DSH_GATE_LAST_OK == 0 )) && [[ "${DSH_GATE_FRESH:-0}" == "1" ]] && consumer_inputs_fresh; then
      DSH_GATE_LAST_OK=1
    fi
  fi
  if (( DSH_GATE_LAST_OK == 1 )); then
    DSH_GATE_LOGGED=""
    return 0
  fi
  if [[ "$DSH_GATE_LOGGED" != "idle" ]]; then
    logf "[supervisor] no claimable insight and nothing new to review; dsh workers wait (no request spent)"
    DSH_GATE_LOGGED="idle"
  fi
  return 1
}

# True when a consumer input changed after the last committed review and the
# run that reviews it has not happened yet.  `rpm-consumer.py --commit` writes
# `workers/<wid>.reviewed` (the input's mtime) even for a no-work verdict, so a
# reviewed input never re-opens the gate (that would be 空转).
consumer_inputs_fresh() {
  local mark="$RUNTIME/rpm/consumed.json" now m mt done_at
  local focus="$ROOT/state/mingyue/rpm/focus/$(TZ=Asia/Tokyo date +%Y-%m-%d).txt"
  local playbook="$ROOT/state/mingyue/playbook.md"
  now=$(date +%s)
  for m in "$focus" "$playbook"; do
    [[ -f "$m" ]] || continue
    if [[ -f "$mark" && ! "$m" -nt "$mark" ]]; then continue; fi
    # Just written (by the reviewer itself or the hammer tick): wait a little.
    mt=$(stat -c %Y "$m" 2>/dev/null || echo "$now")
    (( now - mt > 90 )) || continue
    done_at=$(cat "$RUNTIME/workers/"*.reviewed 2>/dev/null | sort -n | tail -n 1)
    if [[ -z "$done_at" ]] || (( mt > done_at )); then
      return 0
    fi
  done
  return 1
}

# advisories.jsonl -> jobs.jsonl.  Without this step the hammer's answers
# never become claimable jobs and every worker idles (答完即丢).  Cheap
# (cursor-based), atomic, and a failure must never stop the cycle.
ingest_jobs() {
  local consumer out rc=0
  consumer=$(script_path rpm-consumer.py)
  [[ -f "$consumer" ]] || return 0
  out=$(timeout 30 env WHALE_ROOT="$ROOT" python3 "$consumer" --ingest 2>&1) || rc=$?
  printf '%s\n' "$out" >>"$RUNTIME/logs/consumer.log"
  if (( rc != 0 )); then
    # One retry (a concurrent compaction holds jobs.lock briefly), then make
    # the failure visible once instead of silently idling every worker.
    sleep 2
    out=$(timeout 30 env WHALE_ROOT="$ROOT" python3 "$consumer" --ingest 2>&1) || rc=$?
    printf '%s\n' "$out" >>"$RUNTIME/logs/consumer.log"
    if (( rc != 0 )) && [[ ! -e "$RUNTIME/rpm/ingest.failing" ]]; then
      : >"$RUNTIME/rpm/ingest.failing"
      logf "[supervisor] ingest failed (rc=$rc): $(printf '%s' "$out" | tail -n 2 | tr '\n' ' ' | cut -c1-300)"
    fi
  fi
  (( rc == 0 )) && rm -f "$RUNTIME/rpm/ingest.failing" 2>/dev/null
  return 0
}

# Bounded logs: worker/consumer logs grow with every claim/commit line and
# nothing rotated them (only git-sync did).
rotate_logs() {
  local f size
  for f in "$RUNTIME"/logs/*.log; do
    [[ -f "$f" ]] || continue
    size=$(stat -c %s "$f" 2>/dev/null || echo 0)
    [[ "$size" =~ ^[0-9]+$ ]] || continue
    if (( size > 20 * 1024 * 1024 )); then
      tail -c 4194304 "$f" >"$f.tmp.$$" 2>/dev/null && mv -f "$f.tmp.$$" "$f" || rm -f "$f.tmp.$$"
    fi
  done
  return 0
}

ensure_workers() {
  local i=0 dsh git wid
  dsh=$(script_path dsh-worker-loop.sh)
  git=$(script_path git-sync-loop.sh)
  ingest_jobs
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
  # With the gate above, a worker that finds nothing exits instead of sleeping
  # in place; the supervisor re-spawns it as soon as work exists.  The process
  # is owned here, so there is no sleep timer left behind to wake up for.
  export DSH_RUNS_IDLE_EXIT=1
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
    i=$((i+1))
  done
  i=0
  while [[ $i -lt $N_EDIT ]]; do
    wid="e$i"
    if worker_should_start "$wid" "dsh-edit-$i"; then
      start_bg "dsh-edit-$i" "$dsh $wid" bash "$dsh" "$wid" edit "$RUNTIME/logs/dsh-worker-$wid.log"
    fi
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

logf "supervisor start n_analyze=$N_ANALYZE n_edit=$N_EDIT hammer=$RPM_HAMMER_CONCURRENCY rpm_target=$RPM_TARGET telemetry=$DSH_TELEMETRY_MODE rpm_paused=$(whale_rpm_paused && echo 1 || echo 0) root=$ROOT"
while true; do
  # Runtime scripts changed underneath us (start-all.sh re-synced .runtime):
  # stop our dsh loops and exit 0 so the outer starter respawns this supervisor
  # with the new code.  Record the new fingerprint first so a non-managed
  # restart cannot loop on the same change.
  if deploy_changed; then
    old_fp=$(head -n 1 "$DEPLOY_FP_FILE" 2>/dev/null | awk '{print $1}' || true)
    new_fp=$(deploy_fingerprint || true)
    if [[ "$new_fp" =~ ^[0-9a-f]{16}$ ]]; then
      if printf '%s\n' "$new_fp" >"$DEPLOY_FP_FILE.tmp.$$" 2>/dev/null; then
        mv -f "$DEPLOY_FP_FILE.tmp.$$" "$DEPLOY_FP_FILE" 2>/dev/null || rm -f "$DEPLOY_FP_FILE.tmp.$$" 2>/dev/null || true
      fi
    fi
    logf "[supervisor] deployed runtime changed ($old_fp -> ${new_fp:-unknown}); restarting supervisor"
    stop_dsh_worker_loops || true
    # Re-exec the NEW supervisor.sh in place.  Closing fd 8 first is required:
    # the child would otherwise inherit the lock description, its own
    # `flock -n 8` would succeed as "same description" and two supervisors
    # would run.  (The old code closed fd 8 but kept running the OLD script --
    # it lost the lock and the new deploy never took effect.)
    exec 8>&-
    exec bash "$0" "$@"
  fi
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
  rotate_logs || true
  python3 "$(script_path write-status.py)" >/dev/null || true
  sleep 20
done
