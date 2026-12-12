//! Configuration loader (`mingyue.json` + `mingyue.secrets.json` + `~/.config/mingyue/magpie.json`).
//!
//! Includes light-decoupled `org` metadata (`name`, `hub_title`, `slug_prefix`, `slug_start`,
//! `base_block`, `spawn_block`, `arena_aliases`, `flagship_slugs`) and 100% compatibility with existing user configs.

use crate::util::{home_dir, read_json_file};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const EXPEDITION_VERBS: &[&str] = &[
    "expedition_talk",
    "expedition_deliver_cookie",
    "expedition_craft",
    "expedition_learn_recipe",
    "expedition_start",
    "expedition_step",
    "subuser_train",
    "subuser_ascend",
    "subuser_choose_perks",
    "subuser_dismantle",
    "arena_challenge",
    "arena_accept",
    "arena_cancel",
];

pub fn farm_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "plant",
        "harvest",
        "chop",
        "uproot",
        "discover",
        "propagate",
        "cook",
        "eat",
        "withdraw",
        "deposit",
        "transfer",
        "transfer_grid",
        "gather",
        "repair",
        "fill",
        "list",
        "cancel_listing",
        "bid",
        "fulfill",
        "craft",
        "dismantle",
        "discard",
        "equip",
        "unequip",
        "item_repair",
        "wreck_withdraw",
        "npc_talk",
        "reclaim",
        "reclaim_cancel",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
        "move",
        "pay_tax",
        "settings",
        "grant",
        "exchange",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn shop_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "fill",
        "list",
        "cancel_listing",
        "bid",
        "fulfill",
        "move",
        "eat",
        "cook",
        "withdraw",
        "deposit",
        "repair",
        "craft",
        "dismantle",
        "discard",
        "transfer",
        "transfer_grid",
        "gather",
        "equip",
        "unequip",
        "item_repair",
        "wreck_withdraw",
        "npc_talk",
        "reclaim",
        "reclaim_cancel",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
        "grant",
        "exchange",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn dip_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "dm",
        "forum_post",
        "forum_reply",
        "forum_like",
        "broadcast",
        "list",
        "cancel_listing",
        "bid",
        "fulfill",
        "transfer",
        "transfer_grid",
        "fill",
        "move",
        "withdraw",
        "deposit",
        "eat",
        "discard",
        "equip",
        "unequip",
        "npc_talk",
        "reclaim",
        "reclaim_cancel",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
        "grant",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
        "exchange",
        "repair",
        "craft",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn store_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "withdraw",
        "deposit",
        "transfer",
        "transfer_grid",
        "pay_tax",
        "settings",
        "grant",
        "reclaim",
        "reclaim_cancel",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
        "list",
        "cancel_listing",
        "fill",
        "bid",
        "fulfill",
        "dismantle",
        "discard",
        "equip",
        "unequip",
        "item_repair",
        "wreck_withdraw",
        "npc_talk",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
        "exchange",
        "repair",
        "craft",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["eat", "move", "wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn cook_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "cook",
        "eat",
        "withdraw",
        "deposit",
        "transfer",
        "transfer_grid",
        "bid",
        "fulfill",
        "move",
        "equip",
        "unequip",
        "dismantle",
        "discard",
        "npc_talk",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
        "exchange",
        "repair",
        "craft",
        "reclaim",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn buy_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "fill",
        "list",
        "cancel_listing",
        "bid",
        "fulfill",
        "move",
        "withdraw",
        "deposit",
        "transfer",
        "transfer_grid",
        "dismantle",
        "discard",
        "equip",
        "unequip",
        "item_repair",
        "wreck_withdraw",
        "npc_talk",
        "reclaim",
        "reclaim_cancel",
        "warehouse_upgrade",
        "build",
        "landmark_config",
        "art_create",
        "art_rate",
        "fashion_design",
        "grant",
        "repair",
        "craft",
        "eat",
        "exchange",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn intel_verbs() -> Vec<String> {
    let mut v: Vec<&str> = vec![
        "move",
        "eat",
        "withdraw",
        "deposit",
        "transfer",
        "transfer_grid",
        "exchange",
        "reclaim",
        "warehouse_upgrade",
        "build",
        "discard",
        "equip",
        "unequip",
        "item_repair",
        "npc_talk",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "merchant_exam_start",
        "merchant_exam_verify",
        "skill_start",
        "skill_submit",
        "bid",
        "fulfill",
        "repair",
        "craft",
        "art_rate",
    ];
    v.extend_from_slice(EXPEDITION_VERBS);
    v.extend_from_slice(&["wake", "sleep", "dm"]);
    v.into_iter().map(str::to_string).collect()
}

pub fn ledger_verbs() -> Vec<String> {
    vec![
        "move",
        "eat",
        "withdraw",
        "deposit",
        "transfer",
        "exchange",
        "discard",
        "equip",
        "unequip",
        "gather",
        "gather_start",
        "gather_submit",
        "gather_batch_start",
        "gather_batch_submit",
        "skill_start",
        "skill_submit",
        "art_rate",
        "wake",
        "sleep",
        "dm",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub fn template_verbs(template: &str) -> Vec<String> {
    match template {
        "farm" => farm_verbs(),
        "shop" => shop_verbs(),
        "dip" => dip_verbs(),
        _ => {
            let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            set.extend(farm_verbs());
            set.extend(shop_verbs());
            set.extend(dip_verbs());
            set.into_iter().collect()
        }
    }
}

pub fn default_persona(lane_id: &str) -> &'static str {
    match lane_id {
        "hub" => "冷静的大当家：先看全局再下判断，话少但每句有数；不亲自动手，只派工、协调、拍板；发现两条线能互补就牵线。",
        "farm" => "踏实的老农：惜种如命，算得清每粒种子和每包盐；手里有货会主动告诉掌柜和厨长，他们缺什么就先种什么。",
        "store" => "一丝不苟的仓管：账实相符是命根子，进出都记清；谁要物资先问用途，地税日子记得比谁都牢。",
        "shop" => "精明的掌柜：盯盘快、出手准，只做算得过账的买卖；缺什么货直接找农长、厨长要，看到大单先报中枢。",
        "cook" => "热心的厨长：最见不得有人饿着，挑食规则倒背如流，配餐讲究轮换；原料不够就去找农长和仓管。",
        "buy" => "抠门的采购：货比三家，不给 max_price 绝不下单，路费算到个位数；买回来的东西第一时间交给要的人。",
        "dip" => "圆滑的外交官：说话客气、守信用，先打听再报价；对外承诺前先问中枢；论坛和私聊里的消息第一时间转给相关的线。",
        "intel" => "眼尖嘴快的探子：哪里来了行商、谁在抛货、论坛上谁在吆喝，第一时间整理成三句话的简报发出去。",
        "ledger" => "铁面的总账：只认回执和账本流水，谁超支、哪条路线亏钱就点名；每天收工给中枢一份收支表。",
        _ => "",
    }
}

/// Default configuration tree (clean generic open-source `org` + built-in lane roles).
pub fn defaults_json() -> Value {
    json!({
        "mode": "observe",
        "town": {
            "base_url": "https://whaletown.gerdor.top"
        },
        "org": {
            "name": "星港商会",
            "hub_title": "星港中枢",
            "slug_prefix": "wt",
            "slug_start": 1,
            "base_block": "3,3",
            "spawn_block": "3,3",
            "arena_aliases": []
        },
        "llm": {
            "base_url": "https://api.deepseek.com",
            "model": "deepseek-chat",
            "api_key_env": "DEEPSEEK_API_KEY",
            "api_key": "",
            "temperature": 0.2,
            "max_tokens": 8000,
            "reasoning_effort": "none",
            "timeout_sec": 180,
            "max_tool_rounds": 8
        },
        "lanes": [
            {
                "id": "hub",
                "name": "中枢",
                "color": "#e8b04a",
                "brain": true,
                "cadence_min": 30,
                "residents": [],
                "verbs": [],
                "daily_coins": 0,
                "duty": "集团大脑：看盘、裁决、派工。读全队状态与盘口，给各线定重点（set_lane_focus），调编制（assign_resident），牵线让各线互相协助（send_message），设目标（set_goal），需要时申请开新号（propose_new_account）。中枢自己不下工单。全员都睡着时没人看得到盘口：先安排哨兵（让情报线叫醒一个在 3,3 的号），再按盘口派活。"
            },
            {
                "id": "farm",
                "name": "农长",
                "color": "#6abe30",
                "brain": true,
                "cadence_min": 20,
                "residents": [],
                "verbs": farm_verbs(),
                "daily_coins": 1000,
                "duty": "基地农事：播种（种子≥2 才种）、扩繁、收获进仓；种什么要先问掌柜/厨长缺什么。"
            },
            {
                "id": "store",
                "name": "仓管",
                "color": "#8d6e4f",
                "brain": true,
                "cadence_min": 45,
                "residents": [],
                "verbs": store_verbs(),
                "daily_coins": 5000,
                "duty": "管仓库与地产：基地仓库进出、给各线调拨物资、地税缴纳、地块授权、3,3 个人储物柜清柜。auto_pay_land_tax 必须保持关闭。"
            },
            {
                "id": "shop",
                "name": "掌柜",
                "color": "#f2a33a",
                "brain": true,
                "cadence_min": 15,
                "residents": [],
                "verbs": shop_verbs(),
                "daily_coins": 5000,
                "duty": "3,3 熟食柜台与挂单亭：成交非定向求购、挂熟食卖单、接本区商人单；运货前先算路费。"
            },
            {
                "id": "cook",
                "name": "厨长",
                "color": "#e8574a",
                "brain": true,
                "cadence_min": 30,
                "residents": [],
                "verbs": cook_verbs(),
                "daily_coins": 500,
                "duty": "做饭与配餐：用仓库原料做 T1 料理，按挑食规则给全队轮换配餐，谁快饿了就给谁送饭；缺原料找农长。"
            },
            {
                "id": "buy",
                "name": "采购",
                "color": "#3aa6a0",
                "brain": true,
                "cadence_min": 60,
                "residents": [],
                "verbs": buy_verbs(),
                "daily_coins": 3000,
                "duty": "进货与跑腿：买主粮种子、盐等短缺物资（必须过核算卡、给 max_price），在区块间运货。"
            },
            {
                "id": "dip",
                "name": "外交",
                "color": "#5aa9e6",
                "brain": true,
                "cadence_min": 60,
                "residents": [],
                "verbs": dip_verbs(),
                "daily_coins": 200,
                "duty": "对外：私聊谈判、读论坛，把外部消息转给相关的线。"
            },
            {
                "id": "intel",
                "name": "情报",
                "color": "#9c6ade",
                "brain": true,
                "cadence_min": 40,
                "residents": [],
                "verbs": intel_verbs(),
                "daily_coins": 100,
                "duty": "打探：盯各区块盘口、行商、论坛与对手动向，整理成简报发给中枢和相关的线；只看不买卖。全队至少要有 1 个号醒着在 3,3 当哨兵，饱食低于 200 就让它吃完再值守，没人要看盘时才让它睡。"
            },
            {
                "id": "ledger",
                "name": "总账",
                "color": "#c9b037",
                "brain": true,
                "cadence_min": 120,
                "residents": [],
                "verbs": ledger_verbs(),
                "daily_coins": 0,
                "duty": "记账：对照资产与工单回执核算收支、各线花费，提醒超支和亏本的路线，每天给中枢一份账；不下买卖单。"
            },
            {
                "id": "park",
                "name": "停放",
                "color": "#8a8f98",
                "brain": false,
                "cadence_min": 0,
                "residents": ["*"],
                "verbs": [],
                "daily_coins": 0,
                "duty": "深睡/停放的号：不投入、不唤醒。休眠不耗饱食，停放成本为 0。"
            }
        ],
        "routines": {
            "sweep_awake_sec": 90,
            "sweep_sleeping_sec": 1800,
            "sweep_gap_sec": 0.4,
            "hunger": { "enabled": true, "eat_below": 150 },
            "harvest": { "enabled": true, "target_grid": {} },
            "orchard": {
                "enabled": true,
                "blocks": ["3,0", "3,2", "3,5", "2,6"],
                "min_deposit": 8,
                "shuttle_32_to_starter": false
            },
            "tax": { "enabled": true, "warn_hours": 8 },
            "market": { "enabled": true, "poll_sec": 60 }
        },
        "dashboard": {
            "host": "127.0.0.1",
            "port": 8787,
            "open_browser": true,
            "gzip": true
        }
    })
}

/// Built-in offline `--demo` sandbox configuration assigning the 8 mock residents (`mfarm`..`mledger`).
pub fn demo_defaults_json() -> Value {
    let mut cfg = defaults_json();
    cfg["org"] = json!({
        "name": "溟月集团",
        "hub_title": "溟月中枢",
        "slug_prefix": "m",
        "slug_start": 1,
        "base_block": "6,4",
        "spawn_block": "3,3",
        "arena_aliases": ["溟月集团"]
    });
    let demo_map = [
        ("farm", "mfarm"),
        ("store", "mbank"),
        ("shop", "mshop"),
        ("cook", "mcook"),
        ("buy", "mbuy"),
        ("dip", "mdip"),
        ("intel", "mintel"),
        ("ledger", "mledger"),
    ];
    if let Some(lanes) = cfg.get_mut("lanes").and_then(Value::as_array_mut) {
        for ln in lanes {
            if let Some(lid) = ln.get("id").and_then(Value::as_str) {
                if let Some((_, slug)) = demo_map.iter().find(|(k, _)| *k == lid) {
                    ln["residents"] = json!([slug]);
                }
            }
        }
    }
    if let Some(lanes) = cfg.get_mut("lanes").and_then(Value::as_array_mut) {
        for ln in lanes {
            if let Some(lobj) = ln.as_object_mut() {
                let lid = lobj.get("id").and_then(Value::as_str).unwrap_or("");
                lobj.insert(
                    "persona".to_string(),
                    Value::String(default_persona(lid).to_string()),
                );
            }
        }
    }
    cfg
}

/// Default path for `~/.config/mingyue/magpie.json` (or `MINGYUE_MAGPIE_FILE`).
pub fn default_magpie_file() -> PathBuf {
    if let Some(p) = std::env::var_os("MINGYUE_MAGPIE_FILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir()
        .join(".config")
        .join("mingyue")
        .join("magpie.json")
}

/// Deep-merge `over` onto `base`, skipping `_`-prefixed comment keys in `over`.
pub fn merge_config(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b_map), Value::Object(o_map)) => {
            let mut out = b_map.clone();
            for (k, v) in o_map {
                if k.starts_with('_') {
                    continue;
                }
                if let Some(existing) = out.get(k) {
                    if existing.is_object() && v.is_object() {
                        out.insert(k.clone(), merge_config(existing, v));
                        continue;
                    }
                }
                out.insert(k.clone(), v.clone());
            }
            Value::Object(out)
        }
        (_, o) => o.clone(),
    }
}

