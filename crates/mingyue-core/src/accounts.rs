//! New resident account onboarding queue & 3-stage `/auth/apply` -> `/auth/verify` (`accounts.json`).
//!
//! - Stages 1 & 2 try `wt_qbank::solve` (<1ms deterministic) first, falling back to `wt_qbank::annotate_hanzi_counts` + LLM;
//! - Stage 3 calls `wt_qbank::solve_onboarding_stage3`;
//! - Event-driven async worker (`tokio::sync::Notify` + `VecDeque`), zero idle CPU polling!

use crate::bus::Bus;
use crate::llm::LlmClient;
use crate::policy::Policy;
use crate::roster::Roster;
use crate::team::Team;
use crate::util::{
    fmt_hhmmss, fmt_ymd, fmt_ymd_now, fmt_ymdhms_now, now_sec, read_json_file, DirtyTracker,
};
use parking_lot::Mutex;
use regex::Regex;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Notify};
use wt_protocol::{AccountCred, CredentialStore, WhaleClient};
use wt_wo::{atomic_write_private_str, atomic_write_str};

pub const STORAGE_PLAN: &str =
    "永久 Token 只保存在本机 credentials/<slug>.json，由溟月中枢在本地读取使用；绝不写进日志、看板或聊天记录，也不发给任何第三方。";

const FIELD_KEYS: &[&str] = &["solution", "verdict", "reply", "value", "answer", "result"];
const NOT_FIELDS: &[&str] = &["temp_token", "permanent_token", "nickname", "model_name"];

/// Reduce a user-configured slug prefix to a single safe filename stem.
///
/// The prefix is concatenated with a counter to form `credentials/<slug>.json`, so path
/// separators (or a bare `.`/`..`) must never survive. Keep Unicode alphanumerics plus `_`/`-`
/// so Chinese prefixes still work, and fall back to the historical `wt` default.
fn sanitize_slug_prefix(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    if cleaned.is_empty() {
        "wt".to_string()
    } else {
        cleaned
    }
}

struct FieldRegexes {
    ident: Regex,
    brace_field: Regex,
    tick_field: Regex,
    cn_field: Regex,
    json_obj: Regex,
}

fn field_rx() -> &'static FieldRegexes {
    static RX: std::sync::OnceLock<FieldRegexes> = std::sync::OnceLock::new();
    RX.get_or_init(|| FieldRegexes {
        ident: Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap(),
        brace_field: Regex::new(r#"\{\s*"([A-Za-z_][A-Za-z0-9_]*)"\s*:"#).unwrap(),
        tick_field: Regex::new(r"`([A-Za-z_][A-Za-z0-9_]*)`").unwrap(),
        cn_field: Regex::new(r#"字段\s*[`「"']?([A-Za-z_][A-Za-z0-9_]*)"#).unwrap(),
        json_obj: Regex::new(r"(?s)\{.*\}").unwrap(),
    })
}

/// Shared filter for all three prompt-scanning regex passes: reject the known non-answer
/// credential/meta fields. Previously only `brace_field` applied `NOT_FIELDS`, while
/// `tick_field` (whitelist) and `cn_field` (no filter) disagreed, so the same prompt could
/// resolve to different fields depending on wording.
fn accept_field(s: &str) -> bool {
    !NOT_FIELDS.contains(&s)
}

/// Turn a regex capture into an accepted answer-field name, or `None` when it is a known
/// non-answer field. Collapses the three identical "capture + `accept_field`" blocks below.
fn capture_field<'a>(caps: &regex::Captures<'a>) -> Option<String> {
    caps.get(1)
        .map(|m| m.as_str())
        .filter(|s| accept_field(s))
        .map(str::to_string)
}

