use super::constants::{
    HISTORY_LOAD_PERCENT, INITIAL_RENDER_LINES, MAX_RENDER_LINES, MIN_HISTORY_LOAD_BATCH_LINES,
};
use sdk::CharIdx;

/// 选区锚点：`(逻辑行, plain CharIdx)`（#63 坐标系）。
///
/// 与 widget `render::output_area::OutputArea.selection_start/end` 同型，
/// 屏幕坐标 → 锚点的折算（gutter_cols 补偿 + plain 列换算）保留在 widget
/// （依赖 render 期的 screen_line_map/document），view_state 只持纯锚点状态。
pub type SelectionAnchor = (usize, CharIdx);

/// 表格单元格锚点：`(逻辑行号, 列序号)`。
///
/// 用逻辑行而非表格数据行序号：`RenderedLine.table_row` 的数据行号只在单个表格块内
/// 唯一，跨表格会重号；逻辑行在文档内稳定，复制时再按块 + 数据行分组拼接折行。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellAnchor {
    pub line: usize,
    pub col: usize,
}

/// 单元格矩形选区：`anchor` 为按下点、`focus` 为拖拽终点，取用时归一化。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellSelection {
    pub anchor: CellAnchor,
    pub focus: CellAnchor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputViewState {
    pub scroll_offset: usize,
    pub auto_scroll: bool,
    /// 仅手动滚动延长显示时间，流式增长和窗口重建不触发。
    pub(crate) scrollbar_until: Option<std::time::Instant>,
    pub is_selecting: bool,
    pub selection_start: Option<SelectionAnchor>,
    pub selection_end: Option<SelectionAnchor>,
    /// 表格单元格矩形选区；与字符选区互斥，任一时刻最多一个生效。
    pub cell_selection: Option<CellSelection>,
    pub last_visible_height: usize,
    pub last_document_total_lines: usize,
    pub version: u64,
    /// 当前允许渲染的历史行预算；达到加载阈值后按视口比例增长。
    pub(crate) render_line_limit: usize,
    /// 最近一次完整源文档的行数，用于判断是否还有更早历史并补偿流式增长。
    pub(crate) source_total_lines: usize,
    /// 源文档尚未首次构建时收到的顶部加载请求；观察到完整源后兑现一个批次。
    pub(crate) pending_load_older: bool,
    /// 已向更早历史移动的窗口尾部行数（窗口达到上限后的滑动偏移）。
    pub(crate) history_window_tail_offset: usize,
    /// 下一次同步是否强制恢复问答活动行可见。
    pub(crate) ask_focus_reveal_pending: bool,
    /// 手动翻阅期间忽略文档重排，直到用户操作问答或调整窗口尺寸。
    pub(crate) ask_focus_escaped: bool,
    /// 上次同步看到的问答活动行索引，用于检测焦点变化。
    pub(crate) last_ask_focus_line: Option<usize>,
    /// 上次同步的视口 (宽度, 可见高度)，用于检测 resize。
    pub(crate) last_ask_focus_viewport: Option<(usize, usize)>,
}

impl Default for OutputViewState {
    /// `auto_scroll` 默认 `true`，对齐 widget `OutputArea::new()` 的启动贴尾语义
    /// （view_state 现为滚动真相，S2 TaskData 3）：避免启动内容超过可见高度时
    /// 首帧出现非贴尾闪烁。其余字段保持类型默认值。
    fn default() -> Self {
        Self {
            scroll_offset: 0,
            auto_scroll: true,
            scrollbar_until: None,
            is_selecting: false,
            selection_start: None,
            selection_end: None,
            cell_selection: None,
            last_visible_height: 0,
            last_document_total_lines: 0,
            version: 0,
            render_line_limit: INITIAL_RENDER_LINES,
            source_total_lines: 0,
            pending_load_older: false,
            history_window_tail_offset: 0,
            ask_focus_reveal_pending: false,
            ask_focus_escaped: false,
            last_ask_focus_line: None,
            last_ask_focus_viewport: None,
        }
    }
}

impl OutputViewState {
    /// 将完整历史底部归一化为唯一状态：贴尾、默认窗口预算、无待处理历史加载。
    fn normalize_latest_bottom(&mut self) {
        self.auto_scroll = true;
        self.render_line_limit = INITIAL_RENDER_LINES;
        self.pending_load_older = false;
    }

