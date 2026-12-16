//! L5（PTY + mock LLM）：TUI 链接点击的本地目标解析与状态提示端到端验收。
//!
//! 链路：真实 aemeath 二进制 → mock LLM（SSE 回放含 `file://` 绝对 URI 的
//! markdown 图片标签）→ 真实渲染链（inline markdown → link span → output_area
//! link 元数据）→ PTY 发送 SGR 鼠标序列 → 普通点击 / Ctrl+点击 → 状态栏提示。
//!
//! 覆盖：①普通点击链接文本不触发打开；②Ctrl+点击非链接文本不触发打开；
//! ③Ctrl+点击图片标签、Alt+点击表格标签或裸 URI 时，提示各自解码后的绝对路径。
//! 三个目标均不得回显工作区拼接路径或“已打开”。
//!
//! 安全：目标路径刻意指向不存在的本地文件，因此不会唤起任何外部 GUI；
//! 全程使用隔离 HOME / 隔离 agents 目录与本机 127.0.0.1 mock 服务，不读真实用户数据。
//!
//! 运行方式：`cargo test -p cli --test link_open_uri_pty -- --ignored`
//! Cargo 自动构建当前工作树的二进制，慢测试矩阵会串行执行此用例。

#![cfg(unix)]

#[path = "support/pty.rs"]
mod support;

use std::path::Path;
use std::time::Duration;

