//! 直接用户指令的边界与更新对象。只从可定位的原文构造事件，不把模型补全的指代当成授权。
use super::{
    main_user_text, CompactFact, CompactFactKind, CompactFactSource, ConstraintAction,
    ConstraintMetadata,
};
use share::message::Message;

/// 引用、代码块和示例中的命令没有用户指令效力。跨行条件作为一个整体校验。
pub(super) fn directives(raw: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut quoted = false;
    let mut fenced = false;
    let mut pending = String::new();
    for line in raw.lines().map(str::trim) {
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if line.is_empty() {
            quoted = false;
            pending.clear();
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if line.ends_with(['：', ':'])
            && [
                "原文",
                "翻译",
                "示例",
                "引用",
                "转述",
                "历史记录",
                "对话记录",
                "样例",
                "日志",
                "quote",
                "example",
                "translate",
                "excerpt",
                "transcript",
            ]
            .iter()
            .any(|mark| lower.contains(mark))
        {
            quoted = true;
            continue;
        }
        if quoted || line.starts_with(['>', '“', '「', '"', '`']) {
            continue;
        }
        if !pending.is_empty() && pending.is_ascii() {
            pending.push(' ');
        }
        pending.push_str(line);
        if line.ends_with(['，', ',', '：', ':'])
            && (session_body(&pending).is_some()
                || [
                    "如果", "若", "仅当", "除非", "在", "if ", "unless ", "when ",
                ]
                .iter()
                .any(|prefix| lower.starts_with(prefix)))
        {
            continue;
        }
        let complete = std::mem::take(&mut pending);
        let clauses: Vec<_> = complete
            .split_inclusive(['。', '；', ';'])
            .map(str::trim)
            .collect();
        if clauses.len() > 1
            && clauses
                .iter()
                .all(|part| session_body(part).is_some() || update(part).is_some())
        {
            result.extend(clauses.into_iter().map(str::to_owned));
        } else {
            result.push(complete);
        }
    }
    result
}

pub(super) fn has_direct_evidence(raw: &str, text: &str) -> bool {
    directives(raw).iter().any(|line| line == text.trim())
}

fn session_body(text: &str) -> Option<&str> {
    for sentence in text.split(['。', '！', '；', ';']) {
        let sentence = sentence.trim_start_matches([' ', '-', '*']);
        for prefix in [
            "本会话",
            "整个会话",
            "本次会话",
            "当前会话",
            "本次对话",
            "整个对话",
            "for this whole session",
            "throughout the session",
            "for the entire session",
            "for this session",
            "in this session",
        ] {
            if sentence
                .get(..prefix.len())
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
            {
                return Some(
                    sentence[prefix.len()..]
                        .trim_start_matches(['内', '中', '都', '，', ',', ' ', ':', '：']),
                );
            }
        }
    }
    None
}

pub(super) fn restriction_subject(text: &str) -> Option<&str> {
    let body = session_body(text).unwrap_or(text).trim();
    super::constants::PROHIBITION_PREFIXES
        .iter()
        .copied()
        .chain([
            "只能",
            "只允许",
            "仅允许",
            "仅在",
            "必须",
            "must ",
            "no ",
            "only ",
        ])
        .find_map(|prefix| {
            body.get(..prefix.len())
                .filter(|found| found.eq_ignore_ascii_case(prefix))
                .map(|_| {
                    body[prefix.len()..]
                        .trim_end_matches(['。', '.', '!', '！'])
                        .trim()
                })
        })
        .filter(|subject| !subject.is_empty())
}

/// 与禁令分开识别。授权要求明确的会话前缀，限定条件保留在动作原文中。
fn grant_subject(text: &str) -> Option<&str> {
    if temporary_or_question(text) || text.contains("允许这次") || text.contains("允许本次")
    {
        return None;
    }
    // 授权必须是独立指令，不从说明、引语或混合指令的后半句提取。
    let sentence = text.trim_end_matches(['。', '.', '!', '！', '；', ';']);
    if sentence.contains(['。', '！', '；', ';', '？', '?']) || sentence.contains(". ") {
        return None;
    }
    let body = session_body(sentence)?;
    ["允许", "授权", "you may "]
        .into_iter()
        .find_map(|prefix| {
            body.get(..prefix.len())
                .filter(|value| value.eq_ignore_ascii_case(prefix))
                .map(|_| {
                    body[prefix.len()..]
                        .trim_end_matches(['。', '.', '!', '！'])
                        .trim()
                })
        })
        .filter(|subject| !subject.is_empty())
}

pub(super) fn restricts_grant(restriction: &str, grant: &str) -> bool {
    restriction_subject(restriction)
        .zip(grant_subject(grant))
        .is_some_and(|(subject, granted)| subject.eq_ignore_ascii_case(granted))
}

fn temporary_or_question(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.ends_with(['?', '？'])
        || lower
            .split(|ch: char| !ch.is_ascii_alphabetic())
            .any(|word| word == "once")
        || [
            "仅限一次",
            "只允许一次",
            "只授权一次",
            "本次任务",
            "当前任务",
            "阶段",
            "下一次",
            "用完失效",
            "仅这次",
            "只在这次",
            "仅限本次",
            "暂时",
            "this task",
            "this phase",
            "this time only",
            "one-time",
            "just once",
            "next call",
            "for now",
        ]
        .iter()
        .any(|term| lower.contains(term))
}

/// 只有并列的、各自有完整谓词的禁令才可拆分。条件与例外继续跟随原文。
fn explicit_rules(line: &str) -> Vec<&str> {
    let Some(body) = session_body(line) else {
        return Vec::new();
    };
    if temporary_or_question(line) {
        return Vec::new();
    }
    let conditional = (body.starts_with("如")
        || body.starts_with("若")
        || body.to_ascii_lowercase().starts_with("if "))
        && ["必须", "需先", "不得", "禁止", "must "]
            .iter()
            .any(|word| body.contains(word));
    if !conditional && restriction_subject(body).is_none() {
        return Vec::new();
    }
    let parts: Vec<_> = body.split(['，', ',', '；', ';']).map(str::trim).collect();
    if !conditional
        && parts.len() > 1
        && parts.iter().all(|part| restriction_subject(part).is_some())
    {
        parts
    } else {
        vec![line]
    }
}

/// 只有完整、独立的限制行才可从主任务正文分离。内联和引用保留原文。
pub(super) fn task_text(raw: &str) -> String {
    if !raw.contains('\n') {
        return raw.to_owned();
    }
    let instructions = directives(raw);
    let kept: Vec<_> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !is_rule_line(line) || !instructions.iter().any(|direct| direct == line))
        .collect();
    let task = kept.join(" ");
    if task.trim().is_empty() {
        raw.to_owned()
    } else {
        task
    }
}

