#!/usr/bin/env bash
# Durable, single-instance git sync loop.
#
# Usage:
#   git-sync-loop.sh          # run forever (default; GIT_SYNC_SEC between cycles)
#   git-sync-loop.sh --once   # run exactly one cycle, then exit
#
# Env:
#   GIT_SYNC_DRY_RUN=1        # do everything EXCEPT push (and except the
#                             # pull --rebase / pull --ff-only that only exist to
#                             # make a push succeed); logs "dry-run: skip push".
#   GIT_SYNC_SEC=180          # sleep between cycles in loop mode.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/git-sync.log"
LOCK="$RUNTIME/git-sync.lock"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/workers"
cd "$ROOT"
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"

# A malformed inherited GIT_CONFIG_* environment (COUNT without KEY_n) makes
# every git invocation fail.  Prefer the shared sanitizer next to this script;
# fall back to the inline unset if it is not deployed.
_here=$(cd "$(dirname "${BASH_SOURCE[0]}")" 2>/dev/null && pwd || echo "")
if [[ -n "$_here" && -r "$_here/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$_here/git-env.sh"
else
  unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS 2>/dev/null || true
  for i in $(seq 0 31); do
    unset "GIT_CONFIG_KEY_$i" "GIT_CONFIG_VALUE_$i" 2>/dev/null || true
  done
fi
export GIT_TERMINAL_PROMPT=0
export GIT_EDITOR=true
export GIT_SEQUENCE_EDITOR=true

ONCE=0
for arg in "$@"; do
  case "$arg" in
    --once) ONCE=1 ;;
    -h|--help)
      sed -n '2,15p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "git-sync-loop: unknown argument: $arg" >&2; exit 2 ;;
  esac
done
DRY_RUN="${GIT_SYNC_DRY_RUN:-0}"
case "$DRY_RUN" in 1|true|yes) DRY_RUN=1 ;; *) DRY_RUN=0 ;; esac

# One sync loop only; a second copy exits quietly and lets the owner run.
# In dry-run --once mode a held lock (a live loop is running) is not an error:
# the cycle is skipped read-only and we exit 0 so the integrator can verify.
exec 9>"$LOCK"
if ! flock -n 9; then
  if (( ONCE && DRY_RUN )); then
    echo "git-sync: another loop holds $LOCK; --once dry-run skipped (lock held)" >&2
    exit 0
  fi
  echo "$(date -Is) another git-sync loop holds $LOCK; exiting" >>"$LOG"
  exit 0
fi

git config advice.addIgnoredFile false >/dev/null 2>&1 || true

# Explicit allowlist: never stage the whole tree.  mingyue.example.json is the
# public template; mingyue.json / mingyue.secrets.json are never staged.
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
# Paths that must never be staged, even if force-added somewhere upstream.
NEVER_PATHS=(.runtime mingyue.secrets.json mingyue.json credentials state)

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

# True when merging the branch could not change HEAD:
#  - the tip is already an ancestor of HEAD, or
#  - the tip's tree is identical to HEAD's tree (no content change; merging
#    would only manufacture empty --no-ff merge commits forever), or
#  - the branch has no commit.
# A failed `git diff` (rc>1) is NOT treated as "same tree" so real merges still
# happen; conflicts are handled by the recorded-tip logic below.
branch_has_nothing_to_merge() {
  local br=$1 rc=0
  git rev-parse --verify -q "$br^{commit}" >/dev/null 2>&1 || return 0
  git merge-base --is-ancestor "$br" HEAD 2>/dev/null && return 0
  git diff --quiet HEAD "$br" -- 2>/dev/null || rc=$?
  (( rc == 0 ))
}

