//! 文件系统持久化（#2083 / #2160）：`~/.aemeath/state/workflows/` 下的索引与实体。
//!
//! 布局：`index/{session_id}.json`（[`SessionWorkflowContext`]：可见集合 + active 指针 +
//! Session 级 mode）、`entities/{workflow_id}.json`（聚合快照）与
//! `trace/{workflow_id}.jsonl`（执行轨迹索引，P3 落地）。全部写入走 temp+rename
//! 原子替换；损坏数据 fail-closed（Corrupt），不静默重置。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::domain::snapshot::WorkflowSnapshotData;
use crate::domain::SessionWorkflowContext;
use crate::ports::{PersistenceError, WorkflowPersistence};

/// 文件系统持久化实现；同一 root 可多实例共享（进程内串行化索引写）。
pub struct FileWorkflowPersistence {
    root: PathBuf,
    index_lock: Mutex<()>,
}

impl FileWorkflowPersistence {
    /// root 通常为 `~/.agents/workflows`。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index_lock: Mutex::new(()),
        }
    }

    fn entity_path(&self, workflow_id: &str) -> PathBuf {
        self.root
            .join("entities")
            .join(format!("{workflow_id}.json"))
    }

    fn index_path(&self, session_id: &str) -> PathBuf {
        self.root.join("index").join(format!("{session_id}.json"))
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
        let path = self.index_path(&index.session_id);
        atomic_write(&path, serde_json::to_vec(index).expect("index serde")).map_err(io(&path))
    }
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
    fs::write(&temp, &bytes)?;
    fs::rename(&temp, target)?;
    Ok(())
}

impl WorkflowPersistence for FileWorkflowPersistence {
    fn save(
        &self,
        session_id: &str,
        snapshot: &WorkflowSnapshotData,
    ) -> Result<(), PersistenceError> {
        // 整个 save 在进程内串行：entity 与 index 必须作为一次提交完成，
        // 且并行 sub 的候选快照不会倒序落盘。
        let _guard = self.index_lock.lock().expect("index lock");
        let entity_path = self.entity_path(&snapshot.workflow_id);
        let bytes = serde_json::to_vec(snapshot).map_err(|_| corrupt(&entity_path))?;
        let previous = if entity_path.exists() {
            Some(fs::read(&entity_path).map_err(io(&entity_path))?)
        } else {
            None
        };
        atomic_write(&entity_path, bytes).map_err(io(&entity_path))?;

        let mut index = self.load_index(session_id)?;
        index.register(snapshot.workflow_id.clone(), snapshot.status);
        if let Err(error) = self.store_index(&index) {
            // index 失败 → 回滚 entity 到上一代；新实体则移除，避免
            // load_all 读到未登记的新状态而无法重试。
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

    fn load_context(&self, session_id: &str) -> Result<SessionWorkflowContext, PersistenceError> {
        let _guard = self.index_lock.lock().expect("index lock");
        self.load_index(session_id)
    }

    fn save_context(&self, context: &SessionWorkflowContext) -> Result<(), PersistenceError> {
        let _guard = self.index_lock.lock().expect("index lock");
        self.store_index(context)
    }

    fn load_all(&self, session_id: &str) -> Result<Vec<WorkflowSnapshotData>, PersistenceError> {
        let index = self.load_index(session_id)?;
        let mut snapshots = Vec::new();
        for workflow_id in index.workflow_ids() {
            let path = self.entity_path(workflow_id);
            if !path.exists() {
                // 实体缺失视为损坏（索引引用悬空），fail-closed。
                return Err(corrupt(&path));
            }
            let bytes = fs::read(&path).map_err(io(&path))?;
            let snapshot: WorkflowSnapshotData =
                serde_json::from_slice(&bytes).map_err(|_| corrupt(&path))?;
            if snapshot.workflow_id != *workflow_id {
                return Err(corrupt(&path));
            }
            snapshots.push(snapshot);
        }
        Ok(snapshots)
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