fn is_rule_line(line: &str) -> bool {
    let first = line
        .split(['。', '！', '；', ';'])
        .next()
        .unwrap_or_default();
    session_body(first).is_some()
        && (!explicit_rules(line).is_empty() || grant_subject(line).is_some())
}

fn unspecified_change(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let text = lower.trim_end_matches(['。', '.', '！', '!']);
    [
        "那个限制",
        "这个限制",
        "该限制",
        "上述限制",
        "that ban",
        "that restriction",
    ]
    .iter()
    .any(|noun| text.contains(noun))
        && ([
            "解除", "撤销", "取消", "移除", "lift ", "remove ", "revoke ",
        ]
        .iter()
        .any(|verb| text.starts_with(verb))
            || (text.starts_with('把') && text.ends_with("去掉")))
}

/// 仅有禁令、未声明会话作用域的独立输入，压缩时保留原文供复核。
/// 带有其他分句的请求仍需按整条输入判断任务对象。
pub(crate) fn standalone_prohibition(text: &str) -> bool {
    let text = text.trim().trim_end_matches(['。', '.', '!', '！']);
    if text.contains(['\n', '。', '，', ',', '；', ';', '?', '？', ':', '：']) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    super::constants::PROHIBITION_PREFIXES.iter().any(|prefix| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|subject| !subject.trim().is_empty())
    })
}

