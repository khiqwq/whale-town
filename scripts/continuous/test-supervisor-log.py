#!/usr/bin/env python3
"""Regression test: log_target() and log_writable() must agree.

start_worker() picks the log with ``log_target`` and then refuses to start the
worker unless ``log_writable "$target"`` passes.  The two functions used to
disagree: log_target chmod'ed an existing but unwritable log and returned it,
while log_writable only looked at ``-w`` and said "not writable" -- so an owned
0444 log kept the worker down for good.  This test runs the *real* functions
extracted from supervisor.sh (not copies), so it fails if either drifts.

Run: python3 scripts/continuous/test-supervisor-log.py   (exit 0 = pass)
"""
from __future__ import annotations

import os
import re
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

SUPERVISOR = Path(__file__).resolve().parent / "supervisor.sh"


def _extract(name: str) -> str:
    text = SUPERVISOR.read_text(encoding="utf-8")
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
    if not match:
        sys.exit(f"FAIL: cannot find {name}() in {SUPERVISOR}")
    return match.group(0)


def _run(script: str, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["bash", "-c", script, "_", *args],
        capture_output=True,
        text=True,
        timeout=20,
    )


def main() -> int:
    funcs = _extract("log_target") + _extract("log_writable")
    failures = []

    def check(label: str, log: str) -> None:
        # Mirrors start_worker(): target = log_target(log); then require writable.
        script = (
            funcs
            + 'target=$(log_target "$1")\n'
            + 'if log_writable "$target"; then echo "OK $target"; '
            + 'else echo "REFUSED $target"; fi\n'
        )
        out = _run(script, log).stdout.strip()
        if out.startswith("REFUSED"):
            failures.append(f"{label}: log_target chose {out.split(' ', 1)[1]} but "
                            f"log_writable rejected it")

    with tempfile.TemporaryDirectory(prefix="sup-log-") as tmp:
        # 1) Existing 0444 file we own: log_target chmods it -> must be accepted.
        owned = os.path.join(tmp, "owned.log")
        Path(owned).write_text("", encoding="utf-8")
        os.chmod(owned, 0o444)
        check("owned 0444", owned)
        mode = stat.S_IMODE(os.stat(owned).st_mode)
        if not mode & stat.S_IWUSR:
            failures.append(f"owned 0444: not restored to writable (mode {oct(mode)})")

        # 2) Writable file, the normal case.
        plain = os.path.join(tmp, "plain.log")
        Path(plain).write_text("", encoding="utf-8")
        check("plain", plain)

        # 3) Missing file in a writable dir -> created by the redirection.
        check("missing", os.path.join(tmp, "new.log"))

        # 4) Unwritable directory: log_target falls back to *.alternate and the
        #    fallback is in the same unwritable dir, so a refusal is honest --
        #    the important part is that it is *not* an "OK" on the original.
        ro = os.path.join(tmp, "ro")
        os.mkdir(ro)
        ro_log = os.path.join(ro, "b.log")
        Path(ro_log).write_text("", encoding="utf-8")
        os.chmod(ro, 0o555)
        try:
            script = funcs + 't=$(log_target "$1"); log_writable "$t" && echo "OK $t" || echo "REFUSED $t"\n'
            out = _run(script, ro_log).stdout.strip()
            if out == f"OK {ro_log}":
                failures.append("ro dir: log_writable accepted an unwritable log")
        finally:
            os.chmod(ro, 0o755)

    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("PASS log_target() and log_writable() agree on owned/missing/ro logs")
    return 0


if __name__ == "__main__":
    sys.exit(main())
