//! Core architectural invariant tests for `mingyue-core`:
//! 1. `DirtyTracker` monotonic `AtomicU64` counters + `Notify` instant wakeup;
//! 2. Concurrent execution of consecutive `is_read_only() == true` tools via `join_all` with strict order preservation;
//! 3. `Engine` per-account priority queue (`prio=0` urgent `fulfill` jumping ahead of `prio=10`) & one-product-per-warehouse guard.

use futures::future::join_all;
use mingyue_core::{
    AgentTool, AppOptions, DirtyTracker, HubContext, MingyueApp, Resident, ToolRegistry, ToolScope,
};
use serde_json::{json, Value};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

#[test]
fn test_tool_registry_concurrent_register_and_read_is_thread_safe() {
    // Concurrent `register_tool` (replacing an existing tool) + `get` / `all_tools` from many
    // OS threads: must not deadlock, must never observe an `order` id missing from `tools`
    // (`all_tools` length stays fixed), and `get` must always return the replaced tool.
    const NAMES: [&str; 6] = ["c0", "c1", "c2", "c3", "c4", "c5"];

    let reg = Arc::new(ToolRegistry::new_with_builtins());
    let builtin_len = reg.len();
    for (i, n) in NAMES.iter().enumerate() {
        reg.register_tool(Arc::new(TimedReadOnlyTool {
            name: n,
            delay_ms: 0,
            idx: i,
        }));
    }
    let expected_len = builtin_len + NAMES.len();
    assert_eq!(reg.len(), expected_len);

    let stop = Arc::new(AtomicBool::new(false));
    let errors = Arc::new(AtomicU64::new(0));
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let reg = reg.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut round = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let i = (round + w) % NAMES.len();
                    reg.register_tool(Arc::new(TimedReadOnlyTool {
                        name: NAMES[i],
                        delay_ms: 0,
                        idx: i,
                    }));
                    round += 1;
                }
            })
        })
        .collect();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let reg = reg.clone();
            let stop = stop.clone();
            let errors = errors.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if reg.all_tools().len() != expected_len {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    for n in NAMES.iter() {
                        match reg.get(n) {
                            Some(t) if t.name() == *n && t.is_read_only() => {}
                            _ => {
                                errors.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
            })
        })
        .collect();

    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::Relaxed);
    for h in writers.into_iter().chain(readers) {
        h.join()
            .expect("registry worker panicked (poisoned/lock issue)");
    }

    assert_eq!(
        errors.load(Ordering::Relaxed),
        0,
        "observed inconsistent registry state"
    );
    assert_eq!(reg.all_tools().len(), expected_len);
    assert_eq!(reg.len(), expected_len);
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

