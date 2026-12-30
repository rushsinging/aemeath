//! Session-only redo log. A generation becomes visible at the atomic rename of its
//! head. The log contains one complete checkpoint followed by member replacements.
//! Old binaries reject the new head rather than reading a stale checkpoint.
use super::{
    dataset_member_mismatch, manifest_from_record, map_io, proto, reject_symlink,
    DatasetCommitReceiptData, DatasetCommitVisibilityData, DatasetKeyData,
    DatasetManifestMemberRecord, DatasetManifestRecord, DatasetMemberData, DatasetRevisionData,
    Dir, FaultPoint, FileSystemDatasetAdapter, OpenOptions, Path, StorageError, StorageErrorKind,
    MEMBERS_DIR, PREVIOUS_DIR, PRIMARY_DIR,
};
use crate::adapters::constants::{
    SESSION_CHECKPOINT_INTERVAL, SESSION_LOG, SESSION_LOG_DELTA_BYTES, SESSION_LOG_VERSION,
};
use crate::StorageNamespaceData;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::sync::Mutex;

#[path = "session_checkpoint.rs"]
mod checkpoint;
pub(in crate::adapters) use checkpoint::cleanup_expired_session;
pub(super) use checkpoint::{lock_session, Maintenance};

pub(super) fn has_log(dir: &Dir) -> Result<bool, StorageError> {
    reject_symlink(dir, Path::new(PRIMARY_DIR))?;
    proto::exists(dir, &Path::new(PRIMARY_DIR).join(SESSION_LOG))
}

