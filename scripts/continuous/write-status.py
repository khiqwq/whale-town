#!/usr/bin/env python3
"""Atomically write .runtime/status.json: the single health snapshot for humans/Whale.

Design rules:
- Never fail: any individual probe error degrades one field, never the whole write.
- Never hang: every subprocess / network probe has a hard timeout and the whole
  run is capped (~15s) by a deadline; slow probes are skipped once it is blown.
- Stdlib only, no third-party deps.

Env overrides:
- WHALE_ROOT       repo root (default /workspace/whale-town)
- WHALE_RPM_STATS  rpm stats JSON path (default <root>/.runtime/rpm-stats.json)
- RPM_PAUSED       when "1" the RPM hammer is reported as paused (file .runtime/RPM_PAUSED too)
- DSH_ANALYZE_WORKERS / DSH_EDIT_WORKERS  expected worker counts (defaults 6 / 2)
"""
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timedelta, timezone

ROOT = pathlib.Path(os.environ.get('WHALE_ROOT') or '/workspace/whale-town')
R = ROOT / '.runtime'
W = R / 'workers'
JST = timezone(timedelta(hours=9))
DEADLINE = '2026-12-13 Asia/Tokyo'
DEADLINE_YMD = 20261214

DEFAULT_TARGET_RPM = 100000.0
DSH_STALE_SEC = 20 * 60
HTTP_TIMEOUT = 3.0
TS_TIMEOUT = 5.0
MAX_WORKER_DETAILS = 10
RUN_BUDGET_SEC = 15.0  # hard cap for the whole run

T0 = time.monotonic()


def elapsed():
    return time.monotonic() - T0


def remaining():
    return RUN_BUDGET_SEC - elapsed()


def env_int(name, default):
    try:
        return max(0, int(str(os.environ.get(name, default)).strip()))
    except Exception:
        return default


# ---------------------------------------------------------------- pid helpers
def read_pid(p):
    """Read a PID file. Accepts absolute paths or paths relative to .runtime."""
    try:
        path = pathlib.Path(p)
        if not path.is_absolute():
            path = R / path
        raw = path.read_text(errors='replace').strip()
        m = re.search(r'\d+', raw)
        return int(m.group(0)) if m else None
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


def _cmdline(pid):
    try:
        raw = pathlib.Path(f'/proc/{int(pid)}/cmdline').read_bytes()
        return raw.replace(b'\0', b' ').decode('utf-8', 'replace')
    except Exception:
        return ''


def pid_matches(pid, marker):
    if not pid_alive(pid):
        return False
    cmd = _cmdline(pid)
    return marker in cmd if cmd else False


def file_age(path):
    try:
        return max(0, int(time.time() - pathlib.Path(path).stat().st_mtime))
    except Exception:
        return None


def read_text_capped(path, limit=64 * 1024):
    try:
        with open(path, 'rb') as fh:
            return fh.read(limit).decode('utf-8', 'replace')
    except Exception:
        return ''


def proc_age(pid):
    try:
        data = pathlib.Path(f'/proc/{int(pid)}/stat').read_text()
        after = data.rsplit(')', 1)[1].strip().split()
        start_ticks = int(after[19])  # field 22: starttime
        uptime = float(pathlib.Path('/proc/uptime').read_text().split()[0])
        hz = os.sysconf('SC_CLK_TCK')
        return max(0, int(uptime - start_ticks / hz))
    except Exception:
        return None


# ---------------------------------------------------------------- numeric helpers
def num(data, keys, default=None):
    """First present, numeric value among keys (accepts int/float/str)."""
    if not isinstance(data, dict):
        return default
    if isinstance(keys, str):
        keys = (keys,)
    for key in keys:
        if key in data and data[key] is not None:
            try:
                return float(data[key])
            except (TypeError, ValueError):
                continue
    return default


def count(value):
    if value is None:
        return None
    try:
        v = float(value)
    except (TypeError, ValueError):
        return None
    return int(v) if v.is_integer() else round(v, 2)


def ratio(value):
    if value is None:
        return None
    try:
        return round(max(0.0, min(1.0, float(value))), 4)
    except (TypeError, ValueError):
        return None


def round4(value):
    try:
        return round(float(value), 4)
    except (TypeError, ValueError):
        return None


