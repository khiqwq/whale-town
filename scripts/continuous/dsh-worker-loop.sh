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
#             * --json gives session id, usage, finish reason and the final
#               answer on ONE stream (event types: session / status / text /
#               thinking / tool_call / tool_result / final / error), so the run
#               is self-verifying;
#             * every job gets a FRESH session.  Resuming (`--session-id`) only
#               works from the exact cwd the session was recorded in, is
#               refused while the session is live (concurrent workers share
#               one WID across respawns), and re-sends the whole history each
#               run -- i.e. a growing, paid-for prompt.  Continuity comes from
#               the bounded previous conclusion ($LAST_OUT) in the task.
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
# A malformed inherited GIT_CONFIG_COUNT (COUNT set, KEY_0 missing) makes every
# `git` call exit 128.  Without this, the edit-worktree setup and the
# "made no changes" self-check silently failed (worktree = ROOT, applied
# downgraded), so edit work never reached its own branch.  Never touches repo
# config or credentials; safe to source repeatedly.
if [[ -f "$ROOT/scripts/continuous/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$ROOT/scripts/continuous/git-env.sh"
elif [[ -f "$RUNTIME/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$RUNTIME/git-env.sh"
fi
export DSH_PERMISSION_MODE="${DSH_PERMISSION_MODE:-danger-full-access}"

WID="${1:?worker id}"
MODE="${2:-analyze}"
[[ "$MODE" == "edit" ]] || MODE="analyze"
LOG="${3:-$RUNTIME/logs/dsh-worker-${WID}.log}"
if [[ "$(basename "$LOG")" != *"${WID}"* ]]; then
  # Never log into another worker's file (supervisor/status read per-WID logs).
  LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
fi
# Nested-session guard: a dsh agent that runs this script from its bash tool
# would start a second paid loop for the same WID (it has no inherited lock fd,
# so flock cannot catch it).  Refuse when started inside a dsh session; the
# supervisor starts workers from a plain shell, so it is unaffected.
if [[ -n "${DSH_SESSION_ID:-}" && "${DSH_ALLOW_NESTED_LOOP:-0}" != "1" ]]; then
  echo "$(date -Is) refusing to start worker $WID inside dsh session ${DSH_SESSION_ID} (set DSH_ALLOW_NESTED_LOOP=1 to override)" >>"$LOG"
  exit 0
fi

WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees" "$RUNTIME/workers" "$RUNTIME/rpm"

SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-5}"
JITTER_SEC="${DSH_WORKER_JITTER_SEC:-5}"
MAX_RUNS="${DSH_WORKER_MAX_RUNS:-1000}"
# After a settled run the next claim is ready, so the loop continues at once.
# A no-op/released run costs a model turn, so it waits this long first (no
# fixed 5-minute pause: that turned a live queue into hours of idle).
NOOP_BACKOFF="${DSH_NOOP_BACKOFF_SEC:-20}"
RUNS_IDLE_EXIT="${DSH_RUNS_IDLE_EXIT:-0}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-1800}"
PAUSED_IDLE_SEC="${DSH_PAUSED_IDLE_SEC:-120}"
QUICK_EXIT_BACKOFF="${DSH_QUICK_EXIT_BACKOFF_SEC:-300}"
PAUSED_FILE="${RPM_PAUSED_FILE:-$RUNTIME/RPM_PAUSED}"
# One-shot headless is the only profile with --json/--approval-policy.  A stack
# started from inside a dsh web/whale session inherits DSH_PROFILE=web in the
# environment; every worker then died on "unknown option '--approval-policy'"
# (the job was released and re-claimed forever).  Use a dedicated knob and
# ignore the inherited session profile.
PROFILE="${DSH_WORKER_PROFILE:-headless}"
unset DSH_PROFILE DSH_SESSION_ID DSH_WEB_URL 2>/dev/null || true
for var in SLEEP_SEC JITTER_SEC MAX_RUNS RUN_TIMEOUT PAUSED_IDLE_SEC QUICK_EXIT_BACKOFF NOOP_BACKOFF; do
  [[ "${!var}" =~ ^[0-9]+$ ]] || printf -v "$var" '%s' 5
done
if (( MAX_RUNS < 1 )); then MAX_RUNS=1; fi
case "$RUNS_IDLE_EXIT" in 1|true|yes|on) RUNS_IDLE_EXIT=1 ;; *) RUNS_IDLE_EXIT=0 ;; esac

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
LOCK_FILE="$RUNTIME/workers/dsh-worker-${WID}.lock"
# Drop any inherited fd 9 and reopen the lock file: an inherited descriptor
# holds the same open file description, so `flock -n 9` on it would "succeed"
# without proving this is the only loop (verified: re-exec inheriting fd 9 is
# BLOCKED, close-then-reopen ACQUIRED).
exec 9>&-
exec 9>"$LOCK_FILE"
if ! flock -n 9; then
  echo "$(date -Is) worker $WID already running (lock held); exit" >>"$LOG"
  exit 0
fi
# flock(2) locks the *open file description*, so a loop spawned from inside a
# dsh run inherits fd 9 and "acquires" the same lock -- the supervisor then saw
# two live loops for one WID (one of them making paid requests).  fuser(1) is
# not usable here (a command substitution inherits fd 9 and reports itself),
# so read /proc/locks: any FLOCK holder for this inode other than us means the
# lock came in through an inherited descriptor.  dsh children are also spawned
# with 9>&-.
if [[ -r /proc/locks ]] && command -v stat >/dev/null 2>&1; then
  lock_ino=$(stat -c %i "$LOCK_FILE" 2>/dev/null || true)
  if [[ "$lock_ino" =~ ^[0-9]+$ ]]; then
    foreign=$(awk -v ino="$lock_ino" -v self="$$" \
      '$2=="FLOCK" && $6 ~ (":" ino "$") && $5 != self {print $5}' \
      /proc/locks 2>/dev/null | tr '\n' ' ' || true)
    if [[ -n "${foreign// /}" ]]; then
      echo "$(date -Is) worker $WID lock held via inherited fd by pid(s): $foreign; exit" >>"$LOG"
      exit 0
    fi
  fi
fi

HEARTBEAT="$RUNTIME/workers/dsh-worker-${WID}.beat"
CURRENT_RUN="$RUNTIME/workers/dsh-worker-${WID}.run"
STATE_FILE="$RUNTIME/workers/dsh-worker-${WID}.state.json"
LAST_OUT="$RUNTIME/workers/dsh-worker-${WID}.last"
RUNS_JSONL="$RUNTIME/rpm/runs.jsonl"
echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true

# Edit workers get their own worktree + branch (wha1/w<WID>); git-sync-loop.sh
# merges wha1/* into main locally.  Two edit workers used to share
# .runtime/worktrees/we0 (the deployed loop hard-codes it), so they edited and
# committed into each other's tree and git-sync "skip busy worktree" dropped
# the result.  Both edit workers also checked out the SAME branch name, so the
# second `worktree add -b` failed and fell back to a detached HEAD (a branch
# that can never be merged).
WT_BRANCH="wha1/w${WID}"
if [[ "$MODE" == "edit" ]]; then
  # Always start from the latest main so the edit lands without a rebase.
  git -C "$ROOT" fetch -q "$GIT_SYNC_REMOTE" "$GIT_SYNC_BRANCH" 2>/dev/null || true
  BASE="HEAD"
  if git -C "$ROOT" rev-parse --verify -q "refs/remotes/$GIT_SYNC_REMOTE/$GIT_SYNC_BRANCH" >/dev/null 2>&1; then
    BASE="refs/remotes/$GIT_SYNC_REMOTE/$GIT_SYNC_BRANCH"
  fi
  if [[ -e "$WT/.git" ]]; then
    # Keep an existing worktree only when it is on our own branch; anything
    # else (detached HEAD, a foreign branch) is recreated.
    cur=$(git -C "$WT" symbolic-ref --quiet --short HEAD 2>/dev/null || true)
    [[ "$cur" == "$WT_BRANCH" ]] || git -C "$ROOT" worktree remove --force "$WT" 2>/dev/null || true
  fi
  if [[ ! -e "$WT/.git" ]]; then
    mkdir -p "$(dirname "$WT")"
    if git -C "$ROOT" show-ref --verify -q "refs/heads/$WT_BRANCH"; then
      git -C "$ROOT" worktree add -f "$WT" "$WT_BRANCH" >>"$LOG" 2>&1 || true
    else
      git -C "$ROOT" worktree add -f -b "$WT_BRANCH" "$WT" "$BASE" >>"$LOG" 2>&1 || true
    fi
    echo "$(date -Is) worker $WID worktree=$WT branch=$WT_BRANCH base=$BASE" >>"$LOG"
  fi
  # The add above is `|| true`: a failed add used to fall through to
  # WORKDIR="$ROOT" and the edit landed in the shared main tree.  Assert the
  # worktree is registered and really on our branch before trusting it.
  wt_real=$(cd "$WT" 2>/dev/null && pwd -P || true)
  wt_reg=$(git -C "$ROOT" worktree list --porcelain 2>/dev/null | awk '/^worktree /{print substr($0,10)}' || true)
  wt_ok=0
  while IFS= read -r wt_path; do
    [[ -n "$wt_path" ]] || continue
    [[ "$(cd "$wt_path" 2>/dev/null && pwd -P || true)" == "$wt_real" ]] && wt_ok=1
  done <<<"$wt_reg"
  cur=$(git -C "$WT" symbolic-ref --quiet --short HEAD 2>/dev/null || true)
  if [[ "$wt_ok" != 1 || "$cur" != "$WT_BRANCH" ]]; then
    echo "$(date -Is) ERROR worker $WID worktree=$WT not registered on branch=$WT_BRANCH (registered=$wt_ok cur=${cur:-none}); refusing to edit shared tree" >>"$LOG"
    exit 1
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

# A run without a key dies in ~2s with MISSING_CREDENTIAL (quick-exit); the
# supervisor gates on the same check, this is the worker-side backstop.
credential_ok() {
  command -v whale_has_credential >/dev/null 2>&1 && whale_has_credential
}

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
      if (( budget < 40 )); then break; fi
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
# The real `dsh --json` schema (dsh-headless json-stream):
#   {"type":"session","sessionId","cwd"}
#   {"type":"status","phase":"turn_start|step_start|step_end|turn_end",...,
#    "reason":{"kind":"completed|error|...","error":{code,message}}}
#   {"type":"text","text"} / {"type":"thinking","text"} / tool_call / tool_result
#   {"type":"final","sessionId","reason","text"}
#   {"type":"error","message"}
sid, last_text, finish, usage, err = "", "", "", {}, ""
n_events = turns = 0


def _reason(r):
    global finish, err
    if not isinstance(r, dict):
        return
    if r.get("kind"):
        finish = str(r["kind"])
    e = r.get("error")
    if isinstance(e, dict):
        err = (str(e.get("code") or "") + " " + str(e.get("message") or ""))[:300]
    elif isinstance(e, str):
        err = e[:300]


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
    if not isinstance(ev, dict):
        continue
    n_events += 1
    t = ev.get("type") or ""
    if t == "session":
        sid = str(ev.get("sessionId") or ev.get("id") or sid)
    elif t == "text":
        if isinstance(ev.get("text"), str):
            last_text = ev["text"]
    elif t == "status":
        phase = ev.get("phase")
        if phase == "turn_start":
            turns += 1
        elif phase == "step_end" and isinstance(ev.get("usage"), dict):
            u = ev["usage"]
            for k in ("inputTokens", "outputTokens", "cacheReadTokens"):
                try:
                    usage[k] = int(usage.get(k, 0)) + int(u.get(k) or 0)
                except (TypeError, ValueError):
                    pass
        elif phase == "turn_end":
            _reason(ev.get("reason"))
    elif t == "final":
        sid = str(ev.get("sessionId") or sid)
        if isinstance(ev.get("text"), str) and ev["text"].strip():
            last_text = ev["text"]
        _reason(ev.get("reason"))
    elif t == "error":
        err = str(ev.get("message") or err)[:300]
try:
    with open(final_path, encoding="utf-8") as fh:
        final_text = fh.read().strip()
except OSError:
    final_text = ""
# stderr is diagnostics only; it is the answer only when no event carried text
# (older launchers print the final message there).
if final_text and not last_text:
    last_text = final_text
out = {
    "session_id": sid,
    "finish": finish,
    "error": err.strip(),
    "final": last_text[-4000:],
    "events": n_events,
    "turns": turns,
    "input_tokens": int(usage.get("inputTokens") or 0),
    "output_tokens": int(usage.get("outputTokens") or 0),
    "cache_read_tokens": int(usage.get("cacheReadTokens") or 0),
}
print(json.dumps(out, ensure_ascii=False))
PY
}

