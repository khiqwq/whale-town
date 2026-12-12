//! Per-agent long-term memory (`state/mingyue/memory/<lane>.json`) and tool-output slimming/folding.

use crate::util::{fmt_mmdd_hhmm, now_sec, read_json_file, DirtyTracker};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wt_wo::atomic_write_str;

pub const JOURNAL_KEEP: usize = 4;
pub const JOURNAL_MAX: usize = 8;
pub const SUMMARY_MAX: usize = 600;
pub const PINS_MAX: usize = 12;
/// Per-pin character cap when rendering (also applied to pins loaded from a hand-edited file).
pub const PIN_RENDER_MAX: usize = 200;
/// Per-journal-entry character cap when rendering (also applied to entries loaded from disk).
pub const JOURNAL_TEXT_RENDER_MAX: usize = 500;
pub const TOOL_RESULT_MAX: usize = 3600;
pub const TURN_BUDGET: usize = 60000;
pub const FOLD_MARK: &str = "[已折叠]";
/// Max nesting depth `slim_value` will descend; deeper subtrees are dropped as `Null`.
pub const SLIM_MAX_DEPTH: usize = 32;

pub struct Memory {
    dir: PathBuf,
    cache: Mutex<BTreeMap<String, Map<String, Value>>>,
    dirty: Arc<DirtyTracker>,
}

impl Memory {
    pub fn new(state_dir: &Path, dirty: Arc<DirtyTracker>) -> Self {
        let dir = state_dir.join("memory");
        // Don't swallow this: a missing/unwritable directory is otherwise only noticed per-lane
        // at save time, and the failure has to be traceable back to the bad `state_dir`.
        if let Err(err) = fs::create_dir_all(&dir) {
            eprintln!(
                "mingyue: failed to create memory dir {}: {err}",
                dir.display()
            );
        }
        Self {
            dir,
            cache: Mutex::new(BTreeMap::new()),
            dirty,
        }
    }

    fn path(&self, lane: &str) -> PathBuf {
        // Lane ids are normally simple ASCII slugs, but never let an untrusted lane
        // escape the memory directory (e.g. `../../roster` or an absolute path).
        let stem = Path::new(lane)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .unwrap_or("unknown");
        self.dir.join(format!("{stem}.json"))
    }

