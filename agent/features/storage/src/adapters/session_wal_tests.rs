use super::*;
use crate::{DurabilityData, StorageNamespaceData};
use std::fs;

fn session() -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![SafePathSegmentData::from_str("wal.dataset").unwrap()],
    )
    .unwrap()
}
fn options() -> WriteOptionsData {
    WriteOptionsData::new(DurabilityData::ProcessCrashSafe)
}
fn member(name: &str, body: &[u8]) -> DatasetMemberData {
    DatasetMemberData::new(SafePathSegmentData::from_str(name).unwrap(), body.to_vec())
}
async fn seed(root: &Path) -> (FileSystemDatasetAdapter, DatasetRevisionData) {
    let store = FileSystemDatasetAdapter::new(root).unwrap();
    let key = session();
    let empty = store.read_manifest(&key).await.unwrap();
    let mut members = (0..128)
        .map(|i| member(&format!("step-{i}"), &i32::to_le_bytes(i)))
        .collect::<Vec<_>>();
    members.push(member("active", b"initial"));
    let start = store
        .commit_atomic(&key, empty.revision(), &members, options())
        .await
        .unwrap();
    (store, start.revision().clone())
}
async fn expect_value(
    store: &FileSystemDatasetAdapter,
    previous: bool,
    value: &[u8],
    revision: &DatasetRevisionData,
) {
    let entry = member("active", value);
    let names = std::slice::from_ref(entry.name());
    let outcome = if previous {
        store.read_previous(&session(), names).await
    } else {
        store.read_consistent(&session(), names).await
    };
    let DatasetReadOutcomeData::Found(read) = outcome.unwrap() else {
        panic!("missing generation")
    };
    assert_eq!(read.members(), &[entry]);
    assert_eq!(read.revision(), revision);
}

#[tokio::test]
async fn session_patch_publishes_small_head_and_reopens_both_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let path = tmp.path().join("session/wal.dataset/primary/manifest.json");
    let original = fs::metadata(&path).unwrap().len();
    let first = store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    let log = path.with_file_name("session.wal");
    let first_bytes = fs::read(&log).unwrap();
    let second = store
        .commit_patch(
            &session(),
            first.revision(),
            &[member("active", b"two")],
            options(),
        )
        .await
        .unwrap();
    let second_bytes = fs::read(&log).unwrap();
    assert!(second_bytes.starts_with(&first_bytes));
    let delta_size = second_bytes.len() - first_bytes.len();
    assert!((1..1024).contains(&delta_size));
    let size = fs::metadata(&path).unwrap().len();
    assert!(
        size < 1024 && size < original / 10,
        "hot commit rewrote {size} bytes of manifest (base {original})"
    );
    let reopened = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    expect_value(&reopened, false, b"two", second.revision()).await;
    expect_value(&reopened, true, b"one", first.revision()).await;
    assert_eq!(
        reopened.read_manifest(&session()).await.unwrap().revision(),
        second.revision()
    );
    assert!(reopened
        .commit_patch(&session(), &base, &[member("active", b"stale")], options())
        .await
        .is_err());
    reopened.promote_previous(&session()).await.unwrap();
    expect_value(&store, false, b"one", first.revision()).await;
    expect_value(&store, true, b"two", second.revision()).await;
}

#[tokio::test]
async fn session_wal_ignores_uncommitted_tail_and_rejects_damaged_committed_prefix() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let file = tmp.path().join("session/wal.dataset/primary/session.wal");
    let first = store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    assert!(
        file.exists(),
        "session commit did not publish a write-ahead log"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"partial record")
        .unwrap();
    let reopened = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    expect_value(&reopened, false, b"one", first.revision()).await;
    let second = reopened
        .commit_patch(
            &session(),
            first.revision(),
            &[member("active", b"two")],
            options(),
        )
        .await
        .unwrap();
    let mut bytes = fs::read(&file).unwrap();
    assert!(!bytes.windows(14).any(|v| v == b"partial record"));
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&file, &bytes).unwrap();
    assert!(reopened
        .commit_patch(
            &session(),
            second.revision(),
            &[member("active", b"lost")],
            options()
        )
        .await
        .is_err());
    assert!(FileSystemDatasetAdapter::new(tmp.path())
        .unwrap()
        .read_manifest(&session())
        .await
        .is_err());
    assert_eq!(fs::read(&file).unwrap(), bytes);
}

