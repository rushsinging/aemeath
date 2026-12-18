# AskUserQuestion 内联问答实施计划

按 superpowers:executing-plans 逐项执行。任务进度以独立工作树的测试和实屏记录为准。

**目标**　题面与普通回复共享 Markdown，勾选结果与回执一致，长问题、长答案和历史可读。

**架构**　Tools 定义问题约束，Runtime 首次和排队派发共享映射，SDK 与 TUI 传递可选字段。对话模型保管每题的选择和文本，输出区基于现有 Markdown、链接、表格、折行与滚动机制排版。沿用原有交互身份、提交、取消及工具回执格式。

**技术栈**　Rust、Ratatui、pulldown-cmark、真实终端 PTY 与 cmux。

## 第一批　问题约束和输入

- [x] 在 `packages/sdk/src/interaction.rs` 对应契约测试和 `agent/features/runtime/src/application/loop_engine/engine_input_tests.rs` 增加首题、排队题和旧格式回归。
- [x] 在 `apps/cli/src/tui/app/scenario_tests/interaction.rs` 和 `render/output/blocks/ask_user_tests.rs` 复现错误勾选、禁用输入仍出现、开放题先按一次 Enter 的问题。
- [x] 执行 `cargo test -p cli --bin aemeath -- ask_user`，核对失败断言。
- [x] 在 `chat/tools.rs`、`engine/contracts.rs`、`engine/interaction_driver.rs` 和 SDK `UserQuestion` 贯通输入限制及默认值，兼容历史缺失字段。
- [x] 在 TUI 的 `adapter` 和 `app/update.rs` 从问题约束建立题目，开放题直接编辑。方向键只改焦点，空格才改显式勾选，回执取实际选择。
- [x] 执行 Runtime、SDK、CLI 定向回归并核实选择与回执。

## 第二批　共用 Markdown 排版

- [x] 在 `render/output/blocks/ask_user_tests.rs` 写题干、说明、标题和链接位置的渲染断言。先复现原文标记、长标题丢字。
- [x] 在 `render/output/blocks/ask_user.rs` 复用 `primitives/fenced.rs` 的文档入口，正文使用普通主题，选项以可见宽度折行，保留链接和表格元数据。
- [x] 验证标题、引用、列表、中文、URL、表格、代码以及空内容的结果。

## 第三批　视口、自由输入和改答

- [x] 在场景测试重现长题 PageUp、焦点离屏、确认页截断与改答内容丢失。
- [x] 在 `app/update/ask_user_key.rs` 和输出区滚动逻辑中区分翻页与选项导航，焦点变化时才恢复可见范围。
- [x] 在 `model/conversation/ask_user.rs` 和会话模型保存每题的选择与草稿，重新编辑使用原状态。确认与输入按可用宽度换行，保留光标。
- [x] 在短视口下复查按键、回退、改答、提交和取消的效果。

## 第四批　历史与验收

- [x] 为 `model/conversation/intent_impls.rs` 增加单题、多题、旧快照和缺失回执的恢复测试。按工具调用标识及题目顺序恢复，不从可见截断行反推答案。
- [x] 维护 `specs/3.3-tui-cli.md` 与 `apps/cli/tests/ask_user_queued_pty.rs` 的行为约定和回归样例。
- [x] 执行格式与差异检查、完整架构守卫、全目标 Clippy、工作区回归与 PTY 测试。
- [x] 在同一 cmux 验收会话用 `./run_debug.sh` 重放三题与 735 字 Markdown，在宽屏及 57×29 下核对真实屏幕和工具回执，退出后关闭临时工作区。
