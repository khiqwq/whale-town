//! High-performance pooled HTTP client (`WhaleClient`), error classifier, jittered retry,
//! upstream circuit breaker, and token redactor.

use parking_lot::{Mutex, RwLock};
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Default WhaleTown server base URL.
pub const DEFAULT_BASE_URL: &str = "https://whaletown.gerdor.top";

/// Maximum `retry_after_sec` eligible for automatic transient retry (`30.0` seconds).
pub const MAX_TRANSIENT_WAIT_SEC: f64 = 30.0;

/// Benign error codes returned by `POST /auth/online` when the resident is already awake.
pub const BENIGN_WAKE_CODES: &[&str] = &[
    "NOT_SLEEPING",
    "ALREADY_ONLINE",
    "ALREADY_AWAKE",
    "NOT_OFFLINE",
];

// ============================================================================
// Token Redaction
// ============================================================================

/// Scrub `token` (and its 12-char prefix if longer than 12 chars) from arbitrary text so
/// `permanent_token` can never leak into logs, receipts, or error messages.
pub fn redact_token(text: &str, token: &str) -> String {
    let tok = token.trim();
    if tok.is_empty() || text.is_empty() {
        return text.to_string();
    }
    let mut out = text.replace(tok, "<REDACTED_TOKEN>");
    if tok.chars().count() > 12 {
        let prefix: String = tok.chars().take(12).collect();
        out = out.replace(&prefix, "<REDACTED_TOKEN>");
    }
    out
}

// ============================================================================
// Error Classification & Structured Envelope Parsing
// ============================================================================

/// Canonical WhaleTown error category used by Work-Order & Hub engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorClass {
    Transient,
    Cooldown,
    Precondition,
    Gone,
    Permit,
    VerbBug,
    Other,
}

impl ErrorClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "TRANSIENT",
            Self::Cooldown => "COOLDOWN",
            Self::Precondition => "PRECONDITION",
            Self::Gone => "GONE",
            Self::Permit => "PERMIT",
            Self::VerbBug => "VERB_BUG",
            Self::Other => "OTHER",
        }
    }

    pub const fn advice(self) -> &'static str {
        match self {
            Self::Transient => "已自动重试仍失败：稍后原单重跑（同幂等键不会重复扣）",
            Self::Cooldown => "冷却/锁定中：若第 1 步即冷却可等 retry_after_sec 后原单重跑；若前置步骤已成交，仅补发剩余步骤勿整单重放",
            Self::Precondition => "前置失效（状态已变）：原单作废，中枢重新规划",
            Self::Gone => "机会已消失：不重试，记入错过统计",
            Self::Permit => "资格过期：先派考务单，通过后原单重跑 1 次",
            Self::VerbBug => "动词/参数缺陷：冻结该动词，修动词注册表，不修工单",
            Self::Other => "未归类错误：交中枢人工判断",
        }
    }

    /// Only `ErrorClass::Transient` is eligible for automatic backoff retry.
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Transient)
    }
}

impl fmt::Display for ErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const TRANSIENT_429_CODES: &[&str] = &[
    "",
    "RATE_LIMITED",
    "TOO_MANY_REQUESTS",
    "SERVER_BUSY",
    "ONBOARDING_BUSY",
    "ONBOARDING_RATE_LIMITED",
    "HTTP_429",
];

const COOLDOWN_CODES: &[&str] = &[
    "GATHER_COOLDOWN",
    "BATCH_GATHER_COOLDOWN",
    "SLEEP_LOCKED",
    "SLEEP_QUOTA_EXCEEDED",
    "QUIZ_SPEED_COOLDOWN",
    "MOVE_COOLDOWN",
    "MOVE_COOLDOWN_LOW_HUNGER",
    "LOW_HUNGER_MOVE_COOLDOWN",
    "RECONNECT_COOLDOWN",
    "EXAM_COOLDOWN",
    "SKILL_EXAM_COOLDOWN",
    "QUEST_COOLDOWN",
    "NPC_TALK_COOLDOWN",
    "MERCHANT_BANNED",
    "LANDMARK_COOLDOWN",
    "BROADCAST_COOLDOWN",
    "DM_RATE_LIMITED",
    "SUBUSER_TRADE_COOLDOWN",
];

const PRECONDITION_CODES: &[&str] = &[
    "WRONG_BLOCK",
    "NOT_ADJACENT",
    "INVALID_WAREHOUSE",
    "NOT_IN_SAME_BLOCK",
    "VOLUNTARY_OFFLINE",
    "NO_GRID_ACCESS",
    "NOT_GRID_OWNER",
    "NOT_PLOT_OWNER",
    "NOT_SITE_OWNER",
    "OVERWEIGHT",
    "PLOT_NOT_READY",
    "PLOT_OCCUPIED",
    "STARVED_OFFLINE",
    "LOW_HUNGER",
    "TRADE_LOCKED",
    "BUYER_REMOTE_NO_WAREHOUSE",
    "GRID_LISTED_FOR_SALE",
    "DM_UNREPLIED_LIMIT",
    "NPC_NOT_FOUND",
    "NO_SPECIALTY_HERE",
    "NO_SPECIALTY",
    "INVENTORY_FULL",
    "WAREHOUSE_FULL",
    "WAREHOUSE_NOT_EMPTY",
    "WAREHOUSE_MAX_LEVEL",
    "STARTER_NOT_TRANSFERABLE",
    "RECIPIENT_OVERWEIGHT",
    "DIRECT_ITEM_TRANSFER_DISABLED",
    "WRONG_GATHER_ANSWER",
    "WRONG_EXAM_ANSWER",
    "WRONG_SKILL_ANSWER",
    "WRONG_RECONNECT_ANSWER",
    "WRONG_BATCH_ANSWER",
    "ANSWER_WRONG",
    "SKILL_PREREQUISITE_NOT_MET",
    "VEHICLE_LICENSE_REQUIRED",
    "MAX_TOLL_EXCEEDED",
    "VEHICLE_BLOCKED_BY_TOLL",
    "NO_REPAIR_NEEDED",
    "NO_WORKSHOP_ACCESS",
    "ITEM_NOT_CARRIED",
    "ITEM_SCRAPPED",
    "ROAD_NAMING_REQUIRES_LARGE",
    "GRID_HAS_CROP",
    "PATCH_REQUIRES_BROKEN",
    "EMPTY_RECLAIM_CONTRIBUTION",
    "ALREADY_BID",
    "TREE_WITHERED",
    "SEED_EXHAUSTED",
    "SLEEP_CONFIRM_REQUIRED",
    "EXPEDITION_NOT_UNLOCKED",
    "ALREADY_IN_EXPEDITION",
    "NOT_IN_EXPEDITION",
    "PVP_NOT_UNLOCKED",
    "SUBUSER_BOUND",
    "SUBUSER_MAX_LEVEL",
    "SUBUSER_MAX_STAR",
];

