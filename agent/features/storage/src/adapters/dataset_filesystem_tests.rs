use std::str::FromStr;

use super::{DatasetFaultInjector, FileSystemDatasetAdapter};
use crate::domain::{
    revision_member_digest, DatasetChangeSetData, DatasetCommitVisibilityData, DatasetKeyData,
    DatasetManifestData, DatasetMemberChangeData, DatasetMemberData, DatasetMemberReferenceData,
    DatasetReadOutcomeData, DatasetRevisionData, DurabilityData, SafePathSegmentData,
    StorageNamespaceData, WriteOptionsData,
};
use crate::ports::AtomicDatasetPort;
use crate::test_log;

fn root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "aemeath-storage-dataset-log-{}",
        uuid::Uuid::new_v4()
    ))
}

fn key() -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Memory,
        vec![SafePathSegmentData::from_str("conv-log").unwrap()],
    )
    .unwrap()
}

fn member(name: &str, bytes: &[u8]) -> DatasetMemberData {
    DatasetMemberData::new(SafePathSegmentData::from_str(name).unwrap(), bytes.to_vec())
}

fn member_reference(
    revision: &DatasetRevisionData,
    name: &str,
    bytes: &[u8],
) -> DatasetMemberReferenceData {
    DatasetMemberReferenceData::from_manifest_member(
        revision.clone(),
        SafePathSegmentData::from_str(name).expect("safe member name"),
        bytes.len() as u64,
        revision_member_digest(bytes),
    )
}

#[tokio::test]
async fn patch_keeps_history_cold_and_checks_it_when_read_or_promoted() {
    let temp = tempfile::tempdir().unwrap();
    let adapter = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let key = key();
    let options = || WriteOptionsData::new(DurabilityData::ProcessCrashSafe);
    let empty = adapter.read_manifest(&key).await.unwrap();
    let history = (0..64)
        .map(|i| member(&format!("archive-{i}"), format!("body-{i}").as_bytes()))
        .collect::<Vec<_>>();
    let start = adapter
        .commit_atomic(&key, empty.revision(), &history, options())
        .await
        .unwrap();
    let mut current = start.revision().clone();
    for data in [b"a1", b"a2", b"a3"] {
        super::proto::MEMBER_READS.set(0);
        let receipt = adapter
            .commit_patch(&key, &current, &[member("active", data)], options())
            .await
            .unwrap();
        assert_eq!(receipt.visibility(), DatasetCommitVisibilityData::Visible);
        assert!(
            super::proto::MEMBER_READS.get() <= 2,
            "patch must not read the 64 archived bodies"
        );
        current = receipt.revision().clone();
    }
    assert!(adapter
        .commit_patch(
            &key,
            start.revision(),
            &[member("active", b"stale")],
            options()
        )
        .await
        .is_err());
    let store = temp.path().join("memory/conv-log/members");
    assert!(!store.join(super::proto::digest_bytes(b"a1")).exists());
    let active = member("active", b"a2");
    let DatasetReadOutcomeData::Found(old) = adapter
        .read_previous(&key, std::slice::from_ref(active.name()))
        .await
        .unwrap()
    else {
        panic!("missing previous")
    };
    assert_eq!(old.members(), &[active]);
    let archive = store.join(super::proto::digest_bytes(b"body-0"));
    std::fs::write(&archive, b"forged").unwrap();
    adapter
        .commit_patch(&key, &current, &[member("active", b"a4")], options())
        .await
        .unwrap();
    let reopened = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let target = std::slice::from_ref(history[0].name());
    assert!(reopened.read_consistent(&key, target).await.is_err());
    assert!(reopened.read_previous(&key, target).await.is_err());
    assert!(reopened.promote_previous(&key).await.is_err());
}

