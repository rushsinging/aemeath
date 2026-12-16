//! 终端 RAII guard：enter 进入 raw mode + alternate screen，Drop 时恢复。
//! 因 panic 策略为默认 unwind，Drop 在正常退出 / `?` 返回 / panic 展开三条路径都执行，
//! 保证终端不会卡在 raw + alternate screen。

use super::link_backend::LinkBackend;
use crossterm::{
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::Terminal;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeLinks {
    Off,
    Web,
    Local,
}

fn native_links(
    disabled: bool,
    program: &str,
    term: &str,
    present: impl Fn(&str) -> bool,
) -> NativeLinks {
    if disabled
        || program != "ghostty"
        || term == "dumb"
        || term.starts_with("screen")
        || term.starts_with("tmux")
        || present("TMUX")
        || present("STY")
    {
        NativeLinks::Off
    } else if [
        "SSH_TTY",
        "SSH_CLIENT",
        "SSH_CONNECTION",
        "CMUX_SSH_ATTEMPT_ID",
        "CMUX_REMOTE_PTY_SESSION_ID",
        "CMUX_REMOTE_WORKSPACE_ID",
    ]
    .into_iter()
    .any(present)
    {
        NativeLinks::Web
    } else {
        NativeLinks::Local
    }
}

/// 持有 TUI 终端句柄，析构时自动恢复终端状态。
pub struct TerminalGuard {
    terminal: Terminal<LinkBackend<io::Stdout>>,
}

impl TerminalGuard {
    /// 进入 TUI：启用 raw mode、切到 alternate screen、开启括号粘贴与鼠标捕获，
    /// 并通知 panic hook TUI 已持有终端。
    pub fn enter(no_osc8: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            crossterm::event::EnableBracketedPaste,
            crossterm::event::EnableMouseCapture,
        )?;
        crate::panic_hook::set_tui_active(true);
        // 仅在已验证的直连终端启用，嵌套复用器可能继承外层 TERM_PROGRAM。
        let mode = native_links(
            no_osc8,
            &std::env::var("TERM_PROGRAM").unwrap_or_default(),
            &std::env::var("TERM").unwrap_or_default(),
            |key| std::env::var_os(key).is_some(),
        );
        let mut backend = LinkBackend::new(stdout, mode != NativeLinks::Off);
        if mode == NativeLinks::Local {
            backend.enable_local_files();
        }
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }

    /// 借出底层 ratatui Terminal 供事件循环渲染。
    pub fn terminal_mut(&mut self) -> &mut Terminal<LinkBackend<io::Stdout>> {
        &mut self.terminal
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // 先告知 panic hook TUI 已退出，避免后续 panic 走自定义屏幕恢复。
        crate::panic_hook::set_tui_active(false);
        let _ = disable_raw_mode();
        self.terminal.backend_mut().reset_link();
        let _ = execute!(
            self.terminal.backend_mut().writer_mut(),
            crossterm::event::DisableMouseCapture,
            crossterm::event::DisableBracketedPaste,
            LeaveAlternateScreen,
        );
        let _ = self.terminal.show_cursor();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_links_require_supported_direct_terminal_and_local_files_require_local_session() {
        for (disabled, program, term, vars, expected) in [
            (false, "ghostty", "xterm-256color", "", NativeLinks::Local),
            (
                false,
                "ghostty",
                "xterm-256color",
                "SSH_TTY",
                NativeLinks::Web,
            ),
            (
                false,
                "ghostty",
                "xterm-256color",
                "SSH_CLIENT",
                NativeLinks::Web,
            ),
            (
                false,
                "ghostty",
                "xterm-256color",
                "SSH_CONNECTION",
                NativeLinks::Web,
            ),
            (
                false,
                "ghostty",
                "xterm-256color",
                "CMUX_SSH_ATTEMPT_ID",
                NativeLinks::Web,
            ),
            (
                false,
                "ghostty",
                "xterm-256color",
                "CMUX_REMOTE_PTY_SESSION_ID",
                NativeLinks::Web,
            ),
            (
                false,
                "ghostty",
                "xterm-256color",
                "CMUX_REMOTE_WORKSPACE_ID",
                NativeLinks::Web,
            ),
            (false, "ghostty", "xterm-256color", "TMUX", NativeLinks::Off),
            (false, "ghostty", "xterm-256color", "STY", NativeLinks::Off),
            (false, "ghostty", "screen-256color", "", NativeLinks::Off),
            (false, "ghostty", "tmux", "", NativeLinks::Off),
            (false, "ghostty", "dumb", "", NativeLinks::Off),
            (false, "unknown", "xterm", "", NativeLinks::Off),
            (true, "ghostty", "xterm", "", NativeLinks::Off),
        ] {
            assert_eq!(
                native_links(disabled, program, term, |name| name == vars),
                expected
            );
        }
    }
}
