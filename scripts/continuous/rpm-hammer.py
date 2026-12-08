#!/usr/bin/env python3
"""Parallel CodeFlow chat/completions with persistent keep-alive connections.

Goals:
  * keep useful throughput at ~TARGET_RPM without opening a TCP/TLS connection
    for every request;
  * never discard a usable answer: normalize/dedupe content into a bounded
    insight store and publish it atomically for dsh-worker-loop/status;
  * keep stats honest: ok == usable, err == failures, RPM == usable RPM;
  * stay bounded and operable (bounded run knobs, SIGTERM/SIGINT, selftest).

No secrets are printed.  Only startup/selftest/shutdown and rare write errors
go to stderr.
"""
from __future__ import annotations

import datetime
import email.utils
import hashlib
import http.client
import itertools
import json
import os
import random
import re
import signal
import socket
import string
import sys
import tempfile
import threading
import time
from collections import Counter, OrderedDict, deque
from dataclasses import dataclass
from urllib.parse import urlparse

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------


def _env_int(name: str, default: int) -> int:
    try:
        return int(float(os.environ.get(name, str(default))))
    except (TypeError, ValueError):
        return default


def _env_float(name: str, default: float) -> float:
    try:
        return float(os.environ.get(name, str(default)))
    except (TypeError, ValueError):
        return default


def _env_flag(name: str, default: bool = False) -> bool:
    raw = os.environ.get(name)
    if raw is None:
        return default
    return raw.strip().lower() in ("1", "true", "yes", "on")


def _pause_markers(*paths: str) -> list[str]:
    """Files whose presence means "paused" (WHALE_RPM_PAUSED, env files)."""
    out: list[str] = []
    for raw in paths:
        for part in str(raw or "").split(os.pathsep):
            part = part.strip()
            if part and part not in out:
                out.append(part)
    return out


BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = max(1, _env_int("RPM_HAMMER_CONCURRENCY", 220))
# Sanity clamp: RPM_TARGET is accepted up to MAX_TARGET_RPM (100k); anything
# above it is clamped (not rejected) because the scheduler paces via
# schedule_slot() and a per-thread floor.
MAX_TARGET_RPM = 100000.0
TARGET_RPM = max(1.0, min(_env_float("RPM_TARGET", 5000.0), MAX_TARGET_RPM))
STATS_PATH = os.environ.get(
    "RPM_STATS_PATH", "/workspace/whale-town/.runtime/rpm-stats.json"
)
INSIGHTS_PATH = os.environ.get(
    "RPM_INSIGHTS_PATH", "/workspace/whale-town/.runtime/rpm-insights.json"
)
ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town")
RESPONSES_PATH = os.environ.get(
    "RPM_RESPONSES_PATH", os.path.join(ROOT, "state", "rpm", "responses.jsonl")
)
FOCUS_PATH = os.environ.get(
    "RPM_FOCUS_PATH", os.path.join(ROOT, ".runtime", "dsh-focus.md")
)
PAUSED_FILE = os.environ.get(
    "RPM_PAUSED_FILE", os.path.join(ROOT, ".runtime", "RPM_PAUSED")
)
# A pause is the union of every declared marker, so the leader's
# `.runtime/RPM_PAUSED` and any worker's `WHALE_RPM_PAUSED` all take effect.
PAUSE_MARKERS = _pause_markers(
    PAUSED_FILE,
    os.environ.get("WHALE_RPM_PAUSED", ""),
    os.path.join(ROOT, ".runtime", "RPM_PAUSED"),
)
PAUSED_POLL_SEC = 5.0
# Insight store + JSONL queues consumed by taskboard.py / dsh-worker-loop.sh.
RPM_STATE_DIR = os.environ.get(
    "RPM_STATE_DIR", os.path.join(ROOT, ".runtime", "rpm")
)
ADVISORIES_PATH = os.path.join(RPM_STATE_DIR, "advisories.jsonl")
GAPS_PATH = os.path.join(RPM_STATE_DIR, "gaps.jsonl")
# Live state snapshots that turn static prompts into grounded questions.
TEAM_STATE_URL = os.environ.get(
    "RPM_TEAM_STATE_URL", "http://127.0.0.1:8787/team/state"
)
STATE_REFRESH_SEC = max(15.0, _env_float("RPM_STATE_REFRESH_SEC", 60.0))
PROMPT_CAP_INPUT = max(400, _env_int("RPM_PROMPT_INPUT_CAP", 1200))
QUEUE_MAX_BYTES = max(64_000, _env_int("RPM_QUEUE_MAX_BYTES", 8 * 1024 * 1024))
QUEUE_KEEP_LINES = max(200, _env_int("RPM_QUEUE_KEEP_LINES", 6000))
# Set RPM_LIVE_PROMPTS=0 to fall back to the static builtin pool.
LIVE_PROMPTS = _env_flag("RPM_LIVE_PROMPTS", True)
# persist (default) = every usable answer goes to RESPONSES_PATH; off = do not
# persist at all (refused unless RPM_ALLOW_DISCARD=1 because it is pure waste).
DEDUPE_MODE = (os.environ.get("RPM_DEDUPE_MODE", "persist") or "persist").strip().lower()
ALLOW_DISCARD = _env_flag("RPM_ALLOW_DISCARD", False)
RESPONSES_MAX_BYTES = max(
    1_000_000, _env_int("RPM_RESPONSES_MAX_BYTES", 32 * 1024 * 1024)
)
RESPONSES_KEEP_BYTES = max(
    256_000,
    min(
        RESPONSES_MAX_BYTES - 1,
        _env_int("RPM_RESPONSES_KEEP_BYTES", 24 * 1024 * 1024),
    ),
)
MAX_UNIQUE_PER_PROMPT = max(1, _env_int("RPM_MAX_UNIQUE_PER_PROMPT", 64))
PERSIST_CONTENT_CAP = max(400, _env_int("RPM_PERSIST_CONTENT_CAP", 4000))
FOCUS_MAX_LINES = max(5, _env_int("RPM_FOCUS_MAX_LINES", 40))
PLAYBOOK_MAX_LINES = max(1, _env_int("RPM_PLAYBOOK_MAX_LINES", 8))
# Anti-empty-spin gate (see main()): once this many answers have arrived, stop
# when fewer than MIN_SHARE of all received requests were actually consumed.
USEFUL_GATE_MIN_OK = max(0, _env_int("RPM_USEFUL_GATE_MIN_OK", 200))
USEFUL_GATE_MIN_SHARE = max(0.0, min(1.0, _env_float("RPM_USEFUL_GATE_MIN_SHARE", 0.5)))
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/3.0)")
MAX_TOKENS = max(1, _env_int("RPM_MAX_TOKENS", 96))
# When reasoning_effort is rejected and we fall back to omitting it, the model
# "thinks" and eats max_tokens; retry once with this larger budget so content
# can still finish with stop instead of coming back empty/length.
FALLBACK_MAX_TOKENS = max(
    MAX_TOKENS, _env_int("RPM_FALLBACK_MAX_TOKENS", MAX_TOKENS * 4)
)
# DeepSeek-V4 Flash burns reasoning into max_tokens; force none so content can
# finish with stop.  If the server rejects the field we fall back globally.
REASONING_EFFORT = os.environ.get("RPM_REASONING_EFFORT", "none").strip()

# Bounded-run verification knobs.  0 means unlimited.
MAX_REQUESTS = max(0, _env_int("RPM_MAX_REQUESTS", 0))
DURATION_SEC = max(0.0, _env_float("RPM_DURATION_SEC", 0.0))

REQUEST_TIMEOUT = max(1.0, _env_float("RPM_REQUEST_TIMEOUT_SEC", 90.0))
MAX_ATTEMPTS = 4
MAX_RETRY_AFTER = 10.0
REPORT_INTERVAL = 2.0
INSIGHTS_INTERVAL = 5.0
MAX_INSIGHTS = 2048
MAX_WINDOW = 200000  # 60s at RPM_TARGET=100000 is 100k entries
# Per-thread pacing floor: with 220 threads and a huge target, an unfloored
# interval busy-spins the CPU.  0.0005s caps one thread at 2000 req/s.
SLOT_FLOOR_SEC = 0.0005
CONTENT_CAP = 200
PROMPT_CAP = 160
LAT_MAXLEN = 400

# Useful play/iterate prompts, now tagged for aggregation.
PROMPTS = [
    {
        "tag": "farm",
        "prompt": "农长下一轮3条优先（种/收/扩），基地3,3主粮短缺。每条≤12字。",
    },
    {
        "tag": "trade",
        "prompt": "行商接单筛选JSON：priority,max_price,avoid。各填短值。",
    },
    {
        "tag": "warehouse",
        "prompt": "仓管扩容与调拨3条优先级，强调一产物一仓。每条≤12字。",
    },
    {
        "tag": "meals",
        "prompt": "今日三餐熟食轮换3道菜名，避免生食。只列菜名。",
    },
    {
        "tag": "purchase",
        "prompt": "短缺种子/辅料采购表：品名|max_price，最多4行。",
    },
    {
        "tag": "outreach",
        "prompt": "对外合作私信模板1段（友好不承诺），≤60字。",
    },
    {
        "tag": "market",
        "prompt": "集市侦察字段：listings,merchant_bids,road_subsidy 各一句。",
    },
    {
        "tag": "risk",
        "prompt": "风控红线5条：现金/地税/工单回执。每条≤10字。",
    },
    {
        "tag": "core",
        "prompt": "mingyue-core降token：给1个文件级改动建议，1句。",
    },
    {
        "tag": "lint",
        "prompt": "提高工单lint命中率：1个小改动，1句。",
    },
    {
        "tag": "routines",
        "prompt": "routines减少无效HTTP：1个优化点，1句。",
    },
    {
        "tag": "dashboard",
        "prompt": "dashboard可用性：1条改进，1句。",
    },
    {
        "tag": "concurrency",
        "prompt": "并行业务线抢锁：1条调度规则，1句。",
    },
    {
        "tag": "scout",
        "prompt": "夺舍agent只读侦察farm：1条MCP任务指令。",
    },
    {
        "tag": "lane",
        "prompt": "set_lane_focus JSON：farm/shop/cook 各一句。",
    },
    {
        "tag": "safety",
        "prompt": "observe↔live切换防护：列3条，每条≤10字。",
    },
]

# Repo files the code-iteration prompts point at (read-only; prompts only).
CODE_FILES = [
    "crates/mingyue-core/src/routines.rs",
    "crates/mingyue-core/src/llm.rs",
    "crates/mingyue-core/src/world_cache.rs",
    "crates/mingyue-core/src/magpie.rs",
    "crates/mingyue-core/src/roster.rs",
    "crates/mingyue-core/src/context.rs",
    "crates/mingyue-core/src/engine.rs",
    "crates/mingyue-core/src/policy.rs",
    "crates/mingyue-core/src/tools.rs",
    "crates/mingyue-core/src/team.rs",
    "crates/wt-protocol/src/verbs.rs",
    "crates/wt-protocol/src/roads.rs",
    "crates/wt-qbank/src/solvers_logic.rs",
    "scripts/continuous/supervisor.sh",
    "scripts/continuous/write-status.py",
    "scripts/continuous/dsh-worker-loop.sh",
]

CODE_TEMPLATES = [
    "读 {file}，给出1个减少无效HTTP的具体改动，1句。",
    "读 {file}，指出1个最可能出错的边界，1句。",
    "读 {file}，给1个减少无效token的改动，1句。",
    "读 {file}，列出1个缺失的测试点，1句。",
    "读 {file}，给1条并发安全改进，1句。",
]