#[tokio::test]
async fn patch_cannot_mask_misdirected_archived_content_or_collect_a_case_alias() {
    let temp = tempfile::tempdir().unwrap();
    let adapter = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let key = key();
    let options = || WriteOptionsData::new(DurabilityData::ProcessCrashSafe);
    let empty = adapter.read_manifest(&key).await.unwrap();
    let history = member("archive", b"orig");
    let first = adapter
        .commit_atomic(
            &key,
            empty.revision(),
            &[history.clone(), member("live", b"fake")],
            options(),
        )
        .await
        .unwrap();
    let current = adapter
        .commit_patch(
            &key,
            first.revision(),
            &[member("active", b"one")],
            options(),
        )
        .await
        .unwrap();
    let root = temp.path().join("memory/conv-log");
    let rewrite = |generation: &str, address: String| {
        let path = root.join(generation).join("manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let entry = value["成员证据"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|m| m["名称"] == "archive")
            .unwrap();
        entry["内容摘要"] = address.into();
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    rewrite(
        "previous",
        super::proto::digest_bytes(b"orig").to_uppercase(),
    );
    let cold = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    assert!(cold
        .commit_patch(
            &key,
            current.revision(),
            &[member("active", b"two")],
            options()
        )
        .await
        .is_err());
    assert!(root
        .join("members")
        .join(super::proto::digest_bytes(b"orig"))
        .exists());
    rewrite("previous", super::proto::digest_bytes(b"orig"));
    let published = cold
        .commit_patch(
            &key,
            current.revision(),
            &[member("active", b"two")],
            options(),
        )
        .await
        .unwrap();
    assert!(root
        .join("members")
        .join(super::proto::digest_bytes(b"orig"))
        .exists());
    rewrite("primary", super::proto::digest_bytes(b"fake"));
    let corrupted = std::fs::read(root.join("primary/manifest.json")).unwrap();
    assert!(cold
        .commit_patch(
            &key,
            published.revision(),
            &[member("active", b"three")],
            options()
        )
        .await
        .is_err());
    assert_eq!(
        std::fs::read(root.join("primary/manifest.json")).unwrap(),
        corrupted
    );
    assert!(cold
        .read_consistent(&key, std::slice::from_ref(history.name()))
        .await
        .is_err());
    // 已有的共享成员清单没有地址校验，读取仍须核对独立的修订摘要。
    let mut legacy: serde_json::Value = serde_json::from_slice(&corrupted).unwrap();
    legacy.as_object_mut().unwrap().remove("地址校验").unwrap();
    std::fs::write(
        root.join("primary/manifest.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let previous_path = root.join("previous/manifest.json");
    let mut previous: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&previous_path).unwrap()).unwrap();
    previous
        .as_object_mut()
        .unwrap()
        .remove("地址校验")
        .unwrap();
    let previous = serde_json::to_vec(&previous).unwrap();
    std::fs::write(&previous_path, &previous).unwrap();
    assert!(cold
        .read_consistent(&key, std::slice::from_ref(history.name()))
        .await
        .is_err());
    assert!(
        cold.commit_patch(
            &key,
            published.revision(),
            &[member("active", b"retry")],
            options()
        )
        .await
        .is_err(),
        "旧清单不能在未验证的情况下覆盖健康的 previous"
    );
    assert_eq!(std::fs::read(&previous_path).unwrap(), previous);
    let DatasetReadOutcomeData::Found(read) = cold
        .read_previous(&key, std::slice::from_ref(history.name()))
        .await
        .unwrap()
    else {
        panic!("missing previous")
    };
    assert_eq!(read.members(), std::slice::from_ref(&history));
    rewrite("primary", super::proto::digest_bytes(b"orig"));
    super::proto::MEMBER_READS.set(0);
    let migrated = cold
        .commit_patch(
            &key,
            published.revision(),
            &[member("active", b"three")],
            options(),
        )
        .await
        .unwrap();
    assert!(super::proto::MEMBER_READS.get() >= 4);
    for generation in ["primary", "previous"] {
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join(generation).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert!(record["地址校验"].is_string());
    }
    let reopened = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    super::proto::MEMBER_READS.set(0);
    reopened
        .commit_patch(
            &key,
            migrated.revision(),
            &[member("active", b"four")],
            options(),
        )
        .await
        .unwrap();
    assert_eq!(super::proto::MEMBER_READS.get(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn incremental_commit_verifies_each_stable_member_once_and_rejects_restored_mtime() {
    use std::os::unix::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    let adapter = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let key = key();
    let options = || WriteOptionsData::new(DurabilityData::ProcessCrashSafe);
    let empty = adapter.read_manifest(&key).await.unwrap();
    let history = (0..64)
        .map(|index| {
            member(
                &format!("archive-{index}"),
                &format!("body-{index}").into_bytes(),
            )
        })
        .collect::<Vec<_>>();
    adapter
        .commit_atomic(&key, empty.revision(), &history, options())
        .await
        .unwrap();
    let archive = temp
        .path()
        .join("memory/conv-log/members")
        .join(super::proto::digest_bytes(b"body-0"));
    let modified = archive.metadata().unwrap().modified().unwrap();
    // 时间精度或文件身份不足时，发布后必须保守地重读这些文件。
    let fallback_reads = std::fs::read_dir(archive.parent().unwrap())
        .unwrap()
        .filter(|entry| {
            let meta = entry.as_ref().unwrap().metadata().unwrap();
            meta.ino() == 0 || meta.ctime_nsec() <= 0
        })
        .count();
    let update = |manifest: &DatasetManifestData, data: &[u8]| {
        DatasetChangeSetData::new(
            manifest.revision().clone(),
            vec![DatasetMemberChangeData::Replace(member("active", data))],
            history
                .iter()
                .map(|entry| manifest.member_evidence(entry.name()).unwrap().clone())
                .collect(),
        )
        .unwrap()
    };
    let mut manifest = adapter.read_manifest(&key).await.unwrap();
    for data in [b"a1", b"a2"] {
        super::proto::MEMBER_READS.set(0);
        let receipt = adapter
            .commit_incremental(&key, &update(&manifest, data), options())
            .await
            .unwrap();
        assert_eq!(receipt.visibility(), DatasetCommitVisibilityData::Visible);
        assert_eq!(
            super::proto::MEMBER_READS.get(),
            history.len() + fallback_reads + 1,
            "each commit must verify history from disk once, plus the new member"
        );
        manifest = adapter.read_manifest(&key).await.unwrap();
    }
    std::fs::write(&archive, b"forged").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&archive)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(adapter
        .commit_incremental(&key, &update(&manifest, b"a3"), options())
        .await
        .is_err());
    assert_eq!(
        adapter.read_manifest(&key).await.unwrap().revision(),
        manifest.revision()
    );
}

#[tokio::test]
async fn replacement_restages_missing_content_before_prepared_and_deduplicates_equal_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let mut adapter = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let options = || WriteOptionsData::new(DurabilityData::ProcessCrashSafe);
    let key = key();
    let empty = adapter.read_manifest(&key).await.unwrap();
    let active = member("active", b"same");
    let archive = member("archive", b"same");
    adapter
        .commit_atomic(
            &key,
            empty.revision(),
            std::slice::from_ref(&active),
            options(),
        )
        .await
        .unwrap();
    let current = adapter.read_manifest(&key).await.unwrap();
    let content = temp
        .path()
        .join("memory/conv-log/members")
        .join(super::proto::digest_bytes(b"same"));
    std::fs::remove_file(&content).unwrap();
    let changes = DatasetChangeSetData::new(
        current.revision().clone(),
        vec![
            DatasetMemberChangeData::Replace(active.clone()),
            DatasetMemberChangeData::Replace(archive.clone()),
        ],
        vec![],
    )
    .unwrap();
    adapter.set_faults(DatasetFaultInjector::requested("after_prepared"));
    let receipt = adapter
        .commit_incremental(&key, &changes, options())
        .await
        .unwrap();
    assert_eq!(
        receipt.visibility(),
        DatasetCommitVisibilityData::RecoveryPending
    );
    let reopened = FileSystemDatasetAdapter::new(temp.path()).unwrap();
    let requested = [active.name().clone(), archive.name().clone()];
    let DatasetReadOutcomeData::Found(read) =
        reopened.read_consistent(&key, &requested).await.unwrap()
    else {
        panic!("the complete prepared generation must recover");
    };
    assert_eq!(read.members(), &[active, archive]);
}

#[tokio::test]
async fn incremental_commit_persists_only_changed_member_content() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    let historical_members = (0..64)
        .map(|index| {
            member(
                &format!("history-{index:03}"),
                format!("payload-{index}").as_bytes(),
            )
        })
        .collect::<Vec<_>>();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &historical_members,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_manifest = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest");
    let current_revision = current_manifest.revision().clone();
    let changed_name = "history-000";
    let changes = DatasetChangeSetData::new(
        current_revision.clone(),
        vec![DatasetMemberChangeData::Replace(member(
            changed_name,
            b"changed",
        ))],
        historical_members
            .iter()
            .filter(|historical_member| historical_member.name().as_str() != changed_name)
            .map(|historical_member| {
                member_reference(
                    &current_revision,
                    historical_member.name().as_str(),
                    historical_member.bytes(),
                )
            })
            .collect(),
    )
    .expect("valid incremental change set");
    let dataset_path = root.join("memory").join("conv-log");
    adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("first incremental commit migrates legacy member content");
    let migrated_manifest = adapter
        .read_manifest(&key)
        .await
        .expect("read migrated manifest");
    let migrated_revision = migrated_manifest.revision().clone();
    let second_changes = DatasetChangeSetData::new(
        migrated_revision.clone(),
        vec![DatasetMemberChangeData::Replace(member(
            changed_name,
            b"changed-again",
        ))],
        historical_members
            .iter()
            .filter(|historical_member| historical_member.name().as_str() != changed_name)
            .map(|historical_member| {
                member_reference(
                    &migrated_revision,
                    historical_member.name().as_str(),
                    historical_member.bytes(),
                )
            })
            .collect(),
    )
    .expect("valid post-migration incremental change set");
    let content_files_before = dataset_member_content_file_count(&dataset_path);

    let receipt = adapter
        .commit_incremental(
            &key,
            &second_changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("incremental commit");
    // 提交必须完整落盘：RecoveryPending 意味着事务在成员发布链路中被中断
    // （crossed_commit 降级的 Ok 不是成功），后续内容断言将全部失真。
    assert_eq!(
        receipt.visibility(),
        DatasetCommitVisibilityData::Visible,
        "第二次增量提交必须完整落盘，实际 receipt={receipt:?}"
    );
    let content_files_after = dataset_member_content_file_count(&dataset_path);
    let member_store = dataset_path.join("members");
    // 替换一个成员恰好持久化一个新内容文件、回收一个被两代丢弃的最旧内容；
    // 历史成员内容永不重写，净增量归零而非无限累积。
    let member_store_listing = || -> Vec<String> {
        std::fs::read_dir(&member_store)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_else(|error| vec![format!("<read_dir failed: {error}>")])
    };
    // 事务状态现场：数据集根条目 + 两代 manifest + journal 的存在性与大小，
    // 用于在断言失败时区分「提交未执行 / 事务未完成 / GC 误删」。
    let transaction_listing = || -> Vec<String> {
        let mut items = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dataset_path) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                items.push(format!(
                    "{}({}B{})",
                    entry.file_name().to_string_lossy(),
                    size,
                    if path.is_dir() { "/" } else { "" }
                ));
            }
        }
        for generation in ["primary", "previous"] {
            let manifest = dataset_path.join(generation).join("manifest");
            match std::fs::metadata(&manifest) {
                Ok(meta) => items.push(format!("{generation}/manifest:{}B", meta.len())),
                Err(error) => items.push(format!("{generation}/manifest:<{error}>")),
            }
        }
        items.sort();
        items
    };
    assert_eq!(
        content_files_after - content_files_before,
        0,
        "replacing one member must persist exactly one new immutable content file and collect the single orphaned predecessor regardless of historical member count; before={content_files_before} after={content_files_after} members={:?}",
        member_store_listing()
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"changed-again"))
            .exists(),
        "the replaced member's new content must be persisted; expected={} members={:?} dataset={:?}",
        member_store.join(super::proto::digest_bytes(b"changed-again")).display(),
        member_store_listing(),
        transaction_listing()
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"changed"))
            .exists(),
        "content referenced by the previous generation must survive collection"
    );
    assert!(
        !member_store
            .join(super::proto::digest_bytes(b"payload-0"))
            .exists(),
        "content dropped by both primary and previous generations must be collected"
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"payload-63"))
            .exists(),
        "reused historical member content must survive collection"
    );
    assert!(
        !dataset_path.join("primary/blobs").exists(),
        "primary generation must reference shared member content instead of retaining a complete blobs tree"
    );
    assert!(
        !dataset_path.join("previous/blobs").exists(),
        "previous generation must reference shared member content instead of retaining a complete blobs tree"
    );

    let _ = std::fs::remove_dir_all(&root);
}

