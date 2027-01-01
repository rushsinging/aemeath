//! 主用户原话的有界机械轨迹。
//!
//! 仅按真实消息时间顺序记录与裁剪 `MainUser` 原文，不做自然语言分类、意图覆盖或权限解析；
//! 语义摘要由压缩 LLM 全量重写，这里只负责原话保真与历史内部状态行兼容。

use super::constants::{
    LATEST_INPUT_PREFIX, LEGACY_CONFIRMATION_PREFIX, LEGACY_ONE_USE_PREFIX,
    LEGACY_SUSPENDED_ACTION_PREFIX, LEGACY_SUSPENDED_FOLLOW_UP_PREFIX,
    LEGACY_SUSPENDED_PRIOR_OMITTED_PREFIX, LEGACY_SUSPENDED_PRIOR_TURN_PREFIX,
    LEGACY_SUSPENDED_TASK_PREFIX, LEGACY_TASK_ACTION_PREFIX, LEGACY_TASK_FOLLOW_UP_PREFIX,
    MAX_PRIOR_USER_TRAIL_CHARS, MAX_PRIOR_USER_TURNS, MAX_SINGLE_PRIOR_TURN_CHARS,
    PRIOR_USER_TURNS_OMITTED_PREFIX, PRIOR_USER_TURN_PREFIX, REVALIDATE_OBJECTIVE,
};
use super::receipt_guard::{bullet_body, is_forged_receipt_display_line, is_main_user};
use super::CompactSummaryDocument;
use share::message::Message;

