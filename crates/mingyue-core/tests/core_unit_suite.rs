//! Core architectural invariant tests for `mingyue-core`:
//! 1. `DirtyTracker` monotonic `AtomicU64` counters + `Notify` instant wakeup;
//! 2. Concurrent execution of consecutive `is_read_only() == true` tools via `join_all` with strict order preservation;
//! 3. `Engine` per-account priority queue (`prio=0` urgent `fulfill` jumping ahead of `prio=10`) & one-product-per-warehouse guard.

use futures::future::join_all;
use mingyue_core::{
    AgentTool, AppOptions, DirtyTracker, HubContext, MingyueApp, ToolScope,
};
use serde_json::{json, Value};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct TempCoreDir {
    path: PathBuf,
}

impl TempCoreDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mingyue_core_ut_{}_{}_{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self { path: dir }
    }
}

impl Drop for TempCoreDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[tokio::test]
async fn test_dirty_tracker_atomic_versions_and_instant_notify() {
    let dt = Arc::new(DirtyTracker::new());
    let v0 = dt.versions();
    assert_eq!(v0.diff_names(&v0), Vec::<&str>::new());

    let dt_bg = dt.clone();
    let waiter = tokio::spawn(async move {
        let n = dt_bg.notified();
        if dt_bg.versions() != v0 {
            return dt_bg.versions();
        }
        n.await;
        dt_bg.versions()
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    dt.bump_comms();
    dt.bump_assets();

    let v1 = tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("DirtyTracker notify timed out")
        .unwrap();
    assert_eq!(v1.diff_names(&v0), vec!["assets", "comms", "state"]);
}

struct TimedReadOnlyTool {
    name: &'static str,
    delay_ms: u64,
    idx: usize,
}

impl AgentTool for TimedReadOnlyTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "Timed read-only tool for concurrency test"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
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
        _lane: &'a str,
        _actor: &'a str,
        _args: Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let d = self.delay_ms;
        let idx = self.idx;
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(d)).await;
            json!({"idx": idx, "delay_ms": d})
        })
    }
}

