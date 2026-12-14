//! #2084 协议与 adapter 行为测试（覆盖设计文档 §11.2 G 组协议部分）。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;

use super::*;
use crate::domain::types::workflow::{WorkflowSuccessorInput, WorkflowSuccessorTargetInput};
use workflow::{
    ActiveMode, AllowedAction, CreateWorkflowSpec, EvidenceKind, EvidenceRef, FactSummaryData,
    LifecycleAction, LifecycleResultData, ListWorkflowsData, ListWorkflowsQuery, NodeAction,
    NodeKind, NodeStatus, NodeSummaryCounts, NodeUpdateResultData, NodeViewData,
    QueryWorkflowQuery, ReplanResultData, ReplanWorkflowCommand, SuccessorDecision,
    UpdateNodeCommand, UpdateWorkflowCommand, WorkflowDetailData, WorkflowStatus,
    WorkflowSummaryData, WorkflowToolError,
};

/// 测试用 typed node id。
fn nid(name: &str) -> workflow::NodeId {
    workflow::NodeId::new(name)
}

/// 记录调用并返回可配置结果的测试 backend。
#[derive(Default)]
struct MockBackend {
    create_spec: Mutex<Option<CreateWorkflowSpec>>,
    node_command: Mutex<Option<UpdateNodeCommand>>,
    update_command: Mutex<Option<UpdateWorkflowCommand>>,
    list_query: Mutex<Option<ListWorkflowsQuery>>,
    fail_with: Option<WorkflowToolError>,
    /// query 结果中额外拼接的节点（用于 skipped / active 文本推导）。
    extra_nodes: Vec<NodeViewData>,
    /// S6：系统可推断的当前 Active Workflow。
    active_workflow_id: Option<String>,
    /// S6：系统可推断的当前唯一服务节点。
    serving_node_id: Option<String>,
    /// RR6：概览可见性判定。
    trace_overview_access: Option<workflow::ports::TraceOverviewAccess>,
}

fn summary() -> WorkflowSummaryData {
    WorkflowSummaryData {
        workflow_id: "wf_1".to_owned(),
        name: "design".to_owned(),
        status: WorkflowStatus::Active,
        active_mode: Some(ActiveMode::Executing),
        pending_mode: None,
        node_summary: NodeSummaryCounts {
            active: 1,
            pending: 1,
            ..Default::default()
        },
        updated_at: "2026-10-28T00:00:00Z".to_owned(),
    }
}

#[async_trait]
impl WorkflowToolBackend for MockBackend {
    fn trace_overview_access(&self, _workflow_id: &str) -> workflow::ports::TraceOverviewAccess {
        self.trace_overview_access
            .unwrap_or(workflow::ports::TraceOverviewAccess::Unavailable)
    }

    fn active_workflow_id(&self) -> Option<String> {
        self.active_workflow_id.clone()
    }

    fn serving_node_id(&self, _workflow_id: &str) -> Option<String> {
        self.serving_node_id.clone()
    }

    async fn create(
        &self,
        spec: CreateWorkflowSpec,
    ) -> Result<WorkflowSummaryData, WorkflowToolError> {
        *self.create_spec.lock().unwrap() = Some(spec);
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        Ok(summary())
    }

    async fn list(
        &self,
        query: ListWorkflowsQuery,
    ) -> Result<ListWorkflowsData, WorkflowToolError> {
        let limit = query.limit;
        let offset = query.offset;
        *self.list_query.lock().unwrap() = Some(query);
        Ok(ListWorkflowsData {
            workflows: vec![summary()],
            total: 1,
            limit,
            offset,
        })
    }

    async fn query(
        &self,
        query: QueryWorkflowQuery,
    ) -> Result<WorkflowDetailData, WorkflowToolError> {
        Ok(WorkflowDetailData {
            workflow_id: query.workflow_id,
            name: "design".to_owned(),
            objective: "ship".to_owned(),
            objective_revision: 0,
            objective_revisions: Vec::new(),
            resolution: None,
            superseded_by: None,
            supersedes: None,
            inherited_objective: None,
            status: WorkflowStatus::Active,
            active_mode: Some(ActiveMode::Executing),
            pending_mode: None,
            root_node_id: nid("root"),
            complete_node_id: nid("done"),
            nodes: vec![NodeViewData {
                node_id: nid("root"),
                kind: NodeKind::Work,
                role: Some(workflow::Role::Planner),
                status: NodeStatus::Active,
                description: "plan".to_owned(),
                completion_criteria: None,
                conclusion: None,
                evidence_refs: vec![EvidenceRef {
                    locator: workflow::EvidenceLocator {
                        session_id: share::ids::SessionId::new("ses_test"),
                        run_id: share::ids::RunId::new("run_test"),
                        step_id: share::ids::RunStepId::new("stp_test"),
                        message_index: 1,
                    },
                    kind: EvidenceKind::ToolResult,
                }],
                successors: vec![SuccessorDecision::Select {
                    node_id: nid("done"),
                    reason: "finish".to_owned(),
                }],
            }]
            .into_iter()
            .chain(self.extra_nodes.iter().cloned())
            .collect(),
            edges: vec![workflow::EdgeDefinition {
                from_node_id: nid("root"),
                to_node_id: nid("done"),
            }],
            facts: vec![FactSummaryData {
                locator: workflow::EvidenceLocator {
                    session_id: share::ids::SessionId::new("ses_test"),
                    run_id: share::ids::RunId::new("run_test"),
                    step_id: share::ids::RunStepId::new("stp_test"),
                    message_index: 5,
                },
                kind: EvidenceKind::ToolResult,
                source: "Bash".to_owned(),
                related_node_ids: vec![nid("root")],
                at: "2026-10-28T00:00:00Z".to_owned(),
            }],
            allowed_actions: vec![
                AllowedAction::Deactivate,
                AllowedAction::NodeComplete,
                AllowedAction::NodeFail,
            ],
        })
    }

    async fn update(
        &self,
        command: UpdateWorkflowCommand,
    ) -> Result<LifecycleResultData, WorkflowToolError> {
        *self.update_command.lock().unwrap() = Some(command);
        Ok(LifecycleResultData {
            workflow_id: "wf_1".to_owned(),
            status: WorkflowStatus::Inactive,
            objective_revision: 0,
            active_mode: None,
            pending_mode: None,
        })
    }

    async fn node_update(
        &self,
        command: UpdateNodeCommand,
    ) -> Result<NodeUpdateResultData, WorkflowToolError> {
        *self.node_command.lock().unwrap() = Some(command);
        Ok(NodeUpdateResultData {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            node_status: NodeStatus::Completed,
            status: WorkflowStatus::Active,
            active_mode: Some(ActiveMode::Executing),
            activated_node_ids: vec![nid("done")],
            stopped_node_ids: Vec::new(),
            replan_boundary: None,
        })
    }

    async fn replan(
        &self,
        _command: ReplanWorkflowCommand,
    ) -> Result<ReplanResultData, WorkflowToolError> {
        Ok(ReplanResultData {
            workflow_id: "wf_1".to_owned(),
            status: WorkflowStatus::Active,
            active_mode: Some(ActiveMode::Executing),
            activated_node_ids: vec![nid("fix")],
            applied_node_ids: vec![nid("fix")],
            retired_pending_node_ids: Vec::new(),
        })
    }
}

fn context() -> crate::domain::ToolExecutionContext {
    let workspace = tempfile::tempdir().expect("workspace");
    crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
        .build()
}

fn create_input() -> serde_json::Value {
    json!({
        "name": "design",
        "objective": "ship",
        "root_index": 0,
        "nodes": [
            { "index": 0, "kind": "work", "role": "planner", "description": "plan" },
            { "index": 1, "kind": "complete", "description": "finish" }
        ],
        "edges": [{ "from_index": 0, "to_index": 1 }]
    })
}