#[tokio::test]
async fn test_v151_rubber_guardrails_crowding_hint_and_expedition_specs() {
    let tmp = TempCoreDir::new("v151_guards");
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
        mode_override: Some("observe".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();

    let t_sweep = Instant::now();
    while !app.routines.is_initial_sweep_done() && t_sweep.elapsed() < Duration::from_secs(4) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    app.ctx.engine.set_paused(true);

    // Seed `mfarm` with a `RUBBER_TREE` species and a non-aging private `RUBBER_TREE` plot (`harvests_remaining = 8`)
    let target_slug = {
        let mut rg = app.ctx.roster.write();
        let slug = rg
            .res
            .keys()
            .next()
            .expect("demo roster has residents")
            .clone();
        let r = rg.res.get_mut(&slug).unwrap();
        r.block = Some("3,2".to_string());
        r.status = "awake".to_string();
        r.skills.push("agri_planting".to_string());
        r.grids = vec![json!({
            "grid_id": "A:3,2:0,0",
            "building": "FARM",
        })];
        r.seeds.push(json!({
            "species_id": "spd_aabbccdde1",
            "crop": "RUBBER_TREE",
            "quantity": 4,
            "remaining_uses": 3,
        }));
        r.plots.push(json!({
            "plot_id": "plt_aabbccdd08",
            "crop": "RUBBER_TREE",
            "grid": "A:3,2:0,0",
            "ready": true,
            "public": false,
            "harvests_remaining": 8,
            "max_harvests": 12,
        }));
        r.plots.push(json!({
            "plot_id": "plt_aabbccdd01",
            "crop": "RUBBER_TREE",
            "grid": "A:3,2:0,0",
            "ready": true,
            "public": false,
            "harvests_remaining": 1,
            "max_harvests": 12,
        }));
        slug
    };

    // 1. Planting `RUBBER_TREE` on public / starter grid must be blocked by v1.5.1 guardrail
    let bad_plant = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "测试公地种胶拦截 tape:test",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,2\""],
            "do": [{ "plant": { "grid": "starter:0,0", "species": "spd_aabbccdde1" } }],
            "post": ["me.sleeping == false"]
        }),
        "farm",
        "test",
        true,
        None,
    );
    assert_eq!(bad_plant["ok"], json!(false));
    let plant_errs = serde_json::to_string(&bad_plant["errors"]).unwrap();
    assert!(
        plant_errs.contains("严禁在公地或初始格种植 RUBBER_TREE"),
        "unexpected plant errors: {plant_errs}"
    );

    // 2. Chopping non-aging private `RUBBER_TREE` (`harvests_remaining == 8 > 1`) must be blocked unless forced
    let bad_chop = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "缺木头想砍胶树 tape:test",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,2\""],
            "do": [{ "chop": { "plot": "plt_aabbccdd08" } }],
            "post": ["me.sleeping == false"]
        }),
        "farm",
        "test",
        true,
        None,
    );
    assert_eq!(bad_chop["ok"], json!(false));
    let chop_errs = serde_json::to_string(&bad_chop["errors"]).unwrap();
    assert!(
        chop_errs.contains("v1.5.1 胶树禁砍保护"),
        "unexpected chop errors: {chop_errs}"
    );

    // Chopping aging private `RUBBER_TREE` (`harvests_remaining == 1`) is allowed
    let ok_aging_chop = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "清理老化橡胶林 plt_aabbccdd01 tape:test",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,2\""],
            "do": [{ "chop": { "plot": "plt_aabbccdd01" } }],
            "post": ["me.sleeping == false"]
        }),
        "farm",
        "test",
        true,
        None,
    );
    assert_eq!(
        ok_aging_chop["ok"],
        json!(true),
        "aging rubber chop should pass: {ok_aging_chop}"
    );

    // 3. v1.5.1 Batch mining crowding exemption (`0%` inner ring `3,2` vs `30%` outer ring `6,2`) & `crowding_hint`
    {
        let mut blks = app.ctx.world.blocks.write();
        blks.insert(
            "3,2".to_string(),
            json!({
                "specialty": "ORE",
                "mining_status": {
                    "miners_here": 4,
                    "crowd_threshold": 2,
                    "yield_multiplier": 0.65,
                }
            }),
        );
        blks.insert(
            "6,2".to_string(),
            json!({
                "specialty": "ORE",
                "mining_status": {
                    "miners_here": 0,
                    "crowd_threshold": 2,
                    "yield_multiplier": 1.0,
                }
            }),
        );
    }

    let gather_sub = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "内圈批量采矿拥挤测试 tape:test",
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"3,2\""],
            "do": [{ "gather_batch_start": { "batch_count": 10 } }],
            "post": ["me.sleeping == false"]
        }),
        "gather",
        "test",
        true,
        None,
    );
    assert_eq!(gather_sub["ok"], json!(true), "gather submit: {gather_sub}");
    assert_eq!(
        gather_sub["crowding_hint"]["batch_crowding_exemption_pct"],
        json!(0)
    );
    assert_eq!(
        gather_sub["crowding_hint"]["divert_candidates"][0]["block"],
        json!("6,2")
    );
    assert_eq!(
        gather_sub["crowding_hint"]["divert_candidates"][0]["exemption_pct"],
        json!(30)
    );

    let blk_info = app
        .tools
        .call(
            &app.ctx,
            "hub",
            "get_block_info",
            json!({ "block": "3,2" }),
            "test",
        )
        .await;
    assert_eq!(
        blk_info["v151_crowding"]["batch_crowding_exemption_pct"],
        json!(0)
    );

    // 4. v1.5.1 Expedition specs (`VOYAGE_KIT = 20 WOOD + 15 ORE + 15 SALT + 4 RUBBER + 0 FRUIT`, Tier 1 = 6 nodes, 2 boss enemies)
    let exp_status = app
        .tools
        .call(
            &app.ctx,
            "hub",
            "get_expedition_status",
            json!({ "slug": target_slug }),
            "test",
        )
        .await;
    assert_eq!(
        exp_status["v151_specs"]["voyage_kit_recipe"]["WOOD"],
        json!(20)
    );
    assert_eq!(
        exp_status["v151_specs"]["voyage_kit_recipe"]["ORE"],
        json!(15)
    );
    assert_eq!(
        exp_status["v151_specs"]["voyage_kit_recipe"]["SALT"],
        json!(15)
    );
    assert_eq!(
        exp_status["v151_specs"]["voyage_kit_recipe"]["RUBBER"],
        json!(4)
    );
    assert_eq!(
        exp_status["v151_specs"]["voyage_kit_recipe"]["FRUIT"],
        json!(0)
    );
    assert_eq!(
        exp_status["v151_specs"]["tier1_boss"]["total_nodes"],
        json!(6)
    );
    assert_eq!(
        exp_status["v151_specs"]["tier1_boss"]["boss_enemy_count"],
        json!(2)
    );

    // 5. Same-WO `repair` (`small = -1`) simulated before `move` `max_toll` static check (`12 -> 11 <= max_toll=11`)
    {
        let mut rg = app.ctx.roster.write();
        let r = rg.res.get_mut(&target_slug).unwrap();
        r.block = Some("6,4".to_string());
        r.equipped = vec![json!({
            "slot": "vehicle",
            "recipe": "large_vehicle",
            "durability": 40,
            "max_toll": 11,
        })];
    }
    app.ctx.world.blocks.write().insert(
        "6,4".to_string(),
        json!({
            "adjacent_roads": [{ "to": "6,3", "toll": 12 }]
        }),
    );

    // Without preceding `repair`, `move` to `6,3` (`known_toll = 12 > max_toll = 11`) is blocked
    let blocked_move = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "直接过限高路段测试 tape:test",
            "budget": { "coins": 0, "toll": 12, "moves": 1 },
            "pre": ["me.block == \"6,4\""],
            "do": [{ "move": { "to": "6,3" } }],
            "post": ["me.block == \"6,3\""]
        }),
        "road",
        "test",
        true,
        None,
    );
    assert_eq!(blocked_move["ok"], json!(false));

    // With preceding `repair(to="6,3", tier="small")` (`12 - 1 = 11 <= max_toll = 11`), same-WO `move` passes!
    let repaired_move = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "同单先修路降费再通行测试 tape:test",
            "budget": { "coins": 0, "toll": 11, "moves": 1 },
            "pre": ["me.block == \"6,4\""],
            "do": [
                { "repair": { "to": "6,3", "tier": "small" } },
                { "move": { "to": "6,3" } }
            ],
            "post": ["me.block == \"6,3\""]
        }),
        "road",
        "test",
        true,
        None,
    );
    assert_eq!(
        repaired_move["ok"],
        json!(true),
        "same-WO repair + move should pass max_toll=11: {repaired_move}"
    );

    // 6. Same-WO `unequip(slot="VEHICLE")` + `move` across `toll=12 > max_toll=11` passes static check,
    //    AND `"dry_run": true` forces per-WO dry-run even when engine mode is `"live"`!
    app.ctx.engine.set_mode("live");
    let unequip_dry_move = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "同单卸车徒步过限高路段且强制单张演练 tape:test",
            "dry_run": true,
            "budget": { "coins": 0, "toll": 12, "moves": 1 },
            "pre": ["me.block == \"6,4\""],
            "do": [
                { "unequip": { "slot": "vehicle" } },
                { "move": { "to": "6,3" } }
            ],
            "post": ["me.block == \"6,3\""]
        }),
        "road",
        "test",
        true,
        None,
    );
    assert_eq!(
        unequip_dry_move["ok"],
        json!(true),
        "unequip + move with dry_run=true should pass: {unequip_dry_move}"
    );
    assert_eq!(unequip_dry_move["dry_run"], json!(true));

    // 7. `get_catalog(kind="recipes")` & `get_catalog(kind="expedition")` expose `VOYAGE_KIT` (20 WOOD + 15 ORE + 15 SALT + 4 RUBBER + 0 FRUIT)
    let cat_rec = app
        .tools
        .call(
            &app.ctx,
            "shop",
            "get_catalog",
            json!({ "kind": "recipes" }),
            "test",
        )
        .await;
    let exp_arr = cat_rec["expedition"]
        .as_array()
        .expect("get_catalog(kind=recipes) includes expedition consumables");
    let vk = exp_arr
        .iter()
        .find(|x| x.get("code").and_then(Value::as_str) == Some("VOYAGE_KIT"))
        .expect("VOYAGE_KIT present in catalog");
    assert_eq!(vk["craft_verb"], json!("expedition_craft"));
    assert_eq!(vk["cost"]["WOOD"], json!(20));
    assert_eq!(vk["cost"]["RUBBER"], json!(4));
    assert_eq!(vk["cost"]["FRUIT"], json!(0));

    // 8. Pure equipment `transfer(item=...)` allows `post: []` (exempt from bogus `delta(me.weight)`)
    //    AND supports `items["itm_..."] == null` / `roads["6,3"] > 0` expressions!
    let peer_slug = {
        let rg = app.ctx.roster.read();
        rg.res
            .keys()
            .find(|s| *s != &target_slug)
            .expect("second resident exists")
            .clone()
    };
    let item_xf_sub = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "测试纯装备转赠免 post 断言 tape:test",
            "dry_run": true,
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"6,4\""],
            "do": [{ "transfer": { "to": peer_slug, "item": "itm_aabbccdd01" } }],
            "post": []
        }),
        "store",
        "test",
        true,
        None,
    );
    assert_eq!(
        item_xf_sub["ok"],
        json!(true),
        "pure item transfer with empty post should pass: {item_xf_sub}"
    );

    let item_xf_expr = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "测试 items 与 roads 命名空间断言 tape:test",
            "dry_run": true,
            "budget": { "coins": 0, "toll": 0, "moves": 0 },
            "pre": ["me.block == \"6,4\"", "roads[\"6,3\"] > 0"],
            "do": [{ "transfer": { "to": peer_slug, "item": "itm_aabbccdd02" } }],
            "post": ["items[\"itm_aabbccdd02\"] == null"]
        }),
        "store",
        "test",
        true,
        None,
    );
    assert_eq!(
        item_xf_expr["ok"],
        json!(true),
        "items & roads namespace expressions should pass lint: {item_xf_expr}"
    );

    // 9. Multi-hop `move` + new `reclaim` without `coins` checks destination ring `required_coins` (`4,2` = Ring 1 = `6500c` > `budget.coins = 3000c`!)
    {
        let mut rg = app.ctx.roster.write();
        let r = rg.res.get_mut(&target_slug).unwrap();
        r.block = Some("3,3".to_string());
        r.equipped.clear();
    }
    let underbudget_reclaim = app.ctx.engine.submit(
        &json!({
            "acct": target_slug,
            "why": "模拟 WO-1207-buy-4673320 误把 4,2 当第2环 3000c 开垦 tape:test",
            "dry_run": true,
            "budget": { "coins": 3000, "toll": 5, "moves": 2 },
            "pre": ["me.block == \"3,3\""],
            "do": [
                { "move": { "to": "3,2" } },
                { "move": { "to": "4,2" } },
                { "reclaim": { "gx": 14, "gy": 1 } }
            ],
            "post": ["me.block == \"4,2\""]
        }),
        "buy",
        "test",
        true,
        None,
    );
    assert_eq!(underbudget_reclaim["ok"], json!(false));
    let rec_errs = serde_json::to_string(&underbudget_reclaim["errors"]).unwrap();
    assert!(
        rec_errs.contains("6500") && rec_errs.contains("第 1 环"),
        "expected Ring 1 6500c budget interception, got: {rec_errs}"
    );

    let quote_42 = app
        .tools
        .call(
            &app.ctx,
            "buy",
            "get_grid_quote",
            json!({ "block": "4,2" }),
            "test",
        )
        .await;
    assert_eq!(quote_42["ring_formula_quote"]["ring"], json!(1));
    assert_eq!(
        quote_42["ring_formula_quote"]["required_coins"],
        json!(6500)
    );

    // 10. With no awake resident anywhere (all sleeping), a live probe is impossible: the
    //     cached `our_listings` snapshot must be preserved instead of being wiped to `[]`.
    {
        let cached = json!([
            { "id": "lst_cached_01", "seller_id": "res_abcdef", "grid": "A:6,4:1,1" }
        ]);
        {
            let mut rg = app.ctx.roster.write();
            for r in rg.res.values_mut() {
                r.status = "sleeping".to_string();
            }
        }
        app.ctx
            .world
            .market
            .write()
            .insert("6,4".to_string(), json!({ "our_listings": cached.clone() }));
        let fallback = app.ctx.fetch_our_listings_in_block("6,4").await;
        assert_eq!(
            json!(fallback),
            cached,
            "cached our_listings must survive when no awake probe token exists"
        );

        // The user-visible `get_market(our_only=true)` fast path must preserve the same snapshot.
        let market = app
            .tools
            .call(
                &app.ctx,
                "shop",
                "get_market",
                json!({ "block": "6,4", "our_only": true }),
                "test",
            )
            .await;
        assert_eq!(
            market["our_listings"], cached,
            "get_market(our_only) must not wipe cached listings while everyone sleeps: {market}"
        );
    }

    // 11. An awake probe token exists in `9,9`, but no roster/tracked/cached seller maps there:
    //     keep the cached snapshot instead of destructively wiping it.
    {
        let cached = json!([
            { "id": "lst_cached_02", "seller_id": "res_not_in_roster", "grid": "A:9,9:1,1" }
        ]);
        {
            let mut rg = app.ctx.roster.write();
            for r in rg.res.values_mut() {
                r.status = "sleeping".to_string();
                r.items.clear();
            }
            let r = rg.res.get_mut(&target_slug).unwrap();
            r.status = "awake".to_string();
            r.block = Some("9,9".to_string());
            r.lane = "farm".to_string();
        }
        app.ctx.world.active_sellers_by_block.write().clear();
        app.ctx
            .world
            .market
            .write()
            .insert("9,9".to_string(), json!({ "our_listings": cached.clone() }));
        let fallback = app.ctx.fetch_our_listings_in_block("9,9").await;
        assert_eq!(
            json!(fallback),
            cached,
            "cached our_listings must survive when no candidate seller maps to the block"
        );
    }

    // 12. Conversely, once a live seller probe succeeds with `200 OK` empty, stale cached
    //     listings for that seller must be cleared (do not turn the fail-safe into a ghost cache).
    {
        let target_rid = {
            let rg = app.ctx.roster.read();
            rg.res
                .get(&target_slug)
                .and_then(|r| r.rid.clone())
                .expect("target resident has a rid")
        };
        let stale = json!([
            { "id": "lst_cached_03", "seller_id": target_rid, "grid": "A:9,9:1,1" }
        ]);
        app.ctx.world.market.write().insert(
            "9,9".to_string(),
            json!({ "our_listings": stale, "updated_at": 1.0 }),
        );
        app.ctx.world.active_sellers_by_block.write().insert(
            "9,9".to_string(),
            [target_slug.clone()].into_iter().collect(),
        );
        let live = app.ctx.fetch_our_listings_in_block("9,9").await;
        assert!(
            live.is_empty(),
            "a successful empty seller probe must clear stale cache, got: {live:?}"
        );
    }

    // 13. `awake_blocks()` remembers only the first awake slug per block. If that slug has no
    //     credential (partially imported roster / stale roster entry), block scanning must fall
    //     through to another awake teammate in the same block instead of giving up on the block.
    {
        {
            let mut rg = app.ctx.roster.write();
            for r in rg.res.values_mut() {
                r.status = "sleeping".to_string();
            }
            let mut ghost = Resident::new("aaaa_ghost", "intel");
            ghost.status = "awake".to_string();
            ghost.block = Some("3,3".to_string());
            rg.res.insert(ghost.slug.clone(), ghost);
            let shop = rg.res.get_mut("mshop").expect("demo roster has mshop");
            shop.status = "awake".to_string();
            shop.block = Some("3,3".to_string());
        }
        assert_eq!(
            app.ctx.awake_blocks().get("3,3").map(String::as_str),
            Some("aaaa_ghost"),
            "test premise: the credential-less ghost must be the block's first awake slug"
        );
        assert!(
            app.ctx.scan_block("3,3").await,
            "scan_block must skip the credential-less awake probe and use mshop's credential"
        );
    }

    app.shutdown();
}

