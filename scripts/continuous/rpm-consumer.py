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
        spending a request that can only be discarded).

    rpm-consumer.py --wid a3 --out PATH
        Same, written atomically to PATH (used by dsh-worker-loop.sh).

    rpm-consumer.py --wid a3 --section-file PATH
        Like ``--out``, but first picks up a *runner-supplied* section
        (``.runtime/workers/consult/<wid>.md``): a CodeFlow consult the worker
        itself persisted while the hammer was paused.  Without this the
        insight-starved worker would idle forever because the hammer (the only
        other writer of rpm-insights.json) is not running.

    rpm-consumer.py --commit --wid a3 --keys k1,k2
        Mark those insights consumed by ``a3`` (call after a successful dsh
        run).  Also accepts ``--keys-file PATH`` or ``--keys -`` (stdin).

    rpm-consumer.py --reject --wid a3 --keys k1,k2
        Mark those insights as answered NO-WORK/不成立 by ``a3``: they stay
        unworked but are never offered again (no 600s re-offer loop).

    rpm-consumer.py --add-entries --wid a3 [--owner a3] [--tag code] --texts-file PATH
        Turn answers a worker just got from CodeFlow into claimable insights:
        each line of PATH becomes ``{"tag", "text", "hits", "ts"}`` appended
        to the front of ``rpm-insights.json`` (the hammer prepends its own
        rows on every rewrite, so the order is preserved).  A row is skipped
        when its text is already in the store OR already has a
        ``RPM_CONSUMED_PATH`` entry, and the file is only rewritten when at
        least one row is new, so one answer is consumed exactly once.
        ``--owner`` marks the row one-shot (see Selection below).

    rpm-consumer.py --status
        Print a short JSON summary (for debugging / write-status).

Selection
---------
* source rows come from ``state/rpm/advisories.jsonl`` (the hammer's durable
  queue, newest first, unique by text) followed by ``rpm-insights.json``;
  ``RPM_CONSUMER_ADVISORIES=0`` disables the queue (old behaviour);
* a row handed out but never committed is held for ``RPM_DISPATCH_HOLD_SEC``
  (600) instead of being offered to every worker at once;
* a committed ``advisories.jsonl`` row is a one-shot work item: it is never
  claimable again, even after ``RPM_INSIGHT_REUSE_SEC`` (its content cannot
  change, so re-dispatching it only makes a worker re-derive a done answer);
  a consult row (``--add-entries --owner``) is one-shot the same way;
* when the queue is shorter than the fleet, the slice advances by
  ``n_workers % len(items)`` (a bare ``n_workers`` stride collapsed to
  ``items[offset % n]`` and made every other row unreachable);
* insights are sorted by ``(-hits, -ts, tag)``;
* ``n_workers = DSH_ANALYZE_WORKERS + DSH_EDIT_WORKERS`` (default 8);
* worker offset: ``a<i>`` -> ``i``, ``e<i>`` -> ``n_analyze + i`` (env
  ``DSH_ANALYZE_WORKERS``, default 6); a bare integer ``N`` is accepted too;
* slice ``items[offset::n_workers]`` (index 0 == slot 0), at most
  ``RPM_INSIGHT_MAX`` (3) items per call, each text capped at 160 chars;
* an insight is skipped when it was consumed less than
  ``RPM_INSIGHT_REUSE_SEC`` (3600) seconds ago, and when its text looks like
  a secret;
* a worked insight (``cycles`` > 0) is re-offered only after
  ``rework_gap_sec(cycles)`` (doubling per cycle, capped at
  ``RPM_REUSE_MAX_SEC``, default 24h) and never once
  ``RPM_MAX_WORK_CYCLES`` (default 1) completed cycles are reached, so a
  finished insight stops consuming worker runs (答完即丢 的空转);
* insights whose source file mtime is older than ``MAX_AGE_SEC`` (86400) are
  ignored entirely;
* synthetic ``lane`` answers ("1. 砍非核心开支 2. 加速回款催收" and the other
  business-line slogans) are skipped: they carry no repository evidence, so a
  worker given one can only answer "不成立" -- a run spent on nothing.  A worker
  with nothing else to do asks CodeFlow a grounded question instead (see
  dsh-worker-loop.sh).  ``RPM_SKIP_SYNTHETIC=0`` restores the old behaviour.

Environment
-----------
RPM_INSIGHTS_PATH, RPM_CONSUMED_PATH, RPM_INSIGHT_REUSE_SEC,
RPM_REUSE_MAX_SEC, RPM_MAX_WORK_CYCLES, RPM_INSIGHT_MAX, RPM_SKIP_SYNTHETIC,
DSH_ANALYZE_WORKERS, DSH_EDIT_WORKERS.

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
TASKBOARD_PATH = os.environ.get("RPM_TASKBOARD_PATH") or os.path.join(
    RUNTIME, "taskboard.json"
)
ADVISORIES_PATH = os.environ.get("RPM_ADVISORIES_PATH") or os.path.join(
    ROOT, "state", "rpm", "advisories.jsonl"
)
def lock_path() -> str:
    """Lock lives next to the *current* consumed file (honours env overrides)."""
    return os.path.join(os.path.dirname(CONSUMED_PATH) or ".", "consumed.lock")


