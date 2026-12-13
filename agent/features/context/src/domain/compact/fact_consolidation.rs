//! compact 事实状态收敛与摘要不变量修复（#2213）。
//!
//! 收敛只作用于事实层：同一 identity 取最新、丢弃 Ephemeral；
//! `Constraint` / `Persistent` 不参与覆盖，避免丢历史决策依据。

use std::collections::{HashMap, HashSet};

use super::constants::RESUME_ALIGNMENT_STOP_WORDS;
use super::continuation_checkpoint::ContinuationCheckpoint;
use super::structured_facts::{
    CompactFact, CompactFactDimension, CompactFactEntity, CompactFactKind, CompactFactLifecycle,
};

/// 收敛统计，供 compact 日志观测。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ConsolidationStats {
    pub input: usize,
    pub output: usize,
    pub dropped_ephemeral: usize,
    pub collapsed_by_identity: usize,
    pub conflicts: usize,
}

/// 收敛事实批次：按 identity 保留最新值，并丢弃 Ephemeral。
pub(crate) fn consolidate_facts(facts: Vec<CompactFact>) -> (Vec<CompactFact>, ConsolidationStats) {
    let input = facts.len();
    let mut stats = ConsolidationStats {
        input,
        ..Default::default()
    };
    let mut latest: HashMap<(CompactFactEntity, String, CompactFactDimension), usize> =
        HashMap::new();
    let mut kept = vec![true; facts.len()];
    for (index, fact) in facts.iter().enumerate() {
        let Some(identity) = fact.identity() else {
            continue;
        };
        match identity.lifecycle() {
            CompactFactLifecycle::Ephemeral => {
                kept[index] = false;
                stats.dropped_ephemeral += 1;
                continue;
            }
            // Persistent 是长期依据，不做同键覆盖。
            CompactFactLifecycle::Persistent => continue,
            CompactFactLifecycle::Dynamic
            | CompactFactLifecycle::TaskData
            | CompactFactLifecycle::Phase => {}
        }
        let (entity, key, dimension) = identity.group_key();
        let group = (entity, key.to_string(), dimension);
        match latest.get(&group).copied() {
            Some(previous) => {
                let same_text =
                    normalize_text(facts[previous].text()) == normalize_text(fact.text());
                if !same_text {
                    stats.conflicts += 1;
                }
                stats.collapsed_by_identity += 1;
                if fact.sequence() >= facts[previous].sequence() {
                    kept[previous] = false;
                    latest.insert(group, index);
                } else {
                    kept[index] = false;
                }
            }
            None => {
                latest.insert(group, index);
            }
        }
    }
    let output = facts
        .into_iter()
        .zip(kept)
        .filter_map(|(fact, keep)| keep.then_some(fact))
        .collect::<Vec<_>>();
    stats.output = output.len();
    (output, stats)
}

/// 对归一化后的 checkpoint 应用确定性不变量修复：
/// - 存在 Constraint 事实时，`Immutable Constraints` 不得为空；
/// - Resume Cursor 与 Current Objective 无实体交集时，用 Objective 覆盖。
pub(crate) fn apply_summary_invariants(
    checkpoint: ContinuationCheckpoint,
    facts: &[CompactFact],
) -> ContinuationCheckpoint {
    let mut wire = checkpoint.to_wire();
    let mut changed = false;
    if wire
        .immutable_constraints
        .iter()
        .all(|line| line.trim().is_empty())
    {
        let constraints = facts
            .iter()
            .filter(|fact| fact.kind() == CompactFactKind::Constraint)
            .map(|fact| fact.text().to_string())
            .collect::<Vec<_>>();
        if !constraints.is_empty() {
            wire.immutable_constraints = constraints;
            changed = true;
        }
    }
    if !next_action_aligns(&wire.resume_cursor.next_action, &wire.current_objective) {
        wire.resume_cursor.next_action =
            format!("Continue: {}", truncate_chars(&wire.current_objective, 240));
        changed = true;
    }
    if !changed {
        return checkpoint;
    }
    match ContinuationCheckpoint::try_from(wire) {
        Ok(updated) => updated,
        Err(_) => checkpoint,
    }
}

fn next_action_aligns(next_action: &str, objective: &str) -> bool {
    let next_refs = entity_refs(next_action);
    let objective_refs = entity_refs(objective);
    if !next_refs.is_empty() || !objective_refs.is_empty() {
        return !next_refs.is_disjoint(&objective_refs);
    }
    let next_keywords = keywords(next_action);
    let objective_keywords = keywords(objective);
    if next_keywords.is_empty() || objective_keywords.is_empty() {
        return true;
    }
    !next_keywords.is_disjoint(&objective_keywords)
}

fn entity_refs(text: &str) -> HashSet<String> {
    let chars = text.chars().collect::<Vec<_>>();
    let mut refs = HashSet::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '#' {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        let digits_start = index;
        while index < chars.len() && chars[index].is_ascii_digit() {
            index += 1;
        }
        if index > digits_start {
            let reference = chars
                .get(start..index)
                .map(|slice| slice.iter().collect::<String>())
                .unwrap_or_default();
            if !reference.is_empty() {
                refs.insert(reference);
            }
        }
    }
    refs
}

fn keywords(text: &str) -> HashSet<String> {
    let lowered = text.to_lowercase();
    let mut out = HashSet::new();
    for word in lowered.split(|ch: char| !ch.is_ascii_alphanumeric()) {
        if word.len() >= 4 && !RESUME_ALIGNMENT_STOP_WORDS.contains(&word) {
            out.insert(word.to_string());
        }
    }
    let chars = lowered.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index + 1 < chars.len() {
        if is_cjk(chars[index]) && is_cjk(chars[index + 1]) {
            let bigram = chars
                .get(index..index + 2)
                .map(|slice| slice.iter().collect::<String>())
                .unwrap_or_default();
            if !bigram.is_empty() {
                out.insert(bigram);
            }
        }
        index += 1;
    }
    out
}

fn is_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn normalize_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
#[path = "fact_consolidation_tests.rs"]
mod tests;
