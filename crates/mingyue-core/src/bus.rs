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
/// Tail window restored into memory on `Bus::new`. Intentionally smaller than
/// `MAX_LOG_BYTES`: the in-memory ring holds at most `keep` events (`MAX_DATA_BYTES`
/// each), so older bytes would be parsed and immediately popped. Keeps cold-start
/// I/O bounded instead of reading the whole 20MB log.
pub const TAIL_READ_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_DATA_BYTES: usize = 4096;
pub const DEFAULT_KEEP_EVENTS: usize = 1000;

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

impl Bus {
    pub fn new(log_file: Option<PathBuf>, keep: usize) -> Self {
        let keep = keep.max(16);
        // `read_tail_jsonl` already truncates to the last `keep` lines, so this
        // loop never pops. Pre-size by the tail that can actually be restored:
        // `VecDeque::with_capacity(keep)` would reserve the full ring (e.g. 10k
        // slots) even for a missing or empty log.
        let mut events = VecDeque::with_capacity(keep.min(256));
        let mut max_seq = 0u64;
        // Rotation must hand back the (now-stale) handle so the bus does not
        // keep appending to a file that was just renamed away.
        let mut fh: Option<File> = None;

        if let Some(ref path) = log_file {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            for ev in read_tail_jsonl(path, TAIL_READ_BYTES, keep) {
                if let Some(s) = ev.get("seq").and_then(Value::as_u64) {
                    max_seq = max_seq.max(s);
                }
                if events.len() >= keep {
                    events.pop_front();
                }
                events.push_back(ev);
            }
            Self::rotate_path_if_needed(path, &mut fh);
        }

        let (tx, _) = broadcast::channel(2048);
        Self {
            seq: AtomicU64::new(max_seq),
            inner: Mutex::new(BusInner {
                events,
                keep,
                log_file,
                fh,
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
                *fh = None;
                let bak = path.with_extension("jsonl.1");
                // Not silent: a failed rename leaves the oversized log in place, so surface it.
                // `eprintln!` because no tracing subscriber is installed in this workspace (see util.rs).
                if let Err(e) = fs::rename(path, &bak) {
                    eprintln!(
                        "mingyue: bus log rotation failed, renaming {path:?} -> {bak:?}: {e}; retrying next cycle"
                    );
                }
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
            ev
        };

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
        let filtered: Vec<Value> = g
            .events
            .iter()
            .filter(|e| {
                let s = e.get("seq").and_then(Value::as_u64).unwrap_or(0);
                if s <= after_seq {
                    return false;
                }
                if let Some(want_lane) = lane {
                    if e.get("lane").and_then(Value::as_str) != Some(want_lane) {
                        return false;
                    }
                }
                if let Some(want_slug) = slug {
                    if e.get("slug").and_then(Value::as_str) != Some(want_slug) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        let start = filtered.len().saturating_sub(limit);
        filtered[start..].to_vec()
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
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mingyue-bus-{}-{}-{}",
                std::process::id(),
                tag,
                n
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Startup rotation must not leave the bus writing to the renamed log: after
    /// `Bus::new` rotates `events.jsonl` aside, emits go to a fresh `events.jsonl`
    /// and never to `events.jsonl.1`.
    #[test]
    fn startup_rotation_writes_to_fresh_log() {
        let tmp = TempDir::new("rotate");
        let path = tmp.0.join("events.jsonl");

        // Oversized log: a valid line, then real (not sparse/NUL) filler that
        // pushes the file past MAX_LOG_BYTES.
        let mut f = File::create(&path).unwrap();
        writeln!(f, r#"{{"seq":7,"kind":"old","text":"x"}}"#).unwrap();
        let header = f.metadata().unwrap().len();
        // One filler line long enough to cross MAX_LOG_BYTES keeps the whole file
        // under TAIL_READ_BYTES, so the seq line (near offset 0) is inside the
        // tail window that `Bus::new` restores.
        let pad = " ".repeat((MAX_LOG_BYTES - header) as usize + 1);
        f.write_all(pad.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
        drop(f);
        // Rotation needs > MAX_LOG_BYTES, while the seq line must stay inside the
        // tail window (the whole fixture is TAIL_READ_BYTES at most, so keeping the
        // filler right after the header is enough).
        assert!(
            fs::metadata(&path).unwrap().len() > MAX_LOG_BYTES,
            "fixture must exceed MAX_LOG_BYTES to trigger rotation"
        );
        assert!(
            header < TAIL_READ_BYTES,
            "seq line must sit inside the tail window"
        );

        let bus = Bus::new(Some(path.clone()), 64);
        assert!(
            path.with_extension("jsonl.1").exists(),
            "old log should be rotated aside"
        );
        bus.emit("wo.done", "fresh", Some("hub"), None, None, None);

        let fresh = fs::read_to_string(&path).unwrap();
        assert!(
            fresh.contains("fresh"),
            "new emit must land in events.jsonl, got {fresh:?}"
        );
        let rotated = fs::read_to_string(path.with_extension("jsonl.1")).unwrap();
        assert!(
            !rotated.contains("fresh"),
            "new emit must not land in rotated log"
        );
        // The restored tail is the single new event: the old line is outside the
        // 4MB window, so it is neither resurrected nor duplicated.
        let evs = bus.after(0, 10, None, None);
        assert_eq!(
            evs.len(),
            1,
            "restored tail must not be duplicated: {evs:?}"
        );
        assert_eq!(evs[0]["text"], "fresh");
    }

    #[test]
    fn restores_tail_and_caps_capacity() {
        let tmp = TempDir::new("tail");
        let path = tmp.0.join("events.jsonl");
        let mut f = File::create(&path).unwrap();
        for i in 1..=20 {
            writeln!(f, r#"{{"seq":{i},"kind":"k","text":"t{i}"}}"#).unwrap();
        }
        drop(f);

        // `Bus::new` clamps `keep` to >= 16, so 20 lines restore the last 16.
        let bus = Bus::new(Some(path), 5);
        let evs = bus.after(0, 400, None, None);
        assert_eq!(evs.len(), 16);
        assert_eq!(evs.first().unwrap()["seq"], 5);
        assert_eq!(evs.last().unwrap()["seq"], 20);
        assert_eq!(bus.seq(), 20);
    }
}
