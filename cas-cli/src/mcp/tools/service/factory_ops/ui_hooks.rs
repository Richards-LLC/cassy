//! Factory services supplied by the application. Associated types keep session
//! and process records intact across reads, identity checks and cleanup.

use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) struct Application;

pub(super) type SessionMetadata = <Application as FactoryOpsUiHooks>::SessionMetadata;
pub(super) type TrackedProcessGroup = <Application as FactoryOpsUiHooks>::TrackedProcessGroup;
pub(super) type OrphanReport = <Application as FactoryOpsUiHooks>::OrphanReport;

pub(crate) trait FactoryOpsUiHooks {
    type SessionMetadata;
    type SessionInfo;
    type TrackedProcessGroup;
    type ReapOutcome: PartialEq;
    type OrphanReport;
    type CleanupSummary;
    #[cfg(all(test, target_os = "linux"))]
    type OrphanProcess;

    const REAPED: Self::ReapOutcome;
    const FINGERPRINT_MISMATCH: Self::ReapOutcome;

    fn metadata_path(session: &str) -> PathBuf;
    fn preferred_epic_id(session: &str) -> Option<String>;
    fn worker_holds(session: &str) -> Option<HashSet<String>>;
    fn persist_delivery_mode(path: &Path, mode: cas_types::DeliveryMode) -> io::Result<()>;
    fn persist_worker_hold(path: &Path, worker: &str, held: bool) -> io::Result<()>;
    fn running_sessions() -> impl Iterator<Item = Self::SessionInfo>;
    fn actionable_idle_minutes(session: &str, now: DateTime<Utc>) -> Option<u64>;
    fn effective_stall_threshold_secs(base: u64, effort: Option<cas_mux::Effort>) -> u64;

    fn daemon_identity_is_live(metadata: &Self::SessionMetadata) -> bool;
    fn installed_provisioner_build_hash() -> anyhow::Result<String>;
    fn pinned_provisioner_build_hash(session: &str) -> Option<anyhow::Result<String>>;
    fn normalize_external_target_branch(target: &str) -> &str;
    fn spawn_worktree_repo_root(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
    ) -> Result<PathBuf, String>;
    fn preflight_spawn_base(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Option<String>, String>;
    fn spawn_brief_note(brief: &str, at: DateTime<Utc>) -> String;
    fn enqueue_context_resume_brief(
        root: &Path,
        supervisor: &str,
        session: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<Option<i64>>;
    fn orphaned_reminder_count(
        root: &Path,
        now: DateTime<Utc>,
        alive: &dyn Fn(&cas_types::Agent) -> bool,
    ) -> usize;

    fn ensure_worktree_unused_by_shared_servers(root: &Path, path: &Path) -> io::Result<()>;
    fn kill_process_tree_fingerprinted(pid: u32, starttime: Option<u64>) -> io::Result<bool>;
    fn process_groups(root: &Path) -> io::Result<Vec<Self::TrackedProcessGroup>>;
    fn group_is_live(group: &Self::TrackedProcessGroup) -> bool;
    fn group_is_stale(group: &Self::TrackedProcessGroup) -> bool;
    fn group_is_unverifiable(group: &Self::TrackedProcessGroup) -> bool;
    fn group_age(group: &Self::TrackedProcessGroup) -> Duration;
    fn untrack_group(root: &Path, pgid: u32) -> io::Result<()>;
    async fn reap_group(
        root: &Path,
        group: &Self::TrackedProcessGroup,
    ) -> io::Result<Self::ReapOutcome>;

    fn scan_orphans(
        root: &Path,
        sessions: &HashSet<String>,
        protected: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> Self::OrphanReport;
    fn reapable_count(report: &Self::OrphanReport) -> usize;
    fn render_orphans(report: &Self::OrphanReport) -> String;
    fn orphans_empty(report: &Self::OrphanReport) -> bool;
    fn cleanup_orphans(
        root: &Path,
        report: &Self::OrphanReport,
        authorized: bool,
    ) -> Self::CleanupSummary;

    #[cfg(test)]
    fn ensure_sessions_dir() -> io::Result<()>;
    #[cfg(test)]
    fn create_metadata(
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> Self::SessionMetadata;
    #[cfg(all(test, unix))]
    fn provisioner_pin_path(session: &str) -> PathBuf;
    #[cfg(test)]
    fn init_team(
        session: &str,
        workers: &[String],
        project: &Path,
        supervisor: &str,
    ) -> anyhow::Result<()>;
    #[cfg(test)]
    fn inbox_has_unread_copy(
        session: &str,
        worker: &str,
        from: &str,
        row: &cas_store::QueuedPrompt,
    ) -> bool;
    #[cfg(test)]
    fn worker_spawn_prompt(
        root: &Path,
        worker: &str,
        task: &str,
        title: &str,
        cli: cas_mux::SupervisorCli,
        review: Option<&str>,
    ) -> String;
    #[cfg(all(test, unix))]
    fn track_group(
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<Self::TrackedProcessGroup>;
    #[cfg(all(test, target_os = "linux"))]
    fn parent_alive(pid: u32) -> bool;
    #[cfg(all(test, target_os = "linux"))]
    fn is_reapable(process: &Self::OrphanProcess) -> bool;
}
