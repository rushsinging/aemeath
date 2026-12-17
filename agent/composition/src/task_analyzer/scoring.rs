//! System One 候选评分：只对既有目标的暂停、恢复、取消判断评分。
//!
//! 评分器不具备自由文本目标提取能力，也不直接修改任务状态。它把脱敏后的
//! 批次渲染为纯文本（NEVER 发送 JSON），通过一次批量评分收集目标选择、
//! 动作选择、指令明确性与强度，全部信号通过阈值后才返回一个带真实用户来源
//! 的 `SetGoal` 命令；否则返回明确的 `NoChange`。

use runtime::composition::{AnalysisBatch, Decision, Fact, GoalView, WorkView};
use sdk::task::TaskAnalysisReason as Reason;
use std::collections::HashSet;
use systemone::{NoulCriteria, ScoringAnswer, ScoringPort, ScoringQuestion, ScoringState};
use task::tracking::{Change, GoalId, GoalRef, GoalStatus, Operation, SourceKind};
use task::TaskStatusData;

mod constants;
use constants::*;

/// 评分候选只能来自既有、仍可暂停/恢复/取消的目标；不提供目标提取能力。
pub(super) fn eligible(batch: &AnalysisBatch) -> bool {
    candidates_and_request(batch).is_some()
}

/// 整个评分输入的 UTF-8 字节保守上限，包含状态正文、问题说明与全部选项。
pub(super) fn input_tokens(batch: &AnalysisBatch) -> u32 {
    let candidates = candidate_goals(batch);
    let request = authoritative_request(batch);
    let state = render_state(batch, &candidates, request);
    let mut bytes = state.len().saturating_add(REQUEST_ENVELOPE_BYTES);
    bytes = bytes.saturating_add(question_text_bytes(TARGET_CHOICE_INSTRUCTIONS));
    for option in target_options(&candidates) {
        bytes = bytes.saturating_add(option_bytes(&option.key, &option.description));
    }
    bytes = bytes.saturating_add(question_text_bytes(ACTION_CHOICE_INSTRUCTIONS));
    for (key, description) in ACTION_OPTIONS {
        bytes = bytes.saturating_add(option_bytes(key, description));
    }
    bytes = bytes.saturating_add(question_text_bytes(NOUL_INSTRUCTIONS));
    bytes = bytes.saturating_add(option_bytes("", NOUL_WHEN_TRUE));
    bytes = bytes.saturating_add(option_bytes("", NOUL_WHEN_FALSE));
    bytes = bytes.saturating_add(question_text_bytes(STRENGTH_INSTRUCTIONS));
    for level in STRENGTH_LEVELS {
        bytes = bytes.saturating_add(option_bytes("", level));
    }
    u32::try_from(bytes).unwrap_or(u32::MAX)
}

/// 一次批量评分；无候选或来源不唯一时明确受限，不尝试生成目标或标题。
pub(super) async fn analyze(
    port: &dyn ScoringPort,
    batch: &AnalysisBatch,
) -> Result<Decision, Reason> {
    let input = prepare(batch).ok_or(Reason::ScoringOnly)?;
    let answers = port
        .answer(&input.state, &input.questions)
        .await
        .map_err(|error| match error.kind() {
            systemone::UnavailableKind::Timeout => Reason::Timeout,
            systemone::UnavailableKind::Schema => Reason::InvalidResponse,
            _ => Reason::Unavailable,
        })?;
    let parsed = interpret_answers(&answers, &input)?;
    #[cfg(test)]
    if std::env::var_os("AEMEATH_TASK_SCORE_DIAGNOSTICS").is_some() {
        #[allow(clippy::print_stderr)]
        {
            eprintln!("target={:?} p={:.3} action={:?} p={:.3} explicit={:.3} strength={:.3} confidence={:.3}", parsed.target, parsed.target_confidence, parsed.action, parsed.action_confidence, parsed.explicit_probability, parsed.strength_score, parsed.strength_confidence);
        }
    }
    Ok(decide(parsed, batch))
}

struct TargetOption {
    key: String,
    goal: Option<GoalId>,
    description: String,
}

struct ScoringInput {
    state: ScoringState,
    questions: Vec<ScoringQuestion>,
    targets: Vec<TargetOption>,
}

#[cfg_attr(test, derive(Debug))]
enum TargetPick {
    Goal(GoalId),
    Uncertain,
}

#[cfg_attr(test, derive(Debug))]
enum ActionPick {
    NoAction,
    Pause,
    Resume,
    Cancel,
    Uncertain,
}

enum RequestedAction {
    Pause,
    Resume,
    Cancel,
}

