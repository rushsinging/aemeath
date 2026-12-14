//! Built-in tool registration and named registry-scope assembly.

use crate::adapters::{
    agent_tool, ask_user, background_processes, bash, file_edit, file_read, file_write, glob_tool,
    grep, memory_tool, skill_tool, task_block_by, task_create, task_get, task_list,
    task_list_complete, task_list_create, task_lists, task_stop, task_update, tool_search,
    web_fetch, web_search, workflow_tool, worktree,
};
use crate::domain::memory_source::MemoryPortSource;
use crate::domain::published_language::ToolCapabilities as Caps;
use crate::domain::scope_profile::{
    RegistryScope, RegistryScopeBuilder, ToolProfile, ToolRegistrationSpec,
};
use std::sync::Arc;
use task::TaskAccess;

use super::tool_registry::ToolRegistry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinRegistryScope {
    Main,
    SubAgent,
}

impl BuiltinRegistryScope {
    fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::SubAgent => "sub-agent",
        }
    }
}

pub(crate) fn profile_for(scope: BuiltinRegistryScope, main_parent: &ToolProfile) -> ToolProfile {
    // sub 默认集以 capability 位为唯一载体：Read|Write|Execute|NetworkAccess。
    // Memory/ToolSearch 归 All 位（main 专属），默认对受限 profile 隐藏
    // （用户决策：empty-caps 不无脑放行）；skill 走 Read 位。
    let requested = match scope {
        BuiltinRegistryScope::Main => Caps::all(),
        BuiltinRegistryScope::SubAgent => {
            Caps::Read | Caps::Write | Caps::Execute | Caps::NetworkAccess
        }
    };

    match scope {
        BuiltinRegistryScope::Main => *main_parent,
        // #2165 D3：sub run 是执行层，MUST 保留写与执行能力——main 在 workflow
        // 模式下被收窄（禁写）不代表 sub 也禁写。因此 sub profile 从**全量能力**
        // 派生（仍只能拿到 requested 声明的位），不从被收窄的 main 派生；否则
        // derive_restricted 会把 sub 的 Write|Execute 判成扩权并 panic。
        BuiltinRegistryScope::SubAgent => {
            ToolProfile::derive_restricted(&ToolProfile::baseline(Caps::all()), requested)
                .expect("sub profile is derived from full capabilities, so it never expands")
        }
    }
}

/// 内置工具装配依赖；随工具族增长打包传递，避免签名持续膨胀。
pub(crate) struct BuiltinRegistryWiring {
    pub task_access: Arc<dyn TaskAccess>,
    pub memory_source: Arc<dyn MemoryPortSource>,
    pub workspace_control: Arc<dyn project::WorkspaceControl>,
    pub skill_loader: Arc<dyn crate::domain::SkillLoadPort>,
    pub skill_catalog: Arc<dyn crate::domain::SkillCatalogPort>,
    pub background_source:
        Arc<dyn crate::domain::background_process_port::BackgroundProcessAccessSource>,
    /// Workflow Tool 的执行后端（#2084）；None 时不注册 Workflow 工具族。
    pub workflow_backend: Option<Arc<dyn workflow::WorkflowToolBackend>>,
    /// 执行轨迹索引（#2160 §15.9）；None 时不注册 locate 工具。
    pub workflow_trace: Option<Arc<dyn workflow::WorkflowTracePort>>,
    /// canonical 原文只读访问；None 时不注册 fetch 工具。
    pub workflow_trace_content: Option<Arc<dyn workflow::WorkflowTraceContentPort>>,
}

