#!/usr/bin/env python3
"""Feed CodeFlow insights from the RPM hammer to individual dsh workers.

The hammer (rpm-hammer.py) publishes deduped, hit-ranked insight texts to
``.runtime/rpm-insights.json`` and a short focus list to
``.runtime/dsh-focus.md`` (plus ``.runtime/rpm/optimization.md``).  This tool
turns them into a deterministic, *disjoint* per-worker task section so 6-8
dsh workers do not all chase the same two lines, and tracks which insight a
worker already consumed so a response is used at most once per reuse window.

Modes
-----
    rpm-consumer.py --wid a3
        Print a task section for worker ``a3``.  The first line is
        ``KEYS:<k1>,<k2>``; the rest is the prompt text.  With no claimable
        insight the section is empty (the worker must then idle instead of
<<<<<<< HEAD
        spending a request that can only be discarded).
=======
        spending a request that can only be discarded).  This is read-only.
>>>>>>> wha1/we1

    rpm-consumer.py --wid a3 --out PATH
        Same, written atomically to PATH (used by dsh-worker-loop.sh).

<<<<<<< HEAD
    rpm-consumer.py --wid a3 --section-file PATH
        Like ``--out``, but first picks up a *runner-supplied* section
        (``.runtime/workers/consult/<wid>.md``): a CodeFlow consult the worker
        itself persisted while the hammer was paused.  Without this the
        insight-starved worker would idle forever because the hammer (the only
        other writer of rpm-insights.json) is not running.

    rpm-consumer.py --commit --wid a3 --keys k1,k2
        Mark those insights consumed by ``a3`` (call after a successful dsh
        run).  Also accepts ``--keys-file PATH`` or ``--keys -`` (stdin).

    rpm-consumer.py --add-entries --wid a3 [--tag code] --texts-file PATH
        Turn answers a worker just got from CodeFlow into claimable insights:
        each line of PATH becomes ``{"tag", "text", "hits", "ts"}`` appended
        to the front of ``rpm-insights.json`` (the hammer prepends its own
        rows on every rewrite, so the order is preserved).  Rows already in
        ``RPM_CONSUMED_PATH`` are skipped, and the file is only rewritten when
        at least one row is new, so one answer is consumed exactly once.
=======
    rpm-consumer.py --claim --wid a3 [--out PATH]
        Same as ``--wid`` but records an idempotent claim, so the supervisor's
        ``--peek`` sees that this worker is *about* to spend a request.

    rpm-consumer.py --peek [--wid a3] --json
        Machine summary for orchestration (supervisor gate / write-status):
        ``{"claimable": n, "pending": n, "done": n, "waiters": [...]}``.
        ``claimable`` counts insights this worker could take right now.

    rpm-consumer.py --commit --wid a3 --keys k1,k2 [--verdict applied|rejected|no-work]
        Mark those insights consumed by ``a3`` (call after a dsh run, whatever
        its outcome).  ``applied``/``rejected`` additionally close the matching
        taskboard rows, so the same insight never re-enters the queue.
        Also accepts ``--keys-file PATH`` or ``--keys -`` (stdin).

    rpm-consumer.py --verdict applied|rejected --id ID [--note TEXT]
        Record a verdict for one taskboard row id.
>>>>>>> wha1/we1

    rpm-consumer.py --status
        Print a short JSON summary (for debugging / write-status).

Selection
---------
<<<<<<< HEAD
* source rows come from ``state/rpm/advisories.jsonl`` (the hammer's durable
  queue, newest first, unique by text) followed by ``rpm-insights.json``;
  ``RPM_CONSUMER_ADVISORIES=0`` disables the queue (old behaviour);
* a row handed out but never committed is held for ``RPM_DISPATCH_HOLD_SEC``
  (600) instead of being offered to every worker at once;
* a committed ``advisories.jsonl`` row is a one-shot work item: it is never
  claimable again, even after ``RPM_INSIGHT_REUSE_SEC`` (its content cannot
  change, so re-dispatching it only makes a worker re-derive a done answer);
=======
>>>>>>> wha1/we1
* insights are sorted by ``(-hits, -ts, tag)``;
* ``n_workers = DSH_ANALYZE_WORKERS + DSH_EDIT_WORKERS`` (default 8);
* worker offset: ``a<i>`` -> ``i``, ``e<i>`` -> ``n_analyze + i`` (env
  ``DSH_ANALYZE_WORKERS``, default 6); a bare integer ``N`` is accepted too;
* slice ``items[offset::n_workers]`` (index 0 == slot 0), at most
  ``RPM_INSIGHT_MAX`` (3) items per call, each text capped at 160 chars;
* an insight is skipped when it was consumed less than
  ``RPM_INSIGHT_REUSE_SEC`` (3600) seconds ago, and when its text looks like
  a secret;
<<<<<<< HEAD
* insights whose source file mtime is older than ``RPM_INSIGHT_MAX_AGE_SEC``
  (86400) are ignored entirely;
* synthetic ``lane`` answers ("1. 砍非核心开支 2. 加速回款催收" and the other
  business-line slogans) are skipped: they carry no repository evidence, so a
  worker given one can only answer "不成立" -- a run spent on nothing.  A worker
  with nothing else to do asks CodeFlow a grounded question instead (see
  dsh-worker-loop.sh).  ``RPM_SKIP_SYNTHETIC=0`` restores the old behaviour.
=======
* an insight is skipped forever when it was *rejected* (「不成立」) or when it
  is ``done`` on the taskboard: re-feeding a disproved answer is pure 空转;
* insights whose source file mtime is older than ``RPM_INSIGHT_MAX_AGE_SEC``
  (86400) are ignored entirely.
>>>>>>> wha1/we1

Environment
-----------
RPM_INSIGHTS_PATH, RPM_CONSUMED_PATH, RPM_INSIGHT_REUSE_SEC,
<<<<<<< HEAD
RPM_INSIGHT_MAX_AGE_SEC, RPM_INSIGHT_MAX, RPM_SKIP_SYNTHETIC,
DSH_ANALYZE_WORKERS, DSH_EDIT_WORKERS.
=======
RPM_INSIGHT_MAX_AGE_SEC, RPM_INSIGHT_MAX, DSH_ANALYZE_WORKERS,
DSH_EDIT_WORKERS.
>>>>>>> wha1/we1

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
from typing import Any

ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town").rstrip("/") or "/"
RUNTIME = os.path.join(ROOT, ".runtime")

INSIGHTS_PATH = os.environ.get("RPM_INSIGHTS_PATH") or os.path.join(
    RUNTIME, "rpm-insights.json"
)
CONSUMED_PATH = os.environ.get("RPM_CONSUMED_PATH") or os.path.join(
    RUNTIME, "rpm", "consumed.json"
)
<<<<<<< HEAD
ADVISORIES_PATH = os.environ.get("RPM_ADVISORIES_PATH") or os.path.join(
    ROOT, "state", "rpm", "advisories.jsonl"
)
=======
TASKBOARD_PATH = os.environ.get("RPM_TASKBOARD_PATH") or os.path.join(
    RUNTIME, "taskboard.json"
)


>>>>>>> wha1/we1
def lock_path() -> str:
    """Lock lives next to the *current* consumed file (honours env overrides)."""
    return os.path.join(os.path.dirname(CONSUMED_PATH) or ".", "consumed.lock")


<<<<<<< HEAD
=======
def board_lock_path() -> str:
    return os.path.join(os.path.dirname(TASKBOARD_PATH) or ".", "taskboard.lock")


>>>>>>> wha1/we1
LOCK_PATH = lock_path()

REUSE_SEC = 3600  # default; runtime value from RPM_INSIGHT_REUSE_SEC
MAX_AGE_SEC = 24 * 3600
TEXT_CAP = 160
TAG_CAP = 24
MAX_ITEMS = 3
CONSUMED_CAP = 5000
<<<<<<< HEAD
DISPATCH_HOLD_SEC = max(0, int(os.environ.get("RPM_DISPATCH_HOLD_SEC", "600")))
REWORK_MAX_SEC = 24 * 3600  # cap for rework_gap_sec()
=======
VERDICTS = ("applied", "rejected", "no-work")
>>>>>>> wha1/we1
NO_INSIGHT_LINE = ""  # empty section == no claimable work (worker idles)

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


# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------


def env_int(name: str, default: int) -> int:
    try:
        value = int(str(os.environ.get(name, "")).strip())
    except (TypeError, ValueError):
        return default
    return value


def log(msg: str) -> None:
    try:
        sys.stderr.write(f"[rpm-consumer] {msg}\n")
    except Exception:  # noqa: BLE001 - logging must never break the caller
        pass


def normalize_text(text: Any) -> str:
    return re.sub(r"\s+", " ", str(text or "")).strip()


def insight_key(text: str) -> str:
    """Stable key: sha1 of the normalized text."""
    return hashlib.sha1(normalize_text(text).encode("utf-8", "replace")).hexdigest()


<<<<<<< HEAD
=======
def board_id(text: str) -> str:
    """Same id taskboard.py derives from an answer (sha256, 16 hex chars)."""
    return hashlib.sha256(re.sub(r"\s+", "", str(text or "")).encode("utf-8")).hexdigest()[:16]


>>>>>>> wha1/we1
def looks_secret(text: str) -> bool:
    return any(p.search(text) for p in _SECRET_PATTERNS)


def redact(text: str) -> str:
    return _SECRET_REDACT.sub("[redacted]", text)


def cap_text(text: str, limit: int = TEXT_CAP) -> str:
    text = redact(normalize_text(text))
    if len(text) > limit:
        text = text[: max(0, limit - 1)].rstrip() + "…"
    return text


<<<<<<< HEAD
def worker_offset(wid: str, n_analyze: int, n_edit: int | None = None) -> int | None:
    """Slot of ``wid`` in ``[0, n_workers)``; ``None`` when ``wid`` is unparsable.

    ``a<i>`` -> ``i``, ``e<i>`` -> ``n_analyze + i``.  Indices past their own
    group are folded back into range (``a<i>`` -> ``i % n_analyze``): the old
    formula returned a bare ``idx``, so with the default 6 analyze workers
    ``a6``/``a7`` aliased ``e0``/``e1`` and ``e2`` (offset 8) fell outside the
    ``range(0, len(items), 8)`` stride -- those workers were fed *another*
    worker's items and never their own slice (答完即丢).
    """
=======
def worker_offset(wid: str, n_analyze: int) -> int | None:
>>>>>>> wha1/we1
    m = re.fullmatch(r"\s*([A-Za-z]*)(\d+)\s*", str(wid or ""))
    if not m:
        return None
    prefix, idx = m.group(1).lower(), int(m.group(2))
<<<<<<< HEAD
    if n_edit is None:
        n_edit = env_int("DSH_EDIT_WORKERS", 2)
    n_analyze = max(1, n_analyze)
    n_edit = max(1, n_edit)
    if prefix in ("", "a"):
        return idx % n_analyze
    if prefix == "e":
        return n_analyze + idx % n_edit
=======
    if prefix in ("", "a"):
        return idx
    if prefix == "e":
        return n_analyze + idx
>>>>>>> wha1/we1
    return None


def reuse_sec() -> int:
    value = env_int("RPM_INSIGHT_REUSE_SEC", REUSE_SEC)
    return value if value >= 0 else REUSE_SEC


<<<<<<< HEAD
def rework_gap_sec(cycles: int) -> int:
    """Extra wait before re-offering an insight that was already worked.

    An insight whose run committed was genuinely consumed; re-offering it after
    the flat reuse window (3600s) hands the same answer out again forever and
    the fleet spins on it (答完即丢).  Each completed cycle doubles the gap
    (cap ``RPM_REUSE_MAX_SEC``, default 24h) so the loop decays instead of
    becoming a treadmill.  ``RPM_REUSE_MAX_SEC=0`` restores the old flat window.
    """
    base = reuse_sec()
    cap = max(0, env_int("RPM_REUSE_MAX_SEC", REWORK_MAX_SEC))
    if cap <= 0 or cycles <= 0:
        return base
    try:
        gap = base << min(cycles - 1, 20)
    except (OverflowError, ValueError):
        gap = cap
    return min(cap, max(base, gap))


=======
>>>>>>> wha1/we1
def n_workers() -> int:
    n = env_int("DSH_ANALYZE_WORKERS", 6) + env_int("DSH_EDIT_WORKERS", 2)
    return n if n > 0 else 8


def file_age_sec(path: str) -> float | None:
    try:
        return max(0.0, time.time() - os.stat(path).st_mtime)
    except OSError:
        return None


<<<<<<< HEAD
=======
class FileLock:
    """Exclusive flock on a sidecar file (shared across processes)."""

    def __init__(self, path: str = "") -> None:
        self.path = path or lock_path()
        self.fh = None

    def __enter__(self) -> "FileLock":
        os.makedirs(os.path.dirname(self.path) or ".", exist_ok=True)
        self.fh = open(self.path, "a+")
        fcntl.flock(self.fh.fileno(), fcntl.LOCK_EX)
        return self

    def __exit__(self, *exc: Any) -> None:
        if self.fh is not None:
            try:
                fcntl.flock(self.fh.fileno(), fcntl.LOCK_UN)
            finally:
                self.fh.close()
                self.fh = None


ConsumedLock = FileLock  # backwards-compatible name


>>>>>>> wha1/we1
# ---------------------------------------------------------------------------
# insights
# ---------------------------------------------------------------------------

<<<<<<< HEAD
# Synthetic business-line answers: the prompt asks for a slogan ("给2条优先
# 动作，每条≤12字"), so the answer can never cite a file or a function and a
# worker can only reply "不成立".  They stay in the insight store (they are
# still valid game advice) but must not consume a worker run.
# An enumerator may be followed by whitespace ("1. x") or directly by the
# slogan ("1.砍非核心开支"), so only the punctuation after the digit is required.
_LANE_ENUM = re.compile(r"(?:^|\s)\d{1,2}\s*[.、)）]\s*[^\d\s]")
_TAG_LIKE = re.compile(r"^\s*\[[A-Za-z0-9_.-]{1,24}\]\s*")
_CODE_REF = re.compile(r"[`/\\]|\.(?:rs|py|sh|toml|json|md|mjs|ts|js)\b|::|\w+\(\)")


def is_synthetic_slogan(tag: str, text: str) -> bool:
    """True for the ``lane`` slogan answers (see ``_LANE_ENUM``)."""
    if env_flag("RPM_SKIP_SYNTHETIC", True) is False:
        return False
    if str(tag or "").strip().lower() != "lane":
        return False
    body = _TAG_LIKE.sub("", normalize_text(text))
    # "1. x 2. y" / "1、x 2、y": several enumerated slogans, each a few chars.
    parts = _LANE_ENUM.findall(body)
    if len(parts) < 2:
        return False
    # A real code insight names a symbol or path; a slogan never does.
    return len(body) <= 120 and not _CODE_REF.search(body)


def load_advisories(now: float) -> list[dict[str, Any]]:
    """Unique, unworked answers from the hammer's durable queue.

    The hammer writes every usable answer to ``advisories.jsonl`` (one row per
    unique ``(prompt_id, content)``).  Until this existed the consumer only read
    ``rpm-insights.json`` -- which the hammer rewrites *from scratch* every time
    it is paused, producing an empty ``top`` -- so a persisted answer reached
    taskboard.py but never a worker (答完即丢 at the last hop).
    """
    if not env_flag("RPM_CONSUMER_ADVISORIES", True):
        return []
    try:
        age = file_age_sec(ADVISORIES_PATH)
        if age is None or age > MAX_AGE_SEC:
            return []
        fh = open(ADVISORIES_PATH, encoding="utf-8", errors="replace")
    except OSError:
        return []
    items: list[dict[str, Any]] = []
    seen: set[str] = set()
    with fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            try:
                row = json.loads(line)
            except ValueError:
                continue
            if not isinstance(row, dict):
                continue
            content = row.get("content")
            if not isinstance(content, str):
                continue
            text = normalize_text(content)
            if not text or looks_secret(text):
                continue
            tag = re.sub(r"[^A-Za-z0-9_.-]", "", str(row.get("tag") or "rpm"))[:TAG_CAP]
            if is_synthetic_slogan(tag, text):
                continue
            key = insight_key(text)
            if key in seen:
                continue
            seen.add(key)
            try:
                ts = int(row.get("ts") or 0)
            except (TypeError, ValueError):
                ts = 0
            prompt = str(row.get("prompt") or "")[:200]
            items.append(
                {
                    "tag": tag or "rpm",
                    "text": text,
                    "hits": 1,
                    "ts": ts,
                    "key": key,
                    "src": "advisories",
                    "ctx": prompt,
                }
            )
    items.sort(key=lambda it: -it["ts"])
    return items


def env_flag(name: str, default: bool) -> bool:
    raw = str(os.environ.get(name, "")).strip().lower()
    if not raw:
        return default
    return raw in ("1", "true", "yes", "on")


def load_insights(now: float) -> list[dict[str, Any]]:
    try:
        age = file_age_sec(INSIGHTS_PATH)
    except OSError:
        return []
=======

def load_insights(now: float) -> list[dict[str, Any]]:
    age = file_age_sec(INSIGHTS_PATH)
>>>>>>> wha1/we1
    if age is None:
        return []
    if age > MAX_AGE_SEC:
        log(f"insights file older than {MAX_AGE_SEC}s ({age:.0f}s); ignored")
        return []
    try:
        with open(INSIGHTS_PATH, encoding="utf-8", errors="replace") as fh:
            data = json.load(fh)
    except (OSError, ValueError) as exc:
        log(f"cannot read {INSIGHTS_PATH}: {exc}")
        return []
    if not isinstance(data, dict):
        return []
    raw = data.get("top")
    if not isinstance(raw, list):
        return []
    items: list[dict[str, Any]] = []
    for entry in raw:
        if not isinstance(entry, dict):
            continue
        text = normalize_text(entry.get("text"))
        if not text or looks_secret(text):
            continue
        try:
            hits = int(entry.get("hits") or 0)
        except (TypeError, ValueError):
            hits = 0
        try:
            ts = int(entry.get("ts") or 0)
        except (TypeError, ValueError):
            ts = 0
        tag = re.sub(r"[^A-Za-z0-9_.-]", "", str(entry.get("tag") or "rpm"))[:TAG_CAP]
<<<<<<< HEAD
        if is_synthetic_slogan(tag, text):
            continue
=======
>>>>>>> wha1/we1
        items.append(
            {
                "tag": tag or "rpm",
                "text": text,
                "hits": hits,
                "ts": ts,
                "key": insight_key(text),
<<<<<<< HEAD
=======
                "board_id": board_id(text),
>>>>>>> wha1/we1
            }
        )
    items.sort(key=lambda it: (-it["hits"], -it["ts"], it["tag"]))
    return items


# ---------------------------------------------------------------------------
<<<<<<< HEAD
# consumption state (flock + atomic write)
# ---------------------------------------------------------------------------


class ConsumedLock:
    def __init__(self, path: str | None = None) -> None:
        self.path = path or lock_path()
        self.fh = None

    def __enter__(self) -> "ConsumedLock":
        os.makedirs(os.path.dirname(self.path) or ".", exist_ok=True)
        self.fh = open(self.path, "a+")
        fcntl.flock(self.fh.fileno(), fcntl.LOCK_EX)
        return self

    def __exit__(self, *exc: Any) -> None:
        if self.fh is not None:
            try:
                fcntl.flock(self.fh.fileno(), fcntl.LOCK_UN)
            finally:
                self.fh.close()
                self.fh = None
=======
# taskboard (shared with taskboard.py; same on-disk format)
# ---------------------------------------------------------------------------


def load_board() -> dict[str, Any]:
    try:
        with open(TASKBOARD_PATH, encoding="utf-8", errors="replace") as fh:
            data = json.load(fh)
        if isinstance(data, dict):
            return data
    except (OSError, ValueError):
        pass
    return {"pending": [], "done": {}}


def write_board(board: dict[str, Any]) -> None:
    directory = os.path.dirname(os.path.abspath(TASKBOARD_PATH)) or "."
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".consumed-board.", suffix=".tmp", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(board, fh, ensure_ascii=False, separators=(",", ":"))
            fh.write("\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, TASKBOARD_PATH)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def board_pending_ids(board: dict[str, Any]) -> set[str]:
    return {
        str(row.get("id"))
        for row in (board.get("pending") or [])
        if isinstance(row, dict) and row.get("id")
    }


def board_done(board: dict[str, Any]) -> dict[str, Any]:
    done = board.get("done")
    return done if isinstance(done, dict) else {}


# ---------------------------------------------------------------------------
# consumption state (flock + atomic write)
# ---------------------------------------------------------------------------
>>>>>>> wha1/we1


def load_consumed() -> dict[str, dict[str, Any]]:
    try:
        with open(CONSUMED_PATH, encoding="utf-8", errors="replace") as fh:
            data = json.load(fh)
    except (OSError, ValueError):
        return {}
    entries = data.get("entries") if isinstance(data, dict) else None
    if isinstance(entries, dict):
        return {k: v for k, v in entries.items() if isinstance(v, dict)}
    if isinstance(data, dict):  # tolerate a bare mapping
        return {k: v for k, v in data.items() if isinstance(v, dict)}
    return {}


def write_consumed(entries: dict[str, dict[str, Any]]) -> None:
    if len(entries) > CONSUMED_CAP:
        ordered = sorted(
            entries.items(), key=lambda kv: int(kv[1].get("ts_consumed") or 0)
        )
        entries = dict(ordered[-CONSUMED_CAP:])
    payload = {
        "version": 1,
        "updated": int(time.time()),
        "entries": entries,
    }
    directory = os.path.dirname(CONSUMED_PATH) or "."
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".consumed.", suffix=".tmp", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(payload, fh, ensure_ascii=False, sort_keys=True, indent=1)
            fh.write("\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, CONSUMED_PATH)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def is_available(entry: dict[str, Any] | None, now: float) -> bool:
    if not entry:
        return True
<<<<<<< HEAD
=======
    if str(entry.get("verdict") or "") == "rejected":
        return False  # disproved by a worker: never ask the same question again
>>>>>>> wha1/we1
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    return (now - consumed) >= reuse_sec()


<<<<<<< HEAD
def is_available_for(
    entry: dict[str, Any] | None,
    wid: str,  # noqa: ARG001
    now: float,
    src: str = "insights",
) -> bool:
=======
def is_available_for(entry: dict[str, Any] | None, wid: str, now: float) -> bool:  # noqa: ARG001
>>>>>>> wha1/we1
    """Available if never consumed, or the reuse window has elapsed.

    Ownership (``wid``) does not re-expose an item: an insight this worker
    already committed is only fed again after RPM_INSIGHT_REUSE_SEC, so each
    response is used once per window instead of being re-fed forever.
