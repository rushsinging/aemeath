//! Composition→Runtime contract tests (#1385 TaskData 8).
//!
//! Tests in this file live inside the `composition::runtime` module, giving
//! direct access to `wire_runtime_tool_assembly` and `RuntimeToolAssembly`.
//! They prove that production composition produces working catalog/execution
//! ports. The `tool_result_materializer` and `active_run` fields on
//! `RuntimeToolAssembly` are constructable but have no public functional API —
//! their wiring is verified by struct field existence only.

use std::sync::Arc;

// wire_runtime_tool_assembly, RuntimeToolAssembly, WiringMemoryPortSource, etc.
// are accessible via `super::` because this module is declared inside runtime.rs
// with `#[cfg(test)]` (which grants access to private parent items).

// ─── Test doubles: minimal, no unnecessary abstraction ────────────────

struct TestMemoryPortSource {
    memory: Arc<dyn memory::api::MemoryPort>,
}

impl tools::MemoryPortSource for TestMemoryPortSource {
    fn current(&self) -> Arc<dyn memory::api::MemoryPort> {
        self.memory.clone()
    }
}

fn noop_background_source() -> std::sync::Arc<dyn tools::BackgroundProcessAccessSource> {
    struct NoopSource;
    impl tools::BackgroundProcessAccessSource for NoopSource {
        fn current(&self) -> std::sync::Arc<dyn tools::BackgroundProcessAccess> {
            unreachable!("background source 只作注册期占位，测试不调用")
        }
    }
    std::sync::Arc::new(NoopSource)
}

/// workflow 完成防线只拦截非终态 Agent，不误伤 Bash 或已结束 Agent。
#[test]
fn agent_completion_guard_filters_only_running_agents() {
    use tools::types::background_processes::BackgroundProcessSummaryData as Summary;
    struct Access;
    impl tools::BackgroundProcessAccess for Access {
        fn list_tasks(&self) -> Vec<Summary> {
            [
                ("bgp_agent", "Agent", "backgrounded"),
                ("bgp_bash", "Bash", "backgrounded"),
                ("bgp_done", "Agent", "succeeded"),
            ]
            .into_iter()
            .map(|(task_id, tool_name, state)| Summary {
                task_id: task_id.to_owned(),
                tool_name: tool_name.to_owned(),
                state: state.to_owned(),
                goal: String::new(),
                duration_ms: None,
            })
            .collect()
        }
        fn task_status(
            &self,
            _: &str,
        ) -> Option<tools::types::background_processes::BackgroundProcessDetailData> {
            None
        }
        fn read_task_log(
            &self,
            _: &str,
            _: Option<u64>,
            _: usize,
        ) -> Option<tools::types::background_processes::BackgroundProcessLogData> {
            None
        }
        fn stop_task(
            &self,
            _: &str,
        ) -> Result<tools::types::background_processes::BackgroundProcessStopData, String> {
            unreachable!()
        }
    }
    struct Source;
    impl tools::BackgroundProcessAccessSource for Source {
        fn current(&self) -> Arc<dyn tools::BackgroundProcessAccess> {
            Arc::new(Access)
        }
    }
    let guard = super::AgentCompletionGuard {
        background: Arc::new(Source),
    };
    assert_eq!(
        workflow::WorkflowCompletionGuard::running_agent_task_ids(&guard),
        vec!["bgp_agent".to_owned()]
    );
}

fn noop_memory_source() -> Arc<dyn tools::MemoryPortSource> {
    Arc::new(TestMemoryPortSource {
        memory: Arc::new(memory::api::NoOpMemory),
    })
}

struct NeverCancelled;

#[async_trait::async_trait]
impl tools::published::execution::CancellationSignal for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
    async fn cancelled(&self) {
        std::future::pending::<()>().await
    }
    fn child_signal(&self) -> Arc<dyn tools::published::execution::CancellationSignal> {
        Arc::new(Self)
    }
}

fn cancellation() -> Arc<dyn tools::published::execution::CancellationSignal> {
    Arc::new(NeverCancelled)
}

// ─── Helpers ──────────────────────────────────────────────────────────

fn temp_workspace() -> (tempfile::TempDir, project::Workspace) {
    let temp = tempfile::tempdir().expect("create temp dir");
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).expect("create root dir");
    let wiring = project::wire_production_workspace(root, None).expect("wire workspace");
    (temp, wiring)
}

/// Returns the canonical workspace root path.
fn workspace_root(workspace: &project::Workspace) -> std::path::PathBuf {
    workspace
        .read()
        .project_identity()
        .initial_cwd
        .clone()
        .into()
}

