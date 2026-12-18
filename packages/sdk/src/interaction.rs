use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::chat_view::OptionItem;
use crate::{InteractionRequestId, RunId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InteractionRequest {
    pub id: InteractionRequestId,
    pub run_id: RunId,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    pub body: InteractionRequestBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum InteractionRequestBody {
    UserQuestions(Vec<UserQuestion>),
    ToolApproval(ToolApprovalPrompt),
}

fn default_allow_free_input() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserQuestion {
    pub prompt: String,
    pub options: Vec<OptionItem>,
    pub allow_multi: bool,
    /// 是否允许用户自由输入文本（旧版 wire JSON 缺字段时默认允许）。
    #[serde(default = "default_allow_free_input")]
    pub allow_free_input: bool,
    /// 用户跳过时的可选默认答案。
    #[serde(default)]
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolApprovalPrompt {
    pub tool_name: String,
    pub args_summary: String,
    pub risk_level: RiskLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum InteractionReply {
    UserQuestions(Vec<UserAnswer>),
    ToolApproval(ApprovalDecision),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserAnswer(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum InteractionCancelReason {
    UserCancelled,
    RunCancelled,
    ClientDisconnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum InteractionReplyError {
    VariantMismatch,
    AnswerCountMismatch,
    InvalidAnswer(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum InteractionCommandOutcome {
    Accepted,
    NotFound,
    AlreadyCompleted,
    InvalidReply(InteractionReplyError),
    RunCancelling,
}
