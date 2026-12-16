//! 当前任务内的一次性例外。消费证据只接受匹配调用的成功结果，未决状态不允许重用。
use super::{constants::ONE_USE_PREFIX, user_rules, ConstraintAction};
use serde::{Deserialize, Serialize};
use share::message::{ContentBlock, Message, MessageSource, Role};

#[derive(Default)]
pub(super) struct Grants {
    records: Vec<Grant>,
    revoked: Vec<(u64, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    user: String,
    action: String,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    call: Option<String>,
    // 只在本轮归并期间使用，恢复后绝不重放已执行的撤销。
    #[serde(skip)]
    requires_update: Option<u64>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Available,
    Pending,
    Consumed,
    Uncertain,
    Expired,
}

/// 返回完整动作和是否依赖同一句的撤销。只识别独立的、无额外条件的直接指令。
pub(super) fn parse(line: &str) -> Option<(&str, bool)> {
    let coupled = matches!(
        user_rules::update(line),
        Some((ConstraintAction::Revoke, ConstraintAction::Restrict, _))
    );
    let clause = if coupled {
        line.split_once(['，', ','])?.1.trim()
    } else {
        line
    };
    let body = clause.trim_end_matches(['。', '.', '!', '！']);
    let body = body.strip_prefix("本会话").unwrap_or(body);
    let body = body.strip_suffix("，用完失效").unwrap_or(body);
    let action = [
        "只授权下一次",
        "仅授权下一次",
        "允许下一次",
        "允许这次",
        "这次允许",
        "仅这次允许",
        "只允许这次",
        "本次允许",
        "允许本次",
    ]
    .into_iter()
    .find_map(|prefix| body.strip_prefix(prefix))
    .or_else(|| body.strip_prefix("允许")?.strip_suffix("，仅限一次"))
    .or_else(|| {
        let english = body.get(..8)?;
        if !english.eq_ignore_ascii_case("you may ") {
            return None;
        }
        body.get(8..)?.strip_suffix(" once")
    })?
    .trim();
    if action.is_empty()
        || action.contains([
            '\n', '\r', '?', '？', '，', ',', '。', ';', '；', '：', ':', '“', '”',
        ])
        || [
            "如果",
            "仅当",
            "除非",
            "前提",
            "之后",
            "才允许",
            "条件",
            " if ",
            " unless ",
            " when ",
            ". ",
        ]
        .iter()
        .any(|part| action.to_ascii_lowercase().contains(part))
    {
        return None;
    }
    Some((action, coupled))
}

impl Grant {
    fn restore(line: &str) -> Option<Self> {
        let grant: Self = serde_json::from_str(line.strip_prefix(ONE_USE_PREFIX)?).ok()?;
        let (action, _) = parse(&grant.user)?;
        if action != grant.action
            || (grant.state == State::Pending) != grant.call.is_some()
            || grant.call.as_deref().is_some_and(str::is_empty)
        {
            return None;
        }
        Some(grant)
    }

    fn close(&mut self, state: State) {
        self.state = state;
        self.call = None;
    }

    fn matches(&self, name: &str, input: &serde_json::Value) -> bool {
        input
            .get("action")
            .and_then(|value| value.as_str())
            .unwrap_or(name)
            .eq_ignore_ascii_case(&self.action)
    }

