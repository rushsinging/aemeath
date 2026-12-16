use super::*;
use crate::application::run::context::ParentRunFrame;
use crate::application::run::run_factory_support::SessionRunFixture;
use crate::domain::agent_run::RunSpec;
use hook::{
    HookCancellationSignal, HookDispatchContextData, HookDispatcher, HookInvocationData,
    HookOutcomeData, HookPointData,
};

#[derive(Default)]
struct MainHooks(std::sync::Mutex<Vec<(HookPointData, String)>>);

impl MainHooks {
    fn assert_child_notifications(&self) {
        assert_eq!(
            *self.0.lock().unwrap(),
            [
                (HookPointData::SubRunStart, "main-session".to_owned()),
                (HookPointData::SubRunStop, "main-session".to_owned()),
            ]
        );
    }
}

#[async_trait]
impl HookDispatcher for MainHooks {
    async fn dispatch(
        &self,
        _: HookInvocationData,
        _: &dyn HookCancellationSignal,
    ) -> HookOutcomeData {
        panic!("sub-run notifications require the main session identity")
    }

    async fn dispatch_at(
        &self,
        invocation: HookInvocationData,
        context: HookDispatchContextData,
        _: &dyn HookCancellationSignal,
    ) -> HookOutcomeData {
        self.0
            .lock()
            .unwrap()
            .push((invocation.point(), context.session_id().unwrap().to_owned()));
        HookOutcomeData::proceed()
    }
}

fn main_frame(hooks: Arc<MainHooks>) -> Arc<ParentRunFrame> {
    let parent = SessionRunFixture::builder()
        .with_config(test_config_snapshot())
        .with_session_id("main-session")
        .with_hooks(hooks)
        .build()
        .create(RunSpec::main())
        .expect("create main run");
    Arc::new(ParentRunFrame {
        run_id: parent.run().id().clone(),
        spec: parent.run().spec().clone(),
        context: Arc::new(parent.context().clone()),
    })
}

async fn run_child(
    runner: &CliAgentRunner,
    ctx: &ToolExecutionContext,
) -> tools::published::agent::AgentRunTerminal {
    runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await
}

#[tokio::test]
async fn closed_run_still_notifies_main_when_a_child_is_cancelled_late() {
    use crate::application::activity::ActivityTerminal;

    let hooks = Arc::new(MainHooks::default());
    let parent = main_frame(hooks.clone());
    let activities = parent.context.activities();
    let calls = Arc::new(std::sync::Mutex::new(0));
    let (runner, _initial_guard) = test_runner_with_blocking_provider(calls.clone());
    let _guard = runner.parent_context.install(parent.clone());
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = crate::application::run::workspace_test_support::test_tool_execution_context(
        std::env::current_dir().unwrap(),
        cancel.clone(),
    )
    .with_sub_session_id(sdk::SessionId::new_v7());
    let close_parent = async {
        wait_for_provider_call(&calls).await;
        assert!(activities.live_run_root_id().is_some());
        activities.close_run(ActivityTerminal::Succeeded);
        let revision = activities.snapshot().revision;
        cancel.cancel();
        revision
    };
    let (result, closed_revision) = tokio::join!(run_child(&runner, &ctx), close_parent);
    assert_eq!(result, tools::published::agent::AgentRunTerminal::Cancelled);
    hooks.assert_child_notifications();
    assert!(activities.live_run_root_id().is_none());
    assert_eq!(activities.snapshot().revision, closed_revision);
}

#[tokio::test]
async fn only_main_receives_sub_run_notifications_with_its_own_session_id() {
    let hooks = Arc::new(MainHooks::default());
    let (runner, _initial_guard) =
        test_runner_with_provider(Arc::new(ScriptedInvocationProvider::new(vec![
            successful_completion("done"),
        ])));
    let _guard = runner.parent_context.install(main_frame(hooks.clone()));
    let result = run_child(&runner, &test_ctx()).await;
    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Completed {
            result: "done".into()
        }
    );
    hooks.assert_child_notifications();
}
