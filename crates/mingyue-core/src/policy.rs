//! Boss authorization policy (`state/mingyue/policy.json`).

use crate::util::{now_sec, read_json_file, DirtyTracker};
use parking_lot::RwLock;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use wt_wo::atomic_write_str;

/// Count of `Policy::get` calls whose key was neither stored nor in the defaults (typos).
static POLICY_MISS: AtomicU64 = AtomicU64::new(0);

fn grid_find_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Z]:\d,\d:\d{1,2},\d{1,2}").expect("valid grid regex"))
}

/// Cached static default table: built once, then cloned by callers.
fn default_policy_template() -> &'static Map<String, Value> {
    static DEFAULTS: OnceLock<Map<String, Value>> = OnceLock::new();
    DEFAULTS.get_or_init(build_default_policy_map)
}

fn build_default_policy_map() -> Map<String, Value> {
    let v = json!({
        "auto_accounts": false,
        "accounts_per_day": 0,
        "account_gap_min": 15,
        "hub_agents": false,
        "max_agents": 0,
        "auto_sleep": true,
        "idle_sleep_min": 25,
        "land_sales": false,
        "reserved_grids": [],
        "mcp_possess": true,
        "autarky": false,
        "min_reserve_coins": 250,
        "warehouse_products": {},
        "rubber_sell_only_when_full": true
    });
    v.as_object().cloned().unwrap_or_default()
}

pub fn default_policy_map() -> Map<String, Value> {
    default_policy_template().clone()
}

/// Look up a default without rebuilding the whole table (clones only the one value).
fn default_value(key: &str) -> Value {
    default_policy_template()
        .get(key)
        .cloned()
        .unwrap_or(Value::Null)
}

fn int_limits(key: &str) -> (i64, i64) {
    match key {
        "accounts_per_day" => (0, 500),
        "account_gap_min" => (5, 1440),
        "max_agents" => (0, 200),
        "idle_sleep_min" => (10, 600),
        "min_reserve_coins" => (0, 50000),
        _ => (0, 1_000_000),
    }
}

pub struct Policy {
    file: PathBuf,
    data: RwLock<Map<String, Value>>,
    dirty: Arc<DirtyTracker>,
}

/// Look a key up in an already-taken policy snapshot (same semantics as [`Policy::get`]).
fn get_from<F>(get: &F, key: &str) -> Value
where
    F: Fn(&str) -> Value,
{
    let v = get(key);
    if v.is_null() {
        default_value(key)
    } else {
        v
    }
}

fn reserved_grids<F>(get: &F) -> BTreeSet<String>
where
    F: Fn(&str) -> Value,
{
    get_from(get, "reserved_grids")
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn warehouse_products<F>(get: &F) -> std::collections::BTreeMap<String, String>
where
    F: Fn(&str) -> Value,
{
    let mut out = std::collections::BTreeMap::new();
    if let Some(obj) = get_from(get, "warehouse_products").as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                let kt = k.trim();
                let vt = s.trim().to_ascii_uppercase();
                if !kt.is_empty() && !vt.is_empty() {
                    out.insert(kt.to_string(), vt);
                }
            }
        }
    }
    out
}

impl Policy {
    pub fn new(state_dir: &Path, dirty: Arc<DirtyTracker>) -> Self {
        let file = state_dir.join("policy.json");
        let defaults = default_policy_map();
        let mut data = defaults.clone();
        if let Some(saved) = read_json_file(&file).and_then(|v| v.as_object().cloned()) {
            for (k, v) in saved {
                if defaults.contains_key(&k) || k == "updated_at" {
                    data.insert(k, v);
                }
            }
        }
        if !data.contains_key("updated_at") {
            data.insert("updated_at".to_string(), json!(0));
        }
        Self {
            file,
            data: RwLock::new(data),
            dirty,
        }
    }

