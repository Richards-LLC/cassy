//! Operator-facing operations shared by MCP and the Commander hub
//! (fleet-operations brief, cas-9886). Each operation is one function both
//! surfaces call, so they share preconditions, effects and audit semantics.

pub(crate) mod bridge;
pub(crate) mod delivery_host;
pub(crate) mod delivery_provenance;
mod factory_ops_host;
mod commander_message;
pub(crate) mod fleet;
mod hooks_adapter;
pub(crate) mod qa_workflow_hooks;
mod routing_hooks;
pub(crate) mod workflow_host;
mod workflow_hooks;

pub use delivery_host::ensure_delivery_host_installed;
pub use factory_ops_host::install_factory_ops_host;
pub use hooks_adapter::ensure_hooks_host_installed;
pub use workflow_host::install_workflow_host;

/// Install the hub and MCP service hosts. Loading the library already did on
/// Linux and macOS; `main` repeats it so the binary never depends on the
/// loader alone.
pub fn ensure_hub_and_mcp_hosts_installed() {
    crate::cli::hub::install_hub_application_host();
    crate::ui::factory::relay_token::install_hub_factory_host();
    crate::ui::message_delivery::install_message_delivery_host();
    crate::ui::install_server_ops_host();
    crate::mcp::ensure_mcp_host_installed();
}
