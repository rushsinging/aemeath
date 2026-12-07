//! `ContextRequestCoordinator` 每 Step 的 Agent schema 裁剪行为。
//!
//! Workflow 约束是**状态硬约束**：plan 节点只能规划、草稿未提交不允许叠加
//! 任务，因此这些状态下 main 不该看到 `Agent` 工具 schema。裁剪依据每 Step
//! 现读的 `WorkflowStateProbe::serving_node()`，不在 Run 启动时冻结。

use std::sync::Mutex;

use workflow::{ActiveMode, NodeId, Role, ServingNodeHint, WorkflowStateHint, WorkflowStateProbe};

use super::{step_tool_definitions, workflow_finalization_messages};

/// 单 Run 内可变的 Workflow 状态替身：同一实例按 Step 给出不同 serving node。
struct StepVaryingWorkflowProbe {
    serving: Mutex<Option<ServingNodeHint>>,
    advice: Mutex<Option<String>>,
}

impl StepVaryingWorkflowProbe {
    fn serving(role: Role, draft_pending: bool) -> Self {
        Self {
            serving: Mutex::new(Some(serving_hint(role, draft_pending))),
            advice: Mutex::new(None),
        }
    }

    /// Selecting / Replanning / 无 Active 节点：probe 仍在，但没有服务节点。
    fn without_serving_node() -> Self {
        Self {
            serving: Mutex::new(None),
            advice: Mutex::new(None),
        }
    }

    fn serve(&self, role: Role, draft_pending: bool) {
        *self.serving.lock().expect("probe lock") = Some(serving_hint(role, draft_pending));
    }
}

impl WorkflowStateProbe for StepVaryingWorkflowProbe {
    fn active_state(&self) -> Option<WorkflowStateHint> {
        self.serving
            .lock()
            .expect("probe lock")
            .as_ref()
            .map(|_| WorkflowStateHint {
                workflow_id: "wf_2160".to_owned(),
                active_mode: ActiveMode::Executing,
            })
    }

    fn serving_node(&self) -> Option<ServingNodeHint> {
        self.serving.lock().expect("probe lock").clone()
    }

    fn finalization_advice(&self) -> Option<String> {
        self.advice.lock().expect("advice lock").clone()
    }
}

fn serving_hint(role: Role, draft_pending: bool) -> ServingNodeHint {
    ServingNodeHint {
        workflow_id: "wf_2160".to_owned(),
        node_id: NodeId::new("node-1"),
        attempt: 1,
        role,
        draft_pending,
    }
}

fn raw_tool_schemas() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "Agent",
            "description": "派发子 agent",
            "input_schema": {"type": "object"},
        }),
        serde_json::json!({
            "name": "Bash",
            "description": "执行命令",
            "input_schema": {"type": "object"},
        }),
    ]
}

/// done/Confirm 的收口建议只在 main 的后续请求注入，不污染 sub run。
#[test]
fn finalization_advice_is_main_only_reminder() {
    let probe = StepVaryingWorkflowProbe::without_serving_node();
    *probe.advice.lock().expect("advice lock") = Some("只剩 done：先收口旧图".to_owned());
    let main = workflow_finalization_messages(Some(&probe), false);
    assert_eq!(main.len(), 1);
    assert!(main[0].is_reminder_message());
    let body = main[0].content.iter().find_map(|block| match block {
        share::message::ContentBlock::Reminder { body, .. } => Some(body.as_str()),
        _ => None,
    });
    assert_eq!(body, Some("只剩 done：先收口旧图"));
    assert!(workflow_finalization_messages(Some(&probe), true).is_empty());
    assert!(workflow_finalization_messages(None, false).is_empty());
}

fn schema_names(schemas: &[tools::ToolDefinition]) -> Vec<&str> {
    schemas
        .iter()
        .map(|definition| definition.name.as_str())
        .collect()
}

/// plan 节点完成后，同一 Run 的下一 work 节点必须重新拿回 Agent 能力。
#[test]
fn plan_to_work_transition_in_same_run_restores_agent_schema() {
    let probe = StepVaryingWorkflowProbe::serving(Role::Planner, false);

    let plan_step = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));
    assert_eq!(schema_names(&plan_step), vec!["Bash"]);

    probe.serve(Role::Implementer, false);
    let work_step = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));
    assert_eq!(schema_names(&work_step), vec!["Agent", "Bash"]);
}

/// Selecting / Replanning 等无唯一服务节点时，main 不得看到 Agent schema。
#[test]
fn missing_serving_node_hides_agent_schema() {
    let probe = StepVaryingWorkflowProbe::without_serving_node();
    let schemas = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));
    assert_eq!(schema_names(&schemas), vec!["Bash"]);
}

/// workflow 未装配（开关关闭）时完全保持原状。
#[test]
fn workflow_disabled_keeps_agent_schema() {
    let schemas = step_tool_definitions(&raw_tool_schemas(), false, None);
    assert_eq!(schema_names(&schemas), vec!["Agent", "Bash"]);
}

/// sub agent run 的工具集不受 main 的 workflow 服务节点约束。
#[test]
fn sub_agent_run_keeps_agent_schema_under_planner_serving() {
    let probe = StepVaryingWorkflowProbe::serving(Role::Planner, false);
    let schemas = step_tool_definitions(&raw_tool_schemas(), true, Some(&probe));
    assert_eq!(schema_names(&schemas), vec!["Agent", "Bash"]);
}

/// 草稿未提交前隐藏 Agent；提交后（同一节点）恢复。
#[test]
fn pending_draft_hides_agent_schema_until_committed() {
    let probe = StepVaryingWorkflowProbe::serving(Role::Verifier, true);

    let with_draft = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));
    assert_eq!(schema_names(&with_draft), vec!["Bash"]);

    probe.serve(Role::Verifier, false);
    let committed = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));
    assert_eq!(schema_names(&committed), vec!["Agent", "Bash"]);
}

/// 裁剪只针对 Agent：其余定义连字段内容一起原样保留。
#[test]
fn trimming_only_drops_agent_schema_and_preserves_definition_fields() {
    let probe = StepVaryingWorkflowProbe::serving(Role::Planner, false);
    let schemas = step_tool_definitions(&raw_tool_schemas(), false, Some(&probe));

    assert_eq!(schemas.len(), 1);
    let bash = &schemas[0];
    assert_eq!(bash.name, "Bash");
    assert_eq!(bash.description, "执行命令");
    assert_eq!(bash.input_schema, serde_json::json!({"type": "object"}));
}
