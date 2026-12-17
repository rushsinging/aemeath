mod constants;
mod diagnostics;
mod paint;
mod scrollbar;
mod selection;

use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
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

        let visible_lines = view
            .last_visible_height
            .min(self.visible_height(area, live_status));
        let total_lines = self.document.total_lines();
        let content_area = content_area_for_scrollbar(area);
        let (top, end) = visible_range(
            total_lines,
            visible_lines,
            view.auto_scroll,
            view.scroll_offset,
        );
        // 视口底边由滚动快照决定。先分配标题行，再遍历正文，保持贴尾、选区和链接同源。
        let prompt = self
            .prompts
            .header(top..end, content_area.width, view.auto_scroll);
        let start = top + usize::from(prompt.is_some());
        self.max_horizontal_offset = self
            .document
            .lines_in_range(start..end)
            .filter_map(|(_, line)| match line.diagram_display {
                Some(
                    crate::tui::render::output::rendered::DiagramDisplay::Graph { width }
                    | crate::tui::render::output::rendered::DiagramDisplay::Hint { width, .. },
                ) => {
                    let available = (content_area.width as usize).saturating_sub(line.gutter_cols);
                    Some(width.saturating_sub(available))
                }
                _ => None,
            })
            .max()
            .unwrap_or(0);
        self.horizontal_offset = self.horizontal_offset.min(self.max_horizontal_offset);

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
        if let Some(header) = prompt {
            // 与 spinner 共用不可选行标记，正文始终映射到原始逻辑行。
            screen_map.push((usize::MAX, CharIdx::ZERO, CharIdx::ZERO));
            line_fill_styles.push(Some(header.style));
            display_lines.push(header);
        }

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
            // #520 诊断日志：对表格行（含 │）记录显示宽度与渲染区域宽度的比对。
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
            let mut screen_start = CharIdx::ZERO;
            let mut screen_end = char_end;
            let mut content_plain = plain.clone();
            let frame = live_status
                .spinner
                .as_ref()
                .map(|spinner| spinner.frame)
                .unwrap_or(0);
            let animated_line = animate_visible_line(line, frame);
            // 字符选区优先；无选区时才折算单元格矩形（两者互斥）。
            let selection = sel_range_for_line(view, line, idx).or_else(|| {
                self.cell_selection_span_for_line(view, idx, &cell_selected_lines)
                    .map(|(start, end)| SelRange { start, end })
            });
            let mut spans =
                apply_selection_overlay(animated_line.as_ref().unwrap_or(line), selection);
            let available = (content_area.width as usize).saturating_sub(line.gutter_cols);
            match line.diagram_display {
                Some(crate::tui::render::output::rendered::DiagramDisplay::Graph { width })
                    if width > available =>
                {
                    let offset = self.horizontal_offset.min(width.saturating_sub(available));
                    if offset > 0 {
                        let (visible, start_char, end_char) =
                            clip_diagram_spans(&spans, line.gutter_cols, offset, available);
                        spans = visible;
                        screen_start = CharIdx::new(start_char);
                        screen_end = CharIdx::new(end_char);
                    }
                }
                Some(crate::tui::render::output::rendered::DiagramDisplay::Hint {
                    width,
                    adapted_direction,
                }) if width > available => {
                    let (visible, hint) = dynamic_diagram_hint(
                        &spans,
                        line.gutter_cols,
                        available,
                        width,
                        self.horizontal_offset,
                        adapted_direction,
                    );
                    spans = visible;
                    content_plain = hint;
                    screen_start = CharIdx::ZERO;
                    screen_end = CharIdx::new(content_plain.chars().count());
                }
                _ => {}
            }
            screen_map.push((idx, screen_start, screen_end));
            rendered_content.insert(idx, content_plain);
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

        let body = Rect {
            y: area.y.saturating_add((start - top) as u16),
            height: (end - start) as u16,
            ..area
        };
        render_scrollbar(
            body,
            buf,
            total_lines,
            view,
            self.prompts.folded_lines,
            self.folded_newer_lines,
        );
        #[cfg(test)]
        crate::tui::render::performance::record_viewport_render(
            total_lines,
            end.saturating_sub(start),
            viewport_started.elapsed(),
        );
    }
}