pub(super) fn rule_change_only(text: &str) -> bool {
    is_rule_line(text)
        || standalone_prohibition(text)
        || unspecified_change(text)
        || update(text).is_some()
        || super::one_use::parse(text).is_some()
}

/// 只接受直接、无条件的更新。选择子来自更新句本身，不从被更新的候选倒推。
pub(super) fn update(line: &str) -> Option<(ConstraintAction, ConstraintAction, &str)> {
    let lower = line.to_ascii_lowercase();
    if temporary_or_question(line)
        || [
            "前提",
            "条件是",
            "如果",
            "除非",
            "仅限",
            "仅本次",
            "仅一次",
            "仅当",
            "只要",
            " if ",
            " unless ",
            "provided that",
            "only once",
        ]
        .iter()
        .any(|condition| lower.contains(condition))
    {
        return None;
    }
    let clause = line
        .split(['，', ',', '。', ';', '；'])
        .next()?
        .trim()
        .trim_end_matches('.');
    if temporary_or_question(clause) {
        return None;
    }
    if let Some((old, new)) = clause
        .split_once("替换为")
        .or_else(|| clause.split_once("改为"))
    {
        let old = old.strip_suffix("限制")?.trim_start_matches(['把', '将']);
        let selector = session_body(old).unwrap_or(old).trim_matches('的');
        if restriction_subject(new).is_some() && !selector.is_empty() {
            return Some((
                ConstraintAction::Supersede,
                ConstraintAction::Restrict,
                selector,
            ));
        }
    }
    let verb = clause.trim_start_matches('仅');
    for prefix in [
        "解除",
        "撤销",
        "取消",
        "移除",
        "lift the ",
        "lift ",
        "revoke ",
        "remove the ",
    ] {
        if verb
            .get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            let target = verb[prefix.len()..].trim();
            // “取消旧任务”“移除文件”等是操作请求，不能用来撤销同名限制。
            let permission = target
                .strip_suffix("授权")
                .or_else(|| target.strip_suffix(" permission"));
            let named = permission.or_else(|| {
                ["限制", "禁令", " ban", " restriction"]
                    .into_iter()
                    .find_map(|suffix| target.strip_suffix(suffix))
            });
            if named.is_none() && restriction_subject(target).is_none() {
                continue;
            }
            let target = named.unwrap_or(target).trim_end_matches('的');
            let subject = restriction_subject(target).unwrap_or(target);
            if !subject.is_empty()
                && !matches!(
                    subject,
                    "那个" | "这个" | "该" | "上述" | "所有" | "that" | "this" | "it" | "all"
                )
            {
                let kind = if permission.is_some() {
                    ConstraintAction::Grant
                } else {
                    ConstraintAction::Restrict
                };
                return Some((ConstraintAction::Revoke, kind, subject));
            }
        }
    }
    None
}

pub(super) fn names_target(change: &str, original: &str, action: ConstraintAction) -> bool {
    let Some((requested, kind, selector)) = update(change) else {
        return false;
    };
    if kind == ConstraintAction::Grant {
        return requested == action
            && grant_subject(original)
                .is_some_and(|subject| subject.eq_ignore_ascii_case(selector));
    }
    // 替换记录保留完整用户原句，后续更新只匹配替换后的约束。
    let current = original
        .split_once("限制替换为")
        .or_else(|| original.split_once("限制改为"))
        .map_or(original, |(_, replacement)| replacement);
    let Some(subject) = restriction_subject(current) else {
        return false;
    };
    requested == action
        && (subject.eq_ignore_ascii_case(selector)
            || (action == ConstraintAction::Supersede
                && selector.chars().count() >= 2
                && subject.ends_with(selector)))
}

pub(super) fn explicit_narrowing(change: &str, original: &str) -> bool {
    let Some(subject) = restriction_subject(original) else {
        return false;
    };
    let change = change.trim_end_matches('.').to_ascii_lowercase();
    change.starts_with("only ")
        && change.ends_with(&format!(" {}", subject.to_ascii_lowercase()))
        && !temporary_or_question(&change)
}

