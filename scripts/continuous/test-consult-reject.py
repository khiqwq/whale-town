#!/usr/bin/env python3
"""Offline test: a consult run that answers 不成立 must NOT be recorded as worked.

Regression for 答完即丢 空转 in dsh-worker-loop.sh: a consult section
(``.runtime/workers/consult/<wid>.md``) used to be re-committed when the run
rejected it, so ``--commit`` overwrote the ``--reject`` stamp with
``ts_consumed`` + ``cycles=1``.  The row then looked like a *worked* insight
even though the only thing the run said was NO-WORK: it burned a cycle, the
next rework window re-offered it, and every later run could only repeat the
same NO-WORK.

Drives the real loop in a throwaway WHALE_ROOT (no model, no network):
  1. one claimable advisory is rendered and copied into a consult section whose
     answer is the work-order's own "不成立" wording;
  2. the run is the real dsh's MISSING_CREDENTIAL exit (no credential);
  3. consumed.json must hold a reject stamp (rejects>0, cycles=0) and no
     ts_consumed for that key.

Run: python3 scripts/continuous/test-consult-reject.py   (exit 0 = pass)
"""
import importlib.util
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


def _consumer_env(root: Path) -> dict:
    env = dict(os.environ)
    env.update(
        RPM_ADVISORIES_PATH=str(root / "advisories.jsonl"),
        RPM_INSIGHTS_PATH=str(root / "insights.json"),
        RPM_CONSUMED_PATH=str(root / "consumed.json"),
        RPM_DISPATCH_HOLD_SEC="0",
        RPM_SKIP_SYNTHETIC="0",
        DSH_ANALYZE_WORKERS="1",
        DSH_EDIT_WORKERS="0",
        RPM_INSIGHT_MAX="4",
        RPM_MAX_WORK_CYCLES="1000",
        RPM_INSIGHT_REUSE_SEC="0",
    )
    env.pop("CODEFLOW_API_KEY", None)
    return env


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="consult-reject-") as tmp:
        root = Path(tmp)
        scripts = root / "scripts" / "continuous"
        scripts.mkdir(parents=True)
        for name in ("env-lib.sh", "git-env.sh", "rpm-consumer.py"):
            shutil.copy2(HERE / name, scripts)
        # The loop under test must be the copy env-lib.sh resolves from
        # $ROOT/scripts/continuous, not the one sitting in HERE.
        shutil.copy2(LOOP, scripts)
        (root / ".runtime" / "logs").mkdir(parents=True)
        (root / ".runtime" / "workers" / "consult").mkdir(parents=True)
        (root / "crates" / "x" / "src").mkdir(parents=True)
        (root / "crates" / "x" / "src" / "lib.rs").write_text("fn main() {}\n")

        answer = "`scripts/continuous/rpm-consumer.py:1` 顾问建议 不成立 fixture"
        with open(root / "advisories.jsonl", "w", encoding="utf-8") as fh:
            fh.write(json.dumps({
                "ts": int(time.time()), "prompt_id": "c1", "tag": "code",
                "prompt": "review", "content": answer,
                "finish_reason": "stop", "usage": {},
            }) + "\n")

        env = _consumer_env(root)
        # Render the row once to learn its key, then hand it back as a consult.
        out = subprocess.run(
            [sys.executable, str(scripts / "rpm-consumer.py"), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True, timeout=60,
        ).stdout
        key = out.splitlines()[0][len("KEYS:"):]
        assert key, f"no claimable row was rendered:\n{out}"
        (root / ".runtime" / "workers" / "consult" / "a0.md").write_text(
            f"KEYS:{key}\n## 本次工单（CodeFlow 咨询）\n"
            "- 咨询对象：crates/x/src/lib.rs（本文件真实源码，先 read 再核实）\n"
            "- 回答（低可信，必须核实；不成立就写「不成立」并跳过）：不成立\n",
            encoding="utf-8",
        )

        log = root / ".runtime" / "logs" / "dsh-worker-a0.log"
        env.update(
            WHALE_ROOT=str(root),
            DSH_WORKER_MAX_RUNS="1",
            DSH_WORKER_SLEEP_SEC="0",
            DSH_WORKER_JITTER_SEC="0",
            DSH_RUN_TIMEOUT_SEC="30",
            DSH_CONSULT_ENABLED="0",
            DSH_RETRY_ON_ERROR="0",
            DSH_PATCH_FILE=str(root / "missing.patch.yml"),
            DSH_GUARD_FILE=str(HERE / "whale-guard.md"),
            DSH_RUN_ENV_FILE=str(root / "missing.env"),
        )
        env.pop("PATH_EXTRA", None)
        subprocess.run(
            ["bash", str(scripts / "dsh-worker-loop.sh"), "a0", "analyze", str(log)],
            env=env, capture_output=True, text=True, timeout=120,
        )
        text = log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""
        assert "run=1/1" in text, f"the loop never started a run:\n{text}"

        consumed_path = root / "consumed.json"
        entries = (
            json.loads(consumed_path.read_text()).get("entries", {})
            if consumed_path.exists() else {}
        )
        entry = entries.get(key) or {}
        assert not entry.get("ts_consumed"), (
            "a consult run that answered 不成立 was recorded as WORKED "
            f"(ts_consumed set): entry={entry}\n--- log ---\n{text}"
        )
        assert int(entry.get("cycles") or 0) == 0, (
            f"a rejected consult row advanced its work cycle: entry={entry}\n{text}"
        )
        assert int(entry.get("rejects") or 0) > 0, (
            f"a rejected consult row carries no reject stamp: entry={entry}\n{text}"
        )

        # And it is not offered again (a re-offer could only re-answer NO-WORK).
        nxt = subprocess.run(
            [sys.executable, str(scripts / "rpm-consumer.py"), "--wid", "a0"],
            env=_consumer_env(root), capture_output=True, text=True,
            check=True, timeout=60,
        ).stdout
        assert nxt.splitlines()[0] == "KEYS:", nxt
    print("PASS consult 不成立 is rejected, not committed (no false work cycle)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
