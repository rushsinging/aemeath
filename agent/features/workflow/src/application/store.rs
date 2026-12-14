//! Session 级内存存储：至多一个 Active Workflow（#2085；持久化由 #2083 承接）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::aggregate::WorkflowAggregate;
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{SessionWorkflowContext, SessionWorkflowMode, WorkflowStatus};

/// Session 工作表：id → 聚合 + Session 级协调上下文（#2160 D1 / Selecting）。
#[derive(Default)]
pub struct InMemoryWorkflowStore {
    workflows: Mutex<HashMap<String, Arc<Mutex<WorkflowAggregate>>>>,
    context: Mutex<SessionWorkflowContext>,
    persistence: Option<(String, Arc<dyn crate::ports::WorkflowPersistence>)>,
    /// 串行化「生成候选快照 → 持久化提交」；防止并行派发倒序落盘。
    commit_lock: Mutex<()>,
    /// RRR F2：存在未恢复 supersede intent 时阻塞写操作，恢复后清除。
    recovery_pending: std::sync::atomic::AtomicBool,
    /// RRR F3：初始索引/实体加载失败时禁止任何覆盖写回。
    load_failed: std::sync::atomic::AtomicBool,
}

impl InMemoryWorkflowStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注入持久层并加载 Session 索引内全部聚合（resume；#2083）。
    pub fn with_persistence(
        persistence: Arc<dyn crate::ports::WorkflowPersistence>,
        session_id: impl Into<String>,
    ) -> Self {
        Self::build_with_persistence(persistence, session_id, false)
            .expect("lenient persistence construction never errors")
    }

    /// RRR F3：严格构造——已有 Session 索引/实体加载失败会向装配层传播。
    pub fn try_with_persistence(
        persistence: Arc<dyn crate::ports::WorkflowPersistence>,
        session_id: impl Into<String>,
    ) -> Result<Self, crate::ports::PersistenceError> {
        Self::build_with_persistence(persistence, session_id, true)
    }

    fn build_with_persistence(
        persistence: Arc<dyn crate::ports::WorkflowPersistence>,
        session_id: impl Into<String>,
        strict: bool,
    ) -> Result<Self, crate::ports::PersistenceError> {
        let session_id = session_id.into();
        let first_context = persistence.load_context(&session_id);
        let snapshots = persistence.load_all(&session_id);
        let mut load_failed = false;
        let context = match first_context {
            Ok(context) => context,
            Err(first_error) => {
                if snapshots.is_ok() {
                    match persistence.load_context(&session_id) {
                        Ok(context) => context,
                        Err(error) if strict => return Err(error),
                        Err(error) => {
                            load_failed = true;
                            log::warn!(
                                target: crate::LOG_TARGET,
                                "workflow_context_load_failed session_id={session_id} error={error}"
                            );
                            SessionWorkflowContext::new(session_id.clone())
                        }
                    }
                } else if strict {
                    return Err(first_error);
                } else {
                    load_failed = true;
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "workflow_context_load_failed session_id={session_id} error={first_error}"
                    );
                    SessionWorkflowContext::new(session_id.clone())
                }
            }
        };
        let snapshots = match snapshots {
            Ok(snapshots) => snapshots,
            Err(error) if strict => return Err(error),
            Err(error) => {
                load_failed = true;
                log::warn!(
                    target: crate::LOG_TARGET,
                    "workflow_snapshots_load_failed session_id={session_id} error={error}"
                );
                Vec::new()
            }
        };
        let store = Self {
            workflows: Mutex::new(HashMap::new()),
            context: Mutex::new(context),
            persistence: Some((session_id.clone(), persistence.clone())),
            commit_lock: Mutex::new(()),
            recovery_pending: std::sync::atomic::AtomicBool::new(false),
            load_failed: std::sync::atomic::AtomicBool::new(load_failed),
        };
        let mut recovered = Vec::new();
        if let Ok(mut workflows) = store.workflows.lock() {
            for snapshot in snapshots {
                if let Ok(mut aggregate) = WorkflowAggregate::from_snapshot(snapshot) {
                    let id = aggregate.workflow_id.clone();
                    if !aggregate.recover_interrupted_attempts().is_empty() {
                        recovered.push(aggregate.snapshot_for_commit());
                    }
                    workflows.insert(id, Arc::new(Mutex::new(aggregate)));
                }
            }
        }
        for snapshot in recovered {
            store.persist_recovered(&snapshot);
        }
        Ok(store)
    }

    fn load_failed(&self) -> bool {
        self.load_failed.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn persist_recovered(&self, snapshot: &crate::domain::snapshot::WorkflowSnapshotData) {
        let Some((session_id, persistence)) = &self.persistence else {
            return;
        };
        match persistence.save(session_id, snapshot) {
            Ok(()) => {
                if let Ok(mut context) = self.context.lock() {
                    context.set_workflow_revision(&snapshot.workflow_id, snapshot.revision);
                }
            }
            Err(error) => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "workflow_recovery_persist_failed id={} error={error}",
                    snapshot.workflow_id
                );
                if let Ok(aggregate) = self.get(&snapshot.workflow_id) {
                    aggregate
                        .lock()
                        .expect("aggregate lock")
                        .reset_state_revision(snapshot.revision.saturating_sub(1));
                }
            }
        }
    }

    /// RRR F3：只有成功加载的会话才允许登记项目字段；写入交给索引锁内合并，
    /// 加载失败时绝不写回空 context。已有 project_dir 冲突时不改变可见范围。
    pub fn with_project_dir(self, project_dir: impl Into<String>) -> Self {
        let project_dir = project_dir.into();
        if self.load_failed() {
            log::warn!(
                target: crate::LOG_TARGET,
                "workflow_project_dir_skipped session_load_failed project_dir={project_dir}"
            );
            return self;
        }
        if let Some((session_id, persistence)) = &self.persistence {
            if let Err(error) = persistence.set_project_dir(session_id, &project_dir) {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "workflow_project_dir_persist_failed session_id={session_id} error={error}"
                );
                return self;
            }
        }
        if let Ok(mut context) = self.context.lock() {
            context.set_project_dir(project_dir);
        }
        self
    }

    pub(crate) fn project_workflow(
        &self,
        project_dir: &str,
        workflow_id: &str,
    ) -> Result<Option<crate::domain::snapshot::WorkflowSnapshotData>, crate::ports::PersistenceError>
    {
        let Some((_, persistence)) = &self.persistence else {
            return Ok(None);
        };
        persistence.load_project_workflow(project_dir, workflow_id)
    }

    pub fn recovery_pending(&self) -> bool {
        self.recovery_pending
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn mark_recovery_pending(&self) {
        self.recovery_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// RRR F2：恢复未决 supersede intent，并重新加载内存状态；成功后解除写阻塞。
    pub fn recover_supersessions(&self) -> Result<(), crate::ports::PersistenceError> {
        let Some((session_id, persistence)) = &self.persistence else {
            self.recovery_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
            return Ok(());
        };
        persistence.recover_supersessions(session_id)?;
        let snapshots = persistence.load_all(session_id)?;
        let context = persistence.load_context(session_id)?;
        let mut workflows = self.workflows.lock().expect("store lock");
        workflows.clear();
        for snapshot in snapshots {
            let aggregate = WorkflowAggregate::from_snapshot(snapshot)?;
            workflows.insert(
                aggregate.workflow_id.clone(),
                Arc::new(Mutex::new(aggregate)),
            );
        }
        drop(workflows);
        if let Ok(mut current) = self.context.lock() {
            *current = context;
        }
        self.recovery_pending
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// 持久化成功后发布新图。
    pub fn publish_created(&self, aggregate: WorkflowAggregate, revision: u64) {
        let id = aggregate.workflow_id.clone();
        let status = aggregate.status();
        let mut workflows = self.workflows.lock().expect("store lock");
        workflows.insert(id.clone(), Arc::new(Mutex::new(aggregate)));
        drop(workflows);
        if let Ok(mut context) = self.context.lock() {
            context.register_with_revision(id, status, revision);
        }
    }

    /// 持久化成功后原子替换旧图并发布新图（同一内存锁内）。
    pub fn publish_superseded(&self, old: WorkflowAggregate, new: WorkflowAggregate) {
        let old_id = old.workflow_id.clone();
        let old_status = old.status();
        let old_revision = old.to_snapshot().revision;
        let new_id = new.workflow_id.clone();
        let new_status = new.status();
        let new_revision = new.to_snapshot().revision;
        let mut workflows = self.workflows.lock().expect("store lock");
        workflows.insert(old_id.clone(), Arc::new(Mutex::new(old)));
        workflows.insert(new_id.clone(), Arc::new(Mutex::new(new)));
        drop(workflows);
        if let Ok(mut context) = self.context.lock() {
            context.register_with_revision(old_id, old_status, old_revision);
            context.register_with_revision(new_id, new_status, new_revision);
        }
    }

    pub fn has_pending_supersede(&self) -> bool {
        let Some((session_id, persistence)) = &self.persistence else {
            return false;
        };
        persistence
            .has_pending_supersede(session_id)
            .unwrap_or(true)
    }

    pub fn mark_recovery_required(&self) {
        self.mark_recovery_pending();
    }

    pub fn supports_supersede_transaction(&self) -> bool {
        self.persistence
            .as_ref()
            .is_some_and(|(_, persistence)| persistence.supports_supersede_transaction())
    }

    /// 串行化一次状态变更从读取到落盘的全过程。
    pub(crate) fn commit_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.commit_lock.lock().expect("workflow commit lock")
    }

    /// write-through 单个聚合快照（backend 成功路径调用）。
    ///
    /// 接收已构造的快照而非 workflow_id：调用方通常已持有 aggregate
    /// mutex，内部再次加锁会自死锁（std Mutex 非重入）。
    pub fn persist_snapshot(
        &self,
        snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<(), crate::ports::PersistenceError> {
        if self.load_failed() {
            return Err(crate::ports::PersistenceError::Io(
                "session workflow index load failed; refusing overwrite".to_owned(),
            ));
        }
        if self.recovery_pending() {
            return Err(crate::ports::PersistenceError::Conflict(
                "supersede recovery pending; run recovery before writing".to_owned(),
            ));
        }
        let Some((session_id, persistence)) = &self.persistence else {
            return Ok(());
        };
        let previous = persistence.load_one(session_id, &snapshot.workflow_id)?;
        let expected = previous
            .as_ref()
            .map(|previous| previous.revision.saturating_add(1))
            .unwrap_or(1);
        if snapshot.revision != expected {
            return Err(crate::ports::PersistenceError::Conflict(format!(
                "workflow {} commit revision {} rejected; expected {}",
                snapshot.workflow_id, snapshot.revision, expected
            )));
        }
        persistence.save(session_id, snapshot).map_err(|error| {
            log::error!(
                target: crate::LOG_TARGET,
                "workflow_persist_failed id={} error={error}",
                snapshot.workflow_id
            );
            // 落盘失败时把内存聚合回滚到磁盘上的最后成功版本，避免返回错误后
            // 内存已推进、重试却命中 NodeNotActive 等假状态。
            self.rollback_to_persisted(session_id, persistence.as_ref(), &snapshot.workflow_id);
            error
        })?;
        if let Ok(mut context) = self.context.lock() {
            context.set_workflow_revision(&snapshot.workflow_id, snapshot.revision);
        }
        Ok(())
    }

    /// RR1：一次提交旧图取消 + 新图创建；文件实现用 intent 日志保证可恢复。
    pub fn persist_superseding(
        &self,
        old_snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
        new_snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<(), crate::ports::PersistenceError> {
        if self.load_failed() {
            return Err(crate::ports::PersistenceError::Io(
                "session workflow index load failed; refusing overwrite".to_owned(),
            ));
        }
        if self.recovery_pending() {
            return Err(crate::ports::PersistenceError::Conflict(
                "supersede recovery pending; run recovery before writing".to_owned(),
            ));
        }
        let Some((session_id, persistence)) = &self.persistence else {
            return Ok(());
        };
        let previous_old = persistence.load_one(session_id, &old_snapshot.workflow_id)?;
        let expected_old = previous_old
            .as_ref()
            .map(|snapshot| snapshot.revision.saturating_add(1))
            .unwrap_or(1);
        if old_snapshot.revision != expected_old {
            return Err(crate::ports::PersistenceError::Conflict(format!(
                "workflow {} supersede revision {} rejected; expected {}",
                old_snapshot.workflow_id, old_snapshot.revision, expected_old
            )));
        }
        let previous_new = persistence.load_one(session_id, &new_snapshot.workflow_id)?;
        if previous_new.is_some() {
            return Err(crate::ports::PersistenceError::Conflict(format!(
                "workflow {} already exists for supersede",
                new_snapshot.workflow_id
            )));
        }
        persistence.commit_superseding(session_id, old_snapshot, new_snapshot)?;
        if let Ok(mut context) = self.context.lock() {
            context.set_workflow_revision(&old_snapshot.workflow_id, old_snapshot.revision);
            context.set_workflow_revision(&new_snapshot.workflow_id, new_snapshot.revision);
        }
        Ok(())
    }

    fn rollback_to_persisted(
        &self,
        session_id: &str,
        persistence: &dyn crate::ports::WorkflowPersistence,
        workflow_id: &str,
    ) {
        let Ok(snapshots) = persistence.load_all(session_id) else {
            log::error!(
                target: crate::LOG_TARGET,
                "workflow_persist_rollback_load_failed id={workflow_id}"
            );
            return;
        };
        let mut workflows = self.workflows.lock().expect("store lock");
        match snapshots
            .into_iter()
            .find(|snapshot| snapshot.workflow_id == workflow_id)
            .map(WorkflowAggregate::from_snapshot)
        {
            Some(Ok(aggregate)) => {
                workflows.insert(workflow_id.to_owned(), Arc::new(Mutex::new(aggregate)));
            }
            Some(Err(error)) => log::error!(
                target: crate::LOG_TARGET,
                "workflow_persist_rollback_decode_failed id={workflow_id} error={error}"
            ),
            None => {
                workflows.remove(workflow_id);
            }
        }
    }

    /// 当前 Active Workflow 的 id（至多一个）。
    ///
    /// 以聚合真实状态为真相源（不读 Session 上下文指针），避免状态变更后
    /// 未及时 reconcile 导致指针漂移（例如 deactivate 后误判
    /// `ActiveWorkflowAlreadyExists`）。上下文的 active 指针由
    /// [`Self::reconcile_context`] 从同一真相源重算。
    pub fn active_workflow_id(&self) -> Option<String> {
        let workflows = self.workflows.lock().expect("store lock");
        workflows
            .iter()
            .find(|(_, agg)| agg.lock().expect("aggregate lock").status() == WorkflowStatus::Active)
            .map(|(id, _)| id.clone())
    }

    /// Session 级协调上下文的只读快照。
    pub fn context(&self) -> SessionWorkflowContext {
        self.context.lock().expect("context lock").clone()
    }

    /// 按各聚合真实状态重算 mode、写回索引，并返回新的 mode。
    ///
    /// 锁顺序固定：先 `workflows`（读状态）后 `context`（写），避免与
    /// `insert` / `reset_session` 形成反向持锁。
    pub fn reconcile_context(&self) -> SessionWorkflowMode {
        let statuses: HashMap<String, WorkflowStatus> = {
            let workflows = self.workflows.lock().expect("store lock");
            workflows
                .iter()
                .map(|(id, agg)| (id.clone(), agg.lock().expect("aggregate lock").status()))
                .collect()
        };
        let mut context = self.context.lock().expect("context lock");
        let mode = context.reconcile(statuses);
        if let Some((_, persistence)) = &self.persistence {
            if self.load_failed() {
                return mode;
            }
            if let Err(error) = persistence.save_context(&context) {
                log::debug!(
                    target: crate::LOG_TARGET,
                    "workflow_context_persist_failed session_id={} error={error}",
                    context.session_id
                );
            }
        }
        mode
    }

    /// Selecting 退出：显式激活某张图并持久化。
    pub fn resolve_selecting(&self, workflow_id: &str) {
        let mut context = self.context.lock().expect("context lock");
        context.resolve_selecting(workflow_id.to_owned());
        if let Some((_, persistence)) = &self.persistence {
            if let Err(error) = persistence.save_context(&context) {
                log::debug!(
                    target: crate::LOG_TARGET,
                    "workflow_context_persist_failed session_id={} error={error}",
                    context.session_id
                );
            }
        }
    }

    /// S5：旧图 -> 新图的取代链深度（不含自身，最多走到 10 跳防脏环）。
    pub(crate) fn supersede_depth(&self, workflow_id: &str) -> usize {
        let workflows = self.workflows.lock().expect("store lock");
        let mut current = workflow_id.to_owned();
        let mut depth = 0;
        for _ in 0..10 {
            let Some(aggregate) = workflows.get(&current) else {
                break;
            };
            let aggregate = aggregate.lock().expect("aggregate lock");
            let Some(previous) = aggregate.supersedes() else {
                break;
            };
            depth += 1;
            current = previous.to_owned();
        }
        depth
    }

    /// 插入新聚合；若已存在同 id 或已有 Active 则拒绝。
    pub fn insert(&self, aggregate: WorkflowAggregate) -> Result<(), WorkflowToolError> {
        let mut workflows = self.workflows.lock().expect("store lock");
        if workflows.contains_key(&aggregate.workflow_id) {
            return Err(WorkflowToolError::WorkflowNotVisible {
                workflow_id: aggregate.workflow_id.clone(),
            });
        }
        if aggregate.status() == WorkflowStatus::Active {
            if let Some(active) = workflows
                .iter()
                .find(|(_, agg)| {
                    agg.lock().expect("aggregate lock").status() == WorkflowStatus::Active
                })
                .map(|(id, _)| id.clone())
            {
                let _ = active;
                return Err(WorkflowToolError::ActiveWorkflowAlreadyExists);
            }
        }
        let id = aggregate.workflow_id.clone();
        let status = aggregate.status();
        workflows.insert(id.clone(), Arc::new(Mutex::new(aggregate)));
        drop(workflows);
        if let Ok(mut context) = self.context.lock() {
            context.register(id, status);
        }
        Ok(())
    }

    /// 按引用集合判定可见性：不存在即 `WorkflowNotVisible`。
    pub fn get(
        &self,
        workflow_id: &str,
    ) -> Result<Arc<Mutex<WorkflowAggregate>>, WorkflowToolError> {
        let workflows = self.workflows.lock().expect("store lock");
        workflows
            .get(workflow_id)
            .cloned()
            .ok_or(WorkflowToolError::WorkflowNotVisible {
                workflow_id: workflow_id.to_owned(),
            })
    }

    /// 摘要列表（按 id 排序保证确定性）。
    pub fn list(&self, status: Option<WorkflowStatus>) -> Vec<Arc<Mutex<WorkflowAggregate>>> {
        let workflows = self.workflows.lock().expect("store lock");
        let mut matched: Vec<_> = workflows
            .values()
            .filter(|agg| {
                let agg = agg.lock().expect("aggregate lock");
                status.is_none_or(|wanted| agg.status() == wanted)
            })
            .cloned()
            .collect();
        matched.sort_by(|a, b| {
            let a = a.lock().expect("aggregate lock");
            let b = b.lock().expect("aggregate lock");
            a.workflow_id.cmp(&b.workflow_id)
        });
        matched
    }

    /// 符合过滤的总数。
    pub fn total(&self, status: Option<WorkflowStatus>) -> usize {
        let workflows = self.workflows.lock().expect("store lock");
        workflows
            .values()
            .filter(|agg| {
                let agg = agg.lock().expect("aggregate lock");
                status.is_none_or(|wanted| agg.status() == wanted)
            })
            .count()
    }
}

impl crate::ports::WorkflowStateProbe for InMemoryWorkflowStore {
    fn bind_main_step(&self, span: &crate::domain::StepSpan) {
        let _commit = self.commit_guard();
        let Some(binding) = <Self as crate::ports::WorkflowStateProbe>::serving_node(self) else {
            return;
        };
        let Ok(aggregate) = self.get(&binding.workflow_id) else {
            return;
        };
        let snapshot = {
            let mut aggregate = aggregate.lock().expect("aggregate lock");
            if aggregate.node_status(binding.node_id.as_str())
                != Some(crate::domain::NodeStatus::Active)
            {
                return;
            }
            aggregate.bind_main_span(binding.node_id.as_str(), span.clone());
            aggregate.snapshot_for_commit()
        };
        if let Err(error) = self.persist_snapshot(&snapshot) {
            log::error!(
                target: crate::LOG_TARGET,
                "workflow_main_span_persist_failed error={error}"
            );
        }
    }

    fn validate_attempt(
        &self,
        binding: &crate::ports::ServingNodeHint,
    ) -> Result<(), crate::ports::AttemptInvalidated> {
        let invalid = |reason: String| crate::ports::AttemptInvalidated {
            workflow_id: binding.workflow_id.clone(),
            node_id: binding.node_id.to_string(),
            attempt: binding.attempt,
            reason,
        };
        let aggregate = self
            .get(&binding.workflow_id)
            .map_err(|error| invalid(error.to_string()))?;
        let aggregate = aggregate.lock().expect("aggregate lock");
        aggregate
            .check_dispatch_binding(binding)
            .map_err(|error| invalid(error.to_string()))?;
        match aggregate.attempt_record(binding.node_id.as_str(), binding.attempt) {
            Some(record) if record.state == crate::domain::AttemptExecutionState::Running => Ok(()),
            Some(record) => Err(invalid(format!(
                "attempt state is {:?}, not Running",
                record.state
            ))),
            None => Err(invalid("attempt record is missing".to_owned())),
        }
    }

    fn finalization_advice(&self) -> Option<String> {
        let workflows = self.workflows.lock().expect("store lock");
        workflows.values().find_map(|aggregate| {
            let aggregate = aggregate.lock().expect("aggregate lock");
            if aggregate.status() != WorkflowStatus::Active { return None; }
            let interrupted = aggregate.interrupted_attempts();
            if !interrupted.is_empty() {
                let nodes = interrupted
                    .iter()
                    .map(|(node_id, attempt)| format!("{node_id}#{attempt}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Some(format!("检测到上次执行中断（{nodes}）：外部写入/产物可能已发生，禁止自动重放；先核对 canonical 与外部产物，再显式 redispatch 或提交已确认结论。"));
            }
            let active: Vec<_> = aggregate.nodes.iter().filter(|node| aggregate.node_status(node.node_id.as_str()) == Some(crate::domain::NodeStatus::Active)).collect();
            if active.iter().any(|node| node.kind == crate::domain::NodeKind::Confirm) {
                return Some("当前有 Active Confirm：等待用户确认时保持 Confirm，不选择 done，不派发业务 Agent；收到用户答复后显式提交 Confirm 再推进后继。".to_owned());
            }
            if active.iter().all(|node| node.kind == crate::domain::NodeKind::Complete) && !active.is_empty() {
                return Some(format!("workflow {} 只剩 done Active：给最终交付前检查所有业务已验证、无待确认和运行中 Agent，然后 complete done 并 workflow_update(complete)。若收到新的追问，先明确旧目标完成并收口，再 workflow_create 新图；禁止从 done 裸派发。", aggregate.workflow_id));
            }
            None
        })
    }

    fn active_state(&self) -> Option<crate::ports::WorkflowStateHint> {
        let workflows = self.workflows.lock().expect("store lock");
        workflows.iter().find_map(|(id, aggregate)| {
            let aggregate = aggregate.lock().expect("aggregate lock");
            if aggregate.status() != WorkflowStatus::Active {
                return None;
            }
            Some(crate::ports::WorkflowStateHint {
                workflow_id: id.clone(),
                active_mode: aggregate.active_mode()?,
            })
        })
    }

    fn completed_node_summaries(&self) -> Vec<crate::ports::CompletedNodeSummary> {
        let workflows = self.workflows.lock().expect("store lock");
        let mut out = Vec::new();
        for (id, aggregate) in workflows.iter() {
            let aggregate = aggregate.lock().expect("aggregate lock");
            for node in &aggregate.nodes {
                let Some(conclusion) = aggregate.node_conclusion(node.node_id.as_str()) else {
                    continue;
                };
                if aggregate.node_status(node.node_id.as_str())
                    != Some(crate::domain::NodeStatus::Completed)
                {
                    continue;
                }
                let evidence_ptrs = aggregate
                    .node_evidence(node.node_id.as_str())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|evidence| {
                        format!(
                            "{}/{}/{}#{}",
                            evidence.locator.session_id,
                            evidence.locator.run_id,
                            evidence.locator.step_id,
                            evidence.locator.message_index
                        )
                    })
                    .collect();
                let context = aggregate.node_context(node.node_id.as_str());
                out.push(crate::ports::CompletedNodeSummary {
                    workflow_id: id.clone(),
                    node_id: node.node_id.clone(),
                    attempt: aggregate.node_attempt(node.node_id.as_str()),
                    conclusion: conclusion.to_owned(),
                    evidence_ptrs,
                    completion_seq: context.completion_seq,
                    completed_at: context.completed_at,
                    supersedes: context
                        .supersedes
                        .iter()
                        .map(|previous| {
                            format!("{}#{}", previous, aggregate.node_attempt(previous.as_str()))
                        })
                        .collect(),
                    retired_step_ids: context
                        .main_spans
                        .iter()
                        .map(|span| span.step_id.clone())
                        .chain(context.main_step_ids.iter().cloned())
                        .collect(),
                });
            }
        }
        out.sort_by(|left, right| {
            (left.completion_seq, &left.workflow_id, &left.node_id).cmp(&(
                right.completion_seq,
                &right.workflow_id,
                &right.node_id,
            ))
        });
        out
    }

    fn serving_node(&self) -> Option<crate::ports::ServingNodeHint> {
        let workflows = self.workflows.lock().expect("store lock");
        workflows.iter().find_map(|(id, aggregate)| {
            let aggregate = aggregate.lock().expect("aggregate lock");
            if aggregate.status() != WorkflowStatus::Active {
                return None;
            }
            let node = aggregate.serving_work_node()?;
            Some(crate::ports::ServingNodeHint {
                workflow_id: id.clone(),
                node_id: node.node_id.clone(),
                attempt: aggregate.node_attempt(node.node_id.as_str()),
                role: node.role.unwrap_or(crate::domain::Role::Implementer),
                draft_pending: aggregate.node_draft(node.node_id.as_str()).is_some(),
            })
        })
    }
}

impl crate::ports::WorkflowDraftSink for InMemoryWorkflowStore {
    fn begin_dispatch(
        &self,
        binding: &crate::ports::ServingNodeHint,
    ) -> Result<(), crate::ports::PersistenceError> {
        let _commit = self.commit_guard();
        let aggregate = self
            .get(&binding.workflow_id)
            .map_err(|error| crate::ports::PersistenceError::Corrupt(error.to_string()))?;
        let snapshot = {
            let mut aggregate = aggregate.lock().expect("aggregate lock");
            aggregate.check_dispatch_binding(binding)?;
            aggregate.begin_dispatch_attempt(binding.node_id.as_str(), binding.attempt)?;
            aggregate.snapshot_for_commit()
        };
        self.persist_snapshot(&snapshot)?;
        Ok(())
    }

    fn finish_dispatch(
        &self,
        binding: &crate::ports::ServingNodeHint,
        draft: &str,
        evidence: &[crate::domain::tool_data::EvidenceRef],
        terminal: crate::domain::AttemptTerminal,
    ) -> Result<(), crate::ports::PersistenceError> {
        let _commit = self.commit_guard();
        let aggregate = self
            .get(&binding.workflow_id)
            .map_err(|error| crate::ports::PersistenceError::Corrupt(error.to_string()))?;
        let snapshot = {
            let mut aggregate = aggregate.lock().expect("aggregate lock");
            aggregate.check_dispatch_binding(binding)?;
            aggregate.finish_dispatch_attempt(
                binding.node_id.as_str(),
                binding.attempt,
                draft.to_owned(),
                evidence,
                terminal,
            )?;
            aggregate.snapshot_for_commit()
        };
        self.persist_snapshot(&snapshot)?;
        Ok(())
    }

    fn write_draft(
        &self,
        workflow_id: &str,
        node_id: &crate::domain::NodeId,
        draft: &str,
    ) -> Result<(), crate::ports::PersistenceError> {
        let _commit = self.commit_guard();
        let aggregate = self.get(workflow_id).map_err(|_| {
            crate::ports::PersistenceError::Corrupt(format!("unknown workflow {workflow_id}"))
        })?;
        let snapshot = {
            let mut aggregate = aggregate.lock().expect("aggregate lock");
            aggregate.set_node_draft(node_id.as_str(), draft);
            aggregate.snapshot_for_commit()
        };
        self.persist_snapshot(&snapshot)?;
        Ok(())
    }

    fn advance_attempt(
        &self,
        workflow_id: &str,
        node_id: &crate::domain::NodeId,
    ) -> Result<(), crate::ports::PersistenceError> {
        self.advance_node_attempt(workflow_id, node_id.as_str())
    }
}

impl InMemoryWorkflowStore {
    /// 推进节点 attempt 并持久化（D4 重派语义）。
    fn advance_node_attempt(
        &self,
        workflow_id: &str,
        node_id: &str,
    ) -> Result<(), crate::ports::PersistenceError> {
        let _commit = self.commit_guard();
        let aggregate = self.get(workflow_id).map_err(|_| {
            crate::ports::PersistenceError::Corrupt(format!("unknown workflow {workflow_id}"))
        })?;
        let snapshot = {
            let mut aggregate = aggregate.lock().expect("aggregate lock");
            aggregate.open_node_attempt(node_id);
            aggregate.snapshot_for_commit()
        };
        self.persist_snapshot(&snapshot)?;
        Ok(())
    }
}

impl crate::ports::WorkflowSessionContextPort for InMemoryWorkflowStore {
    fn session_context(&self) -> SessionWorkflowContext {
        self.context()
    }

    fn reconcile_session_context(&self) -> SessionWorkflowMode {
        self.reconcile_context()
    }

    fn selecting_candidates(&self) -> Vec<String> {
        let statuses: HashMap<String, WorkflowStatus> = {
            let workflows = self.workflows.lock().expect("store lock");
            workflows
                .iter()
                .map(|(id, agg)| (id.clone(), agg.lock().expect("aggregate lock").status()))
                .collect()
        };
        let context = self.context.lock().expect("context lock");
        context.candidates(|id| statuses.get(id).copied())
    }

    fn serving_node(&self) -> Option<crate::ports::ServingNodeHint> {
        <Self as crate::ports::WorkflowStateProbe>::serving_node(self)
    }
}

impl crate::ports::WorkflowSessionReset for InMemoryWorkflowStore {
    fn reset_session(&self, session_id: &str) -> Result<(), crate::ports::PersistenceError> {
        // 先清索引（磁盘可见性），再清内存表；两步都成功才算 reset 完成。
        if let Some((bound_session, persistence)) = &self.persistence {
            if bound_session == session_id {
                persistence.clear_index(session_id)?;
            }
        }
        self.workflows.lock().expect("store lock").clear();
        if let Ok(mut context) = self.context.lock() {
            context.reset();
            if let Some((_, persistence)) = &self.persistence {
                // 索引文件已在上方 clear_index 删除；此处同步内存上下文即可，
                // 不重建文件，保持 /clear 后“无索引”的磁盘语义。
                let _ = persistence;
            }
        }
        Ok(())
    }
}
