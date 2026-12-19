//! WitLex fork (D293): providers that sum one response's usage over the model steps it ran inside it.
//!
//! Qwen's Responses API runs hosted `web_search` (each search or `open_page` a step) and tool calls
//! emitted in more than one step inside a single response, and reports `usage` summed over those
//! steps, each of which re-sent the whole prompt: 678,479 input tokens for a ~75,000-token chat. Such
//! a usage still counts as spent, but it is not a reading of the context; the engine then keeps its
//! last reading and estimates what came since, as for a response that reported no usage.

use codex_model_provider_info::ModelProviderInfo;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsageInfo;

/// Whether the provider declares the summed usage (`capabilities.usage_sums_response_steps`).
pub(crate) fn usage_sums_response_steps(info: &ModelProviderInfo) -> bool {
    info.capabilities
        .and_then(|capabilities| capabilities.usage_sums_response_steps)
        .unwrap_or(false)
}

/// What one response did inside it: a reasoning item opens each model step, and a hosted search
/// always takes one more step after it.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ResponseSteps {
    reasoning: usize,
    hosted_searches: usize,
}

impl ResponseSteps {
    pub(crate) fn observe(&mut self, item: &ResponseItem) {
        match item {
            ResponseItem::Reasoning { .. } => self.reasoning += 1,
            ResponseItem::WebSearchCall { .. } => self.hosted_searches += 1,
            _ => {}
        }
    }

    pub(crate) fn ran_several(&self) -> bool {
        self.reasoning > 1 || self.hosted_searches > 0
    }
}

/// The context count that stands in for a summed usage's `last_token_usage`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ContextReading {
    pub(crate) tokens: i64,
    pub(crate) includes_reasoning: bool,
}

impl ContextReading {
    pub(crate) fn last(info: Option<&TokenUsageInfo>) -> Self {
        Self {
            tokens: info.map_or(0, |info| info.last_token_usage.total_tokens),
            includes_reasoning: info
                .is_some_and(|info| info.last_usage_includes_reasoning == Some(true)),
        }
    }
}