/// 六工具的 input / data schema 必须暴露且关键字段在场。
#[test]
fn workflow_tool_schemas_exposed() {
    let backend = Arc::new(MockBackend::default());

    let create_schema = WorkflowCreateTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in ["name", "objective", "root_index", "nodes", "edges"] {
        assert!(
            create_schema["properties"].get(field).is_some(),
            "create input schema missing {field}: {create_schema}"
        );
    }
    let create_data = WorkflowCreateTool {
        backend: backend.clone(),
    }
    .data_schema();
    assert!(create_data["properties"].get("workflow_id").is_some());

    let list_schema = WorkflowListTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in ["status", "limit", "offset"] {
        assert!(
            list_schema["properties"].get(field).is_some(),
            "list schema missing {field}"
        );
    }

    let query_schema = WorkflowQueryTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in ["workflow_id", "include_facts"] {
        assert!(
            query_schema["properties"].get(field).is_some(),
            "query schema missing {field}"
        );
    }

    let update_schema = WorkflowUpdateTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in ["workflow_id", "action", "summary", "evidence_refs"] {
        assert!(
            update_schema["properties"].get(field).is_some(),
            "update schema missing {field}"
        );
    }

    let node_schema = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in [
        "workflow_id",
        "node_id",
        "action",
        "conclusion",
        "evidence_refs",
        "successors",
        "supersedes",
    ] {
        assert!(
            node_schema["properties"].get(field).is_some(),
            "node schema missing {field}"
        );
    }

    let replan_schema = WorkflowReplanTool {
        backend: backend.clone(),
    }
    .input_schema();
    for field in [
        "workflow_id",
        "boundary",
        "new_nodes",
        "new_edges",
        "entry_indexes",
        "rejoin_edges",
        "pending_rewrites",
    ] {
        assert!(
            replan_schema["properties"].get(field).is_some(),
            "replan schema missing {field}"
        );
    }

    let replan_data = WorkflowReplanTool { backend }.data_schema();
    assert!(replan_data["properties"]
        .get("retired_pending_node_ids")
        .is_some());
}

/// create：协议输入映射为领域 spec，结果回填协议字段。
#[tokio::test]
async fn workflow_create_maps_input_and_result() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowCreateTool {
        backend: backend.clone(),
    };
    let result = tool.call(create_input(), &context()).await;
    assert!(!result.is_error, "create must succeed: {}", result.text);

    let spec = backend
        .create_spec
        .lock()
        .unwrap()
        .clone()
        .expect("spec recorded");
    assert!(
        spec.root_node_id.as_str().starts_with("wnd_"),
        "{}",
        spec.root_node_id
    );
    assert_eq!(spec.nodes.len(), 2);
    assert_eq!(spec.nodes[0].kind, NodeKind::Work);
    assert_eq!(spec.nodes[0].role, Some(workflow::Role::Planner));
    assert_eq!(spec.nodes[1].kind, NodeKind::Complete);
    assert_eq!(spec.edges.len(), 1);

    let data = result.data.expect("data");
    assert_eq!(data.workflow_id, "wf_1");
    assert_eq!(data.status, "active");
    assert!(data.root_node_id.starts_with("wnd_"));
    assert!(data.complete_node_id.starts_with("wnd_"));
    assert_eq!(data.node_ids.len(), 2);
    assert_eq!(data.node_count, 2);
}

/// 输入缺必填字段时返回协议错误，不调用 backend。
#[tokio::test]
async fn workflow_create_rejects_invalid_input() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowCreateTool {
        backend: backend.clone(),
    };
    let result = tool.call(json!({}), &context()).await;
    assert!(result.is_error);
    assert!(backend.create_spec.lock().unwrap().is_none());
}

/// list：默认分页与上限收敛。
#[tokio::test]
async fn workflow_list_applies_pagination_defaults() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowListTool {
        backend: backend.clone(),
    };
    let result = tool.call(json!({}), &context()).await;
    assert!(!result.is_error, "list must succeed: {}", result.text);
    let query = backend
        .list_query
        .lock()
        .unwrap()
        .clone()
        .expect("query recorded");
    assert_eq!(query.limit, 20);
    assert_eq!(query.offset, 0);
    assert_eq!(query.status, None);

    let _ = tool.call(json!({ "limit": 500 }), &context()).await;
    let query = backend
        .list_query
        .lock()
        .unwrap()
        .clone()
        .expect("query recorded");
    assert_eq!(query.limit, 100, "limit must be clamped to 100");
}

/// query：状态与 role 以字符串标签返回，allowed_actions 完整透传。
#[tokio::test]
async fn workflow_query_maps_labels_and_actions() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowQueryTool { backend };
    let result = tool
        .call(
            json!({ "workflow_id": "wf_1", "include_facts": true }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "query must succeed: {}", result.text);
    let data = result.data.expect("data");
    assert_eq!(data.status, "active");
    assert_eq!(data.active_mode.as_deref(), Some("executing"));
    assert_eq!(data.nodes[0].kind, "work");
    assert_eq!(data.nodes[0].role.as_deref(), Some("planner"));
    assert_eq!(data.nodes[0].status, "active");
    assert_eq!(data.nodes[0].evidence_refs[0].locator.message_index, 1);
    assert_eq!(
        data.nodes[0].successors[0].target,
        WorkflowSuccessorTargetInput::Select {
            node_id: nid("done").to_string()
        }
    );
    assert_eq!(data.nodes[0].successors[0].reason, "finish");
    assert_eq!(data.facts[0].kind, "tool_result");
    assert_eq!(
        data.allowed_actions,
        vec![
            "deactivate".to_owned(),
            "node_complete".to_owned(),
            "node_fail".to_owned()
        ]
    );
}

/// update：action 与 evidence 映射到领域命令。
#[tokio::test]
async fn workflow_update_maps_action_and_evidence() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "action": "deactivate",
                "evidence_refs": [{ "locator": { "session_id": "ses_t", "run_id": "run_t", "step_id": "stp_t", "message_index": 1 }, "kind": "user_message" }]
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "update must succeed: {}", result.text);
    let command = backend
        .update_command
        .lock()
        .unwrap()
        .clone()
        .expect("command recorded");
    assert_eq!(command.action, LifecycleAction::Deactivate);
    assert_eq!(command.summary, None);
    assert_eq!(command.evidence_refs.len(), 1);
    assert_eq!(command.evidence_refs[0].kind, EvidenceKind::UserMessage);

    let data = result.data.expect("data");
    assert_eq!(data.status, "inactive");
    assert_eq!(data.active_mode, None);
}

/// revise：目标修订与用户答复 evidence 全量进入领域命令。
#[tokio::test]
async fn workflow_update_maps_objective_revision() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowUpdateTool {
        backend: backend.clone(),
    };
    let result = tool.call(json!({
        "workflow_id": "wf_1",
        "action": "revise",
        "objective": "ship plugin and CI",
        "summary": "user expanded scope",
        "evidence_refs": [{ "locator": { "session_id": "ses_t", "run_id": "run_t", "step_id": "stp_t", "message_index": 1 }, "kind": "user_message" }]
    }), &context()).await;
    assert!(!result.is_error, "{}", result.text);
    let command = backend
        .update_command
        .lock()
        .unwrap()
        .clone()
        .expect("command");
    assert_eq!(command.action, LifecycleAction::Revise);
    assert_eq!(command.objective.as_deref(), Some("ship plugin and CI"));
    assert_eq!(command.summary.as_deref(), Some("user expanded scope"));
    assert_eq!(command.evidence_refs[0].kind, EvidenceKind::UserMessage);
}

/// revise 未手填 evidence 时，由 per-call session/run/step 自动绑定当前用户消息。
#[tokio::test]
async fn workflow_update_revise_binds_current_user_message_evidence() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowUpdateTool {
        backend: backend.clone(),
    };
    let ctx = context()
        .with_parent_session_id("ses_current")
        .with_run_step_id("stp_current");
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "action": "revise",
                "objective": "new goal",
                "summary": "user changed goal"
            }),
            &ctx,
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    let command = backend
        .update_command
        .lock()
        .unwrap()
        .clone()
        .expect("command");
    assert_eq!(command.evidence_refs.len(), 1);
    assert_eq!(command.evidence_refs[0].kind, EvidenceKind::UserMessage);
    assert_eq!(command.evidence_refs[0].locator.message_index, 0);
}

/// S6：省略 workflow_id/node_id 时由系统填充，模型只给业务判断。
#[tokio::test]
async fn workflow_update_node_resolves_identity_and_empty_conclusion() {
    let backend = Arc::new(MockBackend {
        active_workflow_id: Some("wf_auto".to_owned()),
        serving_node_id: Some("wnd_auto".to_owned()),
        ..Default::default()
    });
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "action": "complete",
                "successors": [{ "target": { "action": "select", "node_id": "done" }, "reason": "finish" }]
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    let command = backend
        .node_command
        .lock()
        .unwrap()
        .clone()
        .expect("command recorded");
    assert_eq!(command.workflow_id, "wf_auto");
    assert_eq!(command.node_id, nid("wnd_auto"));
    assert_eq!(command.conclusion, "", "省略 conclusion 时默认为空");
}

