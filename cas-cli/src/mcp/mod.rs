//! The MCP server from `cas_mcp_server`, bound to this application.
//!
//! [`host`] installs the application host the server's hook, fleet and
//! factory-daemon calls reach when this library loads. The reverse adapters
//! that need the factory UI, hub or CLI stay here.

pub use cas_mcp_server::*;

mod daemon_hooks;
// Shadows `cas_mcp_server::host`, so `cas::mcp::host` does not resolve
// outside this crate.
pub(crate) mod host;
#[cfg(test)]
mod peer_mailbox;
#[cfg(test)]
mod server;

pub use host::ensure_mcp_host_installed;

/// The server's tools, with the factory bindings this application provides.
pub mod tools {
    pub use cas_mcp_server::tools::*;

    /// The core tools, with the native factory workflow bindings.
    pub mod core {
        pub use cas_mcp_server::tools::core::*;

        pub(crate) mod workflow_bindings;
    }
}

/// Run the MCP server using Cassy's host integrations.
pub async fn run_server() -> anyhow::Result<()> {
    ensure_mcp_host_installed();
    cas_mcp_server::run_server(host::SERVER_HOOKS).await
}

#[cfg(unix)]
pub(crate) async fn run_backend(fd: i32, standby: bool) -> anyhow::Result<()> {
    ensure_mcp_host_installed();
    cas_mcp_server::run_backend(fd, standby, host::SERVER_HOOKS).await
}
