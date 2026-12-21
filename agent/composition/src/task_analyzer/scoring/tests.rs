//! System One 候选评分的确定性评分桩测试：反问、不确定、无候选、多个目标、
//! 状态迁移、畸形回答与服务失败。

use super::*;
use runtime::composition::{AnalysisBatch, Decision, Fact, GoalView, WorkView};
use sdk::task::TaskAnalysisReason as Reason;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use systemone::{
    CalibrationLevel, ScoringAnswer, ScoringPort, ScoringQuestion, ScoringState,
    ScoringUnavailable, UnavailableKind,
};
use task::tracking::{Change, GoalId, GoalRef, GoalStatus, Operation, Source, SourceKind};
use task::{TaskIdData, TaskRevisionData, TaskStatusData};

type ScoringResponse = dyn Fn(&ScoringState, &[ScoringQuestion]) -> Result<Vec<ScoringAnswer>, ScoringUnavailable>
    + Send
    + Sync;

struct StubScoring {
    calls: AtomicUsize,
    seen_state: Mutex<String>,
    seen_questions: Mutex<Vec<ScoringQuestion>>,
    response: Box<ScoringResponse>,
}

impl StubScoring {
    fn new(
        response: impl Fn(&ScoringState, &[ScoringQuestion]) -> Result<Vec<ScoringAnswer>, ScoringUnavailable>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            seen_state: Mutex::new(String::new()),
            seen_questions: Mutex::new(Vec::new()),
            response: Box::new(response),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen_state(&self) -> String {
        self.seen_state.lock().expect("测试状态锁不应中毒").clone()
    }

    fn seen_questions(&self) -> Vec<ScoringQuestion> {
        self.seen_questions
            .lock()
            .expect("测试问题锁不应中毒")
            .clone()
    }
}

#[async_trait::async_trait]
impl ScoringPort for StubScoring {
    async fn answer(
        &self,
        state: &ScoringState,
        questions: &[ScoringQuestion],
    ) -> Result<Vec<ScoringAnswer>, ScoringUnavailable> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.seen_state.lock().expect("测试状态锁不应中毒") = state.as_str().to_owned();
        *self.seen_questions.lock().expect("测试问题锁不应中毒") = questions.to_vec();
        (self.response)(state, questions)
    }
}

fn stub_answers(
    questions: &[ScoringQuestion],
    target_key: &str,
    action_key: &str,
    explicit_p_true: f64,
    strength_score: f64,
    confidence: f64,
) -> Vec<ScoringAnswer> {
    let mut answers = Vec::with_capacity(questions.len());
    for question in questions {
        match question {
            ScoringQuestion::Choice { criteria, .. } => {
                let is_action = criteria
                    .iter()
                    .any(|(key, _)| key.as_str() == ACTION_PAUSE_KEY);
                let chosen = if is_action { action_key } else { target_key };
                let remaining = criteria.len().saturating_sub(1);
                let rest = if remaining == 0 {
                    0.0
                } else {
                    0.1 / remaining as f64
                };
                let probabilities: Vec<(String, f64)> = criteria
                    .iter()
                    .map(|(key, _)| {
                        let probability = if key.as_str() == chosen { 0.9 } else { rest };
                        (key.clone(), probability)
                    })
                    .collect();
                answers.push(
                    ScoringAnswer::choice(chosen, probabilities, confidence, CalibrationLevel::Raw)
                        .expect("测试桩选择键必须属于问题选项"),
                );
            }
            ScoringQuestion::Noul { .. } => {
                answers.push(
                    ScoringAnswer::noul(explicit_p_true, CalibrationLevel::Raw)
                        .expect("测试桩概率必须在合法区间"),
                );
            }
            ScoringQuestion::Score { levels, .. } => {
                let mut probabilities = vec![0.0; levels.len()];
                let index = (strength_score.floor() as usize).min(levels.len() - 1);
                probabilities[index] = 1.0 - strength_score.fract();
                if index + 1 < levels.len() {
                    probabilities[index + 1] = strength_score.fract();
                }
                answers.push(
                    ScoringAnswer::score(
                        strength_score,
                        probabilities,
                        confidence,
                        CalibrationLevel::Raw,
                    )
                    .expect("测试桩强度分数必须合法"),
                );
            }
        }
    }
    answers
}