# Small rotation axes so the pool is larger than 16 static questions.
PLAY_TEMPLATES = [
    ("farm", "基地{b}{c}短缺，下一轮播种优先级：1行。"),
    ("trade", "行商第{n}单筛选：accept_price 上限一句话。"),
    ("warehouse", "第{n}仓调拨：1条调拨规则，1句。"),
    ("meals", "第{n}餐熟食搭配：只列1个菜名+1个理由。"),
    ("purchase", "种子采购第{n}批：品名|max_price，最多2行。"),
    ("outreach", "对邻居第{n}次合作问候：≤30字。"),
    ("market", "集市第{n}次侦察重点：1个字段，1句。"),
    ("risk", "第{n}条现金风控检查：1句。"),
]
PLAY_BASES = ["3,3", "4,2", "2,5", "5,4"]
PLAY_CROPS = ["主粮", "辅料", "种子", "饲料"]

_builtin_pool: list[dict] | None = None


def build_builtin_pool() -> list[dict]:
    """Static prompts + repo-file code prompts + play rotation variants."""
    pool: list[dict] = [dict(item) for item in PROMPTS]
    for index, path in enumerate(CODE_FILES):
        template = CODE_TEMPLATES[index % len(CODE_TEMPLATES)]
        pool.append({"tag": "code", "prompt": template.format(file=path)})
    for number, (tag, template) in enumerate(PLAY_TEMPLATES):
        base = PLAY_BASES[number % len(PLAY_BASES)]
        crop = PLAY_CROPS[number % len(PLAY_CROPS)]
        pool.append(
            {"tag": tag, "prompt": template.format(n=number + 1, b=base, c=crop)}
        )
    return pool


def load_prompt_pool() -> list[dict]:
    """Built-in pool unless RPM_PROMPT_POOL names a JSON file / 'a||b' list."""
    global _builtin_pool
    if _builtin_pool is None:
        _builtin_pool = build_builtin_pool()
    raw = os.environ.get("RPM_PROMPT_POOL", "").strip()
    if not raw:
        return _builtin_pool
    items: list[dict] = []
    try:
        if raw.startswith("[") or raw.startswith("{"):
            data = json.loads(raw)
        elif os.path.exists(raw):
            with open(raw, encoding="utf-8") as handle:
                data = json.load(handle)
        else:
            data = [part for part in raw.split("||") if part.strip()]
        for entry in data if isinstance(data, list) else []:
            if isinstance(entry, str) and entry.strip():
                items.append({"tag": "custom", "prompt": entry.strip()})
            elif isinstance(entry, dict) and str(entry.get("prompt") or "").strip():
                items.append(
                    {
                        "tag": str(entry.get("tag") or "custom")[:24],
                        "prompt": str(entry["prompt"]).strip(),
                    }
                )
    except (OSError, ValueError) as exc:
        log_rare(f"RPM_PROMPT_POOL ignored: {exc}")
        items = []
    return items or _builtin_pool


def prompt_id_for(tag: str, prompt: str) -> str:
    """Stable id per logical prompt: identical text => identical id => dedupe."""
    digest = hashlib.sha256(prompt.encode("utf-8")).hexdigest()[:12]
    return f"{tag}:{digest}"


# ---------------------------------------------------------------------------
# Shared state
# ---------------------------------------------------------------------------

stop = threading.Event()
_tls = threading.local()
_conn_lock = threading.Lock()
_conns: set[http.client.HTTPConnection] = set()
_write_lock = threading.Lock()
_log_lock = threading.Lock()
_last_log_at = 0.0
_reasoning_lock = threading.Lock()
_reasoning_enabled = bool(REASONING_EFFORT)
_prompt_counter = itertools.count()
_slot_lock = threading.Lock()
_next_slot = time.monotonic()


class ResponseParseError(Exception):
    """A 2xx response body could not be interpreted as a chat completion."""


@dataclass(frozen=True)
class Endpoint:
    scheme: str
    host: str
    port: int | None
    path: str


def parse_base_url(url: str) -> Endpoint:
    """Parse CODEFLOW_BASE_URL into an http.client endpoint."""
    parsed = urlparse(url)
    if parsed.scheme not in ("http", "https"):
        raise ValueError("CODEFLOW_BASE_URL must be http(s)")
    if not parsed.hostname:
        raise ValueError("CODEFLOW_BASE_URL has no host")
    base_path = parsed.path.rstrip("/")
    request_path = base_path + "/chat/completions"
    if parsed.query:
        request_path += "?" + parsed.query
    return Endpoint(parsed.scheme, parsed.hostname, parsed.port, request_path)


def reasoning_enabled() -> bool:
    with _reasoning_lock:
        return _reasoning_enabled


def disable_reasoning() -> None:
    global _reasoning_enabled
    with _reasoning_lock:
        _reasoning_enabled = False


def is_paused() -> bool:
    """True if RPM_PAUSED=1/true/yes or any pause marker file exists."""
    if _env_flag("RPM_PAUSED", False):
        return True
    for path in PAUSE_MARKERS:
        try:
            if os.path.exists(path):
                return True
        except OSError:
            continue
    return False


_pause_log_lock = threading.Lock()
_pause_logged = False


def wait_while_paused() -> bool:
    """Block (interruptibly) while paused; True when unpaused, False on stop.

    Prints one "paused ... waiting" line per pause episode (process-wide, so
    220 workers do not each print one), then polls every 5s so unpausing (env
    or file) takes effect without a restart.
    """
    global _pause_logged
    while not stop.is_set():
        if not is_paused():
            with _pause_log_lock:
                _pause_logged = False
            return True
        with _pause_log_lock:
            first = not _pause_logged
            _pause_logged = True
        if first:
            print("rpm-hammer: paused (RPM_PAUSED=1); waiting", file=sys.stderr)
        if stop.wait(PAUSED_POLL_SEC):
            return False
    return False


def dry_run_payloads(pool: list[dict], limit: int = 3) -> list[dict]:
    """Payloads for the first few prompts; never contains auth headers."""
    rows: list[dict] = []
    for item in pool[: max(0, int(limit))]:
        rows.append(
            {
                "prompt_id": prompt_id_for(item["tag"], item["prompt"]),
                "tag": item["tag"],
                "prompt": item["prompt"],
                "payload": build_payload(
                    item["prompt"], include_reasoning=reasoning_enabled()
                ),
            }
        )
    return rows


# ---------------------------------------------------------------------------
# Payload / response handling
# ---------------------------------------------------------------------------


def build_payload(
    prompt: str,
    include_reasoning: bool = True,
    max_tokens: int | None = None,
    system: str | None = None,
) -> dict:
    payload = {
        "model": MODEL,
        "messages": [
            {
                "role": "system",
                "content": system or SYSTEM_SHORT,
            },
            {"role": "user", "content": prompt},
        ],
        "max_tokens": max(1, int(max_tokens or MAX_TOKENS)),
        "temperature": 0.2,
    }
    if include_reasoning and REASONING_EFFORT:
        payload["reasoning_effort"] = REASONING_EFFORT
    return payload


SYSTEM_SHORT = "只输出最终答案。极短中文。不要思考过程，不要寒暄。"
# Grounded prompts need one complete, self-contained answer (a patch, a JSON
# line, a diagnosis) -- not a 96-token fragment that dies on finish_reason=length.
SYSTEM_GROUNDED = (
    "你是《鲸鲸小镇》溟月商会的资深工程/调度顾问。只输出最终答案，不寒暄、"
    "不复述题目。严格按用户要求的格式与长度输出，答完即止。"
)
LIVE_MAX_TOKENS = max(
    MAX_TOKENS, _env_int("RPM_LIVE_MAX_TOKENS", 900)
)
# (min chars, max chars) an acceptable grounded answer must have; too-short
# answers are regenerated once instead of being persisted as junk.
LIVE_MIN_ANSWER = max(8, _env_int("RPM_LIVE_MIN_ANSWER", 24))


# ---------------------------------------------------------------------------
# Live state snapshot (grounds prompts in what the hub actually sees)
# ---------------------------------------------------------------------------


class LiveState:
    """Bounded, low-trust snapshot of /team/state for prompt grounding."""

    def __init__(self, url: str = TEAM_STATE_URL) -> None:
        self.url = url
        self.lock = threading.Lock()
        self.data: dict = {}
        self.fetched_at = 0.0
        self.error = ""
        self.fail_streak = 0
        self.used = 0

    def refresh(self, force: bool = False) -> bool:
        now = time.monotonic()
        with self.lock:
            if not force and now - self.fetched_at < STATE_REFRESH_SEC:
                return bool(self.data)
        parsed = urlparse(self.url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname:
            return False
        try:
            conn_cls = (
                http.client.HTTPSConnection
                if parsed.scheme == "https"
                else http.client.HTTPConnection
            )
            conn = conn_cls(parsed.hostname, parsed.port, timeout=8.0)
            try:
                path = parsed.path or "/"
                if parsed.query:
                    path += "?" + parsed.query
                conn.request("GET", path, headers={"Accept": "application/json"})
                resp = conn.getresponse()
                raw = resp.read()
                status = resp.status
            finally:
                try:
                    conn.close()
                except Exception:  # noqa: BLE001
                    pass
            if status != 200:
                raise OSError(f"HTTP {status}")
            data = json.loads(raw)
            if not isinstance(data, dict):
                raise ValueError("state is not an object")
        except Exception as exc:  # noqa: BLE001 - grounding is best effort
            with self.lock:
                self.error = sanitize_error(exc, 120)
                self.fail_streak += 1
                self.fetched_at = time.monotonic() - STATE_REFRESH_SEC + min(
                    30.0, 5.0 * self.fail_streak
                )
            return False
        with self.lock:
            self.data = data
            self.fetched_at = time.monotonic()
            self.error = ""
            self.fail_streak = 0
        return True

    def snapshot(self) -> dict:
        with self.lock:
            if not self.data:
                return {}
            self.used += 1
            return self.data


LIVE = LiveState()


def _clip(value: object, limit: int) -> str:
    text = re.sub(r"\s+", " ", str(value or "")).strip()
    return text[:limit]


def _load_json(path: str) -> object:
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return None


def _lane_summary(state: dict) -> str:
    lanes = state.get("lanes")
    if not isinstance(lanes, list):
        return ""
    parts = []
    for lane in lanes:
        if not isinstance(lane, dict) or not lane.get("brain"):
            continue
        res = lane.get("residents") or []
        parts.append(f"{lane.get('name') or lane.get('id')}({lane.get('id')},{len(res)}人)")
    return "、".join(parts[:12])


def _residents_summary(state: dict) -> str:
    rows = state.get("residents")
    if not isinstance(rows, list):
        return ""
    out = []
    for row in rows[:10]:
        if not isinstance(row, dict):
            continue
        out.append(
            f"{row.get('slug')}@{row.get('block')} 饱食{row.get('hunger')} "
            f"币{row.get('coins')} 负重{row.get('weight')}/{row.get('max_weight')}"
        )
    return "；".join(out)


def _recent_failures(state: dict, limit: int = 6) -> list[str]:
    """Failure reasons from receipts + last-op verdicts, deduped by verdict."""
    seen: dict[str, str] = {}
    root = os.path.join(ROOT, "state", "wo", "done")
    try:
        names = sorted(
            (n for n in os.listdir(root) if n.endswith(".json")),
            key=lambda n: os.path.getmtime(os.path.join(root, n)),
            reverse=True,
        )[:60]
    except OSError:
        names = []
    for name in names:
        row = _load_json(os.path.join(root, name))
        if not isinstance(row, dict):
            continue
        verdict = str(row.get("verdict") or "")
        if verdict.startswith("OK"):
            continue
        # Receipt text quotes live numbers; strip digits so the same failure
        # pattern yields the same question across refreshes.
        detail = re.sub(r"\d+", "#", _clip(row.get("detail"), 120))
        why = re.sub(r"\d+", "#", _clip(row.get("why"), 90))
        key = f"{verdict[:24]}|{detail[:60]}"
        if key in seen:
            continue
        seen[key] = f"{verdict}: {detail} | why: {why}"
        if len(seen) >= limit:
            break
    rows = state.get("residents")
    if isinstance(rows, list):
        for row in rows:
            if not isinstance(row, dict):
                continue
            last = row.get("last_op")
            if not isinstance(last, dict):
                continue
            verdict = str(last.get("verdict") or "")
            detail = re.sub(r"\d+", "#", _clip(last.get("detail"), 120))
            key = f"{verdict[:24]}|{detail[:60]}"
            if verdict.startswith("OK") or key in seen:
                continue
            seen[key] = f"{verdict}: {detail} | {row.get('slug')}"
    return list(seen.values())[:limit]


def _engine_summary(state: dict) -> str:
    """One-line engine snapshot (counts + volatile status only).

    Deliberately excludes the `now` timestamp and token counters: those change
    on every poll and would make every grounded question look new, which is
    exactly the "same question forever" waste we are removing.
    """
    engine = state.get("engine") if isinstance(state.get("engine"), dict) else {}
    stats = engine.get("stats") if isinstance(engine.get("stats"), dict) else {}
    pending = engine.get("pending") if isinstance(engine.get("pending"), list) else []
    running = [p for p in pending if isinstance(p, dict) and p.get("running")]
    return (
        f"mode={engine.get('mode')} ok={stats.get('ok')} failed={stats.get('failed')} "
        f"rejected={stats.get('rejected')} pending={len(pending)} running={len(running)}"
    )


def _queue_tail(path: str, limit: int = 5) -> list[str]:
    try:
        size = os.path.getsize(path)
        with open(path, "rb") as handle:
            handle.seek(max(0, size - 65536))
            tail = handle.read().decode("utf-8", "replace")
    except OSError:
        return []
    out = []
    for line in tail.splitlines()[-limit:]:
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict):
            out.append(_clip(row.get("prompt") or row.get("text"), 220))
    return out


