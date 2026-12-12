//! Unified `mingyue` CLI binary:
//! - Top-level flags: `mingyue [--demo] [--live] [--port N] [--no-browser] [--no-llm] [--app]`
//! - Subcommands:
//!   - `mingyue serve ...`
//!   - `mingyue wo verbs | lint <file> | run <file> [--dry-run] | check <target> [--fleet <path>]`
//!   - `mingyue wtx <slug> <METHOD_OR_CMD> ...`
//!   - `mingyue mcp-stdio [--url ...] [--tools full]`
//!   - `mingyue mcp-cli [--as <lane>] <list|possess|observe|wait|act|release>`

use clap::{Args, Parser, Subcommand};
use mingyue_server::cli_mcp_cli::{run_mcp_cli, McpCliAction};
use mingyue_server::cli_mcp_stdio::run_mcp_stdio;
use mingyue_server::cli_wtx::run_wtx;
use mingyue_server::{launch_and_run_server, ServeLaunchOptions};
use std::path::PathBuf;
use wt_wo::{run_cli_check, run_cli_lint, run_cli_run, run_cli_verbs, WoConfig};

#[derive(Debug, Parser)]
#[command(
    name = "mingyue",
    version,
    about = "溟月中枢 (Mingyue Hub) — 鲸鲸小镇多 Agent 协作、工单引擎与 MCP 夺舍一体端"
)]
struct Cli {
    #[command(flatten)]
    serve_flags: ServeArgs,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Args, Clone)]
struct ServeArgs {
    /// 监听地址（默认 127.0.0.1）
    #[arg(long)]
    host: Option<String>,

    /// 监听端口（默认 8787；--demo 默认 8790）
    #[arg(short, long)]
    port: Option<u16>,

    /// 启动内置离线沙盒世界（断网可跑全流程，不碰真实账号与状态目录）
    #[arg(long)]
    demo: bool,

    /// 演示沙盒倍率
    #[arg(long, default_value_t = 1.0)]
    demo_speed: f64,

    /// 强制以实盘模式（live）启动
    #[arg(long)]
    live: bool,

    /// 启动后不自动打开浏览器看板
    #[arg(long)]
    no_browser: bool,

    /// 禁用内置大模型调度（仅运行确定性例行程序、看盘与外部 MCP 接管）
    #[arg(long)]
    no_llm: bool,

    /// 以独立无地址栏桌面窗口（--app）打开看板
    #[arg(long)]
    app: bool,

    /// 工作目录（默认当前目录）
    #[arg(long)]
    repo_root: Option<PathBuf>,

    /// 可写数据目录覆盖（用于 Android / 只读包目录，也可通过 MINGYUE_DATA_DIR 指定）
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 启动溟月中枢 HTTP/SSE/MCP 服务端与看板
    Serve(ServeArgs),

    /// 工单引擎命令行（verbs | lint | run | check）
    Wo {
        #[command(subcommand)]
        sub: WoSubcommand,
    },

    /// 游戏 API 快捷直通客户端（支持 GET/POST /path 或 me/full/inbox/market/merchants/block）
    Wtx {
        /// 居民账号 slug（对应 credentials/<slug>.json）
        slug: String,
        /// HTTP 方法（GET/POST）或快捷名（me/full/inbox/market/merchants/block/ledger/notices）
        cmd: String,
        /// 路径或参数（JSON 字符串或 key=val）
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
        /// 可选覆盖游戏服地址
        #[arg(long)]
        base_url: Option<String>,
    },

    /// 纯 Rust 极速并发 stdio ⇄ HTTP MCP 转接器（供 Claude Code / Cursor / Codex / Antigravity 挂载）
    McpStdio {
        /// 可选覆盖 MCP HTTP 地址
        #[arg(long)]
        url: Option<String>,
        /// 工具集模式（compact 默认 6 工具；传 full 暴露全部 46 工具）
        #[arg(long, default_value = "compact")]
        tools: String,
    },

    /// 命令行 MCP 夺舍客户端
    McpCli {
        /// 目标 agent 线 ID（如 shop / farm / hub）
        #[arg(long = "as", visible_alias = "agent")]
        lane: Option<String>,
        /// 可选覆盖 MCP HTTP 地址
        #[arg(long)]
        url: Option<String>,
        #[command(subcommand)]
        action: McpCliAction,
    },
}

#[derive(Debug, Subcommand)]
enum WoSubcommand {
    /// 列出全部 74 个内置工单动词及参数契约
    Verbs,
    /// 离线静态校验工单 JSON 文件
    Lint {
        /// 工单 JSON 文件路径
        file: PathBuf,
    },
    /// 执行工单 JSON 文件（--dry-run 演练不扣费）
    Run {
        /// 工单 JSON 文件路径
        file: PathBuf,
        /// 干跑演练模式
        #[arg(long)]
        dry_run: bool,
    },
    /// 离线核验已完成工单回执
    Check {
        /// 工单 ID（如 WO-...）或回执路径
        target: String,
        /// 可选车队配置路径
        #[arg(long)]
        fleet: Option<PathBuf>,
    },
}

