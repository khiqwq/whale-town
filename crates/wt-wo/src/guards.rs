//! Pluggable, extensible pre-execution `GuardPipeline` (`GuardRule` + `GuardRegistry`),
//! built-in WhaleTown safety guards, land-sale payment anti-replay ledger, and `sleep_guard`.

use crate::expr::{as_i64_or_zero, as_opt_i64, SeedSnapshot, Snapshot};
use crate::lint::{LintReport, LintStep};
use crate::types::{atomic_write_str, WoConfig};
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use wt_protocol::{
    estimate_eat_recovery, lookup_building_cost, BlockCoord, CredentialStore, QualityTier,
    MAX_HUNGER, MIN_SAFE_HUNGER_AFTER_MOVES, MOVE_HUNGER_COST,
};

// ============================================================================
// Extensible Guard Trait, Context & Registry
// ============================================================================

/// Execution context passed to each [`GuardRule`] in the [`GuardPipeline`].
pub struct GuardContext<'a> {
    pub lint: &'a LintReport,
    pub snap: &'a Snapshot,
    pub config: &'a WoConfig,
    pub cred_store: &'a CredentialStore,
    /// Pre-computed simulated block BEFORE each `core` step index (`0..core.len()`).
    step_blocks: Vec<Option<String>>,
    /// Additional failures recorded by multi-error guards during a single `check` pass.
    extra_failures: Vec<String>,
}

impl<'a> GuardContext<'a> {
    pub fn new(
        lint: &'a LintReport,
        snap: &'a Snapshot,
        config: &'a WoConfig,
        cred_store: &'a CredentialStore,
    ) -> Self {
        let core = lint.core_steps();
        let mut step_blocks = Vec::with_capacity(core.len());
        let mut cur_blk = snap.me.block.clone();
        for s in &core {
            step_blocks.push(cur_blk.clone());
            if s.verb == "move" {
                if let Some(to) = s.args.get("to").and_then(Value::as_str) {
                    cur_blk = Some(to.to_string());
                }
            }
        }
        Self {
            lint,
            snap,
            config,
            cred_store,
            step_blocks,
            extra_failures: Vec::new(),
        }
    }

    /// Simulated resident block immediately before `core_steps()[core_idx]` executes.
    pub fn block_before_core_step(&self, core_idx: usize) -> Option<&str> {
        self.step_blocks
            .get(core_idx)
            .and_then(|opt| opt.as_deref())
    }

    /// Record a guard failure while continuing to inspect subsequent steps in the same guard.
    pub fn push_failure(&mut self, msg: impl Into<String>) {
        self.extra_failures.push(msg.into());
    }

    fn finish_rule_result(&mut self, res: Result<(), String>, out: &mut Vec<String>) {
        let mut drained: Vec<String> = self.extra_failures.drain(..).collect();
        if let Err(primary) = res {
            if !drained.iter().any(|x| x == &primary) {
                out.push(primary);
            }
        }
        out.append(&mut drained);
    }
}

/// Pluggable pre-execution safety guard rule.
pub trait GuardRule: Send + Sync {
    fn name(&self) -> &'static str;
    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String>;
}

/// Thread-safe registry of [`GuardRule`]s supporting runtime extension via [`GuardRegistry::register_custom_guard`].
pub struct GuardRegistry {
    rules: RwLock<Vec<Arc<dyn GuardRule>>>,
}

impl Default for GuardRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl GuardRegistry {
    pub fn empty() -> Self {
        Self {
            rules: RwLock::new(Vec::new()),
        }
    }

    /// Construct a `GuardRegistry` populated with all 6 built-in WhaleTown v1.5 core guards.
    pub fn with_builtins() -> Self {
        let reg = Self::empty();
        reg.register_custom_guard(SleepingGuard);
        reg.register_custom_guard(SeedAndFarmGuard);
        reg.register_custom_guard(LandSaleGuard);
        reg.register_custom_guard(TradeAndMerchantGuard);
        reg.register_custom_guard(MoveTollHungerGuard);
        reg.register_custom_guard(CoinBudgetGuard);
        reg
    }

    /// Register a custom [`GuardRule`] (replaces any existing rule with the same `name()`, or appends to pipeline).
    pub fn register_custom_guard<G: GuardRule + 'static>(&self, guard: G) {
        let arc: Arc<dyn GuardRule> = Arc::new(guard);
        let mut w = self.rules.write();
        if let Some(existing) = w.iter_mut().find(|r| r.name() == arc.name()) {
            *existing = arc;
        } else {
            w.push(arc);
        }
    }

    pub fn rules(&self) -> Vec<Arc<dyn GuardRule>> {
        self.rules.read().clone()
    }

    pub fn len(&self) -> usize {
        self.rules.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Access the process-wide global [`GuardRegistry`].
pub fn global_guard_registry() -> &'static GuardRegistry {
    static REG: OnceLock<GuardRegistry> = OnceLock::new();
    REG.get_or_init(GuardRegistry::with_builtins)
}

/// Register a custom [`GuardRule`] in the global [`GuardRegistry`].
pub fn register_custom_guard<G: GuardRule + 'static>(guard: G) {
    global_guard_registry().register_custom_guard(guard);
}

/// Executor pipeline that runs all registered [`GuardRule`]s against a [`Snapshot`].
pub struct GuardPipeline;

