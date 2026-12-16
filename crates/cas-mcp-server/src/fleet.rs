//! Fleet operation types the MCP actions and the Commander hub share.
//!
//! The operations themselves live in the `cas` application; it reaches them
//! through [`crate::host::McpAppHost`].

/// Why an operation did not run.
#[derive(Debug)]
pub enum OperationError {
    /// The fleet no longer matches `expected`; `current` is what it is now.
    Stale(serde_json::Value),
    /// A named task or session does not exist.
    NotFound(String),
    /// The request cannot run as asked; nothing changed.
    Invalid(String),
    /// The operation failed while running.
    Failed(String),
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale(current) => write!(f, "stale: now {current}"),
            Self::NotFound(detail) | Self::Invalid(detail) | Self::Failed(detail) => {
                f.write_str(detail)
            }
        }
    }
}

/// What a fleet operation acts with: the factory session, whose workers it
/// may touch, whether it holds supervisor authority, and whose account dirs a
/// spawned worker inherits. MCP callers derive it from their environment;
/// the hub builds it for an operator (cas-9b08).
#[derive(Debug, Clone, Default)]
pub struct FleetContext {
    pub factory_session: Option<String>,
    /// `None` means no ownership filter.
    pub owned_workers: Option<std::collections::HashSet<String>>,
    pub supervisor_authorized: bool,
    /// Spawned workers inherit this process's account dirs (an MCP
    /// supervisor). An operator's spawn uses the daemon's defaults instead.
    pub requester_from_env: bool,
}

impl FleetContext {
    /// An operator acting on one session through the hub. The hub has
    /// already checked the device's scope; the operator stands in for the
    /// session's supervisor over that session's workers.
    pub fn operator(factory_session: &str) -> Self {
        Self {
            factory_session: Some(factory_session.to_string()),
            owned_workers: None,
            supervisor_authorized: true,
            requester_from_env: false,
        }
    }
}
