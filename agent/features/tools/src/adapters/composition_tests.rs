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
        ToolCapabilities::MemoryWrite,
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

/// #2165 D3 回归：main 被收窄为 workflow 白名单后，sub profile 仍 MUST 保留
/// 写与执行能力（sub 是执行层），不得因 main 禁写而 panic 或失去 Write|Execute。
#[test]
fn sub_profile_keeps_write_and_execute_under_workflow_main_profile() {
    use crate::adapters::registry::{profile_for, BuiltinRegistryScope};

    let main_profile = ToolProfile::baseline(main_workflow_capabilities());
    let sub = profile_for(BuiltinRegistryScope::SubAgent, &main_profile);
    let caps = sub.allowed_capabilities();
    assert!(caps.contains(ToolCapabilities::Write), "sub 必须能写");
    assert!(caps.contains(ToolCapabilities::Execute), "sub 必须能执行");
    assert!(caps.contains(ToolCapabilities::Read));
    assert!(caps.contains(ToolCapabilities::NetworkAccess));
    assert!(
        !caps.contains(ToolCapabilities::MemoryWrite),
        "Memory 工具族仍为 main 专属，sub 不因拆分 Write 自动获得"
    );
    // main 侧仍然是禁写的。
    assert!(!main_profile
        .allowed_capabilities()
        .contains(ToolCapabilities::Write));
}
