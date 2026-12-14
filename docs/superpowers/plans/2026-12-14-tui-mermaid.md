# TUI Mermaid 实施计划

> 对应 Issue [#2229](https://github.com/rushsinging/aemeath/issues/2229)。按 `superpowers:executing-plans` 逐项完成，验收证据随 PR 记录。

**目标**　助手 Markdown 的闭合 Mermaid 围栏显示为可切换源码的 Unicode 图。

**架构**　[展示设计](../../design/02-modules/tui/07-mermaid.md) 定义代码块、后台作业和文档缓存的边界。布局与消息数据分离，文档上下文借用按源码和列宽分组的缓存。事件循环串行调度有界作业并回传结果。

**技术栈**　Rust、Merman 终端后端、Ratatui、Tokio、TUI 场景驱动器与 PTY。

以下代码路径相对于 `apps/cli/src/tui/`，命令均在仓库根执行。

## 1. 固定用户可见的回归样例

- [x] 在 `app/scenario_tests.rs` 注册 `app/scenario_tests/mermaid.rs`，以 SDK Token 输入未闭合的 `flowchart LR`，断言源码可见。
- [x] 在同一场景补齐围栏，断言屏幕保留中文节点、出现图形且隐藏箭头源码。
- [x] 运行 `cargo test -p cli --bin aemeath mermaid`，确认旧路径仍显示源码导致失败。
- [x] 在 `apps/cli/tests/` 复用脚本化 SSE 与真实 PTY 输入，检查有效图、无效围栏和 Ctrl+O 往返。

## 2. 实现独立布局适配器

- [x] 在 `apps/cli/Cargo.toml` 开启 `merman` 终端与图种功能，禁用默认依赖，核对 `Cargo.lock`。
- [x] 在 `render/output/mermaid` 的测试中加入五种图、空图、非法输入、CJK、极窄列宽、资源上限和重复键。
- [x] 在 `render/output/mermaid.rs` 及子模块实现严格解析、Unicode 输出、布局上限和失败回退；常量放 `render/output/constants.rs`。
- [x] 运行 `cargo test -p cli --bin aemeath render::output::mermaid`，核对真实引擎的输出与列宽。

## 3. 接入后台布局与文档

- [x] 在 `render/output/primitives/fenced.rs` 仅为完整 Mermaid 块申请布局。保留 `blocks/assistant_message.rs` 的样式与间距策略。
- [x] 在 `render/output/{rendered,block_cache,document_renderer}.rs` 传递缓存，并使已完成作业的等待块失效。缓存图形与失败，验证重复流式后缀不产生重复作业。
- [x] 在 `app/run_loop.rs` 调度单个后台作业，回传后更新输出。验证过时尺寸的结果不可覆盖新宽度。
- [x] 在场景驱动器中确定性地完成同一布局作业，运行 `cargo test -p cli --bin aemeath mermaid`。

## 4. 查看源码

- [x] 给场景增加切换、选区取文和尺寸变化断言，运行场景确认红灯。
- [x] 在 `app/update/key.rs` 接入 Ctrl+O，清理旧选区，刷新两级输出缓存，复用源码路径。
- [x] 运行 `cargo test -p cli --bin aemeath tui::`，确认普通代码、diff、表格及渲染缓存不退化。

## 5. 验收与交付

- [x] 运行 `cargo fmt --all -- --check`。
- [x] 运行 `AEMEATH_PROJECT_DIR="$PWD" .agents/hooks/run-xtask.sh guard --fast` 并核对依赖约束。
- [x] 运行 `cargo clippy --workspace --all-targets -- -D warnings`。
- [x] 构建 `cargo build -p cli --bin aemeath`，运行新增的 L5 PTY 场景，核对真实屏幕。
- [x] 在分支同步最新 main，确认提交只含相关改动。

## 6. 提交后核验

推送分支时由 pre-push 执行完整架构守卫及工作区单测。在 PR 的 Test plan 中记录实际结果、功能单勾选情况和远端检查入口。

## 本地验证记录

- 先复现闭合后仍显示源码、Ctrl+O 无效和窄屏复制插入换行，再验证修复。补充测试覆盖不匹配的结束标记、图后的流式追加、历史回放、迟到的尺寸结果和单消息 65 图时的重复排队。
- `cargo test --locked -p cli --bin aemeath tui::` 通过 1,474 项，忽略 9 项。测试驱动同步调整终端与 TestBackend 尺寸，核对 40 列复制和 8×4 恢复到 80×32 的首帧图表。
- 工作树构建后，`cargo test --locked -p cli --test mermaid_render_pty -- --ignored --test-threads=1` 通过 1 项。真实 PTY 与脚本化 SSE 验证节点间连线、非法输入回退和 Ctrl+O 往返。选区读取在场景层验证，PTY 不改系统剪贴板。
- `cargo fmt --all -- --check`、工作区全目标 Clippy 与快速守卫通过，快速守卫共检查 49 条规则。
