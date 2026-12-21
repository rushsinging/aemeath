//! Exercise the same admission and accounting boundary used by the runtime.
use runtime::composition::{task_scoring_enabled, AnalysisBackend, AnalysisOutput, TaskAnalysis};
use sdk::task::{
    TaskAnalysisReason as Reason, TaskAnalysisStatus as Status, TaskBackend as Backend,
};
use share::config::{
    domain::snapshot::{ConfigRevision, ConfigSnapshot},
    task::TaskMode,
    Config, ModelEntryConfig, ProviderModelsConfig,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::watch;

fn config(mode: TaskMode) -> Config {
    let mut config = Config::default();
    config.task.mode = mode;
    config.task.model = Some("analysis/small".into());
    config.models.default = "main/large".into();
    config.models.providers.insert(
        "analysis".into(),
        ProviderModelsConfig {
            base_url: "http://127.0.0.1:9191/v1".into(),
            driver: "openai".into(),
            api_key: "private-test-key".into(),
            models: vec![ModelEntryConfig {
                id: "small".into(),
                max_tokens: 4096,
                context_window: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    config
}

fn setup(config: Config, scoring: bool) -> (watch::Sender<ConfigSnapshot>, TaskAnalysis) {
    let snapshot = ConfigSnapshot::new(config);
    let port = scoring
        .then(|| Arc::new(systemone::NullScoringAdapter::new()) as Arc<dyn systemone::ScoringPort>);
    let (tx, rx) = watch::channel(snapshot.clone());
    let service = TaskAnalysis::new(rx, snapshot.scoring().clone(), port);
    (tx, service)
}

#[tokio::test]
async fn file_settings_control_the_actual_request_and_revoke_the_queue() {
    use ::config::{ports::ConfigReader, ConfigAppService};
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global.json");
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    let local = project.join(".agents/aemeath.json");
    let settings = serde_json::json!({
        "models": {"default":"main/large", "providers":{
            "main":{"driver":"openai","baseUrl":"https://unused.invalid","apiKey":"dummy-main","models":[{"id":"large"}]},
            "analysis":{"driver":"openai","baseUrl":"http://127.0.0.1:9191/v1","apiKey":"dummy-local","models":[{"id":"small"}]}
        }},
        "task":{"model":"analysis/small","max_input_tokens":64,"allow_cloud":true},
        "scoring":{"enabled":false}
    });
    std::fs::write(&global, settings.to_string()).unwrap();
    let source = ConfigAppService::with_global_path(Some(&project), global);
    source.load().await.unwrap();
    let rx = source.subscribe_committed();
    let initial = rx.borrow().scoring().clone();
    let service = TaskAnalysis::new(rx, initial, None);
    assert!(matches!(
        service.capture("one", false),
        Err(Reason::Disabled)
    ));
    std::fs::write(
        &local,
        r#"{"task":{"mode":"llm","allow_cloud":false,"max_output_tokens":8}}"#,
    )
    .unwrap();
    source.refresh_if_sources_changed().await.unwrap();
    let input = service.capture("one", false).unwrap();
    let queued = service.capture("one", false).unwrap();
    service
        .execute(
            input,
            12,
            |request| async move {
                let AnalysisBackend::Llm(model) = request.backend else {
                    panic!("只允许显式模型")
                };
                assert_eq!(
                    (model.source_key.as_str(), model.model.id.as_str()),
                    ("analysis", "small")
                );
                assert_eq!(model.source_config.base_url, "http://127.0.0.1:9191/v1");
                assert_eq!(
                    (request.max_input_tokens, request.max_output_tokens),
                    (64, 8)
                );
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 12,
                    output_tokens: 3,
                })
            },
            |()| (),
        )
        .await
        .unwrap();
    std::fs::write(&local, r#"{"task":{"mode":"off"}}"#).unwrap();
    source.refresh_if_sources_changed().await.unwrap();
    let old = service
        .execute(
            queued,
            12,
            |_| std::future::pending::<Result<AnalysisOutput<()>, Reason>>(),
            |()| panic!(),
        )
        .await;
    assert_eq!(old, Err(Reason::Stale));
    let view = service.status("one");
    assert_eq!(
        (
            view.status,
            view.requests,
            view.input_tokens,
            view.output_tokens
        ),
        (Status::Off, 1, 12, 3)
    );
}

#[test]
fn selection_is_independent_of_main_model_and_other_scenarios() {
    for enabled in [false, true] {
        for mut config in [Config::default(), config(TaskMode::Off)] {
            config.scoring.enabled = enabled;
            config.scoring.memory_rerank = true;
            assert!(!task_scoring_enabled(&ConfigSnapshot::new(config.clone())));
            let (_tx, service) = setup(config, true);
            assert!(service.capture("one", false).is_err());
            let view = service.status("one");
            assert_eq!(
                (view.status, view.backend, view.requests),
                (Status::Off, None, 0)
            );
        }
    }
    let mut explicit = config(TaskMode::Llm);
    explicit.scoring.enabled = false;
    let (_tx, service) = setup(explicit.clone(), false);
    let view = service.status("one");
    assert_eq!(
        (view.status, view.backend),
        (Status::Available, Some(Backend::Llm))
    );
    assert!(!serde_json::to_string(&view)
        .unwrap()
        .contains("private-test-key"));
    explicit.task.model = None;
    explicit.models.default = "analysis/small".into();
    let (_tx, missing) = setup(explicit, false);
    assert_eq!(missing.status("one").reason, Reason::MissingModel);
}

#[test]
fn auto_requires_opt_in_and_scoring_alone_is_limited() {
    for (llm, scoring, ready, expected) in [
        (false, false, true, Status::Unavailable),
        (false, true, false, Status::Unavailable),
        (false, true, true, Status::Limited),
        (true, false, false, Status::Available),
        (true, true, true, Status::Available),
        (true, true, false, Status::Available),
    ] {
        let mut config = config(TaskMode::Auto);
        config.task.allow_llm = llm;
        config.task.allow_systemone = scoring;
        assert_eq!(
            task_scoring_enabled(&ConfigSnapshot::new(config.clone())),
            scoring
        );
        let (_tx, service) = setup(config, ready);
        assert_eq!(service.status("one").status, expected);
        if expected == Status::Limited {
            assert!(service.capture("one", false).is_err());
            assert!(service.capture("one", true).is_ok());
        }
    }
    let mut config = config(TaskMode::SystemOne);
    for enabled in [false, true] {
        config.scoring.enabled = enabled;
        let (_tx, service) = setup(config.clone(), true);
        assert_eq!(
            service.status("one").status,
            if enabled {
                Status::Limited
            } else {
                Status::Unavailable
            }
        );
    }
}

#[test]
fn cloud_permission_does_not_validate_a_malformed_scoring_endpoint() {
    use share::config::scoring::ScoringBackend;
    for driver in [ScoringBackend::Bailian, ScoringBackend::Volcengine] {
        let mut cfg = config(TaskMode::SystemOne);
        cfg.task.allow_cloud = true;
        cfg.scoring.backend = driver;
        cfg.scoring.bailian.api_key = Some("dummy".into());
        cfg.scoring.volcengine.api_key = Some("dummy".into());
        for endpoint in [
            "not-a-url",
            "https://user@remote.example/path",
            "file:///tmp/test",
        ] {
            cfg.scoring.bailian.full_url = Some(endpoint.into());
            cfg.scoring.volcengine.full_url = Some(endpoint.into());
            let (_tx, service) = setup(cfg.clone(), true);
            assert!(service.capture("one", true).is_err());
            assert_eq!(service.status("one").requests, 0);
        }
    }
}

#[test]
fn non_loopback_requires_permission_even_for_local_driver_or_final_url() {
    for target in [
        "https://api.example.org/v1",
        "http://127.0.0.1.example.org",
        "http://localhost@outside.example/path",
        "http://[::1].evil.example/",
    ] {
        let mut cfg = config(TaskMode::Auto);
        cfg.task.allow_llm = true;
        cfg.task.allow_systemone = true;
        cfg.models.providers.get_mut("analysis").unwrap().final_url = Some(target.into());
        cfg.scoring.http_endpoint = Some(target.into());
        assert!(!task_scoring_enabled(&ConfigSnapshot::new(cfg.clone())));
        let (_tx, svc) = setup(cfg, true);
        assert_eq!(svc.status("one").status, Status::Unavailable);
        assert!(svc.capture("one", true).is_err());
    }
}

#[tokio::test]
async fn request_is_routed_once_and_accounted_per_session() {
    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_systemone = true;
    cfg.task.max_output_tokens = 10;
    cfg.task.session_token_budget = 20;
    let (_tx, service) = setup(cfg, true);
    let calls = AtomicU64::new(0);
    for (session, candidates, backend) in [
        ("one", false, Backend::Llm),
        ("two", true, Backend::SystemOne),
    ] {
        let input = service.capture(session, candidates).unwrap();
        let calls = &calls;
        service
            .execute(
                input,
                10,
                |request| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    match request.backend {
                        AnalysisBackend::Llm(model) => {
                            assert_eq!(backend, Backend::Llm);
                            assert_eq!(model.model.id, "small");
                        }
                        AnalysisBackend::SystemOne(_) => assert_eq!(backend, Backend::SystemOne),
                    }
                    assert_eq!(request.max_output_tokens, 10);
                    Ok(AnalysisOutput {
                        value: (),
                        input_tokens: 10,
                        output_tokens: 10,
                    })
                },
                |()| (),
            )
            .await
            .unwrap();
        let view = service.status(session);
        assert_eq!(view.last_backend, Some(backend));
        assert_eq!(
            (view.requests, view.input_tokens, view.output_tokens),
            (1, 10, 10)
        );
        assert_eq!(view.status, Status::BudgetExhausted);
        assert!(service.capture(session, candidates).is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn configuration_change_drops_old_input_and_in_flight_results() {
    let cfg = config(TaskMode::Llm);
    let (tx, service) = setup(cfg.clone(), false);
    let requests = AtomicU64::new(0);
    let commits = AtomicU64::new(0);
    let queued = service.capture("one", false).unwrap();
    let running = service.capture("one", false).unwrap();
    let result = service
        .execute(
            running,
            10,
            |_| async {
                requests.fetch_add(1, Ordering::SeqCst);
                tx.send_replace(ConfigSnapshot::new_with_revision(
                    ConfigRevision::new(1),
                    Config::default(),
                ));
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 10,
                    output_tokens: 1,
                })
            },
            |()| commits.fetch_add(1, Ordering::SeqCst),
        )
        .await;
    assert_eq!(result, Err(Reason::Stale));
    assert!(service.capture("one", false).is_err());
    tx.send_replace(ConfigSnapshot::new_with_revision(
        ConfigRevision::new(2),
        cfg,
    ));
    let stale = service
        .execute(
            queued,
            10,
            |_| async {
                requests.fetch_add(1, Ordering::SeqCst);
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 10,
                    output_tokens: 1,
                })
            },
            |()| commits.fetch_add(1, Ordering::SeqCst),
        )
        .await;
    assert_eq!(stale, Err(Reason::Stale));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(commits.load(Ordering::SeqCst), 0);
    assert!(service.capture("one", false).is_ok());
}

#[tokio::test(start_paused = true)]
async fn reserve_one_slot_per_session_and_release_it_on_timeout_or_drop() {
    let mut cfg = config(TaskMode::Llm);
    cfg.task.max_concurrency = 8;
    cfg.task.max_output_tokens = 3;
    cfg.task.timeout_ms = 50;
    cfg.task.requests_per_minute = 2;
    let (_tx, service) = setup(cfg, false);
    let requests = AtomicU64::new(0);
    let pending = |_| {
        requests.fetch_add(1, Ordering::SeqCst);
        std::future::pending::<Result<AnalysisOutput<()>, Reason>>()
    };
    let first = service.capture("a", false).unwrap();
    let queued = service.capture("a", false).unwrap();
    {
        let running = service.execute(first, 2, pending, |()| panic!());
        tokio::pin!(running);
        assert!(futures::poll!(&mut running).is_pending());
        assert_eq!(service.status("a").in_flight, 1);
        assert_eq!(
            service.execute(queued, 2, pending, |()| ()).await,
            Err(Reason::ConcurrencyLimit)
        );
        assert!(service.capture("b", false).is_ok());
    }
    assert_eq!(service.status("a").in_flight, 0);
    let second = service.capture("a", false).unwrap();
    assert_eq!(
        service.execute(second, 2, pending, |()| ()).await,
        Err(Reason::Timeout)
    );
    let view = service.status("a");
    assert_eq!(
        (view.status, view.reason),
        (Status::Unavailable, Reason::Timeout)
    );
    assert_eq!(
        (
            view.requests,
            view.in_flight,
            view.input_tokens,
            view.output_tokens,
            view.unreported_token_reserve
        ),
        (2, 0, 0, 0, 10)
    );
    assert!(service.capture("a", false).is_err());
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    assert!(service.capture("a", false).is_ok());
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn budget_and_provider_limits_are_checked_before_send_and_before_publish() {
    let mut cfg = config(TaskMode::Llm);
    cfg.task.max_input_tokens = 10;
    cfg.task.max_output_tokens = 8;
    cfg.task.session_token_budget = 12;
    cfg.task.reasoning = share::reasoning::ReasoningLevel::Minimal;
    cfg.models.providers.get_mut("analysis").unwrap().models[0].max_tokens = 4;
    let (_tx, service) = setup(cfg, false);
    let calls = AtomicU64::new(0);
    for (input, reason) in [
        (11, Reason::InputLimit),
        (9, Reason::SessionLimit),
        (8, Reason::OutputLimit),
    ] {
        let captured = service.capture("one", false).unwrap();
        let result = service
            .execute(
                captured,
                input,
                |request| async move {
                    assert_eq!(
                        (request.max_input_tokens, request.max_output_tokens),
                        (10, 4)
                    );
                    assert_eq!(request.reasoning, share::reasoning::ReasoningLevel::Minimal);
                    Ok(AnalysisOutput {
                        value: (),
                        input_tokens: 8,
                        output_tokens: 5,
                    })
                },
                |()| calls.fetch_add(1, Ordering::SeqCst),
            )
            .await;
        assert_eq!(result, Err(reason));
    }
    let view = service.status("one");
    assert_eq!(
        (view.requests, view.input_tokens, view.output_tokens),
        (1, 8, 5)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(view.reason, Reason::SessionLimit);
}

#[tokio::test]
async fn local_failure_does_not_dispatch_again_to_authorized_cloud() {
    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_cloud = true;
    cfg.task.allow_systemone = true;
    cfg.models.providers.get_mut("analysis").unwrap().base_url = "https://cloud.example".into();
    let (_tx, service) = setup(cfg, true);
    let input = service.capture("one", true).unwrap();
    let failed = service
        .execute(
            input,
            8,
            |request| async move {
                assert!(matches!(request.backend, AnalysisBackend::SystemOne(_)));
                Err::<AnalysisOutput<()>, _>(Reason::Unavailable)
            },
            |()| (),
        )
        .await;
    assert_eq!(failed, Err(Reason::Unavailable));
    let status = service.status("one");
    assert_eq!(status.requests, 1);
    assert_eq!(status.status, Status::Unavailable);
    assert_eq!(status.reason, Reason::Unavailable);
    assert!(service.capture("one", false).is_err());
}

#[tokio::test(start_paused = true)]
async fn failed_call_keeps_its_reason_while_rate_limit_survives_reload() {
    let mut cfg = config(TaskMode::Llm);
    cfg.task.requests_per_minute = 1;
    let (tx, service) = setup(cfg.clone(), false);
    let input = service.capture("one", false).unwrap();
    let failed = service
        .execute(
            input,
            8,
            |_| async { Err::<AnalysisOutput<()>, _>(Reason::Unavailable) },
            |()| panic!(),
        )
        .await;
    assert_eq!(failed, Err(Reason::Unavailable));
    assert_eq!(service.status("one").reason, Reason::Unavailable);
    cfg.task.timeout_ms += 1;
    tx.send_replace(ConfigSnapshot::new(cfg));
    assert_eq!(service.status("one").reason, Reason::RateLimit);
    assert!(matches!(
        service.capture("one", false),
        Err(Reason::RateLimit)
    ));
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    assert!(service.capture("one", false).is_ok());
    assert_eq!(service.status("one").requests, 1);
}

#[tokio::test(start_paused = true)]
async fn response_ready_after_deadline_is_accounted_but_never_published() {
    let mut cfg = config(TaskMode::Llm);
    cfg.task.timeout_ms = 50;
    let (_tx, service) = setup(cfg, false);
    let input = service.capture("one", false).unwrap();
    let commits = AtomicU64::new(0);
    let running = service.execute(
        input,
        8,
        |_| async {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            Ok(AnalysisOutput {
                value: (),
                input_tokens: 7,
                output_tokens: 2,
            })
        },
        |()| commits.fetch_add(1, Ordering::SeqCst),
    );
    tokio::pin!(running);
    assert!(futures::poll!(&mut running).is_pending());
    tokio::time::advance(std::time::Duration::from_millis(70)).await;
    assert_eq!(running.await, Err(Reason::Timeout));
    assert_eq!(commits.load(Ordering::SeqCst), 0);
    let view = service.status("one");
    assert_eq!(
        (view.status, view.reason),
        (Status::Unavailable, Reason::Timeout)
    );
    assert_eq!(
        (
            view.requests,
            view.in_flight,
            view.input_tokens,
            view.output_tokens,
            view.unreported_token_reserve
        ),
        (1, 0, 7, 2, 0)
    );
    assert!(matches!(
        service.capture("one", false),
        Err(Reason::Timeout)
    ));
}

#[tokio::test(start_paused = true)]
async fn timeout_pauses_only_the_failed_session_until_cooldown() {
    let cfg = config(TaskMode::Llm);
    let (_tx, service) = setup(cfg, false);
    let input = service.capture("one", false).unwrap();
    let timed_out = service
        .execute(
            input,
            8,
            |_| std::future::pending::<Result<AnalysisOutput<()>, Reason>>(),
            |()| (),
        )
        .await;
    assert_eq!(timed_out, Err(Reason::Timeout));
    let view = service.status("one");
    assert_eq!(
        (view.status, view.reason),
        (Status::Unavailable, Reason::Timeout)
    );
    assert!(service.capture("one", false).is_err());
    assert!(service.capture("two", false).is_ok());
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    assert!(service.capture("one", false).is_ok());
}

#[tokio::test]
async fn oversized_free_text_must_never_be_sent_to_a_scoring_port() {
    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_systemone = true;
    cfg.models.providers.get_mut("analysis").unwrap().models[0].context_window = 260;
    let (_tx, service) = setup(cfg, true);
    let captured = service.capture("one", false).unwrap();
    let calls = AtomicU64::new(0);
    let result = service
        .execute(
            captured,
            10,
            |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 10,
                    output_tokens: 1,
                })
            },
            |()| (),
        )
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(service.status("one").requests, 0);
    assert_eq!(result, Err(Reason::InputLimit));
}

#[tokio::test]
async fn auto_exposes_only_scoring_when_llm_has_no_input_space() {
    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_systemone = true;
    cfg.models.providers.get_mut("analysis").unwrap().models[0].context_window = 256;
    let (_tx, service) = setup(cfg.clone(), true);
    let view = service.status("one");
    assert_eq!(
        (view.status, view.reason, view.backend),
        (
            Status::Limited,
            Reason::ScoringOnly,
            Some(Backend::SystemOne)
        )
    );
    assert!(matches!(
        service.capture("one", false),
        Err(Reason::ScoringOnly)
    ));
    let input = service.capture("one", true).unwrap();
    service
        .execute(
            input,
            10,
            |request| async move {
                assert!(matches!(request.backend, AnalysisBackend::SystemOne(_)));
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 10,
                    output_tokens: 1,
                })
            },
            |()| (),
        )
        .await
        .unwrap();
    assert_eq!(service.status("one").requests, 1);
    let (_tx, without_scoring) = setup(cfg, false);
    assert_eq!(without_scoring.status("one").reason, Reason::InputLimit);
}