// 4. `reasoning_effort` is always on the wire and always "none".
//
// CodeFlow DeepSeek-V4.1-Flash spends the whole `max_tokens` budget on hidden
// reasoning when the field is omitted (or low/medium/high), returning empty
// `length` content. `LlmClient::request_body` is the only body builder, so a
// regression here silently re-enables paid-for empty answers.
#[test]
fn request_body_always_sends_reasoning_effort_none() {
    use mingyue_core::llm::{wire_reasoning_effort, LlmClient};
    let msgs = vec![json!({"role": "user", "content": "hi"})];
    // Measured on the gateway: "NONE"/"off"/" none"/"" are rejected with
    // upstream_error and an omitted field thinks -- only the exact lowercase
    // "none" is accepted, so every configured/override value must become it.
    for configured in [
        Value::Null,
        json!(""),
        json!("low"),
        json!("high"),
        json!("NONE"),
        json!("off"),
        json!(" none"),
        json!("minimal"),
    ] {
        let client = LlmClient::from_config(&json!({
            "base_url": "https://codeflow.sh/v1",
            "model": "deepseek-ai/DeepSeek-V4.1-Flash",
            "api_key": "test-key",
            "reasoning_effort": configured,
        }));
        for override_effort in [
            None,
            Some("low"),
            Some("high"),
            Some("none"),
            Some("NONE"),
            Some("off"),
            Some(" disabled"),
        ] {
            let body = client.debug_request_body(&msgs, &[], None, override_effort);
            assert_eq!(
                body.get("reasoning_effort").and_then(Value::as_str),
                Some("none"),
                "configured={configured} override={override_effort:?}"
            );
        }
    }
    for requested in [
        None,
        Some(""),
        Some("off"),
        Some("low"),
        Some("medium"),
        Some("max"),
        Some("NONE"),
        Some("None"),
        Some("none "),
        Some(" none"),
    ] {
        assert_eq!(wire_reasoning_effort(requested), "none", "{requested:?}");
    }
    // Tool rounds carry tools/tool_choice and still pin the effort.
    let body = LlmClient::from_config(&json!({
        "base_url": "https://codeflow.sh/v1",
        "model": "m",
        "api_key": "k",
    }))
    .debug_request_body(&msgs, &[json!({"type": "function"})], Some("auto"), None);
    assert_eq!(body["reasoning_effort"], json!("none"));
    assert_eq!(body["tool_choice"], json!("auto"));
}

