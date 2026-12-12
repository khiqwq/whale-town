#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""命令行 MCP 客户端：给多子代理并发夺舍溟月内部 agent 用（纯标准库，走真实 /mcp JSON-RPC 会话）。

每个 `--as <agent>` 维护独立的 MCP 会话（保存在 state/mingyue/mcp_sessions/<agent>.json），
看板上各子代理独立显示名字、独立鉴权，互不串线；支持 `--stdin` / `--file` 传入 JSON 参数，免除 PowerShell 转义烦恼。

用法示例：
  python -m mingyue.mcp_cli list
  python -m mingyue.mcp_cli --as farm possess --note "子代理·农长夺舍实盘耕作"
  python -m mingyue.mcp_cli --as farm observe
  python -m mingyue.mcp_cli --as farm act get_market '{"block":"6,4"}'
  @'
  {"acct":"mfarm","why":"...","budget":{"coins":0,"toll":0,"moves":0},"pre":[],"do":[...],"post":[...]}
  '@ | python -m mingyue.mcp_cli --as farm act submit_work_order --stdin
  python -m mingyue.mcp_cli --as farm wait --timeout 20
  python -m mingyue.mcp_cli --as farm release --summary "本轮完成扩繁与播种..."
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Dict, Optional, Tuple

from .mcp_stdio import OPENER, conf

REPO = Path(__file__).resolve().parent.parent
SESS_DIR = REPO / "state" / "mingyue" / "mcp_sessions"

LANE_CN = {
    "hub": "中枢", "farm": "农长", "store": "仓管", "shop": "掌柜", "cook": "厨长",
    "buy": "采购", "dip": "外交", "intel": "情报", "ledger": "总账", "park": "停放",
}


def _reconfigure_utf8() -> None:
    for s in (sys.stdout, sys.stderr):
        try:
            s.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
        except Exception:  # noqa: BLE001
            pass


def _safe_key(name: str) -> str:
    return re.sub(r"[^A-Za-z0-9_\-\u4e00-\u9fff]+", "_", name.strip())[:48] or "default"


def _sess_path(key: str) -> Path:
    base = Path(os.environ.get("MINGYUE_MCP_SESS_DIR") or SESS_DIR)
    base.mkdir(parents=True, exist_ok=True)
    return base / f"{_safe_key(key)}.json"


def _load_sess(key: str, url: str) -> Optional[str]:
    p = _sess_path(key)
    try:
        d = json.loads(p.read_text(encoding="utf-8"))
        if isinstance(d, dict) and d.get("url") == url and isinstance(d.get("session"), str):
            return d["session"]
    except (OSError, ValueError):
        pass
    return None


def _save_sess(key: str, url: str, sid: str, client: str) -> None:
    p = _sess_path(key)
    p.write_text(json.dumps({"url": url, "session": sid, "client": client, "updated_at": time.time()},
                            ensure_ascii=False, indent=2), encoding="utf-8")


class McpClient:
    def __init__(self, key: str, client_name: str):
        self.key = key
        self.client_name = client_name
        self.url, self.token = conf()
        self.session = _load_sess(key, self.url)

    def _raw_post(self, payload: Dict[str, Any], sid: Optional[str]) -> Tuple[int, Optional[str], Any]:
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "Authorization": f"Bearer {self.token}",
            "MCP-Protocol-Version": "2025-06-18",
        }
        if sid:
            headers["Mcp-Session-Id"] = sid
        req = urllib.request.Request(self.url, data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
                                     headers=headers, method="POST")
        try:
            with OPENER.open(req, timeout=240) as resp:
                raw = resp.read()
                return resp.status, resp.headers.get("Mcp-Session-Id"), (json.loads(raw.decode("utf-8")) if raw else None)
        except urllib.error.HTTPError as exc:
            try:
                raw = exc.read()
            finally:
                exc.close()
            return exc.code, None, (json.loads(raw.decode("utf-8")) if raw else None)

    def ensure_session(self, force: bool = False) -> str:
        if self.session and not force:
            return self.session
        st, sid, body = self._raw_post({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": self.client_name, "title": self.client_name, "version": "1.0"}},
        }, None)
        if st != 200 or not sid:
            raise RuntimeError(f"MCP initialize 失败 (HTTP {st}): {body}")
        self._raw_post({"jsonrpc": "2.0", "method": "notifications/initialized"}, sid)
        self.session = sid
        _save_sess(self.key, self.url, sid, self.client_name)
        return sid

    def call_tool(self, name: str, arguments: Dict[str, Any]) -> Dict[str, Any]:
        sid = self.ensure_session()
        msg = {"jsonrpc": "2.0", "id": int(time.time() * 1000) % 1000000, "method": "tools/call",
               "params": {"name": name, "arguments": arguments}}
        st, _, body = self._raw_post(msg, sid)
        if st == 404:
            sid = self.ensure_session(force=True)
            st, _, body = self._raw_post(msg, sid)
        if st != 200 or not isinstance(body, dict):
            raise RuntimeError(f"MCP 调用 {name} 失败 (HTTP {st}): {body}")
        if "error" in body:
            raise RuntimeError(f"MCP JSON-RPC 错误: {body['error']}")
        return body.get("result") or {}


