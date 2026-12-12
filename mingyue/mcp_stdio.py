#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""stdio ⇄ 溟月中枢 MCP（HTTP）转接：给只会 stdio 的 MCP 客户端用（Claude Desktop、Codex CLI、magpie 的 Library……）。

客户端配置：command = python，args = ["/path/to/whale-town/mingyue/mcp_stdio.py"]（或直接使用编译产物 mingyue mcp-stdio）
地址和 token 从 ~/.config/mingyue/mcp.json 读（溟月中枢每次启动都会写），也可以用环境变量
MINGYUE_MCP_URL / MINGYUE_MCP_TOKEN / MINGYUE_MCP_FILE 指定。只用标准库，单独一个文件就能跑。
中枢重启过（会话失效）时自动重新握手、重发，客户端感觉不到。
"""
from __future__ import annotations

import io
import json
import os
import sys
import threading


def _windows_env() -> None:
    """有的客户端起 MCP 服务时只给很少几个环境变量（老版 Codex、Claude Desktop……）：
    少了 SYSTEMROOT，Windows 的网络库加载失败（WinError 10106）；少了 USERPROFILE，找不到 ~/.config。"""
    if os.name != "nt":
        return
    try:
        import ctypes
        buf = ctypes.create_unicode_buffer(520)
        if not os.environ.get("SYSTEMROOT") and ctypes.windll.kernel32.GetWindowsDirectoryW(buf, 520):
            os.environ["SYSTEMROOT"] = buf.value
        if not os.environ.get("USERPROFILE") and ctypes.windll.shell32.SHGetFolderPathW(None, 0x28, None, 0, buf) == 0:
            if buf.value:                                              # 空路径会覆盖成 ""，让 ~/.config 解析失败
                os.environ["USERPROFILE"] = buf.value                  # 0x28 = CSIDL_PROFILE
    except Exception:  # noqa: BLE001 —— 补不上就照原样跑
        pass
    if not os.environ.get("SYSTEMROOT"):
        os.environ["SYSTEMROOT"] = os.environ.get("WINDIR") or r"C:\Windows"


_windows_env()                         # 要在 import urllib（会加载 socket）之前

import urllib.error  # noqa: E402
import urllib.request  # noqa: E402

OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))   # 本机/内网地址：不走系统代理


def conf():
    p = os.environ.get("MINGYUE_MCP_FILE") or os.path.join(os.path.expanduser("~"), ".config", "mingyue", "mcp.json")
    try:
        with io.open(p, encoding="utf-8-sig") as f:
            d = json.load(f)
    except (OSError, ValueError) as exc:
        # 读不到配置就回落到默认值；但要说一声，否则 "token 不对" 会被当成服务器问题排查。
        # 只能写 stderr：stdout 是 MCP 的 JSON-RPC 通道，掺一行字就废了。
        print(f"mingyue mcp-stdio: 读不了配置 {p}: {exc}", file=sys.stderr, flush=True)
        d = {}
    url = os.environ.get("MINGYUE_MCP_URL") or d.get("url") or "http://127.0.0.1:8787/mcp"
    if os.environ.get("MINGYUE_MCP_TOOLS") == "full" and "tools=full" not in url:
        url += ("&" if "?" in url else "?") + "tools=full"           # 每个内部工具单列（默认只给 6 个，省上下文）
    return url, os.environ.get("MINGYUE_MCP_TOKEN") or d.get("token") or ""


WRITE_LOCK = threading.Lock()


def write(obj) -> None:
    raw = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
    with WRITE_LOCK:
        sys.stdout.buffer.write(raw)
        sys.stdout.buffer.flush()


class Bridge:
    def __init__(self) -> None:
        self.session = None
        self.init_msg = None          # 客户端最初的 initialize：中枢重启后拿它重新握手
        self.lock = threading.Lock()  # 保护 session 读写与重握手互斥

    def _sid(self):
        with self.lock:
            return self.session

    def post(self, msg, sid_override=None):
        url, token = conf()
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "Authorization": f"Bearer {token}", "MCP-Protocol-Version": "2025-06-18"}
        sid = sid_override if sid_override is not None else self._sid()
        if sid:
            headers["Mcp-Session-Id"] = sid
        req = urllib.request.Request(url, data=json.dumps(msg, ensure_ascii=False).encode("utf-8"), headers=headers,
                                     method="POST")
        with OPENER.open(req, timeout=240) as r:
            new_sid = r.headers.get("Mcp-Session-Id")
            if new_sid:
                with self.lock:
                    self.session = new_sid
            body = r.read()
        return json.loads(body.decode("utf-8")) if body else None

    def rehandshake(self, stale_sid: str | None) -> None:
        with self.lock:
            if self.session != stale_sid and self.session is not None:
                return                # 别的并发线程已经重握好新会话了
            self.session = None
            init_msg = self.init_msg
        if init_msg:
            self.post(dict(init_msg, id="bridge-reinit"), sid_override="")
            self.post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def handle(self, msg):
        is_init = isinstance(msg, dict) and msg.get("method") == "initialize"
        if is_init:
            with self.lock:
                self.init_msg, self.session = msg, None
        try:
            used_sid = self._sid()
            try:
                return self.post(msg)
            except urllib.error.HTTPError as exc:
                if exc.code == 404 and used_sid and not is_init:
                    exc.close()
                    self.rehandshake(used_sid)               # 中枢重启过：会话失效，重新握手再发一次
                    return self.post(msg)
                raise
        except urllib.error.HTTPError as exc:
            try:
                detail = json.loads(exc.read().decode("utf-8")).get("error", {}).get("message")
            except (ValueError, AttributeError):
                detail = None
            finally:
                exc.close()
            text = detail or f"HTTP {exc.code}"
        except (urllib.error.URLError, OSError, ValueError) as exc:
            text = f"连不上溟月中枢（{conf()[0]}）：它在运行吗？{type(exc).__name__}: {exc}"
        if isinstance(msg, dict) and "id" in msg and msg.get("method"):
            return {"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": text}}
        return None


def main() -> None:
    bridge = Bridge()
    inflight: list[threading.Thread] = []

    def dispatch(msg) -> None:
        out = bridge.handle(msg)
        if out is not None:
            write(out)

    for line in io.TextIOWrapper(sys.stdin.buffer, encoding="utf-8"):
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            write({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}})
            continue
        method = msg.get("method") if isinstance(msg, dict) else None
        # initialize 与通知在主线程顺序跑完，其余工具调用并发执行，避免 wait() 阻塞别的子代理
        if method == "initialize" or (isinstance(method, str) and method.startswith("notifications/")):
            dispatch(msg)
        else:
            inflight = [t for t in inflight if t.is_alive()]
            t = threading.Thread(target=dispatch, args=(msg,), daemon=True)
            t.start()
            inflight.append(t)
    for t in inflight:
        t.join(timeout=65)


if __name__ == "__main__":
    main()
