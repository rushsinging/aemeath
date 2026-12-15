mod constants;
mod diagnostics;
mod paint;
mod scrollbar;
mod selection;

use ratatui::{
    layout::Rect,
    text::Line,
    widgets::{Paragraph, Widget},
};
use sdk::CharIdx;

use super::OutputArea;
use crate::tui::render::display::safe_text::str_display_width;
use crate::tui::render::output::rendered::{LineAnimation, RenderedLine};
use crate::tui::render::output::selection_overlay::{apply_selection_overlay, SelRange};
use crate::tui::view_model::LiveStatusViewModel;
use crate::tui::view_state::output::OutputViewState;
use diagnostics::diagnostic_plain;
use paint::{clear_area, paint_line_fill_styles, trim_line_fill_styles};
use selection::sel_range_for_line;

pub(crate) use scrollbar::{content_area_for_scrollbar, SCROLLBAR_RESERVE_COLS};
use scrollbar::{render_scrollbar, visible_range};
pub(crate) use selection::sel_range_for_bounds;

fn animate_visible_line(line: &RenderedLine, frame: u64) -> Option<RenderedLine> {
    match line.animation? {
        LineAnimation::RunningToolMarker => {
            let mut animated = line.clone();
            let glyph = if (frame
                / crate::tui::render::output::constants::TOOL_MARKER_BLINK_DIVISOR)
                .is_multiple_of(2)
            {
                "●"
            } else {
                "○"
            };
            let gutter = animated.spans.first_mut()?;
            let mut chars = gutter.content.chars();
            let prefix_len = line.gutter_cols.saturating_sub(2);
            let prefix = chars.by_ref().take(prefix_len).collect::<String>();
            gutter.content = format!("{prefix}{glyph} ").into();
            Some(animated)
        }
    }
}

