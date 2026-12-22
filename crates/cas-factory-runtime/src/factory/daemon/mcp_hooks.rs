//! Operations supplied by the application to the daemon and its background jobs.
//! The daemon owns the records that cross this boundary; the application
//! converts its own records to them where it installs the host.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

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

pub(super) use crate::factory::director::Liveness;

static HOST: crate::host_slot::Slot<dyn DaemonMcpHooks> = OnceLock::new();

pub fn install<H: DaemonMcpHooks + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn DaemonMcpHooks, std::any::TypeId::of::<H>());
}

pub fn mcp() -> &'static dyn DaemonMcpHooks {
    crate::host_slot::get(&HOST).expect("Cassy daemon MCP host is not installed")
}

/// One step of an agy transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyStep {
    TurnStart,
    ToolCalls(usize),
    ToolResult,
    TurnEnd,
    Other,
}

/// Live prompt occupancy and the harness-reported context window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub input_tokens: u64,
    pub model_context_window: Option<u64>,
}

/// How a worker death reaches its supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeathRelay {
    /// An unexpected death: one blocker-class `worker_died` relay.
    Alarm,
    /// The supervisor asked for this stop; it hears about it in the shutdown receipt.
    Requested,
    /// An unexpected death whose relay waits for the death-correlation window.
    Deferred,
}

/// One concrete harness record and when it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactObservation {
    pub at: DateTime<Utc>,
    pub evidence: String,
}

/// The wake, reaction and completion records a harness wrote for a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessObservations {
    pub wake: Option<ArtifactObservation>,
    pub reaction: Option<ArtifactObservation>,
    pub completion: Option<ArtifactObservation>,
}

/// Result of one lifecycle outbox drain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleOutboxDrainReport {
    pub attempted: usize,
    pub recovered: usize,
    pub already_complete: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// One worker's OpenCode session projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeObservation {
    pub state: cas_mux::OpenCodeSessionState,
    pub verdict: cas_mux::OpenCodeLivenessVerdict,
}

/// Summary of a single orphan recovery pass.
#[derive(Debug, Default, Clone)]
pub struct OrphanRecoverySummary {
    pub recovered_task_ids: Vec<String>,
    pub held_task_ids: Vec<String>,
}

/// The supervisor that owns a factory session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningSupervisor {
    pub agent_id: String,
    pub name: String,
}

/// A held `worker_died` row not yet stamped as relayed.
#[derive(Debug, Clone)]
pub struct UnstampedWorkerDeath {
    pub supervisor: String,
    pub notification_id: i64,
    pub incident: String,
    pub payload: Value,
}

/// Usage-limit evidence read from a worker's transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageLimitEvidence {
    Limited { first_evidence: String },
    Recovered,
    Unavailable,
}

/// Worker-death rows folded by one coalescing pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WorkerDeathCoalesceReport {
    pub families: usize,
    pub duplicates: usize,
}

pub trait DaemonMcpHooks: Send + Sync {
    fn expired_dispatch_escalation_window_hours(&self) -> i64;
    fn lifecycle_source_prefix(&self) -> &'static str;
    fn lifecycle_wake_source_prefix(&self) -> &'static str;
    fn verifier_factory_store_budget(&self) -> Duration;
    fn spawn_boot_verification_window_secs(&self) -> i64;
    fn worker_death_coalesce_scan_limit(&self) -> usize;

    #[cfg(feature = "mcp-proxy")]
    fn load_proxy_config_for_process(
        &self,
        root: &Path,
    ) -> anyhow::Result<cmcp_core::config::Config>;
    #[cfg(feature = "mcp-proxy")]
    fn install_proxy_policy<'a>(
        &'a self,
        engine: &'a cmcp_core::ProxyEngine,
        config: &'a cmcp_core::config::Config,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    fn supervisor_prefix(&self) -> &'static str;

    fn answered_blocker_alert(&self, root: &Path, row: &QueuedPrompt) -> bool;
    fn current_hold_reason(&self, store: &dyn TaskStore, id: &str, who: &str) -> Option<String>;
    fn reason_is_operator_owned(&self, reason: &str) -> bool;

