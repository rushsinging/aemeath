//! 段落和容器的排版。源文本偏移不参与折行或链接命中。
use super::blocks::MarkdownBlock;
use super::constants::QUOTE_BAR;
use super::wrap::wrap_with_links;
use crate::tui::render::output::markdown::inline_lines;
use crate::tui::render::output::rendered::RenderedLine;
use crate::tui::render::output::spacing::MarkdownElement;
use crate::tui::render::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

pub(super) fn paragraph(
    block: &mut MarkdownBlock<'_>,
    base_style: Style,
    width: u16,
) -> Vec<RenderedLine> {
    let mut style = base_style;
    if block.prefix.contains(QUOTE_BAR) {
        style = style.fg(theme::TEXT_MUTED);
    }
    if block.kind == MarkdownElement::Heading {
        style = style.add_modifier(Modifier::BOLD);
    }
    let mut output = Vec::new();
    for (index, line) in inline_lines(block.events.drain(..), style)
        .into_iter()
        .enumerate()
    {
        // 显式换行保留源行分界；列表项目的标记只在第一行出现。
        let prefix = if index == 0 {
            block.prefix.as_str()
        } else if block.continuation.trim().is_empty() {
            ""
        } else {
            &block.continuation
        };
        let inner = usize::from(width)
            .saturating_sub(prefix.chars().count())
            .max(1);
        let mut lines = wrap_with_links(line.spans, inner, line.links);
        if !prefix.is_empty() {
            for (i, line) in lines.iter_mut().enumerate() {
                prepend_marker(
                    if i == 0 { prefix } else { &block.continuation },
                    line,
                    base_style,
                );
            }
        }
        output.append(&mut lines);
    }
    output
}

/// 容器前缀进入 plain，链接和表格选区按同一字符数平移。
pub(in crate::tui::render::output) fn prepend_marker(
    marker: &str,
    line: &mut RenderedLine,
    base_style: Style,
) {
    if marker.is_empty() {
        return;
    }
    let count = marker.chars().count();
    let style = if marker.contains(QUOTE_BAR) {
        Style::default().fg(theme::TEXT_DIM)
    } else {
        base_style.fg(theme::ACCENT)
    };
    line.spans.insert(0, Span::styled(marker.to_owned(), style));
    line.plain.insert_str(0, marker);
    for link in &mut line.links {
        link.col_start += count;
        link.col_end += count;
    }
    if let Some(row) = &mut line.table_row {
        for cell in &mut row.cells {
            cell.start += count;
            cell.end += count;
        }
    }
}

#[cfg(test)]
fn markdown(text: &str, style: Style, width: u16) -> Vec<RenderedLine> {
    use crate::tui::render::output::rendered::RenderCtx;
    super::fenced::render_fenced_markdown(text, style, "test", &RenderCtx::for_width(width))
}

#[cfg(test)]
#[path = "markdown_tests.rs"]
mod tests;
