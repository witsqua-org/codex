use crate::MemoryWorkspaceLock;
use crate::metrics::MEMORY_PHASE_TWO_E2E_MS;
use crate::metrics::MEMORY_PHASE_TWO_INPUT;
use crate::metrics::MEMORY_PHASE_TWO_JOBS;
use crate::metrics::MEMORY_PHASE_TWO_TOKEN_USAGE;
use crate::prompts::build_consolidation_prompt_for_version;
use crate::prune_old_extension_resources;
use crate::rebuild_raw_memories_file_from_memories;
use crate::runtime::MemoryStartupContext;
use crate::runtime::SpawnedConsolidationAgent;
use crate::sync_rollout_summaries_from_memories;
use crate::workspace::memory_workspace_diff;
use crate::workspace::prepare_memory_workspace;
use crate::workspace::remove_memory_symlinks;
use crate::workspace::reset_memory_workspace_baseline;
use crate::workspace::validate_consolidation_artifacts_for_version;
use crate::workspace::write_workspace_diff;
use codex_config::Constrained;
use codex_core::config::Config;
use codex_features::Feature;
use codex_model_provider::ModelProvider;
use codex_protocol::MemoryVersion;
use codex_protocol::ThreadId;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::user_input::UserInput;
use codex_state::MemoryStore;
use codex_state::Stage1Output;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
struct Claim {
    token: String,
    watermark: i64,
}

#[derive(Debug, Clone, Default)]
struct Counters {
    input: i64,
}

/// WitLex (YE): the consolidation agent's request cap and the wait before the next try once it is reached.
#[derive(Debug, Clone, Copy)]
struct RequestCap {
    max_requests: Option<usize>,
    retry_delay_seconds: i64,
}

/// WitLex (YE): the agent's model requests, counted from the token usage its thread reports after each one (a
/// change of the running total is one request).
#[derive(Debug, Default)]
pub(crate) struct RequestCounter {
    last_total: Option<TokenUsage>,
    pub(crate) requests: usize,
    pub(crate) capped: bool,
}

impl RequestCounter {
    pub(crate) fn observe(&mut self, total: Option<&TokenUsage>) -> usize {
        if let Some(total) = total
            && total.total_tokens > 0
            && self.last_total.as_ref() != Some(total)
        {
            self.requests += 1;
            self.last_total = Some(total.clone());
        }
        self.requests
    }
}

