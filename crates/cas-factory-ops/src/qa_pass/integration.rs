//! Shell parsing and task policies shared with the hook and MCP handlers,
//! which the `cas` host supplies through [`crate::host`].

use std::path::{Path, PathBuf};

use cas_store::AgentStore;
use cas_types::{Agent, Task, WorkTarget};

use crate::host::{HeredocBody, host};

pub(super) fn shell_command_invocations(command: &str) -> Vec<(String, Vec<String>)> {
    host().shell_command_invocations(command)
}

pub(super) fn shell_heredocs(command: &str) -> Vec<HeredocBody> {
    host().shell_heredocs(command)
}

pub(super) fn finding_label() -> &'static str {
    host().finding_label()
}

pub(super) fn finding_labels(labels: &mut Vec<String>, triage: &cas_types::FindingTriage) {
    host().finding_labels(labels, triage);
}

pub(super) fn origin_note(origin: &str, repro: &str, affected: &str) -> String {
    host().origin_note(origin, repro, affected)
}

pub(super) fn default_child_work_target_from_epic(child: &Task, epic: &Task) -> Option<WorkTarget> {
    host().default_child_work_target_from_epic(child, epic)
}

pub(super) fn repo_root(cas_root: &Path, target: &WorkTarget) -> Result<PathBuf, String> {
    host().repo_root(cas_root, target)
}

pub(super) fn resolve_agent_identity(agents: &dyn AgentStore, assignee: &str) -> Option<Agent> {
    host().resolve_agent_identity(agents, assignee)
}
