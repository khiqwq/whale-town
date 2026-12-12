#!/usr/bin/env bash
# Contract test for reap_orphan_dsh (stop-all.sh): a fake `dsh --profile whale`
# process whose cwd is under $ROOT is killed when its parent is gone
# (re-parented to 1) and skipped while its parent is still alive.
# Sandbox: throwaway WHALE_ROOT with a stub env-lib.sh, so sourcing stop-all.sh
# cannot load the real .runtime/env.  The prefix is cut at the top-level
# `reap_orphan_dsh || true` call, so nothing below it (pkill, status.json) runs.
# Run: bash scripts/continuous/test-stop-all-reap.sh   (exit 0 = pass)
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
PIDS=()
cleanup() {
  local p
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  rm -rf "$TMP"
}
trap cleanup EXIT

command -v pgrep >/dev/null 2>&1 || { echo "SKIP pgrep not available"; exit 0; }
[[ -d /proc/self/cwd ]] || { echo "SKIP /proc not available"; exit 0; }

ROOT="$TMP/root"
mkdir -p "$ROOT/.runtime" "$ROOT/scripts/continuous" "$ROOT/bin"
# Stub loader: the real one reads $ROOT/.runtime/env, which we must not touch.
printf 'whale_load_env() { :; }\n' >"$ROOT/scripts/continuous/env-lib.sh"
# exec -a keeps argv[0] at `dsh --profile whale`, so pgrep -f matches the same
# way it matches the real `dsh --profile whale` worker processes.
cat >"$ROOT/bin/dsh" <<'EOF'
#!/usr/bin/env bash
exec -a "dsh --profile whale" sleep 60
EOF
chmod +x "$ROOT/bin/dsh"

SCRIPT="$HERE/stop-all.sh"
PREFIX_END=$(( $(grep -n '^reap_orphan_dsh || true$' "$SCRIPT" | head -n1 | cut -d: -f1) - 1 ))
if (( PREFIX_END < 1 )); then echo "FAIL cannot locate reap_orphan_dsh call in $SCRIPT"; exit 1; fi

spawn_fake() { # $1 = label -> prints pid of a fake dsh running with cwd=$ROOT
  ( cd "$ROOT" && exec "$ROOT/bin/dsh" ) &
  local pid=$!
  PIDS+=("$pid")
  printf '%s' "$pid"
}

wait_gone() { # $1 pid, $2 tries -> 0 once the pid no longer exists
  local i
  for ((i = 0; i < ${2:-25}; i++)); do
    kill -0 "$1" 2>/dev/null || return 0
    sleep 0.1
  done
  return 1
}

fail=0
check() { # $1 label, $2 want, $3 got
  if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: want '$2' got '$3'"; fail=1; fi
}

run_reap() {
  WHALE_ROOT="$ROOT" bash -c 'source /dev/stdin; reap_orphan_dsh' _ \
    < <(head -n "$PREFIX_END" "$SCRIPT") 2>/dev/null
}

# --- case 1: parent alive -> skipped --------------------------------------
alive=$(spawn_fake alive)
sleep 0.3
run_reap
sleep 0.3
if kill -0 "$alive" 2>/dev/null; then r=alive; else r=dead; fi
check "live parent -> process kept" alive "$r"

# --- case 2: parent gone -> reaped by kill_tree ---------------------------
# Spawn from a short-lived subshell, then let it exit so the child is
# re-parented to init (ppid 1), the "dead loop" state stop-all must clean up.
( cd "$ROOT" && exec "$ROOT/bin/dsh" ) &
orphan=$!
PIDS+=("$orphan")
wait "$orphan" 2>/dev/null || true
sleep 0.3
ppid=$(awk '{sub(/.*\) /, ""); print $2}' "/proc/$orphan/stat" 2>/dev/null || true)
check "orphan re-parented to 1 (ppid=$ppid)" "1" "$ppid"
run_reap
if wait_gone "$orphan" 25; then r=dead; else r=alive; fi
check "dead parent -> process reaped" dead "$r"

# The live-parent fake must survive the reap that killed the orphan.
if kill -0 "$alive" 2>/dev/null; then r=alive; else r=dead; fi
check "live-parent process survives second reap" alive "$r"

exit "$fail"
