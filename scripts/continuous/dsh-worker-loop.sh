#!/usr/bin/env bash
# One dsh worker loop: claim a job, run `dsh` on it, settle the job with the
# run's evidence, repeat.
#
# Usage: dsh-worker-loop.sh <WID> [analyze|edit] [LOGPATH]
#
# Lifecycle of one iteration (see scripts/continuous/README.md):
#   1. claim  rpm-consumer.py --wid <WID> --claim --out <section>
#             No claimable job -> idle (no `dsh`, no request spent).  This is
#             what removes 答完即丢: a run only ever starts for a job that
#             carries evidence and will be settled afterwards.
#   2. run    dsh --profile headless --patch <overlay> --json <task>
#             * headless is the one-shot profile (the `whale` profile is the
#               web UI and has no --session-id/--json: every old run died with
#               "unknown option", answered nothing and was thrown away);
#             * --json gives session id, usage, finish reason and final answer
#               on ONE stream, so the run is self-verifying;
#             * the dsh session id is persisted per worker and adopted by the
#               next run (session continuity: the next job starts with the
#               previous conclusion in context, instead of from scratch).
#   3. verify  the run must state VERDICT: applied|rejected|no-work and, for
#             applied, EVIDENCE: <file:line>.  No verdict / a model error is a
#             failed run: the job is *released* (claimable again) instead of
#             being committed or retried forever.
#   4. commit  rpm-consumer.py --commit --keys <job> --verdict <v> --evidence
#             A settled job never comes back (RPM_MAX_WORK_CYCLES).
#   5. cost   one line per run in .runtime/rpm/runs.jsonl (tokens, duration,
#             finish reason, verdict) so waste is visible, not guessed.
#
# Safety: single instance per WID (flock), every `dsh` under `timeout`, a
# heartbeat ticker so the supervisor never mistakes a busy run for a dead one,
# and DSH_QUICK_EXIT_BACKOFF_SEC when `dsh` dies before reaching the model.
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
[[ "$MODE" == "edit" ]] || MODE="analyze"
LOG="${3:-$RUNTIME/logs/dsh-worker-${WID}.log}"
if [[ "$(basename "$LOG")" != *"${WID}"* ]]; then
  # Never log into another worker's file (supervisor/status read per-WID logs).
  LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
fi
WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees" "$RUNTIME/workers" "$RUNTIME/rpm"

SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-5}"
JITTER_SEC="${DSH_WORKER_JITTER_SEC:-5}"
MAX_RUNS="${DSH_WORKER_MAX_RUNS:-50}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-1800}"
PAUSED_IDLE_SEC="${DSH_PAUSED_IDLE_SEC:-120}"
QUICK_EXIT_BACKOFF="${DSH_QUICK_EXIT_BACKOFF_SEC:-300}"
PAUSED_FILE="${RPM_PAUSED_FILE:-$RUNTIME/RPM_PAUSED}"
PROFILE="${DSH_PROFILE:-headless}"
for var in SLEEP_SEC JITTER_SEC MAX_RUNS RUN_TIMEOUT PAUSED_IDLE_SEC QUICK_EXIT_BACKOFF; do
  [[ "${!var}" =~ ^[0-9]+$ ]] || printf -v "$var" '%s' 5
done
(( MAX_RUNS >= 1 )) || MAX_RUNS=1

# Absolute path to the dsh launcher (PATH lookups here can be shadowed).
DSH_BIN="${DSH_BIN:-}"
if [[ -z "$DSH_BIN" ]]; then
  DSH_BIN=$(command -v dsh 2>/dev/null || true)
  [[ -n "$DSH_BIN" ]] || DSH_BIN="/home/box/.local/bin/dsh"
fi
CONSUMER="$ROOT/scripts/continuous/rpm-consumer.py"
[[ -f "$CONSUMER" ]] || CONSUMER="$RUNTIME/rpm-consumer.py"

# One loop per worker.  The lock fd is inherited by the child dsh, so a second
# loop for the same WID cannot slip in while dsh still runs.
exec 9>"$RUNTIME/workers/dsh-worker-${WID}.lock"
if ! flock -n 9; then
  echo "$(date -Is) worker $WID already running (lock held); exit" >>"$LOG"
  exit 0
fi

HEARTBEAT="$RUNTIME/workers/dsh-worker-${WID}.beat"
CURRENT_RUN="$RUNTIME/workers/dsh-worker-${WID}.run"
STATE_FILE="$RUNTIME/workers/dsh-worker-${WID}.state.json"
LAST_OUT="$RUNTIME/workers/dsh-worker-${WID}.last"
RUNS_JSONL="$RUNTIME/rpm/runs.jsonl"
echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true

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

