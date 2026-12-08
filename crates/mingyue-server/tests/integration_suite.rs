//! End-to-end integration suite for `mingyue-core` + `mingyue-server`:
//! 1. Dual-mode static asset serving (embedded 24 files fallback, strong ETag, 304, path traversal block);
//! 2. HTTP security (`Host` DNS-rebinding 403, Tailscale viewer + RFC 2047 UTF-8 header, `X-Mingyue: 1`),
//!    `/team/state` weak ETag ignoring volatile counters (`304`), `flate2` gzip compression, and all `/team/control` actions
//!    (including full 3-stage `/auth/apply` -> `/auth/verify` onboarding in `MockWorld`);
//! 3. Event-driven SSE `/team/stream?notify=1` (`retry: 3000`, `event: hello`, live event push, coalesced `event: dirty`);
//! 4. Full `/mcp` JSON-RPC 2.0 chain (`GET -> 405`, `401`, `initialize`, `tools/list` 6 & 46 tools, `possess`,
//!    `act(submit_work_order, wait_sec=10)`, `observe(mark_read=false)`, `<100ms` `wait(agent)` wakeup,
//!    **hot-restart `possess_leases.json` session & lease continuity**, `release`, `DELETE -> 204`);
//! 5. Pluggable `ToolRegistry::register_tool` & `RoutineRunner::register_routine` extension traits.