def _read_json_arg(inline: Optional[str], from_stdin: bool, from_file: Optional[str]) -> Dict[str, Any]:
    raw = ""
    source = "inline"
    if from_file:
        raw = Path(from_file).read_text(encoding="utf-8-sig")
        source = f"file {from_file}"
    elif from_stdin:
        raw = io_stdin_utf8()
        source = "stdin"
    elif inline:
        raw = inline
    raw = raw.strip()
    if not raw:
        return {}
    try:
        obj = json.loads(raw)
    except json.JSONDecodeError as exc:
        snippet = raw[:200] + ("..." if len(raw) > 200 else "")
        raise ValueError(
            f"工具参数不是合法 JSON（来源 {source}，第 {exc.lineno} 行第 {exc.colno} 列）：{exc.msg}；原文：{snippet}"
        ) from exc
    if not isinstance(obj, dict):
        raise ValueError("工具参数必须是 JSON 对象 {...}")
    return obj


def io_stdin_utf8() -> str:
    return sys.stdin.buffer.read().decode("utf-8-sig", errors="replace")


def main(argv: Optional[list] = None) -> int:
    _reconfigure_utf8()
    ap = argparse.ArgumentParser(prog="python -m mingyue.mcp_cli", description="溟月中枢 MCP 命令行夺舍工具")
    ap.add_argument("--as", dest="agent", default="", help="目标内部 agent id（如 hub/farm/store/shop/cook/buy/dip/intel/ledger）")
    ap.add_argument("--client", default="", help="自定义客户端显示名（默认：子代理·<中文名>）")
    sub = ap.add_subparsers(dest="cmd", required=True)

    sub.add_parser("list", help="列出所有内部 agent 状态")

    p_pos = sub.add_parser("possess", help="夺舍接管目标 agent")
    p_pos.add_argument("--note", default="", help="接管说明")
    p_pos.add_argument("--force", action="store_true", help="已被别人接管时强行接管")
    p_pos.add_argument("--no-brief", action="store_true", help="不输出完整规则与实况")

    p_obs = sub.add_parser("observe", help="查看目标 agent 最新实况与新事件")
    p_obs.add_argument("--peek", action="store_true", help="不把未读内线标为已读")

    p_wait = sub.add_parser("wait", help="等待新唤醒/内线/工单结果")
    p_wait.add_argument("--timeout", type=int, default=20, help="最长等待秒数（1~55）")

    p_act = sub.add_parser("act", help="以被接管 agent 身份调用其内部工具")
    p_act.add_argument("tool", help="工具名（如 submit_work_order / send_message / get_market / get_resident / set_intent）")
    p_act.add_argument("args_json", nargs="?", default="", help="JSON 参数字符串")
    p_act.add_argument("--stdin", action="store_true", help="从标准输入读取 JSON 参数（推荐在 PowerShell 下传复杂工单）")
    p_act.add_argument("--file", default="", help="从文件读取 JSON 参数")

    p_rel = sub.add_parser("release", help="交还目标 agent 并写入长期记忆")
    p_rel.add_argument("--summary", default="", help="交还总结（写入该 agent 长期记忆）")

    args = ap.parse_args(argv)
    agent = (args.agent or "").strip()
    if args.cmd != "list" and not agent:
        ap.error(f"命令 {args.cmd} 需要指定 --as <agent>（例如 --as farm）")

    cn = LANE_CN.get(agent, agent or "总控")
    client_name = (args.client or "").strip() or f"子代理·{cn}"
    key = agent or "inspector"
    cli = McpClient(key, client_name)

    try:
        if args.cmd == "list":
            res = cli.call_tool("list_agents", {})
        elif args.cmd == "possess":
            res = cli.call_tool("possess", {
                "agent": agent, "client": client_name, "note": args.note,
                "force": bool(args.force), "brief": not args.no_brief,
            })
        elif args.cmd == "observe":
            res = cli.call_tool("observe", {"agent": agent, "mark_read": not args.peek})
        elif args.cmd == "wait":
            res = cli.call_tool("wait", {"agent": agent, "timeout_sec": args.timeout})
        elif args.cmd == "act":
            t_args = _read_json_arg(args.args_json, args.stdin, args.file or None)
            res = cli.call_tool("act", {"agent": agent, "tool": args.tool, "args": t_args})
        elif args.cmd == "release":
            res = cli.call_tool("release", {"agent": agent, "summary": args.summary})
        else:
            ap.error(f"未知子命令 {args.cmd}")
            return 2
    except Exception as exc:  # noqa: BLE001
        print(f"[MCP ERROR] {exc}", file=sys.stderr)
        return 1

    for item in res.get("content") or []:
        if item.get("type") == "text":
            print(item.get("text", ""))
    return 1 if res.get("isError") else 0


if __name__ == "__main__":
    sys.exit(main())