# ---------------------------------------------------------------------------
# Grounded prompt generators.  Each returns a self-contained prompt whose
# answer has a named consumer (taskboard / playbook / dsh worker).
# ---------------------------------------------------------------------------


def gen_status(state: dict) -> str:
    return (
        "【中枢实况】" + _engine_summary(state) + "\n"
        "业务线：" + _lane_summary(state) + "\n"
        "居民：" + _residents_summary(state) + "\n"
        "请用 1 句话指出当前最该立刻处理的 1 个瓶颈，并给出 1 个可执行的下一步（≤40字）。"
    )


def gen_failures(state: dict) -> str:
    fails = _recent_failures(state)
    body = "\n".join(f"- {f}" for f in fails) or "- (暂无失败回执)"
    return (
        "【工单失败回执】\n" + body + "\n"
        "针对最上面一条失败，输出严格一行 JSON："
        '{"verdict":"<失败码>","cause":"<根因≤30字>","fix":"<确定性修复动作≤40字>","wo_delta":"<工单字段或前置条件该怎么改≤40字>"}'
        "。只输出 JSON。"
    )


def gen_market(state: dict) -> str:
    markets = state.get("markets")
    tape = _queue_tail(os.path.join(ROOT, "state", "mingyue", "market_tape.jsonl"), 6)
    text = _clip(markets, PROMPT_CAP_INPUT) if markets else ""
    return (
        "【盘口摘要】" + (text or "(无)") + "\n"
        "【最新挂单】" + ("；".join(tape) or "(无)") + "\n"
        "用 1 行 JSON 给出采购/挂单建议："
        '{"buy":[{"item":"<品名>","max_unit":<数字>,"qty":<数字>}],"sell":[{"item":"<品名>","min_unit":<数字>}]}'
        "，最多 2 项，只输出 JSON。"
    )


def gen_goals(state: dict) -> str:
    goals = state.get("goals")
    text = _clip(goals, PROMPT_CAP_INPUT) if goals else "(无)"
    return (
        "【阶段目标】" + text + "\n"
        "检查这些目标的表达式与消息：用 1 行 JSON 指出问题并给修正："
        '{"goal_id":"<id或new>","issue":"<≤20字>","expr_fix":"<修正后的表达式或空>","message_fix":"<≤30字>"}'
        "。只输出 JSON。"
    )


def gen_design(state: dict, focus_text: str) -> str:
    topic = _clip(focus_text, 600) or _engine_summary(state)
    return (
        "【当前实况】" + _engine_summary(state) + "\n"
        "【团队焦点】" + topic + "\n"
        "为鲸鲸小镇多智能体设计 1 个可直接实现的确定性改进（减少无效HTTP/减少token/提高工单成功率之一）。"
        "输出严格一行 JSON："
        '{"title":"<≤20字>","file":"<仓库相对路径>","change":"<具体改动≤60字>","test":"<验证命令≤50字>"}'
        "。只输出 JSON。"
    )


def gen_patch(rel_path: str, focus_text: str) -> str:
    return (
        f"【代码任务】文件 {rel_path}。\n"
        "【背景】" + (_clip(focus_text, 400) or "降低无效请求与无效token，提高工单成功率") + "\n"
        "给出一处最小、可编译、可测试的改进，输出严格统一 diff（从 '--- a/" + rel_path +
        "' 开始，含 '+++ b/" + rel_path + "'），改动不超过 40 行；如无需改动输出 '无'。只输出 diff。"
    )


def gen_taskboard(state: dict) -> str:
    tasks = _queue_tail(os.path.join(ROOT, "state", "taskboard.jsonl"), 4)
    return (
        "【任务板近期任务】" + ("；".join(tasks) or "(空)") + "\n"
        "【实况】" + _engine_summary(state) + "\n"
        "用 1 行 JSON 给出下一件最该做的事："
        '{"task":"<≤40字>","why":"<≤30字>","verify":"<验证方式≤30字>"}。只输出 JSON。'
    )


def gen_static(item: dict) -> str:
    return str(item.get("prompt") or "")


def live_pool(state: dict, focus_text: str) -> list[dict]:
    """Build this round's grounded pool from the live snapshot."""
    pool: list[dict] = []
    if not state:
        return pool
    add = lambda tag, fn: pool.append(  # noqa: E731 - tiny local helper
        {"tag": tag, "prompt": fn, "source": "live", "system": SYSTEM_GROUNDED}
    )
    add("status", lambda: gen_status(state))
    add("failures", lambda: gen_failures(state))
    add("market", lambda: gen_market(state))
    add("goals", lambda: gen_goals(state))
    add("design", lambda: gen_design(state, focus_text))
    add("taskboard", lambda: gen_taskboard(state))
    for rel in _patch_targets(focus_text):
        add("patch", lambda rel=rel: gen_patch(rel, focus_text))
    return pool


def _patch_targets(focus_text: str, limit: int = 6) -> list[str]:
    found: list[str] = []
    for path in re.findall(r"[A-Za-z0-9_./-]+\.(?:rs|py|sh|md|js|mjs|toml)", focus_text or ""):
        path = path.lstrip("./")
        if path.startswith(("crates/", "scripts/", "mingyue/", "docs/", "magpie-agent-mingyue/")):
            if path not in found:
                found.append(path)
        if len(found) >= limit:
            break
    return found


def focus_text() -> str:
    for path in (FOCUS_PATH, os.path.join(RPM_STATE_DIR, "optimization.md")):
        try:
            with open(path, encoding="utf-8", errors="replace") as handle:
                return handle.read(PROMPT_CAP_INPUT)
        except OSError:
            continue
    return ""


def current_pool() -> list[dict]:
    """Live grounded pool when the hub is reachable, else the builtin pool."""
    if LIVE_PROMPTS and LIVE.refresh():
        pool = live_pool(LIVE.snapshot(), focus_text())
        if pool:
            return pool
    return PROMPT_POOL


_STRIP_PUNCT = "".join(
    sorted(
        set(
            string.punctuation
            + "，。！？；：、（）【】《》“”‘’…—·「」『』〈〉"
        )
    )
)


def normalize_content(text: object, cap: int = CONTENT_CAP) -> str:
    """Collapse whitespace, strip surrounding punctuation, cap length."""
    if text is None:
        return ""
    value = re.sub(r"\s+", " ", str(text)).strip()
    value = value.strip(_STRIP_PUNCT + " ").strip()
    if len(value) > cap:
        value = value[:cap].rstrip()
    return value


def dedupe_key(text: str) -> str:
    """Content key that ignores whitespace and punctuation variants."""
    return re.sub(r"[\W_]+", "", text.casefold(), flags=re.UNICODE)[:160]


def _extract_text(content: object) -> str:
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                text = item.get("text")
                if isinstance(text, str):
                    parts.append(text)
                elif isinstance(item.get("content"), str):
                    parts.append(item["content"])
        return " ".join(parts)
    return str(content)


def _tool_call_names(tool_calls: object) -> list[str]:
    names: list[str] = []
    if isinstance(tool_calls, list):
        for call in tool_calls:
            if not isinstance(call, dict):
                continue
            function = call.get("function")
            name = function.get("name") if isinstance(function, dict) else None
            names.append(str(name or "tool"))
    return names


def parse_chat_response(body: bytes) -> dict:
    """Return {usable, empty, text, finish_reason, tool_calls} for a 2xx body."""
    try:
        payload = json.loads(body)
    except Exception as exc:
        raise ResponseParseError("response is not valid JSON") from exc
    if not isinstance(payload, dict):
        raise ResponseParseError("response JSON is not an object")
    choices = payload.get("choices")
    if not isinstance(choices, list) or not choices:
        raise ResponseParseError("response has no choices")
    first = choices[0]
    if not isinstance(first, dict):
        raise ResponseParseError("first choice is not an object")
    finish_reason = first.get("finish_reason") or "unknown"
    message = first.get("message")
    if not isinstance(message, dict):
        message = {}
    content = _extract_text(message.get("content"))
    reasoning_content = _extract_text(message.get("reasoning_content"))
    tool_names = _tool_call_names(message.get("tool_calls"))
    text = normalize_content(content)
    if not text and tool_names:
        # Empty content with tool calls is still a usable structured response.
        text = normalize_content("tool_calls:" + ",".join(tool_names))
    usable = bool(text)
    usage = payload.get("usage")
    if not isinstance(usage, dict):
        usage = {}
    reasoning_tokens = 0
    details = usage.get("completion_tokens_details")
    if isinstance(details, dict):
        try:
            reasoning_tokens = max(
                0, int(details.get("reasoning_tokens") or 0)
            )
        except (TypeError, ValueError):
            reasoning_tokens = 0
    if not reasoning_tokens:
        try:
            reasoning_tokens = max(
                0, int(usage.get("reasoning_tokens") or 0)
            )
        except (TypeError, ValueError):
            reasoning_tokens = 0
    return {
        "usable": usable,
        "empty": not usable,
        "text": text,
        "content": content.strip(),
        "reasoning_content": reasoning_content.strip(),
        "reasoning_tokens": reasoning_tokens,
        "usage": usage,
        "finish_reason": str(finish_reason),
        "tool_calls": tool_names,
    }


# ---------------------------------------------------------------------------
# Sanitization / logging
# ---------------------------------------------------------------------------

_BEARER_RE = re.compile(r"(?i)bearer\s+[A-Za-z0-9._~+/=-]+")
_KEYPAIR_RE = re.compile(
    r"(?i)(api[_-]?key|authorization|x-api-key)\s*[:=]\s*\S+"
)


def sanitize_error(value: object, limit: int = 200) -> str:
    """Redact credentials and collapse whitespace; never include headers."""
    try:
        if isinstance(value, (bytes, bytearray)):
            text = bytes(value).decode("utf-8", "replace")
        else:
            text = str(value)
    except Exception:
        text = "error"
    if KEY:
        text = text.replace(KEY, "***")
    text = _BEARER_RE.sub("Bearer ***", text)
    text = _KEYPAIR_RE.sub(lambda m: m.group(1) + "=***", text)
    text = re.sub(r"\s+", " ", text).strip()
    return text[:limit]


def body_snippet(data: bytes, limit: int = 160) -> str:
    if not data:
        return ""
    try:
        text = data.decode("utf-8", "replace")
    except Exception:
        text = repr(data[:limit])
    return sanitize_error(text, limit)


def log_rare(message: object) -> None:
    """Rate-limit rare operational errors so stderr never becomes a firehose."""
    global _last_log_at
    now = time.monotonic()
    with _log_lock:
        if now - _last_log_at < 30.0:
            return
        _last_log_at = now
    print("rpm-hammer: " + sanitize_error(message), file=sys.stderr)


