//! Operations supplied by the application to the daemon and its background jobs.
//! The daemon owns the records that cross this boundary; the application
//! converts its own records to them where it installs the host.
use std::path::Path;
use std::sync::OnceLock;

use cas_mux::SupervisorCli;
use cas_observe::harness_observation::HarnessObservations;
use cas_store::{
    AgentStore, PromptQueueStore, RequestChangesOutcome, SupervisorQueueStore,
};
use cas_types::{Agent, Task};
use chrono::{DateTime, Utc};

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

pub trait DaemonMcpHooks: Send + Sync {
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

    fn repair_parked_delivery(
        &self,
        root: &Path,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(RequestChangesOutcome, String), rmcp::ErrorData>;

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

    fn potentially_mutating_call(&self, tool: &str, action: &str) -> bool;

}