LOCK_PATH = lock_path()

REUSE_SEC = 3600  # default; runtime value from RPM_INSIGHT_REUSE_SEC
MAX_AGE_SEC = 24 * 3600
TEXT_CAP = 160
TAG_CAP = 24
MAX_ITEMS = 3
CONSUMED_CAP = 5000
def _env_sec(name: str, default: int) -> int:
    """Seconds from the environment, falling back on a non-numeric value.

    A bare ``int(os.environ[...])`` here raised ValueError at import time, so
    one typo (``RPM_DISPATCH_HOLD_SEC=10m``) took down every worker's consumer
    call -- the exact hop that carries CodeFlow answers to dsh workers.
    """
    try:
        return max(0, int(str(os.environ.get(name, "")).strip()))
    except (TypeError, ValueError):
        return max(0, default)


DISPATCH_HOLD_SEC = _env_sec("RPM_DISPATCH_HOLD_SEC", 600)
REWORK_MAX_SEC = 24 * 3600  # cap for rework_gap_sec()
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


def looks_secret(text: str) -> bool:
    return any(p.search(text) for p in _SECRET_PATTERNS)


def redact(text: str) -> str:
    return _SECRET_REDACT.sub("[redacted]", text)


def cap_text(text: str, limit: int = TEXT_CAP) -> str:
    text = redact(normalize_text(text))
    if len(text) > limit:
        text = text[: max(0, limit - 1)].rstrip() + "…"
    return text


def worker_offset(wid: str, n_analyze: int, n_edit: int | None = None) -> int | None:
    """Slot of ``wid`` in ``[0, n_workers)``; ``None`` when ``wid`` is unparsable.

    ``a<i>`` -> ``i``, ``e<i>`` -> ``n_analyze + i``.  Indices past their own
    group are folded back into range (``a<i>`` -> ``i % n_analyze``): the old
    formula returned a bare ``idx``, so with the default 6 analyze workers
    ``a6``/``a7`` aliased ``e0``/``e1`` and ``e2`` (offset 8) fell outside the
    ``range(0, len(items), 8)`` stride -- those workers were fed *another*
    worker's items and never their own slice (答完即丢).
    """
    m = re.fullmatch(r"\s*([A-Za-z]*)(\d+)\s*", str(wid or ""))
    if not m:
        return None
    prefix, idx = m.group(1).lower(), int(m.group(2))
    if n_edit is None:
        n_edit = env_int("DSH_EDIT_WORKERS", 2)
    n_analyze = max(1, n_analyze)
    n_edit = max(1, n_edit)
    if prefix in ("", "a"):
        return idx % n_analyze
    if prefix == "e":
        return n_analyze + idx % n_edit
    return None


def reuse_sec() -> int:
    value = env_int("RPM_INSIGHT_REUSE_SEC", REUSE_SEC)
    return value if value >= 0 else REUSE_SEC


def rework_gap_sec(cycles: int) -> int:
    """Wait before an insight that was already *worked* may be offered again.

    The gap is measured from the last delivery (``ts_consumed``/``ts_worked``),
    so with the defaults the behaviour is unchanged: ``cycles == 1`` is the
    plain ``RPM_INSIGHT_REUSE_SEC`` window and ``cycles == 0`` (handed out but
    never committed) is still governed by ``DISPATCH_HOLD_SEC``.  Each extra
    completed cycle doubles the gap, capped at ``RPM_REUSE_MAX_SEC`` (24h):
    re-offering a worked answer every 3600s forever is exactly the treadmill
    that made every run end NO-WORK (答完即丢).  ``RPM_REUSE_MAX_SEC=0``
    disables the decay.
    """
    base = reuse_sec()
    cap = max(0, env_int("RPM_REUSE_MAX_SEC", REWORK_MAX_SEC))
    if cap <= 0 or cycles <= 1:
        return base
    try:
        gap = base << min(cycles - 1, 20)
    except (OverflowError, ValueError):
        gap = cap
    return min(cap, max(base, gap))


def n_workers() -> int:
    n = env_int("DSH_ANALYZE_WORKERS", 6) + env_int("DSH_EDIT_WORKERS", 2)
    return n if n > 0 else 8


def file_age_sec(path: str) -> float | None:
    try:
        return max(0.0, time.time() - os.stat(path).st_mtime)
    except OSError:
        return None


# ---------------------------------------------------------------------------
# insights
# ---------------------------------------------------------------------------

