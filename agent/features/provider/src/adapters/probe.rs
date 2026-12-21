//! Connect 向导使用协议允许的最低输出预算并关闭推理。

use std::sync::Arc;
use std::time::Duration;

use share::message::Message;
use share::reasoning::ReasoningLevel;

use super::client::{LlmClient, ProviderClientSpecData};
use crate::adapters::constants::RESPONSES_MIN_MAX_OUTPUT_TOKENS;
use crate::domain::driver_acl::{ApiStyle, DriverSpec, ProtocolFamily};

/// 探测预算按协议取最低合法值：Responses 必须满足 `max_output_tokens >= 16`，
/// 其余协议保持单 token（T4 对调用方低预算的拒发规则不受影响）。
fn probe_max_tokens(options: &ProviderClientSpecData) -> u32 {
    match DriverSpec::parse(&options.driver, options.api_style.as_deref()) {
        Ok(spec) => match spec.family() {
            ProtocolFamily::OpenAi(ApiStyle::Responses) => RESPONSES_MIN_MAX_OUTPUT_TOKENS,
            _ => 1,
        },
        // 无效配置交给 wire_probe_client 折叠为固定 Configuration 错误。
        Err(_) => 1,
    }
}

/// 构造探测专用客户端（独立 transport，不走 pool）。
///
/// 探测是 connect 向导的一次性调用，与主链路客户端生命周期无关；
/// 构造失败统一折叠为 Configuration（"连接测试配置无效"）。
pub fn wire_probe_client(
    options: ProviderClientSpecData,
) -> Result<Arc<LlmClient>, crate::ProviderError> {
    LlmClient::from_config(options).map(Arc::new).map_err(|_| {
        crate::ProviderError::fatal(crate::ProviderErrorKind::Configuration, "连接测试配置无效")
    })
}

/// Connect 向导探测唯一入口（#1861 v4 更名：测试型客户端装配+执行合一）：
/// 构造探测客户端并执行一次连通性探测。
///
/// 组合根 NEVER 自行拼装探测客户端（#1861 C14 收敛：构造与执行合一）。
pub async fn wire_test_provider_client(
    options: ProviderClientSpecData,
    timeout: Duration,
) -> Result<Duration, crate::ProviderError> {
    let max_tokens = probe_max_tokens(&options);
    let client = wire_probe_client(options)?;
    run_connectivity_probe_with_budget(&client, timeout, max_tokens).await
}

/// 执行一次连通性探测：最小合法预算、Off 推理、"Reply with OK." 单条消息，
/// 经非流式 [`LlmClient::invoke`] 聚合判定 `response.ok`；`timeout` 到期
/// 即取消并返回 Timeout。
///
/// 返回测量延迟；失败透传 `response.error`（无错误载荷时构造 Protocol）。
/// 探测调用语义（协议最小预算 / Off / 单消息）属于 provider 知识，
/// 组合根 NEVER 自行拼装。
#[cfg(test)]
pub async fn run_connectivity_probe(
    client: &LlmClient,
    timeout: Duration,
) -> Result<Duration, crate::ProviderError> {
    run_connectivity_probe_with_budget(client, timeout, 1).await
}

async fn run_connectivity_probe_with_budget(
    client: &LlmClient,
    timeout: Duration,
    max_tokens: u32,
) -> Result<Duration, crate::ProviderError> {
    let started = std::time::Instant::now();
    let timeout_secs = timeout.as_secs().max(1);
    // 探测调用按最小能力面构造 ModelInfo：协议最小预算 / Off / 不用工具。
    let model = crate::ModelInfo {
        provider: client.provider_name().to_string(),
        model: client.model_name().to_string(),
        supports_tools: false,
        supports_parallel_tool_calls: false,
        supports_streaming: true,
        supported_reasoning: vec![ReasoningLevel::Off],
        server_effort_map: Vec::new(),
        context_limit: None,
        output_limit: None,
    };
    let mut request = crate::ProviderRequestData::new(
        client.model_name().to_string(),
        [Message::user("Reply with OK.")],
        max_tokens,
        ReasoningLevel::Off,
    );
    let cancellation = tokio_util::sync::CancellationToken::new();
    request.cancellation = cancellation.clone();
    let operation = async {
        let response = client.invoke(&model, &request).await?;
        if response.ok {
            return Ok(started.elapsed());
        }
        Err(response.error.unwrap_or_else(|| {
            crate::ProviderError::fatal(
                crate::ProviderErrorKind::Protocol,
                "服务响应未包含完成事件",
            )
        }))
    };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), operation).await {
        Ok(result) => result,
        Err(_) => {
            cancellation.cancel();
            Err(crate::ProviderError::fatal(
                crate::ProviderErrorKind::Timeout,
                "连接测试超时",
            ))
        }
    }
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
