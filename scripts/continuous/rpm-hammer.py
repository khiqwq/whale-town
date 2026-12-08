#!/usr/bin/env python3
"""Lightweight parallel CodeFlow chat/completions hammer toward target RPM."""
from __future__ import annotations
import json, os, sys, time, threading, urllib.request
from collections import deque

BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = int(os.environ.get("RPM_HAMMER_CONCURRENCY", "220"))
TARGET_RPM = float(os.environ.get("RPM_TARGET", "5000"))
STATS_PATH = os.environ.get("RPM_STATS_PATH", "/workspace/whale-town/.runtime/rpm-stats.json")
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/1.0)")

lock = threading.Lock()
ok = 0
err = 0
lat = deque(maxlen=400)
window = deque()  # ok timestamps
stop = threading.Event()
# shared pacing: next slot times
slot_lock = threading.Lock()
next_slot = time.time()

def schedule_slot():
    """Token-bucket-ish: one request every 60/TARGET seconds globally."""
    global next_slot
    interval = 60.0 / max(TARGET_RPM, 1.0)
    with slot_lock:
        now = time.time()
        if next_slot < now:
            next_slot = now
        t = next_slot
        next_slot += interval
    delay = t - time.time()
    if delay > 0:
        time.sleep(delay)

def one():
    global ok, err
    payload = {
        "model": MODEL,
        "messages": [{"role": "user", "content": "ping: reply with one word: pong"}],
        "max_tokens": 8,
        "temperature": 0,
    }
    data = json.dumps(payload).encode()
    req = urllib.request.Request(
        BASE + "/chat/completions",
        data=data,
        method="POST",
        headers={
            "Authorization": "Bearer " + KEY,
            "Content-Type": "application/json",
            "User-Agent": UA,
            "Accept": "application/json",
        },
    )
    t0 = time.time()
    try:
        with urllib.request.urlopen(req, timeout=90) as r:
            r.read(4096)
            status = r.status
        dt = time.time() - t0
        with lock:
            if 200 <= status < 300:
                ok += 1
                lat.append(dt)
                window.append(time.time())
            else:
                err += 1
    except Exception:
        with lock:
            err += 1
            lat.append(time.time() - t0)

def worker():
    while not stop.is_set():
        schedule_slot()
        if stop.is_set():
            break
        one()

def reporter():
    while not stop.is_set():
        time.sleep(2)
        now = time.time()
        with lock:
            cur_ok, cur_err = ok, err
            avg_lat = (sum(lat) / len(lat)) if lat else None
            while window and now - window[0] > 60:
                window.popleft()
            rpm = len(window)
        payload = {
            "ts": int(now),
            "ok": cur_ok,
            "err": cur_err,
            "approx_rpm": rpm,
            "target_rpm": TARGET_RPM,
            "concurrency": CONCURRENCY,
            "avg_latency_sec": round(avg_lat, 3) if avg_lat else None,
            "model": MODEL,
        }
        tmp = STATS_PATH + ".tmp"
        with open(tmp, "w") as f:
            json.dump(payload, f)
        os.replace(tmp, STATS_PATH)

def main():
    if not KEY:
        print("missing CODEFLOW_API_KEY", file=sys.stderr)
        return 2
    threads = [threading.Thread(target=worker, daemon=True) for _ in range(CONCURRENCY)]
    threads.append(threading.Thread(target=reporter, daemon=True))
    for t in threads:
        t.start()
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        stop.set()
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
