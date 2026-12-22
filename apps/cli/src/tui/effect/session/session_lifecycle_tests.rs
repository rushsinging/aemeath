use super::*;
use async_trait::async_trait;
use std::sync::Mutex;

struct RecordingCancelClient {
    calls: Mutex<Vec<sdk::ControlDeadline>>,
}

impl RecordingCancelClient {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.lock().expect("calls").len()
    }
}

#[async_trait]
impl sdk::AgentClient for RecordingCancelClient {
    fn cancel_current_run(&self, deadline: sdk::ControlDeadline) -> sdk::CancelCurrentRunOutcome {
        self.calls.lock().expect("calls").push(deadline);
        sdk::CancelCurrentRunOutcome::Accepted
    }

    async fn chat(&self, _input: sdk::ChatRequest) -> Result<sdk::ChatStream, sdk::SdkError> {
        unreachable!("shutdown 测试替身不提供 chat")
    }
}

fn test_app() -> App {
    App::new(
        "session-shutdown-test".to_string(),
        std::path::PathBuf::from("/tmp"),
        "test-model".to_string(),
    )
}

#[tokio::test]
async fn session_shutdown_idle_exit_does_not_request_cancellation() {
    let mut app = test_app();
    let client = RecordingCancelClient::new();

    let outcome = app.shutdown_session(&client).await;

    assert_eq!(
        outcome,
        ShutdownOutcome::AlreadyStopped {
            activity: ShutdownActivity::Idle
        },
        "空闲退出不得被判定为活跃模型/工具"
    );
    assert_eq!(
        client.call_count(),
        0,
        "空闲退出不应经 cancel 机制请求停止（无执行单元可取消）"
    );
}

#[tokio::test]
async fn session_shutdown_active_model_requests_cancellation_before_waiting() {
    let mut app = test_app();
    app.chat.start_processing();
    let client = RecordingCancelClient::new();

    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let outcome = app.shutdown_session(&client).await;

    assert_eq!(
        outcome,
        ShutdownOutcome::AlreadyStopped {
            activity: ShutdownActivity::ModelInvoking
        },
        "活跃模型调用退出须判定为 model_invoking"
    );
    assert_eq!(
        client.call_count(),
        1,
        "活跃模型退出必须经现有 cancel_current_run 机制显式请求停止"
    );
    let deadline = client.calls.lock().expect("calls")[0].unix_millis();
    assert!(
        deadline > before,
        "取消请求须带有效未来 deadline: deadline={deadline} before={before}"
    );
}

use crate::tui::adapter::tui_runtime_event::{
    TuiActivityAudience, TuiActivityDetail, TuiActivityKind, TuiActivityObservation,
    TuiActivitySource, TuiActivityState, TuiActivityTiming, TuiRunPurpose, UiActivityId,
};
use crate::tui::model::conversation::interaction::UiRunId;

fn observe_tool(app: &mut App, root_state: TuiActivityState, tool_state: TuiActivityState) {
    let run_id = UiRunId::from("run-1");
    let root = TuiActivityObservation {
        id: UiActivityId::from("root"),
        run_id: run_id.clone(),
        run_step_id: None,
        parent_activity_id: None,
        source: TuiActivitySource::Run,
        kind: TuiActivityKind::Run,
        state: root_state,
        detail: TuiActivityDetail::Run {
            purpose: TuiRunPurpose::Main,
        },
        audience: TuiActivityAudience::User,
        revision: 1,
        timing: TuiActivityTiming::default(),
    };
    let tool = TuiActivityObservation {
        id: UiActivityId::from("tool-1"),
        parent_activity_id: Some(root.id.clone()),
        source: TuiActivitySource::ToolCall("tool-1".to_owned()),
        kind: TuiActivityKind::ToolCall,
        state: tool_state,
        detail: TuiActivityDetail::Tool {
            name: "Read".into(),
            summary: None,
            parallel_count: 1,
        },
        revision: 2,
        ..root.clone()
    };
    app.model
        .conversation
        .activity_observations_mut()
        .replace_for_test(run_id, 2, vec![root, tool]);
}

#[tokio::test]
async fn session_shutdown_active_tool_requests_cancellation() {
    let mut app = test_app();
    observe_tool(
        &mut app,
        TuiActivityState::Running,
        TuiActivityState::Waiting,
    );
    let client = RecordingCancelClient::new();

    let outcome = app.shutdown_session(&client).await;

    assert_eq!(
        outcome,
        ShutdownOutcome::AlreadyStopped {
            activity: ShutdownActivity::ToolExecuting
        },
        "活跃工具退出须判定为 tool_executing"
    );
    assert_eq!(
        client.call_count(),
        1,
        "活跃工具退出必须请求取消以停止执行并允许清理"
    );
}

#[tokio::test]
async fn session_shutdown_only_counts_live_tools_under_a_live_root() {
    let mut app = test_app();
    let client = RecordingCancelClient::new();
    observe_tool(
        &mut app,
        TuiActivityState::Succeeded,
        TuiActivityState::Running,
    );
    assert_eq!(app.shutdown_activity(), ShutdownActivity::Idle);
    app.shutdown_session(&client).await;
    assert_eq!(client.call_count(), 0);

    observe_tool(
        &mut app,
        TuiActivityState::Running,
        TuiActivityState::Succeeded,
    );
    assert_eq!(app.shutdown_activity(), ShutdownActivity::ModelInvoking);
    app.shutdown_session(&client).await;
    assert_eq!(client.call_count(), 1);
}
