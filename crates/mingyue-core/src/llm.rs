//! Pooled async OpenAI-compatible `/chat/completions` client (`LlmClient`).
//!
//! Supports DeepSeek / OpenAI / vLLM / Ollama / Magpie gateway (`X-Magpie-Session`),
//! `reasoning_effort` auto-fallback on 400/422, prompt-cache & reasoning token accounting,
//! transient retries, and a budget-escalation retry for reasoning-heavy endpoints.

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
<<<<<<< HEAD
    /// `usage.completion_tokens_details.reasoning_tokens`（隐藏思维链消耗，`completion_tokens` 的子集）。
    #[serde(default)]
    pub reasoning_tokens: u64,
=======
    /// Hidden reasoning tokens reported in `usage.completion_tokens_details.reasoning_tokens`.
    /// These are the tokens that make a turn "empty but expensive" when effort is on.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Number of responses whose `finish_reason == "length"` (truncated / budget exhausted).
    #[serde(default)]
    pub length_finish: u64,
>>>>>>> wha1/we1
}

impl LlmUsage {
    pub fn add_assign(&mut self, other: &Self) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.calls += other.calls;
        self.cache_hit += other.cache_hit;
        self.cache_miss += other.cache_miss;
        self.reasoning_tokens += other.reasoning_tokens;
<<<<<<< HEAD
=======
        self.length_finish += other.length_finish;
>>>>>>> wha1/we1
    }

    pub fn to_json(&self) -> Value {
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "calls": self.calls,
            "cache_hit": self.cache_hit,
            "cache_miss": self.cache_miss,
            "reasoning_tokens": self.reasoning_tokens,
<<<<<<< HEAD
=======
            "length_finish": self.length_finish,
>>>>>>> wha1/we1
        })
    }
}

<<<<<<< HEAD
/// Preferred reasoning setting for latency/token-sensitive calls: no hidden reasoning
/// tokens, so the model can finish with `finish_reason=stop` inside the token budget.
pub const EFFORT_NONE: &str = "none";

/// 默认浏览器式 User-Agent。CodeFlow 等 Cloudflare 前置的网关会以 HTTP 403 / `error code: 1010`
/// 拒绝非浏览器 UA，所以默认必须带上浏览器样式；可用 `user_agent` 配置或 `MINGYUE_LLM_USER_AGENT` 覆盖。
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (compatible; mingyue-hub/2.1)";

/// `finish_reason=length` 且无正文时重试一次，`max_tokens` 翻倍后的硬上限。
pub const MAX_TOKENS_CEILING: u64 = 8192;

/// 仅在「思维链吃光预算」重试时追加的收尾提示，原始 messages 不受影响。
pub const NO_THINK_NUDGE: &str = "不要思考，直接输出最终答案。";

/// Normalize a configured effort value. Empty/`default` means "let the provider decide";
/// `off`/`disabled` are accepted as aliases for [`EFFORT_NONE`], and any unrecognised
/// value (typo, `true`, `""`-ish) also collapses to [`EFFORT_NONE`]: the wire default
/// would otherwise be treated as thinking and burn the whole `max_tokens` budget.
pub fn normalize_effort(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().to_ascii_lowercase();
    if s.is_empty() || s == "default" {
        return None;
    }
    Some(match s.as_str() {
        EFFORT_NONE | "off" | "disabled" | "false" | "no" | "0" => EFFORT_NONE.to_string(),
        "minimal" | "low" | "medium" | "high" => s,
        // Unknown spelling: never let it reach the gateway as a thinking request.
        _ => EFFORT_NONE.to_string(),
    })
}

/// 环境变量覆盖：非空即生效（env 优先于配置，且不写日志，避免泄露密钥）。
fn env_override(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 组装默认请求头：浏览器 UA（保证可配置/可覆盖）。
fn default_headers(ua: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let ua = HeaderValue::from_str(ua)
        .unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_USER_AGENT));
    headers.insert(USER_AGENT, ua);
    headers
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

/// `reasoning_content` 里是否真的有思维链（排除空串 / null）。
fn reasoning_consumed(msg: &Map<String, Value>) -> bool {
    msg.get("reasoning_content")
        .and_then(Value::as_str)
        .map_or(false, |s| !s.trim().is_empty())
}

