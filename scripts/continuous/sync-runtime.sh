#!/usr/bin/env bash
# Atomically copy the durable continuous scripts into .runtime/.
#
# The live supervisor prefers $ROOT/scripts/continuous/ but falls back to the
# .runtime copies, so they must never lag behind: start-all.sh runs this first
# and refuses to start when a required file is missing.  Every copy is
# tmp + mv, which is atomic; a running interpreter keeps the old inode open.
set -euo pipefail

# Worktree guard: run from a checkout under .runtime/worktrees/ and $ROOT
# resolves inside the worktree, so the whole runtime (state, locks, logs, the
# .runtime copies) silently splits from the live one and workers keep running
# stale code.  Refuse before touching anything.
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
case "$HERE" in
  */.runtime/worktrees/*)
    echo "[sync-runtime] ERROR: refusing to sync from a worktree ($HERE)" >&2
    echo "[sync-runtime] a worktree has its own .runtime; syncing here splits state/locks/logs from the live runtime" >&2
    echo "[sync-runtime] run it from the main workspace instead:" >&2
    echo "[sync-runtime]   bash /workspace/whale-town/scripts/continuous/sync-runtime.sh" >&2
    exit 1
    ;;
esac

ROOT="${WHALE_ROOT:-/workspace/whale-town}"
case "$ROOT" in
  */.runtime/worktrees/*)
    echo "[sync-runtime] ERROR: refusing to sync with WHALE_ROOT in a worktree ($ROOT)" >&2
    echo "[sync-runtime] a worktree has its own .runtime; syncing there splits state/locks/logs from the live runtime" >&2
    exit 1
    ;;
esac
RUNTIME="$ROOT/.runtime"
SRC="$ROOT/scripts/continuous"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

# Keep this list in sync with every file the orchestration executes.  A
# missing REQUIRED file is fatal: stale/missing code is worse than refusing.
FILES=(
  env-lib.sh
  git-env.sh
  sync-runtime.sh
  start-all.sh
  stop-all.sh
  supervisor.sh
  dsh-worker-loop.sh
  git-sync-loop.sh
  rpm-hammer.py
  rpm-ctl.sh
  taskboard.py
  rpm-consumer.py
  write-status.py
  whale-guard.md
  tailscale-keepalive.sh
  dsh-web.sh
)
# Optional extras: copied when present, never fatal.
OPTIONAL_FILES=(
  dsh-codeflow.patch.yml
  README.md
  test-rpm-wiring.py
  test-loop-wiring.py
)

missing=()
for name in "${FILES[@]}"; do
  [[ -f "$SRC/$name" ]] || missing+=("$name")
done
if (( ${#missing[@]} > 0 )); then
  echo "[sync-runtime] ERROR: missing required file(s) in $SRC: ${missing[*]}" >&2
  echo "[sync-runtime] refusing to sync; .runtime keeps its previous copies" >&2
  exit 1
fi

# Never leave a half-written copy if this script is interrupted mid-loop.
trap 'rm -f "$RUNTIME"/*.tmp."$$" 2>/dev/null || true' EXIT

copied=0
for name in "${FILES[@]}" "${OPTIONAL_FILES[@]}"; do
  src="$SRC/$name"
  [[ -f "$src" ]] || continue
  dst="$RUNTIME/$name"
  tmp="$dst.tmp.$$"
  cp -f "$src" "$tmp"
  # a+rx, not +x: `+x` keeps the source's read bits, so a git-tracked 0644
  # env-lib.sh/git-env.sh (sourced by every worker) became 0711 in .runtime/
  # and `source` died with "Permission denied" under a non-root user.
  chmod a+rx "$tmp" 2>/dev/null || true
  mv -f "$tmp" "$dst"
  copied=$((copied + 1))
done

echo "[sync-runtime] synced $copied files (${#FILES[@]} required) at $(date -Is)"
# Stable fingerprint of what was deployed (same 8 files, same order, same
# recipe as start-all.sh and supervisor.sh deploy_fingerprint()).  Callers grep
# this to detect a change; keep the "synced N files" line above unchanged.
echo "[sync-runtime] fingerprint=$(cd "$SRC" && sha256sum "${FILES[@]}" | sha256sum | cut -c1-16)"
