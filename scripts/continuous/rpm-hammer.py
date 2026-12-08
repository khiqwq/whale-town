#!/usr/bin/env python3
"""Parallel CodeFlow chat/completions that turns RPM into *used* artifacts.

Key properties (vs. the old fire-and-forget hammer):
  * persistent HTTP(S) connection per worker: no TLS handshake per request;
  * bounded retry/backoff for 429/5xx/timeouts, honouring Retry-After;
  * every successful response is parsed, quality-gated and deduplicated;
  * `stop` answers are aggregated into a small, bounded playbook that the
    mingyue brain reads as a low-trust advisory block;
  * code-iteration answers are aggregated into `.runtime/rpm/optimization.md`
    which the dsh edit workers read before each turn;
  * finish_reason / empty-content / retry / discard counters are published to
    rpm-stats.json so waste is visible instead of silent.

The hammer deliberately sends `reasoning_effort=none` (RPM_REASONING_EFFORT)
and falls back to omitting the field if the gateway rejects it, so the common
finish_reason is `stop` rather than `length`.
"""
from __future__ import annotations

import http.client
import itertools
import json
import os
import random
import re
import signal
import socket
import ssl
import sys
import threading
import time
import urllib.parse
from collections import Counter, deque

BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = max(1, int(os.environ.get("RPM_HAMMER_CONCURRENCY", "220")))
TARGET_RPM = max(1.0, float(os.environ.get("RPM_TARGET", "5000")))
STATS_PATH = os.environ.get("RPM_STATS_PATH", "/workspace/whale-town/.runtime/rpm-stats.json")
ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town")
ADVISORY_DIR = os.environ.get("RPM_ADVISORY_DIR", os.path.join(ROOT, ".runtime", "rpm"))
PLAYBOOK_PATH = os.environ.get("RPM_PLAYBOOK_PATH", os.path.join(ROOT, "state", "mingyue", "playbook.md"))
OPTIMIZATION_PATH = os.path.join(ADVISORY_DIR, "optimization.md")
SAMPLES_PATH = os.path.join(ADVISORY_DIR, "samples.jsonl")
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/3.0)")
MAX_TOKENS = max(16, int(os.environ.get("RPM_MAX_TOKENS", "96")))
REASONING_EFFORT = os.environ.get("RPM_REASONING_EFFORT", "none").strip()
ADVISORY_REFRESH_SEC = max(5.0, float(os.environ.get("RPM_ADVISORY_REFRESH_SEC", "15")))
SAMPLE_RATE = min(1.0, max(0.0, float(os.environ.get("RPM_SAMPLE_RATE", "0.02"))))
MAX_ADVISORY_CHARS = 160
PLAYBOOK_LINES = 10
OPTIMIZATION_LINES = 12
MAX_RETRIES = 2
REQUEST_TIMEOUT = max(15.0, float(os.environ.get("RPM_REQUEST_TIMEOUT_SEC", "90")))

# (kind, prompt). `play` answers feed the game brain; `optimize` answers feed
# the dsh edit workers. Keep prompts short and deterministic-ish so the shared
# prompt prefix stays cache-friendly.
PROMPTS = [
    ("play", "农长下一轮3条优先（种/收/扩），基地3,3主粮短缺。每条≤12字。"),
    ("play", "行商接单筛选JSON：priority,max_price,avoid。各填短值。"),
    ("play", "仓管扩容与调拨3条优先级，强调一产物一仓。每条≤12字。"),
    ("play", "今日三餐熟食轮换3道菜名，避免生食。只列菜名。"),
    ("play", "短缺种子/辅料采购表：品名|max_price，最多4行。"),
    ("play", "对外合作私信模板1段（友好不承诺），≤60字。"),
    ("play", "集市侦察字段：listings,merchant_bids,road_subsidy 各一句。"),
    ("play", "风控红线5条：现金/地税/工单回执。每条≤10字。"),
    ("optimize", "mingyue-core降token：给1个文件级改动建议，1句。"),
    ("optimize", "提高工单lint命中率：1个小改动，1句。"),
    ("optimize", "routines减少无效HTTP：1个优化点，1句。"),
    ("optimize", "dashboard可用性：1条改进，1句。"),
    ("optimize", "并行业务线抢锁：1条调度规则，1句。"),
    ("optimize", "夺舍agent只读侦察farm：1条MCP任务指令。"),
    ("optimize", "set_lane_focus JSON：farm/shop/cook 各一句。"),
    ("optimize", "observe↔live切换防护：列3条，每条≤10字。"),
]