/// Runs memory phase 2 (aka consolidation) in strict order. The method represents the linear
/// flow of the consolidation phase.
pub async fn run(
    context: Arc<MemoryStartupContext>,
    config: Arc<Config>,
    parent_permission_profile: PermissionProfile,
) {
    let phase_two_e2e_timer = context.start_timer(MEMORY_PHASE_TWO_E2E_MS);

    let Some(db) = context.memory_store().await else {
        // This should not happen.
        return;
    };
    let root = config
        .codex_home
        .join(config.memories.version.directory_name());
    let max_raw_memories = config.memories.max_raw_memories_for_consolidation;
    let max_unused_days = config.memories.max_unused_days;

    let workspace_lock = match MemoryWorkspaceLock::try_acquire(&root) {
        Ok(lock) => Arc::new(lock),
        Err(err) => {
            let status = if err.kind() == std::io::ErrorKind::WouldBlock {
                "skipped_workspace_busy"
            } else {
                tracing::error!("failed locking memory workspace: {err}");
                "failed_workspace_lock"
            };
            context.counter(MEMORY_PHASE_TWO_JOBS, /*inc*/ 1, &[("status", status)]);
            return;
        }
    };

    // 1. Claim the global Phase 2 lock before touching the memory workspace.
    // WitLex (YE): the success cooldown is `memories.consolidation_cooldown_hours` (6 h = the engine's own).
    let cooldown_seconds = config
        .memories
        .consolidation_cooldown_hours
        .saturating_mul(3_600);
    let claim = match job::claim(context.as_ref(), &db, cooldown_seconds).await {
        Ok(claim) => claim,
        Err(e) => {
            context.counter(MEMORY_PHASE_TWO_JOBS, /*inc*/ 1, &[("status", e)]);
            return;
        }
    };

    // 2. Ensure the memories root has a git baseline repository.
    if let Err(err) = prepare_memory_workspace(&root).await {
        tracing::error!("failed preparing memory workspace: {err}");
        job::failed(context.as_ref(), &db, &claim, "failed_prepare_workspace").await;
        return;
    }

    // 3. Build the locked-down config used by the consolidation agent.
    let Some(agent_config) = agent::get_config(
        config.as_ref(),
        parent_permission_profile,
        context.provider(),
    ) else {
        // If we can't get the config, we can't consolidate.
        tracing::error!("failed to get agent config");
        job::failed(context.as_ref(), &db, &claim, "failed_sandbox_policy").await;
        return;
    };

    // 4. Load current DB-backed Phase 2 inputs.
    let raw_memories = match db
        .get_phase2_input_selection(max_raw_memories, max_unused_days)
        .await
    {
        Ok(raw_memories) => raw_memories,
        Err(err) => {
            tracing::error!("failed to list stage1 outputs from global: {err}");
            job::failed(context.as_ref(), &db, &claim, "failed_load_stage1_outputs").await;
            return;
        }
    };
    let raw_memory_count = raw_memories.len();
    let new_watermark = get_watermark(claim.watermark, &raw_memories);

    // 5. Sync the current inputs into the memory workspace.
    if let Err(err) = sync_phase2_workspace_inputs(&root, &raw_memories, &config).await {
        tracing::error!("failed syncing phase2 workspace inputs: {err}");
        job::failed(
            context.as_ref(),
            &db,
            &claim,
            "failed_sync_workspace_inputs",
        )
        .await;
        return;
    }

    // 6. Use git to decide whether the synced workspace actually changed.
    let workspace_diff = match memory_workspace_diff(&root).await {
        Ok(diff) => diff,
        Err(err) => {
            tracing::error!("failed checking memory workspace changes: {err}");
            job::failed(context.as_ref(), &db, &claim, "failed_workspace_status").await;
            return;
        }
    };
    if !workspace_diff.has_changes()
        && validate_consolidation_artifacts_for_version(&root, config.memories.version)
            .await
            .is_ok()
    {
        tracing::error!("Phase 2 no changes");
        // We check only after sync of the file system.
        if job::succeed(
            context.as_ref(),
            &db,
            &claim,
            new_watermark,
            &raw_memories,
            "succeeded_no_workspace_changes",
        )
        .await
        {
            drop(phase_two_e2e_timer);
            context.record_storage_size(&root).await;
        }
        return;
    }

    // 7. Persist the diff for the consolidation agent to inspect.
    if let Err(err) = write_workspace_diff(&root, &workspace_diff).await {
        tracing::error!("failed writing memory workspace diff file: {err}");
        job::failed(context.as_ref(), &db, &claim, "failed_workspace_diff_file").await;
        return;
    }

    // 8. Spawn the consolidation agent.
    let prompt = agent::get_prompt(&root, config.memories.version);
    let agent = match context
        .spawn_consolidation_agent(agent_config, prompt, Arc::clone(&workspace_lock))
        .await
    {
        Ok(agent) => agent,
        Err(err) => {
            tracing::error!("failed to spawn global memory consolidation agent: {err}");
            job::failed(context.as_ref(), &db, &claim, "failed_spawn_agent").await;
            return;
        }
    };

    // 9. Hand off completion handling, heartbeats, and baseline reset.
    agent::handle(
        Arc::clone(&context),
        claim,
        new_watermark,
        raw_memories.clone(),
        root,
        config.memories.version,
        agent,
        workspace_lock,
        phase_two_e2e_timer,
        RequestCap {
            max_requests: config.memories.consolidation_max_requests,
            retry_delay_seconds: cooldown_seconds,
        },
    );

    // 10. Emit dispatch metrics.
    let counters = Counters {
        input: raw_memory_count as i64,
    };
    emit_metrics(context.as_ref(), counters);
}

