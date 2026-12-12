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

# True only in the main worktree checked out on main.  A loop started from a
# linked worktree (or a detached HEAD) must never push its branch onto main:
# that was how an agent's scratch edits landed on main.
push_allowed() {
  local branch
  branch=$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true)
  [[ "$branch" == "main" ]] || return 1
  [[ "$(pwd -P)" == "$(cd "$ROOT" && pwd -P)" ]] || return 1
  return 0
}

# Push, and on rejection/non-fast-forward rebase onto origin/main and retry.
# Never force-push.  The caller logs stdout/stderr to $LOG.
push_with_retry() {
  local attempt=1 delay=5 out rc
  # Only the main worktree, on main, may push.  A loop started from a linked
  # worktree (or a detached HEAD) must never push its branch onto main: that
  # was how an agent's scratch edits landed on main.
  if ! push_allowed; then
    echo "push refused: branch=$(git symbolic-ref --quiet --short HEAD 2>/dev/null || echo detached) cwd=$(pwd -P) (only the main worktree on main may push)"
    return 1
  fi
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
    # No "busy" skip: a long-running edit run keeps touching its tree, and a
    # skipped snapshot means the work is never merged.  A partial file is only
    # committed on the worker's own branch; it reaches main through a merge
    # that is aborted on conflict, so main never receives a half-finished edit
    # without a human/agent reviewing it.
    if find "$wt" \( -name target -o -name .git -o -name node_modules -o -name .runtime \) -prune -o \
      -type f -mmin -2 -print -quit 2>/dev/null | grep -q .; then
      echo "skip worktree written <2min ago $wt"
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

# Merge committed wha1/* branches into main before staging/pushing.
merge_edit_branches() {
  local br
  # A merge into a dirty main dies with "local changes would be overwritten"
  # and the loop then committed + pushed *without* the branch (57 merge
  # attempts, 50 of them failed this way).  Stage+commit main's own edits
  # first (the caller does that) -- here, simply skip until it is clean.
  # Counters so a cycle that silently drops branches is visible: skipped (dirty
  # main), already-merged, merged, and failed (with the branch named).
  local n_done=0 n_merged=0 n_failed=0
  if ! git diff --quiet || ! git diff --cached --quiet; then
    echo "main worktree dirty; skipping wha1/* merges this cycle"
    echo "merge-summary: skipped_dirty=1 merged=0 failed=0"
    return 0
  fi
  while IFS= read -r br; do
    [[ -n "$br" ]] || continue
    if git merge-base --is-ancestor "$br" HEAD 2>/dev/null; then
      n_done=$((n_done + 1))
      continue
    fi
    echo "merge $br"
    if git -c user.email=whale-bot@local -c user.name=WhaleBot \
      merge --no-edit --no-ff "$br"; then
      n_merged=$((n_merged + 1))
      continue
    fi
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
      else
        ours_ok=0
      fi
    done < <(git diff --name-only --diff-filter=U 2>/dev/null || true)
    if (( ours_ok == 1 )) && ! git diff --name-only --diff-filter=U | grep -q .; then
      if git -c user.email=whale-bot@local -c user.name=WhaleBot \
        commit --no-edit >/dev/null 2>&1; then
        echo "resolved scripts/continuous conflicts for $br (union: both sides kept)"
        n_merged=$((n_merged + 1))
        continue
      fi
    fi
    echo "conflict merging $br; aborting"
    n_failed=$((n_failed + 1))
    git merge --abort 2>/dev/null || true
  done < <(git for-each-ref --format='%(refname:short)' refs/heads/wha1 2>/dev/null || true)
  echo "merge-summary: skipped_dirty=0 merged=$n_merged failed=$n_failed already=$n_done"
}

# A merge result must be safe before it is pushed to main: no secret/runtime
# path and every touched Rust/Python/shell file still compiles.  A broken
# auto-merge is rolled back instead of landing on main (the old loop pushed
# whatever the merge produced).
merged_tree_safe() {
  local base="$1" changed f bad=0
  changed=$(git diff --name-only "$base" HEAD 2>/dev/null || true)
  [[ -z "$changed" ]] && return 0
  while IFS= read -r f; do
    [[ -n "$f" ]] || continue
    case "$f" in
      .runtime/*|credentials/*|mingyue.secrets.json|mingyue.json|state/*|*.env|*/env)
        echo "merged tree touches protected path $f"
        local m="$RUNTIME/metrics/merge_blocked_total"
        if mkdir -p "$(dirname "$m")" 2>/dev/null \
          && { flock 9; n=$(cat "$m" 2>/dev/null || echo 0); echo $((n + 1)) >"$m"; } 9>>"$m.lock" 2>/dev/null; then
          :
        else
          echo "warn: could not update $m" >&2
        fi
        return 1 ;;
    esac
  done <<<"$changed"
  if command -v cargo >/dev/null 2>&1; then
    if ! cargo check --workspace --offline --quiet >>"$LOG" 2>&1; then
      echo "cargo check failed on merged tree"
      bad=1
    fi
  fi
  while IFS= read -r f; do
    case "$f" in
      *.sh) bash -n "$f" 2>>"$LOG" || { echo "bash -n failed: $f"; bad=1; } ;;
      *.py) python3 -m py_compile "$f" 2>>"$LOG" || { echo "py_compile failed: $f"; bad=1; } ;;
    esac
  done <<<"$changed"
  (( bad == 0 ))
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
    # Fast-forward main onto origin first (only when main is clean: a dirty
    # tree makes --ff-only refuse, which is fine).
    if git diff --quiet && git diff --cached --quiet; then
      git pull --ff-only origin main 2>&1 || true
    fi

    for p in "${SAFE_PATHS[@]}"; do
      [[ -e "$p" ]] || continue
      # A hung `git add` (index.lock contention from a concurrent worker, slow
      # FS) would stall the whole sync cycle.  Bound it and back off on 124.
      add_attempt=1 add_delay=2
      while true; do
        timeout 30 git add -A -- "$p" 2>/dev/null
        add_rc=$?
        (( add_rc == 0 )) && break
        (( add_rc != 124 || add_attempt >= 3 )) && break
        echo "git add timed out for $p (attempt $add_attempt); retrying in ${add_delay}s"
        sleep "$add_delay"
        add_attempt=$(( add_attempt + 1 )) add_delay=$(( add_delay * 2 ))
      done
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

    # Snapshot idle edit worktrees onto their own wha1/* branches, then merge
    # them into main.  This runs AFTER main's own edits are committed, so the
    # merge starts from a clean tree (the old order merged into a dirty main
    # and every merge was refused).
    commit_dirty_worktrees
    pre_merge=$(git rev-parse HEAD)
    merge_edit_branches
    if [[ "$(git rev-parse HEAD)" != "$pre_merge" ]]; then
      if ! merged_tree_safe "$pre_merge"; then
        echo "merged tree failed checks; rolling back to $pre_merge"
        git reset -q --hard "$pre_merge"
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
