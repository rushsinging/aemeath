//! Composition-only construction surface for Tool Catalog/Execution adapters.
//!
//! Concrete adapters and their shared backing stay private to Tools. The
//! composition root receives only port trait objects plus run-context lifecycle
//! operations.

use std::{collections::HashMap, sync::Arc};

use crate::adapters::{
    catalog::{CatalogAdapter, ToolBacking, ToolBackingError},
    execution::ExecutionAdapter,
    registry::{profile_for, register_named_scope, BuiltinRegistryScope, BuiltinRegistryWiring},
    tool_registry::ToolRegistry,
};
use crate::domain::{
    scope_profile::RegistryScope, RegistryScopeName, ToolCapabilities, ToolCatalogPort,
    ToolExecutionPort, ToolProfile, ToolProfileName, TypedTool,
};

#[cfg(feature = "test-harness")]
pub use super::test_harness::{TestCatalogExecution, TestCatalogExecutionFactory};

/// The narrow result of composition-time Tool adapter assembly.
pub struct CatalogExecutionWiring {
    catalog: Arc<dyn ToolCatalogPort>,
    execution: Arc<dyn ToolExecutionPort>,
    backing: ToolBacking,
}

impl CatalogExecutionWiring {
    pub fn catalog(&self) -> Arc<dyn ToolCatalogPort> {
        self.catalog.clone()
    }

    pub fn execution(&self) -> Arc<dyn ToolExecutionPort> {
        self.execution.clone()
    }

    pub async fn sync_mcp_source(
        &self,
        manager: &crate::adapters::mcp_manager::McpConnectionManager,
    ) {
        let registrations = manager.registration_specs().await;
        manager.register_tools(self.backing.registry()).await;
        self.backing.sync_dynamic_membership(&registrations, &[]);
    }

    /// Conservative MCP/dynamic seam: callable registration alone never grants
    /// scope membership or profile authorization.
    pub fn register_conservative_dynamic<T: TypedTool + 'static>(&self, tool: T) {
        self.backing.register_conservative_dynamic(tool);
    }
}

/// Assemble the two public ports over one private backing.
///
/// This function is intentionally reachable only as `tools::composition::*`;
/// Runtime business code must receive the resulting ports from Composition.
pub(crate) fn wire_catalog_execution(
    registry: Arc<ToolRegistry>,
    scopes: HashMap<RegistryScopeName, RegistryScope>,
    profiles: HashMap<ToolProfileName, ToolProfile>,
) -> Result<CatalogExecutionWiring, ToolBackingError> {
    let backing = ToolBacking::try_new(registry, scopes, profiles)?;
    let catalog: Arc<dyn ToolCatalogPort> = Arc::new(CatalogAdapter::new(backing.clone()));
    let execution: Arc<dyn ToolExecutionPort> = Arc::new(ExecutionAdapter::new(backing.clone()));
    Ok(CatalogExecutionWiring {
        catalog,
        execution,
        backing,
    })
}

/// Workflow 工具族装配依赖（backend + 执行轨迹索引）。
///
/// 打包成单个参数：工具族增长时不再持续膨胀装配函数签名。
#[derive(Clone, Default)]
pub struct WorkflowToolWiring {
    /// Workflow Tool 执行后端；None 时整族不注册。
    pub backend: Option<Arc<dyn workflow::WorkflowToolBackend>>,
    /// 执行轨迹索引；None 时不注册 locate 工具。
    pub trace: Option<Arc<dyn workflow::WorkflowTracePort>>,
    /// canonical 原文只读访问；None 时不注册 fetch 工具。
    pub content: Option<Arc<dyn workflow::WorkflowTraceContentPort>>,
}

