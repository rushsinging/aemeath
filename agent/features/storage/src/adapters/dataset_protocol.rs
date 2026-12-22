//! #983 数据集事务的私有磁盘协议。
//!
//! 本模块只负责 manifest 记录与事务 journal 的 serde 编解码，以及若干受
//! cap-std 约束的文件读写工具。协议本身独立于 blob 协议，不复用 AtomicBlobPort。
//!
//! 磁盘布局（每个 DatasetKeyData 一个目录）：
//! - `dataset.lock`            每 DatasetKeyData 的 OS 排他锁文件
//! - `members/<内容摘要>`       跨代共享的不可变成员内容
//! - `primary/manifest.json`   当前代完整清单或会话增量日志的提交头
//! - `primary/session.wal`     会话检查点与增量记录，仅提交头确认的前缀有效
//! - `previous/manifest.json`  完整清单模式下的上一代，日志模式由最后一次增量还原
//! - `journal.json`            事务 journal（阶段：已准备 → 已提交）
//! - `.stage-<随机数>/members`  本次新增内容暂存区
//!
//! 完整清单或已提交日志确定成员集合，一致性读取按内容摘要从共享 member store 取回字节。
//! 旧版 `primary|previous/blobs/<成员>` 仅用于首次增量提交时迁移。

pub(crate) use super::constants::{
    BLOBS_DIR, CORRUPTION_MARKER, JOURNAL_FILE, LOCK_FILE, MANIFEST_FILE, MEMBERS_DIR,
    PREVIOUS_DIR, PREVIOUS_NEXT_DIR, PRIMARY_DIR,
};
use super::error_map::{map_io, map_sync, reject_symlink};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{SafePathSegmentData, StorageError, StorageErrorKind};

/// 事务日志发布「已准备」即为逻辑提交点，后续故障按日志前滚。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum JournalPhase {
    #[serde(rename = "已准备")]
    Prepared,
    #[serde(rename = "已提交")]
    Committed,
}

/// 事务种类，供未来 crash recovery 区分前滚语义。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum JournalKind {
    #[serde(rename = "完整替换提交")]
    Commit,
    #[serde(rename = "提升上一代")]
    PromotePrevious,
}

/// 事务 journal 中记录的单个成员：名称 + 新字节的证据摘要 + 字节数 + 修订摘要。
///
/// - `摘要`：`digest_bytes` 领域摘要，恢复时判定 stage / 已发布成员字节是否与已提交
///   的新代一致（物理证据校验）。
/// - `字节数` 与 `修订摘要`：`revision_member_digest`（同 atomic_dataset
///   `MEMBER_BYTES_DOMAIN`），使得恢复时无需原始字节即可用「canonical 名称 + 字节数 +
///   成员摘要」精确重算 `DatasetRevisionData`，据此语义校验 journal 记录的修订号是否自洽。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct JournalMember {
    #[serde(rename = "名称")]
    pub 名称: String,
    #[serde(rename = "摘要")]
    pub 摘要: String,
    #[serde(rename = "字节数")]
    pub 字节数: u64,
    #[serde(rename = "修订摘要")]
    pub 修订摘要: String,
}

/// 事务 journal 的私有持久化 schema（字段为中文）。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct DatasetJournal {
    #[serde(rename = "随机数")]
    pub 随机数: String,
    #[serde(rename = "操作")]
    pub 操作: JournalKind,
    #[serde(rename = "旧修订号")]
    pub 旧修订号: String,
    #[serde(rename = "新修订号")]
    pub 新修订号: String,
    #[serde(rename = "成员集合")]
    pub 成员集合: Vec<JournalMember>,
    #[serde(rename = "阶段")]
    pub 阶段: JournalPhase,
}

/// manifest 中持久化的单成员复用证据。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct DatasetManifestMemberRecord {
    #[serde(rename = "名称")]
    pub 名称: String,
    #[serde(rename = "字节数")]
    pub 字节数: u64,
    #[serde(rename = "修订摘要")]
    pub 修订摘要: String,
    #[serde(default, rename = "内容摘要")]
    pub 内容摘要: String,
}