/// 非空 `assistant_prefill` 追加为末尾 assistant 消息，让模型「续写」而不是重新思考。
fn apply_prefill(messages: &[Value], prefill: Option<&str>) -> Vec<Value> {
    let mut out = messages.to_vec();
    if let Some(p) = prefill.map(str::trim).filter(|p| !p.is_empty()) {
        out.push(json!({ "role": "assistant", "content": p }));
    }
    out
}

/// 预算升级重试时构造的新 messages：原有消息逐字保留，仅追加一条收尾提示（以及可选 prefill）。
fn escalation_messages(messages: &[Value], prefill: Option<&str>) -> Vec<Value> {
    let mut out = messages.to_vec();
    out.push(json!({ "role": "user", "content": NO_THINK_NUDGE }));
    if let Some(p) = prefill.map(str::trim).filter(|p| !p.is_empty()) {
        out.push(json!({ "role": "assistant", "content": p }));
    }
    out
}

/// 瞬时错误的最大重试次数（共 `1 + N` 次请求）。
pub const MAX_TRANSIENT_RETRIES: usize = 2;

/// 一次失败请求的重试分类：只有 [`Retryable::Transient`] 值得退避重发。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retryable {
    /// 429 / 5xx：网关过载或瞬时故障。
    Transient,
    /// 400 / 422 且错误信息指向 `reasoning_effort`：去掉该字段重发。
    EffortRejected,
    /// 其余业务 4xx（鉴权、参数、额度等）：重发只会烧掉额度，必须立即返回。
    Fatal,
}

/// 显式分类 HTTP 状态码；不依赖 `?` 向上冒泡，避免把致命错误也拖进重试循环。
pub fn classify_retry(status: u16) -> Retryable {
    match status {
        429 | 500 | 502 | 503 | 504 | 529 => Retryable::Transient,
        400 | 422 => Retryable::EffortRejected,
        _ => Retryable::Fatal,
    }
}

/// 解析 `Retry-After`（秒或 HTTP-date 暂不支持的数值形式），非法值视为缺失。
fn retry_after_secs(headers: &HeaderMap) -> Option<f64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
}

/// 指数退避：`1s, 2s, 4s…`（封顶 8s）；服务端给出 `Retry-After` 时优先，同样封顶 30s。
pub fn retry_backoff(attempt: usize, retry_after: Option<f64>) -> Duration {
    if let Some(ra) = retry_after {
        return Duration::from_secs_f64(ra.min(30.0));
    }
    Duration::from_secs(1u64 << attempt.min(3))
}

=======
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

>>>>>>> wha1/we1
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
    /// 非空时作为 assistant 续写前缀（防止模型重新思考 / 跑偏）。
    pub assistant_prefill: Option<String>,
    pub user_agent: String,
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
            .field("user_agent", &self.user_agent)
            .finish()
    }
}

