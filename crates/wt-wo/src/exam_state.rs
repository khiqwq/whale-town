//! Exam-question snapshot integrity & startup recovery (`state/exams/<wo_id>.q.json`).
//!
//! A `.q.json` file is written once per `*_start` verb step.  Until now nothing
//! ever read one back, so a crash between "question received" and "answer
//! submitted" silently lost the challenge: the question expired and the work
//! order had no idea it was half-done.
//!
//! This module gives the snapshot three guarantees:
//!
//! 1. **Hash**: every snapshot records `sha256` of its own canonical body, so a
//!    truncated / hand-edited / half-written file is detectable at startup.
//! 2. **Recovery state**: an unfinished exam (no `answered` marker) whose
//!    `response.expires_at` is still in the future is marked `recovery` — the
//!    executor can resume it instead of silently re-buying the question.
//! 3. **Rollback**: the previous body is kept as `<wo_id>.q.prev.json`; a
//!    snapshot that fails its hash check is replaced by that stable copy, or
//!    quarantined (`*.corrupt`) when there is nothing sane to fall back to.
//!
//! Everything here is pure filesystem + serde so it is unit-testable without a
//! network or a live world.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Key holding the hex digest of the canonical body (without this key).
pub const HASH_KEY: &str = "sha256";
/// Key holding the lifecycle state: `open` (unanswered) or `answered`.
pub const STATE_KEY: &str = "state";
pub const STATE_OPEN: &str = "open";
pub const STATE_ANSWERED: &str = "answered";
/// Key set by [`recover_at_startup`] on unfinished-but-live snapshots.
pub const STATE_RECOVERY: &str = "recovery";

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Canonical serialization: compact, key order preserved (serde_json `Map` is a
/// BTreeMap unless the `preserve_order` feature is on, which keeps this stable
/// across processes).
fn canonical(obj: &Map<String, Value>) -> String {
    serde_json::to_string(obj).unwrap_or_default()
}

/// Compute the digest of a snapshot body, ignoring the `sha256` field itself.
pub fn body_hash(obj: &Map<String, Value>) -> String {
    let mut copy = obj.clone();
    copy.remove(HASH_KEY);
    sha256_hex_bytes(canonical(&copy).as_bytes())
}

/// Attach (or refresh) the `sha256` field on a snapshot body.
pub fn stamp_hash(obj: &mut Map<String, Value>) {
    let digest = body_hash(obj);
    obj.insert(HASH_KEY.to_string(), Value::String(digest));
}

/// True when the body carries a `sha256` that matches its own content.
///
/// A missing digest is treated as *unverifiable* (older snapshots written before
/// hashing existed) and returns `true` so we never quarantine pre-upgrade data.
pub fn hash_ok(obj: &Map<String, Value>) -> bool {
    match obj.get(HASH_KEY).and_then(Value::as_str) {
        Some(recorded) => recorded == body_hash(obj),
        None => true,
    }
}

/// `response.expires_at` as epoch seconds, when present and numeric.
pub fn expires_at(obj: &Map<String, Value>) -> Option<i64> {
    obj.get("response")
        .and_then(Value::as_object)
        .and_then(|r| r.get("expires_at"))
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

/// True when the snapshot is still answerable at `now_epoch` (no expiry = live).
pub fn is_live(obj: &Map<String, Value>, now_epoch: i64) -> bool {
    expires_at(obj).map_or(true, |exp| exp > now_epoch)
}

/// True when the snapshot has not been marked answered.
pub fn is_unfinished(obj: &Map<String, Value>) -> bool {
    obj.get(STATE_KEY).and_then(Value::as_str) != Some(STATE_ANSWERED)
}

/// `WO-1.q.json` -> `WO-1.q.prev.json`.
///
/// `with_extension` would replace only `json` and keep the `.q`, so the stem is
/// rewritten explicitly to avoid a doubled suffix (`WO-1.q.q.prev.json`).
pub fn prev_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".q.prev.json")
}

