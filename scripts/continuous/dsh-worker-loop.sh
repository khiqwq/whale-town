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
<<<<<<< HEAD
# * edit mode claims insights like analyze mode and works them in its own
#   worktree; git-sync-loop.sh snapshots that worktree onto wha1/w<WID> and
#   merges wha1/* back into main, so the change lands.  (It used to idle
#   unconditionally on the stale claim that worktree changes are never merged,
#   which kept half the fleet — the half that can actually edit — idle forever.)
# * When nothing is claimable (hammer paused -> no new insights), consult_step
#   asks CodeFlow one grounded question about a real source file
#   (reasoning_effort=none), persists it via rpm-consumer.py --add-entries and
#   works it in the same run.  Knobs: DSH_CONSULT_ENABLED,
#   DSH_CONSULT_MIN_INTERVAL_SEC (120), DSH_CONSULT_MAX_TOKENS (384),
#   DSH_CONSULT_TIMEOUT_SEC (30), DSH_CONSULT_BACKOFF_SEC (900),
#   DSH_CONSULT_PARK_MAX (2).
# * Runs use the one-shot `headless` profile (DSH_PROFILE overrides).  An
#   analyze run's final message is kept in .runtime/workers/dsh-worker-<WID>.last
#   and replayed into the next run (DSH_REPLAY_CHARS, 1500), so findings are not
#   thrown away when the session ends (答完即丢).
=======
>>>>>>> wha1/we1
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
<<<<<<< HEAD
# A malformed inherited GIT_CONFIG_COUNT (missing GIT_CONFIG_KEY_n) makes every
# git command exit 128, which silently breaks the edit-worktree setup below and
# the "made no changes" self-check -- the worker then looks idle after real work.
# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/git-env.sh" ]]; then
  source "$ROOT/scripts/continuous/git-env.sh"
elif [[ -f "$RUNTIME/git-env.sh" ]]; then
  source "$RUNTIME/git-env.sh"
fi
=======
>>>>>>> wha1/we1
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
<<<<<<< HEAD
=======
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
>>>>>>> wha1/we1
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

<<<<<<< HEAD
TASK="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

# Transcript of the previous run's last message, replayed into the NEXT run.
# Each run is a fresh, contextless `dsh` session, so the 结论 an analyze worker
# writes at the end of run N (the only place its findings exist) was dropped:
# the next run started from scratch -- 答完即丢.  The file is run-scoped and
# truncated before every run; edit workers do not replay (they change files).
LAST_OUT="$RUNTIME/workers/dsh-worker-${WID}.last"
REPLAY_CHARS="${DSH_REPLAY_CHARS:-1500}"
[[ "$REPLAY_CHARS" =~ ^[0-9]+$ ]] || REPLAY_CHARS=1500

=======
TASK="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town@$WORKDIR：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

>>>>>>> wha1/we1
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
<<<<<<< HEAD