# Conflict state: .runtime/git-sync.conflict.<branch> holds the branch tip sha
# (plus when it was recorded).  While the tip is unchanged we do not retry the
# merge, so one conflict is logged once instead of every cycle.
conflict_file() { printf '%s/git-sync.conflict.%s\n' "$RUNTIME" "${1//\//_}"; }
recorded_conflict_tip() {
  local f
  f=$(conflict_file "$1")
  [[ -f "$f" ]] || return 0
  awk '{print $1; exit}' "$f" 2>/dev/null || true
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

# Snapshot idle edit worktrees onto their wha1/* branches.  Older dsh loops
# (or timed-out agents) never committed there, so their work would be lost.
# Skip worktrees touched in the last minute to avoid a partial-write snapshot.
# Only the allowlisted paths are ever staged.
commit_dirty_worktrees() {
  local wt br p
  for wt in "$RUNTIME"/worktrees/*; do
    [[ -d "$wt" ]] || continue
    [[ -d "$wt/.git" || -f "$wt/.git" ]] || continue
    br=$(git -C "$wt" symbolic-ref --short HEAD 2>/dev/null || true)
    [[ "$br" == wha1/* ]] || continue
    if find "$wt" \( -name target -o -name .git -o -name node_modules \) -prune -o \
      -type f -mmin -1 -print -quit 2>/dev/null | grep -q .; then
      echo "skip busy worktree $wt"
      continue
    fi
    for p in "${SAFE_PATHS[@]}"; do
      [[ -e "$wt/$p" ]] || continue
      git -C "$wt" add -A -- "$p" 2>/dev/null || true
    done
    # Never stage secrets/runtime, even if force-added somehow.
    git -C "$wt" reset -q -- "${NEVER_PATHS[@]}" 2>/dev/null || true
    if ! git -C "$wt" diff --cached --quiet 2>/dev/null; then
      git -C "$wt" -c user.email=whale-bot@local -c user.name=WhaleBot \
        commit -m "wha1: worktree snapshot $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')" \
        || true
    fi
  done
}

# Merge committed wha1/* branches into main before staging/pushing.
#  - skip branches with nothing to merge (ancestor, or same tree as HEAD);
#  - on conflict, abort, record the tip once, and do not retry until the tip
#    changes (a new commit on the branch clears the record on the next cycle).
merge_edit_branches() {
  local br tip f recorded
  while IFS= read -r br; do
    [[ -n "$br" ]] || continue
    f=$(conflict_file "$br")
    tip=$(git rev-parse --verify -q "$br^{commit}" 2>/dev/null || true)
    if [[ -z "$tip" ]]; then
      echo "skip $br (no commit)"
      continue
    fi
    if branch_has_nothing_to_merge "$br"; then
      # Tip moved past a recorded conflict and now merges trivially.
      if [[ -f "$f" ]]; then rm -f "$f" 2>/dev/null || true; fi
      continue
    fi
    recorded=$(recorded_conflict_tip "$br")
    if [[ -n "$recorded" && "$recorded" == "$tip" ]]; then
      echo "skip $br (conflict already recorded for $tip; waiting for new commit)"
      continue
    fi
    echo "merge $br ($tip)"
    if git -c user.email=whale-bot@local -c user.name=WhaleBot \
      merge --no-edit --no-ff "$br"; then
      echo "merged $br"
      [[ -f "$f" ]] && { rm -f "$f" 2>/dev/null || true; }
    else
      git merge --abort 2>/dev/null || true
      if [[ -n "$recorded" ]]; then
        echo "conflict merging $br at $tip again (was $recorded); aborted, re-recorded"
      else
        echo "conflict merging $br at $tip; aborted; will retry only after the branch tip changes"
      fi
      printf '%s %s\n' "$tip" "$(date -Is)" >"$f" 2>/dev/null || true
    fi
  done < <(git for-each-ref --format='%(refname:short)' refs/heads/wha1 2>/dev/null || true)
}

run_cycle() {
  echo "==== $(date -Is) git-sync (${1:-cycle}) ===="
  git fetch origin 2>&1 || true
  commit_dirty_worktrees
  merge_edit_branches

  for p in "${SAFE_PATHS[@]}"; do
    [[ -e "$p" ]] || continue
    git add -A -- "$p" 2>/dev/null || true
  done

  # Never stage secrets/runtime even if force-added somehow.
  git reset -q -- "${NEVER_PATHS[@]}" 2>/dev/null || true

  if git diff --cached --quiet; then
    echo "clean"
  else
    msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
    if git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg"; then
      echo "committed: $msg"
    else
      echo "commit failed; skipping push"
    fi
  fi

  # Always push local commits, even when this cycle had nothing new to stage;
  # otherwise a failed push would be stranded forever.
  ahead=0
  if git rev-parse --verify origin/main >/dev/null 2>&1; then
    ahead=$(git rev-list --count origin/main..HEAD 2>/dev/null || echo 0)
  else
    ahead=1
  fi
  if (( DRY_RUN )); then
    echo "dry-run: skip push (local commits ahead of origin/main: ${ahead:-0})"
    return 0
  fi
  if [[ "${ahead:-0}" -gt 0 ]]; then
    push_with_retry || true
  else
    git pull --ff-only origin main 2>&1 || true
  fi
}

# Deadline is checked before every cycle, including --once.
if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
  echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
  exit 0
fi

if (( ONCE )); then
  rotate_log
  { run_cycle once; } >>"$LOG" 2>&1 || true
  echo "git-sync: --once cycle done (dry_run=$DRY_RUN, log: $LOG)" >&2
  exit 0
fi

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; git-sync exit" >>"$LOG"
    exit 0
  fi
  rotate_log
  { run_cycle loop; } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