# True when the run's answer quotes a distinctive fragment of the job it was
# given (an anchor path or a 6-char run of the answer text).  Verdicts on a
# job the model never actually saw (e.g. "no-work: nothing to review" after a
# credential error) are bluffs and must not settle it.
content_seen() {
  local final="$1" section="$2"
  python3 - "$final" "$section" <<'PY' 2>/dev/null || return 0
import re, sys
final, section = sys.argv[1], sys.argv[2]
norm = lambda t: re.sub(r"\s+", "", t).casefold()
f = norm(final)
if not f:
    sys.exit(1)
# Anchor paths listed by the consumer (ASCII prefix, so a locale quirk can
# never hide the line).
for aline in section.splitlines():
    if not aline.startswith("- \u8bc1\u636e\u00b7\u6d89\u53ca\u6587\u4ef6"):
        continue
    body = aline.split("\uff1a", 1)[1] if "\uff1a" in aline else aline
    for anchor in body.split(","):
        anchor = anchor.strip().casefold()
        if len(anchor) >= 6 and anchor in f:
            sys.exit(0)
line = ""
for ln in section.splitlines():
    if ln.startswith("- \u5f85\u6838\u5b9e\u7b54\u6848"):
        body = ln.split("\uff1a", 1)[1] if "\uff1a" in ln else ln
        line = norm(body)
        break
if len(line) < 12:
    # No answer text to match: a substantial reply counts, a one-liner does not.
    sys.exit(0 if len(f) >= 80 else 1)
for i in range(0, len(line) - 6, 2):
    if line[i : i + 6] in f:
        sys.exit(0)
sys.exit(1)
PY
}