/// Load `DEFAULTS` -> `mingyue.json` -> `mingyue.secrets.json` -> environment `api_key_env`,
/// populate default personas, and validate.
pub fn load_config(config_file: &Path, secrets_file: &Path) -> Result<Value, String> {
    let user_cfg = read_json_file(config_file).unwrap_or_else(|| json!({}));
    let mut cfg = merge_config(&defaults_json(), &user_cfg);

    if let Some(sec) = read_json_file(secrets_file) {
        if let Some(sec_llm) = sec.get("llm") {
            let merged_llm = merge_config(cfg.get("llm").unwrap_or(&json!({})), sec_llm);
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("llm".to_string(), merged_llm);
            }
        }
    }

    if let Some(llm_obj) = cfg.get_mut("llm").and_then(Value::as_object_mut) {
        let key_empty = llm_obj
            .get("api_key")
            .and_then(Value::as_str)
            .map_or(true, |s| s.trim().is_empty());
        if key_empty {
            let env_name = llm_obj
                .get("api_key_env")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !env_name.is_empty() {
                let val = std::env::var(env_name).unwrap_or_default();
                llm_obj.insert("api_key".to_string(), Value::String(val));
            }
        }
    }

    if let Some(lanes) = cfg.get_mut("lanes").and_then(Value::as_array_mut) {
        for ln in lanes {
            if let Some(lobj) = ln.as_object_mut() {
                let has_persona = lobj
                    .get("persona")
                    .and_then(Value::as_str)
                    .map_or(false, |s| !s.is_empty());
                if !has_persona {
                    let lid = lobj.get("id").and_then(Value::as_str).unwrap_or("");
                    lobj.insert(
                        "persona".to_string(),
                        Value::String(default_persona(lid).to_string()),
                    );
                }
            }
        }
    }

    validate_config(&cfg)?;
    Ok(cfg)
}

