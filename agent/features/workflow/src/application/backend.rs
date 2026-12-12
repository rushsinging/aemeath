//! `WorkflowToolBackend` 的内存实现（#2085）。
//!
//! create / list / query / update 完整可用；node_update / replan 为过渡
//! 占位（分别由 #2086 / #2087 实现），生产装配在开关开启前不会注册六工具。

use std::sync::Arc;

use async_trait::async_trait;

use super::aggregate::WorkflowAggregate;
use super::store::InMemoryWorkflowStore;
use crate::domain::tool_data::{
    CreateWorkflowSpec, LifecycleAction, LifecycleResultData, ListWorkflowsData,
    ListWorkflowsQuery, NodeUpdateResultData, NodeViewData, QueryWorkflowQuery, ReplanResultData,
    ReplanWorkflowCommand, UpdateNodeCommand, UpdateWorkflowCommand, WorkflowDetailData,
    WorkflowSummaryData,
};
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{NodeKind, NodeStatus};
use crate::ports::WorkflowToolBackend;

/// 内存 backend：id 与时间戳由注入的生成器提供（测试可固定序列）。
pub struct InMemoryWorkflowBackend {
    store: Arc<InMemoryWorkflowStore>,
    id_generator: Box<dyn Fn() -> String + Send + Sync>,
    clock: Box<dyn Fn() -> String + Send + Sync>,
    /// 执行轨迹索引（#2160 §15.9）；写入 fail-open，缺失时零开销。
    trace: Option<Arc<dyn crate::ports::WorkflowTracePort>>,
    /// workflow 级完成的在途 Agent 防线；未装配时由 tests / 非生产装配显式承担。
    completion_guard: Option<Arc<dyn crate::ports::WorkflowCompletionGuard>>,
}

impl InMemoryWorkflowBackend {
    pub fn new(
        store: Arc<InMemoryWorkflowStore>,
        id_generator: Box<dyn Fn() -> String + Send + Sync>,
        clock: Box<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            store,
            id_generator,
            clock,
            trace: None,
            completion_guard: None,
        }
    }

    /// 注入 workflow 级完成前的在途 Agent 检查。
    pub fn with_completion_guard(
        mut self,
        guard: Arc<dyn crate::ports::WorkflowCompletionGuard>,
    ) -> Self {
        self.completion_guard = Some(guard);
        self
    }

    /// 注入执行轨迹索引（#2160 §15.9）。
    pub fn with_trace(mut self, trace: Arc<dyn crate::ports::WorkflowTracePort>) -> Self {
        self.trace = Some(trace);
        self
    }

    /// 写一条轨迹事件；索引失败只 warn，NEVER 阻断业务流程。
    fn record_trace(&self, event: crate::domain::TraceEvent) {
        let Some(trace) = &self.trace else {
            return;
        };
        if let Err(error) = trace.record(event) {
            log::warn!(
                target: crate::LOG_TARGET,
                "workflow_trace_write_failed error={error}"
            );
        }
    }

    fn summary_data(aggregate: &WorkflowAggregate) -> WorkflowSummaryData {
        WorkflowSummaryData {
            workflow_id: aggregate.workflow_id.clone(),
            name: aggregate.name.clone(),
            status: aggregate.status(),
            active_mode: aggregate.active_mode(),
            pending_mode: aggregate.pending_mode(),
            node_summary: crate::domain::tool_data::NodeSummaryCounts {
                pending: aggregate.node_ids_with_status(NodeStatus::Pending).count(),
                active: aggregate.node_ids_with_status(NodeStatus::Active).count(),
                completed: aggregate
                    .node_ids_with_status(NodeStatus::Completed)
                    .count(),
                failed: aggregate.node_ids_with_status(NodeStatus::Failed).count(),
                stopped: aggregate.node_ids_with_status(NodeStatus::Stopped).count(),
            },
            updated_at: aggregate.updated_at.clone(),
        }
    }

    fn detail_data(aggregate: &WorkflowAggregate, include_facts: bool) -> WorkflowDetailData {
        let _ = include_facts;
        let nodes = aggregate
            .nodes
            .iter()
            .map(|node| NodeViewData {
                node_id: node.node_id.clone(),
                kind: node.kind,
                role: node.role,
                status: aggregate
                    .node_status(node.node_id.as_str())
                    .unwrap_or(NodeStatus::Pending),
                description: node.description.clone(),
                completion_criteria: node.completion_criteria.clone(),
                conclusion: aggregate
                    .node_conclusion(node.node_id.as_str())
                    .map(str::to_owned),
                evidence_refs: aggregate
                    .node_evidence(node.node_id.as_str())
                    .unwrap_or_default(),
                successors: aggregate
                    .node_exits(node.node_id.as_str())
                    .unwrap_or_default(),
            })
            .collect();
        WorkflowDetailData {
            workflow_id: aggregate.workflow_id.clone(),
            name: aggregate.name.clone(),
            objective: aggregate.objective.clone(),
            objective_revision: aggregate.objective_revision(),
            objective_revisions: aggregate.objective_revisions().to_vec(),
            resolution: aggregate.resolution().cloned(),
            superseded_by: aggregate.superseded_by().map(str::to_owned),
            status: aggregate.status(),
            active_mode: aggregate.active_mode(),
            pending_mode: aggregate.pending_mode(),
            root_node_id: aggregate.root_node_id.clone(),
            complete_node_id: aggregate
                .nodes
                .iter()
                .find(|node| node.kind == NodeKind::Complete)
                // Kernel 保证存在且唯一；缺失即违反不变量。
                .map(|node| node.node_id.clone())
                .expect("kernel guarantees exactly one complete node"),
            nodes,
            edges: aggregate.edges.clone(),
            // facts 摘要由 Runtime 提供并透传（#2084 契约）；内存实现
            // 无执行事实来源，恒为空，include_facts 只影响协议层语义。
            facts: Vec::new(),
            allowed_actions: aggregate.allowed_actions(),
        }
    }
}

