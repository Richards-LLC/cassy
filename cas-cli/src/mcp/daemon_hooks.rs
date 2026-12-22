//! Bind the factory daemon's callbacks to the application services.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so the daemon never runs without it.
use std::path::{Path, PathBuf};

use cas_mux::SupervisorCli;
use cas_store::{
    AgentStore, PromptQueueStore, QueuedPrompt, RequestChangesOutcome, SupervisorQueueStore,
    TaskStore,
};
use cas_types::{
    Agent, Task, TaskCloseRefusal, TaskType, Verification, VerificationDispatch, VerificationType,
    WorkTarget,
};
use chrono::{DateTime, Utc};
use serde_json::Value;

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
use crate::prompt_revalidation::WorkerExitCause;
use crate::ui::factory::daemon::mcp_hooks::{self as hooks, DaemonMcpHooks};

struct McpHost;

static HOST: McpHost = McpHost;

/// Install the application as the daemon's MCP host. Loading the library
/// already did.
pub(crate) fn ensure_daemon_mcp_host_installed() {
    hooks::install(&HOST);
    #[cfg(test)]
    test_bindings::install();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_daemon_mcp_host_installed();
    }
}

fn context_usage_dto(usage: factory_ops::ContextUsage) -> hooks::ContextUsage {
    hooks::ContextUsage {
        input_tokens: usage.input_tokens,
        model_context_window: usage.model_context_window,
    }
}

fn observations_dto(
    observations: harness_observation::HarnessObservations,
) -> hooks::HarnessObservations {
    let artifact = |observation: harness_observation::ArtifactObservation| {
        hooks::ArtifactObservation {
            at: observation.at,
            evidence: observation.evidence,
        }
    };
    hooks::HarnessObservations {
        wake: observations.wake.map(artifact),
        reaction: observations.reaction.map(artifact),
        completion: observations.completion.map(artifact),
    }
}

fn summary_dto(summary: orphan_recovery::OrphanRecoverySummary) -> hooks::OrphanRecoverySummary {
    hooks::OrphanRecoverySummary {
        recovered_task_ids: summary.recovered_task_ids,
        held_task_ids: summary.held_task_ids,
    }
}

fn unstamped_death_dto(death: orphan_recovery::UnstampedWorkerDeath) -> hooks::UnstampedWorkerDeath {
    hooks::UnstampedWorkerDeath {
        supervisor: death.supervisor,
        notification_id: death.notification_id,
        incident: death.incident,
        payload: death.payload,
    }
}

impl DaemonMcpHooks for McpHost {
    fn expired_dispatch_escalation_window_hours(&self) -> i64 {
        supervisor_push::EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS
    }

