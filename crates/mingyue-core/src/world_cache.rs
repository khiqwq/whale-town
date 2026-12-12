//! Shared in-memory world observation cache (`blocks_cache.json`, live market snapshots,
//! merchant item registry, forum posts, official notices, and upstream outage telemetry).

use crate::util::{now_sec, read_json_file, DirtyTracker};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;
use wt_wo::atomic_write_str;

pub struct WorldCache {
    blocks_file: PathBuf,
    seen_notices_file: PathBuf,
    last_blocks_save: Mutex<f64>,
    pub blocks: RwLock<BTreeMap<String, Value>>,
    pub market: RwLock<BTreeMap<String, Value>>,
    pub active_sellers_by_block: RwLock<HashMap<String, HashSet<String>>>,
    pub merchant_items: RwLock<HashMap<String, String>>,
    pub notices: RwLock<Vec<Value>>,
    pub seen_notices: RwLock<HashSet<String>>,
    pub forum_posts: RwLock<Vec<Value>>,
    pub forum_state: RwLock<String>,
    pub seen_posts: RwLock<Option<HashSet<String>>>,
    pub sweeps: AtomicU64,
    pub upstream_fail_streak: AtomicUsize,
    pub upstream_cool_until_ms: AtomicU64,
    pub upstream_last_err: RwLock<String>,
    pub want_detail: Mutex<HashSet<String>>,
    pub next_sweep: Mutex<HashMap<String, f64>>,
    pub sweep_notify: Notify,
    dirty: Arc<DirtyTracker>,
}

impl WorldCache {
    pub fn new(state_dir: &Path, dirty: Arc<DirtyTracker>) -> Self {
        let blocks_file = state_dir.join("blocks_cache.json");
        let blocks: BTreeMap<String, Value> = read_json_file(&blocks_file)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        // Preload seen official-notice IDs so a restart does not re-push old notices.
        let seen_notices_file = state_dir.join("seen_notices.json");
        let seen_notices: HashSet<String> = read_json_file(&seen_notices_file)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        Self {
            blocks_file,
            seen_notices_file,
            last_blocks_save: Mutex::new(0.0),
            blocks: RwLock::new(blocks),
            market: RwLock::new(BTreeMap::new()),
            active_sellers_by_block: RwLock::new(HashMap::new()),
            merchant_items: RwLock::new(HashMap::new()),
            notices: RwLock::new(Vec::new()),
            seen_notices: RwLock::new(seen_notices),
            forum_posts: RwLock::new(Vec::new()),
            forum_state: RwLock::new("未开始".to_string()),
            seen_posts: RwLock::new(None),
            sweeps: AtomicU64::new(0),
            upstream_fail_streak: AtomicUsize::new(0),
            upstream_cool_until_ms: AtomicU64::new(0),
            upstream_last_err: RwLock::new(String::new()),
            want_detail: Mutex::new(HashSet::new()),
            next_sweep: Mutex::new(HashMap::new()),
            sweep_notify: Notify::new(),
            dirty,
        }
    }

    /// Persist the seen official-notice ID set (bounded, newest-kept).
    pub fn save_seen_notices(&self) {
        const CAP: usize = 2000;
        let mut ids: Vec<String> = self.seen_notices.read().iter().cloned().collect();
        if ids.len() > CAP {
            ids.sort();
            ids.drain(..ids.len() - CAP);
        }
        if let Ok(txt) = serde_json::to_string(&ids) {
            let _ = atomic_write_str(&self.seen_notices_file, &txt);
        }
    }

    pub fn save_blocks(&self, force: bool) {
        let now = now_sec();
        {
            let mut last = self.last_blocks_save.lock();
            if !force && now - *last < 30.0 {
                return;
            }
            *last = now;
        }
        let snapshot = self.blocks.read().clone();
        if let Ok(txt) = serde_json::to_string(&snapshot) {
            let _ = atomic_write_str(&self.blocks_file, &txt);
        }
    }

    pub fn sweep_soon(&self, slug: &str, detail: bool) {
        if detail {
            self.want_detail.lock().insert(slug.to_string());
        }
        self.next_sweep.lock().insert(slug.to_string(), 0.0);
        self.sweep_notify.notify_waiters();
    }

