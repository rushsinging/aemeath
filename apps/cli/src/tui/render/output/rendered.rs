//! 输出区渲染产物的值类型：显示 spans 与逻辑 plain 分离。
//!
//! 不变式：每个 `RenderedLine` 的 `plain` 等于其 `spans` 可见文本拼接
//! （见 primitives / blocks 各组件单测断言）。

use std::ops::Range;
use std::rc::Rc;

use ratatui::style::Style;
use ratatui::text::Span;

use crate::tui::view_model::display_text::normalize_display_control_chars;

/// 渲染管线的渲染上下文。
///
/// 携带文本列宽、Markdown 间距和可选的文档图表布局缓存。
/// TODO(theme): 引入运行时主题后加 `theme` 字段并把 theme_version 纳入 CacheKey。
///
/// 渲染上下文（按 block 传递）。
///
/// **#329 语义约定**：`text_width` 是 **block 文本可用宽度**（已扣除组合期注入的 gutter），
/// 不是输出文档外层宽度。`document_renderer::render_node` 必须用
/// `gutter::effective_block_width(outer_width, depth)` 转换后再塞进 ctx。
/// block 内部用 `ctx.text_width` 做 wrap，wrap 后 line 加回 gutter 总可见宽 ≤ outer。
///
/// `gutter_cols` 仅做尾部空白填充，已在 `apply_gutter_with_frame` 阶段处理，
/// 不影响 wrap 宽度。
#[derive(Clone, Copy)]
pub struct RenderCtx<'a> {
    pub text_width: u16,
    pub markdown_spacing: crate::tui::render::output::spacing::MarkdownSpacingPolicy,
    pub(super) diagrams: Option<&'a std::cell::RefCell<super::mermaid::MermaidLayouts>>,
}

impl RenderCtx<'_> {
    #[cfg(test)]
    pub const fn for_width(text_width: u16) -> Self {
        Self {
            text_width,
            diagrams: None,
            markdown_spacing: crate::tui::render::output::spacing::MarkdownSpacingPolicy::normal(),
        }
    }
}

/// 行内 link 的位置与 URL，用于 Cmd+Click 打开。
/// `col_start` / `col_end` 是 **plain 文本**中的字符偏移（与 `RenderedLine::plain` 对齐）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinkSpan {
    pub col_start: usize,
    pub col_end: usize,
    pub url: String,
}

impl LinkSpan {
    /// 将原文区间内可见的部分平移到物理行的内容起点。
    pub(super) fn project(&self, from: usize, to: usize, offset: usize) -> Option<Self> {
        let start = self.col_start.max(from);
        let end = self.col_end.min(to);
        (start < end).then(|| Self {
            col_start: offset + (start - from),
            col_end: offset + (end - from),
            url: self.url.clone(),
        })
    }
}

/// 只在 viewport 绘制阶段解析的行级动画；不进入 `plain`，不改变选择/复制语义。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineAnimation {
    /// 运行中工具首行 gutter 在实心/空心圆之间切换。
    RunningToolMarker,
}

/// 表格单元格在该物理行 plain 中的字符区间（半开区间，已去掉左右 padding）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellSpan {
    pub start: usize,
    pub end: usize,
}

/// 表格物理行 → 源表格数据行 + 各列字符区间的归属。
///
/// 表格渲染会把一个数据行按列宽折成多个物理行，复制时需把这些物理行重新拼回同一格；
/// 列区间只有渲染期知道（padding 与分隔符布局），因此随 `RenderedLine` 一起携带，
/// 选区侧不再反解析 `│`。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableRowRef {
    /// 块内表格实例序号（同一消息可有多个 markdown 表格，各自数据行号都从 0 起）。
    pub table: usize,
    /// 表格内数据行序号（不含分隔行，表头为 0）。
    pub data_row: usize,
    /// 按列序排列的单元格字符区间（与 `plain` 同坐标系）。
    pub cells: Vec<CellSpan>,
}

