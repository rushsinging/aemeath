//! #2160 P1 验收：D1 最小图、Selecting 候选与 D2 原子收口。

use std::sync::Arc;

use crate::domain::tool_data::{
    LifecycleAction, ListWorkflowsQuery, NodeAction, UpdateNodeCommand, UpdateWorkflowCommand,
};
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{minimal_plan_spec, NodeKind, Role, SessionWorkflowMode, WorkflowStatus};
use crate::ports::{
    WorkflowDraftSink, WorkflowSessionContextPort, WorkflowStateProbe, WorkflowToolBackend,
};

use super::{InMemoryWorkflowBackend, InMemoryWorkflowStore};

/// 测试用 typed node id：把语义名 pad 成合法 `wnd_` + 11 base62。
fn nid(name: &str) -> crate::domain::NodeId {
    // 测试语义名 → 确定性 id（NodeId::new 对非法串做确定性 UUIDv7 映射），
    // 与聚合入口的输入归一使用同一函数，保证 fixture 与调用方一致。
    crate::domain::NodeId::new(name)
}

fn backend() -> (InMemoryWorkflowBackend, Arc<InMemoryWorkflowStore>) {
    let store = Arc::new(InMemoryWorkflowStore::new());
    let counter = Arc::new(std::sync::Mutex::new(0u32));
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(move || {
            let mut value = counter.lock().unwrap();
            *value += 1;
            format!("wf_{value:02}")
        }),
        Box::new(|| "t".to_owned()),
    );
    (backend, store)
}

async fn create_minimal(backend: &InMemoryWorkflowBackend) -> String {
    backend
        .create(minimal_plan_spec(
            "plan",
            "ship it",
            nid("plan"),
            nid("done"),
        ))
        .await
        .expect("create minimal graph")
        .workflow_id
}

/// 默认节点级完成不能隐式结束整个 workflow：复杂任务必须继续拆图或显式收口。
#[tokio::test]
async fn node_completion_does_not_implicitly_complete_workflow() {
    let (backend, _store) = backend();
    let workflow_id = create_minimal(&backend).await;
    let outcome = backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("plan"),
            action: NodeAction::Complete,
            conclusion: "计划完成，但实现与验证仍待执行".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "明确进入收口".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("node completion");
    assert_eq!(outcome.status, WorkflowStatus::Active);
    assert_eq!(outcome.activated_node_ids, vec![nid("done")]);
}

/// 任何非终态 Agent 都禁止 workflow 级完成；失败不得改变节点或图状态。
#[tokio::test]
async fn running_agent_rejects_workflow_completion() {
    struct RunningAgent;
    impl crate::ports::WorkflowCompletionGuard for RunningAgent {
        fn running_agent_task_ids(&self) -> Vec<String> {
            vec!["bgp_running_coder".to_owned()]
        }
    }
    let (backend, _store) = backend();
    let backend = backend.with_completion_guard(Arc::new(RunningAgent));
    let workflow_id = create_minimal(&backend).await;
    let error = backend
        .node_update(UpdateNodeCommand {
            workflow_id,
            node_id: nid("plan"),
            action: NodeAction::CompleteWorkflow,
            conclusion: "coder 仍在运行".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: Some(0),
        })
        .await
        .expect_err("running agent must reject completion");
    assert!(matches!(
        error,
        crate::domain::tool_error::WorkflowToolError::CompletionConditionsUnsatisfied { subject }
            if subject.contains("bgp_running_coder")
    ));
    let detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: "wf_01".to_owned(),
            include_facts: false,
        })
        .await
        .expect("query");
    assert_eq!(detail.status, WorkflowStatus::Active);
    assert!(detail.nodes.iter().any(
        |node| node.node_id == nid("plan") && node.status == crate::domain::NodeStatus::Active
    ));
}