impl LlmClient {
    pub fn from_config(cfg: &Value) -> Self {
        let obj = cfg.as_object();
        let str_of = |k: &str| {
            obj.and_then(|o| o.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };

        let base_url = env_override("MINGYUE_LLM_BASE_URL")
            .or_else(|| str_of("base_url"))
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        let model = env_override("MINGYUE_LLM_MODEL")
            .or_else(|| str_of("model"))
            .unwrap_or_default();
        // api_key 为空时，按 `api_key_env` 指定的环境变量取值（兼容 load_config 未注入的场景）。
        let mut key = str_of("api_key").unwrap_or_default();
        if key.is_empty() {
            if let Some(env_name) = str_of("api_key_env") {
                key = std::env::var(&env_name).unwrap_or_default().trim().to_string();
            }
        }
        let temperature = obj
            .and_then(|o| o.get("temperature"))
            .and_then(Value::as_f64)
            .unwrap_or(0.2);
        let max_tokens = env_override("MINGYUE_LLM_MAX_TOKENS")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .or_else(|| {
                obj.and_then(|o| o.get("max_tokens"))
                    .and_then(Value::as_u64)
            })
            .unwrap_or(8000);
        let effort = normalize_effort(
            env_override("MINGYUE_LLM_REASONING_EFFORT")
                .as_deref()
                .or_else(|| {
                    obj.and_then(|o| o.get("reasoning_effort"))
                        .and_then(Value::as_str)
                }),
        );
        let timeout_sec = obj
            .and_then(|o| o.get("timeout_sec"))
            .and_then(Value::as_f64)
            .unwrap_or(180.0)
            .max(5.0);
        let user_agent = env_override("MINGYUE_LLM_USER_AGENT")
            .or_else(|| str_of("user_agent"))
            .unwrap_or_else(|| DEFAULT_USER_AGENT.to_string());
        let assistant_prefill = str_of("assistant_prefill");
        let via = str_of("via").unwrap_or_else(|| "direct".to_string());

        let http = Client::builder()
            .default_headers(default_headers(&user_agent))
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
            assistant_prefill,
            user_agent,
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

<<<<<<< HEAD
        let mut body = json!({
            "model": self.model,
            "messages": apply_prefill(messages, self.assistant_prefill.as_deref()),
            "temperature": self.temperature,
            "max_tokens": self.max_tokens,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools.to_vec());
            body["tool_choice"] = json!(tool_choice.unwrap_or("auto"));
        }

        // 缺省 effort 会被网关当作 thinking 并吃光 `max_tokens`（finish_reason=length、正文为空），
        // 所以没显式配置时也必须发 `none`；只有网关明确拒收 `reasoning_effort` 时才省略该字段。
        let eff = effort_override.or(self.effort.as_deref()).unwrap_or(EFFORT_NONE);
        if !self.effort_unsupported.load(Ordering::Acquire) {
            body["reasoning_effort"] = json!(eff);
        }

        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0usize;
        let mut escalated = false;
=======
        let mut body = self.request_body(messages, tools, tool_choice, effort_override);

        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0usize;
        // At most one "empty + length" escalation per `chat()` call.
        let mut length_retried = false;
>>>>>>> wha1/we1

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
                    let resp_headers = resp.headers().clone();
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
                        let rt = u
                            .and_then(|o| o.get("completion_tokens_details"))
                            .and_then(Value::as_object)
                            .and_then(|d| d.get("reasoning_tokens"))
                            .or_else(|| u.and_then(|o| o.get("reasoning_tokens")))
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
                        let reasoned = reasoning_consumed(&msg);

                        let call_usage = LlmUsage {
                            prompt_tokens: pt,
                            completion_tokens: ct,
                            calls: 1,
                            cache_hit: hit,
                            cache_miss: miss,
                            reasoning_tokens: rt,
                        };
                        self.usage.lock().add_assign(&call_usage);

                        // 1) `length` + 工具调用 = JSON 参数被截断，绝不能执行半截工单。
                        if finish == "length" && has_tools {
                            return Err(LlmError(format!(
                                "输出被截断（finish_reason=length，max_tokens={}，reasoning_tokens={rt}），工具调用不完整已丢弃",
                                body.get("max_tokens").and_then(Value::as_u64).unwrap_or(0)
                            )));
                        }

                        // 2) `length` + 空正文：思维链吃光预算（reasoning_effort 常被网关忽略）。
                        //    重试一次：max_tokens 翻倍（封顶 MAX_TOKENS_CEILING），并追加「不要思考」收尾提示。
                        if finish == "length" && empty && !escalated {
                            let cur = body
                                .get("max_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(self.max_tokens);
                            let next = (cur * 2).min(MAX_TOKENS_CEILING);
                            if next > cur {
                                escalated = true;
                                body["max_tokens"] = json!(next);
                                body["messages"] =
                                    Value::Array(escalation_messages(messages, self.assistant_prefill.as_deref()));
                                continue;
                            }
                            return Err(LlmError(format!(
                                "输出被截断（finish_reason=length，已到 max_tokens 上限 {cur}，reasoning_tokens={rt}），模型未给出正文"
                            )));
                        }

                        // 3) 空正文且无可执行工具：空响应会污染后续轮次，重试一次，再空则报错。
                        if empty && !has_tools {
                            let why = if finish == "length" {
                                "输出被截断（finish_reason=length）"
                            } else if reasoned {
                                "仅返回思维链、正文为空"
                            } else {
                                "模型返回空内容"
                            };
                            if attempt < 1 {
                                attempt += 1;
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                continue;
                            }
                            return Err(LlmError(format!(
                                "{why}（finish_reason={}，completion_tokens={ct}，reasoning_tokens={rt}）",
                                if finish.is_empty() { "unknown" } else { &finish }
                            )));
                        }
                        return Ok((msg, call_usage));
                    }

                    let clipped: String = raw.chars().take(400).collect();
                    let last = format!("HTTP {status} {clipped}");
                    match classify_retry(status) {
                        // 网关拒收 `reasoning_effort`：去掉该字段（不退化成 thinking 之外的任何东西）后重发一次。
                        Retryable::EffortRejected
                            if body.get("reasoning_effort").is_some()
                                && raw.to_ascii_lowercase().contains("reasoning") =>
                        {
                            if let Some(bo) = body.as_object_mut() {
                                bo.remove("reasoning_effort");
                            }
                            self.effort_unsupported.store(true, Ordering::Release);
                            continue;
                        }
                        // 可重试的瞬时错误：指数退避（1s, 2s），`Retry-After` 优先。
                        Retryable::Transient if attempt < MAX_TRANSIENT_RETRIES => {
                            let hint = retry_after_secs(&resp_headers);
                            let delay = retry_backoff(attempt, hint);
                            attempt += 1;
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        // 其余（含退避耗尽）立即返回，绝不对业务 4xx 空转。
                        _ => return Err(LlmError(last)),
                    }
                }
                Err(e) => {
                    let last = e.to_string();
                    if attempt < MAX_TRANSIENT_RETRIES {
                        let delay = retry_backoff(attempt, None);
                        attempt += 1;
                        tokio::time::sleep(delay).await;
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
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex as AsyncMutex;

    /// 一次被 mock 服务端记录到的请求。
    #[derive(Debug, Clone)]
    struct Captured {
        user_agent: String,
        body: Value,
    }

    /// 极简 mock `/chat/completions`：按顺序返回预置响应体，并记录每个请求。
    struct MockLlm {
        base_url: String,
        hits: Arc<AtomicUsize>,
        captured: Arc<AsyncMutex<Vec<Captured>>>,
    }

    impl MockLlm {
        async fn start(responses: Vec<Value>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let captured = Arc::new(AsyncMutex::new(Vec::new()));
            let hits_bg = hits.clone();
            let captured_bg = captured.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((sock, _)) = listener.accept().await else {
                        break;
                    };
                    let hits_bg = hits_bg.clone();
                    let captured_bg = captured_bg.clone();
                    let responses = responses.clone();
                    tokio::spawn(async move {
                        let mut sock = sock;
                        let (rd, mut wr) = sock.split();
                        let mut rd = BufReader::new(rd);
                        let mut headers: Vec<String> = Vec::new();
                        let mut content_len = 0usize;
                        loop {
                            let mut line = String::new();
                            if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                                return;
                            }
                            let t = line.trim_end().to_string();
                            if t.is_empty() {
                                break;
                            }
                            if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                            headers.push(t);
                        }
                        let mut buf = vec![0u8; content_len];
                        if content_len > 0 && rd.read_exact(&mut buf).await.is_err() {
                            return;
                        }
                        let ua = headers
                            .iter()
                            .find_map(|h| {
                                let (k, v) = h.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("user-agent")
                                    .then(|| v.trim().to_string())
                            })
                            .unwrap_or_default();
                        let body: Value =
                            serde_json::from_slice(&buf).unwrap_or(Value::Null);
                        captured_bg.lock().await.push(Captured {
                            user_agent: ua,
                            body,
                        });
                        let n = hits_bg.fetch_add(1, Ordering::SeqCst);
                        let resp = responses
                            .get(n)
                            .or_else(|| responses.last())
                            .cloned()
                            .unwrap_or_else(|| json!({"error": "no scripted response"}));
                        let txt = resp.to_string();
                        let out = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            txt.len(),
                            txt
                        );
                        let _ = wr.write_all(out.as_bytes()).await;
                        let _ = wr.flush().await;
                    });
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                hits,
                captured,
            }
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        async fn captured(&self) -> Vec<Captured> {
            self.captured.lock().await.clone()
        }
    }

    fn completion(
        content: Option<&str>,
        reasoning: Option<&str>,
        finish: &str,
        tool_calls: Option<Value>,
    ) -> Value {
        let mut msg = json!({"role": "assistant", "content": content});
        if let Some(r) = reasoning {
            msg["reasoning_content"] = json!(r);
        }
        if let Some(tc) = tool_calls {
            msg["tool_calls"] = tc;
        }
        json!({
            "choices": [{"index": 0, "message": msg, "finish_reason": finish}],
            "usage": {
                "prompt_tokens": 12,
                "completion_tokens": 28,
                "completion_tokens_details": {"reasoning_tokens": 28}
            }
        })
    }

    fn client_for(mock: &MockLlm, extra: Value) -> LlmClient {
        let mut cfg = json!({
            "base_url": mock.base_url,
            "api_key": "sk-test",
            "model": "deepseek-chat",
            "max_tokens": 100,
            "reasoning_effort": "none",
            "timeout_sec": 20,
        });
        if let (Some(c), Some(e)) = (cfg.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                c.insert(k.clone(), v.clone());
            }
        }
        LlmClient::from_config(&cfg)
    }

    fn msgs() -> Vec<Value> {
        vec![json!({"role": "user", "content": "hi"})]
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
        assert_eq!(normalize_effort(Some("false")).as_deref(), Some("none"));
    }

    #[test]
    fn normalize_effort_never_emits_unknown_values() {
        // A typo must not turn into a thinking request on the wire.
        for raw in ["ture", "nonee", "thinking", "x"] {
            assert_eq!(
                normalize_effort(Some(raw)).as_deref(),
                Some(EFFORT_NONE),
                "unknown effort {raw:?} must collapse to none"
            );
        }
    }

    #[test]
    fn empty_content_detection_keeps_tool_calls_usable() {
        let mut msg = Map::new();
        msg.insert("content".into(), json!("  "));
        assert!(msg_content_empty(&msg));
        assert!(!msg_has_tool_calls(&msg));
        assert!(!reasoning_consumed(&msg));

        msg.insert("tool_calls".into(), json!([{"id": "c1"}]));
        assert!(msg_has_tool_calls(&msg));

        msg.insert("content".into(), json!("done"));
        assert!(!msg_content_empty(&msg));

        msg.insert("reasoning_content".into(), json!("think..."));
        assert!(reasoning_consumed(&msg));
        msg.insert("reasoning_content".into(), json!("  "));
        assert!(!reasoning_consumed(&msg));
    }

    #[test]
    fn client_defaults_and_overrides() {
        let cfg = json!({"api_key": "k", "base_url": "http://x/", "model": "m"});
        let c = LlmClient::from_config(&cfg);
        assert_eq!(c.user_agent, DEFAULT_USER_AGENT);
        assert_eq!(c.max_tokens, 8000, "缺省 max_tokens 必须是 8000");
        assert_eq!(c.base_url, "http://x");
        assert!(c.assistant_prefill.is_none());

        // api_key 为空时回退到 api_key_env 指定的环境变量（使用本次进程独有的变量名避免干扰）。
        let env_name = format!("MINGYUE_TEST_LLM_KEY_{}", std::process::id());
        std::env::set_var(&env_name, "sk-from-env");
        let c2 = LlmClient::from_config(&json!({
            "api_key_env": env_name,
            "base_url": "http://x",
            "model": "m",
            "user_agent": "custom/1.0",
            "assistant_prefill": "结论：",
            "max_tokens": 4000,
        }));
        std::env::remove_var(&env_name);
        assert!(c2.is_configured(), "api_key_env 必须被识别");
        assert_eq!(c2.user_agent, "custom/1.0");
        assert_eq!(c2.assistant_prefill.as_deref(), Some("结论："));
        assert_eq!(c2.max_tokens, 4000);
        assert!(c2.effort.is_none());
    }

    #[tokio::test]
    async fn sends_browser_user_agent_and_reasoning_usage() {
        let mock = MockLlm::start(vec![completion(Some("ok"), None, "stop", None)]).await;
        let c = client_for(&mock, json!({}));
        let (msg, usage) = c.chat(&msgs(), &[], None, None, None).await.unwrap();
        assert_eq!(msg.get("content").and_then(Value::as_str), Some("ok"));
        assert_eq!(usage.reasoning_tokens, 28);
        assert_eq!(usage.completion_tokens, 28);
        assert_eq!(c.usage().reasoning_tokens, 28);
        let cap = mock.captured().await;
        assert_eq!(cap.len(), 1);
        assert!(
            cap[0].user_agent.starts_with("Mozilla/5.0"),
            "默认 UA 必须是浏览器样式，实际: {:?}",
            cap[0].user_agent
        );
        assert_eq!(cap[0].body["max_tokens"], json!(100));
        assert_eq!(cap[0].body["reasoning_effort"], json!("none"));
        assert_eq!(cap[0].body["messages"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn env_override_of_user_agent_wins() {
        let mock = MockLlm::start(vec![completion(Some("ok"), None, "stop", None)]).await;
        let mut c = client_for(&mock, json!({"user_agent": "cfg-ua/1"}));
        // 构造带环境变量覆盖的客户端（同一把测试锁，避免并发环境变量互相踩踏）。
        let _guard = ENV_LOCK.lock().await;
        std::env::set_var("MINGYUE_LLM_USER_AGENT", "env-ua/9");
        let c_env = client_for(&mock, json!({"user_agent": "cfg-ua/1"}));
        std::env::remove_var("MINGYUE_LLM_USER_AGENT");
        drop(_guard);
        assert_eq!(c_env.user_agent, "env-ua/9");
        assert_eq!(c.user_agent, "cfg-ua/1");
        c.chat(&msgs(), &[], None, None, None).await.unwrap();
        c_env.chat(&msgs(), &[], None, None, None).await.unwrap();
        let cap = mock.captured().await;
        assert_eq!(cap[0].user_agent, "cfg-ua/1");
        assert_eq!(cap[1].user_agent, "env-ua/9");
    }

    static ENV_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

    #[tokio::test]
    async fn length_empty_retries_with_doubled_budget_and_nudge() {
        let mock = MockLlm::start(vec![
            // 第一次：思维链吃光 100 token，正文为空。
            completion(None, Some("让我想想……"), "length", None),
            completion(Some("最终答案"), None, "stop", None),
        ])
        .await;
        let c = client_for(&mock, json!({}));
        let original = msgs();
        let (msg, _) = c.chat(&original, &[], None, None, None).await.unwrap();
        assert_eq!(msg.get("content").and_then(Value::as_str), Some("最终答案"));
        assert_eq!(mock.hits(), 2, "截断空响应必须重试一次");
        let cap = mock.captured().await;
        assert_eq!(cap[0].body["max_tokens"], json!(100));
        assert_eq!(cap[0].body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(cap[1].body["max_tokens"], json!(200), "重试预算翻倍");
        let ms = cap[1].body["messages"].as_array().unwrap();
        assert_eq!(ms.len(), 2, "重试消息 = 原始消息 + 收尾提示");
        assert_eq!(ms[0], original[0], "原始消息必须逐字保留");
        assert_eq!(ms[1]["role"], json!("user"));
        assert_eq!(ms[1]["content"], json!(NO_THINK_NUDGE));
        // 调用方传入的消息没有被修改。
        assert_eq!(original.len(), 1);
    }

    #[tokio::test]
    async fn length_empty_escalation_respects_ceiling() {
        let mock = MockLlm::start(vec![
            completion(None, Some("想"), "length", None),
            completion(None, Some("还想"), "length", None),
            // 升级后仍是空 length 时，后续走「空 stop 重试一次」路径，这里给正文终止。
            completion(Some("正文"), None, "stop", None),
        ])
        .await;
        let c = client_for(&mock, json!({"max_tokens": 5000}));
        // 第二次请求已封顶 8192，不再翻倍；随后走「空正文重试一次」路径拿到正文（不应报错）。
        let (msg, _) = c.chat(&msgs(), &[], None, None, None).await.unwrap();
        assert_eq!(msg.get("content").and_then(Value::as_str), Some("正文"));
        let cap = mock.captured().await;
        assert_eq!(cap.len(), 3, "升级一次 + 空正文重试一次，绝不无限翻倍");
        assert_eq!(cap[1].body["max_tokens"], json!(8192), "封顶 8192");
    }

    #[tokio::test]
    async fn prefill_is_appended_as_assistant_message() {
        let mock = MockLlm::start(vec![completion(Some("结论正文"), None, "stop", None)]).await;
        let c = client_for(&mock, json!({"assistant_prefill": "结论："}));
        let original = msgs();
        c.chat(&original, &[], None, None, None).await.unwrap();
        let cap = mock.captured().await;
        let ms = cap[0].body["messages"].as_array().unwrap();
        assert_eq!(ms.len(), 2);
        assert_eq!(ms[1], json!({"role": "assistant", "content": "结论："}));
        assert_eq!(original.len(), 1);
    }

    #[tokio::test]
    async fn length_with_tool_calls_is_an_error() {
        let mock = MockLlm::start(vec![completion(
            None,
            None,
            "length",
            Some(json!([{"id": "c1", "type": "function",
                "function": {"name": "plant", "arguments": "{\"seed\": \"pota"}}])),
        )])
        .await;
        let c = client_for(&mock, json!({}));
        let err = c.chat(&msgs(), &[], None, None, None).await.unwrap_err();
        assert!(err.0.contains("截断"), "错误需说明截断: {}", err.0);
        assert_eq!(mock.hits(), 1, "截断的工具调用不重试、不返回");
    }

    /// 按顺序返回 `(status, body, retry_after)` 的裸 HTTP mock，用于验证状态码分类与退避。
    async fn raw_mock(script: Vec<(u16, &'static str, Option<&'static str>)>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_bg = hits_bg.clone();
                let script = script.clone();
                tokio::spawn(async move {
                    let mut sock = sock;
                    let (rd, mut wr) = sock.split();
                    let mut rd = BufReader::new(rd);
                    let mut content_len = 0usize;
                    loop {
                        let mut line = String::new();
                        if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let t = line.trim_end().to_string();
                        if t.is_empty() {
                            break;
                        }
                        if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut buf = vec![0u8; content_len];
                    if content_len > 0 && rd.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    let n = hits_bg.fetch_add(1, Ordering::SeqCst);
                    let (status, body, retry_after) = script
                        .get(n)
                        .or_else(|| script.last())
                        .cloned()
                        .unwrap_or((500, "{}", None));
                    let ra = retry_after
                        .map(|v| format!("retry-after: {v}\r\n"))
                        .unwrap_or_default();
                    let out = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{ra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = wr.write_all(out.as_bytes()).await;
                    let _ = wr.flush().await;
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn client_at(base_url: &str) -> LlmClient {
        LlmClient::from_config(&json!({
            "base_url": base_url,
            "api_key": "sk-test",
            "model": "deepseek-chat",
            "max_tokens": 100,
            "timeout_sec": 20,
        }))
    }

    #[test]
    fn retry_classification_and_backoff_are_explicit() {
        for s in [429u16, 500, 502, 503, 504, 529] {
            assert_eq!(classify_retry(s), Retryable::Transient, "{s}");
        }
        for s in [400u16, 422] {
            assert_eq!(classify_retry(s), Retryable::EffortRejected, "{s}");
        }
        // 鉴权 / 参数 / 额度类业务错误绝不能被重试。
        for s in [401u16, 403, 404, 405, 409, 413, 451] {
            assert_eq!(classify_retry(s), Retryable::Fatal, "{s}");
        }
        assert_eq!(retry_backoff(0, None), Duration::from_secs(1));
        assert_eq!(retry_backoff(1, None), Duration::from_secs(2));
        assert_eq!(retry_backoff(2, None), Duration::from_secs(4));
        assert_eq!(retry_backoff(9, None), Duration::from_secs(8), "封顶 8s");
        assert_eq!(retry_backoff(0, Some(7.0)), Duration::from_secs(7), "Retry-After 优先");
        assert_eq!(retry_backoff(0, Some(120.0)), Duration::from_secs(30), "Retry-After 封顶 30s");
    }

    #[tokio::test]
    async fn missing_effort_still_sends_none() {
        // 配置里没有 reasoning_effort 时也必须显式发 `none`，否则网关按 thinking 烧光预算。
        let mock = MockLlm::start(vec![completion(Some("ok"), None, "stop", None)]).await;
        let cfg = json!({
            "base_url": mock.base_url,
            "api_key": "sk-test",
            "model": "deepseek-chat",
            "max_tokens": 100,
        });
        let c = LlmClient::from_config(&cfg);
        c.chat(&msgs(), &[], None, None, None).await.unwrap();
        let cap = mock.captured().await;
        assert_eq!(cap[0].body["reasoning_effort"], json!(EFFORT_NONE));
    }

    #[tokio::test]
    async fn transient_error_retries_then_succeeds() {
        let (base, hits) = raw_mock(vec![
            (503, r#"{"error":{"message":"overloaded"}}"#, None),
            (429, r#"{"error":{"message":"slow down"}}"#, Some("0")),
            (200, r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"好了"},"finish_reason":"stop"}]}"#, None),
        ])
        .await;
        let c = client_at(&base);
        let (msg, _) = c.chat(&msgs(), &[], None, None, None).await.unwrap();
        assert_eq!(msg.get("content").and_then(Value::as_str), Some("好了"));
        assert_eq!(hits.load(Ordering::SeqCst), 3, "503/429 必须退避重试");
    }

    #[tokio::test]
    async fn transient_error_gives_up_after_budget() {
        let (base, hits) = raw_mock(vec![(500, r#"{"error":{"message":"boom"}}"#, None)]).await;
        let c = client_at(&base);
        let err = c.chat(&msgs(), &[], None, None, None).await.unwrap_err();
        assert!(err.0.contains("500"), "错误需带状态码: {}", err.0);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1 + MAX_TRANSIENT_RETRIES,
            "瞬时错误只重试 MAX_TRANSIENT_RETRIES 次"
        );
    }

    #[tokio::test]
    async fn fatal_business_error_returns_immediately() {
        let (base, hits) = raw_mock(vec![(401, r#"{"error":{"message":"bad key"}}"#, None)]).await;
        let c = client_at(&base);
        let err = c.chat(&msgs(), &[], None, None, None).await.unwrap_err();
        assert!(err.0.contains("401"), "{}", err.0);
        assert_eq!(hits.load(Ordering::SeqCst), 1, "401 不得重试（只会白烧额度）");

        let (base2, hits2) = raw_mock(vec![(403, r#"{"error":{"message":"forbidden"}}"#, None)]).await;
        let c2 = client_at(&base2);
        assert!(c2.chat(&msgs(), &[], None, None, None).await.is_err());
        assert_eq!(hits2.load(Ordering::SeqCst), 1, "403 不得重试");
    }

    #[tokio::test]
    async fn empty_stop_retries_once_then_errors() {
        let mock = MockLlm::start(vec![
            completion(None, Some("思考"), "stop", None),
            completion(Some(""), None, "stop", None),
        ])
        .await;
        let c = client_for(&mock, json!({}));
        let err = c.chat(&msgs(), &[], None, None, None).await.unwrap_err();
        assert!(err.0.contains("空"), "错误需说明空响应: {}", err.0);
        assert_eq!(mock.hits(), 2, "空 stop 只重试一次，绝不静默返回空内容");

        // 重试后拿到正文则正常返回。
        let mock2 = MockLlm::start(vec![
            completion(None, None, "stop", None),
            completion(Some("有内容"), None, "stop", None),
        ])
        .await;
        let c2 = client_for(&mock2, json!({}));
        let (msg, _) = c2.chat(&msgs(), &[], None, None, None).await.unwrap();
        assert_eq!(msg.get("content").and_then(Value::as_str), Some("有内容"));
        assert_eq!(mock2.hits(), 2);
    }
}