    fn history_load_batch_lines(&self) -> usize {
        self.last_visible_height
            .saturating_mul(HISTORY_LOAD_PERCENT)
            .saturating_add(99)
            .checked_div(100)
            .unwrap_or(usize::MAX)
            .max(MIN_HISTORY_LOAD_BATCH_LINES)
    }

    /// 相邻两屏至少衔接一行，即使翻页过程中出现吸顶标题也不会跳过正文。
    pub(crate) fn scroll_step(&self, requested: usize) -> usize {
        match self.last_visible_height {
            0 => requested, // 首帧前尚未测得视口高度。
            height => requested.min((height - 1).max(1)),
        }
    }

    pub(crate) fn show_scrollbar(&mut self) {
        self.scrollbar_until =
            Some(std::time::Instant::now() + super::constants::SCROLLBAR_DURATION);
    }

    pub(crate) fn expire_scrollbar(&mut self, now: std::time::Instant) -> bool {
        self.scrollbar_until
            .take_if(|deadline| now >= *deadline)
            .is_some()
    }

    /// 当前滚动快照下文档的可见物理行范围 `[start, end)`。
    pub fn visible_line_range(&self, total_lines: usize, visible_height: usize) -> (usize, usize) {
        if self.auto_scroll {
            (total_lines.saturating_sub(visible_height), total_lines)
        } else {
            let max_start = total_lines.saturating_sub(visible_height);
            let start = max_start.saturating_sub(self.scroll_offset).min(max_start);
            (start, (start + visible_height).min(total_lines))
        }
    }

    /// 请求在下一次同步时恢复问答活动行可见；焦点变化、输入、切题时调用。
    pub fn request_ask_focus_visible(&mut self) {
        // 翻到更早的窗口后，当前问题可能已不在渲染范围内。
        if self.history_window_tail_offset != 0 {
            self.scroll_to_bottom();
        }
        self.ask_focus_reveal_pending = true;
        self.ask_focus_escaped = false;
    }

    fn suppress_ask_focus_follow(&mut self) {
        self.ask_focus_reveal_pending = false;
        self.ask_focus_escaped = true;
    }

    /// 按文档最终物理行坐标把问答活动行带回可见正文区。
    ///
    /// - 手动翻页（`scroll_up` / `scroll_down` / `scroll_to_bottom`）会抑制自动跟随，
    ///   直到显式请求 `request_ask_focus_visible`、焦点行变化或视口 resize；
    /// - `sticky_rows_for_range(start, end, follow_tail)` 返回该范围顶部被吸顶标题占用的行数，
    ///   活动行不得落在吸顶行下；
    /// - 只在需要恢复可见时计算并调整 `scroll_offset` / `auto_scroll`，不改变历史窗口预算。
    pub fn sync_ask_focus_visibility<F>(
        &mut self,
        focus_line: Option<usize>,
        total_lines: usize,
        visible_height: usize,
        viewport: (usize, usize),
        mut sticky_rows_for_range: F,
    ) where
        F: FnMut(usize, usize, bool) -> usize,
    {
        let viewport_changed = self.last_ask_focus_viewport.replace(viewport) != Some(viewport);
        let focus_changed = focus_line != self.last_ask_focus_line;
        let pending = std::mem::take(&mut self.ask_focus_reveal_pending);
        let Some(focus_line) = focus_line else {
            self.last_ask_focus_line = None;
            self.ask_focus_escaped = false;
            return;
        };
        self.last_ask_focus_line = Some(focus_line);
        if viewport_changed {
            self.ask_focus_escaped = false;
        }
        if self.ask_focus_escaped
            || total_lines == 0
            || visible_height == 0
            || focus_line >= total_lines
            || !(pending || focus_changed || viewport_changed)
        {
            return;
        }

        let (current_start, current_end) = self.visible_line_range(total_lines, visible_height);
        let current_rows = current_end.saturating_sub(current_start);
        let sticky_rows = sticky_rows_for_range(current_start, current_end, self.auto_scroll)
            .min(current_rows.saturating_sub(1));
        let body_top = current_start.saturating_add(sticky_rows);
        if focus_line >= body_top && focus_line < current_end {
            return;
        }

        let max_start = total_lines.saturating_sub(visible_height);
        let target_start = if focus_line < body_top {
            let mut candidate = focus_line;
            for _ in 0..3 {
                let candidate_end = (candidate + visible_height).min(total_lines);
                let follow_tail = candidate == max_start;
                let rows = sticky_rows_for_range(candidate, candidate_end, follow_tail)
                    .min(candidate_end.saturating_sub(candidate).saturating_sub(1));
                if candidate + rows <= focus_line || candidate == 0 {
                    break;
                }
                candidate -= 1;
            }
            candidate
        } else {
            (focus_line + 1).saturating_sub(visible_height)
        };
        let target_offset = max_start.saturating_sub(target_start);
        self.scroll_offset = target_offset;
        self.auto_scroll = target_offset == 0 && self.history_window_tail_offset == 0;
    }

