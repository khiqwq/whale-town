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
pub use server::{
    decode_rfc2047, embedded_asset_count, MingyueServer, ServerConfig, EMBEDDED_DASHBOARD,
};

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
        }
    }
}

/// Start `MingyueApp` + `MingyueServer`, optionally open the dashboard browser/app window,
/// and wait cleanly until `Ctrl+C` (or browser `server_shutdown`).
pub async fn launch_and_run_server(opts: ServeLaunchOptions) -> Result<(), String> {
    let data_root = mingyue_core::util::resolve_writable_data_dir(
        opts.repo_root.clone(),
        opts.data_dir.clone(),
    );
    let config_file = data_root.join("mingyue.json");
    let secrets_file = data_root.join("mingyue.secrets.json");
    // A bad config must not silently degrade into defaults: keep the same fallback so the
    // dashboard still starts, but make the cause loud instead of swallowing it.
    // Config I/O is synchronous (std::fs) and may block on a hung NFS/FUSE mount, so run it
    // on a blocking thread and bound the wait instead of hanging the whole launch forever.
    let cfg = match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::task::spawn_blocking({
            let config_file = config_file.clone();
            let secrets_file = secrets_file.clone();
            move || load_config(&config_file, &secrets_file)
        }),
    )
    .await
    {
        Ok(Ok(Ok(cfg))) => cfg,
        Ok(Ok(Err(e))) => {
            eprintln!(
                "警告: 读取配置失败，已回退为默认配置: {} (config={}, secrets={})",
                e,
                config_file.display(),
                secrets_file.display()
            );
            json!({})
        }
        Ok(Err(e)) => return Err(format!("读取配置的任务失败: {e}")),
        Err(_) => {
            return Err(format!(
                "读取配置超时(30s)，已中止启动 (config={}, secrets={})",
                config_file.display(),
                secrets_file.display()
            ))
        }
    };

    let dash = cfg.get("dashboard").and_then(Value::as_object);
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

    let open_cfg = dash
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

    // Resolve the on-disk dashboard directory once, before the app starts, so a request-time
    // path never re-probes the filesystem (see `MingyueServer::start`).
    let disk_dash = opts.repo_root.join("mingyue").join("dashboard");
    let alt_dash = data_root.join("mingyue").join("dashboard");
    let static_dir = if is_dir_cached(&disk_dash) {
        Some(disk_dash)
    } else if is_dir_cached(&alt_dash) {
        Some(alt_dash)
    } else {
        None
    };

    // Exam snapshots (`state/exams/<wo>.q.json`) carry a `sha256` of their own body and a
    // `.q.prev.json` fallback; verify + roll back before anything reads them.  Best-effort:
    // a broken state dir must not block the dashboard from starting.
    let exams_dir = data_root.join("state").join("exams");
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(stats) = tokio::task::spawn_blocking(move || {
        wt_wo::recover_at_startup(&exams_dir, now_epoch)
    })
    .await
    {
        if stats.dir_unreadable
            || stats.unreadable > 0
            || stats.rolled_back > 0
            || stats.quarantined > 0
        {
            eprintln!(
                "警告: 题库快照校验: 扫描 {}，回滚 {}，隔离 {}，不可读 {}，目录不可读 {}",
                stats.scanned,
                stats.rolled_back,
                stats.quarantined,
                stats.unreadable,
                stats.dir_unreadable
            );
        }
    }

    let app_opts = build_app_options(&opts, &data_root, &host, port);

    let app = MingyueApp::start(app_opts).await?;

    let srv_cfg = ServerConfig {
        host,
        port,
        allow_port_fallback: true,
        static_dir,
        admins,
        extra_hosts,
        gzip_enabled,
    };

    let server = MingyueServer::start(app, srv_cfg).await?;

    print_startup_banner(
        opts.quiet,
        server.url(),
        server.mcp_url(),
        &server.app().ctx.engine.mode(),
        opts.demo,
    );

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
    server.shutdown().await;
    Ok(())
}

/// Build the `AppOptions` passed to `MingyueApp::start`; `--live` pins the mode override.
fn build_app_options(
    opts: &ServeLaunchOptions,
    data_root: &std::path::Path,
    host: &str,
    port: u16,
) -> AppOptions {
    AppOptions {
        repo_root: data_root.to_path_buf(),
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
    }
}

/// Render the post-start banner; `quiet` suppresses it entirely (nothing is printed).
fn startup_banner(quiet: bool, url: &str, mcp_url: &str, mode: &str, demo: bool) -> String {
    if quiet {
        return String::new();
    }
    format!(
        "溟月中枢看板已就绪: {url}\nMCP Streamable HTTP: {mcp_url}\n运行模式: {mode}{}\n",
        if demo { " (离线演示沙盒)" } else { "" }
    )
}

/// Print the startup banner unless `quiet`; a no-op when the banner is empty.
fn print_startup_banner(quiet: bool, url: &str, mcp_url: &str, mode: &str, demo: bool) {
    let banner = startup_banner(quiet, url, mcp_url, mode, demo);
    if !banner.is_empty() {
        print!("{banner}");
    }
}

/// One-shot `metadata` probe: `true` only for an existing directory.
fn is_dir_cached(path: &std::path::Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_options_mode_override_follows_live_flag() {
        let root = std::path::Path::new("/tmp/mingyue-root");

        let live = ServeLaunchOptions {
            live: true,
            ..ServeLaunchOptions::default()
        };
        let live_opts = build_app_options(&live, root, "127.0.0.1", 8787);
        assert_eq!(live_opts.mode_override.as_deref(), Some("live"));
        assert_eq!(live_opts.advertised_mcp_url, "http://127.0.0.1:8787/mcp");

        let demo = ServeLaunchOptions {
            live: false,
            ..ServeLaunchOptions::default()
        };
        let demo_opts = build_app_options(&demo, root, "127.0.0.1", 8787);
        assert!(demo_opts.mode_override.is_none());
    }

    #[test]
    fn startup_banner_respects_quiet_and_echoes_urls() {
        let quiet = startup_banner(
            true,
            "http://127.0.0.1:8787",
            "http://127.0.0.1:8787/mcp",
            "demo",
            true,
        );
        assert!(
            quiet.is_empty(),
            "quiet=true must print nothing, got {quiet:?}"
        );

        let loud = startup_banner(
            false,
            "http://127.0.0.1:8787",
            "http://127.0.0.1:8787/mcp",
            "demo",
            true,
        );
        assert!(
            loud.contains("http://127.0.0.1:8787"),
            "missing server.url(): {loud:?}"
        );
        assert!(
            loud.contains("http://127.0.0.1:8787/mcp"),
            "missing mcp_url(): {loud:?}"
        );
        assert!(
            loud.contains("离线演示沙盒"),
            "missing demo marker: {loud:?}"
        );
    }
}