# Keep the ask narrow: the model's answer is parsed for VERDICT/EVIDENCE, and
# a long restatement of the job costs tokens without changing the outcome.
TASK_BASE="【Whale worker $WID · $MODE】只做工单里那一条 job：先用 grep/read 核实证据，再给结论。最终回复 ≤8 行，最后两行必须是 \`VERDICT: applied|rejected|no-work\` 和 \`EVIDENCE: <文件:行> <一句话>\`；不要复述工单，不要为「有产出」制造无意义改动。"

# --- reasoning waste guard -------------------------------------------------
# CodeFlow DeepSeek-V4.1-Flash burns the whole max_tokens budget on hidden
# reasoning unless the wire payload says reasoning_effort="none".  The overlay
# pins that for every dsh run; env-lib already forced RPM_REASONING_EFFORT=none.
PATCH_FILE="${DSH_PATCH_FILE:-$ROOT/scripts/continuous/dsh-codeflow.patch.yml}"
[[ -f "$PATCH_FILE" ]] || PATCH_FILE="$RUNTIME/dsh-codeflow.patch.yml"
PATCH_ARGS=()
if [[ -f "$PATCH_FILE" ]]; then PATCH_ARGS=(--patch "$PATCH_FILE"); fi
GUARD_FILE="${DSH_GUARD_FILE:-$ROOT/scripts/continuous/whale-guard.md}"
[[ -f "$GUARD_FILE" ]] || GUARD_FILE="$RUNTIME/whale-guard.md"

SECTIONS="$RUNTIME/workers/sections"
mkdir -p "$SECTIONS"
MY_SECTION="$SECTIONS/$WID.md"

rpm_paused_now() {
  [[ -e "$PAUSED_FILE" ]] && return 0
  case "${RPM_PAUSED:-}" in 1|true|TRUE|yes|on) return 0 ;; esac
  return 1
}

