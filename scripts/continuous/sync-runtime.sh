#!/usr/bin/env bash
# Atomically copy the durable continuous scripts into .runtime/.
#
# The live supervisor prefers $ROOT/scripts/continuous/ but falls back to the
# .runtime copies, so they must never lag behind: start-all.sh runs this first
# and refuses to start when a required file is missing.  Every copy is
# tmp + mv, which is atomic; a running interpreter keeps the old inode open.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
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