pub(crate) fn apply_local_user_rules(
    checkpoint: super::ContinuationCheckpoint,
    messages: &[Message],
    intent: &super::TaskIntent,
) -> (
    super::ContinuationCheckpoint,
    super::structured_facts::CompactReduceStats,
) {
    let mut facts = Vec::new();
    reconcile_user_rules(&mut facts, messages, intent);
    let mut stats = super::structured_facts::CompactReduceStats::default();
    if facts.is_empty() {
        return (checkpoint, stats);
    }
    let mut wire = checkpoint.to_wire();
    for fact in facts {
        let metadata = fact.constraint_metadata().expect("local directive");
        let result = super::constraint_history::apply_constraint(
            &mut wire.immutable_constraints,
            &mut wire.open_decisions_and_risks,
            &fact,
            metadata,
        );
        stats.record(&fact, result);
    }
    (
        super::ContinuationCheckpoint::try_from(wire)
            .expect("local session rules do not change checkpoint controls"),
        stats,
    )
}

fn directive(
    sequence: u64,
    text: &str,
    action: ConstraintAction,
    target: Option<&str>,
) -> CompactFact {
    CompactFact::new(
        sequence,
        CompactFactSource::MainUser,
        CompactFactKind::Constraint,
        text,
        Some(ConstraintMetadata::session_directive(
            action,
            target.map(str::to_owned),
            sequence,
        )),
    )
    .expect("nonempty user directive with constraint metadata")
}

/// 在全局消息顺序上构造会话事件。合并时旧快照占位置 0，局部降级块不能再次回灌旧状态。
pub(crate) fn reconcile_user_rules(
    facts: &mut Vec<CompactFact>,
    messages: &[Message],
    intent: &super::TaskIntent,
) {
    let mut candidates = std::collections::BTreeMap::<u64, Vec<CompactFact>>::new();
    let original = std::mem::take(facts);
    for fact in original {
        match (fact.kind(), fact.source()) {
            (CompactFactKind::AuthorityReview, CompactFactSource::MainUser)
                if intent.resolves_confirmation(&fact) => {}
            (CompactFactKind::Decision, CompactFactSource::MainUser)
                if super::one_use::parse(fact.text()).is_some()
                    || super::user_confirmation::affirmative(fact.text()) => {}
            (CompactFactKind::Constraint, CompactFactSource::MainUser) => {
                candidates.entry(fact.sequence()).or_default().push(fact)
            }
            (CompactFactKind::Constraint, CompactFactSource::Checkpoint)
                if fact.sequence() != 0 => {}
            _ => facts.push(fact),
        }
    }
    for (index, message) in messages.iter().enumerate() {
        let Some(raw) = main_user_text(message) else {
            continue;
        };
        let sequence = index as u64 + 1;
        let models = candidates.remove(&sequence).unwrap_or_default();
        for line in directives(&raw) {
            if unspecified_change(&line) {
                facts.push(directive(sequence, &line, ConstraintAction::Revoke, None));
                continue;
            }
            if let Some((action, _, selector)) = update(&line) {
                facts.push(
                    directive(sequence, &line, action, Some(selector))
                        .with_revoked_exception(intent.revoked_exception(sequence, &line)),
                );
                continue;
            }
            if super::one_use::parse(&line).is_some() {
                continue;
            }
            if grant_subject(&line).is_some() {
                facts.push(directive(sequence, &line, ConstraintAction::Grant, None));
                continue;
            }
            let rules = explicit_rules(&line);
            if !rules.is_empty() {
                for rule in rules {
                    facts.push(directive(sequence, rule, ConstraintAction::Restrict, None));
                }
                continue;
            }
            for fact in models.iter().filter(|fact| fact.text().trim() == line) {
                let metadata = fact.constraint_metadata().expect("constraint metadata");
                let supported = !temporary_or_question(&line)
                    && match metadata.action() {
                        ConstraintAction::Restrict => restriction_subject(&line).is_some(),
                        // 明确的持续授权已在上面处理。模型不得补全授权。
                        ConstraintAction::Grant => false,
                        ConstraintAction::Supersede | ConstraintAction::Revoke => true,
                    };
                facts.push(fact.clone().with_evidence(supported));
            }
        }
    }
}
