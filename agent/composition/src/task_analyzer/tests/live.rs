//! Opt-in synthetic fixtures. Only counters and operation categories are printed.
#![allow(clippy::print_stderr)]
use super::*;
use runtime::composition::TaskAnalysis;
use share::config::{
    domain::{
        merge::{ConfigPatch, PriorityChain},
        snapshot::ConfigSnapshot,
    },
    task::TaskMode,
    Config,
};
use task::tracking::Change;

fn label(decision: &Decision) -> String {
    match decision {
        Decision::NoChange => "none".into(),
        Decision::Rejected(reason) => format!("{reason:?}"),
        Decision::Changes(changes) => changes
            .iter()
            .map(|op| match &op.change {
                Change::AddGoal { .. } => "new".into(),
                Change::AddTask { .. } => "work".into(),
                Change::ReviseGoal { .. } => "revise".into(),
                Change::Rename(..) => "rename".into(),
                Change::SetGoal(id, status) => format!("{id:?}={status:?}"),
                Change::SetPhase(id, status) => format!("{id:?}={status:?}"),
                _ => "other".into(),
            })
            .collect::<Vec<_>>()
            .join(","),
    }
}

async fn run(
    analysis: &TaskAnalysis,
    store: &TaskStore,
    batch: AnalysisBatch,
    scoring: bool,
) -> Result<usize, Reason> {
    let analyzer = Analyzer::new();
    let count = if scoring {
        analyzer.scoring_tokens(&batch).ok_or(Reason::ScoringOnly)?
    } else {
        analyzer.input_tokens(&batch)
    };
    let capture = analysis.capture("fixture", scoring)?;
    let result = analysis
        .execute(
            capture,
            count,
            |request| analyzer.analyze(request, batch.clone()),
            std::convert::identity,
        )
        .await;
    let view = analysis.status("fixture");
    eprintln!("step={} backend={:?} elapsed_ms={:?} cumulative_in={} cumulative_out={} reserve={} result={}", batch.first,view.last_backend,view.last_elapsed_ms,view.input_tokens,view.output_tokens,view.unreported_token_reserve,result.as_ref().map(label).unwrap_or_else(|reason|format!("{reason:?}")));
    apply(store, &batch, result?)
}

#[tokio::test]
#[ignore = "requires an explicitly selected loopback Magpie provider"]
async fn live_magpie_goals() {
    let model =
        std::env::var("AEMEATH_TASK_LIVE_MODEL").expect("select the dedicated loopback model");
    assert!(model.starts_with("Magpie/"));
    let bytes = std::fs::read(share::config::paths::global_config_path()).unwrap();
    let patch: ConfigPatch = serde_json::from_slice(&bytes).expect("invalid config");
    let mut chain = PriorityChain::new();
    chain.push(patch);
    let mut config = chain.merge(Config::default());
    config.task = Default::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some(model);
    config.task.reasoning = ReasoningLevel::Off;
    // Exercise the default input budget while keeping output headroom for reasoning.
    config.task.max_output_tokens = 1536;
    config.task.timeout_ms = 60000;
    config.task.requests_per_minute = 16;
    config.scoring.enabled = false;
    let snapshot = ConfigSnapshot::new(config);
    let (_tx, rx) = tokio::sync::watch::channel(snapshot.clone());
    let analysis = TaskAnalysis::new(rx, snapshot.scoring().clone(), None);
    let store = TaskStore::new();
    let explicit = batch(&store, 0, "请调用 TaskListCreate 建列表，再用 TaskCreate 创建两项工作，最后用 TaskListGet 核对状态。仅操作本次验收列表。");
    assert_eq!(run(&analysis, &store, explicit, false).await, Ok(0));
    assert!(batch(&store, 0, "inspect").goals.is_empty());
    let mut misses = Vec::new();
    let mut original_work = None;
    let prompts = [
        "请分别创建两项独立目标，第一项优化启动性能，第二项修复登录。每个目标各加一个名为补回归的工作项。",
        "先不管性能了。",
        "登录的测试通过了吗？",
        "继续刚才暂停的那个。",
        "更正一下，性能目标改为冷启动低于两秒，保留原工作项。",
        "取消性能目标，保留登录。",
    ];
    for (index, text) in prompts.iter().enumerate() {
        let step = index as u64 + 1;
        let result = run(&analysis, &store, batch(&store, step, text), false).await;
        let state = batch(&store, step, "inspect");
        let [performance, login] = state.goals.as_slice() else {
            misses.push(step);
            break;
        };
        let ownership: Vec<_> = state
            .tasks
            .iter()
            .map(|task| (task.id, task.goal))
            .collect();
        let expected_work = original_work.get_or_insert_with(|| ownership.clone());
        let expected_status = match step {
            2 | 3 => GoalStatus::Paused,
            6 => GoalStatus::Cancelled,
            _ => GoalStatus::Active,
        };
        let requirement = format!(
            "{} {}",
            performance.description,
            performance.criteria.join(" ")
        )
        .replace(' ', "");
        let revised = requirement.contains("冷启动")
            && ["两秒", "二秒", "2秒", "2s", "2000ms", "2000毫秒"]
                .iter()
                .any(|unit| requirement.contains(unit));
        let good = state.tasks.len() == 2
            && state.tasks[0].goal != state.tasks[1].goal
            && *expected_work == ownership
            && state
                .tasks
                .iter()
                .all(|task| task.subject.contains("补回归"))
            && performance.description.contains("启动")
            && login.description.contains("登录")
            && login.status == GoalStatus::Active
            && performance.status == expected_status
            && (step != 5 || performance.requirement == store.revision())
            && (step < 5 || revised)
            && result.is_ok_and(|events| (events == 0) == (step == 3));
        if !good {
            misses.push(step);
        }
    }
    assert!(misses.is_empty(), "unexpected states at {misses:?}");
    // Starting a new list after archival must not reuse stale ids. Exercise
    // the same empty analysis view with the production batch constructor.
    let fresh = TaskStore::new();
    let start = batch(&fresh, 7, "新增独立目标「样本抽检」，两项工作「核对甲样品」和「核对乙样品」。等我提供实物数据，暂不执行。不要调用工具。");
    assert!(run(&analysis, &fresh, start, false).await.unwrap() > 0);
    let single = batch(
        &fresh,
        8,
        "只取消核对甲样品。乙样品继续待办，保留样本抽检目标和其余所有状态。",
    );
    assert_eq!(single.goals.len(), 1);
    assert_eq!(single.goals[0].status, GoalStatus::Active);
    assert_eq!(single.tasks.len(), 2);
    assert!(single
        .tasks
        .iter()
        .all(|item| item.phase == task::tracking::Phase::Pending));
    assert!(run(&analysis, &fresh, single, false).await.unwrap() > 0);
    let after = batch(&fresh, 9, "inspect");
    assert_eq!(after.goals[0].status, GoalStatus::Active);
    assert_eq!(after.tasks.len(), 2);
    assert!(after
        .tasks
        .iter()
        .any(|item| item.subject.contains('甲') && item.phase == task::tracking::Phase::Cancelled));
    assert!(after
        .tasks
        .iter()
        .any(|item| item.subject.contains('乙') && item.phase == task::tracking::Phase::Pending));
    assert_eq!(analysis.status("fixture").requests, 9);
}

