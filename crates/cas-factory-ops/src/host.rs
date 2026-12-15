//! Application services the factory operations call back into.
//!
//! The `cas` application owns MCP handlers, hooks, the factory UI, accounts
//! and the QA batch, which all depend on this crate. It installs one
//! [`FactoryOpsHost`] at startup; the operations reach those services only
//! through it.

use std::path::Path;
use std::sync::OnceLock;

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Rule};

/// Services the `cas` application provides to the factory operations.
pub trait FactoryOpsHost: Send + Sync {
    // Worktrees.

    /// Request-local elapsed phase; the phase ends when the guard drops.
    fn mutation_phase(&self, name: &'static str) -> Box<dyn std::any::Any>;
    /// Mark the current request's merge outcome unconfirmed.
    fn merge_outcome_unconfirmed(&self);
    /// Refuse while a registered shared server still runs from `worktree`.
    fn ensure_worktree_unused_by_shared_servers(
        &self,
        cas_root: &Path,
        worktree: &Path,
    ) -> std::io::Result<()>;
    /// Whether only Cassy-managed sync changes are staged in `repo_root`.
    fn staged_sync_only(&self, repo_root: &Path) -> bool;

    // Daemon maintenance.

    /// Recover a vanished worker's held tasks; returns the recovered task IDs.
    fn recover_worker_vanished(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        agent: &Agent,
        held_task_ids: &[String],
        reason: &str,
    ) -> Vec<String>;
    /// Recover expired leases whose holders died; one task-ID list per holder.
    fn recover_expired_leases_for_dead_holders(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        expired: &[(String, String)],
        stale_threshold_secs: i64,
    ) -> Vec<Vec<String>>;
    /// File the cleanup task for a retired draft rule.
    fn file_retired_rule_cleanup(
        &self,
        cas_root: &Path,
        tasks: &dyn TaskStore,
        rule: &Rule,
        version: &str,
    ) -> anyhow::Result<()>;
    /// File cleanup tasks for expired stakeholder rule reviews.
    fn file_expired_review_cleanups(&self, cas_root: &Path) -> anyhow::Result<usize>;
}

static HOST: OnceLock<&'static dyn FactoryOpsHost> = OnceLock::new();

/// Install the application host. Later installs are ignored.
pub fn install(host: &'static dyn FactoryOpsHost) {
    let _ = HOST.set(host);
}

/// The installed application host.
///
/// # Panics
///
/// When no host is installed: every `cas` entry point installs one before it
/// reaches the factory operations.
pub fn host() -> &'static dyn FactoryOpsHost {
    *HOST
        .get()
        .expect("cas-factory-ops host not installed; call cas_factory_ops::host::install first")
}
