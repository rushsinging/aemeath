//! 从文档事件取得可见单元格。宽屏沿用列宽和选区布局，窄屏按普通文字折行。
use super::blocks::MarkdownBlock;
use super::wrap::{wrap_styled_text, wrap_with_links};
use crate::tui::render::output::constants::NARROW_DISABLE_TABLE_THRESHOLD;
use crate::tui::render::output::markdown::{render_rows, table_rows, InlineLine};
use crate::tui::render::output::rendered::{RenderedLine, TableRowRef};
use ratatui::style::Style;
use ratatui::text::Span;

pub(super) fn table(
    block: &mut MarkdownBlock<'_>,
    style: Style,
    width: u16,
    table_index: usize,
) -> Vec<RenderedLine> {
    let rows = table_rows(block.events.drain(..), style);
    if width < NARROW_DISABLE_TABLE_THRESHOLD {
        let separator = block
            .source
            .lines()
            .nth(1)
            .unwrap_or_default()
            .trim_start_matches([' ', '>']);
        return narrow(rows, separator, style, usize::from(width));
    }
    layout(rows, style, usize::from(width), table_index)
}

fn narrow(
    rows: Vec<Vec<InlineLine>>,
    separator: &str,
    style: Style,
    width: usize,
) -> Vec<RenderedLine> {
    let mut output = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let mut spans = vec![Span::styled("|", style)];
        let mut links = Vec::new();
        let mut offset = 1;
        for cell in row {
            spans.push(Span::styled(" ", style));
            offset += 1;
            links.extend(cell.links.into_iter().map(|mut link| {
                link.col_start += offset;
                link.col_end += offset;
                link
            }));
            offset += cell
                .spans
                .iter()
                .map(|span| span.content.chars().count())
                .sum::<usize>()
                + 2;
            spans.extend(cell.spans);
            spans.push(Span::styled(" |", style));
        }
        output.extend(wrap_with_links(spans, width, links));
        if index == 0 {
            output.extend(wrap_styled_text(separator, style, width));
        }
    }
    output
}

fn layout(
    rows: Vec<Vec<InlineLine>>,
    style: Style,
    width: usize,
    table_index: usize,
) -> Vec<RenderedLine> {
    let (rows, row_refs) = render_rows(rows, style, width);
    rows.into_iter()
        .zip(row_refs)
        .map(|(spans, table_row)| match table_row {
            // 同一消息可有多张表格，选区需按表格实例和逻辑行号分组。
            Some(row) => {
                let plain: String = spans.iter().map(|span| span.content.as_ref()).collect();
                RenderedLine::with_plain_and_links(spans, plain, row.links).with_table_row_ref(
                    TableRowRef {
                        table: table_index,
                        data_row: row.data_row,
                        cells: row.cells,
                    },
                )
            }
            None => RenderedLine::new(spans),
        })
        .collect()
}

#[cfg(test)]
#[path = "table_tests.rs"]
mod tests;
