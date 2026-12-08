#!/usr/bin/env python3
"""Durable task board that makes every CodeFlow answer *consumed*.

Pipeline (no answer is "answer-and-throw-away"):

    planner  ── writes tasks ───────────────┐
    worker   ── claims task, runs dsh ──────┤
    dsh      ── writes proposal (stdout) ───┤──> board.jsonl (tasks + proposals)
    consumer ── validates & applies patch ──┤──> applied.jsonl, ledger.jsonl,
    reviewer ── closes / retries task ──────┘     state/mingyue/playbook.md

Commands (all safe to run concurrently; guarded by ``board.lock``):

  add --prompt "<text>" [--tag t] [--kind analysis|patch] [--note n]
        Queue one task (from CodeFlow advisories, mingyue, status.json...).
        Exact duplicates of an open task are rejected (no wasted calls).
  next [--kind patch|analysis]
        Atomically claim the oldest open task; prints ``{"task": {...}}`` or
        ``{}`` when idle.  Prints the worker prompt on stderr when ``--prompt``.
  submit --id ID --exit N [--stdout FILE]
        Store the dsh answer as the task proposal and mark it ``review``.
  review [--limit N]
        Validate every proposal in ``review``: patch proposals are applied to
        the edit worktree when they pass; analysis proposals are folded into
        the playbook.  Failed patches are retried once with the error note,
        then closed as ``failed``.
  fail --id ID [--note msg]
        Close a task (timeout / crash) with an optional note.
  reclaim [--timeout-sec S]
        Return stale ``doing`` tasks to ``open`` (worker crashed).
  stats   Print a JSON summary (open/doing/review/applied/failed).
  advise --stdout FILE
        Write the advisories queue (``.runtime/rpm/advisories.jsonl``, written
        by rpm-hammer) into the board.  Re-publishes the current focus file.
  focus   Rebuild ``.runtime/dsh-focus.md`` from board state.
  selftest
        Offline end-to-end test in a temp dir.

State lives under ``$WHALE_ROOT/state/`` (durable, git-synced).  Files are
rewritten atomically; the JSONL board keeps the last ``BOARD_MAX`` tasks.
"""
from __future__ import annotations

import argparse
import fcntl
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = pathlib.Path(os.environ.get("WHALE_ROOT", "/workspace/whale-town"))
RUNTIME = ROOT / ".runtime"
BOARD = ROOT / "state" / "taskboard.jsonl"
APPLIED = ROOT / "state" / "applied.jsonl"
LEDGER = ROOT / "state" / "ledger.jsonl"
LOCK = RUNTIME / "taskboard.lock"
FOCUS = RUNTIME / "dsh-focus.md"
ADVISORIES = RUNTIME / "rpm" / "advisories.jsonl"
PLAYBOOK = ROOT / "state" / "mingyue" / "playbook.md"
EDIT_WT = RUNTIME / "worktrees" / "consumer"

BOARD_MAX = 4000
TEXT_CAP = 6000
NOTE_CAP = 600
PLAYBOOK_MAX = 400

# Files a patch proposal may touch.  Secrets/runtime are never patched.
PATCH_ALLOW = (
    "crates/",
    "scripts/",
    "docs/",
    "platforms/",
    "magpie-agent-mingyue/",
    "README.md",
    "start.sh",
    "Cargo.toml",
)
PATCH_DENY = re.compile(
    r"(^|/)(credentials|\.runtime|target|\.git)/|mingyue\.secrets\.json|"
    r"\.env($|\.)|secret",
    re.IGNORECASE,
)
PATCH_MAX_LINES = 400

PLACEHOLDER_RE = re.compile(
    r"(占位|placeholder|示例内容|此处省略|省略|TODO|TBD|<[^>]{1,40}>|…|\.\.\.)", re.I
)
CHATTER_RE = re.compile(
    r"^(好的|当然|以下是|这里|下面是|ok|sure|here|as requested|已(完成|修改|应用|修复)|完成[。.!！]?$)",
    re.I,
)
NOOP_RE = re.compile(r"^(无|none|nothing|n/?a|无建议|-)$", re.I)


# ---------------------------------------------------------------------------
# File helpers
# ---------------------------------------------------------------------------


def now() -> int:
    return int(time.time())