/// S6：手写 schema 只强制 action；身份与结论可由系统/动作决定。
#[test]
fn node_update_schema_only_requires_action() {
    let backend = Arc::new(MockBackend::default());
    let schema = WorkflowNodeUpdateTool { backend }.input_schema();
    assert_eq!(schema["required"], json!(["action"]));
    for field in ["workflow_id", "node_id", "conclusion"] {
        assert!(
            schema["properties"][field].is_object(),
            "{field} must stay discoverable"
        );
    }
}

/// R6：身份省略只在可唯一推断时生效；显式 ID 优先，历史图必须显式 ID。
#[tokio::test]
async fn workflow_identity_inference_and_ambiguity_errors() {
    let no_active: Arc<dyn WorkflowToolBackend> = Arc::new(MockBackend::default());
    let error = super::resolve_workflow_id(&no_active, "").expect_err("no active");
    assert!(error.contains("Active Workflow"), "{error}");
    assert_eq!(
        super::resolve_workflow_id(&no_active, "wf_old").expect("explicit historical id"),
        "wf_old"
    );

    let active_without_node: Arc<dyn WorkflowToolBackend> = Arc::new(MockBackend {
        active_workflow_id: Some("wf_active".to_owned()),
        serving_node_id: None,
        ..Default::default()
    });
    assert_eq!(
        super::resolve_workflow_id(&active_without_node, "").expect("auto active"),
        "wf_active"
    );
    let error = super::resolve_node_id(&active_without_node, "wf_active", "")
        .expect_err("no unique serving node");
    assert!(error.contains("node_id 省略时"), "{error}");

    // 历史图：即使当前没有 Active，显式 workflow_id 仍可查询。
    let tool = WorkflowQueryTool {
        backend: no_active.clone(),
    };
    let result = tool
        .call(json!({ "workflow_id": "wf_historical" }), &context())
        .await;
    assert!(
        !result.is_error,
        "explicit historical id must work: {}",
        result.text
    );
}
/// S6：其余工具 schema 也不再把 workflow_id 强制给模型抄写。
#[test]
fn workflow_identity_is_optional_in_generated_schemas() {
    let backend = Arc::new(MockBackend::default());
    let schemas = vec![
        WorkflowQueryTool {
            backend: backend.clone(),
        }
        .input_schema(),
        WorkflowUpdateTool {
            backend: backend.clone(),
        }
        .input_schema(),
        WorkflowReplanTool { backend }.input_schema(),
    ];
    for schema in schemas {
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(
            !required.iter().any(|field| field == "workflow_id"),
            "workflow_id 不应 required: {required:?}"
        );
    }
}

/// node_update：conclusion / successors / evidence 全量映射。
#[tokio::test]
async fn workflow_update_node_maps_full_command() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "root",
                "action": "complete",
                "conclusion": "plan ready",
                "evidence_refs": [{ "locator": { "session_id": "ses_t", "run_id": "run_t", "step_id": "stp_t", "message_index": 2 }, "kind": "sub_agent_output" }],
                "successors": [{ "target": { "action": "select", "node_id": "done" }, "reason": "finish now" }]
            }),
            &context(),
        )
        .await;
    assert!(
        !result.is_error,
        "node_update must succeed: {}",
        result.text
    );
    let command = backend
        .node_command
        .lock()
        .unwrap()
        .clone()
        .expect("command recorded");
    assert_eq!(command.action, NodeAction::Complete);
    assert_eq!(command.conclusion, "plan ready");
    assert_eq!(command.evidence_refs[0].kind, EvidenceKind::SubAgentOutput);
    assert_eq!(command.successors[0].reason(), "finish now");

    let data = result.data.expect("data");
    assert_eq!(data.node_status, "completed");
    assert_eq!(data.activated_node_ids, vec![nid("done").to_string()]);
    assert!(data.stopped_node_ids.is_empty());
}

/// 显式 supersedes 必须映射成 typed NodeId 并到达 backend。
#[tokio::test]
async fn workflow_update_node_maps_supersedes_to_backend() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "root",
                "action": "complete",
                "conclusion": "merged summary",
                "successors": [{ "target": { "action": "select", "node_id": "done" }, "reason": "finish now" }],
                "supersedes": ["archived_summary"]
            }),
            &context(),
        )
        .await;
    assert!(
        !result.is_error,
        "node_update must succeed: {}",
        result.text
    );
    let command = backend
        .node_command
        .lock()
        .unwrap()
        .clone()
        .expect("command recorded");
    assert_eq!(command.supersedes, vec![nid("archived_summary")]);
}

/// supersedes 省略时映射为空集合，不伪造引用。
#[tokio::test]
async fn workflow_update_node_defaults_empty_supersedes() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "root",
                "action": "complete",
                "conclusion": "no supersede",
                "successors": []
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    let command = backend.node_command.lock().unwrap();
    assert!(command.as_ref().unwrap().supersedes.is_empty());
}

/// wnd_ 手误必须原样拒绝，不能静默映射成 UUID 后伪装成 invalid successor。
#[tokio::test]
async fn workflow_update_node_rejects_malformed_typed_id_before_backend() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "wnd_too_short",
                "action": "complete",
                "conclusion": "x",
                "successors": []
            }),
            &context(),
        )
        .await;
    assert!(result.is_error);
    assert!(result.text.contains("wnd_too_short"), "{}", result.text);
    assert!(result.text.contains("workflow_query"), "{}", result.text);
    assert!(backend.node_command.lock().unwrap().is_none());
}

/// successors 显式 create 时生成真实 wnd_ id 并保留 next_node_id。
#[tokio::test]
async fn workflow_update_node_maps_new_successor() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "plan",
                "action": "complete",
                "conclusion": "plan ready",
                "successors": [{
                    "target": {
                        "action": "create",
                        "node": {
                            "node_kind": "work",
                            "role": "explorer",
                            "description": "研究真实插件协议",
                            "completion_criteria": "未知项均有真实来源"
                        },
                        "next_node_id": "done"
                    },
                    "reason": "先补齐未知协议再收口"
                }]
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    let command = backend.node_command.lock().unwrap();
    let SuccessorDecision::Create {
        node,
        next_node_id,
        reason,
    } = &command.as_ref().unwrap().successors[0]
    else {
        panic!("create decision expected");
    };
    assert_eq!(node.role, Some(workflow::Role::Explorer));
    assert_eq!(node.kind, workflow::NodeKind::Work);
    assert_eq!(*next_node_id, nid("done"));
    assert_eq!(reason, "先补齐未知协议再收口");
    assert_eq!(
        node.completion_criteria.as_deref(),
        Some("未知项均有真实来源")
    );
    assert!(node.node_id.as_str().starts_with("wnd_"));
    assert!(result.text.contains("created: wnd_"), "{}", result.text);
    assert!(result.text.contains("→"), "{}", result.text);
}

fn node_view(node_id: &str, kind: NodeKind, status: NodeStatus) -> NodeViewData {
    NodeViewData {
        node_id: nid(node_id),
        kind,
        role: None,
        status,
        description: node_id.to_owned(),
        completion_criteria: None,
        conclusion: None,
        evidence_refs: Vec::new(),
        successors: Vec::new(),
    }
}

