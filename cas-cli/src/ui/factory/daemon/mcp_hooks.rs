//! Operations supplied by the application to the daemon and its background jobs.
//! Associated types keep the same evidence records across the callback boundary.
use std::path::{Path, PathBuf};
use std::time::Duration;

use cas_mux::SupervisorCli;
use cas_store::{
    AgentStore, PromptQueueStore, RequestChangesOutcome, SupervisorQueueStore, TaskStore,
};
use cas_types::{
    Agent, Task, TaskCloseRefusal, TaskType, Verification, VerificationDispatch, VerificationType,
    WorkTarget,
};
use chrono::{DateTime, Utc};
use serde_json::Value;

pub(crate) struct Application;

pub(crate) trait DaemonMcpHooks: Sized {
    type AgyStep;
    type ContextUsage;
    type DeathRelay;
    type HarnessObservations;
    type LifecycleOutboxDrainReport;
    type Liveness;
    type OpenCodeObservation;
    type OrphanRecoverySummary;
    type OwningSupervisor;
    type RepairError;
    type UnstampedWorkerDeath;
    type UsageLimitEvidence;
    type WorkerDeathCoalesceReport;

    const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64;
    const LIFECYCLE_SOURCE_PREFIX: &'static str;
    const LIFECYCLE_WAKE_SOURCE_PREFIX: &'static str;
    const VERIFIER_FACTORY_STORE_BUDGET: Duration;
    const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64;
    const WORKER_DEATH_COALESCE_SCAN_LIMIT: usize;

    const CALLBACKS: Callbacks<Self>;

    #[cfg(feature = "mcp-proxy")]
    fn load_proxy_config_for_process(root: &Path) -> anyhow::Result<cmcp_core::config::Config>;

    #[cfg(feature = "mcp-proxy")]
    async fn install_proxy_policy(
        engine: &cmcp_core::ProxyEngine,
        config: &cmcp_core::config::Config,
    );
}

pub(super) const MCP: Callbacks<Application> = Application::CALLBACKS;
pub(super) type AgyStep = <Application as DaemonMcpHooks>::AgyStep;
pub(super) type ContextUsage = <Application as DaemonMcpHooks>::ContextUsage;
pub(super) type DeathRelay = <Application as DaemonMcpHooks>::DeathRelay;
pub(super) type HarnessObservations = <Application as DaemonMcpHooks>::HarnessObservations;
pub(super) type Liveness = <Application as DaemonMcpHooks>::Liveness;
pub(super) type OrphanRecoverySummary = <Application as DaemonMcpHooks>::OrphanRecoverySummary;
pub(super) type UnstampedWorkerDeath = <Application as DaemonMcpHooks>::UnstampedWorkerDeath;
pub(super) type UsageLimitEvidence = <Application as DaemonMcpHooks>::UsageLimitEvidence;

pub(super) const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64 =
    Application::EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS;
pub(super) const LIFECYCLE_SOURCE_PREFIX: &str = Application::LIFECYCLE_SOURCE_PREFIX;
pub(super) const LIFECYCLE_WAKE_SOURCE_PREFIX: &str = Application::LIFECYCLE_WAKE_SOURCE_PREFIX;
pub(super) const VERIFIER_FACTORY_STORE_BUDGET: Duration =
    Application::VERIFIER_FACTORY_STORE_BUDGET;
pub(super) const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64 =
    Application::SPAWN_BOOT_VERIFICATION_WINDOW_SECS;
pub(super) const WORKER_DEATH_COALESCE_SCAN_LIMIT: usize =
    Application::WORKER_DEATH_COALESCE_SCAN_LIMIT;

pub(crate) struct Callbacks<H: DaemonMcpHooks> {
    pub supervisor_prefix: fn() -> &'static str,

    pub answered_blocker_alert: fn(&Path, &cas_store::QueuedPrompt) -> bool,
    pub current_hold_reason: fn(&dyn TaskStore, &str, &str) -> Option<String>,
    pub reason_is_operator_owned: fn(&str) -> bool,

