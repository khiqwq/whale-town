# magpie-agent-mingyue

把「溟月中枢」（鲸鲸小镇专用 agent，`python -m mingyue`）接进 [magpie](https://usemagpie.ai)。
装好以后，它和 Claude Code、Codex 一起出现在 magpie 的 **Agents** 页：在它那一行选一个 magpie 的模型，
溟月的大模型请求就改走 magpie 网关；关掉就回到溟月自己的配置。

整个溟月只占这一行。展开它，「设置」里每个 agent（中枢、农长、情报……）都能单独选模型、定思考强度，
见下面「每个 agent 的模型和思考强度」。

## 安装

```powershell
magpie plugin add ./magpie-agent-mingyue
```

magpie 要看到 `~/.config/mingyue/magpie.json` 才会把溟月中枢列出来。这个文件溟月每次启动都会自动建好，
是个空的 `{}`；没启动过的话，手动建一个也行。

## 用法

- **接入**：在 Agents 页「溟月中枢」那一行选模型，或者用命令行：

  ```powershell
  magpie mingyue auto/deepseek-v3
  ```

- **生效**：溟月每 3 秒看一次这个文件，有变化就换模型，**不用重启**。看板「大脑」页会显示「已接入 magpie」，
  各 agent 的模型标签前面会多一个 `magpie` 标识。
- **给单个 agent 换模型**：展开「溟月中枢」那一行，在「设置」里改「农长 · 模型」这样的项（见下）。
  也可以在看板「舰队」页 → 某个 agent 的「设置」→「专属模型」里，从 magpie 的模型里挑；两边都设了，以 magpie 为准。
  如果选的模型 magpie 里没有，这个 agent 会先用默认模型，并在看板上告警。
- **思考强度**：同样在「设置」里。「所有 agent · 思考强度」是默认，「农长 · 思考强度」只管农长。
- **断开**：在 Agents 页关掉，或者用命令行：

  ```powershell
  magpie mingyue disconnect
  ```

  magpie 会把它写进去的键收回，溟月回到 `mingyue.secrets.json` 里自己的配置。

## 接入后 magpie 写了什么

文件是 `~/.config/mingyue/magpie.json`：

```json
{
  "llm": {
    "model": "auto/deepseek-v3",
    "base_url": "http://127.0.0.1:3427/v1",
    "api_key": "（magpie 给溟月单独发的 key，Usage 页按它记账）",
    "provider": "magpie",
    "models": [{ "id": "…", "name": "…" }]
  }
}
```

溟月的大模型配置一共三层，后面的盖住前面的：

1. 默认值；
2. `mingyue.json` + `mingyue.secrets.json`；
3. 这个文件。

第三层要 `base_url`、`api_key`、`model` 三样都在才算接入。`models` 是 magpie 当前的模型目录：
magpie 的模型一有变化，它就会重新写一遍。

## 每个 agent 的模型和思考强度

都在「溟月中枢」这一行里：展开它，「设置」里是这些项。

| 设置 | 管什么 |
| --- | --- |
| 所有 agent · 思考强度 | 默认思考强度；「跟随溟月自己的配置」= 用 `mingyue.json` 里的 |
| 中枢 · 模型、农长 · 模型…… | 只管这一个 agent；「同主模型」= 用这一行上面选的模型 |
| 中枢 · 思考强度、农长 · 思考强度…… | 只管这一个 agent；「跟随默认」= 用上面那项（看板里给它单独设过的，先用看板的） |

- 值写在 `~/.config/mingyue/magpie.json` 的 `lanes.<agent>.model`、`lanes.<agent>.effort`、`defaults.effort`。
  溟月每 3 秒看一次，不用重启。选「同主模型」「跟随默认」时 magpie 不写这个键。
- 这些项由溟月生成在 `settings.gen.js` 里（`mingyue.agent.js` 引用它）。编制或 magpie 的模型目录一变，
  溟月就重写它，再替你跑 `magpie plugin add` 让 magpie 重新载入；只在这个插件已经装上时才跑。
- magpie 的限制：
  - 一行最多 24 项设置，所以最多放 11 个 agent，再多的在看板里设；
  - 一个菜单最多 24 项，所以模型菜单除「同主模型」外列 23 个：路由组优先，同一个模型只列一个，已经选了的一定在。
    要别的模型，在看板里选。
- 只有一个 key，用量都记在「溟月中枢」名下；分 agent 看，用路由页、用量里的会话名（见下）。
- 这一行不开 magpie 自带的 Effort 字段：网关会按 key 把它统一加到每个请求上，各 agent 自己的思考强度就全被盖掉了。
  思考强度由溟月按 agent 加在请求里。
- 看板上，magpie 定的模型后面标「magpie」，思考强度后面标「·magpie」。

## 会话名

溟月经 magpie 发的每个请求都带 `X-Magpie-Session: <agent 名>`。
magpie 的路由页、用量里显示「农长」「情报」，不再是 magpie 自己起的 `magpie-4b8b5…`；同一个 agent 的请求归到一个会话。

## 让 magpie 里的 agent 接管溟月的 agent（MCP）

溟月中枢自带一个 MCP 服务，详见 [mingyue/README.md](../mingyue/README.md) 的「外部 agent 夺舍（MCP）」一节。
登记进 magpie 的 Library 后，magpie 管的 Claude Code、Codex 等都能用：

```powershell
magpie library mcp add mingyue python ./mingyue/mcp_stdio.py call-timeout=90 --local
```

```powershell
magpie library mcp router mingyue direct
```

- `--local`：只在这台电脑上，同步和备份都不带走（路径和 token 文件都是本机的）。
- `direct`：每个 agent 自己起一个转接，各是一个会话，接管时看得出是谁。
- 暂时收起：`magpie library mcp off mingyue`（`on` 放回来）。不要了：`magpie library mcp rm mingyue`。

## 测试

```powershell
node --test
```

- 照 magpie 的 `checkSettings` 查一遍「设置」里的每一项：一项不合规，magpie 整个插件都载不进来。
- 最后一条测试会调溟月自己的 `read_magpie`，确认 magpie 写出来的文件溟月能认作「已接入」，「设置」里的值也读得到；
  断开后认作「未接入」。
