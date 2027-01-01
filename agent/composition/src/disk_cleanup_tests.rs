//! 落盘过期清理测试（roots / retention / now 全注入，零 env）。

use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use storage::{
    DatasetKeyData, DatasetMemberData, DurabilityData, SafePathSegmentData, StorageNamespaceData,
    WriteOptionsData,
};

use super::*;

const EXPIRED_AGO: Duration = Duration::from_secs(40 * 86_400);

fn temp_root(tag: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("aemeath-disk-cleanup-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp root");
    root
}

/// 把树内全部**文件** mtime 回拨（目录自身 mtime 无法回拨，且判定
/// 口径为成员优先，见 [`super::dir_newest_mtime`]）。
fn backdate_tree(path: &Path, when: SystemTime) {
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                backdate_tree(&child, when);
            } else {
                set_mtime(&child, when);
            }
        }
    }
}

fn set_mtime(path: &Path, when: SystemTime) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| fs::File::create(path))
        .expect("open for set_mtime");
    file.set_modified(when).expect("set_modified");
}

fn make_roots(root: &Path) -> DiskCleanupRoots {
    DiskCleanupRoots {
        session_datasets: root.join("state/session"),
        sessions: root.join("state/sessions"),
        tool_results: root.join("state/tool-results"),
        audit_usage: root.join("state/audit/usage"),
        tmp: root.join("state/tmp"),
        legacy_dirs: vec![
            root.join("agents/sessions"),
            root.join("agents/tool_outputs"),
        ],
        aemeath_home: root.join("home"),
    }
}

fn default_retention() -> share::config::cleanup::CleanupRetentionDaysConfig {
    share::config::cleanup::CleanupRetentionDaysConfig::default()
}

fn run(roots: &DiskCleanupRoots, dry_run: bool) -> DiskCleanupReport {
    run_disk_cleanup_with_roots(roots, &default_retention(), SystemTime::now(), dry_run)
}

fn face<'a>(report: &'a DiskCleanupReport, name: &str) -> &'a FaceCleanupReport {
    report
        .faces
        .iter()
        .find(|face| face.face == name)
        .unwrap_or_else(|| panic!("face {name} missing"))
}

/// 造一个过期 session 三件套（dataset + lock + background-process +
/// tool-results + ledger），并写入负载文件。
fn seed_expired_session(roots: &DiskCleanupRoots, id: &str) {
    let dataset = roots.session_datasets.join(format!("{id}.dataset"));
    fs::create_dir_all(&dataset).unwrap();
    fs::write(dataset.join("session.json"), b"payload").unwrap();
    fs::write(roots.sessions.join(format!("{id}.lock")), b"").unwrap();
    let bgp = roots.sessions.join(format!("{id}.background-process"));
    fs::create_dir_all(&bgp).unwrap();
    fs::write(bgp.join("bgp_1.log"), b"log").unwrap();
    let tr = roots.tool_results.join(id);
    fs::create_dir_all(&tr).unwrap();
    fs::write(tr.join("call_1"), b"tool result body").unwrap();
    fs::write(
        roots
            .session_datasets
            .join(format!("accepted-input-ledger-{id}.lock")),
        b"",
    )
    .unwrap();
    let when = SystemTime::now() - EXPIRED_AGO;
    backdate_tree(&dataset, when);
    backdate_tree(&bgp, when);
    backdate_tree(&tr, when);
    set_mtime(
        &roots
            .session_datasets
            .join(format!("accepted-input-ledger-{id}.lock")),
        when,
    );
    set_mtime(&roots.sessions.join(format!("{id}.lock")), when);
}

