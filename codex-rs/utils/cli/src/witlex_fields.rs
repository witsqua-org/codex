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
        "model_providers.*.capabilities" => {
            "insufficient_quota_is_rate_limit plaintext_function_arguments usage_sums_response_steps web_search_actions_require_url"
        }
        _ => "",
    }
}
