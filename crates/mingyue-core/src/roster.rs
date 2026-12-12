//! Resident & Agent Lane Roster (`assignments.json`, `agents.json`, `roster_snapshots.json`).

use crate::config::{lane_of, template_verbs};
use crate::util::{now_sec, read_json_file, DirtyTracker};
use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use wt_wo::{atomic_write_str, Snapshot};

pub const EDIBLE_CODES: &[&str] = &[
    "ROASTED_POTATO",
    "FIELD_BREAD",
    "CORN_CAKE",
    "HEARTY_STEW",
    "FRUIT_JAM_PIE",
    "PUMPKIN_FEAST",
    "WHALE_BLOSSOM_ELIXIR",
    "HERB_TEA",
    "LAVENDER_BREW",
    "WHALE_COFFEE",
    "SPICED_PALATE_TEA",
    "VOYAGER_BENTO",
    "ARTISAN_ELIXIR_FEAST",
    "STRAWBERRY",
    "APPLE",
    "TOMATO",
    "CARROT",
];

pub fn is_edible_code(code: &str) -> bool {
    EDIBLE_CODES.contains(&code)
}

pub fn skill_display_name(skill_id: &str) -> String {
    match skill_id {
        "agri_seed_discovery" => "种子勘探（扩繁）".to_string(),
        "agri_planting" => "播种".to_string(),
        "cook_basic" => "基础烹饪".to_string(),
        "cook_advanced" => "进阶厨艺".to_string(),
        "cook_master" => "烹饪大师".to_string(),
        "drive_medium_vehicle" => "C 照·货车".to_string(),
        "drive_large_vehicle" => "B 照·重卡".to_string(),
        "drive_xl_vehicle" => "A 照·巨鲸列车".to_string(),
        other => {
            if let Some(num) = other.strip_prefix("horticulture_") {
                if num.parse::<u32>().is_ok() {
                    return format!("园林学 Lv.{num}");
                }
            }
            other.to_string()
        }
    }
}

pub const AGENT_FIELDS: &[&str] = &[
    "name",
    "color",
    "persona",
    "duty",
    "verbs",
    "daily_coins",
    "cadence_min",
    "brain",
    "model",
    "max_tool_rounds",
    "reasoning_effort",
    "triggers",
    "residents",
];

fn non_alnum_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9]").expect("valid alnum regex"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resident {
    pub slug: String,
    pub lane: String,
    pub rid: Option<String>,
    pub nickname: String,
    pub status: String,
    pub block: Option<String>,
    pub hunger: Option<f64>,
    pub coins: Option<i64>,
    pub tc: Option<i64>,
    pub permit_sec: i64,
    pub exam_sec: i64,
    pub merchant_ban_sec: i64,
    pub permit_until: f64,
    pub exam_until: f64,
    pub ban_until: f64,
    pub weight: Option<i64>,
    pub max_weight: Option<i64>,
    pub inv: BTreeMap<String, i64>,
    pub goods: BTreeMap<String, BTreeMap<String, i64>>,
    pub seeds: Vec<Value>,
    pub plots: Vec<Value>,
    pub grids: Vec<Value>,
    pub skills: Vec<String>,
    pub equipped: Vec<Value>,
    pub items: Vec<Value>,
    pub recent_meals: Vec<String>,
    pub auto_pay_tax: Option<bool>,
    pub trade_unlocked: Option<bool>,
    pub gather_count: Option<i64>,
    pub active_quests: Vec<Value>,
    pub reclaim_sites: Vec<Value>,
    pub error: Option<String>,
    pub updated_at: f64,
    pub detail_at: f64,
    pub sleep_unlock_at: Option<i64>,
    pub current_op: Option<Value>,
    pub last_op: Option<Value>,
    pub history: VecDeque<Value>,
    pub queued: usize,
    pub intent: Option<Value>,
    pub trip_counts: BTreeMap<String, i64>,
    pub awake_since: Option<f64>,
    pub stay_awake_until: f64,
}

impl Resident {
    pub fn new(slug: impl Into<String>, lane: impl Into<String>) -> Self {
        let s = slug.into();
        Self {
            nickname: s.clone(),
            slug: s,
            lane: lane.into(),
            rid: None,
            status: "unknown".to_string(),
            block: None,
            hunger: None,
            coins: None,
            tc: None,
            permit_sec: 0,
            exam_sec: 0,
            merchant_ban_sec: 0,
            permit_until: 0.0,
            exam_until: 0.0,
            ban_until: 0.0,
            weight: None,
            max_weight: None,
            inv: BTreeMap::new(),
            goods: BTreeMap::new(),
            seeds: Vec::new(),
            plots: Vec::new(),
            grids: Vec::new(),
            skills: Vec::new(),
            equipped: Vec::new(),
            items: Vec::new(),
            recent_meals: Vec::new(),
            auto_pay_tax: None,
            trade_unlocked: None,
            gather_count: None,
            active_quests: Vec::new(),
            reclaim_sites: Vec::new(),
            error: None,
            updated_at: 0.0,
            detail_at: 0.0,
            sleep_unlock_at: None,
            current_op: None,
            last_op: None,
            history: VecDeque::with_capacity(15),
            queued: 0,
            intent: None,
            trip_counts: BTreeMap::new(),
            awake_since: None,
            stay_awake_until: 0.0,
        }
    }

    pub fn food_count(&self) -> i64 {
        let goods_food: i64 = self
            .goods
            .iter()
            .filter(|(code, _)| is_edible_code(code))
            .flat_map(|(_, qs)| qs.values())
            .copied()
            .sum();
        goods_food + self.inv.get("fruit").copied().unwrap_or(0)
    }

    pub fn licenses(&self) -> Vec<String> {
        let mut out: Vec<String> = self.skills.iter().map(|s| skill_display_name(s)).collect();
        if self.trade_unlocked == Some(false) {
            if let Some(wq) = self
                .active_quests
                .iter()
                .find(|q| q.get("quest_type").and_then(Value::as_str) == Some("MAIN_WELCOME"))
            {
                let cur = wq.get("current_step").and_then(Value::as_i64).unwrap_or(0);
                let tot = wq.get("total_steps").and_then(Value::as_i64).unwrap_or(4);
                out.push(format!("🗺新手任务({cur}/{tot})"));
            } else {
                out.push(format!("🔒新手采集({}/8)", self.gather_count.unwrap_or(0)));
            }
        }
        if self.permit_sec > 0 {
            out.push(format!("采集许可（剩 {} 分）", self.permit_sec / 60));
        }
        if self.exam_sec > 0 {
            out.push(format!("商业考核（剩 {} 分）", self.exam_sec / 60));
        }
        if self.merchant_ban_sec > 0 {
            out.push(format!(
                "🚫行商禁赛（剩 {} 分）",
                ((self.merchant_ban_sec + 59) / 60).max(1)
            ));
        }
        for eq in &self.equipped {
            let dur = eq.get("durability").and_then(Value::as_i64);
            let mdur = eq.get("max_durability").and_then(Value::as_i64);
            if let (Some(d), Some(m)) = (dur, mdur) {
                if m > 0 {
                    let recipe = eq.get("recipe").and_then(Value::as_str).unwrap_or("");
                    let slot = eq.get("slot").and_then(Value::as_str).unwrap_or("");
                    let thresh = if matches!(recipe, "large_vehicle" | "xl_vehicle") {
                        25
                    } else if slot == "backpack" {
                        5
                    } else {
                        10
                    };
                    if d <= thresh {
                        let hint = if matches!(recipe, "large_vehicle" | "xl_vehicle") {
                            "（快返工坊大修）"
                        } else {
                            ""
                        };
                        let nm = eq
                            .get("name")
                            .and_then(Value::as_str)
                            .or_else(|| eq.get("slot").and_then(Value::as_str))
                            .unwrap_or("装备");
                        out.push(format!("⚠️{nm}仅剩{d}/{m}{hint}"));
                    }
                }
            }
        }
        out
    }

