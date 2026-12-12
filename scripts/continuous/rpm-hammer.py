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


BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = max(1, _env_int("RPM_HAMMER_CONCURRENCY", 220))
# Sanity clamp: values above MAX_TARGET_RPM fall back to the default.
MAX_TARGET_RPM = 100000.0
_raw_target = _env_float("RPM_TARGET", 5000.0)
TARGET_RPM = max(
    1.0, min(_raw_target if _raw_target > 0 else 5000.0, MAX_TARGET_RPM)
)
ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town")


def _bootstrap_credentials() -> None:
    """Fill a missing CodeFlow key from ``<root>/.runtime/env``.

    The supervisor sources env-lib.sh (which repairs this), but a hammer
    started by hand — or by an older supervisor — had no key and refused to
    start, so nothing was produced while every other loop kept burning model
    turns.  Only *absent* values are filled; the file is never logged.
    """
    global KEY, BASE, MODEL
    if KEY:
        return
    path = os.path.join(ROOT, ".runtime", "env")
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            lines = handle.read().splitlines()
    except OSError:
        return
    found: dict[str, str] = {}
    for raw in lines:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export "):]
        key, sep, val = line.partition("=")
        if not sep:
            continue
        val = val.strip().strip('"').strip("'")
        if val:
            found[key.strip()] = val
    KEY = (
        found.get("CODEFLOW_API_KEY")
        or found.get("OPENAI_API_KEY")
        or found.get("DEEPSEEK_API_KEY")
        or ""
    )
    os.environ["CODEFLOW_API_KEY"] = KEY
    if not os.environ.get("CODEFLOW_BASE_URL") and found.get("CODEFLOW_BASE_URL"):
        BASE = found["CODEFLOW_BASE_URL"].rstrip("/")
    if not os.environ.get("CODEFLOW_MODEL") and found.get("CODEFLOW_MODEL"):
        MODEL = found["CODEFLOW_MODEL"]


def _path_env(name: str, default: str) -> str:
    """Env path override; an empty value means "use the default".

    ``os.environ.get`` would return "" for an exported-but-empty variable and
    silently disable the writer, so every path goes through this helper.
    """
    value = os.environ.get(name, "").strip()
    return value or default


# Stats and insights must follow ROOT like every other path below.  They used
# to be hardcoded to /workspace/whale-town, so a run under another root (a
# worktree, a relocated install, a test tmpdir) wrote them into the *wrong*
# tree: the consumer read an empty insights file, claimed nothing, and every
# worker idled while the hammer kept producing answers (答完即丢).
STATS_PATH = _path_env(
    "RPM_STATS_PATH", os.path.join(ROOT, ".runtime", "rpm-stats.json")
)
INSIGHTS_PATH = _path_env(
    "RPM_INSIGHTS_PATH", os.path.join(ROOT, ".runtime", "rpm-insights.json")
)
RESPONSES_PATH = _path_env(
    "RPM_RESPONSES_PATH", os.path.join(ROOT, "state", "rpm", "responses.jsonl")
)
FOCUS_PATH = _path_env("RPM_FOCUS_PATH", os.path.join(ROOT, ".runtime", "dsh-focus.md"))
PAUSED_FILE = _path_env("RPM_PAUSED_FILE", os.path.join(ROOT, ".runtime", "RPM_PAUSED"))
PAUSED_POLL_SEC = 5.0
# Reviewed work queue: one JSONL row per *unique* usable answer.  It is the
# only consumer of RPM output -- taskboard.py picks rows up and rpm-consumer.py
# hands them to exactly one dsh worker.  An answer that never lands here is
# "答完即丢" by definition.
ADVISORIES_PATH = _path_env(
    "RPM_ADVISORIES_PATH", os.path.join(ROOT, "state", "rpm", "advisories.jsonl")
)
ADVISORIES_MAX_BYTES = max(
    1_000_000, _env_int("RPM_ADVISORIES_MAX_BYTES", 16 * 1024 * 1024)
)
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
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
MAX_TOKENS = max(1, _env_int("RPM_MAX_TOKENS", 96))
# A `finish_reason=length` answer was cut off; retry once with this larger
# budget so content can still finish with `stop` instead of coming back empty.
FALLBACK_MAX_TOKENS = max(
    MAX_TOKENS, _env_int("RPM_FALLBACK_MAX_TOKENS", MAX_TOKENS * 4)
)


def normalize_reasoning_effort(raw: object) -> str:
    """Return the only value CodeFlow accepts for non-thinking mode: "none".

    The gateway is strict and not fail-safe (measured 2026-12-09):
    `"none"` -> reasoning_tokens 0, content ok;
    omitted / `null` / `"minimal"` / `"low"` -> the model thinks (wasted);
    `"NONE"` / `"None"` / `"off"` / `"disabled"` / `""` / `" none"` -> HTTP 200
    with `{"error":{"code":"upstream_error"}}` and no choices (wasted call).
    So every value -- including an operator override -- maps to "none".
    """
    return "none"


# DeepSeek-V4 Flash burns reasoning into max_tokens; force none so content can
# finish with stop.  Normalised here (not trusted from the environment) so the
# hammer is safe even when started by hand without env-lib.sh.
REASONING_EFFORT = normalize_reasoning_effort(
    os.environ.get("RPM_REASONING_EFFORT", "none")
)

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
        "prompt": "集市侦察字段：listings,merchants,road_subsidy 各一句。",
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

# ---------------------------------------------------------------------------
# Prompt-space expansion
# ---------------------------------------------------------------------------
# A static pool is a *hard ceiling* on useful work: each prompt dedupes by
# (prompt_id, content) and stops accepting new answers after
# MAX_UNIQUE_PER_PROMPT.  40 static prompts x 64 == 2,560 unique answers, so at
# RPM_TARGET=100000 the hammer spent >90% of its budget on answers that were
# immediately discarded as duplicates/cap (measured: 4,784 cap + 1,027 dup of
# 8,365).  These axes multiply every prompt into many distinct, still-grounded
# variants so a high RPM target keeps producing *new* actionable advice.
#
# The context is deliberately concrete (real repo files, real game nouns) so
# variants stay answerable without shipping file bodies: a "read X" prompt with
# no file content only yields a generic guess (the model says so explicitly).
REPO_AREAS = [
    ("crates/mingyue-core/src/brain.rs", "调度与业务线"),
    ("crates/mingyue-core/src/llm.rs", "LLM 客户端"),
    ("crates/mingyue-core/src/engine.rs", "引擎主循环"),
    ("crates/mingyue-core/src/context.rs", "上下文拼装"),
    ("crates/mingyue-core/src/routines.rs", "零 token 例行"),
    ("crates/mingyue-core/src/tools.rs", "工具与系统提示"),
    ("crates/mingyue-core/src/world_cache.rs", "世界缓存"),
    ("crates/mingyue-core/src/policy.rs", "策略与守卫"),
    ("crates/mingyue-core/src/team.rs", "团队协作"),
    ("crates/mingyue-core/src/roster.rs", "居民名册"),
    ("crates/mingyue-core/src/magpie.rs", "Magpie 插件"),
    ("crates/mingyue-core/src/mcp.rs", "MCP 夺舍"),
    ("crates/mingyue-core/src/settings.rs", "热配置"),
    ("crates/mingyue-core/src/app.rs", "HTTP 应用层"),
    ("crates/mingyue-core/src/exams.rs", "考试求解"),
    ("crates/wt-protocol/src/verbs.rs", "74 动词"),
    ("crates/wt-protocol/src/roads.rs", "道路与补贴"),
    ("crates/wt-qbank/src/solvers_logic.rs", "题库求解"),
    ("crates/wt-wo/src/lib.rs", "工单执行"),
    ("crates/mingyue-server/src/main.rs", "服务端入口"),
    ("scripts/continuous/supervisor.sh", "进程守护"),
    ("scripts/continuous/rpm-hammer.py", "RPM 压测器"),
    ("scripts/continuous/rpm-consumer.py", "洞察消费"),
    ("scripts/continuous/write-status.py", "状态看板"),
    ("scripts/continuous/dsh-worker-loop.sh", "dsh 工循环"),
    ("scripts/continuous/taskboard.py", "任务板"),
    ("mingyue/dashboard/app/ui/views/fleet.js", "舰队视图"),
    ("mingyue/dashboard/app/ui/shell.js", "前端外壳"),
    # More in-repo sources: a code answer only becomes a verifiable job when it
    # names a repo file/line (rpm-consumer.py ingest), so the pool should cover
    # every area the team actually edits, not just mingyue-core.
    ("crates/mingyue-core/src/bus.rs", "事件总线"),
    ("crates/mingyue-core/src/inbox.rs", "收件箱"),
    ("crates/mingyue-core/src/memory.rs", "记忆库"),
    ("crates/mingyue-core/src/accounts.rs", "账号与考试"),
    ("crates/mingyue-core/src/possess.rs", "夺舍会话"),
    ("crates/mingyue-core/src/util.rs", "工具函数"),
    ("crates/mingyue-core/src/mock_game.rs", "演示沙盒"),
    ("crates/mingyue-server/src/lib.rs", "服务端库"),
    ("crates/mingyue-server/src/server.rs", "Axum 服务端"),
    ("crates/wt-protocol/src/client.rs", "连接池客户端"),
    ("crates/wt-wo/src/guards.rs", "安全守卫"),
    ("crates/wt-wo/src/expr.rs", "AST 断言"),
    ("crates/wt-qbank/src/lib.rs", "题库入口"),
    ("scripts/continuous/env-lib.sh", "环境装载"),
    ("scripts/continuous/git-sync-loop.sh", "自动同步"),
    ("scripts/continuous/rpm-ctl.sh", "RPM 控制"),
    ("scripts/continuous/git-env.sh", "git 环境"),
    ("scripts/continuous/tailscale-keepalive.sh", "网络保活"),
    ("scripts/continuous/start-all.sh", "一键启动"),
    ("scripts/continuous/stop-all.sh", "一键停止"),
    ("mingyue/mcp_stdio.py", "MCP stdio 桥"),
    ("mingyue/mcp_cli.py", "MCP CLI 桥"),
    ("magpie-agent-mingyue/mingyue.agent.js", "Magpie 代理"),
    ("start.sh", "Linux 启动脚本"),
]