/// 一行渲染产物。`spans` 用于显示（含 markdown/语法/theme 色），
/// `plain` 是逻辑纯文本（选中/复制用）。
///
/// `gutter_cols` 记录前导 gutter 占用的显示列 / span 字符数（gutter 不进 plain）。
/// 选区高亮与点击列→plain 字符映射据此补偿（gutter 是 chrome，不参与选中/复制）。
///
/// `links` 记录行内 link 的位置与 URL，用于 Cmd+Click 打开。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RenderedLine {
    pub spans: Vec<Span<'static>>,
    pub plain: String,
    /// 行级 base style（对应 ratatui `Line::style`）。span 未显式设置的属性会继承此值。
    pub style: Style,
    /// 前导 gutter 的显示列数（亦即 spans 首部 gutter 字符数）。无 gutter 时为 0。
    pub gutter_cols: usize,
    /// 整条可见行的填充样式。由最终 buffer render 负责填满行宽，不进入 plain。
    pub fill_style: Option<Style>,
    /// 行内 link 的 (col_start, col_end, url) 列表（偏移与 plain 对齐）。
    pub links: Vec<LinkSpan>,
    /// 仅在可视行绘制时按当前 frame 应用的动画元数据。
    pub animation: Option<LineAnimation>,
    /// 表格数据行归属；非表格数据行（含分隔行）为 None。
    pub table_row: Option<TableRowRef>,
    /// 当前行是上一源码行的软折行，跨行复制时无须插入换行符。
    pub source_continuation: bool,
    /// 超宽 Mermaid 的展示元数据；普通行保持 None。
    pub diagram_display: Option<DiagramDisplay>,
    /// 问答活动行（当前选项或文本光标所在物理行）；其余行保持 false。
    pub ask_focus: bool,
}

/// 图表行的完整显示宽度及动态提示，供视口按列水平滚动，不改变底层源码与复制文本。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagramDisplay {
    Graph {
        width: usize,
    },
    Hint {
        width: usize,
        adapted_direction: Option<&'static str>,
    },
}

/// 把 spans 中的控制字符归一化（issue #1670）；含控制字符的 span 被替换为归一化副本，
/// 干净 span 保持原对象。wrap 入口与 RenderedLine 构造共用（DRY）。
pub(crate) fn normalize_span_texts(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|span| {
            let normalized = normalize_display_control_chars(span.content.as_ref());
            if normalized == span.content.as_ref() {
                span
            } else {
                Span::styled(normalized, span.style)
            }
        })
        .collect()
}

impl RenderedLine {
    /// 从 spans 构造，`plain` 由 spans 可见文本拼接得到。
    pub fn new(spans: Vec<Span<'static>>) -> Self {
        let spans = normalize_span_texts(spans);
        let plain = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        Self {
            spans,
            plain,
            style: Style::default(),
            gutter_cols: 0,
            fill_style: None,
            links: Vec::new(),
            animation: None,
            table_row: None,
            source_continuation: false,
            diagram_display: None,
            ask_focus: false,
        }
    }

    /// 构造一条空渲染行。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 从纯文本构造渲染行。
    #[cfg(test)]
    pub fn from_plain(text: impl Into<String>) -> Self {
        let plain = normalize_display_control_chars(&text.into());
        Self {
            spans: vec![Span::raw(plain.clone())],
            plain,
            style: Style::default(),
            gutter_cols: 0,
            fill_style: None,
            links: Vec::new(),
            animation: None,
            table_row: None,
            source_continuation: false,
            diagram_display: None,
            ask_focus: false,
        }
    }

    /// 显式提供 plain（用于 markdown 等显示文本 ≠ 逻辑文本的场景）。
    pub fn with_plain(spans: Vec<Span<'static>>, plain: String) -> Self {
        let spans = normalize_span_texts(spans);
        let plain = normalize_display_control_chars(&plain);
        Self {
            spans,
            plain,
            style: Style::default(),
            gutter_cols: 0,
            fill_style: None,
            links: Vec::new(),
            animation: None,
            table_row: None,
            source_continuation: false,
            diagram_display: None,
            ask_focus: false,
        }
    }

    /// 显式提供 plain 和 links（用于 markdown link Cmd+Click）。
    pub fn with_plain_and_links(
        spans: Vec<Span<'static>>,
        plain: String,
        links: Vec<LinkSpan>,
    ) -> Self {
        let spans = normalize_span_texts(spans);
        let plain = normalize_display_control_chars(&plain);
        Self {
            spans,
            plain,
            style: Style::default(),
            gutter_cols: 0,
            fill_style: None,
            links,
            animation: None,
            table_row: None,
            source_continuation: false,
            diagram_display: None,
            ask_focus: false,
        }
    }

    /// 设置行级 base style（span 未显式设置的属性会继承此值）。
    pub fn with_style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// 设置整行填充样式。
    pub fn with_fill_style(mut self, style: Style) -> Self {
        self.fill_style = Some(style);
        self
    }

