use crate::adapters::client::OpenAIProviderConfig;
use crate::adapters::endpoint::{self, ProviderEndpoint};

use super::driver::{driver_for_provider_driver, ChatApiDriver};
use super::ReasoningConfig;

pub struct OpenAICompatibleProvider {
    pub(super) config: OpenAIProviderConfig,
    pub(super) api_key: String,
    pub(super) endpoint: ProviderEndpoint,
    pub(super) model: String,
    pub(super) user_agent: String,
    pub(super) http: reqwest::Client,
    pub(super) reasoning_config: Option<ReasoningConfig>,
    pub(super) driver: Box<dyn ChatApiDriver + Send + Sync>,
    pub(super) diagnostics_enabled: bool,
}

impl OpenAICompatibleProvider {
    // 装配走 `from_shared_http`（client.rs）；这两个构造器仅测试用，收窄到 test 目标（#1995）。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: OpenAIProviderConfig,
        api_key: String,
        base_url: Option<String>,
        model: Option<String>,
        max_tokens: u32,
        reasoning: bool,
        reasoning_config: Option<ReasoningConfig>,
        timeout_secs: u64,
    ) -> Self {
        Self::new_with_user_agent(
            config,
            api_key,
            base_url,
            model,
            max_tokens,
            reasoning,
            reasoning_config,
            timeout_secs,
            share::config::Config::default().api.user_agent,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_user_agent(
        config: OpenAIProviderConfig,
        api_key: String,
        base_url: Option<String>,
        model: Option<String>,
        _max_tokens: u32,
        _reasoning: bool,
        reasoning_config: Option<ReasoningConfig>,
        // 历史 signature 兼容占位：timeout 不进入本 driver 的 client 构造。
        _timeout_secs: u64,
        user_agent: String,
    ) -> Self {
        let http = crate::adapters::transport::build_http_client_for_endpoint(Some(
            base_url.as_deref().unwrap_or("https://api.openai.com"),
        ));
        let endpoint = ProviderEndpoint::base_url(
            base_url.expect("Provider construction 必须传入已解析 base URL"),
        );
        Self::from_shared_http(
            config,
            api_key,
            endpoint,
            model,
            reasoning_config,
            user_agent,
            http,
            true,
        )
    }

    /// 基于共享（pool 复用的）HTTP client 构造 driver；连接事实由
    /// `ProviderTransport` 持有，本结构只保存引用与展示字段。
    pub(crate) fn from_shared_http(
        config: OpenAIProviderConfig,
        api_key: String,
        endpoint: ProviderEndpoint,
        model: Option<String>,
        reasoning_config: Option<ReasoningConfig>,
        user_agent: String,
        http: reqwest::Client,
        diagnostics_enabled: bool,
    ) -> Self {
        let driver = driver_for_provider_driver(config.driver);
        let model = model.expect("Provider construction 必须传入已解析模型");
        // exact finalUrl 原样保留；base URL 维持既有剥尾与 driver 特例。
        let endpoint = match endpoint {
            ProviderEndpoint::FinalUrl(url) => ProviderEndpoint::FinalUrl(url),
            ProviderEndpoint::BaseUrl(raw_base_url) => {
                let base_url = if matches!(
                    config.driver,
                    crate::ProviderDriverKind::Minimax
                        | crate::ProviderDriverKind::Mimo
                        | crate::ProviderDriverKind::Agnes
                        // OpenCode Go 的 baseUrl 自带 /v1（.../go/openai/v1），
                        // 剥掉会拼出 .../go/openai/chat/completions（404）。
                        | crate::ProviderDriverKind::OpencodeGo
                ) {
                    endpoint::trim_path_trailing_slashes(&raw_base_url)
                } else {
                    endpoint::trim_path_suffix(&raw_base_url, "/v1")
                };
                ProviderEndpoint::BaseUrl(base_url)
            }
        };
        Self {
            endpoint,
            model,
            config,
            api_key,
            user_agent,
            http,
            reasoning_config,
            driver,
            diagnostics_enabled,
        }
    }

    pub(crate) fn chat_url(&self) -> String {
        match &self.endpoint {
            // 精确 finalUrl（独立 Task 调用）原样直连，不做任何拼尾。
            ProviderEndpoint::FinalUrl(url) => url.clone(),
            ProviderEndpoint::BaseUrl(base_url) => {
                // 兼容已合并到 base_url 的完整端点，保留已知路径和查询参数。
                const KNOWN_CHAT_SUFFIXES: [&str; 4] = [
                    "/chat/completions",
                    "/messages",
                    "/responses",
                    "/completions",
                ];
                if KNOWN_CHAT_SUFFIXES
                    .iter()
                    .any(|suffix| endpoint::path_ends_with(base_url, suffix))
                {
                    return endpoint::trim_path_trailing_slashes(base_url);
                }
                endpoint::join_url(base_url, &self.config.chat_api_suffix)
            }
        }
    }
}
