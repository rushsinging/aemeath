//! Session 命名空间的有界异步 I/O 调度包装器。
//!
//! 仅拦截 [`StorageNamespaceData::Session`] 的数据集 I/O：读、写、列表、删除、
//! 隔离与提升均进入有界任务队列，由惰性启动的独立阻塞工作线程执行（每个线程
//! 持有自己的 Tokio `current_thread` runtime 并以 `block_on` 驱动 adapter 的
//! 异步方法），因此不依赖调用者所在的 Tokio 运行时，也不会阻塞调用者运行时。
//! 非 Session 命名空间直接透传原 adapter。
//!
//! 调度语义：
//! - 同一数据集 key 严格 FIFO 串行（一次只允许一个任务在途），不同 key 可并发，
//!   总并发受工作线程数限制；队头 key 被 OS 锁卡住时其它 key 仍会被继续调度。
//! - 普通请求受请求数与请求字节预算约束，超载立即返回可读的「未接纳」错误。
//! - 单条请求字节数超过总字节预算时使用独立超大事务槽位，不占用普通预算，
//!   同一时刻只允许一个超大请求在途，避免超大事务被误伤或无限堆积。
//! - 等待者取消只移除尚未开始的排队任务并释放预算；已经开始执行的任务继续
//!   运行到完成，绝不提前返回成功。
//! - 包装器销毁时只设置关闭标记并唤醒工作线程（不 join、不阻塞运行时）；
//!   工作线程仅持有共享状态 `Arc`，不反向持有包装器，避免 `Arc` 环。

mod constants;

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use super::FileSystemDatasetAdapter;
use crate::domain::{
    DatasetChangeSetData, DatasetCommitReceiptData, DatasetKeyData, DatasetManifestData,
    DatasetMemberData, DatasetReadOutcomeData, DatasetRevisionData, DeleteOptionsData,
    DeleteOutcomeData, GenerationData, QuarantineOutcomeData, QuarantineReason,
    SafePathSegmentData, StorageError, StorageErrorKind, StorageNamespaceData,
    TransactionScopeData, WriteOptionsData,
};
use crate::ports::AtomicDatasetPort;
use share::error::DomainError;

type JobFn = Box<dyn FnOnce(&FileSystemDatasetAdapter, &Runtime) + Send>;

#[derive(Clone, Eq, Hash, PartialEq)]
enum TaskKey {
    Dataset(DatasetKeyData),
    NamespaceList(StorageNamespaceData),
}

struct Task {
    key: TaskKey,
    bytes: usize,
    oversized: bool,
    job: Mutex<Option<JobFn>>,
}