    fn lifecycle_source_prefix(&self) -> &'static str {
        supervisor_push::LIFECYCLE_SOURCE_PREFIX
    }

    fn lifecycle_wake_source_prefix(&self) -> &'static str {
        supervisor_push::LIFECYCLE_WAKE_SOURCE_PREFIX
    }

    fn verifier_factory_store_budget(&self) -> std::time::Duration {
        premerge_verification::VERIFIER_FACTORY_STORE_BUDGET
    }

    fn spawn_boot_verification_window_secs(&self) -> i64 {
        factory_ops::SPAWN_BOOT_VERIFICATION_WINDOW_SECS
    }

    fn worker_death_coalesce_scan_limit(&self) -> usize {
        orphan_recovery::WORKER_DEATH_COALESCE_SCAN_LIMIT
    }

    #[cfg(feature = "mcp-proxy")]
    fn load_proxy_config_for_process(
        &self,
        root: &Path,
    ) -> anyhow::Result<cmcp_core::config::Config> {
        super::load_proxy_config_for_process(root)
    }

    #[cfg(feature = "mcp-proxy")]
    fn install_proxy_policy<'a>(
        &'a self,
        engine: &'a cmcp_core::ProxyEngine,
        config: &'a cmcp_core::config::Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(super::install_proxy_policy(engine, config))
    }

    fn supervisor_prefix(&self) -> &'static str {
        guidance::supervisor_prefix()
    }

    fn answered_blocker_alert(&self, root: &Path, row: &QueuedPrompt) -> bool {
        block_hold::answered_blocker_alert(root, row)
    }

    fn current_hold_reason(&self, store: &dyn TaskStore, id: &str, who: &str) -> Option<String> {
        block_hold::current_hold_reason(store, id, who)
    }

    fn reason_is_operator_owned(&self, reason: &str) -> bool {
        block_hold::reason_is_operator_owned(reason)
    }

    fn current_close_refusal(
        &self,
        store: &dyn TaskStore,
        task: &Task,
    ) -> anyhow::Result<Option<TaskCloseRefusal>> {
        close_refusal::current(store, task)
    }

    fn close_refusal_key(&self, refusal: &TaskCloseRefusal) -> String {
        close_refusal::key(refusal)
    }

    fn close_cycle_verdict(
        &self,
        root: &Path,
        dispatch: Option<&VerificationDispatch>,
        verification: Option<&Verification>,
    ) -> cas_store::Result<Option<Verification>> {
        close_ops::close_cycle_verdict(root, dispatch, verification)
    }

    fn required_verification_type(&self, task_type: TaskType) -> VerificationType {
        close_ops::required_verification_type(task_type)
    }

    fn drain_lifecycle_outbox_with_agents(
        &self,
        supervisor_queue: &dyn SupervisorQueueStore,
        prompt_queue: &dyn PromptQueueStore,
        agents: &dyn AgentStore,
        limit: usize,
    ) -> Result<hooks::LifecycleOutboxDrainReport, String> {
        supervisor_push::drain_lifecycle_outbox_with_agents(
            supervisor_queue,
            prompt_queue,
            agents,
            limit,
        )
        .map(|report| hooks::LifecycleOutboxDrainReport {
            attempted: report.attempted,
            recovered: report.recovered,
            already_complete: report.already_complete,
            failed: report.failed,
            errors: report.errors,
        })
    }

    fn is_lifecycle_wake_source(&self, source: &str) -> bool {
        supervisor_push::is_lifecycle_wake_source(source)
    }

    fn reconcile_blocked_task_alert(
        &self,
        root: &Path,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        supervisor_push::reconcile_blocked_task_alert(root, task_id, now)
    }

    fn relaunch_dead_task_owner(&self, root: &Path, task: &Task) -> Result<bool, String> {
        supervisor_push::relaunch_dead_task_owner(root, task)
    }

    fn resolve_notice_recipient(
        &self,
        agents: &dyn AgentStore,
        session: Option<&str>,
    ) -> crate::supervisor_notices::Recipient {
        supervisor_push::resolve_notice_recipient(agents, session)
    }

    fn resolve_owning_supervisor(
        &self,
        agents: &dyn AgentStore,
        session: Option<&str>,
    ) -> Option<hooks::OwningSupervisor> {
        supervisor_push::resolve_owning_supervisor(agents, session).map(|supervisor| {
            hooks::OwningSupervisor {
                agent_id: supervisor.agent_id,
                name: supervisor.name,
            }
        })
    }

    fn route_held_no_delivery_close(&self, root: &Path, task_id: &str) -> anyhow::Result<bool> {
        supervisor_push::route_held_no_delivery_close(root, task_id)
    }

    fn note_notification_ids(&self, notes: &str) -> Vec<i64> {
        task::note_notification_ids(notes)
    }

    fn record_failing_tests(&self, root: &Path, task_id: &str, tests: &[String]) {
        repair_class::record_failing_tests(root, task_id, tests)
    }

    fn is_repair_hold(&self, error: &rmcp::ErrorData) -> bool {
        repeat_review::is_repair_hold(error)
    }

    fn mismatch_brief(&self, detail: &str) -> String {
        repeat_review::mismatch_brief(detail)
    }

    fn repair_parked_delivery(
        &self,
        root: &Path,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(RequestChangesOutcome, String), rmcp::ErrorData> {
        repeat_review::repair_parked(root, task_id, actor, reason)
    }

    fn settle_repeated_rejections(&self, root: &Path, now: DateTime<Utc>) -> anyhow::Result<()> {
        repeat_review::settle_repeated_rejections(root, now)
    }

    fn resolve_repo_root(&self, root: &Path, target: &WorkTarget) -> Option<PathBuf> {
        repo_context::resolve_repo_context(root, target)
            .ok()
            .map(|repo| repo.repo_root)
    }

    fn check_runs_still_running(&self, runs: &[Value]) -> bool {
        workflow::check_runs_still_running(runs)
    }

    fn direct_verdict(&self, dispatch: &VerificationDispatch) -> String {
        premerge_verification::direct_verdict(dispatch)
    }

    fn launch_factory_verifier(
        &self,
        root: &Path,
        task_id: &str,
        dispatch_id: &str,
    ) -> Result<Option<std::thread::JoinHandle<()>>, String> {
        premerge_verification::launch_factory_verifier(root, task_id, dispatch_id)
    }

    fn record_ended_reviews(
        &self,
        root: &Path,
        session: &str,
    ) -> Result<Vec<std::thread::JoinHandle<()>>, String> {
        premerge_verification::record_ended_reviews(root, session)
    }

    fn waiting_on_exhausted_accounts(&self, verification: &Verification) -> bool {
        premerge_verification::waiting_on_exhausted_accounts(verification)
    }

    fn commander_reply_framing(&self, root: Option<&Path>, row: &QueuedPrompt) -> Option<String> {
        message::commander_reply_framing(root, row)
    }

    fn first_message_provenance(&self, row: &QueuedPrompt) -> String {
        message::first_message_provenance(row)
    }

    fn operator_clock_at(&self, at: DateTime<Utc>) -> String {
        message::operator_clock_at(at)
    }

    fn parse_peer_copy<'a>(&self, text: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
        message::parse_peer_copy(text)
    }

    fn build_spawn_spec_json_with_project_config(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
        harness: Option<&str>,
        project_dir: Option<PathBuf>,
    ) -> Result<String, String> {
        factory_ops::build_spawn_spec_json_with_project_config(model, effort, harness, project_dir)
    }

    fn context_usage(&self, value: &Value, cli: SupervisorCli) -> Option<hooks::ContextUsage> {
        factory_ops::context_usage(value, cli).map(context_usage_dto)
    }

    fn dedupe_authoritative_agents(&self, agents: Vec<Agent>) -> (Vec<Agent>, usize) {
        factory_ops::dedupe_authoritative_agents(agents)
    }

    fn grok_context_window(&self, home: &Path) -> Option<u64> {
        factory_ops::grok_context_window(home)
    }

    fn resolve_codex_mirror_transcript(
        &self,
        clone_path: Option<&str>,
        session: Option<&str>,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        factory_ops::resolve_codex_mirror_transcript(clone_path, session, exists)
    }

    fn transcript_path_in_roots(
        &self,
        roots: &[PathBuf],
        clone_path: Option<&str>,
        session: &str,
        cli: SupervisorCli,
    ) -> Option<PathBuf> {
        factory_ops::transcript_path_from_resolution(factory_ops::resolve_transcript_in_roots(
            roots, clone_path, session, cli,
        ))
    }

    fn resolve_worker_transcript_path_for_account(
        &self,
        clone_path: Option<&str>,
        session: &str,
        cli: SupervisorCli,
        account_dir: Option<&str>,
    ) -> Option<PathBuf> {
        factory_ops::resolve_worker_transcript_path_for_account(
            clone_path,
            session,
            cli,
            account_dir,
        )
    }

    fn usage_limit_episode_key(&self, worker: &str, cli: &str, evidence: &str) -> String {
        usage_limits::episode_key(worker, cli, evidence)
    }

    fn record_usage_limit(
        &self,
        root: &Path,
        worker: &str,
        evidence: &str,
    ) -> anyhow::Result<String> {
        usage_limits::record_usage_limit(root, worker, evidence)
    }

    fn worker_account_dir(&self, agent: &Agent) -> Option<String> {
        factory_ops::worker_account_dir(agent)
    }

    fn worker_auth_failure_evidence(
        &self,
        root: &Path,
        agent: &Agent,
    ) -> crate::factory_auth_health::AuthFailureEvidence {
        factory_ops::worker_auth_failure_evidence(root, agent)
    }

    fn worker_cli_from_agent(&self, agent: &Agent) -> SupervisorCli {
        factory_ops::worker_cli_from_agent(agent)
    }

    fn worker_shutdown_state(&self, root: &Path, agent: &Agent) -> String {
        factory_ops::worker_shutdown_state(root, agent)
    }

    fn worker_transcript_path_for_agent(&self, root: &Path, agent: &Agent) -> Option<PathBuf> {
        factory_ops::worker_transcript_path_for_agent(root, agent)
    }

    fn worker_usage_limit_evidence(&self, root: &Path, agent: &Agent) -> hooks::UsageLimitEvidence {
        match factory_ops::worker_usage_limit_evidence(root, agent) {
            factory_ops::UsageLimitEvidence::Limited { first_evidence } => {
                hooks::UsageLimitEvidence::Limited { first_evidence }
            }
            factory_ops::UsageLimitEvidence::Recovered => hooks::UsageLimitEvidence::Recovered,
            factory_ops::UsageLimitEvidence::Unavailable => hooks::UsageLimitEvidence::Unavailable,
        }
    }

    fn agy_step(&self, value: &Value) -> hooks::AgyStep {
        match harness_observation::agy_step(value) {
            harness_observation::AgyStep::TurnStart => hooks::AgyStep::TurnStart,
            harness_observation::AgyStep::ToolCalls(calls) => hooks::AgyStep::ToolCalls(calls),
            harness_observation::AgyStep::ToolResult => hooks::AgyStep::ToolResult,
            harness_observation::AgyStep::TurnEnd => hooks::AgyStep::TurnEnd,
            harness_observation::AgyStep::Other => hooks::AgyStep::Other,
        }
    }

    fn agy_step_time(&self, value: &Value) -> Option<DateTime<Utc>> {
        harness_observation::agy_step_time(value)
    }

    fn claude_is_turn_end(&self, value: &Value) -> bool {
        harness_observation::claude_is_turn_end(value)
    }

    fn claude_turn_activity_since(&self, path: &Path, since: DateTime<Utc>) -> bool {
        harness_observation::claude_turn_activity_since(path, since)
    }

    fn claude_user_text<'a>(&self, value: &'a Value) -> Option<&'a str> {
        harness_observation::claude_user_text(value)
    }

    fn codex_turn_end_kind<'a>(&self, value: &'a Value) -> Option<&'a str> {
        harness_observation::codex_turn_end_kind(value)
    }

    fn context_limit_exceeded(&self, value: &Value, cli: SupervisorCli) -> bool {
        harness_observation::context_limit_exceeded(value, cli)
    }

    fn latest_turn_observations(
        &self,
        path: &Path,
        cli: SupervisorCli,
    ) -> hooks::HarnessObservations {
        observations_dto(harness_observation::latest_turn_observations(path, cli))
    }

    fn observations_after_delivery(
        &self,
        path: &Path,
        cli: SupervisorCli,
        delivered_at: DateTime<Utc>,
        prompt: &str,
    ) -> hooks::HarnessObservations {
        observations_dto(harness_observation::observations_after_delivery(
            path,
            cli,
            delivered_at,
            prompt,
        ))
    }

    fn observations_for_queued_message(
        &self,
        path: &Path,
        cli: SupervisorCli,
        delivered_at: DateTime<Utc>,
        message_id: i64,
        prompt: &str,
    ) -> hooks::HarnessObservations {
        observations_dto(harness_observation::observations_for_queued_message(
            path,
            cli,
            delivered_at,
            message_id,
            prompt,
        ))
    }

    fn turn_completion_after(
        &self,
        path: &Path,
        cli: SupervisorCli,
        after: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        harness_observation::turn_completion_after(path, cli, after)
    }

    fn opencode_active_tool(&self, observation: &hooks::OpenCodeObservation) -> bool {
        opencode_liveness::active_tool(&opencode_liveness::OpenCodeObservation {
            state: observation.state.clone(),
            verdict: observation.verdict.clone(),
        })
    }

    fn observe_opencode(
        &self,
        root: &Path,
        session: &str,
        now_ms: u64,
        process_alive: bool,
    ) -> Option<hooks::OpenCodeObservation> {
        opencode_liveness::observe(root, session, now_ms, process_alive).map(|observation| {
            hooks::OpenCodeObservation {
                state: observation.state,
                verdict: observation.verdict,
            }
        })
    }

    fn coalesce_pending_worker_deaths(
        &self,
        prompt_queue: &dyn PromptQueueStore,
        supervisor_queue: Option<&dyn SupervisorQueueStore>,
        rows: &[QueuedPrompt],
    ) -> Result<hooks::WorkerDeathCoalesceReport, cas_store::StoreError> {
        orphan_recovery::coalesce_pending_worker_deaths(prompt_queue, supervisor_queue, rows).map(
            |report| hooks::WorkerDeathCoalesceReport {
                families: report.families,
                duplicates: report.duplicates,
            },
        )
    }

    fn death_incident_key(&self, agent: &Agent) -> String {
        orphan_recovery::death_incident_key(agent)
    }

    fn has_coalescible_worker_deaths(&self, rows: &[QueuedPrompt]) -> bool {
        orphan_recovery::has_coalescible_worker_deaths(rows)
    }

    fn inject_unstamped_worker_death(&self, root: &Path, death: &hooks::UnstampedWorkerDeath) -> bool {
        orphan_recovery::inject_unstamped_worker_death(
            root,
            &orphan_recovery::UnstampedWorkerDeath {
                supervisor: death.supervisor.clone(),
                notification_id: death.notification_id,
                incident: death.incident.clone(),
                payload: death.payload.clone(),
            },
        )
    }

    fn list_unstamped_worker_deaths(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        session: &str,
        now: DateTime<Utc>,
        max_age: chrono::Duration,
    ) -> Vec<hooks::UnstampedWorkerDeath> {
        orphan_recovery::list_unstamped_worker_deaths(root, agents, session, now, max_age)
            .into_iter()
            .map(unstamped_death_dto)
            .collect()
    }

    fn live_session_supervisors(&self, agents: &dyn AgentStore, session: &str) -> Vec<String> {
        orphan_recovery::live_session_supervisors(agents, session)
    }

    fn recover_worker(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        task_ids: &[String],
        reason: &str,
        exit: Option<&WorkerExitCause>,
        relay: hooks::DeathRelay,
    ) -> hooks::OrphanRecoverySummary {
        let relay = match relay {
            hooks::DeathRelay::Alarm => orphan_recovery::DeathRelay::Alarm,
            hooks::DeathRelay::Requested => orphan_recovery::DeathRelay::Requested,
            hooks::DeathRelay::Deferred => orphan_recovery::DeathRelay::Deferred,
        };
        summary_dto(orphan_recovery::recover_worker(
            root, agents, agent, task_ids, reason, exit, relay,
        ))
    }

    fn recover_worker_deferring_relay(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        task_ids: &[String],
        reason: &str,
        exit: Option<&WorkerExitCause>,
    ) -> Option<hooks::OrphanRecoverySummary> {
        orphan_recovery::recover_worker_deferring_relay(root, agents, agent, task_ids, reason, exit)
            .map(summary_dto)
    }

    fn relay_worker_death(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        summary: &hooks::OrphanRecoverySummary,
        reason: &str,
        exit: Option<&WorkerExitCause>,
    ) {
        let summary = orphan_recovery::OrphanRecoverySummary {
            recovered_task_ids: summary.recovered_task_ids.clone(),
            held_task_ids: summary.held_task_ids.clone(),
        };
        orphan_recovery::relay_worker_death(root, agents, agent, &summary, reason, exit)
    }

    fn potentially_mutating_call(&self, tool: &str, action: &str) -> bool {
        service::potentially_mutating_call(tool, action)
    }

    fn child_progress(&self, agent: &Agent, since: DateTime<Utc>) -> Option<DateTime<Utc>> {
        worker_liveness::child_progress(agent, since)
    }

    fn read_jsonl_tail(&self, path: &Path, max_bytes: u64) -> Option<(u64, String)> {
        worker_liveness::read_jsonl_tail(path, max_bytes)
    }
}

