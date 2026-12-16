//! `CompactModelResolver` 的模型选择、窗口与缓存语义。

use super::*;
use crate::ports::ProviderBuildSpecData;
use share::config::models::{ModelEntryConfig, ProviderModelsConfig};
use share::config::Config;
use share::reasoning::ReasoningLevel;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct FakeConfigReader {
    snapshot: std::sync::Mutex<ConfigSnapshot>,
    changes: tokio::sync::watch::Sender<ConfigSnapshot>,
}

impl FakeConfigReader {
    pub(crate) fn new(snapshot: ConfigSnapshot) -> Self {
        let (changes, _receiver) = tokio::sync::watch::channel(snapshot.clone());
        Self {
            snapshot: std::sync::Mutex::new(snapshot),
            changes,
        }
    }

    fn set_snapshot(&self, snapshot: ConfigSnapshot) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = snapshot.clone();
        let _ = self.changes.send(snapshot);
    }
}

#[async_trait::async_trait]
impl config::ports::ConfigReader for FakeConfigReader {
    fn committed_snapshot(&self) -> ConfigSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn subscribe_committed(&self) -> tokio::sync::watch::Receiver<ConfigSnapshot> {
        self.changes.subscribe()
    }

    async fn refresh_if_sources_changed(
        &self,
    ) -> std::result::Result<config::ConfigRefreshOutcomeData, share::error::DomainError> {
        Ok(config::ConfigRefreshOutcomeData::Unchanged)
    }

    async fn snapshot(&self) -> std::result::Result<ConfigSnapshot, share::error::DomainError> {
        Ok(self.committed_snapshot())
    }

    async fn subscribe(
        &self,
    ) -> std::result::Result<config::ConfigSubscriptionData, share::error::DomainError> {
        let changes = self.subscribe_committed();
        let initial = changes.borrow().clone();
        Ok(config::ConfigSubscriptionData { initial, changes })
    }
}

#[derive(Default)]
pub(crate) struct RecordingFactory {
    builds: Arc<AtomicUsize>,
}

impl ProviderFactory for RecordingFactory {
    fn build(
        &self,
        spec: ProviderBuildSpecData,
    ) -> Result<ProviderBindingData, provider::ProviderError> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderBindingData {
            provider: crate::ports::provider_port::fake::port(),
            model: provider::ModelInfo {
                provider: spec.source_key.clone(),
                model: spec.model.clone(),
                supports_tools: true,
                supports_parallel_tool_calls: true,
                supports_streaming: true,
                supported_reasoning: vec![share::reasoning::ReasoningLevel::Off],
                server_effort_map: Vec::new(),
                context_limit: spec.context_window,
                output_limit: Some(spec.max_tokens as usize),
            },
            max_tokens: spec.max_tokens,
            requested_reasoning: spec.requested_reasoning,
        })
    }
}