fn port_for(
    target_key: &'static str,
    action_key: &'static str,
    explicit_p_true: f64,
    strength_score: f64,
    confidence: f64,
) -> StubScoring {
    StubScoring::new(move |_state, questions| {
        Ok(stub_answers(
            questions,
            target_key,
            action_key,
            explicit_p_true,
            strength_score,
            confidence,
        ))
    })
}

fn goal(id: u64, description: &str, status: GoalStatus) -> GoalView {
    goal_with_criteria(id, description, &["完成目标"], status)
}

fn goal_with_criteria(
    id: u64,
    description: &str,
    criteria: &[&str],
    status: GoalStatus,
) -> GoalView {
    GoalView {
        id: GoalId(id),
        description: description.to_owned(),
        criteria: criteria.iter().map(|item| (*item).to_owned()).collect(),
        status,
        requirement: TaskRevisionData::new(1),
    }
}

fn work(id: u64, goal_id: u64, subject: &str, status: TaskStatusData) -> WorkView {
    WorkView {
        id: TaskIdData::new(id),
        goal: GoalId(goal_id),
        subject: subject.to_owned(),
        status,
        phase: status.into(),
    }
}

fn user_request_fact(event: &str, summary: &str) -> Fact {
    Fact {
        source: Source {
            event: event.to_owned(),
            kind: SourceKind::UserRequest,
            summary: summary.to_owned(),
        },
        run: "run:1".to_owned(),
        execution: None,
        urgent: true,
    }
}

fn model_fact(event: &str, summary: &str) -> Fact {
    Fact {
        source: Source {
            event: event.to_owned(),
            kind: SourceKind::ModelReport,
            summary: summary.to_owned(),
        },
        run: "run:1".to_owned(),
        execution: None,
        urgent: false,
    }
}

fn batch(goals: Vec<GoalView>, tasks: Vec<WorkView>, facts: Vec<Fact>) -> AnalysisBatch {
    AnalysisBatch {
        goals,
        focus: None,
        tasks,
        base: TaskRevisionData::new(7),
        first: 3,
        through: 5,
        later_requests: Vec::new(),
        later_requests_omitted: false,
        facts,
    }
}

fn single_active_batch() -> AnalysisBatch {
    batch(
        vec![goal(1, "修复登录", GoalStatus::Active)],
        vec![work(10, 1, "修改凭据刷新逻辑", TaskStatusData::InProgress)],
        vec![user_request_fact("run:1:step:1:user:0:0", "先暂停登录修复")],
    )
}

fn two_active_goals_batch() -> AnalysisBatch {
    batch(
        vec![
            goal_with_criteria(1, "修复登录", &["回归测试通过"], GoalStatus::Active),
            goal_with_criteria(2, "排查启动性能", &["采集冷启动样本"], GoalStatus::Active),
        ],
        vec![
            work(10, 1, "修改凭据刷新逻辑", TaskStatusData::InProgress),
            work(11, 2, "采集启动样本", TaskStatusData::Pending),
        ],
        vec![
            model_fact("run:1:step:1:assistant:0:0", "正在排查登录问题"),
            user_request_fact("run:1:step:1:user:0:0", "先暂停性能排查"),
        ],
    )
}

fn expect_changes(result: Result<Decision, Reason>) -> Vec<Operation> {
    match result {
        Ok(Decision::Changes(operations)) => operations,
        Ok(Decision::NoChange) => panic!("预期产生变更，实际为明确的 NoChange"),
        Ok(Decision::Rejected(reason)) => panic!("预期产生变更，实际被拒绝：{reason:?}"),
        Err(reason) => panic!("预期产生变更，实际失败：{reason:?}"),
    }
}

fn expect_no_change(result: Result<Decision, Reason>) {
    match result {
        Ok(Decision::NoChange) => {}
        Ok(Decision::Changes(operations)) => {
            panic!("预期 NoChange，实际产生 {} 个变更", operations.len())
        }
        Ok(Decision::Rejected(reason)) => panic!("预期 NoChange，实际被拒绝：{reason:?}"),
        Err(reason) => panic!("预期 NoChange，实际失败：{reason:?}"),
    }
}

fn expect_reason(result: Result<Decision, Reason>, expected: Reason) {
    match result {
        Err(reason) => assert_eq!(reason, expected),
        Ok(Decision::NoChange) => panic!("预期 {expected:?}，实际为 NoChange"),
        Ok(Decision::Changes(_)) => panic!("预期 {expected:?}，实际产生变更"),
        Ok(Decision::Rejected(reason)) => panic!("预期 {expected:?}，实际被拒绝：{reason:?}"),
    }
}

