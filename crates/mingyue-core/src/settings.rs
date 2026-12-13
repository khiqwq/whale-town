//! OOBE Setup Wizard, Browser Configuration Studio, Credential Vault, Live Connectivity Probes,
//! Emergency Quick Actions, and Cross-Device Backup/Migration (`settings.rs`).
//!
//! Security Invariants:
//! - `config_get` NEVER returns raw LLM `api_key` or resident `permanent_token` values — only masked previews (`sk-••••abcd`);
//! - `config_update` ignores masked placeholder strings containing `••••` so saving other fields never corrupts secrets;
//! - `cred_retire` moves credentials into `credentials/retired/` rather than deleting irrecoverable `permanent_token`s.

use crate::app::MingyueApp;
use crate::config::{defaults_json, load_config, merge_config};
use crate::llm::LlmClient;
use crate::util::{fmt_ymdhms_now, now_sec, read_json_file};
use reqwest::{Client, Method};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};
use wt_protocol::{global_registry, CredentialStore};
use wt_wo::{atomic_write_private_str, atomic_write_str};

pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let n = chars.len();
    if n <= 8 {
        return "••••••••".to_string();
    }
    let head: String = chars[..4.min(n)].iter().collect();
    let tail: String = chars[n - 4..].iter().collect();
    format!("{head}••••{tail}")
}

fn normalize_v1_url(raw: &str) -> String {
    let u = raw.trim().trim_end_matches('/');
    if u.is_empty() {
        return String::new();
    }
    // Any `/vN` or `/vN/xxx` path segment already carries the API version; appending
    // another `/v1` would produce `.../v1/v1/models` and a needless 404 round-trip.
    if u.split('/').any(|seg| {
        seg.strip_prefix('v').map_or(false, |rest| {
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
        })
    }) {
        u.to_string()
    } else {
        format!("{u}/v1")
    }
}

impl MingyueApp {
    pub fn oobe_file(&self) -> std::path::PathBuf {
        self.ctx.state_dir.join("oobe.json")
    }

    pub fn oobe_completed(&self) -> bool {
        read_json_file(&self.oobe_file())
            .and_then(|v| v.get("completed").and_then(Value::as_bool))
            .unwrap_or(false)
    }

    pub fn needs_oobe(&self) -> bool {
        !self.ctx.demo && !self.oobe_completed() && self.ctx.roster.all_residents().is_empty()
    }

