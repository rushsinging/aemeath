//! 主任务只取自真实用户输入。模型可以说明本轮和现有任务的关系，不能提供替代正文。
use super::constants::{
    CONCEPT_QUESTION_PREFIXES, CONCEPT_QUESTION_SUFFIXES, CONFIRMATION_PREFIX,
    DEPENDENT_WORKFLOW_ASCII_ACTIONS, DEPENDENT_WORKFLOW_ASCII_ARTIFACTS,
    DEPENDENT_WORKFLOW_ASCII_MODIFIERS, DEPENDENT_WORKFLOW_CJK_ACTIONS,
    DEPENDENT_WORKFLOW_CJK_ARTIFACTS, DEPENDENT_WORKFLOW_CJK_MODIFIERS, DIAGNOSTIC_FAILURE_CUES,
    DIAGNOSTIC_INQUIRY_CUES, DIAGNOSTIC_NEGATED_SYMPTOMS, DIAGNOSTIC_SUBJECT_FILLERS,
    GENERIC_CONTINUATION_VERBS, LATEST_INPUT_PREFIX, REQUEST_ACTION_VERBS, STATUS_INQUIRY_OBJECTS,
    STATUS_INQUIRY_PREFIXES, SUSPENDED_ACTION_PREFIX, SUSPENDED_TASK_PREFIX, TASK_ACTION_PREFIX,
};
use super::user_confirmation::{affirmative, Confirmation};
use super::{
    is_main_user, CompactFact, CompactFactKind, CompactFactSource, ContinuationCheckpoint,
};
use serde::{Deserialize, Serialize};
use share::message::Message;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TurnIntent {
    Task,
    FollowUp,
    Suspend,
    Resume,
    Replace,
    #[serde(other)]
    Unknown,
}

