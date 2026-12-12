#!/usr/bin/env bash
# Clean stop: supervisor first, then whole worker process trees.
set -euo pipefail
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
if [[ "$(basename "$HERE")" == "continuous" ]]; then
  ROOT="$(dirname "$(dirname "$HERE")")"
else
  ROOT="$(dirname "$HERE")"
fi
ROOT="${WHALE_ROOT:-$ROOT}"
RUNTIME="$ROOT/.runtime"
export WHALE_ROOT="$ROOT"
mkdir -p "$RUNTIME"

# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/env-lib.sh" ]]; then
  source "$ROOT/scripts/continuous/env-lib.sh"
else
  source "$RUNTIME/env-lib.sh"
fi
whale_load_env "$ROOT"

kill_tree() {
  local pid="$1" child
  [[ -n "$pid" && "$pid" =~ ^[0-9]+$ && "$pid" != "1" && "$pid" != "$$" ]] || return 0
  for child in $(pgrep -P "$pid" 2>/dev/null || true); do
    kill_tree "$child"
  done
  kill "$pid" 2>/dev/null || true
}

kill_pidfile() {
  local f="$1" pid
  [[ -f "$f" ]] || return 0
  pid=$(cat "$f" 2>/dev/null || true)
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill_tree "$pid"
    local i
    # Graceful-exit window: exit as soon as the pid is gone, never sleep out
    # the full 2s when the process already died on SIGTERM.
    for i in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.2
    done
    # Only SIGKILL if the loop timed out and the pid is still alive.
    if kill -0 "$pid" 2>/dev/null; then
      kill -9 "$pid" 2>/dev/null || true
    fi
  fi
  rm -f "$f"
}

