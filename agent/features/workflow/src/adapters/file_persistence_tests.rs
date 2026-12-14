//! 文件系统持久化测试（#2083；F 组 + 损坏 + 原子性）。

use std::fs;
use std::sync::Arc;

use super::*;
use crate::application::InMemoryWorkflowStore;
use crate::domain::snapshot::WorkflowSnapshotData;
use crate::domain::tool_data::CreateWorkflowSpec;
use crate::domain::{NodeKind, Role};
use crate::ports::{
    PersistenceError, WorkflowPersistence, WorkflowToolBackend, WorkflowTracePort as _,
};

fn minimal_spec() -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: "n".to_owned(),
        objective: "o".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: nid("root"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "r".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "d".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![crate::domain::EdgeDefinition {
            from_node_id: nid("root"),
            to_node_id: nid("done"),
        }],
    }
}

fn snapshot(workflow_id: &str) -> WorkflowSnapshotData {
    let spec = CreateWorkflowSpec {
        name: "n".to_owned(),
        objective: "o".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: nid("root"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "r".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "d".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![crate::domain::EdgeDefinition {
            from_node_id: nid("root"),
            to_node_id: nid("done"),
        }],
    };
    crate::application::WorkflowAggregate::new(spec, workflow_id, "t")
        .expect("valid")
        .to_snapshot()
}

#[test]
fn save_then_load_all_round_trip() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_1", &snapshot("wf_a"))
        .expect("save");
    let loaded = persistence.load_all("session_1").expect("load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].workflow_id, "wf_a");
    assert_eq!(loaded[0].node_entries.len(), 2);
}

#[test]
fn clear_index_keeps_entities() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_1", &snapshot("wf_a"))
        .expect("save");
    persistence.clear_index("session_1").expect("clear");
    // F4：实体仍在磁盘。
    assert!(dir.path().join("entities/wf_a.json").exists());
    // F3：索引清空后 load_all 为空。
    let loaded = persistence.load_all("session_1").expect("load");
    assert!(loaded.is_empty());
}

#[test]
fn corrupt_entity_fails_closed() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_1", &snapshot("wf_a"))
        .expect("save");
    // 破坏实体文件。
    fs::write(dir.path().join("entities/wf_a.json"), b"{ broken").expect("write");
    let error = persistence.load_all("session_1").expect_err("must fail");
    assert!(matches!(error, PersistenceError::Corrupt(_)), "{error:?}");
}

#[test]
fn missing_entity_referenced_by_index_fails_closed() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_1", &snapshot("wf_a"))
        .expect("save");
    fs::remove_file(dir.path().join("entities/wf_a.json")).expect("remove");
    let error = persistence.load_all("session_1").expect_err("must fail");
    assert!(matches!(error, PersistenceError::Corrupt(_)), "{error:?}");
}

