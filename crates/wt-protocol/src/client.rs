//! High-performance pooled HTTP client (`WhaleClient`), error classifier, jittered retry,
//! upstream circuit breaker, and token redactor.

use parking_lot::{Mutex, RwLock};
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Default WhaleTown server base URL.
pub const DEFAULT_BASE_URL: &str = "https://whaletown.gerdor.top";

/// Maximum `retry_after_sec` eligible for automatic transient retry (`30.0` seconds).
pub const MAX_TRANSIENT_WAIT_SEC: f64 = 30.0;

/// Maximum declared `Content-Length` (bytes) accepted for a response body. Larger bodies are
/// rejected as back-pressure *before* being read, so an oversized (or adversarial) error body
/// never gets fully buffered, UTF-8 decoded, redacted, and JSON-parsed.
pub const MAX_RESPONSE_BODY_BYTES: u64 = 4 * 1024 * 1024;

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
        let was_half_open = g.half_open_probe_in_flight
            || g.open_until.map_or(false, |until| now >= until);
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
// WhaleClient & Structured Responses
// ============================================================================

/// Configuration for [`WhaleClient`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub base_url: String,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub pool_max_idle_per_host: usize,
    pub max_attempts: usize,
    pub backoff_scale: f64,
    pub circuit_failure_threshold: u32,
    pub circuit_open_duration: Duration,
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
        Self {
            base_url,
            timeout: Duration::from_secs_f64(timeout_secs.max(0.5)),
            connect_timeout: Duration::from_secs(10),
            pool_max_idle_per_host: 32,
            max_attempts: 4,
            backoff_scale: backoff_scale.max(0.0),
            circuit_failure_threshold: 5,
            circuit_open_duration: Duration::from_secs(18),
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
    pub fn new(config: ClientConfig) -> anyhow::Result<Self> {
        let mut default_headers = HeaderMap::new();
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        // An invalid UA is a config error: surface it now instead of silently
        // sending requests with the default UA and retrying.
        let ua = HeaderValue::from_str(&config.user_agent)
            .map_err(|e| anyhow::anyhow!("invalid user_agent {:?}: {e}", config.user_agent))?;
        default_headers.insert(USER_AGENT, ua);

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

        let live_base_url = Arc::new(RwLock::new(config.base_url.clone()));
        Ok(Self {
            http,
            config: Arc::new(config),
            live_base_url,
            breaker,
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

    /// Compute jittered exponential backoff duration for `attempt` (`0`-indexed).
    pub fn compute_backoff_delay(&self, attempt: usize, retry_after: Option<f64>) -> Duration {
        let mut rng = rand::thread_rng();
        let base_sec = if let Some(ra) = retry_after {
            let clamped = ra.clamp(0.0, MAX_TRANSIENT_WAIT_SEC);
            let jitter: f64 = rng.gen_range(0.1..=0.6);
            clamped + jitter
        } else {
            let exp = 2_f64.powi(attempt.min(5) as i32).min(MAX_TRANSIENT_WAIT_SEC);
            let jitter_mult: f64 = rng.gen_range(0.8..=1.25);
            exp * jitter_mult
        };
        let scaled = (base_sec * self.config.backoff_scale).max(0.0);
        Duration::from_secs_f64(scaled)
    }

    /// Execute an HTTP request with automatic jittered retries on `ErrorClass::Transient`,
    /// preserving `idempotency_key` across retries, updating the upstream `CircuitBreaker`,
    /// and scrubbing `token` from all returned error messages/payloads.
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
        // A `POST` without an `Idempotency-Key` has no server-side dedup guarantee: replaying it
        // after an ambiguous failure (5xx / network error) could double-apply side effects.
        let replay_safe = method != Method::POST
            || idempotency_key.is_some_and(|k| !k.trim().is_empty());
        let max_attempts = if replay_safe { max_attempts } else { 1 };
        let secret = token.unwrap_or("");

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

        for attempt in 0..max_attempts {
            let tries = attempt + 1;
            // Read the live base URL per attempt and release the guard immediately,
            // so a base-URL update is never blocked by an in-flight request.
            let url = format!("{}{}", self.live_base_url.read(), norm_path);
            let mut req = self.http.request(method.clone(), &url);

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
                req = req
                    .header(CONTENT_TYPE, "application/json")
                    .body("{}");
            }

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_hdr = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_string);

                    // Back-pressure: reject an oversized body by its declared Content-Length
                    // *before* buffering it, so we never `to_string()` / clip a huge error body.
                    let declared_len = resp
                        .headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|h| h.to_str().ok());
                    if let Some(parsed) =
                        reject_oversized_body(declared_len, MAX_RESPONSE_BODY_BYTES, status)
                    {
                        self.breaker.record_upstream_failure();
                        return RawHttpOutcome {
                            ok: false,
                            status,
                            tries,
                            body: json!({
                                "error": {
                                    "code": parsed.code,
                                    "message": parsed.message,
                                }
                            }),
                            error: Some(parsed),
                        };
                    }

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
                            if attempt + 1 < max_attempts {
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

                    // Hard cap on the *actual* body: `Content-Length` is advisory and chunked
                    // responses omit it, so re-check the buffered size before parsing.
                    if raw_bytes.len() as u64 > MAX_RESPONSE_BODY_BYTES {
                        self.breaker.record_upstream_failure();
                        let parsed = ParsedApiError {
                            status,
                            code: "RESPONSE_TOO_LARGE".to_string(),
                            message: format!(
                                "响应体实际长度 {} 超过上限 {MAX_RESPONSE_BODY_BYTES}，已拒绝解析",
                                raw_bytes.len()
                            ),
                            retry_after_sec: None,
                            class: ErrorClass::Transient,
                        };
                        return RawHttpOutcome {
                            ok: false,
                            status,
                            tries,
                            body: json!({
                                "error": {
                                    "code": parsed.code,
                                    "message": parsed.message,
                                }
                            }),
                            error: Some(parsed),
                        };
                    }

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

                    let mut parsed =
                        parse_api_error(status, &json_val, retry_hdr.as_deref());
                    parsed.message = redact_token(&parsed.message, secret);

                    // Update circuit breaker: only 5xx or `SERVER_BUSY` count as upstream outages;
                    // business 4xx (including 429 cooldowns) prove the server is alive!
                    if status >= 500 || parsed.code == "SERVER_BUSY" {
                        self.breaker.record_upstream_failure();
                    } else {
                        self.breaker.record_healthy();
                    }

                    if parsed.class.is_retryable() && attempt + 1 < max_attempts {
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
                    if attempt + 1 < max_attempts {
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

/// Back-pressure guard: if the response advertises a `Content-Length` above `limit`, return a
/// synthetic `RESPONSE_TOO_LARGE` error so the caller skips reading/parsing the body entirely.
///
/// `Content-Length` is advisory (chunked or gzip'd responses may omit it); when it is absent or
/// unparseable this returns `None` and the body is read normally.
fn reject_oversized_body(
    content_length: Option<&str>,
    limit: u64,
    status: u16,
) -> Option<ParsedApiError> {
    let declared = content_length?.trim().parse::<u64>().ok()?;
    if declared <= limit {
        return None;
    }
    Some(ParsedApiError {
        status,
        code: "RESPONSE_TOO_LARGE".to_string(),
        message: format!(
            "响应体 Content-Length {declared} 超过上限 {limit}，已背压拒绝读取"
        ),
        retry_after_sec: None,
        class: ErrorClass::Transient,
    })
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
        let raw = format!(
            "Authorization: Bearer {tok} failed, partial={}",
            &tok[..12]
        );
        let scrubbed = redact_token(&raw, tok);
        assert!(!scrubbed.contains(tok));
        assert!(!scrubbed.contains(&tok[..12]));
        assert!(scrubbed.contains("<REDACTED_TOKEN>"));
    }

    #[test]
    fn test_reject_oversized_body_only_when_declared_too_large() {
        // Declared over the limit -> back-pressure error, no body read.
        let err = reject_oversized_body(Some("999999999"), 1024, 500).expect("should reject");
        assert_eq!(err.code, "RESPONSE_TOO_LARGE");
        assert_eq!(err.status, 500);
        assert!(err.class.is_retryable());

        // At or under the limit -> read normally.
        assert!(reject_oversized_body(Some("1024"), 1024, 500).is_none());
        assert!(reject_oversized_body(Some("12"), 1024, 500).is_none());

        // Missing / non-numeric Content-Length (chunked, gzip) -> cannot judge, read normally.
        assert!(reject_oversized_body(None, 1024, 500).is_none());
        assert!(reject_oversized_body(Some(""), 1024, 500).is_none());
        assert!(reject_oversized_body(Some("not-a-number"), 1024, 500).is_none());
    }

    #[test]
    fn test_classify_error_covers_all_required_v15_codes() {
        assert_eq!(classify_error(0, Some("NETWORK"), None), ErrorClass::Transient);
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
            .post_json("/gather", "wt_secret_tok_123456", &json!({}), Some("wo-test/1"))
            .await
            .unwrap();
        assert_eq!(res["gained"], json!(15));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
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

    /// A `POST` without an `Idempotency-Key` has no server-side dedup guarantee, so even a
    /// retryable `503` must be sent exactly once: replaying it could double-apply side effects.
    #[tokio::test]
    async fn test_whale_client_post_without_idempotency_key_never_replays() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let saw_idem = Arc::new(AtomicUsize::new(0));
        let saw_idem_srv = saw_idem.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_conn = hits_srv.clone();
                let idem_conn = saw_idem_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    loop {
                        let Ok(n) = sock.read(&mut buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        if String::from_utf8_lossy(&buf[..n])
                            .to_ascii_lowercase()
                            .contains("idempotency-key:")
                        {
                            idem_conn.fetch_add(1, Ordering::SeqCst);
                        }
                        hits_conn.fetch_add(1, Ordering::SeqCst);
                        // Always retryable: if the client replayed, it would loop here.
                        let body = r#"{"error":{"code":"SERVER_BUSY","message":"busy","retry_after_sec":0.01}}"#;
                        let resp = format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    }
                });
            }
        });

        let cfg = ClientConfig::default()
            .with_base_url(format!("http://{addr}"))
            .with_backoff_scale(0.01)
            .with_max_attempts(4);
        let client = WhaleClient::new(cfg).unwrap();

        let outcome = client
            .execute_raw(Method::POST, "/gather", Some("tok"), None, Some(&json!({})), None)
            .await;
        assert!(!outcome.ok);
        assert_eq!(outcome.status, 503);
        assert_eq!(outcome.tries, 1, "POST without Idempotency-Key must not retry");
        assert_eq!(saw_idem.load(Ordering::SeqCst), 0, "no Idempotency-Key sent");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "request must be sent exactly once");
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
}
