//! Startup session 解析：startup resume 视图 → SDK backing 映射（from_args 职责 1）。
//!
//! `wire_agent_client_from_args` 只消费这里产出的 `(session_id, Option<backing>)`；
//! 逐字段映射语义由 `startup_resume_tests` 锁定，`FinalizeCause` 枚举完备性
//! 由 `sdk_event_mapper_tests` 承担。

use sdk::SdkError;
use sdk::{LocalResumedSessionStep, LocalSessionResumeBacking};

use super::mapping::map_finalize_cause_to_sdk;
use super::InitialProviderAssemblyData;
use share::config::domain::snapshot::ConfigSnapshot;

impl InitialProviderAssemblyData {
    /// Composition 提供选型规则。恢复时只在目标项目配置准备好后构建一次绑定。
    pub async fn prepare(
        coordinator: &crate::SessionSwitchCoordinator,
        args: &sdk::ChatBootstrapArgs,
        factory: &dyn crate::ports::ProviderFactory,
        resolve: impl FnOnce(
            Option<&str>,
            &ConfigSnapshot,
        ) -> Result<share::config::models::ResolvedRuntimeModel, String>,
    ) -> Result<Self, SdkError> {
        let build = |saved: Option<&str>, snapshot: &ConfigSnapshot| {
            let model = resolve(saved, snapshot)?;
            let resolved = model.resolved_model().clone();
            let settings =
                crate::resolve_model_runtime_settings(model.max_tokens(), &resolved.model);
            let (binding, _) = super::build_provider_binding_from_runtime_model(
                model,
                snapshot,
                args.base_url.as_deref(),
                factory,
            )?;
            Ok::<_, String>(Self::new(
                binding,
                resolved,
                settings,
                super::SessionModelSlotData::new(),
            ))
        };
        let Some(id) = args.resume.as_deref() else {
            return build(None, &coordinator.committed_config_snapshot()).map_err(SdkError::Init);
        };
        // 启动还需装配工具和提示词，等这些步骤成功后再写覆盖值。
        let (restore, mut provider) = coordinator
            .resume_with_model(id, |saved, snapshot| {
                build(saved, snapshot).map(|provider| (provider, None))
            })
            .await
            .map_err(|error| {
                SdkError::Init(format!("startup resume of session {id} failed: {error}"))
            })?;
        provider.restore = Some(restore);
        Ok(provider)
    }
}

/// 将 resume view 逐字段映射为 SDK `LocalSessionResumeBacking`。
///
/// created_at 解析失败时退化为 0（resume 历史展示降级），不阻断 bootstrap。
pub(crate) fn map_resume_view_to_sdk_backing(
    restore: context::session::SessionRestore,
) -> LocalSessionResumeBacking {
    LocalSessionResumeBacking {
        steps: restore
            .display_steps
            .into_iter()
            .map(|step| LocalResumedSessionStep {
                run_id: step.run_id,
                step_id: step.step_id,
                message_segments: step.message_segments,
                agent_sub_sessions: step.agent_sub_sessions,
                finalize_cause: step.finalize_cause.map(map_finalize_cause_to_sdk),
                duration_ms: step.duration_ms,
            })
            .collect(),
        display_history: restore
            .display_history
            .map(crate::application::client::display_history_index_to_sdk),
        session_id: restore.session_id,
        created_at: chrono::DateTime::parse_from_rfc3339(&restore.created_at)
            .map(|date_time| date_time.timestamp_millis() as u64)
            .unwrap_or(0),
        compacted: restore.compacted,
    }
}

/// 解析启动 session：
/// - `resume` 指定 session → 经 wiring 恢复并映射 SDK backing；
/// - 无 `resume` → 使用 wiring 已提交的 canonical session id；
/// - 恢复失败 → `SdkError::Init`（跨项目 resume 由 wiring 侧拒绝，committed snapshot 不变）。
pub(crate) async fn resolve_startup_session(
    resume: Option<&str>,
    coordinator: &crate::SessionSwitchCoordinator,
    resolved: &share::config::models::ResolvedModel,
    restore: Option<context::session::SessionRestore>,
) -> Result<(String, Option<LocalSessionResumeBacking>), SdkError> {
    let session = coordinator.committed_session();
    let session_id = session.id.clone();
    if resume != restore.as_ref().map(|view| view.session_id.as_str())
        || resume.is_some_and(|id| id != session_id)
    {
        return Err(SdkError::Init("恢复会话身份不匹配".into()));
    }
    match &restore {
        Some(restore) => {
            log::info!(
                target: crate::LOG_TARGET,
                "startup resume: {}",
                restore.session_id
            );
            log::debug!(
                target: crate::LOG_TARGET,
                "resume_lifecycle boundary=startup_view stage=view_created session_id={} display_index_steps={} legacy_steps={} active_messages={}",
                restore.session_id,
                restore
                    .display_history
                    .as_ref()
                    .map_or(0, |index| index.steps().len()),
                restore.display_steps.len(),
                restore.active_messages.len(),
            );
        }
        None => log::info!(target: crate::LOG_TARGET, "session started"),
    }
    super::session_model_persist::persist_resolved_model_for_session(
        coordinator,
        &session_id,
        resolved,
    )
    .await
    .map_err(|error| SdkError::Init(format!("保存会话模型失败：{error}")))?;
    // 仅元数据变化，历史成员不变。TUI 从提交成功的版本开始读取。
    let backing = restore.map(|mut view| {
        view.display_history = view
            .display_history
            .map(|index| index.after_metadata_commit(&coordinator.committed_session()));
        map_resume_view_to_sdk_backing(view)
    });
    Ok((session_id, backing))
}

#[cfg(test)]
#[path = "startup_resume_tests.rs"]
mod tests;