use support::{
    launch_terminal, locate_aemeath_binary, locate_text, prepare_isolated_env, press, release,
    screen_text, spawn_mock_llm, submit, text_sse_response, wait_screen_text, write_mouse,
};
use tui_test::Operation;

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn web_targets_reach_terminal_cells_without_changing_markdown_text() {
    let body = "https://example.org/review?q=42#discussion";
    let table = "http://127.0.0.1:9999/source";
    let reply = format!("### 验证结果\n\n完成，**[PR 标题]({body}) 已通过。**\n\n| 类型 | 目标 |\n|---|---|\n| 库 | **[查看`源码`][ref]** |\n\n[ref]: {table}\n\n链接回放结束");
    let mock_port = spawn_mock_llm(move || text_sse_response(&reply));
    let binary = locate_aemeath_binary().expect("当前工作树应有 PTY 二进制");
    let env = prepare_isolated_env(
        &format!("aemeath-web-home-{}", std::process::id()),
        mock_port,
    );
    let terminal = support::launch_terminal_with_env(
        format!("aemeath-web-{}", std::process::id()),
        &env,
        &binary,
        110,
        40,
        &[("TERM_PROGRAM", "ghostty")],
    );
    submit(&terminal, "回放网页链接");
    let screen = wait_screen_text(&terminal, "链接回放结束", Duration::from_secs(40));
    assert!(
        screen.contains("完成，PR 标题 已通过。")
            && screen.contains("查看源码")
            && screen.contains("验证结果")
            && !screen.contains("###")
            && !screen.contains("**"),
        "{screen}"
    );
    for (target, label, cells) in [
        (body, "PR 标题", "PR 标 题 "),
        (table, "查看源码", "查 看 源 码 "),
    ] {
        assert!(!screen.contains(target));
        let link = terminal.get_by_link(target);
        assert_eq!(
            link.count().unwrap(),
            1,
            "{label} 缺少唯一终端链接 {target}"
        );
        // PTY 定位器对每个中文字符返回一个首格和一个空的续格。
        // 逐格核对，不能 trim 掉误挂到链接上的单元格补白。
        let location = link.location().unwrap();
        assert_eq!(location.text, cells, "{label}");
        assert_eq!(
            location.spans,
            terminal.get_by_text(cells).location().unwrap().spans
        );
    }
    let _ = terminal.close();
}

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn native_file_targets_appear_after_resolution_only_for_existing_local_files() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let path = directory.path().join("100% 空格 #1.png");
    std::fs::write(&path, b"fixture").unwrap();
    let uri = url::Url::from_file_path(&path).unwrap().to_string();
    let missing = url::Url::from_file_path(directory.path().join("missing.png")).unwrap();
    let reply = format!("[本机文件]({uri})\n\n[缺失图片]({missing})\n\n文件回放结束");
    let port = spawn_mock_llm(move || text_sse_response(&reply));
    let env = prepare_isolated_env(&format!("file-link-home-{}", std::process::id()), port);
    let terminal = support::launch_terminal_with_env(
        format!("file-link-{}", std::process::id()),
        &env,
        &locate_aemeath_binary().unwrap(),
        110,
        40,
        &[("TERM_PROGRAM", "ghostty")],
    );
    submit(&terminal, "验证本机链接");
    let screen = wait_screen_text(&terminal, "文件回放结束", Duration::from_secs(40));
    assert!(screen.contains("本机文件") && screen.contains("缺失图片"));
    let link = terminal.get_by_link(uri.as_str());
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while link.count().unwrap() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(link.count().unwrap(), 1, "缺少本机文件链接 {uri}");
    assert_eq!(link.location().unwrap().text, "本 机 文 件 ");
    assert_eq!(terminal.get_by_link(missing.as_str()).count().unwrap(), 0);
    let _ = terminal.close();
}

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn disabled_multiplexed_and_remote_terminals_preserve_application_clicks() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let file = dir.path().join("present.png");
    std::fs::write(&file, b"fixture").unwrap();
    let uri = url::Url::from_file_path(&file).unwrap();
    let missing = url::Url::from_file_path(dir.path().join("absent.png")).unwrap();
    let web = "https://example.org/page";
    for (name, extra, flags, web_count) in [
        ("off", None, vec!["--no-osc8"], 0),
        ("tmux", Some(("TMUX", "test")), vec![], 0),
        ("ssh", Some(("SSH_TTY", "/dev/pts/1")), vec![], 1),
        (
            "cmux-ssh",
            Some(("CMUX_SSH_ATTEMPT_ID", "remote")),
            vec![],
            1,
        ),
        (
            "cmux-pty",
            Some(("CMUX_REMOTE_PTY_SESSION_ID", "remote")),
            vec![],
            1,
        ),
    ] {
        let reply = format!("[Web]({web}) [File]({uri}) [Missing]({missing})\n\n回放完毕");
        let port = spawn_mock_llm(move || text_sse_response(&reply));
        let env = prepare_isolated_env(&format!("links-{name}-home-{}", std::process::id()), port);
        let mut vars = vec![("TERM_PROGRAM", "ghostty")];
        vars.extend(extra);
        let terminal = support::launch_terminal_with_options(
            format!("links-{name}-{}", std::process::id()),
            &env,
            &locate_aemeath_binary().unwrap(),
            110,
            40,
            &vars,
            &flags,
        );
        submit(&terminal, "检查降级");
        let screen = wait_screen_text(&terminal, "回放完毕", Duration::from_secs(40));
        let (row, col) = locate_text(&screen, "Missing");
        write_mouse(&terminal, press(col, row, 16));
        write_mouse(&terminal, release(col, row, 16));
        wait_screen_text(&terminal, "absent.png", Duration::from_secs(5));
        assert_eq!(
            terminal.get_by_link(web).count().unwrap(),
            web_count,
            "{name}"
        );
        assert_eq!(
            terminal.get_by_link(uri.as_str()).count().unwrap(),
            0,
            "{name}"
        );
        let _ = terminal.close();
    }
}

/// 状态栏「文件不存在」提示的前缀。
const NOT_FOUND_HINT: &str = "文件不存在: ";

/// 图片标签里的 alt 文本；同时是屏幕上定位链接的锚点。
const IMAGE_ALT: &str = "构建截图";

/// 用于对照的普通段落文字：Ctrl+点击它不应触发打开。
const PLAIN_PARAGRAPH: &str = "这段普通段落文字用来验证点错位置不会打开链接";

/// 三个不同的缺失文件，避免上一次点击的状态提示让下一次断言误通过。
fn image_link_reply(directory: &Path) -> String {
    let base = url::Url::from_directory_path(directory).unwrap();
    format!("下面是构建产物示例：\n\n![{IMAGE_ALT}]({base}image%201.png)\n\n| Type | Target |\n|---|---|\n| PNG | [表格图片]({base}table%202.png) |\n\n{base}bare%203.png\n\n{PLAIN_PARAGRAPH}。")
}

/// 取屏幕上含「文件不存在」的那一行，便于断言路径本身而不受其他行干扰。
fn notice_line(screen: &str) -> Option<&str> {
    screen
        .lines()
        .find(|line| line.contains(NOT_FOUND_HINT.trim_end()))
}

