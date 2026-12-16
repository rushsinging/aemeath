use super::coordinator::{
    ActivityChangePublisher, ActivityClock, ActivityCoordinator, ActivityIdSource,
    ActivityTerminal, StartActivity, UpdateActivity,
};
use super::model::{ActivityDetail, ActivityKind, ActivitySource, RunPhaseKind, RunPurpose};
use sdk::{ActivityAudienceView, ActivityId, ActivitySnapshotView, RunId};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct FixedActivityIdState {
    next: u64,
}

#[derive(Clone, Default)]
struct FixedActivityIdSource(Arc<Mutex<FixedActivityIdState>>);

#[derive(Clone)]
struct FixedActivityClock(Arc<Mutex<u64>>);

impl FixedActivityClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(1_000)))
    }

    fn advance_ms(&self, elapsed_ms: u64) {
        *self.0.lock().expect("fixed clock lock") += elapsed_ms;
    }
}

impl ActivityClock for FixedActivityClock {
    fn now_monotonic_ms(&self) -> u64 {
        *self.0.lock().expect("fixed clock lock")
    }

    fn now_unix_ms(&self) -> u64 {
        self.now_monotonic_ms()
    }
}

impl ActivityIdSource for FixedActivityIdSource {
    fn next_activity_id(&self) -> ActivityId {
        let mut state = self.0.lock().expect("fixed activity id lock");
        state.next += 1;
        ActivityId::new(format!("activity-from-test-{}", state.next))
    }
}

fn coordinator() -> (ActivityCoordinator, FixedActivityClock) {
    let clock = FixedActivityClock::new();
    let coordinator = ActivityCoordinator::new(
        RunId::new("run-1"),
        Arc::new(clock.clone()),
        Arc::new(FixedActivityIdSource::default()),
    );
    (coordinator, clock)
}

fn start_tool() -> StartActivity {
    StartActivity {
        run_step_id: None,
        parent_activity_id: None,
        source: ActivitySource::Run,
        kind: ActivityKind::Run,
        detail: ActivityDetail::Run {
            purpose: RunPurpose::Main,
        },
        audience: ActivityAudienceView::User,
    }
}

#[test]
fn live_hook_parent_starts_and_returns_run_root_when_no_phase_exists() {
    let (coordinator, _) = coordinator();

    let parent_id = coordinator
        .live_hook_parent_id()
        .expect("hook parent from run root");
    let parent = coordinator
        .snapshot()
        .find(&parent_id)
        .expect("run root activity")
        .clone();

    assert_eq!(parent.kind, sdk::ActivityKindView::Run);
    assert_eq!(parent.state, sdk::ActivityStateView::Running);
}

#[test]
fn start_assigns_identity_and_revision_one() {
    let (coordinator, _) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");
    let observation = coordinator
        .snapshot()
        .activities
        .into_iter()
        .find(|activity| activity.id == activity_id)
        .expect("started activity");

    assert_eq!(observation.revision, 1);
    assert_eq!(observation.state, sdk::ActivityStateView::Running);
    assert_eq!(
        observation.timing,
        sdk::ActivityTimingView {
            total_elapsed_ms: 0,
            active_elapsed_ms: 0,
            state_elapsed_ms: 0,
            started_at_unix_ms: Some(1_000),
            finished_at_unix_ms: None,
        }
    );
}

#[test]
fn update_replaces_detail_and_advances_revision() {
    let (coordinator, _) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");

    coordinator
        .update(UpdateActivity {
            activity_id: activity_id.clone(),
            detail: Some(ActivityDetail::Model {
                model: "test-model".to_string(),
                attempt: 2,
                stream: sdk::ModelStreamStateView::Retrying,
            }),
        })
        .expect("update activity");

    let observation = coordinator
        .snapshot()
        .find(&activity_id)
        .expect("updated activity")
        .clone();
    assert_eq!(observation.revision, 2);
    assert_eq!(
        observation.detail,
        sdk::ActivityDetailView::Model {
            model: "test-model".to_string(),
            attempt: 2,
            stream: sdk::ModelStreamStateView::Retrying,
        }
    );
}