    fn empty_entry() -> Map<String, Value> {
        json!({
            "summary": "",
            "pins": [],
            "journal": [],
            "compressions": 0
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    fn ensure_loaded<'a>(
        &self,
        guard: &'a mut BTreeMap<String, Map<String, Value>>,
        lane: &str,
    ) -> &'a mut Map<String, Value> {
        if !guard.contains_key(lane) {
            let loaded = read_json_file(&self.path(lane))
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_else(Self::empty_entry);
            guard.insert(lane.to_string(), loaded);
        }
        guard.get_mut(lane).expect("inserted")
    }

    /// Persist `entry` to disk. On failure the cached snapshot for `lane` is evicted so the next
    /// `ensure_loaded` re-reads from disk: otherwise the in-memory cache would silently diverge
    /// from what is actually persisted (e.g. a journal entry that survives a restart in memory
    /// but not on disk). Callers holding the cache lock must drop it first.
    fn save_entry(&self, lane: &str, entry: &Map<String, Value>) {
        let res = serde_json::to_string_pretty(&Value::Object(entry.clone()))
            .map_err(|e| e.to_string())
            .and_then(|txt| atomic_write_str(&self.path(lane), &txt).map_err(|e| e.to_string()));
        if let Err(err) = res {
            eprintln!("mingyue: failed to persist memory lane {lane:?}: {err}");
            self.cache.lock().remove(lane);
        }
    }

    pub fn get(&self, lane: &str) -> Value {
        let mut g = self.cache.lock();
        Value::Object(self.ensure_loaded(&mut g, lane).clone())
    }

    pub fn pin(&self, lane: &str, text: &str) -> usize {
        let clipped: String = text.trim().chars().take(PIN_RENDER_MAX).collect();
        let mut g = self.cache.lock();
        let entry = self.ensure_loaded(&mut g, lane);
        let mut pins: Vec<String> = entry
            .get("pins")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !clipped.is_empty() && !pins.contains(&clipped) {
            pins.push(clipped);
            if pins.len() > PINS_MAX {
                let drop_n = pins.len() - PINS_MAX;
                pins.drain(0..drop_n);
            }
        }
        let cnt = pins.len();
        entry.insert(
            "pins".to_string(),
            Value::Array(pins.into_iter().map(Value::String).collect()),
        );
        let snap = entry.clone();
        drop(g);
        self.save_entry(lane, &snap);
        self.dirty.bump_state();
        cnt
    }

    pub fn unpin(&self, lane: &str, index: i64) -> bool {
        if index < 0 {
            return false;
        }
        let idx = index as usize;
        let mut g = self.cache.lock();
        let entry = self.ensure_loaded(&mut g, lane);
        let mut pins: Vec<String> = entry
            .get("pins")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if idx >= pins.len() {
            return false;
        }
        pins.remove(idx);
        entry.insert(
            "pins".to_string(),
            Value::Array(pins.into_iter().map(Value::String).collect()),
        );
        let snap = entry.clone();
        drop(g);
        self.save_entry(lane, &snap);
        self.dirty.bump_state();
        true
    }

    pub fn clear(&self, lane: &str) {
        let empty = Self::empty_entry();
        self.cache.lock().insert(lane.to_string(), empty.clone());
        self.save_entry(lane, &empty);
        self.dirty.bump_state();
    }

    /// Append a conclusion; returns `Some((old_summary, lines_to_compress))` if journal exceeded `JOURNAL_MAX`.
    pub fn push_conclusion_check_compress(
        &self,
        lane: &str,
        text: &str,
    ) -> Option<(String, Vec<String>)> {
        let trimmed: String = text
            .trim()
            .chars()
            .take(JOURNAL_TEXT_RENDER_MAX)
            .collect();
        if trimmed.is_empty() {
            return None;
        }
        let mut g = self.cache.lock();
        let entry = self.ensure_loaded(&mut g, lane);
        let mut journal: Vec<Value> = entry
            .get("journal")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        journal.push(json!({"at": now_sec(), "text": trimmed}));
        entry.insert("journal".to_string(), Value::Array(journal.clone()));
        let journal_len = journal.len();
        let needs_compress = journal_len > JOURNAL_MAX;
        // No structured logger in this crate: emit one line on stderr so journal growth and
        // compression triggers stay observable (silent truncation is otherwise invisible).
        eprintln!(
            "mingyue: memory journal lane={lane:?} len={journal_len} max={JOURNAL_MAX} \
             snapshot_triggered={needs_compress}"
        );

        if !needs_compress {
            let snap = entry.clone();
            drop(g);
            self.save_entry(lane, &snap);
            self.dirty.bump_state();
            return None;
        }

        let old_summary = entry
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let split_at = journal.len().saturating_sub(JOURNAL_KEEP);
        let lines: Vec<String> = journal[..split_at]
            .iter()
            .map(|j| {
                let at = j.get("at").and_then(Value::as_f64).unwrap_or(0.0);
                let txt = j.get("text").and_then(Value::as_str).unwrap_or("");
                format!("{} {txt}", fmt_mmdd_hhmm(at))
            })
            .collect();
        Some((old_summary, lines))
    }

    /// Finalize journal compression using either an LLM-generated summary or deterministic fallback truncation.
    /// Returns the summary that was persisted (clipped to `SUMMARY_MAX`).
    pub fn finish_compression(
        &self,
        lane: &str,
        old_summary: &str,
        lines: &[String],
        llm_summary: Option<String>,
    ) -> String {
        let merged = llm_summary
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                let joined = lines
                    .iter()
                    .map(|x| x.chars().take(80).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(" / ");
                let full = if old_summary.is_empty() {
                    joined
                } else {
                    format!("{old_summary} / {joined}")
                };
                let chars: Vec<char> = full.chars().collect();
                let start = chars.len().saturating_sub(SUMMARY_MAX);
                chars[start..].iter().collect()
            });
        let clipped_summary: String = merged.trim().chars().take(SUMMARY_MAX).collect();

        let snap = {
            let mut g = self.cache.lock();
            let entry = self.ensure_loaded(&mut g, lane);
            let journal: Vec<Value> = entry
                .get("journal")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let start = journal.len().saturating_sub(JOURNAL_KEEP);
            let kept = journal[start..].to_vec();
            let comp = entry
                .get("compressions")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                + 1;
            entry.insert("summary".to_string(), Value::String(clipped_summary.clone()));
            entry.insert("journal".to_string(), Value::Array(kept));
            entry.insert("compressions".to_string(), json!(comp));
            entry.clone()
        };
        self.save_entry(lane, &snap);
        self.dirty.bump_state();
        clipped_summary
    }

