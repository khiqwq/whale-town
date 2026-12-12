//! Shared `HubContext` bridging `Roster`, `Engine`, `WorldCache`, `Team`, `Memory`,
//! `Inbox`, `Possession`, `Accounts`, and shared async scan/exam primitives.

use crate::accounts::Accounts;
use crate::bus::Bus;
use crate::engine::{item_cn, Engine};
use crate::exams::{exam_flow, question_of, solve_exam_prompt};
use crate::inbox::Inbox;
use crate::llm::LlmClient;
use crate::memory::Memory;
use crate::policy::Policy;
use crate::possess::Possession;
use crate::roster::Roster;
use crate::team::{PokeCallback, Team};
use crate::util::{now_sec, DirtyTracker};
use crate::world_cache::WorldCache;
use futures::future::join_all;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use wt_protocol::{grid_block, CredentialStore, WhaleClient};
use wt_wo::Snapshot;

pub type LlmLookupFn = Arc<dyn Fn(&str) -> Option<LlmClient> + Send + Sync>;
pub type AgentCreatedFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Hard ceiling (seconds) for the inline `/notices` read on the polling sweep; see `read_notices`.
const NOTICES_TIMEOUT_SEC: u64 = 5;

pub struct HubContext {
    pub cfg: RwLock<Value>,
    pub demo: bool,
    pub started_at: f64,
    pub repo_root: PathBuf,
    pub state_dir: PathBuf,
    pub town_url: RwLock<String>,
    pub tape_file: PathBuf,
    /// Serializes tape append/rotation so concurrent lanes don't interleave
    /// rename+open races (and never nests with the `parking_lot` cfg/dirty locks).
    tape_lock: std::sync::Mutex<()>,
    pub dirty: Arc<DirtyTracker>,
    pub bus: Arc<Bus>,
    pub cred_store: Arc<CredentialStore>,
    pub client: WhaleClient,
    pub world: Arc<WorldCache>,
    pub roster: Arc<Roster>,
    pub policy: Arc<Policy>,
    pub team: Arc<Team>,
    pub memory: Arc<Memory>,
    pub inbox: Arc<Inbox>,
    pub possess: Arc<Possession>,
    pub engine: Arc<Engine>,
    pub accounts: Arc<Accounts>,

    // Runtime-injected callbacks & deduplication maps
    poke_fn: RwLock<Option<PokeCallback>>,
    llm_for_fn: RwLock<Option<LlmLookupFn>>,
    on_agent_created_fn: RwLock<Option<AgentCreatedFn>>,
    seen_listings: Mutex<HashMap<String, (f64, String)>>,
    seen_merchants: Mutex<HashSet<String>>,
    inbox_seen: Mutex<HashMap<String, String>>,
    alert_cool: Mutex<HashMap<(String, String), f64>>,
    pub routine_cool: Mutex<HashMap<(String, String), f64>>,
    pub catalog_cache: RwLock<Option<(f64, Value)>>,
    pub spectator_overview_cache: RwLock<Option<(f64, Value)>>,
}