#[test]
fn atomic_write_leaves_no_temp_residue() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    for round in 0..3 {
        let mut snap = snapshot("wf_a");
        snap.updated_at = format!("t{round}");
        persistence.save("session_1", &snap).expect("save");
    }
    let entities: Vec<_> = fs::read_dir(dir.path().join("entities"))
        .expect("entities dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    assert_eq!(entities, vec!["wf_a.json".to_string()], "无 .tmp 残留");
    let index: Vec<_> = fs::read_dir(dir.path().join("index"))
        .expect("index dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    assert_eq!(index, vec!["session_1.json".to_string()]);
}

/// 端到端：文件持久层 + backend 写穿 + resume（F5 三态经真实文件）。
#[tokio::test]
async fn end_to_end_resume_via_files() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));

    let spec = CreateWorkflowSpec {
        name: "e2e".to_owned(),
        objective: "o".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: nid("root"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "r".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "d".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![crate::domain::EdgeDefinition {
            from_node_id: nid("root"),
            to_node_id: nid("done"),
        }],
    };

    // 第一段：创建后挂起（Replanning → deactivate → Inactive(pending=Replanning)）。
    {
        let backend = crate::application::InMemoryWorkflowBackend::new(
            Arc::new(InMemoryWorkflowStore::with_persistence(
                persistence.clone(),
                "session_e2e",
            )),
            Box::new(|| "wf_e2e".to_owned()),
            Box::new(|| "t".to_owned()),
        );
        backend.create(spec.clone()).await.expect("create");
        backend
            .node_update(crate::domain::tool_data::UpdateNodeCommand {
                workflow_id: "wf_e2e".to_owned(),
                node_id: nid("root"),
                action: crate::domain::tool_data::NodeAction::Fail,
                conclusion: "boom".to_owned(),
                evidence_refs: vec![],
                successors: vec![],
                supersedes: Vec::new(),
                resolved_revision: None,
            })
            .await
            .expect("fail");
        backend
            .update(crate::domain::tool_data::UpdateWorkflowCommand {
                workflow_id: "wf_e2e".to_owned(),
                action: crate::domain::tool_data::LifecycleAction::Deactivate,
                summary: None,
                evidence_refs: vec![],
                objective: None,
                resolved_revision: None,
                superseded_by: None,
            })
            .await
            .expect("deactivate");
    }

    // 第二段：resume——恢复 Inactive(pending_mode=Replanning)（F5 第三态）。
    let resumed = crate::application::InMemoryWorkflowBackend::new(
        Arc::new(InMemoryWorkflowStore::with_persistence(
            persistence.clone(),
            "session_e2e",
        )),
        Box::new(|| "wf_x".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    let detail = resumed
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: "wf_e2e".to_owned(),
            include_facts: false,
        })
        .await
        .expect("query");
    assert_eq!(detail.status, crate::domain::WorkflowStatus::Inactive);
    assert_eq!(
        detail.pending_mode,
        Some(crate::domain::ActiveMode::Replanning)
    );
    assert_eq!(detail.nodes[0].status, crate::domain::NodeStatus::Failed);
}

// ── #2089 Session reset 与统一清理 ──

use crate::ports::WorkflowSessionReset;

/// 测试用 typed node id：把语义名 pad 成合法 `wnd_` + 11 base62。
fn nid(name: &str) -> crate::domain::NodeId {
    // 测试语义名 → 确定性 id（NodeId::new 对非法串做确定性 UUIDv7 映射），
    // 与聚合入口的输入归一使用同一函数，保证 fixture 与调用方一致。
    crate::domain::NodeId::new(name)
}

/// `/clear` 语义（F3/F4）：重置后不可见，实体仍在磁盘。
#[test]
fn session_reset_hides_workflows_but_keeps_entities() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    let store = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_r");
    let aggregate = crate::application::WorkflowAggregate::new(
        CreateWorkflowSpec {
            name: "r".to_owned(),
            objective: "o".to_owned(),
            root_node_id: nid("root"),
            nodes: vec![
                crate::domain::NodeDefinition {
                    node_id: nid("root"),
                    kind: NodeKind::Work,
                    role: Some(Role::Planner),
                    description: "r".to_owned(),
                    completion_criteria: None,
                },
                crate::domain::NodeDefinition {
                    node_id: nid("done"),
                    kind: NodeKind::Complete,
                    role: None,
                    description: "d".to_owned(),
                    completion_criteria: None,
                },
            ],
            edges: vec![crate::domain::EdgeDefinition {
                from_node_id: nid("root"),
                to_node_id: nid("done"),
            }],
        },
        "wf_reset",
        "t",
    )
    .expect("aggregate");
    store.insert(aggregate).expect("insert");
    store
        .persist_snapshot(
            &store
                .get("wf_reset")
                .unwrap()
                .lock()
                .unwrap()
                .snapshot_for_commit(),
        )
        .expect("persist snapshot");
    assert_eq!(persistence.load_all("session_r").unwrap().len(), 1);

    store.reset_session("session_r").expect("reset");

    // F3：索引清空后不可见。
    assert!(persistence.load_all("session_r").unwrap().is_empty());
    assert!(store.list(None).is_empty(), "内存表也清空");
    // F4：实体仍在磁盘。
    assert!(dir.path().join("entities/wf_reset.json").exists());
}

