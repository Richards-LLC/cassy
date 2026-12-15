//! Operator-facing operations shared by MCP and the Commander hub
//! (fleet-operations brief, cas-9886). Each operation is one function both
//! surfaces call, so they share preconditions, effects and audit semantics.

pub(crate) mod bridge;
pub(crate) mod delivery_host;
mod factory_ops_host;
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
