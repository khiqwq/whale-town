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

<<<<<<< HEAD
=======
# Git helpers that read from explicit object ids, so they work on conflict
# stages even when a malformed GIT_CONFIG_* environment breaks `git show`.
git_show_ref() { git cat-file -p "$1" 2>/dev/null; }

# Pick the side of a conflict for one file and return it on stdout (exit 1 if
# the file should stay unresolved).  `git merge-file --union` keeps every line
# from both sides, which is exactly what we want for our own scripts: both
# versions are partial views of the same tooling, and dropping either loses
# work (this is how we1's rpm-hammer fixes were silently lost before).
resolve_side() {
  local base="$1" ours="$2" theirs="$3" merged theirs_file base_file
  merged=$(mktemp "${TMPDIR:-/tmp}/whale-merge.XXXXXX") || return 1
  theirs_file=$(mktemp "${TMPDIR:-/tmp}/whale-theirs.XXXXXX") || { rm -f "$merged"; return 1; }
  base_file=$(mktemp "${TMPDIR:-/tmp}/whale-base.XXXXXX") || { rm -f "$merged" "$theirs_file"; return 1; }
  if ! git_show_ref "$ours" >"$merged" 2>/dev/null || ! git_show_ref "$theirs" >"$theirs_file" 2>/dev/null; then
    rm -f "$merged" "$theirs_file" "$base_file"
    return 1
  fi
  # A file present on only one side (add/add or delete/modify) is left to a
  # human: silently resurrecting or dropping it is how work got lost before.
  if [[ ! -s "$merged" || ! -s "$theirs_file" ]]; then
    rm -f "$merged" "$theirs_file" "$base_file"
    return 1
  fi
  if ! git_show_ref "$base" >"$base_file" 2>/dev/null; then
    : >"$base_file"
  fi
  if git merge-file --union -q "$merged" "$base_file" "$theirs_file" 2>/dev/null; then
    cat "$merged"
    rm -f "$merged" "$theirs_file" "$base_file"
    return 0
  fi
  rm -f "$merged" "$theirs_file" "$base_file"
  return 1
}

>>>>>>> wha1/we1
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
<<<<<<< HEAD
    # Auto-resolve the scripts/continuous/ tooling conflicts: the worktree's
    # script never ran, so main's version is the live one and wins.  Everything
    # else is aborted untouched for a human/agent to reconcile.
    local ours_ok=1 f
    while IFS= read -r f; do
      [[ -n "$f" ]] || continue
      if [[ "$f" == scripts/continuous/* ]]; then
        git checkout --ours -- "$f" 2>/dev/null && git add -- "$f" 2>/dev/null || ours_ok=0
=======
    # Auto-resolve the scripts/continuous/ tooling conflicts by keeping BOTH
    # sides (union merge).  Earlier this took "ours" (main) unconditionally,
    # which silently threw away the branch's fixes; that is why fixes had to
    # be redone by hand.  Anything else is aborted untouched for a human/agent.
    local ours_ok=1 f merged
    while IFS= read -r f; do
      [[ -n "$f" ]] || continue
      if [[ "$f" == scripts/continuous/* ]]; then
        merged=$(resolve_side ":1:$f" ":2:$f" ":3:$f" "$br" "$f") || { ours_ok=0; continue; }
        if printf '%s\n' "$merged" >"$f" && git add -- "$f" 2>/dev/null; then
          echo "union-merged $f from $br"
        else
          ours_ok=0
        fi
>>>>>>> wha1/we1
      else
        ours_ok=0
      fi
    done < <(git diff --name-only --diff-filter=U 2>/dev/null || true)
    if (( ours_ok == 1 )) && ! git diff --name-only --diff-filter=U | grep -q .; then
      if git -c user.email=whale-bot@local -c user.name=WhaleBot \
        commit --no-edit >/dev/null 2>&1; then
<<<<<<< HEAD
        echo "resolved scripts/continuous conflicts for $br (main wins)"
=======
        echo "resolved scripts/continuous conflicts for $br (union: both sides kept)"
>>>>>>> wha1/we1
        continue
      fi
    fi
    echo "conflict merging $br; aborting"
    git merge --abort 2>/dev/null || true
  done < <(git for-each-ref --format='%(refname:short)' refs/heads/wha1 2>/dev/null || true)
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
    commit_dirty_worktrees
    merge_edit_branches

    for p in "${SAFE_PATHS[@]}"; do
      [[ -e "$p" ]] || continue
      git add -A -- "$p" 2>/dev/null || true
    done

    # Never stage secrets/runtime even if force-added somehow.
    git reset -q -- .runtime mingyue.secrets.json mingyue.json credentials 2>/dev/null || true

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
    if [[ "${ahead:-0}" -gt 0 ]]; then
      push_with_retry || true
    else
      git pull --ff-only origin main 2>&1 || true
    fi
  } >>"$LOG" 2>&1 || true
  sleep "${GIT_SYNC_SEC:-180}"
done
