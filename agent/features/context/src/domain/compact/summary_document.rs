//! 单阶段 Markdown 压缩摘要文档与纯机械附块编解码。
//!
//! 权责划分：
//! - LLM 独占 5 段 Markdown 叙事正文（`narrative`），每次压缩全量重写；
//! - Rust 独占机械附块：`## Resume Cursor`（用户原话轨迹 + 防篡改工具回执）
//!   与 `## Current Task State`（非权威任务快照 companion），在送入下轮 LLM
//!   前机械剥离，并负责确定性预算收敛与旧盘面快照向后兼容。

use super::constants::{
    HISTORICAL_CONTEXT_FRAMING, LATEST_INPUT_PREFIX, LEGACY_CONFIRMATION_PREFIX,
    LEGACY_ONE_USE_PREFIX, LEGACY_TASK_FOLLOW_UPS_HEADER, LEGACY_TASK_FOLLOW_UP_PREFIX,
    LEGACY_TASK_STATE_HEADING, NARRATIVE_TRIM_PRIORITY, PRIOR_USER_TURNS_HEADER,
    PRIOR_USER_TURNS_OMITTED_PREFIX, PRIOR_USER_TURN_PREFIX, RESUME_CURSOR_HEADING,
    REVALIDATE_OBJECTIVE, TASK_STATE_HEADING,
};
use super::llm_error::CompactLlmError;
use super::receipt_guard::{
    bullet_body, is_forged_receipt_display_line, single_objective, unwrap_legacy_constraint_text,
};
use super::tool_history;
use super::{ToolHistory, UserTurnTrail};
use crate::domain::token_budget::estimate_tokens;
use share::string_idx::slice_head;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CompactSummaryDocument {
    pub(crate) narrative: String,
    pub(crate) user_trail_lines: Vec<String>,
    pub(crate) tool_receipt_lines: Vec<String>,
    pub(crate) task_companion: Option<String>,
}

impl CompactSummaryDocument {
    /// 从 LLM 叙事正文或本地降级正文构造文档，自动剥离代码围栏、伪造回执与幻觉机械段。
    pub(crate) fn from_narrative(raw: &str) -> Self {
        let stripped = strip_outer_code_fence(raw);
        let (without_companion, _) = split_summary_and_task_state(stripped);
        let narrative = sanitize_narrative_sections(without_companion);
        Self {
            narrative,
            user_trail_lines: Vec::new(),
            tool_receipt_lines: Vec::new(),
            task_companion: None,
        }
    }

    /// 校验 LLM 返回的 Markdown 叙事摘要：必须非空且包含 `## Current Objective`。
    pub(crate) fn validate_llm_narrative(raw: &str) -> Result<String, CompactLlmError> {
        let doc = Self::from_narrative(raw);
        let trimmed = doc.narrative.trim();
        if trimmed.is_empty() {
            return Err(CompactLlmError::EmptyResponse);
        }
        if !trimmed
            .lines()
            .any(|line| line.trim() == "## Current Objective")
        {
            return Err(CompactLlmError::InvalidSummary(
                "compact Markdown 缺少 ## Current Objective 段落".to_owned(),
            ));
        }
        Ok(doc.narrative)
    }

    /// 解析已落盘的摘要文本（兼容新 5 段格式、旧 9 分区快照与历史纯文本）。
    pub(crate) fn parse_stored(raw: &str) -> Self {
        let (body_part, task_companion) = split_summary_and_task_state(raw);
        let body_part = strip_framing_prefix(body_part);
        let sections = split_markdown_sections(body_part);

        let mut narrative_sections = Vec::new();
        let mut user_trail_lines = Vec::new();
        let mut tool_receipt_lines = Vec::new();

        for (heading, lines) in sections {
            if heading.as_deref() == Some(RESUME_CURSOR_HEADING) {
                for line in lines {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if tool_history::is_record(trimmed) {
                        tool_receipt_lines.push(normalize_bullet(trimmed));
                    } else if is_trail_state_line(trimmed) {
                        user_trail_lines.push(normalize_bullet(trimmed));
                    }
                }
            } else {
                let cleaned = clean_section_lines(heading.as_deref(), lines);
                narrative_sections.push((heading, cleaned));
            }
        }

        Self {
            narrative: join_markdown_sections(&narrative_sections),
            user_trail_lines,
            tool_receipt_lines,
            task_companion: task_companion
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        }
    }

    pub(crate) fn with_user_trail(mut self, trail_lines: Vec<String>) -> Self {
        self.user_trail_lines = trail_lines;
        self
    }