#[test]
fn waiting_pauses_active_time_but_total_time_continues() {
    let (coordinator, clock) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");
    clock.advance_ms(2_000);
    coordinator
        .wait(UpdateActivity {
            activity_id: activity_id.clone(),
            detail: None,
        })
        .expect("wait activity");
    clock.advance_ms(3_000);

    let observation = coordinator
        .snapshot()
        .activities
        .into_iter()
        .find(|activity| activity.id == activity_id)
        .expect("waiting activity");
    assert_eq!(observation.state, sdk::ActivityStateView::Waiting);
    assert_eq!(observation.timing.total_elapsed_ms, 5_000);
    assert_eq!(observation.timing.active_elapsed_ms, 2_000);
}

#[test]
fn finish_freezes_timing_and_terminal_state() {
    let (coordinator, clock) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");
    clock.advance_ms(2_000);
    coordinator
        .finish(activity_id.clone(), ActivityTerminal::Succeeded)
        .expect("finish activity");
    clock.advance_ms(3_000);

    let observation = coordinator
        .snapshot()
        .activities
        .into_iter()
        .find(|activity| activity.id == activity_id)
        .expect("finished activity");
    assert_eq!(observation.state, sdk::ActivityStateView::Succeeded);
    assert_eq!(observation.timing.total_elapsed_ms, 2_000);
    assert_eq!(observation.timing.active_elapsed_ms, 2_000);
    assert_eq!(observation.timing.finished_at_unix_ms, Some(3_000));
}

#[test]
fn close_run_never_converts_live_activity_to_success() {
    let (coordinator, _) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");
    coordinator.close_run(ActivityTerminal::Terminated);

    let observation = coordinator
        .snapshot()
        .activities
        .into_iter()
        .find(|activity| activity.id == activity_id)
        .expect("closed activity");
    assert_eq!(observation.state, sdk::ActivityStateView::Terminated);
}

#[test]
fn closed_run_rejects_new_activity_even_without_a_retained_root() {
    let (coordinator, _) = coordinator();
    coordinator.close_run(ActivityTerminal::Failed);
    assert!(matches!(
        coordinator.start(start_tool()),
        Err(super::ActivityError::RunClosed)
    ));
    assert!(matches!(
        coordinator.live_hook_parent_id(),
        Err(super::ActivityError::RunClosed)
    ));
    assert_eq!(coordinator.snapshot().revision, 0);
}

#[test]
fn closed_run_never_publishes_a_live_root_for_late_observers() {
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-closed"),
        Arc::new(FixedActivityClock::new()),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher.clone()),
        RunPurpose::Main,
    );
    let observer = coordinator.clone();
    let root = coordinator.live_hook_parent_id().unwrap();
    coordinator
        .start_hook_dispatch(
            sdk::RunStepId::new_v7(),
            root,
            sdk::HookPointView::SubRunStart,
            "hook".to_owned(),
            1,
        )
        .unwrap();
    let before_close = publisher.snapshot_count();
    coordinator.close_run(ActivityTerminal::Terminated);

    assert!(observer.live_hook_parent_id().is_err());
    assert!(observer.start(start_tool()).is_err());
    coordinator.close_run(ActivityTerminal::Terminated);
    assert_eq!(publisher.snapshot_count(), before_close + 1);
    let snapshot = publisher.last_snapshot().unwrap();
    assert_eq!(snapshot.activities.len(), 2);
    assert!(snapshot
        .activities
        .iter()
        .all(|activity| activity.state == sdk::ActivityStateView::Terminated));
}

#[test]
fn terminal_activity_rejects_conflicting_update() {
    let (coordinator, _) = coordinator();
    let activity_id = coordinator.start(start_tool()).expect("start activity");
    coordinator
        .finish(activity_id.clone(), ActivityTerminal::Succeeded)
        .expect("finish activity");

    let error = coordinator
        .wait(UpdateActivity {
            activity_id,
            detail: None,
        })
        .expect_err("terminal update must fail");
    assert!(error.to_string().contains("终态"));
}

#[test]
fn duplicate_live_source_is_rejected() {
    let (coordinator, _) = coordinator();
    coordinator.start(start_tool()).expect("first activity");

    let error = coordinator
        .start(start_tool())
        .expect_err("duplicate live source must fail");
    assert!(error.to_string().contains("同一来源"));
}

