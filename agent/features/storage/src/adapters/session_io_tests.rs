use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::adapters::FileSystemDatasetAdapter;
use crate::domain::{
    DatasetKeyData, DatasetMemberData, DurabilityData, SafePathSegmentData, StorageNamespaceData,
    WriteOptionsData,
};
use crate::ports::AtomicDatasetPort;

use super::{SessionIoAdapter, SessionIoLimits, SessionIoSnapshot};

fn session_key(name: &str) -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![SafePathSegmentData::from_str(name).expect("valid dataset segment")],
    )
    .expect("valid session dataset key")
}

fn member(name: &str, body: &[u8]) -> DatasetMemberData {
    DatasetMemberData::new(
        SafePathSegmentData::from_str(name).expect("valid member name"),
        body.to_vec(),
    )
}

fn write_options() -> WriteOptionsData {
    WriteOptionsData::new(DurabilityData::ProcessCrashSafe)
}

fn lock_dataset(root: &std::path::Path, key: &DatasetKeyData) -> std::fs::File {
    let path = root
        .join(StorageNamespaceData::Session.as_str())
        .join(key.segments()[0].as_str())
        .join("dataset.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .expect("open dataset lock file");
    fs2::FileExt::lock_exclusive(&file).expect("acquire real OS dataset lock");
    file
}

fn unlock_dataset(file: &std::fs::File) {
    fs2::FileExt::unlock(file).expect("release real OS dataset lock");
}

#[tokio::test]
async fn session_lock_timeout_reports_unavailable_and_allows_retry() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = crate::wire_file_system_dataset(dir.path()).expect("dataset port");
    let key = session_key("busy");
    let initial = port.read_manifest(&key).await.unwrap();
    let file = lock_dataset(dir.path(), &key);
    let error = port.read_manifest(&key).await.expect_err("lock timeout");
    unlock_dataset(&file);
    assert_eq!(error.category(), share::error::ErrorCategory::Unavailable);
    let retry = port.read_manifest(&key).await.unwrap();
    assert_eq!(retry.revision(), initial.revision());
}

