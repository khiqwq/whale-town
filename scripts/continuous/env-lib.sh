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

# The complete set of variables the scripts may reference.
# DSH_WORKER_MAX_RUNS=2, not 3: after a committed claim the next run has no new
# work (rpm-consumer.py is_workable), so a 3rd run only re-checked the same task.  `:=` on an unset
# OR empty variable, so callers never need `${X:-}` for these.
_WHALE_ENV_DEFAULTS='
DSH_TELEMETRY_MODE=DISABLED
DSH_PERMISSION_MODE=danger-full-access
CODEFLOW_UA=Mozilla/5.0 (compatible; whale-supervisor/1.0)
PATH_EXTRA=
DSH_ANALYZE_WORKERS=6
DSH_EDIT_WORKERS=2
DSH_WORKER_SLEEP_SEC=60
DSH_WORKER_MAX_RUNS=2
DSH_RUN_TIMEOUT_SEC=1800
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
  local pair key val
  while IFS= read -r pair; do
    [[ -n "$pair" ]] || continue
    key="${pair%%=*}"
    val="${pair#*=}"
    if [[ -z "${!key:-}" ]]; then
      printf -v "$key" '%s' "$val" 2>/dev/null || continue
    fi
    export "$key" 2>/dev/null || true
  done <<<"$_WHALE_ENV_DEFAULTS"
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

  (( _had_u )) && set -u
  return 0
}

# Convenience: true when the hammer is paused.
# The sentinel FILE is the source of truth.  The env var may only *pause*: the
# `_WHALE_ENV_DEFAULTS`/`_whale_source_env_file` path never overwrites an
# inherited non-empty RPM_PAUSED, so a launcher started once as
# `RPM_PAUSED=1 ./start-all.sh` kept RPM_PAUSED=1 in its own environment and
# re-created `.runtime/RPM_PAUSED` on every supervisor restart after
# `rpm-ctl.sh resume` deleted it -- the hammer could never be resumed.
# An empty value ("", "0", "false") therefore means "not paused".
whale_rpm_paused() {
  local rt="${RUNTIME:-/workspace/whale-town/.runtime}"
  [[ -e "$rt/RPM_PAUSED" ]] && return 0
  case "${RPM_PAUSED:-}" in
    1|true|TRUE|yes|YES|on|ON) return 0 ;;
  esac
  return 1
}

if [[ "${1:-}" == "--check" ]]; then
  whale_load_env "${2:-${WHALE_ROOT:-/workspace/whale-town}}"
  echo "env-lib: ok root=$WHALE_ROOT runtime=$RUNTIME telemetry=$DSH_TELEMETRY_MODE paused=$(whale_rpm_paused && echo 1 || echo 0)"
  exit 0
fi