<<<<<<< HEAD

    ``src == "advisories"`` rows are one-shot work items: a committed answer
    (``ts_consumed > 0``) is never claimable again, whatever the reuse window
    says.  Its content never changes, so re-dispatching it after
    RPM_INSIGHT_REUSE_SEC made a worker spend a whole run re-deriving a
    conclusion CodeFlow had already committed (consumed.json showed
    ``ts_consumed`` with ``cycles: 0/1`` for the same rows).
    """
    if not entry:
        return True
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    if src == "advisories" and consumed > 0:
        return False
    # A row handed to a worker that did not commit it (no-op run, crash) is
    # held for DISPATCH_HOLD_SEC, then offered again: long enough not to burn
    # every worker on one stuck item, short enough that it is not lost.
    try:
        worked = int(entry.get("ts_worked") or 0)
    except (TypeError, ValueError):
        worked = 0
    if consumed <= 0 and worked > 0 and (now - worked) < DISPATCH_HOLD_SEC:
        return False
    try:
        cycles = int(entry.get("cycles") or 0)
    except (TypeError, ValueError):
        cycles = 0
    return (now - consumed) >= rework_gap_sec(cycles)


def is_workable(item: dict[str, Any], entry: dict[str, Any] | None, now: float) -> bool:
    """A claimable insight must be *new work*, not a known non-issue.

    ``select()`` used to re-offer every committed insight after the flat reuse
    window, so workers re-verified answers already acted on (or already proven
    "不成立") and every run ended NO-WORK: 答完即丢 的空转.  An entry is
    deliverable once, then again only after ``rework_gap_sec(cycles)``, and
    never again once ``RPM_MAX_WORK_CYCLES`` (default 1) completed cycles.
    """
    src = str(item.get("src") or "insights")
    if not is_available_for(entry, "", now, src):
        return False
    if entry:
        try:
            cycles = int(entry.get("cycles") or 0)
        except (TypeError, ValueError):
            cycles = 0
        max_cycles = max(0, env_int("RPM_MAX_WORK_CYCLES", 1))
        # An advisories row is a one-shot work item: once committed it stays
        # spent even when the cycle cap is raised, because re-offering it only
        # re-derives an answer that already exists (空转).
        if src == "advisories" and int(entry.get("ts_consumed") or 0) > 0:
            return False
        if cycles >= max_cycles:
            return False
    return True
=======
    """
    return is_available(entry, now)