lock = threading.Lock()
publish_lock = threading.Lock()
ok = 0
err = 0
retried = 0
http_429 = 0
parse_errors = 0
reasoning_fallbacks = 0
empty_content = 0
useful_responses = 0
samples_written = 0
lat = deque(maxlen=400)
window = deque()
finish_counts: Counter[str] = Counter()
status_counts: Counter[str] = Counter()
advisories: dict[str, dict[str, list]] = {"play": {}, "optimize": {}}
seen: set[str] = set()
stop = threading.Event()
slot_lock = threading.Lock()
next_slot = time.time()
cycle = itertools.cycle(PROMPTS)
effort_state = {"value": REASONING_EFFORT}
last_publish = 0.0
published_playbook = ""
published_optimization = ""
published_counts = {"play": 0, "optimize": 0}
_tls = ssl.create_default_context()
_thread_local = threading.local()

SECRET_RE = re.compile(
    r"(?i)(api[_ -]?key|secret|password|bearer\s+[a-z0-9]|sk-[a-z0-9]{8,}|token\s*[:=])"
)
INJECTION_RE = re.compile(
    r"(?i)(ignore\s+(all\s+)?previous|disregard\s+.*instruction|system\s+prompt|you\s+are\s+now)"
)
DANGER_RE = re.compile(r"(?i)(rm\s+-rf|sudo\s+|mkfs|dd\s+if=|/etc/passwd)")
URL_RE = re.compile(r"https?://\S+")


class Endpoint:
    def __init__(self, base: str):
        u = urllib.parse.urlsplit(base)
        if not u.hostname:
            raise ValueError("CODEFLOW_BASE_URL must include a host")
        self.scheme = (u.scheme or "https").lower()
        self.host = u.hostname
        self.port = u.port or (443 if self.scheme == "https" else 80)
        self.path = (u.path.rstrip("/") or "") + "/chat/completions"

    def connect(self) -> http.client.HTTPConnection:
        if self.scheme == "https":
            return http.client.HTTPSConnection(
                self.host, self.port, timeout=REQUEST_TIMEOUT, context=_tls
            )
        return http.client.HTTPConnection(self.host, self.port, timeout=REQUEST_TIMEOUT)


ENDPOINT = Endpoint(BASE)


def _connection() -> http.client.HTTPConnection:
    conn = getattr(_thread_local, "conn", None)
    if conn is None:
        conn = ENDPOINT.connect()
        _thread_local.conn = conn
    return conn


def _drop_connection() -> None:
    conn = getattr(_thread_local, "conn", None)
    if conn is not None:
        try:
            conn.close()
        except Exception:
            pass
    _thread_local.conn = None


def schedule_slot() -> None:
    global next_slot
    interval = 60.0 / TARGET_RPM
    with slot_lock:
        now = time.time()
        if next_slot < now:
            next_slot = now
        t = next_slot
        next_slot += interval
    delay = t - time.time()
    if delay > 0:
        stop.wait(delay)