/// Build a `ToolExecutionContext` for the given workspace and run_id.
/// The scope's `workspace_root` is set to the project's initial_cwd so
/// invocation scopes built with the same root pass the equality check
/// in `BoundExecutionContexts::resolve`.
fn tool_context(
    workspace: &project::Workspace,
    run_id: &str,
) -> tools::published::execution::ToolExecutionContext {
    let root: std::path::PathBuf = workspace_root(workspace);
    let scope =
        tools::ExecutionScope::builder(run_id, workspace.read().workspace_id(), root).build();
    let ports = tools::published::execution::ToolExecutionPorts::new(
        cancellation(),
        tools::WorkspaceReadAccess::new(workspace.read()),
        Arc::new(tools::MutexReadSet(Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::new(),
        )))),
        Arc::new(memory::api::NoOpMemory),
        Arc::new(tools::FixedGuidance {
            language: "en".to_string(),
        }),
    );
    tools::published::execution::ToolExecutionContext::new(scope, ports)
}

/// Create a temp file inside the workspace root, write content, return its path.
fn write_file_in_root(
    workspace: &project::Workspace,
    name: &str,
    content: &str,
) -> std::path::PathBuf {
    let root: std::path::PathBuf = workspace_root(workspace);
    let file_path = root.join(name);
    std::fs::write(&file_path, content).expect("write test file in workspace root");
    file_path
}

// ═══════════════════════════════════════════════════════════════════════
// Test 1: wire_runtime_tool_assembly integrates catalog/execution
// ═══════════════════════════════════════════════════════════════════════

/// Calls the private `wire_runtime_tool_assembly` — the exact function used
/// by production `from_args_with_gateways` — and verifies:
///
///   - Catalog and execution ports are populated and functional
///     (snapshot returns real built-in tools; invocation context executes).
///   - `tool_result_materializer` and `active_run` fields are constructable
///     (no public functional API — verified by struct field existence).
///
/// This is the strongest composition→runtime contract test: it exercises
/// the exact same production function that `from_args_with_gateways` calls.
///
/// Uses a temp directory for `agents_dir` injected directly into
/// `wire_runtime_tool_assembly` — no env var manipulation, no global races.
#[tokio::test]
async fn wire_runtime_tool_assembly_produces_working_catalog_and_execution() {
    let env_temp = tempfile::tempdir().expect("temp dir for agents dir");

    let (_temp, workspace) = temp_workspace();
    let task_wiring = task::wire_task();
    let memory_source = noop_memory_source();

    let snapshot = share::config::domain::snapshot::ConfigSnapshot::new(
        share::config::domain::config::Config::default(),
    );

    let assembly = super::wire_runtime_tool_assembly(
        task_wiring.access(),
        memory_source,
        workspace.control(),
        tools::composition::wire_skills().loader(),
        tools::composition::wire_skills().catalog(),
        noop_background_source(),
        &snapshot,
        env_temp.path(),
        env_temp.path(),
        "session_test",
        // 大窗口下比例收紧不生效，保持该测试原有的默认策略语义
        1_000_000,
        super::WorkflowRuntimeWiring {
            store_slot: std::sync::Arc::new(std::sync::OnceLock::new()),
            trace_content: None,
        },
    )
    .expect("wire_runtime_tool_assembly must succeed");

    // ── Both tool ports are populated (fields exist, not null) ──
    let catalog = &assembly.catalog;
    let execution = &assembly.execution;

    // ── Catalog is functional ──
    let snap = catalog
        .snapshot(
            &tools::RegistryScopeName::new("main"),
            &tools::ToolProfileName::new("main-full"),
        )
        .expect("catalog snapshot");
    let tool_names: Vec<&str> = snap.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"Bash"));
    assert!(tool_names.contains(&"Read"));

    // ── Invocation-scoped context + execution works ──
    let ctx = tool_context(&workspace, "run-assembly");

    let file_path = write_file_in_root(&workspace, "assembly.txt", "assembly test content");
    let root: std::path::PathBuf = workspace_root(&workspace);

    let scope =
        tools::ExecutionScope::builder("run-assembly", workspace.read().workspace_id(), root)
            .build();
    let invocation = tools::published::execution::ToolInvocation::new(
        "Read",
        serde_json::json!({"file_path": file_path.to_string_lossy()}),
        scope,
    );
    let outcome = execution.execute(invocation, &ctx).await;
    assert!(
        outcome.is_success(),
        "execution via assembly must succeed, got: {:?}",
        outcome
    );

    // ── tool_result_materializer and active_run are constructable ──
    // ToolResultMaterializer and ActiveRunRegistry have no public functional
    // query API. Their wiring is verified by struct field existence:
    // the fields are `Arc<T>` and the assembly constructs them without error.
    let _ = &assembly.tool_result_materializer;
    let _ = &assembly.active_run;
}

// ═══════════════════════════════════════════════════════════════════════
// Test 2: Production catalog includes both Main and SubAgent scopes
// ═══════════════════════════════════════════════════════════════════════

