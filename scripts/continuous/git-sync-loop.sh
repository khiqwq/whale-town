#!/usr/bin/env bash
# Auto-commit safe trees, merge dsh edit worktrees, and push with rebase retry.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/git-sync.log"
mkdir -p "$(dirname "$LOG")"
cd "$ROOT"
# shellcheck disable=SC1091
source "$ROOT/scripts/continuous/git-env.sh"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
git config advice.addIgnoredFile false >/dev/null 2>&1 || true

rotate_log() {
  local f="$1" max="${2:-2097152}" size
  [[ -f "$f" ]] || return 0
  size=$(stat -c %s "$f" 2>/dev/null || echo 0)
  if [[ "$size" -gt "$max" ]]; then
    tail -n 1500 "$f" >"$f.tmp" 2>/dev/null && mv -f "$f.tmp" "$f" || rm -f "$f.tmp"
  fi
}

exec 9>"$RUNTIME/git-sync.lock"
if ! flock -n 9; then
  echo "$(date -Is) git-sync already running; exit" >>"$LOG"
  exit 0
fi

# Edit workers commit on wha1/* branches in separate worktrees.  Merge those
# commits into main before staging/pushing, otherwise their work is stranded.
merge_edit_branches() {
  local br
  while IFS= read -r br; do
    [[ -n "$br" ]] || continue
    if git merge-base --is-ancestor "$br" HEAD 2>/dev/null; then
      continue
    fi
    echo "merge $br" >>"$LOG"
    if ! git -c user.email=whale-bot@local -c user.name=WhaleBot \
      merge --no-edit --no-ff "$br" >>"$LOG" 2>&1; then
      echo "conflict merging $br; aborting merge" >>"$LOG"
      git merge --abort 2>/dev/null || true
    fi
  done < <(git for-each-ref --format='%(refname:short)' refs/heads/wha1 2>/dev/null || true)
}

sync_once() {
  echo "==== $(date -Is) git-sync ===="
  git fetch origin 2>&1 || true
  merge_edit_branches
  # only safe trees
  git add -A scripts crates docs platforms magpie-agent-mingyue mingyue 2>/dev/null || true
  git add -u -- . 2>/dev/null || true
  # never stage secrets/runtime/local state even if force-added somehow
  git reset -q -- .runtime mingyue.secrets.json mingyue.json credentials state 2>/dev/null || true
  if ! git diff --cached --quiet; then
    local msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
    git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg" 2>&1 || true
  else
    echo "clean"
  fi

  # Push only when local main is ahead; otherwise fast-forward from origin.
  local ahead=0
  if git rev-parse --verify origin/main >/dev/null 2>&1; then
    ahead=$(git rev-list --count origin/main..HEAD 2>/dev/null || echo 0)
  else
    ahead=1
  fi
  if [[ "${ahead:-0}" -gt 0 ]]; then
    local attempt
    for attempt in 1 2 3; do
      if git push origin HEAD:main 2>&1; then
        return 0
      fi
      echo "push rejected (attempt $attempt); rebasing onto origin/main" >>"$LOG"
      git fetch origin 2>&1 || true
      if ! git pull --rebase --autostash origin main 2>&1; then
        git rebase --abort 2>/dev/null || true
        echo "rebase failed; will retry next cycle" >>"$LOG"
        return 0
      fi
    done
  else
    git pull --ff-only origin main 2>&1 || true
  fi
}

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
    exit 0
  fi
  rotate_log "$LOG"
  sync_once >>"$LOG" 2>&1 || echo "$(date -Is) sync_once failed rc=$?" >>"$LOG"
  sleep "${GIT_SYNC_SEC:-180}"
done