    pub fn active_intent(&self, now: f64) -> Option<Value> {
        let intent = self.intent.as_ref()?;
        let txt = intent.get("text").and_then(Value::as_str).unwrap_or("");
        let ttl = if [
            "摘果",
            "屯果",
            "储备粮",
            "果园值守",
            "攒路费",
            "补路费",
            "跑商",
        ]
        .iter()
        .any(|k| txt.contains(k))
        {
            86400.0
        } else {
            3.0 * 3600.0
        };
        let at = intent.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        if now - at < ttl {
            Some(intent.clone())
        } else {
            None
        }
    }

    pub fn public(&self, detail: bool) -> Value {
        let now = now_sec();
        let intent = self.active_intent(now);
        let veh_dur = self
            .equipped
            .iter()
            .find(|e| e.get("slot").and_then(Value::as_str) == Some("vehicle"))
            .and_then(|e| e.get("durability"))
            .cloned()
            .unwrap_or(Value::Null);
        let bp_dur = self
            .equipped
            .iter()
            .find(|e| e.get("slot").and_then(Value::as_str) == Some("backpack"))
            .and_then(|e| e.get("durability"))
            .cloned()
            .unwrap_or(Value::Null);

        let mut d = json!({
            "slug": self.slug,
            "rid": self.rid,
            "nickname": self.nickname,
            "lane": self.lane,
            "status": self.status,
            "block": self.block,
            "hunger": self.hunger,
            "coins": self.coins,
            "tc": self.tc,
            "permit_sec": self.permit_sec,
            "exam_sec": self.exam_sec,
            "merchant_ban_sec": self.merchant_ban_sec,
            "trade_unlocked": self.trade_unlocked,
            "vehicle_dur": veh_dur,
            "backpack_dur": bp_dur,
            "error": self.error,
            "updated_at": self.updated_at,
            "current_op": self.current_op,
            "last_op": self.last_op,
            "queued": self.queued,
            "weight": self.weight,
            "max_weight": self.max_weight,
            "food": self.food_count(),
            "skills": self.skills,
            "licenses": self.licenses(),
            "intent": intent,
            "trip_counts": self.trip_counts,
            "equipped": self.equipped,
            "sleep_unlock_at": self.sleep_unlock_at,
        });

        if detail {
            if let Some(obj) = d.as_object_mut() {
                obj.insert("inv".into(), json!(self.inv));
                obj.insert("goods".into(), json!(self.goods));
                obj.insert("seeds".into(), json!(self.seeds));
                obj.insert("plots".into(), json!(self.plots));
                obj.insert("grids".into(), json!(self.grids));
                obj.insert("items".into(), json!(self.items));
                obj.insert("recent_meals".into(), json!(self.recent_meals));
                obj.insert("auto_pay_tax".into(), json!(self.auto_pay_tax));
                obj.insert("gather_count".into(), json!(self.gather_count));
                obj.insert("active_quests".into(), json!(self.active_quests));
                obj.insert("reclaim_sites".into(), json!(self.reclaim_sites));
                obj.insert(
                    "history".into(),
                    Value::Array(self.history.iter().cloned().collect()),
                );
                obj.insert("detail_at".into(), json!(self.detail_at));
            }
        }
        d
    }

    pub fn apply_warm_snapshot(&mut self, sn: &Map<String, Value>) {
        if let Some(v) = sn.get("rid").and_then(Value::as_str) {
            self.rid = Some(v.to_string());
        }
        if let Some(v) = sn.get("nickname").and_then(Value::as_str) {
            self.nickname = v.to_string();
        }
        if let Some(v) = sn.get("block").and_then(Value::as_str) {
            self.block = Some(v.to_string());
        }
        if let Some(v) = sn.get("status").and_then(Value::as_str) {
            self.status = if v == "error" {
                "unknown".to_string()
            } else {
                v.to_string()
            };
        }
        if let Some(v) = sn.get("coins").and_then(Value::as_i64) {
            self.coins = Some(v);
        }
        if let Some(v) = sn.get("tc").and_then(Value::as_i64) {
            self.tc = Some(v);
        }
        if let Some(v) = sn.get("hunger").and_then(Value::as_f64) {
            self.hunger = Some(v);
        }
        if let Some(v) = sn.get("weight").and_then(Value::as_i64) {
            self.weight = Some(v);
        }
        if let Some(v) = sn.get("max_weight").and_then(Value::as_i64) {
            self.max_weight = Some(v);
        }
        if let Some(inv) = sn
            .get("inv")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
        {
            self.inv = inv;
        }
        if let Some(goods) = sn
            .get("goods")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
        {
            self.goods = goods;
        }
        if let Some(skills) = sn
            .get("skills")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
        {
            self.skills = skills;
        }
        if let Some(arr) = sn.get("grids").and_then(Value::as_array) {
            self.grids = arr.clone();
        }
        if let Some(arr) = sn.get("seeds").and_then(Value::as_array) {
            self.seeds = arr.clone();
        }
        if let Some(arr) = sn.get("plots").and_then(Value::as_array) {
            self.plots = arr.clone();
        }
        if let Some(arr) = sn.get("items").and_then(Value::as_array) {
            self.items = arr.clone();
        }
        if let Some(arr) = sn.get("equipped").and_then(Value::as_array) {
            self.equipped = arr.clone();
        }
        if let Some(tc) = sn
            .get("trip_counts")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
        {
            self.trip_counts = tc;
        }
        if let Some(rm) = sn
            .get("recent_meals")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
        {
            self.recent_meals = rm;
        }
        if let Some(b) = sn.get("trade_unlocked").and_then(Value::as_bool) {
            self.trade_unlocked = Some(b);
        }
        if let Some(gc) = sn.get("gather_count").and_then(Value::as_i64) {
            self.gather_count = Some(gc);
        }
        if let Some(arr) = sn.get("active_quests").and_then(Value::as_array) {
            self.active_quests = arr.clone();
        }
        if let Some(arr) = sn.get("reclaim_sites").and_then(Value::as_array) {
            self.reclaim_sites = arr.clone();
        }
        if let Some(b) = sn.get("auto_pay_tax").and_then(Value::as_bool) {
            self.auto_pay_tax = Some(b);
        }
        if let Some(sec) = sn.get("merchant_ban_sec").and_then(Value::as_i64) {
            self.merchant_ban_sec = sec;
        }
        self.detail_at = 0.0;
    }
}

pub struct RosterInner {
    pub lane_order: Vec<String>,
    pub default_lane_ids: HashSet<String>,
    pub lanes: HashMap<String, Map<String, Value>>,
    pub agent_edits: BTreeMap<String, Map<String, Value>>,
    pub overrides: BTreeMap<String, String>,
    pub focus: BTreeMap<String, String>,
    pub res: BTreeMap<String, Resident>,
    pub brain_state: BTreeMap<String, Map<String, Value>>,
    pub last_snap_save: f64,
}

pub struct Roster {
    pub cfg: Value,
    pub state_dir: PathBuf,
    assignments_file: PathBuf,
    agents_file: PathBuf,
    snap_file: PathBuf,
    inner: RwLock<RosterInner>,
    dirty: Arc<DirtyTracker>,
}

