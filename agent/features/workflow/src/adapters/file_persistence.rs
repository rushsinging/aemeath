//! 文件系统持久化（#2083 / #2160）：`~/.aemeath/state/workflows/` 下的索引与实体。
//!
//! 布局：`index/{session_id}.json`（[`SessionWorkflowContext`]：可见集合 + active 指针 +
//! Session 级 mode）、`entities/{workflow_id}.json`（聚合快照）与
//! `trace/{workflow_id}.jsonl`（执行轨迹索引，P3 落地）。全部写入走 temp+rename
//! 原子替换；损坏数据 fail-closed（Corrupt），不静默重置。

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::domain::snapshot::WorkflowSnapshotData;
use crate::domain::SessionWorkflowContext;
use crate::ports::{PersistenceError, WorkflowPersistence};

/// 文件系统持久化实现；同一 root 可多实例共享（进程内串行化索引写）。
pub struct FileWorkflowPersistence {
    root: PathBuf,
    index_lock: Mutex<()>,
    #[cfg(test)]
    fail_index_write: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_index_write_skip: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    fail_entity_write_for: Mutex<Option<String>>,
    #[cfg(test)]
    fail_intent_remove: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_load_context: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_load_all: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    entity_reads: std::sync::atomic::AtomicUsize,
}