>>>>>>> wha1/we1


# ---------------------------------------------------------------------------
# commands
# ---------------------------------------------------------------------------


<<<<<<< HEAD
def select(wid: str, now: float) -> list[dict[str, Any]]:
=======
def _blocked(item: dict[str, Any], consumed: dict[str, Any], done: dict[str, Any]) -> bool:
    if item["board_id"] in done:
        return True  # already settled on the taskboard
    entry = consumed.get(item["key"]) or {}
    return str(entry.get("verdict") or "") == "rejected"


def select(
    wid: str,
    now: float,
    items: list[dict[str, Any]] | None = None,
    consumed: dict[str, Any] | None = None,
    done: dict[str, Any] | None = None,
) -> list[dict[str, Any]]:
>>>>>>> wha1/we1
    n_an = env_int("DSH_ANALYZE_WORKERS", 6)
    offset = worker_offset(wid, n_an)
    if offset is None:
        log(f"cannot parse worker id {wid!r}; using offset 0")
        offset = 0
    total = n_workers()
<<<<<<< HEAD
    # Fresh, unworked hammer answers first; the shared insight store after.
    items = load_advisories(now) + load_insights(now)
    consumed = load_consumed()
    picked: list[dict[str, Any]] = []
    # Walk this worker's disjoint slice in order; fall back to the next slot
    # only when the slice is exhausted, so workers stay on different items.
    for stride in range(0, max(1, len(items))):
        start = offset + stride * total
        if start >= len(items):
            break
        item = items[start]
        entry = consumed.get(item["key"])
        if not is_workable(item, entry, now):