#[tokio::test]
async fn session_wal_checkpoint_rolls_over_without_losing_either_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    let key = session();
    let empty = store.read_manifest(&key).await.unwrap();
    let mut current = store
        .commit_atomic(
            &key,
            empty.revision(),
            &[member("active", b"initial")],
            options(),
        )
        .await
        .unwrap();
    let count = crate::adapters::constants::SESSION_CHECKPOINT_INTERVAL;
    let mut previous = current.clone();
    for ordinal in 0..=count {
        previous = current;
        current = store
            .commit_patch(
                &key,
                previous.revision(),
                &[member("active", &ordinal.to_le_bytes())],
                options(),
            )
            .await
            .unwrap();
    }
    let dataset = tmp.path().join("session/wal.dataset");
    let log = fs::read(dataset.join("primary/session.wal")).unwrap();
    assert_eq!(log.split(|byte| *byte == b'\n').count(), 2);
    let other = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    expect_value(&other, false, &count.to_le_bytes(), current.revision()).await;
    expect_value(
        &other,
        true,
        &(count - 1).to_le_bytes(),
        previous.revision(),
    )
    .await;
    let snapshot = crate::SafeStorageRoot::open(&dataset)
        .unwrap()
        .committed_session_members()
        .unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(
        snapshot["active"],
        proto::digest_bytes(&count.to_le_bytes())
    );
    assert!(!dataset
        .join("members")
        .join(proto::digest_bytes(b"initial"))
        .exists());
}

#[tokio::test]
async fn missing_first_primary_directory_must_preserve_shared_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, _) = seed(tmp.path()).await;
    let dir = tmp.path().join("session/wal.dataset");
    assert!(!dir.join("previous").exists());
    fs::remove_dir_all(dir.join("primary")).unwrap();
    let empty = DatasetManifestData::new(Vec::new()).unwrap();
    let replacement = [member("active", b"replacement")];
    let read = store.read_manifest(&session()).await;
    let write = store
        .commit_atomic(&session(), empty.revision(), &replacement, options())
        .await;
    assert!(dir
        .join("members")
        .join(proto::digest_bytes(b"initial"))
        .is_file());
    assert!(read.is_err() && write.is_err());
    assert!(store
        .commit_patch(&session(), empty.revision(), &replacement, options())
        .await
        .is_err());
    assert!(!dir.join("primary").exists());
}

#[tokio::test]
async fn missing_checkpoint_manifest_never_triggers_empty_rebuild_or_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let head = store
        .commit_patch(&session(), &base, &[member("active", b"unique")], options())
        .await
        .unwrap();
    drop(store.locked(&session()).unwrap());
    let dataset = tmp.path().join("session/wal.dataset");
    let manifest = dataset.join("primary/manifest.json");
    let original = fs::read(&manifest).unwrap();
    fs::remove_file(&manifest).unwrap();
    let empty = DatasetManifestData::new(Vec::new()).unwrap();
    assert!(store.read_manifest(&session()).await.is_err());
    assert!(store
        .commit_patch(
            &session(),
            empty.revision(),
            &[member("active", b"bad")],
            options()
        )
        .await
        .is_err());
    assert!(store
        .commit_atomic(
            &session(),
            empty.revision(),
            &[member("active", b"bad")],
            options()
        )
        .await
        .is_err());
    assert!(!manifest.exists());
    assert_eq!(
        fs::read(dataset.join("members").join(proto::digest_bytes(b"unique"))).unwrap(),
        b"unique"
    );
    expect_value(&store, true, b"initial", &base).await;
    fs::write(manifest, original).unwrap();
    expect_value(&store, false, b"unique", head.revision()).await;
}

#[tokio::test]
async fn previous_survives_primary_damage_after_checkpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    drop(store.locked(&session()).unwrap());
    let primary = tmp.path().join("session/wal.dataset/primary");
    assert!(!primary.join("session.wal").exists());
    fs::write(primary.join("manifest.json"), b"{").unwrap();
    assert!(store.read_manifest(&session()).await.is_err());
    expect_value(&store, true, b"initial", &base).await;
}