/// 统一清理：只删无引用实体，保留仍被索引引用的。
#[test]
fn cleanup_removes_only_orphan_entities() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    // session_a 引用 wf_keep；wf_orphan 无任何引用。
    persistence
        .save("session_a", &snapshot("wf_keep"))
        .expect("save keep");
    persistence
        .save("session_b", &snapshot("wf_orphan"))
        .expect("save orphan");
    persistence.clear_index("session_b").expect("clear b");

    let report = persistence.cleanup_orphan_entities().expect("cleanup");
    assert_eq!(report.scanned, 2);
    assert_eq!(report.referenced, 1);
    assert_eq!(report.removed, vec!["wf_orphan".to_owned()]);
    assert!(dir.path().join("entities/wf_keep.json").exists());
    assert!(!dir.path().join("entities/wf_orphan.json").exists());
}

/// 幂等：重复清理结果不变（第二次 removed 为空）。
#[test]
fn cleanup_is_idempotent() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_a", &snapshot("wf_orphan"))
        .expect("save");
    persistence.clear_index("session_a").expect("clear");

    let first = persistence.cleanup_orphan_entities().expect("first");
    assert_eq!(first.removed, vec!["wf_orphan".to_owned()]);
    let second = persistence.cleanup_orphan_entities().expect("second");
    assert!(second.removed.is_empty(), "重复执行不再删除");
    assert_eq!(second.scanned, 0);
}

/// 索引损坏时 fail-closed：不删除任何实体。
#[test]
fn cleanup_refuses_when_index_corrupt() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    persistence
        .save("session_a", &snapshot("wf_keep"))
        .expect("save");
    fs::write(dir.path().join("index/session_a.json"), b"{ broken").expect("corrupt");
    let error = persistence
        .cleanup_orphan_entities()
        .expect_err("must fail");
    assert!(matches!(error, PersistenceError::Corrupt(_)), "{error:?}");
    assert!(
        dir.path().join("entities/wf_keep.json").exists(),
        "不得删除"
    );
}

/// R7/S2：entity 成功而 index 失败时必须回滚 entity，查询读旧代，重试可用。
#[test]
fn index_failure_rolls_back_entity_and_is_retryable() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    let original = snapshot("wf_atomic");
    let mut revision_one = original.clone();
    revision_one.revision = 1;
    persistence
        .save("session_a", &revision_one)
        .expect("initial save");
    let entity = dir.path().join("entities/wf_atomic.json");
    let before = fs::read(&entity).expect("entity before");
    let mut revision_two = revision_one.clone();
    revision_two.revision = 2;
    revision_two.updated_at = "t2".to_owned();
    persistence.fail_next_index_write();

    let error = persistence
        .save("session_a", &revision_two)
        .expect_err("index write must fail");
    assert!(matches!(error, PersistenceError::Io(_)), "{error:?}");
    assert_eq!(
        fs::read(&entity).expect("entity after rollback"),
        before,
        "entity 必须回到上一代"
    );
    let loaded = persistence.load_all("session_a").expect("load old");
    assert_eq!(loaded[0].revision, 1, "失败候选不可见");

    persistence.save("session_a", &revision_two).expect("retry");
    let loaded = persistence.load_all("session_a").expect("load retry");
    assert_eq!(loaded[0].revision, 2);
}

/// S2：旧候选晚到不得覆盖新 revision。
#[test]
fn stale_candidate_cannot_overwrite_newer_revision() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    let mut revision_one = snapshot("wf_rev");
    revision_one.revision = 1;
    persistence.save("session_a", &revision_one).expect("rev1");
    let mut revision_two = revision_one.clone();
    revision_two.revision = 2;
    revision_two.updated_at = "t2".to_owned();
    revision_two.node_entries[0].draft = Some("newer draft".to_owned());
    persistence.save("session_a", &revision_two).expect("rev2");

    let error = persistence
        .save("session_a", &revision_one)
        .expect_err("stale candidate must fail");
    assert!(matches!(error, PersistenceError::Conflict(_)), "{error:?}");
    let loaded = persistence.load_all("session_a").expect("load");
    assert_eq!(loaded[0].revision, 2);
    assert_eq!(loaded[0].updated_at, "t2");
    assert_eq!(
        loaded[0].node_entries[0].draft.as_deref(),
        Some("newer draft")
    );
}