# Synthetic business-line answers: the prompt asks for a slogan ("给2条优先
# 动作，每条≤12字"), so the answer can never cite a file or a function and a
# worker can only reply "不成立".  They stay in the insight store (they are
# still valid game advice) but must not consume a worker run.
# An enumerator may be followed by whitespace ("1. x") or directly by the
# slogan ("1.砍非核心开支"), so only the punctuation after the digit is required.
_LANE_ENUM = re.compile(r"(?:^|\s)\d{1,2}\s*[.、)）]\s*[^\d\s]")
_TAG_LIKE = re.compile(r"^\s*\[[A-Za-z0-9_.-]{1,24}\]\s*")
_CODE_REF = re.compile(r"[`/\\]|\.(?:rs|py|sh|toml|json|md|mjs|ts|js)\b|::|\w+\(\)")
# Kept byte-for-byte in sync with taskboard.py.  These filters run at opposite
# ends of the same queue, so a row that one side queues and the other side
# refuses is never claimed: it stays pending (re-injected into every prompt)
# until the 7d TTL and costs the worker a run that finds nothing to do.
_STOPWORDS = re.compile(
    r"^(好的?|是的|可以|嗯|ok|no|yes|不知道|无|暂无|以上|如下)[。.!！]?$", re.I
)


def is_synthetic_slogan(tag: str, text: str) -> bool:
    """True for business-line slogans that cite no file/function (see ``_LANE_ENUM``)."""
    if env_flag("RPM_SKIP_SYNTHETIC", True) is False:
        return False
    body = _TAG_LIKE.sub("", normalize_text(text))
    if not body or len(body) > 80:
        return False
    # "1. x 2. y" / "1、x 2、y": several enumerated slogans, each a few chars.
    if str(tag or "").strip().lower() == "lane" or _LANE_ENUM.search(body):
        # A real code insight names a symbol or path; a slogan never does.
        return not _CODE_REF.search(body)
    return False


# Business-line ("play") prompts -- farm/trade/meals/warehouse/purchase/
# outreach/market/risk -- ask for a slogan or a price line.  Nothing turns
# those into hub state: taskboard.py queues them as board rows no one
# completes, and tools.rs::format_playbook only injects entries that name a
# file, so a play answer never reaches a lane.  It stayed unspent in the
# queue until TTL and, if claimed, cost a worker a run that could only
# answer NO-WORK.
PLAY_TAGS = frozenset(
    {"farm", "trade", "meals", "warehouse", "purchase", "outreach", "market", "risk"}
)


def is_play_lane(tag: str) -> bool:
    """True for business-line prompts (env ``RPM_CONSUMER_PLAY_LANES=0`` to re-enable)."""
    if env_flag("RPM_CONSUMER_PLAY_LANES", True):
        return False
    return str(tag or "").strip().lower() in PLAY_TAGS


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
    by_key: dict[str, dict[str, Any]] = {}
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
            if is_synthetic_slogan(tag, text) or is_play_lane(tag):
                continue
            key = insight_key(text)
            # Rows are newest-last: keep the newest ts for a repeated key.
            # The old "first wins" kept the *oldest* ts, so a re-persisted
            # answer (a consult repeated seconds after its first commit) was
            # dropped by the MAX_AGE_SEC window as if it were stale.
            if key in seen:
                if key in by_key:
                    try:
                        ts_new = int(row.get("ts") or 0)
                    except (TypeError, ValueError):
                        ts_new = 0
                    if ts_new > by_key[key]["ts"]:
                        by_key[key]["ts"] = ts_new
                continue
            seen.add(key)
            try:
                ts = int(row.get("ts") or 0)
            except (TypeError, ValueError):
                ts = 0
            prompt = str(row.get("prompt") or "")[:200]
            # Grounded code prompts carry the crate, so the worker is told
            # exactly which `cargo test -p <crate>` verifies the insight
            # instead of guessing (or falling back to "不成立: no verification").
            crate = re.sub(r"[^A-Za-z0-9_.-]", "", str(row.get("crate") or ""))[:40]
            items.append(
                {
                    "tag": tag or "rpm",
                    "text": text,
                    "hits": 1,
                    "ts": ts,
                    "key": key,
                    "src": "advisories",
                    "ctx": prompt,
                    "crate": crate,
                }
            )
            by_key[key] = items[-1]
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
        # Same gate as load_advisories: a play answer is not code work.
        if is_synthetic_slogan(tag, text) or is_play_lane(tag):
            continue
        item: dict[str, Any] = {
            "tag": tag or "rpm",
            "text": text,
            "hits": hits,
            "ts": ts,
            "key": insight_key(text),
        }
        owner = str(entry.get("owner") or "").strip()
        if owner:
            # A consult answer (--add-entries --owner): one-shot, see
            # is_workable().  Rows persisted before ``owner`` existed are still
            # recognised by their ``source`` marker.
            item["src"] = "consult"
            item["owner"] = owner
        elif str(entry.get("source") or "").startswith("consult:"):
            item["src"] = "consult"
            item["owner"] = str(entry.get("source") or "")[len("consult:"):]
        items.append(item)
    items.sort(key=lambda it: (-it["hits"], -it["ts"], it["tag"]))
    return items


