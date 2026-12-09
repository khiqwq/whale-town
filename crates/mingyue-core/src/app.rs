//! Top-level `MingyueApp` orchestrator assembling `HubContext`, `ToolRegistry`, `RoutineRunner`,
//! `Brains`, `McpServer`, and optional `MockServer` (`--demo`), and serving all 27 `/team/control` actions.

use crate::accounts::Accounts;
use crate::brain::Brains;
use crate::bus::Bus;
use crate::config::{ensure_magpie_file, load_config, write_example_config};
use crate::context::HubContext;
use crate::engine::Engine;
use crate::inbox::Inbox;
use crate::mcp::{default_mcp_token_file, McpServer};
use crate::memory::Memory;
use crate::mock_game::{MockServer, MockWorld};
use crate::policy::Policy;
use crate::possess::{LeaseHolder, Possession, WakeEntry};
use crate::roster::Roster;
use crate::routines::RoutineRunner;
use crate::team::{trigger_label, trigger_names_json, Team, TRIGGERS};
use crate::tools::ToolRegistry;
use crate::util::{now_sec, read_json_file, DirtyTracker};
use crate::world_cache::WorldCache;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::watch;
use wt_protocol::{ClientConfig, CredentialStore, WhaleClient};
use wt_wo::{atomic_write_str, WoConfig, WoExecutor};

#[derive(Debug, Clone)]
pub struct AppOptions {
    pub repo_root: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    pub secrets_file: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub cred_dir: Option<PathBuf>,
    pub mcp_token_file: Option<PathBuf>,
    pub demo: bool,
    pub demo_speed: f64,
    pub mode_override: Option<String>,
    pub no_llm: bool,
    pub advertised_mcp_url: String,
}

impl Default for AppOptions {
    fn default() -> Self {
        let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            repo_root,
            data_dir: None,
            config_file: None,
            secrets_file: None,
            state_dir: None,
            cred_dir: None,
            mcp_token_file: None,
            demo: false,
            demo_speed: 1.0,
            mode_override: None,
            no_llm: false,
            advertised_mcp_url: "http://127.0.0.1:8787/mcp".to_string(),
        }
    }
}