    pub fn get(&self, key: &str) -> Value {
        let g = self.data.read();
        match g.get(key) {
            Some(v) => v.clone(),
            None => {
                let fallback = default_value(key);
                // Unknown key (typo or missing default): keep returning null, but make it visible.
                if fallback.is_null() {
                    let n = POLICY_MISS.fetch_add(1, Ordering::Relaxed) + 1;
                    eprintln!("mingyue: policy get: unknown key {key:?} (policy_miss={n})");
                }
                fallback
            }
        }
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }

    pub fn get_i64(&self, key: &str) -> i64 {
        let v = self.get(key);
        v.as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .unwrap_or(0)
    }

    pub fn reserved_grids(&self) -> BTreeSet<String> {
        reserved_grids(&|k| self.get(k))
    }

    pub fn warehouse_products(&self) -> std::collections::BTreeMap<String, String> {
        warehouse_products(&|k| self.get(k))
    }

    pub fn update(&self, fields: &Map<String, Value>) -> Map<String, Value> {
        let defaults = default_policy_map();
        let snapshot = {
            let mut g = self.data.write();
            for (k, v) in fields {
                let Some(def_val) = defaults.get(k) else {
                    continue;
                };
                let coerced = match def_val {
                    Value::Bool(_) => Value::Bool(match v {
                        Value::Bool(b) => *b,
                        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
                        Value::String(s) => !s.is_empty() && s != "false" && s != "0",
                        Value::Null => false,
                        _ => true,
                    }),
                    Value::Array(_) => {
                        let text = if let Some(s) = v.as_str() {
                            s.to_string()
                        } else if let Some(arr) = v.as_array() {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        } else {
                            String::new()
                        };
                        let found: BTreeSet<String> = grid_find_re()
                            .find_iter(&text)
                            .map(|m| m.as_str().to_string())
                            .collect();
                        Value::Array(found.into_iter().map(Value::String).collect())
                    }
                    Value::Object(_) => {
                        let mut clean = Map::new();
                        if let Some(obj) = v.as_object() {
                            for (gk, gv) in obj {
                                let kt = gk.trim();
                                let vt = gv
                                    .as_str()
                                    .map(str::trim)
                                    .unwrap_or("")
                                    .to_ascii_uppercase();
                                if !kt.is_empty() && !vt.is_empty() {
                                    clean.insert(kt.to_string(), Value::String(vt));
                                }
                            }
                        }
                        Value::Object(clean)
                    }
                    _ => {
                        let raw_int = v
                            .as_i64()
                            .or_else(|| v.as_f64().map(|f| f as i64))
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                            .unwrap_or(0);
                        let (lo, hi) = int_limits(k);
                        json!(raw_int.clamp(lo, hi))
                    }
                };
                g.insert(k.clone(), coerced);
            }
            g.insert("updated_at".to_string(), json!(now_sec()));
            g.clone()
        };

        if let Ok(payload) = serde_json::to_string_pretty(&Value::Object(snapshot.clone())) {
            let _ = atomic_write_str(&self.file, &payload);
        }
        self.dirty.bump_state();
        snapshot
    }

    pub fn public(&self) -> Value {
        // Clone the map while holding the read lock, then build the Value outside it:
        // serde_json::Value construction (key allocs / enum wrapping) stays off the critical section.
        let cloned = self.data.read().clone();
        Value::Object(cloned)
    }

