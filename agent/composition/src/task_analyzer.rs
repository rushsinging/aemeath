//! The analyzer owns only a private HTTP pool. There is no chat binding,
//! conversation, event sender, tool registry or TaskStore in this adapter.
mod constants;
mod input;
mod proposal;
mod scoring;
#[cfg(test)]
mod tests;

use provider::composition::{wire_provider_client, ProviderClientSpecData, TransportPool};
use provider::{
    ModelInfo, ProviderContentData, ProviderRequestData, ProviderResponse, ResponseStopReason,
};
use runtime::composition::{
    AnalysisBackend, AnalysisBatch, AnalysisOutput, AnalysisRequest, Decision, TaskAnalyzer,
};
use sdk::task::TaskAnalysisReason as Reason;
use share::{message::Message, reasoning::ReasoningLevel};

pub(crate) struct Analyzer {
    pool: TransportPool,
}

impl Analyzer {
    pub(crate) fn new() -> Self {
        Self {
            pool: TransportPool::isolated(),
        }
    }
}

#[async_trait::async_trait]
impl TaskAnalyzer for Analyzer {
    fn input_tokens(&self, batch: &AnalysisBatch) -> u32 {
        // The fixed English schema is ordinary prose plus JSON. Reserve the
        // shared estimate for it and keep a byte bound for untrusted data.
        let instructions = share::token_budget::estimate_tokens(constants::INSTRUCTIONS);
        u32::try_from(instructions + input::encode(batch).len() + 96).unwrap_or(u32::MAX)
    }

    fn scoring_tokens(&self, batch: &AnalysisBatch) -> Option<u32> {
        scoring::eligible(batch).then(|| scoring::input_tokens(batch))
    }

    async fn analyze(
        &self,
        request: AnalysisRequest,
        batch: AnalysisBatch,
    ) -> Result<AnalysisOutput<Decision>, Reason> {
        let resolved = match request.backend {
            AnalysisBackend::SystemOne(port) => {
                let size = self.scoring_tokens(&batch).ok_or(Reason::ScoringOnly)?;
                if size > request.max_input_tokens {
                    return Err(Reason::InputLimit);
                }
                let value = scoring::analyze(port.as_ref(), &batch).await?;
                // ScoringPort does not provide a tokenizer receipt. Runtime
                // retains the reservation separately from reported usage.
                return Ok(AnalysisOutput {
                    value,
                    input_tokens: 0,
                    output_tokens: 0,
                });
            }
            AnalysisBackend::Llm(resolved) => resolved,
        };
        if self.input_tokens(&batch) > request.max_input_tokens {
            return Err(Reason::InputLimit);
        }
        let anthropic = share::config::domain::driver_kind::DriverKind::parse(&resolved.driver)
            == Some(share::config::domain::driver_kind::DriverKind::Anthropic);
        let source = resolved.source_config;
        let name = resolved.model.id;
        let context = resolved.model.context_window;
        let config = ProviderClientSpecData {
            driver: resolved.driver,
            source_key: resolved.source_key.clone(),
            api_style: resolved.model.api_style,
            api_key: source.api_key,
            base_url: Some(source.base_url),
            model: name.clone(),
            max_tokens: request.max_output_tokens,
            reasoning: !matches!(request.reasoning, ReasoningLevel::Off),
            reasoning_config: None,
            timeout_secs: request.timeout.as_millis().div_ceil(1000) as u64,
            user_agent: request.user_agent,
        };
        let model = ModelInfo {
            provider: resolved.source_key,
            model: name.clone(),
            supports_tools: false,
            supports_parallel_tool_calls: false,
            supports_streaming: true,
            supported_reasoning: vec![ReasoningLevel::Off],
            server_effort_map: Vec::new(),
            context_limit: (context > 0).then_some(context),
            output_limit: Some(request.max_output_tokens as usize),
        };
        let (client, mut model) = match source.final_url {
            Some(url) => provider::composition::wire_isolated_provider_client(
                config, model, &self.pool, &url,
            ),
            None => wire_provider_client(config, model, &self.pool),
        }
        .map_err(provider_failure)?;
        if matches!(request.reasoning, ReasoningLevel::Off) {
            // Wiring may override supported_reasoning from driver capability
            // and remap Off through server_effort_map (for example gpt-6.1
            // maps Off to Medium). This analyzer request was explicitly
            // configured with reasoning off, so keep the capability boundary
            // and effort map pinned to Off instead of silently escalating.
            model.supported_reasoning = vec![ReasoningLevel::Off];
            model.server_effort_map = vec![(ReasoningLevel::Off, ReasoningLevel::Off)];
        }
        let mut invocation = ProviderRequestData::new(
            name,
            [Message::user(input::encode(&batch))],
            request.max_output_tokens,
            request.reasoning,
        );
        invocation.system = constants::INSTRUCTIONS.into();
        let _cancel = invocation.cancellation.clone().drop_guard();
        let response = client
            .invoke(&model, &invocation)
            .await
            .map_err(provider_failure)?;
        decode(response, &batch, anthropic)
    }
}

