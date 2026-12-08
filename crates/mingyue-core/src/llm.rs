//! Pooled async OpenAI-compatible `/chat/completions` client (`LlmClient`).
//!
//! Supports DeepSeek / OpenAI / vLLM / Ollama / Magpie gateway (`X-Magpie-Session`),
//! `reasoning_effort` auto-fallback on 400/422, prompt-cache token accounting, and transient retries.
//!
//! Waste control: for CodeFlow / DeepSeek-V4 Flash models the default effort is
//! `none`; a successful but empty `finish_reason=length` answer is retried once
//! with effort `none` (or a larger `max_tokens` when it already was `none`).
//! Finish-reason / empty-answer counters are exposed in `LlmUsage`.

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
    /// 2xx completions whose `content` was empty and had no tool calls (wasted turn).
    #[serde(default)]
    pub empty_completions: u64,
    /// 2xx completions that stopped at `finish_reason=length` (reasoning/token waste).
    #[serde(default)]
    pub length_finishes: u64,
    /// Extra calls spent auto-recovering from empty/truncated completions.
    #[serde(default)]
    pub quality_retries: u64,
}

impl LlmUsage {
    pub fn add_assign(&mut self, other: &Self) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.calls += other.calls;
        self.cache_hit += other.cache_hit;
        self.cache_miss += other.cache_miss;
        self.empty_completions += other.empty_completions;
        self.length_finishes += other.length_finishes;
        self.quality_retries += other.quality_retries;
    }

    pub fn to_json(&self) -> Value {
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "calls": self.calls,
            "cache_hit": self.cache_hit,
            "cache_miss": self.cache_miss,
            "empty_completions": self.empty_completions,
            "length_finishes": self.length_finishes,
            "quality_retries": self.quality_retries,
        })
    }
}

/// Preferred reasoning setting for latency/token-sensitive calls: no hidden reasoning
/// tokens, so the model can finish with `finish_reason=stop` inside the token budget.
pub const EFFORT_NONE: &str = "none";
const MAX_QUALITY_RETRIES: usize = 2;
const MAX_RETRY_TOKENS: u64 = 16_384;