/// S2：同一 revision 重复提交是显式冲突，不静默成功。
#[test]
fn duplicate_revision_is_explicit_conflict() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    let mut revision_one = snapshot("wf_dup");
    revision_one.revision = 1;
    persistence.save("session_a", &revision_one).expect("rev1");
    let error = persistence
        .save("session_a", &revision_one)
        .expect_err("duplicate must conflict");
    assert!(matches!(error, PersistenceError::Conflict(_)), "{error:?}");
}

/// S2：进程在 entity rename 后、index rename 前退出，重启回退上一代。
#[test]
fn entity_ahead_of_index_falls_back_to_previous_generation() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    let mut revision_one = snapshot("wf_crash");
    revision_one.revision = 1;
    persistence.save("session_a", &revision_one).expect("rev1");

    let entity = dir.path().join("entities/wf_crash.json");
    let previous = dir.path().join("entities/wf_crash.prev.json");
    fs::copy(&entity, &previous).expect("copy prev");
    let mut revision_two = revision_one.clone();
    revision_two.revision = 2;
    revision_two.updated_at = "half-commit".to_owned();
    fs::write(&entity, serde_json::to_vec(&revision_two).expect("bytes")).expect("write entity");

    let loaded = persistence.load_all("session_a").expect("load fallback");
    assert_eq!(loaded[0].revision, 1, "半提交状态不可见");
    assert_eq!(loaded[0].updated_at, revision_one.updated_at);
}

/// RRR1：跨图 supersede 任一写入失败都留下 intent；冷启动/二次恢复收敛到双图提交，
/// 且恢复后可继续合法写入。
#[tokio::test]
async fn supersede_failure_recovers_both_graphs_idempotently() {
    for mode in 0..3 {
        let dir = tempfile::tempdir().expect("dir");
        let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
        let store = Arc::new(InMemoryWorkflowStore::with_persistence(
            persistence.clone(),
            "session_tx",
        ));
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let backend = crate::application::InMemoryWorkflowBackend::new(
            store.clone(),
            Box::new(move || {
                format!(
                    "wf_{}",
                    next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                )
            }),
            Box::new(|| "t".to_owned()),
        );
        backend.create(minimal_spec()).await.expect("create old");
        backend
            .node_update(crate::domain::tool_data::UpdateNodeCommand {
                workflow_id: "wf_1".to_owned(),
                node_id: nid("root"),
                action: crate::domain::tool_data::NodeAction::Fail,
                conclusion: "tail failed".to_owned(),
                evidence_refs: Vec::new(),
                successors: Vec::new(),
                supersedes: Vec::new(),
                resolved_revision: None,
            })
            .await
            .expect("fail root");
        match mode {
            0 => persistence.fail_entity_write_for_next("wf_1"),
            1 => persistence.fail_entity_write_for_next("wf_2"),
            _ => persistence.fail_index_write_after(1),
        }
        let error = backend
            .create_superseding(minimal_spec(), Some("wf_1".to_owned()))
            .await
            .expect_err("injected persistence failure");
        assert!(
            matches!(
                error,
                crate::domain::WorkflowToolError::PersistenceFailed { .. }
            ),
            "mode={mode}: {error:?}"
        );
        let tx_dir = dir.path().join("transactions");
        assert!(
            fs::read_dir(&tx_dir).expect("tx dir").next().is_some(),
            "mode={mode}: unresolved intent must remain"
        );

        // 第一次恢复再次失败（仅 mode=1 注入第二次新图写失败），第二次成功。
        if mode == 1 {
            persistence.fail_entity_write_for_next("wf_2");
            assert!(persistence.recover_supersessions("session_tx").is_err());
            assert!(fs::read_dir(&tx_dir).expect("tx dir").next().is_some());
        }

        let recovered = Arc::new(InMemoryWorkflowStore::with_persistence(
            persistence.clone(),
            "session_tx",
        ));
        {
            let old_arc = recovered.get("wf_1").expect("old");
            let old = old_arc.lock().unwrap();
            assert_eq!(old.status(), crate::domain::WorkflowStatus::Cancelled);
            assert_eq!(old.superseded_by(), Some("wf_2"));
        }
        {
            let new_arc = recovered.get("wf_2").expect("new");
            let new = new_arc.lock().unwrap();
            assert_eq!(new.status(), crate::domain::WorkflowStatus::Active);
            assert_eq!(new.supersedes(), Some("wf_1"));
        }
        assert!(
            fs::read_dir(&tx_dir).expect("tx dir").next().is_none(),
            "mode={mode}: intent must be removed after recovery"
        );

        // 恢复后继续合法写入（deactivate 新图），revision 正常推进。
        let backend2 = crate::application::InMemoryWorkflowBackend::new(
            recovered.clone(),
            Box::new(|| "wf_unused".to_owned()),
            Box::new(|| "t2".to_owned()),
        );
        let result = backend2
            .update(crate::domain::tool_data::UpdateWorkflowCommand {
                workflow_id: "wf_2".to_owned(),
                action: crate::domain::tool_data::LifecycleAction::Deactivate,
                summary: None,
                evidence_refs: Vec::new(),
                objective: None,
                resolved_revision: None,
                superseded_by: None,
            })
            .await
            .expect("subsequent write after recovery");
        assert_eq!(result.status, crate::domain::WorkflowStatus::Inactive);
    }
}