    pub current_close_refusal:
        fn(&dyn TaskStore, &Task) -> anyhow::Result<Option<TaskCloseRefusal>>,
    pub close_refusal_key: fn(&TaskCloseRefusal) -> String,

    pub close_cycle_verdict: fn(
        &Path,
        Option<&VerificationDispatch>,
        Option<&Verification>,
    ) -> cas_store::Result<Option<Verification>>,
    pub required_verification_type: fn(TaskType) -> VerificationType,

    pub drain_lifecycle_outbox_with_agents: fn(
        &dyn SupervisorQueueStore,
        &dyn PromptQueueStore,
        &dyn AgentStore,
        usize,
    )
        -> Result<H::LifecycleOutboxDrainReport, String>,
    pub is_lifecycle_wake_source: fn(&str) -> bool,
    pub reconcile_blocked_task_alert: fn(&Path, &str, DateTime<Utc>) -> Result<(), String>,
    pub relaunch_dead_task_owner: fn(&Path, &Task) -> Result<bool, String>,
    pub resolve_notice_recipient:
        fn(&dyn AgentStore, Option<&str>) -> crate::supervisor_notices::Recipient,
    pub resolve_owning_supervisor: fn(&dyn AgentStore, Option<&str>) -> Option<H::OwningSupervisor>,
    pub route_held_no_delivery_close: fn(&Path, &str) -> anyhow::Result<bool>,

    pub note_notification_ids: fn(&str) -> Vec<i64>,

    pub record_failing_tests: fn(&Path, &str, &[String]),

    pub is_repair_hold: fn(&H::RepairError) -> bool,
    pub mismatch_brief: fn(&str) -> String,
    pub repair_parked:
        fn(&Path, &str, &str, &str) -> Result<(RequestChangesOutcome, String), H::RepairError>,
    pub settle_repeated_rejections: fn(&Path, DateTime<Utc>) -> anyhow::Result<()>,

    pub resolve_repo_root: fn(&Path, &WorkTarget) -> Option<PathBuf>,

    pub check_runs_still_running: fn(&[Value]) -> bool,
    pub check_suite_passed: fn(&[Value]) -> bool,

    pub direct_verdict: fn(&VerificationDispatch) -> String,
    pub launch_factory_verifier:
        fn(&Path, &str, &str) -> Result<Option<std::thread::JoinHandle<()>>, String>,
    pub waiting_on_exhausted_accounts: fn(&Verification) -> bool,

    pub commander_reply_framing: fn(&cas_store::QueuedPrompt) -> Option<String>,
    pub first_message_provenance: fn(&cas_store::QueuedPrompt) -> String,
    pub operator_clock_at: fn(DateTime<Utc>) -> String,
    pub parse_peer_copy: fn(&str) -> Option<(&str, &str, &str)>,

    pub build_spawn_spec_json_with_project_config:
        fn(Option<&str>, Option<&str>, Option<&str>, Option<PathBuf>) -> Result<String, String>,
    pub context_usage: fn(&Value, SupervisorCli) -> Option<H::ContextUsage>,
    pub dedupe_authoritative_agents: fn(Vec<Agent>) -> (Vec<Agent>, usize),
    pub grok_context_window: fn(&Path) -> Option<u64>,
    pub resolve_codex_mirror_transcript:
        fn(Option<&str>, Option<&str>, &dyn Fn(&Path) -> bool) -> Option<PathBuf>,
    pub transcript_path_in_roots:
        fn(&[PathBuf], Option<&str>, &str, SupervisorCli) -> Option<PathBuf>,
    pub resolve_worker_transcript_path_for_account:
        fn(Option<&str>, &str, SupervisorCli, Option<&str>) -> Option<PathBuf>,