impl Cli {
    /// Top-level serve flags, or the `serve` subcommand's flags when present.
    fn serve_flags_ref(&self) -> &ServeArgs {
        match &self.command {
            Some(Commands::Serve(args)) => args,
            _ => &self.serve_flags,
        }
    }
}

/// Reject contradictory serve flags before any business logic runs.
fn validate_serve_args(a: &ServeArgs) -> Result<(), String> {
    if a.demo && a.live {
        return Err("--demo 与 --live 互斥，不能同时指定".into());
    }
    if a.demo_speed.is_nan() {
        return Err("--demo-speed 不能为 NaN".into());
    }
    // Resolve paths up front so a bad `--data-dir` / `--repo-root` surfaces here with the flag name,
    // instead of as an opaque I/O error deep inside `MingyueApp::start`.
    resolve_repo_root(a.repo_root.as_ref())?;
    if let Some(d) = &a.data_dir {
        resolve_data_dir(d)?;
    }
    Ok(())
}

/// Current dir when `--repo-root` is absent, otherwise the given path; must exist and be a directory.
fn resolve_repo_root(arg: Option<&PathBuf>) -> Result<PathBuf, String> {
    match arg {
        Some(p) => {
            if !p.exists() {
                return Err(format!("--repo-root 不存在: {}", p.display()));
            }
            if !p.is_dir() {
                return Err(format!("--repo-root 不是目录: {}", p.display()));
            }
            Ok(p.clone())
        }
        None => std::env::current_dir().map_err(|e| format!("无法获取当前工作目录: {e}")),
    }
}

/// Normalize `--data-dir`: a relative path is anchored to the current dir and must point at an
/// existing directory or a not-yet-existing path whose parent exists.
fn resolve_data_dir(p: &std::path::Path) -> Result<PathBuf, String> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法解析 --data-dir 的相对路径: {e}"))?
            .join(p)
    };
    if abs.exists() {
        if !abs.is_dir() {
            return Err(format!("--data-dir 已存在但不是目录: {}", abs.display()));
        }
    } else if !abs.parent().map_or(false, |parent| parent.is_dir()) {
        return Err(format!(
            "--data-dir 的父目录不存在，无法创建: {}",
            abs.display()
        ));
    }
    Ok(abs)
}

fn to_launch_opts(a: ServeArgs) -> Result<ServeLaunchOptions, String> {
    let repo_root = resolve_repo_root(a.repo_root.as_ref())?;
    let data_dir = a.data_dir.as_ref().map(|d| resolve_data_dir(d)).transpose()?;
    Ok(ServeLaunchOptions {
        repo_root,
        data_dir,
        host: a.host,
        port: a.port,
        demo: a.demo,
        demo_speed: a.demo_speed,
        live: a.live,
        no_browser: a.no_browser,
        no_llm: a.no_llm,
        app_window: a.app,
        quiet: false,
        request_timeout: None,
        max_inflight: None,
    })
}

/// Install the global tracing subscriber: `RUST_LOG` env-filter, JSON when `MINGYUE_LOG_JSON=1`.
fn init_tracing() {
    use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let json = std::env::var("MINGYUE_LOG_JSON").map(|v| v == "1").unwrap_or(false);
    let registry = tracing_subscriber::registry().with(filter);
    if json {
        registry.with(fmt::layer().json()).init();
    } else {
        registry.with(fmt::layer()).init();
    }
}

#[tokio::main]
async fn main() {
    init_tracing();
    let cli = Cli::parse();
    if let Err(e) = validate_serve_args(cli.serve_flags_ref()) {
        tracing::error!(error = %e, "invalid serve arguments");
        eprintln!("error: {e}");
        std::process::exit(2);
    }
    let code = match cli.command {
        None => match to_launch_opts(cli.serve_flags) {
            Ok(opts) => match launch_and_run_server(opts).await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            },
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        },
        Some(Commands::Serve(args)) => match to_launch_opts(args) {
            Ok(opts) => match launch_and_run_server(opts).await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            },
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        },
        Some(Commands::Wo { sub }) => {
            let cfg = WoConfig::from_env();
            match sub {
                WoSubcommand::Verbs => run_cli_verbs(),
                WoSubcommand::Lint { file } => run_cli_lint(&file, &cfg),
                WoSubcommand::Run { file, dry_run } => run_cli_run(&file, dry_run, &cfg).await,
                WoSubcommand::Check { target, fleet } => {
                    run_cli_check(&target, fleet.as_deref(), &cfg)
                }
            }
        }
        Some(Commands::Wtx {
            slug,
            cmd,
            rest,
            base_url,
        }) => {
            let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            run_wtx(&repo_root, base_url.as_deref(), &slug, &cmd, &rest).await
        }
        Some(Commands::McpStdio { url, tools }) => {
            let full = tools.eq_ignore_ascii_case("full");
            run_mcp_stdio(url, full).await
        }
        Some(Commands::McpCli { lane, url, action }) => run_mcp_cli(lane, url, action).await,
    };

    if code != 0 {
        tracing::error!(code, "command failed");
        std::process::exit(code);
    }
}
