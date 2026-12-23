//! `/think` 保存用户请求的档位，模型能力映射只用于展示与调用。

use super::session_metadata_field::SessionMetadataField;
use share::reasoning::ReasoningLevel;

pub(crate) async fn persist_session_reasoning_on_wiring(
    coordinator: &crate::SessionSwitchCoordinator,
    session_id: &str,
    level: ReasoningLevel,
) -> Result<(), context::SessionManagementError> {
    SessionMetadataField::ReasoningEffort
        .commit(coordinator, session_id, level.as_str())
        .await
}

#[cfg(test)]
#[path = "session_reasoning_persist_tests.rs"]
mod tests;