impl GuardPipeline {
    /// Run the global [`GuardRegistry`] pipeline and return all guard failure messages.
    pub fn run(
        lint: &LintReport,
        snap: &Snapshot,
        config: &WoConfig,
        cred_store: &CredentialStore,
    ) -> Vec<String> {
        Self::run_with_registry(global_guard_registry(), lint, snap, config, cred_store)
    }

    /// Run a specific [`GuardRegistry`] pipeline and return all guard failure messages.
    pub fn run_with_registry(
        registry: &GuardRegistry,
        lint: &LintReport,
        snap: &Snapshot,
        config: &WoConfig,
        cred_store: &CredentialStore,
    ) -> Vec<String> {
        let mut ctx = GuardContext::new(lint, snap, config, cred_store);
        let mut failures = Vec::new();
        for rule in registry.rules() {
            let res = rule.check(&mut ctx);
            ctx.finish_rule_result(res, &mut failures);
        }
        failures
    }
}

// ============================================================================
// 1. Sleeping Guard
// ============================================================================

/// Rejects core operations on a sleeping resident unless `wake` was the first step.
pub struct SleepingGuard;

impl GuardRule for SleepingGuard {
    fn name(&self) -> &'static str {
        "sleeping"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let first_is_wake = ctx.lint.steps.first().map_or(false, |s| s.verb == "wake");
        if ctx.snap.me.sleeping && !ctx.lint.core_steps().is_empty() && !first_is_wake {
            return Err(
                "账号在主动休眠：工单第 1 步必须是 wake（唤醒不耗配额，需满 600 秒锁定）"
                    .to_string(),
            );
        }
        Ok(())
    }
}

// ============================================================================
// 2. Anti-Extinction Seed & Private Farm Guard
// ============================================================================

/// Dynamically tracks `propagate` (+1) and `plant` (-1) within the same work order:
/// - Propagatable seeds (`remaining_uses > 0` or `None`) must retain `>= 2` before planting;
/// - Exhausted tail seeds (`remaining_uses == 0`) are allowed to plant down to the last 1 seed;
/// - Enforces private/authorized farm planting when `WoConfig::allow_public_farm == false`.
pub struct SeedAndFarmGuard;

impl GuardRule for SeedAndFarmGuard {
    fn name(&self) -> &'static str {
        "seed_and_farm"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let core = ctx.lint.core_steps();
        let mut seed_delta: HashMap<String, i64> = HashMap::new();

