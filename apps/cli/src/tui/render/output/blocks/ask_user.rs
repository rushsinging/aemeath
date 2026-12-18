//! 内联问答沿用正文的 Markdown、链接坐标与折行逻辑。

use crate::tui::render::output::primitives::{
    fenced::render_fenced_markdown,
    markdown::prepend_marker,
    wrap::{wrap_spans_with_prefix, wrap_styled_text, WrapMode},
};
use crate::tui::render::output::rendered::{RenderCtx, RenderedBlock, RenderedLine};
use crate::tui::render::theme;
use crate::tui::view_model::output::{
    AskUserBatchBlockView, AskUserCompletionView, AskUserPhaseView,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use sdk::OptionItem;
use std::rc::Rc;
use unicode_width::UnicodeWidthStr;

fn accent() -> Style {
    Style::default()
        .fg(theme::ACCENT)
        .add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::default().fg(theme::TEXT_DIM)
}

fn body() -> Style {
    Style::default().fg(theme::TEXT)
}

struct AskLayout<'a> {
    block_id: &'a str,
    ctx: RenderCtx<'a>,
    lines: Vec<RenderedLine>,
    next_table: usize,
}

impl<'a> AskLayout<'a> {
    fn new(block_id: &'a str, ctx: &RenderCtx<'a>) -> Self {
        Self {
            block_id,
            ctx: *ctx,
            lines: Vec::new(),
            next_table: 0,
        }
    }

    fn width(&self) -> usize {
        usize::from(self.ctx.text_width.max(1))
    }

    fn text(&mut self, text: &str, style: Style) {
        self.lines
            .extend(wrap_styled_text(text, style, self.width()));
    }

    fn space(&mut self) {
        if self
            .lines
            .last()
            .is_some_and(|line| !line.plain.trim().is_empty())
        {
            self.lines.push(RenderedLine::empty());
        }
    }

    fn markdown(&mut self, text: &str, indent: usize, style: Style) {
        let indent = indent.min(self.width().saturating_sub(2));
        let ctx = RenderCtx {
            text_width: (self.width() - indent) as u16,
            ..self.ctx
        };
        let prefix = " ".repeat(indent);
        let table_offset = self.next_table;
        for mut line in render_fenced_markdown(text, style, self.block_id, &ctx) {
            // 同一问答块中的题干、选项说明各自从表格 0 开始计数。
            if let Some(row) = &mut line.table_row {
                row.table += table_offset;
                self.next_table = self.next_table.max(row.table + 1);
            }
            if !line.plain.is_empty() {
                prepend_marker(&prefix, &mut line, style);
            }
            self.lines.push(line);
        }
    }

    fn marked_text(&mut self, prefix: &str, text: &str, style: Style, focused: bool) {
        let indent = prefix.width().min(self.width().saturating_sub(2));
        let mut lines = wrap_spans_with_prefix(
            vec![
                Span::styled(prefix.to_owned(), style),
                Span::styled(text.to_owned(), style),
            ],
            self.width(),
            Some(Span::raw(" ".repeat(indent))),
            WrapMode::Char,
        );
        if let Some(first) = lines.first_mut() {
            first.ask_focus = focused;
        }
        self.lines.extend(lines);
    }

    fn option(&mut self, index: usize, option: &OptionItem, focused: bool, checked: Option<bool>) {
        let marker = if focused { "❯" } else { " " };
        let check = match checked {
            Some(true) => " [✓]",
            Some(false) => " [ ]",
            None => "",
        };
        let prefix = format!("{marker}{check} {}. ", index + 1);
        let style = if focused || checked == Some(true) {
            accent()
        } else {
            body()
        };
        self.marked_text(&prefix, &option.title, style, focused);
        if let Some(description) = &option.description {
            self.markdown(description, prefix.width(), dim());
        }
    }

    fn input(&mut self, view: &AskUserBatchBlockView) {
        let input = &view.chat_input_text;
        let cursor = input.floor_char_boundary(view.chat_input_cursor.min(input.len()));
        let before = input.get(..cursor).unwrap_or_default();
        let mut chars = input.get(cursor..).unwrap_or_default().chars();
        let cursor_style = Style::default().bg(theme::ACCENT).fg(theme::BASE);
        let spans = vec![
            Span::styled("❯ Type something: ", accent()),
            Span::raw(before.to_owned()),
            Span::styled(chars.next().unwrap_or(' ').to_string(), cursor_style),
            Span::raw(chars.as_str().to_owned()),
        ];
        for line in wrap_spans_with_prefix(spans, self.width(), None, WrapMode::Char) {
            let focused = line.spans.iter().any(|span| span.style == cursor_style);
            self.lines.push(line.with_ask_focus(focused));
        }
    }

