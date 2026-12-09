#!/usr/bin/env bash
# One dsh worker loop: run `dsh` repeatedly with a single fixed task.
#
# Usage: dsh-worker-loop.sh <WID> [analyze|edit] [LOGPATH]
#
# * Logs to LOGPATH when given (the supervisor passes
#   .runtime/logs/dsh-worker-<WID>.log), otherwise the same path is derived.
# * Between runs it sleeps DSH_WORKER_SLEEP_SEC (default 60) plus 0..jitter so
#   the same prompt is never re-issued immediately (answer-and-discard spin).
# * Exits 0 after DSH_WORKER_MAX_RUNS (default 2) consecutive runs so the
#   supervisor can replace the process with fresh context.  3 was one run too
#   many: after a committed insight the claim is spent (is_workable), so the
#   3rd run re-ran the same task with no new work and only re-checked it.
# * Holds .runtime/workers/<name>.lock so only one loop (and thus one dsh)
#   runs per worker; a second copy exits immediately.
# * Every child `dsh` runs under `timeout DSH_RUN_TIMEOUT_SEC`.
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
#   DSH_CONSULT_PARK_MAX (2), DSH_CONSULT_LINES (1 claimable line/answer).
# * Runs use the one-shot `headless` profile (DSH_PROFILE overrides).  An
#   analyze run's final message is kept in .runtime/workers/dsh-worker-<WID>.last
#   and replayed into the next run (DSH_REPLAY_CHARS, 1500), so findings are not
#   thrown away when the session ends (答完即丢).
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
# A malformed inherited GIT_CONFIG_COUNT (missing GIT_CONFIG_KEY_n) makes every
# git command exit 128, which silently breaks the edit-worktree setup below and
# the "made no changes" self-check -- the worker then looks idle after real work.
# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/git-env.sh" ]]; then
  source "$ROOT/scripts/continuous/git-env.sh"
elif [[ -f "$RUNTIME/git-env.sh" ]]; then
  source "$RUNTIME/git-env.sh"
fi
export DSH_PERMISSION_MODE="${DSH_PERMISSION_MODE:-danger-full-access}"

WID="${1:?worker id}"
MODE="${2:-analyze}"
LOG="${3:-$RUNTIME/logs/dsh-worker-${WID}.log}"
# Exact name, not substring: `*"1"*` also matched dsh-worker-10.log, so worker
# 1 was told its own log was foreign and re-derived the canonical path anyway.
if [[ "$(basename "$LOG")" != "dsh-worker-${WID}.log" ]]; then
  # Never log into another worker's file (supervisor/status read per-WID logs).
  LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
fi
WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees" "$RUNTIME/workers"

SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-60}"
JITTER_SEC="${DSH_WORKER_JITTER_SEC:-30}"
MAX_RUNS="${DSH_WORKER_MAX_RUNS:-2}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-1800}"
# Consecutive claim-less rounds (see the no-claim branch): sleep stays at
# SLEEP_SEC for the first two, then grows linearly up to this cap.
EMPTY_BACKOFF_MAX="${DSH_EMPTY_BACKOFF_MAX_SEC:-900}"
EMPTY_BACKOFF_SEC="${DSH_EMPTY_BACKOFF_SEC:-300}"
[[ "$EMPTY_BACKOFF_MAX" =~ ^[0-9]+$ ]] || EMPTY_BACKOFF_MAX=900
[[ "$EMPTY_BACKOFF_SEC" =~ ^[0-9]+$ ]] || EMPTY_BACKOFF_SEC=300
EMPTY_ROUNDS=0
[[ "$SLEEP_SEC" =~ ^[0-9]+$ ]] || SLEEP_SEC=60
[[ "$JITTER_SEC" =~ ^[0-9]+$ ]] || JITTER_SEC=30
[[ "$MAX_RUNS" =~ ^[0-9]+$ ]] || MAX_RUNS=2
[[ "$RUN_TIMEOUT" =~ ^[0-9]+$ ]] || RUN_TIMEOUT=1800
(( MAX_RUNS >= 1 )) || MAX_RUNS=1

