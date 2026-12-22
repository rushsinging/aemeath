//! 只替换活跃成员，历史正文保留在不可变内容目录中。
//! 已绑定内容地址的会话走增量日志，旧档升级与其他数据集沿用 Prepared 协议。
use super::{
    dataset_member_mismatch, manifest_from_record, manifest_record_from_journal, map_io, proto,
    reject_symlink, DatasetCommitReceiptData, DatasetJournal, DatasetKeyData,
    DatasetManifestMemberRecord, DatasetManifestRecord, DatasetMemberData, DatasetRevisionData,
    Dir, FileSystemDatasetAdapter, JournalKind, JournalMember, JournalPhase, Path, StorageError,
    StorageErrorKind, Uuid, VerifiedContent, MEMBERS_DIR, PREVIOUS_DIR, PRIMARY_DIR,
};
use std::collections::HashSet;

/// 最近一代的索引，命中须锁内逐字节对照磁盘清单。它不为任何历史正文背书。
pub(super) struct PatchBase {
    pub key: DatasetKeyData,
    pub encoded: Vec<u8>,
    pub entries: Vec<JournalMember>,
    pub revision: DatasetRevisionData,
    pub displaced: Vec<String>,
}

pub(super) struct Publication<'a> {
    pub previous: Option<Vec<u8>>,
    pub new_members: Vec<&'a DatasetMemberData>,
    pub journal: DatasetJournal,
    pub record: DatasetManifestRecord,
    pub new_revision: DatasetRevisionData,
    pub verification: Verification,
}

pub(super) enum Verification {
    Complete(VerifiedContent),
    Changed {
        retired: Vec<String>,
        cache: PatchBase,
    },
}

impl Verification {
    pub(super) fn sync_mode(&self) -> proto::SyncMode {
        match self {
            Self::Complete(_) => proto::SyncMode::Full,
            Self::Changed { .. } => proto::SyncMode::ProcessCrashSafe,
        }
    }

    pub(super) fn verify(
        &mut self,
        dir: &Dir,
        all: &DatasetManifestRecord,
        changed: &[&DatasetManifestMemberRecord],
    ) -> Result<(), StorageError> {
        match self {
            Self::Complete(verified) => all
                .成员证据
                .iter()
                .try_for_each(|entry| verified.verify(dir, entry)),
            Self::Changed { .. } => {
                let mut verified = VerifiedContent::default();
                changed
                    .iter()
                    .try_for_each(|entry| verified.verify(dir, entry))
            }
        }
    }

    pub(super) fn collect(&self, adapter: &FileSystemDatasetAdapter, dir: &Dir) {
        match self {
            Self::Complete(_) => adapter.collect_orphan_member_content_best_effort(dir),
            Self::Changed { retired, .. } => {
                for digest in retired {
                    let path = Path::new(MEMBERS_DIR).join(digest);
                    if matches!(proto::exists(dir, &path), Ok(true))
                        && dir.remove_file(&path).is_err()
                    {
                        log::warn!(target: crate::LOG_TARGET, "dataset_orphan_collection_pending");
                    }
                }
            }
        }
    }
}

/// 只对本次实际暂存的字节去重。地址命中时仍必须校验对应文件。
pub(super) fn stage_members<'a>(
    dir: &Dir,
    stage: &Path,
    record: &'a DatasetManifestRecord,
    members: &[&DatasetMemberData],
    sync: proto::SyncMode,
) -> Result<Vec<&'a DatasetManifestMemberRecord>, StorageError> {
    let mut staged = HashSet::with_capacity(members.len());
    let mut pending = Vec::with_capacity(members.len());
    for member in members {
        let index = record
            .成员证据
            .binary_search_by(|entry| entry.名称.as_str().cmp(member.name().as_str()))
            .map_err(|_| dataset_member_mismatch())?;
        let entry = &record.成员证据[index];
        pending.push(entry);
        let digest = &entry.内容摘要;
        if !staged.insert(digest) {
            continue;
        }
        let stored = Path::new(MEMBERS_DIR).join(digest);
        if proto::exists(dir, &stored)? {
            if proto::digest_file(dir, &stored)?.as_ref() != Some(digest) {
                return Err(dataset_member_mismatch());
            }
        } else {
            sync.write_new_file(dir, &stage.join(digest), member.bytes())?;
        }
    }
    Ok(pending)
}

