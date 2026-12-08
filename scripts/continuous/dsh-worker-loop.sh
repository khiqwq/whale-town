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

  started=$SECONDS
  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR ===="
    cd "$WORKDIR"
    dsh_args=(--profile whale --approval-policy never --permission-mode danger-full-access)
    # NB: never end a `set -e` line with a failing `[[ ]] && ...` guard.
    if [[ -f "$PATCH_YML" ]]; then dsh_args+=(--patch "$PATCH_YML"); fi
    dsh_args+=(--add-dir "$ROOT" --add-dir "$WORKDIR")
    timeout "$RUN_TIMEOUT" dsh "${dsh_args[@]}" "${TASK_BASE}$(append_hints)" || echo "dsh_exit:$?"
  } >>"$LOG" 2>&1 || true
  last_elapsed=$(( SECONDS - started ))
  last_stamp="$(stamp "$RUNTIME/rpm-insights.json" "$RUNTIME/rpm/optimization.md" "$RUNTIME/dsh-focus.md")"
  # Jittered idle: base + 0..7s so 60+ workers never wake in lockstep.
  sleep "$(( BASE_SLEEP + RANDOM % 8 ))"
done
