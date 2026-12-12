#!/usr/bin/env bash
# Safe environment loader for the WHA-1 continuous run.
#
# The runtime env file (.runtime/env) only defines a subset of the variables
# the orchestration scripts need.  Sourcing it under `set -u` used to abort the
# supervisor / workers as soon as any *other* variable was referenced.  Use:
#
#   # shellcheck disable=SC1091
#   source "$ROOT/scripts/continuous/env-lib.sh"
#   whale_load_env "$ROOT"
#
# whale_load_env():
#   * derives RUNTIME from the root (WHALE_ROOT honoured),
#   * sources "$RUNTIME/env" with nounset/errexit temporarily disabled and
#     parses KEY=VALUE lines as a fallback when it is not valid shell,
#   * never leaves a variable *unset*: every variable the scripts rely on gets
#     a default, and `DSH_TELEMETRY_MODE` et al. are always exported,
#   * exports PATH defaults (/home/box/.cargo/bin, /home/box/.local/bin,
#     PATH_EXTRA) without dropping the inherited PATH,
#   * is idempotent and safe to call when the env file is missing.
#
# POSIX-ish on purpose (only bash builtins); works when sourced by bash.

# The complete set of variables the scripts may reference.  `:=` on an unset
# OR empty variable, so callers never need `${X:-}` for these.
_WHALE_ENV_DEFAULTS='
DSH_TELEMETRY_MODE=DISABLED
DSH_PERMISSION_MODE=danger-full-access
CODEFLOW_UA=Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36
PATH_EXTRA=
DSH_ANALYZE_WORKERS=6
DSH_EDIT_WORKERS=2
# Every run consumes exactly one claimed work item (or idles without spending a
# request), so a loop can keep going without a long backoff in between.
DSH_WORKER_SLEEP_SEC=5
# Longer poll while the hammer is paused (nothing new can be published).
DSH_PAUSED_IDLE_SEC=120
# After a run that settled nothing (no-work / released): a re-claim of the
# same job within seconds would only re-run it.  120s keeps a live queue
# moving while making an empty queue near-free.
DSH_NOOP_BACKOFF_SEC=120
DSH_WORKER_JITTER_SEC=5
DSH_WORKER_MAX_RUNS=50
DSH_RUN_TIMEOUT_SEC=1800
# A `dsh` call that dies before reaching the model (bad flags, missing session)
# is a code/config bug, not a transient error: retry it at most this often.
DSH_QUICK_EXIT_BACKOFF_SEC=300
DSH_STRAY_REAP=1
GIT_SYNC_SEC=180
GIT_SNAPSHOT_MIN_SEC=60
GIT_SNAPSHOT_IDLE_SEC=60
GIT_SYNC_REMOTE=origin
GIT_SYNC_BRANCH=main
RPM_PAUSED=
RPM_HAMMER_CONCURRENCY=32
RPM_TARGET=5000
RPM_MAX_TOKENS=96
RPM_REASONING_EFFORT=none
RPM_INSIGHT_REUSE_SEC=86400
RPM_MAX_WORK_CYCLES=1
RPM_CONSUMER_IDLE_SEC=60
RPM_STATS_PATH=
RPM_INSIGHTS_PATH=
RPM_ADVISORY_DIR=
RPM_PLAYBOOK_PATH=
RPM_FOCUS_PATH=
CODEFLOW_API_KEY=
CODEFLOW_BASE_URL=https://codeflow.sh/v1
CODEFLOW_MODEL=
'

