#!/usr/bin/env bash
# Durable, single-instance git sync loop.
set -euo pipefail

# Temporary hold: this loop auto-commits AND `git push origin HEAD:main`s every
# cycle, which violates the "no push / edits only on your own branch" rule for
# the current read-only analysis run.  Set GIT_SYNC_HOLD=0 (or delete this
# block) to restore normal behaviour.  Placed before any git invocation.
if [[ "${GIT_SYNC_HOLD:-1}" != "0" ]]; then
  echo "$(date -Is) git-sync HOLD active (GIT_SYNC_HOLD=${GIT_SYNC_HOLD:-1}); no commit/push" >&2
  while [[ -e "${WHALE_ROOT:-/workspace/whale-town}/.runtime/GIT_SYNC_HOLD" ]]; do sleep 30; done
  exit 0
fi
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

# Snapshot idle edit worktrees onto their wha1/* branches.  Older dsh loops
# (or timed-out agents) never committed there, so their work would be lost.
# Skip worktrees touched in the last minute to avoid a partial-write snapshot.
commit_dirty_worktrees() {
  local wt br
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
    git -C "$wt" add -A scripts crates docs platforms magpie-agent-mingyue mingyue 2>/dev/null || true
    git -C "$wt" reset -q -- .runtime mingyue.secrets.json mingyue.json credentials state 2>/dev/null || true
    if ! git -C "$wt" diff --cached --quiet 2>/dev/null; then
      git -C "$wt" -c user.email=whale-bot@local -c user.name=WhaleBot \
        commit -m "wha1: worktree snapshot $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')" \
        || true
    fi
  done
}

# Merge committed wha1/* branches into main before staging/pushing.
merge_edit_branches() {
  local br
  while IFS= read -r br; do
    [[ -n "$br" ]] || continue
    git merge-base --is-ancestor "$br" HEAD 2>/dev/null && continue
    echo "merge $br"
    if git -c user.email=whale-bot@local -c user.name=WhaleBot \
      merge --no-edit --no-ff "$br"; then
      continue
    fi
    # Auto-resolve the scripts/continuous/ tooling conflicts: the worktree's
    # script never ran, so main's version is the live one and wins.  Everything
    # else is aborted untouched for a human/agent to reconcile.
    local ours_ok=1 f
    while IFS= read -r f; do
      [[ -n "$f" ]] || continue
      if [[ "$f" == scripts/continuous/* ]]; then
        git checkout --ours -- "$f" 2>/dev/null && git add -- "$f" 2>/dev/null || ours_ok=0
      else
        ours_ok=0
      fi
    done < <(git diff --name-only --diff-filter=U 2>/dev/null || true)
    if (( ours_ok == 1 )) && ! git diff --name-only --diff-filter=U | grep -q .; then
      if git -c user.email=whale-bot@local -c user.name=WhaleBot \
        commit --no-edit >/dev/null 2>&1; then
        echo "resolved scripts/continuous conflicts for $br (main wins)"
        continue
      fi
    fi
    echo "conflict merging $br; aborting"
    git merge --abort 2>/dev/null || true
  done < <(git for-each-ref --format='%(refname:short)' refs/heads/wha1 2>/dev/null || true)
}

# A process that cannot read stdin is suspended by the kernel (SIGTTIN) the
# moment it reads from it -- `sleep` is exec'd here, so this is about the shell
# builtins and git only.  Workers and tools that inherit the loop's fds must
# never block on the terminal this loop was started from.
exec 0</dev/null

# Write the whole cycle's status to $LOG directly.  The cycle used to run in a
# `{ ...; } >>"$LOG"` group; a file written as the group's last element is not
# flushed by the time the *next* cycle appends, so its line landed AFTER the
# next "==== git-sync ====" header (misleading ordering).
logline() { printf '%s\n' "$*" >>"$LOG"; }

# Stage scripts/continuous from a snapshot taken while no file changed: the
# dsh workers edit this tree concurrently, so `git add -A` a moment before a
# worker saved left the blob *one revision stale* (observed: "clean" right
# after a save, and a commit carrying an old copy of the exact file another
# agent had just fixed).  Retry until the tree is quiet across a sample; after
# the last try use the snapshot as-is so a continuously busy tree converges.
git_quiet_add() {
  local tree="scripts/continuous" sample="" same attempt=0
  for attempt in 1 2 3 4 5 6; do
    sample=$(git ls-files -s -- "$tree" 2>/dev/null; find "$tree" -type f \
      -printf '%T@ %p\n' 2>/dev/null | sort)
    git add -A -- "$tree" 2>/dev/null || true
    same=$(git ls-files -s -- "$tree" 2>/dev/null; find "$tree" -type f \
      -printf '%T@ %p\n' 2>/dev/null | sort)
    [[ "$same" == "$sample" ]] && break
    sleep 0.5
  done
  (( attempt > 1 )) && logline "scripts/continuous was being written; staged a consistent snapshot (attempt $attempt)"
  return 0
}

while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    logline "$(date -Is) deadline; git-sync exit"
    exit 0
  fi
  rotate_log
  {
    logline "==== $(date -Is) git-sync ===="
    git fetch origin 2>&1 || true
    commit_dirty_worktrees
    merge_edit_branches

    git_quiet_add
    # Other paths stay a plain add -A: SAFE_PATHS also lists mingyue/ and
    # platforms/, which a top-level `scripts/` add would pull in.
    for p in "${SAFE_PATHS[@]}"; do
      [[ "$p" == "scripts" ]] && continue
      [[ -e "$p" ]] || continue
      git add -A -- "$p" 2>/dev/null || true
    done

    # Never stage secrets/runtime even if force-added somehow.
    git reset -q -- .runtime mingyue.secrets.json mingyue.json credentials 2>/dev/null || true

    if git diff --cached --quiet; then
      logline "clean"
    else
      msg="wha1: auto-iterate $(TZ=Asia/Tokyo date '+%Y-%m-%d %H:%M %Z')"
      if git -c user.email=whale-bot@local -c user.name=WhaleBot commit -m "$msg"; then
        logline "committed: $msg"
      else
        logline "commit failed; skipping push"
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
    if [[ "${ahead:-0}" -gt 0 ]]; then
      push_with_retry || true
    else
      git pull --ff-only origin main 2>&1 || true
    fi
  } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
