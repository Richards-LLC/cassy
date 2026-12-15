//! MCP Server for Cassy
//!
//! Comprehensive MCP (Model Context Protocol) server exposing all Cassy functionality.
//!
//! # Features
//!
//! - **55 Tools**: Memory, tasks, rules, skills, search, and system operations
//! - **9 Prompts**: Reusable prompt templates for common workflows
//! - **Resources**: Read-only access to all Cassy data via cas:// URIs
//! - **Embedded Daemon**: Background maintenance during idle periods
//!
//! # Usage
//!
//! Run the MCP server:
//! ```bash
//! cas serve
//! ```
//!
//! Configure in Claude Code settings.json:
//! ```json
//! {
//!   "mcpServers": {
//!     "cas": {
//!       "command": "cas",
//!       "args": ["serve"]
//!     }
//!   }
//! }
//! ```
//!
//! # Embedded Daemon
//!
//! The MCP server includes an embedded daemon that runs maintenance tasks
//! during idle periods:
//!
//! - **Embedding Generation**: Runs every 2 minutes
//! - **Full Maintenance**: Runs every 30 minutes when idle for 1+ minute
//!   - Process pending observations
//!   - Apply memory decay
//!   - Generate embeddings for new entries
//!
//! Use `cas_maintenance_status` to check daemon state and
//! `cas_maintenance_run` to trigger immediate maintenance.

pub(crate) mod daemon;
mod daemon_hooks;
mod host;
mod peer_mailbox;
mod preflight_hooks;
mod server;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) use server::memory::configure_allocator as configure_serve_allocator;
pub mod socket;
pub mod tools;

pub use server::CasCore;
pub(crate) use server::AgentIdentitySource;
pub(crate) use server::{QA_SANDBOX_ENV, enforce_qa_sandbox, qa_sandbox};
pub(crate) use server::serving_state;
#[cfg(feature = "mcp-proxy")]
pub use server::{
    ProxySnapshotCache, ProxySnapshotFailure, ProxySnapshotReadError, ProxySnapshotReadErrorKind,
    ProxySnapshotState, proxy_config_fingerprint, read_proxy_catalog_cache,
    read_proxy_health_cache, read_proxy_snapshot_cache, write_empty_proxy_snapshot_cache,
    write_proxy_catalog_cache, write_proxy_health_cache, write_proxy_snapshot_cache,
    write_proxy_snapshot_cache_for_config, write_unavailable_proxy_snapshot_cache,
};
/// cas-e753: the factory daemon connects its own Violet-only proxy engine.
#[cfg(feature = "mcp-proxy")]
pub(crate) use server::{install_proxy_policy, load_proxy_config_for_process, worker_proxy_policy};
pub use tools::CasService;

// Serving receipts and daemon epochs distinguish an absent hash from a build ID.
fn optional_build_hash() -> Option<&'static str> {
    let (hash, _) = cas_factory_ops::host::host().build_identity();
    (hash != "unknown").then_some(hash)
}

/// Run the MCP server using Cassy's host integrations.
pub async fn run_server() -> anyhow::Result<()> {
    server::run_server(host::SERVER_HOOKS).await
}

#[cfg(unix)]
pub(crate) async fn run_backend(fd: i32, standby: bool) -> anyhow::Result<()> {
    server::run_backend(fd, standby, host::SERVER_HOOKS).await
}
