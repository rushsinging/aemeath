use super::{earliest_deadline, placeholder_tool_result};
use std::time::{Duration, SystemTime};

#[test]
fn supervisor_uses_earliest_deadline() {
    let now = SystemTime::now();
    assert_eq!(
        earliest_deadline(
            Some(now + Duration::from_secs(30)),
            Some(now + Duration::from_secs(20)),
            Some(now + Duration::from_secs(10)),
        ),
        Some(now + Duration::from_secs(10))
    );
}

use crate::application::context::coordination::ContextCoordinator;
use crate::application::tool::execution_supervisor::{
    dispatch_started_time, SupervisedToolCall, ToolExecutionSupervisor,
};
use async_trait::async_trait;
use context::{
    AcceptedInputAppendData, AcceptedInputError, ContextAppendData, ContextAppendError,
    ContextAppendPort, ContextPortError, ContextPorts, SessionAppendReceiptData, SessionRevision,
    ToolCallIdentityData, ToolReceiptMutationData, ToolReceiptMutationError,
    ToolReceiptMutationReceiptData,
};
use sdk::{RunId, RunStepId};
use share::ids::BackgroundProcessId;
use share::ids::SessionId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use testkit::tools::{sequential_test_tool_catalog, TestToolExecutionContextBuilder};
use tools::published::execution::{
    CancellationSignal, ToolExecutionContext, ToolExecutionOutcome, ToolInvocation,
};

// ── fakes ────────────────────────────────────────────────────────────

/// 永不取消的假信号（前台 cancel 分支不在本组测试范围）。
struct NeverCancelSignal;

#[async_trait]
impl CancellationSignal for NeverCancelSignal {
    fn is_cancelled(&self) -> bool {
        false
    }
    async fn cancelled(&self) {
        std::future::pending::<()>().await
    }
    fn child_signal(&self) -> Arc<dyn CancellationSignal> {
        Arc::new(Self)
    }
}

/// 阻塞回执提交的 ContextAppendPort 替身：每次 advance_tool_receipt 先等待
/// commit_wait 再委托 StubContextService 落状态，用于证明提交等待与工具耗时分离。
struct GatedAppendPort {
    inner: Arc<testkit::context::StubContextService>,
    commit_wait: Duration,
}

#[async_trait]
impl ContextAppendPort for GatedAppendPort {
    async fn clear_session(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        self.inner.clear_session(session_id).await
    }

    async fn current_revision(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, ContextPortError> {
        self.inner.current_revision(session_id).await
    }

    async fn append_accepted_input(
        &self,
        append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        self.inner.append_accepted_input(append).await
    }

    async fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        tokio::time::sleep(self.commit_wait).await;
        self.inner.advance_tool_receipt(mutation).await
    }

    async fn step_receipts(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        step_id: &RunStepId,
    ) -> Result<Vec<context::RunStepReceiptData>, ToolReceiptMutationError> {
        self.inner.step_receipts(session_id, run_id, step_id).await
    }

    async fn compare_and_record_skill_load(
        &self,
        mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        self.inner.compare_and_record_skill_load(mutation).await
    }

    async fn append_and_persist(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        self.inner.append_and_persist(append).await
    }
}

// ── helpers ──────────────────────────────────────────────────────────

fn gated_supervisor(
    tool_sleep: Duration,
    commit_wait: Duration,
) -> (
    ToolExecutionSupervisor,
    Arc<testkit::context::StubContextService>,
) {
    let inner = Arc::new(testkit::context::StubContextService::read_only_failing(
        "test port 不支持",
    ));
    let ports = ContextPorts {
        window: Arc::clone(&inner) as Arc<dyn context::ContextWindowPort>,
        compact: Arc::clone(&inner) as Arc<dyn context::ContextCompactPort>,
        append: Arc::new(GatedAppendPort {
            inner: Arc::clone(&inner),
            commit_wait,
        }),
        reminders: Arc::clone(&inner) as Arc<dyn context::ReminderControlPort>,
    };
    let supervisor = ToolExecutionSupervisor::new(
        sleeping_tool_port(tool_sleep),
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(ports),
    );
    (supervisor, inner)
}

