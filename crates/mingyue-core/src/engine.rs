//! Work-Order Submission & Execution Engine (`engine.rs`) backed by `wt-wo`:
//! - Enforces Mingyue lane ownership, verb whitelists, raw-staple block, carry-weight check,
//!   land sale policy, autarky rules, one-product-per-warehouse, Catch-22-safe rubber full-warehouse rule,
//!   vehicle `max_toll`, duplicate/merchant anti-collision, daily coin budget (`spent.json`), and reserve floor;
//! - **On-demand per-account priority worker** (`prio=0` urgent `fulfill` / road sniper jumps ahead):
//!   spawns a lightweight async task ONLY when an account has queued work orders and exits immediately
//!   when the account's queue drains — **0 resident tasks when idle**!

use crate::bus::Bus;
use crate::policy::Policy;
use crate::roster::Roster;
use crate::util::{fmt_ymd_now, now_sec, read_json_file, DirtyTracker};
use crate::world_cache::WorldCache;
use chrono::{Duration as ChronoDuration, Local};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use wt_protocol::{
    batch_mining_crowding_exemption_pct, global_registry, grid_block, BlockCoord, DEFAULT_GRID_DIM,
};
use wt_wo::{
    atomic_write_str, format_rel_path, lint_with_registry, normalize_raw_order, reap_stale_locks,
    Verdict, WoExecutor, WoRunResult,
};

pub const RAW_STAPLES: &[&str] = &[
    "POTATO",
    "CORN",
    "WHEAT",
    "SUGARCANE",
    "PUMPKIN",
    "RICE",
    "SOYBEAN",
];

pub fn verb_label(verb: &str) -> &str {
    match verb {
        "wake" => "唤醒",
        "sleep" => "休眠",
        "cook" => "做饭",
        "eat" => "进食",
        "withdraw" => "取货",
        "deposit" => "存货",
        "transfer" => "转赠",
        "transfer_grid" => "过户地块",
        "plant" => "播种",
        "harvest" => "收获",
        "chop" => "砍伐速生林",
        "uproot" => "铲除农田",
        "discover" => "勘探种子",
        "propagate" => "扩繁",
        "fill" => "成交挂单",
        "list" => "挂单",
        "cancel_listing" => "撤单",
        "bid" => "商人报价",
        "fulfill" => "商人交货",
        "move" => "移动",
        "gather" => "采集",
        "gather_start" => "领采集题",
        "gather_submit" => "交采集答案",
        "gather_batch_start" => "领批量采矿题",
        "gather_batch_submit" => "交批量采矿题",
        "merchant_exam_start" => "领商业考核",
        "merchant_exam_verify" => "交商业考核",
        "skill_start" => "领技能题",
        "skill_submit" => "交技能答案",
        "craft" => "合成",
        "equip" => "装备",
        "unequip" => "卸装备",
        "item_repair" => "修装备",
        "dismantle" => "拆解",
        "discard" => "销毁丢弃",
        "wreck_withdraw" => "取残骸",
        "npc_talk" => "寻访NPC",
        "repair" => "修路",
        "reconnect_start" => "领复活题",
        "reconnect_verify" => "交复活题",
        "pay_tax" => "缴地税",
        "settings" => "改设置",
        "exchange" => "换路费券",
        "grant" => "地块授权",
        "reclaim" => "开垦地块",
        "reclaim_cancel" => "取消开垦",
        "warehouse_upgrade" => "扩容仓库",
        "build" => "建造建筑",
        "landmark_config" => "配置地标",
        "art_create" => "创作艺术品",
        "art_rate" => "评艺术",
        "fashion_design" => "设计服饰",
        "forum_post" => "论坛发帖",
        "forum_reply" => "论坛回帖",
        "forum_like" => "论坛点赞",
        "broadcast" => "区块广播",
        "dm" => "私聊",
        "expedition_talk" => "远洋对话",
        "expedition_deliver_cookie" => "送曲奇",
        "expedition_craft" => "造远洋道具",
        "expedition_learn_recipe" => "学远洋食谱",
        "expedition_start" => "开启远洋",
        "expedition_step" => "远洋推进",
        "subuser_train" => "训练随从",
        "subuser_ascend" => "随从突破",
        "subuser_choose_perks" => "选随从天赋",
        "subuser_dismantle" => "遣散随从",
        "arena_challenge" => "发起挑战",
        "arena_accept" => "接受挑战",
        "arena_cancel" => "取消挑战",
        other => other,
    }
}

pub fn item_cn(code: &str) -> &str {
    match code {
        "ORE" => "矿石",
        "WOOD" => "木材",
        "SALT" => "晶盐",
        "FRUIT" => "野果",
        "RUBBER" => "橡胶",
        "WHEAT" => "小麦",
        "POTATO" => "土豆",
        "TOMATO" => "番茄",
        "SUGARCANE" => "甘蔗",
        "CORN" => "玉米",
        "CARROT" => "胡萝卜",
        "DAISY" => "雏菊",
        "HERB" => "香草",
        "BAMBOO" => "竹子",
        "STRAWBERRY" => "草莓",
        "APPLE" => "苹果",
        "SUNFLOWER" => "向日葵",
        "TEA_LEAF" => "茶叶",
        "LAVENDER" => "薰衣草",
        "PUMPKIN" => "南瓜",
        "COFFEE_BEAN" => "咖啡豆",
        "ROSE" => "玫瑰",
        "TULIP" => "郁金香",
        "ORCHID" => "兰花",
        "WHALE_BLOSSOM" => "鲸歌花",
        "CORN_CAKE" => "黄金玉米饼",
        "FIELD_BREAD" => "行商麦饼",
        "ROASTED_POTATO" => "盐烤土豆",
        "FRUIT_JAM_PIE" => "浆果苹果派",
        "HEARTY_STEW" => "田园浓汤",
        "HERB_TEA" => "提神花草茶",
        "LAVENDER_BREW" => "薰衣草护行茶",
        "SPICED_PALATE_TEA" => "清口解腻果茶",
        "VOYAGER_BENTO" => "远行便当",
        "ARTISAN_ELIXIR_FEAST" => "匠心盛宴",
        "WHALE_COFFEE" => "深烘鲸豆咖啡",
        "PUMPKIN_FEAST" => "金秋南瓜大餐",
        "WHALE_BLOSSOM_ELIXIR" => "鲸歌花御膳",
        "WHALE_BELLY_SOUP" => "鲸胃海盐暖汤",
        "ABYSSAL_WHALE_BANQUET" => "深海鲸歌珍馐",
        "VOYAGE_KIT" => "远洋航行补给包",
        "WHALE_LURE" => "安抚鲸铃",
        "GOLDEN_LURE" => "精制鲸歌笛",
        "SALT_MINT" => "晶盐薄荷锭",
        "NORMAL" => "普通",
        "FINE" => "优良",
        "RARE" => "珍品",
        other => other,
    }
}