struct ParsedAnswers {
    target: TargetPick,
    target_confidence: f64,
    action: ActionPick,
    action_confidence: f64,
    explicit_probability: f64,
    strength_score: f64,
    strength_confidence: f64,
}

fn prepare(batch: &AnalysisBatch) -> Option<ScoringInput> {
    let (candidates, request) = candidates_and_request(batch)?;
    let targets = target_options(&candidates);
    let questions = build_questions(&targets)?;
    let state = ScoringState::new(render_state(batch, &candidates, Some(request)))?
        .require_complete_distribution();
    Some(ScoringInput {
        state,
        questions,
        targets,
    })
}

/// 真实用户请求必须唯一且非空；只接受活跃或暂停的既有目标。
fn candidates_and_request(batch: &AnalysisBatch) -> Option<(Vec<&GoalView>, &Fact)> {
    let request = authoritative_request(batch)?;
    let candidates = candidate_goals(batch);
    if candidates.is_empty() || candidates.len() + 1 > ScoringQuestion::CHOICE_CRITERIA_MAX {
        return None;
    }
    let mut seen = HashSet::with_capacity(candidates.len());
    if !candidates.iter().all(|goal| seen.insert(goal.id)) {
        return None;
    }
    Some((candidates, request))
}

fn candidate_goals(batch: &AnalysisBatch) -> Vec<&GoalView> {
    batch
        .goals
        .iter()
        .filter(|goal| matches!(goal.status, GoalStatus::Active | GoalStatus::Paused))
        .collect()
}

fn authoritative_request(batch: &AnalysisBatch) -> Option<&Fact> {
    let mut requests = batch
        .facts
        .iter()
        .filter(|fact| fact.source.kind == SourceKind::UserRequest);
    let request = requests.next()?;
    if requests.next().is_some() {
        return None;
    }
    let has_event = !request.source.event.trim().is_empty();
    let has_summary = !request.source.summary.trim().is_empty();
    (has_event && has_summary).then_some(request)
}

fn target_options(candidates: &[&GoalView]) -> Vec<TargetOption> {
    let mut options = Vec::with_capacity(candidates.len() + 1);
    for goal in candidates {
        options.push(TargetOption {
            key: goal_key(goal.id),
            goal: Some(goal.id),
            description: goal_option_description(goal),
        });
    }
    options.push(TargetOption {
        key: UNCERTAIN_KEY.to_owned(),
        goal: None,
        description: TARGET_UNCERTAIN_DESCRIPTION.to_owned(),
    });
    options
}

fn build_questions(targets: &[TargetOption]) -> Option<Vec<ScoringQuestion>> {
    let target_criteria = targets
        .iter()
        .map(|target| (target.key.clone(), target.description.clone()))
        .collect();
    let target = ScoringQuestion::choice(TARGET_CHOICE_INSTRUCTIONS, target_criteria).ok()?;
    let action_criteria = ACTION_OPTIONS
        .iter()
        .map(|(key, description)| ((*key).to_owned(), (*description).to_owned()))
        .collect();
    let action = ScoringQuestion::choice(ACTION_CHOICE_INSTRUCTIONS, action_criteria).ok()?;
    let noul_criteria = NoulCriteria::new(NOUL_WHEN_TRUE, NOUL_WHEN_FALSE)?;
    let explicit = ScoringQuestion::noul(NOUL_INSTRUCTIONS, Some(noul_criteria))?;
    let levels = STRENGTH_LEVELS
        .iter()
        .map(|level| (*level).to_owned())
        .collect();
    let strength = ScoringQuestion::score(STRENGTH_INSTRUCTIONS, levels).ok()?;
    Some(vec![target, action, explicit, strength])
}

fn render_state(batch: &AnalysisBatch, candidates: &[&GoalView], request: Option<&Fact>) -> String {
    let mut state = String::new();
    state.push_str("Task context in prose.\n");
    state.push_str("User request: ");
    match request {
        Some(fact) => state.push_str(fact.source.summary.trim()),
        None => state.push_str("none"),
    }
    if let Some(focus) = batch.focus {
        state.push_str("\nFocused goal (hint): ");
        state.push_str(&goal_key(focus));
    }
    state.push_str("\nLater requests (context only):\n");
    if batch.later_requests.is_empty() {
        state.push_str("- none\n");
    } else {
        for later in &batch.later_requests {
            state.push_str("- ");
            state.push_str(later.trim());
            state.push('\n');
        }
    }
    if batch.later_requests_omitted {
        state.push_str("Some later requests were omitted; only no change is allowed.\n");
    }
    state.push_str("Goals:\n");
    if batch.goals.is_empty() {
        state.push_str("- none\n");
    } else {
        for goal in &batch.goals {
            let selectable = candidates.iter().any(|candidate| candidate.id == goal.id);
            let role = if selectable {
                "candidate"
            } else {
                "not an action candidate"
            };
            state.push_str(&format!(
                "- {} [{}, {}]: {}\n",
                goal_key(goal.id),
                goal_status_label(goal.status),
                role,
                goal.description.trim()
            ));
            for criterion in &goal.criteria {
                state.push_str("  criterion: ");
                state.push_str(criterion.trim());
                state.push('\n');
            }
        }
    }
    state.push_str("Work items:\n");
    if batch.tasks.is_empty() {
        state.push_str("- none\n");
    } else {
        for work in &batch.tasks {
            state.push_str(&work_item_line(work));
        }
    }
    // Tool and assistant prose must never influence the user's requested status.
    state
}