fn find_log_message<'a>(records: &'a [(log::Level, String)], prefix: &str) -> &'a str {
    records
        .iter()
        .map(|(_, message)| message.as_str())
        .find(|message| message.starts_with(prefix))
        .unwrap_or_else(|| panic!("未捕获以 {prefix} 开头的日志：{records:?}"))
}

fn log_timing_field(message: &str, field: &str) -> u64 {
    let prefix = format!("{field}=");
    message
        .split_whitespace()
        .find_map(|token| token.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("日志缺少字段 {field}：{message}"))
        .parse()
        .unwrap_or_else(|error| panic!("日志字段 {field} 无法解析：{message}：{error}"))
}

fn supervised_call(
    context: ToolExecutionContext,
    background_threshold: Option<Duration>,
    run_deadline: Option<SystemTime>,
) -> SupervisedToolCall {
    supervised_call_with_identity_name("SleepTool", context, background_threshold, run_deadline)
}

/// identity.tool_name 可与 invocation 分离：catalog/执行走 SleepTool，
/// 强制前台判定只看 identity.tool_name（#1931 Watch）。
fn supervised_call_with_identity_name(
    identity_tool_name: &str,
    context: ToolExecutionContext,
    background_threshold: Option<Duration>,
    run_deadline: Option<SystemTime>,
) -> SupervisedToolCall {
    SupervisedToolCall {
        identity: ToolCallIdentityData {
            session_id: SessionId::new("session-1"),
            run_id: RunId::new("run-1"),
            step_id: RunStepId::new("step-1"),
            runtime_call_id: "runtime-call-1".to_string(),
            provider_call_id: None,
            tool_name: identity_tool_name.to_string(),
            call_index: 0,
            agent: false,
        },
        invocation: ToolInvocation::new(
            "SleepTool",
            serde_json::json!({}),
            context.scope().clone(),
        ),
        context,
        input_preview: "{}".to_string(),
        run_deadline,
        cancellation: Arc::new(NeverCancelSignal),
        child_cancellation: tokio_util::sync::CancellationToken::new(),
        background_threshold,
    }
}

fn supervisor_with(
    sleep: Duration,
) -> (
    ToolExecutionSupervisor,
    Arc<testkit::context::StubContextService>,
) {
    // 读路径失败 + receipt
    // 状态记录替身经 testkit 构造。
    let port = Arc::new(testkit::context::StubContextService::read_only_failing(
        "test port 不支持",
    ));
    let supervisor = ToolExecutionSupervisor::new(
        sleeping_tool_port(sleep),
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(context::ContextPorts::from_service(Arc::clone(&port))),
    );
    (supervisor, port)
}

fn test_context() -> ToolExecutionContext {
    TestToolExecutionContextBuilder::new(std::env::temp_dir()).build()
}