#[tokio::test]
async fn auto_checks_remaining_budget_before_selecting_scoring() {
    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_systemone = true;
    cfg.task.session_token_budget = 20;
    cfg.models.providers.get_mut("analysis").unwrap().models[0].max_tokens = 4;
    let (_tx, service) = setup(cfg, true);
    let input = service.capture("one", true).unwrap();
    service
        .execute(
            input,
            10,
            |request| async move {
                assert!(matches!(request.backend, AnalysisBackend::Llm(_)));
                Ok(AnalysisOutput {
                    value: (),
                    input_tokens: 10,
                    output_tokens: 3,
                })
            },
            |()| (),
        )
        .await
        .unwrap();
    assert_eq!(service.status("one").last_backend, Some(Backend::Llm));
}

#[tokio::test]
async fn disabling_drops_pending_future_even_when_snapshot_revision_is_reused() {
    let cfg = config(TaskMode::Llm);
    let (tx, service) = setup(cfg.clone(), false);
    let input = service.capture("one", false).unwrap();
    let running = service.execute(
        input,
        8,
        |_| std::future::pending::<Result<AnalysisOutput<()>, Reason>>(),
        |()| (),
    );
    tokio::pin!(running);
    assert!(futures::poll!(&mut running).is_pending());
    tx.send_replace(ConfigSnapshot::new(Config::default()));
    tx.send_replace(ConfigSnapshot::new(cfg));
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), running)
            .await
            .unwrap(),
        Err(Reason::Stale)
    );
    assert_eq!(service.status("one").in_flight, 0);
}

