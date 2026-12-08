#!/usr/bin/env bash
# Atomically copy the durable continuous scripts into .runtime/.
#
# The live supervisor execs copies under .runtime/ so a broken/partial write can
# never leave a half-written shell script running.  `mv` is atomic; the running
# interpreter keeps the old inode open, so replacing start-all.sh while it runs
# is safe.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
SRC="$ROOT/scripts/continuous"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

FILES=(
  git-env.sh
  sync-runtime.sh
  start-all.sh
  stop-all.sh
  supervisor.sh
  dsh-worker-loop.sh
  git-sync-loop.sh
  rpm-hammer.py
  write-status.py
  tailscale-keepalive.sh
)

for name in "${FILES[@]}"; do
  src="$SRC/$name"
  [[ -f "$src" ]] || continue
  dst="$RUNTIME/$name"
  tmp="$dst.tmp.$$"
  cp -f "$src" "$tmp"
  chmod +x "$tmp" 2>/dev/null || true
  mv -f "$tmp" "$dst"
done

echo "[sync-runtime] synced ${#FILES[@]} files at $(date -Is)"
