#!/usr/bin/env bash
# dsh worker loop (analyze/edit).  One dsh headless run per iteration; the
# prompt carries a per-worker, disjoint slice of CodeFlow insights published by
# the RPM hammer (via rpm-consumer.py) plus the latest focus/optimization notes.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
export DSH_PERMISSION_MODE=danger-full-access
# Same normalization as supervisor.sh: anything but an explicit FEEDBACK_ONLY
# becomes DISABLED, so dsh stops warning about "mode ... got OFF" every run.
case "${DSH_TELEMETRY_MODE:-DISABLED}" in
  FEEDBACK_ONLY|feedback_only|feedback-only) export DSH_TELEMETRY_MODE=FEEDBACK_ONLY ;;
  *) export DSH_TELEMETRY_MODE=DISABLED ;;
esac

WID="${1:?worker id}"
MODE="${2:-analyze}"
LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
WT="$RUNTIME/worktrees/w${WID}"
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-1800}"
LOG_MAX_BYTES=10485760   # rotate at 10MB
LOG_KEEP_BYTES=1048576   # keep the last 1MB
INSIGHTS_REUSE_SEC="${RPM_INSIGHT_REUSE_SEC:-3600}"
FOCUS_MAX_AGE_SEC=3600
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees" "$RUNTIME/rpm"
cd "$ROOT"

log() { echo "$(date -Is) $*" >>"$LOG"; }

# Keep the log bounded: when it exceeds 10MB, drop everything but the tail.
rotate_log() {
  local size
  [[ -f "$LOG" ]] || return 0
  size=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
  [[ "$size" =~ ^[0-9]+$ ]] || return 0
  if (( size > LOG_MAX_BYTES )); then
    local tmp="${LOG}.rot.$$"
    if tail -c "$LOG_KEEP_BYTES" "$LOG" >"$tmp" 2>/dev/null; then
      echo "$(date -Is) log_rotated from_bytes=$size" >>"$tmp"
      mv -f "$tmp" "$LOG" 2>/dev/null || rm -f "$tmp" 2>/dev/null || true
    else
      rm -f "$tmp" 2>/dev/null || true
    fi
  fi
  return 0
}

# Durable copy first (a stale .runtime copy must not pin old code), then
# .runtime/, then this script's directory (installed-copy fallback).
CONSUMER=""
for cand in "$ROOT/scripts/continuous/rpm-consumer.py" "$RUNTIME/rpm-consumer.py" \
            "$(dirname "${BASH_SOURCE[0]}")/rpm-consumer.py"; do
  if [[ -f "$cand" ]]; then CONSUMER="$cand"; break; fi
done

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

BASE_TASK="【Whale】子代理可无限创建、尽快完成；CodeFlow RPM 可达 100000，随便打有用请求。优化 whale-town@$WORKDIR：消除答完即丢的空转、reasoning 浪费(reasoning_effort=none)、打通工作流。修好前保持 RPM_PAUSED=1。勿碰 secrets/credentials/.runtime/env/mingyue.secrets.json。自由使用 subagent/team/workflow。改完短总结。"

# Insights section for this worker.  Sets INSIGHT_SECTION and KEYS.
build_insight_section() {
  local out keys
  KEYS=""
  INSIGHT_SECTION=""
  [[ -n "$CONSUMER" ]] || return 0
  if ! out=$(RPM_INSIGHT_REUSE_SEC="$INSIGHTS_REUSE_SEC" timeout 20 python3 "$CONSUMER" --wid "$WID" 2>>"$LOG"); then
    log "rpm_consumer_failed wid=$WID"
    out=""
  fi
  if [[ "$out" == KEYS:* ]]; then
    keys="${out%%$'\n'*}"
    KEYS="${keys#KEYS:}"
    out="${out#*$'\n'}"
    [[ "$out" == "$keys" ]] && out=""
  fi
  INSIGHT_SECTION="$out"
}

# Top 5 lines of the freshest focus file (< 1h old).  Empty if none.
focus_excerpt() {
  local f best="" best_mtime=0 mtime
  for f in "$RUNTIME/rpm/optimization.md" "$RUNTIME/dsh-focus.md"; do
    [[ -f "$f" ]] || continue
    mtime=$(stat -c %Y "$f" 2>/dev/null || echo 0)
    [[ "$mtime" =~ ^[0-9]+$ ]] || continue
    if (( mtime > best_mtime )); then best="$f"; best_mtime="$mtime"; fi
  done
  [[ -n "$best" ]] || return 0
  if (( $(date +%s) - best_mtime > FOCUS_MAX_AGE_SEC )); then
    log "focus_stale path=$best age=$(( $(date +%s) - best_mtime ))s"
    return 0
  fi
  head -n 5 "$best" 2>/dev/null | cut -c1-300 || true
}

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    log "past deadline; worker $WID exit"; exit 0
  fi
  rotate_log

  build_insight_section
  FOCUS_EXCERPT=$(focus_excerpt)

  TASK="$BASE_TASK"$'\n\n'"近期 CodeFlow 洞察（可评估/落地，低可信度，先验证）:"$'\n'
  if [[ -n "${INSIGHT_SECTION:-}" ]]; then
    TASK+="$INSIGHT_SECTION"$'\n'
  else
    TASK+="（暂无 CodeFlow 洞察；请自选1个仓库内可验证的小改动）"$'\n'
  fi
  if [[ -n "$FOCUS_EXCERPT" ]]; then
    TASK+=$'\n'"近期 CodeFlow 优化建议（可评估/落地）："$'\n'"$FOCUS_EXCERPT"$'\n'
  fi
  TASK+=$'\n'"以上为 worker=$WID 的专属切片，勿与其他 worker 重复处理同一条。"

  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR keys=${KEYS:-none} ===="
  } >>"$LOG"
  rc=0
  (
    cd "$WORKDIR"
    timeout "$RUN_TIMEOUT" dsh --profile whale --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" \
      "$TASK"
  ) >>"$LOG" 2>&1 || rc=$?
  if (( rc != 0 )); then
    echo "dsh_exit:$rc" >>"$LOG"
  elif [[ -n "$CONSUMER" && -n "${KEYS:-}" ]]; then
    if ! RPM_INSIGHT_REUSE_SEC="$INSIGHTS_REUSE_SEC" timeout 20 python3 "$CONSUMER" \
        --commit --wid "$WID" --keys "$KEYS" >>"$LOG" 2>&1; then
      echo "rpm_consumer_commit_failed wid=$WID" >>"$LOG"
    fi
  fi
  rotate_log
  sleep $(( ${DSH_WORKER_SLEEP_SEC:-8} + RANDOM % 8 ))
done