    /// Convenience synchronous conclusion append (used on `possess` release).
    /// Returns the post-compression summary when the journal was compressed, otherwise `None`.
    pub fn add_conclusion_sync(&self, lane: &str, text: &str) -> Option<String> {
        let (old_summary, lines) = self.push_conclusion_check_compress(lane, text)?;
        Some(self.finish_compression(lane, &old_summary, &lines, None))
    }

    pub fn render(&self, lane: &str) -> String {
        let doc = self.get(lane);
        let mut parts = Vec::new();
        if let Some(sum) = doc
            .get("summary")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("【长期记忆·摘要】{sum}"));
        }
        if let Some(pins) = doc
            .get("pins")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            // Cap both count and per-pin length: the file may have been hand-edited or
            // written by an older build, so never trust it to stay within PINS_MAX/200.
            let start = pins.len().saturating_sub(PINS_MAX);
            let rows: Vec<String> = pins[start..]
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let text: String = p
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(PIN_RENDER_MAX)
                        .collect();
                    format!("{i}. {text}")
                })
                .collect();
            parts.push(format!("【长期记忆·钉住的事实】\n{}", rows.join("\n")));
        }
        if let Some(journal) = doc
            .get("journal")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            let start = journal.len().saturating_sub(JOURNAL_KEEP);
            let rows: Vec<String> = journal[start..]
                .iter()
                .map(|j| {
                    let at = j.get("at").and_then(Value::as_f64).unwrap_or(0.0);
                    let txt: String = j
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(JOURNAL_TEXT_RENDER_MAX)
                        .collect();
                    format!("- {} {txt}", fmt_mmdd_hhmm(at))
                })
                .collect();
            parts.push(format!("【最近几轮的结论】\n{}", rows.join("\n")));
        }
        if parts.is_empty() {
            "【长期记忆】（还没有记忆：这是你的第一轮，或记忆刚被清空）".to_string()
        } else {
            parts.join("\n")
        }
    }
}

/// Strip nulls/empties/private `_` keys, cap long arrays and strings, round floats to 2 decimal places.
pub fn slim_value(val: &Value, depth: usize) -> Value {
    if depth > SLIM_MAX_DEPTH {
        return Value::Null;
    }
    match val {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                if k.starts_with('_') {
                    continue;
                }
                let is_empty = match v {
                    Value::Null => true,
                    Value::String(s) => s.is_empty(),
                    Value::Array(a) => a.is_empty(),
                    Value::Object(o) => o.is_empty(),
                    _ => false,
                };
                if is_empty {
                    continue;
                }
                out.insert(k.clone(), slim_value(v, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            let cap = if depth < 2 { 25 } else { 10 };
            let mut items: Vec<Value> = arr
                .iter()
                .take(cap)
                .map(|v| slim_value(v, depth + 1))
                .collect();
            if arr.len() > cap {
                items.push(Value::String(format!("…还有 {} 条", arr.len() - cap)));
            }
            Value::Array(items)
        }
        Value::String(s) => {
            if s.chars().count() > 600 {
                let head: String = s.chars().take(600).collect();
                Value::String(format!("{head}…"))
            } else {
                Value::String(s.clone())
            }
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                json!(i)
            } else if let Some(u) = n.as_u64() {
                json!(u)
            } else if let Some(f) = n.as_f64() {
                json!((f * 100.0).round() / 100.0)
            } else {
                val.clone()
            }
        }
        other => other.clone(),
    }
}

pub fn tool_text(result: &Value, limit: usize) -> String {
    let slimmed = slim_value(result, 0);
    let s = serde_json::to_string(&slimmed).unwrap_or_else(|_| "{}".to_string());
    if s.chars().count() <= limit {
        s
    } else {
        let head: String = s.chars().take(limit).collect();
        format!("{head}…(已截断，需要细节请换更具体的查询)")
    }
}