async fn sync_phase2_workspace_inputs(
    root: &Path,
    raw_memories: &[Stage1Output],
    config: &Config,
) -> std::io::Result<()> {
    let raw_memory_count = raw_memories.len();
    sync_rollout_summaries_from_memories(root, raw_memories, raw_memory_count).await?;
    match config.memories.version {
        MemoryVersion::V1 => {
            rebuild_raw_memories_file_from_memories(root, raw_memories, raw_memory_count).await?
        }
        MemoryVersion::V2 => {}
    }
    prune_old_extension_resources(root).await;
    Ok(())
}

mod job {
    use super::*;

    pub(super) async fn claim(
        context: &MemoryStartupContext,
        db: &MemoryStore,
        cooldown_seconds: i64,
    ) -> Result<Claim, &'static str> {
        let claim = db
            .try_claim_global_phase2_job_with_cooldown(
                context.thread_id(),
                crate::stage_two::JOB_LEASE_SECONDS,
                cooldown_seconds,
            )
            .await
            .map_err(|e| {
                tracing::error!("failed to claim job: {e}");
                "failed_claim"
            })?;
        let (token, watermark) = match claim {
            codex_state::Phase2JobClaimOutcome::Claimed {
                ownership_token,
                input_watermark,
            } => {
                context.counter(
                    MEMORY_PHASE_TWO_JOBS,
                    /*inc*/ 1,
                    &[("status", "claimed")],
                );
                (ownership_token, input_watermark)
            }
            codex_state::Phase2JobClaimOutcome::SkippedRetryUnavailable => {
                return Err("skipped_retry_unavailable");
            }
            codex_state::Phase2JobClaimOutcome::SkippedCooldown => {
                return Err("skipped_cooldown");
            }
            codex_state::Phase2JobClaimOutcome::SkippedRunning => return Err("skipped_running"),
        };

        Ok(Claim { token, watermark })
    }

    pub(super) async fn failed(
        context: &MemoryStartupContext,
        db: &MemoryStore,
        claim: &Claim,
        reason: &'static str,
    ) {
        failed_with_retry(
            context,
            db,
            claim,
            reason,
            crate::stage_two::JOB_RETRY_DELAY_SECONDS,
        )
        .await;
    }

    /// WitLex (YE): a failure tried again after `retry_delay_seconds` (a capped run: after the cooldown).
    pub(super) async fn failed_with_retry(
        context: &MemoryStartupContext,
        db: &MemoryStore,
        claim: &Claim,
        reason: &'static str,
        retry_delay_seconds: i64,
    ) {
        context.counter(MEMORY_PHASE_TWO_JOBS, /*inc*/ 1, &[("status", reason)]);
        if matches!(
            db.mark_global_phase2_job_failed(&claim.token, reason, retry_delay_seconds)
                .await,
            Ok(false)
        ) {
            let _ = db
                .mark_global_phase2_job_failed_if_unowned(&claim.token, reason, retry_delay_seconds)
                .await;
        }
    }

    pub(super) async fn succeed(
        context: &MemoryStartupContext,
        db: &MemoryStore,
        claim: &Claim,
        completion_watermark: i64,
        selected_outputs: &[codex_state::Stage1Output],
        reason: &'static str,
    ) -> bool {
        context.counter(MEMORY_PHASE_TWO_JOBS, /*inc*/ 1, &[("status", reason)]);
        db.mark_global_phase2_job_succeeded(&claim.token, completion_watermark, selected_outputs)
            .await
            .unwrap_or(false)
    }
}

mod agent {
    use super::*;
    use tracing::warn;

