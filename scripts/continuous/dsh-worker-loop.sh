#!/usr/bin/env bash
# One durable dsh headless iteration loop (analyze or edit).
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
export DSH_PERMISSION_MODE=danger-full-access
export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-OFF}"

WID="${1:?worker id}"
MODE="${2:-analyze}" # analyze | edit
LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees"

cd "$ROOT"
if [[ "$MODE" == "edit" ]]; then
  if [[ ! -d "$WT/.git" && ! -f "$WT/.git" ]]; then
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

TASK_ANALYZE="You are optimizing the whale-town (Mingyue) Rust project at $WORKDIR. Read README.md and crates/, identify one concrete improvement (perf, correctness, docs, DX). Do NOT modify secrets, .runtime/env, mingyue.secrets.json, or credentials. Prefer small safe code/docs changes. If you change code, keep builds green. Summarize what you did in <=10 lines."
TASK_EDIT="You are a coding agent iterating on whale-town at $WORKDIR. Inspect recent commits and code; implement one small high-value improvement (bugfix, perf, test, or clearer docs). Never touch secrets/credentials/.runtime/env/mingyue.secrets.json. Commit is handled externally — just edit files. End with a short summary."

while true; do
  # hard stop date Asia/Tokyo
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"
    exit 0
  fi
  TASK="$TASK_ANALYZE"
  [[ "$MODE" == "edit" ]] && TASK="$TASK_EDIT"
  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR ===="
    cd "$WORKDIR"
    timeout 900 dsh --profile whale --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" \
      "$TASK" || echo "dsh_exit:$?"
  } >>"$LOG" 2>&1 || true
  sleep "${DSH_WORKER_SLEEP_SEC:-8}"
done
