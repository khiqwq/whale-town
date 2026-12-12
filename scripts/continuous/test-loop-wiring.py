#!/usr/bin/env python3
"""Static + behavioural checks for the consumer/gate wiring (no network).

Why this file exists
--------------------
The dsh loop spent hours 空转 because three wiring bugs were invisible to
`bash -n` and to the hammer selftest:

  1. the supervisor's wait-for-work gate could deadlock (a job was in flight,
     the gate saw "nothing claimable", nobody committed it);
  2. a run that never saw its job (MISSING_CREDENTIAL, empty answer) could
     still "settle" it with a verdict;
  3. `.runtime/` was deployed from a worktree and pinned old code forever.

This test pins the fixes:

  * the supervisor gate never blocks the whole fleet (it is one shared peek
    per cycle, not a per-worker re-probe, and it has a freshness fallback);
  * the worker's content check rejects a verdict that never quoted the job;
  * a network-path performance finding is claimable (it used to be dropped as
    "no-evidence", so most game-lane advice never reached a worker);
  * sync-runtime / start-all refuse to run from a worktree.

Run: python3 scripts/continuous/test-loop-wiring.py   (exit 0 = pass)
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def read(name: str) -> str:
    return (HERE / name).read_text(encoding="utf-8")


def content_seen(final: str, section: str) -> int:
    """Run the worker loop's own helper (extracted verbatim)."""
    src = read("dsh-worker-loop.sh")
    m = re.search(r"content_seen\(\) \{.*?<<'PY' 2>/dev/null \|\| return 0\n(.*?)\nPY\n\}", src, re.S)
    assert m, "content_seen helper not found"
    proc = subprocess.run(
        [sys.executable, "-", final, section], input=m.group(1),
        capture_output=True, text=True,
    )
    return proc.returncode


def test_supervisor_gate():
    src = read("supervisor.sh")
    assert "DSH_GATE_LAST_PROBE" in src, "gate probes per worker (deadlock risk)"
    assert "consumer_inputs_fresh" in src, "gate has no freshness fallback"
    # The old per-worker peek inside worker_should_start is gone: exactly one
    # *invocation* of --peek (the once-per-cycle block).
    invocations = [ln for ln in src.splitlines() if 'python3 "$consumer" --peek' in ln]
    assert len(invocations) == 1, invocations


def test_content_seen():
    section = (
        "## 本次工单（CodeFlow 答案 → 可验证结论；只做这一条）\n"
        "- 证据·涉及文件：scripts/continuous/supervisor.sh\n"
        "- 待核实答案：log_writable 与 log_target 判定不一致，改动不成立。\n"
        "- 你的角色：只读核实（不要编辑文件）\n"
    )
    bluff = "NO-WORK，没有可核实的工单内容。\nVERDICT: no-work"
    assert content_seen(bluff, section) != 0, "a verdict without reading the job settled it"
    quoted = "看了 scripts/continuous/supervisor.sh 的两处调用，结论一致。\nVERDICT: rejected"
    assert content_seen(quoted, section) == 0, "anchor path not accepted"
    assert content_seen("关于 log_target 判定不一致的问题不成立。VERDICT: rejected", section) == 0
    assert content_seen("VERDICT: no-work EVIDENCE: none", "") != 0