#[test]
fn parent_activity_must_exist_and_be_live() {
    let (coordinator, _) = coordinator();
    let missing_parent_id = ActivityId::new("missing-parent");
    let child_step_id = sdk::RunStepId::new_v7();
    let mut child = start_tool();
    child.source = ActivitySource::RunStep(child_step_id.clone());
    child.run_step_id = Some(child_step_id);
    child.parent_activity_id = Some(missing_parent_id);

    let error = coordinator
        .start(child)
        .expect_err("missing parent must fail");
    assert!(error.to_string().contains("父节点不存在"));
}

#[test]
fn source_run_step_must_match_activity_run_step() {
    let (coordinator, _) = coordinator();
    let source_step_id = sdk::RunStepId::new_v7();
    let command_step_id = sdk::RunStepId::new_v7();
    let command = StartActivity {
        run_step_id: Some(command_step_id),
        parent_activity_id: None,
        source: ActivitySource::RunStep(source_step_id),
        kind: ActivityKind::RunPhase(RunPhaseKind::PreparingContext),
        detail: ActivityDetail::Phase(RunPhaseKind::PreparingContext),
        audience: ActivityAudienceView::User,
    };

    let error = coordinator
        .start(command)
        .expect_err("mismatched step identity must fail");
    assert!(error.to_string().contains("Step 不匹配"));
}

#[test]
fn snapshot_is_parent_before_child_and_then_start_order() {
    let (coordinator, _) = coordinator();
    let root_id = coordinator.start(start_tool()).expect("start root");
    let child_step_id = sdk::RunStepId::new_v7();
    let child_id = coordinator
        .start(StartActivity {
            run_step_id: Some(child_step_id.clone()),
            parent_activity_id: Some(root_id.clone()),
            source: ActivitySource::RunStep(child_step_id),
            kind: ActivityKind::RunPhase(RunPhaseKind::PreparingContext),
            detail: ActivityDetail::Phase(RunPhaseKind::PreparingContext),
            audience: ActivityAudienceView::User,
        })
        .expect("start child");

    let snapshot = coordinator.snapshot();
    assert_eq!(snapshot.run_id, RunId::new("run-1"));
    assert_eq!(snapshot.revision, 2);
    assert_eq!(snapshot.activities[0].id, root_id);
    assert_eq!(snapshot.activities[1].id, child_id);
}

#[derive(Clone, Default)]
pub(super) struct RecordingActivityPublisher {
    snapshots: Arc<Mutex<Vec<ActivitySnapshotView>>>,
}

impl RecordingActivityPublisher {
    pub(super) fn snapshot_count(&self) -> usize {
        self.snapshots
            .lock()
            .expect("activity snapshots lock")
            .len()
    }

    pub(super) fn last_snapshot(&self) -> Option<ActivitySnapshotView> {
        self.snapshots
            .lock()
            .expect("activity snapshots lock")
            .last()
            .cloned()
    }
}

impl ActivityChangePublisher for RecordingActivityPublisher {
    fn publish_snapshot(&self, snapshot: ActivitySnapshotView) {
        self.snapshots
            .lock()
            .expect("activity snapshots lock")
            .push(snapshot);
    }
}

#[test]
fn heartbeat_snapshot_keeps_business_revision_and_refreshes_root_total() {
    let clock = FixedActivityClock::new();
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-heartbeat"),
        Arc::new(clock.clone()),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher),
        RunPurpose::Main,
    );
    coordinator.start(start_tool()).expect("start activity");
    let business_revision = coordinator.snapshot().revision;
    clock.advance_ms(2_000);

    let first = coordinator.heartbeat_snapshot();
    clock.advance_ms(1_000);
    let second = coordinator.heartbeat_snapshot();

    assert_eq!(first.revision, business_revision);
    assert_eq!(second.revision, business_revision);
    assert_eq!(first.heartbeat_sequence, 1);
    assert_eq!(second.heartbeat_sequence, 2);
    assert_eq!(first.activities[0].timing.total_elapsed_ms, 2_000);
    assert_eq!(second.activities[0].timing.total_elapsed_ms, 3_000);
}