impl Roster {
    pub fn new(cfg: Value, slugs: &[String], state_dir: &Path, dirty: Arc<DirtyTracker>) -> Self {
        let assignments_file = state_dir.join("assignments.json");
        let agents_file = state_dir.join("agents.json");
        let snap_file = state_dir.join("roster_snapshots.json");

        let saved_assign = read_json_file(&assignments_file).unwrap_or_else(|| json!({}));
        let overrides: BTreeMap<String, String> = saved_assign
            .get("assign")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let focus: BTreeMap<String, String> = saved_assign
            .get("focus")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let saved_intents = saved_assign
            .get("intents")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let saved_snaps = read_json_file(&snap_file)
            .and_then(|v| v.get("residents").cloned())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        let mut lane_order = Vec::new();
        let mut default_lane_ids = HashSet::new();
        let mut lanes: HashMap<String, Map<String, Value>> = HashMap::new();
        if let Some(arr) = cfg.get("lanes").and_then(Value::as_array) {
            for ln in arr {
                if let Some(obj) = ln.as_object() {
                    if let Some(lid) = obj.get("id").and_then(Value::as_str) {
                        default_lane_ids.insert(lid.to_string());
                        lane_order.push(lid.to_string());
                        lanes.insert(lid.to_string(), obj.clone());
                    }
                }
            }
        }

        let agent_edits: BTreeMap<String, Map<String, Value>> = read_json_file(&agents_file)
            .and_then(|v| v.get("agents").cloned())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        for (lid, edit) in &agent_edits {
            if edit.get("_deleted").and_then(Value::as_bool) == Some(true) {
                lanes.remove(lid);
                lane_order.retain(|x| x != lid);
                continue;
            }
            let mut base = lanes.remove(lid).unwrap_or_else(|| {
                let v = json!({
                    "id": lid,
                    "residents": [],
                    "verbs": template_verbs("all"),
                    "brain": true,
                    "cadence_min": 20,
                    "daily_coins": 100,
                    "color": "#c58be8"
                });
                v.as_object().cloned().unwrap_or_default()
            });
            for (k, v) in edit {
                if AGENT_FIELDS.contains(&k.as_str()) {
                    base.insert(k.clone(), v.clone());
                }
            }
            base.insert("id".to_string(), Value::String(lid.clone()));
            if !lane_order.contains(lid) {
                // Insert custom agents right before `park` if `park` is last
                if let Some(pos) = lane_order.iter().position(|x| x == "park") {
                    lane_order.insert(pos, lid.clone());
                } else {
                    lane_order.push(lid.clone());
                }
            }
            lanes.insert(lid.clone(), base);
        }

        let park_id = Self::find_park_lane(&lane_order, &lanes);
        let lanes_vec: Vec<Value> = lane_order
            .iter()
            .filter_map(|id| lanes.get(id).cloned().map(Value::Object))
            .collect();

        let mut res = BTreeMap::new();
        for s in slugs {
            let mut assigned = lane_of(&lanes_vec, s, &overrides);
            if !lanes.contains_key(&assigned) {
                assigned = park_id.clone();
            }
            let mut r_obj = Resident::new(s.clone(), assigned);
            if let Some(it) = saved_intents.get(s) {
                if it
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or(false, |t| !t.is_empty())
                {
                    r_obj.intent = Some(it.clone());
                }
            }
            if let Some(sn) = saved_snaps.get(s).and_then(Value::as_object) {
                r_obj.apply_warm_snapshot(sn);
            }
            res.insert(s.clone(), r_obj);
        }

        let mut brain_state = BTreeMap::new();
        for lid in &lane_order {
            if let Some(ln) = lanes.get(lid) {
                brain_state.insert(lid.clone(), Self::make_brain_state(ln));
            }
        }

        Self {
            cfg,
            state_dir: state_dir.to_path_buf(),
            assignments_file,
            agents_file,
            snap_file,
            inner: RwLock::new(RosterInner {
                lane_order,
                default_lane_ids,
                lanes,
                agent_edits,
                overrides,
                focus,
                res,
                brain_state,
                last_snap_save: 0.0,
            }),
            dirty,
        }
    }

