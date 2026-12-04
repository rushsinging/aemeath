# Harness · 热加载契约

> 层级：02-modules / harness｜状态：Target｜Milestone：v0.2.0
> 本文定义组件修改如何在不重启会话的情况下生效，以及失败时的回退语义。

## 1. 机制选型

**复用 turn 边界轮询骨架**（`config_reload` + `SourceSnapshotRegistry`：每 run 开始时对监控文件做快照对比，产出 `ConfigDiff`）。**NEVER 引入文件系统事件监听**（notify 类 crate 跨平台行为差异大，且与既有骨架重复）。

watch 面在现有指令/guidance 文件基础上扩展：

| 新增监控 | 说明 |
|---|---|
| `~/.aemeath/guardrails.md`（#2208：项目级 `.agents/guardrails.md` 取消） | c2 |
| `~/.aemeath/tool_guidance.md` | c4 覆盖层 |
| `~/.agents/skills/`、项目 skills 目录（目录级指纹） | c5 目录增删 |
| `~/.agents/scripts/`、项目 scripts 目录 | c7（已退役，#2060） |
| `~/.agents/aemeath.json` | c6 config 热载 |

guidance 目录从静态两文件改为动态发现。

## 2. 一致性模型（核心契约）

1. **run 开始时快照组件树**：记 `ComponentTreeVersion`（内容指纹集合）。run 执行期间组件版本**固定不变**——包括 tool loop 内行为（c8 plugin 里程碑也不中途换版本）。
2. **下一 run 边界三段式**：`detect`（指纹对比）→ `validate`（registry 防御性复检，无论写入方是 daemon 还是外部编辑器）→ `生效 | 回退`。
3. **stable 段组件的生效边界**（#2208）：c2 guardrails 与 c4 tool_guidance 进 system prompt stable 段并随会话冻结，变更 **不** 在下一 run 生效，而在**下一会话启动或 `/clear` 重组**时生效；run 边界仍执行 detect + validate，被拒条目保留旧版（NEVER 带病生效），并向 LLM 发 reminder 列出变更路径、引导 `Read` 最新正文（见 `specs/3.7-prompt.md` 3.7.6 / 3.7.7）。按需组件（c5 skills）仍按下一 run 边界生效。
4. **校验失败回退**：保留旧版本继续运行 + TUI 用户可见通知（复用 ConfigDiff 通知通道，新增 `ComponentReloadFailed` 事件，含组件 id 与校验错误）。**NEVER 带病热载**。
5. **symlink 安全写约定**：所有组件文件变更经 registry `write`——先递归解析 symlink 链，再写最终普通文件，NEVER 替换 link；写入前捕获 component version snapshot。

## 3. 与 RSI 变更的衔接

RSI daemon 定时周期内**自行完成** validate → symlink 安全写盘（daemon 负责落盘，见 03 分片）；主进程无需接收或执行 ChangeSet。落盘后的生效路径与任何外部编辑一致：下一 run 边界三段式检测。

**Remind 通知 LLM**：变更（含 RSI 产生）时，复用 GuidanceReloadPolicy 通道向 LLM 发送 system reminder，**MUST** 覆盖 c2 guardrails 与 c4 tool_guidance（#2208 前只覆盖 `guidance:` 与 `instruction:` 前缀，两者缺 LLM reminder）。reminder 内容 **MUST** 列出变更文件路径并引导 `Read` 最新纪律，同时说明 system prompt 内为会话开始（或最近一次 `/clear`）时的版本、以文件为准；失败回退发 `ComponentReloadFailed` 通知——成功与失败都让模型侧可感知，NEVER 静默换脑。

## 4. 验收

- **L2 单测**（每组件）：文件变更 → run 边界 diff 产出 → 新内容进入下一 run prompt/registry；校验失败 → 旧版保留 + 事件携带错误。
- **L4 TUI 场景**：会话内修改 guardrails/skill → 下一轮生效；校验失败提示可见。
- **L5 PTY**：复用既有 PTY 范式（含斜杠补全两次回车）——会话中修改 AGENTS.md/guardrails，下一条消息行为变化断言。
- 竞态：写入方先捕获 version snapshot 再直接写最终普通文件；读取方在 run 边界一次性快照，NEVER run 中途重读。写入中断留下的半写内容 MUST 用 version snapshot 回滚。

## 5. 开放决策

- run 内长任务（background process）跨多个 run 边界时组件版本归属：按发起 run 的快照执行（倾向，实施时确认）。
