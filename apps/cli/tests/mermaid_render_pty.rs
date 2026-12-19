//! L5（PTY + mock LLM）：助手 Markdown 中 Mermaid 围栏的渲染与 Ctrl+O 源码切换验收。
//!
//! 链路：真实 aemeath 二进制 → mock LLM（SSE 脚本化 markdown，同一条消息含有效图与
//! 无效图）→ 真实渲染链（document_renderer → mermaid 后台布局）→ 屏幕断言 →
//! PTY 发送 Ctrl+O 往返。
//!
//! 覆盖：①有效图渲染为 Unicode 图形（节点名保留、源码隐藏）并带 Ctrl+O 提示；
//! ②无效图解析失败时保留可读源码；③Ctrl+O 切到源码可见 `flowchart LR`，再按恢复图形。
//!
//! 运行方式：`cargo test -p cli --test mermaid_render_pty -- --ignored`
//!（需先 `cargo build -p cli --bin aemeath`；check-slow-test-matrix 已登记）。
//! 本用例只断言屏幕内容，不读写系统剪贴板。

#![cfg(unix)]

#[path = "support/pty.rs"]
mod support;

use std::time::Duration;

use support::{
    launch_terminal, locate_aemeath_binary, prepare_isolated_env, send_key, spawn_mock_llm, submit,
    text_sse_response, wait_screen_text, wait_screen_text_absent,
};

/// Ctrl+O：所有助手消息的 Mermaid 在图形与源码之间切换。
const CTRL_O: &str = "\u{000f}";
/// 有效图源码中的布局指令行：图形模式下必须隐藏。
const DIAGRAM_DIRECTIVE: &str = "flowchart LR";
/// 无效图源码：解析失败时必须以源码形式保留。
const INVALID_SOURCE: &str = "NOT_A_DIAGRAM";
const HINT: &str = "Ctrl+O";
const NODE_START: &str = "Start";
const NODE_DONE: &str = "Done";

