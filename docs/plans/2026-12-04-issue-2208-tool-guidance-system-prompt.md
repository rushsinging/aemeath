# #2208 工具使用纪律收敛实施计划

> 对应 Issue: https://github.com/rushsinging/aemeath/issues/2208
> 规格：`specs/3.7-prompt.md` 3.7.4–3.7.7、`specs/3.5-tools.md`「子 agent system prompt」、harness `01-component-tree.md` / `02-hot-reload.md` / `05-component-adoption.md` / `06-prompts.md`

## 决策冻结

1. 内置 system tool guidance 落 `share::i18n::prompt::tool_guidance`：编译期固定、无文件承载、无 `ComponentId`，**NEVER** 进 harness registry；RSI **MUST NOT** 复述其已覆盖纪律（harness 06 §1.1）。
2. 主会话 system prompt 顺序：static（execution discipline 并入前部）→ tool guidance（内置在前、用户可定义在后）→ guardrails → model.guidance → agent 名册 → overlay（`user_context` 拼到尾部）。
3. guardrails 与用户 tool_guidance 由 composition 读取并渲染（`<... source>` 包裹、4000 token 预算、hook `InstructionsLoaded` 通知），经 `SessionPromptInputsData` 新字段传入 context；**context MUST NOT** 直接读组件文件。
4. guardrails 落点为用户级 `~/.aemeath/guardrails.md`；项目级 `.agents/guardrails.md` 取消（不装载、不 watch、不迁移）。
5. 组件正文预算统一 4000 tokens（`RSI_BUILTIN_COMPONENT_BODY_BUDGET_TOKENS` 3800 → 4000，与注入侧 `GUARDRAILS_SECTION_MAX_TOKENS` / `TOOL_GUIDANCE_SECTION_MAX_TOKENS` 同值）；标签包裹开销在预算外。
6. 子 agent prompt 顺序：base（通用化）→ 内置 system tool guidance → role working_style（内置 5 role；config 自定义 role 走通用默认）→ `agents.names.<name>.system_suffix`。**不新增** config prompt 字段；`AgentRunRequest` **不新增** role 字段（role 段由 runtime `derived/setup.rs` 按 `resolved_agent.role_name` 注入）。
7. 用户可定义 tool_guidance **不**注入子 agent。
8. `/clear` 经 `PromptRebuildPort` 重组 system prompt，**MUST** 复用 bootstrap 同一组装函数。
9. 组件变更 LLM reminder 覆盖 `guardrails:` 与 `tool_guidance:` 前缀；内容列出变更路径 + 引导 `Read` 最新正文 + 说明 system prompt 内为会话开始（或最近一次 `/clear`）时的版本。
10. execution discipline 并入 `STATIC_SYSTEM_PROMPT_EN/ZH` 前部，删除 `materialize_session_prompt` 末尾追加；`build_static_prompt_does_not_embed_execution_discipline` 测试随之反转。
11. 删除 runtime `prompt_build.rs` 死代码（`static_part` / `static_system_prompt_for` / `load_guardrails_sections` / `render_guardrails_section`）；`SystemPromptParts` 只留 `initial_git_context` + `claude_md`（仅 overlay）。
12. tool timeout guidance 死路径随 PR1 修复（移入真链路，条件 `tool_background_threshold_secs > 0`）。
13. `scope_dedup` 不改动（本来不含项目级 guardrails；global guardrails/tool_guidance vs project overlay 去重保留）。
14. 数据迁移逐条甄别后执行（见「数据迁移甄别」）。

## TDD 与实施步骤

### Task 1：share 内置 system tool guidance（PR1）

文件：

- `agent/shared/src/i18n/prompt/tool_guidance.rs`（新增）
- `agent/shared/src/i18n/prompt/tool_guidance_tests.rs`（新增）
- `agent/shared/src/i18n/prompt.rs`

步骤：

1. 先写失败测试：`system_tool_guidance("zh")` / `("en")` 均非空且互不相同；均含 `Read` / `Write` / `Edit` / `Grep` / `Glob`；均含禁止 Bash 编辑的关键词（`sed -i`、heredoc、`tee`、重定向）；均含后台进程纪律；未知 lang 回退英文。
2. 实现双语常量 + `system_tool_guidance(lang)`（**NEVER** 在调用点内联 match）。
3. `prompt.rs` 注册 `pub mod tool_guidance;`。
4. 运行 `cargo test -p share i18n::prompt`。

### Task 2：discipline 并入 static prompt（PR1）

文件：

- `agent/shared/src/i18n/prompt/constants.rs`
- `agent/features/context/src/adapters/system_prompt.rs`
- `agent/features/runtime/src/application/prompt/prompt_build_ext_tests.rs`

步骤：

