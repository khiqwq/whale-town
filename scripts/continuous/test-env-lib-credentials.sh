#!/usr/bin/env bash
# Contract test for _whale_repair_credentials (env-lib.sh): a caller that
# already exports CODEFLOW_API_KEY keeps its own value; the env file only fills
# keys that are absent from the environment.  Uses a throwaway runtime dir with
# a fake key, never .runtime/env.
# Run: bash scripts/continuous/test-env-lib-credentials.sh   (exit 0 = pass)
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
printf 'CODEFLOW_API_KEY=file-value\nCODEFLOW_MODEL=file-model\n' >"$TMP/env"

run_case() {
  # $1 = caller-exported value ("" = not exported); prints KEY|MODEL
  env -u CODEFLOW_API_KEY -u CODEFLOW_MODEL ${1:+CODEFLOW_API_KEY="$1"} \
    bash -c 'source "$1"; _whale_repair_credentials "$2"; printf "%s|%s\n" "$CODEFLOW_API_KEY" "$CODEFLOW_MODEL"' \
    _ "$HERE/env-lib.sh" "$TMP" 2>/dev/null
}

fail=0
check() { # $1 label, $2 want, $3 got
  if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: want '$2' got '$3'"; fail=1; fi
}

check "caller key wins over file"   "caller-key|file-model" "$(run_case caller-key)"
check "file key used when absent"   "file-value|file-model" "$(run_case "")"
exit "$fail"
