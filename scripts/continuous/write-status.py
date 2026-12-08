#!/usr/bin/env python3
import json, os, time, pathlib
R = pathlib.Path('/workspace/whale-town/.runtime')
W = R / 'workers'

def alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except Exception:
        return False

def read_pid(p):
    try:
        return int((R/p).read_text().strip())
    except Exception:
        return None

sup = read_pid('supervisor.pid')
ming = read_pid('mingyue.pid')
hammer = None
gitp = None
dsh_n = 0
if W.exists():
    for f in W.glob('*.pid'):
        try:
            pid = int(f.read_text().strip())
        except Exception:
            continue
        if not alive(pid):
            continue
        name = f.stem
        if name.startswith('dsh-'):
            dsh_n += 1
        elif name == 'rpm-hammer':
            hammer = pid
        elif name == 'git-sync':
            gitp = pid

rpm = None
try:
    rpm = json.loads((R/'rpm-stats.json').read_text()).get('approx_rpm')
except Exception:
    pass

phase = 'running'
# Asia/Tokyo date
import subprocess
day = subprocess.check_output(['date','+%Y%m%d'], env={**os.environ,'TZ':'Asia/Tokyo'}).decode().strip()
if int(day) >= 20261214:
    phase = 'stopped_deadline'

local = subprocess.check_output(['date','-Is'], env={**os.environ,'TZ':'Asia/Tokyo'}).decode().strip()
cred_count = len(list(pathlib.Path('/workspace/whale-town/credentials').glob('*.json')))
mode_cfg = 'live'
try:
    mode_cfg = json.loads(pathlib.Path('/workspace/whale-town/mingyue.json').read_text()).get('mode','live')
except Exception:
    pass
mode = f"{mode_cfg}+dsh+rpm"
creds = f"{cred_count}-loaded" if cred_count else 'none'
out = {
  'ok': True,
  'phase': phase,
  'ts': int(time.time()),
  'tz': 'Asia/Tokyo',
  'local_time': local,
  'supervisor_pid': sup if sup and alive(sup) else None,
  'mingyue_pid': ming if ming and alive(ming) else None,
  'dsh_workers_alive': dsh_n,
  'rpm_hammer_pid': hammer,
  'git_sync_pid': gitp,
  'approx_rpm': rpm,
  'target_rpm': float(os.environ.get('RPM_TARGET','5000')),
  'mode': mode,
  'deadline': '2026-12-13 Asia/Tokyo',
  'credentials': creds,
}
(R/'status.json').write_text(json.dumps(out, ensure_ascii=False)+'\n')
print(json.dumps(out))
