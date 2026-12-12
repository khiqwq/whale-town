#!/usr/bin/env python3
"""Turn consumed CodeFlow answers into a reviewed, bounded work queue.

Reads state/rpm/advisories.jsonl (the hammer's durable work queue) and
state/rpm/responses.jsonl (full response log, used as a fallback), classifies
each unique answer as a concrete task candidate and maintains
.runtime/taskboard.json:

    {"ts":..., "pending":[{"id","tag","title","status","ts"}...], "done":{id:ts}}

* dedupe by content key (same answer never queued twice);
* bounded (RPM_TASKBOARD_MAX, default 24) and TTL (RPM_TASKBOARD_TTL_SEC, 7d);
* dsh-worker-loop.sh injects the newest pending titles into every task, so the
  queue is actually worked off instead of being an artifact nobody reads.

Usage: taskboard.py --once [--json]   (no network, safe to run anytime)
"""
from __future__ import annotations

import fcntl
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
MAX_ITEMS = max(1, int(os.environ.get("RPM_TASKBOARD_MAX", "24")))
TTL_SEC = max(60, int(os.environ.get("RPM_TASKBOARD_TTL_SEC", str(7 * 86400))))
MIN_LEN = max(4, int(os.environ.get("RPM_TASKBOARD_MIN_LEN", "6")))
LOCK_TIMEOUT_SEC = max(0.1, float(os.environ.get("RPM_LOCK_TIMEOUT_SEC", "10")))

# Answers that only restate the question or contain no actionable verb are not
# tasks; they stay in responses.jsonl/insights but never reach the queue.
_STOPWORDS = re.compile(
    r"^(好的?|是的|可以|嗯|ok|no|yes|不知道|无|暂无|以上|如下)[。.!！]?$", re.I
)


def content_key(text: str) -> str:
    return hashlib.sha256(re.sub(r"\s+", "", text).encode("utf-8")).hexdigest()[:16]


class BoardLock:
    """Exclusive flock shared with rpm-consumer.py (done-marking)."""

    def __init__(self, path: str) -> None:
        self.path = path
        self.fh = None

    def __enter__(self) -> "BoardLock":
        os.makedirs(os.path.dirname(self.path) or ".", exist_ok=True)
        self.fh = open(self.path, "a+")
        # Bounded acquisition: a stuck holder must not hang this script forever.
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

    def __exit__(self, *exc) -> None:
        if self.fh is not None:
            try:
                fcntl.flock(self.fh.fileno(), fcntl.LOCK_UN)
            finally:
                self.fh.close()
                self.fh = None


def read_board() -> dict:
    try:
        with open(BOARD, encoding="utf-8") as handle:
            data = json.load(handle)
        if isinstance(data, dict):
            return data
    except Exception:
        pass
    return {"pending": [], "done": {}}


def write_board(board: dict) -> None:
    started = time.monotonic()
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
    try:
        size = os.stat(BOARD).st_size
    except OSError:
        size = -1
    print(
        json.dumps(
            {
                "event": "taskboard_write",
                "ok": True,
                "path": BOARD,
                "bytes": size,
                "ms": round((time.monotonic() - started) * 1000, 2),
                "pending": len(board.get("pending") or []),
            },
            ensure_ascii=False,
        ),
        file=sys.stderr,
    )


# Bounded read window: at RPM_TARGET=100k the response log rotates at 32MB,
# and re-scanning it every supervisor cycle (every 20s) was pure CPU spin for
# rows that were already classified.  The newest bytes are what matters.
TAIL_BYTES = max(65536, int(os.environ.get("RPM_TASKBOARD_TAIL_BYTES", str(4 * 1024 * 1024))))


def _iter_jsonl(path: str):
    """Yield dict rows with string content; a missing file is not an error."""
    try:
        with open(path, "rb") as handle:
            handle.seek(0, os.SEEK_END)
            size = handle.tell()
            handle.seek(max(0, size - TAIL_BYTES))
            data = handle.read().decode("utf-8", "replace")
        lines = data.splitlines()
        if size > TAIL_BYTES:
            lines = lines[1:]  # first line may be cut mid-row
        for line in lines:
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
    except OSError:
        return


def iter_responses():
    """Yield answers from the advisories queue, then the response log.

    advisories.jsonl is the hammer's intended work queue (one row per unique
    usable answer, written live).  responses.jsonl is the full log and is only
    a fallback for rows written before the queue existed or after a rotation.
    Both are deduped by content key in main(), so overlap is harmless.
    """
    seen_files = set()
    for path in (ADVISORIES, RESPONSES):
        key = os.path.abspath(path)
        if key in seen_files:
            continue
        seen_files.add(key)
        yield from _iter_jsonl(path)


def main(argv: list[str]) -> int:
    once = "--once" in argv or len(argv) <= 1
    if not once:
        print("usage: taskboard.py --once", file=sys.stderr)
        return 2
    now = int(time.time())
    with BoardLock(os.path.join(os.path.dirname(os.path.abspath(BOARD)), "taskboard.lock")):
        added, pending_len = _update(now)
    if "--json" in argv:
        print(json.dumps({"added": added, "pending": pending_len}, ensure_ascii=False))
    else:
        print(f"taskboard: +{added} pending={pending_len}")
    return 0


def _update(now: int) -> tuple[int, int]:
    board = read_board()
    pending = [row for row in board.get("pending", []) if isinstance(row, dict)]
    done = board.get("done") if isinstance(board.get("done"), dict) else {}
    known = {row.get("id") for row in pending} | set(done)
    added = 0
    for row in iter_responses():
        # Cheap pre-filter before JSON/sha work: rows older than the TTL would
        # be dropped at the end anyway (and a large backlog must not cost a
        # full parse every 20s cycle).
        if now - int(row.get("ts") or now) > TTL_SEC:
            continue
        text = " ".join(row["content"].split()).strip()
        if len(text) < MIN_LEN or _STOPWORDS.match(text):
            continue
        item_id = content_key(text)
        if item_id in known:
            continue  # pending, done, or already settled by a worker verdict
        pending.append(
            {
                "id": item_id,
                "tag": str(row.get("tag") or row.get("prompt_id") or "rpm")[:24],
                "title": text[:200],
                "status": "pending",
                "ts": int(row.get("ts") or now),
            }
        )
        known.add(item_id)
        added += 1
    # TTL + bound: keep the newest.
    pending = [row for row in pending if now - int(row.get("ts") or now) <= TTL_SEC]
    pending.sort(key=lambda row: -int(row.get("ts") or 0))
    pending = pending[:MAX_ITEMS]
    # Keep the done set bounded too (it is consulted for every row).
    if len(done) > 4 * MAX_ITEMS:
        newest = sorted(
            done.items(),
            key=lambda kv: int((kv[1] or {}).get("ts") or 0) if isinstance(kv[1], dict) else 0,
            reverse=True,
        )[: 4 * MAX_ITEMS]
        done = dict(newest)
    board = {"ts": now, "pending": pending, "done": done}
    write_board(board)
    return added, len(pending)


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except TimeoutError as exc:  # lock held too long: fail loudly, not a hang
        print(f"taskboard: {exc}", file=sys.stderr)
        raise SystemExit(75)  # EX_TEMPFAIL: caller may retry
