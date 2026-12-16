use super::*;
use serde_json::json;

fn source() -> CmuxSource {
    CmuxSource::parse(
        "a5b14ea7-bb47-49a3-9ac4-a50e8050d5cf",
        "363997e3-61e6-4c59-8969-5137a1b5a6bc",
    )
    .unwrap()
}

fn web() -> OpenTarget {
    OpenTarget::Url("https://example.org/a?x=1&y=$value#ok".into())
}

#[test]
fn only_matching_cmux_terminal_is_a_source() {
    assert!(CmuxSource::parse("workspace:1", "--help").is_none());
    let source = source();
    let mut identity = json!({"app":"cmux", "bundle_identifier":"com.cmuxterm.app", "caller": {
        "workspace_id": source.workspace.to_string().to_uppercase(),
        "surface_id":source.surface.to_string(), "surface_type":"terminal"
    }});
    assert!(source.matches(&identity));
    identity["caller"]["surface_type"] = json!("browser");
    assert!(!source.matches(&identity));
    identity["caller"]["surface_type"] = json!("terminal");
    identity["caller"]["workspace_id"] = json!(source.surface.to_string());
    assert!(!source.matches(&identity));
    assert!(!source.matches(&json!({"focused":identity["caller"]})));
}

#[test]
fn platform_opener_preserves_one_argument_without_shell() {
    let arg = web().spawn_arg();
    for (os, program) in [("macos", "/usr/bin/open"), ("linux", "xdg-open")] {
        let command = system_command(os, true, &arg).unwrap();
        assert_eq!(command.as_std().get_program(), program);
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new(&arg)]
        );
    }
    assert!(system_command("linux", false, &arg).is_err());
    assert!(system_command("unknown", true, &arg).is_err());
}

#[test]
fn cmux_routes_browser_html_and_file_with_explicit_source() {
    let source = source();
    let dir = tempfile::tempdir().unwrap();
    for name in ["a & '图'.png", "a #1.HTML", "notes.md"] {
        let path = dir.path().join(name);
        std::fs::write(&path, b"fixture").unwrap();
        let file = OpenTarget::Local {
            requested: name.into(),
            resolved: path.clone(),
        };
        let (method, params) = source.request(&file).unwrap();
        assert_eq!(params["workspace_id"], source.workspace.to_string());
        assert_eq!(params["surface_id"], source.surface.to_string());
        if name.ends_with("HTML") {
            assert_eq!(method, "browser.open_split");
            assert!(params["url"].as_str().unwrap().ends_with("a%20%231.HTML"));
        } else {
            assert_eq!(method, "file.open");
            assert_eq!(params["paths"], json!([path]));
        }
    }
    assert!(source
        .request(&OpenTarget::Local {
            requested: "folder".into(),
            resolved: dir.path().into()
        })
        .is_none());
    let (method, params) = source.request(&web()).unwrap();
    assert_eq!(method, "browser.open_split");
    assert_eq!(params["url"], web().spawn_arg());
    assert_eq!(params["respect_external_open_rules"], true);
}

#[test]
fn external_preference_and_hostname_filter_apply_before_dispatch() {
    assert!(!browser_allowed("https://example.org", "0", ""));
    assert!(!browser_allowed("file:///doc.html", "false", ""));
    assert!(browser_allowed("https://example.org", "", ""));
    assert!(browser_allowed(
        "https://www.example.org",
        "1",
        "other.org\n*.Example.org"
    ));
    assert!(browser_allowed("https://example.org", "1", "*.example.org"));
    assert!(!browser_allowed(
        "https://badexample.org",
        "1",
        "*.example.org"
    ));
    assert!(!browser_allowed(
        "https://example.org.evil",
        "1",
        "example.org"
    ));
}

#[tokio::test]
async fn system_opener_bypasses_terminal_detection_for_files_and_web() {
    for target in [
        web(),
        OpenTarget::Local {
            requested: "图片".into(),
            resolved: "/tmp/空 格 100%.png".into(),
        },
    ] {
        let request = route(&target, LinkOpener::System).await;
        assert!(request.is_none());
        let mut calls = 0;
        dispatch(&target, request, "macos", true, async |command| {
            calls += 1;
            assert_eq!(command.as_std().get_program(), "/usr/bin/open");
            assert_eq!(
                command.as_std().get_args().collect::<Vec<_>>(),
                [std::ffi::OsStr::new(&target.spawn_arg())]
            );
            Ok(Vec::new())
        })
        .await
        .unwrap();
        assert_eq!(calls, 1);
    }
}

#[tokio::test]
async fn failure_or_ambiguous_reply_never_dispatches_again() {
    let source = source();
    let mismatched = json!({"workspace_id":source.surface.to_string(), "surface_id":source.workspace.to_string()});
    let rejected = json!({"ok":false,"error":"invalid request", "workspace_id":source.workspace.to_string(), "surface_id":source.surface.to_string()});
    for reply in [
        Ok(b"{}".to_vec()),
        Ok(b"not json".to_vec()),
        Ok(mismatched.to_string().into_bytes()),
        Ok(rejected.to_string().into_bytes()),
    ] {
        let mut calls = 0;
        let result = dispatch(
            &web(),
            source.request(&web()),
            "macos",
            true,
            async |command| {
                calls += 1;
                assert_eq!(command.as_std().get_program(), CMUX_CLI);
                reply.clone()
            },
        )
        .await;
        assert!(result.unwrap_err().contains("打开结果未知"));
        assert_eq!(calls, 1);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn dispatched_command_reports_unknown_on_timeout_or_nonzero_exit() {
    for (program, arg) in [("/bin/sleep", "10"), ("/usr/bin/false", "")] {
        let mut calls = 0;
        let result = dispatch(&web(), None, "macos", true, async |command| {
            calls += 1;
            assert_eq!(command.as_std().get_program(), "/usr/bin/open");
            let mut child = opener_command(program);
            child.arg(arg);
            run(child).await
        })
        .await;
        let error = result.unwrap_err();
        assert_eq!(calls, 1);
        assert!(error.contains("打开结果未知"), "{error}");
        assert!(
            error.contains(if arg.is_empty() {
                "退出码"
            } else {
                "超时"
            }),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn missing_command_fails_before_dispatch() {
    let error = run(opener_command("/no-such-opener-2231/bin/open"))
        .await
        .unwrap_err();
    assert!(error.contains("无法启动"), "{error}");
}

#[tokio::test]
async fn external_open_reply_is_terminal_success() {
    let mut calls = 0;
    dispatch(
        &web(),
        source().request(&web()),
        "macos",
        true,
        async |_| {
            calls += 1;
            Ok(br#"{"opened_externally":true}"#.to_vec())
        },
    )
    .await
    .unwrap();
    assert_eq!(calls, 1);
}
