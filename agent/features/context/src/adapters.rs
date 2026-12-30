use std::sync::Arc;

pub(crate) mod accepted_input_ledger;
mod atomic_blob_session;
mod atomic_blob_session_management;
mod canonical_session;
pub(crate) mod compact_summary;
pub(crate) mod constants;
mod dataset_session_management;
mod dataset_session_reader;
mod dataset_session_writer;
mod in_memory_session;
pub mod memory_injection;
pub mod prompt;
mod prompt_source;
pub(crate) mod session_legacy_workspace;
#[cfg(test)]
mod session_lifecycle;
mod skill_prompt_source;
mod system_prompt;
#[cfg(test)]
#[path = "adapters/system_prompt_tests.rs"]
mod system_prompt_tests;
pub(crate) mod tool_receipt_ledger;

pub(crate) use atomic_blob_session::AtomicBlobSessionStore;
pub use atomic_blob_session_management::AtomicBlobSessionManagement;
#[cfg(test)]
pub(crate) use canonical_session::CanonicalSessionRepository;
pub(crate) use canonical_session::CanonicalSessionWriter;
pub use canonical_session::{
    MainContextFactory, NoOpCanonicalSessionWriter, SessionMutationGate, SubRunContextFactory,
    SubRunOriginData,
};
pub use dataset_session_management::DatasetSessionManagement;
pub(crate) use dataset_session_reader::DatasetSessionReader;
pub use dataset_session_writer::DatasetCanonicalSessionWriter;
pub(crate) use in_memory_session::InMemorySessionRepository;
pub(crate) use memory_injection::{CommittedMemoryRetrieveAdapter, NoOpContextMemorySource};
pub use prompt_source::BaselinePromptSource;
pub use session_legacy_workspace::decode as decode_session;
pub(crate) use session_legacy_workspace::LegacySessionDecoder;
#[cfg(test)]
pub(crate) use session_lifecycle::capture as capture_session_lifecycle;
#[cfg(test)]
pub(crate) use skill_prompt_source::skill_prompt_budget;
pub(crate) use skill_prompt_source::SkillPromptSource;
pub use skill_prompt_source::WorkspaceSkillQueryFactory;
pub use system_prompt::{SessionPromptInputsData, SystemPromptAssembly};

/// 会话管理装配入口（#1863 F 项遗留 + 测试替身通道）：blob 端口 → SessionManagementPort。
pub fn wire_session_management(
    blob: std::sync::Arc<dyn storage::AtomicBlobPort>,
) -> std::sync::Arc<dyn crate::ports::SessionManagementPort> {
    std::sync::Arc::new(AtomicBlobSessionManagement::new(blob))
}

pub fn wire_isolated_context(session_id: &str) -> crate::ports::ContextPorts {
    let repository = Arc::new(InMemorySessionRepository::new());
    repository.seed(
        &crate::domain::SessionId::new(session_id),
        crate::domain::SessionRevision::new(0),
        Vec::new(),
        None,
    );
    crate::ports::ContextPorts::from_service(Arc::new(
        crate::application::ContextApplicationService::new(
            repository,
            Arc::new(BaselinePromptSource::new(Arc::new(
                SystemPromptAssembly::new(None),
            ))),
            Arc::new(NoOpContextMemorySource),
        ),
    ))
}

/// Build an isolated (in-memory) context whose prompt source is the
/// skill-aware [`SkillPromptSource`].
///
/// Unlike [`wire_isolated_context`], the prompt pipeline lists metadata through the
/// injected [`tools::published::skill::SkillCatalogPort`] and [`SkillQueryFactory`].
pub(crate) fn wire_isolated_context_with_skill(
    session_id: &str,
    catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    query_factory: Arc<dyn crate::ports::SkillQueryFactory>,
) -> crate::ports::ContextPorts {
    let repository = Arc::new(InMemorySessionRepository::new());
    repository.seed(
        &crate::domain::SessionId::new(session_id),
        crate::domain::SessionRevision::new(0),
        Vec::new(),
        None,
    );
    crate::ports::ContextPorts::from_service(Arc::new(
        crate::application::ContextApplicationService::new(
            repository,
            Arc::new(SkillPromptSource::new(
                catalog,
                query_factory,
                Arc::new(SystemPromptAssembly::new(None)),
            )),
            Arc::new(NoOpContextMemorySource),
        ),
    ))
}

/// Build an isolated (in-memory) context whose skill queries resolve against
/// the given workspace read view.
///
/// Unlike [`wire_isolated_context_with_skill`], callers pass only the workspace
/// port; the concrete [`WorkspaceSkillQueryFactory`] construction stays inside
/// the Context adapters so consumers never assemble cross-BC concrete types.
pub fn wire_isolated_context_with_workspace_skills(
    session_id: &str,
    catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    workspace: Arc<dyn project::WorkspaceReader>,
) -> crate::ports::ContextPorts {
    wire_isolated_context_with_skill(
        session_id,
        catalog,
        Arc::new(WorkspaceSkillQueryFactory::new(workspace)),
    )
}