# Parse KEY=VALUE lines without evaluating shell (used when the env file is
# not plain `KEY=VALUE`, e.g. it contains `export` prefixes or comments).
_whale_parse_env_file() {
  local file="$1" line key val
  [[ -r "$file" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in
      ''|'#'*) continue ;;
      export\ *) line="${line#export }" ;;
    esac
    key="${line%%=*}"
    [[ "$key" != "$line" ]] || continue
    [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
    val="${line#*=}"
    val="${val#"${val%%[![:space:]]*}"}"
    case "$val" in
      \"*\") val="${val#\"}"; val="${val%\"}" ;;
      \'*\') val="${val#\'}"; val="${val%\'}" ;;
    esac
    printf -v "$key" '%s' "$val" 2>/dev/null || continue
    export "$key" 2>/dev/null || true
  done <"$file"
  return 0
}

_whale_source_env_file() {
  local file="$1"
  [[ -f "$file" && -r "$file" ]] || return 0
  local had_u=0 had_e=0
  [[ -o nounset ]] && had_u=1
  [[ -o errexit ]] && had_e=1
  set +u +e
  # shellcheck disable=SC1090
  if ! source "$file" >/dev/null 2>&1; then
    _whale_parse_env_file "$file"
  fi
  (( had_e )) && set -e
  (( had_u )) && set -u
  return 0
}

# Clamp an already-set integer variable up to `min` (no-op for empty values, which
# _whale_apply_defaults has just filled in).  Guards against a too-small value
# (e.g. DSH_RUN_TIMEOUT_SEC=5) silently `timeout`-killing every worker run.
_whale_clamp_min() {
  local key="$1" min="$2" val="${!1:-}"
  [[ -n "$val" && "$val" =~ ^[0-9]+$ ]] || return 0
  (( val >= min )) && return 0
  printf -v "$key" '%s' "$min"
  echo "$(date -Is) $key=$val is below the ${min}s minimum; using $min" >&2
}

_whale_apply_defaults() {
  local pair key val
  while IFS= read -r pair; do
    # The defaults block may carry `#` comments; they are not KEY=VALUE lines.
    [[ "$pair" == *=* && "$pair" != \#* ]] || continue
    key="${pair%%=*}"
    val="${pair#*=}"
    if [[ -z "${!key:-}" ]]; then
      # Report (key + reason only, never the value) instead of silently
      # dropping the default.
      printf -v "$key" '%s' "$val" || { echo "env-lib: could not set default $key: printf -v failed" >&2; continue; }
    fi
    export "$key" || echo "env-lib: could not export default $key: export failed" >&2
  done <<<"$_WHALE_ENV_DEFAULTS"
  _whale_clamp_min DSH_RUN_TIMEOUT_SEC 60
}

whale_load_env() {
  local root="${1:-${WHALE_ROOT:-/workspace/whale-town}}"
  root="${root%/}"
  if [[ -z "${root:-}" ]]; then root="/workspace/whale-town"; fi
  WHALE_ROOT="$root"
  RUNTIME="${RUNTIME:-$root/.runtime}"
  export WHALE_ROOT RUNTIME
  # shellcheck disable=SC2034
  local _had_u=0
  [[ -o nounset ]] && _had_u=1

  _whale_source_env_file "$RUNTIME/env"

  _whale_apply_defaults

  # --- reasoning waste guard -----------------------------------------------
  # CodeFlow DeepSeek-V4.1-Flash treats an omitted reasoning_effort (and
  # low/medium/high) as "think first": with a small max_tokens the budget goes
  # to hidden reasoning and the answer is empty (finish_reason=length).  The
  # wire value must therefore always be "none".  A value from .runtime/env or
  # the parent environment is overridden here (one place, every loop sources
  # this file); the dsh overlay scripts/continuous/dsh-codeflow.patch.yml pins
  # the same value for every `dsh` run.
  # Only the exact lowercase "none" is accepted by CodeFlow: "NONE"/"off"/
  # " none"/"" come back as {"error":{"code":"upstream_error"}} (wasted call)
  # and an omitted field makes the model think (wasted tokens).  One rule.
  if [[ "${RPM_REASONING_EFFORT:-}" != "none" ]]; then
    if [[ -n "${RPM_REASONING_EFFORT:-}" && "${RPM_REASONING_EFFORT}" != "none" ]]; then
      echo "env-lib: forcing RPM_REASONING_EFFORT=none (was '${RPM_REASONING_EFFORT}'; any other value wastes the request)" >&2
    fi
    RPM_REASONING_EFFORT=none
  fi
  export RPM_REASONING_EFFORT
  # Cheap pre-call guard: a direct CodeFlow caller may test this before sending.
  whale_reasoning_ok() { [[ "${RPM_REASONING_EFFORT:-none}" == "none" ]]; }

  case "${DSH_TELEMETRY_MODE:-DISABLED}" in
    OFF|off|0|"") DSH_TELEMETRY_MODE=DISABLED ;;
  esac
  export DSH_TELEMETRY_MODE

  local extra="${PATH_EXTRA:-}"
  local path_new="/home/box/.cargo/bin:/home/box/.local/bin"
  if [[ -n "$extra" ]]; then path_new="$path_new:$extra"; fi
  if [[ -n "${PATH:-}" ]]; then path_new="$path_new:$PATH"; fi
  # Deduplicate while preserving order.
  local out="" seg
  local IFS=':'
  for seg in $path_new; do
    [[ -n "$seg" ]] || continue
    case ":$out:" in
      *":$seg:"*) continue ;;
    esac
    if [[ -z "$out" ]]; then out="$seg"; else out="$out:$seg"; fi
  done
  unset IFS
  PATH="$out"
  export PATH
  unset out seg

  # --- credential repair ----------------------------------------------------
  # `.runtime/env` (the operator's local key file) names several keys, and a
  # loop started without it in its environment dies with MISSING_CREDENTIAL on
  # every dsh run / hammer request.  The file is read here (never printed) and
  # only *exports* keys that are absent from the environment; the first
  # non-empty one wins as CODEFLOW_API_KEY, so a caller that exports the key
  # itself always keeps its own value.
  _whale_repair_credentials "$RUNTIME"

  (( _had_u )) && set -u
  return 0
}

# Export credentials from the env file for whichever consumer needs them.
# Usage: _whale_repair_credentials <runtime dir>
_whale_repair_credentials() {
  local rt="$1" line key val first="" valid=0
  local file="$rt/env"
  [[ -r "$file" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in ''|'#'*) continue ;; export\ *) line="${line#export }" ;; esac
    [[ "$line" == *=* ]] || continue
    key="${line%%=*}"
    case "$key" in CODEFLOW_API_KEY|OPENAI_API_KEY|DEEPSEEK_API_KEY|CODEFLOW_BASE_URL|CODEFLOW_MODEL) ;; *) continue ;; esac
    val="${line#*=}"
    val="${val#"${val%%[![:space:]]*}"}"; val="${val%"${val##*[![:space:]]}"}"
    case "$val" in \"*\") val="${val#\"}"; val="${val%\"}" ;; \'*\') val="${val#\'}"; val="${val%\'}" ;; esac
    [[ -n "$val" ]] || continue
    # Control chars / quotes in a value would be mangled by the export below.
    [[ "$val" != *[[:cntrl:]\"]* ]] || { printf 'env-lib: skipping %s: value contains control/quote chars\n' "$key" >&2; continue; }
    if [[ -z "${!key:-}" ]]; then
      printf -v "$key" '%s' "$val" || { printf 'env-lib: skipping %s: printf -v failed\n' "$key" >&2; continue; }
      export "$key" || { printf 'env-lib: skipping %s: export failed\n' "$key" >&2; continue; }
    fi
    valid=$((valid + 1))
    [[ -z "$first" ]] && first="$val"
  done <"$file"
  if [[ -z "${CODEFLOW_API_KEY:-}" && -n "$first" ]]; then
    CODEFLOW_API_KEY="$first"; export CODEFLOW_API_KEY
  fi
  if (( valid == 0 )); then
    printf 'env-lib: no usable credential keys found in %s\n' "$file" >&2
  fi
  _WHALE_CRED_KEYS="$valid"
  if [[ -z "${CODEFLOW_BASE_URL:-}" ]]; then CODEFLOW_BASE_URL="https://codeflow.sh/v1"; export CODEFLOW_BASE_URL; fi
  if [[ -z "${CODEFLOW_MODEL:-}" ]]; then CODEFLOW_MODEL="deepseek-ai/DeepSeek-V4.1-Flash"; export CODEFLOW_MODEL; fi
  return 0
}

# True when a CodeFlow key is available (env, then the env file, never printed).
whale_has_credential() {
  [[ -n "${CODEFLOW_API_KEY:-}" ]] && return 0
  local rt="${RUNTIME:-/workspace/whale-town/.runtime}"
  [[ -r "$rt/env" ]] || { printf 'whale_has_credential: no readable %s/env and CODEFLOW_API_KEY unset\n' "$rt" >&2; return 1; }
  # Load in a subshell so the caller's environment is untouched, then ask the
  # loader itself how many keys it actually accepted (grep alone would accept
  # lines the loader rejects as malformed).
  if ( _whale_repair_credentials "$rt" 2>/dev/null; [[ -n "${CODEFLOW_API_KEY:-}" ]] ); then
    return 0
  fi
  printf 'whale_has_credential: no usable credential key in %s/env\n' "$rt" >&2
  return 1
}

# Convenience: true when the hammer is paused (.runtime/RPM_PAUSED or env).
# An explicit .runtime/RPM_RESUME sentinel wins: the pause value lives in the
# protected .runtime/env, so resuming must be possible without editing it.
whale_rpm_paused() {
  local rt="${RUNTIME:-/workspace/whale-town/.runtime}"
  local why paused
  if [[ -e "$rt/RPM_RESUME" ]]; then
    why="resume-sentinel"; paused=0
  elif [[ -e "$rt/RPM_PAUSED" ]]; then
    why="pause-sentinel"; paused=1
  else
    case "${RPM_PAUSED:-}" in
      1|true|TRUE|yes|YES|on|ON) why="env:RPM_PAUSED=${RPM_PAUSED:-}"; paused=0 ;;
      *) why="default"; paused=1 ;;
    esac
  fi
  if [[ -n "${WHALE_RPM_DEBUG:-}" ]]; then
    printf 'env-lib: rpm_paused rt=%s RPM_RESUME=%s RPM_PAUSED=%s env_RPM_PAUSED=%q -> paused=%s (%s)\n' \
      "$rt" "$([[ -e "$rt/RPM_RESUME" ]] && echo 1 || echo 0)" \
      "$([[ -e "$rt/RPM_PAUSED" ]] && echo 1 || echo 0)" "${RPM_PAUSED:-}" "$paused" "$why" >&2
  fi
  (( paused == 0 ))
}

if [[ "${1:-}" == "--check" ]]; then
  whale_load_env "${2:-${WHALE_ROOT:-/workspace/whale-town}}"
  echo "env-lib: ok root=$WHALE_ROOT runtime=$RUNTIME telemetry=$DSH_TELEMETRY_MODE paused=$(whale_rpm_paused && echo 1 || echo 0) reasoning=$RPM_REASONING_EFFORT"
  exit 0
fi