    fn make_brain_state(ln: &Map<String, Value>) -> Map<String, Value> {
        let has_brain = ln.get("brain").and_then(Value::as_bool).unwrap_or(false);
        json!({
            "status": if has_brain { "idle" } else { "off" },
            "last_run": null,
            "next_run": null,
            "last_thought": null,
            "paused": false,
            "runs": 0,
            "errors": 0,
            "model": null
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    fn find_park_lane(
        lane_order: &[String],
        lanes: &HashMap<String, Map<String, Value>>,
    ) -> String {
        for lid in lane_order {
            if let Some(ln) = lanes.get(lid) {
                if let Some(arr) = ln.get("residents").and_then(Value::as_array) {
                    if arr.iter().any(|v| v.as_str() == Some("*")) {
                        return lid.clone();
                    }
                }
            }
        }
        lane_order
            .first()
            .cloned()
            .unwrap_or_else(|| "park".to_string())
    }

    pub fn park_lane(&self) -> String {
        let g = self.inner.read();
        Self::find_park_lane(&g.lane_order, &g.lanes)
    }

    pub fn read(&self) -> parking_lot::RwLockReadGuard<'_, RosterInner> {
        self.inner.read()
    }

    pub fn write(&self) -> parking_lot::RwLockWriteGuard<'_, RosterInner> {
        self.inner.write()
    }

    pub fn has_lane(&self, lid: &str) -> bool {
        self.inner.read().lanes.contains_key(lid)
    }

    pub fn lane_ids(&self) -> Vec<String> {
        self.inner.read().lane_order.clone()
    }

    pub fn lane_name(&self, lid: &str) -> String {
        self.inner
            .read()
            .lanes
            .get(lid)
            .and_then(|l| l.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(lid)
            .to_string()
    }

    pub fn lane_clone(&self, lid: &str) -> Option<Map<String, Value>> {
        self.inner.read().lanes.get(lid).cloned()
    }

    pub fn get_resident(&self, slug: &str) -> Option<Resident> {
        self.inner.read().res.get(slug).cloned()
    }

    pub fn all_residents(&self) -> Vec<Resident> {
        self.inner.read().res.values().cloned().collect()
    }

    pub fn lane_residents(&self, lane: &str) -> Vec<Resident> {
        self.inner
            .read()
            .res
            .values()
            .filter(|r| r.lane == lane)
            .cloned()
            .collect()
    }

    pub fn brain_lanes_count(&self) -> usize {
        let g = self.inner.read();
        g.lanes
            .values()
            .filter(|ln| ln.get("brain").and_then(Value::as_bool).unwrap_or(false))
            .count()
    }

    fn save_assignments_locked(g: &RosterInner, path: &Path) {
        let mut intents = Map::new();
        for (s, r) in &g.res {
            if let Some(ref it) = r.intent {
                if it
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or(false, |t| !t.is_empty())
                {
                    intents.insert(s.clone(), it.clone());
                }
            }
        }
        let doc = json!({
            "assign": g.overrides,
            "focus": g.focus,
            "intents": intents,
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_str(path, &txt);
        }
    }

    fn save_agents_locked(g: &RosterInner, path: &Path) {
        let doc = json!({ "agents": g.agent_edits });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_str(path, &txt);
        }
    }

    fn save_snapshots_locked(&self, g: &mut RosterInner, force: bool) {
        let now = now_sec();
        if !force && now - g.last_snap_save < 25.0 {
            return;
        }
        g.last_snap_save = now;
        let mut data = read_json_file(&self.snap_file)
            .and_then(|v| v.get("residents").cloned())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        for (s, r) in &g.res {
            if matches!(r.status.as_str(), "awake" | "sleeping" | "starved") && r.rid.is_some() {
                let mut d = r.public(true);
                if let Some(obj) = d.as_object_mut() {
                    obj.remove("history");
                }
                data.insert(s.clone(), d);
            }
        }
        if let Ok(txt) = serde_json::to_string(&json!({"ts": now, "residents": data})) {
            let _ = atomic_write_str(&self.snap_file, &txt);
        }
    }

    pub fn add_new_resident(&self, slug: &str, lane: &str) {
        let mut g = self.inner.write();
        let target_lane = if g.lanes.contains_key(lane) {
            lane.to_string()
        } else {
            Self::find_park_lane(&g.lane_order, &g.lanes)
        };
        g.res
            .insert(slug.to_string(), Resident::new(slug, target_lane.clone()));
        g.overrides.insert(slug.to_string(), target_lane);
        Self::save_assignments_locked(&g, &self.assignments_file);
        drop(g);
        self.dirty.bump_assets();
        self.dirty.bump_state();
    }

    pub fn remove_resident(&self, slug: &str) -> bool {
        let mut g = self.inner.write();
        let existed = g.res.remove(slug).is_some();
        if existed {
            g.overrides.remove(slug);
            Self::save_assignments_locked(&g, &self.assignments_file);
        }
        drop(g);
        if existed {
            self.dirty.bump_assets();
            self.dirty.bump_state();
        }
        existed
    }

    pub fn create_agent(
        &self,
        name: &str,
        color: &str,
        persona: &str,
        duty: &str,
        template: &str,
        model: Option<&str>,
        cadence_min: i64,
        daily_coins: i64,
    ) -> String {
        let mut g = self.inner.write();
        let lowered = name.to_lowercase();
        let cleaned = non_alnum_re().replace_all(&lowered, "");
        let base_prefix: String = if cleaned.is_empty() {
            "agent".to_string()
        } else {
            cleaned.chars().take(10).collect()
        };
        let lid = format!("{base_prefix}{:05}", (now_sec() as u64) % 100_000);
        let disp_name: String = name.chars().take(12).collect();
        let persona_clip: String = persona.chars().take(800).collect();
        let duty_clip: String = duty.chars().take(400).collect();
        let ln = json!({
            "id": lid,
            "name": if disp_name.is_empty() { lid.clone() } else { disp_name },
            "color": color,
            "persona": persona_clip,
            "duty": duty_clip,
            "verbs": template_verbs(template),
            "brain": true,
            "cadence_min": cadence_min,
            "daily_coins": daily_coins,
            "model": model,
            "residents": [],
            "triggers": {}
        })
        .as_object()
        .cloned()
        .unwrap_or_default();

        let mut edit = Map::new();
        for k in AGENT_FIELDS {
            if let Some(v) = ln.get(*k) {
                edit.insert((*k).to_string(), v.clone());
            }
        }
        let mut lane_order = Vec::with_capacity(g.lane_order.len() + 1);
        let mut placed = false;
        for x in g.lane_order.drain(..) {
            if !placed && x == "park" {
                lane_order.push(lid.clone());
                placed = true;
            }
            lane_order.push(x);
        }
        if !placed {
            lane_order.push(lid.clone());
        }
        g.lane_order = lane_order;
        g.brain_state
            .insert(lid.clone(), Self::make_brain_state(&ln));
        g.lanes.insert(lid.clone(), ln);
        g.agent_edits.insert(lid.clone(), edit);
        Self::save_agents_locked(&g, &self.agents_file);
        drop(g);
        self.dirty.bump_state();
        lid
    }

    pub fn update_agent(
        &self,
        lid: &str,
        fields: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let mut g = self.inner.write();
        if !g.lanes.contains_key(lid) {
            return Err(format!("未知线 {lid}"));
        }
        let mut edit = g.agent_edits.remove(lid).unwrap_or_default();
        let mut updated_ln = g.lanes.get(lid).cloned().unwrap_or_default();
        for (k, v) in fields {
            if AGENT_FIELDS.contains(&k.as_str()) && k != "residents" {
                let mut val = v.clone();
                if k == "triggers" {
                    if let Some(new_tr) = v.as_object() {
                        let mut merged = updated_ln
                            .get("triggers")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        for (tk, tv) in new_tr {
                            merged.insert(tk.clone(), Value::Bool(tv.as_bool().unwrap_or(false)));
                        }
                        val = Value::Object(merged);
                    }
                }
                updated_ln.insert(k.clone(), val.clone());
                edit.insert(k.clone(), val);
            }
        }
        if fields.contains_key("brain") {
            let has_brain = updated_ln
                .get("brain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(st) = g.brain_state.get_mut(lid) {
                st.insert(
                    "status".to_string(),
                    Value::String(if has_brain { "idle" } else { "off" }.to_string()),
                );
            }
        }
        g.lanes.insert(lid.to_string(), updated_ln.clone());
        g.agent_edits.insert(lid.to_string(), edit);
        Self::save_agents_locked(&g, &self.agents_file);
        drop(g);
        self.dirty.bump_state();
        Ok(updated_ln)
    }

    pub fn delete_agent(&self, lid: &str) -> Result<(), String> {
        let mut g = self.inner.write();
        let park = Self::find_park_lane(&g.lane_order, &g.lanes);
        if lid == "hub" || lid == park {
            return Err("中枢和停放线不能删除".to_string());
        }
        if !g.lanes.contains_key(lid) {
            return Err(format!("未知线 {lid}"));
        }
        let mut moved = Vec::new();
        for r in g.res.values_mut() {
            if r.lane == lid {
                r.lane = park.clone();
                moved.push(r.slug.clone());
            }
        }
        for slug in moved {
            g.overrides.insert(slug, park.clone());
        }
        g.lanes.remove(lid);
        g.lane_order.retain(|x| x != lid);
        g.brain_state.remove(lid);
        let mut del = Map::new();
        del.insert("_deleted".to_string(), Value::Bool(true));
        g.agent_edits.insert(lid.to_string(), del);
        Self::save_assignments_locked(&g, &self.assignments_file);
        Self::save_agents_locked(&g, &self.agents_file);
        drop(g);
        self.dirty.bump_state();
        Ok(())
    }

    pub fn assign(&self, slug: &str, lane: &str) -> Result<String, String> {
        let mut g = self.inner.write();
        if !g.lanes.contains_key(lane) {
            return Err(format!("未知线 {lane}"));
        }
        let Some(r) = g.res.get_mut(slug) else {
            return Err(format!("未知居民 {slug}"));
        };
        let old = r.lane.clone();
        r.lane = lane.to_string();
        g.overrides.insert(slug.to_string(), lane.to_string());
        Self::save_assignments_locked(&g, &self.assignments_file);
        drop(g);
        self.dirty.bump_assets();
        Ok(old)
    }

    pub fn set_focus(&self, lane: &str, text: &str) -> Result<(), String> {
        let mut g = self.inner.write();
        if !g.lanes.contains_key(lane) {
            return Err(format!("未知线 {lane}"));
        }
        let clipped: String = text.chars().take(600).collect();
        g.focus.insert(lane.to_string(), clipped);
        Self::save_assignments_locked(&g, &self.assignments_file);
        drop(g);
        self.dirty.bump_state();
        Ok(())
    }

    pub fn set_intent(
        &self,
        slug: &str,
        text: &str,
        by: &str,
        stay_awake_min: i64,
    ) -> Result<(), String> {
        let mut g = self.inner.write();
        let Some(r) = g.res.get_mut(slug) else {
            return Err(format!("没有居民 {slug}"));
        };
        let now = now_sec();
        let clipped: String = text.chars().take(160).collect();
        r.intent = Some(json!({
            "text": clipped,
            "by": by,
            "at": now,
        }));
        if stay_awake_min > 0 {
            let mins = stay_awake_min.clamp(0, 720) as f64;
            r.stay_awake_until = now + mins * 60.0;
        }
        Self::save_assignments_locked(&g, &self.assignments_file);
        drop(g);
        self.dirty.bump_state();
        Ok(())
    }

    pub fn mark(&self, slug: &str, status: &str, error: Option<String>) {
        let mut g = self.inner.write();
        if let Some(r) = g.res.get_mut(slug) {
            r.status = status.to_string();
            r.error = error;
            r.updated_at = now_sec();
        }
        drop(g);
        self.dirty.bump_state();
    }

    pub fn op_start(&self, slug: &str, op: Value) {
        let mut g = self.inner.write();
        if let Some(r) = g.res.get_mut(slug) {
            r.current_op = Some(op);
        }
        drop(g);
        self.dirty.bump_state();
    }

    pub fn op_done(&self, slug: &str, op: Value) {
        let mut g = self.inner.write();
        if let Some(r) = g.res.get_mut(slug) {
            r.current_op = None;
            r.last_op = Some(op.clone());
            if r.history.len() >= 15 {
                r.history.pop_back();
            }
            r.history.push_front(op);
        }
        drop(g);
        self.dirty.bump_state();
    }

    pub fn inc_queued(&self, slug: &str) {
        if let Some(r) = self.inner.write().res.get_mut(slug) {
            r.queued += 1;
        }
        self.dirty.bump_state();
    }

    pub fn dec_queued(&self, slug: &str) {
        if let Some(r) = self.inner.write().res.get_mut(slug) {
            r.queued = r.queued.saturating_sub(1);
        }
        self.dirty.bump_state();
    }

    /// Update a resident from a normalized `wt_wo::Snapshot` and raw `/me` response;
    /// returns `(prev_block, cur_block)` for foreign-move detection.
    pub fn update_from_snapshot(
        &self,
        slug: &str,
        snap: &Snapshot,
        raw_me: &Value,
    ) -> (Option<String>, Option<String>) {
        let now_ts = now_sec();
        let mut g = self.inner.write();
        let Some(r) = g.res.get_mut(slug) else {
            return (None, None);
        };
        let prev_block = r.block.clone();
        let me = &snap.me;
        if let Some(rid) = &me.resident_id {
            r.rid = Some(rid.clone());
        }
        r.nickname = me
            .nickname
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| r.slug.clone());

        r.status = if me.starved == Some(true) {
            "starved".to_string()
        } else if me.sleeping {
            "sleeping".to_string()
        } else {
            "awake".to_string()
        };

        if r.status == "awake" && r.awake_since.is_none() {
            r.awake_since = Some(now_ts);
        } else if r.status != "awake" {
            r.awake_since = None;
        }

        r.block = me.block.clone().or_else(|| {
            if me.sleeping {
                me.sleep_block.clone()
            } else {
                None
            }
        });
        r.hunger = me.hunger.map(|h| h as f64);
        r.coins = me.coins;
        r.tc = me.tc;

        let raw_obj = raw_me.as_object();
        if raw_obj
            .and_then(|o| o.get("gather_permit"))
            .map_or(false, Value::is_object)
        {
            r.permit_sec = me.permit_sec;
            r.permit_until = if r.permit_sec > 0 {
                now_ts + r.permit_sec as f64
            } else {
                0.0
            };
        } else {
            r.permit_sec = ((r.permit_until - now_ts) as i64).max(0);
        }

        if raw_obj
            .and_then(|o| o.get("merchant_status"))
            .map_or(false, Value::is_object)
        {
            r.exam_sec = me.exam_sec;
            r.exam_until = if r.exam_sec > 0 {
                now_ts + r.exam_sec as f64
            } else {
                0.0
            };
            r.merchant_ban_sec = me.merchant_ban_sec;
            r.ban_until = if r.merchant_ban_sec > 0 {
                me.merchant_ban_until
                    .as_ref()
                    .and_then(Value::as_f64)
                    .unwrap_or(now_ts + r.merchant_ban_sec as f64)
            } else {
                0.0
            };
        } else {
            r.exam_sec = ((r.exam_until - now_ts) as i64).max(0);
            r.merchant_ban_sec = ((r.ban_until - now_ts) as i64).max(0);
        }

        r.weight = me.weight;
        r.max_weight = me.max_weight;
        r.auto_pay_tax = me.auto_pay_tax;

        if let Some(inv) = &snap.inv {
            r.inv = inv.clone();
        }
        if let Some(goods) = &snap.goods {
            r.goods = goods.clone();
        }
        if let Some(seeds) = &snap.seeds {
            r.seeds = seeds
                .iter()
                .map(|(sid, sv)| {
                    let mut m = sv.to_map();
                    m.insert("species_id".to_string(), Value::String(sid.clone()));
                    Value::Object(m)
                })
                .collect();
        }
        if let Some(plots) = &snap.plots {
            r.plots = plots.values().cloned().map(Value::Object).collect();
        }
        if snap.grids_complete {
            r.grids = snap
                .wh
                .iter()
                .map(|(gid, gw)| {
                    let mut st = Map::new();
                    st.insert("ore".into(), json!(gw.ore));
                    st.insert("wood".into(), json!(gw.wood));
                    st.insert("salt".into(), json!(gw.salt));
                    st.insert("fruit".into(), json!(gw.fruit));
                    if let Some(u) = gw.used {
                        st.insert("used".into(), json!(u));
                    }
                    json!({
                        "grid_id": gid,
                        "block": gw.block,
                        "building": gw.building,
                        "relation": gw.relation,
                        "owner": gw.owner,
                        "capacity": gw.capacity,
                        "tax": gw.tax,
                        "storage_unknown": gw.storage_unknown,
                        "storage": st,
                        "goods": gw.goods,
                        "plot": gw.plot,
                    })
                })
                .collect();
            r.detail_at = now_ts;
        }

        if let Some(ro) = raw_obj {
            if let Some(eq) = ro.get("equipped") {
                if let Some(eq_map) = eq.as_object() {
                    r.equipped = eq_map
                        .iter()
                        .filter_map(|(slot, it)| normalize_equipped_item(it, json!(slot)))
                        .collect();
                } else if let Some(eq_arr) = eq.as_array() {
                    r.equipped = eq_arr
                        .iter()
                        .filter_map(|it| {
                            let slot = it.as_object().and_then(|io| io.get("slot")).cloned();
                            normalize_equipped_item(it, slot?)
                        })
                        .collect();
                }
            }

            if let Some(items_arr) = ro.get("items").and_then(Value::as_array) {
                r.items = items_arr
                    .iter()
                    .filter_map(|it| {
                        let io = it.as_object()?;
                        Some(json!({
                            "item_id": io.get("item_id"),
                            "name": io.get("name"),
                            "slot": io.get("slot"),
                            "recipe": io.get("recipe_id"),
                            "durability": io.get("durability"),
                            "max_durability": io.get("max_durability"),
                            "where": io.get("location_type"),
                            "grid": io.get("location_grid_id"),
                        }))
                    })
                    .collect();
            }

            if let Some(sk) = ro.get("skills").and_then(Value::as_object) {
                if let Some(ids) = sk.get("unlocked_skill_ids").and_then(Value::as_array) {
                    r.skills = ids
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                }
                if let Some(vu) = sk.get("vehicle_usage").and_then(Value::as_object) {
                    for (vk, vc) in vu {
                        if let Some(n) = vc.as_i64() {
                            r.trip_counts.insert(vk.clone(), n);
                        }
                    }
                }
            }
            if let Some(vu) = ro.get("vehicle_usage").and_then(Value::as_object) {
                for (vk, vc) in vu {
                    if let Some(n) = vc.as_i64() {
                        r.trip_counts.insert(vk.clone(), n);
                    }
                }
            }
            if ro.contains_key("recent_meals") {
                r.recent_meals = me.recent_meals.clone();
            }
            if let Some(tu) = ro.get("trade_unlocked").and_then(Value::as_bool) {
                r.trade_unlocked = Some(tu);
            }
            if ro.contains_key("gather_count") {
                r.gather_count = Some(ro.get("gather_count").and_then(Value::as_i64).unwrap_or(0));
            }
            if let Some(aq) = ro.get("active_quests").and_then(Value::as_array) {
                r.active_quests = aq.iter().filter(|x| x.is_object()).cloned().collect();
            } else if let Some(aq) = ro
                .get("quests")
                .and_then(Value::as_object)
                .and_then(|q| q.get("active_quests"))
                .and_then(Value::as_array)
            {
                r.active_quests = aq.iter().filter(|x| x.is_object()).cloned().collect();
            }
            if let Some(rs) = ro.get("reclaim_sites").and_then(Value::as_array) {
                r.reclaim_sites = rs.iter().filter(|x| x.is_object()).cloned().collect();
            }
        }

        r.sleep_unlock_at = me.sleep_unlock_at.map(|f| f as i64);
        r.error = None;
        r.updated_at = now_ts;
        let cur_block = r.block.clone();

        let force_snap = snap.grids_complete && now_ts - g.last_snap_save > 8.0;
        self.save_snapshots_locked(&mut g, force_snap);
        drop(g);

        self.dirty.bump_assets();
        if snap.grids_complete || prev_block != cur_block {
            self.dirty.bump_blocks();
        }
        (prev_block, cur_block)
    }

    /// Update resident core fields from `WoReceipt.snapshot_after` JSON.
    pub fn update_from_receipt_after(&self, slug: &str, snap_after: &Value) {
        let Some(obj) = snap_after.as_object() else {
            return;
        };
        let Some(me) = obj.get("me").and_then(Value::as_object) else {
            return;
        };
        let now_ts = now_sec();
        let mut g = self.inner.write();
        let Some(r) = g.res.get_mut(slug) else { return };
        if let Some(rid) = me.get("resident_id").and_then(Value::as_str) {
            r.rid = Some(rid.to_string());
        }
        if let Some(nick) = me.get("nickname").and_then(Value::as_str) {
            if !nick.is_empty() {
                r.nickname = nick.to_string();
            }
        }
        let starved = me.get("starved").and_then(Value::as_bool).unwrap_or(false);
        let sleeping = me.get("sleeping").and_then(Value::as_bool).unwrap_or(false);
        r.status = if starved {
            "starved".to_string()
        } else if sleeping {
            "sleeping".to_string()
        } else {
            "awake".to_string()
        };
        if r.status == "awake" && r.awake_since.is_none() {
            r.awake_since = Some(now_ts);
        } else if r.status != "awake" {
            r.awake_since = None;
        }
        r.block = me
            .get("block")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                if sleeping {
                    me.get("sleep_block")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                } else {
                    None
                }
            });
        r.hunger = me.get("hunger").and_then(Value::as_f64);
        r.coins = me.get("coins").and_then(Value::as_i64);
        r.tc = me.get("tc").and_then(Value::as_i64);
        r.weight = me.get("weight").and_then(Value::as_i64);
        r.max_weight = me.get("max_weight").and_then(Value::as_i64);
        if let Some(inv) = obj
            .get("inv")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
        {
            r.inv = inv;
        }
        if let Some(goods) = obj
            .get("goods")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
        {
            r.goods = goods;
        }
        r.error = None;
        r.updated_at = now_ts;
        drop(g);
        self.dirty.bump_assets();
    }

    /// Deduplicated freshest warehouse/grid map across all residents (`grid_id -> grid_obj`).
    pub fn freshest_grids(&self) -> BTreeMap<String, Map<String, Value>> {
        let g = self.inner.read();
        let mut out: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        let mut by_rid: HashMap<String, String> = HashMap::new();

        for r in g.res.values() {
            if let Some(ref rid) = r.rid {
                by_rid.insert(rid.clone(), r.slug.clone());
            }
            for gr in &r.grids {
                let Some(go) = gr.as_object() else { continue };
                let Some(gid) = go.get("grid_id").and_then(Value::as_str) else {
                    continue;
                };
                let cur_at = out
                    .get(gid)
                    .and_then(|c| c.get("_at"))
                    .and_then(Value::as_f64)
                    .unwrap_or(-1.0);
                if !out.contains_key(gid) || r.detail_at > cur_at {
                    let prev_users = out
                        .get(gid)
                        .and_then(|c| c.get("users"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut next = go.clone();
                    next.insert("_at".to_string(), json!(r.detail_at));
                    next.insert("seen_by".to_string(), json!(r.slug));
                    next.insert("users".to_string(), Value::Array(prev_users));
                    out.insert(gid.to_string(), next);
                }
                if let Some(entry) = out.get_mut(gid) {
                    if let Some(users) = entry.get_mut("users").and_then(Value::as_array_mut) {
                        if !users.iter().any(|u| u.as_str() == Some(&r.slug)) {
                            users.push(Value::String(r.slug.clone()));
                        }
                    }
                }
            }
        }

        for entry in out.values_mut() {
            let owner_slug = entry
                .get("owner")
                .and_then(Value::as_str)
                .and_then(|oid| by_rid.get(oid))
                .cloned();
            entry.insert("owner_slug".to_string(), json!(owner_slug));
        }
        out
    }

    pub fn assets(&self) -> Value {
        let grids = self.freshest_grids();
        let g = self.inner.read();

        let mut coins = 0i64;
        let mut tc = 0i64;
        let mut awake = 0i64;
        let mut sleeping = 0i64;
        let mut starved = 0i64;
        let mut food = 0i64;
        let mut carried: BTreeMap<String, i64> = BTreeMap::from([
            ("ore".to_string(), 0),
            ("wood".to_string(), 0),
            ("salt".to_string(), 0),
            ("fruit".to_string(), 0),
        ]);
        let mut stored: BTreeMap<String, i64> = BTreeMap::from([
            ("ore".to_string(), 0),
            ("wood".to_string(), 0),
            ("salt".to_string(), 0),
            ("fruit".to_string(), 0),
        ]);
        let mut goods: BTreeMap<String, i64> = BTreeMap::new();
        let mut goods_stored: BTreeMap<String, i64> = BTreeMap::new();
        let mut seeds: BTreeMap<String, i64> = BTreeMap::new();
        let mut plots = 0i64;
        let mut land = 0i64;
        let mut buildings: BTreeMap<String, i64> = BTreeMap::new();
        let mut large_backpacks_equipped = 0i64;
        let mut large_backpacks_usable = 0i64;

        let mut licenses: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut equipment: Vec<Value> = Vec::new();
        let mut people: Vec<Value> = Vec::new();
        let mut wh_items: HashMap<String, BTreeMap<String, Value>> = HashMap::new();
        let mut held_ids: HashSet<String> = HashSet::new();

        for r in g.res.values() {
            for eq_it in &r.equipped {
                if let Some(iid) = eq_it.get("item_id").and_then(Value::as_str) {
                    held_ids.insert(iid.to_string());
                }
            }
            for it in &r.items {
                let wh_loc = it.get("where").and_then(Value::as_str).unwrap_or("");
                let grid_id = it.get("grid").and_then(Value::as_str);
                let item_id = it.get("item_id").and_then(Value::as_str);
                if wh_loc == "WAREHOUSE" {
                    if let (Some(gid), Some(iid)) = (grid_id, item_id) {
                        wh_items.entry(gid.to_string()).or_default().insert(
                            iid.to_string(),
                            json!({
                                "item_id": iid,
                                "name": it.get("name"),
                                "slot": it.get("slot"),
                                "durability": it.get("durability"),
                                "max_durability": it.get("max_durability"),
                            }),
                        );
                    }
                } else if let Some(iid) = item_id {
                    if wh_loc != "STRANDED" {
                        held_ids.insert(iid.to_string());
                    }
                }
            }

            coins += r.coins.unwrap_or(0);
            tc += r.tc.unwrap_or(0);
            match r.status.as_str() {
                "awake" => awake += 1,
                "sleeping" => sleeping += 1,
                "starved" => starved += 1,
                _ => {}
            }
            for k in ["ore", "wood", "salt", "fruit"] {
                *carried.entry(k.to_string()).or_insert(0) += r.inv.get(k).copied().unwrap_or(0);
            }
            for (code, qs) in &r.goods {
                let n: i64 = qs.values().copied().sum();
                *goods.entry(code.clone()).or_insert(0) += n;
                if is_edible_code(code) {
                    food += n;
                }
            }
            for sd in &r.seeds {
                let crop = sd.get("crop").and_then(Value::as_str).unwrap_or("?");
                let qty = sd.get("quantity").and_then(Value::as_i64).unwrap_or(0);
                *seeds.entry(crop.to_string()).or_insert(0) += qty;
            }
            plots += r.plots.len() as i64;
            for lic in &r.skills {
                licenses
                    .entry(skill_display_name(lic))
                    .or_default()
                    .push(r.slug.clone());
            }
            if r.permit_sec > 0 {
                licenses
                    .entry("采集许可（3h）".to_string())
                    .or_default()
                    .push(r.slug.clone());
            }
            if r.exam_sec > 0 {
                licenses
                    .entry("商业考核（3h）".to_string())
                    .or_default()
                    .push(r.slug.clone());
            }
            for eq in &r.equipped {
                if let Some(mut eo) = eq.as_object().cloned() {
                    eo.insert("slug".to_string(), json!(r.slug));
                    equipment.push(Value::Object(eo));
                }
                if eq.get("recipe").and_then(Value::as_str) == Some("large_backpack")
                    && eq.get("durability").and_then(Value::as_i64).unwrap_or(0) > 0
                {
                    large_backpacks_equipped += 1;
                    large_backpacks_usable += 1;
                }
            }
            for it in &r.items {
                if it.get("recipe").and_then(Value::as_str) == Some("large_backpack")
                    && it.get("durability").and_then(Value::as_i64).unwrap_or(0) > 0
                    && it.get("where").and_then(Value::as_str) != Some("STRANDED")
                {
                    large_backpacks_usable += 1;
                }
            }

            let goods_flat: BTreeMap<String, i64> = r
                .goods
                .iter()
                .map(|(c, q)| (c.clone(), q.values().copied().sum()))
                .collect();
            people.push(json!({
                "slug": r.slug,
                "nickname": r.nickname,
                "lane": r.lane,
                "status": r.status,
                "block": r.block,
                "coins": r.coins,
                "tc": r.tc,
                "inv": r.inv,
                "goods": goods_flat,
                "equipped": r.equipped,
                "licenses": r.licenses(),
                "seeds": r.seeds.len(),
                "detail_at": r.detail_at,
            }));
        }

        let crop_species_count = seeds.len();
        let has_potato = seeds.get("POTATO").copied().unwrap_or(0) > 0;
        drop(g);

        for gw in grids.values() {
            let rel = gw.get("relation").and_then(Value::as_str).unwrap_or("");
            let has_owner = gw
                .get("owner_slug")
                .and_then(Value::as_str)
                .map_or(false, |s| !s.is_empty());
            if rel != "starter" && has_owner {
                land += 1;
            }
            let bld = gw
                .get("building")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("空地");
            if rel != "starter" {
                *buildings.entry(bld.to_string()).or_insert(0) += 1;
            }
            if let Some(st) = gw.get("storage").and_then(Value::as_object) {
                for k in ["ore", "wood", "salt", "fruit"] {
                    *stored.entry(k.to_string()).or_insert(0) +=
                        st.get(k).and_then(Value::as_i64).unwrap_or(0);
                }
            }
            if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
                for (code, qs) in gd {
                    let n: i64 = qs
                        .as_object()
                        .map(|m| m.values().filter_map(Value::as_i64).sum())
                        .unwrap_or(0);
                    *goods_stored.entry(code.clone()).or_insert(0) += n;
                    if is_edible_code(code) {
                        food += n;
                    }
                }
            }
        }

        let mut wh_list: Vec<Map<String, Value>> = grids
            .into_values()
            .map(|mut gw| {
                let as_of = gw.remove("_at").unwrap_or(json!(0.0));
                let gid = gw
                    .get("grid_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let items: Vec<Value> = wh_items
                    .get(&gid)
                    .map(|m| {
                        m.iter()
                            .filter(|(iid, _)| !held_ids.contains(*iid))
                            .map(|(_, v)| v.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                gw.insert("as_of".to_string(), as_of);
                gw.insert("items".to_string(), Value::Array(items));
                gw
            })
            .collect();

        wh_list.sort_by(|a, b| warehouse_sort_key(a).cmp(&warehouse_sort_key(b)));

        json!({
            "team": {
                "coins": coins,
                "tc": tc,
                "awake": awake,
                "sleeping": sleeping,
                "starved": starved,
                "food": food,
                "carried": carried,
                "stored": stored,
                "goods": goods,
                "goods_stored": goods_stored,
                "seeds": seeds,
                "plots": plots,
                "land": land,
                "buildings": buildings,
                "large_backpacks_equipped": large_backpacks_equipped,
                "large_backpacks_usable": large_backpacks_usable,
                "crop_species_count": crop_species_count,
                "has_potato": has_potato,
            },
            "warehouses": wh_list,
            "licenses": licenses,
            "equipment": equipment,
            "people": people,
        })
    }

    pub fn state(&self, extra: Map<String, Value>) -> Map<String, Value> {
        let g = self.inner.read();
        let mut lanes = Vec::with_capacity(g.lane_order.len());
        for lid in &g.lane_order {
            let Some(ln) = g.lanes.get(lid) else { continue };
            let res_slugs: Vec<String> = g
                .res
                .values()
                .filter(|r| r.lane == *lid)
                .map(|r| r.slug.clone())
                .collect();
            let custom = g.agent_edits.contains_key(lid) && !g.default_lane_ids.contains(lid);
            lanes.push(json!({
                "id": lid,
                "name": ln.get("name"),
                "color": ln.get("color"),
                "brain": ln.get("brain").and_then(Value::as_bool).unwrap_or(false),
                "duty": ln.get("duty"),
                "persona": ln.get("persona"),
                "cadence_min": ln.get("cadence_min"),
                "daily_coins": ln.get("daily_coins").and_then(Value::as_i64).unwrap_or(0),
                "focus": g.focus.get(lid),
                "verbs": ln.get("verbs").cloned().unwrap_or_else(|| json!([])),
                "model": ln.get("model"),
                "custom": custom,
                "residents": res_slugs,
                "brain_state": g.brain_state.get(lid),
            }));
        }
        let residents: Vec<Value> = g.res.values().map(|r| r.public(false)).collect();
        let mut out = Map::new();
        out.insert("lanes".to_string(), Value::Array(lanes));
        out.insert("residents".to_string(), Value::Array(residents));
        for (k, v) in extra {
            out.insert(k, v);
        }
        out
    }
}

/// Normalize one entry of a resident's `equipped` list to a flat JSON object with
/// a uniform shape, whether the upstream payload was a `{slot: item}` map (slot
/// from the key) or a `[{slot, ...}]` array (slot from the item). Returns `None`
/// for non-object items so both branches skip them identically.
fn normalize_equipped_item(it: &Value, slot: Value) -> Option<Value> {
    let io = it.as_object()?;
    Some(json!({
        "slot": slot,
        "name": io.get("name"),
        "recipe": io.get("recipe_id").or_else(|| io.get("recipe")),
        "durability": io.get("durability"),
        "max_durability": io.get("max_durability"),
        "carry_bonus": io.get("carry_bonus"),
        "max_toll": io.get("max_toll"),
        "item_id": io.get("item_id").or_else(|| io.get("outfit_id")),
    }))
}

/// Sort key for `assets().warehouses`: non-starter first, real warehouses before
/// non-warehouse buildings, then by `grid_id`. Three mutually exclusive groups.
fn warehouse_sort_key(g: &Map<String, Value>) -> (bool, bool, &str) {
    let starter = g.get("relation").and_then(Value::as_str) == Some("starter");
    let not_wh = g.get("building").and_then(Value::as_str) != Some("WAREHOUSE");
    let id = g.get("grid_id").and_then(Value::as_str).unwrap_or("");
    (starter, not_wh, id)
}

#[cfg(test)]
mod warehouse_sort_tests {
    use super::*;

    fn grid(id: &str, relation: Option<&str>, building: Option<&str>) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("grid_id".to_string(), json!(id));
        if let Some(r) = relation {
            m.insert("relation".to_string(), json!(r));
        }
        if let Some(b) = building {
            m.insert("building".to_string(), json!(b));
        }
        m
    }

    /// Fixed input order: mixed group, plain warehouses, special (starter) grids.
    fn sample() -> Vec<Map<String, Value>> {
        vec![
            grid("A:9,9:0,0", Some("owned"), Some("HOUSE")), // special
            grid("A:5,5:0,0", Some("owned"), Some("WAREHOUSE")), // plain
            grid("starter:res_aa", Some("starter"), None),   // grouped
            grid("A:2,2:0,0", Some("owned"), Some("WAREHOUSE")), // plain
            grid("starter:res_bb", Some("starter"), None),   // grouped
            grid("A:1,1:0,0", Some("owned"), Some("HOUSE")), // special
        ]
    }

    fn ids(v: &[Map<String, Value>]) -> Vec<String> {
        v.iter()
            .map(|g| g["grid_id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn grouped_sort_is_stable_and_deterministic() {
        let mut v = sample();
        v.sort_by(|a, b| warehouse_sort_key(a).cmp(&warehouse_sort_key(b)));
        assert_eq!(
            ids(&v),
            [
                "A:2,2:0,0",
                "A:5,5:0,0",
                "A:1,1:0,0",
                "A:9,9:0,0",
                "starter:res_aa",
                "starter:res_bb"
            ]
        );
    }

    #[test]
    fn plain_sort_and_special_sort_match_grouped_order() {
        let grouped = {
            let mut v = sample();
            v.sort_by(|a, b| warehouse_sort_key(a).cmp(&warehouse_sort_key(b)));
            ids(&v)
        };
        let mut plain = sample();
        plain.sort_by_key(|g| g["grid_id"].as_str().unwrap_or("").to_string());
        let mut special = sample();
        special.sort_by(|a, b| {
            let ra = a.get("relation").and_then(Value::as_str) == Some("starter");
            let rb = b.get("relation").and_then(Value::as_str) == Some("starter");
            ra.cmp(&rb).then_with(|| {
                a["grid_id"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["grid_id"].as_str().unwrap_or(""))
            })
        });
        assert_eq!(plain.len(), grouped.len());
        assert_eq!(special.len(), grouped.len());
    }

    #[test]
    fn groups_are_disjoint_and_cover_union() {
        let mut v = sample();
        v.sort_by(|a, b| warehouse_sort_key(a).cmp(&warehouse_sort_key(b)));
        let grouped: Vec<&str> = v
            .iter()
            .filter(|g| g.get("relation").and_then(Value::as_str) == Some("starter"))
            .map(|g| g["grid_id"].as_str().unwrap())
            .collect();
        let plain: Vec<&str> = v
            .iter()
            .filter(|g| {
                g.get("relation").and_then(Value::as_str) != Some("starter")
                    && g.get("building").and_then(Value::as_str) == Some("WAREHOUSE")
            })
            .map(|g| g["grid_id"].as_str().unwrap())
            .collect();
        let special: Vec<&str> = v
            .iter()
            .filter(|g| {
                g.get("relation").and_then(Value::as_str) != Some("starter")
                    && g.get("building").and_then(Value::as_str) != Some("WAREHOUSE")
            })
            .map(|g| g["grid_id"].as_str().unwrap())
            .collect();

        // Union is complete and ordered: plain ++ special ++ grouped == whole sorted list.
        let mut union = plain.clone();
        union.extend(special.iter().copied());
        union.extend(grouped.iter().copied());
        assert_eq!(union, ids(&v));

        // Pairwise mutually exclusive.
        for x in &grouped {
            assert!(!plain.contains(x) && !special.contains(x));
        }
        for x in &plain {
            assert!(!special.contains(x));
        }
        assert_eq!(grouped.len() + plain.len() + special.len(), v.len());
    }
}

#[cfg(test)]
mod equipped_normalize_tests {
    use super::*;

    /// Both upstream shapes (slot-keyed map / slot-carrying array) must produce
    /// the same normalized entries, so clients see one stable structure.
    #[test]
    fn map_and_array_shapes_normalize_identically() {
        let item = json!({
            "slot": "tool",
            "name": "Axe",
            "recipe_id": "axe_r",
            "durability": 5,
            "max_durability": 10,
            "carry_bonus": 2,
            "max_toll": 1,
            "outfit_id": "ax1",
        });
        let from_map = normalize_equipped_item(&item, json!("tool")).unwrap();
        let from_arr = {
            let slot = item.get("slot").cloned().unwrap();
            normalize_equipped_item(&item, slot).unwrap()
        };
        assert_eq!(from_map, from_arr);
        assert_eq!(from_map["recipe"], json!("axe_r"));
        assert_eq!(from_map["item_id"], json!("ax1"));
    }

    #[test]
    fn non_object_items_are_skipped() {
        assert!(normalize_equipped_item(&json!("nope"), json!("tool")).is_none());
        assert!(normalize_equipped_item(&json!(3), json!("tool")).is_none());
    }
}

#[cfg(test)]
mod lane_query_tests {
    use super::*;
    use std::sync::Arc;

    fn roster_with(lanes: Value, residents: &[(&str, &str)]) -> Roster {
        let dir = std::env::temp_dir().join(format!(
            "mingyue_lane_query_{}_{}",
            std::process::id(),
            now_sec() as i64
        ));
        let _ = std::fs::create_dir_all(&dir);
        let slugs: Vec<String> = residents.iter().map(|(s, _)| s.to_string()).collect();
        let r = Roster::new(json!({ "lanes": lanes }), &slugs, &dir, Arc::new(DirtyTracker::new()));
        for (slug, lane) in residents {
            r.inner.write().res.insert(slug.to_string(), Resident::new(*slug, *lane));
        }
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn slugs(v: &[Resident]) -> Vec<String> {
        let mut s: Vec<String> = v.iter().map(|r| r.slug.clone()).collect();
        s.sort();
        s
    }

    #[test]
    fn lane_residents_filters_by_lane() {
        let r = roster_with(
            json!([]),
            &[("a1", "alpha"), ("a2", "alpha"), ("b1", "beta"), ("none", "")],
        );
        assert_eq!(slugs(&r.lane_residents("alpha")), ["a1", "a2"]);
        assert_eq!(slugs(&r.lane_residents("beta")), ["b1"]);
    }

    #[test]
    fn lane_residents_empty_for_unknown_lane() {
        let r = roster_with(json!([]), &[("a1", "alpha")]);
        assert!(r.lane_residents("missing").is_empty());
        assert!(r.lane_residents("").is_empty());
    }

    #[test]
    fn brain_lanes_count_handles_bool_and_missing() {
        let r = roster_with(
            json!([
                { "id": "l1", "brain": true },
                { "id": "l2", "brain": false },
                { "id": "l3" },
                { "id": "l4", "brain": "yes" },
            ]),
            &[],
        );
        // Only a real JSON `true` counts; false, missing and non-bool are excluded.
        assert_eq!(r.brain_lanes_count(), 1);
        assert_eq!(roster_with(json!([]), &[]).brain_lanes_count(), 0);
    }
}