/// 手写 schema 必须表达 select/create 判别联合与完整字段语义。
#[test]
fn node_update_schema_declares_successor_union() {
    let backend = Arc::new(MockBackend::default());
    let schema = WorkflowNodeUpdateTool { backend }.input_schema();
    let items = &schema["properties"]["successors"]["items"];
    assert_eq!(items["additionalProperties"], json!(false));
    assert_eq!(items["required"], json!(["target", "reason"]));
    assert!(
        items["properties"]["reason"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("必填非空"),
        "reason description: {}",
        items["properties"]["reason"]
    );

    let one_of = items["properties"]["target"]["oneOf"]
        .as_array()
        .expect("target oneOf");
    assert_eq!(one_of.len(), 2, "select/create 两个分支: {one_of:?}");
    let select = one_of
        .iter()
        .find(|branch| branch["properties"]["action"]["const"] == json!("select"))
        .expect("select branch");
    assert_eq!(select["required"], json!(["action", "node_id"]));
    let create = one_of
        .iter()
        .find(|branch| branch["properties"]["action"]["const"] == json!("create"))
        .expect("create branch");
    assert_eq!(
        create["required"],
        json!(["action", "node", "next_node_id"])
    );

    let node = &create["properties"]["node"];
    assert_eq!(
        node["required"],
        json!(["node_kind", "description", "completion_criteria"])
    );
    assert_eq!(
        node["properties"]["node_kind"]["enum"],
        json!(["work", "confirm"])
    );
    assert!(
        create["properties"]["next_node_id"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("既有"),
        "next_node_id description: {}",
        create["properties"]["next_node_id"]
    );
    let all_of = node["allOf"].as_array().expect("role rules");
    assert_eq!(all_of.len(), 2, "work/confirm role rules");
    assert_eq!(
        all_of[0]["then"],
        json!({ "required": ["role"] }),
        "work 需要 role"
    );
    assert_eq!(
        all_of[1]["then"],
        json!({ "not": { "required": ["role"] } }),
        "confirm 禁止 role"
    );
    assert!(
        items["properties"]["target"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("select"),
        "target description"
    );
    assert!(
        schema["properties"]["successors"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("skipped"),
        "successors description 必含未列旧边 skip 语义"
    );
}

/// 协议层只接受显式 target/reason，不兼容旧的顶层 node_id/kind/role。
#[test]
fn successor_protocol_parses_union_and_rejects_legacy_shape() {
    let select: WorkflowSuccessorInput = serde_json::from_value(json!({
        "target": { "action": "select", "node_id": "wnd_a" },
        "reason": "直接后继已完成"
    }))
    .expect("select 反序列化");
    assert_eq!(
        select.target,
        WorkflowSuccessorTargetInput::Select {
            node_id: "wnd_a".to_owned()
        }
    );

    let create: WorkflowSuccessorInput = serde_json::from_value(json!({
        "target": {
            "action": "create",
            "node": {
                "node_kind": "confirm",
                "description": "确认范围",
                "completion_criteria": "用户确认"
            },
            "next_node_id": "wnd_done"
        },
        "reason": "需要用户确认"
    }))
    .expect("create 反序列化");
    assert!(matches!(
        create.target,
        WorkflowSuccessorTargetInput::Create { .. }
    ));

    assert!(
        serde_json::from_value::<WorkflowSuccessorInput>(json!({
            "node_id": "done",
            "description": "legacy"
        }))
        .is_err(),
        "旧格式必须被拒绝"
    );
    assert!(
        serde_json::from_value::<WorkflowSuccessorInput>(json!({
            "target": {
                "action": "create",
                "node": {
                    "node_kind": "work",
                    "role": "explorer",
                    "description": "缺完成标准"
                },
                "next_node_id": "wnd_done"
            },
            "reason": "x"
        }))
        .is_err(),
        "completion_criteria 必填"
    );
}

/// create 只允许 work/confirm，role 规则与必填文本在入口拒绝。
#[tokio::test]
async fn workflow_update_node_rejects_invalid_successor_shapes() {
    let cases = [
        json!([{ "target": { "action": "create", "node": { "node_kind": "complete", "description": "done", "completion_criteria": "x" }, "next_node_id": "done" }, "reason": "r" }]),
        json!([{ "target": { "action": "create", "node": { "node_kind": "work", "description": "d", "completion_criteria": "c" }, "next_node_id": "done" }, "reason": "r" }]),
        json!([{ "target": { "action": "create", "node": { "node_kind": "confirm", "role": "verifier", "description": "d", "completion_criteria": "c" }, "next_node_id": "done" }, "reason": "r" }]),
        json!([{ "target": { "action": "select", "node_id": "done" }, "reason": "  " }]),
        json!([{ "target": { "action": "create", "node": { "node_kind": "work", "role": "explorer", "description": "d", "completion_criteria": " " }, "next_node_id": "done" }, "reason": "r" }]),
    ];
    for successors in cases {
        let backend = Arc::new(MockBackend::default());
        let tool = WorkflowNodeUpdateTool {
            backend: backend.clone(),
        };
        let result = tool
            .call(
                json!({
                    "workflow_id": "wf_1",
                    "node_id": "root",
                    "action": "complete",
                    "conclusion": "x",
                    "successors": successors
                }),
                &context(),
            )
            .await;
        assert!(result.is_error, "必须拒绝: {successors}");
        assert!(
            result.text.contains("successors") || result.text.contains("role"),
            "错误需可恢复: {}",
            result.text
        );
        assert!(backend.node_command.lock().unwrap().is_none());
    }
}

/// malformed typed id 覆盖顶层 node_id、select/next_node_id 与 supersedes。
#[tokio::test]
async fn workflow_update_node_rejects_malformed_ids_in_every_slot() {
    let cases = [
        json!({ "node_id": "wnd_too_short", "successors": [] }),
        json!({ "node_id": "root", "successors": [{ "target": { "action": "select", "node_id": "wnd_too_short" }, "reason": "r" }] }),
        json!({ "node_id": "root", "successors": [{ "target": { "action": "create", "node": { "node_kind": "work", "role": "explorer", "description": "d", "completion_criteria": "c" }, "next_node_id": "wnd_too_short" }, "reason": "r" }] }),
        json!({ "node_id": "root", "successors": [], "supersedes": ["wnd_too_short"] }),
    ];
    for case in cases {
        let backend = Arc::new(MockBackend::default());
        let tool = WorkflowNodeUpdateTool {
            backend: backend.clone(),
        };
        let mut input = case.clone();
        input["workflow_id"] = json!("wf_1");
        input["action"] = json!("complete");
        input["conclusion"] = json!("x");
        let result = tool.call(input, &context()).await;
        assert!(result.is_error, "必须拒绝: {case}");
        assert!(result.text.contains("wnd_too_short"), "{}", result.text);
        assert!(result.text.contains("workflow_query"), "{}", result.text);
        assert!(result.text.contains("example"), "{}", result.text);
        assert!(backend.node_command.lock().unwrap().is_none());
    }
}

/// 成功文本必须列出 selected / created / skipped / active。
#[tokio::test]
async fn workflow_update_node_success_text_lists_all_branches() {
    let backend = Arc::new(MockBackend {
        extra_nodes: vec![
            node_view("research", NodeKind::Work, NodeStatus::Active),
            node_view("old", NodeKind::Work, NodeStatus::Skipped),
        ],
        ..Default::default()
    });
    let tool = WorkflowNodeUpdateTool { backend };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "root",
                "action": "complete",
                "conclusion": "plan ready",
                "successors": [{ "target": { "action": "select", "node_id": "done" }, "reason": "finish" }]
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    assert!(
        result.text.contains(&format!("selected: {}", nid("done"))),
        "{}",
        result.text
    );
    assert!(result.text.contains("created: none"), "{}", result.text);
    assert!(
        result.text.contains(&format!("skipped: {}", nid("old"))),
        "{}",
        result.text
    );
    assert!(
        result.text.contains(&nid("research").to_string()),
        "{}",
        result.text
    );
    assert!(result.text.contains("active: "), "{}", result.text);
}

/// workflow 级完成必须显式传递 completion_scope。
#[tokio::test]
async fn workflow_update_node_maps_explicit_workflow_scope() {
    let backend = Arc::new(MockBackend::default());
    let tool = WorkflowNodeUpdateTool {
        backend: backend.clone(),
    };
    let result = tool
        .call(
            json!({
                "workflow_id": "wf_1",
                "node_id": "root",
                "action": "complete",
                "completion_scope": "workflow",
                "resolved_revision": 2,
                "conclusion": "user goal delivered",
                "successors": []
            }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    assert_eq!(
        backend
            .node_command
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .action,
        NodeAction::CompleteWorkflow
    );
    assert_eq!(
        backend
            .node_command
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .resolved_revision,
        Some(2)
    );
}

/// 业务错误以结构化 JSON 文本透传，不使用粗分类。
#[tokio::test]
async fn business_error_is_structured_json() {
    let backend = Arc::new(MockBackend {
        fail_with: Some(WorkflowToolError::WorkflowNotActive {
            workflow_id: "wf_1".to_owned(),
        }),
        ..Default::default()
    });
    let tool = WorkflowCreateTool { backend };
    let result = tool.call(create_input(), &context()).await;
    assert!(result.is_error);
    let payload: serde_json::Value =
        serde_json::from_str(&result.text).expect("error text must be JSON");
    assert_eq!(payload["kind"], "workflow_not_active");
    assert_eq!(payload["workflow_id"], "wf_1");
}

/// 13 个 typed business error 全部可序列化往返。
#[test]
fn all_business_errors_round_trip() {
    let errors = vec![
        WorkflowToolError::ActiveWorkflowAlreadyExists,
        WorkflowToolError::WorkflowNotActive {
            workflow_id: "wf".to_owned(),
        },
        WorkflowToolError::WorkflowAlreadyTerminal {
            workflow_id: "wf".to_owned(),
        },
        WorkflowToolError::WorkflowReplanning {
            workflow_id: "wf".to_owned(),
        },
        WorkflowToolError::WorkflowNotReplanning {
            workflow_id: "wf".to_owned(),
        },
        WorkflowToolError::WorkflowCannotContinue {
            workflow_id: "wf".to_owned(),
            pending_nodes: Vec::new(),
            blocking_reason: "only complete remains".to_owned(),
            suggested_actions: vec!["supersede".to_owned()],
        },
        WorkflowToolError::NodeNotActive {
            node_id: "n1".to_owned(),
        },
        WorkflowToolError::NodeHistoryFrozen {
            node_id: "n1".to_owned(),
        },
        WorkflowToolError::InvalidSuccessor {
            subject: "n2".to_owned(),
        },
        WorkflowToolError::InvalidEvidenceReference,
        WorkflowToolError::GraphInvariantViolation {
            reason: workflow::GraphInvariantReason::MultipleRoots,
            subject: None,
        },
        WorkflowToolError::CompletionConditionsUnsatisfied {
            subject: "done".to_owned(),
        },
        WorkflowToolError::WorkflowNotVisible {
            workflow_id: "wf".to_owned(),
        },
    ];
    assert_eq!(errors.len(), 13, "MVP 完整错误枚举");
    for error in errors {
        let text = serde_json::to_string(&error).expect("serialize");
        let back: WorkflowToolError = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, error, "round trip for {text}");
    }
    // EvidenceNotFound 不得存在。
    let text = serde_json::to_string(&WorkflowToolError::InvalidEvidenceReference).unwrap();
    assert!(!text.contains("evidence_not_found"));
}

/// R2：仅传 workflow_id 返回稳定节点 attempt 概览，支持分页且不回正文。
#[tokio::test]
async fn workflow_locate_trace_overview_lists_node_attempts() {
    use workflow::WorkflowTracePort as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    for (node, attempt, conclusion) in [
        ("aaaa", 1, "first"),
        ("aaaa", 2, "second"),
        ("bbbb", 1, "other"),
    ] {
        let node = nid(node);
        store
            .record(workflow::TraceEvent::SegmentOpened {
                workflow_id: "wf_overview".to_owned(),
                node_id: node.clone(),
                attempt,
                run_id: Some(format!("run_{attempt}")),
                at: format!("t{attempt}"),
                project_dir: None,
            })
            .expect("open");
        store
            .record(workflow::TraceEvent::AttemptClosed {
                workflow_id: "wf_overview".to_owned(),
                node_id: node,
                attempt,
                state: workflow::AttemptState::Completed,
                at: format!("t{attempt}-close"),
                conclusion: Some(conclusion.to_owned()),
                artifact_paths: Vec::new(),
            })
            .expect("close");
    }
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: Some(Arc::new(MockBackend {
            trace_overview_access: Some(workflow::ports::TraceOverviewAccess::Visible {
                expects_trace: true,
            }),
            ..Default::default()
        })),
    };
    let result = tool
        .call(json!({ "workflow_id": "wf_overview" }), &context())
        .await;
    assert!(!result.is_error, "overview must succeed: {}", result.text);
    let data = result.data.expect("typed data");
    assert_eq!(data.mode, "overview");
    assert_eq!(data.total, 3);
    assert!(!data.truncated);
    assert_eq!(data.entries.len(), 3);
    let mut expected = vec![
        (nid("aaaa").to_string(), 1u32),
        (nid("aaaa").to_string(), 2u32),
        (nid("bbbb").to_string(), 1u32),
    ];
    expected.sort();
    let actual: Vec<_> = data
        .entries
        .iter()
        .map(|entry| (entry.node_id.clone(), entry.attempt))
        .collect();
    assert_eq!(actual, expected, "overview order must be stable");
    assert!(
        data.entries.iter().all(|entry| entry.state == "completed"),
        "overview entries must expose state metadata"
    );

    let page = tool
        .call(
            json!({ "workflow_id": "wf_overview", "offset": 1, "limit": 1 }),
            &context(),
        )
        .await;
    let page = page.data.expect("page data");
    assert_eq!(page.entries.len(), 1);
    assert_eq!(
        (page.entries[0].node_id.clone(), page.entries[0].attempt),
        expected[1]
    );
    assert!(page.truncated);
    assert_eq!(page.next_offset, Some(2));
}

/// RR6：概览区分真实空图、未知/跨项目、索引缺失与元数据不可用。
#[tokio::test]
async fn workflow_locate_trace_overview_distinguishes_visibility_and_missing_index() {
    use crate::domain::ToolErrorKind;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    let tool_for = |access| WorkflowLocateTraceTool {
        trace: store.clone(),
        backend: Some(Arc::new(MockBackend {
            trace_overview_access: Some(access),
            ..Default::default()
        })),
    };

    // 正对照：可见、从未执行的真实空图 → 成功空列表。
    let empty = tool_for(workflow::ports::TraceOverviewAccess::Visible {
        expects_trace: false,
    })
    .call(json!({ "workflow_id": "wf_real_empty" }), &context())
    .await;
    assert!(!empty.is_error, "{}", empty.text);
    let data = empty.data.expect("empty data");
    assert!(data.entries.is_empty());
    assert_eq!(data.total, 0);

    // 未知 ID 与其他项目不可见图：外部反馈一致，不泄露存在性。
    let unknown = tool_for(workflow::ports::TraceOverviewAccess::NotFound)
        .call(json!({ "workflow_id": "wf_unknown" }), &context())
        .await;
    let other_project = tool_for(workflow::ports::TraceOverviewAccess::NotFound)
        .call(json!({ "workflow_id": "wf_other_project" }), &context())
        .await;
    assert!(unknown.is_error);
    assert_eq!(unknown.error_kind, Some(ToolErrorKind::ResourceUnavailable));
    assert_eq!(unknown.text, other_project.text);

    // 可见且有执行历史但索引缺失：明确 TraceUnavailable，不返回空成功。
    let missing = tool_for(workflow::ports::TraceOverviewAccess::Visible {
        expects_trace: true,
    })
    .call(json!({ "workflow_id": "wf_missing_index" }), &context())
    .await;
    assert!(missing.is_error);
    assert_eq!(missing.error_kind, Some(ToolErrorKind::ResourceUnavailable));
    assert!(
        missing.text.contains("trace index is missing"),
        "{}",
        missing.text
    );

    // 元数据存储不可用。
    let unavailable = tool_for(workflow::ports::TraceOverviewAccess::Unavailable)
        .call(json!({ "workflow_id": "wf_storage_down" }), &context())
        .await;
    assert!(unavailable.is_error);
    assert_eq!(
        unavailable.error_kind,
        Some(ToolErrorKind::ResourceUnavailable)
    );
    assert!(
        unavailable.text.contains("metadata unavailable"),
        "{}",
        unavailable.text
    );

    // 空白关键词与无 ID 不触发无范围扫描。
    let no_scope = tool_for(workflow::ports::TraceOverviewAccess::Visible {
        expects_trace: false,
    })
    .call(json!({ "keyword": "   " }), &context())
    .await;
    assert!(no_scope.is_error);
    assert!(
        no_scope.text.contains("workflow_id, node_id, or keyword"),
        "{}",
        no_scope.text
    );
}
/// R2：空概览是成功空列表；offset 越界显式报错。
#[tokio::test]
async fn workflow_locate_trace_overview_distinguishes_empty_and_bad_offset() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: None,
    };
    let empty = tool
        .call(json!({ "workflow_id": "wf_empty" }), &context())
        .await;
    assert!(!empty.is_error, "empty overview is a valid empty list");
    let data = empty.data.expect("data");
    assert_eq!(data.mode, "overview");
    assert!(data.entries.is_empty());
    assert_eq!(data.total, 0);

    let bad = tool
        .call(
            json!({ "workflow_id": "wf_empty", "offset": 2 }),
            &context(),
        )
        .await;
    assert!(bad.is_error);
    assert!(bad.text.contains("out of range"), "text: {}", bad.text);
}
/// locate trace：命中索引返回元数据，缺失返回错误（不假装成功）。
#[tokio::test]
async fn workflow_locate_trace_reads_index_and_errors_when_missing() {
    let dir = tempfile::tempdir().expect("temp dir");
    use workflow::WorkflowTracePort as _;
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    let node = nid("root");
    store
        .record(workflow::TraceEvent::SegmentOpened {
            workflow_id: "wf_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            run_id: Some("run_1".to_owned()),
            at: "t0".to_owned(),
            project_dir: Some("proj".to_owned()),
        })
        .expect("open");
    store
        .record(workflow::TraceEvent::AttemptClosed {
            workflow_id: "wf_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: workflow::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some("shipped".to_owned()),
            artifact_paths: vec![],
        })
        .expect("close");
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: None,
    };

    let hit = tool
        .call(
            json!({ "workflow_id": "wf_1", "node_id": node.to_string() }),
            &context(),
        )
        .await;
    assert!(!hit.is_error, "locate must succeed: {}", hit.text);
    assert_eq!(
        hit.data.map(|data| data.state),
        Some("completed".to_owned())
    );

    let miss = tool
        .call(
            json!({ "workflow_id": "wf_1", "node_id": nid("done").to_string() }),
            &context(),
        )
        .await;
    assert!(miss.is_error, "missing index must be an error");
    assert!(
        miss.text.contains("trace unavailable"),
        "text: {}",
        miss.text
    );
}

/// fake 原文访问端口：返回固定消息，用于验证预算与错误映射。
struct FakeContent {
    messages: Vec<workflow::TraceMessageData>,
    error: Option<workflow::TraceContentError>,
}

#[async_trait::async_trait]
impl workflow::WorkflowTraceContentPort for FakeContent {
    async fn fetch(
        &self,
        query: workflow::TraceContentQuery,
    ) -> Result<workflow::TraceContentPage, workflow::TraceContentError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let total = self.messages.len() as u32;
        let apply_offset = |message: &mut workflow::TraceMessageData| {
            if let Some(offset) = query.message_offset {
                let start = offset as usize;
                if start > message.text.len() || !message.text.is_char_boundary(start) {
                    return Err(workflow::TraceContentError::LocatorMalformed(format!(
                        "offset {offset} invalid"
                    )));
                }
                message.text = message.text[start..].to_owned();
            }
            Ok(())
        };
        if let Some(wanted) = query.index {
            let Some(mut message) = self
                .messages
                .iter()
                .find(|message| message.index == wanted)
                .cloned()
            else {
                return Err(workflow::TraceContentError::LocatorNotFound(format!(
                    "index {wanted} out of range"
                )));
            };
            apply_offset(&mut message)?;
            return Ok(workflow::TraceContentPage {
                messages: vec![message],
                total,
                truncated: false,
                next_page: None,
            });
        }
        let start = query.page.unwrap_or(0);
        let mut messages: Vec<workflow::TraceMessageData> = self
            .messages
            .iter()
            .filter(|message| message.index >= start)
            .take(20)
            .cloned()
            .collect();
        if messages.is_empty() {
            return Err(workflow::TraceContentError::LocatorNotFound(format!(
                "page {start} out of range"
            )));
        }
        if let Some(first) = messages.first_mut() {
            apply_offset(first)?;
        }
        let next_page = if start + (messages.len() as u32) < total {
            Some(start + messages.len() as u32)
        } else {
            None
        };
        Ok(workflow::TraceContentPage {
            messages,
            total,
            truncated: next_page.is_some(),
            next_page,
        })
    }
}

