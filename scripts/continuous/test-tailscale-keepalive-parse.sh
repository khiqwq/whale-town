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
exit "$fail"