=======
    if items is None:
        items = load_insights(now)
    if consumed is None:
        consumed = load_consumed()
    if done is None:
        done = board_done(load_board())
    picked: list[dict[str, Any]] = []
    limit = max(1, env_int("RPM_INSIGHT_MAX", MAX_ITEMS))
    # Round-robin over the whole list starting at this worker's slot, so
    # workers stay on different items while every insight is still reachable
    # (a strict stride skipped the tail: with 2 workers and 1 item, e0 never
    # got work, which starved the edit workers).
    n = len(items)
    for step in range(n):
        item = items[(offset + step) % n]
        if _blocked(item, consumed, done):
            continue
        entry = consumed.get(item["key"])
        if not is_available_for(entry, wid, now):
>>>>>>> wha1/we1
            continue
        if any(p["key"] == item["key"] for p in picked):
            continue
        picked.append(item)
<<<<<<< HEAD
        if len(picked) >= max(1, env_int("RPM_INSIGHT_MAX", MAX_ITEMS)):
=======
        if len(picked) >= limit:
>>>>>>> wha1/we1
            break
    return picked


SECTION_HEADER = (
    "## 本次工单（CodeFlow 洞察 → 可验证落地）\n"
    "- 每条洞察先用 read/grep 核实；不成立就记一句「不成立」并跳过，不要硬改。\n"
    "- 落地必须附验证（cargo test -p <crate> / bash -n / python3 -m py_compile / node --test）。\n"
    "- 禁止触碰 secrets/credentials/.runtime/env/mingyue.secrets.json/mingyue.json；禁止 git push。"
)


