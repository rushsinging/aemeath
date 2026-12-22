use crate::session_dataset::committed_session_members;
use harness::adapters::session_scanner::SessionDatasetScanner;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use storage::{
    wire_file_system_dataset, DatasetKeyData, DatasetMemberData, DatasetReadOutcomeData,
    DurabilityData, SafePathSegmentData, StorageNamespaceData, WriteOptionsData,
};

fn segment(value: &str) -> SafePathSegmentData {
    SafePathSegmentData::from_str(value).expect("safe segment")
}

fn member(name: &str, bytes: &[u8]) -> DatasetMemberData {
    DatasetMemberData::new(segment(name), bytes.to_vec())
}

fn options() -> WriteOptionsData {
    WriteOptionsData::new(DurabilityData::ProcessCrashSafe)
}

fn session_key() -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![segment("proj"), segment("sess.dataset")],
    )
    .expect("dataset key")
}

fn dataset_dir(root: &Path) -> PathBuf {
    root.join("session").join("proj").join("sess.dataset")
}

fn step_member(text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "cursor": {"run_id": "run-1", "step_id": "step-1"},
        "step": {
            "step_id": "step-1",
            "outcome": {
                "finalize_cause": "Completed",
                "messages": [
                    {"role": "assistant", "content": [{"type": "text", "text": text}]}
                ]
            }
        }
    }))
    .expect("step json")
}

/// 真实 storage WAL 写入：已提交视图指向当前代；未提交尾、未提交正文与旧代不可见，
/// 邻近读取者（session scanner）只按映射读取。
#[tokio::test]
async fn committed_members_read_current_generation_and_ignore_uncommitted_tail() {
    let root = tempfile::tempdir().unwrap();
    let store = wire_file_system_dataset(root.path()).unwrap();
    let key = session_key();
    let empty = store.read_manifest(&key).await.unwrap();
    let first = store
        .commit_atomic(
            &key,
            empty.revision(),
            &[
                member("metadata.json", br#"{"id":"sess"}"#),
                member(
                    "session-state.json",
                    br#"{"id":"sess","committed_steps":[{"run_id":"run-1","step_id":"step-1"}]}"#,
                ),
                member("step.json", &step_member("旧代正文")),
            ],
            options(),
        )
        .await
        .expect("initial commit");
    let dir = dataset_dir(root.path());
    let first_members = committed_session_members(&dir).expect("first committed view");
    let first_digest = first_members
        .get("step.json")
        .cloned()
        .expect("step in first view");
    let first_body =
        std::fs::read_to_string(dir.join("members").join(&first_digest)).expect("first body");
    assert!(first_body.contains("旧代正文"));

    store
        .commit_patch(
            &key,
            first.revision(),
            &[member("step.json", &step_member("当前代正文"))],
            options(),
        )
        .await
        .expect("patch commit");
    let members = committed_session_members(&dir).expect("current committed view");
    let current_digest = members
        .get("step.json")
        .cloned()
        .expect("step in current view");
    assert_ne!(
        current_digest, first_digest,
        "committed view must not point at old generation"
    );
    let current_body =
        std::fs::read_to_string(dir.join("members").join(&current_digest)).expect("current body");
    assert!(current_body.contains("当前代正文"));
    assert!(!current_body.contains("旧代正文"));
    assert!(
        dir.join("members").join(&first_digest).exists(),
        "旧代正文仍作为不可变成员存在，但不应进入已提交视图"
    );
    let previous = store
        .read_previous(&key, &[segment("step.json")])
        .await
        .expect("read previous generation");
    let DatasetReadOutcomeData::Found(previous) = previous else {
        panic!("previous generation must remain addressable");
    };
    let previous_body = String::from_utf8(previous.members()[0].bytes().to_vec()).expect("utf8");
    assert!(previous_body.contains("旧代正文"));

    let report = SessionDatasetScanner::scan_dataset(&dir, &members);
    assert!(report.events.iter().any(|event| event.run_id == "run-1"));

    // members/ 中存在未列入已提交映射的正文：scanner 不读取。
    std::fs::write(
        dir.join("members").join("uncommitted-body"),
        step_member("未提交正文"),
    )
    .unwrap();
    let after_uncommitted = SessionDatasetScanner::scan_dataset(&dir, &members);
    assert_eq!(after_uncommitted.events.len(), report.events.len());

    // WAL 未提交尾部（撕裂记录）不影响已提交视图。
    let wal = dir.join("primary/session.wal");
    assert!(
        wal.exists(),
        "session commit must publish a write-ahead log"
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&wal)
        .unwrap()
        .write_all(b"\npartial-uncommitted-tail")
        .unwrap();
    let after_tail = committed_session_members(&dir).expect("uncommitted tail ignored");
    assert_eq!(after_tail, members);

    // 待恢复 journal 存在：拒绝打开已提交视图，NEVER 退化扫描 members/。
    std::fs::write(dir.join("journal.json"), b"{}").unwrap();
    assert!(committed_session_members(&dir).is_err());
}
