use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use context::SessionManagementPort;
use share::session_types::ProjectIdentityData;

use crate::application::client::{SessionSwitchCoordinator, SessionSwitchCoordinatorBuilder};

#[derive(Clone)]
struct TestMemoryOpener;

#[async_trait::async_trait]
impl memory::api::MemoryOpener for TestMemoryOpener {
    async fn open_memory(
        &self,
        _key: &memory::api::ProjectMemoryKey,
        _config: &share::config::MemoryConfig,
    ) -> Result<Arc<dyn memory::api::MemoryPort>, memory::api::MemoryOpenerError> {
        Ok(Arc::new(memory::api::NoOpMemory))
    }

    fn boxed_clone(&self) -> Box<dyn memory::api::MemoryOpener> {
        Box::new(self.clone())
    }
}

pub(crate) fn build_coordinator(
    session_management: Arc<dyn SessionManagementPort>,
    mut initial_session: context::session::CanonicalSession,
) -> Arc<SessionSwitchCoordinator> {
    let workspace = project::wire_production_workspace(std::env::current_dir().unwrap(), None)
        .expect("workspace 初始化成功");
    let persist = workspace.persist();
    if initial_session.workspace_snapshot().is_none() {
        initial_session.capture_workspace(persist.snapshot());
    }
    let config = Arc::new(config::ConfigAppService::with_global_path(
        Some(&workspace.read().initial_cwd()),
        std::path::PathBuf::from("/nonexistent/test-isolated-config.json"),
    ));
    let task_store = Arc::new(task::TaskStore::new());
    let context_factory = Arc::new(
        context::MainContextFactory::new(Arc::new(context::NoOpCanonicalSessionWriter))
            .with_persistence(task_store.clone(), persist.clone()),
    );
    Arc::new(SessionSwitchCoordinator::assemble(
        SessionSwitchCoordinatorBuilder {
            workspace_read: workspace.read(),
            workspace_persist: persist,
            task_restore: Arc::new(task::TaskRestoreAccessAdapter::new(task_store)),
            config_reader: config.clone(),
            config_participant: config,
            memory_opener: Box::new(TestMemoryOpener),
            session_management,
            initial_session,
            initial_memory: Arc::new(memory::api::NoOpMemory),
            context_factory,
        },
    ))
}

pub(crate) fn existing_session(id: &str, revision: u64) -> context::session::CanonicalSession {
    let mut session = context::session::CanonicalSession::fixture(id);
    session.revision = revision;
    session
}

pub(crate) async fn record_first_input(
    coordinator: &SessionSwitchCoordinator,
    session_id: &str,
) -> Result<
    context::context_port::SessionAppendReceiptData,
    context::context_port::AcceptedInputError,
> {
    use sdk::RunId;
    use share::ids::{InteractionRequestId, RunStepId, SessionId};
    coordinator
        .committed_context()
        .append
        .append_accepted_input(&context::context_port::AcceptedInputAppendData {
            session_id: SessionId::new(session_id),
            run_id: RunId::new("run-1"),
            step_id: RunStepId::new("step-1"),
            source_request_id: InteractionRequestId::new("request-1"),
            messages: vec![share::message::Message::user("first input")],
        })
        .await
}

#[derive(Clone, Debug)]
pub(crate) enum InjectedFailure {
    NotFound,
    ProjectMismatch,
    Storage(String),
}

impl InjectedFailure {
    fn into_error(self, id: &str) -> context::SessionManagementError {
        match self {
            Self::NotFound => context::SessionManagementError::NotFound(id.to_owned()),
            Self::ProjectMismatch => {
                context::SessionManagementError::ProjectMismatch(id.to_owned())
            }
            Self::Storage(message) => context::SessionManagementError::Storage(message),
        }
    }
}

#[derive(Clone)]
pub(crate) struct BlockingUpdate {
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

impl BlockingUpdate {
    pub(crate) async fn wait_entered(&self) {
        let permit = self
            .entered
            .acquire()
            .await
            .expect("blocking update entered semaphore");
        permit.forget();
    }

