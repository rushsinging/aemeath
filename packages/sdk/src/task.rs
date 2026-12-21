use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Task 自动分析的当前能力。System One 只能对已有候选评分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskAnalysisStatus {
    Off,
    Available,
    Limited,
    Unavailable,
    BudgetExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TaskBackend {
    Llm,
    SystemOne,
}

/// 诊断保持封闭枚举，避免将提供商原始错误、地址或凭证带入客户端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskAnalysisReason {
    Disabled,
    Ready,
    ScoringOnly,
    MissingModel,
    Unauthorized,
    Unavailable,
    InputLimit,
    OutputLimit,
    SessionLimit,
    RateLimit,
    ConcurrencyLimit,
    Timeout,
    Stale,
    Truncated,
    EmptyResponse,
    InvalidResponse,
    InvalidProposal,
    InvalidReference,
    InsufficientEvidence,
    MissingUsage,
}

/// 会话累计用量。requests 包含已派发但未返回用量的调用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAnalysisView {
    pub status: TaskAnalysisStatus,
    /// 当前首选能力，与最近实际派发的候选评分可能不同。
    pub backend: Option<TaskBackend>,
    pub last_backend: Option<TaskBackend>,
    /// 最近一次分析调用的耗时与失败原因，不含内容、地址或凭据。
    #[serde(default)]
    pub last_elapsed_ms: Option<u64>,
    #[serde(default)]
    pub last_failure: Option<TaskAnalysisReason>,
    pub reason: TaskAnalysisReason,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// 已派发但没有返回用量的请求保留的额度，不计入已报告 token。
    pub unreported_token_reserve: u64,
    pub in_flight: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskStateView {
    pub session_id: String,
    pub revision: u64,
    pub current_batch: Option<TaskBatchView>,
    pub total: usize,
    pub completed: usize,
    pub in_progress: usize,
    pub items: Vec<TaskItemView>,
    pub hidden_count: usize,
}

impl TaskStateView {
    pub fn empty(session_id: impl Into<String>, revision: u64) -> Self {
        Self {
            session_id: session_id.into(),
            revision,
            current_batch: None,
            total: 0,
            completed: 0,
            in_progress: 0,
            items: Vec::new(),
            hidden_count: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskBatchView {
    pub id: u64,
    pub summary: Option<String>,
    pub status: TaskBatchStatusView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskBatchStatusView {
    Active,
    Paused,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskItemView {
    pub id: u64,
    pub sequence: u64,
    pub subject: String,
    pub status: TaskItemStatusView,
    pub priority: TaskPriorityView,
    pub blocked_by_sequences: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskItemStatusView {
    Pending,
    InProgress,
    Completed,
    Blocked,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriorityView {
    Low,
    Normal,
    High,
    Urgent,
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