fn fetch_input() -> serde_json::Value {
    json!({
        "locator": {
            "session_id": "ses_t",
            "run_id": "run_t",
            "step_id": "stp_t",
            "message_index": 0
        }
    })
}

/// fetch trace：正常返回原文；超预算显式标记 truncated。
#[tokio::test]
async fn workflow_fetch_trace_returns_text_and_flags_truncation() {
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![workflow::TraceMessageData {
                index: 0,
                role: "assistant".to_owned(),
                text: "hello".to_owned(),
            }],
            error: None,
        }),
    };
    let result = tool.call(fetch_input(), &context()).await;
    assert!(!result.is_error, "fetch must succeed: {}", result.text);
    assert!(
        result.text.contains("[0] assistant\nhello"),
        "{}",
        result.text
    );
    let data = result.data.expect("typed data");
    assert_eq!(data.messages.len(), 1);
    assert!(!data.truncated);

    // 超过单条 8KB 预算 MUST 标记 truncated，而非静默截断。
    let big = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![workflow::TraceMessageData {
                index: 0,
                role: "assistant".to_owned(),
                text: "x".repeat(9 * 1024),
            }],
            error: None,
        }),
    };
    let truncated = big.call(fetch_input(), &context()).await;
    let data = truncated.data.expect("typed data");
    assert!(data.truncated, "over-budget content must be flagged");
    assert!(truncated.text.contains("truncated: true"));
    assert!(
        truncated.text.contains(&"x".repeat(1024)),
        "正文必须进入 LLM 文本通道"
    );
    assert!(data.messages[0].text.len() <= TRACE_SINGLE_MESSAGE_LIMIT);
}

