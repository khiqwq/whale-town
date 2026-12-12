//! Pooled async OpenAI-compatible `/chat/completions` client (`LlmClient`).
//!
//! Supports DeepSeek / OpenAI / vLLM / Ollama / Magpie gateway (`X-Magpie-Session`),
//! `reasoning_effort` auto-fallback on 400/422, prompt-cache token accounting, and transient retries.

use parking_lot::Mutex;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error, Clone)]
#[error("{0}")]
pub struct LlmError(pub String);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub calls: u64,
    pub cache_hit: u64,
    pub cache_miss: u64,
}

impl LlmUsage {
    /// Saturating accumulation: a long-lived process retrying forever must not
    /// wrap the counters around (u64 overflow would silently reset totals).
    pub fn add_assign(&mut self, other: &Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self.completion_tokens.saturating_add(other.completion_tokens);
        self.calls = self.calls.saturating_add(other.calls);
        self.cache_hit = self.cache_hit.saturating_add(other.cache_hit);
        self.cache_miss = self.cache_miss.saturating_add(other.cache_miss);
    }

    pub fn to_json(&self) -> Value {
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "calls": self.calls,
            "cache_hit": self.cache_hit,
            "cache_miss": self.cache_miss,
        })
    }
}

/// Preferred reasoning setting for latency/token-sensitive calls: no hidden reasoning
/// tokens, so the model can finish with `finish_reason=stop` inside the token budget.
pub const EFFORT_NONE: &str = "none";

/// Normalize a configured effort value. Empty/`default` means "let the provider decide";
/// `off`/`disabled` are accepted as aliases for [`EFFORT_NONE`].
pub fn normalize_effort(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().to_ascii_lowercase();
    if s.is_empty() || s == "default" {
        return None;
    }
    if s == "off" || s == "disabled" {
        return Some(EFFORT_NONE.to_string());
    }
    Some(s)
}

/// Per-request timeout for a single `/chat/completions` call. The client-level timeout
/// covers the whole request including body download; this guards a single attempt.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

/// Transient-retry budget (429/5xx and transport errors).
pub const MAX_TRANSIENT_RETRIES: usize = 2;

/// Full-jitter exponential backoff for transient retries: uniform in `[0, min(cap, base*2^n)]`.
/// Jitter keeps a fleet of clients from retrying in lockstep after a shared timeout.
pub fn transient_backoff(attempt: usize) -> Duration {
    let exp = (1u64 << attempt.min(16)).min(32);
    let cap_ms = (500u64 * exp).min(15_000);
    let ms = if cap_ms == 0 {
        0
    } else {
        rand::random::<u64>() % cap_ms
    };
    Duration::from_millis(ms)
}

fn msg_content_empty(msg: &Map<String, Value>) -> bool {
    msg.get("content")
        .and_then(Value::as_str)
        .map_or(true, |s| s.trim().is_empty())
}

fn msg_has_tool_calls(msg: &Map<String, Value>) -> bool {
    msg.get("tool_calls")
        .and_then(Value::as_array)
        .map_or(false, |a| !a.is_empty())
}

#[derive(Clone)]
pub struct LlmClient {
    http: Client,
    pub base_url: String,
    pub model: String,
    key: String,
    pub temperature: f64,
    pub max_tokens: u64,
    pub effort: Option<String>,
    pub via: String,
    usage: Arc<Mutex<LlmUsage>>,
    effort_unsupported: Arc<AtomicBool>,
}

impl std::fmt::Debug for LlmClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("configured", &self.is_configured())
            .field("via", &self.via)
            .finish()
    }
}