impl OutputArea {
    /// 渲染输出区域
    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut ratatui::buffer::Buffer,
        view: &OutputViewState,
        live_status: &LiveStatusViewModel,
    ) {
        #[cfg(test)]
        let viewport_started = std::time::Instant::now();
        self.visible_links.clear();
        if area.is_empty() {
            self.screen_line_map.clear();
            self.rendered_line_content.clear();
            return;
        }

        // 宽度真相源是本帧 frame（`area.width`）：每帧刷新，不受 resize 事件是否漏报影响。
        // document 的重建在 App::draw 内、拿到 frame 之后按同一宽度触发。
        let new_width = (area.width as usize).saturating_sub(2);
        if new_width != self.term_width {
            self.term_width = new_width;
        }

        let spinner_line = live_status
            .spinner
            .as_ref()
            .map(|spinner| self.build_spinner_line(spinner, live_status.compact_progress.as_ref()));

        let visible_lines = view.last_visible_height;
        let total_lines = self.document.total_lines();
        let content_area = content_area_for_scrollbar(area, false);
        let (start, end) = visible_range(
            total_lines,
            visible_lines,
            view.auto_scroll,
            view.scroll_offset,
        );

        clear_area(area, buf);

        // 单元格选区只在交互期存在；每帧算一次命中行（含折行续行），非选区时零开销。
        let cell_selected_lines: Vec<usize> = view
            .cell_selection_range()
            .map(|(start, end)| {
                self.selected_cell_lines(start.line, end.line)
                    .into_iter()
                    .map(|(_, _, _, logic_idx)| logic_idx)
                    .collect()
            })
            .unwrap_or_default();

        let first_visible_doc_line_plain = self
            .document
            .line_at(start)
            .map(|line| diagnostic_plain(&line.plain))
            .unwrap_or_default();
        let last_visible_doc_line_plain = end
            .checked_sub(1)
            .and_then(|idx| self.document.line_at(idx))
            .map(|line| diagnostic_plain(&line.plain))
            .unwrap_or_default();
        let last_doc_line_plain = total_lines
            .checked_sub(1)
            .and_then(|idx| self.document.line_at(idx))
            .map(|line| diagnostic_plain(&line.plain))
            .unwrap_or_default();
        let visible_overwide_lines = self
            .document
            .lines_in_range(start..end)
            .filter(|(_, line)| str_display_width(&line.plain) > content_area.width as usize)
            .count();
        let max_visible_line_width = self
            .document
            .lines_in_range(start..end)
            .map(|(_, line)| str_display_width(&line.plain))
            .max()
            .unwrap_or(0);
        let mut screen_map = Vec::new();
        let mut rendered_content = std::collections::HashMap::new();
        let mut display_lines = Vec::new();
        let mut line_fill_styles = Vec::new();
        let mut has_links = false;

        #[cfg(test)]
        {
            self.last_document_line_visits = 0;
        }
        for (idx, line) in self.document.lines_in_range(start..end) {
            #[cfg(test)]
            {
                self.last_document_line_visits += 1;
            }
            has_links |= !line.links.is_empty();
            let plain = line.plain.clone();
            // #520 诊断日志：对表格行（含 │）记录显示宽度与渲染区域宽度的对比。
            // `plain` / `rendered_content` 是选区锚点与复制文本的唯一真相来源，
            // 任何“归一化后更好看”的二次视图都不得写回这里（历史上因此产生滚动漂移）。
            if plain.contains('│') {
                let line_disp_w = str_display_width(&plain);
                crate::tui::log_trace!(
                    "tui.output.table_line idx={} line_display_width={} content_area_width={} overflow={} plain={:?}",
                    idx,
                    line_disp_w,
                    content_area.width,
                    line_disp_w > content_area.width as usize,
                    &plain,
                );
            }
            let char_end = CharIdx::new(plain.chars().count());
            screen_map.push((idx, CharIdx::ZERO, char_end));
            rendered_content.insert(idx, plain);
            let frame = live_status
                .spinner
                .as_ref()
                .map(|spinner| spinner.frame)
                .unwrap_or(0);
            let animated_line = animate_visible_line(line, frame);
            // 字符选区优先；无字符选区时才折算单元格矩形（两者互斥）。
            let selection = sel_range_for_line(view, line, idx).or_else(|| {
                self.cell_selection_span_for_line(view, idx, &cell_selected_lines)
                    .map(|(start, end)| SelRange { start, end })
            });
            let spans = apply_selection_overlay(animated_line.as_ref().unwrap_or(line), selection);
            line_fill_styles.push(line.fill_style);
            display_lines.push(Line::from(spans).style(line.style));
        }

        self.screen_line_map = screen_map;
        self.rendered_line_content = rendered_content;
        let before_status_lines = display_lines.len();
        self.append_status_lines(&mut display_lines, &spinner_line, live_status, view);
        let after_status_lines = display_lines.len();
        line_fill_styles.resize(display_lines.len(), None);
        let line_fill_styles = trim_line_fill_styles(line_fill_styles, area.height as usize);
        let display_lines = self.trim_to_area_height(display_lines, area.height as usize);
        crate::tui::log_trace!(
              "tui.output.render area={}x{} content={}x{} total_lines={} source_total_lines={} render_limit={} tail_offset={} visible_lines={} auto_scroll={} scroll_offset={} range={}..{} spinner={} queued_lines={} task_lines={} before_status_lines={} after_status_lines={} after_trim_lines={} visible_overwide_lines={} max_visible_line_width={} first_visible={:?} last_visible={:?} last_doc={:?}",
              area.width,
              area.height,
              content_area.width,
              content_area.height,
              total_lines,
              view.source_total_lines,
              view.render_line_limit(),
              view.history_window_tail_offset,
              visible_lines,
              view.auto_scroll,
              view.scroll_offset,
              start,
              end,
              spinner_line.is_some(),
              live_status.queued_lines.len(),
              live_status.task_lines.len(),
              before_status_lines,
            after_status_lines,
            display_lines.len(),
            visible_overwide_lines,
            max_visible_line_width,
            first_visible_doc_line_plain,
            last_visible_doc_line_plain,
            last_doc_line_plain
        );

        // 根因修复（#196）：paragraph.render 复用 ratatui buffer cell 数组，
        // 上一帧长行 → 本帧短行时尾部 cell 不会被清，导致"行重叠 / 残影"。
        // 在 paint 背景与 paragraph 渲染之前先把 content_area 整片 reset。
        clear_area(content_area, buf);
        paint_line_fill_styles(content_area, buf, &line_fill_styles);
        let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let paragraph = Paragraph::new(display_lines);
            paragraph.render(content_area, buf);
        }));
        if has_links && painted.is_ok() {
            self.collect_visible_links(content_area, buf);
        }

        render_scrollbar(
            area,
            buf,
            total_lines,
            visible_lines,
            view.auto_scroll,
            view.scroll_offset,
        );
        #[cfg(test)]
        crate::tui::render::performance::record_viewport_render(
            total_lines,
            end.saturating_sub(start),
            viewport_started.elapsed(),
        );
    }
}