fn supersede_candidates() -> (
    WorkflowSnapshotData,
    WorkflowSnapshotData,
    WorkflowSnapshotData,
) {
    let mut previous = snapshot("wf_a");
    previous.revision = 1;
    previous.active_mode = Some(crate::domain::ActiveMode::Replanning);
    let mut old_b = previous.clone();
    old_b.revision = 2;
    old_b.status = crate::domain::WorkflowStatus::Cancelled;
    old_b.active_mode = None;
    old_b.superseded_by = Some("wf_b".to_owned());
    let mut new_b = snapshot("wf_b");
    new_b.revision = 1;
    new_b.supersedes = Some("wf_a".to_owned());
    (previous, old_b, new_b)
}

/// RRR F1：两个独立 persistence 竞争同一旧图的不同后继，锁内校验保证仅一个成功。
#[test]
fn concurrent_supersede_has_single_winner_and_no_loser_intent() {
    let dir = tempfile::tempdir().expect("dir");
    let seed = FileWorkflowPersistence::new(dir.path());
    let (previous, old_b, new_b) = supersede_candidates();
    seed.save("session_tx", &previous).expect("seed old");
    let mut old_c = old_b.clone();
    old_c.superseded_by = Some("wf_c".to_owned());
    let mut new_c = new_b.clone();
    new_c.workflow_id = "wf_c".to_owned();

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let root = dir.path().to_path_buf();
    let mut handles = Vec::new();
    for (old, new) in [
        (old_b.clone(), new_b.clone()),
        (old_c.clone(), new_c.clone()),
    ] {
        let root = root.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let persistence = FileWorkflowPersistence::new(root);
            barrier.wait();
            persistence.commit_superseding("session_tx", &old, &new)
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let successes = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(successes, 1, "exactly one successor wins: {results:?}");
    assert!(
        results
            .iter()
            .any(|result| matches!(result, Err(PersistenceError::Conflict(_)))),
        "loser must be explicit conflict: {results:?}"
    );
    let tx_dir = dir.path().join("transactions");
    let leftovers: Vec<_> = fs::read_dir(&tx_dir)
        .map(|dir| dir.flatten().collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "loser leaves no intent");

    let persistence = FileWorkflowPersistence::new(dir.path());
    let loaded = persistence.load_all("session_tx").expect("load");
    let old = loaded
        .iter()
        .find(|s| s.workflow_id == "wf_a")
        .expect("old");
    let winner = old.superseded_by.as_deref().expect("winner pointer");
    assert!(loaded.iter().any(|s| s.workflow_id == winner));
    let loser = if winner == "wf_b" { "wf_c" } else { "wf_b" };
    assert!(!loaded.iter().any(|s| s.workflow_id == loser));
    // 完全相同事务重复执行幂等成功。
    let (winner_old, winner_new) = if winner == "wf_b" {
        (old_b, new_b)
    } else {
        (old_c, new_c)
    };
    persistence
        .commit_superseding("session_tx", &winner_old, &winner_new)
        .expect("duplicate identical transaction");
}

/// RRR F4：提交完成但 intent 删除失败，后续版本推进后重放不得回退索引 revision/状态。
#[test]
fn stale_intent_replay_never_downgrades_index_or_resurrects_status() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = FileWorkflowPersistence::new(dir.path());
    let (previous, old_target, new_target) = supersede_candidates();
    persistence.save("session_tx", &previous).expect("seed");
    persistence.fail_next_intent_remove();
    let error = persistence
        .commit_superseding("session_tx", &old_target, &new_target)
        .expect_err("intent removal injected");
    assert!(matches!(error, PersistenceError::Io(_)), "{error:?}");
    assert!(
        fs::read_dir(dir.path().join("transactions"))
            .unwrap()
            .next()
            .is_some(),
        "intent retained after cleanup failure"
    );

    // 新图继续推进 2 代，旧图也推进 2 代（模拟后续合法写入）。
    let mut old_later = old_target.clone();
    old_later.revision = 3;
    persistence
        .save("session_tx", &old_later)
        .expect("old rev3");
    old_later.revision = 4;
    persistence
        .save("session_tx", &old_later)
        .expect("old rev4");
    let mut new_later = new_target.clone();
    for revision in 2..=4 {
        new_later.revision = revision;
        persistence
            .save("session_tx", &new_later)
            .expect("new advance");
    }
    persistence
        .recover_supersessions("session_tx")
        .expect("replay");
    let index = persistence.load_context("session_tx").expect("index");
    assert_eq!(index.workflow_revision("wf_a"), Some(4), "旧索引不得倒退");
    assert_eq!(index.workflow_revision("wf_b"), Some(4), "新索引不得倒退");
    assert!(persistence
        .load_all("session_tx")
        .expect("load")
        .iter()
        .any(|s| s.workflow_id == "wf_b"));
    let mut next = new_later;
    next.revision = 5;
    persistence
        .save("session_tx", &next)
        .expect("subsequent write after replay");
}

