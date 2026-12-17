use crate::tui::effect::effect::{Effect, LinkOpener};
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use std::time::Instant;

#[cfg(test)]
#[path = "mouse_handler_tests.rs"]
mod tests;

fn link_opener(modifiers: KeyModifiers) -> Option<LinkOpener> {
    if modifiers.contains(KeyModifiers::CONTROL) {
        Some(LinkOpener::System)
    } else if modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::ALT) {
        Some(LinkOpener::PreferTerminal)
    } else {
        None
    }
}

/// 判断点 (row, col) 是否在 rect 内
fn point_in_rect(row: u16, col: u16, rect: &ratatui::layout::Rect) -> bool {
    row >= rect.y && row < rect.y + rect.height && col >= rect.x && col < rect.x + rect.width
}

impl crate::tui::app::App {
    /// 处理鼠标事件。复制选区等副作用以 Effect 形式返回，由 update/runtime 执行。
    pub(crate) fn handle_mouse_event(
        &mut self,
        mouse: MouseEvent,
        output_area: ratatui::layout::Rect,
    ) -> Vec<crate::tui::effect::effect::Effect> {
        let row = mouse.row;
        let col = mouse.column;

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if point_in_rect(row, col, &output_area) {
                    // 滚动真相归 view_state；render 前由 App/layout/document projection 同步指标。
                    let total_lines = self.output_area.document().total_lines();
                    let view = &mut self.view_state.output;
                    let before_limit = view.render_line_limit();
                    let before_offset = view.scroll_offset;
                    let before_auto_scroll = view.auto_scroll;
                    let before_tail_offset = view.history_window_tail_offset;
                    let amount = view.scroll_step(3);
                    view.scroll_up(amount, total_lines);
                    let expanded = view.try_load_older_near_top(total_lines);
                    crate::tui::log_debug!(
                        "tui.output.scroll_input source=mouse action=up amount={amount} row={} col={} total_lines={} visible_height={} expanded={} before_limit={} after_limit={} before_offset={} after_offset={} before_auto_scroll={} after_auto_scroll={} before_tail_offset={} after_tail_offset={} source_total_lines={} pending_load_older={}",
                        row,
                        col,
                        total_lines,
                        view.last_visible_height,
                        expanded,
                        before_limit,                        view.render_line_limit(),
                        before_offset,
                        view.scroll_offset,
                        before_auto_scroll,
                        view.auto_scroll,
                        before_tail_offset,
                        view.history_window_tail_offset,
                        view.source_total_lines,
                        view.pending_load_older
                    );
                }
                return Vec::new();
            }
            MouseEventKind::ScrollDown => {
                if point_in_rect(row, col, &output_area) {
                    let total_lines = self.output_area.document().total_lines();
                    let view = &mut self.view_state.output;
                    let before_offset = view.scroll_offset;
                    let before_auto_scroll = view.auto_scroll;
                    let before_tail_offset = view.history_window_tail_offset;
                    let amount = view.scroll_step(3);
                    let window_changed = view.scroll_down(amount);
                    crate::tui::log_debug!(
                        "tui.output.scroll_input source=mouse action=down amount={amount} row={} col={} total_lines={} visible_height={} window_changed={} before_offset={} after_offset={} before_auto_scroll={} after_auto_scroll={} before_tail_offset={} after_tail_offset={} source_total_lines={}",
                        row,
                        col,
                        total_lines,
                        view.last_visible_height,
                        window_changed,
                        before_offset,
                        view.scroll_offset,
                        before_auto_scroll,
                        view.auto_scroll,
                        before_tail_offset,
                        view.history_window_tail_offset,
                        view.source_total_lines
                    );
                    if window_changed {
                        self.mark_output_dirty();
                        crate::tui::log_debug!(
                            "tui.output.scroll_dirty source=mouse action=down reason=history_window_changed dirty_output=true"
                        );
                    }
                }
                return Vec::new();
            }
            _ => {}
        }

        // 计算各区域 rect
        let input_area = self.layout.input_area_rect;
        let status_bar = self.layout.status_bar_rect;

        match mouse.kind {
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if let Some(opener) = link_opener(mouse.modifiers) {
                    if let Some(url) = self.output_area.link_at(row, col, &output_area) {
                        return vec![Effect::OpenUrl {
                            url: url.to_string(),
                            opener,
                        }];
                    }
                }

                let content = crate::tui::render::output_area::render::content_area_for_scrollbar(
                    output_area,
                );
                if point_in_rect(row, col, &content) {
                    // 双击检测
                    let now = Instant::now();
                    let is_double = self
                        .input
                        .last_click
                        .map(|(t, prev_row, prev_col)| {
                            prev_row == row
                                && prev_col == col
                                && t.elapsed() < std::time::Duration::from_millis(500)
                        })
                        .unwrap_or(false);

                    // 表格内自动吸附到单元格；Cmd/Alt/Ctrl+拖拽保留字符级精确选择。
                    let cell_anchor = if mouse.modifiers.is_empty() {
                        let live_status = self.live_status_view_model();
                        self.output_area
                            .table_cell_at(row, col, &output_area, &live_status)
                    } else {
                        None
                    };

                    if let Some(anchor) = cell_anchor {
                        self.view_state.input_sel.clear_selection();
                        self.view_state.status_sel.clear_selection();
                        self.view_state.output.begin_cell_selection(anchor);
                        // 表格内不参与选词双击（双击等于选中整格）。
                        self.input.last_click = None;
                    } else if is_double {
                        // 输出区选区真相归 view_state；status/input 清 view_state（S4）。
                        self.view_state.input_sel.clear_selection();
                        self.view_state.status_sel.clear_selection();
                        let live_status = self.live_status_view_model();
                        if let Some((line, ws, we)) =
                            self.output_area
                                .word_bounds_at(row, col, &output_area, &live_status)
                        {
                            self.view_state.output.select_word(line, ws, we);
                        }
                        self.input.last_click = None;
                    } else {
                        // 清除其他区域的选中（status/input 清 view_state）
                        self.view_state.input_sel.clear_selection();
                        self.view_state.status_sel.clear_selection();
                        let live_status = self.live_status_view_model();
                        if let Some((line, anchor)) =
                            self.output_area
                                .screen_to_anchor(row, col, &output_area, &live_status)
                        {
                            self.view_state.output.begin_selection(line, anchor);
                        }
                        self.input.last_click = Some((now, row, col));
                    }
                } else if point_in_rect(row, col, &input_area) {
                    // 清除其他区域的选中（output/status 清 view_state）
                    self.view_state.output.clear_selection();
                    self.view_state.status_sel.clear_selection();
                    // 屏幕坐标 → textarea 锚点只读折算借 widget（依赖 render 期布局），
                    // 选区真相写入 view_state（#59 S4 T4）。
                    let inner = self.input_area.get_inner_area(&input_area);
                    let anchor = self.input_area.screen_to_input_anchor(
                        &self.model.input.document.buffer,
                        row,
                        col,
                        &inner,
                    );
                    self.view_state.input_sel.begin_selection(anchor);
                } else if point_in_rect(row, col, &status_bar) {
                    // 清除其他区域的选中（output/input 清 view_state）
                    self.view_state.output.clear_selection();
                    self.view_state.input_sel.clear_selection();
                    // 屏幕坐标 → status 锚点只读折算借 widget（依赖 render 期布局），
                    // 选区真相写入 view_state（#59 S4）。
                    let status_view = self.status_view_model();
                    let (status_row, char_idx, width) = self.status_bar.screen_to_status_anchor(
                        row,
                        col,
                        status_bar.y,
                        status_bar.x,
                        status_bar.width,
                        &status_view,
                    );
                    self.view_state
                        .status_sel
                        .begin_selection(status_row, char_idx, width);
                }
            }
            MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                if self.view_state.output.is_cell_selecting() {
                    // 表格按格扩展：命中表格外的位置保持上一次有效焦点。
                    let live_status = self.live_status_view_model();
                    if let Some(anchor) =
                        self.output_area
                            .table_cell_at(row, col, &output_area, &live_status)
                    {
                        self.view_state.output.update_cell_selection(anchor);
                    }
                } else if self.view_state.output.is_selecting() {
                    // 屏幕坐标 → 锚点折算只读借 widget（依赖 render 期 screen_line_map），
                    // 选区真相写入 view_state；行超界时兜底到末尾锚点。
                    let live_status = self.live_status_view_model();
                    if let Some((line, anchor)) =
                        self.output_area
                            .screen_to_anchor(row, col, &output_area, &live_status)
                    {
                        self.view_state.output.update_selection(line, anchor);
                    } else if let Some((line, anchor)) =
                        self.output_area.drag_boundary_anchor(row, &output_area)
                    {
                        self.view_state.output.update_selection(line, anchor);
                    }
                } else if self.view_state.input_sel.is_selecting() {
                    // 屏幕坐标 → textarea 锚点只读折算借 widget，写入 view_state。
                    let inner = self.input_area.get_inner_area(&input_area);
                    let anchor = self.input_area.screen_to_input_anchor(
                        &self.model.input.document.buffer,
                        row,
                        col,
                        &inner,
                    );
                    self.view_state.input_sel.update_selection(anchor);
                } else if self.view_state.status_sel.is_selecting() {
                    // 据 view_state 已记录的 row/width 折算拖拽列 → char_idx，写入 view_state。
                    let sel = &self.view_state.status_sel;
                    let status_view = self.status_view_model();
                    let char_idx = self.status_bar.screen_col_to_selection_end(
                        sel.selection_row,
                        col.saturating_sub(status_bar.x),
                        sel.selection_width,
                        &status_view,
                    );
                    self.view_state.status_sel.update_selection(char_idx);
                }
            }
            MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                let text = if self.view_state.output.is_cell_selecting() {
                    // 单元格选区：直接按格取文本，取完清空。
                    let live_status = self.live_status_view_model();
                    let text = self
                        .output_area
                        .selected_text_for_view(&self.view_state.output, &live_status);
                    self.view_state.output.clear_cell_selection();
                    text
                } else if self.view_state.output.is_selecting() {
                    // 结束拖拽：view_state 清 is_selecting 但保留锚点（真相）。
                    self.view_state.output.end_selection();
                    // 取 plain 文本（读 view_state 选区真相 + widget document，#63 gutter 不进 plain）。
                    let live_status = self.live_status_view_model();
                    let text = self
                        .output_area
                        .selected_text_for_view(&self.view_state.output, &live_status);
                    // 取完清选区：view_state 清空。
                    self.view_state.output.clear_selection();
                    text
                } else if self.view_state.input_sel.is_selecting() {
                    // 结束拖拽：view_state 清 is_selecting 但保留锚点（真相）。
                    self.view_state.input_sel.end_selection();
                    // 取 plain 文本（读 view_state 选区真相 + input document text）。
                    let text = self.input_area.selected_text_for_view(
                        &self.model.input.document.buffer,
                        &self.view_state.input_sel,
                    );
                    // 取完清选区：view_state 清空。
                    self.view_state.input_sel.clear_selection();
                    text
                } else if self.view_state.status_sel.is_selecting() {
                    // 结束拖拽：view_state 清 is_selecting 但保留锚点（真相）。
                    self.view_state.status_sel.end_selection();
                    // 取 plain 文本（读 view_state 选区真相 + render 期 line_text 折算）。
                    let status_view = self.status_view_model();
                    let text = self
                        .status_bar
                        .selected_text_for_view(&self.view_state.status_sel, &status_view);
                    // 取完清选区：view_state 清空。
                    self.view_state.status_sel.clear_selection();
                    text
                } else {
                    None
                };
                return self.copy_selection_to_clipboard(text).into_iter().collect();
            }
            _ => {}
        }
        Vec::new()
    }
}
