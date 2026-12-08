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
/// Always send `"none"` unless the operator explicitly configures something else.
pub const DEFAULT_REASONING_EFFORT: &str = "none";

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

        let mut body = self.request_body(messages, tools, tool_choice, effort_override);

        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0usize;
        // At most one "empty + length" escalation per `chat()` call.
        let mut length_retried = false;

        loop {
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

                        let call_usage = LlmUsage {
                            prompt_tokens: pt,
                            completion_tokens: ct,
                            calls: 1,
                            cache_hit: hit,
                            cache_miss: miss,
                        };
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
