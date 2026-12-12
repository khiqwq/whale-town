#!/usr/bin/env bash
# Unit test for _whale_parse_env_file in env-lib.sh (the fallback parser used
# when "$RUNTIME/env" is not plain `KEY=VALUE` shell).
#
# Cases covered: `export ` prefix, comment lines, blank lines, values that
# contain `=` (only the first `=` splits), quoted values, leading whitespace,
# invalid keys and lines without `=`.  Runs in a temp dir with a throwaway env
# file; never reads .runtime/env.
#
# Run: bash scripts/continuous/test-env-lib.sh   (exit 0 = pass)
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$HERE/env-lib.sh" __no_check__

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
envf="$tmp/env"
cat >"$envf" <<'EOF'
# a comment line
   # an indented comment line

export EXPORTED_PREFIX=with_export
PLAIN=plain
EQ_IN_VALUE=a=b=c
QUOTED_DQ="q=v"
QUOTED_SQ='sq v'
  INDENTED=spaced
INVALID-KEY=skipped
NOEQUALS=also=valid
justtext
EOF

fail=0
expect() { # name expected
  local name="$1" want="$2" got
  got="${!name-<unset>}"
  if [[ "$got" != "$want" ]]; then
    echo "FAIL $name: want [$want] got [$got]" >&2
    fail=1
  fi
}

unset EXPORTED_PREFIX PLAIN EQ_IN_VALUE QUOTED_DQ QUOTED_SQ INDENTED INVALID_KEY NOEQUALS
_whale_parse_env_file "$envf"

expect EXPORTED_PREFIX "with_export"
expect PLAIN "plain"
expect EQ_IN_VALUE "a=b=c"
expect QUOTED_DQ "q=v"
expect QUOTED_SQ "sq v"
expect INDENTED "spaced"
expect NOEQUALS "also=valid"
if [[ -n "${INVALID_KEY-}" ]]; then
  echo "FAIL INVALID_KEY should not be set, got [$INVALID_KEY]" >&2
  fail=1
fi
if declare -p justtext >/dev/null 2>&1; then
  echo "FAIL 'justtext' (no '=') should not define a variable" >&2
  fail=1
fi

# Missing file is a no-op, not an error.
_whale_parse_env_file "$tmp/does-not-exist" || { echo "FAIL missing file returned nonzero" >&2; fail=1; }

if (( fail )); then
  echo "test-env-lib: FAILED" >&2
  exit 1
fi
echo "test-env-lib: ok"