# One loop per worker.  The lock fd (9) is inherited by the child dsh, so a
# second loop started for the same WID cannot slip in while dsh still runs.
# `flock -n 9` was NOT that check: with fd 9 already open (inherited from the
# parent supervisor) util-linux flock(1) locks the *open file description*
# this process shares with the holder, so a second copy always "acquired"
# the lock and exited only on some later failure.  `exec 9>` also opens the
# file read-write, so lockers that open it read-only (start-all / rpm-ctl
# probes) are refused instead of seeing the holder.  Use a fresh
# read-only-of-the-holder description and -E to keep "busy" distinct from
# "flock missing/failed" (a missing flock must not make the loop exit).
LOCK_FILE="$RUNTIME/workers/dsh-worker-${WID}.lock"
exec 9>>"$LOCK_FILE"
if command -v flock >/dev/null 2>&1; then
  rc=0; flock -n -E 75 9 || rc=$?
  if (( rc == 75 )); then
    echo "$(date -Is) worker $WID already running (lock held); exit" >>"$LOG"
    exit 0
  fi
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

TASK="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

# Transcript of the previous run's last message, replayed into the NEXT run.
# Each run is a fresh, contextless `dsh` session, so the 结论 an analyze worker
# writes at the end of run N (the only place its findings exist) was dropped:
# the next run started from scratch -- 答完即丢.  The file is run-scoped and
# truncated before every run; edit workers do not replay (they change files).
LAST_OUT="$RUNTIME/workers/dsh-worker-${WID}.last"
REPLAY_CHARS="${DSH_REPLAY_CHARS:-1500}"
[[ "$REPLAY_CHARS" =~ ^[0-9]+$ ]] || REPLAY_CHARS=1500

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
# One grounded consult per worker may publish several distinct defects, but
# only the first is ever worked: the extra claimable rows are re-offered to
# every worker and each of those runs can only answer NO-WORK (答完即丢 空转).
# Keep at most this many lines of one answer as claimable insights.
# Default 1: a run works only its first key (the header line), so line 2 was
# published as a claimable row nobody ever worked -- it stayed pending until
# expiry and was re-offered to other workers (答完即丢 空转).
CONSULT_LINES="${DSH_CONSULT_LINES:-1}"
[[ "$CONSULT_LINES" =~ ^[0-9]+$ ]] && (( CONSULT_LINES >= 1 )) || CONSULT_LINES=1
# Source files this worker already consulted for a claim (survives respawns,
# like CONSULT_TRIED).  The excerpt start was random, so after answering NO-WORK
# for file F at offset 1 the very next consult could land on the *same* F at
# another function and produce a near-duplicate answer -- a request spent to
# re-ask a question that was already answered (答完即丢 空转).  A file that did
# yield a claim is not pinned: a later, different excerpt of it may be new work.
CONSULT_FILES_DONE="$CONSULT_DIR/$WID.files"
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
  # While the hammer is paused the consult is the ONLY producer of work, and
  # the rate limit plus the 600s dispatch hold left every worker idle (105
  # "no claimable work" rounds in the logs).  The global consult cap
  # (DSH_CONSULT_MAX_TOTAL) still bounds total spend, so skip only the
  # per-worker interval then; a running hammer already feeds the queue.
  if ! whale_rpm_paused && (( now - last < CONSULT_MIN_INTERVAL_SEC )); then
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
  local tried="${CONSULT_TRY[wid]:-}" done_files=" "
  if [[ -r "$CONSULT_FILES_DONE" ]]; then
    done_files=" $(tr '\n' ' ' <"$CONSULT_FILES_DONE" 2>/dev/null || true) "
  fi
  rm -f "$CONSULT_FILE"
  fsnap=$(mktemp)
  _consult_sources >"$fsnap" 2>/dev/null || true
  n=$(wc -l <"$fsnap" 2>/dev/null || echo 0)
  if (( n == 0 )); then
    rm -f "$fsnap"
    return 0
  fi
  # Same slot formula as rpm-consumer.py worker_offset(): `e<i>` sits *after*
  # the analyze workers, so e0 is n_analyze and not the bare index (which made
  # e0 read a0's file and e1 read a1's -- the edit workers never covered their
  # own slice).  Both counts are guarded: `% 0` or `set -u` would kill the loop.
  local n_an="${DSH_ANALYZE_WORKERS:-6}" n_ed="${DSH_EDIT_WORKERS:-2}"
  [[ "$n_an" =~ ^[0-9]+$ ]] || n_an=6
  [[ "$n_ed" =~ ^[0-9]+$ ]] || n_ed=2
  (( n_an >= 1 )) || n_an=1
  (( n_ed >= 1 )) || n_ed=1
  case "$wid" in
    a*) i="${wid#a}"; i="${i:-0}"; i=$(( i % n_an )) ;;
    e*) i="${wid#e}"; i="${i:-0}"; i=$(( n_an + i % n_ed )) ;;
    *) i=0 ;;
  esac
  idx=$(( (now / 600 + i) % n + 1 ))
  # First pass: the slot and the next free offsets, but only for files this
  # worker has not consulted yet (see CONSULT_FILES_DONE).  Second pass: any
  # file at all, in the old order, when every file has been seen once -- the
  # tree is finite, so the worker must not go silent forever.
  local k=0 rel="" pass cand
  for pass in 1 2; do
    for k in $(seq 0 $(( n - 1 ))); do
      cand=$(( (idx - 1 + k) % n + 1 ))
      rel=$(sed -n "${cand}p" "$fsnap")
      [[ -n "$rel" ]] || continue
      if (( pass == 2 )) || [[ "$done_files" != *" $rel "* ]]; then
        idx=$cand
        break 2
      fi
      rel=""
    done
  done
  rm -f "$fsnap"
  [[ -n "$rel" ]] || return 0

  # CodeFlow has no filesystem access: a bare "请阅读文件 $rel" made the model
  # answer from memory (unverifiable / hallucinated advice) and every answer
  # was burned.  Ground it on a real, line-numbered excerpt from $rel instead;
  # without a usable excerpt the consult is skipped (0 requests, no waste).
  local q="${CONSULT_EXCERPT_LINES:-80}"
  [[ "$q" =~ ^[0-9]+$ ]] || q=80
  (( q >= 20 )) || q=20
  # Start the excerpt at a real line boundary.  `start` used to be random over
  # the whole file, so most consults began mid-item: the model got a fragment
  # with no signature or fn header and answered NO-WORK, burning the request
  # and parking the worker.  Candidates are the `fn`/`def`/`struct`/`impl`/
  # `pub` lines; fall back to the random line when the file has none.
  local starts=() excerpt="" start lines
  mapfile -t starts < <(awk -v q="$q" '
    /^[[:space:]]*(pub(\([a-z]+\))?[[:space:]]+)?(async[[:space:]]+)?(unsafe[[:space:]]+)?(fn|def|struct|enum|impl|trait|class|mod|const|static)[[:space:](]|^[[:space:]]*pub[[:space:]]/ {
      print NR
    }' "$ROOT/$rel" 2>/dev/null | head -n 400) || true
  if (( ${#starts[@]} > 0 )); then
    start=${starts[$(( RANDOM % ${#starts[@]} ))]}
  else
    start=$(( (now + RANDOM) % n + 1 ))
  fi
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
  # Redirect on `flock` itself, not on the subshell: `) 8>>file` re-opens fd 8
  # in every command of the subshell, so the lock lived on a description only
  # the *current* command held and concurrent reservations interleaved
  # (lost increments => the cap was not a cap).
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
    ) 8>>"$CONSULT_DIR/.total.lock" 2>/dev/null || echo 0) 8>>"$CONSULT_DIR/.total.lock"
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
    # The reservation above counts a *request*, so give it back when no
    # request reached CodeFlow: a timeout/refused connection (000) or an
    # upstream 5xx gateway error burned the fleet-wide cap without asking
    # anything (observed: http=000 timeouts and http=502/521).  4xx still
    # counts (the request was made and rejected).
    case "$code" in
      000|502|503|504|521|522|524)
        if (( reserved == 1 )) && command -v flock >/dev/null 2>&1; then
          (
            flock -w 5 8 || exit 0
            used=0
            [[ -r "$CONSULT_COUNT" ]] && used=$(tr -cd '0-9' <"$CONSULT_COUNT" 2>/dev/null || true)
            [[ "$used" =~ ^[0-9]+$ ]] || used=0
            (( used > 0 )) && printf '%s\n' "$(( used - 1 ))" >"$CONSULT_COUNT.tmp.$$" && \
              mv -f "$CONSULT_COUNT.tmp.$$" "$CONSULT_COUNT"
          ) 8>>"$CONSULT_DIR/.total.lock" 2>/dev/null || true
        fi
        ;;
    esac
    echo "$(date -Is) worker $wid consult http=$code; idle (reservation $([[ "$code" =~ ^(000|50[234]|52[124])$ ]] && echo refunded || echo kept))" >>"$LOG"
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
    # Remember the file too: the excerpt start is random, so the next consult
    # could re-ask the same file at another function and only get a near
    # duplicate of this answer back.
    printf '%s\n' "$rel" >>"$CONSULT_FILES_DONE" 2>/dev/null || true
    echo "$(date -Is) worker $wid consult empty/NO-WORK for $rel; idle" >>"$LOG"
    return 0
  fi
  # Every consult is a paid CodeFlow request: keep the raw answer so a
  # request that does not become a claim (duplicate text) is still auditable
  # instead of vanishing with the temp file (答完即丢 at the last hop).
  printf '{"ts":%s,"wid":"%s","file":"%s","start":%s,"content":%s}\n' \
    "$(date +%s)" "$wid" "$rel" "$start" \
    "$(printf '%s' "$answer" | jq -Rs . 2>/dev/null || printf '""')" \
    >>"$CONSULT_DIR/answers.jsonl" 2>/dev/null || true
  # Persist only the first CONSULT_LINES non-empty lines as claimable rows.
  # Only the first line is actually worked (see CONSULT_LINES above), so its
  # key -- published by --print-keys -- is what this run commits.  Leaving
  # KEYS empty committed nothing: the worked row kept cycles=0 and was
  # re-offered to every worker, and each of those runs could only answer
  # NO-WORK (答完即丢 空转).
  printf '%s\n' "$answer" | grep -v '^[[:space:]]*$' | head -n "$CONSULT_LINES" \
    >"$CONSULT_DIR/$wid.answer"
  local first_key
  # --owner marks the row one-shot: once this worker commits it, no worker
  # (the owner included) is ever offered it again (rpm-consumer.py is_workable).
  first_key=$(python3 "$ROOT/scripts/continuous/rpm-consumer.py" --add-entries \
    --wid "$wid" --owner "$wid" --tag code --texts-file "$CONSULT_DIR/$wid.answer" --print-keys \
    2>>"$LOG" | head -n 1 || true)
  rm -f "$CONSULT_DIR/$wid.answer"
  if [[ -z "$first_key" ]]; then
    # --add-entries dedupes by content key and prints nothing for an answer
    # that is already in the store.  Writing "KEYS:\n## ..." anyway made the
    # next round claim an EMPTY section, run dsh on it, commit nothing and
    # sleep: the same answer re-answered forever (答完即丢 空转).  With no
    # claim, let the no-claim branch back off instead.
    echo "$(date -Is) worker $wid consult duplicate (no new key for $rel); not queued" >>"$LOG"
    return 0
  fi
  # The key is a sha1 of the answer text, not the agent key: safe to export.
  printf 'KEYS:%s\n## 本次工单（CodeFlow 咨询）\n' "$first_key" >"$CONSULT_FILE"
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
  # Only *unspent* rows, through the same gate the claim uses
  # (rpm-consumer.py --export).  Printing the first 3 rows of
  # rpm-insights.json handed the worker answers it had already worked and
  # committed as a claim -- the same text came back every run (答完即丢 空转)
  # while the claimable queue sat unseen.
  if [[ -f "$ROOT/scripts/continuous/rpm-consumer.py" ]]; then
    local fresh
    fresh=$(RPM_EXPORT_WID="$WID" timeout 10 python3 "$ROOT/scripts/continuous/rpm-consumer.py" --export - 2>>"$LOG" || true)
    if [[ -n "$fresh" ]]; then
      task+="$fresh"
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
  CONSUMER_RC=0
  if [[ -f "$ROOT/scripts/continuous/rpm-consumer.py" ]]; then
    if ! python3 "$ROOT/scripts/continuous/rpm-consumer.py" --wid "$WID" --out "$MY_SECTION" >>"$LOG" 2>&1; then
      CONSUMER_RC=1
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
    # A round with no claim must not sleep: consult_step already writes a fresh
    # grounded claim for the *next* round (rpm-consumer.py --add-entries), so
    # sleeping here idled the worker for SLEEP_SEC with a claimable row in the
    # store -- the spin the logs showed as "consult skipped (last Ns ago)".
    # Retry at once when the consult produced something, else sleep, and back
    # off only on consecutive empty rounds so a broken source cannot spin.
    if [[ -s "$CONSULT_FILE" ]] && grep -q '^## ' "$CONSULT_FILE"; then
      EMPTY_ROUNDS=0
      echo "$(date -Is) worker $WID consult produced a claim; working it next (no idle)" >>"$LOG"
      continue
    fi
    EMPTY_ROUNDS=$(( EMPTY_ROUNDS + 1 ))
    # Honest label: "insight" implied the RPM pipeline was starved even when
    # the taskboard queue or the global consult cap was the real reason.
    _why="queue empty (insights/taskboard/consult)"
    (( CONSUMER_RC )) && _why="consumer error (see log above)"
    # consult_step logs its own precise reason (interval / park / global cap);
    # label the round from that line instead of implying the queue was empty.
    _cskip=$(grep -E "worker $WID consult skipped" "$LOG" 2>/dev/null | tail -n 1 || true)
    if (( CONSUMER_RC == 0 )) && [[ -n "$_cskip" ]]; then
      _why="no new claim; ${_cskip#*consult }"
    fi
    # Back off fast from an empty queue.  An insight claimed by this worker is
    # held for RPM_DISPATCH_HOLD_SEC (600s) after a NO-WORK, so a fresh claim
    # cannot appear sooner than that: backing off 60s..600s over ~20 rounds
    # spent the window idle.  The first backoff is already DSH_EMPTY_BACKOFF_SEC
    # (300) and doubles up to DSH_EMPTY_BACKOFF_MAX_SEC (900); a claim that
    # does appear wakes the worker through the consult continue above.
    _idle=$SLEEP_SEC
    if (( EMPTY_ROUNDS >= 1 )); then
      _idle=$EMPTY_BACKOFF_SEC
      if (( EMPTY_ROUNDS > 1 )); then
        _idle=$(( EMPTY_BACKOFF_SEC * (1 << (EMPTY_ROUNDS - 1)) ))
      fi
      (( _idle > EMPTY_BACKOFF_MAX )) && _idle=$EMPTY_BACKOFF_MAX
    fi
    echo "$(date -Is) worker $WID no claimable work ($_why); idle ${_idle}s (no request spent, empty_rounds=$EMPTY_ROUNDS)" >>"$LOG"
    sleep "$_idle"
    continue
  fi
  EMPTY_ROUNDS=0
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
  # Reset per run: a resume output from a previous run must never be replayed.
  RESUMED_OUT=""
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
        RESUME_OUT_FILE=$(mktemp "$RUNTIME/workers/dsh-resume-${WID}.XXXXXX" 2>/dev/null || true)
        timeout -k 30 "$RUN_TIMEOUT" dsh "${PATCH_ARGS[@]}" --profile "${DSH_PROFILE:-headless}" --session-id "$SID" \
          --approval-policy never --permission-mode danger-full-access \
          --add-dir "$ROOT" --add-dir "$WORKDIR" "继续上一轮未完成的任务。" \
          >"${RESUME_OUT_FILE:-/dev/null}" 2>&1 \
          || resume_rc=$?
        # Tee the resume into the log AND into this run's output, so LAST_OUT /
        # the NO-WORK scan below see the conclusion the resume produced.
        if [[ -n "${RESUME_OUT_FILE:-}" && -s "$RESUME_OUT_FILE" ]]; then
          cat "$RESUME_OUT_FILE" >>"$LOG" 2>/dev/null || true
          RUN_OUT+=$'\n'"$(tail -n 2000 "$RESUME_OUT_FILE" 2>/dev/null || true)"
        fi
        echo "dsh_resume_exit:$resume_rc" >>"$LOG"
        # A failed resume must not count as "finished": keep the keys
        # claimable instead of blocking them for RPM_INSIGHT_REUSE_SEC.
        if [[ "$resume_rc" -ne 0 ]]; then rc=124; fi
        # Only a SUCCESSFUL resume replaces the conclusion; otherwise this run
        # keeps its original LAST_OUT below.
        if [[ -s "${RESUME_OUT_FILE:-}" ]]; then RESUMED_OUT="$RESUME_OUT_FILE"; fi
        rm -f "${RESUME_OUT_FILE:-}" 2>/dev/null || true
      fi
    fi
  fi
  echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true
  cd "$ROOT"
  # Keep the final message (the 结论 the next run replays) before discarding the
  # per-run file.  The log itself is append-only and shared across runs.
  # Ordering matters: this used to run BEFORE the transient-error resume above,
  # so a resumed run's conclusion was never replayed -- 答完即丢 at the last hop.
  # After a successful resume the resume's own output is the real conclusion.
  if [[ "$MODE" == "analyze" ]]; then
    if [[ -n "${RESUMED_OUT:-}" ]]; then
      tail -c "$REPLAY_CHARS" "$RESUMED_OUT" >"$LAST_OUT" 2>/dev/null || true
    elif [[ -s "$RUN_OUT_FILE" ]]; then
      tail -c "$REPLAY_CHARS" "$RUN_OUT_FILE" >"$LAST_OUT" 2>/dev/null || true
    fi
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
  #    Commit per key: the old rule dropped *every* key as soon as the output
  #    contained "NO-WORK" anywhere, so a run that landed one insight and
  #    rejected the next one with 不成立 (the work-order's own wording) was
  #    recorded as having worked nothing and held its claim for 600s; the
  #    other workers were then offered it and could only answer NO-WORK
  #    (答完即丢 空转).  A key whose own entry in the section is marked
  #    NO-WORK / 不成立 is recorded with --reject: it is never re-offered
  #    (rpm-consumer.py is_workable), because re-offering it could only yield
  #    the same NO-WORK.  Every other finished run is committed.
  NO_WORK=0
  NO_WORK_KEYS=""
  WORKED_KEYS=0
  if [[ "$rc" -ne 124 && -n "$KEYS" ]]; then
    IFS=',' read -r -a _KEYS_ARR <<<"$KEYS"
    for _k in "${_KEYS_ARR[@]}"; do
      [[ -n "$_k" ]] || continue
      # The entry is the "- " line carrying the insight's key.
      # Skip the "KEYS:k1,k2" header: it contains every key, so matching it
      # would attribute the first entry's verdict to all of them.
      _entry=$(grep -v '^KEYS:' "$MY_SECTION" 2>/dev/null | grep -F -- "$_k" | head -n 1 || true)
      if [[ -n "$_entry" ]] && printf '%s' "$_entry" | grep -qiE 'NO-WORK|NO_WORK|不成立'; then
        NO_WORK_KEYS="${NO_WORK_KEYS:+$NO_WORK_KEYS,}$_k"
        python3 "$ROOT/scripts/continuous/rpm-consumer.py" --reject --wid "$WID" --keys "$_k" >>"$LOG" 2>&1 || true
      else
        python3 "$ROOT/scripts/continuous/rpm-consumer.py" --commit --wid "$WID" --keys "$_k" >>"$LOG" 2>&1 || true
        WORKED_KEYS=$(( WORKED_KEYS + 1 ))
      fi
    done
  fi
  # A rejected consult row stays rejected (--reject above); it is NOT committed
  # here.  Committing it overwrote the reject stamp with ts_consumed, so the row
  # counted as worked (cycles=1) although this run only said NO-WORK -- a
  # re-work of a done answer (答完即丢 空转).  The section is retired below
  # regardless, so it is never handed out again either way.
  # NO-WORK is read from THIS run's own conclusion only.  The work section
  # carries the global guard (whale-guard.md) and the work-order text, both of
  # which contain "NO-WORK"; a bare `grep -q 'NO-WORK' "$RUN_OUT"` (dsh echoes
  # its prompt) therefore matched every run, even one that landed a key whose
  # entry line did not literally spell NO-WORK.  That parked the worker for
  # RPM_DISPATCH_HOLD_SEC (600s) after every productive run -- 空转.
  if (( WORKED_KEYS > 0 )); then
    NO_WORK=0
  elif [[ -n "$NO_WORK_KEYS" ]]; then
    NO_WORK=1
  elif printf '%s' "$RUN_OUT" | grep -q 'NO-WORK'; then
    NO_WORK=1
  fi
  # 3) An unproductive run (insight rejected as NO-WORK, or the run failed) leaves
  #    the claim held for RPM_DISPATCH_HOLD_SEC (600s).  Without a matching idle
  #    the loop immediately re-selects an *empty* section, sleeps SLEEP_SEC (60)
  #    and burns a dsh start on nothing: the 60s-spin seen in the worker logs.
  if (( NO_WORK == 1 )); then
    HOLD_SEC="${RPM_DISPATCH_HOLD_SEC:-600}"
    [[ "$HOLD_SEC" =~ ^[0-9]+$ ]] || HOLD_SEC=600
    (( HOLD_SEC > SLEEP_SEC )) || HOLD_SEC=$SLEEP_SEC
    echo "$(date -Is) worker $WID run=$runs answered NO-WORK (keys kept claimable: ${NO_WORK_KEYS:-none}); idle ${HOLD_SEC}s (claim held, no re-select)" >>"$LOG"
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
    # This worker has now consulted the file behind its claim (or answered
    # NO-WORK for it), so the next consult should pick a different one.
    _cfile=$(sed -n 's/^<!-- consult-file rel=\(.*\) -->$/\1/p' "$MY_SECTION" 2>/dev/null | head -n 1 || true)
    if [[ -n "$_cfile" ]] && ! grep -qxF -- "$_cfile" "$CONSULT_FILES_DONE" 2>/dev/null; then
      printf '%s\n' "$_cfile" >>"$CONSULT_FILES_DONE" 2>/dev/null || true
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
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