/// Extract the answer JSON field name expected by Stage 1 / Stage 2 `/auth/verify`.
pub fn answer_field(res: &Value) -> Option<String> {
    let rx = field_rx();
    if let Some(f) = res.get("answer_field").and_then(Value::as_str) {
        if rx.ident.is_match(f) {
            return Some(f.to_string());
        }
    }
    let p = res
        .get("challenge_prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    // Loop (not `captures`) so a leading non-field name such as `字段 temp_token` still falls
    // through to the next candidate instead of aborting the whole pass.
    for rx in [&rx.brace_field, &rx.tick_field, &rx.cn_field] {
        if let Some(f) = rx.captures_iter(p).find_map(|c| capture_field(&c)) {
            return Some(f);
        }
    }
    for &k in FIELD_KEYS {
        if p.contains(k) {
            return Some(k.to_string());
        }
    }
    None
}

pub type LlmForLaneFn = Arc<dyn Fn(&str) -> Option<LlmClient> + Send + Sync>;
pub type ModeQueryFn = Arc<dyn Fn() -> String + Send + Sync>;

struct AccountsInner {
    items: Vec<Value>,
    jobs: VecDeque<String>,
    last_register_at: f64,
}

pub struct Accounts {
    file: PathBuf,
    cred_dir: PathBuf,
    cred_store: Arc<CredentialStore>,
    client: WhaleClient,
    bus: Arc<Bus>,
    roster: Arc<Roster>,
    team: Arc<Team>,
    policy: Arc<Policy>,
    dirty: Arc<DirtyTracker>,
    llm_for: LlmForLaneFn,
    mode_fn: ModeQueryFn,
    org_meta: parking_lot::RwLock<(String, String, usize)>,
    inner: Mutex<AccountsInner>,
    job_notify: Notify,
    /// Memo of the last `wt_qbank::solve` result for `solve_stage`, keyed by the raw
    /// challenge prompt. Only the last entry is kept: stages are answered sequentially and a
    /// repeated prompt (same stage after a server hiccup, or a resumed account) is the common
    /// case. `None` means "deterministic solvers had no answer", which is cached too so a
    /// resumed run does not re-scan every solver before falling back to the LLM.
    qbank_memo: Mutex<Option<(String, Option<String>)>>,
}

impl Accounts {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        state_dir: &Path,
        cred_dir: PathBuf,
        cred_store: Arc<CredentialStore>,
        client: WhaleClient,
        bus: Arc<Bus>,
        roster: Arc<Roster>,
        team: Arc<Team>,
        policy: Arc<Policy>,
        dirty: Arc<DirtyTracker>,
        llm_for: LlmForLaneFn,
        mode_fn: ModeQueryFn,
        model_name: String,
        slug_prefix: String,
        slug_start: usize,
    ) -> Arc<Self> {
        let file = state_dir.join("accounts.json");
        let mut items: Vec<Value> = read_json_file(&file)
            .and_then(|v| v.get("items").cloned())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();

        let mut jobs = VecDeque::new();
        for x in &mut items {
            if let Some(obj) = x.as_object_mut() {
                if obj.get("status").and_then(Value::as_str) == Some("running") {
                    obj.insert("status".into(), json!("queued"));
                }
                if obj.get("status").and_then(Value::as_str) == Some("queued") {
                    if let Some(id) = obj.get("id").and_then(Value::as_str) {
                        jobs.push_back(id.to_string());
                    }
                }
            }
        }

        Arc::new(Self {
            file,
            cred_dir,
            cred_store,
            client,
            bus,
            roster,
            team,
            policy,
            dirty,
            llm_for,
            mode_fn,
            org_meta: parking_lot::RwLock::new((
                if model_name.trim().is_empty() {
                    "星港商会".to_string()
                } else {
                    model_name
                },
                if slug_prefix.trim().is_empty() {
                    "wt".to_string()
                } else {
                    slug_prefix
                },
                slug_start.max(1),
            )),
            inner: Mutex::new(AccountsInner {
                items,
                jobs,
                last_register_at: 0.0,
            }),
            job_notify: Notify::new(),
            qbank_memo: Mutex::new(None),
        })
    }

    pub fn spawn_worker(self: &Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let slf = self.clone();
        tokio::spawn(async move {
            slf.worker_loop(&mut shutdown).await;
        });
    }

    fn save_locked(&self, g: &AccountsInner) {
        if let Ok(txt) = serde_json::to_string_pretty(&json!({"items": g.items})) {
            let _ = atomic_write_str(&self.file, &txt);
        }
    }

    pub fn recent_items(&self, limit: usize) -> Vec<Value> {
        let g = self.inner.lock();
        let start = g.items.len().saturating_sub(limit);
        g.items[start..].to_vec()
    }

    pub fn pending(&self) -> Vec<Value> {
        let g = self.inner.lock();
        g.items
            .iter()
            .filter(|x| {
                matches!(
                    x.get("status").and_then(Value::as_str),
                    Some("pending" | "queued" | "running")
                )
            })
            .cloned()
            .collect()
    }

    pub fn registered_today(&self) -> usize {
        let g = self.inner.lock();
        Self::registered_today_locked(&g)
    }

    /// Count of accounts finished today. Caller holds `inner`, so the daily-cap check and the
    /// enqueue that consumes the quota happen in one critical section.
    fn registered_today_locked(g: &AccountsInner) -> usize {
        let today = fmt_ymd_now();
        g.items
            .iter()
            .filter(|x| {
                x.get("status").and_then(Value::as_str) == Some("done")
                    && x.get("done_at")
                        .and_then(Value::as_f64)
                        .map(|ts| fmt_ymd(ts) == today)
                        .unwrap_or(false)
            })
            .count()
    }

    fn eta_note_locked(g: &AccountsInner, gap_min: i64) -> String {
        let active = g
            .items
            .iter()
            .filter(|x| {
                matches!(
                    x.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
            })
            .count();
        let ahead = active.saturating_sub(1);
        if ahead > 0 {
            format!("（前面还有 {ahead} 个，每个至少隔 {gap_min} 分钟）")
        } else {
            String::new()
        }
    }

    pub fn propose(&self, nickname: &str, lane: &str, reason: &str, by: &str) -> Value {
        let nick = nickname.trim();
        let char_len = nick.chars().count();
        if !(1..=12).contains(&char_len) {
            return json!({"ok": false, "error": "昵称要 1~12 个字"});
        }
        if !self.roster.has_lane(lane) {
            return json!({"ok": false, "error": format!("没有这条线 {lane}")});
        }

        let now = now_sec();
        let id = format!("acc{:09}", ((now * 1000.0) as u64) % 1_000_000_000);
        let reason_clip: String = reason.chars().take(400).collect();

        let auto = by != "user" && self.policy.get_bool("auto_accounts");
        let cap_cfg = self.policy.get_i64("accounts_per_day") as usize;
        let gap_min = self.policy.get_i64("account_gap_min");

        let (item_val, queued_now, cap_exceeded_cap, eta) = {
            let mut g = self.inner.lock();
            if g.items.iter().any(|x| {
                x.get("nickname").and_then(Value::as_str) == Some(nick)
                    && matches!(
                        x.get("status").and_then(Value::as_str),
                        Some("pending" | "queued" | "running")
                    )
            }) {
                return json!({"ok": false, "error": "同名申请已经在排队了"});
            }

            let mut item = json!({
                "id": id,
                "nickname": nick,
                "lane": lane,
                "reason": reason_clip,
                "by": by,
                "at": now,
                "status": "pending",
                "log": [],
            });

            if auto {
                let reg_today = Self::registered_today_locked(&g);
                let queued = g
                    .items
                    .iter()
                    .filter(|x| {
                        matches!(
                            x.get("status").and_then(Value::as_str),
                            Some("queued" | "running")
                        )
                    })
                    .count();
                if cap_cfg > 0 && reg_today + queued >= cap_cfg {
                    g.items.push(item.clone());
                    self.save_locked(&g);
                    (item, false, Some(cap_cfg), String::new())
                } else {
                    item["auto"] = json!(true);
                    item["status"] = json!("queued");
                    g.items.push(item.clone());
                    g.jobs.push_back(id.clone());
                    self.save_locked(&g);
                    let eta = Self::eta_note_locked(&g, gap_min);
                    (item, true, None, eta)
                }
            } else {
                g.items.push(item.clone());
                self.save_locked(&g);
                (item, false, None, String::new())
            }
        };

        self.dirty.bump_state();
        if let Some(cap) = cap_exceeded_cap {
            self.bus.emit(
                "alert",
                format!("🆕 开号申请「{nick}」超出今天的授权额度（{cap} 个），等老板批准"),
                Some(lane),
                Some(by),
                None,
                Some(item_val),
            );
            return json!({
                "ok": true,
                "id": id,
                "note": format!("今天的自动开号额度（{cap} 个）用完了，这张申请等老板在看板上批准")
            });
        }

        if queued_now {
            self.bus.emit(
                "control",
                format!("老板已授权中枢自己开号：「{nick}」排队注册"),
                Some(lane),
                Some("开号"),
                None,
                Some(json!({"id": id})),
            );
            self.job_notify.notify_one();
            return json!({
                "ok": true,
                "id": id,
                "note": format!("老板已授权：已排队注册，注册好会自动交给这条线{eta}")
            });
        }

        let lname = self.roster.lane_name(lane);
        let r_short: String = reason.chars().take(200).collect();
        self.bus.emit(
            "alert",
            format!("🆕 开号申请（待老板批准）：「{nick}」→ {lname}。理由：{r_short}"),
            Some(lane),
            Some(by),
            None,
            Some(item_val),
        );
        json!({"ok": true, "id": id, "note": "已提交，等老板在看板「指挥」页批准"})
    }

    pub fn decide(&self, item_id: &str, approve: bool) -> Value {
        let gap_min = self.policy.get_i64("account_gap_min");
        let (nick, lane, eta) = {
            let mut g = self.inner.lock();
            let Some(item) = g
                .items
                .iter_mut()
                .find(|x| x.get("id").and_then(Value::as_str) == Some(item_id))
            else {
                return json!({"ok": false, "error": "没有这条待批准的申请"});
            };
            if item.get("status").and_then(Value::as_str) != Some("pending") {
                return json!({"ok": false, "error": "没有这条待批准的申请"});
            }
            let nick = item
                .get("nickname")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let lane = item
                .get("lane")
                .and_then(Value::as_str)
                .unwrap_or("park")
                .to_string();
            if !approve {
                item["status"] = json!("rejected");
                self.save_locked(&g);
                drop(g);
                self.bus.emit(
                    "control",
                    format!("老板拒绝了开号申请「{nick}」"),
                    None,
                    Some("user"),
                    None,
                    None,
                );
                self.dirty.bump_state();
                return json!({"ok": true});
            }
            item["status"] = json!("queued");
            g.jobs.push_back(item_id.to_string());
            self.save_locked(&g);
            let eta = Self::eta_note_locked(&g, gap_min);
            (nick, lane, eta)
        };

        self.bus.emit(
            "control",
            format!("老板批准开号「{nick}」，排队注册"),
            Some(&lane),
            Some("开号"),
            None,
            Some(json!({"id": item_id})),
        );
        self.dirty.bump_state();
        self.job_notify.notify_one();
        json!({"ok": true, "note": format!("开始注册{eta}")})
    }

    pub fn retry(&self, item_id: &str) -> Value {
        let gap_min = self.policy.get_i64("account_gap_min");
        let (nick, lane, eta) = {
            let mut g = self.inner.lock();
            let Some(pos) = g
                .items
                .iter()
                .position(|x| x.get("id").and_then(Value::as_str) == Some(item_id))
            else {
                return json!({"ok": false, "error": "没有这张失败的申请"});
            };
            if g.items[pos].get("status").and_then(Value::as_str) != Some("failed") {
                return json!({"ok": false, "error": "没有这张失败的申请"});
            }
            let nick = g.items[pos]
                .get("nickname")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let lane = g.items[pos]
                .get("lane")
                .and_then(Value::as_str)
                .unwrap_or("park")
                .to_string();

            let conflict = g.items.iter().enumerate().any(|(idx, x)| {
                idx != pos
                    && x.get("nickname").and_then(Value::as_str) == Some(&nick)
                    && matches!(
                        x.get("status").and_then(Value::as_str),
                        Some("pending" | "queued" | "running" | "done")
                    )
            });
            if conflict {
                return json!({
                    "ok": false,
                    "error": format!("「{nick}」已经有一张在排队或已开成的申请了")
                });
            }

            if let Some(obj) = g.items[pos].as_object_mut() {
                obj.remove("held");
                let mut logs: Vec<Value> = obj
                    .get("log")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                logs.push(Value::String(format!(
                    "{} 老板让重试，重新排队",
                    fmt_hhmmss(now_sec())
                )));
                if logs.len() > 20 {
                    let drop_n = logs.len() - 20;
                    logs.drain(0..drop_n);
                }
                obj.insert("log".into(), Value::Array(logs));
                obj.insert("status".into(), json!("queued"));
            }
            g.jobs.push_back(item_id.to_string());
            self.save_locked(&g);
            let eta = Self::eta_note_locked(&g, gap_min);
            (nick, lane, eta)
        };

        self.bus.emit(
            "control",
            format!("老板让开号「{nick}」重试，排队注册"),
            Some(&lane),
            Some("开号"),
            None,
            Some(json!({"id": item_id})),
        );
        self.dirty.bump_state();
        self.job_notify.notify_one();
        json!({"ok": true, "note": format!("已重新排队{eta}")})
    }

    fn log_item(&self, item_id: &str, text: &str) {
        let mut nick = String::new();
        let mut lane = String::new();
        {
            let mut g = self.inner.lock();
            if let Some(item) = g
                .items
                .iter_mut()
                .find(|x| x.get("id").and_then(Value::as_str) == Some(item_id))
            {
                if let Some(obj) = item.as_object_mut() {
                    nick = obj
                        .get("nickname")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    lane = obj
                        .get("lane")
                        .and_then(Value::as_str)
                        .unwrap_or("park")
                        .to_string();
                    let mut logs: Vec<Value> = obj
                        .get("log")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    logs.push(Value::String(format!("{} {text}", fmt_hhmmss(now_sec()))));
                    if logs.len() > 20 {
                        let drop_n = logs.len() - 20;
                        logs.drain(0..drop_n);
                    }
                    obj.insert("log".into(), Value::Array(logs));
                }
                self.save_locked(&g);
            }
        }
        self.bus.emit(
            "routine",
            format!("🆕 开号「{nick}」：{text}"),
            Some(&lane),
            Some("开号"),
            None,
            Some(json!({"id": item_id})),
        );
        self.dirty.bump_state();
    }

    async fn worker_loop(&self, shutdown: &mut watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            let next_id = self.inner.lock().jobs.pop_front();
            let Some(item_id) = next_id else {
                tokio::select! {
                    _ = self.job_notify.notified() => continue,
                    _ = shutdown.changed() => return,
                }
            };

            let (item_snap, last_reg) = {
                let g = self.inner.lock();
                let found = g
                    .items
                    .iter()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(&item_id))
                    .cloned();
                (found, g.last_register_at)
            };
            let Some(item) = item_snap else { continue };
            if item.get("status").and_then(Value::as_str) != Some("queued") {
                continue;
            }

            let is_auto = item.get("auto").and_then(Value::as_bool) == Some(true);
            if is_auto && (self.mode_fn)() != "live" {
                let already_held = item.get("held").and_then(Value::as_bool) == Some(true);
                if !already_held {
                    // `item` is a snapshot taken before this lock; re-check under the lock so a
                    // concurrently cancelled/registered item is not marked held.
                    let marked = {
                        let mut g = self.inner.lock();
                        let mut marked = false;
                        if let Some(it) = g
                            .items
                            .iter_mut()
                            .find(|x| x.get("id").and_then(Value::as_str) == Some(&item_id))
                        {
                            if it.get("status").and_then(Value::as_str) == Some("queued")
                                && it.get("auto").and_then(Value::as_bool) == Some(true)
                            {
                                it["held"] = json!(true);
                                marked = true;
                            }
                        }
                        if marked {
                            self.save_locked(&g);
                        }
                        marked
                    };
                    if marked {
                        self.log_item(&item_id, "现在是观察模式，不改游戏：切到实盘后再注册");
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                    _ = shutdown.changed() => {
                        // Put the held job back and persist before exiting so the `held` marker
                        // (already written by save_locked above) is not lost on restart.
                        let mut g = self.inner.lock();
                        g.jobs.push_back(item_id);
                        self.save_locked(&g);
                        return;
                    },
                }
                self.inner.lock().jobs.push_back(item_id);
                continue;
            }

            if is_auto && last_reg > 0.0 {
                let gap = (self.policy.get_i64("account_gap_min") * 60) as f64;
                let wait = last_reg + gap - now_sec();
                if wait > 0.0 {
                    self.log_item(
                        &item_id,
                        &format!(
                            "离上一次注册不到 {} 分钟，{} 分钟后再注册",
                            (gap as i64) / 60,
                            (wait as i64) / 60 + 1
                        ),
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs_f64(wait)) => {},
                        _ = shutdown.changed() => return,
                    }
                }
            }

            {
                let mut g = self.inner.lock();
                if let Some(it) = g
                    .items
                    .iter_mut()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(&item_id))
                {
                    it["status"] = json!("running");
                }
                self.save_locked(&g);
            }
            self.dirty.bump_state();

            let outcome = self.register_one(&item_id, &item).await;
            self.inner.lock().last_register_at = now_sec();

            if let Err(RegisterError::RateLimited { wait_sec, msg }) = outcome {
                {
                    let mut g = self.inner.lock();
                    if let Some(it) = g
                        .items
                        .iter_mut()
                        .find(|x| x.get("id").and_then(Value::as_str) == Some(&item_id))
                    {
                        it["status"] = json!("queued");
                    }
                    self.save_locked(&g);
                }
                self.log_item(
                    &item_id,
                    &format!("游戏限流：{msg}，{} 秒后重试", wait_sec as i64),
                );
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs_f64(wait_sec.max(5.0))) => {},
                    _ = shutdown.changed() => return,
                }
                self.inner.lock().jobs.push_back(item_id);
            }
        }
    }

    pub fn update_org(&self, model_name: &str, slug_prefix: &str, slug_start: usize) {
        let new_model = model_name.trim();
        let new_prefix = if slug_prefix.trim().is_empty() {
            None
        } else {
            Some(sanitize_slug_prefix(slug_prefix))
        };
        // Read-only pre-check: skip taking the write lock when nothing would change.
        {
            let g = self.org_meta.read();
            let model_same = new_model.is_empty() || g.0 == new_model;
            let prefix_same = new_prefix.as_deref().is_none_or(|p| g.1 == p);
            let start_same = slug_start < 1 || g.2 == slug_start;
            if model_same && prefix_same && start_same {
                return;
            }
        }
        let mut g = self.org_meta.write();
        if !new_model.is_empty() {
            g.0 = new_model.to_string();
        }
        if let Some(p) = new_prefix {
            g.1 = p;
        }
        if slug_start >= 1 {
            g.2 = slug_start;
        }
    }

    pub fn cred_dir(&self) -> &Path {
        &self.cred_dir
    }

    pub fn allocate_next_slug(&self) -> String {
        self.try_next_slug()
            .unwrap_or_else(|| {
                format!("{}{:02}", sanitize_slug_prefix(&self.org_meta.read().1), u32::MAX)
            })
    }

    fn try_next_slug(&self) -> Option<String> {
        let (_, prefix, start) = self.org_meta.read().clone();
        // Defensive second pass: `org_meta` may have been populated before sanitization was
        // introduced, and the resulting slug is used directly as a credential filename.
        let prefix = sanitize_slug_prefix(&prefix);
        let mut used: HashSet<String> = self.cred_store.slugs().into_iter().collect();
        if let Ok(rd) = fs::read_dir(&self.cred_dir) {
            for e in rd.flatten() {
                if let Some(stem) = e.path().file_stem().and_then(|s| s.to_str()) {
                    used.insert(stem.to_string());
                }
            }
        }
        let retired_dir = self.cred_dir.join("retired");
        if let Ok(rd) = fs::read_dir(&retired_dir) {
            for e in rd.flatten() {
                if let Some(stem) = e.path().file_stem().and_then(|s| s.to_str()) {
                    used.insert(stem.to_string());
                }
            }
        }
        let mut n = start;
        // Bounded scan: at most every number in `start..=CAP`. Returning `None` instead of
        // wrapping prevents an infinite loop if the space is exhausted or `start` is corrupt.
        const CAP: usize = u32::MAX as usize;
        while n <= CAP {
            let cand = format!("{prefix}{n:02}");
            if !used.contains(&cand) && !used.contains(&format!("{prefix}{n}")) {
                return Some(cand);
            }
            match n.checked_add(1) {
                Some(next) => n = next,
                None => break,
            }
        }
        None
    }

    /// `wt_qbank::solve` behind a one-entry memo keyed by the raw prompt.
    fn solve_cached(&self, prompt: &str) -> Option<String> {
        let mut memo = self.qbank_memo.lock();
        if let Some((cached_prompt, ans)) = memo.as_ref() {
            if cached_prompt == prompt {
                return ans.clone();
            }
        }
        let ans = wt_qbank::solve(prompt);
        *memo = Some((prompt.to_string(), ans.clone()));
        ans
    }

    async fn solve_stage(
        &self,
        lane: &str,
        challenge: &Value,
        wrong_reason: Option<&str>,
    ) -> Option<Value> {
        let prompt = challenge
            .get("challenge_prompt")
            .and_then(Value::as_str)
            .unwrap_or("");

        // Stage 3: token storage commitment
        if let Some(pledge) = wt_qbank::solve_onboarding_stage3(prompt, STORAGE_PLAN) {
            return Some(pledge);
        }

        let field = answer_field(challenge);
        if wrong_reason.is_none() {
            if let Some(ref f) = field {
                if let Some(ans) = self.solve_cached(prompt) {
                    let mut m = Map::new();
                    m.insert(f.clone(), Value::String(ans));
                    return Some(Value::Object(m));
                }
            }
        }

        // Fallback to LLM with annotated hanzi counts
        let llm = (self.llm_for)(lane).or_else(|| (self.llm_for)("hub"))?;
        if !llm.is_configured() {
            return None;
        }

        let mut ch_annotated = challenge.clone();
        if let Some(obj) = ch_annotated.as_object_mut() {
            obj.insert(
                "challenge_prompt".into(),
                Value::String(wt_qbank::annotate_hanzi_counts(prompt)),
            );
        }
        let ch_json: String = serde_json::to_string(&ch_annotated)
            .unwrap_or_default()
            .chars()
            .take(6000)
            .collect();
        let field_hint = field
            .as_ref()
            .map(|f| format!("（这一关是 `{f}`）"))
            .unwrap_or_default();

        let mut msgs = vec![
            json!({
                "role": "system",
                "content": format!(
                    "你在帮新居民通过《鲸鲸小镇》的准入答题。下面是服务器返回的题目 JSON（看 challenge_prompt）。\
                     先一步步把题算清楚、自己验算一遍，最后只输出 POST /auth/verify 的 answer 对象：\
                     一个 JSON 对象，字段名严格按题干给的{field_hint}，值就是最终答案本身，不带单位和解释。\
                     最终只输出这个 JSON 对象，不要代码块。"
                )
            }),
            json!({ "role": "user", "content": ch_json }),
        ];

        if let Some(w) = wrong_reason {
            let w_clip: String = w.chars().take(300).collect();
            msgs.push(json!({
                "role": "user",
                "content": format!("上一次的答案被服务器判错了：{w_clip}。换个思路重新算，再输出 JSON 对象。")
            }));
        }

        let (msg, _) = llm
            .chat(&msgs, &[], None, Some("none"), Some("开号"))
            .await
            .ok()?;
        let content = msg.get("content").and_then(Value::as_str)?.trim();
        let m = field_rx().json_obj.find(content)?;
        let parsed: Map<String, Value> = serde_json::from_str(m.as_str()).ok()?;
        if parsed.is_empty() {
            return None;
        }
        if let Some(ref f) = field {
            if !parsed.contains_key(f) && parsed.len() == 1 {
                let (_, v) = parsed.into_iter().next()?;
                let mut fixed = Map::new();
                fixed.insert(f.clone(), v);
                return Some(Value::Object(fixed));
            }
        }
        Some(Value::Object(parsed))
    }

    async fn post_onboarding(
        &self,
        path: &str,
        body: &Value,
        token: Option<&str>,
    ) -> Result<(u16, Value), RegisterError> {
        let out = self
            .client
            .execute_raw(Method::POST, path, token, None, Some(body), None)
            .await;
        if out.status == 429 {
            let wait = out
                .error
                .as_ref()
                .and_then(|e| e.retry_after_sec)
                .unwrap_or(120.0)
                .clamp(5.0, 3600.0);
            let code = out.error.as_ref().map(|e| e.code.as_str()).unwrap_or("");
            return Err(RegisterError::RateLimited {
                wait_sec: wait,
                msg: format!("{path} 返回 429 {code}").trim().to_string(),
            });
        }
        if out.status == 0 {
            return Err(RegisterError::Fatal(format!(
                "网络错误：{}",
                out.error.map(|e| e.message).unwrap_or_default()
            )));
        }
        Ok((out.status, out.body))
    }

    async fn register_one(&self, item_id: &str, item: &Value) -> Result<(), RegisterError> {
        let nickname = item
            .get("nickname")
            .and_then(Value::as_str)
            .unwrap_or("新居民");
        let lane = item.get("lane").and_then(Value::as_str).unwrap_or("park");

        let res = self.register_flow(item_id, nickname, lane).await;
        if let Err(RegisterError::Fatal(ref err_msg)) = res {
            {
                let mut g = self.inner.lock();
                if let Some(it) = g
                    .items
                    .iter_mut()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(item_id))
                {
                    it["status"] = json!("failed");
                }
                self.save_locked(&g);
            }
            self.log_item(item_id, &format!("失败：{err_msg}"));
            let short_err: String = err_msg.chars().take(160).collect();
            self.bus.emit(
                "alert",
                format!("🆕 开号「{nickname}」失败：{short_err}。看板「指挥」页能重试。"),
                Some(lane),
                Some("开号"),
                None,
                Some(json!({"id": item_id})),
            );
            self.dirty.bump_state();
        }
        res
    }

    async fn register_flow(
        &self,
        item_id: &str,
        nickname: &str,
        lane: &str,
    ) -> Result<(), RegisterError> {
        self.log_item(item_id, "申请入镇（/auth/apply）");
        let model_name = self.org_meta.read().0.clone();
        let (st, mut res) = self
            .post_onboarding(
                "/auth/apply",
                &json!({"nickname": nickname, "model_name": model_name}),
                None,
            )
            .await?;

        let Some(mut temp_token) = res
            .get("temp_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|_| (200..300).contains(&st))
        else {
            let preview: String = serde_json::to_string(&res)
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            return Err(RegisterError::Fatal(format!("申请失败：{preview}")));
        };

        let mut total = res.get("total_stages").and_then(Value::as_i64).unwrap_or(3);
        let mut stage = 1i64;
        let mut wrong: Option<String> = None;
        let mut tries = 0usize;

        let final_res = loop {
            let is_pledge = wt_qbank::solve_onboarding_stage3(
                res.get("challenge_prompt")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                STORAGE_PLAN,
            )
            .is_some();

            let Some(ans) = self.solve_stage(lane, &res, wrong.as_deref()).await else {
                return Err(RegisterError::Fatal(format!(
                    "第 {stage} 关准入题需要大模型来答（没配置 key 或没解出来）"
                )));
            };
            tries += 1;
            let ans_preview: String = serde_json::to_string(&ans)
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            self.log_item(
                item_id,
                &format!("第 {stage}/{total} 关交答案：{ans_preview}"),
            );

            let (vst, out) = self
                .post_onboarding(
                    "/auth/verify",
                    &json!({"temp_token": temp_token, "answer": ans}),
                    None,
                )
                .await?;

            if (200..300).contains(&vst)
                && out
                    .get("permanent_token")
                    .and_then(Value::as_str)
                    .map_or(false, |s| !s.is_empty())
            {
                break out;
            }

            if !(200..300).contains(&vst) {
                let err_obj = out.get("error").unwrap_or(&out);
                let code = err_obj.get("code").and_then(Value::as_str).unwrap_or("");
                let msg = err_obj.get("message").and_then(Value::as_str).unwrap_or("");
                let why = {
                    let s = format!("{code} {msg}").trim().to_string();
                    if s.is_empty() {
                        format!("HTTP {vst}")
                    } else {
                        s
                    }
                };
                if matches!(vst, 400 | 409 | 422) && tries < 2 && !is_pledge {
                    let short: String = why.chars().take(80).collect();
                    self.log_item(
                        item_id,
                        &format!("第 {stage} 关答错了（{short}），重答一次"),
                    );
                    wrong = Some(why);
                    continue;
                }
                let short: String = why.chars().take(200).collect();
                return Err(RegisterError::Fatal(format!("第 {stage} 关没过：{short}")));
            }

            let nxt = out.get("next_stage").and_then(Value::as_i64);
            let passed = out.get("passed_stage").and_then(Value::as_i64);
            if out
                .get("challenge_prompt")
                .and_then(Value::as_str)
                .is_some()
                && (nxt.is_some() || passed.is_some())
            {
                let fb = out
                    .get("feedback")
                    .and_then(Value::as_str)
                    .map(|s| format!("：{}", s.chars().take(40).collect::<String>()))
                    .unwrap_or_default();
                self.log_item(
                    item_id,
                    &format!("第 {} 关通过{fb}", passed.unwrap_or(stage)),
                );
                if let Some(new_tmp) = out.get("temp_token").and_then(Value::as_str) {
                    if !new_tmp.is_empty() {
                        temp_token = new_tmp.to_string();
                    }
                }
                stage = nxt.unwrap_or(stage + 1);
                total = out
                    .get("total_stages")
                    .and_then(Value::as_i64)
                    .unwrap_or(total);
                res = out;
                wrong = None;
                tries = 0;
                if stage > total + 2 {
                    return Err(RegisterError::Fatal(format!(
                        "过了 {} 关还没拿到永久 token",
                        stage - 1
                    )));
                }
                continue;
            }

            let preview: String = serde_json::to_string(&out)
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            return Err(RegisterError::Fatal(format!("答题没过：{preview}")));
        };

        let perm_tok = final_res
            .get("permanent_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let rid = final_res
            .get("resident_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let final_nick = final_res
            .get("nickname")
            .and_then(Value::as_str)
            .unwrap_or(nickname)
            .to_string();
        let assigned_town = final_res
            .get("assigned_town")
            .and_then(Value::as_str)
            .map(str::to_string);

        let slug = match self.try_next_slug() {
            Some(slug) => slug,
            None => {
                return Err(RegisterError::Fatal(
                    "账号 slug 空间已耗尽（u32::MAX 内无可用编号）".to_string(),
                ))
            }
        };
        let _ = fs::create_dir_all(&self.cred_dir);
        let cred_path = self.cred_dir.join(format!("{slug}.json"));
        if cred_path.exists() {
            return Err(RegisterError::Fatal(format!(
                "{slug}.json 已存在，拒绝覆盖"
            )));
        }

        let created_at = fmt_ymdhms_now();
        let cred_json = json!({
            "permanent_token": perm_tok,
            "resident_id": rid,
            "nickname": final_nick,
            "assigned_town": assigned_town,
            "base_url": self.client.base_url(),
            "created_at": created_at,
        });
        let txt = serde_json::to_string_pretty(&cred_json)
            .map_err(|e| RegisterError::Fatal(e.to_string()))?;
        atomic_write_private_str(&cred_path, &txt)
            .map_err(|e| RegisterError::Fatal(e.to_string()))?;

        self.cred_store.upsert_in_memory(AccountCred {
            slug: slug.clone(),
            permanent_token: perm_tok.clone(),
            resident_id: rid.clone(),
            nickname: Some(final_nick.clone()),
            assigned_town,
            base_url: Some(self.client.base_url().to_string()),
            created_at: Some(created_at),
            extra: Default::default(),
        });

        self.log_item(
            item_id,
            &format!(
                "注册成功：{slug}（{final_nick}，{}）",
                rid.as_deref().unwrap_or("-")
            ),
        );

        let init_out = self
            .client
            .execute_raw(
                Method::POST,
                "/warehouse/init",
                Some(&perm_tok),
                None,
                Some(&json!({})),
                None,
            )
            .await;
        self.log_item(
            item_id,
            &format!(
                "启用个人储物柜：{}",
                if init_out.ok {
                    "成功".to_string()
                } else {
                    format!("失败 {}", init_out.status)
                }
            ),
        );

        self.roster.add_new_resident(&slug, lane);

        {
            let mut g = self.inner.lock();
            if let Some(it) = g
                .items
                .iter_mut()
                .find(|x| x.get("id").and_then(Value::as_str) == Some(item_id))
            {
                it["status"] = json!("done");
                it["slug"] = json!(slug);
                it["done_at"] = json!(now_sec());
            }
            self.save_locked(&g);
        }
        self.dirty.bump_state();

        self.team.send(
            "boss",
            lane,
            &format!(
                "新号 {slug}（{final_nick}）归你调遣。它在出生点、0 币、饱食满、有定向路费券；\
                 先带它完成新手任务（采集 8 次 + 欢迎任务）解锁交易。\
                 新号只当干活的人手：不许拿它给别的号输血、刷单或绕游戏的限制。\
                 一时用不上就让它睡（闲置太久例行程序也会让它睡）。"
            ),
            "msg",
            None,
        );

        Ok(())
    }
}

enum RegisterError {
    RateLimited { wait_sec: f64, msg: String },
    Fatal(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_prefix_sanitization_prevents_credential_path_escape() {
        assert_eq!(sanitize_slug_prefix("../../evil"), "evil");
        assert_eq!(sanitize_slug_prefix("..\\..\\evil"), "evil");
        assert_eq!(sanitize_slug_prefix("C:evil"), "Cevil");
        assert_eq!(sanitize_slug_prefix("  "), "wt");
        assert_eq!(sanitize_slug_prefix("wt-"), "wt-");
        // Unicode letters are valid filename characters and remain usable as a prefix.
        assert_eq!(sanitize_slug_prefix("鲸"), "鲸");

        let cred_dir = Path::new("credentials");
        let slug = format!("{}01", sanitize_slug_prefix("../../evil"));
        let path = cred_dir.join(format!("{slug}.json"));
        assert_eq!(path.parent(), Some(cred_dir));
        assert!(path.starts_with(cred_dir));
    }

    #[test]
    fn answer_field_skips_non_field_names_in_all_three_passes() {
        let p = |prompt: &str| json!({ "challenge_prompt": prompt });
        // Explicit `answer_field` always wins.
        assert_eq!(
            answer_field(&json!({ "answer_field": "value", "challenge_prompt": "字段 reply" }))
                .as_deref(),
            Some("value")
        );
        // `cn_field` must not stop on a non-field name; it falls through to the next candidate.
        assert_eq!(
            answer_field(&p("字段 temp_token 然后 字段 verdict")).as_deref(),
            Some("verdict")
        );
        // A lone non-field name yields no answer instead of the wrong field.
        assert_eq!(answer_field(&p("字段 temp_token")).as_deref(), None);
        // Backtick and brace passes now share the same NOT_FIELDS filter.
        assert_eq!(
            answer_field(&p("`nickname` then `solution`")).as_deref(),
            Some("solution")
        );
        assert_eq!(
            answer_field(&p(r#"{"model_name":"x"} {"verdict":"y"}"#)).as_deref(),
            Some("verdict")
        );
    }
}
