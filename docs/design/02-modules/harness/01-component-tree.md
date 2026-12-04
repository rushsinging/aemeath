# Harness · 组件树与注册表

> 层级：02-modules / harness｜状态：Target｜Milestone：v0.2.0
> 本文定义 **7 个可编辑组件**的 aemeath 形态与 ComponentRegistry 统一契约。所有组件读写 MUST 经 registry，NEVER 散落直连文件。
>
> 组件表 8→7（2026-10-24 拍板，#2060）：c7 scripts **降级并入 c5 skills**——独立注入通道缺失（可见性寄生在其他组件文本引用，不满足组件自洽单元四要件）。脚本回归 skill 伴随资源形态（`skills/<name>/scripts/`，SKILL.md 正文引用可见）；`~/.agents/scripts/` 独立目录与 ScriptsDirectoryRegistry 退役，存量内容不迁移不删除。

## 1. 组件清单（aemeath 形态）

| # | 组件 | 承载物 | 注入通道 / 成本 | 可编辑面 |
|---|---|---|---|---|
| c1 | systemprompt overlay | 全局 `~/.agents/AGENTS.md` + 项目 AGENTS.md/CLAUDE.md 链（5 级祖先遍历） | 拼到 system prompt 尾部（`user_context` 经 `run_launch` 续接 stable 段），每 turn | 仅 overlay；STATIC_SYSTEM_PROMPT 本体编译期固定，NEVER 开放 |
| c2 | guardrails | 用户级 `~/.aemeath/guardrails.md`（#2208：项目级 `.agents/guardrails.md` 取消） | always-on stable 段（tool guidance 之后、model.guidance 之前，见 `specs/3.7-prompt.md` 3.7.5） | 行为规则 prose；与 policy（能力门控）分层，NEVER 合并 |
| c3 | memory | `~/.agents/memory/` corpus | 注入时 | 由 memory reflect 治理；registry 提供只读视图，RSI NEVER 直接改写 |
| c4 | tool_guidance 覆盖层 | 用户级 `~/.aemeath/tool_guidance.md` | always-on stable 段（内置 system tool guidance 之后、guardrails 之前，见 `specs/3.7-prompt.md` 3.7.5） | 仅使用指南 prose；工具 schema/描述本体编译期固定，NEVER 外置 |
| c5 | skills | 全局 `~/.agents/skills/` + 项目 `.agents/skills/`、`.claude/skills/` | 按需 | 单个 `SKILL.md` 整文件（frontmatter 校验对齐现有加载器） |
| c6 | sub_agents | `aemeath.json` 的 agents 定义（names + role 绑定） | 派发时 | config 热载生效（见 02 分片），RSI 编辑后置 |
> c8 plugin：**RSI 不可见**（2026-10-24 拍板——客户端/UI 相关，暂停 RSI 自动编辑）；seam 执行面（run 边界 reload、tool result 变换）保留。

### 1.1 AlwaysOnProse 组件族：机制一份，语义分槽

c1 overlay、c2 guardrails、c4 tool_guidance 的**机制高度一致**（markdown 文件、frontmatter、symlink 安全写、watch、热载、注入管线），MUST 共享同一个 `AlwaysOnProse` adapter 实现（DRY，对齐 Constitution 4）——三者只是该族的**语义槽**（同 skills/ 下多个 SKILL.md 之于 skill 机制）。语义槽差异（也是不合并成一个文件的理由）：

| 维度 | c1 overlay | c2 guardrails | c4 tool_guidance |
|---|---|---|---|
| 内容性质 | 描述性（项目知识与约定） | 规定性（MUST/NEVER 行为约束） | 操作性（跨工具使用技巧） |
| RSI 改进判断 | 知识完备性 | 行为约束力（有**行为信号**对照：违规/纠错事件） | 工具使用效率（误用/重试信号丰富） |
| 预算记账 | 知识账，随项目自然膨胀 | 规则账，每 run 必付，独立上限与审计 | 技巧账，独立上限 |
| Remind 语义 | 项目知识已更新 | 规则已更新（列出变更路径 + 引导 Read 最新正文） | 工具指南已更新（列出变更路径 + 引导 Read 最新正文） |

## 2. ComponentRegistry 契约

```rust
enum ComponentKind { SystemPromptOverlay, Guardrails, MemoryView, ToolGuidance,
                     Skill, SubAgents, Script, Plugin /* 预留 */ }

struct ComponentId { kind: ComponentKind, name: ComponentName }  // name 用于 skills/plugins 等多实例组件

trait ComponentRegistry {
    fn list(&self) -> Vec<ComponentId>;
    fn read(&self, id: &ComponentId) -> Result<ComponentContent>;
    fn validate(&self, id: &ComponentId, content: &ComponentContent) -> Result<()>;
    fn write(&mut self, id: &ComponentId, content: &ComponentContent) -> Result<()>;  // symlink 安全写
    fn diff(&self, old: &ComponentContent, new: &ComponentContent) -> ComponentDiff;
}
```

- `ComponentContent`：结构化正文（frontmatter 字段 + body），非裸字节。
- 每个组件一个 adapter（对齐 hexagonal：registry 是 application 层端口，文件系统是 adapter）。
- `validate` 规则按组件分注册（如 skill：frontmatter `name` 与目录一致、`description` 非空；script：语法预检）。

## 3. 编辑契约：omitted-is-inherited

```rust
struct ChangeSet { edits: Vec<ComponentEdit> }   // 提案只携带变更项
enum ComponentEdit {
    Upsert { id, content },
    Patch { id, operations },   // ReplaceExact / InsertAfterAnchor / DeleteExact
    Delete { id },
}
```

- **未列出的组件自动继承当前版本**——提案 NEVER 要求携带全量组件树。
- **校验失败整份 ChangeSet 作废**：任一 edit 的 validate 失败，全部 edit 拒绝（对齐 harness2「THREE RULES THAT DISCARD THE WHOLE PROPOSAL」），NEVER 部分采纳。
- 写入顺序：全部 edit 先 validate，再统一 write；写前捕获原始快照，任一条目中
  途失败按逆序恢复，NEVER 部分采纳（见 02 分片热载生效）。
- 大 AGENTS.md/CLAUDE.md 使用 Patch，NEVER 要求模型输出完整 body；host 只校验
  old_string/anchor 唯一性，不解析渐进披露格式。

## 4. symlink 安全写

- `write` 实现：先递归解析 symlink 链，写最终普通文件；`AGENTS.md -> CLAUDE.md` 时 NEVER 替换 `AGENTS.md` 这个 link。
- 写入前 MUST 捕获 component version snapshot；checkpoint 记录已处理 run，不承担组件内容备份职责。
- 相对/绝对 link、多级 link 链均递归解析；循环、dangling、目录目标与逃出允许根的目标 MUST fail-closed。
- 写入完成后即对下一次 run 边界检测可见。
- 项目 overlay 缺失时注册待创建的 `AGENTS.md` 虚拟候选；实际文件只在采纳写入时创建。

## 5. 不变量

1. STATIC_SYSTEM_PROMPT、内置 system tool guidance（#2208）、工具 schema/描述本体 NEVER 出现在 registry 可写面。内置 system tool guidance 无文件承载、无 `ComponentId`，RSI 只能感知不可编辑；RSI 提案 **MUST NOT** 复述其已覆盖的纪律。
2. registry 是组件读写的**唯一**通道；TUI 诊断视图与 RSI daemon 均经此（c3 memory 只读视图除外，其写路径归 memory 模块）。
3. `list()` 结果稳定排序（kind, name 升序），保证 diff 与快照可复现。