# ---------------------------------------------------------------- probes
def run_cmd(argv, timeout):
    """Run argv with a hard timeout; returns stdout text or None. Never raises."""
    if timeout <= 0:
        return None
    try:
        res = subprocess.run(
            argv,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            stdin=subprocess.DEVNULL,
            timeout=timeout,
            check=False,
        )
        if res.returncode != 0:
            return None
        return res.stdout.decode('utf-8', 'replace')
    except Exception:
        return None


def tailscale_state():
    """(backend_state, serve_8787) — cheap, defensive, each call hard-timed."""
    backend = None
    serve_8787 = None
    budget = max(0.0, min(TS_TIMEOUT, remaining() - HTTP_TIMEOUT - 2.0))
    out = run_cmd(['tailscale', 'status', '--json'], budget)
    if out:
        try:
            data = json.loads(out)
            if isinstance(data, dict):
                bs = data.get('BackendState')
                backend = bs if isinstance(bs, str) else None
        except Exception:
            pass
    budget = max(0.0, min(TS_TIMEOUT, remaining() - HTTP_TIMEOUT - 1.0))
    out = run_cmd(['tailscale', 'serve', 'status'], budget)
    if out is not None:
        serve_8787 = '8787' in out
    return backend, serve_8787


def mingyue_http_ok():
    try:
        req = urllib.request.Request('http://127.0.0.1:8787/', method='GET')
        with urllib.request.urlopen(req, timeout=min(HTTP_TIMEOUT, max(0.5, remaining() - 1.0))) as resp:
            resp.read(256)
            return True
    except Exception:
        return False


def accounts_loaded():
    """Count credentials/*.json (names only, never contents) and, if that is 0,
    count top-level entries of state/mingyue/accounts.json (never printed)."""
    n = 0
    try:
        n = sum(1 for p in (ROOT / 'credentials').glob('*.json') if p.is_file())
    except Exception:
        n = 0
    if n > 0:
        return n
    try:
        with open(ROOT / 'state' / 'mingyue' / 'accounts.json', 'rb') as fh:
            data = json.loads(fh.read(4 * 1024 * 1024).decode('utf-8', 'replace'))
        if isinstance(data, dict):
            items = data.get('items') if isinstance(data.get('items'), (list, dict)) else None
            if items is not None:
                return len(items)
            return len(data)
        if isinstance(data, list):
            return len(data)
    except Exception:
        pass
    return 0


def mingyue_mode():
    try:
        data = json.loads((ROOT / 'mingyue.json').read_text())
        if isinstance(data, dict) and isinstance(data.get('mode'), str):
            return data['mode']
    except Exception:
        pass
    return 'live'


def worker_log_path(wid):
    """Map a worker id (a0/e1/dsh-analyze-0/...) to its log file."""
    wid = str(wid)
    candidates = [R / 'logs' / f'dsh-worker-{wid}.log', R / 'logs' / f'{wid}.log']
    m = re.match(r'^dsh-(analyze|edit)-(\d+)$', wid)
    if m:
        tag = 'a' if m.group(1) == 'analyze' else 'e'
        candidates.append(R / 'logs' / f'dsh-worker-{tag}{m.group(2)}.log')
    for cand in candidates:
        if cand.exists():
            return cand
    return candidates[0]


def dsh_workers():
    """Scan workers/*.pid. Returns alive count, stale count, expected, per-worker ages."""
    alive = 0
    stale = 0
    details = {}
    expected = env_int('DSH_ANALYZE_WORKERS', 6) + env_int('DSH_EDIT_WORKERS', 2)
    try:
        pid_files = sorted(W.glob('*.pid')) if W.exists() else []
    except Exception:
        pid_files = []
    for f in pid_files:
        try:
            name = f.stem
            if not name.startswith('dsh-'):
                continue
            pid = read_pid(f)
            if not pid_alive(pid):
                continue
            if not pid_matches(pid, 'dsh-worker-loop.sh'):
                continue
            alive += 1
            m = re.search(r'dsh-worker-loop\.sh\s+(\S+)', _cmdline(pid))
            wid = m.group(1) if m else name[len('dsh-'):]
            age = file_age(worker_log_path(wid))
            if age is None or age > DSH_STALE_SEC:
                stale += 1
            if len(details) < MAX_WORKER_DETAILS:
                details[wid] = age
        except Exception:
            continue
    return alive, stale, expected, details


