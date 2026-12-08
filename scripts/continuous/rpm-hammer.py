#!/usr/bin/env python3
"""Parallel CodeFlow chat/completions: useful play+iterate, no reasoning burn, prefer finish_reason=stop."""
from __future__ import annotations
import json, os, sys, time, threading, urllib.request, itertools, random
from collections import deque, Counter

BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = int(os.environ.get("RPM_HAMMER_CONCURRENCY", "220"))
TARGET_RPM = float(os.environ.get("RPM_TARGET", "5000"))
STATS_PATH = os.environ.get("RPM_STATS_PATH", "/workspace/whale-town/.runtime/rpm-stats.json")
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/2.1)")
MAX_TOKENS = int(os.environ.get("RPM_MAX_TOKENS", "96"))
# DeepSeek-V4 Flash burns reasoning into max_tokens; force none so content can finish with stop.
REASONING_EFFORT = os.environ.get("RPM_REASONING_EFFORT", "none")

PROMPTS = [
  "农长下一轮3条优先（种/收/扩），基地3,3主粮短缺。每条≤12字。",
  "行商接单筛选JSON：priority,max_price,avoid。各填短值。",
  "仓管扩容与调拨3条优先级，强调一产物一仓。每条≤12字。",
  "今日三餐熟食轮换3道菜名，避免生食。只列菜名。",
  "短缺种子/辅料采购表：品名|max_price，最多4行。",
  "对外合作私信模板1段（友好不承诺），≤60字。",
  "集市侦察字段：listings,merchant_bids,road_subsidy 各一句。",
  "风控红线5条：现金/地税/工单回执。每条≤10字。",
  "mingyue-core降token：给1个文件级改动建议，1句。",
  "提高工单lint命中率：1个小改动，1句。",
  "routines减少无效HTTP：1个优化点，1句。",
  "dashboard可用性：1条改进，1句。",
  "并行业务线抢锁：1条调度规则，1句。",
  "夺舍agent只读侦察farm：1条MCP任务指令。",
  "set_lane_focus JSON：farm/shop/cook 各一句。",
  "observe↔live切换防护：列3条，每条≤10字。",
]

lock = threading.Lock()
ok = 0
err = 0
lat = deque(maxlen=400)
window = deque()
finish_counts = Counter()
stop = threading.Event()
slot_lock = threading.Lock()
next_slot = time.time()
cycle = itertools.cycle(PROMPTS)

def schedule_slot():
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
    prompt = next(cycle)
    payload = {
        "model": MODEL,
        "messages": [
            {"role": "system", "content": "只输出最终答案。极短中文。不要思考过程，不要寒暄。"},
            {"role": "user", "content": prompt},
        ],
        "max_tokens": MAX_TOKENS,
        "temperature": 0.2,
        "reasoning_effort": REASONING_EFFORT,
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
            body = r.read()
            status = r.status
        dt = time.time() - t0
        fr = "unknown"
        try:
            j = json.loads(body)
            fr = (j.get("choices") or [{}])[0].get("finish_reason") or "unknown"
        except Exception:
            fr = "parse_err"
        with lock:
            if 200 <= status < 300:
                ok += 1
                lat.append(dt)
                window.append(time.time())
                finish_counts[fr] += 1
            else:
                err += 1
                finish_counts["http_"+str(status)] += 1
    except Exception:
        with lock:
            err += 1
            lat.append(time.time() - t0)
            finish_counts["exception"] += 1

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
            fr = dict(finish_counts)
            total_fr = sum(finish_counts.values()) or 1
            stop_share = finish_counts.get("stop", 0) / total_fr
            length_share = finish_counts.get("length", 0) / total_fr
        payload = {
            "ts": int(now),
            "ok": cur_ok,
            "err": cur_err,
            "approx_rpm": rpm,
            "target_rpm": TARGET_RPM,
            "concurrency": CONCURRENCY,
            "avg_latency_sec": round(avg_lat, 3) if avg_lat else None,
            "model": MODEL,
            "mode": "useful-play-iterate",
            "reasoning_effort": REASONING_EFFORT,
            "max_tokens": MAX_TOKENS,
            "finish_reason": fr,
            "finish_stop_share": round(stop_share, 4),
            "finish_length_share": round(length_share, 4),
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