impl From<&DatasetManifestMemberRecord> for JournalMember {
    fn from(member: &DatasetManifestMemberRecord) -> Self {
        Self {
            名称: member.名称.clone(),
            摘要: member.内容摘要.clone(),
            字节数: member.字节数,
            修订摘要: member.修订摘要.clone(),
        }
    }
}

/// manifest 的私有持久化 schema（字段为中文）。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct DatasetManifestRecord {
    #[serde(rename = "修订号")]
    pub 修订号: String,
    #[serde(rename = "成员集合")]
    pub 成员集合: Vec<String>,
    #[serde(default, rename = "成员证据")]
    pub 成员证据: Vec<DatasetManifestMemberRecord>,
    // 旧清单没有这个字段。逻辑修订号只覆盖成员名称、长度和修订摘要，
    // 新清单另将每个内容地址与相应成员绑定，局部更新无需读取历史正文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub 地址校验: Option<String>,
}

impl DatasetManifestRecord {
    pub(super) fn address_checksum(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"aemeath.storage.dataset.addresses.v1\0");
        digest.update(self.修订号.as_bytes());
        for entry in &self.成员证据 {
            digest.update((entry.名称.len() as u64).to_le_bytes());
            digest.update(entry.名称.as_bytes());
            digest.update(entry.字节数.to_le_bytes());
            digest.update(entry.修订摘要.as_bytes());
            digest.update(entry.内容摘要.as_bytes());
        }
        encode_revision(&digest.finalize().into())
    }
}

/// 将 32 字节修订号编码为十六进制字符串。
pub(super) fn encode_revision(bytes: &[u8; 32]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        write!(&mut hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    hex
}

/// 将十六进制字符串复原为 32 字节修订号。
pub(super) fn decode_revision(hex: &str) -> Result<[u8; 32], StorageError> {
    if !is_hex64(hex) {
        return Err(StorageError::new(
            StorageErrorKind::Io,
            "manifest 修订号格式非法",
        ));
    }
    let mut bytes = [0u8; 32];
    for (index, slot) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *slot = u8::from_str_radix(&hex[start..start + 2], 16) // allow unsafe_text_op: hex is ASCII fixed 2-byte window
            .map_err(|_| StorageError::new(StorageErrorKind::Io, "manifest 修订号编码损坏"))?;
    }
    Ok(bytes)
}

/// 是否为恰好 64 位十六进制字符（大小写皆可）。
pub(super) fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 内容文件名只有小写规范形式。大小写不敏感的卷上别名不能作为回收依据。
pub(super) fn is_content_address(value: &str) -> bool {
    is_hex64(value) && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

/// 在任何路径拼接之前，对已解码的 journal 做纯结构语义校验。
///
/// 任一不合法即返回 `Err(())`，调用方据此触发 `InvalidJournal` 隔离，且不得先
/// 用 journal 中的任何字段拼接/解析磁盘路径。校验项：
/// - 随机数：安全路径段（无 `/`、`\`、`..`、前导点、`\0`）；
/// - 旧/新修订号：恰好 64 位十六进制；
/// - 成员集合：名称为安全路径段、摘要 64 位十六进制、按名称严格升序且无重复。
pub(super) fn validate_journal_structure(journal: &DatasetJournal) -> Result<(), ()> {
    if SafePathSegmentData::from_str(&journal.随机数).is_err() {
        return Err(());
    }
    if !is_hex64(&journal.旧修订号) || !is_hex64(&journal.新修订号) {
        return Err(());
    }
    let mut previous: Option<&str> = None;
    for member in &journal.成员集合 {
        if SafePathSegmentData::from_str(&member.名称).is_err() {
            return Err(());
        }
        if !is_content_address(&member.摘要) || !is_hex64(&member.修订摘要) {
            return Err(());
        }
        if let Some(prev) = previous {
            if prev >= member.名称.as_str() {
                // 非严格升序或存在重复名称。
                return Err(());
            }
        }
        previous = Some(member.名称.as_str());
    }
    Ok(())
}

/// 目标是否存在（非符号链接才允许）。
pub(super) fn exists(dir: &Dir, path: &Path) -> Result<bool, StorageError> {
    match dir.symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(StorageError::new(
            StorageErrorKind::InvalidKey,
            "数据集协议目标是符号链接",
        )),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(map_io(error)),
    }
}

