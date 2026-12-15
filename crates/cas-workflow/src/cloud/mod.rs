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

/// Application services used by peer coordination.
pub use crate::host::Application;

pub trait CloudWorkflowHooks {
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

    /// Peer mailbox: whether `message` carries a legacy premerge approval.
    fn peer_legacy_approval(&self, message: &peer_mailbox::ClaimedPeerMessage) -> bool;
    /// Peer mailbox: whether a registered supervisor's process and heartbeat are live.
    fn peer_supervisor_is_live(&self, agent: &cas_types::Agent, stale_secs: i64) -> bool;
    /// Peer mailbox: a queued peer send was committed under `reference`.
    fn peer_message_committed(&self, reference: &str);
    /// Peer mailbox: the transcript `agent` wrote in `session`, and its harness.
    fn peer_transcript(
        &self,
        agent: &cas_types::Agent,
        session: &str,
    ) -> Option<(std::path::PathBuf, cas_mux::SupervisorCli)>;
    /// Peer mailbox: `text` with secrets redacted.
    fn peer_redact_secrets(&self, text: String) -> String;
}

pub mod shutdown;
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
