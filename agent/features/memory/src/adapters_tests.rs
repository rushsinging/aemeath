use super::{map_storage_error, AtomicDatasetMemoryStore, ProjectMemoryOpener};
use crate::adapters::MemoryPolicy;
use crate::{domain::*, ports::*};
use async_trait::async_trait;
use std::{str::FromStr, sync::Arc};
use storage as storage_api;

fn unique_root(case: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "aemeath-memory-dataset-{case}-{}",
        uuid::Uuid::new_v4()
    ))
}

fn entry(layer: MemoryLayer, content: &str) -> MemoryEntry {
    MemoryEntry::new(
        MemoryId::now_v7(),
        42,
        layer,
        MemoryCategory::Decision,
        content,
        MemorySource::User,
    )
    .unwrap()
}

fn project_key() -> ProjectMemoryKey {
    ProjectMemoryKey::derive("/contract/project", None).unwrap()
}

fn shared_storage(root: &std::path::Path) -> Arc<dyn storage_api::AtomicDatasetPort> {
    storage::wire_file_system_dataset(root).unwrap()
}

fn store(root: &std::path::Path) -> AtomicDatasetMemoryStore {
    AtomicDatasetMemoryStore::new(shared_storage(root), project_key())
}

#[test]
fn storage_error_acl_maps_only_semantic_categories() {
    // #1865 C：storage 只发布语义三档（Storage/Invalid/Unavailable）。
    let cases = [
        (
            share::error::ErrorCategory::Storage,
            MemoryStorageErrorKind::Io,
        ),
        (
            share::error::ErrorCategory::Unavailable,
            MemoryStorageErrorKind::Io,
        ),
        (
            share::error::ErrorCategory::Invalid,
            MemoryStorageErrorKind::Serialization,
        ),
    ];
    for (category, expected) in cases {
        let error = share::error::DomainError::from_parts("storage", category, "redacted by ACL");
        assert_eq!(map_storage_error(&error), expected);
    }
}

#[test]
fn adapter_is_memory_owned_store() {
    fn assert_store<T: MemoryDatasetStore<Revision = storage_api::DatasetRevisionData>>() {}
    assert_store::<AtomicDatasetMemoryStore>();
}