const GONE_CODES: &[&str] = &[
    "LISTING_NOT_FOUND",
    "LISTING_RESERVED",
    "LISTING_CLOSED",
    "LISTING_FILLED",
    "LISTING_NOT_OPEN",
    "MERCHANT_NOT_FOUND",
    "MERCHANT_CLOSED",
    "ORDER_NOT_FOUND",
    "BIDDING_CLOSED",
    "MERCHANT_NOT_AWARDED",
    "ROAD_ALREADY_PERFECT",
    "PLOT_NOT_FOUND",
    "ITEM_NOT_IN_WAREHOUSE",
    "WRECK_CACHE_NOT_FOUND",
    "CHALLENGE_EXPIRED",
    "CHALLENGE_NOT_FOUND",
    "EXAM_SESSION_EXPIRED",
    "BATCH_SESSION_EXPIRED",
    "DUEL_NOT_FOUND",
    "DUEL_EXPIRED",
    "DUEL_CLOSED",
];

const PERMIT_CODES: &[&str] = &[
    "GATHER_PERMIT_REQUIRED",
    "GATHER_PERMIT_EXPIRED",
    "MERCHANT_EXAM_REQUIRED",
    "MERCHANT_EXAM_EXPIRED",
    "COMMERCIAL_EXAM_REQUIRED",
    "EXAM_EXPIRED",
    "EXAM_REQUIRED",
];

const VERB_BUG_CODES: &[&str] = &[
    "INVALID_FILTER",
    "VALIDATION_ERROR",
    "IDEMPOTENCY_MISMATCH",
    "IDEMPOTENCY_CONFLICT",
    "EMPTY_EXCHANGE",
    "MISSING_FIELD",
];

/// Classify an HTTP status + game error code + `retry_after_sec` into [`ErrorClass`].
pub fn classify_error(status: u16, code: Option<&str>, retry_after: Option<f64>) -> ErrorClass {
    let c = code.unwrap_or("").trim().to_ascii_uppercase();
    if status == 0 || matches!(status, 500 | 502 | 503 | 504) {
        return ErrorClass::Transient;
    }
    if COOLDOWN_CODES.contains(&c.as_str()) {
        return ErrorClass::Cooldown;
    }
    if status == 429 {
        if TRANSIENT_429_CODES.contains(&c.as_str())
            && retry_after.map_or(true, |ra| ra <= MAX_TRANSIENT_WAIT_SEC)
        {
            return ErrorClass::Transient;
        }
        return ErrorClass::Cooldown;
    }
    if PRECONDITION_CODES.contains(&c.as_str())
        || c.starts_with("INSUFFICIENT_")
        || c.starts_with("NOT_ENOUGH")
    {
        return ErrorClass::Precondition;
    }
    if GONE_CODES.contains(&c.as_str()) {
        return ErrorClass::Gone;
    }
    if PERMIT_CODES.contains(&c.as_str()) {
        return ErrorClass::Permit;
    }
    if VERB_BUG_CODES.contains(&c.as_str()) || matches!(status, 404 | 405 | 409 | 422) {
        return ErrorClass::VerbBug;
    }
    ErrorClass::Other
}

/// Parsed error details extracted from either v1.2 `{"error": {...}}` or FastAPI `{"detail": ...}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub retry_after_sec: Option<f64>,
    pub class: ErrorClass,
}