fn questions_content_bytes(questions: &[ScoringQuestion]) -> usize {
    questions
        .iter()
        .map(|question| match question {
            ScoringQuestion::Noul {
                instructions,
                criteria,
            } => {
                instructions.len()
                    + criteria.as_ref().map_or(0, |criteria| {
                        criteria.when_true().len() + criteria.when_false().len()
                    })
            }
            ScoringQuestion::Choice {
                instructions,
                criteria,
            } => {
                instructions.len()
                    + criteria
                        .iter()
                        .map(|(key, description)| key.len() + description.len())
                        .sum::<usize>()
            }
            ScoringQuestion::Score {
                instructions,
                levels,
            } => instructions.len() + levels.iter().map(String::len).sum::<usize>(),
        })
        .sum()
}

fn manual_valid_answers() -> Vec<ScoringAnswer> {
    let action_probabilities: Vec<(String, f64)> = ACTION_OPTIONS
        .iter()
        .map(|(key, _)| {
            let probability = if *key == ACTION_PAUSE_KEY { 0.8 } else { 0.05 };
            ((*key).to_owned(), probability)
        })
        .collect();
    vec![
        ScoringAnswer::choice(
            "goal-1",
            vec![("goal-1".to_owned(), 0.9), (UNCERTAIN_KEY.to_owned(), 0.1)],
            0.9,
            CalibrationLevel::Raw,
        )
        .expect("合法目标选择答案"),
        ScoringAnswer::choice(
            ACTION_PAUSE_KEY,
            action_probabilities,
            0.9,
            CalibrationLevel::Raw,
        )
        .expect("合法动作选择答案"),
        ScoringAnswer::noul(0.95, CalibrationLevel::Raw).expect("合法 Noul 答案"),
        ScoringAnswer::score(2.8, vec![0.0, 0.0, 0.2, 0.8], 0.9, CalibrationLevel::Raw)
            .expect("合法强度答案"),
    ]
}

#[test]
fn eligible_requires_actionable_goal_and_single_real_user_request() {
    let active = single_active_batch();
    assert!(eligible(&active));

    let paused = batch(
        vec![goal(1, "排查启动性能", GoalStatus::Paused)],
        vec![],
        vec![user_request_fact("event-1", "继续排查启动性能")],
    );
    assert!(eligible(&paused));

    let mixed = batch(
        vec![goal(1, "修复登录", GoalStatus::Active)],
        vec![],
        vec![
            user_request_fact("event-1", "先暂停登录修复"),
            model_fact("event-2", "用户要求暂停"),
        ],
    );
    assert!(eligible(&mixed));

    for (label, candidate) in [
        (
            "没有既有目标",
            batch(vec![], vec![], vec![user_request_fact("event-1", "暂停")]),
        ),
        (
            "只有已完成目标",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Completed)],
                vec![],
                vec![user_request_fact("event-1", "暂停")],
            ),
        ),
        (
            "只有已取消目标",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Cancelled)],
                vec![],
                vec![user_request_fact("event-1", "恢复")],
            ),
        ),
        (
            "没有事实",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![],
            ),
        ),
        (
            "只有模型报告",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![model_fact("event-1", "用户要求暂停")],
            ),
        ),
        (
            "多个用户请求",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![
                    user_request_fact("event-1", "先暂停"),
                    user_request_fact("event-2", "继续"),
                ],
            ),
        ),
        (
            "用户请求来源为空",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![user_request_fact("  ", "先暂停")],
            ),
        ),
        (
            "用户请求内容为空",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![user_request_fact("event-1", "   ")],
            ),
        ),
    ] {
        assert!(!eligible(&candidate), "不应具备评分候选：{label}");
    }
}

