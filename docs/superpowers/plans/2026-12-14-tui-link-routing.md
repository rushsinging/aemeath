# TUI 链接打开实施计划

**目标**　让渲染可点击范围与最终打开目标一致，单次点击只触发一次打开，并尊重终端偏好。

**模块**　`view_model/link.rs` 共享纯解析。`render/output` 维护可见字符区间，`output_area` 判断鼠标命中。`effect` 校验文件、选择终端和平台、派发与回显。行为契约见 [TUI 规范 3.3.8.1](../../../specs/3.3-tui-cli.md#3381-markdown-链接与打开行为)。

## [#2231](https://github.com/rushsinging/aemeath/issues/2231) 验收记录

- [x] `cargo build --locked -p cli --bin aemeath` 通过，旧 Markdown 包装函数只供测试调用。
- [x] 在 `render/output/selection_tests.rs` 经真实 gutter 层构造可点击行，验证首列和边栏。
- [x] 在 `render/output/primitives` 验证折行空格、表格和宽字符。长 URI 曾把相邻的 `Type` 表头挤成两行，回归用例确认修复后表格从四行恢复为三行。
- [x] 按 `cmux identify`、`file.open` 和 `browser.open_split` 的契约核对来源、平台、偏好与回执。
- [x] `cargo test --locked -p cli --bin aemeath -- tui::effect::` 覆盖了未启动、真实子进程超时、非零退出和异常回执。单次点击最多调用一个打开器。
- [x] 在 `app/scenario_tests/links.rs` 核对可见屏幕坐标与普通选择行为。
- [x] `cargo test --locked -p cli --test link_open_uri_pty -- --ignored --test-threads=1` 通过，已登记到 `scripts/check-slow-test-matrix.sh`。隔离 PTY 向当前工作树二进制发送 SGR 鼠标输入，分别命中 Markdown 图片、表格标签、裸文件 URI，三次状态提示均对应各自解码后的缺失路径。
- [x] 在 macOS、cmux 0.65.2 独立工作区，用本地回放消息和 Option 鼠标上报验证。将 PATH 设为 `/usr/bin:/bin`，表格标签打开一个名为 `route 2231.png` 的文件预览，网页标签打开一个浏览器。浏览器 URL 含原查询参数，回环 HTTP 服务收到请求，TUI 回显“已打开”。已清理工作区和临时文件。之后调整了列宽，使用上述 PTY 测试复验。
- [x] `cargo fmt --all -- --check`、`.agents/hooks/check-architecture-guards.sh --full`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 均通过。`cargo test --locked --workspace` 共 114 个套件，6,704 项通过、0 项失败、43 项默认忽略。链接 PTY 用例另行运行。
- [x] `.agents/hooks/run-xtask.sh test-runner` 的 12 个分包门禁全部通过，其中 CLI 二进制测试 1,608 项通过、0 项失败、9 项默认忽略。此门禁与全仓测试有重叠，数量不累加。

## 跨平台验证范围

Windows MSVC 和 Linux GNU 的 x86_64 目标使用临时 Cargo 包直接引用工作树的链接解析、文件校验、派发、非交互进程隔离和相关测试源码，`cargo check --tests` 通过。两个平台的完整 CLI 构建和图形桌面打开行为仍需原生环境验证。
