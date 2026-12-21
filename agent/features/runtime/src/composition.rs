//! Runtime adapter-facing composition façade.

pub use crate::adapters::chat_ingress::wire_sdk_chat_ingress;
pub use crate::application::session::task_analysis::{
    task_scoring_enabled, AnalysisBackend, AnalysisOutput, AnalysisRequest, TaskAnalysis,
    TaskCapture,
};
pub use crate::application::session::task_tracking::{
    AnalysisBatch, Decision, Fact, GoalView, InstallCheckpoint, TaskAnalyzer, TaskCheckpoint,
    TaskCommit, WorkView,
};

/// 只构造回放请求，复用主循环的窗口投影，避免装配工具执行器。
#[cfg(feature = "dev")]
pub fn replay_provider_request(
    window: &context::ContextWindowData,
    model: &provider::ModelInfo,
    max_tokens: u32,
) -> provider::ProviderRequestData {
    let input = crate::application::loop_engine::llm_strategy::extract_invocation_context(window);
    let mut request = provider::ProviderRequestData::new(
        model.model.clone(),
        input.messages_for_api().to_vec(),
        max_tokens,
        share::reasoning::ReasoningLevel::Low,
    );
    request.system = input.system;
    request.static_prefix_len = input.static_prefix_len;
    request.tools = input.tool_schemas;
    request
}