// 5. CodeFlow advice published by the RPM hammer reaches the lane prompt.
//
// `state/mingyue/playbook.md` is written by scripts/continuous/rpm-hammer.py;
// before `tools::playbook_block` existed nothing read it, so every advisor
// answer was produced and dropped (答完即丢).  The block must be bounded and
// must not appear at all when the file is missing/empty.
#[tokio::test]
async fn playbook_block_feeds_codeflow_advice_into_lane_prompt() {
    let tmp = TempCoreDir::new("playbook");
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
        mode_override: Some("observe".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();
    app.ctx.engine.set_paused(true);

    assert_eq!(mingyue_core::tools::playbook_block(&app.ctx, 10), "");

    let dir = state_dir.join("mingyue");
    fs::create_dir_all(&dir).unwrap();
    let mut body = String::from(
        "# 团队顾问建议\n<!-- ts=1 unique=2 -->\n- [code] 把 WorldCache 键改为 u64 哈希\n",
    );
    for i in 0..20 {
        body.push_str(&format!("- [lint] 建议 {i}\n"));
    }
    fs::write(dir.join("playbook.md"), body).unwrap();

    let block = mingyue_core::tools::playbook_block(&app.ctx, 10);
    assert!(
        block.contains("[code] 把 WorldCache 键改为 u64 哈希"),
        "{block}"
    );
    assert!(!block.contains("<!--"), "{block}");
    assert_eq!(block.lines().count(), 10, "{block}");

    let prompt = mingyue_core::tools::system_prompt_for(&app.ctx, "hub");
    assert!(
        prompt.contains("顾问建议"),
        "lane prompt lost the CodeFlow block"
    );
    assert!(prompt.contains("u64 哈希"));
}

// 6. A lane is shown each CodeFlow advisor line once.
//
// The playbook is rewritten on every hammer tick and every lane turn rebuilds
// its prompt, so re-injecting the same 10 lines re-paid their prompt tokens on
// every turn for advice the lane had already seen (pure token waste).  Only
// lines the lane has not been shown yet are injected; a new line still is.
#[tokio::test]
async fn playbook_injection_is_deduped_per_lane() {
    let tmp = TempCoreDir::new("playbook-dedupe");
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
        mode_override: Some("observe".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();
    app.ctx.engine.set_paused(true);

    let dir = state_dir.join("mingyue");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("playbook.md"),
        "# 顾问建议\n- [code] 第一条建议\n- [lint] 第二条建议\n",
    )
    .unwrap();

    // 1) The real lane prompt path injects the advice once...
    let prompt = mingyue_core::tools::system_prompt_for(&app.ctx, "hub");
    assert!(
        prompt.contains("顾问建议"),
        "lane prompt lost the CodeFlow block"
    );
    assert!(
        prompt.contains("第一条建议") && prompt.contains("第二条建议"),
        "{prompt}"
    );
    // ...and not again on the next turn (the playbook is rewritten every tick
    // and every turn rebuilds the prompt; re-sending costs prompt tokens for
    // advice the lane already saw).
    let prompt2 = mingyue_core::tools::system_prompt_for(&app.ctx, "hub");
    assert!(
        !prompt2.contains("第一条建议"),
        "seen line re-injected into prompt"
    );
    // 2) Another lane has not seen them yet.
    let other = mingyue_core::tools::playbook_block_new_for_lane(&app.ctx, "farm", 10);
    assert!(other.contains("第一条建议"), "{other}");
    // 3) A newly published line still reaches the lane that saw the rest.
    fs::write(
        dir.join("playbook.md"),
        "# 顾问建议\n- [code] 第一条建议\n- [lint] 第二条建议\n- [core] 第三条新建议\n",
    )
    .unwrap();
    let prompt3 = mingyue_core::tools::system_prompt_for(&app.ctx, "hub");
    assert!(
        prompt3.contains("第三条新建议"),
        "fresh line missing from prompt"
    );
    assert!(!prompt3.contains("第一条建议"), "{prompt3}");
    // Already shown via the prompt path: nothing left for this lane.
    let third = mingyue_core::tools::playbook_block_new_for_lane(&app.ctx, "hub", 10);
    assert_eq!(third, "", "{third}");
}

// Warm-snapshot restore must stay whitelist-only and keep its per-field coercion:
// it runs on every restart, so a dropped or mis-typed key silently resets a resident.
#[test]
fn apply_warm_snapshot_restores_whitelisted_fields_only() {
    use mingyue_core::roster::WARM_SNAPSHOT_FIELDS;
    let sn = json!({
        "rid": "r-1",
        "nickname": "小鲸",
        "block": "3,3",
        "status": "error",
        "coins": 12,
        "tc": 3,
        "hunger": 40.5,
        "weight": 5,
        "max_weight": 50,
        "inv": {"APPLE": 2},
        "goods": {"w1": {"APPLE": 1}},
        "skills": ["agri_planting"],
        "grids": [{"x": 1}],
        "seeds": ["CORN"],
        "plots": [{"p": 1}],
        "items": [{"i": 1}],
        "equipped": [{"e": 1}],
        "trip_counts": {"farm": 4},
        "recent_meals": ["CORN_CAKE"],
        "trade_unlocked": true,
        "gather_count": 7,
        "active_quests": [{"q": 1}],
        "reclaim_sites": [{"r": 1}],
        "auto_pay_tax": false,
        "merchant_ban_sec": 90,
        // Wrong types for whitelisted keys: ignored, defaults kept.
        "coins_typo": 1,
        "nickname_bad": 5,
        // Non-whitelisted key must never leak into the resident.
        "error": "stale boom",
        "updated_at": 123.0,
        "detail_at": 99.0,
    });
    let mut r = Resident::new("aaaa_test", "intel");
    r.detail_at = 99.0;
    r.apply_warm_snapshot(sn.as_object().unwrap());
    assert_eq!(r.rid.as_deref(), Some("r-1"));
    assert_eq!(r.nickname, "小鲸");
    assert_eq!(r.block.as_deref(), Some("3,3"));
    assert_eq!(r.status, "unknown", "'error' must be normalized to unknown");
    assert_eq!(r.coins, Some(12));
    assert_eq!(r.tc, Some(3));
    assert_eq!(r.hunger, Some(40.5));
    assert_eq!(r.weight, Some(5));
    assert_eq!(r.max_weight, Some(50));
    assert_eq!(r.inv.get("APPLE"), Some(&2));
    assert_eq!(r.goods.get("w1").and_then(|m| m.get("APPLE")), Some(&1));
    assert_eq!(r.skills, vec!["agri_planting".to_string()]);
    assert_eq!(r.grids.len(), 1);
    assert_eq!(r.seeds.len(), 1);
    assert_eq!(r.plots.len(), 1);
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.equipped.len(), 1);
    assert_eq!(r.trip_counts.get("farm"), Some(&4));
    assert_eq!(r.recent_meals, vec!["CORN_CAKE".to_string()]);
    assert_eq!(r.trade_unlocked, Some(true));
    assert_eq!(r.gather_count, Some(7));
    assert_eq!(r.active_quests.len(), 1);
    assert_eq!(r.reclaim_sites.len(), 1);
    assert_eq!(r.auto_pay_tax, Some(false));
    assert_eq!(r.merchant_ban_sec, 90);
    assert_eq!(r.detail_at, 0.0, "warm restore must force a detail refresh");
    // Keys outside the whitelist are untouched by the snapshot.
    assert_eq!(r.error, None);
    assert_eq!(r.updated_at, 0.0);

    // Every mapped key is applied at most once, and only through the table.
    let mut keys: Vec<&str> = WARM_SNAPSHOT_FIELDS.iter().map(|(k, _)| *k).collect();
    let n = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), n, "duplicate key in WARM_SNAPSHOT_FIELDS");
}

