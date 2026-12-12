//! Pooled async OpenAI-compatible `/chat/completions` client (`LlmClient`).
//!
//! Supports DeepSeek / OpenAI / vLLM / Ollama / Magpie gateway (`X-Magpie-Session`),
//! a hard `reasoning_effort: "none"` on every request (see [`DEFAULT_REASONING_EFFORT`]),
//! prompt-cache token accounting, one empty-`length` retry, and transient retries.

use parking_lot::Mutex;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Semaphore;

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
    /// Hidden reasoning tokens reported in `usage.completion_tokens_details.reasoning_tokens`.
    /// These are the tokens that make a turn "empty but expensive" when effort is on.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Number of responses whose `finish_reason == "length"` (truncated / budget exhausted).
    #[serde(default)]
    pub length_finish: u64,
}

impl LlmUsage {
    pub fn add_assign(&mut self, other: &Self) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.calls += other.calls;
        self.cache_hit += other.cache_hit;
        self.cache_miss += other.cache_miss;
        self.reasoning_tokens += other.reasoning_tokens;
        self.length_finish += other.length_finish;
    }

    pub fn to_json(&self) -> Value {
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "calls": self.calls,
            "cache_hit": self.cache_hit,
            "cache_miss": self.cache_miss,
            "reasoning_tokens": self.reasoning_tokens,
            "length_finish": self.length_finish,
        })
    }
}

/// Default `reasoning_effort` on the wire.
///
/// The CodeFlow `deepseek-ai/DeepSeek-V4.1-Flash` route spends the *entire* `max_tokens`
/// on hidden reasoning when effort is omitted or anything other than `"none"`, then returns
/// `finish_reason == "length"` with empty content — i.e. a full-priced empty answer.
/// [`LlmClient::request_body`] therefore always serializes this exact value; per-lane and
/// per-call effort overrides are accepted but cannot re-enable thinking.
pub const DEFAULT_REASONING_EFFORT: &str = "none";

/// `reasoning_effort` for the wire. Only `"none"` is honoured: anything else (omitted,
/// `"low"`, `"high"`, a lane/magpie override, ...) means "think first" on CodeFlow and
/// burns the answer budget, so it is normalised to `"none"`.
pub fn wire_reasoning_effort(requested: Option<&str>) -> &'static str {
    match requested.map(str::trim) {
        Some("none") | Some("off") | Some("disabled") => DEFAULT_REASONING_EFFORT,
        _ => DEFAULT_REASONING_EFFORT,
    }
}

/// Whether a parsed response is an "empty but truncated" completion: no visible content,
/// no tool calls, and `finish_reason == "length"`.
fn is_empty_length_completion(msg: &Map<String, Value>) -> bool {
    let content_empty = msg
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .is_empty();
    let no_tools = msg
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|a| a.is_empty())
        .unwrap_or(true);
    let length = msg
        .get("_finish")
        .and_then(Value::as_str)
        .map(|f| f.eq_ignore_ascii_case("length"))
        .unwrap_or(false);
    content_empty && no_tools && length
}