#[cfg(test)]
mod test_bindings {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use cas_core::hooks::types::{HookInput, HookOutput, MachinePromptProvenance};
    use cas_mcp::types::{
        CoordinationRequest, FactoryRequest, TaskRequest, VerificationAddRequest,
    };
    use cas_store::{AgentStore, PromptQueueStore, QueuedPrompt, SupervisorQueueStore, TaskStore};
    use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, Verification, VerificationDispatch};
    use chrono::{DateTime, Utc};
    use rmcp::handler::server::wrapper::Parameters;

    use crate::hooks::handlers::{self, handlers_middle::factory_inbox};
    use crate::mcp::tools::core::task::{block_hold, lifecycle::supervisor_push};
    use crate::mcp::tools::core::workflow::premerge_verification;
    use crate::mcp::tools::service::{self, agent_search_system::message, factory_ops};
    use crate::mcp::{CasCore, CasService};
    use crate::ui::factory::daemon::mcp_hooks::ContextUsage;
    use crate::ui::factory::daemon::reexec::ReexecReceipt;
    use crate::ui::factory::daemon::runtime::test_mcp_hooks::{
        self, ClaudeCodeInput, DaemonTestMcpHooks, LifecyclePushResult, LifecycleTransition,
        TestCore, TestService, ToolFuture,
    };

    struct TestHost;

    static HOST: TestHost = TestHost;

    pub(super) fn install() {
        test_mcp_hooks::install(&HOST);
    }

    fn transition(kind: LifecycleTransition) -> supervisor_push::LifecycleTransition {
        match kind {
            LifecycleTransition::Blocked => supervisor_push::LifecycleTransition::Blocked,
            LifecycleTransition::CloseRejected => {
                supervisor_push::LifecycleTransition::CloseRejected
            }
            LifecycleTransition::AwaitingMerge => {
                supervisor_push::LifecycleTransition::AwaitingMerge
            }
            LifecycleTransition::Closed => supervisor_push::LifecycleTransition::Closed,
        }
    }

    fn push_result(result: supervisor_push::LifecyclePushResult) -> LifecyclePushResult {
        use supervisor_push::LifecyclePushResult as Pushed;
        match result {
            Pushed::Enqueued { notification_id } => {
                LifecyclePushResult::Enqueued { notification_id }
            }
            Pushed::Recovered { notification_id } => {
                LifecyclePushResult::Recovered { notification_id }
            }
            Pushed::AlreadyComplete { notification_id } => {
                LifecyclePushResult::AlreadyComplete { notification_id }
            }
            Pushed::Superseded => LifecyclePushResult::Superseded,
            Pushed::NoSupervisor => LifecyclePushResult::NoSupervisor,
        }
    }

    impl DaemonTestMcpHooks for TestHost {
        fn core(&self, root: PathBuf) -> Box<dyn TestCore> {
            Box::new(Core(CasCore::with_daemon(root, None, None)))
        }

        fn record_blocker_ask(
            &self,
            root: &Path,
            worker: &Agent,
            task_id: &str,
            question: &str,
        ) -> Result<(), String> {
            block_hold::record_blocker_ask(root, worker, task_id, question)
        }

        fn record_supervisor_answer(
            &self,
            root: &Path,
            supervisor: &Agent,
            worker: &Agent,
            task_id: Option<&str>,
            message_id: i64,
        ) -> Result<(), String> {
            block_hold::record_supervisor_answer(root, supervisor, worker, task_id, message_id)
        }

        fn read_hold(
            &self,
            store: &dyn TaskStore,
            id: &str,
        ) -> Result<Option<TaskBlockedHold>, String> {
            block_hold::read(store, id)
        }

        fn verification_wait_note(&self, dispatch_id: &str) -> String {
            block_hold::verification_wait_note(dispatch_id)
        }

        fn emit_task_lifecycle_transition(
            &self,
            outbox: &dyn SupervisorQueueStore,
            prompts: Option<&dyn PromptQueueStore>,
            agents: &dyn AgentStore,
            task_id: &str,
            title: &str,
            old_status: TaskStatus,
            new_status: TaskStatus,
            actor: &str,
            reason: Option<&str>,
            kind: LifecycleTransition,
            occurrence: &str,
        ) -> Result<LifecyclePushResult, String> {
            supervisor_push::emit_task_lifecycle_transition(
                outbox,
                prompts,
                agents,
                task_id,
                title,
                old_status,
                new_status,
                actor,
                reason,
                transition(kind),
                occurrence,
            )
            .map(push_result)
        }

        fn emit_verification_dispatch_handoff(
            &self,
            root: &Path,
            prompts: &dyn PromptQueueStore,
            dispatch_id: &str,
            task_id: &str,
            owner_agent_id: &str,
            deadline: DateTime<Utc>,
            worker: &str,
            close_reason: Option<&str>,
            bound_head: Option<&str>,
            approved_verdict_id: Option<&str>,
        ) -> Result<(), String> {
            supervisor_push::emit_verification_dispatch_handoff(
                root,
                prompts,
                dispatch_id,
                task_id,
                owner_agent_id,
                deadline,
                worker,
                close_reason,
                bound_head,
                approved_verdict_id,
            )
        }

        fn peer_copy_text(&self, sender: &str, recipient: &str, text: &str) -> String {
            message::peer_copy_text(sender, recipient, text)
        }

        fn shutdown_guards(
            &self,
            root: &Path,
            workers: [&str; 1],
        ) -> Result<Vec<std::fs::File>, String> {
            service::close_continuation::shutdown_guards(root, workers)
        }

        fn worker_context_usage(
            &self,
            root: &Path,
            agent: &Agent,
            transcript: &Path,
        ) -> Option<ContextUsage> {
            factory_ops::worker_context_usage(root, agent, transcript).map(super::context_usage_dto)
        }

        fn transcript_has_in_flight_tool_call(
            &self,
            path: &Path,
            cli: cas_mux::SupervisorCli,
        ) -> bool {
            factory_ops::transcript_evidence::transcript_has_in_flight_tool_call(path, cli)
        }

        fn surface_factory_inbox(&self, root: Option<&Path>, input: &HookInput) -> Option<String> {
            factory_inbox::surface_factory_inbox(root, input)
        }

        fn record_turn_prompt_envelopes(
            &self,
            root: &Path,
            input: &HookInput,
            prompt: &str,
        ) -> Vec<QueuedPrompt> {
            factory_inbox::record_turn_prompt_envelopes(root, input, prompt)
        }

        fn handle_user_prompt_submit(
            &self,
            input: &HookInput,
            root: Option<&Path>,
        ) -> Result<HookOutput, cas_runtime::error::MemError> {
            handlers::handle_user_prompt_submit(input, root)
        }

        fn cleanup_orphaned_tasks(&self, root: &Path) -> usize {
            handlers::cleanup_orphaned_tasks(root)
        }

        fn consume_provenance(
            &self,
            root: &Path,
            recipient: &str,
            payload: &str,
        ) -> Option<MachinePromptProvenance> {
            crate::hooks::delivery_provenance::consume(root, recipient, payload)
        }

        fn reexec(&self, session: &str, binary: &Path) -> anyhow::Result<ReexecReceipt> {
            crate::cli::factory::reexec::request(session, binary)
        }

        fn parse_claude_code_input(&self, input: &str) -> Option<ClaudeCodeInput> {
            crate::cli::statusline::parse_claude_code_input(input).map(|info| ClaudeCodeInput {
                session_id: info.session_id,
                context_window_size: info.context_window_size,
            })
        }

        fn idle_hub(
            &self,
            session: &str,
            name: &str,
            root: &Path,
            daemon_port: u16,
            now: DateTime<Utc>,
            origin: &str,
            endpoint: &str,
        ) -> (String, String, axum::Router) {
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
        }
    }

    /// The core answers notes and verification directly; services are built
    /// from clones of it, as the tests built them before.
    struct Core(CasCore);

    impl TestCore for Core {
        fn set_agent_id(&self, agent: String) {
            self.0.set_agent_id_for_testing(agent);
        }

        fn service(&self) -> Box<dyn TestService> {
            Box::new(Service(CasService::new(
                self.0.clone(),
                #[cfg(feature = "mcp-proxy")]
                None,
            )))
        }

        fn open_agent_store(&self) -> Result<Arc<dyn AgentStore>, rmcp::ErrorData> {
            self.0.open_agent_store()
        }

        fn open_task_store(&self) -> Result<Arc<dyn TaskStore>, rmcp::ErrorData> {
            self.0.open_task_store()
        }

        fn push_task_lifecycle(
            &self,
            task_id: &str,
            title: &str,
            old_status: TaskStatus,
            new_status: TaskStatus,
            actor: &str,
            reason: Option<&str>,
            kind: LifecycleTransition,
            occurrence: &str,
        ) -> Result<LifecyclePushResult, String> {
            self.0
                .push_task_lifecycle(
                    task_id,
                    title,
                    old_status,
                    new_status,
                    actor,
                    reason,
                    transition(kind),
                    occurrence,
                )
                .map(push_result)
        }

        fn return_rejected_merged_delivery(&self, task_id: &str, verdict: &Verification) -> String {
            self.0.return_rejected_merged_delivery(task_id, verdict)
        }

        fn launch_automatic_verifier(
            &self,
            task: &Task,
            dispatch: &VerificationDispatch,
        ) -> Result<Option<std::thread::JoinHandle<()>>, String> {
            premerge_verification::launch_automatic_verifier(&self.0, task, dispatch)
        }

        fn task_notes(&self, request: serde_json::Value) -> ToolFuture<'_> {
            Box::pin(self.0.cas_task_notes(Parameters(serde_json::from_value(request).unwrap())))
        }

        fn verification_add(&self, request: Parameters<VerificationAddRequest>) -> ToolFuture<'_> {
            Box::pin(self.0.cas_verification_add(request))
        }
    }

    struct Service(CasService);

    impl TestService for Service {
        fn coordination(&self, request: Parameters<CoordinationRequest>) -> ToolFuture<'_> {
            Box::pin(self.0.coordination(request))
        }

        fn task(&self, request: Parameters<TaskRequest>) -> ToolFuture<'_> {
            Box::pin(self.0.task(request))
        }

        fn factory_request(&self, request: Parameters<FactoryRequest>) -> ToolFuture<'_> {
            Box::pin(self.0.factory_request(request))
        }
    }
}