/// 显式 redispatch 清理旧草稿并推进 attempt，不触发 replan。
#[tokio::test]
async fn redispatch_advances_attempt_and_clears_pending_draft() {
    let (backend, store) = backend();
    let workflow_id = create_minimal(&backend).await;
    let aggregate = store.get(&workflow_id).expect("aggregate");
    aggregate
        .lock()
        .expect("aggregate lock")
        .set_node_draft(nid("plan").as_str(), "first agent draft");
    let outcome = backend
        .node_update(UpdateNodeCommand {
            workflow_id,
            node_id: nid("plan"),
            action: NodeAction::Redispatch,
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("redispatch");
    assert_eq!(outcome.status, WorkflowStatus::Active);
    assert_eq!(outcome.node_status, crate::domain::NodeStatus::Active);
    let aggregate = aggregate.lock().expect("aggregate lock");
    assert_eq!(aggregate.node_attempt(nid("plan").as_str()), 2);
    assert_eq!(aggregate.node_draft(nid("plan").as_str()), None);
    assert_eq!(
        aggregate.active_mode(),
        Some(crate::domain::ActiveMode::Executing)
    );
}

/// D2：只有显式确认整个目标完成，才能一次调用收口整个 Workflow。
#[tokio::test]
async fn d2_simple_exit_completes_workflow_in_one_call() {
    let (backend, store) = backend();
    let workflow_id = create_minimal(&backend).await;
    assert_eq!(
        store.reconcile_session_context(),
        SessionWorkflowMode::Executing
    );

    let outcome = backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("plan"),
            action: NodeAction::CompleteWorkflow,
            conclusion: "目标完成".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: Some(0),
        })
        .await
        .expect("simple exit");

    assert_eq!(outcome.status, WorkflowStatus::Completed);
    assert_eq!(outcome.active_mode, None);
    let detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id,
            include_facts: false,
        })
        .await
        .expect("query");
    assert_eq!(detail.status, WorkflowStatus::Completed);
    assert!(detail
        .nodes
        .iter()
        .all(|node| node.status == crate::domain::NodeStatus::Completed));
}

/// CompleteNode 完成时禁止 successors，但必须允许无出口完成；随后用
/// workflow_update(complete) 收口。
#[tokio::test]
async fn complete_node_accepts_empty_successors_then_workflow_completes() {
    let (backend, _store) = backend();
    let workflow_id = create_minimal(&backend).await;
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("plan"),
            action: NodeAction::Complete,
            conclusion: "plan".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("plan complete");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("done"),
            action: NodeAction::Complete,
            conclusion: "done".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("CompleteNode complete");
    let result = backend
        .update(UpdateWorkflowCommand {
            workflow_id,
            action: LifecycleAction::Complete,
            summary: Some("delivered".to_owned()),
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: Some(0),
            superseded_by: None,
        })
        .await
        .expect("workflow complete");
    assert_eq!(result.status, WorkflowStatus::Completed);
}

/// stale revision 与 completion_scope=workflow + successors 互斥参数
/// 都必须在推进节点前拒绝；失败后可用正确请求重试。
#[tokio::test]
async fn stale_or_mutually_exclusive_completion_does_not_advance_graph() {
    let (backend, _store) = backend();
    let workflow_id = create_minimal(&backend).await;
    let command = |rev: u64, with_successor: bool| UpdateNodeCommand {
        workflow_id: workflow_id.clone(),
        node_id: nid("plan"),
        action: NodeAction::CompleteWorkflow,
        conclusion: "done".to_owned(),
        evidence_refs: Vec::new(),
        successors: if with_successor {
            vec![crate::domain::tool_data::SuccessorDecision::Create {
                node: crate::domain::NodeDefinition {
                    node_id: nid("extra"),
                    kind: NodeKind::Work,
                    role: Some(Role::Implementer),
                    description: "extra".to_owned(),
                    completion_criteria: None,
                },
                next_node_id: nid("done"),
                reason: "branch".to_owned(),
            }]
        } else {
            Vec::new()
        },
        supersedes: Vec::new(),
        resolved_revision: Some(rev),
    };
    let error = backend
        .node_update(command(1, false))
        .await
        .expect_err("stale revision");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    let error = backend
        .node_update(command(0, true))
        .await
        .expect_err("successors not allowed with workflow completion");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    let detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: workflow_id.clone(),
            include_facts: false,
        })
        .await
        .expect("query unchanged");
    assert_eq!(detail.status, WorkflowStatus::Active);
    assert_eq!(detail.nodes.len(), 2, "失败请求不得扩图");

    backend
        .node_update(command(0, false))
        .await
        .expect("correct request retry");
    let detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id,
            include_facts: false,
        })
        .await
        .expect("query completed");
    assert_eq!(detail.status, WorkflowStatus::Completed);
}