<<<<<<< HEAD
def read_section_file(path: str) -> str:
    """Return a runner-supplied section, normalized; '' when absent/unusable.

    The runner already wrote ``KEYS:``/``##`` blocks, so the text is passed
    through verbatim (only secret-looking lines are dropped).
    """
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            raw = fh.read()
    except OSError:
        return ""
    if not raw.strip():
        return ""
    kept = [ln for ln in raw.splitlines() if not looks_secret(ln)]
    text = "\n".join(kept).rstrip("\n") + "\n"
    if "\n## " not in "\n" + text:
        return ""
    return text


def cmd_prompt(wid: str, out_path: str | None = None, source: str | None = None) -> int:
    if source:
        text = read_section_file(source)
    else:
        now = time.time()
        picked = select(wid, now)
        keys = [p["key"] for p in picked]
        if picked:
            mark_dispatched(wid, keys, int(now))
        lines = [f"KEYS:{','.join(keys)}"]
        if picked:
            lines.append(SECTION_HEADER)
            for i, item in enumerate(picked, 1):
                lines.append(
                    f"{i}. [{item['tag']}] (hits={item['hits']}, key={item['key'][:10]}) "
                    f"{cap_text(item['text'])}"
                )
                if item.get("src") == "advisories" and item.get("ctx"):
                    lines.append(f"   问题：{cap_text(item['ctx'], 120)}")
        elif NO_INSIGHT_LINE:
            lines.append(NO_INSIGHT_LINE)
        text = "\n".join(lines) + "\n"