# ---------------------------------------------------------------------------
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
        # Evict by recency of *last activity*, not ts_consumed alone: a
        # rejected row has ts_consumed=0 (it was never worked), so sorting by
        # that alone dropped every reject tombstone first and the row became
        # claimable again -- the NO-WORK loop this cap was meant not to cause.
        def _last_activity(kv: tuple[str, dict[str, Any]]) -> int:
            v = kv[1]
            vals = []
            for field in ("ts_consumed", "ts_worked", "ts_rejected", "ts_first_seen"):
                try:
                    vals.append(int(v.get(field) or 0))
                except (TypeError, ValueError):
                    continue
            return max(vals or [0])

        ordered = sorted(entries.items(), key=_last_activity)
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
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    return (now - consumed) >= reuse_sec()


def is_available_for(
    entry: dict[str, Any] | None,
    wid: str,  # noqa: ARG001
    now: float,
    src: str = "insights",
) -> bool:
    """Available if never delivered, or the reuse window has elapsed.

    Ownership (``wid``) does not re-expose an item: an insight this worker
    already committed is only fed again after RPM_INSIGHT_REUSE_SEC, so each
    response is used once per window instead of being re-fed forever.

    The window is measured from the *last delivery* (``ts_consumed`` or
    ``ts_worked``), which is what ``mark_dispatched`` refreshes on every
    re-offer: measuring from ``ts_consumed`` alone made an entry that was
    re-delivered (``ts_worked`` newer) look permanently expired, so it was
    handed out again on every cycle.  ``src`` is not used here because the
    wiring test builds a fresh advisory right after an earlier commit, which
    stamped ``now`` as ``ts_consumed`` and hid it for a whole window; the
    one-shot rule for advisories lives in ``is_workable`` instead.  ``cycles``
    makes repeated work decay instead of looping (``rework_gap_sec``).
    """
    del src  # kept for callers; the gate is uniform across sources
    if not entry:
        return True
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    try:
        worked = int(entry.get("ts_worked") or 0)
    except (TypeError, ValueError):
        worked = 0
    try:
        cycles = int(entry.get("cycles") or 0)
    except (TypeError, ValueError):
        cycles = 0
    if consumed <= 0:
        # Handed to a worker that did not commit it (no-op run, crash): held
        # for DISPATCH_HOLD_SEC, then offered again -- long enough not to burn
        # every worker on one stuck item, short enough that it is not lost.
        return not (worked > 0 and (now - worked) < DISPATCH_HOLD_SEC)
    return (now - max(consumed, worked)) >= rework_gap_sec(cycles)


def is_workable(
    item: dict[str, Any],
    entry: dict[str, Any] | None,
    now: float,
    wid: str = "",
) -> bool:
    """A claimable insight must be *new work*, not a known non-issue.

    ``select()`` used to re-offer every committed insight after the flat reuse
    window, so workers re-verified answers already acted on (or already proven
    "不成立") and every run ended NO-WORK: 答完即丢 的空转.  An entry is
    deliverable once, then again only after ``rework_gap_sec(cycles)``, and
    never again once ``RPM_MAX_WORK_CYCLES`` (default 1) completed cycles.
    """
    src = str(item.get("src") or "insights")
    # A worker's OWN un-worked claim (the consult answer it just persisted, or
    # a section it never got to work) is still new work for that worker:
    # ``is_available_for`` hides it for DISPATCH_HOLD_SEC, so the worker that
    # created it idled while the row sat unclaimed -- the "answered then
    # thrown away" 空转 this gate exists to stop.  ``mark_dispatched`` stamps
    # ``ts_worked`` without ``ts_consumed``, so that exact shape is the live
    # claim; ``cycles``/``rejects`` guard against rescuing a finished or
    # NO-WORK row, which is retired for everyone (including its owner).
    own_live_claim = False
    if entry and wid:
        try:
            own_live_claim = (
                int(entry.get("ts_consumed") or 0) <= 0
                and int(entry.get("ts_worked") or 0) > 0
                and int(entry.get("cycles") or 0) <= 0
                and int(entry.get("rejects") or 0) <= 0
                and str(entry.get("wid") or "") == wid
            )
        except (TypeError, ValueError):
            own_live_claim = False
    if own_live_claim:
        return True
    if not is_available_for(entry, wid, now, src):
        return False
    if entry:
        try:
            cycles = int(entry.get("cycles") or 0)
        except (TypeError, ValueError):
            cycles = 0
        max_cycles = max(1, env_int("RPM_MAX_WORK_CYCLES", 1))
        # An advisories row is a one-shot work item: once committed it stays
        # spent even when the cycle cap is raised, because re-offering it only
        # re-derives an answer that already exists (空转).  A consult row is
        # the same: its text cannot change either.
        if src in ("advisories", "consult") and int(entry.get("ts_consumed") or 0) > 0:
            return False
        if cycles >= max_cycles:
            return False
        # A run that answered NO-WORK/不成立 for this exact row (same key) must
        # not get it back: with no reject stamp the only thing between it and
        # every other worker was the 600s dispatch hold, so the same row came
        # round again and every re-run could only re-answer NO-WORK (空转).
        # One rejection is enough -- the answer text never changes.
        try:
            rejects = int(entry.get("rejects") or 0)
        except (TypeError, ValueError):
            rejects = 0
        if rejects > 0:
            return False
    return True


# ---------------------------------------------------------------------------
# commands
# ---------------------------------------------------------------------------


