//! Team collaboration layer: internal comms (`comms.jsonl`, 5MB rotation),
//! per-lane trigger switches, and safe AST-evaluated goal conditions (`goals.json`).

use crate::bus::Bus;
use crate::roster::Roster;
use crate::util::{now_sec, read_json_file, read_tail_jsonl, DirtyTracker};
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wt_wo::atomic_write_str;

pub const TRIGGERS: &[&str] = &[
    "heartbeat",
    "message",
    "dm",
    "forum",
    "market",
    "merchant",
    "alert",
    "wo_failed",
    "notice",
    "goal",
];

pub fn trigger_label(name: &str) -> &'static str {
    match name {
        "heartbeat" => "定时心跳",
        "message" => "内线消息",
        "dm" => "私聊/收件箱",
        "forum" => "论坛新帖",
        "market" => "新求购",
        "merchant" => "新行商",
        "alert" => "告警",
        "wo_failed" => "工单失败",
        "notice" => "官方通知",
        "goal" => "目标达成",
        _ => "触发",
    }
}

pub fn trigger_names_json() -> Vec<Value> {
    TRIGGERS
        .iter()
        .map(|t| json!({"id": t, "label": trigger_label(t)}))
        .collect()
}

pub fn default_triggers(lane_id: &str) -> BTreeMap<String, bool> {
    let active: &[&str] = match lane_id {
        "hub" => &["heartbeat", "message", "notice", "goal", "alert"],
        "farm" | "shop" => &[
            "heartbeat",
            "message",
            "dm",
            "market",
            "merchant",
            "alert",
            "wo_failed",
            "goal",
        ],
        "dip" => &[
            "heartbeat",
            "message",
            "dm",
            "forum",
            "alert",
            "wo_failed",
            "goal",
        ],
        "store" | "cook" => &["heartbeat", "message", "dm", "alert", "wo_failed", "goal"],
        "buy" => &[
            "heartbeat",
            "message",
            "market",
            "merchant",
            "alert",
            "wo_failed",
            "goal",
        ],
        "intel" => &[
            "heartbeat",
            "message",
            "forum",
            "market",
            "merchant",
            "notice",
        ],
        "ledger" => &["heartbeat", "message", "goal", "wo_failed"],
        "park" => &[],
        _ => &["heartbeat", "message", "dm", "alert", "wo_failed", "goal"],
    };
    TRIGGERS
        .iter()
        .map(|t| ((*t).to_string(), active.contains(t)))
        .collect()
}

const MAX_SENT_PER_HOUR: usize = 12;
const MAX_HUB_SENT_PER_HOUR: usize = 36;
const MAX_POSSESSED_SENT_PER_HOUR: usize = 60;
const MAX_CHAIN: i64 = 4;
const COMMS_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
/// `Team::fire` 的延迟上限：超过则拒绝入队（`MINGYUE_TRIGGER_MAX_DELAY_SEC` 可覆盖）。
const MAX_TRIGGER_DELAY_SEC: f64 = 3600.0;
/// 同一 (lane, trigger) 在该窗口内只允许入队一次（`MINGYUE_TRIGGER_DEDUPE_SEC` 可覆盖）。
const TRIGGER_DEDUPE_SEC: f64 = 30.0;

fn env_sec(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(default)
}

pub type PokeCallback = Arc<dyn Fn(&str, &str, f64) + Send + Sync>;
pub type IsPossessedCallback = Arc<dyn Fn(&str) -> bool + Send + Sync>;

struct TeamInner {
    messages: VecDeque<Value>,
    read_upto: BTreeMap<String, u64>,
    sent_log: BTreeMap<String, VecDeque<f64>>,
    next_id: u64,
    goals: Vec<Value>,
    poke: Option<PokeCallback>,
    is_possessed: Option<IsPossessedCallback>,
}

pub struct Team {
    msg_file: PathBuf,
    goal_file: PathBuf,
    bus: Arc<Bus>,
    roster: Arc<Roster>,
    dirty: Arc<DirtyTracker>,
    inner: RwLock<TeamInner>,
    /// 去重窗口：(lane, trigger) -> 上次入队时刻（`now_sec`）。
    fire_seen: RwLock<BTreeMap<(String, String), f64>>,
}

