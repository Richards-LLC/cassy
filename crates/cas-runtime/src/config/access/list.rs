use cas_types::ThemeConfig;

use crate::config::*;

impl Config {
    pub fn list(&self) -> Vec<(String, String)> {
        let cloud = self.cloud.clone().unwrap_or_default();
        let hooks = self.hooks.clone().unwrap_or_default();
        let tasks = self.tasks.clone().unwrap_or_default();
        let qa = self.resolved_qa();
        let dev = self.dev.clone().unwrap_or_default();
        let daemon = self.daemon.clone().unwrap_or_default();
        let staging = self.staging.clone().unwrap_or_default();
        let issues = self.issues.clone().unwrap_or_default();
        let history = self.history.clone().unwrap_or_default();
        let issue_repos = issues.resolved_registry();
        let notifications = self.notifications.clone().unwrap_or_default();
        let skill_validation = self.skill_validation.clone().unwrap_or_default();
        let skills = self.skills.clone().unwrap_or_default();
        let memory = self.memory.clone().unwrap_or_default();
        let factory = self.factory();
        vec![
            ("accounts.disabled".into(), self.get("accounts.disabled").unwrap()),
            ("accounts.selection".into(), self.get("accounts.selection").unwrap()),
            ("accounts.threshold".into(), self.get("accounts.threshold").unwrap()),
            ("slack.channels".into(), self.get("slack.channels").unwrap()),
            ("slack.stakeholder_contacts".into(), self.get("slack.stakeholder_contacts").unwrap()),
            ("hub.transport_mode".into(), self.get("hub.transport_mode").unwrap()),
            (
                "hub.tailscale_serve".to_string(),
                self.get("hub.tailscale_serve").unwrap(),
            ),
            (
                "slack.transport".to_string(),
                self.get("slack.transport").unwrap(),
            ),
            (
                "peers.same_repo_scope".to_string(),
                self.get("peers.same_repo_scope").unwrap(),
            ),
            (
                "slack.wake_enabled".to_string(),
                self.get("slack.wake_enabled").unwrap(),
            ),
            (
                "slack.violet_bot_user_ids".to_string(),
                self.get("slack.violet_bot_user_ids").unwrap(),
            ),
            ("rules.draft_ttl_days".into(), self.rules().draft_ttl_days.to_string()),
            // Sync section
            ("sync.enabled".to_string(), self.sync.enabled.to_string()),
            ("sync.target".to_string(), self.sync.target.clone()),
            (
                "sync.min_helpful".to_string(),
                self.sync.min_helpful.to_string(),
            ),
            (
                "sync.promotion_threshold".to_string(),
                self.sync.promotion_threshold.to_string(),
            ),
            (
                "sync.demotion_threshold".to_string(),
                self.sync.demotion_threshold.to_string(),
            ),
            (
                "sync.promotion_evidence".to_string(),
                self.sync.promotion_evidence.join(","),
            ),
            (
                "skill_validation.require_sandbox".to_string(),
                skill_validation.require_sandbox.to_string(),
            ),
            ("skills.optional".to_string(), skills.optional.join(",")),
            // Cloud section
            ("cloud.team_only".to_string(), cloud.team_only.to_string()),
            ("cloud.auto_sync".to_string(), cloud.auto_sync.to_string()),
            (
                "cloud.interval_secs".to_string(),
                cloud.interval_secs.to_string(),
            ),
            (
                "cloud.pull_on_start".to_string(),
                cloud.pull_on_start.to_string(),
            ),
            (
                "cloud.max_retries".to_string(),
                cloud.max_retries.to_string(),
            ),
            (
                "cloud.queue_pending_warning".to_string(),
                cloud.queue_pending_warning.to_string(),
            ),
            (
                "cloud.queue_oldest_warning_secs".to_string(),
                cloud.queue_oldest_warning_secs.to_string(),
            ),
            // Hooks section
            (
                "hooks.capture_enabled".to_string(),
                hooks.capture_enabled.to_string(),
            ),
            (
                "hooks.capture_tools".to_string(),
                hooks.capture_tools.join(","),
            ),
            (
                "hooks.inject_context".to_string(),
                hooks.inject_context.to_string(),
            ),
            (
                "hooks.context_limit".to_string(),
                hooks.context_limit.to_string(),
            ),
            (
                "hooks.generate_summaries".to_string(),
                hooks.generate_summaries.to_string(),
            ),
            (
                "hooks.token_budget".to_string(),
                hooks.token_budget.to_string(),
            ),
            ("hooks.ai_context".to_string(), hooks.ai_context.to_string()),
            ("hooks.ai_model".to_string(), hooks.ai_model.clone()),
            (
                "hooks.ai_fallback".to_string(),
                hooks.ai_fallback.to_string(),
            ),
            (
                "hooks.minimal_start".to_string(),
                hooks.minimal_start.to_string(),
            ),
            (
                "hooks.session_start_memories".to_string(),
                hooks.session_start_memories.to_string(),
            ),
            // Hooks.plan_mode section
            (
                "hooks.plan_mode.enabled".to_string(),
                hooks.plan_mode.enabled.to_string(),
            ),
            (
                "hooks.plan_mode.token_budget".to_string(),
                hooks.plan_mode.token_budget.to_string(),
            ),
            (
                "hooks.plan_mode.task_limit".to_string(),
                hooks.plan_mode.task_limit.to_string(),
            ),
            (
                "hooks.plan_mode.show_dependencies".to_string(),
                hooks.plan_mode.show_dependencies.to_string(),
            ),
            (
                "hooks.plan_mode.include_closed".to_string(),
                hooks.plan_mode.include_closed.to_string(),
            ),
            (
                "hooks.plan_mode.semantic_search".to_string(),
                hooks.plan_mode.semantic_search.to_string(),
            ),
            // Tasks section
            (
                "tasks.commit_nudge_on_close".to_string(),
                tasks.commit_nudge_on_close.to_string(),
            ),
            (
                "tasks.block_exit_on_open".to_string(),
                tasks.block_exit_on_open.to_string(),
            ),
            (
                "qa.user_facing_labels".to_string(),
                qa.user_facing_labels.join(","),
            ),
            (
                "qa.telemetry_sweep".to_string(),
                qa.telemetry_sweep.unwrap_or_default(),
            ),
            // Factory section (cas-1a05): the keys `get` and `set` accept.
            ("factory.focus_mode".into(), factory.focus_mode.clone().unwrap_or_default()),
            ("factory.slot_id".into(), factory.slot_id.clone().unwrap_or_default()),
            ("factory.claude.worker_mcp".into(), factory.claude.worker_mcp.as_str().into()),
            ("factory.claude.worker_sandbox".into(), factory.claude.worker_sandbox.as_str().into()),
            ("factory.claude.remote_control".into(), factory.claude.remote_control.to_string()),
            ("factory.gateway.enabled".into(), factory.gateway.enabled.to_string()),
            ("factory.gateway.endpoint".into(), factory.gateway.endpoint.clone().unwrap_or_default()),
            ("factory.gateway.key_file".into(), factory.gateway.key_file.clone().unwrap_or_default()),
            ("factory.gateway.dashboard".into(), factory.gateway.dashboard.clone().unwrap_or_default()),
            ("factory.gateway.dashboard_key_file".into(), factory.gateway.dashboard_key_file.clone().unwrap_or_default()),
            ("factory.claude.fallback_model".into(), factory.claude.fallback_model.clone().unwrap_or_default()),
            ("factory.commander_mirror_enabled".to_string(), factory.commander_mirror_enabled.to_string()),
            ("factory.write_roots".to_string(), factory.write_roots.join(",")),
            ("factory.supervisor_only_mcp".to_string(), factory.worker_policy.supervisor_only_mcp.join(",")),
            ("factory.supervisor_only_env".to_string(), factory.worker_policy.supervisor_only_env.join(",")),
            ("factory.worker_credential_env".to_string(), factory.worker_policy.worker_credential_env.join(",")),
            ("factory.worker_denied_clis".to_string(), factory.worker_denied_clis.join(",")),
            ("factory.worker_denied_mcp_tools".to_string(), factory.worker_denied_mcp_tools.join(",")),
            (
                "factory.artifacts_root".to_string(),
                factory
                    .artifacts_root
                    .clone()
                    .unwrap_or_else(|| FACTORY_ARTIFACTS_ROOT_DEFAULT.to_string()),
            ),
            (
                "factory.scratch_root".to_string(),
                factory.scratch_root.clone().unwrap_or_default(),
            ),
            ("factory.codex_home".to_string(), factory.codex_home.clone().unwrap_or_default()),
            (
                "factory.worker_local_gate".to_string(),
                factory.worker_local_gate.clone().unwrap_or_default(),
            ),
            (
                "factory.release_command".to_string(),
                factory.release_command.clone().unwrap_or_default(),
            ),
            (
                "factory.design_review_bug_threshold".to_string(),
                factory.design_review_bug_threshold.to_string(),
            ),
            (
                "factory.design_review_window_hours".to_string(),
                factory.design_review_window_hours.to_string(),
            ),
            (
                "factory.supervisor_message_debounce_secs".to_string(),
                factory.supervisor_message_debounce_secs.to_string(),
            ),
            (
                "factory.supervisor_message_wakes_per_hour".to_string(),
                factory.supervisor_message_wakes_per_hour.to_string(),
            ),
            (
                "factory.supervisor_wake_input_budget".to_string(),
                factory.supervisor_wake_input_budget.map_or_else(|| "(default)".to_string(), |cap| cap.to_string()),
            ),
            (
                "factory.supervisor_context_budget_percent".to_string(),
                factory.supervisor_context_budget_percent().to_string(),
            ),
            (
                "factory.message_max_chars".to_string(),
                factory.message_max_chars.to_string(),
            ),
            (
                "factory.message_max_chars_escalation".to_string(),
                factory.message_max_chars_escalation.to_string(),
            ),
            (
                "factory.note_max_chars".to_string(),
                factory.note_max_chars.to_string(),
            ),
            (
                "factory.max_concurrent_builders".to_string(),
                factory.max_concurrent_builders.to_string(),
            ),
            (
                "factory.auto_route_builds".to_string(),
                factory.auto_route_builds.to_string(),
            ),
            ("factory.max_workers".to_string(), factory.max_workers().to_string()),
            ("factory.autostaff.enabled".to_string(), factory.autostaff.enabled.to_string()),
            ("factory.autostaff.max_workers".to_string(), factory.autostaff.max_workers.to_string()),
            ("factory.autostaff.max_priority".to_string(), factory.autostaff.max_priority.to_string()),
            ("factory.autostaff.require_github_issue".to_string(), factory.autostaff.require_github_issue.to_string()),
            ("factory.autostaff.bugs_only".to_string(), factory.autostaff.bugs_only.to_string()),
            ("factory.autostaff.target".to_string(), factory.autostaff.target.clone()),
            ("factory.autostaff.cli".to_string(), factory.autostaff.cli.clone()),
            ("factory.autostaff.model".to_string(), factory.autostaff.model.clone()),
            ("factory.autostaff.effort".to_string(), factory.autostaff.effort.clone()),
            ("factory.build_guard.max_load_ratio".to_string(), format!("{:?}", factory.build_guard.max_load_ratio)),
            ("factory.build_guard.max_cpu_pressure_percent".to_string(), format!("{:?}", factory.build_guard.max_cpu_pressure_percent)),
            ("factory.build_guard.max_memory_pressure_percent".to_string(), format!("{:?}", factory.build_guard.max_memory_pressure_percent)),
            ("factory.build_guard.min_available_memory_gib".to_string(), factory.build_guard.min_available_memory_gib.to_string()),
            (
                "factory.worker_memory_high_gib".to_string(),
                factory.worker_memory_high_gib.to_string(),
            ),
            (
                "factory.tool_output_tokens".to_string(),
                factory.tool_output_tokens.to_string(),
            ),
            (
                "factory.render_max_fps".to_string(),
                factory.render_max_fps.to_string(),
            ),
            (
                "factory.render_unfocused_fps".to_string(),
                factory.render_unfocused_fps.to_string(),
            ),
            (
                "factory.warn_stale_assignment".to_string(),
                factory.warn_stale_assignment.to_string(),
            ),
            (
                "factory.block_stale_assignment".to_string(),
                factory.block_stale_assignment.to_string(),
            ),
            (
                "factory.stale_threshold_commits".to_string(),
                factory.stale_threshold_commits.to_string(),
            ),
            (
                "factory.stall_threshold_secs".to_string(),
                factory.stall_threshold_secs.to_string(),
            ),
            (
                "factory.restart_worker_between_tasks".to_string(),
                factory.restart_worker_between_tasks.to_string(),
            ),
            (
                "factory.context_recycle_threshold_percent".to_string(),
                factory.context_recycle_threshold_percent.to_string(),
            ),
            (
                "factory.stall_after_secs".to_string(),
                factory.stall_after_secs.to_string(),
            ),
            (
                "factory.active_check_secs".to_string(),
                factory.active_check_secs.to_string(),
            ),
            (
                "factory.delivery_stalled_priority_secs".to_string(),
                factory.delivery_stalled_priority_secs.to_string(),
            ),
            (
                "factory.delivery_stalled_normal_secs".to_string(),
                factory.delivery_stalled_normal_secs.to_string(),
            ),
            (
                "factory.strict_cli".to_string(),
                factory.strict_cli.to_string(),
            ),
            (
                "factory.release_train".to_string(),
                factory.release_train.to_string(),
            ),
            (
                "factory.target_cache_high_watermark_percent".to_string(),
                factory.target_cache_high_watermark_percent.to_string(),
            ),
            (
                "factory.target_cache_low_watermark_percent".to_string(),
                factory.target_cache_low_watermark_percent.to_string(),
            ),
            (
                "factory.target_cache_min_idle_secs".to_string(),
                factory.target_cache_min_idle_secs.to_string(),
            ),
            (
                "factory.target_cache_retention_count".to_string(),
                factory.target_cache_retention_count.to_string(),
            ),
            (
                "factory.nice_cargo".to_string(),
                factory.nice_cargo.to_string(),
            ),
            (
                "factory.spawn_min_free_gib".to_string(),
                factory.spawn_min_free_gib.to_string(),
            ),
            (
                "factory.prompt_retention_days".to_string(),
                factory.prompt_retention_days.to_string(),
            ),
            (
                "factory.event_telemetry_retention_days".to_string(),
                factory.event_telemetry_retention_days.to_string(),
            ),
            (
                "factory.prompt_transcript_retention_days".to_string(),
                factory.prompt_transcript_retention_days.to_string(),
            ),
            (
                "factory.supervisor_queue_retention_days".to_string(),
                factory.supervisor_queue_retention_days.to_string(),
            ),
            (
                "factory.worker_build_jobs".to_string(),
                factory.cargo_build_jobs.clone(),
            ),
            (
                "factory.epic_base_branch".to_string(),
                factory.epic_base_branch.clone().unwrap_or_default(),
            ),
            (
                "factory.ai_enrichment.enabled".to_string(),
                factory.ai_enrichment.enabled.to_string(),
            ),
            (
                "factory.ai_enrichment.endpoint".to_string(),
                factory.ai_enrichment.endpoint.clone(),
            ),
            (
                "factory.ai_enrichment.provider".to_string(),
                factory.ai_enrichment.provider.clone(),
            ),
            (
                "factory.ai_enrichment.api_key_env".to_string(),
                factory.ai_enrichment.api_key_env.clone(),
            ),
            (
                "factory.ai_enrichment.model".to_string(),
                factory.ai_enrichment.model.clone(),
            ),
            (
                "factory.ai_enrichment.effort".to_string(),
                factory.ai_enrichment.effort.clone(),
            ),
            ("upkeep.codemap".into(), self.upkeep().codemap().to_string()),
            ("upkeep.product_overview".into(), self.upkeep().product_overview().to_string()),
            ("qa.registry.enforce".into(), qa.registry.enforce.to_string()),
            ("qa.registry.path".to_string(), qa.registry.path.clone()),
            ("qa.capture.base_url".into(), self.get("qa.capture.base_url").unwrap()),
            ("qa.capture.serve".into(), self.get("qa.capture.serve").unwrap()),
            ("qa.capture.ready_path".into(), self.get("qa.capture.ready_path").unwrap()),
            ("qa.capture.shots".into(), self.get("qa.capture.shots").unwrap()),
            ("qa.capture.credentials_env".into(), self.get("qa.capture.credentials_env").unwrap()),
            ("qa.capture.login_path".into(), self.get("qa.capture.login_path").unwrap()),
            ("qa.capture.success_url".into(), self.get("qa.capture.success_url").unwrap()),
            ("qa.capture.email_sel".into(), self.get("qa.capture.email_sel").unwrap()),
            ("qa.capture.password_sel".into(), self.get("qa.capture.password_sel").unwrap()),
            ("qa.capture.submit_sel".into(), self.get("qa.capture.submit_sel").unwrap()),
            ("qa.capture.mask".into(), self.get("qa.capture.mask").unwrap()),
            ("qa.capture.viewports".into(), self.get("qa.capture.viewports").unwrap()),
            ("qa.capture.max_shots".into(), self.get("qa.capture.max_shots").unwrap()),
            ("qa.capture.timeout_secs".into(), self.get("qa.capture.timeout_secs").unwrap()),
            ("qa.capture.max_html_mb".into(), self.get("qa.capture.max_html_mb").unwrap()),
            ("qa.post_release.command".into(), self.get("qa.post_release.command").unwrap()),
            ("qa.post_release.window_mins".into(), self.get("qa.post_release.window_mins").unwrap()),
            ("qa.post_release.interval_mins".into(), self.get("qa.post_release.interval_mins").unwrap()),
            ("qa.post_release.timeout_secs".into(), self.get("qa.post_release.timeout_secs").unwrap()),
            ("qa.post_release.release_branches".into(), self.get("qa.post_release.release_branches").unwrap()),
            ("qa.post_release.env".into(), self.get("qa.post_release.env").unwrap()),
            ("qa.mode".to_string(), qa.mode.to_string()),
            ("qa.visual_gate".to_string(), qa.visual_gate.to_string()),
            ("qa.evidence_gate".to_string(), qa.evidence_gate.to_string()),
            ("qa.api_paths".to_string(), qa.api_paths.join(",")),
            ("qa.asset_root".to_string(), qa.asset_root.clone()),
            (
                "qa.terminal_render_paths".to_string(),
                qa.terminal_render_paths.join(","),
            ),
            (
                "qa.terminal_interaction_paths".to_string(),
                qa.terminal_interaction_paths.join(","),
            ),
            (
                "qa.user_facing_paths".to_string(),
                qa.user_facing_paths.join(","),
            ),
            (
                "qa.pass_timeout_mins".to_string(),
                qa.pass_timeout_mins.to_string(),
            ),
            ("qa.max_rounds".to_string(), qa.max_rounds.to_string()),
            ("qa.github_status".to_string(), qa.github_status.to_string()),
            (
                "qa.deployed_origins".to_string(),
                qa.deployed_origins.join(","),
            ),
            (
                "qa.preflight_gh_token".to_string(),
                qa.preflight_gh_token.to_string(),
            ),
            (
                "qa.preflight_env_files".to_string(),
                qa.preflight_env_files.join(","),
            ),
            (
                "qa.preflight_hook".to_string(),
                qa.preflight_hook.clone().unwrap_or_default(),
            ),
            (
                "qa.preflight_hook_timeout_secs".to_string(),
                qa.preflight_hook_timeout_secs.to_string(),
            ),
            // Dev section
            ("dev.dev_mode".to_string(), dev.dev_mode.to_string()),
            (
                "dev.trace_commands".to_string(),
                dev.trace_commands.to_string(),
            ),
            (
                "dev.trace_store_ops".to_string(),
                dev.trace_store_ops.to_string(),
            ),
            (
                "dev.trace_claude_api".to_string(),
                dev.trace_claude_api.to_string(),
            ),
            ("dev.trace_hooks".to_string(), dev.trace_hooks.to_string()),
            (
                "dev.trace_retention_days".to_string(),
                dev.trace_retention_days.to_string(),
            ),
            (
                "daemon.archive_max_bytes".to_string(),
                daemon.archive_max_bytes.to_string(),
            ),
            (
                "daemon.archive_retention_days".to_string(),
                daemon.archive_retention_days.to_string(),
            ),
            (
                "daemon.relevance_sampling_enabled".to_string(),
                daemon.relevance_sampling_enabled.to_string(),
            ),
            (
                "daemon.relevance_sampling_interval_secs".to_string(),
                daemon.relevance_sampling_interval_secs.to_string(),
            ),
            (
                "daemon.relevance_sampling_sample_size".to_string(),
                daemon.relevance_sampling_sample_size.to_string(),
            ),
            (
                "memory.session_learn_auto".to_string(),
                memory.session_learn_auto.to_string(),
            ),
            (
                "memory.session_learn_min_turns".to_string(),
                memory.session_learn_min_turns.to_string(),
            ),
            (
                "memory.session_learn_min_minutes".to_string(),
                memory.session_learn_min_minutes.to_string(),
            ),
            (
                "memory.decay.curated_importance_floor".to_string(),
                memory.decay.curated_importance_floor.to_string(),
            ),
            (
                "memory.decay.promote_on_access".to_string(),
                memory.decay.promote_on_access.to_string(),
            ),
            // Code section
            (
                "code.enabled".to_string(),
                self.code.clone().unwrap_or_default().enabled.to_string(),
            ),
            (
                "code.watch_paths".to_string(),
                self.code.clone().unwrap_or_default().watch_paths.join(","),
            ),
            (
                "code.exclude_patterns".to_string(),
                self.code
                    .clone()
                    .unwrap_or_default()
                    .exclude_patterns
                    .join(","),
            ),
            (
                "code.extensions".to_string(),
                self.code.clone().unwrap_or_default().extensions.join(","),
            ),
            (
                "code.index_interval_secs".to_string(),
                self.code
                    .clone()
                    .unwrap_or_default()
                    .index_interval_secs
                    .to_string(),
            ),
            (
                "code.debounce_ms".to_string(),
                self.code
                    .clone()
                    .unwrap_or_default()
                    .debounce_ms
                    .to_string(),
            ),
            // Staging section
            (
                "staging.staging_dir".to_string(),
                staging.staging_dir.clone().unwrap_or_default(),
            ),
            (
                "staging.scratch_root".to_string(),
                staging.scratch_root.clone().unwrap_or_default(),
            ),
            (
                "staging.tmpfs_warning_threshold_bytes".to_string(),
                staging.tmpfs_warning_threshold_bytes.to_string(),
            ),
            // Issues section
            ("issues.repo".to_string(), issues.repo.unwrap_or_default()),
            ("issues.components.cassy".to_string(), issue_repos.cassy),
            ("issues.components.violet".to_string(), issue_repos.violet),
            ("issues.components.cloud".to_string(), issue_repos.cloud),
            (
                "secrets.destination".to_string(),
                self.get("secrets.destination").unwrap_or_default(),
            ),
            (
                "secrets.auto_delete".to_string(),
                self.get("secrets.auto_delete").unwrap_or_default(),
            ),
            // History section
            (
                "history.github_repo".to_string(),
                history.github_repo.unwrap_or_default(),
            ),
            ("fixy.base_url".to_string(), self.get("fixy.base_url").unwrap_or_default()),
            ("fixy.workspace".to_string(), self.get("fixy.workspace").unwrap_or_default()),
            ("fixy.project".to_string(), self.get("fixy.project").unwrap_or_default()),
            // Notifications section
            (
                "notifications.enabled".to_string(),
                notifications.enabled.to_string(),
            ),
            // Agent section
            (
                "agent.name".to_string(),
                self.agent.clone().unwrap_or_default().name,
            ),
            (
                "agent.max_concurrent_tasks".to_string(),
                self.agent
                    .clone()
                    .unwrap_or_default()
                    .max_concurrent_tasks
                    .to_string(),
            ),
            (
                "agent.capabilities".to_string(),
                self.agent
                    .clone()
                    .unwrap_or_default()
                    .capabilities
                    .join(","),
            ),
            // Coordination section
            (
                "coordination.mode".to_string(),
                match self.coordination.clone().unwrap_or_default().mode {
                    CoordinationMode::Local => "local".to_string(),
                    CoordinationMode::Cloud => "cloud".to_string(),
                },
            ),
            (
                "coordination.cloud_url".to_string(),
                self.coordination
                    .clone()
                    .unwrap_or_default()
                    .cloud_url
                    .unwrap_or_default(),
            ),
            // Lease section
            (
                "lease.default_duration_mins".to_string(),
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .default_duration_mins
                    .to_string(),
            ),
            (
                "lease.max_duration_mins".to_string(),
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .max_duration_mins
                    .to_string(),
            ),
            (
                "lease.heartbeat_interval_secs".to_string(),
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .heartbeat_interval_secs
                    .to_string(),
            ),
            (
                "lease.expiry_grace_secs".to_string(),
                self.lease
                    .clone()
                    .unwrap_or_default()
                    .expiry_grace_secs
                    .to_string(),
            ),
            // Verification section
            (
                "verification.enabled".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            (
                "verification.model".to_string(),
                self.verification.clone().unwrap_or_default().model,
            ),
            (
                "verification.carry_target_catch_up".to_string(),
                self.verification().carry_target_catch_up.to_string(),
            ),
            (
                "verification.force_bypass_allowed".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .force_bypass_allowed
                    .to_string(),
            ),
            (
                "verification.criteria_only".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .criteria_only
                    .to_string(),
            ),
            (
                "verification.timeout_secs".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .timeout_secs
                    .to_string(),
            ),
            (
                "verification.patterns.todo_comments".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .todo_comments
                    .to_string(),
            ),
            (
                "verification.patterns.temporal_shortcuts".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .temporal_shortcuts
                    .to_string(),
            ),
            (
                "verification.patterns.stub_implementations".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .stub_implementations
                    .to_string(),
            ),
            (
                "verification.patterns.empty_error_handlers".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .empty_error_handlers
                    .to_string(),
            ),
            (
                "verification.patterns.custom".to_string(),
                self.verification
                    .clone()
                    .unwrap_or_default()
                    .patterns
                    .custom
                    .join(","),
            ),
            // Worktrees section
            (
                "worktrees.enabled".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            (
                "worktrees.base_path".to_string(),
                self.worktrees.clone().unwrap_or_default().base_path,
            ),
            (
                "worktrees.branch_prefix".to_string(),
                self.worktrees.clone().unwrap_or_default().branch_prefix,
            ),
            (
                "worktrees.auto_merge".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .auto_merge
                    .to_string(),
            ),
            (
                "worktrees.cleanup_on_close".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .cleanup_on_close
                    .to_string(),
            ),
            (
                "worktrees.promote_entries_on_merge".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .promote_entries_on_merge
                    .to_string(),
            ),
            (
                "worktrees.abandon_ttl_hours".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .abandon_ttl_hours
                    .to_string(),
            ),
            (
                "worktrees.global_sweep_debounce_secs".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .global_sweep_debounce_secs
                    .to_string(),
            ),
            (
                "worktrees.sweep_claude_agent_dirs".to_string(),
                self.worktrees
                    .clone()
                    .unwrap_or_default()
                    .sweep_claude_agent_dirs
                    .to_string(),
            ),
            // Telemetry section
            (
                "telemetry.enabled".to_string(),
                self.telemetry
                    .clone()
                    .unwrap_or_default()
                    .enabled
                    .to_string(),
            ),
            (
                "telemetry.consent_given".to_string(),
                self.telemetry
                    .clone()
                    .unwrap_or_default()
                    .consent_given
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| "not set".to_string()),
            ),
            // LLM section
            (
                "llm.harness".to_string(),
                self.llm()
                    .harness
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            (
                "llm.model".to_string(),
                self.llm()
                    .model
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            (
                "llm.reasoning_effort".to_string(),
                self.llm()
                    .reasoning_effort
                    .clone()
                    .unwrap_or_else(|| "(default)".to_string()),
            ),
            (
                "llm.supervisor.harness".to_string(),
                self.llm()
                    .supervisor
                    .as_ref()
                    .and_then(|s| s.harness.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            (
                "llm.supervisor.model".to_string(),
                self.llm()
                    .supervisor
                    .as_ref()
                    .and_then(|s| s.model.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            (
                "llm.worker.harness".to_string(),
                self.llm()
                    .worker
                    .as_ref()
                    .and_then(|s| s.harness.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            (
                "llm.worker.model".to_string(),
                self.llm()
                    .worker
                    .as_ref()
                    .and_then(|s| s.model.clone())
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
            (
                "llm.reviewer.model".to_string(),
                self.llm()
                    .role_field("llm.reviewer.model")
                    .unwrap_or_else(|| "(inherit)".to_string()),
            ),
        ]
    }

    /// Draft rule lifecycle defaults.
    pub fn rules(&self) -> RulesConfig { self.rules.unwrap_or_default() }

    /// Get skill validation sandbox policy with defaults.
    pub fn skill_validation(&self) -> SkillValidationConfig {
        self.skill_validation.clone().unwrap_or_default()
    }

    /// Get agent config with defaults
    pub fn agent(&self) -> AgentConfig {
        self.agent.clone().unwrap_or_default()
    }

    /// Get coordination config with defaults
    pub fn coordination(&self) -> CoordinationConfig {
        self.coordination.clone().unwrap_or_default()
    }

    /// Get lease config with defaults
    pub fn lease(&self) -> LeaseConfig {
        self.lease.clone().unwrap_or_default()
    }

    /// Get verification config with defaults
    pub fn verification(&self) -> VerificationConfig {
        self.verification.clone().unwrap_or_default()
    }

    /// Get tasks config with defaults
    pub fn tasks(&self) -> TasksConfig {
        self.tasks.clone().unwrap_or_default()
    }

    /// Get QA gate configuration with defaults.
    pub fn qa(&self) -> QaConfig {
        self.resolved_qa()
    }

    /// Get worktrees config with defaults
    pub fn worktrees(&self) -> WorktreesConfig {
        self.worktrees.clone().unwrap_or_default()
    }

    /// Get telemetry config with defaults
    pub fn telemetry(&self) -> TelemetryConfig {
        self.telemetry.clone().unwrap_or_default()
    }

    /// Check if worktrees are enabled
    pub fn worktrees_enabled(&self) -> bool {
        self.worktrees.as_ref().map(|w| w.enabled).unwrap_or(false)
    }

    /// Check if exit blocking is enabled
    pub fn block_exit_on_open(&self) -> bool {
        self.tasks
            .as_ref()
            .map(|t| t.block_exit_on_open)
            .unwrap_or(true)
    }

    /// Check if verification is enabled
    pub fn verification_enabled(&self) -> bool {
        self.verification
            .as_ref()
            .map(|v| v.enabled)
            .unwrap_or(true)
    }

    /// Get theme config with defaults
    pub fn theme(&self) -> ThemeConfig {
        self.theme.clone().unwrap_or_default()
    }

    /// Get hooks config with defaults
    pub fn hooks(&self) -> HookConfig {
        self.hooks.clone().unwrap_or_default()
    }

    /// Get code indexing config with defaults
    pub fn code(&self) -> CodeConfig {
        self.code.clone().unwrap_or_default()
    }

    /// Get orchestration config with defaults
    pub fn orchestration(&self) -> OrchestrationConfig {
        self.orchestration.clone().unwrap_or_default()
    }

    /// Get factory config with defaults
    pub fn factory(&self) -> FactoryConfig {
        let mut factory = self.factory.clone().unwrap_or_default();
        factory.max_workers = factory.max_workers.or(self.user_max_workers);
        factory.supervisor_context_budget_percent = factory
            .supervisor_context_budget_percent
            .or(self.user_supervisor_context_budget_percent);
        if let Some(user_gateway) = &self.user_gateway {
            let local_enabled = self
                .local_gateway_enabled
                .or(factory.gateway.enabled.then_some(true));
            factory.gateway.enabled = local_enabled.unwrap_or(user_gateway.enabled);
            factory.gateway.endpoint = factory
                .gateway
                .endpoint
                .or_else(|| user_gateway.endpoint.clone());
            factory.gateway.key_file = factory
                .gateway
                .key_file
                .or_else(|| user_gateway.key_file.clone());
            factory.gateway.clients = factory
                .gateway
                .clients
                .or_else(|| user_gateway.clients.clone());
            factory.gateway.dashboard = user_gateway
                .dashboard
                .clone()
                .or(factory.gateway.dashboard);
            factory.gateway.dashboard_key_file = user_gateway
                .dashboard_key_file
                .clone()
                .or(factory.gateway.dashboard_key_file);
        }
        factory
    }

    /// Host admission always uses the user policy, independently of project config.
    pub fn machine_max_workers(&self) -> usize {
        self.user_max_workers.unwrap_or_else(|| FactoryConfig::default().max_workers())
    }

    /// An explicit project limit applies only to workers in this project's store.
    pub fn project_max_workers(&self) -> Option<usize> {
        self.factory.as_ref().and_then(|factory| factory.max_workers)
    }

    /// Where `factory().max_workers()` came from: project, user or default.
    pub fn max_workers_source(&self) -> &'static str {
        if self.factory.as_ref().is_some_and(|factory| factory.max_workers.is_some()) {
            "project"
        } else if self.user_max_workers.is_some() {
            "user"
        } else {
            "default"
        }
    }

    /// Get LLM config with defaults, inheriting unset fields from `~/.cas/config.toml`.
    ///
    /// Precedence per field: project role > project top-level > user role >
    /// user top-level > built-in default.
    pub fn llm(&self) -> LlmConfig {
        let mut merged = self.llm.clone().unwrap_or_default();
        if let Some(user) = &self.user_llm {
            let project_has_harness = merged.harness.is_some();
            let project_has_model = merged.model.is_some();
            let project_has_effort = merged.reasoning_effort.is_some();
            let merge_role =
                |project_role: Option<LlmRoleConfig>, user_role: Option<&LlmRoleConfig>| {
                    match (project_role, user_role) {
                        (Some(mut project), Some(user)) => {
                            if project.harness.is_none() && !project_has_harness {
                                project.harness = user.harness.clone();
                            }
                            if project.model.is_none() && !project_has_model {
                                project.model = user.model.clone();
                            }
                            if project.reasoning_effort.is_none() && !project_has_effort {
                                project.reasoning_effort = user.reasoning_effort.clone();
                            }
                            Some(project)
                        }
                        (None, Some(user)) => {
                            let role = LlmRoleConfig {
                                harness: (!project_has_harness)
                                    .then(|| user.harness.clone())
                                    .flatten(),
                                model: (!project_has_model)
                                    .then(|| user.model.clone())
                                    .flatten(),
                                reasoning_effort: (!project_has_effort)
                                    .then(|| user.reasoning_effort.clone())
                                    .flatten(),
                            };
                            (role.harness.is_some()
                                || role.model.is_some()
                                || role.reasoning_effort.is_some())
                            .then_some(role)
                        }
                        (project, None) => project,
                    }
                };
            merged.supervisor = merge_role(merged.supervisor, user.supervisor.as_ref());
            merged.worker = merge_role(merged.worker, user.worker.as_ref());
            if let Some(user) = &user.reviewer {
                let role = merged.reviewer.get_or_insert_default();
                role.harness = role.harness.take().or_else(|| user.harness.clone());
                role.model = role.model.take().or_else(|| user.model.clone());
                role.reasoning_effort = role.reasoning_effort.take().or_else(|| user.reasoning_effort.clone());
            }
            merged.harness = merged.harness.or_else(|| user.harness.clone());
            merged.model = merged.model.or_else(|| user.model.clone());
            merged.reasoning_effort = merged
                .reasoning_effort
                .or_else(|| user.reasoning_effort.clone());
        }
        merged
    }

    /// Get memory lifecycle configuration with defaults.
    pub fn memory(&self) -> MemoryConfig {
        self.memory.clone().unwrap_or_default()
    }
}
