//! L5（PTY + mock LLM）：TUI 表格按单元格选中与复制的端到端验收。
//!
//! 链路：真实 aemeath 二进制 → mock LLM（SSE 脚本化 markdown 表格）→ 真实渲染链
//! （document_renderer → apply_gutter）→ PTY 发送 SGR 鼠标序列 → 单元格选区 →
//! 系统剪贴板内容断言。
//!
//! 覆盖：①折行单元格点任一条物理行都取到完整单元格；②矩形跨列复制为 Tab 分隔；
//! ③Cmd/Alt/Ctrl+拖拽绕过吸附走字符级（结果含框线字符）。
//!
//! 运行方式：`cargo test -p cli --test table_cell_selection_pty -- --ignored`
//!（需先 `cargo build -p cli --bin aemeath`；check-slow-test-matrix 已登记）。

#![cfg(unix)]

#[path = "support/pty.rs"]
mod support;

use std::time::Duration;

use support::{
    click, drag, drag_with_modifier, launch_terminal, locate_aemeath_binary, locate_cell,
    prepare_isolated_env, spawn_mock_llm, submit, text_sse_response, wait_clipboard,
    wait_screen_text,
};
use tui_test::Operation;

/// 折行单元格：宽度受限时渲染成多条物理行。
const CELL_LONG: &str =
    "长文本单元格的换行与截断策略模块，处理单个单元格内容显著超过列宽时的降级展示逻辑与省略号提示";
const CELL_SECOND: &str =
    "输入为经过宽度测量后的单元格内容与最终分配的可用列宽数值，不依赖外部存储或网络";

fn table_text() -> String {
    // 同一消息里放第二个表格：两张表的数据行号都从 0 起因，选区分组必须能区分，
    // 否则选中第一张表会把第二张表同序号的行一起复制出去。
    format!(
        "| 模块名称与职责边界 | 主要输入与依赖来源 |\n| --- | --- |\n| TUI 表格渲染组件 | 上游为 runtime 推流 |\n| {CELL_LONG} | {CELL_SECOND} |\n\n| 第二表A | 第二表B |\n| --- | --- |\n| z1 | z2 |"
    )
}

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn table_cell_drag_copies_selection() {
    let mock_port = spawn_mock_llm(|| text_sse_response(&table_text()));
    let binary = locate_aemeath_binary().expect(
        "PTY test requires a built binary; run `cargo build -p cli --bin aemeath` or set AEMEATH_PTY_BIN",
    );
    let env = prepare_isolated_env(
        &format!("aemeath-l5-table-cell-home-{}", std::process::id()),
        mock_port,
    );
    let terminal = launch_terminal(
        format!("aemeath-table-cell-{}", std::process::id()),
        &env,
        &binary,
        110,
        40,
    );

    submit(&terminal, "给我一张表格");
    let screen = wait_screen_text(&terminal, "省略号提示", Duration::from_secs(40));
    assert!(
        screen.contains('│'),
        "表格未渲染为框线形态；当前屏幕：\n{screen}"
    );

    // ① 折行单元格：点最后一条物理行，应取到整格完整内容。
    let (long_row, long_col) = locate_cell(&screen, "省略号提示", 0);
    click(&terminal, long_row, long_col);
    assert_eq!(
        wait_clipboard(CELL_LONG, Duration::from_secs(20)),
        CELL_LONG,
        "折行单元格必须整格复制（含全部物理行），且不含框线/填充"
    );

    // ② 矩形跨列：同一物理行从第一列拖到第二列，Tab 分隔。
    let (_, second_col) = locate_cell(&screen, "列宽数值", 1);
    drag(&terminal, long_row, long_col, long_row, second_col);
    assert_eq!(
        wait_clipboard("长文本单元格", Duration::from_secs(20)),
        format!("{CELL_LONG}\t{CELL_SECOND}"),
        "矩形跨列复制应为 Tab 分隔且两格内容完整"
    );

    // ③ 修饰键拖拽绕过吸附：走字符级，结果含框线字符。
    drag_with_modifier(&terminal, long_row, long_col, long_row, second_col, 8);
    let char_level = wait_clipboard("│", Duration::from_secs(20));
    assert!(
        char_level.contains('│'),
        "Alt+拖拽应走字符级（含框线字符）；实际 {char_level:?}"
    );

    terminal
        .execute(Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send first Ctrl+C");
    std::thread::sleep(Duration::from_millis(300));
    terminal
        .execute(Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send second Ctrl+C");
    let _ = terminal.close();
}