# --- CodeFlow consult ------------------------------------------------------
# When no insight is claimable (typically: the hammer is paused, which stops
# its `lane` slogan pool from refilling rpm-insights.json), the worker asks
# CodeFlow ONE grounded question about a real file, persists the answer with
# rpm-consumer.py --add-entries, and works it in the same run.  Without this a
# paused/starved fleet idles forever ("空转").  Bounded: one consult per run,
# at most one every CONSULT_MIN_INTERVAL_SEC, and a park after repeated
# NO-WORK answers.  Direct CodeFlow calls MUST send reasoning_effort=none.
CONSULT_ENABLED="${DSH_CONSULT_ENABLED:-1}"
CONSULT_MIN_INTERVAL_SEC="${DSH_CONSULT_MIN_INTERVAL_SEC:-120}"
CONSULT_MAX_TOKENS="${DSH_CONSULT_MAX_TOKENS:-384}"
CONSULT_TIMEOUT_SEC="${DSH_CONSULT_TIMEOUT_SEC:-30}"
CONSULT_BACKOFF_SEC="${DSH_CONSULT_BACKOFF_SEC:-900}"
CONSULT_PARK_MAX="${DSH_CONSULT_PARK_MAX:-2}"
CONSULT_DIR="$RUNTIME/workers/consult"
CONSULT_FILE="$CONSULT_DIR/$WID.md"
CONSULT_TS="$CONSULT_DIR/$WID.ts"
CONSULT_ERR="$CONSULT_DIR/$WID.err"
# Offsets this worker already answered NO-WORK for (survives supervisor
# respawns, unlike the in-memory CONSULT_PARKED counter).
CONSULT_TRIED="$CONSULT_DIR/$WID.tried"
# Fleet-wide consult counter (see DSH_CONSULT_MAX_TOTAL below).
CONSULT_MAX_TOTAL="${DSH_CONSULT_MAX_TOTAL:-5000}"
CONSULT_COUNT="$CONSULT_DIR/.total"
[[ "$CONSULT_MAX_TOTAL" =~ ^[0-9]+$ ]] || CONSULT_MAX_TOTAL=5000
declare -A CONSULT_TRY=()
CONSULT_PARKED=0
CONSULT_PARK_UNTIL=0
for _v in CONSULT_MIN_INTERVAL_SEC CONSULT_MAX_TOKENS CONSULT_TIMEOUT_SEC CONSULT_BACKOFF_SEC CONSULT_PARK_MAX; do
  [[ "${!_v}" =~ ^[0-9]+$ ]] || printf -v "$_v" '%s' 0
done
(( CONSULT_MAX_TOKENS >= 64 )) || CONSULT_MAX_TOKENS=384
mkdir -p "$CONSULT_DIR"
if [[ -r "$CONSULT_TRIED" ]]; then
  CONSULT_TRY[$WID]=$(tr -cd '0-9,' <"$CONSULT_TRIED" 2>/dev/null || true)
fi

