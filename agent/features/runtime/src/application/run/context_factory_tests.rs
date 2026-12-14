//! RuntimeContextFactory 的单一生产装配契约测试。
//!
//! 这些测试只通过 RunFactory 创建 RunInstance；不在测试中复制
//! RuntimeContextFactory 的 capability 选择或 Context 装配算法。

use std::sync::Arc;

use crate::application::interaction::port::InteractionBridge;
use crate::application::loop_engine::chat::{ChatEventSink, RuntimeStreamEvent};
use crate::application::run::creation::{RunCreationRequest, SessionState};
use crate::application::run::factory::RunFactory;
use crate::application::run::run_factory_support::SessionRunFixture;
use crate::domain::agent_run::RunSpec;
use crate::ports::UsageSink;
use audit::{UsageEmitOutcomeData, UsageRecordData};

struct RecordingUsageSink;

impl UsageSink for RecordingUsageSink {
    fn try_record(&self, _record: UsageRecordData) -> UsageEmitOutcomeData {
        UsageEmitOutcomeData::Accepted
    }
}

fn main_spec() -> RunSpec {
    RunSpec::main()
}

async fn dispatch_stop_hook(context: &crate::application::run::context::RuntimeContext) -> bool {
    use hook::{HookDirectiveData, HookInvocationData};
    use tokio_util::sync::CancellationToken;

    let outcome = context
        .hooks()
        .dispatch_at(
            HookInvocationData::Stop { run_steps: 1 },
            hook::HookDispatchContextData::new(std::path::PathBuf::from("/tmp/sub-stop-workspace")),
            &CancellationToken::new(),
        )
        .await;
    matches!(outcome.directive, HookDirectiveData::Block { .. })
}

async fn dispatch_sub_run_stop_hook(
    context: &crate::application::run::context::RuntimeContext,
) -> bool {
    use hook::HookInvocationData;
    use tokio_util::sync::CancellationToken;

    let outcome = context
        .hooks()
        .dispatch(
            HookInvocationData::SubRunStop {
                prompt: "prompt".to_string(),
                system: "system".to_string(),
                model_spec: None,
                result: "result".to_string(),
                run_steps: 1,
                is_error: false,
            },
            &CancellationToken::new(),
        )
        .await;
    !outcome.executions.is_empty()
}

fn blocking_hook_snapshot(revision: u64) -> share::config::domain::snapshot::ConfigSnapshot {
    use share::config::hooks::{HookEntry, HookEvent};
    use std::collections::HashMap;

    let mut config = share::config::Config::default();
    config.hooks.events = HashMap::from([
        (
            HookEvent::Stop,
            vec![HookEntry {
                matcher: String::new(),
                command: "printf 'refreshed hook' >&2; exit 1".to_string(),
                timeout: 2,
            }],
        ),
        (
            HookEvent::SubagentStop,
            vec![HookEntry {
                matcher: String::new(),
                command: "printf 'refreshed sub hook' >&2; exit 1".to_string(),
                timeout: 2,
            }],
        ),
    ]);
    share::config::domain::snapshot::ConfigSnapshot::new_with_revision(
        share::config::domain::snapshot::ConfigRevision::new(revision),
        config,
    )
}

#[tokio::test]
async fn main_run_uses_hooks_from_its_committed_config_snapshot() {
    let mut fixture = SessionRunFixture::builder()
        .with_config(blocking_hook_snapshot(2))
        .build();
    fixture.use_snapshot_hooks();
    let instance = fixture.create(main_spec()).expect("create main run");
    assert!(
        dispatch_stop_hook(instance.context()).await,
        "run-scoped Stop hook should block"
    );
    assert!(dispatch_sub_run_stop_hook(instance.context()).await);
}