#[tokio::test]
async fn slow_scoring_factory_never_blocks_hot_path_and_loads_once() {
    use std::sync::mpsc;
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant as StdInstant};

    let mut cfg = config(TaskMode::SystemOne);
    cfg.scoring.enabled = false;
    let (tx, service) = setup(cfg.clone(), false);

    let calls = Arc::new(AtomicU64::new(0));
    let calls_in_factory = Arc::clone(&calls);
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = StdMutex::new(release_rx);
    let watchdog = release_tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let _ = watchdog.send(());
    });
    let service = service.with_scoring_factory(move |_| {
        calls_in_factory.fetch_add(1, Ordering::SeqCst);
        let _ = started_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
        Some(Arc::new(systemone::NullScoringAdapter::new()) as Arc<dyn systemone::ScoringPort>)
    });

    let mut enabled = cfg;
    enabled.scoring.enabled = true;
    tx.send_replace(ConfigSnapshot::new(enabled));

    let hot_path = StdInstant::now();
    let view = service.status("one");
    assert_eq!(
        (view.status, view.reason),
        (Status::Unavailable, Reason::Unavailable)
    );
    assert_eq!(
        service.capture("one", true).err(),
        Some(Reason::Unavailable)
    );
    assert!(
        hot_path.elapsed() < Duration::from_millis(500),
        "慢评分工厂不得阻塞热路径"
    );

    tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
        .await
        .expect("慢工厂应已启动")
        .expect("启动信号");
    for _ in 0..3 {
        let _ = service.status("one");
        assert_eq!(
            service.capture("one", true).err(),
            Some(Reason::Unavailable)
        );
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "并发加载必须去重");

    release_tx.send(()).unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let view = service.status("one");
            if view.reason == Reason::ScoringOnly {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("后台加载完成后端口应可用");
    assert_eq!(ready.backend, Some(Backend::SystemOne));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(service.capture("one", true).is_ok());
}