/// R5/R6：页面按字节截断后，next_page 必须是**未消费消息下标**，不能沿用
/// 固定 20 条分页导致 4..19 被跳过。
#[tokio::test]
async fn workflow_fetch_trace_resumes_from_unconsumed_message_index() {
    let messages = (0..21)
        .map(|index| workflow::TraceMessageData {
            index,
            role: "assistant".to_owned(),
            text: "x".repeat(4 * 1024),
        })
        .collect();
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages,
            error: None,
        }),
    };
    let mut input = fetch_input();
    input["page"] = json!(0);
    let result = tool.call(input, &context()).await;
    let data = result.data.expect("typed data");
    assert!(data.truncated);
    assert_eq!(data.messages.len(), 4, "16KB / 4KB = 4 条");
    assert_eq!(data.next_page, Some(4), "必须从未消费的 index 4 续读");
    assert_eq!(data.messages.last().map(|message| message.index), Some(3));
}

/// R8：单条超过 8KiB 时用统一游标在消息内续读，拼接后原文完整。
#[tokio::test]
async fn workflow_fetch_trace_long_message_round_trips_with_cursor() {
    let original = format!(
        "{}S9{}TAIL!!",
        "A".repeat(9 * 1024 + 128),
        "B".repeat(20 * 1024)
    );
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![workflow::TraceMessageData {
                index: 0,
                role: "assistant".to_owned(),
                text: original.clone(),
            }],
            error: None,
        }),
    };
    let mut input = fetch_input();
    input["index"] = json!(0);
    let mut collected = String::new();
    let mut calls = 0;
    loop {
        calls += 1;
        assert!(calls <= 10, "cursor must converge");
        let result = tool.call(input.clone(), &context()).await;
        assert!(!result.is_error, "fetch must succeed: {}", result.text);
        let data = result.data.expect("typed data");
        assert_eq!(data.messages.len(), 1);
        collected.push_str(&data.messages[0].text);
        if let Some(cursor) = data.next_cursor {
            input = fetch_input();
            input["cursor"] = json!(cursor);
        } else {
            assert!(!data.truncated);
            break;
        }
    }
    assert!(calls >= 4, "30KB message needs multiple 8KB pages");
    assert_eq!(collected, original);
    assert!(collected.contains("S9"));
    assert!(collected.ends_with("TAIL!!"));
}