    pub fn describe(&self, accounts_today: usize, agents_now: usize) -> String {
        // Take one read lock and work off a snapshot; each scalar field is read exactly once
        // into a local (no re-locking, no repeated map lookups/clones below).
        let snap = self.public();
        let get = |key: &str| get_from(&|k: &str| snap.get(k).cloned().unwrap_or(Value::Null), key);
        let get_i64 = |key: &str| {
            let v = get(key);
            v.as_i64()
                .or_else(|| v.as_f64().map(|f| f as i64))
                .unwrap_or(0)
        };
        let auto_accounts = get("auto_accounts").as_bool().unwrap_or(false);
        let accounts_per_day = get_i64("accounts_per_day");
        let account_gap_min = get_i64("account_gap_min");
        let hub_agents = get("hub_agents").as_bool().unwrap_or(false);
        let max_agents = get_i64("max_agents");
        let auto_sleep = get("auto_sleep").as_bool().unwrap_or(false);
        let idle_sleep_min = get_i64("idle_sleep_min");
        let land_sales = get("land_sales").as_bool().unwrap_or(false);
        let autarky = get("autarky").as_bool().unwrap_or(false);
        let min_reserve_coins = get_i64("min_reserve_coins");
        let rubber_sell_only_when_full =
            get("rubber_sell_only_when_full").as_bool().unwrap_or(false);
        let acc = if auto_accounts {
            let per_day = accounts_per_day;
            let cap_txt = if per_day > 0 {
                format!(
                    "（今天还能开 {} 个",
                    (per_day - accounts_today as i64).max(0)
                )
            } else {
                "（数量不限".to_string()
            };
            format!(
                "可以自己开新号，不用等老板批准{cap_txt}，两次注册至少隔 {} 分钟，游戏限流时自动等）",
                account_gap_min
            )
        } else {
            "开新号要老板在看板上点「批准」（propose_new_account 只是提申请）".to_string()
        };

        let ag = if hub_agents {
            let max_ag = max_agents;
            if max_ag > 0 {
                format!("可以自己建 agent（create_agent），有大脑的 agent 最多 {max_ag} 个，现在 {agents_now} 个")
            } else {
                format!("可以自己建 agent（create_agent），数量不限，现在 {agents_now} 个")
            }
        } else {
            "不能自己建 agent（要老板在看板上建）".to_string()
        };

        let sl = if auto_sleep {
            format!(
                "闲置 {} 分钟的醒号会被自动休眠（要它醒着待命，就用 set_intent 写清在等什么，例行程序看到新打算就不会催睡）",
                idle_sleep_min
            )
        } else {
            "不会自动休眠闲置的号：用完记得 sleep".to_string()
        };

        let res_vec: Vec<String> = reserved_grids(&get).into_iter().collect();
        let res = if res_vec.is_empty() {
            "无".to_string()
        } else {
            res_vec.join("、")
        };

        let land = if land_sales {
            format!("可以卖给外人（保留地 {res} 不卖）：先谈好价让买家把钱转给地主，钱到了再用 transfer_grid（写 price）过户")
        } else {
            format!("不许卖给外人（要卖就请老板打开「允许卖地」）；我方号之间可以过户（保留地 {res} 除外）")
        };

        let eco = if autarky {
            format!(
                "【自给自足+公益福利+盈余作物变现模式】原料、口粮、种子、载具道具全部自采自种自造（禁止购买/吃进外人挂单）；\
                 保持作物产出永远大于消耗，并将大于消耗的盈余作物通过 NPC 行商（bid/fulfill）或挂单亭卖单（SELL_GOODS list）/吃求购单（BUY_GOODS fill）卖出变现；\
                 鼓励跑 NPC 行商、低价公益挂野果与基础装备、开放公用工坊/厨房、推进公益地标（LANDMARK）与公开信号中继塔（RELAY_BEACON）网络及公益修路；\
                 【常备熟食预制红线】严禁等有人饿了才现做！厨线与自动补厨须保持全团常备多品熟食充足，外勤岗随身常备口粮，仓库优先保障厨盐与主粮；\
                 严守资金保底红线 {} 币",
                min_reserve_coins
            )
        } else {
            "正常开放市场交易".to_string()
        };

        let wh_cfg = warehouse_products(&get);
        let wh_desc = if wh_cfg.is_empty() {
            "无".to_string()
        } else {
            wh_cfg
                .iter()
                .map(|(gid, prod)| format!("{gid}={prod}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        let rub_rule = if rubber_sell_only_when_full {
            "只有橡胶专仓存满（200/200）才允许出售 RUBBER，未满仓前严禁出售"
        } else {
            "橡胶可自由出售"
        };

        format!("开号：{acc}。建 agent：{ag}。休眠：{sl}。卖地：{land}。经济：{eco}。一产物一仓：{wh_desc}（{rub_rule}）。")
    }
}