#[tokio::test]
async fn slow_scoring_factory_does_not_delay_task_timeout() {
    use std::sync::mpsc;
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant as StdInstant};

    let mut cfg = config(TaskMode::Auto);
    cfg.task.allow_llm = true;
    cfg.task.allow_systemone = true;
    cfg.task.timeout_ms = 50;
    cfg.scoring.enabled = false;
    let (tx, service) = setup(cfg.clone(), false);

    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = StdMutex::new(release_rx);
    let watchdog = release_tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let _ = watchdog.send(());
    });
    let service = service.with_scoring_factory(move |_| {
        let _ = started_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
        Some(Arc::new(systemone::NullScoringAdapter::new()) as Arc<dyn systemone::ScoringPort>)
    });

    let mut enabled = cfg;
    enabled.scoring.enabled = true;
    tx.send_replace(ConfigSnapshot::new(enabled));

    let captured = service.capture("one", true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
        .await
        .expect("慢工厂应已启动")
        .expect("启动信号");

    let started = StdInstant::now();
    let result = service
        .execute(
            captured,
            10,
            |_| std::future::pending::<Result<AnalysisOutput<()>, Reason>>(),
            |()| (),
        )
        .await;
    assert_eq!(result, Err(Reason::Timeout));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "Task 超时必须正常覆盖慢评分工厂"
    );
    release_tx.send(()).unwrap();
}