fn work_item_line(work: &WorkView) -> String {
    format!(
        "- task {} -> {} [{}]: {}\n",
        work.id.get(),
        goal_key(work.goal),
        task_status_label(work.status),
        work.subject.trim()
    )
}

fn goal_option_description(goal: &GoalView) -> String {
    let description = goal.description.trim();
    if description.is_empty() {
        format!(
            "Goal {} is {}.",
            goal_key(goal.id),
            goal_status_label(goal.status)
        )
    } else {
        format!(
            "Goal {} is {}: {}.",
            goal_key(goal.id),
            goal_status_label(goal.status),
            description
        )
    }
}

fn goal_key(id: GoalId) -> String {
    format!("goal-{}", id.0)
}

fn goal_status_label(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Paused => "paused",
        GoalStatus::Completed => "completed",
        GoalStatus::Cancelled => "cancelled",
    }
}

fn task_status_label(status: TaskStatusData) -> &'static str {
    match status {
        TaskStatusData::Pending => "pending",
        TaskStatusData::InProgress => "in progress",
        TaskStatusData::Completed => "completed",
        TaskStatusData::Deleted => "deleted",
    }
}

fn question_text_bytes(instructions: &str) -> usize {
    instructions.len().saturating_add(QUESTION_ENVELOPE_BYTES)
}

fn option_bytes(key: &str, description: &str) -> usize {
    key.len()
        .saturating_add(description.len())
        .saturating_add(OPTION_ENVELOPE_BYTES)
}

fn interpret_answers(
    answers: &[ScoringAnswer],
    input: &ScoringInput,
) -> Result<ParsedAnswers, Reason> {
    let [target_answer, action_answer, explicit_answer, strength_answer] = answers else {
        return Err(Reason::InvalidResponse);
    };
    let (target, target_confidence) = parse_target_answer(target_answer, &input.targets)?;
    let (action, action_confidence) = parse_action_answer(action_answer)?;
    let explicit_probability = parse_noul_answer(explicit_answer)?;
    let (strength_score, strength_confidence) =
        parse_score_answer(strength_answer, STRENGTH_LEVELS.len())?;
    Ok(ParsedAnswers {
        target,
        target_confidence,
        action,
        action_confidence,
        explicit_probability,
        strength_score,
        strength_confidence,
    })
}

fn parse_target_answer(
    answer: &ScoringAnswer,
    targets: &[TargetOption],
) -> Result<(TargetPick, f64), Reason> {
    let offered: Vec<&str> = targets.iter().map(|option| option.key.as_str()).collect();
    let (choice, confidence) = validate_choice(answer, &offered).ok_or(Reason::InvalidResponse)?;
    let option = targets
        .iter()
        .find(|option| option.key.as_str() == choice)
        .ok_or(Reason::InvalidResponse)?;
    let target = match option.goal {
        Some(goal) => TargetPick::Goal(goal),
        None => TargetPick::Uncertain,
    };
    Ok((target, confidence))
}

fn parse_action_answer(answer: &ScoringAnswer) -> Result<(ActionPick, f64), Reason> {
    let offered: Vec<&str> = ACTION_OPTIONS.iter().map(|(key, _)| *key).collect();
    let (choice, confidence) = validate_choice(answer, &offered).ok_or(Reason::InvalidResponse)?;
    let action = match choice {
        ACTION_NO_ACTION_KEY => ActionPick::NoAction,
        ACTION_PAUSE_KEY => ActionPick::Pause,
        ACTION_RESUME_KEY => ActionPick::Resume,
        ACTION_CANCEL_KEY => ActionPick::Cancel,
        UNCERTAIN_KEY => ActionPick::Uncertain,
        _ => return Err(Reason::InvalidResponse),
    };
    Ok((action, confidence))
}

