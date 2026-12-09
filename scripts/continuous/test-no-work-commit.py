#!/usr/bin/env python3
"""Offline test: a run that lands one insight commits it even if it rejects
another with NO-WORK / 不成立.

Regression for 答完即丢 空转 in dsh-worker-loop.sh: the commit step used to be
one `grep -q 'NO-WORK' "$RUN_OUT"` over the whole run, so a mixed conclusion
committed *nothing* -- the worked row kept ``cycles=0``, the loop held the
claim for 600s, and every other worker was offered the same row and could only
answer NO-WORK.

The loop is a bash script, so the check drives it for real with a stub `dsh`
on PATH (no model, no network, no .runtime state):

  1. two claimable advisories are rendered into the worker's section;
  2. the stub dsh answers "NO-WORK" for one of them, works the other, and the
     run's log echoes the literal "NO-WORK";
  3. the worked row must be committed (gone from the next claim) while the
     rejected row stays claimable;
  4. the loop must idle (HOLD_SEC) instead of re-selecting the rejected row.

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

# Stub `dsh`: prints a mixed conclusion (one NO-WORK, one landed) and a line
# that names the rejected row's text, exactly like a real agent transcript.
STUB = r"""#!/usr/bin/env bash
set -u
printf '%s\n' "dsh_exit:0"
printf '%s\n' "**Insight 1 — 顾问建议 不成立 (NO-WORK): not reproducible.**"
printf '%s\n' "**Insight 2 — landed:** renamed the helper and added a test."
exit 0
"""


def _env(root: Path, log: Path) -> dict:
    env = dict(os.environ)
    env.update(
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
        shutil.copy2(HERE / "rpm-consumer.py", root / "scripts" / "continuous")
        (root / ".runtime" / "logs").mkdir(parents=True)
        (root / ".runtime" / "bin").mkdir(parents=True)
        stub = root / ".runtime" / "bin" / "dsh"
        stub.write_text(STUB)
        stub.chmod(0o755)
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

        log = root / ".runtime" / "logs" / "dsh-worker-t0.log"
        env = _env(root, log)
        env["PATH"] = f"{root / '.runtime' / 'bin'}{os.pathsep}{env.get('PATH', '')}"
        env["DSH_GUARD_FILE"] = str(HERE / "whale-guard.md")

        # One run, then the loop exits at max_runs=1.
        subprocess.run(
            ["bash", str(LOOP), "t0", "analyze", str(log)],
            env=env, capture_output=True, text=True, timeout=120,
        )
        out = log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""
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
        assert rejected_key not in consumed, (
            "the row the run rejected with 不成立 was committed anyway: "
            f"consumed={list(consumed)}\n--- log ---\n{out}"
        )
        assert "answered NO-WORK" in out, out
        # The rejected row is still offered to the next claim.
        nxt = subprocess.run(
            [sys.executable, str(root / "scripts" / "continuous" / "rpm-consumer.py"),
             "--wid", "t0"],
            env=env, capture_output=True, text=True, check=True, timeout=60,
        ).stdout
        assert rejected_key in nxt.splitlines()[0], nxt
        assert landed_key not in nxt.splitlines()[0], nxt
    print("PASS mixed conclusion: landed key committed, NO-WORK key kept claimable")
    return 0


if __name__ == "__main__":
    sys.exit(main())