#[tokio::test]
async fn opener_reads_legacy_storage_manifest_without_member_evidence() {
    let root = unique_root("legacy-storage-manifest");
    let project = project_key();
    let expected_entry = entry(MemoryLayer::Project, "legacy dataset bytes");
    let expected_dataset = MemoryDataset::new(
        MemoryLayer::Project,
        vec![expected_entry.clone()],
        Vec::new(),
    )
    .expect("valid project memory dataset");
    let (active, archive) =
        crate::codec::encode_dataset(&expected_dataset).expect("encode project memory dataset");
    let active_member = storage_api::DatasetMemberData::new(
        storage_api::SafePathSegmentData::from_str("active").expect("safe active member"),
        active.clone(),
    );
    let archive_member = storage_api::DatasetMemberData::new(
        storage_api::SafePathSegmentData::from_str("archive").expect("safe archive member"),
        archive.clone(),
    );
    let storage = shared_storage(&root);
    let dataset_key = storage_api::DatasetKeyData::new(
        storage_api::StorageNamespaceData::Memory,
        vec![storage_api::SafePathSegmentData::from_str(project.as_str())
            .expect("safe project memory key")],
    )
    .expect("valid project dataset key");
    let empty_revision = storage
        .read_manifest(&dataset_key)
        .await
        .expect("read empty project manifest")
        .revision()
        .clone();
    storage
        .commit_atomic(
            &dataset_key,
            &empty_revision,
            &[active_member.clone(), archive_member.clone()],
            storage_api::WriteOptionsData::new(storage_api::DurabilityData::BestEffort),
        )
        .await
        .expect("seed project dataset");
    let dataset_path = root.join("memory").join(project.as_str());
    let primary_manifest_path = dataset_path.join("primary/manifest.json");
    let mut legacy_manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&primary_manifest_path).expect("read seeded manifest"),
    )
    .expect("decode seeded manifest");
    // 旧版 blobs 清单只含这两个字段，不能带入新版依赖成员证据的地址校验。
    legacy_manifest
        .as_object_mut()
        .expect("manifest object")
        .retain(|name, _| matches!(name.as_str(), "修订号" | "成员集合"));
    let primary_blobs = dataset_path.join("primary/blobs");
    std::fs::create_dir_all(&primary_blobs).expect("create legacy member layout");
    std::fs::write(primary_blobs.join("active"), active_member.bytes())
        .expect("write legacy active member");
    std::fs::write(primary_blobs.join("archive"), archive_member.bytes())
        .expect("write legacy archive member");
    std::fs::write(primary_manifest_path, legacy_manifest.to_string())
        .expect("write legacy manifest without member evidence");
    std::fs::remove_dir_all(dataset_path.join("members"))
        .expect("remove shared member layout to reproduce legacy storage");

    let opened = ProjectMemoryOpener::new(
        AtomicDatasetMemoryStore::new(storage, project),
        Arc::new(ScriptedLegacy {
            global: no_legacy(),
            project: no_legacy(),
        }),
    )
    .open(MemoryPolicy::default())
    .await
    .expect("legacy storage manifest should open");
    assert_eq!(
        opened.list(Some(MemoryLayer::Project)).await,
        vec![expected_entry]
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn filesystem_reopen_round_trip_keeps_each_layer_generation() {
    let root = unique_root("reopen");
    let first = store(&root);
    let empty_global = first.load_committed(MemoryLayer::Global).await.unwrap();
    let empty_project = first.load_committed(MemoryLayer::Project).await.unwrap();
    assert!(empty_global.dataset.active().is_empty());
    assert!(empty_project.dataset.active().is_empty());

    let global = MemoryDataset::new(
        MemoryLayer::Global,
        vec![entry(MemoryLayer::Global, "global decision")],
        vec![entry(MemoryLayer::Global, "global archive")],
    )
    .unwrap();
    let project = MemoryDataset::new(
        MemoryLayer::Project,
        vec![entry(MemoryLayer::Project, "project decision")],
        vec![entry(MemoryLayer::Project, "project archive")],
    )
    .unwrap();

    let global_receipt = first
        .commit(MemoryLayer::Global, &empty_global.revision, &global)
        .await
        .unwrap();
    let project_receipt = first
        .commit(MemoryLayer::Project, &empty_project.revision, &project)
        .await
        .unwrap();
    assert_eq!(global_receipt.visibility(), MemoryCommitVisibility::Visible);
    assert_eq!(
        project_receipt.visibility(),
        MemoryCommitVisibility::Visible
    );
    // Each layer owns an independent generation and therefore a distinct CAS
    // revision.
    assert_ne!(global_receipt.revision(), project_receipt.revision());
    drop(first);

    let reopened = store(&root);
    let loaded_global = reopened.load_committed(MemoryLayer::Global).await.unwrap();
    let loaded_project = reopened.load_committed(MemoryLayer::Project).await.unwrap();
    assert_eq!(loaded_global.dataset, global);
    assert_eq!(loaded_project.dataset, project);
    assert_eq!(&loaded_global.revision, global_receipt.revision());
    assert_eq!(&loaded_project.revision, project_receipt.revision());

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn stale_revision_rejects_layer_generation() {
    let root = unique_root("stale-cas");
    let store = store(&root);
    let stale = store
        .load_committed(MemoryLayer::Project)
        .await
        .unwrap()
        .revision;
    let first_project = MemoryDataset::new(
        MemoryLayer::Project,
        vec![entry(MemoryLayer::Project, "first")],
        vec![],
    )
    .unwrap();
    store
        .commit(MemoryLayer::Project, &stale, &first_project)
        .await
        .unwrap();

    let rejected_project = MemoryDataset::new(
        MemoryLayer::Project,
        vec![entry(MemoryLayer::Project, "must not publish")],
        vec![],
    )
    .unwrap();
    let error = store
        .commit(MemoryLayer::Project, &stale, &rejected_project)
        .await
        .unwrap_err();
    // 设计 04-ports-and-adapters §CAS：`commit_atomic` 的 CAS 冲突 MUST 映射为
    // ConcurrentWrite（失败路径重读 manifest 判定 revision 已变化），否则上层
    // reload + 重试永远不触发、用户看到误导性的「I/O 失败」。
    assert_eq!(
        error,
        MemoryError::Storage {
            kind: MemoryStorageErrorKind::ConcurrentWrite
        }
    );
    assert_eq!(
        store
            .load_committed(MemoryLayer::Project)
            .await
            .unwrap()
            .dataset,
        first_project
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[derive(Clone)]
struct ScriptedLegacy {
    global: LegacyMemoryLayer,
    project: LegacyMemoryLayer,
}

#[async_trait]
impl LegacyMemorySource for ScriptedLegacy {
    async fn probe(
        &self,
        layer: MemoryLayer,
    ) -> Result<LegacyMemoryLayer, LegacyMemorySourceError> {
        Ok(match layer {
            MemoryLayer::Global => self.global.clone(),
            MemoryLayer::Project => self.project.clone(),
        })
    }
}

fn no_legacy() -> LegacyMemoryLayer {
    LegacyMemoryLayer::default()
}

fn legacy_active(entries: &[MemoryEntry]) -> LegacyMemoryLayer {
    LegacyMemoryLayer {
        active: LegacyMemoryMember::Present(serde_json::to_vec(entries).unwrap()),
        archive: LegacyMemoryMember::Missing,
    }
}

#[tokio::test]
async fn opener_rejects_new_and_legacy_key_conflict() {
    let root = unique_root("legacy-conflict");
    let store = store(&root);
    let loaded = store.load_committed(MemoryLayer::Project).await.unwrap();
    store
        .commit(
            MemoryLayer::Project,
            &loaded.revision,
            &MemoryDataset::new(
                MemoryLayer::Project,
                vec![entry(MemoryLayer::Project, "new")],
                vec![],
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let source = ScriptedLegacy {
        global: no_legacy(),
        project: legacy_active(&[entry(MemoryLayer::Project, "legacy")]),
    };

    let result = ProjectMemoryOpener::new(store, Arc::new(source))
        .open(MemoryPolicy::default())
        .await;
    assert!(matches!(result, Err(MemoryOpenerError::LegacyKeyConflict)));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn opener_migrates_legacy_active_only_and_reopens_new_dataset() {
    let root = unique_root("legacy-migrate");
    let legacy_entry = entry(MemoryLayer::Project, "legacy active");
    let source = ScriptedLegacy {
        global: no_legacy(),
        project: legacy_active(std::slice::from_ref(&legacy_entry)),
    };
    let service = ProjectMemoryOpener::new(store(&root), Arc::new(source))
        .open(MemoryPolicy::default())
        .await
        .unwrap();
    assert_eq!(
        service.list(Some(MemoryLayer::Project)).await,
        vec![legacy_entry.clone()]
    );
    drop(service);

    let reopened = ProjectMemoryOpener::new(
        store(&root),
        Arc::new(ScriptedLegacy {
            global: no_legacy(),
            project: no_legacy(),
        }),
    )
    .open(MemoryPolicy::default())
    .await
    .unwrap();
    assert_eq!(
        reopened.list(Some(MemoryLayer::Project)).await,
        vec![legacy_entry]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn opener_fails_closed_on_corrupt_legacy_bytes() {
    let root = unique_root("legacy-corrupt");
    let source = ScriptedLegacy {
        global: no_legacy(),
        project: LegacyMemoryLayer {
            active: LegacyMemoryMember::Present(b"not-json".to_vec()),
            archive: LegacyMemoryMember::Missing,
        },
    };
    let result = ProjectMemoryOpener::new(store(&root), Arc::new(source))
        .open(MemoryPolicy::default())
        .await;
    assert!(matches!(result, Err(MemoryOpenerError::CorruptDataset)));
    let loaded = store(&root)
        .load_committed(MemoryLayer::Project)
        .await
        .unwrap();
    assert!(loaded.dataset.active().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn distinct_project_keys_share_global_and_isolate_project() {
    let root = unique_root("shared-global");
    let storage = shared_storage(&root);
    let project_a = ProjectMemoryKey::derive("/project/a", None).unwrap();
    let project_b = ProjectMemoryKey::derive("/project/b", None).unwrap();
    assert_ne!(project_a, project_b);
    let store_a = AtomicDatasetMemoryStore::new(Arc::clone(&storage), project_a);
    let store_b = AtomicDatasetMemoryStore::new(Arc::clone(&storage), project_b);

    // Store A publishes a shared global generation and its own project one.
    let global = MemoryDataset::new(
        MemoryLayer::Global,
        vec![entry(MemoryLayer::Global, "shared global")],
        vec![],
    )
    .unwrap();
    let global_revision = store_a
        .load_committed(MemoryLayer::Global)
        .await
        .unwrap()
        .revision;
    let global_receipt = store_a
        .commit(MemoryLayer::Global, &global_revision, &global)
        .await
        .unwrap();

    let project_a_data = MemoryDataset::new(
        MemoryLayer::Project,
        vec![entry(MemoryLayer::Project, "project a only")],
        vec![],
    )
    .unwrap();
    let project_a_revision = store_a
        .load_committed(MemoryLayer::Project)
        .await
        .unwrap()
        .revision;
    store_a
        .commit(MemoryLayer::Project, &project_a_revision, &project_a_data)
        .await
        .unwrap();

    // Store B has a different project key: it observes the same global
    // generation...
    let loaded_global = store_b.load_committed(MemoryLayer::Global).await.unwrap();
    assert_eq!(loaded_global.dataset, global);
    assert_eq!(&loaded_global.revision, global_receipt.revision());
    // ...yet its project generation is fully isolated and remains empty.
    let loaded_project = store_b.load_committed(MemoryLayer::Project).await.unwrap();
    assert!(loaded_project.dataset.active().is_empty());
    assert!(loaded_project.dataset.archive().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn confirmation_skips_os_lock_held_by_another_service() {
    use crate::service::MemoryService;
    let root = unique_root("confirm-os-lock");
    let lock_root = storage_api::SafeStorageRoot::open(&root).unwrap();
    let storage = shared_storage(&root);
    let first = MemoryService::open_with_clock(
        AtomicDatasetMemoryStore::with_lock_root(
            Arc::clone(&storage),
            project_key(),
            Some(lock_root.clone()),
        ),
        MemoryPolicy::default(),
        || 100,
    )
    .await
    .unwrap();
    let second = MemoryService::open_with_clock(
        AtomicDatasetMemoryStore::with_lock_root(storage, project_key(), Some(lock_root)),
        MemoryPolicy::default(),
        || 200,
    )
    .await
    .unwrap();
    let memory_entry = entry(MemoryLayer::Project, "confirmation os lock");
    first.write(memory_entry.clone()).await.unwrap();
    let permit = first.acquire_write_permit().await.unwrap();
    assert_eq!(
        second.confirm_hits(&[memory_entry.id], 200).await.unwrap(),
        0
    );
    drop(permit);
    assert_eq!(
        second.confirm_hits(&[memory_entry.id], 200).await.unwrap(),
        1
    );
    drop(first);
    drop(second);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn os_write_lock_blocks_second_service_until_released() {
    use crate::service::MemoryService;
    use std::time::Duration;

    let root = unique_root("os-write-lock");
    let lock_root = storage_api::SafeStorageRoot::open(&root).unwrap();
    let storage = shared_storage(&root);
    let store_a = AtomicDatasetMemoryStore::with_lock_root(
        Arc::clone(&storage),
        project_key(),
        Some(lock_root.clone()),
    );
    let store_b = AtomicDatasetMemoryStore::with_lock_root(storage, project_key(), Some(lock_root));
    let service_a = Arc::new(
        MemoryService::open_with_clock(store_a, MemoryPolicy::default(), || 100)
            .await
            .unwrap(),
    );
    let service_b = Arc::new(
        MemoryService::open_with_clock(store_b, MemoryPolicy::default(), || 100)
            .await
            .unwrap(),
    );

    let permit = service_a.acquire_write_permit().await.unwrap();
    let blocked = {
        let service_b = Arc::clone(&service_b);
        tokio::spawn(async move { service_b.acquire_write_permit().await })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !blocked.is_finished(),
        "跨 MemoryService 的 OS write.lock MUST 阻塞第二写者"
    );
    drop(permit);
    let second = tokio::time::timeout(Duration::from_secs(3), blocked)
        .await
        .expect("释放后应完成")
        .expect("join")
        .expect("acquire");
    drop(second);
}

#[tokio::test]
async fn stale_cas_commit_is_classified_as_concurrent_write() {
    // 真实 storage adapter：两个 store 持有同一 revision，第二个提交必须被判
    // 为并发冲突（而不是被折叠成 I/O 失败），否则上层 reload+重试永远不触发。
    let root = unique_root("cas-conflict");
    let store_a = store(&root);
    let store_b = store(&root);
    let layer = MemoryLayer::Project;

    let base_a = store_a.load_committed(layer).await.expect("load a");
    let base_b = store_b.load_committed(layer).await.expect("load b");
    assert_eq!(
        base_a.revision, base_b.revision,
        "两 store 起始 revision 相同"
    );

    let mut dataset_a = base_a.dataset.clone();
    dataset_a.active_mut().push(entry(layer, "第一个写者"));
    store_a
        .commit(layer, &base_a.revision, &dataset_a)
        .await
        .expect("首个提交成功");

    let mut dataset_b = base_b.dataset.clone();
    dataset_b.active_mut().push(entry(layer, "过期写者"));
    let error = store_b
        .commit(layer, &base_b.revision, &dataset_b)
        .await
        .expect_err("过期 revision 必须被拒绝");
    assert_eq!(
        error,
        MemoryError::Storage {
            kind: MemoryStorageErrorKind::ConcurrentWrite
        },
        "CAS 冲突必须映射为 ConcurrentWrite（可重试），而非 Io"
    );

    // 重新加载后同修订提交应成功（service 层重试路径的等价行为）。
    let refreshed = store_b.load_committed(layer).await.expect("reload");
    let mut dataset_b = refreshed.dataset.clone();
    dataset_b.active_mut().push(entry(layer, "重试写者"));
    store_b
        .commit(layer, &refreshed.revision, &dataset_b)
        .await
        .expect("刷新 revision 后提交应成功");
    let final_dataset = store_b.load_committed(layer).await.expect("final").dataset;
    assert_eq!(final_dataset.active().len(), 2, "两次提交都不得丢失");
}
