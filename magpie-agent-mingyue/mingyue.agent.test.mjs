// node --test   （在本目录下运行）
import { test } from "node:test"
import assert from "node:assert/strict"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"
import { agent, connect } from "./mingyue.agent.js"

const here = dirname(fileURLToPath(import.meta.url))
const input = {
  gateway: { url: "http://127.0.0.1:3427", v1: "http://127.0.0.1:3427/v1", key: "magpie-mingyue" },
  model: { id: "auto/deepseek-v3", name: "DeepSeek V3" },
  models: [
    { id: "auto/deepseek-v3", name: "DeepSeek V3", context: 128000 },
    { id: "auto/claude-sonnet-4-5" },
  ],
  agent: { id: "mingyue", config: "/home/u/.config/mingyue/magpie.json" },
}

// Mirrors Rust `mingyue_core::config::read_magpie` contract
function parseMagpieOverlay(rawJson) {
  const doc = JSON.parse(rawJson)
  const llm = doc?.llm
  if (!llm || llm.provider !== "magpie" || !llm.base_url || !llm.api_key || !llm.model) {
    return null
  }
  const lanes = {}
  for (const [slug, ov] of Object.entries(doc?.lanes || {})) {
    if (ov && typeof ov === "object") {
      lanes[slug] = { model: ov.model ?? null, effort: ov.effort ?? null }
    }
  }
  return {
    via: "magpie",
    base_url: llm.base_url,
    api_key: llm.api_key,
    model: llm.model,
    models: Array.isArray(llm.models) ? llm.models : [],
    default_effort: doc?.defaults?.effort ?? null,
    lanes,
  }
}

test("says where 溟月中枢 keeps its model", () => {
  assert.equal(agent.id, "mingyue")
  assert.equal(agent.config, "~/.config/mingyue/magpie.json")
  assert.equal(agent.model, "llm.model")
  assert.ok(agent.icon.startsWith("data:image/svg+xml;base64,"))
  assert.equal(agent.effort, undefined)
})

test("its settings pass magpie's checks (agentplug.checkSettings), or magpie won't load the plugin", () => {
  const s = agent.settings
  assert.ok(Array.isArray(s) && s.length >= 1 && s.length <= 24)
  const keys = new Set(), paths = [agent.model]
  for (const x of s) {
    assert.match(x.key, /^[a-z0-9][a-z0-9._-]{0,63}$/)
    assert.ok(!["model", "provider", "effort", "subagent"].includes(x.key), x.key)
    assert.ok(!keys.has(x.key), x.key)
    keys.add(x.key)
    assert.ok(String(x.label || "").trim(), x.key)
    const p = x.path || x.key
    for (const o of paths) assert.ok(!(p === o || p.startsWith(o + ".") || o.startsWith(p + ".")), `${p} vs ${o}`)
    paths.push(p)
    assert.equal(x.type, "choice")
    const vals = x.options.map((o) => o.value)
    assert.ok(vals.length >= 2 && vals.length <= 24, `${x.key}: ${vals.length}`)
    assert.equal(new Set(vals).size, vals.length)
    assert.ok(vals.every((v) => v && !/[\r\n]/.test(v)))
    assert.ok(vals.includes(x.default))
  }
  assert.equal(s[0].key, "default-effort")
  assert.ok(s.some((x) => x.path.startsWith("lanes.") && (x.path.endsWith(".effort") || x.path.endsWith(".model"))))
})

test("the package declares the agent with the same icon", () => {
  const pkg = JSON.parse(readFileSync(join(here, "package.json"), "utf8"))
  assert.equal(pkg.magpie.agent, "./mingyue.agent.js")
  assert.equal(pkg.magpie.icon, agent.icon)
  assert.ok(pkg.files.includes("settings.gen.js"))
})

test("points 溟月 at magpie's gateway with its own key and magpie's model list", () => {
  assert.deepEqual(connect(input), {
    "llm.base_url": "http://127.0.0.1:3427/v1",
    "llm.api_key": "magpie-mingyue",
    "llm.provider": "magpie",
    "llm.models": [
      { id: "auto/deepseek-v3", name: "DeepSeek V3" },
      { id: "auto/claude-sonnet-4-5", name: "auto/claude-sonnet-4-5" },
    ],
  })
})

test("what magpie writes matches mingyue's magpie.json schema", () => {
  const tempDir = mkdtempSync(join(tmpdir(), "mingyue-magpie-"))
  try {
    const file = {}
    const put = (path, v) => {
      const ks = path.split(".")
      let o = file
      for (const k of ks.slice(0, -1)) o = o[k] ??= {}
      o[ks.at(-1)] = v
    }
    put(agent.model, input.model.id)
    for (const [k, v] of Object.entries(connect(input))) put(k, v)
    const p = join(tempDir, "magpie.json")
    writeFileSync(p, JSON.stringify(file))

    const out = parseMagpieOverlay(readFileSync(p, "utf8"))
    assert.equal(out.via, "magpie")
    assert.equal(out.model, input.model.id)
    assert.equal(out.base_url, input.gateway.v1)
    assert.equal(out.models.length, 2)

    const laneSetting = agent.settings.find((x) => x.path.startsWith("lanes."))
    assert.ok(laneSetting)
    const slug = laneSetting.path.split(".")[1]
    put(`lanes.${slug}.model`, "auto/claude-sonnet-4-5")
    put(`lanes.${slug}.effort`, "high")
    put("defaults.effort", "low")
    writeFileSync(p, JSON.stringify(file))

    const lanes = parseMagpieOverlay(readFileSync(p, "utf8"))
    assert.deepEqual(lanes.lanes[slug], { model: "auto/claude-sonnet-4-5", effort: "high" })
    assert.equal(lanes.default_effort, "low")

    writeFileSync(p, JSON.stringify({ llm: {} }))
    assert.equal(parseMagpieOverlay(readFileSync(p, "utf8")), null)
  } finally {
    rmSync(tempDir, { recursive: true, force: true })
  }
})
