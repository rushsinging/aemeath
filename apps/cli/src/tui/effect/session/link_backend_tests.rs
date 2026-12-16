use super::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use std::ops::Range;

fn link(row: u16, columns: Range<u16>, url: &str) -> ScreenLink {
    ScreenLink {
        row,
        columns,
        url: url.into(),
    }
}

fn draw(
    backend: &mut LinkBackend<Vec<u8>>,
    previous: &Buffer,
    next: &Buffer,
    links: &[ScreenLink],
) -> String {
    if backend.enabled {
        backend.frame.prepare(
            next,
            links,
            &WorkspaceProvider::default(),
            backend.files.as_mut(),
        );
    }
    backend.draw(previous.diff_iter(next)).unwrap();
    Backend::flush(backend).unwrap();
    String::from_utf8(std::mem::take(&mut backend.writer)).unwrap()
}

#[test]
fn web_links_group_adjacent_wide_cells_and_close_at_gaps_rows_and_target_changes() {
    let mut backend = LinkBackend::new(Vec::new(), true);
    let first = "https://example.org/a?q=2#abc";
    let second = "http://example.org/b";
    let links = [
        link(0, 1..6, first),
        link(0, 6..7, second),
        link(1, 0..3, second),
    ];
    let empty = Buffer::empty(Rect::new(0, 0, 10, 2));
    let mut next = empty.clone();
    next.set_string(0, 0, "x中文AB!", Style::default().fg(Color::Blue));
    next.set_string(0, 1, "xyz", Style::default());
    let bytes = draw(&mut backend, &empty, &next, &links);
    assert_eq!(bytes.matches(first).count(), 1);
    assert_eq!(bytes.matches(second).count(), 2);
    assert_eq!(bytes.matches("\x1b]8;;\x1b\\").count(), 3);
    assert!(bytes.contains("\x1b]8;;https://example.org/a?q=2#abc\x1b\\"));
    let mut runs = bytes.split("\x1b]8;;\x1b\\");
    let body = runs.next().unwrap();
    assert!(body.find('x').unwrap() < body.find("\x1b]8;;").unwrap());
    assert!(body.contains('中') && body.contains('文') && body.contains('A'));
    assert!(runs.next().unwrap().contains('B'));
    let last = runs.next().unwrap();
    assert!(last.find('!').unwrap() < last.find(second).unwrap());
    assert!(last.contains("xyz"));
    let mut changed = next.clone();
    changed[(0, 1)].set_symbol("w");
    changed[(2, 1)].set_symbol("v");
    let partial = draw(&mut backend, &next, &changed, &links);
    assert_eq!(partial.matches(second).count(), 2);
    assert_eq!(partial.matches("\x1b]8;;\x1b\\").count(), 2);
    assert!(!partial.contains(first));
}

#[tokio::test]
async fn resolving_and_withdrawing_a_file_repaints_only_its_visible_glyphs() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("空 格% 1.txt");
    std::fs::write(&path, b"data").unwrap();
    let uri = url::Url::from_file_path(&path).unwrap().to_string();
    let visible = [link(0, 1..5, &uri)];
    let screen = Buffer::with_lines(["x中文!"]);
    let mut backend = LinkBackend::new(Vec::new(), true);
    backend.enable_local_files();
    assert!(!draw(&mut backend, &screen, &screen, &visible).contains("\x1b]8;"));
    backend.start_file_checks();
    backend.receive_file_checks().await;
    let added = draw(&mut backend, &screen, &screen, &visible);
    assert_eq!(added.matches(&uri).count(), 1);
    assert_eq!(added.matches('文').count(), 1);
    assert!(!added.contains('!'));
    assert!(!draw(&mut backend, &screen, &screen, &visible).contains("\x1b]8;"));
    std::fs::remove_file(&path).unwrap();
    backend
        .files
        .as_mut()
        .unwrap()
        .start(std::time::Instant::now() + crate::tui::effect::constants::FILE_LINK_RECHECK);
    backend.receive_file_checks().await;
    let dropped = draw(&mut backend, &screen, &screen, &visible);
    assert!(dropped.contains('中') && !dropped.contains("\x1b]8;") && !dropped.contains('!'));
}

#[test]
fn web_target_change_and_removal_repaint_only_affected_glyphs() {
    let mut backend = LinkBackend::new(Vec::new(), true);
    let screen = Buffer::with_lines(["x中文!"]);
    let first = [link(0, 1..5, "https://example.org/one")];
    let second = [link(0, 1..5, "https://example.org/two")];
    let added = draw(&mut backend, &screen, &screen, &first);
    assert!(added.contains("/one"));
    let stable = draw(&mut backend, &screen, &screen, &first);
    assert!(!stable.contains('中') && !stable.contains("\x1b]8;"));
    let changed = draw(&mut backend, &screen, &screen, &second);
    assert_eq!(changed.matches("/two").count(), 1);
    assert_eq!(changed.matches('中').count(), 1);
    assert!(!changed.contains("/one") && !changed.contains('!'));
    let removed = draw(&mut backend, &screen, &screen, &[]);
    assert!(!removed.contains("\x1b]8;"));
    assert!(removed.contains('中') && removed.contains('文') && !removed.contains('!'));
    assert!(!draw(&mut backend, &screen, &screen, &[]).contains('文'));
}

