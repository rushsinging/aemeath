use super::*;
use crate::domain::git::tests::{FakeGit, WorktreeAddCall};

fn st(cwd: &str) -> WorkspaceState {
    WorkspaceState::new(PathBuf::from(cwd))
}

fn st_with_worktrees_root(cwd: &str, worktrees_root: &str) -> WorkspaceState {
    WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: cwd.to_string(),
            git_common_dir: Some(format!("{cwd}/.git")),
        },
        PathBuf::from(cwd),
        PathBuf::from(cwd),
        WorktreeKind::Primary,
        PathBuf::from(worktrees_root),
    )
}

fn unique_temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "aemeath_project_state_{name}_{}_{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

#[test]
fn init_consistent() {
    let s = st("/repo");
    assert_eq!(s.workspace_root, PathBuf::from("/repo"));
    assert_eq!(s.path_base, PathBuf::from("/repo"));
    assert!(s.stack.is_empty());
}

#[test]
fn resolve_relative_uses_path_base() {
    let mut s = st("/repo");
    s.path_base = PathBuf::from("/repo/sub");
    assert_eq!(
        s.resolve(Path::new("a/b.rs")),
        PathBuf::from("/repo/sub/a/b.rs")
    );
    assert_eq!(s.resolve(Path::new("/abs/x")), PathBuf::from("/abs/x"));
}

#[test]
fn exit_empty_stack_errors() {
    let mut s = st("/repo");
    assert_eq!(
        s.exit(&FakeGit::default()),
        Err(share::error::DomainError::from(WorkspaceError::EmptyStack))
    );
}

#[test]
fn exit_pops_and_restores() {
    let root = unique_temp_dir("exit_restore");
    let common = root.join(".git");
    let mut s = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        root.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );
    s.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: root.clone(),
        workspace_root: root.clone(),
        worktree_kind: WorktreeKind::Primary,
    });
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), root.clone());
    git.common_dir.insert(root.clone(), common);
    let prev = s.exit(&git).unwrap();
    assert_eq!(prev.path_base, root);
    assert_eq!(s.path_base, prev.path_base);
}

#[test]
fn exit_rejects_noncanonical_frame_path_as_invalid_output_and_keeps_state() {
    let root = unique_temp_dir("exit_noncanonical_frame");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let noncanonical = nested.join("..");
    let common = root.join(".git");
    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        root.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );
    state.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: noncanonical,
        workspace_root: root.clone(),
        worktree_kind: WorktreeKind::Primary,
    });
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), root.clone());
    git.common_dir.insert(root.clone(), common);
    let before = state.snapshot();

    let result = state.exit(&git);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::GitProbeFailed(crate::domain::types::GitProbeError::InvalidOutput)
        ))
    );
    assert_eq!(state.snapshot(), before);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn exit_rejects_frame_workspace_root_mismatch_as_invalid_output_and_keeps_state() {
    let root = unique_temp_dir("exit_root_mismatch");
    let common = root.join(".git");
    let actual_root = root.join("actual");
    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        root.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );
    state.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: root.clone(),
        workspace_root: root.join("expected"),
        worktree_kind: WorktreeKind::Primary,
    });
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), actual_root.clone());
    git.common_dir.insert(actual_root, common);
    let before = state.snapshot();

    let result = state.exit(&git);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::GitProbeFailed(crate::domain::types::GitProbeError::InvalidOutput)
        ))
    );
    assert_eq!(state.snapshot(), before);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn exit_rejects_frame_worktree_kind_mismatch_as_invalid_output_and_keeps_state() {
    let root = unique_temp_dir("exit_kind_mismatch");
    let common = root.join(".git");
    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        root.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );
    state.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: root.clone(),
        workspace_root: root.clone(),
        worktree_kind: WorktreeKind::Linked,
    });
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), root.clone());
    git.common_dir.insert(root.clone(), common);
    let before = state.snapshot();

    let result = state.exit(&git);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::GitProbeFailed(crate::domain::types::GitProbeError::InvalidOutput)
        ))
    );
    assert_eq!(state.snapshot(), before);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn change_directory_canonicalizes_and_keeps_root() {
    let root = unique_temp_dir("change_directory");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let mut s = WorkspaceState::from_verified(
        ProjectIdentityData::default(),
        root.clone(),
        root.clone(),
        WorktreeKind::NonGit,
        root.join(".worktrees"),
    );
    s.change_directory(
        sub.clone(),
        share::tools_vocab::AuthorizationContext::STANDARD,
    )
    .unwrap();
    assert_eq!(s.path_base, sub.canonicalize().unwrap());
    assert_eq!(s.workspace_root, root);
}

#[test]
fn change_directory_authorized_outside_follows_path_base_and_keeps_root() {
    // AllowAll（决议直贯）：cd 出 workspace root 时 path_base 跟随、
    // workspace_root 保持不变；standard 授权仍必须拒绝。
    let root = unique_temp_dir("cd_authorized_root");
    let outside = unique_temp_dir("cd_authorized_outside");
    let mut s = WorkspaceState::from_verified(
        ProjectIdentityData::default(),
        root.clone(),
        root.clone(),
        WorktreeKind::NonGit,
        root.join(".worktrees"),
    );
    let outside_canonical = outside.canonicalize().unwrap();

    let error = s
        .change_directory(
            outside.clone(),
            share::tools_vocab::AuthorizationContext::STANDARD,
        )
        .unwrap_err();
    assert!(
        error.message().starts_with("路径 "),
        "standard 授权越界 cd 必须被拒绝，got {}",
        error.message()
    );

    s.change_directory(
        outside.clone(),
        share::tools_vocab::AuthorizationContext::ALLOW_ALL,
    )
    .unwrap();
    assert_eq!(s.path_base, outside_canonical);
    assert_eq!(
        s.workspace_root, root,
        "授权越界 cd 不得改动 workspace_root"
    );
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(outside);
}

#[test]
fn snapshot_captures_all_fields() {
    // #894: snapshot MUST 收集 identity + path_base + workspace_root + worktree_kind + stack 全量。
    let mut s = st("/repo");
    s.project_identity = ProjectIdentityData {
        initial_cwd: "/repo".into(),
        git_common_dir: Some("/repo/.git".into()),
    };
    s.path_base = "/repo/sub".into();
    s.workspace_root = "/repo".into();
    s.worktree_kind = WorktreeKind::Primary;
    s.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/repo".into(),
        workspace_root: "/repo".into(),
        worktree_kind: WorktreeKind::Primary,
    });

    let dto = s.snapshot();

    assert_eq!(dto.workspace_id, s.workspace_id());
    assert_eq!(dto.project_identity, s.project_identity);
    assert_eq!(dto.path_base, "/repo/sub");
    assert_eq!(dto.workspace_root, "/repo");
    assert_eq!(dto.worktree_kind, WorktreeKind::Primary);
    assert_eq!(dto.context_stack.len(), 1);
    assert_eq!(dto.context_stack[0].path_base, "/repo");
    assert_eq!(dto.context_stack[0].worktree_kind, WorktreeKind::Primary);
}

