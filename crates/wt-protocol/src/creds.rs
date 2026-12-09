//! In-memory directory-`mtime` cached credential store (`credentials/<slug>.json`).
//!
//! Guarantees:
//! - `is_team_rid(rid)` and `resolve_resident(slug_or_rid)` execute in **O(1) with zero disk IO**
//!   against the in-memory `HashMap`s (`by_slug` and reverse `by_rid`).
//! - `refresh_if_changed()` stats only the directory `mtime` and reloads JSON files only when the
//!   directory timestamp changes.
//! - `AccountCred`'s `Debug` implementation strictly redacts `permanent_token`.

use crate::domain::is_valid_resident_id;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CredError {
    #[error(
        "invalid credential slug {0:?}: must be an explicit filename stem without path separators"
    )]
    InvalidSlug(String),
    #[error("credential not found for slug {0:?} in {1}")]
    NotFound(String, PathBuf),
    #[error("credential file {0} is missing permanent_token")]
    MissingToken(PathBuf),
    #[error("credential IO error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("credential JSON error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Parsed account credential from `credentials/<slug>.json`.
/// `Debug` redacts `permanent_token` to prevent accidental secret leakage.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountCred {
    pub slug: String,
    /// Write-only on the wire: `Debug` already redacts it, but `Serialize`
    /// used to emit the plaintext, so any `to_value`/`to_string` of an
    /// `AccountCred` (directly or nested) leaked the token. Deserialize keeps
    /// reading it, so loading `credentials/<slug>.json` is unchanged.
    #[serde(skip_serializing)]
    pub permanent_token: String,
    #[serde(default)]
    pub resident_id: Option<String>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub assigned_town: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

impl fmt::Debug for AccountCred {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountCred")
            .field("slug", &self.slug)
            .field("permanent_token", &"<REDACTED_TOKEN>")
            .field("resident_id", &self.resident_id)
            .field("nickname", &self.nickname)
            .field("assigned_town", &self.assigned_town)
            .field("base_url", &self.base_url)
            .field("created_at", &self.created_at)
            // `extra` holds unknown `#[serde(flatten)]` keys whose values may be sensitive:
            // expose only the key names, never the values.
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Debug, Default)]
struct CredCache {
    dir_mtime: Option<SystemTime>,
    loaded_once: bool,
    by_slug: HashMap<String, AccountCred>,
    by_rid: HashMap<String, String>,
}

/// Thread-safe, directory-`mtime` cached credential repository.
pub struct CredentialStore {
    cred_dir: PathBuf,
    cache: RwLock<CredCache>,
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.cache.read();
        f.debug_struct("CredentialStore")
            .field("cred_dir", &self.cred_dir)
            .field("accounts_cached", &guard.by_slug.len())
            .field("rids_cached", &guard.by_rid.len())
            .finish()
    }
}

impl CredentialStore {
    /// Create a `CredentialStore` rooted at `cred_dir` and eagerly populate the in-memory cache
    /// (if `cred_dir` exists) so subsequent `is_team_rid` and `resolve_resident` calls are O(1) zero-IO.
    ///
    /// Unlike [`Self::new`], a failed warm-up is **not** swallowed: the `Err` from
    /// `refresh_if_changed()` is propagated so callers can observe an unreadable `cred_dir`.
    /// On `Err` the returned store is dropped, so the caller's next `get()` will retry the load.
    pub fn try_new(cred_dir: impl Into<PathBuf>) -> Result<Self, CredError> {
        let store = Self {
            cred_dir: cred_dir.into(),
            cache: RwLock::new(CredCache::default()),
        };
        store.refresh_if_changed()?;
        Ok(store)
    }

    /// Compatibility wrapper over [`Self::try_new`] that discards warm-up errors.
    ///
    /// A failed warm-up leaves the cache **empty**; later `get()` calls still trigger
    /// `refresh_if_changed()` (and surface the error), but `is_team_rid` / `resolve_resident`
    /// will answer `false` / `None` until a refresh succeeds. Use `try_new` where that matters.
    pub fn new(cred_dir: impl Into<PathBuf>) -> Self {
        let cred_dir = cred_dir.into();
        Self::try_new(cred_dir.clone()).unwrap_or_else(|_| Self {
            cred_dir,
            cache: RwLock::new(CredCache::default()),
        })
    }