#[tokio::test]
async fn no_candidates_or_unique_source_is_scoring_only_without_dispatch() {
    let cases = [
        (
            "没有既有目标",
            batch(vec![], vec![], vec![user_request_fact("event-1", "先暂停")]),
        ),
        (
            "只有已完成目标",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Completed)],
                vec![],
                vec![user_request_fact("event-1", "先暂停")],
            ),
        ),
        (
            "只有已取消目标",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Cancelled)],
                vec![],
                vec![user_request_fact("event-1", "恢复")],
            ),
        ),
        (
            "没有用户请求事实",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![model_fact("event-1", "用户要求暂停")],
            ),
        ),
        (
            "用户请求不唯一",
            batch(
                vec![goal(1, "修复登录", GoalStatus::Active)],
                vec![],
                vec![
                    user_request_fact("event-1", "先暂停"),
                    user_request_fact("event-2", "继续"),
                ],
            ),
        ),
    ];
    for (label, candidate) in cases {
        let port =
            StubScoring::new(move |_state, _questions| panic!("无候选时不应派发评分请求：{label}"));
        let result = analyze(&port, &candidate).await;
        expect_reason(result, Reason::ScoringOnly);
        assert_eq!(port.calls(), 0, "{label}");
    }
}

#[tokio::test]
async fn pause_uses_single_batch_call_prose_input_and_real_user_source() {
    let batch = two_active_goals_batch();
    let port = port_for("goal-2", ACTION_PAUSE_KEY, 0.96, 2.85, 0.91);

    let result = analyze(&port, &batch).await;
    let operations = expect_changes(result);
    assert_eq!(operations.len(), 1);
    assert_eq!(
        operations[0],
        Operation {
            source: "run:1:step:1:user:0:0".to_owned(),
            change: Change::SetGoal(GoalRef::Existing(GoalId(2)), GoalStatus::Paused),
        }
    );
    assert_eq!(port.calls(), 1);

    let state = port.seen_state();
    assert!(state.contains("先暂停性能排查"));
    assert!(state.contains("排查启动性能"));
    assert!(state.contains("采集启动样本"));
    assert!(
        !state.contains("正在排查登录问题"),
        "非用户报告不能进入状态指令"
    );
    assert!(
        !state.contains("{\""),
        "评分状态必须是 prose，不能是 JSON：{state}"
    );

    let questions = port.seen_questions();
    assert_eq!(questions.len(), 4);
    let ScoringQuestion::Choice {
        criteria: target_criteria,
        ..
    } = &questions[0]
    else {
        panic!("第一个问题必须是目标 Choice");
    };
    let target_keys: Vec<&str> = target_criteria
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(target_keys, vec!["goal-1", "goal-2", UNCERTAIN_KEY]);
    assert!(target_criteria
        .iter()
        .any(|(key, description)| key.as_str() == UNCERTAIN_KEY && !description.trim().is_empty()));
    let ScoringQuestion::Choice {
        criteria: action_criteria,
        ..
    } = &questions[1]
    else {
        panic!("第二个问题必须是动作 Choice");
    };
    let action_keys: Vec<&str> = action_criteria
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(
        action_keys,
        vec![
            ACTION_NO_ACTION_KEY,
            ACTION_PAUSE_KEY,
            ACTION_RESUME_KEY,
            ACTION_CANCEL_KEY,
            UNCERTAIN_KEY
        ]
    );
    assert!(matches!(&questions[2], ScoringQuestion::Noul { .. }));
    let ScoringQuestion::Score { levels, .. } = &questions[3] else {
        panic!("第四个问题必须是强度 Score");
    };
    assert_eq!(levels.len(), STRENGTH_LEVELS.len());

    let content_bytes = state.len() + questions_content_bytes(&questions);
    let bound = usize::try_from(input_tokens(&batch)).expect("输入上限应可落入 usize");
    assert!(bound > content_bytes, "字节上限必须覆盖状态、问题与选项");
}

#[tokio::test]
async fn resume_and_cancel_map_to_allowed_goal_status_only() {
    let paused = batch(
        vec![goal(1, "排查启动性能", GoalStatus::Paused)],
        vec![],
        vec![user_request_fact("event-resume", "继续排查启动性能")],
    );
    let port = port_for("goal-1", ACTION_RESUME_KEY, 0.95, 2.7, 0.88);
    let operations = expect_changes(analyze(&port, &paused).await);
    assert_eq!(
        operations,
        vec![Operation {
            source: "event-resume".to_owned(),
            change: Change::SetGoal(GoalRef::Existing(GoalId(1)), GoalStatus::Active),
        }]
    );

    let active = single_active_batch();
    let port = port_for("goal-1", ACTION_CANCEL_KEY, 0.95, 2.9, 0.9);
    let operations = expect_changes(analyze(&port, &active).await);
    assert_eq!(
        operations,
        vec![Operation {
            source: "run:1:step:1:user:0:0".to_owned(),
            change: Change::SetGoal(GoalRef::Existing(GoalId(1)), GoalStatus::Cancelled),
        }]
    );
}