    pub(crate) fn with_tool_history(mut self, history: &ToolHistory) -> Self {
        self.tool_receipt_lines = history.lines().collect();
        self
    }

    pub(crate) fn with_task_companion(mut self, companion: Option<String>) -> Self {
        self.task_companion = companion
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        self
    }

    pub(crate) fn objective_single_line(&self) -> Option<String> {
        let mut inside = false;
        let lines = self.narrative.lines().filter(|line| {
            if line.starts_with("## ") {
                inside = line.trim() == "## Current Objective";
                false
            } else {
                inside
            }
        });
        single_objective(lines).map(|line| bullet_body(line).to_owned())
    }

    /// 供下轮 LLM `<previous_summary>` 使用的纯叙事正文：
    /// 剥离机械附块与 Task Companion、解包历史 `user-constraint-v1`，并收敛到指定 token 预算。
    pub(crate) fn narrative_for_llm(&self, budget: usize) -> String {
        let mut sections = split_markdown_sections(&self.narrative);
        for (heading, lines) in &mut sections {
            if heading.as_deref() == Some("## Immutable Constraints") {
                *heading = Some("## User Constraints & Decisions".to_owned());
                *lines = lines
                    .iter()
                    .filter_map(|line| {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            return None;
                        }
                        if let Some(text) = unwrap_legacy_constraint_text(trimmed) {
                            Some(format!("- {text}"))
                        } else {
                            Some(line.clone())
                        }
                    })
                    .collect();
            }
        }
        let mut text = join_markdown_sections(&sections);
        if budget > 0 && estimate_tokens(&text) > budget {
            let mut bounded = Self {
                narrative: text,
                user_trail_lines: Vec::new(),
                tool_receipt_lines: Vec::new(),
                task_companion: None,
            };
            bounded.fit_within_budget(budget);
            text = bounded.narrative;
        }
        text
    }

    /// 渲染供持久化存储的完整文本。
    pub(crate) fn render_stored(&self) -> String {
        let mut output = self.narrative.trim().to_owned();
        if !self.user_trail_lines.is_empty() || !self.tool_receipt_lines.is_empty() {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            output.push_str(RESUME_CURSOR_HEADING);
            for line in &self.user_trail_lines {
                output.push('\n');
                output.push_str(line);
            }
            for line in &self.tool_receipt_lines {
                output.push('\n');
                output.push_str(line);
            }
        }
        if let Some(companion) = self.task_companion.as_deref() {
            if !companion.is_empty() {
                output.push_str(TASK_STATE_HEADING);
                output.push_str(companion);
            }
        }
        output
    }

    /// 将完整文档确定性收敛到 `budget` tokens 以内，永不失败。
    /// 返回 `true` 表示原样已在预算内；`false` 表示执行了本地裁剪。
    pub(crate) fn fit_within_budget(&mut self, budget: usize) -> bool {
        if estimate_tokens(&self.render_stored()) <= budget {
            return true;
        }

        // 1. 先按低优先级顺序裁剪叙事段（优先保留 Current Objective 与小体积 Task Companion）。
        let mut sections = split_markdown_sections(&self.narrative);
        for target_heading in NARRATIVE_TRIM_PRIORITY {
            if estimate_tokens(&self.render_stored()) <= budget {
                return false;
            }
            if let Some(section_index) = sections
                .iter()
                .position(|(heading, _)| heading.as_deref() == Some(*target_heading))
            {
                while !sections[section_index].1.is_empty()
                    && estimate_tokens(&self.render_stored()) > budget
                {
                    sections[section_index].1.pop();
                    self.narrative = join_markdown_sections(&sections);
                }
            }
        }

        // 2. 仍超预算时移除非权威 Task Companion。
        if estimate_tokens(&self.render_stored()) > budget
            && self.task_companion.take().is_some()
            && estimate_tokens(&self.render_stored()) <= budget
        {
            return false;
        }

        // 3. 仍超预算时先裁旧 Prior user turn，最后才移除全部原话轨迹。
        while estimate_tokens(&self.render_stored()) > budget {
            if let Some(index) = self
                .user_trail_lines
                .iter()
                .rposition(|line| bullet_body(line).starts_with(PRIOR_USER_TURN_PREFIX))
            {
                self.user_trail_lines.remove(index);
            } else if !self.user_trail_lines.is_empty() {
                self.user_trail_lines.pop();
            } else {
                break;
            }
        }

        // 4. 极端紧张预算下先缩短超长单行（保留约束/目标前缀），再逐段裁剪与硬截断，确保严格收敛。
        if estimate_tokens(&self.render_stored()) > budget {
            for section_index in (0..sections.len()).rev() {
                while !sections[section_index].1.is_empty()
                    && estimate_tokens(&self.render_stored()) > budget
                {
                    if sections[section_index].1.len() > 1 {
                        sections[section_index].1.pop();
                    } else {
                        let line = &mut sections[section_index].1[0];
                        if line.len() <= 24 {
                            sections[section_index].1.pop();
                        } else {
                            let next_len = line.len() * 3 / 4;
                            let clipped = slice_head(line, next_len).trim_end();
                            *line = format!("{clipped}…");
                        }
                    }
                    self.narrative = join_markdown_sections(&sections);
                }
            }
        }
        while estimate_tokens(&self.render_stored()) > budget && !self.narrative.is_empty() {
            let next_len = self.narrative.len() * 3 / 4;
            self.narrative = slice_head(&self.narrative, next_len).trim_end().to_owned();
        }
        while estimate_tokens(&self.render_stored()) > budget && !self.tool_receipt_lines.is_empty()
        {
            self.tool_receipt_lines.remove(0);
        }
        false
    }
}

