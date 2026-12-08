#!/usr/bin/env bash
# Auto-commit + push non-secret changes every few minutes.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/git-sync.log"
mkdir -p "$(dirname "$LOG")"
cd "$ROOT"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
    exit 0
  fi
  {
    echo "==== $(date -Is) git-sync ===="
    git fetch origin 2>&1 || true
    # merge worktree edits into main workspace carefully: only commit from ROOT
    # stage safe paths only
    git add -A \
      ':!.runtime' \
      ':!mingyue.secrets.json' \
      ':!mingyue.json' \
      ':!credentials/*.json' \
      ':!.env' \
      ':!.env.*' 2>&1 || true
    # also explicitly add continuous scripts if present
    git add scripts/continuous 2>/dev/null || true
    if ! git diff --cached --quiet; then
      msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
      git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg" 2>&1 || true
      git push origin HEAD:main 2>&1 || git push origin HEAD 2>&1 || true
    else
      echo "clean"
      # still try pull --ff-only to stay current
      git pull --ff-only origin main 2>&1 || true
    fi
  } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
