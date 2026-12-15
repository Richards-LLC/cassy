//! Application policies and registries consulted before reclaiming worker targets.

use std::io;
use std::path::Path;

use crate::factory_build_routing::Application;
pub(super) use cas_runtime::agent_liveness::{
    WORKER_STALE_SECS, agent_heartbeat_age_secs, agent_process_is_alive_with,
    evaluate_supervision_liveness,
};

pub trait TargetCacheHooks {
    #[cfg(target_os = "macos")]
    fn live_target_cache_worktrees(
        &self,
        agents: &dyn cas_store::AgentStore,
        root: &Path,
    ) -> Vec<std::path::PathBuf>;
    fn shutdown_worktree_safety(&self, path: &Path, local: bool, targets: &[String]) -> (String, bool);
    fn process_groups(&self, root: &Path) -> io::Result<Vec<Box<dyn ProcessGroup>>>;
}

/// A worker process group the application's registry tracks.
pub trait ProcessGroup {
    /// The worker the group was tracked for.
    fn worker_name(&self) -> &str;
    /// Whether the group may still be live.
    fn may_be_live(&self) -> bool;
}

pub(super) fn shutdown_worktree_safety(
    path: &Path,
    local: bool,
    targets: &[String],
) -> (String, bool) {
    Application.shutdown_worktree_safety(path, local, targets)
}

pub(super) mod process_groups {
    use super::*;

    pub fn list(root: &Path) -> io::Result<Vec<Box<dyn ProcessGroup>>> {
        Application.process_groups(root)
    }
}
