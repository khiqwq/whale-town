//! Multi-Agent LLM Brain Scheduler (`brain.rs`):
//! - Event-driven `tokio::sync::Notify` scheduler (0.00% CPU when idle);
//! - Concurrent execution of consecutive `is_read_only() == true` tool calls via `futures::future::join_all`
//!   preserving exact call order, with sequential execution for mutating tools;
//! - Hot-reloading `~/.config/mingyue/magpie.json` via `(mtime, len)` metadata check;
//! - Built-in `DemoScript` fallback so `mingyue --demo` works out-of-the-box without an API key!

use crate::config::{default_magpie_file, read_magpie, MagpieOverlay};
use crate::context::HubContext;
use crate::llm::{LlmClient, LlmUsage};
use crate::magpie::{magpie_slug, model_options, sync_magpie_settings};
use crate::memory::{fold_old_tool_results, tool_text, TOOL_RESULT_MAX, TURN_BUDGET};
use crate::tools::{render_context, system_prompt_for, ToolRegistry};
use crate::util::{now_sec, read_json_file};
use futures::future::join_all;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{watch, Notify};
use wt_wo::atomic_write_str;

struct LaneSchedule {
    next_run: f64,
    wake_reasons: Vec<String>,
    running: bool,
}

struct BrainsInner {
    schedules: HashMap<String, LaneSchedule>,
    paused_lanes: HashSet<String>,
    parallel_thinkers: usize,
    max_cycles_per_hour: usize,
    cycle_log: VecDeque<f64>,
    total_usage: LlmUsage,
    base_llm: LlmClient,
    magpie_cfg: Option<MagpieOverlay>,
    magpie_sig: Option<(Option<SystemTime>, u64)>,
    demo_turn_counts: HashMap<String, u64>,
    /// Consecutive failed LLM cycles per lane. Used for bounded exponential backoff so a
    /// broken endpoint/key cannot burn one full reasoning turn per lane every cadence.
    failure_streak: HashMap<String, u32>,
}

pub struct Brains {
    brain_file: PathBuf,
    magpie_file: PathBuf,
    no_llm: bool,
    paused: AtomicBool,
    active_thinkers: AtomicUsize,
    sched_notify: Notify,
    ctx: Arc<HubContext>,
    tools: Arc<ToolRegistry>,
    inner: RwLock<BrainsInner>,
    sync_lock: Mutex<()>,
}

/// Base delay before retrying a failed lane cycle. Repeated failures double this up to a
/// cadence-aware ceiling, so a bad API key or an upstream outage costs one probe per few
/// minutes instead of one full reasoning turn per lane per cadence.
const BRAIN_RETRY_BASE_SEC: f64 = 300.0;
/// Hard ceiling when a lane has no heartbeat cadence (event-driven lanes still recover).
const BRAIN_RETRY_MAX_SEC: f64 = 1800.0;

fn failure_backoff_secs(streak: u32, cadence_min: f64) -> f64 {
    let exponent = streak.saturating_sub(1).min(5) as i32;
    let exponential = BRAIN_RETRY_BASE_SEC * 2_f64.powi(exponent);
    let cadence_sec = if cadence_min.is_finite() && cadence_min > 0.0 {
        cadence_min * 60.0
    } else {
        0.0
    };
    let ceiling = if cadence_sec > 0.0 {
        cadence_sec.max(BRAIN_RETRY_BASE_SEC)
    } else {
        BRAIN_RETRY_MAX_SEC
    };
    exponential.min(ceiling).max(1.0)
}

/// RAII guard for one lane cycle slot.
///
/// The scheduler increments `active_thinkers` and sets `LaneSchedule::running` before
/// spawning the cycle task. If that task panics or is cancelled mid-cycle, the old code
/// left both flags set forever, silently leaking a concurrency slot and permanently
/// disabling that lane. `Drop` always releases the slot; `complete()` marks the normal
/// path so a panic can also be surfaced as an `error` state with a short retry delay.
struct LaneCycleGuard {
    brains: Arc<Brains>,
    lane: String,
    completed: bool,
}