/// Verifies that `wire_builtin_catalog_execution` registers tools in both
/// `main` and `sub-agent` scopes, and that the sub-agent scope has a
/// restricted profile (no agent-dispatch tools like TaskCreate).
#[tokio::test]
async fn production_catalog_has_both_main_and_sub_agent_scopes() {
    let (_temp, workspace) = temp_workspace();
    let task_wiring = task::wire_task();
    let tools_wiring = tools::composition::wire_builtin_catalog_execution(
        task_wiring.access(),
        noop_memory_source(),
        workspace.control(),
        tools::composition::wire_skills().loader(),
        tools::composition::wire_skills().catalog(),
        noop_background_source(),
        Default::default(),
        Vec::new(),
    )
    .expect("wire_builtin_catalog_execution");

    let catalog = tools_wiring.catalog();

    // Main scope: full capabilities, includes agent-dispatch tools.
    let main_snapshot = catalog
        .snapshot(
            &tools::RegistryScopeName::new("main"),
            &tools::ToolProfileName::new("main-full"),
        )
        .expect("main snapshot");
    let main_names: Vec<&str> = main_snapshot
        .tools
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    // TaskCreate (Main-only, Caps::TaskWrite) is an agent-dispatch tool
    // that must appear in the main scope.
    assert!(
        main_names.contains(&"TaskCreate"),
        "main scope must include TaskCreate (agent-dispatch), got: {main_names:?}"
    );

    // Sub-agent scope: restricted, excludes agent-dispatch.
    let sub_snapshot = catalog
        .snapshot(
            &tools::RegistryScopeName::new("sub-agent"),
            &tools::ToolProfileName::new("sub-agent-restricted"),
        )
        .expect("sub-agent snapshot");
    let sub_names: Vec<&str> = sub_snapshot.tools.iter().map(|t| t.name.as_str()).collect();

    assert!(
        !sub_names.contains(&"TaskCreate"),
        "sub-agent scope must exclude TaskCreate, got: {sub_names:?}"
    );
    assert!(
        sub_names.contains(&"Bash"),
        "sub-agent scope must include Bash"
    );
    assert!(
        sub_names.contains(&"Read"),
        "sub-agent scope must include Read"
    );
}

/// Role policies passed to `wire_builtin_catalog_execution` must surface as
/// queryable `role:<name>` profiles that narrow the sub-agent catalog.
#[tokio::test]
async fn role_policies_surface_as_role_profiles() {
    let (_temp, workspace) = temp_workspace();
    let task_wiring = task::wire_task();
    let role_policies = vec![(
        "explorer".to_string(),
        share::config::RolePolicyConfig {
            capabilities: vec!["Read".to_string(), "NetworkAccess".to_string()],
        },
    )];
    let tools_wiring = tools::composition::wire_builtin_catalog_execution(
        task_wiring.access(),
        noop_memory_source(),
        workspace.control(),
        tools::composition::wire_skills().loader(),
        tools::composition::wire_skills().catalog(),
        noop_background_source(),
        Default::default(),
        role_policies,
    )
    .expect("wire_builtin_catalog_execution");

    let catalog = tools_wiring.catalog();
    let snapshot = catalog
        .snapshot(
            &tools::RegistryScopeName::new("sub-agent"),
            &tools::ToolProfileName::new("role:explorer"),
        )
        .expect("role:explorer snapshot");
    let names: Vec<&str> = snapshot.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"Read"),
        "explorer must see Read, got: {names:?}"
    );
    assert!(names.contains(&"Grep"), "explorer must see Grep");
    assert!(
        !names.contains(&"Write"),
        "explorer must not see Write, got: {names:?}"
    );
    assert!(
        !names.contains(&"Agent"),
        "explorer must not see Agent, got: {names:?}"
    );
    assert!(
        !names.contains(&"TaskCreate"),
        "explorer must not see TaskCreate, got: {names:?}"
    );
}

/// A role policy naming an unknown capability must fail wiring loudly instead
/// of silently producing a broken profile.
#[tokio::test]
async fn role_policy_with_unknown_capability_fails_wiring() {
    let (_temp, workspace) = temp_workspace();
    let task_wiring = task::wire_task();
    let role_policies = vec![(
        "ghost".to_string(),
        share::config::RolePolicyConfig {
            capabilities: vec!["NotACapability".to_string()],
        },
    )];
    let result = tools::composition::wire_builtin_catalog_execution(
        task_wiring.access(),
        noop_memory_source(),
        workspace.control(),
        tools::composition::wire_skills().loader(),
        tools::composition::wire_skills().catalog(),
        noop_background_source(),
        Default::default(),
        role_policies,
    );
    assert!(result.is_err(), "unknown tool name must fail wiring");
}

#[test]
fn startup_model_override_prefers_cli_over_session() {
    assert_eq!(
        super::startup_model_override(Some("cli/model"), Some("session/model"),),
        Some("cli/model")
    );
}

#[test]
fn startup_model_override_uses_session_when_cli_absent() {
    assert_eq!(
        super::startup_model_override(None, Some("session/model")),
        Some("session/model")
    );
}

#[test]
fn startup_model_override_ignores_blank_session_model() {
    assert_eq!(super::startup_model_override(None, Some("  ")), None);
    assert_eq!(
        super::startup_model_override(Some(""), Some("session/model")),
        Some("session/model")
    );
}
