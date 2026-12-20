//! WitLex fork (D293): providers that sum one response's usage over the model steps it ran inside it.
//!
//! Qwen's Responses API runs hosted `web_search` (each search or `open_page` a step) and tool calls
//! emitted in more than one step inside a single response, and reports `usage` summed over those
//! steps, each of which re-sent the whole prompt: 678,479 input tokens for a ~75,000-token chat. Such
//! a usage still counts as spent (the running total), but it is not a reading of the context: the
//! engine takes the context as its last reading plus the estimate of what came since, and reports
//! that as the last usage (D296), as it does after a compaction (`recompute_token_usage`).

use codex_model_provider_info::ModelProviderInfo;
use codex_protocol::models::ResponseItem;

/// Whether the provider declares the summed usage (`capabilities.usage_sums_response_steps`).
pub(crate) fn usage_sums_response_steps(info: &ModelProviderInfo) -> bool {
    info.capabilities
        .and_then(|capabilities| capabilities.usage_sums_response_steps)
        .unwrap_or(false)
}

/// What one response did inside it: a reasoning item opens each model step, a hosted search always
/// takes one more step after it, and only tool calls (besides hosted searches) can take a response
/// into another step.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ResponseSteps {
    reasoning: usize,
    hosted_searches: usize,
    tool_calls: usize,
}

impl ResponseSteps {
    pub(crate) fn observe(&mut self, item: &ResponseItem) {
        match item {
            ResponseItem::Reasoning { .. } => self.reasoning += 1,
            ResponseItem::WebSearchCall { .. } => self.hosted_searches += 1,
            ResponseItem::FunctionCall { .. }
            | ResponseItem::CustomToolCall { .. }
            | ResponseItem::ToolSearchCall { .. }
            | ResponseItem::LocalShellCall { .. } => self.tool_calls += 1,
            _ => {}
        }
    }

    /// Whether the response's own items show it ran several steps.
    pub(crate) fn ran_several(&self) -> bool {
        self.reasoning > 1 || self.hosted_searches > 0
    }

    /// WitLex fork (D296): whether a response with tool calls but no telling items (no reasoning
    /// item per step: effort `none`, a model without reasoning) reported an input no single step
    /// could have read. `one_step_prompt` is the context before the request, measured from a real
    /// reading (`None` when there is none, e.g. right after a compaction's estimate): one step
    /// reads about that much (what came since the reading is estimated, so a margin is left), two
    /// steps read it twice. A mistaken call only puts the estimate in place of one reading, and
    /// the estimate it leaves is no real reading, so the next response is not judged this way.
    pub(crate) fn exceeds_one_step(&self, input_tokens: i64, one_step_prompt: Option<i64>) -> bool {
        self.tool_calls > 0
            && one_step_prompt.is_some_and(|prompt| {
                prompt > 0
                    && input_tokens.saturating_mul(ONE_STEP_INPUT_DENOMINATOR)
                        > prompt.saturating_mul(ONE_STEP_INPUT_NUMERATOR)
            })
    }
}

/// An input above 7/4 of the prompt measured before the request cannot be one step's.
const ONE_STEP_INPUT_NUMERATOR: i64 = 7;
const ONE_STEP_INPUT_DENOMINATOR: i64 = 4;