#[tokio::test(flavor = "current_thread")]
async fn session_io_does_not_block_single_thread_runtime_on_real_os_lock() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = crate::wire_file_system_dataset(dir.path()).expect("dataset port");
    let key = session_key("runtime-lock");
    let _initial = port
        .read_manifest(&key)
        .await
        .expect("initial manifest before locking");

    let lock_file = lock_dataset(dir.path(), &key);
    let released = Arc::new(AtomicBool::new(false));
    let heartbeat_before_release = Arc::new(AtomicBool::new(false));

    let released_by_releaser = Arc::clone(&released);
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        released_by_releaser.store(true, Ordering::SeqCst);
        unlock_dataset(&lock_file);
    });

    let observed_release = Arc::clone(&released);
    let heartbeat_flag = Arc::clone(&heartbeat_before_release);
    let heartbeat = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if !observed_release.load(Ordering::SeqCst) {
            heartbeat_flag.store(true, Ordering::SeqCst);
        }
    });

    let blocked_port = Arc::clone(&port);
    let blocked_key = key.clone();
    let blocked = tokio::spawn(async move { blocked_port.read_manifest(&blocked_key).await });

    let heartbeat_joined = tokio::time::timeout(Duration::from_secs(3), heartbeat)
        .await
        .expect("心跳任务超时");
    assert!(heartbeat_joined.is_ok(), "心跳任务异常结束");
    let blocked_joined = tokio::time::timeout(Duration::from_secs(3), blocked)
        .await
        .expect("被 OS 锁阻塞的会话读超时");
    assert!(
        blocked_joined.expect("blocked task join").is_ok(),
        "释放 OS 锁后会话读应成功"
    );
    let _ = releaser.join();
    assert!(
        heartbeat_before_release.load(Ordering::SeqCst),
        "真实 OS 锁阻塞会话 I/O 时，单线程运行时无法继续响应其它任务"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn session_key_is_fifo_and_other_session_keeps_moving() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = crate::wire_file_system_dataset(dir.path()).expect("dataset port");
    let key_a = session_key("fifo-a");
    let key_b = session_key("fifo-b");
    let base_a = port
        .read_manifest(&key_a)
        .await
        .expect("base manifest for a")
        .revision()
        .clone();
    let base_b = port
        .read_manifest(&key_b)
        .await
        .expect("base manifest for b")
        .revision()
        .clone();

    let lock_file = lock_dataset(dir.path(), &key_a);
    let (other_done_tx, other_done_rx) = std::sync::mpsc::channel::<()>();
    let other_progressed = Arc::new(AtomicBool::new(false));
    let progress_flag = Arc::clone(&other_progressed);
    let releaser = std::thread::spawn(move || {
        let progressed = other_done_rx
            .recv_timeout(Duration::from_millis(800))
            .is_ok();
        progress_flag.store(progressed, Ordering::SeqCst);
        unlock_dataset(&lock_file);
    });

    let first_port = Arc::clone(&port);
    let first_key = key_a.clone();
    let first_base = base_a.clone();
    let first = tokio::spawn(async move {
        first_port
            .commit_atomic(
                &first_key,
                &first_base,
                &[member("value", b"first")],
                write_options(),
            )
            .await
    });

    let second_port = Arc::clone(&port);
    let second_key = key_a.clone();
    let second_base = base_a.clone();
    let second = tokio::spawn(async move {
        second_port
            .commit_atomic(
                &second_key,
                &second_base,
                &[member("value", b"second")],
                write_options(),
            )
            .await
    });

    let other_port = Arc::clone(&port);
    let other = tokio::spawn(async move {
        let result = other_port
            .commit_atomic(
                &key_b,
                &base_b,
                &[member("value", b"other")],
                write_options(),
            )
            .await;
        let _ = other_done_tx.send(());
        result
    });

    let other_result = tokio::time::timeout(Duration::from_secs(3), other)
        .await
        .expect("其它会话请求超时")
        .expect("other join");
    assert!(
        other_result.is_ok(),
        "单会话锁阻塞时其它会话写应推进: {other_result:?}"
    );
    let first_result = tokio::time::timeout(Duration::from_secs(3), first)
        .await
        .expect("同 key 首个请求超时")
        .expect("first join");
    let second_result = tokio::time::timeout(Duration::from_secs(3), second)
        .await
        .expect("同 key 第二个请求超时")
        .expect("second join");
    let _ = releaser.join();
    assert!(
        other_progressed.load(Ordering::SeqCst),
        "单会话 OS 锁阻塞期间，其它会话请求未获得推进"
    );
    assert!(
        first_result.is_ok(),
        "同 key 首个写应成功: {first_result:?}"
    );
    assert!(
        second_result.is_err(),
        "同 key 第二个写必须落在首个写之后（FIFO + CAS 拒绝陈旧修订）"
    );
}

fn internal_port(root: &std::path::Path, limits: SessionIoLimits) -> SessionIoAdapter {
    let inner = Arc::new(FileSystemDatasetAdapter::new(root).expect("adapter init"));
    SessionIoAdapter::with_limits(inner, limits)
}

async fn wait_until(adapter: &SessionIoAdapter, condition: impl Fn(SessionIoSnapshot) -> bool) {
    for _ in 0..400 {
        let snapshot = adapter.snapshot();
        if condition(snapshot) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("等待队列状态超时：{:?}", adapter.snapshot());
}

#[tokio::test(flavor = "current_thread")]
async fn session_io_rejects_requests_over_count_capacity_with_readable_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 1,
            max_pending_requests: 2,
            max_pending_bytes: 1024 * 1024,
        },
    ));
    let key_a = session_key("count-a");
    let key_b = session_key("count-b");
    let key_c = session_key("count-c");
    port.read_manifest(&key_a).await.expect("seed a");
    let lock_file = lock_dataset(dir.path(), &key_a);

    let first_port = Arc::clone(&port);
    let first_key = key_a.clone();
    let first = tokio::spawn(async move { first_port.read_manifest(&first_key).await });
    wait_until(&port, |snapshot| {
        snapshot.pending_requests == 1 && snapshot.running_keys == 1
    })
    .await;

    let second_port = Arc::clone(&port);
    let second_key = key_b.clone();
    let second = tokio::spawn(async move { second_port.read_manifest(&second_key).await });
    wait_until(&port, |snapshot| {
        snapshot.pending_requests == 2 && snapshot.queued == 1
    })
    .await;

    let rejected = port
        .read_manifest(&key_c)
        .await
        .expect_err("请求数达到上限必须拒绝");
    assert!(
        rejected.message().contains("未接纳"),
        "拒绝错误应可读且标注未接纳: {}",
        rejected.message()
    );
    assert!(
        rejected.message().contains("上限"),
        "拒绝错误应说明上限: {}",
        rejected.message()
    );

    unlock_dataset(&lock_file);
    first.await.expect("first join").expect("first read");
    second.await.expect("second join").expect("second read");
    wait_until(&port, |snapshot| {
        snapshot.pending_requests == 0 && snapshot.running_keys == 0
    })
    .await;
    port.read_manifest(&key_c)
        .await
        .expect("容量释放后重试应被接纳");
}

