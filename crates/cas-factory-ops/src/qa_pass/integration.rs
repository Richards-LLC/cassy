//! Shell parsing and task policies shared with the hook and MCP handlers. The
//! `cas` host supplies the parsing through [`crate::host`].

use std::path::{Path, PathBuf};

pub(super) use cas_repo_facts::finding_origin::{FINDING_LABEL, origin_note};
use cas_repo_facts::repo_context::resolve_repo_context;
pub(super) use cas_repo_facts::repo_context::default_child_work_target_from_epic;
use cas_types::WorkTarget;

use crate::host::{HeredocBody, host};

pub(super) fn shell_command_invocations(command: &str) -> Vec<(String, Vec<String>)> {
    host().shell_command_invocations(command)
}

pub(super) fn shell_heredocs(command: &str) -> Vec<HeredocBody> {
    host().shell_heredocs(command)
}

pub(super) fn finding_labels(labels: &mut Vec<String>, triage: &cas_types::FindingTriage) {
    host().finding_labels(labels, triage);
}

pub(super) fn repo_root(cas_root: &Path, target: &WorkTarget) -> Result<PathBuf, String> {
    resolve_repo_context(cas_root, target).map(|context| context.repo_root)
}
