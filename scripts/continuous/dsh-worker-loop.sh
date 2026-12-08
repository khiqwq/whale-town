#!/usr/bin/env bash
# One durable dsh headless iteration loop (analyze or edit).
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
# shellcheck disable=SC1091
set -a; source "$RUNTIME/env"; set +a
export PATH="/home/box/.cargo/bin:/home/box/.local/bin:${PATH:-}"
export DSH_PERMISSION_MODE=danger-full-access
export DSH_TELEMETRY_MODE="${DSH_TELEMETRY_MODE:-OFF}"

# A malformed inherited GIT_CONFIG_* environment (COUNT without KEY_n) breaks
# every worktree git command.  Strip it before touching git.
unset GIT_CONFIG_COUNT 2>/dev/null || true
for i in $(seq 0 31); do
  unset "GIT_CONFIG_KEY_$i" "GIT_CONFIG_VALUE_$i" 2>/dev/null || true
done
export GIT_TERMINAL_PROMPT=0
export GIT_EDITOR=true

WID="${1:?worker id}"
MODE="${2:-analyze}" # analyze | edit
LOG="$RUNTIME/logs/dsh-worker-${WID}.log"
WT="$RUNTIME/worktrees/w${WID}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/worktrees"

SLEEP_SEC="${DSH_WORKER_SLEEP_SEC:-8}"
[[ "$SLEEP_SEC" =~ ^[0-9]+$ ]] || SLEEP_SEC=8
RUN_TIMEOUT="${DSH_RUN_TIMEOUT_SEC:-900}"
[[ "$RUN_TIMEOUT" =~ ^[0-9]+$ ]] || RUN_TIMEOUT=900
BACKOFF_BASE=30

# Optional CodeFlow no-thinking overlay; it removes empty/length responses.
DSH_PATCH="$ROOT/scripts/continuous/dsh-codeflow.patch.yml"
PATCH_ARGS=()
[[ -f "$DSH_PATCH" ]] && PATCH_ARGS=(--patch "$DSH_PATCH")

cd "$ROOT"
if [[ "$MODE" == "edit" ]]; then
  if [[ ! -d "$WT/.git" && ! -f "$WT/.git" ]]; then
    git worktree remove --force "$WT" 2>/dev/null || true
    git worktree add -f "$WT" -b "wha1/w${WID}" HEAD >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" "wha1/w${WID}" >>"$LOG" 2>&1 || \
      git worktree add -f "$WT" HEAD >>"$LOG" 2>&1 || true
  fi
  WORKDIR="$WT"
  if [[ ! -d "$WORKDIR" ]]; then WORKDIR="$ROOT"; fi
else
  WORKDIR="$ROOT"
fi

TASK_ANALYZE="Lead optimizer for whale-town at $WORKDIR. Focus: eliminate wasted ping/discarded RPM responses, kill reasoning_effort waste (prefer none so finish_reason=stop), tighten continuous workflows (supervisor/dsh/git/tailscale). Use subagent/subagent_fork/agent-team/workflow freely (unlimited). Do NOT touch secrets/credentials/.runtime/env/mingyue.secrets.json. Prefer durable edits under scripts/continuous and crates. Summarize <=15 lines."
TASK_EDIT="Implement one high-value whale-town improvement at $WORKDIR aimed at ping waste, reasoning waste, or workflow reliability. Spawn subagents freely (unlimited depth/concurrency). Never touch secrets/credentials/.runtime/env/mingyue.secrets.json. External git-sync commits — just edit. End with short summary."

rotate_log() {
  local size
  size=$(stat -c %s "$LOG" 2>/dev/null || true)
  [[ "$size" =~ ^[0-9]+$ ]] || size=0
  if (( size > 10 * 1024 * 1024 )); then
    if tail -c 2097152 "$LOG" >"$LOG.tmp.$$" 2>/dev/null; then
      mv -f "$LOG.tmp.$$" "$LOG"
    else
      rm -f "$LOG.tmp.$$" 2>/dev/null || true
    fi
  fi
}

# Up to two CodeFlow insight snippets, newline-free, max 160 chars each.
read_insights() {
  [[ -f "$RUNTIME/rpm-insights.json" ]] || return 0
  python3 - "$RUNTIME/rpm-insights.json" <<'PY' 2>/dev/null || true
import json, sys
try:
    with open(sys.argv[1], encoding='utf-8') as f:
        data = json.load(f)
except Exception:
    raise SystemExit(0)
items = data.get('top') if isinstance(data, dict) else data
if not isinstance(items, list):
    raise SystemExit(0)
out = []
for item in items:
    text = item.get('text') if isinstance(item, dict) else item
    if not isinstance(text, str):
        continue
    text = ' '.join(text.split())
    if not text:
        continue
    out.append(text[:160])
    if len(out) >= 2:
        break
if out:
    print('近期 CodeFlow 洞察（可评估/落地）：' + '；'.join(out))
PY
}

# RPM hammer writes .runtime/rpm/optimization.md; keep dsh-focus.md as fallback.
read_focus() {
  local f="$RUNTIME/rpm/optimization.md"
  [[ -f "$f" ]] || f="$RUNTIME/dsh-focus.md"
  [[ -f "$f" ]] || return 0
  python3 - "$f" <<'PY' 2>/dev/null || true
import sys
try:
    with open(sys.argv[1], encoding='utf-8', errors='replace') as f:
        text = f.read(6000)
except Exception:
    raise SystemExit(0)
text = ' '.join(text.split())
if text:
    print('近期 CodeFlow 优化建议（可评估/落地）：' + text[:600])
PY
}

failures=0
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) past deadline; worker $WID exit" >>"$LOG"
    exit 0
  fi
  rotate_log
  TASK="$TASK_ANALYZE"
  [[ "$MODE" == "edit" ]] && TASK="$TASK_EDIT"
  INSIGHT=$(read_insights || true)
  [[ -n "$INSIGHT" ]] && TASK="$TASK"$'\n'"$INSIGHT"
  FOCUS=$(read_focus || true)
  [[ -n "$FOCUS" ]] && TASK="$TASK"$'\n'"$FOCUS"

  start_ts=$(date +%s)
  rc=0
  {
    echo "==== $(date -Is) worker=$WID mode=$MODE cwd=$WORKDIR timeout=${RUN_TIMEOUT}s ===="
    cd "$WORKDIR" 2>/dev/null || cd "$ROOT" 2>/dev/null || true
    if timeout "$RUN_TIMEOUT" dsh --profile whale "${PATCH_ARGS[@]}" --approval-policy never --permission-mode danger-full-access \
      --add-dir "$ROOT" --add-dir "$WORKDIR" \
      "$TASK"; then
      rc=0
    else
      rc=$?
    fi
    echo "dsh_exit:$rc"
  } >>"$LOG" 2>&1 || true
  end_ts=$(date +%s)
  elapsed=$(( end_ts - start_ts ))

  if (( rc != 0 )); then
    if (( elapsed > 120 )); then
      failures=0
    else
      failures=$(( failures + 1 ))
      if (( failures > 10 )); then failures=10; fi
    fi
  else
    failures=0
  fi

  if (( failures > 0 )); then
    f="$failures"
    if (( f > 5 )); then f=5; fi
    delay=$(( BACKOFF_BASE * (1 << (f - 1)) ))
    if (( delay > 300 )); then delay=300; fi
    echo "$(date -Is) dsh_exit=$rc elapsed=${elapsed}s quick failure $failures; backoff ${delay}s" >>"$LOG"
    sleep "$delay"
  else
    sleep $(( SLEEP_SEC + RANDOM % 8 ))
  fi
done