/// R8：8191/8192/8193 字节边界；只有 8193 触发游标且尾字节可读取。
#[tokio::test]
async fn workflow_fetch_trace_single_message_boundary() {
    for (size, expect_cursor) in [(8191usize, false), (8192, false), (8193, true)] {
        let tool = WorkflowFetchTraceTool {
            content: std::sync::Arc::new(FakeContent {
                messages: vec![workflow::TraceMessageData {
                    index: 0,
                    role: "assistant".to_owned(),
                    text: "a".repeat(size),
                }],
                error: None,
            }),
        };
        let mut input = fetch_input();
        input["index"] = json!(0);
        let result = tool.call(input, &context()).await;
        let data = result.data.expect("data");
        assert_eq!(data.next_cursor.is_some(), expect_cursor, "size={size}");
        assert_eq!(data.messages[0].text.len(), size.min(8192));
        if let Some(cursor) = data.next_cursor {
            let mut next = fetch_input();
            next["cursor"] = json!(cursor);
            let tail = tool.call(next, &context()).await;
            let tail = tail.data.expect("tail data");
            assert_eq!(tail.messages[0].text, "a");
        }
    }
}
/// R8：中文跨界游标不切坏 UTF-8，拼接仍等于原文。
#[tokio::test]
async fn workflow_fetch_trace_cursor_respects_utf8_boundaries() {
    let original = "中".repeat(3000); // 9000 bytes
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![workflow::TraceMessageData {
                index: 0,
                role: "assistant".to_owned(),
                text: original.clone(),
            }],
            error: None,
        }),
    };
    let mut input = fetch_input();
    input["index"] = json!(0);
    let mut collected = String::new();
    loop {
        let result = tool.call(input.clone(), &context()).await;
        assert!(!result.is_error, "{}", result.text);
        let data = result.data.expect("typed data");
        collected.push_str(&data.messages[0].text);
        if let Some(cursor) = data.next_cursor {
            input = fetch_input();
            input["cursor"] = json!(cursor);
        } else {
            break;
        }
    }
    assert_eq!(collected, original);
}

/// R8：cursor 与 index/page 互斥，且必须匹配 locator 与存档总数。
#[tokio::test]
async fn workflow_fetch_trace_cursor_validates_binding_and_mutex() {
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![workflow::TraceMessageData {
                index: 0,
                role: "assistant".to_owned(),
                text: "x".repeat(9 * 1024),
            }],
            error: None,
        }),
    };
    let first = tool
        .call(
            {
                let mut input = fetch_input();
                input["index"] = json!(0);
                input
            },
            &context(),
        )
        .await;
    let cursor = first.data.expect("data").next_cursor.expect("cursor");

    let mut mixed = fetch_input();
    mixed["cursor"] = json!(cursor.clone());
    mixed["index"] = json!(0);
    let error = tool.call(mixed, &context()).await;
    assert!(error.is_error);
    assert!(error.text.contains("mutually exclusive"), "{}", error.text);

    let mut mismatch = fetch_input();
    mismatch["cursor"] = json!(cursor);
    mismatch["locator"]["step_id"] = json!("stp_other");
    let error = tool.call(mismatch, &context()).await;
    assert!(error.is_error);
    assert!(error.text.contains("does not match"), "{}", error.text);

    // 存档总数变化：用不同长度的消息集合模拟 canonical 追加/变更。
    let changed = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: vec![
                workflow::TraceMessageData {
                    index: 0,
                    role: "assistant".to_owned(),
                    text: "x".repeat(9 * 1024),
                },
                workflow::TraceMessageData {
                    index: 1,
                    role: "assistant".to_owned(),
                    text: "new".to_owned(),
                },
            ],
            error: None,
        }),
    };
    let mut input = fetch_input();
    input["cursor"] = json!(cursor);
    let error = changed.call(input, &context()).await;
    assert!(error.is_error);
    assert!(error.text.contains("archive changed"), "{}", error.text);
}

/// R8：index+page 互斥；20 条消息上限给出 page 游标。
#[tokio::test]
async fn workflow_fetch_trace_page_cursor_and_mutual_exclusion() {
    let messages = (0..25)
        .map(|index| workflow::TraceMessageData {
            index,
            role: "assistant".to_owned(),
            text: format!("m{index}"),
        })
        .collect();
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages,
            error: None,
        }),
    };
    let mut input = fetch_input();
    input["page"] = json!(0);
    let result = tool.call(input, &context()).await;
    let data = result.data.expect("data");
    assert_eq!(data.messages.len(), 20);
    assert_eq!(data.next_page, Some(20));
    assert!(
        data.next_cursor.is_some(),
        "page mode must also expose cursor"
    );

    let both = {
        let mut input = fetch_input();
        input["index"] = json!(0);
        input["page"] = json!(0);
        input
    };
    let error = tool.call(both, &context()).await;
    assert!(error.is_error);
    assert!(error.text.contains("mutually exclusive"), "{}", error.text);
}
/// fetch trace：内容已清理 / 不可用走错误通道，不返回空成功。
#[tokio::test]
async fn workflow_fetch_trace_surfaces_cleaned_content() {
    let tool = WorkflowFetchTraceTool {
        content: std::sync::Arc::new(FakeContent {
            messages: Vec::new(),
            error: Some(workflow::TraceContentError::Cleaned("archived".to_owned())),
        }),
    };
    let result = tool.call(fetch_input(), &context()).await;
    assert!(result.is_error, "cleaned content must be an error");
    assert!(
        result.text.contains("content cleaned"),
        "text: {}",
        result.text
    );
}

/// locate trace：keyword 走跨 workflow 检索分支（返回 hits，非单节点）。
#[tokio::test]
async fn workflow_locate_trace_searches_by_keyword() {
    use workflow::WorkflowTracePort as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    for (workflow_id, node, conclusion) in [
        ("wf_1", nid("a"), "修复登录超时"),
        ("wf_2", nid("b"), "重构存储层"),
    ] {
        store
            .record(workflow::TraceEvent::SegmentOpened {
                workflow_id: workflow_id.to_owned(),
                node_id: node.clone(),
                attempt: 1,
                run_id: None,
                at: "t0".to_owned(),
                project_dir: None,
            })
            .expect("open");
        store
            .record(workflow::TraceEvent::AttemptClosed {
                workflow_id: workflow_id.to_owned(),
                node_id: node,
                attempt: 1,
                state: workflow::AttemptState::Completed,
                at: "t1".to_owned(),
                conclusion: Some(conclusion.to_owned()),
                artifact_paths: Vec::new(),
            })
            .expect("close");
    }
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: None,
    };
    let result = tool.call(json!({ "keyword": "登录" }), &context()).await;
    assert!(!result.is_error, "search must succeed: {}", result.text);
    let data = result.data.expect("typed data");
    assert_eq!(data.mode, "search");
    assert_eq!(data.hits.len(), 1);
    assert_eq!(data.hits[0].workflow_id, "wf_1");
    assert_eq!(data.hits[0].conclusion.as_deref(), Some("修复登录超时"));
}

/// locate trace：keyword 无命中时明确报错，不返回空成功。
#[tokio::test]
async fn workflow_locate_trace_reports_empty_search() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: None,
    };
    let result = tool.call(json!({ "keyword": "nope" }), &context()).await;
    assert!(result.is_error, "empty search must be an error");
    assert!(
        result.text.contains("no trace matched"),
        "text: {}",
        result.text
    );
}

/// RR8：20 是 fetch 消息条数，不是 locate span 上限；21 个 span 全部返回。
#[tokio::test]
async fn locate_span_list_is_not_capped_at_20() {
    use workflow::WorkflowTracePort as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    let node = nid("span_node");
    store
        .record(workflow::TraceEvent::SegmentOpened {
            workflow_id: "wf_spans".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            run_id: Some("run_1".to_owned()),
            at: "t0".to_owned(),
            project_dir: None,
        })
        .expect("open");
    for index in 0..21 {
        store
            .record(workflow::TraceEvent::SpanAdded {
                workflow_id: "wf_spans".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                span: workflow::StepSpan {
                    session_id: "ses_1".to_owned(),
                    run_id: "run_1".to_owned(),
                    step_id: format!("stp_{index}"),
                    message_count: Some(1),
                },
            })
            .expect("span");
    }
    store
        .record(workflow::TraceEvent::AttemptClosed {
            workflow_id: "wf_spans".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: workflow::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some("ok".to_owned()),
            artifact_paths: Vec::new(),
        })
        .expect("close");
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: None,
    };
    let result = tool
        .call(
            json!({ "workflow_id": "wf_spans", "node_id": node.to_string() }),
            &context(),
        )
        .await;
    assert!(!result.is_error, "{}", result.text);
    let data = result.data.expect("data");
    assert_eq!(data.spans.len(), 21, "locate span list is not capped at 20");
}