#[test]
fn expired_session_cascades_all_three_locations() {
    let root = temp_root("cascade");
    let roots = make_roots(&root);
    for dir in [
        &roots.session_datasets,
        &roots.sessions,
        &roots.tool_results,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    seed_expired_session(&roots, "0199aaaa-1111-7000-8000-000000000001");

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(!sessions.removed.is_empty());
    assert!(roots
        .session_datasets
        .join("0199aaaa-1111-7000-8000-000000000001.dataset")
        .read_dir()
        .is_err());
    assert!(!roots
        .sessions
        .join("0199aaaa-1111-7000-8000-000000000001.lock")
        .exists());
    assert!(!roots
        .sessions
        .join("0199aaaa-1111-7000-8000-000000000001.background-process")
        .exists());
    assert!(!roots
        .tool_results
        .join("0199aaaa-1111-7000-8000-000000000001")
        .exists());
    assert!(!roots
        .session_datasets
        .join("accepted-input-ledger-0199aaaa-1111-7000-8000-000000000001.lock")
        .exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn fresh_session_is_kept_intact() {
    let root = temp_root("fresh");
    let roots = make_roots(&root);
    for dir in [
        &roots.session_datasets,
        &roots.sessions,
        &roots.tool_results,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let id = "0199bbbb-2222-7000-8000-000000000002";
    let dataset = roots.session_datasets.join(format!("{id}.dataset"));
    fs::create_dir_all(&dataset).unwrap();
    fs::write(dataset.join("session.json"), b"payload").unwrap();
    fs::create_dir_all(roots.tool_results.join(id)).unwrap();

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(
        sessions.removed.is_empty(),
        "removed: {:?}",
        sessions.removed
    );
    assert!(dataset.join("session.json").exists());
    assert!(roots.tool_results.join(id).is_dir());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn orphan_tool_results_swept_only_when_expired() {
    let root = temp_root("orphan");
    let roots = make_roots(&root);
    for dir in [
        &roots.session_datasets,
        &roots.sessions,
        &roots.tool_results,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let old_id = "0199cccc-3333-7000-8000-000000000003";
    let fresh_id = "0199dddd-4444-7000-8000-000000000004";
    for (id, backdate) in [(old_id, true), (fresh_id, false)] {
        let dir = roots.tool_results.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("call_1"), b"body").unwrap();
        if backdate {
            backdate_tree(&dir, SystemTime::now() - EXPIRED_AGO);
        }
    }

    run(&roots, false);
    assert!(
        !roots.tool_results.join(old_id).exists(),
        "expired orphan swept"
    );
    assert!(
        roots.tool_results.join(fresh_id).is_dir(),
        "fresh orphan kept"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stale_revision_leftovers_follow_dataset_expiry() {
    let root = temp_root("stale");
    let roots = make_roots(&root);
    fs::create_dir_all(&roots.session_datasets).unwrap();
    let id = "0199eeee-5555-7000-8000-000000000005";
    // dataset 本体活跃，但 stale-revision 残留过期：锚点在 → 保留。
    let live = roots.session_datasets.join(format!("{id}.dataset"));
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("session.json"), b"payload").unwrap();
    let stale = roots
        .session_datasets
        .join(format!("{id}.dataset.stale-revision-29884"));
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("member.json"), b"stale payload").unwrap();
    backdate_tree(&stale, SystemTime::now() - EXPIRED_AGO);

    run(&roots, false);
    assert!(stale.is_dir(), "锚点活跃时 stale 残留保留");

    // 锚点删除后（模拟本体已清），残留按自身 mtime 兜底回收。
    fs::remove_dir_all(&live).unwrap();
    run(&roots, false);
    assert!(!stale.exists(), "孤儿 stale 残留回收");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dry_run_removes_nothing_but_previews_bytes() {
    let root = temp_root("dryrun");
    let roots = make_roots(&root);
    for dir in [
        &roots.session_datasets,
        &roots.sessions,
        &roots.tool_results,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    seed_expired_session(&roots, "0199ffff-6666-7000-8000-000000000006");

    let report = run(&roots, true);
    assert!(report.has_pending());
    assert!(report.total_reclaimed_bytes() > 0);
    assert!(roots
        .session_datasets
        .join("0199ffff-6666-7000-8000-000000000006.dataset")
        .is_dir());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn zero_days_disables_every_face() {
    let root = temp_root("disabled");
    let roots = make_roots(&root);
    fs::create_dir_all(&roots.session_datasets).unwrap();
    fs::create_dir_all(&roots.tmp).unwrap();
    fs::create_dir_all(&roots.audit_usage).unwrap();
    let retention = share::config::cleanup::CleanupRetentionDaysConfig {
        default: 0,
        ..default_retention()
    };
    let report = run_disk_cleanup_with_roots(&roots, &retention, SystemTime::now(), false);
    for face in report.faces.iter() {
        assert!(face.disabled, "face {} should be disabled", face.face);
        assert!(face.removed.is_empty());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn age_faces_sweep_expired_entries() {
    let root = temp_root("agefaces");
    let roots = make_roots(&root);
    fs::create_dir_all(&roots.audit_usage).unwrap();
    fs::create_dir_all(&roots.tmp).unwrap();
    let legacy = roots.legacy_dirs[0].clone();
    fs::create_dir_all(legacy.join("hashdir")).unwrap();

    let old_audit = roots.audit_usage.join("0199.jsonl");
    fs::write(&old_audit, b"[]").unwrap();
    set_mtime(&old_audit, SystemTime::now() - EXPIRED_AGO);
    let fresh_audit = roots.audit_usage.join("0200.jsonl");
    fs::write(&fresh_audit, b"[]").unwrap();

    let old_tmp = roots.tmp.join("scratch");
    fs::create_dir_all(&old_tmp).unwrap();
    fs::write(old_tmp.join("part.bin"), b"data").unwrap();
    backdate_tree(&old_tmp, SystemTime::now() - EXPIRED_AGO);

    let old_legacy = legacy.join("hashdir");
    fs::create_dir_all(&old_legacy).unwrap();
    fs::write(old_legacy.join("legacy.lock"), b"").unwrap();
    backdate_tree(&old_legacy, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, false);
    assert!(!old_audit.exists());
    assert!(fresh_audit.exists());
    assert!(!old_tmp.exists());
    assert!(!old_legacy.exists());
    assert!(face(&report, "audit").scanned >= 2);
    assert!(face(&report, "tmp").scanned >= 1);
    assert!(face(&report, "legacy").scanned >= 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sweep_is_idempotent_on_second_run() {
    let root = temp_root("idempotent");
    let roots = make_roots(&root);
    for dir in [
        &roots.session_datasets,
        &roots.sessions,
        &roots.tool_results,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    seed_expired_session(&roots, "01990000-7777-7000-8000-000000000007");
    run(&roots, false);
    let second = run(&roots, false);
    assert!(!second.has_pending(), "second run removes nothing");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn missing_roots_report_empty_not_error() {
    let root = temp_root("missing");
    let roots = make_roots(&root);
    let report = run(&roots, false);
    for face in report.faces.iter() {
        assert!(
            face.errors.is_empty(),
            "face {}: {:?}",
            face.face,
            face.errors
        );
        assert!(face.removed.is_empty());
    }
    assert!(!report.has_pending());
    let _ = fs::remove_dir_all(&root);
}

fn segment(value: &str) -> SafePathSegmentData {
    SafePathSegmentData::from_str(value).expect("safe segment")
}

/// 经真实生产存储写入端造 `<state_root>/session/[<scope>/]<id>.dataset`。
fn seed_real_dataset(state_root: &Path, scope: Option<&str>, id: &str) -> PathBuf {
    let store = storage::wire_file_system_dataset(state_root).expect("dataset adapter");
    let mut segments = Vec::new();
    if let Some(scope) = scope {
        segments.push(segment(scope));
    }
    let dataset_name = format!("{id}.dataset");
    segments.push(segment(&dataset_name));
    let key = DatasetKeyData::new(StorageNamespaceData::Session, segments).expect("dataset key");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let empty = store.read_manifest(&key).await.expect("initial manifest");
        let members = [
            DatasetMemberData::new(segment("metadata.json"), br#"{"id":"sess"}"#.to_vec()),
            DatasetMemberData::new(
                segment("session-state.json"),
                br#"{"committed_steps":[]}"#.to_vec(),
            ),
        ];
        store
            .commit_atomic(
                &key,
                empty.revision(),
                &members,
                WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
            )
            .await
            .expect("seed commit");
    });
    match scope {
        Some(scope) => state_root.join("session").join(scope).join(dataset_name),
        None => state_root.join("session").join(dataset_name),
    }
}

fn seed_expired_companions(roots: &DiskCleanupRoots, id: &str) {
    for dir in [
        &roots.sessions,
        &roots.tool_results,
        &roots.session_datasets,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let lock = roots.sessions.join(format!("{id}.lock"));
    fs::write(&lock, b"").unwrap();
    let bgp = roots.sessions.join(format!("{id}.background-process"));
    fs::create_dir_all(&bgp).unwrap();
    fs::write(bgp.join("bgp.log"), b"log").unwrap();
    let tool_results = roots.tool_results.join(id);
    fs::create_dir_all(&tool_results).unwrap();
    fs::write(tool_results.join("call_1"), b"body").unwrap();
    let ledger = roots
        .session_datasets
        .join(format!("accepted-input-ledger-{id}.lock"));
    fs::write(&ledger, b"").unwrap();
    let when = SystemTime::now() - EXPIRED_AGO;
    backdate_tree(&bgp, when);
    backdate_tree(&tool_results, when);
    set_mtime(&lock, when);
    set_mtime(&ledger, when);
}

fn assert_companions_present(roots: &DiskCleanupRoots, id: &str) {
    assert!(
        roots.sessions.join(format!("{id}.lock")).is_file(),
        "lock 伴随残留应保留"
    );
    assert!(
        roots
            .sessions
            .join(format!("{id}.background-process"))
            .is_dir(),
        "background-process 应保留"
    );
    assert!(roots.tool_results.join(id).is_dir(), "tool-results 应保留");
    assert!(
        roots
            .session_datasets
            .join(format!("accepted-input-ledger-{id}.lock"))
            .is_file(),
        "accepted-input-ledger 应保留"
    );
}

fn assert_companions_absent(roots: &DiskCleanupRoots, id: &str) {
    assert!(!roots.sessions.join(format!("{id}.lock")).exists());
    assert!(!roots
        .sessions
        .join(format!("{id}.background-process"))
        .exists());
    assert!(!roots.tool_results.join(id).exists());
    assert!(!roots
        .session_datasets
        .join(format!("accepted-input-ledger-{id}.lock"))
        .exists());
}

#[test]
fn scoped_real_dataset_cleanup_keeps_lock_and_reclaims_companions() {
    let root = temp_root("scoped-real");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a111-1111-7000-8000-000000000011";
    let dataset = seed_real_dataset(&state_root, Some("proj-alpha"), id);
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(
        sessions
            .removed
            .iter()
            .any(|entry| entry == &format!("session {id}")),
        "removed: {:?}",
        sessions.removed
    );
    assert!(dataset.join("dataset.lock").is_file(), "锁文件保留");
    assert!(!dataset.join("primary").exists(), "已提交负载已清理");
    assert!(!dataset.join("members").exists(), "成员目录已清理");
    assert_companions_absent(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn flat_real_dataset_cleanup_keeps_lock_and_reclaims_companions() {
    let root = temp_root("flat-real");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a222-2222-7000-8000-000000000012";
    let dataset = seed_real_dataset(&state_root, None, id);
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(dataset.join("dataset.lock").is_file(), "锁文件保留");
    assert!(!dataset.join("primary").exists());
    assert_companions_absent(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dry_run_real_dataset_previews_without_deleting() {
    let root = temp_root("dryrun-real");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a333-3333-7000-8000-000000000013";
    let dataset = seed_real_dataset(&state_root, Some("proj-dry"), id);
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, true);
    let sessions = face(&report, "sessions");
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(report.has_pending());
    assert!(report.total_reclaimed_bytes() > 0);
    assert!(dataset.join("primary").is_dir(), "dry-run 不删数据集负载");
    assert!(dataset.join("members").is_dir());
    assert!(dataset.join("dataset.lock").is_file());
    assert_companions_present(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn held_dataset_lock_skips_dry_run_and_execution() {
    let root = temp_root("locked");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a444-4444-7000-8000-000000000014";
    let dataset = seed_real_dataset(&state_root, Some("proj-lock"), id);
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dataset.join("dataset.lock"))
        .expect("open dataset lock");
    held.try_lock().expect("hold dataset lock");

    let dry = run(&roots, true);
    assert!(face(&dry, "sessions").removed.is_empty());
    let exec = run(&roots, false);
    let sessions = face(&exec, "sessions");
    assert!(
        sessions.removed.is_empty(),
        "锁持有时不清理: {:?}",
        sessions.removed
    );
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(dataset.join("primary").is_dir(), "dataset 负载保留");
    assert!(dataset.join("members").is_dir());
    assert_companions_present(&roots, id);

    // 显式 unlock 释放 OFD 级 flock：并发测试（git/bash 子进程）在 fork→exec 窗口会短暂复制
    // fd，仅靠 drop(held) 关闭当前 fd 在子进程 exec 完成前不会释放 flock，导致随后的非阻塞加锁偶发 WouldBlock。
    held.unlock().expect("release dataset lock");
    drop(held);
    let after = run(&roots, false);
    assert!(
        !face(&after, "sessions").removed.is_empty(),
        "锁释放后应完成过期清理: {:?}",
        face(&after, "sessions")
    );
    assert!(!dataset.join("primary").exists());
    assert!(dataset.join("dataset.lock").is_file());
    assert_companions_absent(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn corruption_evidence_blocks_cleanup_without_touching_companions() {
    let root = temp_root("corrupt");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a555-5555-7000-8000-000000000015";
    let dataset = seed_real_dataset(&state_root, Some("proj-corrupt"), id);
    fs::write(dataset.join("corruption.marker"), b"preserve").unwrap();
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(
        sessions.removed.is_empty(),
        "损坏证据必须跳过整组: {:?}",
        sessions.removed
    );
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert_eq!(
        fs::read(dataset.join("corruption.marker")).unwrap(),
        b"preserve"
    );
    assert!(dataset.join("primary").is_dir());
    assert!(dataset.join("members").is_dir());
    assert_companions_present(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lost_lock_file_never_downgrades_real_session_to_recursive_deletion() {
    let root = temp_root("lost-lock");
    let roots = make_roots(&root);
    let id = "0199a555-5555-7000-8000-000000000018";
    let dataset = seed_real_dataset(&root.join("state"), Some("proj-lost-lock"), id);
    fs::remove_file(dataset.join("dataset.lock")).unwrap();
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);
    let report = run(&roots, false);
    assert!(face(&report, "sessions").removed.is_empty());
    assert!(dataset.join("primary/manifest.json").is_file());
    assert_companions_present(&roots, id);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn gc_leftover_lock_only_directory_is_not_cleanable() {
    let root = temp_root("lock-only");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a666-6666-7000-8000-000000000016";
    let dataset = seed_real_dataset(&state_root, None, id);
    seed_expired_companions(&roots, id);
    backdate_tree(&dataset, SystemTime::now() - EXPIRED_AGO);

    let first = run(&roots, false);
    assert!(!face(&first, "sessions").removed.is_empty());
    assert!(dataset.join("dataset.lock").is_file());
    assert_companions_absent(&roots, id);

    let second = run(&roots, false);
    let sessions = face(&second, "sessions");
    assert!(
        !second.has_pending() && sessions.removed.is_empty(),
        "gc 后残留目录再次运行不计作可清理: {:?}",
        sessions.removed
    );
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(
        dataset.join("dataset.lock").is_file(),
        "锁文件独存目录不删除"
    );
    assert!(dataset.is_dir());

    // 手工造的仅锁文件过期目录同样不计作可清理。
    let only_lock_id = "0199a677-6777-7000-8000-000000000017";
    let only_lock = roots
        .session_datasets
        .join(format!("{only_lock_id}.dataset"));
    fs::create_dir_all(&only_lock).unwrap();
    fs::write(only_lock.join("dataset.lock"), b"").unwrap();
    set_mtime(
        &only_lock.join("dataset.lock"),
        SystemTime::now() - EXPIRED_AGO,
    );
    let third = run(&roots, false);
    assert!(face(&third, "sessions").removed.is_empty());
    assert!(only_lock.join("dataset.lock").is_file());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn active_scoped_same_id_protects_companions_from_orphan_sweep() {
    let root = temp_root("active-scoped");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a777-7777-7000-8000-000000000018";
    let dataset = seed_real_dataset(&state_root, Some("proj-active"), id);
    seed_expired_companions(&roots, id);

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(
        sessions.removed.is_empty(),
        "活跃 scoped dataset 伴随残留不得误删: {:?}",
        sessions.removed
    );
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(dataset.join("primary").is_dir());
    assert!(dataset.join("members").is_dir());
    assert_companions_present(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn active_same_id_in_one_scope_blocks_companions_for_expired_sibling() {
    let root = temp_root("same-id-scopes");
    let roots = make_roots(&root);
    let state_root = root.join("state");
    let id = "0199a888-8888-7000-8000-000000000019";
    let active = seed_real_dataset(&state_root, Some("proj-active"), id);
    let expired = seed_real_dataset(&state_root, Some("proj-expired"), id);
    seed_expired_companions(&roots, id);
    backdate_tree(&expired, SystemTime::now() - EXPIRED_AGO);

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(sessions.errors.is_empty(), "errors: {:?}", sessions.errors);
    assert!(!expired.join("primary").exists(), "过期副本已清空");
    assert!(expired.join("dataset.lock").is_file(), "过期副本锁文件保留");
    assert!(active.join("primary").is_dir(), "活跃副本保留");
    assert!(active.join("members").is_dir());
    assert!(
        sessions.removed.is_empty(),
        "活跃同 id 存在时 companions 不得回收: {:?}",
        sessions.removed
    );
    assert_companions_present(&roots, id);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn symlinked_scoped_and_flat_datasets_are_not_followed() {
    use std::os::unix::fs::symlink;

    let root = temp_root("symlink");
    let roots = make_roots(&root);
    let external_root = root.join("external-state");
    let scoped_id = "0199a999-9999-7000-8000-000000000020";
    let flat_id = "0199aaaa-aaaa-7000-8000-000000000021";
    let external_scoped = seed_real_dataset(&external_root, Some("ext-scope"), scoped_id);
    let external_flat = seed_real_dataset(&external_root, None, flat_id);
    let when = SystemTime::now() - EXPIRED_AGO;
    backdate_tree(&external_scoped, when);
    backdate_tree(&external_flat, when);

    fs::create_dir_all(&roots.session_datasets).unwrap();
    let scope_link = roots.session_datasets.join("scope-link");
    symlink(external_root.join("session").join("ext-scope"), &scope_link).unwrap();
    let flat_link = roots.session_datasets.join(format!("{flat_id}.dataset"));
    symlink(&external_flat, &flat_link).unwrap();

    let report = run(&roots, false);
    let sessions = face(&report, "sessions");
    assert!(
        sessions.removed.is_empty(),
        "符号链接不得进入清理: {:?}",
        sessions.removed
    );
    assert!(
        external_scoped.join("primary").is_dir(),
        "scope 符号链接不跟随"
    );
    assert!(external_scoped.join("members").is_dir());
    assert!(
        external_flat.join("primary").is_dir(),
        "flat 符号链接不跟随"
    );
    assert!(external_flat.join("members").is_dir());
    assert!(
        fs::symlink_metadata(&scope_link).is_ok(),
        "符号链接本身保留"
    );
    assert!(fs::symlink_metadata(&flat_link).is_ok());
    let _ = fs::remove_dir_all(&root);
}
