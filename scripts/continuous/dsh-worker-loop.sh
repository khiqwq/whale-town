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
# While the hammer is paused nothing new is published, so an idle worker must
# poll slowly (it wakes immediately when new insights appear or on resume).
PAUSED_IDLE_SEC="${DSH_PAUSED_IDLE_SEC:-120}"
PAUSED_FILE="${RPM_PAUSED_FILE:-$RUNTIME/RPM_PAUSED}"
# Absolute path to the dsh launcher.  PATH lookups in this environment are
# unreliable (another user's shim can shadow it), so resolve it once here.
DSH_BIN="${DSH_BIN:-}"
if [[ -z "$DSH_BIN" ]]; then
  DSH_BIN=$(command -v dsh 2>/dev/null || true)
  [[ -n "$DSH_BIN" ]] || DSH_BIN="/home/box/.local/bin/dsh"
fi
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

# --- reasoning waste guard -------------------------------------------------
# Never inherit a "think first" profile: CodeFlow DeepSeek-V4.1-Flash burns the
# whole max_tokens budget on hidden reasoning when reasoning_effort is omitted
# or anything but "none", which turns every call into an empty/length waste.
# The overlay is a no-op if the profile already forces off -> "none".
PATCH_FILE="${DSH_PATCH_FILE:-$ROOT/scripts/continuous/dsh-codeflow.patch.yml}"
PATCH_ARGS=()
if [[ -f "$PATCH_FILE" ]]; then PATCH_ARGS=(--patch "$PATCH_FILE"); fi
RUN_ENV_FILE="${DSH_RUN_ENV_FILE:-$RUNTIME/env}"
if [[ -z "${CODEFLOW_API_KEY:-}" && -r "$RUN_ENV_FILE" ]]; then
  # shellcheck disable=SC1090
  set +u; source "$RUN_ENV_FILE"; set -u
fi
export RPM_REASONING_EFFORT="${RPM_REASONING_EFFORT:-none}"
export DSH_MODEL_REASONING_EFFORT="${DSH_MODEL_REASONING_EFFORT:-none}"
GUARD_FILE="${DSH_GUARD_FILE:-$ROOT/scripts/continuous/whale-guard.md}"

# Run-local work list (written by rpm-consumer.py --once): reviewed CodeFlow
# insights are consumed at most once, by exactly one worker.
SECTIONS="$RUNTIME/workers/sections"
mkdir -p "$SECTIONS"
MY_SECTION="$SECTIONS/$WID.md"

