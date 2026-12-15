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

pub use cas_cloud::*;
// `CloudSyncer::new` / `new_for_project` with the CLI pull hooks installed.
pub use crate::cli::cloud::pull_hooks::CloudSyncerExt;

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
