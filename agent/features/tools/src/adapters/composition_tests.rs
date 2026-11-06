//! #2160 D3：workflow 模式下的 main profile 固定白名单。

use super::*;
use crate::domain::published_language::ToolCapabilities;
use crate::domain::scope_profile::ToolProfile;

#[test]
fn workflow_main_capabilities_match_d3_whitelist() {
    let caps = main_workflow_capabilities();
    for required in [
        ToolCapabilities::Read,
        ToolCapabilities::NetworkAccess,
        ToolCapabilities::TaskRead,
        ToolCapabilities::TaskWrite,
        ToolCapabilities::Dispatch,
        ToolCapabilities::Interact,
        ToolCapabilities::Workflow,
        ToolCapabilities::Memory,
        ToolCapabilities::ToolDiscovery,
    ] {
        assert!(caps.contains(required), "D3 白名单缺 {required:?}");
    }
    for forbidden in [
        ToolCapabilities::Write,
        ToolCapabilities::Execute,
        ToolCapabilities::WorkspaceControl,
        ToolCapabilities::All,
    ] {
        assert!(!caps.contains(forbidden), "D3 白名单不得含 {forbidden:?}");
    }
}

#[test]
fn workflow_main_profile_has_no_exit_channel() {
    // 固定 Profile：只由白名单构造，不接受运行时追加。
    let profile = ToolProfile::baseline(main_workflow_capabilities());
    assert_eq!(profile.allowed_capabilities(), main_workflow_capabilities());
    // 再收窄合法，扩权必须失败——没有回到全量能力的通道。
    let expansion = ToolProfile::derive_restricted(&profile, ToolCapabilities::all());
    assert!(
        expansion.is_err(),
        "workflow main profile must not expand back to All"
    );
}