/// 多块 Reduce 调用失败时的本地按段合并：把按时间排序的分块 5 段叙事归并为
/// 单份 5 段 Markdown，避免重复标题与 `---` 拼接伪影。
pub(crate) fn merge_chunk_narratives_by_section(chunk_narratives: &[String]) -> String {
    let mut constraints = Vec::new();
    let mut seen_constraints = std::collections::HashSet::new();
    let mut chunk_objectives: Vec<Vec<String>> = Vec::new();
    let mut evidence = Vec::new();
    let mut seen_evidence = std::collections::HashSet::new();
    let mut risks = Vec::new();
    let mut seen_risks = std::collections::HashSet::new();
    let mut latest_status: Vec<String> = Vec::new();

    for raw_chunk in chunk_narratives {
        let cleaned = CompactSummaryDocument::from_narrative(raw_chunk).narrative;
        for (heading, lines) in split_markdown_sections(&cleaned) {
            match heading.as_deref() {
                Some("## User Constraints & Decisions") => {
                    for line in lines {
                        push_unique_bullet(&mut constraints, &mut seen_constraints, &line);
                    }
                }
                Some("## Current Objective") => {
                    let objective_lines = lines
                        .into_iter()
                        .filter(|line| !is_placeholder_bullet(line))
                        .map(|line| normalize_bullet(&line))
                        .collect::<Vec<_>>();
                    if !objective_lines.is_empty() {
                        chunk_objectives.push(objective_lines);
                    }
                }
                Some("## Completed Work & Evidence") => {
                    for line in lines {
                        push_unique_bullet(&mut evidence, &mut seen_evidence, &line);
                    }
                }
                Some("## Open Decisions / Risks") => {
                    for line in lines {
                        push_unique_bullet(&mut risks, &mut seen_risks, &line);
                    }
                }
                Some("## Continuation Status") => {
                    let status_lines = lines
                        .into_iter()
                        .filter(|line| !is_placeholder_bullet(line))
                        .map(|line| normalize_bullet(&line))
                        .collect::<Vec<_>>();
                    if !status_lines.is_empty() {
                        latest_status = status_lines;
                    }
                }
                _ => {
                    for line in lines {
                        push_unique_bullet(&mut evidence, &mut seen_evidence, &line);
                    }
                }
            }
        }
    }

    let active_objective = chunk_objectives
        .pop()
        .unwrap_or_else(|| vec![format!("- {REVALIDATE_OBJECTIVE}")]);
    let active_objective_joined = active_objective.join("\n");
    for earlier_objective in chunk_objectives {
        for line in earlier_objective {
            let body = bullet_body(&line).trim();
            if !body.is_empty() && !active_objective_joined.contains(body) {
                let note = format!("- Earlier chunk objective: {body}");
                push_unique_bullet(&mut evidence, &mut seen_evidence, &note);
            }
        }
    }

    if constraints.is_empty() {
        constraints.push("- None.".to_owned());
    }
    if evidence.is_empty() {
        evidence.push("- None.".to_owned());
    }
    if risks.is_empty() {
        risks.push("- None.".to_owned());
    }
    if latest_status.is_empty() {
        latest_status
            .push("- Continue — multi-chunk reduce fell back to local section merge.".to_owned());
    }

    let sections = vec![
        (
            Some("## User Constraints & Decisions".to_owned()),
            constraints,
        ),
        (Some("## Current Objective".to_owned()), active_objective),
        (Some("## Completed Work & Evidence".to_owned()), evidence),
        (Some("## Open Decisions / Risks".to_owned()), risks),
        (Some("## Continuation Status".to_owned()), latest_status),
    ];
    join_markdown_sections(&sections)
}