/// Only accept a single filename stem for receipt lookups. This blocks `../` / absolute-path
/// traversal from the unauthenticated `/team/receipt/{wo_id}` route into `state/wo/done`.
fn is_safe_receipt_id(wo_id: &str) -> bool {
    if wo_id.is_empty() || wo_id.len() > 96 {
        return false;
    }
    let mut chars = wo_id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub struct MingyueApp {
    pub ctx: Arc<HubContext>,
    pub tools: Arc<ToolRegistry>,
    pub routines: Arc<RoutineRunner>,
    pub brains: Arc<Brains>,
    pub mcp: Arc<McpServer>,
    pub mock_world: Option<Arc<MockWorld>>,
    mock_server: Mutex<Option<MockServer>>,
    mcp_url: RwLock<String>,
    config_file: PathBuf,
    secrets_file: PathBuf,
    mode_file: PathBuf,
    shutdown_tx: watch::Sender<bool>,
    server_shutdown_cb: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl MingyueApp {
    pub async fn start(opts: AppOptions) -> Result<Arc<Self>, String> {
        let explicit_data_dir = opts.data_dir.is_some();
        let repo_root = crate::util::resolve_writable_data_dir(opts.repo_root, opts.data_dir);
        let explicit_cfg = opts.config_file.as_ref().map_or(false, |p| p.exists());
        let config_file = opts
            .config_file
            .unwrap_or_else(|| repo_root.join("mingyue.json"));
        let secrets_file = opts
            .secrets_file
            .unwrap_or_else(|| repo_root.join("mingyue.secrets.json"));

        let state_dir = opts.state_dir.clone().unwrap_or_else(|| {
            if opts.demo {
                repo_root.join("state").join("mingyue-demo")
            } else {
                repo_root.join("state").join("mingyue")
            }
        });
        let _ = fs::create_dir_all(&state_dir);

        if !opts.demo && !config_file.exists() {
            let _ = write_example_config(&config_file);
        }
        if !opts.demo {
            ensure_magpie_file(Some(&crate::config::default_magpie_file()));
        }

        // In `--demo` sandbox mode, isolate from live `mingyue.json` / `mingyue.secrets.json` unless explicitly passed
        let cfg = if opts.demo && !explicit_cfg {
            let mut dcfg = crate::config::demo_defaults_json();
            if let Ok(env_key) = std::env::var("DEEPSEEK_API_KEY") {
                if std::env::var_os("MINGYUE_DEMO_LLM").is_some() && !env_key.trim().is_empty() {
                    if let Some(llm_obj) = dcfg.get_mut("llm").and_then(Value::as_object_mut) {
                        llm_obj.insert("api_key".to_string(), json!(env_key.trim()));
                    }
                }
            }
            dcfg
        } else {
            load_config(&config_file, &secrets_file)?
        };

        // Start embedded MockServer in `--demo` mode
        let (mock_world, mock_server, town_url, cred_dir) = if opts.demo {
            let mw = MockWorld::new(opts.demo_speed);
            let cdir = opts
                .cred_dir
                .unwrap_or_else(|| state_dir.join("credentials"));
            mw.write_creds(&cdir);
            let ms = MockServer::start(mw.clone()).await?;
            let url = ms.base_url.clone();
            (Some(mw), Some(ms), url, cdir)
        } else {
            let url = cfg
                .get("town")
                .and_then(|t| t.get("base_url"))
                .and_then(Value::as_str)
                .unwrap_or("https://whaletown.gerdor.top")
                .trim_end_matches('/')
                .to_string();
            let cdir = opts
                .cred_dir
                .unwrap_or_else(|| repo_root.join("credentials"));
            let _ = fs::create_dir_all(&cdir);
            (None, None, url, cdir)
        };

        // Determine initial mode (`mode_override` > `mode.json` > `demo="live"` > `cfg.mode`)
        let mode_file = state_dir.join("mode.json");
        let saved_mode = if !opts.demo {
            read_json_file(&mode_file)
                .and_then(|v| v.get("mode").and_then(Value::as_str).map(str::to_string))
                .filter(|m| m == "live" || m == "observe")
        } else {
            None
        };
        let initial_mode = opts
            .mode_override
            .filter(|m| m == "live" || m == "observe")
            .or(saved_mode)
            .unwrap_or_else(|| {
                if opts.demo {
                    "live".to_string()
                } else {
                    cfg.get("mode")
                        .and_then(Value::as_str)
                        .unwrap_or("observe")
                        .to_string()
                }
            });

        let dirty = Arc::new(DirtyTracker::new());
        let bus = Arc::new(Bus::new(Some(state_dir.join("events.jsonl")), 800));
        let policy = Arc::new(Policy::new(&state_dir, dirty.clone()));
        let world = Arc::new(WorldCache::new(&state_dir, dirty.clone()));

        let cred_store = Arc::new(CredentialStore::try_new(&cred_dir).map_err(|e| {
            format!(
                "CredentialStore warm-up failed for {}: {e}",
                cred_dir.display()
            )
        })?);
        let client_cfg = ClientConfig::default()
            .with_base_url(&town_url)
            .with_backoff_scale(if opts.demo { 0.05 } else { 1.0 });
        let client =
            WhaleClient::new(client_cfg).map_err(|e| format!("WhaleClient init failed: {e}"))?;

        let initial_slugs = cred_store.slugs();
        let roster = Arc::new(Roster::new(
            cfg.clone(),
            &initial_slugs,
            &state_dir,
            dirty.clone(),
        ));
        let team = Arc::new(Team::new(
            &state_dir,
            bus.clone(),
            roster.clone(),
            dirty.clone(),
        ));
        let memory = Arc::new(Memory::new(&state_dir, dirty.clone()));
        let inbox = Arc::new(Inbox::new(
            client.clone(),
            cred_store.clone(),
            roster.clone(),
        ));
        let possess = Possession::new(
            &state_dir,
            bus.clone(),
            roster.clone(),
            policy.clone(),
            dirty.clone(),
            45.0,
        );

        // In standard layout (`repo_root/state/mingyue`), keep `wt_wo` receipts under `repo_root/state/wo/done`
        // matching Python `wo.py`; in demo or custom isolated test `state_dir`, place under `state_dir`.
        let wo_root_state =
            if !opts.demo && opts.state_dir.is_none() && state_dir.ends_with("state/mingyue") {
                repo_root.join("state")
            } else {
                state_dir.clone()
            };
        let spawn_block = cfg
            .get("org")
            .and_then(|o| o.get("spawn_block"))
            .and_then(Value::as_str)
            .unwrap_or("3,3")
            .to_string();

        let wo_cfg = WoConfig::from_env()
            .with_repo_root(&repo_root)
            .with_state_dir(&wo_root_state)
            .with_cred_dir(&cred_dir)
            .with_base_url(&town_url)
            .with_backoff_scale(if opts.demo { 0.05 } else { 1.0 })
            .with_spawn_block(spawn_block);

        // Startup recovery for leftover `state/exams/*.q.json` snapshots: verify the
        // recorded sha256, roll back corrupt ones to the previous stable copy, and
        // mark still-live unfinished exams as `recovery` so they can be resumed
        // instead of silently expiring.  Never fatal: a broken exams dir must not
        // stop the app from booting.
        {
            let _ = fs::create_dir_all(&wo_cfg.paths.exams_dir);
            let stats = wt_wo::recover_at_startup(&wo_cfg.paths.exams_dir, wt_wo::now_epoch_f64() as i64);
            if stats.marked_recovery > 0
                || stats.rolled_back > 0
                || stats.quarantined > 0
                || stats.unreadable > 0
            {
                eprintln!(
                    "exam-recovery: scanned={} recovery={} rolled_back={} quarantined={} expired={} unreadable={}",
                    stats.scanned,
                    stats.marked_recovery,
                    stats.rolled_back,
                    stats.quarantined,
                    stats.expired,
                    stats.unreadable
                );
            }
        }

        let wo_executor = WoExecutor::with_shared(wo_cfg, client.clone(), cred_store.clone());

        let engine = Engine::new(
            wo_executor,
            &initial_mode,
            &state_dir,
            bus.clone(),
            roster.clone(),
            policy.clone(),
            world.clone(),
            dirty.clone(),
        );

        let org_obj = cfg.get("org").and_then(Value::as_object);
        let org_name = org_obj
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("星港商会")
            .to_string();
        let slug_prefix = org_obj
            .and_then(|o| o.get("slug_prefix"))
            .and_then(Value::as_str)
            .unwrap_or("wt")
            .to_string();
        let slug_start = org_obj
            .and_then(|o| o.get("slug_start"))
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;

        // Forward-declared LLM lookup closure wired once `Brains` is constructed
        let brains_slot: Arc<RwLock<Option<Arc<Brains>>>> = Arc::new(RwLock::new(None));
        let brains_for_acc = brains_slot.clone();
        let engine_for_acc = engine.clone();

        let accounts = Accounts::new(
            &state_dir,
            cred_dir,
            cred_store.clone(),
            client.clone(),
            bus.clone(),
            roster.clone(),
            team.clone(),
            policy.clone(),
            dirty.clone(),
            Arc::new(move |lane: &str| {
                brains_for_acc.read().as_ref().and_then(|b| b.llm_for(lane))
            }),
            Arc::new(move || engine_for_acc.mode()),
            org_name,
            slug_prefix,
            slug_start,
        );

        let ctx = HubContext::new(
            cfg,
            opts.demo,
            repo_root,
            state_dir.clone(),
            town_url,
            dirty,
            bus.clone(),
            cred_store,
            client,
            world.clone(),
            roster.clone(),
            policy.clone(),
            team.clone(),
            memory.clone(),
            inbox,
            possess.clone(),
            engine.clone(),
            accounts.clone(),
        );

        let tools = Arc::new(ToolRegistry::new_with_builtins());
        let routines = Arc::new(RoutineRunner::new_with_builtins());
        let brains = Brains::new(ctx.clone(), tools.clone(), opts.no_llm);
        *brains_slot.write() = Some(brains.clone());

        let mcp_token_path = opts.mcp_token_file.unwrap_or_else(|| {
            if opts.demo || explicit_data_dir {
                state_dir.join("mcp.json")
            } else {
                default_mcp_token_file()
            }
        });
        let mcp = McpServer::new(
            ctx.clone(),
            tools.clone(),
            &opts.advertised_mcp_url,
            mcp_token_path,
        );

        // Wire reactive callbacks (zero cyclic strong references)
        {
            let b_weak = Arc::downgrade(&brains);
            let poke_cb: crate::team::PokeCallback =
                Arc::new(move |lane: &str, reason: &str, delay: f64| {
                    if let Some(b) = b_weak.upgrade() {
                        b.poke(lane, reason, delay);
                    }
                });
            team.set_poke(poke_cb.clone());
            ctx.set_poke(poke_cb);
        }
        {
            let p_weak = Arc::downgrade(&possess);
            team.set_is_possessed(Arc::new(move |lane: &str| {
                p_weak.upgrade().map_or(false, |p| p.is_possessed(lane))
            }));
        }
        {
            let b_weak = Arc::downgrade(&brains);
            ctx.set_llm_for(Arc::new(move |lane: &str| {
                b_weak.upgrade().and_then(|b| b.llm_for(lane))
            }));
        }
        {
            let b_weak = Arc::downgrade(&brains);
            ctx.set_on_agent_created(Arc::new(move |lid: &str| {
                if let Some(b) = b_weak.upgrade() {
                    b.on_agent_created(lid);
                }
            }));
        }
        {
            let b_weak = Arc::downgrade(&brains);
            let mem_weak = Arc::downgrade(&memory);
            possess.set_on_release(Arc::new(
                move |lane: &str, holder: &LeaseHolder, summary: &str, pending: &[WakeEntry]| {
                    if !summary.trim().is_empty() {
                        if let Some(mem) = mem_weak.upgrade() {
                            let mins = ((now_sec() - holder.since) / 60.0).max(0.0) as i64;
                            let clip: String = summary.chars().take(1500).collect();
                            mem.add_conclusion_sync(
                                lane,
                                &format!(
                                    "【外部 agent「{}」接管了我 {mins} 分钟，交还时说】{clip}",
                                    holder.client
                                ),
                            );
                        }
                    }
                    if !pending.is_empty() {
                        if let Some(b) = b_weak.upgrade() {
                            let last_reason: String = pending
                                .last()
                                .map(|w| w.reason.chars().take(60).collect())
                                .unwrap_or_default();
                            b.poke(
                                lane,
                                &format!(
                                    "接管结束，补看接管期间的 {} 件事（最近：{last_reason}）",
                                    pending.len()
                                ),
                                5.0,
                            );
                        }
                    }
                },
            ));
        }
        {
            let t_weak = Arc::downgrade(&team);
            engine.set_on_failure(Arc::new(move |lane: &str, detail: &str| {
                if let Some(t) = t_weak.upgrade() {
                    t.fire("wo_failed", Some(lane), detail, 8.0, None);
                }
            }));
        }
        {
            let ctx_weak = Arc::downgrade(&ctx);
            engine.set_after_done(Arc::new(move |acct: &str| {
                if let Some(c) = ctx_weak.upgrade() {
                    c.world.sweep_soon(acct, true);
                    let acct_owned = acct.to_string();
                    tokio::spawn(async move {
                        c.sweep_one(&acct_owned).await;
                        if let Some(r) = c.roster.get_resident(&acct_owned) {
                            if let (Some(blk), Some(op)) = (r.block, r.last_op) {
                                let sum = op.get("summary").and_then(Value::as_str).unwrap_or("");
                                if sum.contains("挂单")
                                    || sum.contains("撤单")
                                    || sum.contains("成交")
                                {
                                    c.scan_market(&blk).await;
                                }
                            }
                        }
                    });
                }
            }));
        }
        {
            let ctx_weak = Arc::downgrade(&ctx);
            engine.set_on_system_notice(Arc::new(move |acct: &str, ntc: &Value| {
                if let Some(c) = ctx_weak.upgrade() {
                    let acct_owned = acct.to_string();
                    let ntc_owned = ntc.clone();
                    tokio::spawn(async move {
                        c.read_notices(&acct_owned, &ntc_owned).await;
                    });
                }
            }));
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        accounts.spawn_worker(shutdown_rx.clone());
        routines.spawn_all(ctx.clone(), shutdown_rx.clone());
        brains.spawn_scheduler(shutdown_rx);

        bus.emit(
            "system",
            format!(
                "🚀 溟月中枢 Rust 核心已启动（模式：{}，居民：{}，工具：{}）",
                if opts.demo {
                    "演示沙盒".to_string()
                } else {
                    initial_mode
                },
                roster.all_residents().len(),
                tools.len()
            ),
            None,
            Some("system"),
            None,
            None,
        );

        Ok(Arc::new(Self {
            ctx,
            tools,
            routines,
            brains,
            mcp,
            mock_world,
            mock_server: Mutex::new(mock_server),
            mcp_url: RwLock::new(opts.advertised_mcp_url),
            config_file,
            secrets_file,
            mode_file,
            shutdown_tx,
            server_shutdown_cb: RwLock::new(None),
        }))
    }

    pub fn config_file_path(&self) -> &std::path::Path {
        &self.config_file
    }

    pub fn secrets_file_path(&self) -> &std::path::Path {
        &self.secrets_file
    }

    pub fn mcp_url_str(&self) -> String {
        self.mcp_url.read().clone()
    }

    pub fn set_server_shutdown_cb(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.server_shutdown_cb.write() = Some(cb);
    }

    pub fn update_advertised_mcp_url(&self, url: String) {
        self.mcp.update_advertised_url(&url);
        *self.mcp_url.write() = url;
        self.ctx.dirty.bump_state();
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.ctx.engine.shutdown();
        self.ctx.world.save_blocks(true);
        if let Some(mut ms) = self.mock_server.lock().take() {
            ms.stop();
        }
    }

    fn save_mode(&self, mode: &str) {
        if self.ctx.demo {
            return;
        }
        let doc = json!({
            "mode": mode,
            "updated_at": now_sec(),
        });
        if let Ok(txt) = serde_json::to_string_pretty(&doc) {
            let _ = atomic_write_str(&self.mode_file, &txt);
        }
    }

    /// Build `(stable_state_map, volatile_state_map)` for `/team/state` so ETag calculation
    /// ignores `now`, `seq`, and `sweeps` while preserving 100% Dashboard v2 field compatibility.
    pub fn state_parts(&self) -> (Map<String, Value>, Map<String, Value>) {
        let lane_ids = self.ctx.roster.lane_ids();
        let mut triggers_map = Map::new();
        let mut unread_map = Map::new();
        let mut memory_map = Map::new();

        for lid in &lane_ids {
            triggers_map.insert(lid.clone(), json!(self.ctx.team.triggers(lid)));
            unread_map.insert(lid.clone(), json!(self.ctx.team.unread(lid).len()));
            let has_brain = self
                .ctx
                .roster
                .lane_clone(lid)
                .and_then(|l| l.get("brain").and_then(Value::as_bool))
                .unwrap_or(false);
            if has_brain {
                memory_map.insert(lid.clone(), self.ctx.memory.get(lid));
            }
        }

        let mut markets_map = Map::new();
        for (blk, m) in self.ctx.world.market.read().iter() {
            let buys: Vec<Value> = m
                .get("listings")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|x| {
                            x.get("side")
                                .and_then(Value::as_str)
                                .map_or(false, |s| s.starts_with("BUY"))
                        })
                        .take(12)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let merchs: Vec<Value> = m
                .get("merchants")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|x| x.get("block").and_then(Value::as_str) == Some(blk.as_str()))
                        .take(8)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            markets_map.insert(
                blk.clone(),
                json!({
                    "updated_at": m.get("updated_at").or_else(|| m.get("as_of")),
                    "via": m.get("via"),
                    "buys": buys,
                    "merchants": merchs,
                }),
            );
        }

        let mcp_url = self.mcp_url.read().clone();
        let mcp_file_str = self.mcp.token_path().to_string_lossy().to_string();

        let mut extra = Map::new();
        extra.insert("api".into(), json!(2));
        extra.insert("mode".into(), json!(self.ctx.engine.mode()));
        extra.insert("paused".into(), json!(self.ctx.engine.is_paused()));
        extra.insert("demo".into(), json!(self.ctx.demo));
        extra.insert("needs_oobe".into(), json!(self.needs_oobe()));
        extra.insert("oobe_completed".into(), json!(self.oobe_completed()));
        extra.insert("town".into(), json!(self.ctx.town_url_str()));
        extra.insert("org".into(), Value::Object(self.ctx.org()));
        extra.insert("brain".into(), self.brains.state());
        extra.insert("possess".into(), self.ctx.possess.public());
        extra.insert(
            "mcp".into(),
            json!({
                "url": mcp_url,
                "allowed": self.ctx.policy.get_bool("mcp_possess"),
                "token_file": mcp_file_str,
                "sessions": self.mcp.sessions_count(),
            }),
        );
        extra.insert("triggers".into(), Value::Object(triggers_map));
        extra.insert("trigger_names".into(), Value::Array(trigger_names_json()));
        extra.insert("goals".into(), Value::Array(self.ctx.team.goals()));
        extra.insert(
            "forum".into(),
            Value::String(self.ctx.world.forum_state.read().clone()),
        );
        extra.insert("unread".into(), Value::Object(unread_map));
        extra.insert("memory".into(), Value::Object(memory_map));
        extra.insert(
            "accounts".into(),
            Value::Array(self.ctx.accounts.recent_items(12)),
        );
        extra.insert("policy".into(), self.ctx.policy.public());
        extra.insert(
            "accounts_today".into(),
            json!(self.ctx.accounts.registered_today()),
        );
        extra.insert("engine".into(), self.ctx.engine.snapshot());
        extra.insert("started_at".into(), json!(self.ctx.started_at));
        extra.insert("markets".into(), Value::Object(markets_map));

        let stable = self.ctx.roster.state(extra);

        let mut volatile = Map::new();
        volatile.insert("now".into(), json!(now_sec()));
        volatile.insert(
            "sweeps".into(),
            json!(self.ctx.world.sweeps.load(Ordering::Relaxed)),
        );
        volatile.insert("seq".into(), json!(self.ctx.bus.seq()));

        (stable, volatile)
    }

    pub fn state(&self) -> Value {
        let (mut stable, volatile) = self.state_parts();
        for (k, v) in volatile {
            stable.insert(k, v);
        }
        Value::Object(stable)
    }

    pub fn assets(&self) -> Value {
        self.ctx.roster.assets()
    }

    pub fn blocks(&self) -> Value {
        let mut ours_rid: HashMap<String, String> = HashMap::new();
        for r in self.ctx.roster.all_residents() {
            if let Some(rid) = r.rid {
                ours_rid.insert(rid, r.slug);
            }
        }

        let mut out: BTreeMap<String, Map<String, Value>> = BTreeMap::new();

        for gw in self.ctx.roster.freshest_grids().into_values() {
            if gw.get("relation").and_then(Value::as_str) == Some("starter") {
                continue;
            }
            let Some(blk) = gw
                .get("block")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let entry = out.entry(blk.to_string()).or_insert_with(|| {
                json!({
                    "ours": {},
                    "authorized": {},
                    "others": {},
                    "live": false,
                })
                .as_object()
                .cloned()
                .unwrap_or_default()
            });
            let kind = gw
                .get("building")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("LAND");
            let owner = gw.get("owner").and_then(Value::as_str).unwrap_or("");
            let bucket = if ours_rid.contains_key(owner) {
                "ours"
            } else {
                "authorized"
            };
            if let Some(b_obj) = entry.get_mut(bucket).and_then(Value::as_object_mut) {
                let prev = b_obj.get(kind).and_then(Value::as_i64).unwrap_or(0);
                b_obj.insert(kind.to_string(), json!(prev + 1));
            }
        }

        for (bid, info) in self.ctx.world.blocks.read().iter() {
            let Some(io) = info.as_object() else { continue };
            let entry = out.entry(bid.clone()).or_insert_with(|| {
                json!({
                    "ours": {},
                    "authorized": {},
                    "others": {},
                    "live": false,
                })
                .as_object()
                .cloned()
                .unwrap_or_default()
            });

            let raw_res = io.get("residents_here").and_then(Value::as_array);
            let raw_blds = io.get("buildings").and_then(Value::as_array);
            let raw_roads = io
                .get("adjacent_roads")
                .cloned()
                .unwrap_or_else(|| json!([]));

            entry.insert("live".into(), json!(raw_res.is_some()));
            entry.insert(
                "updated_at".into(),
                io.get("updated_at").cloned().unwrap_or(Value::Null),
            );
            entry.insert("via".into(), io.get("via").cloned().unwrap_or(Value::Null));
            entry.insert("adjacent_roads".into(), raw_roads);
            entry.insert(
                "farm_plots".into(),
                io.get("farm_plots").cloned().unwrap_or_else(|| json!(0)),
            );
            entry.insert(
                "occupied".into(),
                io.get("occupied_grids_count")
                    .cloned()
                    .unwrap_or(Value::Null),
            );

            if let Some(res_arr) = raw_res {
                let mapped: Vec<Value> = res_arr
                    .iter()
                    .filter_map(|x| {
                        let mut xo = x.as_object()?.clone();
                        let rid = xo
                            .get("resident_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        xo.insert("ours".into(), json!(ours_rid.contains_key(&rid)));
                        xo.insert(
                            "slug".into(),
                            ours_rid
                                .get(&rid)
                                .map(|s| Value::String(s.clone()))
                                .unwrap_or(Value::Null),
                        );
                        Some(Value::Object(xo))
                    })
                    .collect();
                entry.insert("residents_here".into(), Value::Array(mapped));
            }

            let mut others = Map::new();
            if let Some(bld_arr) = raw_blds {
                let mut mapped_blds = Vec::new();
                for x in bld_arr {
                    let Some(mut xo) = x.as_object().cloned() else {
                        continue;
                    };
                    let owner_id = xo
                        .get("owner_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let is_ours = ours_rid.contains_key(&owner_id);
                    if !is_ours {
                        let tp = xo
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string();
                        let prev = others.get(&tp).and_then(Value::as_i64).unwrap_or(0);
                        others.insert(tp, json!(prev + 1));
                    }
                    xo.insert("ours".into(), json!(is_ours));
                    xo.insert(
                        "owner_slug".into(),
                        ours_rid
                            .get(&owner_id)
                            .map(|s| Value::String(s.clone()))
                            .unwrap_or(Value::Null),
                    );
                    mapped_blds.push(Value::Object(xo));
                }
                entry.insert("buildings".into(), Value::Array(mapped_blds));
            }
            entry.insert("others".into(), Value::Object(others));
        }

        serde_json::to_value(out).unwrap_or_else(|_| json!({}))
    }

    pub fn comms(&self, after_id: u64) -> Value {
        let msgs: Vec<Value> = self
            .ctx
            .team
            .recent(300)
            .into_iter()
            .filter(|m| m.get("id").and_then(Value::as_u64).unwrap_or(0) > after_id)
            .collect();
        let forum: Vec<Value> = self
            .ctx
            .world
            .forum_posts
            .read()
            .iter()
            .take(15)
            .cloned()
            .collect();
        let forum_state = self.ctx.world.forum_state.read().clone();
        json!({
            "messages": msgs,
            "forum": forum,
            "forum_state": forum_state,
        })
    }

    pub fn resident_detail(&self, slug: &str) -> Option<Value> {
        self.ctx.roster.get_resident(slug).map(|r| r.public(true))
    }

    pub fn receipt(&self, wo_id: &str) -> Option<Value> {
        if !is_safe_receipt_id(wo_id) {
            return None;
        }
        let paths = &self.ctx.engine.executor().config().paths;
        for dry in [false, true] {
            let p = paths.receipt_path(wo_id, dry);
            if p.exists() {
                if let Some(doc) = read_json_file(&p) {
                    return Some(doc);
                }
            }
        }
        None
    }

    /// Execute any of the **27** Dashboard `/team/control` actions (`100%` contract-compatible with `app.py`).
    pub async fn control(&self, body: &Value) -> Value {
        let Some(obj) = body.as_object() else {
            return json!({"ok": false, "error": "请求体必须是 JSON 对象"});
        };
        let act = obj.get("action").and_then(Value::as_str).unwrap_or("");
        let lane = obj.get("lane").and_then(Value::as_str).unwrap_or("");

        match act {
            "pause" => {
                self.ctx.engine.set_paused(true);
                self.brains.set_paused(true);
                self.ctx.bus.emit(
                    "control",
                    "⏸ 急停：暂停所有执行和思考（排队中的工单保留）",
                    None,
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "resume" => {
                self.ctx.engine.set_paused(false);
                self.brains.set_paused(false);
                self.ctx
                    .bus
                    .emit("control", "▶ 恢复运行", None, Some("user"), None, None);
                json!({"ok": true})
            }
            "pause_lane" => {
                if !self.brains.pause_lane(lane) {
                    return json!({"ok": false, "error": format!("找不到或不允许：{lane}")});
                }
                let lname = self.ctx.roster.lane_name(lane);
                self.ctx.bus.emit(
                    "control",
                    format!("⏸ 暂停「{lname}」的大脑"),
                    Some(lane),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "resume_lane" => {
                if !self.brains.resume_lane(lane) {
                    return json!({"ok": false, "error": format!("找不到或不允许：{lane}")});
                }
                let lname = self.ctx.roster.lane_name(lane);
                self.ctx.bus.emit(
                    "control",
                    format!("▶ 恢复「{lname}」的大脑"),
                    Some(lane),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "run_lane" => {
                if !self.ctx.roster.has_lane(lane) {
                    return json!({"ok": false, "error": format!("找不到或不允许：{lane}")});
                }
                self.brains.poke(lane, "老板在看板上点了「立即思考」", 0.5);
                json!({"ok": true})
            }
            "set_mode" => {
                let mode = obj.get("mode").and_then(Value::as_str).unwrap_or("");
                let confirm_ok = matches!(
                    obj.get("confirm").and_then(Value::as_str),
                    Some("我确认实盘" | "LIVE")
                );
                if mode == "live" && !confirm_ok {
                    return json!({"ok": false, "error": "切实盘必须带 confirm=我确认实盘 或 LIVE"});
                }
                if mode != "live" && mode != "observe" {
                    return json!({"ok": false, "error": "mode 只能是 live / observe"});
                }
                self.ctx.engine.set_mode(mode);
                self.save_mode(mode);
                self.ctx.bus.emit(
                    "control",
                    format!(
                        "模式切换为 {}，下次启动沿用",
                        if mode == "live" {
                            "实盘（工单真的执行）"
                        } else {
                            "观察（只演练）"
                        }
                    ),
                    None,
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "sweep" => {
                if let Some(slug) = obj
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.ctx.world.sweep_soon(slug, false);
                } else {
                    self.routines.request_sweep_all(&self.ctx, false);
                }
                json!({"ok": true})
            }
            "assign" => {
                let slug = obj.get("slug").and_then(Value::as_str).unwrap_or("");
                let old = match self.ctx.roster.assign(slug, lane) {
                    Ok(o) => o,
                    Err(e) => return json!({"ok": false, "error": e}),
                };
                let lname = self.ctx.roster.lane_name(lane);
                self.ctx.bus.emit(
                    "control",
                    format!("老板把 {slug} 调到「{lname}」"),
                    Some(lane),
                    Some("user"),
                    Some(slug),
                    None,
                );
                let has_brain = self
                    .ctx
                    .roster
                    .lane_clone(lane)
                    .and_then(|l| l.get("brain").and_then(Value::as_bool))
                    .unwrap_or(false);
                if old != lane && has_brain {
                    let old_name = self.ctx.roster.lane_name(&old);
                    let _ = self.ctx.team.send(
                        "boss",
                        lane,
                        &format!(
                            "我把 {slug} 调给你调遣（原来归「{old_name}」）。看看 ta 的状态，安排一下。"
                        ),
                        "directive",
                        None,
                    );
                }
                json!({"ok": true})
            }
            "say" => {
                let to = obj
                    .get("to")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if lane.is_empty() { "hub" } else { lane });
                let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                let reply_to = obj.get("reply_to").and_then(Value::as_u64);
                self.ctx.team.send("boss", to, text, "directive", reply_to)
            }
            "policy_set" => {
                let src = obj.get("fields").and_then(Value::as_object).unwrap_or(obj);
                let new_pol = self.ctx.policy.update(src);
                if src.contains_key("mcp_possess")
                    && new_pol.get("mcp_possess").and_then(Value::as_bool) == Some(false)
                {
                    self.ctx
                        .possess
                        .release_all("老板关掉了「允许外部 agent 接管」");
                }
                let desc = self.ctx.policy.describe(
                    self.ctx.accounts.registered_today(),
                    self.ctx.roster.brain_lanes_count(),
                );
                self.ctx.bus.emit(
                    "control",
                    format!("老板更新授权：{desc}"),
                    None,
                    Some("user"),
                    None,
                    Some(Value::Object(new_pol.clone())),
                );
                json!({"ok": true, "policy": new_pol})
            }
            "agent_create" => {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("新 agent");
                let color = obj
                    .get("color")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("#c58be8");
                let persona = obj.get("persona").and_then(Value::as_str).unwrap_or("");
                let duty = obj.get("duty").and_then(Value::as_str).unwrap_or("");
                let template = obj.get("template").and_then(Value::as_str).unwrap_or("all");
                let model = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let cadence_min = obj
                    .get("cadence_min")
                    .and_then(Value::as_i64)
                    .unwrap_or(30)
                    .clamp(1, 240);
                let daily_coins = obj
                    .get("daily_coins")
                    .and_then(Value::as_i64)
                    .unwrap_or(200)
                    .max(0);
                let lid = self.ctx.roster.create_agent(
                    name,
                    color,
                    persona,
                    duty,
                    template,
                    model,
                    cadence_min,
                    daily_coins,
                );
                self.ctx.notify_agent_created(&lid);
                let lname = self.ctx.roster.lane_name(&lid);
                self.ctx.bus.emit(
                    "control",
                    format!("新建 agent「{lname}」（{lid}）"),
                    Some(&lid),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true, "lane": lid})
            }
            "agent_update" => {
                let mut fields = Map::new();
                for k in [
                    "name",
                    "color",
                    "persona",
                    "duty",
                    "model",
                    "cadence_min",
                    "daily_coins",
                    "brain",
                    "triggers",
                    "verbs",
                    "max_tool_rounds",
                    "reasoning_effort",
                ] {
                    if let Some(v) = obj.get(k) {
                        let mut val = v.clone();
                        if k == "max_tool_rounds" {
                            val = v
                                .as_i64()
                                .filter(|&n| n > 0)
                                .map(|n| json!(n.clamp(1, 40)))
                                .unwrap_or(Value::Null);
                        } else if k == "reasoning_effort" {
                            let ok = v
                                .as_str()
                                .map_or(false, |s| matches!(s, "none" | "low" | "medium" | "high" | "max"));
                            if !ok {
                                val = Value::Null;
                            }
                        } else if k == "cadence_min" {
                            val = json!(v.as_i64().unwrap_or(30).clamp(1, 240));
                        } else if k == "daily_coins" {
                            val = json!(v.as_i64().unwrap_or(0).max(0));
                        }
                        fields.insert(k.to_string(), val);
                    }
                }
                if let Err(e) = self.ctx.roster.update_agent(lane, &fields) {
                    return json!({"ok": false, "error": e});
                }
                self.brains.refresh_roster_brain_models();
                if fields.contains_key("model")
                    || fields.contains_key("brain")
                    || fields.contains_key("triggers")
                    || fields.contains_key("reasoning_effort")
                {
                    self.brains.poke(lane, "配置更新", 5.0);
                }
                if fields.contains_key("name") || fields.contains_key("brain") {
                    self.brains.maybe_sync_magpie_plugin();
                }
                let lname = self.ctx.roster.lane_name(lane);
                let keys_joined: Vec<&str> = fields.keys().map(String::as_str).collect();
                self.ctx.bus.emit(
                    "control",
                    format!("更新 agent「{lname}」：{}", keys_joined.join(", ")),
                    Some(lane),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "agent_delete" => {
                let lname = self.ctx.roster.lane_name(lane);
                let _ = self.ctx.possess.release(lane, None, "", "agent 已删除");
                if let Err(e) = self.ctx.roster.delete_agent(lane) {
                    return json!({"ok": false, "error": e});
                }
                self.brains.maybe_sync_magpie_plugin();
                self.ctx.bus.emit(
                    "control",
                    format!("删除 agent「{lname}」，它的居民回到停放线"),
                    None,
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "trigger" => {
                let tname = obj
                    .get("name")
                    .or_else(|| obj.get("trigger"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !TRIGGERS.contains(&tname) {
                    return json!({"ok": false, "error": format!("未知触发器 {tname}")});
                }
                let on = obj
                    .get("on")
                    .or_else(|| obj.get("enabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut f = Map::new();
                f.insert("triggers".into(), json!({ tname: on }));
                if let Err(e) = self.ctx.roster.update_agent(lane, &f) {
                    return json!({"ok": false, "error": e});
                }
                if tname == "heartbeat" && on {
                    self.brains.poke(lane, "开启定时心跳", 10.0);
                }
                let lname = self.ctx.roster.lane_name(lane);
                self.ctx.bus.emit(
                    "control",
                    format!(
                        "「{lname}」的「{}」触发器{}",
                        trigger_label(tname),
                        if on { "打开" } else { "关闭" }
                    ),
                    Some(lane),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "account_propose" => {
                let nick = obj.get("nickname").and_then(Value::as_str).unwrap_or("");
                let target_lane = if lane.is_empty() { "park" } else { lane };
                let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("");
                self.ctx.accounts.propose(nick, target_lane, reason, "user")
            }
            "account_decide" => {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                let approve = obj.get("approve").and_then(Value::as_bool).unwrap_or(false);
                self.ctx.accounts.decide(id, approve)
            }
            "account_retry" => {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                self.ctx.accounts.retry(id)
            }
            "revive" => {
                let slug = obj.get("slug").and_then(Value::as_str).unwrap_or("");
                let Some(r) = self.ctx.roster.get_resident(slug) else {
                    return json!({"ok": false, "error": "没有这个居民"});
                };
                self.ctx
                    .run_exam(&r.lane, "老板", &r.slug, "revive", json!({}))
                    .await
            }
            "memory_clear" => {
                if !self.ctx.roster.has_lane(lane) {
                    return json!({"ok": false, "error": format!("未知线 {lane}")});
                }
                self.ctx.memory.clear(lane);
                let lname = self.ctx.roster.lane_name(lane);
                self.ctx.bus.emit(
                    "control",
                    format!("清空了「{lname}」的长期记忆"),
                    Some(lane),
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true})
            }
            "memory_unpin" => {
                if !self.ctx.roster.has_lane(lane) {
                    return json!({"ok": false, "error": format!("未知线 {lane}")});
                }
                let idx = obj.get("index").and_then(Value::as_i64).unwrap_or(-1);
                json!({"ok": self.ctx.memory.unpin(lane, idx)})
            }
            "memory_pin" => {
                if !self.ctx.roster.has_lane(lane) {
                    return json!({"ok": false, "error": format!("未知线 {lane}")});
                }
                let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                json!({"ok": true, "pins": self.ctx.memory.pin(lane, text)})
            }
            "goal_add" => {
                let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
                let expr = obj.get("expr").and_then(Value::as_str).unwrap_or("");
                let msg = obj.get("message").and_then(Value::as_str).unwrap_or("");
                let once = obj.get("once").and_then(Value::as_bool).unwrap_or(true);
                self.ctx.team.add_goal(name, expr, lane, msg, once, "boss")
            }
            "goal_update" => {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                let enabled = obj.get("enabled").and_then(Value::as_bool);
                let once = obj.get("once").and_then(Value::as_bool);
                json!({"ok": self.ctx.team.update_goal(id, enabled, once)})
            }
            "goal_delete" => {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                json!({"ok": self.ctx.team.delete_goal(id)})
            }
            "possess_release" => {
                let target = if lane.is_empty() {
                    obj.get("agent").and_then(Value::as_str).unwrap_or("")
                } else {
                    lane
                };
                self.ctx
                    .possess
                    .release(target, None, "", "老板在看板上收回")
            }
            "possess_release_all" => {
                let n = self.ctx.possess.release_all("老板在看板上一键全部收回");
                json!({"ok": true, "released": n})
            }
            "brain_set" => {
                let pt = obj
                    .get("parallel_thinkers")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let mc = obj
                    .get("max_cycles_per_hour")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let out = self.brains.update_settings(pt, mc);
                let pt_val = out
                    .get("parallel_thinkers")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mc_val = out
                    .get("max_cycles_per_hour")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                self.ctx.bus.emit(
                    "control",
                    format!(
                        "大脑设置：同时思考 {} 个，每小时最多 {} 轮",
                        if pt_val == 0 {
                            "不限（有大脑的全都能同时想）".to_string()
                        } else {
                            pt_val.to_string()
                        },
                        if mc_val == 0 {
                            "不限".to_string()
                        } else {
                            mc_val.to_string()
                        }
                    ),
                    None,
                    Some("user"),
                    None,
                    Some(out.clone()),
                );
                out
            }
            "config_get" => {
                let inc = obj
                    .get("include_mcp_token")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.config_get(inc)
            }
            "config_update" => {
                let patch = obj.get("patch").and_then(Value::as_object).unwrap_or(obj);
                self.config_update(patch)
            }
            "oobe_complete" => {
                let done = obj
                    .get("completed")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.set_oobe_completed(done);
                json!({"ok": true, "oobe_completed": done})
            }
            "town_test" => {
                let url = obj.get("base_url").and_then(Value::as_str);
                self.town_test(url).await
            }
            "llm_test" => self.llm_test(obj).await,
            "llm_models" => self.llm_models(obj).await,
            "cred_import" => self.cred_import(obj).await,
            "cred_retire" => {
                let slug = obj.get("slug").and_then(Value::as_str).unwrap_or("");
                self.cred_retire(slug)
            }
            "cred_restore" => {
                let slug = obj.get("slug").and_then(Value::as_str).unwrap_or("");
                self.cred_restore(slug, lane)
            }
            "mcp_rotate_token" => {
                let tok = self.mcp.rotate_token();
                self.ctx.bus.emit(
                    "control",
                    "🔐 已重新生成 MCP Bearer Token",
                    None,
                    Some("user"),
                    None,
                    None,
                );
                json!({"ok": true, "token": tok})
            }
            "quick_wo" => self.quick_wo(obj),
            "backup_export" => {
                let kind = obj
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("template");
                self.backup_export(kind)
            }
            "backup_import" => match obj.get("bundle").and_then(Value::as_object) {
                Some(bundle) => self.backup_import(bundle),
                None => json!({"ok": false, "error": "缺少 bundle 对象"}),
            },
            "server_shutdown" => {
                let cb = self.server_shutdown_cb.read().clone();
                if let Some(trigger) = cb {
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                        trigger();
                    });
                    json!({"ok": true, "note": "正在平滑关闭溟月中枢服务…"})
                } else {
                    self.shutdown();
                    json!({"ok": true, "note": "已触发引擎关闭"})
                }
            }
            other => json!({"ok": false, "error": format!("未知操作 {other}")}),
        }
    }
}

#[cfg(test)]
mod receipt_id_tests {
    use super::is_safe_receipt_id;

    #[test]
    fn receipt_ids_cannot_escape_done_directory() {
        for ok in ["WO-1204-007", "EX-1204-003", "WO-E2E-forged", "WO_a.b-1"] {
            assert!(is_safe_receipt_id(ok), "{ok:?} should be accepted");
        }
        for bad in [
            "",
            ".",
            "..",
            "../mingyue.secrets",
            "..\\mingyue.secrets",
            "a/b",
            "a\\b",
            "/etc/passwd",
            "C:\\Windows\\win.ini",
            ".hidden",
            "WO-1204-007\n",
            &"A".repeat(97),
        ] {
            assert!(!is_safe_receipt_id(bad), "{bad:?} must be rejected");
        }
    }
}