/// Normalize a configured effort value. Empty/`default` means "let the provider decide";
/// `off`/`disabled` are accepted as aliases for [`EFFORT_NONE`].
pub fn normalize_effort(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("default") {
        return None;
    }
    if s.eq_ignore_ascii_case("none")
        || s.eq_ignore_ascii_case("off")
        || s.eq_ignore_ascii_case("disabled")
    {
        return Some(EFFORT_NONE.to_string());
    }
    Some(s.to_string())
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

/// Project default: CodeFlow / DeepSeek-V4 Flash turns hidden reasoning into
/// `finish_reason=length` waste, so when the operator leaves the field unset we
/// send `none`. Other providers keep their own default.
fn default_effort_for(base_url: &str, model: &str) -> Option<String> {
    let b = base_url.to_ascii_lowercase();
    let m = model.to_ascii_lowercase();
    if b.contains("codeflow") || m.contains("v4.1-flash") || m.contains("deepseek-v4") {
        Some(EFFORT_NONE.to_string())
    } else {
        None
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
            .and_then(normalize_effort)
            .or_else(|| default_effort_for(&base_url, &model));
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
        let mut quality_retry = 0usize;
        let mut bumped_tokens = false;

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
                    let retry_after = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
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
                        let truncated = finish == "length";
                        let reasoning_on = body
                            .get("reasoning_effort")
                            .and_then(Value::as_str)
                            .map_or(false, |e| !e.eq_ignore_ascii_case(EFFORT_NONE));

                        // Empty/truncated completions are wasted turns. Recover once or twice:
                        // first disable hidden reasoning, then (if still truncated) grow the budget.
                        // `1` = force reasoning off, `2` = grow max_tokens, `3` = plain retry.
                        let mut retry_kind = 0u8;
                        if (truncated || (empty && !has_tools))
                            && quality_retry < MAX_QUALITY_RETRIES
                        {
                            if reasoning_on {
                                retry_kind = 1;
                            } else if truncated && !bumped_tokens {
                                let cur = body
                                    .get("max_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(self.max_tokens);
                                let next = cur.saturating_mul(2).min(MAX_RETRY_TOKENS);
                                if next > cur {
                                    retry_kind = 2;
                                } else if empty && !has_tools {
                                    retry_kind = 3;
                                }
                            } else if empty && !has_tools {
                                retry_kind = 3;
                            }
                        }

                        let call_usage = LlmUsage {
                            prompt_tokens: pt,
                            completion_tokens: ct,
                            calls: 1,
                            cache_hit: hit,
                            cache_miss: miss,
                            empty_completions: u64::from(empty),
                            length_finishes: u64::from(truncated),
                            quality_retries: u64::from(retry_kind != 0),
                        };
                        self.usage.lock().add_assign(&call_usage);

                        if retry_kind != 0 {
                            quality_retry += 1;
                            match retry_kind {
                                1 => {
                                    body["reasoning_effort"] = json!(EFFORT_NONE);
                                }
                                2 => {
                                    let cur = body
                                        .get("max_tokens")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(self.max_tokens);
                                    body["max_tokens"] =
                                        json!(cur.saturating_mul(2).min(MAX_RETRY_TOKENS));
                                    bumped_tokens = true;
                                }
                                _ => {
                                    tokio::time::sleep(Duration::from_millis(250)).await;
                                }
                            }
                            continue;
                        }

                        if empty && !has_tools {
                            return Err(LlmError(
                                "LLM 返回空内容（已关闭 reasoning/扩容重试）".to_string(),
                            ));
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
                        let wait = retry_after
                            .unwrap_or((3 * attempt) as u64)
                            .clamp(1, 30);
                        tokio::time::sleep(Duration::from_secs(wait)).await;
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

#[cfg(test)]
mod quality_tests {
    use super::*;

    #[test]
    fn normalize_effort_handles_default_off_and_none() {
        assert_eq!(normalize_effort(""), None);
        assert_eq!(normalize_effort(" default "), None);
        assert_eq!(normalize_effort("off").as_deref(), Some(EFFORT_NONE));
        assert_eq!(normalize_effort("NONE").as_deref(), Some(EFFORT_NONE));
        assert_eq!(normalize_effort("low").as_deref(), Some("low"));
    }

    #[test]
    fn flash_defaults_to_no_reasoning_but_explicit_wins() {
        let auto = LlmClient::from_config(&json!({
            "base_url": "https://codeflow.sh/v1",
            "model": "deepseek-ai/DeepSeek-V4.1-Flash",
            "api_key": "test-key"
        }));
        assert_eq!(auto.effort.as_deref(), Some(EFFORT_NONE));

        let explicit = LlmClient::from_config(&json!({
            "base_url": "https://codeflow.sh/v1",
            "model": "deepseek-ai/DeepSeek-V4.1-Flash",
            "api_key": "test-key",
            "reasoning_effort": "low"
        }));
        assert_eq!(explicit.effort.as_deref(), Some("low"));

        let generic = LlmClient::from_config(&json!({
            "base_url": "https://api.example.com/v1",
            "model": "some-chat-model",
            "api_key": "test-key"
        }));
        assert_eq!(generic.effort, None);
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

    #[test]
    fn usage_accumulates_quality_counters() {
        let a = LlmUsage {
            empty_completions: 1,
            length_finishes: 2,
            quality_retries: 1,
            ..LlmUsage::default()
        };
        let mut total = LlmUsage::default();
        total.add_assign(&a);
        assert_eq!(total.empty_completions, 1);
        assert_eq!(total.length_finishes, 2);
        assert_eq!(total.quality_retries, 1);
        assert_eq!(total.to_json()["length_finishes"], 2);
    }
}