    fn current_close_refusal(
        &self,
        store: &dyn TaskStore,
        task: &Task,
    ) -> anyhow::Result<Option<TaskCloseRefusal>>;
    fn close_refusal_key(&self, refusal: &TaskCloseRefusal) -> String;

    fn close_cycle_verdict(
        &self,
        root: &Path,
        dispatch: Option<&VerificationDispatch>,
        verification: Option<&Verification>,
    ) -> cas_store::Result<Option<Verification>>;
    fn required_verification_type(&self, task_type: TaskType) -> VerificationType;

    fn drain_lifecycle_outbox_with_agents(
        &self,
        supervisor_queue: &dyn SupervisorQueueStore,
        prompt_queue: &dyn PromptQueueStore,
        agents: &dyn AgentStore,
        limit: usize,
    ) -> Result<LifecycleOutboxDrainReport, String>;
    fn is_lifecycle_wake_source(&self, source: &str) -> bool;
    fn reconcile_blocked_task_alert(
        &self,
        root: &Path,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), String>;
    fn relaunch_dead_task_owner(&self, root: &Path, task: &Task) -> Result<bool, String>;
    fn resolve_notice_recipient(
        &self,
        agents: &dyn AgentStore,
        session: Option<&str>,
    ) -> crate::supervisor_notices::Recipient;
    fn resolve_owning_supervisor(
        &self,
        agents: &dyn AgentStore,
        session: Option<&str>,
    ) -> Option<OwningSupervisor>;
    fn route_held_no_delivery_close(&self, root: &Path, task_id: &str) -> anyhow::Result<bool>;

    fn note_notification_ids(&self, notes: &str) -> Vec<i64>;

    fn record_failing_tests(&self, root: &Path, task_id: &str, tests: &[String]);

    fn is_repair_hold(&self, error: &rmcp::ErrorData) -> bool;
    fn mismatch_brief(&self, detail: &str) -> String;
    fn repair_parked_delivery(
        &self,
        root: &Path,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(RequestChangesOutcome, String), rmcp::ErrorData>;
    fn settle_repeated_rejections(&self, root: &Path, now: DateTime<Utc>) -> anyhow::Result<()>;

    fn resolve_repo_root(&self, root: &Path, target: &WorkTarget) -> Option<PathBuf>;

    fn check_runs_still_running(&self, runs: &[Value]) -> bool;

    fn direct_verdict(&self, dispatch: &VerificationDispatch) -> String;
    fn launch_factory_verifier(
        &self,
        root: &Path,
        task_id: &str,
        dispatch_id: &str,
    ) -> Result<Option<std::thread::JoinHandle<()>>, String>;
    fn record_ended_reviews(
        &self,
        root: &Path,
        session: &str,
    ) -> Result<Vec<std::thread::JoinHandle<()>>, String>;
    fn waiting_on_exhausted_accounts(&self, verification: &Verification) -> bool;

    fn commander_reply_framing(&self, root: Option<&Path>, row: &QueuedPrompt) -> Option<String>;
    fn first_message_provenance(&self, row: &QueuedPrompt) -> String;
    fn operator_clock_at(&self, at: DateTime<Utc>) -> String;
    fn parse_peer_copy<'a>(&self, text: &'a str) -> Option<(&'a str, &'a str, &'a str)>;

    fn build_spawn_spec_json_with_project_config(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
        harness: Option<&str>,
        project_dir: Option<PathBuf>,
    ) -> Result<String, String>;
    fn context_usage(&self, value: &Value, cli: SupervisorCli) -> Option<ContextUsage>;
    fn dedupe_authoritative_agents(&self, agents: Vec<Agent>) -> (Vec<Agent>, usize);
    fn grok_context_window(&self, home: &Path) -> Option<u64>;
    fn resolve_codex_mirror_transcript(
        &self,
        clone_path: Option<&str>,
        session: Option<&str>,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf>;
    fn transcript_path_in_roots(
        &self,
        roots: &[PathBuf],
        clone_path: Option<&str>,
        session: &str,
        cli: SupervisorCli,
    ) -> Option<PathBuf>;
    fn resolve_worker_transcript_path_for_account(
        &self,
        clone_path: Option<&str>,
        session: &str,
        cli: SupervisorCli,
        account_dir: Option<&str>,
    ) -> Option<PathBuf>;

    fn usage_limit_episode_key(&self, worker: &str, cli: &str, evidence: &str) -> String;
    fn record_usage_limit(&self, root: &Path, worker: &str, evidence: &str)
    -> anyhow::Result<String>;

    fn worker_account_dir(&self, agent: &Agent) -> Option<String>;
    fn worker_auth_failure_evidence(
        &self,
        root: &Path,
        agent: &Agent,
    ) -> crate::factory_auth_health::AuthFailureEvidence;
    fn worker_cli_from_agent(&self, agent: &Agent) -> SupervisorCli;
    fn worker_shutdown_state(&self, root: &Path, agent: &Agent) -> String;
    fn worker_transcript_path_for_agent(&self, root: &Path, agent: &Agent) -> Option<PathBuf>;
    fn worker_usage_limit_evidence(&self, root: &Path, agent: &Agent) -> UsageLimitEvidence;

    fn agy_step(&self, value: &Value) -> AgyStep;
    fn agy_step_time(&self, value: &Value) -> Option<DateTime<Utc>>;
    fn claude_is_turn_end(&self, value: &Value) -> bool;
    fn claude_turn_activity_since(&self, path: &Path, since: DateTime<Utc>) -> bool;
    fn claude_user_text<'a>(&self, value: &'a Value) -> Option<&'a str>;
    fn codex_turn_end_kind<'a>(&self, value: &'a Value) -> Option<&'a str>;
    fn context_limit_exceeded(&self, value: &Value, cli: SupervisorCli) -> bool;
    fn latest_turn_observations(&self, path: &Path, cli: SupervisorCli) -> HarnessObservations;
    fn observations_after_delivery(
        &self,
        path: &Path,
        cli: SupervisorCli,
        delivered_at: DateTime<Utc>,
        prompt: &str,
    ) -> HarnessObservations;
    fn observations_for_queued_message(
        &self,
        path: &Path,
        cli: SupervisorCli,
        delivered_at: DateTime<Utc>,
        message_id: i64,
        prompt: &str,
    ) -> HarnessObservations;
    fn turn_completion_after(
        &self,
        path: &Path,
        cli: SupervisorCli,
        after: DateTime<Utc>,
    ) -> Option<DateTime<Utc>>;