=======
def _claim(wid: str, keys: list[str]) -> None:
    """Idempotent claim: record that ``wid`` is about to work on ``keys``."""
    if not keys:
        return
    now = int(time.time())
    with ConsumedLock():
        entries = load_consumed()
        for key in keys:
            entry = entries.get(key)
            if entry is None:
                entries[key] = {"ts_first_seen": now, "ts_claimed": now, "wid": wid}
            else:
                entry["ts_claimed"] = now
                entry["wid"] = wid
        write_consumed(entries)


def cmd_prompt(wid: str, out_path: str | None = None, claim: bool = False) -> int:
    now = time.time()
    picked = select(wid, now)
    keys = [p["key"] for p in picked]
    lines = [f"KEYS:{','.join(keys)}"]
    if picked:
        lines.append(SECTION_HEADER)
        for i, item in enumerate(picked, 1):
            lines.append(
                f"{i}. [{item['tag']}] (hits={item['hits']}, key={item['key'][:10]}) "
                f"{cap_text(item['text'])}"
            )
    elif NO_INSIGHT_LINE:
        lines.append(NO_INSIGHT_LINE)
    text = "\n".join(lines) + "\n"
>>>>>>> wha1/we1
    if out_path:
        # Atomic write: the worker loop reads the file right after this exits.
        tmp = f"{out_path}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.replace(tmp, out_path)
<<<<<<< HEAD
        return 0
    try:
        sys.stdout.write(text)
    except BrokenPipeError:
        return 0
    return 0


def mark_dispatched(wid: str, keys: list[str], now: int) -> None:
    """Record that ``keys`` were handed to ``wid`` (see ``is_available_for``).

    Never overwrites ``ts_consumed``: only rows that are not yet worked get a
    ``ts_worked`` stamp, so a committed insight keeps its reuse window intact.
    """
    if not keys or DISPATCH_HOLD_SEC <= 0:
        return
    with ConsumedLock():
        entries = load_consumed()
        changed = False
        for key in keys:
            entry = entries.get(key)
            if entry is None:
                entries[key] = {
                    "ts_first_seen": now,
                    "ts_worked": now,
                    "wid": wid,
                    "cycles": 0,
                }
                changed = True
            elif int(entry.get("ts_consumed") or 0) <= 0:
                entry["ts_worked"] = now
                changed = True
        # One write for the whole dispatch, under the lock: every key is
        # applied before the file is touched.
        if changed:
            write_consumed(entries)


def cmd_commit(wid: str, keys: list[str]) -> int:
    keys = [k.strip() for k in keys if k and k.strip()]
    if not keys:
        log(f"commit wid={wid}: no keys, nothing written")
        return 0
    now = int(time.time())
=======
    else:
        try:
            sys.stdout.write(text)
        except BrokenPipeError:
            return 0
    if claim:
        _claim(wid, keys)
    return 0


def _mark_done(entries: dict[str, Any], item: dict[str, Any], verdict: str, wid: str, now: int) -> None:
    entry = entries.get(item["key"])
    if entry is None:
        entry = {"ts_first_seen": now}
        entries[item["key"]] = entry
    entry["ts_consumed"] = now
    entry["wid"] = wid
    entry["verdict"] = verdict
    entry["cycles"] = int(entry.get("cycles") or 0) + 1


def _close_board(board: dict[str, Any], item: dict[str, Any], verdict: str, note: str, now: int) -> bool:
    """Move a matching pending row to done.  Returns True if anything changed."""
    done = board_done(board)
    pending = [row for row in (board.get("pending") or []) if isinstance(row, dict)]
    changed = False
    for row in list(pending):
        same = str(row.get("id")) == item["board_id"] or content_key_match(row, item)
        if not same:
            continue
        pending.remove(row)
        done[item["board_id"]] = {"ts": now, "verdict": verdict, "note": note[:200], "tag": item["tag"]}
        changed = True
    if changed:
        board["pending"] = pending
        board["done"] = done
        board["ts"] = now
    return changed


def content_key_match(row: dict[str, Any], item: dict[str, Any]) -> bool:
    """True when a pending row was queued from the same answer text.

    The board truncates titles to 200 chars, so compare the shared prefix of
    the first 40 characters (a cheap, collision-safe identity check).
    """
    title = normalize_text(row.get("title"))[:40]
    if len(title) < 20:
        return False
    return normalize_text(item["text"])[:40] == title


def cmd_commit(wid: str, keys: list[str], verdict: str = "consumed", note: str = "") -> int:
    keys = [k.strip() for k in keys if k and k.strip()]
    now = int(time.time())
    settled = 0
>>>>>>> wha1/we1
    with ConsumedLock():
        entries = load_consumed()
        n_new = n_upd = 0
        for key in keys:
            if not re.fullmatch(r"[0-9a-f]{8,64}", key):
                log(f"ignoring malformed key {key[:16]!r}")
                continue
            entry = entries.get(key)
            if entry is None:
                entries[key] = {
                    "ts_first_seen": now,
                    "ts_consumed": now,
<<<<<<< HEAD
                    "ts_worked": now,
=======
>>>>>>> wha1/we1
                    "wid": wid,
                    "cycles": 1,
                }
                n_new += 1
            else:
                entry["ts_consumed"] = now