1. 先改测试：`build_static_prompt_does_not_embed_execution_discipline` 反转为「static prompt 含执行纪律且位于前部」；`materialize_session_prompt` 断言不再追加独立 discipline 段。
2. 把 6 条执行纪律并入 `STATIC_SYSTEM_PROMPT_EN/ZH` 的 Core contract 之前。
3. 删除 `materialize_session_prompt` 末尾 `universal_execution_discipline` 追加；`discipline.rs` 按编译结果保留导出或清理。
4. 运行 `cargo test -p share i18n::prompt && cargo test -p context && cargo test -p runtime prompt`。

### Task 3：context 段序与组件段注入（PR1）

文件：

- `agent/features/context/src/adapters/system_prompt.rs`
- `agent/features/context/src/adapters/canonical_session.rs`
- `agent/features/context/src/adapters/prompt_source.rs`
- `agent/features/context/src/adapters/skill_prompt_source.rs`

步骤：

1. 先写失败测试：`materialize_session_prompt` 输出段序为 static → 内置 tool guidance → 用户 tool_guidance → guardrails → model.guidance → agent 名册；两段正文为空时不产生空段。
2. `SystemPromptAssembly` 新增 `with_components(notifier, tool_guidance_body, guardrails_body)`（会话级冻结）；`MainContextFactory` 新增 `with_prompt_components`；`ContextRequestData` / `SessionPromptInputsData` **不新增字段**。
3. `materialize`（per-run）与 `materialize_session_prompt` 同源同序改造；删除 `prompt_source.rs` 的独立 `execution_discipline` block 与 `skill_prompt_source.rs` 的插入定位。
4. 运行 `cargo test -p context`；随后 `cargo run -p xtask -- sdk-wire-schema write <path>`（跨 crate 契约）。

### Task 4：composition 读取组件并传入（PR1）

文件：

- `agent/composition/src/runtime.rs`
- `agent/features/runtime/src/application/prompt/prompt_build_ext.rs`

步骤：

1. 先写失败测试：临时 aemeath home 下的 guardrails / tool_guidance 文件进入组装结果，含 `<guardrails source>` / `<tool_guidance source>` 包裹且正文按 4000 token 截断；文件缺失不产生空段。
2. `build_static_prompt` 接收两段正文；composition 复用现有渲染 + 预算 + hook `InstructionsLoaded` 通知。
3. 运行 `cargo test -p composition`。

### Task 5：删死代码 + tool timeout guidance 修复（PR1）

文件：

- `agent/features/runtime/src/application/prompt/build/prompt_build.rs`
- `agent/features/runtime/src/application/prompt/build/prompt_build_tests.rs`
- `agent/features/runtime/src/application/prompt/prompt_build_ext_tests.rs`

步骤：

1. 删除 `static_part` 字段、`static_system_prompt_for`、`load_guardrails_sections`、`render_guardrails_section`；`claude_md` 去掉 tool_guidance append（只留 overlay）。
2. tool timeout guidance 移入真链路（context 侧 static prompt 追加，条件 `tool_background_threshold_secs > 0`）。
3. 更新引用 `static_part` 的测试。
4. 运行 `cargo test -p runtime prompt`。

### Task 6：guardrails 落点迁移（PR1）

文件：

- `agent/shared/src/config/adapters/paths.rs`
- `agent/composition/src/harness.rs`
- `agent/composition/src/state_layout_migration.rs`
- `agent/features/runtime/src/application/loop_engine/chat/config_reload.rs`

步骤：

1. 先写失败测试：`global_guardrails_path()` 落 aemeath home；registry guardrails 组件落 aemeath home；watch 列表不含项目级 guardrails。
2. 删除 `project_guardrails_path()` 及其装载/watch 调用点；`state_layout_migration` 把 `guardrails.md` 加入 `~/.agents` → `~/.aemeath` 迁移项。
3. 运行 `cargo test -p share paths && cargo test -p composition && cargo test -p runtime config_reload`。

### Task 7：RSI 预算对齐（PR1）

文件：

- `agent/features/harness/src/constants.rs`
- `agent/features/harness/src/domain/improvement.rs`

步骤：

1. 先写失败测试：`component_body_budget_tokens(guardrails/default)` == 4000。
2. `RSI_BUILTIN_COMPONENT_BODY_BUDGET_TOKENS` 3800 → 4000；两处 prompt 文案（执行 prompt 与改进 prompt）同步。
3. 运行 `cargo test -p harness`。

### Task 8：子 agent base 通用化 + role 分化（PR2）

文件：

- `agent/features/tools/src/adapters/agent_tool.rs`
- `agent/shared/src/i18n/prompt/sub_agent_role.rs`（新增）+ 测试
- `agent/features/runtime/src/application/run/derived/setup.rs`

步骤：