/// 以 create_new 写入一个全新文件（拒绝符号链接）。
pub(super) fn write_new_file(dir: &Dir, path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    SyncMode::Full.write_new_file(dir, path, bytes)
}

#[derive(Clone, Copy)]
pub(super) enum SyncMode {
    Full,
    ProcessCrashSafe,
}

impl SyncMode {
    pub(super) fn sync(self, handle: &cap_std::fs::File) -> Result<(), StorageError> {
        // Darwin 的 sync_all 还会刷新设备写缓存。热更新使用 POSIX fsync，
        // 同步文件和目录项，满足进程崩溃恢复契约；不声称提供断电保证。
        #[cfg(target_os = "macos")]
        if matches!(self, Self::ProcessCrashSafe) {
            return rustix::fs::fsync(handle).map_err(|error| map_sync(error.into()));
        }
        handle.sync_all().map_err(map_sync)
    }

    pub(super) fn write_new_file(
        self,
        dir: &Dir,
        path: &Path,
        bytes: &[u8],
    ) -> Result<(), StorageError> {
        reject_symlink(dir, path)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = dir.open_with(path, &options).map_err(map_io)?;
        file.write_all(bytes).map_err(map_io)?;
        self.sync(&file)
    }

    pub(super) fn sync_dir(self, dir: &Dir) -> Result<(), StorageError> {
        self.sync(&dir.open(".").map_err(map_io)?)
    }

    pub(super) fn sync_subdir(self, dir: &Dir, path: &Path) -> Result<(), StorageError> {
        reject_symlink(dir, path)?;
        self.sync(&dir.open(path).map_err(map_io)?)
    }

    pub(super) fn write_journal(
        self,
        dir: &Dir,
        journal: &DatasetJournal,
    ) -> Result<(), StorageError> {
        let bytes = serde_json::to_vec(journal).map_err(|error| {
            StorageError::new(StorageErrorKind::Io, format!("事务日志编码失败：{error}"))
        })?;
        let stage = PathBuf::from(format!(".journal-{}", journal.随机数));
        let target = Path::new(JOURNAL_FILE);
        let _ = dir.remove_file(&stage);
        self.write_new_file(dir, &stage, &bytes)?;
        reject_symlink(dir, target)?;
        dir.rename(&stage, dir, target).map_err(map_io)
    }
}

#[cfg(test)]
std::thread_local! {
    pub(super) static MEMBER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 读取整个文件字节（拒绝符号链接）。
pub(super) fn read_file(dir: &Dir, path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    reject_symlink(dir, path)?;
    let file = match dir.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(map_io(error)),
    };
    read_open_file(&file, path).map(Some)
}

