#!/usr/bin/env python3
"""Offline test: a run that lands one insight commits it even if it rejects
another with NO-WORK / 不成立.

Regression for 答完即丢 空转 in dsh-worker-loop.sh: the commit step used to be
one `grep -q 'NO-WORK' "$RUN_OUT"` over the whole run, so a mixed conclusion
committed *nothing* -- the worked row kept ``cycles=0``, the loop held the
claim for 600s, and every other worker was offered the same row and could only
answer NO-WORK.

The loop is a bash script, so the check drives it for real in a throwaway
WHALE_ROOT (no model, no network, no live .runtime state):

  1. two claimable advisories are rendered into the worker's section; the
     rejected one carries the work-order's own "不成立" wording, the other
     none (so the run output has no "NO-WORK" to grep -- the old rule would
     commit *both*);
  2. the run's output is the real dsh's MISSING_CREDENTIAL line (no network);
  3. the worked row must be committed (gone from the next claim); the
     rejected row must carry a reject stamp (rejects>0, no ts_consumed) so it
     is never offered again either.

Run: python3 scripts/continuous/test-no-work-commit.py   (exit 0 = pass)
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
LOOP = HERE / "dsh-worker-loop.sh"

def _env(root: Path, log: Path) -> dict:
    env = dict(os.environ)
    # env-lib.sh takes RUNTIME from the environment before deriving it from
    # WHALE_ROOT, so a runner started from the worker supervisor's shell leaked
    # the LIVE .runtime in: the loop sourced the live env file (different
    # advisories/consumed paths) and this test read an empty store.  Pin every
    # root-derived path to the throwaway tree.
    for leaked in ("RUNTIME", "RPM_CONSUMED_PATH", "RPM_ADVISORIES_PATH",
                   "RPM_INSIGHTS_PATH", "RPM_ADVISORY_DIR", "RPM_TASKBOARD_PATH",
                   "RPM_STATS_PATH", "RPM_FOCUS_PATH", "RPM_PLAYBOOK_PATH"):
        env.pop(leaked, None)
    env.update(
        RUNTIME=str(root / ".runtime"),
        WHALE_ROOT=str(root),
        DSH_WORKER_MAX_RUNS="1",
        DSH_WORKER_SLEEP_SEC="0",
        DSH_WORKER_JITTER_SEC="0",
        DSH_RUN_TIMEOUT_SEC="30",
        RPM_DISPATCH_HOLD_SEC="0",
        DSH_CONSULT_ENABLED="0",
        DSH_RETRY_ON_ERROR="0",
        DSH_PATCH_FILE=str(root / "missing.patch.yml"),
        DSH_GUARD_FILE=str(root / "missing-guard.md"),
        DSH_RUN_ENV_FILE=str(root / "missing.env"),
        RPM_ADVISORIES_PATH=str(root / "advisories.jsonl"),
        RPM_INSIGHTS_PATH=str(root / "insights.json"),
        RPM_CONSUMED_PATH=str(root / "consumed.json"),
        DSH_ANALYZE_WORKERS="1",
        DSH_EDIT_WORKERS="0",
        RPM_INSIGHT_MAX="4",
        RPM_MAX_WORK_CYCLES="1000",
        RPM_INSIGHT_REUSE_SEC="0",
        RPM_SKIP_SYNTHETIC="0",
    )
    env.pop("CODEFLOW_API_KEY", None)
    return env


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="no-work-commit-") as tmp:
        root = Path(tmp)
        # The loop sources env-lib.sh / git-env.sh from $ROOT/scripts/continuous
        # (falling back to $ROOT/.runtime); give it a minimal copy.
        (root / "scripts" / "continuous").mkdir(parents=True)
        for name in ("env-lib.sh", "git-env.sh"):
            shutil.copy2(HERE / name, root / "scripts" / "continuous" / name)
        # ... and the scripts it runs: consumer, worker loop.
        # The loop must be the one under test: env-lib.sh derives its script
        # dir from $ROOT/scripts/continuous and runs THAT copy, so a test that
        # copied only the consumer silently exercised a stale dsh-worker-loop.sh
        # from this directory and kept "passing" after the loop was fixed.
        shutil.copy2(HERE / "rpm-consumer.py", root / "scripts" / "continuous")
        shutil.copy2(LOOP, root / "scripts" / "continuous")
        (root / ".runtime" / "logs").mkdir(parents=True)
        (root / "crates" / "x" / "src").mkdir(parents=True)
        (root / "crates" / "x" / "src" / "lib.rs").write_text("fn main() {}\n")

        rejected = "`scripts/continuous/rpm-consumer.py:1` 顾问建议 不成立 fixture"
        landed = "`scripts/continuous/rpm-consumer.py:2` rename the helper and add a test"
        now = int(time.time())
        with open(root / "advisories.jsonl", "w", encoding="utf-8") as fh:
            for i, text in enumerate((rejected, landed)):
                fh.write(json.dumps({
                    "ts": now - i, "prompt_id": f"p{i}", "tag": "code",
                    "prompt": "review", "content": text,
                    "finish_reason": "stop", "usage": {},
                }) + "\n")

        # The loop redirects a non-matching --log name to its conventional
        # per-worker path, so read the log from where the loop actually writes.
        log = root / ".runtime" / "logs" / "dsh-worker-a0.log"
        env = _env(root, log)
        # No stub: the real dsh starts and exits at MISSING_CREDENTIAL (this
        # test pops CODEFLOW_API_KEY), so its output is exactly that one line.
        # A stub cannot be injected -- env-lib.sh appends PATH_EXTRA behind a
        # hard-coded /home/box/.local/bin, which wins -- and the run output is
        # not where the mixed conclusion matters anyway: the commit rule keys
        # off each section entry, which is why a run with no NO-WORK in its
        # output still leaves the rejected row claimable.
        env.pop("PATH_EXTRA", None)
        env["DSH_GUARD_FILE"] = str(HERE / "whale-guard.md")

        # One run, then the loop exits at max_runs=1.
        subprocess.run(
            ["bash", str(LOOP), "a0", "analyze", str(log)],
            env=env, capture_output=True, text=True, timeout=120,
        )
        out = log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""
        assert "run=1/1" in out, f"the loop never started a run:\n{out}"
        consumed_path = root / "consumed.json"
        consumed = (
            json.loads(consumed_path.read_text()).get("entries", {})
            if consumed_path.exists() else {}
        )

        # The consumer's key for a row == sha1 of its normalised text.
        import importlib.util

        spec = importlib.util.spec_from_file_location(
            "rpm_consumer", HERE / "rpm-consumer.py"
        )
        consumer = importlib.util.module_from_spec(spec)
        sys.modules["rpm_consumer"] = consumer
        spec.loader.exec_module(consumer)

        landed_key = consumer.insight_key(landed)
        rejected_key = consumer.insight_key(rejected)
        assert landed_key in consumed, (
            "the insight the run landed was NOT committed (答完即丢): "
            f"consumed={list(consumed)}\n--- log ---\n{out}"
        )
        # "Not committed" means no ts_consumed / cycles stamp: --reject itself
        # deliberately records an entry (rejects>0, cycles=0) so the row is
        # never offered again.  Asserting absence of the key contradicted that
        # documented contract and failed even on the unfixed loop.
        rej = consumed.get(rejected_key) or {}
        assert not rej.get("ts_consumed") and int(rej.get("cycles") or 0) == 0, (
            "the row the run rejected with 不成立 was committed anyway: "
            f"entry={rej}\n--- log ---\n{out}"
        )
        assert int(rej.get("rejects") or 0) > 0, (
            f"the rejected row carries no reject stamp: entry={rej}\n{out}"
        )
        # ...but it is recorded as rejected: re-offering it could only produce
        # the same NO-WORK after the 600s hold (空转).
        assert "reject wid=a0 n=1" in out, out
        # The old rule (any NO-WORK anywhere -> commit nothing) recorded 0
        # commits here; the fixed loop commits exactly the landed row.
        # Exactly one row is committed.  ``total`` counts every entry in
        # consumed.json, including the reject stamp written for the other row,
        # so it is 2 here; ``new=1`` is what pins "one commit, not two".
        assert "new=1 updated=0" in out, out
        assert "new=2" not in out, out
        # Both rows are retired, neither is re-offered: the landed row was
        # committed and the rejected row carries its reject stamp, so a next
        # claim is empty (re-offering the rejected row re-ran the same NO-WORK
        # forever -- 空转).  This used to assert the rejected row was still
        # rendered, which is exactly the re-offer the loop documents away.
        nxt = subprocess.run(
            [sys.executable, str(root / "scripts" / "continuous" / "rpm-consumer.py"),
             "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True, timeout=60,
        ).stdout
        assert nxt.splitlines()[0] == "KEYS:", nxt
        assert rejected_key not in nxt, nxt
        assert landed_key not in nxt, nxt
    print("PASS mixed conclusion: landed key committed, NO-WORK key retired (--reject)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