#[tokio::test]
async fn wal_failures_before_head_do_not_accumulate_unreferenced_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, base) = seed(tmp.path()).await;
    let committed = store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    store.set_faults(DatasetFaultInjector::requested("wal_before_head"));
    let members = tmp.path().join("session/wal.dataset/members");
    let initial = fs::read_dir(&members).unwrap().count();
    for attempt in 0..4u8 {
        assert!(store
            .commit_patch(
                &session(),
                committed.revision(),
                &[member("active", &[attempt; 128])],
                options()
            )
            .await
            .is_err());
        assert!(fs::read_dir(&members).unwrap().count() <= initial + 1);
    }
    store.clear_faults();
    let other = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    expect_value(&other, false, b"one", committed.revision()).await;
    expect_value(&other, true, b"initial", &base).await;
    other
        .commit_patch(
            &session(),
            committed.revision(),
            &[member("active", b"two")],
            options(),
        )
        .await
        .unwrap();
    for attempt in 0..4u8 {
        assert!(!members.join(proto::digest_bytes(&[attempt; 128])).exists());
    }
}

#[tokio::test]
async fn expired_session_cleanup_rechecks_age_under_lock_and_preserves_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let latest = store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    let (dir, guard) = store.locked_read(&session()).unwrap();
    assert!(!cleanup_expired_session(&dir, false, || true).unwrap());
    drop(guard);
    assert!(!cleanup_expired_session(&dir, false, || {
        let other = dir.open(LOCK_FILE).unwrap().into_std();
        assert!(fs2::FileExt::try_lock_exclusive(&other).is_err());
        false
    })
    .unwrap());
    for name in [
        JOURNAL_FILE,
        CORRUPTION_MARKER,
        "transaction.corrupt.id",
        "primary.quarantine.id",
    ] {
        dir.write(name, b"preserve").unwrap();
        assert!(!cleanup_expired_session(&dir, false, || true).unwrap());
        assert_eq!(dir.read(name).unwrap(), b"preserve");
        dir.remove_file(name).unwrap();
    }
    assert!(cleanup_expired_session(&dir, true, || true).unwrap());
    expect_value(&store, false, b"one", latest.revision()).await;
    expect_value(&store, true, b"initial", &base).await;
    assert!(cleanup_expired_session(&dir, false, || true).unwrap());
    assert!(!cleanup_expired_session(&dir, false, || true).unwrap());
    assert!(dir.open(LOCK_FILE).is_ok());
    assert!(store
        .list_datasets(StorageNamespaceData::Session)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn quarantine_preserves_source_if_snapshot_name_is_occupied() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let snapshot = tmp.path().join("session/wal.dataset/primary/members");
    fs::create_dir_all(&snapshot).unwrap();
    let conflict = snapshot.join(proto::digest_bytes(b"initial"));
    fs::write(&conflict, b"unrelated").unwrap();
    assert!(store
        .quarantine(
            &session(),
            GenerationData::Primary,
            TransactionScopeData::Dataset,
            QuarantineReason::DecoderRejected,
        )
        .await
        .is_err());
    assert_eq!(fs::read(conflict).unwrap(), b"unrelated");
    expect_value(&store, false, b"initial", &base).await;
}

#[tokio::test]
async fn quarantined_primary_allows_isolating_previous_and_leaves_no_live_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    for generation in [GenerationData::Primary, GenerationData::Previous] {
        let result = store
            .quarantine(
                &session(),
                generation,
                TransactionScopeData::Dataset,
                QuarantineReason::DecoderRejected,
            )
            .await
            .unwrap();
        assert!(matches!(result, QuarantineOutcomeData::Moved(_)));
    }
    assert!(store
        .read_manifest(&session())
        .await
        .unwrap()
        .members()
        .is_empty());
    assert!(matches!(
        store
            .quarantine(
                &session(),
                GenerationData::Primary,
                TransactionScopeData::Dataset,
                QuarantineReason::DecoderRejected,
            )
            .await
            .unwrap(),
        QuarantineOutcomeData::AlreadyAbsent { .. }
    ));
}

