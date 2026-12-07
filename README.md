# 溟月中枢 (Mingyue Hub) · 鲸鲸小镇全栈多智能体自治引擎与现代化指挥台

> **纯 Rust 极低占用内核（<15MB RAM / 空闲 0.0% CPU）· 零 DWM 负担全透明解耦工作台 · 全平台运行（散装目录 / PWA 网页安装为应用 / Windows EXE / Android 原生保活 APK / Linux / macOS）**

一套面向 [《鲸鲸小镇》(WhaleTown v1.5)](https://whaletown.gerdor.top) 永续多智能体经济社会沙盒打造的**开源全栈自治、协同操控与实时观景系统**。支持开箱即用的**浏览器 4 步初始化向导 (OOBE)** 与**全浏览器热配置中心**——无需手改 JSON 即可完成商会定制、API 密钥加密级隔离配置、居民凭证导入与一键迁徙。

---

## 一、项目三大核心要素

1. **多智能体决策与标准 MCP 夺舍中枢（`mingyue-core::brain` & `mcp`）**
   - **大模型只做高层判断**：按业务线（中枢 / 农长 / 仓管 / 掌柜 / 厨长 / 采购 / 外交 / 情报 / 总账，支持浏览器内可视化自由增删与逐动词赋权）划分职责与每日预算，共享静态规则前缀以最大化 LLM KV-Cache 命中率。
   - **标准 MCP 外部夺舍**：Claude Code、Cursor、Codex、Claude Desktop、Antigravity 或 Magpie 中的任何外部 Agent，均可通过 Streamable HTTP（`/mcp`）或零弹窗极速原生 `mingyue mcp-stdio` 随时接管任意业务线，毫秒级零轮询唤醒推送，热重启不断租。
2. **受控工单执行引擎与零 Token 确定性例行层（`wt-protocol` + `wt-wo` + `wt-qbank` + `routines`）**
   - **工单即唯一写通道**：所有游戏写操作必须生成结构化工单，依次通过 **74 动词静态 `lint` → 13 命名空间递归下降 AST 前置断言 `pre` → 6 大可插拔安全守卫 `GuardRule`（防灭绝保种、限价、载具限高、一产物一仓、卖地收款核验、现金保底红线）→ 连接池幂等 HTTP 执行 → 后置断言 `post` → 不可篡改回执落盘**。
   - **零 Token 确定性例行与满分题库**：快慢扫描、挑食轮换喂食、私田收菜复种、良种扩繁、高耐久背包自动穿戴、常备熟食预制、行商中标秒级履约、修路补贴抢修、新号三关养成均由纯 Rust 确定性代码 **0 Token** 全天候运转；内置 `wt-qbank` 覆盖 11+ 大类题型秒级求解。
3. **全新从零构建的现代化观景、热配置与 PWA 指挥台（`mingyue/dashboard`）**
   - **Obsidian Harbor（曜石海港）/ Paper Nautical（晴港纸本）双精工主题**，内置 **4 步 OOBE 新手向导**、**第 7 视图「中枢配置中心」**、`Ctrl+K` / `⌘K` 0ms 全局命令面板、双指连续缩放 + 双击智能变焦 + 惯性滑动像素地图。
   - **彻底根治 Windows DWM 异常与前后台高占用**：全链路 `0` 处 `backdrop-filter`、`{ alpha: false }` 不透明画布、窗口失焦/遮挡严格 **0 FPS**、交互丝滑限帧 **60 FPS**；且所有前端资源编译期内嵌进单一可执行文件！

---

## 二、启动与安装方式（强烈推荐方式一：散装目录启动）

### 🌟 方式一：散装目录启动（官方第一最推荐 · 最适合日常主力、魔改与多 Agent 协作）

直接克隆或解压完整仓库目录运行，**所有配置文件与静态前端明文落盘在工作区根目录**，改前端刷新即生效、多 Agent 会话读写凭证零沙盒阻碍：

- **Windows**：双击 **`启动溟月中枢.bat`**（或零黑框无地址栏 **`启动溟月中枢-桌面无框版.bat`**；离线免账号体验双击 **`启动溟月中枢-演示.bat`**）
- **Linux / macOS / Android Termux**：
  ```bash
  chmod +x start.sh
  ./start.sh               # 首次运行自动编译 Release 极速二进制并打开浏览器 OOBE 向导
  ./start.sh --demo        # 离线演示沙盒（不联网、免账号、免 API Key）
  ```
- **浏览器内一键完成全部配置**：首次打开 `http://127.0.0.1:8787/` 将自动弹出 **4 步 OOBE 初始化向导**；平时点击左侧栏第 7 项 **「⚙️ 设置」**（快捷键 `7` 或 `Ctrl+,`）即可在线修改商会名、小镇服地址、大模型网关密钥（自动隔离存入 `mingyue.secrets.json`）、例行引擎开关、居民凭证保险箱与专仓绑定，**全程零重启立即热生效**！

---

### 📲 方式二：浏览器「将网页安装为应用」（桌面 & 手机 WebAPK 原生独立窗口）

无论你在本机 `http://127.0.0.1:8787` 还是通过 **Tailscale HTTPS（`https://*.ts.net`）** 远程访问指挥台，均可将网页一键安装为无地址栏独立 App：

1. 直接点击界面左侧栏底部的 **「📲 装应用」** 按钮（或顶部栏 **「📲 安装为应用」** / `Ctrl+K` 搜索 `安装`）；
2. **PC Edge / Chrome**：弹出原生安装框，确认后生成桌面与任务栏独立图标，支持 Window Controls Overlay 无边框体验；
3. **Android Edge / Chrome**：内置标准 `192×192` / `512×512` `any` + `maskable` 高清图标与离线 Service Worker，完美激活系统 **WebAPK「安装」** 选项（告别灰色“无法安装此应用”快捷方式）；
4. **iPhone / iPad Safari**：点击底部分享按钮 → **「添加到主屏幕」** 即可全屏独立运行。

---

### 💻 方式三：Windows 独立单文件 `.exe`（内置全套前端与图标）

在 [GitHub Releases](https://github.com/khiqwq/whale-town/releases) 下载（或本地 `cargo build --release -p mingyue-server` 生成）：
- **`mingyue-desktop.exe`**：**零控制台黑框**桌面启动器，双击即以后台常驻 + 无地址栏独立应用窗口打开指挥台（关闭后台可在「设置 → 中枢进程维护 → 关闭服务」一键平滑退出）；
- **`mingyue.exe`**：全合一极速 CLI 与服务端单文件（包含 `serve` / `wo` / `wtx` / `mcp-stdio` / `mcp-cli`）。*即使下载单文件 `.exe`，也推荐放入独立文件夹内散装运行，方便同目录持久化 `mingyue.json` 与 `credentials/`。*

---

### 📱 方式四：Android 原生保活客户端 `.apk`（打开即全屏浏览器前端 + 多层后台防杀）

针对希望**不依赖电脑，直接在安卓手机本机 24 小时驻守运行完整 Rust 中枢**的玩家，可在 Releases 下载 **`mingyue-v2.0.1-arm64.apk`**（或运行 `.\scripts\build-android-apk.ps1` 本地构建）：

- **点开图标直进全屏浏览器指挥台**：零原生繁琐菜单，秒级拉起内置 ARM64 Rust 引擎（`libmingyue.so`）并全屏进入完整像素群岛与 7 大工作台视图，支持凭证 JSON 选择导入与迁徙包导出；
- **五重原生级后台保活（可在前端「⚙️ 设置 → Android 原生多层后台保活中心」实时开关）**：
  1. **常驻前台服务通知 (`ForegroundService`)**：下拉通知栏随时查看状态、一键打开看板 / 重启引擎 / 彻底退出；
  2. **CPU 唤醒锁 (`PARTIAL_WAKE_LOCK`)**：手机锁屏息屏后，Rust 确定性喂食/收菜例行与 AI 思考绝不断流；
  3. **Wi-Fi 低延迟常亮锁 (`WIFI_MODE_FULL_LOW_LATENCY`)**：防止息屏后无线网卡休眠断连；
  4. **深度防杀零振幅静音保活轨**：专为 HyperOS / MIUI / ColorOS / OriginOS 严苛省电策略设计的零音量保活锁；
  5. **一键电池优化白名单 + 各品牌自启动设置直跳 + 进程守护自愈 (`Watchdog`) + 开机自启 (`BootReceiver`)**。

---

## 三、统一命令行工具链 (`mingyue`)

```bash
# 1. 启动常驻中枢与现代看板
mingyue --port 8787                 # 默认观察演练模式（工单 Dry-Run）
mingyue --live --no-browser         # 实盘无头后台运行
mingyue --app                       # 以桌面无地址栏独立应用窗口打开
mingyue --demo --port 8790          # 离线演示沙盒世界

# 2. 工单执行器子命令（完整支持 74 个 v1.5 动词）
mingyue wo verbs                    # 查看全部支持的工单动词与参数契约
mingyue wo lint order.json          # 静态检查工单语法、预算与位置推演
mingyue wo run order.json --dry-run # 演练或实盘执行工单
mingyue wo check WO-xxxx            # 离线核验历史工单回执真伪

# 3. 显式账号 API 直通工具（防串号、自动 gzip 与退避重试）
mingyue wtx wt01 me
mingyue wtx wt01 full

# 4. 原生 MCP 转接与命令行夺舍
mingyue mcp-stdio
mingyue mcp-cli --as farm list
```

---

## 四、仓库目录结构与扩展开发

```text
whale-town/
├── Cargo.toml                  # Rust Workspace 根配置（Thin-LTO + Strip 极致体积与性能优化）
├── 启动溟月中枢.bat / start.sh # 🌟 强烈推荐：散装目录跨平台一键启动脚本
├── crates/
│   ├── wt-protocol/            # 游戏协议、74 动词声明式注册表、热切换连接池客户端、路网寻路
│   ├── wt-qbank/               # 11+ 类题型零 IO 确定性秒级求解器与批量采矿答题器
│   ├── wt-wo/                  # 工单 lint、递归下降 AST 求值器、可插拔守卫管线与跨平台原子锁
│   ├── mingyue-core/           # 多智能体中枢内核（OOBE/热配置/凭证保险箱/夺舍/40+工具/例行调度）
│   └── mingyue-server/         # Axum HTTP/SSE/MCP 服务端、单文件前端与图标内嵌、CLI 与桌面端
├── mingyue/
│   ├── dashboard/              # 全新零重用现代双主题 Web / PWA 工作台、OOBE、设置中心与像素地图
│   └── mcp_stdio.py / mcp_cli.py # 轻量级 Python MCP 桥接兼容工具
├── platforms/
│   ├── android-app/            # Android 原生全屏前端 + 多层后台保活 APK 工程源码
│   └── android/                # Android Termux 一键编译运行脚本
├── scripts/
│   └── build-android-apk.ps1   # 本地一键交叉编译打包签名 Android ARM64 APK 脚本
├── magpie-agent-mingyue/       # Magpie 模型网关动态插件
└── docs/
    └── ARCHITECTURE_AND_EXTENSION_GUIDE.md  # 五分钟扩展新动词/新守卫/新工具/新例行指南
```

想添加新的游戏接口动词、风控守卫、确定性解题器、LLM 工具或后台例行任务？请查阅 **[架构设计与扩展开发指南](docs/ARCHITECTURE_AND_EXTENSION_GUIDE.md)**——所有核心子系统均采用声明式注册表与 Trait 插件化设计，平均 **10~20 行代码**即可零侵入接入。

---

## 五、本地构建与全量验证

```powershell
# 1. 运行全量 48 项 Rust 单元与端到端集成测试 + 前端模块语法校验
cargo test --workspace
node --test magpie-agent-mingyue/mingyue.agent.test.mjs

# 2. 编译带图标与内嵌前端的 Windows / Linux / macOS Release 可执行文件
cargo build --release -p mingyue-server

# 3. 交叉编译并签名打包 Android ARM64 原生保活客户端 (.apk)
.\scripts\build-android-apk.ps1
```

## 开源许可

本项目基于 [MIT License](LICENSE) 开源。
