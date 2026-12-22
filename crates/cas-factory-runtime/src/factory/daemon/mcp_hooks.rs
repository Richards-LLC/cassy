//! Operations supplied by the application to the daemon and its background jobs.
//! The daemon owns the records that cross this boundary; the application
//! converts its own records to them where it installs the host.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use cas_mux::SupervisorCli;
use cas_observe::harness_observation::HarnessObservations;
use cas_observe::orphan_recovery::{OrphanRecoverySummary, UnstampedWorkerDeath};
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

/// Result of one lifecycle outbox drain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleOutboxDrainReport {
    pub attempted: usize,
    pub recovered: usize,
    pub already_complete: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// The supervisor that owns a factory session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningSupervisor {
    pub agent_id: String,
    pub name: String,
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

    fn dedupe_authoritative_agents(&self, agents: Vec<Agent>) -> (Vec<Agent>, usize);

    fn worker_auth_failure_evidence(
        &self,
        root: &Path,
        agent: &Agent,
    ) -> crate::factory_auth_health::AuthFailureEvidence;
    fn worker_cli_from_agent(&self, agent: &Agent) -> SupervisorCli;
    fn worker_shutdown_state(&self, root: &Path, agent: &Agent) -> String;

    fn latest_turn_observations(&self, path: &Path, cli: SupervisorCli) -> HarnessObservations;
    fn turn_completion_after(
        &self,
        path: &Path,
        cli: SupervisorCli,
        after: DateTime<Utc>,
    ) -> Option<DateTime<Utc>>;

    fn coalesce_pending_worker_deaths(
        &self,
        prompt_queue: &dyn PromptQueueStore,
        supervisor_queue: Option<&dyn SupervisorQueueStore>,
        rows: &[QueuedPrompt],
    ) -> Result<WorkerDeathCoalesceReport, cas_store::StoreError>;
    fn has_coalescible_worker_deaths(&self, rows: &[QueuedPrompt]) -> bool;
    fn inject_unstamped_worker_death(&self, root: &Path, death: &UnstampedWorkerDeath) -> bool;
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

}
