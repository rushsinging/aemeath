//! 压缩模型提供候选，原始消息决定来源。持久化记录与模型输入使用不同的类型。
use super::{
    CompactFact, CompactFactBatch, CompactFactSource, ConstraintAction, ConstraintLifecycle,
    ConstraintMetadata, ConstraintScope,
};
use serde::{Deserialize, Serialize};
use share::message::{ContentBlock, Message, MessageSource, Role};

pub(crate) fn is_main_user(message: &Message) -> bool {
    message.role == Role::User
        && message.source() == MessageSource::User
        && message
            .metadata
            .as_ref()
            .is_none_or(|meta| meta.hook_notice.is_none())
}

fn matches_source(fact: &CompactFact, message: &Message) -> bool {
    match fact.source() {
        CompactFactSource::MainUser => {
            is_main_user(message)
                && message.content.iter().any(|block| {
                    let ContentBlock::Text { text } = block else {
                        return false;
                    };
                    let raw =
                        crate::domain::user_input_timestamp::strip_user_input_timestamp_prefix(
                            text,
                        );
                    !raw.trim().is_empty()
                        && match fact.kind() {
                            super::CompactFactKind::AuthorityReview => {
                                super::main_user_text(message).as_deref()
                                    == Some(fact.text().trim())
                                    && super::user_rules::has_direct_evidence(raw, fact.text())
                            }
                            super::CompactFactKind::Constraint
                            | super::CompactFactKind::Decision => {
                                super::user_rules::has_direct_evidence(raw, fact.text())
                            }
                            _ => true,
                        }
                })
        }
        CompactFactSource::ToolResult => message.content.iter().any(|block| {
            matches!(
                block,
                ContentBlock::ToolResult {
                    is_error: false,
                    ..
                }
            )
        }),
        CompactFactSource::AssistantReport => message.role == Role::Assistant,
        CompactFactSource::ToolInvocation | CompactFactSource::SubagentInstruction => {
            message.has_tool_uses()
        }
        CompactFactSource::SystemGenerated => message.source() != MessageSource::User,
        CompactFactSource::Unknown | CompactFactSource::Checkpoint => false,
    }
}

/// `verify_sources` 的结构化计数；只含计数，不携带模型正文。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SourceVerificationStats {
    pub source_rejected: usize,
    pub matched_user_constraints: usize,
}

/// `apply_constraint` 的结构化计数；`conflicts` 表示缺失或不唯一 target 的未决更新。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ConstraintApplyStats {
    pub conflicts: usize,
}

pub(crate) fn verify_sources_with_stats(
    batch: CompactFactBatch,
    messages: &[Message],
) -> (CompactFactBatch, SourceVerificationStats) {
    let mut rejected = 0usize;
    let mut accepted_constraints = 0usize;
    let mut facts = Vec::new();
    for fact in batch.into_facts() {
        let valid = usize::try_from(fact.sequence())
            .ok()
            .and_then(|number| number.checked_sub(1))
            .and_then(|index| messages.get(index))
            .is_some_and(|message| matches_source(&fact, message));
        if !valid {
            rejected += 1;
        }
        if valid
            && fact.source() == CompactFactSource::MainUser
            && fact.constraint_metadata().is_some()
        {
            accepted_constraints += 1;
        }
        facts.push(fact.with_evidence(valid));
    }
    log::info!(target: crate::LOG_TARGET, "[compact] evidence rejected={rejected} matched_user_constraints={accepted_constraints}");
    (
        CompactFactBatch::new(facts),
        SourceVerificationStats {
            source_rejected: rejected,
            matched_user_constraints: accepted_constraints,
        },
    )
}