/// RRR4/RRR5：同一生产组件链上验证 create→overview→begin_dispatch→跨 Session→
/// 跨项目→重载→索引缺失，以及“已创建但无事件”的真实空图。
#[tokio::test]
async fn overview_project_visibility_and_created_graph_production_chain() {
    use crate::domain::ToolErrorKind;
    use workflow::{WorkflowDraftSink as _, WorkflowStateProbe as _, WorkflowToolBackend as _};
    let dir = tempfile::tempdir().expect("root");
    let project_p = "proj_p";
    let persistence = std::sync::Arc::new(workflow::FileWorkflowPersistence::new(dir.path()));
    let store_a = std::sync::Arc::new(
        workflow::InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_a")
            .with_project_dir(project_p),
    );
    let trace_p = std::sync::Arc::new(
        workflow::FileWorkflowTraceStore::new(dir.path()).with_project_dir(project_p),
    );
    let backend_a = std::sync::Arc::new(
        workflow::InMemoryWorkflowBackend::new(
            store_a.clone(),
            Box::new(|| "wfl_a".to_owned()),
            Box::new(|| "t".to_owned()),
        )
        .with_project_dir(project_p)
        .with_trace(trace_p.clone()),
    );
    let tool_a = WorkflowLocateTraceTool {
        trace: trace_p.clone(),
        backend: Some(backend_a.clone()),
    };
    let spec = workflow::minimal_plan_spec(
        "plan",
        "objective",
        workflow::NodeId::new("plan"),
        workflow::NodeId::new("done"),
    );
    backend_a.create(spec).await.expect("create");
    let first = tool_a
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    assert!(!first.is_error, "{}", first.text);
    let first_data = first.data.expect("data");
    assert_eq!(first_data.total, 1, "创建即写根 SegmentOpened");
    assert_eq!(first_data.entries[0].state, "opened");

    let binding = store_a.serving_node().expect("serving");
    store_a.begin_dispatch(&binding).expect("begin dispatch");
    let after_dispatch = tool_a
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    assert!(!after_dispatch.is_error, "{}", after_dispatch.text);

    // 同项目不同 Session：只读概览按项目找到 W1（写权限仍只在原 Session）。
    let store_b = std::sync::Arc::new(
        workflow::InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_b")
            .with_project_dir(project_p),
    );
    let trace_b = std::sync::Arc::new(
        workflow::FileWorkflowTraceStore::new(dir.path()).with_project_dir(project_p),
    );
    let backend_b = std::sync::Arc::new(
        workflow::InMemoryWorkflowBackend::new(
            store_b,
            Box::new(|| "wfl_b".to_owned()),
            Box::new(|| "t".to_owned()),
        )
        .with_project_dir(project_p)
        .with_trace(trace_b.clone()),
    );
    let tool_b = WorkflowLocateTraceTool {
        trace: trace_b,
        backend: Some(backend_b),
    };
    let cross_session = tool_b
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    assert!(!cross_session.is_error, "{}", cross_session.text);
    assert_eq!(cross_session.data.expect("data").total, 1);

    // 异项目：概览、精确节点与未知 ID 都不暴露可区分资源。
    let store_c = std::sync::Arc::new(
        workflow::InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_c")
            .with_project_dir("proj_q"),
    );
    let trace_q = std::sync::Arc::new(
        workflow::FileWorkflowTraceStore::new(dir.path()).with_project_dir("proj_q"),
    );
    let backend_c = std::sync::Arc::new(
        workflow::InMemoryWorkflowBackend::new(
            store_c,
            Box::new(|| "wfl_c".to_owned()),
            Box::new(|| "t".to_owned()),
        )
        .with_project_dir("proj_q")
        .with_trace(trace_q.clone()),
    );
    let tool_q = WorkflowLocateTraceTool {
        trace: trace_q,
        backend: Some(backend_c),
    };
    let other_project = tool_q
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    let unknown = tool_q
        .call(json!({ "workflow_id": "wfl_unknown" }), &context())
        .await;
    assert!(other_project.is_error);
    assert_eq!(
        other_project.error_kind,
        Some(ToolErrorKind::ResourceUnavailable)
    );
    assert_eq!(other_project.text, unknown.text);
    let exact_other = tool_q
        .call(
            json!({ "workflow_id": "wfl_a", "node_id": workflow::NodeId::new("plan").to_string() }),
            &context(),
        )
        .await;
    assert!(
        exact_other.is_error,
        "other project must not see exact trace"
    );

    // 重载后仍可见；移走 trace journal 后，可见且有历史 → TraceUnavailable。
    drop(tool_a);
    drop(backend_a);
    drop(store_a);
    let store_d = std::sync::Arc::new(
        workflow::InMemoryWorkflowStore::with_persistence(persistence, "session_a")
            .with_project_dir(project_p),
    );
    let trace_d = std::sync::Arc::new(
        workflow::FileWorkflowTraceStore::new(dir.path()).with_project_dir(project_p),
    );
    let backend_d = std::sync::Arc::new(
        workflow::InMemoryWorkflowBackend::new(
            store_d,
            Box::new(|| "wfl_unused".to_owned()),
            Box::new(|| "t".to_owned()),
        )
        .with_project_dir(project_p)
        .with_trace(trace_d.clone()),
    );
    let tool_d = WorkflowLocateTraceTool {
        trace: trace_d,
        backend: Some(backend_d),
    };
    let reloaded = tool_d
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    assert!(!reloaded.is_error, "reloaded overview: {}", reloaded.text);
    std::fs::remove_file(dir.path().join("trace/wfl_a.jsonl")).expect("remove journal");
    let missing = tool_d
        .call(json!({ "workflow_id": "wfl_a" }), &context())
        .await;
    assert!(missing.is_error);
    assert_eq!(missing.error_kind, Some(ToolErrorKind::ResourceUnavailable));
    assert!(
        missing.text.contains("trace index is missing"),
        "{}",
        missing.text
    );

    // 真实创建但 trace 未注入/无事件：可见空图成功空列表。
    let store_e = std::sync::Arc::new(
        workflow::InMemoryWorkflowStore::with_persistence(
            std::sync::Arc::new(workflow::FileWorkflowPersistence::new(
                dir.path().join("empty-root"),
            )),
            "session_e",
        )
        .with_project_dir(project_p),
    );
    let backend_e = std::sync::Arc::new(
        workflow::InMemoryWorkflowBackend::new(
            store_e,
            Box::new(|| "wfl_empty".to_owned()),
            Box::new(|| "t".to_owned()),
        )
        .with_project_dir(project_p),
    );
    backend_e
        .create(workflow::minimal_plan_spec(
            "plan",
            "objective",
            workflow::NodeId::new("plan"),
            workflow::NodeId::new("done"),
        ))
        .await
        .expect("create empty");
    let trace_e = std::sync::Arc::new(
        workflow::FileWorkflowTraceStore::new(dir.path().join("empty-root"))
            .with_project_dir(project_p),
    );
    let tool_e = WorkflowLocateTraceTool {
        trace: trace_e,
        backend: Some(backend_e),
    };
    let empty = tool_e
        .call(json!({ "workflow_id": "wfl_empty" }), &context())
        .await;
    assert!(!empty.is_error, "{}", empty.text);
    assert_eq!(empty.data.expect("data").total, 0);
}

/// RRR8：8 节点旧硬上限已取消；9 节点按现行 overview 分页契约全部返回。
#[tokio::test]
async fn overview_lists_nine_nodes_without_legacy_cap() {
    use workflow::WorkflowTracePort as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = std::sync::Arc::new(workflow::FileWorkflowTraceStore::new(dir.path()));
    for index in 0..9 {
        store
            .record(workflow::TraceEvent::SegmentOpened {
                workflow_id: "wf_nine".to_owned(),
                node_id: nid(&format!("node{index}")),
                attempt: 1,
                run_id: None,
                at: format!("t{index}"),
                project_dir: None,
            })
            .expect("open");
    }
    let tool = WorkflowLocateTraceTool {
        trace: store,
        backend: Some(Arc::new(MockBackend {
            trace_overview_access: Some(workflow::ports::TraceOverviewAccess::Visible {
                expects_trace: true,
            }),
            ..Default::default()
        })),
    };
    let result = tool
        .call(json!({ "workflow_id": "wf_nine" }), &context())
        .await;
    assert!(!result.is_error, "{}", result.text);
    let data = result.data.expect("data");
    assert_eq!(data.total, 9);
    assert_eq!(data.entries.len(), 9, "no legacy 8-node cap");
    assert!(!data.truncated);
}