/// 从快照取节点结论（轨迹事件只存引用与结论，不存过程正文）。
fn snapshot_node_conclusion(
    snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    node_id: &crate::domain::NodeId,
) -> Option<String> {
    snapshot
        .node_entries
        .iter()
        .find(|entry| &entry.node_id == node_id)
        .and_then(|entry| entry.conclusion.clone())
}

#[async_trait]
impl WorkflowToolBackend for InMemoryWorkflowBackend {
    async fn create(
        &self,
        spec: CreateWorkflowSpec,
    ) -> Result<WorkflowSummaryData, WorkflowToolError> {
        if let Some(active) = self.store.active_workflow_id() {
            let _ = active;
            return Err(WorkflowToolError::ActiveWorkflowAlreadyExists);
        }
        let aggregate = WorkflowAggregate::new(spec, (self.id_generator)(), (self.clock)())?;
        let summary = Self::summary_data(&aggregate);
        self.record_trace(crate::domain::TraceEvent::SegmentOpened {
            workflow_id: summary.workflow_id.clone(),
            node_id: aggregate.root_node_id.clone(),
            attempt: 1,
            run_id: None,
            at: (self.clock)(),
            project_dir: None,
        });
        let snapshot = aggregate.to_snapshot();
        self.store.insert(aggregate)?;
        self.store.persist_snapshot(&snapshot);
        self.store.reconcile_context();
        Ok(summary)
    }

    async fn list(
        &self,
        query: ListWorkflowsQuery,
    ) -> Result<ListWorkflowsData, WorkflowToolError> {
        let total = self.store.total(query.status);
        let matched = self.store.list(query.status);
        let offset = query.offset.min(total);
        let workflows = matched
            .into_iter()
            .skip(offset)
            .take(query.limit)
            .map(|agg| Self::summary_data(&agg.lock().expect("aggregate lock")))
            .collect();
        Ok(ListWorkflowsData {
            workflows,
            total,
            limit: query.limit,
            offset: query.offset,
        })
    }

    async fn query(
        &self,
        query: QueryWorkflowQuery,
    ) -> Result<WorkflowDetailData, WorkflowToolError> {
        let aggregate = self.store.get(&query.workflow_id)?;
        let aggregate = aggregate.lock().expect("aggregate lock");
        Ok(Self::detail_data(&aggregate, query.include_facts))
    }