fn dataset_member_content_file_count(dataset_path: &std::path::Path) -> usize {
    let member_store = dataset_path.join("members");
    std::fs::read_dir(member_store)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
                .count()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_manifest_without_member_evidence_reads_and_migrates_on_incremental_commit() {
    let root = root();
    let dataset_path = root.join("memory").join("conv-log");
    let primary_blobs = dataset_path.join("primary").join("blobs");
    std::fs::create_dir_all(&primary_blobs).expect("create legacy primary blobs");
    let active = member("active", b"a1");
    let archive = member("archive", b"z1");
    let legacy_manifest = DatasetManifestData::new(vec![active.clone(), archive.clone()])
        .expect("legacy manifest domain value");
    std::fs::write(primary_blobs.join("active"), active.bytes()).expect("write legacy active");
    std::fs::write(primary_blobs.join("archive"), archive.bytes()).expect("write legacy archive");
    std::fs::write(
        dataset_path.join("primary").join("manifest.json"),
        serde_json::json!({
            "修订号": super::proto::encode_revision(legacy_manifest.revision().as_bytes()),
            "成员集合": ["active", "archive"]
        })
        .to_string(),
    )
    .expect("write legacy manifest without member evidence");

    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let requested = [
        SafePathSegmentData::from_str("active").expect("safe member name"),
        SafePathSegmentData::from_str("archive").expect("safe member name"),
    ];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key(), &requested)
        .await
        .expect("legacy manifest must remain readable")
    else {
        panic!("legacy generation should be found");
    };
    assert_eq!(read.members(), &[active.clone(), archive.clone()]);

    let changes = DatasetChangeSetData::new(
        legacy_manifest.revision().clone(),
        vec![DatasetMemberChangeData::Replace(member("active", b"a2"))],
        vec![member_reference(
            legacy_manifest.revision(),
            "archive",
            archive.bytes(),
        )],
    )
    .expect("valid migration change set");
    adapter
        .commit_incremental(
            &key(),
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("first incremental commit migrates legacy manifest");

    assert!(!dataset_path.join("primary/blobs").exists());
    assert!(!dataset_path.join("previous/blobs").exists());
    assert_eq!(dataset_member_content_file_count(&dataset_path), 3);
    let DatasetReadOutcomeData::Found(previous) =
        adapter.read_previous(&key(), &requested).await.unwrap()
    else {
        panic!("migrated previous generation must still exist");
    };
    assert_eq!(previous.members(), &[active, archive]);
    let persisted_manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dataset_path.join("primary/manifest.json")).expect("read migrated manifest"),
    )
    .expect("decode migrated manifest");
    assert_eq!(
        persisted_manifest["成员证据"]
            .as_array()
            .expect("migrated member evidence")
            .len(),
        2
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_manifest_with_revision_evidence_but_without_content_digests_reads_and_migrates() {
    let root = root();
    let dataset_path = root.join("memory").join("conv-log");
    let primary_blobs = dataset_path.join("primary").join("blobs");
    std::fs::create_dir_all(&primary_blobs).expect("create legacy primary blobs");
    let active = member("active", b"a1");
    let archive = member("archive", b"z1");
    let legacy_manifest = DatasetManifestData::new(vec![active.clone(), archive.clone()])
        .expect("legacy manifest domain value");
    std::fs::write(primary_blobs.join("active"), active.bytes()).expect("write legacy active");
    std::fs::write(primary_blobs.join("archive"), archive.bytes()).expect("write legacy archive");
    std::fs::write(
        dataset_path.join("primary").join("manifest.json"),
        serde_json::json!({
            "修订号": super::proto::encode_revision(legacy_manifest.revision().as_bytes()),
            "成员集合": ["active", "archive"],
            "成员证据": [
                {
                    "名称": "active",
                    "字节数": active.bytes().len(),
                    "修订摘要": super::proto::revision_member_digest_hex(active.bytes())
                },
                {
                    "名称": "archive",
                    "字节数": archive.bytes().len(),
                    "修订摘要": super::proto::revision_member_digest_hex(archive.bytes())
                }
            ]
        })
        .to_string(),
    )
    .expect("write legacy manifest without content digests");

    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let requested = [
        SafePathSegmentData::from_str("active").expect("safe member name"),
        SafePathSegmentData::from_str("archive").expect("safe member name"),
    ];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key(), &requested)
        .await
        .expect("legacy manifest with revision evidence must remain readable")
    else {
        panic!("legacy generation should be found");
    };
    assert_eq!(read.members(), &[active.clone(), archive.clone()]);

    let changes = DatasetChangeSetData::new(
        legacy_manifest.revision().clone(),
        vec![DatasetMemberChangeData::Replace(member("active", b"a2"))],
        vec![member_reference(
            legacy_manifest.revision(),
            "archive",
            archive.bytes(),
        )],
    )
    .expect("valid migration change set");
    adapter
        .commit_incremental(
            &key(),
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("first incremental commit migrates legacy manifest");

    assert!(!dataset_path.join("primary/blobs").exists());
    assert!(!dataset_path.join("previous/blobs").exists());
    assert_eq!(dataset_member_content_file_count(&dataset_path), 3);
    let DatasetReadOutcomeData::Found(previous) =
        adapter.read_previous(&key(), &requested).await.unwrap()
    else {
        panic!("migrated previous generation must still exist");
    };
    assert_eq!(previous.members(), &[active, archive]);
    let persisted_manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dataset_path.join("primary/manifest.json")).expect("read migrated manifest"),
    )
    .expect("decode migrated manifest");
    assert!(persisted_manifest["成员证据"]
        .as_array()
        .expect("migrated member evidence")
        .iter()
        .all(|member| member["内容摘要"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty())));

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incremental_commit_reuses_verified_member_and_publishes_complete_generation() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"a1"), member("archive", b"z1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest")
        .revision()
        .clone();
    let changes = DatasetChangeSetData::new(
        current_revision.clone(),
        vec![DatasetMemberChangeData::Replace(member("active", b"a2"))],
        vec![member_reference(&current_revision, "archive", b"z1")],
    )
    .expect("valid incremental change set");

    adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("incremental commit");

    let requested = [
        SafePathSegmentData::from_str("active").expect("safe member name"),
        SafePathSegmentData::from_str("archive").expect("safe member name"),
    ];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key, &requested)
        .await
        .expect("read complete generation")
    else {
        panic!("complete generation should exist");
    };
    assert_eq!(
        read.members(),
        &[member("active", b"a2"), member("archive", b"z1")]
    );

    let dataset_path = root.join("memory").join("conv-log");
    let shared_members = dataset_path.join("members");
    assert_eq!(
        std::fs::read_dir(&shared_members)
            .expect("shared member store")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
            .count(),
        3,
        "two initial members plus one changed value must occupy three immutable content files"
    );
    assert!(!dataset_path.join("primary/blobs").exists());
    assert!(!dataset_path.join("previous/blobs").exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incremental_commit_rejects_reused_member_when_primary_bytes_do_not_match_evidence() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"a1"), member("archive", b"z1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest")
        .revision()
        .clone();
    let invalid_reference = member_reference(&current_revision, "archive", b"other");
    let changes = DatasetChangeSetData::new(
        current_revision,
        vec![DatasetMemberChangeData::Replace(member("active", b"a2"))],
        vec![invalid_reference],
    )
    .expect("domain-valid reference");

    let error = adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect_err("mismatched reuse evidence must be rejected");

    assert!(matches!(
        error.category(),
        share::error::ErrorCategory::Storage
    ));
    let requested = [SafePathSegmentData::from_str("active").expect("safe member name")];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key, &requested)
        .await
        .expect("read unchanged primary")
    else {
        panic!("primary should remain readable");
    };
    assert_eq!(read.members(), &[member("active", b"a1")]);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incremental_commit_rejects_reused_member_missing_from_primary_manifest() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"a1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest")
        .revision()
        .clone();
    let changes = DatasetChangeSetData::new(
        current_revision.clone(),
        Vec::new(),
        vec![member_reference(&current_revision, "archive", b"z1")],
    )
    .expect("domain-valid reference");

    let error = adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect_err("missing source member must be rejected");

    assert!(matches!(
        error.category(),
        share::error::ErrorCategory::Storage
    ));

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incremental_commit_removes_only_explicit_omitted_member() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[
                member("active", b"a1"),
                member("archive", b"z1"),
                member("index", b"i1"),
            ],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest")
        .revision()
        .clone();
    let changes = DatasetChangeSetData::new(
        current_revision.clone(),
        Vec::new(),
        vec![
            member_reference(&current_revision, "active", b"a1"),
            member_reference(&current_revision, "index", b"i1"),
        ],
    )
    .expect("valid incremental change set")
    .with_removed_members(vec![
        SafePathSegmentData::from_str("archive").expect("safe member name")
    ])
    .expect("valid removal");

    adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("incremental removal");

    let manifest = adapter.read_manifest(&key).await.expect("read manifest");
    let names = manifest
        .members()
        .iter()
        .map(SafePathSegmentData::as_str)
        .collect::<Vec<_>>();
    assert_eq!(names, ["active", "index"]);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "current_thread")]
