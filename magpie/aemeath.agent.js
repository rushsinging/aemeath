// aemeath reads a strict JSON configuration at startup. Magpie supplies the
// selected model through agent.model and agent.prefix; this module describes
// the OpenAI-compatible Magpie provider and its explicitly listed models.
export const agent = {
  id: "aemeath",
  name: "aemeath",
  icon: "https://raw.githubusercontent.com/rushsinging/aemeath/main/docs/visual/aemeath-icon-circle.png",
  bin: "aemeath",
  config: "~/.agents/aemeath.json",
  model: "models.default",
  prefix: "Magpie/",
  ua: ["aemeath"],
  merge: ["models.providers.Magpie"],
  notice: "aemeath 在启动时读取配置：重启 aemeath 后生效。aemeath reads its configuration at startup: restart it to use the new model.",
}

const supportedEfforts = new Set(["off", "none", "minimal", "low", "medium", "high", "xhigh", "max"])
const effortPriority = ["medium", "high", "low", "max", "xhigh", "minimal", "off"]

function modelEntry(model) {
  if (!model || typeof model.id !== "string" || !model.id) return null

  const entry = { id: model.id }
  if (typeof model.name === "string" && model.name.trim() && model.name !== model.id) entry.name = model.name
  if (model.context > 0) entry.contextWindow = model.context
  if (model.output > 0) entry.max_tokens = model.output
  if (model.images === true) entry.input = ["text", "image"]

  const efforts = Array.isArray(model.efforts) ? model.efforts : []
  const available = efforts
    .filter((effort) => typeof effort === "string")
    .map((effort) => effort.toLowerCase())
    .filter((effort) => supportedEfforts.has(effort))
  for (const effort of effortPriority) {
    if (available.includes(effort)) {
      entry.reasoning_effort = effort
      break
    }
  }

  return entry
}

export function connect({ gateway, model, models } = {}) {
  const available = Array.isArray(models) ? models.slice() : []
  if (model && typeof model.id === "string" && model.id && !available.some((item) => item?.id === model.id)) {
    available.push(model)
  }

  const provider = {
    baseUrl: gateway?.v1,
    apiKey: gateway?.key,
    driver: "openai",
    userAgent: "aemeath",
    models: available.map(modelEntry).filter(Boolean),
  }

  return { "models.providers.Magpie": provider }
}
