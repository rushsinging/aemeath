use std::fs;

use super::*;

fn workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn touch(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, b"x").expect("write file");
}

#[test]
fn local_document_fragment_resolves_file_without_losing_requested_target() {
    let dir = workspace();
    let file = dir.path().join("docs/计划.md");
    touch(&file);
    for raw in [
        "docs/计划.md#01-结构化回放".to_owned(),
        format!("{}#第2节", file.display()),
    ] {
        let target = resolve_open_target(&raw, dir.path().to_str(), None, None, None).unwrap();
        assert_eq!(target.spawn_arg(), file.to_string_lossy());
        assert_eq!(
            target,
            OpenTarget::Local {
                requested: raw,
                resolved: file.clone()
            }
        );
    }
}

#[test]
fn literal_hash_in_file_name_and_web_fragment_are_preserved() {
    let dir = workspace();
    let file = dir.path().join("同名.md#原件");
    touch(&dir.path().join("同名.md"));
    touch(&file);
    let resolve = |raw| {
        resolve_open_target(raw, dir.path().to_str(), None, None, None)
            .unwrap()
            .spawn_arg()
    };
    assert_eq!(resolve("同名.md#原件"), file.to_string_lossy());
    let remote = "https://example.org/doc.md?q=1#标题";
    assert_eq!(resolve(remote), remote);
}

#[test]
fn fragment_lookup_keeps_workspace_priority_and_ignores_fragment_only_links() {
    let root = workspace();
    let other = workspace();
    let file = root.path().join("doc.md");
    touch(&file);
    touch(&other.path().join("doc.md#section"));
    let resolve =
        |raw| resolve_open_target(raw, root.path().to_str(), other.path().to_str(), None, None);
    assert_eq!(
        resolve("doc.md#section").unwrap().spawn_arg(),
        file.to_string_lossy()
    );
    assert!(matches!(
        resolve("#section"),
        Err(OpenTargetError::Unrecognized(_))
    ));
    assert!(matches!(
        resolve("#docs/missing.md"),
        Err(OpenTargetError::Unrecognized(_))
    ));
    assert!(
        matches!(resolve("missing.md#章节"), Err(OpenTargetError::NotFound { candidates, .. }) if candidates == [root.path().join("missing.md"), other.path().join("missing.md")])
    );
}

#[test]
fn external_url_is_forwarded_verbatim() {
    let target = resolve_open_target("https://example.com/a.md", None, None, None, None)
        .expect("external url");
    assert_eq!(
        target,
        OpenTarget::Url("https://example.com/a.md".to_string())
    );
}

#[cfg(unix)]
#[test]
fn file_uri_uses_decoded_absolute_path_without_workspace_prefix() {
    let dir = workspace();
    let path = dir.path().join("图 片%20#1.png");
    touch(&path);
    for authority in ["", "localhost", "LOCALHOST"] {
        let uri = format!(
            "file://{authority}{}/%E5%9B%BE%20片%2520%231.png?download=1#view",
            dir.path().display()
        );
        let target = resolve_open_target(&uri, Some("/other"), None, None, None).unwrap();
        assert_eq!(
            target,
            OpenTarget::Local {
                requested: uri,
                resolved: path.clone()
            }
        );
    }
}

#[test]
fn file_uri_rejects_unsupported_or_unsafe_targets() {
    for raw in [
        "file://remote/tmp/a.png",
        "file://localhost.evil/tmp/a",
        "file:relative/a",
        "file:////remote/share",
        "file:///tmp/%00a",
        "file:///tmp/%ZZ",
        "file:///tmp/%0A",
        "file:///tmp/%2fshare",
        "file:///tmp/%5cshare",
        "file:///tmp/%FF",
        "file:///tmp/%C2%85",
        "file:///tmp/%E5",
        "file:///tmp/%ab%",
        "file:///tmp/%2",
        "file://127.0.0.1/tmp/a",
        "file://user@localhost/tmp/a",
        "file://localhost:80/tmp/a",
        "file://localhost/../..//remote/share",
        "ftp://example.org/a",
        "javascript:alert(1)//foo",
        "https://",
        "https://example.org/\nurl",
    ] {
        assert!(
            matches!(
                resolve_open_target(raw, Some("/repo"), None, None, None),
                Err(OpenTargetError::Unrecognized(_))
            ),
            "{raw}"
        );
    }
}

#[test]
fn file_uri_missing_file_reports_only_actual_path() {
    let dir = workspace();
    let uri = url::Url::from_file_path(dir.path().join("missing image.png"))
        .unwrap()
        .to_string();
    assert_eq!(
        resolve_open_target(&uri, Some("/repo"), None, None, None),
        Err(OpenTargetError::NotFound {
            requested: uri,
            candidates: vec![dir.path().join("missing image.png")]
        })
    );
}

#[test]
fn plain_word_is_unrecognized() {
    let error = resolve_open_target("hello", None, None, None, None).expect_err("plain word");
    assert_eq!(error, OpenTargetError::Unrecognized("hello".to_string()));
}

#[test]
fn relative_markdown_path_resolves_under_workspace_root() {
    let dir = workspace();
    let root = dir.path().join("repo");
    touch(&root.join("docs/snapshots/plans/2026-11-12-kubernetes-cluster-ready-plan.md"));

    let target = resolve_open_target(
        "docs/snapshots/plans/2026-11-12-kubernetes-cluster-ready-plan.md",
        Some(&root.to_string_lossy()),
        None,
        None,
        None,
    )
    .expect("resolved");

    match target {
        OpenTarget::Local {
            requested,
            resolved,
        } => {
            assert_eq!(
                requested,
                "docs/snapshots/plans/2026-11-12-kubernetes-cluster-ready-plan.md"
            );
            assert_eq!(
                resolved,
                root.join("docs/snapshots/plans/2026-11-12-kubernetes-cluster-ready-plan.md")
            );
        }
        other => panic!("expected local target, got {other:?}"),
    }
}