async fn wait_for_terminal_state(
    states: &Arc<testkit::context::StubContextService>,
    timeout: Duration,
) -> String {
    let started = std::time::Instant::now();
    loop {
        let terminal = states
            .receipt_states()
            .iter()
            .rev()
            .find(|state| state.starts_with("Terminal("))
            .cloned();
        if let Some(state) = terminal {
            return state;
        }
        assert!(
            started.elapsed() < timeout,
            "后台驱动未在 {timeout:?} 内写入终态"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 从 Success content 提取纯文本（测试断言用）。
fn success_text(outcome: &ToolExecutionOutcome) -> String {
    let ToolExecutionOutcome::Success(success) = outcome else {
        return String::new();
    };
    success
        .content
        .iter()
        .map(|block| block.text.clone())
        .collect::<Vec<_>>()
        .join("")
}

// ── tests ────────────────────────────────────────────────────────────

/// 可控时长替身（）。
fn sleeping_tool_port(
    sleep: std::time::Duration,
) -> Arc<dyn tools::published::execution::ToolExecutionPort> {
    testkit::tools::scripted_tool_execution_async(move |_invocation, _context| async move {
        tokio::time::sleep(sleep).await;
        tools::published::execution::ToolExecutionOutcome::success_text("sleep tool finished")
    })
}

/// scope 捕捉替身：断言 invocation 与 context scope 同源并记录 effective timeout。
fn capturing_tool_port(
    captured: Arc<std::sync::Mutex<Option<u64>>>,
) -> Arc<dyn tools::published::execution::ToolExecutionPort> {
    testkit::tools::scripted_tool_execution_async(move |invocation, context| {
        let captured = Arc::clone(&captured);
        let scope = context.scope().clone();
        async move {
            assert_eq!(
                invocation.execution_scope, scope,
                "invocation 与 context 的 scope 必须同源"
            );
            *captured.lock().unwrap() = scope.effective_timeout_secs();
            tools::published::execution::ToolExecutionOutcome::success_text("captured")
        }
    })
}

#[tokio::test]
async fn agent_receipt_binds_the_same_child_to_invocation_and_context() {
    let port = Arc::new(testkit::context::StubContextService::read_only_failing(
        "unused",
    ));
    let execution = testkit::tools::scripted_tool_execution_async(|invocation, context| {
        let id = context.scope().sub_session_id().expect("agent child");
        assert_eq!(invocation.execution_scope.sub_session_id(), Some(id));
        std::future::ready(ToolExecutionOutcome::success_text(id.to_string()))
    });
    let supervisor = ToolExecutionSupervisor::new(
        execution,
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(context::ContextPorts::from_service(port)),
    );
    let mut call = supervised_call(test_context(), None, None);
    call.identity.agent = true;
    call.identity.tool_name = "Agent".into();
    let (outcome, _) = supervisor.execute(call).await.unwrap();
    assert!(!success_text(&outcome).is_empty());
}

#[tokio::test]
async fn execute_within_threshold_completes_on_fast_path() {
    let (supervisor, states) = supervisor_with(Duration::from_millis(20));

    let (outcome, _duration) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_secs(5)),
            None,
        ))
        .await
        .expect("快路径执行应成功");

    assert!(
        success_text(&outcome).contains("sleep tool finished"),
        "阈值内完成应返回真实结果：{}",
        success_text(&outcome)
    );
    let recorded = states.receipt_states();
    assert!(recorded.iter().any(|state| state == "Running"));
    assert!(recorded
        .last()
        .is_some_and(|state| state.starts_with("Terminal(")));
}

#[tokio::test]
async fn execute_exceeding_threshold_returns_placeholder_and_backgrounds_receipt() {
    let (supervisor, states) = supervisor_with(Duration::from_millis(400));

    let started = std::time::Instant::now();
    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_millis(40)),
            None,
        ))
        .await
        .expect("转后台执行应成功");
    let foreground_wait = started.elapsed();

    assert!(
        foreground_wait < Duration::from_millis(300),
        "转后台后前台等待应立即结束，实际 {foreground_wait:?}"
    );
    let placeholder_text = success_text(&outcome);
    assert!(
        placeholder_text.contains("background"),
        "占位文案应说明已转后台：{placeholder_text}"
    );
    assert!(
        placeholder_text.split_whitespace().count() <= 12,
        "占位文案应精简（process id + running in background）：{placeholder_text}"
    );
    assert!(
        placeholder_text
            .split_whitespace()
            .find(|word| word.contains("bgp_"))
            .map(|word| { word.trim_start_matches('(').trim_end_matches(['.', ')']) })
            .and_then(|process_id| BackgroundProcessId::parse(process_id).ok())
            .is_some(),
        "占位文案应携带合法 process id：{placeholder_text}"
    );
    assert!(
        states
            .receipt_states()
            .iter()
            .any(|state| state == "Backgrounded"),
        "转后台应推进 receipt 至 Backgrounded"
    );
}