    /// Create an purely in-memory `CredentialStore` (for unit tests or embedded mock environments).
    pub fn from_accounts(accounts: impl IntoIterator<Item = AccountCred>) -> Self {
        let mut by_slug = HashMap::new();
        let mut by_rid = HashMap::new();
        for acc in accounts {
            if let Some(rid) = &acc.resident_id {
                if !rid.is_empty() {
                    by_rid.insert(rid.clone(), acc.slug.clone());
                }
            }
            by_slug.insert(acc.slug.clone(), acc);
        }
        Self {
            cred_dir: PathBuf::new(),
            cache: RwLock::new(CredCache {
                dir_mtime: None,
                loaded_once: true,
                by_slug,
                by_rid,
            }),
        }
    }

    pub fn cred_dir(&self) -> &Path {
        &self.cred_dir
    }

    /// Validate that `slug` is a safe single-segment identifier (prevents path traversal or shared slot fallback).
    pub fn validate_slug(slug: &str) -> Result<&str, CredError> {
        let trimmed = slug.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
        {
            return Err(CredError::InvalidSlug(slug.to_string()));
        }
        Ok(trimmed)
    }

    /// Check the directory `mtime` and reload `*.json` credential files ONLY if `mtime` changed
    /// (or if never loaded yet). Returns `Ok(true)` if a reload occurred, `Ok(false)` if unchanged.
    pub fn refresh_if_changed(&self) -> Result<bool, CredError> {
        if self.cred_dir.as_os_str().is_empty() {
            return Ok(false);
        }
        let meta = match fs::metadata(&self.cred_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut w = self.cache.write();
                let changed = !w.loaded_once || !w.by_slug.is_empty();
                w.dir_mtime = None;
                w.loaded_once = true;
                w.by_slug.clear();
                w.by_rid.clear();
                return Ok(changed);
            }
            Err(source) => {
                return Err(CredError::Io {
                    path: self.cred_dir.clone(),
                    source,
                });
            }
        };

        let cur_mtime = meta.modified().ok();
        {
            let r = self.cache.read();
            if r.loaded_once && r.dir_mtime.is_some() && r.dir_mtime == cur_mtime {
                return Ok(false);
            }
        }