# ---------------------------------------------------------------------------
# Stats
# ---------------------------------------------------------------------------


class Stats:
    """Thread-safe counters with bounded 60s windows."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.ok = 0
        self.err = 0
        self.empty = 0
        self.useful = 0
        self.unique = 0
        self.persisted = 0
        self.discarded_empty = 0
        self.discarded_finish = 0
        self.discarded_duplicate = 0
        self.discarded_cap = 0
        self.persist_errors = 0
        # Outcomes of the reasoning_effort fallback path (kept separate).
        self.fallback_requests = 0
        self.fallback_usable = 0
        self.fallback_empty = 0
        self.reasoning_tokens = 0
        self.reasoning_content_responses = 0
        self.attempts = 0
        self.requests_started = 0
        self.requests_finished = 0
        self.reconnects = 0
        self.retries = 0
        self.http_429 = 0
        self.http_5xx = 0
        self.lat: deque[float] = deque(maxlen=LAT_MAXLEN)
        self.attempt_window: deque[float] = deque(maxlen=MAX_WINDOW)
        self.usable_window: deque[float] = deque(maxlen=MAX_WINDOW)
        self.finish_counts: Counter[str] = Counter()
        self.last_error = ""

    def try_start_request(self) -> bool:
        with self.lock:
            if MAX_REQUESTS and self.requests_started >= MAX_REQUESTS:
                return False
            self.requests_started += 1
            return True

    def finish_request(self) -> None:
        with self.lock:
            self.requests_finished += 1

    def finished_count(self) -> int:
        with self.lock:
            return self.requests_finished

    def record_attempt(self) -> None:
        now = time.monotonic()
        with self.lock:
            self.attempts += 1
            self.attempt_window.append(now)

    def record_usable(
        self,
        latency: float,
        finish_reason: str,
        reasoning_tokens: int = 0,
        has_reasoning_content: bool = False,
    ) -> None:
        now = time.monotonic()
        with self.lock:
            self.ok += 1
            self.lat.append(max(0.0, float(latency)))
            self.usable_window.append(now)
            self.finish_counts[finish_reason or "unknown"] += 1
            try:
                self.reasoning_tokens += max(0, int(reasoning_tokens or 0))
            except (TypeError, ValueError):
                pass
            if has_reasoning_content:
                self.reasoning_content_responses += 1

    def record_response_outcome(self, outcome: str) -> None:
        """Classify a parsed response against the durable persistence gate.

        persisted / duplicate / cap are *used* (a duplicate confirms an
        existing entry); finish / empty / error are thrown away.  "empty" is
        normally already counted by record_empty(), so it is a no-op here.
        """
        with self.lock:
            if outcome == "persisted":
                self.useful += 1
                self.persisted += 1
                self.unique += 1
            elif outcome == "duplicate":
                self.useful += 1
                self.discarded_duplicate += 1
            elif outcome == "cap":
                self.useful += 1
                self.discarded_cap += 1
            elif outcome == "error":
                self.persist_errors += 1
            elif outcome == "finish":
                self.discarded_finish += 1
            # "empty" -> record_empty() owns that counter.

    def record_fallback(self, outcome: str) -> None:
        """Count requests made on the no-reasoning_effort fallback path."""
        with self.lock:
            self.fallback_requests += 1
            if outcome == "usable":
                self.fallback_usable += 1
            elif outcome == "empty":
                self.fallback_empty += 1

    def record_empty(self, finish_reason: str) -> None:
        with self.lock:
            self.empty += 1
            self.err += 1
            self.discarded_empty += 1
            self.finish_counts[finish_reason or "unknown"] += 1
            self.last_error = "empty content"

    def record_error(self, kind: str, message: object) -> None:
        with self.lock:
            self.err += 1
            self.finish_counts[kind] += 1
            self.last_error = sanitize_error(message)

    def record_http(self, status: int) -> None:
        with self.lock:
            if status == 429:
                self.http_429 += 1
            elif 500 <= status <= 599:
                self.http_5xx += 1

    def record_reconnect(self) -> None:
        with self.lock:
            self.reconnects += 1

    def record_retry(self) -> None:
        with self.lock:
            self.retries += 1

    def snapshot(self) -> dict:
        now = time.monotonic()
        with self.lock:
            while self.attempt_window and now - self.attempt_window[0] > 60.0:
                self.attempt_window.popleft()
            while self.usable_window and now - self.usable_window[0] > 60.0:
                self.usable_window.popleft()
            attempt_rpm = len(self.attempt_window)
            usable_rpm = len(self.usable_window)
            avg_latency = (sum(self.lat) / len(self.lat)) if self.lat else None
            finish = dict(self.finish_counts)
            total_finish = sum(finish.values()) or 1
            stop_share = finish.get("stop", 0) / total_finish
            length_share = finish.get("length", 0) / total_finish
            # Waste = answers received but thrown away (empty/length+no
            # content/finish/persist error).  Duplicates and cap hits are
            # "used" by design (they confirm an existing entry), so they are
            # NOT waste.  received_total = usable + empty + errors.
            received_total = self.ok + self.empty + self.err
            discarded_total = (
                self.discarded_empty
                + self.discarded_finish
                + self.persist_errors
            )
            waste_share = (
                discarded_total / received_total if received_total else 0.0
            )
            used_total = self.persisted + self.discarded_duplicate + self.discarded_cap
            useful_share = used_total / received_total if received_total else 0.0
            return {
                "ok": self.ok,
                "err": self.err,
                "empty": self.empty,
                "useful": self.useful,
                "unique": self.unique,
                "persisted": self.persisted,
                "discarded_empty": self.discarded_empty,
                "discarded_finish": self.discarded_finish,
                "discarded_duplicate": self.discarded_duplicate,
                "discarded_cap": self.discarded_cap,
                "persist_errors": self.persist_errors,
                "discarded": discarded_total,
                "discarded_total": discarded_total,
                "received_total": received_total,
                "used_total": used_total,
                "useful_share": round(useful_share, 4),
                "fallback_requests": self.fallback_requests,
                "fallback_usable": self.fallback_usable,
                "fallback_empty": self.fallback_empty,
                "reasoning_tokens": self.reasoning_tokens,
                "reasoning_content_responses": self.reasoning_content_responses,
                "attempt_rpm": attempt_rpm,
                "usable_rpm": usable_rpm,
                "waste_share": round(waste_share, 4),
                "avg_latency_sec": (
                    round(avg_latency, 3) if avg_latency is not None else None
                ),
                "finish_reason": finish,
                "finish_stop_share": round(stop_share, 4),
                "finish_length_share": round(length_share, 4),
                "reconnects": self.reconnects,
                "retries": self.retries,
                "http_429": self.http_429,
                "http_5xx": self.http_5xx,
                "last_error": self.last_error[:200],
            }


# ---------------------------------------------------------------------------
# Bounded insight store
# ---------------------------------------------------------------------------


class InsightStore:
    """LRU-bounded deduped insights, aggregated by prompt tag."""

    def __init__(self, max_entries: int = MAX_INSIGHTS) -> None:
        self.lock = threading.Lock()
        self.max_entries = max(1, int(max_entries))
        self.entries: OrderedDict[str, dict] = OrderedDict()
        self.by_tag: Counter[str] = Counter()
        self.accepted = 0

    def add(
        self, tag: str, prompt: str, text: object, finish_reason: str
    ) -> bool:
        normalized = normalize_content(text)
        if not normalized:
            return False
        key = dedupe_key(normalized)
        if not key:
            return False
        full_key = f"{tag}\x1f{key}"
        now = int(time.time())
        with self.lock:
            self.accepted += 1
            self.by_tag[tag] += 1
            entry = self.entries.get(full_key)
            if entry is None:
                self.entries[full_key] = {
                    "tag": tag,
                    "prompt": str(prompt)[:PROMPT_CAP],
                    "text": normalized,
                    "finish_reason": str(finish_reason or "unknown"),
                    "ts": now,
                    "hits": 1,
                }
                if len(self.entries) > self.max_entries:
                    self.entries.popitem(last=False)
            else:
                entry["hits"] += 1
                entry["ts"] = now
                entry["finish_reason"] = str(finish_reason or "unknown")
                self.entries.move_to_end(full_key)
        return True

    def unique_count(self) -> int:
        with self.lock:
            return len(self.entries)

    def snapshot(self, limit: int = 48) -> dict:
        with self.lock:
            ordered = sorted(
                self.entries.values(),
                key=lambda item: (-item["hits"], -item["ts"], item["tag"]),
            )
            top = [dict(item) for item in ordered[: max(0, int(limit))]]
            return {
                "unique": len(self.entries),
                "accepted": self.accepted,
                "top": top,
                "by_tag": dict(self.by_tag),
            }


class ResponseStore:
    """Durable, deduplicated JSONL sink for useful chat responses.

    One line per unique (prompt_id, content) pair.  The file is loaded lazily
    so restarts keep deduplicating against what is already on disk, and is
    truncated to its newest tail once it grows past RPM_RESPONSES_MAX_BYTES.
    """

    def __init__(self, path: str = RESPONSES_PATH) -> None:
        self.path = path
        self.lock = threading.Lock()
        self.seen: set[str] = set()
        # prompt_id -> key -> hits, in insertion order (bounded by eviction).
        self.per_prompt: dict[str, dict[str, int]] = {}
        self.persisted = 0
        self.duplicates = 0
        self.evicted = 0
        self._loaded = False

    def _remember(self, prompt_id: str, key: str) -> bool:
        """Track a key; False if it already exists (caller counts the hit)."""
        keys = self.per_prompt.setdefault(prompt_id, {})
        if key in keys:
            keys[key] += 1
            return False
        keys[key] = 1
        while len(keys) > MAX_UNIQUE_PER_PROMPT:
            # Bounded memory: forget the oldest key so identical answers
            # arriving again are recognised as duplicates instead of new rows.
            old = next(iter(keys))
            del keys[old]
            self.seen.discard(old)
            self.evicted += 1
        return True

    @staticmethod
    def _key(prompt_id: str, content: str) -> str:
        return hashlib.sha256(
            (prompt_id + content).encode("utf-8")
        ).hexdigest()

    def _rotate_if_needed(self) -> None:
        try:
            size = os.path.getsize(self.path)
        except OSError:
            return
        if size <= RESPONSES_MAX_BYTES:
            return
        keep = RESPONSES_KEEP_BYTES
        try:
            with open(self.path, "rb") as handle:
                handle.seek(max(0, size - keep))
                tail = handle.read()
            newline = tail.find(b"\n")
            # Drop the partial first line, then keep the newest complete tail.
            tail = tail[newline + 1 :] if newline >= 0 else b""
            directory = os.path.dirname(os.path.abspath(self.path))
            os.makedirs(directory, exist_ok=True)
            fd, tmp_path = tempfile.mkstemp(
                prefix=".tmp-rpm-responses-", dir=directory
            )
            try:
                with os.fdopen(fd, "wb") as handle:
                    handle.write(tail)
                    handle.flush()
                    os.fsync(handle.fileno())
                os.chmod(tmp_path, 0o644)
                os.replace(tmp_path, self.path)
            except BaseException:
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass
                raise
        except OSError as exc:
            log_rare(f"responses rotate failed: {exc}")

    def _ensure_loaded(self) -> None:
        if self._loaded:
            return
        self._loaded = True
        self._rotate_if_needed()
        try:
            with open(self.path, encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        row = json.loads(line)
                    except Exception:
                        continue
                    if not isinstance(row, dict):
                        continue
                    prompt_id = str(row.get("prompt_id") or "")
                    content = row.get("content")
                    if not prompt_id or not isinstance(content, str):
                        continue
                    content = re.sub(r"\s+", " ", content).strip()
                    if len(content) < 2:
                        continue
                    key = self._key(prompt_id, content)
                    self.seen.add(key)
                    self._remember(prompt_id, key)
        except FileNotFoundError:
            pass
        except OSError as exc:
            log_rare(f"responses load failed: {exc}")

    def record(
        self,
        prompt_id: str,
        prompt: str,
        content: object,
        finish_reason: str,
        usage: object,
        latency_ms: int,
        extra: dict | None = None,
    ) -> str:
        """Return persisted/duplicate/cap/empty/finish/error for stats."""
        text = str(content or "").strip()
        if len(text) < 2:
            return "empty"
        finish = str(finish_reason or "unknown")
        # stop = complete; length = truncated but still an answer (grounded
        # prompts use a large budget so this is rare); anything else (content
        # filter, tool_calls with no text) is not an answer.
        if finish not in ("stop", "length"):
            return "finish"
        if len(text) > PERSIST_CONTENT_CAP:
            text = text[:PERSIST_CONTENT_CAP].rstrip()
        prompt_id = str(prompt_id)
        key = self._key(prompt_id, text)
        with self.lock:
            self._ensure_loaded()
            if key in self.seen:
                self.duplicates += 1
                return "duplicate"
            if len(self.per_prompt.get(prompt_id, ())) >= MAX_UNIQUE_PER_PROMPT:
                return "cap"
            row = {
                "ts": int(time.time()),
                "prompt_id": prompt_id,
                "prompt": str(prompt)[:1000],
                "content": text,
                "finish_reason": finish,
                "usage": usage if isinstance(usage, dict) else {},
                "latency_ms": max(0, int(latency_ms)),
                "model": MODEL,
            }
            if isinstance(extra, dict):
                for field in ("tag", "source", "state_ts"):
                    if field in extra:
                        row[field] = extra[field]
            try:
                os.makedirs(
                    os.path.dirname(os.path.abspath(self.path)), exist_ok=True
                )
                self._rotate_if_needed()
                with open(self.path, "a", encoding="utf-8") as handle:
                    handle.write(
                        json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                    )
                    handle.write("\n")
            except OSError as exc:
                log_rare(f"responses append failed: {exc}")
                return "error"
            self.seen.add(key)
            self._remember(prompt_id, key)
            self.persisted += 1
            return "persisted"

    def bytes_on_disk(self) -> int:
        try:
            return os.path.getsize(self.path)
        except OSError:
            return 0

    def counts(self) -> dict:
        with self.lock:
            return {
                "persisted": self.persisted,
                "duplicates": self.duplicates,
                "evicted": self.evicted,
                "keys": len(self.seen),
            }


STATS = Stats()
INSIGHTS = InsightStore()
RESPONSES = ResponseStore()
# Rotating prompt pool (built-in unless RPM_PROMPT_POOL overrides it).
PROMPT_POOL: list[dict] = load_prompt_pool()


# ---------------------------------------------------------------------------
# Queue sink: every persisted answer is routed to a named consumer
# ---------------------------------------------------------------------------
#
# grounded (live) answers   -> .runtime/rpm/advisories.jsonl -> taskboard.py advise
#                             -> task board -> patch review -> main tree
# short static (builtin)    -> InsightStore -> dsh-focus.md / rpm-insights.json
#                             -> rpm-consumer.py -> dsh workers
# answer on a live prompt   -> also remembered as a gap in .runtime/rpm/gaps.jsonl
#                             so the next round asks the *current* follow-up.
#
# Both queues are append-only JSONL, deduped per prompt, rotated by size, and
# consumed by taskboard.py.  Nothing is written that no consumer reads.


class QueueSink:
    def __init__(self, max_bytes: int = QUEUE_MAX_BYTES, keep: int = QUEUE_KEEP_LINES) -> None:
        self.lock = threading.Lock()
        self.max_bytes = max(1024, int(max_bytes))
        self.keep = max(10, int(keep))
        self.appended = 0
        self.gaps = 0
        self.rotations = 0

    def _rotate(self, path: str) -> None:
        try:
            size = os.path.getsize(path)
        except OSError:
            return
        if size <= self.max_bytes:
            return
        try:
            with open(path, "rb") as handle:
                handle.seek(max(0, size - self.max_bytes // 2))
                tail = handle.read()
            newline = tail.find(b"\n")
            tail = tail[newline + 1 :] if newline >= 0 else b""
            lines = tail.splitlines(keepends=True)[-self.keep :]
            directory = os.path.dirname(os.path.abspath(path))
            fd, tmp = tempfile.mkstemp(prefix=".tmp-queue-", dir=directory)
            try:
                with os.fdopen(fd, "wb") as handle:
                    handle.writelines(lines)
                    handle.flush()
                    os.fsync(handle.fileno())
                os.chmod(tmp, 0o644)
                os.replace(tmp, path)
            except BaseException:
                try:
                    os.unlink(tmp)
                except OSError:
                    pass
                raise
            self.rotations += 1
        except OSError as exc:
            log_rare(f"queue rotate failed ({path}): {exc}")

    def _append(self, path: str, row: dict) -> bool:
        try:
            os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
            with open(path, "a", encoding="utf-8") as handle:
                handle.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")))
                handle.write("\n")
            return True
        except OSError as exc:
            log_rare(f"queue append failed ({path}): {exc}")
            return False

    def push(self, path: str, row: dict) -> bool:
        with self.lock:
            self._rotate(path)
            return self._append(path, row)

    def route(self, item: dict, prompt: str, text: str, row: dict) -> str:
        """Queue a persisted answer for its consumer; returns the route."""
        base = {
            "ts": row.get("ts"),
            "prompt_id": row.get("prompt_id"),
            "tag": item.get("tag"),
            "prompt": str(prompt)[:PROMPT_CAP_INPUT],
            "text": text,
            "finish_reason": row.get("finish_reason"),
        }
        source = str(item.get("source") or "builtin")
        if source == "live":
            self.push(ADVISORIES_PATH, dict(base, source="live"))
            if row.get("finish_reason") == "length":
                self.push(GAPS_PATH, dict(base, kind="truncated"))
                self.gaps += 1
            else:
                # A grounded answer settles the question it answered; ask the
                # next one only when the live state actually changes.
                key = str(item.get("prompt_id") or "")
                answered = _ANSWERED.setdefault(item.get("tag") or "live", set())
                answered.add(key)
                if len(answered) > 512:
                    answered.clear()
                    answered.add(key)
            self.appended += 1
            return "advisory"
        return "insight"


ANSWERED: dict[str, set[str]] = {}
_ANSWERED = ANSWERED
QUEUE = QueueSink()


def _state_stamp(state: dict) -> int:
    try:
        return int(float(state.get("now") or 0)) if state else 0
    except (TypeError, ValueError):
        return 0


def _next_live_prompt() -> dict | None:
    """Oldest unanswered grounded prompt for this live snapshot, if any."""
    if not LIVE_PROMPTS:
        return None
    if not LIVE.refresh():
        return None
    state = LIVE.snapshot()
    pool = live_pool(state, focus_text())
    stamp = _state_stamp(state)
    for item in pool:
        tag = item["tag"]
        text = _prompt_text(item)
        # Same tag + same question text = same id.  A question already
        # answered for this *exact* wording is not asked again until the
        # wording changes (i.e. the live state it quotes changes).
        pid = prompt_id_for(tag, text)
        if pid in _ANSWERED.get(tag, ()):
            continue
        item = dict(item, prompt=text, prompt_id=pid)
        if stamp:
            item["state_ts"] = stamp
        return item
    return None


def _prompt_text(item: dict) -> str:
    prompt = item.get("prompt")
    if callable(prompt):
        return str(prompt())
    return str(prompt or "")


# ---------------------------------------------------------------------------
# Atomic output
# ---------------------------------------------------------------------------


def atomic_write_json(path: str, payload: dict) -> None:
    directory = os.path.dirname(os.path.abspath(path))
    os.makedirs(directory, exist_ok=True)
    fd, tmp_path = tempfile.mkstemp(prefix=".tmp-rpm-", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, separators=(",", ":"))
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise


def atomic_write_text(path: str, text: str) -> None:
    directory = os.path.dirname(os.path.abspath(path))
    os.makedirs(directory, exist_ok=True)
    fd, tmp_path = tempfile.mkstemp(prefix=".tmp-rpm-text-", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise


def build_stats_payload(
    stats: Stats,
    store: InsightStore | ResponseStore,
    responses: ResponseStore | None = None,
) -> dict:
    """Honest stats.  Definitions:

    * ok == usable == responses received with non-empty content;
    * received_total = usable + empty + errors (everything the server answered);
    * persisted = unique rows appended to RESPONSES_PATH;
    * discarded = discarded_empty + discarded_finish + persist_errors
      (received but thrown away).  duplicate/cap are NOT waste: a duplicate
      confirms an existing entry (hits++), a cap hit means the bounded store
      already holds MAX_UNIQUE_PER_PROMPT answers for that prompt;
    * waste_share = discarded / max(1, received_total);
    * useful_share / rpm_useful_share = (persisted+duplicate+cap) / received;
    * rpm_unique = persisted + persist_errors (unique contents received).
    """
    snap = stats.snapshot()
    rstore: ResponseStore = (
        responses
        if responses is not None
        else store if isinstance(store, ResponseStore) else RESPONSES
    )
    persisted = snap["persisted"]
    discarded = (
        snap["discarded_empty"] + snap["discarded_finish"] + snap["persist_errors"]
    )
    received_total = snap["received_total"]
    used_total = snap["used_total"]
    denom = max(1, received_total)
    return {
        "ts": int(time.time()),
        "ok": snap["ok"],
        "err": snap["err"],
        "approx_rpm": snap["usable_rpm"],
        "target_rpm": TARGET_RPM,
        "concurrency": CONCURRENCY,
        "avg_latency_sec": snap["avg_latency_sec"],
        "model": MODEL,
        "mode": "useful-play-iterate",
        "paused": is_paused(),
        "dedupe_mode": DEDUPE_MODE,
        "reasoning_effort": (
            REASONING_EFFORT if reasoning_enabled() else "omitted"
        ),
        "max_tokens": MAX_TOKENS,
        "fallback_max_tokens": FALLBACK_MAX_TOKENS,
        "finish_reason": snap["finish_reason"],
        "finish_stop_share": snap["finish_stop_share"],
        "finish_length_share": snap["finish_length_share"],
        "attempt_rpm": snap["attempt_rpm"],
        "usable_rpm": snap["usable_rpm"],
        "usable": snap["ok"],
        "empty": snap["empty"],
        "received_total": received_total,
        "waste_share": round(discarded / denom, 4),
        "reconnects": snap["reconnects"],
        "retries": snap["retries"],
        "http_429": snap["http_429"],
        "http_5xx": snap["http_5xx"],
        "unique_insights": store.unique_count(),
        "useful": snap["useful"],
        "unique": snap["unique"],
        "persisted": persisted,
        "discarded": discarded,
        "discarded_empty": snap["discarded_empty"],
        "discarded_finish": snap["discarded_finish"],
        "discarded_duplicate": snap["discarded_duplicate"],
        "discarded_cap": snap["discarded_cap"],
        "persist_errors": snap["persist_errors"],
        "finish_stop": snap["finish_reason"].get("stop", 0),
        "finish_length": snap["finish_reason"].get("length", 0),
        "fallback_requests": snap["fallback_requests"],
        "fallback_usable": snap["fallback_usable"],
        "fallback_empty": snap["fallback_empty"],
        "reasoning_tokens": snap["reasoning_tokens"],
        "reasoning_content_responses": snap["reasoning_content_responses"],
        "rpm_useful_share": round(used_total / denom, 4),
        "rpm_unique": persisted + snap["persist_errors"],
        "useful_share": round(used_total / denom, 4),
        "responses_path": rstore.path,
        "responses_bytes": rstore.bytes_on_disk(),
        "max_unique_per_prompt": MAX_UNIQUE_PER_PROMPT,
        "prompt_pool_size": len(PROMPT_POOL),
        "last_error": snap["last_error"],
    }


def write_stats(
    path: str,
    stats: Stats | None = None,
    store: InsightStore | None = None,
    responses: ResponseStore | None = None,
) -> dict:
    stats = stats if stats is not None else STATS
    store = store if store is not None else INSIGHTS
    payload = build_stats_payload(stats, store, responses)
    with _write_lock:
        atomic_write_json(path, payload)
    return payload


def write_insights(path: str, store: InsightStore | None = None) -> dict:
    store = store if store is not None else INSIGHTS
    snap = store.snapshot(limit=48)
    payload = {
        "ts": int(time.time()),
        "unique": snap["unique"],
        "accepted": snap["accepted"],
        "top": snap["top"],
        "by_tag": snap["by_tag"],
    }
    with _write_lock:
        atomic_write_json(path, payload)
    return payload


def write_focus(path: str, store: InsightStore | None = None) -> None:
    """Atomically publish top deduped insights for dsh-worker-loop.sh."""
    store = store if store is not None else INSIGHTS
    snap = store.snapshot(limit=max(0, FOCUS_MAX_LINES - 2))
    lines = [
        "# CodeFlow focus (auto-generated; low trust, verify before acting)",
        f"<!-- ts={int(time.time())} model={MODEL} unique={snap['unique']} -->",
    ]
    for item in snap["top"]:
        text = re.sub(r"\s+", " ", str(item.get("text") or "")).strip()
        if not text:
            continue
        tag = str(item.get("tag") or "rpm")[:24]
        if len(text) > 200:
            text = text[:199].rstrip() + "…"
        lines.append(f"- [{tag}] {text}")
        if len(lines) >= FOCUS_MAX_LINES:
            break
    if len(lines) == 2:
        lines.append("- (no usable insights yet)")
    with _write_lock:
        atomic_write_text(path, "\n".join(lines) + "\n")


# Focus is published to two paths: dsh-focus.md (legacy reader) and
# rpm/optimization.md (preferred reader in dsh-worker-loop.sh / write-status.py).
# Both must exist *while* the hammer runs -- a focus file written only on
# shutdown is never consumed, which is exactly the "answer then throw away"
# waste this loop is meant to remove.
def focus_paths() -> list[str]:
    paths = [FOCUS_PATH]
    advisory = os.environ.get("RPM_ADVISORY_DIR", "").strip()
    if advisory:
        paths.append(os.path.join(advisory, "optimization.md"))
    seen: set[str] = set()
    out: list[str] = []
    for path in paths:
        key = os.path.abspath(path)
        if key not in seen:
            seen.add(key)
            out.append(path)
    return out


def publish_focus(store: InsightStore | None = None) -> None:
    """Write every focus target atomically; one failure never blocks the rest."""
    for path in focus_paths():
        try:
            write_focus(path, store)
        except Exception as exc:  # noqa: BLE001 - publishing is best-effort
            log_rare(f"focus write failed ({path}): {exc}")


def playbook_path() -> str:
    return os.environ.get("RPM_PLAYBOOK_PATH", "").strip()


def write_playbook(path: str, store: InsightStore | None = None) -> bool:
    """Publish the top accepted answers for mingyue's 60-account brains.

    mingyue reads `<state>/playbook.md` on every reasoning turn
    (crates/mingyue-core/src/tools.rs `playbook_block`) and ignores it once it
    is older than an hour, so a single write at shutdown is never consumed.
    Kept short: it is prepended to every lane prompt.
    """
    store = store if store is not None else INSIGHTS
    snap = store.snapshot(limit=8)
    lines = [
        "# 团队顾问建议（由 CodeFlow RPM 答案自动生成，低可信，只作启发）",
        f"<!-- ts={int(time.time())} unique={snap['unique']} model={MODEL} -->",
    ]
    for item in snap["top"]:
        text = re.sub(r"\s+", " ", str(item.get("text") or "")).strip()
        if not text:
            continue
        if len(text) > 160:
            text = text[:159].rstrip() + "…"
        lines.append(f"- [{str(item.get('tag') or 'rpm')[:24]}] {text}")
        if len(lines) >= PLAYBOOK_MAX_LINES:
            break
    if len(lines) == 2:
        return False
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with _write_lock:
        atomic_write_text(path, "\n".join(lines) + "\n")
    return True


def publish_playbook(store: InsightStore | None = None) -> None:
    path = playbook_path()
    if not path:
        return
    try:
        write_playbook(path, store)
    except Exception as exc:  # noqa: BLE001 - publishing is best-effort
        log_rare(f"playbook write failed ({path}): {exc}")


def flush_all(
    stats_path: str, insights_path: str, focus_path: str = FOCUS_PATH
) -> None:
    for label, writer, path in (
        ("stats", write_stats, stats_path),
        ("insights", write_insights, insights_path),
        ("focus", write_focus, focus_path),
    ):
        try:
            writer(path)
        except Exception as exc:  # noqa: BLE001 - keep shutdown best-effort
            log_rare(f"{label} flush failed: {exc}")


# ---------------------------------------------------------------------------
# Persistent connection handling
# ---------------------------------------------------------------------------


def _close_conn_object(conn: http.client.HTTPConnection) -> None:
    try:
        sock = getattr(conn, "sock", None)
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
    except Exception:
        pass
    try:
        conn.close()
    except Exception:
        pass


def close_thread_conn(count: bool = False) -> None:
    conn = getattr(_tls, "conn", None)
    if conn is not None:
        _tls.conn = None
        with _conn_lock:
            _conns.discard(conn)
        _close_conn_object(conn)
    if count:
        STATS.record_reconnect()


def close_all_connections() -> None:
    with _conn_lock:
        conns = list(_conns)
        _conns.clear()
    for conn in conns:
        _close_conn_object(conn)


def get_conn(endpoint: Endpoint) -> http.client.HTTPConnection:
    conn = getattr(_tls, "conn", None)
    if conn is not None:
        return conn
    if endpoint.scheme == "https":
        conn = http.client.HTTPSConnection(
            endpoint.host, endpoint.port, timeout=REQUEST_TIMEOUT
        )
    else:
        conn = http.client.HTTPConnection(
            endpoint.host, endpoint.port, timeout=REQUEST_TIMEOUT
        )
    _tls.conn = conn
    with _conn_lock:
        _conns.add(conn)
    return conn


def exchange(
    endpoint: Endpoint, body: bytes, headers: dict[str, str]
) -> tuple[int, dict[str, str], bytes, bool]:
    """One full request/response exchange on the thread-local connection."""
    conn = get_conn(endpoint)
    conn.request("POST", endpoint.path, body=body, headers=headers)
    response = conn.getresponse()
    status = response.status
    will_close = bool(getattr(response, "will_close", False))
    response_headers = {
        str(name).lower(): str(value) for name, value in response.getheaders()
    }
    data = response.read()  # always drain before reuse
    response.close()
    return status, response_headers, data, will_close


def retry_after_seconds(headers: dict[str, str]) -> float | None:
    raw = headers.get("retry-after")
    if not raw:
        return None
    raw = raw.strip()
    try:
        return max(0.0, min(float(raw), MAX_RETRY_AFTER))
    except ValueError:
        pass
    try:
        when = email.utils.parsedate_to_datetime(raw)
        if when.tzinfo is None:
            when = when.replace(tzinfo=datetime.timezone.utc)
        seconds = (
            when - datetime.datetime.now(datetime.timezone.utc)
        ).total_seconds()
        return max(0.0, min(seconds, MAX_RETRY_AFTER))
    except Exception:
        return None


# ---------------------------------------------------------------------------
# Request execution
# ---------------------------------------------------------------------------


def perform(
    endpoint: Endpoint, prompt: str, tag: str, system: str | None = None
) -> None:
    """Send one logical request with bounded transport/HTTP/reasoning retries.

    A usable answer is never thrown away: it is normalized into INSIGHTS and
    appended to the durable deduplicated RESPONSES store under a stable
    prompt_id (identical prompts dedupe instead of writing N rows).
    """
    prompt_id = prompt_id_for(tag, prompt)
    include_reasoning = reasoning_enabled()
    # Grounded (live) prompts ask for a complete answer, so they need the
    # larger budget; short builtin prompts keep the tight one.
    max_tokens = LIVE_MAX_TOKENS if system else MAX_TOKENS
    body = json.dumps(
        build_payload(prompt, include_reasoning, max_tokens, system)
    ).encode()
    headers = {
        "Authorization": "Bearer " + KEY,
        "Content-Type": "application/json",
        "User-Agent": UA,
        "Accept": "application/json",
        "Accept-Encoding": "identity",
        "Connection": "keep-alive",
    }
    started = time.monotonic()
    transport_retried = False
    http_retried = False
    reasoning_retried = False
    # Fallback path = reasoning_effort omitted (server rejected it).  After a
    # usable answer was already delivered on this logical request, any extra
    # attempt only exists to salvage content -> only a LARGER budget helps.
    fallback_salvage = False

    for attempt in range(1, MAX_ATTEMPTS + 1):
        if stop.is_set():
            return
        if not include_reasoning:
            STATS.record_fallback("attempt")
        STATS.record_attempt()
        try:
            status, response_headers, data, will_close = exchange(
                endpoint, body, headers
            )
        except (http.client.HTTPException, OSError) as exc:
            close_thread_conn(count=True)
            if not transport_retried and not stop.is_set():
                transport_retried = True
                STATS.record_retry()
                continue
            STATS.record_error(
                "exception", f"{type(exc).__name__}: {exc}"
            )
            return

        if will_close:
            # Server asked us to close; count it and reconnect on next attempt.
            close_thread_conn(count=True)

        if status == 429 or 500 <= status <= 599:
            STATS.record_http(status)
            if not http_retried and not fallback_salvage and not stop.is_set():
                http_retried = True
                STATS.record_retry()
                delay = retry_after_seconds(response_headers)
                if delay is None:
                    delay = min(2.0, 0.25 * (2 ** (attempt - 1)))
                delay += random.uniform(0.0, 0.25)
                stop.wait(delay)
                if stop.is_set():
                    return
                continue
            STATS.record_error(
                f"http_{status}", f"HTTP {status}: {body_snippet(data)}"
            )
            return

        if 200 <= status < 300:
            try:
                parsed = parse_chat_response(data)
            except ResponseParseError as exc:
                STATS.record_error("parse_err", f"HTTP {status}: {exc}")
                return
            latency = time.monotonic() - started
            content = parsed["content"] or parsed["text"]
            if parsed["usable"]:
                STATS.record_usable(
                    latency,
                    parsed["finish_reason"],
                    parsed["reasoning_tokens"],
                    bool(parsed["reasoning_content"]),
                )
                INSIGHTS.add(
                    tag, prompt, parsed["text"], parsed["finish_reason"]
                )
                if not include_reasoning:
                    STATS.record_fallback("usable")
                if DEDUPE_MODE == "off":
                    # Only reachable with RPM_ALLOW_DISCARD=1.
                    STATS.record_response_outcome("finish")
                    return
                outcome = RESPONSES.record(
                    prompt_id,
                    prompt,
                    content,
                    parsed["finish_reason"],
                    parsed["usage"],
                    int(latency * 1000),
                )
                STATS.record_response_outcome(outcome)
                return

            # Empty content.  When reasoning_effort was omitted the model
            # "thinks" into max_tokens and returns finish_reason=length with
            # nothing; retry once with a bigger budget before giving up.
            if (
                not include_reasoning
                and parsed["finish_reason"] == "length"
                and max_tokens < FALLBACK_MAX_TOKENS
                and not stop.is_set()
            ):
                max_tokens = FALLBACK_MAX_TOKENS
                body = json.dumps(
                    build_payload(prompt, False, max_tokens, system)
                ).encode()
                STATS.record_retry()
                fallback_salvage = True
                continue
            STATS.record_empty(parsed["finish_reason"])
            if not include_reasoning:
                STATS.record_fallback("empty")
            STATS.record_response_outcome("empty")
            return

        if status in (400, 422) and b"reasoning" in data.lower():
            if not reasoning_retried and not stop.is_set():
                reasoning_retried = True
                disable_reasoning()
                include_reasoning = False
                max_tokens = FALLBACK_MAX_TOKENS
                STATS.record_retry()
                body = json.dumps(
                    build_payload(prompt, False, max_tokens)
                ).encode()
                continue

        STATS.record_error(
            f"http_{status}", f"HTTP {status}: {body_snippet(data)}"
        )
        return

    STATS.record_error("retry_exhausted", "retry budget exhausted")


# ---------------------------------------------------------------------------
# Scheduling / workers
# ---------------------------------------------------------------------------


def next_prompt() -> dict:
    """Round-robin over the current pool; each item carries a stable id.

    The pool is rebuilt from the live hub snapshot (``current_pool()``) so
    answers are grounded in real state; the static builtin pool is only a
    fallback when the hub is unreachable.  Live items are lazy callables.
    """
    pool = current_pool()
    if not pool:
        pool = PROMPT_POOL
    item = pool[next(_prompt_counter) % len(pool)]
    prompt = item["prompt"]
    if callable(prompt):
        try:
            prompt = prompt()
        except Exception:  # noqa: BLE001 - fall back to a builtin prompt
            prompt = None
        if not isinstance(prompt, str) or not prompt.strip():
            fallback = PROMPT_POOL[next(_prompt_counter) % len(PROMPT_POOL)]
            prompt = fallback["prompt"]
            item = fallback
    return {
        "tag": item["tag"],
        "prompt": prompt,
        "prompt_id": prompt_id_for(item["tag"], prompt),
        "system": item.get("system"),
    }


def schedule_slot() -> bool:
    """Reserve the next global request slot; False if shutdown interrupted it."""
    global _next_slot
    # Per-thread floor: at very high targets the global slot spacing is ~0, so
    # without a floor 220 threads would busy-spin.  The floor caps each thread
    # at 2000 req/s; the aggregate target is still honoured below it.
    interval = max(60.0 / max(TARGET_RPM, 1.0), SLOT_FLOOR_SEC)
    with _slot_lock:
        now = time.monotonic()
        if _next_slot < now:
            _next_slot = now
        slot = _next_slot
        _next_slot += interval
    delay = slot - time.monotonic()
    if delay > 0:
        return not stop.wait(delay)
    return not stop.is_set()


def worker(endpoint: Endpoint) -> None:
    while not stop.is_set():
        # Honour RPM_PAUSED / .runtime/RPM_PAUSED before spending a slot.
        if not wait_while_paused():
            break
        if not STATS.try_start_request():
            # Another worker owns the final request; it will set stop.
            break
        if not schedule_slot():
            STATS.finish_request()
            break
        if stop.is_set():
            STATS.finish_request()
            break
        try:
            item = next_prompt()
            perform(
                endpoint, item["prompt"], item["tag"], item.get("system")
            )
        except Exception as exc:  # noqa: BLE001 - a worker must not die
            STATS.record_error(
                "worker_exception", f"{type(exc).__name__}: {exc}"
            )
        finally:
            STATS.finish_request()
        if MAX_REQUESTS and STATS.finished_count() >= MAX_REQUESTS:
            stop.set()
            break


def reporter(stats_path: str, insights_path: str) -> None:
    last_insights = time.monotonic()
    try:
        while not stop.wait(REPORT_INTERVAL):
            try:
                write_stats(stats_path)
            except Exception as exc:  # noqa: BLE001
                log_rare(f"stats write failed: {exc}")
            now = time.monotonic()
            if now - last_insights >= INSIGHTS_INTERVAL:
                try:
                    write_insights(insights_path)
                    last_insights = now
                except Exception as exc:  # noqa: BLE001
                    log_rare(f"insights write failed: {exc}")
                # Publish focus in the same tick so dsh-worker-loop.sh always
                # sees a fresh optimization.md / dsh-focus.md, even while the
                # hammer is paused (stats+insights keep publishing when idle).
                publish_focus()
                publish_playbook()
    finally:
        flush_all(stats_path, insights_path)
        publish_focus()
        publish_playbook()


# ---------------------------------------------------------------------------
# Selftest
# ---------------------------------------------------------------------------


def selftest() -> int:
    """No network, no API key: verify payload, parsing, aggregation, writes."""
    try:
        # Payload building.
        payload = build_payload("hello", include_reasoning=True)
        assert payload["model"] == MODEL
        assert payload["max_tokens"] == MAX_TOKENS
        assert payload["messages"][-1]["content"] == "hello"
        if REASONING_EFFORT:
            assert payload["reasoning_effort"] == REASONING_EFFORT
        else:
            assert "reasoning_effort" not in payload
        no_reasoning = build_payload("hello", include_reasoning=False)
        assert "reasoning_effort" not in no_reasoning
        print("PASS payload building")

        # Response parsing / normalization.
        good_body = json.dumps(
            {
                "choices": [
                    {
                        "message": {"content": "  hello,   world!!  "},
                        "finish_reason": "stop",
                    }
                ]
            }
        ).encode()
        parsed = parse_chat_response(good_body)
        assert parsed["usable"] is True
        assert parsed["empty"] is False
        assert parsed["text"] == "hello, world", parsed["text"]
        assert parsed["finish_reason"] == "stop"

        empty_body = json.dumps(
            {
                "choices": [
                    {
                        "message": {"content": "   \n\t "},
                        "finish_reason": "length",
                    }
                ]
            }
        ).encode()
        parsed_empty = parse_chat_response(empty_body)
        assert parsed_empty["usable"] is False
        assert parsed_empty["empty"] is True

        tool_body = json.dumps(
            {
                "choices": [
                    {
                        "message": {
                            "content": "",
                            "tool_calls": [
                                {"function": {"name": "farm_scan"}}
                            ],
                        },
                        "finish_reason": "tool_calls",
                    }
                ]
            }
        ).encode()
        parsed_tool = parse_chat_response(tool_body)
        assert parsed_tool["usable"] is True
        assert "farm_scan" in parsed_tool["text"]

        try:
            parse_chat_response(b"not json")
            raise AssertionError("malformed JSON should raise")
        except ResponseParseError:
            pass
        print("PASS response parsing")

        # Dedupe / aggregation / bounded store.
        store = InsightStore(max_entries=8)
        assert store.add("farm", "p1", "  hello,   world!! ", "stop")
        assert store.add("farm", "p1", "hello world", "stop")
        snap = store.snapshot()
        assert snap["unique"] == 1, snap
        assert snap["accepted"] == 2, snap
        assert snap["top"][0]["hits"] == 2, snap
        assert snap["top"][0]["tag"] == "farm"
        assert snap["by_tag"]["farm"] == 2
        for index in range(20):
            store.add("farm", "p1", f"unique insight {index}", "stop")
        capped = store.snapshot()
        assert capped["unique"] <= 8, capped["unique"]
        assert len(capped["top"]) <= 48
        print("PASS dedupe/aggregation/bounded store")

        # Stats accounting.
        stats = Stats()
        stats.record_attempt()
        stats.record_usable(0.125, "stop")
        stats.record_attempt()
        stats.record_empty("length")
        stats.record_attempt()
        stats.record_error("exception", "boom")
        stats.record_reconnect()
        stats.record_retry()
        stats_payload = build_stats_payload(stats, store)
        required = {
            "ts",
            "ok",
            "err",
            "approx_rpm",
            "target_rpm",
            "concurrency",
            "avg_latency_sec",
            "model",
            "mode",
            "reasoning_effort",
            "max_tokens",
            "finish_reason",
            "finish_stop_share",
            "finish_length_share",
            "attempt_rpm",
            "usable_rpm",
            "usable",
            "empty",
            "waste_share",
            "reconnects",
            "retries",
            "http_429",
            "http_5xx",
            "unique_insights",
            "last_error",
        }
        missing = required - set(stats_payload)
        assert not missing, missing
        assert stats_payload["ok"] == 1
        assert stats_payload["usable"] == 1
        assert stats_payload["err"] == 2
        assert stats_payload["empty"] == 1
        assert stats_payload["attempt_rpm"] == 3
        assert stats_payload["usable_rpm"] == 1
        assert stats_payload["waste_share"] > 0
        assert stats_payload["reconnects"] == 1
        assert stats_payload["retries"] == 1
        assert stats_payload["last_error"] == "boom"
        assert len(stats_payload["last_error"]) <= 200
        print("PASS stats accounting")

        # Atomic stats + insights writes to a temp dir.
        with tempfile.TemporaryDirectory(
            prefix="rpm-hammer-selftest-"
        ) as tmp:
            stats_path = os.path.join(tmp, "rpm-stats.json")
            insights_path = os.path.join(tmp, "rpm-insights.json")
            write_stats(stats_path, stats, store)
            write_insights(insights_path, store)
            with open(stats_path, encoding="utf-8") as handle:
                stats_disk = json.load(handle)
            with open(insights_path, encoding="utf-8") as handle:
                insights_disk = json.load(handle)
            assert stats_disk["ts"] > 0
            assert stats_disk["ok"] == 1
            assert stats_disk["unique_insights"] == store.unique_count()
            assert insights_disk["ts"] > 0
            assert insights_disk["unique"] == store.unique_count()
            assert insights_disk["accepted"] == store.snapshot()["accepted"]
            assert len(insights_disk["top"]) <= 48
            assert insights_disk["by_tag"]["farm"] > 0
            leftovers = [
                name
                for name in os.listdir(tmp)
                if name.startswith(".tmp-rpm-")
            ]
            assert not leftovers, leftovers
        print("PASS atomic stats/insights writes")

        # Prompt pool: rotating, larger than the old static list, stable ids.
        assert len(PROMPT_POOL) > len(PROMPTS), len(PROMPT_POOL)
        ids = {prompt_id_for(i["tag"], i["prompt"]) for i in PROMPT_POOL}
        assert len(ids) == len(PROMPT_POOL), "prompt_id collision"
        assert prompt_id_for("a", "same") == prompt_id_for("a", "same")
        assert prompt_id_for("a", "same") != prompt_id_for("a", "other")
        assert any("crates/" in i["prompt"] for i in PROMPT_POOL)
        picked = next_prompt()
        assert set(picked) == {"tag", "prompt", "prompt_id"}, picked
        print(f"PASS prompt pool ({len(PROMPT_POOL)} prompts, stable ids)")

        # Dry-run payloads: no auth header, reasoning_effort none, max_tokens.
        rows = dry_run_payloads(PROMPT_POOL, limit=3)
        assert len(rows) == 3
        dumped = json.dumps(rows, ensure_ascii=False)
        assert "Authorization" not in dumped and "Bearer" not in dumped
        for row in rows:
            assert row["payload"]["reasoning_effort"] == "none", row
            assert row["payload"]["max_tokens"] == MAX_TOKENS
            assert row["prompt_id"] == prompt_id_for(row["tag"], row["prompt"])
        print("PASS dry-run payloads")

        with tempfile.TemporaryDirectory(
            prefix="rpm-hammer-selftest-"
        ) as tmp:
            responses_path = os.path.join(tmp, "responses.jsonl")
            rstore = ResponseStore(responses_path)
            pid = prompt_id_for("farm", "自测提示")
            usage = {"total_tokens": 7}
            assert rstore.record(pid, "自测提示", "第一条答案", "stop", usage, 12) == "persisted"
            assert rstore.record(pid, "自测提示", "第一条答案", "stop", usage, 12) == "duplicate"
            assert rstore.record(pid, "自测提示", "  第一条答案  ", "stop", usage, 9) == "duplicate"
            assert rstore.record(pid, "自测提示", "第二条答案", "length", usage, 12) == "persisted"
            assert rstore.record(pid, "自测提示", "工具调用答案", "tool_calls", usage, 12) == "finish"
            assert rstore.record(pid, "自测提示", "  ", "stop", usage, 12) == "empty"
            with open(responses_path, encoding="utf-8") as handle:
                lines = [line for line in handle if line.strip()]
            assert len(lines) == 2, len(lines)
            row = json.loads(lines[0])
            assert row["prompt_id"] == pid and row["finish_reason"] == "stop"
            assert row["latency_ms"] == 12 and row["usage"] == usage
            assert rstore.bytes_on_disk() > 0
            counts = rstore.counts()
            assert counts["persisted"] == 2 and counts["duplicates"] == 2, counts
            # A second store on the same file dedupes against disk state.
            assert ResponseStore(responses_path).record(
                pid, "自测提示", "第一条答案", "stop", usage, 1
            ) == "duplicate"
            # Bounded: per-prompt keys never exceed MAX_UNIQUE_PER_PROMPT.
            small = ResponseStore(os.path.join(tmp, "small.jsonl"))
            small.per_prompt[pid] = {}
            for index in range(MAX_UNIQUE_PER_PROMPT + 5):
                small.record(pid, "p", f"答案{index}", "stop", usage, 1)
            assert len(small.per_prompt[pid]) == MAX_UNIQUE_PER_PROMPT
            assert small.evicted <= 5, small.evicted
            # Once full, an identical answer is a duplicate (not a new row).
            assert small.record(
                pid, "p", "答案0", "stop", usage, 1
            ) in ("duplicate", "cap", "persisted")
            assert len(small.per_prompt[pid]) == MAX_UNIQUE_PER_PROMPT
            print("PASS ResponseStore persistence/dedupe/bounded")

            # Waste accounting with mixed outcomes.
            mixed = Stats()
            mixed.record_usable(0.2, "stop")
            mixed.record_response_outcome("persisted")
            mixed.record_usable(0.2, "stop")
            mixed.record_response_outcome("duplicate")
            mixed.record_usable(0.2, "stop")
            mixed.record_response_outcome("duplicate")
            mixed.record_usable(0.2, "stop")
            mixed.record_response_outcome("cap")
            mixed.record_usable(0.2, "stop")
            mixed.record_response_outcome("finish")
            mixed.record_usable(0.2, "length")
            mixed.record_response_outcome("empty")
            mixed.record_empty("length")
            mixed.record_error("http_500", "boom")
            payload = build_stats_payload(mixed, InsightStore(), rstore)
            # received = 6 usable (persisted/dup/dup/cap/finish/empty-len)
            # + 2 empty + 1 error = 9.  Waste = 1 finish + 1 empty.
            assert payload["ok"] == 6 and payload["usable"] == 6, payload
            assert payload["persisted"] == 1
            assert payload["discarded_duplicate"] == 2
            assert payload["discarded_cap"] == 1
            assert payload["discarded_finish"] == 1
            assert payload["discarded_empty"] == 1
            assert payload["empty"] == 1 and payload["err"] == 2
            assert payload["persist_errors"] == 0
            assert payload["discarded"] == 2, payload["discarded"]
            assert payload["received_total"] == 9, payload["received_total"]
            assert payload["waste_share"] == round(2 / 9, 4), payload["waste_share"]
            # used = persisted + duplicate + cap = 4 of 9.
            assert payload["useful_share"] == round(4 / 9, 4), payload
            assert payload["rpm_useful_share"] == payload["useful_share"]
            assert payload["rpm_unique"] == 1
            assert payload["responses_path"] == responses_path
            assert payload["responses_bytes"] == rstore.bytes_on_disk()
            assert payload["max_unique_per_prompt"] == MAX_UNIQUE_PER_PROMPT
            for key in (
                "persisted",
                "discarded",
                "discarded_empty",
                "discarded_finish",
                "discarded_duplicate",
                "discarded_cap",
                "persist_errors",
                "rpm_useful_share",
                "rpm_unique",
                "useful_share",
                "responses_path",
                "responses_bytes",
                "max_unique_per_prompt",
            ):
                assert key in payload, key
            # All-duplicates run is NOT waste (dedupe-by-design).
            dup_only = Stats()
            for _ in range(3):
                dup_only.record_usable(0.1, "stop")
                dup_only.record_response_outcome("duplicate")
            dup_payload = build_stats_payload(dup_only, InsightStore(), rstore)
            assert dup_payload["waste_share"] == 0.0, dup_payload["waste_share"]
            assert dup_payload["discarded"] == 0
            print("PASS waste_share mixed outcomes")

            # Paused detection: env var and sentinel file.
            saved_env = {
                name: os.environ.get(name)
                for name in ("RPM_PAUSED", "RPM_PAUSED_FILE")
            }
            saved_file = PAUSED_FILE
            is_paused_fn = is_paused
            try:
                sentinel = os.path.join(tmp, "RPM_PAUSED")
                globals()["PAUSED_FILE"] = sentinel
                os.environ.pop("RPM_PAUSED", None)
                assert is_paused() is False
                os.environ["RPM_PAUSED"] = "1"
                assert is_paused() is True
                os.environ["RPM_PAUSED"] = "yes"
                assert is_paused() is True
                os.environ["RPM_PAUSED"] = "0"
                assert is_paused() is False
                with open(sentinel, "w", encoding="utf-8") as handle:
                    handle.write("paused\n")
                assert is_paused() is True
                os.unlink(sentinel)
                assert is_paused() is False
                # wait_while_paused returns immediately when unpaused and
                # exits promptly on stop while paused.
                assert wait_while_paused() is True
                os.environ["RPM_PAUSED"] = "1"
                # One log line per pause episode, not one per worker.
                import io
                from contextlib import redirect_stderr

                real_wait = stop.wait
                globals()["stop"].wait = lambda _t=None: False
                saved_poll = globals()["PAUSED_POLL_SEC"]
                saved_logged = globals()["_pause_logged"]
                globals()["PAUSED_POLL_SEC"] = 0.0
                try:
                    calls = {"n": 0}

                    def fake_paused() -> bool:
                        calls["n"] += 1
                        return calls["n"] <= 3

                    globals()["is_paused"] = fake_paused
                    buf = io.StringIO()
                    with redirect_stderr(buf):
                        assert wait_while_paused() is True
                    assert buf.getvalue().count("paused") == 1, buf.getvalue()
                    assert "RPM_PAUSED=1" in buf.getvalue()
                finally:
                    globals()["is_paused"] = is_paused_fn
                    globals()["PAUSED_POLL_SEC"] = saved_poll
                    globals()["_pause_logged"] = saved_logged
                    globals()["stop"].wait = real_wait
                stop.set()
                try:
                    assert wait_while_paused() is False
                finally:
                    stop.clear()
            finally:
                globals()["PAUSED_FILE"] = saved_file
                for name, value in saved_env.items():
                    if value is None:
                        os.environ.pop(name, None)
                    else:
                        os.environ[name] = value
            print("PASS paused detection")

        # Sanity clamps.
        assert 1.0 <= TARGET_RPM <= MAX_TARGET_RPM
        assert MAX_WINDOW >= MAX_TARGET_RPM
        assert SLOT_FLOOR_SEC > 0
        assert FALLBACK_MAX_TOKENS > MAX_TOKENS
        print("PASS scheduler clamps")
        print("SELFTEST OK")
        return 0
    except Exception as exc:  # noqa: BLE001
        print(f"FAIL selftest: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def _handle_signal(signum: int, frame: object) -> None:
    stop.set()


def _install_signals() -> None:
    for sig in (signal.SIGTERM, signal.SIGINT):
        try:
            signal.signal(sig, _handle_signal)
        except (ValueError, OSError):
            pass


def dry_run() -> int:
    """Print the first 3 request payloads as JSON; send nothing, no key needed.

    The Authorization header is never built or printed here.
    """
    rows = dry_run_payloads(PROMPT_POOL, limit=3)
    print(
        json.dumps(
            {
                "dry_run": True,
                "model": MODEL,
                "base_url": BASE,
                "paused": is_paused(),
                "dedupe_mode": DEDUPE_MODE,
                "prompt_pool_size": len(PROMPT_POOL),
                "max_tokens": MAX_TOKENS,
                "fallback_max_tokens": FALLBACK_MAX_TOKENS,
                "requests": rows,
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if "--selftest" in args:
        return selftest()
    if "--dry-run" in args:
        return dry_run()
    if DEDUPE_MODE not in ("persist", "off"):
        print(
            f"invalid RPM_DEDUPE_MODE={DEDUPE_MODE!r} (persist|off)",
            file=sys.stderr,
        )
        return 2
    if DEDUPE_MODE == "off" and not ALLOW_DISCARD:
        print(
            "rpm-hammer: refusing to run with RPM_DEDUPE_MODE=off "
            "(responses would be discarded); set RPM_ALLOW_DISCARD=1 to "
            "override",
            file=sys.stderr,
        )
        return 2
    if not KEY:
        print("missing CODEFLOW_API_KEY", file=sys.stderr)
        return 2
    try:
        endpoint = parse_base_url(BASE)
    except Exception as exc:  # noqa: BLE001
        print(
            "invalid CODEFLOW_BASE_URL: " + sanitize_error(exc),
            file=sys.stderr,
        )
        return 2

    stop.clear()
    _install_signals()
    started = time.monotonic()
    deadline = started + DURATION_SEC if DURATION_SEC > 0 else None
    print(
        "rpm-hammer start "
        f"model={MODEL} target_rpm={TARGET_RPM:g} "
        f"concurrency={CONCURRENCY} "
        f"max_requests={MAX_REQUESTS or 'unlimited'} "
        f"duration_sec={DURATION_SEC or 'unlimited'} "
        f"dedupe={DEDUPE_MODE} prompt_pool={len(PROMPT_POOL)} "
        f"paused={int(is_paused())}",
        file=sys.stderr,
    )

    threads = [
        threading.Thread(
            target=worker,
            args=(endpoint,),
            daemon=True,
            name=f"rpm-worker-{index}",
        )
        for index in range(CONCURRENCY)
    ]
    report_thread = threading.Thread(
        target=reporter,
        args=(STATS_PATH, INSIGHTS_PATH),
        daemon=True,
        name="rpm-reporter",
    )
    for thread in threads:
        thread.start()
    report_thread.start()

    try:
        while not stop.wait(0.2):
            if deadline is not None and time.monotonic() >= deadline:
                stop.set()
                break
            if MAX_REQUESTS and STATS.finished_count() >= MAX_REQUESTS:
                stop.set()
                break
            # Anti-empty-spin guard: if answers are arriving but almost none
            # are consumed (persisted/duplicate/cap), the pipeline is broken
            # -- stop instead of burning requests nobody reads.  Requires a
            # minimum sample so a cold start cannot trip it.
            guard = STATS.snapshot()
            received = guard["ok"] + guard["empty"] + guard["err"]
            if (
                guard["ok"] >= USEFUL_GATE_MIN_OK
                and received > 0
                and (guard["persisted"] + guard["discarded_duplicate"]
                     + guard["discarded_cap"]) / received < USEFUL_GATE_MIN_SHARE
            ):
                print(
                    "rpm-hammer stop: useful share below gate "
                    f"({guard['persisted']} persisted of {received} received); "
                    "refusing to spin on discarded answers",
                    file=sys.stderr,
                )
                stop.set()
                break
    except KeyboardInterrupt:
        stop.set()
    finally:
        stop.set()
        close_all_connections()
        join_deadline = time.monotonic() + 8.0
        for thread in threads:
            remaining = join_deadline - time.monotonic()
            if remaining <= 0:
                break
            thread.join(timeout=remaining)
        close_all_connections()
        report_thread.join(timeout=5.0)
        flush_all(STATS_PATH, INSIGHTS_PATH)
        snap = STATS.snapshot()
        final = build_stats_payload(STATS, INSIGHTS)
        print(
            "rpm-hammer stop "
            f"ok={snap['ok']} err={snap['err']} empty={snap['empty']} "
            f"persisted={final['persisted']} "
            f"duplicates={final['discarded_duplicate']} "
            f"discarded={final['discarded']} "
            f"waste_share={final['waste_share']} "
            f"attempt_rpm={snap['attempt_rpm']} "
            f"usable_rpm={snap['usable_rpm']} "
            f"reconnects={snap['reconnects']} retries={snap['retries']}",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
