//! 主任务只取自真实用户输入。模型可以说明本轮和现有任务的关系，不能提供替代正文。
use super::constants::{
    CONFIRMATION_PREFIX, LATEST_INPUT_PREFIX, MAX_PRIOR_USER_TRAIL_CHARS, MAX_PRIOR_USER_TURNS,
    MAX_SINGLE_PRIOR_TURN_CHARS, PRIOR_USER_TURNS_OMITTED_PREFIX, PRIOR_USER_TURN_PREFIX,
    PURE_CONTINUATION_PHRASES, REQUEST_ACTION_VERBS, REVALIDATE_OBJECTIVE, STATUS_INQUIRY_OBJECTS,
    STATUS_INQUIRY_PREFIXES, SUSPENDED_ACTION_PREFIX, SUSPENDED_FOLLOW_UP_PREFIX,
    SUSPENDED_PRIOR_OMITTED_PREFIX, SUSPENDED_PRIOR_TURN_PREFIX, SUSPENDED_TASK_PREFIX,
    TASK_ACTION_PREFIX, TASK_FOLLOW_UP_PREFIX,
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
        || super::constraint_history::is_display_line(&normalized, true)
    {
        return None;
    }
    Some(bound_prior_turn(&normalized))
}

struct UserTask {
    // 按时间顺序（旧到新）保留当前目标之前的实质性用户原话，避免新轮次推进擦除任务对象。
    prior_turns: Vec<String>,
    omitted_prior_turns: usize,
    objective: String,
    // 当前目标之后、按旧到新保留的实质性追问原话（不改变主目标与授权边界），
    // 下一次推进主目标时按真实时间序并入 prior_turns。
    follow_ups: Vec<String>,
    // 依赖本任务对象的最近一条无宾语用户动作。追问或进度回复不能覆盖它。
    action: Option<String>,
}