impl LaneCycleGuard {
    fn new(brains: Arc<Brains>, lane: &str) -> Self {
        Self {
            brains,
            lane: lane.to_string(),
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for LaneCycleGuard {
    fn drop(&mut self) {
        let now = now_sec();
        {
            let mut g = self.brains.inner.write();
            if let Some(entry) = g.schedules.get_mut(&self.lane) {
                entry.running = false;
                // A panic/abort can leave the old due timestamp in the past. Move it out
                // of the hot path; the normal path has already written a future next_run.
                if !self.completed && entry.next_run <= now {
                    entry.next_run = now + BRAIN_RETRY_BASE_SEC;
                }
            }
        }
        if !self.completed {
            let mut rg = self.brains.ctx.roster.write();
            if let Some(st) = rg.brain_state.get_mut(&self.lane) {
                if st.get("status").and_then(Value::as_str) == Some("thinking") {
                    st.insert("status".into(), json!("error"));
                    st.insert(
                        "last_thought".into(),
                        json!("错误：思考任务异常中止，已自动释放并发槽并退避重试"),
                    );
                }
            }
        }
        // Never let a panic underflow the active counter (e.g. a test/direct call).
        if self.brains.active_thinkers.load(Ordering::Acquire) > 0 {
            self.brains.active_thinkers.fetch_sub(1, Ordering::AcqRel);
        }
        self.brains.ctx.dirty.bump_state();
        self.brains.sched_notify.notify_one();
    }
}

impl Brains {
    pub fn new(ctx: Arc<HubContext>, tools: Arc<ToolRegistry>, no_llm: bool) -> Arc<Self> {
        let brain_file = ctx.state_dir.join("brain.json");
        let saved = read_json_file(&brain_file).unwrap_or_else(|| json!({}));
        let parallel_thinkers = saved
            .get("parallel_thinkers")
            .and_then(Value::as_u64)
            .unwrap_or(3)
            .clamp(1, 8) as usize;
        let max_cycles_per_hour = saved
            .get("max_cycles_per_hour")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .clamp(0, 500) as usize;
        let global_paused = saved
            .get("paused")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let llm_cfg = ctx
            .cfg
            .read()
            .get("llm")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let base_llm = LlmClient::from_config(&llm_cfg);
        let magpie_file = default_magpie_file();
        let magpie_sig = file_sig(&magpie_file);
        let magpie_cfg = if !ctx.demo {
            read_magpie(Some(&magpie_file))
        } else {
            None
        };

        let now = now_sec();
        let mut schedules = HashMap::new();
        for (idx, lid) in ctx.roster.lane_ids().into_iter().enumerate() {
            let ln = ctx.roster.lane_clone(&lid).unwrap_or_default();
            let has_brain = ln.get("brain").and_then(Value::as_bool).unwrap_or(false);
            let cad = ln
                .get("cadence_min")
                .and_then(Value::as_f64)
                .unwrap_or(30.0);
            let initial_next = if !has_brain {
                f64::INFINITY
            } else if ctx.demo && !no_llm {
                now + 2.0 + (idx as f64) * 1.5
            } else if cad > 0.0 {
                now + 15.0 + (idx as f64) * 4.0
            } else {
                f64::INFINITY
            };
            schedules.insert(
                lid,
                LaneSchedule {
                    next_run: initial_next,
                    wake_reasons: Vec::new(),
                    running: false,
                },
            );
        }

        let slf = Arc::new(Self {
            brain_file,
            magpie_file,
            no_llm,
            paused: AtomicBool::new(global_paused),
            active_thinkers: AtomicUsize::new(0),
            sched_notify: Notify::new(),
            ctx: ctx.clone(),
            tools,
            inner: RwLock::new(BrainsInner {
                schedules,
                paused_lanes: HashSet::new(),
                parallel_thinkers,
                max_cycles_per_hour,
                cycle_log: VecDeque::new(),
                total_usage: LlmUsage::default(),
                base_llm,
                magpie_cfg,
                magpie_sig,
                demo_turn_counts: HashMap::new(),
                failure_streak: HashMap::new(),
            }),
            sync_lock: Mutex::new(()),
        });

        slf.refresh_roster_brain_models();
        slf
    }

    fn save_brain_file(&self) {
        let g = self.inner.read();
        let doc = json!({
            "paused": self.is_paused(),
            "parallel_thinkers": g.parallel_thinkers,
            "max_cycles_per_hour": g.max_cycles_per_hour,
            "updated_at": now_sec(),
        });
        drop(g);
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_str(&self.brain_file, &txt);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        self.save_brain_file();
        if !paused {
            self.sched_notify.notify_one();
        }
        self.ctx.dirty.bump_state();
    }

    pub fn pause_lane(&self, lane: &str) -> bool {
        if !self.ctx.roster.has_lane(lane) {
            return false;
        }
        self.inner.write().paused_lanes.insert(lane.to_string());
        {
            let mut rg = self.ctx.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                st.insert("paused".into(), json!(true));
            }
        }
        self.ctx.dirty.bump_state();
        true
    }

    pub fn resume_lane(&self, lane: &str) -> bool {
        if !self.ctx.roster.has_lane(lane) {
            return false;
        }
        self.inner.write().paused_lanes.remove(lane);
        {
            let mut rg = self.ctx.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                st.insert("paused".into(), json!(false));
            }
        }
        self.sched_notify.notify_one();
        self.ctx.dirty.bump_state();
        true
    }

    pub fn update_settings(
        &self,
        parallel_thinkers: Option<usize>,
        max_cycles_per_hour: Option<usize>,
    ) -> Value {
        {
            let mut g = self.inner.write();
            if let Some(p) = parallel_thinkers {
                g.parallel_thinkers = p.min(16);
            }
            if let Some(m) = max_cycles_per_hour {
                g.max_cycles_per_hour = m.min(500);
            }
        }
        self.save_brain_file();
        self.sched_notify.notify_one();
        self.ctx.dirty.bump_state();
        let g = self.inner.read();
        json!({
            "ok": true,
            "parallel_thinkers": g.parallel_thinkers,
            "max_cycles_per_hour": g.max_cycles_per_hour,
        })
    }

    /// Resolve effective `(LlmClient, Option<effort>)` for `lane`.
    pub fn llm_and_effort_for(&self, lane: &str) -> (Option<LlmClient>, Option<String>) {
        if self.no_llm {
            return (None, None);
        }
        let ln = self.ctx.roster.lane_clone(lane).unwrap_or_default();
        let lane_model = ln
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
            .map(str::to_string);
        let lane_effort = ln
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
            .map(str::to_string);

        let g = self.inner.read();
        if let Some(ref mg) = g.magpie_cfg {
            let mslug = magpie_slug(lane);
            let mg_lane_ov = mg.lanes.get(&mslug).or_else(|| mg.lanes.get(lane));
            let chosen_model = lane_model
                .clone()
                .or_else(|| mg_lane_ov.and_then(|o| o.model.clone()))
                .unwrap_or_else(|| mg.model.clone());
            // Lanes/magpie may still *configure* an effort, but the wire value
            // is always "none" (thinking burns the answer budget on CodeFlow).
            let chosen_effort = Some(
                crate::llm::wire_reasoning_effort(
                    lane_effort
                        .clone()
                        .or_else(|| mg_lane_ov.and_then(|o| o.effort.clone()))
                        .or_else(|| mg.default_effort.clone())
                        .or_else(|| g.base_llm.effort.clone())
                        .as_deref(),
                )
                .to_string(),
            );

            let client = LlmClient::from_config(&json!({
                "base_url": mg.base_url,
                "api_key": mg.api_key,
                "model": chosen_model,
                "temperature": g.base_llm.temperature,
                "max_tokens": g.base_llm.max_tokens,
                "reasoning_effort": chosen_effort,
                "via": "magpie",
            }));
            if client.is_configured() {
                return (Some(client), chosen_effort);
            }
        }

        if g.base_llm.is_configured() {
            let client = if let Some(ref m) = lane_model {
                g.base_llm.with_model(m)
            } else {
                g.base_llm.clone()
            };
            let eff = Some(crate::llm::wire_reasoning_effort(lane_effort.as_deref()).to_string());
            return (Some(client), eff);
        }

        (None, None)
    }

    pub fn llm_for(&self, lane: &str) -> Option<LlmClient> {
        self.llm_and_effort_for(lane).0
    }

    /// Hot-reload `base_llm` in memory when `ctx.cfg["llm"]` is updated via browser settings / OOBE.
    pub fn reload_base_llm(&self) {
        let llm_cfg = self
            .ctx
            .cfg
            .read()
            .get("llm")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let next_llm = LlmClient::from_config(&llm_cfg);
        {
            let mut g = self.inner.write();
            g.base_llm = next_llm;
        }
        self.refresh_roster_brain_models();
        self.ctx.dirty.bump_state();
        self.sched_notify.notify_one();
    }

    fn use_demo_script(&self, lane: &str) -> bool {
        !self.no_llm && self.ctx.demo && self.llm_for(lane).is_none()
    }

    /// Non-blocking variant of [`Self::poke`] for HTTP request threads.
    ///
    /// `poke` takes `parking_lot` write locks (`inner`, `roster`, `possess`); under scheduler
    /// back-pressure a handler thread could block on those. Here the locks are only *tried*, and
    /// a contended call returns `false` immediately so the caller can degrade instead of stalling.
    pub fn try_poke(&self, lane: &str, reason: &str, delay: f64) -> bool {
        let ln = match self.ctx.roster.try_read() {
            Some(rg) => rg.lanes.get(lane).cloned(),
            None => return false,
        };
        let Some(ln) = ln else {
            return false;
        };
        if !ln.get("brain").and_then(Value::as_bool).unwrap_or(false) {
            // Not a brain lane: `poke` would no-op too, so report success.
            return true;
        }
        if self.ctx.possess.is_possessed(lane) {
            return self.ctx.possess.try_wake(lane, reason);
        }

        let due = now_sec() + delay.max(0.0);
        let mut g = match self.inner.try_write() {
            Some(g) => g,
            None => return false,
        };
        let entry = g.schedules.entry(lane.to_string()).or_insert(LaneSchedule {
            next_run: due,
            wake_reasons: Vec::new(),
            running: false,
        });
        if due < entry.next_run {
            entry.next_run = due;
        }
        let r_trim = reason.trim();
        if !r_trim.is_empty()
            && entry.wake_reasons.len() < 12
            && !entry.wake_reasons.iter().any(|x| x == r_trim)
        {
            entry.wake_reasons.push(r_trim.to_string());
        }
        drop(g);
        match self.ctx.roster.try_write() {
            Some(mut rg) => {
                if let Some(st) = rg.brain_state.get_mut(lane) {
                    st.insert("next_run".into(), json!(due));
                }
            }
            None => return false,
        }
        self.ctx.dirty.bump_state();
        self.sched_notify.notify_one();
        true
    }

    pub fn refresh_roster_brain_models(&self) {
        let lane_ids = self.ctx.roster.lane_ids();
        let mut updates: Vec<(String, String, Option<String>)> = Vec::with_capacity(lane_ids.len());
        for lid in lane_ids {
            let ln = self.ctx.roster.lane_clone(&lid).unwrap_or_default();
            let has_brain = ln.get("brain").and_then(Value::as_bool).unwrap_or(false);
            let possessed = self.ctx.possess.is_possessed(&lid);
            let (llm_opt, _) = self.llm_and_effort_for(&lid);
            let model_name = if let Some(ref c) = llm_opt {
                Some(c.model.clone())
            } else if !self.no_llm && self.ctx.demo && has_brain {
                Some("demo-script".to_string())
            } else {
                None
            };
            let status = if possessed {
                "possessed"
            } else if !has_brain {
                "off"
            } else if llm_opt.is_none() && !self.ctx.demo {
                "no_llm"
            } else if self.no_llm {
                "no_llm"
            } else {
                "idle"
            };
            updates.push((lid, status.to_string(), model_name));
        }

        let mut rg = self.ctx.roster.write();
        for (lid, status, model_name) in updates {
            if let Some(st) = rg.brain_state.get_mut(&lid) {
                let cur_st = st.get("status").and_then(Value::as_str).unwrap_or("idle");
                if cur_st != "thinking" && cur_st != "possessed" {
                    st.insert("status".into(), json!(status));
                }
                st.insert("model".into(), json!(model_name));
            }
        }
    }

    /// Wake `lane` after `delay` seconds (or forward immediately to external MCP `Possession` if possessed!).
    pub fn poke(&self, lane: &str, reason: &str, delay: f64) {
        if self.ctx.possess.is_possessed(lane) {
            self.ctx.possess.wake(lane, reason);
            return;
        }
        let Some(ln) = self.ctx.roster.lane_clone(lane) else {
            return;
        };
        if !ln.get("brain").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }

        let due = now_sec() + delay.max(0.0);
        {
            let mut g = self.inner.write();
            let entry = g.schedules.entry(lane.to_string()).or_insert(LaneSchedule {
                next_run: due,
                wake_reasons: Vec::new(),
                running: false,
            });
            if due < entry.next_run {
                entry.next_run = due;
            }
            let r_trim = reason.trim();
            if !r_trim.is_empty()
                && entry.wake_reasons.len() < 12
                && !entry.wake_reasons.iter().any(|x| x == r_trim)
            {
                entry.wake_reasons.push(r_trim.to_string());
            }
        }
        {
            let mut rg = self.ctx.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                st.insert("next_run".into(), json!(due));
            }
        }
        self.ctx.dirty.bump_state();
        self.sched_notify.notify_one();
    }

    pub fn on_agent_created(&self, lid: &str) {
        {
            let mut g = self.inner.write();
            g.schedules.entry(lid.to_string()).or_insert(LaneSchedule {
                next_run: now_sec() + 5.0,
                wake_reasons: vec!["新建上岗".to_string()],
                running: false,
            });
        }
        self.refresh_roster_brain_models();
        self.maybe_sync_magpie_plugin();
        self.sched_notify.notify_one();
    }

    pub fn maybe_sync_magpie_plugin(&self) {
        if self.ctx.demo {
            return;
        }
        let _guard = self.sync_lock.lock();
        let mg_opt = self.inner.read().magpie_cfg.clone();
        let models = mg_opt.map(|m| m.models).unwrap_or_default();
        let mut lanes = Vec::new();
        let mut chosen = Vec::new();
        for lid in self.ctx.roster.lane_ids() {
            if let Some(ln) = self.ctx.roster.lane_clone(&lid) {
                if ln.get("brain").and_then(Value::as_bool).unwrap_or(false) {
                    let nm = ln
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&lid)
                        .to_string();
                    if let Some(m) = ln
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && *s != "default")
                    {
                        chosen.push(m.to_string());
                    }
                    lanes.push((lid, nm));
                }
            }
        }
        let _ = sync_magpie_settings(&self.ctx.repo_root, &lanes, &models, &chosen);
    }

    pub fn spawn_scheduler(self: &Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        // 1. Hot-watch `magpie.json` every 3s via lightweight metadata `(mtime, len)`.
        //    The file is usually absent on a fresh install: avoid re-`stat`ing a missing
        //    path every tick and back off to 10s (same `(None, _)` signature, so a later
        //    creation still triggers a reload on the next tick).
        if !self.ctx.demo {
            // First pass runs immediately: `magpie_sig` is seeded from the on-disk file at
            // construction, so without this the 3s poller would treat the startup state as
            // unchanged and `settings.gen.js` would stay stale for up to one poll interval.
            self.check_magpie_hot_reload();
            let slf = self.clone();
            let mut rx = shutdown.clone();
            tokio::spawn(async move {
                loop {
                    let interval = if slf.inner.read().magpie_sig.is_some() {
                        Duration::from_secs(3)
                    } else {
                        Duration::from_secs(10)
                    };
                    tokio::select! {
                        _ = rx.changed() => if *rx.borrow() { break; },
                        _ = tokio::time::sleep(interval) => {}
                    }
                    slf.check_magpie_hot_reload();
                }
            });
        }

        // 2. Event-driven lane thinker dispatcher
        let slf = self.clone();
        tokio::spawn(async move {
            slf.scheduler_loop(&mut shutdown).await;
        });
    }

    fn check_magpie_hot_reload(&self) {
        let sig = file_sig(&self.magpie_file);
        let prev_sig = self.inner.read().magpie_sig;
        if sig == prev_sig {
            return;
        }
        let next_cfg = read_magpie(Some(&self.magpie_file));
        {
            let mut g = self.inner.write();
            g.magpie_sig = sig;
            g.magpie_cfg = next_cfg;
        }
        self.refresh_roster_brain_models();
        self.maybe_sync_magpie_plugin();
        self.ctx.dirty.bump_state();
        self.sched_notify.notify_one();
    }

    async fn scheduler_loop(self: &Arc<Self>, shutdown: &mut watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            if self.no_llm || self.is_paused() {
                let notified = self.sched_notify.notified();
                tokio::select! {
                    _ = shutdown.changed() => if *shutdown.borrow() { break; },
                    _ = notified => {}
                }
                continue;
            }

            let now = now_sec();
            let mut to_launch: Vec<(String, Vec<String>)> = Vec::new();
            let mut min_wait = 30.0_f64;

            // Step 1: Prune cycle log and check slot / rate capacity under lock (no external calls!)
            let (free_slots, paused_snapshot) = {
                let mut g = self.inner.write();
                while let Some(&front) = g.cycle_log.front() {
                    if now - front > 3600.0 {
                        g.cycle_log.pop_front();
                    } else {
                        break;
                    }
                }

                let cur_active = self.active_thinkers.load(Ordering::Acquire);
                let eff_cap = if g.parallel_thinkers == 0 {
                    16
                } else {
                    g.parallel_thinkers
                };
                let free_slots = eff_cap.saturating_sub(cur_active);
                let rate_limited =
                    g.max_cycles_per_hour > 0 && g.cycle_log.len() >= g.max_cycles_per_hour;

                if rate_limited {
                    if let Some(&oldest) = g.cycle_log.front() {
                        min_wait = (3600.0 - (now - oldest)).clamp(1.0, 30.0);
                    }
                    (0, HashSet::new())
                } else {
                    (free_slots, g.paused_lanes.clone())
                }
            };

            // Step 2: Gather eligible lane metadata OUTSIDE `self.inner` lock (prevents self-deadlock & cross-lock contention!)
            if free_slots > 0 {
                let mut eligible: Vec<(String, f64, bool)> = Vec::new();
                for lid in self.ctx.roster.lane_ids() {
                    if paused_snapshot.contains(&lid) || self.ctx.possess.is_possessed(&lid) {
                        continue;
                    }
                    let Some(ln) = self.ctx.roster.lane_clone(&lid) else {
                        continue;
                    };
                    if !ln.get("brain").and_then(Value::as_bool).unwrap_or(false) {
                        continue;
                    }
                    let can_run = self.llm_for(&lid).is_some() || self.use_demo_script(&lid);
                    if !can_run {
                        continue;
                    }
                    let cad_min = ln
                        .get("cadence_min")
                        .and_then(Value::as_f64)
                        .unwrap_or(30.0);
                    let heartbeat_on = self.ctx.team.enabled(&lid, "heartbeat");
                    eligible.push((lid, cad_min, heartbeat_on));
                }

                // Step 3: Commit due lane dispatches under `self.inner.write()` with zero external lock calls
                let mut g = self.inner.write();
                let mut due_lanes: Vec<(f64, String)> = Vec::new();
                for (lid, cad_min, heartbeat_on) in eligible {
                    if g.paused_lanes.contains(&lid) {
                        continue;
                    }
                    let entry = g.schedules.entry(lid.clone()).or_insert(LaneSchedule {
                        next_run: if heartbeat_on && cad_min > 0.0 {
                            now + cad_min * 60.0
                        } else {
                            f64::INFINITY
                        },
                        wake_reasons: Vec::new(),
                        running: false,
                    });

                    if entry.running {
                        continue;
                    }
                    if entry.next_run <= now {
                        due_lanes.push((entry.next_run, lid));
                    } else if entry.next_run.is_finite() {
                        min_wait = min_wait.min(entry.next_run - now);
                    }
                }

                // Hub gets slight priority when due simultaneously
                due_lanes.sort_by(|a, b| {
                    let a_hub = a.1 == "hub";
                    let b_hub = b.1 == "hub";
                    b_hub
                        .cmp(&a_hub)
                        .then_with(|| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
                });

                for (_, lid) in due_lanes.into_iter().take(free_slots) {
                    if g.max_cycles_per_hour > 0 && g.cycle_log.len() >= g.max_cycles_per_hour {
                        break;
                    }
                    if let Some(entry) = g.schedules.get_mut(&lid) {
                        entry.running = true;
                        let reasons = if entry.wake_reasons.is_empty() {
                            vec!["定时心跳".to_string()]
                        } else {
                            std::mem::take(&mut entry.wake_reasons)
                        };
                        g.cycle_log.push_back(now);
                        self.active_thinkers.fetch_add(1, Ordering::AcqRel);
                        to_launch.push((lid, reasons));
                    }
                }
            }

            if !to_launch.is_empty() {
                for (lid, reasons) in to_launch {
                    let slf = self.clone();
                    tokio::spawn(async move {
                        slf.run_lane_cycle(&lid, reasons).await;
                    });
                }
                // Yield briefly and check if more slots remain
                tokio::task::yield_now().await;
                continue;
            }

            let notified = self.sched_notify.notified();
            tokio::select! {
                _ = shutdown.changed() => if *shutdown.borrow() { break; },
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_secs_f64(min_wait.clamp(0.1, 30.0))) => {}
            }
        }
    }

    async fn run_lane_cycle(self: &Arc<Self>, lane: &str, reasons: Vec<String>) {
        // Always release the lane's scheduler slot, even if a tool, state update, or
        // future cancellation panics below.
        let mut slot = LaneCycleGuard::new(self.clone(), lane);
        let reason_str = reasons.join("；");
        let lname = self.ctx.roster.lane_name(lane);
        let (llm_opt, effort) = self.llm_and_effort_for(lane);
        let model_label = llm_opt
            .as_ref()
            .map(|c| c.model.clone())
            .unwrap_or_else(|| "demo-script".to_string());

        {
            let mut rg = self.ctx.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                st.insert("status".into(), json!("thinking"));
                st.insert("model".into(), json!(model_label));
                st.insert("wake_reason".into(), json!(reason_str));
            }
        }
        self.ctx.dirty.bump_state();

        let unread_max_before = self
            .ctx
            .team
            .unread(lane)
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_u64))
            .max()
            .unwrap_or(0);

        let cycle_res = if let Some(ref llm) = llm_opt {
            self.run_llm_turn(lane, &lname, &reason_str, llm, effort.as_deref())
                .await
        } else if self.use_demo_script(lane) {
            Ok(self.run_demo_script_turn(lane, &lname, &reason_str).await)
        } else {
            Err("未配置可用的大模型 API Key".to_string())
        };

        let finish_ts = now_sec();
        let ln = self.ctx.roster.lane_clone(lane).unwrap_or_default();
        let cad_min = ln
            .get("cadence_min")
            .and_then(Value::as_f64)
            .unwrap_or(30.0);
        let heartbeat_on = self.ctx.team.enabled(lane, "heartbeat");
        let default_next = if self.ctx.demo && self.use_demo_script(lane) {
            finish_ts + 45.0
        } else if heartbeat_on && cad_min > 0.0 {
            finish_ts + cad_min * 60.0
        } else {
            f64::INFINITY
        };

        // Commit the next run while `entry.running` is still true; the guard flips it
        // false on drop, after all state/next_run writes are visible.
        let next_run = {
            let mut g = self.inner.write();
            let fail_streak = if cycle_res.is_err() {
                let streak = g.failure_streak.entry(lane.to_string()).or_insert(0);
                *streak = streak.saturating_add(1);
                *streak
            } else {
                g.failure_streak.remove(lane);
                0
            };
            if let Some(entry) = g.schedules.get_mut(lane) {
                if cycle_res.is_err() {
                    // Do not retry a broken endpoint/key at full cadence. Bounded
                    // exponential backoff keeps recovery possible without burning
                    // one reasoning turn per lane on every tick.
                    entry.next_run = finish_ts + failure_backoff_secs(fail_streak, cad_min);
                } else if !entry.wake_reasons.is_empty() && entry.next_run <= finish_ts {
                    entry.next_run = finish_ts + 2.0;
                } else {
                    entry.next_run = default_next;
                }
                entry.next_run
            } else if cycle_res.is_err() {
                finish_ts + failure_backoff_secs(fail_streak, cad_min)
            } else {
                default_next
            }
        };

        match cycle_res {
            Ok(thought) => {
                if unread_max_before > 0 {
                    self.ctx.team.mark_read(lane, unread_max_before);
                }
                let clipped: String = thought.trim().chars().take(400).collect();
                let possessed_now = self.ctx.possess.is_possessed(lane);
                {
                    let mut rg = self.ctx.roster.write();
                    if let Some(st) = rg.brain_state.get_mut(lane) {
                        let runs = st.get("runs").and_then(Value::as_u64).unwrap_or(0) + 1;
                        if !possessed_now {
                            st.insert("status".into(), json!("idle"));
                        }
                        st.insert("last_run".into(), json!(finish_ts));
                        st.insert(
                            "next_run".into(),
                            if next_run.is_finite() {
                                json!(next_run)
                            } else {
                                Value::Null
                            },
                        );
                        st.insert("last_thought".into(), json!(clipped));
                        st.insert("runs".into(), json!(runs));
                    }
                }
                // Mark the cycle complete before journal compression: a compression
                // panic must not be misreported as a failed reasoning cycle.
                slot.complete();
                if !clipped.is_empty() {
                    if let Some((old_sum, lines)) = self
                        .ctx
                        .memory
                        .push_conclusion_check_compress(lane, &clipped)
                    {
                        // Reuse this cycle's client instead of rebuilding it via `llm_for`
                        // (which re-reads config and constructs a fresh reqwest pool).
                        let compressed = if let Some(llm) = llm_opt.as_ref() {
                            compress_journal_with_llm(llm, &lname, &old_sum, &lines).await
                        } else {
                            None
                        };
                        self.ctx
                            .memory
                            .finish_compression(lane, &old_sum, &lines, compressed);
                    }
                }
            }
            Err(err) => {
                let err_clip: String = err.chars().take(240).collect();
                self.ctx.bus.emit(
                    "alert",
                    format!("🧠 「{lname}」思考出错：{err_clip}"),
                    Some(lane),
                    Some(&format!("brain:{lname}")),
                    None,
                    Some(json!({"error": err_clip})),
                );
                let possessed_now = self.ctx.possess.is_possessed(lane);
                let mut rg = self.ctx.roster.write();
                if let Some(st) = rg.brain_state.get_mut(lane) {
                    let errs = st.get("errors").and_then(Value::as_u64).unwrap_or(0) + 1;
                    if !possessed_now {
                        st.insert("status".into(), json!("error"));
                    }
                    st.insert("last_run".into(), json!(finish_ts));
                    st.insert(
                        "next_run".into(),
                        if next_run.is_finite() {
                            json!(next_run)
                        } else {
                            Value::Null
                        },
                    );
                    st.insert("last_thought".into(), json!(format!("错误：{err_clip}")));
                    st.insert("errors".into(), json!(errs));
                }
                slot.complete();
            }
        }
    }

    async fn run_llm_turn(
        &self,
        lane: &str,
        lname: &str,
        wake_reason: &str,
        llm: &LlmClient,
        effort: Option<&str>,
    ) -> Result<String, String> {
        let ln = self.ctx.roster.lane_clone(lane).unwrap_or_default();
        let max_rounds = ln
            .get("max_tool_rounds")
            .and_then(Value::as_u64)
            .or_else(|| {
                self.ctx
                    .cfg
                    .read()
                    .get("llm")
                    .and_then(|l| l.get("max_tool_rounds"))
                    .and_then(Value::as_u64)
            })
            .unwrap_or(8)
            .clamp(2, 20) as usize;

        let sys_prompt = system_prompt_for(&self.ctx, lane);
        let live_ctx = render_context(&self.ctx, lane, wake_reason);
        let tool_schemas = self.tools.openai_schemas_for_lane(lane);
        let actor = format!("brain:{lname}");
        let session_tag = format!("mingyue-{lane}");

        let mut messages = vec![
            json!({ "role": "system", "content": sys_prompt }),
            json!({ "role": "user", "content": live_ctx }),
        ];

        self.ctx.bus.emit(
            "think",
            format!("🧠 「{lname}」开始思考（原因：{wake_reason}）"),
            Some(lane),
            Some(&actor),
            None,
            Some(json!({"model": llm.model, "reason": wake_reason})),
        );

        let mut final_text = String::new();

        for round in 0..max_rounds {
            // Abort gracefully if external agent possessed this lane mid-turn
            if self.ctx.possess.is_possessed(lane) {
                return Ok("（思考途中被外部 agent 接管，已礼让退出）".to_string());
            }

            fold_old_tool_results(&mut messages, 4, TURN_BUDGET);
            let choice_mode = if round + 1 >= max_rounds {
                Some("none")
            } else {
                Some("auto")
            };
            let pass_tools = if round + 1 >= max_rounds {
                &[][..]
            } else {
                tool_schemas.as_slice()
            };

            let (mut assistant_msg, call_usage) = llm
                .chat(
                    &messages,
                    pass_tools,
                    choice_mode,
                    effort,
                    Some(&session_tag),
                )
                .await
                .map_err(|e| e.0)?;

            self.inner.write().total_usage.add_assign(&call_usage);

            assistant_msg.remove("_finish");
            let content_str = assistant_msg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !content_str.is_empty() {
                final_text = content_str.clone();
            }

            let tool_calls = assistant_msg
                .get("tool_calls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let mut stored_assistant = Map::new();
            stored_assistant.insert("role".into(), json!("assistant"));
            stored_assistant.insert(
                "content".into(),
                assistant_msg.get("content").cloned().unwrap_or(json!("")),
            );
            if !tool_calls.is_empty() {
                stored_assistant.insert("tool_calls".into(), Value::Array(tool_calls.clone()));
            }
            if let Some(rc) = assistant_msg.get("reasoning_content") {
                stored_assistant.insert("reasoning_content".into(), rc.clone());
            }
            messages.push(Value::Object(stored_assistant));

            if tool_calls.is_empty() {
                break;
            }

            // Parse tool calls preserving exact sequence
            let mut parsed_calls: Vec<(String, String, Value, bool)> =
                Vec::with_capacity(tool_calls.len());
            for (idx, tc) in tool_calls.iter().enumerate() {
                let call_id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{round}_{idx}"));
                let fn_obj = tc.get("function").and_then(Value::as_object);
                let name = fn_obj
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let raw_args = fn_obj
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                let ro = self.tools.is_read_only(&name);
                parsed_calls.push((call_id, name, args, ro));
            }

            // Execute consecutive `is_read_only == true` runs concurrently via `join_all` (strictly order-preserving!),
            // and mutating tools sequentially!
            let mut i = 0usize;
            while i < parsed_calls.len() {
                if parsed_calls[i].3 {
                    let mut j = i + 1;
                    while j < parsed_calls.len() && parsed_calls[j].3 {
                        j += 1;
                    }
                    let slice = &parsed_calls[i..j];
                    if slice.len() >= 2 {
                        let futs = slice.iter().map(|(_, name, args, _)| {
                            self.tools.call(&self.ctx, lane, name, args.clone(), &actor)
                        });
                        let outputs = join_all(futs).await;
                        for ((call_id, _, _, _), out) in slice.iter().zip(outputs) {
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": tool_text(&out, TOOL_RESULT_MAX),
                            }));
                        }
                    } else {
                        let (call_id, name, args, _) = &slice[0];
                        let out = self
                            .tools
                            .call(&self.ctx, lane, name, args.clone(), &actor)
                            .await;
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": tool_text(&out, TOOL_RESULT_MAX),
                        }));
                    }
                    i = j;
                } else {
                    let (call_id, name, args, _) = &parsed_calls[i];
                    let out = self
                        .tools
                        .call(&self.ctx, lane, name, args.clone(), &actor)
                        .await;
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": tool_text(&out, TOOL_RESULT_MAX),
                    }));
                    i += 1;
                }
            }
        }

        let summary = if final_text.is_empty() {
            "（已完成本轮工具操作）".to_string()
        } else {
            final_text
        };
        let short_sum: String = summary.chars().take(220).collect();
        self.ctx.bus.emit(
            "think",
            format!("💡 「{lname}」：{short_sum}"),
            Some(lane),
            Some(&actor),
            None,
            None,
        );
        Ok(summary)
    }

    /// Deterministic offline `DemoScript` when running `mingyue --demo` without an LLM key.
    async fn run_demo_script_turn(&self, lane: &str, lname: &str, wake_reason: &str) -> String {
        let turn = {
            let mut g = self.inner.write();
            let c = g.demo_turn_counts.entry(lane.to_string()).or_insert(0);
            *c += 1;
            *c
        };
        let actor = format!("brain:{lname}");
        let summary = match lane {
            "hub" => {
                if turn == 1 {
                    // `set_lane_focus` overwrites (and persists to assignments.json), so the
                    // demo script must not clobber a focus that business lanes already have.
                    let demo_focus = [
                        (
                            "farm",
                            "优先收获成熟土豆与小麦，保种≥3粒，余粮送厨长烤制盐烤土豆。",
                        ),
                        (
                            "shop",
                            "盯紧 3,3 挂单亭求购与本区行商单，保持商业考核有效。",
                        ),
                    ];
                    let mut set_lanes = Vec::new();
                    let mut kept_lanes = Vec::new();
                    for (lane_id, focus) in demo_focus {
                        let existing = self
                            .ctx
                            .roster
                            .focus_of(lane_id)
                            .is_some_and(|f| !f.trim().is_empty());
                        if existing {
                            kept_lanes.push(lane_id);
                            continue;
                        }
                        let _ = self
                            .tools
                            .call(
                                &self.ctx,
                                "hub",
                                "set_lane_focus",
                                json!({ "lane": lane_id, "focus": focus }),
                                &actor,
                            )
                            .await;
                        set_lanes.push(lane_id);
                    }
                    if kept_lanes.is_empty() {
                        "演示中枢首轮巡盘完成：已为农长与掌柜下发本阶段经营重点。".to_string()
                    } else {
                        format!(
                            "演示中枢首轮巡盘完成：已下发重点 {}；{} 已有业务线重点，保留未覆盖。",
                            if set_lanes.is_empty() {
                                "（无）".to_string()
                            } else {
                                set_lanes.join("、")
                            },
                            kept_lanes.join("、")
                        )
                    }
                } else {
                    let _ = self
                        .tools
                        .call(
                            &self.ctx,
                            "hub",
                            "send_message",
                            json!({
                                "to": "shop",
                                "text": "关注 3,3 盘口熟食求购单，库存充裕时可顺手成交变现。"
                            }),
                            &actor,
                        )
                        .await;
                    format!("演示中枢第 {turn} 轮协调完成（触发：{wake_reason}）。")
                }
            }
            "farm" | "cook" | "shop" | "store" | "dip" | "intel" => {
                let res_list = self.ctx.roster.lane_residents(lane);
                for r in res_list.iter().filter(|r| r.status == "awake").take(2) {
                    let _ = self
                        .tools
                        .call(
                            &self.ctx,
                            lane,
                            "set_intent",
                            json!({
                                "acct": r.slug,
                                "intent": format!("在 {} 按「{lname}」职责值守待命", r.block.as_deref().unwrap_or("3,3"))
                            }),
                            &actor,
                        )
                        .await;
                }
                format!(
                    "演示「{lname}」第 {turn} 轮例行值守与意图更新完成（原因：{wake_reason}）。"
                )
            }
            _ => format!("演示「{lname}」巡检正常（原因：{wake_reason}）。"),
        };

        self.ctx.bus.emit(
            "think",
            format!("💡 「{lname}」(演示脚本)：{summary}"),
            Some(lane),
            Some(&actor),
            None,
            None,
        );
        summary
    }

    pub fn state(&self) -> Value {
        let now = now_sec();
        let max_rounds = self
            .ctx
            .cfg
            .read()
            .get("llm")
            .and_then(|l| l.get("max_tool_rounds"))
            .and_then(Value::as_u64)
            .unwrap_or(8);
        let g = self.inner.read();
        let cycles_last_hour = g.cycle_log.iter().filter(|&&ts| now - ts <= 3600.0).count();

        let (via, model, base_url, configured, magpie_opts, magpie_def_eff) =
            if let Some(ref mg) = g.magpie_cfg {
                let opts: Vec<Value> = model_options(&mg.models, &[], 23)
                    .into_iter()
                    .map(|(id, label)| json!({"id": id, "name": label, "label": label}))
                    .collect();
                (
                    "magpie".to_string(),
                    if self.no_llm {
                        None
                    } else {
                        Some(mg.model.clone())
                    },
                    mg.base_url.clone(),
                    !self.no_llm,
                    opts,
                    mg.default_effort.clone(),
                )
            } else {
                let is_cfg = !self.no_llm && g.base_llm.is_configured();
                (
                    g.base_llm.via.clone(),
                    if is_cfg {
                        Some(g.base_llm.model.clone())
                    } else {
                        None
                    },
                    g.base_llm.base_url.clone(),
                    is_cfg,
                    Vec::new(),
                    None,
                )
            };

        let demo_script = !self.no_llm && self.ctx.demo && !configured;
        let kind = if configured {
            "llm"
        } else if demo_script {
            "demo"
        } else {
            "none"
        };
        let active_now = self.active_thinkers.load(Ordering::Relaxed);

        let mut lane_next: BTreeMap<String, Value> = BTreeMap::new();
        for (lid, sch) in &g.schedules {
            lane_next.insert(
                lid.clone(),
                if sch.next_run.is_finite() {
                    json!(sch.next_run)
                } else {
                    Value::Null
                },
            );
        }

        json!({
            "kind": kind,
            "paused": self.is_paused(),
            "no_llm": self.no_llm,
            "llm_configured": configured,
            "demo_script": demo_script,
            "via": via,
            // Which config layer won the three-key merge: the `magpie.json` overlay shadows
            // the `mingyue.json` `llm` section whenever it is usable (`read_magpie`).
            "llm_config_layer": if g.magpie_cfg.is_some() { "magpie" } else { "mingyue.json" },
            "model": model,
            "models": magpie_opts,
            "magpie_models": magpie_opts,
            "base_url": base_url,
            "max_tool_rounds": max_rounds,
            "reasoning_effort": g.base_llm.effort,
            "parallel_thinkers": g.parallel_thinkers,
            "workers": if g.parallel_thinkers == 0 { 16 } else { g.parallel_thinkers },
            "thinking_now": active_now,
            "active_thinkers": active_now,
            "max_cycles_per_hour": g.max_cycles_per_hour,
            "cycles_last_hour": cycles_last_hour,
            "usage": g.total_usage.to_json(),
            "magpie_default_effort": magpie_def_eff,
            "next_runs": lane_next,
            "lane_failure_streak": g.failure_streak.clone(),
        })
    }
}

