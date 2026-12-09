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
  4. a duplicate add() is not queued twice;
  5. a committed advisory is one-shot even with RPM_INSIGHT_REUSE_SEC=0;
  6. write_stats(path) (no explicit queues, the reporter's call shape) writes
     rpm-stats.json instead of raising NameError on ADVISORIES.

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


# Advisory fixture texts, hoisted so both phases (first claim / fresh claim
# after a committed one) read the same way instead of one inline literal.
ADVISORY_TEXT = "`crates/mingyue-core/src/engine.rs:42` verb_label 兜底分支缺单测"
ADVISORY_TEXT_FRESH = "`crates/mingyue-core/src/ledger.rs:88` settle() 重试次数无上限"

# Phase-5 env delta: RPM_INSIGHT_REUSE_SEC=0 closes the reuse window so only
# the one-shot rule can keep a committed row unclaimable; a huge
# RPM_MAX_WORK_CYCLES lifts the generic cycle cap (0 would block every entry).
ZERO_REUSE_OVERRIDES = {"RPM_INSIGHT_REUSE_SEC": "0", "RPM_MAX_WORK_CYCLES": "1000"}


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
            # n_workers = analyze + edit; the slice stride must be 1 so a
            # single worker can reach both queued rows.
            DSH_EDIT_WORKERS="0",
            RPM_INSIGHT_MAX="4",
        )
        hammer = _load_hammer()
        # Paths are read at import time; point every one at the temp dir so the
        # test never touches (or trusts) the live state/rpm files.
        for name, value in (
            ("ADVISORIES_PATH", adv_path),
            ("RESPONSES_PATH", os.path.join(tmp, "responses.jsonl")),
            ("STATS_PATH", os.path.join(tmp, "rpm-stats.json")),
            ("INSIGHTS_PATH", os.path.join(tmp, "insights.json")),
        ):
            setattr(hammer, name, value)
        hammer.ADVISORIES = hammer.AdvisoryQueue(adv_path)
        # No explicit path: ResponseStore must read RESPONSES_PATH at *call*
        # time.  The old default arg bound the live path at def time, so a
        # re-pointed RESPONSES_PATH left the store writing state/rpm.
        hammer.RESPONSES = hammer.ResponseStore()
        assert hammer.RESPONSES.path == hammer.RESPONSES_PATH
        adv = hammer.ADVISORIES
        text = ADVISORY_TEXT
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

        # 5. Regression (空转): with RPM_INSIGHT_REUSE_SEC=0 the old reuse
        #    window let a *committed* advisory become claimable again, so a
        #    worker spent a full run re-deriving a committed answer
        #    (consumed.json: ts_consumed set, cycles 0/1).  A committed
        #    advisories.jsonl row is one-shot and must stay unclaimable.
        #    A huge RPM_MAX_WORK_CYCLES lifts the generic cycle cap so only the
        #    one-shot advisory rule can keep the committed row unclaimable
        #    (note: 0 does *not* disable that cap, it blocks every entry).
        env_zero = dict(env, **ZERO_REUSE_OVERRIDES)
        refed = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env_zero, capture_output=True, text=True, check=True,
        ).stdout
        assert not refed.splitlines()[0][len("KEYS:"):].strip(), (
            f"committed advisory was re-fed after REUSE_SEC=0 (空转):\n{refed}"
        )
        # ... while a fresh, uncommitted advisory is still claimable.
        text2 = ADVISORY_TEXT_FRESH
        assert adv.add("p2", "code", "review settle", text2, "stop", {}) is True
        fresh = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env_zero, capture_output=True, text=True, check=True,
        ).stdout
        keys2 = fresh.splitlines()[0][len("KEYS:"):].strip()
        assert keys2 and "settle" in fresh, f"uncommitted advisory not claimable:\n{fresh}"
        assert keys not in keys2, fresh

        # 6. Regression (空转 at the stats hop): the hammer's reporter called
        #    write_stats(path) without responses/advisories, so build_stats_payload
        #    fell back to ADVISORIES -- bound at *def* time, i.e. before
        #    AdvisoryQueue existed -> NameError on every tick and rpm-stats.json
        #    was never written ("stats write failed" in rpm-hammer.log).
        stats_path = os.path.join(tmp, "rpm-stats.json")
        hammer.write_stats(stats_path)
        stats = json.loads(Path(stats_path).read_text())
        assert stats["advisories_path"] == adv_path, stats["advisories_path"]
        assert stats["reasoning_effort"] == "none", stats
        assert stats["advisories_written"] >= 2, stats
    print(
        "PASS hammer -> advisories -> consumer claim/commit (one-shot, no 空转 "
        "re-dispatch) + write_stats() without explicit queues"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