#[tokio::test(flavor = "current_thread")]
async fn session_io_rejects_requests_over_byte_budget_with_readable_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 1,
            max_pending_requests: 10,
            max_pending_bytes: 600,
        },
    ));
    let key_a = session_key("byte-a");
    let key_b = session_key("byte-b");
    port.read_manifest(&key_a).await.expect("seed a");
    let base_b = port
        .read_manifest(&key_b)
        .await
        .expect("seed b")
        .revision()
        .clone();
    let lock_file = lock_dataset(dir.path(), &key_a);

    let first_port = Arc::clone(&port);
    let first_key = key_a.clone();
    let first = tokio::spawn(async move { first_port.read_manifest(&first_key).await });
    wait_until(&port, |snapshot| {
        snapshot.running_keys == 1 && snapshot.pending_bytes > 0
    })
    .await;

    let large_body = vec![1u8; 200];
    let rejected = port
        .commit_atomic(
            &key_b,
            &base_b,
            &[member("value", &large_body)],
            write_options(),
        )
        .await
        .expect_err("累计字节预算超限必须拒绝");
    assert!(
        rejected.message().contains("未接纳"),
        "字节超限拒绝应可读: {}",
        rejected.message()
    );
    assert!(
        rejected.message().contains("字节"),
        "字节超限拒绝应说明字节预算: {}",
        rejected.message()
    );

    unlock_dataset(&lock_file);
    first.await.expect("first join").expect("first read");
    wait_until(&port, |snapshot| snapshot.pending_bytes == 0).await;
    port.commit_atomic(
        &key_b,
        &base_b,
        &[member("value", &large_body)],
        write_options(),
    )
    .await
    .expect("预算释放后同一请求应被接纳");
}