    /// 向上滚动指定行数。
    ///
    /// view_state 是滚动真相；不持有 document，故总行数由调用方传入。
    /// - `max_offset = total_lines - last_visible_height`（饱和减）；
    /// - `max_offset == 0`（内容不超过可见高度）时复位 offset=0 并恢复 auto_scroll；
    /// - 否则关闭 auto_scroll，并将 offset 钳制到 `max_offset`。
    pub fn scroll_up(&mut self, amount: usize, total_lines: usize) {
        self.suppress_ask_focus_follow();
        self.show_scrollbar();
        let before_offset = self.scroll_offset;
        let before_auto_scroll = self.auto_scroll;
        self.auto_scroll = false;
        let max_offset = total_lines.saturating_sub(self.last_visible_height);
        self.scroll_offset = self.scroll_offset.saturating_add(amount).min(max_offset);
        if max_offset == 0 {
            self.scroll_offset = 0;
            self.auto_scroll = true;
        }
        crate::tui::log_debug!(
            "tui.output.scroll_transition action=up amount={} total_lines={} visible_height={} max_offset={} before_offset={} after_offset={} before_auto_scroll={} after_auto_scroll={} render_limit={} source_total_lines={} tail_offset={}",
            amount,
            total_lines,
            self.last_visible_height,
            max_offset,
            before_offset,
            self.scroll_offset,
            before_auto_scroll,
            self.auto_scroll,
            self.render_line_limit,
            self.source_total_lines,
            self.history_window_tail_offset
        );
    }

    /// 向下滚动指定行数。
    ///
    /// 先消费当前历史窗口内的 `scroll_offset`；到达窗口底部后，若窗口仍偏离
    /// 最新历史，则按同一视口比例批量向最新方向滑动，并用新增的窗口尾部行数补偿
    /// `scroll_offset`，使视口连续跨窗。仅在最新窗口底部恢复 `auto_scroll`。
    /// 返回值表示历史窗口是否发生变化，调用方据此重建 document。
    pub fn scroll_down(&mut self, amount: usize) -> bool {
        self.suppress_ask_focus_follow();
        self.show_scrollbar();
        let before_offset = self.scroll_offset;
        let before_auto_scroll = self.auto_scroll;
        let before_limit = self.render_line_limit;
        let before_tail_offset = self.history_window_tail_offset;
        let mut remaining = amount;
        let within_window = remaining.min(self.scroll_offset);
        self.scroll_offset -= within_window;
        remaining -= within_window;

        let mut window_changed = false;
        while remaining > 0 && self.history_window_tail_offset > 0 {
            let shifted_lines = self
                .history_load_batch_lines()
                .min(self.history_window_tail_offset);
            self.history_window_tail_offset -= shifted_lines;
            self.scroll_offset = shifted_lines;
            window_changed = true;

            let across_window = remaining.min(self.scroll_offset);
            self.scroll_offset -= across_window;
            remaining -= across_window;
        }

        let reached_latest_bottom = self.scroll_offset == 0 && self.history_window_tail_offset == 0;
        if reached_latest_bottom {
            self.normalize_latest_bottom();
        } else {
            self.auto_scroll = false;
        }
        window_changed |= self.render_line_limit != before_limit;
        crate::tui::log_debug!(
            "tui.output.scroll_transition action=down amount={} remaining={} total_lines={} visible_height={} before_offset={} after_offset={} before_auto_scroll={} after_auto_scroll={} before_limit={} after_limit={} source_total_lines={} before_tail_offset={} after_tail_offset={} window_changed={}",
            amount,
            remaining,
            self.last_document_total_lines,
            self.last_visible_height,
            before_offset,
            self.scroll_offset,
            before_auto_scroll,
            self.auto_scroll,
            before_limit,
            self.render_line_limit,
            self.source_total_lines,
            before_tail_offset,
            self.history_window_tail_offset,
            window_changed
        );
        window_changed
    }