pub(crate) fn main_user_text(message: &Message) -> Option<String> {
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

struct UserTask {
    objective: String,
    // 依赖本任务对象的最近一条用户动作。追问或进度回复不能覆盖它。
    action: Option<String>,
}

impl UserTask {
    fn new(objective: String) -> Self {
        Self {
            objective,
            action: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct TaskIntent {
    active: Option<UserTask>,
    suspended: Vec<UserTask>,
    latest: Option<String>,
    confirmed_action_at: Option<u64>,
    confirmation: Confirmation,
    grants: super::one_use::Grants,
}

impl TaskIntent {
    pub(crate) fn from_checkpoint(previous: Option<&ContinuationCheckpoint>) -> Self {
        let Some(previous) = previous else {
            return Self::default();
        };
        let wire = previous.to_wire();
        let mut state = Self {
            active: Some(UserTask::new(wire.current_objective)),
            ..Self::default()
        };
        for line in wire.resume_cursor.context {
            if let Some(task) = line.strip_prefix(SUSPENDED_TASK_PREFIX) {
                state.suspended.push(UserTask::new(task.to_owned()));
            } else if let Some(action) = line.strip_prefix(SUSPENDED_ACTION_PREFIX) {
                if let Some(task) = state.suspended.last_mut() {
                    task.action = Some(action.to_owned());
                }
            } else if let Some(action) = line.strip_prefix(TASK_ACTION_PREFIX) {
                if let Some(task) = state.active.as_mut() {
                    task.action = Some(action.to_owned());
                }
            } else if let Some(input) = line.strip_prefix(LATEST_INPUT_PREFIX) {
                state.latest = Some(input.to_owned());
            } else if let Some(confirmation) = Confirmation::restore(&line) {
                state.confirmation = confirmation;
            } else {
                state.grants.restore(&line);
            }
        }
        state
    }

    pub(super) fn resolves_confirmation(&self, fact: &CompactFact) -> bool {
        self.confirmation.resolves(fact)
            || (self.confirmed_action_at == Some(fact.sequence())
                && self.active_action() == Some(fact.text().trim()))
    }

    pub(super) fn revoked_exception(&self, sequence: u64, line: &str) -> bool {
        self.grants.revoked(sequence, line)
    }

    pub(crate) fn objective(&self) -> Option<&str> {
        self.active.as_ref().map(|task| task.objective.as_str())
    }

    /// 结合当前活动任务与最近有效用户动作生成下一步，避免过时目标覆盖已推进动作。
    pub(crate) fn next_action(&self) -> Option<String> {
        let active = self.active.as_ref()?;
        match active.action.as_deref().map(str::trim) {
            Some(action) if !action.is_empty() && action != active.objective => {
                Some(format!("{action} ({})", active.objective))
            }
            _ => Some(active.objective.clone()),
        }
    }

    fn active_action(&self) -> Option<&str> {
        self.active.as_ref()?.action.as_deref()
    }

    pub(super) fn is_state_line(line: &str) -> bool {
        let line = line.trim_start().trim_start_matches("- ").trim_start();
        line.starts_with(LATEST_INPUT_PREFIX)
            || line.starts_with(TASK_ACTION_PREFIX)
            || line.starts_with(SUSPENDED_ACTION_PREFIX)
            || line.starts_with(SUSPENDED_TASK_PREFIX)
            || line.starts_with(CONFIRMATION_PREFIX)
            || line.starts_with(super::constants::ONE_USE_PREFIX)
    }

    pub(crate) fn attach(
        mut self,
        checkpoint: ContinuationCheckpoint,
        stats: &super::CompactReduceStats,
    ) -> ContinuationCheckpoint {
        self.grants.resolve(&stats.applied_updates);
        checkpoint.with_user_context(self.context())
    }

    fn context(&self) -> Vec<String> {
        let mut context = Vec::new();
        for task in &self.suspended {
            context.push(format!("{SUSPENDED_TASK_PREFIX}{}", task.objective));
            if let Some(action) = &task.action {
                context.push(format!("{SUSPENDED_ACTION_PREFIX}{action}"));
            }
        }
        if let Some(action) = self.active_action() {
            context.push(format!("{TASK_ACTION_PREFIX}{action}"));
        }
        if let Some(input) = self.latest.as_deref().filter(|input| {
            Some(*input) != self.objective() && Some(*input) != self.active_action()
        }) {
            context.push(format!("{LATEST_INPUT_PREFIX}{input}"));
        }
        context.extend(self.confirmation.encode());
        context.extend(self.grants.lines());
        context
    }

    pub(crate) fn observe(&mut self, messages: &[Message], facts: &[CompactFact]) {
        let mut relations = std::collections::HashMap::new();
        for fact in facts.iter().filter(|fact| {
            fact.source() == CompactFactSource::MainUser
                && fact.kind() == CompactFactKind::Objective
        }) {
            if let Some(intent) = fact.intent {
                relations
                    .entry(fact.sequence())
                    .or_insert((single_line(fact.text()), intent));
            }
        }
        // 仅同一段原始消息内、紧邻的用户指令可以自动消解复核。跨快照仍保留动作和对象。
        let mut adjacent_request = None;
        for (index, message) in messages.iter().enumerate() {
            let input = main_user_text(message);
            self.confirmation
                .observe(message, input.as_deref(), index as u64 + 1);
            self.grants.observe(message);
            let Some(input) = input else {
                if message.role != share::message::Role::Assistant
                    || message.has_tool_uses()
                    || message.has_tool_results()
                    || !matches!(
                        message
                            .text_content()
                            .trim()
                            .trim_end_matches(['。', '.'])
                            .to_ascii_lowercase()
                            .as_str(),
                        "收到" | "好" | "好的" | "ok" | "acknowledged"
                    )
                {
                    adjacent_request = None;
                }
                continue;
            };
            let previous_request = adjacent_request.take();
            let text = single_line(&input);
            let hint = relations
                .get(&(index as u64 + 1))
                .filter(|(original, _)| *original == text)
                .map(|(_, intent)| *intent);
            let task = single_line(&super::user_rules::task_text(&input));
            let sequence = index as u64 + 1;
            let request = Request::parse(&task);
            let diagnostic = DiagnosticRequest::parse(&task);
            let explicit_lifecycle = explicit_lifecycle_intent(&text);
            let direction = if self.active.is_some() && super::user_rules::rule_change_only(&text) {
                TurnIntent::FollowUp
            } else if let Some(lifecycle) = explicit_lifecycle {
                lifecycle
            } else if let (Some(active), Some(action)) = (
                &mut self.active,
                request.as_ref().filter(|request| !request.has_object),
            ) {
                // 动词本身表达要做什么，宾语仍由当前用户任务提供。模型标注不能补造宾语。
                self.confirmed_action_at = (action.confirmation
                    && previous_request == Some(action.verb))
                .then_some(sequence);
                let generic_continuation =
                    action.continuation && GENERIC_CONTINUATION_VERBS.contains(&action.verb);
                if !(generic_continuation && active.action.is_some()) {
                    active.action = Some(task.clone());
                }
                TurnIntent::FollowUp
            } else if let (Some(active), Some(_)) = (
                &mut self.active,
                diagnostic.as_ref().filter(|parsed| !parsed.has_subject),
            ) {
                // 无独立新对象的排错追问沿用当前任务对象，并把排查诉求提升为当前有效动作。
                self.confirmed_action_at = None;
                active.action = Some(task.clone());
                TurnIntent::FollowUp
            } else if let Some(active) = self
                .active
                .as_mut()
                .filter(|_| is_dependent_workflow_action(&text, &task))
            {
                // 无独立业务对象的通用交付/执行/筛选指令依托当前任务对象，不得覆写原目标。
                self.confirmed_action_at = None;
                active.action = Some(task.clone());
                TurnIntent::FollowUp
            } else {
                let advances_concept_question = self.objective().is_some_and(is_concept_question)
                    && !is_concept_question(&task);
                let independent_request = request
                    .as_ref()
                    .is_some_and(|request| !request.continuation)
                    || diagnostic.as_ref().is_some_and(|parsed| parsed.has_subject)
                    || advances_concept_question;
                classify(&text, hint, independent_request)
            };
            self.grants
                .user_turn(&input, sequence, direction != TurnIntent::FollowUp);
            if direction != TurnIntent::FollowUp {
                self.confirmed_action_at = None;
                self.confirmation = Confirmation::default();
            }
            match direction {
                TurnIntent::Resume => {
                    if let Some(prior) = self.suspended.pop() {
                        self.active = Some(prior);
                    }
                }
                TurnIntent::FollowUp => {}
                TurnIntent::Suspend => {
                    if self.objective() != Some(&task) {
                        if let Some(prior) = self.active.replace(UserTask::new(task)) {
                            self.suspended.push(prior);
                        }
                    }
                }
                TurnIntent::Task | TurnIntent::Replace | TurnIntent::Unknown => {
                    if direction == TurnIntent::Replace {
                        self.suspended.clear();
                    }
                    if text == task {
                        adjacent_request = request
                            .filter(|request| request.unambiguous(&text))
                            .map(|request| request.verb);
                    }
                    self.active = Some(UserTask::new(task));
                }
            }
            if self.active.is_none() {
                self.active = Some(UserTask::new(text.clone()));
            }
            self.latest = Some(text);
        }
    }
}

fn explicit_lifecycle_intent(text: &str) -> Option<TurnIntent> {
    let lower = text.to_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| words.starts_with(prefix));
    if starts(&[
        "临时切换",
        "插个任务",
        "插入一个任务",
        "暂停",
        "暂时停",
        "put aside ",
        "pause ",
        "temporarily switch ",
    ]) {
        return Some(TurnIntent::Suspend);
    }
    if starts(&[
        "回到刚才",
        "回到原来",
        "恢复刚才",
        "继续之前",
        "go back to the previous",
        "resume the previous",
    ]) {
        return Some(TurnIntent::Resume);
    }
    if starts(&[
        "取消",
        "改主意",
        "改做",
        "改为",
        "instead ",
        "cancel ",
        "switch to ",
    ]) {
        return Some(TurnIntent::Replace);
    }
    None
}

/// 识别不含独立业务对象的流程交付、执行或范围筛选动作（如“落盘，开下个阶段”“按根因改吧，快速修复”）。
/// 只要出现任何未登记的领域词或标识符，立即返回 `false`，避免误拦带独立对象的新任务。
fn is_dependent_workflow_action(raw_text: &str, task: &str) -> bool {
    let lower = task.trim().to_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    if words.is_empty()
        || words.ends_with(['?', '？'])
        || affirmative(raw_text)
        || continues_existing_task(words)
        || is_status_inquiry(words)
        || matches!(words, "继续" | "开始" | "continue")
    {
        return false;
    }

    let mut rest = words;
    let mut saw_action = false;
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '，' | ','
                        | '。'
                        | '.'
                        | '！'
                        | '!'
                        | '；'
                        | ';'
                        | '、'
                        | '：'
                        | ':'
                        | '/'
                        | '+'
                        | '&'
                        | '（'
                        | '）'
                        | '('
                        | ')'
                )
        });
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first.is_ascii_alphanumeric() {
            let token = rest
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '\'' && ch != '_')
                .next()
                .unwrap_or_default();
            let after = rest.strip_prefix(token).unwrap_or_default();
            if DEPENDENT_WORKFLOW_ASCII_ACTIONS.contains(&token) {
                saw_action = true;
            } else if !DEPENDENT_WORKFLOW_ASCII_ARTIFACTS.contains(&token)
                && !DEPENDENT_WORKFLOW_ASCII_MODIFIERS.contains(&token)
            {
                return false;
            }
            rest = after;
            continue;
        }
        if let Some(after) = strip_longest_prefix(rest, DEPENDENT_WORKFLOW_CJK_ACTIONS) {
            saw_action = true;
            rest = after;
            continue;
        }
        if let Some(after) = strip_longest_prefix(rest, DEPENDENT_WORKFLOW_CJK_ARTIFACTS)
            .or_else(|| strip_longest_prefix(rest, DEPENDENT_WORKFLOW_CJK_MODIFIERS))
        {
            rest = after;
            continue;
        }
        return false;
    }
    saw_action
}