pub fn fold_old_tool_results(messages: &mut [Value], keep_last: usize, budget: usize) -> usize {
    let eff_budget = if budget == 0 { TURN_BUDGET } else { budget };
    let mut total: usize = messages
        .iter()
        .map(|m| {
            m.get("content")
                .and_then(Value::as_str)
                .map(|s| s.chars().count())
                .unwrap_or(0)
        })
        .sum();
    if total <= eff_budget {
        return 0;
    }

    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.get("role").and_then(Value::as_str) == Some("tool"))
        .map(|(i, _)| i)
        .collect();
    let end = tool_indices.len().saturating_sub(keep_last);
    let mut folded = 0usize;

    for &idx in &tool_indices[..end] {
        if total <= eff_budget {
            break;
        }
        let cur = messages[idx]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if cur.starts_with(FOLD_MARK) {
            continue;
        }
        let head: String = cur.chars().take(200).collect();
        let short =
            format!("{FOLD_MARK}（较早的工具结果，你当时已经读过并分析过；别为它重复查询）{head}…");
        let cur_len = cur.chars().count();
        let short_len = short.chars().count();
        let before = total;
        total = total.saturating_sub(cur_len.saturating_sub(short_len));
        eprintln!(
            "[memory] fold idx={idx} {cur_len}->{short_len} chars total {before}->{total} budget={eff_budget}"
        );
        if let Some(obj) = messages[idx].as_object_mut() {
            obj.insert("content".to_string(), Value::String(short));
        }
        folded += 1;
    }
    folded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_path_stays_inside_memory_dir_for_untrusted_lanes() {
        let root = std::env::temp_dir().join(format!("mingyue_memory_path_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mem = Memory::new(&root, Arc::new(DirtyTracker::new()));

        assert_eq!(mem.path("hub"), mem.dir.join("hub.json"));
        for lane in [
            "../roster",
            "../../evil",
            "/tmp/escape",
            "a/b",
            "..",
            ".",
            "",
        ] {
            let p = mem.path(lane);
            assert_eq!(
                p.parent(),
                Some(mem.dir.as_path()),
                "lane {lane:?} escaped to {p:?}"
            );
            assert!(p.starts_with(&mem.dir));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn render_caps_oversized_pins_and_journal() {
        let root = std::env::temp_dir().join(format!("mingyue_memory_render_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mem = Memory::new(&root, Arc::new(DirtyTracker::new()));

        for i in 0..(PINS_MAX + 5) {
            mem.pin("hub", &format!("{i}{}", "x".repeat(5_000)));
        }
        for i in 0..(JOURNAL_KEEP + 2) {
            mem.add_conclusion_sync("hub", &format!("{i}{}", "y".repeat(5_000)));
        }

        let out = mem.render("hub");
        let pin_rows = out
            .lines()
            .filter(|l| l.contains(". ") && !l.starts_with("- "))
            .count();
        assert_eq!(pin_rows, PINS_MAX, "pins must be capped when rendering");
        assert_eq!(out.lines().filter(|l| l.starts_with("- ")).count(), JOURNAL_KEEP);
        let budget = PIN_RENDER_MAX.max(JOURNAL_TEXT_RENDER_MAX) + 16;
        for line in out.lines().filter(|l| !l.starts_with('【')) {
            assert!(
                line.chars().count() <= budget,
                "row too long: {} chars",
                line.chars().count()
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_entry_failure_drops_cached_entry_so_disk_stays_source_of_truth() {
        let root = std::env::temp_dir().join(format!(
            "mingyue_memory_save_fail_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let mem = Memory::new(&root, Arc::new(DirtyTracker::new()));

        // Happy path: the entry is persisted and cached.
        mem.pin("hub", "kept-on-disk");
        assert!(mem.path("hub").is_file());

        // Force every subsequent write to fail: replace the lane file with a directory so the
        // final rename inside `atomic_write_str` errors out, while the persisted state we want
        // to keep is stashed in `<lane>.json.keep`.
        let keep = mem.dir.join("hub.json.keep");
        fs::rename(mem.path("hub"), &keep).unwrap();
        fs::create_dir_all(mem.path("hub")).unwrap();

        let cnt = mem.pin("hub", "lost-in-memory");
        assert_eq!(cnt, 2, "the in-memory operation still reports success");
        assert!(
            !mem.cache.lock().contains_key("hub"),
            "a failed persist must evict the cached snapshot, not keep it"
        );

        // Once writes can succeed again the cache reloads from disk instead of resurrecting
        // the unpersisted pin.
        fs::remove_dir(mem.path("hub")).unwrap();
        fs::rename(&keep, mem.path("hub")).unwrap();
        let pins = mem
            .get("hub")
            .get("pins")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let texts: Vec<&str> = pins.iter().filter_map(Value::as_str).collect();
        assert_eq!(texts, vec!["kept-on-disk"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn slim_value_stops_at_max_depth() {
        let mut v = json!({"leaf": 1});
        for _ in 0..(SLIM_MAX_DEPTH + 20) {
            v = json!({ "n": v });
        }
        let slim = slim_value(&v, 0);

        let mut cur = &slim;
        let mut levels = 0;
        while let Some(next) = cur.get("n") {
            cur = next;
            levels += 1;
            assert!(levels <= SLIM_MAX_DEPTH + 1, "slim_value recursed too deep");
        }
        assert_eq!(cur, &Value::Null, "subtree past SLIM_MAX_DEPTH must be Null");
        assert_eq!(levels, SLIM_MAX_DEPTH + 1, "nesting must be cut at the cap");
    }

    #[test]
    fn finish_compression_uses_llm_summary_and_keeps_journal_tail() {
        let root = std::env::temp_dir().join(format!("mingyue_memory_fc_llm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mem = Memory::new(&root, Arc::new(DirtyTracker::new()));

        let lines: Vec<String> = (0..JOURNAL_MAX)
            .map(|i| format!("0101 00:0{i} line-{i}"))
            .collect();
        let llm = format!("  {}  ", "L".repeat(SUMMARY_MAX + 50));
        let ret = mem.finish_compression("hub", "OLD-SUM", &lines, Some(llm));
        assert_eq!(ret.chars().count(), SUMMARY_MAX, "finish_compression must return the persisted summary");

        let doc = mem.get("hub");
        let sum = doc.get("summary").and_then(Value::as_str).unwrap_or("");
        assert_eq!(sum.chars().count(), SUMMARY_MAX, "LLM summary must be clipped");
        assert!(sum.starts_with('L'), "LLM summary must be used, not the fallback");
        assert!(!sum.contains("OLD-SUM"), "LLM path must not merge old_summary");
        assert_eq!(
            doc.get("journal").and_then(Value::as_array).map(|a| a.len()),
            Some(0),
            "all pushed lines are consumed when journal is shorter than JOURNAL_KEEP"
        );
        assert_eq!(doc.get("compressions").and_then(Value::as_i64), Some(1));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finish_compression_falls_back_to_deterministic_truncation() {
        let root = std::env::temp_dir().join(format!("mingyue_memory_fc_fb_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mem = Memory::new(&root, Arc::new(DirtyTracker::new()));

        let long_line = format!("0101 12:00 {}", "z".repeat(200));
        let lines = vec!["0101 11:59 short".to_string(), long_line.clone()];
        // `None` (LLM failed/unavailable) and a blank summary both take the fallback path.
        for llm in [None, Some("   ".to_string())] {
            mem.clear("hub");
            mem.finish_compression("hub", "OLD-SUM", &lines, llm);
            let doc = mem.get("hub");
            let sum = doc.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
            assert!(
                sum.starts_with("OLD-SUM / 0101 11:59 short / 0101 12:00 zzz"),
                "fallback must merge old_summary then per-line 80-char slices, got: {sum}"
            );
            assert!(!sum.contains(&"z".repeat(81)), "each line must be truncated to 80 chars");
            assert!(sum.chars().count() <= SUMMARY_MAX);
        }

        // A merged summary longer than SUMMARY_MAX keeps the tail.
        mem.clear("hub");
        let many: Vec<String> = (0..JOURNAL_MAX).map(|i| format!("{:0>80}", format!("e{i}"))).collect();
        let old = "o".repeat(SUMMARY_MAX);
        let ret = mem.finish_compression("hub", &old, &many, None);
        let sum = mem
            .get("hub")
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        assert_eq!(ret, sum, "finish_compression must return the persisted summary");
        assert_eq!(sum.chars().count(), SUMMARY_MAX, "fallback must clip to SUMMARY_MAX");
        assert!(!sum.starts_with('o'), "old_summary head must be dropped, got: {sum}");
        assert!(sum.ends_with(&many[7]), "tail of merged summary must be kept, got: {sum}");

        let _ = fs::remove_dir_all(&root);
    }
}
