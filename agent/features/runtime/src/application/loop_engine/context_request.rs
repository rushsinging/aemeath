use std::collections::HashMap;

use share::message::Message;

use crate::application::run::config::RunConfigSnapshot;
use crate::application::run::context::RuntimeContext;
use crate::ports::{ContextRequestData, InteractionRequestId, Language, RunStepId, SessionId};

/// Frozen values required to build one Step's Context request.
pub(crate) struct ContextRequestSource<'a> {
    pub runtime_context: &'a RuntimeContext,
    pub session_id: &'a str,
    /// 工作区根与 git 事实：Context 组装系统提示所需，Runtime 启动时探测一次。
    pub workspace_root: &'a std::path::Path,
    pub workspace_is_git: bool,
    pub model_id: &'a str,
    pub language: &'a str,
    pub agent_roles: HashMap<String, share::config::AgentRoleDefinition>,
    pub config: &'a RunConfigSnapshot,
    pub context_size: usize,
    pub max_output_tokens: usize,
    pub raw_tool_schemas: Vec<serde_json::Value>,
    /// 子 agent 专用输入；`None` = main agent（#2208）。
    pub sub_agent: Option<context::SubAgentPromptData>,
}

fn workflow_finalization_messages(
    workflow_probe: Option<&dyn workflow::WorkflowStateProbe>,
    is_sub_agent_run: bool,
) -> Vec<Message> {
    if is_sub_agent_run {
        return Vec::new();
    }
    workflow_probe
        .and_then(workflow::WorkflowStateProbe::finalization_advice)
        .map(|advice| {
            Message::reminder(vec![share::message::ContentBlock::reminder(
                "workflow-finalization",
                1,
                "",
                0,
                advice,
            )])
        })
        .into_iter()
        .collect()
}

/// Role-neutral owner of ContextRequestData assembly.
pub(crate) struct ContextRequestCoordinator<'a> {
    source: ContextRequestSource<'a>,
}

/// 本 Step 下发给 Context 的工具定义。
///
/// `serving_node()` 是**动态事实**：每个 Step 现读 probe，不在 Run 启动时冻结，
/// 因此 plan 节点完成后同一 Run 的下一 work 节点会自动恢复 `Agent`。规则与
/// 派发门禁（`tools::adapters::workflow_gate::evaluate_agent_dispatch`）同源：
///
/// - sub agent run、或 workflow 未装配（开关关闭）：保持原状；
/// - 无唯一服务节点（Selecting / Replanning / 无 Active 节点）：隐藏 `Agent`；
/// - 服务节点是 `Planner`，或该节点已有未提交草稿：隐藏 `Agent`；
/// - 合法业务节点（非 Planner、无草稿）：保留 `Agent`。
fn step_tool_definitions(
    raw_tool_schemas: &[serde_json::Value],
    is_sub_agent_run: bool,
    workflow_probe: Option<&dyn workflow::WorkflowStateProbe>,
) -> Vec<tools::ToolDefinition> {
    let agent_schema_visible = is_sub_agent_run
        || match workflow_probe {
            None => true,
            Some(probe) => matches!(
                probe.serving_node(),
                Some(serving) if serving.role != workflow::Role::Planner && !serving.draft_pending
            ),
        };
    raw_tool_schemas
        .iter()
        .filter_map(tools::ToolDefinition::from_wire)
        // 名称与 `tools` 注册的 Agent 工具一致；runtime 不拥有该工具的 schema 真相源。
        .filter(|definition| agent_schema_visible || definition.name != "Agent")
        .collect()
}

impl<'a> ContextRequestCoordinator<'a> {
    pub(crate) fn new(source: ContextRequestSource<'a>) -> Self {
        Self { source }
    }

    pub(crate) fn build_request(
        &self,
        run_id: &sdk::RunId,
        step_id: &RunStepId,
        pending_messages: Vec<Message>,
    ) -> ContextRequestData {
        let workflow_probe = self.source.runtime_context.workflow_probe();
        if self.source.sub_agent.is_none() {
            if let Some(probe) = workflow_probe.as_ref() {
                probe.bind_main_step(&workflow::StepSpan {
                    session_id: self.source.session_id.to_owned(),
                    run_id: run_id.to_string(),
                    step_id: step_id.to_string(),
                    message_count: None,
                });
            }
        }
        let mut pending_messages = pending_messages;
        pending_messages.extend(workflow_finalization_messages(
            workflow_probe.as_deref(),
            self.source.sub_agent.is_some(),
        ));
        let tool_schemas = step_tool_definitions(
            &self.source.raw_tool_schemas,
            self.source.sub_agent.is_some(),
            workflow_probe.as_deref(),
        );
        ContextRequestData {
            session_id: SessionId::new(self.source.session_id),
            request_id: InteractionRequestId::new(share::ids::new_typed_id("irq")),
            run_id: run_id.clone(),
            step_id: step_id.clone(),
            pending_messages,
            workspace_root: self.source.workspace_root.to_path_buf(),
            workspace_is_git: self.source.workspace_is_git,
            model_id: self.source.model_id.to_string(),
            effective_reasoning: self
                .source
                .runtime_context
                .reasoning_ref()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .requested(),
            language: Language::from_config(self.source.language),
            agent_roles: self.source.agent_roles.clone(),
            config_snapshot: self.source.config.config().clone(),
            context_size: self.source.context_size,
            max_output_tokens: self.source.max_output_tokens,
            last_api_total_tokens: self.source.runtime_context.usage().get(),
            heuristic_calibration: Some(self.source.runtime_context.usage().calibration_factor()),
            tool_schema_tokens: context::compact::estimate_tool_schemas_tokens(&tool_schemas),
            tool_schemas,
            sub_agent: self.source.sub_agent.clone(),
        }
    }
}

#[cfg(test)]
#[path = "context_request_tests.rs"]
mod tests;