#[tokio::test]
async fn missing_primary_directory_cannot_reuse_stale_quarantine_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let dataset = tmp.path().join("session/wal.dataset");
    store
        .commit_patch(&session(), &base, &[member("active", b"old")], options())
        .await
        .unwrap();
    store
        .quarantine(
            &session(),
            GenerationData::Primary,
            TransactionScopeData::Dataset,
            QuarantineReason::DecoderRejected,
        )
        .await
        .unwrap();
    store.promote_previous(&session()).await.unwrap();
    store
        .commit_atomic(&session(), &base, &[member("active", b"unique")], options())
        .await
        .unwrap();
    fs::remove_dir_all(dataset.join(PRIMARY_DIR)).unwrap();
    assert!(store.promote_previous(&session()).await.is_err());
    expect_value(&store, true, b"initial", &base).await;
    let shared = dataset.join(MEMBERS_DIR);
    let unique = shared.join(proto::digest_bytes(b"unique"));
    assert_eq!(fs::read(&unique).unwrap(), b"unique");

    // 即使与旧隔离快照文件名相同，也不能把被改写的唯一正文当成已留存的副本。
    let reused = shared.join(proto::digest_bytes(b"old"));
    fs::rename(unique, &reused).unwrap();
    assert!(store
        .quarantine(
            &session(),
            GenerationData::Previous,
            TransactionScopeData::Dataset,
            QuarantineReason::DecoderRejected,
        )
        .await
        .is_err());
    assert_eq!(fs::read(reused).unwrap(), b"unique");
    expect_value(&store, true, b"initial", &base).await;
}

#[tokio::test]
async fn quarantined_primary_allows_explicit_recovery_but_not_empty_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    store
        .commit_patch(
            &session(),
            &base,
            &[member("active", b"rejected")],
            options(),
        )
        .await
        .unwrap();
    store
        .quarantine(
            &session(),
            GenerationData::Primary,
            TransactionScopeData::Dataset,
            QuarantineReason::DecoderRejected,
        )
        .await
        .unwrap();
    let reopened = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    let empty = DatasetManifestData::new(Vec::new()).unwrap();
    assert!(reopened
        .commit_atomic(
            &session(),
            empty.revision(),
            &[member("active", b"bad")],
            options()
        )
        .await
        .is_err());
    expect_value(&reopened, true, b"initial", &base).await;
    let promoted = reopened.promote_previous(&session()).await.unwrap();
    assert_eq!(promoted.revision(), &base);
    expect_value(&reopened, false, b"initial", &base).await;
    let dataset = tmp.path().join("session/wal.dataset");
    let saved = fs::read_dir(dataset)
        .unwrap()
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("primary.quarantine.")
        })
        .unwrap()
        .path();
    assert_eq!(
        fs::read(
            saved
                .join(MEMBERS_DIR)
                .join(proto::digest_bytes(b"rejected"))
        )
        .unwrap(),
        b"rejected"
    );
}

#[tokio::test]
async fn deleting_live_session_only_allows_fresh_creation_and_keeps_quarantine() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    store
        .quarantine(
            &session(),
            GenerationData::Previous,
            TransactionScopeData::Dataset,
            QuarantineReason::DecoderRejected,
        )
        .await
        .unwrap();
    let dataset = tmp.path().join("session/wal.dataset");
    let quarantine = fs::read_dir(&dataset)
        .unwrap()
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("previous.quarantine.")
        })
        .unwrap()
        .path();
    let saved = fs::read(quarantine.join(MANIFEST_FILE)).unwrap();
    store
        .delete_all_generations(&session(), DeleteOptionsData::new(false))
        .await
        .unwrap();
    let empty = store.read_manifest(&session()).await.unwrap();
    assert!(empty.members().is_empty());
    store
        .commit_atomic(
            &session(),
            empty.revision(),
            &[member("active", b"new")],
            options(),
        )
        .await
        .unwrap();
    assert_eq!(fs::read(quarantine.join(MANIFEST_FILE)).unwrap(), saved);
    assert_eq!(
        fs::read(
            quarantine
                .join(MEMBERS_DIR)
                .join(proto::digest_bytes(b"initial"))
        )
        .unwrap(),
        b"initial"
    );
    assert!(!dataset
        .join(MEMBERS_DIR)
        .join(proto::digest_bytes(b"initial"))
        .exists());
}