/// #894 helper：为 git identity 组装自洽、路径真实存在的合法 DTO。
fn valid_git_dto(root: &Path, path_base: &Path, common: &str) -> PersistedWorkspaceContext {
    let identity = ProjectIdentityData {
        initial_cwd: root.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root.display().to_string()),
        project_identity: identity,
        path_base: path_base.display().to_string(),
        workspace_root: root.display().to_string(),
        worktree_kind: WorktreeKind::Primary,
        context_stack: vec![],
    }
}

fn git_ops_for(root: &Path, common: &str) -> FakeGit {
    let mut git = FakeGit::default();
    git.common_dir
        .insert(root.to_path_buf(), PathBuf::from(common));
    git.toplevel.insert(root.to_path_buf(), root.to_path_buf());
    git
}

#[test]
fn prepare_restore_success_does_not_mutate_live_state() {
    // #894: prepare_restore MUST 在不修改 live state 的前提下完整校验并构造令牌。
    let root = unique_temp_dir("prep_ok_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &sub, common);
    let git = git_ops_for(&root, common);

    let live = st("/repo");
    let before_base = live.path_base.clone();
    let before_root = live.workspace_root.clone();
    let before_identity = live.project_identity.clone();

    let prepared: crate::domain::state::WorkspaceRestoreData =
        WorkspaceState::prepare_restore(&live, &dto, &git).expect("合法 DTO 应构造令牌");

    // live state（不可变借用）必须原样保留。
    assert_eq!(live.path_base, before_base);
    assert_eq!(live.workspace_root, before_root);
    assert_eq!(live.project_identity, before_identity);
    // 令牌暴露已校验 identity。
    assert_eq!(prepared.project_identity(), &dto.project_identity);
    assert!(
        prepared.downgraded_from().is_none(),
        "合法 worktree 不应触发降级"
    );
}

#[test]
fn restored_snapshot_uses_project_fallback_when_subdirectory_becomes_a_file() {
    let root = unique_temp_dir("restore_replaced_base");
    let sub = root.join("gone");
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &sub, common);
    std::fs::write(&sub, b"file").unwrap();
    let mut live = st("/repo");
    let prepared =
        WorkspaceState::prepare_restore(&live, &dto, &git_ops_for(&root, common)).unwrap();
    live.commit_restore(prepared);
    let snapshot = live.snapshot();
    assert_eq!(snapshot.workspace_root, root.to_string_lossy());
    assert_eq!(snapshot.path_base, snapshot.workspace_root);
    assert!(snapshot.context_stack.is_empty());
}

#[test]
fn commit_restore_replaces_state_in_one_shot() {
    // #894: commit_restore MUST 无失败地一次全量替换 state（签名无 Result）。
    let root = unique_temp_dir("commit_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &sub, common);
    let git = git_ops_for(&root, common);

    let live = st("/repo");
    let prepared = WorkspaceState::prepare_restore(&live, &dto, &git).expect("合法 DTO 应构造令牌");

    // 提交进一个与来源不同的 state slot，验证全量替换。
    let mut target = st("/somewhere-else");
    let _: () = target.commit_restore(prepared);

    assert_eq!(target.workspace_root, root);
    assert_eq!(target.path_base, sub);
    assert_eq!(target.project_identity, dto.project_identity);
    assert_eq!(target.worktree_kind, WorktreeKind::Primary);
    assert!(target.stack.is_empty());
}

#[test]
fn prepare_restore_downgrades_when_workspace_root_missing() {
    // worktree 是短期产物：根目录被删除后不再整体失败，而是严格降级到
    // initial_cwd，并按新 root 重派生 workspace_id。
    let root = unique_temp_dir("prep_missing_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    let common = "/repo/.git";
    let mut dto = valid_git_dto(&root, &sub, common);
    let missing_root = root.join("missing_root");
    let missing_root_str = missing_root.display().to_string();
    dto.workspace_root = missing_root_str.clone();
    let git = git_ops_for(&root, common);

    let live = st("/repo");
    let prepared =
        WorkspaceState::prepare_restore(&live, &dto, &git).expect("worktree 缺失应降级恢复");

    assert_eq!(prepared.downgraded_from(), Some(missing_root_str.as_str()));
    let mut target = st("/somewhere-else");
    target.commit_restore(prepared);
    // root/path_base 严格等于 initial_cwd，不做 git top-level 推断。
    assert_eq!(target.workspace_root, root);
    assert_eq!(target.path_base, root);
    assert_eq!(target.worktree_kind, WorktreeKind::Primary);
    assert!(target.stack.is_empty());
    assert_eq!(
        target.workspace_id(),
        WorkspaceId::derive(&dto.project_identity, &root.display().to_string()),
        "降级后 id 必须按新 root 重派生"
    );
}

#[test]
fn prepare_restore_downgrades_when_workspace_root_is_not_git() {
    // worktree 目录仍在但已不是 git 仓库（`git worktree remove` 后的残留目录）
    // 同样降级，而不是报 RepositoryMismatch。
    let root = unique_temp_dir("prep_stale_wt_root");
    let stale = unique_temp_dir("prep_stale_wt_stale");
    let common = "/repo/.git";
    let identity = ProjectIdentityData {
        initial_cwd: root.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    let stale_str = stale.display().to_string();
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &stale_str),
        project_identity: identity,
        path_base: stale_str.clone(),
        workspace_root: stale_str.clone(),
        worktree_kind: WorktreeKind::Linked,
        context_stack: vec![],
    };
    let mut git = git_ops_for(&root, common);
    git.non_git.insert(stale);

    let live = st("/repo");
    let prepared =
        WorkspaceState::prepare_restore(&live, &dto, &git).expect("非 git 的 worktree 根应降级");

    assert_eq!(prepared.downgraded_from(), Some(stale_str.as_str()));
    let mut target = st("/somewhere-else");
    target.commit_restore(prepared);
    assert_eq!(target.workspace_root, root);
    assert_eq!(target.path_base, root);
    assert_eq!(target.worktree_kind, WorktreeKind::Primary);
    assert!(target.stack.is_empty());
}

#[test]
fn prepare_restore_rejects_when_initial_cwd_missing() {
    // initial_cwd 是唯一降级目标：它不存在说明项目已被移除，报错退出。
    let root = unique_temp_dir("prep_init_missing");
    let missing = root.join("gone");
    let common = "/repo/.git";
    let identity = ProjectIdentityData {
        initial_cwd: missing.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root.display().to_string()),
        project_identity: identity,
        path_base: root.display().to_string(),
        workspace_root: root.display().to_string(),
        worktree_kind: WorktreeKind::Primary,
        context_stack: vec![],
    };
    let git = git_ops_for(&root, common);

    let live = st("/repo");
    let result = WorkspaceState::prepare_restore(&live, &dto, &git);

    assert!(
        matches!(
            result,
            Err(crate::domain::types::WorkspaceRestoreError::ProjectRootMissing { .. })
        ),
        "expected ProjectRootMissing, got {result:?}"
    );
    assert_eq!(live.workspace_root, PathBuf::from("/repo"));
}