    pub fn upstream_cool_until(&self) -> f64 {
        (self.upstream_cool_until_ms.load(Ordering::Acquire) as f64) / 1000.0
    }

    pub fn record_upstream_ok(&self) {
        self.upstream_fail_streak.store(0, Ordering::Release);
        self.upstream_cool_until_ms.store(0, Ordering::Release);
    }

    pub fn record_upstream_fail(&self, err_msg: &str) {
        let streak = self.upstream_fail_streak.fetch_add(1, Ordering::AcqRel) + 1;
        let clipped: String = err_msg.chars().take(80).collect();
        *self.upstream_last_err.write() = clipped;
        if streak >= 4 {
            let until_ms = ((now_sec() + 18.0) * 1000.0) as u64;
            self.upstream_cool_until_ms
                .store(until_ms, Ordering::Release);
        }
    }

    /// Look up known adjacent road toll between `a_blk` and `b_blk`.
    pub fn known_road_toll(&self, a_blk: &str, b_blk: &str) -> Option<i64> {
        let blocks = self.blocks.read();
        for (src_b, dst_b) in [(a_blk, b_blk), (b_blk, a_blk)] {
            let Some(info) = blocks.get(src_b).and_then(Value::as_object) else {
                continue;
            };
            let Some(adj) = info.get("adjacent_roads").and_then(Value::as_array) else {
                continue;
            };
            for ar in adj {
                let Some(ao) = ar.as_object() else { continue };
                let Some(toll) = ao.get("toll").and_then(Value::as_i64) else {
                    continue;
                };
                let tb = Self::ar_target(src_b, ao);
                if tb == dst_b {
                    return Some(toll);
                }
            }
        }
        None
    }