#[tokio::test]
async fn late_scoring_result_for_old_configuration_is_discarded() {
    use std::sync::mpsc;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    let mut cfg = config(TaskMode::SystemOne);
    cfg.scoring.enabled = false;
    let (tx, service) = setup(cfg.clone(), false);

    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = StdMutex::new(release_rx);
    let watchdog = release_tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let _ = watchdog.send(());
    });
    let service = service.with_scoring_factory(move |scoring| {
        if scoring.http_listen == "127.0.0.1:9101" {
            let _ = started_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
            let _ = done_tx.send(());
            None
        } else {
            Some(Arc::new(systemone::NullScoringAdapter::new()) as Arc<dyn systemone::ScoringPort>)
        }
    });

    let mut old = cfg.clone();
    old.scoring.enabled = true;
    old.scoring.http_listen = "127.0.0.1:9101".into();
    tx.send_replace(ConfigSnapshot::new(old));
    assert_eq!(service.status("one").reason, Reason::Unavailable);
    tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
        .await
        .expect("旧配置加载应已启动")
        .expect("启动信号");

    let mut fresh = cfg;
    fresh.scoring.enabled = true;
    fresh.scoring.http_listen = "127.0.0.1:9102".into();
    tx.send_replace(ConfigSnapshot::new(fresh));

    let ready = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let view = service.status("one");
            if view.reason == Reason::ScoringOnly {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("新配置应完成加载");
    assert_eq!(ready.backend, Some(Backend::SystemOne));

    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), done_rx.recv())
        .await
        .expect("旧配置加载应结束")
        .expect("结束信号");
    for _ in 0..10 {
        let view = service.status("one");
        assert_eq!(view.backend, Some(Backend::SystemOne));
        assert_eq!(view.reason, Reason::ScoringOnly);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(service.capture("one", true).is_ok());
}