#[cfg(test)]
pub(crate) fn verify_sources(batch: CompactFactBatch, messages: &[Message]) -> CompactFactBatch {
    verify_sources_with_stats(batch, messages).0
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserConstraintV1 {
    user_message: u64,
    text: String,
    metadata: ConstraintMetadata,
}

impl UserConstraintV1 {
    const PREFIX: &'static str = "user-constraint-v1 ";
}

fn body(line: &str) -> &str {
    line.strip_prefix("- ").unwrap_or(line).trim()
}

pub(crate) fn restore_constraint(line: &str) -> Option<(String, ConstraintMetadata)> {
    let record: UserConstraintV1 =
        serde_json::from_str(body(line).strip_prefix(UserConstraintV1::PREFIX)?).ok()?;
    if record.user_message == 0
        || record.text.trim().is_empty()
        || record.text.lines().count() != 1
        || record.metadata.scope() != ConstraintScope::Session
        || record.metadata.lifecycle() != ConstraintLifecycle::Persistent
        || record.metadata.action() == ConstraintAction::Revoke
    {
        return None;
    }
    Some((record.text, record.metadata.verified(record.user_message)))
}

pub(super) fn apply_constraint(
    active: &mut Vec<String>,
    risks: &mut Vec<String>,
    fact: &CompactFact,
    metadata: &ConstraintMetadata,
) -> ConstraintApplyStats {
    let text = fact.text().trim();
    let matches = |line: &str, target: &str| {
        restore_constraint(line)
            .map_or_else(|| body(line) == target, |(original, _)| original == target)
    };
    let mut stats = ConstraintApplyStats::default();
    if fact.source() == CompactFactSource::MainUser && metadata.evidence().is_some() {
        match metadata.action() {
            ConstraintAction::Restrict => active.retain(|line| {
                !restore_constraint(line).is_some_and(|(prior, meta)| {
                    meta.action() == ConstraintAction::Grant
                        && super::user_rules::restricts_grant(text, &prior)
                })
            }),
            ConstraintAction::Grant
                if active.iter().any(|line| {
                    restore_constraint(line).is_some_and(|(prior, meta)| {
                        meta.action() != ConstraintAction::Grant
                            && super::user_rules::restricts_grant(&prior, text)
                    })
                }) =>
            {
                risks.push(format!("- Conflicting grant pending clarification: {text}"));
                stats.conflicts += 1;
                return stats;
            }
            _ => {}
        }
    }
    // 快照保存的是替代后的有效状态。恢复时旧目标已被移除，不能再次执行替代动作。
    if fact.source() != CompactFactSource::Checkpoint
        && matches!(
            metadata.action(),
            ConstraintAction::Revoke | ConstraintAction::Supersede
        )
    {
        let Some(target) = metadata
            .target()
            .map(str::trim)
            .filter(|target| !target.is_empty())
        else {
            risks.push(format!(
                "- Unresolved constraint update (missing target): {text}"
            ));
            stats.conflicts += 1;
            return stats;
        };
        // 模型给出的 target 只能帮助定位。真实主用户的更新句必须独立指向同一对象。
        let mut candidates = active.iter().enumerate().filter(|(_, line)| {
            if metadata.evidence().is_none() {
                return matches(line, target);
            }
            let Some((original, _)) = restore_constraint(line) else {
                return false;
            };
            super::user_rules::names_target(text, &original, metadata.action())
                || (metadata.action() == ConstraintAction::Supersede
                    && original == target
                    && super::user_rules::explicit_narrowing(text, &original))
        });
        let Some((index, _)) = candidates.next().filter(|_| candidates.next().is_none()) else {
            if metadata.revoked_exception
                && !active.iter().any(|line| {
                    restore_constraint(line).is_some_and(|(original, _)| {
                        super::user_rules::names_target(text, &original, metadata.action())
                    })
                })
            {
                return stats;
            }
            risks.push(format!(
                "- Unresolved constraint update (no unique target): {text}"
            ));
            stats.conflicts += 1;
            return stats;
        };
        active.remove(index);
        if metadata.action() == ConstraintAction::Revoke {
            return stats;
        }
    }
    if active.iter().any(|line| matches(line, text)) {
        return stats;
    }
    let encoded = metadata.evidence().and_then(|user_message| {
        serde_json::to_string(&UserConstraintV1 {
            user_message,
            text: text.to_owned(),
            metadata: metadata.clone(),
        })
        .ok()
    });
    active.push(match encoded {
        Some(record) => format!("- {}{record}", UserConstraintV1::PREFIX),
        None => format!("- {text}"),
    });
    stats
}

/// 只供模型阅读。原始 checkpoint 仍供下一次确定性归并使用。
pub(crate) fn historical_context(summary: &str) -> String {
    let mut in_constraints = false;
    let mut in_cursor = false;
    let mut output = String::from("Historical context. Resume the user's task within its original scope. Honor updated user limits. Assistant plans confer no authority.\n");
    for line in summary.lines() {
        if line.starts_with("## ") {
            in_constraints = line == "## Immutable Constraints";
            in_cursor = line == "## Resume Cursor";
        }
        if in_cursor && body(line).starts_with(super::constants::ONE_USE_PREFIX) {
            let statement = super::one_use::historical_line(body(line))
                .unwrap_or_else(|| "- Invalid one-use record. Verify before acting.".to_owned());
            output.push_str(&statement);
            output.push('\n');
            continue;
        }
        if in_cursor && body(line).starts_with(super::constants::CONFIRMATION_PREFIX) {
            if let Some(exchange) = super::user_confirmation::Confirmation::restore(body(line))
                .and_then(|state| state.historical_line())
            {
                output.push_str(&exchange);
                output.push('\n');
            }
            continue;
        }
        if line == "## Immutable Constraints" {
            output.push_str("## Historical user constraints");
        } else if in_constraints && !line.trim().is_empty() {
            if let Some((text, _)) = restore_constraint(line) {
                output.push_str(&format!("- User: {text}"));
            } else {
                output.push_str(&format!("- Unverified legacy constraint: {}", body(line)));
            }
        } else {
            output.push_str(line);
        }
        output.push('\n');
    }
    output
}

#[cfg(test)]
#[path = "constraint_history_tests.rs"]
mod tests;
