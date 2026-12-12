#!/usr/bin/env python3
"""Turn CodeFlow answers into *jobs* that a dsh worker actually settles.

Why this file exists
--------------------
The hammer publishes up to tens of thousands of unique answers (play advice,
code findings, ...).  Most of them are short, non-verifiable advice; a few are
concrete findings.  The old pipeline fed ranked ``rpm-insights.json`` rows to
dsh workers and committed them after *one* run, so:

* the same advice was re-fed every reuse window and re-answered forever
  (答完即丢 / 空转), and
* a run could "settle" advice it never actually checked (bluff commits).

This tool keeps a durable, newline-delimited job store
(``.runtime/rpm/jobs.jsonl``) in which **every job carries the evidence it must
verify** (the exact prompt that produced the answer, a file anchor, or a source
line).  A job is settled by exactly one verdict:

    applied   the run changed the worktree and named the evidence
    rejected  the evidence did not hold (「不成立」 + why)
    no-work   the evidence held but no edit was warranted (quoted evidence)

A job without verifiable evidence is never handed to a worker: no claimable
job means no dsh run, so no request is spent on something that can only be
discarded.  Completed jobs never come back (``RPM_MAX_WORK_CYCLES``, default
1); a claim that was never committed (timeout/crash) is released after
``RPM_CLAIM_TTL_SEC`` so the item is retried instead of being lost.

Commands
--------
    rpm-consumer.py --wid a3 --claim --out PATH
        Pick + claim one job for the run about to start and write the section
        (first line ``KEYS:<job id>``).  Empty section == nothing to do.

    rpm-consumer.py --wid a3 --claim --print
        Same, to stdout (dry-run / tests).

    rpm-consumer.py --commit --wid a3 --keys JOBID --verdict applied \
        --evidence "scripts/x.sh:12 ..."
        Settle the job.  ``applied`` without ``--evidence`` is downgraded to
        ``no-work``: a claim is only worth as much as its evidence.

    rpm-consumer.py --peek [--wid a3]
        JSON: fleet ``claimable``, this worker's ``claimable``, in-flight
        claims, counts by verdict, and (for ``--wid``) the ``reason`` the
        worker has nothing to do.  Read-only; used by write-status/supervisor.

    rpm-consumer.py --status            job-store summary (JSON)
    rpm-consumer.py --ingest [--once]   materialize jobs from advisories +
                                        findings (the supervisor runs this)
    rpm-consumer.py --verdict ... --id ID   (taskboard rows, legacy)

Environment: WHALE_ROOT, RPM_JOBS_PATH, RPM_INSIGHT_MAX (1),
RPM_MAX_WORK_CYCLES (1), RPM_CLAIM_TTL_SEC (5400), RPM_INSIGHT_REUSE_SEC
(86400), RPM_MAX_WORK_AGE_SEC (604800), DSH_ANALYZE_WORKERS, DSH_EDIT_WORKERS,
RPM_CODE_ANCHORS (1), RPM_SKIP_SYNTHETIC (1).

Stdlib only; no network access; never prints credential material.
"""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import re
import sys
import tempfile
import time
from typing import Any, Iterable

ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town").rstrip("/") or "/"
RUNTIME = os.path.join(ROOT, ".runtime")
STATE = os.path.join(ROOT, "state")

# The checkout this script belongs to (scripts/continuous/../..), used only to
# validate file anchors when ROOT points somewhere else.
_SCRIPT_REPO_ROOT = os.path.abspath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
)
ADVISORIES_PATH = os.environ.get("RPM_ADVISORIES_PATH") or os.path.join(
    STATE, "rpm", "advisories.jsonl"
)
FINDINGS_PATH = os.environ.get("RPM_FINDINGS_PATH") or os.path.join(
    STATE, "rpm", "findings.jsonl"
)
JOBS_PATH = os.environ.get("RPM_JOBS_PATH") or os.path.join(RUNTIME, "rpm", "jobs.jsonl")
INSIGHTS_PATH = os.environ.get("RPM_INSIGHTS_PATH") or os.path.join(
    RUNTIME, "rpm-insights.json"
)
TASKBOARD_PATH = os.environ.get("RPM_TASKBOARD_PATH") or os.path.join(
    RUNTIME, "taskboard.json"
)

TEXT_CAP = 400
PROMPT_CAP = 240
EVIDENCE_CAP = 300
MAX_JOBS = 20000
LOCK_TIMEOUT_SEC = max(0.1, float(os.environ.get("RPM_LOCK_TIMEOUT_SEC", "10")))
VERDICTS = ("applied", "rejected", "no-work")
# Tags whose answers are repo findings (they must name a location).
CODE_TAGS = ("code", "lint", "core", "test")
# Tags whose answers are game/play advice.  The game is live (mingyue runs
# with real residents), so such advice *is* verifiable: a worker checks it
# against the current world state and settles it applied/rejected/no-work.
# It has no repo file:line, so it must NOT be held to the code-evidence gate.
GAME_TAGS = (
    "lane", "farm", "trade", "warehouse", "meals", "purchase", "outreach",
    "market", "risk", "routines", "dashboard", "concurrency", "scout",
    "safety", "custom",
)
TAGS = CODE_TAGS
TEXT_MIN = 8
TEXT_MAX = 600

