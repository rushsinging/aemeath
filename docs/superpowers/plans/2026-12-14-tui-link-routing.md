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

## [#2249](https://github.com/rushsinging/aemeath/issues/2249) 终端原生链接验收 · 2026-12-15

在 macOS 27.0.1 arm64、cmux 0.65.2 (113) `12023d89f` 的直连 Ghostty 中运行 `feat/2249-tui-osc8` 工作树的 debug 构建。基线为 `590d53e3c`，包含未提交的 CLI 修改。真机启动时 SHA-256 为 `671c107f8f6bfd156ca4c77c023882b99c4d83eb5199991cad8547d807b372a2`。在独立 HOME 和工作区用回环服务回放 Markdown，用 macOS 原生鼠标点击。点位按 231 列 × 61 行窗口记录，从 1 开始计数。

| 测试文本 | 列、行 | 期望目标 | ⌘ Command | ⌥ Option | ⌃ Control |
|---|---|---|---|---|---|
| 正文 PR | 9, 21 | `/pull/2236` | 通过 | 通过 | 通过 |
| 正文查看源码 | 11, 23 | `/source?from=body&v=1#intro` | 通过 | 通过 | 通过 |
| 表格 PR | 24, 27 | `/table/2236` | 通过 | 通过 | 通过 |
| 表格查看源码 | 24, 28 | `/source?from=table&v=2#intro` | 通过 | 通过 | 通过 |
| 折行首段和末段 | 9, 37 和 86, 38 | `/wrapped?row=2#label` | 两处通过 | 两处通过 | 两处通过 |
| 裸网址 | 9, 31 | `/raw` | 通过 | 通过 | 通过 |
| 本机绝对文件 URI | 9, 33 | `本地验证 100% 2249.png` | 通过 | 通过 | 通过 |
| 相对文件 | 9, 42 | 根目录的 `relative.png`，同名子目录文件颜色不同 | 通过 | 通过 | 通过 |

24 格对应 27 次打开，每次只命中一个目标。21 次网页点击分别核对完整 URL 和单次 HTTP 请求，片段只在浏览器地址检查。6 次文件点击核对预览名称和图像颜色或系统应用的文件 URI。三种修饰键的实际去向如下。

- Command 由终端接管，TUI 没有收到左键按下或松开。网页和图片在 cmux 新分屏打开并获得焦点。
- Option 由 TUI 收到 SGR 8。网页在新分屏打开，终端保留焦点。图片在原面板的后台标签打开。
- Control 由 TUI 收到 SGR 16。Chrome 和系统“预览”分别打开网页和图片，cmux 未新增页面，未触发菜单。

### 分层测试登记

- L1–L3 的 `view_model/link.rs`、`render/output/selection_tests.rs`、`effect/session/{file_links,link_backend}_tests.rs` 覆盖目标合法性、宽字和表格范围、过期结果、同文换址与撤销。128 帧稳定画面开启 OSC 8 时输出 0 字节。128 帧仅变动非链接文字时，开关两组各输出 3,456 字节。
- L4 的 `app/scenario_tests/links.rs` 覆盖流式追加、滚动、缩放、弹窗和修饰键点击。场景登记见 [TUI 测试矩阵](../../design/02-modules/tui/05-e2e-scenario-testing.md#82-p1-布局与交互)。
- L5 沿用 `scripts/check-slow-test-matrix.sh` 的 `link_open_uri_pty` 入口。`cargo test --locked -p cli --test link_open_uri_pty -- --ignored --test-threads=1` 共 4 项通过，涵盖网页单元格、本机文件、缺失文件点击及禁用、复用器、远程终端的降级行为。

### 交互和增量刷新

第四批共 111 个受控动作，包含 3 次校准、27 次矩阵点击和 81 次回归。44 次网页打开对应 44 个回环请求，9 次文件打开命中正确图片，58 次预期不打开均无误触。

- 列表、引用、行内代码、表格首列和长标题共 15 次命中。普通点击 9 次，拖选 6 次。剪贴板只含选中文字，每次均恢复原内容。链接两侧、分隔线、补白、边栏、同名普通文本、缺失文件和非法目标标题在三键下共 36 次无误开。
- 依次移走根目录和子目录的同名临时图片，再按相反顺序恢复。4 次更新只重画“相对文件”四字。Command 分别打开子目录绿图、无打开、子目录绿图、根目录橙图。
- 模型选择弹窗打开时，表格新旧坐标和弹窗内部共 3 次均无打开。关闭后 Command 和 Option 各打开正确目标一次。翻页和宽度在 231 与 115 列间切换时，3 次旧坐标均无效，3 次可见坐标均命中。
- 原始 PTY 记录有 1,305 个 OSC 8 起始、1,305 次配对关闭和 1 次退出复位。隔离会话保留 Markdown 源文，未发现 OSC 8。焦点等待和指针移动各中断一次自动化，均在助手按下左键前停止。日志中另有一次未归入受控动作的普通点击，未产生请求，不计入上述结果。

### 门禁和已知差异

CLI 单测 1,624 项通过，9 项默认忽略。格式、工作区全目标 Clippy 与架构守卫通过，81 条规则无违规。守卫的隔离钩子测试中，模拟 Cargo 没有返回 metadata，解析时有告警，分层回归最终通过。

额外检查 `bash scripts/tests/check-slow-test-matrix.sh` 失败。该自测沿用独立构建并传递 `AEMEATH_PTY_BIN` 的旧断言，主线自 `78a85fc26` 起改由 Cargo 注入 `CARGO_BIN_EXE_aemeath`。本次未改两个脚本。上述 L5 结果来自直接运行链接套件，未执行整套跨平台慢测。

## 跨平台验证范围

Windows MSVC 和 Linux GNU 的 x86_64 目标使用临时 Cargo 包直接引用工作树的链接解析、文件校验、派发、非交互进程隔离和相关测试源码，`cargo check --tests` 通过。两个平台的完整 CLI 构建和图形桌面打开行为仍需原生环境验证。
