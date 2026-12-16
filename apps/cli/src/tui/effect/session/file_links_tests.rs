use super::*;
use crate::tui::model::workspace_provider::WorkspaceIntent;
use std::fs;

fn provider(root: &std::path::Path) -> WorkspaceProvider {
    let mut workspace = WorkspaceProvider::default();
    workspace.apply(WorkspaceIntent::ApplySnapshot {
        workspace_root: Some(root.to_string_lossy().into_owned()),
        path_base: None,
    });
    workspace
}

fn label(raw: &str) -> ScreenLink {
    ScreenLink {
        row: 2,
        columns: 1..4,
        url: raw.into(),
    }
}

#[tokio::test]
async fn cache_deduplicates_visible_names_and_rechecks_missing_and_removed_files() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("图 片%20#1.png");
    let raw = file.file_name().unwrap().to_str().unwrap();
    let uri = url::Url::from_file_path(&file).unwrap().to_string();
    let mut cache = FileLinks::default();
    let workspace = provider(root.path());
    let now = Instant::now();
    let visible = [
        label(raw),
        label(raw),
        label("https://example.org"),
        label("file://remote/tmp/bad"),
        label("foo:bar"),
    ];
    cache.sync(&workspace, &visible, now);
    assert_eq!(cache.entries.len(), 1);
    assert!(cache.target(raw).is_none());
    cache.start(now);
    cache.receive().await;
    assert!(cache.target(raw).is_none());
    fs::write(&file, b"data").unwrap();
    cache.start(now);
    assert!(!cache.pending());
    let later = Instant::now() + FILE_LINK_RECHECK;
    cache.start(later);
    cache.receive().await;
    assert_eq!(cache.target(raw).as_deref(), Some(uri.as_str()));
    fs::remove_file(&file).unwrap();
    cache.start(later + FILE_LINK_RECHECK);
    cache.receive().await;
    assert!(cache.target(raw).is_none());
}

#[tokio::test]
async fn markdown_fragment_maps_to_the_verified_file_uri() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("计划.md");
    fs::write(&file, b"text").unwrap();
    let raw = "计划.md#01-结构化回放";
    let mut cache = FileLinks::default();
    let now = Instant::now();
    cache.sync(&provider(root.path()), &[label(raw)], now);
    cache.start(now);
    cache.receive().await;
    let uri = url::Url::from_file_path(file).unwrap();
    assert_eq!(cache.target(raw).as_deref(), Some(uri.as_str()));
}

#[tokio::test]
async fn late_results_cannot_cross_workspace_or_visibility_changes() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let raw = "README.md";
    let visible = [label(raw)];
    for root in [first.path(), second.path()] {
        fs::write(root.join(raw), b"text").unwrap();
    }
    let mut cache = FileLinks::default();
    let now = Instant::now();
    cache.sync(&provider(first.path()), &visible, now);
    cache.start(now);
    let workspace = provider(second.path());
    cache.sync(&workspace, &visible, now);
    cache.receive().await;
    assert!(cache.target(raw).is_none());
    cache.start(now);
    cache.sync(&workspace, &[], now);
    cache.sync(&workspace, &visible, now);
    cache.receive().await;
    assert!(cache.target(raw).is_none());
    cache.start(now);
    cache.receive().await;
    let uri = url::Url::from_file_path(second.path().join(raw)).unwrap();
    assert_eq!(cache.target(raw).as_deref(), Some(uri.as_str()));
    let mut changed = workspace;
    changed.apply(WorkspaceIntent::ApplySnapshot {
        workspace_root: None,
        path_base: Some(first.path().to_string_lossy().into_owned()),
    });
    cache.sync(&changed, &visible, now);
    assert!(cache.target(raw).is_none());
}
