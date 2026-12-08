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
/// Upper bound applied to the restored event ring buffer (each event can hold a ~4KB payload).
pub const MAX_KEEP_EVENTS: usize = 10_000;

/// Callback invoked synchronously when a new event is emitted (used by `Possession` for 0.1ms `wait` wakeup).
pub type BusListener = Arc<dyn Fn(&Value) + Send + Sync>;

struct BusInner {
    events: VecDeque<Value>,
    keep: usize,
    log_file: Option<PathBuf>,
    fh: Option<File>,
    emits: u64,
}

pub struct Bus {
    seq: AtomicU64,
    inner: Mutex<BusInner>,
    tx: broadcast::Sender<Value>,
    listeners: RwLock<Vec<BusListener>>,
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bus").field("seq", &self.seq()).finish()
    }
}

/// Normalize a persisted keep value into `16..=MAX_KEEP_EVENTS`.
pub fn clamp_keep(n: usize) -> usize {
    n.clamp(16, MAX_KEEP_EVENTS)
}

impl Bus {
    pub fn new(log_file: Option<PathBuf>, keep: usize) -> Self {
        let keep = clamp_keep(keep);
        let mut events = VecDeque::with_capacity(keep);
        let mut max_seq = 0u64;

        if let Some(ref path) = log_file {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            for ev in read_tail_jsonl(path, 4 * 1024 * 1024, keep) {
                if let Some(s) = ev.get("seq").and_then(Value::as_u64) {
                    max_seq = max_seq.max(s);
                }
                if events.len() >= keep {
                    events.pop_front();
                }
                events.push_back(ev);
            }
            Self::rotate_path_if_needed(path, &mut None);
        }

        let (tx, _) = broadcast::channel(2048);
        Self {
            seq: AtomicU64::new(max_seq),
            inner: Mutex::new(BusInner {
                events,
                keep,
                log_file,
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

    pub fn add_listener(&self, listener: BusListener) {
        self.listeners.write().push(listener);
    }

    fn rotate_path_if_needed(path: &Path, fh: &mut Option<File>) {
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() > MAX_LOG_BYTES {
                // `drop` (not `= None`) so the handle is closed *before* the
                // rename: on Linux a rename succeeds even while the old handle
                // is open, so the writer would keep appending to the renamed
                // `.jsonl.1` and `events.jsonl` would stop growing.
                drop(fh.take());
                let bak = path.with_extension("jsonl.1");
                let _ = fs::rename(path, bak);
            }
        }
    }

    /// Rotate when the log passed [`MAX_LOG_BYTES`], without holding the event lock.
    fn rotate_if_oversized(&self, path: &Path) {
        let oversized = fs::metadata(path).map_or(false, |m| m.len() > MAX_LOG_BYTES);
        if !oversized {
            return;
        }
        let mut g = self.inner.lock();
        Self::rotate_path_if_needed(path, &mut g.fh);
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
        let ev = {
            let mut g = self.inner.lock();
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
            if g.events.len() >= g.keep {
                g.events.pop_front();
            }
            g.events.push_back(ev.clone());

            if let Some(path) = g.log_file.clone() {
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
            ev
        };

        // Size check outside the event lock, but *before* fan-out: rotating
        // after `tx.send` would let an SSE listener read `events.jsonl` and
        // miss the event it was just notified about.
        if let Some(path) = self.inner.lock().log_file.clone() {
            self.rotate_if_oversized(&path);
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
        let g = self.inner.lock();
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
        let mut g = self.inner.lock();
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
    }

    #[test]
    fn oversized_log_rotates_and_new_events_keep_going_to_events_jsonl() {
        let dir = std::env::temp_dir().join(format!("mingyue-bus-rot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let bus = Bus::new(Some(path.clone()), 64);
        bus.emit("test", "before", None, None, None, None);
        // Simulate a log that grew past the cap while the writer held it open.
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            f.set_len(MAX_LOG_BYTES + 1).unwrap();
        }
        bus.emit("test", "after-rotate", None, None, None, None);

        assert!(path.with_extension("jsonl.1").exists(), "rotated copy missing");
        let live = fs::read_to_string(&path).expect("events.jsonl must exist again");
        assert!(
            live.contains("after-rotate"),
            "post-rotation event must land in events.jsonl, got: {live}"
        );
        assert!(
            !live.contains("\"before\""),
            "pre-rotation event must stay in .jsonl.1"
        );
        let _ = fs::remove_dir_all(&dir);
        assert!(bus.after(5, 10, None, None).is_empty());
    }

    #[test]
    fn keep_is_clamped_to_bounds() {
        assert_eq!(clamp_keep(0), 16);
        assert_eq!(clamp_keep(8), 16);
        assert_eq!(clamp_keep(800), 800);
        assert_eq!(clamp_keep(DEFAULT_KEEP_EVENTS), DEFAULT_KEEP_EVENTS);
        assert_eq!(clamp_keep(usize::MAX), MAX_KEEP_EVENTS);
    }
}