#[test]
fn restore_falls_back_to_workspace_root_when_linked_path_base_outside_root() {
    // #2177: Linked + 非空栈的 path_base 越界同样回退，不再 fail-closed。
    // 根因：AllowAll 下 bash cd 出工作区会把 path_base 持久化成越界路径，而旧实现
    // 只对 Primary + 空栈放开回退，导致 resume 在 bootstrap 阶段失败、用户无法进入
    // 会话执行显式 exit 协议（永久死锁）。
    let top = unique_temp_dir("fallback_linked_top");
    let frame = unique_temp_dir("fallback_linked_frame");
    let outside = unique_temp_dir("fallback_linked_outside");
    let common = "/repo/.git";
    let identity = ProjectIdentityData {
        initial_cwd: top.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &top.display().to_string()),
        project_identity: identity,
        path_base: outside.display().to_string(),
        workspace_root: top.display().to_string(),
        worktree_kind: WorktreeKind::Linked,
        context_stack: vec![share::session_types::PersistedWorkspaceFrame {
            path_base: frame.display().to_string(),
            workspace_root: frame.display().to_string(),
            worktree_kind: WorktreeKind::Primary,
        }],
    };
    let mut git = FakeGit::default();
    git.toplevel.insert(top.clone(), top.clone());
    git.common_dir.insert(top.clone(), PathBuf::from(common));
    git.toplevel.insert(frame.clone(), frame.clone());
    git.common_dir.insert(frame.clone(), PathBuf::from(common));
    git.worktrees.insert(top.clone());

    let mut live = st("/repo");
    let prepared = WorkspaceState::prepare_restore(&live, &dto, &git)
        .expect("Linked 会话越界 path_base 必须回退 workspace_root 而非拒绝恢复");
    live.commit_restore(prepared);
    assert_eq!(live.path_base, top);
    assert_eq!(live.workspace_root, top);
    // 会话数据不在 workspace 里，回退不改变 step/摘要任何持久化内容。
    let _ = std::fs::remove_dir_all(outside);
}

#[test]
fn restore_falls_back_to_frame_root_when_stack_path_base_outside_frame_root() {
    // #2177: 栈帧 path_base 同样是 cwd 语义，越界时回退到帧 workspace_root，
    // 而不是让一个已失效的历史 cwd 卡死整个 resume。
    let top = unique_temp_dir("fallback_frame_top");
    let frame = unique_temp_dir("fallback_frame_primary");
    let outside = unique_temp_dir("fallback_frame_outside");
    let common = "/repo/.git";
    let identity = ProjectIdentityData {
        initial_cwd: top.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &top.display().to_string()),
        project_identity: identity,
        path_base: top.display().to_string(),
        workspace_root: top.display().to_string(),
        worktree_kind: WorktreeKind::Linked,
        context_stack: vec![share::session_types::PersistedWorkspaceFrame {
            path_base: outside.display().to_string(),
            workspace_root: frame.display().to_string(),
            worktree_kind: WorktreeKind::Primary,
        }],
    };
    let mut git = FakeGit::default();
    git.toplevel.insert(top.clone(), top.clone());
    git.common_dir.insert(top.clone(), PathBuf::from(common));
    git.toplevel.insert(frame.clone(), frame.clone());
    git.common_dir.insert(frame.clone(), PathBuf::from(common));
    git.worktrees.insert(top.clone());

    let mut live = st("/repo");
    let prepared = WorkspaceState::prepare_restore(&live, &dto, &git)
        .expect("帧 path_base 越界必须回退帧 workspace_root 而非拒绝恢复");
    live.commit_restore(prepared);
    let snapshot = live.snapshot();
    assert_eq!(snapshot.context_stack.len(), 1);
    assert_eq!(
        snapshot.context_stack[0].path_base,
        frame.display().to_string()
    );
    assert_eq!(
        snapshot.context_stack[0].workspace_root,
        frame.display().to_string()
    );
    let _ = std::fs::remove_dir_all(outside);
}

#[test]
fn restore_falls_back_to_workspace_root_when_primary_path_base_outside_root() {
    // AllowAll 下 bash cd 出工作区的 path_base 被持久化后越界（2026-10-28 拍板）：
    // 普通会话（Primary、空栈）回退 workspace_root，而不是 fail-closed 整个 resume。
    let root = unique_temp_dir("fallback_outside");
    let outside = unique_temp_dir("fallback_outside_target"); // 真实存在但不在 root 内
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &outside, common);
    let git = git_ops_for(&root, common);

    let mut live = st("/repo");
    let prepared: crate::domain::state::WorkspaceRestoreData =
        WorkspaceState::prepare_restore(&live, &dto, &git)
            .expect("越界 path_base 必须回退 workspace_root 而非拒绝恢复");
    live.commit_restore(prepared);
    assert_eq!(live.path_base, root.canonicalize().unwrap());
    assert_eq!(live.workspace_root, root.canonicalize().unwrap());
    let _ = std::fs::remove_dir_all(outside);
}

