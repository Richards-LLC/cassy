//! Git worktree management for Cassy
//!
//! This module provides functionality for creating, managing, and cleaning up
//! git worktrees associated with Cassy tasks. It enables isolated development
//! environments for each task.
//!
//! ## Git Submodules
//!
//! When creating worktrees, this module automatically initializes git submodules
//! using `git submodule update --init --recursive`. This is necessary because
//! `git worktree add` does not populate submodule contents.
//!
//! If submodule initialization fails (e.g., due to network issues), a warning
//! is printed to stderr but worktree creation continues. This allows workers
//! to use the worktree for tasks that don't require vendored submodules.
//!
//! ### Manual Submodule Setup
//!
//! If you need to build components that depend on vendored submodules (like
//! `ghostty_vt_sys`), run the following in your worktree:
//!
//! ```bash
//! git submodule update --init --recursive
//! ```
//!
//! The `ghostty_vt_sys/build.rs` will provide a clear error message if vendor
//! files are missing.

pub mod discovery;
pub mod external_symlinks;
pub mod git;
mod integration;
mod manager;
pub mod retained;
pub mod sweep;
pub mod target_lock;

pub use external_symlinks::{
    DanglingNodeModulesSymlink, ExternalSymlink, scan_dangling_node_modules_symlinks,
    scan_external_symlinks_into, scan_project_node_modules_symlinks_into,
};
pub use git::{GitError, GitOperations, RescuedWork};
pub use manager::WorktreeError;
pub use manager::SourceProof;
pub use manager::{
    CleanupReport, DirtyWorktreeWarning, ExternalSymlinkWarning, RemoveOutcome, WorkerRemovalPlan,
    WorktreeConfig, WorktreeManager, WorktreeResult, node_modules_setup_instruction,
    provision_worker_project_config, remove_worker_worktree_io, symlink_project_config,
};

/// The daemon's gate before attempting worktree removal at worker shutdown.
/// The manager then checks dirt and inbound symlinks before deleting.
pub fn should_finalize_worker_worktree(
    preserve_worktree: bool,
    has_open_tasks: bool,
) -> bool {
    !preserve_worktree && !has_open_tasks
}

/// The one branch a factory worker of this name owns.
///
/// Mirrors `WorktreeManager::branch_name_for_worker`, which is what
/// provisioning actually creates.
pub fn expected_worker_branch(worker_name: &str) -> String {
    format!("factory/{}", worker_name.trim())
}

/// The per-task branch a worker uses while its own `factory/<name>` is frozen
/// for a parked delivery under QA (cas-73b8): `factory/<name>-<task-id>`.
///
/// It cannot be `factory/<name>/<task-id>`: git refs are files, so a ref named
/// `factory/<name>` and one inside a `factory/<name>/` directory cannot
/// coexist.
pub fn worker_task_branch(worker_name: &str, task_id: &str) -> String {
    format!("factory/{}-{}", worker_name.trim(), task_id.trim())
}
