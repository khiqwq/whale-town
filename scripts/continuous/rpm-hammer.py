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


BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = max(1, _env_int("RPM_HAMMER_CONCURRENCY", 220))
TARGET_RPM = max(1.0, _env_float("RPM_TARGET", 5000.0))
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
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/3.0)")
MAX_TOKENS = max(1, _env_int("RPM_MAX_TOKENS", 96))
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
MAX_WINDOW = 30000  # 60s at 5000 RPM is ~5000; 30k is a safe bounded cap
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


# ---------------------------------------------------------------------------
# Payload / response handling
# ---------------------------------------------------------------------------


def build_payload(prompt: str, include_reasoning: bool = True) -> dict:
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
    if include_reasoning and REASONING_EFFORT:
        payload["reasoning_effort"] = REASONING_EFFORT
    return payload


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
        self.reasoning_tokens = 0
        self.reasoning_content_responses = 0
        self.attempts = 0
        self.requests_started = 0
        self.requests_finished = 0
        self.reconnects = 0
        self.retries = 0
        # Answers routed to a named consumer: advisory queue vs insight store.
        self.advisories = 0
        self.insight_routes = 0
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
        """Classify a parsed response against the durable persistence gate."""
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
                self.useful += 1
                self.persist_errors += 1
            elif outcome == "finish":
                self.discarded_finish += 1
            else:
                self.discarded_empty += 1

    def record_empty(self, finish_reason: str) -> None:
        with self.lock:
            self.empty += 1
            self.err += 1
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

    def record_route(self, route: str) -> None:
        with self.lock:
            if route == "advisory":
                self.advisories += 1
            else:
                self.insight_routes += 1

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
            if attempt_rpm:
                waste_share = max(0.0, 1.0 - (usable_rpm / attempt_rpm))
            else:
                waste_share = 0.0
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
                "advisories": self.advisories,
                "insight_routes": self.insight_routes,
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
        self.per_prompt: dict[str, set[str]] = {}
        self._loaded = False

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
                    self.per_prompt.setdefault(prompt_id, set()).add(key)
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
    ) -> str:
        """Return persisted/duplicate/cap/empty/finish/error for stats."""
        text = re.sub(r"\s+", " ", str(content or "")).strip()
        if len(text) < 2:
            return "empty"
        finish = str(finish_reason or "unknown")
        if finish not in ("stop", "length"):
            return "finish"
        if len(text) > PERSIST_CONTENT_CAP:
            text = text[:PERSIST_CONTENT_CAP].rstrip()
        prompt_id = str(prompt_id)
        key = self._key(prompt_id, text)
        with self.lock:
            self._ensure_loaded()
            if key in self.seen:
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
            self.per_prompt.setdefault(prompt_id, set()).add(key)
            return "persisted"

    def bytes_on_disk(self) -> int:
        try:
            return os.path.getsize(self.path)
        except OSError:
            return 0


STATS = Stats()
INSIGHTS = InsightStore()
RESPONSES = ResponseStore()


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


def build_stats_payload(stats: Stats, store: InsightStore) -> dict:
    snap = stats.snapshot()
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
        "reasoning_effort": (
            REASONING_EFFORT if reasoning_enabled() else "omitted"
        ),
        "max_tokens": MAX_TOKENS,
        "finish_reason": snap["finish_reason"],
        "finish_stop_share": snap["finish_stop_share"],
        "finish_length_share": snap["finish_length_share"],
        "attempt_rpm": snap["attempt_rpm"],
        "usable_rpm": snap["usable_rpm"],
        "usable": snap["ok"],
        "empty": snap["empty"],
        "waste_share": snap["waste_share"],
        "reconnects": snap["reconnects"],
        "retries": snap["retries"],
        "http_429": snap["http_429"],
        "http_5xx": snap["http_5xx"],
        "unique_insights": store.unique_count(),
        "useful": snap["useful"],
        "unique": snap["unique"],
        "persisted": snap["persisted"],
        "discarded": max(0, snap["ok"] - snap["persisted"]),
        "discarded_empty": snap["discarded_empty"],
        "discarded_finish": snap["discarded_finish"],
        "discarded_duplicate": snap["discarded_duplicate"],
        "discarded_cap": snap["discarded_cap"],
        "persist_errors": snap["persist_errors"],
        "finish_stop": snap["finish_reason"].get("stop", 0),
        "finish_length": snap["finish_reason"].get("length", 0),
        "reasoning_tokens": snap["reasoning_tokens"],
        "reasoning_content_responses": snap["reasoning_content_responses"],
        "rpm_useful_share": (
            round(snap["useful"] / snap["ok"], 4) if snap["ok"] else 0.0
        ),
        "rpm_unique": snap["unique"],
        "useful_share": (
            round(snap["useful"] / snap["ok"], 4) if snap["ok"] else 0.0
        ),
        "advisories": snap["advisories"],
        "insight_routes": snap["insight_routes"],
        "advisories_queue": ADVISORIES_PATH,
        "gaps_queue": GAPS_PATH,
        "live_prompts": LIVE_PROMPTS,
        "live_state_ok": bool(LIVE.data),
        "live_state_age_sec": (
            round(time.monotonic() - LIVE.fetched_at, 1) if LIVE.fetched_at else None
        ),
        "live_state_error": LIVE.error,
        "live_max_tokens": LIVE_MAX_TOKENS,
        "responses_path": RESPONSES_PATH,
        "responses_bytes": RESPONSES.bytes_on_disk(),
        "max_unique_per_prompt": MAX_UNIQUE_PER_PROMPT,
        "last_error": snap["last_error"],
    }


