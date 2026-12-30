//! 检查点仅变更物理表示。主清单切换前，两代都从原日志读取。
//! 切换后 previous 与 primary 都已完整，遗留日志不再参与读取。
use super::{
    map_io, proto, read_index, reject_symlink, remove_if_present, replace_manifest, Dir,
    FaultPoint, FileSystemDatasetAdapter, Index, Path, StorageError, StorageErrorKind,
    PREVIOUS_DIR, PRIMARY_DIR, SESSION_LOG,
};
use crate::adapters::constants::{SESSION_LOCK_POLL, SESSION_LOCK_WAIT};
use crate::adapters::error_map::map_lock_io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(in crate::adapters::dataset_filesystem) fn lock_session(
    lock: &std::fs::File,
) -> Result<(), StorageError> {
    let start = std::time::Instant::now();
    loop {
        match fs2::FileExt::try_lock_exclusive(lock) {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
            {
                if start.elapsed() >= SESSION_LOCK_WAIT {
                    return Err(StorageError::new(
                        StorageErrorKind::LockTimeout,
                        "等待会话存储锁超时，当前操作未提交，请稍后重试",
                    ));
                }
                std::thread::sleep(SESSION_LOCK_POLL);
            }
            Err(error) => return Err(map_lock_io(error)),
        }
    }
}

impl FileSystemDatasetAdapter {
    pub(in crate::adapters::dataset_filesystem) fn checkpoint_session(
        &self,
        dir: &Dir,
    ) -> Result<(), StorageError> {
        if let Some(index) = read_index(dir, Some(&self.wal_index))? {
            self.materialize(dir, &index)?;
        } else {
            // 上次在首笔发布前，或在检查点切换主清单后中断。
            remove_if_present(dir, &Path::new(PRIMARY_DIR).join(SESSION_LOG))?;
        }
        Ok(())
    }

    pub(super) fn materialize(&self, dir: &Dir, index: &Index) -> Result<(), StorageError> {
        let sync = proto::SyncMode::ProcessCrashSafe;
        reject_symlink(dir, Path::new(PREVIOUS_DIR))?;
        reject_symlink(dir, Path::new(PRIMARY_DIR))?;
        dir.create_dir_all(PREVIOUS_DIR).map_err(map_io)?;
        let previous = dir.open_dir(PREVIOUS_DIR).map_err(map_io)?;
        let primary = dir.open_dir(PRIMARY_DIR).map_err(map_io)?;
        replace_manifest(&previous, &proto::encode_manifest(&index.record(true))?)?;
        sync.sync_dir(&previous)?;
        sync.sync_dir(dir)?;
        self.inject_fault(&FaultPoint::WalCheckpointPrevious)?;
        replace_manifest(&primary, &proto::encode_manifest(&index.record(false))?)?;
        sync.sync_dir(&primary)?;
        self.inject_fault(&FaultPoint::WalCheckpointPrimary)?;
        remove_if_present(&primary, Path::new(SESSION_LOG))?;
        sync.sync_dir(&primary)
    }
}

/// 每个 adapter 最多一个后台检查点。已有任务时下一次写入在锁内兜底，
/// 因而进程退出、临时故障或后台任务饿死都不会造成日志无界增长。
#[derive(Default)]
pub(in crate::adapters::dataset_filesystem) struct Maintenance(Arc<AtomicBool>);

struct Permit(Arc<AtomicBool>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Maintenance {
    pub(super) fn request(&self, dir: &Dir) {
        if self.0.swap(true, Ordering::AcqRel) {
            return;
        }
        let permit = Permit(Arc::clone(&self.0));
        let Ok(dir) = dir.try_clone() else {
            return;
        };
        let worker = std::thread::Builder::new().name("session-checkpoint".into()).spawn(move || {
            let _permit = permit;
            if let Err(error) = compact_if_due(&dir) {
                log::warn!(target:crate::LOG_TARGET, "会话检查点延后，将在下一次写入前重试：{error}");
            }
        });
        if let Err(error) = worker {
            log::warn!(target:crate::LOG_TARGET, "会话检查点线程创建失败：{error}");
        }
    }
}

fn existing_lock(dir: &Dir) -> Result<std::fs::File, StorageError> {
    // 仅打开原有锁文件，避免已清空的数据集被后台任务重新创建。
    reject_symlink(dir, Path::new(proto::LOCK_FILE))?;
    dir.open_with(
        proto::LOCK_FILE,
        cap_std::fs::OpenOptions::new().read(true).write(true),
    )
    .map(cap_std::fs::File::into_std)
    .map_err(map_io)
}

/// 过期清理不负责恢复。遇到待恢复事务或隔离现场，连预览都必须跳过。
pub(in crate::adapters) fn cleanup_expired_session(
    dir: &Dir,
    dry_run: bool,
    still_expired: impl FnOnce() -> bool,
) -> Result<bool, StorageError> {
    let lock = existing_lock(dir)?;
    if let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
        if error.kind() == std::io::ErrorKind::WouldBlock
            || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
        {
            return Ok(false);
        }
        return Err(map_lock_io(error));
    }
    let _guard = super::super::DatasetLock(lock);
    for entry in dir.entries().map_err(map_io)? {
        let entry = entry.map_err(map_io)?;
        let name = entry.file_name();
        if name == proto::LOCK_FILE {
            continue;
        }
        if !matches!(
            name.to_str(),
            Some(PRIMARY_DIR | PREVIOUS_DIR | proto::MEMBERS_DIR)
        ) || !entry.file_type().map_err(map_io)?.is_dir()
        {
            return Ok(false);
        }
    }
    if !still_expired() {
        return Ok(false);
    }
    let adapter = FileSystemDatasetAdapter::from_dir(dir.try_clone().map_err(map_io)?);
    for generation in [PRIMARY_DIR, PREVIOUS_DIR] {
        if let Some(record) = adapter.read_record(dir, generation)? {
            super::manifest_from_record(dir, generation, &record)?;
        } else if generation == PRIMARY_DIR || proto::exists(dir, Path::new(generation))? {
            return Ok(false);
        }
    }
    if !dry_run {
        FileSystemDatasetAdapter::clear_session_locked(dir, false)?;
    }
    Ok(true)
}

fn compact_if_due(dir: &Dir) -> Result<(), StorageError> {
    let lock = existing_lock(dir)?;
    lock_session(&lock)?;
    let _guard = super::super::DatasetLock(lock);
    let adapter = FileSystemDatasetAdapter::from_dir(dir.try_clone().map_err(map_io)?);
    adapter.recover(dir)?;
    if let Some(index) = read_index(dir, None)? {
        if index.full() {
            adapter.materialize(dir, &index)?;
            adapter.collect_orphan_member_content_best_effort(dir);
        }
    }
    Ok(())
}
