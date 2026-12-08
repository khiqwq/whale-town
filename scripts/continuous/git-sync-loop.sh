#!/usr/bin/env bash
# Durable, single-instance git sync loop.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/git-sync.log"
LOCK="$RUNTIME/git-sync.lock"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/workers"
cd "$ROOT"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"

# A malformed inherited GIT_CONFIG_* environment (COUNT without KEY_n) makes
# every git invocation fail.  Drop it before doing anything else.
unset GIT_CONFIG_COUNT 2>/dev/null || true
for i in $(seq 0 31); do
  unset "GIT_CONFIG_KEY_$i" "GIT_CONFIG_VALUE_$i" 2>/dev/null || true
done
export GIT_TERMINAL_PROMPT=0
export GIT_EDITOR=true
export GIT_SEQUENCE_EDITOR=true

# One sync loop only; a second copy exits quietly and lets the owner run.
exec 9>"$LOCK"
if ! flock -n 9; then
  echo "$(date -Is) another git-sync loop holds $LOCK; exiting" >>"$LOG"
  exit 0
fi

git config advice.addIgnoredFile false >/dev/null 2>&1 || true

# Explicit allowlist: never stage the whole tree.
SAFE_PATHS=(
  scripts
  crates
  docs
  platforms
  magpie-agent-mingyue
  mingyue
  Cargo.toml
  Cargo.lock
  README.md
  start.sh
  mingyue.example.json
)

rotate_log() {
  local size
  size=$(stat -c %s "$LOG" 2>/dev/null || true)
  [[ "$size" =~ ^[0-9]+$ ]] || size=0
  if (( size > 5 * 1024 * 1024 )); then
    if tail -c 1048576 "$LOG" >"$LOG.tmp.$$" 2>/dev/null; then
      mv -f "$LOG.tmp.$$" "$LOG"
    else
      rm -f "$LOG.tmp.$$" 2>/dev/null || true
    fi
  fi
}

# Push, and on rejection/non-fast-forward rebase onto origin/main and retry.
# Never force-push.  The caller logs stdout/stderr to $LOG.
push_with_retry() {
  local attempt=1 delay=5 out rc
  while (( attempt <= 3 )); do
    if out=$(git push origin HEAD:main 2>&1); then
      echo "push ok (attempt $attempt)"
      return 0
    else
      rc=$?
    fi
    echo "push failed (attempt $attempt rc=$rc):"
    printf '%s\n' "$out"
    echo "pull --rebase origin main"
    if out=$(git pull --rebase origin main 2>&1); then
      echo "rebase ok"
    else
      echo "rebase failed; aborting rebase:"
      printf '%s\n' "$out"
      git rebase --abort 2>/dev/null || true
    fi
    if (( attempt < 3 )); then
      echo "retrying push in ${delay}s"
      sleep "$delay"
      delay=$(( delay * 2 ))
      if (( delay > 60 )); then delay=60; fi
    fi
    attempt=$(( attempt + 1 ))
  done
  echo "push failed after 3 attempts; commit remains local (no force-push)"
  return 1
}

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
    exit 0
  fi
  rotate_log
  {
    echo "==== $(date -Is) git-sync ===="
    git fetch origin 2>&1 || true

    for p in "${SAFE_PATHS[@]}"; do
      [[ -e "$p" ]] || continue
      git add -A -- "$p" 2>/dev/null || true
    done

    # Never stage secrets/runtime even if force-added somehow.
    git reset -q -- .runtime mingyue.secrets.json mingyue.json credentials 2>/dev/null || true

    if git diff --cached --quiet; then
      echo "clean"
      git pull --ff-only origin main 2>&1 || true
    else
      msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
      if git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg"; then
        echo "committed: $msg"
        push_with_retry || true
      else
        echo "commit failed; skipping push"
      fi
    fi
  } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