impl Team {
    pub fn new(
        state_dir: &Path,
        bus: Arc<Bus>,
        roster: Arc<Roster>,
        dirty: Arc<DirtyTracker>,
    ) -> Self {
        let msg_file = state_dir.join("comms.jsonl");
        let goal_file = state_dir.join("goals.json");
        let mut messages = VecDeque::with_capacity(600);
        let mut top_id = 0u64;

        if msg_file.exists() {
            for m in read_tail_jsonl(&msg_file, 1024 * 1024, 600) {
                if let Some(id) = m.get("id").and_then(Value::as_u64) {
                    top_id = top_id.max(id);
                }
                if messages.len() >= 600 {
                    messages.pop_front();
                }
                messages.push_back(m);
            }
        }

        let mut read_upto = BTreeMap::new();
        if top_id > 0 {
            for lid in roster.lane_ids() {
                read_upto.insert(lid, top_id);
            }
        }

        let goals = read_json_file(&goal_file)
            .and_then(|v| v.get("goals").cloned())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();

        Self {
            msg_file,
            goal_file,
            bus,
            roster,
            dirty,
            inner: RwLock::new(TeamInner {
                messages,
                read_upto,
                sent_log: BTreeMap::new(),
                next_id: top_id + 1,
                goals,
                poke: None,
                is_possessed: None,
            }),
            fire_seen: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn set_poke(&self, poke: PokeCallback) {
        self.inner.write().poke = Some(poke);
    }

    pub fn set_is_possessed(&self, cb: IsPossessedCallback) {
        self.inner.write().is_possessed = Some(cb);
    }

    pub fn triggers(&self, lane: &str) -> BTreeMap<String, bool> {
        let Some(ln) = self.roster.lane_clone(lane) else {
            return TRIGGERS.iter().map(|t| ((*t).to_string(), false)).collect();
        };
        let has_brain = ln.get("brain").and_then(Value::as_bool).unwrap_or(false);
        if !has_brain {
            return TRIGGERS.iter().map(|t| ((*t).to_string(), false)).collect();
        }
        let mut out = default_triggers(lane);
        if let Some(tr_obj) = ln.get("triggers").and_then(Value::as_object) {
            for (k, v) in tr_obj {
                if TRIGGERS.contains(&k.as_str()) {
                    out.insert(k.clone(), v.as_bool().unwrap_or(false));
                }
            }
        }
        out
    }

    pub fn enabled(&self, lane: &str, trigger_name: &str) -> bool {
        self.triggers(lane)
            .get(trigger_name)
            .copied()
            .unwrap_or(false)
    }

    pub fn fire(
        &self,
        name: &str,
        lane: Option<&str>,
        reason: &str,
        delay: f64,
        slug: Option<&str>,
    ) -> bool {
        let Some(lid) = lane else { return false };
        if !self.enabled(lid, name) {
            return false;
        }
        // 延迟上限：拒绝明显异常/过长的延迟，避免把 lane 排到遥远的未来。
        let max_delay = env_sec("MINGYUE_TRIGGER_MAX_DELAY_SEC", MAX_TRIGGER_DELAY_SEC);
        if !delay.is_finite() || delay < 0.0 || delay > max_delay {
            self.bus.emit(
                "alert",
                format!(
                    "⛔ {name} → 「{}」延迟 {delay}s 超出上限 {max_delay}s，已拒绝入队",
                    self.roster.lane_name(lid)
                ),
                Some(lid),
                Some("trigger"),
                slug,
                Some(json!({"trigger": name, "rejected": "delay_too_large"})),
            );
            return false;
        }
        // 去重背压：同一 (lane, trigger) 在窗口内重复触发直接拒绝，防止风暴刷屏。
        let dedupe = env_sec("MINGYUE_TRIGGER_DEDUPE_SEC", TRIGGER_DEDUPE_SEC);
        if dedupe > 0.0 {
            let now = now_sec();
            let key = (lid.to_string(), name.to_string());
            let mut seen = self.fire_seen.write();
            if seen.len() > 1024 {
                seen.retain(|_, t| now - *t < dedupe);
            }
            if let Some(prev) = seen.get(&key) {
                if now - *prev < dedupe {
                    return false;
                }
            }
            seen.insert(key, now);
        }
        let poke = self.inner.read().poke.clone();
        let Some(poke_fn) = poke else { return false };
        let lname = self.roster.lane_name(lid);
        let r_160: String = reason.chars().take(160).collect();
        let r_120: String = reason.chars().take(120).collect();
        let label = trigger_label(name);
        self.bus.emit(
            "trigger",
            format!("⚡ {label} → 叫醒「{lname}」：{r_160}"),
            Some(lid),
            Some("trigger"),
            slug,
            Some(json!({"trigger": name})),
        );
        poke_fn(lid, &format!("{label}：{r_120}"), delay);
        true
    }

    pub fn fire_all(&self, name: &str, reason: &str, delay: f64) -> Vec<String> {
        self.roster
            .lane_ids()
            .into_iter()
            .filter(|lid| self.fire(name, Some(lid), reason, delay, None))
            .collect()
    }

    pub fn send(
        &self,
        frm: &str,
        to: &str,
        text: &str,
        kind: &str,
        reply_to: Option<u64>,
    ) -> Value {
        let clipped: String = text.trim().chars().take(1500).collect();
        if clipped.is_empty() {
            return json!({"ok": false, "error": "消息是空的"});
        }
        let lane_ids = self.roster.lane_ids();
        if to != "all" && to != "boss" && !lane_ids.iter().any(|x| x == to) {
            return json!({
                "ok": false,
                "error": format!("没有这个收件人 {to}（可用：all / boss / {}）", lane_ids.join(" / "))
            });
        }
        if to == frm {
            return json!({"ok": false, "error": "不能发给自己"});
        }

        let now = now_sec();
        let possessed = if frm != "boss" {
            let is_pos_cb = self.inner.read().is_possessed.clone();
            is_pos_cb.map_or(false, |cb| cb(frm))
        } else {
            false
        };
        let (msg_val, msg_id, depth, poke_cb) = {
            let mut g = self.inner.write();
            if frm != "boss" {
                let cap = if possessed {
                    MAX_POSSESSED_SENT_PER_HOUR
                } else if frm == "hub" {
                    MAX_HUB_SENT_PER_HOUR
                } else {
                    MAX_SENT_PER_HOUR
                };
                let log = g.sent_log.entry(frm.to_string()).or_default();
                while let Some(&front) = log.front() {
                    if now - front > 3600.0 {
                        log.pop_front();
                    } else {
                        break;
                    }
                }
                if log.len() >= cap {
                    return json!({
                        "ok": false,
                        "error": format!("本线这一小时已发 {} 条内线消息，先停一停（防止空聊烧 token）", log.len())
                    });
                }
                log.push_back(now);
            }

            let depth = if let Some(rt) = reply_to {
                g.messages
                    .iter()
                    .find(|m| m.get("id").and_then(Value::as_u64) == Some(rt))
                    .and_then(|m| m.get("depth"))
                    .and_then(Value::as_i64)
                    .map(|d| d + 1)
                    .unwrap_or(1)
            } else {
                0
            };

            let id = g.next_id;
            g.next_id += 1;
            let m = json!({
                "id": id,
                "at": now,
                "from": frm,
                "to": to,
                "text": clipped,
                "kind": kind,
                "reply_to": reply_to,
                "depth": depth,
            });
            if g.messages.len() >= 600 {
                g.messages.pop_front();
            }
            g.messages.push_back(m.clone());

            if let Some(parent) = self.msg_file.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(meta) = fs::metadata(&self.msg_file) {
                if meta.len() > COMMS_ROTATE_BYTES {
                    let _ = fs::rename(&self.msg_file, self.msg_file.with_extension("jsonl.1"));
                }
            }
            if let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.msg_file)
            {
                if let Ok(line) = serde_json::to_string(&m) {
                    let _ = writeln!(f, "{line}");
                }
            }

            (m, id, depth, g.poke.clone())
        };

        let fname = if frm == "boss" {
            "老板".to_string()
        } else {
            self.roster.lane_name(frm)
        };
        let tname = match to {
            "all" => "全体".to_string(),
            "boss" => "老板".to_string(),
            other => self.roster.lane_name(other),
        };

        let actor_str = if frm == "boss" {
            "boss".to_string()
        } else {
            format!("brain:{fname}")
        };
        self.bus.emit(
            "msg",
            format!("{fname} → {tname}：{clipped}"),
            if frm == "boss" { None } else { Some(frm) },
            Some(&actor_str),
            None,
            Some(msg_val),
        );
        self.dirty.bump_comms();

        let targets: Vec<String> = if to == "boss" {
            Vec::new()
        } else if to == "all" {
            lane_ids.into_iter().filter(|lid| lid != frm).collect()
        } else {
            vec![to.to_string()]
        };

        let preview: String = clipped.chars().take(80).collect();
        for lid in targets {
            if frm == "boss" {
                let has_brain = self
                    .roster
                    .lane_clone(&lid)
                    .and_then(|l| l.get("brain").and_then(Value::as_bool))
                    .unwrap_or(false);
                if has_brain {
                    if let Some(ref poke_fn) = poke_cb {
                        poke_fn(&lid, &format!("老板发话：{preview}"), 1.0);
                    }
                }
            } else if depth < MAX_CHAIN {
                self.fire(
                    "message",
                    Some(&lid),
                    &format!("{fname} 说：{preview}"),
                    10.0,
                    None,
                );
            }
        }

        json!({"ok": true, "id": msg_id})
    }

    pub fn unread(&self, lane: &str) -> Vec<Value> {
        let g = self.inner.read();
        let last = g.read_upto.get(lane).copied().unwrap_or(0);
        g.messages
            .iter()
            .filter(|m| {
                let id = m.get("id").and_then(Value::as_u64).unwrap_or(0);
                let frm = m.get("from").and_then(Value::as_str).unwrap_or("");
                let to = m.get("to").and_then(Value::as_str).unwrap_or("");
                id > last && frm != lane && (to == lane || to == "all")
            })
            .cloned()
            .collect()
    }

    pub fn mark_read(&self, lane: &str, upto: u64) {
        let mut g = self.inner.write();
        let cur = g.read_upto.entry(lane.to_string()).or_insert(0);
        if upto > *cur {
            *cur = upto;
            drop(g);
            self.dirty.bump_state();
        }
    }

    pub fn recent(&self, limit: usize) -> Vec<Value> {
        let g = self.inner.read();
        let start = g.messages.len().saturating_sub(limit);
        g.messages.iter().skip(start).cloned().collect()
    }

    pub fn max_message_id(&self) -> u64 {
        let g = self.inner.read();
        g.messages
            .back()
            .and_then(|m| m.get("id"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    pub fn goals(&self) -> Vec<Value> {
        self.inner.read().goals.clone()
    }

    fn save_goals_locked(&self, g: &TeamInner) {
        if let Ok(txt) = serde_json::to_string_pretty(&json!({"goals": g.goals})) {
            let _ = atomic_write_str(&self.goal_file, &txt);
        }
    }

    pub fn add_goal(
        &self,
        name: &str,
        expr: &str,
        lane: &str,
        message: &str,
        once: bool,
        by: &str,
    ) -> Value {
        let expr_trimmed = expr.trim();
        let ast = match parse_goal_expr(expr_trimmed) {
            Ok(node) => node,
            Err(e) => return json!({"ok": false, "error": format!("条件写法不对：{e}")}),
        };
        if !self.roster.has_lane(lane) {
            return json!({"ok": false, "error": format!("没有这条线 {lane}")});
        }

        let ctx = GoalContext::from_roster(&self.roster);
        let initial_true = eval_goal_bool(&ast, &ctx);

        let now = now_sec();
        let gid = format!("g{:09}", ((now * 1000.0) as u64) % 1_000_000_000);
        let nm: String = if name.trim().is_empty() {
            expr_trimmed.chars().take(40).collect()
        } else {
            name.trim().chars().take(60).collect()
        };
        let msg_clip: String = message.chars().take(300).collect();

        let saved_goal = {
            let mut g = self.inner.write();
            if let Some(existing) = g.goals.iter_mut().find(|x| {
                x.get("enabled").and_then(Value::as_bool) == Some(true)
                    && x.get("lane").and_then(Value::as_str) == Some(lane)
                    && (x.get("expr").and_then(Value::as_str) == Some(expr_trimmed)
                        || x.get("name").and_then(Value::as_str) == Some(&nm))
            }) {
                if let Some(obj) = existing.as_object_mut() {
                    obj.insert("name".into(), json!(nm));
                    obj.insert("expr".into(), json!(expr_trimmed));
                    obj.insert("message".into(), json!(msg_clip));
                    obj.insert("once".into(), json!(once));
                    obj.insert("by".into(), json!(by));
                    obj.insert("last".into(), json!(initial_true));
                }
                let out = existing.clone();
                self.save_goals_locked(&g);
                out
            } else {
                let new_g = json!({
                    "id": gid,
                    "name": nm,
                    "expr": expr_trimmed,
                    "lane": lane,
                    "message": msg_clip,
                    "once": once,
                    "enabled": true,
                    "by": by,
                    "created_at": now,
                    "last": initial_true,
                    "fired_at": null,
                    "fired": 0,
                });
                g.goals.push(new_g.clone());
                self.save_goals_locked(&g);
                new_g
            }
        };

        let lname = self.roster.lane_name(lane);
        let gname = saved_goal.get("name").and_then(Value::as_str).unwrap_or("");
        self.bus.emit(
            "control",
            format!("新目标「{gname}」：{expr_trimmed} → 达成时叫醒「{lname}」"),
            Some(lane),
            Some(by),
            None,
            Some(saved_goal.clone()),
        );
        self.dirty.bump_state();

        let mut resp = json!({"ok": true, "goal": saved_goal});
        if initial_true {
            resp["warning"] = json!("这个条件现在就已经成立，不会马上触发；要等它先不成立、再成立才会叫醒。想要「到了就叫」，换一个还没达到的门槛。");
        }
        resp
    }

    pub fn update_goal(&self, gid: &str, enabled: Option<bool>, once: Option<bool>) -> bool {
        let mut g = self.inner.write();
        for item in &mut g.goals {
            if item.get("id").and_then(Value::as_str) == Some(gid) {
                if let Some(obj) = item.as_object_mut() {
                    if let Some(en) = enabled {
                        obj.insert("enabled".into(), json!(en));
                    }
                    if let Some(oc) = once {
                        obj.insert("once".into(), json!(oc));
                    }
                }
                self.save_goals_locked(&g);
                drop(g);
                self.dirty.bump_state();
                return true;
            }
        }
        false
    }

    pub fn delete_goal(&self, gid: &str) -> bool {
        let mut g = self.inner.write();
        let before = g.goals.len();
        g.goals
            .retain(|item| item.get("id").and_then(Value::as_str) != Some(gid));
        let changed = g.goals.len() != before;
        if changed {
            self.save_goals_locked(&g);
        }
        drop(g);
        if changed {
            self.dirty.bump_state();
        }
        changed
    }

    pub fn check_goals(&self) {
        let ctx = GoalContext::from_roster(&self.roster);
        let mut fired_events: Vec<(String, String, String, Value)> = Vec::new();
        let mut changed = false;

        {
            let mut g = self.inner.write();
            for item in &mut g.goals {
                let Some(obj) = item.as_object_mut() else {
                    continue;
                };
                if obj.get("enabled").and_then(Value::as_bool) != Some(true) {
                    continue;
                }
                let expr_str = obj.get("expr").and_then(Value::as_str).unwrap_or("");
                let now_val = parse_goal_expr(expr_str)
                    .map(|ast| eval_goal_bool(&ast, &ctx))
                    .unwrap_or(false);
                // 首次评估（目标里还没有 `last`）：只记录基线、不触发，避免恢复/新目标一上来就误报达成。
                let Some(prev) = obj.get("last").and_then(Value::as_bool) else {
                    obj.insert("last".into(), json!(now_val));
                    changed = true;
                    continue;
                };

                if now_val && !prev {
                    let fired_cnt = obj.get("fired").and_then(Value::as_i64).unwrap_or(0) + 1;
                    obj.insert("fired_at".into(), json!(now_sec()));
                    obj.insert("fired".into(), json!(fired_cnt));
                    if obj.get("once").and_then(Value::as_bool) == Some(true) {
                        obj.insert("enabled".into(), json!(false));
                    }
                    let lane = obj
                        .get("lane")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = obj
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let msg = obj
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    fired_events.push((lane, name, msg, Value::Object(obj.clone())));
                    changed = true;
                }
                if obj.get("last").and_then(Value::as_bool) != Some(now_val) {
                    obj.insert("last".into(), json!(now_val));
                    changed = true;
                }
            }
            if changed {
                self.save_goals_locked(&g);
            }
        }

        for (lane, name, msg, goal_val) in fired_events {
            let expr_str = goal_val.get("expr").and_then(Value::as_str).unwrap_or("");
            let suffix = if msg.is_empty() {
                String::new()
            } else {
                format!(" —— {msg}")
            };
            self.bus.emit(
                "alert",
                format!("🎯 目标达成「{name}」：{expr_str}{suffix}"),
                Some(&lane),
                Some("goal"),
                None,
                Some(goal_val),
            );
            self.fire(
                "goal",
                Some(&lane),
                &format!("目标「{name}」达成。{msg}"),
                5.0,
                None,
            );
        }
        if changed {
            self.dirty.bump_state();
        }
    }
}

// ============================================================================
// Safe Goal AST Parser & Evaluator (`team` / `res` / `wh`)
// ============================================================================

#[derive(Debug, Clone)]
enum GoalVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Map(BTreeMap<String, GoalVal>),
    /// Supports both direct numeric comparison (`goods.POTATO >= 20`) and `.FINE` / `.ALL` tier lookup.
    GoodsMap(BTreeMap<String, TierVal>),
    Tier(TierVal),
}

#[derive(Debug, Clone, Default)]
struct TierVal {
    total: i64,
    tiers: BTreeMap<String, i64>,
}

impl GoalVal {
    fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            Self::Tier(t) => Some(t.total as f64),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0,
            Self::Str(s) => !s.is_empty(),
            Self::Map(m) => !m.is_empty(),
            Self::GoodsMap(m) => !m.is_empty(),
            Self::Tier(t) => t.total != 0,
        }
    }

    fn get_attr(&self, key: &str) -> GoalVal {
        match self {
            Self::Map(m) => m.get(key).cloned().unwrap_or(GoalVal::Num(0.0)),
            Self::GoodsMap(gm) => gm
                .get(key)
                .cloned()
                .map(GoalVal::Tier)
                .unwrap_or_else(|| GoalVal::Tier(TierVal::default())),
            Self::Tier(tv) => {
                if key == "ALL" {
                    GoalVal::Num(tv.total as f64)
                } else {
                    GoalVal::Num(tv.tiers.get(key).copied().unwrap_or(0) as f64)
                }
            }
            _ => GoalVal::Null,
        }
    }

    fn get_sub(&self, key: &str) -> GoalVal {
        match self {
            Self::Map(m) => m.get(key).cloned().unwrap_or(GoalVal::Null),
            Self::GoodsMap(gm) => gm
                .get(key)
                .cloned()
                .map(GoalVal::Tier)
                .unwrap_or_else(|| GoalVal::Tier(TierVal::default())),
            Self::Tier(_tv) => self.get_attr(key),
            _ => GoalVal::Null,
        }
    }
}

struct GoalContext {
    roots: BTreeMap<String, GoalVal>,
}

impl GoalContext {
    fn from_roster(roster: &Roster) -> Self {
        let assets = roster.assets();
        let t = assets.get("team").and_then(Value::as_object);
        let mut team_map = BTreeMap::new();
        if let Some(tobj) = t {
            for k in [
                "coins", "tc", "awake", "sleeping", "starved", "food", "plots", "land",
            ] {
                let v = tobj.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                team_map.insert(k.to_string(), GoalVal::Num(v));
            }
            let carried = tobj.get("carried").and_then(Value::as_object);
            let stored = tobj.get("stored").and_then(Value::as_object);
            for rk in ["ore", "wood", "salt", "fruit"] {
                let c = carried
                    .and_then(|m| m.get(rk))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let s = stored
                    .and_then(|m| m.get(rk))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                team_map.insert(rk.to_string(), GoalVal::Num((c + s) as f64));
            }
            let mut gm = BTreeMap::new();
            if let Some(g1) = tobj.get("goods").and_then(Value::as_object) {
                for (code, v) in g1 {
                    let n = v.as_i64().unwrap_or(0);
                    let entry = gm.entry(code.clone()).or_insert_with(TierVal::default);
                    entry.total += n;
                }
            }
            if let Some(g2) = tobj.get("goods_stored").and_then(Value::as_object) {
                for (code, v) in g2 {
                    let n = v.as_i64().unwrap_or(0);
                    let entry = gm.entry(code.clone()).or_insert_with(TierVal::default);
                    entry.total += n;
                }
            }
            team_map.insert("goods".to_string(), GoalVal::GoodsMap(gm));
        }

        let mut res_map = BTreeMap::new();
        for r in roster.all_residents() {
            let mut rm = BTreeMap::new();
            rm.insert(
                "coins".into(),
                r.coins
                    .map(|v| GoalVal::Num(v as f64))
                    .unwrap_or(GoalVal::Null),
            );
            rm.insert(
                "tc".into(),
                r.tc.map(|v| GoalVal::Num(v as f64))
                    .unwrap_or(GoalVal::Null),
            );
            rm.insert(
                "hunger".into(),
                r.hunger.map(GoalVal::Num).unwrap_or(GoalVal::Null),
            );
            rm.insert(
                "block".into(),
                r.block.clone().map(GoalVal::Str).unwrap_or(GoalVal::Null),
            );
            rm.insert("status".into(), GoalVal::Str(r.status.clone()));
            rm.insert("lane".into(), GoalVal::Str(r.lane.clone()));
            rm.insert("food".into(), GoalVal::Num(r.food_count() as f64));
            let inv_m: BTreeMap<String, GoalVal> = r
                .inv
                .iter()
                .map(|(k, v)| (k.clone(), GoalVal::Num(*v as f64)))
                .collect();
            rm.insert("inv".into(), GoalVal::Map(inv_m));
            let gm: BTreeMap<String, TierVal> = r
                .goods
                .iter()
                .map(|(code, qs)| {
                    let tot = qs.values().copied().sum();
                    (
                        code.clone(),
                        TierVal {
                            total: tot,
                            tiers: qs.clone(),
                        },
                    )
                })
                .collect();
            rm.insert("goods".into(), GoalVal::GoodsMap(gm));
            res_map.insert(r.slug.clone(), GoalVal::Map(rm));
        }

        let mut wh_map = BTreeMap::new();
        for (gid, gw) in roster.freshest_grids() {
            let mut wm = BTreeMap::new();
            if let Some(st) = gw.get("storage").and_then(Value::as_object) {
                for (sk, sv) in st {
                    if let Some(n) = sv.as_f64() {
                        wm.insert(sk.clone(), GoalVal::Num(n));
                    }
                }
            }
            let mut gm = BTreeMap::new();
            if let Some(gd) = gw.get("goods").and_then(Value::as_object) {
                for (code, qs_val) in gd {
                    let mut tiers = BTreeMap::new();
                    let mut tot = 0i64;
                    if let Some(qobj) = qs_val.as_object() {
                        for (tk, tv) in qobj {
                            let n = tv.as_i64().unwrap_or(0);
                            tot += n;
                            tiers.insert(tk.clone(), n);
                        }
                    }
                    gm.insert(code.clone(), TierVal { total: tot, tiers });
                }
            }
            wm.insert("goods".into(), GoalVal::GoodsMap(gm));
            wh_map.insert(gid, GoalVal::Map(wm));
        }

        let mut roots = BTreeMap::new();
        roots.insert("team".into(), GoalVal::Map(team_map));
        roots.insert("res".into(), GoalVal::Map(res_map));
        roots.insert("wh".into(), GoalVal::Map(wh_map));
        Self { roots }
    }
}

#[derive(Debug, Clone)]
enum GoalAst {
    Const(GoalVal),
    Root(String),
    Attr(Box<GoalAst>, String),
    Sub(Box<GoalAst>, String),
    Not(Box<GoalAst>),
    Neg(Box<GoalAst>),
    Pos(Box<GoalAst>),
    BinArith(ArithOp, Box<GoalAst>, Box<GoalAst>),
    BoolOp(LogicOp, Vec<GoalAst>),
    Compare(Box<GoalAst>, Vec<(CmpOp, GoalAst)>),
}

#[derive(Debug, Clone, Copy)]
enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy)]
enum LogicOp {
    And,
    Or,
}