fn usage_from_response(out: &Value) -> LlmUsage {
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
    let reasoning = u
        .and_then(|o| o.get("completion_tokens_details"))
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let length_finish = out
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .map(|f| u64::from(f.eq_ignore_ascii_case("length")))
        .unwrap_or(0);
    LlmUsage {
        prompt_tokens: pt,
        completion_tokens: ct,
        calls: 1,
        cache_hit: hit,
        cache_miss: miss,
        reasoning_tokens: reasoning,
        length_finish,
    }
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
    /// Bounds concurrent `/chat/completions` calls; acquired for one attempt.
    inflight: Arc<Semaphore>,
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
        let effort = obj
            .and_then(|o| o.get("reasoning_effort"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            // Keep what the operator asked for (settings/UI show it), but the
            // wire value is always `none` -- see `request_body`.
            .map(str::to_string);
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

        // Backpressure: several lanes / concurrent read-only tool runs can call
        // `chat()` at once; cap in-flight requests per client instead of
        // letting them all hit the upstream and burn connections.
        let max_inflight = std::env::var("MINGYUE_LLM_MAX_INFLIGHT")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(8);

        Self {
            http,
            inflight: Arc::new(Semaphore::new(max_inflight)),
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

    /// The single place a `/chat/completions` body is built.
    ///
    /// `reasoning_effort` is ALWAYS present and ALWAYS `"none"`: omitting the
    /// field (or sending low/medium/high) makes CodeFlow DeepSeek think first,
    /// consume the whole `max_tokens` budget and return empty `length`
    /// content.  `effort_override` / `self.effort` are intentionally ignored
    /// for the wire (they only describe what the operator configured).
    fn request_body(
        &self,
        messages: &[Value],
        tools: &[Value],
        tool_choice: Option<&str>,
        effort_override: Option<&str>,
    ) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": self.temperature,
            "max_tokens": self.max_tokens,
            "reasoning_effort": wire_reasoning_effort(
                effort_override.or(self.effort.as_deref())
            ),
        });
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!(tool_choice.unwrap_or("auto"));
        }
        body
    }

    /// Test hook: the exact JSON body `chat()` would send.
    #[doc(hidden)]
    pub fn debug_request_body(
        &self,
        messages: &[Value],
        tools: &[Value],
        tool_choice: Option<&str>,
        effort_override: Option<&str>,
    ) -> Value {
        self.request_body(messages, tools, tool_choice, effort_override)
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

        let mut body = self.request_body(messages, tools, tool_choice, effort_override);

        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0usize;
        // At most one "empty + length" escalation per `chat()` call.
        let mut length_retried = false;

        loop {
            // Blocks (awaits) when the cap is reached: callers queue here
            // instead of stampeding the upstream. Released at end of attempt.
            let _permit = self
                .inflight
                .acquire()
                .await
                .map_err(|e| LlmError(format!("LLM 并发限流已关闭: {e}")))?;

            let mut req = self
                .http
                .post(&url)
                .header(AUTHORIZATION, format!("Bearer {}", self.key));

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
                        // Counts reasoning tokens and length finishes too, so a
                        // regression (thinking re-enabled) is visible in usage.
                        let call_usage = usage_from_response(&out);
                        self.usage.lock().add_assign(&call_usage);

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
                        if let Some(fin) = choice.get("finish_reason") {
                            msg.insert("_finish".into(), fin.clone());
                        }
                        // A budget-burned answer ("think" ate max_tokens) is a
                        // paid-for empty result: retry exactly once instead of
                        // reporting an empty success.
                        if !length_retried && is_empty_length_completion(&msg) {
                            length_retried = true;
                            if let Some(bo) = body.as_object_mut() {
                                if let Some(mt) = bo.get("max_tokens").and_then(Value::as_u64) {
                                    bo["max_tokens"] = json!(mt.saturating_mul(2).max(256));
                                }
                            }
                            continue;
                        }
                        return Ok((msg, call_usage));
                    }

                    let clipped: String = raw.chars().take(400).collect();
                    let last = format!("HTTP {status} {clipped}");
                    if matches!(status, 400 | 422) && raw.to_ascii_lowercase().contains("reasoning")
                    {
                        // Never fall back to *omitting* reasoning_effort: the
                        // omission is what enables thinking.  One retry without
                        // it is pointless; surface the cause instead.
                        self.effort_unsupported.store(true, Ordering::Release);
                        return Err(LlmError(format!(
                            "端点拒绝 reasoning_effort=\"none\"（HTTP {status}）；拒绝在缺少该字段时继续（缺省会触发思考并烧光 max_tokens）: {clipped}"
                        )));
                    }
                    if matches!(status, 429 | 500 | 502 | 503 | 504) && attempt < 2 {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_secs((3 * attempt) as u64)).await;
                        continue;
                    }
                    return Err(LlmError(last));
                }
                Err(e) => {
                    let last = e.to_string();
                    if attempt < 2 {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_secs((3 * attempt) as u64)).await;
                        continue;
                    }
                    return Err(LlmError(last));
                }
            }
        }
    }
}
