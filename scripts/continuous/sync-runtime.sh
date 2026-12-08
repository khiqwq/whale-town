#!/usr/bin/env bash
# Atomically copy the durable continuous scripts into .runtime/.
#
# The supervisor execs copies under .runtime/ so a broken/partial write can
# never leave a half-written shell script running.  `mv` is atomic; the running
# interpreter keeps the old inode open, so replacing start-all.sh while it runs
# is safe.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
SRC="$ROOT/scripts/continuous"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers" "$RUNTIME/worktrees"

# Keep this list in sync with every file scripts/continuous/*.sh executes.
# A missing REQUIRED file is fatal: starting from stale/missing code is worse
# than refusing to sync.
FILES=(
  supervisor.sh
  start-all.sh
  stop-all.sh
  sync-runtime.sh
  dsh-worker-loop.sh
  git-sync-loop.sh
  rpm-hammer.py
  rpm-consumer.py
  write-status.py
  tailscale-keepalive.sh
  git-env.sh
)
# Optional extras: copied when present, never fatal.
OPTIONAL_FILES=(
  dsh-codeflow.patch.yml
  README.md
)

missing=()
for name in "${FILES[@]}"; do
  if [[ ! -f "$SRC/$name" ]]; then missing+=("$name"); fi
done
if (( ${#missing[@]} > 0 )); then
  echo "[sync-runtime] ERROR: missing required file(s) in $SRC: ${missing[*]}" >&2
  echo "[sync-runtime] refusing to sync; .runtime keeps its previous copies" >&2
  exit 1
fi

copied=0
for name in "${FILES[@]}" "${OPTIONAL_FILES[@]}"; do
  src="$SRC/$name"
  [[ -f "$src" ]] || continue
  dst="$RUNTIME/$name"
  tmp="$dst.tmp.$$"
  cp -f "$src" "$tmp"
  chmod +x "$tmp" 2>/dev/null || true
  mv -f "$tmp" "$dst"
  copied=$((copied + 1))
done

# Neutralize a malformed inherited GIT_CONFIG_* env (no-op for this script,
# but keeps callers that source the result consistent).
if [[ -f "$SRC/git-env.sh" ]]; then
  # shellcheck disable=SC1091
  source "$SRC/git-env.sh"
fi

echo "[sync-runtime] synced $copied files (${#FILES[@]} required) at $(date -Is)"
