//! Streamable HTTP MCP JSON-RPC 2.0 Server (`mcp.rs`):
//! - 6 compact possession tools (`list_agents`, `possess`, `observe`, `wait`, `act`, `release`)
//!   + `?tools=full` exposing all 40 `ToolRegistry` tools directly (46 tools total);
//! - **0.1ms instant wakeup** on `wait(agent)` via per-lane `Arc<tokio::sync::Notify>` (0.00% CPU during wait);
//! - **Hot-swap session & lease continuity**: pre-populates `Mcp-Session-Id` table from `possess_leases.json`
//!   and reuses `~/.config/mingyue/mcp.json` token;
//! - Constant-time Bearer token verification via `subtle::ConstantTimeEq`.

use crate::context::HubContext;
use crate::possess::PersistedMcpSession;
use crate::tools::{render_context, system_prompt_for, ToolRegistry, ToolScope};
use crate::util::{home_dir, now_sec, read_json_file};
use parking_lot::RwLock;
use rand::RngCore;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use wt_wo::atomic_write_private_str;

pub const SUPPORTED_MCP_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Default path for `~/.config/mingyue/mcp.json` (or `MINGYUE_MCP_FILE`).
pub fn default_mcp_token_file() -> PathBuf {
    if let Some(p) = std::env::var_os("MINGYUE_MCP_FILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir().join(".config").join("mingyue").join("mcp.json")
}

/// Reuse existing token from `path` if valid (`>= 16` bytes), or generate and persist a fresh 48-hex token.
/// The file is always written owner-only (`0600` on Unix), and legacy world-readable files are repaired.
pub fn ensure_mcp_token(mcp_url: &str, path: &Path) -> String {
    let existing = read_json_file(path);
    let existing_tok = existing
        .as_ref()
        .and_then(|v| v.get("token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.len() >= 16)
        .map(str::to_string);

    let token = existing_tok.unwrap_or_else(|| {
        let mut buf = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut buf);
        hex::encode(buf)
    });

    let old_url = existing
        .as_ref()
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    // Rewrite not only when the URL changed, but also to repair a legacy/world-readable
    // token file. The bearer token grants full MCP control, so it must stay owner-only.
    if !path.exists() || old_url != mcp_url || !token_file_is_private(path) {
        let doc = json!({
            "url": mcp_url,
            "token": token,
            "updated_at": now_sec(),
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_private_str(path, &txt);
        }
    }
    token
}

/// Return whether the token file is already owner-only on Unix (always true elsewhere).
fn token_file_is_private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        return std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o077 == 0)
            .unwrap_or(false);
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Constant-time `Authorization: Bearer <token>` check (`subtle::ConstantTimeEq`).
pub fn verify_bearer_token(expected: &str, auth_header: Option<&str>) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(raw) = auth_header else {
        return false;
    };
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
    else {
        return false;
    };
    let candidate = rest.trim().as_bytes();
    let exp_bytes = expected.as_bytes();
    if candidate.len() != exp_bytes.len() {
        return false;
    }
    candidate.ct_eq(exp_bytes).into()
}

#[derive(Debug, Clone)]
pub struct McpHttpOutcome {
    pub status: u16,
    pub session_id: Option<String>,
    pub body: Option<Value>,
}

pub struct McpServer {
    ctx: Arc<HubContext>,
    tools: Arc<ToolRegistry>,
    token: RwLock<String>,
    mcp_url: RwLock<String>,
    token_path: PathBuf,
    sessions: RwLock<HashMap<String, PersistedMcpSession>>,
}

impl McpServer {
    pub fn new(
        ctx: Arc<HubContext>,
        tools: Arc<ToolRegistry>,
        mcp_url: &str,
        token_path: PathBuf,
    ) -> Arc<Self> {
        let token = ensure_mcp_token(mcp_url, &token_path);
        let mut sessions = HashMap::new();
        for (sid, ps) in ctx.possess.restored_sessions() {
            sessions.insert(sid, ps);
        }
        Arc::new(Self {
            ctx,
            tools,
            token: RwLock::new(token),
            mcp_url: RwLock::new(mcp_url.to_string()),
            token_path,
            sessions: RwLock::new(sessions),
        })
    }

    pub fn token(&self) -> String {
        self.token.read().clone()
    }

    pub fn token_path(&self) -> &Path {
        &self.token_path
    }

    /// Update the advertised URL in `mcp.json` once ephemeral port `0` is bound.
    pub fn update_advertised_url(&self, mcp_url: &str) {
        *self.mcp_url.write() = mcp_url.to_string();
        let _ = ensure_mcp_token(mcp_url, &self.token_path);
    }

    /// Rotate the Bearer token on user request and persist atomically to `mcp.json`.
    pub fn rotate_token(&self) -> String {
        let mut buf = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut buf);
        let next_tok = hex::encode(buf);
        *self.token.write() = next_tok.clone();
        let url = self.mcp_url.read().clone();
        let doc = json!({
            "url": url,
            "token": next_tok,
            "updated_at": now_sec(),
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_private_str(&self.token_path, &txt);
        }
        self.ctx.dirty.bump_state();
        next_tok
    }

    pub fn sessions_count(&self) -> usize {
        self.sessions.read().len()
    }

    pub fn check_auth(&self, auth_header: Option<&str>) -> bool {
        let expected = self.token.read().clone();
        verify_bearer_token(&expected, auth_header)
    }

    /// Handle `DELETE /mcp`: closes `Mcp-Session-Id` and releases any lanes possessed by that session.
    pub fn handle_delete(&self, session_header: Option<&str>) -> McpHttpOutcome {
        let Some(sid) = session_header.map(str::trim).filter(|s| !s.is_empty()) else {
            return McpHttpOutcome {
                status: 400,
                session_id: None,
                body: Some(json!({"ok": false, "error": "missing Mcp-Session-Id"})),
            };
        };
        let existed = self.sessions.write().remove(sid).is_some();
        for lid in self.ctx.roster.lane_ids() {
            if let Some(h) = self.ctx.possess.holder(&lid) {
                if h.session == sid {
                    self.ctx
                        .possess
                        .release(&lid, Some(sid), "", "MCP 会话关闭");
                }
            }
        }
        self.ctx.possess.remove_session(sid);
        McpHttpOutcome {
            status: if existed { 200 } else { 404 },
            session_id: None,
            body: Some(json!({"ok": existed})),
        }
    }

    /// Handle `POST /mcp` (single JSON-RPC request/notification or batch array).
    pub async fn handle_post(
        &self,
        payload: Value,
        session_header: Option<&str>,
        query_full_tools: bool,
    ) -> McpHttpOutcome {
        match payload {
            Value::Array(items) => {
                if items.is_empty() {
                    return McpHttpOutcome {
                        status: 400,
                        session_id: None,
                        body: Some(rpc_error(Value::Null, -32600, "Empty batch")),
                    };
                }
                let mut cur_sid = session_header
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let mut responses = Vec::new();
                for item in items {
                    let out = self
                        .dispatch_one(item, cur_sid.as_deref(), query_full_tools)
                        .await;
                    if out.status == 404 {
                        return out;
                    }
                    if out.session_id.is_some() {
                        cur_sid = out.session_id;
                    }
                    if let Some(b) = out.body {
                        responses.push(b);
                    }
                }
                if responses.is_empty() {
                    McpHttpOutcome {
                        status: 202,
                        session_id: cur_sid,
                        body: None,
                    }
                } else {
                    McpHttpOutcome {
                        status: 200,
                        session_id: cur_sid,
                        body: Some(Value::Array(responses)),
                    }
                }
            }
            Value::Object(_) => {
                self.dispatch_one(payload, session_header, query_full_tools)
                    .await
            }
            _ => McpHttpOutcome {
                status: 400,
                session_id: None,
                body: Some(rpc_error(Value::Null, -32600, "Invalid JSON-RPC request")),
            },
        }
    }

    async fn dispatch_one(
        &self,
        req: Value,
        session_header: Option<&str>,
        query_full_tools: bool,
    ) -> McpHttpOutcome {
        let Some(obj) = req.as_object() else {
            return McpHttpOutcome {
                status: 400,
                session_id: None,
                body: Some(rpc_error(Value::Null, -32600, "Invalid Request")),
            };
        };

        let id_opt = obj.get("id").cloned();
        let is_notification = id_opt.is_none();
        let id = id_opt.unwrap_or(Value::Null);
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return McpHttpOutcome {
                status: 400,
                session_id: None,
                body: Some(rpc_error(id, -32600, "Missing method")),
            };
        };
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "initialize" {
            let client_info = params.get("clientInfo").and_then(Value::as_object);
            let client_name = client_info
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("mcp-client")
                .to_string();
            let client_ver = client_info
                .and_then(|c| c.get("version"))
                .and_then(Value::as_str)
                .unwrap_or("1.0")
                .to_string();
            let req_proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated_proto = if SUPPORTED_MCP_VERSIONS.contains(&req_proto) {
                req_proto
            } else {
                "2025-03-26"
            };

            let mut rnd = [0u8; 12];
            rand::thread_rng().fill_bytes(&mut rnd);
            let sid = format!("ms_{}", hex::encode(rnd));
            let now = now_sec();
            let sess = PersistedMcpSession {
                id: sid.clone(),
                client: client_name,
                version: client_ver,
                created: now,
                last: now,
                full: query_full_tools,
            };
            self.sessions.write().insert(sid.clone(), sess.clone());
            self.ctx.possess.register_session(sess);

            let org_name = self
                .ctx
                .org()
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("星港商会")
                .to_string();

            let result = json!({
                "protocolVersion": negotiated_proto,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "mingyue",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": format!(
                    "你是《鲸鲸小镇》「{org_name}」的外部协作代理。标准流程：1) list_agents 查看编制；2) possess 接管某条线（暂停该线内置大脑）；3) observe 读取本轮实况、岗位规则与工具表；4) act 调用该线工具下工单/发内线消息；5) 空闲待命时调用 wait(agent) 零轮询阻塞等待新事件或老板发话；6) 完工调用 release 交还。"
                )
            });

            return McpHttpOutcome {
                status: 200,
                session_id: Some(sid),
                body: Some(rpc_ok(id, result)),
            };
        }

        // Resolve and validate `Mcp-Session-Id`
        let (sid, sess_client, sess_full) =
            if let Some(hdr_sid) = session_header.map(str::trim).filter(|s| !s.is_empty()) {
                let mut g = self.sessions.write();
                let Some(s) = g.get_mut(hdr_sid) else {
                    return McpHttpOutcome {
                        status: 404,
                        session_id: None,
                        body: Some(rpc_error(
                            id,
                            -32001,
                            "Unknown or expired Mcp-Session-Id; please re-initialize",
                        )),
                    };
                };
                s.last = now_sec();
                (s.id.clone(), s.client.clone(), s.full || query_full_tools)
            } else {
                // Stateless fallback session when no `Mcp-Session-Id` header is provided
                let default_sid = "ms_stateless".to_string();
                let now = now_sec();
                let mut g = self.sessions.write();
                let entry = g
                    .entry(default_sid.clone())
                    .or_insert_with(|| PersistedMcpSession {
                        id: default_sid.clone(),
                        client: "mcp-cli".to_string(),
                        version: "1.0".to_string(),
                        created: now,
                        last: now,
                        full: query_full_tools,
                    });
                entry.last = now;
                (
                    entry.id.clone(),
                    entry.client.clone(),
                    entry.full || query_full_tools,
                )
            };

        if is_notification || method.starts_with("notifications/") {
            return McpHttpOutcome {
                status: 202,
                session_id: Some(sid),
                body: None,
            };
        }

        match method {
            "ping" => McpHttpOutcome {
                status: 200,
                session_id: Some(sid),
                body: Some(rpc_ok(id, json!({}))),
            },
            "resources/list" => McpHttpOutcome {
                status: 200,
                session_id: Some(sid),
                body: Some(rpc_ok(id, json!({"resources": []}))),
            },
            "prompts/list" => McpHttpOutcome {
                status: 200,
                session_id: Some(sid),
                body: Some(rpc_ok(id, json!({"prompts": []}))),
            },
            "tools/list" => {
                let list = self.build_tools_list(sess_full);
                McpHttpOutcome {
                    status: 200,
                    session_id: Some(sid),
                    body: Some(rpc_ok(id, json!({"tools": list}))),
                }
            }
            "tools/call" => {
                let res = self.handle_tool_call(&sid, &sess_client, &params).await;
                McpHttpOutcome {
                    status: 200,
                    session_id: Some(sid),
                    body: Some(match res {
                        Ok(val) => rpc_ok(id, val),
                        Err((code, msg)) => rpc_error(id, code, &msg),
                    }),
                }
            }
            other => McpHttpOutcome {
                status: 200,
                session_id: Some(sid),
                body: Some(rpc_error(id, -32601, &format!("Method not found: {other}"))),
            },
        }
    }

    fn build_tools_list(&self, full: bool) -> Vec<Value> {
        let mut out = vec![
            json!({
                "name": "list_agents",
                "description": "查看当前商会全部 agent 线（id、名称、职责、名下居民数、当前大脑/接管状态）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }),
            json!({
                "name": "possess",
                "description": "夺舍/接管指定 agent 线（如 hub / farm / shop / cook / store / buy / dip / intel）。接管期间该线内置大脑暂停，内线消息与告警转交给你。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "description": "要接管的线 ID（如 shop、farm、hub）" },
                        "note": { "type": "string", "description": "接管说明（显示在看板上）" },
                        "force": { "type": "boolean", "description": "若已被其他会话接管，是否强制抢回租约" },
                        "client_name": { "type": "string", "description": "可选：自定义外部客户端显示名称" }
                    },
                    "required": ["agent"]
                }
            }),
            json!({
                "name": "observe",
                "description": "读取已接管 agent 线的实况、新消息/事件、岗位规则或可用工具清单。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "description": "已接管的线 ID" },
                        "what": {
                            "type": "string",
                            "enum": ["brief", "full", "guide", "tools"],
                            "description": "brief=本轮增量事件+未读内线+核心状态；full=完整实况面板；guide=完整岗位规则与工单指南；tools=该线全部可调工具 schema"
                        },
                        "mark_read": {
                            "type": "boolean",
                            "description": "是否推进事件游标并将内线消息标为已读（默认 true；传 false 可无损偷看）"
                        }
                    },
                    "required": ["agent"]
                }
            }),
            json!({
                "name": "wait",
                "description": "零轮询阻塞等待该线出现新唤醒、内线消息、工单完成或告警（有动静 0.1ms 瞬时返回，超时返回 timeout=true）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "description": "已接管的线 ID" },
                        "timeout_sec": { "type": "number", "description": "最长等待秒数（0~300，默认 55）" }
                    },
                    "required": ["agent"]
                }
            }),
            json!({
                "name": "act",
                "description": "以已接管 agent 的身份调用其名下任意业务工具（如 submit_work_order、send_message、get_market、set_intent 等）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "description": "已接管的线 ID" },
                        "tool": { "type": "string", "description": "要调用的内部工具名（见 observe what=tools）" },
                        "args": { "type": "object", "description": "传给该工具的参数对象" },
                        "wait_sec": { "type": "number", "description": "若 tool=submit_work_order，可选同步等待工单执行完成的秒数（如 15）" }
                    },
                    "required": ["agent", "tool"]
                }
            }),
            json!({
                "name": "release",
                "description": "结束夺舍，将 agent 线交还给内置大脑，并可留下一句交接总结写入该线长期记忆。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "description": "要交还的线 ID" },
                        "summary": { "type": "string", "description": "交接备注（写入长期记忆与看板）" }
                    },
                    "required": ["agent"]
                }
            }),
        ];

        if full {
            for t in self.tools.all_tools() {
                let mut schema = t.parameters_schema();
                if let Some(sobj) = schema.as_object_mut() {
                    let props = sobj
                        .entry("properties")
                        .or_insert_with(|| json!({}))
                        .as_object_mut();
                    if let Some(p) = props {
                        p.entry("agent").or_insert_with(|| {
                            json!({
                                "type": "string",
                                "description": "执行该工具的已接管线 ID（如 shop / farm / hub）"
                            })
                        });
                    }
                    let req_arr = sobj
                        .entry("required")
                        .or_insert_with(|| json!([]))
                        .as_array_mut();
                    if let Some(r) = req_arr {
                        if !r.iter().any(|x| x.as_str() == Some("agent")) {
                            r.insert(0, json!("agent"));
                        }
                    }
                }
                let scope_tag = match t.scope() {
                    ToolScope::AllLanes => "全线",
                    ToolScope::LaneOnly => "业务线",
                    ToolScope::HubOnly => "仅中枢",
                };
                out.push(json!({
                    "name": t.name(),
                    "description": format!("[{scope_tag}] {}", t.description()),
                    "inputSchema": schema,
                }));
            }
        }
        out
    }

    async fn handle_tool_call(
        &self,
        sid: &str,
        sess_client: &str,
        params: &Value,
    ) -> Result<Value, (i32, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((-32602, "Missing tool name".to_string()));
        };
        // 缺省/`null` 视为无参数；显式传入非对象（数组/字符串/数字）则按 JSON-RPC
        // 规范返回 -32602，避免非法入参被静默吞成 `{}`。
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v) if v.is_object() => v.clone(),
            Some(_) => {
                return Err((-32602, "Invalid params: arguments must be an object".to_string()))
            }
        };

        let out = match name {
            "list_agents" => self.tool_list_agents(),
            "possess" => self.tool_possess(sid, sess_client, &args),
            "observe" => self.tool_observe(sid, &args),
            "wait" => self.tool_wait(sid, &args).await,
            "act" => self.tool_act(sid, sess_client, &args).await,
            "release" => self.tool_release(sid, &args),
            direct_tool => {
                if self.tools.get(direct_tool).is_none() {
                    return Err((-32602, format!("Unknown tool: {direct_tool}")));
                }
                let agent = args
                    .get("agent")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut inner_args = args.clone();
                if let Some(m) = inner_args.as_object_mut() {
                    m.remove("agent");
                }
                let wait_sec = inner_args
                    .get("wait_sec")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let synthetic = json!({
                    "agent": agent,
                    "tool": direct_tool,
                    "args": inner_args,
                    "wait_sec": wait_sec,
                });
                self.tool_act(sid, sess_client, &synthetic).await
            }
        };

        let is_err = out.get("ok").and_then(Value::as_bool) == Some(false)
            || out.get("error").is_some()
            || out.get("errors").is_some();
        let text = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".to_string());

        Ok(json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": out,
            "isError": is_err,
        }))
    }

    fn tool_list_agents(&self) -> Value {
        let possessed_map = self.ctx.possess.public();
        let mut agents = Vec::new();
        for lid in self.ctx.roster.lane_ids() {
            let Some(ln) = self.ctx.roster.lane_clone(&lid) else {
                continue;
            };
            let res_list = self.ctx.roster.lane_residents(&lid);
            let awake = res_list.iter().filter(|r| r.status == "awake").count();
            let slugs: Vec<String> = res_list.into_iter().map(|r| r.slug).collect();
            let st = self
                .ctx
                .roster
                .read()
                .brain_state
                .get(&lid)
                .cloned()
                .unwrap_or_default();
            agents.push(json!({
                "id": lid,
                "name": ln.get("name"),
                "brain": ln.get("brain"),
                "duty": ln.get("duty"),
                "residents": slugs,
                "awake_count": awake,
                "status": st.get("status"),
                "possessed_by": possessed_map.get(&lid).cloned().unwrap_or(Value::Null),
                "unread_messages": self.ctx.team.unread(&lid).len(),
            }));
        }
        json!({
            "ok": true,
            "mode": self.ctx.engine.mode(),
            "possess_allowed": self.ctx.possess.allowed(),
            "agents": agents,
        })
    }

    fn tool_possess(&self, sid: &str, sess_client: &str, args: &Value) -> Value {
        let lane = args
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let note = args.get("note").and_then(Value::as_str).unwrap_or("");
        let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
        let client_label = args
            .get("client_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(sess_client);

        let mut res = self.ctx.possess.take(lane, sid, client_label, note, force);
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            if let Some(obj) = res.as_object_mut() {
                obj.insert("agent".into(), json!(lane));
                obj.insert("name".into(), json!(self.ctx.roster.lane_name(lane)));
                obj.insert("mode".into(), json!(self.ctx.engine.mode()));
                obj.insert(
                    "residents".into(),
                    json!(self
                        .ctx
                        .roster
                        .lane_residents(lane)
                        .into_iter()
                        .map(|r| r.public(false))
                        .collect::<Vec<_>>()),
                );
                obj.insert("unread".into(), json!(self.ctx.team.unread(lane)));
                obj.insert(
                    "tools".into(),
                    json!(self
                        .tools
                        .tools_for_lane(lane)
                        .into_iter()
                        .map(|t| t.name().to_string())
                        .collect::<Vec<_>>()),
                );
                obj.insert(
                    "quick_reference".into(),
                    json!({
                        "submit_work_order": {
                            "required": ["acct", "why", "budget", "pre", "do", "post"],
                            "optional": ["wait_sec", "dry_run", "deadline_min"],
                            "example": {
                                "acct": "my01",
                                "why": "交 lst_xxx / mrc_xxx / tape:plan",
                                "budget": {"coins": 0, "toll": 0, "moves": 0},
                                "pre": ["me.block == \"3,3\""],
                                "do": [{"eat": {"food": "FIELD_BREAD", "qty": 1}}],
                                "post": ["delta(me.hunger) > 0"],
                                "wait_sec": 15,
                                "dry_run": false
                            }
                        },
                        "auto_exam": {
                            "required": ["acct", "kind"],
                            "kinds": ["gather", "merchant", "skill"],
                            "optional": {"difficulty": "normal|hard", "skill_id": "cook_basic|cook_advanced|...", "src": "A:X,Y:gx,gy", "submit_crops": ["POTATO"]}
                        },
                        "common_verb_params": {
                            "eat": {"food": "FRUIT|ROASTED_POTATO|FIELD_BREAD|CORN_CAKE|HEARTY_STEW|VOYAGER_BENTO", "tier": "NORMAL|FINE|RARE", "qty": 1, "src": "optional warehouse grid"},
                            "fill": {"listing": "lst_xxx", "max_price": 100, "min_price": 0, "expected_qty": 10},
                            "gather_batch_start": {"batch_count": "10..=60", "difficulty": "normal|hard"},
                            "expedition_craft": {"recipe": "VOYAGE_KIT|WHALE_LURE|GOLDEN_LURE", "qty": 1, "flower": "LAVENDER|TULIP|ROSE", "src": "optional warehouse grid"},
                            "transfer_item": {"to": "peer_slug", "item": "itm_xxx (道具不占 weight，post 可传 [] 或 items[\"itm_xxx\"] == null)"},
                            "unequip": {"slot": "vehicle|backpack|farm_tool|cookware|outfit"}
                        }
                    }),
                );
            }
        }
        res
    }

    fn tool_observe(&self, sid: &str, args: &Value) -> Value {
        let lane = args
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if let Some(err) = self.ctx.possess.check(lane, sid) {
            return json!({"ok": false, "error": err});
        }
        let what = args.get("what").and_then(Value::as_str).unwrap_or("brief");
        let mark_read = args
            .get("mark_read")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        match what {
            "guide" => json!({
                "ok": true,
                "agent": lane,
                "system_prompt": system_prompt_for(&self.ctx, lane),
            }),
            "tools" => {
                let list: Vec<Value> = self
                    .tools
                    .tools_for_lane(lane)
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name(),
                            "description": t.description(),
                            "read_only": t.is_read_only(),
                            "parameters": t.parameters_schema(),
                        })
                    })
                    .collect();
                json!({
                    "ok": true,
                    "agent": lane,
                    "count": list.len(),
                    "tools": list,
                })
            }
            "full" => {
                let wakes = self.ctx.possess.take_wakes(lane, mark_read);
                let events = self.ctx.possess.events_since(lane, 40, mark_read);
                let unread = self.ctx.team.unread(lane);
                if mark_read {
                    if let Some(max_id) = unread
                        .iter()
                        .filter_map(|m| m.get("id").and_then(Value::as_u64))
                        .max()
                    {
                        self.ctx.team.mark_read(lane, max_id);
                    }
                }
                json!({
                    "ok": true,
                    "agent": lane,
                    "mode": self.ctx.engine.mode(),
                    "wakes": wakes,
                    "events": events,
                    "unread": unread,
                    "context": render_context(&self.ctx, lane, ""),
                })
            }
            _ => {
                // `"brief"`
                let wakes = self.ctx.possess.take_wakes(lane, mark_read);
                let events = self.ctx.possess.events_since(lane, 30, mark_read);
                let unread = self.ctx.team.unread(lane);
                if mark_read {
                    if let Some(max_id) = unread
                        .iter()
                        .filter_map(|m| m.get("id").and_then(Value::as_u64))
                        .max()
                    {
                        self.ctx.team.mark_read(lane, max_id);
                    }
                }
                let residents: Vec<Value> = self
                    .ctx
                    .roster
                    .lane_residents(lane)
                    .into_iter()
                    .map(|r| r.public(false))
                    .collect();
                let focus = self.ctx.roster.read().focus.get(lane).cloned();
                json!({
                    "ok": true,
                    "agent": lane,
                    "mode": self.ctx.engine.mode(),
                    "focus": focus,
                    "wakes": wakes,
                    "events": events,
                    "unread": unread,
                    "residents": residents,
                })
            }
        }
    }

    async fn tool_wait(&self, sid: &str, args: &Value) -> Value {
        let lane = args
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if let Some(err) = self.ctx.possess.check(&lane, sid) {
            return json!({"ok": false, "error": err});
        }

        let timeout_sec = args
            .get("timeout_sec")
            .and_then(Value::as_f64)
            .unwrap_or(55.0)
            .clamp(0.0, 300.0);

        let start = tokio::time::Instant::now();
        let deadline = start + Duration::from_secs_f64(timeout_sec);
        let notify = self.ctx.possess.lane_notify(&lane);

        loop {
            // Register notification interest BEFORE checking condition to guarantee zero lost wakeups!
            let notified = notify.notified();

            if self.ctx.possess.check(&lane, sid).is_some() {
                return json!({
                    "ok": false,
                    "released": true,
                    "error": "等待期间租约已被收回或释放"
                });
            }

            let has_unread = !self.ctx.team.unread(&lane).is_empty();
            if has_unread || self.ctx.possess.has_news(&lane) {
                let wakes = self.ctx.possess.take_wakes(&lane, true);
                let events = self.ctx.possess.events_since(&lane, 30, true);
                let unread = self.ctx.team.unread(&lane);
                if let Some(max_id) = unread
                    .iter()
                    .filter_map(|m| m.get("id").and_then(Value::as_u64))
                    .max()
                {
                    self.ctx.team.mark_read(&lane, max_id);
                }
                return json!({
                    "ok": true,
                    "timeout": false,
                    "waited_ms": start.elapsed().as_millis() as u64,
                    "wakes": wakes,
                    "events": events,
                    "unread": unread,
                });
            }

            let now_inst = tokio::time::Instant::now();
            if now_inst >= deadline {
                return json!({
                    "ok": true,
                    "timeout": true,
                    "waited_ms": start.elapsed().as_millis() as u64,
                    "wakes": [],
                    "events": [],
                    "unread": [],
                });
            }

            let rem = deadline - now_inst;
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(rem) => {}
            }
        }
    }

    async fn tool_act(&self, sid: &str, sess_client: &str, args: &Value) -> Value {
        let lane = args
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if let Some(err) = self.ctx.possess.check(&lane, sid) {
            return json!({"ok": false, "error": err});
        }
        let tool_name = args
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if tool_name.is_empty() {
            return json!({"ok": false, "error": "缺少 tool 名称"});
        }
        let mut tool_args = args
            .get("args")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));

        let wait_sec = args
            .get("wait_sec")
            .and_then(Value::as_f64)
            .or_else(|| tool_args.get("wait_sec").and_then(Value::as_f64))
            .unwrap_or(0.0)
            .clamp(0.0, 180.0);
        if let Some(m) = tool_args.as_object_mut() {
            m.remove("wait_sec");
        }

        let holder_client = self
            .ctx
            .possess
            .holder(&lane)
            .map(|h| h.client)
            .unwrap_or_else(|| sess_client.to_string());
        let actor = format!("外部·{holder_client}");

        let mut res = self
            .tools
            .call(&self.ctx, &lane, &tool_name, tool_args, &actor)
            .await;
        self.ctx.possess.counted(&lane);

        // Optional synchronous work-order completion wait (`wait_sec > 0`)
        if tool_name == "submit_work_order"
            && wait_sec > 0.0
            && res.get("ok").and_then(Value::as_bool) == Some(true)
        {
            if let Some(wid) = res.get("wo_id").and_then(Value::as_str).map(str::to_string) {
                if let Some(done) = self.ctx.engine.wait(&wid, wait_sec).await {
                    let rc_opt = done.receipt.as_ref();
                    let steps_json: Vec<Value> = rc_opt
                        .map(|rc| {
                            rc.steps
                                .iter()
                                .map(|s| {
                                    json!({
                                        "verb": s.verb,
                                        "ok": s.ok,
                                        "error_code": s.error_code,
                                        "response": s.response,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert(
                            "execution".into(),
                            json!({
                                "verdict": done.verdict.as_str(),
                                "detail": done.detail,
                                "deltas": rc_opt.and_then(|r| r.deltas.clone()),
                                "budget_used": rc_opt.and_then(|r| r.budget_used.clone()),
                                "steps": steps_json,
                            }),
                        );
                    }
                } else if let Some(obj) = res.as_object_mut() {
                    obj.insert(
                        "execution".into(),
                        json!({"timeout": true, "note": format!("等待 {wait_sec}s 仍未执行完，可稍后 observe 查看")}),
                    );
                }
            }
        }

        res
    }

    fn tool_release(&self, sid: &str, args: &Value) -> Value {
        let lane = args
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let summary = args.get("summary").and_then(Value::as_str).unwrap_or("");
        let res = self.ctx.possess.release(lane, Some(sid), summary, "");
        if res.get("ok").and_then(Value::as_bool) == Some(true) && !summary.trim().is_empty() {
            self.ctx
                .memory
                .add_conclusion_sync(lane, &format!("（外部接管交接）{}", summary.trim()));
        }
        res
    }
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    let mut err = Map::new();
    err.insert("code".into(), json!(code));
    err.insert("message".into(), json!(message));
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": err,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_token_file_is_owner_only_and_reused() {
        let dir = std::env::temp_dir().join(format!(
            "mingyue_mcp_token_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("mcp.json");
        let url = "http://127.0.0.1:8787/mcp";

        let token = ensure_mcp_token(url, &path);
        assert!(token.len() >= 16);
        assert_eq!(read_json_file(&path).unwrap()["token"], json!(token));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "MCP bearer token must be owner-only");

            // A legacy 0644 file with an unchanged URL must be repaired without rotating the token.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let reused = ensure_mcp_token(url, &path);
            assert_eq!(reused, token);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "legacy token file must be re-secured");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