fn provider_failure(error: provider::ProviderError) -> Reason {
    if error.is_output_exhausted() {
        return Reason::Truncated;
    }
    match error.kind {
        provider::ProviderErrorKind::Timeout => Reason::Timeout,
        _ => Reason::Unavailable,
    }
}

fn stop_code(reason: Option<&ResponseStopReason>) -> &'static str {
    match reason {
        Some(ResponseStopReason::EndTurn) => "end_turn",
        Some(ResponseStopReason::ToolUse) => "tool_use",
        Some(ResponseStopReason::MaxOutputTokens) => "max_output_tokens",
        Some(ResponseStopReason::ContentFiltered) => "content_filtered",
        Some(ResponseStopReason::StopSequence) => "stop_sequence",
        Some(ResponseStopReason::Other(_)) => "other",
        None => "none",
    }
}

fn decode(
    response: ProviderResponse,
    batch: &AnalysisBatch,
    anthropic: bool,
) -> Result<AnalysisOutput<Decision>, Reason> {
    let result = if !response.ok {
        let truncated_stop = matches!(
            response.stop_reason,
            Some(ResponseStopReason::MaxOutputTokens)
        );
        let error = response.error;
        if truncated_stop {
            Err(Reason::Truncated)
        } else {
            Err(error.map(provider_failure).unwrap_or(Reason::Unavailable))
        }
    } else {
        match response.stop_reason {
            Some(ResponseStopReason::MaxOutputTokens) => Err(Reason::Truncated),
            Some(ResponseStopReason::EndTurn | ResponseStopReason::StopSequence) => {
                let mut text = String::new();
                response
                    .output
                    .into_iter()
                    .try_for_each(|block| {
                        match block {
                            ProviderContentData::Text(part) => text.push_str(&part),
                            ProviderContentData::Thinking { .. } => (),
                            _ => {
                                log::warn!(
                                    target: crate::LOG_TARGET,
                                    "task analysis response rejected: reason=InvalidProposal cause=unexpected_content_block"
                                );
                                return Err(Reason::InvalidProposal);
                            }
                        }
                        Ok(())
                    })
                    .and_then(|()| proposal::parse(&text, batch))
            }
            other => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "task analysis response rejected: reason=InvalidProposal cause=unexpected_stop_reason stop={}",
                    stop_code(other.as_ref())
                );
                Err(Reason::InvalidProposal)
            }
        }
    };
    let usage = response.token_usage.unwrap_or_default();
    let (Some(input), Some(output)) = (usage.input_tokens, usage.output_tokens) else {
        return Err(result.err().unwrap_or(Reason::MissingUsage));
    };
    // Anthropic reports uncached input separately. OpenAI input already
    // includes cached tokens, so charging those twice would exhaust the budget.
    let mut input_tokens = u64::from(input);
    if anthropic {
        input_tokens += u64::from(usage.cache_read_tokens.unwrap_or_default())
            + u64::from(usage.cache_write_tokens.unwrap_or_default());
    }
    Ok(AnalysisOutput {
        value: result.unwrap_or_else(Decision::Rejected),
        input_tokens,
        output_tokens: output.into(),
    })
}