# Top advisory lines from a focus file (headers/HTML comments skipped), bounded
# by line count and characters so the task never becomes a wall of low-trust text.
focus_snippet() {
  local file="$1" limit="${2:-6}" budget="${3:-700}" line out="" n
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

build_task() {
  local task="$TASK_BASE"
  if [[ "$MODE" == "edit" ]]; then
    task+=$'\n\n【编辑】只改 '"$WORKDIR"' 内文件；改完跑最小验证（cargo check -p <crate> / bash -n / python3 -m py_compile / node --test）。'
  else
    task+=$'\n\n【只读】本轮不编辑文件、不做 git 操作，只核实证据并给出 VERDICT。'
  fi
  if [[ -f "$GUARD_FILE" ]]; then
    task+=$'\n\n'"$(cat "$GUARD_FILE")"
  fi
  if [[ -s "$MY_SECTION" ]]; then
    task+=$'\n\n'"$(cat "$MY_SECTION")"
  fi
  # The previous run's conclusion, for continuity when a fresh session is used.
  if [[ -s "$LAST_OUT" ]]; then
    task+=$'\n\n【本 worker 上一轮结论（避免重复劳动；先核实再继续）】\n'"$(tail -c 1200 "$LAST_OUT")"
  fi
  local focus_file="$RUNTIME/rpm/optimization.md" snip
  [[ -f "$focus_file" ]] || focus_file="$RUNTIME/dsh-focus.md"
  snip=$(focus_snippet "$focus_file" 6)
  if [[ -n "$snip" ]]; then
    task+=$'\n\n【近期 CodeFlow 顾问建议（低可信，先核实）】\n'"$snip"
  fi
  printf '%s' "$task"
}

# --- run artifacts ----------------------------------------------------------
# dsh --json writes one event per line; the last few of each kind are what we
# need, so one streaming pass extracts them without keeping the whole file.
summarize_run() {
  local events="$1" final="$2"
  python3 - "$events" "$final" <<'PY' 2>/dev/null || printf '%s\n' '{}'
import json, sys
ev_path, final_path = sys.argv[1], sys.argv[2]
sid, last_text, finish, usage, err, title = "", "", "", {}, "", ""
n_events = 0
def text_of(msg):
    out = []
    for part in (msg or {}).get("content") or []:
        if isinstance(part, dict) and part.get("type") == "text":
            out.append(str(part.get("text") or ""))
    return "\n".join(out).strip()
try:
    fh = open(ev_path, encoding="utf-8", errors="replace")
except OSError:
    fh = []
for line in fh:
    line = line.strip()
    if not line.startswith("{"):
        continue
    try:
        ev = json.loads(line)
    except ValueError:
        continue
    n_events += 1
    t = ev.get("type") or ""
    data = ev.get("data") if isinstance(ev.get("data"), dict) else ev
    if t == "session":
        sid = str(ev.get("id") or data.get("id") or sid)
    elif t == "assistant/message":
        msg = data.get("message") or data
        txt = text_of(msg)
        if txt:
            last_text = txt
        src = (msg or {}).get("source") or {}
        rs = (src.get("replayState") or {}).get("response") or {}
        if rs.get("stopReason"):
            finish = str(rs["stopReason"])
    elif t == "assistant/attempt":
        for chunk in data.get("stream") or []:
            c = chunk.get("chunk") if isinstance(chunk, dict) else None
            if not isinstance(c, dict):
                continue
            if c.get("type") == "usage" and isinstance(c.get("usage"), dict):
                u = c["usage"]
                for k in ("inputTokens", "outputTokens", "totalTokens"):
                    if isinstance(u.get(k), (int, float)):
                        usage[k] = u.get(k, 0)
            if c.get("type") == "finish":
                reason = c.get("reason") or {}
                if isinstance(reason, dict) and reason.get("kind"):
                    finish = str(reason["kind"])
                fail = reason.get("failure") if isinstance(reason, dict) else None
                if isinstance(fail, dict):
                    err = str(fail.get("code") or "") + " " + str(fail.get("message") or "")[:300]
    elif t in ("turn/end", "session/end", "error"):
        if isinstance(data.get("error"), str):
            err = err or data["error"][:300]
try:
    with open(final_path, encoding="utf-8") as fh:
        final_text = fh.read().strip()
except OSError:
    final_text = ""
if final_text:
    last_text = final_text
out = {
    "session_id": sid,
    "finish": finish,
    "error": err.strip(),
    "final": last_text[-4000:],
    "events": n_events,
    "input_tokens": int(usage.get("inputTokens") or 0),
    "output_tokens": int(usage.get("outputTokens") or 0),
}
print(json.dumps(out, ensure_ascii=False))
PY
}

json_field() {
  local json="$1" key="$2"
  python3 -c 'import json,sys
try: d=json.loads(sys.argv[1])
except Exception: d={}
v=d.get(sys.argv[2], "")
print(v if isinstance(v,(str,int,float)) else json.dumps(v,ensure_ascii=False))' "$json" "$key" 2>/dev/null || true
}

run_cost_line() {
  local rc="$1" dur="$2" summary="$3" verdict="$4" jid="$5" quick="$6" err="$7"
  python3 - "$RUNS_JSONL" "$WID" "$MODE" "$rc" "$dur" "$summary" "$verdict" "$jid" "$quick" "$err" <<'PY' 2>/dev/null || true
import json, sys, time
path, wid, mode, rc, dur, summary, verdict, jid, quick, err = sys.argv[1:11]
try:
    s = json.loads(summary)
except Exception:
    s = {}
row = {
    "ts": int(time.time()), "wid": wid, "mode": mode, "rc": int(rc or 0),
    "dur_sec": round(float(dur or 0), 1), "job": jid or "",
    "session_id": s.get("session_id", ""), "finish": s.get("finish", ""),
    "input_tokens": s.get("input_tokens", 0), "output_tokens": s.get("output_tokens", 0),
    "verdict": verdict or "", "quick_exit": quick == "1", "error": (err or s.get("error", ""))[:300],
}
with open(path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(row, ensure_ascii=False) + "\n")
PY
  # keep the cost log bounded (~20k runs)
  if [[ -f "$RUNS_JSONL" ]] && (( $(stat -c %s "$RUNS_JSONL" 2>/dev/null || echo 0) > 8388608 )); then
    tail -n 20000 "$RUNS_JSONL" >"$RUNS_JSONL.tmp.$$" 2>/dev/null && mv -f "$RUNS_JSONL.tmp.$$" "$RUNS_JSONL" || true
  fi
}

# Session continuity: adopt the persisted session id unless it no longer exists.
persisted_session() {
  python3 -c 'import json,sys
try: print(json.load(open(sys.argv[1])).get("session_id",""))
except Exception: print("")' "$STATE_FILE" 2>/dev/null || true
}

echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR pid=$$ profile=$PROFILE max_runs=$MAX_RUNS sleep=${SLEEP_SEC}s timeout=${RUN_TIMEOUT}s patch=${PATCH_ARGS[*]:-none} reasoning=${RPM_REASONING_EFFORT} ====" >>"$LOG"

runs=0
while (( runs < MAX_RUNS )); do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"; exit 0
  fi
  runs=$(( runs + 1 ))

  # 1) Claim exactly one job.  No claimable job -> idle without spending a
  #    request (this is the anti-空转 gate; the supervisor starts every loop).
  rm -f "$MY_SECTION"
  if ! python3 "$CONSUMER" --wid "$WID" --claim --out "$MY_SECTION" >>"$LOG" 2>&1; then
    echo "$(date -Is) worker $WID consumer failed; idle ${SLEEP_SEC}s" >>"$LOG"
  fi
  KEYS=$(sed -n '1s/^KEYS://p' "$MY_SECTION" 2>/dev/null || true)
  if [[ -z "$KEYS" ]] || ! grep -q '^## ' "$MY_SECTION" 2>/dev/null; then
    if rpm_paused_now; then
      echo "$(date -Is) worker $WID no claimable job (RPM paused); idle ${PAUSED_IDLE_SEC}s (no request spent)" >>"$LOG"
      sleep "$PAUSED_IDLE_SEC"
    else
      reason=$(python3 "$CONSUMER" --peek --wid "$WID" 2>/dev/null | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("reason",""))
except Exception: print("")' 2>/dev/null || true)
      delay=$(( SLEEP_SEC + RANDOM % (JITTER_SEC + 1) ))
      echo "$(date -Is) worker $WID no claimable job (${reason:-unknown}); idle ${delay}s (no request spent)" >>"$LOG"
      sleep "$delay"
    fi
    continue
  fi
  JOB="${KEYS%%,*}"
  echo "$runs $(date +%s)" >"$CURRENT_RUN" 2>/dev/null || true

  # Worktree snapshot baseline (edit runs only).
  DIRTY_BEFORE=0
  if [[ "$MODE" == "edit" ]]; then
    DIRTY_BEFORE=$(git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
  fi

  EVENTS=$(mktemp "$RUNTIME/workers/dsh-events-${WID}.XXXXXX" 2>/dev/null || mktemp)
  # `dsh --json` writes events to stdout; some launchers print the final
  # message on stderr instead, so stderr is captured separately and only used
  # when stdout carried no assistant text.
  SUM_TMP=$(mktemp "$RUNTIME/workers/dsh-final-${WID}.XXXXXX" 2>/dev/null || mktemp)
  rc=0
  started=$(date +%s)
  SID=$(persisted_session)
  DSH_ARGS=(--profile "$PROFILE")
  [[ ${#PATCH_ARGS[@]} -gt 0 ]] && DSH_ARGS+=("${PATCH_ARGS[@]}")
  DSH_ARGS+=(--approval-policy never --permission-mode danger-full-access
             --add-dir "$ROOT" --add-dir "$WORKDIR" --json)
  if [[ -n "$SID" ]]; then DSH_ARGS+=(--session-id "$SID"); fi
  TASK_TEXT=$(build_task)
  {
    echo "==== $(date -Is) worker=$WID run=$runs/$MAX_RUNS cwd=$WORKDIR job=$JOB session=${SID:-new} ===="
    ( while :; do echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true; sleep 30; done ) &
    HB_TICKER=$!
    cd "$WORKDIR"
    # stderr is the diagnostics stream: merged into the run log below, never
    # used as the final answer (an empty stderr used to shadow the answer).
    timeout -k 30 "$RUN_TIMEOUT" "$DSH_BIN" "${DSH_ARGS[@]}" -- "$TASK_TEXT" >"$EVENTS" 2>"$SUM_TMP" 9>&- || rc=$?
    cat "$SUM_TMP" 2>/dev/null || true
    kill "$HB_TICKER" 2>/dev/null || true
    wait "$HB_TICKER" 2>/dev/null || true
    echo "dsh_exit:$rc"
  } >>"$LOG" 2>&1 || true
  cd "$ROOT"
  DUR=$(( $(date +%s) - started ))
  SUMMARY=$(summarize_run "$EVENTS" "$SUM_TMP")
  NEW_SID=$(json_field "$SUMMARY" session_id)
  ERR=$(json_field "$SUMMARY" error)
  EVENTS_N=$(json_field "$SUMMARY" events)
  FINAL_TEXT=$(json_field "$SUMMARY" final)

  # Session continuity: remember the session id for the next run.
  if [[ -n "$NEW_SID" ]]; then
    printf '{"session_id":"%s","ts":%s,"runs":%s}\n' "$NEW_SID" "$(date +%s)" "$runs" >"$STATE_FILE.tmp.$$" \
      && mv -f "$STATE_FILE.tmp.$$" "$STATE_FILE" || true
  elif [[ -n "$SID" ]]; then
    # The persisted session is gone (deleted/rotated): forget it, so the next
    # run starts a fresh session instead of failing every time.
    if grep -qi 'unknown session\|session.*not found\|no such session' <<<"$FINAL_TEXT$ERR" 2>/dev/null; then
      rm -f "$STATE_FILE" || true
      echo "$(date -Is) worker $WID session $SID gone; next run starts fresh" >>"$LOG"
    fi
  fi
  rm -f "$EVENTS" 2>/dev/null || true

  # 3) Verdict from the run's own final answer.
  PARSE=$(python3 - "$FINAL_TEXT" <<'PY' 2>/dev/null || printf '%s\n%s\n' '' ''
import re, sys
text = sys.argv[1] if len(sys.argv) > 1 else ""
m = None
for m2 in re.finditer(r"VERDICT\s*[:：]\s*(applied|rejected|no-work)\b", text, re.I):
    m = m2
v = m.group(1).lower() if m else ""
ev = re.search(r"EVIDENCE\s*[:：]\s*(.+)", text, re.I)
print(v)
print(" ".join((ev.group(1) if ev else "").split())[:300])
PY
)
  VERDICT=$(printf '%s\n' "$PARSE" | sed -n 1p)
  EVIDENCE=$(printf '%s\n' "$PARSE" | sed -n 2p)

  quick=0
  if [[ "$rc" -eq 124 ]]; then
    echo "$(date -Is) worker $WID run=$runs TIMEOUT after ${DUR}s; releasing job $JOB" >>"$LOG"
  elif [[ "${EVENTS_N:-0}" -le 1 && -n "$ERR" ]]; then
    quick=1
    echo "$(date -Is) worker $WID run=$runs died before reaching the model (${ERR:0:200}); backoff ${QUICK_EXIT_BACKOFF}s" >>"$LOG"
  fi

  # In edit mode a claimed "applied" is cross-checked: no worktree change, no
  # applied (downgraded to no-work by the consumer as well).
  if [[ "$MODE" == "edit" && "$VERDICT" == "applied" ]]; then
    DIRTY_AFTER=$(git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
    if (( ${DIRTY_AFTER:-0} <= ${DIRTY_BEFORE:-0} )); then
      echo "$(date -Is) worker $WID run=$runs said applied but the worktree is unchanged; downgrading" >>"$LOG"
      VERDICT="no-work"
      EVIDENCE=""
    fi
  fi

  # 4) Settle: only a run that reached the model AND stated a verdict settles
  #    the job.  Anything else releases the claim so the job is retried by a
  #    later run instead of being committed (burned) or looped forever.
  SETTLED=""
  if [[ "$quick" == "1" ]]; then
    python3 "$CONSUMER" --release --wid "$WID" --keys "$KEYS" --reason "dsh quick exit: ${ERR:0:120}" >>"$LOG" 2>&1 || true
  elif [[ "$rc" -eq 124 ]]; then
    python3 "$CONSUMER" --release --wid "$WID" --keys "$KEYS" --reason "timeout ${DUR}s" >>"$LOG" 2>&1 || true
  elif [[ -z "$VERDICT" ]]; then
    echo "$(date -Is) worker $WID run=$runs rc=$rc finished without VERDICT (model err: ${ERR:0:160}); releasing job $JOB" >>"$LOG"
    python3 "$CONSUMER" --release --wid "$WID" --keys "$KEYS" --reason "no verdict rc=$rc" >>"$LOG" 2>&1 || true
  else
    python3 "$CONSUMER" --commit --wid "$WID" --keys "$KEYS" --verdict "$VERDICT" \
      --evidence "$EVIDENCE" >>"$LOG" 2>&1 || true
    SETTLED="$VERDICT"
    echo "$(date -Is) worker $WID run=$runs settled job=$JOB verdict=$VERDICT" >>"$LOG"
  fi

  run_cost_line "$rc" "$DUR" "$SUMMARY" "${SETTLED:-}" "$JOB" "$quick" "$ERR"
  if [[ -n "$FINAL_TEXT" ]]; then
    printf '%s\n' "$FINAL_TEXT" >"$LAST_OUT.tmp.$$" 2>/dev/null && mv -f "$LAST_OUT.tmp.$$" "$LAST_OUT" || true
  fi
  rm -f "$SUM_TMP" "$MY_SECTION" 2>/dev/null || true
  rm -f "$CURRENT_RUN" 2>/dev/null || true

  if [[ "$quick" == "1" ]]; then
    sleep "$QUICK_EXIT_BACKOFF"
  else
    # A settled job means the next claim is (usually) ready: no long backoff.
    # A no-op / released run still costs a model turn, so pause a little.
    sleep $(( SLEEP_SEC + RANDOM % (JITTER_SEC + 1) ))
  fi
done
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