def write_stats(
    path: str, stats: Stats | None = None, store: InsightStore | None = None
) -> dict:
    stats = stats if stats is not None else STATS
    store = store if store is not None else INSIGHTS
    payload = build_stats_payload(stats, store)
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
    # Grounded answers already queued for taskboard.py: show the newest few so
    # workers/status see that the live prompts are producing consumed work.
    advisories = _queue_rows(ADVISORIES_PATH, 4)
    if advisories:
        lines.append("## 已入队待评审（advisories → taskboard）")
        for row in advisories:
            lines.append(f"- [{row.get('tag')}] {_clip(row.get('text'), 160)}")
    gaps = _queue_rows(GAPS_PATH, 3)
    if gaps:
        lines.append("## 待追问（截断/过短）")
        for row in gaps:
            lines.append(f"- [{row.get('tag')}] {_clip(row.get('text'), 120)}")
    with _write_lock:
        atomic_write_text(path, "\n".join(lines) + "\n")


def _queue_rows(path: str, limit: int) -> list[dict]:
    try:
        size = os.path.getsize(path)
        with open(path, "rb") as handle:
            handle.seek(max(0, size - 32768))
            tail = handle.read().decode("utf-8", "replace")
    except OSError:
        return []
    rows: list[dict] = []
    for line in tail.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict) and row.get("text"):
            rows.append(row)
    return rows[-max(0, int(limit)):]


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


def perform(endpoint: Endpoint, item: dict) -> None:
    """Send one logical request with bounded transport/HTTP/reasoning retries.

    A usable answer is never thrown away: it is normalized into INSIGHTS and
    appended to the durable deduplicated RESPONSES store under a stable
    prompt_id.  Answers to grounded (live) prompts are additionally routed to
    the advisories queue that taskboard.py turns into reviewed work.
    """
    prompt = _prompt_text(item)
    tag = str(item.get("tag") or "rpm")
    prompt_id = str(item.get("prompt_id") or prompt_id_for(tag, prompt))
    grounded = item.get("source") == "live"
    system = item.get("system") or (SYSTEM_GROUNDED if grounded else SYSTEM_SHORT)
    include_reasoning = reasoning_enabled()
    max_tokens = LIVE_MAX_TOKENS if grounded else MAX_TOKENS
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
    short_retried = False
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
                # A grounded answer that is obviously incomplete (cut off by
                # the token budget, or a fragment) is regenerated once with a
                # doubled budget instead of being persisted as junk.
                if (
                    grounded
                    and not short_retried
                    and (
                        parsed["finish_reason"] == "length"
                        or len(content.strip()) < LIVE_MIN_ANSWER
                    )
                    and not stop.is_set()
                ):
                    short_retried = True
                    max_tokens = min(max_tokens * 2, 4096)
                    STATS.record_retry()
                    body = json.dumps(
                        build_payload(prompt, include_reasoning, max_tokens, system)
                    ).encode()
                    continue
                outcome = RESPONSES.record(
                    prompt_id,
                    prompt,
                    content,
                    parsed["finish_reason"],
                    parsed["usage"],
                    int(latency * 1000),
                    extra={
                        "tag": tag,
                        "source": item.get("source") or "builtin",
                        "state_ts": item.get("state_ts"),
                    },
                )
                STATS.record_response_outcome(outcome)
                if outcome in ("persisted", "duplicate", "cap"):
                    route = QUEUE.route(
                        item,
                        prompt,
                        content,
                        {
                            "ts": int(time.time()),
                            "prompt_id": prompt_id,
                            "finish_reason": parsed["finish_reason"],
                        },
                    )
                    STATS.record_route(route)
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
                max_tokens = max(max_tokens, FALLBACK_MAX_TOKENS)
                STATS.record_retry()
                body = json.dumps(
                    build_payload(prompt, False, max_tokens, system)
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


def next_prompt() -> dict | None:
    """Pick the next question that can still produce a *new* used answer.

    1. unanswered grounded (live-state) question -> advisories queue;
    2. builtin pool item whose prompt still has room for a unique answer
       (skipped entirely once MAX_UNIQUE_PER_PROMPT is reached -- asking a
       saturated question again can only yield a duplicate = waste);
    3. None when everything is saturated: the worker idles instead of spending
       a request that cannot be used.
    """
    live = _next_live_prompt()
    if live is not None:
        return live
    pool = PROMPT_POOL
    if not pool:
        return None
    start = next(_prompt_counter)
    for offset in range(len(pool)):
        item = pool[(start + offset) % len(pool)]
        pid = prompt_id_for(item["tag"], item["prompt"])
        if RESPONSES.has_room(pid):
            return {
                "tag": item["tag"],
                "prompt": item["prompt"],
                "prompt_id": pid,
                "source": item.get("source") or "builtin",
            }
    return None


def schedule_slot() -> bool:
    """Reserve the next global request slot; False if shutdown interrupted it."""
    global _next_slot
    interval = 60.0 / max(TARGET_RPM, 1.0)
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
            if item is None:
                # Everything is saturated: do not spend a request that can
                # only come back as a duplicate.  Idle (and re-check) instead.
                STATS.record_idle()
                stop.wait(IDLE_POLL_SEC)
                continue
            perform(endpoint, item)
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
    finally:
        flush_all(stats_path, insights_path)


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


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if "--selftest" in args:
        return selftest()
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
        f"duration_sec={DURATION_SEC or 'unlimited'}",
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
        print(
            "rpm-hammer stop "
            f"ok={snap['ok']} err={snap['err']} empty={snap['empty']} "
            f"attempt_rpm={snap['attempt_rpm']} "
            f"usable_rpm={snap['usable_rpm']} "
            f"reconnects={snap['reconnects']} retries={snap['retries']}",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