/// 首次提交在 Prepared 前可能留下空 primary 和 members 目录。恢复清掉暂存区后，
/// 任一目录还有内容或存在上一代，就不能以空修订号覆盖原档。
pub(super) fn check_missing_head(dir: &Dir) -> Result<(), StorageError> {
    if proto::exists(dir, Path::new(PREVIOUS_DIR))? {
        return Err(damaged());
    }
    for name in [PRIMARY_DIR, MEMBERS_DIR] {
        let path = Path::new(name);
        reject_symlink(dir, path)?;
        if proto::exists(dir, path)? {
            let subdir = dir.open_dir(path).map_err(map_io)?;
            if subdir
                .entries()
                .map_err(map_io)?
                .next()
                .transpose()
                .map_err(map_io)?
                .is_some()
            {
                return Err(damaged());
            }
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    #[serde(rename = "会话日志版本")]
    version: u32,
    #[serde(rename = "已提交字节数")]
    length: u64,
    #[serde(rename = "日志摘要")]
    digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    #[serde(rename = "旧修订号")]
    before: String,
    #[serde(rename = "新修订号")]
    after: String,
    #[serde(rename = "替换成员")]
    entries: Vec<DatasetManifestMemberRecord>,
}

struct Entry {
    record: DatasetManifestMemberRecord,
    revision_digest: [u8; 32],
}

/// A cache hit requires the same committed bytes, never just a timestamp or length.
/// The undo map contains only the last delta so previous means exactly one generation.
pub(super) struct Index {
    bytes: Vec<u8>,
    base_len: usize,
    count: usize,
    current: DatasetRevisionData,
    entries: BTreeMap<String, Entry>,
    undo: BTreeMap<String, Option<Entry>>,
}

fn damaged() -> StorageError {
    StorageError::new(
        StorageErrorKind::Io,
        "会话日志缺失或与已提交版本不符，保留原文件并暂停写入",
    )
}

fn json<T: Serialize>(value: &T) -> Result<Vec<u8>, StorageError> {
    serde_json::to_vec(value).map_err(|error| {
        StorageError::new(StorageErrorKind::Io, format!("编码会话日志失败：{error}"))
    })
}

impl Index {
    fn from_base(base: DatasetManifestRecord) -> Result<Self, StorageError> {
        let mut index = Self {
            bytes: proto::encode_manifest(&base)?,
            base_len: 0,
            count: 0,
            current: DatasetRevisionData::from_bytes(proto::decode_revision(&base.修订号)?),
            entries: BTreeMap::new(),
            undo: BTreeMap::new(),
        };
        index.base_len = index.bytes.len();
        for member in base.成员证据 {
            index.replace(member)?;
        }
        if !index.entries.keys().eq(base.成员集合.iter()) || index.revision() != index.current {
            return Err(damaged());
        }
        index.undo.clear();
        Ok(index)
    }

    fn revision(&self) -> DatasetRevisionData {
        let evidence = self
            .entries
            .iter()
            .map(|(name, e)| (name.as_str(), e.record.字节数, e.revision_digest))
            .collect::<Vec<_>>();
        DatasetRevisionData::from_member_digests(&evidence)
    }

    fn replace(&mut self, record: DatasetManifestMemberRecord) -> Result<(), StorageError> {
        let name = record.名称.clone();
        if self.undo.contains_key(&name)
            || !proto::is_content_address(&record.内容摘要)
            || name.parse::<crate::SafePathSegmentData>().is_err()
        {
            return Err(damaged());
        }
        let revision_digest = proto::decode_revision(&record.修订摘要)?;
        let old = self.entries.insert(
            name.clone(),
            Entry {
                record,
                revision_digest,
            },
        );
        self.undo.insert(name, old);
        Ok(())
    }

    fn apply(&mut self, entries: &[DatasetManifestMemberRecord]) -> Result<(), StorageError> {
        self.undo.clear();
        for entry in entries {
            self.replace(entry.clone())?;
        }
        self.current = self.revision();
        self.count += 1;
        Ok(())
    }

    fn replay(bytes: Vec<u8>) -> Result<Self, StorageError> {
        let mut lines = bytes.split(|b| *b == b'\n');
        let base = proto::decode_manifest(lines.next().ok_or_else(damaged)?)?;
        if base.地址校验.is_none() {
            return Err(damaged());
        }
        let mut index = Self::from_base(base)?;
        for line in lines {
            let delta: Delta = serde_json::from_slice(line).map_err(|_| damaged())?;
            if delta.before != proto::encode_revision(index.current.as_bytes()) {
                return Err(damaged());
            }
            index.apply(&delta.entries)?;
            if delta.after != proto::encode_revision(index.current.as_bytes()) {
                return Err(damaged());
            }
        }
        if index.count == 0 {
            return Err(damaged());
        }
        index.bytes = bytes;
        Ok(index)
    }

    fn record(&self, previous: bool) -> DatasetManifestRecord {
        let mut revision = Vec::with_capacity(self.entries.len());
        let mut evidence = Vec::with_capacity(self.entries.len());
        for (name, current) in &self.entries {
            let entry = match self.undo.get(name) {
                Some(prior) if previous => match prior {
                    Some(old) => old,
                    None => continue,
                },
                _ => current,
            };
            evidence.push(entry.record.clone());
            revision.push((name.as_str(), entry.record.字节数, entry.revision_digest));
        }
        let mut record = DatasetManifestRecord {
            修订号: proto::encode_revision(
                DatasetRevisionData::from_member_digests(&revision).as_bytes(),
            ),
            成员集合: evidence.iter().map(|e| e.名称.clone()).collect(),
            成员证据: evidence,
            地址校验: None,
        };
        record.地址校验 = Some(record.address_checksum());
        record
    }

    fn full(&self) -> bool {
        self.count >= SESSION_CHECKPOINT_INTERVAL
            || self.bytes.len().saturating_sub(self.base_len) >= SESSION_LOG_DELTA_BYTES
    }
}

/// A torn append beyond the confirmed offset is invisible. Never trust an offset
/// enough to preallocate that many bytes, and never truncate on a read path.
fn load(
    dir: &Dir,
    head: Head,
    cache: Option<&Mutex<Option<Index>>>,
) -> Result<Index, StorageError> {
    if head.version != SESSION_LOG_VERSION {
        return Err(StorageError::new(
            StorageErrorKind::Io,
            "无法读取此版本的会话日志，已保留原档",
        ));
    }
    let path = Path::new(PRIMARY_DIR).join(SESSION_LOG);
    reject_symlink(dir, &path)?;
    let file = dir.open(&path).map_err(map_io)?;
    let mut bytes = Vec::new();
    file.take(head.length)
        .read_to_end(&mut bytes)
        .map_err(map_io)?;
    if bytes.len() as u64 != head.length || proto::digest_bytes(&bytes) != head.digest {
        return Err(damaged());
    }
    if let Some(cache) = cache {
        if let Some(index) = cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
            .filter(|index| index.bytes == bytes)
        {
            return Ok(index);
        }
    }
    Index::replay(bytes)
}

fn head_from(bytes: &[u8]) -> Result<Option<Head>, StorageError> {
    // 不依赖 JSON 键顺序。完整清单可能很长，先用流式反序列化跳过成员。
    #[derive(Deserialize)]
    struct Format {
        #[serde(rename = "会话日志版本")]
        version: Option<u32>,
    }
    if bytes.starts_with("{\"会话日志版本\"".as_bytes())
        || serde_json::from_slice::<Format>(bytes).is_ok_and(|format| format.version.is_some())
    {
        return serde_json::from_slice(bytes)
            .map(Some)
            .map_err(|_| damaged());
    }
    Ok(None)
}

fn read_index(
    dir: &Dir,
    cache: Option<&Mutex<Option<Index>>>,
) -> Result<Option<Index>, StorageError> {
    let Some(bytes) = proto::read_file(dir, &Path::new(PRIMARY_DIR).join(proto::MANIFEST_FILE))?
    else {
        if proto::exists(dir, &Path::new(PRIMARY_DIR).join(SESSION_LOG))? {
            return Err(damaged());
        }
        return Ok(None);
    };
    if let Some(head) = head_from(&bytes)? {
        return load(dir, head, cache).map(Some);
    }
    // 只有完整清单与残留日志同时存在时才需要验证主清单是否已切换。
    // 已完成检查点且日志已删除时，完整的 previous 可独立读取。
    if has_log(dir)? {
        proto::decode_manifest(&bytes)?;
    }
    Ok(None)
}

/// 仅用于显式恢复。旧的隔离目录可能属于更早的会话，不能单凭目录名放行。
/// 只有主目录已移走，且共享正文全部由上一代引用或已在隔离区留存时才能继续。
pub(super) fn check_quarantined_primary(dir: &Dir) -> Result<(), StorageError> {
    if proto::exists(dir, Path::new(PRIMARY_DIR))? {
        return Err(damaged());
    }
    let previous = Path::new(PREVIOUS_DIR);
    reject_symlink(dir, previous)?;
    let record = proto::read_manifest(dir, previous)?.ok_or_else(damaged)?;
    let previous_members: BTreeSet<_> = record.成员证据.into_iter().map(|e| e.内容摘要).collect();
    let mut unpinned = BTreeSet::new();
    if proto::exists(dir, Path::new(MEMBERS_DIR))? {
        let store = dir.open_dir(MEMBERS_DIR).map_err(map_io)?;
        for entry in store.entries().map_err(map_io)? {
            let entry = entry.map_err(map_io)?;
            let digest = entry.file_name().into_string().map_err(|_| damaged())?;
            if !entry.file_type().map_err(map_io)?.is_file() || !proto::is_content_address(&digest)
            {
                return Err(damaged());
            }
            if !previous_members.contains(&digest) {
                // 旧隔离区可能有同名文件，须核对活跃目录中即将被回收的实际正文。
                if proto::digest_file(&store, Path::new(&digest))?.as_ref() != Some(&digest) {
                    return Err(damaged());
                }
                unpinned.insert(digest);
            }
        }
    }
    for entry in dir.entries().map_err(map_io)? {
        let entry = entry.map_err(map_io)?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("primary.quarantine.")
            || !entry.file_type().map_err(map_io)?.is_dir()
        {
            continue;
        }
        let Some(saved) = proto::read_manifest(dir, Path::new(&name))? else {
            continue;
        };
        let snapshot = Path::new(&name).join(MEMBERS_DIR);
        reject_symlink(dir, &snapshot)?;
        for member in saved.成员证据 {
            let digest = member.内容摘要;
            if unpinned.contains(&digest)
                && proto::digest_file(dir, &snapshot.join(&digest))?.as_ref() == Some(&digest)
            {
                unpinned.remove(&digest);
            }
        }
        if unpinned.is_empty() {
            return Ok(());
        }
    }
    Err(damaged())
}

/// 隔离代不再参加两代回收。将共享正文链接进该代，随清单一起隔离。
/// 中断后可以重入。无法固定证据时不移走清单，也不删除原正文。
pub(super) fn retain_evidence(dir: &Dir, generation: &Path) -> Result<(), StorageError> {
    reject_symlink(dir, generation)?;
    let Some(record) = proto::read_manifest(dir, generation)? else {
        return Ok(());
    };
    let snapshot = generation.join(MEMBERS_DIR);
    let shared = Path::new(MEMBERS_DIR);
    reject_symlink(dir, shared)?;
    reject_symlink(dir, &snapshot)?;
    for entry in record.成员证据 {
        if entry.内容摘要.is_empty() {
            continue;
        }
        let source = shared.join(&entry.内容摘要);
        let dest = snapshot.join(&entry.内容摘要);
        if !proto::exists(dir, &source)? {
            continue;
        }
        if proto::exists(dir, &dest)? {
            // 上次中断留下的副本只有与现存正文一致才能复用，保留损坏原文供取证。
            if proto::digest_file(dir, &dest)? != proto::digest_file(dir, &source)? {
                return Err(dataset_member_mismatch());
            }
            continue;
        }
        dir.create_dir_all(&snapshot).map_err(map_io)?;
        dir.hard_link(&source, dir, &dest).map_err(map_io)?;
    }
    if proto::exists(dir, &snapshot)? {
        proto::sync_subdir(dir, &snapshot)?;
        proto::sync_subdir(dir, generation)?;
    }
    Ok(())
}

impl FileSystemDatasetAdapter {
    /// 其它进程可能已打开锁文件并等待。保留目录和锁，避免新写者锁住不同的 inode。
    pub(super) fn clear_session_locked(
        dir: &Dir,
        include_quarantine: bool,
    ) -> Result<(), StorageError> {
        for entry in dir.entries().map_err(map_io)? {
            let entry = entry.map_err(map_io)?;
            let name = entry.file_name();
            if name == proto::LOCK_FILE
                || (!include_quarantine
                    && !matches!(
                        name.to_str(),
                        Some(PRIMARY_DIR | PREVIOUS_DIR | MEMBERS_DIR)
                    ))
            {
                continue;
            }
            if entry.file_type().map_err(map_io)?.is_dir() {
                dir.remove_dir_all(&name).map_err(map_io)?;
            } else {
                dir.remove_file(&name).map_err(map_io)?;
            }
        }
        proto::sync_dir(dir)
    }

    pub(super) fn read_record(
        &self,
        dir: &Dir,
        generation: &str,
    ) -> Result<Option<DatasetManifestRecord>, StorageError> {
        if let Some(record) = self.session_record(dir, generation == PREVIOUS_DIR)? {
            return Ok(Some(record));
        }
        proto::read_manifest(dir, Path::new(generation))
    }

    pub(super) fn session_record(
        &self,
        dir: &Dir,
        previous: bool,
    ) -> Result<Option<DatasetManifestRecord>, StorageError> {
        let Some(index) = read_index(dir, Some(&self.wal_index))? else {
            return Ok(None);
        };
        let record = index.record(previous);
        *self.wal_index.lock().unwrap_or_else(|e| e.into_inner()) = Some(index);
        Ok(Some(record))
    }

    pub(super) fn append_session(
        &self,
        dir: &Dir,
        key: &DatasetKeyData,
        expected: &DatasetRevisionData,
        replacements: &[DatasetMemberData],
        encoded: &[u8],
    ) -> Result<Option<DatasetCommitReceiptData>, StorageError> {
        if key.namespace() != StorageNamespaceData::Session {
            return Ok(None);
        }
        let mut index = if let Some(head) = head_from(encoded)? {
            load(dir, head, Some(&self.wal_index))?
        } else {
            let base = proto::decode_manifest(encoded)?;
            // The legacy path validates and upgrades both generations before WAL admission.
            if base.地址校验.is_none() {
                return Ok(None);
            }
            manifest_from_record(dir, PRIMARY_DIR, &base)?;
            Index::from_base(base)?
        };
        if index.current != *expected {
            return Err(StorageError::new(
                StorageErrorKind::ConcurrentWrite,
                "会话日志版本已变化，拒绝过期提交",
            ));
        }
        if index.full() {
            self.materialize(dir, &index)?;
            self.collect_orphan_member_content_best_effort(dir);
            index = Index::from_base(index.record(false))?;
        }
        reject_symlink(dir, Path::new(MEMBERS_DIR))?;
        // 只有上次追加留下未确认尾部时才扫描成员目录。日志条目先于正文
        // 写入，故发布前无论在哪个位置中断，下次提交都能发现这些孤儿。
        if has_log(dir)? {
            let path = Path::new(PRIMARY_DIR).join(SESSION_LOG);
            let length = dir.symlink_metadata(&path).map_err(map_io)?.len();
            if index.count == 0 {
                self.collect_orphan_member_content(dir)?;
            } else if length > index.bytes.len() as u64 {
                let live = index
                    .entries
                    .values()
                    .chain(index.undo.values().flatten())
                    .map(|entry| entry.record.内容摘要.clone())
                    .collect();
                Self::remove_unreferenced(dir, &live)?;
            }
        }
        let entries = evidence_for(replacements)?;
        index.apply(&entries)?;
        let delta = Delta {
            before: proto::encode_revision(expected.as_bytes()),
            after: proto::encode_revision(index.current.as_bytes()),
            entries,
        };
        append_delta(dir, &mut index, &delta)?;
        stage_bodies(dir, replacements, &delta.entries)?;
        self.inject_fault(&FaultPoint::WalBeforeHead)?;
        let head = Head {
            version: SESSION_LOG_VERSION,
            length: index.bytes.len() as u64,
            digest: proto::digest_bytes(&index.bytes),
        };
        let primary = dir.open_dir(PRIMARY_DIR).map_err(map_io)?;
        replace_manifest(&primary, &json(&head)?)?;
        // The head rename commits the entire update. A later failure may require
        // recovery but cannot trigger a second execution of the same tool.
        let visible = self
            .inject_fault(&FaultPoint::AfterPrepared)
            .and_then(|()| proto::SyncMode::ProcessCrashSafe.sync_dir(&primary));
        let visibility = if let Err(error) = visible {
            log::warn!(target:crate::LOG_TARGET,"session_wal recovery_pending: {error}");
            DatasetCommitVisibilityData::RecoveryPending
        } else {
            DatasetCommitVisibilityData::Visible
        };
        let revision = index.current.clone();
        if index.full() {
            self.maintenance.request(dir);
        }
        *self.wal_index.lock().unwrap_or_else(|e| e.into_inner()) = Some(index);
        Ok(Some(DatasetCommitReceiptData::committed(
            revision, visibility,
        )))
    }
}

/// 离线读者不恢复或修改源档。锁内只读取已提交代，禁止目录枚举带入旧版本。
pub(in crate::adapters) fn committed_session_members(
    dir: &Dir,
) -> Result<BTreeMap<String, String>, StorageError> {
    use super::{CORRUPTION_MARKER, JOURNAL_FILE, LOCK_FILE};
    reject_symlink(dir, Path::new(LOCK_FILE))?;
    let lock = dir.open(LOCK_FILE).map_err(map_io)?.into_std();
    fs2::FileExt::try_lock_shared(&lock).map_err(super::map_lock_io)?;
    let _guard = super::DatasetLock(lock);
    if proto::exists(dir, Path::new(CORRUPTION_MARKER))?
        || proto::exists(dir, Path::new(JOURNAL_FILE))?
        || proto::has_corrupt_journal(dir)?
    {
        return Err(damaged());
    }
    let index = match read_index(dir, None)? {
        Some(index) => index,
        None => Index::from_base(
            proto::read_manifest(dir, Path::new(PRIMARY_DIR))?.ok_or_else(damaged)?,
        )?,
    };
    Ok(index
        .entries
        .into_iter()
        .map(|(name, entry)| (name, entry.record.内容摘要))
        .collect())
}

fn evidence_for(
    members: &[DatasetMemberData],
) -> Result<Vec<DatasetManifestMemberRecord>, StorageError> {
    let mut entries = Vec::with_capacity(members.len());
    let mut names = BTreeSet::new();
    for member in members {
        if !names.insert(member.name()) {
            return Err(StorageError::new(
                StorageErrorKind::InvalidKey,
                "局部提交包含重复名称",
            ));
        }
        entries.push(DatasetManifestMemberRecord {
            名称: member.name().as_str().to_owned(),
            字节数: member.bytes().len() as u64,
            修订摘要: proto::revision_member_digest_hex(member.bytes()),
            内容摘要: proto::digest_bytes(member.bytes()),
        });
    }
    Ok(entries)
}

fn stage_bodies(
    dir: &Dir,
    members: &[DatasetMemberData],
    entries: &[DatasetManifestMemberRecord],
) -> Result<(), StorageError> {
    let sync = proto::SyncMode::ProcessCrashSafe;
    let store = dir.open_dir(MEMBERS_DIR).map_err(map_io)?;
    for (member, entry) in members.iter().zip(entries) {
        let path = Path::new(&entry.内容摘要);
        if !proto::exists(&store, path)? {
            let temp = Path::new(".wal-body.tmp");
            remove_if_present(&store, temp)?;
            sync.write_new_file(&store, temp, member.bytes())?;
            store.rename(temp, &store, path).map_err(map_io)?;
        }
        if proto::digest_file(&store, path)?.as_ref() != Some(&entry.内容摘要) {
            return Err(dataset_member_mismatch());
        }
    }
    sync.sync_dir(&store)
}

fn remove_if_present(dir: &Dir, path: &Path) -> Result<(), StorageError> {
    if proto::exists(dir, path)? {
        reject_symlink(dir, path)?;
        dir.remove_file(path).map_err(map_io)?;
    }
    Ok(())
}

fn append_delta(dir: &Dir, index: &mut Index, delta: &Delta) -> Result<(), StorageError> {
    let primary = dir.open_dir(PRIMARY_DIR).map_err(map_io)?;
    let sync = proto::SyncMode::ProcessCrashSafe;
    let path = Path::new(SESSION_LOG);
    let mut options = OpenOptions::new();
    options.append(true);
    if index.count == 1 {
        remove_if_present(&primary, path)?;
        options.create_new(true);
    }
    reject_symlink(&primary, path)?;
    let mut file = primary.open_with(path, &options).map_err(map_io)?;
    if index.count == 1 {
        file.write_all(&index.bytes).map_err(map_io)?;
    } else {
        file.set_len(index.bytes.len() as u64).map_err(map_io)?;
    }
    let mut record = vec![b'\n'];
    serde_json::to_writer(&mut record, delta).map_err(|_| damaged())?;
    file.write_all(&record).map_err(map_io)?;
    sync.sync(&file)?;
    if index.count == 1 {
        sync.sync_dir(&primary)?;
    }
    index.bytes.extend_from_slice(&record);
    Ok(())
}

fn replace_manifest(dir: &Dir, bytes: &[u8]) -> Result<(), StorageError> {
    let temp = Path::new(".wal-head.tmp");
    remove_if_present(dir, temp)?;
    proto::SyncMode::ProcessCrashSafe.write_new_file(dir, temp, bytes)?;
    reject_symlink(dir, Path::new(proto::MANIFEST_FILE))?;
    dir.rename(temp, dir, proto::MANIFEST_FILE).map_err(map_io)
}
