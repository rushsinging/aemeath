use std::ops::Range;
use std::sync::Arc;

use ratatui::{
    buffer::CellWidth,
    style::Style,
    text::{Line, Span},
};

use crate::tui::render::output::rendered::RenderedDocument;
use crate::tui::render::theme;
use crate::tui::view_model::display_text::normalize_display_control_chars;
use crate::tui::view_model::{BlockNode, OutputBlockKind, OutputViewModel};

#[derive(Default)]
pub(super) struct PromptIndex {
    pub(super) folded_lines: usize,
    folded: Option<Arc<str>>,
    cards: Vec<(Range<usize>, Arc<BlockNode>)>,
}

impl PromptIndex {
    pub(super) fn new(document: &RenderedDocument, model: &OutputViewModel) -> Self {
        let mut cards = Vec::new();
        // 折叠提示独占首组。每个 root 后可能还有多个工具子块。
        let skip = usize::from(model.folded_earlier_lines > 0);
        let mut block = skip;
        for (root, count) in model
            .roots
            .iter()
            .zip(document.root_group_block_counts.iter().skip(skip))
        {
            if matches!(root.kind, OutputBlockKind::UserMessage(_)) && *count > 0 {
                let end = document.block_line_ends[block];
                let start = end - document.blocks[block].lines.len();
                cards.push((start..end, Arc::clone(root)));
            }
            block += count;
        }
        Self {
            folded_lines: model.folded_earlier_lines,
            folded: model.folded_prompt.clone(),
            cards,
        }
    }

    pub(super) fn header(
        &self,
        rows: Range<usize>,
        width: u16,
        follow_tail: bool,
    ) -> Option<Line<'static>> {
        if rows.len() < 2 || width < 4 {
            return None;
        }
        // 贴尾时优先显示新发的问题；翻阅历史时跟随视口上沿所在的轮次。
        let anchor = if follow_tail {
            rows.end - 1
        } else {
            rows.start
        };
        let index = self
            .cards
            .partition_point(|(range, _)| range.start <= anchor);
        let text = if let Some((card, root)) = self.cards[..index].last() {
            // 最后一行是卡片下边距。文本还有任意一行可见时保留原卡片。
            if rows.start < card.end.saturating_sub(1) {
                return None;
            }
            let OutputBlockKind::UserMessage(message) = &root.kind else {
                return None;
            };
            &message.text
        } else {
            if rows.start == 0 {
                return None;
            }
            self.folded.as_deref()?
        };
        let caption = caption(text, width - 2);
        if caption.is_empty() {
            return None;
        }
        Some(
            Line::from(vec![
                Span::styled("▌ ", Style::default().fg(theme::ACCENT)),
                Span::styled(caption, Style::default().fg(theme::USER)),
            ])
            .style(Style::default().bg(theme::USER_BG)),
        )
    }
}

/// 与终端使用相同的字素边界。只读取可见前缀，多行问题压成一行。
fn caption(text: &str, width: u16) -> String {
    let mut caption = String::new();
    let mut used = 0u16;
    let mut before_ellipsis = 0;
    for word in text.split_whitespace() {
        let prefix = if caption.is_empty() { "" } else { " " };
        let span = Span::raw(word);
        for symbol in std::iter::once(prefix).chain(
            span.styled_graphemes(Style::default())
                .map(|glyph| glyph.symbol),
        ) {
            used = used.saturating_add(symbol.cell_width());
            if used > width {
                caption.truncate(before_ellipsis);
                caption.push('…');
                return normalize_display_control_chars(&caption);
            }
            caption.push_str(symbol);
            if used < width {
                before_ellipsis = caption.len();
            }
        }
    }
    normalize_display_control_chars(&caption)
}

impl super::OutputArea {
    /// 指定物理行范围视口顶行被吸顶提问标题占用的行数（0 或 1）。
    pub(crate) fn sticky_prompt_rows(
        &self,
        rows: Range<usize>,
        area_width: u16,
        follow_tail: bool,
    ) -> usize {
        let content_area = super::render::content_area_for_scrollbar(ratatui::layout::Rect::new(
            0, 0, area_width, 1,
        ));
        usize::from(
            self.prompts
                .header(rows, content_area.width, follow_tail)
                .is_some(),
        )
    }
}
