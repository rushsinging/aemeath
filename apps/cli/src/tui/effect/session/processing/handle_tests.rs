use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn pending_processing_handle(dropped: Arc<AtomicBool>) -> ProcessingHandle {
    let join = tokio::spawn(async move {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _flag = DropFlag(dropped);
        std::future::pending::<()>().await;
    });
    ProcessingHandle { join }
}

fn immediate_processing_handle() -> ProcessingHandle {
    ProcessingHandle {
        join: tokio::spawn(async {}),
    }
}

fn short_budget() -> ShutdownBudget {
    ShutdownBudget {
        grace: Duration::from_millis(20),
        abort_reclaim: Duration::from_millis(50),
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_and_save_aborts_and_reclaims_unfinished_task() {
    let dropped = Arc::new(AtomicBool::new(false));
    let handle = pending_processing_handle(dropped.clone());

    let outcome = shutdown_and_save(Some(handle), ShutdownActivity::Idle, short_budget()).await;

    assert_eq!(
        outcome,
        ShutdownOutcome::AbortedAfterTimeout {
            activity: ShutdownActivity::Idle
        },
        "超时后必须报告已中止且清理未确认，而非假报清理完成"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "超时后处理任务必须被实际 abort 并回收，而不是仅记录日志"
    );
}

#[tokio::test]
async fn shutdown_and_save_already_stopped_when_no_processing_task() {
    let outcome = shutdown_and_save(None, ShutdownActivity::Idle, short_budget()).await;
    assert_eq!(
        outcome,
        ShutdownOutcome::AlreadyStopped {
            activity: ShutdownActivity::Idle
        }
    );
}

#[tokio::test]
async fn shutdown_and_save_reports_cleaned_up_when_idle_task_finishes() {
    let outcome = shutdown_and_save(
        Some(immediate_processing_handle()),
        ShutdownActivity::Idle,
        short_budget(),
    )
    .await;
    assert_eq!(
        outcome,
        ShutdownOutcome::CleanedUp {
            activity: ShutdownActivity::Idle
        }
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_and_save_active_tool_outcome_carries_tool_activity() {
    let dropped = Arc::new(AtomicBool::new(false));
    let handle = pending_processing_handle(dropped);

    let outcome = shutdown_and_save(
        Some(handle),
        ShutdownActivity::ToolExecuting,
        short_budget(),
    )
    .await;

    assert_eq!(
        outcome,
        ShutdownOutcome::AbortedAfterTimeout {
            activity: ShutdownActivity::ToolExecuting
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_and_save_reports_unconfirmed_without_waiting_forever() {
    let join = tokio::spawn(async {
        // 同步阻塞点不会被 tokio abort 立即打断：abort 后回收预算内无法确认结束。
        std::thread::sleep(Duration::from_millis(1_000));
    });
    let budget = ShutdownBudget {
        grace: Duration::from_millis(20),
        abort_reclaim: Duration::from_millis(20),
    };
    let started = std::time::Instant::now();
    let outcome = shutdown_and_save(
        Some(ProcessingHandle { join }),
        ShutdownActivity::ModelInvoking,
        budget,
    )
    .await;
    let elapsed = started.elapsed();

    assert_eq!(
        outcome,
        ShutdownOutcome::CleanupUnconfirmed {
            activity: ShutdownActivity::ModelInvoking
        },
        "abort 回收超时不得假报清理完成"
    );
    assert!(
        elapsed < Duration::from_millis(700),
        "shutdown_and_save 不得无限等待，实际耗时={elapsed:?}"
    );
}
