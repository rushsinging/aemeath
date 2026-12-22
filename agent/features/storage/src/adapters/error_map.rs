//! adapter 层 I/O 与路径安全错误映射单点（#1865 D）。
//!
//! 原四份 `map_io`、三份 `reject_symlink`、两份 `map_sync`/`map_lock_io`、
//! 一份 `map_durability` 分散在 blob/dataset protocol 与文件系统 adapter 内，
//! 文案与严格度漂移。收敛于此：kind 判定（PermissionDenied → Io）与无跟随
//! 校验逻辑只维护一份，adapter 侧只保留业务上下文。

use crate::domain::{StorageError, StorageErrorKind};
use cap_std::fs::Dir;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Clone, Copy)]
enum IoFailure {
    OutOfSpace,
    ReadOnly,
    PermissionDenied,
    Device,
    Other,
}

fn classify_io(error: &std::io::Error) -> IoFailure {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => IoFailure::OutOfSpace,
        ErrorKind::ReadOnlyFilesystem => IoFailure::ReadOnly,
        ErrorKind::PermissionDenied => IoFailure::PermissionDenied,
        _ if is_device_error(error) => IoFailure::Device,
        _ => IoFailure::Other,
    }
}

/// Unix 设备级失败（EIO/ENXIO/ENODEV）在标准库中可能折叠为 Other，
/// 用稳定 errno 区分设备不可用，避免误报为普通未知 I/O。
fn is_device_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(error.raw_os_error(), Some(5 | 6 | 19))
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn io_failure_message(error: &std::io::Error) -> (StorageErrorKind, String) {
    match classify_io(error) {
        IoFailure::OutOfSpace => (
            StorageErrorKind::Io,
            format!("存储空间不足，无法完成写入：{error}"),
        ),
        IoFailure::ReadOnly => (
            StorageErrorKind::Io,
            format!("存储设备为只读，无法完成写入：{error}"),
        ),
        IoFailure::PermissionDenied => (
            StorageErrorKind::PermissionDenied,
            format!("存储权限不足，无法访问存储：{error}"),
        ),
        IoFailure::Device => (
            StorageErrorKind::Io,
            format!("存储设备故障或不可用：{error}"),
        ),
        IoFailure::Other => (StorageErrorKind::Io, format!("存储 I/O 失败：{error}")),
    }
}

fn durability_failure(error: std::io::Error) -> StorageError {
    match classify_io(&error) {
        IoFailure::OutOfSpace => StorageError::new(
            StorageErrorKind::Io,
            format!("存储空间不足，无法完成持久化同步：{error}"),
        ),
        IoFailure::ReadOnly => StorageError::new(
            StorageErrorKind::Io,
            format!("存储设备为只读，无法完成持久化同步：{error}"),
        ),
        IoFailure::PermissionDenied => StorageError::new(
            StorageErrorKind::PermissionDenied,
            format!("存储权限不足，无法完成持久化同步：{error}"),
        ),
        IoFailure::Device => StorageError::new(
            StorageErrorKind::Io,
            format!("存储设备故障或不可用，无法完成持久化同步：{error}"),
        ),
        IoFailure::Other => StorageError::new(
            StorageErrorKind::UnsupportedDurability,
            format!("当前平台无法兑现持久性要求：{error}"),
        ),
    }
}

/// 通用 I/O 错误映射：权限拒绝单独成类，其余归 Io；空余不足、只读、
/// 设备故障给出可操作的用户提示。
pub(super) fn map_io(error: std::io::Error) -> StorageError {
    let (kind, message) = io_failure_message(&error);
    StorageError::new(kind, message)
}

/// 锁文件 I/O 错误映射。
pub(super) fn map_lock_io(error: std::io::Error) -> StorageError {
    let failure = classify_io(&error);
    let kind = if matches!(failure, IoFailure::PermissionDenied) {
        StorageErrorKind::PermissionDenied
    } else {
        StorageErrorKind::Io
    };
    let message = match failure {
        IoFailure::OutOfSpace => format!("存储键锁获取失败（存储空间不足）：{error}"),
        IoFailure::ReadOnly => format!("存储键锁获取失败（存储设备为只读）：{error}"),
        IoFailure::PermissionDenied => format!("存储键锁获取失败（存储权限不足）：{error}"),
        IoFailure::Device => format!("存储键锁获取失败（存储设备故障或不可用）：{error}"),
        IoFailure::Other => format!("存储键锁获取失败：{error}"),
    };
    StorageError::new(kind, message)
}

/// fsync 类错误映射：资源/权限/设备故障保留具体分类，其余平台不支持场景
/// 仍折叠为 UnsupportedDurability。
pub(super) fn map_sync(error: std::io::Error) -> StorageError {
    durability_failure(error)
}

/// 持久性要求错误映射（blob/dataset 共用）。
pub(super) fn map_durability(error: std::io::Error) -> StorageError {
    durability_failure(error)
}

/// 无跟随符号链接校验：目标存在且为 symlink → InvalidKey；不存在 → 放行；
/// 其他 I/O 错误照常上抛（不吞错）。
pub(super) fn reject_symlink(dir: &Dir, path: &Path) -> Result<(), StorageError> {
    match dir.symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(StorageError::new(
            StorageErrorKind::InvalidKey,
            "目标路径是符号链接",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io(error)),
    }
}
