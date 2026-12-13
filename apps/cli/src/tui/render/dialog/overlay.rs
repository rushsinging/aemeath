//! Dialog components for user interactions
//!
//! Provides a modal selection dialog for the TUI.

use crate::tui::render::theme;
use crate::tui::view_model::DialogViewModel;
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};

/// A modal selection dialog widget
pub struct Dialog {
    title: String,
    options: Vec<String>,
    selected: usize,
    /// 当前生效项索引（#2032 /think 当前档位）：非选中时以 SUCCESS 高亮
    /// 区分于光标选中项（WARNING）。`None` 表示无当前项标注。
    current_index: Option<usize>,
    /// Whether the dialog is visible
    pub visible: bool,
}

impl Dialog {
    /// Create a new selection dialog
    pub fn select(title: &str, options: Vec<String>) -> Self {
        Self {
            title: title.to_string(),
            options,
            selected: 0,
            current_index: None,
            visible: true,
        }
    }

    /// 创建带「当前生效项」高亮的选择对话框（#2032 /think 档位选择）。
    pub fn select_with_current(title: &str, options: Vec<String>, current_index: usize) -> Self {
        Self {
            current_index: Some(current_index),
            ..Self::select(title, options)
        }
    }

    /// Get the selected option index
    pub fn get_selected(&self) -> Option<usize> {
        if self.options.is_empty() {
            None
        } else {
            Some(self.selected)
        }
    }

    /// 选项文案只读视图（测试与渲染断言用）。
    #[cfg(test)]
    pub fn options(&self) -> &[String] {
        &self.options
    }

    /// Move selection up (wraps around)
    pub fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        } else {
            self.selected = self.options.len().saturating_sub(1);
        }
    }

    /// Move selection down (wraps around)
    pub fn select_next(&mut self) {
        self.selected = (self.selected + 1) % self.options.len().max(1);
    }

    /// Render the dialog centered on the screen
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.visible || self.options.is_empty() {
            return;
        }

        // Calculate dimensions
        let max_option_len = self.options.iter().map(|o| o.len()).max().unwrap_or(20);
        let content_width = (max_option_len as u16 + 8)
            .max(self.title.len() as u16 + 6)
            .min(area.width.saturating_sub(4));
        let height = (self.options.len() as u16 + 3) // +3 for border + hint line
            .min(area.height.saturating_sub(2));

        // Center
        let x = (area.width.saturating_sub(content_width)) / 2;
        let y = (area.height.saturating_sub(height)) / 2;
        let dialog_area = Rect::new(x, y, content_width, height);

        // Clear background
        Clear.render(dialog_area, buf);

        // Border
        let block = Block::default()
            .title(Span::styled(
                format!(" {} ", self.title),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::ACCENT));

        let inner = block.inner(dialog_area);
        block.render(dialog_area, buf);

        // Options（只渲染可视窗口；selected 始终保持在窗口内，供 sub-run
        // 多消息只读下钻使用）。
        let visible_rows = inner.height.saturating_sub(1).max(1) as usize;
        let start = self.selected.saturating_sub(visible_rows.saturating_sub(1));
        let mut lines: Vec<Line> = Vec::new();
        for (i, option) in self
            .options
            .iter()
            .enumerate()
            .skip(start)
            .take(visible_rows)
        {
            if i == self.selected {
                lines.push(Line::styled(
                    format!(" > {}", option),
                    Style::default()
                        .fg(theme::WARNING)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if Some(i) == self.current_index {
                // 当前生效项：SUCCESS 高亮（#2032，NEVER 字符标记）。
                lines.push(Line::styled(
                    format!("   {}", option),
                    Style::default()
                        .fg(theme::SUCCESS)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                lines.push(Line::styled(
                    format!("   {}", option),
                    Style::default().fg(theme::TEXT_MUTED),
                ));
            }
        }

        // Hint line
        lines.push(Line::styled(
            " ↑/↓=move  Enter/Esc=close",
            Style::default().fg(theme::TEXT_DIM),
        ));

        let paragraph = Paragraph::new(lines).alignment(Alignment::Left);
        paragraph.render(inner, buf);
    }
}

/// Render a DialogViewModel as a modal dialog
pub fn render_dialog_vm(vm: &DialogViewModel, area: Rect, buf: &mut Buffer) {
    // Calculate dimensions
    let max_action_len = vm.actions.iter().map(|a| a.label.len()).max().unwrap_or(20);
    let content_width = (max_action_len as u16 + 8)
        .max(vm.title.len() as u16 + 6)
        .min(area.width.saturating_sub(4));
    let height = (vm.actions.len() as u16 + 3) // +3 for border + hint line
        .min(area.height.saturating_sub(2));

    // Center
    let x = (area.width.saturating_sub(content_width)) / 2;
    let y = (area.height.saturating_sub(height)) / 2;
    let dialog_area = Rect::new(x, y, content_width, height);

    // Clear background
    Clear.render(dialog_area, buf);

    // Border style based on severity
    let border_style = match vm.severity {
        crate::tui::view_model::status::StatusSeverity::Error => Style::default().fg(theme::ERROR),
        crate::tui::view_model::status::StatusSeverity::Warning => {
            Style::default().fg(theme::WARNING)
        }
        _ => Style::default().fg(theme::ACCENT),
    };

    // Border
    let block = Block::default()
        .title(Span::styled(
            format!(" {} ", vm.title),
            border_style.add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(border_style);

    let inner = block.inner(dialog_area);
    block.render(dialog_area, buf);

    // Body
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::styled(
        vm.body.clone(),
        Style::default().fg(theme::TEXT),
    ));
    lines.push(Line::raw(""));

    // Actions
    for action in vm.actions.iter() {
        let is_default = vm.default_action.as_ref() == Some(&action.id);
        if is_default {
            lines.push(Line::styled(
                format!(" > {}", action.label),
                Style::default()
                    .fg(theme::WARNING)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            lines.push(Line::styled(
                format!("   {}", action.label),
                Style::default().fg(theme::TEXT_MUTED),
            ));
        }
    }

    // Hint line
    lines.push(Line::styled(
        " Enter=select  Esc=cancel",
        Style::default().fg(theme::TEXT_DIM),
    ));

    let paragraph = Paragraph::new(lines).alignment(Alignment::Left);
    paragraph.render(inner, buf);
}
