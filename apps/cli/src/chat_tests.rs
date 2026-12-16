use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::session_lock::AcquireError;

use super::*;

#[tokio::test]
async fn frontend_preserves_original_result_when_audit_drain_is_absent() {
    let client = Arc::new(NoChatClient);

    let result = run_frontend_with_audit_drain(client, None::<std::future::Ready<()>>, |_| async {
        Err::<(), sdk::SdkError>(sdk::SdkError::Internal("frontend failed".to_string()))
    })
    .await;

    assert!(matches!(
        result,
        Err(sdk::SdkError::Internal(ref message)) if message == "frontend failed"
    ));
}

#[tokio::test]
async fn frontend_success_runs_audit_drain_once_and_preserves_success() {
    let client = Arc::new(NoChatClient);
    let drain_calls = Arc::new(AtomicUsize::new(0));
    let drain_observer = drain_calls.clone();

    let result = run_frontend_with_audit_drain(
        client,
        Some(async move {
            drain_observer.fetch_add(1, Ordering::SeqCst);
        }),
        |_| async { Ok::<(), sdk::SdkError>(()) },
    )
    .await;

    assert!(result.is_ok());
    assert_eq!(drain_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn frontend_failure_runs_audit_drain_once_and_preserves_original_error() {
    let client = Arc::new(NoChatClient);
    let drain_calls = Arc::new(AtomicUsize::new(0));
    let drain_observer = drain_calls.clone();

    let result = run_frontend_with_audit_drain(
        client,
        Some(async move {
            drain_observer.fetch_add(1, Ordering::SeqCst);
        }),
        |_| async {
            Err::<(), sdk::SdkError>(sdk::SdkError::Internal("frontend failed".to_string()))
        },
    )
    .await;

    assert!(matches!(
        result,
        Err(sdk::SdkError::Internal(ref message)) if message == "frontend failed"
    ));
    assert_eq!(drain_calls.load(Ordering::SeqCst), 1);
}

struct NoChatClient;

#[async_trait::async_trait]
impl sdk::AgentClient for NoChatClient {
    async fn chat(&self, _input: sdk::ChatRequest) -> Result<sdk::ChatStream, sdk::SdkError> {
        Err(sdk::SdkError::Internal("测试不发起 chat".to_string()))
    }
}

#[test]
fn test_should_emit_cli_frontend_started_log() {
    assert!(should_emit_cli_frontend_started_log());
}

#[test]
fn test_should_emit_quiet_cli_diagnostic_log_for_quiet_mode() {
    assert!(should_emit_quiet_cli_diagnostic_log(true));
}

#[test]
fn test_should_emit_quiet_cli_diagnostic_log_skips_tui_mode() {
    assert!(!should_emit_quiet_cli_diagnostic_log(false));
}

fn complete_context(session_id: &str) -> composition::delivery_logging::LogContext {
    composition::delivery_logging::LogContext {
        session_id: Some(session_id.to_string()),
        chat_id: Some("runtime-chat".to_string()),
        run_step: Some(7),
        request_id: Some("request-42".to_string()),
        model: Some("model-1".to_string()),
        provider: Some("provider-1".to_string()),
        role: Some("worker".to_string()),
    }
}

#[test]
fn tui_session_context_replaces_parent_with_session_only() {
    let context = composition::delivery_logging::create_session_scope(
        complete_context("parent-session"),
        "bootstrap-session",
    );

    assert_eq!(
        context,
        composition::delivery_logging::LogContext {
            session_id: Some("bootstrap-session".to_string()),
            ..composition::delivery_logging::LogContext::default()
        }
    );
}

#[tokio::test]
async fn concurrent_tui_session_scopes_do_not_leak() {
    composition::delivery_logging::instrument(complete_context("parent-session"), async {
        let first = tokio::spawn(composition::delivery_logging::instrument(
            composition::delivery_logging::create_session_scope(
                composition::delivery_logging::capture(),
                "session-a",
            ),
            async {
                tokio::task::yield_now().await;
                composition::delivery_logging::capture()
            },
        ));
        let second = tokio::spawn(composition::delivery_logging::instrument(
            composition::delivery_logging::create_session_scope(
                composition::delivery_logging::capture(),
                "session-b",
            ),
            async {
                tokio::task::yield_now().await;
                composition::delivery_logging::capture()
            },
        ));

        assert_eq!(
            first.await.unwrap(),
            composition::delivery_logging::LogContext {
                session_id: Some("session-a".to_string()),
                ..composition::delivery_logging::LogContext::default()
            }
        );
        assert_eq!(
            second.await.unwrap(),
            composition::delivery_logging::LogContext {
                session_id: Some("session-b".to_string()),
                ..composition::delivery_logging::LogContext::default()
            }
        );
        assert_eq!(
            composition::delivery_logging::capture(),
            complete_context("parent-session")
        );
    })
    .await;
}

#[tokio::test]
async fn tui_session_scope_exit_restores_complete_parent_scope() {
    let parent = complete_context("parent-session");
    composition::delivery_logging::instrument(parent.clone(), async {
        composition::delivery_logging::instrument(
            composition::delivery_logging::create_session_scope(
                composition::delivery_logging::capture(),
                "bootstrap-session",
            ),
            async {
                assert_eq!(
                    composition::delivery_logging::capture(),
                    composition::delivery_logging::LogContext {
                        session_id: Some("bootstrap-session".to_string()),
                        ..composition::delivery_logging::LogContext::default()
                    }
                );
            },
        )
        .await;

        assert_eq!(composition::delivery_logging::capture(), parent);
    })
    .await;
}

/// no-TUI 启动提醒渲染：每条 notice 恰好输出一行文本（含手动下载命令提示），
/// 空列表不产生任何输出。
#[test]
fn render_startup_notices_for_no_tui_prints_each_notice_once() {
    let notices = vec![composition::systemone::StartupNotice {
        message: "System One 模型未安装，评分功能不可用；执行 `aemeath systemone download` 安装"
            .to_string(),
    }];
    let rendered = render_startup_notices_for_no_tui(&notices);
    assert_eq!(
        rendered.matches("aemeath systemone download").count(),
        1,
        "命令提示应恰好出现一次"
    );
    assert_eq!(rendered.lines().count(), 1);

    assert_eq!(
        render_startup_notices_for_no_tui(&[]),
        "",
        "无提醒时不应产生输出"
    );
}

/// TUI 启动提醒渲染：每条 notice 恰好进入一个 System block，渲染后不重复。
#[test]
fn apply_startup_notices_to_tui_appends_each_notice_once() {
    let mut app = crate::tui::App::new(
        "sess-startup-notice".to_string(),
        std::path::PathBuf::from("/tmp"),
        "test-model".to_string(),
    );
    let notices = vec![composition::systemone::StartupNotice {
        message: "System One 模型未安装，评分功能不可用；执行 `aemeath systemone download` 安装"
            .to_string(),
    }];
    apply_startup_notices_to_tui(&mut app, &notices);
    let notice_texts: Vec<&String> = app
        .model
        .conversation
        .timeline
        .items()
        .iter()
        .filter_map(|item| match item {
            crate::tui::model::output_timeline::OutputTimelineItem::System { text, .. } => {
                Some(text)
            }
            _ => None,
        })
        .collect();
    // App 启动自带 banner 等 System block，只断言提醒文本恰好出现一次。
    assert_eq!(
        notice_texts
            .iter()
            .filter(|text| text.contains("aemeath systemone download"))
            .count(),
        1,
        "启动提醒应恰好渲染为一个 System block"
    );

    apply_startup_notices_to_tui(&mut app, &[]);
    let notice_count_after_empty = app
        .model
        .conversation
        .timeline
        .items()
        .iter()
        .filter_map(|item| match item {
            crate::tui::model::output_timeline::OutputTimelineItem::System { text, .. } => {
                Some(text)
            }
            _ => None,
        })
        .filter(|text| text.contains("aemeath systemone download"))
        .count();
    assert_eq!(
        notice_count_after_empty, 1,
        "空列表重复调用不得追加额外 block"
    );
}

/// 受控锁令牌：只承载 session id，验证启动编排顺序，不触碰真实锁目录。
struct FakeStartupLock {
    id: &'static str,
}

impl crate::session_lock::LockSessionId for FakeStartupLock {
    fn locked_session_id(&self) -> &str {
        self.id
    }
}

/// #2258 反例：已有会话上锁失败时 bootstrap（图/元数据/迁移/模型装配）
/// 必须完全未启动。
#[tokio::test]
async fn resume_lock_denied_stops_before_bootstrap_runs() {
    use std::sync::atomic::AtomicBool;

    let bootstrap_started = Arc::new(AtomicBool::new(false));
    let started = bootstrap_started.clone();
    let result: Result<(u8, Option<FakeStartupLock>), StartupLockFailure> =
        run_with_resume_lock_preflight(
            Some("ses-locked"),
            true,
            |session_id, quiet| {
                assert_eq!(session_id, "ses-locked");
                assert!(quiet, "非交互模式必须传入 quiet=true");
                Err(AcquireError::Denied)
            },
            move || async move {
                started.store(true, Ordering::SeqCst);
                7u8
            },
        )
        .await;

    assert!(matches!(result, Err(StartupLockFailure::Denied)));
    assert!(
        !bootstrap_started.load(Ordering::SeqCst),
        "锁被拒绝时不得执行 bootstrap 写入"
    );
}

/// #2258：先上锁、后 bootstrap，且交互/非交互的 quiet 标志原样传递。
#[tokio::test]
async fn resume_lock_is_acquired_before_bootstrap_and_forwards_quiet() {
    use std::sync::Mutex;

    for quiet in [true, false] {
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let lock_events = events.clone();
        let start_events = events.clone();
        let result = run_with_resume_lock_preflight::<FakeStartupLock, _, _, _, _>(
            Some("ses-ordered"),
            quiet,
            move |session_id, seen_quiet| {
                assert_eq!(session_id, "ses-ordered");
                assert_eq!(seen_quiet, quiet);
                lock_events.lock().unwrap().push("acquire");
                Ok(FakeStartupLock { id: "ses-ordered" })
            },
            move || async move {
                start_events.lock().unwrap().push("bootstrap");
                FakeStartupLock { id: "created" }
            },
        )
        .await
        .expect("锁成功后应继续启动");

        assert_eq!(*events.lock().unwrap(), vec!["acquire", "bootstrap"]);
        assert_eq!(result.1.map(|lock| lock.id), Some("ses-ordered"));
        assert_eq!(result.0.id, "created");
    }
}

/// 预取锁与 bootstrap 最终 session id 一致时必须复用，避免同进程自冲突。
#[test]
fn settle_startup_session_lock_reuses_matching_prelocked_session() {
    let settled = settle_startup_session_lock(
        Some(FakeStartupLock { id: "ses-same" }),
        "ses-same",
        true,
        |_, _| panic!("已持有匹配锁时不得再次 acquire"),
    )
    .expect("复用预锁");
    assert_eq!(settled.id, "ses-same");
}

/// 新会话（无预锁）或被重定向到其他 canonical id 时对最终 id 上锁。
#[test]
fn settle_startup_session_lock_acquires_final_session_when_not_prelocked() {
    let acquired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = acquired.clone();
    let lock = settle_startup_session_lock(
        None::<FakeStartupLock>,
        "ses-new",
        false,
        move |session_id, quiet| {
            assert_eq!(session_id, "ses-new");
            assert!(!quiet);
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(FakeStartupLock { id: "ses-new" })
        },
    )
    .expect("新会话上锁");
    assert_eq!(lock.id, "ses-new");
    assert_eq!(acquired.load(Ordering::SeqCst), 1);

    let lock = settle_startup_session_lock(
        Some(FakeStartupLock { id: "ses-alias" }),
        "ses-canonical",
        true,
        |session_id, quiet| {
            assert_eq!(session_id, "ses-canonical");
            assert!(quiet);
            Ok(FakeStartupLock {
                id: "ses-canonical",
            })
        },
    )
    .expect("重定向别名对 canonical id 上锁");
    assert_eq!(lock.id, "ses-canonical");
}

/// 空白 resume 不预取锁，保持原有 bootstrap 报错路径。
#[test]
fn blank_resume_skips_resume_preflight_lock() {
    let held = acquire_resume_session_lock::<FakeStartupLock, _>(Some("   "), true, |_, _| {
        panic!("空白 resume 不应预取锁")
    })
    .expect("无需预锁");
    assert!(held.is_none());
}