# Each angle names a different kind of concrete improvement, so the variants
# do not collapse into paraphrases of one another.
CODE_ANGLES = [
    "减少无效 HTTP 往返",
    "减少无效 token 消耗",
    "最可能出错的边界条件",
    "缺失的测试点",
    "并发/锁竞争风险",
    "错误处理与重试",
    "启动与恢复路径",
    "内存或文件句柄泄漏",
    "超时与背压",
    "可观测性（日志/指标）缺口",
]

LANES = ["中枢", "农长", "仓管", "掌柜", "厨长", "采购", "外交", "情报", "总账"]
ITEM_KINDS = ["主粮", "辅料", "种子", "饲料", "熟食", "建材", "燃料"]
SITUATIONS = [
    "库存见底",
    "现金吃紧",
    "订单激增",
    "行情暴跌",
    "道路中断",
    "居民疲劳过高",
    "仓容告急",
    "对手抢单",
    "税期临近",
    "设备耐久告急",
]
METRICS = [
    "每轮工单被拒率",
    "LLM 每轮 token 数",
    "例行任务成功率",
    "集市成交转化率",
    "居民饱食度",
    "现金红线余量",
    "抢锁等待时间",
    "HTTP 重试占比",
]

_builtin_pool: list[dict] | None = None

# Grounding: "读 X" with no file body can only be guessed at (the model says so
# explicitly: "请提供原文").  Ship a bounded excerpt so the answer cites real
# code.  Excerpts are cached per process and read once, never written back.
EXCERPT_LINES = max(0, _env_int("RPM_PROMPT_EXCERPT_LINES", 24))
# Distinct excerpt windows per repo area (0 = only the fixed CODE_ANGLES set).
POOL_WINDOWS = max(0, _env_int("RPM_POOL_WINDOWS", 48))
_excerpt_cache: dict[str, str] = {}
# (path) -> (mtime_ns, size, lines).  Both the window count and the excerpt
# body walk the whole file; caching the lines keyed on the stat signature
# turns ~2 reads per repo area into one, and a rewrite still refreshes it.
_file_lines_cache: dict[str, tuple[int, int, list[str]]] = {}


def _cached_lines(path: str) -> list[str] | None:
    """Read ``path`` once per (mtime, size); None when missing/unreadable."""
    try:
        st = os.stat(path)
    except OSError:
        return None
    key = (st.st_mtime_ns, st.st_size)
    hit = _file_lines_cache.get(path)
    if hit is not None and hit[0] == key[0] and hit[1] == key[1]:
        return hit[2]
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            lines = handle.readlines()
    except OSError:
        return None
    _file_lines_cache[path] = (key[0], key[1], lines)
    return lines


_root_real: str | None = None


def resolve_repo_path(path: str) -> str:
    """Resolve a repo-relative path against ROOT, never against the CWD.

    The hammer is started from several places (supervisor, .runtime copy,
    manual run); a CWD-relative open() would silently find no file and drop
    every grounded prompt back to a guess.

    The result is realpath'd and must stay under ROOT: a symlinked .runtime
    copy or a ``..`` in a pool entry would otherwise read a different file
    than the one the prompt names, without any error.
    """
    global _root_real
    if _root_real is None:
        _root_real = os.path.realpath(ROOT)
    root = _root_real
    candidate = path if os.path.isabs(path) else os.path.join(root, path)
    real = os.path.realpath(candidate)
    if real != root and not real.startswith(root + os.sep):
        raise ValueError(
            "path escapes ROOT=%s: %r -> %s" % (root, path, real)
        )
    return real


def file_excerpt(path: str, start_line: int) -> str:
    """Return up to EXCERPT_LINES lines of ``path`` from ``start_line``.

    Returns "" when the file is missing, unreadable, or excerpts are disabled,
    in which case the prompt falls back to the non-grounded wording.
    """
    if EXCERPT_LINES <= 0:
        return ""
    lines = _cached_lines(resolve_repo_path(path))
    if not lines:
        return ""
    start = start_line % len(lines)
    chunk = lines[start : start + EXCERPT_LINES]
    if len(chunk) < EXCERPT_LINES and start > 0:
        chunk = chunk + lines[: EXCERPT_LINES - len(chunk)]
    body = "".join(chunk).rstrip()
    if not body:
        return ""
    return f"{path}:{start + 1}-\n{body}"


def _excerpt_starts(path: str, count: int) -> list[int]:
    """Evenly spaced line offsets so each variant sees a different slice."""
    if EXCERPT_LINES <= 0:
        return [0] * count
    key = f"{path}\0{count}"
    cached = _excerpt_cache.get(key)
    if cached is not None:
        try:
            return [int(x) for x in cached.split(",")]
        except ValueError:
            pass
    try:
        with open(resolve_repo_path(path), encoding="utf-8", errors="replace") as handle:
            total = sum(1 for _ in handle)
    except OSError:
        total = 0
    step = max(1, (total or 1) // max(1, count))
    starts = [(i * step) % (total or 1) for i in range(count)]
    _excerpt_cache[key] = ",".join(str(s) for s in starts)
    return starts


def missing_repo_sources() -> list[str]:
    """Repo sources named by the prompt pool that do not exist under ROOT."""
    return [
        path
        for path in [p for p, _ in REPO_AREAS] + CODE_FILES
        if not os.path.isfile(resolve_repo_path(path))
    ]


def build_builtin_pool() -> list[dict]:
    """Static prompts + expanded code/play axes.

    Every entry stays a short, self-contained question the model can answer
    from its own knowledge; the axes only make *which* question distinct.

    Raises RuntimeError when a listed repo source is missing: otherwise every
    prompt for it silently degrades to an ungrounded guess (file_excerpt -> "")
    and the hammer burns the whole RPM budget on answers no worker can act on.
    """
    missing = missing_repo_sources()
    if missing:
        raise RuntimeError(
            "repo sources missing under ROOT=%s: %s"
            % (ROOT, ", ".join(missing))
        )
    pool: list[dict] = [dict(item) for item in PROMPTS]
    # Code review angles x repo areas (28 x 10 = 280 distinct prompts).
    for index, (path, area) in enumerate(REPO_AREAS):
        starts = _excerpt_starts(path, len(CODE_ANGLES))
        for j in range(len(CODE_ANGLES)):
            angle = CODE_ANGLES[(index + j) % len(CODE_ANGLES)]
            excerpt = file_excerpt(path, starts[j])
            if excerpt:
                prompt = (
                    f"下面是 {area}（{path}）的片段：\n{excerpt}\n\n"
                    f"针对「{angle}」，给1条最具体可落地的改进（指出函数/行），1句。"
                )
            else:
                prompt = (
                    f"{area}（{path}）在「{angle}」方面，给1条最具体可落地的改进，1句。"
                )
            pool.append({"tag": "code", "prompt": prompt})
    # Game lanes x situations (9 x 10 = 90 distinct prompts).
    for index, lane in enumerate(LANES):
        for j in range(len(SITUATIONS)):
            situation = SITUATIONS[(index + j) % len(SITUATIONS)]
            pool.append(
                {
                    "tag": "lane",
                    "prompt": f"「{lane}」业务线遇到「{situation}」，给2条优先动作，每条≤12字。",
                }
            )
    # Item kinds x situations for farm/trade/purchase style questions.
    for index, kind in enumerate(ITEM_KINDS):
        for j in range(len(SITUATIONS)):
            situation = SITUATIONS[(index * 3 + j) % len(SITUATIONS)]
            pool.append(
                {
                    "tag": "farm",
                    "prompt": f"「{kind}」在「{situation}」时，种/收/采的优先级各1句。",
                }
            )
    # Metric improvement prompts (8 distinct prompts).
    for index, metric in enumerate(METRICS):
        pool.append(
            {
                "tag": "core",
                "prompt": f"降低「{metric}」，给1条最直接的改动，1句。",
            }
        )
    for index, path in enumerate(CODE_FILES):
        template = CODE_TEMPLATES[index % len(CODE_TEMPLATES)]
        pool.append({"tag": "code", "prompt": template.format(file=path)})
    for number, (tag, template) in enumerate(PLAY_TEMPLATES):
        base = PLAY_BASES[number % len(PLAY_BASES)]
        crop = PLAY_CROPS[number % len(PLAY_CROPS)]
        pool.append(
            {"tag": tag, "prompt": template.format(n=number + 1, b=base, c=crop)}
        )
    # Windowing: each repo area also gets one prompt per *distinct excerpt
    # offset*, so the pool keeps producing genuinely new, grounded questions
    # (a fixed 10-angle slice per file saturates: every further answer is a
    # duplicate and the hammer had nothing left worth asking).
    for index, (path, area) in enumerate(REPO_AREAS):
        for start in _excerpt_window_starts(path, index):
            excerpt = file_excerpt(path, start)
            if not excerpt:
                continue
            angle = CODE_ANGLES[(index + start) % len(CODE_ANGLES)]
            pool.append(
                {
                    "tag": "code",
                    "prompt": (
                        f"下面是 {area}（{path}）的片段：\n{excerpt}\n\n"
                        f"针对「{angle}」，给1条最具体可落地的改进（指出函数/行），1句。"
                    ),
                }
            )
    return pool


def _excerpt_window_starts(path: str, seed: int) -> list[int]:
    """Bounded set of distinct excerpt windows for one repo area."""
    if EXCERPT_LINES <= 0 or POOL_WINDOWS <= 0:
        return []
    lines = _cached_lines(resolve_repo_path(path))
    if not lines:
        return []
    total = len(lines)
    if total <= EXCERPT_LINES:
        return []
    # Windows slide by EXCERPT_LINES so consecutive windows never overlap; the
    # bounded count keeps a 40k-line file from exploding the pool.
    starts = [((seed * 7 + i * EXCERPT_LINES) % total) for i in range(POOL_WINDOWS)]
    return sorted(set(starts))


def load_prompt_pool() -> list[dict]:
    """Built-in pool unless RPM_PROMPT_POOL names a JSON file / 'a||b' list."""
    global _builtin_pool
    if _builtin_pool is None:
        _builtin_pool = build_builtin_pool()
    raw = os.environ.get("RPM_PROMPT_POOL", "").strip()
    if not raw:
        return dedupe_pool(_builtin_pool)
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
    return dedupe_pool(items or _builtin_pool)


def dedupe_pool(pool: list[dict]) -> list[dict]:
    """Keep one entry per prompt id (overlapping excerpt windows repeat text)."""
    seen: set[str] = set()
    out: list[dict] = []
    for item in pool:
        pid = prompt_id_for(item["tag"], item["prompt"])
        if pid in seen:
            continue
        seen.add(pid)
        out.append(item)
    return out


def prompt_id_for(tag: str, prompt: str) -> str:
    """Stable id per logical prompt: identical text => identical id => dedupe.

    A non-str prompt (None from a malformed RPM_PROMPT_POOL row) hashes as ""
    instead of raising AttributeError out of the load/dedupe path.
    """
    if not isinstance(prompt, str):
        prompt = ""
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


def is_paused() -> bool:
    """True if RPM_PAUSED=1/true/yes or the pause sentinel file exists.

    An explicit .runtime/RPM_RESUME sentinel wins, so the operator can resume
    without editing the protected .runtime/env (which holds RPM_PAUSED=1).
    """
    try:
        if os.path.exists(os.path.join(ROOT, ".runtime", "RPM_RESUME")):
            return False
    except OSError:
        pass
    if _env_flag("RPM_PAUSED", False):
        return True
    try:
        return os.path.exists(PAUSED_FILE)
    except OSError:
        return False


def wait_while_paused() -> bool:
    """Block (interruptibly) while paused; True when unpaused, False on stop.

    Logs exactly one line per pause episode, then polls every 5s so unpausing
    (env or file) takes effect without a restart.
    """
    logged = False
    while not stop.is_set():
        if not is_paused():
            return True
        if not logged:
            print("rpm-hammer: paused (RPM_PAUSED=1); waiting", file=sys.stderr)
            with STATS.lock:
                STATS.pause_episodes += 1
            logged = True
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
                "payload": build_payload(item["prompt"]),
            }
        )
    return rows


