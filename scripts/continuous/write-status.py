#!/usr/bin/env python3
"""Atomic, subprocess-free status snapshot for the continuous run."""
import json
import os
import pathlib
import time

ROOT = pathlib.Path(os.environ.get("WHALE_ROOT", "/workspace/whale-town"))
R = ROOT / ".runtime"
W = R / "workers"

os.environ["TZ"] = "Asia/Tokyo"
try:
    time.tzset()
except Exception:
    pass


def alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except Exception:
        return False


def read_pid(p):
    try:
        return int((R / p).read_text().strip())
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
tskeep = None
dsh_n = 0
dsh_edit = 0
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
            if name.startswith("dsh-edit-"):
                dsh_edit += 1
        elif name == "rpm-hammer":
            hammer = pid
        elif name == "git-sync":
            gitp = pid
        elif name == "tailscale-keepalive":
            tskeep = pid

rpm = read_json(R / "rpm-stats.json")
now = int(time.time())
rpm_age = None
if isinstance(rpm.get("ts"), (int, float)):
    rpm_age = max(0, now - int(rpm["ts"]))

phase = "running"
day = time.strftime("%Y%m%d")
if int(day) >= 20261214:
    phase = "stopped_deadline"

local = time.strftime("%Y-%m-%dT%H:%M:%S%z")
cred_count = len(list((ROOT / "credentials").glob("*.json")))
mode_cfg = read_json(ROOT / "mingyue.json").get("mode", "live")
ts = read_json(R / "tailscale-status.json")
focus = R / "dsh-focus.md"
focus_age = None
if focus.exists():
    try:
        focus_age = max(0, now - int(focus.stat().st_mtime))
    except Exception:
        pass

healthy = bool(
    sup and alive(sup) and ming and alive(ming) and hammer and alive(hammer)
    and (rpm_age is None or rpm_age <= 30)
)
out = {
    "ok": healthy,
    "phase": phase,
    "health": "ok" if healthy else "degraded",
    "ts": now,
    "tz": "Asia/Tokyo",
    "local_time": local,
    "supervisor_pid": sup if sup and alive(sup) else None,
    "mingyue_pid": ming if ming and alive(ming) else None,
    "dsh_workers_alive": dsh_n,
    "dsh_edit_workers_alive": dsh_edit,
    "rpm_hammer_pid": hammer,
    "git_sync_pid": gitp,
    "tailscale_keepalive_pid": tskeep,
    "approx_rpm": rpm.get("approx_rpm"),
    "target_rpm": float(os.environ.get("RPM_TARGET", "5000")),
    "rpm_age_sec": rpm_age,
    "rpm_ok": rpm.get("ok"),
    "rpm_err": rpm.get("err"),
    "rpm_used_responses": rpm.get("used_responses"),
    "rpm_empty_responses": rpm.get("empty_responses"),
    "rpm_unique_outputs": rpm.get("unique_outputs"),
    "rpm_stop_share": rpm.get("finish_stop_share"),
    "rpm_length_share": rpm.get("finish_length_share"),
    "rpm_focus_age_sec": focus_age,
    "tailscale_online": ts.get("online"),
    "tailscale_backend": ts.get("backend_state"),
    "mode": f"{mode_cfg}+dsh+rpm",
    "deadline": "2026-12-13 Asia/Tokyo",
    "credentials": f"{cred_count}-loaded" if cred_count else "none",
}
tmp = R / "status.json.tmp"
tmp.write_text(json.dumps(out, ensure_ascii=False) + "\n")
os.replace(tmp, R / "status.json")
print(json.dumps(out))