/// D2 不适用：非最小图完成 plan 后仍需显式 complete。
#[tokio::test]
async fn d2_does_not_fire_for_non_minimal_graph() {
    let (backend, _store) = backend();
    let workflow_id = backend
        .create(crate::domain::tool_data::CreateWorkflowSpec {
            name: "multi".to_owned(),
            objective: "ship".to_owned(),
            root_node_id: nid("root"),
            nodes: vec![
                crate::domain::NodeDefinition {
                    node_id: nid("root"),
                    kind: crate::domain::NodeKind::Work,
                    role: Some(crate::domain::Role::Planner),
                    description: "plan".to_owned(),
                    completion_criteria: None,
                },
                crate::domain::NodeDefinition {
                    node_id: nid("impl"),
                    kind: crate::domain::NodeKind::Work,
                    role: Some(crate::domain::Role::Implementer),
                    description: "impl".to_owned(),
                    completion_criteria: None,
                },
                crate::domain::NodeDefinition {
                    node_id: nid("done"),
                    kind: crate::domain::NodeKind::Complete,
                    role: None,
                    description: "done".to_owned(),
                    completion_criteria: None,
                },
            ],
            edges: vec![
                crate::domain::EdgeDefinition {
                    from_node_id: nid("root"),
                    to_node_id: nid("impl"),
                },
                crate::domain::EdgeDefinition {
                    from_node_id: nid("impl"),
                    to_node_id: nid("done"),
                },
            ],
        })
        .await
        .expect("create")
        .workflow_id;

    let outcome = backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "计划完成".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("impl"),
                reason: "go".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete root");
    assert_eq!(outcome.status, WorkflowStatus::Active);
    assert_eq!(
        outcome.activated_node_ids,
        vec![nid("impl")],
        "非最小图按正常路径激活后继"
    );
}

