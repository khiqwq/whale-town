#!/usr/bin/env python3
"""End-to-end wiring test: hammer answer -> advisories.jsonl -> consumer section.

The hammer's own --selftest exercises AdvisoryQueue in isolation, and the
consumer is only checked by --status/--dry-run.  Neither proves that a row the
hammer actually writes is *claimable* by the consumer -- i.e. that an answer
survives the last hop (答完即丢 at the queue boundary).  This test closes that
gap with the real classes and the real CLI, no network:

  1. AdvisoryQueue.add() writes a row;
  1b. `rpm-consumer.py --ingest` materializes it as a job;
  2. `rpm-consumer.py --wid a0` claims it into the worker's section (KEYS:);
  3. `rpm-consumer.py --commit` marks it consumed, so a second claim is empty;
  4. a duplicate add() is not queued twice.

Run: python3 scripts/continuous/test-rpm-wiring.py   (exit 0 = pass)
"""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
HAMMER = HERE / "rpm-hammer.py"
CONSUMER = HERE / "rpm-consumer.py"


def _load_hammer():
    spec = importlib.util.spec_from_file_location("rpm_hammer", HAMMER)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["rpm_hammer"] = mod
    spec.loader.exec_module(mod)
    return mod


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="rpm-wiring-") as tmp:
        adv_path = os.path.join(tmp, "advisories.jsonl")
        # Isolate *every* store the consumer touches: an inherited
        # RPM_JOBS_PATH / WHALE_ROOT pointed the claim at the live job store,
        # where the test's answer is legitimately absent (spurious failure),
        # and a claim there would burn a real job.
        env = dict(
            os.environ,
            WHALE_ROOT=tmp,
            RPM_ADVISORIES_PATH=adv_path,
            RPM_FINDINGS_PATH=os.path.join(tmp, "findings.jsonl"),
            RPM_JOBS_PATH=os.path.join(tmp, "rpm", "jobs.jsonl"),
            RPM_TASKBOARD_PATH=os.path.join(tmp, "taskboard.json"),
            RPM_INSIGHTS_PATH=os.path.join(tmp, "insights.json"),  # absent
            RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", "consumed.json"),
            DSH_ANALYZE_WORKERS="1",
            DSH_EDIT_WORKERS="1",
            RPM_INSIGHT_MAX="4",
        )
        hammer = _load_hammer()
        adv = hammer.AdvisoryQueue(adv_path)
        text = "`crates/mingyue-core/src/engine.rs:42` verb_label 兜底分支缺单测"
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is True
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is False

        # The hammer only writes advisories.jsonl; turning a row into a job is
        # the consumer's own ingest step (run every supervisor cycle).
        subprocess.run(
            [sys.executable, str(CONSUMER), "--ingest"],
            env=env, capture_output=True, text=True, check=True,
        )
        out = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        assert out.startswith("KEYS:"), out
        keys = out.splitlines()[0][len("KEYS:"):].strip()
        assert keys, f"answer in advisories.jsonl was not claimable:\n{out}"
        assert "verb_label" in out, out

        subprocess.run(
            [sys.executable, str(CONSUMER), "--commit", "--wid", "a0", "--keys", keys],
            env=env, capture_output=True, text=True, check=True,
        )
        jobs = {
            json.loads(line)["id"]: json.loads(line)
            for line in Path(env["RPM_JOBS_PATH"]).read_text().splitlines() if line.strip()
        }
        assert keys.split(",")[0] in jobs, jobs
        assert jobs[keys.split(",")[0]].get("status") == "settled", jobs

        again = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        assert not again.splitlines()[0][len("KEYS:"):].strip(), (
            f"committed answer was re-fed immediately:\n{again}"
        )

        # An answer that names a path which does not exist must say so: the
        # worker cannot verify a location that was never written.
        bogus = "scripts/continuous/nope.py:58 里 setattr 后重建路径"
        assert adv.add("p2", "code", "review setattr", bogus, "stop", {}) is True
        subprocess.run(
            [sys.executable, str(CONSUMER), "--ingest"],
            env=env, capture_output=True, text=True, check=True,
        )
        out = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        assert "未核实路径" in out and "scripts/continuous/nope.py" in out, out
        keys = out.splitlines()[0][len("KEYS:"):].strip()
        assert keys, out

        # A real path in the answer must still reach the worker as `涉及文件`
        # (it comes from `anchors`), never be downgraded to `未核实路径`.
        assert adv.add("p3", "code", "review real path", "见 scripts/continuous/rpm-consumer.py 的 render_section", "stop", {}) is True
        subprocess.run(
            [sys.executable, str(CONSUMER), "--ingest"],
            env=env, capture_output=True, text=True, check=True,
        )
        out = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a1"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        assert "涉及文件：scripts/continuous/rpm-consumer.py" in out, out
        assert "未核实路径" not in out, out
    print("PASS hammer -> advisories -> consumer claim/commit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
