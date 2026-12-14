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

#[tokio::test]
async fn only_main_receives_sub_run_notifications_with_its_own_session_id() {
    let hooks = Arc::new(MainHooks::default());
    let parent = SessionRunFixture::builder()
        .with_config(test_config_snapshot())
        .with_session_id("main-session")
        .with_hooks(hooks.clone())
        .build()
        .create(RunSpec::main())
        .expect("create main run");
    let (runner, _initial_guard) =
        test_runner_with_provider(Arc::new(ScriptedInvocationProvider::new(vec![
            successful_completion("done"),
        ])));
    let _guard = runner.parent_context.install(Arc::new(ParentRunFrame {
        run_id: parent.run().id().clone(),
        spec: parent.run().spec().clone(),
        context: Arc::new(parent.context().clone()),
    }));
    let ctx = test_ctx();
    let result = runner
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
        .await;
    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Completed {
            result: "done".into()
        }
    );
    assert_eq!(
        *hooks.0.lock().unwrap(),
        [
            (HookPointData::SubRunStart, "main-session".to_owned()),
            (HookPointData::SubRunStop, "main-session".to_owned()),
        ]
    );
}