impl FileWorkflowPersistence {
    /// root 通常为 `~/.agents/workflows`。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index_lock: Mutex::new(()),
            #[cfg(test)]
            fail_index_write: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_index_write_skip: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            fail_entity_write_for: Mutex::new(None),
            #[cfg(test)]
            fail_intent_remove: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_load_context: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_load_all: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            entity_reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// 故障注入：下一次索引写入失败。
    #[cfg(test)]
    pub fn fail_next_index_write(&self) {
        self.fail_index_write_skip
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.fail_index_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 故障注入：跳过 n 次索引写后，让第 n+1 次失败。
    #[cfg(test)]
    pub fn fail_index_write_after(&self, skip: usize) {
        self.fail_index_write_skip
            .store(skip, std::sync::atomic::Ordering::SeqCst);
        self.fail_index_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn reset_entity_reads(&self) {
        self.entity_reads
            .store(0, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn entity_read_count(&self) -> usize {
        self.entity_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn fail_next_load_context(&self) {
        self.fail_load_context
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn fail_next_load_all(&self) {
        self.fail_load_all
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 故障注入：提交完成后 intent 删除失败（一次性）。
    #[cfg(test)]
    pub fn fail_next_intent_remove(&self) {
        self.fail_intent_remove
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 故障注入：指定 workflow 的下一次实体写入失败（一次性）。
    #[cfg(test)]
    pub fn fail_entity_write_for_next(&self, workflow_id: &str) {
        *self.fail_entity_write_for.lock().expect("inject lock") = Some(workflow_id.to_owned());
    }

    fn entity_path(&self, workflow_id: &str) -> PathBuf {
        self.root
            .join("entities")
            .join(format!("{workflow_id}.json"))
    }

    fn index_path(&self, session_id: &str) -> PathBuf {
        self.root.join("index").join(format!("{session_id}.json"))
    }

    fn previous_entity_path(&self, workflow_id: &str) -> PathBuf {
        self.root
            .join("entities")
            .join(format!("{workflow_id}.prev.json"))
    }

    fn intent_path(&self, old_id: &str, new_id: &str) -> PathBuf {
        self.root
            .join("transactions")
            .join(format!("{old_id}__{new_id}.json"))
    }

    fn transactions_dir(&self) -> PathBuf {
        self.root.join("transactions")
    }

    fn lock_path(&self, workflow_id: &str) -> PathBuf {
        self.root.join("locks").join(format!("{workflow_id}.lock"))
    }

    /// 跨进程写锁：同一 Workflow 的 entity+index 提交在进程间串行。
    fn lock_workflow(&self, workflow_id: &str) -> Result<fs::File, PersistenceError> {
        let path = self.lock_path(workflow_id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io(parent))?;
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io(&path))?;
        file.lock_exclusive().map_err(io(&path))?;
        Ok(file)
    }

    /// 读取 Session 索引为 [`SessionWorkflowContext`]；旧文件缺 mode 字段时按
    /// `Executing` 兼容（serde default），悬空 active 指针视为损坏。
    fn load_index(&self, session_id: &str) -> Result<SessionWorkflowContext, PersistenceError> {
        let path = self.index_path(session_id);
        if !path.exists() {
            return Ok(SessionWorkflowContext::new(session_id));
        }
        let bytes = fs::read(&path).map_err(io(&path))?;
        let context: SessionWorkflowContext =
            serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
        context.validate().map_err(|_| corrupt(&path))?;
        Ok(context)
    }

    fn store_index(&self, index: &SessionWorkflowContext) -> Result<(), PersistenceError> {
        #[cfg(test)]
        if self
            .fail_index_write
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PersistenceError::Io(
                "injected index write failure".to_owned(),
            ));
        }
        let path = self.index_path(&index.session_id);
        atomic_write(&path, serde_json::to_vec(index).expect("index serde")).map_err(io(&path))
    }
    /// RRR F8：按 project + id 定向读取目标实体，不加载同项目其他实体，
    /// 无关损坏索引不阻断健康目标。
    pub fn project_workflow(
        &self,
        project_dir: &str,
        workflow_id: &str,
    ) -> Result<Option<WorkflowSnapshotData>, PersistenceError> {
        let dir = self.root.join("index");
        if !dir.exists() {
            return Ok(None);
        }
        for entry in fs::read_dir(&dir).map_err(io(&dir))?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(context) = serde_json::from_slice::<SessionWorkflowContext>(&bytes) else {
                log::warn!(target: crate::LOG_TARGET, "project_index_corrupt path={}", path.display());
                continue;
            };
            if context.project_dir() != Some(project_dir)
                || !context.workflow_ids().iter().any(|id| id == workflow_id)
            {
                continue;
            }
            return self.load_entity(&context, workflow_id).map(Some);
        }
        Ok(None)
    }

    /// 按索引 revision 读取实体；entity 领先 index 说明上次在两次 rename 之间退出，
    /// 回退到 prev 代，绝不对外发布半提交状态。
    fn load_entity(
        &self,
        index: &SessionWorkflowContext,
        workflow_id: &str,
    ) -> Result<WorkflowSnapshotData, PersistenceError> {
        #[cfg(test)]
        self.entity_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = self.entity_path(workflow_id);
        if !path.exists() {
            return Err(corrupt(&path));
        }
        let bytes = fs::read(&path).map_err(io(&path))?;
        let snapshot: WorkflowSnapshotData =
            serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
        if snapshot.workflow_id != workflow_id {
            return Err(corrupt(&path));
        }
        let Some(indexed_revision) = index.workflow_revision(workflow_id) else {
            return Ok(snapshot);
        };
        if snapshot.revision == indexed_revision {
            return Ok(snapshot);
        }
        let previous_path = self.previous_entity_path(workflow_id);
        if !previous_path.exists() {
            return Err(corrupt(&path));
        }
        let previous_bytes = fs::read(&previous_path).map_err(io(&previous_path))?;
        let previous: WorkflowSnapshotData =
            serde_json::from_slice(&previous_bytes).map_err(|_| corrupt(&previous_path))?;
        if previous.workflow_id == workflow_id && previous.revision == indexed_revision {
            return Ok(previous);
        }
        Err(corrupt(&path))
    }

    /// 在已持有 index_lock 时保存单个快照；allow_idempotent 供事务恢复重放。
    fn save_unlocked(
        &self,
        session_id: &str,
        snapshot: &WorkflowSnapshotData,
        allow_idempotent: bool,
    ) -> Result<(), PersistenceError> {
        #[cfg(test)]
        {
            let mut injected = self.fail_entity_write_for.lock().expect("inject lock");
            if injected.as_deref() == Some(snapshot.workflow_id.as_str()) {
                *injected = None;
                return Err(PersistenceError::Io(format!(
                    "injected entity write failure for {}",
                    snapshot.workflow_id
                )));
            }
        }
        let mut index = self.load_index(session_id)?;
        let entity_path = self.entity_path(&snapshot.workflow_id);
        let previous_path = self.previous_entity_path(&snapshot.workflow_id);
        let bytes = serde_json::to_vec(snapshot).map_err(|_| corrupt(&entity_path))?;
        let previous = if entity_path.exists() {
            Some(fs::read(&entity_path).map_err(io(&entity_path))?)
        } else {
            None
        };
        let current = previous
            .as_ref()
            .map(|bytes| {
                serde_json::from_slice::<WorkflowSnapshotData>(bytes)
                    .map_err(|_| corrupt(&entity_path))
            })
            .transpose()?;
        if allow_idempotent
            && current
                .as_ref()
                .is_some_and(|current| current.revision >= snapshot.revision)
        {
            let effective = current.as_ref().expect("checked some");
            // RRR F4：索引必须来自已核验的当前实体，且永不倒退。
            if index
                .workflow_revision(&snapshot.workflow_id)
                .is_some_and(|indexed| indexed > effective.revision)
            {
                return Ok(());
            }
            index.register_with_revision(
                snapshot.workflow_id.clone(),
                effective.status,
                effective.revision,
            );
            return self.store_index(&index);
        }
        if snapshot.revision > 0 {
            let expected = current
                .as_ref()
                .map(|current| current.revision.saturating_add(1))
                .unwrap_or(1);
            if snapshot.revision != expected {
                return Err(PersistenceError::Conflict(format!(
                    "workflow {} commit revision {} rejected by file persistence; expected {}",
                    snapshot.workflow_id, snapshot.revision, expected
                )));
            }
        }
        if snapshot.revision > 0 {
            if let Some(bytes) = &previous {
                atomic_write(&previous_path, bytes.clone()).map_err(io(&previous_path))?;
            }
        }
        atomic_write(&entity_path, bytes).map_err(io(&entity_path))?;
        index.register_with_revision(
            snapshot.workflow_id.clone(),
            snapshot.status,
            snapshot.revision,
        );
        if let Err(error) = self.store_index(&index) {
            match previous {
                Some(bytes) => {
                    let restore = atomic_write(&entity_path, bytes);
                    if let Err(restore) = restore {
                        log::error!(
                            target: crate::LOG_TARGET,
                            "workflow_entity_rollback_failed id={} error={restore}",
                            snapshot.workflow_id
                        );
                    }
                }
                None => {
                    let _ = fs::remove_file(&entity_path);
                }
            }
            return Err(error);
        }
        Ok(())
    }

    fn read_entity_snapshot(
        &self,
        workflow_id: &str,
    ) -> Result<Option<WorkflowSnapshotData>, PersistenceError> {
        let path = self.entity_path(workflow_id);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).map_err(io(&path))?;
        let snapshot = serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
        Ok(Some(snapshot))
    }

    fn intent_state(&self, intent: &SupersedeIntent) -> Result<IntentState, PersistenceError> {
        let old_current = self.read_entity_snapshot(&intent.old_snapshot.workflow_id)?;
        let new_current = self.read_entity_snapshot(&intent.new_snapshot.workflow_id)?;
        let old_prev = old_current.as_ref().is_some_and(|old| {
            old.revision.saturating_add(1) == intent.old_snapshot.revision
                && old.superseded_by.is_none()
        });
        let old_target = old_current.as_ref() == Some(&intent.old_snapshot);
        let new_target = new_current.as_ref() == Some(&intent.new_snapshot);
        let ownership = old_current.as_ref().is_some_and(|old| {
            old.superseded_by.as_deref() == Some(intent.new_snapshot.workflow_id.as_str())
                && old.revision >= intent.old_snapshot.revision
        }) && new_current.as_ref().is_some_and(|new| {
            new.supersedes.as_deref() == Some(intent.old_snapshot.workflow_id.as_str())
                && new.revision >= intent.new_snapshot.revision
        });
        if ownership || (old_target && new_target) {
            return Ok(IntentState::Applied);
        }
        if new_current.is_none() && old_prev {
            return Ok(IntentState::Fresh);
        }
        if new_current.is_none() && old_target {
            return Ok(IntentState::Continue);
        }
        Err(PersistenceError::Conflict(format!(
            "supersede intent {} -> {} conflicts with current entities (old_rev={:?}, new_rev={:?})",
            intent.old_snapshot.workflow_id,
            intent.new_snapshot.workflow_id,
            old_current.as_ref().map(|old| old.revision),
            new_current.as_ref().map(|new| new.revision),
        )))
    }

    /// 重放 transactions/ 下未完成的 supersede intent；幂等且可重复调用。
    fn recover_supersessions_unlocked(&self, session_id: &str) -> Result<(), PersistenceError> {
        let dir = self.transactions_dir();
        if !dir.exists() {
            return Ok(());
        }
        let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(io(&dir))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths {
            let bytes = fs::read(&path).map_err(io(&path))?;
            let intent: SupersedeIntent =
                serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
            if intent.session_id != session_id {
                continue;
            }
            if intent.version != 1 && intent.version != 2 {
                return Err(corrupt(&path));
            }
            let expected_id = transaction_id_for(&intent.old_snapshot, &intent.new_snapshot);
            if !intent.transaction_id.is_empty() && intent.transaction_id != expected_id {
                return Err(PersistenceError::Conflict(format!(
                    "supersede intent transaction id mismatch: {}",
                    path.display()
                )));
            }
            let mut ids = vec![
                intent.old_snapshot.workflow_id.clone(),
                intent.new_snapshot.workflow_id.clone(),
            ];
            ids.sort();
            ids.dedup();
            let mut locks = Vec::new();
            for id in &ids {
                locks.push(self.lock_workflow(id)?);
            }
            // RRR F1/F4：锁内重新核验归属；冲突时保留 intent 证据并返回 Conflict。
            let _state = self.intent_state(&intent)?;
            let result = self
                .save_unlocked(session_id, &intent.old_snapshot, true)
                .and_then(|_| self.save_unlocked(session_id, &intent.new_snapshot, true));
            result?;
            fs::remove_file(&path).map_err(io(&path))?;
            drop(locks);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SupersedeIntent {
    version: u8,
    #[serde(default)]
    transaction_id: String,
    session_id: String,
    old_snapshot: WorkflowSnapshotData,
    new_snapshot: WorkflowSnapshotData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntentState {
    Fresh,
    Continue,
    Applied,
}

fn transaction_id_for(old: &WorkflowSnapshotData, new: &WorkflowSnapshotData) -> String {
    format!(
        "{}#{}->{}#{}",
        old.workflow_id, old.revision, new.workflow_id, new.revision
    )
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> PersistenceError + '_ {
    move |error| PersistenceError::Io(format!("{}: {error}", path.display()))
}

fn corrupt(path: &Path) -> PersistenceError {
    PersistenceError::Corrupt(path.display().to_string())
}

/// temp + rename 原子替换；temp 文件与目标同目录保证同文件系统。
fn atomic_write(target: &Path, bytes: Vec<u8>) -> std::io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("target has no parent"))?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.tmp",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workflow")
    ));
    let mut file = fs::File::create(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, target)?;
    Ok(())
}

impl WorkflowPersistence for FileWorkflowPersistence {
    fn save(
        &self,
        session_id: &str,
        snapshot: &WorkflowSnapshotData,
    ) -> Result<(), PersistenceError> {
        let _process_guard = self.index_lock.lock().expect("index lock");
        let workflow_lock = self.lock_workflow(&snapshot.workflow_id)?;
        let result = self.save_unlocked(session_id, snapshot, false);
        let _ = FileExt::unlock(&workflow_lock);
        result
    }

    fn commit_superseding(
        &self,
        session_id: &str,
        old_snapshot: &WorkflowSnapshotData,
        new_snapshot: &WorkflowSnapshotData,
    ) -> Result<(), PersistenceError> {
        let _process_guard = self.index_lock.lock().expect("index lock");
        let mut ids = vec![
            old_snapshot.workflow_id.clone(),
            new_snapshot.workflow_id.clone(),
        ];
        ids.sort();
        ids.dedup();
        let mut locks = Vec::new();
        for id in &ids {
            locks.push(self.lock_workflow(id)?);
        }
        let intent_path = self.intent_path(
            old_snapshot.workflow_id.as_str(),
            new_snapshot.workflow_id.as_str(),
        );
        let intent = SupersedeIntent {
            version: 2,
            transaction_id: transaction_id_for(old_snapshot, new_snapshot),
            session_id: session_id.to_owned(),
            old_snapshot: old_snapshot.clone(),
            new_snapshot: new_snapshot.clone(),
        };
        // RRR F1：双图锁内重做版本与归属校验；失败方不写 intent。
        match self.intent_state(&intent)? {
            IntentState::Applied => {
                self.save_unlocked(session_id, old_snapshot, true)?;
                self.save_unlocked(session_id, new_snapshot, true)?;
                if intent_path.exists() {
                    let _ = fs::remove_file(&intent_path);
                }
                drop(locks);
                return Ok(());
            }
            IntentState::Fresh => {}
            IntentState::Continue => {
                if !intent_path.exists() {
                    drop(locks);
                    return Err(PersistenceError::Conflict(format!(
                        "supersede {} -> {} is partially applied without an intent",
                        old_snapshot.workflow_id, new_snapshot.workflow_id
                    )));
                }
            }
        }
        let bytes = serde_json::to_vec(&intent).map_err(|_| corrupt(&intent_path))?;
        atomic_write(&intent_path, bytes).map_err(io(&intent_path))?;
        let result = self
            .save_unlocked(session_id, old_snapshot, true)
            .and_then(|_| self.save_unlocked(session_id, new_snapshot, true));
        let outcome = match result {
            Ok(()) => {
                #[cfg(test)]
                if self
                    .fail_intent_remove
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    drop(locks);
                    return Err(PersistenceError::Io(
                        "injected intent remove failure".to_owned(),
                    ));
                }
                fs::remove_file(&intent_path)
                    .map_err(io(&intent_path))
                    .map(|_| ())
            }
            Err(error) => Err(error),
        };
        drop(locks);
        outcome
    }

    fn supports_supersede_transaction(&self) -> bool {
        true
    }

    fn recover_supersessions(&self, session_id: &str) -> Result<(), PersistenceError> {
        let _process_guard = self.index_lock.lock().expect("index lock");
        self.recover_supersessions_unlocked(session_id)
    }

    fn load_project_workflow(
        &self,
        project_dir: &str,
        workflow_id: &str,
    ) -> Result<Option<WorkflowSnapshotData>, PersistenceError> {
        self.project_workflow(project_dir, workflow_id)
    }

    fn set_project_dir(&self, session_id: &str, project_dir: &str) -> Result<(), PersistenceError> {
        let _guard = self.index_lock.lock().expect("index lock");
        let mut index = self.load_index(session_id)?;
        if let Some(existing) = index.project_dir() {
            if existing != project_dir {
                return Err(PersistenceError::Conflict(format!(
                    "session {session_id} project_dir already set to {existing}"
                )));
            }
        }
        index.set_project_dir(project_dir);
        self.store_index(&index)
    }

    fn has_pending_supersede(&self, session_id: &str) -> Result<bool, PersistenceError> {
        let dir = self.transactions_dir();
        if !dir.exists() {
            return Ok(false);
        }
        for entry in fs::read_dir(&dir).map_err(io(&dir))?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(io(&path))?;
            match serde_json::from_slice::<SupersedeIntent>(&bytes) {
                Ok(intent) if intent.session_id == session_id => return Ok(true),
                Ok(_) => {}
                Err(_) => return Ok(true),
            }
        }
        Ok(false)
    }