#[tokio::test]
async fn rhetorical_question_and_status_query_are_no_change() {
    for message in ["测试通过了吗？", "是不是该暂停一下？"] {
        let batch = batch(
            vec![goal(1, "修复登录", GoalStatus::Active)],
            vec![],
            vec![user_request_fact("event-1", message)],
        );
        let port = port_for("goal-1", ACTION_PAUSE_KEY, 0.08, 2.9, 0.92);
        expect_no_change(analyze(&port, &batch).await);
        assert_eq!(port.calls(), 1);
    }
}

#[tokio::test]
async fn uncertain_target_action_or_no_action_is_no_change() {
    let batch = two_active_goals_batch();
    for (target_key, action_key, label) in [
        (UNCERTAIN_KEY, ACTION_PAUSE_KEY, "目标不确定"),
        (UNCERTAIN_KEY, ACTION_CANCEL_KEY, "多目标且目标不确定"),
        ("goal-1", UNCERTAIN_KEY, "动作不确定"),
        ("goal-1", ACTION_NO_ACTION_KEY, "保留无动作"),
    ] {
        let port = port_for(target_key, action_key, 0.95, 2.9, 0.95);
        expect_no_change(analyze(&port, &batch).await);
        assert_eq!(port.calls(), 1, "{label}");
    }
}

#[tokio::test]
async fn low_confidence_or_weak_strength_rejects_change() {
    let batch = single_active_batch();
    let below = 0.01;
    let ports = [
        port_for(
            "goal-1",
            ACTION_PAUSE_KEY,
            0.95,
            2.8,
            MIN_CHOICE_CONFIDENCE - below,
        ),
        port_for(
            "goal-1",
            ACTION_PAUSE_KEY,
            MIN_EXPLICIT_INSTRUCTION_PROBABILITY - below,
            2.8,
            0.95,
        ),
        port_for(
            "goal-1",
            ACTION_PAUSE_KEY,
            0.95,
            MIN_STRENGTH_SCORE - 0.1,
            0.95,
        ),
    ];
    for port in &ports {
        expect_no_change(analyze(port, &batch).await);
        assert_eq!(port.calls(), 1);
    }

    let mut weak_strength = manual_valid_answers();
    weak_strength[3] = ScoringAnswer::score(
        MIN_STRENGTH_SCORE,
        vec![0.0, 0.0, 0.5, 0.5],
        MIN_STRENGTH_CONFIDENCE - below,
        CalibrationLevel::Raw,
    )
    .expect("合法但低置信的强度答案");
    let port = StubScoring::new(move |_state, _questions| Ok(weak_strength.clone()));
    expect_no_change(analyze(&port, &batch).await);

    let threshold_port = port_for(
        "goal-1",
        ACTION_PAUSE_KEY,
        MIN_EXPLICIT_INSTRUCTION_PROBABILITY,
        MIN_STRENGTH_SCORE,
        MIN_CHOICE_CONFIDENCE,
    );
    let operations = expect_changes(analyze(&threshold_port, &batch).await);
    assert_eq!(operations.len(), 1);
}

#[tokio::test]
async fn invalid_status_transition_and_terminal_goal_are_not_offered() {
    let paused = batch(
        vec![goal(1, "排查启动性能", GoalStatus::Paused)],
        vec![],
        vec![user_request_fact("event-1", "暂停性能排查")],
    );
    let port = port_for("goal-1", ACTION_PAUSE_KEY, 0.95, 2.9, 0.95);
    expect_no_change(analyze(&port, &paused).await);

    let active = single_active_batch();
    let port = port_for("goal-1", ACTION_RESUME_KEY, 0.95, 2.9, 0.95);
    expect_no_change(analyze(&port, &active).await);

    let mixed = batch(
        vec![
            goal(1, "已完成登录", GoalStatus::Completed),
            goal(2, "排查启动性能", GoalStatus::Active),
        ],
        vec![],
        vec![user_request_fact("event-1", "暂停性能排查")],
    );
    let port = port_for("goal-2", ACTION_PAUSE_KEY, 0.95, 2.9, 0.95);
    let operations = expect_changes(analyze(&port, &mixed).await);
    assert_eq!(
        operations[0].change,
        Change::SetGoal(GoalRef::Existing(GoalId(2)), GoalStatus::Paused)
    );
    let questions = port.seen_questions();
    let ScoringQuestion::Choice { criteria, .. } = &questions[0] else {
        panic!("目标问题必须是 Choice");
    };
    let target_keys: Vec<&str> = criteria.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(target_keys, vec!["goal-2", UNCERTAIN_KEY]);
}