fn is_placeholder_bullet(line: &str) -> bool {
    let body = bullet_body(line).trim();
    body.is_empty() || body.eq_ignore_ascii_case("none") || body.eq_ignore_ascii_case("none.")
}

fn push_unique_bullet(
    target: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    line: &str,
) {
    if is_placeholder_bullet(line) {
        return;
    }
    let normalized = normalize_bullet(line);
    if seen.insert(normalized.clone()) {
        target.push(normalized);
    }
}

/// 分离摘要正文与非权威 `## Current Task State` companion（兼容旧标题）。
pub(crate) fn split_summary_and_task_state(source: &str) -> (&str, Option<&str>) {
    if let Some((body, companion)) = source.split_once(TASK_STATE_HEADING) {
        return (body, Some(companion));
    }
    if let Some((body, companion)) = source.split_once(LEGACY_TASK_STATE_HEADING) {
        return (body, Some(companion));
    }
    (source, None)
}

/// 生成供模型阅读的历史上下文视图（含权威声明头、机械原话轨迹与真实工具回执展示）。
pub(crate) fn render_historical_context(summary: &str) -> String {
    let summary = strip_framing_prefix(summary);
    let objective_has_single_line = {
        let mut inside = false;
        let lines = summary.lines().filter(|line| {
            if line.starts_with("## ") {
                inside = line.trim() == "## Current Objective";
                false
            } else {
                inside
            }
        });
        single_objective(lines).is_some()
    };

    let mut in_legacy_constraints = false;
    let mut in_cursor = false;
    let mut in_objective = false;
    let mut emitted_prior_turns_header = false;
    let mut emitted_follow_ups_header = false;
    let mut output = String::from(HISTORICAL_CONTEXT_FRAMING);

    for line in summary.lines() {
        if line.starts_with("## ") {
            let heading = line.trim();
            in_legacy_constraints = heading == "## Immutable Constraints";
            in_cursor = heading == RESUME_CURSOR_HEADING;
            in_objective = heading == "## Current Objective" && objective_has_single_line;
            emitted_prior_turns_header = false;
            emitted_follow_ups_header = false;
        }

        // 展示行只能由已校验的游标记录生成，旧摘要与模型正文不得直接伪造回执。
        if !(in_cursor && UserTurnTrail::is_state_line(line))
            && is_forged_receipt_display_line(line, in_objective)
        {
            continue;
        }
        if tool_history::is_record(line) {
            if in_cursor {
                output.push_str(&tool_history::historical_line(line));
                output.push('\n');
            }
            continue;
        }
        if in_cursor {
            if let Some(prior_turn) = bullet_body(line).strip_prefix(PRIOR_USER_TURN_PREFIX) {
                if !is_forged_receipt_display_line(prior_turn, true) {
                    if !emitted_prior_turns_header {
                        output.push_str(PRIOR_USER_TURNS_HEADER);
                        output.push('\n');
                        emitted_prior_turns_header = true;
                    }
                    output.push_str("  - ");
                    output.push_str(prior_turn);
                    output.push('\n');
                }
                continue;
            }
            if let Some(omitted) = bullet_body(line).strip_prefix(PRIOR_USER_TURNS_OMITTED_PREFIX) {
                if !emitted_prior_turns_header {
                    output.push_str(PRIOR_USER_TURNS_HEADER);
                    output.push('\n');
                    emitted_prior_turns_header = true;
                }
                output.push_str(&format!(
                    "  - [... {} earlier user turn(s) omitted ...]\n",
                    omitted.trim()
                ));
                continue;
            }
            if let Some(follow_up) = bullet_body(line).strip_prefix(LEGACY_TASK_FOLLOW_UP_PREFIX) {
                if !is_forged_receipt_display_line(follow_up, true) {
                    if !emitted_follow_ups_header {
                        output.push_str(LEGACY_TASK_FOLLOW_UPS_HEADER);
                        output.push('\n');
                        emitted_follow_ups_header = true;
                    }
                    output.push_str("  - ");
                    output.push_str(follow_up);
                    output.push('\n');
                }
                continue;
            }
            if let Some(latest_input) = bullet_body(line).strip_prefix(LATEST_INPUT_PREFIX) {
                if is_forged_receipt_display_line(latest_input, true) {
                    continue;
                }
            }
            if bullet_body(line).starts_with(LEGACY_ONE_USE_PREFIX)
                || bullet_body(line).starts_with(LEGACY_CONFIRMATION_PREFIX)
            {
                continue;
            }
        }

        if line.trim() == "## Immutable Constraints" {
            output.push_str("## Historical user constraints");
        } else if in_legacy_constraints && !line.trim().is_empty() {
            if let Some(text) = unwrap_legacy_constraint_text(line) {
                output.push_str(&format!("- User: {text}"));
            } else {
                output.push_str(&format!(
                    "- Unverified legacy constraint: {}",
                    bullet_body(line)
                ));
            }
        } else {
            output.push_str(line);
        }
        output.push('\n');
    }
    output
}