    fn load_context(&self, session_id: &str) -> Result<SessionWorkflowContext, PersistenceError> {
        #[cfg(test)]
        if self
            .fail_load_context
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PersistenceError::Io(
                "injected load_context failure".to_owned(),
            ));
        }
        self.recover_supersessions(session_id)?;
        let _guard = self.index_lock.lock().expect("index lock");
        self.load_index(session_id)
    }

    fn save_context(&self, context: &SessionWorkflowContext) -> Result<(), PersistenceError> {
        let _guard = self.index_lock.lock().expect("index lock");
        self.store_index(context)
    }

    fn load_all(&self, session_id: &str) -> Result<Vec<WorkflowSnapshotData>, PersistenceError> {
        #[cfg(test)]
        if self
            .fail_load_all
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PersistenceError::Io("injected load_all failure".to_owned()));
        }
        self.recover_supersessions(session_id)?;
        let index = self.load_index(session_id)?;
        let mut snapshots = Vec::new();
        for workflow_id in index.workflow_ids() {
            snapshots.push(self.load_entity(&index, workflow_id)?);
        }
        Ok(snapshots)
    }

    fn load_one(
        &self,
        session_id: &str,
        workflow_id: &str,
    ) -> Result<Option<WorkflowSnapshotData>, PersistenceError> {
        self.recover_supersessions(session_id)?;
        let index = self.load_index(session_id)?;
        if !index.workflow_ids().iter().any(|id| id == workflow_id) {
            return Ok(None);
        }
        self.load_entity(&index, workflow_id).map(Some)
    }

    fn clear_index(&self, session_id: &str) -> Result<(), PersistenceError> {
        let _guard = self.index_lock.lock().expect("index lock");
        let path = self.index_path(session_id);
        if path.exists() {
            fs::remove_file(&path).map_err(io(&path))?;
        }
        Ok(())
    }
}