#[test]
fn workspace_root_wins_over_path_base_and_cwd() {
    let dir = workspace();
    let workspace_root = dir.path().join("worktree");
    let path_base = dir.path().join("path-base");
    let cwd = dir.path().join("cwd");
    touch(&workspace_root.join("docs/a.md"));
    touch(&path_base.join("docs/a.md"));
    touch(&cwd.join("docs/a.md"));

    let target = resolve_open_target(
        "docs/a.md",
        Some(&workspace_root.to_string_lossy()),
        Some(&path_base.to_string_lossy()),
        Some(&cwd.to_string_lossy()),
        None,
    )
    .expect("resolved");

    assert_eq!(
        target.spawn_arg(),
        workspace_root.join("docs/a.md").to_string_lossy()
    );
}

#[test]
fn falls_back_to_path_base_then_cwd_then_process_cwd() {
    let dir = workspace();
    let missing = dir.path().join("missing");
    let path_base = dir.path().join("path-base");
    let cwd = dir.path().join("cwd");
    let process_cwd = dir.path().join("process-cwd");
    touch(&cwd.join("docs/b.md"));
    touch(&process_cwd.join("docs/c.md"));

    let from_cwd = resolve_open_target(
        "docs/b.md",
        Some(&missing.to_string_lossy()),
        Some(&path_base.to_string_lossy()),
        Some(&cwd.to_string_lossy()),
        Some(process_cwd.as_path()),
    )
    .expect("cwd fallback");
    assert_eq!(
        from_cwd.spawn_arg(),
        cwd.join("docs/b.md").to_string_lossy()
    );

    let from_process_cwd = resolve_open_target(
        "docs/c.md",
        Some(&missing.to_string_lossy()),
        None,
        None,
        Some(process_cwd.as_path()),
    )
    .expect("process cwd fallback");
    assert_eq!(
        from_process_cwd.spawn_arg(),
        process_cwd.join("docs/c.md").to_string_lossy()
    );
}

#[test]
fn missing_file_reports_every_candidate_instead_of_succeeding() {
    let dir = workspace();
    let workspace_root = dir.path().join("worktree");
    let cwd = dir.path().join("cwd");

    let error = resolve_open_target(
        "docs/missing.md",
        Some(&workspace_root.to_string_lossy()),
        None,
        Some(&cwd.to_string_lossy()),
        None,
    )
    .expect_err("must not resolve");

    match error {
        OpenTargetError::NotFound {
            requested,
            candidates,
        } => {
            assert_eq!(requested, "docs/missing.md");
            assert_eq!(
                candidates,
                vec![
                    workspace_root.join("docs/missing.md"),
                    cwd.join("docs/missing.md"),
                ]
            );
        }
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[test]
fn absolute_path_is_checked_directly() {
    let dir = workspace();
    let file = dir.path().join("docs/absolute.md");
    touch(&file);

    let target = resolve_open_target(&file.to_string_lossy(), None, None, None, None)
        .expect("absolute path exists");
    assert_eq!(target.spawn_arg(), file.to_string_lossy());

    let missing = dir.path().join("docs/nope.md");
    let error = resolve_open_target(&missing.to_string_lossy(), None, None, None, None)
        .expect_err("absolute missing");
    assert!(
        matches!(error, OpenTargetError::NotFound { candidates, .. } if candidates == vec![missing])
    );
}

#[test]
fn directories_are_openable_targets() {
    let dir = workspace();
    let folder = dir.path().join("docs/snapshots/plans");
    fs::create_dir_all(&folder).expect("create dir");

    let target = resolve_open_target(
        "docs/snapshots/plans",
        Some(&dir.path().to_string_lossy()),
        None,
        None,
        None,
    )
    .expect("directory resolves");
    assert_eq!(target.spawn_arg(), folder.to_string_lossy());
}

#[test]
fn duplicated_bases_are_deduplicated() {
    let dir = workspace();
    let root = dir.path().join("repo");
    let root_str = root.to_string_lossy().into_owned();

    let candidates = local_path_candidates("docs/a.md", &[Some(&root_str), Some(&root_str)]);
    assert_eq!(candidates, vec![root.join("docs/a.md")]);
}

#[test]
fn empty_bases_are_skipped() {
    let candidates = local_path_candidates("docs/a.md", &[Some(""), Some("   "), None]);
    assert!(candidates.is_empty());
}

#[test]
fn zero_exit_is_success() {
    assert_eq!(interpret_open_output(true, Some(0), b""), Ok(()));
    // 有 stderr 但退出码为 0 时仍按成功处理（部分实现会打印告警）。
    assert_eq!(interpret_open_output(true, Some(0), b"warning"), Ok(()));
}

#[test]
fn non_zero_exit_reports_first_stderr_line_instead_of_success() {
    let stderr = b"The file /tmp/docs/x.md does not exist.\n";
    assert_eq!(
        interpret_open_output(false, Some(1), stderr),
        Err("The file /tmp/docs/x.md does not exist.".to_string())
    );
}

#[test]
fn non_zero_exit_without_stderr_falls_back_to_exit_code() {
    assert_eq!(
        interpret_open_output(false, Some(1), b""),
        Err("退出码 1".to_string())
    );
}

#[test]
fn signaled_process_without_stderr_is_reported_as_failure() {
    assert_eq!(
        interpret_open_output(false, None, b"\n  \n"),
        Err("进程被信号终止".to_string())
    );
}