    async fn update(
        &self,
        command: UpdateWorkflowCommand,
    ) -> Result<LifecycleResultData, WorkflowToolError> {
        let aggregate = self.store.get(&command.workflow_id)?;
        let mut aggregate = aggregate.lock().expect("aggregate lock");
        match command.action {
            LifecycleAction::Activate => aggregate.activate()?,
            LifecycleAction::Deactivate => aggregate.deactivate()?,
            LifecycleAction::Complete => {
                let summary = command.summary.clone().unwrap_or_default();
                let revision = command.resolved_revision.ok_or_else(|| {
                    WorkflowToolError::CompletionConditionsUnsatisfied {
                        subject: "complete requires resolved_revision from workflow_query"
                            .to_owned(),
                    }
                })?;
                aggregate.complete_revision(&summary, revision)?
            }
            LifecycleAction::Revise => {
                let objective = command.objective.clone().unwrap_or_default();
                let reason = command.summary.clone().unwrap_or_default();
                aggregate.revise_objective(
                    &objective,
                    &reason,
                    &command.evidence_refs,
                    &(self.clock)(),
                )?;
            }
            LifecycleAction::Cancel => {
                let reason = command.summary.clone().unwrap_or_default();
                aggregate.cancel(&reason)?;
                if let Some(replacement) = command.superseded_by.as_deref() {
                    aggregate.mark_superseded_by(replacement);
                }
            }
            LifecycleAction::Fail => {
                let reason = command.summary.clone().unwrap_or_default();
                aggregate.fail(&reason)?
            }
        }
        let result = LifecycleResultData {
            workflow_id: aggregate.workflow_id.clone(),
            status: aggregate.status(),
            objective_revision: aggregate.objective_revision(),
            active_mode: aggregate.active_mode(),
            pending_mode: aggregate.pending_mode(),
        };
        let snapshot = aggregate.to_snapshot();
        drop(aggregate);
        self.store.persist_snapshot(&snapshot);
        self.store.reconcile_context();
        Ok(result)
    }

