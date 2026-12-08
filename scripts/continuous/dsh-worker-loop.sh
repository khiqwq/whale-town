#!/usr/bin/env bash
# One durable dsh headless iteration loop (analyze or edit).
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
# shellcheck disable=SC1091
source "$ROOT/scripts/continuous/git-env.sh"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
export DSH_PERMISSION_MODE=danger-full-access
# dsh only accepts FEEDBACK_ONLY | DISABLED; the old "OFF" value made every
# launch print a ValidationError.  Normalize it (and keep valid overrides).
case "${DSH_TELEMETRY_MODE:-DISABLED}" in
  OFF|off|0|"") export DSH_TELEMETRY_MODE=DISABLED ;;
esac

WID="${1:?worker id}"
MODE="${2:-analyze}" # analyze | edit
LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
WT="$RUNTIME/worktrees/w${WID}"
TIMEOUT_SEC="${DSH_WORKER_TIMEOUT:-900}"
SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-8}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees"

rotate_log() {
  local f="$1" max="${2:-5242880}" size
  [[ -f "$f" ]] || return 0
  size=$(stat -c %s "$f" 2>/dev/null || echo 0)
  if [[ "$size" -gt "$max" ]]; then
    tail -n 2000 "$f" >"$f.tmp" 2>/dev/null && mv -f "$f.tmp" "$f" || rm -f "$f.tmp"
  fi
}

# One process per worker id, even if the supervisor races itself.
exec 9>"$RUNTIME/workers/dsh-${WID}.lock"
if ! flock -n 9; then
  echo "$(date -Is) worker $WID already running; exit" >>"$LOG"
  exit 0
fi

cd "$ROOT"
if [[ "$MODE" == "edit" ]]; then
  if [[ ! -d "$WT/.git" && ! -f "$WT/.git" ]]; then
    git worktree prune 2>/dev/null || true
    git worktree remove --force "$WT" 2>/dev/null || true
    git worktree add -f "$WT" -b "wha1/w${WID}" HEAD >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" "wha1/w${WID}" >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" HEAD >>"$LOG" 2>&1 || true
  fi
  WORKDIR="$WT"
  if [[ ! -d "$WORKDIR" ]]; then WORKDIR="$ROOT"; fi
else
  WORKDIR="$ROOT"
fi

TASK_ANALYZE="Lead optimizer for whale-town at $WORKDIR. Focus: eliminate wasted ping/discarded RPM responses, kill reasoning_effort waste (prefer none so finish_reason=stop), tighten continuous workflows (supervisor/dsh/git/tailscale). Use subagent/subagent_fork/agent-team/workflow freely (unlimited). Do NOT touch secrets/credentials/.runtime/env/mingyue.secrets.json. Prefer durable edits under scripts/continuous and crates. Summarize <=15 lines."
TASK_EDIT="Implement one high-value whale-town improvement at $WORKDIR aimed at ping waste, reasoning waste, or workflow reliability. Read $RUNTIME/dsh-focus.md first for the live RPM consensus digest; use one concrete item when it beats your own idea. Spawn subagents freely (unlimited depth/concurrency). Never touch secrets/credentials/.runtime/env/mingyue.secrets.json. External git-sync commits — just edit. End with short summary."

# Commit an edit worker's tree so git-sync can merge it into main instead of
# leaving the work stranded on a worktree branch forever.
commit_worktree() {
  [[ "$MODE" == "edit" ]] || return 0
  [[ -d "$WORKDIR/.git" || -f "$WORKDIR/.git" ]] || return 0
  git -C "$WORKDIR" add -A scripts crates docs platforms magpie-agent-mingyue mingyue 2>/dev/null || true
  git -C "$WORKDIR" reset -q -- .runtime mingyue.secrets.json mingyue.json credentials 2>/dev/null || true
  if ! git -C "$WORKDIR" diff --cached --quiet 2>/dev/null; then
    git -C "$WORKDIR" -c user.email=whale-bot@local -c user.name=WhaleBot \
      commit -m "wha1/w${WID}: dsh edit $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')" \
      >>"$LOG" 2>&1 || true
  fi
}

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"
    exit 0
  fi
  rotate_log "$LOG"
  TASK="$TASK_ANALYZE"
  if [[ "$MODE" == "edit" ]]; then
    TASK="$TASK_EDIT"
    if [[ -s "$RUNTIME/dsh-focus.md" ]]; then
      FOCUS="$(head -c 1200 "$RUNTIME/dsh-focus.md" 2>/dev/null || true)"
      [[ -n "$FOCUS" ]] && TASK+=$'\n\n'"RPM consensus digest (prefer a concrete item):"$'\n'"$FOCUS"
    fi
  fi
  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR ===="
    cd "$WORKDIR"
    timeout --kill-after=30 "$TIMEOUT_SEC" dsh --profile whale --approval-policy never \
      --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" \
      "$TASK" || echo "dsh_exit:$?"
  } >>"$LOG" 2>&1 || true
  commit_worktree
  sleep $((SLEEP_SEC + RANDOM % 5))
done