fn strip_longest_prefix<'a>(text: &'a str, candidates: &[&str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .filter_map(|prefix| text.strip_prefix(prefix).map(|after| (prefix.len(), after)))
        .max_by_key(|(length, _)| *length)
        .map(|(_, after)| after)
}

/// 无模型或缺少标注时只识别有明确语法标记的承接关系。明确改派优先于模型提示。
fn classify(text: &str, hint: Option<TurnIntent>, independent_request: bool) -> TurnIntent {
    if let Some(lifecycle) = explicit_lifecycle_intent(text) {
        return lifecycle;
    }
    let lower = text.to_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| words.starts_with(prefix));
    if affirmative(text)
        || continues_existing_task(words)
        || is_status_inquiry(words)
        || matches!(words, "继续" | "开始" | "continue")
        || starts(&[
            "就按",
            "好，按",
            "可以，做",
            "那就按",
            "继续原来",
            "按这个",
            "按上面",
        ])
        || (!independent_request
            && words.ends_with(['?', '？'])
            && !starts(&["请", "能否", "帮我", "can you ", "could you "]))
    {
        return TurnIntent::FollowUp;
    }
    // 模型可能把同一工作流中的下一步操作或故障排查标成跟进。
    // 当输入包含独立新对象或明确故障诊断请求时，推进为当前任务，避免旧动作回流。
    if hint == Some(TurnIntent::FollowUp) && independent_request {
        return TurnIntent::Task;
    }
    hint.unwrap_or(TurnIntent::Task)
}

