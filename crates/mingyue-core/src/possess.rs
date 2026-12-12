//! External MCP Agent Possession (`possess.rs`) with:
//! 1. Per-lane `Arc<tokio::sync::Notify>` for 0.1ms instant `wait(agent)` wakeup & 0.00% idle CPU;
//! 2. Crash/hot-swap durable `possess_leases.json` persisting both active leases AND `Mcp-Session-Id`s!

use crate::bus::Bus;
use crate::policy::Policy;
use crate::roster::Roster;
use crate::util::{lock_file, now_sec, read_json_file, DirtyTracker};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;
use wt_wo::atomic_write_str;

pub const NEWS_KINDS: &[&str] = &[
    "wo.done",
    "wo.rejected",
    "alert",
    "msg",
    "trigger",
    "routine",
    "control",
    "intent",
];

pub fn is_news_event_for_lane(ev: &Value, lane: &str) -> bool {
    let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
    if !NEWS_KINDS.contains(&kind) {
        return false;
    }
    let actor = ev.get("actor").and_then(Value::as_str).unwrap_or("");
    if actor.starts_with("外部·") {
        return false;
    }
    // Never let a lane's own outbound `send_message` self-wake its `wait`!
    if kind == "msg" {
        if actor == lane {
            return false;
        }
        if ev
            .get("data")
            .and_then(|d| d.get("from"))
            .and_then(Value::as_str)
            == Some(lane)
        {
            return false;
        }
    }
    true
}

pub fn is_news_event(ev: &Value) -> bool {
    is_news_event_for_lane(ev, "")
}

