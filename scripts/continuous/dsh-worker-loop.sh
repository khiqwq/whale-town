#!/usr/bin/env bash
# Continuous dsh worker loop: analyze/edit with quick-exit backoff, 10MB log rotation,
# CodeFlow no-thinking patch, and recent-insight / optimization hints appended to the task.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck source=/dev/null
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
export DSH_PERMISSION_MODE=danger-full-access
export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-OFF}"

WID="${1:?worker id}"
MODE="${2:-analyze}"
LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
WT="$RUNTIME/worktrees/w${WID}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PATCH_YML="${DSH_PATCH_YML:-$SCRIPT_DIR/dsh-codeflow.patch.yml}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-900}"
BASE_SLEEP="${DSH_WORKER_SLEEP_SEC:-8}"
LOG_MAX_BYTES="${DSH_LOG_MAX_BYTES:-10485760}"
QUICK_EXIT_SEC="${DSH_QUICK_EXIT_SEC:-45}"
# Numeric env vars feed sleep/timeout/arithmetic; empty or non-integer values would crash the loop.
require_int() {
  local name="$1" def="$2" val="${!1:-}"
  if [[ -z "$val" ]]; then
    printf -v "$name" '%s' "$def"
  elif [[ ! "$val" =~ ^[0-9]+$ ]]; then
    echo "$(date -Is) invalid $name='$val' (want non-negative integer); falling back to $def" >&2
    printf -v "$name" '%s' "$def"
  fi
}
require_int RUN_TIMEOUT 900
require_int BASE_SLEEP 8
require_int LOG_MAX_BYTES 10485760
require_int QUICK_EXIT_SEC 45
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees"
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

TASK_BASE="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town@$WORKDIR：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

# Append up to two recent CodeFlow insights (<=160 chars each) and the RPM guidance file.
append_hints() {
  local hints="" t
  if [[ -s "$RUNTIME/rpm-insights.json" ]]; then
    t="$(python3 - "$RUNTIME/rpm-insights.json" <<'PY' 2>/dev/null || true
import json, sys
try:
    data = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    sys.exit(0)
items = [str(x.get("text", ""))[:160] for x in data.get("top", []) if isinstance(x, dict)]
items = [x for x in items if x.strip()][:2]
if items:
    print(" 近期 CodeFlow 洞察（可评估/落地）：" + " | ".join(items))
PY
)"
    hints+="$t"
  fi
  local guide="$RUNTIME/rpm/optimization.md"
  [[ -s "$guide" ]] || guide="$RUNTIME/dsh-focus.md"
  if [[ -s "$guide" ]]; then
    t="$(head -c 600 "$guide" 2>/dev/null | tr '\n' ' ' || true)"
    [[ -n "$t" ]] && hints+=" 近期 CodeFlow 优化建议（可评估/落地）：$t"
  fi
  printf '%s' "$hints"
}

rotate_log() {
  [[ -f "$LOG" ]] || return 0
  local size
  size="$(stat -c %s "$LOG" 2>/dev/null || echo 0)"
  if (( size > LOG_MAX_BYTES )); then
    mv -f "$LOG" "$LOG.1"
  fi
}

