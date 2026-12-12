//! Pluggable Deterministic Routine Runner (`RoutineRunner`, `RoutineTask`, `register_routine`)
//! implementing all 15 Mingyue background automation routines with zero busy-polling.

use crate::context::HubContext;
use crate::roster::{is_edible_code, Resident, EDIBLE_CODES};
use crate::util::{now_sec, read_json_file};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use wt_protocol::{batch_mining_crowding_exemption_pct, grid_block, BlockCoord, DEFAULT_GRID_DIM};

/// Pluggable background routine interface.
///
/// New deterministic automations can implement [`RoutineTask`] and register via
/// [`RoutineRunner::register_routine`] without modifying the scheduler loop.
pub trait RoutineTask: Send + Sync {
    /// Unique identifier for telemetry and cooldowns (e.g. `"resident_tick"`, `"market_watch"`).
    fn id(&self) -> &str;

    /// Base execution interval in milliseconds.
    fn interval_ms(&self) -> u64;

    /// Whether this routine is currently enabled under `ctx`.
    fn enabled(&self, ctx: &HubContext) -> bool {
        let _ = ctx;
        true
    }

    /// Execute one non-blocking tick.
    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

struct RoutineMeta {
    runs: u64,
    last_at: f64,
}

/// Event-driven & interval-driven manager for [`RoutineTask`] plugins.
pub struct RoutineRunner {
    order: RwLock<Vec<String>>,
    tasks: RwLock<HashMap<String, Arc<dyn RoutineTask>>>,
    stats: Mutex<HashMap<String, RoutineMeta>>,
    initial_sweep_done: Arc<AtomicBool>,
}

impl Default for RoutineRunner {
    fn default() -> Self {
        Self::new_with_builtins()
    }
}

impl RoutineRunner {
    pub fn new_with_builtins() -> Self {
        let runner = Self {
            order: RwLock::new(Vec::new()),
            tasks: RwLock::new(HashMap::new()),
            stats: Mutex::new(HashMap::new()),
            initial_sweep_done: Arc::new(AtomicBool::new(false)),
        };
        runner.register_routine(Arc::new(ResidentTickRoutine::new()));
        runner.register_routine(Arc::new(MarketWatchRoutine::new()));
        runner.register_routine(Arc::new(ForumWatchRoutine));
        runner.register_routine(Arc::new(GoalEvalRoutine));
        runner.register_routine(Arc::new(MerchantFulfillRoutine));
        runner.register_routine(Arc::new(RoadSniperRoutine::new()));
        runner.register_routine(Arc::new(HousekeepingRoutine::new()));
        runner
    }

    /// Register or replace a [`RoutineTask`] plugin.
    pub fn register_routine(&self, task: Arc<dyn RoutineTask>) {
        let id = task.id().to_string();
        {
            let mut ord = self.order.write();
            if !ord.contains(&id) {
                ord.push(id.clone());
            }
        }
        self.tasks.write().insert(id, task);
    }

    pub fn is_initial_sweep_done(&self) -> bool {
        self.initial_sweep_done.load(Ordering::Acquire)
    }

    /// Trigger an immediate full `/me` sweep of all residents (or a single resident).
    pub fn request_sweep_all(&self, ctx: &HubContext, detail: bool) {
        for r in ctx.roster.all_residents() {
            ctx.world.sweep_soon(&r.slug, detail);
        }
    }