    /// 滚动到底部：offset 归零、恢复 auto_scroll，并恢复默认历史窗口预算。
    pub fn scroll_to_bottom(&mut self) {
        self.suppress_ask_focus_follow();
        let before_offset = self.scroll_offset;
        let before_auto_scroll = self.auto_scroll;
        let before_limit = self.render_line_limit;
        let before_tail_offset = self.history_window_tail_offset;
        self.scroll_offset = 0;
        self.history_window_tail_offset = 0;
        self.normalize_latest_bottom();
        crate::tui::log_debug!(
            "tui.output.scroll_transition action=bottom before_offset={} after_offset=0 before_auto_scroll={} after_auto_scroll=true before_limit={} after_limit={} source_total_lines={} before_tail_offset={} after_tail_offset=0",
            before_offset,
            before_auto_scroll,
            before_limit,
            self.render_line_limit,
            self.source_total_lines,
            before_tail_offset
        );
    }

    /// 滚动到当前已渲染文档顶部，并在仍有更早历史时请求一个批次。
    pub fn scroll_to_top(&mut self, total_lines: usize) -> bool {
        self.scroll_up(total_lines, total_lines);
        self.request_load_older_at_top()
    }

    /// 接近当前已渲染文档顶部时预加载一个更早历史批次。
    ///
    /// 阈值与单批加载量一致，使新增历史在用户到顶前准备好；窗口仍有超过
    /// 一个批次的可滚动内容时不重建 document。
    pub fn try_load_older_near_top(&mut self, total_lines: usize) -> bool {
        let max_offset = total_lines.saturating_sub(self.last_visible_height);
        let remaining_lines_above = max_offset.saturating_sub(self.scroll_offset);
        remaining_lines_above <= self.history_load_batch_lines() && self.request_load_older_at_top()
    }

    pub fn request_load_older_at_top(&mut self) -> bool {
        let before_limit = self.render_line_limit;
        let before_tail_offset = self.history_window_tail_offset;
        if self.source_total_lines == 0 {
            self.pending_load_older = true;
            crate::tui::log_debug!(
                "tui.history.request_older deferred source_total_lines=0 limit={} offset={} tail_offset={} pending_load_older=true",
                self.render_line_limit,
                self.scroll_offset,
                self.history_window_tail_offset
            );
            return false;
        }
        let expanded = if self.render_line_limit < MAX_RENDER_LINES {
            self.load_older_batch()
        } else {
            let max_tail_offset = self
                .source_total_lines
                .saturating_sub(self.render_line_limit);
            self.history_window_tail_offset = self
                .history_window_tail_offset
                .saturating_add(self.history_load_batch_lines())
                .min(max_tail_offset);
            self.history_window_tail_offset > before_tail_offset
        };
        if expanded {
            crate::tui::log_debug!(
                "tui.history.request_older source_total_lines={} expanded=true before_limit={} after_limit={} offset={} before_tail_offset={} after_tail_offset={} pending_load_older={}",
                self.source_total_lines,
                before_limit,
                self.render_line_limit,
                self.scroll_offset,
                before_tail_offset,
                self.history_window_tail_offset,
                self.pending_load_older
            );
        } else {
            crate::tui::log_trace!(
                "tui.history.request_older source_total_lines={} expanded=false limit={} offset={} tail_offset={} pending_load_older={}",
                self.source_total_lines,
                self.render_line_limit,
                self.scroll_offset,
                self.history_window_tail_offset,
                self.pending_load_older
            );
        }
        expanded
    }

    pub fn render_line_limit(&self) -> usize {
        self.render_line_limit
    }

    /// 在裁剪前观察完整源文档。用户已离开底部时，流式新增行同步扩大预算，
    /// 使已渲染窗口只在顶部增加历史批次、在底部增加实时输出，两者都可由 offset 补偿固定视口。
    pub fn observe_source_document(&mut self, source_total_lines: usize) {
        let growth = source_total_lines.saturating_sub(self.source_total_lines);
        if !self.auto_scroll && growth > 0 {
            self.render_line_limit = self
                .render_line_limit
                .saturating_add(growth)
                .min(MAX_RENDER_LINES);
        }
        self.source_total_lines = source_total_lines;
        self.render_line_limit = self
            .render_line_limit
            .min(source_total_lines.max(INITIAL_RENDER_LINES));
        if self.pending_load_older {
            self.pending_load_older = false;
            let expanded = self.load_older_batch();
            crate::tui::log_debug!(
                "tui.history.observe_source fulfilled_pending=true source_total_lines={} growth={} expanded={} limit={}",
                source_total_lines,
                growth,
                expanded,
                self.render_line_limit
            );
        }
    }

