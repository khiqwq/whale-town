#!/usr/bin/env python3
"""Concurrency test for mingyue/mcp_stdio.py `write()` (stdio JSON-RPC channel).

`write()` serialises JSON-RPC lines onto sys.stdout.buffer. Several bridge
threads may answer at once (parallel tool calls / rehandshake), so each line
must land whole: one valid JSON object per line, no interleaving, no loss.

The test swaps sys.stdout for a recording sink, fires N threads × M writes
with a large payload, then checks:
  * line count == N*M (nothing lost, no torn lines),
  * every line is a standalone valid JSON object,
  * every (thread, seq) pair arrives exactly once.

Run: python3 scripts/continuous/test-mcp-stdio-write.py   (exit 0 = pass)
"""
import json
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT))

import mingyue.mcp_stdio as mcp_stdio  # noqa: E402

THREADS = 16
PER_THREAD = 50
PAD = 4096
CHUNK = 7          # odd, smaller than PAD: an unlocked writer splits a line across chunks


class Sink:
    """Mimics sys.stdout.buffer, but one write() is delivered in CHUNK-sized
    pieces so other threads can slip their bytes in between them — the very
    interleaving an unlocked writer would suffer on a real pipe. The pieces of
    a line must therefore be contiguous: a torn line means no lock was held."""

    def __init__(self, split: bool) -> None:
        self.parts: list[bytes] = []
        self.split = split

    def write(self, data: bytes) -> int:
        if not self.split:
            self.parts.append(bytes(data))
            return len(data)
        mv = memoryview(data)
        for i in range(0, len(mv), CHUNK):
            self.parts.append(bytes(mv[i:i + CHUNK]))
            time.sleep(0)          # yield: other writers get to run mid-line
        return len(data)

    def flush(self) -> None:
        pass


def _fake_stdout(sink: Sink):
    return type("S", (), {"buffer": sink, "write": lambda self, s: len(s),
                          "flush": lambda self: None})()


def _run(split: bool) -> str:
    sink = Sink(split)
    orig = sys.stdout
    sys.stdout = _fake_stdout(sink)
    try:
        def worker(tid: int) -> None:
            for seq in range(PER_THREAD):
                mcp_stdio.write({"jsonrpc": "2.0", "id": f"{tid}-{seq}",
                                 "result": {"pad": "x" * PAD, "tid": tid, "seq": seq}})

        threads = [threading.Thread(target=worker, args=(t,)) for t in range(THREADS)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
    finally:
        sys.stdout = orig
    return b"".join(sink.parts).decode("utf-8")


def test_concurrent_write(split: bool = True) -> None:
    raw = _run(split)
    lines = raw.split("\n")
    assert lines and lines[-1] == "", "every write must end with a newline"
    lines = lines[:-1]
    assert len(lines) == THREADS * PER_THREAD, f"expected {THREADS * PER_THREAD} lines, got {len(lines)}"

    seen = set()
    for ln in lines:
        obj = json.loads(ln)                      # a torn/interleaved line fails here
        key = (obj["result"]["tid"], obj["result"]["seq"])
        assert obj["id"] == f"{key[0]}-{key[1]}"
        assert len(obj["result"]["pad"]) == PAD
        assert key not in seen, f"duplicate line {key}"
        seen.add(key)
    assert len(seen) == THREADS * PER_THREAD


def test_write_keeps_non_ascii_intact() -> None:
    sink = Sink(False)
    orig = sys.stdout
    sys.stdout = _fake_stdout(sink)
    try:
        mcp_stdio.write({"id": 1, "result": {"text": "溟月中枢 ✓"}})
    finally:
        sys.stdout = orig
    assert json.loads(b"".join(sink.parts).decode("utf-8"))["result"]["text"] == "溟月中枢 ✓"


def main() -> int:
    test_concurrent_write(split=False)
    print(f"PASS write() concurrent ({THREADS}x{PER_THREAD}) lines valid JSON, no interleave, no loss")
    test_concurrent_write(split=True)
    print("PASS write() concurrent under interleaved sinks: WRITE_LOCK keeps each line whole")
    test_write_keeps_non_ascii_intact()
    print("PASS write() keeps non-ASCII payload intact")
    return 0


if __name__ == "__main__":
    sys.exit(main())
