//! Cassy application policies used by the worktree operations.
//!
//! Keep request instrumentation, project-file recovery guidance, gate
//! reporting, and registered resource ownership with their current owners.
//! Worktree operations decide when to consult them and retain the Git safety
//! checks around those calls. The `cas` host supplies the MCP and factory UI
//! halves through [`crate::host`].

use std::path::Path;

use cas_types::Agent;

pub(super) use crate::gates::tag;

/// Request-local elapsed phase; the phase ends when the guard drops.
pub(super) fn mutation_phase(name: &'static str) -> Box<dyn std::any::Any> {
    crate::host::host().mutation_phase(name)
}

pub(super) fn merge_outcome_unconfirmed() {
    crate::host::host().merge_outcome_unconfirmed();
}

pub(super) fn ensure_worktree_unused_by_shared_servers(
    cas_root: &Path,
    worktree: &Path,
) -> std::io::Result<()> {
    crate::host::host().ensure_worktree_unused_by_shared_servers(cas_root, worktree)
}

pub(super) fn supervision_is_live(agent: &Agent) -> bool {
    cas_runtime::agent_liveness::evaluate_supervision_liveness(agent).is_live()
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

/// Retire the code-index copy (cas-8256) and the Codex trust entry (cas-7ffa)
/// when a worktree has been removed.
pub(super) fn after_worktree_removed(repo_root: &Path, worktree_path: &Path) {
    crate::daemon::canonical_code_index::purge_removed_worktree_code_index(repo_root, worktree_path);
    // cas-7ffa: Codex launches pre-trust the worktree; drop that entry with it.
    if let Some(home) = cas_pty::codex_home() {
        let keys = cas_pty::project_trust_keys(worktree_path);
        if let Err(error) = cas_pty::forget_project_trust_in(&home.join("config.toml"), &keys) {
            tracing::warn!(
                worktree = %worktree_path.display(),
                %error,
                "could not drop the removed worktree's Codex trust entry"
            );
        }
    }
}

pub(super) fn staged_sync_merge_guidance(repo_root: &Path) -> Option<&'static str> {
    crate::host::host()
        .staged_sync_only(repo_root)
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
