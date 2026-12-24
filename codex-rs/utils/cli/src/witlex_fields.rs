//! WitLex: the fork's own settings, accepted on `-c` beside upstream's frozen vocabulary
//! (`legacy_fields.rs`, left untouched so upstream's merges stay clean). The desktop app passes
//! each of these to `codex app-server` with `-c`; a name missing here stops the engine at start-up.
//! `*` matches one map key, as in `legacy_fields.rs`.

pub(super) fn fields(path: &str) -> &'static str {
    match path {
        // D205: the shell read guard for case files.
        "features" | "profiles.*.features" => "witlex_document_guard",
        // YE: memory consolidation's knobs and pause file.
        "memories" => {
            "consolidation_cooldown_hours consolidation_max_requests consolidation_reasoning_effort pause_file"
        }
        // D215, D217, D252, D293: what a provider says of itself.
        "model_providers.*.capabilities" => concat!(
            "client_tool_search_as_function image_edits_via_generations insufficient_quota_is_rate_limit ",
            "openai_compatible_images plain_tool_schema_types plaintext_function_arguments request_compression_zstd ",
            "usage_sums_response_steps web_search_actions_require_url"
        ),
        // D293: the realtime voice and its input transcription model, beside upstream's
        // `experimental_realtime_ws_*` keys. D362: no built-in provider that is not configured.
        "" => {
            "experimental_realtime_transcription_model experimental_realtime_voice only_configured_model_providers"
        }
        _ => "",
    }
}
