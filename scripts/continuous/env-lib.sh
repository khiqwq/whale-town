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
RPM_HAMMER_CONCURRENCY=220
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

_whale_apply_defaults() {
  local pair key val fails=0
  while IFS= read -r pair; do
    # The defaults block may carry `#` comments; they are not KEY=VALUE lines.
    [[ "$pair" == *=* && "$pair" != \#* ]] || continue
    key="${pair%%=*}"
    val="${pair#*=}"
    if [[ ! "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
      echo "env-lib: ${BASH_SOURCE[0]}:$LINENO: invalid default key '$key' (not an identifier)" >&2
      fails=$((fails + 1))
      continue
    fi
    # A bad key name (not an identifier) makes both builtins fail; report it
    # instead of silently dropping the default, and fail the caller at the end.
    if [[ -z "${!key:-}" ]]; then
      if ! printf -v "$key" '%s' "$val" 2>/dev/null; then
        echo "env-lib: ${BASH_SOURCE[0]}:$LINENO: cannot set default '$key' (printf -v failed)" >&2
        fails=$((fails + 1))
        continue
      fi
    fi
    if ! export "$key" 2>/dev/null; then
      echo "env-lib: ${BASH_SOURCE[0]}:$LINENO: cannot export default '$key'" >&2
      fails=$((fails + 1))
    fi
  done <<<"$_WHALE_ENV_DEFAULTS"
  if (( fails > 0 )); then
    echo "env-lib: ${BASH_SOURCE[0]}:$LINENO: ${fails} default(s) not applied" >&2
    return 1
  fi
  return 0
}

whale_load_env() {
  local root="${1:-${WHALE_ROOT:-/workspace/whale-town}}"
  root="${root%/}"
  if [[ -z "${root:-}" ]]; then root="/workspace/whale-town"; fi
  WHALE_ROOT="$root"
  RUNTIME="${RUNTIME:-$root/.runtime}"
  export WHALE_ROOT RUNTIME
  # shellcheck disable=SC2034
  local _had_u=0 _had_e=0
  [[ -o nounset ]] && _had_u=1
  [[ -o errexit ]] && _had_e=1

  # Serialise concurrent loaders against a writer that replaces "$RUNTIME/env"
  # mid-read.  The lock MUST be taken in this shell (fd 9): a `flock ... source`
  # subshell would only export the variables into that subshell.  Bounded wait;
  # a missing flock or a timed-out lock just proceeds unlocked.
  local _locked=0
  if command -v flock >/dev/null 2>&1 && mkdir -p "$RUNTIME" 2>/dev/null &&
    : >>"$RUNTIME/env.lock" 2>/dev/null; then
    exec 9>>"$RUNTIME/env.lock"
    if flock -w 2 9; then _locked=1; fi
  fi
  # Load in-process (a subshell would lose the variables; `flock ... source`
  # subshells never work), but shield the lock release and the rest of the
  # caller from whatever mode bits "$RUNTIME/env" leaves behind: the file may
  # legitimately carry `set +e`/`set +u`, and `set +e` would make the release
  # below fail and a `set -e` caller skip everything after whale_load_env.
  _whale_source_env_file "$RUNTIME/env"
  # A failed default is reported (and counted) but never aborts the caller.
  _whale_apply_defaults || true
  if (( _had_u )); then set -u; else set +u; fi
  if (( _had_e )); then set -e; else set +e; fi
  if (( _locked )); then flock -u 9; fi
  exec 9>&- 2>/dev/null || true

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
  # One log line per load (debug level unless the value had to be forced), and
  # a force counter for status/metrics: RPM_REASONING_FORCED=<n>.
  # Cheap pre-call guard: a direct CodeFlow caller may test this before sending.
  whale_reasoning_ok() { [[ "${RPM_REASONING_EFFORT:-none}" == "none" ]]; }
  _whale_reasoning_forced=${_whale_reasoning_forced:-0}
  if [[ "${RPM_REASONING_EFFORT:-}" != "none" ]]; then
    if [[ -n "${RPM_REASONING_EFFORT:-}" && "${RPM_REASONING_EFFORT}" != "none" ]]; then
      echo "env-lib: forcing RPM_REASONING_EFFORT=none (was '${RPM_REASONING_EFFORT}'; any other value wastes the request)" >&2
      _whale_reasoning_forced=$(( _whale_reasoning_forced + 1 ))
    fi
    RPM_REASONING_EFFORT=none
  fi
  export RPM_REASONING_EFFORT _whale_reasoning_forced
  echo "env-lib: reasoning effort=${RPM_REASONING_EFFORT} ok=$(whale_reasoning_ok && echo 1 || echo 0) forced=${_whale_reasoning_forced}" >&2

  case "${DSH_TELEMETRY_MODE:-DISABLED}" in
    OFF|off|0|"") DSH_TELEMETRY_MODE=DISABLED ;;
  esac
  export DSH_TELEMETRY_MODE

  local extra="${PATH_EXTRA:-}"
  local path_new="/home/box/.cargo/bin:/home/box/.local/bin"
  if [[ -n "$extra" ]]; then path_new="$path_new:$extra"; fi
  if [[ -n "${PATH:-}" ]]; then path_new="$path_new:$PATH"; fi
  # Deduplicate while preserving order.
  local out="" seg seen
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
  local rt="$1" line key val first=""
  local file="$rt/env"
  [[ -r "$file" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in ''|'#'*) continue ;; export\ *) line="${line#export }" ;; esac
    key="${line%%=*}"
    case "$key" in CODEFLOW_API_KEY|OPENAI_API_KEY|DEEPSEEK_API_KEY|CODEFLOW_BASE_URL|CODEFLOW_MODEL) ;; *) continue ;; esac
    val="${line#*=}"
    val="${val#"${val%%[![:space:]]*}"}"; val="${val%"${val##*[![:space:]]}"}"
    case "$val" in \"*\") val="${val#\"}"; val="${val%\"}" ;; \'*\') val="${val#\'}"; val="${val%\'}" ;; esac
    [[ -n "$val" ]] || continue
    if [[ -z "${!key:-}" ]]; then printf -v "$key" '%s' "$val"; export "$key"; fi
    # Only API-key keys may seed CODEFLOW_API_KEY below: a BASE_URL/MODEL line
    # that happens to come first must never become the key.
    case "$key" in *_API_KEY) [[ -z "$first" ]] && first="$val" ;; esac
  done <"$file"
  if [[ -z "${CODEFLOW_API_KEY:-}" && -n "$first" ]]; then
    CODEFLOW_API_KEY="$first"; export CODEFLOW_API_KEY
  fi
  if [[ -z "${CODEFLOW_BASE_URL:-}" ]]; then CODEFLOW_BASE_URL="https://codeflow.sh/v1"; export CODEFLOW_BASE_URL; fi
  if [[ -z "${CODEFLOW_MODEL:-}" ]]; then CODEFLOW_MODEL="deepseek-ai/DeepSeek-V4.1-Flash"; export CODEFLOW_MODEL; fi
  return 0
}

# True when a CodeFlow key is available (env, then the env file, never printed).
whale_has_credential() {
  [[ -n "${CODEFLOW_API_KEY:-}" ]] && return 0
  local rt="${RUNTIME:-/workspace/whale-town/.runtime}"
  [[ -r "$rt/env" ]] || return 1
  grep -qE '^(export )?(CODEFLOW|OPENAI|DEEPSEEK)_API_KEY=[^[:space:]]' "$rt/env" 2>/dev/null
}

# Convenience: true when the hammer is paused (.runtime/RPM_PAUSED or env).
# An explicit .runtime/RPM_RESUME sentinel wins: the pause value lives in the
# protected .runtime/env, so resuming must be possible without editing it.
whale_rpm_paused() {
  local rt="${RUNTIME:-/workspace/whale-town/.runtime}"
  [[ -e "$rt/RPM_RESUME" ]] && return 1
  [[ -e "$rt/RPM_PAUSED" ]] && return 0
  case "${RPM_PAUSED:-}" in
    1|true|TRUE|yes|YES|on|ON) return 0 ;;
  esac
  return 1
}

if [[ "${1:-}" == "--check" ]]; then
  whale_load_env "${2:-${WHALE_ROOT:-/workspace/whale-town}}"
  echo "env-lib: ok root=$WHALE_ROOT runtime=$RUNTIME telemetry=$DSH_TELEMETRY_MODE paused=$(whale_rpm_paused && echo 1 || echo 0) reasoning=$RPM_REASONING_EFFORT"
  exit 0
fi
