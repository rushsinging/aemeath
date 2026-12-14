use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::tui::render::output::rendered::{CellSpan, LinkSpan};

/// 渲染期的表格行归属（表格实例序号由调用方补齐后写入 `RenderedLine.table_row`）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableRowRenderRef {
    pub data_row: usize,
    pub cells: Vec<CellSpan>,
    /// 本物理行 plain 坐标系下的行内 link（单元格内 markdown 链接 + 折行拆分）。
    pub links: Vec<LinkSpan>,
}
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::render::theme;

use super::inline_markdown_spans_with_links;

/// 检测 Markdown 表格分隔行，如 `|---|---|`、`| :---: | ---: |`
pub fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') || !trimmed.ends_with('|') || trimmed.len() <= 2 {
        return false;
    }
    let inner = trimmed.get(1..trimmed.len() - 1).unwrap_or("").trim();
    inner.split('|').all(|seg| {
        let seg = seg.trim();
        seg.starts_with(':') || seg.starts_with('-') || seg.is_empty()
    }) && inner.split('|').any(|seg| seg.trim().contains('-'))
}

/// 检测 Markdown 表格数据行，如 `| hello | world |`
pub fn is_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|')
        && trimmed.ends_with('|')
        && trimmed.len() > 2
        && !is_table_separator(line)
}

/// 解析表格行中的单元格内容
pub fn parse_table_cells(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    if trimmed.len() <= 2 {
        return vec![];
    }
    let trimmed = trimmed.get(1..trimmed.len() - 1).unwrap_or("");
    trimmed.split('|').map(|s| s.trim()).collect()
}

/// 渲染整个表格块为 Vec<Vec<Span>>（每行一组 spans）。
///
/// `available_width` 为终端可用宽度。当单元格内容总宽度超出时，自动按列宽换行。
/// 换行规则：每个单元格内容超过其列宽时，按列宽切分为多行，行尾不截断。
/// 渲染表格块，同时返回每个物理行的单元格归属（分隔行为 `None`）。
///
/// 单元格内容按列宽折行时，一个数据行会产出多个物理行，这些物理行共享同一序号；
/// 每行同时给出各列字符区间，选区/复制据此把折行片段拼回同一格，无需再反解析 `│`。
pub fn render_table_block_with_rows(
    lines: &[&str],
    base_style: Style,
    available_width: usize,
) -> (Vec<Vec<Span<'static>>>, Vec<Option<TableRowRenderRef>>) {
    if lines.is_empty() {
        return (vec![], vec![]);
    }

    // 列宽、折行和链接坐标均从同一份可见内容计算，隐藏的 URL 不占用列宽。
    let mut rows = Vec::with_capacity(lines.len());
    let mut natural_widths = Vec::new();
    let mut style = base_style.add_modifier(Modifier::BOLD);
    for line in lines {
        if is_table_separator(line) {
            rows.push(None);
            style = base_style;
            continue;
        }
        let mut cells = Vec::new();
        for (column, text) in parse_table_cells(line).into_iter().enumerate() {
            let (spans, links) = inline_markdown_spans_with_links(text, style);
            let width: usize = spans.iter().map(|span| span.content.width()).sum();
            if column == natural_widths.len() {
                natural_widths.push(width);
            } else {
                natural_widths[column] = natural_widths[column].max(width);
            }
            cells.push(ParsedCell { spans, links });
        }
        rows.push(Some((style, cells)));
    }

    let num_cols = natural_widths.len();
    if num_cols == 0 {
        let plain_rows = lines
            .iter()
            .map(|l| vec![Span::styled(l.to_string(), base_style)])
            .collect();
        return (plain_rows, vec![None; lines.len()]);
    }

    let col_widths = constrain_column_widths(&natural_widths, num_cols, available_width);

    let mut result = Vec::new();
    let mut row_refs: Vec<Option<TableRowRenderRef>> = Vec::new();
    let mut data_row_idx = 0;
    let border_style = base_style.fg(theme::BORDER);

    for row in rows {
        let Some((style, cells)) = row else {
            result.push(separator_spans(&col_widths, border_style));
            row_refs.push(None);
            continue;
        };
        for wrapped_line in wrapped_row_spans(cells, &col_widths, style, border_style) {
            row_refs.push(Some(TableRowRenderRef {
                data_row: data_row_idx,
                cells: wrapped_line.cells,
                links: wrapped_line.links,
            }));
            result.push(wrapped_line.spans);
        }
        data_row_idx += 1;
    }

    // #520 诊断日志：记录表格渲染输入与每行产出宽度，用于排查 CJK 表格错位
    crate::tui::log_debug!(
        "tui.table.render available_width={} num_cols={} col_widths={:?} natural_widths={:?} num_rows={}",
        available_width,
        num_cols,
        col_widths,
        natural_widths,
        lines.len(),
    );
    for (ri, row) in result.iter().enumerate() {
        let plain: String = row.iter().map(|s| s.content.as_ref()).collect();
        let disp_w = plain.width();
        crate::tui::log_debug!(
            "tui.table.row idx={} display_width={} plain={:?}",
            ri,
            disp_w,
            plain,
        );
    }

    (result, row_refs)
}