impl LlmClient {
    pub fn from_config(cfg: &Value) -> Self {
        let obj = cfg.as_object();
        let base_url = obj
            .and_then(|o| o.get("base_url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        let model = obj
            .and_then(|o| o.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let key = obj
            .and_then(|o| o.get("api_key"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let temperature = obj
            .and_then(|o| o.get("temperature"))
            .and_then(Value::as_f64)
            .unwrap_or(0.2);
        let max_tokens = obj
            .and_then(|o| o.get("max_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(8000);
        let effort = normalize_effort(
            obj.and_then(|o| o.get("reasoning_effort"))
                .and_then(Value::as_str),
        );
        let timeout_sec = obj
            .and_then(|o| o.get("timeout_sec"))
            .and_then(Value::as_f64)
            .unwrap_or(180.0)
            .max(5.0);
        let ua = obj
            .and_then(|o| o.get("user_agent"))
            .and_then(Value::as_str)
            .unwrap_or("mingyue/2.0 (OpenAI-compatible client)");
        let via = obj
            .and_then(|o| o.get("via"))
            .and_then(Value::as_str)
            .unwrap_or("direct")
            .to_string();

        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Ok(hv) = HeaderValue::from_str(ua) {
            headers.insert(USER_AGENT, hv);
        }

        let http = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs_f64(timeout_sec))
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(16)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            http,
            base_url,
            model,
            key,
            temperature,
            max_tokens,
            effort,
            via,
            usage: Arc::new(Mutex::new(LlmUsage::default())),
            effort_unsupported: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_model(&self, model: &str) -> Self {
        let mut cloned = self.clone();
        cloned.model = model.to_string();
        cloned.usage = Arc::new(Mutex::new(LlmUsage::default()));
        cloned.effort_unsupported = Arc::new(AtomicBool::new(false));
        cloned
    }

    #[inline]
    pub fn is_configured(&self) -> bool {
        !self.base_url.is_empty() && !self.model.is_empty() && !self.key.is_empty()
    }

    pub fn usage(&self) -> LlmUsage {
        self.usage.lock().clone()
    }

    pub async fn chat(
        &self,
        messages: &[Value],
        tools: &[Value],
        tool_choice: Option<&str>,
        effort_override: Option<&str>,
        session: Option<&str>,
    ) -> Result<(Map<String, Value>, LlmUsage), LlmError> {
        if !self.is_configured() {
            return Err(LlmError("LLM 未配置 api_key 或 base_url".to_string()));
        }

        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": self.temperature,
            "max_tokens": self.max_tokens,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools.to_vec());
            body["tool_choice"] = json!(tool_choice.unwrap_or("auto"));
        }

        let eff = effort_override.or(self.effort.as_deref());
        if let Some(e) = eff {
            if !self.effort_unsupported.load(Ordering::Acquire) {
                body["reasoning_effort"] = json!(e);
            }
        }

        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0usize;
        let mut effort_retry_used = false;

        loop {
            let mut req = self
                .http
                .post(&url)
                .header(AUTHORIZATION, format!("Bearer {}", self.key))
                .timeout(REQUEST_TIMEOUT);

            if let Some(sess_name) = session {
                if self.via.starts_with("magpie") {
                    if let Ok(hv) = HeaderValue::from_bytes(sess_name.as_bytes()) {
                        req = req.header("X-Magpie-Session", hv);
                    }
                }
            }

            match req.json(&body).send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let raw = resp.text().await.unwrap_or_default();
                    if (200..300).contains(&status) {
                        let out: Value = serde_json::from_str(&raw)
                            .map_err(|e| LlmError(format!("JSON 解析失败: {e}")))?;
                        let u = out.get("usage").and_then(Value::as_object);
                        let pt = u
                            .and_then(|o| o.get("prompt_tokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ct = u
                            .and_then(|o| o.get("completion_tokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let hit = u
                            .and_then(|o| o.get("prompt_cache_hit_tokens"))
                            .or_else(|| {
                                u.and_then(|o| o.get("prompt_tokens_details"))
                                    .and_then(Value::as_object)
                                    .and_then(|d| d.get("cached_tokens"))
                            })
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let miss = u
                            .and_then(|o| o.get("prompt_cache_miss_tokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or_else(|| pt.saturating_sub(hit));

                        let choice = out
                            .get("choices")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(Value::as_object)
                            .ok_or_else(|| LlmError("响应缺少 choices[0]".to_string()))?;
                        let mut msg = choice
                            .get("message")
                            .and_then(Value::as_object)
                            .cloned()
                            .ok_or_else(|| LlmError("响应缺少 message".to_string()))?;
                        let finish = choice
                            .get("finish_reason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !finish.is_empty() {
                            msg.insert("_finish".into(), json!(finish));
                        }

                        let empty = msg_content_empty(&msg);
                        let has_tools = msg_has_tool_calls(&msg);

                        let call_usage = LlmUsage {
                            prompt_tokens: pt,
                            completion_tokens: ct,
                            calls: 1,
                            cache_hit: hit,
                            cache_miss: miss,
                        };
                        self.usage.lock().add_assign(&call_usage);

                        // A `length` finish with no visible content means reasoning consumed
                        // the budget. Drop `reasoning_effort` once, outside the 429/5xx budget.
                        if finish == "length"
                            && empty
                            && !has_tools
                            && !effort_retry_used
                            && body.get("reasoning_effort").is_some()
                        {
                            effort_retry_used = true;
                            if let Some(bo) = body.as_object_mut() {
                                bo.remove("reasoning_effort");
                            }
                            self.effort_unsupported.store(true, Ordering::Release);
                            continue;
                        }
                        return Ok((msg, call_usage));
                    }

                    let clipped: String = raw.chars().take(400).collect();
                    let last = format!("HTTP {status} {clipped}");
                    if matches!(status, 400 | 422)
                        && body.get("reasoning_effort").is_some()
                        && raw.to_ascii_lowercase().contains("reasoning")
                    {
                        if let Some(bo) = body.as_object_mut() {
                            bo.remove("reasoning_effort");
                        }
                        self.effort_unsupported.store(true, Ordering::Release);
                        continue;
                    }
                    if matches!(status, 429 | 500 | 502 | 503 | 504) && attempt < MAX_TRANSIENT_RETRIES
                    {
                        tokio::time::sleep(transient_backoff(attempt)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(LlmError(last));
                }
                Err(e) => {
                    let last = e.to_string();
                    if attempt < MAX_TRANSIENT_RETRIES {
                        tokio::time::sleep(transient_backoff(attempt)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(LlmError(last));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_backoff_is_bounded_and_jittered() {
        // Bounds: attempt 0 -> [0,500ms), attempt 1 -> [0,1s), large -> capped at 15s.
        assert!(transient_backoff(0) < Duration::from_millis(500));
        assert!(transient_backoff(1) < Duration::from_millis(1000));
        assert!(transient_backoff(99) < Duration::from_millis(15_000));
        // Jitter: not a constant.
        let seen: std::collections::HashSet<u128> =
            (0..32).map(|_| transient_backoff(3).as_millis()).collect();
        assert!(seen.len() > 1, "backoff should be jittered");
    }

    #[test]
    fn normalize_effort_trims_and_lowercases() {
        assert_eq!(normalize_effort(Some(" HIGH ")).as_deref(), Some("high"));
        assert_eq!(normalize_effort(Some("none")).as_deref(), Some("none"));
        assert_eq!(normalize_effort(Some("Medium")).as_deref(), Some("medium"));
    }

    #[test]
    fn normalize_effort_defaults_and_aliases() {
        assert_eq!(normalize_effort(None), None);
        assert_eq!(normalize_effort(Some("")), None);
        assert_eq!(normalize_effort(Some("   ")), None);
        assert_eq!(normalize_effort(Some("default")), None);
        assert_eq!(normalize_effort(Some(" DEFAULT ")), None);
        assert_eq!(normalize_effort(Some("off")).as_deref(), Some("none"));
        assert_eq!(normalize_effort(Some("Disabled")).as_deref(), Some("none"));
    }

    #[test]
    fn fatal_business_error_returns_immediately() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits2 = hits.clone();
            tokio::spawn(async move {
                loop {
                    let (mut sock, _) = match listener.accept().await {
                        Ok(v) => v,
                        Err(_) => return,
                    };
                    hits2.fetch_add(1, Ordering::SeqCst);
                    let mut buf = [0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"error":{"code":"INVALID_TOKEN","message":"bad key"}}"#;
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            });
            let cfg = json!({
                "base_url": format!("http://{addr}"),
                "model": "m",
                "api_key": "k",
                "reasoning_effort": "none",
            });
            let client = LlmClient::from_config(&cfg);
            let err = client
                .chat(&[json!({"role": "user", "content": "hi"})], &[], None, None, None)
                .await
                .expect_err("401 must be an error");
            assert!(err.0.contains("401"), "err must carry status: {}", err.0);
            assert!(
                err.0.contains("bad key"),
                "401 message must be passed through, not swallowed by retry: {}",
                err.0
            );
            assert_eq!(hits.load(Ordering::SeqCst), 1, "401 must not be retried");
        });
    }

    #[test]
    fn empty_content_detection_keeps_tool_calls_usable() {
        let mut msg = Map::new();
        msg.insert("content".into(), json!("  "));
        assert!(msg_content_empty(&msg));
        assert!(!msg_has_tool_calls(&msg));

        msg.insert("tool_calls".into(), json!([{"id": "c1"}]));
        assert!(msg_has_tool_calls(&msg));

        msg.insert("content".into(), json!("done"));
        assert!(!msg_content_empty(&msg));
    }
}