pub(crate) fn register_named_scope(
    registry: &ToolRegistry,
    wiring: BuiltinRegistryWiring,
    selected_scope: BuiltinRegistryScope,
) -> RegistryScope {
    let BuiltinRegistryWiring {
        task_access,
        memory_source,
        workspace_control,
        skill_loader,
        skill_catalog,
        background_source,
        workflow_backend,
        workflow_trace,
        workflow_trace_content,
    } = wiring;
    let mut scope = RegistryScopeBuilder::new(selected_scope.name());

    // This macro is the single built-in registration specification: each row
    // declares identity, required capabilities, and factory. Both scopes
    // register the full pool unconditionally; per-run narrowing (visibility
    // and executability) is carried solely by ToolProfile at snapshot time
    // and execution time respectively.
    macro_rules! builtin {
        ($name:literal, $caps:expr, $tool:expr) => {{
            let spec = ToolRegistrationSpec::new($name, $caps);
            scope
                .register_mut(spec.clone())
                .expect("built-in tool registration specification must be valid");
            registry.register_with_capabilities($tool, spec.required_capabilities());
        }};
    }

    builtin!(
        "Bash",
        Caps::Read | Caps::Execute,
        bash::BashTool {
            control: workspace_control.clone()
        }
    );
    builtin!("Read", Caps::Read, file_read::FileReadTool);
    builtin!("Write", Caps::Read | Caps::Write, file_write::FileWriteTool);
    builtin!("Edit", Caps::Read | Caps::Write, file_edit::FileEditTool);
    builtin!("Glob", Caps::Read, glob_tool::GlobTool);
    builtin!("Grep", Caps::Read, grep::GrepTool);
    builtin!("WebFetch", Caps::NetworkAccess, web_fetch::WebFetchTool);
    builtin!(
        "BackgroundProcessList",
        Caps::TaskRead,
        background_processes::BackgroundProcessListTool {
            source: background_source.clone()
        }
    );
    builtin!(
        "BackgroundProcessStatus",
        Caps::TaskRead,
        background_processes::BackgroundProcessStatusTool {
            source: background_source.clone()
        }
    );
    builtin!(
        "BackgroundProcessLogs",
        Caps::TaskRead,
        background_processes::BackgroundProcessLogsTool {
            source: background_source.clone()
        }
    );
    builtin!(
        "BackgroundProcessStop",
        Caps::TaskWrite,
        background_processes::BackgroundProcessStopTool {
            source: background_source.clone()
        }
    );
    builtin!(
        "BackgroundProcessWatch",
        Caps::TaskRead,
        background_processes::BackgroundProcessWatchTool {
            source: background_source.clone()
        }
    );
    builtin!("WebSearch", Caps::NetworkAccess, web_search::WebSearchTool);
    builtin!("Agent", Caps::Dispatch, agent_tool::AgentTool);
    builtin!(
        "TaskCreate",
        Caps::TaskWrite,
        task_create::TaskCreateTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskUpdate",
        Caps::TaskWrite,
        task_update::TaskUpdateTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskBlockBy",
        Caps::TaskWrite,
        task_block_by::TaskBlockByTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskListGet",
        Caps::TaskRead,
        task_list::TaskListTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskLists",
        Caps::TaskRead,
        task_lists::TaskListsTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskListCreate",
        Caps::TaskWrite,
        task_list_create::TaskListCreateTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskListComplete",
        Caps::TaskWrite,
        task_list_complete::TaskListCompleteTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskGet",
        Caps::TaskRead,
        task_get::TaskGetTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "TaskStop",
        Caps::TaskWrite,
        task_stop::TaskStopTool {
            access: task_access.clone()
        }
    );
    builtin!(
        "MemoryAdd",
        Caps::Memory | Caps::MemoryWrite,
        memory_tool::MemoryAddTool {
            source: memory_source.clone()
        }
    );
    builtin!(
        "MemorySearch",
        Caps::Memory,
        memory_tool::MemorySearchTool {
            source: memory_source.clone()
        }
    );
    builtin!(
        "MemoryList",
        Caps::Memory,
        memory_tool::MemoryListTool {
            source: memory_source.clone()
        }
    );
    builtin!(
        "MemoryUpdate",
        Caps::Memory | Caps::MemoryWrite,
        memory_tool::MemoryUpdateTool {
            source: memory_source.clone()
        }
    );
    builtin!(
        "MemoryDelete",
        Caps::Memory | Caps::MemoryWrite,
        memory_tool::MemoryDeleteTool {
            source: memory_source.clone()
        }
    );
    builtin!(
        "Skill",
        Caps::Read,
        skill_tool::SkillTool::new(skill_loader)
    );
    builtin!(
        "AskUserQuestion",
        Caps::Interact,
        ask_user::AskUserQuestionTool
    );
    builtin!(
        "ToolSearch",
        Caps::ToolDiscovery,
        tool_search::ToolSearchTool::new(skill_catalog.clone())
    );
    builtin!(
        "EnterWorktree",
        Caps::Read | Caps::WorkspaceControl,
        worktree::EnterWorktreeTool {
            control: workspace_control.clone()
        }
    );
    builtin!(
        "ExitWorktree",
        Caps::Read | Caps::WorkspaceControl,
        worktree::ExitWorktreeTool {
            control: workspace_control.clone()
        }
    );

    // 六个 Workflow Tool（#2084）：协议与 adapter 就绪；真实 backend 由
    // #2085–#2087 实现并在 composition 注入。未注入时不注册，避免向 LLM
    // 暴露无法执行的半成品工具。
    if let Some(backend) = workflow_backend {
        builtin!(
            "workflow_create",
            Caps::Workflow,
            workflow_tool::WorkflowCreateTool {
                backend: backend.clone()
            }
        );
        builtin!(
            "workflow_list",
            Caps::Workflow,
            workflow_tool::WorkflowListTool {
                backend: backend.clone()
            }
        );
        builtin!(
            "workflow_query",
            Caps::Workflow,
            workflow_tool::WorkflowQueryTool {
                backend: backend.clone()
            }
        );
        builtin!(
            "workflow_update",
            Caps::Workflow,
            workflow_tool::WorkflowUpdateTool {
                backend: backend.clone()
            }
        );
        if let Some(trace) = workflow_trace.clone() {
            builtin!(
                "workflow_locate_trace",
                Caps::Read | Caps::Workflow,
                workflow_tool::WorkflowLocateTraceTool {
                    trace,
                    backend: Some(backend.clone()),
                }
            );
        }
        if let Some(content) = workflow_trace_content.clone() {
            builtin!(
                "workflow_fetch_trace",
                Caps::Read | Caps::Workflow,
                workflow_tool::WorkflowFetchTraceTool { content }
            );
        }
        builtin!(
            "workflow_update_node",
            Caps::Workflow,
            workflow_tool::WorkflowNodeUpdateTool {
                backend: backend.clone()
            }
        );
        builtin!(
            "workflow_replan",
            Caps::Workflow,
            workflow_tool::WorkflowReplanTool { backend }
        );
    }

    let built_scope = scope.build();
    debug_assert_eq!(built_scope.name().as_str(), selected_scope.name());
    debug_assert!(registry.len() >= built_scope.len());
    built_scope
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
