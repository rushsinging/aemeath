use super::error_map::{map_io, reject_symlink};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};

use crate::{SafePathSegmentData, StorageError, StorageErrorKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SafeStorageFileType {
    RegularFile,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafeStorageEntryData {
    name: SafePathSegmentData,
    file_type: SafeStorageFileType,
}

impl SafeStorageEntryData {
    pub fn name(&self) -> &SafePathSegmentData {
        &self.name
    }

    pub fn file_type(&self) -> SafeStorageFileType {
        self.file_type
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SafeOpenOptions {
    pub read: bool,
    pub append: bool,
}

#[derive(Clone)]
pub struct SafeStorageRoot {
    dir: Arc<Dir>,
}

impl SafeStorageRoot {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, share::error::DomainError> {
        std::fs::create_dir_all(root.as_ref()).map_err(map_io)?;
        let dir = Dir::open_ambient_dir(root.as_ref(), ambient_authority()).map_err(map_io)?;
        Ok(Self { dir: Arc::new(dir) })
    }

    /// 同步读取已提交代的逻辑名称与不可变内容地址，仅用于离线扫描。
    /// 读者遇到待恢复事务或损坏清单时必须跳过该数据集。
    pub fn committed_session_members(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, share::error::DomainError> {
        super::dataset_filesystem::committed_session_members(&self.dir).map_err(Into::into)
    }

    /// 在已有会话锁内复查清理条件。活动写者、未恢复事务和隔离证据均阻止过期清理。
    pub fn cleanup_expired_session(
        &self,
        dry_run: bool,
        still_expired: impl FnOnce() -> bool,
    ) -> Result<bool, share::error::DomainError> {
        super::dataset_filesystem::cleanup_expired_session(&self.dir, dry_run, still_expired)
            .map_err(Into::into)
    }

    pub fn ensure_dir(
        &self,
        segments: &[SafePathSegmentData],
    ) -> Result<SafeStorageDir, share::error::DomainError> {
        let mut current = self.dir.try_clone().map_err(map_io)?;
        for segment in segments {
            reject_symlink(&current, Path::new(segment.as_str()))?;
            match current.create_dir(segment.as_str()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(share::error::DomainError::from(map_io(error))),
            }
            reject_symlink(&current, Path::new(segment.as_str()))?;
            current = current.open_dir(segment.as_str()).map_err(map_io)?;
        }
        Ok(SafeStorageDir {
            dir: Arc::new(current),
        })
    }
}

#[derive(Clone)]
pub struct SafeStorageDir {
    dir: Arc<Dir>,
}

impl SafeStorageDir {
    pub fn open_existing(
        &self,
        name: &SafePathSegmentData,
        options: SafeOpenOptions,
    ) -> Result<std::fs::File, share::error::DomainError> {
        reject_regular_file_symlink(&self.dir, name)?;
        let options = cap_options(options, false);
        self.dir
            .open_with(name.as_str(), &options)
            .map(cap_std::fs::File::into_std)
            .map_err(|error| share::error::DomainError::from(map_io(error)))
    }

    pub fn create_or_open(
        &self,
        name: &SafePathSegmentData,
        options: SafeOpenOptions,
    ) -> Result<std::fs::File, share::error::DomainError> {
        reject_regular_file_symlink(&self.dir, name)?;
        let options = cap_options(options, true);
        let file = self
            .dir
            .open_with(name.as_str(), &options)
            .map(cap_std::fs::File::into_std)
            .map_err(map_io)?;
        reject_regular_file_symlink(&self.dir, name)?;
        Ok(file)
    }

    pub fn entries(&self) -> Result<Vec<SafeStorageEntryData>, share::error::DomainError> {
        let mut entries = Vec::new();
        for entry in self.dir.entries().map_err(map_io)? {
            let entry = entry.map_err(map_io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(name) = SafePathSegmentData::from_str(&name) else {
                continue;
            };
            let metadata = entry.metadata().map_err(map_io)?;
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                continue;
            }
            let file_type = if file_type.is_file() {
                SafeStorageFileType::RegularFile
            } else if file_type.is_dir() {
                SafeStorageFileType::Directory
            } else {
                continue;
            };
            entries.push(SafeStorageEntryData { name, file_type });
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(entries)
    }

    /// 删除目录内的普通文件（GC 收口用）。安全口径与 [`Self::create_or_open`]
    /// 对齐：符号链接、非常规文件一律拒收（`InvalidKey`），文件系统错误按
    /// [`map_io`] 归类；文件不存在返回 `Io` 错误。
    pub fn remove_file(&self, name: &SafePathSegmentData) -> Result<(), share::error::DomainError> {
        reject_regular_file_symlink(&self.dir, name)?;
        self.dir
            .remove_file(name.as_str())
            .map_err(|error| share::error::DomainError::from(map_io(error)))
    }
}

fn cap_options(options: SafeOpenOptions, create: bool) -> OpenOptions {
    let mut result = OpenOptions::new();
    result
        .read(options.read)
        .append(options.append)
        .create(create);
    result
}

fn reject_regular_file_symlink(dir: &Dir, name: &SafePathSegmentData) -> Result<(), StorageError> {
    reject_symlink(dir, Path::new(name.as_str()))?;
    match dir.symlink_metadata(name.as_str()) {
        Ok(metadata) if !metadata.file_type().is_file() => Err(StorageError::new(
            StorageErrorKind::InvalidKey,
            "目标不是普通文件",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io(error)),
    }
}
#[cfg(test)]
#[path = "safe_storage_root_tests.rs"]
mod tests;