    /// 标记该物理行所属的表格数据行及各行内单元格区间（渲染期唯一生产点）。
    pub fn with_table_row_ref(mut self, table_row: TableRowRef) -> Self {
        self.table_row = Some(table_row);
        self
    }

    /// 测试夹具：按 `plain` 的 `│` 分隔与两侧 padding 推导单元格区间。
    ///
    /// 仅用于构造测试行（产品侧区间由渲染期产出，不再解析文本）。
    #[cfg(test)]
    pub fn with_table_row_fixture(mut self, data_row: usize) -> Self {
        self.table_row = Some(TableRowRef {
            table: 0,
            data_row,
            cells: crate::tui::render::output::rendered::table_cell_spans_for_test(&self.plain),
        });
        self
    }

    /// 原地设置整行填充样式。
    pub fn set_fill_style(&mut self, style: Style) {
        self.fill_style = Some(style);
    }

    /// 标记 Mermaid 图行或提示行的完整宽度，供水平视口使用，不改变 plain。
    pub fn with_diagram_display(mut self, display: DiagramDisplay) -> Self {
        self.diagram_display = Some(display);
        self
    }

    /// 标记该物理行为问答活动行，供视口跟随恢复可见。
    pub fn with_ask_focus(mut self, ask_focus: bool) -> Self {
        self.ask_focus = ask_focus;
        self
    }
}

/// 测试夹具：按 `│` 切分 plain 并去掉两侧 padding，得到各列字符区间。
#[cfg(test)]
pub(crate) fn table_cell_spans_for_test(plain: &str) -> Vec<CellSpan> {
    let mut spans = Vec::new();
    let mut char_start = 0usize;
    for segment in plain.split('│') {
        let chars: Vec<char> = segment.chars().collect();
        let leading = chars.iter().take_while(|c| **c == ' ').count();
        let trailing = chars.iter().rev().take_while(|c| **c == ' ').count();
        let content_len = chars.len().saturating_sub(leading + trailing);
        let start = char_start + leading;
        spans.push(CellSpan {
            start,
            end: start + content_len,
        });
        char_start += chars.len() + 1;
    }
    spans
}

/// 一个 block 的渲染产物（多行）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RenderedBlock {
    pub block_id: String,
    pub lines: Rc<Vec<RenderedLine>>,
}

impl RenderedBlock {
    /// 为 block 内所有行设置统一填充样式。
    pub fn with_line_fill_style(mut self, style: Style) -> Self {
        for line in Rc::make_mut(&mut self.lines) {
            line.set_fill_style(style);
        }
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RenderedLineAnchor {
    block_id: String,
    line_offset: usize,
}

/// 整个输出文档的渲染产物（按 block 顺序）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RenderedDocument {
    pub blocks: Vec<RenderedBlock>,
    /// 每个 root group 的 block 数；为空时兼容旧构造方式，每个 block 视为独立 group。
    pub root_group_block_counts: Vec<usize>,
    /// 每个 block 结束后的累计逻辑行数。与 `blocks` 同长度，用于二分定位逻辑行。
    pub(crate) block_line_ends: Vec<usize>,
}

pub struct RenderedLinesInRange<'a> {
    document: &'a RenderedDocument,
    next_index: usize,
    end: usize,
    block_index: usize,
    line_index: usize,
}

