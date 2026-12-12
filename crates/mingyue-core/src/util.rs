//! Low-level zero-idle-CPU primitives (`DirtyTracker`), `blake2b` weak ETag,
//! Windows `CREATE_NO_WINDOW` subprocess guards, tail JSONL reader, and time helpers.

use blake2::digest::consts::U8;
use blake2::{Blake2b, Digest};
use chrono::{Local, TimeZone};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

type Blake2b64 = Blake2b<U8>;

/// Windows `CREATE_NO_WINDOW` process creation flag (`0x08000000`) to prevent console flashes / DWM surface churn.
pub const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

/// Apply `CREATE_NO_WINDOW` (`0x08000000`) on Windows to a `std::process::Command`.
#[inline]
pub fn configure_no_window_std(cmd: &mut std::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cmd;
    }
}

/// Apply `CREATE_NO_WINDOW` (`0x08000000`) on Windows to a `tokio::process::Command`.
#[inline]
pub fn configure_no_window_tokio(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cmd;
    }
}

/// Ensure `SYSTEMROOT` and `USERPROFILE` exist on Windows when launched from stripped MCP environments.
pub fn ensure_windows_env() {
    #[cfg(target_os = "windows")]
    {
        // Run the `set_var` repair exactly once per process: concurrent `home_dir()` calls
        // from multiple threads must not race on `std::env`.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            if std::env::var_os("SYSTEMROOT").is_none() {
                let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
                std::env::set_var("SYSTEMROOT", windir);
            }
            if std::env::var_os("USERPROFILE").is_none() {
                if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
                    std::env::set_var("USERPROFILE", format!("{drive}{path}"));
                }
            }
        });
    }
}

/// Cross-platform home directory lookup (`USERPROFILE` on Windows, `HOME` on Unix, or `MINGYUE_DATA_DIR` on Android).
pub fn home_dir() -> PathBuf {
    ensure_windows_env();
    if let Some(h) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(h);
    }
    if let Some(u) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(u);
    }
    if let Some(d) = std::env::var_os("MINGYUE_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from(".")
}

/// Resolve the effective writable data directory:
/// 1. Explicit `override_dir` or `MINGYUE_DATA_DIR` env var if provided;
/// 2. `candidate` (Loose Directory Mode — primary recommended workflow!) if writable;
/// 3. Fallback to `%LOCALAPPDATA%\MingyueHub` / `~/.local/share/mingyue` when launched from a read-only install directory.
pub fn resolve_writable_data_dir(candidate: PathBuf, override_dir: Option<PathBuf>) -> PathBuf {
    if let Some(ov) = override_dir {
        let _ = std::fs::create_dir_all(&ov);
        return ov;
    }
    if let Some(env_dir) = std::env::var_os("MINGYUE_DATA_DIR").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(env_dir);
        let _ = std::fs::create_dir_all(&p);
        return p;
    }

    let probe_dir = candidate.join("state");
    if std::fs::create_dir_all(&probe_dir).is_ok() {
        let probe_file = probe_dir.join(".write_probe");
        if std::fs::write(&probe_file, b"ok").is_ok() {
            let _ = std::fs::remove_file(&probe_file);
            return candidate;
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(local).join("MingyueHub");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }

    let fallback = home_dir().join(".local").join("share").join("mingyue");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// Snapshot of the 4 dashboard resource monotonic versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyVersions {
    pub state: u64,
    pub comms: u64,
    pub assets: u64,
    pub blocks: u64,
}

impl DirtyVersions {
    /// Return sorted list of resource names (`"assets"`, `"blocks"`, `"comms"`, `"state"`) that changed since `prev`.
    pub fn diff_names(&self, prev: &Self) -> Vec<&'static str> {
        let mut out = Vec::with_capacity(4);
        if self.assets != prev.assets {
            out.push("assets");
        }
        if self.blocks != prev.blocks {
            out.push("blocks");
        }
        if self.comms != prev.comms {
            out.push("comms");
        }
        if self.state != prev.state {
            out.push("state");
        }
        out
    }
}

/// Event-driven, zero-idle-CPU dirty version tracker replacing legacy JSON-polling `ChangeNotifier`.
#[derive(Debug)]
pub struct DirtyTracker {
    state_ver: AtomicU64,
    comms_ver: AtomicU64,
    assets_ver: AtomicU64,
    blocks_ver: AtomicU64,
    notify: Notify,
}

impl Default for DirtyTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DirtyTracker {
    pub fn new() -> Self {
        Self {
            state_ver: AtomicU64::new(1),
            comms_ver: AtomicU64::new(1),
            assets_ver: AtomicU64::new(1),
            blocks_ver: AtomicU64::new(1),
            notify: Notify::new(),
        }
    }