# Round-robin over real source files so consecutive consults differ; the
# worker's own offset spreads workers over different files.
_consult_sources() {
  local f
  for f in "$ROOT"/crates/*/src/*.rs "$ROOT"/scripts/continuous/*.sh "$ROOT"/scripts/continuous/*.py; do
    [[ -f "$f" ]] || continue
    printf '%s\n' "${f#"$ROOT"/}"
  done
}

# consult_step WID: persist one CodeFlow answer as a claimable insight.
consult_step() {
  local wid="$1" now last=0 n i=0 idx fsnap qf rf rel
  [[ "$CONSULT_ENABLED" == "1" ]] || return 0
  [[ -n "${CODEFLOW_API_KEY:-}" && -n "${CODEFLOW_BASE_URL:-}" ]] || return 0
  command -v curl >/dev/null 2>&1 || return 0
  command -v jq >/dev/null 2>&1 || return 0
  now=$(date +%s)
  [[ -r "$CONSULT_TS" ]] && last=$(cat "$CONSULT_TS" 2>/dev/null || echo 0)
  [[ "$last" =~ ^[0-9]+$ ]] || last=0
  if (( now - last < CONSULT_MIN_INTERVAL_SEC )); then
    echo "$(date -Is) worker $wid consult skipped (last $(( now - last ))s ago < ${CONSULT_MIN_INTERVAL_SEC}s)" >>"$LOG"
    return 0
  fi
  if (( now < CONSULT_PARK_UNTIL )); then
    echo "$(date -Is) worker $wid consult parked for $(( CONSULT_PARK_UNTIL - now ))s" >>"$LOG"
    return 0
  fi
  # Fleet-wide ceiling: every consult is one CodeFlow request, and workers (or
  # their subagents) respawn in a loop, so an unbounded count is unbounded
  # spend.  At the cap the worker idles at 0 requests instead.
  if (( CONSULT_MAX_TOTAL > 0 )); then
    local used=0
    [[ -r "$CONSULT_COUNT" ]] && used=$(tr -cd '0-9' <"$CONSULT_COUNT" 2>/dev/null || true)
    [[ "$used" =~ ^[0-9]+$ ]] || used=0
    if (( used >= CONSULT_MAX_TOTAL )); then
      echo "$(date -Is) worker $wid consult skipped (global cap $used/$CONSULT_MAX_TOTAL)" >>"$LOG"
      return 0
    fi
  fi
  # A worker that already answered NO-WORK for a consult at the same offset
  # would get the same excerpt (offset = now/600) and likely the same NO-WORK:
  # rotate past every offset this worker already tried (see the stamp below).
  local tried="${CONSULT_TRY[wid]:-}"
  rm -f "$CONSULT_FILE"
  fsnap=$(mktemp)
  _consult_sources >"$fsnap" 2>/dev/null || true
  n=$(wc -l <"$fsnap" 2>/dev/null || echo 0)
  if (( n == 0 )); then
    rm -f "$fsnap"
    return 0
  fi
  case "$wid" in
    a*) i="${wid#a}"; i="${i:-0}" ;;
    e*) i=$(( ${wid#e} + ${DSH_ANALYZE_WORKERS:-6} )) ;;
    *) i=0 ;;
  esac
  idx=$(( (now / 600 + i) % n + 1 ))
  local k=0
  while (( k < n )) && [[ ",${tried}," == *",${idx},"* ]]; do
    idx=$(( idx % n + 1 ))
    k=$(( k + 1 ))
  done
  rel=$(sed -n "${idx}p" "$fsnap")
  rm -f "$fsnap"
  [[ -n "$rel" ]] || return 0

  # CodeFlow has no filesystem access: a bare "请阅读文件 $rel" made the model
  # answer from memory (unverifiable / hallucinated advice) and every answer
  # was burned.  Ground it on a real, line-numbered excerpt from $rel instead;
  # without a usable excerpt the consult is skipped (0 requests, no waste).
  local q="${CONSULT_EXCERPT_LINES:-80}"
  [[ "$q" =~ ^[0-9]+$ ]] || q=80
  (( q >= 20 )) || q=20
  local excerpt="" start lines
  start=$(( (now + RANDOM) % n + 1 ))
  for _ in 0 1 2; do
    # `|| true`: awk exits 2 on a vanished file and `set -e` would kill the worker.
    excerpt=$(awk -v s="$start" -v q="$q" '
      NR >= s && NR < s + q { printf "%d\t%s\n", NR, $0 }' "$ROOT/$rel" 2>/dev/null) || true
    lines=$(printf '%s\n' "$excerpt" | wc -l)
    (( lines >= 10 )) && break
    start=1
  done
  lines=$(printf '%s\n' "$excerpt" | wc -l)
  if (( lines < 10 )); then
    echo "$(date -Is) worker $wid consult skipped (no excerpt for $rel)" >>"$LOG"
    return 0
  fi
  qf=$(mktemp)
  rf=$(mktemp)
  {
    printf '%s\n' "你是只读代码审查顾问。你没有文件系统访问，也不能声称读过任何文件；只根据下面给出的片段作答。" \
      "文件：$rel（第 ${start}-$(( start + q - 1 )) 行，行号在每行开头，制表符分隔）"
    printf '%s\n' "问题：这个片段里最值得做的一处【小而有证据】的改进是什么？"
    printf '%s\n' "要求：1) 引用片段中的真实函数名/常量/行号；2) 给出具体改法；3) 给出验证命令（cargo test -p <crate> / bash -n / python3 -m py_compile）；4) 片段里找不到证据就只回答 NO-WORK。" \
      "最多 6 行，不要寒暄。"
    printf '%s\n' '----- 片段开始 -----'
    printf '%s\n' "$excerpt"
    printf '%s\n' '----- 片段结束 -----'
  } >"$qf"
  if ! jq -n --arg m "${CODEFLOW_MODEL:-deepseek-ai/DeepSeek-V4.1-Flash}" --rawfile q "$qf" \
      --argjson mt "$CONSULT_MAX_TOKENS" \
      '{model:$m, messages:[{role:"system", content:"You are a read-only code reviewer with no tools and no filesystem access. Never claim to have read a file; answer only from the excerpt in the user message. Reply NO-WORK when the excerpt shows no evidenced defect."},{role:"user", content:$q}], max_tokens:$mt, reasoning_effort:"none"}' >"$rf" 2>/dev/null; then
    rm -f "$qf" "$rf"
    return 0
  fi
  # Reserve the request under the counter lock *before* sending: concurrent
  # workers can otherwise all pass the check above and overshoot the cap.
  local reserved=0
  if (( CONSULT_MAX_TOTAL > 0 )) && command -v flock >/dev/null 2>&1; then
    reserved=$( (
      flock -w 5 8 || { echo 0; exit 0; }
      used=0
      [[ -r "$CONSULT_COUNT" ]] && used=$(tr -cd '0-9' <"$CONSULT_COUNT" 2>/dev/null || true)
      [[ "$used" =~ ^[0-9]+$ ]] || used=0
      if (( used >= CONSULT_MAX_TOTAL )); then
        echo 0
        exit 0
      fi
      printf '%s\n' "$(( used + 1 ))" >"$CONSULT_COUNT.tmp.$$" && mv -f "$CONSULT_COUNT.tmp.$$" "$CONSULT_COUNT"
      echo 1
    ) 8>>"$CONSULT_DIR/.total.lock" 2>/dev/null || echo 0)
    if [[ "$reserved" != "1" ]]; then
      rm -f "$qf" "$rf"
      echo "$(date -Is) worker $wid consult skipped (global cap $CONSULT_MAX_TOTAL); 0 requests" >>"$LOG"
      return 0
    fi
  fi
  echo "$(date -Is) worker $wid consult -> $rel:${start}-$(( start + q - 1 )) ($lines lines)" >>"$LOG"
  local code
  code=$(curl -sS --max-time "$CONSULT_TIMEOUT_SEC" -o "$rf.out" -w '%{http_code}' \
    -H "Authorization: Bearer ${CODEFLOW_API_KEY}" -H 'Content-Type: application/json' \
    "${CODEFLOW_BASE_URL%/}/chat/completions" --data-binary @"$rf" 2>>"$CONSULT_ERR") || code=000
  rm -f "$qf" "$rf"
  if [[ "$code" != "200" ]]; then
    # Never log the request (it carries the key); only the status.
    echo "$(date -Is) worker $wid consult http=$code; idle" >>"$LOG"
    rm -f "$rf.out"
    return 0
  fi
  local answer
  answer=$(jq -r '.choices[0].message.content // ""' "$rf.out" 2>/dev/null | tr '\n' ' ' | sed 's/  */ /g')
  rm -f "$rf.out"
  if [[ -z "$answer" || "$answer" == *NO-WORK* ]]; then
    # Remember the offset so the next consult (after the park) reads another
    # file instead of re-sending the same excerpt.
    local keep="${CONSULT_TRY[$wid]:-}"
    CONSULT_TRY[$wid]="${keep:+$keep,}${idx}"
    keep="${CONSULT_TRY[$wid]}"
    keep="${keep:0:600}"
    keep="${keep%,*}"
    printf '%s\n' "$keep" >"$CONSULT_TRIED" 2>/dev/null || true
    echo "$(date -Is) worker $wid consult empty/NO-WORK for $rel; idle" >>"$LOG"
    return 0
  fi
  printf '%s\n' "$answer" >"$CONSULT_DIR/$wid.answer"
  python3 "$ROOT/scripts/continuous/rpm-consumer.py" --add-entries --wid "$wid" \
    --tag code --texts-file "$CONSULT_DIR/$wid.answer" >>"$LOG" 2>&1 || true
  rm -f "$CONSULT_DIR/$wid.answer"
  printf 'KEYS:\n## 本次工单（CodeFlow 咨询）\n' >"$CONSULT_FILE"
  # No key list: this is a one-shot section, and re-exporting the agent key
  # into the file showed up as "keys=<agent key>" in the run header.
  printf -- '%s\n' "<!-- consult-file rel=$rel -->" >>"$CONSULT_FILE"
  printf -- '- 咨询对象：%s（本文件真实源码，先 read 再核实）\n' "$rel" >>"$CONSULT_FILE"
  printf -- '- 回答（低可信，必须核实；不成立就写「不成立」并跳过）：%s\n' "${answer:0:800}" >>"$CONSULT_FILE"
  echo "$(date -Is) worker $wid consult persisted ($(wc -c <"$CONSULT_FILE") bytes)" >>"$LOG"
  return 0
}
GUARD_FILE="${DSH_GUARD_FILE:-$ROOT/scripts/continuous/whale-guard.md}"

