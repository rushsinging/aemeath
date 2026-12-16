# 会话工作区恢复与本地文档链接

目标是在恢复后的第一帧打开工作树中的文档。目录有效性、仓库身份与降级由 Project 负责，SDK 传递已生效的视图，TUI 只更新本地显示状态。会话存储格式保持不变。

## 第一批 · Project

- 在 `agent/features/project/src/domain/state_tests.rs` 覆盖目录被普通文件替代。
- 运行 `cargo test --locked -p project --lib`，核对初始目录失效、工作树失效、当前目录和栈内目录回退以及身份不匹配。

## 第二批 · Runtime 与 SDK

- 在 `from_args_tests.rs` 使启动目录与当前工作区不同，复现启动时错误的根目录。
- 在 `resume_task_state_tests.rs` 核对切换成功后的事件、会话映射和失败路径。
- 在 `application/client` 用 Project 快照派生启动视图。在 `session_driver/run_launch.rs` 将切换后的工作区与会话一起发布。Run 仅保留本轮冻结值。
- 在 `packages/sdk` 复用 `WorkspaceContextView`。启动、恢复与工具事件在边界从同一份快照提取路径。运行 `cargo test --locked -p runtime -p sdk -p composition --lib`。

## 第三批 · TUI 与链接

- 在 CLI 适配器和场景测试中验证恢复首帧、带栈的工作区、目录变化和过期异步结果。
- 将启动、恢复和目录事件送入 `WorkspaceProvider`，保持状态栏、文件点击和终端链接使用一致的目录。
- 在 `effect/open_target_tests.rs` 复现文档标题片段被当成文件名。保留合法的含井号文件名与文件 URI 解码规则，确保 HTTP 片段原样传递。让系统文件打开器只接收路径。
- 运行 `cargo test --locked -p cli --bin aemeath`。

## 第四批 · 回归与验收

- 运行格式、受影响目标的 Clippy、架构守卫与真实 PTY 链接回归。
- 在隔离目录用会话副本验证冷恢复与会话切换。首帧不发送用户消息，核对工作树目标及三键打开方式，复核原始会话。临时二进制不安装。

## 本地验收记录

- Project、Runtime、SDK、Composition、CLI 单测和选定集成测试共 3,203 项通过，13 项按原标记忽略。已单独执行其中规划的 4 项 PTY 链接场景，均通过。五个组件的全目标 Clippy、格式检查和 81 条架构规则均通过。
- 对同一份 2,139 步的冻结副本分别执行 `--resume` 和 `/resume`。从主仓启动，目标文件只存在于链接工作树中。两次回放的 13 个章节标题均指向该工作树的文件 URI，未向模型发送消息。各副本退出后归档摘要与冻结时一致。
- 在 cmux 点击原表格的「结构化回放」。Option 与 Command 各打开一个目标 Markdown 预览，Control 由系统默认应用打开，已核对完整文件 URL。打开范围为文档，阅读器内的章节跳转不在此次验收范围内。