<<<<<<< HEAD
                entry["ts_worked"] = now
                entry["wid"] = wid
                entry["cycles"] = int(entry.get("cycles") or 0) + 1
                entry.setdefault("ts_first_seen", now)
                n_upd += 1
        if not (n_new or n_upd):
            # Every key was malformed after sanitizing: leave the file alone
            # instead of rewriting it with an unchanged entry set.
            log(f"commit wid={wid}: nothing valid to commit, nothing written")
            return 0
        write_consumed(entries)
    log(f"commit wid={wid} new={n_new} updated={n_upd} total={len(entries)}")
    return 0


def cmd_add_entries(wid: str, texts_path: str, tag: str) -> int:
    """Publish CodeFlow answers a worker persisted as claimable insights."""
    try:
        with open(texts_path, encoding="utf-8", errors="replace") as fh:
            raw_lines = fh.read().splitlines()
    except OSError as exc:
        log(f"cannot read texts file: {exc}")
        return 1
    texts: list[str] = []
    for line in raw_lines:
        text = normalize_text(line)
        if len(text) < 4 or text in texts or looks_secret(text):
            continue
        texts.append(text)
    if not texts:
        log("no usable texts to add")
        return 0
    now = int(time.time())
    added = 0
    with ConsumedLock():
        try:
            with open(INSIGHTS_PATH, encoding="utf-8", errors="replace") as fh:
                data = json.load(fh)
        except (OSError, ValueError):
            data = {}
        if not isinstance(data, dict):
            data = {}
        top = data.get("top")
        top = top if isinstance(top, list) else []
        entries = load_consumed()
        existing = {
            insight_key(str(e.get("text") or ""))
            for e in top
            if isinstance(e, dict)
        }
        fresh: list[dict[str, Any]] = []
        for text in texts:
            key = insight_key(text)
            if key in entries or key in existing:
                continue
            fresh.append(
                {
                    "tag": re.sub(r"[^A-Za-z0-9_.-]", "", tag or "code")[:TAG_CAP]
                    or "code",
                    "text": text,
                    "hits": 1,
                    "ts": now,
                    "source": f"consult:{wid}",
                }
            )
            existing.add(key)
        if not fresh:
            log(f"add-entries wid={wid}: nothing new")
            return 0
        data["top"] = fresh + top
        # Keep the hammer's counters truthful: they describe ``top``, and
        # leaving them at 0 while ``top`` grows made every persisted answer
        # look like "0 unique insights" (dsh-focus.md / status.json).
        try:
            prev_unique = int(data.get("unique") or 0)
        except (TypeError, ValueError):
            prev_unique = 0
        try:
            prev_accepted = int(data.get("accepted") or 0)
        except (TypeError, ValueError):
            prev_accepted = 0
        data["unique"] = prev_unique + len(fresh)
        data["accepted"] = prev_accepted + len(fresh)
        try:
            data["ts"] = max(int(data.get("ts") or 0), now)
        except (TypeError, ValueError):
            data["ts"] = now
        directory = os.path.dirname(INSIGHTS_PATH) or "."
        os.makedirs(directory, exist_ok=True)
        fd, tmp = tempfile.mkstemp(prefix=".insights.", suffix=".tmp", dir=directory)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                json.dump(data, fh, ensure_ascii=False)
                fh.write("\n")
                fh.flush()
                os.fsync(fh.fileno())
            os.replace(tmp, INSIGHTS_PATH)
        except BaseException:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise
        added = len(fresh)
    log(f"add-entries wid={wid} added={added}")
=======
                entry["wid"] = wid
                entry["cycles"] = int(entry.get("cycles") or 0) + 1
                entry.setdefault("ts_first_seen", now)
                if verdict in ("applied", "rejected"):
                    entry["verdict"] = verdict
                n_upd += 1
        write_consumed(entries)
    # Close the taskboard rows for these insights (applied or rejected):
    # a settled insight must not come back through taskboard.py.
    if verdict in ("applied", "rejected") and keys:
        by_key = {it["key"]: it for it in load_insights(now)}
        with FileLock(board_lock_path()):
            board = load_board()
            for key in keys:
                item = by_key.get(key)
                if item is None:
                    continue
                if _close_board(board, item, verdict, note, now):
                    settled += 1
            if settled:
                write_board(board)
    log(f"commit wid={wid} verdict={verdict} new={n_new} updated={n_upd} total={len(entries)} board_closed={settled}")
    return 0


def cmd_verdict(ids: list[str], verdict: str, note: str = "") -> int:
    if verdict not in VERDICTS:
        log(f"unknown verdict {verdict!r}")
        return 2
    now = int(time.time())
    moved = 0
    with FileLock(board_lock_path()):
        board = load_board()
        pending = [row for row in (board.get("pending") or []) if isinstance(row, dict)]
        done = board_done(board)
        wanted = set(ids)
        for row in list(pending):
            if str(row.get("id")) not in wanted:
                continue
            pending.remove(row)
            done[str(row.get("id"))] = {"ts": now, "verdict": verdict, "note": note[:200], "tag": row.get("tag")}
            moved += 1
        if moved:
            board["pending"] = pending
            board["done"] = done
            board["ts"] = now
            write_board(board)
    log(f"verdict={verdict} moved={moved}/{len(wanted)}")
    return 0


def cmd_peek(wid: str | None) -> int:
    now = time.time()
    items = load_insights(now)
    consumed = load_consumed()
    board = load_board()
    done = board_done(board)
    pending_ids = board_pending_ids(board)
    def in_flight(key: str) -> bool:
        # Claimed by a run that has not committed yet: already being worked.
        entry = consumed.get(key) or {}
        return int(entry.get("ts_claimed") or 0) > int(entry.get("ts_consumed") or 0)

    if wid:
        claimable = sum(1 for it in select(wid, now, items, consumed, done) if not in_flight(it["key"]))
    else:
        claimable = sum(
            1
            for it in items
            if not _blocked(it, consumed, done) and is_available(consumed.get(it["key"]), now)
        )
    waiters = sorted(
        {
            str(v.get("wid"))
            for v in consumed.values()
            if isinstance(v, dict)
            and v.get("wid")
            and int(v.get("ts_claimed") or 0) > int(v.get("ts_consumed") or 0)
        }
    )
    pending_rows = [row for row in (board.get("pending") or []) if isinstance(row, dict)]
    pending_open = [row for row in pending_rows if str(row.get("id")) in pending_ids]
    payload = {
        "ts": int(now),
        "insights": len(items),
        "claimable": claimable,
        "pending": len(pending_open),
        "done": len(done),
        "waiters": waiters,
        "wid": wid,
    }
    print(json.dumps(payload, ensure_ascii=False))