        self.force_reload_with_mtime(cur_mtime)?;
        Ok(true)
    }

    /// Unconditionally reload all `<slug>.json` files from `cred_dir`.
    pub fn force_reload(&self) -> Result<(), CredError> {
        if self.cred_dir.as_os_str().is_empty() {
            return Ok(());
        }
        let cur_mtime = fs::metadata(&self.cred_dir)
            .ok()
            .and_then(|m| m.modified().ok());
        self.force_reload_with_mtime(cur_mtime)
    }

    fn force_reload_with_mtime(&self, dir_mtime: Option<SystemTime>) -> Result<(), CredError> {
        let entries = match fs::read_dir(&self.cred_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut w = self.cache.write();
                w.dir_mtime = None;
                w.loaded_once = true;
                w.by_slug.clear();
                w.by_rid.clear();
                return Ok(());
            }
            Err(source) => {
                return Err(CredError::Io {
                    path: self.cred_dir.clone(),
                    source,
                });
            }
        };

        let mut by_slug = HashMap::new();
        let mut by_rid = HashMap::new();

        for entry_res in entries {
            let Ok(entry) = entry_res else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(cred) = Self::parse_cred_file(&path, stem) {
                if let Some(rid) = &cred.resident_id {
                    if !rid.is_empty() {
                        by_rid.insert(rid.clone(), cred.slug.clone());
                    }
                }
                by_slug.insert(cred.slug.clone(), cred);
            }
        }

        let mut w = self.cache.write();
        w.dir_mtime = dir_mtime;
        w.loaded_once = true;
        w.by_slug = by_slug;
        w.by_rid = by_rid;
        Ok(())
    }

    fn parse_cred_file(path: &Path, slug: &str) -> Result<AccountCred, CredError> {
        let raw = fs::read_to_string(path).map_err(|source| CredError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        // Strip UTF-8 BOM if present
        let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let mut val: serde_json::Map<String, Value> =
            serde_json::from_str(clean).map_err(|source| CredError::Json {
                path: path.to_path_buf(),
                source,
            })?;
        let token = val
            .remove("permanent_token")
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| CredError::MissingToken(path.to_path_buf()))?;

        let take_opt_str = |m: &mut serde_json::Map<String, Value>, k: &str| -> Option<String> {
            m.remove(k)
                .and_then(|v| v.as_str().map(str::to_string))
                .filter(|s| !s.is_empty())
        };

        let resident_id = take_opt_str(&mut val, "resident_id");
        let nickname = take_opt_str(&mut val, "nickname");
        let assigned_town = take_opt_str(&mut val, "assigned_town");
        let base_url = take_opt_str(&mut val, "base_url");
        let created_at = take_opt_str(&mut val, "created_at");
        let extra: HashMap<String, Value> = val.into_iter().collect();

        Ok(AccountCred {
            slug: slug.to_string(),
            permanent_token: token,
            resident_id,
            nickname,
            assigned_town,
            base_url,
            created_at,
            extra,
        })
    }

    /// **O(1) zero-disk-IO** check whether `rid` belongs to one of our team's accounts.
    #[inline]
    pub fn is_team_rid(&self, rid: &str) -> bool {
        self.cache.read().by_rid.contains_key(rid.trim())
    }

    /// **O(1) zero-disk-IO** reverse lookup `resident_id -> slug`.
    #[inline]
    pub fn slug_of_rid(&self, rid: &str) -> Option<String> {
        self.cache.read().by_rid.get(rid.trim()).cloned()
    }

    /// **O(1) zero-disk-IO** resolution of either `res_<hex>` or a team `slug` into `res_<hex>`.
    #[inline]
    pub fn resolve_resident(&self, slug_or_rid: &str) -> Option<String> {
        let s = slug_or_rid.trim();
        if is_valid_resident_id(s) {
            return Some(s.to_string());
        }
        self.cache
            .read()
            .by_slug
            .get(s)
            .and_then(|c| c.resident_id.clone())
    }

    /// **O(1) zero-disk-IO** lookup of `AccountCred` by `slug` on cache hit;
    /// on cache miss, checks directory `mtime` once in case a new account was just registered.
    pub fn get(&self, slug: &str) -> Result<AccountCred, CredError> {
        let slug = Self::validate_slug(slug)?;
        if let Some(c) = self.cache.read().by_slug.get(slug).cloned() {
            return Ok(c);
        }
        let _ = self.refresh_if_changed();
        self.cache
            .read()
            .by_slug
            .get(slug)
            .cloned()
            .ok_or_else(|| CredError::NotFound(slug.to_string(), self.cred_dir.clone()))
    }

    /// Insert or update an account credential in memory (useful for tests or post-registration).
    pub fn upsert_in_memory(&self, cred: AccountCred) {
        let mut w = self.cache.write();
        if let Some(rid) = &cred.resident_id {
            if !rid.is_empty() {
                w.by_rid.insert(rid.clone(), cred.slug.clone());
            }
        }
        w.by_slug.insert(cred.slug.clone(), cred);
        w.loaded_once = true;
    }

    /// Return sorted list of all cached account slugs.
    pub fn slugs(&self) -> Vec<String> {
        let mut v: Vec<String> = self.cache.read().by_slug.keys().cloned().collect();
        v.sort();
        v
    }

    /// Number of accounts currently cached.
    pub fn len(&self) -> usize {
        self.cache.read().by_slug.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_in_memory_o1_lookup_and_token_redaction_in_debug() {
        let acc = AccountCred {
            slug: "mfarm".into(),
            permanent_token: "wt_secret_token_do_not_leak_123456".into(),
            resident_id: Some("res_aa00000001".into()),
            nickname: Some("溟月·农".into()),
            assigned_town: Some("A".into()),
            base_url: None,
            created_at: None,
            extra: HashMap::new(),
        };
        let dbg_str = format!("{acc:?}");
        assert!(!dbg_str.contains("wt_secret_token"));
        assert!(dbg_str.contains("<REDACTED_TOKEN>"));
        let store = CredentialStore::from_accounts([acc]);
        assert!(store.is_team_rid("res_aa00000001"));
        assert!(!store.is_team_rid("res_bb99999999"));
        assert_eq!(
            store.slug_of_rid("res_aa00000001").as_deref(),
            Some("mfarm")
        );
        assert_eq!(
            store.resolve_resident("mfarm").as_deref(),
            Some("res_aa00000001")
        );
        assert_eq!(
            store.resolve_resident("res_bb99999999").as_deref(),
            Some("res_bb99999999")
        );
        assert_eq!(store.resolve_resident("unknown_slug"), None);
    }

    #[test]
    fn test_debug_shows_extra_keys_but_never_extra_values() {
        let mut extra = HashMap::new();
        extra.insert(
            "nested_secret".to_string(),
            Value::String("wt_extra_secret_value".into()),
        );
        let acc = AccountCred {
            slug: "mfarm".into(),
            permanent_token: "tok".into(),
            resident_id: None,
            nickname: None,
            assigned_town: None,
            base_url: None,
            created_at: None,
            extra,
        };
        let dbg_str = format!("{acc:?}");
        assert!(dbg_str.contains("nested_secret"), "{dbg_str}");
        assert!(!dbg_str.contains("wt_extra_secret_value"), "{dbg_str}");
    }

    #[test]
    fn test_serialize_never_emits_permanent_token() {
        // `extra` is `#[serde(flatten)]`, so serializing the struct writes
        // unknown keys back verbatim; the token must not ride along.
        let mut extra = HashMap::new();
        extra.insert("nested_secret".to_string(), Value::String("wt_extra".into()));
        let acc = AccountCred {
            slug: "mfarm".into(),
            permanent_token: "wt_secret_token_do_not_leak_123456".into(),
            resident_id: Some("res_aa00000001".into()),
            nickname: None,
            assigned_town: None,
            base_url: None,
            created_at: None,
            extra,
        };
        let json = serde_json::to_string(&acc).expect("serialize");
        assert!(!json.contains("wt_secret_token"), "{json}");
        assert!(!json.contains("permanent_token"), "{json}");
        assert!(json.contains("mfarm"), "{json}");
        // Round-trip still reads the token back from disk.
        let back: AccountCred = serde_json::from_str(
            r#"{"slug":"m","permanent_token":"tok_roundtrip","extra_key":1}"#,
        )
        .expect("deserialize");
        assert_eq!(back.permanent_token, "tok_roundtrip");
        assert!(back.extra.contains_key("extra_key"));
    }

    #[test]
    fn test_directory_mtime_cache_and_slug_validation() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "wt_cred_test_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&tmp_dir).unwrap();

        fs::write(
            tmp_dir.join("my1.json"),
            r#"{"permanent_token":"tok_one_secret","resident_id":"res_111111","nickname":"一"}"#,
        )
        .unwrap();

        let store = CredentialStore::new(&tmp_dir);
        assert_eq!(store.len(), 1);
        assert!(store.is_team_rid("res_111111"));
        assert_eq!(store.resolve_resident("my1").as_deref(), Some("res_111111"));
        // Unchanged mtime -> refresh returns Ok(false)
        assert_eq!(store.refresh_if_changed().unwrap(), false);

        // Reject traversal slugs
        assert!(matches!(
            store.get("../secret"),
            Err(CredError::InvalidSlug(_))
        ));
        assert!(matches!(store.get(""), Err(CredError::InvalidSlug(_))));

        // Add a second file (advances directory mtime on NTFS/ext4/APFS; force slight mtime bump if same tick)
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            tmp_dir.join("my2.json"),
            r#"{"permanent_token":"tok_two_secret","resident_id":"res_222222","nickname":"二"}"#,
        )
        .unwrap();

        let c2 = store.get("my2").unwrap();
        assert_eq!(c2.resident_id.as_deref(), Some("res_222222"));
        // `PartialEq` lets a load round-trip be asserted whole, not field by field.
        let expected = AccountCred {
            slug: "my2".into(),
            permanent_token: "tok_two_secret".into(),
            resident_id: Some("res_222222".into()),
            nickname: Some("二".into()),
            assigned_town: None,
            base_url: None,
            created_at: None,
            extra: HashMap::new(),
        };
        assert_eq!(c2, expected);
        assert_ne!(store.get("my1").unwrap(), expected);
        assert!(store.is_team_rid("res_222222"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_try_new_surfaces_unreadable_dir_while_new_stays_permissive() {
        // A *file* where a directory is expected makes `fs::metadata` succeed but `read_dir` fail,
        // which is exactly the warm-up path `new` used to swallow.
        let bad = std::env::temp_dir().join(format!(
            "wt_cred_bad_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::write(&bad, b"not a dir").unwrap();

        match CredentialStore::try_new(&bad) {
            Err(CredError::Io { path, .. }) => assert_eq!(path, bad),
            other => panic!("expected CredError::Io, got {other:?}"),
        }

        // Compatibility wrapper: no panic, empty cache, directory still recorded.
        let store = CredentialStore::new(&bad);
        assert!(store.is_empty());
        assert_eq!(store.cred_dir(), bad.as_path());

        let _ = fs::remove_file(&bad);
    }
}