#[derive(Debug, thiserror::Error)]
pub enum BuiltinWiringError {
    #[error(transparent)]
    Backing(#[from] ToolBackingError),
    #[error("role policy for '{role}' failed to compile: {source}")]
    RolePolicy {
        role: String,
        #[source]
        source: crate::domain::role_policy::RolePolicyCompileError,
    },
}

pub fn wire_builtin_catalog_execution(
    task_access: Arc<dyn task::TaskAccess>,
    memory_source: Arc<dyn crate::domain::MemoryPortSource>,
    workspace_control: Arc<dyn project::WorkspaceControl>,
    skill_loader: Arc<dyn crate::domain::SkillLoadPort>,
    skill_catalog: Arc<dyn crate::domain::SkillCatalogPort>,
    background_source: Arc<
        dyn crate::domain::background_process_port::BackgroundProcessAccessSource,
    >,
    workflow_tools: WorkflowToolWiring,
    role_policies: Vec<(String, share::config::RolePolicyConfig)>,
) -> Result<CatalogExecutionWiring, BuiltinWiringError> {
    let registry = Arc::new(ToolRegistry::new());
    // #2160 D3（main run 永久禁写）：workflow 开启时 main 的 profile 固定收窄为
    // 读 / WebSearch / WebFetch / Task / workflow_* / Agent / AskUserQuestion，
    // **没有退出通道**——需要写就意味着该进 workflow 派发 sub agent。
    let main_profile = if workflow_tools.backend.is_some() {
        ToolProfile::baseline(main_workflow_capabilities())
    } else {
        ToolProfile::baseline(ToolCapabilities::all())
    };
    let mut scopes = HashMap::new();
    let mut profiles = HashMap::new();
    for scope_kind in [BuiltinRegistryScope::Main, BuiltinRegistryScope::SubAgent] {
        let scope = register_named_scope(
            &registry,
            BuiltinRegistryWiring {
                task_access: task_access.clone(),
                memory_source: memory_source.clone(),
                workspace_control: workspace_control.clone(),
                skill_loader: skill_loader.clone(),
                skill_catalog: skill_catalog.clone(),
                background_source: background_source.clone(),
                // 开关关闭（默认）或 backend 未装配时不注册 Workflow 工具族。
                workflow_backend: workflow_tools.backend.clone(),
                workflow_trace: workflow_tools.trace.clone(),
                workflow_trace_content: workflow_tools.content.clone(),
            },
            scope_kind,
        );
        let profile = profile_for(scope_kind, &main_profile);
        let profile_name = match scope_kind {
            BuiltinRegistryScope::Main => ToolProfileName::new("main-full"),
            BuiltinRegistryScope::SubAgent => ToolProfileName::new("sub-agent-restricted"),
        };
        scopes.insert(scope.name().clone(), scope);
        profiles.insert(profile_name, profile);
    }
    for (role, policy) in role_policies {
        let profile =
            crate::domain::role_policy::compile_role_profile(&policy).map_err(|source| {
                BuiltinWiringError::RolePolicy {
                    role: role.clone(),
                    source,
                }
            })?;
        profiles.insert(
            crate::domain::role_policy::role_profile_name(&role),
            profile,
        );
    }
    wire_catalog_execution(registry, scopes, profiles).map_err(BuiltinWiringError::Backing)
}

/// Production Skill Catalog / Load wiring over one stateless adapter.
pub struct SkillWiring {
    catalog: Arc<dyn crate::domain::SkillCatalogPort>,
    loader: Arc<dyn crate::domain::SkillLoadPort>,
}

impl SkillWiring {
    pub fn catalog(&self) -> Arc<dyn crate::domain::SkillCatalogPort> {
        self.catalog.clone()
    }

    pub fn loader(&self) -> Arc<dyn crate::domain::SkillLoadPort> {
        self.loader.clone()
    }
}

/// Assemble both Skill ports over the same stateless filesystem adapter.
pub fn wire_skills() -> SkillWiring {
    let adapter = Arc::new(super::skill_filesystem::FilesystemSkillAdapter::default());
    SkillWiring {
        catalog: adapter.clone(),
        loader: adapter,
    }
}

/// Production Command Catalog / Router wiring over one immutable adapter.
pub struct CommandWiring {
    catalog: Arc<dyn crate::domain::CommandCatalogPort>,
    router: Arc<dyn crate::domain::CommandRouterPort>,
}

impl CommandWiring {
    pub fn catalog(&self) -> Arc<dyn crate::domain::CommandCatalogPort> {
        self.catalog.clone()
    }

