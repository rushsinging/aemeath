//! 本次持有 dataset 排他锁期间的校验结果。每次提交都从正文重新取证，
//! 只在同一次发布后的复核中复用。恢复、提升、显式读取不使用此记录。

use super::{dataset_member_mismatch, map_io, proto, DatasetManifestMemberRecord, StorageError};
use cap_std::fs::Dir;
use std::path::Path;

#[derive(Default)]
pub(super) struct VerifiedContent {
    #[cfg(unix)]
    entries: std::collections::HashMap<String, (FileVersion, String)>,
}

#[cfg(unix)]
#[derive(Copy, Clone, Eq, PartialEq)]
struct FileVersion {
    device: u64,
    inode: u64,
    size: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

#[cfg(unix)]
impl From<&cap_std::fs::Metadata> for FileVersion {
    fn from(meta: &cap_std::fs::Metadata) -> Self {
        use cap_std::fs::MetadataExt;
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
        }
    }
}

impl VerifiedContent {
    /// 旧档没有共享内容地址。转换整代，保证替换掉的成员仍可从 previous 恢复。
    pub(super) fn migrate_legacy(
        &mut self,
        dir: &Dir,
        members: &Dir,
        current: &super::DatasetManifestData,
        record: &mut super::DatasetManifestRecord,
    ) -> Result<(), StorageError> {
        if record.成员集合.is_empty()
            || (!record.成员证据.is_empty()
                && record
                    .成员证据
                    .iter()
                    .all(|entry| !entry.内容摘要.is_empty()))
        {
            return Ok(());
        }
        if record
            .成员证据
            .iter()
            .any(|entry| !entry.内容摘要.is_empty())
        {
            return Err(dataset_member_mismatch());
        }
        let blobs = Path::new(super::PRIMARY_DIR).join(super::BLOBS_DIR);
        record.成员证据.clear();
        for name in current.members() {
            let reference = current
                .member_evidence(name)
                .ok_or_else(dataset_member_mismatch)?;
            let bytes = proto::read_file(dir, &blobs.join(name.as_str()))?
                .ok_or_else(dataset_member_mismatch)?;
            if bytes.len() as u64 != reference.byte_len()
                || super::revision_member_digest(&bytes) != *reference.member_digest()
            {
                return Err(dataset_member_mismatch());
            }
            let entry = DatasetManifestMemberRecord {
                名称: name.as_str().to_string(),
                字节数: reference.byte_len(),
                修订摘要: proto::encode_revision(reference.member_digest()),
                内容摘要: proto::digest_bytes(&bytes),
            };
            let path = Path::new(&entry.内容摘要);
            if !proto::exists(members, path)? {
                proto::write_new_file(members, path, &bytes)?;
            }
            self.verify(members, &entry)?;
            record.成员证据.push(entry);
        }
        record.地址校验 = Some(record.address_checksum());
        proto::sync_dir(members)
    }

    /// 在已打开的共享目录中按单段内容地址取证。发布后重新打开目录，
    /// 文件身份、长度或任一摘要不能对齐时必须重新读取或拒绝。
    pub(super) fn verify(
        &mut self,
        members: &Dir,
        member: &DatasetManifestMemberRecord,
    ) -> Result<(), StorageError> {
        if !proto::is_content_address(&member.内容摘要) {
            return Err(dataset_member_mismatch());
        }
        let path = Path::new(&member.内容摘要);
        let meta = members.symlink_metadata(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                dataset_member_mismatch()
            } else {
                map_io(error)
            }
        })?;
        if !meta.is_file() || meta.len() != member.字节数 {
            return Err(dataset_member_mismatch());
        }
        #[cfg(unix)]
        let version = FileVersion::from(&meta);
        #[cfg(unix)]
        if self
            .entries
            .get(&member.内容摘要)
            .is_some_and(|(checked, digest)| *checked == version && digest == &member.修订摘要)
        {
            return Ok(());
        }
        let file = members.open(path).map_err(map_io)?;
        let bytes = proto::read_open_file(&file, path)?;
        if bytes.len() as u64 != member.字节数
            || proto::digest_bytes(&bytes) != member.内容摘要
            || proto::revision_member_digest_hex(&bytes) != member.修订摘要
        {
            return Err(dataset_member_mismatch());
        }
        #[cfg(unix)]
        if version.inode != 0
            && version.changed.1 > 0
            && FileVersion::from(&file.metadata().map_err(map_io)?) == version
        {
            self.entries
                .insert(member.内容摘要.clone(), (version, member.修订摘要.clone()));
        }
        Ok(())
    }
}