    /// Spawn the fast/slow `/me` sweep loop and all registered [`RoutineTask`] loops.
    pub fn spawn_all(self: &Arc<Self>, ctx: Arc<HubContext>, shutdown: watch::Receiver<bool>) {
        // 1. Dedicated fast/slow `/me` sweep task woken instantly by `ctx.world.sweep_notify`
        {
            let runner = self.clone();
            let ctx_clone = ctx.clone();
            let mut rx = shutdown.clone();
            tokio::spawn(async move {
                runner.sweep_loop(ctx_clone, &mut rx).await;
            });
        }

        // 2. Registered pluggable RoutineTask loops
        let task_list: Vec<Arc<dyn RoutineTask>> = {
            let ord = self.order.read();
            let map = self.tasks.read();
            ord.iter().filter_map(|id| map.get(id).cloned()).collect()
        };

        for task in task_list {
            let runner = self.clone();
            let ctx_clone = ctx.clone();
            let mut rx = shutdown.clone();
            tokio::spawn(async move {
                // Wait briefly for initial sweep to populate snapshots (up to 4s)
                let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
                while !runner.is_initial_sweep_done() && tokio::time::Instant::now() < wait_deadline
                {
                    tokio::select! {
                        _ = rx.changed() => if *rx.borrow() { return; },
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }

                loop {
                    if *rx.borrow() {
                        break;
                    }
                    if task.enabled(&ctx_clone) {
                        task.tick(&ctx_clone).await;
                        let mut st = runner.stats.lock();
                        let entry = st.entry(task.id().to_string()).or_insert(RoutineMeta {
                            runs: 0,
                            last_at: 0.0,
                        });
                        entry.runs += 1;
                        entry.last_at = now_sec();
                    }
                    let wait_ms = task.interval_ms().max(250);
                    tokio::select! {
                        _ = rx.changed() => {
                            if *rx.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                    }
                }
            });
        }
    }

    async fn sweep_loop(&self, ctx: Arc<HubContext>, shutdown: &mut watch::Receiver<bool>) {
        // Initial startup pass: sweep awake/unknown residents first with crisp 50ms pacing so hot-restarts calibrate `/me` in ~2-3s!
        let mut init_res = ctx.roster.all_residents();
        init_res.sort_by_key(|r| if r.status == "sleeping" { 1 } else { 0 });
        let init_gap_sec = if ctx.demo { 0.01 } else { 0.05 };

        for r_init in init_res {
            let slug = r_init.slug;
            if *shutdown.borrow() {
                return;
            }
            if ctx.world.upstream_cool_until() > now_sec() {
                break;
            }
            ctx.sweep_one(&slug).await;
            tokio::select! {
                _ = shutdown.changed() => if *shutdown.borrow() { return; },
                _ = tokio::time::sleep(Duration::from_secs_f64(init_gap_sec)) => {}
            }
        }
        self.initial_sweep_done.store(true, Ordering::Release);
        ctx.dirty.bump_state();
        ctx.dirty.bump_assets();

        // Event-driven due-resident sweep loop
        loop {
            if *shutdown.borrow() {
                break;
            }
            let now = now_sec();
            let cool_until = ctx.world.upstream_cool_until();
            if cool_until > now {
                let sleep_s = (cool_until - now).clamp(0.2, 5.0);
                tokio::select! {
                    _ = shutdown.changed() => if *shutdown.borrow() { break; },
                    _ = tokio::time::sleep(Duration::from_secs_f64(sleep_s)) => {}
                }
                continue;
            }

            let all_res = ctx.roster.all_residents();
            let mut next_due_slug: Option<(String, f64)> = None;
            let mut min_wait = 15.0_f64;

            {
                let ns = ctx.world.next_sweep.lock();
                for r in &all_res {
                    let due = ns.get(&r.slug).copied().unwrap_or(0.0);
                    if due <= now {
                        match next_due_slug {
                            None => next_due_slug = Some((r.slug.clone(), due)),
                            Some((_, best_due)) if due < best_due => {
                                next_due_slug = Some((r.slug.clone(), due));
                            }
                            _ => {}
                        }
                    } else {
                        min_wait = min_wait.min(due - now);
                    }
                }
            }

            if let Some((slug, _)) = next_due_slug {
                // Register interest before sweeping so concurrent `sweep_soon` isn't missed
                ctx.sweep_one(&slug).await;
                let step_gap = ctx
                    .routines_cfg()
                    .get("sweep_gap_sec")
                    .and_then(Value::as_f64)
                    .unwrap_or(if ctx.demo { 0.02 } else { 0.4 })
                    .clamp(0.01, 2.0);
                tokio::select! {
                    _ = shutdown.changed() => if *shutdown.borrow() { break; },
                    _ = tokio::time::sleep(Duration::from_secs_f64(step_gap)) => {}
                }
            } else {
                let notified = ctx.world.sweep_notify.notified();
                tokio::select! {
                    _ = shutdown.changed() => if *shutdown.borrow() { break; },
                    _ = notified => {}
                    _ = tokio::time::sleep(Duration::from_secs_f64(min_wait.clamp(0.1, 15.0))) => {}
                }
            }
        }
    }

    pub fn state(&self, ctx: &HubContext) -> Value {
        let rcfg = ctx.routines_cfg();
        let st = self.stats.lock();
        let mut tasks_json = Map::new();
        for id in self.order.read().iter() {
            if let Some(m) = st.get(id) {
                tasks_json.insert(
                    id.clone(),
                    json!({
                        "runs": m.runs,
                        "last_at": m.last_at,
                    }),
                );
            }
        }
        json!({
            "sweeps": ctx.world.sweeps.load(Ordering::Relaxed),
            "initial_sweep_done": self.is_initial_sweep_done(),
            "forum_state": *ctx.world.forum_state.read(),
            "hunger": rcfg.get("hunger").and_then(|x| x.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
            "harvest": rcfg.get("harvest").and_then(|x| x.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
            "orchard": rcfg.get("orchard").and_then(|x| x.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
            "tax": rcfg.get("tax").and_then(|x| x.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
            "market": rcfg.get("market").and_then(|x| x.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
            "tasks": tasks_json,
        })
    }
}

// ============================================================================
// Helper functions for deterministic routines
// ============================================================================

#[inline]
fn grid_in_block(gid: &str, blk: &str) -> bool {
    grid_block(gid).map_or(false, |b| b.to_string() == blk)
}

fn resident_busy(ctx: &HubContext, r: &Resident) -> bool {
    if r.current_op.is_some() || r.queued > 0 {
        return true;
    }
    ctx.engine.pending_list().iter().any(|p| p.acct == r.slug)
}

fn team_total_edible_food(ctx: &HubContext) -> i64 {
    let mut total = 0i64;
    for r in ctx.roster.all_residents() {
        total += r.food_count();
    }
    for (_, gw) in ctx.roster.freshest_grids() {
        if let Some(st) = gw.get("storage").and_then(Value::as_object) {
            total += st.get("fruit").and_then(Value::as_i64).unwrap_or(0);
        }
        if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
            for (code, qs) in gd {
                if is_edible_code(code) {
                    total += qs
                        .as_object()
                        .map(|m| m.values().filter_map(Value::as_i64).sum::<i64>())
                        .unwrap_or(0);
                }
            }
        }
    }
    total
}

fn submit_routine_wo(
    ctx: &Arc<HubContext>,
    r: &Resident,
    tag: &str,
    why: &str,
    steps: Vec<Value>,
) -> bool {
    submit_routine_wo_with_post(ctx, r, tag, why, steps, None)
}

fn submit_routine_wo_with_post(
    ctx: &Arc<HubContext>,
    r: &Resident,
    tag: &str,
    why: &str,
    steps: Vec<Value>,
    custom_post: Option<Vec<Value>>,
) -> bool {
    let mut pre = Vec::new();
    if let Some(ref blk) = r.block {
        if !steps.first().map_or(false, |s| s.get("wake").is_some()) {
            pre.push(Value::String(format!("me.block == \"{blk}\"")));
        }
    }
    let has_only_bookends = steps
        .iter()
        .all(|s| s.get("wake").is_some() || s.get("sleep").is_some());
    let post = custom_post.unwrap_or_else(|| {
        if has_only_bookends {
            Vec::new()
        } else if steps.iter().any(|s| s.get("eat").is_some()) {
            vec![json!("me.hunger > 0")]
        } else {
            vec![json!("me.sleeping == false")]
        }
    });
    let why_tagged = if why.contains("tape:") {
        why.to_string()
    } else {
        format!("{why} tape:routine")
    };
    let spec = json!({
        "acct": r.slug,
        "why": why_tagged,
        "budget": { "coins": 0, "toll": 0, "moves": 0 },
        "pre": pre,
        "do": steps,
        "post": post,
        "deadline_min": 10,
    });
    let res = ctx
        .engine
        .submit(&spec, &r.lane, &format!("routine:{tag}"), true, None);
    res.get("ok").and_then(Value::as_bool) == Some(true)
}

#[derive(Debug, Clone)]
struct FoodChoice {
    code: String,
    quality: Option<String>,
    from_warehouse: Option<String>,
    repeats: usize,
}

/// Pick the least-repeated meal from carried inventory or a same-block accessible warehouse.
fn pick_best_food(
    r: &Resident,
    same_block_whs: &[(String, Map<String, Value>)],
    hunger: f64,
) -> Option<FoodChoice> {
    let recent_3: Vec<&str> = r.recent_meals.iter().take(3).map(String::as_str).collect();
    let count_rep = |code: &str| -> usize { recent_3.iter().filter(|&&m| m == code).count() };

    let mut candidates: Vec<(i32, FoodChoice)> = Vec::new();
    let tier_order = ["NORMAL", "FINE", "RARE"];

    // 1. Carried cooked/edible goods
    for &code in EDIBLE_CODES {
        if let Some(qmap) = r.goods.get(code) {
            for &tier in &tier_order {
                if qmap.get(tier).copied().unwrap_or(0) > 0 {
                    let rep = count_rep(code);
                    // Lower score is better: 0 repeats -> 0..5, 1 repeat -> 20+, etc.
                    let tier_pen = match tier {
                        "NORMAL" => 0,
                        "FINE" => 2,
                        _ => 4,
                    };
                    let score = (rep as i32) * 25 + tier_pen;
                    candidates.push((
                        score,
                        FoodChoice {
                            code: code.to_string(),
                            quality: Some(tier.to_string()),
                            from_warehouse: None,
                            repeats: rep,
                        },
                    ));
                    break;
                }
            }
        }
    }

    // 2. Same-block warehouse edible goods
    for (gid, gw) in same_block_whs {
        if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
            for &code in EDIBLE_CODES {
                if let Some(qmap) = gd.get(code).and_then(Value::as_object) {
                    for &tier in &tier_order {
                        if qmap.get(tier).and_then(Value::as_i64).unwrap_or(0) > 0 {
                            let rep = count_rep(code);
                            let tier_pen = match tier {
                                "NORMAL" => 1,
                                "FINE" => 3,
                                _ => 5,
                            };
                            let score = (rep as i32) * 25 + tier_pen + 3; // slight preference for carried
                            candidates.push((
                                score,
                                FoodChoice {
                                    code: code.to_string(),
                                    quality: Some(tier.to_string()),
                                    from_warehouse: Some(gid.clone()),
                                    repeats: rep,
                                },
                            ));
                            break;
                        }
                    }
                }
            }
        }
    }

    // 3. Emergency `FRUIT` (carried or same-block warehouse) if no 0-repeat dish or hunger < 110
    let carried_fruit = r.inv.get("fruit").copied().unwrap_or(0);
    if carried_fruit > 0 {
        let rep = count_rep("FRUIT");
        let emergency_bias = if hunger < 100.0 { 15 } else { 60 };
        candidates.push((
            (rep as i32) * 25 + emergency_bias,
            FoodChoice {
                code: "FRUIT".to_string(),
                quality: None,
                from_warehouse: None,
                repeats: rep,
            },
        ));
    }
    for (gid, gw) in same_block_whs {
        let wh_fruit = gw
            .get("storage")
            .and_then(|s| s.get("fruit"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if wh_fruit > 0 {
            let rep = count_rep("FRUIT");
            let emergency_bias = if hunger < 100.0 { 18 } else { 65 };
            candidates.push((
                (rep as i32) * 25 + emergency_bias,
                FoodChoice {
                    code: "FRUIT".to_string(),
                    quality: None,
                    from_warehouse: Some(gid.clone()),
                    repeats: rep,
                },
            ));
        }
    }

    candidates.sort_by_key(|(sc, _)| *sc);
    candidates.into_iter().next().map(|(_, c)| c)
}

/// Find warehouses in `block` that `r` can access (`starter:<slug>` at `3,3`, owned, or granted).
fn accessible_warehouses_in_block(
    r: &Resident,
    block: &str,
    freshest: &BTreeMap<String, Map<String, Value>>,
    spawn_block: &str,
) -> Vec<(String, Map<String, Value>)> {
    let mut out = Vec::new();
    let my_starter = r.rid.as_deref().map(|rid| format!("starter:{rid}"));
    for (gid, gw) in freshest {
        let rel = gw.get("relation").and_then(Value::as_str).unwrap_or("");
        if rel == "starter" {
            if block == spawn_block && my_starter.as_deref() == Some(gid.as_str()) {
                out.push((gid.clone(), gw.clone()));
            }
            continue;
        }
        let bld = gw.get("building").and_then(Value::as_str).unwrap_or("");
        if bld != "WAREHOUSE" {
            continue;
        }
        if grid_in_block(gid, block) {
            out.push((gid.clone(), gw.clone()));
        }
    }
    out
}

/// Find a valid destination warehouse in `block` for `product_upper` strictly obeying `policy.warehouse_products`.
fn find_dedicated_warehouse(
    product_upper: &str,
    block: &str,
    wh_products: &BTreeMap<String, String>,
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> Option<(String, i64)> {
    // 1. Check explicit `policy.warehouse_products` mapping first
    for (gid, mapped_prod) in wh_products {
        if mapped_prod == product_upper && grid_in_block(gid, block) {
            let gw = freshest.get(gid);
            let cap = gw
                .and_then(|g| g.get("capacity"))
                .and_then(Value::as_i64)
                .unwrap_or(200);
            let used = gw.map(warehouse_total_stored).unwrap_or(0);
            if cap - used > 0 {
                return Some((gid.clone(), cap - used));
            }
        }
    }

    // 2. If `warehouse_products` is empty, allow unmapped team warehouse in `block` ONLY if empty or already holding `product_upper` alone
    if wh_products.is_empty() {
        for (gid, gw) in freshest {
            if gid.starts_with("starter:") {
                continue;
            }
            if gw.get("building").and_then(Value::as_str) != Some("WAREHOUSE") {
                continue;
            }
            if !grid_in_block(gid, block) {
                continue;
            }
            let existing = warehouse_product_set(gw);
            if existing.is_empty() || (existing.len() == 1 && existing.contains(product_upper)) {
                let cap = gw.get("capacity").and_then(Value::as_i64).unwrap_or(200);
                let used = warehouse_total_stored(gw);
                if cap - used > 0 {
                    return Some((gid.clone(), cap - used));
                }
            }
        }
    }

    None
}

fn warehouse_total_stored(gw: &Map<String, Value>) -> i64 {
    let mut sum = 0i64;
    if let Some(st) = gw.get("storage").and_then(Value::as_object) {
        for k in ["ore", "wood", "salt", "fruit"] {
            sum += st.get(k).and_then(Value::as_i64).unwrap_or(0);
        }
    }
    if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
        for qs in gd.values() {
            sum += qs
                .as_object()
                .map(|m| m.values().filter_map(Value::as_i64).sum::<i64>())
                .unwrap_or(0);
        }
    }
    sum
}

fn warehouse_product_set(gw: &Map<String, Value>) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Some(st) = gw.get("storage").and_then(Value::as_object) {
        for k in ["ore", "wood", "salt", "fruit"] {
            if st.get(k).and_then(Value::as_i64).unwrap_or(0) > 0 {
                set.insert(k.to_ascii_uppercase());
            }
        }
    }
    if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
        for (code, qs) in gd {
            let n: i64 = qs
                .as_object()
                .map(|m| m.values().filter_map(Value::as_i64).sum())
                .unwrap_or(0);
            if n > 0 {
                set.insert(code.to_ascii_uppercase());
            }
        }
    }
    set
}

// ============================================================================
// 1. ResidentTickRoutine: Hunger, Backpack, Harvest/Chop, Seed/Farm, Cook,
//    Orchard/TC/Shuttle, Newbie/Exam, Tax, Dynamic Consolidation/Gather, Sleep/Wake
// ============================================================================

pub struct ResidentTickRoutine {
    tick_seq: AtomicUsize,
}

impl ResidentTickRoutine {
    pub fn new() -> Self {
        Self {
            tick_seq: AtomicUsize::new(0),
        }
    }
}

impl Default for ResidentTickRoutine {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutineTask for ResidentTickRoutine {
    fn id(&self) -> &str {
        "resident_tick"
    }

    fn interval_ms(&self) -> u64 {
        5000
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if ctx.engine.is_paused() {
                return;
            }
            let seq = self.tick_seq.fetch_add(1, Ordering::Relaxed);
            let rcfg = ctx.routines_cfg();
            let org = ctx.org();
            let spawn_block = org
                .get("spawn_block")
                .and_then(Value::as_str)
                .unwrap_or("3,3")
                .to_string();

            let freshest = ctx.roster.freshest_grids();
            let wh_products = ctx.policy.warehouse_products();
            let total_food = team_total_edible_food(ctx);
            let residents = ctx.roster.all_residents();
            let dish_stock = team_staple_dish_stocks(&residents, &freshest);

            // Count awake sentinels in spawn_block (`3,3`) so auto-sleep always leaves >= 1 sentinel
            let mut awake_in_spawn = residents
                .iter()
                .filter(|r| r.status == "awake" && r.block.as_deref() == Some(spawn_block.as_str()))
                .count();

            let hunger_enabled = rcfg
                .get("hunger")
                .and_then(|h| h.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let base_eat_below = rcfg
                .get("hunger")
                .and_then(|h| h.get("eat_below"))
                .and_then(Value::as_f64)
                .unwrap_or(150.0);
            // Raise eat threshold when team food is plentiful!
            let effective_eat_below = if total_food >= 120 {
                base_eat_below.max(320.0)
            } else {
                base_eat_below
            };

            let harvest_enabled = rcfg
                .get("harvest")
                .and_then(|h| h.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let orchard_enabled = rcfg
                .get("orchard")
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);

            for r in &residents {
                if r.status != "awake" {
                    continue;
                }
                if resident_busy(ctx, r) {
                    continue;
                }
                let Some(ref blk) = r.block else {
                    continue;
                };

                let lane_possessed = ctx.possess.is_possessed(&r.lane);

                // (A) Hunger watchdog & zero-picky meal rotation
                // When a lane is possessed by an external MCP agent, only trigger emergency lifesaving below 80
                // and yield for 6s right after an external op so possessed agents can submit their own `eat` batch!
                if hunger_enabled {
                    if let Some(h) = r.hunger {
                        let last_op_at = r
                            .last_op
                            .as_ref()
                            .and_then(|o| o.get("at"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let yielded_to_possessor =
                            lane_possessed && h >= 55.0 && (now_sec() - last_op_at) < 6.0;
                        let res_eat_limit = if lane_possessed {
                            effective_eat_below.min(80.0)
                        } else {
                            effective_eat_below
                        };
                        if !yielded_to_possessor
                            && h < res_eat_limit
                            && !ctx.is_cooling(&r.slug, "eat")
                        {
                            let local_whs =
                                accessible_warehouses_in_block(r, blk, &freshest, &spawn_block);
                            if let Some(choice) = pick_best_food(r, &local_whs, h) {
                                // Above base_eat_below, only top up when we have a 0-repeat cooked dish
                                if h < base_eat_below
                                    || (choice.repeats == 0 && choice.code != "FRUIT")
                                {
                                    let eat_qty = if choice.code == "FRUIT" {
                                        let avail = if let Some(ref wh_gid) = choice.from_warehouse
                                        {
                                            local_whs
                                                .iter()
                                                .find(|(g, _)| g == wh_gid)
                                                .and_then(|(_, gw)| gw.get("storage"))
                                                .and_then(|s| s.get("fruit"))
                                                .and_then(Value::as_i64)
                                                .unwrap_or(1)
                                        } else {
                                            r.inv.get("fruit").copied().unwrap_or(1)
                                        };
                                        let need = (((160.0 - h).max(12.0)) / 12.0).ceil() as i64;
                                        avail.min(need).clamp(1, 8)
                                    } else {
                                        1
                                    };
                                    let mut steps = Vec::new();
                                    if let Some(ref wh_gid) = choice.from_warehouse {
                                        if choice.code == "FRUIT" {
                                            steps.push(json!({
                                                "withdraw": { "grid": wh_gid, "fruit": eat_qty }
                                            }));
                                        } else {
                                            steps.push(json!({
                                                "withdraw": {
                                                    "grid": wh_gid,
                                                    "goods": choice.code,
                                                    "quality": choice.quality.clone().unwrap_or_else(|| "NORMAL".to_string()),
                                                    "qty": 1
                                                }
                                            }));
                                        }
                                    }
                                    let mut eat_obj = Map::new();
                                    eat_obj.insert("food".into(), json!(choice.code));
                                    eat_obj.insert("qty".into(), json!(eat_qty));
                                    if let Some(ref q) = choice.quality {
                                        eat_obj.insert("quality".into(), json!(q));
                                    }
                                    steps.push(json!({ "eat": eat_obj }));
                                    if submit_routine_wo_with_post(
                                        ctx,
                                        r,
                                        "配餐",
                                        &format!(
                                            "例行配餐：{}(饱食 {:.0}) 轮换进食 {} tape:eat",
                                            r.slug, h, choice.code
                                        ),
                                        steps,
                                        Some(vec![json!("delta(me.hunger) > 0")]),
                                    ) {
                                        ctx.set_cooldown(&r.slug, "eat", 20.0);
                                        continue;
                                    }
                                }
                            } else if h < 90.0 {
                                ctx.alert_once(
                                    Some(&r.slug),
                                    "hunger",
                                    &format!(
                                        "🚨 {}（{}）饱食仅剩 {:.0}，随身与同区仓库均无口粮！",
                                        r.slug, blk, h
                                    ),
                                    Some(json!({"hunger": h, "block": blk})),
                                    300.0,
                                );
                            }
                        }
                    }
                }

                // (B) Auto-equip carried `large_backpack` ONLY when `durability > 5` (never equip fragile <=5 backpacks!)
                if !ctx.is_cooling(&r.slug, "equip_bp") {
                    let has_bp = r.equipped.iter().any(|e| {
                        (e.get("slot").and_then(Value::as_str) == Some("backpack")
                            || e.get("recipe").and_then(Value::as_str) == Some("large_backpack"))
                            && e.get("durability").and_then(Value::as_i64).unwrap_or(0) > 0
                    });
                    if !has_bp {
                        if let Some((bp_id, bp_dur)) = r
                            .items
                            .iter()
                            .filter_map(|it| {
                                let rec = it.get("recipe").and_then(Value::as_str).unwrap_or("");
                                let nm = it.get("name").and_then(Value::as_str).unwrap_or("");
                                let wh = it.get("where").and_then(Value::as_str).unwrap_or("");
                                let dur = it.get("durability").and_then(Value::as_i64).unwrap_or(0);
                                let carried = wh == "CARRIED"
                                    || (wh.is_empty() && wh != "WAREHOUSE" && wh != "STRANDED");
                                if (rec == "large_backpack" || nm == "大背包") && carried && dur > 5
                                {
                                    it.get("item_id")
                                        .and_then(Value::as_str)
                                        .map(|id| (id.to_string(), dur))
                                } else {
                                    None
                                }
                            })
                            .max_by_key(|(_, dur)| *dur)
                        {
                            let steps = vec![json!({
                                "equip": { "item": bp_id }
                            })];
                            if submit_routine_wo(
                                ctx,
                                r,
                                "穿背包",
                                &format!(
                                    "例行穿戴随身完好大背包 {bp_id}（耐久 {bp_dur}）tape:equip"
                                ),
                                steps,
                            ) {
                                ctx.set_cooldown(&r.slug, "equip_bp", 60.0);
                                ctx.world.sweep_soon(&r.slug, true);
                                continue;
                            }
                        }
                    }
                }

                // If lane is possessed by an external agent, yield autonomous harvest/farm/cook/orchard/sleep decisions to the possessor!
                if lane_possessed {
                    continue;
                }

                // (C) Auto-harvest mature crops / chop fast-growing forest
                if harvest_enabled && !ctx.is_cooling(&r.slug, "harvest") {
                    if try_auto_harvest_or_chop(ctx, r, blk, &wh_products, &freshest) {
                        ctx.set_cooldown(&r.slug, "harvest", 20.0);
                        continue;
                    }
                }

                // (D) Seed preservation (<3 propagate) & empty private field auto-replant
                if !ctx.is_cooling(&r.slug, "farm") {
                    if try_auto_propagate_or_plant(ctx, r, blk) {
                        ctx.set_cooldown(&r.slug, "farm", 30.0);
                        continue;
                    }
                }

                // (E) Standing T1 + T2 cooked dish pre-production (never mixing into non-dish warehouses)
                if !ctx.is_cooling(&r.slug, "cook") {
                    if try_auto_cook_staples(
                        ctx,
                        r,
                        blk,
                        total_food,
                        &dish_stock,
                        &wh_products,
                        &freshest,
                    ) {
                        ctx.set_cooldown(&r.slug, "cook", 40.0);
                        continue;
                    }
                }

                // (F) Newbie auto-onboarding (8 gathers + 4-step welcome NPC) & mature merchant exam renewal
                if ctx.engine.mode() == "live" && !ctx.is_cooling(&r.slug, "onboard_exam") {
                    if try_newbie_or_exam_renewal(ctx, r, blk).await {
                        ctx.set_cooldown(&r.slug, "onboard_exam", 25.0);
                        continue;
                    }
                }

                // (G) Orchard duty, travel credit exchange, charity fruit & `3,3` starter shuttle
                if orchard_enabled && !ctx.is_cooling(&r.slug, "orchard") {
                    if try_orchard_and_tc(ctx, r, blk, &rcfg, &spawn_block, &freshest) {
                        ctx.set_cooldown(&r.slug, "orchard", 35.0);
                        continue;
                    }
                }

                // (H) Dynamic `policy.warehouse_products` consolidation & specialty idle gathering (with v1.5.1 crowding diversion)
                if r.lane != "park"
                    && !ctx.possess.is_possessed(&r.lane)
                    && !ctx.is_cooling(&r.slug, "work_idle")
                {
                    if try_dynamic_warehouse_work(ctx, r, blk, &residents, &wh_products, &freshest)
                        .await
                    {
                        ctx.set_cooldown(&r.slug, "work_idle", 25.0);
                        continue;
                    }
                }

                // (I) Idle auto-sleep (preserving >= 1 sentinel at `spawn_block`)
                if ctx.policy.get_bool("auto_sleep") && !ctx.is_cooling(&r.slug, "sleep") {
                    if try_idle_sleep(ctx, r, blk, &spawn_block, &mut awake_in_spawn) {
                        ctx.set_cooldown(&r.slug, "sleep", 60.0);
                        continue;
                    }
                }
            }

            // (J) Plentiful-food sleeper mobilization (every 3rd tick = 15s)
            if seq % 3 == 1 && ctx.engine.mode() == "live" && total_food >= 160 {
                try_mobilize_sleepers(ctx, &residents, &wh_products, &freshest);
            }

            // (K) Land tax delinquency & critical live-seed shortage warnings (every 6th tick = 30s)
            if seq % 6 == 0 {
                let tax_enabled = rcfg
                    .get("tax")
                    .and_then(|t| t.get("enabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if tax_enabled {
                    let warn_h = rcfg
                        .get("tax")
                        .and_then(|t| t.get("warn_hours"))
                        .and_then(Value::as_f64)
                        .unwrap_or(8.0);
                    check_land_tax_warnings(ctx, &freshest, warn_h);
                }
                check_critical_seed_shortage(ctx, &residents);
            }
        })
    }
}

fn try_auto_harvest_or_chop(
    ctx: &Arc<HubContext>,
    r: &Resident,
    blk: &str,
    wh_products: &BTreeMap<String, String>,
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> bool {
    let max_w = r.max_weight.unwrap_or(100);
    let cur_w = r.weight.unwrap_or(0);

    // 1. Check mature plots in current block
    for p in &r.plots {
        let Some(po) = p.as_object() else { continue };
        let grid = po.get("grid").and_then(Value::as_str).unwrap_or("");
        if !grid_in_block(grid, blk) {
            continue;
        }
        let ready = po.get("ready").and_then(Value::as_bool).unwrap_or(false)
            || po
                .get("status")
                .and_then(Value::as_str)
                .map_or(false, |s| s.eq_ignore_ascii_case("READY"))
            || po
                .get("mature_in_sec")
                .and_then(Value::as_i64)
                .map_or(false, |s| s <= 0);
        if !ready {
            continue;
        }
        let Some(pid) = po.get("plot_id").and_then(Value::as_str) else {
            continue;
        };
        let crop = po
            .get("crop")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let prod = if crop == "RUBBER_TREE" {
            "RUBBER"
        } else {
            crop.as_str()
        };

        let target_wh = if !prod.is_empty() {
            find_dedicated_warehouse(prod, blk, wh_products, freshest).map(|(gid, _)| gid)
        } else {
            None
        };

        // Only harvest to backpack if resident has >= 15 weight headroom
        if target_wh.is_none() && (max_w - cur_w) < 15 {
            continue;
        }

        let mut h_args = Map::new();
        h_args.insert("plot".into(), json!(pid));
        if let Some(ref wh_gid) = target_wh {
            h_args.insert("target".into(), json!(wh_gid));
        }
        return submit_routine_wo(
            ctx,
            r,
            "收获",
            &format!("例行收获成熟农田 {pid} ({crop})"),
            vec![json!({ "harvest": h_args })],
        );
    }

    // 2. v1.5.1 Rubber chop guardrail: regrow slowed to 90 min (`5400s`) and public lifespan halved (`6/8/9`).
    // NEVER casually chop non-aging private `RUBBER_TREE` plots when WOOD < 10!
    // Only allow routine chop when the plot is public OR aging/exhausted (`harvests_remaining <= 1`).
    if (max_w - cur_w) >= 20 && r.inv.get("wood").copied().unwrap_or(0) < 10 {
        for p in &r.plots {
            let Some(po) = p.as_object() else { continue };
            let grid = po.get("grid").and_then(Value::as_str).unwrap_or("");
            if !grid_in_block(grid, blk) {
                continue;
            }
            let crop = po.get("crop").and_then(Value::as_str).unwrap_or("");
            let ready = po.get("ready").and_then(Value::as_bool).unwrap_or(false);
            let is_public = po.get("public").and_then(Value::as_bool).unwrap_or(false);
            let rem = po.get("harvests_remaining").and_then(Value::as_i64);
            let choppable = po
                .get("choppable_for_wood")
                .and_then(Value::as_bool)
                .unwrap_or(ready);
            let allow_chop = is_public || matches!(rem, Some(0 | 1));
            if crop == "RUBBER_TREE" && choppable && allow_chop {
                if let Some(pid) = po.get("plot_id").and_then(Value::as_str) {
                    let reason = if is_public {
                        format!("例行清理公地橡胶林 {pid} 换木")
                    } else {
                        format!(
                            "例行清理老化私地橡胶林 {pid}（剩余 {} 轮）",
                            rem.unwrap_or(0)
                        )
                    };
                    return submit_routine_wo(
                        ctx,
                        r,
                        "砍林",
                        &reason,
                        vec![json!({ "chop": { "plot": pid } })],
                    );
                }
            }
        }
    }

    false
}

fn try_auto_propagate_or_plant(ctx: &Arc<HubContext>, r: &Resident, blk: &str) -> bool {
    let has_discover = r.skills.iter().any(|s| s == "agri_seed_discovery");
    let has_plant = r.skills.iter().any(|s| s == "agri_planting");

    // 1. Seed preservation: `< 3` seeds with `remaining_uses > 0` -> `propagate` using >= 5 `FRUIT` or `WOOD`
    if has_discover {
        let base_res = ["fruit", "wood"]
            .into_iter()
            .find(|&k| r.inv.get(k).copied().unwrap_or(0) >= 5);
        if let Some(res_key) = base_res {
            for sd in &r.seeds {
                let qty = sd.get("quantity").and_then(Value::as_i64).unwrap_or(0);
                let rem_uses = sd
                    .get("remaining_uses")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let crop = sd.get("crop").and_then(Value::as_str).unwrap_or("");
                let sp_id = sd.get("species_id").and_then(Value::as_str).unwrap_or("");
                if (1..3).contains(&qty) && rem_uses > 0 && sp_id.starts_with("spd_") {
                    return submit_routine_wo_with_post(
                        ctx,
                        r,
                        "扩繁",
                        &format!("例行保种扩繁：{crop}({sp_id}) 仅剩 {qty} 粒 (<3, 剩余扩繁次数 {rem_uses}) tape:seedvault"),
                        vec![json!({
                            "propagate": {
                                "species": sp_id,
                                "resource": res_key.to_ascii_uppercase(),
                            }
                        })],
                        Some(vec![json!(format!("delta(seeds[\"{sp_id}\"].quantity) == 1"))]),
                    );
                }
            }
        }
    }

    // 2. Auto-replant empty `FARM` grid in current block when `quantity >= 2`.
    //    Top-priority staple: exactly 1 `POTATO`/`WHEAT`/`CORN`/`SUGARCANE` seed (below the `>= 2`
    //    anti-extinction bar) gets planted first into an empty plot to start the main-grain chain;
    //    remaining `quantity == 1` seeds of other crops still wait for propagation.
    if has_plant {
        let occupied_grids: HashSet<&str> = r
            .plots
            .iter()
            .filter_map(|p| p.get("grid").and_then(Value::as_str))
            .collect();
        let empty_farm = r.grids.iter().find_map(|g| {
            let gid = g.get("grid_id").and_then(Value::as_str)?;
            let bld = g.get("building").and_then(Value::as_str).unwrap_or("");
            if bld == "FARM"
                && !gid.starts_with("starter:")
                && grid_in_block(gid, blk)
                && !occupied_grids.contains(gid)
            {
                Some(gid.to_string())
            } else {
                None
            }
        });

        if let Some(farm_gid) = empty_farm {
            // Top priority: plant the only main-grain (`POTATO`/`WHEAT`/`CORN`/`SUGARCANE`) seed we have,
            // so a single starter seed is not stuck behind the `>= 2` anti-extinction bar forever.
            let best_seed = r
                .seeds
                .iter()
                .find(|sd| {
                    sd.get("quantity").and_then(Value::as_i64).unwrap_or(0) == 1
                        && matches!(
                            sd.get("crop").and_then(Value::as_str).unwrap_or(""),
                            "POTATO" | "WHEAT" | "CORN" | "SUGARCANE"
                        )
                })
                // Prefer seeds with `quantity >= 3` first (staple crops win ties), so a planting
                // never drops a stock below the `>= 2` anti-extinction bar; `>= 2` is only a fallback.
                .or_else(|| best_plantable_seed(&r.seeds, 3))
                .or_else(|| best_plantable_seed(&r.seeds, 2));

            if let Some(sd) = best_seed {
                let crop = sd.get("crop").and_then(Value::as_str).unwrap_or("");
                let sp_id = sd.get("species_id").and_then(Value::as_str).unwrap_or("");
                if sp_id.starts_with("spd_") {
                    return submit_routine_wo_with_post(
                        ctx,
                        r,
                        "补种",
                        &format!("例行空田补种：{farm_gid} 播种 {crop}({sp_id}) tape:farm"),
                        vec![json!({
                            "plant": {
                                "grid": farm_gid,
                                "species": sp_id,
                            }
                        })],
                        Some(vec![json!(format!(
                            "delta(seeds[\"{sp_id}\"].quantity) == -1"
                        ))]),
                    );
                }
            }
        }
    }

    false
}

/// Pick the best seed with `quantity >= min_qty`; staple crops break ties via a bonus.
fn best_plantable_seed(seeds: &[Value], min_qty: i64) -> Option<&Value> {
    seeds
        .iter()
        .filter(|sd| sd.get("quantity").and_then(Value::as_i64).unwrap_or(0) >= min_qty)
        .max_by_key(|sd| {
            let q = sd.get("quantity").and_then(Value::as_i64).unwrap_or(0);
            let c = sd.get("crop").and_then(Value::as_str).unwrap_or("");
            let staple_bonus = if matches!(c, "POTATO" | "WHEAT" | "CORN" | "SUGARCANE") {
                100
            } else {
                0
            };
            q + staple_bonus
        })
}

fn team_staple_dish_stocks(
    residents: &[Resident],
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> HashMap<&'static str, i64> {
    const STAPLES: [&str; 5] = [
        "ROASTED_POTATO",
        "FIELD_BREAD",
        "CORN_CAKE",
        "HEARTY_STEW",
        "VOYAGER_BENTO",
    ];
    let mut map: HashMap<&'static str, i64> = STAPLES.into_iter().map(|d| (d, 0)).collect();
    for r in residents {
        for &d in &STAPLES {
            if let Some(qm) = r.goods.get(d) {
                *map.entry(d).or_insert(0) += qm.values().copied().sum::<i64>();
            }
        }
    }
    for gw in freshest.values() {
        if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
            for &d in &STAPLES {
                if let Some(qm) = gd.get(d).and_then(Value::as_object) {
                    *map.entry(d).or_insert(0) +=
                        qm.values().filter_map(Value::as_i64).sum::<i64>();
                }
            }
        }
    }
    map
}

fn try_auto_cook_staples(
    ctx: &Arc<HubContext>,
    r: &Resident,
    blk: &str,
    total_food: i64,
    dish_stock: &HashMap<&'static str, i64>,
    wh_products: &BTreeMap<String, String>,
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> bool {
    let has_basic = r.skills.iter().any(|s| s == "cook_basic");
    let has_adv = r.skills.iter().any(|s| s == "cook_advanced");
    if !has_basic && !has_adv {
        return false;
    }
    // Pre-produce T1/T2 staple dishes when team food < 200, or resident is on `cook` lane with < 24 carried food,
    // or T2 (`HEARTY_STEW` / `VOYAGER_BENTO`) team reserve is below 12 while resident can craft T2.
    let t2_low = dish_stock.get("HEARTY_STEW").copied().unwrap_or(0) < 12
        || dish_stock.get("VOYAGER_BENTO").copied().unwrap_or(0) < 12;
    if total_food >= 200 && !(has_adv && t2_low) && (r.lane != "cook" || r.food_count() >= 24) {
        return false;
    }
    let wood = r.inv.get("wood").copied().unwrap_or(0);
    if wood < 1 {
        return false;
    }
    let salt = r.inv.get("salt").copied().unwrap_or(0);
    let goods_qty = |code: &str| -> i64 {
        r.goods
            .get(code)
            .map(|m| m.values().copied().sum())
            .unwrap_or(0)
    };

    let has_kitchen_here = r.grids.iter().any(|g| {
        g.get("building").and_then(Value::as_str) == Some("KITCHEN")
            && g.get("grid_id")
                .and_then(Value::as_str)
                .map_or(false, |gid| grid_in_block(gid, blk))
    });
    let has_cookware_t1 = r.equipped.iter().any(|eq| {
        let slot = eq.get("slot").and_then(Value::as_str).unwrap_or("");
        let rec = eq.get("recipe").and_then(Value::as_str).unwrap_or("");
        let dur = eq.get("durability").and_then(Value::as_i64).unwrap_or(0);
        dur > 0 && (slot == "cookware" || slot == "cook_tool" || rec.contains("cook"))
    });

    // Collect all craftable T1 & T2 staple recipes: `(dish, batches, use_cookware, tier_label)`
    let mut candidates: Vec<(&'static str, i64, bool, &'static str)> = Vec::new();

    if has_adv && has_kitchen_here {
        // T2 VOYAGER_BENTO: WHEAT 2 + POTATO 1 + CARROT 1 + SALT 1 + WOOD 1 -> 2 (requires cookware tier >= 1)
        if has_cookware_t1
            && goods_qty("WHEAT") >= 2
            && goods_qty("POTATO") >= 1
            && goods_qty("CARROT") >= 1
            && salt >= 1
            && wood >= 1
        {
            let b = (goods_qty("WHEAT") / 2)
                .min(goods_qty("POTATO"))
                .min(goods_qty("CARROT"))
                .min(salt)
                .min(wood)
                .min(4);
            if b > 0 {
                candidates.push(("VOYAGER_BENTO", b, true, "T2"));
            }
        }
        // T2 HEARTY_STEW: TOMATO 2 + CARROT 2 + POTATO 1 + SALT 1 + WOOD 2 -> 2 (no cookware required)
        if goods_qty("TOMATO") >= 2
            && goods_qty("CARROT") >= 2
            && goods_qty("POTATO") >= 1
            && salt >= 1
            && wood >= 2
        {
            let b = (goods_qty("TOMATO") / 2)
                .min(goods_qty("CARROT") / 2)
                .min(goods_qty("POTATO"))
                .min(salt)
                .min(wood / 2)
                .min(4);
            if b > 0 {
                candidates.push(("HEARTY_STEW", b, false, "T2"));
            }
        }
    }

    if has_basic && (total_food < 180 || (r.lane == "cook" && r.food_count() < 20)) {
        if goods_qty("POTATO") >= 2 && salt >= 1 {
            let b = (goods_qty("POTATO") / 2).min(salt).min(wood).min(5);
            if b > 0 {
                candidates.push(("ROASTED_POTATO", b, false, "T1"));
            }
        }
        if goods_qty("WHEAT") >= 2 && salt >= 1 {
            let b = (goods_qty("WHEAT") / 2).min(salt).min(wood).min(5);
            if b > 0 {
                candidates.push(("FIELD_BREAD", b, false, "T1"));
            }
        }
        if goods_qty("CORN") >= 2 && goods_qty("SUGARCANE") >= 1 {
            let b = (goods_qty("CORN") / 2)
                .min(goods_qty("SUGARCANE"))
                .min(wood)
                .min(5);
            if b > 0 {
                candidates.push(("CORN_CAKE", b, false, "T1"));
            }
        }
    }

    // Pick the craftable dish with lowest team stock (preferring T2 on ties for higher hunger & buffs)
    let Some(&(dish, batches, use_cw, tier_lbl)) = candidates.iter().min_by_key(|(d, _, _, t)| {
        let cur = dish_stock.get(d).copied().unwrap_or(0);
        let tier_bias = if *t == "T2" { -4 } else { 0 };
        cur + tier_bias
    }) else {
        return false;
    };

    let mut cook_obj = Map::new();
    cook_obj.insert("dish".into(), json!(dish));
    cook_obj.insert("tier".into(), json!("NORMAL"));
    cook_obj.insert("batches".into(), json!(batches));
    cook_obj.insert("allow_higher".into(), json!(true));
    if use_cw {
        cook_obj.insert("use_cookware".into(), json!(true));
    }
    let mut steps = vec![json!({ "cook": cook_obj })];

    // STRICT rule: NEVER deposit cooked dishes into non-dish warehouses!
    // Only deposit if `policy.warehouse_products` explicitly maps a warehouse in `blk` to `dish`.
    if wh_products.values().any(|v| v == dish) {
        if let Some((wh_gid, free_cap)) = find_dedicated_warehouse(dish, blk, wh_products, freshest)
        {
            let dep_qty = (batches * 2).min(free_cap);
            if dep_qty > 0 {
                steps.push(json!({
                    "deposit": {
                        "grid": wh_gid,
                        "goods": dish,
                        "quality": "NORMAL",
                        "qty": dep_qty,
                    }
                }));
            }
        }
    }

    submit_routine_wo(
        ctx,
        r,
        "预制熟食",
        &format!("例行常备 {tier_lbl} 熟食预制：{dish} ×{batches}"),
        steps,
    )
}

async fn try_newbie_or_exam_renewal(ctx: &Arc<HubContext>, r: &Resident, blk: &str) -> bool {
    let now = now_sec();

    // 1. Newbie auto-onboarding (`trade_unlocked == Some(false)`)
    if r.trade_unlocked == Some(false) {
        // Check if `MAIN_WELCOME` 4-step NPC quest is active
        if let Some(wq) = r
            .active_quests
            .iter()
            .find(|q| q.get("quest_type").and_then(Value::as_str) == Some("MAIN_WELCOME"))
        {
            if let Some((target_blk, npc_id)) = resolve_welcome_quest_npc(wq, blk) {
                let mut steps = Vec::new();
                if target_blk != blk {
                    steps.push(json!({ "move": { "to": target_blk } }));
                }
                steps.push(json!({ "npc_talk": { "npc": npc_id } }));
                let spec = json!({
                    "acct": r.slug,
                    "why": format!("新手欢迎任务寻访 {npc_id}@{target_blk} tape:welcome"),
                    "budget": { "coins": 0, "toll": 30, "moves": 3 },
                    "pre": [format!("me.block == \"{blk}\"")],
                    "do": steps,
                    "post": ["me.sleeping == false"],
                    "deadline_min": 10,
                });
                let res = ctx
                    .engine
                    .submit(&spec, &r.lane, "routine:新手寻人", true, None);
                return res.get("ok").and_then(Value::as_bool) == Some(true);
            }
        } else {
            // Need 8 gathers first
            let g_cnt = r.gather_count.unwrap_or(0);
            if g_cnt < 8 {
                if r.permit_sec <= 60 {
                    let ctx_bg = ctx.clone();
                    let lane = r.lane.clone();
                    let slug = r.slug.clone();
                    tokio::spawn(async move {
                        let _ = ctx_bg
                            .run_exam(&lane, "routine:新手许可", &slug, "gather", json!({}))
                            .await;
                    });
                    return true;
                }
                if (r.max_weight.unwrap_or(100) - r.weight.unwrap_or(0)) >= 10 {
                    return submit_routine_wo(
                        ctx,
                        r,
                        "新手采集",
                        &format!("例行新手养成采集 ({g_cnt}/8)"),
                        vec![json!({ "gather": {} })],
                    );
                }
            }
        }
    }

    // 2. Mature merchant / driver commercial exam auto-renewal
    let is_merchant_or_driver = matches!(r.lane.as_str(), "shop" | "buy")
        || r.skills.iter().any(|s| s.starts_with("drive_"));
    if is_merchant_or_driver
        && r.trade_unlocked != Some(false)
        && r.exam_sec < 600
        && r.ban_until <= now
    {
        let ctx_bg = ctx.clone();
        let lane = r.lane.clone();
        let slug = r.slug.clone();
        ctx.set_cooldown(&r.slug, "onboard_exam", 180.0);
        tokio::spawn(async move {
            let _ = ctx_bg
                .run_exam(&lane, "routine:续考商业证", &slug, "merchant", json!({}))
                .await;
        });
        return true;
    }

    false
}

fn resolve_welcome_quest_npc(wq: &Value, cur_blk: &str) -> Option<(String, String)> {
    // Check explicit target fields if server provides them
    if let (Some(b), Some(npc)) = (
        wq.get("target_block").and_then(Value::as_str),
        wq.get("target_npc_id")
            .or_else(|| wq.get("npc_id"))
            .and_then(Value::as_str),
    ) {
        if !b.is_empty() && !npc.is_empty() {
            return Some((b.to_string(), npc.to_string()));
        }
    }

    let clue = wq
        .get("clue")
        .or_else(|| wq.get("current_clue"))
        .or_else(|| wq.get("description"))
        .or_else(|| wq.get("hint"))
        .and_then(Value::as_str)
        .unwrap_or("");

    // Parse explicit `X,Y` block coordinate in clue if present
    let coord_in_clue = (0..7)
        .flat_map(|x| (0..7).map(move |y| format!("{x},{y}")))
        .find(|coord| clue.contains(coord.as_str()));

    let npc_table: &[(&[&str], &str, &str)] = &[
        (
            &["老船长", "码头", "港", "captain"],
            "3,3",
            "npc_old_captain",
        ),
        (&["面包", "烘焙", "厨", "baker"], "3,3", "npc_baker"),
        (
            &["仓管", "储物", "仓库", "keeper"],
            "3,3",
            "npc_warehouse_keeper",
        ),
        (&["镇长", "广场", "市政", "mayor"], "3,3", "npc_mayor"),
        (&["矿工", "矿山", "铁匠", "miner"], "3,4", "npc_miner"),
        (&["果农", "果园", "orchard"], "3,2", "npc_orchardist"),
    ];

    for (keywords, default_blk, npc_id) in npc_table {
        if keywords.iter().any(|kw| clue.contains(kw)) {
            let b = coord_in_clue.unwrap_or_else(|| (*default_blk).to_string());
            return Some((b, (*npc_id).to_string()));
        }
    }

    let step = wq.get("current_step").and_then(Value::as_i64).unwrap_or(0);
    let fallback_npc = match step {
        0 => Some(("3,3", "npc_mayor")),
        1 => Some(("3,3", "npc_warehouse_keeper")),
        2 => Some(("3,3", "npc_baker")),
        3 => Some(("3,3", "npc_old_captain")),
        _ => None,
    };
    let _ = cur_blk;
    fallback_npc.map(|(b, n)| {
        (
            coord_in_clue.unwrap_or_else(|| b.to_string()),
            n.to_string(),
        )
    })
}

fn try_orchard_and_tc(
    ctx: &Arc<HubContext>,
    r: &Resident,
    blk: &str,
    rcfg: &Value,
    spawn_block: &str,
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> bool {
    let ocfg = rcfg.get("orchard");
    let min_dep = ocfg
        .and_then(|o| o.get("min_deposit"))
        .and_then(Value::as_i64)
        .unwrap_or(8)
        .max(4);
    let shuttle = ocfg
        .and_then(|o| o.get("shuttle_32_to_starter"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    // 1. Travel credit exchange at `3,3` when `tc < 15` and carrying surplus wood/ore/salt (>= 20)
    if blk == spawn_block && r.tc.unwrap_or(0) < 15 {
        for (rk, min_keep) in [("wood", 15i64), ("ore", 15), ("salt", 15)] {
            let have = r.inv.get(rk).copied().unwrap_or(0);
            if have >= min_keep + 5 {
                let give = (have - min_keep).min(15);
                let mut ex = Map::new();
                ex.insert(rk.to_string(), json!(give));
                return submit_routine_wo(
                    ctx,
                    r,
                    "换路费券",
                    &format!("例行兑换路费券：{} 路费券低于 15", r.slug),
                    vec![json!({ "exchange": ex })],
                );
            }
        }
    }

    let fruit = r.inv.get("fruit").copied().unwrap_or(0);
    if fruit < min_dep + 2 {
        return false;
    }

    // 2. At `3,3`: deposit surplus fruit into personal `starter:<rid>` locker or 1-coin charity list
    if blk == spawn_block && shuttle {
        if let Some(ref rid) = r.rid {
            let starter_gid = format!("starter:{rid}");
            let used = freshest
                .get(&starter_gid)
                .map(warehouse_total_stored)
                .unwrap_or(0);
            let cap = freshest
                .get(&starter_gid)
                .and_then(|g| g.get("capacity"))
                .and_then(Value::as_i64)
                .unwrap_or(200);
            let free = cap - used;
            let dep = (fruit - 2).min(free);
            if dep >= min_dep {
                return submit_routine_wo(
                    ctx,
                    r,
                    "储果",
                    &format!("例行存入 {starter_gid} 应急野果 ×{dep}"),
                    vec![json!({
                        "deposit": { "grid": starter_gid, "fruit": dep }
                    })],
                );
            }
        }

        // Charity 1-coin fruit listing in `autarky` mode when starter locker is full
        if ctx.policy.get_bool("autarky") && r.trade_unlocked != Some(false) && fruit >= 12 {
            if let Some(tp_gid) = ctx
                .world
                .blocks
                .read()
                .get(blk)
                .and_then(|b| b.get("buildings"))
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().find_map(|x| {
                        (x.get("type").and_then(Value::as_str) == Some("TRADE_POST"))
                            .then(|| x.get("grid_id").and_then(Value::as_str))
                            .flatten()
                    })
                })
                .map(str::to_string)
            {
                let sell_qty = (fruit - 4).min(10);
                if sell_qty >= 5 {
                    return submit_routine_wo(
                        ctx,
                        r,
                        "公益挂果",
                        &format!("例行公益挂果：在 {tp_gid} 1 币挂出野果 ×{sell_qty}"),
                        vec![json!({
                            "list": {
                                "grid": tp_gid,
                                "side": "SELL_RESOURCE",
                                "resource": "FRUIT",
                                "qty": sell_qty,
                                "price": 1,
                            }
                        })],
                    );
                }
            }
        }
    }

    // 3. Orchard duty shuttle: in `"3,2"` carrying plenty of fruit & intending orchard duty -> shuttle to `"3,3"` starter locker
    let orchard_blocks: Vec<String> = ocfg
        .and_then(|o| o.get("blocks"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(|| vec!["3,0".into(), "3,2".into(), "3,5".into(), "2,6".into()]);

    if shuttle
        && blk == "3,2"
        && orchard_blocks.iter().any(|b| b == blk)
        && fruit >= 25
        && r.hunger.unwrap_or(0.0) >= 160.0
    {
        if let Some(ref rid) = r.rid {
            let starter_gid = format!("starter:{rid}");
            let free = freshest
                .get(&starter_gid)
                .map(|g| {
                    g.get("capacity").and_then(Value::as_i64).unwrap_or(200)
                        - warehouse_total_stored(g)
                })
                .unwrap_or(100);
            let dep = (fruit - 3).min(free);
            if dep >= 15 {
                let spec = json!({
                    "acct": r.slug,
                    "why": format!("例行果园摆渡：3,2 → {spawn_block} 存入 {starter_gid} 野果 ×{dep} tape:orchard"),
                    "budget": { "coins": 0, "toll": 5, "moves": 2 },
                    "pre": [format!("me.block == \"{blk}\"")],
                    "do": [
                        { "move": { "to": spawn_block } },
                        { "deposit": { "grid": starter_gid, "fruit": dep } },
                        { "move": { "to": "3,2" } }
                    ],
                    "post": ["delta(inv.fruit) < 0"],
                    "deadline_min": 10,
                });
                let res = ctx
                    .engine
                    .submit(&spec, &r.lane, "routine:果园摆渡", true, None);
                return res.get("ok").and_then(Value::as_bool) == Some(true);
            }
        }
    }

    false
}

/// Dynamic `policy.warehouse_products`-driven consolidation & idle specialty gathering (ZERO hardcoded slugs!).
async fn try_dynamic_warehouse_work(
    ctx: &Arc<HubContext>,
    r: &Resident,
    blk: &str,
    residents: &[Resident],
    wh_products: &BTreeMap<String, String>,
    freshest: &BTreeMap<String, Map<String, Value>>,
) -> bool {
    if wh_products.is_empty() {
        return false;
    }

    // 1. Same-block dedicated warehouse consolidation: if resident carries >= 8 of a product that has a dedicated warehouse in `blk`
    for (wh_gid, prod) in wh_products {
        if !grid_in_block(wh_gid, blk) {
            continue;
        }
        let gw = freshest.get(wh_gid);
        let cap = gw
            .and_then(|g| g.get("capacity"))
            .and_then(Value::as_i64)
            .unwrap_or(200);
        let used = gw.map(warehouse_total_stored).unwrap_or(0);
        let free = cap - used;
        if free <= 0 {
            continue;
        }

        // Base resource?
        if matches!(prod.as_str(), "ORE" | "WOOD" | "SALT" | "FRUIT") {
            let rk = prod.to_ascii_lowercase();
            let have = r.inv.get(&rk).copied().unwrap_or(0);
            let keep = if rk == "fruit" { 2 } else { 0 };
            let dep = (have - keep).min(free);
            if dep >= 8 {
                let mut d_args = Map::new();
                d_args.insert("grid".into(), json!(wh_gid));
                d_args.insert(rk, json!(dep));
                return submit_routine_wo(
                    ctx,
                    r,
                    "专仓归集",
                    &format!("按一产物一仓配置向 {wh_gid} 归集 {prod} ×{dep}"),
                    vec![json!({ "deposit": d_args })],
                );
            }
        } else if let Some(qmap) = r.goods.get(prod) {
            for (tier, &qty) in qmap {
                let keep = if is_edible_code(prod) { 2 } else { 0 };
                let dep = (qty - keep).min(free);
                if dep >= 6 {
                    return submit_routine_wo(
                        ctx,
                        r,
                        "专仓归集",
                        &format!("按一产物一仓配置向 {wh_gid} 归集 {prod}({tier}) ×{dep}"),
                        vec![json!({
                            "deposit": {
                                "grid": wh_gid,
                                "goods": prod,
                                "quality": tier,
                                "qty": dep,
                            }
                        })],
                    );
                }
            }
        }
    }

    // 2. Specialty block idle gathering when a dedicated gatherable warehouse in `blk` is not full
    let headroom = r.max_weight.unwrap_or(100) - r.weight.unwrap_or(0);
    if headroom < 15 || r.hunger.unwrap_or(0.0) < 180.0 {
        return false;
    }

    let gatherable_wh_open = wh_products.iter().any(|(wh_gid, prod)| {
        if !grid_in_block(wh_gid, blk) {
            return false;
        }
        if !matches!(prod.as_str(), "ORE" | "WOOD" | "SALT" | "FRUIT" | "RUBBER") {
            return false;
        }
        let gw = freshest.get(wh_gid);
        let cap = gw
            .and_then(|g| g.get("capacity"))
            .and_then(Value::as_i64)
            .unwrap_or(200);
        let used = gw.map(warehouse_total_stored).unwrap_or(0);
        used < cap
    });

    if gatherable_wh_open && ctx.engine.mode() == "live" {
        if check_block_crowding_diversion(ctx, blk, Some(&r.slug), residents) {
            return false;
        }
        if r.permit_sec <= 60 {
            let ctx_bg = ctx.clone();
            let lane = r.lane.clone();
            let slug = r.slug.clone();
            tokio::spawn(async move {
                let _ = ctx_bg
                    .run_exam(&lane, "routine:产区许可", &slug, "gather", json!({}))
                    .await;
            });
            return true;
        }
        return submit_routine_wo(
            ctx,
            r,
            "产区采集",
            &format!("产区专仓未满，{blk} 闲置自动采集"),
            vec![json!({ "gather": {} })],
        );
    }

    false
}

fn try_idle_sleep(
    ctx: &Arc<HubContext>,
    r: &Resident,
    blk: &str,
    spawn_block: &str,
    awake_in_spawn: &mut usize,
) -> bool {
    let now = now_sec();
    if r.stay_awake_until > now {
        return false;
    }
    if r.hunger.unwrap_or(0.0) < 200.0 {
        return false;
    }
    // Always leave at least 1 sentinel awake in `spawn_block` (`3,3`)
    if blk == spawn_block && *awake_in_spawn <= 1 {
        return false;
    }

    let idle_sec = (ctx.policy.get_i64("idle_sleep_min").max(10) as f64) * 60.0;
    // `park` lane residents sleep sooner (after 5 min awake)
    let threshold = if r.lane == "park" { 300.0 } else { idle_sec };

    let awake_for = r.awake_since.map(|ts| now - ts).unwrap_or(0.0);
    if awake_for < threshold {
        return false;
    }

    let last_op_at = r
        .last_op
        .as_ref()
        .and_then(|o| o.get("at"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if now - last_op_at < threshold {
        return false;
    }

    if let Some(intent) = r.active_intent(now) {
        let intent_at = intent.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        if r.lane != "park" && now - intent_at < threshold {
            return false;
        }
    }

    if submit_routine_wo(
        ctx,
        r,
        "闲置休眠",
        &format!(
            "例行闲置休眠：已闲置 {:.0} 分钟且饱食 ≥200",
            awake_for / 60.0
        ),
        vec![json!({ "sleep": {} })],
    ) {
        if blk == spawn_block && *awake_in_spawn > 0 {
            *awake_in_spawn -= 1;
        }
        return true;
    }
    false
}

fn try_mobilize_sleepers(
    ctx: &Arc<HubContext>,
    residents: &[Resident],
    wh_products: &BTreeMap<String, String>,
    freshest: &BTreeMap<String, Map<String, Value>>,
) {
    let now = now_sec();
    for r in residents {
        if r.status != "sleeping" || r.lane == "park" || ctx.possess.is_possessed(&r.lane) {
            continue;
        }
        if resident_busy(ctx, r) || ctx.is_cooling(&r.slug, "mobilize") {
            continue;
        }
        if let Some(unlock) = r.sleep_unlock_at {
            if (unlock as f64) > now {
                continue;
            }
        }
        let Some(ref blk) = r.block else { continue };
        // Wake sleeper if their block has an unfilled dedicated gatherable warehouse
        let has_open_wh = wh_products.iter().any(|(wh_gid, prod)| {
            if !grid_in_block(wh_gid, blk) {
                return false;
            }
            if !matches!(prod.as_str(), "ORE" | "WOOD" | "SALT" | "FRUIT" | "RUBBER") {
                return false;
            }
            let gw = freshest.get(wh_gid);
            let cap = gw
                .and_then(|g| g.get("capacity"))
                .and_then(Value::as_i64)
                .unwrap_or(200);
            let used = gw.map(warehouse_total_stored).unwrap_or(0);
            used + 20 < cap
        });

        if has_open_wh {
            if check_block_crowding_diversion(ctx, blk, Some(&r.slug), residents) {
                continue;
            }
            let spec = json!({
                "acct": r.slug,
                "why": format!("全队口粮充裕，唤醒 {blk} 专仓产区休眠员工上工"),
                "budget": { "coins": 0, "toll": 0, "moves": 0 },
                "pre": [],
                "do": [{ "wake": {} }],
                "post": [],
                "deadline_min": 10,
            });
            if ctx
                .engine
                .submit(&spec, &r.lane, "routine:粮足唤醒", true, None)
                .get("ok")
                .and_then(Value::as_bool)
                == Some(true)
            {
                ctx.set_cooldown(&r.slug, "mobilize", 180.0);
                break; // Wake at most 1 resident per 15s tick to avoid bursts
            }
        }
    }
}

fn check_land_tax_warnings(
    ctx: &HubContext,
    freshest: &BTreeMap<String, Map<String, Value>>,
    warn_hours: f64,
) {
    let reserved = ctx.policy.reserved_grids();
    let warn_sec = (warn_hours * 3600.0).max(1800.0) as i64;
    for (gid, gw) in freshest {
        if gid.starts_with("starter:") {
            continue;
        }
        let owner = gw.get("owner_slug").and_then(Value::as_str);
        let tax_st = gw
            .get("tax_status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let due_in = gw.get("tax_due_in_sec").and_then(Value::as_i64);

        let is_urgent = matches!(tax_st.as_str(), "DELINQUENT" | "OVERDUE" | "DEFAULTED")
            || due_in.map_or(false, |s| s <= warn_sec);
        if is_urgent {
            let tag = if reserved.contains(gid) {
                "【保留地】"
            } else {
                ""
            };
            let due_txt = due_in
                .map(|s| format!("剩 {} 分钟", s / 60))
                .unwrap_or_else(|| tax_st.clone());
            ctx.alert_once(
                owner,
                &format!("tax:{gid}"),
                &format!("🏯 {tag}地块 {gid} 地税预警（状态 {tax_st}，{due_txt}）"),
                Some(json!({"grid_id": gid, "tax_status": tax_st, "tax_due_in_sec": due_in})),
                3600.0,
            );
        }
    }
}

/// v1.5.1 Batch mining crowding diversion (`0% / 15% / 30%` exemption for inner / mid / outer rings).
/// Returns `true` when `blk` exceeds its safe crowding threshold, suppressing automatic local gather
/// stacking and emitting a deduplicated diversion recommendation toward mid/outer specialty blocks.
fn check_block_crowding_diversion(
    ctx: &HubContext,
    blk: &str,
    slug: Option<&str>,
    residents: &[Resident],
) -> bool {
    let Ok(coord) = BlockCoord::parse_with_dim(blk, DEFAULT_GRID_DIM) else {
        return false;
    };
    let ex_pct = batch_mining_crowding_exemption_pct(coord, DEFAULT_GRID_DIM);
    let awake_here = residents
        .iter()
        .filter(|x| x.status == "awake" && x.block.as_deref() == Some(blk))
        .count() as i64;

    let blocks = ctx.world.blocks.read();
    let binfo = blocks.get(blk);
    let specialty = binfo
        .and_then(|b| b.get("specialty"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let ms = binfo.and_then(|b| b.get("mining_status"));
    let miners_here = ms
        .and_then(|m| m.get("miners_here"))
        .and_then(Value::as_i64)
        .unwrap_or(awake_here);
    let crowd_thr = ms
        .and_then(|m| m.get("crowd_threshold"))
        .and_then(Value::as_i64)
        .unwrap_or(2);
    let yield_mult = ms
        .and_then(|m| m.get("yield_multiplier"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0);

    let overcrowded = (ex_pct == 0 && (miners_here > crowd_thr || yield_mult < 0.85))
        || yield_mult < 0.75
        || miners_here > crowd_thr + 2;
    if !overcrowded {
        return false;
    }

    let mut divert: Vec<String> = Vec::new();
    if !specialty.is_empty() {
        let mut cands: Vec<(u8, i64, String)> = blocks
            .iter()
            .filter_map(|(cb_name, cb)| {
                if cb_name == blk {
                    return None;
                }
                if cb.get("specialty").and_then(Value::as_str) != Some(specialty) {
                    return None;
                }
                let cc = BlockCoord::parse_with_dim(cb_name, DEFAULT_GRID_DIM).ok()?;
                let c_ex = batch_mining_crowding_exemption_pct(cc, DEFAULT_GRID_DIM);
                let c_miners = cb
                    .get("mining_status")
                    .and_then(|m| m.get("miners_here"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if c_miners < miners_here {
                    Some((
                        c_ex,
                        -c_miners,
                        format!("{cb_name}(豁免{c_ex}%/在采{c_miners})"),
                    ))
                } else {
                    None
                }
            })
            .collect();
        cands.sort_by(|a, b| b.cmp(a));
        divert = cands.into_iter().take(3).map(|(_, _, s)| s).collect();
    }

    let divert_hint = if divert.is_empty() {
        "建议分流至中/外圈同特产区块".to_string()
    } else {
        format!("推荐分流区块：{}", divert.join("、"))
    };
    ctx.alert_once(
        slug,
        &format!("crowd:{blk}"),
        &format!(
            "⛏️ v1.5.1 拥挤分流：{blk}（特产 {specialty}，批量豁免 {ex_pct}%）在采 {miners_here} 人（阈值 {crowd_thr}，倍率 {yield_mult:.2}），已暂停本区例行扎堆采集；{divert_hint}"
        ),
        Some(json!({
            "block": blk,
            "specialty": specialty,
            "exemption_pct": ex_pct,
            "miners_here": miners_here,
            "crowd_threshold": crowd_thr,
            "yield_multiplier": yield_mult,
            "divert_candidates": divert,
        })),
        900.0,
    );
    true
}

/// Automatic missing live-seed alert (`寻种告警`) when team-wide viable `WHEAT` or `SUGARCANE`
/// seeds drop to `0` (required for `FIELD_BREAD`, `VOYAGER_BENTO`, and `CORN_CAKE` chains).
fn check_critical_seed_shortage(ctx: &HubContext, residents: &[Resident]) {
    if residents.is_empty() {
        return;
    }
    let swept_count = residents.iter().filter(|r| r.detail_at > 0.0).count();
    if swept_count < residents.len().min(3) {
        return;
    }

    let farm_rep = residents
        .iter()
        .find(|r| r.lane == "farm" && r.skills.iter().any(|s| s == "agri_seed_discovery"))
        .or_else(|| residents.iter().find(|r| r.lane == "farm"))
        .or_else(|| {
            residents
                .iter()
                .find(|r| r.skills.iter().any(|s| s == "agri_seed_discovery"))
        });
    let rep_slug = farm_rep.map(|r| r.slug.as_str());

    for (crop, cn, dishes) in [
        ("WHEAT", "小麦", "FIELD_BREAD / VOYAGER_BENTO"),
        ("SUGARCANE", "甘蔗", "CORN_CAKE"),
    ] {
        let mut total_qty = 0i64;
        let mut viable_entries = 0i64;
        let mut seen_plots: HashSet<String> = HashSet::new();

        for r in residents {
            for sd in &r.seeds {
                if sd.get("crop").and_then(Value::as_str) == Some(crop) {
                    let q = sd.get("quantity").and_then(Value::as_i64).unwrap_or(0);
                    let rem = sd
                        .get("remaining_uses")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    total_qty += q;
                    if q >= 2 || (q == 1 && rem > 0) {
                        viable_entries += 1;
                    }
                }
            }
            for p in &r.plots {
                if p.get("crop").and_then(Value::as_str) == Some(crop) {
                    let pid = p
                        .get("plot_id")
                        .or_else(|| p.get("grid"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !pid.is_empty() {
                        seen_plots.insert(pid.to_string());
                    }
                }
            }
        }

        if total_qty == 0 || viable_entries == 0 {
            let active_plots = seen_plots.len();
            let msg = format!(
                "🌾 寻种告警：全队缺 {crop}（{cn}）可繁育活种（当前总种数 {total_qty}，可扩繁/播种株系 {viable_entries}，在田 {active_plots} 块），影响 {dishes} 产线！请安排持 agri_seed_discovery 队员执行 discover_seed 寻种或在挂单亭求购/扫货活种"
            );
            ctx.alert_once(
                rep_slug,
                &format!("seed_shortage:{crop}"),
                &msg,
                Some(json!({
                    "crop": crop,
                    "total_seed_qty": total_qty,
                    "viable_entries": viable_entries,
                    "active_plots": active_plots,
                    "affected_dishes": dishes,
                })),
                1800.0,
            );
            let hub_cool_key = format!("seed_shortage:{crop}");
            if !ctx.is_cooling("hub", &hub_cool_key) {
                ctx.set_cooldown("hub", &hub_cool_key, 1800.0);
                let clip: String = msg.chars().take(120).collect();
                ctx.team.fire("alert", Some("hub"), &clip, 30.0, rep_slug);
            }
        }
    }
}

// ============================================================================
// 2. MarketWatchRoutine: Polls active blocks -> `market_tape.jsonl` + block info
// ============================================================================

pub struct MarketWatchRoutine {
    last_block_scan: Mutex<HashMap<String, f64>>,
}

impl MarketWatchRoutine {
    pub fn new() -> Self {
        Self {
            last_block_scan: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for MarketWatchRoutine {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutineTask for MarketWatchRoutine {
    fn id(&self) -> &str {
        "market_watch"
    }

    fn interval_ms(&self) -> u64 {
        15_000
    }

    fn enabled(&self, ctx: &HubContext) -> bool {
        ctx.routines_cfg()
            .get("market")
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if ctx.world.upstream_cool_until() > now_sec() {
                return;
            }
            let poll_sec = ctx
                .routines_cfg()
                .get("market")
                .and_then(|m| m.get("poll_sec"))
                .and_then(Value::as_f64)
                .unwrap_or(if ctx.demo { 10.0 } else { 60.0 })
                .max(5.0);

            let awake = ctx.awake_blocks();
            for blk in awake.keys() {
                let now = now_sec();
                let due = ctx
                    .world
                    .market
                    .read()
                    .get(blk)
                    .and_then(|m| m.get("as_of"))
                    .and_then(Value::as_f64)
                    .map_or(true, |ts| now - ts >= poll_sec);
                if due {
                    ctx.scan_market(blk).await;
                }

                let blk_due = {
                    let g = self.last_block_scan.lock();
                    g.get(blk).map_or(true, |&ts| now - ts >= 600.0)
                };
                if blk_due {
                    if ctx.scan_block(blk).await {
                        self.last_block_scan.lock().insert(blk.to_string(), now);
                    }
                }
            }
        })
    }
}

// ============================================================================
// 3. ForumWatchRoutine: Polls `/forum/posts` when any lane enables `forum` trigger
// ============================================================================

pub struct ForumWatchRoutine;

impl RoutineTask for ForumWatchRoutine {
    fn id(&self) -> &str {
        "forum_watch"
    }

    fn interval_ms(&self) -> u64 {
        120_000
    }

    fn enabled(&self, ctx: &HubContext) -> bool {
        ctx.roster
            .lane_ids()
            .iter()
            .any(|lid| ctx.team.enabled(lid, "forum"))
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if ctx.world.upstream_cool_until() > now_sec() {
                return;
            }
            ctx.scan_forum().await;
        })
    }
}

// ============================================================================
// 4. GoalEvalRoutine: Evaluates AST expressions in `goals.json`
// ============================================================================

pub struct GoalEvalRoutine;

impl RoutineTask for GoalEvalRoutine {
    fn id(&self) -> &str {
        "goal_eval"
    }

    fn interval_ms(&self) -> u64 {
        10_000
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            ctx.team.check_goals();
        })
    }
}

// ============================================================================
// 5. MerchantFulfillRoutine: High-priority (`prio=0`) auto-fulfill for `AWARDED` bids
// ============================================================================

pub struct MerchantFulfillRoutine;

impl RoutineTask for MerchantFulfillRoutine {
    fn id(&self) -> &str {
        "merchant_fulfill"
    }

    fn interval_ms(&self) -> u64 {
        5_000
    }

    fn enabled(&self, ctx: &HubContext) -> bool {
        ctx.engine.mode() == "live" && !ctx.engine.is_paused()
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if ctx.world.upstream_cool_until() > now_sec() {
                return;
            }
            ctx.auto_fulfill_merchants(None).await;
        })
    }
}

// ============================================================================
// 6. RoadSniperRoutine: Serialized `prio=0` Ring-0 / Ring-1 road repair sniper
//    Strictly submits through `Engine::submit(..., prio=Some(0))` — never bypasses queue locks!
// ============================================================================

pub struct RoadSniperRoutine {
    cursor: AtomicUsize,
}

impl RoadSniperRoutine {
    pub fn new() -> Self {
        Self {
            cursor: AtomicUsize::new(0),
        }
    }
}

impl Default for RoadSniperRoutine {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutineTask for RoadSniperRoutine {
    fn id(&self) -> &str {
        "road_sniper"
    }

    fn interval_ms(&self) -> u64 {
        8_000
    }

    fn enabled(&self, ctx: &HubContext) -> bool {
        ctx.engine.mode() == "live" && !ctx.engine.is_paused()
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if ctx.world.upstream_cool_until() > now_sec() {
                return;
            }
            let spawn_block = ctx
                .org()
                .get("spawn_block")
                .and_then(Value::as_str)
                .unwrap_or("3,3")
                .to_string();

            // Find awake unpossessed residents at `spawn_block` (`3,3`) with safe hunger (>= 150)
            // and materials for at least a `small` repair (20 ore, 15 wood, 5 salt)
            let mut candidates: Vec<Resident> = ctx
                .roster
                .all_residents()
                .into_iter()
                .filter(|r| {
                    r.status == "awake"
                        && r.block.as_deref() == Some(spawn_block.as_str())
                        && !ctx.possess.is_possessed(&r.lane)
                        && r.hunger.unwrap_or(0.0) >= 150.0
                        && !resident_busy(ctx, r)
                        && !ctx.is_cooling(&r.slug, "road_snipe")
                        && r.inv.get("ore").copied().unwrap_or(0) >= 20
                        && r.inv.get("wood").copied().unwrap_or(0) >= 15
                        && r.inv.get("salt").copied().unwrap_or(0) >= 5
                })
                .collect();

            if candidates.is_empty() {
                return;
            }
            candidates.sort_by(|a, b| a.slug.cmp(&b.slug));
            let idx = self.cursor.fetch_add(1, Ordering::Relaxed) % candidates.len();
            let probe = &candidates[idx];

            if ctx.is_cooling(&spawn_block, "road_snipe_blk") {
                return;
            }
            // Always fetch fresh `spawn_block` road tolls right before dispatching a sniper repair so we never hit `ROAD_ALREADY_PERFECT`!
            if !ctx.scan_block(&spawn_block).await {
                return;
            }

            // Look for an adjacent road from `spawn_block` with `toll > 0` and `repair_subsidy.max_claimable_now > 0`
            let target_opt: Option<(String, &'static str, i64)> = {
                let blocks = ctx.world.blocks.read();
                blocks
                    .get(&spawn_block)
                    .and_then(|b| b.get("adjacent_roads"))
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find_map(|ar| {
                            let ao = ar.as_object()?;
                            let toll = ao.get("toll").and_then(Value::as_i64).unwrap_or(0);
                            if toll <= 0 {
                                return None;
                            }
                            let sub_obj = ao.get("repair_subsidy").and_then(Value::as_object);
                            if sub_obj
                                .and_then(|s| s.get("active"))
                                .and_then(Value::as_bool)
                                == Some(false)
                            {
                                return None;
                            }
                            let claimable = sub_obj
                                .and_then(|s| {
                                    s.get("max_claimable_now")
                                        .or_else(|| s.get("remaining_budget_coins"))
                                })
                                .or_else(|| ao.get("max_claimable_now"))
                                .or_else(|| ao.get("subsidy_remaining"))
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            if claimable <= 0 {
                                return None;
                            }
                            let tb = crate::world_cache::WorldCache::ar_target(&spawn_block, ao);
                            if tb.is_empty() {
                                return None;
                            }
                            let ore = probe.inv.get("ore").copied().unwrap_or(0);
                            let wood = probe.inv.get("wood").copied().unwrap_or(0);
                            let salt = probe.inv.get("salt").copied().unwrap_or(0);
                            let tier = if toll >= 15
                                && claimable >= 15
                                && ore >= 200
                                && wood >= 150
                                && salt >= 50
                            {
                                "large"
                            } else if toll >= 8
                                && claimable >= 8
                                && ore >= 120
                                && wood >= 90
                                && salt >= 30
                            {
                                "medium"
                            } else {
                                "small"
                            };
                            Some((tb, tier, toll))
                        })
                    })
            };

            let Some((target_blk, tier, toll)) = target_opt else {
                return;
            };

            ctx.set_cooldown(&probe.slug, "road_snipe", 15.0);
            ctx.set_cooldown(&spawn_block, "road_snipe_blk", 12.0);
            let spec = json!({
                "acct": probe.slug,
                "why": format!("闪电抢修 {spawn_block}→{target_blk} 补贴路段（当前路费 {toll}，档位 {tier}）tape:road"),
                "budget": { "coins": 0, "toll": 0, "moves": 0 },
                "pre": [
                    format!("me.block == \"{spawn_block}\""),
                    format!("roads[\"{target_blk}\"] > 0")
                ],
                "do": [{ "repair": { "to": target_blk, "tier": tier } }],
                "post": ["delta(inv.ore) < 0"],
                "deadline_min": 5,
            });
            let sub = ctx
                .engine
                .submit(&spec, &probe.lane, "routine:闪电修路", true, Some(0));
            if let Some(wid) = sub.get("wo_id").and_then(Value::as_str) {
                let _ = ctx.engine.wait(wid, 30.0).await;
            }
        })
    }
}

// ============================================================================
// 7. HousekeepingRoutine: Possession idle lease sweep, cache pruning, retired_slugs.json
// ============================================================================

pub struct HousekeepingRoutine {
    retired_mtime: Mutex<Option<SystemTime>>,
}

impl HousekeepingRoutine {
    pub fn new() -> Self {
        Self {
            retired_mtime: Mutex::new(None),
        }
    }
}

impl Default for HousekeepingRoutine {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutineTask for HousekeepingRoutine {
    fn id(&self) -> &str {
        "housekeeping"
    }

    fn interval_ms(&self) -> u64 {
        30_000
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Arc<HubContext>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            ctx.possess.sweep();
            ctx.prune_transient_caches();

            // Check `state_dir/retired_slugs.json` via mtime so retired residents are moved to `park`
            let retired_path = ctx.state_dir.join("retired_slugs.json");
            if let Ok(meta) = fs::metadata(&retired_path) {
                if let Ok(mtime) = meta.modified() {
                    let changed = {
                        let mut prev = self.retired_mtime.lock();
                        if prev.as_ref() == Some(&mtime) {
                            false
                        } else {
                            *prev = Some(mtime);
                            true
                        }
                    };
                    if changed {
                        if let Some(doc) = read_json_file(&retired_path) {
                            let slugs: Vec<String> = doc
                                .as_array()
                                .or_else(|| doc.get("slugs").and_then(Value::as_array))
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let park = ctx.roster.park_lane();
                            for s in slugs {
                                if let Some(r) = ctx.roster.get_resident(&s) {
                                    if r.lane != park {
                                        let _ = ctx.roster.assign(&s, &park);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
    }
}