#[derive(Debug, Clone, Copy)]
enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(f64),
    Str(String),
    Dot,
    LBrack,
    RBrack,
    LParen,
    RParen,
    Plus,
    Minus,
    Star,
    Slash,
    EqEq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
}

fn tokenize_goal(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '.' => {
                out.push(Tok::Dot);
                i += 1;
            }
            '[' => {
                out.push(Tok::LBrack);
                i += 1;
            }
            ']' => {
                out.push(Tok::RBrack);
                i += 1;
            }
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            '+' => {
                out.push(Tok::Plus);
                i += 1;
            }
            '-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            '=' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(Tok::EqEq);
                i += 2;
            }
            '!' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(Tok::NotEq);
                i += 2;
            }
            '<' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(Tok::LtE);
                i += 2;
            }
            '<' => {
                out.push(Tok::Lt);
                i += 1;
            }
            '>' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(Tok::GtE);
                i += 2;
            }
            '>' => {
                out.push(Tok::Gt);
                i += 1;
            }
            '"' | '\'' => {
                let quote = c;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        s.push(chars[i + 1]);
                        i += 2;
                    } else if chars[i] == quote {
                        closed = true;
                        i += 1;
                        break;
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("字符串引号未闭合".to_string());
                }
                out.push(Tok::Str(s));
            }
            d if d.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let raw: String = chars[start..i].iter().collect();
                let n = raw.parse::<f64>().map_err(|_| format!("无效数字 {raw}"))?;
                out.push(Tok::Num(n));
            }
            a if a.is_ascii_alphabetic() || a == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                out.push(Tok::Ident(ident));
            }
            other => return Err(format!("不支持字符 '{other}'")),
        }
    }
    Ok(out)
}

