# @magpie-community/agent-aemeath

Adds [Aemeath](https://github.com/rushsinging/aemeath), the Rust-native terminal coding agent, to magpie's Agents page. Pick a magpie model and this plugin connects aemeath to magpie's OpenAI-compatible gateway.

## Install

Install aemeath separately, then add the plugin directly from its repository:

```sh
magpie plugin add github:rushsinging/aemeath
```

For a local checkout, add it by path instead:

```sh
magpie plugin add /path/to/aemeath
```

To uninstall the plugin, run `magpie plugin remove`.

## Icon

The icon is inlined as a data URI in both places that magpie reads: `package.json` under `magpie.icon` (the plugin card) and `agent.icon` in the agent definition (the Agents row). The GitHub repository is private, so magpie cannot anonymously fetch an icon from a raw GitHub URL, and when the plugin is installed from git that external link is unavailable. The Agents row only renders `agent.icon`, so the plugin card icon alone is not enough.

## Use

Choose a model in **aemeath**'s row on magpie's **Agents** page. Restart aemeath after changing the model or switching the integration off: aemeath reads its configuration at startup.

Magpie writes `~/.agents/aemeath.json`, a strict JSON file. A resulting configuration looks like this (the angle-bracket values are placeholders):

```json
{
  "models": {
    "default": "Magpie/<provider>/<model>",
    "providers": {
      "Magpie": {
        "baseUrl": "http://127.0.0.1:3425/v1",
        "apiKey": "magpie-aemeath",
        "driver": "openai",
        "userAgent": "aemeath",
        "models": [
          {
            "id": "<provider>/<model>",
            "name": "Example model",
            "input": ["text", "image"],
            "contextWindow": 200000,
            "max_tokens": 8192,
            "reasoning_effort": "medium"
          }
        ]
      }
    }
  }
}
```

The default starts with the `Magpie/` provider prefix; the remainder is the selected model's complete id, including any slashes. The provider's `models` array explicitly contains every available magpie model and adds the selected model if it was not already listed. Each entry always has the API model `id`. Display names, image input, context and output limits, and reasoning effort are included only when known and applicable.

## Configuration safety

Magpie applies the returned values key by key rather than replacing the whole JSON file. Before writing, it backs up each original value and its type. Choosing another model updates the managed values; switching back or disabling the integration restores those values and removes keys that did not previously exist.

The `merge` declaration for `models.providers.Magpie` preserves other members that you already have inside that provider object. When the integration is switched off, only members written by magpie are removed or restored. Attribution is provider-scoped through `userAgent: "aemeath"`; the plugin does not change aemeath's global `api.user_agent`.

## Model mapping notes

- aemeath has no `/v1/models` dynamic discovery here, so every usable model is listed explicitly in `models.providers.Magpie.models`.
- Zero or missing `context` and `output` values do not produce `contextWindow` or `max_tokens`; no zero-valued limits are invented.
- `input: ["text", "image"]` is written only when magpie reports `images: true`.
- Unsupported effort levels such as `ultra` are filtered out case-insensitively. From the remaining levels, the plugin chooses the first available in this order: `medium`, `high`, `low`, `max`, `xhigh`, `minimal`, `off`. If none is available, it omits `reasoning_effort`.

How agent plugins work: [magpie plugin documentation](https://usemagpie.ai/docs/plugins#agents). For the aemeath configuration discussion, see [rushsinging/aemeath#2211](https://github.com/rushsinging/aemeath/issues/2211).