/// RRR F2：无 intent 的冲突失败不发布内存候选，内存与磁盘保持原图。
#[tokio::test]
async fn supersede_precheck_conflict_does_not_publish_in_memory() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    let store = Arc::new(InMemoryWorkflowStore::with_persistence(
        persistence.clone(),
        "session_e2",
    ));
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let backend = crate::application::InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(move || {
            format!(
                "wf_{}",
                next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            )
        }),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create old");
    backend
        .node_update(crate::domain::tool_data::UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: crate::domain::tool_data::NodeAction::Fail,
            conclusion: "tail failed".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("fail root");

    // 模拟另一进程推进了旧图磁盘 revision，backend 内存快照过期 → 无 intent 冲突。
    let mut external = persistence
        .load_one("session_e2", "wf_1")
        .expect("load")
        .expect("old");
    external.revision += 1;
    persistence
        .save("session_e2", &external)
        .expect("external advance");
    let error = backend
        .create_superseding(minimal_spec(), Some("wf_1".to_owned()))
        .await
        .expect_err("stale precheck");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::PersistenceFailed { .. }
    ));
    assert!(!store.recovery_pending(), "no intent → no recovery block");
    assert!(
        store.get("wf_2").is_err(),
        "candidate must not be published"
    );
    let old_arc = store.get("wf_1").expect("old still visible");
    let old = old_arc.lock().unwrap();
    assert_eq!(old.status(), crate::domain::WorkflowStatus::Active);
    assert_eq!(old.superseded_by(), None);
}