impl<'a> Iterator for RenderedLinesInRange<'a> {
    type Item = (usize, &'a RenderedLine);

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_index >= self.end {
            return None;
        }
        while self.block_index < self.document.blocks.len() {
            let block = &self.document.blocks[self.block_index];
            if let Some(line) = block.lines.get(self.line_index) {
                let index = self.next_index;
                self.next_index += 1;
                self.line_index += 1;
                return Some((index, line));
            }
            self.block_index += 1;
            self.line_index = 0;
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end.saturating_sub(self.next_index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for RenderedLinesInRange<'_> {}

impl RenderedDocument {
    #[cfg(test)]
    pub fn new(blocks: Vec<RenderedBlock>) -> Self {
        let block_line_ends = block_line_ends(&blocks);
        Self {
            blocks,
            root_group_block_counts: Vec::new(),
            block_line_ends,
        }
    }

    pub fn with_root_groups(groups: Vec<Vec<RenderedBlock>>) -> Self {
        let root_group_block_counts = groups.iter().map(Vec::len).collect();
        let blocks = groups.into_iter().flatten().collect::<Vec<_>>();
        let block_line_ends = block_line_ends(&blocks);
        Self {
            blocks,
            root_group_block_counts,
            block_line_ends,
        }
    }

    pub fn total_lines(&self) -> usize {
        self.block_line_ends.last().copied().unwrap_or(0)
    }

    #[cfg(test)]
    pub fn iter_lines(&self) -> impl Iterator<Item = &RenderedLine> {
        self.blocks.iter().flat_map(|block| block.lines.iter())
    }

    /// 按文档逻辑行索引查询单行。通过 block 累计行结束索引二分定位，
    /// 不展平或复制整份文档。
    pub fn line_at(&self, index: usize) -> Option<&RenderedLine> {
        let block_index = self.block_line_ends.partition_point(|end| *end <= index);
        let block = self.blocks.get(block_index)?;
        let block_start = block_index
            .checked_sub(1)
            .and_then(|previous| self.block_line_ends.get(previous))
            .copied()
            .unwrap_or(0);
        block.lines.get(index - block_start)
    }

    pub(crate) fn line_anchor_at(&self, index: usize) -> Option<RenderedLineAnchor> {
        let (block_index, line_offset) = self.locate_line(index)?;
        Some(RenderedLineAnchor {
            block_id: self.blocks.get(block_index)?.block_id.clone(),
            line_offset,
        })
    }

    pub(crate) fn stable_line_anchor_in_range(
        &self,
        range: Range<usize>,
    ) -> Option<(RenderedLineAnchor, usize)> {
        let end = range.end.min(self.total_lines());
        for index in range.start.min(end)..end {
            let anchor = self.line_anchor_at(index)?;
            if anchor.block_id != "_folded_hint" {
                return Some((anchor, index.saturating_sub(range.start)));
            }
        }
        None
    }

    pub(crate) fn line_index_for_anchor(&self, anchor: &RenderedLineAnchor) -> Option<usize> {
        let block_index = self
            .blocks
            .iter()
            .position(|block| block.block_id == anchor.block_id)?;
        let block = self.blocks.get(block_index)?;
        if anchor.line_offset >= block.lines.len() {
            return None;
        }
        let block_start = block_index
            .checked_sub(1)
            .and_then(|previous| self.block_line_ends.get(previous))
            .copied()
            .unwrap_or(0);
        Some(block_start.saturating_add(anchor.line_offset))
    }

    /// 迭代逻辑行范围。每次单行查询通过累计行索引二分定位，
    /// 只访问请求区间，不展平完整文档。
    pub fn lines_in_range(&self, range: Range<usize>) -> RenderedLinesInRange<'_> {
        let end = range.end.min(self.total_lines());
        let start = range.start.min(end);
        let (block_index, line_index) = self.locate_line(start).unwrap_or((self.blocks.len(), 0));
        RenderedLinesInRange {
            document: self,
            next_index: start,
            end,
            block_index,
            line_index,
        }
    }

    /// 最后一个问答活动行的文档物理行索引；从尾部反向查找，命中当前交互时无需扫描历史。
    pub fn last_ask_focus_line(&self) -> Option<usize> {
        let mut block_end = self.total_lines();
        for block in self.blocks.iter().rev() {
            let block_start = block_end.saturating_sub(block.lines.len());
            if let Some(line_offset) = block.lines.iter().rposition(|line| line.ask_focus) {
                return Some(block_start + line_offset);
            }
            block_end = block_start;
        }
        None
    }

    fn locate_line(&self, index: usize) -> Option<(usize, usize)> {
        let block_index = self.block_line_ends.partition_point(|end| *end <= index);
        let block = self.blocks.get(block_index)?;
        let block_start = block_index
            .checked_sub(1)
            .and_then(|previous| self.block_line_ends.get(previous))
            .copied()
            .unwrap_or(0);
        if index.saturating_sub(block_start) < block.lines.len() {
            Some((block_index, index - block_start))
        } else {
            None
        }
    }

    pub(crate) fn rebuild_line_index(&mut self) {
        self.block_line_ends = block_line_ends(&self.blocks);
    }

    #[cfg(test)]
    pub fn root_group_block_counts(&self) -> Vec<usize> {
        if self.root_group_block_counts.is_empty() {
            vec![1; self.blocks.len()]
        } else {
            self.root_group_block_counts.clone()
        }
    }
}

fn block_line_ends(blocks: &[RenderedBlock]) -> Vec<usize> {
    let mut total = 0usize;
    blocks
        .iter()
        .map(|block| {
            total = total.saturating_add(block.lines.len());
            total
        })
        .collect()
}

#[cfg(test)]
#[path = "rendered_tests.rs"]
mod tests;