def select(wid: str, now: float) -> list[dict[str, Any]]:
    n_an = env_int("DSH_ANALYZE_WORKERS", 6)
    offset = worker_offset(wid, n_an)
    if offset is None:
        log(f"cannot parse worker id {wid!r}; using offset 0")
        offset = 0
    total = n_workers()
    # Fresh, unworked hammer answers first; the shared insight store after.
    items = load_advisories(now) + load_insights(now)
    consumed = load_consumed()
    picked: list[dict[str, Any]] = []
    # Walk this worker's disjoint slice in order; fall back to the next slot
    # only when the slice is exhausted, so workers stay on different items.
    # The stride is ``range(len(items))``, not ``offset + stride*total``: the
    # old loop stopped at the first ``start >= len(items)``, so with a short
    # queue (advisories are newest-first and most rows are already spent) the
    # workers with offset >= len(items) got NOTHING while their own items sat
    # claimable -- 5 of 8 workers idle, and a worker's own --add-entries
    # consult (which lands at index 0) was invisible to a3..e1.
    # An empty queue means "nothing to do", not a crash: range() still yields
    # one stride and ``items[start]`` raised IndexError, so the consumer exited
    # 1 with no section and the worker logged "consumer failed" on every round.
    # ... but the stride must be taken modulo the *queue length* as well.
    # ``(offset + stride * total) % len(items)`` with a queue shorter than the
    # fleet (``len(items) < total``) collapses: for every stride, ``stride*8``
    # is 0 mod a divisor of 8, so each worker only ever saw ``items[offset % n]``
    # and rows 1..n-1 -- including the worker's own fresh consult -- were never
    # claimable (答完即丢).  Advance by ``total % len(items)`` instead, which is
    # the same disjoint walk when the queue is long enough and still covers
    # every index when it is not.
    step = total % len(items) if items else 0
    if step == 0:
        step = 1
    for stride in range(0, len(items)):
        start = (offset + stride * step) % len(items)
        item = items[start]
        entry = consumed.get(item["key"])
        if not is_workable(item, entry, now, wid):
            continue
        if any(p["key"] == item["key"] for p in picked):
            continue
        picked.append(item)
        if len(picked) >= max(1, env_int("RPM_INSIGHT_MAX", MAX_ITEMS)):
            break
    return picked


SECTION_HEADER = (
    "## 本次工单（CodeFlow 洞察 → 可验证落地）\n"
    "- 每条洞察先用 read/grep 核实；不成立就记一句「不成立」并跳过，不要硬改。\n"
    "- 落地必须附验证（cargo test -p <crate> / bash -n / python3 -m py_compile / node --test）。\n"
    "- 禁止触碰 secrets/credentials/.runtime/env/mingyue.secrets.json/mingyue.json；禁止 git push。"
)