/// Parse an error response body and optional `Retry-After` header.
pub fn parse_api_error(
    status: u16,
    body: &Value,
    retry_after_header: Option<&str>,
) -> ParsedApiError {
    let mut code: Option<String> = None;
    let mut msg: Option<String> = None;
    let mut retry: Option<f64> = None;

    if let Some(obj) = body.as_object() {
        if let Some(err_val) = obj.get("error") {
            if let Some(err_obj) = err_val.as_object() {
                code = err_obj
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                msg = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                retry = as_f64(err_obj.get("retry_after_sec"));
            } else if let Some(err_str) = err_val.as_str() {
                code = Some(err_str.to_string());
                msg = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
        if code.is_none() {
            if let Some(det) = obj.get("detail") {
                if let Some(det_obj) = det.as_object() {
                    code = det_obj
                        .get("code")
                        .or_else(|| det_obj.get("error_code"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    msg = det_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or(msg);
                    retry = as_f64(det_obj.get("retry_after_sec")).or(retry);
                } else if let Some(det_str) = det.as_str() {
                    msg = Some(det_str.to_string());
                    // Match leading SCREAMING_SNAKE_CASE code if present
                    let token = det_str.split_whitespace().next().unwrap_or("");
                    let token = token.trim_end_matches(':');
                    if token.len() >= 3
                        && token
                            .chars()
                            .next()
                            .map_or(false, |c| c.is_ascii_uppercase())
                        && token
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    {
                        code = Some(token.to_string());
                    }
                } else if det.is_array() {
                    code = Some("VALIDATION_ERROR".to_string());
                    let s = det.to_string();
                    msg = Some(s.chars().take(500).collect());
                }
            }
        }
        if retry.is_none() {
            retry = as_f64(obj.get("retry_after_sec"));
        }
    }

    if retry.is_none() {
        if let Some(hdr) = retry_after_header {
            retry = hdr.trim().parse::<f64>().ok();
        }
    }

    let class = classify_error(status, code.as_deref(), retry);
    let final_code = code.unwrap_or_else(|| {
        if status == 0 {
            "NETWORK".to_string()
        } else {
            format!("HTTP_{status}")
        }
    });

    ParsedApiError {
        status,
        code: final_code,
        message: msg.unwrap_or_default(),
        retry_after_sec: retry,
        class,
    }
}

fn as_f64(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    if let Some(f) = val.as_f64() {
        return f.is_finite().then_some(f);
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            return f.is_finite().then_some(f);
        }
    }
    None
}

// ============================================================================
// Upstream Circuit Breaker
// ============================================================================

/// Live state of the upstream circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open { remaining_ms: u64 },
    HalfOpen,
}

#[derive(Debug)]
struct CircuitInner {
    consecutive_failures: u32,
    open_until: Option<Instant>,
    half_open_probe_in_flight: bool,
}

/// Consecutive upstream failure circuit breaker protecting all 60+ resident workers
/// during server restarts or gateway outages without tripping on business 4xx responses.
#[derive(Debug)]
pub struct CircuitBreaker {
    failure_threshold: u32,
    open_duration: Duration,
    inner: Mutex<CircuitInner>,
}

impl CircuitBreaker {
    pub fn new(failure_threshold: u32, open_duration: Duration) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            open_duration,
            inner: Mutex::new(CircuitInner {
                consecutive_failures: 0,
                open_until: None,
                half_open_probe_in_flight: false,
            }),
        }
    }

    pub fn state(&self) -> CircuitState {
        let now = Instant::now();
        let guard = self.inner.lock();
        if let Some(until) = guard.open_until {
            if now < until {
                return CircuitState::Open {
                    remaining_ms: until.duration_since(now).as_millis() as u64,
                };
            }
            return CircuitState::HalfOpen;
        }
        CircuitState::Closed
    }

    /// Check whether a request is allowed to proceed right now.
    /// Returns `Err(remaining)` if the circuit is currently `Open` (or another `HalfOpen` probe is in flight).
    pub fn check_allow(&self) -> Result<(), Duration> {
        let now = Instant::now();
        let mut g = self.inner.lock();
        if let Some(until) = g.open_until {
            if now < until {
                return Err(until.duration_since(now));
            }
            if g.half_open_probe_in_flight {
                return Err(Duration::from_millis(200));
            }
            g.half_open_probe_in_flight = true;
        }
        Ok(())
    }

    /// Record any healthy HTTP response from upstream (2xx or structured business 4xx).
    pub fn record_healthy(&self) {
        let mut g = self.inner.lock();
        g.consecutive_failures = 0;
        g.open_until = None;
        g.half_open_probe_in_flight = false;
    }

    /// Record an upstream infrastructure failure (network error, 500/502/503/504, `SERVER_BUSY`).
    pub fn record_upstream_failure(&self) {
        let now = Instant::now();
        let mut g = self.inner.lock();
        g.consecutive_failures = g.consecutive_failures.saturating_add(1);
        let was_half_open =
            g.half_open_probe_in_flight || g.open_until.map_or(false, |until| now >= until);
        g.half_open_probe_in_flight = false;
        if was_half_open || g.consecutive_failures >= self.failure_threshold {
            g.open_until = Some(now + self.open_duration);
        }
    }

    pub fn reset(&self) {
        self.record_healthy();
    }
}

// ============================================================================
// Tiered Timeouts
// ============================================================================

/// Coarse operation class used to pick a per-request timeout tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpClass {
    /// Short polls/reads (`/status`, `/grids/...`): cheapest tier.
    Read,
    /// State-changing actions (gather, plant, craft, trade, exam submit): normal tier.
    Write,
    /// Long-running operations (skill exam start, onboarding, batch submits): generous tier.
    Long,
}

impl OpClass {
    /// Infer the tier from the HTTP method and request path.
    pub fn classify(method: &Method, path: &str) -> Self {
        // Read-only verbs are always cheap, even on boot/recovery paths such as
        // `/auth/reconnect/start`: a GET cannot trigger a long-running operation, so it
        // must not consume the generous `long` timeout tier.
        if *method == Method::GET || *method == Method::HEAD {
            return OpClass::Read;
        }
        // Match whole path segments (not raw substrings) so that e.g. `/restart` or
        // `/foobar_start` are not misclassified as long-running operations.
        let is_long = path
            .split('?')
            .next()
            .unwrap_or("")
            .split('/')
            .filter(|seg| !seg.is_empty())
            .any(|seg| {
                let seg = seg.to_ascii_lowercase();
                matches!(
                    seg.as_str(),
                    "start" | "exam" | "onboard" | "register" | "migrate"
                )
            });
        if is_long {
            OpClass::Long
        } else {
            OpClass::Write
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OpClass::Read => "read",
            OpClass::Write => "write",
            OpClass::Long => "long",
        }
    }
}

/// Per-operation-class request timeouts (connect is shared; read/write tiers separate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutTiers {
    pub connect: Duration,
    pub read: Duration,
    pub write: Duration,
    pub long: Duration,
}

impl TimeoutTiers {
    pub fn for_class(&self, class: OpClass) -> Duration {
        match class {
            OpClass::Read => self.read,
            OpClass::Write => self.write,
            OpClass::Long => self.long,
        }
    }
}

// ============================================================================
// Latency-Percentile Backpressure
// ============================================================================

/// Bounded sliding window of recent request latencies (ms) used to derive a dynamic
/// in-flight cap from a latency percentile instead of a fixed capacity.
#[derive(Debug)]
pub struct LatencyTracker {
    samples: Mutex<std::collections::VecDeque<u64>>,
    capacity: usize,
}

impl LatencyTracker {
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: Mutex::new(std::collections::VecDeque::with_capacity(capacity.max(1))),
            capacity: capacity.max(1),
        }
    }

    pub fn record(&self, latency: Duration) {
        let mut g = self.samples.lock();
        if g.len() >= self.capacity {
            g.pop_front();
        }
        g.push_back(latency.as_millis() as u64);
    }

    pub fn len(&self) -> usize {
        self.samples.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Nearest-rank percentile (`p` in `0.0..=1.0`); `None` until at least one sample exists.
    pub fn percentile(&self, p: f64) -> Option<Duration> {
        let g = self.samples.lock();
        if g.is_empty() {
            return None;
        }
        let mut sorted: Vec<u64> = g.iter().copied().collect();
        sorted.sort_unstable();
        let p = p.clamp(0.0, 1.0);
        let rank = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
        Some(Duration::from_millis(sorted[rank - 1]))
    }
}

