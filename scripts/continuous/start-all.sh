#!/usr/bin/env bash
# Idempotent launcher for WHA-1 continuous run until 2026-12-13 Asia/Tokyo.
set -euo pipefail
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
if [[ "$(basename "$HERE")" == "continuous" ]]; then
  ROOT="$(dirname "$(dirname "$HERE")")"
else
  ROOT="$(dirname "$HERE")"
fi
# Self-test for the supervisor liveness branch (`if [[ -f "$RUNTIME/supervisor.pid" ]]`
# below): a live supervisor.pid must exit 0 *before* launching a second
# supervisor; a stale pid must be removed and fall through to a fresh start.
# The branch is extracted verbatim from this file so the test cannot drift from
# the code; the child shell sources pid_matches/alive from here and replaces the
# nohup start with a marker, so nothing is ever started.  Dispatched before the
# worktree guard because the test is read-only and must run from a worktree too.
start_all_selftest() {
  local tmp start_line end_line child out rc
  tmp=$(mktemp -d) || return 1
  trap 'rm -rf "$tmp"' RETURN
  mkdir -p "$tmp/rt"
  start_line=$(grep -n '^if \[\[ -f "\$RUNTIME/supervisor.pid" \]\]; then$' "$0" | head -n 1 | cut -d: -f1)
  if [[ -n "$start_line" ]]; then
    end_line=$(awk -v s="$start_line" 'NR>s && /^fi$/ {print NR; exit}' "$0")
  fi
  if [[ -z "${start_line:-}" || -z "${end_line:-}" ]]; then
    echo "[start-all] SELFTEST FAIL: supervisor liveness branch not found" >&2
    return 1
  fi
  # Harness: real pid_matches/alive + the extracted branch + the real launch
  # line, with `nohup` shadowed by a shim so the launch is observed, not run.
  # The shim leaves no child: `sleep 30 &` outlived the child shell and kept
  # the pid alive, so the "stale" case was not stale (selftest failed).
  child="$tmp/child.sh"
  {
    echo 'set -euo pipefail'
    printf 'nohup() { echo launched; }\n'
    sed -n '/^pid_matches() {$/,/^alive() {/p' "$0"
    sed -n "${start_line},${end_line}p" "$0"
    sed -n "$((end_line + 1)),$((end_line + 20))p" "$0" | sed -n '/nohup bash "\$SUP"/p' | sed 's|^[[:space:]]*||'
    echo 'kill %% 2>/dev/null || true'
    echo 'echo reached-launch'
  } >"$child"
  if ! grep -q '^nohup bash "\$SUP"' "$child"; then
    echo "[start-all] SELFTEST FAIL: could not find the supervisor launch line" >&2
    return 1
  fi
  # run_case <label> <pid>; RUNTIME/SUP must be exported so the extracted branch
  # sees them (a bare VAR=... prefix would only be a command assignment).
  run_case() {
    local label="$1" pid="$2"
    out=$(env RUNTIME="$tmp/rt" SUP=/nonexistent/supervisor.sh bash "$child" 2>&1) && rc=0 || rc=$?
    printf '%s\n' "$out"
    case "$label" in
      live)
        [[ $rc -eq 0 && "$out" == *"supervisor already running pid=$pid"* && "$out" != *reached-launch* ]] || return 1
        [[ "$(cat "$tmp/rt/supervisor.pid")" == "$pid" ]] || return 1 ;;
      stale)
        [[ $rc -eq 0 && "$out" == *reached-launch* ]] || return 1
        [[ ! -e "$tmp/rt/supervisor.pid" ]] || return 1 ;;
    esac
  }
  # Live: a real process whose cmdline carries the supervisor.sh marker (a sleep
  # renamed via exec -a, so pid_matches has something genuine to match).
  local live_pid dead_pid _
  bash -c 'exec -a supervisor.sh sleep 30' &
  live_pid=$!
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    grep -qa supervisor.sh "/proc/$live_pid/cmdline" 2>/dev/null && break
    sleep 0.1
  done
  printf '%s\n' "$live_pid" >"$tmp/rt/supervisor.pid"
  if ! run_case live "$live_pid"; then
    kill "$live_pid" 2>/dev/null || true
    echo "[start-all] SELFTEST FAIL: live supervisor.pid did not short-circuit" >&2
    return 1
  fi
  kill "$live_pid" 2>/dev/null || true
  wait "$live_pid" 2>/dev/null || true
  # Stale: pid file present but the process is gone -> cleared, then launch.
  bash -c 'exit 0' &
  dead_pid=$!
  wait "$dead_pid" 2>/dev/null || true
  printf '%s\n' "$dead_pid" >"$tmp/rt/supervisor.pid"
  if ! run_case stale "$dead_pid"; then
    echo "[start-all] SELFTEST FAIL: stale supervisor.pid was not cleared" >&2
    return 1
  fi
  echo "[start-all] SELFTEST PASS: live pid exits early, stale pid relaunches"
}
if [[ "${1:-}" == "--selftest" ]]; then
  start_all_selftest
  exit $?
