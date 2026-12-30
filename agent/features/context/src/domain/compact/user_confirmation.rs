//! 相邻提议与确认只作当前任务的对话证据，不转换成会话授权或下一步命令。
use super::constants::{CONFIRMATION_PREFIX, SHORT_AFFIRMATIVE_LEADS};
use serde::{Deserialize, Serialize};
use share::message::{Message, MessageSource, Role};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirmation {
    pending: Option<String>,
    confirmed: Option<Exchange>,
    #[serde(skip)]
    confirmed_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    assistant: String,
    user: String,
}

/// 剥离句首独立的肯定/收到短分句（如 `同意，`、`ok, `），供短确认与动作解析复用。
pub(super) fn strip_leading_affirmative_clause(text: &str) -> Option<&str> {
    let (lead, rest) = text.split_once(['，', ',', '、', '；', ';'])?;
    let lead_trimmed = lead.trim();
    let rest_trimmed = rest.trim();
    if rest_trimmed.is_empty() {
        return None;
    }
    SHORT_AFFIRMATIVE_LEADS
        .iter()
        .any(|prefix| lead_trimmed.eq_ignore_ascii_case(prefix))
        .then_some(rest_trimmed)
}

pub(super) fn affirmative(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let normalized = lower.trim_end_matches(['。', '!', '！', '.', ' ']);
    if matches!(
        normalized,
        "嗯" | "好"
            | "好的"
            | "可以"
            | "同意"
            | "就按这个来"
            | "按这个来"
            | "好，按这个来"
            | "做吧"
            | "开始吧"
            | "ok"
            | "yes"
            | "sure"
            | "go ahead"
            | "proceed"
    ) {
        return true;
    }
    strip_leading_affirmative_clause(normalized).is_some_and(|rest| {
        matches!(
            rest,
            "继续"
                | "继续吧"
                | "继续推进"
                | "继续执行"
                | "开始"
                | "开始吧"
                | "做吧"
                | "按这个来"
                | "就按这个来"
                | "continue"
                | "proceed"
                | "go ahead"
                | "keep going"
        )
    })
}

fn single_proposal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let sentence = lower.trim_end_matches(['。', '.', '？', '?']);
    let request = ["，可以吗", "，好吗", "，行吗", "可以吗", "好吗", "行吗"]
        .into_iter()
        .find_map(|suffix| sentence.strip_suffix(suffix));
    let body = request.unwrap_or(sentence);
    if body.is_empty()
        || body.contains([
            '\n', '\r', '。', '？', '?', '；', ';', '或', '、', '，', ',', '：', ':', '“', '”',
        ])
        || [
            "还是", "以及", "然后", "并且", "同时", " or ", " and ", ". ",
        ]
        .iter()
        .any(|word| body.contains(word))
    {
        return false;
    }
    [
        "我建议",
        "建议先",
        "i suggest ",
        "i propose ",
        "shall i ",
        "i can ",
    ]
    .iter()
    .any(|prefix| body.starts_with(prefix))
        || request.is_some()
            && lower.ends_with(['?', '？'])
            && ["先", "我先", "我来", "我们先"]
                .iter()
                .any(|prefix| body.starts_with(prefix))
}

impl Confirmation {
    pub(super) fn restore(line: &str) -> Option<Self> {
        let state: Self = serde_json::from_str(line.strip_prefix(CONFIRMATION_PREFIX)?).ok()?;
        if state
            .pending
            .as_deref()
            .is_some_and(|text| !single_proposal(text))
            || state
                .confirmed
                .as_ref()
                .is_some_and(|pair| !single_proposal(&pair.assistant) || !affirmative(&pair.user))
        {
            return None;
        }
        Some(state)
    }

    pub(super) fn encode(&self) -> Option<String> {
        if self.pending.is_none() && self.confirmed.is_none() {
            return None;
        }
        let record = serde_json::to_string(self).ok()?;
        Some(format!("{CONFIRMATION_PREFIX}{record}"))
    }

    pub(super) fn resolves(&self, fact: &super::CompactFact) -> bool {
        self.confirmed_at == Some(fact.sequence())
            && self
                .confirmed
                .as_ref()
                .is_some_and(|pair| pair.user == fact.text().trim())
    }

    pub(super) fn observe(&mut self, message: &Message, input: Option<&str>, sequence: u64) {
        let prior = self.pending.take();
        if message.has_tool_uses()
            || message.has_tool_results()
            || message.source() != MessageSource::User
            || message
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.hook_notice.is_some())
        {
            return;
        }
        if message.role == Role::Assistant {
            let text = message.text_content();
            if single_proposal(text.trim()) {
                self.pending = Some(text.trim().to_owned());
            }
        } else if let (Some(assistant), Some(user)) =
            (prior, input.filter(|text| affirmative(text)))
        {
            self.confirmed_at = Some(sequence);
            self.confirmed = Some(Exchange {
                assistant,
                user: user.to_owned(),
            });
        }
    }

    pub(super) fn historical_line(&self) -> Option<String> {
        let pair = self.confirmed.as_ref()?;
        Some(format!("- Within the current task, the user accepted this specific proposed step, subject to existing limits. Assistant proposed {:?}. User replied {:?}.", pair.assistant, pair.user))
    }
}