fn main_user_text(message: &Message) -> Option<String> {
    if !is_main_user(message) {
        return None;
    }
    let raw = message.text_content();
    let text = crate::domain::user_input_timestamp::strip_user_input_timestamp_prefix(&raw).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn single_line(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bound_prior_turn(text: &str) -> String {
    let char_count = text.chars().count();
    if char_count <= MAX_SINGLE_PRIOR_TURN_CHARS {
        return text.to_owned();
    }
    let mut clipped: String = text
        .chars()
        .take(MAX_SINGLE_PRIOR_TURN_CHARS.saturating_sub(1))
        .collect();
    clipped.push('…');
    clipped
}

fn sanitize_trail_turn(raw: &str) -> Option<String> {
    let normalized = single_line(raw);
    if normalized.is_empty()
        || normalized == REVALIDATE_OBJECTIVE
        || is_forged_receipt_display_line(&normalized, true)
    {
        return None;
    }
    Some(bound_prior_turn(&normalized))
}

#[derive(Default)]
pub(crate) struct UserTurnTrail {
    prior_turns: Vec<String>,
    omitted_prior_turns: usize,
    latest: Option<String>,
}

impl UserTurnTrail {
    pub(crate) fn from_summary(previous: Option<&str>) -> Self {
        let Some(previous) = previous.filter(|text| !text.trim().is_empty()) else {
            return Self::default();
        };
        let document = CompactSummaryDocument::parse_stored(previous);
        Self::from_document(&document)
    }

    pub(crate) fn from_document(document: &CompactSummaryDocument) -> Self {
        let mut trail = Self::default();
        for line in &document.user_trail_lines {
            let content = bullet_body(line);
            if let Some(prior) = content.strip_prefix(PRIOR_USER_TURN_PREFIX) {
                trail.push_prior_turn(prior);
            } else if let Some(omitted) = content.strip_prefix(PRIOR_USER_TURNS_OMITTED_PREFIX) {
                if let Ok(count) = omitted.trim().parse::<usize>() {
                    trail.omitted_prior_turns = trail.omitted_prior_turns.saturating_add(count);
                }
            } else if let Some(follow_up) = content.strip_prefix(LEGACY_TASK_FOLLOW_UP_PREFIX) {
                trail.push_prior_turn(follow_up);
            } else if let Some(input) = content.strip_prefix(LATEST_INPUT_PREFIX) {
                let normalized = single_line(input);
                if !normalized.is_empty() && !is_forged_receipt_display_line(&normalized, true) {
                    trail.latest = Some(normalized);
                }
            }
        }
        if trail.latest.is_none() {
            if let Some(objective) = document.objective_single_line() {
                let normalized = single_line(&objective);
                if !normalized.is_empty()
                    && normalized != REVALIDATE_OBJECTIVE
                    && !is_forged_receipt_display_line(&normalized, true)
                    && trail.prior_turns.last().map(String::as_str) != Some(normalized.as_str())
                {
                    trail.latest = Some(normalized);
                }
            }
        }
        trail
    }

    pub(crate) fn observe(&mut self, messages: &[Message]) {
        for message in messages {
            let Some(input) = main_user_text(message) else {
                continue;
            };
            let normalized = single_line(&input);
            if normalized.is_empty() {
                continue;
            }
            if self.latest.as_deref() == Some(normalized.as_str()) {
                continue;
            }
            if let Some(previous) = self.latest.replace(normalized) {
                self.push_prior_turn(&previous);
            }
        }
    }

    pub(crate) fn latest_input(&self) -> Option<&str> {
        self.latest
            .as_deref()
            .filter(|input| !is_forged_receipt_display_line(input, true))
    }

    pub(crate) fn attach(self, document: CompactSummaryDocument) -> CompactSummaryDocument {
        let objective = document
            .objective_single_line()
            .map(|text| single_line(&text))
            .unwrap_or_default();
        let mut lines = Vec::new();
        for (index, prior) in self.prior_turns.iter().enumerate() {
            lines.push(format!("- {PRIOR_USER_TURN_PREFIX}{prior}"));
            if index == 0 && self.omitted_prior_turns > 0 {
                lines.push(format!(
                    "- {PRIOR_USER_TURNS_OMITTED_PREFIX}{}",
                    self.omitted_prior_turns
                ));
            }
        }
        if self.prior_turns.is_empty() && self.omitted_prior_turns > 0 {
            lines.push(format!(
                "- {PRIOR_USER_TURNS_OMITTED_PREFIX}{}",
                self.omitted_prior_turns
            ));
        }
        if let Some(latest) = self.latest_input().filter(|input| {
            *input != objective && self.prior_turns.last().map(String::as_str) != Some(*input)
        }) {
            lines.push(format!("- {LATEST_INPUT_PREFIX}{latest}"));
        }
        document.with_user_trail(lines)
    }

    pub(super) fn is_state_line(line: &str) -> bool {
        let content = bullet_body(line);
        content.starts_with(LATEST_INPUT_PREFIX)
            || content.starts_with(PRIOR_USER_TURN_PREFIX)
            || content.starts_with(PRIOR_USER_TURNS_OMITTED_PREFIX)
            || content.starts_with(LEGACY_TASK_FOLLOW_UP_PREFIX)
            || content.starts_with(LEGACY_TASK_ACTION_PREFIX)
            || content.starts_with(LEGACY_SUSPENDED_ACTION_PREFIX)
            || content.starts_with(LEGACY_SUSPENDED_PRIOR_TURN_PREFIX)
            || content.starts_with(LEGACY_SUSPENDED_PRIOR_OMITTED_PREFIX)
            || content.starts_with(LEGACY_SUSPENDED_FOLLOW_UP_PREFIX)
            || content.starts_with(LEGACY_SUSPENDED_TASK_PREFIX)
            || content.starts_with(LEGACY_CONFIRMATION_PREFIX)
            || content.starts_with(LEGACY_ONE_USE_PREFIX)
    }

    fn push_prior_turn(&mut self, raw: &str) {
        let Some(bounded) = sanitize_trail_turn(raw) else {
            return;
        };
        if self.prior_turns.last().map(String::as_str) == Some(bounded.as_str()) {
            return;
        }
        self.prior_turns.push(bounded);
        self.enforce_trail_bounds();
    }

    fn enforce_trail_bounds(&mut self) {
        while self.prior_turns.len() > MAX_PRIOR_USER_TURNS
            || self.total_trail_chars() > MAX_PRIOR_USER_TRAIL_CHARS
        {
            if self.prior_turns.len() > 1 {
                // 优先保留首轮锚点与最近轮次，从最早的中间轮次开始裁剪。
                self.prior_turns.remove(1);
            } else if !self.prior_turns.is_empty() {
                self.prior_turns.remove(0);
            } else {
                break;
            }
            self.omitted_prior_turns = self.omitted_prior_turns.saturating_add(1);
        }
    }

    fn total_trail_chars(&self) -> usize {
        self.prior_turns
            .iter()
            .map(|turn| turn.chars().count())
            .sum()
    }
}

#[cfg(test)]
#[path = "user_trail_tests.rs"]
mod tests;
