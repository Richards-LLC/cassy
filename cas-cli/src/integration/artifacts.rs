//! Application policies supplied to artifact proof and retention operations.

use std::path::{Path, PathBuf};

use cas_types::{Agent, Task};

/// Snapshot accepted project proposals once for the entire metadata search.
pub(super) fn visible_tasks(root: &Path) -> impl Fn(&Task) -> bool {
    let scope = crate::mcp::tools::core::task::ProjectScope::current(root);
    move |task| scope.shows(task)
}

pub(super) fn evidence_dir(root: &Path, task: &Task) -> anyhow::Result<PathBuf> {
    crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(root, task)
        .map_err(anyhow::Error::msg)
}

/// Unknown sandbox state must also suppress automatic host cleanup.
pub(super) fn automatic_retention_allowed(root: &Path) -> bool {
    matches!(crate::mcp::qa_sandbox(root), Ok(None))
}

pub(super) fn supervision_is_live(agent: &Agent) -> bool {
    crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent).is_live()
}
