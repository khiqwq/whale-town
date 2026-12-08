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

    rpm-consumer.py --commit --wid a3 --keys k1,k2
        Mark those insights consumed by ``a3`` (call after a successful dsh
        run).  Also accepts ``--keys-file PATH`` or ``--keys -`` (stdin).

    rpm-consumer.py --status
        Print a short JSON summary (for debugging / write-status).

Selection
---------
* insights are sorted by ``(-hits, -ts, tag)``;
* ``n_workers = DSH_ANALYZE_WORKERS + DSH_EDIT_WORKERS`` (default 8);
* worker offset: ``a<i>`` -> ``i``, ``e<i>`` -> ``n_analyze + i`` (env
  ``DSH_ANALYZE_WORKERS``, default 6); a bare integer ``N`` is accepted too;
* slice ``items[offset::n_workers]`` (index 0 == slot 0), at most
  ``RPM_INSIGHT_MAX`` (3) items per call, each text capped at 160 chars;
* an insight is skipped when it was consumed less than
  ``RPM_INSIGHT_REUSE_SEC`` (3600) seconds ago, and when its text looks like
  a secret;
* insights whose source file mtime is older than ``RPM_INSIGHT_MAX_AGE_SEC``
  (86400) are ignored entirely.

Environment
-----------
RPM_INSIGHTS_PATH, RPM_CONSUMED_PATH, RPM_INSIGHT_REUSE_SEC,
RPM_INSIGHT_MAX_AGE_SEC, RPM_INSIGHT_MAX, DSH_ANALYZE_WORKERS,
DSH_EDIT_WORKERS.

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


def reuse_sec() -> int:
    value = env_int("RPM_INSIGHT_REUSE_SEC", REUSE_SEC)
    return value if value >= 0 else REUSE_SEC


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
        items.append(
            {
                "tag": tag or "rpm",
                "text": text,
                "hits": hits,
                "ts": ts,
                "key": insight_key(text),
            }
        )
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
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    return (now - consumed) >= reuse_sec()


def is_available_for(entry: dict[str, Any] | None, wid: str, now: float) -> bool:  # noqa: ARG001
    """Available if never consumed, or the reuse window has elapsed.

    Ownership (``wid``) does not re-expose an item: an insight this worker
    already committed is only fed again after RPM_INSIGHT_REUSE_SEC, so each
    response is used once per window instead of being re-fed forever.
    """
    if not entry:
        return True
    try:
        consumed = int(entry.get("ts_consumed") or 0)
    except (TypeError, ValueError):
        consumed = 0
    return (now - consumed) >= reuse_sec()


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
    items = load_insights(now)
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
        if not is_available_for(entry, wid, now):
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


def cmd_prompt(wid: str, out_path: str | None = None) -> int:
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


def cmd_commit(wid: str, keys: list[str]) -> int:
    keys = [k.strip() for k in keys if k and k.strip()]
    now = int(time.time())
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
                    "wid": wid,
                    "cycles": 1,
                }
                n_new += 1
            else:
                entry["ts_consumed"] = now
                entry["wid"] = wid
                entry["cycles"] = int(entry.get("cycles") or 0) + 1
                entry.setdefault("ts_first_seen", now)
                n_upd += 1
        write_consumed(entries)
    log(f"commit wid={wid} new={n_new} updated={n_upd} total={len(entries)}")
    return 0


def cmd_status() -> int:
    now = time.time()
    items = load_insights(now)
    consumed = load_consumed()
    available = [it for it in items if is_available(consumed.get(it["key"]), now)]
    payload = {
        "insights_path": INSIGHTS_PATH,
        "consumed_path": CONSUMED_PATH,
        "insights": len(items),
        "available": len(available),
        "consumed": len(consumed),
        "insights_age_sec": file_age_sec(INSIGHTS_PATH),
        "n_workers": n_workers(),
        "reuse_sec": reuse_sec(),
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
    args = ap.parse_args(argv)

    if args.status:
        return cmd_status()

    wid = (args.wid or "").strip()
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
        return cmd_commit(wid, keys)

    if not wid:
        ap.error("--wid is required")
    return cmd_prompt(wid, args.out)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:  # reader went away (head, timeout); not an error
        sys.exit(0)