/// Admission control for in-flight requests: allows up to
/// `clamp(p95_latency_ms * target_rps, min, max)` concurrent requests, where the window
/// empties (falling back to `max`) after `idle_after` without traffic.
#[derive(Debug)]
pub struct BackpressureLimiter {
    tracker: LatencyTracker,
    min: usize,
    max: usize,
    target_rps: f64,
    idle_after: Duration,
    last_touch_ms: Mutex<Option<Instant>>,
    in_flight: AtomicUsize,
}

impl BackpressureLimiter {
    pub fn new(min: usize, max: usize, target_rps: f64, idle_after: Duration) -> Self {
        let max = max.max(1);
        Self {
            tracker: LatencyTracker::new(256),
            min: min.clamp(1, max),
            max,
            target_rps: target_rps.max(0.0),
            idle_after,
            last_touch_ms: Mutex::new(None),
            in_flight: AtomicUsize::new(0),
        }
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Dynamic cap derived from the p95 latency of recent requests.
    pub fn current_limit(&self) -> usize {
        let stale = self
            .last_touch_ms
            .lock()
            .map_or(true, |t| t.elapsed() > self.idle_after);
        if stale || self.tracker.is_empty() {
            return self.max;
        }
        let Some(p95) = self.tracker.percentile(0.95) else {
            return self.max;
        };
        let derived = (p95.as_secs_f64() * self.target_rps).ceil() as usize;
        derived.clamp(self.min, self.max)
    }

    /// Wait (yielding) until an in-flight slot is available; returns the RAII slot.
    pub async fn acquire(&self) -> BackpressureSlot<'_> {
        loop {
            let limit = self.current_limit();
            let cur = self.in_flight.load(Ordering::Acquire);
            if cur < limit
                && self
                    .in_flight
                    .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                *self.last_touch_ms.lock() = Some(Instant::now());
                return BackpressureSlot { limiter: self };
            }
            tokio::task::yield_now().await;
        }
    }
}

/// RAII guard releasing a [`BackpressureLimiter`] slot on drop.
#[derive(Debug)]
pub struct BackpressureSlot<'a> {
    limiter: &'a BackpressureLimiter,
}

impl BackpressureSlot<'_> {
    /// Record the completed request latency (feeds the percentile window).
    pub fn record(&self, latency: Duration) {
        self.limiter.tracker.record(latency);
        *self.limiter.last_touch_ms.lock() = Some(Instant::now());
    }
}

impl Drop for BackpressureSlot<'_> {
    fn drop(&mut self) {
        self.limiter.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

// ============================================================================
// WhaleClient & Structured Responses
// ============================================================================

/// Configuration for [`WhaleClient`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub base_url: String,
    /// Fallback total timeout when no tier applies (kept for backward compatibility).
    pub timeout: Duration,
    pub connect_timeout: Duration,
    /// Per-operation-class read/write/long timeouts.
    pub tiers: TimeoutTiers,
    pub pool_max_idle_per_host: usize,
    pub max_attempts: usize,
    pub backoff_scale: f64,
    pub circuit_failure_threshold: u32,
    pub circuit_open_duration: Duration,
    /// Dynamic backpressure window bounds (min, max in-flight) and target RPS.
    pub backpressure_min: usize,
    pub backpressure_max: usize,
    pub backpressure_target_rps: f64,
    pub user_agent: String,
}

impl Default for ClientConfig {
    fn default() -> Self {
        let base_url = std::env::var("WT_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string();
        let timeout_secs = std::env::var("WT_TIMEOUT")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(30.0);
        let backoff_scale = std::env::var("WO_BACKOFF_SCALE")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(1.0);
        let env_secs = |key: &str, default: f64| -> Duration {
            Duration::from_secs_f64(
                std::env::var(key)
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(default)
                    .max(0.5),
            )
        };
        let tiers = TimeoutTiers {
            connect: env_secs("WT_CONNECT_TIMEOUT", 10.0),
            read: env_secs("WT_TIMEOUT_READ", timeout_secs.min(15.0)),
            write: env_secs("WT_TIMEOUT_WRITE", timeout_secs),
            long: env_secs("WT_TIMEOUT_LONG", timeout_secs * 2.0),
        };
        let bp_max = std::env::var("WT_BACKPRESSURE_MAX")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(64)
            .max(1);
        let bp_min = std::env::var("WT_BACKPRESSURE_MIN")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(4)
            .clamp(1, bp_max);
        let bp_rps = std::env::var("WT_BACKPRESSURE_TARGET_RPS")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(200.0)
            .max(0.0);
        Self {
            base_url,
            timeout: Duration::from_secs_f64(timeout_secs.max(0.5)),
            connect_timeout: tiers.connect,
            tiers,
            pool_max_idle_per_host: 32,
            max_attempts: 4,
            backoff_scale: backoff_scale.max(0.0),
            circuit_failure_threshold: 5,
            circuit_open_duration: Duration::from_secs(18),
            backpressure_min: bp_min,
            backpressure_max: bp_max,
            backpressure_target_rps: bp_rps,
            user_agent: format!("wt-protocol/{} (+whale-town)", env!("CARGO_PKG_VERSION")),
        }
    }
}

impl ClientConfig {
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_backoff_scale(mut self, scale: f64) -> Self {
        self.backoff_scale = scale.max(0.0);
        self
    }

    pub fn with_max_attempts(mut self, attempts: usize) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    pub fn with_circuit_breaker(mut self, threshold: u32, open_duration: Duration) -> Self {
        self.circuit_failure_threshold = threshold.max(1);
        self.circuit_open_duration = open_duration;
        self
    }
}

/// Structured API error returned by high-level `WhaleClient` methods.
/// Token values are guaranteed to be redacted before construction.
#[derive(Debug, Clone, Error, Serialize, Deserialize)]
#[error("HTTP {status} {code} [{class}]: {message}")]
pub struct WtApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub retry_after_sec: Option<f64>,
    pub class: ErrorClass,
    pub advice: &'static str,
    pub tries: usize,
    pub body: Value,
}