>>>>>>> wha1/we1
    return 0


def cmd_status() -> int:
    now = time.time()
    items = load_insights(now)
<<<<<<< HEAD
    advisories = load_advisories(now)
    consumed = load_consumed()
    available = [it for it in items if is_available(consumed.get(it["key"]), now)]
    adv_available = [
        it
        for it in advisories
        if is_available_for(consumed.get(it["key"]), "", now, "advisories")
    ]
    payload = {
        "insights_path": INSIGHTS_PATH,
        "consumed_path": CONSUMED_PATH,
        "insights": len(items),
        "available": len(available),
        "advisories": len(advisories),
        "advisories_available": len(adv_available),
        "consumed": len(consumed),
        "insights_age_sec": file_age_sec(INSIGHTS_PATH),
        "n_workers": n_workers(),
        "reuse_sec": reuse_sec(),
        "advisories_one_shot": True,
=======
    consumed = load_consumed()
    done = board_done(load_board())
    available = [
        it for it in items if not _blocked(it, consumed, done) and is_available(consumed.get(it["key"]), now)
    ]
    verdicts: dict[str, int] = {}
    for entry in consumed.values():
        verdict = str(entry.get("verdict") or "consumed")
        verdicts[verdict] = verdicts.get(verdict, 0) + 1
    payload = {
        "insights_path": INSIGHTS_PATH,
        "consumed_path": CONSUMED_PATH,
        "taskboard_path": TASKBOARD_PATH,
        "insights": len(items),
        "available": len(available),
        "consumed": len(consumed),
        "verdicts": verdicts,
        "board_done": len(done),
        "insights_age_sec": file_age_sec(INSIGHTS_PATH),
        "n_workers": n_workers(),
        "reuse_sec": reuse_sec(),
>>>>>>> wha1/we1
    }
    print(json.dumps(payload, ensure_ascii=False))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description="Per-worker CodeFlow insight consumer for dsh workers"
    )
    ap.add_argument("--wid", help="worker id, e.g. a0..a5, e0..e1")
    ap.add_argument("--mark", action="store_true", help="deprecated alias of --commit")
    ap.add_argument("--commit", action="store_true", help="mark keys consumed")
    ap.add_argument("--keys", default="", help="comma separated insight keys")
    ap.add_argument("--keys-file", help="file with comma/whitespace separated keys")
    ap.add_argument("--status", action="store_true", help="print JSON status")
    ap.add_argument("--out", help="write the section to this file (atomic) instead of stdout")
<<<<<<< HEAD
    ap.add_argument(
        "--section-file",
        help="claim a runner-supplied section (e.g. .runtime/workers/consult/<wid>.md) "
        "instead of the shared insight store; written to --out/stdout like --out",
    )
    ap.add_argument(
        "--add-entries",
        action="store_true",
        help="append answers from --texts-file to the insight store as claimable rows",
    )
    ap.add_argument("--tag", default="code", help="tag for --add-entries rows")
    ap.add_argument("--texts-file", help="one answer per line for --add-entries")
=======
    ap.add_argument("--claim", action="store_true", help="record an idempotent claim for the picked keys")
    ap.add_argument("--peek", action="store_true", help="print claimable/pending JSON for orchestration")
    ap.add_argument("--json", action="store_true", help="(with --peek) JSON output")
    ap.add_argument("--verdict", choices=VERDICTS, help="verdict for --commit or --id")
    ap.add_argument("--id", action="append", default=[], help="taskboard row id (with --verdict)")
    ap.add_argument("--note", default="", help="short note stored with the verdict")
>>>>>>> wha1/we1
    args = ap.parse_args(argv)

    if args.status:
        return cmd_status()
<<<<<<< HEAD

    wid = (args.wid or "").strip()
    if args.add_entries:
        if not args.texts_file:
            ap.error("--add-entries requires --texts-file")
        return cmd_add_entries(wid or "runner", args.texts_file, args.tag)
=======
    if args.peek:
        return cmd_peek((args.wid or "").strip() or None)

    wid = (args.wid or "").strip()
>>>>>>> wha1/we1
    if args.commit or args.mark:
        if not wid:
            ap.error("--commit requires --wid")
        keys = [k for k in re.split(r"[,\s]+", args.keys or "") if k]
        if args.keys_file:
            try:
                with open(args.keys_file, encoding="utf-8", errors="replace") as fh:
                    keys += [k for k in re.split(r"[,\s]+", fh.read()) if k]
            except OSError as exc:
                log(f"cannot read keys file: {exc}")
        if not keys:
            log("nothing to commit")
            return 0
<<<<<<< HEAD
        return cmd_commit(wid, keys)

    if not wid:
        ap.error("--wid is required")
    if args.section_file:
        return cmd_prompt(wid, args.out, source=args.section_file)
    return cmd_prompt(wid, args.out)
=======
        return cmd_commit(wid, keys, args.verdict or "consumed", args.note)

    if args.id:
        if args.verdict not in ("applied", "rejected"):
            ap.error("--id requires --verdict applied|rejected")
        return cmd_verdict(args.id, args.verdict, args.note)

    if not wid:
        ap.error("--wid is required")
    return cmd_prompt(wid, args.out, claim=bool(args.claim))
>>>>>>> wha1/we1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:  # reader went away (head, timeout); not an error
        sys.exit(0)
