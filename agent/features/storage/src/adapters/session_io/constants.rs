//! Session 命名空间会话存储 I/O 调度常量。
//!
//! 默认值面向会话数据集的常规提交：允许少量会话并发阻塞 I/O，同时用请求数
//! 与字节预算约束内存排队量；单条超出字节预算的大事务走独立超大事务槽位，
//! 不占用普通排队预算。

/// Session 命名空间独立阻塞工作线程数（同时限制总 I/O 并发）。
pub(super) const MAX_CONCURRENCY: usize = 4;
/// 普通队列未完成请求数上限（含已开始执行但尚未返回的请求）。
pub(super) const MAX_PENDING_REQUESTS: usize = 64;
/// 普通队列未完成请求字节预算上限（64 MiB）。
pub(super) const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;
/// 每条请求的固定估算开销（键、修订号与结果元数据）。
pub(super) const REQUEST_OVERHEAD_BYTES: usize = 256;
/// 工作线程名称前缀（附加序号）。
pub(super) const WORKER_THREAD_NAME: &str = "session-io";