#[derive(Default)]
struct ParsedCell {
    spans: Vec<Span<'static>>,
    links: Vec<LinkSpan>,
}

/// 将列宽约束到可用宽度内。
/// 优先保持自然列宽，超出时等比缩小。
fn constrain_column_widths(natural: &[usize], num_cols: usize, available: usize) -> Vec<usize> {
    // 每列开销：padding " " + 内容 + padding " "，列间 " │ " (3 chars)
    let overhead = 1 + num_cols.saturating_sub(1) * 3 + 1; // left pad + separators + right pad
    let content_budget = available.saturating_sub(overhead);

    let total_natural: usize = natural.iter().sum();
    if total_natural <= content_budget {
        return natural.to_vec();
    }

    // 等比缩小，每列至少 3 字符
    let min_col = 3;
    let mut result = vec![0usize; num_cols];
    let mut remaining_budget = content_budget;

    // 先分配最小宽度
    for (c, w) in result.iter_mut().enumerate() {
        *w = min_col.min(natural[c]);
        remaining_budget = remaining_budget.saturating_sub(*w);
    }

    // 按比例分配剩余空间给需要更多宽度的列
    let need_more: Vec<(usize, usize)> = natural
        .iter()
        .enumerate()
        .filter(|(c, n)| result[*c] < **n)
        .map(|(c, n)| (c, *n - result[c]))
        .collect();
    let total_need: usize = need_more.iter().map(|(_, d)| *d).sum();
    for (c, deficit) in &need_more {
        let share = remaining_budget
            .checked_mul(*deficit)
            .and_then(|v| v.checked_div(total_need))
            .unwrap_or(0);
        result[*c] += share;
    }

    result
}

/// 一个数据行折行后的单条物理行。
struct WrappedRowLine {
    spans: Vec<Span<'static>>,
    /// 按列序排列的单元格内容字符区间（不含 padding）。
    cells: Vec<CellSpan>,
    /// 本物理行 plain 坐标系下的行内 link。
    links: Vec<LinkSpan>,
}

/// 单个单元格折行后的结果。
struct WrappedCell {
    lines: Vec<Vec<Span<'static>>>,
    /// 每条折行在单元格 plain 中的字符区间（wrap 不丢字符，区间连续覆盖）。
    line_ranges: Vec<(usize, usize)>,
    /// 单元格内 link（相对单元格 plain 的字符偏移）。
    links: Vec<LinkSpan>,
}