pub(crate) fn snapshot_with(compact_model: Option<&str>) -> ConfigSnapshot {
    let mut config = Config::default();
    config.models.default = "local/session-model".into();
    config.models.providers.insert(
        "local".into(),
        ProviderModelsConfig {
            driver: "openai".into(),
            api_key: "test-key".into(),
            models: vec![
                ModelEntryConfig {
                    id: "session-model".into(),
                    name: "Session Model".into(),
                    context_window: 200_000,
                    max_tokens: 8_192,
                    ..Default::default()
                },
                ModelEntryConfig {
                    id: "compact-model".into(),
                    name: "Compact Model".into(),
                    context_window: 32_000,
                    max_tokens: 4_096,
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
    );
    if let Some(selection) = compact_model {
        config.context.compact_model = Some(selection.to_string());
    }
    ConfigSnapshot::new(config)
}

pub(crate) fn resolver(
    snapshot: ConfigSnapshot,
    session_model: SessionModelSlotData,
) -> (
    CompactModelResolver,
    Arc<AtomicUsize>,
    Arc<FakeConfigReader>,
) {
    let builds = Arc::new(AtomicUsize::new(0));
    let reader = Arc::new(FakeConfigReader::new(snapshot));
    let resolver = CompactModelResolver::new(
        reader.clone(),
        Arc::new(RecordingFactory {
            builds: builds.clone(),
        }),
        session_model,
    );
    (resolver, builds, reader)
}

fn session_state(
    snapshot: &ConfigSnapshot,
    selection: &str,
    context_window: usize,
) -> crate::application::client::SessionModelState {
    let resolved = snapshot
        .resolve_model_selection(selection)
        .expect("session model must resolve");
    let model_id = resolved.model.id.clone();
    crate::application::client::SessionModelState::new(
        resolved,
        Arc::new(ProviderBindingData {
            provider: crate::ports::provider_port::fake::port(),
            model: provider::ModelInfo {
                provider: "local".into(),
                model: model_id,
                supports_tools: true,
                supports_parallel_tool_calls: true,
                supports_streaming: true,
                supported_reasoning: vec![share::reasoning::ReasoningLevel::Off],
                server_effort_map: Vec::new(),
                context_limit: Some(context_window),
                output_limit: Some(8_192),
            },
            max_tokens: 8_192,
            requested_reasoning: ReasoningLevel::Off,
        }),
    )
}

pub(crate) fn bound_slot(snapshot: &ConfigSnapshot) -> SessionModelSlotData {
    let slot = SessionModelSlotData::new();
    slot.bind(session_state(snapshot, "local/session-model", 200_000));
    slot
}

#[test]
fn unset_compact_model_follows_current_session_model() {
    let snapshot = snapshot_with(None);
    let (resolver, builds, _reader) = resolver(snapshot.clone(), bound_slot(&snapshot));

    let target = resolver.resolve().expect("session model must resolve");

    assert_eq!(target.origin(), CompactModelOrigin::SessionModel);
    assert_eq!(target.binding().model.model, "session-model");
    assert_eq!(target.context_window(), Some(200_000));
    assert_eq!(
        builds.load(Ordering::SeqCst),
        0,
        "跟随会话模型不应构建新 binding"
    );
}

#[test]
fn configured_compact_model_uses_configured_selection() {
    let snapshot = snapshot_with(Some("local/compact-model"));
    let (resolver, builds, _reader) = resolver(snapshot.clone(), bound_slot(&snapshot));

    let target = resolver.resolve().expect("configured model must resolve");

    assert_eq!(target.origin(), CompactModelOrigin::Configured);
    assert_eq!(target.binding().model.model, "compact-model");
    assert_eq!(target.context_window(), Some(32_000));
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    assert!(target.model_identity().contains("compact-model"));
}

#[test]
fn configured_selection_reuses_cached_binding_across_resolves() {
    let snapshot = snapshot_with(Some("local/compact-model"));
    let (resolver, builds, _reader) = resolver(snapshot.clone(), bound_slot(&snapshot));

    let first = resolver.resolve().expect("first resolve");
    let second = resolver.resolve().expect("second resolve");

    assert_eq!(first.binding().model.model, second.binding().model.model);
    assert_eq!(
        builds.load(Ordering::SeqCst),
        1,
        "同一 selection 重复 compact 不得重复构建 binding"
    );
}

#[test]
fn changed_selection_rebuilds_binding() {
    let first_snapshot = snapshot_with(Some("local/compact-model"));
    let (resolver, builds, reader) = resolver(first_snapshot.clone(), bound_slot(&first_snapshot));
    assert_eq!(
        resolver
            .resolve()
            .expect("first resolve")
            .binding()
            .model
            .model,
        "compact-model"
    );

    reader.set_snapshot(snapshot_with(Some("local/session-model")));

    assert_eq!(
        resolver
            .resolve()
            .expect("second resolve")
            .binding()
            .model
            .model,
        "session-model"
    );
    assert_eq!(
        builds.load(Ordering::SeqCst),
        2,
        "selection 变化必须重建 binding"
    );
}

#[test]
fn unknown_configured_selection_returns_typed_error() {
    let snapshot = snapshot_with(Some("local/missing-model"));
    let (resolver, _builds, _reader) = resolver(snapshot.clone(), bound_slot(&snapshot));

    let error = resolver
        .resolve()
        .expect_err("未知 selection 必须报错，而不是回退会话模型");

    assert!(
        matches!(error, CompactModelResolveError::Selection(_)),
        "实际错误：{error:?}"
    );
}

#[test]
fn unbound_session_model_without_configuration_returns_typed_error() {
    let snapshot = snapshot_with(None);
    let (resolver, _builds, _reader) = resolver(snapshot, SessionModelSlotData::new());

    let error = resolver.resolve().expect_err("未绑定会话模型时必须报错");

    assert_eq!(error, CompactModelResolveError::SessionModelUnavailable);
}

#[test]
fn session_model_switch_is_observed_by_later_resolves() {
    let snapshot = snapshot_with(None);
    let slot = SessionModelSlotData::new();
    slot.bind(session_state(&snapshot, "local/session-model", 200_000));
    let (resolver, _builds, _reader) = resolver(snapshot.clone(), slot.clone());

    assert_eq!(
        resolver
            .resolve()
            .expect("before switch")
            .binding()
            .model
            .model,
        "session-model"
    );

    slot.bind(session_state(&snapshot, "local/compact-model", 32_000));

    let target = resolver.resolve().expect("after switch");
    assert_eq!(target.binding().model.model, "compact-model");
    assert_eq!(target.context_window(), Some(32_000));
}

// ─── #2142：to_llm_binding 投影（compact LLM 绑定唯一投影点） ───

#[test]
fn to_llm_binding_follows_session_model_when_unset() {
    let snapshot = snapshot_with(None);
    let slot = bound_slot(&snapshot);
    let (resolver, _builds, _reader) = resolver(snapshot, slot);

    let binding = resolver
        .to_llm_binding()
        .expect("未配置 compact_model 时必须跟随会话模型");

    assert_eq!(binding.model.model, "session-model");
    assert_eq!(binding.model.provider, "local");
    // 预算 = min(COMPACT_MAX_OUTPUT_TOKENS, binding.max_tokens) = min(16384, 8192)。
    assert_eq!(binding.max_output_tokens, 8_192);
    assert_eq!(binding.compact_context_window, Some(200_000));
}

#[test]
fn to_llm_binding_uses_configured_selection_with_its_window_and_budget() {
    let snapshot = snapshot_with(Some("local/compact-model"));
    let slot = bound_slot(&snapshot);
    let (resolver, _builds, _reader) = resolver(snapshot, slot);

    let binding = resolver
        .to_llm_binding()
        .expect("配置了 compact_model 时必须解析出 binding");

    assert_eq!(binding.model.model, "compact-model");
    // compact-model 自身预算 4096 < 默认摘要预算 16384。
    assert_eq!(binding.max_output_tokens, 4_096);
    assert_eq!(binding.compact_context_window, Some(32_000));
}

#[test]
fn compact_settings_reach_cached_and_explicit_bindings_after_reload() {
    use share::config::domain::merge::apply_patch;

    let initial = snapshot_with(Some("local/compact-model"));
    let (resolver, builds, reader) = resolver(initial.clone(), bound_slot(&initial));
    let defaults = resolver.to_llm_binding().unwrap();
    assert_eq!(defaults.reasoning, ReasoningLevel::Low);
    assert_eq!(defaults.max_concurrency, 5);
    assert_eq!(defaults.max_output_tokens, 4096);

    let patch = serde_json::from_str(
        r#"{"context":{"compact_concurrency":2,"compact_reasoning":"medium","compact_max_output_tokens":2048}}"#,
    )
    .unwrap();
    reader.set_snapshot(ConfigSnapshot::new(apply_patch(initial.to_config(), patch)));
    let refreshed = resolver.to_llm_binding().unwrap();
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    for binding in [
        refreshed,
        resolver
            .resolve_explicit_binding("local/compact-model")
            .unwrap(),
    ] {
        assert_eq!(binding.max_concurrency, 2);
        assert_eq!(binding.reasoning, ReasoningLevel::Medium);
        assert_eq!(binding.max_output_tokens, 2048);
    }
}

#[test]
fn to_llm_binding_returns_none_when_selection_unresolvable() {
    let snapshot = snapshot_with(Some("local/missing-model"));
    let slot = bound_slot(&snapshot);
    let (resolver, _builds, _reader) = resolver(snapshot, slot);

    assert!(
        resolver.to_llm_binding().is_none(),
        "selection 无法解析时必须投影为 None（本地压缩回退）"
    );
}

#[test]
fn to_llm_binding_returns_none_when_session_model_unbound() {
    let snapshot = snapshot_with(None);
    let (resolver, _builds, _reader) = resolver(snapshot, SessionModelSlotData::new());

    assert!(
        resolver.to_llm_binding().is_none(),
        "未绑定会话模型且未配置 compact_model 时必须投影为 None"
    );
}

#[tokio::test]
async fn to_llm_binding_carries_binding_invoke_port() {
    // invoker 与 model 必须同源（#2146 单端口）：投影携带的 invoker 即
    // resolve 出的 binding 自带的 provider，文本消费走默认方法
    // invoke_text（此处 fake 返回 "hello"，证明收口链路通）。
    let snapshot = snapshot_with(Some("local/compact-model"));
    let slot = bound_slot(&snapshot);
    let (resolver, _builds, _reader) = resolver(snapshot, slot);

    let binding = resolver.to_llm_binding().expect("binding");

    let result = binding
        .invoker
        .invoke_text(
            &binding.model,
            &provider::ProviderRequestData::new(
                "compact-model".to_string(),
                Vec::new(),
                1,
                share::reasoning::ReasoningLevel::Off,
            ),
        )
        .await;
    let output = result.expect("默认 invoke_text 收口必须成功");
    assert_eq!(output.text, "hello");
    assert_eq!(output.completion_reason.as_deref(), Some("end_turn"));
}
