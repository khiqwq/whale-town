//! Cross-platform atomic per-account file lock (`state/locks/<acct>.lock`) with
//! zero-leak Windows `OpenProcess`/`GetExitCodeProcess`/`CloseHandle` & Unix `kill(pid, 0)`
//! process liveness detection, stale lock recovery, and Windows `ERROR_SHARING_VIOLATION` retry.

use crate::types::{now_epoch_f64, DEFAULT_LOCK_TTL_SEC, ENGINE_VERSION};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Metadata stored inside `state/locks/<acct>.lock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockInfo {
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub wo_id: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub since: f64,
    #[serde(default = "default_ttl_sec")]
    pub ttl_sec: u64,
    #[serde(default = "default_by")]
    pub by: String,
}

const fn default_ttl_sec() -> u64 {
    DEFAULT_LOCK_TTL_SEC
}

fn default_by() -> String {
    ENGINE_VERSION.to_string()
}

/// Information about the active holder when lock acquisition is denied (`Verdict::Locked`).
#[derive(Debug, Clone)]
pub struct LockHeldError {
    pub acct: String,
    pub holder: LockInfo,
}

impl LockHeldError {
    pub fn format_detail(&self) -> String {
        let holder_wo = if self.holder.wo_id.is_empty() {
            "UNKNOWN"
        } else {
            self.holder.wo_id.as_str()
        };
        format!(
            "{} 正被占用：{holder_wo} pid={}",
            self.acct, self.holder.pid
        )
    }
}

/// RAII guard for an acquired account lock (`state/locks/<acct>.lock`).
///
/// Automatically releases the lock on `Drop` if and only if the file still belongs to our `pid`.
#[derive(Debug)]
pub struct AccountLockGuard {
    path: PathBuf,
    pid: u32,
    released: bool,
}

impl AccountLockGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Explicitly release the lock early (also happens automatically on `Drop`).
    ///
    /// Returns `true` when the lock file is gone (removed now, already absent, or owned by a
    /// different pid). On `false` the guard stays armed so `Drop` retries the removal.
    pub fn release(mut self) -> bool {
        self.release_inner()
    }

    fn release_inner(&mut self) -> bool {
        if self.released {
            return true;
        }
        let ok = release_lock_file(&self.path, self.pid);
        // Only mark released once the file is really gone; a failed unlink keeps the guard armed
        // so `Drop` gets one more retry instead of leaking a stale lock until TTL expiry.
        if ok {
            self.released = true;
        }
        ok
    }
}

impl Drop for AccountLockGuard {
    fn drop(&mut self) {
        self.release_inner();
    }
}

/// Acquire `state/locks/<acct>.lock` atomically via `create_new(true)`.
///
/// Automatically cleans up expired (`age > ttl_sec`) or dead-process locks on the same host,
/// and retries smoothly across Windows `ERROR_SHARING_VIOLATION` (`32`).
pub fn acquire_account_lock(
    locks_dir: &Path,
    acct: &str,
    wo_id: &str,
    ttl_sec: u64,
) -> Result<AccountLockGuard, LockHeldError> {
    let _ = fs::create_dir_all(locks_dir);
    let lock_path = locks_dir.join(format!("{acct}.lock"));
    let my_pid = std::process::id();
    let my_host = current_hostname().to_string();
    let eff_ttl = if ttl_sec == 0 {
        DEFAULT_LOCK_TTL_SEC
    } else {
        ttl_sec
    };

    let mut last_holder: Option<LockInfo> = None;

    for _attempt in 0..3 {
        let now = now_epoch_f64();
        let my_info = LockInfo {
            pid: my_pid,
            wo_id: wo_id.to_string(),
            host: my_host.clone(),
            since: now,
            ttl_sec: eff_ttl,
            by: ENGINE_VERSION.to_string(),
        };

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                if let Ok(json_bytes) = serde_json::to_vec(&my_info) {
                    let _ = file.write_all(&json_bytes);
                    let _ = file.flush();
                }
                return Ok(AccountLockGuard {
                    path: lock_path,
                    pid: my_pid,
                    released: false,
                });
            }
            Err(err)
                if err.kind() == ErrorKind::AlreadyExists || is_windows_sharing_violation(&err) =>
            {
                let holder = match read_lock_info_with_retry(&lock_path) {
                    Some(info) => info,
                    None => {
                        // File disappeared between `create_new` and `read`, or mid-write by peer
                        if !lock_path.exists() {
                            continue;
                        }
                        // Check if an empty/corrupt lock file is older than 5 seconds
                        let file_stale = fs::metadata(&lock_path)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|mt| mt.elapsed().ok())
                            .map_or(false, |el| el > Duration::from_secs(5));
                        if file_stale {
                            remove_file_with_retry(&lock_path);
                            continue;
                        }
                        return Err(LockHeldError {
                            acct: acct.to_string(),
                            holder: LockInfo {
                                pid: 0,
                                wo_id: "CONCURRENT_WRITE".to_string(),
                                host: my_host,
                                since: now,
                                ttl_sec: eff_ttl,
                                by: ENGINE_VERSION.to_string(),
                            },
                        });
                    }
                };

                let holder_ttl = if holder.ttl_sec == 0 {
                    eff_ttl as f64
                } else {
                    holder.ttl_sec as f64
                };
                let age = now - holder.since;
                let same_host =
                    holder.host.is_empty() || holder.host.eq_ignore_ascii_case(&my_host);
                let proc_dead = same_host && holder.pid > 0 && !is_lock_holder_alive(&holder);

                if (holder.since > 0.0 && age > holder_ttl) || proc_dead {
                    remove_file_with_retry(&lock_path);
                    last_holder = Some(holder);
                    continue;
                }

                return Err(LockHeldError {
                    acct: acct.to_string(),
                    holder,
                });
            }
            Err(_) => {
                return Err(LockHeldError {
                    acct: acct.to_string(),
                    holder: last_holder.unwrap_or(LockInfo {
                        pid: 0,
                        wo_id: "OS_LOCKED".to_string(),
                        host: my_host,
                        since: now,
                        ttl_sec: eff_ttl,
                        by: ENGINE_VERSION.to_string(),
                    }),
                });
            }
        }
    }

    Err(LockHeldError {
        acct: acct.to_string(),
        holder: last_holder.unwrap_or(LockInfo {
            pid: 0,
            wo_id: "LOCK_CONTENDED".to_string(),
            host: my_host,
            since: now_epoch_f64(),
            ttl_sec: eff_ttl,
            by: ENGINE_VERSION.to_string(),
        }),
    })
}

fn read_lock_info_with_retry(path: &Path) -> Option<LockInfo> {
    for i in 0..3 {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    if i < 2 {
                        std::thread::sleep(Duration::from_millis(15));
                        continue;
                    }
                    return None;
                }
                return serde_json::from_str::<LockInfo>(trimmed).ok();
            }
            Err(e) if is_windows_sharing_violation(&e) && i < 2 => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => return None,
        }
    }
    None
}

fn remove_file_with_retry(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        if is_windows_sharing_violation(&e) || e.kind() == ErrorKind::PermissionDenied {
            std::thread::sleep(Duration::from_millis(15));
            let _ = fs::remove_file(path);
        }
    }
}

/// Remove `path` iff it still belongs to `expected_pid`. Returns `true` when the file is gone
/// afterwards (already absent, owned by someone else, or successfully removed).
fn release_lock_file(path: &Path, expected_pid: u32) -> bool {
    if let Some(cur) = read_lock_info_with_retry(path) {
        if cur.pid == expected_pid {
            return remove_file_checked(path);
        }
    }
    true
}

/// Like [`remove_file_with_retry`] but reports whether the file is gone afterwards.
fn remove_file_checked(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    if let Err(e) = fs::remove_file(path) {
        if is_windows_sharing_violation(&e) || e.kind() == ErrorKind::PermissionDenied {
            std::thread::sleep(Duration::from_millis(15));
            let _ = fs::remove_file(path);
        }
    }
    !path.exists()
}

#[inline]
fn is_windows_sharing_violation(err: &std::io::Error) -> bool {
    // Windows ERROR_SHARING_VIOLATION = 32, ERROR_LOCK_VIOLATION = 33
    matches!(err.raw_os_error(), Some(32 | 33))
}

// ============================================================================
// Cross-Platform Hostname & Process Liveness Detection (64-bit Safe FFI)
// ============================================================================

/// Return the current machine's hostname (cached once per process).
pub fn current_hostname() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(detect_hostname).as_str()
}

fn detect_hostname() -> String {
    for env_key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(win_name) = windows_computer_name() {
            return win_name;
        }
    }
    #[cfg(unix)]
    {
        if let Some(unix_name) = unix_hostname() {
            return unix_name;
        }
        if let Ok(etc) = fs::read_to_string("/etc/hostname") {
            let t = etc.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    "localhost".to_string()
}

/// Sweep `locks_dir` (`state/locks/*.lock`) and remove expired or dead-process locks.
///
/// When `reap_foreign_local_wt_wo` is `true` (used on single-daemon `mingyue` boot after
/// port acquisition), any local `wt-wo/*` lock belonging to a previous `pid != my_pid` is
/// also reaped immediately so hot-swaps and crash recoveries leave zero stale locks.
pub fn reap_stale_locks(locks_dir: &Path, reap_foreign_local_wt_wo: bool) -> usize {
    let Ok(entries) = fs::read_dir(locks_dir) else {
        return 0;
    };
    let my_pid = std::process::id();
    let my_host = current_hostname();
    let now = now_epoch_f64();
    let mut reaped = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("lock") {
            continue;
        }
        let Some(holder) = read_lock_info_with_retry(&path) else {
            let file_stale = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mt| mt.elapsed().ok())
                .map_or(false, |el| el > Duration::from_secs(5));
            if file_stale {
                remove_file_with_retry(&path);
                reaped += 1;
            }
            continue;
        };

        let ttl = if holder.ttl_sec == 0 {
            DEFAULT_LOCK_TTL_SEC as f64
        } else {
            holder.ttl_sec as f64
        };
        let expired = holder.since > 0.0 && (now - holder.since) > ttl;
        let same_host = holder.host.is_empty() || holder.host.eq_ignore_ascii_case(my_host);
        let dead_or_foreign = same_host
            && holder.pid != my_pid
            && ((reap_foreign_local_wt_wo && holder.by.starts_with("wt-wo"))
                || holder.pid == 0
                || !is_lock_holder_alive(&holder));

        if expired || dead_or_foreign {
            remove_file_with_retry(&path);
            reaped += 1;
        }
    }
    reaped
}

/// Check whether the specific lock holder (`pid` + `since` + `by`) is still alive,
/// guarding against OS PID recycling (`CreationTime > holder.since`) and Windows system PPL reuse.
pub fn is_lock_holder_alive(holder: &LockInfo) -> bool {
    if holder.pid == 0 {
        return false;
    }
    if holder.pid == std::process::id() {
        return true;
    }
    sys_holder_alive(holder.pid, holder.since, holder.by.starts_with("wt-wo"))
}

/// Check whether an OS process `pid` is currently alive without sending any destructive signal.
///
/// - **Windows**: Calls `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == 259`
///   with a 64-bit pointer (`*mut c_void`) and an RAII handle guard (`CloseHandle`), preventing both
///   64-bit handle truncation and handle leaks. Never calls `TerminateProcess`.
/// - **Unix / Linux / macOS / Android**: Calls `libc::kill(pid, 0)` (`0` or `EPERM` = alive, `ESRCH` = dead).
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    sys_holder_alive(pid, 0.0, false)
}

#[cfg(windows)]
fn sys_holder_alive(pid: u32, lock_since: f64, is_wt_wo_worker: bool) -> bool {
    use core::ffi::c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: i32 = 5;
    // Epoch delta between 1601-01-01T00:00:00Z (Windows FILETIME) and 1970-01-01T00:00:00Z
    const FILETIME_UNIX_OFFSET_SEC: f64 = 11_644_473_600.0;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
        fn GetExitCodeProcess(hProcess: *mut c_void, lpExitCode: *mut u32) -> i32;
        fn GetProcessTimes(
            hProcess: *mut c_void,
            lpCreationTime: *mut FileTime,
            lpExitTime: *mut FileTime,
            lpKernelTime: *mut FileTime,
            lpUserTime: *mut FileTime,
        ) -> i32;
        fn CloseHandle(hObject: *mut c_void) -> i32;
    }

    struct WinHandle(*mut c_void);
    impl Drop for WinHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid non-null process HANDLE returned by `OpenProcess`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only and thread-safe.
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw_handle.is_null() {
        // When a user-space `wt-wo` PID exits and is immediately recycled by a SYSTEM/PPL service
        // (e.g. `WmiPrvSE.exe` or `MsMpEng.exe`), `OpenProcess` returns `ERROR_ACCESS_DENIED` (5).
        // A `wt-wo` worker is never a Windows kernel PPL process, so treat it as dead/recycled!
        if is_wt_wo_worker {
            return false;
        }
        return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED);
    }

    let guard = WinHandle(raw_handle);
    let mut exit_code: u32 = 0;
    // SAFETY: `guard.0` is valid and `exit_code` points to stack-initialized `u32`.
    let ok = unsafe { GetExitCodeProcess(guard.0, &mut exit_code) };
    if ok == 0 || exit_code != STILL_ACTIVE {
        return false;
    }

    // Detect OS PID recycling: if the process started AFTER the lock was written (+2s clock slack),
    // the original lock holder died and another process reused its PID!
    if lock_since > 0.0 {
        let mut create_ft = FileTime::default();
        let mut exit_ft = FileTime::default();
        let mut kernel_ft = FileTime::default();
        let mut user_ft = FileTime::default();
        // SAFETY: `guard.0` is valid and all four `FileTime` pointers reference stack-allocated structs.
        let times_ok = unsafe {
            GetProcessTimes(
                guard.0,
                &mut create_ft,
                &mut exit_ft,
                &mut kernel_ft,
                &mut user_ft,
            )
        };
        if times_ok != 0 {
            let ticks = ((create_ft.high as u64) << 32) | (create_ft.low as u64);
            if ticks > 0 {
                let proc_start_epoch = (ticks as f64 / 10_000_000.0) - FILETIME_UNIX_OFFSET_SEC;
                if proc_start_epoch > lock_since + 2.0 {
                    return false;
                }
            }
        }
    }

    true
}

#[cfg(windows)]
fn windows_computer_name() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetComputerNameW(lpBuffer: *mut u16, nSize: *mut u32) -> i32;
    }

    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` has 256 UTF-16 code units and `len` is initialized to 256.
    let ok = unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut len) };
    if ok != 0 && len > 0 && (len as usize) <= buf.len() {
        let s = String::from_utf16_lossy(&buf[..len as usize]);
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

#[cfg(unix)]
fn sys_holder_alive(pid: u32, _lock_since: f64, _is_wt_wo_worker: bool) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    let Ok(signed_pid) = i32::try_from(pid) else {
        return false;
    };
    if signed_pid <= 0 {
        return false;
    }
    // Treat Linux/Android zombie processes (`Z`) as dead
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Ok(stat) = fs::read_to_string(format!("/proc/{signed_pid}/stat")) {
        if let Some(rparen) = stat.rfind(')') {
            let after = stat[rparen + 1..].trim_start();
            if after.starts_with('Z') || after.starts_with('X') {
                return false;
            }
        }
    }
    // SAFETY: `kill(pid, 0)` sends signal 0 (existence/permission probe only, no signal delivered).
    let rc = unsafe { kill(signed_pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().kind() == ErrorKind::PermissionDenied
}

#[cfg(unix)]
fn unix_hostname() -> Option<String> {
    extern "C" {
        fn gethostname(name: *mut u8, len: usize) -> i32;
    }

    let mut buf = [0u8; 256];
    // SAFETY: `buf` is 256 writable bytes; we ensure NUL termination before decoding.
    let rc = unsafe { gethostname(buf.as_mut_ptr(), buf.len() - 1) };
    if rc == 0 {
        let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..nul_pos]);
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

#[cfg(not(any(windows, unix)))]
fn sys_holder_alive(_pid: u32, _lock_since: f64, _is_wt_wo_worker: bool) -> bool {
    true
}