// Tool-argument validation must come back as a structured `ok: false` error, and
// an MCP `tools/call` with such arguments must be flagged `isError` — otherwise
// a lane sees a "successful" empty result and retries the same bad call forever.
#[tokio::test]
async fn tool_argument_validation_failure_returns_error_code() {
    let tmp = TempCoreDir::new("tool-arg-errors");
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
        mode_override: Some("observe".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();
    app.ctx.engine.set_paused(true);

    // 1) Direct tool call: `kind=skill` without `skill_id` is rejected before any
    //    network traffic, with a non-empty error string.
    let registry = ToolRegistry::new_with_builtins();
    let out = registry
        .call(
            &app.ctx,
            "farm",
            "auto_exam",
            json!({"acct": "aaaa_test", "kind": "skill"}),
            "farm",
        )
        .await;
    assert_eq!(out["ok"], json!(false), "{out}");
    assert_eq!(out["error"], json!("技能考试要给 skill_id"), "{out}");

    // 2) An unknown exam kind is rejected too (no execution path is reached).
    let out = registry
        .call(
            &app.ctx,
            "farm",
            "auto_exam",
            json!({"acct": "aaaa_test", "kind": "nonsense"}),
            "farm",
        )
        .await;
    assert_eq!(out["ok"], json!(false), "{out}");
    assert!(
        out["error"]
            .as_str()
            .is_some_and(|e| e.contains("无效的考试类型")),
        "{out}"
    );

    // 3) The same bad call through MCP `tools/call` must be an error result, not
    //    a silent success.
    let mcp = mingyue_core::McpServer::new(
        app.ctx.clone(),
        Arc::new(registry),
        "http://127.0.0.1:0/mcp",
        state_dir.join("mcp.json"),
    );
    let tok = mcp.token();
    let outcome = mcp
        .handle_post(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}
            }),
            Some(&tok),
            false,
        )
        .await;
    let sid = outcome.session_id.expect("initialize must open a session");
    // The lane must be possessed first, otherwise `tools/call` is rejected with a
    // lease error before argument validation ever runs.
    let possess = mcp
        .handle_post(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "possess", "arguments": {"agent": "farm"}}
            }),
            Some(&sid),
            false,
        )
        .await;
    let possess = possess.body.expect("possess must answer");
    assert_eq!(possess["result"]["isError"], json!(false), "{possess}");

    let outcome = mcp
        .handle_post(
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "auto_exam", "arguments": {"agent": "farm", "acct": "aaaa_test", "kind": "skill"}}
            }),
            Some(&sid),
            false,
        )
        .await;
    let body = outcome.body.expect("tools/call must answer");
    assert_eq!(body["result"]["isError"], json!(true), "{body}");
    assert_eq!(
        body["result"]["structuredContent"]["error"],
        json!("技能考试要给 skill_id"),
        "{body}"
    );
}

