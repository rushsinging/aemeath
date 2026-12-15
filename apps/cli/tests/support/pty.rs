//! L5（真实 PTY）测试共享助手。
//!
//! 从既有 PTY 用例中提取：隔离 HOME 与配置、脚本化 SSE mock LLM、启动 aemeath、
//! 读屏等待、SGR 鼠标事件、表格选区几何计算与剪贴板轮询。
//!
//! 这是被 `apps/cli/tests/*.rs` 通过 `mod support;` 引入的辅助模块，
//! 自身不是独立测试目标，因此允许部分用例只用到其中一部分助手。

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tui_test::{Operation, OperationResult, RunOptions, Session, Timeouts};

pub const PROCESS_TIMEOUT_MS: u64 = 60_000;

/// 隔离的 HOME 与 agents 目录（配置已写入 mock provider）。
pub struct IsolatedEnv {
    pub home: PathBuf,
    pub agents_dir: PathBuf,
}

impl IsolatedEnv {
    /// 传给 `/usr/bin/env` 的环境变量列表（顺序固定，便于复现）。
    pub fn env_pairs(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
            ("TERM", "xterm-256color".to_string()),
            ("HOME", self.home.to_string_lossy().into_owned()),
            (
                "AEMEATH_AGENTS_DIR",
                self.agents_dir.to_string_lossy().into_owned(),
            ),
            ("LLM_API_KEY", "pty-test-key".to_string()),
            ("AEMEATH_VERSION", "0.0.0-test".to_string()),
            ("AEMEATH_LOG_LEVEL", "debug".to_string()),
        ]
    }
}

/// 准备隔离 HOME：固定目录名、清空重建、写入指向 mock LLM 的 `aemeath.json`。
pub fn prepare_isolated_env(dir_name: &str, mock_port: u16) -> IsolatedEnv {
    let home = std::env::temp_dir().join(dir_name);
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("create fixed home");
    let agents_dir = home.join(".agents");
    std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        format!(
            r#"{{"models":{{"default":"mock/test","providers":{{"mock":{{"driver":"openai","baseUrl":"http://127.0.0.1:{mock_port}/v1","apiKey":"test","models":[{{"id":"test","name":"Mock","contextWindow":8192,"maxTokens":2048}}]}}}}}},"permissions":{{"mode":"allow_all"}}}}"#
        ),
    )
    .expect("write isolated config");
    IsolatedEnv { home, agents_dir }
}

/// 以隔离环境启动交互式 aemeath，返回已就绪的 PTY 会话。
pub fn launch_terminal(
    session_name: String,
    env: &IsolatedEnv,
    binary: &std::path::Path,
    cols: u16,
    rows: u16,
) -> Session {
    launch_terminal_with_env(session_name, env, binary, cols, rows, &[])
}

/// 为单个场景指定终端能力，保留其余用例的隔离环境。
pub fn launch_terminal_with_env(
    session_name: String,
    env: &IsolatedEnv,
    binary: &std::path::Path,
    cols: u16,
    rows: u16,
    extra: &[(&str, &str)],
) -> Session {
    launch_terminal_with_options(session_name, env, binary, cols, rows, extra, &[])
}

pub fn launch_terminal_with_options(
    session_name: String,
    env: &IsolatedEnv,
    binary: &std::path::Path,
    cols: u16,
    rows: u16,
    extra: &[(&str, &str)],
    options: &[&str],
) -> Session {
    let mut args = vec!["-i".to_string()];
    for (name, value) in env.env_pairs() {
        args.push(format!("{name}={value}"));
    }
    args.extend(extra.iter().map(|(name, value)| format!("{name}={value}")));
    args.push(binary.to_string_lossy().into_owned());
    args.extend(options.iter().map(|option| (*option).to_owned()));

    let terminal = Session::new(session_name);
    terminal
        .run(RunOptions {
            backend: tui_test::Backend::default(),
            program: "/usr/bin/env".to_string(),
            args,
            profile: Default::default(),
            cols,
            rows,
            cwd: None,
            env: Vec::new(),
            wait_ready: Some(false),
            restart: true,
            timeouts: Timeouts {
                text: Some(PROCESS_TIMEOUT_MS),
                idle: Some(PROCESS_TIMEOUT_MS),
                command: Some(PROCESS_TIMEOUT_MS),
                exit: Some(PROCESS_TIMEOUT_MS),
                ready: Some(PROCESS_TIMEOUT_MS),
            },
            recording: Default::default(),
        })
        .expect("启动 aemeath");
    terminal
}

/// 屏幕列/行 → SGR 鼠标事件（1-based）。
pub fn press(col: usize, row: usize, modifier: u16) -> String {
    format!("\u{1b}[<{};{};{}M", modifier, col + 1, row + 1)
}

pub fn drag_event(col: usize, row: usize, modifier: u16) -> String {
    format!("\u{1b}[<{};{};{}M", 32 + modifier, col + 1, row + 1)
}

pub fn release(col: usize, row: usize, modifier: u16) -> String {
    format!("\u{1b}[<{};{};{}m", modifier, col + 1, row + 1)
}

pub fn write_mouse(terminal: &Session, data: String) {
    terminal
        .execute(Operation::Write { data })
        .expect("发送鼠标事件");
}

/// 单击某个单元格（按下 + 松开），命中后复制单格。
pub fn click(terminal: &Session, row: usize, col: usize) {
    write_mouse(terminal, press(col, row, 0));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(terminal, release(col, row, 0));
}

pub fn drag(terminal: &Session, row0: usize, col0: usize, row1: usize, col1: usize) {
    drag_with_modifier(terminal, row0, col0, row1, col1, 0);
}

