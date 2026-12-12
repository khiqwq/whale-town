//! `mingyue-server` library exposing `MingyueServer`, embedded static asset fallback,
//! DWM-safe browser/app-window launcher, and CLI subcommand runners (`serve`, `wo`, `wtx`, `mcp-stdio`, `mcp-cli`).

pub mod browser;
pub mod cli_mcp_cli;
pub mod cli_mcp_stdio;
pub mod cli_wtx;
pub mod server;

use mingyue_core::config::load_config;
use mingyue_core::{AppOptions, MingyueApp};
use serde_json::{json, Value};
use std::path::PathBuf;

pub use browser::{open_dashboard_window, probe_existing_instance};
pub use server::{decode_rfc2047, embedded_asset_count, MingyueServer, ServerConfig, EMBEDDED_DASHBOARD};

#[derive(Debug, Clone)]
pub struct ServeLaunchOptions {
    pub repo_root: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub demo: bool,
    pub demo_speed: f64,
    pub live: bool,
    pub no_browser: bool,
    pub no_llm: bool,
    pub app_window: bool,
    pub quiet: bool,
    /// Per-request timeout applied by a global middleware layer; `None` disables it.
    pub request_timeout: Option<std::time::Duration>,
    /// Max concurrently in-flight requests; `None` disables the cap.
    pub max_inflight: Option<usize>,
}

impl Default for ServeLaunchOptions {
    fn default() -> Self {
        Self {
            repo_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            data_dir: None,
            host: None,
            port: None,
            demo: false,
            demo_speed: 1.0,
            live: false,
            no_browser: false,
            no_llm: false,
            app_window: false,
            quiet: false,
            request_timeout: None,
            max_inflight: None,
        }
    }
}

/// `ServerConfig` plus the dashboard-only `open_browser` flag resolved from CLI options + `dashboard` config.
#[derive(Debug, Clone)]
pub struct DashConfig {
    pub config: ServerConfig,
    pub open_browser: bool,
}

