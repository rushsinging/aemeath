<p align="center">
  <img src="docs/visual/aemeath-icon-circle.png" alt="aemeath" width="160" />
</p>
<h1 align="center">aemeath</h1>
<p align="center">Rust 原生的终端 CLI agent，让自主编程可观察、可控制、可扩展。</p>
<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a></p>

## ✨ 介绍

aemeath 是一个基于 Rust 的 AI 编程助手。它将交互式 TUI 与 agent runtime 结合，通过“推理 → 调用工具 → 观察结果”的循环推进任务，同时让你掌控执行过程。

- 🦀 **Rust 原生**：以单一 `aemeath` CLI 二进制交付。
- 🪶 **轻量低占用**：单一本地二进制、组件按需拉起，评分引擎为可选独立 daemon，无需常驻一整套重型服务。
- 🖥️ **终端优先的 TUI**：在交互界面中查看对话、工具调用与运行状态。
- 🌐 **多 Provider、多模型**：通过统一调用层适配 Anthropic、OpenAI-compatible API、Ollama 等。
- 🔌 **可扩展能力**：支持内置工具、skills、slash commands 与 sub-agents。
- 🛡️ **受控工具执行**：统一权限策略提供工作区边界、写前读取与命令安全检查。
- 🧠 **记忆与上下文管理**：支持跨会话 memory、reflection、分层 context compaction 与 token 预算。

## 🧪 测试中功能

以下能力仍在测试与打磨阶段，行为与接口可能随版本调整：

- **Memory 与 Reflect（记忆与反思）**：跨会话持久记忆的保存与检索，以及用于整理、合并与淘汰记忆条目的反思（支持自动触发与手动 `/reflect-now`）。
- **Scoring（SystemOne 本机评分）**：可选的独立评分 daemon，默认关闭；需以 `composition/systemone-daemon` feature 构建（仅 macOS arm64），并通过 `aemeath systemone serve` 启动。
- **RSI（Harness 自我改进）**：独立的维护 daemon，定时或手动审查并改进 harness 组件（overlay、guardrails、tool guidance 等），通过 `aemeath rsi serve` 启动。

**待做**：

- **MCP**：规划中，尚未开放。

## 🚀 安装与使用

### 配合 magpie 使用