#[test]
#[ignore = "L5 slow test: run via scripts/check-slow-test-matrix.sh"]
fn file_uri_click_reports_decoded_absolute_path() {
    let directory = tempfile::tempdir_in("/tmp").expect("create isolated empty directory");
    let uri_path = directory.path().join("image 1.png").display().to_string();
    let mock_port = spawn_mock_llm({
        let reply = image_link_reply(directory.path());
        move || text_sse_response(&reply)
    });
    let binary = locate_aemeath_binary().expect(
        "PTY test requires a built binary; run `cargo build -p cli --bin aemeath` or set AEMEATH_PTY_BIN",
    );
    let env = prepare_isolated_env(
        &format!("aemeath-l5-link-uri-home-{}", std::process::id()),
        mock_port,
    );
    let terminal = launch_terminal(
        format!("aemeath-link-uri-{}", std::process::id()),
        &env,
        &binary,
        110,
        40,
    );

    submit(&terminal, "给出构建产物截图");
    let screen = wait_screen_text(&terminal, PLAIN_PARAGRAPH, Duration::from_secs(40));
    assert!(
        screen
            .lines()
            .any(|line| line.contains("Type") && line.contains("Target")),
        "链接的隐藏路径不应挤占表头宽度：\n{screen}"
    );

    // ① 普通点击链接文本：不打开，因此不会有「文件不存在 / 已打开」提示。
    let (link_row, link_col) = locate_text(&screen, IMAGE_ALT);
    write_mouse(&terminal, press(link_col, link_row, 0));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(&terminal, release(link_col, link_row, 0));
    std::thread::sleep(Duration::from_millis(800));
    let after_plain_click = screen_text(&terminal);
    assert!(
        notice_line(&after_plain_click).is_none(),
        "普通点击链接不应触发打开或报错；当前屏幕：\n{after_plain_click}"
    );

    // ② Ctrl+点击非链接文本：坐标不落在 link span 内，同样不打开。
    let (plain_row, plain_col) = locate_text(&after_plain_click, PLAIN_PARAGRAPH);
    write_mouse(&terminal, press(plain_col, plain_row, 16));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(&terminal, release(plain_col, plain_row, 16));
    std::thread::sleep(Duration::from_millis(800));
    let after_plain_text_ctrl_click = screen_text(&terminal);
    assert!(
        notice_line(&after_plain_text_ctrl_click).is_none(),
        "Ctrl+点击非链接文本不应触发打开；当前屏幕：\n{after_plain_text_ctrl_click}"
    );

    // ③ Ctrl+点击 file:// 图片链接：提示解码后的绝对路径，而非拼接工作区的错误路径。
    let (link_row, link_col) = locate_text(&after_plain_text_ctrl_click, IMAGE_ALT);
    write_mouse(&terminal, press(link_col, link_row, 16));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(&terminal, release(link_col, link_row, 16));

    let expected = format!("{NOT_FOUND_HINT}{uri_path}");
    let screen = wait_screen_text(&terminal, &expected, Duration::from_secs(20));
    let notice = notice_line(&screen).expect("已出现「文件不存在」提示");
    assert!(
        notice.contains(&uri_path),
        "提示必须回显解码后的绝对路径 {uri_path:?}；实际提示行：{notice:?}"
    );
    assert!(
        !notice.contains("file://") && !notice.contains("file:"),
        "提示不应把原始 file URI 拼进路径；实际提示行：{notice:?}"
    );
    assert!(
        !screen.contains("已打开"),
        "文件不存在时不得提示「已打开」；当前屏幕：\n{screen}"
    );

    // ④ Alt（Option）点击表格标签和裸 URI，检查两个独立的目标。
    for (marker, name) in [("表格图片", "table 2.png"), ("bare%203.png", "bare 3.png")] {
        let (row, col) = locate_text(&screen_text(&terminal), marker);
        write_mouse(&terminal, press(col, row, 8));
        std::thread::sleep(Duration::from_millis(150));
        write_mouse(&terminal, release(col, row, 8));
        let expected = format!("{NOT_FOUND_HINT}{}", directory.path().join(name).display());
        let screen = wait_screen_text(&terminal, &expected, Duration::from_secs(20));
        assert!(!screen.contains("已打开"), "{screen}");
    }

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