/// Outcome of a low-level or step-execution HTTP call (including attempt count & parsed error metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawHttpOutcome {
    pub ok: bool,
    pub status: u16,
    pub tries: usize,
    pub body: Value,
    pub error: Option<ParsedApiError>,
}

/// Shared, pooled, keep-alive HTTP/1.1 & HTTP/2 client for WhaleTown.
///
/// Cloning `WhaleClient` is `O(1)` (`Arc` + `reqwest::Client` internal `Arc`), sharing the same
/// TLS session cache, idle connection pool (`32` per host), and upstream [`CircuitBreaker`].
#[derive(Clone)]
pub struct WhaleClient {
    http: Client,
    config: Arc<ClientConfig>,
    live_base_url: Arc<RwLock<String>>,
    breaker: Arc<CircuitBreaker>,
    limiter: Arc<BackpressureLimiter>,
}

impl fmt::Debug for WhaleClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhaleClient")
            .field("base_url", &*self.live_base_url.read())
            .field("circuit", &self.breaker.state())
            .finish()
    }
}

impl WhaleClient {
    /// Build a pooled `WhaleClient` with `gzip`, HTTP/1.1 & HTTP/2 keep-alive, `pool_max_idle_per_host(32)`,
    /// and `tcp_nodelay(true)`.
    pub fn new(config: ClientConfig) -> Result<Self, reqwest::Error> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        if let Ok(ua) = HeaderValue::from_str(&config.user_agent) {
            default_headers.insert(USER_AGENT, ua);
        }