#[cfg(feature = "systemone-embedded")]
#[tokio::test]
#[ignore = "requires local SystemOne GGUF assets"]
async fn live_systemone_candidates() {
    use crate::systemone::{
        ProductionEmbeddedFactory, ProductionReleaseManifest, ReleaseManifestSource,
    };
    let manifest = ProductionReleaseManifest.release_manifest().unwrap();
    let port = ProductionEmbeddedFactory
        .wire(&manifest)
        .await
        .expect("local model");
    let mut config = Config::default();
    config.task.mode = TaskMode::SystemOne;
    config.task.max_input_tokens = 8192;
    config.task.timeout_ms = 60000;
    config.scoring.enabled = true;
    let snapshot = ConfigSnapshot::new(config);
    let (_tx, rx) = tokio::sync::watch::channel(snapshot.clone());
    let analysis = TaskAnalysis::new(rx, snapshot.scoring().clone(), Some(port));
    let store = TaskStore::new();
    assert!(matches!(
        analysis.capture("fixture", false),
        Err(Reason::ScoringOnly)
    ));
    seed(&store);
    let mut hits = 0;
    for (index, text) in [
        "先暂停性能优化。",
        "登录测试已经通过了吗？",
        "之前那个也处理一下。",
        "取消登录修复。",
    ]
    .iter()
    .enumerate()
    {
        let step = index as u64 + 2;
        let input = batch(&store, step, text);
        let before = [input.goals[0].status, input.goals[1].status];
        let changed = run(&analysis, &store, input, true).await.unwrap();
        let state = batch(&store, step, "inspect");
        assert_eq!(state.goals.len(), 2);
        assert_eq!(state.tasks.len(), 2);
        let after = [state.goals[0].status, state.goals[1].status];
        let expected = match index {
            0 => [GoalStatus::Paused, before[1]],
            3 => [before[0], GoalStatus::Cancelled],
            _ => before,
        };
        // Abstention is a measurable miss. A wrong-target change is a failure.
        if changed == 0 {
            assert_eq!(after, before);
        } else {
            assert_ne!(expected, before);
            assert_eq!(after, expected);
        }
        hits += usize::from(after == expected);
    }
    eprintln!("GGUF decisions matched {hits}/4. No free-form extraction or reported token count.");
    assert_eq!(analysis.status("fixture").requests, 4);
}
