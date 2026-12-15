//! Cassy application policies used by the worktree operations.
//!
//! Keep request instrumentation, project-file recovery guidance, gate
//! reporting, and registered resource ownership with their current owners.
//! Worktree operations decide when to consult them and retain the Git safety
//! checks around those calls.

use std::path::Path;

use cas_types::Agent;

pub(super) use crate::gates::tag;
pub(super) use crate::mcp::tools::service::mutation_receipt::{
    merge_outcome_unconfirmed, phase as mutation_phase,
};
pub(super) use crate::ui::factory::server_registry::ensure_worktree_unused_by_shared_servers;

pub(super) fn supervision_is_live(agent: &Agent) -> bool {
    crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent).is_live()
}

/// This machine's hostname, as recorded on epic branch origins.
pub(super) fn local_hostname() -> Option<String> {
    crate::cloud::device::DeviceConfig::hostname()
}

/// This machine's registered Cassy device ID, when one is configured.
pub(super) fn local_device_id() -> Option<String> {
    crate::cloud::device::DeviceConfig::load()
        .ok()
        .flatten()
        .map(|device| device.device_id)
}

/// Retire the code-index copy when a worktree has been removed (cas-8256).
pub(super) fn after_worktree_removed(repo_root: &Path, worktree_path: &Path) {
    crate::daemon::canonical_code_index::purge_removed_worktree_code_index(repo_root, worktree_path);
}

pub(super) fn staged_sync_merge_guidance(repo_root: &Path) -> Option<&'static str> {
    crate::cli::project_files::staged_sync_only(repo_root)
        .unwrap_or(false)
        .then_some(
            "\nCassy-managed sync changes are staged. Preserve and review them off the shared target. Run `cas update --sync` on a repair branch from the published target and submit a PR. Clear the reviewed residue from this checkout before retrying worktree_merge.",
        )
}

/// Check the merge's exact combined checkout before granting the proven-merge
/// pre-push exemption. Only the Cassy source repo has this registry.
pub(super) fn validate_merge_checkout(path: &Path) -> Result<(), String> {
    if path.join("cas-cli/build.rs").is_file() {
        crate::gates::declarations::scan(path)?;
    }
    Ok(())
}