async fn incremental_commit_after_prepared_recovers_complete_generation() {
    let root = root();
    let mut adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"a1"), member("archive", b"z1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let current_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read current manifest")
        .revision()
        .clone();
    let changes = DatasetChangeSetData::new(
        current_revision.clone(),
        vec![DatasetMemberChangeData::Replace(member("active", b"a2"))],
        vec![member_reference(&current_revision, "archive", b"z1")],
    )
    .expect("valid incremental change set");

    adapter.set_faults(DatasetFaultInjector::requested("after_prepared"));
    let receipt = adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("post-Prepared failure is committed");
    assert_eq!(
        receipt.visibility(),
        DatasetCommitVisibilityData::RecoveryPending
    );
    adapter.clear_faults();

    let requested = [
        SafePathSegmentData::from_str("active").expect("safe member name"),
        SafePathSegmentData::from_str("archive").expect("safe member name"),
    ];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key, &requested)
        .await
        .expect("next lock entry rolls generation forward")
    else {
        panic!("recovered generation should exist");
    };
    assert_eq!(
        read.members(),
        &[member("active", b"a2"), member("archive", b"z1")]
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn init_success_emits_enter_then_ok() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = test_log::begin();
    let result = FileSystemDatasetAdapter::new(dir.path());
    drop(capture);

    assert!(result.is_ok(), "construction should succeed");
    let logs = test_log::drain();
    assert!(!logs.is_empty(), "adapter initialization must emit logs");
    let has_enter = logs.iter().any(|(level, message)| {
        *level == log::Level::Debug && message == "dataset_adapter init enter"
    });
    let has_ok = logs
        .iter()
        .any(|(level, message)| *level == log::Level::Info && message == "dataset_adapter init ok");
    assert!(has_enter, "expected an 'enter' log line, got {logs:?}");
    assert!(has_ok, "expected an Info-level 'ok' log line, got {logs:?}");
}

