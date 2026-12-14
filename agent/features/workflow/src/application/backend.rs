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
use crate::ports::{WorkflowStateProbe, WorkflowToolBackend};

/// 内存 backend：id 与时间戳由注入的生成器提供（测试可固定序列）。
pub struct InMemoryWorkflowBackend {
    store: Arc<InMemoryWorkflowStore>,
    id_generator: Box<dyn Fn() -> String + Send + Sync>,
    clock: Box<dyn Fn() -> String + Send + Sync>,
    /// 执行轨迹索引（#2160 §15.9）；写入 fail-open，缺失时零开销。
    trace: Option<Arc<dyn crate::ports::WorkflowTracePort>>,
    /// workflow 级完成的在途 Agent 防线；未装配时由 tests / 非生产装配显式承担。
    completion_guard: Option<Arc<dyn crate::ports::WorkflowCompletionGuard>>,
    /// 当前项目稳定标识；轨迹写入与检索按项目隔离。
    project_dir: Option<String>,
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
            project_dir: None,
        }
    }

    /// 绑定当前项目目录，轨迹事件写入该稳定标识用于跨项目隔离。
    pub fn with_project_dir(mut self, project_dir: impl Into<String>) -> Self {
        self.project_dir = Some(project_dir.into());
        self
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
    /// 测试访问底层 store（生产不暴露）。
    #[cfg(test)]
    pub(crate) fn store(&self) -> &Arc<InMemoryWorkflowStore> {
        &self.store
    }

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

    /// 从实体快照重建某 workflow 的轨迹索引（索引删除 / 损坏后的恢复入口）。
    pub fn rebuild_trace(&self, workflow_id: &str) -> Result<(), WorkflowToolError> {
        let trace = self
            .trace
            .as_ref()
            .ok_or_else(|| WorkflowToolError::PersistenceFailed {
                subject: "trace store is not wired".to_owned(),
            })?;
        let aggregate =
            self.store
                .get(workflow_id)
                .map_err(|error| WorkflowToolError::WorkflowNotVisible {
                    workflow_id: format!("{workflow_id}: {error}"),
                })?;
        let snapshot = aggregate.lock().expect("aggregate lock").to_snapshot();
        let events = trace_events_from_snapshot(&snapshot, self.project_dir.as_deref());
        trace
            .replace(workflow_id, &events)
            .map_err(|error| WorkflowToolError::PersistenceFailed {
                subject: format!("trace rebuild failed: {error}"),
            })
    }

    fn persist_snapshot(
        &self,
        snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<(), WorkflowToolError> {
        self.store.persist_snapshot(snapshot).map_err(|error| {
            WorkflowToolError::PersistenceFailed {
                subject: error.to_string(),
            }
        })
    }

    fn ensure_writable(&self) -> Result<(), WorkflowToolError> {
        if self.store.recovery_pending() {
            return Err(WorkflowToolError::PersistenceFailed {
                subject: "supersede recovery pending; run recovery before writing".to_owned(),
            });
        }
        Ok(())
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
            supersedes: aggregate.supersedes().map(str::to_owned),
            inherited_objective: aggregate.inherited_objective().cloned(),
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
        self.create_superseding(spec, None).await
    }

    async fn create_superseding(
        &self,
        mut spec: CreateWorkflowSpec,
        supersedes_workflow_id: Option<String>,
    ) -> Result<WorkflowSummaryData, WorkflowToolError> {
        let _commit = self.store.commit_guard();
        self.ensure_writable()?;
        if supersedes_workflow_id.is_none() && self.store.active_workflow_id().is_some() {
            return Err(WorkflowToolError::ActiveWorkflowAlreadyExists);
        }

        let mut replaced = None;
        if let Some(old_id) = supersedes_workflow_id.as_deref() {
            let old = self.store.get(old_id)?;
            let (snapshot_before, objective, revision) = {
                let old = old.lock().expect("aggregate lock");
                if old.status() != crate::domain::WorkflowStatus::Active
                    || old.active_mode() != Some(crate::domain::ActiveMode::Replanning)
                {
                    return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                        subject: format!(
                            "supersede requires old workflow Active(Replanning), got {:?}/{:?}",
                            old.status(),
                            old.active_mode()
                        ),
                    });
                }
                if !old.has_failed_node() {
                    return Err(WorkflowToolError::SupersedeWithoutEvidence {
                        workflow_id: old_id.to_owned(),
                    });
                }
                let rejoin_targets = old.legal_rejoin_targets();
                if !rejoin_targets.is_empty() {
                    return Err(WorkflowToolError::SupersedeBlockedByRejoin {
                        workflow_id: old_id.to_owned(),
                        rejoin_targets,
                    });
                }
                let (objective, revision) = old.current_objective();
                (old.to_snapshot(), objective.to_owned(), revision)
            };
            // 锁外读取链深，避免 workflows -> aggregate 与当前 aggregate 锁重入死锁。
            let depth = self.store.supersede_depth(old_id);
            if depth >= 3 {
                return Err(WorkflowToolError::SupersedeChainTooLong {
                    workflow_id: old_id.to_owned(),
                    depth: depth + 1,
                });
            }
            spec.objective = objective.clone();
            replaced = Some((old, snapshot_before, objective, revision));
        }

        let new_id = (self.id_generator)();
        let mut aggregate = WorkflowAggregate::new(spec, new_id.clone(), (self.clock)())?;
        if let Some((_, _, objective, revision)) = replaced.as_ref() {
            let old_id = supersedes_workflow_id
                .clone()
                .expect("replaced workflow present");
            aggregate.set_supersedes(
                Some(old_id.clone()),
                Some(crate::domain::InheritedObjective {
                    from_workflow_id: old_id,
                    revision: *revision,
                }),
            );
            let _ = objective;
        }
        let root_id = aggregate.root_node_id.clone();
        aggregate.set_attempt_opened_at(root_id.as_str(), 1, &(self.clock)());
        let summary = Self::summary_data(&aggregate);
        let new_snapshot = aggregate.snapshot_for_commit();

        let mut old_candidate =
            if let Some((_, snapshot_before, _, _)) = replaced.as_ref() {
                let mut candidate = WorkflowAggregate::from_snapshot(snapshot_before.clone())
                    .map_err(|error| WorkflowToolError::PersistenceFailed {
                        subject: error.to_string(),
                    })?;
                candidate.supersede(&format!("superseded by {new_id}"), new_id.as_str())?;
                Some(candidate)
            } else {
                None
            };
        let old_snapshot = old_candidate
            .as_mut()
            .map(|candidate| candidate.snapshot_for_commit());

        if let Some(old_snapshot) = old_snapshot {
            if let Err(error) = self.store.persist_superseding(&old_snapshot, &new_snapshot) {
                if self.store.has_pending_supersede() {
                    self.store.mark_recovery_required();
                }
                return Err(WorkflowToolError::PersistenceFailed {
                    subject: error.to_string(),
                });
            }
            self.store.publish_superseded(
                old_candidate.take().expect("old candidate present"),
                aggregate,
            );
        } else {
            self.persist_snapshot(&new_snapshot)?;
            self.store.publish_created(aggregate, new_snapshot.revision);
        }
        self.record_trace(crate::domain::TraceEvent::SegmentOpened {
            workflow_id: summary.workflow_id.clone(),
            node_id: root_id,
            attempt: 1,
            run_id: None,
            at: (self.clock)(),
            project_dir: self.project_dir.clone(),
        });
        self.store.reconcile_context();
        if let Some(old_id) = supersedes_workflow_id {
            log::info!(
                target: crate::LOG_TARGET,
                "workflow_superseded old_workflow_id={} new_workflow_id={} depth={}",
                old_id,
                summary.workflow_id,
                self.store.supersede_depth(&summary.workflow_id)
            );
        }
        Ok(summary)
    }

    fn trace_overview_access(&self, workflow_id: &str) -> crate::ports::TraceOverviewAccess {
        if let Ok(aggregate) = self.store.get(workflow_id) {
            let aggregate = aggregate.lock().expect("aggregate lock");
            return crate::ports::TraceOverviewAccess::Visible {
                expects_trace: aggregate.has_execution_history(),
            };
        }
        // RRR4：只读轨迹概览按项目范围查找其他 Session 的同项目 Workflow；
        // 写操作仍只认当前 Session store。
        let Some(project_dir) = self.project_dir.as_deref() else {
            return crate::ports::TraceOverviewAccess::NotFound;
        };
        match self.store.project_workflows(project_dir) {
            Ok(snapshots) => {
                let Some(snapshot) = snapshots
                    .into_iter()
                    .find(|snapshot| snapshot.workflow_id == workflow_id)
                else {
                    return crate::ports::TraceOverviewAccess::NotFound;
                };
                match WorkflowAggregate::from_snapshot(snapshot) {
                    Ok(aggregate) => crate::ports::TraceOverviewAccess::Visible {
                        expects_trace: aggregate.has_execution_history(),
                    },
                    Err(_) => crate::ports::TraceOverviewAccess::Unavailable,
                }
            }
            Err(_) => crate::ports::TraceOverviewAccess::Unavailable,
        }
    }

    fn active_workflow_id(&self) -> Option<String> {
        self.store.active_workflow_id()
    }

    fn serving_node_id(&self, workflow_id: &str) -> Option<String> {
        self.store
            .serving_node()
            .filter(|binding| binding.workflow_id == workflow_id)
            .map(|binding| binding.node_id.to_string())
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
        let _commit = self.store.commit_guard();
        self.ensure_writable()?;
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
        let snapshot = aggregate.snapshot_for_commit();
        drop(aggregate);
        self.persist_snapshot(&snapshot)?;
        self.store.reconcile_context();
        Ok(result)
    }

    async fn node_update(
        &self,
        command: UpdateNodeCommand,
    ) -> Result<NodeUpdateResultData, WorkflowToolError> {
        let _commit = self.store.commit_guard();
        self.ensure_writable()?;
        let aggregate = self.store.get(&command.workflow_id)?;
        let mut aggregate = aggregate.lock().expect("aggregate lock");
        // Replanning 拒绝是真实语义（D1）；complete 的推进由 #2086 实现。
        if aggregate.active_mode() == Some(crate::domain::ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowReplanning {
                workflow_id: command.workflow_id.clone(),
            });
        }
        if command.action == crate::domain::tool_data::NodeAction::Complete {
            if aggregate.is_complete_node(&command.node_id) {
                if !command.successors.is_empty() {
                    return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                        subject: "CompleteNode completion forbids successors".to_owned(),
                    });
                }
            } else if command.successors.is_empty() {
                let subject = if aggregate.simple_exit_eligible() {
                    "minimal plan→done graph with the whole goal delivered must use completion_scope=workflow (resolved_revision from workflow_query) in ONE call; node-scope complete requires an explicit successor set"
                } else {
                    "completion_scope=node requires the complete successors exit set; use select/create"
                };
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: subject.to_owned(),
                });
            }
        }
        let node_id = command.node_id.clone();
        let conclusion_required = matches!(
            command.action,
            crate::domain::tool_data::NodeAction::Complete
                | crate::domain::tool_data::NodeAction::CompleteWorkflow
        ) && aggregate.node_draft(node_id.as_str()).is_none()
            || command.action == crate::domain::tool_data::NodeAction::Fail;
        if conclusion_required && command.conclusion.trim().is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "complete requires non-empty conclusion or written draft; fail requires non-empty conclusion".to_owned(),
            });
        }
        if command.action == crate::domain::tool_data::NodeAction::Serve {
            if !command.successors.is_empty() || !command.conclusion.trim().is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: "serve 只选择服务节点，结论和后继必须为空".to_owned(),
                });
            }
            aggregate.select_serving_node(node_id.as_str())?;
            let snapshot = aggregate.snapshot_for_commit();
            drop(aggregate);
            self.persist_snapshot(&snapshot)?;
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
            let abandoned_evidence = aggregate
                .node_evidence(node_id.as_str())
                .unwrap_or_default();
            let abandoned_spans = aggregate.archived_main_spans(node_id.as_str(), previous_attempt);
            let attempt = aggregate.redispatch_node(node_id.as_str())?;
            aggregate.set_attempt_opened_at(node_id.as_str(), attempt, &(self.clock)());
            aggregate.clear_node_evidence(node_id.as_str());
            let snapshot = aggregate.snapshot_for_commit();
            drop(aggregate);
            self.persist_snapshot(&snapshot)?;
            // 旧 attempt 的 main span 与证据先归档到旧 attempt 轨迹，再从当前
            // 节点移除，防止重派后的新 attempt 继承 A 的步骤与 SubRun。
            for (attempt, span) in abandoned_spans {
                self.record_trace(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: command.workflow_id.clone(),
                    node_id: node_id.clone(),
                    attempt,
                    span,
                });
            }
            for evidence in abandoned_evidence {
                self.record_trace(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: command.workflow_id.clone(),
                    node_id: node_id.clone(),
                    attempt: previous_attempt,
                    span: crate::domain::StepSpan {
                        session_id: evidence.locator.session_id.to_string(),
                        run_id: evidence.locator.run_id.to_string(),
                        step_id: evidence.locator.step_id.to_string(),
                        message_count: None,
                    },
                });
                if evidence.kind == crate::domain::tool_data::EvidenceKind::SubAgentOutput {
                    self.record_trace(crate::domain::TraceEvent::SubRunBound {
                        workflow_id: command.workflow_id.clone(),
                        node_id: node_id.clone(),
                        attempt: previous_attempt,
                        sub_run_id: evidence.locator.session_id.to_string(),
                    });
                }
            }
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
                project_dir: self.project_dir.clone(),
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
        if workflow_completion && !command.successors.is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "completion_scope=workflow accepts no successors".to_owned(),
            });
        }
        // 版本校验必须先于任何节点推进：stale 请求不得先改 plan/done 再报错。
        if let Some(revision) = resolved_revision {
            aggregate.validate_resolved_revision(revision)?;
        }
        if matches!(
            command.action,
            crate::domain::tool_data::NodeAction::Complete
                | crate::domain::tool_data::NodeAction::CompleteWorkflow
        ) {
            let running_attempts = aggregate.running_attempt_ids(node_id.as_str());
            if !running_attempts.is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: format!(
                        "node {node_id} still has running attempt(s): {}",
                        running_attempts
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                });
            }
        }
        if command.action == crate::domain::tool_data::NodeAction::CompleteWorkflow {
            let running = self
                .completion_guard
                .as_ref()
                .map(|guard| guard.running_agent_task_ids())
                .unwrap_or_default();
            if !running.is_empty() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: format!(
                        "running Agent tasks must reach a terminal state before workflow completion: {}",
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
            if !aggregate.simple_exit_eligible() {
                return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: "workflow completion requires a minimal, never-replanned graph"
                        .to_owned(),
                });
            }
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
        for activated in &result.activated_node_ids {
            let attempt = aggregate.node_attempt(activated.as_str());
            aggregate.set_attempt_opened_at(activated.as_str(), attempt, &(self.clock)());
        }
        let snapshot = aggregate.snapshot_for_commit();
        let workflow_id = aggregate.workflow_id.clone();
        drop(aggregate);
        self.persist_snapshot(&snapshot)?;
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
                project_dir: self.project_dir.clone(),
            });
        }
        if let Some(entry) = snapshot
            .node_entries
            .iter()
            .find(|entry| entry.node_id == result.node_id)
        {
            let context = snapshot.node_context.get(result.node_id.as_str());
            let spans = entry
                .attempts
                .get(&attempt)
                .map(|record| record.main_spans.clone())
                .unwrap_or_else(|| {
                    context
                        .map(|state| {
                            if state.main_spans_by_attempt.is_empty() {
                                state.main_spans.clone()
                            } else {
                                state
                                    .main_spans_by_attempt
                                    .get(&attempt)
                                    .cloned()
                                    .unwrap_or_default()
                            }
                        })
                        .unwrap_or_default()
                });
            for span in spans {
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
        let _commit = self.store.commit_guard();
        self.ensure_writable()?;
        let aggregate = self.store.get(&command.workflow_id)?;
        let mut aggregate = aggregate.lock().expect("aggregate lock");
        let result = aggregate.replan(command);
        if let Ok(outcome) = &result {
            for node_id in &outcome.activated_node_ids {
                let attempt = aggregate.node_attempt(node_id.as_str());
                aggregate.set_attempt_opened_at(node_id.as_str(), attempt, &(self.clock)());
            }
        }
        let snapshot = result
            .as_ref()
            .ok()
            .map(|_| aggregate.snapshot_for_commit());
        drop(aggregate);
        if snapshot.is_some() {
            self.store.reconcile_context();
        }
        if let Some(snapshot) = snapshot {
            self.persist_snapshot(&snapshot)?;
            if let Ok(result) = &result {
                for node_id in &result.activated_node_ids {
                    let attempt = snapshot
                        .node_entries
                        .iter()
                        .find(|entry| &entry.node_id == node_id)
                        .map(|entry| entry.attempt)
                        .unwrap_or(1);
                    self.record_trace(crate::domain::TraceEvent::SegmentOpened {
                        workflow_id: snapshot.workflow_id.clone(),
                        node_id: node_id.clone(),
                        attempt,
                        run_id: None,
                        at: (self.clock)(),
                        project_dir: self.project_dir.clone(),
                    });
                }
            }
        }
        result
    }
}