# Top advisory lines from a focus file (headers/HTML comments skipped).
# Bounded twice: line count AND total characters, so a large prompt pool cannot
# turn every dsh task into a wall of low-trust text.
focus_snippet() {
  local file="$1" limit="${2:-8}" budget="${3:-900}" line out="" n
  [[ -f "$file" ]] || { printf ''; return 0; }
  while IFS= read -r line; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in ''|'#'*|'<!--'*|'('*) continue ;; esac
    line="${line#- }"
    n=$(( ${#line} + 3 ))
    if (( n > budget )); then
      (( budget < 40 )) && break
      line="${line:0:$((budget - 3))}"
      n=$budget
    fi
    out+="- ${line}"$'\n'
    budget=$(( budget - n ))
    limit=$(( limit - 1 ))
    (( limit > 0 && budget > 0 )) || break
  done <"$file"
  printf '%s' "$out"
}

# Paused = the hammer publishes nothing new; idle slowly instead of polling.
rpm_paused_now() {
  [[ -e "$PAUSED_FILE" ]] && return 0
  case "${RPM_PAUSED:-}" in 1|true|TRUE|yes|on) return 0 ;; esac
  return 1
}

# Rotating focus: each run re-reads the latest CodeFlow-published advice, so
# answers persisted by the hammer are actually consumed by a later run.
build_task() {
  local task="$TASK"
  if [[ "$MODE" == "analyze" ]]; then
    task+=$'\n\n【只读分析】本轮只读不写：不要编辑文件、不要 git 操作，结论写进最终回复（≤40 行：文件:行 + 具体改法 + 验证方式）。'
  else
    task+=$'\n\n【编辑】只改 '"$WORKDIR"' 内的文件；改完跑最小验证（cargo check -p <crate> / python3 -m py_compile / bash -n）。'
  fi
  if [[ -f "$GUARD_FILE" ]]; then
    task+=$'\n\n'"$(cat "$GUARD_FILE")"
  fi
  if [[ -s "$MY_SECTION" ]]; then
    task+=$'\n\n'"$(cat "$MY_SECTION")"
  fi
  local focus_file="$RUNTIME/rpm/optimization.md" snip
  [[ -f "$focus_file" ]] || focus_file="$RUNTIME/dsh-focus.md"
  snip=$(focus_snippet "$focus_file" 8)
  if [[ -n "$snip" ]]; then
    task+=$'\n\n【近期 CodeFlow 顾问建议（低可信，先核实再采纳）】\n'"$snip"
  fi
  if [[ -f "$RUNTIME/rpm-insights.json" ]]; then
    local ins
    ins=$(timeout 5 python3 - "$RUNTIME/rpm-insights.json" <<'PY' 2>/dev/null || true
import json, sys
try:
    data = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    sys.exit(0)
for row in (data.get("top") or [])[:3]:
    text = " ".join(str(row.get("text") or "").split())[:160]
    if text:
        print(f"- [{row.get('tag', 'rpm')}] {text}")
PY
)
    if [[ -n "$ins" ]]; then
      task+=$'\n\n【CodeFlow 高频答案（按命中排序）】\n'"$ins"
    fi
  fi
  if [[ -s "$RUNTIME/taskboard.json" ]]; then
    local pending
    pending=$(timeout 5 python3 - "$RUNTIME/taskboard.json" <<'PY' 2>/dev/null || true
import json, sys
try:
    data = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    sys.exit(0)
rows = data.get("pending") or []
for row in rows[:3]:
    title = " ".join(str(row.get("title") or "").split())[:140]
    if title:
        print(f"- [{row.get('tag', 'rpm')}] {title}")
PY
)
    if [[ -n "$pending" ]]; then
      task+=$'\n\n【工作流待办（taskboard，优先挑 1 条落地）】\n'"$pending"
    fi
  fi
  task+=$'\n\n【证据位置】已消费答案 state/rpm/responses.jsonl；待办 .runtime/taskboard.json；统计 .runtime/rpm-stats.json；状态 .runtime/status.json。'
  printf '%s' "$task"
}

echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR pid=$$ max_runs=$MAX_RUNS sleep=${SLEEP_SEC}s timeout=${RUN_TIMEOUT}s patch=${PATCH_ARGS[*]:-none} ====" >>"$LOG"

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

  # 1) Claim a reviewed work item for THIS run (disjoint per worker, at most
  #    once per insight).  No item -> no request: an ungrounded "go optimize
  #    something" run would only answer and be discarded (空转).
  rm -f "$MY_SECTION"
  if [[ -f "$ROOT/scripts/continuous/rpm-consumer.py" ]]; then
    # --claim records (idempotently) that this worker is about to spend a
    # request on these keys, so the supervisor's peek gate can tell "idle"
    # from "already working" and never spawn a duplicate run.
    if ! python3 "$ROOT/scripts/continuous/rpm-consumer.py" --wid "$WID" --claim --out "$MY_SECTION" >>"$LOG" 2>&1; then
      echo "$(date -Is) worker $WID consumer failed; idle ${SLEEP_SEC}s" >>"$LOG"
    fi
  else
    printf '## 本次工单\n- 无消费者（rpm-consumer.py 缺失）；只做只读分析。\n' >"$MY_SECTION"
  fi
  # An empty section (or one without a "## " work block) == nothing to do.
  if [[ ! -s "$MY_SECTION" ]] || ! grep -q '^## ' "$MY_SECTION"; then
    if rpm_paused_now; then
      echo "$(date -Is) worker $WID no claimable insight (RPM paused); idle ${PAUSED_IDLE_SEC}s (no request spent)" >>"$LOG"
      sleep "$PAUSED_IDLE_SEC"
    else
      echo "$(date -Is) worker $WID no claimable insight; idle ${SLEEP_SEC}s (no request spent)" >>"$LOG"
      sleep "$SLEEP_SEC"
    fi
    continue
  fi
  KEYS=$(sed -n '1s/^KEYS://p' "$MY_SECTION")

  echo "$runs $(date +%s)" >"$CURRENT_RUN" 2>/dev/null || true
  # Worktrees are snapshotted by git-sync-loop.sh, so a worktree is often
  # already dirty before a run.  Remember that, otherwise every run looks
  # like it "made no changes".
  DIRTY_BEFORE=0
  if [[ "$MODE" == "edit" ]]; then
    DIRTY_BEFORE=$(git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
  fi
  rc=0
  # Capture only THIS run's output: grepping the tail of the whole log let a
  # previous run's error trigger a bogus resume and, worse, commit keys for a
  # run that never answered.
  RUN_START_LINE=$(( $(wc -l <"$LOG" 2>/dev/null || echo 0) + 1 ))
  {
    echo "==== $(date -Is) worker=$WID run=$runs/$MAX_RUNS cwd=$WORKDIR keys=$KEYS ===="
    cd "$WORKDIR"
    # A run can legitimately last up to RUN_TIMEOUT; without this ticker the
    # heartbeat freezes and status/supervisor mistake a busy worker for a dead
    # one (then respawn it into a second, redundant request).
    ( while :; do echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true; sleep 30; done ) 9>&- &
    HB_TICKER=$!
    # Flag order matters: the dsh launcher only accepts --patch BEFORE it hands
    # off to the profile app's own flags (--approval-policy etc.); with them in
    # front every run died instantly with "unknown option '--patch'".
    timeout -k 30 "$RUN_TIMEOUT" "$DSH_BIN" --profile whale "${PATCH_ARGS[@]}" \
      --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" 9>&- \
      "$(build_task)" || rc=$?
    kill "$HB_TICKER" 2>/dev/null || true
    wait "$HB_TICKER" 2>/dev/null || true
    echo "dsh_exit:$rc"
  } >>"$LOG" 2>&1 || true
  # Bounded slice of this run's output (a long run must not fill memory).
  RUN_OUT=$(tail -n +"$RUN_START_LINE" "$LOG" 2>/dev/null | tail -n 2000 || true)
  # 2) Retry the SAME session once on a transient model error: a completed
  #    dsh session can be resumed, so "答完即丢" (a finished-but-failed run)
  #    gets one continuation instead of a fresh, contextless prompt.
  if [[ "$rc" -ne 124 && -n "${DSH_RETRY_ON_ERROR:-1}" && "$DSH_RETRY_ON_ERROR" != 0 ]]; then
    if printf '%s' "$RUN_OUT" | grep -q 'llm-pi-ai:.*error\|turn_end.*"kind":"error"' && \
       ! printf '%s' "$RUN_OUT" | grep -q 'MISSING_CREDENTIAL'; then
      SID=$(printf '%s' "$RUN_OUT" | sed -n 's/.*"sessionId":"\(session-[^"]*\)".*/\1/p' | tail -n 1)
      if [[ -n "$SID" ]]; then
        echo "$(date -Is) worker $WID run=$runs transient model error; resuming $SID once" >>"$LOG"
        resume_rc=0
        timeout -k 30 "$RUN_TIMEOUT" "$DSH_BIN" --profile whale "${PATCH_ARGS[@]}" --session-id "$SID" \
          --approval-policy never --permission-mode danger-full-access \
          --add-dir "$ROOT" --add-dir "$WORKDIR" 9>&- "继续上一轮未完成的任务。" >>"$LOG" 2>&1 \
          || resume_rc=$?
        echo "dsh_resume_exit:$resume_rc" >>"$LOG"
        # A failed resume must not count as "finished": keep the keys
        # claimable instead of blocking them for RPM_INSIGHT_REUSE_SEC.
        if [[ "$resume_rc" -ne 0 ]]; then rc=124; fi
      fi
    fi
  fi
  echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true
  cd "$ROOT"

  # 1b) Self-verify + verdict.  A "successful" dsh run that never called a
  #     model (MISSING_CREDENTIAL) is spin, not work.  Otherwise the run gets a
  #     verdict so the answer is *settled* instead of being re-fed forever:
  #       applied  -> edit run changed the worktree (git-sync snapshots it)
  #       no-work  -> edit run finished clean, or analyze found nothing
  #       rejected -> the final answer says 「不成立」 for these insights
  #     A timeout (124) / crash keeps the keys claimable for a later run.
  verdict=""
  no_model=0
  printf '%s' "$RUN_OUT" | grep -q 'MISSING_CREDENTIAL' && no_model=1
  if (( no_model == 1 )); then
    echo "$(date -Is) worker $WID run=$runs ended without a model (MISSING_CREDENTIAL); idle ${SLEEP_SEC}s" >>"$LOG"
  elif [[ "$rc" -ne 124 ]]; then
    # 「不成立」is the worker's per-insight wording; NO-WORK is emitted by
    # 7/8 of every run (guard rule 7), so it must not mark a batch rejected --
    # that would close unrelated taskboard rows.  Use it only when nothing
    # else was said (analyze runs with no per-insight verdict).
    rejected=0
    if printf '%s' "$RUN_OUT" | grep -q '不成立'; then
      rejected=1
    elif printf '%s' "$RUN_OUT" | grep -q 'NO-WORK' && \
         ! printf '%s' "$RUN_OUT" | grep -q '已修复\|已落地\|applied\|已提交'; then
      rejected=1
    fi
    if [[ "$MODE" == "edit" ]]; then
      DIRTY_AFTER=$(git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
      if [[ "${DIRTY_AFTER:-0}" -gt "${DIRTY_BEFORE:-0}" ]]; then
        verdict="applied"
        echo "$(date -Is) worker $WID run=$runs produced worktree changes (git-sync snapshots)" >>"$LOG"
      elif (( rejected == 1 )); then
        verdict="rejected"
      else
        verdict="no-work"
      fi
    elif (( rejected == 1 )); then
      verdict="rejected"
    else
      verdict="no-work"
    fi
    echo "$(date -Is) worker $WID run=$runs verdict=$verdict" >>"$LOG"
  fi

  # 2) Mark consumed only when the run actually finished (timeout 124 = no)
  #    AND a model answered: a MISSING_CREDENTIAL exit is 0 but worked on
  #    nothing, so committing would silently burn those insights.
  #    applied/rejected also close the matching taskboard rows.
  if [[ "$rc" -ne 124 && -n "$KEYS" ]] && (( no_model == 0 )); then
    python3 "$ROOT/scripts/continuous/rpm-consumer.py" --commit --wid "$WID" --keys "$KEYS" \
      ${verdict:+--verdict "$verdict"} >>"$LOG" 2>&1 || true
  fi
  rm -f "$MY_SECTION"
done
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