#[test]
fn init_failure_emits_enter_then_failed_at_error() {
    let file = tempfile::NamedTempFile::new().expect("temp file");
    let capture = test_log::begin();
    let result = FileSystemDatasetAdapter::new(file.path().join("subdir"));
    drop(capture);

    assert!(result.is_err(), "construction should fail");
    let logs = test_log::drain();
    assert!(!logs.is_empty(), "failed initialization must emit logs");
    let has_enter = logs.iter().any(|(level, message)| {
        *level == log::Level::Debug && message == "dataset_adapter init enter"
    });
    let has_failed = logs.iter().any(|(level, message)| {
        *level == log::Level::Error && message == "dataset_adapter init failed"
    });
    assert!(has_enter, "expected an 'enter' log line, got {logs:?}");
    assert!(
        has_failed,
        "expected a 'failed' log line at Error level, got {logs:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn commit_recovery_pending_emits_warn() {
    let root = root();
    let mut adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();

    let expected: DatasetRevisionData = adapter
        .read_manifest(&key)
        .await
        .expect("read_manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &expected,
            &[member("active", b"a1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("first commit");

    let expected: DatasetRevisionData = adapter
        .read_manifest(&key)
        .await
        .expect("read_manifest")
        .revision()
        .clone();

    adapter.set_faults(DatasetFaultInjector::requested("after_prepared"));
    let capture = test_log::begin();
    let receipt = adapter
        .commit_atomic(
            &key,
            &expected,
            &[member("active", b"a2")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await;
    let logs = test_log::drain();
    drop(capture);

    let receipt = receipt.expect("post-Prepared fault returns committed receipt");
    assert_eq!(
        receipt.visibility(),
        DatasetCommitVisibilityData::RecoveryPending,
        "expected RecoveryPending visibility"
    );
    assert!(
        logs.iter().any(|(level, message)| {
            *level == log::Level::Warn && message == "dataset_commit recovery_pending"
        }),
        "expected a recovery_pending Warn log, got {logs:?}"
    );

    drop(adapter);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "current_thread")]
async fn incremental_commit_collects_member_content_orphaned_by_older_generation() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let dataset_path = root.join("memory").join("conv-log");
    let member_store = dataset_path.join("members");

    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"v1"), member("pinned", b"keep")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");
    let digest_v1 = super::proto::digest_bytes(b"v1");
    assert!(
        member_store.join(&digest_v1).exists(),
        "seed generation must publish v1 content"
    );

    let second_revision = {
        let current = adapter
            .read_manifest(&key)
            .await
            .expect("read manifest after seed");
        let revision = current.revision().clone();
        let changes = DatasetChangeSetData::new(
            revision,
            vec![DatasetMemberChangeData::Replace(member("active", b"v2"))],
            vec![member_reference(
                &current.revision().clone(),
                "pinned",
                b"keep",
            )],
        )
        .expect("valid second change set");
        adapter
            .commit_incremental(
                &key,
                &changes,
                WriteOptionsData::new(DurabilityData::BestEffort),
            )
            .await
            .expect("second commit");
        adapter
            .read_manifest(&key)
            .await
            .expect("read manifest after second commit")
            .revision()
            .clone()
    };

    // 第二次提交后 previous 代仍引用 v1，成员内容必须保留。
    assert!(
        member_store.join(&digest_v1).exists(),
        "content referenced by the previous generation must survive collection"
    );

    let current_manifest = adapter
        .read_manifest(&key)
        .await
        .expect("read manifest after second commit");
    let changes = DatasetChangeSetData::new(
        second_revision,
        vec![DatasetMemberChangeData::Replace(member("active", b"v3"))],
        vec![member_reference(
            current_manifest.revision(),
            "pinned",
            b"keep",
        )],
    )
    .expect("valid third change set");
    adapter
        .commit_incremental(
            &key,
            &changes,
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("third commit");

    // 第三次提交后 primary 引用 v3、previous 引用 v2，v1 成为孤儿必须被回收。
    assert!(
        !member_store.join(&digest_v1).exists(),
        "content orphaned by both primary and previous generations must be collected"
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"v2"))
            .exists(),
        "content referenced by the previous generation must survive collection"
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"v3"))
            .exists(),
        "content referenced by the primary generation must survive collection"
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"keep"))
            .exists(),
        "reused member content must survive collection"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "current_thread")]
