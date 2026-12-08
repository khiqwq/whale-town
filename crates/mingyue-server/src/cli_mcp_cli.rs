//! Command-line MCP possession client (`mingyue mcp-cli [--as <lane>] <list|possess|observe|wait|act|release>`).

use clap::Subcommand;
use mingyue_core::mcp::default_mcp_token_file;
use mingyue_core::util::{ensure_windows_env, home_dir, read_json_file};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use wt_wo::atomic_write_str;

#[derive(Debug, Subcommand, Clone)]
pub enum McpCliAction {
    /// 查看全部可接管的 agent 线与实时状态
    List,
    /// 接管/夺舍某条线
    Possess {
        /// 接管备注（展示在看板上）
        #[arg(long, default_value = "CLI 接管")]
        note: String,
        /// 若已被其他会话接管，强制抢回
        #[arg(long)]
        force: bool,
        /// 客户端显示名称
        #[arg(long, default_value = "mingyue-cli")]
        client: String,
    },
    /// 读取已接管线的实况/规则/工具表
    Observe {
        /// brief | full | guide | tools
        #[arg(default_value = "brief")]
        what: String,
        /// 偷看模式：不推进事件游标、不标已读
        #[arg(long)]
        peek: bool,
    },
    /// 零轮询阻塞等待新事件或内线消息
    Wait {
        /// 最长等待秒数
        #[arg(long, default_value_t = 55.0)]
        timeout: f64,
    },
    /// 调用已接管线名下工具（如 submit_work_order、send_message）
    Act {
        /// 工具名称
        tool: String,
        /// JSON 参数对象（如 '{"to":"boss","text":"收到"}'）
        #[arg(default_value = "{}")]
        args_json: String,
        /// 若提交工单，可选同步等待执行完成的秒数
        #[arg(long, default_value_t = 0.0)]
        wait_sec: f64,
    },
    /// 结束接管交还给内置大脑
    Release {
        /// 交接总结（写入长期记忆）
        #[arg(default_value = "")]
        summary: String,
    },
}

fn session_cache_file() -> PathBuf {
    if let Some(p) = std::env::var_os("MINGYUE_MCP_CLI_SESSION").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir()
        .join(".config")
        .join("mingyue")
        .join("mcp_cli_session.json")
}

pub async fn run_mcp_cli(
    lane_opt: Option<String>,
    url_override: Option<String>,
    action: McpCliAction,
) -> i32 {
    ensure_windows_env();
    let mcp_file = default_mcp_token_file();
    let cfg_doc = read_json_file(&mcp_file);

    let url = url_override
        .or_else(|| {
            std::env::var("MINGYUE_MCP_URL")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            cfg_doc
                .as_ref()
                .and_then(|v| v.get("url"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "http://127.0.0.1:8787/mcp".to_string());

    let Some(token) = std::env::var("MINGYUE_MCP_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg_doc
                .as_ref()
                .and_then(|v| v.get("token"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    else {
        eprintln!(
            "error: 找不到 MCP token（请先运行 mingyue 启动中枢以生成 {}）",
            mcp_file.display()
        );
        return 2;
    };

    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(320))
        .build()
        .unwrap_or_else(|_| Client::new());

    let sess_file = session_cache_file();
    let mut saved_sid = read_json_file(&sess_file).and_then(|v| {
        (v.get("url").and_then(Value::as_str) == Some(url.as_str()))
            .then(|| {
                v.get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .flatten()
    });

    let require_lane = |act_name: &str| -> Result<String, i32> {
        lane_opt
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                eprintln!("error: `{act_name}` 需要通过 `--as <lane>` 指定线 ID（如 `--as shop`）");
                2
            })
    };

    let (tool_name, tool_args) = match action {
        McpCliAction::List => ("list_agents", json!({})),
        McpCliAction::Possess {
            note,
            force,
            client,
        } => {
            let Ok(lane) = require_lane("possess") else {
                return 2;
            };
            (
                "possess",
                json!({
                    "agent": lane,
                    "note": note,
                    "force": force,
                    "client_name": client,
                }),
            )
        }
        McpCliAction::Observe { what, peek } => {
            let Ok(lane) = require_lane("observe") else {
                return 2;
            };
            (
                "observe",
                json!({
                    "agent": lane,
                    "what": what,
                    "mark_read": !peek,
                }),
            )
        }
        McpCliAction::Wait { timeout } => {
            let Ok(lane) = require_lane("wait") else {
                return 2;
            };
            (
                "wait",
                json!({
                    "agent": lane,
                    "timeout_sec": timeout,
                }),
            )
        }
        McpCliAction::Act {
            tool,
            args_json,
            wait_sec,
        } => {
            let Ok(lane) = require_lane("act") else {
                return 2;
            };
            let parsed_args: Value = match serde_json::from_str(&args_json) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: args_json 不是合法的 JSON 对象: {e}");
                    return 2;
                }
            };
            (
                "act",
                json!({
                    "agent": lane,
                    "tool": tool,
                    "args": parsed_args,
                    "wait_sec": wait_sec,
                }),
            )
        }
        McpCliAction::Release { summary } => {
            let Ok(lane) = require_lane("release") else {
                return 2;
            };
            (
                "release",
                json!({
                    "agent": lane,
                    "summary": summary,
                }),
            )
        }
    };

    for attempt in 0..2 {
        if saved_sid.is_none() {
            match initialize_cli_session(&http, &url, &token).await {
                Ok(sid) => {
                    let _ = atomic_write_str(
                        &sess_file,
                        &serde_json::to_string_pretty(&json!({"url": url, "session_id": sid}))
                            .unwrap_or_default(),
                    );
                    saved_sid = Some(sid);
                }
                Err(e) => {
                    eprintln!("error: MCP 初始化失败: {e}");
                    return 1;
                }
            }
        }

        let sid = saved_sid.as_deref().unwrap_or("");
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": tool_args,
            }
        });

        let resp = match http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
            .header("Mcp-Session-Id", sid)
            .json(&call_body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error: 请求 {url} 失败: {e}");
                return 1;
            }
        };

        if resp.status().as_u16() == 404 && attempt == 0 {
            saved_sid = None;
            continue;
        }

        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let Ok(rpc) = serde_json::from_str::<Value>(&text) else {
            eprintln!("HTTP {status}: {text}");
            return 1;
        };

        if let Some(err) = rpc.get("error") {
            eprintln!("{}", serde_json::to_string_pretty(err).unwrap_or_default());
            return 1;
        }

        let result = rpc.get("result").cloned().unwrap_or(Value::Null);
        let structured = result
            .get("structuredContent")
            .cloned()
            .unwrap_or_else(|| result.clone());
        let is_err = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        println!(
            "{}",
            serde_json::to_string_pretty(&structured).unwrap_or_default()
        );
        return if is_err { 1 } else { 0 };
    }

    1
}

async fn initialize_cli_session(http: &Client, url: &str, token: &str) -> Result<String, String> {
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": "init",
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "mingyue-cli", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let resp = http
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
        .json(&init_req)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        let st = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("HTTP {st}: {txt}"));
    }

    let sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "响应缺少 Mcp-Session-Id".to_string())?;

    let notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let _ = http
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
        .header("Mcp-Session-Id", &sid)
        .json(&notif)
        .send()
        .await;

    Ok(sid)
}