#[tokio::test(flavor = "current_thread")]
async fn oversized_transaction_has_dedicated_slot_without_consuming_normal_budget() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 2,
            max_pending_requests: 8,
            max_pending_bytes: 600,
        },
    ));
    let key_big = session_key("big-a");
    let key_small = session_key("small-b");
    let key_other_big = session_key("big-c");
    let base_big = port
        .read_manifest(&key_big)
        .await
        .expect("seed big-a")
        .revision()
        .clone();
    let base_small = port
        .read_manifest(&key_small)
        .await
        .expect("seed small-b")
        .revision()
        .clone();
    let base_other_big = port
        .read_manifest(&key_other_big)
        .await
        .expect("seed big-c")
        .revision()
        .clone();
    let lock_file = lock_dataset(dir.path(), &key_big);

    let big_body = vec![7u8; 2048];
    let big_port = Arc::clone(&port);
    let big_key = key_big.clone();
    let big = tokio::spawn(async move {
        big_port
            .commit_atomic(
                &big_key,
                &base_big,
                &[member("value", &big_body)],
                write_options(),
            )
            .await
    });
    wait_until(&port, |snapshot| {
        snapshot.oversized_pending && snapshot.running_keys == 1
    })
    .await;

    let small_result = port
        .commit_atomic(
            &key_small,
            &base_small,
            &[member("value", b"ok")],
            write_options(),
        )
        .await;
    assert!(
        small_result.is_ok(),
        "超大请求在途不应占用普通字节预算: {small_result:?}"
    );

    let other_big_body = vec![9u8; 2048];
    let rejected = port
        .commit_atomic(
            &key_other_big,
            &base_other_big,
            &[member("value", &other_big_body)],
            write_options(),
        )
        .await
        .expect_err("第二个超大请求应被拒绝");
    assert!(
        rejected.message().contains("未接纳"),
        "超大槽位拒绝应可读: {}",
        rejected.message()
    );
    assert!(
        rejected.message().contains("超大"),
        "超大槽位拒绝应说明超大请求: {}",
        rejected.message()
    );

    unlock_dataset(&lock_file);
    big.await
        .expect("big join")
        .expect("首个超大事务应正常完成");
    wait_until(&port, |snapshot| {
        !snapshot.oversized_pending && snapshot.running_keys == 0 && snapshot.queued == 0
    })
    .await;
    port.commit_atomic(
        &key_other_big,
        &base_other_big,
        &[member("value", &other_big_body)],
        write_options(),
    )
    .await
    .expect("超大槽位释放后重试应成功");
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_queue_waiter_does_not_execute_unstarted_write() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 1,
            max_pending_requests: 8,
            max_pending_bytes: 1024 * 1024,
        },
    ));
    let key_block = session_key("cancel-block");
    let key_cancelled = session_key("cancel-write");
    port.read_manifest(&key_block)
        .await
        .expect("seed blocking key");
    let base_cancelled = port
        .read_manifest(&key_cancelled)
        .await
        .expect("seed cancelled key")
        .revision()
        .clone();
    let lock_file = lock_dataset(dir.path(), &key_block);

    let blocked_port = Arc::clone(&port);
    let blocked_key = key_block.clone();
    let blocked = tokio::spawn(async move { blocked_port.read_manifest(&blocked_key).await });
    wait_until(&port, |snapshot| snapshot.running_keys == 1).await;

    let write_port = Arc::clone(&port);
    let write_key = key_cancelled.clone();
    let write_base = base_cancelled.clone();
    let write = tokio::spawn(async move {
        write_port
            .commit_atomic(
                &write_key,
                &write_base,
                &[member("value", b"cancelled")],
                write_options(),
            )
            .await
    });
    wait_until(&port, |snapshot| {
        snapshot.queued == 1 && snapshot.pending_requests == 2
    })
    .await;

    write.abort();
    let aborted = write.await.expect_err("已取消任务不应返回回执");
    assert!(aborted.is_cancelled(), "任务应以取消结束");
    wait_until(&port, |snapshot| {
        snapshot.queued == 0 && snapshot.pending_requests == 1
    })
    .await;

    unlock_dataset(&lock_file);
    blocked.await.expect("blocked join").expect("blocked read");
    let listed = port
        .list_datasets(StorageNamespaceData::Session)
        .await
        .expect("list session datasets");
    assert!(
        !listed.iter().any(|key| key == &key_cancelled),
        "已取消的排队写不应被执行"
    );
    port.commit_atomic(
        &key_cancelled,
        &base_cancelled,
        &[member("value", b"retried")],
        write_options(),
    )
    .await
    .expect("未执行写后原期望修订仍应可提交");
}