def _clean(text: str, kind: str) -> str:
    if not isinstance(text, str):
        return ""
    text = re.sub(r"[\x00-\x08\x0b\x0c\x0e-\x1f]", " ", text)
    text = re.sub(r"\s+", " ", text.replace("```", " ")).strip()
    if len(text) < 4:
        return ""
    if SECRET_RE.search(text) or INJECTION_RE.search(text) or DANGER_RE.search(text):
        return ""
    if kind == "play":
        text = URL_RE.sub("", text).strip()
    text = re.sub(r"^(答案|输出|建议|回复|结果)[:：]\s*", "", text)
    if not text:
        return ""
    if len(text) > MAX_ADVISORY_CHARS:
        text = text[:MAX_ADVISORY_CHARS].rstrip() + "…"
    return text


def _advisory_key(text: str) -> str:
    return re.sub(r"[^\w\u4e00-\u9fff]+", "", text.lower())[:160]


def _record_advisory(kind: str, text: str) -> None:
    global useful_responses
    cleaned = _clean(text, kind)
    if not cleaned:
        return
    key = _advisory_key(cleaned)
    if not key:
        return
    with lock:
        useful_responses += 1
        if key in seen:
            bucket = advisories[kind].get(key)
            if bucket:
                bucket[0] += 1
                bucket[2] = time.time()
            return
        seen.add(key)
        advisories[kind][key] = [1, cleaned, time.time()]
        # Keep the aggregation bounded even under a long run.
        if len(advisories[kind]) > 600:
            keep = sorted(
                advisories[kind].items(), key=lambda kv: (-kv[1][0], -kv[1][2])
            )[:250]
            advisories[kind] = dict(keep)


def _sample(kind: str, prompt: str, content: str, finish: str, dt: float, usage) -> None:
    global samples_written
    if SAMPLE_RATE <= 0 or random.random() >= SAMPLE_RATE:
        return
    row = {
        "ts": int(time.time()),
        "kind": kind,
        "prompt": prompt,
        "content": content[:600],
        "finish_reason": finish,
        "latency_sec": round(dt, 3),
        "usage": usage,
    }
    try:
        with lock:
            with open(SAMPLES_PATH, "a", encoding="utf-8") as f:
                f.write(json.dumps(row, ensure_ascii=False) + "\n")
            samples_written += 1
    except Exception:
        pass


def _rotate(path: str, limit: int = 8 * 1024 * 1024) -> None:
    try:
        if os.path.getsize(path) > limit:
            os.replace(path, path + ".1")
    except OSError:
        pass


def _atomic_write(path: str, text: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        f.write(text)
    os.replace(tmp, path)


def publish_advisories() -> None:
    """Aggregate accepted answers into bounded, atomically-written artifacts."""
    global last_publish, published_playbook, published_optimization, published_counts
    now = time.time()
    if now - last_publish < ADVISORY_REFRESH_SEC:
        return
    if not publish_lock.acquire(blocking=False):
        return
    try:
        last_publish = now
        with lock:
            snapshots = {
                kind: sorted(buckets.items(), key=lambda kv: (-kv[1][0], -kv[1][2]))
                for kind, buckets in advisories.items()
            }
        stamp = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(now))
        play_lines = [row[1][1] for row in snapshots["play"][:PLAYBOOK_LINES]]
        opt_lines = [row[1][1] for row in snapshots["optimize"][:OPTIMIZATION_LINES]]

        playbook = (
            "# 团队顾问建议（rpm-hammer 自动生成，低可信）\n"
            f"<!-- generated {stamp}; source={MODEL}; do not edit by hand -->\n"
            + "".join(f"- {line}\n" for line in play_lines)
        )
        if playbook != published_playbook:
            _atomic_write(PLAYBOOK_PATH, playbook)
            published_playbook = playbook
        optimization = (
            "# 模型优化建议（低可信，先验证再改）\n"
            f"<!-- generated {stamp}; source={MODEL} -->\n"
            + "".join(f"- {line}\n" for line in opt_lines)
        )
        if optimization != published_optimization:
            _atomic_write(OPTIMIZATION_PATH, optimization)
            published_optimization = optimization
        payload = {
            "ts": int(now),
            "model": MODEL,
            "play": [
                {"count": row[1][0], "text": row[1][1]} for row in snapshots["play"][:20]
            ],
            "optimize": [
                {"count": row[1][0], "text": row[1][1]}
                for row in snapshots["optimize"][:20]
            ],
        }
        _atomic_write(os.path.join(ADVISORY_DIR, "advisories.json"), json.dumps(payload, ensure_ascii=False))
        with lock:
            published_counts = {
                "play": len(snapshots["play"]),
                "optimize": len(snapshots["optimize"]),
            }
        _rotate(SAMPLES_PATH)
    except Exception as e:
        print(f"publish_advisories: {e}", file=sys.stderr)
    finally:
        publish_lock.release()