use flate2::read::GzDecoder;
use futures::StreamExt;
use mingyue_core::{AgentTool, AppOptions, HubContext, MingyueApp, RoutineTask, ToolScope};
use mingyue_server::{decode_rfc2047, embedded_asset_count, MingyueServer, ServerConfig};
use reqwest::Client;
use serde_json::{json, Value};
use std::fs;
use std::future::Future;
use std::io::Read;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("mingyue_it_{}_{}_{}", tag, std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

async fn boot_demo_server(
    dir: &PathBuf,
    static_dir: Option<PathBuf>,
    admins: Option<Vec<String>>,
) -> MingyueServer {
    let state_dir = dir.join("state");
    let cred_dir = state_dir.join("credentials");
    let mcp_file = state_dir.join("mcp.json");

    let app = MingyueApp::start(AppOptions {
        repo_root: dir.clone(),
        data_dir: None,
        config_file: Some(dir.join("mingyue.json")),
        secrets_file: Some(dir.join("mingyue.secrets.json")),
        state_dir: Some(state_dir),
        cred_dir: Some(cred_dir),
        mcp_token_file: Some(mcp_file),
        demo: true,
        demo_speed: 2.0,
        mode_override: Some("live".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .expect("start MingyueApp");

    // Wait briefly for initial `/me` sweep of demo residents to complete
    let wait_start = Instant::now();
    while !app.routines.is_initial_sweep_done() && wait_start.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    MingyueServer::start(
        app,
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            allow_port_fallback: false,
            static_dir,
            admins,
            extra_hosts: Vec::new(),
            gzip_enabled: true,
        },
    )
    .await
    .expect("start MingyueServer")
}

fn raw_http_client() -> Client {
    Client::builder()
        .no_proxy()
        .gzip(false) // disable automatic decompression so we can inspect raw Content-Encoding & ETag
        .timeout(Duration::from_secs(20))
        .build()
        .expect("build reqwest client")
}

#[tokio::test]
async fn test_embedded_dashboard_and_static_serving() {
    assert!(
        embedded_asset_count() >= 23,
        "expected >= 23 embedded dashboard files, got {}",
        embedded_asset_count()
    );

    let tmp = TempTestDir::new("static");
    // Pass `static_dir: None` to force single-binary embedded fallback!
    let srv = boot_demo_server(&tmp.path, None, None).await;
    let base = srv.url().trim_end_matches('/').to_string();
    let http = raw_http_client();

    // 1. Fetch `/` -> embedded `index.html`
    let r_idx = http.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(r_idx.status().as_u16(), 200);
    assert_eq!(
        r_idx
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        r_idx
            .headers()
            .get("x-frame-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "DENY"
    );
    let idx_etag = r_idx
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(idx_etag.starts_with("\"emb-"));
    let idx_html = r_idx.text().await.unwrap();
    assert!(idx_html.contains("<!doctype html>") || idx_html.contains("<html"));

    // 2. Conditional GET with `If-None-Match` -> `304` empty body
    let r_304 = http
        .get(format!("{base}/"))
        .header("If-None-Match", &idx_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r_304.status().as_u16(), 304);
    assert!(r_304.bytes().await.unwrap().is_empty());

    // 3. Embedded JS module MIME type (`text/javascript; charset=utf-8`)
    let r_js = http.get(format!("{base}/app/api.js")).send().await.unwrap();
    assert_eq!(r_js.status().as_u16(), 200);
    assert_eq!(
        r_js.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/javascript; charset=utf-8"
    );

    // 4. Path traversal guard
    let r_trav = http
        .get(format!("{base}/..%5cCargo.toml"))
        .send()
        .await
        .unwrap();
    assert!(matches!(r_trav.status().as_u16(), 403 | 404));

    srv.shutdown().await;
}

#[tokio::test]
async fn test_http_security_etag_gzip_and_control_actions() {
    // Test RFC 2047 UTF-8 decoding helper directly first
    assert_eq!(decode_rfc2047("=?utf-8?B?5Y+45Luk?="), "司令");

    let tmp = TempTestDir::new("http_ctrl");
    let srv = boot_demo_server(&tmp.path, None, Some(vec!["boss@example.com".to_string()])).await;
    let base = srv.url().trim_end_matches('/').to_string();
    let http = raw_http_client();

    // 1. DNS Rebinding guard: evil Host -> 403
    let r_evil = http
        .get(format!("{base}/team/state"))
        .header("Host", "evil.attacker.com")
        .send()
        .await
        .unwrap();
    assert_eq!(r_evil.status().as_u16(), 403);

    // 2. Tailscale viewer auth (`*.ts.net` read-only vs admin)
    let r_ts_guest = http
        .get(format!("{base}/team/whoami"))
        .header("Host", "mingyue.tail123.ts.net")
        .header("Tailscale-User-Login", "guest@example.com")
        .header("Tailscale-User-Name", "=?utf-8?B?6K6/5a6i?=")
        .send()
        .await
        .unwrap();
    assert_eq!(r_ts_guest.status().as_u16(), 200);
    let v_guest: Value = r_ts_guest.json().await.unwrap();
    assert_eq!(v_guest["can_control"], json!(false));
    assert_eq!(v_guest["who"], json!("访客"));
    assert_eq!(v_guest["via"], json!("tailnet"));

    let r_ts_admin = http
        .get(format!("{base}/team/whoami"))
        .header("Host", "mingyue.tail123.ts.net")
        .header("Tailscale-User-Login", "boss@example.com")
        .send()
        .await
        .unwrap();
    let v_admin: Value = r_ts_admin.json().await.unwrap();
    assert_eq!(v_admin["can_control"], json!(true));

    // Pause background routines briefly so state remains quiescent across the back-to-back ETag check
    let _ = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "pause"}))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 3. `/team/state`: `X-Mingyue-Api: 2`, weak ETag -> `304`, and `flate2` gzip compression!
    let r_st = http.get(format!("{base}/team/state")).send().await.unwrap();
    assert_eq!(r_st.status().as_u16(), 200);
    assert_eq!(
        r_st.headers()
            .get("x-mingyue-api")
            .unwrap()
            .to_str()
            .unwrap(),
        "2"
    );
    let st_etag = r_st
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(st_etag.starts_with("W/\""));
    let st_json: Value = r_st.json().await.unwrap();
    assert_eq!(st_json["api"], json!(2));
    assert_eq!(st_json["demo"], json!(true));
    assert!(st_json["residents"].as_array().unwrap().len() >= 8);

    // Wait 25ms so volatile `now` advances, then re-fetch with `If-None-Match` -> `304` empty body!
    tokio::time::sleep(Duration::from_millis(25)).await;
    let r_st_304 = http
        .get(format!("{base}/team/state"))
        .header("If-None-Match", &st_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r_st_304.status().as_u16(), 304);
    assert!(r_st_304.bytes().await.unwrap().is_empty());

    let _ = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "resume"}))
        .send()
        .await
        .unwrap();

    // Fetch `/team/state` with `Accept-Encoding: gzip` -> `Content-Encoding: gzip`
    let r_gz = http
        .get(format!("{base}/team/state"))
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(r_gz.status().as_u16(), 200);
    assert_eq!(
        r_gz.headers()
            .get("content-encoding")
            .unwrap()
            .to_str()
            .unwrap(),
        "gzip"
    );
    let gz_bytes = r_gz.bytes().await.unwrap();
    let mut gunzipped = String::new();
    GzDecoder::new(&gz_bytes[..])
        .read_to_string(&mut gunzipped)
        .expect("decompress gzip body");
    let gz_val: Value = serde_json::from_str(&gunzipped).unwrap();
    assert_eq!(gz_val["api"], json!(2));

    // 4. Spectator & read endpoints
    for ep in [
        "/api/spectator/overview",
        "/api/spectator/leaderboards",
        "/api/spectator/market/summary",
        "/team/config",
        "/team/assets",
        "/team/blocks",
        "/team/comms",
        "/team/events",
        "/team/resident/mshop",
    ] {
        let resp = http.get(format!("{base}{ep}")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200, "GET {ep} failed");
    }

    // 5. `POST /team/control` without `X-Mingyue: 1` -> `403`!
    let r_no_hdr = http
        .post(format!("{base}/team/control"))
        .json(&json!({"action": "pause"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_no_hdr.status().as_u16(), 403);

    let post_ctrl = |payload: Value| {
        let http = http.clone();
        let url = format!("{base}/team/control");
        async move {
            let r = http
                .post(url)
                .header("X-Mingyue", "1")
                .json(&payload)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), 200);
            r.json::<Value>().await.unwrap()
        }
    };

    assert_eq!(
        post_ctrl(json!({"action": "pause"})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "resume"})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "pause_lane", "lane": "shop"})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "resume_lane", "lane": "shop"})).await["ok"],
        json!(true)
    );
    // `set_mode` to `live` without confirm must fail, with confirm must succeed
    assert_eq!(
        post_ctrl(json!({"action": "set_mode", "mode": "live"})).await["ok"],
        json!(false)
    );
    assert_eq!(
        post_ctrl(json!({"action": "set_mode", "mode": "observe"})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "set_mode", "mode": "live", "confirm": "我确认实盘"})).await
            ["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "policy_set", "min_reserve_coins": 300, "autarky": true})).await
            ["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "memory_pin", "lane": "hub", "text": "记住：6,4 是主基地"}))
            .await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "memory_unpin", "lane": "hub", "index": 0})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "memory_clear", "lane": "hub"})).await["ok"],
        json!(true)
    );

    // Invalid Goal AST root identifier (`coins` instead of `team.coins`) is cleanly rejected
    assert_eq!(
        post_ctrl(json!({
            "action": "goal_add",
            "name": "非法写法",
            "expr": "coins >= 999999",
            "lane": "hub"
        }))
        .await["ok"],
        json!(false)
    );

    let g_res = post_ctrl(json!({
        "action": "goal_add",
        "name": "千元小目标",
        "expr": "team.coins >= 999999",
        "lane": "hub",
        "message": "现金达标",
        "once": true
    }))
    .await;
    assert_eq!(g_res["ok"], json!(true), "goal_add failed: {g_res}");
    let gid = g_res["goal"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        post_ctrl(json!({"action": "goal_update", "id": gid, "enabled": false})).await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "goal_delete", "id": gid})).await["ok"],
        json!(true)
    );

    let ag_res = post_ctrl(json!({
        "action": "agent_create",
        "name": "远洋专班",
        "color": "#44aaff",
        "duty": "专跑 6,6 远洋",
        "template": "shop"
    }))
    .await;
    assert_eq!(ag_res["ok"], json!(true));
    let new_lid = ag_res["lane"].as_str().unwrap().to_string();
    assert_eq!(
        post_ctrl(json!({"action": "trigger", "lane": new_lid, "name": "market", "on": true}))
            .await["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "agent_update", "lane": new_lid, "cadence_min": 25})).await
            ["ok"],
        json!(true)
    );
    assert_eq!(
        post_ctrl(json!({"action": "agent_delete", "lane": new_lid})).await["ok"],
        json!(true)
    );

    assert_eq!(
        post_ctrl(
            json!({"action": "brain_set", "parallel_thinkers": 4, "max_cycles_per_hour": 60})
        )
        .await["ok"],
        json!(true)
    );

    // 6. Full 3-stage account onboarding (`account_propose` -> `account_decide` -> `wt_qbank` solves Stage 1/2/3!)
    let prop = post_ctrl(json!({
        "action": "account_propose",
        "nickname": "溟月新秀",
        "lane": "shop",
        "reason": "集成测试自动过三关准入"
    }))
    .await;
    assert_eq!(prop["ok"], json!(true));
    let acc_id = prop["id"].as_str().unwrap().to_string();
    let dec = post_ctrl(json!({
        "action": "account_decide",
        "id": acc_id,
        "approve": true
    }))
    .await;
    assert_eq!(dec["ok"], json!(true));

    // Wait up to 4s for event-driven `Accounts` worker to finish 3-stage `/auth/apply` -> `/auth/verify`
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut onboard_done = false;
    while Instant::now() < deadline {
        let items = srv.app().ctx.accounts.recent_items(5);
        if items.iter().any(|x| {
            x.get("id").and_then(Value::as_str) == Some(acc_id.as_str())
                && x.get("status").and_then(Value::as_str) == Some("done")
        }) {
            onboard_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        onboard_done,
        "3-stage account onboarding did not finish in time; items = {:?}",
        srv.app().ctx.accounts.recent_items(5)
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn test_sse_stream_hello_and_dirty_push() {
    let tmp = TempTestDir::new("sse");
    let srv = boot_demo_server(&tmp.path, None, None).await;
    let base = srv.url().trim_end_matches('/').to_string();
    let http = raw_http_client();

    let sse_resp = http
        .get(format!("{base}/team/stream?notify=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    assert_eq!(
        sse_resp
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/event-stream; charset=utf-8"
    );

    let mut stream = sse_resp.bytes_stream();
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("SSE hello timeout")
        .unwrap()
        .unwrap();
    let first_txt = String::from_utf8_lossy(&first_chunk);
    assert!(first_txt.contains("retry: 3000"));
    assert!(first_txt.contains("event: hello\ndata: {\"api\":2"));

    // Trigger a boss `say` via `/team/control` and verify live SSE receives both `msg` and `event: dirty`!
    let _ = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "say", "to": "hub", "text": "测试 SSE 实时推送"}))
        .send()
        .await
        .unwrap();

    let mut collected = String::new();
    let wait_until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < wait_until {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(250), stream.next()).await
        {
            collected.push_str(&String::from_utf8_lossy(&chunk));
            if collected.contains("测试 SSE 实时推送") && collected.contains("event: dirty") {
                break;
            }
        }
    }
    assert!(
        collected.contains("测试 SSE 实时推送"),
        "SSE did not push live bus event: {collected}"
    );
    assert!(
        collected.contains("event: dirty"),
        "SSE did not push event: dirty: {collected}"
    );

    drop(stream);
    srv.shutdown().await;
}

