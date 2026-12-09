//! thinking 回传与模板重复观测（#2214）。
//!
//! 只采集指标，不修改请求或响应内容：
//! - 请求侧：统计当前请求消息里历史 thinking 的字符占比；
//! - 响应侧：统计本步 thinking 中祈使词与无来源计数的命中次数。

use crate::application::constants::{THINKING_IMPERATIVE_WORDS, THINKING_PATTERN_TAIL_CHARS};
use share::message::{ContentBlock, Message};

/// 请求侧 thinking 回传统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ThinkingReplayStats {
    pub blocks: usize,
    pub thinking_chars: usize,
    pub text_chars: usize,
}

impl ThinkingReplayStats {
    /// thinking 占「文本 + thinking」可见字符的千分比；分母为 0 时返回 0。
    pub(crate) fn share_pm(&self) -> usize {
        let total = self.thinking_chars.saturating_add(self.text_chars);
        if total == 0 {
            return 0;
        }
        self.thinking_chars.saturating_mul(1_000) / total
    }
}

/// 统计一次请求消息中的 thinking 回传规模。
pub(crate) fn thinking_replay_stats(messages: &[Message]) -> ThinkingReplayStats {
    let mut stats = ThinkingReplayStats::default();
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::Text { text } => {
                    stats.text_chars = stats.text_chars.saturating_add(text.chars().count());
                }
                ContentBlock::Thinking { thinking, .. } => {
                    stats.blocks = stats.blocks.saturating_add(1);
                    stats.thinking_chars = stats
                        .thinking_chars
                        .saturating_add(thinking.chars().count());
                }
                _ => {}
            }
        }
    }
    stats
}

/// 单步 thinking 观测快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThinkingPatternSnapshot {
    pub chars: usize,
    pub imperative_hits: usize,
    pub synthetic_counter_hits: usize,
}

/// 响应侧 thinking 模板命中的累计器。
///
/// 保留上一增量末尾的少量字符，使跨 delta 边界的关键词/计数仍能被识别一次，
/// 且不会重复统计已经落在 `tail` 内的完整匹配。
#[derive(Debug, Default)]
pub(crate) struct ThinkingPatternCounter {
    chars: usize,
    imperative_hits: usize,
    synthetic_counter_hits: usize,
    tail: Vec<char>,
}

impl ThinkingPatternCounter {
    /// 观察一段 thinking 增量。
    pub(crate) fn observe(&mut self, delta: &str) {
        self.chars = self.chars.saturating_add(delta.chars().count());
        let boundary = self.tail.len();
        let mut combined = self.tail.clone();
        combined.extend(delta.chars());
        for word in THINKING_IMPERATIVE_WORDS {
            let needle: Vec<char> = word.chars().collect();
            self.imperative_hits = self
                .imperative_hits
                .saturating_add(matches_ending_after(&combined, &needle, boundary));
        }
        self.synthetic_counter_hits = self
            .synthetic_counter_hits
            .saturating_add(synthetic_counters_ending_after(&combined, boundary));
        let keep = combined.len().min(THINKING_PATTERN_TAIL_CHARS);
        self.tail = combined[combined.len() - keep..].to_vec();
    }

    /// 取出本步统计并清零，供日志输出。
    pub(crate) fn take(&mut self) -> ThinkingPatternSnapshot {
        let mut synthetic_counter_hits = self.synthetic_counter_hits;
        // 流式增量可能刚好截在数字中间；末尾未终止的 `>数字` 在收口时补计一次。
        if has_unterminated_counter(&self.tail) {
            synthetic_counter_hits = synthetic_counter_hits.saturating_add(1);
        }
        let snapshot = ThinkingPatternSnapshot {
            chars: self.chars,
            imperative_hits: self.imperative_hits,
            synthetic_counter_hits,
        };
        *self = Self::default();
        snapshot
    }
}

fn matches_ending_after(hay: &[char], needle: &[char], boundary: usize) -> usize {
    if needle.is_empty() || hay.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    for start in 0..=hay.len() - needle.len() {
        if hay[start..start + needle.len()] == needle[..] {
            let end = start + needle.len();
            if end > boundary {
                count += 1;
            }
        }
    }
    count
}

/// 统计 `>数字` 形式（无来源计数），且匹配结束位置落在增量区段内。
fn synthetic_counters_ending_after(hay: &[char], boundary: usize) -> usize {
    let mut count = 0;
    for start in 0..hay.len() {
        if hay[start] != '>' {
            continue;
        }
        let mut end = start + 1;
        while end < hay.len() && hay[end].is_ascii_digit() {
            end += 1;
        }
        // 数字延续到末尾时无法确认是否已完成，留到 take() 收口时补计。
        if end > start + 1 && end > boundary && end < hay.len() {
            count += 1;
        }
    }
    count
}

/// `tail` 是否以未终止的 `>数字` 结尾。
fn has_unterminated_counter(tail: &[char]) -> bool {
    let mut end = tail.len();
    let mut digits = 0;
    while end > 0 && tail[end - 1].is_ascii_digit() {
        end -= 1;
        digits += 1;
    }
    digits > 0 && end > 0 && tail[end - 1] == '>'
}

#[cfg(test)]
#[path = "thinking_observability_tests.rs"]
mod tests;
