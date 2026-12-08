#!/usr/bin/env python3
"""Turn consumed CodeFlow answers into a reviewed, bounded work queue.

Reads state/rpm/responses.jsonl (written by rpm-hammer.py), classifies each
unique answer as a concrete task candidate and maintains .runtime/taskboard.json:

    {"ts":..., "pending":[{"id","tag","title","status","ts"}...], "done":{id:ts}}

* dedupe by content key (same answer never queued twice);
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
BOARD = os.environ.get("RPM_TASKBOARD_PATH", os.path.join(RUNTIME, "taskboard.json"))
MAX_ITEMS = max(1, int(os.environ.get("RPM_TASKBOARD_MAX", "24")))
TTL_SEC = max(60, int(os.environ.get("RPM_TASKBOARD_TTL_SEC", str(7 * 86400))))
MIN_LEN = max(4, int(os.environ.get("RPM_TASKBOARD_MIN_LEN", "6")))

# Answers that only restate the question or contain no actionable verb are not
# tasks; they stay in responses.jsonl/insights but never reach the queue.
_STOPWORDS = re.compile(
    r"^(好的?|是的|可以|嗯|ok|no|yes|不知道|无|暂无|以上|如下)[。.!！]?$", re.I
)


def content_key(text: str) -> str:
    return hashlib.sha256(re.sub(r"\s+", "", text).encode("utf-8")).hexdigest()[:16]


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


def iter_responses():
    try:
        with open(RESPONSES, encoding="utf-8", errors="replace") as handle:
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


def main(argv: list[str]) -> int:
    once = "--once" in argv or len(argv) <= 1
    if not once:
        print("usage: taskboard.py --once", file=sys.stderr)
        return 2
    now = int(time.time())
    board = read_board()
    pending = [row for row in board.get("pending", []) if isinstance(row, dict)]
    done = board.get("done") if isinstance(board.get("done"), dict) else {}
    known = {row.get("id") for row in pending} | set(done)
    added = 0
    for row in iter_responses():
        text = " ".join(row["content"].split()).strip()
        if len(text) < MIN_LEN or _STOPWORDS.match(text):
            continue
        item_id = content_key(text)
        if item_id in known:
            continue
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
    board = {"ts": now, "pending": pending, "done": done}
    write_board(board)
    if "--json" in argv:
        print(json.dumps({"added": added, "pending": len(pending)}, ensure_ascii=False))
    else:
        print(f"taskboard: +{added} pending={len(pending)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