    fn load_older_batch(&mut self) -> bool {
        let next_limit = self
            .render_line_limit
            .saturating_add(self.history_load_batch_lines())
            .min(self.source_total_lines)
            .min(MAX_RENDER_LINES);
        if next_limit <= self.render_line_limit {
            return false;
        }
        self.render_line_limit = next_limit;
        true
    }

    /// 在历史窗口 document 重建完成后，立即将原可见首行锚定到相同屏幕位置。
    ///
    /// `anchor_line` 是同一语义行在新 document 中的逻辑行索引。同步更新
    /// `last_document_total_lines`，避免随后同帧的 metrics 同步重复补偿增长。
    pub fn pin_rebuilt_document_to_anchor(&mut self, total_lines: usize, anchor_line: usize) {
        let max_offset = total_lines.saturating_sub(self.last_visible_height);
        self.scroll_offset = max_offset.saturating_sub(anchor_line).min(max_offset);
        self.last_document_total_lines = total_lines;
        self.auto_scroll = false;
    }

    /// 同步 document 指标并维护滚动真相。
    ///
    /// 每帧渲染前由 App 根据 Output document 与 layout/live-status 投影调用：
    /// - `visible_height` 直接来自当前 layout，不经 OutputArea 反喂；
    /// - document 增长且 `auto_scroll=false` 时补偿 offset，保持视窗内容固定；
    /// - offset 钳制到当前最大可滚动范围；offset 归零时恢复贴尾。
    pub fn sync_document_metrics(&mut self, total_lines: usize, visible_height: usize) {
        let before_visible_height = self.last_visible_height;
        let before_total_lines = self.last_document_total_lines;
        let before_offset = self.scroll_offset;
        let before_auto_scroll = self.auto_scroll;
        self.last_visible_height = visible_height;
        let growth = if !self.auto_scroll {
            let growth = total_lines.saturating_sub(self.last_document_total_lines);
            self.scroll_offset = self.scroll_offset.saturating_add(growth);
            growth
        } else {
            0
        };
        self.last_document_total_lines = total_lines;

        let max_offset = total_lines.saturating_sub(self.last_visible_height);
        self.scroll_offset = self.scroll_offset.min(max_offset);
        if self.scroll_offset == 0 && self.history_window_tail_offset == 0 {
            self.auto_scroll = true;
        }
        if before_visible_height != self.last_visible_height
            || before_total_lines != self.last_document_total_lines
            || before_offset != self.scroll_offset
            || before_auto_scroll != self.auto_scroll
        {
            crate::tui::log_debug!(
                "tui.output.document_metrics before_total_lines={} after_total_lines={} before_visible_height={} after_visible_height={} growth={} max_offset={} before_offset={} after_offset={} before_auto_scroll={} after_auto_scroll={} render_limit={} source_total_lines={} tail_offset={}",
                before_total_lines,
                self.last_document_total_lines,
                before_visible_height,
                self.last_visible_height,
                growth,
                max_offset,
                before_offset,
                self.scroll_offset,
                before_auto_scroll,
                self.auto_scroll,
                self.render_line_limit,
                self.source_total_lines,
                self.history_window_tail_offset
            );
        }
    }

    /// 开始选区。锚点 `(line, col)` 由调用方据 render 期的 screen_line_map
    /// 折算屏幕坐标（含 gutter_cols 补偿）后传入。
    ///
    /// 等价于 widget `start_selection` 的状态更新部分：
    /// 置 `is_selecting=true`，start/end 同时落在锚点（空选区）。
    pub fn begin_selection(&mut self, line: usize, col: CharIdx) {
        self.cell_selection = None;
        self.selection_start = Some((line, col));
        self.selection_end = Some((line, col));
        self.is_selecting = true;
    }

    /// 拖拽更新选区终点。仅在 `is_selecting` 时生效（与 widget `update_selection` 等价）。
    /// 锚点 `(line, col)` 由调用方折算后传入。
    pub fn update_selection(&mut self, line: usize, col: CharIdx) {
        if !self.is_selecting {
            return;
        }
        self.selection_end = Some((line, col));
    }