struct GoalParser {
    toks: Vec<Tok>,
    pos: usize,
}

impl GoalParser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn parse_or(&mut self) -> Result<GoalAst, String> {
        let mut items = vec![self.parse_and()?];
        while matches!(self.peek(), Some(Tok::Ident(s)) if s == "or") {
            self.next();
            items.push(self.parse_and()?);
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            GoalAst::BoolOp(LogicOp::Or, items)
        })
    }

    fn parse_and(&mut self) -> Result<GoalAst, String> {
        let mut items = vec![self.parse_not()?];
        while matches!(self.peek(), Some(Tok::Ident(s)) if s == "and") {
            self.next();
            items.push(self.parse_not()?);
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            GoalAst::BoolOp(LogicOp::And, items)
        })
    }

    fn parse_not(&mut self) -> Result<GoalAst, String> {
        if matches!(self.peek(), Some(Tok::Ident(s)) if s == "not") {
            self.next();
            return Ok(GoalAst::Not(Box::new(self.parse_not()?)));
        }
        self.parse_compare()
    }

    fn parse_compare(&mut self) -> Result<GoalAst, String> {
        let left = self.parse_add()?;
        let mut chain = Vec::new();
        loop {
            let op = match self.peek() {
                Some(Tok::EqEq) => CmpOp::Eq,
                Some(Tok::NotEq) => CmpOp::NotEq,
                Some(Tok::Lt) => CmpOp::Lt,
                Some(Tok::LtE) => CmpOp::LtE,
                Some(Tok::Gt) => CmpOp::Gt,
                Some(Tok::GtE) => CmpOp::GtE,
                _ => break,
            };
            self.next();
            chain.push((op, self.parse_add()?));
        }
        Ok(if chain.is_empty() {
            left
        } else {
            GoalAst::Compare(Box::new(left), chain)
        })
    }

    fn parse_add(&mut self) -> Result<GoalAst, String> {
        let mut node = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Plus) => ArithOp::Add,
                Some(Tok::Minus) => ArithOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            node = GoalAst::BinArith(op, Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_mul(&mut self) -> Result<GoalAst, String> {
        let mut node = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Star) => ArithOp::Mul,
                Some(Tok::Slash) => ArithOp::Div,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            node = GoalAst::BinArith(op, Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_unary(&mut self) -> Result<GoalAst, String> {
        match self.peek() {
            Some(Tok::Minus) => {
                self.next();
                Ok(GoalAst::Neg(Box::new(self.parse_unary()?)))
            }
            Some(Tok::Plus) => {
                self.next();
                Ok(GoalAst::Pos(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<GoalAst, String> {
        let mut node = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Tok::Dot) => {
                    self.next();
                    let Some(Tok::Ident(attr)) = self.next() else {
                        return Err("点号后需要属性名".to_string());
                    };
                    node = GoalAst::Attr(Box::new(node), attr);
                }
                Some(Tok::LBrack) => {
                    self.next();
                    let key = match self.next() {
                        Some(Tok::Str(s)) => s,
                        Some(Tok::Num(n)) => (n as i64).to_string(),
                        _ => return Err("下标只能是常量，例如 res[\"mshop\"]".to_string()),
                    };
                    if self.next() != Some(Tok::RBrack) {
                        return Err("缺少闭合 ']'".to_string());
                    }
                    node = GoalAst::Sub(Box::new(node), key);
                }
                Some(Tok::LParen) => {
                    return Err("不支持函数调用".to_string());
                }
                _ => break,
            }
        }
        Ok(node)
    }

    fn parse_primary(&mut self) -> Result<GoalAst, String> {
        match self.next() {
            Some(Tok::Num(n)) => Ok(GoalAst::Const(GoalVal::Num(n))),
            Some(Tok::Str(s)) => Ok(GoalAst::Const(GoalVal::Str(s))),
            Some(Tok::Ident(id)) => match id.as_str() {
                "True" | "true" => Ok(GoalAst::Const(GoalVal::Bool(true))),
                "False" | "false" => Ok(GoalAst::Const(GoalVal::Bool(false))),
                "None" | "null" => Ok(GoalAst::Const(GoalVal::Null)),
                "team" | "res" | "wh" => Ok(GoalAst::Root(id)),
                other => Err(format!("只能用 team / res / wh 开头，收到 {other}")),
            },
            Some(Tok::LParen) => {
                let inner = self.parse_or()?;
                if self.next() != Some(Tok::RParen) {
                    return Err("缺少闭合 ')'".to_string());
                }
                Ok(inner)
            }
            other => Err(format!("语法错误：{other:?}")),
        }
    }
}

fn parse_goal_expr(expr: &str) -> Result<GoalAst, String> {
    if expr.is_empty() {
        return Err("空表达式".to_string());
    }
    let toks = tokenize_goal(expr)?;
    if toks.is_empty() {
        return Err("空表达式".to_string());
    }
    let mut parser = GoalParser { toks, pos: 0 };
    let ast = parser.parse_or()?;
    if parser.pos < parser.toks.len() {
        return Err(format!("多余符号 {:?}", parser.toks[parser.pos]));
    }
    Ok(ast)
}

fn eval_goal(node: &GoalAst, ctx: &GoalContext) -> GoalVal {
    match node {
        GoalAst::Const(v) => v.clone(),
        GoalAst::Root(name) => ctx.roots.get(name).cloned().unwrap_or(GoalVal::Null),
        GoalAst::Attr(base, attr) => eval_goal(base, ctx).get_attr(attr),
        GoalAst::Sub(base, key) => eval_goal(base, ctx).get_sub(key),
        GoalAst::Not(inner) => GoalVal::Bool(!eval_goal(inner, ctx).is_truthy()),
        GoalAst::Neg(inner) => match eval_goal(inner, ctx).as_num() {
            Some(n) => GoalVal::Num(-n),
            None => GoalVal::Null,
        },
        GoalAst::Pos(inner) => match eval_goal(inner, ctx).as_num() {
            Some(n) => GoalVal::Num(n),
            None => GoalVal::Null,
        },
        GoalAst::BinArith(op, lhs, rhs) => {
            let (Some(a), Some(b)) = (eval_goal(lhs, ctx).as_num(), eval_goal(rhs, ctx).as_num())
            else {
                return GoalVal::Null;
            };
            match op {
                ArithOp::Add => GoalVal::Num(a + b),
                ArithOp::Sub => GoalVal::Num(a - b),
                ArithOp::Mul => GoalVal::Num(a * b),
                ArithOp::Div => {
                    if b == 0.0 {
                        GoalVal::Null
                    } else {
                        GoalVal::Num(a / b)
                    }
                }
            }
        }
        GoalAst::BoolOp(op, items) => match op {
            LogicOp::And => GoalVal::Bool(items.iter().all(|x| eval_goal(x, ctx).is_truthy())),
            LogicOp::Or => GoalVal::Bool(items.iter().any(|x| eval_goal(x, ctx).is_truthy())),
        },
        GoalAst::Compare(first, chain) => {
            let mut left = eval_goal(first, ctx);
            for (op, comp_node) in chain {
                let right = eval_goal(comp_node, ctx);
                let ok = match op {
                    CmpOp::Eq => values_eq(&left, &right),
                    CmpOp::NotEq => !values_eq(&left, &right),
                    CmpOp::Lt | CmpOp::LtE | CmpOp::Gt | CmpOp::GtE => {
                        let (Some(a), Some(b)) = (left.as_num(), right.as_num()) else {
                            return GoalVal::Bool(false);
                        };
                        match op {
                            CmpOp::Lt => a < b,
                            CmpOp::LtE => a <= b,
                            CmpOp::Gt => a > b,
                            CmpOp::GtE => a >= b,
                            _ => unreachable!(),
                        }
                    }
                };
                if !ok {
                    return GoalVal::Bool(false);
                }
                left = right;
            }
            GoalVal::Bool(true)
        }
    }
}

fn values_eq(a: &GoalVal, b: &GoalVal) -> bool {
    match (a, b) {
        (GoalVal::Null, GoalVal::Null) => true,
        (GoalVal::Bool(x), GoalVal::Bool(y)) => x == y,
        (GoalVal::Str(x), GoalVal::Str(y)) => x == y,
        _ => match (a.as_num(), b.as_num()) {
            (Some(x), Some(y)) => (x - y).abs() < 1e-9,
            _ => false,
        },
    }
}

fn eval_goal_bool(node: &GoalAst, ctx: &GoalContext) -> bool {
    eval_goal(node, ctx).is_truthy()
}
