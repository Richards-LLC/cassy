use crate::config::meta::values;
use crate::config::*;

impl Config {
    pub fn get(&self, key: &str) -> Option<String> {
        let cloud = self.cloud.clone().unwrap_or_default();
        let hooks = self.hooks.clone().unwrap_or_default();
        let tasks = self.tasks.clone().unwrap_or_default();
        let qa = self.qa();
        let capture = qa.capture.clone().unwrap_or_default();
        let dev = self.dev.clone().unwrap_or_default();
        let daemon = self.daemon.clone().unwrap_or_default();
        let staging = self.staging.clone().unwrap_or_default();
        let issues = self.issues.clone().unwrap_or_default();
        let history = self.history.clone().unwrap_or_default();
        let issue_repos = issues.resolved_registry();
        let release = self.release.clone().unwrap_or_default();
        let notifications = self.notifications.clone().unwrap_or_default();
        let skill_validation = self.skill_validation.clone().unwrap_or_default();
        let skills = self.skills.clone().unwrap_or_default();
        let memory = self.memory.clone().unwrap_or_default();
        let factory = self.factory();
        match key {
            "accounts.disabled" => Some(self.accounts.clone().unwrap_or_default().disabled.join(",")),
            "accounts.selection" => Some(match self.accounts.clone().unwrap_or_default().selection {
                AccountSelection::SoonestReset => "soonest-reset", AccountSelection::MostHeadroom => "most-headroom",
            }.into()),
            "accounts.threshold" => Some(self.accounts.clone().unwrap_or_default().threshold.to_string()),
            "slack.channels" => Some(serde_json::to_string(
                &self.slack.as_ref().cloned().unwrap_or_default().channels
            ).expect("serializable channel IDs")),
            "slack.stakeholder_contacts" => Some(serde_json::to_string(
                &self.slack.as_ref().cloned().unwrap_or_default().stakeholder_contacts
            ).expect("serializable stakeholder policies")),
            "hub.transport_mode" => Some(
                self.hub.as_ref().cloned().unwrap_or_default().transport_mode().as_str().into(),
            ),
            "hub.tailscale_serve" => Some(
                self.hub
                    .as_ref()
                    .cloned()
                    .unwrap_or_default()
                    .transport_mode()
                    .publishes()
                    .to_string(),
            ),
            key if key.starts_with("fast_lane.") => {
                let lane = self.fast_lane.clone().unwrap_or_default();
                match key {
                    "fast_lane.enabled" => Some(lane.enabled.to_string()),
                    "fast_lane.paths" => Some(lane.paths.join(",")),
                    "fast_lane.deny" => Some(lane.deny.join(",")),
                    "fast_lane.max_files" => Some(lane.max_files.to_string()),
                    "fast_lane.max_lines" => Some(lane.max_lines.to_string()),
                    "fast_lane.merge_checks" => Some(lane.merge_checks.join(",")),
                    "fast_lane.receipt_checks" => Some(lane.receipt_checks.join(",")),
                    "fast_lane.receipt_statuses" => Some(lane.receipt_statuses.join(",")),
                    "fast_lane.receipt_window_mins" => Some(lane.receipt_window_mins.to_string()),
                    _ => None,
                }
            }
            "slack.transport" => Some(
                match self.slack.as_ref().map(|s| s.transport).unwrap_or_default() {
                    SlackTransport::Violet => "violet",
                    SlackTransport::Any => "any",
                }
                .to_string(),
            ),
            "peers.same_repo_scope" => Some(
                self.peers
                    .as_ref()
                    .map(|peers| peers.same_repo_scope)
                    .unwrap_or_default()
                    .as_str()
                    .to_string(),
            ),
            "slack.wake_enabled" => Some(
                self.slack
                    .as_ref()
                    .is_none_or(|slack| slack.wake_enabled())
                    .to_string(),
            ),
            "slack.violet_bot_user_ids" => Some(
                self.slack
                    .as_ref()
                    .map(|slack| slack.violet_bot_user_ids().join(","))
                    .unwrap_or_default(),
            ),
            "rules.draft_ttl_days" => Some(self.rules().draft_ttl_days.to_string()),
            // Sync section
            "sync.enabled" => Some(self.sync.enabled.to_string()),
            "sync.target" => Some(self.sync.target.clone()),
            "sync.min_helpful" => Some(self.sync.min_helpful.to_string()),
            "sync.promotion_threshold" => Some(self.sync.promotion_threshold.to_string()),
            "sync.demotion_threshold" => Some(self.sync.demotion_threshold.to_string()),
            "sync.promotion_evidence" => Some(self.sync.promotion_evidence.join(",")),
            "skill_validation.require_sandbox" => {
                Some(skill_validation.require_sandbox.to_string())
            }
            "skills.optional" => Some(skills.optional.join(",")),
            // Cloud section
            "cloud.auto_sync" => Some(cloud.auto_sync.to_string()),
            "cloud.team_only" => Some(cloud.team_only.to_string()),
            "cloud.interval_secs" => Some(cloud.interval_secs.to_string()),
            "cloud.pull_on_start" => Some(cloud.pull_on_start.to_string()),
            "cloud.max_retries" => Some(cloud.max_retries.to_string()),
            "cloud.queue_pending_warning" => Some(cloud.queue_pending_warning.to_string()),
            "cloud.queue_oldest_warning_secs" => Some(cloud.queue_oldest_warning_secs.to_string()),
            // Hooks section
            "hooks.capture_enabled" => Some(hooks.capture_enabled.to_string()),
            "hooks.capture_tools" => Some(hooks.capture_tools.join(",")),
            "hooks.inject_context" => Some(hooks.inject_context.to_string()),
            "hooks.context_limit" => Some(hooks.context_limit.to_string()),
            "hooks.generate_summaries" => Some(hooks.generate_summaries.to_string()),
            "hooks.token_budget" => Some(hooks.token_budget.to_string()),
            "hooks.ai_context" => Some(hooks.ai_context.to_string()),
            "hooks.ai_model" => Some(hooks.ai_model.clone()),
            "hooks.ai_fallback" => Some(hooks.ai_fallback.to_string()),
            "hooks.minimal_start" => Some(hooks.minimal_start.to_string()),
            "hooks.session_start_memories" => Some(hooks.session_start_memories.to_string()),
            "hooks.stop.duplicate_detection_enabled" => {
                Some(hooks.stop.duplicate_detection_enabled.to_string())
            }
            "hooks.stop.duplicate_detection_threshold" => {
                Some(hooks.stop.duplicate_detection_threshold.to_string())
            }
            "hooks.stop.learning_review_enabled" => {
                Some(hooks.stop.learning_review_enabled.to_string())
            }
            "hooks.stop.learning_review_threshold" => {
                Some(hooks.stop.learning_review_threshold.to_string())
            }
            "hooks.stop.rule_review_enabled" => Some(hooks.stop.rule_review_enabled.to_string()),
            "hooks.stop.rule_review_threshold" => Some(hooks.stop.rule_review_threshold.to_string()),
            // Hooks.plan_mode section
            "hooks.plan_mode.enabled" => Some(hooks.plan_mode.enabled.to_string()),
            "hooks.plan_mode.token_budget" => Some(hooks.plan_mode.token_budget.to_string()),
            "hooks.plan_mode.task_limit" => Some(hooks.plan_mode.task_limit.to_string()),
            "hooks.plan_mode.show_dependencies" => {
                Some(hooks.plan_mode.show_dependencies.to_string())
            }
            "hooks.plan_mode.include_closed" => Some(hooks.plan_mode.include_closed.to_string()),
            "hooks.plan_mode.semantic_search" => Some(hooks.plan_mode.semantic_search.to_string()),
            // Tasks section
            "tasks.commit_nudge_on_close" => Some(tasks.commit_nudge_on_close.to_string()),
            "tasks.block_exit_on_open" => Some(tasks.block_exit_on_open.to_string()),
            "qa.user_facing_labels" => Some(qa.user_facing_labels.join(",")),
            "qa.telemetry_sweep" => Some(qa.telemetry_sweep.unwrap_or_default()),
            // Factory section (cas-1a05): every key `set` accepts is readable.
            // An unset optional key reads as its registry default, so
            // `config list --modified` shows only what was changed.
            "factory.focus_mode" => Some(factory.focus_mode.clone().unwrap_or_default()),
            "factory.slot_id" => Some(factory.slot_id.clone().unwrap_or_default()),
            "factory.artifacts_root" => Some(
                factory
                    .artifacts_root
                    .clone()
                    .unwrap_or_else(|| FACTORY_ARTIFACTS_ROOT_DEFAULT.to_string()),
            ),
            "factory.codex_home" => Some(factory.codex_home.clone().unwrap_or_default()),
            "factory.scratch_root" => Some(factory.scratch_root.clone().unwrap_or_default()),
            "factory.worker_local_gate" => Some(factory.worker_local_gate.clone().unwrap_or_default()),
            "factory.release_command" => Some(factory.release_command.clone().unwrap_or_default()),
            "factory.design_review_bug_threshold" => Some(factory.design_review_bug_threshold.to_string()),
            "factory.design_review_window_hours" => Some(factory.design_review_window_hours.to_string()),
            "factory.supervisor_message_debounce_secs" => Some(factory.supervisor_message_debounce_secs.to_string()),
            "factory.supervisor_message_wakes_per_hour" => Some(factory.supervisor_message_wakes_per_hour.to_string()),
            // GH #2922: unset reads as the "(default)" sentinel, so an explicit
            // 300000 ceiling stays distinct in editor and import comparisons.
            "factory.supervisor_wake_input_budget" => Some(
                factory.supervisor_wake_input_budget.map_or_else(|| "(default)".to_string(), |cap| cap.to_string()),
            ),
            "factory.supervisor_context_budget_percent" => Some(factory.supervisor_context_budget_percent().to_string()),
            "factory.message_max_chars" => Some(factory.message_max_chars.to_string()),
            "factory.write_roots" => Some(factory.write_roots.join(",")),
            "factory.supervisor_only_mcp" => Some(factory.worker_policy.supervisor_only_mcp.join(",")),
            "factory.supervisor_only_env" => Some(factory.worker_policy.supervisor_only_env.join(",")),
            "factory.worker_credential_env" => Some(factory.worker_policy.worker_credential_env.join(",")),
            "factory.worker_denied_clis" => Some(factory.worker_denied_clis.join(",")),
            "factory.worker_denied_mcp_tools" => {
                Some(factory.worker_denied_mcp_tools.join(","))
            }
            "factory.message_max_chars_escalation" => {
                Some(factory.message_max_chars_escalation.to_string())
            }
            "factory.note_max_chars" => Some(factory.note_max_chars.to_string()),
            "factory.commander_mirror_enabled" => Some(factory.commander_mirror_enabled.to_string()),
            "factory.max_concurrent_builders" => Some(factory.max_concurrent_builders.to_string()),
            "factory.max_workers" => Some(factory.max_workers().to_string()),
            "factory.auto_route_builds" => Some(factory.auto_route_builds.to_string()),
            "factory.autostaff.enabled" => Some(factory.autostaff.enabled.to_string()),
            "factory.autostaff.max_workers" => Some(factory.autostaff.max_workers.to_string()),
            "factory.autostaff.max_priority" => Some(factory.autostaff.max_priority.to_string()),
            "factory.autostaff.require_github_issue" => Some(factory.autostaff.require_github_issue.to_string()),
            "factory.autostaff.bugs_only" => Some(factory.autostaff.bugs_only.to_string()),
            "factory.autostaff.target" => Some(factory.autostaff.target.clone()),
            "factory.autostaff.cli" => Some(factory.autostaff.cli.clone()),
            "factory.autostaff.model" => Some(factory.autostaff.model.clone()),
            "factory.autostaff.effort" => Some(factory.autostaff.effort.clone()),
            "factory.build_guard.max_load_ratio" => Some(format!("{:?}", factory.build_guard.max_load_ratio)),
            "factory.build_guard.max_cpu_pressure_percent" => Some(format!("{:?}", factory.build_guard.max_cpu_pressure_percent)),
            "factory.build_guard.max_memory_pressure_percent" => Some(format!("{:?}", factory.build_guard.max_memory_pressure_percent)),
            "factory.build_guard.min_available_memory_gib" => Some(factory.build_guard.min_available_memory_gib.to_string()),
            "factory.worker_memory_high_gib" => Some(factory.worker_memory_high_gib.to_string()),
            "factory.tool_output_tokens" => Some(factory.tool_output_tokens.to_string()),
            "factory.render_max_fps" => Some(factory.render_max_fps.to_string()),
            "factory.render_unfocused_fps" => Some(factory.render_unfocused_fps.to_string()),
            "factory.warn_stale_assignment" => Some(factory.warn_stale_assignment.to_string()),
            "factory.block_stale_assignment" => Some(factory.block_stale_assignment.to_string()),
            "factory.stale_threshold_commits" => Some(factory.stale_threshold_commits.to_string()),
            "factory.stall_threshold_secs" => Some(factory.stall_threshold_secs.to_string()),
            "factory.restart_worker_between_tasks" => Some(factory.restart_worker_between_tasks.to_string()),
            "factory.context_recycle_threshold_percent" => Some(factory.context_recycle_threshold_percent.to_string()),
            "factory.stall_after_secs" => Some(factory.stall_after_secs.to_string()),
            "factory.active_check_secs" => Some(factory.active_check_secs.to_string()),
            "factory.delivery_stalled_priority_secs" => Some(factory.delivery_stalled_priority_secs.to_string()),
            "factory.delivery_stalled_normal_secs" => Some(factory.delivery_stalled_normal_secs.to_string()),
            "factory.strict_cli" => Some(factory.strict_cli.to_string()),
            "factory.release_train" => Some(factory.release_train.to_string()),
            "factory.target_cache_high_watermark_percent" => Some(factory.target_cache_high_watermark_percent.to_string()),
            "factory.target_cache_low_watermark_percent" => Some(factory.target_cache_low_watermark_percent.to_string()),
            "factory.target_cache_min_idle_secs" => Some(factory.target_cache_min_idle_secs.to_string()),
            "factory.target_cache_retention_count" => Some(factory.target_cache_retention_count.to_string()),
            "factory.claude.worker_mcp" => Some(factory.claude.worker_mcp.as_str().into()),
            "factory.claude.worker_sandbox" => Some(factory.claude.worker_sandbox.as_str().into()),
            "factory.claude.remote_control" => Some(factory.claude.remote_control.to_string()),
            "factory.gateway.enabled" => Some(factory.gateway.enabled.to_string()),
            "factory.gateway.endpoint" => Some(factory.gateway.endpoint.clone().unwrap_or_default()),
            "factory.gateway.key_file" => Some(factory.gateway.key_file.clone().unwrap_or_default()),
            "factory.gateway.dashboard" => Some(factory.gateway.dashboard.clone().unwrap_or_default()),
            "factory.gateway.dashboard_key_file" => Some(factory.gateway.dashboard_key_file.clone().unwrap_or_default()),
            "factory.claude.fallback_model" => Some(factory.claude.fallback_model.clone().unwrap_or_default()),
            "factory.nice_cargo" => Some(factory.nice_cargo.to_string()),
            "factory.spawn_min_free_gib" => Some(factory.spawn_min_free_gib.to_string()),
            "factory.prompt_retention_days" => Some(factory.prompt_retention_days.to_string()),
            "factory.event_telemetry_retention_days" => {
                Some(factory.event_telemetry_retention_days.to_string())
            }
            "factory.prompt_transcript_retention_days" => Some(factory.prompt_transcript_retention_days.to_string()),
            "factory.supervisor_queue_retention_days" => Some(factory.supervisor_queue_retention_days.to_string()),
            "factory.worker_build_jobs" | "factory.cargo_build_jobs" => {
                Some(factory.cargo_build_jobs.clone())
            }
            "factory.epic_base_branch" => {
                Some(factory.epic_base_branch.clone().unwrap_or_default())
            }
            "factory.ai_enrichment.enabled" => Some(factory.ai_enrichment.enabled.to_string()),
            "factory.ai_enrichment.endpoint" => Some(factory.ai_enrichment.endpoint.clone()),
            "factory.ai_enrichment.provider" => Some(factory.ai_enrichment.provider.clone()),
            "factory.ai_enrichment.api_key_env" => Some(factory.ai_enrichment.api_key_env.clone()),
            "factory.ai_enrichment.model" => Some(factory.ai_enrichment.model.clone()),
            "factory.ai_enrichment.effort" => Some(factory.ai_enrichment.effort.clone()),
            "upkeep.codemap" => Some(self.upkeep().codemap().to_string()),
            "upkeep.product_overview" => Some(self.upkeep().product_overview().to_string()),
            "qa.registry.enforce" => Some(qa.registry.enforce.to_string()),
            "qa.registry.path" => Some(qa.registry.path.clone()),
            "qa.mode" => Some(qa.mode.to_string()),
            "qa.visual_gate" => Some(qa.visual_gate.to_string()),
            "qa.evidence_gate" => Some(qa.evidence_gate.to_string()),
            "qa.terminal_render_paths" => Some(qa.terminal_render_paths.join(",")),
            "qa.terminal_interaction_paths" => Some(qa.terminal_interaction_paths.join(",")),
            "qa.user_facing_paths" => Some(qa.user_facing_paths.join(",")),
            "qa.api_paths" => Some(qa.api_paths.join(",")),
            "qa.asset_root" => Some(qa.asset_root),
            "qa.pass_timeout_mins" => Some(qa.pass_timeout_mins.to_string()),
            "qa.max_rounds" => Some(qa.max_rounds.to_string()),
            "qa.github_status" => Some(qa.github_status.to_string()),
            "qa.preflight_gh_token" => Some(qa.preflight_gh_token.to_string()),
            "qa.deployed_origins" => Some(qa.deployed_origins.join(",")),
            "qa.preflight_env_files" => Some(qa.preflight_env_files.join(",")),
            "qa.capture.base_url" => Some(capture.base_url),
            "qa.capture.serve" => Some(capture.serve),
            "qa.capture.ready_path" => Some(capture.ready_path),
            "qa.capture.shots" => Some(capture.shots),
            "qa.capture.credentials_env" => Some(capture.credentials_env),
            "qa.capture.login_path" => Some(capture.login_path),
            "qa.capture.success_url" => Some(capture.success_url),
            "qa.capture.email_sel" => Some(capture.email_sel),
            "qa.capture.password_sel" => Some(capture.password_sel),
            "qa.capture.submit_sel" => Some(capture.submit_sel),
            "qa.capture.mask" => Some(capture.mask.join(",")),
            "qa.capture.viewports" => Some(capture.viewports.join(",")),
            "qa.capture.max_shots" => Some(capture.max_shots.to_string()),
            "qa.capture.timeout_secs" => Some(capture.timeout_secs.to_string()),
            "qa.capture.max_html_mb" => Some(capture.max_html_mb.to_string()),
            "qa.post_release.command" => Some(qa.post_release.clone().unwrap_or_default().command),
            "qa.post_release.window_mins" => Some(qa.post_release.clone().unwrap_or_default().window_mins.to_string()),
            "qa.post_release.interval_mins" => Some(qa.post_release.clone().unwrap_or_default().interval_mins.to_string()),
            "qa.post_release.timeout_secs" => Some(qa.post_release.clone().unwrap_or_default().timeout_secs.to_string()),
            "qa.post_release.release_branches" => Some(qa.post_release.clone().unwrap_or_default().release_branches.join(",")),
            "qa.post_release.env" => Some(qa.post_release.clone().unwrap_or_default().env.join(",")),
            "qa.preflight_hook" => Some(qa.preflight_hook.clone().unwrap_or_default()),
            "qa.preflight_hook_timeout_secs" => Some(qa.preflight_hook_timeout_secs.to_string()),
            // Dev section
            "dev.dev_mode" => Some(dev.dev_mode.to_string()),
            "dev.trace_commands" => Some(dev.trace_commands.to_string()),
            "dev.trace_store_ops" => Some(dev.trace_store_ops.to_string()),
            "dev.trace_claude_api" => Some(dev.trace_claude_api.to_string()),
            "dev.trace_hooks" => Some(dev.trace_hooks.to_string()),
            "dev.trace_retention_days" => Some(dev.trace_retention_days.to_string()),
            "daemon.archive_max_bytes" => Some(daemon.archive_max_bytes.to_string()),
            "daemon.archive_retention_days" => Some(daemon.archive_retention_days.to_string()),
            "daemon.relevance_sampling_enabled" => {
                Some(daemon.relevance_sampling_enabled.to_string())
            }
            "daemon.relevance_sampling_interval_secs" => {
                Some(daemon.relevance_sampling_interval_secs.to_string())
            }
            "daemon.relevance_sampling_sample_size" => {
                Some(daemon.relevance_sampling_sample_size.to_string())
            }
            "memory.session_learn_auto" => Some(memory.session_learn_auto.to_string()),
            "memory.session_learn_min_turns" => Some(memory.session_learn_min_turns.to_string()),
            "memory.session_learn_min_minutes" => {
                Some(memory.session_learn_min_minutes.to_string())
            }
            "memory.decay.curated_importance_floor" => {
                Some(memory.decay.curated_importance_floor.to_string())
            }
            "memory.decay.promote_on_access" => Some(memory.decay.promote_on_access.to_string()),
            // Code section
            "code.enabled" => Some(self.code.clone().unwrap_or_default().enabled.to_string()),
            "code.watch_paths" => Some(self.code.clone().unwrap_or_default().watch_paths.join(",")),
            "code.exclude_patterns" => Some(
                self.code
                    .clone()
                    .unwrap_or_default()
                    .exclude_patterns
                    .join(","),
            ),
            "code.extensions" => Some(self.code.clone().unwrap_or_default().extensions.join(",")),
            "code.index_interval_secs" => Some(
                self.code
                    .clone()
                    .unwrap_or_default()
                    .index_interval_secs
                    .to_string(),
            ),
            "code.debounce_ms" => Some(
                self.code
                    .clone()
                    .unwrap_or_default()
                    .debounce_ms
                    .to_string(),
            ),
            // Staging section
            "staging.staging_dir" | "staging.large_artifact_dir" => {
                Some(staging.staging_dir.unwrap_or_default())
            }
            "staging.scratch_root" => Some(staging.scratch_root.unwrap_or_default()),
            "staging.tmpfs_warning_threshold_bytes" => {
                Some(staging.tmpfs_warning_threshold_bytes.to_string())
            }
            // Issues section
            "issues.repo" => Some(issues.repo.unwrap_or_default()),
            "issues.components.cassy" => Some(issue_repos.cassy),
            "issues.components.violet" => Some(issue_repos.violet),
            "issues.components.cloud" => Some(issue_repos.cloud),
            "secrets.destination" => Some(
                self.secrets
                    .as_ref()
                    .and_then(|secrets| secrets.destination.clone())
                    .unwrap_or_default(),
            ),
            "secrets.auto_delete" => Some(
                self.secrets
                    .as_ref()
                    .and_then(|secrets| secrets.auto_delete.clone())
                    .unwrap_or_else(|| "off".into()),
            ),
            // History section
            "history.github_repo" => Some(history.github_repo.unwrap_or_default()),
            "fixy.base_url" => Some(values::fixy_base_url(self)),
            "fixy.workspace" => Some(self.fixy.as_ref().and_then(|fixy| fixy.workspace.clone()).unwrap_or_default()),
            "fixy.project" => Some(self.fixy.as_ref().and_then(|fixy| fixy.project.clone()).unwrap_or_default()),
            // Release section
            "release.claude_account_allowlist" => Some(release.claude_account_allowlist.join(",")),
            // Notifications section
            "notifications.enabled" => Some(notifications.enabled.to_string()),
            "notifications.on_permission_prompt" => {
                Some(notifications.on_permission_prompt.to_string())
            }
            "notifications.on_idle_prompt" => Some(notifications.on_idle_prompt.to_string()),
            "notifications.on_auth_success" => Some(notifications.on_auth_success.to_string()),
            "notifications.webhook_url" => Some(notifications.webhook_url.unwrap_or_default()),
            // Agent section
            "agent.name" => Some(self.agent.clone().unwrap_or_default().name),
            "agent.max_concurrent_tasks" => Some(
                self.agent
                    .clone()
                    .unwrap_or_default()
                    .max_concurrent_tasks
                    .to_string(),
            ),
            "agent.capabilities" => Some(
                self.agent
                    .clone()
                    .unwrap_or_default()
                    .capabilities
                    .join(","),
            ),
            // Coordination section
            "coordination.mode" => {
                let mode = self.coordination.clone().unwrap_or_default().mode;
                Some(match mode {
                    CoordinationMode::Local => "local".to_string(),
                    CoordinationMode::Cloud => "cloud".to_string(),
                })
            }
            "coordination.cloud_url" => self.coordination.clone().unwrap_or_default().cloud_url,
            // Lease section
            "lease.default_duration_mins" => Some(
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .default_duration_mins
                    .to_string(),
            ),
            "lease.max_duration_mins" => Some(
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .max_duration_mins
                    .to_string(),
            ),
            "lease.heartbeat_interval_secs" => Some(
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .heartbeat_interval_secs
                    .to_string(),
            ),
            "lease.expiry_grace_secs" => Some(
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .expiry_grace_secs
                    .to_string(),
            ),
            // Verification section
            "verification.enabled" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            "verification.model" => Some(self.verification.clone().unwrap_or_default().model),
            "verification.carry_target_catch_up" => {
                Some(self.verification().carry_target_catch_up.to_string())
            }
            "verification.force_bypass_allowed" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .force_bypass_allowed
                    .to_string(),
            ),
            "verification.criteria_only" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .criteria_only
                    .to_string(),
            ),
            "verification.timeout_secs" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .timeout_secs
                    .to_string(),
            ),
            "verification.patterns.todo_comments" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .todo_comments
                    .to_string(),
            ),
            "verification.patterns.temporal_shortcuts" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .temporal_shortcuts
                    .to_string(),
            ),
            "verification.patterns.stub_implementations" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .stub_implementations
                    .to_string(),
            ),
            "verification.patterns.empty_error_handlers" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .empty_error_handlers
                    .to_string(),
            ),
            "verification.patterns.custom" => Some(
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .custom
                    .join(","),
            ),
            // Worktrees section
            "worktrees.enabled" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            "worktrees.base_path" => Some(self.worktrees.clone().unwrap_or_default().base_path),
            "worktrees.branch_prefix" => {
                Some(self.worktrees.clone().unwrap_or_default().branch_prefix)
            }
            "worktrees.auto_merge" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .auto_merge
                    .to_string(),
            ),
            "worktrees.cleanup_on_close" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .cleanup_on_close
                    .to_string(),
            ),
            "worktrees.promote_entries_on_merge" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .promote_entries_on_merge
                    .to_string(),
            ),
            "worktrees.abandon_ttl_hours" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .abandon_ttl_hours
                    .to_string(),
            ),
            "worktrees.global_sweep_debounce_secs" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .global_sweep_debounce_secs
                    .to_string(),
            ),
            "worktrees.sweep_claude_agent_dirs" => Some(
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .sweep_claude_agent_dirs
                    .to_string(),
            ),
            // Telemetry section
            "telemetry.enabled" => Some(
                self.telemetry
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            "telemetry.consent_given" => Some(
                self.telemetry
                    .clone()
                    .unwrap_or_default()
                    .consent_given
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| "not set".to_string()),
            ),
            // LLM section
            "llm.harness" => Some(
                self.llm()
                    .harness
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            "llm.model" => Some(
                self.llm()
                    .model
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            "llm.reasoning_effort" => Some(
                self.llm()
                    .reasoning_effort
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            "llm.supervisor.harness" => Some(
                self.llm()
                    .supervisor
                    .as_ref()
                    .and_then(|s| s.harness.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            "llm.supervisor.model" => Some(
                self.llm()
                    .supervisor
                    .as_ref()
                    .and_then(|s| s.model.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            "llm.supervisor.reasoning_effort" => Some(
                self.llm()
                    .supervisor
                    .as_ref()
                    .and_then(|s| s.reasoning_effort.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            "llm.worker.harness" => Some(
                self.llm()
                    .worker
                    .as_ref()
                    .and_then(|s| s.harness.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            "llm.worker.model" => Some(
                self.llm()
                    .worker
                    .as_ref()
                    .and_then(|s| s.model.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            "llm.worker.reasoning_effort" => Some(
                self.llm()
                    .worker
                    .as_ref()
                    .and_then(|s| s.reasoning_effort.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            _ => None,
        }
    }
}