    pub fn set_oobe_completed(&self, completed: bool) {
        let doc = json!({
            "completed": completed,
            "updated_at": now_sec(),
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_str(&self.oobe_file(), &txt);
        }
        self.ctx.dirty.bump_state();
    }

    /// Return sanitized full configuration for the Browser Config Studio & OOBE Wizard.
    pub fn config_get(&self, include_mcp_token: bool) -> Value {
        let cfg = self.ctx.cfg.read().clone();
        let llm_obj = cfg.get("llm").and_then(Value::as_object);
        let raw_key = llm_obj
            .and_then(|l| l.get("api_key"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        let llm_sanitized = json!({
            "base_url": llm_obj.and_then(|l| l.get("base_url")).and_then(Value::as_str).unwrap_or("https://api.deepseek.com"),
            "model": llm_obj.and_then(|l| l.get("model")).and_then(Value::as_str).unwrap_or("deepseek-chat"),
            "api_key_env": llm_obj.and_then(|l| l.get("api_key_env")).and_then(Value::as_str).unwrap_or("DEEPSEEK_API_KEY"),
            "has_api_key": !raw_key.is_empty(),
            "api_key_masked": mask_secret(raw_key),
            "temperature": llm_obj.and_then(|l| l.get("temperature")).and_then(Value::as_f64).unwrap_or(0.2),
            "max_tokens": llm_obj.and_then(|l| l.get("max_tokens")).and_then(Value::as_u64).unwrap_or(8000),
            "timeout_sec": llm_obj.and_then(|l| l.get("timeout_sec")).and_then(Value::as_u64).unwrap_or(180),
            "max_tool_rounds": llm_obj.and_then(|l| l.get("max_tool_rounds")).and_then(Value::as_u64).unwrap_or(8),
            "reasoning_effort": llm_obj.and_then(|l| l.get("reasoning_effort")).cloned().unwrap_or(Value::Null),
        });

        let cred_dir = self.ctx.accounts.cred_dir();
        let _ = self.ctx.cred_store.refresh_if_changed();
        let mut active_creds = Vec::new();
        for slug in self.ctx.cred_store.slugs() {
            if let Ok(c) = self.ctx.cred_store.get(&slug) {
                let res = self.ctx.roster.get_resident(&slug);
                active_creds.push(json!({
                    "slug": slug,
                    "rid": c.resident_id.or_else(|| res.as_ref().and_then(|r| r.rid.clone())),
                    "nickname": res.as_ref().map(|r| r.nickname.clone()).or(c.nickname).unwrap_or_else(|| slug.clone()),
                    "token_masked": mask_secret(&c.permanent_token),
                    "lane": res.as_ref().map(|r| r.lane.clone()).unwrap_or_else(|| "park".to_string()),
                    "status": res.as_ref().map(|r| r.status.clone()).unwrap_or_else(|| "unknown".to_string()),
                    "block": res.as_ref().and_then(|r| r.block.clone()),
                    "coins": res.as_ref().and_then(|r| r.coins),
                }));
            }
        }

        let mut retired_creds = Vec::new();
        let retired_dir = cred_dir.join("retired");
        if let Ok(rd) = fs::read_dir(&retired_dir) {
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some(doc) = read_json_file(&p) {
                    let tok = doc
                        .get("permanent_token")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    retired_creds.push(json!({
                        "slug": stem,
                        "rid": doc.get("resident_id"),
                        "nickname": doc.get("nickname").and_then(Value::as_str).unwrap_or(stem),
                        "token_masked": mask_secret(tok),
                    }));
                }
            }
        }

        let verbs_catalog: Vec<Value> = global_registry()
            .all()
            .into_iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "doc": s.doc,
                })
            })
            .collect();

        let mcp_url = self.mcp_url_str();
        let loose_mode = self
            .ctx
            .repo_root
            .join("mingyue")
            .join("dashboard")
            .is_dir();

        json!({
            "ok": true,
            "oobe": {
                "completed": self.oobe_completed(),
                "needs_oobe": self.needs_oobe(),
            },
            "mode": self.ctx.engine.mode(),
            "org": self.ctx.org(),
            "town": {
                "base_url": self.ctx.town_url_str(),
            },
            "llm": llm_sanitized,
            "routines": self.ctx.routines_cfg(),
            "dashboard": cfg.get("dashboard").cloned().unwrap_or_else(|| json!({})),
            "policy": self.ctx.policy.public(),
            "verbs_catalog": verbs_catalog,
            "credentials": {
                "active": active_creds,
                "retired": retired_creds,
            },
            "mcp": {
                "url": mcp_url,
                "token_file": self.mcp.token_path().to_string_lossy(),
                "allowed": self.ctx.policy.get_bool("mcp_possess"),
                "sessions": self.mcp.sessions_count(),
                "token": if include_mcp_token { Some(self.mcp.token()) } else { None },
            },
            "runtime": {
                "version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "demo": self.ctx.demo,
                "loose_mode": loose_mode,
                "data_dir": self.ctx.repo_root.to_string_lossy(),
                "config_file": self.config_file_path().to_string_lossy(),
                "secrets_file": self.secrets_file_path().to_string_lossy(),
                "cred_dir": cred_dir.to_string_lossy(),
                "state_dir": self.ctx.state_dir.to_string_lossy(),
            }
        })
    }

    /// Atomically update `mingyue.json` + `mingyue.secrets.json` + `policy.json` and hot-reload in memory!
    pub fn config_update(&self, patch: &Map<String, Value>) -> Value {
        if self.ctx.demo {
            // In demo sandbox, apply in-memory overrides without touching user's real `mingyue.json`
            if let Some(pol) = patch.get("policy").and_then(Value::as_object) {
                self.ctx.policy.update(pol);
            }
            if let Some(done) = patch.get("oobe_completed").and_then(Value::as_bool) {
                self.set_oobe_completed(done);
            }
            self.ctx.dirty.bump_state();
            return json!({"ok": true, "demo": true});
        }

        let cfg_path = self.config_file_path();
        let sec_path = self.secrets_file_path();
        let disk_base = read_json_file(&cfg_path).unwrap_or_else(|| {
            let mut d = defaults_json();
            if let Some(lo) = d.get_mut("llm").and_then(Value::as_object_mut) {
                lo.remove("api_key");
            }
            d
        });

        let mut merged_disk = disk_base;
        for section in ["org", "town", "routines", "dashboard"] {
            if let Some(sub) = patch.get(section) {
                let prev = merged_disk
                    .get(section)
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                merged_disk[section] = merge_config(&prev, sub);
            }
        }
        if let Some(mode_str) = patch.get("mode").and_then(Value::as_str) {
            if mode_str == "observe" || mode_str == "live" {
                merged_disk["mode"] = json!(mode_str);
            }
        }

        // Handle `llm` section carefully: `api_key` goes ONLY to `mingyue.secrets.json`, NEVER `mingyue.json`!
        let mut updated_secret = false;
        if let Some(llm_patch) = patch.get("llm").and_then(Value::as_object) {
            let mut clean_llm_patch = llm_patch.clone();
            let clear_key = clean_llm_patch
                .remove("clear_api_key")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let incoming_key = clean_llm_patch
                .remove("api_key")
                .and_then(|v| v.as_str().map(str::to_string));

            let prev_llm = merged_disk.get("llm").cloned().unwrap_or_else(|| json!({}));
            let mut next_disk_llm = merge_config(&prev_llm, &Value::Object(clean_llm_patch));
            if let Some(lo) = next_disk_llm.as_object_mut() {
                lo.remove("api_key");
            }
            merged_disk["llm"] = next_disk_llm;

            if clear_key {
                let mut sec_doc = read_json_file(&sec_path).unwrap_or_else(|| json!({}));
                sec_doc["llm"] = json!({ "api_key": "" });
                if let Ok(txt) = serde_json::to_string_pretty(&sec_doc) {
                    let _ = atomic_write_private_str(&sec_path, &txt);
                }
                updated_secret = true;
            } else if let Some(k) = incoming_key {
                let kt = k.trim();
                if !kt.is_empty() && !kt.contains("••••") {
                    let mut sec_doc = read_json_file(&sec_path).unwrap_or_else(|| json!({}));
                    let prev_sec_llm = sec_doc.get("llm").cloned().unwrap_or_else(|| json!({}));
                    sec_doc["llm"] = merge_config(&prev_sec_llm, &json!({ "api_key": kt }));
                    if let Ok(txt) = serde_json::to_string_pretty(&sec_doc) {
                        let _ = atomic_write_private_str(&sec_path, &txt);
                    }
                    updated_secret = true;
                }
            }
        }

        // Write `mingyue.json` to a temp check or directly validate merged configuration
        if let Ok(txt) = serde_json::to_string_pretty(&merged_disk) {
            if let Err(e) = atomic_write_str(&cfg_path, &txt) {
                return json!({"ok": false, "error": format!("写入配置文件失败：{e}")});
            }
        }

        let validated = match load_config(&cfg_path, &sec_path) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": format!("配置校验未通过：{e}")}),
        };

        // Hot-apply in memory!
        if let Some(new_url) = validated
            .get("town")
            .and_then(|t| t.get("base_url"))
            .and_then(Value::as_str)
        {
            self.ctx.set_town_url(new_url);
        }
        *self.ctx.cfg.write() = validated.clone();

        if let Some(org) = validated.get("org").and_then(Value::as_object) {
            let name = org
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("星港商会");
            let prefix = org
                .get("slug_prefix")
                .and_then(Value::as_str)
                .unwrap_or("wt");
            let start = org.get("slug_start").and_then(Value::as_u64).unwrap_or(1) as usize;
            self.ctx.accounts.update_org(name, prefix, start);
        }

        self.brains.reload_base_llm();

        if let Some(pol) = patch.get("policy").and_then(Value::as_object) {
            self.ctx.policy.update(pol);
        }
        if let Some(done) = patch.get("oobe_completed").and_then(Value::as_bool) {
            self.set_oobe_completed(done);
        }

        self.ctx.bus.emit(
            "control",
            format!(
                "⚙️ 系统配置已热更新落盘{}",
                if updated_secret {
                    "（含 API 密钥更新）"
                } else {
                    ""
                }
            ),
            None,
            Some("user"),
            None,
            None,
        );
        self.ctx.dirty.bump_state();
        json!({"ok": true, "updated_secret": updated_secret})
    }

    /// Test connectivity and measure latency to a WhaleTown server URL.
    pub async fn town_test(&self, url_override: Option<&str>) -> Value {
        let base = url_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| self.ctx.town_url_str());

        if self.ctx.demo && url_override.is_none() {
            return json!({
                "ok": true,
                "latency_ms": 1,
                "base_url": base,
                "town_name": "鲸鲸小镇 · 演示沙盒",
                "season": "S1·春潮",
                "online_count": 7,
                "resident_count": 8,
                "grid_dim": 7,
            });
        }

        let Ok(http) = Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(6))
            .gzip(true)
            .build()
        else {
            return json!({"ok": false, "error": "HTTP 客户端初始化失败"});
        };

        let t0 = Instant::now();
        let url = format!("{base}/api/spectator/overview");
        match http
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(resp) => {
                let latency_ms = t0.elapsed().as_millis() as u64;
                let status = resp.status().as_u16();
                let doc: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                if status == 200 {
                    let town = doc.get("town").and_then(Value::as_object);
                    let world = doc.get("world").and_then(Value::as_object);
                    let town_name = town
                        .and_then(|t| t.get("name"))
                        .or_else(|| world.and_then(|w| w.get("name")))
                        .and_then(Value::as_str)
                        .unwrap_or("鲸鲸小镇");
                    let season = town
                        .and_then(|t| t.get("season"))
                        .or_else(|| world.and_then(|w| w.get("season")))
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let online = town
                        .and_then(|t| t.get("online_count"))
                        .or_else(|| world.and_then(|w| w.get("online_residents")))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let total = town
                        .and_then(|t| t.get("resident_count"))
                        .or_else(|| world.and_then(|w| w.get("total_residents")))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let dim = town
                        .and_then(|t| t.get("grid_dim"))
                        .and_then(Value::as_u64)
                        .unwrap_or(7);
                    json!({
                        "ok": true,
                        "latency_ms": latency_ms,
                        "base_url": base,
                        "town_name": town_name,
                        "season": season,
                        "online_count": online,
                        "resident_count": total,
                        "grid_dim": dim,
                    })
                } else {
                    json!({
                        "ok": false,
                        "latency_ms": latency_ms,
                        "error": format!("服务器返回 HTTP {status}"),
                    })
                }
            }
            Err(e) => json!({
                "ok": false,
                "error": format!("无法连接小镇服务器：{e}"),
            }),
        }
    }

    fn resolve_llm_probe_credentials(
        &self,
        payload: &Map<String, Value>,
    ) -> (String, String, String) {
        let cfg_llm = self
            .ctx
            .cfg
            .read()
            .get("llm")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let base_url = payload
            .get("base_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| cfg_llm.get("base_url").and_then(Value::as_str))
            .unwrap_or("https://api.deepseek.com")
            .to_string();
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| cfg_llm.get("model").and_then(Value::as_str))
            .unwrap_or("deepseek-chat")
            .to_string();
        let incoming_key = payload
            .get("api_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let api_key = if !incoming_key.is_empty() && !incoming_key.contains("••••") {
            incoming_key.to_string()
        } else {
            cfg_llm
                .get("api_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_default()
        };
        (base_url, model, api_key)
    }

    /// Live connectivity test for an OpenAI-compatible LLM endpoint (`POST /chat/completions`).
    pub async fn llm_test(&self, payload: &Map<String, Value>) -> Value {
        let (base_url, model, api_key) = self.resolve_llm_probe_credentials(payload);
        if api_key.is_empty() && !base_url.contains("127.0.0.1") && !base_url.contains("localhost")
        {
            return json!({"ok": false, "error": "请先填写 API Key（本地 Ollama 除外）"});
        }
        let eff_key = if api_key.is_empty() {
            "ollama".to_string()
        } else {
            api_key
        };
        // Probe with reasoning disabled: a connectivity test must measure a real
        // content token, not burn the whole 32-token budget on hidden reasoning.
        let probe_client = LlmClient::from_config(&json!({
            "base_url": base_url,
            "api_key": eff_key,
            "model": model,
            "temperature": 0.0,
            "max_tokens": 32,
            "reasoning_effort": "none",
            "timeout_sec": 25,
        }));
        let t0 = Instant::now();
        let msgs = vec![json!({"role": "user", "content": "Reply with the single word: OK"})];
        match probe_client.chat(&msgs, &[], None, Some(crate::llm::EFFORT_NONE), None).await {
            Ok((msg, _usage)) => {
                let latency_ms = t0.elapsed().as_millis() as u64;
                let finish = msg
                    .get("_finish")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let reply = msg
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                if reply.is_empty() {
                    json!({
                        "ok": false,
                        "latency_ms": latency_ms,
                        "model": model,
                        "finish_reason": finish,
                        "error": format!("模型返回空内容（finish_reason={finish}）；已强制 reasoning_effort=none，请检查 max_tokens 或网关兼容性"),
                    })
                } else {
                    json!({
                        "ok": true,
                        "latency_ms": latency_ms,
                        "model": model,
                        "finish_reason": finish,
                        "reply": reply,
                    })
                }
            }
            Err(err) => json!({
                "ok": false,
                "latency_ms": t0.elapsed().as_millis() as u64,
                "error": err.to_string(),
            }),
        }
    }

    /// Fetch available models from `{base_url}/v1/models` for dropdown selection.
    pub async fn llm_models(&self, payload: &Map<String, Value>) -> Value {
        let (base_url, _, api_key) = self.resolve_llm_probe_credentials(payload);
        let v1 = normalize_v1_url(&base_url);
        if v1.is_empty() {
            return json!({"ok": false, "error": "Base URL 不能为空"});
        }
        let Ok(http) = Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .build()
        else {
            return json!({"ok": false, "error": "HTTP 客户端初始化失败"});
        };

        let mut req = http
            .get(format!("{v1}/models"))
            .header("Accept", "application/json");
        if !api_key.is_empty() {
            req = req.bearer_auth(&api_key);
        }
        match req.send().await {
            Ok(resp) => {
                let st = resp.status().as_u16();
                let doc: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                if st != 200 {
                    return json!({"ok": false, "error": format!("拉取模型列表返回 HTTP {st}")});
                }
                let mut models: Vec<String> = doc
                    .get("data")
                    .or_else(|| doc.get("models"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| {
                                m.get("id")
                                    .or_else(|| m.get("name"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                models.sort();
                models.dedup();
                json!({
                    "ok": true,
                    "models": models,
                })
            }
            Err(e) => json!({
                "ok": false,
                "error": format!("拉取模型列表失败：{e}"),
            }),
        }
    }

    /// Import one or more resident credentials (`permanent_token` or `<slug>.json` objects),
    /// verifying against `GET /me` and immediately activating them in `CredentialStore` + `Roster`.
    pub async fn cred_import(&self, payload: &Map<String, Value>) -> Value {
        let skip_verify = payload
            .get("skip_verify")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let default_lane = payload
            .get("lane")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("park");

        let raw_items: Vec<Value> =
            if let Some(arr) = payload.get("items").and_then(Value::as_array) {
                arr.clone()
            } else {
                vec![Value::Object(payload.clone())]
            };

        let cred_dir = self.ctx.accounts.cred_dir();
        let _ = fs::create_dir_all(cred_dir);

        let mut imported = Vec::new();
        let mut errors = Vec::new();

        for item in raw_items {
            let Some(io) = item.as_object() else {
                errors.push("凭证条目必须是 JSON 对象".to_string());
                continue;
            };
            let Some(tok) = io
                .get("permanent_token")
                .or_else(|| io.get("token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                errors.push("缺少 permanent_token".to_string());
                continue;
            };

            let mut rid = io
                .get("resident_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut nick = io
                .get("nickname")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if !skip_verify {
                let me_out = self
                    .ctx
                    .client
                    .execute_raw(Method::GET, "/me", Some(tok), None, None, None)
                    .await;
                if me_out.ok {
                    // 响应可能为 null/数组：非对象时 `get` 恒返回 None，若退回
                    // `&me_out.body` 会让后续字段提取静默失效；此时直接退回条目自带值。
                    let me_obj = me_out
                        .body
                        .as_object()
                        .map(|o| o.get("resident").filter(|x| x.is_object()).unwrap_or(&me_out.body));
                    if let Some(me_obj) = me_obj {
                        if let Some(r_str) = me_obj.get("resident_id").and_then(Value::as_str) {
                            rid = Some(r_str.to_string());
                        }
                        if let Some(n_str) = me_obj.get("nickname").and_then(Value::as_str) {
                            nick = Some(n_str.to_string());
                        }
                    }
                } else {
                    let code = me_out
                        .error
                        .as_ref()
                        .map(|e| e.code.as_str())
                        .unwrap_or("ERR");
                    // VOLUNTARY_OFFLINE / STARVED_OFFLINE still proves the token is authentic!
                    if code != "VOLUNTARY_OFFLINE" && code != "STARVED_OFFLINE" {
                        let msg = me_out
                            .error
                            .map(|e| format!("{} {}", e.code, e.message))
                            .unwrap_or_else(|| format!("HTTP {}", me_out.status));
                        errors.push(format!("Token 校验未通过（{}）：{msg}", mask_secret(tok)));
                        continue;
                    }
                }
            }

            let chosen_slug = match io
                .get("slug")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => match CredentialStore::validate_slug(s) {
                    Ok(valid) => valid.to_string(),
                    Err(e) => {
                        errors.push(e.to_string());
                        continue;
                    }
                },
                None => self.ctx.accounts.allocate_next_slug(),
            };

            let target_lane = io
                .get("lane")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_lane);

            let doc = json!({
                "slug": chosen_slug,
                "resident_id": rid,
                "nickname": nick.clone().unwrap_or_else(|| chosen_slug.clone()),
                "permanent_token": tok,
                "created_at": io.get("created_at").and_then(Value::as_str).map(str::to_string).unwrap_or_else(fmt_ymdhms_now),
            });

            let path = cred_dir.join(format!("{chosen_slug}.json"));
            if let Ok(txt) = serde_json::to_string_pretty(&doc) {
                if let Err(e) = atomic_write_private_str(&path, &txt) {
                    errors.push(format!("保存 {chosen_slug}.json 失败：{e}"));
                    continue;
                }
            }

            let _ = self.ctx.cred_store.force_reload();
            self.ctx.roster.add_new_resident(&chosen_slug, target_lane);
            self.ctx.world.sweep_soon(&chosen_slug, true);

            imported.push(json!({
                "slug": chosen_slug,
                "rid": rid,
                "nickname": nick.unwrap_or_else(|| chosen_slug.clone()),
                "lane": target_lane,
            }));
        }

        if !imported.is_empty() {
            self.ctx.bus.emit(
                "control",
                format!("🔑 导入并激活了 {} 个居民凭证", imported.len()),
                None,
                Some("user"),
                None,
                None,
            );
            self.ctx.dirty.bump_state();
            self.ctx.dirty.bump_assets();
        }

        json!({
            "ok": errors.is_empty() || !imported.is_empty(),
            "imported": imported,
            "errors": errors,
        })
    }

    /// Safely archive a resident credential into `credentials/retired/<slug>.json` (never deletes permanent tokens!).
    pub fn cred_retire(&self, slug: &str) -> Value {
        let Ok(clean_slug) = CredentialStore::validate_slug(slug) else {
            return json!({"ok": false, "error": "非法账号标识"});
        };
        let cred_dir = self.ctx.accounts.cred_dir();
        let src = cred_dir.join(format!("{clean_slug}.json"));
        if !src.exists() {
            return json!({"ok": false, "error": format!("未找到凭证 {clean_slug}.json")});
        }
        let retired_dir = cred_dir.join("retired");
        let _ = fs::create_dir_all(&retired_dir);
        let dst = retired_dir.join(format!("{clean_slug}.json"));
        if let Err(e) = fs::rename(&src, &dst) {
            return json!({"ok": false, "error": format!("归档凭证失败：{e}")});
        }
        let _ = self.ctx.cred_store.force_reload();
        self.ctx.roster.remove_resident(clean_slug);
        self.ctx.bus.emit(
            "control",
            format!("📦 已将居民 {clean_slug} 移入退役保险箱（credentials/retired/）"),
            None,
            Some("user"),
            Some(clean_slug),
            None,
        );
        json!({"ok": true, "slug": clean_slug})
    }

    /// Restore a retired resident credential from `credentials/retired/<slug>.json`.
    pub fn cred_restore(&self, slug: &str, lane: &str) -> Value {
        let Ok(clean_slug) = CredentialStore::validate_slug(slug) else {
            return json!({"ok": false, "error": "非法账号标识"});
        };
        let cred_dir = self.ctx.accounts.cred_dir();
        let src = cred_dir.join("retired").join(format!("{clean_slug}.json"));
        if !src.exists() {
            return json!({"ok": false, "error": format!("退役箱中未找到 {clean_slug}.json")});
        }
        let dst = cred_dir.join(format!("{clean_slug}.json"));
        // Move the credential back only after the resident is restored, so a failure here
        // cannot leave the file out of the retired box while the resident stays missing.
        // Validate JSON first; the final rename inside `cred_dir` is atomic on the same FS.
        let bytes = match fs::read(&src) {
            Ok(b) => b,
            Err(e) => return json!({"ok": false, "error": format!("读取退役凭证失败：{e}")}),
        };
        if let Err(e) = serde_json::from_slice::<Value>(&bytes) {
            return json!({"ok": false, "error": format!("退役凭证不是合法 JSON：{e}")});
        }
        let _ = self.ctx.cred_store.force_reload();
        let target_lane = if lane.is_empty() { "park" } else { lane };
        self.ctx.roster.add_new_resident(clean_slug, target_lane);
        if let Err(e) = fs::rename(&src, &dst) {
            self.ctx.roster.remove_resident(clean_slug);
            let _ = self.ctx.cred_store.force_reload();
            return json!({"ok": false, "error": format!("恢复凭证失败（已回滚居民）：{e}")});
        }
        let _ = self.ctx.cred_store.force_reload();
        self.ctx.world.sweep_soon(clean_slug, true);
        self.ctx.bus.emit(
            "control",
            format!("♻️ 已从退役箱恢复居民 {clean_slug} → 业务线 {target_lane}"),
            Some(target_lane),
            Some("user"),
            Some(clean_slug),
            None,
        );
        json!({"ok": true, "slug": clean_slug})
    }

    /// One-tap safe emergency work orders from Resident Dossier (`wake`, `sleep`, `pay_tax`).
    pub fn quick_wo(&self, payload: &Map<String, Value>) -> Value {
        let slug = payload
            .get("slug")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let kind = payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(r) = self.ctx.roster.get_resident(slug) else {
            return json!({"ok": false, "error": format!("未找到居民 {slug}")});
        };

        let spec = match kind {
            "wake" => json!({
                "acct": r.slug,
                "why": "老板在看板点击「立即唤醒」tape:ui",
                "budget": { "coins": 0, "toll": 0, "moves": 0 },
                "pre": [],
                "do": [{ "wake": {} }],
                "post": [],
                "deadline_min": 5,
            }),
            "sleep" => json!({
                "acct": r.slug,
                "why": "老板在看板点击「主动休眠」tape:ui",
                "budget": { "coins": 0, "toll": 0, "moves": 0 },
                "pre": [],
                "do": [{ "sleep": {} }],
                "post": [],
                "deadline_min": 5,
            }),
            "pay_tax" => {
                let explicit_grid = payload
                    .get("grid")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let grids_to_pay: Vec<String> = if let Some(g) = explicit_grid {
                    vec![g]
                } else {
                    let freshest = self.ctx.roster.freshest_grids();
                    freshest
                        .into_iter()
                        .filter(|(gid, gw)| {
                            !gid.starts_with("starter:")
                                && gw.get("owner_slug").and_then(Value::as_str)
                                    == Some(r.slug.as_str())
                                && !matches!(
                                    gw.get("tax_status")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_ascii_uppercase()
                                        .as_str(),
                                    "PAID" | "EXEMPT"
                                )
                        })
                        .take(3)
                        .map(|(gid, _)| gid)
                        .collect()
                };
                if grids_to_pay.is_empty() {
                    return json!({"ok": false, "error": format!("{slug} 名下暂无待缴地税的私地")});
                }
                let steps: Vec<Value> = grids_to_pay
                    .iter()
                    .map(|gid| json!({ "pay_tax": { "grid": gid } }))
                    .collect();
                json!({
                    "acct": r.slug,
                    "why": format!("老板在看板一键缴清地税：{} tape:tax", grids_to_pay.join(",")),
                    "budget": { "coins": 300, "toll": 0, "moves": 0 },
                    "pre": [],
                    "do": steps,
                    "post": ["me.coins >= 0"],
                    "deadline_min": 5,
                })
            }
            other => {
                return json!({"ok": false, "error": format!("不支持的快捷工单类型 {other}")});
            }
        };

        self.ctx
            .engine
            .submit(&spec, &r.lane, "user", true, Some(0))
    }

    /// Export either a sanitized community tactic `"template"` (0 secrets/tokens) or a `"full"` cross-device migration bundle.
    pub fn backup_export(&self, kind: &str) -> Value {
        let is_full = kind == "full";
        let cfg = self.ctx.cfg.read().clone();
        let mut clean_cfg = cfg.clone();
        if let Some(lo) = clean_cfg.get_mut("llm").and_then(Value::as_object_mut) {
            lo.remove("api_key");
        }
        if !is_full {
            if let Some(lanes) = clean_cfg.get_mut("lanes").and_then(Value::as_array_mut) {
                for ln in lanes {
                    let is_park = ln.get("id").and_then(Value::as_str) == Some("park");
                    ln["residents"] = if is_park { json!(["*"]) } else { json!([]) };
                }
            }
            let mut clean_pol = self.ctx.policy.public();
            if let Some(po) = clean_pol.as_object_mut() {
                po.insert("reserved_grids".into(), json!([]));
                po.insert("warehouse_products".into(), json!({}));
            }
            return json!({
                "ok": true,
                "bundle": {
                    "format": "mingyue-backup-v2",
                    "kind": "template",
                    "exported_at": fmt_ymdhms_now(),
                    "org": clean_cfg.get("org"),
                    "lanes": clean_cfg.get("lanes"),
                    "routines": clean_cfg.get("routines"),
                    "policy": clean_pol,
                    "goals": self.ctx.team.goals(),
                }
            });
        }

        // Full cross-device migration bundle (PC <-> Android APK)
        let mut creds = Vec::new();
        let cred_dir = self.ctx.accounts.cred_dir();
        if let Ok(rd) = fs::read_dir(cred_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    if let Some(doc) = read_json_file(&p) {
                        creds.push(doc);
                    }
                }
            }
        }
        let mut memories = BTreeMap::new();
        for lid in self.ctx.roster.lane_ids() {
            memories.insert(lid.clone(), self.ctx.memory.get(&lid));
        }
        let secrets_doc = read_json_file(&self.secrets_file_path()).unwrap_or_else(|| json!({}));
        let assign_doc = read_json_file(&self.ctx.state_dir.join("assignments.json"))
            .unwrap_or_else(|| json!({}));
        let agents_doc =
            read_json_file(&self.ctx.state_dir.join("agents.json")).unwrap_or_else(|| json!({}));

        json!({
            "ok": true,
            "bundle": {
                "format": "mingyue-backup-v2",
                "kind": "full",
                "exported_at": fmt_ymdhms_now(),
                "mingyue_json": clean_cfg,
                "secrets_json": secrets_doc,
                "policy": self.ctx.policy.public(),
                "goals": self.ctx.team.goals(),
                "assignments": assign_doc,
                "agents": agents_doc,
                "credentials": creds,
                "memory": memories,
            }
        })
    }

    /// Restore a `"template"` or `"full"` backup bundle atomically.
    pub fn backup_import(&self, bundle: &Map<String, Value>) -> Value {
        if bundle.get("format").and_then(Value::as_str) != Some("mingyue-backup-v2") {
            return json!({"ok": false, "error": "备份文件格式不匹配（需要 mingyue-backup-v2）"});
        }
        let kind = bundle
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("template");

        if kind == "full" {
            if let Some(mj) = bundle.get("mingyue_json") {
                if let Ok(txt) = serde_json::to_string_pretty(mj) {
                    let _ = atomic_write_str(&self.config_file_path(), &txt);
                }
            }
            if let Some(sj) = bundle.get("secrets_json") {
                if let Ok(txt) = serde_json::to_string_pretty(sj) {
                    let _ = atomic_write_private_str(&self.secrets_file_path(), &txt);
                }
            }
            if let Some(pol) = bundle.get("policy").and_then(Value::as_object) {
                self.ctx.policy.update(pol);
            }
            if let Some(asg) = bundle.get("assignments") {
                if let Ok(txt) = serde_json::to_string_pretty(asg) {
                    let _ = atomic_write_str(&self.ctx.state_dir.join("assignments.json"), &txt);
                }
            }
            if let Some(ags) = bundle.get("agents") {
                if let Ok(txt) = serde_json::to_string_pretty(ags) {
                    let _ = atomic_write_str(&self.ctx.state_dir.join("agents.json"), &txt);
                }
            }
            if let Some(creds) = bundle.get("credentials").and_then(Value::as_array) {
                let cred_dir = self.ctx.accounts.cred_dir();
                let _ = fs::create_dir_all(cred_dir);
                let mut cred_skipped = 0usize;
                for c in creds {
                    let Some(slug) = c.get("slug").and_then(Value::as_str) else {
                        cred_skipped += 1;
                        eprintln!("[settings] backup_import: 凭据缺少 slug，已跳过 index={cred_skipped}");
                        continue;
                    };
                    if let Err(e) = CredentialStore::validate_slug(slug) {
                        cred_skipped += 1;
                        eprintln!(
                            "[settings] backup_import: 凭据 slug 非法，已跳过 slug={slug} err={e}"
                        );
                        continue;
                    }
                    if let Ok(txt) = serde_json::to_string_pretty(c) {
                        let _ = atomic_write_private_str(
                            &cred_dir.join(format!("{slug}.json")),
                            &txt,
                        );
                    }
                }
                if cred_skipped > 0 {
                    eprintln!(
                        "[settings] backup_import: 共 {} 条凭据因 slug 缺失/非法被跳过",
                        cred_skipped
                    );
                }
                let _ = self.ctx.cred_store.force_reload();
                for s in self.ctx.cred_store.slugs() {
                    if self.ctx.roster.get_resident(&s).is_none() {
                        self.ctx.roster.add_new_resident(&s, "park");
                    }
                    self.ctx.world.sweep_soon(&s, true);
                }
            }
            if let Ok(validated) = load_config(&self.config_file_path(), &self.secrets_file_path())
            {
                if let Some(new_url) = validated
                    .get("town")
                    .and_then(|t| t.get("base_url"))
                    .and_then(Value::as_str)
                {
                    self.ctx.set_town_url(new_url);
                }
                *self.ctx.cfg.write() = validated;
                self.brains.reload_base_llm();
            }
            self.set_oobe_completed(true);
            self.ctx.bus.emit(
                "control",
                "📦 已成功导入完整跨端迁徙包并激活凭证",
                None,
                Some("user"),
                None,
                None,
            );
            self.ctx.dirty.bump_state();
            self.ctx.dirty.bump_assets();
            return json!({"ok": true, "kind": "full"});
        }

        // Template import
        let mut patch = Map::new();
        for k in ["org", "routines", "policy"] {
            if let Some(v) = bundle.get(k) {
                patch.insert(k.to_string(), v.clone());
            }
        }
        let res = self.config_update(&patch);
        self.ctx.bus.emit(
            "control",
            "📐 已导入战术模板配置",
            None,
            Some("user"),
            None,
            None,
        );
        res
    }
}

#[cfg(test)]
mod normalize_v1_url_tests {
    use super::normalize_v1_url;

    #[test]
    fn appends_v1_to_bare_host() {
        assert_eq!(
            normalize_v1_url("https://api.deepseek.com/"),
            "https://api.deepseek.com/v1"
        );
        assert_eq!(
            normalize_v1_url(" http://127.0.0.1:11434 "),
            "http://127.0.0.1:11434/v1"
        );
    }

    #[test]
    fn keeps_existing_version_segment() {
        assert_eq!(
            normalize_v1_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_v1_url("https://gw.example.com/v1/"),
            "https://gw.example.com/v1"
        );
        assert_eq!(
            normalize_v1_url("https://gw.example.com/v1/openai"),
            "https://gw.example.com/v1/openai"
        );
        assert_eq!(
            normalize_v1_url("https://gw.example.com/v2beta"),
            "https://gw.example.com/v2beta/v1"
        );
    }

    #[test]
    fn ignores_non_version_v_segments() {
        assert_eq!(
            normalize_v1_url("https://gw.example.com/v1x"),
            "https://gw.example.com/v1x/v1"
        );
        assert_eq!(
            normalize_v1_url("https://gw.example.com/v"),
            "https://gw.example.com/v/v1"
        );
        assert_eq!(normalize_v1_url(""), "");
    }
}