#[tokio::test]
async fn blocking_status_query_does_not_swallow_factory_reload() {
    use std::time::Duration;

    let mut cfg = config(TaskMode::SystemOne);
    cfg.scoring.enabled = false;
    let (tx, service) = setup(cfg.clone(), false);
    // Keep the port pending until the first query returns, regardless of how
    // quickly Tokio schedules the second blocking worker.
    let (started, mut loading) = tokio::sync::mpsc::unbounded_channel();
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let service = Arc::new(service.with_scoring_factory(move |_| {
        started.send(()).ok()?;
        wait.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .ok()?;
        Some(Arc::new(systemone::NullScoringAdapter::new()) as Arc<dyn systemone::ScoringPort>)
    }));

    let mut enabled = cfg;
    enabled.scoring.enabled = true;
    tx.send_replace(ConfigSnapshot::new(enabled));

    // 模拟客户端通过 spawn_blocking 查询状态的实际调用路径。
    let query = Arc::clone(&service);
    let view = tokio::task::spawn_blocking(move || query.status("one"))
        .await
        .unwrap();
    assert_eq!(
        (view.status, view.reason),
        (Status::Unavailable, Reason::Unavailable)
    );
    tokio::time::timeout(Duration::from_secs(1), loading.recv())
        .await
        .expect("首次阻塞查询应触发加载")
        .expect("加载信号");
    release.send(()).unwrap();

    let ready = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let view = service.status("one");
            if view.reason == Reason::ScoringOnly {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("阻塞查询触发的后台加载应完成");
    assert_eq!(ready.backend, Some(Backend::SystemOne));
}
