//! Workflow BC adapters：文件系统持久化（#2083）。

mod file_persistence;
pub mod trace_store;

pub use file_persistence::{CleanupReport, FileWorkflowPersistence};
pub use trace_store::FileWorkflowTraceStore;

#[cfg(test)]
mod file_persistence_tests;