# ---------------------------------------------------------------------------
# Payload / response handling
# ---------------------------------------------------------------------------


def build_payload(prompt: str, max_tokens: int | None = None) -> dict:
    """The one place a request body is built.

    `reasoning_effort` is ALWAYS present and ALWAYS exactly "none" (the
    normalised [`REASONING_EFFORT`]).  Measured against CodeFlow
    DeepSeek-V4.1-Flash: an omitted field, `null`, or low/medium/high makes the
    model think first (reasoning_tokens > 0, the whole max_tokens budget can
    go to hidden reasoning, empty `length` answer), while "NONE"/"off"/" none"
    come back as `{"error":{"code":"upstream_error"}}` -- a wasted request.
    There is deliberately no "omit the field" mode.
    """
    return {
        "model": MODEL,
        "messages": [
            {
                "role": "system",
                "content": "只输出最终答案。极短中文。不要思考过程，不要寒暄。",
            },
            {"role": "user", "content": prompt},
        ],
        "max_tokens": max(1, int(max_tokens or MAX_TOKENS)),
        "temperature": 0.2,
        "reasoning_effort": REASONING_EFFORT,
    }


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
        # Answers routed to the advisories queue (the consumed work path).
        self.advisories = 0
        self.advisory_errors = 0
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
        self.http_403 = 0
        # Pause episodes observed (one per pause->wait transition, not a spin).
        self.pause_episodes = 0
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

    def record_advisory(self, ok: bool) -> None:
        with self.lock:
            if ok:
                self.advisories += 1
            else:
                self.advisory_errors += 1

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
            if status == 403:
                self.http_403 += 1
            elif status == 429:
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
                "advisories": self.advisories,
                "advisory_errors": self.advisory_errors,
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
                "http_403": self.http_403,
                "pause_episodes": self.pause_episodes,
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
                    # Stable per-content id: the mingyue lanes quote it back
                    # (focus_ids) so an answer used in-game is marked done.
                    "id": hashlib.sha1(full_key.encode("utf-8")).hexdigest()[:10],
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

    def _log_record(
        self, outcome: str, prompt_id: str, started: float
    ) -> str:
        """One structured stderr line per record() call (no prompt content)."""
        try:
            elapsed_ms = int((time.monotonic() - started) * 1000)
            print(
                "rpm-hammer: responses.record "
                + json.dumps(
                    {
                        "prompt_id": sanitize_error(prompt_id, 80),
                        "outcome": outcome,
                        "elapsed_ms": max(0, elapsed_ms),
                    },
                    ensure_ascii=False,
                    separators=(",", ":"),
                ),
                file=sys.stderr,
            )
        except Exception:
            pass
        return outcome

    def record(
        self,
        prompt_id: str,
        prompt: str,
        content: object,
        finish_reason: str,
        usage: object,
        latency_ms: int,
    ) -> str:
        """Return persisted/duplicate/cap/empty/finish/error for stats.

        Each call also emits a structured log line with prompt_id, outcome and
        elapsed_ms so dedupe decisions are observable, not just counted.
        """
        started = time.monotonic()
        return self._log_record(
            self._record(prompt_id, prompt, content, finish_reason, usage, latency_ms),
            prompt_id,
            started,
        )

    def _record(
        self,
        prompt_id: str,
        prompt: str,
        content: object,
        finish_reason: str,
        usage: object,
        latency_ms: int,
    ) -> str:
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