fn is_concept_question(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let trimmed = lower.trim_end_matches(['?', '？', '。', '.', ' ']);
    CONCEPT_QUESTION_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
        || CONCEPT_QUESTION_SUFFIXES
            .iter()
            .any(|suffix| trimmed.ends_with(suffix))
}

fn is_status_inquiry(words: &str) -> bool {
    let trimmed = words.trim_end_matches(['?', '？']).trim();
    STATUS_INQUIRY_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

/// 匹配 ASCII 词边界或中文子串，避免短英文词（如 `hang`/`why`）误命中长词内部。
fn contains_cue(lower: &str, cue: &str) -> bool {
    if !cue.is_ascii() {
        return lower.contains(cue);
    }
    if cue.contains(' ') {
        let mut search_from = 0;
        while let Some(offset) = lower[search_from..].find(cue) {
            let start = search_from + offset;
            let end = start + cue.len();
            let left_ok = lower[..start]
                .chars()
                .next_back()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric());
            let right_ok = lower[end..]
                .chars()
                .next()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric());
            if left_ok && right_ok {
                return true;
            }
            search_from = start + 1;
        }
        return false;
    }
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '\'')
        .any(|word| word == cue)
}

/// 识别明确的故障/异常排查请求，并与无故障指向的旁支/方案追问区分开。
struct DiagnosticRequest {
    has_subject: bool,
}