    pub(super) fn get_config(
        config: &Config,
        parent_permission_profile: PermissionProfile,
        provider: &dyn ModelProvider,
    ) -> Option<Config> {
        let root = config
            .codex_home
            .join(config.memories.version.directory_name());
        let mut agent_config = config.clone();

        agent_config.cwd = root.clone();
        // Consolidation threads must never feed back into phase-1 memory generation.
        agent_config.ephemeral = true;
        agent_config.memories.generate_memories = false;
        agent_config.memories.use_memories = false;
        // Background memory work must not send user-facing completion notifications.
        agent_config.notify = None;
        agent_config.include_apps_instructions = false;
        agent_config.mcp_servers = Constrained::allow_only(HashMap::new());
        // Approval policy
        agent_config.permissions.approval_policy = Constrained::allow_only(AskForApproval::Never);
        // Consolidation runs as an internal worker and must not recursively delegate.
        let _ = agent_config.features.disable(Feature::Collab);
        let _ = agent_config.features.disable(Feature::MemoryTool);
        let _ = agent_config.features.disable(Feature::Apps);
        let _ = agent_config.features.disable(Feature::Plugins);
        let _ = agent_config
            .features
            .disable(Feature::SkillMcpDependencyInstall);

        // Preserve the parent's explicit choice to skip Codex-managed sandboxing.
        let permission_profile = match parent_permission_profile {
            PermissionProfile::Managed { .. } => {
                // The consolidation agent only needs local memory-root write access and no network.
                let permission_profile = PermissionProfile::workspace_write_with(
                    std::slice::from_ref(&root),
                    NetworkSandboxPolicy::Restricted,
                    /*exclude_tmpdir_env_var*/ true,
                    /*exclude_slash_tmp*/ true,
                );
                agent_config.workspace_roots = vec![root];
                agent_config.workspace_roots_explicit = true;
                agent_config
                    .permissions
                    .set_workspace_roots(agent_config.workspace_roots.clone());
                permission_profile
            }
            permission_profile => permission_profile,
        };
        agent_config
            .permissions
            .set_permission_profile(permission_profile)
            .ok()?;

        agent_config.model = Some(
            config
                .memories
                .consolidation_model
                .clone()
                .unwrap_or_else(|| provider.memory_consolidation_preferred_model().to_string()),
        );
        // WitLex (YE): `memories.consolidation_reasoning_effort` (the engine's own: medium).
        agent_config.model_reasoning_effort = Some(
            config
                .memories
                .consolidation_reasoning_effort
                .clone()
                .unwrap_or(crate::stage_two::REASONING_EFFORT),
        );
        agent_config.service_tier = Some(config.memories.consolidation_service_tier.clone());

        Some(agent_config)
    }

    pub(super) fn get_prompt(root: &Path, version: MemoryVersion) -> Vec<UserInput> {
        let prompt = build_consolidation_prompt_for_version(root, version);
        vec![UserInput::Text {
            text: prompt,
            text_elements: vec![],
        }]
    }

