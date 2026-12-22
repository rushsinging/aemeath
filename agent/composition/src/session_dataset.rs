//! session dataset 读取的组合入口。
//!
//! storage 在数据集锁内校验 WAL 与清单后给出已提交成员视图；CLI eval 与
//! 生产 RSI 证据流共用本入口。清单/WAL 不可信时返回错误，调用者 MUST
//! 跳过该数据集，NEVER 回退扫描 `members/` 目录（避免读到旧代或未提交正文）。

use std::collections::BTreeMap;
use std::path::Path;

/// 读取数据集已提交成员：成员逻辑名 → `members/` 下不可变内容摘要文件名。
pub fn committed_session_members(dataset_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    if !dataset_dir.is_dir() {
        return Err(format!(
            "读取已提交会话清单（primary/manifest.json）失败：数据集目录不存在 {}",
            dataset_dir.display()
        ));
    }
    let root = storage::SafeStorageRoot::open(dataset_dir).map_err(|error| {
        format!(
            "打开会话数据集失败 {}: {}",
            dataset_dir.display(),
            error.message()
        )
    })?;
    root.committed_session_members().map_err(|error| {
        format!(
            "读取已提交会话清单（primary/manifest.json）失败 {}: {}",
            dataset_dir.display(),
            error.message()
        )
    })
}

/// 使用真实数据集写入端为 CLI 的离线评测测试准备一次性会话。
#[cfg(feature = "session-fixtures")]
pub fn write_fixture(dataset: &Path, members: &[(String, Vec<u8>)]) -> BTreeMap<String, String> {
    use storage::{
        DatasetKeyData, DatasetMemberData, DurabilityData, StorageNamespaceData, WriteOptionsData,
    };
    let parent = dataset.parent().unwrap();
    let root = parent.join(uuid::Uuid::now_v7().to_string());
    let key = DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec!["fixture.dataset".parse().unwrap()],
    )
    .unwrap();
    let source = root.join("session/fixture.dataset");
    if dataset.exists() {
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::rename(dataset, &source).unwrap();
    }
    let entries = members
        .iter()
        .map(|(name, bytes)| DatasetMemberData::new(name.parse().unwrap(), bytes.clone()))
        .collect::<Vec<_>>();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let store = storage::wire_file_system_dataset(&root).unwrap();
            let initial = store.read_manifest(&key).await.unwrap();
            store
                .commit_atomic(
                    &key,
                    initial.revision(),
                    &entries,
                    WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
                )
                .await
                .unwrap();
        });
    std::fs::rename(&source, dataset).unwrap();
    std::fs::remove_dir(root.join("session")).unwrap();
    std::fs::remove_dir(root).unwrap();
    committed_session_members(dataset).unwrap()
}

#[cfg(test)]
#[path = "session_dataset_tests.rs"]
mod session_dataset_tests;
