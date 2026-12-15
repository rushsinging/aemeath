# TUI Markdown 解析层迁移实施计划

目标是让每条助手消息用同一套语法解析正文、标题、列表、引用和表格。用 pulldown-cmark 生成带原文范围的事件。Ratatui 排版、可见字符位置和终端链接路由仍由 CLI 管理。只在原文中定位块间空白和显式围栏，不用源码字节数计算链接位置。

## 1. 行内样式与目标

- [x] 在 `apps/cli/src/tui/render/output/markdown/tests.rs` 写入加粗包链接、带代码的标签、转义和不支持协议的反例。用 `cargo test --locked -p cli --bin aemeath -- render::output::markdown::` 验证旧实现暴露链接源码。
- [x] 在 `apps/cli/Cargo.toml` 声明 pulldown-cmark 并刷新锁文件。`output/markdown.rs` 消费嵌套事件，按可见字符产生 LinkSpan。保留裸网址和行内路径的校验。复跑上述测试。

## 2. 文档结构

- [x] 在 `output/primitives/fenced_tests.rs` 验证标题、跨段引用链接、容器与严格闭合围栏。用 `cargo test --locked -p cli --bin aemeath -- render::output::primitives::` 观察差异。
- [x] 在 `output/primitives/{blocks,markdown,fenced}.rs` 用文档事件统一分块，传递样式和目标。复用现有间距、宽字符换行、Diff、语法高亮及 Mermaid 异步布局。复跑块级测试。

## 3. 表格与流式

- [x] 在 `output/primitives/table_tests.rs` 验证带转义分隔符和嵌套链接的行。接入 `output/markdown/table.rs`，列宽、选区及链接共用解析后的单元格。验证窄屏回退保留内容。
- [x] 在 `apps/cli/src/tui/app/scenario_tests/links.rs` 比较多次追加与完整回放，确认未闭合内容不提前启用链接。用 `cargo test --locked -p cli --bin aemeath -- scenario_tests::links::` 核验。

## 4. 清理与验证

- [x] 删除旧扫描器、无用依赖，更新 `specs/3.3-tui-cli.md`。用 `cargo fmt --all -- --check`、架构守卫、`cargo clippy --locked -p cli --all-targets -- -D warnings` 和 `cargo test --locked -p cli` 校验。
- [x] 用 `cargo test --locked -p cli --test link_open_uri_pty --test table_cell_selection_pty --test mermaid_render_pty -- --ignored --test-threads=1` 验证终端元数据、选区和图表。cmux 回环实测嵌套链接、普通链接和表格的三键目标与次数。
- [x] 在同一 release 档位、同一宽度测量固定长回复、连续增长的回复和大表格。对比两版耗时与输出，记录差异。存储与协议保持不变，必要时可整体回退渲染改动。

## 验收记录

基线为 `4f81053ae`。原版在加粗包链接、链接内嵌样式、标题与容器、表格引用定义四个用例上均失败。迁移后，流式分片与 `SessionResumed` 回放得到相同的链接行、样式与可见列宽。测试另覆盖表格转义、列表跳号、带链接图片、制表符、代码围栏和 HTML 原文。

CLI 默认测试通过 1,658 项单测和 2 项集成测试。单独运行真实 PTY 的 4 项链接、2 项 Mermaid 和 1 项表格选区测试，全部通过。全量格式检查、CLI 所有目标 Clippy、81 条架构规则和 28 项守卫自测通过。

### cmux 与 Ghostty 真机验收

在隔离工作区运行本次工作树的 debug 二进制，启动与收尾时 SHA-256 均为 `3aa8bf1aa0ac2b19ea03427126cae43e3b9d02f69cb5289766741e01a78e4a42`。本机回环服务按固定 Markdown 样本返回流式响应，并记录每次打开产生的 HTTP 请求。按实际截屏校准网格，在 `MD-BEGIN` 到 `MD-END` 的正文范围内核对标题、标签和隐藏标记。点击后的状态栏允许显示已打开的地址。

| 检查 | 组合数 | 实测结果 |
|---|---:|---|
| 校准链接 × 三键 | 3 | 各打开指定地址一次 |
| 加粗内的 `PR #15250`、普通正文、表格粗体、表格带行内代码的引用式链接、表格首列、裸网址 × 三键 | 18 | 各打开指定地址一次，正文与表格的同名标签分别保留各自的查询参数和锚点 |
| 正文加粗链接和表格引用式链接左右各一格、同名无链接文字 × 三键 | 15 | 没有打开页面或发出请求 |
| 正文和表格各一次普通点击 | 2 | 没有打开页面或发出请求 |

共 38 项通过，服务端合计收到 21 次 GET。Command 由终端原生打开，未向 CLI 上报按键点击。Option 与 Ctrl 分别收到对应的鼠标按下与松开事件。Command 和 Option 各在 cmux 打开一个目标页面，Ctrl 由系统默认浏览器 Chrome 打开，cmux 未新增页面。完整地址通过目标页面核对，HTTP 请求只核对路径和查询参数。

### 渲染开销

在同一台机器、同一 release 配置、80 列与默认间距下直接测量 `render_fenced_markdown`。每组按旧、新、新、旧顺序执行四轮，每版独立运行 8 次。每次预热 3 次，再测 21 次。表内是 8 次中位数的中位数，单位为微秒。64 帧按每帧增加一段并重绘全部原文计时，报告整组累计值。该测量不含终端绘制、网络或模型延迟。

| 负载 | 旧版 | 新版 | 变化 | 两版行数 / 链接数 |
|---|---:|---:|---:|---:|
| 400 段长回复 | 1150 | 1214 | +5.6% | 799 / 800 |
| 连续追加 64 帧 | 5814 | 6229 | +7.1% | 4096 / 4160 |
| 200 行三列表格 | 331.5 | 344.5 | +3.9% | 202 / 200 |

固定样本每段包含中文、粗体、网页链接和行内文件路径，表格含中文、网页链接和粗体。新旧版每组的行数和链接数均相同。三组中位耗时均有增加，64 帧累计增加 415 微秒。该结论只适用于上述样本。