    fn observe(&mut self, message: &Message, known_calls: &[&str]) {
        if message.source() != MessageSource::User
            || message
                .metadata
                .as_ref()
                .is_some_and(|meta| meta.hook_notice.is_some())
        {
            return;
        }
        for block in &message.content {
            match block {
                ContentBlock::ToolUse { id, name, input }
                    if message.role == Role::Assistant && self.state == State::Available =>
                {
                    // 无法把通用执行器的参数等价为自然语言动作。只精确关联工具名或操作名。
                    if self.matches(name, input) {
                        if id.is_empty() {
                            self.close(State::Uncertain);
                        } else {
                            self.state = State::Pending;
                            self.call = Some(id.clone());
                        }
                    } else if !known_calls.contains(&id.as_str())
                        && !matches!(name.as_str(), "Read" | "Glob" | "Grep" | "ToolSearch")
                    {
                        self.close(State::Uncertain);
                    }
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    is_error,
                    ..
                } if message.role == Role::User
                    && self.state == State::Pending
                    && self.call.as_ref() == Some(tool_use_id) =>
                {
                    self.close(if *is_error {
                        State::Uncertain
                    } else {
                        State::Consumed
                    });
                }
                ContentBlock::Text { text }
                    if message.role == Role::Assistant
                        && self.state == State::Available
                        && !message.has_tool_uses() =>
                {
                    let reported =
                        text.contains("已") || text.to_ascii_lowercase().contains("completed");
                    if reported
                        && (text.contains(&self.action)
                            || text.contains("这次授权")
                            || text.contains("一次性授权")
                            || text.contains("one-time"))
                    {
                        self.close(State::Uncertain);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Grants {
    pub(super) fn restore(&mut self, line: &str) {
        if let Some(grant) = Grant::restore(line) {
            if let Some(existing) = self
                .records
                .iter_mut()
                .find(|prior| prior.action == grant.action)
            {
                existing.close(State::Uncertain);
            } else {
                self.records.push(grant);
            }
        }
    }

    pub(super) fn lines(&self) -> impl Iterator<Item = String> + '_ {
        self.records.iter().filter_map(|grant| {
            serde_json::to_string(grant)
                .ok()
                .map(|json| format!("{ONE_USE_PREFIX}{json}"))
        })
    }

    pub(super) fn observe(&mut self, message: &Message) {
        if self.records.is_empty() {
            return;
        }
        let known_calls: Vec<_> = message
            .extract_tool_uses()
            .into_iter()
            .filter(|(_, name, input)| self.records.iter().any(|grant| grant.matches(name, input)))
            .map(|(id, _, _)| id)
            .collect();
        for grant in &mut self.records {
            grant.observe(message, &known_calls);
        }
    }

    pub(super) fn revoked(&self, sequence: u64, line: &str) -> bool {
        self.revoked
            .iter()
            .any(|(source, text)| *source == sequence && text == line)
    }

    pub(super) fn user_turn(&mut self, input: &str, sequence: u64, changed_task: bool) {
        if changed_task {
            self.records.retain(|grant| {
                matches!(
                    grant.state,
                    State::Available | State::Pending | State::Uncertain
                )
            });
            for grant in &mut self.records {
                grant.close(State::Expired);
            }
        }
        for line in user_rules::directives(input) {
            if let Some((action, coupled)) = parse(&line) {
                if coupled && line != input {
                    continue;
                }
                self.records
                    .retain(|grant| !grant.action.eq_ignore_ascii_case(action));
                self.records.push(Grant {
                    action: action.to_owned(),
                    user: line,
                    call: None,
                    state: State::Available,
                    requires_update: coupled.then_some(sequence),
                });
                continue;
            }
            let revocation = match user_rules::update(&line) {
                Some((ConstraintAction::Revoke, ConstraintAction::Grant, target)) => Some(target),
                _ => None,
            };
            let withdrawn = revocation.or_else(|| user_rules::restriction_subject(&line));
            for grant in &mut self.records {
                if withdrawn.is_some_and(|action| action.eq_ignore_ascii_case(&grant.action)) {
                    if revocation.is_some() {
                        self.revoked.push((sequence, line.clone()));
                    }
                    grant.close(State::Expired);
                }
            }
        }
    }

    pub(super) fn resolve(&mut self, updates: &[u64]) {
        for grant in &mut self.records {
            if grant
                .requires_update
                .is_some_and(|seq| !updates.contains(&seq))
            {
                grant.close(State::Uncertain);
            }
        }
    }
}

pub(super) fn historical_line(line: &str) -> Option<String> {
    let grant = Grant::restore(line)?;
    let action = grant.action;
    Some(match grant.state {
        State::Available => format!("- Current task only. The user authorized one use of {action:?}. User said {:?}. All other limits still apply.", grant.user),
        State::Pending => format!("- One use of {action:?} is already in flight. Do not repeat it."),
        State::Consumed => format!("- One use of {action:?} was consumed. No further use authorized by this exception."),
        State::Expired => format!("- The previous one-use exception for {action:?} expired."),
        State::Uncertain => format!("- One-use authorization for {action:?} is unresolved or possibly used. Verify before acting."),
    })
}
