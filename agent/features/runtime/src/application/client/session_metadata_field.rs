//! 主会话配置仅在当前会话的 mutation gate 内修改，失败交由调用方报告。

use context::SessionManagementError;

pub(crate) enum SessionMetadataField {
    Model,
    ReasoningEffort,
}

impl SessionMetadataField {
    pub(crate) async fn commit(
        self,
        coordinator: &crate::SessionSwitchCoordinator,
        session_id: &str,
        value: &str,
    ) -> Result<(), SessionManagementError> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(());
        }
        coordinator
            .update_active_session_metadata_field(session_id, |metadata| {
                let field = match self {
                    Self::Model => &mut metadata.model,
                    Self::ReasoningEffort => &mut metadata.reasoning_effort,
                };
                *field = Some(value.to_owned());
            })
            .await
    }
}

#[cfg(test)]
#[path = "session_metadata_field_tests.rs"]
mod tests;
