#!/usr/bin/env python3
"""Parallel CodeFlow chat/completions for real mingyue play + code iteration (no ping/pong)."""
from __future__ import annotations
import json, os, sys, time, threading, urllib.request, itertools, random
from collections import deque

BASE = os.environ.get("CODEFLOW_BASE_URL", "https://codeflow.sh/v1").rstrip("/")
MODEL = os.environ.get("CODEFLOW_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash")
KEY = os.environ.get("CODEFLOW_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
CONCURRENCY = int(os.environ.get("RPM_HAMMER_CONCURRENCY", "220"))
TARGET_RPM = float(os.environ.get("RPM_TARGET", "5000"))
STATS_PATH = os.environ.get("RPM_STATS_PATH", "/workspace/whale-town/.runtime/rpm-stats.json")
UA = os.environ.get("CODEFLOW_UA", "Mozilla/5.0 (compatible; whale-rpm-hammer/2.0)")
MAX_TOKENS = int(os.environ.get("RPM_MAX_TOKENS", "120"))

PROMPTS = [
  # play / command
  "你是溟月集团中枢。用不超过5条要点，给出下一轮农长优先动作（种/收/扩繁），假设基地在3,3，主粮短缺。",
  "你是溟月掌柜。列出本小时最高毛利应接的行商单筛选规则（价格、路费、库存），输出JSON字段：priority,max_price,avoid。",
  "你是溟月仓管。给仓库扩容与调拨优先级清单（3条），强调一产物一仓与现金保底。",
  "你是溟月厨长。设计今日三餐熟食品类轮换，避免挑食撞车，输出菜名列表。",
  "你是溟月采购。列出当前应采购的短缺种子/辅料及max_price上限建议（表格markdown简版）。",
  "你是溟月外交。起草一条对外合作私信模板（友好、不承诺、重大事先请示中枢），中文。",
  "你是溟月情报。给出中心集市侦察简报模板字段：listings,merchant_bids,road_subsidy。",
  "你是溟月总账。给风控红线检查清单（现金、地税、工单回执核验）5条。",
  # iteration / optimize
  "针对whale-town/mingyue-core的LLM调用，提出1个降低token的具体改动（文件级建议，勿写密钥）。",
  "提出1个提升工单lint/pre守卫命中率的小改动思路，强调零回归。",
  "为routines确定性层提1个减少无效HTTP的优化点。",
  "给dashboard设置页提1条可用性改进（OOBE或热配置）。",
  "为并行业务线抢锁/冲突设计1条调度规则（简短）。",
  "输出一条可直接给夺舍agent的MCP任务指令（farm线，只读侦察）。",
  "用JSON给出本轮set_lane_focus建议：farm,shop,cook 各一句重点。",
  "审查：observe与live模式切换时最容易踩的坑，列3条防护。",
]

lock = threading.Lock()
ok = 0
err = 0
lat = deque(maxlen=400)
window = deque()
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
    # light jitter so batches aren't identical
    if random.random() < 0.15:
        prompt = prompt + f"\n约束：回复尽量短，最多{MAX_TOKENS} tokens。"
    payload = {
        "model": MODEL,
        "messages": [
            {"role": "system", "content": "你是溟月中枢协作模型。只输出可执行、简短、中文结果。不要复述任务，不要寒暄。"},
            {"role": "user", "content": prompt},
        ],
        "max_tokens": MAX_TOKENS,
        "temperature": 0.3,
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
            body = r.read(8192)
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
            "mode": "useful-play-iterate",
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
