#!/usr/bin/env bash
# One dsh worker loop: run `dsh` repeatedly with a single fixed task.
#
# Usage: dsh-worker-loop.sh <WID> [analyze|edit] [LOGPATH]
#
# * Logs to LOGPATH when given (the supervisor passes
#   .runtime/logs/dsh-worker-<WID>.log), otherwise the same path is derived.
# * Between runs it sleeps DSH_WORKER_SLEEP_SEC (default 60) plus 0..jitter so
#   the same prompt is never re-issued immediately (answer-and-discard spin).
# * Exits 0 after DSH_WORKER_MAX_RUNS (default 3) consecutive runs so the
#   supervisor can replace the process with fresh context.
# * Holds .runtime/workers/<name>.lock so only one loop (and thus one dsh)
#   runs per worker; a second copy exits immediately.
# * Every child `dsh` runs under `timeout DSH_RUN_TIMEOUT_SEC`.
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

WID="${1:?worker id}"
MODE="${2:-analyze}"
LOG="${3:-$RUNTIME/logs/dsh-worker-${WID}.log}"
if [[ "$(basename "$LOG")" != *"${WID}"* ]]; then
  # Never log into another worker's file (supervisor/status read per-WID logs).
  LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
fi
WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees" "$RUNTIME/workers"

SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-60}"
JITTER_SEC="${DSH_WORKER_JITTER_SEC:-30}"
MAX_RUNS="${DSH_WORKER_MAX_RUNS:-3}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-1800}"
[[ "$SLEEP_SEC" =~ ^[0-9]+$ ]] || SLEEP_SEC=60
[[ "$JITTER_SEC" =~ ^[0-9]+$ ]] || JITTER_SEC=30
[[ "$MAX_RUNS" =~ ^[0-9]+$ ]] || MAX_RUNS=3
[[ "$RUN_TIMEOUT" =~ ^[0-9]+$ ]] || RUN_TIMEOUT=1800
(( MAX_RUNS >= 1 )) || MAX_RUNS=1

# One loop per worker.  The lock fd (9) is inherited by the child dsh, so a
# second loop started for the same WID cannot slip in while dsh still runs.
exec 9>"$RUNTIME/workers/dsh-worker-${WID}.lock"
if ! flock -n 9; then
  echo "$(date -Is) worker $WID already running (lock held); exit" >>"$LOG"
  exit 0
fi

HEARTBEAT="$RUNTIME/workers/dsh-worker-${WID}.beat"
CURRENT_RUN="$RUNTIME/workers/dsh-worker-${WID}.run"
echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true

cd "$ROOT"
if [[ "$MODE" == "edit" ]]; then
  if [[ ! -d "$WT/.git" && ! -f "$WT/.git" ]]; then
    git worktree remove --force "$WT" 2>/dev/null || true
    git worktree add -f "$WT" -b "wha1/w${WID}" HEAD >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" "wha1/w${WID}" >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" HEAD >>"$LOG" 2>&1 || true
  fi
  WORKDIR="$WT"; [[ -d "$WORKDIR" ]] || WORKDIR="$ROOT"
else
  WORKDIR="$ROOT"
fi

TASK="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town@$WORKDIR：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR pid=$$ max_runs=$MAX_RUNS sleep=${SLEEP_SEC}s timeout=${RUN_TIMEOUT}s ====" >>"$LOG"

runs=0
while (( runs < MAX_RUNS )); do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"; exit 0
  fi
  if (( runs > 0 )); then
    delay=$(( SLEEP_SEC + RANDOM % (JITTER_SEC + 1) ))
    echo "$(date -Is) worker $WID backoff ${delay}s before run $((runs + 1))/$MAX_RUNS" >>"$LOG"
    sleep "$delay"
    if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
      echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"; exit 0
    fi
  fi
  runs=$(( runs + 1 ))
  echo "$runs $(date +%s)" >"$CURRENT_RUN" 2>/dev/null || true
  rc=0
  {
    echo "==== $(date -Is) worker=$WID run=$runs/$MAX_RUNS cwd=$WORKDIR ===="
    cd "$WORKDIR"
    timeout -k 30 "$RUN_TIMEOUT" dsh --profile whale --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" \
      "$TASK" || rc=$?
    echo "dsh_exit:$rc"
  } >>"$LOG" 2>&1 || true
  echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true
  cd "$ROOT"
done
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
