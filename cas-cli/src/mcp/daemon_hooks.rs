//! Bind the factory daemon's callbacks to the application services.
use super::tools::core::{
    guidance,
    task::{
        self, block_hold, close_refusal,
        lifecycle::{close_ops, supervisor_push},
        repair_class, repeat_review, repo_context,
    },
    workflow::{self, premerge_verification},
};
use super::tools::service::{
    self,
    agent_search_system::message,
    factory_ops::{self, usage_limits},
    harness_observation, opencode_liveness, orphan_recovery, worker_liveness,
};
use crate::ui::factory::daemon::mcp_hooks::{Application, Callbacks, DaemonMcpHooks};

impl DaemonMcpHooks for Application {
    type AgyStep = harness_observation::AgyStep;
    type ContextUsage = factory_ops::ContextUsage;
    type DeathRelay = orphan_recovery::DeathRelay;
    type HarnessObservations = harness_observation::HarnessObservations;
    type LifecycleOutboxDrainReport = supervisor_push::LifecycleOutboxDrainReport;
    type Liveness = worker_liveness::Liveness;
    type OpenCodeObservation = opencode_liveness::OpenCodeObservation;
    type OrphanRecoverySummary = orphan_recovery::OrphanRecoverySummary;
    type OwningSupervisor = supervisor_push::OwningSupervisor;
    type RepairError = rmcp::ErrorData;
    type UnstampedWorkerDeath = orphan_recovery::UnstampedWorkerDeath;
    type UsageLimitEvidence = factory_ops::UsageLimitEvidence;
    type WorkerDeathCoalesceReport = orphan_recovery::WorkerDeathCoalesceReport;

    const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64 =
        supervisor_push::EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS;
    const LIFECYCLE_SOURCE_PREFIX: &'static str = supervisor_push::LIFECYCLE_SOURCE_PREFIX;
    const LIFECYCLE_WAKE_SOURCE_PREFIX: &'static str =
        supervisor_push::LIFECYCLE_WAKE_SOURCE_PREFIX;
    const VERIFIER_FACTORY_STORE_BUDGET: std::time::Duration =
        premerge_verification::VERIFIER_FACTORY_STORE_BUDGET;
    const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64 =
        factory_ops::SPAWN_BOOT_VERIFICATION_WINDOW_SECS;
    const WORKER_DEATH_COALESCE_SCAN_LIMIT: usize =
        orphan_recovery::WORKER_DEATH_COALESCE_SCAN_LIMIT;