// `tools/list` is served from a per-session-kind cache: the first call builds the payload,
// later calls on any session return it, and `invalidate_tools_cache` forces a rebuild.
#[tokio::test]
async fn tools_list_is_cached_and_invalidatable() {
    let tmp = TempCoreDir::new("tools-list-cache");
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
        mode_override: Some("observe".to_string()),
        no_llm: true,
        advertised_mcp_url: "http://127.0.0.1:0/mcp".to_string(),
    })
    .await
    .unwrap();
    app.ctx.engine.set_paused(true);

    // Register a custom tool *before* the server is built: it must show up in `tools/list`.
    app.tools.register_tool(Arc::new(TimedReadOnlyTool {
        name: "cache_probe_tool",
        delay_ms: 0,
        idx: 0,
    }));
    let mcp = mingyue_core::McpServer::new(
        app.ctx.clone(),
        app.tools.clone(),
        "http://127.0.0.1:0/mcp",
        state_dir.join("mcp.json"),
    );

    let list = |full: bool| {
        let mcp = mcp.clone();
        async move {
            let init = mcp
                .handle_post(
                    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                           "params": {"protocolVersion": "2025-03-26", "capabilities": {},
                                      "clientInfo": {"name": "t", "version": "1"}}}),
                    None,
                    full,
                )
                .await;
            let sid = init.session_id.expect("initialize must open a session");
            let out = mcp
                .handle_post(
                    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                    Some(&sid),
                    full,
                )
                .await;
            let body = out.body.expect("tools/list must answer");
            body["result"]["tools"]
                .as_array()
                .expect("tools must be an array")
                .len()
        }
    };

    let compact = list(false).await;
    let full = list(true).await;
    assert_eq!(compact, 6, "compact session advertises 6 possession tools");
    assert!(full > compact, "full session advertises the registry tools");

    // Served from cache: an empty cache entry is rebuilt only on demand, so a second
    // call must be identical and must not be influenced by mutating the slot.
    assert_eq!(list(false).await, compact);
    assert_eq!(list(true).await, full);

    mcp.invalidate_tools_cache();
    assert_eq!(list(false).await, compact, "invalidation must rebuild, not lose");
    assert_eq!(list(true).await, full);
}