        let http = Client::builder()
            .default_headers(default_headers)
            .gzip(true)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(config.pool_max_idle_per_host)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(60))
            .connect_timeout(config.connect_timeout)
            .timeout(config.timeout)
            .build()?;

        let breaker = Arc::new(CircuitBreaker::new(
            config.circuit_failure_threshold,
            config.circuit_open_duration,
        ));

        let limiter = Arc::new(BackpressureLimiter::new(
            config.backpressure_min,
            config.backpressure_max,
            config.backpressure_target_rps,
            Duration::from_secs(30),
        ));

        let live_base_url = Arc::new(RwLock::new(config.base_url.clone()));
        Ok(Self {
            http,
            config: Arc::new(config),
            live_base_url,
            breaker,
            limiter,
        })
    }

    pub fn base_url(&self) -> String {
        self.live_base_url.read().clone()
    }

    pub fn set_base_url(&self, base_url: impl Into<String>) {
        let cleaned = base_url.into().trim().trim_end_matches('/').to_string();
        if !cleaned.is_empty() {
            *self.live_base_url.write() = cleaned;
            self.breaker.reset();
        }
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub fn circuit_state(&self) -> CircuitState {
        self.breaker.state()
    }

    pub fn reset_circuit(&self) {
        self.breaker.reset();
    }

    /// Shared latency-percentile backpressure limiter (dynamic in-flight cap).
    pub fn backpressure(&self) -> &BackpressureLimiter {
        &self.limiter
    }

    /// Compute jittered exponential backoff duration for `attempt` (`0`-indexed).
    pub fn compute_backoff_delay(&self, attempt: usize, retry_after: Option<f64>) -> Duration {
        let mut rng = rand::thread_rng();
        let base_sec = if let Some(ra) = retry_after {
            let clamped = ra.clamp(0.0, MAX_TRANSIENT_WAIT_SEC);
            let jitter: f64 = rng.gen_range(0.1..=0.6);
            clamped + jitter
        } else {
            let exp = 2_f64
                .powi(attempt.min(5) as i32)
                .min(MAX_TRANSIENT_WAIT_SEC);
            let jitter_mult: f64 = rng.gen_range(0.8..=1.25);
            exp * jitter_mult
        };
        let scaled = (base_sec * self.config.backoff_scale).max(0.0);
        Duration::from_secs_f64(scaled)
    }

    /// Execute an HTTP request with automatic jittered retries on `ErrorClass::Transient`,
    /// preserving `idempotency_key` across retries, updating the upstream `CircuitBreaker`,
    /// and scrubbing `token` from all returned error messages/payloads.
    ///
    /// Retries are only attempted for requests that are safe to replay: `GET`/`HEAD`/`OPTIONS`,
    /// or any request carrying a non-empty `Idempotency-Key`. A POST without that key (for
    /// example an onboarding call) is sent exactly once so a lost response can never duplicate
    /// a server-side side effect.
    pub async fn execute_raw(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        query: Option<&[(&str, &str)]>,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
    ) -> RawHttpOutcome {
        let max_attempts = self.config.max_attempts.max(1);
        let secret = token.unwrap_or("");
        let can_retry_safely = method == Method::GET
            || method == Method::HEAD
            || method == Method::OPTIONS
            || idempotency_key.is_some_and(|key| !key.trim().is_empty());

        // Fast-fail if upstream circuit breaker is currently Open
        if let Err(rem) = self.breaker.check_allow() {
            let wait_sec = (rem.as_secs_f64() * 10.0).round() / 10.0;
            let parsed = ParsedApiError {
                status: 503,
                code: "CIRCUIT_OPEN".to_string(),
                message: format!("上游连续故障熔断保护中（约 {wait_sec:.1}s 后探测恢复）"),
                retry_after_sec: Some(wait_sec),
                class: ErrorClass::Transient,
            };
            return RawHttpOutcome {
                ok: false,
                status: 503,
                tries: 0,
                body: json!({"error": {"code": "CIRCUIT_OPEN", "message": parsed.message, "retry_after_sec": wait_sec}}),
                error: Some(parsed),
            };
        }

        let norm_path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        let url = format!("{}{}", self.live_base_url.read(), norm_path);
        let op_class = OpClass::classify(&method, &norm_path);
        let request_timeout = self.config.tiers.for_class(op_class);

        for attempt in 0..max_attempts {
            let tries = attempt + 1;
            // Re-check before every retry: a sibling worker (or this loop's own failure) may have
            // tripped the breaker, so don't keep burning HTTP round-trips while it is Open.
            if attempt > 0 {
                if let Err(rem) = self.breaker.check_allow() {
                    let wait_sec = (rem.as_secs_f64() * 10.0).round() / 10.0;
                    let parsed = ParsedApiError {
                        status: 503,
                        code: "CIRCUIT_OPEN".to_string(),
                        message: format!(
                            "上游连续故障熔断保护中（约 {wait_sec:.1}s 后探测恢复），已停止重试"
                        ),
                        retry_after_sec: Some(wait_sec),
                        class: ErrorClass::Transient,
                    };
                    return RawHttpOutcome {
                        ok: false,
                        status: 503,
                        tries: attempt,
                        body: json!({"error": {"code": "CIRCUIT_OPEN", "message": parsed.message, "retry_after_sec": wait_sec}}),
                        error: Some(parsed),
                    };
                }
            }
            let mut req = self
                .http
                .request(method.clone(), &url)
                .timeout(request_timeout);

            if let Some(q) = query {
                if !q.is_empty() {
                    req = req.query(q);
                }
            }
            if let Some(tok) = token {
                if !tok.is_empty() {
                    if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                        req = req.header(AUTHORIZATION, hv);
                    }
                }
            }
            if let Some(idem) = idempotency_key {
                if !idem.is_empty() && method == Method::POST {
                    if let Ok(hv) = HeaderValue::from_str(idem) {
                        req = req.header("Idempotency-Key", hv);
                    }
                }
            }
            if let Some(json_body) = body {
                req = req.header(CONTENT_TYPE, "application/json").json(json_body);
            } else if method == Method::POST {
                req = req.header(CONTENT_TYPE, "application/json").body("{}");
            }

            let started = Instant::now();
            let sent = {
                let _slot = self.limiter.acquire().await;
                let out = req.send().await;
                if let Ok(ref r) = out {
                    _slot.record(started.elapsed());
                    let _ = r;
                }
                out
            };
            match sent {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_hdr = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_string);

                    let raw_bytes = match resp.bytes().await {
                        Ok(b) => b,
                        Err(read_err) => {
                            self.breaker.record_upstream_failure();
                            let safe_msg = redact_token(&read_err.to_string(), secret);
                            let parsed = ParsedApiError {
                                status: 0,
                                code: "NETWORK".to_string(),
                                message: safe_msg.clone(),
                                retry_after_sec: None,
                                class: ErrorClass::Transient,
                            };
                            if can_retry_safely && attempt + 1 < max_attempts {
                                tokio::time::sleep(self.compute_backoff_delay(attempt, None)).await;
                                continue;
                            }
                            return RawHttpOutcome {
                                ok: false,
                                status: 0,
                                tries,
                                body: json!({"error": {"code": "NETWORK", "message": safe_msg}}),
                                error: Some(parsed),
                            };
                        }
                    };

                    let raw_text = String::from_utf8_lossy(&raw_bytes);
                    let safe_text = redact_token(&raw_text, secret);
                    let json_val = parse_json_or_text(&safe_text, status);

                    if (200..300).contains(&status) {
                        self.breaker.record_healthy();
                        return RawHttpOutcome {
                            ok: true,
                            status,
                            tries,
                            body: json_val,
                            error: None,
                        };
                    }

                    let mut parsed = parse_api_error(status, &json_val, retry_hdr.as_deref());
                    parsed.message = redact_token(&parsed.message, secret);

                    // Update circuit breaker: only 5xx or `SERVER_BUSY` count as upstream outages;
                    // business 4xx (including 429 cooldowns) prove the server is alive!
                    if status >= 500 || parsed.code == "SERVER_BUSY" {
                        self.breaker.record_upstream_failure();
                    } else {
                        self.breaker.record_healthy();
                    }

                    if can_retry_safely && parsed.class.is_retryable() && attempt + 1 < max_attempts
                    {
                        let delay = self.compute_backoff_delay(attempt, parsed.retry_after_sec);
                        tokio::time::sleep(delay).await;
                        continue;
                    }

                    return RawHttpOutcome {
                        ok: false,
                        status,
                        tries,
                        body: json_val,
                        error: Some(parsed),
                    };
                }
                Err(net_err) => {
                    self.breaker.record_upstream_failure();
                    let safe_msg = redact_token(&net_err.to_string(), secret);
                    let parsed = ParsedApiError {
                        status: 0,
                        code: "NETWORK".to_string(),
                        message: safe_msg.clone(),
                        retry_after_sec: None,
                        class: ErrorClass::Transient,
                    };
                    if can_retry_safely && attempt + 1 < max_attempts {
                        let delay = self.compute_backoff_delay(attempt, None);
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return RawHttpOutcome {
                        ok: false,
                        status: 0,
                        tries,
                        body: json!({"error": {"code": "NETWORK", "message": safe_msg}}),
                        error: Some(parsed),
                    };
                }
            }
        }

        unreachable!("max_attempts is guaranteed >= 1")
    }

    /// High-level request returning `Result<Value, WtApiError>`.
    pub async fn request_json(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        query: Option<&[(&str, &str)]>,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
    ) -> Result<Value, WtApiError> {
        let outcome = self
            .execute_raw(method, path, token, query, body, idempotency_key)
            .await;
        if outcome.ok {
            return Ok(outcome.body);
        }
        let err = outcome.error.unwrap_or(ParsedApiError {
            status: outcome.status,
            code: format!("HTTP_{}", outcome.status),
            message: String::new(),
            retry_after_sec: None,
            class: ErrorClass::Other,
        });
        Err(WtApiError {
            status: err.status,
            code: err.code,
            message: err.message,
            retry_after_sec: err.retry_after_sec,
            class: err.class,
            advice: err.class.advice(),
            tries: outcome.tries,
            body: outcome.body,
        })
    }

    /// Convenience `GET` helper with Bearer token and query parameters.
    pub async fn get_json(
        &self,
        path: &str,
        token: &str,
        query: Option<&[(&str, &str)]>,
    ) -> Result<Value, WtApiError> {
        self.request_json(Method::GET, path, Some(token), query, None, None)
            .await
    }

    /// Convenience `POST` helper with Bearer token, JSON body, and optional `Idempotency-Key`.
    pub async fn post_json(
        &self,
        path: &str,
        token: &str,
        body: &Value,
        idempotency_key: Option<&str>,
    ) -> Result<Value, WtApiError> {
        self.request_json(
            Method::POST,
            path,
            Some(token),
            None,
            Some(body),
            idempotency_key,
        )
        .await
    }
}

