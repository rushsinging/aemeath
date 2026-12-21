use super::*;
use crate::integration_tests::application_service_contract::{request, FakeMemory, FakePrompt};
use crate::{
    ContextAppendPort, ContextApplicationService, ContextWindowPort, ReminderControlPort,
    ReminderKind,
};
use share::config::task::TaskMode;
use task::tracking::{Change, Operation, Proposal, Source, SourceKind};
use task::{TaskAccess, TaskStore};

struct Fixture {
    service: ContextApplicationService,
    holder: Arc<RwLock<Arc<CanonicalSession>>>,
    tasks: Arc<TaskStore>,
    request: ContextRequestData,
}

impl Fixture {
    async fn new(fail: bool) -> Self {
        let holder = Arc::new(RwLock::new(Arc::new(CanonicalSession::empty(
            SessionId::new("session").to_string(),
        ))));
        let tasks = Arc::new(TaskStore::new());
        let repo = CanonicalSessionRepository::new(
            holder.clone(),
            tasks.clone(),
            Arc::new(testkit::project::FixedWorkspaceWriter(workspace())),
            Arc::new(RecordingWriter {
                fail,
                ..Default::default()
            }),
            Arc::new(tokio::sync::Mutex::new(())),
        );
        let service = ContextApplicationService::new(
            Arc::new(repo),
            Arc::new(FakePrompt),
            Arc::new(FakeMemory),
        );
        let mut request = request();
        let mut config = Config::default();
        config.task.mode = TaskMode::Llm;
        request.config_snapshot = ConfigSnapshot::new(config);
        service
            .create_reminder_pipeline(request.run_id.clone(), vec![ReminderKind::task_progress()]);
        let fixture = Self {
            service,
            holder,
            tasks,
            request,
        };
        fixture.commit_goal("first").await;
        fixture
    }

    async fn commit_goal(&self, key: &str) {
        let before = self.holder.read().unwrap().clone();
        let base = self.tasks.collect_snapshot().revision();
        let proposal = Proposal {
            base,
            key: key.into(),
            changes: vec![Operation {
                source: key.into(),
                change: Change::AddGoal {
                    local: 1,
                    description: key.into(),
                    criteria: vec!["pass".into()],
                },
            }],
        };
        let sources = [Source {
            event: key.into(),
            kind: SourceKind::UserRequest,
            summary: "hidden evidence".into(),
        }];
        let seq = before.task_progress.through + 1;
        let events = self
            .tasks
            .prepare_tracking(&proposal, &sources, seq)
            .unwrap()
            .confirm()
            .unwrap();
        let snapshot = self.tasks.collect_snapshot();
        let mut progress = before.task_progress.clone();
        progress
            .record(seq, &[key.into()], snapshot.revision().get(), &events)
            .unwrap();
        let next = MainContextFactory::new(Arc::new(RecordingWriter::default()))
            .stage_task_checkpoint(&before, Some(&snapshot), progress)
            .unwrap()
            .await
            .unwrap();
        *self.holder.write().unwrap() = Arc::new(next);
    }

    async fn tail(&self, req: &ContextRequestData) -> String {
        self.service
            .build_window(req)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .text_content()
    }

    fn outcome(&self) -> ContextAppendData {
        let mut outcome = append();
        outcome.expected_revision = SessionRevision::new(self.holder.read().unwrap().revision);
        outcome.messages[0].role = share::message::Role::Assistant;
        outcome
    }
}

#[tokio::test]
async fn task_delivery_only_confirms_the_visible_prefix_at_step_commit() {
    let f = Fixture::new(false).await;
    for _ in 0..2 {
        let text = f.tail(&f.request).await;
        assert_eq!(text.matches("kind=\"task-progress\"").count(), 1, "{text}");
        assert!(text.contains("first") && !text.contains("hidden evidence"));
    }
    let outcome = f.outcome();
    f.commit_goal("second").await;
    f.service.append_and_persist(&outcome).await.unwrap();
    let after = f.holder.read().unwrap().clone();
    assert_eq!(after.task_progress.acknowledged, 1);
    assert_eq!(after.task_progress.pending.len(), 1);
    assert_eq!(after.all_persisted_steps()[0].1.len(), 2);
    let mut next = f.request.clone();
    next.step_id = RunStepId::new("next");
    let tail = f.tail(&next).await;
    assert!(
        tail.contains("second") && !tail.contains("新增目标 #1"),
        "{tail}"
    );
    assert!(tail.contains("不再作为焦点"), "{tail}");
    let mut outcome = f.outcome();
    outcome.step_id = next.step_id.clone();
    f.service.append_and_persist(&outcome).await.unwrap();
    assert_eq!(f.holder.read().unwrap().task_progress.acknowledged, 2);
    assert_eq!(f.tail(&next).await, "pending");
}

#[tokio::test]
async fn task_delivery_retries_unshown_entities_instead_of_acknowledging_the_entire_queue() {
    let f = Fixture::new(false).await;
    for id in 2..=18 {
        f.commit_goal(&format!("goal-{id:02}-{}", "验收".repeat(25)))
            .await;
    }
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..20 {
        let mut req = f.request.clone();
        req.step_id = RunStepId::new(format!("round-{round}"));
        let tail = f.tail(&req).await;
        if tail == "pending" {
            break;
        }
        assert!(
            crate::domain::estimate_tokens(&tail) <= crate::domain::REMINDER_INJECTION_TOKEN_BUDGET
        );
        for id in 2..=18 {
            if tail.contains(&format!("goal-{id:02}-")) {
                assert!(seen.insert(id), "repeated {id}");
            }
        }
        let mut outcome = f.outcome();
        outcome.step_id = req.step_id;
        f.service.append_and_persist(&outcome).await.unwrap();
        if round == 0 {
            assert!(!f.holder.read().unwrap().task_progress.pending.is_empty());
        }
    }
    assert_eq!(seen.len(), 17);
    assert_eq!(f.holder.read().unwrap().task_progress.acknowledged, 18);
}

#[tokio::test]
async fn task_delivery_keeps_unconfirmed_changes_on_cancel_error_or_insufficient_budget() {
    for fail in [true, false] {
        let f = Fixture::new(fail).await;
        let mut off = f.request.clone();
        off.config_snapshot = ConfigSnapshot::new(Config::default());
        assert_eq!(f.tail(&off).await, "pending");
        let mut tiny = f.request.clone();
        tiny.context_size = 1;
        let mut derived = f.request.clone();
        derived.sub_agent = Some(crate::domain::SubAgentPromptData {
            role: "worker".into(),
            timeout_secs: 30,
            system_suffix: None,
        });
        assert_eq!(f.tail(&derived).await, "pending");
        assert_eq!(f.tail(&tiny).await, "pending");
        assert!(f.tail(&f.request).await.contains("first"));
        let mut outcome = f.outcome();
        if !fail {
            outcome.finalize_cause = FinalizeCause::UserCancelledStep;
        }
        assert_eq!(f.service.append_and_persist(&outcome).await.is_err(), fail);
        let after = f.holder.read().unwrap().clone();
        assert_eq!(after.task_progress.acknowledged, 0);
        assert_eq!(after.task_progress.pending.len(), 1);
        if !fail {
            assert_eq!(after.all_persisted_steps()[0].1.len(), 1);
        }
        assert!(f.tail(&f.request).await.contains("first"));
    }
}