    pub usage_limit_episode_key: fn(&str, &str, &str) -> String,
    pub record_usage_limit: fn(&Path, &str, &str) -> anyhow::Result<String>,

    pub worker_account_dir: fn(&Agent) -> Option<String>,
    pub worker_auth_failure_evidence:
        fn(&Path, &Agent) -> crate::factory_auth_health::AuthFailureEvidence,
    pub worker_cli_from_agent: fn(&Agent) -> SupervisorCli,
    pub worker_shutdown_state: fn(&Path, &Agent) -> String,
    pub worker_transcript_path_for_agent: fn(&Path, &Agent) -> Option<PathBuf>,
    pub worker_usage_limit_evidence: fn(&Path, &Agent) -> H::UsageLimitEvidence,

    pub agy_step: fn(&Value) -> H::AgyStep,
    pub agy_step_time: fn(&Value) -> Option<DateTime<Utc>>,
    pub claude_is_turn_end: fn(&Value) -> bool,
    pub claude_turn_activity_since: fn(&Path, DateTime<Utc>) -> bool,
    pub claude_user_text: fn(&Value) -> Option<&str>,
    pub codex_turn_end_kind: fn(&Value) -> Option<&str>,
    pub context_limit_exceeded: fn(&Value, SupervisorCli) -> bool,
    pub latest_turn_observations: fn(&Path, SupervisorCli) -> H::HarnessObservations,
    pub observations_after_delivery:
        fn(&Path, SupervisorCli, DateTime<Utc>, &str) -> H::HarnessObservations,
    pub observations_for_queued_message:
        fn(&Path, SupervisorCli, DateTime<Utc>, i64, &str) -> H::HarnessObservations,
    pub turn_completion_after: fn(&Path, SupervisorCli, DateTime<Utc>) -> Option<DateTime<Utc>>,

    pub opencode_active_tool: fn(&H::OpenCodeObservation) -> bool,
    pub observe_opencode: fn(&Path, &str, u64, bool) -> Option<H::OpenCodeObservation>,

    pub coalesce_pending_worker_deaths:
        fn(
            &dyn PromptQueueStore,
            Option<&dyn SupervisorQueueStore>,
            &[cas_store::QueuedPrompt],
        ) -> Result<H::WorkerDeathCoalesceReport, cas_store::StoreError>,
    pub death_incident_key: fn(&Agent) -> String,
    pub has_coalescible_worker_deaths: fn(&[cas_store::QueuedPrompt]) -> bool,
    pub inject_unstamped_worker_death: fn(&Path, &H::UnstampedWorkerDeath) -> bool,
    pub list_unstamped_worker_deaths: fn(
        &Path,
        &dyn AgentStore,
        &str,
        DateTime<Utc>,
        chrono::Duration,
    ) -> Vec<H::UnstampedWorkerDeath>,
    pub live_session_supervisors: fn(&dyn AgentStore, &str) -> Vec<String>,
    pub recover_worker: fn(
        &Path,
        &dyn AgentStore,
        &Agent,
        &[String],
        &str,
        Option<&crate::prompt_revalidation::WorkerExitCause>,
        H::DeathRelay,
    ) -> H::OrphanRecoverySummary,
    pub recover_worker_deferring_relay: fn(
        &Path,
        &dyn AgentStore,
        &Agent,
        &[String],
        &str,
        Option<&crate::prompt_revalidation::WorkerExitCause>,
    ) -> Option<H::OrphanRecoverySummary>,
    pub relay_worker_death: fn(
        &Path,
        &dyn AgentStore,
        &Agent,
        &H::OrphanRecoverySummary,
        &str,
        Option<&crate::prompt_revalidation::WorkerExitCause>,
    ),

    pub potentially_mutating_call: fn(&str, &str) -> bool,

    pub child_progress: fn(&Agent, DateTime<Utc>) -> Option<DateTime<Utc>>,
    pub read_jsonl_tail: fn(&Path, u64) -> Option<(u64, String)>,
}