fn file_sig(path: &PathBuf) -> Option<(Option<SystemTime>, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

async fn compress_journal_with_llm(
    llm: &LlmClient,
    lane_name: &str,
    old_summary: &str,
    lines: &[String],
) -> Option<String> {
    if !llm.is_configured() {
        return None;
    }
    let prompt = format!(
        "请把「{lane_name}」之前的长期记忆摘要与较早几轮结论合并压缩成一段不超过 450 字的中文备忘（保留关键数字、地块 ID、经验教训和未完事项，不要客套）：\n\n\
         【旧摘要】\n{}\n\n\
         【新增待归档记录】\n{}",
        if old_summary.is_empty() { "（无）" } else { old_summary },
        lines.join("\n")
    );
    let msgs = vec![
        json!({"role": "system", "content": "你是简练的团队档案员，只输出合并后的摘要正文。"}),
        json!({"role": "user", "content": prompt}),
    ];
    let (resp, _) = llm
        .chat(
            &msgs,
            &[],
            None,
            Some(crate::llm::DEFAULT_REASONING_EFFORT),
            None,
        )
        .await
        .ok()?;
    resp.get("content")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_backoff_grows_then_caps_at_cadence() {
        // 30-minute heartbeat lane: 5m, 10m, 20m, then capped at the 30m cadence.
        assert_eq!(failure_backoff_secs(1, 30.0), 300.0);
        assert_eq!(failure_backoff_secs(2, 30.0), 600.0);
        assert_eq!(failure_backoff_secs(3, 30.0), 1200.0);
        assert_eq!(failure_backoff_secs(4, 30.0), 1800.0);
        assert_eq!(failure_backoff_secs(99, 30.0), 1800.0);
    }

    #[test]
    fn failure_backoff_respects_fast_and_event_driven_lanes() {
        // A 1-minute cadence must never retry a broken endpoint more often than the
        // normal heartbeat; the base 5-minute delay is the floor.
        assert_eq!(failure_backoff_secs(1, 1.0), 300.0);
        assert_eq!(failure_backoff_secs(99, 1.0), 300.0);
        // No heartbeat (cadence 0 / non-finite) still recovers, capped at 30m.
        assert_eq!(failure_backoff_secs(1, 0.0), 300.0);
        assert_eq!(failure_backoff_secs(99, 0.0), 1800.0);
        assert_eq!(failure_backoff_secs(1, f64::INFINITY), 300.0);
        // Very long cadence: backoff may grow to the cadence, never beyond it.
        assert_eq!(failure_backoff_secs(99, 120.0), 7200.0);
    }

    #[tokio::test]
    async fn lane_cycle_guard_releases_slot_and_surfaces_abort() {
        let dir = std::env::temp_dir().join(format!(
            "mingyue_brain_guard_{}_{}",
            std::process::id(),
            now_sec() as u64
        ));
        let _ = fs::remove_dir_all(&dir);
        let app = crate::app::MingyueApp::start(crate::app::AppOptions {
            repo_root: dir.clone(),
            demo: true,
            no_llm: true,
            ..Default::default()
        })
        .await
        .expect("demo app should start");
        // Keep the real scheduler out of this test while we simulate an in-flight cycle.
        app.brains.set_paused(true);

        let lane = "farm";
        {
            let mut g = app.brains.inner.write();
            let entry = g.schedules.get_mut(lane).expect("farm lane schedule");
            entry.running = true;
            entry.next_run = 0.0;
            g.failure_streak.insert(lane.to_string(), 2);
        }
        {
            let mut rg = app.ctx.roster.write();
            let st = rg.brain_state.get_mut(lane).expect("farm brain state");
            st.insert("status".into(), json!("thinking"));
        }
        app.brains.active_thinkers.store(1, Ordering::Release);

        {
            // No `complete()`: this is the panic/abort path.
            let _guard = LaneCycleGuard::new(app.brains.clone(), lane);
        }

        {
            let g = app.brains.inner.read();
            let entry = g.schedules.get(lane).expect("farm schedule");
            assert!(
                !entry.running,
                "aborted cycle must release the running flag"
            );
            assert!(
                entry.next_run > now_sec(),
                "aborted cycle must move a stale due time out of the hot path"
            );
            assert_eq!(
                g.failure_streak.get(lane).copied(),
                Some(2),
                "guard must not clear the failure streak of an aborted cycle"
            );
        }
        assert_eq!(
            app.brains.active_thinkers.load(Ordering::Acquire),
            0,
            "aborted cycle must release the concurrency slot"
        );
        let status = app
            .ctx
            .roster
            .read()
            .brain_state
            .get(lane)
            .and_then(|st| st.get("status"))
            .and_then(Value::as_str)
            .map(str::to_string);
        assert_eq!(status.as_deref(), Some("error"));

        app.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
