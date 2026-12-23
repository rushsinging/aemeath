use super::*;
use config::ports::ConfigReader;
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::models::{ModelEntryConfig, ProviderModelsConfig};
use share::config::Config;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct CountingQuery {
    reads: AtomicUsize,
    snapshot: ConfigSnapshot,
}

#[async_trait::async_trait]
impl ConfigReader for CountingQuery {
    fn committed_snapshot(&self) -> ConfigSnapshot {
        self.snapshot.clone()
    }

    fn subscribe_committed(&self) -> tokio::sync::watch::Receiver<ConfigSnapshot> {
        let (sender, receiver) = tokio::sync::watch::channel(self.snapshot.clone());
        let _ = sender; // fake：不广播
        receiver
    }

    async fn refresh_if_sources_changed(
        &self,
    ) -> std::result::Result<config::ConfigRefreshOutcomeData, share::error::DomainError> {
        Ok(config::ConfigRefreshOutcomeData::Unchanged)
    }

    async fn snapshot(&self) -> std::result::Result<ConfigSnapshot, share::error::DomainError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.snapshot.clone())
    }

    async fn subscribe(
        &self,
    ) -> std::result::Result<config::ConfigSubscriptionData, share::error::DomainError> {
        Err(share::error::DomainError::unavailable(
            "config",
            "配置读取暂不可用",
        ))
    }
}

fn query() -> CountingQuery {
    let mut config = Config::default();
    config.models.default = "local/test-model".into();
    config.models.providers.insert(
        "local".into(),
        ProviderModelsConfig {
            driver: "openai".into(),
            api_key: "test-key".into(),
            models: vec![ModelEntryConfig {
                id: "test-model".into(),
                name: "Test Model".into(),
                context_window: 8192,
                max_tokens: 1024,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    CountingQuery {
        reads: AtomicUsize::new(0),
        snapshot: ConfigSnapshot::new(config),
    }
}

#[tokio::test]
async fn model_switch_reads_injected_snapshot_once() {
    let query = query();
    let factory = test_factory();
    let overrides = MainModelOverrides {
        max_tokens: Some(512),
        context_size: 4096,
        base_url: Some("http://127.0.0.1:4321".into()),
    };
    let prepared =
        build_provider_binding_for_switch("local/test-model", &query, factory.as_ref(), &overrides)
            .await
            .unwrap();
    assert_eq!(prepared.result.display_name, "local/Test Model");
    assert_eq!(prepared.binding.max_tokens, 512);
    assert_eq!(prepared.result.context_window, 4096);
    let restored = overrides
        .restore(Some("local/test-model"), &query.snapshot, factory.as_ref())
        .unwrap();
    assert_eq!(restored.binding.max_tokens, 512);
    assert_eq!(restored.result.context_window, 4096);
    assert_eq!(prepared.resolved.model.id, prepared.binding.model.model);
    assert_eq!(
        prepared.resolved.source_key,
        prepared.binding.model.provider
    );
    assert_eq!(query.reads.load(Ordering::SeqCst), 1);
}

// Test factory — builds a ProviderBindingData wrapping a pure Fake ProviderPort.
// Does NOT construct a provider client; uses the runtime port's FakeProvider contract.
pub(crate) fn test_factory() -> Arc<dyn ProviderFactory> {
    use crate::ports::provider_port::{ProviderError, ProviderErrorKind, ReasoningLevel};
    use crate::ports::LlmInvokePort as ProviderPortTrait;

    // 能力查询已删除（#1880）：binding 持全量 ModelInfo，port 只负责 invoke。
    // #2146：实现归 provider test_support，测试只提供脚本。
    fn test_port() -> std::sync::Arc<dyn crate::ports::LlmInvokePort> {
        testkit::provider::scripted_llm(|_request| {
            Err(ProviderError::fatal(
                ProviderErrorKind::UpstreamUnavailable,
                "test provider does not support invocation",
            ))
        })
    }

    struct TestFactory;
    impl ProviderFactory for TestFactory {
        fn build(
            &self,
            spec: ProviderBuildSpecData,
        ) -> std::result::Result<crate::ports::ProviderBindingData, ProviderError> {
            let model = provider::ModelInfo {
                provider: spec.source_key.clone(),
                model: spec.model.clone(),
                supports_tools: true,
                supports_parallel_tool_calls: true,
                supports_streaming: true,
                supported_reasoning: vec![
                    ReasoningLevel::Off,
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                ],
                server_effort_map: Vec::new(),
                context_limit: spec.context_window,
                output_limit: Some(spec.max_tokens as usize),
            };
            let port: Arc<dyn ProviderPortTrait> = test_port();
            Ok(crate::ports::ProviderBindingData {
                provider: port,
                model,
                max_tokens: spec.max_tokens,
                requested_reasoning: spec.requested_reasoning,
            })
        }
    }

    Arc::new(TestFactory)
}