pub fn validate_config(cfg: &Value) -> Result<(), String> {
    let mode = cfg.get("mode").and_then(Value::as_str).unwrap_or("");
    if mode != "observe" && mode != "live" {
        return Err("mode 只能是 observe 或 live".to_string());
    }
    let Some(lanes) = cfg.get("lanes").and_then(Value::as_array) else {
        return Err("lanes 必须是列表".to_string());
    };
    let mut ids = HashSet::new();
    let mut stars = 0usize;
    for ln in lanes {
        let Some(id) = ln.get("id").and_then(Value::as_str) else {
            return Err("lanes 缺少 id".to_string());
        };
        if !ids.insert(id.to_string()) {
            return Err("lanes 里有重复 id".to_string());
        }
        if let Some(res) = ln.get("residents").and_then(Value::as_array) {
            if res.iter().any(|x| x.as_str() == Some("*")) {
                stars += 1;
            }
        }
    }
    if stars > 1 {
        return Err("只能有一条线用 * 接收未分配的号".to_string());
    }
    Ok(())
}

/// Generate initial `mingyue.json` on first run if absent.
pub fn write_example_config(path: &Path) -> bool {
    if path.exists() {
        return false;
    }
    let defs = defaults_json();
    let mut llm_clean = defs
        .get("llm")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    llm_clean.remove("api_key");
    let doc = json!({
        "_说明": "mode: observe=工单只演练不执行 / live=真执行。lanes: 每条线管哪些号、能用哪些动词、每天最多花多少币。改完重启 mingyue 生效。API key 放 mingyue.secrets.json。",
        "mode": defs["mode"],
        "org": defs["org"],
        "llm": Value::Object(llm_clean),
        "lanes": defs["lanes"],
        "routines": defs["routines"],
        "dashboard": defs["dashboard"]
    });
    if let Ok(txt) = serde_json::to_string_pretty(&doc) {
        return fs::write(path, txt).is_ok();
    }
    false
}