    pub(crate) fn release(&self) {
        self.release.add_permits(1);
    }
}

#[derive(Clone)]
pub(crate) struct DiskSessionManagement {
    inner: Arc<DiskInner>,
}

struct DiskInner {
    sessions: Mutex<HashMap<String, context::session::CanonicalSession>>,
    updates: Mutex<Vec<(String, context::session::SessionMetadata)>>,
    loads: Mutex<Vec<String>>,
    fail_loads: Mutex<VecDeque<InjectedFailure>>,
    fail_updates: Mutex<VecDeque<InjectedFailure>>,
    block_update: Mutex<Option<BlockingUpdate>>,
    load_id_override: Mutex<Option<String>>,
}

impl DiskSessionManagement {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(DiskInner {
                sessions: Mutex::new(HashMap::new()),
                updates: Mutex::new(Vec::new()),
                loads: Mutex::new(Vec::new()),
                fail_loads: Mutex::new(VecDeque::new()),
                fail_updates: Mutex::new(VecDeque::new()),
                block_update: Mutex::new(None),
                load_id_override: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn insert(&self, session: context::session::CanonicalSession) {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .insert(session.id.clone(), session);
    }

    pub(crate) fn insert_raw(&self, key: &str, session: context::session::CanonicalSession) {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .insert(key.to_owned(), session);
    }

    pub(crate) fn stored(&self, id: &str) -> Option<context::session::CanonicalSession> {
        self.inner.sessions.lock().unwrap().get(id).cloned()
    }

    pub(crate) fn updates(&self) -> Vec<(String, context::session::SessionMetadata)> {
        self.inner.updates.lock().unwrap().clone()
    }

    pub(crate) fn loads(&self) -> Vec<String> {
        self.inner.loads.lock().unwrap().clone()
    }

    pub(crate) fn fail_next_load(&self, failure: InjectedFailure) {
        self.inner.fail_loads.lock().unwrap().push_back(failure);
    }

    pub(crate) fn fail_next_update(&self, failure: InjectedFailure) {
        self.inner.fail_updates.lock().unwrap().push_back(failure);
    }

    pub(crate) fn block_next_update(&self) -> BlockingUpdate {
        let block = BlockingUpdate {
            entered: Arc::new(tokio::sync::Semaphore::new(0)),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
        };
        *self.inner.block_update.lock().unwrap() = Some(block.clone());
        block
    }

    pub(crate) fn override_next_load_id(&self, id: &str) {
        *self.inner.load_id_override.lock().unwrap() = Some(id.to_owned());
    }

    fn update_item(session: &context::session::CanonicalSession) -> sdk::SessionItemList {
        sdk::SessionItemList {
            id: session.id.clone(),
            title: session.metadata.title.clone(),
            project: session.metadata.project.clone(),
            model: session.metadata.model.clone(),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            message_count: 0,
            preview: None,
            summary: String::new(),
        }
    }
}

#[async_trait::async_trait]
impl SessionManagementPort for DiskSessionManagement {
    async fn load_for_project(
        &self,
        id: &str,
        _project: &ProjectIdentityData,
    ) -> Result<context::session::CanonicalSession, context::SessionManagementError> {
        self.inner.loads.lock().unwrap().push(id.to_owned());
        if let Some(failure) = self.inner.fail_loads.lock().unwrap().pop_front() {
            return Err(failure.into_error(id));
        }
        let override_id = self.inner.load_id_override.lock().unwrap().take();
        let stored = self.inner.sessions.lock().unwrap().get(id).cloned();
        match (stored, override_id) {
            (Some(mut session), Some(override_id)) => {
                session.id = override_id;
                Ok(session)
            }
            (Some(session), None) => Ok(session),
            (None, _) => Err(context::SessionManagementError::NotFound(id.to_owned())),
        }
    }

    async fn load_for_resume(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<context::session::SessionResumeLoad, context::SessionManagementError> {
        let active_session = self.load_for_project(id, project).await?;
        let display_history = Some(context::DisplayHistoryStepIndexData::fixture(
            id,
            active_session.revision,
            vec![("run", "step", "member", 3)],
        ));
        Ok(context::session::SessionResumeLoad {
            active_session,
            display_history,
        })
    }

    async fn list_for_project(
        &self,
        _project: &ProjectIdentityData,
    ) -> Result<Vec<sdk::SessionItemList>, context::SessionManagementError> {
        Ok(self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(Self::update_item)
            .collect())
    }

    async fn export_for_project(
        &self,
        _id: &str,
        _project: &ProjectIdentityData,
    ) -> Result<Vec<u8>, context::SessionManagementError> {
        Err(context::SessionManagementError::Storage(
            "unused".to_owned(),
        ))
    }

    async fn import_for_project(
        &self,
        _bytes: &[u8],
        _project: &ProjectIdentityData,
    ) -> Result<sdk::SessionItemList, context::SessionManagementError> {
        Err(context::SessionManagementError::Storage(
            "unused".to_owned(),
        ))
    }

    async fn update_metadata_for_project(
        &self,
        id: &str,
        _project: &ProjectIdentityData,
        expected_revision: u64,
        update: context::session::SessionMetadata,
    ) -> Result<context::session::CanonicalSession, context::SessionManagementError> {
        if let Some(failure) = self.inner.fail_updates.lock().unwrap().pop_front() {
            return Err(failure.into_error(id));
        }
        let blocking = self.inner.block_update.lock().unwrap().take();
        if let Some(blocking) = blocking {
            blocking.entered.add_permits(1);
            let permit = blocking
                .release
                .acquire()
                .await
                .expect("blocking update release semaphore");
            permit.forget();
        }
        let mut sessions = self.inner.sessions.lock().unwrap();
        let Some(session) = sessions.get_mut(id) else {
            return Err(context::SessionManagementError::NotFound(id.to_owned()));
        };
        if session.id != id || session.revision != expected_revision {
            return Err(context::SessionManagementError::Storage(
                "revision mismatch".into(),
            ));
        }
        session.metadata = update.clone();
        session.updated_at = "2026-12-23T00:00:00Z".to_owned();
        session.revision += 1;
        let item = session.clone();
        drop(sessions);
        self.inner
            .updates
            .lock()
            .unwrap()
            .push((id.to_owned(), update));
        Ok(item)
    }

    async fn delete_for_project(
        &self,
        id: &str,
        _project: &ProjectIdentityData,
    ) -> Result<(), context::SessionManagementError> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| context::SessionManagementError::NotFound(id.to_owned()))
    }
}