/// RRR F2：有 intent 的失败不发布新图，阻塞写入直到恢复；恢复后可继续推进。
#[tokio::test]
async fn supersede_intent_failure_blocks_writes_until_in_process_recovery() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    let store = Arc::new(
        InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_e2b")
            .with_project_dir("proj_e2"),
    );
    let trace = Arc::new(
        crate::adapters::FileWorkflowTraceStore::new(dir.path()).with_project_dir("proj_e2"),
    );
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let backend = crate::application::InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(move || {
            format!(
                "wf_{}",
                next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            )
        }),
        Box::new(|| "t".to_owned()),
    )
    .with_project_dir("proj_e2")
    .with_trace(trace.clone());
    backend.create(minimal_spec()).await.expect("create old");
    backend
        .node_update(crate::domain::tool_data::UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: crate::domain::tool_data::NodeAction::Fail,
            conclusion: "tail failed".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("fail root");
    persistence.fail_entity_write_for_next("wf_2");
    let error = backend
        .create_superseding(minimal_spec(), Some("wf_1".to_owned()))
        .await
        .expect_err("new graph write fails");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::PersistenceFailed { .. }
    ));
    // 同一进程内：不发布候选、不产生新图 trace、进入待恢复写阻塞。
    assert!(store.recovery_pending());
    assert!(store.get("wf_2").is_err());
    {
        let old_arc = store.get("wf_1").expect("old");
        let old = old_arc.lock().unwrap();
        assert_eq!(old.status(), crate::domain::WorkflowStatus::Active);
    }
    assert!(trace.overview("wf_2").expect("trace").is_empty());
    let blocked = backend
        .update(crate::domain::tool_data::UpdateWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            action: crate::domain::tool_data::LifecycleAction::Deactivate,
            summary: None,
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect_err("conflicting write blocked");
    assert!(matches!(
        blocked,
        crate::domain::WorkflowToolError::PersistenceFailed { .. }
    ));

    store.recover_supersessions().expect("in-process recovery");
    assert!(!store.recovery_pending());
    assert!(store.get("wf_2").is_ok());
    {
        let old_arc = store.get("wf_1").unwrap();
        assert_eq!(
            old_arc.lock().unwrap().status(),
            crate::domain::WorkflowStatus::Cancelled
        );
    }
    let next_backend = crate::application::InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_unused".to_owned()),
        Box::new(|| "t2".to_owned()),
    );
    next_backend
        .update(crate::domain::tool_data::UpdateWorkflowCommand {
            workflow_id: "wf_2".to_owned(),
            action: crate::domain::tool_data::LifecycleAction::Deactivate,
            summary: None,
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect("revision advances after recovery");
}

/// RRR F3：首次加载失败禁止写回空 context；故障解除后可完整恢复，首次读取失败可二次成功。
#[test]
fn startup_load_failure_never_overwrites_existing_index() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    for id in ["wf_a", "wf_b", "wf_c"] {
        persistence
            .save("session_f3", &snapshot(id))
            .expect("seed workflow");
    }
    let before = fs::read(dir.path().join("index/session_f3.json")).expect("index before");

    // 首次 load_context 失败、load_all 失败：lenient store 进入 load_failed，project 登记与写回必须被拒绝。
    persistence.fail_next_load_context();
    persistence.fail_next_load_all();
    let store = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_f3");
    let store = store.with_project_dir("proj_must_not_write");
    let after = fs::read(dir.path().join("index/session_f3.json")).expect("index after");
    assert_eq!(before, after, "load failure must not overwrite index");
    let context = persistence.load_context("session_f3").expect("context");
    assert_eq!(context.workflow_ids().len(), 3);
    assert_eq!(context.project_dir(), None);
    assert!(
        store.persist_snapshot(&snapshot("wf_d")).is_err(),
        "load-failed store must refuse overwrite writes"
    );

    // 首次 load_context 失败但 load_all 成功：二次读取 context 成功，不丢 3 张图。
    persistence.fail_next_load_context();
    let recovered = InMemoryWorkflowStore::try_with_persistence(persistence.clone(), "session_f3")
        .expect("second context read recovers");
    assert!(recovered.get("wf_a").is_ok());
    assert!(recovered.get("wf_b").is_ok());
    assert!(recovered.get("wf_c").is_ok());

    // 索引损坏：严格构造报错；lenient 登记项目不得覆盖损坏索引。
    fs::write(dir.path().join("index/session_f3.json"), b"{ broken").expect("corrupt");
    assert!(
        InMemoryWorkflowStore::try_with_persistence(persistence.clone(), "session_f3").is_err()
    );
    let corrupt_store = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_f3")
        .with_project_dir("proj_after_corrupt");
    assert!(corrupt_store.get("wf_a").is_err());
    assert_eq!(
        fs::read(dir.path().join("index/session_f3.json")).expect("corrupt bytes"),
        b"{ broken"
    );
}