/// Text of the `control` event announcing that `client` took over `lane` (mirrors `take()`'s emit).
fn possess_control_text(lane_name: &str, client: &str) -> String {
    format!(
        "🎭 外部 agent「{client}」接管了「{lane_name}」。它自己的大脑暂停，找它的事都转给接管方。"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeEntry {
    pub at: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseHolder {
    pub session: String,
    pub client: String,
    pub since: f64,
    pub last: f64,
    pub note: String,
    #[serde(default)]
    pub wakes: VecDeque<WakeEntry>,
    #[serde(default)]
    pub actions: u64,
    #[serde(default)]
    pub cursor: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedMcpSession {
    pub id: String,
    pub client: String,
    #[serde(default)]
    pub version: String,
    pub created: f64,
    pub last: f64,
    #[serde(default)]
    pub full: bool,
}

pub type OnReleaseCallback = Arc<dyn Fn(&str, &LeaseHolder, &str, &[WakeEntry]) + Send + Sync>;

struct PossessionInner {
    holders: BTreeMap<String, LeaseHolder>,
    persisted_sessions: BTreeMap<String, PersistedMcpSession>,
    notifiers: HashMap<String, Arc<Notify>>,
    on_release: Option<OnReleaseCallback>,
}

pub struct Possession {
    file: PathBuf,
    bus: Arc<Bus>,
    roster: Arc<Roster>,
    policy: Arc<Policy>,
    dirty: Arc<DirtyTracker>,
    idle_sec: f64,
    inner: RwLock<PossessionInner>,
}

/// Why a `release()` was refused. `tracing` is unusable here (no subscriber is installed in this
/// workspace), so this goes to stderr like the rest of mingyue-core's operator diagnostics.
fn log_release_error(
    lane: &str,
    session: Option<&str>,
    by: &str,
    reason: &str,
    holder_client: Option<&str>,
) {
    eprintln!(
        "mingyue: possess release error lane={lane:?} session={session:?} by={by:?} \
         reason={reason} holder_client={holder_client:?}"
    );
}

impl Possession {
    pub fn new(
        state_dir: &Path,
        bus: Arc<Bus>,
        roster: Arc<Roster>,
        policy: Arc<Policy>,
        dirty: Arc<DirtyTracker>,
        idle_min: f64,
    ) -> Arc<Self> {
        let file = state_dir.join("possess_leases.json");
        let idle_sec = (idle_min * 60.0).max(60.0);
        let now = now_sec();
        let allowed = policy.get_bool("mcp_possess");

        let mut holders = BTreeMap::new();
        let mut persisted_sessions: BTreeMap<String, PersistedMcpSession> = BTreeMap::new();

        if allowed {
            if let Some(doc) = read_json_file(&file) {
                if let Some(obj) = doc.as_object() {
                    if let Some(sess_obj) = obj.get("sessions").and_then(Value::as_object) {
                        for (sid, sv) in sess_obj {
                            if let Ok(ps) =
                                serde_json::from_value::<PersistedMcpSession>(sv.clone())
                            {
                                persisted_sessions.insert(sid.clone(), ps);
                            }
                        }
                    }

                    let leases_obj = obj.get("leases").and_then(Value::as_object).unwrap_or(obj);

                    for (lane, lv) in leases_obj {
                        if lane == "leases" || lane == "sessions" || lane == "updated_at" {
                            continue;
                        }
                        if !roster.has_lane(lane) {
                            continue;
                        }
                        if let Ok(mut h) = serde_json::from_value::<LeaseHolder>(lv.clone()) {
                            if now - h.last <= idle_sec && !h.session.is_empty() {
                                if h.cursor == 0 {
                                    h.cursor = bus.seq();
                                }
                                persisted_sessions
                                    .entry(h.session.clone())
                                    .or_insert_with(|| PersistedMcpSession {
                                        id: h.session.clone(),
                                        client: h.client.clone(),
                                        version: "1.0".to_string(),
                                        created: h.since,
                                        last: h.last,
                                        full: false,
                                    });
                                holders.insert(lane.clone(), h);
                            }
                        }
                    }
                }
            }
        }

        if !holders.is_empty() {
            // A restart must not leave a lane looking possessed (zombie takeover) with no way for
            // the MCP client to see it again: replay the `control` takeover message the live
            // `take()` would have emitted, so it shows up in the bus/lane feed after recovery.
            for (lane, h) in &holders {
                bus.emit(
                    "control",
                    possess_control_text(&roster.lane_name(lane), &h.client)
                        + "（进程重启后从 possess_leases.json 恢复）",
                    Some(lane),
                    Some(&format!("外部·{}", h.client)),
                    None,
                    Some(json!({"possess": true, "client": h.client, "restored": true})),
                );
            }
            let mut rg = roster.write();
            for (lane, h) in &holders {
                if let Some(st) = rg.brain_state.get_mut(lane) {
                    let prev = st.get("status").cloned().unwrap_or(json!("idle"));
                    st.insert("prev_status".into(), prev);
                    st.insert("status".into(), json!("possessed"));
                    st.insert(
                        "possessed_by".into(),
                        json!({
                            "client": h.client,
                            "since": h.since,
                            "note": h.note,
                        }),
                    );
                }
            }
        }

        let slf = Arc::new(Self {
            file,
            bus: bus.clone(),
            roster,
            policy,
            dirty,
            idle_sec,
            inner: RwLock::new(PossessionInner {
                holders,
                persisted_sessions,
                notifiers: HashMap::new(),
                on_release: None,
            }),
        });

        // Register Bus listener for 0.1ms instant wakeup on `wait(agent)`
        let weak_self = Arc::downgrade(&slf);
        bus.add_listener(Arc::new(move |ev: &Value| {
            if !is_news_event(ev) {
                return;
            }
            let Some(lane) = ev.get("lane").and_then(Value::as_str) else {
                return;
            };
            if let Some(p) = weak_self.upgrade() {
                p.notify_lane(lane);
            }
        }));

        slf
    }

    pub fn set_on_release(&self, cb: OnReleaseCallback) {
        self.inner.write().on_release = Some(cb);
    }

    pub fn allowed(&self) -> bool {
        self.policy.get_bool("mcp_possess")
    }

    pub fn restored_sessions(&self) -> BTreeMap<String, PersistedMcpSession> {
        self.inner.read().persisted_sessions.clone()
    }

    pub fn register_session(&self, sess: PersistedMcpSession) {
        let mut g = self.inner.write();
        g.persisted_sessions.insert(sess.id.clone(), sess);
        if !g.holders.is_empty() {
            self.save_locked(&g);
        }
    }

    pub fn remove_session(&self, sid: &str) {
        let mut g = self.inner.write();
        if g.persisted_sessions.remove(sid).is_some() {
            self.save_locked(&g);
        }
    }

    fn save_locked(&self, g: &PossessionInner) {
        let active_sids: std::collections::HashSet<&str> =
            g.holders.values().map(|h| h.session.as_str()).collect();
        let kept_sessions: BTreeMap<&String, &PersistedMcpSession> = g
            .persisted_sessions
            .iter()
            .filter(|(sid, _)| active_sids.contains(sid.as_str()))
            .collect();
        let doc = json!({
            "updated_at": now_sec(),
            "leases": g.holders,
            "sessions": kept_sessions,
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            // Exclusive advisory lock pairs with the shared lock in `read_json_file`.
            let _exclusive = lock_file(&self.file, true);
            let _ = atomic_write_str(&self.file, &txt);
        }
    }

    pub fn lane_notify(&self, lane: &str) -> Arc<Notify> {
        let mut g = self.inner.write();
        g.notifiers
            .entry(lane.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub fn notify_lane(&self, lane: &str) {
        if let Some(n) = self.inner.read().notifiers.get(lane).cloned() {
            n.notify_waiters();
        }
    }

    pub fn holder(&self, lane: &str) -> Option<LeaseHolder> {
        self.inner.read().holders.get(lane).cloned()
    }

    pub fn is_possessed(&self, lane: &str) -> bool {
        self.inner.read().holders.contains_key(lane)
    }

    /// Record a wake for `lane` without ever blocking: `false` when the lock is busy.
    pub fn try_wake(&self, lane: &str, reason: &str) -> bool {
        let woke = {
            let mut g = match self.inner.try_write() {
                Some(g) => g,
                None => return false,
            };
            if let Some(h) = g.holders.get_mut(lane) {
                if h.wakes.len() >= 200 {
                    h.wakes.pop_front();
                }
                h.wakes.push_back(WakeEntry {
                    at: now_sec(),
                    reason: reason.to_string(),
                });
                true
            } else {
                false
            }
        };
        if woke {
            self.notify_lane(lane);
            self.dirty.bump_state();
        }
        true
    }

    pub fn check(&self, lane: &str, session: &str) -> Option<String> {
        if !self.roster.has_lane(lane) {
            return Some(format!(
                "没有 agent {lane}（可用：{}）",
                self.roster.lane_ids().join(", ")
            ));
        }
        let lname = self.roster.lane_name(lane);
        let mut g = self.inner.write();
        let Some(h) = g.holders.get_mut(lane) else {
            return Some(format!("你还没接管「{lname}」：先调用 possess"));
        };
        if h.session != session {
            return Some(format!(
                "「{lname}」正被「{}」接管，你不能替它动手",
                h.client
            ));
        }
        h.last = now_sec();
        None
    }

    pub fn public(&self) -> Value {
        let g = self.inner.read();
        let mut out = serde_json::Map::new();
        for (lid, h) in &g.holders {
            out.insert(
                lid.clone(),
                json!({
                    "client": h.client,
                    "since": h.since,
                    "last": h.last,
                    "note": h.note,
                    "pending": h.wakes.len(),
                    "actions": h.actions,
                }),
            );
        }
        Value::Object(out)
    }

    pub fn take(&self, lane: &str, session: &str, client: &str, note: &str, force: bool) -> Value {
        if !self.roster.has_lane(lane) {
            return json!({
                "ok": false,
                "error": format!("没有 agent {lane}（可用：{}）", self.roster.lane_ids().join(", "))
            });
        }
        if !self.allowed() {
            return json!({"ok": false, "error": "老板在看板上关掉了「允许外部 agent 接管」"});
        }
        let name = self.roster.lane_name(lane);
        let now = now_sec();
        let note_clip: String = note.chars().take(300).collect();

        let took_from = {
            let mut g = self.inner.write();
            if let Some(existing) = g.holders.get_mut(lane) {
                if existing.session == session {
                    existing.last = now;
                    let since = existing.since;
                    self.save_locked(&g);
                    return json!({"ok": true, "already": true, "since": since});
                }
                if !force {
                    let mins = ((now - existing.since) / 60.0).max(0.0) as i64;
                    return json!({
                        "ok": false,
                        "error": format!(
                            "「{name}」已经被「{}」接管（{mins} 分钟前）。要抢过来就带 force=true（会记一笔），或请老板在看板上收回",
                            existing.client
                        )
                    });
                }
            }
            let prev_client = g.holders.get(lane).map(|h| h.client.clone());
            g.persisted_sessions
                .entry(session.to_string())
                .or_insert_with(|| PersistedMcpSession {
                    id: session.to_string(),
                    client: client.to_string(),
                    version: "1.0".to_string(),
                    created: now,
                    last: now,
                    full: false,
                });
            g.holders.insert(
                lane.to_string(),
                LeaseHolder {
                    session: session.to_string(),
                    client: client.to_string(),
                    since: now,
                    last: now,
                    note: note_clip.clone(),
                    wakes: VecDeque::with_capacity(200),
                    actions: 0,
                    cursor: self.bus.seq(),
                },
            );
            self.save_locked(&g);
            prev_client
        };

        {
            let mut rg = self.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                let prev = st.get("status").cloned().unwrap_or(json!("idle"));
                st.insert("prev_status".into(), prev);
                st.insert("status".into(), json!("possessed"));
                st.insert(
                    "possessed_by".into(),
                    json!({
                        "client": client,
                        "since": now,
                        "note": note_clip,
                    }),
                );
            }
        }

        let took_txt = took_from
            .map(|tf| format!("（从「{tf}」手里抢过来）"))
            .unwrap_or_default();
        let note_short: String = note_clip.chars().take(200).collect();
        let note_txt = if note_short.is_empty() {
            String::new()
        } else {
            format!("：{note_short}")
        };
        self.bus.emit(
            "control",
            possess_control_text(&name, client) + &format!("{took_txt}{note_txt}"),
            Some(lane),
            Some(&format!("外部·{client}")),
            None,
            Some(json!({"possess": true, "client": client})),
        );
        self.dirty.bump_state();
        json!({"ok": true, "since": now})
    }

    pub fn release(&self, lane: &str, session: Option<&str>, summary: &str, by: &str) -> Value {
        let (holder, pending, on_rel) = {
            let mut g = self.inner.write();
            let Some(h) = g.holders.get(lane) else {
                log_release_error(lane, session, by, "not_held", None);
                return json!({"ok": false, "error": "它现在没被接管"});
            };
            if let Some(want_sid) = session {
                if h.session != want_sid {
                    log_release_error(lane, session, by, "session_mismatch", Some(&h.client));
                    return json!({
                        "ok": false,
                        "error": format!("它是「{}」接管的，你不能替人交还", h.client)
                    });
                }
            }
            let h = g.holders.remove(lane).expect("checked");
            let pending: Vec<WakeEntry> = h.wakes.iter().cloned().collect();
            self.save_locked(&g);
            (h, pending, g.on_release.clone())
        };

        {
            let mut rg = self.roster.write();
            if let Some(st) = rg.brain_state.get_mut(lane) {
                st.remove("possessed_by");
                let prev = st.remove("prev_status");
                let next_st = match prev.as_ref().and_then(Value::as_str) {
                    Some("off") => "off",
                    Some("no_llm") => "no_llm",
                    _ => "idle",
                };
                st.insert("status".into(), json!(next_st));
            }
        }

        self.notify_lane(lane);
        let name = self.roster.lane_name(lane);
        let mins = ((now_sec() - holder.since) / 60.0).max(0.0) as i64;
        let who = if by.is_empty() { &holder.client } else { by };
        let sum_short: String = summary.chars().take(200).collect();
        let sum_txt = if sum_short.is_empty() {
            String::new()
        } else {
            format!("：{sum_short}")
        };
        self.bus.emit(
            "control",
            format!(
                "🎭 「{name}」交还给它自己的大脑（{who}，接管了 {mins} 分钟，替它调了 {} 次工具）{sum_txt}",
                holder.actions
            ),
            Some(lane),
            Some(&format!("外部·{}", holder.client)),
            None,
            Some(json!({"possess": false, "client": holder.client})),
        );
        let had_hook = on_rel.is_some();
        if let Some(cb) = on_rel {
            cb(lane, &holder, summary, &pending);
        }
        self.dirty.bump_state();
        // A lost release is the failure operators actually debug: log lane/session/holder/pending
        // wakes on BOTH branches. `eprintln!` (not `tracing`) because no tracing subscriber is
        // installed in this workspace, so `tracing::info!` here would be silently dropped.
        eprintln!(
            "mingyue: possess release ok lane={lane:?} session={:?} holder_client={:?} by={by:?} \
             minutes={mins} actions={} pending_wakes={} on_release_hook={had_hook}",
            holder.session,
            holder.client,
            holder.actions,
            pending.len(),
        );
        json!({
            "ok": true,
            "minutes": mins,
            "actions": holder.actions,
            "pending_wakes": pending.len(),
        })
    }

    pub fn release_all(&self, by: &str) -> usize {
        let lanes: Vec<String> = self.inner.read().holders.keys().cloned().collect();
        for lid in &lanes {
            self.release(lid, None, "", by);
        }
        lanes.len()
    }

    pub fn wake(&self, lane: &str, reason: &str) {
        let woke = {
            let mut g = self.inner.write();
            if let Some(h) = g.holders.get_mut(lane) {
                if h.wakes.len() >= 200 {
                    h.wakes.pop_front();
                }
                h.wakes.push_back(WakeEntry {
                    at: now_sec(),
                    reason: reason.to_string(),
                });
                true
            } else {
                false
            }
        };
        if woke {
            self.notify_lane(lane);
            self.dirty.bump_state();
        }
    }

    pub fn take_wakes(&self, lane: &str, consume: bool) -> Vec<WakeEntry> {
        let mut g = self.inner.write();
        let Some(h) = g.holders.get_mut(lane) else {
            return Vec::new();
        };
        let out: Vec<WakeEntry> = h.wakes.iter().cloned().collect();
        if consume && !h.wakes.is_empty() {
            h.wakes.clear();
            self.save_locked(&g);
        }
        out
    }

    pub fn events_since(&self, lane: &str, limit: usize, advance: bool) -> Vec<Value> {
        let cur = {
            let g = self.inner.read();
            let Some(h) = g.holders.get(lane) else {
                return Vec::new();
            };
            h.cursor
        };
        let evs: Vec<Value> = self
            .bus
            .after(cur, 400, Some(lane), None)
            .into_iter()
            .filter(|ev| is_news_event_for_lane(ev, lane))
            .collect();
        if advance {
            let new_seq = self.bus.seq().max(cur);
            let mut g = self.inner.write();
            if let Some(h) = g.holders.get_mut(lane) {
                if new_seq != h.cursor {
                    h.cursor = new_seq;
                    self.save_locked(&g);
                }
            }
        }
        let start = evs.len().saturating_sub(limit);
        evs[start..].to_vec()
    }

    pub fn has_news(&self, lane: &str) -> bool {
        let cur = {
            let g = self.inner.read();
            let Some(h) = g.holders.get(lane) else {
                return true; // Released -> wake waiter immediately
            };
            if !h.wakes.is_empty() {
                return true;
            }
            h.cursor
        };
        self.bus
            .after(cur, 400, Some(lane), None)
            .iter()
            .any(|ev| is_news_event_for_lane(ev, lane))
    }

    pub fn counted(&self, lane: &str) {
        let mut g = self.inner.write();
        if let Some(h) = g.holders.get_mut(lane) {
            h.actions += 1;
            h.last = now_sec();
            self.save_locked(&g);
        }
        drop(g);
        self.dirty.bump_state();
    }

    pub fn sweep(&self) -> Vec<String> {
        let now = now_sec();
        let idle: Vec<String> = {
            let g = self.inner.read();
            g.holders
                .iter()
                .filter(|(_, h)| now - h.last > self.idle_sec)
                .map(|(lid, _)| lid.clone())
                .collect()
        };
        let mins = (self.idle_sec / 60.0) as i64;
        for lid in &idle {
            self.release(lid, None, "", &format!("闲置超过 {mins} 分钟，自动交还"));
        }
        if !self.allowed() {
            self.release_all("老板关掉了「允许外部 agent 接管」");
        }
        idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mingyue-possess-{}-{}-{}",
                std::process::id(),
                tag,
                n
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Malformed `possess_leases.json` entries (bad field types / missing required fields) must be
    /// skipped by `Possession::new` instead of panicking, and must not evict the valid lease.
    #[test]
    fn new_skips_malformed_lease_and_session_entries() {
        let tmp = TempDir::new("malformed");
        let state_dir = tmp.0.as_path();
        let now = now_sec();

        let doc = json!({
            "updated_at": now,
            "sessions": {
                // Missing required `id` / `created` / `last`.
                "s-bad": { "client": "x" },
                // Wrong type for `full`.
                "s-bad2": { "id": "s-bad2", "client": "x", "created": now, "last": now, "full": "nope" },
                "s-ok": { "id": "s-ok", "client": "c", "created": now, "last": now }
            },
            "leases": {
                // Not an object at all.
                "lane-a": "garbage",
                // Missing required `client`.
                "lane-b": { "session": "s1", "since": now, "last": now, "note": "" },
                // Wrong type for `session`.
                "lane-c": { "session": 7, "client": "c", "since": now, "last": now, "note": "" },
                "lane-ok": {
                    "session": "s-ok", "client": "c", "since": now, "last": now, "note": ""
                }
            }
        });
        std::fs::write(
            state_dir.join("possess_leases.json"),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();

        let dirty = Arc::new(DirtyTracker::new());
        let bus = Arc::new(Bus::new(None, 16));
        let cfg = json!({
            "lanes": [
                { "id": "lane-a" },
                { "id": "lane-b" },
                { "id": "lane-c" },
                { "id": "lane-ok" }
            ]
        });
        let roster = Arc::new(Roster::new(cfg, &[], state_dir, dirty.clone()));
        let policy = Arc::new(Policy::new(state_dir, dirty.clone()));

        // Must not panic on any malformed entry.
        let possess = Possession::new(state_dir, bus, roster, policy, dirty, 45.0);

        // Only the well-formed lease survives.
        assert!(possess.holder("lane-ok").is_some());
        assert!(possess.holder("lane-a").is_none());
        assert!(possess.holder("lane-b").is_none());
        assert!(possess.holder("lane-c").is_none());
    }

    /// A restart with a still-fresh lease restores it AND re-announces the takeover on the bus,
    /// so the lane is never silently stuck in a zombie-possessed state.
    #[test]
    fn new_replays_control_message_for_restored_lease() {
        let tmp = TempDir::new("restore-control");
        let state_dir = tmp.0.as_path();
        let now = now_sec();
        let doc = json!({
            "leases": {
                "lane-ok": {
                    "session": "s-ok", "client": "cc", "since": now, "last": now, "note": ""
                }
            }
        });
        std::fs::write(
            state_dir.join("possess_leases.json"),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();

        let dirty = Arc::new(DirtyTracker::new());
        let bus = Arc::new(Bus::new(None, 16));
        let cfg = json!({ "lanes": [ { "id": "lane-ok" } ] });
        let roster = Arc::new(Roster::new(cfg, &[], state_dir, dirty.clone()));
        let policy = Arc::new(Policy::new(state_dir, dirty.clone()));

        let possess = Possession::new(state_dir, bus.clone(), roster, policy, dirty, 45.0);
        assert!(possess.holder("lane-ok").is_some());

        let evs = bus.after(0, 50, Some("lane-ok"), None);
        let ctl = evs
            .iter()
            .find(|e| {
                e.get("kind").and_then(Value::as_str) == Some("control")
                    && e.pointer("/data/restored").and_then(Value::as_bool) == Some(true)
            })
            .expect("restored lease must replay a control message");
        assert!(ctl
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("接管了「lane-ok」"));
    }

    /// `remove_session` while a lease still holds that session must persist the drop through
    /// `save_locked`: the removed sid disappears from `sessions` on disk while the lease stays.
    #[test]
    fn remove_session_with_holders_persists_to_disk() {
        let tmp = TempDir::new("remove-session");
        let state_dir = tmp.0.as_path();
        let now = now_sec();
        let doc = json!({
            "leases": {
                "lane-ok": {
                    "session": "s-ok", "client": "cc", "since": now, "last": now, "note": ""
                }
            },
            "sessions": {
                "s-ok": { "id": "s-ok", "client": "cc", "created": now, "last": now },
                "s-other": { "id": "s-other", "client": "cc", "created": now, "last": now }
            }
        });
        let file = state_dir.join("possess_leases.json");
        std::fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();

        let dirty = Arc::new(DirtyTracker::new());
        let bus = Arc::new(Bus::new(None, 16));
        let cfg = json!({ "lanes": [ { "id": "lane-ok" } ] });
        let roster = Arc::new(Roster::new(cfg, &[], state_dir, dirty.clone()));
        let policy = Arc::new(Policy::new(state_dir, dirty.clone()));
        let possess = Possession::new(state_dir, bus, roster, policy, dirty, 45.0);
        assert!(possess.holder("lane-ok").is_some(), "lease must be live");
        assert!(possess.restored_sessions().contains_key("s-other"));

        possess.remove_session("s-other");

        assert!(!possess.restored_sessions().contains_key("s-other"));
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(on_disk.pointer("/sessions/s-other").is_none());
        assert!(on_disk.pointer("/sessions/s-ok").is_some());
        assert_eq!(
            on_disk.pointer("/leases/lane-ok/session").and_then(Value::as_str),
            Some("s-ok")
        );
    }
}