#[test]
fn prepare_restore_workspace_id_mismatch_keeps_live_state() {
    // #894: workspace_id 与 identity/root 不一致 -> WorkspaceIdMismatch，live state 不变。
    let root = unique_temp_dir("prep_wsid_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    let common = "/repo/.git";
    let mut dto = valid_git_dto(&root, &sub, common);
    dto.workspace_id = WorkspaceId::from("ws-deadbeefdeadbeef"); // 伪造，不匹配派生值
    let git = git_ops_for(&root, common);

    let live = st("/repo");
    let before = live.project_identity.clone();
    let result = WorkspaceState::prepare_restore(&live, &dto, &git);

    assert!(
        matches!(
            result,
            Err(crate::domain::types::WorkspaceRestoreError::WorkspaceIdMismatch)
        ),
        "expected WorkspaceIdMismatch, got {result:?}"
    );
    assert_eq!(live.project_identity, before);
}

#[cfg(unix)]
#[test]
fn prepare_restore_accepts_legacy_id_from_symlinked_workspace_root() {
    // 会话目录被外部改名并留下同名 symlink：旧快照的 workspace_id 按别名
    // 字符串派生，恢复 MUST 按 canonical 真实位置接受，并在下一次快照迁移。
    let target = unique_temp_dir("symlink_restore_target");
    let link_parent = unique_temp_dir("symlink_restore_link_parent");
    let link = link_parent.join("alias");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let sub = target.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let common = "/repo/.git";
    let identity = ProjectIdentityData {
        initial_cwd: target.display().to_string(),
        git_common_dir: Some(common.to_string()),
    };
    let dto = PersistedWorkspaceContext {
        // 旧写入侧未归一，按 symlink 别名字符串派生。
        workspace_id: WorkspaceId::derive(&identity, &link.display().to_string()),
        project_identity: identity.clone(),
        path_base: sub.display().to_string(),
        workspace_root: link.display().to_string(),
        worktree_kind: WorktreeKind::Primary,
        context_stack: vec![],
    };
    let git = git_ops_for(&target, common);

    let mut live = st("/repo");
    let prepared = WorkspaceState::prepare_restore(&live, &dto, &git)
        .expect("symlink 别名的历史快照必须可恢复");
    live.commit_restore(prepared);
    assert_eq!(live.workspace_root, target);

    let snapshot = live.snapshot();
    assert_eq!(snapshot.workspace_root, target.display().to_string());
    assert_eq!(
        snapshot.workspace_id,
        WorkspaceId::derive(&identity, &target.display().to_string())
    );
    assert_eq!(snapshot.path_base, sub.display().to_string());

    let _ = std::fs::remove_dir_all(&link_parent);
    let _ = std::fs::remove_dir_all(&target);
}

#[cfg(unix)]
#[test]
fn snapshot_normalizes_symlinked_workspace_root() {
    // 写入侧 MUST 与恢复侧同源归一：否则别名 root 派生出的 id 与恢复期分叉。
    let target = unique_temp_dir("symlink_snapshot_target");
    let link_parent = unique_temp_dir("symlink_snapshot_link_parent");
    let link = link_parent.join("alias");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: target.display().to_string(),
            git_common_dir: Some("/repo/.git".to_string()),
        },
        link.clone(),
        link.clone(),
        WorktreeKind::Primary,
        link_parent.join(".worktrees"),
    );

    let snapshot = state.snapshot();
    assert_eq!(snapshot.workspace_root, target.display().to_string());
    assert_eq!(snapshot.path_base, target.display().to_string());
    assert_eq!(
        snapshot.workspace_id,
        WorkspaceId::derive(&snapshot.project_identity, &target.display().to_string())
    );

    let _ = std::fs::remove_dir_all(&link_parent);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn prepare_restore_repo_mismatch_keeps_live_state() {
    // #894: root 实际归属另一 git common dir -> RepositoryMismatch，live state 不变。
    let root = unique_temp_dir("prep_repo_root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    // identity 声称 /repo/.git，但实际 probe 返回 /other/.git。
    let dto = valid_git_dto(&root, &sub, "/repo/.git");
    let git = git_ops_for(&root, "/other/.git");

    let live = st("/repo");
    let before = live.workspace_root.clone();
    let result = WorkspaceState::prepare_restore(&live, &dto, &git);

    assert!(
        matches!(
            result,
            Err(crate::domain::types::WorkspaceRestoreError::RepositoryMismatch)
        ),
        "expected RepositoryMismatch, got {result:?}"
    );
    assert_eq!(live.workspace_root, before);
}

#[test]
fn prepare_restore_non_git_with_stack_is_invalid_stack_shape() {
    // #894: NonGit identity 下 stack MUST 为空；非空 -> InvalidStackShape，live state 不变。
    let root = unique_temp_dir("prep_nongit_stack_root");
    let identity = ProjectIdentityData {
        initial_cwd: root.display().to_string(),
        git_common_dir: None,
    };
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root.display().to_string()),
        project_identity: identity,
        path_base: root.display().to_string(),
        workspace_root: root.display().to_string(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![PersistedWorkspaceFrame {
            path_base: root.display().to_string(),
            workspace_root: root.display().to_string(),
            worktree_kind: WorktreeKind::NonGit,
        }],
    };
    let mut git = FakeGit::default();
    git.non_git.insert(root.clone());

    let live = st("/repo");
    let before = live.stack.clone();
    let result = WorkspaceState::prepare_restore(&live, &dto, &git);

    assert!(
        matches!(
            result,
            Err(crate::domain::types::WorkspaceRestoreError::InvalidStackShape)
        ),
        "expected InvalidStackShape, got {result:?}"
    );
    assert_eq!(live.stack, before);
}

#[test]
fn prepare_restore_non_git_disguise_over_real_git_keeps_live_state() {
    // #894: identity 声称 NonGit 但实际 probe 为 Git -> 结构化 mismatch，NEVER 以伪 NonGit 恢复。
    let root = unique_temp_dir("prep_nongit_disguise_root");
    let identity = ProjectIdentityData {
        initial_cwd: root.display().to_string(),
        git_common_dir: None,
    };
    let dto = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root.display().to_string()),
        project_identity: identity,
        path_base: root.display().to_string(),
        workspace_root: root.display().to_string(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    };
    // FakeGit 对 root 返回 Git（未加入 non_git），暴露伪装。
    let git = git_ops_for(&root, "/repo/.git");

    let live = st("/repo");
    let before = live.project_identity.clone();
    let result = WorkspaceState::prepare_restore(&live, &dto, &git);

    assert!(
        matches!(
            result,
            Err(crate::domain::types::WorkspaceRestoreError::RepositoryMismatch)
                | Err(crate::domain::types::WorkspaceRestoreError::InvalidProjectIdentity)
        ),
        "expected structured NonGit-disguise mismatch, got {result:?}"
    );
    assert_eq!(live.project_identity, before);
}

