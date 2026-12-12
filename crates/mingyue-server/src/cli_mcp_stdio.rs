//! Pure Rust concurrent `stdio ⇄ HTTP MCP` bridge (`mingyue mcp-stdio`):
//! - ~2MB RSS, zero console popup, Windows stripped-env auto-repair (`ensure_windows_env`), `no_proxy` loopback;
//! - Concurrent in-flight tool calls (`wait(agent)` never blocks parallel `observe` / `act` calls!);
//! - Automatic transparent re-handshake on HTTP `404` when Mingyue Hub restarts!

use mingyue_core::mcp::default_mcp_token_file;
use mingyue_core::util::{ensure_windows_env, read_json_file};
use parking_lot::RwLock;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;

/// Upper bound for one stdout line write. If the host stops draining our pipe, the line is
/// dropped (with a structured stderr log) instead of wedging the bridge forever.
const STDOUT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

struct BridgeState {
    mcp_file: PathBuf,
    url_override: Option<String>,
    full_tools: bool,
    http: Client,
    session_id: RwLock<Option<String>>,
    cached_init_params: RwLock<Value>,
    rehandshaking: AsyncMutex<()>,
    stdout_lock: Arc<tokio::sync::Mutex<()>>,
}

impl BridgeState {
    fn resolve_endpoint_and_token(&self) -> Result<(String, String), String> {
        let doc = read_json_file(&self.mcp_file);
        let tok = std::env::var("MINGYUE_MCP_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                doc.as_ref()
                    .and_then(|v| v.get("token"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .ok_or_else(|| {
                format!(
                    "未找到 MCP token（请先启动溟月中枢生成 {}）",
                    self.mcp_file.display()
                )
            })?;

        let mut url = self
            .url_override
            .clone()
            .or_else(|| {
                std::env::var("MINGYUE_MCP_URL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                doc.as_ref()
                    .and_then(|v| v.get("url"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "http://127.0.0.1:8787/mcp".to_string());

        if self.full_tools && !url.contains("tools=full") {
            if url.contains('?') {
                url.push_str("&tools=full");
            } else {
                url.push_str("?tools=full");
            }
        }
        Ok((url, tok))
    }

    async fn write_stdout_line(self: &Arc<Self>, val: &Value) {
        let t0 = std::time::Instant::now();
        let drop_reason = self.write_stdout_line_blocking(val);
        // Observability only: structured stderr log, never touches the stdout JSON-RPC protocol.
        let mut rec = json!({
            "bridge": "mcp-stdio",
            "dir": "out",
            "method": val.get("method").and_then(Value::as_str),
            "id": val.get("id"),
            "us": t0.elapsed().as_micros() as u64,
        });
        if let Some(r) = drop_reason {
            rec["dropped"] = json!(r);
        }
        eprintln!("{rec}");
    }

    /// Synchronous, guard-scoped write. The blocking `std::io` write runs on a dedicated thread
    /// holding the cross-thread stdout lock, so no lock guard ever crosses an `await` and the
    /// `tokio::spawn`ed callers stay `Send`. A host that stops draining stdout cannot wedge the
    /// bridge past [`STDOUT_WRITE_TIMEOUT`]; the line is then dropped and the reason logged.
    fn write_stdout_line_blocking(self: &Arc<Self>, val: &Value) -> Option<&'static str> {
        let line = match serde_json::to_string(val) {
            Ok(l) => l,
            Err(_) => return Some("encode_error"),
        };
        let mut buf = line.into_bytes();
        buf.push(b'\n');
        let (tx, rx) = std::sync::mpsc::channel();
        let this = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("mcp-stdio-writer".into())
            .spawn(move || {
                let _g = this.stdout_lock.blocking_lock();
                let mut out = io::stdout().lock();
                let res = out
                    .write_all(&buf)
                    .and_then(|_| out.flush())
                    .map_err(|e| if e.kind() == io::ErrorKind::BrokenPipe { "broken_pipe" } else { "io_error" });
                let _ = tx.send(res);
            });
        if handle.is_err() {
            return Some("spawn_error");
        }
        match rx.recv_timeout(STDOUT_WRITE_TIMEOUT) {
            Ok(Ok(())) => None,
            Ok(Err(reason)) => Some(reason),
            Err(_) => Some("write_timeout"),
        }
    }

    async fn post_once(
        &self,
        url: &str,
        token: &str,
        sid: Option<&str>,
        payload: &Value,
    ) -> Result<(u16, Option<String>, String), String> {
        let mut req = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {}", token.trim()));
        if let Some(s) = sid {
            req = req.header("Mcp-Session-Id", s);
        }
        let resp = req
            .json(payload)
            .send()
            .await
            .map_err(|e| format!("无法连接溟月中枢 ({url}): {e}"))?;
        let status = resp.status().as_u16();
        let new_sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let text = resp.text().await.unwrap_or_default();
        Ok((status, new_sid, text))
    }

    async fn rehandshake(&self, url: &str, token: &str, expired_sid: Option<&str>) -> Result<String, String> {
        let _guard = self.rehandshaking.lock().await;
        // If another concurrent task already refreshed `session_id`, reuse it!
        if let Some(cur) = self.session_id.read().clone() {
            if Some(cur.as_str()) != expired_sid {
                return Ok(cur);
            }
        }
        let init_params = self.cached_init_params.read().clone();
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": "reinit",
            "method": "initialize",
            "params": init_params,
        });
        let (st, sid_opt, raw) = self.post_once(url, token, None, &init_req).await?;
        if st != 200 {
            return Err(format!("自动重握手失败 HTTP {st}: {raw}"));
        }
        let sid = sid_opt.ok_or_else(|| "自动重握手未返回 Mcp-Session-Id".to_string())?;
        *self.session_id.write() = Some(sid.clone());
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let _ = self.post_once(url, token, Some(&sid), &notif).await;
        Ok(sid)
    }

    async fn forward_message(self: Arc<Self>, msg: Value) {
        let id_opt = msg.get("id").cloned();
        let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
        if is_init {
            if let Some(p) = msg.get("params") {
                *self.cached_init_params.write() = p.clone();
            }
        }

        let (url, token) = match self.resolve_endpoint_and_token() {
            Ok(pair) => pair,
            Err(e) => {
                if let Some(id) = id_opt {
                    self.write_stdout_line(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": e }
                    })).await;
                }
                return;
            }
        };

        let cur_sid = if is_init {
            None
        } else {
            self.session_id.read().clone()
        };

        let mut attempt_res = self.post_once(&url, &token, cur_sid.as_deref(), &msg).await;

        // Auto-rehandshake transparently on HTTP 404 (expired session across server restart)
        if let Ok((404, _, _)) = attempt_res {
            if !is_init {
                if let Ok(fresh_sid) = self.rehandshake(&url, &token, cur_sid.as_deref()).await {
                    attempt_res = self.post_once(&url, &token, Some(&fresh_sid), &msg).await;
                }
            }
        }

        match attempt_res {
            Ok((status, new_sid, raw_body)) => {
                if let Some(s) = new_sid {
                    *self.session_id.write() = Some(s);
                }
                if status == 202 || raw_body.trim().is_empty() {
                    return;
                }
                if let Ok(parsed) = serde_json::from_str::<Value>(&raw_body) {
                    self.write_stdout_line(&parsed).await;
                } else if let Some(id) = id_opt {
                    self.write_stdout_line(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32603,
                            "message": format!("HTTP {status}: {}", raw_body.chars().take(300).collect::<String>())
                        }
                    })).await;
                }
            }
            Err(err) => {
                if let Some(id) = id_opt {
                    self.write_stdout_line(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": err }
                    })).await;
                }
            }
        }
    }
}

