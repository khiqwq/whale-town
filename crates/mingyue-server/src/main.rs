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

fn to_launch_opts(a: ServeArgs) -> ServeLaunchOptions {
    let repo_root = a
        .repo_root
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    ServeLaunchOptions {
        repo_root,
        data_dir: a.data_dir,
        host: a.host,
        port: a.port,
        demo: a.demo,
        demo_speed: a.demo_speed,
        live: a.live,
        no_browser: a.no_browser,
        no_llm: a.no_llm,
        app_window: a.app,
        quiet: false,
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        None => match launch_and_run_server(to_launch_opts(cli.serve_flags)).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Some(Commands::Serve(args)) => match launch_and_run_server(to_launch_opts(args)).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                1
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
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse_mcp_cli(args: &[&str]) -> (Option<String>, Option<String>, McpCliAction) {
        let mut argv = vec!["mingyue", "mcp-cli"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv)
            .expect("mcp-cli args should parse")
            .command
        {
            Some(Commands::McpCli { lane, url, action }) => (lane, url, action),
            other => panic!("expected McpCli, got {other:?}"),
        }
    }

    #[test]
    fn mcp_cli_list_without_lane() {
        let (lane, url, action) = parse_mcp_cli(&["list"]);
        assert!(lane.is_none());
        assert!(url.is_none());
        assert!(matches!(action, McpCliAction::List));
    }

    #[test]
    fn mcp_cli_possess_parses_lane_and_flags() {
        let (lane, _, action) = parse_mcp_cli(&[
            "--as", "shop", "possess", "--note", "接管", "--force", "--client", "cli-x",
        ]);
        assert_eq!(lane.as_deref(), Some("shop"));
        match action {
            McpCliAction::Possess {
                note,
                force,
                client,
            } => {
                assert_eq!(note, "接管");
                assert!(force);
                assert_eq!(client, "cli-x");
            }
            other => panic!("expected Possess, got {other:?}"),
        }
    }

    #[test]
    fn mcp_cli_observe_defaults_and_peek() {
        let (lane, _, action) = parse_mcp_cli(&["--agent", "farm", "observe"]);
        assert_eq!(lane.as_deref(), Some("farm"));
        match action {
            McpCliAction::Observe { what, peek } => {
                assert_eq!(what, "brief");
                assert!(!peek);
            }
            other => panic!("expected Observe, got {other:?}"),
        }
        let (_, _, action) = parse_mcp_cli(&["--as", "farm", "observe", "full", "--peek"]);
        match action {
            McpCliAction::Observe { what, peek } => {
                assert_eq!(what, "full");
                assert!(peek);
            }
            other => panic!("expected Observe, got {other:?}"),
        }
    }

    #[test]
    fn mcp_cli_wait_and_act_and_release() {
        let (lane, url, action) = parse_mcp_cli(&[
            "--as",
            "hub",
            "--url",
            "http://127.0.0.1:9999/mcp",
            "wait",
            "--timeout",
            "3.5",
        ]);
        assert_eq!(lane.as_deref(), Some("hub"));
        assert_eq!(url.as_deref(), Some("http://127.0.0.1:9999/mcp"));
        match action {
            McpCliAction::Wait { timeout } => assert_eq!(timeout, 3.5),
            other => panic!("expected Wait, got {other:?}"),
        }

        let (_, _, action) = parse_mcp_cli(&[
            "--as",
            "hub",
            "act",
            "send_message",
            r#"{"to":"boss"}"#,
            "--wait-sec",
            "7",
        ]);
        match action {
            McpCliAction::Act {
                tool,
                args_json,
                wait_sec,
            } => {
                assert_eq!(tool, "send_message");
                assert_eq!(args_json, r#"{"to":"boss"}"#);
                assert_eq!(wait_sec, 7.0);
            }
            other => panic!("expected Act, got {other:?}"),
        }

        let (lane, _, action) = parse_mcp_cli(&["--as", "hub", "release", "done"]);
        assert_eq!(lane.as_deref(), Some("hub"));
        match action {
            McpCliAction::Release { summary } => assert_eq!(summary, "done"),
            other => panic!("expected Release, got {other:?}"),
        }
    }

    #[test]
    fn mcp_cli_missing_lane_still_parses_lane_none() {
        // lane 由 run_mcp_cli 的 require_lane 在运行期校验并返回 2，clap 解析阶段不拦截。
        let (lane, _, action) = parse_mcp_cli(&["possess"]);
        assert!(lane.is_none());
        assert!(matches!(action, McpCliAction::Possess { .. }));
        // --as 是父级 McpCli 的参数，只能写在子命令前；写在子命令后会被 clap 拒绝。
        assert!(Cli::try_parse_from(["mingyue", "mcp-cli", "list", "--as", "shop"]).is_err());
    }

    #[test]
    fn mcp_cli_subcommand_defaults() {
        let (_, _, action) = parse_mcp_cli(&["--as", "shop", "possess"]);
        match action {
            McpCliAction::Possess {
                note,
                force,
                client,
            } => {
                assert_eq!(note, "CLI 接管");
                assert!(!force);
                assert_eq!(client, "mingyue-cli");
            }
            other => panic!("expected Possess, got {other:?}"),
        }
        let (_, _, action) = parse_mcp_cli(&["--as", "shop", "act", "list_agents"]);
        match action {
            McpCliAction::Act {
                tool,
                args_json,
                wait_sec,
            } => {
                assert_eq!(tool, "list_agents");
                assert_eq!(args_json, "{}");
                assert_eq!(wait_sec, 0.0);
            }
            other => panic!("expected Act, got {other:?}"),
        }
        let (_, _, action) = parse_mcp_cli(&["--as", "shop", "wait"]);
        match action {
            McpCliAction::Wait { timeout } => assert_eq!(timeout, 55.0),
            other => panic!("expected Wait, got {other:?}"),
        }
    }
}
