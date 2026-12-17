//! Provider 单元测试共享的日志捕获器。
//!
//! `log::set_boxed_logger` 每个测试进程只能安装一次，因此 provider 内所有
//! 需要断言日志的测试共用这一个捕获器：
//! - `llm_api_error` target 的记录保留在线程本地队列，供既有 disposition
//!   测试按线程隔离读取；
//! - 全部记录另存一份有界全局环形队列，供跨阻塞线程（流式解析在
//!   `spawn_blocking` 上运行）的脱敏断言按内容检索。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Mutex, Once};

thread_local! {
    static CAPTURED_LLM_API_ERROR_LOGS: RefCell<Vec<(log::Level, String)>> =
        const { RefCell::new(Vec::new()) };
}

const GLOBAL_CAPTURE_CAPACITY: usize = 8192;
static GLOBAL_CAPTURED_LOGS: Mutex<VecDeque<(log::Level, String)>> = Mutex::new(VecDeque::new());

struct CapturingLogger;

impl log::Log for CapturingLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let level = record.level();
        let payload = format!("{}", record.args());
        if record.target() == crate::adapters::constants::LLM_API_ERROR_TARGET {
            CAPTURED_LLM_API_ERROR_LOGS
                .with(|cell| cell.borrow_mut().push((level, payload.clone())));
        }
        if let Ok(mut captured) = GLOBAL_CAPTURED_LOGS.lock() {
            if captured.len() >= GLOBAL_CAPTURE_CAPACITY {
                let _ = captured.pop_front();
            }
            captured.push_back((level, payload));
        }
    }

    fn flush(&self) {}
}

/// 每个测试进程只安装一次捕获器并打开 Trace 级别，便于覆盖 debug/trace 路径。
pub(crate) fn install() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_boxed_logger(Box::new(CapturingLogger))
            .expect("capturing logger must install exactly once per process");
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// 取出并清空当前线程捕获的 `llm_api_error` 记录。
pub(crate) fn drain_llm_api_error_logs() -> Vec<(log::Level, String)> {
    CAPTURED_LLM_API_ERROR_LOGS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

/// 返回全局捕获队列中包含 `needle` 的记录（用于跨线程脱敏断言）。
pub(crate) fn captured_logs_containing(needle: &str) -> Vec<(log::Level, String)> {
    GLOBAL_CAPTURED_LOGS
        .lock()
        .map(|captured| {
            captured
                .iter()
                .filter(|(_, payload)| payload.contains(needle))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}