/// 由实体快照重建轨迹事件集（索引可删除后恢复）。
fn trace_events_from_snapshot(
    snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    project_dir: Option<&str>,
) -> Vec<crate::domain::TraceEvent> {
    let mut events = Vec::new();
    for entry in &snapshot.node_entries {
        let context = snapshot.node_context.get(entry.node_id.as_str());
        let mut attempts = std::collections::BTreeSet::new();
        attempts.extend(entry.attempts.keys().copied());
        if let Some(state) = context {
            attempts.extend(state.main_spans_by_attempt.keys().copied());
            attempts.extend(state.attempt_evidence.keys().copied());
            attempts.extend(state.abandoned_attempts.iter().copied());
        }
        let has_current_history = context
            .map(|state| !state.main_spans.is_empty())
            .unwrap_or(false)
            || !entry.evidence_refs.is_empty();
        // Pending / Stopped 且从未激活的节点不得伪造 attempt。
        if matches!(
            entry.status,
            crate::domain::NodeStatus::Active
                | crate::domain::NodeStatus::Completed
                | crate::domain::NodeStatus::Failed
        ) || has_current_history
        {
            attempts.insert(entry.attempt);
        }
        for attempt in attempts {
            let is_current = attempt == entry.attempt;
            let closed_at = context
                .map(|state| state.completed_at.clone())
                .filter(|at| !at.is_empty())
                .unwrap_or_else(|| snapshot.updated_at.clone());
            events.push(crate::domain::TraceEvent::SegmentOpened {
                workflow_id: snapshot.workflow_id.clone(),
                node_id: entry.node_id.clone(),
                attempt,
                run_id: None,
                at: context
                    .and_then(|state| state.attempt_opened_at.get(&attempt).cloned())
                    .unwrap_or_else(|| closed_at.clone()),
                project_dir: project_dir.map(str::to_owned),
            });
            let record = entry.attempts.get(&attempt);
            let spans = record
                .map(|record| record.main_spans.clone())
                .unwrap_or_else(|| {
                    context
                        .map(|state| {
                            if state.main_spans_by_attempt.is_empty() && is_current {
                                state.main_spans.clone()
                            } else {
                                state
                                    .main_spans_by_attempt
                                    .get(&attempt)
                                    .cloned()
                                    .unwrap_or_default()
                            }
                        })
                        .unwrap_or_default()
                });
            for span in spans {
                events.push(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: snapshot.workflow_id.clone(),
                    node_id: entry.node_id.clone(),
                    attempt,
                    span,
                });
            }
            let evidence = record
                .map(|record| record.evidence_refs.clone())
                .unwrap_or_else(|| {
                    if is_current {
                        entry.evidence_refs.clone()
                    } else {
                        context
                            .and_then(|state| state.attempt_evidence.get(&attempt).cloned())
                            .unwrap_or_default()
                    }
                });
            for evidence in evidence {
                events.push(crate::domain::TraceEvent::SpanAdded {
                    workflow_id: snapshot.workflow_id.clone(),
                    node_id: entry.node_id.clone(),
                    attempt,
                    span: crate::domain::StepSpan {
                        session_id: evidence.locator.session_id.to_string(),
                        run_id: evidence.locator.run_id.to_string(),
                        step_id: evidence.locator.step_id.to_string(),
                        message_count: None,
                    },
                });
                if evidence.kind == crate::domain::tool_data::EvidenceKind::SubAgentOutput {
                    events.push(crate::domain::TraceEvent::SubRunBound {
                        workflow_id: snapshot.workflow_id.clone(),
                        node_id: entry.node_id.clone(),
                        attempt,
                        sub_run_id: evidence.locator.session_id.to_string(),
                    });
                }
            }
            let abandoned = record
                .map(|record| record.state == crate::domain::AttemptExecutionState::Abandoned)
                .unwrap_or_else(|| {
                    !is_current
                        && context
                            .map(|state| state.abandoned_attempts.contains(&attempt))
                            .unwrap_or(false)
                });
            let state = if abandoned {
                Some(crate::domain::AttemptState::Abandoned)
            } else if is_current {
                match entry.status {
                    crate::domain::NodeStatus::Completed => {
                        Some(crate::domain::AttemptState::Completed)
                    }
                    crate::domain::NodeStatus::Failed => Some(crate::domain::AttemptState::Failed),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(state) = state {
                events.push(crate::domain::TraceEvent::AttemptClosed {
                    workflow_id: snapshot.workflow_id.clone(),
                    node_id: entry.node_id.clone(),
                    attempt,
                    state,
                    at: closed_at.clone(),
                    conclusion: is_current.then(|| entry.conclusion.clone()).flatten(),
                    artifact_paths: Vec::new(),
                });
            }
        }
    }
    events
}