    /// 历史窗口移动时同时重定位两个端点。任一端点已离开窗口就取消选区，避免误复制。
    pub(crate) fn remap_selection_lines(&mut self, resolve: impl Fn(usize) -> Option<usize>) {
        let (start, end) = if let Some(cells) = &mut self.cell_selection {
            (&mut cells.anchor.line, &mut cells.focus.line)
        } else if let (Some(start), Some(end)) =
            (&mut self.selection_start, &mut self.selection_end)
        {
            (&mut start.0, &mut end.0)
        } else {
            return;
        };
        if let (Some(first), Some(last)) = (resolve(*start), resolve(*end)) {
            *start = first;
            *end = last;
        } else {
            self.clear_selection();
        }
    }

    /// 结束选区拖拽：清 `is_selecting` 标志并返回归一化后的锚点对（供调用方取文本）。
    ///
    /// 与 widget `end_selection` 的差异：widget 取 plain 文本（依赖 render 期 document）
    /// 并随后清空 start/end；本方法只管状态机，保留锚点供调用方借 widget 取文本，
    /// 取完文本后由调用方调 `clear_selection` 清空。
    pub fn end_selection(&mut self) -> Option<(SelectionAnchor, SelectionAnchor)> {
        self.is_selecting = false;
        self.selection_range()
    }

    /// 清空选区：start/end 置空且 `is_selecting=false`（与 widget `clear_selection` 等价）。
    pub fn clear_selection(&mut self) {
        self.selection_start = None;
        self.selection_end = None;
        self.is_selecting = false;
        self.cell_selection = None;
    }

    /// 开始表格单元格选区：清字符选区，锚点与焦点同落在一个格。
    pub fn begin_cell_selection(&mut self, anchor: CellAnchor) {
        self.selection_start = None;
        self.selection_end = None;
        self.is_selecting = false;
        self.cell_selection = Some(CellSelection {
            anchor,
            focus: anchor,
        });
    }

    /// 拖拽更新单元格选区焦点；无单元格选区时忽略。
    pub fn update_cell_selection(&mut self, focus: CellAnchor) {
        if let Some(selection) = self.cell_selection.as_mut() {
            selection.focus = focus;
        }
    }

    /// 归一化后的单元格矩形 `(起点, 终点)`：行优先、同行比列，保证起点 ≤ 终点。
    pub fn cell_selection_range(&self) -> Option<(CellAnchor, CellAnchor)> {
        let selection = self.cell_selection?;
        let (start, end) = if (selection.anchor.line, selection.anchor.col)
            <= (selection.focus.line, selection.focus.col)
        {
            (selection.anchor, selection.focus)
        } else {
            (selection.focus, selection.anchor)
        };
        Some((start, end))
    }

    /// 是否处于单元格选区状态。
    pub fn is_cell_selecting(&self) -> bool {
        self.cell_selection.is_some()
    }

    /// 清空单元格选区。
    pub fn clear_cell_selection(&mut self) {
        self.cell_selection = None;
    }

    /// 整词选区。词边界 `[word_start, word_end)` 由调用方据行内容计算后传入
    /// （边界扫描依赖 render 期行文本，留在 widget `select_word`）。
    /// 与 widget 一致：置 `is_selecting=true` 且 start/end 落在同一逻辑行的词边界。
    pub fn select_word(&mut self, line: usize, word_start: CharIdx, word_end: CharIdx) {
        self.cell_selection = None;
        self.selection_start = Some((line, word_start));
        self.selection_end = Some((line, word_end));
        self.is_selecting = true;
    }

    /// 是否正在拖拽选区。
    pub fn is_selecting(&self) -> bool {
        self.is_selecting
    }

    /// 归一化后的选区锚点对 `(start, end)`，保证 `start <= end`（逻辑行优先、同行比 CharIdx）。
    ///
    /// 空选区（start==end）仍返回该对；调用方据需自行判定是否为空。
    /// 与 widget `get_selected_text` 的归一化分支等价。
    pub fn selection_range(&self) -> Option<(SelectionAnchor, SelectionAnchor)> {
        let start = self.selection_start?;
        let end = self.selection_end?;
        let (start_line, start_col) = start;
        let (end_line, end_col) = end;
        if start_line < end_line || (start_line == end_line && start_col <= end_col) {
            Some((start, end))
        } else {
            Some((end, start))
        }
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
