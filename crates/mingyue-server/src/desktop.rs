#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! Zero-Console DWM-Safe Windows Desktop Launcher (`mingyue-desktop`):
//! 1. Compiled with `#![windows_subsystem = "windows"]` so double-clicking NEVER spawns a console window;
//! 2. Probes `127.0.0.1:8787` first — if an instance of Mingyue Hub is already running, opens `--app`
//!    window pointing to it and exits immediately;
//! 3. Otherwise boots `MingyueApp` + `MingyueServer` in-process and opens the frameless `--app` window
//!    with `CREATE_NO_WINDOW` (`0x08000000`)!

use mingyue_core::config::load_config;
use mingyue_server::{
    launch_and_run_server, open_dashboard_window, probe_existing_instance, ServeLaunchOptions,
};
use serde_json::{json, Value};
use std::path::PathBuf;

fn detect_repo_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("mingyue.json").exists() || cwd.join("credentials").is_dir() {
            return cwd;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(dir) = cur else { break };
            if dir.join("mingyue.json").exists() || dir.join("mingyue").join("dashboard").is_dir() {
                return dir.to_path_buf();
            }
            cur = dir.parent();
        }
        if let Some(exe_dir) = exe.parent() {
            return exe_dir.to_path_buf();
        }
    }
    PathBuf::from(".")
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo");
    let live = args.iter().any(|a| a == "--live");
    let no_llm = args.iter().any(|a| a == "--no-llm");
    let no_browser = args.iter().any(|a| a == "--no-browser");

    let mut data_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--data-dir" && i + 1 < args.len() {
            data_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        }
        if let Some(rest) = args[i].strip_prefix("--data-dir=") {
            data_dir = Some(PathBuf::from(rest));
        }
        i += 1;
    }

    let repo_root =
        mingyue_core::util::resolve_writable_data_dir(detect_repo_root(), data_dir.clone());
    let cfg = load_config(
        &repo_root.join("mingyue.json"),
        &repo_root.join("mingyue.secrets.json"),
    )
    .unwrap_or_else(|_| json!({}));

    let host = cfg
        .get("dashboard")
        .and_then(|d| d.get("host"))
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1")
        .to_string();
    let default_port = if demo { 8790 } else { 8787 };
    let port = cfg
        .get("dashboard")
        .and_then(|d| d.get("port"))
        .and_then(Value::as_u64)
        .map(|p| p as u16)
        .unwrap_or(default_port);

    // If an instance is already running on the target port, just pop open the `--app` window and exit!
    if probe_existing_instance(&host, port).await {
        if !no_browser {
            let url = format!("http://{host}:{port}/");
            let _ = open_dashboard_window(&url, true);
        }
        return;
    }

    let _ = launch_and_run_server(ServeLaunchOptions {
        repo_root,
        data_dir,
        host: Some(host),
        port: Some(port),
        demo,
        demo_speed: 1.0,
        live,
        no_browser,
        no_llm,
        app_window: true,
        quiet: true,
        request_timeout: None,
        max_inflight: None,
    })
    .await;
}
