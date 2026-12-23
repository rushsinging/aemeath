//! 主会话保存完整的来源和模型 ID，显示名变化不影响恢复。

use super::session_metadata_field::SessionMetadataField;
use share::config::models::ResolvedModel;

pub(crate) fn session_model_key(model: &ResolvedModel) -> String {
    format!("{}/{}", model.source_key, model.model.id)
}

pub(crate) async fn persist_resolved_model_for_session(
    coordinator: &crate::SessionSwitchCoordinator,
    session_id: &str,
    model: &ResolvedModel,
) -> Result<(), context::SessionManagementError> {
    SessionMetadataField::Model
        .commit(coordinator, session_id, &session_model_key(model))
        .await
}

#[cfg(test)]
#[path = "session_model_persist_tests.rs"]
mod tests;