# stop supervisor first so it cannot respawn workers
kill_pidfile "$RUNTIME/supervisor.pid"
kill_pidfile "$RUNTIME/mingyue.pid"
for f in "$RUNTIME"/workers/*.pid; do
  [[ -f "$f" ]] || continue
  kill_pidfile "$f"
done
# Orphaned dsh children of killed loops (their cmdline carries the task text,
# not dsh-worker-loop.sh, so the pattern kills below miss them).  Only exact
# `dsh --profile whale` children of dead loops are signalled: match dsh
# processes whose parent is gone/re-parented AND whose cwd is under $ROOT.
reap_orphan_dsh() {
  local pid ppid cwd exe argv
  for pid in $(pgrep -f 'dsh --profile whale' 2>/dev/null || true); do
    # Filter on cwd before touching stat: most dsh processes are unrelated.
    # An empty cwd means the process's cwd was deleted (readlink fails): fall
    # back to its exe/argv, which still point into $ROOT.  Interactive dsh has
    # no worker-loop path in its argv, so the literal match below skips it.
    cwd=$(readlink "/proc/$pid/cwd" 2>/dev/null || true)
    if [[ -n "$cwd" ]]; then
      [[ "$cwd" == "$ROOT" || "$cwd" == "$ROOT"/* ]] || continue
    else
      exe=$(readlink "/proc/$pid/exe" 2>/dev/null || true)
      argv=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null || true)
      [[ "$exe" == "$ROOT"/* || "$argv" == *"$ROOT/.runtime/dsh-worker-loop.sh"* \
         || "$argv" == *"$ROOT/scripts/continuous/dsh-worker-loop.sh"* ]] || continue
    fi
    # comm (field 2) may contain spaces/parens, so take ppid from the text after
    # the last ')': there field $2 is the original ppid.
    ppid=$(awk '{sub(/.*\) /, ""); print $2}' "/proc/$pid/stat" 2>/dev/null || true)
    # Never kill a child of a still-live loop (handled by kill_pidfile).
    if [[ -n "$ppid" && "$ppid" != "1" ]] && kill -0 "$ppid" 2>/dev/null; then continue; fi
    # ppid may have been reused by an unrelated process between stat and kill -0.
    # Guard the kill with an flock held by our pid; a respawned dsh worker loop
    # takes the same lock, so while we hold it no new loop can be its child.
    exec 9>"$RUNTIME/stop-all.lock" && flock -w 1 9 || true
    if kill -0 "$pid" 2>/dev/null; then
      kill_tree "$pid"
    fi
    exec 9>&-
    : >"$RUNTIME/stop-all.lock" 2>/dev/null || true
  done
}

reap_orphan_dsh || true

# stray patterns (never touch the interactive dsh agent, only .runtime loops)
pkill -f "$RUNTIME/supervisor.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/supervisor.sh" 2>/dev/null || true
pkill -f "$RUNTIME/dsh-worker-loop.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/dsh-worker-loop.sh" 2>/dev/null || true
pkill -f "$RUNTIME/rpm-hammer.py" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/rpm-hammer.py" 2>/dev/null || true
pkill -f "$RUNTIME/git-sync-loop.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/git-sync-loop.sh" 2>/dev/null || true
pkill -f "$RUNTIME/tailscale-keepalive.sh" 2>/dev/null || true
pkill -f "$ROOT/scripts/continuous/tailscale-keepalive.sh" 2>/dev/null || true
# Catch relative invocations such as `sudo bash .runtime/tailscale-keepalive.sh`
# without matching an unrelated same-named script elsewhere on the host.
pkill -f "\.runtime/tailscale-keepalive\.sh" 2>/dev/null || true
pkill -f "scripts/continuous/tailscale-keepalive\.sh" 2>/dev/null || true
pkill -f 'target/release/mingyue' 2>/dev/null || true

# Publish status.json atomically (tmp + rename): a failed or timed-out write
# must never leave a truncated file that still claims phase=stopped.
if [[ ! -d "$ROOT" ]]; then
  echo "[stop-all] error: ROOT directory not found: $ROOT" >&2
  exit 1
fi
if ! mkdir -p "$RUNTIME" 2>/dev/null; then
  echo "[stop-all] error: cannot create RUNTIME directory: $RUNTIME" >&2
  exit 1
fi
status_tmp="$RUNTIME/.status.json.stop-all.$$"
status_rc=0
WHALE_ROOT="$ROOT" timeout 10 python3 - >"$status_tmp" <<'PY' || status_rc=$?
import json, os, time
print(json.dumps({
    "ok": True,
    "phase": "stopped",
    "health": "stopped",
    "ts": int(time.time()),
    "note": "stop-all",
    "root": os.environ.get("WHALE_ROOT", ""),
}))
PY
if (( status_rc != 0 )); then
  rm -f "$status_tmp"
  echo "[stop-all] error: status.json write failed (rc=$status_rc)" >&2
  exit 1
fi
# The payload is a fixed template we just wrote, so no second python3 (or jq)
# start is needed: match the two literals.  Ordering is covered above by the
# writer's own exit status, so a missing field can only mean a truncated write.
if ! grep -Eq '"phase": *"stopped"' "$status_tmp" 2>/dev/null \
   || ! grep -Eq '"health": *"stopped"' "$status_tmp" 2>/dev/null; then
  rm -f "$status_tmp"
  echo "[stop-all] error: status.json is not phase=stopped/health=stopped" >&2
  exit 1
fi
mv -f "$status_tmp" "$RUNTIME/status.json" || {
  rm -f "$status_tmp"
  echo "[stop-all] error: cannot install status.json" >&2
  exit 1
}
echo "[stop-all] done"
# Structured line for the unified log dir (supervisor.sh rotates *.log): the
# interactive `bash stop-all.sh` output and the supervisor's `|| true` call
# otherwise leave no trace of a completed stop.
mkdir -p "$RUNTIME/logs" 2>/dev/null || true
printf '%s [stop-all] health=stopped root=%s\n' "$(date -Is)" "$ROOT" \
  >>"$RUNTIME/logs/stop-all.log" 2>/dev/null || true