impl PatchBase {
    fn load(
        dir: &Dir,
        key: &DatasetKeyData,
        expected: &DatasetRevisionData,
        encoded: &[u8],
    ) -> Result<Self, StorageError> {
        let mut record = proto::decode_manifest(encoded)?;
        let current = manifest_from_record(dir, PRIMARY_DIR, &record)?;
        if current.revision() != expected {
            return Err(stale());
        }
        let members = dir.open_dir(MEMBERS_DIR).map_err(map_io)?;
        let mut verified = VerifiedContent::default();
        verified.migrate_legacy(dir, &members, &current, &mut record)?;
        // 已有共享正文但尚未绑定地址的旧档需要一次完整校验。只有通过后
        // 才能把这份清单保留为 previous，避免将错误地址带入两代并误回收。
        if record.地址校验.is_none() {
            for entry in &record.成员证据 {
                verified.verify(&members, entry)?;
            }
            record.地址校验 = Some(record.address_checksum());
        }
        let mut entries = Vec::with_capacity(current.members().len());
        for (entry, name) in record.成员证据.iter().zip(current.members()) {
            if entry.名称 != name.as_str() || !proto::is_content_address(&entry.内容摘要) {
                return Err(dataset_member_mismatch());
            }
            entries.push(JournalMember::from(entry));
        }
        if entries.len() != current.members().len()
            || super::recompute_revision_hex(&entries)? != record.修订号
        {
            return Err(dataset_member_mismatch());
        }
        let displaced = proto::read_manifest(dir, Path::new(PREVIOUS_DIR))?
            .into_iter()
            .flat_map(|previous| previous.成员证据)
            .map(|entry| entry.内容摘要)
            .filter(|digest| proto::is_content_address(digest))
            .collect();
        Ok(Self {
            key: key.clone(),
            encoded: proto::encode_manifest(&record)?,
            revision: expected.clone(),
            entries,
            displaced,
        })
    }
}

fn stale() -> StorageError {
    StorageError::new(
        StorageErrorKind::ConcurrentWrite,
        "数据集修订号已变更，局部提交被拒绝",
    )
}

impl FileSystemDatasetAdapter {
    pub(super) fn patch(
        &self,
        key: &DatasetKeyData,
        expected: &DatasetRevisionData,
        replacements: &[DatasetMemberData],
    ) -> Result<DatasetCommitReceiptData, StorageError> {
        let dir = self.open_dataset_dir(key)?;
        let _lock = self.lock_for(key, &dir)?;
        self.recover(&dir)?;
        let Some(encoded) =
            proto::read_file(&dir, &Path::new(PRIMARY_DIR).join(proto::MANIFEST_FILE))?
        else {
            if key.namespace() == crate::StorageNamespaceData::Session {
                super::session_wal::check_missing_head(&dir)?;
            }
            return self.commit_sync(&dir, expected, replacements);
        };
        if let Some(receipt) = self.append_session(&dir, key, expected, replacements, &encoded)? {
            return Ok(receipt);
        }
        let store = Path::new(MEMBERS_DIR);
        reject_symlink(&dir, store)?;
        dir.create_dir_all(store).map_err(map_io)?;
        let cached = self
            .last_patch
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let mut base = match cached {
            Some(base) if base.key == *key && base.encoded == encoded => {
                if &base.revision != expected {
                    return Err(stale());
                }
                base
            }
            _ => PatchBase::load(&dir, key, expected, &encoded)?,
        };
        let mut names = HashSet::with_capacity(replacements.len());
        if replacements
            .iter()
            .any(|member| !names.insert(member.name().as_str()))
        {
            return Err(StorageError::new(
                StorageErrorKind::InvalidKey,
                "局部提交包含重复名称",
            ));
        }
        // 只有上一次换出的内容可能失去最后一个引用。冷启动以整个 previous 为候选。
        let mut retired = std::mem::take(&mut base.displaced)
            .into_iter()
            .collect::<HashSet<_>>();
        let mut target = std::mem::take(&mut base.entries);
        target.retain(|entry| {
            retired.remove(entry.摘要.as_str());
            let keep = !names.contains(entry.名称.as_str());
            if !keep {
                base.displaced.push(entry.摘要.clone());
            }
            keep
        });
        for member in replacements {
            let digest = proto::digest_bytes(member.bytes());
            retired.remove(digest.as_str());
            target.push(JournalMember {
                名称: member.name().as_str().to_owned(),
                字节数: member.bytes().len() as u64,
                修订摘要: proto::revision_member_digest_hex(member.bytes()),
                摘要: digest,
            });
        }
        target.sort_by(|a, b| a.名称.cmp(&b.名称));
        let revision = super::recompute_revision_hex(&target)?;
        base.revision = DatasetRevisionData::from_bytes(proto::decode_revision(&revision)?);
        let journal = DatasetJournal {
            随机数: Uuid::new_v4().simple().to_string(),
            操作: JournalKind::Commit,
            旧修订号: proto::encode_revision(expected.as_bytes()),
            新修订号: revision,
            成员集合: target,
            阶段: JournalPhase::Prepared,
        };
        let next = manifest_record_from_journal(&journal);
        self.publish(
            &dir,
            Publication {
                previous: Some(std::mem::take(&mut base.encoded)),
                new_members: replacements.iter().collect(),
                journal,
                record: next,
                new_revision: base.revision.clone(),
                verification: Verification::Changed {
                    retired: retired.into_iter().collect(),
                    cache: base,
                },
            },
        )
    }
}