pub async fn run_mcp_stdio(url_override: Option<String>, full_tools: bool) -> i32 {
    ensure_windows_env();
    // Bypass any system HTTP proxy for local 127.0.0.1 loopback
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(330))
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(8)
        .build()
        .unwrap_or_else(|_| Client::new());

    let state = Arc::new(BridgeState {
        mcp_file: default_mcp_token_file(),
        url_override,
        full_tools,
        http,
        session_id: RwLock::new(None),
        cached_init_params: RwLock::new(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "mingyue-mcp-stdio", "version": env!("CARGO_PKG_VERSION") }
        })),
        rehandshaking: AsyncMutex::new(()),
        stdout_lock: Arc::new(tokio::sync::Mutex::new(())),
    });

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut tasks = Vec::new();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            Arc::clone(&state).write_stdout_line(&json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": "Parse error" }
            })).await;
            continue;
        };

        // Keep `initialize` synchronous so `session_id` is established before subsequent lines fire
        let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
        if is_init {
            state.clone().forward_message(msg).await;
        } else {
            let st = state.clone();
            tasks.push(tokio::spawn(async move {
                st.forward_message(msg).await;
            }));
            tasks.retain(|h| !h.is_finished());
        }
    }

    for h in tasks {
        let _ = h.await;
    }
    0
}