    pub fn ar_target(blk: &str, ao: &serde_json::Map<String, Value>) -> String {
        if let Some(s) = ao
            .get("to")
            .or_else(|| ao.get("target_block"))
            .or_else(|| ao.get("to_block"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
        if let Some(rid) = ao.get("road_id").and_then(Value::as_str) {
            if let Some((ea, eb)) = rid.split_once("__") {
                if ea == blk {
                    return eb.to_string();
                }
                if eb == blk {
                    return ea.to_string();
                }
            }
        }
        String::new()
    }

    /// Synchronize live road tolls from executed `move` and `repair` receipt steps.
    pub fn ingest_receipt_steps(
        &self,
        slug: &str,
        cur_block_init: &str,
        steps: &[wt_wo::StepExecRecord],
    ) {
        // Nothing to ingest: skip the blocks write lock and downstream market dirty-marking entirely.
        if steps.is_empty() {
            return;
        }
        let mut dirty = false;
        let mut cur_blk = cur_block_init.to_string();
        let now = now_sec();

        {
            let mut blocks = self.blocks.write();
            for s in steps {
                if !s.ok {
                    // If `repair` hit `ROAD_ALREADY_PERFECT`, immediately zero out cached toll on that edge
                    if s.verb == "repair" && s.error_code.as_deref() == Some("ROAD_ALREADY_PERFECT")
                    {
                        let tgt = s
                            .body
                            .get("target_block")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !tgt.is_empty() && !cur_blk.is_empty() {
                            for (a_blk, b_blk) in [(cur_blk.as_str(), tgt), (tgt, cur_blk.as_str())]
                            {
                                if let Some(b_entry) =
                                    blocks.get_mut(a_blk).and_then(Value::as_object_mut)
                                {
                                    if let Some(adj_arr) = b_entry
                                        .get_mut("adjacent_roads")
                                        .and_then(Value::as_array_mut)
                                    {
                                        for ar in adj_arr {
                                            if let Some(ao) = ar.as_object_mut() {
                                                if Self::ar_target(a_blk, ao) == b_blk {
                                                    ao.insert("toll".into(), json!(0));
                                                    dirty = true;
                                                }
                                            }
                                        }
                                    }
                                    if dirty {
                                        b_entry.insert("updated_at".into(), json!(now));
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                let Some(rp) = s.response.as_ref().and_then(Value::as_object) else {
                    continue;
                };
                if s.verb == "repair" {
                    let new_toll = rp.get("new_toll").and_then(Value::as_i64);
                    let tgt = s
                        .body
                        .get("target_block")
                        .or_else(|| rp.get("target_block"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(nt) = new_toll {
                        if !tgt.is_empty() {
                            let r_blk = rp
                                .get("from_block")
                                .or_else(|| rp.get("block_id"))
                                .and_then(Value::as_str)
                                .unwrap_or(&cur_blk)
                                .to_string();
                            for (a_blk, b_blk) in
                                [(&r_blk, tgt), (&tgt.to_string(), r_blk.as_str())]
                            {
                                if a_blk.is_empty() || b_blk.is_empty() {
                                    continue;
                                }
                                if let Some(b_entry) =
                                    blocks.get_mut(a_blk).and_then(Value::as_object_mut)
                                {
                                    if let Some(adj_arr) = b_entry
                                        .get_mut("adjacent_roads")
                                        .and_then(Value::as_array_mut)
                                    {
                                        for ar in adj_arr {
                                            if let Some(ao) = ar.as_object_mut() {
                                                if Self::ar_target(a_blk, ao) == b_blk {
                                                    ao.insert("toll".into(), json!(nt));
                                                    dirty = true;
                                                }
                                            }
                                        }
                                    }
                                    if dirty {
                                        b_entry.insert("updated_at".into(), json!(now));
                                    }
                                }
                            }
                        }
                    }
                } else if s.verb == "move" {
                    let blk = rp
                        .get("current_block")
                        .or_else(|| rp.get("to_block"))
                        .or_else(|| rp.get("block_id"))
                        .or_else(|| s.body.get("target_block"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !blk.is_empty() {
                        cur_blk = blk.to_string();
                    }
                    let adj = rp
                        .get("adjacent_blocks")
                        .or_else(|| rp.get("adjacent_roads"))
                        .and_then(Value::as_array);
                    let (false, Some(adj_list)) = (blk.is_empty(), adj) else {
                        continue;
                    };
                    let entry = blocks.entry(blk.to_string()).or_insert_with(|| {
                        json!({
                            "block_id": blk,
                            "via": slug,
                            "updated_at": now,
                        })
                    });
                    if let Some(eo) = entry.as_object_mut() {
                        let mut old_map: HashMap<String, serde_json::Map<String, Value>> = eo
                            .get("adjacent_roads")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|x| {
                                        let xo = x.as_object()?;
                                        let tb = Self::ar_target(blk, xo);
                                        (!tb.is_empty()).then_some((tb, xo.clone()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let mut merged = Vec::new();
                        for a in adj_list {
                            let Some(ao) = a.as_object() else { continue };
                            let tb = Self::ar_target(blk, ao);
                            if tb.is_empty() {
                                continue;
                            }
                            let mut prev = old_map.remove(&tb).unwrap_or_default();
                            for (k, v) in ao {
                                prev.insert(k.clone(), v.clone());
                            }
                            prev.insert("to".into(), json!(tb));
                            merged.push(Value::Object(prev));
                        }
                        if !merged.is_empty() {
                            eo.insert("adjacent_roads".into(), Value::Array(merged));
                            eo.insert("updated_at".into(), json!(now));
                            dirty = true;
                        }
                    }
                }
            }
        }

        if dirty {
            self.save_blocks(false);
            self.dirty.bump_blocks();
        }

        // Track active team seller in `cur_blk` on `list`, and expire `market[cur_blk].updated_at`
        // whenever `list` / `fill` / `cancel_listing` succeeds so the very next `get_market` fetches live listings!
        if !cur_blk.is_empty() {
            if steps.iter().any(|s| s.ok && s.verb == "list") {
                self.active_sellers_by_block
                    .write()
                    .entry(cur_blk.clone())
                    .or_default()
                    .insert(slug.to_string());
            }
            if steps
                .iter()
                .any(|s| s.ok && matches!(s.verb.as_str(), "list" | "fill" | "cancel_listing"))
            {
                if let Some(m_entry) = self
                    .market
                    .write()
                    .get_mut(&cur_blk)
                    .and_then(Value::as_object_mut)
                {
                    m_entry.insert("updated_at".into(), json!(0.0));
                    m_entry.insert("as_of".into(), json!(0.0));
                }
            }
        }
    }
}