    /// Handle the agent while it is running.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle(
        context: Arc<MemoryStartupContext>,
        claim: Claim,
        new_watermark: i64,
        selected_outputs: Vec<codex_state::Stage1Output>,
        memory_root: codex_utils_absolute_path::AbsolutePathBuf,
        version: MemoryVersion,
        agent: SpawnedConsolidationAgent,
        workspace_lock: Arc<MemoryWorkspaceLock>,
        phase_two_e2e_timer: Option<codex_otel::Timer>,
        cap: RequestCap,
    ) {
        tokio::spawn(async move {
            let _workspace_lock = workspace_lock;
            let Some(db) = context.memory_store().await else {
                return;
            };
            let SpawnedConsolidationAgent { thread_id, thread } = agent;

            // Loop the agent until we have the final status.
            let (final_status, capped) = loop_agent(
                db.clone(),
                claim.token.clone(),
                thread_id,
                &thread,
                cap.max_requests,
            )
            .await;

            let agent_completed = matches!(final_status, AgentStatus::Completed(_));
            if agent_completed
                && let Some(token_usage) = thread
                    .token_usage_info()
                    .await
                    .map(|info| info.total_token_usage)
            {
                emit_token_usage_metrics(context.as_ref(), &token_usage);
            }

            if let Err(err) = context
                .shutdown_consolidation_agent(SpawnedConsolidationAgent { thread_id, thread })
                .await
            {
                warn!("failed to auto-close global memory consolidation agent {thread_id}: {err}");
                // Keep the existing lease until it expires so another worker cannot race a
                // consolidation agent whose shutdown has not completed.
                return;
            }

            // WitLex (YE): stopped at the request cap — the baseline stays, the next try waits the cooldown.
            if capped {
                if let Err(err) = remove_memory_symlinks(&memory_root).await {
                    tracing::error!("failed removing memory workspace symbolic links: {err}");
                }
                job::failed_with_retry(
                    context.as_ref(),
                    &db,
                    &claim,
                    "failed_capped",
                    cap.retry_delay_seconds,
                )
                .await;
                return;
            }

            let artifacts_valid = if agent_completed {
                match validate_consolidation_artifacts_for_version(&memory_root, version).await {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::error!("memory consolidation artifacts are invalid: {err}");
                        job::failed(context.as_ref(), &db, &claim, "failed_invalid_artifacts")
                            .await;
                        false
                    }
                }
            } else {
                false
            };

            if agent_completed && artifacts_valid {
                // Do not reset the workspace baseline if we lost the lock.
                let still_owns_lock = match db
                    .heartbeat_global_phase2_job(
                        &claim.token,
                        crate::stage_two::JOB_LEASE_SECONDS,
                    )
                    .await
                    .inspect_err(|err| {
                        tracing::error!(
                            "failed confirming global memory consolidation ownership before resetting workspace baseline: {err}"
                        );
                    }) {
                    Ok(true) => true,
                    Ok(false) => {
                        tracing::error!(
                            "lost global memory consolidation ownership before resetting workspace baseline"
                        );
                        false
                    }
                    Err(_) => {
                        job::failed(context.as_ref(), &db, &claim, "failed_confirm_ownership")
                            .await;
                        false
                    }
                };
                if still_owns_lock {
                    if let Err(err) = reset_memory_workspace_baseline(&memory_root).await {
                        tracing::error!("failed resetting memory workspace baseline: {err}");
                        job::failed(context.as_ref(), &db, &claim, "failed_workspace_commit").await;
                    } else if !job::succeed(
                        context.as_ref(),
                        &db,
                        &claim,
                        new_watermark,
                        &selected_outputs,
                        "succeeded",
                    )
                    .await
                    {
                        tracing::error!(
                            "failed marking global memory consolidation job succeeded after resetting workspace baseline"
                        );
                    } else {
                        drop(phase_two_e2e_timer);
                        context.record_storage_size(&memory_root).await;
                    }
                }
            } else if !agent_completed {
                if let Err(err) = remove_memory_symlinks(&memory_root).await {
                    tracing::error!("failed removing memory workspace symbolic links: {err}");
                }
                job::failed(context.as_ref(), &db, &claim, "failed_agent").await;
            }
        });
    }

    /// The agent's final status, and whether it was stopped at the request cap.
    async fn loop_agent(
        db: MemoryStore,
        token: String,
        thread_id: ThreadId,
        thread: &codex_core::CodexThread,
        max_requests: Option<usize>,
    ) -> (AgentStatus, bool) {
        let mut requests = RequestCounter::default();
        let status =
            loop_agent_inner(db, token, thread_id, thread, max_requests, &mut requests).await;
        (status, requests.capped)
    }

    async fn loop_agent_inner(
        db: MemoryStore,
        token: String,
        thread_id: ThreadId,
        thread: &codex_core::CodexThread,
        max_requests: Option<usize>,
        requests: &mut RequestCounter,
    ) -> AgentStatus {
        let mut heartbeat_interval =
            tokio::time::interval(Duration::from_secs(crate::stage_two::JOB_HEARTBEAT_SECONDS));
        heartbeat_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // WitLex (YE): with a request cap the status is read four times a second (the cap is checked there);
        // without one, the engine's own once a second.
        let status_poll = if max_requests.is_some() {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        };
        let mut status_poll_interval = tokio::time::interval(status_poll);
        status_poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let session_termination = thread.wait_until_terminated();
        tokio::pin!(session_termination);

        loop {
            let status = thread.agent_status().await;
            if is_final_agent_status(&status) {
                break status;
            }

            tokio::select! {
                _ = &mut session_termination => {
                    let status = thread.agent_status().await;
                    if is_final_agent_status(&status) {
                        break status;
                    }
                    tracing::warn!(
                        "memory consolidation agent {thread_id} exited before final status; last status was {status:?}"
                    );
                    break AgentStatus::Errored(format!(
                        "memory consolidation agent exited before final status: {status:?}"
                    ));
                }
                _ = status_poll_interval.tick() => {
                    // WitLex (YE): each model request reports the thread's token usage; at the cap the agent
                    // is stopped (its turn interrupted, then the session shut down by the caller).
                    if let Some(max) = max_requests {
                        let usage = thread.token_usage_info().await.map(|info| info.total_token_usage);
                        if requests.observe(usage.as_ref()) >= max && !requests.capped {
                            requests.capped = true;
                            tracing::warn!(
                                "memory consolidation agent {thread_id} reached its request cap ({max}); stopping it"
                            );
                            let _ = thread.submit(codex_protocol::protocol::Op::Interrupt).await;
                            break AgentStatus::Errored(format!(
                                "memory consolidation stopped at its request cap ({max})"
                            ));
                        }
                    }
                }
                _ = heartbeat_interval.tick() => {
                    match db
                        .heartbeat_global_phase2_job(
                            &token,
                            crate::stage_two::JOB_LEASE_SECONDS,
                        )
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(
                                "lost global phase-2 ownership during heartbeat for memory consolidation agent {thread_id}"
                            );
                            break AgentStatus::Errored(
                                "lost global phase-2 ownership during heartbeat".to_string(),
                            );
                        }
                        Err(err) => {
                            tracing::warn!(
                                "phase-2 heartbeat update failed for memory consolidation agent {thread_id}: {err}"
                            );
                            break AgentStatus::Errored(format!(
                                "phase-2 heartbeat update failed: {err}"
                            ));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod request_counter_tests {
    use super::RequestCounter;
    use codex_protocol::protocol::TokenUsage;

    fn total(n: i64) -> TokenUsage {
        TokenUsage {
            input_tokens: n,
            total_tokens: n,
            ..TokenUsage::default()
        }
    }

    /// WitLex (YE): a request is a change of the running total; repeats and empty reports count nothing.
    #[test]
    fn counts_each_change_of_the_running_total_once() {
        let mut counter = RequestCounter::default();
        assert_eq!(counter.observe(None), 0);
        assert_eq!(counter.observe(Some(&TokenUsage::default())), 0);
        assert_eq!(counter.observe(Some(&total(100))), 1);
        assert_eq!(counter.observe(Some(&total(100))), 1);
        assert_eq!(counter.observe(Some(&total(250))), 2);
        assert_eq!(counter.observe(None), 2);
        assert_eq!(counter.observe(Some(&total(400))), 3);
    }
}

#[cfg(test)]
#[path = "phase2_sandbox_tests.rs"]
mod sandbox_tests;
#[cfg(test)]
#[path = "phase2_workspace_roots_tests.rs"]
mod workspace_roots_tests;

pub(super) fn get_watermark(
    claimed_watermark: i64,
    latest_memories: &[codex_state::Stage1Output],
) -> i64 {
    latest_memories
        .iter()
        .map(|memory| memory.source_updated_at.timestamp())
        .max()
        .unwrap_or(claimed_watermark)
        .max(claimed_watermark)
}

fn is_final_agent_status(status: &AgentStatus) -> bool {
    !matches!(
        status,
        AgentStatus::PendingInit | AgentStatus::Running | AgentStatus::Interrupted
    )
}

fn emit_metrics(context: &MemoryStartupContext, counters: Counters) {
    if counters.input > 0 {
        context.counter(MEMORY_PHASE_TWO_INPUT, counters.input, &[]);
    }

    context.counter(
        MEMORY_PHASE_TWO_JOBS,
        /*inc*/ 1,
        &[("status", "agent_spawned")],
    );
}

fn emit_token_usage_metrics(context: &MemoryStartupContext, token_usage: &TokenUsage) {
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.total_tokens.max(0),
        &[("token_type", "total")],
    );
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.input_tokens.max(0),
        &[("token_type", "input")],
    );
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.cached_input(),
        &[("token_type", "cached_input")],
    );
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.cache_write_input_tokens.max(0),
        &[("token_type", "cache_write_input")],
    );
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.output_tokens.max(0),
        &[("token_type", "output")],
    );
    context.histogram(
        MEMORY_PHASE_TWO_TOKEN_USAGE,
        token_usage.reasoning_output_tokens.max(0),
        &[("token_type", "reasoning_output")],
    );
}