[magpie](https://usemagpie.ai) 是本机 LLM 网关（默认 `http://127.0.0.1:3425/v1`）。从本仓库安装插件后，在 magpie 的 Agents 页选择 aemeath 与模型即可，无需手写配置：插件会把 `models.default` 与 `models.providers.Magpie` 写入 `~/.agents/aemeath.json`，aemeath 随即通过 magpie 网关调用所选模型；关闭开关即恢复写入前的配置。插件随仓库更新，未发布到社区市场；若已从社区市场提供，也可用 `@magpie-community/agent-aemeath`（尚未发布）。

1. 执行 `magpie plugin add github:rushsinging/aemeath`，从本仓库安装。
2. 在 magpie 的 Agents 页选择 aemeath，挑选要用的模型。
3. 需要回退时在 magpie 侧关闭开关，插件恢复原有配置。

字段映射与约束（为什么必须显式写 `models[]`、`contextWindow`/`max_tokens` 为 0 时不写、`reasoning_effort` 过滤 aemeath 不支持的档位、UA 归因为何不改全局 `api.user_agent`）见[插件 README](https://github.com/magpie-community/plugins/tree/main/packages/aemeath)。相关背景见 [issue #2211](https://github.com/rushsinging/aemeath/issues/2211)。

<details>
<summary>不用插件时的手工等价配置</summary>

编辑 `~/.agents/aemeath.json`（严格 JSON，不允许注释或尾逗号）：

```json
{
  "models": {
    "default": "Magpie/<模型名>",
    "providers": {
      "Magpie": {
        "baseUrl": "http://127.0.0.1:3425/v1",
        "apiKey": "<magpie 网关 key>",
        "driver": "openai",
        "userAgent": "aemeath",
        "models": [
          { "name": "<模型名>", "contextWindow": 1000000, "max_tokens": 64000 }
        ]
      }
    }
  }
}
```

注意：aemeath 不做 `/v1/models` 动态发现，`models[]` 必须显式列出要用的模型；`models.default` 指向不存在的模型会让整份配置加载失败。`contextWindow` / `max_tokens` 未知时省略该字段，不要写 0。

</details>

### 安装脚本

```bash
curl -fsSL https://raw.githubusercontent.com/rushsinging/aemeath/main/install.sh | bash
```

自动检测平台（macOS / Linux，arm64 / x86_64），从 GitHub Releases 下载对应预编译二进制，用 `checksums.txt` 做 sha256 校验，并安装到 `~/.local/bin`。

需要指定版本或安装目录时，先下载脚本再传参：

```bash
curl -fsSL https://raw.githubusercontent.com/rushsinging/aemeath/main/install.sh -o install.sh
bash install.sh --version v0.1.1 --to "$HOME/.local/bin"
```

不在支持范围内的平台请使用下方的源码构建。

### 从源码构建

```bash
./build_cli.sh
```

脚本会构建 release CLI，并安装为 `~/.local/bin/aemeath`（可通过 `INSTALL_DIR` 修改目录）。可选的 SystemOne 原生评分功能默认关闭。如需显式启用：

```bash
AEMEATH_CLI_FEATURES="composition/systemone-daemon" ./build_cli.sh
```

原生引擎仅支持 macOS arm64。macOS 的 Xcode Command Line Tools 已提供 clang。在 Ubuntu/Debian 上显式启用该 feature 还需要 clang 内置 C 标准头，例如 Ubuntu 24.04：

```bash
sudo apt install libclang-common-18-dev
```

其他 Ubuntu/Debian 版本请按系统 clang 版本选择对应软件包。执行 `AEMEATH_CLI_FEATURES= ./build_cli.sh` 可显式要求不启用可选 feature 的构建。

安装后运行 `aemeath` 即可打开交互式 TUI。在带 SystemOne daemon feature 的构建中，`aemeath systemone serve` 可启动本机评分服务。

## 📚 设计文档

当前设计真相源位于 [`docs/design/`](docs/design/README.md)：

- [产品与领域](docs/design/01-system/01-product-and-domain.md) — 产品目标、核心问题与限界上下文。
- [系统架构](docs/design/01-system/04-system-architecture.md) — 能力优先的模块化架构与唯一组合根。
- [Harness](docs/design/02-modules/harness/README.md) — 组件治理、热加载与 RSI daemon。
- [Memory](docs/design/02-modules/memory/README.md) — 持久化记忆、检索与反思。
- [上下文管理](docs/design/02-modules/context-management/README.md) — Session、提示组装、token 预算、压缩与记忆注入。
- [上下文压缩](docs/design/02-modules/context-management/02-compact.md) — 分层压缩管线及其持久化语义。
- [Agent Runtime](docs/design/02-modules/runtime/README.md) — 推理/工具/观察循环、Run 状态机与 sub-agents。
- [Provider](docs/design/02-modules/provider/README.md) — provider 适配器与统一模型调用边界。
- [Session](docs/design/02-modules/context-management/01-session.md) — 对话历史、持久化与恢复语义。
- [Policy](docs/design/02-modules/policy/README.md) — 工具授权与权限模式。
- [Tool、Skill 与 Command](docs/design/02-modules/tools/README.md) — 工具发现与执行、技能、slash commands 及 MCP 边界。
- [SystemOne scoring daemon](docs/design/02-modules/systemone/04-scoring-daemon.md) — 可选本机评分服务及其惰性生命周期。
- [TUI](docs/design/02-modules/tui/README.md) — 终端界面架构、数据流与测试。
- [Project 与 Workspace](docs/design/02-modules/project/README.md) — 工作目录、worktree 与 Git 上下文。
- [仓库约定](AGENTS.md) — 面向 agent 的仓库级工作流程与工程规则。

本项目使用 [MIT License](LICENSE) 开源。