    const CALLBACKS: Callbacks<Self> = Callbacks {
        supervisor_prefix: guidance::supervisor_prefix,

        answered_blocker_alert: block_hold::answered_blocker_alert,
        current_hold_reason: block_hold::current_hold_reason,
        reason_is_operator_owned: block_hold::reason_is_operator_owned,

        current_close_refusal: close_refusal::current,
        close_refusal_key: close_refusal::key,

        close_cycle_verdict: close_ops::close_cycle_verdict,
        required_verification_type: close_ops::required_verification_type,

        drain_lifecycle_outbox_with_agents: supervisor_push::drain_lifecycle_outbox_with_agents,
        is_lifecycle_wake_source: supervisor_push::is_lifecycle_wake_source,
        reconcile_blocked_task_alert: supervisor_push::reconcile_blocked_task_alert,
        relaunch_dead_task_owner: supervisor_push::relaunch_dead_task_owner,
        resolve_notice_recipient: supervisor_push::resolve_notice_recipient,
        resolve_owning_supervisor: supervisor_push::resolve_owning_supervisor,
        route_held_no_delivery_close: supervisor_push::route_held_no_delivery_close,

        note_notification_ids: task::note_notification_ids,

        record_failing_tests: repair_class::record_failing_tests,

        is_repair_hold: repeat_review::is_repair_hold,
        mismatch_brief: repeat_review::mismatch_brief,
        repair_parked: repeat_review::repair_parked,
        settle_repeated_rejections: repeat_review::settle_repeated_rejections,

        resolve_repo_root: |root, target| {
            repo_context::resolve_repo_context(root, target)
                .ok()
                .map(|repo| repo.repo_root)
        },

        check_runs_still_running: workflow::check_runs_still_running,
        check_suite_passed: workflow::check_suite_passed,

        direct_verdict: premerge_verification::direct_verdict,
        launch_factory_verifier: premerge_verification::launch_factory_verifier,
        waiting_on_exhausted_accounts: premerge_verification::waiting_on_exhausted_accounts,

        commander_reply_framing: message::commander_reply_framing,
        first_message_provenance: message::first_message_provenance,
        operator_clock_at: message::operator_clock_at,
        parse_peer_copy: message::parse_peer_copy,

        build_spawn_spec_json_with_project_config:
            factory_ops::build_spawn_spec_json_with_project_config,
        context_usage: factory_ops::context_usage,
        dedupe_authoritative_agents: factory_ops::dedupe_authoritative_agents,
        grok_context_window: factory_ops::grok_context_window,
        resolve_codex_mirror_transcript: factory_ops::resolve_codex_mirror_transcript,
        transcript_path_in_roots: |roots, clone_path, session, cli| {
            factory_ops::transcript_path_from_resolution(factory_ops::resolve_transcript_in_roots(
                roots, clone_path, session, cli,
            ))
        },
        resolve_worker_transcript_path_for_account:
            factory_ops::resolve_worker_transcript_path_for_account,

        usage_limit_episode_key: usage_limits::episode_key,
        record_usage_limit: usage_limits::record_usage_limit,

        worker_account_dir: factory_ops::worker_account_dir,
        worker_auth_failure_evidence: factory_ops::worker_auth_failure_evidence,
        worker_cli_from_agent: factory_ops::worker_cli_from_agent,
        worker_shutdown_state: factory_ops::worker_shutdown_state,
        worker_transcript_path_for_agent: factory_ops::worker_transcript_path_for_agent,
        worker_usage_limit_evidence: factory_ops::worker_usage_limit_evidence,

        agy_step: harness_observation::agy_step,
        agy_step_time: harness_observation::agy_step_time,
        claude_is_turn_end: harness_observation::claude_is_turn_end,
        claude_turn_activity_since: harness_observation::claude_turn_activity_since,
        claude_user_text: harness_observation::claude_user_text,
        codex_turn_end_kind: harness_observation::codex_turn_end_kind,
        context_limit_exceeded: harness_observation::context_limit_exceeded,
        latest_turn_observations: harness_observation::latest_turn_observations,
        observations_after_delivery: harness_observation::observations_after_delivery,
        observations_for_queued_message: harness_observation::observations_for_queued_message,
        turn_completion_after: harness_observation::turn_completion_after,

        opencode_active_tool: opencode_liveness::active_tool,
        observe_opencode: opencode_liveness::observe,

        coalesce_pending_worker_deaths: orphan_recovery::coalesce_pending_worker_deaths,
        death_incident_key: orphan_recovery::death_incident_key,
        has_coalescible_worker_deaths: orphan_recovery::has_coalescible_worker_deaths,
        inject_unstamped_worker_death: orphan_recovery::inject_unstamped_worker_death,
        list_unstamped_worker_deaths: orphan_recovery::list_unstamped_worker_deaths,
        live_session_supervisors: orphan_recovery::live_session_supervisors,
        recover_worker: orphan_recovery::recover_worker,
        recover_worker_deferring_relay: orphan_recovery::recover_worker_deferring_relay,
        relay_worker_death: orphan_recovery::relay_worker_death,

        potentially_mutating_call: service::potentially_mutating_call,

        child_progress: worker_liveness::child_progress,
        read_jsonl_tail: worker_liveness::read_jsonl_tail,
    };

    #[cfg(feature = "mcp-proxy")]
    fn load_proxy_config_for_process(
        root: &std::path::Path,
    ) -> anyhow::Result<cmcp_core::config::Config> {
        super::load_proxy_config_for_process(root)
    }

    #[cfg(feature = "mcp-proxy")]
    async fn install_proxy_policy(
        engine: &cmcp_core::ProxyEngine,
        config: &cmcp_core::config::Config,
    ) {
        super::install_proxy_policy(engine, config).await
    }
}

#[cfg(test)]
mod test_bindings {
    use super::*;
    use crate::hooks::handlers::{self, handlers_middle::factory_inbox};
    use crate::mcp::{CasCore, CasService, tools::TaskNotesRequest};
    use crate::ui::factory::daemon::runtime::test_mcp_hooks::{
        DaemonTestMcpHooks, TestApp, TestCallbacks, ToolResult,
    };
    use cas_mcp::types::{
        CoordinationRequest, FactoryRequest, TaskRequest, VerificationAddRequest,
    };
    use rmcp::handler::server::wrapper::Parameters;

    impl DaemonTestMcpHooks for TestApp {
        type Core = CasCore;
        type Service = CasService;
        type NotesRequest = TaskNotesRequest;
        type LifecycleTransition = supervisor_push::LifecycleTransition;
        type LifecyclePushResult = supervisor_push::LifecyclePushResult;
        type Observation = worker_liveness::Observation;
        type SessionInfo = crate::cli::statusline::SessionInfo;

