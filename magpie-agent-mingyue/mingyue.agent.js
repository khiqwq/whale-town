// 溟月中枢（鲸鲸小镇专用 agent：python -m mingyue）的大模型配置有三层：
// 默认值 → mingyue.json / mingyue.secrets.json → ~/.config/mingyue/magpie.json（这一层归 magpie）。
// magpie.json 里 llm.base_url、llm.api_key、llm.model 三样都在，溟月就改走 magpie 的网关；
// 它每 3 秒看一眼这个文件，换模型不用重启。关掉接入，magpie 把写进去的键原样收回，溟月回到自己的配置。
//
// 整个溟月在 Agents 页只占这一行。这一行选的模型是所有 agent 的默认；展开它，「设置」里每个 agent 有两项：
// 「农长 · 模型」「农长 · 思考强度」（同主模型 / 跟随默认 = 不单独设），最前面还有「所有 agent · 思考强度」。
// 这些条目在 settings.gen.js 里，由溟月按编制和 magpie 的模型目录生成，变了就让 magpie 重新载入本插件。
// 不开 magpie 的 Effort 字段：那是网关按 key 统一盖上去的，会把每个 agent 各自的思考强度全盖掉；
// 思考强度由溟月自己按 agent 加到请求上。
import { SETTINGS } from "./settings.gen.js"

const ICON = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCA2NCA2NCI+PHJlY3Qgd2lkdGg9IjY0IiBoZWlnaHQ9IjY0IiByeD0iMTQiIGZpbGw9IiMxYjIzNDAiLz48Y2lyY2xlIGN4PSIzMSIgY3k9IjI3IiByPSIxNiIgZmlsbD0iI2YwZGZhMCIvPjxjaXJjbGUgY3g9IjM5IiBjeT0iMjIiIHI9IjE0IiBmaWxsPSIjMWIyMzQwIi8+PHBhdGggZD0iTTYgNDZjNi01IDExLTUgMTcgMHMxMSA1IDE3IDAgMTEtNSAxOCAwdjEySDZ6IiBmaWxsPSIjM2Q3YmJmIi8+PHBhdGggZD0iTTYgNTJjNi00IDExLTQgMTcgMHMxMSA0IDE3IDAgMTEtNCAxOCAwdjZINnoiIGZpbGw9IiM1YWE5ZTYiLz48L3N2Zz4="

export const agent = {
  id: "mingyue",
  name: "溟月中枢",
  icon: ICON,
  config: "~/.config/mingyue/magpie.json",
  model: "llm.model",
  ua: ["mingyue"],
  settings: SETTINGS,
  notice: "3 秒内生效，不用重启。这一行选的模型是所有 agent 的默认；展开这一行，「设置」里能给每个 agent 单独选模型、定思考强度。",
}

export function connect({ gateway, models }) {
  return {
    "llm.base_url": gateway.v1,
    "llm.api_key": gateway.key,
    "llm.provider": "magpie",
    // 看板「人格」里给各 agent 选专属模型用；magpie 的模型一变就会再叫一次 connect，这份目录跟着更新
    "llm.models": (models || []).map((m) => ({ id: m.id, name: m.name || m.id })),
  }
}