    fn opencode_active_tool(&self, observation: &OpenCodeObservation) -> bool;
    fn observe_opencode(
        &self,
        root: &Path,
        session: &str,
        now_ms: u64,
        process_alive: bool,
    ) -> Option<OpenCodeObservation>;

    fn coalesce_pending_worker_deaths(
        &self,
        prompt_queue: &dyn PromptQueueStore,
        supervisor_queue: Option<&dyn SupervisorQueueStore>,
        rows: &[QueuedPrompt],
    ) -> Result<WorkerDeathCoalesceReport, cas_store::StoreError>;
    fn death_incident_key(&self, agent: &Agent) -> String;
    fn has_coalescible_worker_deaths(&self, rows: &[QueuedPrompt]) -> bool;
    fn inject_unstamped_worker_death(&self, root: &Path, death: &UnstampedWorkerDeath) -> bool;
    fn list_unstamped_worker_deaths(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        session: &str,
        now: DateTime<Utc>,
        max_age: chrono::Duration,
    ) -> Vec<UnstampedWorkerDeath>;
    fn live_session_supervisors(&self, agents: &dyn AgentStore, session: &str) -> Vec<String>;
    #[allow(clippy::too_many_arguments)]
    fn recover_worker(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        task_ids: &[String],
        reason: &str,
        exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
        relay: DeathRelay,
    ) -> OrphanRecoverySummary;
    fn recover_worker_deferring_relay(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        task_ids: &[String],
        reason: &str,
        exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    ) -> Option<OrphanRecoverySummary>;
    fn relay_worker_death(
        &self,
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        summary: &OrphanRecoverySummary,
        reason: &str,
        exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    );

    fn potentially_mutating_call(&self, tool: &str, action: &str) -> bool;

    fn child_progress(&self, agent: &Agent, since: DateTime<Utc>) -> Option<DateTime<Utc>>;
    fn read_jsonl_tail(&self, path: &Path, max_bytes: u64) -> Option<(u64, String)>;
}