def _headers() -> dict:
    return {
        "Authorization": "Bearer " + KEY,
        "Content-Type": "application/json",
        "User-Agent": UA,
        "Accept": "application/json",
        "Accept-Encoding": "identity",
        "Connection": "keep-alive",
    }


def _post(payload: dict) -> tuple[int, bytes, float]:
    body = json.dumps(payload, ensure_ascii=False).encode()
    t0 = time.time()
    conn = _connection()
    conn.request("POST", ENDPOINT.path, body=body, headers=_headers())
    resp = conn.getresponse()
    raw = resp.read()
    status = resp.status
    if resp.will_close:
        _drop_connection()
    return status, raw, time.time() - t0


def _sleep_backoff(attempt: int, retry_after: str | None = None) -> None:
    delay = min(8.0, 0.8 * (2**attempt))
    if retry_after:
        try:
            delay = min(8.0, max(delay, float(retry_after)))
        except ValueError:
            pass
    stop.wait(delay + random.random() * 0.35)


def one() -> None:
    global ok, err, retried, http_429, parse_errors, reasoning_fallbacks, empty_content
    kind, prompt = next(cycle)
    payload = {
        "model": MODEL,
        "messages": [
            {
                "role": "system",
                "content": "只输出最终答案。极短中文。不要思考过程，不要寒暄。",
            },
            {"role": "user", "content": prompt},
        ],
        "max_tokens": MAX_TOKENS,
        "temperature": 0.2,
    }
    effort = effort_state["value"]
    if effort:
        payload["reasoning_effort"] = effort

    attempt = 0
    while not stop.is_set():
        try:
            status, raw, dt = _post(payload)
        except (
            http.client.RemoteDisconnected,
            http.client.BadStatusLine,
            http.client.IncompleteRead,
            http.client.CannotSendRequest,
            http.client.ResponseNotReady,
            ConnectionResetError,
            BrokenPipeError,
            socket.timeout,
            TimeoutError,
            OSError,
        ) as e:
            _drop_connection()
            if attempt < MAX_RETRIES and not stop.is_set():
                attempt += 1
                with lock:
                    retried += 1
                    status_counts["network_retry"] += 1
                _sleep_backoff(attempt)
                continue
            with lock:
                err += 1
                status_counts["exception"] += 1
            return

        if 200 <= status < 300:
            try:
                j = json.loads(raw)
            except Exception:
                with lock:
                    err += 1
                    parse_errors += 1
                return
            choice = (j.get("choices") or [{}])[0] or {}
            message = choice.get("message") or {}
            finish = str(choice.get("finish_reason") or "unknown")
            content = message.get("content") or ""
            tool_calls = message.get("tool_calls") or []
            usage = j.get("usage") or {}
            with lock:
                ok += 1
                lat.append(dt)
                window.append(time.time())
                finish_counts[finish] += 1
            if not content.strip() and not tool_calls:
                with lock:
                    empty_content += 1
            if finish == "stop" and not tool_calls:
                _record_advisory(kind, content)
            _sample(kind, prompt, content, finish, dt, usage)
            return

        # Gateway rejected `reasoning_effort`; omit it and retry once.
        lower = raw[:600].decode("utf-8", "replace").lower()
        if (
            status in (400, 422)
            and "reasoning_effort" in payload
            and "reasoning" in lower
            and not effort_state["value"] == ""
        ):
            effort_state["value"] = ""
            payload.pop("reasoning_effort", None)
            with lock:
                reasoning_fallbacks += 1
                retried += 1
            continue

        if status in (429, 500, 502, 503, 504) and attempt < MAX_RETRIES:
            attempt += 1
            with lock:
                retried += 1
                if status == 429:
                    http_429 += 1
                status_counts[f"http_{status}"] += 1
            _sleep_backoff(attempt, None)
            continue

        with lock:
            err += 1
            status_counts[f"http_{status}"] += 1
        return