# Anything matching one of these is dropped (and redacted inside kept text).
_SECRET_PATTERNS = [
    re.compile(r"(?i)bearer\s+[a-z0-9._~+/=-]{12,}"),
    re.compile(r"(?i)(?:api[_-]?key|secret|token|password|passwd|credential)"
               r"\s*[:=]\s*\S{4,}"),
    re.compile(r"\bsk-[A-Za-z0-9_-]{12,}"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{16,}"),
    re.compile(r"\bAKIA[0-9A-Z]{12,}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
]
_SECRET_REDACT = re.compile(
    r"(?i)(bearer\s+\S+|(?:api[_-]?key|secret|token|password|passwd|credential)"
    r"\s*[:=]\s*\S+|\bsk-[A-Za-z0-9_-]{8,})"
)
# file:line anchors in an answer (repo-relative or absolute under ROOT).
# Covers every source tree in the repo (scripts/crates/docs/mingyue/platforms/
# magpie-agent-mingyue/.github) and the root-level build/start files, so a
# code answer about Cargo.toml/start.sh/magpie agent is not dropped.
_ANCHOR_RE = re.compile(
    r"(?<![\w/.-])("
    r"(?:(?:scripts|crates|docs|mingyue|magpie-agent-mingyue|platforms|\.github)"
    r"/[\w./-]+\.(?:rs|py|sh|mjs|js|ts|md|toml|yml|yaml|json|css|html|java|kts|ps1))"
    r"|(?:Cargo\.toml|start\.sh)"
    r"|(?:/workspace/whale-town/(?:scripts|crates|docs|mingyue|platforms)/[\w./-]+)"
    r")"
    r"(?::(\d+)(?:\s*[-–]\s*(\d+))?)?"
)
# A concrete, actionable finding: the answer names a location or a code shape.
_FINDING_RE = re.compile(
    r"(第\s*\d+\s*[-–~]?\s*\d*\s*行|:\d+(?::\d+)?\b|`[^`]{3,60}`|def\s+\w+|fn\s+\w+"
    r"|if\s+|for\s+|while\s+|==|!=\s|\bNone\b|\bnull\b)"
)
_NEGATION_RE = re.compile(
    r"(不成立|不存在|无此|无法复现|无证据|未发现|没有(?:该|此|相应)?(?:问题|缺陷|证据)"
    r"|不适用|已过时|已被修复|not reproducible|does not exist|not found|not present"
    r"|no evidence|no such|already fixed|not applicable)",
    re.I,
)
# Performance findings ("去掉 transfer 前的 get_resident 双查") name no file:line,
# so they were dropped as "no-evidence" and the game-lane advice (most of the
# hammer's output) never reached a worker.  They are verifiable when they name
# a concrete HTTP call/endpoint: the worker can grep the repo for it.
_NET_RE = re.compile(
    r"(https?://|/api/[\w/-]+|\b(GET|POST|PUT|PATCH|DELETE)\s+/[\w/{}-]+"
    r"|`?[a-z_]{3,40}`?\s*(?:接口|端点|endpoint|请求|调用|API)|(?:接口|端点)\s*`?[a-z_]{3,40})"
)
# Game-advice verifiability: an answer is a claim when it names an action the
# team can take, a priority among actions, or a quantitative limit.
_ACTION_RE = re.compile(
    r"(买|卖|种|收|采|烤|煮|做|存|调|运|修|建|扩|派|雇|接|交|挂|标|投|招|食|喂|睡|醒|走|搬|拆"
    r"|升级|扩容|补货|下单|缴纳|授权|维修|制造|调拨|上架|下架|竞标|履约|抢|囤|腾|换|改|删|加|减"
    r"|调用|接口|端点|缓存|重试|熔断|限流|日志|指标|锁|队列|超时|批量|合并|缓存命中"
    r"|get|post|put|patch|delete|api|endpoint|cache|retry|timeout|lock|queue|log|metric)",
    re.I,
)
_PRIORITY_RE = re.compile(
    r"(优先|其次|先|再|后|第一|第二|优先|立刻|立即|马上|避免|不要|禁止|必须|应当|建议|改用|替换"
    r"|至少|最多|不超过|以内|≥|≤|<=|>=|priority|first|before|after|avoid|never|must|should)",
    re.I,
)
# A code identifier: snake_case with an underscore, CamelCase, or a .rs/.py/
# .sh/.js name.  "worker_should_start", "WorldCache", "execute", "llm.rs".
_IDENT_RE = re.compile(
    r"(?:\b[a-z][a-z0-9]*_[a-z0-9_]+\b|\b[A-Z][a-z0-9]+[A-Z]\w*\b"
    r"|\b\w+\.(?:rs|py|sh|js|mjs|ts|toml|yml|json|md|css|html)\b)"
)
# Slogans/summaries that contain no verifiable claim at all.
_SLOGAN_RE = re.compile(
    r"^(紧急|优先|注意|建议|记住|保持|继续|加油|收到|明白|好的|ok|done|完成|无|暂无)"
    r"[。.!！]?$",
    re.I,
)


# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------


def env_int(name: str, default: int) -> int:
    try:
        value = int(str(os.environ.get(name, "")).strip())
    except (TypeError, ValueError):
        return default
    return value


def env_flag(name: str, default: bool = True) -> bool:
    raw = str(os.environ.get(name, "")).strip().lower()
    if not raw:
        return default
    return raw not in ("0", "false", "no", "off")


def log(msg: str) -> None:
    try:
        sys.stderr.write(f"[rpm-consumer] {msg}\n")
    except Exception:  # noqa: BLE001 - logging must never break the caller
        pass


def normalize_text(text: Any) -> str:
    return re.sub(r"\s+", " ", str(text or "")).strip()


def redact(text: str) -> str:
    return _SECRET_REDACT.sub("[redacted]", text)


def cap(text: str, limit: int) -> str:
    text = normalize_text(text)
    if len(text) > limit:
        text = text[: max(0, limit - 1)].rstrip() + "…"
    return text


def looks_secret(text: str) -> bool:
    return any(p.search(text) for p in _SECRET_PATTERNS)


def digest(*parts: str) -> str:
    return hashlib.sha256("\x1f".join(parts).encode("utf-8", "replace")).hexdigest()[:16]


def job_id(prompt_id: str, content: str) -> str:
    return "j" + digest(str(prompt_id), normalize_text(content))


def board_id(text: str) -> str:
    return hashlib.sha256(re.sub(r"\s+", "", str(text or "")).encode("utf-8")).hexdigest()[:16]


def worker_offset(wid: str, n_analyze: int) -> int | None:
    m = re.fullmatch(r"\s*([A-Za-z]*)(\d+)\s*", str(wid or ""))
    if not m:
        return None
    prefix, idx = m.group(1).lower(), int(m.group(2))
    if prefix in ("", "a"):
        return idx
    if prefix == "e":
        return n_analyze + idx
    return None


def n_analyze() -> int:
    return max(0, env_int("DSH_ANALYZE_WORKERS", 6))


def n_workers() -> int:
    n = n_analyze() + max(0, env_int("DSH_EDIT_WORKERS", 2))
    return n if n > 0 else 8


def is_editor(wid: str) -> bool:
    return str(wid or "").strip().lower().startswith("e")


def worker_slot(wid: str) -> int:
    total = n_workers()
    offset = worker_offset(wid, n_analyze())
    if offset is None:
        log(f"cannot parse worker id {wid!r}; using slot 0")
        offset = 0
    return offset % total


def file_age_sec(path: str) -> float | None:
    try:
        return max(0.0, time.time() - os.stat(path).st_mtime)
    except OSError:
        return None


class FileLock:
    """Exclusive flock on a sidecar file (shared across processes)."""

    def __init__(self, path: str) -> None:
        self.path = path
        self.fh = None

    def __enter__(self) -> "FileLock":
        os.makedirs(os.path.dirname(self.path) or ".", exist_ok=True)
        self.fh = open(self.path, "a+")
        # Bounded acquisition: a stuck holder must not hang the consumer forever.
        deadline = time.monotonic() + LOCK_TIMEOUT_SEC
        while True:
            try:
                fcntl.flock(self.fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                return self
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    self.fh.close()
                    self.fh = None
                    raise TimeoutError(
                        f"could not acquire {self.path} within {LOCK_TIMEOUT_SEC}s"
                    )
                time.sleep(0.05)

    def __exit__(self, *exc: Any) -> None:
        if self.fh is not None:
            try:
                fcntl.flock(self.fh.fileno(), fcntl.LOCK_UN)
            finally:
                self.fh.close()
                self.fh = None


def atomic_write(path: str, text: str) -> None:
    directory = os.path.dirname(os.path.abspath(path)) or "."
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".rpm-consumer.", suffix=".tmp", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


# ---------------------------------------------------------------------------
# job store (jsonl, append-only; append/compact under an flock)
# ---------------------------------------------------------------------------


def _read_jsonl(path: str) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if isinstance(row, dict):
                    rows.append(row)
    except FileNotFoundError:
        return rows
    except OSError as exc:
        log(f"cannot read {path}: {exc}")
    return rows


def load_jobs() -> dict[str, dict[str, Any]]:
    """Latest version of every job (later lines win)."""
    jobs: dict[str, dict[str, Any]] = {}
    for row in _read_jsonl(JOBS_PATH):
        jid = str(row.get("id") or "")
        if not jid:
            continue
        prev = jobs.get(jid)
        if prev is None:
            jobs[jid] = row
        else:
            prev.update(row)
    return jobs


def _append_jobs(rows: Iterable[dict[str, Any]]) -> int:
    rows = list(rows)
    if not rows:
        return 0
    os.makedirs(os.path.dirname(os.path.abspath(JOBS_PATH)) or ".", exist_ok=True)
    with open(JOBS_PATH, "a", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")
        fh.flush()
        os.fsync(fh.fileno())
    return len(rows)


def compact_if_needed(jobs: dict[str, dict[str, Any]]) -> None:
    try:
        with open(JOBS_PATH, encoding="utf-8", errors="replace") as fh:
            lines = sum(1 for _ in fh)
    except OSError:
        return
    if lines <= max(1000, 3 * len(jobs)):
        return
    ordered = sorted(jobs.values(), key=lambda j: int(j.get("ts") or 0))
    atomic_write(JOBS_PATH, "".join(
        json.dumps(j, ensure_ascii=False, separators=(",", ":")) + "\n" for j in ordered
    ))


# ---------------------------------------------------------------------------
# job construction: evidence decides whether an answer is workable
# ---------------------------------------------------------------------------


def _rel_path(raw: str) -> str | None:
    raw = str(raw or "").strip()
    if not raw:
        return None
    if raw.startswith("/"):
        if not raw.startswith(ROOT + "/"):
            return None
        raw = raw[len(ROOT) + 1:]
    raw = raw.lstrip("./")
    if ".." in raw.split("/"):
        return None
    return raw or None


def file_anchors(text: str) -> list[str]:
    """Repo-relative paths named by an answer (only ones that really exist).

    A path is accepted when it exists under ROOT or under the directory this
    script lives in (`.../scripts/continuous/../../`), so the check keeps
    working when WHALE_ROOT points at a scratch/temp root (tests) while the
    code being described lives in the checkout next to this file.
    """
    anchors: list[str] = []
    for m in _ANCHOR_RE.finditer(text):
        rel = _rel_path(m.group(1))
        if not rel:
            continue
        try:
            exists = os.path.isfile(os.path.join(ROOT, rel)) or os.path.isfile(
                os.path.join(_SCRIPT_REPO_ROOT, rel)
            )
        except OSError:
            exists = False
        if exists:
            anchors.append(rel)
        if len(anchors) >= 3:
            break
    return anchors


def unverified_paths(text: str) -> list[str]:
    """Repo paths the answer names that do NOT exist (bounded, ordered).

    The counterpart of ``file_anchors``: those are the paths a worker can read.
    These are the ones it must disprove first, so a fabricated location in an
    answer does not cost a run spent guessing where the code is.
    """
    found: list[str] = []
    for m in _ANCHOR_RE.finditer(text or ""):
        rel = _rel_path(m.group(1))
        if not rel or rel in found:
            continue
        try:
            exists = os.path.isfile(os.path.join(ROOT, rel)) or os.path.isfile(
                os.path.join(_SCRIPT_REPO_ROOT, rel)
            )
        except OSError:
            exists = False
        if not exists:
            found.append(rel)
        if len(found) >= 3:
            break
    return found


def answer_negates(content: str) -> bool:
    return bool(_NEGATION_RE.search(content))


def classify(content: str, tag: str, source: str) -> tuple[str, list[str]]:
    """Return ``(scope, anchors)`` or raise ``IngestSkip(reason)``.

    scope is ``"code"`` (the answer is a repo finding: it must name a file or
    an endpoint, so a worker can verify it by reading the code) or ``"game"``
    (the answer is play/lane advice: verified against the live world by a
    worker).  Anything that carries no verifiable claim at all -- a bare
    slogan, a fragment, a chatty summary -- is skipped *here*, before it can
    cost a claim or a dsh run.
    """
    tag = (tag or "").strip()
    anchors = file_anchors(content)
    if source == "findings":
        # Findings written by dsh consult steps already carry file:line.
        return ("code" if anchors else "game"), anchors
    if anchors:
        return "code", anchors
    network = bool(_NET_RE.search(content))
    if tag in CODE_TAGS:
        # A code answer names a file, an identifier (`snake_case` / `CamelCase`),
        # an endpoint, or a concrete priority/limit.  A bare generic suggestion
        # ("加缓存", "注意边界") names nothing a worker could read, so it is the
        # 答完即丢 case the gate exists for.
        if network or _FINDING_RE.search(content) or _IDENT_RE.search(content) or _PRIORITY_RE.search(content):
            return "code", []
        raise IngestSkip("no-anchor")
    # Game advice: it must carry an action, a priority or a constraint.
    # "先烤后卖，腾仓 3 格" / "优先抢收小麦" / "给 execute 加熔断，失败 3 次后 30s 冷却"
    # are all verifiable against the world; "紧急补货下单" (4 chars) is not.
    if not (_ACTION_RE.search(content) or _PRIORITY_RE.search(content)):
        raise IngestSkip("no-action")
    return "game", []


class IngestSkip(Exception):
    """A source row that carries no verifiable claim (reason in ``args[0]``)."""


def build_job(row: dict[str, Any], source: str) -> tuple[dict[str, Any] | None, str]:
    """Return (job, "") or (None, reason)."""
    content = normalize_text(row.get("content"))
    if len(content) < TEXT_MIN:
        return None, "short"
    if len(content) > TEXT_MAX:
        return None, "too-long"
    if looks_secret(content):
        return None, "secret"
    if _SLOGAN_RE.match(content):
        return None, "slogan"
    prompt = normalize_text(row.get("prompt") or row.get("prompt_text"))
    tag = str(row.get("tag") or "rpm")[:24]
    try:
        scope, anchors = classify(content, tag, source)
    except IngestSkip as exc:
        return None, str(exc)
    jid = job_id(str(row.get("prompt_id") or source), content)
    job = {
        "id": jid,
        # The question that produced the answer: every re-answer shares it, so
        # a settled question retires its older/newer generations (superseded).
        "prompt_id": str(row.get("prompt_id") or "")[:80],
        "source": source,
        "tag": tag or "rpm",
        "ts": int(row.get("ts") or time.time()),
        "prompt": cap(prompt, PROMPT_CAP),
        "text": cap(redact(content), TEXT_CAP),
        "anchors": anchors,
        "scope": scope,
        "board_id": board_id(content),
        "status": "open",
        "cycles": 0,
        "ingested_ts": int(time.time()),
    }
    return job, ""


def ingest(force: bool = False) -> dict[str, int]:
    """Materialize new jobs from advisories.jsonl + findings.jsonl.

    Cursor (``.runtime/rpm/ingest-cursor.json``) holds each source's inode and
    byte offset, so an already-ingested file is never re-read; a changed inode
    (rotation) restarts from 0.  ``force`` re-reads everything but still
    dedupes by job id.
    """
    counts = {"added": 0, "skipped": 0, "errors": 0}
    with FileLock(os.path.join(os.path.dirname(os.path.abspath(JOBS_PATH)) or ".", "jobs.lock")):
        jobs = load_jobs()
        cursor_path = os.path.join(RUNTIME, "rpm", "ingest-cursor.json")
        try:
            cursor = json.load(open(cursor_path, encoding="utf-8"))
            if not isinstance(cursor, dict):
                cursor = {}
        except (OSError, ValueError):
            cursor = {}
        new_rows: list[dict[str, Any]] = []
        reasons: dict[str, int] = {}
        for source, path in (("advisories", ADVISORIES_PATH), ("findings", FINDINGS_PATH)):
            try:
                st = os.stat(path)
            except OSError:
                continue
            state = cursor.get(source) or {}
            start = 0 if force else (
                int(state.get("offset") or 0) if int(state.get("ino") or -1) == st.st_ino else 0
            )
            if start > st.st_size:
                start = 0
            try:
                with open(path, "rb") as fh:
                    fh.seek(start)
                    chunk = fh.read()
            except OSError as exc:
                log(f"cannot read {path}: {exc}")
                counts["errors"] += 1
                continue
            consumed = 0
            for raw in chunk.splitlines(keepends=True):
                if not raw.endswith(b"\n"):
                    break  # a half-written tail line: read it next time
                consumed += len(raw)
                try:
                    row = json.loads(raw.decode("utf-8", "replace"))
                except ValueError:
                    continue
                if not isinstance(row, dict):
                    continue
                job, reason = build_job(row, source)
                if job is None:
                    reasons[reason] = reasons.get(reason, 0) + 1
                    continue
                if job["id"] in jobs:
                    continue
                jobs[job["id"]] = job
                new_rows.append(job)
            cursor[source] = {"ino": st.st_ino, "offset": start + consumed}
        # Compact *before* appending the new jobs: append-then-compact rewrites
        # the store from the stale `jobs` snapshot and drops the new rows, so
        # every answer ingested on a compaction tick was lost (答完即丢).
        compact_if_needed(jobs)
        counts["added"] = _append_jobs(new_rows)
        counts["skipped"] = sum(reasons.values())
        if reasons:
            log("ingest skipped " + ", ".join(f"{k}={v}" for k, v in sorted(reasons.items())))
        atomic_write(cursor_path, json.dumps(cursor, sort_keys=True) + "\n")
    return counts


# ---------------------------------------------------------------------------
# selection
# ---------------------------------------------------------------------------


def claim_ttl() -> int:
    return max(60, env_int("RPM_CLAIM_TTL_SEC", 5400))


def max_cycles() -> int:
    return max(1, env_int("RPM_MAX_WORK_CYCLES", 1))


def reuse_sec() -> int:
    return max(0, env_int("RPM_INSIGHT_REUSE_SEC", 86400))


def max_age_sec() -> int:
    return max(0, env_int("RPM_MAX_WORK_AGE_SEC", 7 * 86400))


def in_flight(job: dict[str, Any], now: float) -> bool:
    """Claimed by a live run (not committed, claim not expired).

    The claim clock is the newest claim/release timestamp: a released claim
    leaves the old ``claimed_ts`` behind, and without this a job released once
    could be re-claimed but never re-released (stuck until the TTL).
    """
    if job.get("status") != "claimed":
        return False
    claimed = max(
        float(job.get("claimed_ts") or 0), float(job.get("released_ts") or 0)
    )
    return (now - claimed) < claim_ttl()


def is_open(job: dict[str, Any], now: float) -> bool:
    """Settled jobs never return; live claims are excluded; stale claims are retried."""
    if job.get("verdict"):
        if int(job.get("cycles") or 0) >= max_cycles():
            return False
        if (now - float(job.get("settled_ts") or 0)) < reuse_sec():
            return False
    if in_flight(job, now):
        return False
    if job.get("status") == "expired":
        return False
    return True


def superseded(job: dict[str, Any], jobs: dict[str, dict[str, Any]]) -> bool:
    """True when a newer generation of the same question already exists.

    ``job_id`` hashes (prompt_id, content), so every *re-answer* of the same
    question is a new job.  Once a generation was rejected/applied, the older
    generations of that question can only repeat a settled answer: claiming
    them is 空转 (the exact same finding, re-verified forever).
    """
    if not job.get("prompt_id"):
        return False
    for other in jobs.values():
        if other.get("prompt_id") != job["prompt_id"] or other["id"] == job["id"]:
            continue
        if other.get("verdict") or other.get("status") in ("expired", "superseded"):
            return True
        if int(other.get("ts") or 0) > int(job.get("ts") or 0):
            return True  # a newer answer to the same question exists
    return False


def is_expired(job: dict[str, Any], now: float) -> bool:
    """Too old to be worth a run (RPM_MAX_WORK_AGE_SEC, measured from ingest).

    A stale answer is dropped when claimed, never handed to a worker: spending
    a model turn on advice from days ago is 空转.
    """
    age = max_age_sec()
    if not age:
        return False
    born = float(job.get("ingested_ts") or job.get("ts") or 0)
    return born > 0 and (now - born) > age


def select(wid: str, jobs: dict[str, dict[str, Any]] | None = None, now: float | None = None) -> list[dict[str, Any]]:
    """Jobs this worker may claim right now.

    The edit worker (``e*``) gets the oldest open job that names files, so
    landable findings are applied first; analyze workers (``a*``) verify the
    rest, spread over the fleet by slot so two workers never verify the same
    finding.
    """
    now = time.time() if now is None else now
    jobs = load_jobs() if jobs is None else jobs
    # Expired / superseded jobs are skipped here; claim() drops them.
    open_jobs = [
        j for j in jobs.values()
        if is_open(j, now) and not is_expired(j, now) and not superseded(j, jobs)
    ]
    # One global FIFO order.  A hash-slot shard (id % n_workers == slot) looks
    # fair but leaves a worker with nothing to claim whenever the queue is
    # short or clumpy -- the supervisor's peek gate then never starts it, so
    # the other workers serialise the backlog.  The claim lock below makes
    # "oldest first" race-free: two workers never take the same job.
    open_jobs.sort(key=lambda j: (int(j.get("ts") or 0), j["id"]))
    if is_editor(wid):
        with_anchor = [j for j in open_jobs if j.get("anchors")]
        return (with_anchor or open_jobs)[:1]
    return open_jobs[:1]


def no_work_reason(wid: str, jobs: dict[str, dict[str, Any]] | None = None, now: float | None = None) -> str:
    now = time.time() if now is None else now
    jobs = load_jobs() if jobs is None else jobs
    if not jobs:
        return "no-jobs (hammer paused or nothing ingestable yet)"
    if any(in_flight(j, now) for j in jobs.values()):
        return "all-claimed (in flight)"
    if any(not j.get("verdict") and is_open(j, now) for j in jobs.values()):
        return "race (claimable now)"
    return "done (every job settled)"


SECTION_HEADER = (
    "## 本次工单（CodeFlow 答案 → 可验证结论；只做这一条）\n"
    "- 先 read/grep 核实「证据」；回答里带虚构的行号是常态，以代码为准。\n"
    "- 结论三选一，写在回复最后一行：`VERDICT: applied|rejected|no-work` + 一句理由。\n"
    "- applied 必须同时给出 `EVIDENCE: <文件:行> ...`（改了哪里）；rejected 写清为什么证据不成立；\n"
    "  no-work 说明证据成立但无需改动，并引用证据原文。没有证据的 applied 会被降级为 no-work。\n"
    "- 禁止触碰 secrets/credentials/.runtime/env/mingyue.secrets.json/mingyue.json；禁止 git push。"
)


def render_section(wid: str, picked: list[dict[str, Any]]) -> str:
    lines = [f"KEYS:{','.join(j['id'] for j in picked)}"]
    # Board rows a relayed job stands for.  The worker loop reads this line and
    # passes it back on --commit, so a row is closed exactly when its job is
    # settled -- not when it merely left ``pending``.
    boards = [str(j["board_id"]) for j in picked if j.get("board_id")]
    if boards:
        lines.append("BOARD:" + ",".join(boards))
    if not picked:
        return "\n".join(lines) + "\n"
    lines.append(SECTION_HEADER)
    for i, job in enumerate(picked, 1):
        lines.append(f"### {i}. [{job.get('tag')}] job={job['id']} source={job.get('source')}")
        if job.get("prompt"):
            lines.append(f"- 证据·原始提问：{cap(job['prompt'], PROMPT_CAP)}")
            # The prompt carries the file excerpt / metric the answer is about.
            # Without it a code job whose answer only names a symbol is
            # unverifiable (the worker would grep the whole repo).
            lines.append(
                "- 定位提示：答案可能只点了符号名；先用上面提问里的文件名/片段 grep 定位"
                "（`grep -rn '<符号>' scripts crates mingyue`），再读那段代码。"
            )
        if job.get("anchors"):
            lines.append("- 证据·涉及文件：" + ", ".join(job["anchors"]))
        # `anchors` only holds paths that exist on disk, so a code answer that
        # names a file is still unanchored when the file does not exist (the
        # model invents paths routinely).  `build_job` never stores the raw
        # `content`, only the redacted/capped `text`, so paths are read from
        # `text`; an anchor regex match sits near the start of the answer, well
        # inside TEXT_CAP, and a "[redacted]" marker is never a repo path.
        source = job.get("text") or ""
        unverified = [] if "[redacted]" in source else unverified_paths(source)
        if unverified:
            lines.append(
                "- 证据·未核实路径（答案点名但仓库里不存在；先 `ls`/`grep` 确认，"
                "确认不存在就是 rejected「不成立」）：" + ", ".join(unverified)
            )
        lines.append(f"- 待核实答案：{cap(job.get('text') or '', TEXT_CAP)}")
        if job.get("scope") == "game":
            # No repo file:line exists for play advice; the evidence is the
            # live world.  The worker settles it by checking state/mingyue and
            # the work orders, not by editing code.
            lines.append(
                "- 证据类型：对局建议（无代码行号）。用 state/mingyue/{goals,comms,events}.jsonl"
                "、state/alerts.jsonl、state/wo/ 与 mingyue 看板核实：该动作是否已做/是否可行/是否会冲突。"
            )
            lines.append(
                "- applied 需给出可核验的证据（如 state/mingyue/...:行 或 工单回执 id）；"
                "rejected 写「不成立」+原因；no-work 表示建议成立但当前无动作可做（引用证据原文）。"
            )
        mode = "编辑（可在 worktree 落地）" if is_editor(wid) else "只读核实（不要编辑文件）"
        lines.append(f"- 你的角色：{mode}")
    return "\n".join(lines) + "\n"


_BOARD_CODE_RE = re.compile(r"[\w./-]+\.(?:rs|py|sh|toml|json|md|mjs|ts|yml)\b|`[^`]+`")
_BOARD_GAME_RE = re.compile(r"基地|农田|作物|种植|烹饪|菜谱|鱼|矿|捕|采集|任务|订单|收获|扩建")


def _board_job(row: dict[str, Any]) -> dict[str, Any]:
    """One taskboard row -> one job row (same shape as ``build_job``).

    A board row is an answer the pipeline already accepted (``text``), so it
    carries its own evidence: ``text`` for ``parse_verdict``, ``anchors`` /
    unverified paths for the worker, and ``board_id`` so ``--commit`` closes
    the row.  ``ts``/``cycles``/``max_cycles`` are what make ``is_open`` true.
    """
    text = " ".join(str(row.get("title") or "").split()).strip()
    tag = str(row.get("tag") or "rpm")[:24]
    # ``ingested_ts`` is what ``is_expired`` measures: a row relayed today must
    # not inherit the row's ``ts`` as its age (a row re-written by taskboard
    # keeps its original ts, so the job would be born already stale).
    scope = "game" if _BOARD_GAME_RE.search(text) and not _BOARD_CODE_RE.search(text) else "code"
    return {
        "id": "board-" + str(row.get("id") or board_id(text)),
        "ts": int(row.get("ts") or time.time()),
        "cycles": 0,
        "max_cycles": max_cycles(),
        "status": "open",
        "tag": tag,
        "source": "taskboard",
        "prompt": "",
        "text": text[:TEXT_CAP],
        "anchors": [] if "[redacted]" in text else file_anchors(text),
        "scope": scope,
        "board_id": str(row.get("id") or board_id(text)),
        "ingested_ts": int(time.time()),
    }


def relay_board() -> int:
    """Materialize pending taskboard rows into the job store (idempotent).

    Without this the board is a second queue nothing can claim: ``select``
    reads ``jobs.jsonl`` only, so a ``[meals]``/``[farm]``/``[code]`` row sat
    pending until its TTL while every worker idled -- the workflow was not
    connected.  A row whose job is already settled stays settled (the job
    store is authoritative; ``board_id`` dedupes).
    """
    try:
        with open(TASKBOARD_PATH, encoding="utf-8") as fh:
            board = json.load(fh)
    except (OSError, ValueError):
        return 0
    rows = [r for r in (board.get("pending") or []) if isinstance(r, dict) and r.get("id")]
    if not rows:
        return 0
    lock_dir = os.path.dirname(os.path.abspath(JOBS_PATH)) or "."
    with FileLock(os.path.join(lock_dir, "jobs.lock")):
        jobs = load_jobs()
        known = {str(j.get("board_id")) for j in jobs.values() if j.get("board_id")}
        fresh: list[dict[str, Any]] = []
        for row in rows:
            if str(row["id"]) in known:
                continue
            job = _board_job(row)
            known.add(str(row["id"]))
            if job["id"] in jobs:
                continue
            jobs[job["id"]] = job
            fresh.append(job)
        if fresh:
            _append_jobs(fresh)
            compact_if_needed(jobs)
    return len(fresh)


def claim(wid: str) -> list[dict[str, Any]]:
    # Cheap and idempotent: a row added by taskboard.py after the supervisor's
    # last ingest is claimable on the next worker start instead of idling
    # until the TTL (the [meals]/[farm]/[code] rows never left the board).
    relay_board()
    lock_dir = os.path.dirname(os.path.abspath(JOBS_PATH)) or "."
    with FileLock(os.path.join(lock_dir, "jobs.lock")):
        jobs = load_jobs()
        now = time.time()
        # Mark jobs that can never be worked (aged out / repeated a settled
        # question) so status stays honest; they would be skipped by select()
        # anyway, so this only stops them from bloating the open count.
        dead = [
            j for j in jobs.values()
            if not j.get("verdict")
            and (is_expired(j, now) or superseded(j, jobs))
        ]
        if dead:
            _append_jobs(
                {
                    "id": j["id"],
                    "status": "expired" if is_expired(j, now) else "superseded",
                    "expired_ts": int(now),
                }
                for j in dead
            )
            for j in dead:
                jobs[j["id"]]["status"] = (
                    "expired" if is_expired(j, now) else "superseded"
                )
        picked = select(wid, jobs, now)
        rows = []
        # Identifies *this* claim, so a late release from an expired run can
        # never clear a newer claim by another worker.
        claim_id = "c" + digest(str(now), wid, ",".join(j["id"] for j in picked))[:12]
        for job in picked:
            row = {
                "id": job["id"],
                "status": "claimed",
                "claimed_ts": int(now),
                "wid": wid,
                "cycles": int(job.get("cycles") or 0),
                "verdict": job.get("verdict") or "",
                "claim_id": claim_id,
            }
            rows.append(row)
        _append_jobs(rows)
        # Compact while we still hold the lock (the rows above are already on
        # disk; compact_if_needed rewrites the latest version of every job).
        if rows:
            merged = dict(jobs)
            for row in rows:
                merged[row["id"]] = {**merged.get(row["id"], {}), **row}
            compact_if_needed(merged)
    return picked


# ---------------------------------------------------------------------------
# commit
# ---------------------------------------------------------------------------


def parse_verdict(text: str) -> tuple[str, str]:
    """Extract (verdict, evidence) from a run's final answer.

    Returns ("", "") when the run did not state a verdict (bluff/aborted).
    """
    m = re.search(r"VERDICT\s*[:：]\s*(applied|rejected|no-work)\b", text or "", re.I)
    if not m:
        return "", ""
    verdict = m.group(1).lower()
    ev = re.search(r"EVIDENCE\s*[:：]\s*(.+)", text or "", re.I)
    evidence = normalize_text(ev.group(1)) if ev else ""
    return verdict, evidence[:EVIDENCE_CAP]


def _close_board(job: dict[str, Any], verdict: str, note: str, now: int,
                 ids: Iterable[str] | None = None) -> int:
    """Move a settled job's board rows from ``pending`` to ``done``.

    ``ids`` are the rows the section listed on its ``BOARD:`` line (the loop
    passes them back); without it the job's own ``board_id`` is closed.  The
    lock is the one ``taskboard.py`` takes: a relay that adds a row while this
    rewrite is in flight would otherwise be lost.
    """
    wanted = {str(i) for i in (ids if ids is not None else [job.get("board_id")]) if i}
    if not wanted:
        return 0
    with FileLock(os.path.join(os.path.dirname(os.path.abspath(TASKBOARD_PATH)) or ".", "taskboard.lock")):
        try:
            board = json.load(open(TASKBOARD_PATH, encoding="utf-8"))
        except (OSError, ValueError):
            return 0
        if not isinstance(board, dict):
            return 0
        pending = [row for row in (board.get("pending") or []) if isinstance(row, dict)]
        done = board.get("done") if isinstance(board.get("done"), dict) else {}
        keep = [row for row in pending if str(row.get("id")) not in wanted]
        closed = len(pending) - len(keep)
        if not closed:
            return 0
        for row_id in wanted:
            done[row_id] = {"ts": now, "verdict": verdict, "note": note[:200], "tag": job.get("tag")}
        board.update({"pending": keep, "done": done, "ts": now})
        atomic_write(TASKBOARD_PATH, json.dumps(board, ensure_ascii=False, separators=(",", ":")) + "\n")
    return closed


def commit(wid: str, keys: list[str], verdict: str, evidence: str = "", note: str = "",
           board_ids: Iterable[str] | None = None) -> dict[str, Any]:
    """Settle jobs.  Returns a summary; ``released`` jobs go back to open."""
    now = int(time.time())
    effective = verdict if verdict in VERDICTS else "no-work"
    downgraded = []
    if effective == "applied" and not (evidence or "").strip():
        effective = "no-work"
        downgraded = list(keys)
        note = (note + " " if note else "") + "applied without EVIDENCE -> no-work"
    lock_dir = os.path.dirname(os.path.abspath(JOBS_PATH)) or "."
    summary = {"settled": 0, "released": 0, "unknown": 0, "verdict": effective, "downgraded": downgraded}
    rows: list[dict[str, Any]] = []
    closed_board = 0
    with FileLock(os.path.join(lock_dir, "jobs.lock")):
        jobs = load_jobs()
        for key in keys:
            key = str(key).strip()
            job = jobs.get(key)
            if job is None:
                summary["unknown"] += 1
                continue
            # Only the holder of a live claim may settle it.  Without this a
            # late/foreign commit (another worker, an expired claim taken over
            # by someone else) could overwrite the real verdict or settle a
            # job nobody verified (bluff commit).
            if job.get("status") != "claimed":
                summary["unknown"] += 1
                continue
            if job.get("wid") and str(job.get("wid")) != wid:
                summary["unknown"] += 1
                continue
            if not in_flight(job, float(now)):
                summary["unknown"] += 1  # claim expired: another run owns it now
                continue
            if job.get("verdict") and int(job.get("cycles") or 0) >= max_cycles():
                summary["unknown"] += 1  # already settled: never re-settle
                continue
            cycles = int(job.get("cycles") or 0) + 1
            rows.append(
                {
                    "id": key,
                    "status": "settled",
                    "verdict": effective,
                    "evidence": cap(evidence or note, EVIDENCE_CAP),
                    "wid": wid,
                    "settled_ts": now,
                    "cycles": cycles,
                }
            )
            summary["settled"] += 1
            closed_board += _close_board(job, effective, evidence or note, now, board_ids)
        _append_jobs(rows)
        compact_if_needed(jobs)
    summary["board_closed"] = closed_board
    _mark_reviewed(wid)
    log(f"commit wid={wid} verdict={effective} settled={summary['settled']} "
        f"unknown={summary['unknown']} board_closed={closed_board}")
    return summary


def _mark_reviewed(wid: str) -> None:
    """Record that `wid` reviewed the consumer inputs up to now.

    The supervisor gate re-opens when the day's focus file / playbook is newer
    than this mark; without it a reviewed input would re-open the gate on every
    cycle (空转).  Written for no-work verdicts too: they are a review.
    """
    try:
        path = os.path.join(RUNTIME, "workers", f"{wid}.reviewed")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(str(int(time.time())) + "\n")
    except OSError:
        pass


def release(wid: str, keys: list[str], reason: str = "") -> int:
    """Return a claimed-but-unsettled job to the pool (timeout/crash)."""
    lock_dir = os.path.dirname(os.path.abspath(JOBS_PATH)) or "."
    now = int(time.time())
    released = 0
    with FileLock(os.path.join(lock_dir, "jobs.lock")):
        jobs = load_jobs()
        rows = []
        for key in keys:
            job = jobs.get(str(key).strip())
            if job is None or job.get("status") != "claimed" or job.get("verdict"):
                continue
            # A late release (timeout cleanup) must not free a claim that a
            # newer run already holds: only the holder may release.
            if job.get("wid") and str(job.get("wid")) != wid:
                log(f"release ignored: {job['id']} is claimed by {job.get('wid')}, not {wid}")
                continue
            # Never resurrect a settled job: a cleanup release after a commit
            # would clear its verdict and put it back in the queue.  The row
            # deliberately omits `verdict`, so load_jobs() keeps the old one.
            if job.get("verdict"):
                continue
            rows.append({"id": job["id"], "status": "open", "released_ts": now,
                         "release_reason": cap(reason, 120), "wid": wid})
            released += 1
        _append_jobs(rows)
    if released:
        log(f"release wid={wid} n={released} reason={reason[:80]}")
    return released


# ---------------------------------------------------------------------------
# views
# ---------------------------------------------------------------------------


def stats_view(jobs: dict[str, dict[str, Any]], now: float | None = None) -> dict[str, Any]:
    now = time.time() if now is None else now
    by_verdict: dict[str, int] = {}
    for job in jobs.values():
        if job.get("verdict"):
            by_verdict[job["verdict"]] = by_verdict.get(job["verdict"], 0) + 1
    # Open == claimable right now (superseded/expired jobs are not open), so
    # write-status/peek never claim "work available" that select() refuses.
    open_n = sum(
        1 for j in jobs.values()
        if not j.get("verdict") and is_open(j, now) and not superseded(j, jobs)
    )
    claimed_n = sum(1 for j in jobs.values() if in_flight(j, now))
    anchors_n = sum(1 for j in jobs.values() if j.get("anchors") and not j.get("verdict"))
    return {
        "jobs": len(jobs),
        "open": open_n,
        "claimed": claimed_n,
        "with_evidence": anchors_n,
        "verdicts": by_verdict,
        "jobs_path": JOBS_PATH,
        "advisories_age_sec": file_age_sec(ADVISORIES_PATH),
    }


def cmd_peek(wid: str | None) -> int:
    now = time.time()
    jobs = load_jobs()
    view = stats_view(jobs, now)
    claimable = view["open"]
    payload = {
        "ts": int(now),
        "claimable": claimable,
        "jobs": view["jobs"],
        "open": view["open"],
        "claimed": view["claimed"],
        "verdicts": view["verdicts"],
        "waiters": sorted({str(j.get("wid")) for j in jobs.values() if in_flight(j, now) and j.get("wid")}),
    }
    if wid:
        payload["wid"] = wid
        payload["worker_claimable"] = len(select(wid, jobs, now))
        if not payload["worker_claimable"]:
            payload["reason"] = no_work_reason(wid, jobs, now)
    print(json.dumps(payload, ensure_ascii=False))
    return 0


def cmd_status() -> int:
    now = time.time()
    payload = stats_view(load_jobs(), now)
    payload.update({"n_workers": n_workers(), "max_cycles": max_cycles(), "claim_ttl_sec": claim_ttl()})
    print(json.dumps(payload, ensure_ascii=False))
    return 0


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="CodeFlow answers -> dsh worker jobs")
    ap.add_argument("--wid", help="worker id, e.g. a0..a5, e0..e1")
    ap.add_argument("--claim", action="store_true", help="claim one job for this worker")
    ap.add_argument("--commit", "--mark", dest="commit", action="store_true", help="settle claimed jobs")
    ap.add_argument("--release", action="store_true", help="release claimed jobs without a verdict")
    ap.add_argument("--keys", default="", help="comma separated job ids")
    ap.add_argument("--keys-file", help="file with comma/whitespace separated job ids")
    ap.add_argument("--verdict", choices=VERDICTS, help="verdict for --commit")
    ap.add_argument("--evidence", default="", help="file:line evidence quoted by the run")
    ap.add_argument("--note", default="", help="short note stored with the verdict")
    ap.add_argument("--reason", default="", help="why (with --release)")
    ap.add_argument("--out", help="write the claimed section to this file (atomic)")
    ap.add_argument("--print", dest="to_stdout", action="store_true", help="write the claimed section to stdout")
    ap.add_argument("--peek", action="store_true", help="print claimable JSON")
    ap.add_argument("--status", action="store_true", help="print job-store JSON")
    ap.add_argument("--ingest", action="store_true", help="materialize jobs from advisories/findings")
    ap.add_argument("--force", action="store_true", help="(with --ingest) re-read from offset 0")
    ap.add_argument("--json", action="store_true", help="JSON output where applicable")
    ap.add_argument("--id", action="append", default=[], help="taskboard row id (legacy --verdict)")
    ap.add_argument("--board", default="", help="(with --commit) board row ids from the section's BOARD: line")
    args = ap.parse_args(argv)

    if args.status:
        return cmd_status()
    if args.peek:
        return cmd_peek((args.wid or "").strip() or None)
    if args.ingest:
        out = ingest(force=args.force)
        # The board is the second work queue: its rows only become claimable
        # once relayed into the job store (see relay_board).
        out["board_relayed"] = relay_board()
        print(json.dumps(out, ensure_ascii=False))
        return 0
    # Positional worker mode (documented, legacy-friendly): `--wid a3` without
    # --claim is the same claim (superset of the old read-only print), because
    # a section handed to a worker without a claim is a duplicate-run source.
    if not any((args.claim, args.commit, args.release)):
        args.claim = True

    wid = (args.wid or "").strip()
    keys = [k for k in re.split(r"[,\s]+", args.keys or "") if k]
    if args.keys_file:
        try:
            with open(args.keys_file, encoding="utf-8", errors="replace") as fh:
                keys += [k for k in re.split(r"[,\s]+", fh.read()) if k]
        except OSError as exc:
            log(f"cannot read keys file: {exc}")

    if args.commit:
        if not wid:
            ap.error("--commit requires --wid")
        if not keys:
            log("nothing to commit")
            return 0
        verdict = args.verdict or "no-work"
        boards = [b for b in re.split(r"[,\s]+", args.board or "") if b]
        out = commit(wid, keys, verdict, args.evidence, args.note, boards)
        if args.json:
            print(json.dumps(out, ensure_ascii=False))
        return 0
    if args.release:
        if not wid:
            ap.error("--release requires --wid")
        n = release(wid, keys, args.reason)
        if args.json:
            print(json.dumps({"released": n}, ensure_ascii=False))
        return 0
    if args.id:
        ap.error("--id/--verdict row mode was removed; jobs carry their own verdicts")
    if not wid:
        ap.error("--wid is required")
    picked = claim(wid)
    text = render_section(wid, picked)
    if args.out:
        atomic_write(args.out, text)
    elif args.to_stdout or args.claim:
        # Always show the claimed section on stdout when no --out is given
        # (the documented `--wid a0` / `--claim --print` contract).
        try:
            sys.stdout.write(text)
        except BrokenPipeError:
            return 0
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:  # reader went away (head, timeout); not an error
        sys.exit(0)
