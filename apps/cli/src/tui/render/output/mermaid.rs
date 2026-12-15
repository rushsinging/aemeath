//! 文档实例内共享图表布局。只在后台线程执行 Merman，渲染路径只查缓存和登记请求。
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use merman::ascii::{
    AsciiLayoutProfile, AsciiOutputOutcome, AsciiRenderOptions, AsciiResourceLimitId,
    AsciiResourcePolicy, AsciiViewportPolicy, OverflowPolicy,
};
use merman::{AsciiRequest, OperationControl, ParseOptions, RenderOutput, RenderRequest, Renderer};
use unicode_width::UnicodeWidthStr;

use super::bounded_lru::BoundedLruMap;
use super::constants::{
    MERMAID_CACHE_CAPACITY, MERMAID_GRID_CELLS, MERMAID_LAYOUT_TIMEOUT, MERMAID_LAYOUT_WORK,
    MERMAID_OUTPUT_BYTES, MERMAID_QUEUE_CAPACITY, MERMAID_SOURCE_BYTES,
};

#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) struct MermaidJob {
    source: Arc<str>,
    width: u16,
}

impl MermaidJob {
    pub(crate) fn render(self) -> Option<String> {
        self.render_with_timeout(MERMAID_LAYOUT_TIMEOUT)
    }

    fn render_with_timeout(self, timeout: std::time::Duration) -> Option<String> {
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
            resources.apply_limit(limit, value).ok()?;
        }
        let width = usize::from(self.width);
        let mut options = AsciiRenderOptions::unicode();
        // 仅这些图种接受 Auto。其余图种使用各自的默认布局。
        if matches!(
            self.source.split_whitespace().next()?,
            "flowchart" | "graph" | "sequenceDiagram" | "swimlane"
        ) {
            options = options.with_layout_profile(AsciiLayoutProfile::Auto);
        }
        let request = RenderRequest::ascii(
            &self.source,
            OperationControl::new().with_deadline(timeout),
            AsciiRequest {
                options,
                resources,
                viewport: AsciiViewportPolicy::with_max_width(width)
                    .overflow(OverflowPolicy::Error),
                ..Default::default()
            },
        );
        let renderer = Renderer::new().with_parse_options(ParseOptions::strict());
        let RenderOutput::Ascii(Some(report)) = renderer.render(request).ok()? else {
            return None;
        };
        if report.outcome != AsciiOutputOutcome::Primary
            || report.text.trim().is_empty()
            || report
                .text
                .lines()
                .any(|line| line.width() > width || line.contains(char::is_control))
        {
            return None;
        }
        Some(report.text)
    }
}

struct PendingDiagram {
    job: MermaidJob,
    blocks: HashSet<String>,
}

pub(crate) struct MermaidLayouts {
    ready: BoundedLruMap<MermaidJob, Option<Arc<str>>>,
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
    pub(super) fn lookup(
        &mut self,
        block_id: &str,
        lines: &[&str],
        width: u16,
    ) -> Option<Arc<str>> {
        let bytes =
            lines.iter().map(|line| line.len()).sum::<usize>() + lines.len().saturating_sub(1);
        if width == 0 || bytes == 0 || bytes > MERMAID_SOURCE_BYTES {
            return None;
        }
        let job = MermaidJob {
            source: lines.join("\n").into(),
            width,
        };
        if let Some(result) = self.ready.get(&job) {
            return result.clone();
        }
        if let Some(pending) = self.pending.iter_mut().find(|item| item.job == job) {
            pending.blocks.insert(block_id.to_owned());
        } else if self.pending.len() < MERMAID_QUEUE_CAPACITY {
            self.pending.push_back(PendingDiagram {
                job,
                blocks: HashSet::from([block_id.to_owned()]),
            });
        }
        None
    }

    // 单个后台作业占据队首直至返回，期间新到的同图块仍能加入等待集合。
    pub(crate) fn next_job(&self) -> Option<MermaidJob> {
        self.pending.front().map(|item| item.job.clone())
    }

    pub(super) fn finish(&mut self, result: Option<String>) -> HashSet<String> {
        let Some(pending) = self.pending.pop_front() else {
            return HashSet::new();
        };
        self.ready.insert(pending.job, result.map(Arc::from));
        pending.blocks
    }
}

#[cfg(test)]
mod tests;