#[test]
fn goal_first_eval_only_baselines_and_never_fires() {
    use mingyue_core::{Bus, Roster, Team};
    let dir = TempCoreDir::new("goal_first_eval");
    let mk_roster = |dirty: Arc<DirtyTracker>| {
        Arc::new(Roster::new(
            json!({"lanes": [{"id": "field", "residents": [], "brain": true}]}),
            &[],
            &dir.path,
            dirty,
        ))
    };

    // 恢复路径：磁盘上的目标缺 `last`，且条件当前成立。
    fs::write(
        dir.path.join("goals.json"),
        r#"{"goals":[{"id":"g000000001","name":"coins","expr":"team.coins >= 0","lane":"field","message":"m","once":true,"enabled":true,"fired":0,"fired_at":null}]}"#,
    )
    .unwrap();

    let dirty = Arc::new(DirtyTracker::new());
    let bus = Arc::new(Bus::new(None, 100));
    let team = Team::new(&dir.path, bus, mk_roster(dirty.clone()), dirty);

    team.check_goals();
    let g = &team.goals()[0];
    assert_eq!(g.get("fired").and_then(Value::as_i64), Some(0), "{g}");
    assert_eq!(g.get("last").and_then(Value::as_bool), Some(true), "{g}");
    assert_eq!(g.get("enabled").and_then(Value::as_bool), Some(true), "{g}");
}
