# 架构设计与扩展开发指南 (Architecture & Extension Guide)

本项目采用 **纯 Rust 模块化工作区 (`Cargo.toml`) + 零构建依赖现代前端 (`mingyue/dashboard/`)** 架构设计，兼顾极致低前后台资源占用（内存 `< 15 MB`、空闲 CPU `0.0%`、零 DWM 合成崩溃）与**分钟级新玩法扩展能力**。

---

## 一、项目三大核心要素

```mermaid
flowchart LR
    subgraph Brain["1. 多智能体决策与夺舍层 (Brain & MCP)"]
        LLM["内置多线 LLM 大脑"]
        MCP["外部 Agent 夺舍 (/mcp)"]
    end

    subgraph Engine["2. 受控工单与确定性例行层 (WO & Routines)"]
        Tools["ToolRegistry (44+ 工具)"]
        Routines["RoutineRunner (零 Token 例行)"]
        WO["wt-wo (lint → 守卫 → 执行 → 回执)"]
        QBank["wt-qbank (确定性秒级解题)"]
    end

    subgraph UI["3. 现代常驻观景与指挥工作台 (Dashboard)"]
        Canvas["DWM 安全像素群岛引擎"]
        Bento["Bento 指挥台 & Ctrl+K 面板"]
    end

    LLM --> Tools
    MCP --> Tools
    Tools --> WO
    Routines --> WO
    Tools --> QBank
    Routines --> QBank
    WO -->|"WhaleClient (Keep-Alive + Gzip)"| Game["鲸鲸小镇服务器 / Mock 沙盒"]
    UI <-->|"SSE dirty + ETag/304"| Engine
```

1. **多智能体决策与 MCP 夺舍层（`mingyue-core::brain` / `mcp` / `possess`）**：大模型没有 Shell 和任意网络权限，只做策略判断并调用受控工具；同时支持 Claude Code / Codex / Antigravity / Magpie 等外部智能体通过标准 Streamable HTTP / stdio MCP 实时“夺舍”任意业务线。
2. **受控工单执行与确定性例行层（`wt-protocol` + `wt-wo` + `wt-qbank` + `mingyue-core::routines`）**：一切改变游戏世界的操作必须封装为**工单（Work Order）**，经过静态 `lint`、前置断言 `pre`、插件化安全守卫 `GuardRule`、幂等 HTTP 执行、后置断言 `post` 并落盘可核验回执；日常快慢扫描、挑食轮换喂食、自动收菜扩繁、果园攒券、行商履约、地税预警均由确定性 Rust 代码 0 Token 自动运转。
3. **现代全平台观景与指挥工作台（`mingyue/dashboard` + `mingyue-server`）**：内嵌于单一可执行文件的现代化双主题 Web / PWA / 桌面无框应用，支持 Windows、Linux、macOS 与 Android 触屏设备。

---

## 二、Crate 分层职责

| Crate 路径 | 核心职责 | 关键扩展点 |
| :--- | :--- | :--- |
| `crates/wt-protocol` | 游戏协议、74 动词声明式注册表、连接池 `WhaleClient`、`mtime` 凭证缓存、动态网格 Dijkstra 寻路 | `register_custom_verb(VerbSpec)` |
| `crates/wt-qbank` | 零 IO 高命中率确定性考题求解器（11 大类题型 + 汉字奇偶标注 + 批量采矿多题求解） | `register_custom_solver(name, fn)` |
| `crates/wt-wo` | 工单静态 `lint`、递归下降 AST 断言求值器、插件化守卫管线、跨平台原子文件锁、回执执行与核验 | `GuardRule` trait + `register_custom_guard` |
| `crates/mingyue-core` | 多线名册、事件总线、内线通信、长期记忆、开号审批、夺舍租约、工具注册表、例行调度器、LLM 循环、MCP 服务、离线沙盒服 | `AgentTool` trait + `RoutineTask` trait |
| `crates/mingyue-server` | Axum HTTP/1.1 + SSE + ETag/304 + Gzip 服务、静态资源单文件内嵌、统一 CLI (`mingyue`) 与无控制台桌面端 (`mingyue-desktop`) | 路由挂载与自定义子命令 |