#[tokio::test]
async fn test_concurrent_readonly_tools_preserve_exact_order_and_one_product_warehouse_guard() {
    let tmp = TempCoreDir::new("ro_and_wh");
    let state_dir = tmp.path.join("state");
    let app = MingyueApp::start(AppOptions {
        repo_root: tmp.path.clone(),
        data_dir: None,
        config_file: Some(tmp.path.join("mingyue.json")),
        secrets_file: Some(tmp.path.join("mingyue.secrets.json")),
        state_dir: Some(state_dir.clone()),
        cred_dir: Some(state_dir.join("credentials")),
        mcp_token_file: Some(state_dir.join("mcp.json")),
        demo: true,
        demo_speed: 2.0,
        mode_override: Some("live".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();

    // Wait for initial sweep
    let t_sweep = Instant::now();
    while !app.routines.is_initial_sweep_done() && t_sweep.elapsed() < Duration::from_secs(4) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    app.ctx.engine.set_paused(true);

    // 1. Register 3 read-only tools with decreasing delays (80ms, 50ms, 20ms) so out-of-order completion
    //    would scramble indices unless order is strictly preserved by `join_all`!
    app.tools.register_tool(Arc::new(TimedReadOnlyTool {
        name: "ro_slow_0",
        delay_ms: 80,
        idx: 0,
    }));
    app.tools.register_tool(Arc::new(TimedReadOnlyTool {
        name: "ro_mid_1",
        delay_ms: 50,
        idx: 1,
    }));
    app.tools.register_tool(Arc::new(TimedReadOnlyTool {
        name: "ro_fast_2",
        delay_ms: 20,
        idx: 2,
    }));

    let names = ["ro_slow_0", "ro_mid_1", "ro_fast_2"];
    assert!(names.iter().all(|n| app.tools.is_read_only(n)));

    let t0 = Instant::now();
    let results = join_all(
        names
            .iter()
            .map(|n| app.tools.call(&app.ctx, "shop", n, json!({}), "test")),
    )
    .await;
    let elapsed = t0.elapsed();

    // Parallel execution: ~80ms total instead of 80+50+20 = 150ms+, and exact `[0, 1, 2]` order!
    assert!(
        elapsed < Duration::from_millis(135),
        "expected concurrent execution (<135ms), took {elapsed:?}"
    );
    assert_eq!(results[0]["idx"], json!(0));
    assert_eq!(results[1]["idx"], json!(1));
    assert_eq!(results[2]["idx"], json!(2));

    // 2. Verify One-Product-Per-Warehouse hard engine guard!
    let mut pol = serde_json::Map::new();
    pol.insert(
        "warehouse_products".into(),
        json!({ "A:6,4:0,0": "POTATO" }),
    );
    app.ctx.policy.update(&pol);

    // Trying to deposit `WOOD` into `POTATO`-dedicated `A:6,4:0,0` must be rejected!
    let bad_dep = app.ctx.engine.submit(
        &json!({
            "acct": "mbank",
            "why": "测试混存拦截 A:6,4:0,0",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"6,4\""],
            "do": [{ "deposit": { "grid": "A:6,4:0,0", "wood": 5 } }],
            "post": []
        }),
        "store",
        "test",
        false,
        None,
    );
    assert_eq!(bad_dep["ok"], json!(false));
    let err_txt = serde_json::to_string(&bad_dep["errors"]).unwrap();
    assert!(err_txt.contains("一产物一仓拦截"));

    // 3. Verify `prio=0` high-priority work order jumps ahead of `prio=10` in per-account queue while paused!
    let low_sub = app.ctx.engine.submit(
        &json!({
            "acct": "mshop",
            "why": "普通优先级测试 lst_22657e2e71",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,3\""],
            "do": [{ "eat": { "food": "FIELD_BREAD", "quality": "NORMAL", "qty": 1 } }],
            "post": ["delta(me.hunger) > 0"]
        }),
        "shop",
        "test",
        false,
        Some(10),
    );
    assert_eq!(low_sub["ok"], json!(true));
    let low_id = low_sub["wo_id"].as_str().unwrap().to_string();

    let high_sub = app.ctx.engine.submit(
        &json!({
            "acct": "mshop",
            "why": "紧急插队测试 lst_22657e2e71",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,3\""],
            "do": [{ "eat": { "food": "CORN_CAKE", "quality": "NORMAL", "qty": 1 } }],
            "post": ["delta(me.hunger) > 0"]
        }),
        "shop",
        "routine:紧急履约",
        true,
        Some(0),
    );
    assert_eq!(high_sub["ok"], json!(true));
    let high_id = high_sub["wo_id"].as_str().unwrap().to_string();

    // Resume engine and verify both complete cleanly, with `high_id` (`prio=0`) recorded in bus before `low_id`!
    app.ctx.engine.set_paused(false);
    let r_high = app.ctx.engine.wait(&high_id, 10.0).await.unwrap();
    let r_low = app.ctx.engine.wait(&low_id, 10.0).await.unwrap();
    assert_eq!(r_high.verdict.as_str(), "OK");
    assert_eq!(r_low.verdict.as_str(), "OK");

    let done_events: Vec<String> = app
        .ctx
        .bus
        .after(0, 200, Some("shop"), Some("mshop"))
        .into_iter()
        .filter(|e| e.get("kind").and_then(Value::as_str) == Some("wo.done"))
        .filter_map(|e| {
            e.get("data")
                .and_then(|d| d.get("wo_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let pos_high = done_events.iter().position(|x| x == &high_id).unwrap();
    let pos_low = done_events.iter().position(|x| x == &low_id).unwrap();
    assert!(
        pos_high < pos_low,
        "prio=0 ({high_id} at {pos_high}) must execute before prio=10 ({low_id} at {pos_low})"
    );

    app.shutdown();
}