fn append_styled(out: &mut Vec<Span<'static>>, style: Style, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.style == style {
            last.content.to_mut().push_str(text);
            return;
        }
    }
    out.push(Span::styled(text.to_owned(), style));
}

fn split_gutter(spans: &[Span<'static>], gutter_cols: usize) -> (Vec<Span<'static>>, Style) {
    let mut out = Vec::new();
    let mut remaining = gutter_cols;
    let mut content_style = None;
    for span in spans {
        let mut gutter = String::new();
        for ch in span.content.chars() {
            if remaining > 0 {
                gutter.push(ch);
                remaining -= 1;
            } else if content_style.is_none() {
                content_style = Some(span.style);
            }
        }
        append_styled(&mut out, span.style, &gutter);
    }
    (out, content_style.unwrap_or_default())
}

fn clip_diagram_spans(
    spans: &[Span<'static>],
    gutter_cols: usize,
    offset: usize,
    width: usize,
) -> (Vec<Span<'static>>, usize, usize) {
    let mut out = Vec::new();
    let mut remaining_gutter: usize = gutter_cols;
    let mut plain_index: usize = 0;
    let mut display_col: usize = 0;
    let mut first: Option<usize> = None;
    let mut last: usize = 0;
    let end_col = offset.saturating_add(width);
    for span in spans {
        for ch in span.content.chars() {
            if remaining_gutter > 0 {
                remaining_gutter -= 1;
                append_styled(&mut out, span.style, &ch.to_string());
                continue;
            }
            let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            let char_start = display_col;
            let char_end = char_start.saturating_add(char_width);
            if char_width == 0 {
                if char_start >= offset && char_start < end_col {
                    append_styled(&mut out, span.style, &ch.to_string());
                }
                plain_index += 1;
                continue;
            }
            display_col = char_end;
            if char_end <= offset || char_start >= end_col {
                plain_index += 1;
                continue;
            }
            if first.is_none() {
                first = Some(plain_index);
            }
            if char_start < offset || char_end > end_col {
                let left = char_start.max(offset);
                let right = char_end.min(end_col);
                let pad = right.saturating_sub(left);
                if pad > 0 {
                    append_styled(&mut out, span.style, &" ".repeat(pad));
                }
            } else {
                append_styled(&mut out, span.style, &ch.to_string());
            }
            last = plain_index + 1;
            plain_index += 1;
        }
    }
    let start = first.unwrap_or(plain_index);
    (out, start, last.max(start))
}

fn dynamic_diagram_hint(
    spans: &[Span<'static>],
    gutter_cols: usize,
    available: usize,
    width: usize,
    offset: usize,
    adapted_direction: Option<&'static str>,
) -> (Vec<Span<'static>>, String) {
    let (mut out, style) = split_gutter(spans, gutter_cols);
    let start = offset.saturating_add(1).min(width);
    let end = offset.saturating_add(available).min(width);
    let prefix = adapted_direction
        .map(|direction| format!("Mermaid {direction} · "))
        .unwrap_or_else(|| "Mermaid · ".to_string());
    let candidates = [
        format!("{prefix}列 {start}-{end}/{width} · Shift+←/→ · Ctrl+O 源码"),
        format!("{prefix}列 {start}/{width} · Shift+←/→ · Ctrl+O"),
        format!("{prefix}Ctrl+O 源码"),
        "Ctrl+O".to_string(),
        String::new(),
    ];
    let hint = candidates
        .into_iter()
        .find(|text| str_display_width(text) <= available)
        .unwrap_or_default();
    append_styled(&mut out, style, &hint);
    (out, hint)
}