#[tokio::test]
async fn sub_run_cannot_execute_configured_hooks_or_replace_parent_hooks() {
    use crate::application::run::run_factory_support::derived_run::ParentRunFixture;

    let mut parent_fixture = SessionRunFixture::default();
    parent_fixture.use_snapshot_hooks();
    let parent = parent_fixture
        .create(main_spec())
        .expect("create parent run");
    assert!(!dispatch_stop_hook(parent.context()).await);

    let mut sub_config = blocking_hook_snapshot(2).to_config();
    sub_config.agents.names.insert(
        "coder".to_string(),
        share::config::AgentInstanceConfig {
            role: "generic".to_string(),
            model: "test-provider/test-model".to_string(),
            ..Default::default()
        },
    );
    sub_config.agents.roles.insert(
        "generic".to_string(),
        share::config::AgentRoleDefinition::default(),
    );
    sub_config.models.default = "test-provider/test-model".to_string();
    sub_config.models.providers.insert(
        "test-provider".to_string(),
        share::config::models::ProviderModelsConfig {
            driver: "openai".to_string(),
            models: vec![share::config::models::ModelEntryConfig {
                id: "test-model".to_string(),
                context_window: 128_000,
                max_tokens: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let sub_snapshot = share::config::domain::snapshot::ConfigSnapshot::new_with_revision(
        share::config::domain::snapshot::ConfigRevision::new(2),
        sub_config,
    );
    let sub_session = SessionState::new(
        "sub-hook-session",
        std::path::PathBuf::from("/workspace/sub-hook"),
        "test-provider/test-model",
        sub_snapshot,
    );
    let sub_spec = main_spec()
        .derive_sub("coder", std::time::Duration::from_secs(30))
        .expect("derive sub spec");
    let sub = ParentRunFixture::new(parent_fixture.runtime_context_factory())
        .create(
            sub_spec,
            sub_session.snapshot_for_run(),
            parent.run().id().clone(),
            main_spec(),
            Arc::new(parent.context().clone()),
            crate::application::run::workspace_test_support::test_runtime_workspace_access(),
        )
        .expect("create sub run");

    assert!(
        !dispatch_stop_hook(sub.context()).await,
        "a sub run must never execute the user Stop command"
    );
    assert!(!dispatch_sub_run_stop_hook(sub.context()).await);
    assert!(!dispatch_stop_hook(parent.context()).await);
    assert!(!dispatch_sub_run_stop_hook(parent.context()).await);
}

#[test]
fn test_fixture_uses_the_production_run_factory_chain() {
    let fixture_source = include_str!("tests/run_factory_support.rs");
    let session_source = include_str!("tests/run_factory_support/session_run.rs");
    let derived_source = include_str!("tests/run_factory_support/derived_run.rs");

    for source in [fixture_source, session_source, derived_source] {
        assert!(!source.contains("RuntimeContext::new("));
        assert!(!source.contains(".prepare("));
        assert!(!source.contains("RunCapabilityBindings"));
    }
    assert!(session_source.contains("RunFactory::for_session"));
    assert!(session_source.contains(".create(request)"));
    assert!(derived_source.contains("RunFactory::for_parent"));
    assert!(derived_source.contains(".create(request)"));
}

#[test]
fn session_run_factory_preserves_committed_capability_bindings() {
    let interaction: Arc<dyn crate::application::interaction::port::InteractionPort> =
        Arc::new(InteractionBridge::new());
    let reasoning = Arc::new(std::sync::Mutex::new(
        crate::application::run::session_reasoning::SessionReasoningControl::from_model_default(
            share::reasoning::ReasoningLevel::High,
        ),
    ));
    let event_sink =
        crate::application::run::run_factory_support::doubles::RecordingEventSink::default();
    let fixture = SessionRunFixture::builder()
        .with_interaction(interaction.clone())
        .with_reasoning(reasoning.clone())
        .with_event_sink(event_sink.clone())
        .build();
    let instance = fixture
        .create(main_spec())
        .expect("production RunFactory should create a session instance");
    let context = instance.context().clone();

    assert!(instance.run().parent_id().is_none());
    assert_eq!(
        instance.session().revision(),
        fixture.session_snapshot().revision()
    );
    assert!(Arc::ptr_eq(
        &context.context().window,
        &fixture.committed_context().window
    ));
    assert!(Arc::ptr_eq(&context.memory(), fixture.memory()));
    assert!(Arc::ptr_eq(&context.provider(), fixture.provider()));
    assert!(Arc::ptr_eq(&context.tool_catalog(), fixture.tool_catalog()));
    assert!(Arc::ptr_eq(
        &context.tool_execution(),
        fixture.tool_execution()
    ));
    assert!(Arc::ptr_eq(&context.policy(), fixture.policy()));
    assert!(Arc::ptr_eq(&context.hooks(), fixture.hooks()));
    assert!(Arc::ptr_eq(&context.interaction(), fixture.interaction()));
    assert!(Arc::ptr_eq(&context.reasoning(), fixture.reasoning()));
    assert_eq!(context.usage().get(), None);
    assert!(!context.input().is_sealed());
    assert!(!context.cancel().token().is_cancelled());

    let marker = RuntimeStreamEvent::SystemMessage("session-route-marker".to_string());
    context.event_sink().try_send_event(marker);
    assert!(matches!(
        event_sink.events().as_slice(),
        [RuntimeStreamEvent::SystemMessage(message)] if message == "session-route-marker"
    ));
}

#[test]
fn session_and_sub_runs_share_the_factory_usage_sink() {
    use crate::application::run::run_factory_support::derived_run::ParentRunFixture;

    let usage_sink: Arc<dyn UsageSink> = Arc::new(RecordingUsageSink);
    let mut config = share::config::Config::default();
    config.agents.names.insert(
        "coder".to_string(),
        share::config::AgentInstanceConfig {
            role: "generic".to_string(),
            model: "test-provider/test-model".to_string(),
            ..Default::default()
        },
    );
    config.agents.roles.insert(
        "generic".to_string(),
        share::config::AgentRoleDefinition::default(),
    );
    config.models.default = "test-provider/test-model".to_string();
    config.models.providers.insert(
        "test-provider".to_string(),
        share::config::models::ProviderModelsConfig {
            driver: "openai".to_string(),
            models: vec![share::config::models::ModelEntryConfig {
                id: "test-model".to_string(),
                context_window: 128_000,
                max_tokens: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let fixture = SessionRunFixture::builder()
        .with_usage_sink(usage_sink.clone())
        .with_config(share::config::domain::snapshot::ConfigSnapshot::new(config))
        .build();
    let parent = fixture.create(main_spec()).expect("create parent run");
    let sub_spec = main_spec()
        .derive_sub("coder", std::time::Duration::from_secs(30))
        .expect("derive sub spec");
    let sub = ParentRunFixture::new(fixture.runtime_context_factory())
        .create(
            sub_spec,
            fixture.session_snapshot(),
            parent.run().id().clone(),
            main_spec(),
            Arc::new(parent.context().clone()),
            crate::application::run::workspace_test_support::test_runtime_workspace_access(),
        )
        .expect("create sub run");

    assert!(Arc::ptr_eq(
        &parent.context().clone().usage_sink(),
        &usage_sink
    ));
    assert!(Arc::ptr_eq(
        &sub.context().clone().usage_sink(),
        &usage_sink
    ));
}

#[test]
fn session_run_factory_creates_independent_per_run_resources() {
    let fixture = SessionRunFixture::default();
    let first = fixture.create(main_spec()).expect("create first run");
    let second = fixture.create(main_spec()).expect("create second run");

    assert!(Arc::ptr_eq(
        &first.context().clone().reasoning(),
        &second.context().clone().reasoning()
    ));
    first
        .context()
        .input()
        .push(sdk::ChatInputEvent::UserMessage {
            id: sdk::InputId::new_v7(),
            text: "first-only".to_string(),
            images: Vec::new(),
        });
    assert!(second
        .context()
        .input()
        .with_lock(|buffer| buffer.is_empty()));
    first.context().clone().cancel().token().cancel();
    assert!(!second.context().clone().cancel().token().is_cancelled());
    // usage tracker is now per-Session (shared across runs) — see
    // session_run_factory_shares_usage_tracker_across_runs
    first.context().clone().usage().update(17);
    assert_eq!(second.context().clone().usage().get(), Some(17));

    assert!(Arc::ptr_eq(
        &first.context().clone().tool_execution(),
        &second.context().clone().tool_execution()
    ));
    assert!(Arc::ptr_eq(
        &first.context().clone().policy(),
        &second.context().clone().policy()
    ));
}

#[test]
fn session_run_factory_shares_usage_tracker_across_runs() {
    let fixture = SessionRunFixture::default();
    let first = fixture.create(main_spec()).expect("create first run");
    let second = fixture.create(main_spec()).expect("create second run");

    // Per-Session tracker: second Run inherits the value set by the first,
    // so the compaction decision can use the last known API total instead
    // of falling back to a heuristic estimate on the first step.
    first.context().clone().usage().update(42_000);
    assert_eq!(second.context().clone().usage().get(), Some(42_000));

    // Mutations from the second Run are also visible to the first.
    second.context().clone().usage().update(99_000);
    assert_eq!(first.context().clone().usage().get(), Some(99_000));
}

#[test]
fn session_fixture_can_create_a_run_through_the_production_factory() {
    let fixture = SessionRunFixture::default();
    let instance = fixture
        .create(main_spec())
        .expect("production RunFactory should create a session instance");

    assert!(instance.run().parent_id().is_none());
    assert_eq!(
        instance.context().clone().config().revision(),
        fixture.session_snapshot().config().revision()
    );
    assert_eq!(instance.session().session_id(), "test-session");
    assert_eq!(instance.session().revision(), fixture.session_revision());
}

#[test]
fn run_factory_create_accepts_only_the_creation_request() {
    let source = include_str!("factory.rs");
    let signature = source
        .split("pub(crate) fn create(")
        .nth(1)
        .and_then(|tail| tail.split(") -> Result<RunInstance").next())
        .expect("RunFactory::create signature");

    assert!(signature.contains("request: RunCreationRequest"));
    assert!(!signature.contains("RunCreationBindings"));
    assert!(!signature.contains("RunCapabilityBindings"));
    assert!(!signature.contains("RuntimeContext"));
    assert!(!signature.contains("parent:"));
    assert!(!source.contains("RunPreparer"));
    assert!(!source.contains("PreparedRun"));
}

#[test]
fn run_factory_depends_only_on_runtime_context_factory() {
    let source = include_str!("factory.rs");

    assert!(source.contains("context_factory: Arc<RuntimeContextFactory>"));
    assert!(!source.contains("RuntimeContextResolver"));
    assert!(!source.contains("context_resolver"));
}

#[test]
fn runtime_context_factory_owns_the_single_preparation_algorithm() {
    let source = include_str!("context_factory.rs");

    for retired in [
        "trait RuntimeContextResolver",
        "struct MainRunContextResolver",
        "struct SubRunContextResolver",
        "fn prepare_independent(",
        "fn prepare_derived(",
        "pub(crate) fn create(",
        "pub fn select_interaction(",
        "pub fn select_interaction_with_parent(",
        "pub fn select_hook(",
        "pub fn select_reasoning(",
    ] {
        assert!(
            !source.contains(retired),
            "retired or parallel preparation path remains: {retired}"
        );
    }
    assert!(source.contains("pub(crate) fn prepare("));
    assert!(source.contains("fn bind_runtime_context("));
}

#[test]
fn runtime_context_construction_is_factory_private() {
    let context_source = include_str!("context.rs");
    let factory_source = include_str!("context_factory.rs");

    assert!(!context_source.contains("new_for_test"));
    assert!(!context_source.contains("pub fn new(\n        services: RuntimeServices"));
    assert!(!factory_source.contains("pub fn assemble("));
    assert!(!factory_source.contains("pub fn create("));
}

#[test]
fn run_factory_without_bound_session_fails_closed() {
    let fixture = SessionRunFixture::default();
    let session = SessionState::new(
        "session-1",
        std::path::PathBuf::from("/workspace"),
        "test/test-model",
        share::config::domain::snapshot::ConfigSnapshot::new(share::config::Config::default()),
    );
    let request = RunCreationRequest::new(main_spec(), session.snapshot_for_run(), None).unwrap();
    let parent = fixture.create(main_spec()).expect("create parent run");
    let factory = RunFactory::for_parent(
        fixture.runtime_context_factory(),
        crate::application::run::creation::ParentRunBindings::from_active_run(
            Arc::new(parent.context().clone()),
            crate::application::run::workspace_test_support::test_runtime_workspace_access(),
        ),
    );

    assert!(matches!(
        factory.create(request),
        Err(crate::application::run::creation::RunCreationError::ContextAssembly)
    ));
}

#[test]
fn parent_value_facts_without_parent_bindings_fail_closed_at_request_boundary() {
    let parent_spec = main_spec();
    let parent_run_id = crate::domain::agent_run::RunId::new_v7();
    let session = SessionState::new(
        "session-sub",
        std::path::PathBuf::from("/workspace/sub"),
        "test-provider/test-model",
        share::config::domain::snapshot::ConfigSnapshot::new_with_revision(
            share::config::domain::snapshot::ConfigRevision::new(1),
            share::config::Config::default(),
        ),
    );
    let spec = parent_spec
        .derive_sub("coder", std::time::Duration::from_secs(30))
        .unwrap();
    let request = RunCreationRequest::new(
        spec,
        session.snapshot_for_run(),
        Some(crate::application::run::creation::ParentRunFacts::new(
            parent_run_id,
            parent_spec,
        )),
    )
    .unwrap();

    assert!(request.parent().is_some());
    assert!(!include_str!("creation.rs")
        .split("pub struct RunCreationRequest")
        .nth(1)
        .and_then(|tail| tail.split("impl RunCreationRequest").next())
        .expect("RunCreationRequest definition")
        .contains("ParentRunBindings"));
}

#[test]
fn run_context_factory_does_not_construct_context_concrete_adapters() {
    // context_factory.rs 无内嵌测试模块（#[cfg(test)] 仅修饰单个测试辅助方法），
    // 因此直接对全文件断言，避免 split 截断漏检后段生产代码。
    let source = include_str!("context_factory.rs");
    assert!(
        !source.contains("WorkspaceSkillQueryFactory"),
        "RuntimeContextFactory 必须消费 Context 窄装配入口，不得原地构造 Context concrete adapter"
    );
    assert!(
        !source.contains("context::adapters::")
            && !source.contains("context::domain::")
            && !source.contains("context::application::")
            && !source.contains("context::ports::"),
        "RuntimeContextFactory 不得触达 Context 内部层模块路径"
    );
}

#[test]
fn run_root_activity_purpose_follows_spec_intent() {
    // 装配点把 spec intent 映射为 Run 根 Activity 目的：
    // ManualReflection Run 投影 Reflection，会话与手动压缩保持 Main。
    let fixture = SessionRunFixture::default();

    let reflection = fixture
        .create(RunSpec::manual_reflection())
        .expect("create manual reflection run");
    assert_eq!(
        reflection.context().clone().activities().run_purpose(),
        crate::application::activity::RunPurpose::Reflection
    );

    let main = fixture.create(main_spec()).expect("create main run");
    assert_eq!(
        main.context().clone().activities().run_purpose(),
        crate::application::activity::RunPurpose::Main
    );
}
