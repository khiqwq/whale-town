//! Real-time Event Bus (`events.jsonl` with 4MB tail restore, 20MB log rotation,
//! `tokio::sync::broadcast` zero-polling SSE fan-out, and instant lane wakeup hooks).

use crate::util::{now_ms_f64, read_tail_jsonl};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

pub const MAX_LOG_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_DATA_BYTES: usize = 4096;
pub const DEFAULT_KEEP_EVENTS: usize = 1000;

/// Callback invoked synchronously when a new event is emitted (used by `Possession` for 0.1ms `wait` wakeup).
pub type BusListener = Arc<dyn Fn(&Value) + Send + Sync>;

/// In-memory ring buffer of recent events. Only held for a few pushes / clones, never
/// across disk I/O, so `after()` (SSE replay) cannot be stalled by a log write.
struct BusInner {
    events: VecDeque<Value>,
    keep: usize,
}

/// Append-only log state. Serialized separately from `BusInner` so slow `writeln!`+`flush`
/// only blocks other emitters, not readers of the event ring.
struct BusLog {
    path: Option<PathBuf>,
    fh: Option<File>,
    emits: u64,
}

pub struct Bus {
    seq: AtomicU64,
    inner: RwLock<BusInner>,
    log: Mutex<BusLog>,
    tx: broadcast::Sender<Value>,
    listeners: RwLock<Vec<BusListener>>,
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bus").field("seq", &self.seq()).finish()
    }
}

impl Bus {
    pub fn new(log_file: Option<PathBuf>, keep: usize) -> Self {
        let keep = keep.max(16);
        let mut events = VecDeque::with_capacity(keep);
        let mut max_seq = 0u64;

        if let Some(ref path) = log_file {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            // `read_tail_jsonl` already returns at most `keep` records, so no trimming is
            // needed here (the old `pop_front` branch could never run).
            for ev in read_tail_jsonl(path, 4 * 1024 * 1024, keep) {
                if let Some(s) = ev.get("seq").and_then(Value::as_u64) {
                    max_seq = max_seq.max(s);
                }
                events.push_back(ev);
            }
            Self::rotate_path_if_needed(path, &mut None);
        }

        let (tx, _) = broadcast::channel(2048);
        Self {
            seq: AtomicU64::new(max_seq),
            inner: RwLock::new(BusInner { events, keep }),
            log: Mutex::new(BusLog {
                path: log_file,
                fh: None,
                emits: 0,
            }),
            tx,
            listeners: RwLock::new(Vec::new()),
        }
    }

    #[inline]
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Register a listener. Non-blocking: if another thread currently holds the listeners
    /// lock (e.g. a listener callback is still running inside `emit`), registration is
    /// refused with `false` instead of stalling the caller.
    pub fn add_listener(&self, listener: BusListener) -> bool {
        match self.listeners.try_write() {
            Some(mut g) => {
                g.push(listener);
                true
            }
            None => false,
        }
    }