#[tokio::test]
async fn background_process_watch_never_moves_to_background_despite_threshold() {
    let (supervisor, states) = supervisor_with(Duration::from_millis(400));

    let started = std::time::Instant::now();
    let (outcome, _) = supervisor
        .execute(supervised_call_with_identity_name(
            "BackgroundProcessWatch",
            test_context(),
            Some(Duration::from_millis(40)),
            None,
        ))
        .await
        .expect("Watch 强制前台应成功");
    let foreground_wait = started.elapsed();

    assert!(
        foreground_wait >= Duration::from_millis(300),
        "Watch 应前台等到真实完成，不得在阈值处提前返回占位；实际前台等待 {foreground_wait:?}"
    );
    assert!(
        success_text(&outcome).contains("sleep tool finished"),
        "Watch 应返回真实结果而非转后台占位：{}",
        success_text(&outcome)
    );
    assert!(
        !states
            .receipt_states()
            .iter()
            .any(|state| state == "Backgrounded"),
        "Watch 不得推进 receipt 至 Backgrounded：{:?}",
        states.receipt_states()
    );
}

#[tokio::test]
async fn backgrounded_receipt_reaches_terminal_after_real_completion() {
    let (supervisor, states) = supervisor_with(Duration::from_millis(120));

    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_millis(30)),
            None,
        ))
        .await
        .expect("转后台执行应成功");
    assert!(matches!(outcome, ToolExecutionOutcome::Success(_)));

    let terminal = wait_for_terminal_state(&states, Duration::from_secs(3)).await;
    assert!(
        terminal.contains("Success"),
        "后台真实完成应写入 Success 终态：{terminal}"
    );
}

#[tokio::test]
async fn execute_without_threshold_keeps_current_behavior() {
    let (supervisor, states) = supervisor_with(Duration::from_millis(20));

    let (outcome, _) = supervisor
        .execute(supervised_call(test_context(), None, None))
        .await
        .expect("无阈值配置应保持现状行为");

    assert!(matches!(outcome, ToolExecutionOutcome::Success(_)));
    let recorded = states.receipt_states();
    assert!(
        !recorded.iter().any(|state| state == "Backgrounded"),
        "无阈值不得转后台"
    );
    assert!(recorded
        .last()
        .is_some_and(|state| state.starts_with("Terminal(")));
}

#[tokio::test]
async fn hard_deadline_takes_precedence_over_threshold() {
    let (supervisor, _states) = supervisor_with(Duration::from_millis(500));

    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_secs(10)),
            Some(SystemTime::now() + Duration::from_millis(50)),
        ))
        .await
        .expect("deadline 分支应处理");

    assert!(
        matches!(outcome, ToolExecutionOutcome::CancellationUnconfirmed(_)),
        "硬 deadline 应先于阈值触发；NonCooperative 工具超时按 #1440 语义收敛为 CancellationUnconfirmed：{outcome:?}"
    );
}

// 占位结果构造单测：Success 且文案非空。
#[tokio::test]
async fn placeholder_outcome_is_error_free_success() {
    let (supervisor, _) = supervisor_with(Duration::from_millis(400));
    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_millis(20)),
            None,
        ))
        .await
        .expect("转后台执行应成功");
    assert!(!success_text(&outcome).is_empty(), "占位文案不得为空");
}

// ── #252 PR2：spawn body 终态通知路由（L4 场景） ─────────────────────

