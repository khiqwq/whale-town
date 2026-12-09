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


def _parse_keys(stdout: str) -> str:
    """Claimed keys from a consumer render, asserting the ``KEYS:`` header.

    Only the first render was header-checked; the other five call sites
    sliced line 0 unconditionally, so a blank/garbled first line silently
    yielded a shifted string (and for the "must be empty" checks, a *pass*).
    """
    first = stdout.splitlines()[0] if stdout.splitlines() else ""
    assert first.startswith("KEYS:"), stdout
    return first[len("KEYS:"):].strip()


def _load_consumer():
    """Import rpm-consumer.py as a module (dash in the filename)."""
    spec = importlib.util.spec_from_file_location("rpm_consumer", CONSUMER)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["rpm_consumer"] = mod
    spec.loader.exec_module(mod)
    return mod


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
            # The worker supervisor exports this, so a runner started from that
            # shell leaked the live store in and hid the advisories row: every
            # selection then saw the live "top" instead of this test's queue.
            RPM_CONSUMER_ADVISORIES="1",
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
        # ADVISORIES/RESPONSES are bound at import time to the *old* paths, so
        # rebuilding them from hammer.<PATH> here is what keeps the test off the
        # live files -- and lets the consumer (which reads adv_path) see rows.
        hammer.ADVISORIES = hammer.AdvisoryQueue(hammer.ADVISORIES_PATH)
        hammer.RESPONSES = hammer.ResponseStore(hammer.RESPONSES_PATH)
        assert hammer.ADVISORIES.path == adv_path, (
            f"ADVISORIES queue still points at {hammer.ADVISORIES.path}; "
            "rebind it from ADVISORIES_PATH like RESPONSES"
        )
        adv = hammer.ADVISORIES
        text = "`crates/mingyue-core/src/engine.rs:42` verb_label 兜底分支缺单测"
        # add(prompt_id, tag, prompt, CONTENT, finish_reason, usage): the 4th
        # positional is the answer.  The old fixtures passed the review title
        # there, so the consumer queued the title and the tests only ever saw a
        # title row; every "the answer was claimable" check below now reads the
        # answer.
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is True
        assert adv.add("p1", "code", "review verb_label", text, "stop", {}) is False

        out = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env, capture_output=True, text=True, check=True,
        ).stdout
        keys = _parse_keys(out)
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
        assert not _parse_keys(again), (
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
        env_zero = dict(env, RPM_INSIGHT_REUSE_SEC="0", RPM_MAX_WORK_CYCLES="1000")
        refed = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env_zero, capture_output=True, text=True, check=True,
        ).stdout
        assert not _parse_keys(refed), (
            f"committed advisory was re-fed after REUSE_SEC=0 (空转):\n{refed}"
        )
        # ... while a fresh, uncommitted advisory is still claimable.
        text2 = "`crates/mingyue-core/src/ledger.rs:88` settle() 重试次数无上限"
        assert adv.add("p2", "code", "review settle", "review settle", "stop", {}) is True
        fresh = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env_zero, capture_output=True, text=True, check=True,
        ).stdout
        keys2 = _parse_keys(fresh)
        assert keys2 and "settle" in fresh, f"uncommitted advisory not claimable:\n{fresh}"
        assert keys not in keys2, fresh

        # 5b. Regression (空转, NO-WORK re-offer loop): a worker that answered
        #     NO-WORK/不成立 for a row only left it to the 600s dispatch hold,
        #     after which the same row came round again and every re-run could
        #     only re-answer NO-WORK.  --reject must retire the row at once
        #     while leaving it *unworked* (no ts_consumed, cycles 0).
        env_rej = dict(
            env, RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", "reject.json")
        )
        # A fresh claim under env_rej may hand out *both* rows (the earlier
        # text row was never committed and its hold lives in env's own file),
        # so reject whatever this consumer file actually claims -- and require
        # that claim to include the text2 row this check is about.
        keys_rej = _parse_keys(
            subprocess.run(
                [sys.executable, str(CONSUMER), "--wid", "a0"],
                env=env_rej, capture_output=True, text=True, check=True,
            ).stdout
        )
        assert keys2.split(",")[0] in keys_rej.split(","), keys_rej
        # Reject ONLY the text2 row.  Rejecting every claimed key also retired
        # the older verb_label row, whose later re-offer then failed this
        # assertion -- the check is about text2, not about the whole slice.
        subprocess.run(
            [sys.executable, str(CONSUMER), "--reject", "--wid", "a0",
             "--keys", keys2.split(",")[0]],
            env=env_rej, capture_output=True, text=True, check=True,
        )
        entries = json.loads(Path(env_rej["RPM_CONSUMED_PATH"]).read_text())["entries"]
        assert entries[keys2.split(",")[0]].get("rejects") == 1, entries
        assert not entries[keys2.split(",")[0]].get("ts_consumed"), entries
        refed_rej = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=dict(env_rej, RPM_INSIGHT_REUSE_SEC="0"),
            capture_output=True, text=True, check=True,
        ).stdout
        assert keys2.split(",")[0] not in _parse_keys(refed_rej), (
            f"rejected (NO-WORK) advisory was re-fed (空转):\n{refed_rej}"
        )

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

        # 7. Regression (空转, short queue): select() walked only
        #    offset, offset+n, ... and broke at the first index past the end,
        #    so with one claimable row only a0 got it and a3..e1 idled.  A
        #    worker's own --add-entries consult lands at index 0 and was
        #    therefore invisible to a3 -- it re-consulted every round.
        #    Fresh consumed file: a0 already marked text2 above, and a claim
        #    itself hides the row from later workers (mark_dispatched).
        short = dict(
            env_zero,
            DSH_ANALYZE_WORKERS="6",
            DSH_EDIT_WORKERS="8",  # 14 slots -> the one claimable row spans slot 0..1
        )
        for wid in ("a0", "a3", "e1"):
            # One consumed file per worker: a claim hides the row from the
            # next worker (mark_dispatched) and that is not what this checks.
            env_w = dict(
                short, RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", f"short-{wid}.json")
            )
            got = subprocess.run(
                [sys.executable, str(CONSUMER), "--wid", wid],
                env=env_w, capture_output=True, text=True, check=True,
            ).stdout
            assert _parse_keys(got), (
                f"{wid} got an empty section while a claimable row existed:\n{got}"
            )

        # 8. Regression (工作流断点): taskboard.py stored row["key"] from
        #    row.get("key") -- advisories rows have no "key" -- so it used its
        #    16-hex content id while --commit stores the 40-hex consumer sha1;
        #    a committed row stayed pending for the 7d TTL and was re-injected
        #    into every prompt.  Build a board from one committed advisory and
        #    require it to move to ``done``.
        sys.path.insert(0, str(HERE))
        import taskboard  # noqa: E402

        # Repro state, built explicitly: one advisory committed by a worker.
        tb_adv = os.path.join(tmp, "tb-advisories.jsonl")
        tb_consumed = os.path.join(tmp, "tb-consumed.json")
        tb_key = taskboard.insight_key(text)
        Path(tb_adv).write_text(json.dumps({
            "ts": int(__import__("time").time()), "prompt_id": "p1", "tag": "code",
            "prompt": "review verb_label", "content": text,
            "finish_reason": "stop", "usage": {},
        }) + "\n")
        Path(tb_consumed).write_text(json.dumps({
            "version": 1,
            "entries": {tb_key: {"ts_consumed": int(__import__("time").time()),
                                 "cycles": 1, "wid": "a0"}},
        }))
        taskboard.ADVISORIES = tb_adv
        taskboard.RESPONSES = os.path.join(tmp, "no-responses.jsonl")
        taskboard.BOARD = os.path.join(tmp, "taskboard.json")
        taskboard.CONSUMED = tb_consumed
        taskboard.MAX_ITEMS = 24
        assert taskboard.main(["--once", "--json"]) == 0
        board = json.loads(Path(taskboard.BOARD).read_text())
        assert tb_key in board["done"], (
            f"committed advisory is still pending (re-injected every run): {board}"
        )
        assert board["pending"] == [], board

        # 9. Regression (答完即丢, long row): the key above was derived from the
        #    TITLE_MAX-truncated title, while --commit stores the sha1 of the
        #    *full* text.  Short rows matched by luck; any row over TITLE_MAX
        #    never did and stayed pending until the TTL.
        long_text = "`scripts/continuous/rpm-consumer.py:600` select() " + (
            "evidence paragraph that easily exceeds the title cap. " * 8
        ).strip()
        assert len(long_text) > taskboard.TITLE_MAX, len(long_text)
        long_key = taskboard.insight_key(long_text)
        assert long_key != taskboard.insight_key(long_text[:taskboard.TITLE_MAX]), (
            "fixture is not long enough to exercise truncation"
        )
        tb_adv2 = os.path.join(tmp, "tb-advisories-long.jsonl")
        Path(tb_adv2).write_text(json.dumps({
            "ts": int(__import__("time").time()), "prompt_id": "p2", "tag": "code",
            "prompt": "review select", "content": long_text,
            "finish_reason": "stop", "usage": {},
        }) + "\n")
        Path(tb_consumed).write_text(json.dumps({
            "version": 1,
            "entries": {long_key: {"ts_consumed": int(__import__("time").time()),
                                   "cycles": 1, "wid": "a0"}},
        }))
        taskboard.ADVISORIES = tb_adv2
        taskboard.BOARD = os.path.join(tmp, "taskboard-long.json")
        assert taskboard.main(["--once", "--json"]) == 0
        board2 = json.loads(Path(taskboard.BOARD).read_text())
        assert long_key in board2["done"], (
            f"long (>TITLE_MAX) committed row is still pending: key was taken "
            f"from the truncated title, not the committed full text: {board2}"
        )
        assert board2["pending"] == [], board2

        # 10. Regression (空转, own claim): a worker's OWN un-worked claim
        #     (mark_dispatched) was hidden from that same worker for the whole
        #     DISPATCH_HOLD_SEC by is_available_for, so the worker that just
        #     published a consult answer idled while nobody worked it.  The
        #     owner must see it; every other worker still must not.
        cmod = _load_consumer()
        own_now = __import__("time").time()
        own_item = {"key": "own1", "src": "advisories", "tag": "code", "text": "x y z"}
        own_entry = {"ts_first_seen": int(own_now), "ts_worked": int(own_now),
                     "wid": "a5", "cycles": 0}
        assert cmod.is_workable(own_item, own_entry, own_now, "a5") is True
        assert cmod.is_workable(own_item, own_entry, own_now, "a1") is False

        # 11. Regression (工作流断点): grounded code prompts carry the crate,
        #     so the worker section names the exact `cargo test -p`.
        crate_text = "`crates/wt-protocol/src/roads.rs:29` DijkstraState 补 Eq/Hash"
        assert adv.add("p3", "code", "grounded", "grounded", "stop", {},
                       crate="wt-protocol") is True
        row = [json.loads(ln) for ln in Path(adv_path).read_text().splitlines() if ln.strip()][-1]
        assert row.get("crate") == "wt-protocol", row
        env_c = dict(env, RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", "crate.json"),
                     RPM_INSIGHT_REUSE_SEC="0")
        got_c = subprocess.run(
            [sys.executable, str(CONSUMER), "--wid", "a0"],
            env=env_c, capture_output=True, text=True, check=True,
        ).stdout
        assert "cargo test -p wt-protocol" in got_c, got_c

        # 12. Regression (答完即丢 空转): a consult row (--add-entries) was an
        #     ordinary insight, so once its owner committed it the row became
        #     claimable again after RPM_INSIGHT_REUSE_SEC and a worker re-derived
        #     a done answer.  --owner must make it one-shot like an advisories
        #     row, while the owner's own live (uncommitted) claim stays visible.
        c_ins = os.path.join(tmp, "consult-insights.json")
        c_con = os.path.join(tmp, "rpm", "consult.json")
        env_c2 = dict(
            env_zero,
            RPM_INSIGHTS_PATH=c_ins,
            RPM_CONSUMED_PATH=c_con,
            DSH_ANALYZE_WORKERS="6",
            DSH_EDIT_WORKERS="2",
            # A supervisor-launched shell exports WHALE_ROOT; the consumer
            # derives its advisories default from it, so leaving it inherited
            # made this check claim a row from the *live* store instead of
            # this temp dir (the consult row then looked missing).
            WHALE_ROOT=tmp,
        )
        c_text = "`scripts/continuous/dsh-worker-loop.sh:660` consult row 空转 fixture"
        ans = os.path.join(tmp, "consult-answer.txt")
        Path(ans).write_text(c_text + "\n", encoding="utf-8")
        add = subprocess.run(
            [sys.executable, str(CONSUMER), "--add-entries", "--wid", "a4",
             "--owner", "a4", "--texts-file", ans, "--print-keys"],
            env=env_c2, capture_output=True, text=True, check=True,
        )
        c_key = add.stdout.splitlines()[0] if add.stdout.splitlines() else ""
        assert c_key, f"--add-entries printed no key: {add.stderr}"
        store = json.loads(Path(c_ins).read_text())
        assert store["top"][0].get("owner") == "a4", store["top"][0]

        def claim(wid):
            return _parse_keys(subprocess.run(
                [sys.executable, str(CONSUMER), "--wid", wid],
                env=env_c2, capture_output=True, text=True, check=True,
            ).stdout)

        assert c_key in claim("a4"), "owner cannot see its own live consult claim"
        subprocess.run(
            [sys.executable, str(CONSUMER), "--commit", "--wid", "a4", "--keys", c_key],
            env=env_c2, capture_output=True, text=True, check=True,
        )
        assert c_key not in claim("a4"), (
            "committed consult row was re-offered to its owner (空转)"
        )
        assert c_key not in claim("e0"), (
            "committed consult row was re-offered to another worker (空转)"
        )

        # 12b. ... and the same answer is not re-published with its old
        #      consumed stamp attached (the duplicate was re-addable once the
        #      row left rpm-insights.json, because only ``top`` was checked).
        Path(c_ins).write_text(json.dumps({"top": []}), encoding="utf-8")
        add2 = subprocess.run(
            [sys.executable, str(CONSUMER), "--add-entries", "--wid", "a4",
             "--owner", "a4", "--texts-file", ans, "--print-keys"],
            env=env_c2, capture_output=True, text=True, check=True,
        )
        assert not add2.stdout.strip(), (
            f"a consumed answer was re-added as a fresh claim: {add2.stdout!r}"
        )
        assert c_key not in claim("e0"), "re-added consumed row became claimable"

        # 13. Regression (答完即丢, short queue): with fewer claimable rows than
        #     workers the stride ``(offset + stride * total) % len(items)``
        #     collapsed -- every worker only ever looked at ``items[offset % n]``
        #     -- so rows 1..n-1 (e.g. a consult row queued behind a hammer
        #     answer) were never claimable by anyone.
        short_ins = os.path.join(tmp, "short-insights.json")
        Path(short_ins).write_text(json.dumps({"top": [
            {"tag": "code", "text": f"`scripts/x.sh:{i}` short queue row {i}",
             "hits": 1, "ts": int(__import__("time").time())}
            for i in range(3)
        ]}), encoding="utf-8")
        # Offsets are 4/5/6 mod 3 = 1/2/0, so the old walk handed a4/a5/e0
        # rows 1/2/0 only.  The fixed walk advances by 8 % 3 = 2 (mod 3), i.e.
        # 1,0,2 / 2,1,0 / 0,2,1: each worker's SECOND row is a row the old walk
        # never offered it, and a row it already claimed proves nothing.
        for wid, want in (("a4", "short queue row 0"),
                          ("a5", "short queue row 1"),
                          ("e0", "short queue row 2")):
            env_short = dict(
                env_zero,
                WHALE_ROOT=tmp,
                RPM_INSIGHTS_PATH=short_ins,
                RPM_CONSUMED_PATH=os.path.join(tmp, "rpm", f"short-{wid}.json"),
                RPM_ADVISORIES_PATH=os.path.join(tmp, "no-advisories.jsonl"),
                DSH_ANALYZE_WORKERS="6",
                DSH_EDIT_WORKERS="2",
                # At most one *new* item per claim: with the fallback walk
                # every worker can reach every row, which is exactly what must
                # not hide a collapsed stride (the old walk claims
                # items[offset % 3] only).  2, not 1: a claim of 1 item is
                # already the slice size, so it could pass either way.
                RPM_INSIGHT_MAX="2",
            )
            got_short = subprocess.run(
                [sys.executable, str(CONSUMER), "--wid", wid],
                env=env_short, capture_output=True, text=True, check=True,
            ).stdout
            assert want in got_short, (
                f"{wid} could not claim its slice of a 3-row queue:\n{got_short}"
            )
    print(
        "PASS hammer -> advisories -> consumer claim/commit (one-shot, no 空转 "
        "re-dispatch) + write_stats() without explicit queues"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