json_field() {
  local json="$1" key="$2"
  python3 -c 'import json,sys
try: d=json.loads(sys.argv[1])
except Exception: d={}
v=d.get(sys.argv[2], "")
# Callers parse this by line: keep the value on a single line.
print(" ".join((v if isinstance(v,str) else json.dumps(v,ensure_ascii=False)).split()))' "$json" "$key" 2>/dev/null || true
}

run_cost_line() {
  local rc="$1" dur="$2" summary="$3" verdict="$4" jid="$5" quick="$6" err="$7"
  python3 - "$RUNS_JSONL" "$WID" "$MODE" "$rc" "$dur" "$summary" "$verdict" "$jid" "$quick" "$err" <<'PY' 2>/dev/null || true
import json, sys, time
# python3 - args: argv[0] == "-", so the values start at argv[1]..argv[10].
path, wid, mode, rc, dur, summary, verdict, jid, quick, err = sys.argv[1:11]
if path == "-":
    # Older invocation style kept "-" as argv[0]; shift by one.
    path, wid, mode, rc, dur, summary, verdict, jid, quick, err = sys.argv[2:12]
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
    (
      flock -w 5 8 || exit 0
      tail -n 20000 "$RUNS_JSONL" >"$RUNS_JSONL.tmp.$$" 2>/dev/null && mv -f "$RUNS_JSONL.tmp.$$" "$RUNS_JSONL" || true
    ) 8>"$RUNTIME/rpm/runs.lock" || true
  fi
}

echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR pid=$$ profile=$PROFILE max_runs=$MAX_RUNS sleep=${SLEEP_SEC}s timeout=${RUN_TIMEOUT}s patch=${PATCH_ARGS[*]:-none} reasoning=${RPM_REASONING_EFFORT} ====" >>"$LOG"

# Cheap "is there a job for me right now?" probe for the idle branch: the
# consumer's peek is read-only and takes no claim.  When it says yes, the loop
# continues immediately instead of sleeping; when the gate was already closed
# (nothing new for the reviewer either) it exits so the supervisor owns the
# wait -- no process, no timer, no log churn.
#
# The peek is not cheap (~13s on a 48k-job store: it re-derives select() for
# every worker), so a positive answer is cached for JOB_AVAIL_TTL seconds and
# reused without another peek.  Only a yes is cached: a no can flip at any
# moment (another worker releases/settles), so it always re-peeks.
JOB_AVAIL_TTL="${DSH_JOB_AVAIL_TTL_SEC:-3}"
JOB_AVAIL_TS=0
JOB_AVAIL_OK=0
job_available() {
  local now
  now=$(date +%s)
  if (( JOB_AVAIL_OK == 1 )) && (( now - JOB_AVAIL_TS < JOB_AVAIL_TTL )); then
    return 0
  fi
  JOB_AVAIL_OK=0
  if python3 "$CONSUMER" --peek --wid "$WID" 2>/dev/null | python3 -c 'import json,sys
try:
    d=json.load(sys.stdin)
except Exception:
    sys.exit(1)
n=d.get("worker_claimable", d.get("claimable", 0))
sys.exit(0 if isinstance(n,(int,float)) and n>0 else 1)' 2>/dev/null; then
    JOB_AVAIL_OK=1
    JOB_AVAIL_TS=$(date +%s)
  fi
  (( JOB_AVAIL_OK == 1 ))
}