def test_consumer_network_finding():
    sys.path.insert(0, str(HERE))
    import importlib.util

    spec = importlib.util.spec_from_file_location("rpm_consumer_wiring", HERE / "rpm-consumer.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules["rpm_consumer_wiring"] = mod
    spec.loader.exec_module(mod)
    perf = {
        "tag": "lane",
        "prompt_id": "lane:1",
        "content": "把 transfer 前的 get_resident 双查去掉，接口 /api/resident 一次拿全。",
    }
    job, reason = mod.build_job(perf, "advisories")
    assert job is not None, f"network finding dropped: {reason}"
    # A play/lane answer has no repo file:line, but it *is* a verifiable claim
    # about the live game.  Before this it was dropped as "no-evidence" (7 of 8
    # realistic answers), so the hammer's output never reached a worker.
    advice = {"tag": "lane", "prompt_id": "lane:2", "content": "先烤后卖，腾仓 3 格。"}
    job3, reason3 = mod.build_job(advice, "advisories")
    assert job3 is not None and job3["scope"] == "game", (job3, reason3)
    # ...but a slogan / fragment with no action or priority is still dropped.
    slogan = {"tag": "farm", "prompt_id": "farm:1", "content": "注意保持节奏，多观察"}
    job2, reason2 = mod.build_job(slogan, "advisories")
    assert job2 is None and reason2 == "no-action", (job2, reason2)
    short = {"tag": "lane", "prompt_id": "lane:3", "content": "紧急补货下单"}
    job4, reason4 = mod.build_job(short, "advisories")
    assert job4 is None and reason4 == "short", (job4, reason4)
    # A code answer with no location names nothing a worker could read.
    vague = {"tag": "code", "prompt_id": "code:1", "content": "加缓存，注意边界。"}
    job5, reason5 = mod.build_job(vague, "advisories")
    assert job5 is None and reason5 == "no-anchor", (job5, reason5)
    anchored = {"tag": "code", "prompt_id": "code:2", "content": "Cargo.toml 的 lto 改为 fat。"}
    job6, _ = mod.build_job(anchored, "advisories")
    assert job6 is not None and job6["scope"] == "code" and "Cargo.toml" in job6["anchors"], job6


def test_reasoning_guard():
    """reasoning_effort must be exactly "none" on every wire payload.

    Measured: "NONE"/"off"/"" -> upstream_error (wasted call), omitted/null ->
    thinking (wasted tokens).  Neither the hammer nor env-lib may produce
    anything else.
    """
    import importlib.util

    spec = importlib.util.spec_from_file_location("rpm_hammer_reasoning", HERE / "rpm-hammer.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules["rpm_hammer_reasoning"] = mod
    spec.loader.exec_module(mod)
    for raw in ("none", "NONE", "None", "off", "disabled", "", " none", "low", None):
        assert mod.normalize_reasoning_effort(raw) == "none", raw
    assert mod.build_payload("q")["reasoning_effort"] == "none"
    assert mod.build_payload("q", mod.FALLBACK_MAX_TOKENS)["reasoning_effort"] == "none"
    envlib = read("env-lib.sh")
    assert "RPM_REASONING_EFFORT" in envlib and "upstream_error" in envlib, \
        "env-lib must document/normalise the only accepted value"
    patch = read("dsh-codeflow.patch.yml")
    for level in ("low", "medium", "high"):
        assert f'{level}: "{level}"' not in patch, f"overlay re-enables thinking via {level}"
    worker = read("dsh-worker-loop.sh")
    assert 'PATCH_FILE="${DSH_PATCH_FILE' in worker


def test_worktree_guard():
    for name in ("sync-runtime.sh", "start-all.sh"):
        src = read(name)
        assert "/.runtime/worktrees/" in src, f"{name} has no worktree guard"
    with tempfile.TemporaryDirectory(prefix="whale-wt-") as tmp:
        # The guard fires on the *script path* (or WHALE_ROOT) living under
        # .runtime/worktrees/.  Running the live main-workspace copy with
        # WHALE_ROOT=tmp only hits "missing required files", so place a copy
        # at a worktree-looking path and run that.
        wt_scripts = Path(tmp) / ".runtime" / "worktrees" / "wtest" / "scripts" / "continuous"
        wt_scripts.mkdir(parents=True)
        for name in ("sync-runtime.sh", "start-all.sh"):
            shutil.copy2(HERE / name, wt_scripts / name)
            env = dict(os.environ, WHALE_ROOT=str(tmp))
            env.pop("RUNTIME", None)
            proc = subprocess.run(
                ["bash", str(wt_scripts / name)], env=env, capture_output=True, text=True, timeout=60,
            )
            assert proc.returncode == 1, f"{name} ran from a worktree (rc={proc.returncode})"
            assert "worktree" in (proc.stdout + proc.stderr).lower(), proc.stderr


def test_status_json():
    with tempfile.TemporaryDirectory(prefix="whale-status-") as tmp:
        (Path(tmp) / ".runtime").mkdir(parents=True, exist_ok=True)
        # `RUNTIME` takes precedence over `WHALE_ROOT` in write-status.py, so an
        # inherited RUNTIME (always set in a live shell) would make the child
        # write to the real .runtime/status.json and leave `tmp` empty.
        env = dict(os.environ, WHALE_ROOT=tmp)
        env.pop("RUNTIME", None)
        proc = subprocess.run(
            [sys.executable, str(HERE / "write-status.py")], env=env,
            capture_output=True, text=True, timeout=60,
        )
        assert proc.returncode == 0, proc.stderr[-400:]
        data = json.loads((Path(tmp) / ".runtime" / "status.json").read_text())
        for key in ("ok", "rpm_paused", "dsh_workers_alive", "focus_age_sec",
                    "dsh_workers_stale", "dsh_workers_stale_threshold_sec",
                    "dsh_workers_stale_detail"):
            assert key in data, key
        # Stale detection must be observable: the threshold is published and the
        # detail list is always a list whose length matches the counter.
        assert data["dsh_workers_stale_threshold_sec"] == 20 * 60
        assert isinstance(data["dsh_workers_stale_detail"], list)
        assert len(data["dsh_workers_stale_detail"]) == data["dsh_workers_stale"]
        for row in data["dsh_workers_stale_detail"]:
            for key in ("name", "pid", "logp", "age_sec", "threshold_sec", "reason"):
                assert key in row, key
            assert row["reason"] in ("no_log", "age_exceeded")


def test_stop_all_status_assertion():
    """stop-all must publish phase=stopped/health=stopped and fail loudly
    instead of `|| true`-ing a broken write (a truncated file could still
    claim stopped)."""
    src = read("stop-all.sh")
    assert "status_rc" in src and '"health": "stopped"' in src, "no status assertion"
    assert not re.search(r'status\.json" \|\| true', src), "write errors are swallowed again"
    # Behavioural: extract the write + assert + install block and run it in a
    # temp root with a fake python3.  Probes are separate executables so this
    # test never depends on how `python3` is shadowed in $PATH.
    m = re.search(r"^status_tmp=.*?^mv -f .*?\n\}\n", src, re.S | re.M)
    assert m, "status block not found"
    block = "set -euo pipefail\nRUNTIME=$1\nROOT=$RUNTIME\n" + m.group(0)

    def shim(bin: Path, name: str, body: str) -> None:
        (bin / name).write_text("#!/bin/sh\n" + body)
        (bin / name).chmod(0o755)

    with tempfile.TemporaryDirectory(prefix="whale-stopall-") as tmp:
        ok = subprocess.run(["bash", "-c", block, "x", tmp], capture_output=True, text=True)
        assert ok.returncode == 0, ok.stderr[-400:]
        data = json.loads((Path(tmp) / "status.json").read_text())
        assert data["phase"] == "stopped" and data["health"] == "stopped", data
        assert not list(Path(tmp).glob(".status.json.stop-all.*")), "tmp file left behind"
        good = (Path(tmp) / "status.json").read_text()
        bin = Path(tmp) / "bin"
        bin.mkdir()
        env = dict(os.environ, PATH=f"{bin}:{os.environ.get('PATH', '')}")
        # 1) writer fails: exit 1, loud error, old status.json untouched.
        shim(bin, "python3", "exit 1\n")
        bad = subprocess.run(["bash", "-c", block, "x", tmp], env=env,
                             capture_output=True, text=True)
        assert bad.returncode == 1, (bad.returncode, bad.stderr[-400:])
        assert "status.json write failed" in bad.stderr, bad.stderr[-400:]
        assert (Path(tmp) / "status.json").read_text() == good
        # 2) writer succeeds but publishes the wrong phase: still exit 1.
        shim(bin, "python3", "echo '{\"phase\": \"running\"}'; exit 0\n")
        bad = subprocess.run(["bash", "-c", block, "x", tmp], env=env,
                             capture_output=True, text=True)
        assert bad.returncode == 1, (bad.returncode, bad.stdout[-400:])
        assert "not phase=stopped" in bad.stderr, bad.stderr[-400:]
        assert (Path(tmp) / "status.json").read_text() == good
        assert not list(Path(tmp).glob(".status.json.stop-all.*")), "tmp file left behind"


def test_status_rpm_stats_fallbacks():
    """rpm-stats.json absent / non-dict / missing fields must not crash or leak
    a stale number: approx_rpm -> null, counts -> 0, consumed_share -> 0.0."""
    cases = [
        # (name, file content or None, fields that legitimately differ)
        ("absent", None, {}),
        ("list", "[1, 2, 3]", {}),
        ("empty", "{}", {}),
        # A present-but-partial dict keeps the fields it does have; only the
        # missing ones fall back (received 4 with no persisted/duplicates).
        ("no-fields", '{"received_total": 4}', {"rpm_received": 4}),
    ]
    for name, text, expect in cases:
        with tempfile.TemporaryDirectory(prefix="whale-rpmstats-") as tmp:
            runtime = Path(tmp) / ".runtime"
            runtime.mkdir(parents=True, exist_ok=True)
            if text is not None:
                (runtime / "rpm-stats.json").write_text(text)
            env = dict(os.environ, WHALE_ROOT=tmp)
            env.pop("RUNTIME", None)
            # Isolate the two other inputs that feed these fields.
            env["RPM_ADVISORIES_PATH"] = str(Path(tmp) / "advisories.jsonl")
            env["RPM_RESPONSES_PATH"] = str(Path(tmp) / "responses.jsonl")
            proc = subprocess.run(
                [sys.executable, str(HERE / "write-status.py")], env=env,
                capture_output=True, text=True, timeout=60,
            )
            assert proc.returncode == 0, f"{name}: {proc.stderr[-400:]}"
            data = json.loads((runtime / "status.json").read_text())
            assert data["approx_rpm"] is None, (name, data["approx_rpm"])
            for key in ("rpm_usable", "rpm_persisted", "rpm_duplicates",
                        "rpm_discarded", "rpm_received", "rpm_reasoning_tokens"):
                want = expect.get(key, 0)
                assert data[key] == want, (name, key, data[key])
            assert data["rpm_consumed_share"] == 0.0, (name, data["rpm_consumed_share"])
            assert data["rpm_waste_share"] == 0.0, (name, data["rpm_waste_share"])
            assert data["target_rpm"] == 5000.0, (name, data["target_rpm"])
            assert data["rpm_reasoning_effort"] is None, (name, data["rpm_reasoning_effort"])


def main() -> int:
    test_supervisor_gate()
    print("PASS supervisor gate (shared peek + freshness fallback)")
    test_content_seen()
    print("PASS worker content check (bluff verdicts are released)")
    test_consumer_network_finding()
    print("PASS consumer: code findings need a location, play advice is claimable, slogans dropped")
    test_reasoning_guard()
    print("PASS reasoning_effort is always exactly none")
    test_worktree_guard()
    print("PASS worktree guard in sync-runtime/start-all")
    test_status_json()
    print("PASS write-status JSON")
    test_stop_all_status_assertion()
    print("PASS stop-all asserts status.json phase/health=stopped")
    test_status_rpm_stats_fallbacks()
    print("PASS write-status rpm-stats fallbacks (absent/non-dict/missing)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
