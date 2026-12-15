//! Cloud sync module for Cassy
//!
//! Provides automatic synchronization of Cassy data with Cassy Cloud.
//!
//! # Components
//!
//! - [`CloudConfig`] - Cloud authentication and endpoint configuration
//! - [`SyncQueue`] - Persistent queue for pending sync operations
//! - [`CloudSyncer`] - Push/pull synchronization logic
//! - [`CloudCoordinator`] - Multi-agent coordination via cloud
//!
//! # Architecture
//!
//! Auto-sync works by:
//! 1. Queueing changes on write operations (non-blocking)
//! 2. Processing the queue during idle periods (daemon)
//! 3. Pulling latest changes on MCP server startup
//!
//! The sync, coordination, auth and embedding core lives in the `cas-cloud`
//! crate and is re-exported here at its old `cas::cloud` paths. The peer
//! coordination modules below stay in `cas` until they move as one unit.

use std::path::Path;

pub use cas_cloud::*;
/// Cloud sync wrapper installing Cassy's task proof, QA receipt and parked-delivery hooks.
///
/// Wraps [`cas_cloud::CloudSyncer`] via [`std::ops::Deref`] so instance method calls
/// (`syncer.is_available()`, `syncer.sync(...)`, etc.) resolve automatically. Downstream code
/// referencing associated function paths (such as `CloudSyncer::is_available`) should migrate
/// to closures (`|syncer| syncer.is_available()`) or `cas_cloud::CloudSyncer::<method>`.
pub struct CloudSyncer(pub(crate) cas_cloud::CloudSyncer);

impl std::ops::Deref for CloudSyncer {
    type Target = cas_cloud::CloudSyncer;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Application services used by peer coordination.
pub(crate) struct Application;

pub(crate) trait CloudWorkflowHooks {
    fn is_slack_source(&self, source: &str) -> bool;
    fn truncate_str(&self, text: &str, max_len: usize) -> String;
    fn caller_prefix(&self) -> &'static str;
    fn supervisor_name(
        &self,
        agents: &dyn cas_store::AgentStore,
        session: Option<&str>,
    ) -> Option<String>;
    fn preferred_epic_id(&self, session: &str) -> Option<String>;
    fn supervisor_auth_failure_message(&self, root: &Path, agent: &cas_types::Agent) -> String;

    #[cfg(test)]
    const SESSION_START_BUDGET_BYTES: usize;
    #[cfg(test)]
    fn task_resetter(&self, root: &Path) -> impl AsyncFn(&str) -> Result<(), String>;
    #[cfg(test)]
    fn branch_status(
        &self,
        task: &cas_types::Task,
        parent: &str,
        repo: &Path,
    ) -> (Option<String>, u32);
}

pub(crate) mod shutdown;
pub mod peer_claims;
pub mod crown;
#[cfg(test)]
mod crown_tests;
pub mod epic_split;
// cas-e477: peer supervisor discovery through the cloud agent registry.
pub mod file_leases;
pub mod peers;
pub mod peers_detail;
pub mod peers_session_start;
pub mod presence;
// cas-f9c7: cross-machine supervisor messaging through a cloud peer mailbox.
pub mod peer_mailbox;