impl ServerConfig {
    /// Resolve the effective server config: CLI `opts` override `dashboard` keys, which override defaults.
    /// `static_dir`/`request_timeout`/`max_inflight` are left at `Default` for the caller to fill in.
    pub fn from_dash(opts: &ServeLaunchOptions, dash: Option<&serde_json::Map<String, Value>>) -> DashConfig {
        let host = opts
            .host
            .clone()
            .or_else(|| {
                dash.and_then(|d| d.get("host"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = opts
            .port
            .or_else(|| {
                dash.and_then(|d| d.get("port"))
                    .and_then(Value::as_u64)
                    .map(|p| p as u16)
            })
            .unwrap_or(if opts.demo { 8790 } else { 8787 });
        let open_browser = dash
            .and_then(|d| d.get("open_browser"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let gzip_enabled = dash
            .and_then(|d| d.get("gzip"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let admins: Option<Vec<String>> = dash
            .and_then(|d| d.get("admins"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
        let extra_hosts: Vec<String> = dash
            .and_then(|d| d.get("extra_hosts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        DashConfig {
            config: ServerConfig {
                host,
                port,
                admins,
                extra_hosts,
                gzip_enabled,
                ..ServerConfig::default()
            },
            open_browser,
        }
    }
}

/// Start `MingyueApp` + `MingyueServer`, optionally open the dashboard browser/app window,
/// and wait cleanly until `Ctrl+C` (or browser `server_shutdown`).
pub async fn launch_and_run_server(opts: ServeLaunchOptions) -> Result<(), String> {
    let data_root =
        mingyue_core::util::resolve_writable_data_dir(opts.repo_root.clone(), opts.data_dir.clone());
    let cfg = load_config(
        &data_root.join("mingyue.json"),
        &data_root.join("mingyue.secrets.json"),
    )
    .unwrap_or_else(|_| json!({}));

    let parsed = ServerConfig::from_dash(&opts, cfg.get("dashboard").and_then(Value::as_object));
    let host = parsed.config.host;
    let port = parsed.config.port;
    let open_cfg = parsed.open_browser;
    let gzip_enabled = parsed.config.gzip_enabled;
    let admins = parsed.config.admins;
    let extra_hosts = parsed.config.extra_hosts;

    let app_opts = AppOptions {
        repo_root: data_root.clone(),
        data_dir: opts.data_dir.clone(),
        config_file: None,
        secrets_file: None,
        state_dir: None,
        cred_dir: None,
        mcp_token_file: None,
        demo: opts.demo,
        demo_speed: opts.demo_speed,
        mode_override: if opts.live {
            Some("live".to_string())
        } else {
            None
        },
        no_llm: opts.no_llm,
        advertised_mcp_url: format!("http://{host}:{port}/mcp"),
    };

    let app = MingyueApp::start(app_opts)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "MingyueApp::start failed");
            e
        })?;

    let disk_dash = opts.repo_root.join("mingyue").join("dashboard");
    let alt_dash = data_root.join("mingyue").join("dashboard");
    let static_dir = if disk_dash.is_dir() {
        Some(disk_dash)
    } else if alt_dash.is_dir() {
        Some(alt_dash)
    } else {
        None
    };
    let srv_cfg = ServerConfig {
        host,
        port,
        allow_port_fallback: true,
        static_dir,
        admins,
        extra_hosts,
        gzip_enabled,
        request_timeout: opts.request_timeout,
        max_inflight: opts.max_inflight,
    };

    let server = MingyueServer::start(app, srv_cfg).await.map_err(|e| {
        tracing::error!(error = %e, "MingyueServer::start failed");
        e
    })?;
    tracing::info!(
        url = %server.url(),
        mcp_url = %server.mcp_url(),
        mode = %server.app().ctx.engine.mode(),
        demo = opts.demo,
        "mingyue server ready"
    );

    if !opts.quiet {
        println!("溟月中枢看板已就绪: {}", server.url());
        println!("MCP Streamable HTTP: {}", server.mcp_url());
        println!(
            "运行模式: {}{}",
            server.app().ctx.engine.mode(),
            if opts.demo { " (离线演示沙盒)" } else { "" }
        );
    }

    if !opts.no_browser && (open_cfg || opts.app_window) {
        let _ = open_dashboard_window(server.url(), opts.app_window);
    }

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = server.wait_until_stopped() => {}
    }
    if !opts.quiet {
        println!("\n正在平滑关闭溟月中枢...");
    }
    tracing::info!("shutting down mingyue server");
    server.shutdown().await;
    tracing::info!("mingyue server stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dash_of(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().cloned().expect("dashboard object")
    }

    #[test]
    fn from_dash_uses_defaults_when_absent() {
        let opts = ServeLaunchOptions::default();
        let got = ServerConfig::from_dash(&opts, None);
        assert_eq!(got.config.host, "127.0.0.1");
        assert_eq!(got.config.port, 8787);
        assert!(got.open_browser);
        assert!(got.config.gzip_enabled);
        assert!(got.config.admins.is_none());
        assert!(got.config.extra_hosts.is_empty());
        // Untouched fields keep ServerConfig::default().
        assert!(got.config.allow_port_fallback);
        assert!(got.config.static_dir.is_none());
        assert!(got.config.request_timeout.is_none());
    }

    #[test]
    fn from_dash_demo_defaults_to_8790() {
        let opts = ServeLaunchOptions { demo: true, ..Default::default() };
        assert_eq!(ServerConfig::from_dash(&opts, None).config.port, 8790);
    }

    #[test]
    fn from_dash_reads_dashboard_keys() {
        let opts = ServeLaunchOptions::default();
        let dash = dash_of(json!({
            "host": "0.0.0.0",
            "port": 9001,
            "open_browser": false,
            "gzip": false,
            "admins": ["alice", 7, "bob"],
            "extra_hosts": ["a.example"],
        }));
        let got = ServerConfig::from_dash(&opts, Some(&dash));
        assert_eq!(got.config.host, "0.0.0.0");
        assert_eq!(got.config.port, 9001);
        assert!(!got.open_browser);
        assert!(!got.config.gzip_enabled);
        assert_eq!(got.config.admins.as_deref(), Some(&["alice".to_string(), "bob".to_string()][..]));
        assert_eq!(got.config.extra_hosts, vec!["a.example".to_string()]);
    }

    #[test]
    fn from_dash_cli_opts_override_dashboard() {
        let opts = ServeLaunchOptions {
            host: Some("10.0.0.5".to_string()),
            port: Some(1234),
            ..Default::default()
        };
        let dash = dash_of(json!({ "host": "0.0.0.0", "port": 9001 }));
        let got = ServerConfig::from_dash(&opts, Some(&dash));
        assert_eq!(got.config.host, "10.0.0.5");
        assert_eq!(got.config.port, 1234);
        // Non-overridden keys still come from dashboard.
        assert!(got.open_browser);
        assert!(got.config.gzip_enabled);
    }

    #[test]
    fn from_dash_wrong_types_fall_back() {
        let opts = ServeLaunchOptions::default();
        let dash = dash_of(json!({ "port": "9001", "gzip": "yes", "admins": "alice" }));
        let got = ServerConfig::from_dash(&opts, Some(&dash));
        assert_eq!(got.config.port, 8787);
        assert!(got.config.gzip_enabled);
        assert!(got.config.admins.is_none());
    }
}
