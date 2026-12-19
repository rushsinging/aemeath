//! 文档实例内共享图表布局。只在后台线程执行 Merman，渲染路径只查缓存和登记请求。
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use merman::ascii::{
    AsciiError, AsciiLayoutProfile, AsciiOutputOutcome, AsciiResourceLimitId, AsciiResourcePolicy,
    AsciiViewportPolicy, OverflowPolicy,
};
use merman::{
    AsciiRequest, OperationControl, ParseOptions, RenderError, RenderOutput, RenderRequest,
    Renderer,
};
use ratatui::text::Line;

mod colors;

use super::bounded_lru::BoundedLruMap;
use super::constants::{
    MERMAID_CACHE_CAPACITY, MERMAID_GRID_CELLS, MERMAID_LAYOUT_TIMEOUT, MERMAID_LAYOUT_WORK,
    MERMAID_OUTPUT_BYTES, MERMAID_QUEUE_CAPACITY, MERMAID_SOURCE_BYTES,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MermaidFailure {
    Empty,
    Parse,
    Unsupported,
    TooLarge,
    LayoutLimit,
    RoutingExhausted,
    TimedOut,
    WidthOverflow,
    Unavailable,
}

impl MermaidFailure {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Empty => "Mermaid 无可显示图形（已保留源码）",
            Self::Parse => "Mermaid 语法无法解析（已保留源码）",
            Self::Unsupported => "当前图种暂不支持字符图（已保留源码）",
            Self::TooLarge => "Mermaid 图过大（已保留源码）",
            Self::LayoutLimit => "Mermaid 布局计算量达到上限（已保留源码）",
            Self::RoutingExhausted => "Mermaid 未找到可用的连线路径（已保留源码）",
            Self::TimedOut => "Mermaid 布局超时（已保留源码）",
            Self::WidthOverflow | Self::Unavailable => "Mermaid 无法生成可靠图形（已保留源码）",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MermaidOutput {
    pub lines: Vec<Line<'static>>,
    pub width: usize,
    pub adapted_direction: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(crate) enum MermaidLookup {
    Pending,
    Ready(Arc<MermaidOutput>),
    Failed(MermaidFailure),
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) struct MermaidJob {
    source: Arc<str>,
    width: u16,
}

enum LayoutAttempt {
    FitViewport,
    ScrollOriginal,
    ScrollAlternate,
}

impl MermaidJob {
    pub(crate) fn render(self) -> Result<MermaidOutput, MermaidFailure> {
        self.render_with_timeout(MERMAID_LAYOUT_TIMEOUT)
    }

    fn render_with_timeout(self, timeout: Duration) -> Result<MermaidOutput, MermaidFailure> {
        let started = Instant::now();
        let width = usize::from(self.width);
        let render = |source: &str, attempt| {
            render_candidate(source, width, attempt, remaining_timeout(started, timeout)?)
        };
        match render(&self.source, LayoutAttempt::FitViewport) {
            Ok(diagram) => return Ok(make_output(diagram, None)),
            Err(MermaidFailure::WidthOverflow) => {}
            Err(error @ (MermaidFailure::LayoutLimit | MermaidFailure::RoutingExhausted)) => {
                let (alternative, direction) =
                    alternate_flowchart_source(&self.source).ok_or(error)?;
                let diagram = render(&alternative, LayoutAttempt::ScrollAlternate)?;
                return Ok(make_output(diagram, Some(direction)));
            }
            Err(error) => return Err(error),
        }

        if let Some((alternative, direction)) = alternate_flowchart_source(&self.source) {
            match render(&alternative, LayoutAttempt::FitViewport) {
                Ok(diagram) => return Ok(make_output(diagram, Some(direction))),
                Err(
                    MermaidFailure::WidthOverflow
                    | MermaidFailure::LayoutLimit
                    | MermaidFailure::RoutingExhausted,
                ) => {}
                Err(error) => return Err(error),
            }
        }

        // 原方向已能成图，备用方向放不下或无法完成布局时仍可滚动原图。
        let diagram = render(&self.source, LayoutAttempt::ScrollOriginal)?;
        Ok(make_output(diagram, None))
    }
}

fn remaining_timeout(started: Instant, timeout: Duration) -> Result<Duration, MermaidFailure> {
    timeout
        .checked_sub(started.elapsed())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(MermaidFailure::TimedOut)
}

fn make_output(
    lines: Vec<Line<'static>>,
    adapted_direction: Option<&'static str>,
) -> MermaidOutput {
    let width = lines.iter().map(Line::width).max().unwrap_or(0);
    MermaidOutput {
        lines,
        width,
        adapted_direction,
    }
}

fn render_candidate(
    source: &str,
    width: usize,
    attempt: LayoutAttempt,
    timeout: Duration,
) -> Result<Vec<Line<'static>>, MermaidFailure> {
    let mut resources = AsciiResourcePolicy::default();
    for (limit, value) in [
        (AsciiResourceLimitId::MaxGridCells, MERMAID_GRID_CELLS),
        (AsciiResourceLimitId::MaxDocumentCells, MERMAID_GRID_CELLS),
        (
            AsciiResourceLimitId::MaxLayoutWorkUnits,
            MERMAID_LAYOUT_WORK,
        ),
        (AsciiResourceLimitId::MaxOutputBytes, MERMAID_OUTPUT_BYTES),
    ] {
        resources
            .apply_limit(limit, value)
            .map_err(|_| MermaidFailure::Unavailable)?;
    }
    let mut options = colors::options();
    let overflow = match attempt {
        LayoutAttempt::FitViewport => OverflowPolicy::Error,
        LayoutAttempt::ScrollOriginal | LayoutAttempt::ScrollAlternate => OverflowPolicy::Allow,
    };
    // 原方向无法成图时，避免为压缩备用方向再次耗尽预算。滚动原图仍保留紧凑间距。
    if !matches!(attempt, LayoutAttempt::ScrollAlternate)
        && matches!(
            source.split_whitespace().next(),
            Some("flowchart" | "graph" | "sequenceDiagram" | "swimlane")
        )
    {
        options = options.with_layout_profile(AsciiLayoutProfile::Auto);
    }
    let request = RenderRequest::ascii(
        source,
        OperationControl::new().with_deadline(timeout),
        AsciiRequest {
            options,
            resources,
            viewport: AsciiViewportPolicy::with_max_width(width).overflow(overflow),
            ..Default::default()
        },
    );
    let renderer = Renderer::new().with_parse_options(ParseOptions::strict());
    let report = match renderer.render(request) {
        Ok(RenderOutput::Ascii(Some(report))) => report,
        Ok(_) => return Err(MermaidFailure::Empty),
        Err(error) => return Err(classify_error(error)),
    };
    let text = report.text;
    if !matches!(
        report.outcome,
        AsciiOutputOutcome::Primary | AsciiOutputOutcome::WideAllowed
    ) || text.trim().is_empty()
    {
        return Err(MermaidFailure::Unavailable);
    }
    let lines = text
        .lines()
        .map(colors::decode)
        .collect::<Result<Vec<_>, _>>()?;
    if overflow == OverflowPolicy::Error && lines.iter().any(|line| line.width() > width) {
        return Err(MermaidFailure::WidthOverflow);
    }
    Ok(lines)
}

fn classify_error(error: RenderError) -> MermaidFailure {
    match error {
        RenderError::Ascii(
            AsciiError::WidthOverflow { .. } | AsciiError::PrimaryViewportOverflow { .. },
        ) => MermaidFailure::WidthOverflow,
        RenderError::Ascii(AsciiError::RoutingSearchExhausted { .. }) => {
            MermaidFailure::RoutingExhausted
        }
        RenderError::Ascii(AsciiError::UnsupportedDiagram { .. }) => MermaidFailure::Unsupported,
        RenderError::Ascii(AsciiError::UnsupportedFeature { .. }) => MermaidFailure::Unsupported,
        RenderError::Ascii(AsciiError::ResourceLimitExceeded(error)) => match error.limit {
            AsciiResourceLimitId::MaxLayoutWorkUnits => MermaidFailure::LayoutLimit,
            _ => MermaidFailure::TooLarge,
        },
        RenderError::Ascii(AsciiError::Cancelled(error))
            if error.reason.as_str() == "deadline_exceeded" =>
        {
            MermaidFailure::TimedOut
        }
        RenderError::Cancelled(error) if error.reason.as_str() == "deadline_exceeded" => {
            MermaidFailure::TimedOut
        }
        RenderError::ResourceLimitExceeded(error) if error.id.contains("layout_work") => {
            MermaidFailure::LayoutLimit
        }
        RenderError::ResourceLimitExceeded(_) => MermaidFailure::TooLarge,
        RenderError::Parse(_) => MermaidFailure::Parse,
        RenderError::NoDiagram => MermaidFailure::Empty,
        _ => MermaidFailure::Unavailable,
    }
}

fn alternate_flowchart_source(source: &str) -> Option<(String, &'static str)> {
    let mut replaced = String::with_capacity(source.len() + 2);
    let mut selected = None;
    for segment in source.split_inclusive('\n') {
        if selected.is_some() {
            replaced.push_str(segment);
            continue;
        }
        let (line, newline) = if let Some(line) = segment.strip_suffix("\r\n") {
            (line, "\r\n")
        } else if let Some(line) = segment.strip_suffix('\n') {
            (line, "\n")
        } else if let Some(line) = segment.strip_suffix('\r') {
            (line, "\r")
        } else {
            (segment, "")
        };
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            replaced.push_str(segment);
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let keyword = parts.next()?;
        if keyword != "flowchart" && keyword != "graph" {
            return None;
        }
        let direction = parts.next()?.trim_end_matches(';');
        let fallback = match direction {
            "TB" | "TD" => "LR",
            "BT" => "RL",
            "LR" => "TB",
            "RL" => "BT",
            _ => return None,
        };
        replaced.push_str(&line.replacen(direction, fallback, 1));
        replaced.push_str(newline);
        selected = Some(fallback);
    }
    selected.map(|direction| (replaced, direction))
}

struct PendingDiagram {
    job: MermaidJob,
    blocks: HashSet<String>,
}

pub(crate) struct MermaidLayouts {
    ready: BoundedLruMap<MermaidJob, Result<Arc<MermaidOutput>, MermaidFailure>>,
    pending: VecDeque<PendingDiagram>,
}

impl Default for MermaidLayouts {
    fn default() -> Self {
        Self {
            ready: BoundedLruMap::with_capacity(MERMAID_CACHE_CAPACITY),
            pending: VecDeque::new(),
        }
    }
}

impl MermaidLayouts {
    pub(super) fn lookup(&mut self, block_id: &str, lines: &[&str], width: u16) -> MermaidLookup {
        let bytes =
            lines.iter().map(|line| line.len()).sum::<usize>() + lines.len().saturating_sub(1);
        if width == 0 {
            return MermaidLookup::Failed(MermaidFailure::Unavailable);
        }
        if bytes == 0 {
            return MermaidLookup::Failed(MermaidFailure::Empty);
        }
        if bytes > MERMAID_SOURCE_BYTES {
            return MermaidLookup::Failed(MermaidFailure::TooLarge);
        }
        let job = MermaidJob {
            source: lines.join("\n").into(),
            width,
        };
        if let Some(result) = self.ready.get(&job) {
            return match result.clone() {
                Ok(output) => MermaidLookup::Ready(output),
                Err(failure) => MermaidLookup::Failed(failure),
            };
        }
        if let Some(pending) = self.pending.iter_mut().find(|item| item.job == job) {
            pending.blocks.insert(block_id.to_owned());
        } else if self.pending.len() < MERMAID_QUEUE_CAPACITY {
            self.pending.push_back(PendingDiagram {
                job,
                blocks: HashSet::from([block_id.to_owned()]),
            });
        }
        MermaidLookup::Pending
    }

    // 单个后台作业占据队首直至返回，期间新到的同图块仍能加入等待集合。
    pub(crate) fn next_job(&self) -> Option<MermaidJob> {
        self.pending.front().map(|item| item.job.clone())
    }

    pub(super) fn finish(
        &mut self,
        result: Result<MermaidOutput, MermaidFailure>,
    ) -> HashSet<String> {
        let Some(pending) = self.pending.pop_front() else {
            return HashSet::new();
        };
        self.ready.insert(pending.job, result.map(Arc::new));
        pending.blocks
    }
}

#[cfg(test)]
mod tests;
