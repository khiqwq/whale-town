#!/usr/bin/env bash
# Contract test for parse_status (tailscale-keepalive.sh): fixed status_json
# inputs must yield the "online|offline" + BackendState lines the keepalive
# loop reads via `sed -n '1p' / '2p'`.  Uses a throwaway WHALE_ROOT so the
# script's source-time mkdir/trap never touches the real .runtime.
# Run: bash scripts/continuous/test-tailscale-keepalive-parse.sh   (exit 0 = pass)
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# The script's main loop runs at top level, so source only its definition
# prefix (up to the ONCE dispatch) in a subshell and call parse_status there.
SCRIPT="$HERE/tailscale-keepalive.sh"
PREFIX_END=$(( $(grep -n '^if (( ONCE )); then' "$SCRIPT" | head -n1 | cut -d: -f1) - 1 ))
if (( PREFIX_END < 1 )); then echo "FAIL cannot locate ONCE dispatch in $SCRIPT"; exit 1; fi

run_parse() { # $1 = status_json
  WHALE_ROOT="$TMP" bash -c 'source /dev/stdin; TS_JSON="$1"; parse_status' _ "$1" \
    < <(head -n "$PREFIX_END" "$SCRIPT") 2>/dev/null
}

fail=0
check() { # $1 label, $2 want, $3 got
  if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: want '$2' got '$3'"; fail=1; fi
}

check "BackendState=Running -> online" \
  "$(printf 'online\nRunning')" \
  "$(run_parse '{"BackendState":"Running","Self":{"Online":false}}')"
check "BackendState=Stopped + Self.Online -> online" \
  "$(printf 'online\nStopped')" \
  "$(run_parse '{"BackendState":"Stopped","Self":{"Online":true}}')"
check "offline when neither" \
  "$(printf 'offline\nNeedsLogin')" \
  "$(run_parse '{"BackendState":"NeedsLogin"}')"
check "empty output -> no lines" "" "$(run_parse '')"
check "malformed json -> no lines" "" "$(run_parse 'not json{')"

# rotate_log: >2MB log is truncated to its last 1MB and no .tmp.$$ is left.
run_rotate() { # $1 = log path; LOG is re-derived at source time, so pass WHALE_ROOT
  WHALE_ROOT="$1" bash -c 'source /dev/stdin; rotate_log' \
    < <(head -n "$PREFIX_END" "$SCRIPT") 2>/dev/null
}
ROT_ROOT="$TMP/rot"
ROT_LOG="$ROT_ROOT/.runtime/logs/tailscale-keepalive.log"
mkdir -p "$(dirname "$ROT_LOG")"
head -c 3000000 /dev/zero | tr '\0' 'x' >"$ROT_LOG"
run_rotate "$ROT_ROOT"
size=$(stat -c %s "$ROT_LOG" 2>/dev/null || echo 0)
if (( size > 0 && size <= 1048576 )); then echo "ok   rotate >2MB -> <=1MB ($size)"; else echo "FAIL rotate size: $size"; fail=1; fi
if compgen -G "$ROT_LOG.tmp.*" >/dev/null; then echo "FAIL rotate left tmp files"; fail=1; else echo "ok   rotate tmp cleaned"; fi
# small log is left untouched
printf 'keep-me\n' >"$ROT_LOG"
run_rotate "$ROT_ROOT"
check "small log untouched" "keep-me" "$(cat "$ROT_LOG")"
exit "$fail"