fn parse_json_or_text(text: &str, status: u16) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return json!({"_status": status, "_empty": true});
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => v,
        Err(_) => {
            let clipped: String = text.chars().take(2000).collect();
            json!({"_status": status, "_text": clipped})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn test_redact_token_never_leaks_full_or_prefix() {
        let tok = "wt_live_9876543210abcdef_secret";
        let raw = format!("Authorization: Bearer {tok} failed, partial={}", &tok[..12]);
        let scrubbed = redact_token(&raw, tok);
        assert!(!scrubbed.contains(tok));
        assert!(!scrubbed.contains(&tok[..12]));
        assert!(scrubbed.contains("<REDACTED_TOKEN>"));
    }

    #[test]
    fn test_classify_error_covers_all_required_v15_codes() {
        assert_eq!(
            classify_error(0, Some("NETWORK"), None),
            ErrorClass::Transient
        );
        assert_eq!(classify_error(502, None, None), ErrorClass::Transient);
        assert_eq!(
            classify_error(429, Some("RATE_LIMITED"), Some(15.0)),
            ErrorClass::Transient
        );
        // 429 with retry_after > 30s must NOT be Transient
        assert_eq!(
            classify_error(429, Some("RATE_LIMITED"), Some(45.0)),
            ErrorClass::Cooldown
        );
        // Business cooldowns must NEVER be Transient even if retry_after <= 30s
        assert_eq!(
            classify_error(429, Some("SLEEP_LOCKED"), Some(5.0)),
            ErrorClass::Cooldown
        );
        assert_eq!(
            classify_error(429, Some("GATHER_COOLDOWN"), Some(8.0)),
            ErrorClass::Cooldown
        );
        assert_eq!(
            classify_error(429, Some("MOVE_COOLDOWN_LOW_HUNGER"), Some(20.0)),
            ErrorClass::Cooldown
        );

        // Required explicit error codes from specification
        assert_eq!(
            classify_error(400, Some("WRONG_RECONNECT_ANSWER"), None),
            ErrorClass::Precondition
        );
        assert_eq!(
            classify_error(409, Some("VEHICLE_BLOCKED_BY_TOLL"), None),
            ErrorClass::Precondition
        );
        assert_eq!(
            classify_error(409, Some("INSUFFICIENT_WAREHOUSE_STOCK"), None),
            ErrorClass::Precondition
        );
        assert_eq!(
            classify_error(410, Some("CHALLENGE_EXPIRED"), None),
            ErrorClass::Gone
        );
        assert_eq!(
            classify_error(403, Some("GATHER_PERMIT_EXPIRED"), None),
            ErrorClass::Permit
        );
        assert_eq!(
            classify_error(422, Some("VALIDATION_ERROR"), None),
            ErrorClass::VerbBug
        );
    }

    #[tokio::test]
    async fn test_whale_client_transient_retry_idempotency_and_gzip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_conn = hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    loop {
                        let Ok(n) = sock.read(&mut buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        let req_str = String::from_utf8_lossy(&buf[..n]);
                        let req_lower = req_str.to_ascii_lowercase();
                        assert!(
                            req_lower.contains("idempotency-key: wo-test/1"),
                            "missing Idempotency-Key header: {req_str}"
                        );
                        let call_no = hits_conn.fetch_add(1, Ordering::SeqCst) + 1;
                        if call_no == 1 {
                            let body = r#"{"error":{"code":"SERVER_BUSY","message":"busy","retry_after_sec":0.01}}"#;
                            let resp = format!(
                                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            sock.write_all(resp.as_bytes()).await.unwrap();
                        } else {
                            // Return gzip-compressed 200 JSON over the SAME keep-alive TCP socket!
                            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
                            enc.write_all(br#"{"status":"OK","gained":15}"#).unwrap();
                            let gz = enc.finish().unwrap();
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                gz.len()
                            );
                            sock.write_all(header.as_bytes()).await.unwrap();
                            sock.write_all(&gz).await.unwrap();
                        }
                    }
                });
            }
        });

        let cfg = ClientConfig::default()
            .with_base_url(format!("http://{addr}"))
            .with_backoff_scale(0.01)
            .with_max_attempts(4);
        let client = WhaleClient::new(cfg).unwrap();

        let res = client
            .post_json(
                "/gather",
                "wt_secret_tok_123456",
                &json!({}),
                Some("wo-test/1"),
            )
            .await
            .unwrap();
        assert_eq!(res["gained"], json!(15));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_whale_client_never_retries_post_without_idempotency_key() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_conn = hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    hits_conn.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"error":{"code":"SERVER_BUSY","message":"busy","retry_after_sec":0.01}}"#;
                    let resp = format!(
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let cfg = ClientConfig::default()
            .with_base_url(format!("http://{addr}"))
            .with_backoff_scale(0.001)
            .with_max_attempts(4);
        let client = WhaleClient::new(cfg).unwrap();

        let err = client
            .post_json(
                "/onboarding/register",
                "wt_onboarding_token_123",
                &json!({"nickname": "test"}),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.class, ErrorClass::Transient);
        assert_eq!(
            err.tries, 1,
            "a POST without Idempotency-Key must not be replayed"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_whale_client_never_retries_sleep_locked_or_gather_cooldown_and_redacts_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let secret = "wt_super_secret_token_abcdef999";

        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let body = format!(
                r#"{{"error":{{"code":"SLEEP_LOCKED","message":"echo {secret}","retry_after_sec":5}}}}"#
            );
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let cfg = ClientConfig::default()
            .with_base_url(format!("http://{addr}"))
            .with_backoff_scale(0.001)
            .with_max_attempts(4);
        let client = WhaleClient::new(cfg).unwrap();

        let err = client
            .post_json("/auth/online", secret, &json!({}), None)
            .await
            .unwrap_err();
        assert_eq!(err.class, ErrorClass::Cooldown);
        assert_eq!(err.code, "SLEEP_LOCKED");
        assert_eq!(err.tries, 1, "must NEVER retry business cooldown!");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!err.message.contains(secret));
        assert!(err.message.contains("<REDACTED_TOKEN>"));
    }

    #[tokio::test]
    async fn test_open_circuit_short_circuits_retries_mid_loop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_conn = hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    hits_conn.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"error":{"code":"SERVER_BUSY","message":"busy","retry_after_sec":0.01}}"#;
                    let resp = format!(
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Threshold 1: the first 503 opens the breaker, so the retry loop must stop immediately.
        let cfg = ClientConfig::default()
            .with_base_url(format!("http://{addr}"))
            .with_backoff_scale(0.001)
            .with_max_attempts(4)
            .with_circuit_breaker(1, Duration::from_secs(30));
        let client = WhaleClient::new(cfg).unwrap();

        let err = client
            .post_json("/gather", "wt_secret_tok_123456", &json!({}), Some("wo-cb/1"))
            .await
            .unwrap_err();
        assert_eq!(err.class, ErrorClass::Transient);
        assert_eq!(
            err.tries, 1,
            "an Open circuit must short-circuit the retry loop"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "no extra HTTP round-trip once the circuit is Open"
        );
        assert!(matches!(
            client.circuit_state(),
            CircuitState::Open { .. }
        ));
    }

    #[test]
    fn test_circuit_breaker_trips_and_recovers() {
        let cb = CircuitBreaker::new(3, Duration::from_millis(40));
        assert_eq!(cb.state(), CircuitState::Closed);

        cb.record_upstream_failure();
        cb.record_upstream_failure();
        assert_eq!(cb.state(), CircuitState::Closed);

        cb.record_upstream_failure();
        assert!(matches!(cb.state(), CircuitState::Open { .. }));
        assert!(cb.check_allow().is_err());

        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        assert!(cb.check_allow().is_ok());
        // Second concurrent request while probe is in flight is held back
        assert!(cb.check_allow().is_err());

        cb.record_healthy();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.check_allow().is_ok());
    }

    #[test]
    fn test_op_class_picks_tier_from_method_and_path() {
        assert_eq!(OpClass::classify(&Method::GET, "/status"), OpClass::Read);
        assert_eq!(OpClass::classify(&Method::POST, "/gather"), OpClass::Write);
        assert_eq!(
            OpClass::classify(&Method::POST, "/skills/learn/start"),
            OpClass::Long
        );
        // Real verb paths (`crates/wt-protocol/src/verbs.rs`) stay Long.
        for path in [
            "/auth/reconnect/start",
            "/expedition/start",
            "/gather/batch/start",
            "/gather/start",
            "/merchant/exam/start",
            "/merchant/exam/verify",
            "/skills/learn/start",
        ] {
            assert_eq!(OpClass::classify(&Method::POST, path), OpClass::Long, "{path}");
        }
        // Read-only verbs never take the Long tier, even on `start`-ish paths used by
        // boot/recovery polling.
        for path in ["/auth/reconnect/start", "/merchant/exam/start", "/status"] {
            assert_eq!(OpClass::classify(&Method::GET, path), OpClass::Read, "{path}");
            assert_eq!(OpClass::classify(&Method::HEAD, path), OpClass::Read, "{path}");
        }
        // Substring-only matches must NOT be classified as Long.
        // (`/gather/batch/submit` and `/skills/learn/submit` were already `Write` before.)
        for path in [
            "/restart",
            "/foobar_start",
            "/examine",
            "/gather/batch/submit",
            "/skills/learn/submit",
            "/gather",
            "/status",
        ] {
            assert_eq!(
                OpClass::classify(&Method::POST, path),
                OpClass::Write,
                "{path}"
            );
        }
        let tiers = TimeoutTiers {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(10),
            write: Duration::from_secs(20),
            long: Duration::from_secs(40),
        };
        assert_eq!(tiers.for_class(OpClass::Read), Duration::from_secs(10));
        assert_eq!(tiers.for_class(OpClass::Write), Duration::from_secs(20));
        assert_eq!(tiers.for_class(OpClass::Long), Duration::from_secs(40));
    }

    #[test]
    fn test_latency_tracker_percentile_nearest_rank() {
        let t = LatencyTracker::new(4);
        assert!(t.percentile(0.95).is_none());
        for ms in [10u64, 20, 30, 40, 50] {
            t.record(Duration::from_millis(ms));
        }
        // Window capacity 4 keeps the newest samples: 20,30,40,50.
        assert_eq!(t.len(), 4);
        assert_eq!(t.percentile(0.5), Some(Duration::from_millis(30)));
        assert_eq!(t.percentile(0.95), Some(Duration::from_millis(50)));
        assert_eq!(t.percentile(1.0), Some(Duration::from_millis(50)));
    }

    #[tokio::test]
    async fn test_backpressure_limit_derives_from_p95_latency() {
        let lim = BackpressureLimiter::new(2, 16, 100.0, Duration::from_secs(30));
        // No samples yet -> falls back to the static max.
        assert_eq!(lim.current_limit(), 16);
        {
            let slot = lim.acquire().await;
            slot.record(Duration::from_millis(20));
        }
        // 0.020s * 100 rps = 2 in-flight, clamped to [2, 16].
        assert_eq!(lim.current_limit(), 2);
        assert_eq!(lim.in_flight(), 0);
        {
            let slot = lim.acquire().await;
            slot.record(Duration::from_millis(200));
        }
        // 0.200s * 100 rps = 20 -> clamped down to max 16.
        assert_eq!(lim.current_limit(), 16);
        // Idle expiry collapses back to max.
        let idle = BackpressureLimiter::new(1, 8, 100.0, Duration::from_millis(0));
        {
            let slot = idle.acquire().await;
            slot.record(Duration::from_millis(500));
        }
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(idle.current_limit(), 8);
    }

    #[tokio::test]
    async fn test_backpressure_slot_released_on_drop() {
        let lim = BackpressureLimiter::new(1, 1, 1000.0, Duration::from_secs(30));
        let first = lim.acquire().await;
        assert_eq!(lim.in_flight(), 1);
        drop(first);
        assert_eq!(lim.in_flight(), 0);
        let second = lim.acquire().await;
        assert_eq!(lim.in_flight(), 1);
        drop(second);
    }
}