#[test]
fn snapshot_retains_a_bounded_terminal_history() {
    let (coordinator, _) = coordinator();

    for index in 0..80 {
        let activity_id = coordinator
            .start(StartActivity {
                run_step_id: None,
                parent_activity_id: None,
                source: ActivitySource::Compaction(ActivityId::new(format!("source-{index}"))),
                kind: ActivityKind::Compaction,
                detail: ActivityDetail::Compact {
                    stage: sdk::CompactStageView::Preparing,
                    work: sdk::CompactWorkView::Indeterminate,
                },
                audience: ActivityAudienceView::User,
            })
            .expect("start retained activity");
        coordinator
            .finish(activity_id, ActivityTerminal::Succeeded)
            .expect("finish retained activity");
    }

    let snapshot = coordinator.snapshot();
    assert_eq!(snapshot.activities.len(), 64);
    assert!(snapshot
        .activities
        .iter()
        .all(|activity| activity.state == sdk::ActivityStateView::Succeeded));
}

#[test]
fn coordinator_publishes_snapshot_instead_of_changed_event_after_mutation() {
    let clock = FixedActivityClock::new();
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-publish"),
        Arc::new(clock),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher.clone()),
        RunPurpose::Main,
    );

    coordinator.start(start_tool()).expect("start activity");

    let snapshots = publisher.snapshots.lock().expect("snapshots lock");
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].revision, 1);
    assert_eq!(snapshots[0].heartbeat_sequence, 0);
}

#[test]
fn coordinator_source_keeps_structured_activity_diagnostic_fields_without_payloads() {
    let source = include_str!("coordinator.rs");
    for field in [
        "activity_change change={:?} run_id={} activity_id={} source={:?} kind={:?} state={:?} revision={} total_elapsed_ms={} active_elapsed_ms={} state_elapsed_ms={}",
        "[ACTIVITY_TIMING] runtime_snapshot run_id={} snapshot_revision={} heartbeat_sequence={} activity_count={} root_activity_id={} root_revision={} total_elapsed_ms={}",
    ] {
        assert!(source.contains(field), "missing activity diagnostic: {field}");
    }
    for sensitive in ["raw_args", "stdout", "response="] {
        assert!(
            !source.contains(sensitive),
            "activity diagnostics must not log payload field {sensitive}"
        );
    }
}

#[test]
fn coordinator_publishes_complete_change_after_each_successful_mutation() {
    let clock = FixedActivityClock::new();
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-publish"),
        Arc::new(clock.clone()),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher.clone()),
        RunPurpose::Main,
    );

    let activity_id = coordinator.start(start_tool()).expect("start activity");
    coordinator
        .wait(UpdateActivity {
            activity_id: activity_id.clone(),
            detail: None,
        })
        .expect("wait activity");
    coordinator
        .resume(UpdateActivity {
            activity_id: activity_id.clone(),
            detail: None,
        })
        .expect("resume activity");
    coordinator
        .finish(activity_id.clone(), ActivityTerminal::Succeeded)
        .expect("finish activity");

    let snapshots = publisher.snapshots.lock().expect("activity snapshots lock");
    assert_eq!(snapshots.len(), 4);
    assert_eq!(snapshots[0].revision, 1);
    assert_eq!(snapshots[1].revision, 2);
    assert_eq!(
        snapshots[1].activities[0].state,
        sdk::ActivityStateView::Waiting
    );
    assert_eq!(snapshots[2].revision, 3);
    assert_eq!(
        snapshots[2].activities[0].state,
        sdk::ActivityStateView::Running
    );
    assert_eq!(snapshots[3].revision, 4);
    assert_eq!(snapshots[3].activities[0].id, activity_id);
    assert_eq!(
        snapshots[3].activities[0].state,
        sdk::ActivityStateView::Succeeded
    );
}

#[test]
fn coordinator_publishes_initial_and_recovery_snapshots() {
    let clock = FixedActivityClock::new();
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-snapshot"),
        Arc::new(clock),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher.clone()),
        RunPurpose::Main,
    );

    coordinator.publish_snapshot();
    coordinator.start(start_tool()).expect("start activity");
    coordinator.publish_snapshot();

    let snapshots = publisher.snapshots.lock().expect("activity snapshots lock");
    assert_eq!(snapshots.len(), 3);
    assert_eq!(snapshots[0].run_id, RunId::new("run-snapshot"));
    assert_eq!(snapshots[0].revision, 0);
    assert!(snapshots[0].activities.is_empty());
    assert_eq!(snapshots[1].revision, 1);
    assert_eq!(snapshots[1].activities.len(), 1);
}

