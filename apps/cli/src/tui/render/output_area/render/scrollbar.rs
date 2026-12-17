pub(crate) use super::constants::SCROLLBAR_RESERVE_COLS;
use crate::tui::render::theme;
use crate::tui::view_state::OutputViewState;
use ratatui::layout::Rect;

/// 预留固定宽度，避免滚动条的显隐触发正文重排。
pub(crate) fn content_area_for_scrollbar(area: Rect) -> Rect {
    if area.width == 0 {
        return area;
    }
    Rect {
        x: area.x,
        y: area.y,
        width: area.width.saturating_sub(SCROLLBAR_RESERVE_COLS).max(1),
        height: area.height,
    }
}

/// 根据 `OutputViewState` 提供的滚动快照计算可见范围。
///
/// `should_auto_scroll` / `current_scroll_offset` 是调用方从 view_state 传入的只读投影，
/// 本模块不存储、不修改滚动真相，避免 render widget 重新持有 app/domain mirror 状态。
pub(super) fn visible_range(
    total_lines: usize,
    visible_lines: usize,
    should_auto_scroll: bool,
    current_scroll_offset: usize,
) -> (usize, usize) {
    if should_auto_scroll {
        let start = total_lines.saturating_sub(visible_lines);
        (start, total_lines)
    } else {
        let max_start = total_lines.saturating_sub(visible_lines);
        let start = max_start
            .saturating_sub(current_scroll_offset)
            .min(max_start);
        (start, (start + visible_lines).min(total_lines))
    }
}

/// 窗口内采用真实折行数，窗口两侧采用历史索引的估算行数。
pub(super) fn render_scrollbar(
    area: Rect,
    buf: &mut ratatui::buffer::Buffer,
    document_lines: usize,
    view: &OutputViewState,
    folded_lines: usize,
    folded_newer_lines: usize,
) {
    let height = usize::from(area.height);
    if view.scrollbar_until.is_none() || area.width <= SCROLLBAR_RESERVE_COLS || height < 2 {
        return;
    }
    // 折叠提示已经占了文档首行。
    let total = document_lines
        .saturating_add(folded_lines.saturating_sub(1))
        .saturating_add(folded_newer_lines);
    if total <= height {
        return;
    }
    let below = view.scroll_offset.saturating_add(folded_newer_lines);
    let travel = total - height;
    let above = travel.saturating_sub(below);
    let length = (height * height).div_ceil(total).clamp(1, height - 1);
    let start = ((above as u128 * (height - length) as u128 + (travel / 2) as u128)
        / travel as u128) as usize;
    let thumb = start..start + length;
    let column = area.right() - 1;
    for (offset, row) in (area.top()..area.bottom()).enumerate() {
        let (symbol, color) = if thumb.contains(&offset) {
            ("┃", theme::ACCENT)
        } else {
            ("│", theme::BORDER)
        };
        buf[(column, row)].set_symbol(symbol).set_fg(color);
    }
}