fi

# Worktree guard: if this script lives in, or WHALE_ROOT points into, a
# checkout under .runtime/worktrees/, .runtime resolves inside the worktree and
# the continuous run splits from the live one (stale workers, dead gates).
worktree_guard() {
  local bad="$1"
  echo "[start-all] ERROR: refusing to start from a worktree ($bad)" >&2
  echo "[start-all] .runtime would resolve inside the worktree, splitting state/locks/logs from the live runtime" >&2
  echo "[start-all] the continuous run must be started from the main workspace:" >&2
  echo "[start-all]   WHALE_ROOT=/workspace/whale-town bash /workspace/whale-town/scripts/continuous/start-all.sh" >&2
  exit 1
}
case "$ROOT" in */.runtime/worktrees/*) worktree_guard "script dir $HERE" ;; esac
case "${WHALE_ROOT:-}" in */.runtime/worktrees/*) worktree_guard "WHALE_ROOT=$WHALE_ROOT" ;; esac
ROOT="${WHALE_ROOT:-$ROOT}"
[[ -d "$ROOT" ]] || { echo "[start-all] WHALE_ROOT not found: $ROOT" >&2; exit 1; }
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
# Deploy the durable scripts into .runtime (the fallback copies read when
# scripts/continuous/ is absent).  Without this the .runtime copies drift and
# can pin old code; a failed sync aborts the start instead of running mixed.
if [[ -x "$ROOT/scripts/continuous/sync-runtime.sh" || -f "$ROOT/scripts/continuous/sync-runtime.sh" ]]; then
  sync_out="$RUNTIME/logs/sync-runtime.log"
  # Retry with backoff before giving up: the copy loop is a chain of
  # cp+mv under .runtime/, which can transiently fail on IO errors or a
  # concurrent writer holding a lock, and a single hiccup should not
  # abort the whole start.  The sync is idempotent (tmp+mv), so re-running
  # it is safe.
  sync_ok=0
  for sync_try in 1 2 3; do
    if bash "$ROOT/scripts/continuous/sync-runtime.sh" >>"$sync_out" 2>&1; then
      sync_ok=1
      break
    fi
    if (( sync_try < 3 )); then
      echo "[start-all] sync-runtime attempt $sync_try/3 failed; retrying in 2s (see $sync_out)" >&2
      sleep 2
    fi
  done
  if (( sync_ok == 0 )); then
    echo "[start-all] sync-runtime failed after 3 attempts (see $sync_out); refusing start" >&2
    exit 1
  fi
fi
# Record the deployed fingerprint so a running supervisor can detect "runtime
# scripts changed while I am running" and hand over to a fresh process.  Taken
# straight after the sync so it is current even when we exit early below.
write_deploy_fingerprint() {
  local fp="" logged="" tmp
  if [[ -f "${sync_out:-}" ]]; then
    logged=$(sed -n 's/.*\[sync-runtime\] fingerprint=\([0-9a-f]\{16\}\).*/\1/p' "$sync_out" 2>/dev/null | tail -n 1 || true)
  fi
  # The log may be unwritable/rotated; recompute from the live .runtime copies
  # (same 8 files and order as supervisor.sh deploy_fingerprint()).
  if command -v sha256sum >/dev/null 2>&1; then
    local f missing=0
    for f in env-lib.sh dsh-worker-loop.sh supervisor.sh rpm-hammer.py \
             rpm-consumer.py write-status.py taskboard.py git-sync-loop.sh; do
      [[ -f "$RUNTIME/$f" ]] || missing=1
    done
    if (( missing == 0 )); then
      fp=$(cd "$RUNTIME" && sha256sum env-lib.sh dsh-worker-loop.sh supervisor.sh \
        rpm-hammer.py rpm-consumer.py write-status.py taskboard.py git-sync-loop.sh \
        2>/dev/null | sha256sum | cut -c1-16) || fp=""
    fi
  fi
  # The supervisor hashes the .runtime copies, so the recomputed value is the
  # only one it can ever match: the sync log's fingerprint is of the SOURCE
  # tree (identical content, but cp does not preserve mtime/size metadata the
  # same way forever), so trusting it would report "changed" on every cycle.
  if [[ ! "$fp" =~ ^[0-9a-f]{16}$ ]]; then
    fp="$logged"
  fi
  if [[ ! "$fp" =~ ^[0-9a-f]{16}$ ]]; then
    # Never persist an empty/garbage fingerprint: supervisor's deploy_changed()
    # rejects it (no change detection) and an empty line would only look like a
    # recorded deploy.  Write the explicit "unknown" marker instead so a missing
    # fingerprint is visible in the file itself.
    echo "[start-all] WARNING: could not determine deploy fingerprint; writing 'unknown' marker (supervisor change-detection disabled)" >&2
    tmp="$RUNTIME/workers/deploy.fingerprint.tmp.$$"
    if printf '%s\n' "unknown" >"$tmp" 2>/dev/null && mv -f "$tmp" "$RUNTIME/workers/deploy.fingerprint" 2>/dev/null; then
      echo "[start-all] deploy_fingerprint=unknown"
    else
      rm -f "$tmp" 2>/dev/null || true
      echo "[start-all] WARNING: could not write $RUNTIME/workers/deploy.fingerprint" >&2
    fi
    return 0
  fi
  if [[ -n "$logged" && "$logged" != "$fp" ]]; then
    echo "[start-all] WARNING: sync log fingerprint=$logged differs from .runtime copies ($fp); using the latter" >&2
  fi
  tmp="$RUNTIME/workers/deploy.fingerprint.tmp.$$"
  if printf '%s\n' "$fp" >"$tmp" 2>/dev/null && mv -f "$tmp" "$RUNTIME/workers/deploy.fingerprint" 2>/dev/null; then
    echo "[start-all] deploy_fingerprint=$fp"
  else
    rm -f "$tmp" 2>/dev/null || true
    echo "[start-all] WARNING: could not write $RUNTIME/workers/deploy.fingerprint" >&2
  fi
  return 0
}
write_deploy_fingerprint || true
# RPM_PAUSED mirror: the hammer polls the sentinel file every 5s, but a pause
# exported only through .runtime/env (e.g. `RPM_PAUSED=1 ./start-all.sh`) must
# also create the file so it survives this shell and is visible in status.
if [[ -e "$RUNTIME/RPM_RESUME" ]]; then
  export RPM_PAUSED=0
  rm -f "$RUNTIME/RPM_PAUSED" 2>/dev/null || true
elif [[ -e "$RUNTIME/RPM_PAUSED" ]]; then
  export RPM_PAUSED=1
elif [[ "${RPM_PAUSED:-}" == "1" || "${RPM_PAUSED:-}" == "true" ]]; then
  printf 'paused_at=%s reason=%s:RPM_PAUSED=%s\n' "$(date -Is)" "start-all" "$RPM_PAUSED" >"$RUNTIME/RPM_PAUSED"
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
  cargo build --release -p mingyue-server --bin mingyue >>"$RUNTIME/logs/build-mingyue.log" 2>&1 \
    || { echo "[start-all] mingyue build failed (see $RUNTIME/logs/build-mingyue.log); refusing start" >&2; exit 1; }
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