pub(super) fn read_open_file(
    mut file: &cap_std::fs::File,
    _path: &Path,
) -> Result<Vec<u8>, StorageError> {
    #[cfg(test)]
    if _path.starts_with(MEMBERS_DIR) || _path.to_str().is_some_and(is_hex64) {
        MEMBER_READS.set(MEMBER_READS.get() + 1);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(map_io)?;
    Ok(bytes)
}

pub(super) fn encode_manifest(record: &DatasetManifestRecord) -> Result<Vec<u8>, StorageError> {
    serde_json::to_vec(record).map_err(|error| {
        StorageError::new(StorageErrorKind::Io, format!("manifest 编码失败：{error}"))
    })
}

/// 原子写入 manifest：暂存文件 + rename。
pub(super) fn write_manifest(
    dir: &Dir,
    gen_dir: &Path,
    record: &DatasetManifestRecord,
    nonce: &str,
) -> Result<(), StorageError> {
    let bytes = encode_manifest(record)?;
    let stage = gen_dir.join(format!(".manifest-{nonce}"));
    let target = gen_dir.join(MANIFEST_FILE);
    let _ = dir.remove_file(&stage);
    write_new_file(dir, &stage, &bytes)?;
    reject_symlink(dir, &target)?;
    dir.rename(&stage, dir, &target).map_err(map_io)?;
    Ok(())
}

/// 读取某代 manifest 记录。
pub(super) fn read_manifest(
    dir: &Dir,
    gen_dir: &Path,
) -> Result<Option<DatasetManifestRecord>, StorageError> {
    let path = gen_dir.join(MANIFEST_FILE);
    let Some(bytes) = read_file(dir, &path)? else {
        return Ok(None);
    };
    decode_manifest(&bytes).map(Some)
}

pub(super) fn decode_manifest(bytes: &[u8]) -> Result<DatasetManifestRecord, StorageError> {
    let record: DatasetManifestRecord = serde_json::from_slice(bytes)
        .map_err(|_| StorageError::new(StorageErrorKind::Io, "manifest 损坏且无法解码"))?;
    if record
        .成员证据
        .iter()
        .any(|entry| !entry.内容摘要.is_empty() && !is_content_address(&entry.内容摘要))
        || record
            .地址校验
            .as_ref()
            .is_some_and(|expected| expected != &record.address_checksum())
    {
        return Err(StorageError::new(
            StorageErrorKind::Io,
            "manifest 成员内容地址与清单不符",
        ));
    }
    Ok(record)
}

/// 写入事务 journal：暂存文件 + rename。
pub(super) fn write_journal(dir: &Dir, journal: &DatasetJournal) -> Result<(), StorageError> {
    SyncMode::Full.write_journal(dir, journal)
}

/// 读取事务 journal（若存在）。
///
/// 返回 `Ok(None)` 表示无 journal；`Ok(Some(Ok(_)))` 表示可解析；
/// `Ok(Some(Err(_)))` 表示 journal 存在但无法解码（应触发 InvalidJournal 隔离）。
#[allow(clippy::type_complexity)]
pub(super) fn read_journal_raw(
    dir: &Dir,
) -> Result<Option<Result<DatasetJournal, ()>>, StorageError> {
    let path = PathBuf::from(JOURNAL_FILE);
    let Some(bytes) = read_file(dir, &path)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&bytes).map_err(|_| ())))
}

/// 是否存在已隔离的 journal 证据。
///
/// `.corrupt` journal 本身是一次未被显式处置的持久损坏屏障；即使活动 journal 已经
/// 不在原位，恢复也不得把它误判为「无事务」并清理/打开 primary。
pub(super) fn has_corrupt_journal(dir: &Dir) -> Result<bool, StorageError> {
    let prefix = format!("{JOURNAL_FILE}.corrupt.");
    for entry in dir.entries().map_err(map_io)? {
        let name = entry.map_err(map_io)?.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 计算数据集成员字节的十六进制摘要（与 blob 协议独立的领域分隔符）。
pub(super) fn digest_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"aemeath.storage.dataset.member.digest.v1\0");
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    encode_revision(&hasher.finalize().into())
}

/// 读取文件并计算摘要；文件缺失返回 `Ok(None)`。
pub(super) fn digest_file(dir: &Dir, path: &Path) -> Result<Option<String>, StorageError> {
    match read_file(dir, path)? {
        Some(bytes) => Ok(Some(digest_bytes(&bytes))),
        None => Ok(None),
    }
}

/// 计算成员字节参与 `DatasetRevisionData` 运算的领域摘要（十六进制），与
/// atomic_dataset `MEMBER_BYTES_DOMAIN` 算法一致。持久化进 journal 后，恢复时无需
/// 原始字节即可精确重算修订号。
pub(super) fn revision_member_digest_hex(bytes: &[u8]) -> String {
    encode_revision(&crate::domain::revision_member_digest(bytes))
}

/// 删除事务 journal。
pub(super) fn remove_journal(dir: &Dir) -> Result<(), StorageError> {
    match dir.remove_file(JOURNAL_FILE) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io(error)),
    }
}

/// sync 数据集目录，落实 rename 等元数据变更。
pub(super) fn sync_dir(dir: &Dir) -> Result<(), StorageError> {
    let mut options = OpenOptions::new();
    options.read(true);
    dir.open_with(".", &options)
        .and_then(|handle| handle.sync_all())
        .map_err(map_sync)
}

/// no-follow 打开子目录并 `sync_all`，落实其内部条目的元数据变更。
///
/// 先 `reject_symlink` 保证不跟随符号链接；子目录缺失（`NotFound`）视为无需 sync。
pub(super) fn sync_subdir(dir: &Dir, path: &Path) -> Result<(), StorageError> {
    reject_symlink(dir, path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    match dir.open_with(path, &options) {
        Ok(handle) => handle.sync_all().map_err(map_sync),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io(error)),
    }
}