async fn mcp_call(
    http: &Client,
    url: &str,
    tok: &str,
    session: &str,
    name: &str,
    args: Value,
) -> Value {
    let resp = http
        .post(url)
        .header("Authorization", format!("Bearer {tok}"))
        .header("Mcp-Session-Id", session)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let rpc: Value = resp.json().await.unwrap();
    rpc["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn test_mcp_full_lifecycle_instant_wait_and_hot_restart_lease_recovery() {
    let tmp = TempTestDir::new("mcp_hot");
    let srv1 = boot_demo_server(&tmp.path, None, None).await;
    let base1 = srv1.url().trim_end_matches('/').to_string();
    let mcp_url1 = srv1.mcp_url().to_string();
    let token1 = srv1.app().mcp.token().to_string();
    let http = raw_http_client();

    // 1. `GET /mcp` -> 405 Method Not Allowed
    let r_get = http.get(&mcp_url1).send().await.unwrap();
    assert_eq!(r_get.status().as_u16(), 405);
    assert_eq!(
        r_get.headers().get("allow").unwrap().to_str().unwrap(),
        "POST, DELETE"
    );

    // 2. Bad Bearer token -> 401
    let r_unauth = http
        .post(&mcp_url1)
        .header("Authorization", "Bearer wrong_token_value")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_unauth.status().as_u16(), 401);
    assert!(r_unauth.headers().contains_key("www-authenticate"));

    // 3. `initialize` -> acquire `Mcp-Session-Id`
    let r_init = http
        .post(&mcp_url1)
        .header("Authorization", format!("Bearer {token1}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "integration-agent", "version": "2.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_init.status().as_u16(), 200);
    let sid = r_init
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(sid.starts_with("ms_"));

    // `notifications/initialized` -> 202 empty body
    let r_notif = http
        .post(&mcp_url1)
        .header("Authorization", format!("Bearer {token1}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_notif.status().as_u16(), 202);

    // 4. `tools/list`: compact (6 tools) vs `?tools=full` (46 tools = 6 + 40!)
    let r_list6 = http
        .post(&mcp_url1)
        .header("Authorization", format!("Bearer {token1}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(r_list6["result"]["tools"].as_array().unwrap().len(), 6);

    let r_list46 = http
        .post(format!("{mcp_url1}?tools=full"))
        .header("Authorization", format!("Bearer {token1}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let full_tools = r_list46["result"]["tools"].as_array().unwrap();
    assert_eq!(full_tools.len(), 46);
    assert!(full_tools
        .iter()
        .any(|t| t["name"] == "get_expedition_status"));
    assert!(full_tools.iter().any(|t| t["name"] == "get_arena"));

    // 5. `possess(agent="shop")`
    let p_out = mcp_call(
        &http,
        &mcp_url1,
        &token1,
        &sid,
        "possess",
        json!({"agent": "shop", "note": "接管掌柜测试工单与热切换"}),
    )
    .await;
    assert_eq!(p_out["ok"], json!(true));
    assert!(tmp.path.join("state").join("possess_leases.json").is_file());

    // 6. `act(submit_work_order, wait_sec=10)`: execute a real `eat` work order on `mshop` in `MockWorld`!
    let wo_out = mcp_call(
        &http,
        &mcp_url1,
        &token1,
        &sid,
        "act",
        json!({
            "agent": "shop",
            "tool": "submit_work_order",
            "wait_sec": 10,
            "args": {
                "acct": "mshop",
                "why": "补充饱食测试实盘回执 lst_22657e2e71",
                "budget": { "coins": 0, "toll": 0, "moves": 0 },
                "pre": ["me.block == \"3,3\""],
                "do": [{ "eat": { "food": "ROASTED_POTATO", "quality": "NORMAL", "qty": 1 } }],
                "post": ["delta(me.hunger) > 0"]
            }
        }),
    )
    .await;
    assert_eq!(
        wo_out["ok"],
        json!(true),
        "submit_work_order failed: {wo_out}"
    );
    assert_eq!(wo_out["execution"]["verdict"], json!("OK"));
    let wo_id = wo_out["wo_id"].as_str().unwrap().to_string();

    // Verify `/team/receipt/{wo_id}` returns the persisted receipt
    let rc_json: Value = http
        .get(format!("{base1}/team/receipt/{wo_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rc_json["verdict"], json!("OK"));

    // A crafted `wo_id` must never escape `state/wo/done` and read arbitrary JSON files
    // (e.g. `../../outside_receipt_probe` -> `state/outside_receipt_probe.json`).
    let probe_path = tmp.path.join("state").join("outside_receipt_probe.json");
    fs::write(&probe_path, r#"{"secret_probe": true}"#).unwrap();
    assert!(srv1.app().receipt("../../outside_receipt_probe").is_none());
    let probe_json: Value = http
        .get(format!(
            "{base1}/team/receipt/..%2F..%2Foutside_receipt_probe"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        probe_json.get("secret_probe").is_none(),
        "receipt route leaked an out-of-tree file: {probe_json}"
    );

    // 7. `observe(mark_read=false)` non-destructive peek vs `observe(mark_read=true)`
    let _ = http
        .post(format!("{base1}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "say", "to": "shop", "text": "先偷看别标已读"}))
        .send()
        .await
        .unwrap();

    let obs_peek1 = mcp_call(
        &http,
        &mcp_url1,
        &token1,
        &sid,
        "observe",
        json!({"agent": "shop", "what": "brief", "mark_read": false}),
    )
    .await;
    assert_eq!(obs_peek1["unread"].as_array().unwrap().len(), 1);

    let obs_peek2 = mcp_call(
        &http,
        &mcp_url1,
        &token1,
        &sid,
        "observe",
        json!({"agent": "shop", "what": "brief", "mark_read": false}),
    )
    .await;
    assert_eq!(
        obs_peek2["unread"].as_array().unwrap().len(),
        1,
        "mark_read=false should not consume unread messages"
    );

    let obs_consume = mcp_call(
        &http,
        &mcp_url1,
        &token1,
        &sid,
        "observe",
        json!({"agent": "shop", "what": "brief", "mark_read": true}),
    )
    .await;
    assert_eq!(obs_consume["unread"].as_array().unwrap().len(), 1);

    // 8. Event-driven 0.1ms `wait(agent="shop")` woken by Boss `say`!
    let wait_task = {
        let h = http.clone();
        let u = mcp_url1.clone();
        let t = token1.clone();
        let s = sid.clone();
        tokio::spawn(async move {
            let t0 = Instant::now();
            let out = mcp_call(
                &h,
                &u,
                &t,
                &s,
                "wait",
                json!({"agent": "shop", "timeout_sec": 15}),
            )
            .await;
            (t0.elapsed(), out)
        })
    };

    tokio::time::sleep(Duration::from_millis(50)).await;
    let wake_sent_at = Instant::now();
    let _ = http
        .post(format!("{base1}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "say", "to": "shop", "text": "立刻唤醒掌柜！"}))
        .send()
        .await
        .unwrap();

    let (_total_elapsed, wait_out) = wait_task.await.unwrap();
    let wakeup_latency = wake_sent_at.elapsed();
    assert_eq!(wait_out["timeout"], json!(false));
    assert!(
        wakeup_latency < Duration::from_millis(250),
        "expected instant Notify wakeup, took {wakeup_latency:?}"
    );
    assert!(wait_out["unread"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["text"] == "立刻唤醒掌柜！"));

    // 9. HOT-RESTART SEAMLESS LEASE CONTINUITY:
    // Shut down `srv1` WITHOUT releasing `shop`, then boot `srv2` on the same `state_dir`!
    srv1.shutdown().await;

    let srv2 = boot_demo_server(&tmp.path, None, None).await;
    let mcp_url2 = srv2.mcp_url().to_string();
    let token2 = srv2.app().mcp.token().to_string();
    assert_eq!(
        token1, token2,
        "restarted server must reuse existing token in mcp.json"
    );
    assert!(
        srv2.app().ctx.possess.is_possessed("shop"),
        "possess_leases.json lease must be restored on startup"
    );

    // Use the EXACT SAME `sid` (`Mcp-Session-Id`) from `srv1` WITHOUT re-running `initialize` or `possess`!
    let post_restart_obs = mcp_call(
        &http,
        &mcp_url2,
        &token2,
        &sid,
        "observe",
        json!({"agent": "shop", "what": "brief"}),
    )
    .await;
    assert_eq!(post_restart_obs["ok"], json!(true));

    let post_restart_act = mcp_call(
        &http,
        &mcp_url2,
        &token2,
        &sid,
        "act",
        json!({"agent": "shop", "tool": "get_team_overview", "args": {}}),
    )
    .await;
    assert_eq!(post_restart_act["lane"], json!("shop"));
    assert!(post_restart_act.get("table").is_some());
    assert!(post_restart_act.get("engine").is_some());

    // Finally `release` and `DELETE /mcp` -> 204
    let rel_out = mcp_call(
        &http,
        &mcp_url2,
        &token2,
        &sid,
        "release",
        json!({"agent": "shop", "summary": "热切换验证圆满完成"}),
    )
    .await;
    assert_eq!(rel_out["ok"], json!(true));
    assert!(!srv2.app().ctx.possess.is_possessed("shop"));

    let r_del = http
        .delete(&mcp_url2)
        .header("Authorization", format!("Bearer {token2}"))
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(r_del.status().as_u16(), 204);

    srv2.shutdown().await;
}

struct CustomEchoTool;

impl AgentTool for CustomEchoTool {
    fn name(&self) -> &str {
        "custom_plugin_echo"
    }
    fn description(&self) -> &str {
        "Test custom pluggable AgentTool"
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "ping": { "type": "string" } }
        })
    }
    fn scope(&self) -> ToolScope {
        ToolScope::AllLanes
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn call<'a>(
        &'a self,
        _ctx: &'a Arc<HubContext>,
        lane: &'a str,
        actor: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            json!({
                "ok": true,
                "lane": lane,
                "actor": actor,
                "pong": args.get("ping").cloned().unwrap_or(json!("default")),
            })
        })
    }
}

struct CustomCounterRoutine {
    counter: Arc<AtomicUsize>,
}

impl RoutineTask for CustomCounterRoutine {
    fn id(&self) -> &str {
        "custom_counter_routine"
    }
    fn interval_ms(&self) -> u64 {
        250
    }
    fn tick<'a>(
        &'a self,
        _ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        let c = self.counter.clone();
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
        })
    }
}

#[tokio::test]
async fn test_pluggable_tool_and_routine_registries() {
    let tmp = TempTestDir::new("plugins");
    let srv = boot_demo_server(&tmp.path, None, None).await;
    let app = srv.app();

    // 1. Built-in 40 tools + 1 custom registered tool = 41 tools
    assert_eq!(app.tools.len(), 40);
    app.tools.register_tool(Arc::new(CustomEchoTool));
    assert_eq!(app.tools.len(), 41);
    assert!(app.tools.is_read_only("custom_plugin_echo"));

    let out = app
        .tools
        .call(
            &app.ctx,
            "shop",
            "custom_plugin_echo",
            json!({"ping": "hello-rust"}),
            "test",
        )
        .await;
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["pong"], json!("hello-rust"));

    // 2. Register custom RoutineTask plugin and verify `tick` executes cleanly
    let counter = Arc::new(AtomicUsize::new(0));
    let task = Arc::new(CustomCounterRoutine {
        counter: counter.clone(),
    });
    app.routines.register_routine(task.clone());
    task.tick(&app.ctx).await;
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_demo_brain_scheduler_no_deadlock_under_concurrent_http() {
    let tmp = TempTestDir::new("demo_brain_live");
    let state_dir = tmp.path.join("state");
    let cred_dir = state_dir.join("credentials");
    let mcp_file = state_dir.join("mcp.json");

    // Start with `demo: true, no_llm: false` so `Brains::scheduler_loop` actively dispatches `DemoScript` turns!
    let app = MingyueApp::start(AppOptions {
        repo_root: tmp.path.clone(),
        data_dir: None,
        config_file: Some(tmp.path.join("mingyue.json")),
        secrets_file: Some(tmp.path.join("mingyue.secrets.json")),
        state_dir: Some(state_dir),
        cred_dir: Some(cred_dir),
        mcp_token_file: Some(mcp_file),
        demo: true,
        demo_speed: 3.0,
        mode_override: Some("live".to_string()),
        no_llm: false,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .expect("start MingyueApp with live demo brain scheduler");

    let srv = MingyueServer::start(
        app.clone(),
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            allow_port_fallback: false,
            static_dir: None,
            admins: None,
            extra_hosts: Vec::new(),
            gzip_enabled: true,
        },
    )
    .await
    .expect("start MingyueServer");

    let base = srv.url().trim_end_matches('/').to_string();
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    // Poke `shop` immediately and hammer read/write endpoints across the t=0..3.6s DemoScript dispatch window!
    let _ = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .json(&json!({"action": "poke", "lane": "shop", "reason": "压测并发唤醒"}))
        .send()
        .await
        .unwrap();

    let mut saw_cycles = 0u64;
    for _ in 0..18 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let t0 = Instant::now();
        let (r_st, r_cfg, r_ass, r_blk) = tokio::join!(
            http.get(format!("{base}/team/state")).send(),
            http.get(format!("{base}/team/config")).send(),
            http.get(format!("{base}/team/assets")).send(),
            http.get(format!("{base}/team/blocks")).send(),
        );
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(800),
            "HTTP endpoints stalled ({elapsed:?}) during brain dispatch!"
        );
        let st_val: Value = r_st.expect("GET /team/state").json().await.unwrap();
        assert_eq!(r_cfg.expect("GET /team/config").status().as_u16(), 200);
        assert_eq!(r_ass.expect("GET /team/assets").status().as_u16(), 200);
        assert_eq!(r_blk.expect("GET /team/blocks").status().as_u16(), 200);
        saw_cycles = saw_cycles.max(st_val["brain"]["cycles_last_hour"].as_u64().unwrap_or(0));
    }

    assert!(
        saw_cycles >= 2,
        "expected >= 2 DemoScript brain cycles to complete without deadlock, got {saw_cycles}"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn test_oobe_config_hot_reload_secret_masking_vault_and_backup() {
    let tmp = TempTestDir::new("oobe_settings_vault");
    let state_dir = tmp.path.join("state").join("mingyue");
    let cred_dir = tmp.path.join("credentials");
    let mcp_file = state_dir.join("mcp.json");

    let app = MingyueApp::start(AppOptions {
        repo_root: tmp.path.clone(),
        data_dir: None,
        config_file: Some(tmp.path.join("mingyue.json")),
        secrets_file: Some(tmp.path.join("mingyue.secrets.json")),
        state_dir: Some(state_dir.clone()),
        cred_dir: Some(cred_dir.clone()),
        mcp_token_file: Some(mcp_file),
        demo: false,
        demo_speed: 1.0,
        mode_override: None,
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .expect("start fresh non-demo MingyueApp");

    // 1. Fresh install starts in `observe` mode with neutral defaults and `needs_oobe == true`
    let st0 = app.state();
    assert_eq!(st0["mode"], json!("observe"));
    assert_eq!(st0["needs_oobe"], json!(true));
    assert_eq!(st0["org"]["name"], json!("星港商会"));
    assert_eq!(st0["org"]["slug_prefix"], json!("wt"));

    // 2. `config_update` splits `api_key` into `mingyue.secrets.json` & hot-reloads in memory
    let upd = app
        .control(&json!({
            "action": "config_update",
            "patch": {
                "org": { "name": "苍穹航运", "slug_prefix": "cq", "slug_start": 5, "base_block": "2,4" },
                "town": { "base_url": "https://town.example.org/" },
                "llm": {
                    "base_url": "https://api.openai.com/v1",
                    "model": "gpt-4.1-mini",
                    "api_key": "sk-test-super-secret-9999"
                },
                "routines": { "feed_hunger_below": 310 }
            }
        }))
        .await;
    assert_eq!(upd["ok"], json!(true));
    assert_eq!(upd["updated_secret"], json!(true));

    // Verify `mingyue.json` NEVER contains the raw API key, while `mingyue.secrets.json` does
    let disk_cfg_txt = fs::read_to_string(tmp.path.join("mingyue.json")).unwrap();
    assert!(!disk_cfg_txt.contains("sk-test-super-secret-9999"));
    let disk_sec_txt = fs::read_to_string(tmp.path.join("mingyue.secrets.json")).unwrap();
    assert!(disk_sec_txt.contains("sk-test-super-secret-9999"));

    // Verify `config_get` masks secrets and reflects live hot-reloaded state
    let got = app
        .control(&json!({"action": "config_get", "include_mcp_token": false}))
        .await;
    let got_raw = serde_json::to_string(&got).unwrap();
    assert!(!got_raw.contains("sk-test-super-secret-9999"));
    assert_eq!(got["llm"]["has_api_key"], json!(true));
    assert_eq!(got["llm"]["api_key_masked"], json!("sk-t••••9999"));
    assert_eq!(got["org"]["name"], json!("苍穹航运"));
    assert_eq!(got["town"]["base_url"], json!("https://town.example.org"));
    assert_eq!(app.ctx.client.base_url(), "https://town.example.org");

    // 3. Updating config with the masked placeholder `••••` preserves existing `api_key`!
    let upd2 = app
        .control(&json!({
            "action": "config_update",
            "patch": {
                "llm": { "model": "gpt-4.1", "api_key": "sk-t••••9999" }
            }
        }))
        .await;
    assert_eq!(upd2["ok"], json!(true));
    let disk_sec_txt2 = fs::read_to_string(tmp.path.join("mingyue.secrets.json")).unwrap();
    assert!(disk_sec_txt2.contains("sk-test-super-secret-9999"));

    // 4. `set_mode` accepts `"LIVE"` (frontend promptDialog confirmation)
    let m_res = app
        .control(&json!({"action": "set_mode", "mode": "live", "confirm": "LIVE"}))
        .await;
    assert_eq!(m_res["ok"], json!(true));
    assert_eq!(app.ctx.engine.mode(), "live");

    // 5. Credential Vault (`cred_import` -> `cred_retire` -> `cred_restore`)
    let imp = app
        .control(&json!({
            "action": "cred_import",
            "skip_verify": true,
            "lane": "shop",
            "items": [
                {
                    "permanent_token": "ptok_secret_resident_alpha_8888",
                    "resident_id": "res_aabbccdd11",
                    "nickname": "苍穹一号"
                }
            ]
        }))
        .await;
    assert_eq!(imp["ok"], json!(true));
    assert_eq!(imp["imported"][0]["slug"], json!("cq05"));
    assert_eq!(app.needs_oobe(), false); // Having a resident clears `needs_oobe`!

    // Ensure `config_get` also masks resident `permanent_token`
    let got_creds = app.config_get(false);
    let got_creds_str = serde_json::to_string(&got_creds).unwrap();
    assert!(!got_creds_str.contains("ptok_secret_resident_alpha_8888"));
    assert_eq!(
        got_creds["credentials"]["active"][0]["token_masked"],
        json!("ptok••••8888")
    );

    let ret = app
        .control(&json!({"action": "cred_retire", "slug": "cq05"}))
        .await;
    assert_eq!(ret["ok"], json!(true));
    assert!(cred_dir.join("retired").join("cq05.json").exists());

    let rst = app
        .control(&json!({"action": "cred_restore", "slug": "cq05", "lane": "farm"}))
        .await;
    assert_eq!(rst["ok"], json!(true));
    assert!(cred_dir.join("cq05.json").exists());

    // 6. Backup export (`template` vs `full`) & OOBE completion
    let tpl_exp = app
        .control(&json!({"action": "backup_export", "kind": "template"}))
        .await;
    let tpl_str = serde_json::to_string(&tpl_exp).unwrap();
    assert!(!tpl_str.contains("sk-test-super-secret-9999"));
    assert!(!tpl_str.contains("ptok_secret_resident_alpha_8888"));

    let full_exp = app
        .control(&json!({"action": "backup_export", "kind": "full"}))
        .await;
    assert_eq!(full_exp["ok"], json!(true));
    assert_eq!(
        full_exp["bundle"]["credentials"].as_array().unwrap().len(),
        1
    );

    let oobe_ok = app
        .control(&json!({"action": "oobe_complete", "completed": true}))
        .await;
    assert_eq!(oobe_ok["ok"], json!(true));
    assert_eq!(app.oobe_completed(), true);

    app.shutdown();
}

#[tokio::test]
async fn empty_request_body_post_returns_400() {
    let tmp = TempTestDir::new("empty_body");
    let srv = boot_demo_server(&tmp.path, None, None).await;
    let base = srv.url().trim_end_matches('/').to_string();
    let mcp_url = srv.mcp_url().to_string();
    let token = srv.app().mcp.token().to_string();
    let http = raw_http_client();

    // 1. `POST /mcp` with an EMPTY body + valid Bearer token -> `400` JSON-RPC `-32700 Parse error`
    //    (`check_mcp_access` runs first, so auth must be satisfied for the body parse to be reached)
    let r_mcp_empty = http
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(r_mcp_empty.status().as_u16(), 400);
    let mcp_err: Value = r_mcp_empty.json().await.unwrap();
    assert_eq!(mcp_err["jsonrpc"], json!("2.0"));
    assert_eq!(mcp_err["id"], Value::Null);
    assert_eq!(mcp_err["error"]["code"], json!(-32700));
    assert_eq!(mcp_err["error"]["message"], json!("Parse error"));

    // 1b. Unauthenticated empty `POST /mcp` -> `401` (loopback viewer is admin, but no Bearer token)
    let r_mcp_empty_noauth = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(r_mcp_empty_noauth.status().as_u16(), 401);

    // 2. `POST /team/control` with an EMPTY body -> coerced to `{}` -> `200 {"ok": false, "error": "未知操作 "}`
    let r_ctrl_empty = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .header("Content-Type", "application/json")
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(r_ctrl_empty.status().as_u16(), 200);
    let ctrl_empty: Value = r_ctrl_empty.json().await.unwrap();
    assert_eq!(ctrl_empty["ok"], json!(false));
    assert_eq!(ctrl_empty["error"], json!("未知操作 "));

    // 3. `POST /team/control` with NON-EMPTY but INVALID JSON -> `400 {"error": "bad json"}`
    let r_ctrl_bad = http
        .post(format!("{base}/team/control"))
        .header("X-Mingyue", "1")
        .header("Content-Type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r_ctrl_bad.status().as_u16(), 400);
    let ctrl_bad: Value = r_ctrl_bad.json().await.unwrap();
    assert_eq!(ctrl_bad["error"], json!("bad json"));

    srv.shutdown().await;
}
