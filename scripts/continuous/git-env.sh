#!/usr/bin/env bash
# Neutralize a malformed inherited Git config environment.
#
# Some harnesses export GIT_CONFIG_COUNT=N but forget one of the matching
# GIT_CONFIG_KEY_n/GIT_CONFIG_VALUE_n variables.  Git then aborts every command
# with: "error: missing config key GIT_CONFIG_KEY_0" / "fatal: unable to parse
# command-line config".  Sourcing this file restores a working git.
#
# Usage:  # shellcheck disable=SC1091
#         source "$(dirname "$0")/git-env.sh"
# Safe to source repeatedly; never touches repository config or credentials.

whale_sanitize_git_env() {
  local var
  # Indexed key/value pairs (only present when GIT_CONFIG_COUNT is set).
  while IFS= read -r var; do
    [[ -n "$var" ]] && unset "$var"
  done < <(compgen -v 2>/dev/null | grep -E '^GIT_CONFIG_(KEY|VALUE)_[0-9]+$' || true)
  unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS 2>/dev/null || true
  # Never prompt for credentials from a background loop.
  export GIT_TERMINAL_PROMPT=0
  # GIT_OPTIONAL_LOCKS is deliberately NOT exported here: this file is sourced
  # by the worker loop's own shell, so a global 0 would also cover foreground
  # `git status`/`git worktree`/commits that benefit from the index lock.
  # Only the read-only status probes pass it per-command (see
  # dsh-worker-loop.sh snapshot baseline / "said applied" check).
}

whale_sanitize_git_env

# Quick self-check used by tests: `bash scripts/continuous/git-env.sh --check`.
if [[ "${1:-}" == "--check" ]]; then
  if git config --get user.name >/dev/null 2>&1 || git status --short >/dev/null 2>&1; then
    echo "git-env: ok"
    exit 0
  fi
  echo "git-env: git still unusable" >&2
  exit 1
fi