async fn dataset_read_entry_collects_pre_existing_orphan_member_content() {
    let root = root();
    let adapter = FileSystemDatasetAdapter::new(&root).expect("adapter init");
    let key = key();
    let dataset_path = root.join("memory").join("conv-log");
    let member_store = dataset_path.join("members");

    let empty_revision = adapter
        .read_manifest(&key)
        .await
        .expect("read empty manifest")
        .revision()
        .clone();
    adapter
        .commit_atomic(
            &key,
            &empty_revision,
            &[member("active", b"a1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("seed generation");

    // 模拟历史版本泄漏的孤儿内容文件：任何 manifest 均不引用。
    let orphan_digest = super::proto::digest_bytes(b"leaked-legacy-content");
    std::fs::write(member_store.join(&orphan_digest), b"leaked-legacy-content")
        .expect("plant pre-existing orphan content");

    let requested = [SafePathSegmentData::from_str("active").expect("safe member name")];
    let DatasetReadOutcomeData::Found(read) = adapter
        .read_consistent(&key, &requested)
        .await
        .expect("read after planting orphan")
    else {
        panic!("generation should be found");
    };
    assert_eq!(read.members(), &[member("active", b"a1")]);

    assert!(
        !member_store.join(&orphan_digest).exists(),
        "pre-existing orphan content must be collected on the next dataset entry"
    );
    assert!(
        member_store
            .join(super::proto::digest_bytes(b"a1"))
            .exists(),
        "referenced member content must survive collection"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn fault_injection_scopes_to_the_adapter_that_requested_it() {
    // 根因修复的行为表达：故障注入是 adapter 实例状态，不是进程全局 env——
    // 同进程内普通 adapter 的提交必须完整落盘，显式注入的 adapter 必须命中注入。
    let clean_root = root();
    let injected_root = root();
    let clean = FileSystemDatasetAdapter::new(&clean_root).expect("clean adapter");
    let mut injected = FileSystemDatasetAdapter::new(&injected_root).expect("injected adapter");
    injected.set_faults(DatasetFaultInjector::requested("after_prepared"));

    let empty_revision = clean
        .read_manifest(&key())
        .await
        .expect("read empty manifest")
        .revision()
        .clone();

    let clean_receipt = clean
        .commit_atomic(
            &key(),
            &empty_revision,
            &[member("active", b"a1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("clean adapter commit");
    assert_eq!(
        clean_receipt.visibility(),
        DatasetCommitVisibilityData::Visible,
        "普通 adapter 不得受同进程显式注入影响"
    );

    let injected_receipt = injected
        .commit_atomic(
            &key(),
            &empty_revision,
            &[member("active", b"a1")],
            WriteOptionsData::new(DurabilityData::BestEffort),
        )
        .await
        .expect("injected adapter commit");
    assert_eq!(
        injected_receipt.visibility(),
        DatasetCommitVisibilityData::RecoveryPending,
        "显式注入必须命中目标 adapter"
    );

    let _ = std::fs::remove_dir_all(&clean_root);
    let _ = std::fs::remove_dir_all(&injected_root);
}
