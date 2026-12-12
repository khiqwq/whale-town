//! Boss authorization policy (`state/mingyue/policy.json`).

use crate::util::{now_sec, read_json_file, DirtyTracker};
use parking_lot::RwLock;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use wt_wo::atomic_write_str;

fn grid_find_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Z]:\d,\d:\d{1,2},\d{1,2}").expect("valid grid regex"))
}

/// Strict whole-string check for a grid id (`"X:0,0:1,1"`), used to drop dirty entries on load.
/// Unlike `grid_find_re` (a substring search for the free-text settings field) this must match
/// the entire value.
fn is_grid_id(s: &str) -> bool {
    fn nums(part: &str) -> bool {
        let mut it = part.split(',');
        match (it.next(), it.next(), it.next()) {
            (Some(a), Some(b), None) => {
                !a.is_empty()
                    && !b.is_empty()
                    && a.len() <= 3
                    && b.len() <= 3
                    && a.bytes().all(|c| c.is_ascii_digit())
                    && b.bytes().all(|c| c.is_ascii_digit())
            }
            _ => false,
        }
    }
    let mut it = s.split(':');
    match (it.next(), it.next(), it.next(), it.next()) {
        (Some(w), Some(b), Some(l), None) => {
            let mut wb = w.bytes();
            matches!(wb.next(), Some(c) if c.is_ascii_uppercase())
                && wb.next().is_none()
                && nums(b)
                && nums(l)
        }
        _ => false,
    }
}

/// 默认策略表的只读缓存；`default_policy_map()` 每次调用返回其克隆。
fn default_policy_cache() -> &'static Map<String, Value> {
    static CACHE: OnceLock<Map<String, Value>> = OnceLock::new();
    CACHE.get_or_init(build_default_policy_map)
}

