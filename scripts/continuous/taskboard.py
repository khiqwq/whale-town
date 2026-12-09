#!/usr/bin/env python3
"""Turn consumed CodeFlow answers into a reviewed, bounded work queue.

Reads state/rpm/advisories.jsonl (the hammer's durable work queue) and
state/rpm/responses.jsonl (full response log, used as a fallback), classifies
each unique answer as a concrete task candidate and maintains
.runtime/taskboard.json:

    {"ts":..., "pending":[{"id","key","tag","title","status","ts"}...], "done":{id:ts}}

* items consumed by a worker (``rpm-consumer.py --commit``, i.e. present in
  .runtime/rpm/consumed.json with a ``ts_consumed``) are moved from ``pending``
  to ``done``, so the queue is worked off instead of living until the TTL;
* dedupe by content key (same answer never queued twice);
* drop synthetic slogans (tag ``lane`` / "1. x 2. y" enumerations without a
  file/function reference) — a worker can only answer "不成立", so queueing
  them is 空转; ``RPM_SKIP_SYNTHETIC=0`` restores the old behaviour;
* bounded (RPM_TASKBOARD_MAX, default 24) and TTL (RPM_TASKBOARD_TTL_SEC, 7d);
* dsh-worker-loop.sh injects the newest pending titles into every task, so the
  queue is actually worked off instead of being an artifact nobody reads.

Usage: taskboard.py --once [--json]   (no network, safe to run anytime)
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import sys
import tempfile
import time

ROOT = os.environ.get("WHALE_ROOT", "/workspace/whale-town")
RUNTIME = os.path.join(ROOT, ".runtime")
RESPONSES = os.environ.get(
    "RPM_RESPONSES_PATH", os.path.join(ROOT, "state", "rpm", "responses.jsonl")
)
ADVISORIES = os.environ.get(
    "RPM_ADVISORIES_PATH", os.path.join(ROOT, "state", "rpm", "advisories.jsonl")
)
BOARD = os.environ.get("RPM_TASKBOARD_PATH", os.path.join(RUNTIME, "taskboard.json"))
CONSUMED = os.environ.get(
    "RPM_CONSUMED_PATH", os.path.join(RUNTIME, "rpm", "consumed.json")
)


def _env_int(name: str, default: int, low: int, high: int) -> int:
    """Parse an int env var, clamping to [low, high]; junk -> ``default``.

    An unparsable value used to raise ValueError at import time, which killed
    every ``taskboard.py --once`` run from supervisor.sh (``|| true`` hid it),
    so the queue silently stopped draining.
    """
    try:
        value = int(os.environ.get(name, str(default)))
    except (TypeError, ValueError):
        # _warn() is defined further down; this runs at import time.
        print(
            f"taskboard: WARN {name}={os.environ.get(name)!r} is not an int; "
            f"using {default}",
            file=sys.stderr,
        )
        value = default
    return max(low, min(high, value))


# Bounds keep the old ``max()`` floors; the ceilings stop a junk-but-parseable
# env (e.g. RPM_TASKBOARD_MAX=999999999) from turning the board into prompt bloat.
MAX_ITEMS = _env_int("RPM_TASKBOARD_MAX", 24, 1, 200)
TTL_SEC = _env_int("RPM_TASKBOARD_TTL_SEC", 7 * 86400, 60, 365 * 86400)
MIN_LEN = _env_int("RPM_TASKBOARD_MIN_LEN", 6, 4, 200)


# Pending titles are re-injected into every dsh prompt; keep them short enough
# that MAX_ITEMS of them cannot dominate the task text.  Capped at 200 so a
# large RPM_TASKBOARD_TITLE_MAX cannot reintroduce the prompt bloat.
TITLE_MAX = _env_int("RPM_TASKBOARD_TITLE_MAX", 200, 40, 200)

# Answers that only restate the question or contain no actionable verb are not
# tasks; they stay in responses.jsonl/insights but never reach the queue.
# Kept byte-for-byte in sync with rpm-consumer.py so both ends of the queue
# drop the same rows (see is_synthetic_slogan below).
_STOPWORDS = re.compile(
    r"^(好的?|是的|可以|嗯|ok|no|yes|不知道|无|暂无|以上|如下)[。.!！]?$", re.I
)


SKIP_SYNTHETIC = str(os.environ.get("RPM_SKIP_SYNTHETIC", "1")).strip().lower() not in (
    "0",
    "false",
    "no",
    "off",
)
# Kept byte-for-byte in sync with rpm-consumer.py (same env flag, same regexes).
_LANE_ENUM = re.compile(r"(?:^|\s)\d{1,2}\s*[.、)）]\s*[^\d\s]")
_TAG_LIKE = re.compile(r"^\s*\[[A-Za-z0-9_.-]{1,24}\]\s*")
_CODE_REF = re.compile(r"[`/\\]|\.(?:rs|py|sh|toml|json|md|mjs|ts|js)\b|::|\w+\(\)")


def is_synthetic_slogan(tag: str, text: str) -> bool:
    """True for business-line slogans that cite no file/function (rpm-consumer.py)."""
    if not SKIP_SYNTHETIC:
        return False
    body = _TAG_LIKE.sub("", str(text or "")).strip()
    if not body or len(body) > 80:
        return False
    if tag == "lane" or _LANE_ENUM.search(body):
        return not _CODE_REF.search(body)
    return False


# Business-line ("play") prompts (farm/trade/meals/warehouse/purchase/
# outreach/market/risk) ask for a slogan or a price line.  No consumer turns
# those into hub state (rpm-consumer.py skips them, tools.rs::format_playbook
# only injects entries that name a file), so queueing them here only put a row
# on the board that can never be completed.  Kept in sync with rpm-consumer.py.
PLAY_TAGS = frozenset(
    {"farm", "trade", "meals", "warehouse", "purchase", "outreach", "market", "risk"}
)


def is_play_lane(tag: str) -> bool:
    """True for business-line prompts (env ``RPM_CONSUMER_PLAY_LANES=0`` re-enables)."""
    # Default ON: skip.  Only an explicit "0/false/no/off" turns the skip off,
    # mirroring ``env_flag(name, True)`` in rpm-consumer.py.
    raw = str(os.environ.get("RPM_CONSUMER_PLAY_LANES", "1")).strip().lower()
    if raw in ("0", "false", "no", "off"):
        return False
    return str(tag or "").strip().lower() in PLAY_TAGS


def content_key(text: str) -> str:
    # ``str(text or "")`` like insight_key(): _iter_jsonl already drops non-str
    # content, but content_key is a public helper and a bare ``None`` used to
    # raise TypeError (not AttributeError) and abort the whole --once run.
    return hashlib.sha256(
        re.sub(r"\s+", "", str(text or "")).encode("utf-8")
    ).hexdigest()[:16]


def insight_key(text: str) -> str:
    """Byte-for-byte ``rpm-consumer.py``'s insight_key (sha1 of the text).

    advisories.jsonl rows carry no ``key`` field, so the row used to fall back
    to the 16-hex ``content_key`` while ``--commit`` stores the 40-hex sha1 in
    consumed.json: the committed row never matched and stayed pending until
    the 7d TTL, re-injected into every prompt (答完即丢).
    """
    return hashlib.sha1(re.sub(r"\s+", " ", str(text or "")).strip().encode(
        "utf-8", "replace")).hexdigest()


def _warn(msg: str) -> None:
    print(f"taskboard: WARN {msg}", file=sys.stderr)


def _is_board_row(row: object) -> bool:
    return isinstance(row, dict) and isinstance(row.get("id"), str)


def read_board() -> tuple[dict, bool]:
    """Load the board.  Returns (board, ok): ``ok`` is False when BOARD exists
    but cannot be read/parsed, so main() can refuse to overwrite real data with
    the empty board it was forced to return.  ``ok`` is also False when the
    object is readable but its ``pending``/``done`` have the wrong shape: main()
    writes back a rebuilt board, so a string ``pending`` would be silently
    replaced by "no pending items" and every queue row lost."""
    try:
        with open(BOARD, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return {"pending": [], "done": {}}, True
    except ValueError as exc:  # includes json.JSONDecodeError
        _warn(f"board {BOARD} is corrupt ({exc}); not overwriting it")
        return {"pending": [], "done": {}}, False
    except OSError as exc:
        _warn(f"board {BOARD} unreadable ({exc}); not overwriting it")
        return {"pending": [], "done": {}}, False
    if not isinstance(data, dict):
        _warn(f"board {BOARD} is not a JSON object; not overwriting it")
        return {"pending": [], "done": {}}, False
    # Only the two keys main() reads are required; anything else is preserved.
    # Rows lacking a string ``id`` are dropped by main()'s isinstance() filter,
    # so they cannot be completed and would be re-queued with a fresh ts.
    pending = data.get("pending", [])
    done = data.get("done", {})
    if not isinstance(pending, list) or not isinstance(done, dict):
        _warn(
            f"board {BOARD} has wrong shape "
            f"(pending={type(pending).__name__}, done={type(done).__name__}); "
            "not overwriting it"
        )
        return {"pending": [], "done": {}}, False
    bad = [row for row in pending if not _is_board_row(row)]
    if bad:
        _warn(f"board {BOARD}: dropping {len(bad)} pending row(s) without a string id")
    data["pending"] = [row for row in pending if _is_board_row(row)]
    return data, True


def write_board(board: dict) -> None:
    directory = os.path.dirname(os.path.abspath(BOARD))
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".tmp-taskboard-", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(board, handle, ensure_ascii=False, separators=(",", ":"))
            handle.write("\n")
        os.chmod(tmp, 0o644)
        os.replace(tmp, BOARD)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def load_consumed_keys() -> set[str]:
    """Keys a worker actually committed (``rpm-consumer.py --commit``).

    Accepts ``{"entries": {...}}`` (what rpm-consumer.py writes) or a bare
    mapping.  Entries with a truthy ``ts_consumed`` or ``rejects`` count (a
    rejected row is terminal, never claimable again); only ``ts_consumed``
    would leave rejected rows pending until the TTL.  The consumer
    also writes ``ts_worked`` for insights merely *dispatched* to a worker
    (``mark_dispatched``), which are not completed.  A missing or corrupt file
    means "nothing consumed yet", never an error.
    """
    try:
        with open(CONSUMED, encoding="utf-8", errors="replace") as handle:
            data = json.load(handle)
    except (OSError, ValueError):
        return set()
    if not isinstance(data, dict):
        return set()
    entries = data.get("entries")
    if not isinstance(entries, dict):
        entries = data  # tolerate a bare mapping
    keys = set()
    for key, entry in entries.items():
        if not isinstance(key, str) or not isinstance(entry, dict):
            continue
        try:
            consumed = int(entry.get("ts_consumed") or 0)
        except (TypeError, ValueError):
            consumed = 0
        if consumed > 0:
            keys.add(key)
            continue
        # A NO-WORK/不成立 verdict (rpm-consumer.py --reject) is terminal too:
        # leaving it out of ``done`` kept the row pending until the 7d TTL, and
        # every later worker re-claimed an answer already proven wrong.
        try:
            rejects = int(entry.get("rejects") or 0)
        except (TypeError, ValueError):
            rejects = 0
        if rejects > 0:
            keys.add(key)
    return keys


def _iter_jsonl(path: str):
    """Yield dict rows with string content; a missing file is not an error."""
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line:
                    continue
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if isinstance(row, dict) and isinstance(row.get("content"), str):
                    yield row
    except FileNotFoundError:
        return
    except OSError as exc:
        # A missing file is normal; an unreadable one means answers are being
        # silently dropped, which main() would report as "+0 consumed".
        _warn(f"cannot read {path} ({exc}); answers in it are ignored")
        return


def iter_responses(sources: dict | None = None):
    """Yield answers from the advisories queue, then the response log.

    advisories.jsonl is the hammer's intended work queue (one row per unique
    usable answer, written live).  responses.jsonl is the full log and is only
    a fallback for rows written before the queue existed or after a rotation.
    Both are deduped by content key in main(), so overlap is harmless.

    When ``sources`` is given, it is filled with ``{path: rows_read}`` so main()
    can distinguish "no answers yet" from "answers are being read but dropped".
    """
    seen_files = set()
    for path in (ADVISORIES, RESPONSES):
        key = os.path.abspath(path)
        if key in seen_files:
            continue
        seen_files.add(key)
        n = 0
        for row in _iter_jsonl(path):
            n += 1
            yield row
        if sources is not None:
            sources[path] = n


def main(argv: list[str]) -> int:
    once = "--once" in argv or len(argv) <= 1
    if not once:
        print("usage: taskboard.py --once", file=sys.stderr)
        return 2
    now = int(time.time())
    board, board_ok = read_board()
    if not board_ok:
        # A transient read error must not be "repaired" into an empty board:
        # pending items would be dropped and re-queued with a fresh ts.
        print("taskboard: board unreadable, skipping this run", file=sys.stderr)
        return 1
    pending = [row for row in board.get("pending", []) if isinstance(row, dict)]
    done = board.get("done") if isinstance(board.get("done"), dict) else {}
    known = {row.get("id") for row in pending} | set(done)
    added = skipped_synthetic = 0
    sources: dict = {}
    for row in iter_responses(sources):
        text = " ".join(row["content"].split()).strip()
        if len(text) < MIN_LEN or _STOPWORDS.match(text):
            continue
        # Slogan answers ("1. 砍非核心开支 2. 加速回款催收") carry no evidence a
        # worker could verify, so they can only be answered "不成立": queueing
        # them is the same 空转 the consumer already refuses.  Same filter.
        if SKIP_SYNTHETIC and (
            is_synthetic_slogan(str(row.get("tag") or ""), text)
            or is_play_lane(str(row.get("tag") or ""))
        ):
            skipped_synthetic += 1
            continue
        item_id = content_key(text)
        if item_id in known:
            continue
        # Derive the consumer key from the FULL text, before the TITLE_MAX
        # truncation below: rpm-consumer.py hashes the complete row text, so a
        # key taken from the truncated title never matched its ``--commit`` and
        # the row stayed pending until the TTL (答完即丢).
        row_key = str(row.get("key") or insight_key(text))
        # Titles are capped at TITLE_MAX, not 200: 24 long consults in one file
        # bloat every dsh prompt.  TITLE_MAX == 200 is byte-for-byte the old
        # behaviour; a smaller value truncates on a word boundary.
        if len(text) > TITLE_MAX:
            cut = text[:TITLE_MAX]
            space = cut.rfind(" ")
            if space >= TITLE_MAX // 2:
                cut = cut[:space]
            text = cut.rstrip(" ,;:.") + "…"
        pending.append(
            {
                "id": item_id,
                # The insight key, not the id: rpm-consumer.py --commit matches
                # `KEYS:` against this value, so a content-hash id never marked
                # the insight consumed and it stayed pending until the 7d TTL.
                # advisories rows have no "key", so derive the consumer's sha1.
                "key": row_key,
                "tag": str(row.get("tag") or row.get("prompt_id") or "rpm")[:24],
                "title": text,
                "status": "pending",
                "ts": int(row.get("ts") or now),
            }
        )
        known.add(item_id)
        added += 1
    # Evict stale synthetic rows: the filter above only applies to *new*
    # answers, so a slogan queued before RPM_SKIP_SYNTHETIC existed
    # ("[lane] 紧急补货下单") stayed pending forever and dsh-worker-loop.sh
    # re-injected it into every prompt -- the 空转 this queue exists to stop.
    if SKIP_SYNTHETIC:
        kept = []
        for row in pending:
            if is_synthetic_slogan(str(row.get("tag") or ""), str(row.get("title") or "")):
                skipped_synthetic += 1
            else:
                kept.append(row)
        pending = kept
    # TTL + bound: keep the newest.  Age is clamped at 0 so a row stamped in
    # the future (clock skew / a hammer running ahead) is never evicted.
    before_ttl = len(pending)
    pending = [
        row for row in pending if max(0, now - int(row.get("ts") or now)) <= TTL_SEC
    ]
    expired = before_ttl - len(pending)
    pending.sort(key=lambda row: -int(row.get("ts") or 0))
    overflow = max(0, len(pending) - MAX_ITEMS)
    pending = pending[:MAX_ITEMS]
    # Work the queue off: a row whose answer a worker committed
    # (rpm-consumer.py --commit -> consumed.json ``ts_consumed``) is done, not
    # pending, so it stops being re-injected into every dsh prompt.  Only
    # ``ts_consumed`` counts -- ``ts_worked`` means "handed out", not "finished".
    # Rows already in ``done`` are left untouched.
    consumed = load_consumed_keys()
    completed = 0
    if consumed:
        still_pending = []
        for row in pending:
            item_id = row.get("id")
            # rpm-consumer.py keys consumed.json by insight_key(text), which it
            # also writes into ``row["key"]``; ``id`` is a content hash of its
            # own, so comparing ``id`` alone never completed a row (it stayed
            # pending until the TTL).  Accept either.
            if item_id in consumed or str(row.get("key") or "") in consumed:
                # max() keeps a ts from a future-dated row instead of moving
                # completion backwards in time.
                # Also mark the consumer's sha1 key: ``id`` is this module's
                # 16-hex content hash, so recording only ``id`` left the row's
                # real key out of ``done`` and any re-scan re-queued it
                # (答完即丢: the same advisory re-injected into every prompt).
                stamp = max(int(row.get("ts") or 0), now)
                done[item_id] = stamp
                if str(row.get("key") or ""):
                    done[str(row["key"])] = stamp
                completed += 1
            else:
                still_pending.append(row)
        pending = still_pending
    # ``known`` (pending ids | done) was captured above, so a completed id is
    # now in ``done`` and the scan below can never re-queue it.
    board = {"ts": now, "pending": pending, "done": done}
    write_board(board)
    # A zero queue is only healthy when a source file exists *and* holds rows:
    # a zero-byte responses.jsonl (or an empty state/rpm/ after the hammer was
    # paused, or a fresh checkout) would otherwise look like "all caught up"
    # while nothing is ever consumed.  "source exists" alone warned on every
    # 20s supervisor run once responses.jsonl was rotated to empty.
    sources_present = any(count > 0 for count in sources.values())
    if not sources_present:
        print(
            "taskboard: WARN no RPM sources found "
            f"({ADVISORIES} / {RESPONSES}); queue is empty because no answers were "
            "ever persisted, not because they were consumed",
            file=sys.stderr,
        )
    if "--json" in argv:
        print(
            json.dumps(
                {
                    "added": added,
                    "skipped_synthetic": skipped_synthetic,
                    "expired": expired,
                    "overflow": overflow,
                    "completed": completed,
                    "pending": len(pending),
                    "sources": sources,
                    "sources_present": sources_present,
                },
                ensure_ascii=False,
            )
        )
    else:
        print(
            f"taskboard: +{added} pending={len(pending)} sources={len(sources)} "
            f"skipped_synthetic={skipped_synthetic} expired={expired} "
            f"overflow={overflow} completed={completed}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