---

## 三、如何快速添加新逻辑（五分钟上手）

### 1. 新增一个游戏工单动词（Verb）
当游戏服务端上线新接口（例如 `POST /train/depart`）时，无需修改执行器主流程，只需在 `crates/wt-protocol/src/verbs.rs`（或运行时调用 `wt_protocol::register_custom_verb`）声明一个 `VerbSpec`：

```rust
use serde_json::json;
use wt_protocol::{register_custom_verb, LocatedRule, ParamSpec, ParamType, VerbSpec};

register_custom_verb(
    VerbSpec::post("train_depart", "/train/depart", "发车")
        .located(LocatedRule::Always)
        .evidence()
        .params(vec![
            ParamSpec::req("station", "station_grid_id", ParamType::Grid),
            ParamSpec::req("to", "target_block", ParamType::Block),
        ])
        .fixed_field("confirm", json!(true)),
);
```
注册后，`mingyue wo verbs`、`lint` 静态校验、位置状态机推演、幂等执行及各业务线动词白名单即可自动识别 `train_depart`。

### 2. 新增一条工单安全守卫（GuardRule）
若想增加新的资产风控（例如“禁止出售稀有品质传家宝”），在 `crates/wt-wo/src/guards.rs` 实现 `GuardRule` 并注册：

```rust
use wt_wo::{register_custom_guard, GuardContext, GuardRule};

pub struct HeirloomGuard;

impl GuardRule for HeirloomGuard {
    fn name(&self) -> &'static str {
        "heirloom_protection"
    }

    fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
        for step in ctx.lint.core_steps() {
            if step.verb == "dismantle"
                && step.args.get("item").and_then(|v| v.as_str()) == Some("itm_heirloom")
            {
                return Err("风控拦截：禁止拆解传家宝装备".into());
            }
        }
        Ok(())
    }
}

// 启动时注册即可生效：
register_custom_guard(HeirloomGuard);
```

### 3. 新增一道确定性考题求解器（Solver）
当小镇考务台出现新固定题型时，调用 `wt_qbank::register_custom_solver` 注册纯函数（返回 `None` 会自动回退给其他求解器或大模型）：

```rust
use wt_qbank::register_custom_solver;

register_custom_solver("tide_cycle", |prompt| {
    let body = wt_qbank::strip_exam_header(prompt);
    if body.contains("潮汐周期为 12 小时") {
        // 解析参数后返回答案字符串
        return Some("12".to_string());
    }
    None
});
```

### 4. 新增一个大模型 / MCP 工具（AgentTool）
在 `crates/mingyue-core/src/tools.rs` 实现 `AgentTool` trait，然后通过 `registry.register_tool(Arc::new(MyTool))` 注册到 `ToolRegistry`：
- 若 `is_read_only(&self) -> true`：大脑在同一轮思考中并排调用多个只读工具时会自动使用 `join_all` 并发执行并保序返回，同时 MCP 自动标记 `readOnlyHint: true`；
- 若 `is_read_only(&self) -> false`：自动按串行顺序安全执行并触发看板 `dirty` 增量推送。

### 5. 新增一项后台零 Token 例行任务（RoutineTask）
在 `crates/mingyue-core/src/routines.rs` 实现 `RoutineTask` trait，声明 `id()`、`interval_ms()`、可选的 `enabled(&ctx)`，并以 `fn tick<'a>(&'a self, ctx: &'a Arc<HubContext>) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>` 返回异步任务；随后通过 `runner.register_routine(Arc::new(MyRoutine))` 注册进 `RoutineRunner`，即可纳入统一的熔断保护、暂停开关与状态监控。