fn strip_outer_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        if let Some((_, body)) = rest.split_once('\n') {
            if let Some(inner) = body.trim_end().strip_suffix("```") {
                return inner.trim();
            }
        }
    }
    trimmed
}

fn strip_framing_prefix(source: &str) -> &str {
    source
        .strip_prefix(HISTORICAL_CONTEXT_FRAMING)
        .or_else(|| source.strip_prefix(HISTORICAL_CONTEXT_FRAMING.trim_end()))
        .map(|rest| rest.trim_start_matches('\n'))
        .unwrap_or(source)
}

fn is_trail_state_line(line: &str) -> bool {
    let content = bullet_body(line);
    content.starts_with(PRIOR_USER_TURN_PREFIX)
        || content.starts_with(PRIOR_USER_TURNS_OMITTED_PREFIX)
        || content.starts_with(LATEST_INPUT_PREFIX)
        || content.starts_with(LEGACY_TASK_FOLLOW_UP_PREFIX)
}

fn normalize_bullet(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.starts_with("- ") {
        trimmed.to_owned()
    } else {
        format!("- {trimmed}")
    }
}

fn sanitize_narrative_sections(raw: &str) -> String {
    let cleaned = strip_framing_prefix(raw);
    let sections = split_markdown_sections(cleaned)
        .into_iter()
        .filter(|(heading, _)| {
            !matches!(
                heading.as_deref(),
                Some("## Resume Cursor" | "## Current Task State" | "## Current TaskData State")
            )
        })
        .map(|(heading, lines)| {
            let filtered = clean_section_lines(heading.as_deref(), lines);
            (heading, filtered)
        })
        .collect::<Vec<_>>();
    join_markdown_sections(&sections)
}

fn clean_section_lines(heading: Option<&str>, lines: Vec<String>) -> Vec<String> {
    let is_objective = heading == Some("## Current Objective");
    let objective_single =
        is_objective && single_objective(lines.iter().map(String::as_str)).is_some();
    lines
        .into_iter()
        .filter(|line| {
            !tool_history::is_record(line)
                && !is_forged_receipt_display_line(line, objective_single)
        })
        .collect()
}

fn split_markdown_sections(source: &str) -> Vec<(Option<String>, Vec<String>)> {
    let mut sections: Vec<(Option<String>, Vec<String>)> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_lines: Vec<String> = Vec::new();

    for line in source.lines() {
        if line.starts_with("## ") {
            if current_heading.is_some() || current_lines.iter().any(|item| !item.trim().is_empty())
            {
                trim_trailing_blank_lines(&mut current_lines);
                sections.push((current_heading.take(), std::mem::take(&mut current_lines)));
            }
            current_heading = Some(line.trim().to_owned());
        } else {
            current_lines.push(line.to_owned());
        }
    }
    if current_heading.is_some() || current_lines.iter().any(|item| !item.trim().is_empty()) {
        trim_trailing_blank_lines(&mut current_lines);
        sections.push((current_heading, current_lines));
    }
    sections
}

fn trim_trailing_blank_lines(lines: &mut Vec<String>) {
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
}

fn join_markdown_sections(sections: &[(Option<String>, Vec<String>)]) -> String {
    let mut blocks = Vec::new();
    for (heading, lines) in sections {
        let mut block = String::new();
        if let Some(title) = heading {
            block.push_str(title);
        }
        for line in lines {
            if !block.is_empty() {
                block.push('\n');
            }
            block.push_str(line);
        }
        let trimmed = block.trim_end();
        if !trimmed.is_empty() {
            blocks.push(trimmed.to_owned());
        }
    }
    blocks.join("\n\n")
}

#[cfg(test)]
#[path = "summary_document_tests.rs"]
mod tests;