#[tokio::test]
async fn omitted_lookahead_never_proposes_changes() {
    let mut batch = single_active_batch();
    batch.later_requests_omitted = true;
    let port = port_for("goal-1", ACTION_PAUSE_KEY, 0.95, 2.9, 0.95);
    expect_no_change(analyze(&port, &batch).await);
    assert_eq!(port.calls(), 1);
    assert!(port.seen_state().contains("omitted"));
}

#[tokio::test]
async fn service_failures_map_to_unavailable() {
    let batch = single_active_batch();
    for kind in [
        UnavailableKind::Disabled,
        UnavailableKind::Connect,
        UnavailableKind::Timeout,
        UnavailableKind::Server,
        UnavailableKind::Client,
        UnavailableKind::Schema,
    ] {
        let port = StubScoring::new(move |_state, _questions| {
            Err(ScoringUnavailable::new(kind, "评分服务测试失败"))
        });
        let reason = match kind {
            UnavailableKind::Timeout => Reason::Timeout,
            UnavailableKind::Schema => Reason::InvalidResponse,
            _ => Reason::Unavailable,
        };
        expect_reason(analyze(&port, &batch).await, reason);
        assert_eq!(port.calls(), 1, "{kind:?}");
    }
}

#[tokio::test]
async fn malformed_answers_map_to_invalid_response() {
    let mut cases: Vec<(&'static str, Vec<ScoringAnswer>)> = Vec::new();

    cases.push(("空答案", Vec::new()));
    let mut contradictory = manual_valid_answers();
    if let ScoringAnswer::Choice { choice, .. } = &mut contradictory[1] {
        *choice = ACTION_CANCEL_KEY.into();
    }
    cases.push(("动作与最大概率不符", contradictory));
    let mut forged = manual_valid_answers();
    if let ScoringAnswer::Score { probabilities, .. } = &mut forged[3] {
        *probabilities = vec![1.0, 0.0, 0.0, 0.0];
    }
    cases.push(("强度与分档概率矛盾", forged));

    let mut missing = manual_valid_answers();
    missing.pop();
    cases.push(("缺少答案", missing));

    let mut extra = manual_valid_answers();
    extra.push(ScoringAnswer::noul(0.5, CalibrationLevel::Raw).expect("合法 Noul 答案"));
    cases.push(("多余答案", extra));

    let mut wrong_order = manual_valid_answers();
    wrong_order.swap(0, 2);
    cases.push(("答案题型与问题错位", wrong_order));

    let mut unknown_target = manual_valid_answers();
    unknown_target[0] = ScoringAnswer::choice(
        "goal-99",
        vec![("goal-99".to_owned(), 1.0)],
        0.9,
        CalibrationLevel::Raw,
    )
    .expect("构造未知目标答案");
    cases.push(("目标不在候选中", unknown_target));

    let mut unknown_action = manual_valid_answers();
    unknown_action[1] = ScoringAnswer::choice(
        "launch",
        vec![("launch".to_owned(), 1.0)],
        0.9,
        CalibrationLevel::Raw,
    )
    .expect("构造未知动作答案");
    cases.push(("动作不在选项中", unknown_action));

    let mut unknown_probability = manual_valid_answers();
    unknown_probability[0] = ScoringAnswer::choice(
        "goal-1",
        vec![("goal-1".to_owned(), 0.9), ("goal-99".to_owned(), 0.1)],
        0.9,
        CalibrationLevel::Raw,
    )
    .expect("构造含未知概率键的答案");
    cases.push(("概率含未知选项键", unknown_probability));

    let mut duplicate_probability = manual_valid_answers();
    duplicate_probability[0] = ScoringAnswer::choice(
        "goal-1",
        vec![("goal-1".to_owned(), 0.5), ("goal-1".to_owned(), 0.4)],
        0.9,
        CalibrationLevel::Raw,
    )
    .expect("构造重复概率键答案");
    cases.push(("概率键重复", duplicate_probability));

    let mut chosen_missing = manual_valid_answers();
    chosen_missing[0] = ScoringAnswer::Choice {
        choice: "goal-1".to_owned(),
        probabilities: vec![(UNCERTAIN_KEY.to_owned(), 1.0)],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("选中项缺失于概率", chosen_missing));

    let mut empty_probabilities = manual_valid_answers();
    empty_probabilities[0] = ScoringAnswer::Choice {
        choice: "goal-1".to_owned(),
        probabilities: Vec::new(),
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("概率为空", empty_probabilities));

    let mut out_of_range_probability = manual_valid_answers();
    out_of_range_probability[0] = ScoringAnswer::Choice {
        choice: "goal-1".to_owned(),
        probabilities: vec![("goal-1".to_owned(), 1.5)],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("概率越界", out_of_range_probability));

    let mut nan_probability = manual_valid_answers();
    nan_probability[0] = ScoringAnswer::Choice {
        choice: "goal-1".to_owned(),
        probabilities: vec![("goal-1".to_owned(), f64::NAN)],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("概率非有限数", nan_probability));

    let mut nan_confidence = manual_valid_answers();
    nan_confidence[1] = ScoringAnswer::Choice {
        choice: ACTION_PAUSE_KEY.to_owned(),
        probabilities: vec![(ACTION_PAUSE_KEY.to_owned(), 0.9)],
        confidence: f64::NAN,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("置信度非有限数", nan_confidence));

    let mut out_of_range_noul = manual_valid_answers();
    out_of_range_noul[2] = ScoringAnswer::Noul {
        p_true: 1.5,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("Noul 概率越界", out_of_range_noul));

    let mut negative_noul = manual_valid_answers();
    negative_noul[2] = ScoringAnswer::Noul {
        p_true: -0.1,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("Noul 概率为负", negative_noul));

    let mut score_length_mismatch = manual_valid_answers();
    score_length_mismatch[3] = ScoringAnswer::Score {
        score: 0.5,
        probabilities: vec![0.5, 0.5],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("强度概率长度不符", score_length_mismatch));

    let mut score_out_of_range = manual_valid_answers();
    score_out_of_range[3] = ScoringAnswer::Score {
        score: 9.0,
        probabilities: vec![0.25; STRENGTH_LEVELS.len()],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("强度分数越界", score_out_of_range));

    let mut negative_score = manual_valid_answers();
    negative_score[3] = ScoringAnswer::Score {
        score: -1.0,
        probabilities: vec![0.25; STRENGTH_LEVELS.len()],
        confidence: 0.9,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("强度分数为负", negative_score));

    let mut score_confidence_invalid = manual_valid_answers();
    score_confidence_invalid[3] = ScoringAnswer::Score {
        score: 2.5,
        probabilities: vec![0.25; STRENGTH_LEVELS.len()],
        confidence: 1.2,
        calibration: CalibrationLevel::Raw,
    };
    cases.push(("强度置信度越界", score_confidence_invalid));

    let batch = single_active_batch();
    for (label, answers) in cases {
        let port = StubScoring::new(move |_state, _questions| Ok(answers.clone()));
        let result = analyze(&port, &batch).await;
        expect_reason(result, Reason::InvalidResponse);
        assert_eq!(port.calls(), 1, "{label}");
    }
}

#[tokio::test]
async fn input_tokens_bounds_state_and_all_questions_and_options() {
    let base_batch = single_active_batch();
    let bound = input_tokens(&base_batch);
    let candidates = candidate_goals(&base_batch);
    let state = render_state(&base_batch, &candidates, authoritative_request(&base_batch));
    let questions = build_questions(&target_options(&candidates)).expect("合法问题构造");
    let content_bytes = state.len() + questions_content_bytes(&questions);
    let bound_usize = usize::try_from(bound).expect("输入上限应可落入 usize");
    assert!(bound_usize > content_bytes);

    let mut extended = base_batch.clone();
    extended
        .goals
        .push(goal(2, "排查启动性能", GoalStatus::Paused));
    assert!(input_tokens(&extended) > bound);

    let empty = batch(vec![], vec![], vec![]);
    assert!(input_tokens(&empty) > 0);
}