/// Selecting：Active 离开后存在 Inactive 候选 → mode 进入 Selecting。
#[tokio::test]
async fn inactive_candidates_enter_selecting() {
    let (backend, store) = backend();
    let workflow_id = create_minimal(&backend).await;
    backend
        .update(UpdateWorkflowCommand {
            workflow_id: workflow_id.clone(),
            action: LifecycleAction::Deactivate,
            summary: None,
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect("deactivate");

    assert_eq!(
        store.reconcile_session_context(),
        SessionWorkflowMode::Selecting
    );
    assert_eq!(store.selecting_candidates(), vec![workflow_id.clone()]);

    backend
        .update(UpdateWorkflowCommand {
            workflow_id: workflow_id.clone(),
            action: LifecycleAction::Activate,
            summary: None,
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect("activate");
    assert_eq!(
        store.reconcile_session_context(),
        SessionWorkflowMode::Executing
    );
    assert!(store.selecting_candidates().is_empty());
}

/// 无候选：新 session 直接 Executing，且不需要选择。
#[tokio::test]
async fn no_candidates_stays_executing() {
    let (_backend, store) = backend();
    assert_eq!(
        store.reconcile_session_context(),
        SessionWorkflowMode::Executing
    );
    assert!(store.selecting_candidates().is_empty());
    assert!(store.session_context().should_autostart_minimal_graph());
}

/// 分页/状态过滤在上下文接入后仍按聚合真相源工作。
#[tokio::test]
async fn list_after_context_wiring_is_consistent() {
    let (backend, _store) = backend();
    create_minimal(&backend).await;
    let listed = backend
        .list(ListWorkflowsQuery {
            status: Some(WorkflowStatus::Active),
            limit: 10,
            offset: 0,
        })
        .await
        .expect("list");
    assert_eq!(listed.total, 1);
}

/// 派发占位、证据回写与 redispatch 后的 stale 结果必须逐层闭合。
#[tokio::test]
async fn dispatch_binding_is_atomic_and_evidence_is_kept() {
    let (backend, store) = backend();
    let workflow_id = create_minimal(&backend).await;
    let binding = WorkflowStateProbe::serving_node(store.as_ref()).expect("plan serving");
    assert!(store.begin_dispatch(&binding).is_ok());
    assert!(
        store.begin_dispatch(&binding).is_err(),
        "同一 attempt 不得重复派发"
    );
    let evidence = crate::domain::tool_data::EvidenceRef {
        locator: crate::domain::EvidenceLocator {
            session_id: share::ids::SessionId::new("ses_test"),
            run_id: share::ids::RunId::new("run_test"),
            step_id: share::ids::RunStepId::new("stp_test"),
            message_index: 0,
        },
        kind: crate::domain::tool_data::EvidenceKind::SubAgentOutput,
    };
    store
        .finish_dispatch(
            &binding,
            "agent result",
            std::slice::from_ref(&evidence),
            crate::domain::AttemptTerminal::Returned,
        )
        .expect("finish");
    let aggregate = store.get(&workflow_id).expect("aggregate");
    assert_eq!(
        aggregate
            .lock()
            .unwrap()
            .node_evidence(binding.node_id.as_str()),
        Some(vec![evidence])
    );

    backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: binding.node_id.clone(),
            action: NodeAction::Redispatch,
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("redispatch");
    assert!(
        store
            .finish_dispatch(
                &binding,
                "late result",
                &[],
                crate::domain::AttemptTerminal::Returned
            )
            .is_err(),
        "旧 attempt 晚到结果必须拒绝"
    );
    let current = WorkflowStateProbe::serving_node(store.as_ref()).expect("next attempt");
    assert_eq!(current.attempt, 2);
    assert!(
        store
            .get(&workflow_id)
            .unwrap()
            .lock()
            .unwrap()
            .node_evidence(binding.node_id.as_str())
            .is_none(),
        "旧 attempt 证据不得挂到新 attempt"
    );
    assert!(store.begin_dispatch(&current).is_ok());
}

/// Confirm 等待用户时不提供服务节点；提交 Confirm 后才只剩 done。
#[tokio::test]
async fn confirm_blocks_dispatch_and_done_gets_finalization_advice() {
    let (backend, store) = backend();
    let created = backend
        .create(crate::domain::tool_data::CreateWorkflowSpec {
            name: "confirm".to_owned(),
            objective: "wait".to_owned(),
            root_node_id: nid("plan"),
            nodes: vec![
                crate::domain::NodeDefinition {
                    node_id: nid("plan"),
                    kind: crate::domain::NodeKind::Work,
                    role: Some(crate::domain::Role::Planner),
                    description: "plan".to_owned(),
                    completion_criteria: None,
                },
                crate::domain::NodeDefinition {
                    node_id: nid("confirm"),
                    kind: crate::domain::NodeKind::Confirm,
                    role: None,
                    description: "confirm".to_owned(),
                    completion_criteria: None,
                },
                crate::domain::NodeDefinition {
                    node_id: nid("done"),
                    kind: crate::domain::NodeKind::Complete,
                    role: None,
                    description: "done".to_owned(),
                    completion_criteria: None,
                },
            ],
            edges: vec![
                crate::domain::EdgeDefinition {
                    from_node_id: nid("plan"),
                    to_node_id: nid("confirm"),
                },
                crate::domain::EdgeDefinition {
                    from_node_id: nid("confirm"),
                    to_node_id: nid("done"),
                },
            ],
        })
        .await
        .expect("create")
        .workflow_id;
    store.bind_main_step(&crate::domain::StepSpan {
        session_id: "ses_main".to_owned(),
        run_id: "run_main".to_owned(),
        step_id: "stp_plan".to_owned(),
        message_count: None,
    });
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: created.clone(),
            node_id: nid("plan"),
            action: NodeAction::Complete,
            conclusion: "plan".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("confirm"),
                reason: "wait".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete plan");
    let plan_summary = store
        .completed_node_summaries()
        .into_iter()
        .find(|summary| summary.node_id == nid("plan"))
        .expect("plan summary");
    assert_eq!(plan_summary.retired_step_ids, vec!["stp_plan".to_owned()]);
    assert!(
        WorkflowStateProbe::serving_node(store.as_ref()).is_none(),
        "Confirm 不提供服务节点"
    );
    assert!(store
        .finalization_advice()
        .expect("confirm advice")
        .contains("Confirm"));
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: created,
            node_id: nid("confirm"),
            action: NodeAction::Complete,
            conclusion: "user confirmed".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete confirm");
    assert!(store
        .finalization_advice()
        .expect("done advice")
        .contains("done Active"));
}

/// R7：完成矩阵的结论、后继与目标版本约束在跨层入口统一生效。
#[tokio::test]
async fn completion_matrix_enforces_successors_conclusion_and_revision() {
    let (backend1, _store) = backend();
    let workflow_id = create_minimal(&backend1).await;
    let cmd = |action: NodeAction,
               conclusion: &str,
               successors: Vec<crate::domain::tool_data::SuccessorDecision>,
               rev: Option<u64>| UpdateNodeCommand {
        workflow_id: workflow_id.clone(),
        node_id: nid("plan"),
        action,
        conclusion: conclusion.to_owned(),
        evidence_refs: Vec::new(),
        successors,
        supersedes: Vec::new(),
        resolved_revision: rev,
    };

    // serve 禁止结论与后继。
    let error = backend1
        .node_update(cmd(NodeAction::Serve, "not empty", Vec::new(), None))
        .await
        .expect_err("serve rejects conclusion");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    backend1
        .node_update(cmd(NodeAction::Serve, "", Vec::new(), None))
        .await
        .expect("serve with empty payload");

    // 普通 complete 无草稿时必须有结论，且必须给完整出口集合。
    let error = backend1
        .node_update(cmd(NodeAction::Complete, "", Vec::new(), None))
        .await
        .expect_err("complete needs conclusion or draft");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    let error = backend1
        .node_update(cmd(NodeAction::Complete, "done", Vec::new(), None))
        .await
        .expect_err("ordinary node complete needs successors");
    assert!(
        matches!(
            error,
            WorkflowToolError::CompletionConditionsUnsatisfied { .. }
        ),
        "{error:?}"
    );

    // workflow 级完成必须给当前目标 revision，且禁止 successors。
    let error = backend1
        .node_update(cmd(
            NodeAction::CompleteWorkflow,
            "done",
            Vec::new(),
            Some(1),
        ))
        .await
        .expect_err("stale revision rejected");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));

    // 正常完成 plan 激活 CompleteNode。
    backend1
        .node_update(cmd(
            NodeAction::Complete,
            "plan done",
            vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "next".to_owned(),
            }],
            None,
        ))
        .await
        .expect("complete plan");

    // CompleteNode 禁止 successors。
    let error = backend1
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.clone(),
            node_id: nid("done"),
            action: NodeAction::Complete,
            conclusion: "done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("plan"),
                reason: "illegal".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect_err("CompleteNode forbids successors");
    assert!(
        matches!(
            error,
            WorkflowToolError::CompletionConditionsUnsatisfied { .. }
        ),
        "{error:?}"
    );

    // 独立图：fail 必须非空结论且禁止 successors；redispatch 禁止后续/结论。
    let (backend2, _) = backend();
    let wf2 = create_minimal(&backend2).await;
    let fail = |conclusion: &str, successors: Vec<crate::domain::tool_data::SuccessorDecision>| {
        UpdateNodeCommand {
            workflow_id: wf2.clone(),
            node_id: nid("plan"),
            action: NodeAction::Fail,
            conclusion: conclusion.to_owned(),
            evidence_refs: Vec::new(),
            successors,
            supersedes: Vec::new(),
            resolved_revision: None,
        }
    };
    let error = backend2
        .node_update(fail("", Vec::new()))
        .await
        .expect_err("fail needs conclusion");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    let error = backend2
        .node_update(fail(
            "boom",
            vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "illegal".to_owned(),
            }],
        ))
        .await
        .expect_err("fail forbids successors");
    assert!(
        matches!(error, WorkflowToolError::InvalidSuccessor { .. }),
        "{error:?}"
    );
    let error = backend2
        .node_update(UpdateNodeCommand {
            workflow_id: wf2,
            node_id: nid("plan"),
            action: NodeAction::Redispatch,
            conclusion: "no".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect_err("redispatch rejects conclusion");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
}

/// RR1：普通节点完成只受本节点 Running attempt 约束；兄弟/无关 Agent 不阻塞。
#[tokio::test]
async fn node_completion_isolated_from_sibling_running_agent() {
    struct UnrelatedAgent;
    impl crate::ports::WorkflowCompletionGuard for UnrelatedAgent {
        fn running_agent_task_ids(&self) -> Vec<String> {
            vec!["bgp_unrelated".to_owned()]
        }
    }
    let (_unused_backend, store) = backend();
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_parallel".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_completion_guard(Arc::new(UnrelatedAgent));
    let spec = crate::domain::tool_data::CreateWorkflowSpec {
        name: "parallel".to_owned(),
        objective: "ship".to_owned(),
        root_node_id: nid("plan"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: nid("plan"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "plan".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("left"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "left".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("right"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "right".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "done".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![
            crate::domain::EdgeDefinition {
                from_node_id: nid("plan"),
                to_node_id: nid("left"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: nid("plan"),
                to_node_id: nid("right"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: nid("left"),
                to_node_id: nid("done"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: nid("right"),
                to_node_id: nid("done"),
            },
        ],
    };
    backend.create(spec).await.expect("create");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("plan"),
            action: NodeAction::Complete,
            conclusion: "split".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![
                crate::domain::tool_data::SuccessorDecision::Select {
                    node_id: nid("left"),
                    reason: "a".to_owned(),
                },
                crate::domain::tool_data::SuccessorDecision::Select {
                    node_id: nid("right"),
                    reason: "b".to_owned(),
                },
            ],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("split plan");
    // 两个并行 Active work 需先 serve 才能 begin_dispatch。
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("left"),
            action: NodeAction::Serve,
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("serve left");
    let binding = WorkflowStateProbe::serving_node(store.as_ref()).expect("serving left");
    assert_eq!(binding.node_id, nid("left"));
    store.begin_dispatch(&binding).expect("begin left");

    // 本节点仍在 Running：拒绝普通完成，图不推进。
    let error = backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("left"),
            action: NodeAction::Complete,
            conclusion: "too early".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect_err("own running attempt blocks");
    assert!(matches!(
        error,
        WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));

    // 兄弟节点 right 有自己的完成边界：无关 Agent 不拒绝它，即使 left 仍在 Running。
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("right"),
            action: NodeAction::Complete,
            conclusion: "right done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("sibling completion must not be blocked by unrelated guard");

    // left 完成 dispatch 返回后允许节点完成。
    store
        .finish_dispatch(
            &binding,
            "left done",
            &[],
            crate::domain::AttemptTerminal::Returned,
        )
        .expect("finish left");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("left"),
            action: NodeAction::Complete,
            conclusion: "left done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("left completes after return");
    // CompleteNode 完成也不受无关 Agent 影响。
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_parallel".to_owned(),
            node_id: nid("done"),
            action: NodeAction::Complete,
            conclusion: "all done".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("CompleteNode not blocked by unrelated agent");
}

/// RR6：生产 backend 以“可见 + 是否已有执行历史”区分空图与缺失索引。
#[tokio::test]
async fn trace_overview_access_uses_execution_history() {
    let (backend, store) = backend();
    let workflow_id = create_minimal(&backend).await;
    assert_eq!(
        backend.trace_overview_access(&workflow_id),
        crate::ports::TraceOverviewAccess::Visible {
            expects_trace: false
        }
    );
    let binding = WorkflowStateProbe::serving_node(store.as_ref()).expect("serving");
    store.begin_dispatch(&binding).expect("begin");
    assert_eq!(
        backend.trace_overview_access(&workflow_id),
        crate::ports::TraceOverviewAccess::Visible {
            expects_trace: true
        }
    );
    assert_eq!(
        backend.trace_overview_access("wfl_unknown"),
        crate::ports::TraceOverviewAccess::NotFound
    );
}