impl DiagnosticRequest {
    fn parse(text: &str) -> Option<Self> {
        let lower = text.trim().to_lowercase();
        if lower.is_empty()
            || is_status_inquiry(&lower)
            || ["如果", "假如", "要是", "若", "if ", "what if "]
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            || DIAGNOSTIC_NEGATED_SYMPTOMS
                .iter()
                .any(|negated| contains_cue(&lower, negated))
        {
            return None;
        }
        let has_inquiry = DIAGNOSTIC_INQUIRY_CUES
            .iter()
            .any(|cue| contains_cue(&lower, cue));
        let has_failure = DIAGNOSTIC_FAILURE_CUES
            .iter()
            .any(|cue| contains_cue(&lower, cue));
        if !has_inquiry || !has_failure {
            return None;
        }
        Some(Self {
            has_subject: has_concrete_diagnostic_subject(&lower),
        })
    }
}

fn has_concrete_diagnostic_subject(lower: &str) -> bool {
    let mut residual = lower.to_owned();
    for phrase in DIAGNOSTIC_INQUIRY_CUES
        .iter()
        .chain(DIAGNOSTIC_FAILURE_CUES.iter())
        .chain(DIAGNOSTIC_SUBJECT_FILLERS.iter())
    {
        if !phrase.is_ascii() || phrase.contains(' ') {
            residual = residual.replace(phrase, " ");
        }
    }
    for token in residual.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '，' | ','
                    | '。'
                    | '！'
                    | '!'
                    | '？'
                    | '?'
                    | '；'
                    | ';'
                    | '：'
                    | ':'
                    | '（'
                    | '）'
                    | '('
                    | ')'
                    | '"'
                    | '“'
                    | '”'
                    | '`'
            )
    }) {
        let cleaned = token.trim_matches('.');
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.is_ascii() {
            let is_filler = DIAGNOSTIC_INQUIRY_CUES.contains(&cleaned)
                || DIAGNOSTIC_FAILURE_CUES.contains(&cleaned)
                || DIAGNOSTIC_SUBJECT_FILLERS.contains(&cleaned);
            if !is_filler && (cleaned.len() >= 2 || cleaned.chars().any(|ch| ch.is_ascii_digit())) {
                return true;
            }
        } else if cleaned.chars().count() >= 2 {
            return true;
        }
    }
    false
}