impl FileWorkflowPersistence {
    /// 回收无引用实体（#2089）：扫描 `entities/`，删除未被任何
    /// `index/*.json` 引用的实体。
    ///
    /// - 幂等：重复执行后 `removed` 为空；
    /// - 仅删除无引用数据；`/clear` 后的实体正是无引用状态；
    /// - 索引本身损坏时不删除任何实体（fail-closed，返回 Corrupt）。
    pub fn cleanup_orphan_entities(&self) -> Result<CleanupReport, PersistenceError> {
        self.cleanup_orphans(false)
    }

    /// 预演：与 [`Self::cleanup_orphan_entities`] 同扫描口径，但不删除任何文件。
    pub fn cleanup_orphan_entities_dry_run(&self) -> Result<CleanupReport, PersistenceError> {
        self.cleanup_orphans(true)
    }

    fn cleanup_orphans(&self, dry_run: bool) -> Result<CleanupReport, PersistenceError> {
        let entities_dir = self.root.join("entities");
        if !entities_dir.exists() {
            return Ok(CleanupReport::default());
        }
        let referenced = self.collect_referenced_ids()?;

        let mut scanned_entries = Vec::new();
        for entry in fs::read_dir(&entities_dir).map_err(io(&entities_dir))? {
            let entry = entry.map_err(io(&entities_dir))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let workflow_id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_owned();
            scanned_entries.push((workflow_id, path));
        }

        let mut report = CleanupReport {
            scanned: scanned_entries.len(),
            ..CleanupReport::default()
        };
        let mut removed = Vec::new();
        for (workflow_id, path) in scanned_entries {
            if referenced.contains(&workflow_id) {
                report.referenced += 1;
                continue;
            }
            if !dry_run {
                fs::remove_file(&path).map_err(io(&path))?;
            }
            removed.push(workflow_id);
        }
        removed.sort();
        report.removed = removed;
        Ok(report)
    }

    /// 汇总全部 Session 索引的引用集合（含 active 指针）。
    fn collect_referenced_ids(&self) -> Result<BTreeSet<String>, PersistenceError> {
        let index_dir = self.root.join("index");
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        if !index_dir.exists() {
            return Ok(referenced);
        }
        for entry in fs::read_dir(&index_dir).map_err(io(&index_dir))? {
            let entry = entry.map_err(io(&index_dir))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(io(&path))?;
            let index: SessionWorkflowContext =
                serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
            index.validate().map_err(|_| corrupt(&path))?;
            referenced.extend(index.workflow_ids().iter().cloned());
            if let Some(active) = index.active_workflow_id() {
                referenced.insert(active.to_owned());
            }
        }
        Ok(referenced)
    }
}

/// 统一清理报告（#2089）：只统计无引用实体。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    /// 扫描到的实体文件总数。
    pub scanned: usize,
    /// 仍被某个 Session 索引引用的实体（保留）。
    pub referenced: usize,
    /// 无引用并已删除（或 dry-run 下将删除）的实体 id。
    pub removed: Vec<String>,
}