1. 先写失败测试：base 不含「3 files」等硬数字；子 agent system 含内置 system tool guidance；内置 5 role 各有 working_style 且互不相同；未知 role 走通用默认；`system_suffix` 位于最末。
2. 实现 base 通用化（保留框架硬约束）+ role 段注入（runtime 侧按 `resolved_agent.role_name`）。
3. 运行 `cargo test -p tools agent_tool && cargo test -p runtime derived && cargo test -p share i18n::prompt`。

### Task 9：RSI 不复述内置（PR2）

文件：

- `agent/features/harness/src/domain/improvement.rs`
- `agent/features/harness/src/domain/maintenance.rs`

步骤：

1. 先写失败测试：改进块与 Compose prompt 文本含「内置 system tool guidance 已覆盖的纪律 NEVER 复述」约束关键句。
2. 在两处 prompt 的契约段加入该约束。
3. 运行 `cargo test -p harness`。

### Task 10：`/clear` 重组 system prompt（PR3）

文件：

- `agent/features/runtime/src/application/client/accessors.rs`
- `agent/features/runtime/src/ports/`（新增 `PromptRebuildPort`）
- `agent/composition/src/runtime.rs`
- `agent/features/runtime/src/application/loop_engine/chat/session_driver/run_launch.rs`

步骤：

1. 先写失败测试：`/clear` 后 `system_prompt_text` 反映组件文件变更；`prompt_model_id` 与当前 model 一致；`initial_git_context` 重新注入。
2. 实现端口 + composition 实现（复用 bootstrap 组装）+ `ResetRequested` 分支调用并更新 `shell` 字段与 run_launch 局部变量。
3. 运行 `cargo test -p runtime session_driver_session_lifecycle`。

### Task 11：LLM reminder 覆盖 guardrails / tool_guidance（PR3）

文件：

- `agent/features/runtime/src/application/loop_engine/chat/loop_phases.rs`
- context 侧 `guidance_sources_changed` 渲染模板

步骤：

1. 先写失败测试：`guardrails:modified:guardrails.md` 与 `tool_guidance:modified:tool_guidance.md` 进入 `guidance_changed_paths`；reminder 正文含变更路径、`Read` 引导与「system prompt 内为会话开始版本」说明。
2. 实现过滤扩展与模板更新。
3. 运行 `cargo test -p runtime config_reload && cargo test -p context reminder`。

## 数据迁移甄别（执行前需确认）

`~/.agents/guardrails.md`（G1/G2）与 `~/.aemeath/tool_guidance.md`（T1/T2/T3）与内置 system tool guidance 的重叠：

| 规则 | 落点建议 | 理由 |
|---|---|---|
| G1 重试纪律（签名定义、记录要求、递增退避与 ≤2 上限、覆盖后台/日志读取） | 迁入 `~/.aemeath/guardrails.md`，原样保留 | 跨工具硬约束；RSI 语义槽独立 |
| G2 大输出控制（估算规模、过滤分页、截断处理、禁止原样重拉） | 迁入 `~/.aemeath/guardrails.md`，原样保留 | 与 tool_guidance 无重叠 |
| T1 参数/用法错误处理（读错误 → 核对 schema/路径类型/命令帮助 → 修正 payload；不枚举 schema 字段） | 保留在 `~/.aemeath/tool_guidance.md` | 独有内容，内置未覆盖 |
| T2 编辑匹配失败先读文件 | 精简保留（并入 T1）或删除 | 核心已被 G1「Edit 须重核目标片段与文件内容」覆盖；仅「改用更安全策略」为增量 |
| T3 同工具同错误连续失败须改参数并说明 | 删除 | 与 G1 高度重叠（G1 更完整：签名、记录、退避、上限） |
| 内置后台进程段 vs G1 后半段 | 内置只保留转后台语义 / 不重复派发 / 不忙等 / `BackgroundProcessLogs` 增量 / 有依赖不并行；「重复读取须改变范围并记录」留给 G1 | 避免内置与用户 guardrails 互相复述 |

## 验收

- **L2 单测**：各 Task 的 `cargo test -p <crate>` 全绿。
- **静态门禁**：
  ```
  cargo run -p xtask -- sdk-wire-schema write <path>
  cargo clippy --all-targets -- -D warnings
  cargo run -p xtask -- guard --fast
  ```
- **L4 真实会话**：核对 `~/.aemeath/logs/agent-provider.log` 的 `llm_request_body`——主 agent 段序为 static → 内置 tool guidance → 用户 tool_guidance → guardrails → model.guidance → agent 名册 → overlay；`coder-ds` 子 agent 含内置 tool guidance 与 role working_style，**不含**用户可定义 tool_guidance。
- **L5 端到端**：worktree 二进制 + 隔离 agents 目录 + 真 provider 配置；改 `~/.aemeath/guardrails.md` 后 `/clear`，断言新 system prompt 含新规则；改组件文件后下一 turn 的 reminder 含变更路径与 `Read` 引导。

## 待决

- 数据迁移甄别结论（尤其删除 T3、精简 T2）确认后执行。
