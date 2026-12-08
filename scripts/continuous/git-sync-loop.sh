#!/usr/bin/env bash
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/git-sync.log"
mkdir -p "$(dirname "$LOG")"
cd "$ROOT"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
git config advice.addIgnoredFile false >/dev/null 2>&1 || true

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
    exit 0
  fi
  {
    echo "==== $(date -Is) git-sync ===="
    git fetch origin 2>&1 || true
    # only safe trees
    git add -A scripts crates docs platforms magpie-agent-mingyue mingyue 2>/dev/null || true
    git add -u -- . 2>/dev/null || true
    # never stage secrets even if force-added somehow
    git reset -q -- .runtime mingyue.secrets.json mingyue.json credentials 2>/dev/null || true
    if ! git diff --cached --quiet; then
      msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
      git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg" 2>&1 || true
      git push origin HEAD:main 2>&1 || git push origin HEAD 2>&1 || true
    else
      echo "clean"
      git pull --ff-only origin main 2>&1 || true
    fi
  } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