# ---------------------------------------------------------------- rpm section
def rpm_section():
    out = {
        'rpm_usable': 0,
        'rpm_waste_share': 0.0,
        'rpm_insights_unique': 0,
        'rpm_persisted': None,
        'rpm_discarded': None,
        'rpm_discarded_empty': None,
        'rpm_discarded_finish': None,
        'rpm_discarded_duplicate': None,
        'rpm_discarded_cap': None,
        'rpm_persist_errors': None,
        'rpm_attempt_rpm': None,
        'rpm_useful_rpm': None,
        'rpm_useful_share': None,
        'rpm_avg_latency_sec': None,
        'rpm_finish_reason': None,
        'finish_stop_share': None,
        'finish_length_share': None,
        'rpm_reasoning_tokens': None,
        'rpm_reasoning_content_responses': None,
        'rpm_http_429': None,
        'rpm_http_5xx': None,
        'rpm_reconnects': None,
        'rpm_retries': None,
        'rpm_last_error': None,
        'rpm_responses_bytes': None,
        'rpm_stats_age_sec': None,
        'approx_rpm': None,
        'target_rpm': DEFAULT_TARGET_RPM,
        'mode': None,
        'reasoning_effort': None,
        'max_tokens': None,
        'concurrency': None,
        'model': None,
        'rpm_stats_paused': None,
    }
    stats_path = pathlib.Path(
        os.environ.get('WHALE_RPM_STATS') or os.environ.get('RPM_STATS_PATH')
        or (R / 'rpm-stats.json')
    )
    if not stats_path.is_absolute():
        stats_path = R / stats_path
    s = {}
    try:
        data = json.loads(stats_path.read_text())
        if isinstance(data, dict):
            s = data
    except Exception:
        s = {}

    ok = num(s, 'ok')
    err = num(s, 'err')
    empty = num(s, 'empty')
    discarded = num(s, 'discarded')
    if discarded is None and ok is not None:
        persisted_for_discard = num(s, 'persisted')
        if persisted_for_discard is not None:
            discarded = max(0.0, ok - persisted_for_discard)
        else:
            discarded = (num(s, 'discarded_empty', 0) or 0) + (num(s, 'discarded_finish', 0) or 0) \
                + (num(s, 'discarded_duplicate', 0) or 0) + (num(s, 'discarded_cap', 0) or 0) \
                + (num(s, 'persist_errors', 0) or 0)
    persisted = num(s, 'persisted')
    if persisted is None and ok is not None and discarded is not None:
        persisted = max(0.0, ok - discarded)

    # usable: prefer the hammer's own "usable" counter; fall back to ok/unique.
    usable = num(s, ('usable', 'usable_rpm', 'rpm_usable'))
    if usable is None:
        usable = ok
    if usable is None:
        usable = num(s, ('unique', 'unique_insights', 'unique_outputs'))
    out['rpm_usable'] = count(usable) if usable is not None else 0

    # waste: verbatim when the hammer reports it; otherwise derive (never max()).
    waste = ratio(num(s, 'waste_share'))
    if waste is None:
        if ok is not None and discarded is not None and ok + discarded > 0:
            waste = ratio(discarded / (ok + discarded))
        elif empty is not None and ok is not None and ok > 0:
            waste = ratio(empty / ok)
        elif err is not None and ok is not None and ok + err > 0:
            waste = ratio(err / (ok + err))
        else:
            waste = 0.0
    out['rpm_waste_share'] = waste

    out['rpm_persisted'] = count(persisted)
    out['rpm_discarded'] = count(discarded)
    for key, src in (
        ('rpm_discarded_empty', 'discarded_empty'),
        ('rpm_discarded_finish', 'discarded_finish'),
        ('rpm_discarded_duplicate', 'discarded_duplicate'),
        ('rpm_discarded_cap', 'discarded_cap'),
        ('rpm_persist_errors', 'persist_errors'),
        ('rpm_reasoning_tokens', 'reasoning_tokens'),
        ('rpm_reasoning_content_responses', 'reasoning_content_responses'),
        ('rpm_http_429', 'http_429'),
        ('rpm_http_5xx', 'http_5xx'),
        ('rpm_reconnects', 'reconnects'),
        ('rpm_retries', 'retries'),
        ('rpm_responses_bytes', 'responses_bytes'),
    ):
        out[key] = count(num(s, src))
    out['rpm_attempt_rpm'] = round4(num(s, 'attempt_rpm'))
    out['rpm_useful_rpm'] = round4(num(s, 'usable_rpm'))
    out['rpm_useful_share'] = ratio(num(s, 'rpm_useful_share'))
    out['rpm_avg_latency_sec'] = round4(num(s, 'avg_latency_sec'))
    fr = s.get('finish_reason')
    out['rpm_finish_reason'] = fr if isinstance(fr, dict) else None

    stop_share = ratio(num(s, 'finish_stop_share'))
    length_share = ratio(num(s, 'finish_length_share'))
    if length_share is None and stop_share is not None:
        length_share = ratio(1.0 - stop_share)
    out['finish_stop_share'] = stop_share
    out['finish_length_share'] = length_share

    last_error = s.get('last_error')
    out['rpm_last_error'] = last_error if isinstance(last_error, str) and last_error else None

    approx = num(s, 'approx_rpm')
    if approx is None:
        approx = out['rpm_usable'] if isinstance(out['rpm_usable'], int) else None
    out['approx_rpm'] = count(approx)

    target = num(s, 'target_rpm')
    if target is None or target <= 0:
        target = num(s, 'target')
    out['target_rpm'] = float(target) if target and target > 0 else DEFAULT_TARGET_RPM

    for key, src in (
        ('mode', 'mode'),
        ('reasoning_effort', 'reasoning_effort'),
        ('model', 'model'),
    ):
        v = s.get(src)
        out[key] = v if isinstance(v, str) and v else None
    out['max_tokens'] = count(num(s, 'max_tokens'))
    out['concurrency'] = count(num(s, 'concurrency'))
    paused = s.get('paused')
    out['rpm_stats_paused'] = paused if isinstance(paused, bool) else None

    out['rpm_stats_age_sec'] = file_age(stats_path)
    out['rpm_insights_unique'] = insights_unique()
    return out


