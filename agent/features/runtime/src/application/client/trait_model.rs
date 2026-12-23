use sdk::{ModelSummary, SdkError};

use super::accessors::AgentClientImpl;
use crate::ports::{ProviderBuildSpecData, ProviderFactory};
use config::ports::ConfigReader;
use config::resolve_provider_runtime;

type Result<T> = std::result::Result<T, SdkError>;

/// 一次解析的结果。只有会话变更成功后才发布给运行时和 TUI。
pub(crate) struct PreparedSessionModel {
    pub resolved: share::config::models::ResolvedModel,
    pub binding: crate::ports::ProviderBindingData,
    pub result: sdk::ModelSwitchResult,
}

/// 启动参数只作用于主会话，不传给反思等辅助调用。
#[derive(Clone, Default)]
pub(crate) struct MainModelOverrides {
    pub base_url: Option<String>,
    pub max_tokens: Option<u32>,
    pub context_size: usize,
}

impl MainModelOverrides {
    fn prepare(
        &self,
        model: share::config::models::ResolvedRuntimeModel,
        snapshot: &share::config::domain::snapshot::ConfigSnapshot,
        factory: &dyn ProviderFactory,
    ) -> std::result::Result<PreparedSessionModel, String> {
        let resolved = model.resolved_model().clone();
        let (binding, mut result) = build_provider_binding_from_runtime_model(
            model,
            snapshot,
            self.base_url.as_deref(),
            factory,
        )?;
        result.context_window =
            snapshot.resolve_context_size(Some(self.context_size), resolved.model.context_window);
        Ok(PreparedSessionModel {
            resolved,
            binding,
            result,
        })
    }

    pub(crate) fn restore(
        &self,
        saved: Option<&str>,
        snapshot: &share::config::domain::snapshot::ConfigSnapshot,
        factory: &dyn ProviderFactory,
    ) -> std::result::Result<PreparedSessionModel, String> {
        let model = snapshot
            .resolve_session_model(saved, self.max_tokens)
            .map_err(|e| e.to_string())?;
        self.prepare(model, snapshot, factory)
    }
}

pub(crate) async fn build_provider_binding_for_switch(
    selection: &str,
    query: &dyn ConfigReader,
    factory: &dyn ProviderFactory,
    overrides: &MainModelOverrides,
) -> std::result::Result<PreparedSessionModel, String> {
    let snapshot = query
        .snapshot()
        .await
        .map_err(|_| "config query unavailable (session switch in progress)".to_string())?;
    let model = snapshot
        .resolve_runtime_model(Some(selection), overrides.max_tokens)
        .map_err(|e| e.to_string())?;
    overrides.prepare(model, &snapshot, factory)
}

impl super::SessionRuntime {
    pub(crate) async fn switch_session_model(
        &self,
        session_id: &str,
        selection: &str,
        reasoning: &std::sync::Mutex<
            crate::application::run::session_reasoning::SessionReasoningControl,
        >,
    ) -> std::result::Result<sdk::ModelSwitchResult, String> {
        let prepared = build_provider_binding_for_switch(
            selection,
            self.config_query.as_ref(),
            self.provider_factory.as_ref(),
            &self.model_state.overrides,
        )
        .await?;
        super::session_model_persist::persist_resolved_model_for_session(
            &self.session_switch,
            session_id,
            &prepared.resolved,
        )
        .await
        .map_err(|e| format!("保存会话模型失败：{e}"))?;
        Ok(self.publish_session_model(prepared, reasoning))
    }