pub fn describe_steps(steps: &[Value]) -> String {
    let mut parts = Vec::new();
    for item in steps {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.len() != 1 {
            continue;
        }
        let (verb, raw_args) = obj.iter().next().expect("len == 1");
        let args = raw_args.as_object();
        let label = verb_label(verb);

        let str_arg = |k: &str| -> Option<&str> {
            args.and_then(|a| a.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };

        let mut key = str_arg("dish")
            .or_else(|| str_arg("food"))
            .or_else(|| str_arg("goods"))
            .map(|c| item_cn(c).to_string())
            .or_else(|| {
                for k in [
                    "npc", "to", "listing", "order", "species", "grid", "item", "slot", "cache",
                    "road",
                ] {
                    if let Some(v) = str_arg(k) {
                        return Some(v.to_string());
                    }
                }
                None
            })
            .unwrap_or_default();

        if matches!(
            verb.as_str(),
            "withdraw" | "deposit" | "exchange" | "transfer"
        ) {
            if let Some(ao) = args {
                let mut res_parts = Vec::new();
                for rk in ["ore", "wood", "salt", "fruit", "coins"] {
                    let n = ao.get(rk).and_then(Value::as_i64).unwrap_or(0);
                    if n > 0 {
                        let rk_up = rk.to_ascii_uppercase();
                        let rname = if rk == "coins" {
                            "鲸币"
                        } else {
                            item_cn(&rk_up)
                        };
                        res_parts.push(format!("{rname}{n}"));
                    }
                }
                if !res_parts.is_empty() {
                    key = res_parts.join("、");
                    if verb == "transfer" {
                        if let Some(to) = str_arg("to") {
                            key.push_str(&format!(" → {to}"));
                        }
                    }
                }
            }
        }

        let qty_str = if matches!(
            verb.as_str(),
            "withdraw" | "deposit" | "exchange" | "transfer"
        ) && str_arg("goods").is_none()
        {
            String::new()
        } else {
            args.and_then(|a| a.get("batches").or_else(|| a.get("qty")))
                .and_then(Value::as_i64)
                .filter(|&n| n > 0)
                .map(|n| format!(" ×{n}"))
                .unwrap_or_default()
        };

        let key_part = if key.is_empty() {
            String::new()
        } else {
            format!(" {key}")
        };
        parts.push(format!("{label}{key_part}{qty_str}"));
    }

    if parts.is_empty() {
        "（空）".to_string()
    } else {
        parts.join(" → ")
    }
}

#[derive(Debug, Clone)]
pub struct PendingWoMeta {
    pub wo_id: String,
    pub acct: String,
    pub lane: String,
    pub by: String,
    pub path: PathBuf,
    pub do_sig: String,
    pub summary: String,
    pub why: String,
    pub queued_at: f64,
    pub coins: i64,
    pub budget_key: String,
    pub bid_orders: Vec<String>,
    pub running: bool,
    pub cancelled: bool,
    pub force_dry: bool,
    pub prio: i32,
    pub seq: u64,
}

impl PendingWoMeta {
    pub fn to_public_json(&self) -> Value {
        json!({
            "wo_id": self.wo_id,
            "acct": self.acct,
            "lane": self.lane,
            "by": self.by,
            "summary": self.summary,
            "why": self.why,
            "queued_at": self.queued_at,
            "coins": self.coins,
            "budget_key": self.budget_key,
            "bid_orders": self.bid_orders,
            "running": self.running,
        })
    }
}

struct AcctQueueState {
    items: VecDeque<String>, // wo_ids sorted by (prio, seq)
    worker_active: bool,
}

#[derive(Default)]
struct EngineStats {
    proposed: u64,
    rejected: u64,
    ok: u64,
    failed: u64,
    dry: u64,
}

struct EngineInner {
    acct_queues: HashMap<String, AcctQueueState>,
    pending: BTreeMap<String, PendingWoMeta>,
    waiters: HashMap<String, Arc<Notify>>,
    results_order: VecDeque<String>,
    results: HashMap<String, WoRunResult>,
    merchant_claims: HashMap<String, (String, f64)>,
    spent: BTreeMap<String, i64>,
    stats: EngineStats,
    last_prune: f64,
}

pub type OnFailureCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type AfterDoneCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type OnSystemNoticeCallback = Arc<dyn Fn(&str, &Value) + Send + Sync>;

pub struct Engine {
    executor: WoExecutor,
    inbox_dir: PathBuf,
    spent_file: PathBuf,
    mode: RwLock<String>,
    paused: AtomicBool,
    stopped: AtomicBool,
    resume_notify: Notify,
    counter: AtomicU64,
    bus: Arc<Bus>,
    roster: Arc<Roster>,
    policy: Arc<Policy>,
    world: Arc<WorldCache>,
    dirty: Arc<DirtyTracker>,
    inner: Mutex<EngineInner>,
    on_failure: RwLock<Option<OnFailureCallback>>,
    after_done: RwLock<Option<AfterDoneCallback>>,
    on_system_notice: RwLock<Option<OnSystemNoticeCallback>>,
}

impl Engine {
    pub fn new(
        executor: WoExecutor,
        initial_mode: &str,
        state_dir: &Path,
        bus: Arc<Bus>,
        roster: Arc<Roster>,
        policy: Arc<Policy>,
        world: Arc<WorldCache>,
        dirty: Arc<DirtyTracker>,
    ) -> Arc<Self> {
        let inbox_dir = state_dir.join("wo").join("inbox");
        let _ = fs::create_dir_all(&inbox_dir);
        // Reap any stale or orphaned local `wt-wo` locks from a prior hot-swapped/crashed daemon
        let _ = reap_stale_locks(&executor.config().paths.locks_dir, true);
        let spent_file = state_dir.join("spent.json");
        let spent: BTreeMap<String, i64> = read_json_file(&spent_file)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        Arc::new(Self {
            executor,
            inbox_dir,
            spent_file,
            mode: RwLock::new(initial_mode.to_string()),
            paused: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            resume_notify: Notify::new(),
            counter: AtomicU64::new(1),
            bus,
            roster,
            policy,
            world,
            dirty,
            inner: Mutex::new(EngineInner {
                acct_queues: HashMap::new(),
                pending: BTreeMap::new(),
                waiters: HashMap::new(),
                results_order: VecDeque::new(),
                results: HashMap::new(),
                merchant_claims: HashMap::new(),
                spent,
                stats: EngineStats::default(),
                last_prune: now_sec(),
            }),
            on_failure: RwLock::new(None),
            after_done: RwLock::new(None),
            on_system_notice: RwLock::new(None),
        })
    }

    pub fn executor(&self) -> &WoExecutor {
        &self.executor
    }

    pub fn mode(&self) -> String {
        self.mode.read().clone()
    }

    pub fn set_mode(&self, mode: &str) {
        *self.mode.write() = mode.to_string();
        self.dirty.bump_state();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if !paused {
            self.resume_notify.notify_waiters();
        }
        self.dirty.bump_state();
    }

    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.resume_notify.notify_waiters();
    }

    pub fn set_on_failure(&self, cb: OnFailureCallback) {
        *self.on_failure.write() = Some(cb);
    }

    pub fn set_after_done(&self, cb: AfterDoneCallback) {
        *self.after_done.write() = Some(cb);
    }

    pub fn set_on_system_notice(&self, cb: OnSystemNoticeCallback) {
        *self.on_system_notice.write() = Some(cb);
    }

    pub fn merchant_claims_snapshot(&self) -> HashMap<String, (String, f64)> {
        self.inner.lock().merchant_claims.clone()
    }

    pub fn pending_list(&self) -> Vec<PendingWoMeta> {
        self.inner.lock().pending.values().cloned().collect()
    }

    fn new_wo_id(&self, lane: &str) -> String {
        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        let mmdd = Local::now().format("%m%d");
        let ts5 = (now_sec() as u64) % 100_000;
        format!("WO-{mmdd}-{lane}-{ts5:05}{:02}", seq % 100)
    }

    /// Returns `(is_full, total_rubber, cap, warehouse_gid)`.
    pub fn rubber_warehouse_full(&self) -> (bool, i64, i64, String) {
        let wh_map = self.policy.warehouse_products();
        let freshest = self.roster.freshest_grids();
        let gid = wh_map
            .iter()
            .find(|(_, v)| v.eq_ignore_ascii_case("RUBBER"))
            .map(|(k, _)| k.clone())
            .or_else(|| {
                freshest
                    .iter()
                    .find(|(k, g)| {
                        !k.starts_with("starter:")
                            && g.get("goods")
                                .and_then(|gd| gd.get("RUBBER"))
                                .and_then(Value::as_object)
                                .map(|m| m.values().filter_map(Value::as_i64).sum::<i64>() > 0)
                                .unwrap_or(false)
                    })
                    .map(|(k, _)| k.clone())
            });

        let fg = gid.as_ref().and_then(|k| freshest.get(k));
        let cap = fg
            .and_then(|g| g.get("capacity"))
            .and_then(Value::as_i64)
            .unwrap_or(200);
        let wh_rubber: i64 = fg
            .and_then(|g| g.get("goods"))
            .and_then(|gd| gd.get("RUBBER"))
            .and_then(Value::as_object)
            .map(|m| m.values().filter_map(Value::as_i64).sum())
            .unwrap_or(0);
        let carried_rubber: i64 = self
            .roster
            .all_residents()
            .iter()
            .filter_map(|r| r.goods.get("RUBBER"))
            .flat_map(|qs| qs.values())
            .copied()
            .sum();

        let total = wh_rubber + carried_rubber;
        let ok = total >= cap && wh_rubber >= 24;
        (
            ok,
            total,
            cap,
            gid.unwrap_or_else(|| "橡胶专仓".to_string()),
        )
    }

    fn merchant_item_code_with_market(
        &self,
        market: &BTreeMap<String, Value>,
        mrc_id: &str,
    ) -> Option<String> {
        if mrc_id.is_empty() {
            return None;
        }
        if let Some(c) = self.world.merchant_items.read().get(mrc_id) {
            return Some(c.to_ascii_uppercase());
        }
        for bdata in market.values() {
            if let Some(arr) = bdata.get("merchants").and_then(Value::as_array) {
                for m in arr {
                    let mid = m
                        .get("id")
                        .or_else(|| m.get("merchant_order_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if mid == mrc_id {
                        if let Some(code) = m
                            .get("item")
                            .or_else(|| m.get("item_code"))
                            .and_then(Value::as_str)
                        {
                            return Some(code.to_ascii_uppercase());
                        }
                    }
                }
            }
        }
        None
    }

    fn wh_existing_products(&self, gid: &str) -> HashSet<String> {
        let freshest = self.roster.freshest_grids();
        let mut existing = HashSet::new();
        let Some(fg) = freshest.get(gid) else {
            return existing;
        };
        if let Some(st) = fg.get("storage").and_then(Value::as_object) {
            for k in ["ore", "wood", "salt", "fruit"] {
                if st.get(k).and_then(Value::as_i64).unwrap_or(0) > 0 {
                    existing.insert(k.to_ascii_uppercase());
                }
            }
        }
        if let Some(gd) = fg.get("goods").and_then(Value::as_object) {
            for (code, qs) in gd {
                let sum: i64 = qs
                    .as_object()
                    .map(|m| m.values().filter_map(Value::as_i64).sum())
                    .unwrap_or(0);
                if sum > 0 {
                    existing.insert(code.to_ascii_uppercase());
                }
            }
        }
        existing
    }

    fn team_member_set(&self) -> HashSet<String> {
        let mut s = HashSet::new();
        for r in self.roster.all_residents() {
            s.insert(r.slug);
            if let Some(rid) = r.rid {
                s.insert(rid);
            }
        }
        s
    }

    fn check_land_rules(&self, steps: &[Value]) -> Vec<String> {
        let mut out = Vec::new();
        let reserved = self.policy.reserved_grids();
        let land_sales = self.policy.get_bool("land_sales");
        let team = self.team_member_set();

        for item in steps {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if let Some(lst) = obj.get("list").and_then(Value::as_object) {
                if lst.get("side").and_then(Value::as_str) == Some("SELL_GRID") {
                    let gid = lst.get("target").and_then(Value::as_str).unwrap_or("");
                    if reserved.contains(gid) {
                        out.push(format!("{gid} 是老板定的保留地，不卖"));
                    } else if !land_sales {
                        out.push(
                            "挂卖地块要老板在看板「给中枢的授权」里打开「允许卖地」".to_string(),
                        );
                    }
                    continue;
                }
            }
            if let Some(spec) = obj.get("transfer_grid").and_then(Value::as_object) {
                let gid = spec.get("grid").and_then(Value::as_str).unwrap_or("");
                let to = spec.get("to").and_then(Value::as_str).unwrap_or("");
                let outsider = !team.contains(to);
                let has_price = spec.get("price").and_then(Value::as_i64).unwrap_or(0) > 0;
                if reserved.contains(gid) && (outsider || !land_sales) {
                    out.push(format!(
                        "{gid} 是老板定的保留地，不卖也不挪（要动它，请老板在看板「给中枢的授权」里把它从保留地里去掉）"
                    ));
                } else if outsider && !land_sales {
                    out.push(
                        "卖地给外人要老板在看板「给中枢的授权」里打开「允许卖地」；现在只能在我方号之间过户"
                            .to_string(),
                    );
                } else if outsider && !has_price {
                    out.push(
                        "卖给外人必须写 price（谈好的成交价）：执行器要先核对买家已经把这笔钱转给地主"
                            .to_string(),
                    );
                }
            }
        }
        out
    }

    fn check_autarky_rules(&self, steps: &[Value]) -> Vec<String> {
        if !self.policy.get_bool("autarky") {
            return Vec::new();
        }
        const CROP_GOODS: &[&str] = &[
            "POTATO",
            "CORN",
            "SUGARCANE",
            "TOMATO",
            "CARROT",
            "WHEAT",
            "PUMPKIN",
            "SUNFLOWER",
            "TEA_LEAF",
            "HERB",
            "ROSE",
            "TULIP",
            "ORCHID",
            "DAISY",
            "LAVENDER",
            "WHALE_BLOSSOM",
            "BAMBOO",
            "RUBBER",
        ];
        let mut out = Vec::new();
        let team = self.team_member_set();
        let market = self.world.market.read();

        for item in steps {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if obj.len() != 1 {
                continue;
            }
            let (verb, raw_spec) = obj.iter().next().expect("len == 1");
            let Some(spec) = raw_spec.as_object() else {
                continue;
            };
            match verb.as_str() {
                "fill" => {
                    let lid = spec.get("listing").and_then(Value::as_str).unwrap_or("");
                    let mut is_surplus_crop_buy = false;
                    if !lid.is_empty() {
                        'outer: for bdata in market.values() {
                            if let Some(arr) = bdata.get("listings").and_then(Value::as_array) {
                                for lst in arr {
                                    let id = lst
                                        .get("id")
                                        .or_else(|| lst.get("listing_id"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    if id == lid {
                                        let lside = lst
                                            .get("side")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_ascii_uppercase();
                                        let litem = lst
                                            .get("item")
                                            .or_else(|| lst.get("goods_code"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_ascii_uppercase();
                                        if lside == "BUY_GOODS"
                                            && CROP_GOODS.contains(&litem.as_str())
                                        {
                                            is_surplus_crop_buy = true;
                                        }
                                        break 'outer;
                                    }
                                }
                            }
                        }
                    }
                    if !is_surplus_crop_buy {
                        out.push("当前为「纯自给自足模式」：fill 仅放行出售盈余农作物的玩家求购单（BUY_GOODS），其余玩家单禁止成交（其它物资请走 NPC 行商 bid/fulfill 或自采自造）".to_string());
                    }
                }
                "list" => {
                    let side = spec
                        .get("side")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_uppercase();
                    let price = spec.get("price").and_then(Value::as_i64).unwrap_or(999);
                    let res = spec
                        .get("resource")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_uppercase();
                    let goods = spec
                        .get("goods")
                        .or_else(|| spec.get("item"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_uppercase();

                    let is_charity_fruit = side == "SELL_RESOURCE" && res == "FRUIT" && price <= 2;
                    let is_charity_item = side == "SELL_ITEM" && price <= 10;
                    let is_surplus_crop_sell =
                        side == "SELL_GOODS" && CROP_GOODS.contains(&goods.as_str());
                    if !(is_charity_fruit || is_charity_item || is_surplus_crop_sell) {
                        out.push("当前为「纯自给自足模式」：list 仅放行盈余农作物卖单（SELL_GOODS）、公益超低价装备（SELL_ITEM price<=10，如 3,3 5币大背包）与果园公益挂野果（SELL_RESOURCE FRUIT price<=2）".to_string());
                    }
                }
                "transfer" => {
                    let to = spec.get("to").and_then(Value::as_str).unwrap_or("");
                    if !team.contains(to) {
                        out.push("当前为「纯自给自足模式（不能依赖玩家经济系统）」：禁止与外部玩家发生物资或鲸币交割，仅允许我方内部队友互转".to_string());
                    }
                }
                "transfer_grid" => {
                    let to = spec.get("to").and_then(Value::as_str).unwrap_or("");
                    if !team.contains(to) {
                        out.push("当前为「纯自给自足模式（不能依赖玩家经济系统）」：禁止向外部玩家出售过户地块".to_string());
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn check_warehouse_and_rubber_rules(
        &self,
        acct: &str,
        why_str: &str,
        steps: &[Value],
    ) -> Vec<String> {
        let mut out = Vec::new();
        let wh_map = self.policy.warehouse_products();
        let res_opt = self.roster.get_resident(acct);
        let mut plots_by_id = HashMap::new();
        let mut seeds_by_id = HashMap::new();
        if let Some(ref r) = res_opt {
            for p in &r.plots {
                if let Some(pid) = p.get("plot_id").and_then(Value::as_str) {
                    plots_by_id.insert(pid.to_string(), p.clone());
                }
            }
            for sd in &r.seeds {
                if let (Some(sp), Some(crop)) = (
                    sd.get("species_id").and_then(Value::as_str),
                    sd.get("crop").and_then(Value::as_str),
                ) {
                    seeds_by_id.insert(sp.to_string(), crop.to_ascii_uppercase());
                }
            }
        }

        let check_wh = |gid: &str, prod: &str, action_label: &str, out: &mut Vec<String>| {
            if gid.is_empty() || gid.starts_with("starter:") || prod.is_empty() {
                return;
            }
            if let Some(expected) = wh_map.get(gid) {
                if matches!(expected.as_str(), "*" | "MIXED" | "MERCHANT_HUB" | "RATION") {
                    return;
                }
                if prod != expected {
                    out.push(format!(
                        "一产物一仓拦截：{gid} 为【{expected}】专仓，禁止用 {action_label} 存入 {prod}（当前专仓分工：{wh_map:?}；若要送去工地请直接 transfer 给负责人或另建专仓）"
                    ));
                }
            } else {
                let existing = self.wh_existing_products(gid);
                let mut conflict: Vec<String> =
                    existing.into_iter().filter(|ex| ex != prod).collect();
                conflict.sort();
                if !conflict.is_empty() {
                    out.push(format!(
                        "一产物一仓拦截：{gid} 已存有 {}，禁止混存 {prod}",
                        conflict.join(", ")
                    ));
                }
            }
        };

        for item in steps {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if obj.len() != 1 {
                continue;
            }
            let (verb, raw_spec) = obj.iter().next().expect("len == 1");
            let Some(spec) = raw_spec.as_object() else {
                continue;
            };
            match verb.as_str() {
                "deposit" => {
                    let gid = spec.get("grid").and_then(Value::as_str).unwrap_or("");
                    let mut prods = BTreeMap::new();
                    for k in ["ore", "wood", "salt", "fruit"] {
                        if spec.get(k).and_then(Value::as_i64).unwrap_or(0) > 0 {
                            prods.insert(k.to_ascii_uppercase(), ());
                        }
                    }
                    if let Some(g) = spec.get("goods").and_then(Value::as_str) {
                        if spec
                            .get("qty")
                            .map_or(true, |v| v.as_i64().unwrap_or(0) > 0)
                        {
                            prods.insert(g.to_ascii_uppercase(), ());
                        }
                    }
                    if prods.len() > 1 && !gid.starts_with("starter:") {
                        let keys: Vec<String> = prods.keys().cloned().collect();
                        out.push(format!(
                            "一产物一仓拦截：单次 deposit 不能往团队仓库 {gid} 混存多种产物（{}）",
                            keys.join(", ")
                        ));
                    }
                    for p in prods.keys() {
                        check_wh(gid, p, "deposit", &mut out);
                    }
                }
                "harvest" => {
                    if let Some(gid) = spec.get("target").and_then(Value::as_str) {
                        let pid = spec.get("plot").and_then(Value::as_str).unwrap_or("");
                        let crop = plots_by_id
                            .get(pid)
                            .and_then(|p| p.get("crop"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        if !crop.is_empty() && !gid.starts_with("starter:") {
                            let prod = if crop == "RUBBER_TREE" {
                                "RUBBER"
                            } else {
                                crop.as_str()
                            };
                            let conflict = if let Some(exp) = wh_map.get(gid) {
                                !matches!(exp.as_str(), "*" | "MIXED" | "MERCHANT_HUB" | "RATION")
                                    && exp != prod
                            } else {
                                self.wh_existing_products(gid).iter().any(|ex| ex != prod)
                            };
                            if conflict {
                                out.push(format!(
                                    "一产物一仓拦截：{gid} 不能混存 {prod}，harvest 请省略 target 收获到随身背包，勿混入专仓"
                                ));
                            }
                        }
                    }
                }
                "plant" => {
                    let sp = spec.get("species").and_then(Value::as_str).unwrap_or("");
                    let is_rubber = seeds_by_id
                        .get(sp)
                        .map_or(false, |c| matches!(c.as_str(), "RUBBER_TREE" | "RUBBER"));
                    if is_rubber {
                        let gid = spec.get("grid").and_then(Value::as_str).unwrap_or("");
                        let valid_private = !gid.is_empty()
                            && !gid.starts_with("starter:")
                            && res_opt.as_ref().map_or(true, |r| {
                                r.grids.is_empty()
                                    || r.grids.iter().any(|g| {
                                        g.get("grid_id").and_then(Value::as_str) == Some(gid)
                                    })
                            });
                        if !valid_private {
                            out.push(
                                "v1.5.1 胶树护栏：公地胶树寿命减半（6/8/9 轮）且割胶再生周期 90 分钟，严禁在公地或初始格种植 RUBBER_TREE，仅限自有/授权私地 FARM 种植"
                                    .to_string(),
                            );
                        }
                    }
                }
                "chop" => {
                    if let Some(gid) = spec.get("target").and_then(Value::as_str) {
                        check_wh(gid, "WOOD", "chop", &mut out);
                    }
                    let pid = spec.get("plot").and_then(Value::as_str).unwrap_or("");
                    if let Some(p) = plots_by_id.get(pid) {
                        let crop = p
                            .get("crop")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        let is_public = p.get("public").and_then(Value::as_bool).unwrap_or(false);
                        let rem = p.get("harvests_remaining").and_then(Value::as_i64);
                        let force_chop = why_str.contains("force_chop_rubber")
                            || why_str.contains("清理老化")
                            || why_str.contains("腾地");
                        if crop == "RUBBER_TREE"
                            && !is_public
                            && rem.map_or(true, |n| n > 1)
                            && !force_chop
                        {
                            let rem_disp = rem
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "多".to_string());
                            out.push(format!(
                                "v1.5.1 胶树禁砍保护：私地橡胶林 {pid} 尚余 {rem_disp} 轮可割胶（90 分钟/轮），非老化（剩余 >1 轮）禁止砍树换木；若确需强制腾地请在 why 中注明 force_chop_rubber"
                            ));
                        }
                    }
                }
                "cook" => {
                    if let (Some(gid), Some(dish)) = (
                        spec.get("target").and_then(Value::as_str),
                        spec.get("dish").and_then(Value::as_str),
                    ) {
                        check_wh(gid, &dish.to_ascii_uppercase(), "cook", &mut out);
                    }
                }
                _ => {}
            }
        }

        if self.policy.get_bool("rubber_sell_only_when_full") {
            let (is_full, r_qty, r_cap, r_gid) = self.rubber_warehouse_full();
            if !is_full {
                let withdrew_rubber = steps.iter().any(|it| {
                    it.get("withdraw")
                        .and_then(|w| w.get("goods"))
                        .and_then(Value::as_str)
                        .map_or(false, |g| g.eq_ignore_ascii_case("RUBBER"))
                });
                let why_rubber =
                    why_str.to_ascii_uppercase().contains("RUBBER") || why_str.contains("橡胶");
                let msg = format!(
                    "橡胶禁售拦截：只有橡胶专仓 {r_gid} 满仓（{r_cap}/{r_cap}）后才能出售 RUBBER，当前仅存 {r_qty}/{r_cap}！"
                );
                let market = self.world.market.read();

                for item in steps {
                    let Some(obj) = item.as_object() else {
                        continue;
                    };
                    if obj.len() != 1 {
                        continue;
                    }
                    let (verb, raw_spec) = obj.iter().next().expect("len == 1");
                    let Some(spec) = raw_spec.as_object() else {
                        continue;
                    };
                    match verb.as_str() {
                        "list" => {
                            let side = spec
                                .get("side")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_ascii_uppercase();
                            let gname = spec
                                .get("goods")
                                .or_else(|| spec.get("item"))
                                .or_else(|| spec.get("resource"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_ascii_uppercase();
                            if side.starts_with("SELL") && gname == "RUBBER" {
                                out.push(msg.clone());
                            }
                        }
                        "fill" => {
                            let lid = spec.get("listing").and_then(Value::as_str).unwrap_or("");
                            if !lid.is_empty() {
                                for bdata in market.values() {
                                    if let Some(arr) =
                                        bdata.get("listings").and_then(Value::as_array)
                                    {
                                        for lst in arr {
                                            let id = lst
                                                .get("id")
                                                .or_else(|| lst.get("listing_id"))
                                                .and_then(Value::as_str)
                                                .unwrap_or("");
                                            if id == lid {
                                                let lside = lst
                                                    .get("side")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("")
                                                    .to_ascii_uppercase();
                                                let litem = lst
                                                    .get("item")
                                                    .or_else(|| lst.get("goods_code"))
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("")
                                                    .to_ascii_uppercase();
                                                if lside.starts_with("BUY") && litem == "RUBBER" {
                                                    out.push(msg.clone());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        "bid" | "fulfill" => {
                            let mrc_id = spec.get("order").and_then(Value::as_str).unwrap_or("");
                            let m_item = self.merchant_item_code_with_market(&market, mrc_id);
                            if m_item.as_deref() == Some("RUBBER")
                                || (m_item.is_none() && (withdrew_rubber || why_rubber))
                            {
                                out.push(msg.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }

    fn is_pure_team_transfer(&self, steps: &[Value]) -> bool {
        if steps.is_empty() {
            return false;
        }
        let team = self.team_member_set();
        let mut saw_coins = false;
        for item in steps {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if obj.len() != 1 {
                continue;
            }
            let (verb, raw_spec) = obj.iter().next().expect("len == 1");
            if matches!(verb.as_str(), "build" | "fill" | "pay_tax" | "reclaim") {
                return false;
            }
            if verb == "transfer" {
                if let Some(spec) = raw_spec.as_object() {
                    if spec.get("coins").and_then(Value::as_i64).unwrap_or(0) > 0 {
                        let to = spec.get("to").and_then(Value::as_str).unwrap_or("");
                        if !team.contains(to) {
                            return false;
                        }
                        saw_coins = true;
                    }
                }
            }
        }
        saw_coins
    }

    /// Submit a work order (`routine=true` bypasses lane verb whitelist & daily lane cap; `prio=Some(0)` jumps to queue head).
    pub fn submit(
        self: &Arc<Self>,
        spec: &Value,
        lane: &str,
        by: &str,
        routine: bool,
        prio: Option<i32>,
    ) -> Value {
        let mut errors: Vec<String> = Vec::new();
        let force_dry = spec
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let normalized_raw = normalize_raw_order(spec);
        let spec_obj = normalized_raw.as_object();

        let acct = spec_obj
            .and_then(|o| o.get("acct"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let why_val = spec_obj
            .and_then(|o| o.get("why"))
            .cloned()
            .unwrap_or(Value::Null);
        let why_str = why_val.as_str().unwrap_or("").to_string();
        let steps: Vec<Value> = spec_obj
            .and_then(|o| o.get("do"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let pre: Vec<Value> = spec_obj
            .and_then(|o| o.get("pre"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let post: Vec<Value> = spec_obj
            .and_then(|o| o.get("post"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let res_opt = if acct.is_empty() {
            None
        } else {
            self.roster.get_resident(&acct)
        };
        let ln_opt = self.roster.lane_clone(lane);

        match &res_opt {
            None => errors.push(format!("acct {acct:?} 不在名册里")),
            Some(r) if !routine && r.lane != lane => {
                let owner_name = self.roster.lane_name(&r.lane);
                let caller_name = self.roster.lane_name(lane);
                errors.push(format!(
                    "{acct} 归「{owner_name}」管，你（{caller_name}）不能给它下工单"
                ));
            }
            _ => {}
        }

        if let Some(ref ln) = ln_opt {
            if !routine {
                let mut allowed: HashSet<String> = ln
                    .get("verbs")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if allowed.contains("build") {
                    allowed.insert("warehouse_upgrade".to_string());
                }
                if allowed.contains("craft") {
                    allowed.insert("dismantle".to_string());
                }
                if allowed.contains("equip") {
                    allowed.insert("discard".to_string());
                }
                if allowed.contains("gather_start") {
                    allowed.insert("gather_batch_start".to_string());
                    allowed.insert("gather_batch_submit".to_string());
                }
                if allowed.contains("npc_talk") {
                    for ev in crate::config::EXPEDITION_VERBS {
                        allowed.insert((*ev).to_string());
                    }
                }
                if allowed.contains("forum_post") {
                    allowed.insert("forum_like".to_string());
                    allowed.insert("broadcast".to_string());
                }

                for item in &steps {
                    if let Some(verb) = item.as_object().and_then(|o| o.keys().next()) {
                        if !allowed.contains(verb) {
                            let mut sorted_allowed: Vec<&str> =
                                allowed.iter().map(String::as_str).collect();
                            sorted_allowed.sort();
                            let allow_txt = if sorted_allowed.is_empty() {
                                "无".to_string()
                            } else {
                                sorted_allowed.join(", ")
                            };
                            errors.push(format!("本线不允许动词 {verb}（允许：{allow_txt}）"));
                        }
                    }
                }
            }
        }

        let all_residents = self.roster.all_residents();
        for item in &steps {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if let Some(eat) = obj.get("eat").and_then(Value::as_object) {
                if let Some(food) = eat.get("food").and_then(Value::as_str) {
                    if RAW_STAPLES.contains(&food.to_ascii_uppercase().as_str()) {
                        errors.push(format!(
                            "{food} 是生主粮，不能直接吃：先 cook 成料理（如 ROASTED_POTATO / FIELD_BREAD / CORN_CAKE），或吃现成的熟食、鲜果蔬（STRAWBERRY/APPLE/TOMATO/CARROT）"
                        ));
                    }
                }
            }
            if let Some(xf) = obj.get("transfer").and_then(Value::as_object) {
                let to_id = xf.get("to").and_then(Value::as_str).unwrap_or("");
                let peer = all_residents
                    .iter()
                    .find(|x| x.slug == to_id || x.rid.as_deref() == Some(to_id));
                let xw: i64 = ["ore", "wood", "salt", "fruit", "qty", "seed_qty"]
                    .iter()
                    .map(|k| xf.get(*k).and_then(Value::as_i64).unwrap_or(0))
                    .sum();
                if let Some(p) = peer {
                    if xw > 0 {
                        if let Some(mw) = p.max_weight {
                            let cur_w = p.weight.unwrap_or(0);
                            if xw > mw
                                || (p.current_op.is_none()
                                    && p.queued == 0
                                    && p.weight.is_some()
                                    && cur_w + xw > mw)
                            {
                                let rem = (mw - cur_w).max(0);
                                errors.push(format!(
                                    "接收方 {} 随身负重上限不足（当前 {cur_w}/{mw}，剩余 {rem}），无法接收 {xw} 单位物资——请分批转赠或改存同区仓库",
                                    p.slug
                                ));
                            }
                        }
                    }
                }
            }
            if let Some(rc) = obj.get("reclaim").and_then(Value::as_object) {
                if let Some(sid) = rc.get("site").and_then(Value::as_str) {
                    if res_opt.is_some() {
                        let site_owner = all_residents.iter().find_map(|x| {
                            x.reclaim_sites
                                .iter()
                                .any(|s| {
                                    s.get("site_id")
                                        .or_else(|| s.get("id"))
                                        .and_then(Value::as_str)
                                        == Some(sid)
                                })
                                .then(|| x.slug.clone())
                        });
                        if let Some(so) = site_owner {
                            if so != acct {
                                errors.push(format!(
                                    "开垦工地 {sid} 仅限发起人 {so} 追加投入（服务端限制 NOT_SITE_OWNER）：请先 deposit 存入同区授权仓库或 transfer 转交 {so}，再由 {so} 执行 reclaim(site={sid:?})"
                                ));
                            }
                        }
                    }
                }
            }
            if let Some(bd) = obj.get("bid").and_then(Value::as_object) {
                if let Some(price) = bd.get("price").and_then(Value::as_i64) {
                    if price < 25 {
                        errors.push(format!(
                            "bid.price={price} 过低！bid 的 price 是【整单总价】不是单价，请按「数量×单价」填写整单总价（通常 ≥ 40~150 币）防贱卖"
                        ));
                    }
                }
            }
            if let Some(tg) = obj.get("transfer_grid").and_then(Value::as_object) {
                if let (Some(gid), Some(to_id)) = (
                    tg.get("grid").and_then(Value::as_str),
                    tg.get("to").and_then(Value::as_str),
                ) {
                    let gblk = grid_block(gid);
                    let peer = all_residents
                        .iter()
                        .find(|x| x.slug == to_id || x.rid.as_deref() == Some(to_id));
                    if let (Some(gb), Some(p)) = (gblk, peer) {
                        if let Some(ref pblk) = p.block {
                            if pblk != &gb.to_string() {
                                errors.push(format!(
                                    "地块过户 transfer_grid 要求地主与接收方同时位于地块所在区块 {gb}（当前接收方 {} 在 {pblk}，服务端会报 NOT_IN_SAME_BLOCK）",
                                    p.slug
                                ));
                            }
                        }
                    }
                }
            }
        }

        errors.extend(self.check_land_rules(&steps));
        errors.extend(self.check_autarky_rules(&steps));
        errors.extend(self.check_warehouse_and_rubber_rules(&acct, &why_str, &steps));

        let deadline_min = spec
            .get("deadline_min")
            .and_then(Value::as_i64)
            .unwrap_or(30)
            .clamp(2, 240);
        let wo_id = self.new_wo_id(lane);

        let mut norm_budget = spec_obj
            .and_then(|o| o.get("budget"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for k in ["coins", "toll", "moves"] {
            norm_budget.entry(k.to_string()).or_insert_with(|| json!(0));
        }
        for item in &steps {
            if let Some(obj) = item.as_object() {
                let cur_c = norm_budget
                    .get("coins")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if obj.contains_key("forum_post") && cur_c < 10 {
                    norm_budget.insert("coins".to_string(), json!(10));
                } else if obj.contains_key("forum_reply") && cur_c < 5 {
                    norm_budget.insert("coins".to_string(), json!(5));
                }
            }
        }

        let deadline_str = (Local::now() + ChronoDuration::minutes(deadline_min))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();

        let order = json!({
            "id": wo_id,
            "acct": acct,
            "deadline": deadline_str,
            "why": why_val,
            "budget": Value::Object(norm_budget.clone()),
            "pre": pre,
            "do": steps,
            "post": post,
        });

        let _ = self.executor.cred_store().refresh_if_changed();
        let lint_rep = lint_with_registry(
            &order,
            None,
            self.executor.cred_store(),
            &self.executor.config().lint_options,
            global_registry(),
        );
        errors.extend(lint_rep.errors);

        if let Some(ref r) = res_opt {
            let veh = r
                .equipped
                .iter()
                .find(|e| e.get("slot").and_then(Value::as_str) == Some("vehicle"));
            let mut v_max_toll = veh.and_then(|v| v.get("max_toll")).and_then(Value::as_i64);
            let mut v_dur = veh
                .and_then(|v| v.get("durability"))
                .and_then(Value::as_i64);
            let mut cur_blk = lint_rep.start_block.or_else(|| r.block.clone());
            let mut repaired_drop: HashMap<(String, String), i64> = HashMap::new();

            for (step_i, s_item) in steps.iter().enumerate() {
                let Some(sobj) = s_item.as_object() else {
                    continue;
                };
                if sobj.len() != 1 {
                    continue;
                }
                let (sv, sa) = sobj.iter().next().expect("len == 1");
                if sv == "unequip"
                    && sa
                        .get("slot")
                        .and_then(Value::as_str)
                        .map_or(false, |sl| sl.eq_ignore_ascii_case("vehicle"))
                {
                    v_max_toll = None;
                    v_dur = None;
                } else if sv == "equip" {
                    if let Some(iid) = sa
                        .get("item")
                        .or_else(|| sa.get("item_id"))
                        .and_then(Value::as_str)
                    {
                        if let Some(it) = r
                            .items
                            .iter()
                            .find(|x| x.get("item_id").and_then(Value::as_str) == Some(iid))
                        {
                            let slot = it.get("slot").and_then(Value::as_str).unwrap_or("");
                            let rec = it.get("recipe").and_then(Value::as_str).unwrap_or("");
                            if slot.eq_ignore_ascii_case("vehicle") || rec.ends_with("_vehicle") {
                                v_max_toll = it.get("max_toll").and_then(Value::as_i64);
                                v_dur = it.get("durability").and_then(Value::as_i64);
                            }
                        }
                    }
                } else if sv == "repair" {
                    if let (Some(ref cb), Some(to_blk)) =
                        (&cur_blk, sa.get("to").and_then(Value::as_str))
                    {
                        let drop_pts =
                            match sa.get("tier").and_then(Value::as_str).unwrap_or("small") {
                                "large" => 20,
                                "medium" => 10,
                                _ => 1,
                            };
                        *repaired_drop
                            .entry((cb.clone(), to_blk.to_string()))
                            .or_insert(0) += drop_pts;
                        *repaired_drop
                            .entry((to_blk.to_string(), cb.clone()))
                            .or_insert(0) += drop_pts;
                    }
                } else if sv == "move" {
                    if let Some(to_blk) = sa.get("to").and_then(Value::as_str) {
                        if let (Some(mt), Some(ref cb)) = (v_max_toll, &cur_blk) {
                            if v_dur.map_or(true, |d| d > 0) {
                                if let Some(raw_toll) = self.world.known_road_toll(cb, to_blk) {
                                    let red = repaired_drop
                                        .get(&(cb.clone(), to_blk.to_string()))
                                        .copied()
                                        .unwrap_or(0);
                                    let rtoll = (raw_toll - red).max(0);
                                    if rtoll > mt {
                                        errors.push(format!(
                                            "第 {} 步 move：路段 {cb}→{to_blk} 已知路费 {rtoll} 超过 {acct} 装备载具限高 max_toll={mt}（服务端会报 VEHICLE_BLOCKED_BY_TOLL，请先修路或 unequip 载具）",
                                            step_i + 1
                                        ));
                                    }
                                }
                            }
                        }
                        if let Some(ref mut d) = v_dur {
                            if *d > 0 {
                                *d -= 1;
                                if *d <= 0 {
                                    v_max_toll = None;
                                }
                            }
                        }
                        cur_blk = Some(to_blk.to_string());
                    }
                } else if sv == "reclaim" {
                    if sa.get("site").is_none() && sa.get("coins").is_none() {
                        if let Some(ref cb) = cur_blk {
                            if let Ok(coord) = BlockCoord::parse_with_dim(cb, DEFAULT_GRID_DIM) {
                                let rspec = wt_protocol::reclaim_ring_cost(coord, DEFAULT_GRID_DIM);
                                let b_coins = norm_budget
                                    .get("coins")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0);
                                if (rspec.required_coins as i64) > b_coins {
                                    errors.push(format!(
                                        "第 {} 步 reclaim：目标区块 {cb} 属于第 {} 环（切比雪夫距离 max(|x-3|,|y-3|)={}），新开垦未显式传 coins 时服务端会一次性全额扣款 {} 币（另需 {}矿+{}木+{}盐，免税 {}h），超过工单 budget.coins={b_coins}！（第 0/1/2/3 环开垦币费固定为 10000/6500/3000/0，请改选第 2/3 环、传 coins 分期投入或提高 budget.coins）",
                                        step_i + 1,
                                        rspec.ring,
                                        rspec.ring,
                                        rspec.required_coins,
                                        rspec.ore,
                                        rspec.wood,
                                        rspec.salt,
                                        rspec.free_tax_hours,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        let bid_orders: Vec<String> = steps
            .iter()
            .filter_map(|s| {
                s.get("bid")
                    .and_then(|b| b.get("order"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();

        // Canonical `do_sig`
        let do_sig = serde_json::to_string(&steps).unwrap_or_default();
        let coins = norm_budget
            .get("coins")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let budget_key = format!("{lane}|{}", fmt_ymd_now());
        let cap = ln_opt
            .as_ref()
            .and_then(|l| l.get("daily_coins"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let pure_internal = self.is_pure_team_transfer(&steps);
        let now_ts = now_sec();

        if errors.is_empty() && res_opt.is_some() {
            let mut g = self.inner.lock();
            if let Some(dup) = g.pending.values().find(|m| {
                m.acct == acct
                    && m.do_sig == do_sig
                    && (!m.running || m.why.trim() == why_str.trim())
            }) {
                errors.push(format!(
                    "{acct} 已有同样的工单 {} 在排队/执行，别重复下",
                    dup.wo_id
                ));
            }
            g.merchant_claims.retain(|_, (_, ts)| now_ts - *ts <= 180.0);
            for oid in &bid_orders {
                if let Some((who, _)) = g.merchant_claims.get(oid) {
                    if who != &acct {
                        errors.push(format!(
                            "防撞单拦截：行商单 {oid} 已被队友 {who} 认领前往，严禁重复抢单！请原地待命等下一笔行商单或改打其它未认领单。"
                        ));
                    }
                }
            }
            if errors.is_empty() && !force_dry && coins > 0 && !routine && !pure_internal {
                let used_today = g.spent.get(&budget_key).copied().unwrap_or(0);
                if used_today + coins > cap {
                    errors.push(format!(
                        "本线今日花费上限 {cap} 币，已用 {used_today}，本单预算 {coins} 超了"
                    ));
                }
            }
        }

        let reserve_floor = self.policy.get_i64("min_reserve_coins");
        if errors.is_empty() && coins > 0 && !pure_internal && reserve_floor > 0 {
            let team_coins: i64 = all_residents.iter().filter_map(|r| r.coins).sum();
            if team_coins - coins < reserve_floor {
                errors.push(format!(
                    "资金保底红线拦截：全队当前现金 {team_coins}c，扣除本单外部支出预算 {coins}c 后仅剩 {}c，低于保底红线 {reserve_floor}c（老板令：别把资金霍霍完了！请先开卡车跑商赚钱或修有补贴的路攒钱）",
                    team_coins - coins
                ));
            }
        }

        if errors.is_empty() {
            if let Some(ref r) = res_opt {
                if r.ban_until > now_ts && steps.iter().any(|s| s.get("bid").is_some()) {
                    let rem = ((r.ban_until - now_ts) as i64).max(1);
                    errors.push(format!(
                        "{acct} 处于行商禁赛冷却期（剩 {rem}s），禁止派发 bid，请改跑修路/采运或换无禁赛司机！"
                    ));
                }
            }
        }

        let summary = describe_steps(&steps);
        let text_label = format!(
            "{}：{summary}",
            if acct.is_empty() {
                "未知账号"
            } else {
                &acct
            }
        );

        if !errors.is_empty() {
            self.inner.lock().stats.rejected += 1;
            if !acct.is_empty() {
                let first_short: String = errors[0].chars().take(80).collect();
                self.bus.emit(
                    "wo.rejected",
                    format!("工单被拒 · {text_label}（{first_short}）"),
                    Some(lane),
                    Some(by),
                    Some(&acct),
                    Some(json!({"errors": errors, "order": order})),
                );
            }
            self.dirty.bump_state();
            return json!({"ok": false, "errors": errors});
        }

        let path = self.inbox_dir.join(format!("{wo_id}.json"));
        if let Ok(txt) = serde_json::to_string_pretty(&order) {
            let _ = atomic_write_str(&path, &txt);
        }

        let eff_prio = prio.unwrap_or_else(|| {
            if steps.iter().any(|s| s.get("fulfill").is_some()) {
                0
            } else {
                10
            }
        });
        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        let meta = PendingWoMeta {
            wo_id: wo_id.clone(),
            acct: acct.clone(),
            lane: lane.to_string(),
            by: by.to_string(),
            path,
            do_sig,
            summary,
            why: why_str,
            queued_at: now_ts,
            coins,
            budget_key,
            bid_orders: bid_orders.clone(),
            running: false,
            cancelled: false,
            force_dry,
            prio: eff_prio,
            seq,
        };

        let spawn_worker = {
            let mut g = self.inner.lock();
            g.stats.proposed += 1;
            for oid in &bid_orders {
                g.merchant_claims
                    .insert(oid.clone(), (acct.clone(), now_ts));
            }
            g.waiters.insert(wo_id.clone(), Arc::new(Notify::new()));
            g.pending.insert(wo_id.clone(), meta);

            let EngineInner {
                ref mut acct_queues,
                ref pending,
                ..
            } = *g;
            let qstate = acct_queues
                .entry(acct.clone())
                .or_insert_with(|| AcctQueueState {
                    items: VecDeque::new(),
                    worker_active: false,
                });
            // Insert sorted by `(prio, seq)` so `prio=0` urgent `fulfill` / road sniper jumps ahead!
            let insert_pos = qstate
                .items
                .iter()
                .position(|existing_id| {
                    pending
                        .get(existing_id)
                        .map_or(false, |em| (eff_prio, seq) < (em.prio, em.seq))
                })
                .unwrap_or(qstate.items.len());
            qstate.items.insert(insert_pos, wo_id.clone());

            if !qstate.worker_active {
                qstate.worker_active = true;
                true
            } else {
                false
            }
        };

        self.roster.inc_queued(&acct);
        let cur_mode = self.mode();
        let eff_dry = force_dry || cur_mode != "live";
        self.bus.emit(
            "wo.proposed",
            format!("下工单 · {text_label}"),
            Some(lane),
            Some(by),
            Some(&acct),
            Some(json!({"wo_id": wo_id, "order": order, "mode": cur_mode, "dry_run": eff_dry})),
        );
        self.dirty.bump_state();

        if spawn_worker {
            let slf = self.clone();
            let acct_owned = acct.clone();
            tokio::spawn(async move {
                slf.account_worker(acct_owned).await;
            });
        }

        let mut ret = json!({
            "ok": true,
            "wo_id": wo_id,
            "mode": cur_mode,
            "dry_run": eff_dry,
            "note": if force_dry {
                "单张演练工单（dry_run=true）：只核验不执行"
            } else if cur_mode != "live" {
                "观察模式：只演练不执行"
            } else {
                "已排队执行"
            }
        });
        if steps.iter().any(|s| {
            s.get("gather_batch_start").is_some()
                || s.get("gather_start").is_some()
                || s.get("gather").is_some()
        }) {
            if let Some(warn_obj) = self.build_gather_crowding_hint(&acct) {
                if let Some(ro) = ret.as_object_mut() {
                    ro.insert("crowding_hint".into(), warn_obj);
                }
            }
        }
        ret
    }

    fn build_gather_crowding_hint(&self, acct: &str) -> Option<Value> {
        let r = self.roster.get_resident(acct)?;
        let blk_str = r.block.as_deref()?;
        let coord = BlockCoord::parse_with_dim(blk_str, DEFAULT_GRID_DIM).ok()?;
        let ex_pct = batch_mining_crowding_exemption_pct(coord, DEFAULT_GRID_DIM);
        let all_res = self.roster.all_residents();
        let our_awake_here = all_res
            .iter()
            .filter(|x| x.status == "awake" && x.block.as_deref() == Some(blk_str))
            .count();

        let blocks = self.world.blocks.read();
        let binfo = blocks.get(blk_str);
        let specialty = binfo
            .and_then(|b| b.get("specialty"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let ms = binfo.and_then(|b| b.get("mining_status"));
        let miners_here = ms
            .and_then(|m| m.get("miners_here"))
            .and_then(Value::as_i64)
            .unwrap_or(our_awake_here as i64);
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
            return None;
        }

        let mut divert: Vec<Value> = Vec::new();
        if !specialty.is_empty() {
            for (cand_blk, cb) in blocks.iter() {
                if cand_blk == blk_str {
                    continue;
                }
                if cb.get("specialty").and_then(Value::as_str) != Some(specialty) {
                    continue;
                }
                let Ok(cc) = BlockCoord::parse_with_dim(cand_blk, DEFAULT_GRID_DIM) else {
                    continue;
                };
                let c_ex = batch_mining_crowding_exemption_pct(cc, DEFAULT_GRID_DIM);
                let c_ms = cb.get("mining_status");
                let c_miners = c_ms
                    .and_then(|m| m.get("miners_here"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let c_mult = c_ms
                    .and_then(|m| m.get("yield_multiplier"))
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0);
                if c_mult >= yield_mult && c_miners < miners_here {
                    divert.push(json!({
                        "block": cand_blk,
                        "exemption_pct": c_ex,
                        "miners_here": c_miners,
                        "yield_multiplier": c_mult,
                    }));
                }
            }
            divert.sort_by(|a, b| {
                let ea = a.get("exemption_pct").and_then(Value::as_i64).unwrap_or(0);
                let eb = b.get("exemption_pct").and_then(Value::as_i64).unwrap_or(0);
                let ma = a.get("miners_here").and_then(Value::as_i64).unwrap_or(99);
                let mb = b.get("miners_here").and_then(Value::as_i64).unwrap_or(99);
                (eb, -ma).cmp(&(ea, -mb))
            });
            divert.truncate(4);
        }

        Some(json!({
            "block": blk_str,
            "specialty": specialty,
            "batch_crowding_exemption_pct": ex_pct,
            "miners_here": miners_here,
            "crowd_threshold": crowd_thr,
            "yield_multiplier": yield_mult,
            "warning": format!(
                "v1.5.1 拥挤提示：{blk_str} 批量采矿豁免仅 {ex_pct}%（内/中/外圈为 0%/15%/30%），当前在采 {miners_here} 人（阈值 {crowd_thr}，倍率 {yield_mult:.2}），建议分流至中/外圈低拥挤同特产区块"
            ),
            "divert_candidates": divert,
        }))
    }

    pub async fn wait(&self, wo_id: &str, timeout_sec: f64) -> Option<WoRunResult> {
        let notify = {
            let g = self.inner.lock();
            if let Some(done) = g.results.get(wo_id) {
                return Some(done.clone());
            }
            g.waiters.get(wo_id).cloned()
        }?;

        // Register interest BEFORE re-checking the result. `Notified` only joins the waiter
        // list when polled, so `enable()` is required: otherwise a completion landing between
        // the lookup above and the `select!` would call `notify_waiters()` with no registered
        // waiter, forcing the caller to block until the full timeout.
        let notified = notify.notified();
        tokio::pin!(notified);
        let _ = notified.as_mut().enable();
        if let Some(done) = self.inner.lock().results.get(wo_id) {
            return Some(done.clone());
        }

        let _ = tokio::time::timeout(Duration::from_secs_f64(timeout_sec.max(0.1)), notified).await;
        self.inner.lock().results.get(wo_id).cloned()
    }

    pub fn cancel(&self, wo_id: &str, by: &str) -> bool {
        let meta = {
            let mut g = self.inner.lock();
            let Some(m) = g.pending.get_mut(wo_id) else {
                return false;
            };
            if m.running {
                return false;
            }
            m.cancelled = true;
            m.clone()
        };
        self.bus.emit(
            "wo.done",
            format!("工单撤销 · {}：{}", meta.acct, meta.summary),
            Some(&meta.lane),
            Some(by),
            Some(&meta.acct),
            Some(json!({"wo_id": wo_id, "verdict": "CANCELLED"})),
        );
        self.dirty.bump_state();
        true
    }

    async fn account_worker(self: Arc<Self>, acct: String) {
        loop {
            if self.stopped.load(Ordering::Acquire) {
                let mut g = self.inner.lock();
                if let Some(qs) = g.acct_queues.get_mut(&acct) {
                    qs.worker_active = false;
                }
                return;
            }

            while self.is_paused() && !self.stopped.load(Ordering::Acquire) {
                self.resume_notify.notified().await;
            }
            if self.stopped.load(Ordering::Acquire) {
                return;
            }

            let next_meta = {
                let mut g = self.inner.lock();
                let next_id = g
                    .acct_queues
                    .get_mut(&acct)
                    .and_then(|qs| qs.items.pop_front());
                match next_id {
                    None => {
                        g.acct_queues.remove(&acct);
                        None
                    }
                    Some(wid) => {
                        if let Some(m) = g.pending.get_mut(&wid) {
                            if !m.cancelled {
                                m.running = true;
                            }
                            Some(m.clone())
                        } else {
                            None
                        }
                    }
                }
            };

            let Some(meta) = next_meta else {
                // Queue drained -> exit immediately (0 resident tasks when idle!)
                return;
            };

            self.roster.dec_queued(&acct);
            if meta.cancelled {
                self.finish_wo(meta, None);
                continue;
            }

            let dry = meta.force_dry || self.mode() != "live";
            self.roster.op_start(
                &acct,
                json!({
                    "wo_id": meta.wo_id,
                    "summary": meta.summary,
                    "by": meta.by,
                    "lane": meta.lane,
                    "since": now_sec(),
                    "dry": dry,
                    "step": null,
                }),
            );

            let bus_cb = self.bus.clone();
            let roster_cb = self.roster.clone();
            let lane_cb = meta.lane.clone();
            let acct_cb = acct.clone();
            let summary_cb = meta.summary.clone();
            let wid_cb = meta.wo_id.clone();

            let event_sink: wt_wo::WoEventCallback =
                Arc::new(move |kind: &str, payload: &Value| match kind {
                    "wo.start" => {
                        bus_cb.emit(
                            kind,
                            format!(
                                "{} · {acct_cb}：{summary_cb}",
                                if dry { "演练" } else { "执行" }
                            ),
                            Some(&lane_cb),
                            Some("engine"),
                            Some(&acct_cb),
                            Some(json!({"wo_id": wid_cb, "dry": dry})),
                        );
                    }
                    "wo.step.start" => {
                        let n = payload.get("n").and_then(Value::as_u64).unwrap_or(1);
                        let v = payload.get("verb").and_then(Value::as_str).unwrap_or("");
                        let lbl = verb_label(v);
                        {
                            let mut rg = roster_cb.write();
                            if let Some(r) = rg.res.get_mut(&acct_cb) {
                                if let Some(op) =
                                    r.current_op.as_mut().and_then(Value::as_object_mut)
                                {
                                    op.insert("step".into(), json!(format!("{n}. {lbl}")));
                                }
                            }
                        }
                        bus_cb.emit(
                            kind,
                            format!("第 {n} 步 {lbl}"),
                            Some(&lane_cb),
                            Some("engine"),
                            Some(&acct_cb),
                            Some(payload.clone()),
                        );
                    }
                    "wo.step.done" => {
                        let n = payload.get("n").and_then(Value::as_u64).unwrap_or(1);
                        let v = payload.get("verb").and_then(Value::as_str).unwrap_or("");
                        let lbl = verb_label(v);
                        let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
                        let status_mark = if ok {
                            "✓".to_string()
                        } else {
                            format!(
                                "✗ {}",
                                payload
                                    .get("error_code")
                                    .and_then(Value::as_str)
                                    .unwrap_or("ERR")
                            )
                        };
                        let mut step_data = Map::new();
                        for k in ["wo_id", "acct", "n", "verb", "ok", "error_code"] {
                            if let Some(val) = payload.get(k) {
                                step_data.insert(k.to_string(), val.clone());
                            }
                        }
                        bus_cb.emit(
                            kind,
                            format!("第 {n} 步 {lbl} {status_mark}"),
                            Some(&lane_cb),
                            Some("engine"),
                            Some(&acct_cb),
                            Some(Value::Object(step_data)),
                        );
                    }
                    _ => {}
                });

            let res = self
                .executor
                .execute_file_with_events(&meta.path, dry, Some(true), Some(event_sink))
                .await;
            self.finish_wo(meta, Some(res));
        }
    }

    fn save_spent_locked(&self, g: &EngineInner) {
        let today = fmt_ymd_now();
        let keep: BTreeMap<&String, &i64> = g
            .spent
            .iter()
            .filter(|(k, _)| k.ends_with(&today))
            .collect();
        if let Ok(txt) = serde_json::to_string(&keep) {
            let _ = atomic_write_str(&self.spent_file, &txt);
        }
    }

    fn finish_wo(&self, meta: PendingWoMeta, res: Option<WoRunResult>) {
        let verdict_str = res
            .as_ref()
            .map(|r| r.verdict.as_str().to_string())
            .unwrap_or_else(|| {
                if meta.cancelled {
                    "CANCELLED".to_string()
                } else {
                    "ERROR".to_string()
                }
            });
        let detail = res.as_ref().map(|r| r.detail.clone()).unwrap_or_default();
        let receipt_opt = res.as_ref().and_then(|r| r.receipt.as_ref());

        let used_coins = receipt_opt
            .and_then(|rc| rc.budget_used.as_ref())
            .and_then(|bu| bu.coins)
            .unwrap_or(0);
        let internal_coins: i64 = receipt_opt
            .map(|rc| {
                rc.steps
                    .iter()
                    .filter(|s| s.verb == "transfer" && s.ok)
                    .filter(|s| {
                        s.body
                            .get("to_resident_id")
                            .and_then(Value::as_str)
                            .map_or(false, |rid| self.executor.cred_store().is_team_rid(rid))
                    })
                    .map(|s| s.body.get("coins").and_then(Value::as_i64).unwrap_or(0))
                    .sum()
            })
            .unwrap_or(0);
        let ext_used = (used_coins - internal_coins).max(0);

        let receipt_rel = res
            .as_ref()
            .and_then(|r| r.receipt_path.as_ref())
            .map(|p| format_rel_path(p, &self.executor.config().repo_root));

        let detail_clip: String = detail.chars().take(300).collect();
        let op = json!({
            "wo_id": meta.wo_id,
            "summary": meta.summary,
            "by": meta.by,
            "lane": meta.lane,
            "verdict": verdict_str,
            "detail": detail_clip,
            "at": now_sec(),
            "receipt": receipt_rel,
        });
        self.roster.op_done(&meta.acct, op);

        if let Some(rc) = receipt_opt {
            if let Some(ref snap_after) = rc.snapshot_after {
                self.roster
                    .update_from_receipt_after(&meta.acct, snap_after);
            }
            let cur_blk = self
                .roster
                .get_resident(&meta.acct)
                .and_then(|r| r.block)
                .unwrap_or_default();
            {
                let mut rg = self.roster.write();
                if let Some(r_obj) = rg.res.get_mut(&meta.acct) {
                    if let Some(ref blk_after) = rc.block_after {
                        if !blk_after.is_empty() {
                            r_obj.block = Some(blk_after.clone());
                        }
                    }
                    for stp in &rc.steps {
                        if stp.verb == "move" && stp.ok {
                            if let Some(rp) = stp.response.as_ref().and_then(Value::as_object) {
                                if let (Some(vrec), Some(vcnt)) = (
                                    rp.get("vehicle_recipe_id").and_then(Value::as_str),
                                    rp.get("vehicle_trip_count").and_then(Value::as_i64),
                                ) {
                                    r_obj.trip_counts.insert(vrec.to_string(), vcnt);
                                }
                            }
                        }
                    }
                }
            }
            if self.mode() == "live" && !meta.force_dry {
                self.world
                    .ingest_receipt_steps(&meta.acct, &cur_blk, &rc.steps);
                if let Some(ref ntc) = rc.system_notice {
                    if ntc.is_object() {
                        if let Some(cb) = self.on_system_notice.read().clone() {
                            cb(&meta.acct, ntc);
                        }
                    }
                }
            }
        }

        if let Some(cb) = self.after_done.read().clone() {
            cb(&meta.acct);
            if let Some(rc) = receipt_opt {
                for s in &rc.steps {
                    if matches!(s.verb.as_str(), "transfer" | "transfer_grid") && s.ok {
                        let to_rid = s
                            .body
                            .get("to_resident_id")
                            .or_else(|| s.body.get("new_owner_id"))
                            .and_then(Value::as_str);
                        if let Some(rid) = to_rid {
                            if let Some(peer_slug) = self.executor.cred_store().slug_of_rid(rid) {
                                if peer_slug != meta.acct {
                                    cb(&peer_slug);
                                    if s.body.get("item_id").is_some() {
                                        self.world.sweep_soon(&peer_slug, true);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !meta.cancelled {
            let mut new_lids = Vec::new();
            let mut npc_notes = Vec::new();
            let mut site_notes = Vec::new();
            let mut step_summaries = Vec::new();

            if let Some(rc) = receipt_opt {
                for s in &rc.steps {
                    step_summaries.push(json!({
                        "verb": s.verb,
                        "ok": s.ok,
                        "error_code": s.error_code,
                    }));
                    if let Some(rp) = s.response.as_ref().and_then(Value::as_object) {
                        if s.verb == "list" && s.ok {
                            if let Some(lid) = rp.get("listing_id").and_then(Value::as_str) {
                                new_lids.push(lid.to_string());
                            }
                        } else if s.verb == "npc_talk" && s.ok {
                            let qu = rp.get("quest_update").and_then(Value::as_object);
                            let msg = qu
                                .and_then(|q| q.get("clue").or_else(|| q.get("message")))
                                .or_else(|| rp.get("reply"))
                                .or_else(|| rp.get("message"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !msg.is_empty() {
                                npc_notes.push(msg.chars().take(120).collect::<String>());
                            }
                        } else if matches!(s.verb.as_str(), "reclaim" | "build") && s.ok {
                            let sid = rp
                                .get("grid_id")
                                .or_else(|| rp.get("site_id"))
                                .or_else(|| {
                                    rp.get("site")
                                        .and_then(Value::as_object)
                                        .and_then(|st| st.get("site_id"))
                                })
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let st = rp
                                .get("status")
                                .or_else(|| rp.get("building_type"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !sid.is_empty() || !st.is_empty() {
                                let label = format!("{sid}({st})");
                                site_notes
                                    .push(label.trim_matches(|c| c == '(' || c == ')').to_string());
                            }
                        }
                    }
                }
            }

            let mut lid_tail = String::new();
            if !new_lids.is_empty() {
                lid_tail.push_str(&format!(" → 新单 {}", new_lids.join("/")));
            }
            if !npc_notes.is_empty() {
                lid_tail.push_str(&format!(" → NPC：{}", npc_notes.join(" | ")));
            }
            if !site_notes.is_empty() {
                lid_tail.push_str(&format!(" → 工程：{}", site_notes.join("/")));
            }
            let show_det =
                !detail.is_empty() && (verdict_str != "OK" || detail.contains("sleep 未执行"));
            let det_part = if show_det {
                format!("（{}）", detail.chars().take(140).collect::<String>())
            } else {
                String::new()
            };

            self.bus.emit(
                "wo.done",
                format!(
                    "{verdict_str} · {}：{}{lid_tail}{det_part}",
                    meta.acct, meta.summary
                ),
                Some(&meta.lane),
                Some("engine"),
                Some(&meta.acct),
                Some(json!({
                    "wo_id": meta.wo_id,
                    "verdict": verdict_str,
                    "detail": detail,
                    "receipt": receipt_rel,
                    "budget_used": receipt_opt.and_then(|r| r.budget_used.as_ref()),
                    "deltas": receipt_opt.and_then(|r| r.deltas.as_ref()),
                    "steps": step_summaries,
                })),
            );
        }

        let (waiter, should_prune) = {
            let mut g = self.inner.lock();
            if verdict_str == "OK" {
                g.stats.ok += 1;
                if ext_used > 0 {
                    *g.spent.entry(meta.budget_key.clone()).or_insert(0) += ext_used;
                    self.save_spent_locked(&g);
                }
            } else if verdict_str.starts_with("DRY") {
                g.stats.dry += 1;
            } else if verdict_str != "CANCELLED" {
                g.stats.failed += 1;
            }

            if verdict_str != "OK" {
                for oid in &meta.bid_orders {
                    if g.merchant_claims
                        .get(oid)
                        .map_or(false, |(who, _)| who == &meta.acct)
                    {
                        g.merchant_claims.remove(oid);
                    }
                }
            }

            g.pending.remove(&meta.wo_id);
            if let Some(r) = res {
                g.results_order.push_back(meta.wo_id.clone());
                g.results.insert(meta.wo_id.clone(), r);
                while g.results_order.len() > 300 {
                    if let Some(old_id) = g.results_order.pop_front() {
                        g.results.remove(&old_id);
                    }
                }
            }
            let waiter = g.waiters.remove(&meta.wo_id);
            let now = now_sec();
            let prune = now - g.last_prune >= 1800.0;
            if prune {
                g.last_prune = now;
            }
            (waiter, prune)
        };

        if let Some(w) = waiter {
            w.notify_waiters();
        }
        self.dirty.bump_state();

        if should_prune {
            let inbox = self.inbox_dir.clone();
            let done_dir = self.executor.config().paths.done_dir.clone();
            let exams_dir = self.executor.config().paths.exams_dir.clone();
            tokio::task::spawn_blocking(move || {
                prune_old_wo_files(&inbox, &done_dir, &exams_dir);
            });
        }

        let routine_dry = verdict_str.starts_with("DRY") && meta.by.starts_with("routine");
        if !routine_dry
            && !matches!(
                verdict_str.as_str(),
                "OK" | "DRY_OK" | "CANCELLED" | "ALREADY_DONE"
            )
        {
            if let Some(cb) = self.on_failure.read().clone() {
                cb(&meta.lane, &format!("{} {verdict_str}", meta.wo_id));
            }
        }
        let _ = Verdict::Ok;
    }

    pub fn snapshot(&self) -> Value {
        let g = self.inner.lock();
        let pend: Vec<Value> = g
            .pending
            .values()
            .map(PendingWoMeta::to_public_json)
            .collect();
        let today = fmt_ymd_now();
        let mut spent_today = Map::new();
        for (k, v) in &g.spent {
            if k.ends_with(&today) {
                if let Some((lane, _)) = k.split_once('|') {
                    spent_today.insert(lane.to_string(), json!(v));
                }
            }
        }
        json!({
            "mode": self.mode(),
            "paused": self.is_paused(),
            "stats": {
                "proposed": g.stats.proposed,
                "rejected": g.stats.rejected,
                "ok": g.stats.ok,
                "failed": g.stats.failed,
                "dry": g.stats.dry,
            },
            "pending": pend,
            "spent_today": spent_today,
        })
    }
}

fn prune_old_wo_files(inbox: &Path, done_dir: &Path, exams_dir: &Path) {
    let prune_dir = |dir: &Path, keep: usize, suffix: Option<&str>| {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let meta = e.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                if let Some(suf) = suffix {
                    let fname = p.file_name()?.to_str()?;
                    if !fname.ends_with(suf) {
                        return None;
                    }
                }
                Some((
                    meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    p,
                ))
            })
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, p) in files.into_iter().skip(keep) {
            let _ = fs::remove_file(p);
        }
    };

    prune_dir(inbox, 500, None);
    prune_dir(done_dir, 1000, Some(".json"));
    prune_dir(exams_dir, 500, Some(".q.json"));
}

#[cfg(test)]
mod verb_label_tests {
    use super::*;

    #[test]
    fn every_lane_verb_has_a_label() {
        // An unknown verb falls through to `other => other`, which surfaces the
        // raw English verb in the UI.  Catch a verb added to config.rs without
        // a Chinese label here instead of in a live run.
        for v in crate::config::farm_verbs()
            .into_iter()
            .chain(crate::config::shop_verbs())
            .chain(crate::config::dip_verbs())
        {
            assert!(
                verb_label(&v) != v,
                "verb {v} has no label in verb_label(); add it to the match"
            );
        }
    }

    #[test]
    fn unknown_verb_falls_back_to_itself() {
        assert_eq!(verb_label("no_such_verb"), "no_such_verb");
    }

    #[test]
    fn describe_steps_qty_only_counts_json_integers() {
        // `qty` is validated as an integer by the verb registry (`ParamType::IntRange`
        // / `IntPos` reject `"3"` and `3.5` at lint time), so only `as_i64` values
        // can reach a linted order. Non-integer payloads would come from an
        // un-linted path; the summary then simply omits the multiplier instead of
        // inventing a rounded number. Pin that contract.
        let int = describe_steps(&[json!({"harvest": {"grid": 12, "qty": 3}})]);
        assert!(int.contains("×3"), "integer qty should render: {int}");

        for bad in [json!(3.5), json!("3")] {
            let out = describe_steps(&[json!({"harvest": {"grid": 12, "qty": bad}})]);
            assert!(
                !out.contains('×'),
                "non-integer qty must not render a multiplier: {out}"
            );
        }
    }
}