#[tokio::test]
async fn background_terminal_sends_wakeup_signal_without_active_run() {
    let (mut supervisor, states) = supervisor_with(Duration::from_millis(50));
    let background = std::sync::Arc::new(
        crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(),
    );
    // 无 active run（不 bind registry）→ 终态路由 wakeup 信号。
    supervisor = supervisor.with_background_runtime(Some(background.clone()));

    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_millis(10)),
            None,
        ))
        .await
        .expect("execute 不可失败");
    assert!(
        matches!(outcome, ToolExecutionOutcome::Success(_)),
        "占位结果"
    );
    let _ = states;

    // spawn body 真实完成（sleep 50ms）后：监督器登记 + 终态 + wakeup 信号。
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let terminal_count = background
            .supervisor()
            .snapshots()
            .iter()
            .filter(|record| record.is_terminal())
            .count();
        if terminal_count == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "后台进程应在超时前到达终态（监督器账本）"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 终态未通知条目仍在（无 active run 走信号，不 build take），
    // 等 wakeup run 启动后 handle_event 消费。
    let waiter = background.take_wakeup_waiter().expect("等待端未被取走");
    let mut waiter = waiter;
    // waiter 可探测信号（unbounded，已投递）。
    assert!(
        waiter.try_wait().is_some(),
        "无 active Run 时终态必须发 wakeup 信号"
    );
}

