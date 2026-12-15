//! Application policies and registries consulted before reclaiming worker targets.

use std::io;
use std::path::Path;

use crate::factory_build_routing::Application;
pub(super) use cas_runtime::agent_liveness::{
    WORKER_STALE_SECS, agent_heartbeat_age_secs, agent_process_is_alive_with,
    evaluate_supervision_liveness,
};

pub(crate) trait TargetCacheHooks {
    type ProcessGroup;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    type Core;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    type Service;

    #[cfg(target_os = "macos")]
    fn live_target_cache_worktrees(
        agents: &dyn cas_store::AgentStore,
        root: &Path,
    ) -> Vec<std::path::PathBuf>;
    fn shutdown_worktree_safety(path: &Path, local: bool, targets: &[String]) -> (String, bool);
    fn process_groups(root: &Path) -> io::Result<Vec<Self::ProcessGroup>>;
    fn group_may_be_live(group: &Self::ProcessGroup) -> bool;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn track_group(
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<Self::ProcessGroup>;
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(super) type CasCore = <Application as TargetCacheHooks>::Core;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(super) type CasService = <Application as TargetCacheHooks>::Service;

pub(super) fn shutdown_worktree_safety(
    path: &Path,
    local: bool,
    targets: &[String],
) -> (String, bool) {
    Application::shutdown_worktree_safety(path, local, targets)
}

pub(super) mod process_groups {
    use super::*;

    type Group = <Application as TargetCacheHooks>::ProcessGroup;

    pub(crate) fn list(root: &Path) -> io::Result<Vec<Group>> {
        Application::process_groups(root)
    }

    pub(crate) fn may_be_live(record: &Group) -> bool {
        Application::group_may_be_live(record)
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn track(root: &Path, worker: &str, session: &str, pgid: u32) -> io::Result<Group> {
        Application::track_group(root, worker, session, pgid)
    }
}