    fn rotate_path_if_needed(path: &Path, fh: &mut Option<File>) {
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() > MAX_LOG_BYTES {
                *fh = None;
                let bak = path.with_extension("jsonl.1");
                let _ = fs::rename(path, bak);
            }
        }
    }

    fn truncate_data(data: Option<Value>) -> Value {
        let Some(val) = data else {
            return Value::Null;
        };
        if val.is_null() {
            return Value::Null;
        }
        let raw = serde_json::to_string(&val).unwrap_or_default();
        if raw.len() <= MAX_DATA_BYTES {
            return val;
        }
        if let Some(obj) = val.as_object() {
            let keys: Vec<String> = obj.keys().take(10).cloned().collect();
            json!({"_truncated": true, "keys": keys})
        } else {
            let clipped: String = raw.chars().take(1000).collect();
            Value::String(clipped)
        }
    }

    /// Emit a structured event onto the bus, append to `events.jsonl`, and fan out to SSE & `Possession` waiters.
    pub fn emit(
        &self,
        kind: &str,
        text: impl Into<String>,
        lane: Option<&str>,
        actor: Option<&str>,
        slug: Option<&str>,
        data: Option<Value>,
    ) -> Value {
        let text_str = text.into();
        let trimmed_data = Self::truncate_data(data);
        let next_seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
        let ev = json!({
            "seq": next_seq,
            "ts": now_ms_f64(),
            "kind": kind,
            "lane": lane,
            "actor": actor,
            "slug": slug,
            "text": text_str,
            "data": trimmed_data,
        });

        // Phase 1: cheap in-memory push, then release the ring lock.
        {
            let mut g = self.inner.write();
            if g.events.len() >= g.keep {
                g.events.pop_front();
            }
            g.events.push_back(ev.clone());
        }

        // Phase 2: append to the log under the separate `log` lock, so `after()` readers
        // are not blocked by `writeln!` + `flush` (which can be slow on a full disk).
        {
            let mut g = self.log.lock();
            if let Some(path) = g.path.clone() {
                g.emits += 1;
                if g.emits % 200 == 0 {
                    Self::rotate_path_if_needed(&path, &mut g.fh);
                }
                if g.fh.is_none() {
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    g.fh = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .ok();
                }
                if let Some(ref mut f) = g.fh {
                    if let Ok(line) = serde_json::to_string(&ev) {
                        if writeln!(f, "{line}").and_then(|_| f.flush()).is_err() {
                            g.fh = None;
                        }
                    }
                }
            }
        }

        let _ = self.tx.send(ev.clone());
        for cb in self.listeners.read().iter() {
            cb(&ev);
        }
        ev
    }

    /// Query buffered events strictly newer than `after_seq`, optionally filtered by `lane` and/or `slug`.
    pub fn after(
        &self,
        after_seq: u64,
        limit: usize,
        lane: Option<&str>,
        slug: Option<&str>,
    ) -> Vec<Value> {
        let limit = limit.max(1);
        let g = self.inner.read();
        // Scan backwards so a small `limit` (the common SSE/replay case) only
        // clones the newest matching events instead of every event after `after_seq`.
        let mut out = Vec::with_capacity(limit.min(g.events.len()));
        for e in g.events.iter().rev() {
            let s = e.get("seq").and_then(Value::as_u64).unwrap_or(0);
            if s <= after_seq {
                continue;
            }
            if let Some(want_lane) = lane {
                if e.get("lane").and_then(Value::as_str) != Some(want_lane) {
                    continue;
                }
            }
            if let Some(want_slug) = slug {
                if e.get("slug").and_then(Value::as_str) != Some(want_slug) {
                    continue;
                }
            }
            out.push(e.clone());
            if out.len() == limit {
                break;
            }
        }
        out.reverse();
        out
    }

    /// Subscribe to real-time events via zero-polling `tokio::sync::broadcast::Receiver`.
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    pub fn close(&self) {
        let mut g = self.log.lock();
        g.fh = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seqs(events: Vec<Value>) -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| e.get("seq").and_then(Value::as_u64))
            .collect()
    }

    #[test]
    fn after_returns_newest_matching_events_in_ascending_order() {
        let bus = Bus::new(None, 8);
        for (lane, slug) in [
            ("a", "s1"),
            ("b", "s1"),
            ("a", "s2"),
            ("a", "s1"),
            ("b", "s2"),
        ] {
            bus.emit("test", "event", Some(lane), None, Some(slug), None);
        }

        assert_eq!(seqs(bus.after(0, 2, None, None)), vec![4, 5]);
        assert_eq!(seqs(bus.after(1, 10, Some("a"), None)), vec![3, 4]);
        assert_eq!(seqs(bus.after(0, 10, Some("a"), Some("s1"))), vec![1, 4]);
        // `limit = 0` is clamped to one newest event.
        assert_eq!(seqs(bus.after(0, 0, None, None)), vec![5]);
        assert!(bus.after(5, 10, None, None).is_empty());
        // `limit` larger than the number of matches: all matches, still ascending.
        assert_eq!(seqs(bus.after(0, 100, None, None)), vec![1, 2, 3, 4, 5]);
        assert_eq!(seqs(bus.after(0, usize::MAX, Some("a"), None)), vec![1, 3, 4]);
        // Unknown lane / slug: empty, no panic.
        assert!(bus.after(0, 10, Some("nope"), None).is_empty());
        assert!(bus.after(0, 10, None, Some("nope")).is_empty());
        assert!(bus.after(0, 10, Some("a"), Some("nope")).is_empty());
        assert!(bus.after(0, 10, Some("nope"), Some("s1")).is_empty());
    }

    #[test]
    fn truncate_data_covers_all_branches() {
        // `None` and explicit `null` both collapse to `Value::Null`.
        assert_eq!(Bus::truncate_data(None), Value::Null);
        assert_eq!(Bus::truncate_data(Some(Value::Null)), Value::Null);

        // Oversized object: replaced by a stub carrying `_truncated` and at most 10 keys.
        let mut obj = serde_json::Map::new();
        for i in 0..20 {
            obj.insert(format!("k{i:02}"), Value::String("x".repeat(500)));
        }
        let clipped = Bus::truncate_data(Some(Value::Object(obj)));
        assert_eq!(clipped.get("_truncated"), Some(&Value::Bool(true)));
        let keys = clipped.get("keys").and_then(Value::as_array).expect("keys");
        assert_eq!(keys.len(), 10);
        assert_eq!(keys[0], Value::String("k00".into()));

        // Oversized non-object: stringified then clipped to the first 1000 chars.
        let big = Value::Array(vec![Value::String("y".repeat(5000))]);
        let out = Bus::truncate_data(Some(big));
        let s = out.as_str().expect("clipped to string");
        assert_eq!(s.chars().count(), 1000);

        // Under the limit: returned untouched.
        let small = json!({"a": 1});
        assert_eq!(Bus::truncate_data(Some(small.clone())), small);
    }

    #[test]
    fn after_resumes_from_persisted_log_after_restart() {
        let dir = std::env::temp_dir().join(format!(
            "mingyue-bus-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("events.jsonl");

        {
            let bus = Bus::new(Some(path.clone()), 100);
            for i in 0..6 {
                bus.emit("test", format!("e{i}"), Some("a"), None, Some("s1"), None);
            }
            assert_eq!(seqs(bus.after(4, 10, None, None)), vec![5, 6]);
        } // dropped: file flushed by `emit`, nothing else held open

        // Rebuild from the on-disk log: seq resumes past the persisted maximum and
        // `after(cursor)` still yields the incremental events in ascending order.
        let bus = Bus::new(Some(path.clone()), 100);
        assert_eq!(bus.seq(), 6);
        assert_eq!(seqs(bus.after(4, 10, None, None)), vec![5, 6]);
        assert_eq!(seqs(bus.after(0, 10, None, None)), vec![1, 2, 3, 4, 5, 6]);

        for _ in 0..3 {
            bus.emit("test", "post-restart", Some("a"), None, Some("s1"), None);
        }
        let resumed = seqs(bus.after(4, 10, None, None));
        assert_eq!(resumed, vec![5, 6, 7, 8, 9]);
        assert!(resumed.windows(2).all(|w| w[1] == w[0] + 1));

        // A second restart sees all nine persisted events with strictly increasing seq.
        let bus2 = Bus::new(Some(path.clone()), 100);
        let all = seqs(bus2.after(0, 100, None, None));
        assert_eq!(all, (1..=9).collect::<Vec<u64>>());
        assert!(all.windows(2).all(|w| w[1] > w[0]));

        drop(bus2);
        drop(bus);
        let _ = fs::remove_dir_all(&dir);
    }
}
