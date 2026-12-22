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

/// Worker-death rows folded by one coalescing pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WorkerDeathCoalesceReport {
    pub families: usize,
    pub duplicates: usize,
}

pub trait DaemonMcpHooks: Send + Sync {
    fn verifier_factory_store_budget(&self) -> Duration;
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
    fn reconcile_blocked_task_alert(
        &self,
        root: &Path,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), String>;
    fn relaunch_dead_task_owner(&self, root: &Path, task: &Task) -> Result<bool, String>;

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

    fn worker_auth_failure_evidence(
        &self,
        root: &Path,
        agent: &Agent,
    ) -> crate::factory_auth_health::AuthFailureEvidence;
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