/// 同一条助手消息：先给有效流程图，再给无法解析的 Mermaid 围栏。
fn assistant_markdown() -> String {
    format!(
        "```mermaid\n{DIAGRAM_DIRECTIVE}\nA[{NODE_START}] --> B[{NODE_DONE}]\nclassDef existing fill:#116633,color:#ffffff\nclass A existing\nstyle B fill:#2255aa,color:#ffeecc\nlinkStyle 0 stroke:#ff9900\n```\n\n\
         ```mermaid\n{INVALID_SOURCE}\n```\n"
    )
}

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn mermaid_renders_diagram_and_ctrl_o_toggles_source() {
    let mock_port = spawn_mock_llm(|| text_sse_response(&assistant_markdown()));
    let binary = locate_aemeath_binary().expect(
        "PTY test requires a built binary; run `cargo build -p cli --bin aemeath` or set AEMEATH_PTY_BIN",
    );
    let env = prepare_isolated_env(
        &format!("aemeath-l5-mermaid-home-{}", std::process::id()),
        mock_port,
    );
    let terminal = launch_terminal(
        format!("aemeath-mermaid-{}", std::process::id()),
        &env,
        &binary,
        110,
        40,
    );

    submit(&terminal, "画一个流程图");
    // 布局是后台作业：先等按键提示，再等图形节点与无效图源码同时就位。
    wait_screen_text(&terminal, HINT, Duration::from_secs(40));
    wait_screen_text(&terminal, NODE_START, Duration::from_secs(40));
    wait_screen_text(&terminal, NODE_DONE, Duration::from_secs(20));
    let screen = wait_screen_text(&terminal, INVALID_SOURCE, Duration::from_secs(20));
    assert!(
        screen.contains("Mermaid:"),
        "解析失败时必须显示回退原因；当前屏幕：\n{screen}"
    );
    assert!(
        screen.lines().any(|line| line.contains(NODE_START)
            && line.contains(NODE_DONE)
            && line.contains('─')),
        "有效图节点之间应有 Unicode 连线；当前屏幕：\n{screen}"
    );
    assert!(
        !screen.contains(DIAGRAM_DIRECTIVE),
        "图形模式下必须隐藏有效图源码；当前屏幕：\n{screen}"
    );

    let assert_colors = || {
        use tui_test::{CellColor::Rgb, Operation, OperationResult};
        let OperationResult::Cells(cells) = terminal
            .execute(Operation::Cells {
                x: 0,
                y: 0,
                w: 110,
                h: 40,
            })
            .unwrap()
        else {
            panic!("无法读取终端颜色")
        };
        for (label, bg, fg) in [
            ("S", Rgb(17, 102, 51), Rgb(255, 255, 255)),
            ("D", Rgb(34, 85, 170), Rgb(255, 238, 204)),
        ] {
            assert!(
                cells
                    .iter()
                    .any(|c| c.char == label && c.bg == bg && c.fg == fg),
                "节点 {label} 颜色不匹配"
            );
        }
        assert!(cells
            .iter()
            .any(|c| c.char == "─" && c.fg == Rgb(255, 153, 0)));
    };
    assert_colors();
    // Ctrl+O：切到源码视图，有效图源码（含箭头定义）可见。
    send_key(&terminal, CTRL_O);
    let source_screen = wait_screen_text(&terminal, DIAGRAM_DIRECTIVE, Duration::from_secs(20));
    let expected_arrow = format!("A[{NODE_START}] --> B[{NODE_DONE}]");
    assert!(
        source_screen.contains(&expected_arrow),
        "源码视图应保留原始箭头定义；当前屏幕：\n{source_screen}"
    );
    assert!(
        source_screen.contains(INVALID_SOURCE),
        "源码视图下无效图源码仍应可见；当前屏幕：\n{source_screen}"
    );

    // 再按一次 Ctrl+O：恢复图形模式，源码重新隐藏。
    send_key(&terminal, CTRL_O);
    wait_screen_text_absent(&terminal, DIAGRAM_DIRECTIVE, Duration::from_secs(20));
    let restored = wait_screen_text(&terminal, NODE_START, Duration::from_secs(20));
    assert_colors();
    assert!(
        restored.contains(NODE_DONE),
        "恢复图形模式后应重新显示有效图节点；当前屏幕：\n{restored}"
    );
    assert!(
        restored.contains(INVALID_SOURCE),
        "恢复图形模式不影响无效图源码；当前屏幕：\n{restored}"
    );

    terminal
        .execute(tui_test::Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send first Ctrl+C");
    std::thread::sleep(Duration::from_millis(300));
    terminal
        .execute(tui_test::Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send second Ctrl+C");
    let _ = terminal.close();
}

const SHIFT_RIGHT: &str = "\u{1b}[1;2C";
const SHIFT_LEFT: &str = "\u{1b}[1;2D";

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn mermaid_wide_diagram_scrolls_with_shift_arrows_in_pty() {
    let markdown = "```mermaid\nflowchart TB\n  subgraph Left[左侧子系统较长的分区标题]\n    A[Alpha 输入服务端点] --> C[共享处理公共层]\n    B[Beta 输入服务端点] --> C\n  end\n  subgraph Right[右侧子系统较长的分区标题]\n    D[Gamma 输出服务端点] --> E[Delta 输出服务端点]\n  end\n  C --> D\n```\n";
    let mock_port = spawn_mock_llm(move || text_sse_response(markdown));
    let binary = locate_aemeath_binary().expect("PTY test requires a built binary");
    let env = prepare_isolated_env(
        &format!("aemeath-l5-mermaid-wide-{}", std::process::id()),
        mock_port,
    );
    let terminal = launch_terminal(
        format!("aemeath-mermaid-wide-{}", std::process::id()),
        &env,
        &binary,
        55,
        60,
    );
    submit(&terminal, "draw wide diagram");
    wait_screen_text(&terminal, "1-51/67", Duration::from_secs(40));
    send_key(&terminal, SHIFT_RIGHT);
    wait_screen_text(&terminal, "5-55/67", Duration::from_secs(20));
    send_key(&terminal, SHIFT_LEFT);
    wait_screen_text(&terminal, "1-51/67", Duration::from_secs(20));
    send_key(&terminal, CTRL_O);
    wait_screen_text(&terminal, "flowchart TB", Duration::from_secs(20));
    send_key(&terminal, CTRL_O);
    wait_screen_text(&terminal, "1-51/67", Duration::from_secs(20));
    terminal
        .execute(tui_test::Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send first Ctrl+C");
    std::thread::sleep(Duration::from_millis(300));
    terminal
        .execute(tui_test::Operation::Signal {
            name: "SIGINT".into(),
        })
        .expect("send second Ctrl+C");
    let _ = terminal.close();
}