def insights_unique():
    try:
        data = json.loads((R / 'rpm-insights.json').read_text())
    except Exception:
        return 0
    if isinstance(data, dict) and isinstance(data.get('unique'), int):
        return data['unique']
    items = data.get('top') if isinstance(data, dict) else data
    if not isinstance(items, list):
        return 0
    seen = set()
    for item in items:
        text = item.get('text') if isinstance(item, dict) else item
        if isinstance(text, str):
            norm = ' '.join(text.split())
            if norm:
                seen.add(norm)
    return len(seen)


# ---------------------------------------------------------------- main
def safe(fn, *args, default=None):
    try:
        return fn(*args)
    except Exception:
        return default


def build():
    out = {
        'ok': True,
        'generated_by': 'write-status.py',
        'ts': int(time.time()),
        'tz': 'Asia/Tokyo',
        'phase': 'running',
        'deadline': DEADLINE,
    }

    sup = read_pid('supervisor.pid')
    ming = read_pid('mingyue.pid')
    sup_ok = bool(safe(pid_matches, sup, 'supervisor.sh', default=False))
    ming_ok = bool(safe(pid_matches, ming, 'target/release/mingyue', default=False))

    dsh_alive, dsh_stale, dsh_expected, dsh_details = safe(
        dsh_workers, default=(0, 0, 8, {}))

    hammer = None
    gitp = None
    try:
        for f in sorted(W.glob('*.pid')) if W.exists() else []:
            name = f.stem
            if name == 'rpm-hammer':
                pid = read_pid(f)
                if pid_matches(pid, 'rpm-hammer.py'):
                    hammer = pid
            elif name == 'git-sync':
                pid = read_pid(f)
                if pid_matches(pid, 'git-sync-loop.sh'):
                    gitp = pid
    except Exception:
        pass

    ts_pid = read_pid('workers/tailscale-keepalive.pid')
    ts_keepalive_alive = bool(safe(pid_matches, ts_pid, 'tailscale-keepalive.sh', default=False))

    rpm = safe(rpm_section, default={}) or {}

    # pause: env var (supervisor exports .runtime/env) or the marker file.
    # We deliberately never parse .runtime/env ourselves.
    rpm_paused = False
    try:
        if os.environ.get('RPM_PAUSED', '').strip() not in ('', '0', 'false', 'False', 'no'):
            rpm_paused = True
    except Exception:
        pass
    try:
        if (R / 'RPM_PAUSED').exists():
            rpm_paused = True
    except Exception:
        pass

    backend, serve_8787 = safe(tailscale_state, default=(None, None))
    m_http = bool(safe(mingyue_http_ok, default=False))
    n_accounts = safe(accounts_loaded, default=0) or 0

    now_dt = datetime.now(JST)
    if now_dt.strftime('%Y%m%d') >= str(DEADLINE_YMD):
        phase = 'stopped_deadline'
    elif rpm_paused:
        phase = 'rpm_paused'
    else:
        phase = 'running'

    focus_path = None
    focus_age = None
    for candidate in (R / 'rpm' / 'optimization.md', R / 'dsh-focus.md'):
        try:
            if candidate.exists():
                focus_path = str(candidate.relative_to(ROOT))
                focus_age = file_age(candidate)
                break
        except Exception:
            continue

    creds = f"{n_accounts}-loaded" if n_accounts else 'none'
    rpm_mode = rpm.get('mode') or 'rpm'
    mode = f"{safe(mingyue_mode, default='live')}+dsh+{rpm_mode}"

    out.update({
        'phase': phase,
        'local_time': now_dt.isoformat(timespec='seconds'),
        'supervisor_pid': sup if sup_ok else None,
        'supervisor_age_sec': proc_age(sup) if sup_ok else None,
        'mingyue_pid': ming if ming_ok else None,
        'mingyue_http_ok': m_http,
        'dsh_workers_alive': dsh_alive,
        'dsh_workers_stale': dsh_stale,
        'dsh_workers_total_expected': dsh_expected,
        'dsh_workers_missing': max(0, dsh_expected - dsh_alive),
        'dsh_stale_threshold_sec': DSH_STALE_SEC,
        'dsh_worker_log_age_sec': dsh_details,
        'rpm_hammer_pid': hammer,
        'rpm_hammer_alive': bool(hammer),
        'rpm_paused': rpm_paused,
        'git_sync_pid': gitp,
        'git_sync_alive': bool(gitp),
        'git_sync_age_sec': file_age(R / 'logs' / 'git-sync.log'),
        'tailscale_keepalive_alive': ts_keepalive_alive,
        'tailscale_backend': backend,
        'tailscale_serve_8787': serve_8787,
        'accounts_loaded': int(n_accounts),
        'credentials': creds,
        'focus_path': focus_path,
        'focus_age_sec': focus_age,
        'mode': mode,
        'write_status_elapsed_sec': round(elapsed(), 3),
    })
    # RPM stats fields (missing stats file => None defaults from rpm_section)
    out.update(rpm)  # rpm block incl. approx_rpm/target_rpm/mode/reasoning/max_tokens
    out['mode'] = mode  # human-facing summary wins over the raw hammer mode
    return out


def main():
    try:
        out = build()
    except Exception as exc:  # last-resort: still emit a snapshot
        out = {
            'ok': True,
            'generated_by': 'write-status.py',
            'phase': 'error',
            'ts': int(time.time()),
            'tz': 'Asia/Tokyo',
            'deadline': DEADLINE,
            'error': f'{type(exc).__name__}: {exc}',
        }
    text = json.dumps(out, ensure_ascii=False, default=str)
    try:
        R.mkdir(parents=True, exist_ok=True)
        # tempfile gives a unique name; suffix keeps the PID visible (legacy format).
        fd, tmp = tempfile.mkstemp(
            prefix='.status.json.tmp.', suffix=f'.{os.getpid()}', dir=str(R))
        try:
            with os.fdopen(fd, 'w', encoding='utf-8') as fh:
                fh.write(text + '\n')
            os.chmod(tmp, 0o644)
            os.replace(tmp, R / 'status.json')
        except Exception:
            try:
                os.unlink(tmp)
            except Exception:
                pass
    except Exception:
        pass
    try:
        print(text)
        sys.stdout.flush()
    except Exception:
        pass
    return 0


if __name__ == '__main__':
    try:
        main()
    except Exception:
        pass
    sys.exit(0)