# Run-local work list (written by rpm-consumer.py --once): reviewed CodeFlow
# insights are consumed at most once, by exactly one worker.
SECTIONS="$RUNTIME/workers/sections"
mkdir -p "$SECTIONS"
MY_SECTION="$SECTIONS/$WID.md"

# Top advisory lines from a focus file (headers/HTML comments skipped).
focus_snippet() {
  local file="$1" limit="${2:-8}" line out=""
  [[ -f "$file" ]] || { printf ''; return 0; }
  while IFS= read -r line; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in ''|'#'*|'<!--'*|'('*) continue ;; esac
    line="${line#- }"
    out+="- ${line:0:180}"$'\n'
    limit=$(( limit - 1 ))
    (( limit > 0 )) || break
  done <"$file"
  printf '%s' "$out"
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
  # Replay what the previous run concluded: without it a fresh session re-does
  # the same analysis, and the 结论 never reaches the next run (答完即丢).
  if [[ "$MODE" == "analyze" && -s "$LAST_OUT" ]]; then
    task+=$'\n\n【上一轮结论（本 worker 自己写的，避免重复劳动；先核实再继续）】\n'"$(tail -c "$REPLAY_CHARS" "$LAST_OUT")"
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
  #    something" run would only answer and be discarded (空转).  With the
  #    hammer paused nothing else fills the insight store, so the worker first
  #    asks CodeFlow itself (consult_step) and feeds that answer back in.
  rm -f "$MY_SECTION"
  if [[ -f "$ROOT/scripts/continuous/rpm-consumer.py" ]]; then
    if ! python3 "$ROOT/scripts/continuous/rpm-consumer.py" --wid "$WID" --out "$MY_SECTION" >>"$LOG" 2>&1; then
      echo "$(date -Is) worker $WID consumer failed; idle ${SLEEP_SEC}s" >>"$LOG"
    fi
    if ! grep -q '^## ' "$MY_SECTION" 2>/dev/null; then
      consult_step "$WID"
      python3 "$ROOT/scripts/continuous/rpm-consumer.py" --wid "$WID" \
        --section-file "$CONSULT_FILE" --out "$MY_SECTION" >>"$LOG" 2>&1 || true
    fi
  else
    printf '## 本次工单\n- 无消费者（rpm-consumer.py 缺失）；只做只读分析。\n' >"$MY_SECTION"
  fi
  # An empty section (or one without a "## " work block) == nothing to do.
  if [[ ! -s "$MY_SECTION" ]] || ! grep -q '^## ' "$MY_SECTION"; then
    echo "$(date -Is) worker $WID no claimable insight; idle ${SLEEP_SEC}s (no request spent)" >>"$LOG"
    sleep "$SLEEP_SEC"
    continue
  fi
  KEYS=$(sed -n '1s/^KEYS://p' "$MY_SECTION")
  FROM_CONSULT=0
  grep -q '^## 本次工单（CodeFlow 咨询）' "$MY_SECTION" && FROM_CONSULT=1

  echo "$runs $(date +%s)" >"$CURRENT_RUN" 2>/dev/null || true
  rc=0
  # Capture only THIS run's output into its own file: grepping the tail of the
  # whole log let a previous run's error trigger a bogus resume and, worse,
  # commit keys for a run that never answered.
  RUN_OUT_FILE=$(mktemp "$RUNTIME/workers/dsh-run-${WID}.XXXXXX" 2>/dev/null || true)
  DSH_RESUME_SID=""
  {
    echo "==== $(date -Is) worker=$WID run=$runs/$MAX_RUNS cwd=$WORKDIR keys=$KEYS ===="
    cd "$WORKDIR"
    # A run can legitimately last up to RUN_TIMEOUT; without this ticker the
    # heartbeat freezes and status/supervisor mistake a busy worker for a dead
    # one (then respawn it into a second, redundant request).
    ( while :; do echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true; sleep 30; done ) &
    HB_TICKER=$!
    # `headless` is the one-shot profile: the whale profile is the web app, whose
    # `--session-id` does not exist, so the transient-error resume below failed
    # with "unknown option" and every error was 答完即丢.  A bare `--session-id`
    # is therefore only passed when resuming a known session.
    : >"$LAST_OUT" 2>/dev/null || true
    DSH_ARGS=("${PATCH_ARGS[@]}" --profile "${DSH_PROFILE:-headless}" --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR")
    if [[ -n "${DSH_RESUME_SID:-}" ]]; then DSH_ARGS+=(--session-id "$DSH_RESUME_SID"); fi
    # `headless` refuses an empty task ("a task is required") and exits without
    # calling a model; build_task always starts with $TASK, but a broken build
    # must not become a silent no-op run.
    TASK_TEXT=$(build_task)
    if [[ -z "${TASK_TEXT//[[:space:]]/}" ]]; then
      echo "$(date -Is) worker $WID build_task produced no task; idle ${SLEEP_SEC}s" >>"$LOG"
      rc=125
    else
      timeout -k 30 "$RUN_TIMEOUT" dsh "${DSH_ARGS[@]}" "$TASK_TEXT" >"$RUN_OUT_FILE" 2>&1 || rc=$?
    fi
    cat "$RUN_OUT_FILE" >>"$LOG" 2>/dev/null || true
    kill "$HB_TICKER" 2>/dev/null || true
    wait "$HB_TICKER" 2>/dev/null || true
    echo "dsh_exit:$rc"
  } >>"$LOG" 2>&1 || true
  # Bounded slice of this run's output (a long run must not fill memory).
  RUN_OUT=$(tail -n 2000 "$RUN_OUT_FILE" 2>/dev/null || true)
  # 2) Retry the SAME session once on a transient model error: a completed
  #    dsh session can be resumed, so "答完即丢" (a finished-but-failed run)
  #    gets one continuation instead of a fresh, contextless prompt.
  # `${DSH_RETRY_ON_ERROR:-1} != 0` was true for an *empty* value (env-lib
  # defines it nowhere and supervisor.sh exports DSH_RETRY_ON_ERROR=), so every
  # transient model error was never retried; `:-` on both sides fixes that.
  if [[ "$rc" -ne 124 && "${DSH_RETRY_ON_ERROR:-1}" != "0" ]]; then
    if printf '%s' "$RUN_OUT" | grep -q 'llm-pi-ai:.*error\|turn_end.*"kind":"error"' && \
       ! printf '%s' "$RUN_OUT" | grep -q 'MISSING_CREDENTIAL'; then
      SID=$(printf '%s' "$RUN_OUT" | sed -n 's/.*"sessionId":"\(session-[^"]*\)".*/\1/p' | tail -n 1)
      if [[ -n "$SID" ]]; then
        echo "$(date -Is) worker $WID run=$runs transient model error; resuming $SID once" >>"$LOG"
        resume_rc=0
        timeout -k 30 "$RUN_TIMEOUT" dsh "${PATCH_ARGS[@]}" --profile "${DSH_PROFILE:-headless}" --session-id "$SID" \
          --approval-policy never --permission-mode danger-full-access \
          --add-dir "$ROOT" --add-dir "$WORKDIR" "继续上一轮未完成的任务。" >>"$LOG" 2>&1 \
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
  # Keep the final message (the 结论 the next run replays) before discarding the
  # per-run file.  The log itself is append-only and shared across runs.
  if [[ "$MODE" == "analyze" && -s "$RUN_OUT_FILE" ]]; then
    tail -c "$REPLAY_CHARS" "$RUN_OUT_FILE" >"$LAST_OUT" 2>/dev/null || true
  fi
  rm -f "$RUN_OUT_FILE" 2>/dev/null || true

  # 1b) Self-verify: a "successful" dsh run that never called a model (e.g.
  #     MISSING_CREDENTIAL) or made zero edits in edit mode is spin, not work.
  if [[ -f "$LOG" ]]; then
    printf '%s' "$RUN_OUT" | grep -q 'MISSING_CREDENTIAL' \
      && echo "$(date -Is) worker $WID run=$runs ended without a model (MISSING_CREDENTIAL); idle ${SLEEP_SEC}s" >>"$LOG"
    if [[ "$MODE" == "edit" ]]; then
      if git -C "$WORKDIR" status --porcelain 2>/dev/null | grep -q .; then
        echo "$(date -Is) worker $WID run=$runs produced worktree changes (git-sync snapshots)" >>"$LOG"
      else
        echo "$(date -Is) worker $WID run=$runs made no changes" >>"$LOG"
      fi
    fi
  fi

  # 2) Mark consumed only when the run actually finished (timeout 124 = no).
  #    A consult section is one-shot either way: reusing it would spend a run
  #    on an answer this worker already acted on.  A run that answered NO-WORK
  #    committed nothing, so it must not be recorded as worked either.
  NO_WORK=0
  if printf '%s' "$RUN_OUT" | grep -q 'NO-WORK'; then NO_WORK=1; fi
  if [[ "$rc" -ne 124 && -n "$KEYS" ]] && (( NO_WORK == 0 )); then
    python3 "$ROOT/scripts/continuous/rpm-consumer.py" --commit --wid "$WID" --keys "$KEYS" >>"$LOG" 2>&1 || true
  fi
  # 3) An unproductive run (insight rejected as NO-WORK, or the run failed) leaves
  #    the claim held for RPM_DISPATCH_HOLD_SEC (600s).  Without a matching idle
  #    the loop immediately re-selects an *empty* section, sleeps SLEEP_SEC (60)
  #    and burns a dsh start on nothing: the 60s-spin seen in the worker logs.
  if (( NO_WORK == 1 )); then
    HOLD_SEC="${RPM_DISPATCH_HOLD_SEC:-600}"
    [[ "$HOLD_SEC" =~ ^[0-9]+$ ]] || HOLD_SEC=600
    (( HOLD_SEC > SLEEP_SEC )) || HOLD_SEC=$SLEEP_SEC
    echo "$(date -Is) worker $WID run=$runs answered NO-WORK; idle ${HOLD_SEC}s (claim held, no re-select)" >>"$LOG"
    sleep "$HOLD_SEC"
  elif [[ "$rc" -eq 124 ]]; then
    echo "$(date -Is) worker $WID run=$runs timed out; claim released for re-dispatch" >>"$LOG"
  fi
  # The consult section is one-shot whatever path consumed it: if it was fed
  # through --section-file it is gone next round anyway, but a file left on
  # disk gets re-offered on every later run (the same answer re-worked
  # forever).  Only a run that actually read it may retire it, and only a
  # *finished* one (rc != 124) may stamp CONSULT_TS.
  if (( FROM_CONSULT )) || [[ -f "$CONSULT_FILE" ]]; then
    if [[ "$rc" -eq 0 ]] && (( NO_WORK == 1 )); then
      CONSULT_PARKED=$(( CONSULT_PARKED + 1 ))
      echo "$(date -Is) worker $WID consult answered NO-WORK; park ${CONSULT_BACKOFF_SEC}s after $CONSULT_PARKED empty consult(s)" >>"$LOG"
    else
      CONSULT_PARKED=0
    fi
    rm -f "$CONSULT_FILE"
    if [[ "$rc" -ne 124 ]]; then date +%s >"$CONSULT_TS" 2>/dev/null || true; fi
    if (( CONSULT_PARKED >= CONSULT_PARK_MAX )); then
      CONSULT_PARK_UNTIL=$(( $(date +%s) + CONSULT_BACKOFF_SEC ))
      CONSULT_PARKED=0
      echo "$(date -Is) worker $WID CodeFlow consult unproductive ($CONSULT_PARK_MAX x NO-WORK); pause until $CONSULT_PARK_UNTIL" >>"$LOG"
    fi
  fi
  rm -f "$MY_SECTION"
done
=======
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
>>>>>>> wha1/we1
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