/// Path used to quarantine an unrecoverable snapshot (`WO-1.q.corrupt`).
pub fn corrupt_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".q.corrupt")
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|n| n.strip_suffix(".q.json").unwrap_or(n))
        .unwrap_or_default()
        .to_string();
    path.with_file_name(format!("{stem}{suffix}"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryStats {
    pub scanned: usize,
    /// Unfinished + still live -> marked `recovery`.
    pub marked_recovery: usize,
    /// Failed hash check and restored from the previous stable copy.
    pub rolled_back: usize,
    /// Failed hash check with no usable `.prev` -> moved aside as `*.corrupt`.
    pub quarantined: usize,
    /// Unfinished but expired (nothing to resume).
    pub expired: usize,
    /// Unparseable / non-object files.
    pub unreadable: usize,
    /// `exams_dir` itself could not be listed (permission / IO error).
    ///
    /// Distinct from `unreadable`: that counts individual bad files, this means
    /// the sweep never ran at all, so a zero `scanned` with this set is *not*
    /// the same as an empty directory.  A missing directory (first boot, before
    /// any snapshot is written) is expected and leaves this `false`.
    pub dir_unreadable: bool,
}

fn read_obj(path: &Path) -> Option<Map<String, Value>> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()?.as_object().cloned()
}

fn write_obj(path: &Path, obj: &Map<String, Value>) -> bool {
    match serde_json::to_string_pretty(obj) {
        Ok(text) => crate::types::atomic_write_str(path, &text).is_ok(),
        Err(_) => false,
    }
}

/// Startup sweep over every `*.q.json` in `exams_dir`.
///
/// Order of operations per file:
/// * unreadable / not an object -> `unreadable`;
/// * hash mismatch -> roll back from `<stem>.q.prev.json` (which must itself
///   pass its hash check), else quarantine;
/// * unfinished + live -> mark `state = "recovery"`;
/// * unfinished + expired -> `expired` (left untouched, pruned elsewhere).
///
/// A directory that cannot be listed sets [`RecoveryStats::dir_unreadable`]
/// so the caller can distinguish "nothing to recover" from "sweep never ran".
pub fn recover_at_startup(exams_dir: &Path, now_epoch: i64) -> RecoveryStats {
    let mut stats = RecoveryStats::default();
    let entries = match fs::read_dir(exams_dir) {
        Ok(entries) => entries,
        Err(e) => {
            // Missing is the normal pre-first-snapshot state; anything else
            // means we silently skipped recovery and the caller should know.
            stats.dir_unreadable = e.kind() != std::io::ErrorKind::NotFound;
            return stats;
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".q.json"))
        })
        .collect();
    paths.sort();

    for path in paths {
        stats.scanned += 1;
        let Some(obj) = read_obj(&path) else {
            stats.unreadable += 1;
            continue;
        };

        // 1) integrity -> rollback / quarantine
        let mut obj = if hash_ok(&obj) {
            obj
        } else {
            let prev = prev_path(&path);
            let restored = read_obj(&prev).filter(hash_ok);
            match restored {
                Some(stable) => {
                    if write_obj(&path, &stable) {
                        stats.rolled_back += 1;
                    } else {
                        stats.unreadable += 1;
                        continue;
                    }
                    stable
                }
                None => {
                    let _ = fs::rename(&path, corrupt_path(&path));
                    stats.quarantined += 1;
                    continue;
                }
            }
        };

        // 2) lifecycle -> recovery / expired
        if is_unfinished(&obj) {
            if is_live(&obj, now_epoch) {
                obj.insert(
                    STATE_KEY.to_string(),
                    Value::String(STATE_RECOVERY.to_string()),
                );
                // Re-stamp so the mutated body keeps a valid digest.
                stamp_hash(&mut obj);
                if write_obj(&path, &obj) {
                    stats.marked_recovery += 1;
                }
            } else {
                stats.expired += 1;
            }
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(exp: Option<i64>) -> Map<String, Value> {
        let mut m = json!({
            "wo_id": "WO-T-1",
            "verb": "merchant_exam_start",
            "challenge_id": "mch_abc",
            "prompt": "1+1=?",
            "response": { "challenge_id": "mch_abc" },
        })
        .as_object()
        .unwrap()
        .clone();
        if let Some(e) = exp {
            if let Some(resp) = m.get_mut("response").and_then(Value::as_object_mut) {
                resp.insert("expires_at".into(), json!(e));
            }
        }
        m
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wt-wo-exam-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn hash_roundtrip_and_tamper_detection() {
        let mut body = sample(Some(100));
        assert!(hash_ok(&body), "missing digest must be treated as unverifiable");
        stamp_hash(&mut body);
        assert!(body.contains_key(HASH_KEY));
        assert!(hash_ok(&body), "freshly stamped body must verify");

        // Tamper with the prompt -> digest no longer matches.
        body.insert("prompt".into(), json!("2+2=?"));
        assert!(!hash_ok(&body), "tampered body must fail verification");
    }

    #[test]
    fn lifecycle_helpers() {
        let live = sample(Some(200));
        let expired = sample(Some(50));
        let no_exp = sample(None);
        assert!(is_live(&live, 100));
        assert!(!is_live(&expired, 100));
        assert!(is_live(&no_exp, 100), "no expiry means still answerable");
        // Boundary: the snapshot expires *at* `expires_at` (`exp > now`, i.e.
        // not-live for `exp == now`), matching `expired_unfinished_is_counted_not_marked`.
        let at_boundary = sample(Some(100));
        assert!(!is_live(&at_boundary, 100), "expires_at == now is expired");
        assert!(is_live(&at_boundary, 99));
        assert!(is_unfinished(&live));
        let mut answered = live.clone();
        answered.insert(STATE_KEY.into(), json!(STATE_ANSWERED));
        assert!(!is_unfinished(&answered));
    }

    #[test]
    fn startup_marks_live_unfinished_as_recovery() {
        let dir = tmpdir("mark");
        let path = dir.join("WO-A.q.json");
        let mut body = sample(Some(200));
        stamp_hash(&mut body);
        write_obj(&path, &body);

        let stats = recover_at_startup(&dir, 100);
        assert_eq!(stats.scanned, 1);
        assert_eq!(stats.marked_recovery, 1);
        assert_eq!(stats.rolled_back, 0);

        let after = read_obj(&path).unwrap();
        assert_eq!(after[STATE_KEY], json!(STATE_RECOVERY));
        assert!(hash_ok(&after), "re-marked body must carry a valid digest");

        // Idempotent: a second sweep still finds it live+unfinished.
        assert_eq!(recover_at_startup(&dir, 100).marked_recovery, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_unfinished_is_counted_not_marked() {
        let dir = tmpdir("expired");
        let path = dir.join("WO-E.q.json");
        let mut body = sample(Some(50));
        stamp_hash(&mut body);
        write_obj(&path, &body);

        let stats = recover_at_startup(&dir, 100);
        assert_eq!(stats.expired, 1);
        assert_eq!(stats.marked_recovery, 0);
        assert!(read_obj(&path).unwrap().get(STATE_KEY).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn answered_snapshot_is_left_alone() {
        let dir = tmpdir("answered");
        let path = dir.join("WO-D.q.json");
        let mut body = sample(Some(200));
        body.insert(STATE_KEY.into(), json!(STATE_ANSWERED));
        stamp_hash(&mut body);
        write_obj(&path, &body);

        let stats = recover_at_startup(&dir, 100);
        assert_eq!(stats.scanned, 1);
        assert_eq!(stats.marked_recovery, 0);
        assert_eq!(read_obj(&path).unwrap()[STATE_KEY], json!(STATE_ANSWERED));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_snapshot_rolls_back_to_previous_stable() {
        let dir = tmpdir("rollback");
        let path = dir.join("WO-R.q.json");
        let prev = prev_path(&path);

        let mut stable = sample(Some(200));
        stable.insert("prompt".into(), json!("stable question"));
        stamp_hash(&mut stable);
        write_obj(&prev, &stable);

        // Live file: tampered after hashing.
        let mut broken = sample(Some(200));
        broken.insert("prompt".into(), json!("tampered"));
        stamp_hash(&mut broken);
        broken.insert("prompt".into(), json!("edited after stamp"));
        write_obj(&path, &broken);

        let stats = recover_at_startup(&dir, 100);
        assert_eq!(stats.rolled_back, 1);
        assert_eq!(stats.quarantined, 0);

        let after = read_obj(&path).unwrap();
        assert_eq!(after["prompt"], json!("stable question"));
        assert!(hash_ok(&after));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_snapshot_without_prev_is_quarantined() {
        let dir = tmpdir("quarantine");
        let path = dir.join("WO-Q.q.json");
        let mut broken = sample(Some(200));
        broken.insert(HASH_KEY.into(), json!("deadbeef"));
        write_obj(&path, &broken);

        let stats = recover_at_startup(&dir, 100);
        assert_eq!(stats.quarantined, 1);
        assert!(!path.exists(), "corrupt file must be moved aside");
        assert!(corrupt_path(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_paths_do_not_double_the_q_suffix() {
        let p = Path::new("/tmp/x/WO-1.q.json");
        assert_eq!(prev_path(p), Path::new("/tmp/x/WO-1.q.prev.json"));
        assert_eq!(corrupt_path(p), Path::new("/tmp/x/WO-1.q.corrupt"));
        // A non-standard name keeps its full name and just gains the suffix.
        assert_eq!(
            corrupt_path(Path::new("/tmp/x/odd.json")),
            Path::new("/tmp/x/odd.json.q.corrupt")
        );
    }

    #[test]
    fn missing_dir_is_not_an_error() {
        // Core intent: a missing directory must not panic and must not report
        // any action. Assert the fields explicitly instead of comparing the
        // whole struct, so adding a new `RecoveryStats` field cannot break this
        // test for reasons unrelated to its purpose.
        let stats = recover_at_startup(Path::new("/nonexistent/wt-wo-exams"), 100);
        assert_eq!(stats.scanned, 0);
        assert_eq!(stats.marked_recovery, 0);
        assert_eq!(stats.rolled_back, 0);
        assert_eq!(stats.quarantined, 0);
        assert_eq!(stats.expired, 0);
        assert_eq!(stats.unreadable, 0);
        // First boot: the dir does not exist yet, which is expected, not a fault.
        assert!(!stats.dir_unreadable);
    }

    #[test]
    fn unlistable_dir_sets_dir_unreadable() {
        // A regular file standing in for the directory makes `read_dir` fail
        // with a non-`NotFound` error on every platform we target.
        let dir = tmpdir("notdir");
        let not_a_dir = dir.join("exams");
        fs::write(&not_a_dir, b"x").unwrap();

        let stats = recover_at_startup(&not_a_dir, 100);
        assert!(stats.dir_unreadable, "a failed listing must be reported");
        assert_eq!(stats.scanned, 0);
        assert_eq!(stats.unreadable, 0, "dir-level failure is not a file failure");
        let _ = fs::remove_dir_all(&dir);
    }
}