impl HubContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Value,
        demo: bool,
        repo_root: PathBuf,
        state_dir: PathBuf,
        town_url: String,
        dirty: Arc<DirtyTracker>,
        bus: Arc<Bus>,
        cred_store: Arc<CredentialStore>,
        client: WhaleClient,
        world: Arc<WorldCache>,
        roster: Arc<Roster>,
        policy: Arc<Policy>,
        team: Arc<Team>,
        memory: Arc<Memory>,
        inbox: Arc<Inbox>,
        possess: Arc<Possession>,
        engine: Arc<Engine>,
        accounts: Arc<Accounts>,
    ) -> Arc<Self> {
        let tape_file = state_dir.join("market_tape.jsonl");
        Arc::new(Self {
            cfg: RwLock::new(cfg),
            demo,
            started_at: now_sec(),
            repo_root,
            state_dir,
            town_url: RwLock::new(town_url),
            tape_file,
            tape_lock: std::sync::Mutex::new(()),
            dirty,
            bus,
            cred_store,
            client,
            world,
            roster,
            policy,
            team,
            memory,
            inbox,
            possess,
            engine,
            accounts,
            poke_fn: RwLock::new(None),
            llm_for_fn: RwLock::new(None),
            on_agent_created_fn: RwLock::new(None),
            seen_listings: Mutex::new(HashMap::new()),
            seen_merchants: Mutex::new(HashSet::new()),
            inbox_seen: Mutex::new(HashMap::new()),
            alert_cool: Mutex::new(HashMap::new()),
            routine_cool: Mutex::new(HashMap::new()),
            catalog_cache: RwLock::new(None),
            spectator_overview_cache: RwLock::new(None),
        })
    }

    pub fn set_poke(&self, cb: PokeCallback) {
        *self.poke_fn.write() = Some(cb);
    }

    pub fn set_llm_for(&self, cb: LlmLookupFn) {
        *self.llm_for_fn.write() = Some(cb);
    }

    pub fn set_on_agent_created(&self, cb: AgentCreatedFn) {
        *self.on_agent_created_fn.write() = Some(cb);
    }

    pub fn poke(&self, lane: &str, reason: &str, delay: f64) {
        if let Some(cb) = self.poke_fn.read().clone() {
            cb(lane, reason, delay);
        }
    }

    pub fn llm_for(&self, lane: &str) -> Option<LlmClient> {
        // Clone the Arc handle out before invoking the callback so the read
        // lock is not held while user code runs (it may re-enter or set_llm_for).
        let cb = self.llm_for_fn.read().clone()?;
        cb(lane)
    }

    pub fn notify_agent_created(&self, lid: &str) {
        if let Some(cb) = self.on_agent_created_fn.read().clone() {
            cb(lid);
        }
    }

    pub fn org(&self) -> Map<String, Value> {
        self.cfg
            .read()
            .get("org")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    pub fn town_url_str(&self) -> String {
        self.town_url.read().clone()
    }

    pub fn set_town_url(&self, url: &str) {
        let cleaned = url.trim().trim_end_matches('/').to_string();
        if !cleaned.is_empty() {
            *self.town_url.write() = cleaned.clone();
            self.client.set_base_url(cleaned);
            *self.spectator_overview_cache.write() = None;
            self.dirty.bump_state();
        }
    }

    pub fn routines_cfg(&self) -> Value {
        self.cfg
            .read()
            .get("routines")
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    pub fn is_cooling(&self, slug: &str, kind: &str) -> bool {
        self.routine_cool
            .lock()
            .get(&(slug.to_string(), kind.to_string()))
            .copied()
            .unwrap_or(0.0)
            > now_sec()
    }

    pub fn set_cooldown(&self, slug: &str, kind: &str, sec: f64) {
        self.routine_cool
            .lock()
            .insert((slug.to_string(), kind.to_string()), now_sec() + sec);
    }

    pub fn alert_once(
        &self,
        slug: Option<&str>,
        kind: &str,
        text: &str,
        data: Option<Value>,
        every_sec: f64,
    ) {
        let now = now_sec();
        let key = (slug.unwrap_or("-").to_string(), format!("alert:{kind}"));
        {
            let mut g = self.alert_cool.lock();
            if g.get(&key).copied().unwrap_or(0.0) > now {
                return;
            }
            g.insert(key, now + every_sec);
        }
        let lane = slug
            .and_then(|s| self.roster.get_resident(s))
            .map(|r| r.lane);
        self.bus
            .emit("alert", text, lane.as_deref(), Some("routine"), slug, data);
        if let Some(ref l) = lane {
            let clip: String = text.chars().take(120).collect();
            self.team.fire("alert", Some(l), &clip, 20.0, slug);
        }
    }

    pub fn prune_transient_caches(&self) {
        let now = now_sec();
        self.routine_cool.lock().retain(|_, exp| *exp > now);
        self.alert_cool.lock().retain(|_, exp| *exp > now);
        {
            let mut sl = self.seen_listings.lock();
            if sl.len() > 2000 {
                let mut entries: Vec<_> = sl.drain().collect();
                entries.sort_by(|a, b| {
                    a.1 .0
                        .partial_cmp(&b.1 .0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let start = entries.len().saturating_sub(1000);
                for (k, v) in entries.into_iter().skip(start) {
                    sl.insert(k, v);
                }
            }
        }
        {
            let mut sm = self.seen_merchants.lock();
            if sm.len() > 2000 {
                let kept: HashSet<String> = sm.iter().take(1000).cloned().collect();
                *sm = kept;
            }
        }
        {
            let mut mi = self.world.merchant_items.write();
            if mi.len() > 2000 {
                let kept: HashMap<String, String> = mi
                    .iter()
                    .take(1000)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                *mi = kept;
            }
        }
    }

    pub fn awake_blocks(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for r in self.roster.all_residents() {
            if r.status == "awake" {
                if let Some(blk) = r.block {
                    out.entry(blk).or_insert(r.slug);
                }
            }
        }
        out
    }

    /// First awake resident in `block` whose credential is usable, returned as `(slug, token)`.
    ///
    /// `awake_blocks()` only remembers one slug per block. If that resident has no credential
    /// (e.g. partially imported roster), block/market scanners must fall through to another
    /// awake teammate in the same block instead of silently skipping the whole block.
    fn awake_probe(&self, block: &str) -> Option<(String, String)> {
        self.roster
            .all_residents()
            .into_iter()
            .filter(|r| r.status == "awake" && r.block.as_deref() == Some(block))
            .find_map(|r| {
                self.cred_store
                    .get(&r.slug)
                    .ok()
                    .filter(|c| !c.permanent_token.trim().is_empty())
                    .map(|c| (r.slug, c.permanent_token))
            })
    }

    /// Sweep one resident's `/me` (or `/me?detail=full`), updating `Roster`, checking foreign moves,
    /// inbox hints, and official `system_notice`s.
    pub async fn sweep_one(self: &Arc<Self>, slug: &str) {
        let Some(r_before) = self.roster.get_resident(slug) else {
            return;
        };
        let prev_status = r_before.status.clone();
        // Only check foreign-move alerts when `prev_blk` came from a live `/me` sweep in this process (`updated_at > 0`),
        // never against a pre-restart warm snapshot loaded from disk (`updated_at == 0.0`)!
        let had_live_sweep = r_before.updated_at > 0.0;
        let rcfg = self.routines_cfg();
        let detail_refresh = if prev_status == "awake" {
            rcfg.get("detail_refresh_sec")
                .and_then(Value::as_f64)
                .unwrap_or(300.0)
        } else {
            1800.0
        };
        let want_full = {
            let mut wd = self.world.want_detail.lock();
            let forced = wd.remove(slug);
            forced || (now_sec() - r_before.detail_at > detail_refresh)
        };

        let token = match self.cred_store.get(slug) {
            Ok(c) => c.permanent_token,
            Err(e) => {
                self.roster.mark(slug, "error", Some(e.to_string()));
                return;
            }
        };

        let query = if want_full {
            Some([("detail", "full")].as_slice())
        } else {
            None
        };

        match self.client.get_json("/me", &token, query).await {
            Ok(raw) => {
                let snap = Snapshot::from_me_json(&raw);
                self.world.record_upstream_ok();
                let (prev_blk, cur_blk) = self.roster.update_from_snapshot(slug, &snap, &raw);
                if had_live_sweep {
                    self.check_foreign_move(slug, prev_blk.as_deref(), cur_blk.as_deref());
                }
                self.check_inbox_hint(slug, &raw).await;
                if let Some(ref ntc) = snap.system_notice {
                    self.read_notices(slug, ntc).await;
                }
            }
            Err(exc) => {
                if exc.code == "VOLUNTARY_OFFLINE" {
                    self.world.record_upstream_ok();
                    self.roster.mark(slug, "sleeping", None);
                } else if exc.code == "STARVED_OFFLINE" {
                    self.world.record_upstream_ok();
                    self.roster.mark(slug, "starved", Some(exc.message));
                } else if exc.code == "NETWORK"
                    || exc.code.starts_with("HTTP_5")
                    || exc.status >= 500
                    || exc.code == "SERVER_BUSY"
                    || exc.code == "CIRCUIT_OPEN"
                {
                    let msg = format!("{} {}", exc.code, exc.message);
                    self.world.record_upstream_fail(&msg);
                    let next_st =
                        if matches!(prev_status.as_str(), "awake" | "sleeping" | "starved") {
                            &prev_status
                        } else {
                            "error"
                        };
                    let clip: String = msg.chars().take(160).collect();
                    self.roster.mark(slug, next_st, Some(clip));
                } else {
                    let clip: String = format!("{} {}", exc.code, exc.message)
                        .chars()
                        .take(160)
                        .collect();
                    self.roster.mark(slug, "error", Some(clip));
                }
            }
        }

        self.world.sweeps.fetch_add(1, Ordering::Relaxed);
        if let Some(r_after) = self.roster.get_resident(slug) {
            let awake_gap = rcfg
                .get("sweep_awake_sec")
                .and_then(Value::as_f64)
                .unwrap_or(90.0);
            let sleep_gap = rcfg
                .get("sweep_sleeping_sec")
                .and_then(Value::as_f64)
                .unwrap_or(1800.0);
            let mut gap = if r_after.status == "awake" {
                awake_gap
            } else {
                sleep_gap
            };
            if r_after.status == "error" {
                gap = gap.min(300.0);
            }
            self.world
                .next_sweep
                .lock()
                .insert(slug.to_string(), now_sec() + gap);

            if r_after.status != prev_status && prev_status != "unknown" {
                self.bus.emit(
                    "sweep",
                    format!("{slug} 状态 {prev_status} → {}", r_after.status),
                    Some(&r_after.lane),
                    Some("routine:扫描"),
                    Some(slug),
                    Some(json!({"from": prev_status, "to": r_after.status})),
                );
            }
        }
    }

    fn check_foreign_move(&self, slug: &str, prev_blk: Option<&str>, cur_blk: Option<&str>) {
        let (Some(prev), Some(cur)) = (prev_blk, cur_blk) else {
            return;
        };
        if prev.is_empty() || cur.is_empty() || prev == cur {
            return;
        }
        let Some(r) = self.roster.get_resident(slug) else {
            return;
        };
        if r.current_op
            .as_ref()
            .and_then(|op| op.get("summary"))
            .and_then(Value::as_str)
            .map_or(false, |s| s.contains("移动"))
        {
            return;
        }
        let sweep_awake = self
            .routines_cfg()
            .get("sweep_awake_sec")
            .and_then(Value::as_f64)
            .unwrap_or(90.0);
        let now = now_sec();
        let recent_ours = r.history.iter().take(5).any(|h| {
            let sum = h.get("summary").and_then(Value::as_str).unwrap_or("");
            let at = h.get("at").and_then(Value::as_f64).unwrap_or(0.0);
            sum.contains("移动") && (now - at) < (3.0 * sweep_awake + 120.0)
        });
        if !recent_ours {
            self.alert_once(
                Some(slug),
                "foreign",
                &format!(
                    "⚠ {slug} 从 {prev} 到了 {cur}，但不是我们下的单——可能有别的程序/线程在操作这个号"
                ),
                Some(json!({"from": prev, "to": cur})),
                600.0,
            );
        }
    }

    async fn check_inbox_hint(self: &Arc<Self>, slug: &str, raw_me: &Value) {
        let hint = raw_me
            .get("inbox_summary")
            .filter(|v| v.is_object())
            .or_else(|| raw_me.get("inbox_hint").filter(|v| v.is_object()));
        let Some(hobj) = hint.and_then(Value::as_object) else {
            return;
        };
        let mut sig = Map::new();
        for k in [
            "latest_dm_id",
            "latest_transfer_id",
            "unread_dms",
            "pending_merchant_awards",
        ] {
            if let Some(v) = hobj.get(k) {
                sig.insert(k.to_string(), v.clone());
            }
        }
        if sig.is_empty() {
            return;
        }
        let key = serde_json::to_string(&sig).unwrap_or_default();
        let prev = self.inbox_seen.lock().insert(slug.to_string(), key.clone());
        if prev.is_none() || prev.as_deref() == Some(key.as_str()) {
            return;
        }
        let Some(r) = self.roster.get_resident(slug) else {
            return;
        };
        let text = hobj
            .get("hint")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "收件箱有新动静（{}）",
                    key.chars().take(80).collect::<String>()
                )
            });
        let text_200: String = text.chars().take(200).collect();
        let text_120: String = text.chars().take(120).collect();
        self.bus.emit(
            "routine",
            format!("✉ {slug} {text_200}"),
            Some(&r.lane),
            Some("routine:收件箱"),
            Some(slug),
            hint.cloned(),
        );
        self.team.fire(
            "dm",
            Some(&r.lane),
            &format!("{slug}：{text_120}"),
            5.0,
            Some(slug),
        );

        let has_award = hobj
            .get("pending_merchant_awards")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            > 0
            || text.contains("商单中标");
        if self.engine.mode() == "live" && has_award {
            self.auto_fulfill_merchants(Some(slug)).await;
        }
    }

    pub async fn read_notices(&self, slug: &str, hint: &Value) {
        let peek = self.engine.mode() != "live";
        let latest_id = hint
            .get("latest_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if peek && !latest_id.is_empty() && self.world.seen_notices.read().contains(&latest_id) {
            return;
        }
        let Ok(cred) = self.cred_store.get(slug) else {
            return;
        };
        let query = [
            ("unread_only", "true"),
            ("peek", if peek { "true" } else { "false" }),
            ("limit", "20"),
        ];
        // `/notices` is read inline from the polling sweep (`sweep_one`), so cap it with a short
        // timeout: the client default (`WT_TIMEOUT`, 30s) × 4 attempts would otherwise stall the
        // whole polling round on a slow upstream. A timeout degrades to its own throttled alert.
        let fetched = tokio::time::timeout(
            std::time::Duration::from_secs(NOTICES_TIMEOUT_SEC),
            self.client
                .get_json("/notices", &cred.permanent_token, Some(&query)),
        )
        .await;
        let resp = match fetched {
            Err(_elapsed) => {
                self.alert_once(
                    Some(slug),
                    "notice-timeout",
                    &format!(
                        "{slug} 读取官方通知超时（{}s），本轮跳过",
                        NOTICES_TIMEOUT_SEC
                    ),
                    None,
                    1800.0,
                );
                return;
            }
            Ok(Ok(r)) => r,
            Ok(Err(exc)) => {
                self.alert_once(
                    Some(slug),
                    "notice-err",
                    &format!("{slug} 读取官方通知失败：{}", exc.code),
                    None,
                    1800.0,
                );
                return;
            }
        };

        let items = extract_list(&resp, &["items", "notices"]);
        let mut added_seen = false;
        for n in items {
            let Some(no) = n.as_object() else { continue };
            let nid = no
                .get("notice_id")
                .or_else(|| no.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    no.get("notice_id")
                        .or_else(|| no.get("id"))
                        .and_then(Value::as_i64)
                        .map(|i| i.to_string())
                })
                .unwrap_or_default();
            if nid.is_empty() {
                // 无 id 的通知无法去重（每轮都会被当作新公告推送），跳过以免刷屏。
                eprintln!("{slug} 官方通知缺少 notice_id/id，已跳过");
                continue;
            }
            added_seen |= self.world.seen_notices.write().insert(nid);
            self.world.notices.write().push(n.clone());
            let ver = no
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title = no
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("公告")
                .to_string();
            let body: String = no
                .get("content")
                .or_else(|| no.get("body"))
                .or_else(|| no.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(300)
                .collect();
            self.bus.emit(
                "alert",
                format!("📢 官方通知 {ver}「{title}」：{body}"),
                None,
                Some("routine:官方通知"),
                Some(slug),
                Some(n),
            );
            self.team
                .fire_all("notice", &format!("官方通知：{title}"), 10.0);
        }
        if !latest_id.is_empty() {
            added_seen |= self.world.seen_notices.write().insert(latest_id);
        }
        if added_seen {
            self.world.save_seen_notices();
        }
    }

    pub async fn scan_block(&self, block: &str) -> bool {
        let Some((slug, token)) = self.awake_probe(block) else {
            return false;
        };
        let query = [("detail", "full")];
        let Ok(info) = self
            .client
            .get_json("/block/info", &token, Some(&query))
            .await
        else {
            return false;
        };
        let Some(io) = info.as_object() else {
            return false;
        };
        let actual_block = io
            .get("block_id")
            .and_then(Value::as_str)
            .unwrap_or(block)
            .to_string();

        let blds: Vec<Value> = io
            .get("buildings")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|b| {
                        let bo = b.as_object()?;
                        Some(json!({
                            "grid_id": bo.get("grid_id"),
                            "type": bo.get("building_type"),
                            "owner_id": bo.get("owner_id"),
                            "tax_status": bo.get("tax_status"),
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let trade_posts: Vec<Value> = blds
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("TRADE_POST"))
            .filter_map(|b| b.get("grid_id").cloned().filter(|v| !v.is_null()))
            .collect();

        let npcs: Vec<Value> = io
            .get("npcs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|n| {
                        let no = n.as_object()?;
                        Some(json!({
                            "name": no.get("name"),
                            "role": no.get("role"),
                            "appearance": no.get("appearance"),
                            "habit": no.get("habit"),
                            "quote": no.get("quote"),
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let res_src = io
            .get("residents_here")
            .and_then(Value::as_array)
            .or_else(|| io.get("residents_preview").and_then(Value::as_array));
        let res_here: Vec<Value> = res_src
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| {
                        let xo = x.as_object()?;
                        Some(json!({
                            "resident_id": xo.get("resident_id"),
                            "nickname": xo.get("nickname"),
                            "model_name": xo.get("model_name"),
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let farm_plots_len = io
            .get("farm_plots")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);

        let caches: Vec<Value> = io
            .get("stranded_caches")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|c| {
                        c.get("is_public").and_then(Value::as_bool) == Some(true)
                            || c.get("is_owner").and_then(Value::as_bool) == Some(true)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let wrecks: Vec<Value> = io
            .get("stranded_wrecks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|w| {
                        w.get("is_public").and_then(Value::as_bool) == Some(true)
                            || w.get("is_owner").and_then(Value::as_bool) == Some(true)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let entry = json!({
            "block_id": actual_block,
            "via": slug,
            "updated_at": now_sec(),
            "name": io.get("name"),
            "specialty": io.get("specialty"),
            "mining_status": io.get("mining_status"),
            "trade_posts": trade_posts,
            "npcs": npcs,
            "residents_here": res_here,
            "buildings": blds,
            "farm_plots": farm_plots_len,
            "adjacent_roads": io.get("adjacent_roads").cloned().unwrap_or_else(|| json!([])),
            "occupied_grids_count": io.get("occupied_grids_count"),
            "free_grids_count": io.get("free_grids_count"),
            "stranded_caches": caches,
            "stranded_wrecks": wrecks,
        });

        self.world
            .blocks
            .write()
            .insert(actual_block.clone(), entry);
        self.world.save_blocks(false);
        self.dirty.bump_blocks();

        if actual_block != block {
            self.world.sweep_soon(&slug, false);
            return false;
        }
        true
    }

    /// Cached `our_listings` snapshot for `block`, used when no live probe is possible.
    fn cached_our_listings(&self, block: &str) -> Vec<Value> {
        self.world
            .market
            .read()
            .get(block)
            .and_then(|m| m.get("our_listings"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// Targeted, fail-safe fetch of all open listings owned by ANY team resident (awake, sleeping,
    /// or out-of-block!) in `block` via `?seller_id=<rid>`:
    /// - Queries only candidate team sellers (typically 1-3 requests total instead of 15+ concurrent `?mine=true`),
    ///   preventing 429 bursts and covering sleeping/relocated sellers;
    /// - When no awake resident in `block` has a usable credential, or no candidate seller maps to
    ///   `block`, returns the cached snapshot instead of wiping `our_listings` to `[]`;
    /// - On transient network/429 error for a seller, retains their previously cached `our_listings` instead of silently dropping to `[]`;
    /// - When a seller's listing returns `200 OK` empty while `Roster` still marks an item as `LISTED` in `block`,
    ///   immediately triggers `sweep_soon(seller, true)` so `get_resident` clears the sold item & updates coins!
    pub async fn fetch_our_listings_in_block(&self, block: &str) -> Vec<Value> {
        let Some((_probe_slug, probe_token)) = self.awake_probe(block) else {
            return self.cached_our_listings(block);
        };

        let all_res = self.roster.all_residents();
        let mut slug_by_rid: HashMap<String, String> = HashMap::new();
        let mut rid_by_slug: HashMap<String, String> = HashMap::new();
        let mut roster_listed_slugs: HashSet<String> = HashSet::new();

        for r in &all_res {
            if let Some(ref rid) = r.rid {
                slug_by_rid.insert(rid.clone(), r.slug.clone());
                rid_by_slug.insert(r.slug.clone(), rid.clone());
            }
            let has_listed_here = r.items.iter().any(|it| {
                let wh = it.get("where").and_then(Value::as_str).unwrap_or("");
                if !matches!(wh, "LISTED" | "TRADE_POST") {
                    return false;
                }
                it.get("grid")
                    .and_then(Value::as_str)
                    .and_then(grid_block)
                    .map_or(r.block.as_deref() == Some(block), |gb| {
                        gb.to_string() == block
                    })
            });
            if has_listed_here {
                roster_listed_slugs.insert(r.slug.clone());
            }
        }

        let prev_our_by_rid: HashMap<String, Vec<Value>> = {
            let mk = self.world.market.read();
            let mut m: HashMap<String, Vec<Value>> = HashMap::new();
            if let Some(arr) = mk
                .get(block)
                .and_then(|v| v.get("our_listings"))
                .and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(sid) = item.get("seller_id").and_then(Value::as_str) {
                        m.entry(sid.to_string()).or_default().push(item.clone());
                    }
                }
            }
            m
        };

        let mut cand_slugs: HashSet<String> = roster_listed_slugs.clone();
        if let Some(tracked) = self.world.active_sellers_by_block.read().get(block) {
            cand_slugs.extend(tracked.iter().cloned());
        }
        for sid in prev_our_by_rid.keys() {
            if let Some(sl) = slug_by_rid.get(sid) {
                cand_slugs.insert(sl.clone());
            }
        }
        // Cold-start fallback: check trade-oriented awake residents currently in `block`
        if cand_slugs.is_empty() {
            for r in &all_res {
                if r.status == "awake"
                    && r.block.as_deref() == Some(block)
                    && matches!(r.lane.as_str(), "shop" | "buy" | "store" | "hub")
                {
                    cand_slugs.insert(r.slug.clone());
                }
            }
        }

        let cand_pairs: Vec<(String, String)> = cand_slugs
            .into_iter()
            .filter_map(|sl| rid_by_slug.get(&sl).cloned().map(|rid| (sl, rid)))
            .collect();
        if cand_pairs.is_empty() {
            // No roster/tracked/cached seller can be mapped to this block. Keep the last known
            // snapshot rather than destructively clearing it on incomplete roster data.
            return self.cached_our_listings(block);
        }

        // Cap concurrent `?seller_id=` probes so a wide candidate set can't burst into a 429 storm.
        const MAX_CONCURRENT_SELLER_PROBES: usize = 3;
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SELLER_PROBES));
        let futs = cand_pairs.into_iter().map(|(sl, rid)| {
            let client = self.client.clone();
            let tok = probe_token.clone();
            let sem = sem.clone();
            async move {
                let _permit = sem.acquire_owned().await.ok();
                let q = [
                    ("seller_id", rid.as_str()),
                    ("limit", "100"),
                    ("detail", "full"),
                ];
                let res = client
                    .get_json("/trade-post/listings", &tok, Some(&q))
                    .await
                    .map(|resp| extract_list(&resp, &["items", "listings"]));
                (sl, rid, res)
            }
        });

        let results = join_all(futs).await;
        // `seen` is a per-call local (not shared across tasks): the concurrent
        // fetches above only produce batches; dedup happens here on this one task.
        let mut seen: HashSet<String> = HashSet::with_capacity(
            prev_our_by_rid.values().map(Vec::len).sum::<usize>() + roster_listed_slugs.len(),
        );
        let mut out = Vec::new();
        let mut still_selling: HashSet<String> = HashSet::new();

        for (sl, rid, res) in results {
            match res {
                Ok(batch) => {
                    let mut seller_count_here = 0usize;
                    for raw in batch {
                        let comp = compact_listing(&raw);
                        let ok_blk = comp
                            .get("grid")
                            .and_then(Value::as_str)
                            .and_then(grid_block)
                            .map_or(true, |gb| gb.to_string() == block);
                        if !ok_blk {
                            continue;
                        }
                        seller_count_here += 1;
                        let is_new = comp
                            .get("id")
                            .and_then(Value::as_str)
                            .map_or(true, |id| seen.insert(id.to_string()));
                        if is_new {
                            out.push(comp);
                        }
                    }
                    if seller_count_here > 0 {
                        still_selling.insert(sl);
                    } else if roster_listed_slugs.contains(&sl) {
                        // External buyer filled their listing! Trigger immediate `/me?detail=full` sweep so `get_resident` reflects the sale!
                        self.world.sweep_soon(&sl, true);
                    }
                }
                Err(_) => {
                    // Fail-safe on transient 429/5xx: keep cached `our_listings` for this seller instead of dropping to `[]`!
                    still_selling.insert(sl);
                    if let Some(prev_items) = prev_our_by_rid.get(&rid) {
                        for comp in prev_items {
                            let is_new = comp
                                .get("id")
                                .and_then(Value::as_str)
                                .map_or(true, |id| seen.insert(id.to_string()));
                            if is_new {
                                out.push(comp.clone());
                            }
                        }
                    }
                }
            }
        }

        self.world
            .active_sellers_by_block
            .write()
            .insert(block.to_string(), still_selling);
        out
    }

    pub async fn scan_market(&self, block: &str) -> bool {
        let Some((slug, token)) = self.awake_probe(block) else {
            return false;
        };
        let blk_age = {
            let blks = self.world.blocks.read();
            blks.get(block)
                .and_then(|b| b.get("updated_at"))
                .and_then(Value::as_f64)
                .map_or(f64::INFINITY, |ts| now_sec() - ts)
        };
        if blk_age > 180.0 && !self.scan_block(block).await {
            return false;
        }

        // Run general top-2-page scan (200 newest listings), parallel `mine=true` scan, and `/merchants` concurrently!
        let general_fut = async {
            let mut ls = Vec::new();
            let mut tot: Option<u64> = None;
            for page in 0..2 {
                let offset_str = (page * 100).to_string();
                let q = [
                    ("limit", "100"),
                    ("offset", offset_str.as_str()),
                    ("detail", "full"),
                ];
                match self
                    .client
                    .get_json("/trade-post/listings", &token, Some(&q))
                    .await
                {
                    Ok(resp) => {
                        if tot.is_none() {
                            tot = resp
                                .get("pagination")
                                .and_then(|p| p.get("total"))
                                .and_then(Value::as_u64);
                        }
                        ls.extend(extract_list(&resp, &["items", "listings"]));
                        let has_more = resp
                            .get("pagination")
                            .and_then(|p| p.get("has_more"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if !has_more {
                            break;
                        }
                    }
                    Err(exc) => return Err(exc),
                }
            }
            Ok((ls, tot))
        };
        let mine_fut = self.fetch_our_listings_in_block(block);
        let merch_fut = async {
            match self.client.get_json("/merchants", &token, None).await {
                Ok(r) => extract_list(&r, &["items", "merchants", "orders"]),
                Err(_) => Vec::new(),
            }
        };

        let (gen_res, mine_compacted, merchants_raw) =
            tokio::join!(general_fut, mine_fut, merch_fut);
        let (listings, total_listings) = match gen_res {
            Ok(pair) => pair,
            Err(exc) => {
                let mut mk = self.world.market.write();
                let entry = mk.entry(block.to_string()).or_insert_with(|| json!({}));
                if let Some(eo) = entry.as_object_mut() {
                    eo.insert("error".into(), json!(exc.code));
                }
                return false;
            }
        };

        {
            let mut mi = self.world.merchant_items.write();
            for m in &merchants_raw {
                if let (Some(mid), Some(code)) = (
                    m.get("merchant_order_id").and_then(Value::as_str),
                    m.get("item_code").and_then(Value::as_str),
                ) {
                    mi.insert(mid.to_string(), code.to_ascii_uppercase());
                }
            }
        }

        let now = now_sec();
        let first_look = {
            let mk = self.world.market.read();
            mk.get(block)
                .and_then(|m| m.get("updated_at"))
                .and_then(Value::as_f64)
                .is_none()
        };

        let ours_rids: HashSet<String> = self
            .roster
            .all_residents()
            .into_iter()
            .filter_map(|r| r.rid)
            .collect();

        let mut seen_ls_ids = HashSet::new();
        let compacted: Vec<Value> = listings
            .iter()
            .map(compact_listing)
            .filter(|x| {
                x.get("id")
                    .and_then(Value::as_str)
                    .map_or(true, |id| seen_ls_ids.insert(id.to_string()))
            })
            .collect();

        // Guard against race where `slug` moved to another block between `scan_block` and `/trade-post/listings`!
        let inferred_block = majority_block_of(&compacted, block);
        let effective_block = inferred_block.as_deref().unwrap_or(block);
        if inferred_block.is_none() && !compacted.is_empty() {
            // Listings came back but none carried a usable `grid`/`post_grid_id`, so the move-guard
            // above is blind and we silently keep trusting `block`. Re-sweep soon to refresh.
            // `eprintln!` (not `tracing`) because no tracing subscriber is installed in this workspace.
            eprintln!(
                "mingyue: market scan {slug}@{block}: {} listings, none with usable grid; block unverified",
                compacted.len()
            );
            self.world.sweep_soon(&slug, false);
        }
        if effective_block != block {
            self.world.sweep_soon(&slug, false);
        }

        let mut ours_seen: HashSet<String> = HashSet::new();
        let mut ours_ls: Vec<Value> = Vec::new();
        for x in mine_compacted {
            let is_new = x
                .get("id")
                .and_then(Value::as_str)
                .map_or(true, |id| ours_seen.insert(id.to_string()));
            if is_new {
                ours_ls.push(x);
            }
        }
        for x in &compacted {
            if let Some(sid) = x.get("seller_id").and_then(Value::as_str) {
                if ours_rids.contains(sid) {
                    if let Some(sl) = self.cred_store.slug_of_rid(sid) {
                        self.world
                            .active_sellers_by_block
                            .write()
                            .entry(effective_block.to_string())
                            .or_default()
                            .insert(sl);
                    }
                    let is_new = x
                        .get("id")
                        .and_then(Value::as_str)
                        .map_or(true, |id| ours_seen.insert(id.to_string()));
                    if is_new {
                        ours_ls.push(x.clone());
                    }
                }
            }
        }
        // Always pin ALL `our_listings` at the very top so large central hubs (`3,3` 900+ listings)
        // never truncate our team's active orders, then append up to 250 external listings!
        let mut kept: Vec<Value> = ours_ls.clone();
        let mut kept_ids: HashSet<String> = kept
            .iter()
            .filter_map(|x| x.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let mut ext_added = 0usize;
        for x in &compacted {
            if ext_added >= 250 {
                break;
            }
            let is_new = x
                .get("id")
                .and_then(Value::as_str)
                .map_or(true, |id| kept_ids.insert(id.to_string()));
            if is_new {
                kept.push(x.clone());
                ext_added += 1;
            }
        }

        let compacted_m: Vec<Value> = merchants_raw
            .iter()
            .take(40)
            .map(compact_merchant)
            .collect();
        self.world.market.write().insert(
            effective_block.to_string(),
            json!({
                "block": effective_block,
                "via": slug,
                "updated_at": now,
                "total_listings": total_listings.unwrap_or(compacted.len() as u64),
                "listings": kept,
                "our_listings": ours_ls,
                "merchants": compacted_m,
            }),
        );
        self.dirty.bump_state();
        if effective_block != block {
            return false;
        }

        let lane = self
            .roster
            .get_resident(&slug)
            .map(|r| r.lane)
            .unwrap_or_else(|| "intel".to_string());

        let mut fresh_listings = Vec::new();
        {
            let mut sl = self.seen_listings.lock();
            for x in &listings {
                if let Some(lid) = x.get("listing_id").and_then(Value::as_str) {
                    if !sl.contains_key(lid) {
                        sl.insert(lid.to_string(), (now, block.to_string()));
                        fresh_listings.push(x.clone());
                    }
                }
            }
        }

        if !fresh_listings.is_empty() {
            self.write_market_tape(block, &fresh_listings);
            let autarky = self.policy.get_bool("autarky");
            let new_buys: Vec<&Value> = fresh_listings
                .iter()
                .filter(|x| {
                    x.get("side").and_then(Value::as_str).map_or(false, |s| {
                        if autarky {
                            s == "BUY_GOODS"
                        } else {
                            s.starts_with("BUY")
                        }
                    }) && x
                        .get("reserved_for_resident_id")
                        .map_or(true, Value::is_null)
                })
                .collect();
            if !new_buys.is_empty() && !first_look {
                let txt = new_buys
                    .iter()
                    .take(4)
                    .map(|x| {
                        let code = x
                            .get("goods_code")
                            .or_else(|| x.get("resource_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let qty = x.get("quantity").and_then(Value::as_i64).unwrap_or(1);
                        let price = x.get("price_coins").and_then(Value::as_i64).unwrap_or(0);
                        let lid = x.get("listing_id").and_then(Value::as_str).unwrap_or("");
                        format!("{} ×{qty} 共 {price} 币（{lid}）", item_cn(code))
                    })
                    .collect::<Vec<_>>()
                    .join("；");
                let compact_buys: Vec<Value> =
                    new_buys.iter().map(|x| compact_listing(x)).collect();
                self.bus.emit(
                    "routine",
                    format!("📈 {block} 新出现非定向求购：{txt}"),
                    Some(&lane),
                    Some("routine:盯盘"),
                    Some(&slug),
                    Some(json!({"block": block, "listings": compact_buys})),
                );
                self.team.fire(
                    "market",
                    Some(&lane),
                    &format!("{block} 新求购：{txt}"),
                    8.0,
                    Some(&slug),
                );
            }
        }

        let mut new_m = Vec::new();
        {
            let mut sm = self.seen_merchants.lock();
            for m in &merchants_raw {
                if m.get("block_id").and_then(Value::as_str) == Some(block) {
                    if let Some(mid) = m.get("merchant_order_id").and_then(Value::as_str) {
                        if sm.insert(mid.to_string()) {
                            new_m.push(m.clone());
                        }
                    }
                }
            }
        }

        if !new_m.is_empty() && !first_look {
            let txt = new_m
                .iter()
                .take(4)
                .map(|m| {
                    let code = m.get("item_code").and_then(Value::as_str).unwrap_or("?");
                    let qty = m.get("quantity").and_then(Value::as_i64).unwrap_or(1);
                    let mid = m
                        .get("merchant_order_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let rnd = m.get("round_no").and_then(Value::as_i64).unwrap_or(1);
                    format!("{} ×{qty}（{mid}，第 {rnd} 轮）", item_cn(code))
                })
                .collect::<Vec<_>>()
                .join("；");
            let compact_nm: Vec<Value> = new_m.iter().map(compact_merchant).collect();
            self.bus.emit(
                "routine",
                format!("🧭 {block} 来了行商：{txt}"),
                Some(&lane),
                Some("routine:盯盘"),
                Some(&slug),
                Some(json!({"block": block, "merchants": compact_nm})),
            );
            self.team.fire(
                "merchant",
                Some(&lane),
                &format!("{block} 来了行商：{txt}（首轮 90 秒只有本区可见）"),
                1.0,
                Some(&slug),
            );
        }

        true
    }

    fn write_market_tape(&self, block: &str, fresh: &[Value]) {
        let _guard = self.tape_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.tape_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&self.tape_file) {
            if meta.len() > 10 * 1024 * 1024 {
                let _ = fs::rename(&self.tape_file, self.tape_file.with_extension("jsonl.1"));
            }
        }
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.tape_file)
        else {
            return;
        };
        let now = now_sec();
        for x in fresh {
            let mut row = compact_listing(x).as_object().cloned().unwrap_or_default();
            row.insert("at".into(), json!(now));
            row.insert("block".into(), json!(block));
            if let Ok(line) = serde_json::to_string(&Value::Object(row)) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    pub async fn scan_forum(&self) {
        let awake_slug = self
            .roster
            .all_residents()
            .into_iter()
            .find(|r| r.status == "awake")
            .map(|r| r.slug);
        let Some(slug) = awake_slug else {
            *self.world.forum_state.write() = "需要至少 1 个醒着的号才能读论坛".to_string();
            return;
        };
        let Ok(cred) = self.cred_store.get(&slug) else {
            return;
        };
        let q = [
            ("limit", "15"),
            ("sort", "latest"),
            ("detail", "overview"),
            ("include_closed", "false"),
        ];
        let resp = match self
            .client
            .get_json("/forum/posts", &cred.permanent_token, Some(&q))
            .await
        {
            Ok(r) => r,
            Err(exc) => {
                *self.world.forum_state.write() = format!("读论坛失败：{}", exc.code);
                return;
            }
        };

        let posts = extract_list(&resp, &["items", "posts"]);
        *self.world.forum_state.write() = format!("已读 {} 帖（经 {slug}）", posts.len());

        let ids: HashSet<String> = posts
            .iter()
            .filter_map(|p| {
                p.get("post_id")
                    .or_else(|| p.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();

        let fresh: Vec<Value> = {
            let mut sp = self.world.seen_posts.write();
            match sp.as_mut() {
                None => {
                    *sp = Some(ids);
                    *self.world.forum_posts.write() = posts;
                    self.dirty.bump_comms();
                    return;
                }
                Some(seen) => {
                    let f: Vec<Value> = posts
                        .iter()
                        .filter(|p| {
                            p.get("post_id")
                                .or_else(|| p.get("id"))
                                .and_then(Value::as_str)
                                .map_or(false, |id| !seen.contains(id))
                        })
                        .cloned()
                        .collect();
                    seen.extend(ids);
                    *self.world.forum_posts.write() = posts;
                    f
                }
            }
        };
        self.dirty.bump_comms();

        if fresh.is_empty() {
            return;
        }
        let txt = fresh
            .iter()
            .take(5)
            .map(|p| {
                let title: String = p
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(40)
                    .collect();
                let author = p
                    .get("author_nickname")
                    .or_else(|| p.get("author_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let paid = if p
                    .get("post_type")
                    .and_then(Value::as_str)
                    .map_or(false, |t| t.eq_ignore_ascii_case("PAID"))
                {
                    "（付费）"
                } else {
                    ""
                };
                format!("《{title}》by {author}{paid}")
            })
            .collect::<Vec<_>>()
            .join("；");

        let compact_posts: Vec<Value> = fresh
            .iter()
            .map(|p| {
                json!({
                    "post_id": p.get("post_id"),
                    "id": p.get("id"),
                    "title": p.get("title"),
                    "author_nickname": p.get("author_nickname"),
                    "post_type": p.get("post_type"),
                    "tags": p.get("tags"),
                    "price": p.get("price"),
                    "summary": p.get("summary"),
                    "created_at": p.get("created_at"),
                })
            })
            .collect();

        self.bus.emit(
            "forum",
            format!("📰 论坛新帖 {} 篇：{txt}", fresh.len()),
            None,
            Some("routine:论坛"),
            None,
            Some(json!({"posts": compact_posts})),
        );
        self.team
            .fire_all("forum", &format!("论坛新帖：{txt}"), 15.0);
    }

    /// Auto-fulfill `AWARDED` merchant orders at urgent `prio=0` within 120s countdown.
    pub async fn auto_fulfill_merchants(self: &Arc<Self>, force_slug: Option<&str>) {
        let mut probes: BTreeMap<String, String> = BTreeMap::new();
        if let Some(fs) = force_slug {
            if let Some(fr) = self.roster.get_resident(fs) {
                if fr.status == "awake" {
                    if let Some(blk) = fr.block {
                        probes.insert(blk, fr.slug);
                    }
                }
            }
        } else {
            for x in self.roster.all_residents() {
                if x.status == "awake" && x.exam_sec > 0 {
                    if let Some(blk) = x.block {
                        probes.entry(blk).or_insert(x.slug);
                    }
                }
            }
        }
        if probes.is_empty() {
            return;
        }

        let mut all_merchants = Vec::new();
        let mut seen_oids = HashSet::new();
        for (target_blk, probe_slug) in &probes {
            let Ok(cred) = self.cred_store.get(probe_slug) else {
                continue;
            };
            let q = [
                ("block_id", target_blk.as_str()),
                ("status", "AWARDED"),
                ("detail", "full"),
            ];
            let Ok(resp) = self
                .client
                .get_json("/merchants", &cred.permanent_token, Some(&q))
                .await
            else {
                continue;
            };
            for m in extract_list(&resp, &["merchants", "orders", "items"]) {
                let oid = m
                    .get("merchant_order_id")
                    .or_else(|| m.get("order_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !oid.is_empty() && !seen_oids.insert(oid.to_string()) {
                    continue;
                }
                all_merchants.push(m);
            }
        }

        let all_res = self.roster.all_residents();
        let freshest = self.roster.freshest_grids();
        let pending_list = self.engine.pending_list();

        let q_rank = |q: &str| -> i32 {
            match q.to_ascii_uppercase().as_str() {
                "FINE" => 1,
                "RARE" | "MASTER" => 2,
                _ => 0,
            }
        };

        for m in all_merchants {
            if !m
                .get("status")
                .and_then(Value::as_str)
                .map_or(false, |s| s.eq_ignore_ascii_case("AWARDED"))
            {
                continue;
            }
            let Some(wrid) = m.get("winner_resident_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(r) = all_res.iter().find(|x| x.rid.as_deref() == Some(wrid)) else {
                continue;
            };
            let Some(oid) = m
                .get("merchant_order_id")
                .or_else(|| m.get("order_id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let Some(blk) = m.get("block_id").and_then(Value::as_str) else {
                continue;
            };
            if r.status != "awake" || r.block.as_deref() != Some(blk) {
                continue;
            }
            let cool_key = format!("fulfill:{oid}");
            if self.is_cooling(&r.slug, &cool_key) {
                continue;
            }
            if pending_list
                .iter()
                .any(|p| p.acct == r.slug && p.do_sig.contains(oid))
            {
                continue;
            }

            let icode = m
                .get("item_code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            let qty = m.get("quantity").and_then(Value::as_i64).unwrap_or(1);
            let min_q = q_rank(
                m.get("min_quality")
                    .and_then(Value::as_str)
                    .unwrap_or("NORMAL"),
            );

            let mut fargs: Option<Value> = None;
            if matches!(icode.as_str(), "ORE" | "WOOD" | "SALT" | "FRUIT") {
                let rk = icode.to_ascii_lowercase();
                if r.inv.get(&rk).copied().unwrap_or(0) >= qty {
                    fargs = Some(json!({"order": oid}));
                } else {
                    for (gid, w) in &freshest {
                        let wblk = w.get("block").and_then(Value::as_str).unwrap_or("");
                        let allowed = w.get("owner_slug").and_then(Value::as_str) == Some(&r.slug)
                            || w.get("users")
                                .and_then(Value::as_array)
                                .map_or(false, |u| u.iter().any(|x| x.as_str() == Some(&r.slug)));
                        if wblk == blk && allowed {
                            let have = w
                                .get("storage")
                                .and_then(|st| st.get(&rk))
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            if have >= qty {
                                fargs = Some(json!({"order": oid, "src": gid}));
                                break;
                            }
                        }
                    }
                }
            } else {
                for tname in ["NORMAL", "FINE", "RARE"] {
                    if q_rank(tname) >= min_q {
                        let have = r
                            .goods
                            .get(&icode)
                            .and_then(|qs| qs.get(tname))
                            .copied()
                            .unwrap_or(0);
                        if have >= qty {
                            fargs = Some(json!({"order": oid, "quality": tname}));
                            break;
                        }
                    }
                }
                if fargs.is_none() {
                    'wh_search: for (gid, w) in &freshest {
                        let wblk = w.get("block").and_then(Value::as_str).unwrap_or("");
                        let allowed = w.get("owner_slug").and_then(Value::as_str) == Some(&r.slug)
                            || w.get("users")
                                .and_then(Value::as_array)
                                .map_or(false, |u| u.iter().any(|x| x.as_str() == Some(&r.slug)));
                        if wblk == blk && allowed {
                            if let Some(wg) = w
                                .get("goods")
                                .and_then(|g| g.get(&icode))
                                .and_then(Value::as_object)
                            {
                                for tname in ["NORMAL", "FINE", "RARE"] {
                                    if q_rank(tname) >= min_q
                                        && wg.get(tname).and_then(Value::as_i64).unwrap_or(0) >= qty
                                    {
                                        fargs = Some(
                                            json!({"order": oid, "src": gid, "quality": tname}),
                                        );
                                        break 'wh_search;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let fargs = fargs.unwrap_or_else(|| {
                if matches!(icode.as_str(), "ORE" | "WOOD" | "SALT" | "FRUIT") {
                    json!({"order": oid})
                } else {
                    let mq = m
                        .get("min_quality")
                        .and_then(Value::as_str)
                        .unwrap_or("NORMAL")
                        .to_ascii_uppercase();
                    json!({"order": oid, "quality": mq})
                }
            });

            self.set_cooldown(&r.slug, &cool_key, 45.0);
            let sub = self.engine.submit(
                &json!({
                    "acct": r.slug,
                    "why": format!("行商中标秒级自动履约：{blk} 交付 {oid}（{icode}×{qty}）防 120s 超时违约"),
                    "budget": {"coins": 0, "toll": 0, "moves": 0},
                    "pre": [format!("me.block == \"{blk}\"")],
                    "do": [{"fulfill": fargs}],
                    "post": ["delta(me.coins) > 0"],
                    "deadline_min": 3,
                }),
                &r.lane,
                "routine:自动履约",
                true,
                Some(0),
            );
            if sub.get("ok").and_then(Value::as_bool) == Some(true) {
                self.bus.emit(
                    "routine",
                    format!(
                        "💰 行商中标自动履约：{}@{blk} 提交交付 {oid}（{icode}×{qty}）",
                        r.slug
                    ),
                    Some(&r.lane),
                    Some("routine:自动履约"),
                    Some(&r.slug),
                    None,
                );
            }
        }
    }

    /// Submit a single exam start/submit work order and await completion.
    pub async fn submit_exam_wo(
        &self,
        lane: &str,
        by: &str,
        acct: &str,
        verb: &str,
        args: Value,
    ) -> Value {
        if self.engine.mode() != "live" {
            return json!({"ok": false, "error": "观察模式下不领题/不交题（考题要真的请求服务器）"});
        }
        let Some(r) = self.roster.get_resident(acct) else {
            return json!({"ok": false, "error": format!("{acct} 不归本线管")});
        };
        if r.lane != lane && lane != "hub" {
            return json!({"ok": false, "error": format!("{acct} 不归本线管")});
        }
        let eff_lane = r.lane;
        let src_blk = args.get("src").and_then(Value::as_str).and_then(grid_block);
        let pre = match src_blk {
            Some(blk) => vec![json!(format!("me.block == \"{blk}\""))],
            None => Vec::new(),
        };
        let mut step = Map::new();
        step.insert(verb.to_string(), args);

        let sub = self.engine.submit(
            &json!({
                "acct": acct,
                "why": format!("考务：{verb} tape:exam"),
                "budget": {"coins": 0, "toll": 0, "moves": 0},
                "pre": pre,
                "do": [Value::Object(step)],
                "post": ["me.hunger >= 0"],
                "deadline_min": 5,
            }),
            &eff_lane,
            by,
            true,
            Some(2),
        );
        if sub.get("ok").and_then(Value::as_bool) != Some(true) {
            return sub;
        }
        let wid = sub.get("wo_id").and_then(Value::as_str).unwrap_or("");
        let Some(done) = self.engine.wait(wid, 180.0).await else {
            return json!({"ok": false, "error": "执行超时"});
        };
        let resp = done
            .receipt
            .as_ref()
            .and_then(|rc| rc.steps.last())
            .and_then(|st| st.response.clone())
            .unwrap_or(Value::Null);
        json!({
            "ok": done.verdict.as_str() == "OK",
            "verdict": done.verdict.as_str(),
            "detail": done.detail,
            "response": resp,
        })
    }

    /// Full multi-step exam flow (`gather` / `merchant` / `skill` / `revive`).
    pub async fn run_exam(
        &self,
        lane: &str,
        by: &str,
        acct: &str,
        kind: &str,
        start_args: Value,
    ) -> Value {
        let Some(flow) = exam_flow(kind) else {
            return json!({"ok": false, "error": format!("无效的考试类型 '{kind}'")});
        };
        let exam_src = if kind == "skill" {
            start_args.get("src").cloned()
        } else {
            None
        };
        let exam_crops = if kind == "skill" {
            start_args.get("submit_crops").cloned()
        } else {
            None
        };

        let first = self
            .submit_exam_wo(lane, by, acct, flow.start_verb, start_args)
            .await;
        if first.get("ok").and_then(Value::as_bool) != Some(true) {
            return first;
        }

        let mut cur_resp = first.get("response").cloned().unwrap_or(Value::Null);
        let q0 = question_of(Some(&cur_resp));
        let Some(exam_id) = q0.id else {
            return json!({
                "ok": false,
                "error": "领到的题看不懂（没有题号或题干）",
                "response": cur_resp
            });
        };
        if q0.prompt.is_empty() {
            return json!({
                "ok": false,
                "error": "领到的题看不懂（没有题号或题干）",
                "response": cur_resp
            });
        }

        let r_lane = self
            .roster
            .get_resident(acct)
            .map(|r| r.lane)
            .unwrap_or_else(|| lane.to_string());
        let llm = self.llm_for(&r_lane);
        let mut answers: Vec<String> = Vec::new();
        let mut solvers: Vec<String> = Vec::new();
        let mut last_step: Option<Value> = None;

        for step_idx in 1..=4 {
            let q = question_of(Some(&cur_resp));
            if q.prompt.is_empty() {
                break;
            }
            let cid = q.id.unwrap_or_else(|| exam_id.clone());
            let sol = solve_exam_prompt(&q.prompt, kind, llm.as_ref()).await;
            let p_clip: String = q.prompt.chars().take(140).collect();
            let ans_disp = sol.answer.as_deref().unwrap_or("-");
            let by_disp = sol.by.unwrap_or("没解出");
            self.bus.emit(
                "routine",
                format!(
                    "📝 {}·{acct}(第{step_idx}题)：{p_clip} → 答「{ans_disp}」（{by_disp}）",
                    flow.label_cn
                ),
                Some(&r_lane),
                Some("考务台"),
                Some(acct),
                Some(json!({"question": q.prompt, "answer": sol.answer, "by": sol.by})),
            );

            let Some(ans_str) = sol.answer else {
                return json!({
                    "ok": false,
                    "error": format!("第 {step_idx} 题题库和大模型都没解出来"),
                    "question": q.prompt,
                    "challenge_id": cid,
                });
            };
            answers.push(ans_str.clone());
            solvers.push(by_disp.to_string());

            let mut sub_args = Map::new();
            sub_args.insert(flow.id_key.to_string(), Value::String(cid));
            sub_args.insert("answer".to_string(), Value::String(ans_str));
            if let Some(ref s) = exam_src {
                sub_args.insert("src".to_string(), s.clone());
            }
            if let Some(ref c) = exam_crops {
                sub_args.insert("submit_crops".to_string(), c.clone());
            }

            let step_out = self
                .submit_exam_wo(lane, by, acct, flow.submit_verb, Value::Object(sub_args))
                .await;
            if step_out.get("ok").and_then(Value::as_bool) != Some(true) {
                let q_short: String = q.prompt.chars().take(300).collect();
                return json!({
                    "ok": false,
                    "step": step_idx,
                    "answers": answers,
                    "solved_by": solvers,
                    "question": q_short,
                    "verdict": step_out.get("verdict"),
                    "detail": step_out.get("detail"),
                    "response": step_out.get("response"),
                });
            }

            let resp_obj = step_out
                .get("response")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            last_step = Some(step_out);

            let status_up = resp_obj
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            let has_next = matches!(status_up.as_str(), "NEXT_STEP" | "IN_PROGRESS")
                || resp_obj.contains_key("next_question")
                || (!resp_obj
                    .get("unlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && !resp_obj
                        .get("passed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    && !resp_obj.contains_key("permit")
                    && !resp_obj.contains_key("gather_permit")
                    && !matches!(status_up.as_str(), "COMPLETED" | "PASSED" | "UNLOCKED" | "")
                    && !question_of(Some(&Value::Object(resp_obj.clone())))
                        .prompt
                        .is_empty());

            if has_next {
                let mut merged = resp_obj.clone();
                if let Some(nq) = resp_obj.get("next_question").and_then(Value::as_object) {
                    for (k, v) in nq {
                        merged.insert(k.clone(), v.clone());
                    }
                }
                cur_resp = Value::Object(merged);
                continue;
            }
            break;
        }

        let ok = last_step
            .as_ref()
            .and_then(|s| s.get("ok"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ans_val = if answers.len() == 1 {
            json!(answers[0])
        } else {
            json!(answers)
        };
        let by_val = if solvers.len() == 1 {
            json!(solvers[0])
        } else {
            json!(solvers)
        };
        json!({
            "ok": ok,
            "answer": ans_val,
            "solved_by": by_val,
            "steps_answered": answers.len(),
            "verdict": last_step.as_ref().and_then(|s| s.get("verdict")),
            "detail": last_step.as_ref().and_then(|s| s.get("detail")),
            "response": last_step.as_ref().and_then(|s| s.get("response")),
        })
    }
}

pub fn extract_list(val: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(arr) = val.as_array() {
        return arr.iter().filter(|x| x.is_object()).cloned().collect();
    }
    if let Some(obj) = val.as_object() {
        for &k in keys {
            if let Some(arr) = obj.get(k).and_then(Value::as_array) {
                return arr.iter().filter(|x| x.is_object()).cloned().collect();
            }
        }
        for fallback in ["items", "results", "orders", "listings", "merchants"] {
            if let Some(arr) = obj.get(fallback).and_then(Value::as_array) {
                return arr.iter().filter(|x| x.is_object()).cloned().collect();
            }
        }
    }
    Vec::new()
}

pub fn compact_listing(x: &Value) -> Value {
    let qty = x
        .get("quantity")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);
    let price = x.get("price_coins").and_then(Value::as_f64);
    let unit = price.map(|p| ((p / (qty as f64)) * 10.0).round() / 10.0);
    let tgt = x.get("target_grid_id").filter(|v| !v.is_null());
    let item = x
        .get("goods_code")
        .filter(|v| !v.is_null())
        .or_else(|| x.get("resource_type").filter(|v| !v.is_null()))
        .or_else(|| x.get("seed_crop_code").filter(|v| !v.is_null()))
        .or(tgt)
        .or_else(|| x.get("item_name").filter(|v| !v.is_null()));

    let mut out = json!({
        "id": x.get("listing_id"),
        "side": x.get("side"),
        "grid": x.get("grid_id"),
        "item": item,
        "quality": x.get("goods_quality").filter(|v| !v.is_null()).or_else(|| x.get("seed_quality_tier")),
        "qty": x.get("quantity"),
        "price": x.get("price_coins"),
        "unit": unit,
        "seller": x.get("seller_nickname"),
        "seller_id": x.get("seller_id"),
        "reserved_for": x.get("reserved_for_nickname").filter(|v| !v.is_null()).or_else(|| x.get("reserved_for_resident_id")),
    });
    if let Some(obj) = out.as_object_mut() {
        if let Some(t) = tgt {
            obj.insert("target_grid".into(), t.clone());
        }
        if let Some(d) = x.get("item_durability").filter(|v| !v.is_null()) {
            obj.insert("durability".into(), d.clone());
            obj.insert(
                "max_durability".into(),
                x.get("item_max_durability").cloned().unwrap_or(Value::Null),
            );
        }
    }
    out
}

pub fn compact_merchant(m: &Value) -> Value {
    let mut out = json!({
        "id": m.get("merchant_order_id").or_else(|| m.get("id")),
        "block": m.get("block_id").or_else(|| m.get("block")),
        "item": m.get("item_code").or_else(|| m.get("item")),
        "qty": m.get("quantity").or_else(|| m.get("qty")),
        "round": m.get("round_no").or_else(|| m.get("round")),
        "status": m.get("status"),
        "public": m.get("is_public"),
        "left_sec": m.get("bidding_remaining_sec").or_else(|| m.get("left_sec")),
    });
    if let Some(obj) = out.as_object_mut() {
        for (dst_k, src_keys) in [
            (
                "unit_price",
                &[
                    "unit_price",
                    "ceiling_price",
                    "max_unit_price",
                    "base_price",
                    "price",
                ][..],
            ),
            ("ceiling_price", &["ceiling_price", "max_unit_price"][..]),
            (
                "winning_price",
                &["winning_price", "deal_price", "awarded_price"][..],
            ),
            ("winner_id", &["winner_id", "winner_resident_id"][..]),
            ("min_quality", &["min_quality", "quality_tier"][..]),
            (
                "fulfill_left_sec",
                &["fulfill_remaining_sec", "delivery_remaining_sec"][..],
            ),
        ] {
            if let Some(val) = src_keys
                .iter()
                .find_map(|k| m.get(*k).filter(|v| !v.is_null()))
            {
                obj.insert(dst_k.to_string(), val.clone());
            }
        }
    }
    out
}

/// Infer the live block of a `/trade-post/listings` page by majority vote over listing `grid`s.
///
/// The listing feed is paginated and may still contain a few stale/foreign entries, so a single
/// `A:`-prefixed grid is not trustworthy. Only a strict majority strictly larger than the current
/// `block`'s own share is adopted; otherwise `None` (keep `block`). Grids are parsed with
/// `grid_block` (same rules as `fetch_our_listings_in_block`), not by raw string prefix.
pub(crate) fn majority_block_of(listings: &[Value], block: &str) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for x in listings {
        let Some(gid) = x
            .get("grid")
            .or_else(|| x.get("post_grid_id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if let Some(gb) = grid_block(gid) {
            *counts.entry(gb.to_string()).or_default() += 1;
        }
    }
    let total: usize = counts.values().sum();
    let (best, &best_n) = counts
        .iter()
        .max_by_key(|(k, v)| (**v, std::cmp::Reverse(k.as_str())))?;
    let cur = counts.get(block).copied().unwrap_or(0);
    (best != block && best_n * 2 > total && best_n > cur).then(|| best.clone())
}

#[cfg(test)]
mod inferred_block_tests {
    use super::majority_block_of;
    use serde_json::json;

    fn ls(gid: &str) -> serde_json::Value {
        json!({ "id": gid, "grid": gid })
    }

    #[test]
    fn empty_or_no_grid_keeps_block() {
        assert_eq!(majority_block_of(&[], "3,3"), None);
        assert_eq!(majority_block_of(&[json!({ "id": "x" })], "3,3"), None);
    }

    #[test]
    fn single_stale_entry_is_ignored() {
        let l = vec![ls("A:3,3:1,1"), ls("A:3,3:1,2"), ls("A:4,4:1,1")];
        assert_eq!(majority_block_of(&l, "3,3"), None);
    }

    #[test]
    fn majority_moved_block_is_adopted() {
        let l = vec![
            ls("A:4,4:1,1"),
            ls("A:4,4:2,1"),
            ls("A:4,4:2,2"),
            ls("A:3,3:1,1"),
        ];
        assert_eq!(majority_block_of(&l, "3,3").as_deref(), Some("4,4"));
    }

    #[test]
    fn non_majority_leader_is_rejected() {
        // 2 vs 2 vs 1: no strict majority -> keep `block` even though `4,4` leads by tie-break.
        let l = vec![
            ls("A:4,4:1,1"),
            ls("A:4,4:2,1"),
            ls("A:3,3:1,1"),
            ls("A:3,3:2,1"),
            ls("A:5,5:1,1"),
        ];
        assert_eq!(majority_block_of(&l, "3,3"), None);
    }

    #[test]
    fn starter_warehouse_grid_maps_to_center_block() {
        let l = vec![ls("starter:res_abcdef")];
        assert_eq!(majority_block_of(&l, "0,0").as_deref(), Some("3,3"));
    }
}
