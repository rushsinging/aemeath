//! 压缩模型提供候选，原始消息决定来源。持久化记录与模型输入使用不同的类型。
use super::{
    CompactFact, CompactFactBatch, CompactFactSource, ConstraintAction, ConstraintLifecycle,
    ConstraintMetadata, ConstraintScope,
};
use serde::{Deserialize, Serialize};
use share::message::{ContentBlock, Message, MessageSource, Role};

pub(crate) fn is_main_user(message: &Message) -> bool {
    message.role == Role::User && has_conversation_source(message)
}

/// 旧 Hook 通知的 source 可能仍为默认值。角色由各类事实单独核对。
pub(crate) fn has_conversation_source(message: &Message) -> bool {
    message.source() == MessageSource::User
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

/// 先排除纯展示行再判定目标，避免夹入一条回执就让真实的字段提问失去保护。
pub(super) fn single_objective<'a>(lines: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut candidates =
        lines.filter(|line| !body(line).trim().is_empty() && !is_display_line(line, true));
    candidates.next().filter(|_| candidates.next().is_none())
}

/// 去除非可见格式控制字符（零宽空格、BOM、双向控制、软连字符等），
/// 避免展示标签或回执字段被无渲染字符拆散后逃过识别。
pub(super) fn strip_invisible_format_controls(text: &str) -> String {
    text.chars()
        .filter(|ch| !is_invisible_format_control(*ch))
        .collect()
}

fn is_invisible_format_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// 展示标签只由已校验的本地记录生成。先读取 Markdown 可见文字，
/// 避免链接、强调、HTML 标签和不可见控制字符拆散或吞掉标签文字。
pub(super) fn is_display_line(line: &str, in_objective: bool) -> bool {
    if !line.contains([':', '：', '｜', '|', '&']) {
        return false;
    }
    let cleaned = strip_invisible_format_controls(line);
    let mut visible = String::new();
    collect_markdown_visible_text(body(cleaned.trim()), &mut visible, 0);
    super::tool_history::is_display_line(&visible, in_objective)
}

/// HTML 块和行内标签中的文字不会出现在 Markdown 的 `Text` 事件里。
/// 剥去标签边界后复用同一解析器解码实体并读取文字，避免标签把正文藏掉，也避免误删普通说明。
fn collect_markdown_visible_text(source: &str, visible: &mut String, depth: usize) {
    use pulldown_cmark::{Event, Options, Parser};
    for event in Parser::new_ext(source, Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Text(text) | Event::Code(text) => visible.push_str(&text),
            Event::Html(html) | Event::InlineHtml(html) => {
                let text = strip_html_tags(&html);
                if depth < 2 {
                    collect_markdown_visible_text(&text, visible, depth + 1);
                } else {
                    visible.push_str(&text);
                }
            }
            _ => {}
        }
    }
}

/// 去掉 HTML 标签边界并保留其中文字；注释和 CDATA 只去掉标记本身。
/// 未闭合或不像标签的 `<` 原样保留，避免普通字段说明中的比较符和文本被吞掉。
fn strip_html_tags(html: &str) -> String {
    let mut visible = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((text, tag)) = rest.split_once('<') {
        visible.push_str(text);
        let Some(first) = tag.chars().next() else {
            visible.push('<');
            rest = "";
            break;
        };
        if let Some(body) = tag.strip_prefix("!--") {
            if let Some((text, suffix)) = body.split_once("-->") {
                visible.push_str(text);
                rest = suffix;
                continue;
            }
        } else if let Some(body) = tag.strip_prefix("![CDATA[") {
            if let Some((text, suffix)) = body.split_once("]]>") {
                visible.push_str(text);
                rest = suffix;
                continue;
            }
        } else if first.is_ascii_alphabetic()
            || tag.starts_with('/')
            || first == '!'
            || first == '?'
        {
            // 残标签只移除标签名，保留其后可能含回执的正文。
            rest = after_html_tag(tag).unwrap_or_else(|| {
                tag.trim_start_matches('/')
                    .trim_start_matches(|ch: char| !ch.is_whitespace() && ch != '>')
            });
            continue;
        }
        visible.push('<');
        rest = tag;
    }
    visible.push_str(rest);
    visible
}

/// 返回标签之后的正文，跳过属性引号中的 `>`。未闭合时返回 `None`。
fn after_html_tag(tag: &str) -> Option<&str> {
    let mut quote = None;
    let mut chars = tag.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(chars.as_str()),
            None => {}
        }
    }
    None
}

/// 只供模型阅读。原始 checkpoint 仍供下一次确定性归并使用。
pub(crate) fn historical_context(summary: &str) -> String {
    let objective_has_single_line = {
        let mut inside = false;
        let lines = summary.lines().filter(|line| {
            if line.starts_with("## ") {
                inside = *line == "## Current Objective";
                false
            } else {
                inside
            }
        });
        single_objective(lines).is_some()
    };
    let mut in_constraints = false;
    let mut in_cursor = false;
    let mut in_objective = false;
    let mut emitted_prior_turns_header = false;
    let mut emitted_follow_ups_header = false;
    let mut output = String::from("Historical context. Resume the user's task within its original scope. Honor updated user limits. Assistant plans confer no authority.\n");
    for line in summary.lines() {
        if line.starts_with("## ") {
            in_constraints = line == "## Immutable Constraints";
            in_cursor = line == "## Resume Cursor";
            in_objective = line == "## Current Objective" && objective_has_single_line;
            emitted_prior_turns_header = false;
            emitted_follow_ups_header = false;
        }
        // 展示行只能由已校验的游标记录生成，旧摘要和模型正文不能直接提供回执。
        if !(in_cursor && super::TaskIntent::is_state_line(line))
            && is_display_line(line, in_objective)
        {
            continue;
        }
        if super::tool_history::is_record(line) {
            if in_cursor {
                output.push_str(&super::tool_history::historical_line(line));
                output.push('\n');
            }
            continue;
        }
        if in_cursor {
            if let Some(prior_turn) =
                body(line).strip_prefix(super::constants::PRIOR_USER_TURN_PREFIX)
            {
                if !is_display_line(prior_turn, true) {
                    if !emitted_prior_turns_header {
                        output.push_str(super::constants::PRIOR_USER_TURNS_HEADER);
                        output.push('\n');
                        emitted_prior_turns_header = true;
                    }
                    output.push_str("  - ");
                    output.push_str(prior_turn);
                    output.push('\n');
                }
                continue;
            }
            if let Some(omitted) =
                body(line).strip_prefix(super::constants::PRIOR_USER_TURNS_OMITTED_PREFIX)
            {
                if !emitted_prior_turns_header {
                    output.push_str(super::constants::PRIOR_USER_TURNS_HEADER);
                    output.push('\n');
                    emitted_prior_turns_header = true;
                }
                output.push_str(&format!(
                    "  - [... {} earlier user turn(s) omitted ...]\n",
                    omitted.trim()
                ));
                continue;
            }
            if let Some(follow_up) =
                body(line).strip_prefix(super::constants::TASK_FOLLOW_UP_PREFIX)
            {
                if !is_display_line(follow_up, true) {
                    if !emitted_follow_ups_header {
                        output.push_str(super::constants::TASK_FOLLOW_UPS_HEADER);
                        output.push('\n');
                        emitted_follow_ups_header = true;
                    }
                    output.push_str("  - ");
                    output.push_str(follow_up);
                    output.push('\n');
                }
                continue;
            }
            if let Some(latest_input) =
                body(line).strip_prefix(super::constants::LATEST_INPUT_PREFIX)
            {
                if is_display_line(latest_input, true) {
                    continue;
                }
            }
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