# Probe insight source mtimes so a worker with nothing new to say can idle cheaply.
stamp() { stat -c %Y "$@" 2>/dev/null | paste -sd, - || true; }
last_stamp=""
last_elapsed=0
quick=0

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"; exit 0
  fi
  rotate_log
  cur_stamp="$(stamp "$RUNTIME/rpm-insights.json" "$RUNTIME/rpm/optimization.md" "$RUNTIME/dsh-focus.md")"

  # Quick-exit backoff: if the previous run ended in well under QUICK_EXIT_SEC with no new
  # insight input, back off exponentially instead of hammering dsh for nothing.
  if [[ -n "$last_stamp" && "$cur_stamp" == "$last_stamp" && "${last_elapsed:-0}" -lt "$QUICK_EXIT_SEC" ]]; then
    quick+=1
  else
    quick=0
  fi
  if (( quick > 0 )); then
    shift_n=$(( quick > 6 ? 6 : quick ))
    backoff=$(( BASE_SLEEP * (1 << shift_n) ))
    (( backoff > 300 )) && backoff=300
    echo "$(date -Is) worker=$WID quick-exit x$quick; backoff ${backoff}s" >>"$LOG"
    sleep "$backoff"
    continue
  fi

  # Claim one work item from the reviewed queue before spending a run.  Without
  # this hop every worker re-read the same static hint files and answered
  # "答完即丢": the answer never became a claimed, committed work item.
  section="$(timeout 30 python3 "$ROOT/scripts/continuous/rpm-consumer.py" --wid "$WID" 2>>"$LOG" || true)"
  claim_keys="$(printf '%s\n' "$section" | head -1 | sed -n 's/^KEYS://p')"
  section_body="$(printf '%s\n' "$section" | tail -n +2)"
  if [[ -z "${claim_keys// /}" ]]; then
    # Nothing claimable: idle cheaply instead of spending a request that can
    # only come back NO-WORK.
    echo "$(date -Is) worker=$WID no claimable work; idle" >>"$LOG"
    sleep "$(( BASE_SLEEP + RANDOM % 8 ))"
    continue
  fi

  started=$SECONDS
  # dsh's real exit status, captured inside the redirect block: the
  # `|| echo "dsh_exit:$?"` logger made the group itself exit 0, so commit vs
  # reject could never tell a clean run from a crashed one.
  rc_file="$RUNTIME/logs/.rc-$WID"
  : >"$rc_file"
  # Size of the log before this run, so the block below can grep only its own stderr.
  boot_log_start=0
  [[ -f "$LOG" ]] && boot_log_start="$(stat -c %s "$LOG" 2>/dev/null || echo 0)"
  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR keys=$claim_keys ===="
    cd "$WORKDIR"
    dsh_args=(--profile whale --approval-policy never --permission-mode danger-full-access)
    # NB: never end a `set -e` line with a failing `[[ ]] && ...` guard.
    if [[ -f "$PATCH_YML" ]]; then dsh_args+=(--patch "$PATCH_YML"); fi
    dsh_args+=(--add-dir "$ROOT" --add-dir "$WORKDIR")
    dsh_rc=0
    timeout "$RUN_TIMEOUT" dsh "${dsh_args[@]}" "${TASK_BASE}${section_body}$(append_hints)" || dsh_rc=$?
    # A boot that dies right after arg parsing (e.g. the app's option parser rejecting
    # --approval-policy / --permission-mode, code 1, no model turn) would otherwise reject
    # the claim, and every other worker on that same dsh build fails the same way: the
    # queue never drains. Retry once with the shipped headless profile and only its
    # universally supported flags.
    # The log size must be taken in the parent shell: inside this block `$LOG` is
    # already redirected, so `stat` would report the fd offset, not the file size.
    if (( dsh_rc != 0 && dsh_rc != 124 )); then
      sleep 1
      boot_err="$(tail -c +$((boot_log_start + 1)) "$LOG" 2>/dev/null || true)"
      if grep -qiE 'unknown option|unrecognized option|invalid option|approval-policy' <<<"$boot_err"; then
        echo "$(date -Is) worker=$WID dsh rejected its options (rc=$dsh_rc); retrying once with PROFILE=headless" >>"$LOG"
        PROFILE="${DSH_FALLBACK_PROFILE:-headless}"
        headless_args=(--profile "$PROFILE" --add-dir "$ROOT" --add-dir "$WORKDIR")
        if [[ -f "$PATCH_YML" ]]; then headless_args+=(--patch "$PATCH_YML"); fi
        dsh_rc=0
        timeout "$RUN_TIMEOUT" dsh "${headless_args[@]}" "${TASK_BASE}${section_body}$(append_hints)" || dsh_rc=$?
        echo "dsh_fallback_exit:$dsh_rc"
      fi
    fi
    echo "dsh_exit:$dsh_rc"
    echo "$dsh_rc" >"$rc_file"
  } >>"$LOG" 2>&1 || true
  run_rc="$(head -n1 "$rc_file" 2>/dev/null || true)"
  [[ "$run_rc" =~ ^[0-9]+$ ]] || run_rc=1
  # timeout(1) exits 124 when it killed dsh at RUN_TIMEOUT; record it explicitly
  # so a hung run is distinguishable from a dsh crash in the log.
  if (( run_rc == 124 )); then
    echo "$(date -Is) worker=$WID dsh timed out after ${RUN_TIMEOUT}s; rejecting claim" >>"$LOG"
  fi
  # Settle the claim: a clean run commits it (one-shot, never re-fed); a failed
  # or timed-out run rejects it so the same row is not offered to every worker in a loop.
  if (( run_rc == 0 )); then
    timeout 30 python3 "$ROOT/scripts/continuous/rpm-consumer.py" --commit \
      --wid "$WID" --keys "$claim_keys" >>"$LOG" 2>&1 || true
  else
    timeout 30 python3 "$ROOT/scripts/continuous/rpm-consumer.py" --reject \
      --wid "$WID" --keys "$claim_keys" >>"$LOG" 2>&1 || true
  fi
  last_elapsed=$(( SECONDS - started ))
  last_stamp="$(stamp "$RUNTIME/rpm-insights.json" "$RUNTIME/rpm/optimization.md" "$RUNTIME/dsh-focus.md")"
  # Jittered idle: base + 0..7s so 60+ workers never wake in lockstep.
  sleep "$(( BASE_SLEEP + RANDOM % 8 ))"
done