#[test]
fn unchanged_mixed_frame_reuses_its_mapping_and_streaming_only_emits_changed_runs() {
    let mut backend = LinkBackend::new(Vec::new(), true);
    let screen = Buffer::with_lines(["中示例abc ", "未解析"]);
    let links = [
        link(0, 0..6, "https://example.org/one"),
        link(1, 0..6, "missing.png"),
    ];
    draw(&mut backend, &Buffer::empty(screen.area), &screen, &links);
    let original = backend.frame.current[0].url.clone();
    let fresh = [
        link(0, 0..6, "https://example.org/one"),
        link(1, 0..6, "missing.png"),
    ];
    let stable = draw(&mut backend, &screen, &screen, &fresh);
    assert!(!stable.contains("\x1b]8;"));
    assert!(std::rc::Rc::ptr_eq(
        &original,
        &backend.frame.current[0].url
    ));
    let streamed = Buffer::with_lines(["中示例abcd", "未解析"]);
    let append = draw(&mut backend, &screen, &streamed, &fresh);
    assert!(append.contains('d') && !append.contains("\x1b]8;"));
    let scrolled = [link(1, 0..6, "https://example.org/one")];
    let moved = draw(&mut backend, &streamed, &streamed, &scrolled);
    assert_eq!(moved.matches("https://example.org/one").count(), 1);
    assert!(moved.contains('中') && moved.contains('未'));
    let covered = draw(&mut backend, &streamed, &streamed, &[]);
    assert!(!covered.contains("\x1b]8;") && covered.contains('未'));
    assert!(draw(&mut backend, &streamed, &streamed, &scrolled).contains("https://example.org/one"));
}

#[test]
fn stable_and_streaming_frames_do_not_repeat_unchanged_uris() {
    let mut screen = Buffer::empty(Rect::new(0, 0, 120, 40));
    let uri = format!("https://example.org/{}", "long".repeat(100));
    let mut links = Vec::new();
    for row in 0..30 {
        screen.set_string(2, row, "链接ABC", Style::default());
        links.push(link(row, 2..9, &uri));
    }
    screen.set_string(2, 30, "图片", Style::default());
    links.push(link(30, 2..6, "missing.png"));
    for enabled in [false, true] {
        let mut backend = LinkBackend::new(Vec::new(), enabled);
        if enabled {
            backend.enable_local_files();
        }
        let first = draw(&mut backend, &Buffer::empty(screen.area), &screen, &links);
        assert_eq!(first.matches(&uri).count(), if enabled { 30 } else { 0 });
        let mut streamed = screen.clone();
        streamed[(2, 38)].set_symbol("x");
        for streaming in [false, true] {
            let mut bytes = 0;
            let started = std::time::Instant::now();
            for index in 0..128 {
                let (prev, next) = if !streaming {
                    (&screen, &screen)
                } else if index % 2 == 0 {
                    (&screen, &streamed)
                } else {
                    (&streamed, &screen)
                };
                let output = draw(&mut backend, prev, next, &links);
                assert!(!output.contains("\x1b]8;") && !output.contains('链'));
                if streaming && index % 2 == 0 {
                    assert!(output.contains('x'));
                }
                bytes += output.len();
            }
            eprintln!(
                "enabled={enabled} streaming={streaming} frames=128 bytes={bytes} elapsed_us={}",
                started.elapsed().as_micros()
            );
        }
    }
}

#[test]
fn native_web_targets_reject_local_paths_bad_escapes_and_terminal_controls() {
    for url in [
        "file:///tmp/a.txt",
        "x.rs",
        "mailto:x@example.org",
        "https:///foo",
        "https://example.org/%ZZ",
        "https://example.org/%1b",
        "https://example.org/\x1b\\",
        "https://example.org/\u{9c}",
        "https://example.org/\x07",
    ] {
        assert!(!native_web_target(url), "{url:?}");
    }
    assert!(native_web_target("https://example.org/a%20b?q=1#source"));
    assert!(native_web_target("HTTP://localhost:8123/"));
    let screen = Buffer::with_lines(["a图"]);
    let empty = Buffer::empty(screen.area);
    for (enabled, target) in [
        (false, "https://example.org/"),
        (true, "file:///tmp/ok.png"),
    ] {
        let mut backend = LinkBackend::new(Vec::new(), enabled);
        let bytes = draw(&mut backend, &empty, &screen, &[link(0, 1..3, target)]);
        assert!(bytes.contains('图') && !bytes.contains("\x1b]8;"));
    }
}