    async fn node_update(
        &self,
        command: UpdateNodeCommand,
    ) -> Result<NodeUpdateResultData, WorkflowToolError> {
        let aggregate = self.store.get(&command.workflow_id)?;
        let mut aggregate = aggregate.lock().expect("aggregate lock");
        // Replanning 拒绝是真实语义（D1）；complete 的推进由 #2086 实现。
        if aggregate.active_mode() == Some(crate::domain::ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowReplanning {
                workflow_id: command.workflow_id.clone(),
            });
        }
        let node_id = command.node_id.clone();
        if command.action == crate::domain::tool_data::NodeAction::Serve {
            if !command.successors.is_empty() || !command.conclusion.trim().is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: "serve 只选择服务节点，结论和后继必须为空".to_owned(),
                });
            }
            aggregate.select_serving_node(node_id.as_str())?;
            let snapshot = aggregate.to_snapshot();
            drop(aggregate);
            self.store.persist_snapshot(&snapshot);
            return Ok(NodeUpdateResultData {
                workflow_id: command.workflow_id,
                node_id,
                node_status: NodeStatus::Active,
                activated_node_ids: Vec::new(),
                stopped_node_ids: Vec::new(),
                status: crate::domain::WorkflowStatus::Active,
                active_mode: Some(crate::domain::ActiveMode::Executing),
                replan_boundary: None,
            });
        }
        if command.action == crate::domain::tool_data::NodeAction::Redispatch {
            if !command.successors.is_empty() || !command.conclusion.trim().is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: "redispatch accepts neither conclusion nor successors".to_owned(),
                });
            }
            let previous_attempt = aggregate.node_attempt(node_id.as_str());
            let attempt = aggregate.redispatch_node(node_id.as_str())?;
            let snapshot = aggregate.to_snapshot();
            drop(aggregate);
            self.store.persist_snapshot(&snapshot);
            self.record_trace(crate::domain::TraceEvent::AttemptAbandoned {
                workflow_id: command.workflow_id.clone(),
                node_id: node_id.clone(),
                attempt: previous_attempt,
                at: (self.clock)(),
            });
            self.record_trace(crate::domain::TraceEvent::SegmentOpened {
                workflow_id: command.workflow_id.clone(),
                node_id: node_id.clone(),
                attempt,
                run_id: None,
                at: (self.clock)(),
                project_dir: None,
            });
            return Ok(NodeUpdateResultData {
                workflow_id: command.workflow_id,
                node_id,
                node_status: NodeStatus::Active,
                activated_node_ids: Vec::new(),
                stopped_node_ids: Vec::new(),
                status: crate::domain::WorkflowStatus::Active,
                active_mode: Some(crate::domain::ActiveMode::Executing),
                replan_boundary: None,
            });
        }
        let conclusion = command.conclusion.clone();
        let workflow_completion =
            command.action == crate::domain::tool_data::NodeAction::CompleteWorkflow;
        let resolved_revision = if workflow_completion {
            Some(command.resolved_revision.ok_or_else(|| {
                WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject:
                        "completion_scope=workflow requires resolved_revision from workflow_query"
                            .to_owned(),
                }
            })?)
        } else {
            None
        };
        if workflow_completion && !aggregate.simple_exit_eligible() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "workflow completion requires a minimal, never-replanned graph; complete the node and use workflow_update instead".to_owned(),
            });
        }
        if matches!(
            command.action,
            crate::domain::tool_data::NodeAction::Complete
                | crate::domain::tool_data::NodeAction::CompleteWorkflow
        ) {
            let running = self
                .completion_guard
                .as_ref()
                .map(|guard| guard.running_agent_task_ids())
                .unwrap_or_default();
            if !running.is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: format!(
                        "running Agent tasks must reach a terminal state before node/workflow completion: {}",
                        running.join(", ")
                    ),
                });
            }
        }
        // D2 显式 workflow 完成只补最小图的唯一 done 出口；node-scope complete
        // 必须由调用方提交完整 select/create 出口集合，禁止隐式补边。
        let mut successors = command.successors.clone();
        if successors.is_empty()
            && command.action == crate::domain::tool_data::NodeAction::CompleteWorkflow
            && aggregate.simple_exit_eligible()
        {
            if let Some(edge) = aggregate
                .edges
                .iter()
                .find(|edge| edge.from_node_id == node_id)
            {
                successors.push(crate::domain::tool_data::SuccessorDecision::Select {
                    node_id: edge.to_node_id.clone(),
                    reason: "explicit minimal-graph workflow completion".to_owned(),
                });
            }
        }
        aggregate.validate_supersedes(node_id.as_str(), &command.supersedes)?;
        let mut command = command;
        for evidence in aggregate
            .node_evidence(node_id.as_str())
            .unwrap_or_default()
        {
            if !command.evidence_refs.contains(&evidence) {
                command.evidence_refs.push(evidence);
            }
        }
        let outcome = aggregate.advance_node(
            node_id.as_str(),
            command.action,
            command.conclusion,
            command.evidence_refs.clone(),
            successors,
        )?;
        if outcome.node_status == NodeStatus::Completed {
            aggregate.record_supersedes(node_id.as_str(), command.supersedes);
            aggregate.set_completion_time(node_id.as_str(), &(self.clock)());
        }
        // D2 简单出口：最小图且未分裂时，完成 plan 节点即原子完成整个 Workflow。
        // 一次领域提交内完成，不要求第二次显式 complete。
        if workflow_completion && outcome.node_status == NodeStatus::Completed {
            debug_assert!(aggregate.simple_exit_eligible());
            let summary = if conclusion.trim().is_empty() {
                format!("{node_id} completed")
            } else {
                conclusion
            };
            aggregate
                .complete_via_simple_exit(&summary, resolved_revision.expect("required above"))?;
        }
        let replan_boundary = if outcome.node_status == NodeStatus::Failed {
            Some(crate::domain::tool_data::ReplanBoundary {
                trigger_node_id: node_id.clone(),
                stopped_node_ids: outcome.stopped_node_ids.clone(),
                frozen_fact_refs: command.evidence_refs,
            })
        } else {
            None
        };
        let result = NodeUpdateResultData {
            workflow_id: aggregate.workflow_id.clone(),
            node_id,
            node_status: outcome.node_status,
            status: aggregate.status(),
            active_mode: aggregate.active_mode(),
            activated_node_ids: outcome.activated_node_ids,
            stopped_node_ids: outcome.stopped_node_ids,
            replan_boundary,
        };
        let snapshot = aggregate.to_snapshot();
        let workflow_id = aggregate.workflow_id.clone();
        drop(aggregate);
        self.store.persist_snapshot(&snapshot);
        self.store.reconcile_context();
        // 轨迹索引（#2160 §15.9）：节点收口写 AttemptClosed（attempt 由聚合提供）。
        let attempt = snapshot
            .node_entries
            .iter()
            .find(|entry| entry.node_id == result.node_id)
            .map(|entry| entry.attempt)
            .unwrap_or(1);
        let workflow_id_for_trace = workflow_id.clone();
        let trace_state = match result.node_status {
            NodeStatus::Completed => Some(crate::domain::AttemptState::Completed),
            NodeStatus::Failed => Some(crate::domain::AttemptState::Failed),
            _ => None,
        };
        for activated in &result.activated_node_ids {
            let attempt = snapshot
                .node_entries
                .iter()
                .find(|entry| &entry.node_id == activated)
                .map(|entry| entry.attempt)
                .unwrap_or(1);
            self.record_trace(crate::domain::TraceEvent::SegmentOpened {
                workflow_id: workflow_id_for_trace.clone(),
                node_id: activated.clone(),
                attempt,
                run_id: None,
                at: (self.clock)(),
                project_dir: None,
            });
        }
        if let Some(entry) = snapshot
            .node_entries
            .iter()
            .find(|entry| entry.node_id == result.node_id)
        {
            let context = snapshot.node_context.get(result.node_id.as_str());
            for span in context
                .into_iter()
                .flat_map(|state| state.main_spans.iter())
            {
                self.record_trace(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: workflow_id_for_trace.clone(),
                    node_id: result.node_id.clone(),
                    attempt,
                    span: span.clone(),
                });
            }
            for evidence in &entry.evidence_refs {
                self.record_trace(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: workflow_id_for_trace.clone(),
                    node_id: result.node_id.clone(),
                    attempt,
                    span: crate::domain::StepSpan {
                        session_id: evidence.locator.session_id.to_string(),
                        run_id: evidence.locator.run_id.to_string(),
                        step_id: evidence.locator.step_id.to_string(),
                        message_count: None,
                    },
                });
                if evidence.kind == crate::domain::tool_data::EvidenceKind::SubAgentOutput {
                    self.record_trace(crate::domain::TraceEvent::SubRunBound {
                        workflow_id: workflow_id_for_trace.clone(),
                        node_id: result.node_id.clone(),
                        attempt,
                        sub_run_id: evidence.locator.session_id.to_string(),
                    });
                }
            }
        }
        if let Some(state) = trace_state {
            self.record_trace(crate::domain::TraceEvent::AttemptClosed {
                workflow_id: workflow_id_for_trace.clone(),
                node_id: result.node_id.clone(),
                attempt,
                state,
                at: (self.clock)(),
                conclusion: result
                    .node_status
                    .eq(&NodeStatus::Completed)
                    .then(|| snapshot_node_conclusion(&snapshot, &result.node_id))
                    .flatten(),
                artifact_paths: Vec::new(),
            });
        }
        Ok(result)
    }

    async fn replan(
        &self,
        command: ReplanWorkflowCommand,
    ) -> Result<ReplanResultData, WorkflowToolError> {
        let aggregate = self.store.get(&command.workflow_id)?;
        let mut aggregate = aggregate.lock().expect("aggregate lock");
        let result = aggregate.replan(command);
        let snapshot = result.as_ref().ok().map(|_| aggregate.to_snapshot());
        drop(aggregate);
        if snapshot.is_some() {
            self.store.reconcile_context();
        }
        if let Some(snapshot) = snapshot {
            self.store.persist_snapshot(&snapshot);
        }
        result
    }
}