pub fn drag_with_modifier(
    terminal: &Session,
    row0: usize,
    col0: usize,
    row1: usize,
    col1: usize,
    modifier: u16,
) {
    write_mouse(terminal, press(col0, row0, modifier));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(terminal, drag_event(col1, row1, modifier));
    std::thread::sleep(Duration::from_millis(150));
    write_mouse(terminal, release(col1, row1, modifier));
}

/// 在含 `needle` 的表格行中定位第 `cell` 列内容起点：(屏幕行, 显示列)，均为 0-based。
pub fn locate_cell(screen: &str, needle: &str, cell: usize) -> (usize, usize) {
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains('│') && line.contains(needle))
        .unwrap_or_else(|| panic!("屏幕表格行中找不到 {needle:?}；当前屏幕：\n{screen}"));
    let sep_width = '│'.len_utf8();
    let start_byte = if cell == 0 {
        0
    } else {
        nth_separator_byte(line, cell - 1).expect("左侧分隔符缺失") + sep_width
    };
    let end_byte = nth_separator_byte(line, cell).unwrap_or(line.len());
    let segment = &line[start_byte..end_byte];
    let offset = segment
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(offset, _)| offset)
        .unwrap_or_else(|| panic!("第 {cell} 列内容为空：{line:?}"));
    (row, display_col(line, start_byte + offset))
}

/// 第 `n` 个 `│` 的字节偏移。
fn nth_separator_byte(line: &str, n: usize) -> Option<usize> {
    line.match_indices('│').nth(n).map(|(offset, _)| offset)
}

/// 字节偏移 → 终端显示列（ASCII 1 列，CJK/全角 2 列）。
fn display_col(line: &str, byte_offset: usize) -> usize {
    line[..byte_offset]
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum()
}

/// 在屏幕文本中定位 `needle` 首次出现的位置：(屏幕行, 显示列)，均为 0-based。
pub fn locate_text(screen: &str, needle: &str) -> (usize, usize) {
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("屏幕中找不到 {needle:?}；当前屏幕：\n{screen}"));
    let byte_offset = line.find(needle).expect("contains 命中则 find 必然命中");
    (row, display_col(line, byte_offset))
}

/// 键入文本并回车（回车使用 kitty keyboard protocol 的 CSI 13u）。
pub fn submit(terminal: &Session, data: &str) {
    terminal
        .execute(Operation::Write {
            data: format!("{data}\u{1b}[13u"),
        })
        .expect("键入并回车");
}

/// 发送单个按键字节序列（如 Ctrl+O 的 `\u{000f}`）。
pub fn send_key(terminal: &Session, key: &str) {
    terminal
        .execute(Operation::Write {
            data: key.to_string(),
        })
        .expect("发送按键");
}

pub fn screen_text(terminal: &Session) -> String {
    match terminal.execute(Operation::Text { full: true }) {
        Ok(OperationResult::Text(text)) => text,
        _ => panic!("读屏未返回 Text"),
    }
}

pub fn wait_screen_text(terminal: &Session, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        last = screen_text(terminal);
        if last.contains(needle) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    panic!("等待 {needle:?} 超时；当前屏幕：\n{last}");
}

/// 轮询直到屏幕上不再出现 `needle`，返回命中的屏幕内容。
pub fn wait_screen_text_absent(terminal: &Session, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        last = screen_text(terminal);
        if !last.contains(needle) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    panic!("等待 {needle:?} 消失超时；当前屏幕：\n{last}");
}

/// 轮询系统剪贴板直到内容命中 `needle`（或超时返回最后一次内容）。
pub fn wait_clipboard(needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        last = clipboard();
        if last.contains(needle) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    last
}

#[cfg(target_os = "macos")]
pub fn clipboard() -> String {
    std::process::Command::new("pbpaste")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
        .unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
pub fn clipboard() -> String {
    String::new()
}

/// 启动本地 mock LLM：每个请求都回放 `response()` 生成的 SSE 正文。
pub fn spawn_mock_llm<F>(response: F) -> u16
where
    F: Fn() -> String + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    let port = listener.local_addr().expect("local addr").port();
    let response = std::sync::Arc::new(response);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let response = response.clone();
            std::thread::spawn(move || loop {
                match read_http_request(&mut stream) {
                    Some(_body) => {
                        if stream.write_all(response().as_bytes()).is_err() {
                            return;
                        }
                    }
                    None => return,
                }
            });
        }
    });
    port
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut buffer = [0u8; 8192];
    let mut raw = Vec::new();
    let header_end;
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&buffer[..read]);
        if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
            header_end = pos;
            break;
        }
        if raw.len() > 64 * 1024 {
            return None;
        }
    }
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let mut body = raw[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(String::from_utf8_lossy(&body).to_string())
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 纯文本 SSE 响应：把 `text` 作为单个 assistant delta 回放。
pub fn text_sse_response(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('\n', "\\n");
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n\
data: {{\"choices\":[{{\"delta\":{{\"role\":\"assistant\"}}}}]}}\n\n\
data: {{\"choices\":[{{\"delta\":{{\"content\":\"{escaped}\"}}}}]}}\n\n\
data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
data: [DONE]\n\n"
    )
}

/// 定位工作树内构建的 aemeath（`CARGO_BIN_EXE_aemeath` 跟随 target-dir；
/// `AEMEATH_PTY_BIN` 可显式覆盖）。
pub fn locate_aemeath_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AEMEATH_PTY_BIN") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    PathBuf::from(env!("CARGO_BIN_EXE_aemeath"))
        .is_file()
        .then(|| PathBuf::from(env!("CARGO_BIN_EXE_aemeath")))
}