impl UserTask {
    fn new(objective: String) -> Self {
        Self {
            prior_turns: Vec::new(),
            omitted_prior_turns: 0,
            objective,
            follow_ups: Vec::new(),
            action: None,
        }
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

    fn push_follow_up(&mut self, raw: &str) {
        let Some(bounded) = sanitize_trail_turn(raw) else {
            return;
        };
        if bounded == self.objective
            || self.follow_ups.last().map(String::as_str) == Some(bounded.as_str())
        {
            return;
        }
        self.follow_ups.push(bounded);
        self.enforce_trail_bounds();
    }

    fn enforce_trail_bounds(&mut self) {
        while self.prior_turns.len() + self.follow_ups.len() > MAX_PRIOR_USER_TURNS
            || self.total_trail_chars() > MAX_PRIOR_USER_TRAIL_CHARS
        {
            if self.prior_turns.len() > 1 {
                // 优先保留索引 0（首轮锚点）与最近轮次，从最早的中间轮次开始裁剪。
                self.prior_turns.remove(1);
            } else if self.follow_ups.len() > 1 {
                // 保留首轮锚点与最近追问，从最早的追问开始裁剪。
                self.follow_ups.remove(0);
            } else if !self.prior_turns.is_empty() {
                self.prior_turns.remove(0);
            } else if !self.follow_ups.is_empty() {
                self.follow_ups.remove(0);
            } else {
                break;
            }
            self.omitted_prior_turns = self.omitted_prior_turns.saturating_add(1);
        }
    }

    fn total_trail_chars(&self) -> usize {
        self.prior_turns
            .iter()
            .chain(self.follow_ups.iter())
            .map(|turn| turn.chars().count())
            .sum()
    }

    fn advance_to(&mut self, next_objective: String) {
        if self.objective != next_objective {
            let previous = std::mem::replace(&mut self.objective, next_objective);
            self.push_prior_turn(&previous);
            let pending_follow_ups = std::mem::take(&mut self.follow_ups);
            for follow_up in pending_follow_ups {
                if follow_up != self.objective {
                    self.push_prior_turn(&follow_up);
                }
            }
        }
        self.action = None;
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
            } else if let Some(prior) = line.strip_prefix(SUSPENDED_PRIOR_TURN_PREFIX) {
                if let Some(task) = state.suspended.last_mut() {
                    task.push_prior_turn(prior);
                }
            } else if let Some(omitted) = line.strip_prefix(SUSPENDED_PRIOR_OMITTED_PREFIX) {
                if let (Some(task), Ok(count)) =
                    (state.suspended.last_mut(), omitted.trim().parse::<usize>())
                {
                    task.omitted_prior_turns = task.omitted_prior_turns.saturating_add(count);
                }
            } else if let Some(follow_up) = line.strip_prefix(SUSPENDED_FOLLOW_UP_PREFIX) {
                if let Some(task) = state.suspended.last_mut() {
                    task.push_follow_up(follow_up);
                }
            } else if let Some(action) = line.strip_prefix(SUSPENDED_ACTION_PREFIX) {
                if let Some(task) = state.suspended.last_mut() {
                    task.action = Some(action.to_owned());
                }
            } else if let Some(prior) = line.strip_prefix(PRIOR_USER_TURN_PREFIX) {
                if let Some(task) = state.active.as_mut() {
                    task.push_prior_turn(prior);
                }
            } else if let Some(omitted) = line.strip_prefix(PRIOR_USER_TURNS_OMITTED_PREFIX) {
                if let (Some(task), Ok(count)) =
                    (state.active.as_mut(), omitted.trim().parse::<usize>())
                {
                    task.omitted_prior_turns = task.omitted_prior_turns.saturating_add(count);
                }
            } else if let Some(follow_up) = line.strip_prefix(TASK_FOLLOW_UP_PREFIX) {
                if let Some(task) = state.active.as_mut() {
                    task.push_follow_up(follow_up);
                }
            } else if let Some(action) = line.strip_prefix(TASK_ACTION_PREFIX) {
                if let Some(task) = state.active.as_mut() {
                    task.action = Some(action.to_owned());
                }
            } else if let Some(input) = line.strip_prefix(LATEST_INPUT_PREFIX) {
                if !super::constraint_history::is_display_line(input, true) {
                    state.latest = Some(input.to_owned());
                }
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

    /// 结合当前活动任务与最近有效无宾语动作生成下一步，避免过时目标覆盖已推进动作。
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

    fn active_last_follow_up(&self) -> Option<&str> {
        self.active.as_ref()?.follow_ups.last().map(String::as_str)
    }

    pub(super) fn is_state_line(line: &str) -> bool {
        let line = line.trim_start().trim_start_matches("- ").trim_start();
        line.starts_with(LATEST_INPUT_PREFIX)
            || line.starts_with(PRIOR_USER_TURN_PREFIX)
            || line.starts_with(PRIOR_USER_TURNS_OMITTED_PREFIX)
            || line.starts_with(TASK_FOLLOW_UP_PREFIX)
            || line.starts_with(TASK_ACTION_PREFIX)
            || line.starts_with(SUSPENDED_ACTION_PREFIX)
            || line.starts_with(SUSPENDED_PRIOR_TURN_PREFIX)
            || line.starts_with(SUSPENDED_PRIOR_OMITTED_PREFIX)
            || line.starts_with(SUSPENDED_FOLLOW_UP_PREFIX)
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
            encode_prior_turns(
                &mut context,
                task,
                SUSPENDED_PRIOR_TURN_PREFIX,
                SUSPENDED_PRIOR_OMITTED_PREFIX,
                SUSPENDED_FOLLOW_UP_PREFIX,
            );
            if let Some(action) = &task.action {
                context.push(format!("{SUSPENDED_ACTION_PREFIX}{action}"));
            }
        }
        if let Some(active) = &self.active {
            encode_prior_turns(
                &mut context,
                active,
                PRIOR_USER_TURN_PREFIX,
                PRIOR_USER_TURNS_OMITTED_PREFIX,
                TASK_FOLLOW_UP_PREFIX,
            );
            if let Some(action) = active.action.as_deref() {
                context.push(format!("{TASK_ACTION_PREFIX}{action}"));
            }
        }
        if let Some(input) = self.latest.as_deref().filter(|input| {
            Some(*input) != self.objective()
                && Some(*input) != self.active_action()
                && self.active_last_follow_up() != Some(*input)
                && !super::constraint_history::is_display_line(input, true)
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
            let explicit_lifecycle = explicit_lifecycle_intent(&text);
            let control_follow_up = self.active.is_some()
                && (super::user_rules::rule_change_only(&text)
                    || is_control_follow_up(&text, &task));
            let objectless_action = self.active.is_some()
                && !control_follow_up
                && explicit_lifecycle.is_none()
                && request.as_ref().is_some_and(|parsed| !parsed.has_object);
            let direction = if control_follow_up {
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
                active.action = Some(task.clone());
                TurnIntent::FollowUp
            } else {
                let independent_request = request
                    .as_ref()
                    .is_some_and(|request| !request.continuation);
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
                TurnIntent::FollowUp => {
                    if !control_follow_up && !objectless_action {
                        if let Some(active) = &mut self.active {
                            active.push_follow_up(&task);
                        }
                    }
                }
                TurnIntent::Suspend => {
                    if self.objective() != Some(&task) {
                        if let Some(prior) = self.active.replace(UserTask::new(task)) {
                            self.suspended.push(prior);
                        }
                    }
                }
                TurnIntent::Replace => {
                    self.suspended.clear();
                    if text == task {
                        adjacent_request = request
                            .filter(|request| request.unambiguous(&text))
                            .map(|request| request.verb);
                    }
                    self.active = Some(UserTask::new(task));
                }
                TurnIntent::Task | TurnIntent::Unknown => {
                    if text == task {
                        adjacent_request = request
                            .filter(|request| request.unambiguous(&text))
                            .map(|request| request.verb);
                    }
                    match &mut self.active {
                        Some(active) => active.advance_to(task),
                        None => self.active = Some(UserTask::new(task)),
                    }
                }
            }
            if self.active.is_none() {
                self.active = Some(UserTask::new(text.clone()));
            }
            self.latest = Some(text);
        }
    }
}

fn encode_prior_turns(
    context: &mut Vec<String>,
    task: &UserTask,
    turn_prefix: &str,
    omitted_prefix: &str,
    follow_up_prefix: &str,
) {
    for (index, prior) in task.prior_turns.iter().enumerate() {
        context.push(format!("{turn_prefix}{prior}"));
        if index == 0 && task.omitted_prior_turns > 0 {
            context.push(format!("{omitted_prefix}{}", task.omitted_prior_turns));
        }
    }
    if task.prior_turns.is_empty() && task.omitted_prior_turns > 0 {
        context.push(format!("{omitted_prefix}{}", task.omitted_prior_turns));
    }
    for follow_up in &task.follow_ups {
        context.push(format!("{follow_up_prefix}{follow_up}"));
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

fn is_pure_continuation(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    PURE_CONTINUATION_PHRASES.contains(&words)
}

/// 纯控制/确认/续接/状态询问不引入新的业务对象，不应写入追问轨迹。
fn is_control_follow_up(raw_text: &str, task: &str) -> bool {
    let lower = raw_text.to_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| words.starts_with(prefix));
    is_pure_continuation(task)
        || affirmative(raw_text)
        || continues_existing_task(words)
        || is_status_inquiry(words)
        || starts(&[
            "就按",
            "好，按",
            "可以，做",
            "那就按",
            "继续原来",
            "按这个",
            "按上面",
        ])
}

/// 无模型或缺少标注时只识别有明确语法标记的承接关系。明确改派优先于模型提示。
fn classify(text: &str, hint: Option<TurnIntent>, independent_request: bool) -> TurnIntent {
    if let Some(lifecycle) = explicit_lifecycle_intent(text) {
        return lifecycle;
    }
    let lower = text.to_lowercase();
    let words = lower.trim_end_matches(['。', '!', '！', '.', ' ', '，', ',']);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| words.starts_with(prefix));
    if is_control_follow_up(text, text) {
        return TurnIntent::FollowUp;
    }
    if hint == Some(TurnIntent::FollowUp) && independent_request {
        return TurnIntent::Task;
    }
    if hint.is_none()
        && !independent_request
        && words.ends_with(['?', '？'])
        && !starts(&["请", "能否", "帮我", "can you ", "could you "])
    {
        return TurnIntent::FollowUp;
    }
    hint.unwrap_or(TurnIntent::Task)
}

fn is_status_inquiry(words: &str) -> bool {
    let trimmed = words.trim_end_matches(['?', '？']).trim();
    STATUS_INQUIRY_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

// 整句只指向已有任务时保留原动作。额外的宾语或改派分句仍交给正常分类。
fn continues_existing_task(words: &str) -> bool {
    let words = words.strip_prefix('请').unwrap_or(words).trim_start();
    let task_reference = |text: &str| {
        ["主", "当前", "原", "原来", "之前", "原先"]
            .iter()
            .filter_map(|prefix| text.strip_prefix(prefix))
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
