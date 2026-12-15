//! 屏幕行只在最终裁剪后才确定。鼠标点击和终端原生链接共享这些绝对列区间。
use std::{ops::Range, rc::Rc};

use ratatui::buffer::CellWidth;
use ratatui::{buffer::Buffer, layout::Rect, style::Style, text::Span};

use super::OutputArea;
use crate::tui::render::output::rendered::RenderedLine;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenLink {
    pub(crate) row: u16,
    pub(crate) columns: Range<u16>,
    pub(crate) url: Rc<str>,
}

impl ScreenLink {
    pub(crate) fn target_at(links: &[Self], row: u16, col: u16) -> Option<&str> {
        let index = links.partition_point(|link| (link.row, link.columns.end) <= (row, col));
        links
            .get(index)
            .filter(|link| link.row == row && link.columns.contains(&col))
            .map(|link| link.url.as_ref())
    }
}

impl OutputArea {
    pub(super) fn collect_visible_links(&mut self, area: Rect, buf: &Buffer) {
        for (offset, &(index, from, to)) in self.screen_line_map.iter().enumerate() {
            let Some(line) = self.document.line_at(index) else {
                continue;
            };
            if line.links.is_empty() {
                continue;
            }
            let row = area.y + offset as u16;
            collect_row(
                &mut self.visible_links,
                line,
                from.as_usize()..to.as_usize(),
                row,
                area,
                buf,
            );
        }
    }
}

fn collect_row(
    visible: &mut Vec<ScreenLink>,
    line: &RenderedLine,
    chars: Range<usize>,
    row: u16,
    area: Rect,
    buf: &Buffer,
) {
    let mut col = area
        .left()
        .saturating_add(u16::try_from(line.gutter_cols).unwrap_or(u16::MAX));
    let mut index = 0;
    let mut links = line.links.iter().peekable();
    let text = Span::raw(line.plain.as_str());
    // LinkSpan 按字符计数。按 Ratatui 的字素边界推进显示列，半个字素不可点击。
    for glyph in text.styled_graphemes(Style::default()) {
        let start = index;
        index += glyph.symbol.chars().count();
        if start < chars.start {
            continue;
        }
        let width = glyph.symbol.cell_width();
        if width == 0 {
            continue;
        }
        let end = col.saturating_add(width);
        if index > chars.end || end > area.right() || col >= end {
            break;
        }
        while links.peek().is_some_and(|link| link.col_end <= start) {
            links.next();
        }
        let Some(link) = links.peek() else { break };
        if start >= link.col_start
            && index <= link.col_end
            && buf
                .cell((col, row))
                .is_some_and(|cell| cell.symbol() == glyph.symbol)
        {
            if let Some(last) = visible.last_mut().filter(|last| {
                last.row == row && last.columns.end == col && last.url.as_ref() == link.url
            }) {
                last.columns.end = end;
            } else {
                visible.push(ScreenLink {
                    row,
                    columns: col..end,
                    url: Rc::from(link.url.as_str()),
                });
            }
        }
        col = end;
    }
}