    fn answering(&mut self, view: &AskUserBatchBlockView) {
        let Some(slot) = view.slots.get(view.active_index) else {
            return;
        };
        let total = view.slots.len();
        let progress = if total > 1 {
            format!(" ({}/{total})", view.active_index + 1)
        } else {
            String::new()
        };
        self.text(&format!("━━ 需要你的回答{progress} ━━"), accent());
        for (i, other) in view.slots.iter().enumerate() {
            if i != view.active_index {
                if let Some(answer) = &other.answer {
                    self.marked_text(&format!("✓ Q{}. ", i + 1), answer, dim(), false);
                }
            }
        }
        self.space();
        self.markdown(&slot.question, 0, body());
        if let Some(default) = &slot.default {
            self.text(&format!("默认值　{default}"), dim());
        }
        self.space();
        let hint = if view.chat_input_active {
            "[Enter] 确认"
        } else if slot.multi_select {
            "[↑↓] 移动  [Space] 勾选  [Enter] 确认"
        } else {
            "[↑↓] 选择  [Enter] 确认"
        };
        let back = if view.chat_input_active && !slot.options.is_empty() {
            "返回选项"
        } else if view.active_index > 0 {
            "上一题"
        } else {
            "取消"
        };
        self.text(&format!("{hint}  [Esc] {back}  [PgUp/PgDn] 翻页"), dim());
        self.space();
        for (i, option) in slot.options.iter().enumerate() {
            let checked =
                (slot.multi_select && i < slot.llm_option_count && !view.chat_input_active)
                    .then(|| view.selected.get(i).copied().unwrap_or(false));
            self.option(
                i,
                option,
                !view.chat_input_active && i == view.cursor,
                checked,
            );
        }
        if view.chat_input_active {
            self.input(view);
        }
    }

    fn summary(&mut self, view: &AskUserBatchBlockView, title: &str, show_answers: bool) {
        let confirming = view.completion == AskUserCompletionView::Active;
        self.text(title, if confirming { accent() } else { dim() });
        for (index, slot) in view.slots.iter().enumerate() {
            self.space();
            let focused = confirming && index == view.confirm_cursor;
            let marker = if focused { "❯ " } else { "  " };
            self.marked_text(
                marker,
                &format!("Q{}.", index + 1),
                if focused { accent() } else { dim() },
                focused,
            );
            self.markdown(&slot.question, 2, body());
            if show_answers {
                if let Some(answer) = &slot.answer {
                    // 保留用户输入中的 Markdown 标记和空白，不按模型正文解析。
                    self.marked_text("  → ", answer, accent(), false);
                }
            }
        }
        if confirming {
            self.space();
            for (i, label) in ["全部确认提交", "取消"].iter().enumerate() {
                let focused = view.confirm_cursor == view.slots.len() + i;
                self.marked_text(
                    if focused { "❯ " } else { "  " },
                    label,
                    if focused { accent() } else { body() },
                    focused,
                );
            }
            self.text(
                "[↑↓] 选择  [Enter] 提交或改答  [Esc] 返回最后一题  [PgUp/PgDn] 翻页",
                dim(),
            );
        }
    }
}

pub fn render_ask_user_batch(
    block_id: &str,
    view: &AskUserBatchBlockView,
    ctx: &RenderCtx,
) -> RenderedBlock {
    let mut layout = AskLayout::new(block_id, ctx);
    match view.completion {
        AskUserCompletionView::Active => match view.phase {
            AskUserPhaseView::Answering => layout.answering(view),
            AskUserPhaseView::Confirming => layout.summary(view, "━━ 确认回答 ━━", true),
        },
        AskUserCompletionView::Answered => layout.summary(view, "━━ 已回答 ━━", true),
        AskUserCompletionView::Cancelled => layout.summary(view, "━━ 已取消 ━━", false),
        AskUserCompletionView::ReplyPending => layout.summary(view, "━━ 正在提交回答… ━━", true),
        AskUserCompletionView::CancelPending => layout.summary(view, "━━ 正在取消… ━━", false),
    }
    layout.space();
    RenderedBlock {
        block_id: block_id.to_owned(),
        lines: Rc::new(layout.lines),
    }
}

#[cfg(test)]
#[path = "ask_user_tests.rs"]
mod tests;