fn parse_noul_answer(answer: &ScoringAnswer) -> Result<f64, Reason> {
    match answer {
        ScoringAnswer::Noul { p_true, .. } if finite_unit(*p_true) => Ok(*p_true),
        _ => Err(Reason::InvalidResponse),
    }
}

fn parse_score_answer(answer: &ScoringAnswer, level_count: usize) -> Result<(f64, f64), Reason> {
    let ScoringAnswer::Score {
        score,
        probabilities,
        confidence,
        ..
    } = answer
    else {
        return Err(Reason::InvalidResponse);
    };
    if level_count < 2
        || probabilities.len() != level_count
        || probabilities
            .iter()
            .any(|probability| !finite_unit(*probability))
        || !finite_unit(*confidence)
    {
        return Err(Reason::InvalidResponse);
    }
    let max_score = (level_count - 1) as f64;
    if !score.is_finite() || *score < 0.0 || *score > max_score + SCORE_TOLERANCE {
        return Err(Reason::InvalidResponse);
    }
    let expected: f64 = probabilities
        .iter()
        .enumerate()
        .map(|(i, p)| i as f64 * p)
        .sum();
    if (probabilities.iter().sum::<f64>() - 1.0).abs() > SCORE_TOLERANCE
        || (expected - score).abs() > SCORE_TOLERANCE
    {
        return Err(Reason::InvalidResponse);
    }
    Ok((expected, *confidence))
}

fn validate_choice<'a>(answer: &'a ScoringAnswer, offered: &[&str]) -> Option<(&'a str, f64)> {
    let ScoringAnswer::Choice {
        choice,
        probabilities,
        confidence,
        ..
    } = answer
    else {
        return None;
    };
    if probabilities.is_empty() || !finite_unit(*confidence) || !offered.contains(&choice.as_str())
    {
        return None;
    }
    let mut seen = HashSet::with_capacity(probabilities.len());
    let mut chosen = None;
    let mut other = 0.0_f64;
    let mut total = 0.0;
    for (key, probability) in probabilities {
        if !offered.contains(&key.as_str())
            || !seen.insert(key.as_str())
            || !finite_unit(*probability)
        {
            return None;
        }
        total += probability;
        if key == choice {
            chosen = Some(*probability);
        } else {
            other = other.max(*probability);
        }
    }
    let chosen = chosen?;
    (chosen > other && seen.len() == offered.len() && (total - 1.0).abs() <= SCORE_TOLERANCE)
        .then_some((choice.as_str(), confidence.min(chosen)))
}

fn finite_unit(value: f64) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn decide(parsed: ParsedAnswers, batch: &AnalysisBatch) -> Decision {
    let TargetPick::Goal(goal_id) = parsed.target else {
        return Decision::NoChange;
    };
    let requested = match parsed.action {
        ActionPick::Pause => RequestedAction::Pause,
        ActionPick::Resume => RequestedAction::Resume,
        ActionPick::Cancel => RequestedAction::Cancel,
        ActionPick::NoAction | ActionPick::Uncertain => return Decision::NoChange,
    };
    if parsed.target_confidence < MIN_CHOICE_CONFIDENCE
        || parsed.action_confidence < MIN_CHOICE_CONFIDENCE
        || parsed.explicit_probability < MIN_EXPLICIT_INSTRUCTION_PROBABILITY
        || parsed.strength_confidence < MIN_STRENGTH_CONFIDENCE
        || parsed.strength_score < MIN_STRENGTH_SCORE
    {
        return Decision::NoChange;
    }
    if batch.later_requests_omitted {
        return Decision::NoChange;
    }
    let Some(goal) = batch.goals.iter().find(|goal| {
        goal.id == goal_id && matches!(goal.status, GoalStatus::Active | GoalStatus::Paused)
    }) else {
        return Decision::NoChange;
    };
    let Some(next_status) = next_goal_status(goal.status, requested) else {
        return Decision::NoChange;
    };
    let Some(request) = authoritative_request(batch) else {
        return Decision::NoChange;
    };
    Decision::Changes(vec![Operation {
        source: request.source.event.clone(),
        change: Change::SetGoal(GoalRef::Existing(goal.id), next_status),
    }])
}

fn next_goal_status(current: GoalStatus, action: RequestedAction) -> Option<GoalStatus> {
    match (current, action) {
        (GoalStatus::Active, RequestedAction::Pause) => Some(GoalStatus::Paused),
        (GoalStatus::Paused, RequestedAction::Resume) => Some(GoalStatus::Active),
        (GoalStatus::Active | GoalStatus::Paused, RequestedAction::Cancel) => {
            Some(GoalStatus::Cancelled)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