#[test]
fn enter_with_stale_stack_clears_only_after_negative_probe() {
    let target = unique_temp_dir("stale_stack_target");
    let mut git = FakeGit::default();
    git.toplevel
        .insert(target.clone(), PathBuf::from("/repo/wt"));
    git.common_dir
        .insert(PathBuf::from("/repo"), PathBuf::from("/repo/.git"));
    git.common_dir
        .insert(PathBuf::from("/repo/wt"), PathBuf::from("/repo/.git"));
    git.worktrees.insert(target.clone());
    let mut state = st("/repo");
    state.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/stale".into(),
        workspace_root: "/stale".into(),
        worktree_kind: WorktreeKind::Primary,
    });

    state.enter(&git, Some(target), None, None).unwrap();

    assert_eq!(state.stack.len(), 1, "残栈清理后只压入当前 frame");
    assert_eq!(state.stack[0].workspace_root, PathBuf::from("/repo"));
}

#[test]
fn enter_when_stale_stack_probe_fails_keeps_state_unchanged() {
    let git = FakeGit {
        worktree_probe_error: Some("probe failed".into()),
        ..FakeGit::default()
    };
    let mut state = st("/repo");
    let frame = WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/stale".into(),
        workspace_root: "/stale".into(),
        worktree_kind: WorktreeKind::Primary,
    };
    state.stack.push(frame.clone());

    let result = state.enter(&git, Some("/target".into()), None, None);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::GitOperationFailed(
                crate::domain::types::GitOperationError::CommandFailed { exit_code: None }
            )
        ))
    );
    assert_eq!(state.path_base, PathBuf::from("/repo"));
    assert_eq!(state.workspace_root, PathBuf::from("/repo"));
    assert_eq!(state.stack, vec![frame]);
}

#[test]
fn enter_with_stale_stack_and_missing_target_keeps_full_state_unchanged() {
    let git = FakeGit::default();
    let mut state = st("/repo");
    state.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/stale".into(),
        workspace_root: "/stale".into(),
        worktree_kind: WorktreeKind::Primary,
    });
    let before = state.snapshot();

    let result = state.enter(&git, None, None, None);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::MissingPathAndBranch
        ))
    );
    assert_eq!(state.snapshot(), before);
}

#[test]
fn enter_rejects_nested_when_in_worktree() {
    let mut git = FakeGit::default();
    git.worktrees.insert(PathBuf::from("/repo")); // 当前 path_base 在 worktree 中
    let mut s = st("/repo");
    s.stack.push(WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/prev".into(),
        workspace_root: "/prev".into(),
        worktree_kind: WorktreeKind::Primary,
    });
    let enter_error = s
        .enter(&git, Some("/other".into()), None, None)
        .unwrap_err();
    assert!(
        enter_error.message().contains("已在 worktree 中")
            && enter_error.message().contains("/repo"),
        "unexpected: {}",
        enter_error.message()
    );
}

#[test]
fn validate_in_repo_reports_invalid_probe_instead_of_repo_mismatch_for_non_git_target() {
    let target = unique_temp_dir("non_git_target");
    let mut git = FakeGit::default();
    git.toplevel.insert(target.clone(), target.clone());
    git.non_git.insert(target.clone());
    let state = st("/repo");

    let result = validate_in_repo(&state, &git, &target);

    assert_eq!(
        result,
        Err(WorkspaceError::GitProbeFailed(
            crate::domain::types::GitProbeError::InvalidOutput
        ))
    );
    let _ = std::fs::remove_dir_all(target);
}

#[test]
fn enter_missing_path_and_branch_errors() {
    let git = FakeGit::default();
    let mut s = st("/repo");
    assert_eq!(
        s.enter(&git, None, None, None),
        Err(share::error::DomainError::from(
            WorkspaceError::MissingPathAndBranch
        ))
    );
}

#[test]
fn resolve_worktree_path_treats_empty_path_as_missing() {
    let state = st("/repo");

    let resolved =
        resolve_worktree_path(&state, Some(PathBuf::new()), Some("feature/path contract")).unwrap();

    assert_eq!(
        resolved,
        PathBuf::from("/repo/.worktrees/repo/feature-path-contract")
    );
}

#[test]
fn resolve_worktree_path_derives_from_injected_worktrees_root_with_repo_segment() {
    let state = st_with_worktrees_root("/work/aemeath", "/wt/root");

    let resolved = resolve_worktree_path(&state, None, Some("feature/parser fix")).unwrap();

    assert_eq!(
        resolved,
        PathBuf::from("/wt/root/aemeath/feature-parser-fix")
    );
}

#[test]
fn resolve_worktree_path_sanitizes_repo_segment_of_workspace_root() {
    let state = st_with_worktrees_root("/work/my repo!", "/wt/root");

    let resolved = resolve_worktree_path(&state, None, Some("feature/x")).unwrap();

    assert_eq!(resolved, PathBuf::from("/wt/root/my-repo/feature-x"));
}

#[test]
fn resolve_worktree_path_falls_back_to_workspace_segment_when_root_has_no_name() {
    let state = st_with_worktrees_root("/", "/wt/root");

    let resolved = resolve_worktree_path(&state, None, Some("feature/x")).unwrap();

    assert_eq!(resolved, PathBuf::from("/wt/root/workspace/feature-x"));
}

#[test]
fn resolve_worktree_path_keeps_explicit_relative_path_semantics() {
    let state = st_with_worktrees_root("/repo", "/wt/root");

    let resolved = resolve_worktree_path(&state, Some(PathBuf::from("wt/feat")), None).unwrap();

    assert_eq!(resolved, PathBuf::from("/repo/wt/feat"));
}

#[test]
fn resolve_worktree_base_defaults_for_missing_or_blank_values() {
    assert_eq!(resolve_worktree_base(None), DEFAULT_WORKTREE_BASE);
    assert_eq!(resolve_worktree_base(Some("")), DEFAULT_WORKTREE_BASE);
    assert_eq!(resolve_worktree_base(Some(" \t\n ")), DEFAULT_WORKTREE_BASE);
}

#[test]
fn resolve_worktree_base_preserves_explicit_value() {
    assert_eq!(resolve_worktree_base(Some(" release/v2 ")), " release/v2 ");
}