class AdvisoryQueue:
    """Append-only JSONL work queue of *unique* usable answers.

    This is the queue the rest of the pipeline consumes (taskboard.py ->
    rpm-consumer.py -> dsh workers).  Before this existed the hammer counted
    ``advisories`` in stats but never wrote the file, so every answer that was
    not re-read from responses.jsonl was effectively discarded (答完即丢).

    One line per unique (prompt_id, content) pair, same dedupe key as
    ResponseStore, so the queue and responses.jsonl never disagree.  The file
    is truncated to its newest tail once it grows past RPM_ADVISORIES_MAX_BYTES.
    """

    def __init__(self, path: str = ADVISORIES_PATH) -> None:
        self.path = path
        self.lock = threading.Lock()
        self.seen: set[str] = set()
        self.written = 0
        self.duplicates = 0
        self.errors = 0
        self._loaded = False

    def _ensure_loaded(self) -> None:
        if self._loaded:
            return
        self._loaded = True
        try:
            with open(self.path, encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        row = json.loads(line)
                    except ValueError:
                        continue
                    if not isinstance(row, dict):
                        continue
                    prompt_id = str(row.get("prompt_id") or "")
                    content = row.get("content")
                    if prompt_id and isinstance(content, str):
                        self.seen.add(ResponseStore._key(prompt_id, content))
        except FileNotFoundError:
            pass
        except OSError as exc:
            log_rare(f"advisories load failed: {exc}")

    def _rotate_if_needed(self) -> None:
        try:
            size = os.path.getsize(self.path)
        except OSError:
            return
        if size <= ADVISORIES_MAX_BYTES:
            return
        keep = max(256_000, ADVISORIES_MAX_BYTES // 2)
        try:
            with open(self.path, "rb") as handle:
                handle.seek(max(0, size - keep))
                tail = handle.read()
            newline = tail.find(b"\n")
            tail = tail[newline + 1 :] if newline >= 0 else b""
            directory = os.path.dirname(os.path.abspath(self.path))
            os.makedirs(directory, exist_ok=True)
            fd, tmp_path = tempfile.mkstemp(
                prefix=".tmp-rpm-advisories-", dir=directory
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
            self.seen = set()
            self._loaded = False
        except OSError as exc:
            log_rare(f"advisories rotate failed: {exc}")

    def add(
        self,
        prompt_id: str,
        tag: str,
        prompt: str,
        content: str,
        finish_reason: str,
        usage: object,
    ) -> bool:
        """Append a unique answer; False for a duplicate or a write error."""
        text = re.sub(r"\s+", " ", str(content or "")).strip()
        if len(text) < 2:
            return False
        prompt_id = str(prompt_id)
        key = ResponseStore._key(prompt_id, text)
        with self.lock:
            self._ensure_loaded()
            if key in self.seen:
                self.duplicates += 1
                return False
            row = {
                "ts": int(time.time()),
                "prompt_id": prompt_id,
                "tag": str(tag or "rpm")[:24],
                "prompt": str(prompt)[:1000],
                "content": text[:PERSIST_CONTENT_CAP],
                "finish_reason": str(finish_reason or "unknown"),
                "usage": usage if isinstance(usage, dict) else {},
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
                log_rare(f"advisories append failed: {exc}")
                self.errors += 1
                return False
            self.seen.add(key)
            self.written += 1
            return True


# ---------------------------------------------------------------------------
# Gateway circuit breaker
# ---------------------------------------------------------------------------
# CodeFlow sits behind Cloudflare.  Even a browser UA can trip it under
# sustained concurrency: every request then returns HTTP 403 (an HTML
# challenge page) in milliseconds.  Without a breaker the 220 workers spin on
# 403 forever -- zero useful answers, maximum request spend (空转).  On a block
# we stop sending for an exponentially growing cooldown and reset on success.
_block_lock = threading.Lock()
_block_until = 0.0
# Adaptive rate: TARGET_RPM is a ceiling, not a promise.  Bursting at 100k/min
# got every request 403'd by the gateway (Cloudflare), i.e. zero useful answers
# at maximum spend.  Start low, grow on sustained success, halve on a block.
_rate_lock = threading.Lock()
_effective_rpm = max(1.0, _env_float("RPM_START_RPM", min(TARGET_RPM, 600.0)))
_ok_streak = 0
_block_streak = 0
_blocked_requests = 0
_block_seconds = 0.0


def throttle_before_request() -> bool:
    """Wait out a gateway cooldown; False if shutdown interrupted the wait."""
    while True:
        with _block_lock:
            remaining = _block_until - time.monotonic()
        if remaining <= 0:
            return not stop.is_set()
        if stop.wait(min(remaining, 1.0)):
            return False


def note_gateway_block() -> None:
    global _block_until, _block_streak, _blocked_requests, _block_seconds
    global _effective_rpm, _ok_streak
    with _rate_lock:
        _effective_rpm = max(30.0, _effective_rpm * 0.5)
        _ok_streak = 0
    with _block_lock:
        _block_streak = min(_block_streak + 1, 8)
        _blocked_requests += 1
        delay = min(120.0, 2.0 ** _block_streak) * (0.75 + random.random() / 2)
        _block_until = time.monotonic() + delay
        _block_seconds += delay


def note_gateway_ok() -> None:
    global _block_streak, _effective_rpm, _ok_streak
    with _block_lock:
        _block_streak = 0
    with _rate_lock:
        _ok_streak += 1
        if _ok_streak >= 50 and _effective_rpm < TARGET_RPM:
            _effective_rpm = min(TARGET_RPM, _effective_rpm * 1.15)
            _ok_streak = 0


STATS = Stats()
INSIGHTS = InsightStore()
RESPONSES = ResponseStore()
ADVISORIES = AdvisoryQueue()
# Rotating prompt pool (built-in unless RPM_PROMPT_POOL overrides it).
PROMPT_POOL: list[dict] = load_prompt_pool()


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


def _file_size(path: str) -> int:
    try:
        return os.path.getsize(path)
    except OSError:
        return 0


def build_stats_payload(
    stats: Stats,
    store: InsightStore | ResponseStore,
    responses: ResponseStore | None = None,
    advisories: AdvisoryQueue | None = None,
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
    advisories = advisories if advisories is not None else ADVISORIES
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
        "reasoning_effort": REASONING_EFFORT,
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
        "http_403": snap["http_403"],
        "effective_rpm": round(_effective_rpm, 1),
        "gateway_blocked_requests": _blocked_requests,
        "gateway_cooldown_sec": round(_block_seconds, 1),
        "pause_episodes": snap["pause_episodes"],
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
        "advisories": snap["advisories"],
        "advisories_queue": advisories.path,
        "advisories_written": advisories.written,
        "advisories_duplicates": advisories.duplicates,
        "advisories_path": advisories.path,
        "advisories_queue_bytes": _file_size(advisories.path),
        "advisory_errors": snap["advisory_errors"],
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
    advisories: AdvisoryQueue | None = None,
) -> dict:
    stats = stats if stats is not None else STATS
    store = store if store is not None else INSIGHTS
    payload = build_stats_payload(stats, store, responses, advisories)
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
    # dsh-worker-loop.sh prefers .runtime/rpm/optimization.md and falls back to
    # dsh-focus.md, so BOTH must be written even when the hammer is started
    # directly (RPM_ADVISORY_DIR is only exported by supervisor.sh).
    paths = [FOCUS_PATH]
    advisory = os.environ.get("RPM_ADVISORY_DIR", "").strip() or os.path.join(
        ROOT, ".runtime", "rpm"
    )
    paths.append(os.path.join(advisory, "optimization.md"))
    seen: set[str] = set()
    out: list[str] = []
    for path in paths:
        key = os.path.abspath(path)
        if key not in seen:
            seen.add(key)
            out.append(path)
    return out


# Same default as supervisor.sh, so a standalone/`rpm-ctl smoke` run also
# publishes the playbook the Rust brain reads (tools.rs::playbook_block).
# Empty means "do not publish" and is opt-in only.
PLAYBOOK_PATH = (
    os.environ.get("RPM_PLAYBOOK_PATH", "").strip()
    or os.path.join(ROOT, "state", "mingyue", "playbook.md")
)
PLAYBOOK_MAX_LINES = max(3, _env_int("RPM_PLAYBOOK_MAX_LINES", 10))


def write_playbook(path: str, store: InsightStore | None = None) -> None:
    """Publish top insights as the hub playbook the mingyue brain reads.

    ``crates/mingyue-core/src/tools.rs::playbook_block`` reads
    ``state/mingyue/playbook.md`` and injects up to 10 bullet lines into every
    lane's system prompt.  Without this writer the file went stale (or never
    existed), so CodeFlow answers reached no brain turn -- a silent workflow
    gap.  Format matches what playbook_block parses: ``- [tag] text`` lines,
    header/HTML comment skipped.
    """
    store = store if store is not None else INSIGHTS
    snap = store.snapshot(limit=PLAYBOOK_MAX_LINES)
    lines = [
        "# 团队顾问建议（由 CodeFlow RPM 答案自动生成，低可信，只作启发）",
        f"<!-- ts={int(time.time())} unique={snap['unique']} model={MODEL} -->",
    ]
    for item in snap["top"]:
        text = re.sub(r"\s+", " ", str(item.get("text") or "")).strip()
        if not text:
            continue
        tag = str(item.get("tag") or "rpm")[:24]
        if len(text) > 180:
            text = text[:179].rstrip() + "…"
        lines.append(f"- [{tag}] {text}")
        if len(lines) >= PLAYBOOK_MAX_LINES + 2:
            break
    if len(lines) == 2:
        return  # never overwrite a good playbook with an empty one
    atomic_write_text(path, "\n".join(lines) + "\n")


# ---------------------------------------------------------------------------
# mingyue focus pointers (the consumer that turns answers into game actions)
# ---------------------------------------------------------------------------
# The dsh workers can only verify a handful of answers per run, so at
# RPM_TARGET=100000 almost every answer has no dsh consumer.  The mingyue brain
# *is* the user of the answers: one "focus" message per day posts a few bounded
# new suggestions to every lane prompt (tools::fresh_focus_pointers), and each
# lane reports which ids it actually used (tools::mark_focus_done).  Posted ids
# are never posted again; ids the lanes rejected are skipped on later posts.
MINGYUE_STATE = _path_env("RPM_MINGYUE_STATE", os.path.join(ROOT, "state", "mingyue"))
MINGYUE_FOCUS_MAX = max(1, _env_int("RPM_MINGYUE_FOCUS_MAX", 6))
MINGYUE_FOCUS_SEC = max(60.0, _env_float("RPM_MINGYUE_FOCUS_SEC", 900.0))
MINGYUE_FOCUS_PER_POST = max(1, _env_int("RPM_MINGYUE_FOCUS_PER_POST", 4))
MINGYUE_FOCUS_TEXT = max(60, _env_int("RPM_MINGYUE_FOCUS_TEXT", 160))


def _focus_dir() -> str:
    return os.path.join(MINGYUE_STATE, "rpm", "focus")


def _jst_day() -> str:
    return time.strftime("%Y-%m-%d", time.gmtime(time.time() + 9 * 3600))


def _read_jsonl(path: str, limit: int = 20000) -> list[dict]:
    rows: list[dict] = []
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if isinstance(row, dict):
                    rows.append(row)
                    if len(rows) >= limit:
                        break
    except OSError:
        pass
    return rows


def _read_text_lines(path: str) -> list[str]:
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return [ln.strip() for ln in handle if ln.strip()]
    except OSError:
        return []


def _atomic_append_lines(path: str, lines: list[str]) -> None:
    if not lines:
        return
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with _write_lock:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write("\n".join(lines) + "\n")


def _focus_pointer_text(items: list[dict]) -> str:
    lines = ["【CodeFlow 今日顾问建议（低可信：先核实再用，不要照抄）】"]
    for item in items:
        text = re.sub(r"\s+", " ", str(item.get("text") or "")).strip()
        tag = str(item.get("tag") or "rpm")[:16]
        if len(text) > MINGYUE_FOCUS_TEXT:
            text = text[: MINGYUE_FOCUS_TEXT - 1].rstrip() + "…"
        lines.append(f"- [{tag}] {text}")
    lines.append(
        "本轮若用上了其中某条，在 set_lane_focus 里带上 focus_ids:[该条 id]；"
        "核实不成立就不带。没用的条目不要复述。"
    )
    return "\n".join(lines)


def publish_mingyue_focus(store: InsightStore | None = None) -> None:
    """Post the day's newest unused answers to the lane prompts (best effort).

    One post per day and per top-up interval, a bounded number of ids, and the
    day's posted file makes a hammer restart idempotent.
    """
    if _env_flag("RPM_MINGYUE_FOCUS_OFF", False):
        return
    store = store if store is not None else INSIGHTS
    day = _jst_day()
    fdir = _focus_dir()
    posted_path = os.path.join(fdir, f"{day}.posted")
    posted = set(_read_text_lines(posted_path))
    if len(posted) >= MINGYUE_FOCUS_MAX:
        return
    last_post = 0.0
    for row in _read_jsonl(os.path.join(MINGYUE_STATE, "comms.jsonl"), limit=5000):
        if row.get("kind") == "focus" and row.get("from") == "codeflow":
            last_post = max(last_post, float(row.get("at") or 0))
    if last_post and (time.time() - last_post) < MINGYUE_FOCUS_SEC:
        return
    done = set(_read_text_lines(os.path.join(fdir, f"{day}.txt")))
    rejected: set[str] = set()
    for row in _read_jsonl(os.path.join(fdir, f"{day}.rejected")):
        rejected.update(str(x) for x in (row.get("ids") or []))
    snap = store.snapshot(limit=max(1, FOCUS_MAX_LINES - 2))
    picked: list[dict] = []
    for item in snap.get("top") or []:
        fid = str(item.get("id") or "")
        text = re.sub(r"\s+", " ", str(item.get("text") or "")).strip()
        if not fid or not text or fid in posted or fid in done or fid in rejected:
            continue
        picked.append({"id": fid, "tag": item.get("tag"), "text": text})
        if len(picked) >= MINGYUE_FOCUS_PER_POST:
            break
    if not picked:
        return
    ids = [item["id"] for item in picked]
    row = {
        "from": "codeflow",
        "to": "all",
        "kind": "focus",
        "text": _focus_pointer_text(picked),
        "ids": ids,
        "day": day,
        "at": int(time.time()),
    }
    # Appended to the team message log the running mingyue brain already reads;
    # the brain hot-reloads it, so no restart is needed.
    _atomic_append_lines(
        os.path.join(MINGYUE_STATE, "comms.jsonl"),
        [json.dumps(row, ensure_ascii=False, separators=(",", ":"))],
    )
    _atomic_append_lines(posted_path, ids)
    log_rare(f"mingyue focus posted ids={','.join(ids)}")


def publish_focus(store: InsightStore | None = None) -> None:
    """Write every focus target atomically; one failure never blocks the rest."""
    for path in focus_paths():
        try:
            write_focus(path, store)
        except Exception as exc:  # noqa: BLE001 - publishing is best-effort
            log_rare(f"focus write failed ({path}): {exc}")
    if PLAYBOOK_PATH:
        try:
            write_playbook(PLAYBOOK_PATH, store)
        except Exception as exc:  # noqa: BLE001 - publishing is best-effort
            log_rare(f"playbook write failed ({PLAYBOOK_PATH}): {exc}")
    try:
        publish_mingyue_focus(store)
    except Exception as exc:  # noqa: BLE001 - publishing is best-effort
        log_rare(f"mingyue focus write failed: {exc}")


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


def perform(endpoint: Endpoint, prompt: str, tag: str) -> None:
    """Send one logical request with bounded transport/HTTP/reasoning retries.

    A usable answer is never thrown away: it is normalized into INSIGHTS and
    appended to the durable deduplicated RESPONSES store under a stable
    prompt_id (identical prompts dedupe instead of writing N rows).  The
    reporter republishes INSIGHTS as the focus files (dsh-focus.md /
    rpm/optimization.md), which dsh-worker-loop.sh injects into every task, so
    every persisted answer has a consumer.
    """
    prompt_id = prompt_id_for(tag, prompt)
    max_tokens = MAX_TOKENS
    body = json.dumps(build_payload(prompt, max_tokens)).encode()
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
    # After a usable answer was already delivered on this logical request, an
    # extra attempt only exists to salvage content -> only a LARGER budget
    # (finish_reason=length) helps, and it must not re-ask on 429/5xx.
    fallback_salvage = False

    for attempt in range(1, MAX_ATTEMPTS + 1):
        if stop.is_set():
            return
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

        if status == 403:
            STATS.record_http(403)
            STATS.record_error("http_403", "gateway blocked (HTTP 403)")
            note_gateway_block()
            return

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
            note_gateway_ok()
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
                # Feed the reviewed work queue too: taskboard.py reads
                # advisories.jsonl, so a persisted answer reaches a dsh worker
                # even after responses.jsonl rotates past it.
                note_answer(prompt_id)
                if outcome == "persisted":
                    ok = ADVISORIES.add(
                        prompt_id,
                        tag,
                        prompt,
                        content,
                        parsed["finish_reason"],
                        parsed["usage"],
                    )
                    STATS.record_advisory(ok)
                return

            # Empty content with finish_reason=length: the answer was cut
            # off.  Retry once with a bigger budget (reasoning_effort stays
            # exactly "none" -- the field is never omitted).
            if (
                parsed["finish_reason"] == "length"
                and max_tokens < FALLBACK_MAX_TOKENS
                and not stop.is_set()
            ):
                max_tokens = FALLBACK_MAX_TOKENS
                body = json.dumps(build_payload(prompt, max_tokens)).encode()
                STATS.record_retry()
                fallback_salvage = True
                continue
            STATS.record_empty(parsed["finish_reason"])
            STATS.record_response_outcome("empty")
            return

        if status in (400, 422) and b"reasoning" in data.lower():
            # The endpoint rejected `reasoning_effort`.  Omitting the field is
            # NOT a fix (an omitted effort makes CodeFlow think and burns
            # max_tokens), so the value stays "none" and only the budget grows
            # for one retry; a second rejection is a hard error.
            if not reasoning_retried and not stop.is_set():
                reasoning_retried = True
                max_tokens = FALLBACK_MAX_TOKENS
                STATS.record_retry()
                body = json.dumps(build_payload(prompt, max_tokens)).encode()
                continue

        STATS.record_error(
            f"http_{status}", f"HTTP {status}: {body_snippet(data)}"
        )
        return

    STATS.record_error("retry_exhausted", "retry budget exhausted")


# ---------------------------------------------------------------------------
# Scheduling / workers
# ---------------------------------------------------------------------------


# ---------------------------------------------------------------------------
# Work-aware prompt rotation
# ---------------------------------------------------------------------------
# A round-robin over the pool re-asks *every* question forever, including the
# ones whose answers the dsh workers already settled: each such call is a
# fresh request whose answer is immediately 答完即丢 (the job is superseded by
# its own settled generation).  The job store knows which questions are done;
# the hammer skips them and only re-opens a settled question after
# RPM_REASK_AFTER_SEC (0 = never), and even then it prefers questions that
# were never asked.  Best effort: a missing/unreadable store never stops the
# hammer, it just falls back to plain round-robin.
JOBS_PATH = _path_env("RPM_JOBS_PATH", os.path.join(ROOT, ".runtime", "rpm", "jobs.jsonl"))
JOBS_POLL_SEC = max(5.0, _env_float("RPM_JOBS_POLL_SEC", 15.0))
# A question is asked at most once (0 = never re-ask) -- *unless* its answer
# was thrown away downstream (ingest rejected it as a slogan/no-anchor).  A
# question whose every answer was discarded is not "settled": re-asking it is
# the only way to get a usable answer, so it is re-asked after this window
# (bounded by RPM_MAX_UNIQUE_PER_PROMPT generations, so it cannot loop).
REASK_AFTER_SEC = max(0.0, _env_float("RPM_REASK_AFTER_SEC", 0.0))
DISCARDED_REASK_SEC = max(
    60.0, _env_float("RPM_DISCARDED_REASK_SEC", REASK_AFTER_SEC or 3600.0)
)
# A prompt whose answers saturate (MAX_UNIQUE_PER_PROMPT) is parked for good.
_prompt_state_lock = threading.Lock()
_prompt_state: dict[str, tuple[float, set[str]]] = {}
_prompt_last_used: dict[str, float] = {}
_asked: set[str] = set()
_prompt_scan_at = 0.0


def _scan_jobs(now: float) -> None:
    """Refresh {prompt_id: (latest_settled_ts, settled_ids)} from the store."""
    settled: dict[str, tuple[float, set[str]]] = {}
    try:
        with open(JOBS_PATH, encoding="utf-8", errors="replace") as handle:
            for line in handle:
                if '"verdict"' not in line:
                    continue
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if not isinstance(row, dict) or not row.get("verdict"):
                    continue
                pid = str(row.get("prompt_id") or "")
                if not pid:
                    continue
                ts = float(row.get("settled_ts") or 0)
                prev_ts, ids = settled.get(pid, (0.0, set()))
                ids.add(str(row.get("id") or ""))
                settled[pid] = (max(prev_ts, ts), ids)
    except OSError:
        return
    with _prompt_state_lock:
        _prompt_state.clear()
        _prompt_state.update(settled)


def prompt_parked(prompt_id: str) -> bool:
    """True when this question should not be asked again right now."""
    with _prompt_state_lock:
        last, ids = _prompt_state.get(prompt_id, (0.0, set()))
        asked = prompt_id in _asked
        used = _prompt_last_used.get(prompt_id, 0.0)
    if len(ids) >= MAX_UNIQUE_PER_PROMPT:
        return True  # saturated: every further answer is a duplicate
    if ids:
        # A worker settled an answer for this question: asking again would only
        # produce a superseded generation (答完即丢).
        if REASK_AFTER_SEC <= 0:
            return True
        return (time.time() - last) < REASK_AFTER_SEC
    if asked:
        # Asked, but no answer of it ever became a job: every answer was
        # discarded downstream.  Asking again is the only way to a usable
        # answer; wait one window so a slow ingest cannot double-spend.
        return (time.time() - used) < DISCARDED_REASK_SEC
    return False  # never asked: ask it now


def note_answer(prompt_id: str) -> None:
    with _prompt_state_lock:
        _asked.add(prompt_id)
        _prompt_last_used[prompt_id] = time.time()


def refresh_prompt_state(force: bool = False) -> None:
    global _prompt_scan_at
    now = time.monotonic()
    with _prompt_state_lock:
        due = force or (now - _prompt_scan_at) >= JOBS_POLL_SEC
        if due:
            _prompt_scan_at = now
    if due:
        _scan_jobs(time.time())


def next_prompt() -> dict:
    """Round-robin over the rotating pool; each item carries a stable id.

    Parked questions (settled answers, saturated) are skipped.  When every
    question is parked the caller must idle (``worker()`` sleeps instead of
    sending): re-asking a parked question can only produce an answer that is
    immediately discarded as a duplicate/superseded generation — the exact
    空转 the parked set exists to stop.
    """
    refresh_prompt_state()
    pool = PROMPT_POOL
    size = len(pool)
    for _ in range(size):
        candidate = pool[next(_prompt_counter) % size]
        if not prompt_parked(prompt_id_for(candidate["tag"], candidate["prompt"])):
            break
    else:
        return None
    item = candidate
    return {
        "tag": item["tag"],
        "prompt": item["prompt"],
        "prompt_id": prompt_id_for(item["tag"], item["prompt"]),
    }


def schedule_slot() -> bool:
    """Reserve the next global request slot; False if shutdown interrupted it."""
    global _next_slot
    # Per-thread floor: at very high targets the global slot spacing is ~0, so
    # without a floor 220 threads would busy-spin.  The floor caps each thread
    # at 2000 req/s; the aggregate target is still honoured below it.
    with _rate_lock:
        rate = _effective_rpm
    interval = max(60.0 / max(rate, 1.0), SLOT_FLOOR_SEC)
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


def wait_until_askable() -> bool:
    """Sleep while there is nothing worth asking; True when a slot is due.

    Idling is free (no request, no spin): every parked question would only be
    re-answered and discarded, and a paused hammer waits at 0 requests.  The
    worker re-checks every second so an unpause/new prompt is picked up fast.
    """
    logged_at = 0.0
    while not stop.is_set():
        if is_paused():
            return wait_while_paused()
        refresh_prompt_state()
        if any(not prompt_parked(prompt_id_for(p["tag"], p["prompt"])) for p in PROMPT_POOL):
            return True
        now = time.monotonic()
        if now - logged_at > 60.0:
            print(
                "rpm-hammer: every prompt parked (settled/saturated); idle, 0 requests",
                file=sys.stderr,
            )
            logged_at = now
        if stop.wait(1.0):
            return False
    return False


def worker(endpoint: Endpoint) -> None:
    while not stop.is_set():
        # Honour RPM_PAUSED / .runtime/RPM_PAUSED before spending a slot, and
        # idle (without a request) when every question is parked.
        if not wait_until_askable():
            break
        if next_prompt() is None:
            # Raced with another thread parking the last question: idle
            # without consuming a request budget slot.
            stop.wait(1.0)
            continue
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
            if not throttle_before_request():
                break
            item = next_prompt()
            if item is None:
                # Raced with another thread parking the last question.
                continue
            perform(endpoint, item["prompt"], item["tag"])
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
    """Periodically publish stats + insights + focus.

    Each writer is isolated: a failing insights write must NOT stop the focus
    publish (the dsh workers read the focus files, so skipping them makes every
    worker idle -> 空转), and no exception may escape and kill this thread,
    because the reporter is the only publisher of everything downstream.
    """
    next_insights = time.monotonic() + INSIGHTS_INTERVAL
    fail_streak = 0
    try:
        while not stop.wait(REPORT_INTERVAL):
            try:
                write_stats(stats_path)
            except Exception as exc:  # noqa: BLE001
                log_rare(f"stats write failed: {exc}")
            if time.monotonic() >= next_insights:
                # Bounded exponential backoff (cap 60s) on failure: neither a
                # 2s retry storm nor a permanently frozen schedule.
                try:
                    write_insights(insights_path)
                    fail_streak = 0
                    next_insights = time.monotonic() + INSIGHTS_INTERVAL
                except Exception as exc:  # noqa: BLE001
                    fail_streak += 1
                    backoff = min(60.0, INSIGHTS_INTERVAL * (2 ** min(fail_streak, 6)))
                    next_insights = time.monotonic() + backoff
                    log_rare(
                        f"insights write failed ({fail_streak}x, retry in "
                        f"{backoff:.0f}s): {exc}"
                    )
                # Focus is published regardless of the insights outcome: the
                # dsh workers read the focus files, so skipping this publish
                # makes every worker idle (空转).
                try:
                    publish_focus()
                except Exception as exc:  # noqa: BLE001
                    log_rare(f"focus publish failed: {exc}")
    finally:
        try:
            flush_all(stats_path, insights_path)
        except Exception as exc:  # noqa: BLE001
            log_rare(f"flush failed: {exc}")
        try:
            publish_focus()
        except Exception as exc:  # noqa: BLE001
            log_rare(f"final focus publish failed: {exc}")


# ---------------------------------------------------------------------------
# Selftest
# ---------------------------------------------------------------------------


def selftest() -> int:
    """No network, no API key: verify payload, parsing, aggregation, writes."""
    global JOBS_PATH, _prompt_scan_at
    try:
        # Payload building.
        payload = build_payload("hello")
        assert payload["model"] == MODEL
        assert payload["max_tokens"] == MAX_TOKENS
        assert payload["messages"][-1]["content"] == "hello"
        # Always exactly "none": omitted/null/low make the model think,
        # "NONE"/"off"/" none" are rejected with upstream_error.
        assert payload["reasoning_effort"] == "none", payload
        for raw in ("none", "NONE", "None", "off", "disabled", "", " none",
                    "low", "high", "minimal", None):
            assert normalize_reasoning_effort(raw) == "none", raw
        assert REASONING_EFFORT == "none"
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
        assert prompt_id_for("a", None) == prompt_id_for("a", "")  # no AttributeError
        assert any("crates/" in i["prompt"] for i in PROMPT_POOL)
        picked = next_prompt()
        assert set(picked) == {"tag", "prompt", "prompt_id"}, picked
        # Capacity guard: the usable answer space is
        # len(unique prompt ids) * MAX_UNIQUE_PER_PROMPT.  A small static pool
        # made a high RPM target burn >90% of its budget on cap/duplicate
        # answers (the "答完即丢" cliff), so keep it well above the pool size
        # any realistic target needs and assert it never silently regresses.
        capacity = len(ids) * MAX_UNIQUE_PER_PROMPT
        assert capacity >= 20000, f"prompt capacity {capacity} too small"
        # Grounded code prompts: a "read <file>" question must carry the file
        # body, otherwise the model can only guess (and says so).
        code_grounded = [
            i for i in PROMPT_POOL if i["tag"] == "code" and "下面是" in i["prompt"]
        ]
        assert code_grounded, "no grounded code prompts"
        assert len({i["prompt"] for i in code_grounded}) == len(code_grounded)
        print(
            f"PASS prompt pool ({len(PROMPT_POOL)} prompts, stable ids, "
            f"capacity={capacity}, grounded_code={len(code_grounded)})"
        )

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
            outcomes = [
                small.record(pid, "p", f"答案{index}", "stop", usage, 1)
                for index in range(MAX_UNIQUE_PER_PROMPT + 5)
            ]
            # The cap gate rejects (not appends) answers past the limit, so the
            # newest rows still fit the file's disk budget.
            assert outcomes[:MAX_UNIQUE_PER_PROMPT].count("persisted") == (
                MAX_UNIQUE_PER_PROMPT
            ), outcomes
            assert outcomes[MAX_UNIQUE_PER_PROMPT:].count("cap") == 5, outcomes
            assert len(small.per_prompt[pid]) == MAX_UNIQUE_PER_PROMPT
            # The most recent answer is a duplicate (not a new row).
            assert small.record(
                pid, "p", f"答案{MAX_UNIQUE_PER_PROMPT - 1}", "stop", usage, 1
            ) == "duplicate"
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
            mixed.record_empty("length")
            mixed.record_error("http_500", "boom")
            payload = build_stats_payload(mixed, InsightStore(), rstore)
            assert payload["ok"] == 6 and payload["usable"] == 6, payload
            assert payload["persisted"] == 1
            assert payload["discarded_duplicate"] == 2
            assert payload["discarded_cap"] == 1
            assert payload["discarded_finish"] == 1
            assert payload["discarded_empty"] == 1
            assert payload["persist_errors"] == 0
            # received = 6 usable + 1 empty + 2 errors (the empty answer is
            # counted once by record_empty, not twice).
            assert payload["discarded"] == 2, payload["discarded"]
            assert payload["received_total"] == 9, payload["received_total"]
            assert payload["waste_share"] == round(2 / 9, 4), payload["waste_share"]
            assert payload["useful_share"] == round(4 / 9, 4), payload["useful_share"]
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

        # End-to-end consumer: a persisted answer reaches the focus file that
        # dsh-worker-loop.sh injects, so nothing is answered-and-discarded.
        with tempfile.TemporaryDirectory(
            prefix="rpm-hammer-e2e-"
        ) as tmp:
            responses_path = os.path.join(tmp, "responses.jsonl")
            store = InsightStore()
            saved = (globals()["FOCUS_PATH"], globals()["RESPONSES"])
            saved_root = globals()["ROOT"]
            saved_env = os.environ.get("RPM_ADVISORY_DIR")
            saved_playbook = globals()["PLAYBOOK_PATH"]
            try:
                globals()["FOCUS_PATH"] = os.path.join(tmp, "dsh-focus.md")
                globals()["RESPONSES"] = ResponseStore(responses_path)
                os.environ["RPM_ADVISORY_DIR"] = os.path.join(tmp, "rpm")
                globals()["PLAYBOOK_PATH"] = os.path.join(tmp, "playbook.md")
                store.add("code", "q", "把 WorldCache 键改为 u64 哈希", "stop")
                assert RESPONSES.record(
                    "code:abc", "q", "把 WorldCache 键改为 u64 哈希", "stop", {}, 1
                ) == "persisted"
                publish_focus(store)
                for path in focus_paths():
                    with open(path, encoding="utf-8") as handle:
                        body = handle.read()
                    assert "WorldCache" in body, (path, body)
                stats_payload = build_stats_payload(STATS, store)
                assert stats_payload["persisted"] >= 0
                assert "pause_episodes" in stats_payload
                # Both focus targets must exist even without RPM_ADVISORY_DIR
                # (dsh-worker-loop.sh reads rpm/optimization.md first).  ROOT is
                # redirected so the default never touches the live .runtime.
                os.environ.pop("RPM_ADVISORY_DIR", None)
                globals()["ROOT"] = tmp
                paths = focus_paths()
                assert any(p.endswith(os.path.join("rpm", "optimization.md")) for p in paths), paths
                publish_focus(store)
                for path in paths:
                    with open(path, encoding="utf-8") as handle:
                        assert "WorldCache" in handle.read(), path
            finally:
                globals()["FOCUS_PATH"], globals()["RESPONSES"] = saved
                globals()["PLAYBOOK_PATH"] = saved_playbook
                globals()["ROOT"] = saved_root
                if saved_env is None:
                    os.environ.pop("RPM_ADVISORY_DIR", None)
                else:
                    os.environ["RPM_ADVISORY_DIR"] = saved_env
        print("PASS end-to-end focus consumer")

        # Reporter isolation: a failing insights writer must not stop the
        # focus publish (workers read focus -> a skipped publish means every
        # worker idles) and must not kill the reporter thread.
        with tempfile.TemporaryDirectory() as tmp:
            focus_out = os.path.join(tmp, "dsh-focus.md")
            saved_focus = globals()["FOCUS_PATH"]
            saved_advisory = os.environ.get("RPM_ADVISORY_DIR")
            saved_insights = globals()["write_insights"]
            saved_interval = globals()["INSIGHTS_INTERVAL"]
            saved_report = globals()["REPORT_INTERVAL"]
            # publish_focus() also writes the playbook; keep the selftest off
            # the live state/mingyue/playbook.md the brain reads.
            saved_playbook = globals()["PLAYBOOK_PATH"]
            store = InsightStore()
            store.add("code", "q", "reporter 隔离：聚焦文件必须照常发布", "stop")
            calls = {"focus": 0, "insights": 0}

            def boom(*_a, **_k):
                calls["insights"] += 1
                raise OSError("simulated insights failure")

            def counting_publish(s=None):
                calls["focus"] += 1
                publish_focus_real(s)

            publish_focus_real = globals()["publish_focus"]
            try:
                globals()["FOCUS_PATH"] = focus_out
                os.environ["RPM_ADVISORY_DIR"] = os.path.join(tmp, "rpm")
                globals()["write_insights"] = boom
                globals()["INSIGHTS_INTERVAL"] = 0.01
                globals()["REPORT_INTERVAL"] = 0.01
                globals()["publish_focus"] = counting_publish
                globals()["PLAYBOOK_PATH"] = os.path.join(tmp, "playbook.md")
                globals()["INSIGHTS"] = store
                stop.clear()
                th = threading.Thread(target=reporter, args=(
                    os.path.join(tmp, "stats.json"), os.path.join(tmp, "ins.json")
                ), daemon=True)
                th.start()
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline and calls["focus"] < 2:
                    time.sleep(0.01)
                stop.set()
                th.join(timeout=3.0)
                assert not th.is_alive(), "reporter thread died"
                assert calls["insights"] >= 1, calls
                assert calls["focus"] >= 2, f"focus publish skipped: {calls}"
                with open(focus_out, encoding="utf-8") as handle:
                    assert "reporter 隔离" in handle.read()
                # Backoff guard: a persistent insights failure must NOT retry
                # every REPORT_INTERVAL (the pre-fix code retried ~20x in
                # 1.6s).  With INSIGHTS_INTERVAL=0.5s and a 1.6s window, a
                # bounded exponential backoff allows only a handful of tries.
                calls["insights"] = 0
                calls["focus"] = 0
                globals()["INSIGHTS_INTERVAL"] = 0.5
                globals()["REPORT_INTERVAL"] = 0.05
                stop.clear()
                th = threading.Thread(target=reporter, args=(
                    os.path.join(tmp, "stats2.json"), os.path.join(tmp, "ins2.json")
                ), daemon=True)
                th.start()
                time.sleep(1.6)
                stop.set()
                th.join(timeout=3.0)
                assert not th.is_alive(), "reporter thread died under failure"
                assert calls["insights"] <= 6, (
                    f"insights retry storm: {calls['insights']} attempts in 1.6s"
                )
                assert calls["focus"] >= calls["insights"] - 1, calls
            finally:
                stop.clear()
                globals()["FOCUS_PATH"] = saved_focus
                globals()["write_insights"] = saved_insights
                globals()["INSIGHTS_INTERVAL"] = saved_interval
                globals()["REPORT_INTERVAL"] = saved_report
                globals()["PLAYBOOK_PATH"] = saved_playbook
                globals()["publish_focus"] = publish_focus_real
                if saved_advisory is None:
                    os.environ.pop("RPM_ADVISORY_DIR", None)
                else:
                    os.environ["RPM_ADVISORY_DIR"] = saved_advisory
        print("PASS reporter isolation (focus survives insights failure)")

        # Advisories queue: the work queue taskboard.py consumes.  A unique
        # answer is appended once; a repeat is a duplicate, including after a
        # restart (the file is reloaded).
        with tempfile.TemporaryDirectory(
            prefix="rpm-hammer-adv-"
        ) as tmp:
            adv_path = os.path.join(tmp, "advisories.jsonl")
            adv = AdvisoryQueue(adv_path)
            assert adv.add("p1", "code", "q", "答案一", "stop", {}) is True
            assert adv.add("p1", "code", "q", "答案一 ", "stop", {}) is False
            assert adv.add("p1", "code", "q", "答案二", "stop", {}) is True
            restarted = AdvisoryQueue(adv_path)
            assert restarted.add("p1", "code", "q", "答案一", "stop", {}) is False
            with open(adv_path, encoding="utf-8") as handle:
                rows = [json.loads(line) for line in handle if line.strip()]
            assert len(rows) == 2, rows
            assert rows[0]["tag"] == "code" and rows[0]["content"] == "答案一"
            payload = build_stats_payload(STATS, INSIGHTS, None, adv)
            assert payload["advisories_written"] == 2
            assert payload["advisories_queue"] == adv_path
        print("PASS advisories work queue")

        # Playbook: published in the "- [tag] text" shape that
        # crates/mingyue-core/src/tools.rs::playbook_block parses, and never
        # clobbered by an empty insight store.
        with tempfile.TemporaryDirectory(
            prefix="rpm-hammer-pb-"
        ) as tmp:
            pb_path = os.path.join(tmp, "playbook.md")
            pb_store = InsightStore()
            pb_store.add("code", "q", "把 WorldCache 键改为 u64 哈希", "stop")
            write_playbook(pb_path, pb_store)
            body = open(pb_path, encoding="utf-8").read()
            bullets = [ln for ln in body.splitlines() if ln.startswith("- [")]
            assert len(bullets) == 1 and "WorldCache" in bullets[0], body
            assert "<!--" in body  # header comment is skipped by the parser
            write_playbook(pb_path, InsightStore())  # empty -> must not clobber
            assert open(pb_path, encoding="utf-8").read() == body
        print("PASS playbook publication")

        # Reasoning waste guard: the wire payload must carry
        # reasoning_effort="none".  Any other value (or an omitted field) lets
        # DeepSeek-V4 Flash spend the whole max_tokens budget on hidden
        # reasoning, returning empty content with finish_reason=length.
        wire = build_payload("hello")
        assert wire.get("reasoning_effort") == "none", wire
        assert build_payload("hello", FALLBACK_MAX_TOKENS)["reasoning_effort"] == "none"
        # There is no "omit the field" mode left anywhere: every payload
        # builder branch carries it.
        for extra in (None, 1, MAX_TOKENS, FALLBACK_MAX_TOKENS):
            p = build_payload("hello", extra)
            assert p.get("reasoning_effort") == "none", p
        print("PASS reasoning_effort=none guard")

        # Sanity clamps.
        assert 1.0 <= TARGET_RPM <= MAX_TARGET_RPM
        assert MAX_WINDOW >= MAX_TARGET_RPM
        assert SLOT_FLOOR_SEC > 0
        assert FALLBACK_MAX_TOKENS > MAX_TOKENS
        print("PASS scheduler clamps")

        # Path coherence: every default output path must follow WHALE_ROOT.
        # A hardcoded STATS_PATH/INSIGHTS_PATH under the real tree made the
        # consumer read an empty insights file under another root, so workers
        # claimed nothing while the hammer kept producing answers.
        import subprocess
        probe = (
            "import importlib.util,sys\n"
            "spec=importlib.util.spec_from_file_location('h',sys.argv[1])\n"
            "m=importlib.util.module_from_spec(spec);sys.modules['h']=m\n"
            "spec.loader.exec_module(m)\n"
            "print('|'.join([m.STATS_PATH,m.INSIGHTS_PATH,m.RESPONSES_PATH,"
            "m.ADVISORIES_PATH,m.FOCUS_PATH,m.PLAYBOOK_PATH]))\n"
        )
        root = os.path.join(tempfile.gettempdir(), "rpm-root-probe")
        out = subprocess.run(
            [sys.executable, "-c", probe, os.path.abspath(__file__)],
            env={**os.environ, "WHALE_ROOT": root, "RPM_STATS_PATH": "",
                 "RPM_INSIGHTS_PATH": "", "RPM_RESPONSES_PATH": "",
                 "RPM_ADVISORIES_PATH": "", "RPM_FOCUS_PATH": "",
                 "RPM_PLAYBOOK_PATH": ""},
            capture_output=True, text=True, timeout=60,
        )
        assert out.returncode == 0, out.stderr[-500:]
        paths = out.stdout.strip().split("|")
        assert len(paths) == 6, paths
        for path in paths:
            assert path.startswith(root + os.sep), (path, root)
        print("PASS output paths follow WHALE_ROOT")

        # Work-aware rotation: a question whose answer was settled is not
        # asked again (that answer would be superseded == 答完即丢).
        with tempfile.TemporaryDirectory(prefix="rpm-rotation-") as tmp:
            jobs = os.path.join(tmp, "jobs.jsonl")
            first = PROMPT_POOL[0]
            first_id = prompt_id_for(first["tag"], first["prompt"])
            with open(jobs, "w", encoding="utf-8") as handle:
                handle.write(json.dumps({
                    "id": "j1", "prompt_id": first_id, "verdict": "rejected",
                    "settled_ts": int(time.time()),
                }) + "\n")
            with _prompt_state_lock:
                _prompt_state.clear()
                _asked.clear()
                _prompt_last_used.clear()
            saved = JOBS_PATH
            JOBS_PATH = jobs
            _prompt_scan_at = 0.0
            try:
                refresh_prompt_state(force=True)
                assert prompt_parked(first_id), "settled prompt was not parked"
                picks = {next_prompt()["prompt_id"] for _ in range(40)}
                assert first_id not in picks, "settled prompt was re-asked"
            finally:
                JOBS_PATH = saved
                _prompt_scan_at = 0.0
                with _prompt_state_lock:
                    _prompt_state.clear()
                    _asked.clear()
                    _prompt_last_used.clear()
        print("PASS work-aware prompt rotation")

        # Nothing worth asking -> the worker idles instead of re-asking a
        # parked question (a re-answer is discarded as duplicate/superseded).
        with tempfile.TemporaryDirectory(prefix="rpm-parked-") as tmp:
            saved = JOBS_PATH
            JOBS_PATH = os.path.join(tmp, "jobs.jsonl")
            globals()["_prompt_scan_at"] = 0.0
            with _prompt_state_lock:
                _prompt_state.clear()
                _asked.clear()
            try:
                with _prompt_state_lock:
                    for p in PROMPT_POOL:
                        pid = prompt_id_for(p["tag"], p["prompt"])
                        _asked.add(pid)
                        _prompt_state[pid] = (time.time(), {f"j-{pid}"})
                refresh_prompt_state(force=True)
                assert next_prompt() is None, "parked pool must not be re-asked"
            finally:
                JOBS_PATH = saved
                globals()["_prompt_scan_at"] = 0.0
                with _prompt_state_lock:
                    _prompt_state.clear()
                    _asked.clear()
        print("PASS parked pool idles (no re-ask)")

        # A question whose only answer was discarded downstream is re-asked
        # after the window (otherwise every one of its answers is 答完即丢 and
        # the question is parked forever with nothing to show for it).
        with tempfile.TemporaryDirectory(prefix="rpm-discarded-") as tmp:
            saved = JOBS_PATH
            JOBS_PATH = os.path.join(tmp, "jobs.jsonl")  # does not exist
            globals()["_prompt_scan_at"] = 0.0
            pid = prompt_id_for(PROMPT_POOL[0]["tag"], PROMPT_POOL[0]["prompt"])
            with _prompt_state_lock:
                _prompt_state.clear()
                _asked.clear()
                _prompt_last_used.clear()
            try:
                refresh_prompt_state(force=True)
                assert not prompt_parked(pid), "never-asked prompt was parked"
                note_answer(pid)
                refresh_prompt_state(force=True)
                assert prompt_parked(pid), "discarded answer re-asked immediately"
                with _prompt_state_lock:
                    _prompt_last_used[pid] = time.time() - DISCARDED_REASK_SEC - 1
                assert not prompt_parked(pid), "discarded answer never re-asked"
                with _prompt_state_lock:
                    _prompt_state[pid] = (time.time(), {"j1"})
                assert prompt_parked(pid), "settled prompt was re-asked"
            finally:
                JOBS_PATH = saved
                globals()["_prompt_scan_at"] = 0.0
                with _prompt_state_lock:
                    _prompt_state.clear()
                    _asked.clear()
                    _prompt_last_used.clear()
        print("PASS discarded answers are re-asked, settled ones are not")

        # Credentials: a missing key is filled from <root>/.runtime/env and the
        # existing value always wins; nothing is logged.
        with tempfile.TemporaryDirectory(prefix="rpm-cred-") as tmp:
            os.makedirs(os.path.join(tmp, ".runtime"), exist_ok=True)
            with open(os.path.join(tmp, ".runtime", "env"), "w", encoding="utf-8") as fh:
                fh.write("# local\nCODEFLOW_API_KEY=\nOPENAI_API_KEY=from-file\n")
            saved = (globals()["ROOT"], globals()["KEY"], os.environ.get("CODEFLOW_API_KEY"))
            try:
                globals()["ROOT"] = tmp
                globals()["KEY"] = ""
                os.environ.pop("CODEFLOW_API_KEY", None)
                _bootstrap_credentials()
                assert KEY == "from-file", "key not bootstrapped"
                globals()["KEY"] = "caller"
                _bootstrap_credentials()
                assert KEY == "caller", "caller key must win"
            finally:
                globals()["ROOT"], globals()["KEY"] = saved[0], saved[1]
                if saved[2] is None:
                    os.environ.pop("CODEFLOW_API_KEY", None)
                else:
                    os.environ["CODEFLOW_API_KEY"] = saved[2]
        print("PASS credential bootstrap")

        # mingyue focus: bounded, idempotent, never repeats a posted id, and
        # shaped like the pointer tools::fresh_focus_pointers reads.
        with tempfile.TemporaryDirectory(prefix="rpm-focus-") as tmp:
            saved = (globals()["MINGYUE_STATE"], globals()["MINGYUE_FOCUS_SEC"])
            try:
                globals()["MINGYUE_STATE"] = tmp
                globals()["MINGYUE_FOCUS_SEC"] = 60.0
                fstore = InsightStore()
                for i in range(8):
                    fstore.add("lane", "q", f"第{i}条建议：先收主粮再补辅料，避免空跑一趟集市。", "stop")
                publish_mingyue_focus(fstore)
                comms = _read_jsonl(os.path.join(tmp, "comms.jsonl"))
                assert len(comms) == 1, comms
                row = comms[0]
                assert row["kind"] == "focus" and row["from"] == "codeflow" and row["to"] == "all"
                assert row["text"].startswith("【CodeFlow") and len(row["ids"]) == MINGYUE_FOCUS_PER_POST
                # Idempotent right after a post (interval) ...
                publish_mingyue_focus(fstore)
                assert len(_read_jsonl(os.path.join(tmp, "comms.jsonl"))) == 1
                # ... and never repeats an id even after the interval.
                globals()["MINGYUE_FOCUS_SEC"] = 0.0
                publish_mingyue_focus(fstore)
                rows = _read_jsonl(os.path.join(tmp, "comms.jsonl"))
                ids = [i for r in rows for i in r["ids"]]
                assert len(ids) == len(set(ids)), ids
                # A rejected id is skipped next time.  Keep the day below the
                # daily cap so a top-up is allowed at all.
                fdir = _focus_dir()
                day = row["day"]
                posted = os.path.join(fdir, f"{day}.posted")
                kept = [ln for ln in open(posted, encoding="utf-8").read().splitlines()
                        if ln not in row["ids"]]
                with open(posted, "w", encoding="utf-8") as fh:
                    fh.write("\n".join(kept) + ("\n" if kept else ""))
                first = row["ids"][0]
                with open(os.path.join(fdir, f"{day}.rejected"), "a", encoding="utf-8") as fh:
                    fh.write(json.dumps({"ids": [first]}) + "\n")
                before = len(rows)
                publish_mingyue_focus(fstore)
                rows2 = _read_jsonl(os.path.join(tmp, "comms.jsonl"))
                assert len(rows2) == before + 1, "re-post missing"
                assert rows2[-1]["ids"], "re-post carried no ids"
                assert first not in rows2[-1]["ids"], "rejected id re-posted"
            finally:
                globals()["MINGYUE_STATE"], globals()["MINGYUE_FOCUS_SEC"] = saved
        print("PASS mingyue focus pointers")

        # Prompt pool: windowed excerpts keep the pool growing with distinct
        # ids, and dedupe_pool never emits the same id twice.
        ids = [prompt_id_for(p["tag"], p["prompt"]) for p in PROMPT_POOL]
        assert len(ids) == len(set(ids)), "duplicate prompt ids in the pool"
        assert len(PROMPT_POOL) >= 1000, len(PROMPT_POOL)
        print("PASS prompt pool uniqueness")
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
    _bootstrap_credentials()
    if not KEY:
        print("missing CODEFLOW_API_KEY (env, then <root>/.runtime/env)", file=sys.stderr)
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
    # Publish focus right away so a paused/idle hammer still leaves a readable
    # focus file instead of letting a stale one mislead the dsh workers.
    publish_focus()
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