pub fn default_policy_map() -> Map<String, Value> {
    default_policy_cache().clone()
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

impl Policy {
    pub fn new(state_dir: &Path, dirty: Arc<DirtyTracker>) -> Self {
        let file = state_dir.join("policy.json");
        let defaults = default_policy_map();
        let mut data = defaults.clone();
        if let Some(saved) = read_json_file(&file).and_then(|v| v.as_object().cloned()) {
            for (k, v) in saved {
                if k == "reserved_grids" {
                    // Never carry dirty entries from disk: a non-array, a non-string element, an
                    // empty/blank string or a malformed grid id would poison every `contains` check
                    // (`engine.rs` land-sale guard, `routines.rs`, `tools.rs`) after a restart.
                    let Some(arr) = v.as_array() else { continue };
                    let clean: Vec<Value> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .filter(|s| is_grid_id(s))
                        .map(|s| Value::String(s.to_string()))
                        .collect();
                    data.insert(k, Value::Array(clean));
                } else if defaults.contains_key(&k) {
                    let v = if matches!(defaults.get(&k), Some(Value::Number(_))) {
                        // An out-of-range int on disk (e.g. `account_gap_min: 0` or a negative
                        // value) would mean "no backpressure"; `update()` already clamps, so fall
                        // back to the default here too instead of trusting the file.
                        let raw = v
                            .as_i64()
                            .or_else(|| v.as_f64().map(|f| f as i64))
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
                        match raw {
                            Some(n) => {
                                let (lo, hi) = int_limits(&k);
                                json!(n.clamp(lo, hi))
                            }
                            None => defaults.get(&k).cloned().unwrap_or(Value::Null),
                        }
                    } else {
                        v
                    };
                    data.insert(k, v);
                } else if k == "updated_at" {
                    // Only accept an integer timestamp; a corrupted value must not be carried over.
                    if v.as_i64().is_some() {
                        data.insert(k, v);
                    }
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
        g.get(key)
            .cloned()
            .unwrap_or_else(|| {
                default_policy_cache()
                    .get(key)
                    .cloned()
                    .unwrap_or(Value::Null)
            })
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
        self.get("reserved_grids")
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn warehouse_products(&self) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        if let Some(obj) = self.get("warehouse_products").as_object() {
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
        Value::Object(self.data.read().clone())
    }

    pub fn describe(&self, accounts_today: usize, agents_now: usize) -> String {
        // 一次读锁取快照，避免并发 update 时读到撕裂的配置（bool 与 int 不一致）。
        let snap = self.data.read().clone();
        let snap_bool = |k: &str| snap.get(k).and_then(Value::as_bool).unwrap_or(false);
        let snap_i64 = |k: &str| {
            snap.get(k)
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                .unwrap_or(0)
        };
        let acc = if snap_bool("auto_accounts") {
            let per_day = snap_i64("accounts_per_day");
            let cap_txt = if per_day > 0 {
                format!(
                    "（今天还能开 {} 个",
                    per_day.saturating_sub(accounts_today as i64).max(0)
                )
            } else {
                "（数量不限".to_string()
            };
            format!(
                "可以自己开新号，不用等老板批准{cap_txt}，两次注册至少隔 {} 分钟，游戏限流时自动等）",
                snap_i64("account_gap_min")
            )
        } else {
            "开新号要老板在看板上点「批准」（propose_new_account 只是提申请）".to_string()
        };

        let ag = if snap_bool("hub_agents") {
            let max_ag = snap_i64("max_agents");
            if max_ag > 0 {
                format!("可以自己建 agent（create_agent），有大脑的 agent 最多 {max_ag} 个，现在 {agents_now} 个")
            } else {
                format!("可以自己建 agent（create_agent），数量不限，现在 {agents_now} 个")
            }
        } else {
            "不能自己建 agent（要老板在看板上建）".to_string()
        };

        let sl = if snap_bool("auto_sleep") {
            format!(
                "闲置 {} 分钟的醒号会被自动休眠（要它醒着待命，就用 set_intent 写清在等什么，例行程序看到新打算就不会催睡）",
                snap_i64("idle_sleep_min")
            )
        } else {
            "不会自动休眠闲置的号：用完记得 sleep".to_string()
        };

        let res_vec: Vec<String> = snap
            .get("reserved_grids")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let res = if res_vec.is_empty() {
            "无".to_string()
        } else {
            res_vec.join("、")
        };

        let land = if snap_bool("land_sales") {
            format!("可以卖给外人（保留地 {res} 不卖）：先谈好价让买家把钱转给地主，钱到了再用 transfer_grid（写 price）过户")
        } else {
            format!("不许卖给外人（要卖就请老板打开「允许卖地」）；我方号之间可以过户（保留地 {res} 除外）")
        };

        let eco = if snap_bool("autarky") {
            format!(
                "【自给自足+公益福利+盈余作物变现模式】原料、口粮、种子、载具道具全部自采自种自造（禁止购买/吃进外人挂单）；\
                 保持作物产出永远大于消耗，并将大于消耗的盈余作物通过 NPC 行商（bid/fulfill）或挂单亭卖单（SELL_GOODS list）/吃求购单（BUY_GOODS fill）卖出变现；\
                 鼓励跑 NPC 行商、低价公益挂野果与基础装备、开放公用工坊/厨房、推进公益地标（LANDMARK）与公开信号中继塔（RELAY_BEACON）网络及公益修路；\
                 【常备熟食预制红线】严禁等有人饿了才现做！厨线与自动补厨须保持全团常备多品熟食充足，外勤岗随身常备口粮，仓库优先保障厨盐与主粮；\
                 严守资金保底红线 {} 币",
                snap_i64("min_reserve_coins")
            )
        } else {
            "正常开放市场交易".to_string()
        };

        let mut wh_cfg: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        if let Some(obj) = snap.get("warehouse_products").and_then(Value::as_object) {
            for (k, v) in obj {
                let kt = k.trim();
                let vt = v.as_str().map(str::trim).unwrap_or("").to_ascii_uppercase();
                if !kt.is_empty() && !vt.is_empty() {
                    wh_cfg.insert(kt.to_string(), vt);
                }
            }
        }
        let wh_desc = if wh_cfg.is_empty() {
            "无".to_string()
        } else {
            wh_cfg
                .iter()
                .map(|(gid, prod)| format!("{gid}={prod}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        let rub_rule = if snap_bool("rubber_sell_only_when_full") {
            "只有橡胶专仓存满（200/200）才允许出售 RUBBER，未满仓前严禁出售"
        } else {
            "橡胶可自由出售"
        };

        format!("开号：{acc}。建 agent：{ag}。休眠：{sl}。卖地：{land}。经济：{eco}。一产物一仓：{wh_desc}（{rub_rule}）。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn write_policy(contents: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wt-policy-{}-{}", std::process::id(), now_sec()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("policy.json"), contents).expect("write policy.json");
        dir
    }

    #[test]
    fn new_keeps_integer_updated_at() {
        let dir = write_policy(r#"{"updated_at": 1700000000, "max_agents": 7}"#);
        let p = Policy::new(&dir, Arc::new(DirtyTracker::new()));
        assert_eq!(p.get("updated_at").as_i64(), Some(1700000000));
        assert_eq!(p.get_i64("max_agents"), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_filters_dirty_reserved_grids() {
        let dir = write_policy(
            r#"{"reserved_grids": ["A:0,0:1,1", "", "  ", "garbage", "A:0,0", "a:0,0:1,1", 42, null, " A:2,3:4,5 "]}"#,
        );
        let p = Policy::new(&dir, Arc::new(DirtyTracker::new()));
        let got: Vec<String> = p.reserved_grids().into_iter().collect();
        assert_eq!(got, vec!["A:0,0:1,1".to_string(), "A:2,3:4,5".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);

        // A non-array value falls back to the empty default instead of being carried over.
        let dir = write_policy(r#"{"reserved_grids": "A:0,0:1,1"}"#);
        let p = Policy::new(&dir, Arc::new(DirtyTracker::new()));
        assert!(p.reserved_grids().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_clamps_out_of_range_ints() {
        let dir = write_policy(
            r#"{"account_gap_min": 0, "max_agents": -3, "accounts_per_day": 99999, "idle_sleep_min": "abc"}"#,
        );
        let p = Policy::new(&dir, Arc::new(DirtyTracker::new()));
        assert_eq!(p.get_i64("account_gap_min"), 5);
        assert_eq!(p.get_i64("max_agents"), 0);
        assert_eq!(p.get_i64("accounts_per_day"), 500);
        assert_eq!(p.get_i64("idle_sleep_min"), 25);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_drops_non_integer_updated_at() {
        for bad in [r#""yesterday""#, "1.5", "true", "null", "[1]"] {
            let dir = write_policy(&format!(r#"{{"updated_at": {bad}, "max_agents": 7}}"#));
            let p = Policy::new(&dir, Arc::new(DirtyTracker::new()));
            assert_eq!(p.get("updated_at").as_i64(), Some(0), "bad={bad}");
            assert_eq!(p.get_i64("max_agents"), 7, "bad={bad}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