    pub fn router(&self) -> Arc<dyn crate::domain::CommandRouterPort> {
        self.router.clone()
    }
}

pub fn wire_commands(
    extensions: Vec<crate::domain::CommandDescriptor>,
) -> Result<CommandWiring, crate::domain::CommandParseError> {
    let mut descriptors = builtin_command_descriptors()?;
    descriptors.extend(extensions);
    let adapter = Arc::new(super::command::CommandAdapter::try_new(descriptors)?);
    Ok(CommandWiring {
        catalog: adapter.clone(),
        router: adapter,
    })
}

fn builtin_command_descriptors(
) -> Result<Vec<crate::domain::CommandDescriptor>, crate::domain::CommandParseError> {
    use crate::domain::{CommandArgumentSchema as A, CommandMechanism as M, CommandTarget as T};
    type CommandSpec<'a> = (&'a str, &'a [&'a str], &'a str, M, T, A);
    let specs: &[CommandSpec<'_>] = &[
        (
            "help",
            &[],
            "Show available commands",
            M::SnapshotQuery,
            T::ApplicationShell,
            A::None,
        ),
        (
            "clear",
            &[],
            "Clear the current conversation",
            M::ApplicationControl,
            T::ContextManagement,
            A::None,
        ),
        (
            "compact",
            &[],
            "Compact the current conversation",
            M::ApplicationControl,
            T::ContextManagement,
            A::None,
        ),
        (
            "usage",
            &[],
            "Show current token usage",
            M::SnapshotQuery,
            T::Audit,
            A::None,
        ),
        (
            "model",
            &[],
            "Switch model",
            M::ApplicationControl,
            T::Config,
            A::OptionalText,
        ),
        (
            "think",
            &[],
            "Adjust reasoning effort level",
            M::ApplicationControl,
            T::Config,
            A::OptionalText,
        ),
        (
            "context",
            &[],
            "Show context window usage",
            M::SnapshotQuery,
            T::ContextManagement,
            A::None,
        ),
        (
            "cost",
            &[],
            "Show current token usage (legacy alias)",
            M::SnapshotQuery,
            T::Audit,
            A::None,
        ),
        (
            "config",
            &[],
            "Show configuration settings",
            M::SnapshotQuery,
            T::Config,
            A::None,
        ),
        (
            "stats",
            &[],
            "Show statistics",
            M::SnapshotQuery,
            T::Runtime,
            A::None,
        ),
        (
            "init",
            &[],
            "Initialize project",
            M::ApplicationControl,
            T::Project,
            A::OptionalText,
        ),
        (
            "session",
            &[],
            "Manage sessions",
            M::ApplicationControl,
            T::ContextManagement,
            A::OptionalText,
        ),
        (
            "resume",
            &[],
            "Resume a previous session",
            M::ApplicationControl,
            T::ContextManagement,
            A::RequiredText,
        ),
        (
            "version",
            &[],
            "Show version information",
            M::SnapshotQuery,
            T::ApplicationShell,
            A::None,
        ),
        (
            "doctor",
            &[],
            "Run system diagnostics",
            M::SnapshotQuery,
            T::ApplicationShell,
            A::None,
        ),
        (
            "reflect",
            &[],
            "Show reflection history",
            M::SnapshotQuery,
            T::Memory,
            A::OptionalPositiveUsize { default: 10 },
        ),
        (
            "reflect-now",
            &[],
            "Run reflection now",
            M::ApplicationControl,
            T::Memory,
            A::None,
        ),
        (
            "update",
            &[],
            "Update aemeath",
            M::ApplicationControl,
            T::ApplicationVersionControl,
            A::None,
        ),
        (
            "exit",
            &["quit"],
            "Exit the application",
            M::ApplicationControl,
            T::ApplicationShell,
            A::None,
        ),
    ];
    specs
        .iter()
        .map(|(name, aliases, description, mechanism, target, schema)| {
            crate::domain::CommandDescriptor::new(
                name,
                aliases,
                description,
                *mechanism,
                *target,
                schema.clone(),
            )
        })
        .collect()
}

/// #2160 D3 白名单对应的 capability 集合。
///
/// 读（Read/Grep/Glob/Skill）= Read；WebSearch/WebFetch = NetworkAccess；
/// Task 族 = TaskRead + TaskWrite；Agent = Dispatch；AskUserQuestion = Interact；
/// workflow_* = Workflow；Memory 读 = Memory；ToolSearch = ToolDiscovery。
/// **不含** Write / Execute / WorkspaceControl / All / MemoryWrite。
fn main_workflow_capabilities() -> ToolCapabilities {
    ToolCapabilities::Read
        | ToolCapabilities::NetworkAccess
        | ToolCapabilities::TaskRead
        | ToolCapabilities::TaskWrite
        | ToolCapabilities::Dispatch
        | ToolCapabilities::Interact
        | ToolCapabilities::Workflow
        | ToolCapabilities::Memory
        | ToolCapabilities::ToolDiscovery
}

#[cfg(test)]
#[path = "composition_tests.rs"]
mod tests;