runs=0
while (( runs < MAX_RUNS )); do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"; exit 0
  fi
  runs=$(( runs + 1 ))

  # 1) Claim exactly one job.  No claimable job -> idle without spending a
  #    request (this is the anti-空转 gate; the supervisor starts every loop).
  if ! credential_ok; then
    # No key -> `dsh` dies in ~2s with MISSING_CREDENTIAL; claiming a job for
    # that run would only release it again (空转).  Idle without claiming.
    echo "$(date -Is) worker $WID no CodeFlow credential (env/.runtime/env); idle ${PAUSED_IDLE_SEC}s (no request spent)" >>"$LOG"
    sleep "$PAUSED_IDLE_SEC"
    continue
  fi
  rm -f "$MY_SECTION"
  SECTION_TEXT=""
  if ! python3 "$CONSUMER" --wid "$WID" --claim --out "$MY_SECTION" >>"$LOG" 2>&1; then
    echo "$(date -Is) worker $WID consumer failed; idle ${SLEEP_SEC}s" >>"$LOG"
  fi
  KEYS=$(sed -n '1s/^KEYS://p' "$MY_SECTION" 2>/dev/null || true)
  # Taskboard rows the claimed job stands for (rpm-consumer.py relay).  Handed
  # back on --commit so a row is closed only once its job is settled.
  BOARD_IDS=$(sed -n 's/^BOARD://p' "$MY_SECTION" 2>/dev/null | head -n 1 || true)
  if [[ -z "$KEYS" ]] || ! grep -q '^## ' "$MY_SECTION" 2>/dev/null; then
    if rpm_paused_now; then
      echo "$(date -Is) worker $WID no claimable job (RPM paused); idle ${PAUSED_IDLE_SEC}s (no request spent)" >>"$LOG"
      sleep "$PAUSED_IDLE_SEC"
    elif job_available; then
      # A claimable job appeared (another worker settled/created one): go.
      continue
    else
      reason=$(python3 "$CONSUMER" --peek --wid "$WID" 2>/dev/null | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("reason",""))
