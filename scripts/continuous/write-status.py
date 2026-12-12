#!/usr/bin/env python3
import json, os, re, sys, time, pathlib
from datetime import datetime, timedelta, timezone

ROOT = pathlib.Path(os.environ.get('WHALE_ROOT') or '/workspace/whale-town')
R = pathlib.Path(os.environ.get('RUNTIME') or (ROOT / '.runtime'))
W = R / 'workers'
JST = timezone(timedelta(hours=9))


def read_pid(p):
    try:
        return int((R / p).read_text().strip())
    except Exception:
        return None


def pid_alive(pid):
    if not pid:
        return False
    try:
        os.kill(int(pid), 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return pathlib.Path(f'/proc/{int(pid)}').exists()
    except Exception:
        return False


def pid_matches(pid, marker):
    # 空 marker 或空 cmdline 时 `marker in cmd` 恒为 True（'' in '' 为真），会误判存活。
    if not marker or not pid_alive(pid):
        return False
    try:
        raw = pathlib.Path(f'/proc/{int(pid)}/cmdline').read_bytes()
        cmd = raw.replace(b'\0', b' ').decode('utf-8', 'replace')
    except Exception:
        return False
    if not cmd.strip():
        return False
    return marker in cmd


def file_age(path):
    try:
        return max(0, int(time.time() - path.stat().st_mtime))
    except Exception:
        return None


def proc_age(pid):
    # 先读 uptime 再读 stat，避免跨读取窗口把复用 PID 的 starttime 错配到更早的 uptime。
    try:
        hz = os.sysconf('SC_CLK_TCK')
        uptime = float(pathlib.Path('/proc/uptime').read_text().split()[0])
        data = pathlib.Path(f'/proc/{int(pid)}/stat').read_text()
        after = data.rsplit(')', 1)[1].strip().split()
        start_ticks = int(after[19])  # field 22: starttime
        age = uptime - start_ticks / hz
        if age < 0:
            raise ValueError('starttime newer than uptime')
        return int(age)
    except Exception:
        return None


def first_num(data, keys, default=None):
    if not isinstance(data, dict):
        return default
    for key in keys:
        if key in data and data[key] is not None:
            try:
                return float(data[key])
            except (TypeError, ValueError):
                continue
    return default


def as_count(value):
    if value is None:
        return 0
    return int(value) if float(value).is_integer() else round(value, 2)


def insights_unique():
    p = R / 'rpm-insights.json'
    try:
        data = json.loads(p.read_text())
    except Exception:
        return 0
    items = data.get('top') if isinstance(data, dict) else data
    if not isinstance(items, list):
        return 0
    seen = set()
    for item in items:
        if isinstance(item, dict):
            text = item.get('text')
        elif isinstance(item, str):
            text = item
        else:
            text = None
        if isinstance(text, str):
            norm = ' '.join(text.split())
            if norm:
                seen.add(norm)
    if not seen and isinstance(data, dict):
        u = data.get('unique')
        if isinstance(u, int):
            return u
    return len(seen)


def dsh_log_for(pid, name):
    try:
        raw = pathlib.Path(f'/proc/{int(pid)}/cmdline').read_bytes()
        cmd = raw.replace(b'\0', b' ').decode('utf-8', 'replace')
        m = re.search(r'dsh-worker-loop\.sh\s+(\S+)', cmd)
        if m:
            return R / 'logs' / f'dsh-worker-{m.group(1)}.log'
    except Exception:
        pass
    if name.startswith('dsh-analyze-'):
        return R / 'logs' / f'dsh-worker-a{name.rsplit("-", 1)[-1]}.log'
    if name.startswith('dsh-edit-'):
        return R / 'logs' / f'dsh-worker-e{name.rsplit("-", 1)[-1]}.log'
    return None


sup = read_pid('supervisor.pid')
ming = read_pid('mingyue.pid')
hammer = None
gitp = None
dsh_n = 0
dsh_stale = 0
# Per-worker detail for the stale counter: the count alone cannot tell *which*
# worker stopped writing or *why* (no log file vs. an old one).
dsh_stale_threshold_sec = 20 * 60
dsh_stale_workers = []
if W.exists():
    for f in W.glob('*.pid'):
        try:
            pid = int(f.read_text().strip())
        except Exception:
            continue
        if not pid_alive(pid):
            continue
        name = f.stem
        if name.startswith('dsh-'):
            if not pid_matches(pid, 'dsh-worker-loop.sh'):
                continue
            dsh_n += 1
            logp = dsh_log_for(pid, name)
            age = file_age(logp) if logp else None
            if age is None or age > dsh_stale_threshold_sec:
                dsh_stale += 1
                try:
                    logp_rel = str(logp.relative_to(R.parent)) if logp else None
                except ValueError:
                    logp_rel = str(logp)
                dsh_stale_workers.append({
                    'name': name,
                    'pid': pid,
                    'logp': logp_rel,
                    'age_sec': age,
                    'threshold_sec': dsh_stale_threshold_sec,
                    # age_sec None means no log file could be resolved at all.
                    'reason': 'no_log' if age is None else 'age_exceeded',
                })
        elif name == 'rpm-hammer':
            if pid_matches(pid, 'rpm-hammer.py'):
                hammer = pid
        elif name == 'git-sync':
            if pid_matches(pid, 'git-sync-loop.sh'):
                gitp = pid

try:
    rpm_stats = json.loads((R / 'rpm-stats.json').read_text())
    if not isinstance(rpm_stats, dict):
        rpm_stats = {}
except Exception:
    rpm_stats = {}


def parse_rpm_stats(snapshot):
    """Derive the rpm/usable/waste fields from one immutable stats snapshot.

    The caller passes a dict copy so every first_num() below reads the same
    values even if the hammer replaces rpm-stats.json mid-run (read once).
    """
    rpm_stats = snapshot if isinstance(snapshot, dict) else {}
    rpm = rpm_stats.get('approx_rpm')

    # Key names must match build_stats_payload() in rpm-hammer.py exactly; the
    # older aliases are kept last so an older stats file still reads.
    used = first_num(rpm_stats, ('useful', 'used_responses'))
    ok = first_num(rpm_stats, ('ok',))
    err = first_num(rpm_stats, ('err',))
    unique_outputs = first_num(rpm_stats, ('unique', 'unique_outputs'))
    discarded = first_num(rpm_stats, ('discarded', 'discarded_responses'))
    empty = first_num(rpm_stats, ('empty', 'empty_responses', 'empty_content'))
    length_share = first_num(rpm_stats, ('finish_length_share',))
    if length_share is None:
        stop_share = first_num(rpm_stats, ('finish_stop_share',))
        if stop_share is not None:
            length_share = max(0.0, 1.0 - stop_share)
        # stdout is the JSON payload (callers redirect it to /dev/null); note the
        # inferred waste share on stderr so a missing rpm_stats key is visible.
        print('write-status: rpm_stats lacks finish_length_share, '
              'inferring waste share from finish_stop_share', file=sys.stderr)

    usable_value = used
    if usable_value is None:
        usable_value = ok
    if usable_value is None:
        usable_value = unique_outputs
    if usable_value is None:
        usable_value = rpm
    rpm_usable = as_count(usable_value)

    waste = None
    if used is not None and discarded is not None and used + discarded > 0:
        waste = discarded / (used + discarded)
    elif empty is not None and ok is not None and ok > 0:
        waste = empty / ok
    elif length_share is not None:
        waste = length_share
    elif err is not None and ok is not None and ok + err > 0:
        waste = err / (ok + err)
    if waste is None:
        waste = 0.0
    if err is not None and ok is not None and ok + err > 0:
        waste = max(waste, err / (ok + err))
    rpm_waste_share = round(max(0.0, min(1.0, waste)), 4)
    return rpm, rpm_usable, rpm_waste_share


# One copy: the hammer swaps the file atomically, but a second read (or a
# dict mutated in place) would let approx_rpm and the counts disagree.
rpm_stats = dict(rpm_stats)
rpm, rpm_usable, rpm_waste_share = parse_rpm_stats(rpm_stats)


def advisories_on_disk():
    """Count usable answers in the hammer's durable work queue."""
    path = pathlib.Path(os.environ.get('RPM_ADVISORIES_PATH')
                        or (ROOT / 'state' / 'rpm' / 'advisories.jsonl'))
    try:
        with path.open('rb') as fh:
            return sum(1 for line in fh if line.strip())
    except Exception:
        return None


advisories = first_num(rpm_stats, ('advisories', 'advisories_unique'))
if not advisories:
    # 'advisories_written' is in-memory (resets on restart), so only trust it
    # above the on-disk count, which survives restarts.
    written = first_num(rpm_stats, ('advisories_written',), 0)
    on_disk = advisories_on_disk() or 0
    advisories = max(written or 0, on_disk)
rpm_insights_unique = int(advisories) if advisories else insights_unique()

target_rpm = first_num(rpm_stats, ('target_rpm',), 5000.0)

# End-to-end consumption: did any answer reach a durable, reused place?
persisted = first_num(rpm_stats, ('persisted',), 0)
duplicates = first_num(rpm_stats, ('discarded_duplicate',), 0)
discarded_n = first_num(rpm_stats, ('discarded',), 0)
received_n = first_num(rpm_stats, ('received_total',), 0)
paused_file = R / 'RPM_PAUSED'
paused = paused_file.exists() or str(os.environ.get('RPM_PAUSED', '')).lower() in (
    '1', 'true', 'yes', 'on')
reasoning_effort = rpm_stats.get('reasoning_effort')
reasoning_tokens = first_num(rpm_stats, ('reasoning_tokens',), 0)


def responses_rows():
    """Newest persisted CodeFlow answers (state/rpm/responses.jsonl)."""
    path = pathlib.Path(os.environ.get('RPM_RESPONSES_PATH') or (ROOT / 'state' / 'rpm' / 'responses.jsonl'))
    try:
        size = path.stat().st_size
        with path.open('rb') as fh:
            fh.seek(max(0, size - 65536))
            tail = fh.read().decode('utf-8', 'replace')
    except Exception:
        return None, 0
    rows = []
    for line in tail.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except Exception:
            continue
        if isinstance(row, dict) and row.get('content'):
            rows.append(row)
    return (rows[-3:] if rows else []), size


resp_rows, resp_bytes = responses_rows()
section_dir = W / 'sections'
section_files = len(list(section_dir.glob('*.md'))) if section_dir.exists() else 0
task_files = list(W.glob('dsh-worker-*.task'))
try:
    board = json.loads((R / 'taskboard.json').read_text())
    # The consumer closes board rows by rewriting the board *without*
    # `pending` (closed rows land in `done`), so a pending-only count always
    # read 0 and hid the real backlog.
    board_pending = (len(board.get('pending') or []) if isinstance(board, dict) else 0)
except Exception:
    board_pending = 0
task_age = min(
    (file_age(p) for p in task_files if file_age(p) is not None), default=None)

now_dt = datetime.now(JST)
day = int(now_dt.strftime('%Y%m%d'))
phase = 'stopped_deadline' if day >= 20261214 else 'running'
local = now_dt.isoformat(timespec='seconds')

# Only real credential files; `*.secrets.json` / backups were counted as
# "loaded" credentials (dashboard showed 2-loaded with a single key).
cred_count = len([
    p for p in (ROOT / 'credentials').glob('*.json')
    if 'secret' not in p.name.lower() and not p.name.endswith('.bak')
])
mode_cfg = 'live'
try:
    mode_cfg = json.loads((ROOT / 'mingyue.json').read_text()).get('mode', 'live')
except Exception:
    pass
mode = f"{mode_cfg}+dsh+rpm"
creds = f"{cred_count}-loaded" if cred_count else 'none'

focus_path = None
focus_age = None
# Prefer the freshest of the two focus copies the hammer publishes.
focus_candidates = [p for p in (R / 'rpm' / 'optimization.md', R / 'dsh-focus.md') if p.exists()]
if focus_candidates:
    newest = max(focus_candidates, key=lambda p: p.stat().st_mtime)
    focus_path = str(newest.relative_to(R.parent))
    focus_age = file_age(newest)

ts_pid = read_pid('workers/tailscale-keepalive.pid')

out = {
    'ok': True,
    'phase': phase,
    'ts': int(time.time()),
    'tz': 'Asia/Tokyo',
    'local_time': local,
    'supervisor_pid': sup if pid_matches(sup, 'supervisor.sh') else None,
    'mingyue_pid': ming if pid_matches(ming, 'target/release/mingyue') else None,
    'dsh_workers_alive': dsh_n,
    'dsh_workers_stale': dsh_stale,
    'dsh_workers_stale_threshold_sec': dsh_stale_threshold_sec,
    'dsh_workers_stale_detail': dsh_stale_workers,
    'rpm_hammer_pid': hammer,
    'git_sync_pid': gitp,
    'git_sync_alive': bool(gitp),
    'git_sync_age_sec': file_age(R / 'logs' / 'git-sync.log'),
    'tailscale_keepalive_alive': bool(pid_matches(ts_pid, 'tailscale-keepalive.sh')),
    'supervisor_age_sec': proc_age(sup) if pid_matches(sup, 'supervisor.sh') else None,
    'approx_rpm': rpm,
    'rpm_usable': rpm_usable,
    'rpm_waste_share': rpm_waste_share,
    'rpm_insights_unique': rpm_insights_unique,
    'target_rpm': target_rpm,
    'focus_path': focus_path,
    'rpm_paused': paused,
    'rpm_reasoning_effort': reasoning_effort,
    'rpm_reasoning_tokens': as_count(reasoning_tokens),
    'rpm_persisted': as_count(persisted),
    'rpm_duplicates': as_count(duplicates),
    'rpm_discarded': as_count(discarded_n),
    'rpm_received': as_count(received_n),
    'rpm_consumed_share': round(
        min(1.0, (as_count(persisted) + as_count(duplicates)) / max(1, as_count(received_n))), 4),
    'rpm_responses_bytes': resp_bytes,
    'rpm_responses_newest': [
        {'tag': r.get('tag'), 'content': str(r.get('content'))[:200]}
        for r in (resp_rows or [])
    ],
    'worker_sections': section_files,
    'worker_task_age_sec': task_age,
    'taskboard_pending': board_pending,
    'focus_age_sec': focus_age,
    'mode': mode,
    'deadline': '2026-12-13 Asia/Tokyo',
    'credentials': creds,
}

# A fresh runtime (first start, relocated WHALE_ROOT) must not crash status.
try:
    R.mkdir(parents=True, exist_ok=True)
except OSError:
    pass
tmp = R / f'.status.json.tmp.{os.getpid()}'
try:
    tmp.write_text(json.dumps(out, ensure_ascii=False) + '\n')
    os.replace(tmp, R / 'status.json')
except Exception:
    try:
        tmp.unlink()
    except Exception:
        pass
    raise
print(json.dumps(out))
