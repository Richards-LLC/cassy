//! Application policies supplied to artifact proof and retention operations.

use std::path::{Path, PathBuf};

use cas_types::{Agent, Task};

use crate::artifacts::{Application, ArtifactPolicy};

impl ArtifactPolicy for Application {
    /// Snapshot accepted project proposals once for the entire metadata search.
    fn visible_tasks(&self, root: &Path) -> impl Fn(&Task) -> bool {
        let scope = crate::mcp::tools::core::task::ProjectScope::current(root);
        move |task| scope.shows(task)
    }

    fn evidence_dir(&self, root: &Path, task: &Task) -> anyhow::Result<PathBuf> {
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(root, task)
            .map_err(anyhow::Error::msg)
    }

    /// Unknown sandbox state must also suppress automatic host cleanup.
    fn automatic_retention_allowed(&self, root: &Path) -> bool {
        matches!(crate::mcp::qa_sandbox(root), Ok(None))
    }

    fn supervision_is_live(&self, agent: &Agent) -> bool {
        crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent).is_live()
    }
}