#[test]
fn idempotent_transition_does_not_publish_a_duplicate_change() {
    let clock = FixedActivityClock::new();
    let publisher = RecordingActivityPublisher::default();
    let coordinator = ActivityCoordinator::new_with_publisher(
        RunId::new("run-idempotent"),
        Arc::new(clock),
        Arc::new(FixedActivityIdSource::default()),
        Arc::new(publisher.clone()),
        RunPurpose::Main,
    );

    let activity_id = coordinator.start(start_tool()).expect("start activity");
    coordinator
        .resume(UpdateActivity {
            activity_id,
            detail: None,
        })
        .expect("idempotent resume");

    assert_eq!(
        publisher
            .snapshots
            .lock()
            .expect("activity snapshots lock")
            .len(),
        1
    );
}

#[test]
fn phase_activity_keeps_explicit_kind_and_detail() {
    let (coordinator, _) = coordinator();
    let phase = StartActivity {
        run_step_id: None,
        parent_activity_id: None,
        source: ActivitySource::Run,
        kind: ActivityKind::RunPhase(RunPhaseKind::PreparingContext),
        detail: ActivityDetail::Phase(RunPhaseKind::PreparingContext),
        audience: ActivityAudienceView::User,
    };
    let activity_id = coordinator.start(phase).expect("start phase");
    let observation = coordinator
        .snapshot()
        .activities
        .into_iter()
        .find(|activity| activity.id == activity_id)
        .expect("phase activity");

    assert_eq!(
        observation.kind,
        sdk::ActivityKindView::RunPhase(sdk::RunPhaseKindView::PreparingContext)
    );
}

#[test]
fn start_manual_reflection_publishes_user_activity_under_run_root() {
    let (coordinator, _) = coordinator();

    let activity_id = coordinator
        .start_manual_reflection(sdk::ReflectionTriggerView::Manual)
        .expect("start manual reflection");

    let root_id = coordinator.live_run_root_id().expect("run root");
    let observation = coordinator
        .snapshot()
        .find(&activity_id)
        .expect("reflection activity")
        .clone();
    assert_eq!(observation.kind, sdk::ActivityKindView::Reflection);
    assert!(matches!(
        observation.source,
        sdk::ActivitySourceView::Reflection(_)
    ));
    assert_eq!(
        observation.detail,
        sdk::ActivityDetailView::Reflection {
            trigger: sdk::ReflectionTriggerView::Manual,
        }
    );
    assert_eq!(observation.audience, ActivityAudienceView::User);
    assert_eq!(observation.parent_activity_id.as_ref(), Some(&root_id));
    assert_eq!(observation.run_step_id, None);
    assert_eq!(observation.state, sdk::ActivityStateView::Running);

    coordinator
        .finish(activity_id.clone(), ActivityTerminal::Succeeded)
        .expect("finish reflection");
    assert_eq!(
        coordinator
            .snapshot()
            .find(&activity_id)
            .expect("finished reflection")
            .state,
        sdk::ActivityStateView::Succeeded
    );
}

#[test]
fn start_reflection_attaches_to_given_parent() {
    let (coordinator, _) = coordinator();
    let parent_id = coordinator.start(start_tool()).expect("run root");

    for trigger in [
        sdk::ReflectionTriggerView::Interval,
        sdk::ReflectionTriggerView::PreCompact,
    ] {
        let activity_id = coordinator
            .start_reflection(parent_id.clone(), trigger)
            .expect("start reflection");
        let observation = coordinator
            .snapshot()
            .find(&activity_id)
            .expect("reflection activity")
            .clone();

        assert_eq!(observation.parent_activity_id.as_ref(), Some(&parent_id));
        assert_eq!(observation.kind, sdk::ActivityKindView::Reflection);
        assert_eq!(
            observation.detail,
            sdk::ActivityDetailView::Reflection { trigger }
        );
        assert_eq!(observation.audience, ActivityAudienceView::User);
        assert_eq!(observation.run_step_id, None);
    }
}
