<p align="center">
  <img src="docs/visual/aemeath-icon-circle.png" alt="aemeath" width="160" />
</p>
<h1 align="center">aemeath</h1>
<p align="center">A Rust-native CLI agent for observable, controllable, and extensible coding in your terminal.</p>
<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a></p>

## ✨ Introduction

aemeath is an AI coding assistant built in Rust. It combines an interactive TUI with an agent runtime that reasons, calls tools, observes results, and keeps you in control of the work.

- 🦀 **Rust-native:** delivered as a single `aemeath` CLI binary.
- 🪶 **Lightweight by design:** one local binary with on-demand components; the optional scoring engine runs as a separate daemon, so there is no heavy always-on service stack.
- 🖥️ **Terminal-first TUI:** follow conversations, tool calls, and runtime state in an interactive interface.
- 🌐 **Multiple providers and models:** a unified invocation layer adapts Anthropic, OpenAI-compatible APIs, Ollama, and more.
- 🔌 **Extensible capabilities:** built-in tools, skills, slash commands, and sub-agents.
- 🛡️ **Controlled tool execution:** a shared policy enforces workspace boundaries, read-before-write, and command safety checks.
- 🧠 **Memory and context management:** cross-session memory, reflection, layered context compaction, and token budgets.

## 🧪 Features in testing

The following capabilities are still under testing and polish; their behavior and interfaces may change between versions:

- **Memory and Reflect:** cross-session persistent memory storage and retrieval, plus reflection (automatic triggers and manual `/reflect-now`) to organize, merge, and retire memory entries.
- **Scoring (SystemOne local scoring):** optional separate scoring daemon, disabled by default; requires building with the `composition/systemone-daemon` feature (macOS arm64 only) and starting via `aemeath systemone serve`.
- **RSI (Harness self-improvement):** an independent maintenance daemon that reviews and improves harness components (overlay, guardrails, tool guidance, etc.) on a schedule or on demand, started via `aemeath rsi serve`.

**Planned:**

- **MCP:** planned, not yet available.

## 🚀 Installation & Usage

### Using with magpie

[magpie](https://usemagpie.ai) is a local LLM gateway (default: `http://127.0.0.1:3425/v1`). Install the plugin from this repository, then select aemeath and a model on magpie's Agents page—no manual configuration is needed. The plugin writes `models.default` and `models.providers.Magpie` to `~/.agents/aemeath.json`, allowing aemeath to call the selected model through the magpie gateway. Turning off the switch restores the configuration from before the plugin wrote it. The plugin updates with this repository and has not been published to the community marketplace. If it becomes available there, `@magpie-community/agent-aemeath` may also be used (not yet published).

1. Run `magpie plugin add github:rushsinging/aemeath`.
2. On magpie's Agents page, select aemeath and choose the model you want to use.
3. To roll back, turn off the switch in magpie; the plugin restores your previous configuration.

For field mappings and constraints—including why `models[]` must be explicit, why zero-valued `contextWindow`/`max_tokens` fields are omitted, how unsupported `reasoning_effort` values are filtered, and why UA attribution does not change the global `api.user_agent`—see the [plugin README](https://github.com/magpie-community/plugins/tree/main/packages/aemeath). For background, see [issue #2211](https://github.com/rushsinging/aemeath/issues/2211).

<details>
<summary>Manual configuration without the plugin</summary>

Edit `~/.agents/aemeath.json` (strict JSON: no comments or trailing commas):

```json
{
  "models": {
    "default": "Magpie/<model-name>",
    "providers": {
      "Magpie": {
        "baseUrl": "http://127.0.0.1:3425/v1",
        "apiKey": "<magpie gateway key>",
        "driver": "openai",
        "userAgent": "aemeath",
        "models": [
          { "name": "<model-name>", "contextWindow": 1000000, "max_tokens": 64000 }
        ]
      }
    }
  }
}
```

Note: aemeath does not dynamically discover models through `/v1/models`, so `models[]` must explicitly list every model you intend to use. If `models.default` points to a model that does not exist, the entire configuration fails to load. Omit `contextWindow` / `max_tokens` when their values are unknown; do not set them to 0.

</details>

### Install script

```bash
curl -fsSL https://raw.githubusercontent.com/rushsinging/aemeath/main/install.sh | bash
```

Detects your platform (macOS / Linux, arm64 / x86_64), downloads the matching prebuilt binary from GitHub Releases, verifies its sha256 against `checksums.txt`, and installs it to `~/.local/bin`.

To pin a version or change the install directory, download the script and pass options:

```bash
curl -fsSL https://raw.githubusercontent.com/rushsinging/aemeath/main/install.sh -o install.sh
bash install.sh --version v0.1.1 --to "$HOME/.local/bin"
```

For unsupported platforms, use the source build below.

### Build from source

```bash
./build_cli.sh
```

The script builds the release CLI and installs it as `~/.local/bin/aemeath` (override the directory with `INSTALL_DIR`). Optional native SystemOne scoring is disabled by default. To enable it explicitly:

```bash
AEMEATH_CLI_FEATURES="composition/systemone-daemon" ./build_cli.sh
```

The native engine is supported only on macOS arm64. On macOS, Xcode Command Line Tools provide clang. On Ubuntu/Debian, explicitly enabling this feature also requires clang's C standard headers; for example, on Ubuntu 24.04:

```bash
sudo apt install libclang-common-18-dev
```

For other Ubuntu/Debian releases, select the package matching the system clang version. `AEMEATH_CLI_FEATURES= ./build_cli.sh` explicitly requests a build without optional features.

After installation, run `aemeath` to open the interactive TUI. On builds with the SystemOne daemon feature, `aemeath systemone serve` starts the local scoring service.

## 📚 Design Docs

The current design sources live under [`docs/design/`](docs/design/README.md):

- [Product and domain](docs/design/01-system/01-product-and-domain.md) — product goals, core problems, and bounded contexts.
- [System architecture](docs/design/01-system/04-system-architecture.md) — the capability-first modular architecture and composition root.
- [Harness](docs/design/02-modules/harness/README.md) — component governance, hot reload, and the RSI daemon.
- [Memory](docs/design/02-modules/memory/README.md) — persistent memory, retrieval, and reflection.
- [Context management](docs/design/02-modules/context-management/README.md) — sessions, prompts, token budgets, compaction, and memory injection.
- [Context compaction](docs/design/02-modules/context-management/02-compact.md) — the layered compaction pipeline and its persistence semantics.
- [Agent runtime](docs/design/02-modules/runtime/README.md) — the reasoning/tool/observation loop, Run state machine, and sub-agents.
- [Providers](docs/design/02-modules/provider/README.md) — provider adapters and the unified model invocation boundary.
- [Sessions](docs/design/02-modules/context-management/01-session.md) — conversation history, persistence, and restore semantics.
- [Policy](docs/design/02-modules/policy/README.md) — tool authorization and permission modes.
- [Tools, skills, and commands](docs/design/02-modules/tools/README.md) — tool discovery and execution, skills, slash commands, and MCP boundaries.
- [SystemOne scoring daemon](docs/design/02-modules/systemone/04-scoring-daemon.md) — the optional local scoring service and its lazy lifecycle.
- [TUI](docs/design/02-modules/tui/README.md) — terminal UI architecture, data flow, and testing.
- [Project and workspace](docs/design/02-modules/project/README.md) — working directories, worktrees, and Git context.
- [Repository conventions](AGENTS.md) — repository-level workflow and engineering rules for agents.

Released under the [MIT License](LICENSE).