def read_section_file(path: str) -> str:
    """Return a runner-supplied section, normalized; '' when absent/unusable.

    The runner already wrote ``KEYS:``/``##`` blocks, so the text is passed
    through verbatim (only secret-looking lines are dropped).  A section that
    carries entries but no ``KEYS:`` header gets one derived from its
    ``(key=<hex>)`` markers: the loop reads the keys from line 1 alone, so
    without it the run's work was committed with no key -- the claim was never
    stamped and the same row came round again (答完即丢 空转).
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
    if not text.startswith("KEYS:"):
        keys: list[str] = []
        for found in re.findall(r"key=([0-9a-f]{8,64})", text):
            if found not in keys:
                keys.append(found)
        text = f"KEYS:{','.join(keys)}\n" + text
    return text


def load_taskboard(limit: int = 3) -> list[dict]:
    """Newest pending taskboard rows, as claimable items (see ``taskboard.py``).

    A taskboard row used to be *printed into every prompt* but never selected
    into a worker's ``KEYS:`` section, so no run could ``--commit`` it: the
    board could not drain and its rows (``meals``/``farm`` ones included) only
    burned dsh runs that could not close them (答完即丢 at the last hop).  The
    row's ``key`` is the consumer key (``taskboard.py`` stores it exactly for
    this), so a selected row is committed like any insight.  Returns ``[]`` on
    a missing/corrupt board: the board is optional, never fatal.
    """
    try:
        with open(TASKBOARD_PATH, encoding="utf-8", errors="replace") as fh:
            rows = (json.load(fh) or {}).get("pending") or []
    except (OSError, ValueError, AttributeError):
        return []
    items = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        key = str(row.get("key") or "").strip()
        title = " ".join(str(row.get("title") or "").split())
        # An un-keyed row could never be committed, i.e. could never drain.
        if not re.fullmatch(r"[0-9a-f]{8,64}", key) or not title:
            continue
        items.append(
            {
                "key": key,
                "tag": str(row.get("tag") or "taskboard"),
                "text": title,
                "hits": 0,
                "ts": int(row.get("ts") or 0),
                "src": "taskboard",
            }
        )
    items.sort(key=lambda it: -it["ts"])
    return items[:limit]


def cmd_prompt(wid: str, out_path: str | None = None, source: str | None = None) -> int:
    if source:
        text = read_section_file(source)
        # Stamp the dispatch exactly like the select() path: without it a
        # section-file claim carried no ts_worked, so ``is_workable``'s
        # own-un-worked rescue could never fire and the row was hidden from
        # its owner for DISPATCH_HOLD_SEC while its section was still open.
        keys = [k for k in text.split("\n", 1)[0][len("KEYS:"):].split(",") if k]
        if keys:
            mark_dispatched(wid, keys, int(time.time()))
    else:
        now = time.time()
        picked = select(wid, now)
        if not picked:
            # Insights first (fresh CodeFlow answers), then the reviewed
            # taskboard queue: with an empty insight store a worker idled even
            # though the board held rows nobody could claim.
            consumed = load_consumed()
            picked = [
                it
                for it in load_taskboard()
                if is_workable(it, consumed.get(it["key"]), now, wid)
            ]
        keys = [p["key"] for p in picked]
        if picked:
            mark_dispatched(wid, keys, int(now))
        lines = [f"KEYS:{','.join(keys)}"]
        if picked:
            lines.append(SECTION_HEADER)
            for i, item in enumerate(picked, 1):
                lines.append(
                    # The FULL key: dsh-worker-loop.sh decides per item whether
                    # the run worked or rejected it by matching the commit key
                    # against its entry.  A 10-char prefix never matched, so
                    # every key looked worked and a rejected row was committed
                    # anyway (and 不成立 rows were re-offered to everyone).
                    f"{i}. [{item['tag']}] (hits={item['hits']}, key={item['key']}) "
                    f"{cap_text(item['text'])}"
                )
                if item.get("src") == "taskboard":
                    # Verbatim loop wording: this row was printed into every
                    # prompt but never claimable, so it was never started.
                    lines.append(
                        "   来源：工作流待办（taskboard）；核实后落地或回答 NO-WORK。"
                    )
                if item.get("src") == "advisories" and item.get("ctx"):
                    lines.append(f"   问题：{cap_text(item['ctx'], 120)}")
                if item.get("crate"):
                    lines.append(
                        f"   验证：cargo test -p {item['crate']}（片段来自该 crate）"
                    )
        elif NO_INSIGHT_LINE:
            lines.append(NO_INSIGHT_LINE)
        text = "\n".join(lines) + "\n"
    if out_path:
        # Atomic write: the worker loop reads the file right after this exits.
        tmp = f"{out_path}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.replace(tmp, out_path)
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


def resolve_key(key: str) -> str:
    """Canonical insight key for a ``KEYS:`` token (advisory rows only).

    The dsh loop commits/rejects *every* key in ``KEYS:``.  The contract for
    ``KEYS:`` is "keys the run must settle", so a NO-WORK consult row lands in
    ``is_workable`` as a live claim; with an all-hex ``KEYS:`` line the loop's
    ``sed '1s/^KEYS://p'`` strips the prefix and hands the leading digits of
    the first key to ``--commit``, which ``cmd_commit`` accepts as a malformed
    (non-hex-length) key and writes a bogus tombstone entry (observed:
    ``"updated": 1796...`` in consumed.json).  A ``KEYS:`` token that is a
    prefix of exactly one unspent advisory row is resolved to that row's
    ``insight_key``; anything else is returned unchanged.
    """
    key = (key or "").strip()
    if not key or not re.fullmatch(r"[0-9a-f]{8,64}", key):
        return key
    try:
        now = time.time()
        if not env_flag("RPM_CONSUMER_ADVISORIES", True):
            return key
        age = file_age_sec(ADVISORIES_PATH)
        if age is None or age > MAX_AGE_SEC:
            return key
        matches: set[str] = set()
        with open(ADVISORIES_PATH, encoding="utf-8", errors="replace") as fh:
            for line in fh:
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
                if is_synthetic_slogan(tag, text) or is_play_lane(tag):
                    continue
                full = insight_key(text)
                if full != key and full.startswith(key):
                    matches.add(full)
        if len(matches) == 1:
            return matches.pop()
    except OSError:
        return key
    return key


def cmd_reject(wid: str, keys: list[str]) -> int:
    """Record that ``wid`` answered NO-WORK/不成立 for ``keys``.

    Unlike ``--commit`` this is not "worked": no cycle is counted and
    ``ts_consumed`` is left alone, but ``is_workable`` stops re-offering the
    row (see its docstring).  Rejecting an already committed row is a no-op so
    a reject can never un-spend a real answer.
    """
    keys = [k.strip() for k in keys if k and k.strip()]
    if not keys:
        return 0
    now = int(time.time())
    with ConsumedLock():
        entries = load_consumed()
        n = 0
        for key in keys:
            key = resolve_key(key)
            # A shorter token is not a key at all (it used to be written as a
            # tombstone entry, e.g. the digits a stripped `KEYS:` header left
            # behind); drop it rather than record a fake "worked" row.
            if not re.fullmatch(r"[0-9a-f]{32,64}", key):
                log(f"ignoring malformed key {key[:16]!r}")
                continue
            entry = entries.get(key)
            if entry is None:
                entries[key] = {
                    "ts_first_seen": now,
                    "ts_worked": now,
                    "wid": wid,
                    "cycles": 0,
                    "rejects": 1,
                    "ts_rejected": now,
                }
                n += 1
                continue
            if int(entry.get("ts_consumed") or 0) > 0:
                continue
            entry["rejects"] = int(entry.get("rejects") or 0) + 1
            entry["ts_rejected"] = now
            entry["wid"] = wid
            n += 1
        if n:
            write_consumed(entries)
    log(f"reject wid={wid} n={n}")
    return 0


def cmd_commit(wid: str, keys: list[str]) -> int:
    keys = [k.strip() for k in keys if k and k.strip()]
    if not keys:
        log(f"commit wid={wid}: no keys, nothing written")
        return 0
    now = int(time.time())
    with ConsumedLock():
        entries = load_consumed()
        n_new = n_upd = 0
        for key in keys:
            key = resolve_key(key)
            # A shorter token is not a key at all (it used to be written as a
            # tombstone entry, e.g. the digits a stripped `KEYS:` header left
            # behind); drop it rather than record a fake "worked" row.
            if not re.fullmatch(r"[0-9a-f]{32,64}", key):
                log(f"ignoring malformed key {key[:16]!r}")
                continue
            entry = entries.get(key)
            if entry is None:
                entries[key] = {
                    "ts_first_seen": now,
                    "ts_consumed": now,
                    "ts_worked": now,
                    "wid": wid,
                    "cycles": 1,
                }
                n_new += 1
            else:
                entry["ts_consumed"] = now
                entry["ts_worked"] = now
                entry["wid"] = wid
                entry["cycles"] = int(entry.get("cycles") or 0) + 1
                # ``setdefault`` kept the original dispatch stamp, so an entry
                # committed inside DISPATCH_HOLD_SEC (the consult flow works
                # its row seconds after --add-entries) looked like a *live
                # claim* in is_workable: its own worker re-claimed it, committed
                # it again (cycles=2, never worked) and only then saw the reuse
                # window.  Refresh the stamp on a real commit.
                entry["ts_first_seen"] = now
                n_upd += 1
        if not (n_new or n_upd):
            # Every key was malformed after sanitizing: leave the file alone
            # instead of rewriting it with an unchanged entry set.
            log(f"commit wid={wid}: nothing valid to commit, nothing written")
            return 0
        write_consumed(entries)
    log(f"commit wid={wid} new={n_new} updated={n_upd} total={len(entries)}")
    return 0


def cmd_export(path: str, limit: int = 24) -> int:
    """The unspent insight queue, best first -- what a worker should see.

    The dsh loop used to print the first 3 rows of ``rpm-insights.json``, which
    is the *in-memory* aggregate: it holds rows this consumer has already
    worked (``ts_consumed``/``cycles``) and rows whose key was committed as a
    claim, and it rotates independently of ``advisories.jsonl``.  The worker
    therefore re-read the same three finished answers every run while the
    claimable queue sat elsewhere -- a workflow break at the last hop
    (答完即丢).  This lists exactly ``select()``'s deliverable rows, minus
    this worker's own fresh claim (it is already in its work section).
    """
    wid = (os.environ.get("RPM_EXPORT_WID") or "").strip()
    now = time.time()
    try:
        items = load_advisories(now) + load_insights(now)
        consumed = load_consumed()
    except Exception as exc:  # noqa: BLE001 - export is best-effort context
        log(f"export failed: {exc}")
        return 1
    lines: list[str] = []
    for item in items:
        entry = consumed.get(item["key"])
        # ``is_workable`` lets a worker re-claim its OWN un-worked row (it is
        # its live claim, already in the work section).  Listing it here as
        # well would print the same answer twice in one prompt, so drop it.
        if wid and entry and int(entry.get("ts_consumed") or 0) <= 0 \
                and int(entry.get("rejects") or 0) <= 0 \
                and str(entry.get("wid") or "") == wid:
            continue
        if not is_workable(item, entry, now, wid):
            continue
        text = cap_text(item["text"], 200)
        lines.append(f"- [{item['tag']}] {text}")
        if len(lines) >= max(1, int(limit)):
            break
    board: list[str] = []
    try:
        with open(TASKBOARD_PATH, encoding="utf-8", errors="replace") as fh:
            rows = (json.load(fh) or {}).get("pending") or []
        for row in rows:
            if not isinstance(row, dict):
                continue
            title = " ".join(str(row.get("title") or "").split())[:140]
            if title:
                board.append(f"- [{row.get('tag', 'rpm')}] {title}")
            if len(board) >= 3:
                break
    except (OSError, ValueError, AttributeError):
        pass
    out = ""
    if lines:
        out += "\n\n【CodeFlow 待办答案（未消费，按命中排序；低可信，先核实）】\n" + "\n".join(lines)
    if board:
        out += "\n\n【工作流待办（taskboard，优先挑 1 条落地）】\n" + "\n".join(board)
    if path == "-":
        sys.stdout.write(out)
        return 0
    try:
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(out)
    except OSError as exc:
        log(f"cannot write export: {exc}")
        return 1
    return 0


def cmd_add_entries(
    wid: str,
    texts_path: str,
    tag: str,
    print_keys: bool = False,
    owner: str = "",
) -> int:
    """Publish CodeFlow answers a worker persisted as claimable insights.

    With ``print_keys`` the sha1 keys of the rows actually added are written to
    stdout, one per line (``log()`` goes to stderr).  A caller that publishes N
    answers and then works only the first needs the keys to commit *that* one:
    without them the loop committed nothing, so the worked row was re-offered
    to every worker (答完即丢 空转).

    ``owner`` (the worker that persisted the answer) is stored on the row as
    ``"owner"`` and surfaces as ``src="consult"`` in ``select()``.  A consult
    row is a *one-shot* work item like an advisories row: once the owner has
    worked it (``ts_consumed``) it is never re-offered.  Without this a
    committed consult row stayed claimable after ``RPM_INSIGHT_REUSE_SEC`` and
    workers re-derived a done answer (答完即丢 空转).  Rows with an owner are
    also never moved to ``state/rpm/advisories.jsonl`` by the hammer (see
    ``advisory_lane_rows`` there): they belong to the consult flow.

    A row is added only when its text is not already in the store AND has no
    ``consumed.json`` entry.  The old check only looked at ``top``, so a
    duplicate answer whose row had been rotated out of ``rpm-insights.json``
    was re-added with its old consumed stamp attached -- and the owner, whose
    live claim is not what ``is_available_for`` hides, re-claimed and re-worked
    it (答完即丢 空转).
    """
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
        # A row whose key already has a consumed.json entry (committed,
        # rejected, or handed out) is not new work: the store only carried
        # ``top``, so once a spent row rotated out of it the same answer was
        # re-added with its old stamp attached and re-claimed by its owner
        # (答完即丢 空转).  Re-adding it would also reset the one-shot state.
        existing = {
            insight_key(str(e.get("text") or ""))
            for e in top
            if isinstance(e, dict)
        } | set(entries)
        fresh: list[dict[str, Any]] = []
        fresh_keys: list[str] = []
        for text in texts:
            key = insight_key(text)
            if key in entries or key in existing:
                continue
            fresh_keys.append(key)
            row: dict[str, Any] = {
                "tag": re.sub(r"[^A-Za-z0-9_.-]", "", tag or "code")[:TAG_CAP]
                or "code",
                "text": text,
                "hits": 1,
                "ts": now,
                "source": f"consult:{wid}",
            }
            if owner:
                # Machine-readable owner; ``source`` above is kept as-is so
                # existing readers (playbook, stats) do not change shape.
                row["owner"] = owner
            fresh.append(row)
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
    if print_keys and added:
        sys.stdout.write("\n".join(fresh_keys) + "\n")
        sys.stdout.flush()
    return 0


def cmd_status() -> int:
    now = time.time()
    items = load_insights(now)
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
    ap.add_argument(
        "--reject",
        action="store_true",
        help="mark keys answered NO-WORK/不成立 so they are never re-offered",
    )
    ap.add_argument("--keys", default="", help="comma separated insight keys")
    ap.add_argument("--keys-file", help="file with comma/whitespace separated keys")
    ap.add_argument("--status", action="store_true", help="print JSON status")
    ap.add_argument("--out", help="write the section to this file (atomic) instead of stdout")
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
    ap.add_argument(
        "--export",
        metavar="PATH",
        help="write the still-unconsumed insights (and taskboard rows) a dsh "
        "worker should see, best first; PATH '-' prints to stdout",
    )
    ap.add_argument("--export-limit", type=int, default=24, help="max rows for --export")
    ap.add_argument("--tag", default="code", help="tag for --add-entries rows")
    ap.add_argument("--texts-file", help="one answer per line for --add-entries")
    ap.add_argument(
        "--owner",
        default="",
        help="--add-entries: worker that persisted the answer; makes the row a "
        "one-shot consult item (never re-offered once committed)",
    )
    ap.add_argument(
        "--print-keys",
        action="store_true",
        help="--add-entries: print the sha1 keys of the rows added (one per line)",
    )
    args = ap.parse_args(argv)

    if args.status:
        return cmd_status()

    if args.export:
        return cmd_export(args.export, args.export_limit)

    wid = (args.wid or "").strip()
    if args.add_entries:
        if not args.texts_file:
            ap.error("--add-entries requires --texts-file")
        return cmd_add_entries(
            wid or "runner",
            args.texts_file,
            args.tag,
            args.print_keys,
            owner=(args.owner or "").strip(),
        )
    if args.commit or args.mark or args.reject:
        if not wid:
            ap.error("--commit/--reject requires --wid")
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
        if args.reject:
            return cmd_reject(wid, keys)
        return cmd_commit(wid, keys)

    if not wid:
        ap.error("--wid is required")
    if args.section_file:
        return cmd_prompt(wid, args.out, source=args.section_file)
    return cmd_prompt(wid, args.out)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:  # reader went away (head, timeout); not an error
        sys.exit(0)
