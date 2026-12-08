#!/usr/bin/env python3
"""End-to-end wiring test: hammer answer -> advisories.jsonl -> consumer section.

The hammer's own --selftest exercises AdvisoryQueue in isolation, and the
consumer is only checked by --status/--dry-run.  Neither proves that a row the
hammer actually writes is *claimable* by the consumer -- i.e. that an answer
survives the last hop (答完即丢 at the queue boundary).  This test closes that
gap with the real classes and the real CLI, no network:

  1. AdvisoryQueue.add() writes a row;
  2. `rpm-consumer.py --wid a0` renders it into the worker's section (KEYS:);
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
        env = dict(
            os.environ,
            RPM_ADVISORIES_PATH=adv_path,
            RPM_INSIGHTS_PATH=os.path.join(tmp, "insights.json"),  # absent
            RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", "consumed.json"),
            DSH_ANALYZE_WORKERS="1",
            RPM_INSIGHT_MAX="4",
        )
        hammer = _load_hammer()
        adv = hammer.AdvisoryQueue(adv_path)
        text = "`crates/mingyue-core/src/engine.rs:42` verb_label 兜底分支缺单测"
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is True
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is False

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
        consumed = json.loads(Path(env["RPM_CONSUMED_PATH"]).read_text())
        assert keys.split(",")[0] in consumed.get("entries", {}), consumed

        again = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        assert not again.splitlines()[0][len("KEYS:"):].strip(), (
            f"committed answer was re-fed immediately:\n{again}"
        )
    print("PASS hammer -> advisories -> consumer claim/commit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