#[cfg(unix)]
#[tokio::test]
async fn committed_session_unlocks_even_if_a_descriptor_was_inherited() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    store
        .commit_patch(&session(), &base, &[member("active", b"one")], options())
        .await
        .unwrap();
    let dir = store.open_dataset_dir(&session()).unwrap();
    let guard = store.lock_for(&session(), &dir).unwrap();
    // 模拟并发启动的子进程在 exec 前仍持有同一打开文件的描述符。
    let inherited = guard.0.try_clone().unwrap();
    assert!(session_wal::committed_session_members(&dir).is_err());
    drop(guard);
    let members = session_wal::committed_session_members(&dir).unwrap();
    assert_eq!(members["active"], proto::digest_bytes(b"one"));
    drop(inherited);
}

#[tokio::test]
async fn deleting_session_preserves_the_lock_for_other_instances() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, base) = seed(tmp.path()).await;
    let other = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    let dir = other.open_dataset_dir(&session()).unwrap();
    let waiting = dir
        .open_with(LOCK_FILE, OpenOptions::new().read(true).write(true))
        .unwrap()
        .into_std();
    store
        .delete_all_generations(&session(), DeleteOptionsData::default())
        .await
        .unwrap();
    let (current, guard) = store.locked_read(&session()).unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&waiting).is_err());
    drop((current, guard));
    assert!(other
        .commit_patch(&session(), &base, &[member("active", b"stale")], options())
        .await
        .is_err());
    assert!(store
        .read_manifest(&session())
        .await
        .unwrap()
        .members()
        .is_empty());
}

#[tokio::test]
async fn session_wal_rejects_future_heads_and_missing_committed_files_without_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let key = session();
    let store = FileSystemDatasetAdapter::new(tmp.path()).unwrap();
    let empty = store.read_manifest(&key).await.unwrap();
    let base = store
        .commit_atomic(
            &key,
            empty.revision(),
            &[member("active", b"initial")],
            options(),
        )
        .await
        .unwrap();
    let first = store
        .commit_patch(
            &key,
            base.revision(),
            &[member("active", b"one")],
            options(),
        )
        .await
        .unwrap();
    let dataset = tmp.path().join("session/wal.dataset");
    let path = dataset.join("primary/manifest.json");
    let wal = path.with_file_name("session.wal");
    let original = fs::read(&path).unwrap();
    let mut future: serde_json::Value = serde_json::from_slice(&original).unwrap();
    future["会话日志版本"] = serde_json::json!(999);
    let encoded = serde_json::to_vec(&future).unwrap();
    fs::write(&path, &encoded).unwrap();
    let scan = crate::SafeStorageRoot::open(&dataset).unwrap();
    for case in ["future", "missing-log", "missing-head"] {
        let prior = fs::read(&path).ok();
        let log = fs::read(&wal).ok();
        assert!(scan.committed_session_members().is_err(), "{case}");
        assert!(store.read_manifest(&key).await.is_err(), "{case}");
        assert!(store.read_previous(&key, &[]).await.is_err(), "{case}");
        assert!(
            store
                .commit_patch(
                    &key,
                    first.revision(),
                    &[member("active", b"lost")],
                    options()
                )
                .await
                .is_err(),
            "{case}"
        );
        assert!(
            store
                .commit_atomic(
                    &key,
                    first.revision(),
                    &[member("active", b"lost")],
                    options()
                )
                .await
                .is_err(),
            "{case}"
        );
        assert_eq!(fs::read(&path).ok(), prior);
        assert_eq!(fs::read(&wal).ok(), log);
        match case {
            "future" => {
                fs::write(&path, &original).unwrap();
                fs::rename(&wal, wal.with_extension("hold")).unwrap();
            }
            "missing-log" => {
                fs::rename(wal.with_extension("hold"), &wal).unwrap();
                fs::remove_file(&path).unwrap();
            }
            _ => {}
        }
    }
}