impl Task {
    fn take_job(&self) -> Option<JobFn> {
        self.job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

#[derive(Clone, Copy, Debug)]
struct SessionIoLimits {
    max_concurrency: usize,
    max_pending_requests: usize,
    max_pending_bytes: usize,
}

impl Default for SessionIoLimits {
    fn default() -> Self {
        Self {
            max_concurrency: constants::MAX_CONCURRENCY,
            max_pending_requests: constants::MAX_PENDING_REQUESTS,
            max_pending_bytes: constants::MAX_PENDING_BYTES,
        }
    }
}

struct State {
    queue: VecDeque<Arc<Task>>,
    pending_requests: usize,
    pending_bytes: usize,
    oversized_pending: bool,
    running_keys: HashSet<TaskKey>,
    workers_started: bool,
    shutting_down: bool,
    unavailable: Option<String>,
}

struct SharedState {
    inner: Arc<FileSystemDatasetAdapter>,
    limits: SessionIoLimits,
    state: Mutex<State>,
    available: Condvar,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct SessionIoSnapshot {
    queued: usize,
    running_keys: usize,
    pending_requests: usize,
    pending_bytes: usize,
    oversized_pending: bool,
    workers_started: bool,
}

/// 私有会话 I/O 包装器：仅由 `wire_file_system_dataset` 构造。
pub(crate) struct SessionIoAdapter {
    shared: Arc<SharedState>,
}

impl SessionIoAdapter {
    pub(crate) fn new(inner: Arc<FileSystemDatasetAdapter>) -> Self {
        Self::build(inner, SessionIoLimits::default())
    }

    fn build(inner: Arc<FileSystemDatasetAdapter>, limits: SessionIoLimits) -> Self {
        Self {
            shared: Arc::new(SharedState {
                inner,
                limits,
                state: Mutex::new(State {
                    queue: VecDeque::new(),
                    pending_requests: 0,
                    pending_bytes: 0,
                    oversized_pending: false,
                    running_keys: HashSet::new(),
                    workers_started: false,
                    shutting_down: false,
                    unavailable: None,
                }),
                available: Condvar::new(),
            }),
        }
    }

    #[cfg(test)]
    fn with_limits(inner: Arc<FileSystemDatasetAdapter>, limits: SessionIoLimits) -> Self {
        Self::build(inner, limits)
    }

    #[cfg(test)]
    fn snapshot(&self) -> SessionIoSnapshot {
        let state = self.shared.lock_state();
        SessionIoSnapshot {
            queued: state.queue.len(),
            running_keys: state.running_keys.len(),
            pending_requests: state.pending_requests,
            pending_bytes: state.pending_bytes,
            oversized_pending: state.oversized_pending,
            workers_started: state.workers_started,
        }
    }
}

impl Drop for SessionIoAdapter {
    fn drop(&mut self) {
        self.shared.begin_shutdown();
    }
}

impl SharedState {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ensure_workers_started(self: &Arc<Self>) {
        let should_start = {
            let mut state = self.lock_state();
            if state.workers_started || state.shutting_down {
                false
            } else {
                state.workers_started = true;
                true
            }
        };
        if !should_start {
            return;
        }
        let worker_count = self.limits.max_concurrency.max(1);
        let mut spawned = 0usize;
        for index in 0..worker_count {
            let shared = Arc::clone(self);
            let name = format!("{}-{index}", constants::WORKER_THREAD_NAME);
            match std::thread::Builder::new()
                .name(name)
                .spawn(move || shared.worker_loop())
            {
                Ok(_handle) => spawned += 1,
                Err(_error) => {
                    log::error!(
                        target: crate::LOG_TARGET,
                        "session_io worker thread spawn failed"
                    );
                }
            }
        }
        if spawned == 0 {
            self.fail_workers("会话存储 I/O 执行线程启动失败".to_string());
        }
    }

    fn worker_loop(self: Arc<Self>) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_error) => {
                log::error!(
                    target: crate::LOG_TARGET,
                    "session_io runtime init failed"
                );
                self.fail_workers("会话存储 I/O 执行运行时初始化失败".to_string());
                return;
            }
        };
        while let Some(task) = self.next_job() {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(job) = task.take_job() {
                    job(&self.inner, &runtime);
                }
            }));
            if outcome.is_err() {
                log::error!(
                    target: crate::LOG_TARGET,
                    "session_io job panicked; releasing key and capacity"
                );
            }
            self.finish_job(&task);
        }
    }

    fn next_job(&self) -> Option<Arc<Task>> {
        let mut state = self.lock_state();
        loop {
            if state.shutting_down {
                return None;
            }
            let runnable_index = state
                .queue
                .iter()
                .position(|task| !state.running_keys.contains(&task.key));
            if let Some(index) = runnable_index {
                if let Some(task) = state.queue.remove(index) {
                    state.running_keys.insert(task.key.clone());
                    return Some(task);
                }
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finish_job(&self, task: &Task) {
        let mut state = self.lock_state();
        state.running_keys.remove(&task.key);
        if task.oversized {
            state.oversized_pending = false;
        } else {
            state.pending_requests = state.pending_requests.saturating_sub(1);
            state.pending_bytes = state.pending_bytes.saturating_sub(task.bytes);
        }
        drop(state);
        self.available.notify_all();
    }

    fn cancel_pending(&self, task: &Arc<Task>) {
        let removed = {
            let mut state = self.lock_state();
            let Some(index) = state
                .queue
                .iter()
                .position(|queued| Arc::ptr_eq(queued, task))
            else {
                return;
            };
            let removed = state.queue.remove(index);
            if let Some(removed) = &removed {
                if removed.oversized {
                    state.oversized_pending = false;
                } else {
                    state.pending_requests = state.pending_requests.saturating_sub(1);
                    state.pending_bytes = state.pending_bytes.saturating_sub(removed.bytes);
                }
            }
            removed
        };
        if let Some(removed) = removed {
            let _ = removed.take_job();
        }
        self.available.notify_all();
    }

    fn fail_workers(&self, reason: String) {
        self.shutdown(Some(reason));
    }

    fn begin_shutdown(&self) {
        self.shutdown(None);
    }

    fn shutdown(&self, reason: Option<String>) {
        let drained = {
            let mut state = self.lock_state();
            if state.unavailable.is_none() {
                state.unavailable = reason;
            }
            state.shutting_down = true;
            state.pending_requests = 0;
            state.pending_bytes = 0;
            state.oversized_pending = false;
            std::mem::take(&mut state.queue)
        };
        // 等待者也持有 Task。必须单独释放闭包中的发送端才能唤醒等待者。
        for task in drained {
            drop(task.take_job());
        }
        self.available.notify_all();
    }

    fn submit<T: Send + 'static>(
        self: &Arc<Self>,
        key: TaskKey,
        bytes: usize,
        run: impl FnOnce(&FileSystemDatasetAdapter, &Runtime) -> Result<T, DomainError> + Send + 'static,
    ) -> Result<Waiter<T>, DomainError> {
        let oversized = bytes > self.limits.max_pending_bytes;
        let (sender, receiver) = oneshot::channel();
        let task = Arc::new(Task {
            key,
            bytes,
            oversized,
            job: Mutex::new(Some(Box::new(move |adapter, runtime| {
                let result = run(adapter, runtime);
                let _ = sender.send(result);
            }))),
        });
        {
            let mut state = self.lock_state();
            if state.shutting_down {
                let reason = state
                    .unavailable
                    .clone()
                    .unwrap_or_else(|| "会话存储 I/O 执行线程已关闭".to_string());
                return Err(queue_not_accepted(&reason));
            }
            if oversized {
                if state.oversized_pending {
                    return Err(queue_not_accepted("已有超大请求在途，超大事务槽位已被占用"));
                }
                state.oversized_pending = true;
            } else {
                if state.pending_requests >= self.limits.max_pending_requests {
                    return Err(queue_not_accepted(&format!(
                        "排队请求数已达上限 {}",
                        self.limits.max_pending_requests
                    )));
                }
                if state.pending_bytes.saturating_add(bytes) > self.limits.max_pending_bytes {
                    return Err(queue_not_accepted(&format!(
                        "排队请求字节数将超过上限 {} 字节",
                        self.limits.max_pending_bytes
                    )));
                }
                state.pending_requests += 1;
                state.pending_bytes = state.pending_bytes.saturating_add(bytes);
            }
            state.queue.push_back(Arc::clone(&task));
        }
        self.ensure_workers_started();
        self.available.notify_all();
        Ok(Waiter {
            shared: Arc::clone(self),
            task: Some(task),
            receiver,
        })
    }
}

struct Waiter<T> {
    shared: Arc<SharedState>,
    task: Option<Arc<Task>>,
    receiver: oneshot::Receiver<Result<T, DomainError>>,
}

impl<T> Future for Waiter<T> {
    type Output = Result<T, DomainError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match Pin::new(&mut this.receiver).poll(context) {
            Poll::Ready(Ok(result)) => {
                this.task = None;
                Poll::Ready(result)
            }
            Poll::Ready(Err(_closed)) => {
                this.task = None;
                let state = this.shared.lock_state();
                Poll::Ready(Err(match &state.unavailable {
                    Some(reason) => queue_not_accepted(reason),
                    None => DomainError::from(StorageError::new(
                        StorageErrorKind::Io,
                        "会话存储执行结果未知，请先重新读取已提交版本",
                    )),
                }))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T> Drop for Waiter<T> {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            self.shared.cancel_pending(&task);
        }
    }
}

fn queue_not_accepted(detail: &str) -> DomainError {
    DomainError::from(StorageError::new(
        StorageErrorKind::Io,
        format!("会话存储 I/O 未接纳请求：{detail}"),
    ))
}

fn names_request_bytes(names: &[SafePathSegmentData]) -> usize {
    names.iter().fold(0usize, |total, name| {
        total.saturating_add(name.as_str().len())
    })
}

fn key_request_bytes(key: &DatasetKeyData) -> usize {
    names_request_bytes(key.segments()).saturating_add(constants::REQUEST_OVERHEAD_BYTES)
}

fn members_request_bytes(key: &DatasetKeyData, members: &[DatasetMemberData]) -> usize {
    members
        .iter()
        .fold(key_request_bytes(key), |total, member| {
            total
                .saturating_add(member.name().as_str().len())
                .saturating_add(member.bytes().len())
        })
}

fn incremental_request_bytes(key: &DatasetKeyData, changes: &DatasetChangeSetData) -> usize {
    let mut bytes = key_request_bytes(key);
    for change in changes.new_members() {
        let member = change.member();
        bytes = bytes
            .saturating_add(member.name().as_str().len())
            .saturating_add(member.bytes().len());
    }
    for reused in changes.reused_members() {
        bytes = bytes.saturating_add(reused.name().as_str().len());
    }
    bytes.saturating_add(names_request_bytes(changes.removed_members()))
}

#[async_trait]
impl AtomicDatasetPort for SessionIoAdapter {
    async fn read_manifest(
        &self,
        dataset: &DatasetKeyData,
    ) -> Result<DatasetManifestData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::read_manifest(self.shared.inner.as_ref(), dataset).await;
        }
        let owned = dataset.clone();
        let bytes = key_request_bytes(dataset);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::read_manifest(adapter, &owned))
                },
            )?
            .await
    }

    async fn list_datasets(
        &self,
        namespace: StorageNamespaceData,
    ) -> Result<Vec<DatasetKeyData>, DomainError> {
        if namespace != StorageNamespaceData::Session {
            return AtomicDatasetPort::list_datasets(self.shared.inner.as_ref(), namespace).await;
        }
        self.shared
            .submit(
                TaskKey::NamespaceList(namespace),
                constants::REQUEST_OVERHEAD_BYTES,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::list_datasets(adapter, namespace))
                },
            )?
            .await
    }

    async fn delete_all_generations(
        &self,
        dataset: &DatasetKeyData,
        options: DeleteOptionsData,
    ) -> Result<DeleteOutcomeData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::delete_all_generations(
                self.shared.inner.as_ref(),
                dataset,
                options,
            )
            .await;
        }
        let owned = dataset.clone();
        let bytes = key_request_bytes(dataset);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::delete_all_generations(
                        adapter, &owned, options,
                    ))
                },
            )?
            .await
    }

    async fn read_consistent(
        &self,
        dataset: &DatasetKeyData,
        members: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::read_consistent(
                self.shared.inner.as_ref(),
                dataset,
                members,
            )
            .await;
        }
        let owned_key = dataset.clone();
        let owned_members = members.to_vec();
        let bytes = key_request_bytes(dataset).saturating_add(names_request_bytes(members));
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::read_consistent(
                        adapter,
                        &owned_key,
                        &owned_members,
                    ))
                },
            )?
            .await
    }

    async fn read_previous(
        &self,
        dataset: &DatasetKeyData,
        members: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::read_previous(self.shared.inner.as_ref(), dataset, members)
                .await;
        }
        let owned_key = dataset.clone();
        let owned_members = members.to_vec();
        let bytes = key_request_bytes(dataset).saturating_add(names_request_bytes(members));
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::read_previous(
                        adapter,
                        &owned_key,
                        &owned_members,
                    ))
                },
            )?
            .await
    }

    async fn commit_atomic(
        &self,
        dataset: &DatasetKeyData,
        expected: &DatasetRevisionData,
        members: &[DatasetMemberData],
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::commit_atomic(
                self.shared.inner.as_ref(),
                dataset,
                expected,
                members,
                options,
            )
            .await;
        }
        let owned_key = dataset.clone();
        let owned_expected = expected.clone();
        let owned_members = members.to_vec();
        let bytes = members_request_bytes(dataset, members);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::commit_atomic(
                        adapter,
                        &owned_key,
                        &owned_expected,
                        &owned_members,
                        options,
                    ))
                },
            )?
            .await
    }

    async fn commit_incremental(
        &self,
        dataset: &DatasetKeyData,
        changes: &DatasetChangeSetData,
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::commit_incremental(
                self.shared.inner.as_ref(),
                dataset,
                changes,
                options,
            )
            .await;
        }
        let owned_key = dataset.clone();
        let owned_changes = changes.clone();
        let bytes = incremental_request_bytes(dataset, changes);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::commit_incremental(
                        adapter,
                        &owned_key,
                        &owned_changes,
                        options,
                    ))
                },
            )?
            .await
    }

    async fn commit_patch(
        &self,
        dataset: &DatasetKeyData,
        expected: &DatasetRevisionData,
        replacements: &[DatasetMemberData],
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::commit_patch(
                self.shared.inner.as_ref(),
                dataset,
                expected,
                replacements,
                options,
            )
            .await;
        }
        let owned_key = dataset.clone();
        let owned_expected = expected.clone();
        let owned_replacements = replacements.to_vec();
        let bytes = members_request_bytes(dataset, replacements);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::commit_patch(
                        adapter,
                        &owned_key,
                        &owned_expected,
                        &owned_replacements,
                        options,
                    ))
                },
            )?
            .await
    }

    async fn promote_previous(
        &self,
        dataset: &DatasetKeyData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::promote_previous(self.shared.inner.as_ref(), dataset).await;
        }
        let owned = dataset.clone();
        let bytes = key_request_bytes(dataset);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::promote_previous(adapter, &owned))
                },
            )?
            .await
    }

    async fn quarantine(
        &self,
        dataset: &DatasetKeyData,
        generation: GenerationData,
        scope: TransactionScopeData,
        reason: QuarantineReason,
    ) -> Result<QuarantineOutcomeData, DomainError> {
        if dataset.namespace() != StorageNamespaceData::Session {
            return AtomicDatasetPort::quarantine(
                self.shared.inner.as_ref(),
                dataset,
                generation,
                scope,
                reason,
            )
            .await;
        }
        let owned = dataset.clone();
        let bytes = key_request_bytes(dataset);
        self.shared
            .submit(
                TaskKey::Dataset(dataset.clone()),
                bytes,
                move |adapter, runtime| {
                    runtime.block_on(AtomicDatasetPort::quarantine(
                        adapter, &owned, generation, scope, reason,
                    ))
                },
            )?
            .await
    }
}

#[cfg(test)]
#[path = "session_io_tests.rs"]
mod tests;