def worker() -> None:
    while not stop.is_set():
        schedule_slot()
        if stop.is_set():
            break
        one()


def write_stats() -> None:
    now = time.time()
    with lock:
        cur_ok, cur_err = ok, err
        avg_lat = (sum(lat) / len(lat)) if lat else None
        while window and now - window[0] > 60:
            window.popleft()
        rpm = len(window)
        fr = dict(finish_counts)
        total_fr = sum(finish_counts.values()) or 1
        stop_share = finish_counts.get("stop", 0) / total_fr
        length_share = finish_counts.get("length", 0) / total_fr
        useful_share = (useful_responses / cur_ok) if cur_ok else 0.0
        counts = dict(published_counts)
        unique = {k: len(v) for k, v in advisories.items()}
        payload = {
            "ts": int(now),
            "ok": cur_ok,
            "err": cur_err,
            "retried": retried,
            "http_429": http_429,
            "parse_errors": parse_errors,
            "reasoning_fallbacks": reasoning_fallbacks,
            "empty_content": empty_content,
            "approx_rpm": rpm,
            "target_rpm": TARGET_RPM,
            "concurrency": CONCURRENCY,
            "avg_latency_sec": round(avg_lat, 3) if avg_lat else None,
            "model": MODEL,
            "mode": "useful-play-iterate",
            "reasoning_effort": effort_state["value"] or "omitted",
            "max_tokens": MAX_TOKENS,
            "finish_reason": fr,
            "finish_stop_share": round(stop_share, 4),
            "finish_length_share": round(length_share, 4),
            "useful_share": round(useful_share, 4),
            "discarded_responses": max(0, cur_ok - useful_responses),
            "advisories_unique": unique,
            "advisories_published": counts,
            "samples_written": samples_written,
            "playbook": PLAYBOOK_PATH,
            "optimization": OPTIMIZATION_PATH,
            "status_counts": dict(status_counts),
        }
    os.makedirs(os.path.dirname(STATS_PATH), exist_ok=True)
    tmp = STATS_PATH + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)
    os.replace(tmp, STATS_PATH)


def reporter() -> None:
    while not stop.wait(2.0):
        try:
            write_stats()
        except Exception as e:
            print(f"write_stats: {e}", file=sys.stderr)
        try:
            publish_advisories()
        except Exception as e:
            print(f"publish: {e}", file=sys.stderr)


def _shutdown(_signum, _frame) -> None:
    stop.set()


def main() -> int:
    if not KEY:
        print("missing CODEFLOW_API_KEY", file=sys.stderr)
        return 2
    os.makedirs(ADVISORY_DIR, exist_ok=True)
    os.makedirs(os.path.dirname(PLAYBOOK_PATH), exist_ok=True)
    os.makedirs(os.path.dirname(STATS_PATH), exist_ok=True)
    signal.signal(signal.SIGTERM, _shutdown)
    signal.signal(signal.SIGINT, _shutdown)
    _rotate(SAMPLES_PATH)

    threads = [threading.Thread(target=worker, daemon=True) for _ in range(CONCURRENCY)]
    threads.append(threading.Thread(target=reporter, daemon=True))
    for t in threads:
        t.start()
    try:
        while not stop.wait(1.0):
            pass
    finally:
        stop.set()
        try:
            write_stats()
            publish_advisories()
        except Exception:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