// 整句只指向已有任务时保留原动作。额外的宾语或改派分句仍交给正常分类。
fn continues_existing_task(words: &str) -> bool {
    let words = words.strip_prefix('请').unwrap_or(words).trim_start();
    let task_reference = |s: &str| {
        ["主", "当前", "原", "原来", "之前", "原先"]
            .iter()
            .filter_map(|prefix| s.strip_prefix(prefix))
            .any(|rest| matches!(rest.trim_start_matches('的'), "任务" | "工作" | "计划"))
    };
    if let Some(object) = words.strip_prefix("继续") {
        return task_reference(object.trim());
    }
    ["进行", "推进", "执行", "开展", "继续"]
        .iter()
        .filter_map(|verb| words.strip_suffix(verb))
        .any(|subject| {
            ["照常", "按计划", "按原计划", "按原安排", "继续", ""]
                .iter()
                .filter_map(|adverb| subject.strip_suffix(adverb))
                .any(task_reference)
        })
}

/// 只分析主用户的祈使句。动词与宾语分开判定，避免把代词和语气词作为新对象。
struct Request {
    verb: &'static str,
    has_object: bool,
    confirmation: bool,
    continuation: bool,
}

impl Request {
    fn parse(text: &str) -> Option<Self> {
        let lower = text.to_ascii_lowercase();
        let mut body = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
        if body.ends_with(['?', '？']) {
            return None;
        }
        // 维持前项的分句或句首短肯定词不提供新任务对象；仅解析紧随其后的动作请求，
        // 原始整句仍作为用户证据，不能把复合句当作单项确认。
        if let Some(after_affirmative) =
            super::user_confirmation::strip_leading_affirmative_clause(body)
        {
            body = after_affirmative;
        } else if let Some((first, next)) = body.split_once(['，', ',', '；', ';']) {
            let keep = ["都保留", "均保留", "不变", "照旧"]
                .iter()
                .any(|suffix| first.trim_end().ends_with(suffix));
            if keep && next.trim_start().starts_with("继续") {
                body = next.trim_start();
            }
        }
        for prefix in ["please ", "请", "帮我"] {
            body = body.strip_prefix(prefix).unwrap_or(body).trim_start();
        }
        let confirmed = body
            .strip_prefix("确认")
            .or_else(|| body.strip_prefix("confirm "));
        body = confirmed.unwrap_or(body).trim_start();
        let continuation = body.starts_with("继续");
        for prefix in ["重新", "再", "继续"] {
            body = body.strip_prefix(prefix).unwrap_or(body).trim_start();
        }
        let (verb, object) = REQUEST_ACTION_VERBS.iter().copied().find_map(|verb| {
            let rest = body.strip_prefix(verb)?;
            if verb.is_ascii() && !rest.is_empty() && !rest.starts_with(' ') {
                return None;
            }
            Some((verb, rest.trim()))
        })?;
        let object = object.trim_end_matches('吧').trim();
        let object = object
            .strip_prefix("一下")
            .or_else(|| object.strip_prefix('下'))
            .unwrap_or(object)
            .trim();
        let status_target = object
            .strip_prefix("the ")
            .or_else(|| object.strip_prefix("current "))
            .or_else(|| object.strip_prefix("当前"))
            .unwrap_or(object)
            .trim();
        if STATUS_INQUIRY_OBJECTS.contains(&status_target) {
            return None;
        }
        let has_object = !matches!(
            object,
            "" | "it"
                | "that"
                | "this"
                | "them"
                | "it again"
                | "它"
                | "它们"
                | "这个"
                | "那个"
                | "下"
        );
        Some(Self {
            verb,
            has_object,
            confirmation: confirmed.is_some(),
            continuation,
        })
    }

    // 多个对象、条件和转述均不足以自动清除待复核提示。
    fn unambiguous(&self, objective: &str) -> bool {
        let body = objective
            .trim_end_matches(['。', '.', '!', '！'])
            .to_ascii_lowercase();
        self.has_object
            && !self.confirmation
            && !self.continuation
            && !body.contains([
                '，', ',', '、', '；', ';', '。', '？', '?', '：', ':', '“', '”', '"',
            ])
            && ![
                "或", "和", "与", "且", "不", "没", "未", "前", "后再", "如果", "等我", "仅当",
                "除非", " and ", " or ", " if ", " not ", " unless ", " before ", " after ",
            ]
            .iter()
            .any(|marker| body.contains(marker))
    }
}