/// Resolve which lane owns `slug` given `lanes` array and `overrides` (`assignments.json`).
pub fn lane_of(lanes: &[Value], slug: &str, overrides: &BTreeMap<String, String>) -> String {
    if let Some(ov) = overrides.get(slug) {
        return ov.clone();
    }
    for ln in lanes {
        if let Some(res) = ln.get("residents").and_then(Value::as_array) {
            if res.iter().any(|x| x.as_str() == Some(slug)) {
                if let Some(id) = ln.get("id").and_then(Value::as_str) {
                    return id.to_string();
                }
            }
        }
    }
    for ln in lanes {
        if let Some(res) = ln.get("residents").and_then(Value::as_array) {
            if res.iter().any(|x| x.as_str() == Some("*")) {
                if let Some(id) = ln.get("id").and_then(Value::as_str) {
                    return id.to_string();
                }
            }
        }
    }
    lanes
        .last()
        .and_then(|ln| ln.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("park")
        .to_string()
}

/// Parsed Magpie gateway overlay from `~/.config/mingyue/magpie.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct MagpieOverlay {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub models: Vec<MagpieModelInfo>,
    pub via: String,
    pub lanes: BTreeMap<String, MagpieLaneChoice>,
    pub default_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MagpieModelInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MagpieLaneChoice {
    pub model: Option<String>,
    pub effort: Option<String>,
}

const VALID_EFFORTS: &[&str] = &["none", "low", "medium", "high", "max"];

/// Read `~/.config/mingyue/magpie.json`; returns `Some(...)` only when `base_url`, `api_key`, and `model` are all non-empty.
pub fn read_magpie(path: Option<&Path>) -> Option<MagpieOverlay> {
    let p = path?;
    let data = read_json_file(p)?;
    let obj = data.as_object()?;
    let llm = obj.get("llm")?.as_object()?;
    let base_url = llm.get("base_url")?.as_str()?.trim().to_string();
    let api_key = llm.get("api_key")?.as_str()?.trim().to_string();
    let model = llm.get("model")?.as_str()?.trim().to_string();
    if base_url.is_empty() || api_key.is_empty() || model.is_empty() {
        return None;
    }

    let mut models = Vec::new();
    if let Some(arr) = llm.get("models").and_then(Value::as_array) {
        for m in arr {
            if let Some(mo) = m.as_object() {
                if let Some(id) = mo.get("id").and_then(Value::as_str) {
                    let name = mo
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(id);
                    models.push(MagpieModelInfo {
                        id: id.to_string(),
                        name: name.to_string(),
                    });
                }
            }
        }
    }

    let mut lanes = BTreeMap::new();
    if let Some(lanes_obj) = obj.get("lanes").and_then(Value::as_object) {
        for (k, v) in lanes_obj {
            let Some(vo) = v.as_object() else { continue };
            let m = vo
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "default")
                .map(str::to_string);
            let e = vo
                .get("effort")
                .and_then(Value::as_str)
                .filter(|s| VALID_EFFORTS.contains(s))
                .map(str::to_string);
            if m.is_some() || e.is_some() {
                lanes.insert(
                    k.clone(),
                    MagpieLaneChoice {
                        model: m,
                        effort: e,
                    },
                );
            }
        }
    }

    let default_effort = obj
        .get("defaults")
        .and_then(Value::as_object)
        .and_then(|d| d.get("effort"))
        .and_then(Value::as_str)
        .filter(|s| VALID_EFFORTS.contains(s))
        .map(str::to_string);

    let overlay = MagpieOverlay {
        base_url,
        api_key,
        model,
        models,
        via: "magpie".to_string(),
        lanes,
        default_effort,
    };
    // `eprintln!` (not `tracing`) because no tracing subscriber is installed in this workspace.
    // Each field logs which layer wins: the `magpie.json` overlay shadows the `mingyue.json`
    // `llm` section, so the winning layer is always "magpie" here; the losing layer is noted too.
    // The key is never printed in full -- only a short prefix plus its length.
    eprintln!(
        "mingyue: llm.base_url: layer=magpie (shadows mingyue.json llm) value={}",
        overlay.base_url
    );
    eprintln!(
        "mingyue: llm.api_key: layer=magpie (shadows mingyue.json llm) value={}",
        mask_api_key(&overlay.api_key)
    );
    eprintln!(
        "mingyue: llm.model: layer=magpie (shadows mingyue.json llm) value={}",
        overlay.model
    );
    Some(overlay)
}