    #[inline]
    pub fn versions(&self) -> DirtyVersions {
        DirtyVersions {
            state: self.state_ver.load(Ordering::Acquire),
            comms: self.comms_ver.load(Ordering::Acquire),
            assets: self.assets_ver.load(Ordering::Acquire),
            blocks: self.blocks_ver.load(Ordering::Acquire),
        }
    }

    #[inline]
    pub fn bump_state(&self) {
        self.state_ver.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    #[inline]
    pub fn bump_comms(&self) {
        self.comms_ver.fetch_add(1, Ordering::AcqRel);
        self.state_ver.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    #[inline]
    pub fn bump_assets(&self) {
        self.assets_ver.fetch_add(1, Ordering::AcqRel);
        self.state_ver.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    #[inline]
    pub fn bump_blocks(&self) {
        self.blocks_ver.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    #[inline]
    pub fn bump_all(&self) {
        self.state_ver.fetch_add(1, Ordering::AcqRel);
        self.comms_ver.fetch_add(1, Ordering::AcqRel);
        self.assets_ver.fetch_add(1, Ordering::AcqRel);
        self.blocks_ver.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    #[inline]
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Compute 8-byte `blake2b` weak ETag (`W/"<16-hex>"`), optionally scoped by `scope` (e.g. viewer JSON or cursor).
pub fn weak_etag(body: &[u8], scope: &[u8]) -> String {
    let mut hasher = Blake2b64::new();
    hasher.update(body);
    if !scope.is_empty() {
        hasher.update([0u8]);
        hasher.update(scope);
    }
    let digest = hasher.finalize();
    format!("W/\"{}\"", hex::encode(digest))
}

/// Compact UTF-8 JSON bytes without extra whitespace.
pub fn json_compact_bytes<T: serde::Serialize + ?Sized>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec())
}

/// Read UTF-8 JSON file tolerating UTF-8 BOM (`\u{feff}`).
pub fn read_json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(clean).ok()
}

/// Tail-read at most `tail_bytes` from a `.jsonl` file and parse up to the last `max_lines` valid JSON values.
///
/// Convenience wrapper over [`read_tail_jsonl_result`] for startup paths that treat a read
/// failure as "no data"; the failure is logged so it is not silently swallowed.
pub fn read_tail_jsonl(path: &Path, tail_bytes: u64, max_lines: usize) -> Vec<Value> {
    match read_tail_jsonl_result(path, tail_bytes, max_lines) {
        Ok(vals) => vals,
        Err(err) => {
            eprintln!("[util] read_tail_jsonl failed path={} err={err}", path.display());
            Vec::new()
        }
    }
}

/// Tail-read at most `tail_bytes` from a `.jsonl` file, propagating I/O errors so callers can
/// distinguish "no data" (`Ok(empty)`) from "read failed" (`Err`).
pub fn read_tail_jsonl_result(
    path: &Path,
    tail_bytes: u64,
    max_lines: usize,
) -> std::io::Result<Vec<Value>> {
    if tail_bytes == 0 || max_lines == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut discard_partial = false;
    if size > tail_bytes {
        let start = size - tail_bytes;
        if start > 0 {
            // Peek the byte just before the window. If it is a newline, `start` is an
            // exact record boundary and the first line must NOT be discarded.
            file.seek(SeekFrom::Start(start - 1))?;
            let mut prev = [0u8; 1];
            file.read_exact(&mut prev)?;
            discard_partial = prev[0] != b'\n';
        }
        file.seek(SeekFrom::Start(start))?;
    }
    let mut reader = BufReader::new(file);
    if discard_partial {
        // Discard only the truncated first line. Hitting EOF here is benign (the window
        // held no complete record), so only real I/O errors propagate.
        let mut discard = Vec::new();
        reader.read_until(b'\n', &mut discard)?;
    }
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    // Walk backwards and parse only the newest `max_lines` non-empty lines. This avoids
    // allocating a `Vec<&str>` for the whole 4 MB tail during bus startup.
    let mut out = Vec::with_capacity(max_lines.min(256));
    let mut considered = 0usize;
    for line in text.lines().rev() {
        if line.trim().is_empty() {
            continue;
        }
        if considered >= max_lines {
            break;
        }
        considered += 1;
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            out.push(value);
        }
    }
    out.reverse();
    Ok(out)
}

/// Current epoch time in fractional seconds.
#[inline]
pub fn now_sec() -> f64 {
    wt_wo::now_epoch_f64()
}

/// Current epoch time rounded to 3 decimal places (millisecond precision, matching Python `round(time.time(), 3)`).
#[inline]
pub fn now_ms_f64() -> f64 {
    (now_sec() * 1000.0).round() / 1000.0
}

/// 非法/缺失时间戳（调用方常用 `unwrap_or(0.0)` 兜底）不再静默显示为「现在」，
/// 统一落到 UTC 纪元 0（显示为 1970 或本机对应时刻），让坏数据一眼可见。
fn local_dt(epoch_sec: f64) -> chrono::DateTime<Local> {
    fn at(epoch_sec: f64) -> Option<chrono::DateTime<Local>> {
        if !epoch_sec.is_finite() {
            return None;
        }
        let floor = epoch_sec.floor();
        let secs = floor as i64;
        let nsecs = ((epoch_sec - floor) * 1_000_000_000.0) as u32;
        Local.timestamp_opt(secs, nsecs.min(999_999_999)).single()
    }
    at(epoch_sec).or_else(|| at(0.0)).unwrap_or_else(Local::now)
}

pub fn fmt_hhmm(epoch_sec: f64) -> String {
    local_dt(epoch_sec).format("%H:%M").to_string()
}

pub fn fmt_hhmmss(epoch_sec: f64) -> String {
    local_dt(epoch_sec).format("%H:%M:%S").to_string()
}

pub fn fmt_mmdd_hhmm(epoch_sec: f64) -> String {
    local_dt(epoch_sec).format("%m-%d %H:%M").to_string()
}

pub fn fmt_ymd(epoch_sec: f64) -> String {
    local_dt(epoch_sec).format("%Y-%m-%d").to_string()
}

pub fn fmt_ymd_now() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

pub fn fmt_ymdhms_now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn fmt_ymdhm_now() -> String {
    Local::now().format("%Y-%m-%d %H:%M").to_string()
}

/// Locate an executable on `PATH` (cross-platform replacement for `shutil.which`).
pub fn which_bin(name: &str) -> Option<PathBuf> {
    let path_os = std::env::var_os("PATH")?;
    #[cfg(target_os = "windows")]
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .collect();
    #[cfg(not(target_os = "windows"))]
    let exts: Vec<String> = vec![String::new()];

    for dir in std::env::split_paths(&path_os) {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        #[cfg(target_os = "windows")]
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &exts;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_jsonl(tag: &str, contents: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mingyue_util_{tag}_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("events.jsonl");
        std::fs::write(&path, contents).expect("write jsonl");
        path
    }

    #[test]
    fn read_tail_jsonl_returns_newest_values_in_order() {
        let path = temp_jsonl(
            "tail",
            "{\"seq\":1}\n{\"seq\":2}\nnot-json\n{\"seq\":3}\n{\"seq\":4}\n",
        );

        let vals = read_tail_jsonl(&path, 4096, 2);
        // Only the newest two non-empty lines are considered; the malformed line is
        // skipped exactly like the previous implementation.
        assert_eq!(vals.len(), 2);
        assert_eq!(vals[0].get("seq").and_then(Value::as_u64), Some(3));
        assert_eq!(vals[1].get("seq").and_then(Value::as_u64), Some(4));

        // A malformed line inside the window is skipped without pulling in older records.
        let vals = read_tail_jsonl(&path, 4096, 3);
        assert_eq!(vals.len(), 2);
        assert_eq!(vals[0].get("seq").and_then(Value::as_u64), Some(3));

        let vals = read_tail_jsonl(&path, 4096, 10);
        let seqs: Vec<u64> = vals
            .iter()
            .filter_map(|v| v.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);

        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn read_tail_jsonl_discards_partial_first_line_and_clamps_zero() {
        let path = temp_jsonl("window", "{\"seq\":1}\n{\"seq\":2}\n{\"seq\":3}\n");

        // Each record is 10 bytes; seeking 25 bytes from EOF lands mid-record #1,
        // so the partial first line is discarded and only #2/#3 remain.
        let vals = read_tail_jsonl(&path, 25, 10);
        let seqs: Vec<u64> = vals
            .iter()
            .filter_map(|v| v.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(seqs, vec![2, 3]);

        assert!(read_tail_jsonl(&path, 4096, 0).is_empty());

        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn read_tail_jsonl_result_distinguishes_missing_from_empty() {
        let dir = temp_jsonl("result-err", "").parent().expect("parent").to_path_buf();
        let missing = dir.join("missing.jsonl");
        assert!(read_tail_jsonl_result(&missing, 4096, 10).is_err());
        // The logging wrapper still degrades to "no data" for existing callers.
        assert!(read_tail_jsonl(&missing, 4096, 10).is_empty());

        let empty = dir.join("empty.jsonl");
        std::fs::write(&empty, "").expect("write empty");
        assert_eq!(read_tail_jsonl_result(&empty, 4096, 10).expect("empty file is Ok").len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_jsonl_keeps_valid_record_when_window_starts_on_a_boundary() {
        let path = temp_jsonl("boundary", "{\"seq\":1}\n{\"seq\":2}\n{\"seq\":3}\n");
        let seqs = |vals: Vec<Value>| -> Vec<u64> {
            vals.iter()
                .filter_map(|v| v.get("seq").and_then(Value::as_u64))
                .collect()
        };

        // Exactly 20 bytes starts at record #2's first byte; #2 must be kept.
        assert_eq!(seqs(read_tail_jsonl(&path, 20, 10)), vec![2, 3]);
        // Exactly 10 bytes starts at record #3; only #3 is in the window.
        assert_eq!(seqs(read_tail_jsonl(&path, 10, 10)), vec![3]);
        // A 9-byte window starts mid-record, so it yields no complete record.
        assert!(read_tail_jsonl(&path, 9, 10).is_empty());
        // Zero-byte windows are empty rather than silently skipping the first record.
        assert!(read_tail_jsonl(&path, 0, 10).is_empty());

        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    // `home_dir()` reads process-wide env vars, so the env-mutating tests below
    // must not run concurrently with each other.
    static HOME_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Run `f` with HOME/USERPROFILE/MINGYUE_DATA_DIR set to `vars` (None = unset),
    /// restoring the original values afterwards even if the body panics.
    fn with_home_env<R>(
        vars: [(&str, Option<&str>); 3],
        f: impl FnOnce() -> R + std::panic::UnwindSafe,
    ) -> R {
        let _guard = HOME_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let keys = vars.map(|(k, _)| k);
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = keys
            .iter()
            .map(|k| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        match result {
            Ok(r) => r,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    #[test]
    fn home_dir_prefers_home_over_other_vars() {
        let got = with_home_env(
            [
                ("HOME", Some("/tmp/mingyue_home")),
                ("USERPROFILE", Some("/tmp/mingyue_profile")),
                ("MINGYUE_DATA_DIR", Some("/tmp/mingyue_data")),
            ],
            home_dir,
        );
        assert_eq!(got, PathBuf::from("/tmp/mingyue_home"));
    }

    #[test]
    fn home_dir_falls_back_to_userprofile_then_data_dir() {
        let got = with_home_env(
            [
                ("HOME", None),
                ("USERPROFILE", Some("/tmp/mingyue_profile")),
                ("MINGYUE_DATA_DIR", Some("/tmp/mingyue_data")),
            ],
            home_dir,
        );
        assert_eq!(got, PathBuf::from("/tmp/mingyue_profile"));

        let got = with_home_env(
            [
                ("HOME", None),
                ("USERPROFILE", None),
                ("MINGYUE_DATA_DIR", Some("/tmp/mingyue_data")),
            ],
            home_dir,
        );
        assert_eq!(got, PathBuf::from("/tmp/mingyue_data"));
    }

    #[test]
    fn home_dir_ignores_empty_values_and_defaults_to_dot() {
        // Empty strings are filtered out, so the next candidate wins.
        let got = with_home_env(
            [
                ("HOME", Some("")),
                ("USERPROFILE", Some("/tmp/mingyue_profile")),
                ("MINGYUE_DATA_DIR", Some("/tmp/mingyue_data")),
            ],
            home_dir,
        );
        assert_eq!(got, PathBuf::from("/tmp/mingyue_profile"));

        // All three unset: fall back to the current directory.
        let got = with_home_env(
            [("HOME", None), ("USERPROFILE", None), ("MINGYUE_DATA_DIR", None)],
            home_dir,
        );
        assert_eq!(got, PathBuf::from("."));
    }

    #[test]
    fn now_helpers_return_sane_epoch_and_ms_precision() {
        // 2020-01-01 .. 2100-01-01: catches a sec/ms unit mix-up or a zeroed clock.
        const MIN: f64 = 1_577_836_800.0;
        const MAX: f64 = 4_102_444_800.0;
        let sec = now_sec();
        assert!(sec.is_finite() && (MIN..MAX).contains(&sec), "now_sec out of range: {sec}");

        let ms = now_ms_f64();
        assert!(ms.is_finite() && (MIN..MAX).contains(&ms), "now_ms_f64 out of range: {ms}");
        // Truncation at millisecond granularity (tolerates a clock tick between calls).
        assert!((ms - sec).abs() <= 0.001, "now_ms_f64 vs now_sec drift: {ms} / {sec}");
        // Rounded to 3 decimals, i.e. an integral number of milliseconds.
        assert_eq!(ms, (ms * 1000.0).round() / 1000.0, "now_ms_f64 not ms-aligned: {ms}");
    }
}