except Exception: print("")' 2>/dev/null || true)
      if [[ "$RUNS_IDLE_EXIT" == "1" ]]; then
        # Deliberate idle exit, not a crash: leave a marker so the supervisor
        # respawns immediately when work appears instead of applying crash
        # backoff (which delayed a live queue by up to 5 minutes).
        printf '%s\n' "$(date +%s)" >"$RUNTIME/workers/dsh-worker-${WID}.idle" 2>/dev/null || true
        echo "$(date -Is) worker $WID no claimable job (${reason:-unknown}); exiting for supervisor (no request spent)" >>"$LOG"
        exit 0
      fi
      delay=$(( SLEEP_SEC + RANDOM % (JITTER_SEC + 1) ))
      echo "$(date -Is) worker $WID no claimable job (${reason:-unknown}); idle ${delay}s (no request spent)" >>"$LOG"
      sleep "$delay"
    fi
    continue
  fi
  JOB="${KEYS%%,*}"
  CURRENT_RUN_OK=""
  if echo "$runs $(date +%s)" >"$CURRENT_RUN" 2>/dev/null; then CURRENT_RUN_OK=1; fi

  # Worktree snapshot baseline (edit runs only).  HEAD_BEFORE pins the commit,
  # so an edit that git commits itself (or that only touches an ignored-looking
  # path) is still detected; a non-git WORKDIR must never downgrade a real edit.
  DIRTY_BEFORE=0
  HEAD_BEFORE=""
  if [[ "$MODE" == "edit" ]]; then
    # Take the same snapshot lock the "said applied" check takes, so the two
    # probes can never interleave with a concurrent writer's index refresh.
    {
      if command -v flock >/dev/null 2>&1; then flock -w 5 9 || true; fi
      DIRTY_BEFORE=$(GIT_OPTIONAL_LOCKS=0 git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
      HEAD_BEFORE=$(git -C "$WORKDIR" rev-parse HEAD 2>/dev/null || true)
    } 9>"$RUNTIME/workers/dirty-snapshot.lock"
  fi

  EVENTS=$(mktemp "$RUNTIME/workers/dsh-events-${WID}.XXXXXX" 2>/dev/null) || EVENTS=$(mktemp)
  # `dsh --json` writes events to stdout; some launchers print the final
  # message on stderr instead, so stderr is captured separately and only used
  # when stdout carried no assistant text.
  SUM_TMP=$(mktemp "$RUNTIME/workers/dsh-final-${WID}.XXXXXX" 2>/dev/null) || SUM_TMP=$(mktemp)
  rc=0
  started=$(date +%s)
  DSH_ARGS=(--profile "$PROFILE")
  if [[ ${#PATCH_ARGS[@]} -gt 0 ]]; then DSH_ARGS+=("${PATCH_ARGS[@]}"); fi
  DSH_ARGS+=(--approval-policy never --permission-mode danger-full-access
             --add-dir "$ROOT" --add-dir "$WORKDIR" --json)
  TASK_TEXT=$(build_task)
  {
    echo "==== $(date -Is) worker=$WID run=$runs/$MAX_RUNS cwd=$WORKDIR job=$JOB session=fresh ===="
    # Heartbeat: `sleep 30 || break` matters -- with `set -e` a failed `sleep`
    # (killed child, EINTR) inside `while :` terminates the subshell, so a run
    # longer than 30s lost its heartbeat and the supervisor saw a dead worker.
    ( while :; do echo "$$ $(date +%s)" >"$HEARTBEAT" 2>/dev/null || true; sleep 30 || break; done ) 9>&- &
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
  TURNS=$(json_field "$SUMMARY" turns)
  FINAL_TEXT=$(json_field "$SUMMARY" final)

  # Session id is recorded for observability only; every run is a fresh
  # session (see the header), so a resume can never fail or re-send history.
  if [[ -n "$NEW_SID" ]]; then
    printf '{"session_id":"%s","ts":%s,"runs":%s,"fresh":true}\n' "$NEW_SID" "$(date +%s)" "$runs" >"$STATE_FILE.tmp.$$" \
      && mv -f "$STATE_FILE.tmp.$$" "$STATE_FILE" || true
  fi
  rm -f "$EVENTS" 2>/dev/null || true

  # 3) Verdict from the run's own final answer.  A worker that never saw the
  #    job's content (credential error, empty answer, hit max_turns) must not
  #    settle it: a verdict like "no-work: nothing to review" is not a review.
  if [[ -z "${SECTION_TEXT:-}" ]]; then
    SECTION_TEXT=$(sed -n '2,$p' "$MY_SECTION" 2>/dev/null | tr '\n' ' ' || true)
  fi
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
  elif [[ "${TURNS:-0}" -le 0 && -n "$ERR" ]]; then
    # No turn_start at all: dsh never reached the model (bad flags, missing
    # credential, unknown session).  That is a config bug, not a transient
    # error: back off instead of burning runs on it.
    quick=1
    echo "$(date -Is) worker $WID run=$runs died before reaching the model (${ERR:0:200}); backoff ${QUICK_EXIT_BACKOFF}s" >>"$LOG"
  fi

  # In edit mode a claimed "applied" is cross-checked: no worktree change, no
  # applied (downgraded to no-work by the consumer as well).
  if [[ "$MODE" == "edit" && "$VERDICT" == "applied" ]]; then
    {
      if command -v flock >/dev/null 2>&1; then flock -w 5 9 || true; fi
      DIRTY_AFTER=$(GIT_OPTIONAL_LOCKS=0 git -C "$WORKDIR" status --porcelain 2>/dev/null | wc -l || echo 0)
      HEAD_AFTER=$(git -C "$WORKDIR" rev-parse HEAD 2>/dev/null || true)
    } 9>"$RUNTIME/workers/dirty-snapshot.lock"
    if [[ -z "$HEAD_BEFORE" || "$HEAD_AFTER" != "$HEAD_BEFORE" ]]; then
      : # not a git worktree, or the run committed: the edit exists
    elif (( ${DIRTY_AFTER:-0} <= ${DIRTY_BEFORE:-0} )); then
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
  elif [[ -n "$SECTION_TEXT" ]] && ! content_seen "$FINAL_TEXT" "$SECTION_TEXT"; then
    echo "$(date -Is) worker $WID run=$runs verdict=$VERDICT but never quoted the job; releasing $JOB" >>"$LOG"
    python3 "$CONSUMER" --release --wid "$WID" --keys "$KEYS" --reason "verdict without reading the job" >>"$LOG" 2>&1 || true
  else
    python3 "$CONSUMER" --commit --wid "$WID" --keys "$KEYS" --verdict "$VERDICT" \
      --evidence "$EVIDENCE" ${BOARD_IDS:+--board "$BOARD_IDS"} >>"$LOG" 2>&1 || true
    SETTLED="$VERDICT"
    echo "$(date -Is) worker $WID run=$runs settled job=$JOB verdict=$VERDICT" >>"$LOG"
  fi

  run_cost_line "$rc" "$DUR" "$SUMMARY" "${SETTLED:-}" "$JOB" "$quick" "$ERR"
  if [[ -n "$FINAL_TEXT" ]]; then
    printf '%s\n' "$FINAL_TEXT" >"$LAST_OUT.tmp.$$" 2>/dev/null && mv -f "$LAST_OUT.tmp.$$" "$LAST_OUT" || true
  fi
  rm -f "$SUM_TMP" "$MY_SECTION" 2>/dev/null || true
  rm -f "$CURRENT_RUN" 2>/dev/null || true
  if [[ -z "$CURRENT_RUN_OK" ]]; then
    # CURRENT_RUN could not be written, so the supervisor cannot attribute
    # this run (and a stale marker from the previous run may linger).  Skip
    # the settle and re-claim next iteration; an uncommitted claim is
    # re-claimable by this worker, so no job is lost.
    echo "$(date -Is) worker $WID CURRENT_RUN not written; skipping settle for $JOB" >>"$LOG"
    continue
  fi

  if [[ "$quick" == "1" ]]; then
    sleep "$QUICK_EXIT_BACKOFF"
  elif [[ -z "$SETTLED" || "$SETTLED" == "no-work" ]]; then
    # A no-op / released run still costs a model turn: pause a little.  A
    # settled job needs no pause -- the next claim is ready (or the idle
    # branch sleeps anyway).
    sleep $(( NOOP_BACKOFF + RANDOM % (JITTER_SEC + 1) ))
  fi
done
rm -f "$CURRENT_RUN" 2>/dev/null || true
echo "$(date -Is) worker $WID reached max_runs=$MAX_RUNS; exit for supervisor respawn" >>"$LOG"
exit 0