#[tokio::test(flavor = "current_thread")]
async fn started_write_is_not_reported_early_and_finishes_after_waiter_cancellation() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 2,
            max_pending_requests: 8,
            max_pending_bytes: 1024 * 1024,
        },
    ));
    let key = session_key("started-write");
    let base = port
        .read_manifest(&key)
        .await
        .expect("seed started write")
        .revision()
        .clone();
    let lock_file = lock_dataset(dir.path(), &key);

    let write_port = Arc::clone(&port);
    let write_key = key.clone();
    let write_base = base.clone();
    let write = tokio::spawn(async move {
        write_port
            .commit_atomic(
                &write_key,
                &write_base,
                &[member("value", b"started")],
                write_options(),
            )
            .await
    });
    wait_until(&port, |snapshot| {
        snapshot.running_keys == 1 && snapshot.queued == 0
    })
    .await;
    assert!(!write.is_finished(), "已开始的写不得在落盘前提前返回成功");

    write.abort();
    let aborted = write.await.expect_err("调用方取消不应收到成功回执");
    assert!(aborted.is_cancelled(), "调用方应观察为任务取消");
    unlock_dataset(&lock_file);
    wait_until(&port, |snapshot| {
        snapshot.running_keys == 0 && snapshot.pending_requests == 0
    })
    .await;

    let manifest = port
        .read_manifest(&key)
        .await
        .expect("read manifest after started write");
    assert_ne!(
        manifest.revision(),
        &base,
        "已开始的写必须在等待者取消后继续完成落盘"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn non_session_requests_bypass_session_queue_and_do_not_start_workers() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 4,
            max_pending_requests: 0,
            max_pending_bytes: 1024 * 1024,
        },
    );
    assert!(!port.snapshot().workers_started);

    let memory_key = DatasetKeyData::new(
        StorageNamespaceData::Memory,
        vec![SafePathSegmentData::from_str("memory-key").expect("valid memory segment")],
    )
    .expect("valid memory key");
    let base = port
        .read_manifest(&memory_key)
        .await
        .expect("memory read passthrough")
        .revision()
        .clone();
    let receipt = port
        .commit_atomic(
            &memory_key,
            &base,
            &[member("value", b"mem")],
            write_options(),
        )
        .await
        .expect("memory commit passthrough");
    assert_ne!(receipt.revision(), &base);
    assert!(
        !port.snapshot().workers_started,
        "非 Session 透传不得启动会话工作线程"
    );

    let session = session_key("rejected-session");
    let rejected = port
        .read_manifest(&session)
        .await
        .expect_err("零容量下 Session 请求必须被拒绝");
    assert!(
        rejected.message().contains("未接纳"),
        "Session 拒绝错误应可读: {}",
        rejected.message()
    );
    assert_eq!(port.snapshot().pending_requests, 0);
}

#[tokio::test]
async fn worker_start_failure_resolves_an_already_admitted_waiter() {
    let dir = tempfile::tempdir().unwrap();
    let port = internal_port(dir.path(), SessionIoLimits::default());
    // 复现首个请求已接纳、线程还未成功启动的窗口。
    port.shared.lock_state().workers_started = true;
    let key = session_key("failed-worker");
    let mut request = port.read_manifest(&key);
    tokio::select! {
        biased;
        result = &mut request => panic!("任务尚未调度：{result:?}"),
        () = tokio::task::yield_now() => {}
    }
    assert_eq!(port.snapshot().queued, 1);
    port.shared.fail_workers("工作线程初始化失败".to_owned());
    let error = tokio::time::timeout(Duration::from_secs(1), request)
        .await
        .expect("已排队请求必须被唤醒")
        .unwrap_err();
    assert!(error.message().contains("工作线程初始化失败"));
    assert!(port.read_manifest(&key).await.is_err());
    assert_eq!(port.snapshot().pending_requests, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_adapter_does_not_wait_for_blocked_worker_or_queued_tasks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let port = Arc::new(internal_port(
        dir.path(),
        SessionIoLimits {
            max_concurrency: 1,
            max_pending_requests: 8,
            max_pending_bytes: 1024 * 1024,
        },
    ));
    let key_block = session_key("shutdown-block");
    port.read_manifest(&key_block)
        .await
        .expect("seed shutdown key");
    let lock_file = lock_dataset(dir.path(), &key_block);

    let blocked_port = Arc::clone(&port);
    let blocked_key = key_block.clone();
    let blocked = tokio::spawn(async move { blocked_port.read_manifest(&blocked_key).await });
    wait_until(&port, |snapshot| snapshot.running_keys == 1).await;

    let queued_port = Arc::clone(&port);
    let queued_key = session_key("shutdown-queued");
    let queued = tokio::spawn(async move { queued_port.read_manifest(&queued_key).await });
    wait_until(&port, |snapshot| snapshot.queued == 1).await;
    blocked.abort();
    queued.abort();
    assert!(blocked.await.expect_err("blocked cancel").is_cancelled());
    assert!(queued.await.expect_err("queued cancel").is_cancelled());

    let started = std::time::Instant::now();
    drop(port);
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "包装器销毁不得等待被阻塞的工作线程"
    );
    unlock_dataset(&lock_file);
    tokio::time::sleep(Duration::from_millis(100)).await;
}