#[tokio::test]
async fn background_terminal_task_recorded_with_terminal_kind() {
    let (mut supervisor, _) = supervisor_with(Duration::from_millis(30));
    let background = std::sync::Arc::new(
        crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(),
    );
    supervisor = supervisor.with_background_runtime(Some(background.clone()));

    let (outcome, _) = supervisor
        .execute(supervised_call(
            test_context(),
            Some(Duration::from_millis(10)),
            None,
        ))
        .await
        .expect("execute 不可失败");
    assert!(matches!(outcome, ToolExecutionOutcome::Success(_)));

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snapshots = background.supervisor().snapshots();
        if snapshots.iter().any(|record| record.is_terminal()) {
            let record = snapshots
                .iter()
                .find(|record| record.is_terminal())
                .expect("已确认存在终态");
            assert_eq!(record.identity.tool_name, "SleepTool");
            assert!(
                matches!(
                    record.terminal_kind(),
                    Some(crate::domain::background_process::BackgroundProcessTerminalKind::Success)
                ),
                "SleepTool 正常完成应记 Success 终态"
            );
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "后台进程应在超时前到达终态"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ── 派发时刻换算（Instant → SystemTime） ─────────────────────────────

#[test]
fn dispatch_started_time_is_elapsed_before_now() {
    let started = std::time::Instant::now() - std::time::Duration::from_secs(3);
    let wall = dispatch_started_time(started);
    let elapsed = std::time::SystemTime::now()
        .duration_since(wall)
        .expect("换算时刻不晚于当前墙钟");
    assert!(
        elapsed.as_millis() >= 3_000,
        "换算结果应早于当前约 3s，实际 {elapsed:?}"
    );
    assert!(
        elapsed.as_millis() < 5_000,
        "换算误差不应膨胀，实际 {elapsed:?}"
    );
}

// ── #1890 占位带路径 ────────────────────────────────────────────────

#[test]
fn placeholder_carries_log_path_when_available() {
    let task_id = BackgroundProcessId::new_v7();
    let log_path = std::path::PathBuf::from("/tmp/sess.background-process/bgp_x.log");
    let text = success_text(&placeholder_tool_result(&task_id, Some(&log_path)));
    assert!(
        text.contains("Progress log: /tmp/sess.background-process/bgp_x.log"),
        "占位应附任务日志路径：{text}"
    );
    assert!(text.contains(task_id.as_str()), "占位保留进程 id：{text}");
}

#[test]
fn placeholder_without_log_path_stays_compact() {
    let task_id = BackgroundProcessId::new_v7();
    let text = success_text(&placeholder_tool_result(&task_id, None));
    assert!(
        !text.contains("Progress log:"),
        "无文件（未装配 / 建档失败降级）不带路径段：{text}"
    );
}

#[tokio::test]
async fn backgrounded_summary_uses_goal_text_not_tool_input() {
    let (mut supervisor, _states) = supervisor_with(Duration::from_millis(80));
    let background = std::sync::Arc::new(
        crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(),
    );
    supervisor = supervisor.with_background_runtime(Some(background.clone()));

    let mut call = supervised_call(test_context(), Some(Duration::from_millis(10)), None);
    // catalog 仍是 SleepTool；input 带 goal → Port 默认 goal_text 取字段
    call.invocation = ToolInvocation::new(
        "SleepTool",
        serde_json::json!({
            "goal": "跑 ping 验收",
            "command": "ping -c 8 127.0.0.1"
        }),
        call.context.scope().clone(),
    );

    let (outcome, _) = supervisor.execute(call).await.expect("转后台执行应成功");
    assert!(matches!(outcome, ToolExecutionOutcome::Success(_)));

    let snapshots = background.supervisor().snapshots();
    assert_eq!(snapshots.len(), 1, "应登记一条后台任务");
    assert_eq!(
        snapshots[0].invocation_goal, "跑 ping 验收",
        "summary = goal_text：{:?}",
        snapshots[0].invocation_goal
    );
    assert!(
        !snapshots[0].invocation_goal.contains("tool="),
        "NEVER 机械 tool= 摘要"
    );
    assert!(
        !snapshots[0].invocation_goal.contains("input="),
        "NEVER 机械 input= 摘要"
    );
}

// ── effective timeout 三档（P4）───────────────────────────────────────

type CapturedTimeout = Arc<Mutex<Option<u64>>>;
type RecordedStates = Arc<testkit::context::StubContextService>;

/// 捕获 supervisor 下传的 effective timeout，并校验 invocation 与 context
fn supervisor_capturing_timeout() -> (ToolExecutionSupervisor, RecordedStates, CapturedTimeout) {
    let states = Arc::new(testkit::context::StubContextService::read_only_failing(
        "test port 不支持",
    ));
    let captured = Arc::new(Mutex::new(None));
    let supervisor = ToolExecutionSupervisor::new(
        capturing_tool_port(Arc::clone(&captured)),
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(context::ContextPorts::from_service(Arc::clone(&states))),
    );
    (supervisor, states, captured)
}

#[tokio::test]
async fn effective_timeout_uses_catalog_default_without_backgrounding() {
    let (supervisor, _states, captured) = supervisor_capturing_timeout();
    let call = supervised_call(test_context(), None, None);
    supervisor.execute(call).await.expect("执行应成功");
    assert_eq!(*captured.lock().unwrap(), Some(300));
}

#[tokio::test]
async fn effective_timeout_raises_to_background_budget_when_threshold_enabled() {
    let (supervisor, _states, captured) = supervisor_capturing_timeout();
    let call = supervised_call(test_context(), Some(Duration::from_secs(3600)), None);
    supervisor.execute(call).await.expect("执行应成功");
    assert_eq!(*captured.lock().unwrap(), Some(86400));
}

#[tokio::test]
async fn explicit_timeout_wins_over_background_budget() {
    let (supervisor, _states, captured) = supervisor_capturing_timeout();
    let mut call = supervised_call(test_context(), Some(Duration::from_secs(3600)), None);
    call.invocation.input = serde_json::json!({ "timeout": 42 });
    supervisor.execute(call).await.expect("执行应成功");
    assert_eq!(*captured.lock().unwrap(), Some(42));
}

#[tokio::test]
async fn receipt_commit_waits_are_excluded_from_tool_duration_and_logged_separately() {
    let _capture = crate::test_log::begin();
    let commit_wait = Duration::from_millis(180);
    let tool_sleep = Duration::from_millis(30);
    let (supervisor, states) = gated_supervisor(tool_sleep, commit_wait);

    let execute_started = std::time::Instant::now();
    let (outcome, tool_duration) = supervisor
        .execute(supervised_call(test_context(), None, None))
        .await
        .expect("执行应成功");
    let total_wait = execute_started.elapsed();

    assert!(matches!(outcome, ToolExecutionOutcome::Success(_)));
    let recorded_states = states.receipt_states();
    assert_eq!(
        recorded_states.len(),
        3,
        "Pending/Running/Terminal 三次回执提交都应发生：{recorded_states:?}"
    );
    assert_eq!(recorded_states[0], "Pending");
    assert_eq!(recorded_states[1], "Running");
    assert!(
        recorded_states[2].starts_with("Terminal("),
        "返回前终态回执必须已 durable：{recorded_states:?}"
    );
    assert!(
        total_wait >= commit_wait * 3,
        "三次回执提交阻塞都应发生在返回前，实际总等待 {total_wait:?}"
    );
    assert!(
        tool_duration >= Duration::from_millis(25),
        "工具耗时不得丢失真实执行时间：{tool_duration:?}"
    );
    assert!(
        total_wait.saturating_sub(tool_duration) >= commit_wait * 3,
        "总耗时扣除工具执行后仍须包含三次回执等待：{total_wait:?} / {tool_duration:?}"
    );

    let records = crate::test_log::drain();
    let timing_message = find_log_message(&records, "tool execution timing completed:");
    let pending_ms = log_timing_field(timing_message, "pending_commit_wait_ms");
    let running_ms = log_timing_field(timing_message, "running_commit_wait_ms");
    let terminal_ms = log_timing_field(timing_message, "terminal_commit_wait_ms");
    let execution_ms = log_timing_field(timing_message, "execution_ms");
    let total_ms = log_timing_field(timing_message, "total_ms");
    assert!(
        pending_ms >= 160,
        "Pending 提交等待应被单独观测：{timing_message}"
    );
    assert!(
        running_ms >= 160,
        "Running 提交等待应被单独观测：{timing_message}"
    );
    assert!(
        terminal_ms >= 160,
        "Terminal 提交等待应被单独观测：{timing_message}"
    );
    assert_eq!(
        execution_ms,
        tool_duration.as_millis() as u64,
        "返回耗时与 timing 日志 execution_ms 必须同源"
    );
    let terminal_message = find_log_message(&records, "tool execution terminal:");
    assert_eq!(
        log_timing_field(terminal_message, "elapsed_ms"),
        execution_ms,
        "原 terminal 日志 elapsed_ms 必须与返回耗时同源"
    );
    assert!(
        total_ms >= pending_ms + running_ms + terminal_ms + execution_ms,
        "总耗时日志应覆盖各阶段之和：{timing_message}"
    );
}

#[tokio::test]
async fn background_placeholder_duration_measures_foreground_wait_not_receipt_commit() {
    let _capture = crate::test_log::begin();
    let commit_wait = Duration::from_millis(180);
    let threshold = Duration::from_millis(60);
    let (supervisor, states) = gated_supervisor(Duration::from_millis(800), commit_wait);

    let execute_started = std::time::Instant::now();
    let (outcome, placeholder_duration) = supervisor
        .execute(supervised_call(test_context(), Some(threshold), None))
        .await
        .expect("转后台执行应成功");
    let total_wait = execute_started.elapsed();

    assert!(success_text(&outcome).contains("background"));
    assert!(
        placeholder_duration >= Duration::from_millis(50),
        "后台占位耗时口径应覆盖前台观察窗口：{placeholder_duration:?}"
    );
    assert!(
        total_wait.saturating_sub(placeholder_duration) >= commit_wait * 3,
        "扣除前台观察窗口后仍须包含三次回执等待：{total_wait:?} / {placeholder_duration:?}"
    );
    assert!(
        total_wait >= commit_wait * 3,
        "Pending/Running/Backgrounded 三次提交阻塞都应发生在返回前，实际总等待 {total_wait:?}"
    );
    let recorded_states = states.receipt_states();
    assert!(
        recorded_states.iter().any(|state| state == "Backgrounded"),
        "返回前 Backgrounded 回执必须已 durable：{recorded_states:?}"
    );

    let records = crate::test_log::drain();
    let timing_message = find_log_message(&records, "tool execution timing completed:");
    assert!(
        timing_message.contains("disposition=backgrounded"),
        "后台耗时日志应明确时间口径：{timing_message}"
    );
    let pending_ms = log_timing_field(timing_message, "pending_commit_wait_ms");
    let running_ms = log_timing_field(timing_message, "running_commit_wait_ms");
    let execution_ms = log_timing_field(timing_message, "execution_ms");
    let backgrounded_ms = log_timing_field(timing_message, "backgrounded_commit_wait_ms");
    let total_ms = log_timing_field(timing_message, "total_ms");
    assert!(
        pending_ms >= 160,
        "Pending 提交等待应被观测：{timing_message}"
    );
    assert!(
        running_ms >= 160,
        "Running 提交等待应被观测：{timing_message}"
    );
    assert!(
        backgrounded_ms >= 160,
        "Backgrounded 提交等待应被观测：{timing_message}"
    );
    assert_eq!(
        execution_ms,
        placeholder_duration.as_millis() as u64,
        "后台占位返回耗时与 timing 日志 execution_ms 必须同源"
    );
    assert!(
        total_ms >= pending_ms + running_ms + backgrounded_ms + execution_ms,
        "总耗时日志应覆盖各阶段之和：{timing_message}"
    );
}

// ── 同一 durable receipt 身份的重复派发边界 ──────────────────────────

fn counting_tool_port(
    count: Arc<AtomicUsize>,
) -> Arc<dyn tools::published::execution::ToolExecutionPort> {
    testkit::tools::scripted_tool_execution_async(move |_invocation, _context| {
        let count = Arc::clone(&count);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            ToolExecutionOutcome::success_text("counted")
        }
    })
}

/// 首次提交 Pending 后、进入 Running 前重放同一身份，不能再次派发。
#[tokio::test]
async fn repeated_pending_receipt_does_not_dispatch_ordinary_tool() {
    let invocations = Arc::new(AtomicUsize::new(0));
    let ports = context::wire_isolated_context("session-1");
    let call = supervised_call(test_context(), None, None);
    let pending =
        ToolReceiptMutationData::pending(call.identity.clone(), call.input_preview.clone());
    assert!(
        ports
            .append
            .advance_tool_receipt(pending)
            .await
            .unwrap()
            .changed
    );
    let supervisor = ToolExecutionSupervisor::new(
        counting_tool_port(Arc::clone(&invocations)),
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(ports),
    );
    let replay = supervisor.execute(call).await;
    assert_eq!(invocations.load(Ordering::SeqCst), 0);
    assert!(matches!(
        replay,
        Err(super::ToolExecutionSupervisorError::Receipt(
            ToolReceiptMutationError::InvalidTransition
        ))
    ));
}

/// 相同 provider_call_id 但 durable receipt 身份（runtime_call_id / call_index）不同
/// 的合法调用不受去重边界影响，各自照常执行。
#[tokio::test]
async fn same_provider_call_id_with_different_receipt_identity_still_executes() {
    let invocations = Arc::new(AtomicUsize::new(0));
    let supervisor = ToolExecutionSupervisor::new(
        counting_tool_port(Arc::clone(&invocations)),
        sequential_test_tool_catalog("SleepTool", 300),
        ContextCoordinator::new(context::wire_isolated_context("session-1")),
    );
    let mut first = supervised_call(test_context(), None, None);
    first.identity.provider_call_id = Some("provider-call-duplicate".to_string());
    first.identity.call_index = 0;
    let mut second = supervised_call(test_context(), None, None);
    second.identity.provider_call_id = Some("provider-call-duplicate".to_string());
    second.identity.runtime_call_id = "runtime-call-2".to_string();
    second.identity.call_index = 1;

    let (first_result, second_result) =
        tokio::join!(supervisor.execute(first), supervisor.execute(second),);

    assert!(
        first_result.is_ok(),
        "首个合法调用应执行成功：{first_result:?}"
    );
    assert!(
        second_result.is_ok(),
        "相同 provider_call_id 但不同 durable 身份的调用应照常执行：{second_result:?}"
    );
    assert_eq!(
        invocations.load(Ordering::SeqCst),
        2,
        "两个不同真实身份的调用应各自执行一次"
    );
}