        for (idx, s) in core.iter().enumerate() {
            let tag = step_tag(s);
            match s.verb.as_str() {
                "propagate" => {
                    if let Some(sp) = s.args.get("species").and_then(Value::as_str) {
                        *seed_delta.entry(sp.to_string()).or_insert(0) += 1;
                    }
                }
                "plant" => {
                    let mut is_rubber_species = false;
                    if let Some(sp) = s.args.get("species").and_then(Value::as_str) {
                        match &ctx.snap.seeds {
                            None => {
                                ctx.push_failure(format!("{tag}：没取到种子表，无法做防灭绝检查"));
                            }
                            Some(seeds_map) => {
                                let entry = seeds_map
                                    .get(sp)
                                    .cloned()
                                    .unwrap_or_else(SeedSnapshot::gone_default);
                                if matches!(entry.crop.as_deref(), Some("RUBBER_TREE" | "RUBBER")) {
                                    is_rubber_species = true;
                                }
                                let have =
                                    entry.quantity + seed_delta.get(sp).copied().unwrap_or(0);
                                let can_prop = match entry.remaining_uses {
                                    None => !entry.gone,
                                    Some(u) => u > 0,
                                };
                                let min_keep = if can_prop { 2 } else { 1 };
                                if have < min_keep {
                                    ctx.push_failure(format!(
                                        "{tag}：种子 {sp} 现有 {have} 粒（<{min_keep}），防灭绝闸门拒绝；先扩繁"
                                    ));
                                }
                                *seed_delta.entry(sp.to_string()).or_insert(0) -= 1;
                            }
                        }
                    }

                    // v1.5.1 guardrail: ALWAYS forbid planting RUBBER_TREE on public land or starter grids
                    if is_rubber_species {
                        let gid_opt = s.args.get("grid").and_then(Value::as_str);
                        let is_private_grid = gid_opt.map_or(false, |gid| {
                            !gid.starts_with("starter:")
                                && ctx.snap.wh.get(gid).map_or(false, |g| {
                                    matches!(g.relation.as_str(), "owned" | "authorized")
                                })
                        });
                        if !is_private_grid {
                            ctx.push_failure(format!(
                                "{tag}：v1.5.1 公地胶树寿命减半（6/8/9 轮）且割胶再生周期 90 分钟，严禁在公地或初始格种植 RUBBER_TREE，请改种在自有/授权私地 FARM"
                            ));
                        }
                    } else if !ctx.config.allow_public_farm {
                        if let Some(gid) = s.args.get("grid").and_then(Value::as_str) {
                            let is_private = ctx.snap.wh.get(gid).map_or(false, |g| {
                                matches!(g.relation.as_str(), "owned" | "authorized")
                            });
                            if !is_private {
                                ctx.push_failure(format!(
                                    "{tag}：{gid} 不在本号自有/授权地块里（当前配置禁止种公地）"
                                ));
                            }
                        } else if let (Some(gx), Some(gy)) = (
                            s.args.get("gx").and_then(Value::as_i64),
                            s.args.get("gy").and_then(Value::as_i64),
                        ) {
                            let sim_blk = ctx.block_before_core_step(idx);
                            let suffix = format!(":{gx},{gy}");
                            let is_private = ctx.snap.wh.values().any(|g| {
                                matches!(g.relation.as_str(), "owned" | "authorized")
                                    && g.grid_id.ends_with(&suffix)
                                    && (sim_blk.is_none() || g.block.as_deref() == sim_blk)
                            });
                            if !is_private {
                                ctx.push_failure(format!(
                                    "{tag}：坐标 ({gx},{gy}) 不在本号自有/授权私田里（当前配置禁止种公地）"
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        finalize_guard(&ctx.extra_failures)
    }
}

// ============================================================================
// 3. Dual-Channel Land Sale Guard (`SELL_GRID` + `transfer_grid`)
// ============================================================================

/// Enforces ownership, non-starter, empty warehouse, non-delinquent tax status, and
/// anti-replay payment verification (`grid_sales.jsonl` + `/block/events?event_type=transfer`)
/// when transferring land to an external player.
pub struct LandSaleGuard;

impl GuardRule for LandSaleGuard {
    fn name(&self) -> &'static str {
        "land_sale"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let rid = ctx.snap.me.resident_id.as_deref();
        let core = ctx.lint.core_steps();
        let mut used_payments = load_used_payment_events(&ctx.config.paths.grid_sales_file);

        for (idx, s) in core.iter().enumerate() {
            let tag = step_tag(s);
            let sim_blk = ctx.block_before_core_step(idx).map(str::to_string);

            if s.verb == "list" && s.args.get("side").and_then(Value::as_str) == Some("SELL_GRID") {
                let Some(gid) = s.args.get("target").and_then(Value::as_str) else {
                    ctx.push_failure(format!("{tag}：SELL_GRID 要写 target（要卖的地块）"));
                    continue;
                };
                if gid.starts_with("starter:") {
                    ctx.push_failure(format!("{tag}：个人储物柜不能卖"));
                    continue;
                }
                let Some(g) = ctx.snap.wh.get(gid) else {
                    ctx.push_failure(format!("{tag}：{gid} 不是本号的地，不能挂卖"));
                    continue;
                };
                if g.owner.as_deref() != rid {
                    ctx.push_failure(format!("{tag}：{gid} 不是本号的地，不能挂卖"));
                    continue;
                }
                if let (Some(gb), Some(sb)) = (g.block.as_deref(), sim_blk.as_deref()) {
                    if gb != sb {
                        ctx.push_failure(format!("{tag}：{gid} 不在本号所在的区块"));
                    }
                }
                if g.building.as_deref() == Some("WAREHOUSE")
                    && (g.storage_unknown || g.used.unwrap_or(0) > 0)
                {
                    ctx.push_failure(format!("{tag}：仓库 {gid} 要先清空"));
                }
                if is_delinquent_tax(g.tax_status()) {
                    ctx.push_failure(format!("{tag}：{gid} 欠税失信，先缴税才能卖"));
                }
                continue;
            }

            if s.verb == "transfer_grid" {
                let gid = s.args.get("grid").and_then(Value::as_str).unwrap_or("");
                let to = s.args.get("to").and_then(Value::as_str).unwrap_or("");

                if gid.starts_with("starter:") {
                    ctx.push_failure(format!("{tag}：个人储物柜不能过户"));
                } else if let Some(g) = ctx.snap.wh.get(gid) {
                    if g.owner.as_deref() != rid {
                        ctx.push_failure(format!("{tag}：{gid} 的地主不是本号，不能过户"));
                    }
                    if g.building.as_deref() == Some("WAREHOUSE")
                        && (g.storage_unknown || g.used.unwrap_or(0) > 0)
                    {
                        let used_desc = if g.storage_unknown {
                            "未知".to_string()
                        } else {
                            g.used.unwrap_or(0).to_string()
                        };
                        ctx.push_failure(format!(
                            "{tag}：仓库 {gid} 要先清空（现在占用 {used_desc}）"
                        ));
                    }
                    if is_delinquent_tax(g.tax_status()) {
                        ctx.push_failure(format!(
                            "{tag}：{gid} 已经欠税失信（{}），失信地块不能过户：先缴税",
                            g.tax_status().unwrap_or("DELINQUENT")
                        ));
                    }
                } else {
                    ctx.push_failure(format!(
                        "{tag}：{gid} 不在本号的地块里（快照没看到），不能过户"
                    ));
                }

                if !to.is_empty() && Some(to) == rid {
                    ctx.push_failure(format!("{tag}：不能过户给自己"));
                } else if !to.is_empty() && !ctx.cred_store.is_team_rid(to) {
                    let price = as_opt_i64(s.args.get("price")).unwrap_or(0);
                    let paid_since = as_opt_i64(s.args.get("paid_since")).unwrap_or(0);
                    if price <= 0 {
                        ctx.push_failure(format!(
                            "{tag}：卖给外人（{to}）必须写 price（成交价，币）——执行器要先核对对方付了钱"
                        ));
                    } else if ctx.snap.transfers_in.is_none() {
                        ctx.push_failure(format!(
                            "{tag}：读不到本区块的转账记录，无法确认买家付了钱，不过户"
                        ));
                    } else {
                        match find_unclaimed_payment(
                            ctx.snap,
                            &used_payments,
                            to,
                            price,
                            paid_since,
                        ) {
                            Some(ev) => {
                                if let Some(ev_key) = payment_event_key(&ev) {
                                    used_payments.insert(ev_key);
                                }
                            }
                            None => {
                                ctx.push_failure(format!(
                                    "{tag}：还没收到买家 {to} 的 {price} 币（要 TA 先 /transfer 给本号，同一笔钱只能抵一块地）：先收钱，再过户"
                                ));
                            }
                        }
                    }
                }
            }
        }

        finalize_guard(&ctx.extra_failures)
    }
}

fn is_delinquent_tax(status: Option<&str>) -> bool {
    status.map_or(false, |s| {
        matches!(
            s.trim().to_ascii_uppercase().as_str(),
            "DELINQUENT" | "FORECLOSED" | "SEIZED"
        )
    })
}

/// Normalize an event's `event_id` (int or string) to a canonical string key for anti-replay deduplication.
pub fn payment_event_key(ev: &Value) -> Option<String> {
    let v = ev.get("event_id")?;
    if let Some(s) = v.as_str() {
        (!s.is_empty()).then(|| s.to_string())
    } else if let Some(n) = v.as_i64() {
        Some(n.to_string())
    } else {
        v.as_u64().map(|u| u.to_string())
    }
}

/// Load all previously consumed payment `event_id`s from `state/wo/grid_sales.jsonl`.
pub fn load_used_payment_events(sales_file: &Path) -> HashSet<String> {
    let Ok(raw) = fs::read_to_string(sales_file) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(pe) = val.get("payment_event") {
                if let Some(s) = pe.as_str() {
                    if !s.is_empty() {
                        out.insert(s.to_string());
                    }
                } else if let Some(n) = pe.as_i64() {
                    out.insert(n.to_string());
                }
            }
        }
    }
    out
}

/// Locate a qualifying buyer->seller coin transfer in `snap.transfers_in` that has not yet been used
/// to settle any previous land sale.
pub fn find_unclaimed_payment(
    snap: &Snapshot,
    used_events: &HashSet<String>,
    buyer_rid: &str,
    min_price: i64,
    since_ts: i64,
) -> Option<Value> {
    let seller_rid = snap.me.resident_id.as_deref()?;
    let transfers = snap.transfers_in.as_ref()?;
    for ev in transfers {
        let Some(pl) = ev.get("payload").and_then(Value::as_object) else {
            continue;
        };
        let from_ok = pl.get("from_resident_id").and_then(Value::as_str) == Some(buyer_rid);
        let to_ok = pl.get("to_resident_id").and_then(Value::as_str) == Some(seller_rid);
        let coins_ok = as_i64_or_zero(pl.get("coins")) >= min_price;
        let ts_ok = as_i64_or_zero(ev.get("created_at")) >= since_ts;
        let Some(ev_key) = payment_event_key(ev) else {
            continue;
        };
        if from_ok && to_ok && coins_ok && ts_ok && !used_events.contains(&ev_key) {
            return Some(ev.clone());
        }
    }
    None
}

/// Append a settled external land sale to `state/wo/grid_sales.jsonl` so the payment event can never be replayed.
pub fn record_grid_sale(
    sales_file: &Path,
    wo_id: &str,
    grid_id: &str,
    buyer_rid: &str,
    price: i64,
    payment_event: Option<&Value>,
) {
    let ev_id_val = payment_event
        .and_then(|ev| ev.get("event_id"))
        .cloned()
        .unwrap_or(Value::Null);
    let rec = json!({
        "wo_id": wo_id,
        "grid": grid_id,
        "buyer": buyer_rid,
        "price": price,
        "payment_event": ev_id_val,
        "at": crate::types::now_epoch_f64() as i64,
    });
    // Durability-first: this ledger is the anti-replay guard for real coin payments, so it must be
    // on disk before the next step runs. A detached channel/try_send writer could drop the record
    // (dropped guard => replayable payment), and a plain `O_APPEND` write can leave a torn line if
    // the process dies mid-write; readers would then skip that payment as "unused". Use the
    // tmp+rename atomic writer and serialize in-process writers instead.
    static SALES_LEDGER_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SALES_LEDGER_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let existing = fs::read_to_string(sales_file).unwrap_or_default();
    let line = serde_json::to_string(&rec).unwrap_or_default();
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&line);
    next.push('\n');
    let _ = atomic_write_str(sales_file, &next);
}

// ============================================================================
// 4. Trade Listing `fill` & Merchant `bid` Guard
// ============================================================================

/// Validates trade-post `fill` (`OPEN/ACTIVE`, in-block, not reserved for another player,
/// `SELL_*` mandatory `max_price`, `BUY_*` optional `min_price`) and merchant `bid` (`BIDDING`, in-block).
pub struct TradeAndMerchantGuard;

impl GuardRule for TradeAndMerchantGuard {
    fn name(&self) -> &'static str {
        "trade_and_merchant"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let rid = ctx.snap.me.resident_id.as_deref();
        let core = ctx.lint.core_steps();

        for (idx, s) in core.iter().enumerate() {
            let tag = step_tag(s);
            let sim_blk = ctx.block_before_core_step(idx).map(str::to_string);

            if s.verb == "fill" {
                let lid = s.args.get("listing").and_then(Value::as_str).unwrap_or("");
                let li_opt = ctx.snap.listings.as_ref().and_then(|m| m.get(lid)).cloned();
                let Some(li) = li_opt.filter(|l| l.status != "GONE") else {
                    ctx.push_failure(format!(
                        "{tag}：挂单 {lid} 在当前区块看不到（已成交/撤单/不在本区块）"
                    ));
                    continue;
                };
                if !matches!(li.status.as_str(), "" | "OPEN" | "ACTIVE") {
                    ctx.push_failure(format!("{tag}：挂单状态 {}", li.status));
                }
                if let Some(rf) = li.reserved_for.as_deref().filter(|s| !s.is_empty()) {
                    if Some(rf) != rid {
                        ctx.push_failure(format!("{tag}：定向挂单（只给 {rf}），我方不能成交"));
                    }
                }
                let side = li.side.as_deref().unwrap_or("");
                if let Some(exp_side) = s.args.get("expect_side").and_then(Value::as_str) {
                    if side != exp_side {
                        ctx.push_failure(format!("{tag}：挂单方向是 {side}，工单预期 {exp_side}"));
                    }
                }
                if side.starts_with("SELL") {
                    match as_opt_i64(s.args.get("max_price")) {
                        None => {
                            ctx.push_failure(format!("{tag}：买入（{side} 挂单）必须给 max_price"));
                        }
                        Some(max_p) => match li.price_coins {
                            Some(p) if p <= max_p => {}
                            other => {
                                ctx.push_failure(format!(
                                    "{tag}：要价 {} > max_price {max_p}",
                                    other.map_or_else(|| "未知".to_string(), |v| v.to_string())
                                ));
                            }
                        },
                    }
                } else if side.starts_with("BUY") {
                    if let Some(min_p) = as_opt_i64(s.args.get("min_price")) {
                        match li.price_coins {
                            Some(p) if p >= min_p => {}
                            other => {
                                ctx.push_failure(format!(
                                    "{tag}：出价 {} < min_price {min_p}",
                                    other.map_or_else(|| "未知".to_string(), |v| v.to_string())
                                ));
                            }
                        }
                    }
                }
                if let (Some(lb), Some(sb)) = (li.block.as_deref(), sim_blk.as_deref()) {
                    if lb != sb {
                        ctx.push_failure(format!("{tag}：挂单在 {lb}，人在 {sb}"));
                    }
                }
            } else if s.verb == "bid" {
                let oid = s.args.get("order").and_then(Value::as_str).unwrap_or("");
                let mo_opt = ctx
                    .snap
                    .merchants
                    .as_ref()
                    .and_then(|m| m.get(oid))
                    .cloned();
                let Some(mo) = mo_opt.filter(|m| m.status != "GONE") else {
                    ctx.push_failure(format!("{tag}：商人单 {oid} 已不在场"));
                    continue;
                };
                if let (Some(mb), Some(sb)) = (mo.block.as_deref(), sim_blk.as_deref()) {
                    if mb != sb {
                        ctx.push_failure(format!("{tag}：商人在 {mb}，人在 {sb}"));
                    }
                }
                if !matches!(mo.status.as_str(), "" | "BIDDING") {
                    ctx.push_failure(format!("{tag}：商人单状态 {}，不在竞价期", mo.status));
                }
            }
        }

        finalize_guard(&ctx.extra_failures)
    }
}

// ============================================================================
// 5. Multi-Hop Move, Hunger (`estimate_eat_recovery`) & Vehicle `max_toll` Guard
// ============================================================================

/// Simulates `eat` recovery (via `wt_protocol::estimate_eat_recovery` + picky-eater history),
/// `unequip(vehicle)`, `exchange`, and multi-hop `move` steps:
/// - Verifies orthogonal adjacency for every hop;
/// - Accumulates known road tolls across ALL hops (not just hop 1!) and checks both `budget.toll`
///   and `me.tc + me.coins` wallet affordability;
/// - Intercepts `hop_toll > vehicle_max_toll` before hitting `VEHICLE_BLOCKED_BY_TOLL`;
/// - Verifies post-move hunger stays `>= MIN_SAFE_HUNGER_AFTER_MOVES` (`60`).
pub struct MoveTollHungerGuard;

impl GuardRule for MoveTollHungerGuard {
    fn name(&self) -> &'static str {
        "move_toll_hunger"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let core = ctx.lint.core_steps();
        let grid_dim = ctx.config.lint_options.grid_dim;

        let mut sim_block = ctx.snap.me.block.clone();
        let mut sim_hunger: Option<u32> = ctx
            .snap
            .me
            .hunger
            .map(|h| h.clamp(0, MAX_HUNGER as i64) as u32);
        let mut sim_recent = initial_recent_meals(ctx.snap);
        let mut sim_max_toll = ctx.snap.me.vehicle_max_toll;
        let mut sim_veh_dur = ctx.snap.me.vehicle_dur;
        let mut sim_tc_bonus: i64 = 0;

        let mut move_idx = 0usize;
        let mut total_toll_est: i64 = 0;
        let mut repaired_drop: HashMap<(String, String), i64> = HashMap::new();

        for s in &core {
            let tag = step_tag(s);
            match s.verb.as_str() {
                "unequip" => {
                    if s.args
                        .get("slot")
                        .and_then(Value::as_str)
                        .map_or(false, |sl| sl.eq_ignore_ascii_case("vehicle"))
                    {
                        sim_max_toll = None;
                        sim_veh_dur = None;
                    }
                }
                "repair" => {
                    if let (Some(from_blk), Some(to_blk)) = (
                        sim_block.as_deref(),
                        s.args.get("to").and_then(Value::as_str),
                    ) {
                        let known_toll = if move_idx == 0 {
                            ctx.snap
                                .adjacent_roads
                                .as_ref()
                                .and_then(|r| r.get(to_blk))
                                .copied()
                        } else {
                            ctx.snap
                                .road_tolls
                                .get(&(from_blk.to_string(), to_blk.to_string()))
                                .copied()
                        };
                        if let Some(raw_t) = known_toll {
                            let prior_red = repaired_drop
                                .get(&(from_blk.to_string(), to_blk.to_string()))
                                .copied()
                                .unwrap_or(0);
                            if raw_t - prior_red <= 0 {
                                ctx.push_failure(format!(
                                    "{tag}：路段 {from_blk}→{to_blk} 当前实时路费已为 0（满分路），无需修缮（已拦截避免空跑扣饱食）"
                                ));
                            }
                        }
                        let drop_pts = match s
                            .args
                            .get("tier")
                            .and_then(Value::as_str)
                            .unwrap_or("small")
                        {
                            "large" => 20,
                            "medium" => 10,
                            _ => 1,
                        };
                        *repaired_drop
                            .entry((from_blk.to_string(), to_blk.to_string()))
                            .or_insert(0) += drop_pts;
                        *repaired_drop
                            .entry((to_blk.to_string(), from_blk.to_string()))
                            .or_insert(0) += drop_pts;
                    }
                }
                "exchange" => {
                    let mats: i64 = ["ore", "wood", "salt", "fruit"]
                        .iter()
                        .map(|k| as_i64_or_zero(s.args.get(*k)))
                        .sum();
                    sim_tc_bonus += mats * 10;
                }
                "eat" => {
                    if let Some(cur_h) = sim_hunger {
                        let fcode = s
                            .args
                            .get("food")
                            .and_then(Value::as_str)
                            .unwrap_or("FRUIT")
                            .trim()
                            .to_ascii_uppercase();
                        let tier_str = s
                            .args
                            .get("tier")
                            .and_then(Value::as_str)
                            .unwrap_or("NORMAL");
                        let quality = tier_str
                            .parse::<QualityTier>()
                            .unwrap_or(QualityTier::Normal);
                        let qty = as_opt_i64(s.args.get("qty")).unwrap_or(1).max(1) as u32;

                        if let Some((next_h, next_recent)) =
                            estimate_eat_recovery(&fcode, quality, qty, cur_h, &sim_recent)
                        {
                            sim_hunger = Some(next_h);
                            sim_recent = next_recent;
                        } else {
                            // Conservative fallback for custom/modded food items
                            let gain = 25u32.saturating_mul(qty);
                            sim_hunger = Some((cur_h + gain).min(MAX_HUNGER));
                        }
                    }
                }
                "move" => {
                    move_idx += 1;
                    let to_blk = s.args.get("to").and_then(Value::as_str).unwrap_or("");
                    let mut hop_toll: Option<i64> = None;

                    if move_idx == 1 {
                        match &ctx.snap.adjacent_roads {
                            None => {
                                ctx.push_failure(format!("{tag}：没取到当前区块的 adjacent_roads"));
                            }
                            Some(roads) => match roads.get(to_blk) {
                                None => {
                                    let avail: Vec<&str> =
                                        roads.keys().map(String::as_str).collect();
                                    ctx.push_failure(format!(
                                        "{tag}：{} 与 {to_blk} 不相邻（可去：{}）",
                                        sim_block.as_deref().unwrap_or("?"),
                                        avail.join(", ")
                                    ));
                                }
                                Some(&t) => {
                                    let red = sim_block
                                        .as_deref()
                                        .and_then(|fb| {
                                            repaired_drop.get(&(fb.to_string(), to_blk.to_string()))
                                        })
                                        .copied()
                                        .unwrap_or(0);
                                    let eff_t = (t - red).max(0);
                                    hop_toll = Some(eff_t);
                                    total_toll_est += eff_t;
                                }
                            },
                        }
                    } else if let Some(from_blk) = sim_block.as_deref() {
                        if let (Ok(c1), Ok(c2)) = (
                            BlockCoord::parse_with_dim(from_blk, grid_dim),
                            BlockCoord::parse_with_dim(to_blk, grid_dim),
                        ) {
                            if !c1.is_adjacent(c2) {
                                ctx.push_failure(format!("{tag}：{from_blk} 与 {to_blk} 不相邻"));
                            }
                        }
                        if let Some(&t) = ctx
                            .snap
                            .road_tolls
                            .get(&(from_blk.to_string(), to_blk.to_string()))
                        {
                            let red = repaired_drop
                                .get(&(from_blk.to_string(), to_blk.to_string()))
                                .copied()
                                .unwrap_or(0);
                            let eff_t = (t - red).max(0);
                            hop_toll = Some(eff_t);
                            total_toll_est += eff_t;
                        }
                    }

                    // Vehicle `max_toll` check (prevents mid-route VEHICLE_BLOCKED_BY_TOLL)
                    let veh_active = sim_veh_dur.map_or(true, |d| d > 0);
                    if let (Some(ht), Some(max_t)) = (hop_toll, sim_max_toll) {
                        if veh_active && ht > max_t {
                            ctx.push_failure(format!(
                                "{tag}：路段 {}→{to_blk} 路费 {ht} 超过载具通行限高 max_toll={max_t}",
                                sim_block.as_deref().unwrap_or("?")
                            ));
                        }
                    }
                    if let Some(d) = sim_veh_dur {
                        if d > 0 {
                            let next_d = d - 1;
                            sim_veh_dur = Some(next_d);
                            if next_d <= 0 {
                                sim_max_toll = None;
                            }
                        }
                    }

                    // Hunger threshold check
                    let min_before_move = MOVE_HUNGER_COST + MIN_SAFE_HUNGER_AFTER_MOVES;
                    match sim_hunger {
                        Some(h) if h >= min_before_move => {
                            sim_hunger = Some(h - MOVE_HUNGER_COST);
                        }
                        other => {
                            let h_desc =
                                other.map_or_else(|| "未知".to_string(), |v| v.to_string());
                            ctx.push_failure(format!(
                                "{tag}：移动后饱食 {h_desc} - {MOVE_HUNGER_COST} 会低于 {MIN_SAFE_HUNGER_AFTER_MOVES}"
                            ));
                        }
                    }

                    if !to_blk.is_empty() {
                        sim_block = Some(to_blk.to_string());
                    }
                }
                _ => {}
            }
        }

        if move_idx > 0 {
            if total_toll_est > ctx.lint.budget.toll {
                ctx.push_failure(format!(
                    "累计路费 {total_toll_est} 超出 budget.toll={}",
                    ctx.lint.budget.toll
                ));
            }
            if let (Some(tc), Some(coins)) = (ctx.snap.me.tc, ctx.snap.me.coins) {
                let avail = tc.max(0) + sim_tc_bonus + coins.max(0);
                if total_toll_est > avail {
                    ctx.push_failure(format!(
                        "路费不足：累计路费 {total_toll_est}，但路费券 {} + 鲸币 {coins} 不足支付",
                        tc.max(0) + sim_tc_bonus
                    ));
                }
            }
        }

        finalize_guard(&ctx.extra_failures)
    }
}

/// Build the initial 3-meal picky-eater history from `snap.me.recent_meals`, falling back to
/// synthesizing entries from `snap.me.picky` (`picky_eater_penalties`) if `recent_meals` was omitted.
fn initial_recent_meals(snap: &Snapshot) -> Vec<String> {
    if !snap.me.recent_meals.is_empty() {
        return snap.me.recent_meals.clone();
    }
    let mut synth = Vec::new();
    for (food_code, pen_val) in &snap.me.picky {
        let code = food_code.trim().to_ascii_uppercase();
        let repeats = if let Some(mult) = pen_val
            .as_f64()
            .or_else(|| pen_val.get("multiplier").and_then(Value::as_f64))
        {
            if mult <= 0.45 {
                2
            } else if mult < 0.99 {
                1
            } else {
                0
            }
        } else if let Some(cnt) = pen_val
            .get("count")
            .or_else(|| pen_val.get("repeats"))
            .and_then(Value::as_u64)
        {
            (cnt as usize).min(2)
        } else {
            0
        };
        for _ in 0..repeats {
            if synth.len() < 3 {
                synth.push(code.clone());
            }
        }
    }
    synth
}

// ============================================================================
// 6. Coin Budget Guard (All Coin-Spending Verbs)
// ============================================================================

/// Accumulates expected coin expenditure across ALL coin-spending verbs:
/// `fill(SELL_*) + pay_tax + reclaim.coins + build(BUILDING_COSTS) + transfer.coins + forum_post(FREE=10/PAID=20) + forum_reply(5) + arena_challenge(wager_coins)`
/// and verifies `total <= budget.coins`.
pub struct CoinBudgetGuard;

impl GuardRule for CoinBudgetGuard {
    fn name(&self) -> &'static str {
        "coin_budget"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        let mut spend: i64 = 0;
        let grid_dim = ctx.config.lint_options.grid_dim;
        let mut sim_blk = ctx
            .snap
            .me
            .block
            .clone()
            .or_else(|| ctx.lint.start_block.clone());

