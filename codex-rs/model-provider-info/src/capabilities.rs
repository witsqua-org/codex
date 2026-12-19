//! Serializable capability overrides for custom Responses-compatible providers.
//!
//! Unspecified capabilities inherit the provider's existing defaults. Model and
//! turn settings may further restrict the capabilities declared here.

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

/// Overrides for the optional API features supported by a custom provider.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ModelProviderCapabilities {
    /// Whether the provider accepts explicit `access_programs.cyber` selections.
    /// Defaults to enabled for the built-in OpenAI provider and disabled otherwise.
    /// This does not grant program access or change authentication.
    pub cyber_access_programs: Option<bool>,
    /// Whether hosted web search may access the live web.
    pub external_web_access: Option<bool>,
    /// Remote context-compaction protocol; omission preserves provider defaults.
    pub remote_compaction: Option<RemoteCompactionSupport>,
    /// WitLex (D215): the provider answers a rate limit with HTTP 429 and the error code
    /// `insufficient_quota` (Qwen's `Throttling.AllocationQuota`, a per-minute token limit), which
    /// otherwise reads as OpenAI's exhausted account quota. When true, that 429 is a retryable rate
    /// limit that keeps the provider's message and retry-after. Defaults to false.
    pub insufficient_quota_is_rate_limit: Option<bool>,
    /// WitLex (D217): the provider never encrypts tool arguments, so a function call that arrives
    /// without `encrypted_function_args` carries its arguments in plain text. When true, such a call
    /// is marked as OpenAI's server marks plain-text arguments (an empty list); Multi-agent V2's
    /// spawn_agent, send_message and followup_task then deliver their `message` as plain text
    /// instead of an `encrypted_content` part the provider rejects. Defaults to false.
    pub plaintext_function_arguments: Option<bool>,
    /// WitLex: the provider refuses a `web_search_call` input item whose `open_page` or
    /// `find_in_page` action has no URL, although its own hosted search can return one (Qwen:
    /// 400 "Invalid 'action.url': url is required when action.type is 'open_page'."), and every
    /// later request of that chat then fails. When true, such items are left out of each request;
    /// the recorded history keeps them. Defaults to false.
    pub web_search_actions_require_url: Option<bool>,
    /// WitLex fork (D293): the provider reports one response's `usage` summed over the model steps
    /// it ran inside it (hosted web search, tool calls in more than one step), each re-sending the
    /// prompt. When true, such a usage is counted but does not set the context measurement that
    /// drives auto-compaction. Defaults to false.
    pub usage_sums_response_steps: Option<bool>,
    /// A trusted host can opt its Codex endpoint into tool search on a catalog miss.
    #[serde(skip)]
    #[schemars(skip)]
    pub tool_search_fallback: bool,
}

/// Remote context-compaction protocols supported by a model provider.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCompactionSupport {
    /// Use local compaction instead of a provider compaction protocol.
    Unsupported,
    /// Send `compaction_trigger` items over the Responses endpoint.
    V2,
}