    pub(crate) fn publish_session_model(
        &self,
        prepared: PreparedSessionModel,
        reasoning: &std::sync::Mutex<
            crate::application::run::session_reasoning::SessionReasoningControl,
        >,
    ) -> sdk::ModelSwitchResult {
        let PreparedSessionModel {
            resolved,
            binding,
            mut result,
        } = prepared;
        let control = self
            .session_switch
            .committed_reasoning_control(binding.requested_reasoning);
        let effective = binding.model.resolve_reasoning(control.requested());
        result.reasoning_level = Some(effective);
        result.reasoning_active = Some(effective != share::reasoning::ReasoningLevel::Off);
        *reasoning.lock().unwrap_or_else(|e| e.into_inner()) = control;
        let config = self.session_switch.committed_config_snapshot();
        let mut state = self
            .session_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        state.update_session_binding(
            self.session_switch.committed_session().id.clone(),
            &binding,
            config,
        );
        self.model_state
            .publish(resolved, std::sync::Arc::new(binding));
        result
    }
}

pub(crate) fn build_provider_binding_from_runtime_model(
    runtime_model: share::config::models::ResolvedRuntimeModel,
    snapshot: &share::config::domain::snapshot::ConfigSnapshot,
    base_url_override: Option<&str>,
    factory: &dyn ProviderFactory,
) -> std::result::Result<(crate::ports::ProviderBindingData, sdk::ModelSwitchResult), String> {
    let resolved_model = runtime_model.resolved_model().clone();

    let driver = resolved_model.driver.as_str();

    let api_key = non_empty_string(&resolved_model.source_config.api_key).ok_or_else(|| {
        format!(
            "API key 未设置。请为 {} 配置 api_key，或设置对应环境变量。",
            resolved_model.source_key
        )
    })?;

    let runtime_provider = resolve_provider_runtime(snapshot, &resolved_model, base_url_override);
    let base_url = runtime_provider.base_url;

    let requested_reasoning = resolved_model
        .model
        .reasoning_effort
        .as_deref()
        .and_then(share::reasoning::ReasoningLevel::parse)
        .unwrap_or(if resolved_model.model.reasoning.unwrap_or(true) {
            share::reasoning::ReasoningLevel::Medium
        } else {
            share::reasoning::ReasoningLevel::Off
        });

    let spec = ProviderBuildSpecData {
        driver: driver.to_string(),
        source_key: resolved_model.source_key.clone(),
        api_style: resolved_model.model.api_style.clone(),
        api_key,
        base_url,
        model: resolved_model.model.id.clone(),
        max_tokens: runtime_model.max_tokens(),
        requested_reasoning,
        context_window: if resolved_model.model.context_window > 0 {
            Some(resolved_model.model.context_window)
        } else {
            None
        },
        timeout: std::time::Duration::from_secs(snapshot.api_timeout_secs()),
        user_agent: runtime_provider.user_agent,
    };

    let binding = factory.build(spec).map_err(|e| e.to_string())?;

    let result = sdk::ModelSwitchResult {
        display_name: super::mapping::model_display(&resolved_model),
        context_window: resolved_model.model.context_window,
        reasoning_active: Some(requested_reasoning != share::reasoning::ReasoningLevel::Off),
        reasoning_level: Some(binding.model.resolve_reasoning(requested_reasoning)),
        reasoning_effort_map: Some(
            binding
                .model
                .reasoning_effort_map()
                .into_iter()
                .map(|(requested, effective)| sdk::ReasoningEffortMapping {
                    requested,
                    effective,
                })
                .collect(),
        ),
    };

    Ok((binding, result))
}

pub(super) async fn list_models_impl(me: &AgentClientImpl) -> Result<Vec<ModelSummary>> {
    let snapshot = me
        .inner
        .shell
        .config_query
        .snapshot()
        .await
        .map_err(|_| SdkError::Internal("config query unavailable".to_string()))?;
    Ok(snapshot
        .list_models()
        .into_iter()
        .map(|(provider, model)| ModelSummary {
            provider,
            id: model.id,
            name: model.name,
            context_window: model.context_window,
            max_tokens: model.max_tokens,
        })
        .collect())
}

fn non_empty_string(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

#[cfg(test)]
pub(crate) use tests::test_factory;

#[cfg(test)]
#[path = "trait_model_tests.rs"]
mod tests;
