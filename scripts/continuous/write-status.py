#!/usr/bin/env python3
"""Write an atomic .runtime/status.json with process + waste-control telemetry."""
from __future__ import annotations

import json
import os
import pathlib
import subprocess
import time

ROOT = pathlib.Path(os.environ.get("WHALE_ROOT", "/workspace/whale-town"))
R = ROOT / ".runtime"
W = R / "workers"


def alive(pid) -> bool:
    try:
        os.kill(int(pid), 0)
        return True
    except Exception:
        return False


def read_pid(name):
    try:
        return int((R / name).read_text().strip())
    except Exception:
        return None


def read_json(path):
    try:
        return json.loads(path.read_text())
    except Exception:
        return {}


sup = read_pid("supervisor.pid")
ming = read_pid("mingyue.pid")
hammer = None
gitp = None
tailp = None
dsh_n = 0
if W.exists():
    for f in W.glob("*.pid"):
        try:
            pid = int(f.read_text().strip())
        except Exception:
            continue
        if not alive(pid):
            continue
        name = f.stem
        if name.startswith("dsh-"):
            dsh_n += 1
        elif name == "rpm-hammer":
            hammer = pid
        elif name == "git-sync":
            gitp = pid
        elif name == "tailscale-keepalive":
            tailp = pid

rpm_stats = read_json(R / "rpm-stats.json")
rpm = rpm_stats.get("approx_rpm")
rpm_age = None
if rpm_stats.get("ts"):
    rpm_age = max(0, int(time.time()) - int(rpm_stats["ts"]))

advisories = read_json(R / "rpm" / "advisories.json")
playbook = R.parent / "state" / "mingyue" / "playbook.md"
optimization = R / "rpm" / "optimization.md"

try:
    local = subprocess.check_output(
        ["date", "-Is"], env={**os.environ, "TZ": "Asia/Tokyo"}
    ).decode().strip()
    day = subprocess.check_output(
        ["date", "+%Y%m%d"], env={**os.environ, "TZ": "Asia/Tokyo"}
    ).decode().strip()
except Exception:
    local = ""
    day = "00000000"

phase = "stopped_deadline" if int(day) >= 20261214 else "running"
cred_count = len(list((ROOT / "credentials").glob("*.json")))
mode_cfg = read_json(ROOT / "mingyue.json").get("mode", "live")

git_head = None
git_dirty = None
try:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_CONFIG_")}
    git_head = subprocess.check_output(
        ["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, env=env, timeout=3
    ).decode().strip()
    git_dirty = len(
        subprocess.check_output(
            ["git", "status", "--porcelain"], cwd=ROOT, env=env, timeout=5
        ).decode().splitlines()
    )
except Exception:
    pass

expected = int(os.environ.get("DSH_ANALYZE_WORKERS", "3")) + int(
    os.environ.get("DSH_EDIT_WORKERS", "2")
)

out = {
    "ok": True,
    "phase": phase,
    "ts": int(time.time()),
    "tz": "Asia/Tokyo",
    "local_time": local,
    "supervisor_pid": sup if sup and alive(sup) else None,
    "mingyue_pid": ming if ming and alive(ming) else None,
    "dsh_workers_alive": dsh_n,
    "dsh_workers_expected": expected,
    "rpm_hammer_pid": hammer,
    "git_sync_pid": gitp,
    "tailscale_keepalive_pid": tailp,
    "approx_rpm": rpm,
    "rpm_age_sec": rpm_age,
    "target_rpm": float(os.environ.get("RPM_TARGET", "5000")),
    "rpm_finish_stop_share": rpm_stats.get("finish_stop_share"),
    "rpm_finish_length_share": rpm_stats.get("finish_length_share"),
    "rpm_useful_share": rpm_stats.get("useful_share"),
    "rpm_empty_content": rpm_stats.get("empty_content"),
    "rpm_retried": rpm_stats.get("retried"),
    "rpm_http_429": rpm_stats.get("http_429"),
    "rpm_reasoning_effort": rpm_stats.get("reasoning_effort"),
    "rpm_advisories_unique": rpm_stats.get("advisories_unique")
    or advisories.get("advisories_unique"),
    "rpm_advisories_published": rpm_stats.get("advisories_published"),
    "playbook_present": playbook.is_file(),
    "optimization_present": optimization.is_file(),
    "mode": f"{mode_cfg}+dsh+rpm",
    "deadline": "2026-12-13 Asia/Tokyo",
    "credentials": f"{cred_count}-loaded" if cred_count else "none",
    "git_head": git_head,
    "git_dirty": git_dirty,
}
tmp = R / "status.json.tmp"
tmp.write_text(json.dumps(out, ensure_ascii=False) + "\n")
os.replace(tmp, R / "status.json")
print(json.dumps(out, ensure_ascii=False))