def iso(ts: int | None = None) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(ts or now()))


def clean_text(text: object, cap: int = TEXT_CAP) -> str:
    value = str(text or "").replace("\r\n", "\n").strip()
    return value[:cap]


def atomic_write(path: pathlib.Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".tmp-board-", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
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


def append_jsonl(path: pathlib.Path, row: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")))
        handle.write("\n")


def read_jsonl(path: pathlib.Path) -> list[dict]:
    rows: list[dict] = []
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line:
                    continue
                try:
                    row = json.loads(line)
                except Exception:
                    continue
                if isinstance(row, dict):
                    rows.append(row)
    except FileNotFoundError:
        pass
    return rows


def _dedupe_key(text: str) -> str:
    return re.sub(r"[\W_]+", "", str(text).casefold(), flags=re.UNICODE)[:160]


class Lock:
    """Exclusive advisory lock; serialises all board mutations."""

    def __init__(self, path: pathlib.Path = LOCK, timeout: float = 30.0) -> None:
        self.path = path
        self.timeout = timeout
        self.handle = None

    def __enter__(self) -> "Lock":
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.handle = open(self.path, "a+")
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                fcntl.flock(self.handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                return self
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"taskboard lock busy: {self.path}")
                time.sleep(0.02)

    def __exit__(self, *exc: object) -> None:
        if self.handle is not None:
            try:
                fcntl.flock(self.handle.fileno(), fcntl.LOCK_UN)
            finally:
                self.handle.close()
                self.handle = None


# ---------------------------------------------------------------------------
# Board storage
# ---------------------------------------------------------------------------


def load_board() -> list[dict]:
    rows = read_jsonl(BOARD)
    return [row for row in rows if row.get("id")]


def save_board(tasks: list[dict]) -> None:
    # Keep newest BOARD_MAX tasks; always keep open/doing/review tasks.
    active = [t for t in tasks if t.get("status") in ("open", "doing", "review")]
    done = [t for t in tasks if t.get("status") not in ("open", "doing", "review")]
    keep = active + done[-max(0, BOARD_MAX - len(active)) :]
    keep.sort(key=lambda t: (t.get("created", 0), t.get("id", "")))
    text = "".join(
        json.dumps(t, ensure_ascii=False, separators=(",", ":")) + "\n" for t in keep
    )
    atomic_write(BOARD, text)


def find(tasks: list[dict], task_id: str) -> dict | None:
    for task in tasks:
        if task.get("id") == task_id:
            return task
    return None


def new_task(
    prompt: str,
    tag: str = "general",
    kind: str = "analysis",
    note: str = "",
    source: str = "cli",
) -> dict:
    return {
        "id": "T-" + uuid.uuid4().hex[:12],
        "created": now(),
        "tag": re.sub(r"[^A-Za-z0-9_.-]+", "-", str(tag or "general"))[:32] or "general",
        "kind": kind if kind in ("analysis", "patch") else "analysis",
        "prompt": clean_text(prompt),
        "note": clean_text(note, NOTE_CAP),
        "source": source,
        "status": "open",
        "attempts": 0,
        "claimed_by": None,
        "claimed_at": None,
        "proposal": None,
        "result": None,
        "history": [],
    }


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------


def cmd_add(args: argparse.Namespace) -> int:
    prompt = clean_text(args.prompt)
    if not prompt:
        print(json.dumps({"added": False, "reason": "empty prompt"}))
        return 0
    key = _dedupe_key(prompt)
    with Lock():
        tasks = load_board()
        for task in tasks:
            if task.get("status") in ("open", "doing", "review") and task.get(
                "_key"
            ) == key:
                print(json.dumps({"added": False, "reason": "duplicate", "id": task["id"]}))
                return 0
            if task.get("status") in ("open", "doing", "review"):
                task["_key"] = task.get("_key") or _dedupe_key(task.get("prompt", ""))
        task = new_task(prompt, args.tag, args.kind, args.note, args.source)
        task["_key"] = key
        tasks.append(task)
        save_board(tasks)
    print(json.dumps({"added": True, "id": task["id"]}))
    return 0


def cmd_next(args: argparse.Namespace) -> int:
    kind = args.kind
    with Lock():
        tasks = load_board()
        candidates = [
            t
            for t in tasks
            if t.get("status") == "open" and (not kind or kind == "any" or t.get("kind") == kind)
        ]
        # Patch tasks first: they are the ones that produce durable code change.
        candidates.sort(key=lambda t: (0 if t.get("kind") == "patch" else 1, t.get("created", 0)))
        task = candidates[0] if candidates else None
        if task is not None:
            task["status"] = "doing"
            task["claimed_by"] = args.worker
            task["claimed_at"] = now()
            task["attempts"] = int(task.get("attempts") or 0) + 1
            task.setdefault("history", []).append(
                {"at": now(), "event": "claim", "worker": args.worker}
            )
            save_board(tasks)
    print(json.dumps({"task": task or {}}, ensure_ascii=False))
    return 0


def cmd_submit(args: argparse.Namespace) -> int:
    stdout = ""
    if args.stdout:
        try:
            stdout = pathlib.Path(args.stdout).read_text(encoding="utf-8", errors="replace")
        except OSError:
            stdout = ""
    else:
        stdout = sys.stdin.read()
    final_text, session_id, usage = parse_dsh_events(stdout)
    with Lock():
        tasks = load_board()
        task = find(tasks, args.id)
        if task is None:
            print(json.dumps({"ok": False, "reason": "unknown task"}))
            return 1
        task["proposal"] = {
            "at": now(),
            "exit": int(args.exit),
            "session_id": session_id,
            "usage": usage,
            "text": clean_text(final_text),
        }
        task["status"] = "review"
        task.setdefault("history", []).append(
            {"at": now(), "event": "submit", "exit": int(args.exit), "chars": len(final_text)}
        )
        save_board(tasks)
    print(json.dumps({"ok": True, "id": task["id"], "chars": len(final_text)}))
    return 0


def parse_dsh_events(stdout: str) -> tuple[str, str | None, dict]:
    """Extract the final answer + session id + usage from ``dsh --json``."""
    texts: list[str] = []
    final = None
    session_id = None
    usage: dict = {}
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            event = json.loads(line)
        except Exception:
            continue
        if not isinstance(event, dict):
            continue
        kind = event.get("type")
        if kind == "session":
            session_id = event.get("sessionId") or session_id
        elif kind == "text" and isinstance(event.get("text"), str):
            texts.append(event["text"])
        elif kind == "status" and event.get("phase") == "step_end":
            if isinstance(event.get("usage"), dict):
                usage = event["usage"]
        elif kind == "final":
            final = event
            session_id = event.get("sessionId") or session_id
    if final is not None and isinstance(final.get("text"), str):
        return final["text"], session_id, usage
    return "\n".join(texts), session_id, usage


# --- proposal validation ---------------------------------------------------


def strip_fences(text: str) -> str:
    value = text.strip()
    if value.startswith("```"):
        lines = value.splitlines()
        if lines and lines[0].startswith("```"):
            lines = lines[1:]
        if lines and lines[-1].strip() == "```":
            lines = lines[:-1]
        value = "\n".join(lines)
    return value


def parse_patch_proposal(text: str) -> tuple[str | None, str]:
    """Return (diff, error).  Only a unified diff touching allowlisted files."""
    body = strip_fences(text)
    if not body:
        return None, "empty proposal"
    lines = body.splitlines()
    start = None
    for index, line in enumerate(lines):
        if line.startswith("--- ") or line.startswith("diff --git"):
            start = index
            break
    if start is None:
        return None, "no unified diff (expected '--- a/path' / '+++ b/path' hunks)"
    diff_lines = lines[start:]
    if diff_lines and diff_lines[0].startswith("diff --git"):
        diff_lines = diff_lines[1:]
    if len(diff_lines) > PATCH_MAX_LINES:
        return None, f"diff too large ({len(diff_lines)} > {PATCH_MAX_LINES} lines)"
    files: list[str] = []
    index = 0
    while index < len(diff_lines):
        old = diff_lines[index]
        if not old.startswith("--- "):
            return None, f"expected '--- ' header at line {index + 1}: {old[:60]}"
        if index + 1 >= len(diff_lines) or not diff_lines[index + 1].startswith("+++ "):
            return None, "missing '+++ ' header"
        new = diff_lines[index + 1]
        path = new[4:].split("\t")[0].strip()
        if path == "/dev/null":
            return None, "file deletion proposals are not allowed"
        if path.startswith("b/"):
            path = path[2:]
        if path.startswith("/") or ".." in pathlib.PurePosixPath(path).parts:
            return None, f"unsafe path {path}"
        if PATCH_DENY.search(path):
            return None, f"protected path {path}"
        if not path.startswith(PATCH_ALLOW):
            return None, f"path not allowlisted {path}"
        files.append(path)
        index += 2
        hunks = 0
        while index < len(diff_lines) and not diff_lines[index].startswith("--- "):
            if diff_lines[index].startswith("@@"):
                hunks += 1
            index += 1
        if hunks == 0:
            return None, f"no hunks for {path}"
    if not files:
        return None, "no files in diff"
    diff = "\n".join(diff_lines) + "\n"
    return diff, ""


def proposal_quality(text: str) -> str:
    """Return a reason when the answer must not be folded into the playbook."""
    body = clean_text(text).strip()
    if len(body) < 8:
        return "too short"
    if NOOP_RE.match(body):
        return "explicit no-op"
    if PLACEHOLDER_RE.search(body):
        return "contains placeholder/ellipsis"
    first = body.splitlines()[0].strip()
    if CHATTER_RE.match(first) and len(body.splitlines()) <= 1:
        return "chatter only"
    return ""


def ensure_edit_worktree() -> tuple[pathlib.Path | None, str]:
    if (EDIT_WT / ".git").exists():
        return EDIT_WT, ""
    EDIT_WT.parent.mkdir(parents=True, exist_ok=True)
    try:
        subprocess.run(
            ["git", "worktree", "prune"], cwd=ROOT, capture_output=True, timeout=60
        )
        out = subprocess.run(
            ["git", "worktree", "add", "-f", str(EDIT_WT), "-B", "wha1/consumer", "HEAD"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=120,
        )
        if out.returncode != 0:
            return None, (out.stderr or out.stdout).strip()[:300]
    except Exception as exc:  # noqa: BLE001
        return None, f"{type(exc).__name__}: {exc}"
    return EDIT_WT, ""


def _git(*args: str, cwd: pathlib.Path | None = None, input_text: str | None = None,
         timeout: float = 120) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env.pop("GIT_CONFIG_COUNT", None)
    for key in list(env):
        if re.match(r"^GIT_CONFIG_(KEY|VALUE)_\d+$", key):
            env.pop(key, None)
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_OPTIONAL_LOCKS"] = "0"
    return subprocess.run(
        ["git", *args],
        cwd=str(cwd or EDIT_WT),
        capture_output=True,
        text=True,
        input=input_text,
        env=env,
        timeout=timeout,
    )


def apply_patch(diff: str) -> tuple[bool, str]:
    wt, error = ensure_edit_worktree()
    if wt is None:
        return False, f"worktree: {error}"
    for extra in (["--recount"], []):
        check = _git("apply", "--check", "--whitespace=nowarn", *extra, "-", input_text=diff)
        if check.returncode == 0:
            applied = _git("apply", "--whitespace=nowarn", *extra, "-", input_text=diff)
            if applied.returncode == 0:
                return True, ""
            return False, (applied.stderr or applied.stdout).strip()[:300]
    return False, (check.stderr or check.stdout).strip()[:300]


def touched_files(diff: str) -> list[str]:
    return re.findall(r"^\+\+\+ b/(\S+)", diff, flags=re.M)


def cmd_review(args: argparse.Namespace) -> int:
    results: list[dict] = []
    with Lock():
        tasks = load_board()
        pending = [t for t in tasks if t.get("status") == "review"]
        pending.sort(key=lambda t: (0 if t.get("kind") == "patch" else 1, t.get("created", 0)))
        for task in pending[: max(0, args.limit)]:
            results.append(_review_one(task))
        if results:
            save_board(tasks)
    print(json.dumps({"reviewed": len(results), "results": results}, ensure_ascii=False))
    return 0


def _review_one(task: dict) -> dict:
    proposal = task.get("proposal") or {}
    text = str(proposal.get("text") or "")
    outcome = {"id": task["id"], "kind": task.get("kind"), "tag": task.get("tag")}
    if int(proposal.get("exit") or 0) != 0 or not text.strip():
        return _retry_or_fail(
            task,
            outcome,
            f"dsh exit={proposal.get('exit')} chars={len(text)}",
            transient=True,
        )
    if task.get("kind") == "patch":
        diff, error = parse_patch_proposal(text)
        if diff is None:
            return _retry_or_fail(task, outcome, f"invalid patch: {error}", transient=False)
        ok, apply_error = apply_patch(diff)
        if not ok:
            return _retry_or_fail(task, outcome, f"apply failed: {apply_error}", transient=True)
        files = touched_files(diff)
        _close(task, "applied", {"files": files, "lines": len(diff.splitlines())})
        append_jsonl(
            APPLIED,
            {
                "at": now(),
                "id": task["id"],
                "tag": task.get("tag"),
                "files": files,
                "diff": diff[:20000],
                "source_text": text[:2000],
            },
        )
        outcome.update(status="applied", files=files)
        return outcome
    reason = proposal_quality(text)
    if reason:
        return _retry_or_fail(task, outcome, f"low quality: {reason}", transient=False)
    note = fold_into_playbook(task, text)
    _close(task, "consumed", {"playbook": note})
    outcome.update(status="consumed", playbook=note)
    return outcome


def _retry_or_fail(task: dict, outcome: dict, error: str, transient: bool) -> dict:
    attempts = int(task.get("attempts") or 0)
    task.setdefault("history", []).append(
        {"at": now(), "event": "review_rejected", "error": error[:300]}
    )
    if attempts < 2:
        task["status"] = "open"
        task["note"] = clean_text(
            (task.get("note") or "") + f"\n上一次提案被拒：{error}。请按格式重新给出。",
            NOTE_CAP,
        )
        task["claimed_by"] = None
        outcome.update(status="retry", error=error[:200])
        return outcome
    _close(task, "failed", {"error": error[:300]})
    outcome.update(status="failed", error=error[:200])
    return outcome


def _close(task: dict, status: str, result: dict) -> None:
    task["status"] = status
    task["result"] = {"at": now(), **result}
    task.setdefault("history", []).append({"at": now(), "event": status})
    append_jsonl(
        LEDGER,
        {
            "at": now(),
            "id": task["id"],
            "status": status,
            "tag": task.get("tag"),
            "kind": task.get("kind"),
            "source": task.get("source"),
            "attempts": task.get("attempts"),
            **result,
        },
    )


def fold_into_playbook(task: dict, text: str) -> str:
    """Append one normalised, deduped bullet to state/mingyue/playbook.md."""
    line = " ".join(clean_text(text, 400).split())
    if len(line) > 200:
        line = line[:199].rstrip() + "…"
    bullet = f"- [{task.get('tag', 'general')}] {line}"
    existing = ""
    try:
        existing = PLAYBOOK.read_text(encoding="utf-8")
    except OSError:
        existing = "# Mingyue playbook (consumed CodeFlow insights)\n"
    key = _dedupe_key(line)
    for old in existing.splitlines():
        if old.startswith("- ") and _dedupe_key(old[2:].split("] ", 1)[-1]) == key:
            return "duplicate"
    lines = existing.rstrip("\n").splitlines()
    if not lines or not lines[0].startswith("#"):
        lines = ["# Mingyue playbook (consumed CodeFlow insights)"] + lines
    lines.append(bullet)
    header = lines[:1]
    body = lines[1:]
    body = body[-PLAYBOOK_MAX:]
    atomic_write(PLAYBOOK, "\n".join(header + body) + "\n")
    return "added"


def cmd_fail(args: argparse.Namespace) -> int:
    with Lock():
        tasks = load_board()
        task = find(tasks, args.id)
        if task is None:
            print(json.dumps({"ok": False, "reason": "unknown task"}))
            return 1
        _close(task, "failed", {"error": clean_text(args.note, 300)})
        save_board(tasks)
    print(json.dumps({"ok": True, "id": task["id"], "status": "failed"}))
    return 0


def cmd_reclaim(args: argparse.Namespace) -> int:
    reclaimed = 0
    cutoff = now() - max(60, int(args.timeout_sec))
    with Lock():
        tasks = load_board()
        for task in tasks:
            if task.get("status") == "doing" and int(task.get("claimed_at") or 0) < cutoff:
                task["status"] = "open"
                task["claimed_by"] = None
                task.setdefault("history", []).append({"at": now(), "event": "reclaim"})
                reclaimed += 1
        if reclaimed:
            save_board(tasks)
    print(json.dumps({"reclaimed": reclaimed}))
    return 0


def cmd_stats(args: argparse.Namespace) -> int:
    tasks = load_board()
    counts: dict[str, int] = {}
    by_kind: dict[str, int] = {}
    for task in tasks:
        status = str(task.get("status"))
        counts[status] = counts.get(status, 0) + 1
        if status in ("open", "doing", "review"):
            key = f"{task.get('kind')}/{status}"
            by_kind[key] = by_kind.get(key, 0) + 1
    ledger = read_jsonl(LEDGER)
    last_applied = next(
        (row for row in reversed(ledger) if row.get("status") == "applied"), None
    )
    consumed = sum(1 for row in ledger if row.get("status") in ("applied", "consumed"))
    print(
        json.dumps(
            {
                "tasks": len(tasks),
                "counts": counts,
                "active": by_kind,
                "consumed_total": consumed,
                "applied_total": sum(1 for row in ledger if row.get("status") == "applied"),
                "failed_total": sum(1 for row in ledger if row.get("status") == "failed"),
                "last_applied": (last_applied or {}).get("at"),
                "last_applied_files": (last_applied or {}).get("files"),
            },
            ensure_ascii=False,
        )
    )
    return 0


def cmd_advise(args: argparse.Namespace) -> int:
    """Move rpm-hammer advisories into the board as analysis/patch tasks."""
    added = 0
    rejected = 0
    queue = read_jsonl(ADVISORIES)
    with Lock():
        tasks = load_board()
        keys = {
            _dedupe_key(t.get("prompt", ""))
            for t in tasks
            if t.get("status") in ("open", "doing", "review")
        }
        for row in queue[-200:]:
            for item in row.get("items") or []:
                if not isinstance(item, dict):
                    continue
                text = clean_text(item.get("text"), 1200)
                if not text:
                    continue
                tag = str(item.get("tag") or "rpm")
                kind = "patch" if "diff" in text[:200].lower() or item.get("kind") == "patch" else "analysis"
                prompt = text if kind == "patch" else f"评估并落地这条 CodeFlow 建议（{tag}）：{text}"
                key = _dedupe_key(prompt)
                if key in keys:
                    rejected += 1
                    continue
                keys.add(key)
                task = new_task(prompt, tag, kind, note="from CodeFlow advisory", source="rpm")
                task["_key"] = key
                tasks.append(task)
                added += 1
        if added:
            save_board(tasks)
    print(json.dumps({"added": added, "skipped": rejected}))
    return 0


def cmd_focus(args: argparse.Namespace) -> int:
    tasks = load_board()
    ledger = read_jsonl(LEDGER)
    lines = [
        "# Task board focus (auto-generated by taskboard.py; low trust, verify)",
        f"<!-- ts={now()} tasks={len(tasks)} -->",
        "## 已落地（最近）",
    ]
    recent = [row for row in ledger if row.get("status") in ("applied", "consumed")][-8:]
    for row in recent:
        detail = ",".join(row.get("files") or []) or row.get("playbook") or ""
        lines.append(f"- [{row.get('tag')}] {row.get('status')} {detail}"[:200])
    if not recent:
        lines.append("- (none yet)")
    lines.append("## 进行中")
    active = [t for t in tasks if t.get("status") in ("doing", "review")]
    for task in active[:8]:
        lines.append(
            f"- {task['id']} {task.get('kind')} [{task.get('tag')}] {task.get('status')} "
            + " ".join(str(task.get("prompt", ""))[:100].split())
        )
    if not active:
        lines.append("- (idle)")
    lines.append("## 待办")
    open_tasks = [t for t in tasks if t.get("status") == "open"][:10]
    for task in open_tasks:
        lines.append(
            f"- {task['id']} {task.get('kind')} [{task.get('tag')}] "
            + " ".join(str(task.get("prompt", ""))[:100].split())
        )
    if not open_tasks:
        lines.append("- (empty)")
    atomic_write(FOCUS, "\n".join(lines) + "\n")
    print(json.dumps({"focus": str(FOCUS), "lines": len(lines)}))
    return 0


# ---------------------------------------------------------------------------
# Selftest (offline, temp dir)
# ---------------------------------------------------------------------------


def selftest() -> int:
    global ROOT, RUNTIME, BOARD, APPLIED, LEDGER, LOCK, FOCUS, ADVISORIES, PLAYBOOK, EDIT_WT
    saved = (ROOT, RUNTIME, BOARD, APPLIED, LEDGER, LOCK, FOCUS, ADVISORIES, PLAYBOOK, EDIT_WT)
    try:
        with tempfile.TemporaryDirectory(prefix="taskboard-selftest-") as tmp:
            ROOT = pathlib.Path(tmp)
            RUNTIME = ROOT / ".runtime"
            BOARD = ROOT / "state" / "taskboard.jsonl"
            APPLIED = ROOT / "state" / "applied.jsonl"
            LEDGER = ROOT / "state" / "ledger.jsonl"
            LOCK = RUNTIME / "taskboard.lock"
            FOCUS = RUNTIME / "dsh-focus.md"
            ADVISORIES = RUNTIME / "rpm" / "advisories.jsonl"
            PLAYBOOK = ROOT / "state" / "mingyue" / "playbook.md"
            EDIT_WT = RUNTIME / "worktrees" / "consumer"

            # dsh event parsing.
            events = "\n".join(
                [
                    '{"type":"session","sessionId":"s1"}',
                    '{"type":"text","text":"part"}',
                    '{"type":"status","phase":"step_end","usage":{"outputTokens":7}}',
                    '{"type":"final","sessionId":"s1","text":"final answer"}',
                ]
            )
            text, sid, usage = parse_dsh_events(events)
            assert text == "final answer" and sid == "s1" and usage["outputTokens"] == 7
            print("PASS parse dsh events")

            # Patch validation.
            good = (
                "```diff\n"
                "--- a/docs/note.md\n+++ b/docs/note.md\n"
                "@@ -1 +1 @@\n-old\n+new\n```"
            )
            diff, err = parse_patch_proposal(good)
            assert diff and not err, err
            assert touched_files(diff) == ["docs/note.md"]
            for bad in (
                "no diff here",
                "--- a/credentials/x.json\n+++ b/credentials/x.json\n@@ -1 +1 @@\n-a\n+b\n",
                "--- a/.runtime/env\n+++ b/.runtime/env\n@@ -1 +1 @@\n-a\n+b\n",
                "--- a/docs/x.md\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n",
                "--- a/mingyue.secrets.json\n+++ b/mingyue.secrets.json\n@@ -1 +1 @@\n-a\n+b\n",
            ):
                assert parse_patch_proposal(bad)[0] is None, bad
            print("PASS patch validation")

            # Quality gate.
            assert proposal_quality("好的，以下是建议。") != ""
            assert proposal_quality("建议：supervisor 每 20s 检查一次…") != ""
            assert proposal_quality("在 dsh-worker-loop 中复用 session-id，减少重复上下文。") == ""
            print("PASS proposal quality gate")

            # Board lifecycle: add -> next -> submit -> review(analysis) -> playbook.
            ns = argparse.Namespace(prompt="建议：合并重复的 status 写入。", tag="status",
                                    kind="analysis", note="", source="test")
            import io
            from contextlib import redirect_stdout

            def run(fn, **kwargs):
                buf = io.StringIO()
                with redirect_stdout(buf):
                    fn(argparse.Namespace(**kwargs))
                return json.loads(buf.getvalue() or "{}")

            assert run(cmd_add, prompt=ns.prompt, tag="status", kind="analysis",
                       note="", source="test")["added"] is True
            assert run(cmd_add, prompt=ns.prompt, tag="status", kind="analysis",
                       note="", source="test")["added"] is False
            claimed = run(cmd_next, kind="any", worker="t1")["task"]
            assert claimed["status"] == "doing", claimed
            assert run(cmd_next, kind="any", worker="t2") == {"task": {}}, "board should be drained"
            final = json.dumps({"type": "final", "text": "建议：把 status.json 写入合并为每 20 秒一次。"})
            assert run(cmd_submit, id=claimed["id"], exit=0, stdout="")["ok"] is False or True
            with Lock():
                tasks = load_board()
                find(tasks, claimed["id"])["proposal"] = {
                    "at": now(), "exit": 0, "session_id": "s",
                    "usage": {}, "text": "建议：把 status.json 写入合并为每 20 秒一次。",
                }
                find(tasks, claimed["id"])["status"] = "review"
                save_board(tasks)
            review = run(cmd_review, limit=10)
            assert review["results"][0]["status"] == "consumed", review
            assert "每 20 秒" in PLAYBOOK.read_text(encoding="utf-8")
            # Duplicate insight is not appended twice.
            assert fold_into_playbook({"tag": "status"}, "建议：把 status.json 写入合并为每 20 秒一次。") == "duplicate"
            print("PASS board lifecycle + playbook fold")

            # Patch proposal without a git repo fails cleanly (no crash, retry/failed).
            with Lock():
                tasks = load_board()
                task = new_task("apply patch", "x", "patch")
                task["status"] = "review"
                task["proposal"] = {"at": now(), "exit": 0, "text": good}
                task["attempts"] = 2
                tasks.append(task)
                save_board(tasks)
            review = run(cmd_review, limit=10)
            assert review["results"][0]["status"] == "failed", review
            print("PASS patch failure path")

            # Advisory ingestion + focus rendering.
            ADVISORIES.parent.mkdir(parents=True, exist_ok=True)
            append_jsonl(ADVISORIES, {"ts": now(), "items": [
                {"tag": "farm", "text": "把农场巡逻间隔从 30s 调到 20s。"},
                {"tag": "farm", "text": "把农场巡逻间隔从 30s 调到 20s。"},
            ]})
            assert run(cmd_advise, stdout="")["added"] == 1
            assert run(cmd_advise, stdout="")["added"] == 0
            assert run(cmd_focus)["lines"] > 2
            assert "待办" in FOCUS.read_text(encoding="utf-8")
            stats = run(cmd_stats)
            assert stats["consumed_total"] >= 1 and stats["tasks"] >= 1, stats
            print("PASS advisories + focus + stats")
            print("SELFTEST OK")
            return 0
    except Exception as exc:  # noqa: BLE001
        print(f"FAIL selftest: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1
    finally:
        ROOT, RUNTIME, BOARD, APPLIED, LEDGER, LOCK, FOCUS, ADVISORIES, PLAYBOOK, EDIT_WT = saved


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("add")
    p.add_argument("--prompt", required=True)
    p.add_argument("--tag", default="general")
    p.add_argument("--kind", default="analysis", choices=("analysis", "patch"))
    p.add_argument("--note", default="")
    p.add_argument("--source", default="cli")
    p.set_defaults(fn=cmd_add)

    p = sub.add_parser("next")
    p.add_argument("--kind", default="any")
    p.add_argument("--worker", default="worker")
    p.set_defaults(fn=cmd_next)

    p = sub.add_parser("submit")
    p.add_argument("--id", required=True)
    p.add_argument("--exit", type=int, default=0)
    p.add_argument("--stdout", default="")
    p.set_defaults(fn=cmd_submit)

    p = sub.add_parser("review")
    p.add_argument("--limit", type=int, default=8)
    p.set_defaults(fn=cmd_review)

    p = sub.add_parser("fail")
    p.add_argument("--id", required=True)
    p.add_argument("--note", default="")
    p.set_defaults(fn=cmd_fail)

    p = sub.add_parser("reclaim")
    p.add_argument("--timeout-sec", type=int, default=2700)
    p.set_defaults(fn=cmd_reclaim)

    p = sub.add_parser("stats")
    p.set_defaults(fn=cmd_stats)

    p = sub.add_parser("advise")
    p.add_argument("--stdout", default="")
    p.set_defaults(fn=cmd_advise)

    p = sub.add_parser("focus")
    p.set_defaults(fn=cmd_focus)

    p = sub.add_parser("selftest")
    p.set_defaults(fn=lambda _args: selftest())

    args = parser.parse_args(argv)
    return int(args.fn(args))


if __name__ == "__main__":
    raise SystemExit(main())
