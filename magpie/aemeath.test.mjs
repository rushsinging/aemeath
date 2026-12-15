import { expect, test } from "bun:test"
import { agent, connect } from "./aemeath.agent.js"

const gateway = { url: "http://127.0.0.1:3425", v1: "http://127.0.0.1:3425/v1", key: "magpie-aemeath" }
const provider = (result) => result["models.providers.Magpie"]

test("registers aemeath's JSON config, default model path and merge boundary", () => {
  expect(agent).toMatchObject({
    id: "aemeath",
    name: "Aemeath",
    bin: "aemeath",
    config: "~/.agents/aemeath.json",
    model: "models.default",
    prefix: "Magpie/",
    ua: ["aemeath"],
    merge: ["models.providers.Magpie"],
  })
})

test("connects aemeath to magpie with provider-level attribution", () => {
  const result = connect({ gateway, model: { id: "deepseek/deepseek-flash" }, models: [] })
  expect(provider(result)).toEqual({
    baseUrl: gateway.v1,
    apiKey: gateway.key,
    driver: "openai",
    userAgent: "aemeath",
    models: [{ id: "deepseek/deepseek-flash" }],
  })
  // Magpie writes models.default itself, using this prefix and the full id.
  expect(agent.prefix).toBe("Magpie/")
  expect(result).not.toHaveProperty("models.default")
})

test("lists every available model and omits unknown or zero limits", () => {
  const result = connect({
    gateway,
    models: [
      { id: "known", context: 128000, output: 4096 },
      { id: "unknown", context: 0, output: 0 },
      { id: "missing-limits" },
    ],
  })
  expect(provider(result).models).toEqual([
    { id: "known", contextWindow: 128000, max_tokens: 4096 },
    { id: "unknown" },
    { id: "missing-limits" },
  ])
})

test("filters ultra and chooses reasoning efforts in aemeath priority order", () => {
  const priority = ["medium", "high", "low", "max", "xhigh", "minimal", "off", "none"]
  for (let index = 0; index < priority.length; index++) {
    const efforts = ["ultra", ...priority.slice(index)]
    efforts[1] = efforts[1].toUpperCase()
    const result = connect({ gateway, model: { id: "reasoning", efforts }, models: [] })
    expect(provider(result).models[0].reasoning_effort).toBe(priority[index])
  }
})

test("omits reasoning_effort when ultra is the only offered level", () => {
  const result = connect({ gateway, model: { id: "ultra-only", efforts: ["ultra"] }, models: [] })
  expect(provider(result).models[0]).not.toHaveProperty("reasoning_effort")
})

test("falls back to none when none is the only offered level", () => {
  const result = connect({ gateway, model: { id: "none-only", efforts: ["none"] }, models: [] })
  expect(provider(result).models[0].reasoning_effort).toBe("none")
})

test("prefers medium over none when both are offered", () => {
  const result = connect({ gateway, model: { id: "none-and-medium", efforts: ["none", "medium"] }, models: [] })
  expect(provider(result).models[0].reasoning_effort).toBe("medium")
})

test("declares image input only for models that explicitly support images", () => {
  const result = connect({
    gateway,
    models: [{ id: "vision", images: true }, { id: "text", images: false }, { id: "unspecified" }],
  })
  expect(provider(result).models[0].input).toEqual(["text", "image"])
  expect(provider(result).models[1]).not.toHaveProperty("input")
  expect(provider(result).models[2]).not.toHaveProperty("input")
})

test("adds the selected model when it is absent from the available list", () => {
  const result = connect({
    gateway,
    model: { id: "selected/with/slashes", name: "Selected" },
    models: [{ id: "existing" }],
  })
  expect(provider(result).models).toEqual([{ id: "existing" }, { id: "selected/with/slashes", name: "Selected" }])
})

test("writes only useful display names", () => {
  const result = connect({ gateway, models: [{ id: "same", name: "same" }, { id: "blank", name: "  " }] })
  expect(provider(result).models).toEqual([{ id: "same" }, { id: "blank" }])
})

test("handles empty input and a non-array model list without throwing", () => {
  expect(() => connect({ gateway })).not.toThrow()
  expect(provider(connect({ gateway })).models).toEqual([])
  expect(provider(connect({ gateway, models: null })).models).toEqual([])
  expect(provider(connect()).models).toEqual([])
})

test("publishes a declarative package with an inline 96x96 head-cropped agent icon and a raw URL plugin icon", async () => {
  const pkg = await Bun.file(new URL("../package.json", import.meta.url)).json()
  expect(pkg.magpie.agent).toBe("./magpie/aemeath.agent.js")
  expect(pkg.magpie.icon).toBe(
    "https://raw.githubusercontent.com/rushsinging/aemeath/main/docs/visual/aemeath-icon-avatar.png",
  )
  // The Agents row only reads agent.icon, so it carries a 96x96 inline head-cropped icon.
  expect(agent.icon.startsWith("data:image/png;base64,")).toBe(true)
  expect(agent.icon.length).toBeGreaterThan(5_000)
  expect(agent.icon.length).toBeLessThan(40_000)
  expect(pkg).not.toHaveProperty("main")
  expect(pkg).not.toHaveProperty("dependencies")
})