#[test]
fn enter_with_empty_path_derives_target_and_forwards_default_base() {
    let root = unique_temp_dir("enter_empty_path");
    let repo_dir = root.file_name().unwrap().to_string_lossy().to_string();
    let expected_target = root
        .join(".worktrees")
        .join(&repo_dir)
        .join("feature-empty-path");
    let mut state = WorkspaceState::new(root.clone());
    let git = FakeGit::default();

    state
        .enter(
            &git,
            Some(PathBuf::new()),
            Some("feature/empty path".into()),
            None,
        )
        .unwrap();

    assert_eq!(state.path_base, expected_target);
    assert_eq!(
        git.added.lock().unwrap().as_slice(),
        &[WorktreeAddCall {
            repo_root: root.clone(),
            path: expected_target.clone(),
            branch: "feature/empty path".into(),
            base: DEFAULT_WORKTREE_BASE.into(),
        }]
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn enter_with_blank_base_forwards_default_base() {
    for (case, base) in [("empty", ""), ("whitespace", " \t\n ")] {
        let root = unique_temp_dir(&format!("enter_blank_base_{case}"));
        let repo_dir = root.file_name().unwrap().to_string_lossy().to_string();
        let expected_target = root
            .join(".worktrees")
            .join(&repo_dir)
            .join(format!("feature-{case}"));
        let mut state = WorkspaceState::new(root.clone());
        let git = FakeGit::default();

        state
            .enter(
                &git,
                None,
                Some(format!("feature/{case}")),
                Some(base.into()),
            )
            .unwrap();

        assert_eq!(
            git.added.lock().unwrap().as_slice(),
            &[WorktreeAddCall {
                repo_root: root.clone(),
                path: expected_target,
                branch: format!("feature/{case}"),
                base: DEFAULT_WORKTREE_BASE.into(),
            }]
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn enter_with_explicit_base_forwards_value_unchanged() {
    let root = unique_temp_dir("enter_explicit_base");
    let repo_dir = root.file_name().unwrap().to_string_lossy().to_string();
    let expected_target = root
        .join(".worktrees")
        .join(&repo_dir)
        .join("feature-explicit");
    let mut state = WorkspaceState::new(root.clone());
    let git = FakeGit::default();

    state
        .enter(
            &git,
            None,
            Some("feature/explicit".into()),
            Some(" release/v2 ".into()),
        )
        .unwrap();

    assert_eq!(
        git.added.lock().unwrap().as_slice(),
        &[WorktreeAddCall {
            repo_root: root.clone(),
            path: expected_target,
            branch: "feature/explicit".into(),
            base: " release/v2 ".into(),
        }]
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn enter_rejects_primary_target_as_not_linked_and_keeps_state_unchanged() {
    let target = unique_temp_dir("primary_target");
    let common = PathBuf::from("/repo/.git");
    let mut git = FakeGit::default();
    git.toplevel.insert(target.clone(), target.clone());
    git.common_dir.insert(target.clone(), common);

    let mut state = st("/repo");
    let before = state.snapshot();

    let result = state.enter(&git, Some(target.clone()), None, None);

    assert_eq!(
        result,
        Err(share::error::DomainError::from(
            WorkspaceError::NotLinkedWorktree {
                path: target.clone()
            }
        ))
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        format!(
            "路径 {} 是当前仓库的 primary checkout，不是 linked worktree",
            target.display()
        )
    );
    assert_eq!(state.snapshot(), before);
    let _ = std::fs::remove_dir_all(target);
}

#[test]
fn enter_existing_linked_worktree_ignores_invalid_base_without_git_add() {
    let root = unique_temp_dir("existing_linked_ignores_base");
    let target = root.join("linked");
    std::fs::create_dir_all(&target).unwrap();
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(target.clone(), target.clone());
    git.common_dir.insert(target.clone(), common);
    git.worktrees.insert(target.clone());
    let mut state = WorkspaceState::new(root.clone());

    let frame = state
        .enter(
            &git,
            Some(target.clone()),
            None,
            Some("definitely-invalid-base".into()),
        )
        .unwrap();

    assert!(git.added.lock().unwrap().is_empty());
    assert_eq!(frame.path_base, root);
    assert_eq!(state.path_base, target);
    assert_eq!(state.workspace_root, target);
    assert_eq!(state.worktree_kind, WorktreeKind::Linked);
    assert_eq!(state.stack, vec![frame]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn enter_happy_path_pushes_frame_and_swaps_cwd() {
    use std::time::{SystemTime, UNIX_EPOCH};

    // Create a unique real temp dir so canonicalize() succeeds.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let tmp = std::env::temp_dir().join(format!("aemeath_test_{}", nanos));
    std::fs::create_dir_all(&tmp).unwrap();
    let canonical_tmp = tmp.canonicalize().unwrap();

    // The worktree root that FakeGit reports for the temp dir.
    let worktree_root = PathBuf::from("/repo/wt");
    // A shared common dir value (same for both initial cwd and worktree root → same repo).
    let common = PathBuf::from("/repo/.git");

    let mut git = FakeGit::default();
    // show_toplevel: called once inside enter (for canonical_tmp).
    // change_directory does not call show_toplevel.
    git.toplevel
        .insert(canonical_tmp.clone(), worktree_root.clone());
    // git_common_dir: checked for workspace_root ("/repo") and worktree_root.
    git.common_dir
        .insert(PathBuf::from("/repo"), common.clone());
    git.common_dir.insert(worktree_root.clone(), common.clone());
    git.worktrees.insert(canonical_tmp.clone());

    let mut s = st("/repo");
    let saved_path_base = s.path_base.clone();
    let saved_workspace_root = s.workspace_root.clone();

    // Pass the temp dir as an absolute path → resolve_worktree_path returns it directly,
    // target.exists() is true → worktree_add is NOT called.
    let frame = s
        .enter(&git, Some(canonical_tmp.clone()), None, None)
        .unwrap();

    // Returned frame holds the PRE-change state.
    assert_eq!(frame.path_base, saved_path_base);
    assert_eq!(frame.workspace_root, saved_workspace_root);

    // Stack has exactly one entry (the saved frame).
    assert_eq!(s.stack.len(), 1);

    // State updated to the worktree.
    assert_eq!(s.path_base, canonical_tmp);
    assert_eq!(s.workspace_root, worktree_root);

    // worktree_add was NOT invoked.
    assert!(git.added.lock().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---- #894: ProjectIdentityData / WorkspaceId / WorktreeKind + NonGit identity ----

use share::session_types::{ProjectIdentityData, WorktreeKind};

/// #894: `WorkspaceData` 必须携带上一层已验证的 `worktree_kind`（INV-7）。
#[test]
fn frame_carries_worktree_kind() {
    let frame = WorkspaceData {
        id: WorkspaceId::new("test-frame"),
        path_base: "/repo".into(),
        workspace_root: "/repo".into(),
        worktree_kind: WorktreeKind::Primary,
    };
    assert_eq!(frame.worktree_kind, WorktreeKind::Primary);
}

/// #894: `WorkspaceState` 必须暴露完整 `project_identity` 与已验证 `worktree_kind`。
#[test]
fn state_exposes_project_identity_and_worktree_kind() {
    let s = st("/repo");
    let _identity: &ProjectIdentityData = &s.project_identity;
    let _kind: WorktreeKind = s.worktree_kind;
}

/// #894: NonGit identity 下 `enter` 必须返回 `UnsupportedForNonGit`，
/// 禁止 worktree transition（INV-3），且不触发任何 git 操作。
#[test]
fn enter_rejects_non_git_identity() {
    let git = FakeGit::default();
    let mut s = st("/repo");
    s.worktree_kind = WorktreeKind::NonGit;
    assert_eq!(
        s.enter(&git, Some("/repo/wt".into()), None, None),
        Err(share::error::DomainError::from(
            WorkspaceError::UnsupportedForNonGit
        ))
    );
    assert!(git.added.lock().unwrap().is_empty());
}

/// #894: git `enter` 必须把 `worktree_kind` 升级为 `Linked`，
/// 并把上一层分类压入栈帧（INV-5 / INV-7）。
#[test]
fn enter_promotes_worktree_kind_to_linked_and_captures_previous() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let tmp = std::env::temp_dir().join(format!("aemeath_894_kind_{}", nanos));
    std::fs::create_dir_all(&tmp).unwrap();
    let canonical_tmp = tmp.canonicalize().unwrap();

    let worktree_root = PathBuf::from("/repo/wt");
    let common = PathBuf::from("/repo/.git");
    let mut git = FakeGit::default();
    git.toplevel
        .insert(canonical_tmp.clone(), worktree_root.clone());
    git.common_dir
        .insert(PathBuf::from("/repo"), common.clone());
    git.common_dir.insert(worktree_root.clone(), common.clone());
    git.worktrees.insert(canonical_tmp.clone());

    let mut s = st("/repo");
    s.worktree_kind = WorktreeKind::Primary;

    let frame = s
        .enter(&git, Some(canonical_tmp.clone()), None, None)
        .unwrap();

    assert_eq!(
        frame.worktree_kind,
        WorktreeKind::Primary,
        "压栈帧必须保留上一层已验证分类"
    );
    assert_eq!(
        s.worktree_kind,
        WorktreeKind::Linked,
        "进入 worktree 后当前分类必须升级为 Linked"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// 顶层 Linked + cwd 越界漂移回主仓后 `enter`：帧必须归一化为 cwd 实际
/// 所在的同仓 Primary toplevel，NEVER 压入 root 与 cwd 脱节、kind=Linked
/// 的混合帧（该形状 restore 必拒 InvalidStackShape，会话将永久无法 resume）。
/// 端到端断言：`enter` 产出的 snapshot 必须能通过 `prepare_restore`。
#[test]
fn enter_from_linked_with_drifted_cwd_normalizes_frame_to_primary_toplevel() {
    let root = unique_temp_dir("enter_drift_root");
    let wt_a = unique_temp_dir("enter_drift_wt_a");
    let target = unique_temp_dir("enter_drift_target");
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), root.clone());
    git.common_dir.insert(root.clone(), common.clone());
    git.toplevel.insert(wt_a.clone(), wt_a.clone());
    git.common_dir.insert(wt_a.clone(), common.clone());
    git.worktrees.insert(wt_a.clone());
    git.toplevel.insert(target.clone(), target.clone());
    git.common_dir.insert(target.clone(), common.clone());
    git.worktrees.insert(target.clone());

    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        wt_a.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );

    state.enter(&git, Some(target.clone()), None, None).unwrap();

    assert_eq!(state.stack.len(), 1, "漂移场景归一化后只压入一帧");
    assert_eq!(state.stack[0].worktree_kind, WorktreeKind::Primary);
    assert_eq!(state.stack[0].workspace_root, root);
    assert_eq!(state.stack[0].path_base, root);

    let dto = state.snapshot();
    let live = st("/repo");
    let prepared = WorkspaceState::prepare_restore(&live, &dto, &git);
    assert!(
        prepared.is_ok(),
        "enter 产物必须可 resume：{prepared:?}（dto: {dto:?}）"
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt_a);
    let _ = std::fs::remove_dir_all(&target);
}

/// 漂移场景栈为空时同样必须归一化：旧实现栈空不走清栈分支，直接压
/// kind=Linked 的混合帧，一样产出 restore 必拒形状。
#[test]
fn enter_from_linked_with_empty_stack_and_drifted_cwd_also_normalizes() {
    let root = unique_temp_dir("enter_drift_empty_root");
    let wt_a = unique_temp_dir("enter_drift_empty_wt");
    let target = unique_temp_dir("enter_drift_empty_target");
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(root.clone(), root.clone());
    git.common_dir.insert(root.clone(), common.clone());
    git.toplevel.insert(wt_a.clone(), wt_a.clone());
    git.common_dir.insert(wt_a.clone(), common.clone());
    git.worktrees.insert(wt_a.clone());
    git.toplevel.insert(target.clone(), target.clone());
    git.common_dir.insert(target.clone(), common.clone());
    git.worktrees.insert(target.clone());

    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        wt_a.clone(),
        root.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );
    assert!(state.stack.is_empty());

    state.enter(&git, Some(target.clone()), None, None).unwrap();

    assert_eq!(state.stack.len(), 1);
    assert_eq!(state.stack[0].worktree_kind, WorktreeKind::Primary);
    assert_eq!(state.stack[0].workspace_root, root);

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt_a);
    let _ = std::fs::remove_dir_all(&target);
}

/// 顶层 Linked + cwd 仍在当前 worktree 内 → Linked→Linked 嵌套拒绝（保持原语义）。
#[test]
fn enter_from_linked_with_cwd_inside_current_worktree_still_rejects_nested() {
    let root = unique_temp_dir("enter_nested_inside_root");
    let wt_a = unique_temp_dir("enter_nested_inside_wt");
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(wt_a.clone(), wt_a.clone());
    git.common_dir.insert(wt_a.clone(), common.clone());
    git.worktrees.insert(wt_a.clone());

    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        wt_a.clone(),
        wt_a.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );

    let error = state
        .enter(&git, Some(root.join("wt-b")), None, None)
        .unwrap_err();
    assert!(
        error.message().contains("已在 worktree 中"),
        "unexpected: {}",
        error.message()
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt_a);
}

/// 顶层 Linked + cwd 漂到同仓的另一个 linked worktree → 同属嵌套，拒绝。
#[test]
fn enter_from_linked_with_cwd_in_sibling_worktree_rejects_nested() {
    let root = unique_temp_dir("enter_sibling_root");
    let wt_a = unique_temp_dir("enter_sibling_wt_a");
    let wt_c = unique_temp_dir("enter_sibling_wt_c");
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(wt_c.clone(), wt_c.clone());
    git.common_dir.insert(wt_c.clone(), common.clone());
    git.worktrees.insert(wt_c.clone());

    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        wt_a.clone(),
        wt_c.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );

    let error = state
        .enter(&git, Some(root.join("wt-b")), None, None)
        .unwrap_err();
    assert!(
        error.message().contains("已在 worktree 中"),
        "unexpected: {}",
        error.message()
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt_a);
    let _ = std::fs::remove_dir_all(&wt_c);
}

/// 顶层 Linked + cwd 漂到无关仓库 → RepoMismatch，不允许从脱节位置 enter。
#[test]
fn enter_from_linked_with_cwd_in_foreign_repo_reports_repo_mismatch() {
    let root = unique_temp_dir("enter_foreign_root");
    let wt_a = unique_temp_dir("enter_foreign_wt_a");
    let foreign = unique_temp_dir("enter_foreign_dir");
    let common = root.join(".git");
    let mut git = FakeGit::default();
    git.toplevel.insert(foreign.clone(), foreign.clone());
    git.common_dir.insert(foreign.clone(), foreign.join(".git"));

    let mut state = WorkspaceState::from_verified(
        ProjectIdentityData {
            initial_cwd: root.display().to_string(),
            git_common_dir: Some(common.display().to_string()),
        },
        wt_a.clone(),
        foreign.clone(),
        WorktreeKind::Linked,
        root.join(".worktrees"),
    );

    let result = state.enter(&git, Some(root.join("wt-b")), None, None);
    assert!(
        matches!(
            &result,
            Err(error) if error.message().contains("仓库") || error.message().contains("mismatch")
                || error.message().contains("不匹配")
        ),
        "expected repo mismatch, got: {:?}",
        result.map(|_: WorkspaceData| ()).err()
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt_a);
    let _ = std::fs::remove_dir_all(&foreign);
}

#[test]
fn restore_falls_back_to_workspace_root_when_primary_path_base_turns_foreign_repo() {
    // 普通会话（Primary、空栈）的 path_base 目录被外部替换为嵌套仓库：
    // 身份校验（initial_cwd / workspace_root）通过后，cwd 语义的位置回退
    // workspace_root，而不是让整个 resume fail-closed。
    let root = unique_temp_dir("fallback_foreign");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &sub, common);
    let mut git = git_ops_for(&root, common);
    // sub 现在是独立嵌套仓库：自身 top-level + foreign common dir。
    git.toplevel.insert(sub.clone(), sub.clone());
    git.common_dir
        .insert(sub.clone(), PathBuf::from("/foreign/.git"));

    let mut live = st("/repo");
    let prepared: crate::domain::state::WorkspaceRestoreData =
        WorkspaceState::prepare_restore(&live, &dto, &git)
            .expect("path_base 沦为嵌套仓库时必须回退 workspace_root");
    live.commit_restore(prepared);
    assert_eq!(live.path_base, root.canonicalize().unwrap());
    assert_eq!(live.workspace_root, root.canonicalize().unwrap());
}

#[test]
fn restore_falls_back_to_workspace_root_when_primary_path_base_probe_fails() {
    // path_base 目录被删除：探测直接失败（模拟 spawn cwd 不存在）。
    let root = unique_temp_dir("fallback_probe_fail");
    let missing = root.join("deleted-sub");
    let common = "/repo/.git";
    let dto = valid_git_dto(&root, &missing, common);
    let mut git = git_ops_for(&root, common);
    git.probe_failures
        .insert(missing.canonicalize().unwrap_or(missing.clone()));

    let mut live = st("/repo");
    let prepared: crate::domain::state::WorkspaceRestoreData =
        WorkspaceState::prepare_restore(&live, &dto, &git)
            .expect("path_base 探测失败时必须回退 workspace_root");
    live.commit_restore(prepared);
    assert_eq!(live.path_base, root.canonicalize().unwrap());
}

#[test]
fn restore_downgrades_with_nonempty_stack_when_workspace_root_is_foreign() {
    // worktree 根已不可用（此处被另一仓库占用）：降级到 initial_cwd 并丢弃
    // worktree 上下文栈。worktree 属短期产物，其消失不应把会话永久锁死；
    // 是否重建 worktree 由恢复后的模型判断。
    let root = unique_temp_dir("fallback_stack");
    let wt = root.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    let wt = wt.canonicalize().unwrap();
    let common = "/repo/.git";
    let mut dto = valid_git_dto(&root, &wt, common);
    dto.workspace_root = wt.display().to_string();
    dto.worktree_kind = WorktreeKind::Linked;
    dto.workspace_id = WorkspaceId::derive(&dto.project_identity, &wt.display().to_string());
    dto.context_stack = vec![share::session_types::PersistedWorkspaceFrame {
        workspace_root: root.display().to_string(),
        path_base: root.display().to_string(),
        worktree_kind: WorktreeKind::Primary,
    }];
    let mut git = git_ops_for(&root, common);
    git.toplevel.insert(wt.clone(), wt.clone());
    git.common_dir
        .insert(wt.clone(), PathBuf::from("/foreign/.git"));
    git.worktrees.insert(wt.clone());

    let mut live = st("/repo");
    let prepared =
        WorkspaceState::prepare_restore(&live, &dto, &git).expect("worktree 失效应降级恢复");
    assert_eq!(
        prepared.downgraded_from(),
        Some(wt.display().to_string().as_str())
    );
    live.commit_restore(prepared);
    assert_eq!(live.workspace_root, root);
    assert_eq!(live.path_base, root);
    assert_eq!(live.worktree_kind, WorktreeKind::Primary);
    assert!(
        live.stack.is_empty(),
        "降级必须丢弃失效的 worktree 上下文栈"
    );
}