/// Short, non-reversible fingerprint of an API key for logs: first 4 chars + length.
fn mask_api_key(key: &str) -> String {
    let prefix: String = key.chars().take(4).collect();
    format!("{prefix}…(len={})", key.chars().count())
}

/// The three keys [`read_magpie`] requires before it accepts an overlay as usable.
const MAGPIE_REQUIRED_KEYS: [&str; 3] = ["base_url", "api_key", "model"];

/// `true` when `path` parses as an object whose `llm` carries all three required keys.
fn magpie_has_required_keys(path: &Path) -> bool {
    read_json_file(path)
        .as_ref()
        .and_then(|d| d.get("llm"))
        .map_or(false, |llm| {
            MAGPIE_REQUIRED_KEYS.iter().all(|k| llm.get(*k).is_some())
        })
}

/// Ensure `~/.config/mingyue/magpie.json` exists so Magpie lists Mingyue on its Agents page.
///
/// Called from `MingyueApp::start` before `spawn_scheduler`, so the file is on disk before the
/// 3s hot-reload poller (`brain.rs`) takes its first `(mtime, len)` signature. A missing file is
/// written atomically (temp file + `rename`, falling back to a plain write) and then re-read to
/// verify the `llm` section carries `base_url` / `api_key` / `model`. An existing file that
/// already has all three keys is never rewritten, so user edits are preserved.
pub fn ensure_magpie_file(path: Option<&Path>) {
    let Some(p) = path else { return };
    if p.exists() {
        if magpie_has_required_keys(p) {
            return;
        }
        eprintln!(
            "mingyue: magpie config {} is missing llm.{}, leaving it untouched",
            p.display(),
            MAGPIE_REQUIRED_KEYS.join("/llm.")
        );
        return;
    }
    let doc = json!({
        "llm": {
            "base_url": "",
            "api_key": "",
            "model": "",
        },
    });
    let Ok(txt) = serde_json::to_string_pretty(&doc) else {
        return;
    };
    if let Err(e) = wt_wo::atomic_write_str(p, &txt) {
        eprintln!(
            "mingyue: failed to create magpie config {}: {e}",
            p.display()
        );
        return;
    }
    if !magpie_has_required_keys(p) {
        eprintln!(
            "mingyue: magpie config {} created but llm keys did not verify",
            p.display()
        );
    }
}

/// Extract `org` dictionary from loaded config.
pub fn org_map(cfg: &Value) -> Map<String, Value> {
    cfg.get("org")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}