/// RRR F3：project_dir 登记在索引锁内只改项目字段，保留登记期间并发新增的 Workflow。
#[test]
fn project_dir_update_merges_latest_index_and_rejects_conflict() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    persistence
        .save("session_f3b", &snapshot("wf_a"))
        .expect("seed a");
    let store = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_f3b");
    // 模拟登记项目字段期间另一写入者新增 wf_b。
    persistence
        .save("session_f3b", &snapshot("wf_b"))
        .expect("concurrent add b");
    let store = store.with_project_dir("proj_merge");
    let context = persistence.load_context("session_f3b").expect("context");
    assert_eq!(context.project_dir(), Some("proj_merge"));
    assert_eq!(
        context.workflow_ids().len(),
        2,
        "latest index ids preserved"
    );
    assert!(context.workflow_ids().iter().any(|id| id == "wf_b"));
    assert_eq!(store.context().project_dir(), Some("proj_merge"));
    let reloaded = InMemoryWorkflowStore::try_with_persistence(persistence.clone(), "session_f3b")
        .expect("reload");
    assert!(
        reloaded.get("wf_b").is_ok(),
        "concurrent workflow survives reload"
    );

    // 已有不同 project_dir 时拒绝覆盖，保留原可见范围。
    let conflicting = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_f3b")
        .with_project_dir("proj_other");
    assert_eq!(conflicting.context().project_dir(), Some("proj_merge"));
    let context = persistence.load_context("session_f3b").expect("context");
    assert_eq!(context.project_dir(), Some("proj_merge"));
    assert_eq!(context.workflow_ids().len(), 2);
}

/// RRR F8：同项目定向读取目标实体，无关损坏隔离，目标损坏报 Unavailable，写入仍被拒绝。
#[tokio::test]
async fn project_workflow_lookup_is_targeted_and_preserves_error_semantics() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    persistence
        .save("session_a", &snapshot("wf_1"))
        .expect("save wf1");
    persistence
        .save("session_a", &snapshot("wf_2"))
        .expect("save wf2");
    persistence
        .set_project_dir("session_a", "proj_p")
        .expect("project p");
    // 无关索引损坏不影响健康目标。
    fs::write(dir.path().join("index/session_corrupt.json"), b"{ broken").expect("corrupt index");
    persistence.reset_entity_reads();
    let found = persistence
        .project_workflow("proj_p", "wf_1")
        .expect("targeted lookup");
    assert!(found.is_some());
    assert_eq!(persistence.entity_read_count(), 1, "只读取目标实体");

    // 目标实体损坏：定向接口传播 Corrupt，backend 返回 Unavailable（不是 NotFound）。
    fs::write(dir.path().join("entities/wf_2.json"), b"{ broken").expect("corrupt target");
    assert!(matches!(
        persistence.project_workflow("proj_p", "wf_2"),
        Err(PersistenceError::Corrupt(_))
    ));

    let store_b = Arc::new(
        InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_b")
            .with_project_dir("proj_p"),
    );
    let backend_b = crate::application::InMemoryWorkflowBackend::new(
        store_b,
        Box::new(|| "wf_b".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_project_dir("proj_p");
    let access_wf1 = backend_b.trace_overview_access("wf_1");
    assert_eq!(
        access_wf1,
        crate::ports::TraceOverviewAccess::Visible {
            expects_trace: false
        },
        "access={access_wf1:?}"
    );
    assert_eq!(
        backend_b.trace_overview_access("wf_2"),
        crate::ports::TraceOverviewAccess::Unavailable
    );
    assert_eq!(
        backend_b.trace_overview_access("wf_unknown"),
        crate::ports::TraceOverviewAccess::NotFound
    );
    let store_q = Arc::new(
        InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_c")
            .with_project_dir("proj_q"),
    );
    let backend_q = crate::application::InMemoryWorkflowBackend::new(
        store_q,
        Box::new(|| "wf_c".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_project_dir("proj_q");
    assert_eq!(
        backend_q.trace_overview_access("wf_1"),
        crate::ports::TraceOverviewAccess::NotFound
    );
    // 跨 Session 只读可见性不放开写权限。
    let error = backend_b
        .update(crate::domain::tool_data::UpdateWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            action: crate::domain::tool_data::LifecycleAction::Deactivate,
            summary: None,
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect_err("cross-session write rejected");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::WorkflowNotVisible { .. }
    ));
}