        const CALLBACKS: TestCallbacks<Self> = TestCallbacks {
            core: |root| CasCore::with_daemon(root, None, None),
            set_agent_id: CasCore::set_agent_id_for_testing,
            service: |core| {
                CasService::new(
                    core,
                    #[cfg(feature = "mcp-proxy")]
                    None,
                )
            },
            open_agent_store: CasCore::open_agent_store,
            open_task_store: CasCore::open_task_store,
            push_task_lifecycle: CasCore::push_task_lifecycle,
            return_rejected_merged_delivery: CasCore::return_rejected_merged_delivery,
            launch_automatic_verifier: premerge_verification::launch_automatic_verifier,
            record_blocker_ask: block_hold::record_blocker_ask,
            record_supervisor_answer: block_hold::record_supervisor_answer,
            read_hold: block_hold::read,
            verification_wait_note: block_hold::verification_wait_note,
            emit_task_lifecycle_transition: supervisor_push::emit_task_lifecycle_transition,
            emit_verification_dispatch_handoff: supervisor_push::emit_verification_dispatch_handoff,
            peer_copy_text: message::peer_copy_text,
            shutdown_guards: |root, workers| {
                service::close_continuation::shutdown_guards(root, workers)
            },
            worker_observation: |state, evidence| worker_liveness::Observation { state, evidence },
            worker_context_usage: factory_ops::worker_context_usage,
            transcript_has_in_flight_tool_call:
                factory_ops::transcript_evidence::transcript_has_in_flight_tool_call,
            surface_factory_inbox: factory_inbox::surface_factory_inbox,
            record_turn_prompt_envelopes: factory_inbox::record_turn_prompt_envelopes,
            handle_user_prompt_submit: handlers::handle_user_prompt_submit,
            cleanup_orphaned_tasks: handlers::cleanup_orphaned_tasks,
            consume_provenance: crate::hooks::delivery_provenance::consume,
            reexec: crate::cli::factory::reexec::request,
            parse_claude_code_input: crate::cli::statusline::parse_claude_code_input,
            idle_hub: |session, name, root, daemon_port, now, origin, endpoint| {
                use crate::hub::*;
                use std::sync::Arc;
                let hub_root = HubRuntimePaths::default_for_user().unwrap();
                let relay_token =
                    crate::ui::factory::relay_token::mint(hub_root.root(), session).unwrap();
                let auth = AuthStore::open(hub_root.root(), "idle-hub").unwrap();
                let scopes = [Scope::PaneRead, Scope::PaneInput, Scope::MessageSend];
                let invite = auth
                    .mint_pairing(origin, scopes.iter().cloned().collect(), now)
                    .unwrap();
                let credential = auth
                    .exchange_pairing(
                        PairingExchange::test_fixture(
                            invite.token,
                            "idle-hub",
                            origin,
                            scopes.into_iter().collect(),
                        ),
                        now,
                    )
                    .unwrap();
                let mut context = AuthContext::test_fixture(
                    &credential.device_id,
                    origin,
                    credential.scopes.clone(),
                );
                context.credential_id = credential.credential_id.clone();
                auth.acquire_lease(&context, session, now).unwrap();
                let ticket = auth
                    .issue_ws_ticket(&context, session, endpoint, now)
                    .unwrap();
                let mut projected = fixture_session(session);
                projected.supervisor = name.to_owned();
                projected.project_dir = Some(root.to_string_lossy().into_owned());
                projected.ws_port = Some(daemon_port);
                let events = MachineEventBus::new(16);
                let app = router(
                    HubState::new(
                        SessionCatalog::new(RecordingReadModel::with_sessions(vec![projected])),
                        Arc::new(PreAuthAuthorizer),
                        MachineIdentity {
                            id: "idle-hub".into(),
                        },
                        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
                        events,
                    )
                    .with_auth(auth)
                    .with_effective_origin(origin),
                );
                (relay_token, ticket.ticket, app)
            },
        };

        async fn coordination(
            service: &CasService,
            request: Parameters<CoordinationRequest>,
        ) -> ToolResult {
            service.coordination(request).await
        }
        async fn task(service: &CasService, request: Parameters<TaskRequest>) -> ToolResult {
            service.task(request).await
        }
        async fn factory_request(
            service: &CasService,
            request: Parameters<FactoryRequest>,
        ) -> ToolResult {
            service.factory_request(request).await
        }
        async fn task_notes(core: &CasCore, request: Parameters<TaskNotesRequest>) -> ToolResult {
            core.cas_task_notes(request).await
        }
        async fn verification_add(
            core: &CasCore,
            request: Parameters<VerificationAddRequest>,
        ) -> ToolResult {
            core.cas_verification_add(request).await
        }
    }
}