        for s in ctx.lint.core_steps() {
            match s.verb.as_str() {
                "move" => {
                    if let Some(to_b) = s.args.get("to").and_then(Value::as_str) {
                        sim_blk = Some(to_b.to_string());
                    }
                }
                "fill" => {
                    if let Some(lid) = s.args.get("listing").and_then(Value::as_str) {
                        if let Some(li) = ctx.snap.listings.as_ref().and_then(|m| m.get(lid)) {
                            if li.status != "GONE"
                                && li
                                    .side
                                    .as_deref()
                                    .map_or(false, |sd| sd.starts_with("SELL"))
                            {
                                spend += li.price_coins.unwrap_or(0).max(0);
                            }
                        }
                    }
                }
                "pay_tax" => {
                    let periods = as_i64_or_zero(s.args.get("periods")).max(0);
                    spend += 100 * periods;
                }
                "reclaim" => {
                    if let Some(explicit_c) = as_opt_i64(s.args.get("coins")) {
                        spend += explicit_c.max(0);
                    } else if s.args.get("site").is_none() {
                        // Omitting `coins` when opening a new reclaim site auto-deducts full ring `required_coins`!
                        if let Some(ref cb) = sim_blk {
                            if let Ok(coord) = BlockCoord::parse_with_dim(cb, grid_dim) {
                                let rspec = wt_protocol::reclaim_ring_cost(coord, grid_dim);
                                spend += rspec.required_coins as i64;
                            }
                        }
                    }
                }
                "build" => {
                    if let Some(btype) = s.args.get("type").and_then(Value::as_str) {
                        if let Some(cost) = lookup_building_cost(btype) {
                            spend += cost.coins as i64;
                        }
                    }
                }
                "transfer" => {
                    spend += as_i64_or_zero(s.args.get("coins")).max(0);
                }
                "forum_post" => {
                    let post_type = s
                        .args
                        .get("post_type")
                        .and_then(Value::as_str)
                        .unwrap_or("FREE");
                    spend += if post_type.eq_ignore_ascii_case("PAID") {
                        20
                    } else {
                        10
                    };
                }
                "forum_reply" => {
                    spend += 5;
                }
                "arena_challenge" => {
                    let wager = as_i64_or_zero(s.args.get("wager")).max(0);
                    let duel_type = s.args.get("type").and_then(Value::as_str).unwrap_or("SPAR");
                    if duel_type.eq_ignore_ascii_case("WAGER") || wager > 0 {
                        spend += wager;
                    }
                }
                _ => {}
            }
        }

