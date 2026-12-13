#!/usr/bin/env bash
# One-key workflow control for the CodeFlow RPM loop.
#
#   rpm-ctl.sh pause [reason]   # create .runtime/RPM_PAUSED (hammer idles, 0 requests)
#   rpm-ctl.sh resume           # remove it (supervisor restarts the hammer)
#   rpm-ctl.sh status           # paused? usable RPM, persisted/discarded, consumers
#   rpm-ctl.sh smoke            # paused end-to-end self-check (no network requests)
#
# The hammer polls the sentinel every 5s; the supervisor starts/stops it on the
# same sentinel.  Resuming is deliberate: verify `rpm-ctl.sh status` first and
# check that answers are persisted (state/rpm/responses.jsonl) and consumed by
# the dsh workers (.runtime/rpm/optimization.md, .runtime/workers/*.task).
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
CMD="${1:-status}"
PAUSED_FILE="$RUNTIME/RPM_PAUSED"

case "$CMD" in
  pause)
    # Atomic mutual exclusion: mkdir(2) succeeds for exactly one racer, so two
    # concurrent pauses cannot interleave rm(RPM_RESUME) with the sentinel
    # write.  Readers only os.path.exists() the sentinel, so a directory works.
    PAUSE_LOCK="$PAUSED_FILE.lock"
    if ! mkdir "$PAUSE_LOCK" 2>/dev/null; then
      echo "[rpm-ctl] pause already in progress ($PAUSE_LOCK); not racing" >&2
      exit 1
    fi
    trap 'rmdir "$PAUSE_LOCK" 2>/dev/null || true' EXIT
    rm -f "$RUNTIME/RPM_RESUME"
    printf 'paused_at=%s reason=%s\n' "$(date -Is)" "${2:-manual}" >"$PAUSED_FILE"
    echo "[rpm-ctl] paused ($PAUSED_FILE)"
    ;;
  resume)
    # The pause value also lives in the protected .runtime/env, so removing the
    # file is not enough: the RESUME sentinel wins over both env and file and is
    # what start-all/supervisor/the hammer all check.
    # Publish RPM_RESUME atomically (tmp+rename) before dropping RPM_PAUSED so
    # readers never see "not paused, not resumed" in between.  The sentinel wins
    # over the file anyway; a failed tmp write still leaves the resume to fall
    # back to removing RPM_PAUSED below (rm -f never leaves it half-written).
    : >"$RUNTIME/RPM_RESUME.tmp" && mv -f "$RUNTIME/RPM_RESUME.tmp" "$RUNTIME/RPM_RESUME" \
      || { rm -f "$RUNTIME/RPM_RESUME.tmp"; echo "[rpm-ctl] WARNING: could not write RPM_RESUME; falling back to RPM_PAUSED removal" >&2; }
    rm -f "$PAUSED_FILE"
    echo "[rpm-ctl] resumed (RPM_RESUME sentinel); supervisor starts the hammer within 20s"
    # Unconsumed answers -> no claimable job.  The supervisor's ingest gate then
    # never opens, so the resume starts an idle loop.  One bounded ingest right
    # here makes the answers claimable before the hammer resumes (it reads
    # advisories.jsonl, not responses.jsonl; responses.jsonl is taskboard's
    # fallback log).  Best-effort: a failure must not undo the resume.
    consumer="$ROOT/scripts/continuous/rpm-consumer.py"
    if [[ -f "$consumer" ]]; then
      if out=$(timeout 30 env WHALE_ROOT="$ROOT" python3 "$consumer" --ingest 2>&1); then
        echo "[rpm-ctl] ingest ok: $out"
      else
        echo "[rpm-ctl] WARNING: ingest failed (workers may idle until the next ingest): $(printf '%s' "$out" | tail -n 1)" >&2
      fi
    fi
    ;;
  status)
    python3 - "$RUNTIME" <<'PY'
import json, os, sys, time
rt = sys.argv[1]
def load(name, default=None):
    try:
        return json.load(open(os.path.join(rt, name), encoding="utf-8"))
    except Exception:
        return default
stats = load("rpm-stats.json") or {}
status = load("status.json") or {}
paused = (str(stats.get("paused")).lower() == "true"
          or os.path.exists(os.path.join(rt, "RPM_PAUSED")))
if os.path.exists(os.path.join(rt, "RPM_RESUME")):
    paused = False  # resume sentinel wins, same as rpm-hammer/env-lib
print(f"paused={int(paused)}  usable_rpm={stats.get('usable_rpm')}  "
      f"attempt_rpm={stats.get('attempt_rpm')}  reasoning_effort={stats.get('reasoning_effort')}  "
      f"reasoning_tokens={stats.get('reasoning_tokens')}")
print(f"received={stats.get('received_total')}  persisted={stats.get('persisted')}  "
      f"duplicates={stats.get('discarded_duplicate')}  discarded={stats.get('discarded')}  "
      f"waste_share={stats.get('waste_share')}")
print(f"focus={status.get('focus_path')}  focus_age_sec={status.get('focus_age_sec')}  "
      f"workers={status.get('dsh_workers_alive')}  hammer_pid={status.get('rpm_hammer_pid')}")
PY
    ;;
  smoke)
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    echo "[rpm-ctl] selftest"
    # Bounded: a hung selftest must fail the smoke run, not wedge it.  124 is
    # timeout(1)'s own exit code, so it cannot be confused with selftest's 0/1.
    # set +e: inside `if ! cmd`, $? is the negated status (always 0), so the
    # 124/1 distinction would be lost; capture the real code instead.
    set +e
    timeout 30 python3 "$ROOT/scripts/continuous/rpm-hammer.py" --selftest
    rc=$?
    set -e
    if (( rc != 0 )); then
      echo "[rpm-ctl] selftest failed (exit $rc)$( (( rc == 124 )) && echo ' — timed out after 30s')" >&2
      exit "$rc"
    fi
    echo "[rpm-ctl] dry-run payloads (no network)"
    RPM_FOCUS_PATH="$tmp/focus.md" RPM_ADVISORY_DIR="$tmp/rpm" python3 "$ROOT/scripts/continuous/rpm-hammer.py" --dry-run \
      | python3 -c 'import json,sys; d=json.load(sys.stdin); print("paused=%s pool=%s reasoning_effort=%s" % (d["paused"], d["prompt_pool_size"], d["requests"][0]["payload"].get("reasoning_effort")))'
    echo "[rpm-ctl] shell/python syntax"
    for f in "$ROOT"/scripts/continuous/*.sh; do bash -n "$f"; done
    python3 -m py_compile "$ROOT"/scripts/continuous/*.py
    python3 "$ROOT/scripts/continuous/write-status.py" >/dev/null
    echo "[rpm-ctl] smoke ok"
    ;;
  *)
    echo "usage: $0 {pause [reason]|resume|status|smoke}" >&2
    exit 2
    ;;
esac
