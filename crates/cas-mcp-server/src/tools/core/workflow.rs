mod loop_tools;
pub(crate) mod shadow_review;
pub mod verification_tools;
pub mod worktree_ops;
pub(super) use worktree_ops::FactoryWorktreeCleanup;
mod protected_pr;
pub mod gate_hold;
pub mod premerge_verification;
pub use worktree_ops::{check_runs_still_running, check_suite_passed};
pub use worktree_ops::{rerun_workflow_run, retry_ci_status};
pub use worktree_ops::{REVIEW_HOLD_REASONS, candidate_ci_status, stage_parked, withdraw};
pub use worktree_ops::delivery_ci_pending;
pub use worktree_ops::delivery_tip_ci_conclusion;
pub use worktree_ops::{delivery_tip_ci_reading, standing_ci_reads};
pub(crate) use worktree_ops::{delivery_tip_rust_tests};
pub(crate) use worktree_ops::epic_tip_ci_proof;
pub use worktree_ops::task_delivery_branch_matches;

/// Guidance shared by the public coordination gate and the underlying
/// worktree operation. System A's opt-in configuration is distinct from the
/// factory's own isolation switch, so callers must not be told that one is the
/// gate for the other.
pub(crate) const SYSTEM_A_WORKTREES_DISABLED_MESSAGE: &str = "System A worktrees are disabled by `[worktrees].enabled` in .cas/config.toml.\n\n\
To enable this System-A worktree command, add:\n\n\
[worktrees]\n\
enabled = true\n\n\
Factory isolation worktrees use a separate factory `--worktrees` switch. Existing factory \
worktrees do not enable this System-A command. To create a factory worktree, ask the supervisor \
to run `factory action=spawn_workers isolate=true` for the task. Use `factory \
action=worktree_status` to inspect both systems.";