        if spend > ctx.lint.budget.coins {
            return Err(format!(
                "预计花费 {spend} 币超出 budget.coins={}",
                ctx.lint.budget.coins
            ));
        }
        Ok(())
    }
}

// ============================================================================
// Trailing `sleep` Bookend Guard (`/auth/offline/check`)
// ============================================================================

/// Evaluate pre-sleep safety checks against `/auth/offline/check` and current `hunger`.
///
/// Unless `emergency == true`:
/// - `can_sleep` must not be `false`;
/// - Sleeping once must still leave at least 1 emergency sleep quota (`quota_max - quota_used - 1 >= 1`);
/// - Resident `hunger` must be `>= min_hunger` (default `200`).
pub fn check_sleep_guard(
    sleep_args: &serde_json::Map<String, Value>,
    offline_check: &Value,
    hunger: Option<i64>,
) -> Vec<String> {
    if sleep_args
        .get("emergency")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let mut fails = Vec::new();
    match offline_check.as_object() {
        Some(obj) if !obj.contains_key("_error") => {
            if obj.get("can_sleep") == Some(&Value::Bool(false)) {
                let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("");
                fails.push(format!("can_sleep=false {reason}").trim().to_string());
            }
            // Clamp malformed upstream values and use saturating arithmetic so a corrupt
            // `quota_*` field can never panic/overflow the daemon; the guard must fail closed.
            let mx = as_opt_i64(obj.get("quota_max_24h")).unwrap_or(3).max(0);
            match as_opt_i64(obj.get("quota_used_24h")) {
                None => fails.push("offline/check 缺 quota_used_24h".to_string()),
                Some(used) => {
                    let used = used.max(0);
                    if used.saturating_add(1) >= mx {
                        fails.push(format!(
                            "休眠配额已用 {used}/{mx}：睡这一次就不剩应急配额（确需请写 emergency: true）"
                        ));
                    }
                }
            }
        }
        _ => {
            fails.push("没取到 /auth/offline/check".to_string());
        }
    }

    let min_h = as_opt_i64(sleep_args.get("min_hunger")).unwrap_or(200);
    match hunger {
        Some(h) if h >= min_h => {}
        other => {
            let h_str = other.map_or_else(|| "未知".to_string(), |v| v.to_string());
            fails.push(format!("饱食 {h_str} < {min_h}：睡前先吃"));
        }
    }
    fails
}

fn step_tag(s: &LintStep) -> String {
    format!("第 {} 步 {}", s.n, s.verb)
}

fn finalize_guard(extra: &[String]) -> Result<(), String> {
    if let Some(first) = extra.first() {
        Err(first.clone())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sleep_guard_fails_closed_on_malformed_quota_values() {
        let args = serde_json::Map::new();

        // `i64::MIN` previously overflowed `quota_max - used - 1` (panic in debug, wrap in release).
        let bad_max = json!({
            "can_sleep": true,
            "quota_used_24h": 0,
            "quota_max_24h": i64::MIN,
        });
        let fails = check_sleep_guard(&args, &bad_max, Some(300));
        assert!(
            fails.iter().any(|f| f.contains("休眠配额")),
            "malformed quota must fail closed, got {fails:?}"
        );

        // A negative used count is treated as zero rather than underflowing the quota check.
        let negative_used = json!({
            "can_sleep": true,
            "quota_used_24h": i64::MIN,
            "quota_max_24h": 3,
        });
        let fails = check_sleep_guard(&args, &negative_used, Some(300));
        assert!(
            !fails.iter().any(|f| f.contains("休眠配额")),
            "negative used count should be clamped to zero, got {fails:?}"
        );
    }
}