/// 将一个数据行的单元格按列宽换行，返回 1-N 条 `WrappedRowLine`。
/// 单元格内容会先解析 inline markdown（`code`、**bold**、link 等）再换行。
///
/// 列区间与 link 区间在拼装 spans 的同一次遍历中累计得到（char 偏移），是选区/点击侧的唯一真相源。
fn wrapped_row_spans(
    cells: Vec<ParsedCell>,
    col_widths: &[usize],
    style: Style,
    border_style: Style,
) -> Vec<WrappedRowLine> {
    let num_cols = col_widths.len();
    let mut cells = cells.into_iter();
    let wrapped_cells: Vec<WrappedCell> = col_widths
        .iter()
        .map(|&width| {
            let ParsedCell { spans, links } = cells.next().unwrap_or_default();
            let lines = wrap_spans_to_width(spans, width);
            let mut line_ranges = Vec::with_capacity(lines.len());
            let mut offset = 0usize;
            for line in &lines {
                let len: usize = line.iter().map(|s| s.content.chars().count()).sum();
                line_ranges.push((offset, offset + len));
                offset += len;
            }
            WrappedCell {
                lines,
                line_ranges,
                links,
            }
        })
        .collect();

    let max_lines = wrapped_cells
        .iter()
        .map(|c| c.lines.len())
        .max()
        .unwrap_or(1);

    let mut rows = Vec::with_capacity(max_lines);
    for line_idx in 0..max_lines {
        let mut spans = Vec::new();
        let mut cell_ranges = Vec::with_capacity(num_cols);
        let mut links = Vec::new();
        let mut char_pos = 0usize;
        for c in 0..num_cols {
            if c > 0 {
                spans.push(Span::styled(" │ ".to_string(), border_style));
                char_pos += " │ ".chars().count();
            } else {
                spans.push(Span::styled(" ".to_string(), style));
                char_pos += 1;
            }
            let wrapped_cell = &wrapped_cells[c];
            let cell_spans = wrapped_cell
                .lines
                .get(line_idx)
                .cloned()
                .unwrap_or_else(|| vec![Span::styled(String::new(), style)]);

            // 记录该列内容的字符区间（padding 不算内容，选区/复制都不该包含）。
            let content_chars: usize = cell_spans.iter().map(|s| s.content.chars().count()).sum();
            let start = char_pos;
            char_pos += content_chars;
            cell_ranges.push(CellSpan {
                start,
                end: char_pos,
            });

            // 单元格内 link 按本折行片段裁剪，并平移到整行 plain 坐标。
            if let Some(&(line_from, line_to)) = wrapped_cell.line_ranges.get(line_idx) {
                links.extend(
                    wrapped_cell
                        .links
                        .iter()
                        .filter_map(|link| link.project(line_from, line_to, start)),
                );
            }

            // 计算已有宽度，补齐到列宽（padding 每空格 1 char）。
            let cell_width: usize = cell_spans.iter().map(|s| s.content.width()).sum();
            spans.extend(cell_spans);
            let col_w = col_widths[c];
            if cell_width < col_w {
                let pad = col_w - cell_width;
                spans.push(Span::styled(" ".repeat(pad), style));
                char_pos += pad;
            }

            if c == num_cols - 1 {
                spans.push(Span::styled(" ".to_string(), style));
                char_pos += 1;
            }
        }
        rows.push(WrappedRowLine {
            spans,
            cells: cell_ranges,
            links,
        });
    }

    rows
}

/// 将 styled spans 按指定宽度换行，返回多行 spans。
/// 纯文本超宽时按字符切分，styled span 保留样式。
fn wrap_spans_to_width(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    if width == 0 || spans.is_empty() {
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        return if text.is_empty() {
            vec![vec![]]
        } else {
            vec![spans]
        };
    }

    let total_width: usize = spans.iter().map(|s| s.content.width()).sum();
    if total_width <= width {
        return vec![spans];
    }

    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width = 0usize;

    for span in spans {
        let span_width = span.content.width();
        if current_width > 0 && current_width + span_width > width {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }
        if span_width <= width {
            current.push(span);
            current_width += span_width;
        } else {
            // 单个 span 就超过宽度，按字符切分
            let mut buf = String::new();
            let mut buf_width = 0usize;
            for ch in span.content.chars() {
                let ch_w = UnicodeWidthChar::width(ch).unwrap_or(1);
                if buf_width + ch_w > width && !buf.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut buf), span.style));
                    lines.push(std::mem::take(&mut current));
                    buf_width = 0;
                }
                buf.push(ch);
                buf_width += ch_w;
            }
            if !buf.is_empty() {
                current.push(Span::styled(buf, span.style));
                current_width = buf_width;
            }
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }

    lines
}

fn separator_spans(col_widths: &[usize], border_style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (c, &w) in col_widths.iter().enumerate() {
        if c > 0 {
            spans.push(Span::styled("┼".to_string(), border_style));
        }
        spans.push(Span::styled("─".repeat(w + 2), border_style));
    }
    spans
}

#[cfg(test)]
#[path = "table_tests.rs"]
mod tests;
