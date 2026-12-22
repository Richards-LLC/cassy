//! Factory services supplied by the application: what starts, stops or spawns.
//! The records they act on come from `cas-sessions`.

#[cfg(any(test, feature = "test-support"))]
use cas_delivery::factory_wire::protocol::SessionMetadata;
use cas_sessions::{orphan_gc::OrphanReport, process_groups::TrackedProcessGroup};
use chrono::{DateTime, Utc};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;

pub struct Application;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapOutcome {
    Reaped,
    AlreadyGone,
    FingerprintMismatch,
}

/// Result of an orphan cleanup pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub killed: Vec<u32>,
    pub records_cleared: Vec<String>,
    pub skipped: usize,
    pub would_kill: usize,
    pub errors: Vec<String>,
}

pub type ReapFuture<'a> = Pin<Box<dyn Future<Output = io::Result<ReapOutcome>> + Send + 'a>>;

pub trait FactoryOpsUiHooks: std::any::Any + Send + Sync {
    fn normalize_external_target_branch<'a>(&self, target: &'a str) -> &'a str;
    fn spawn_worktree_repo_root(
        &self,
        root: &Path,
        repo: &Path,
        task: Option<&str>,
    ) -> Result<PathBuf, String>;
    fn preflight_spawn_base(
        &self,
        root: &Path,
        repo: &Path,
        task: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Option<String>, String>;
    fn spawn_brief_note(&self, brief: &str, at: DateTime<Utc>) -> String;
    fn enqueue_context_resume_brief(
        &self,
        root: &Path,
        supervisor: &str,
        session: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<Option<i64>>;
    fn orphaned_reminder_count(
        &self,
        root: &Path,
        now: DateTime<Utc>,
        alive: &dyn Fn(&cas_types::Agent) -> bool,
    ) -> usize;

    fn kill_process_tree_fingerprinted(&self, pid: u32, starttime: Option<u64>)
    -> io::Result<bool>;
    fn reap_group<'a>(&'a self, root: &'a Path, group: &'a TrackedProcessGroup) -> ReapFuture<'a>;

    fn cleanup_orphans(&self, root: &Path, report: &OrphanReport, authorized: bool)
    -> CleanupSummary;

    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn create_metadata(
        &self,
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> SessionMetadata {
        unreachable!("the cas application implements this test hook")
    }
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn init_team(
        &self,
        session: &str,
        workers: &[String],
        project: &Path,
        supervisor: &str,
    ) -> anyhow::Result<()> {
        unreachable!("the cas application implements this test hook")
    }
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn inbox_has_unread_copy(
        &self,
        session: &str,
        worker: &str,
        from: &str,
        row: &cas_store::QueuedPrompt,
    ) -> bool {
        unreachable!("the cas application implements this test hook")
    }
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn worker_spawn_prompt(
        &self,
        root: &Path,
        worker: &str,
        task: &str,
        title: &str,
        cli: cas_mux::SupervisorCli,
        review: Option<&str>,
    ) -> String {
        unreachable!("the cas application implements this test hook")
    }
    #[cfg(all(any(test, feature = "test-support"), unix))]
    #[allow(unused_variables)]
    fn track_group(
        &self,
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<TrackedProcessGroup> {
        unreachable!("the cas application implements this test hook")
    }
}

static HOST: OnceLock<&'static dyn FactoryOpsUiHooks> = OnceLock::new();

/// Install the application's factory services. Installing the same host
/// again is a no-op; a different host is refused.
pub fn install(host: &'static dyn FactoryOpsUiHooks) {
    let installed = *HOST.get_or_init(|| host);
    crate::host::refuse_a_different_host(installed, host, "Cassy factory operations UI");
}

fn host() -> &'static dyn FactoryOpsUiHooks {
    *HOST
        .get()
        .expect("Cassy factory operations UI host is not installed")
}

impl Application {
    pub const REAPED: ReapOutcome = ReapOutcome::Reaped;
    pub(crate) const FINGERPRINT_MISMATCH: ReapOutcome = ReapOutcome::FingerprintMismatch;

    pub(crate) fn normalize_external_target_branch(target: &str) -> &str {
        host().normalize_external_target_branch(target)
    }

    pub(crate) fn spawn_worktree_repo_root(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
    ) -> Result<PathBuf, String> {
        host().spawn_worktree_repo_root(root, repo, task)
    }

    pub(crate) fn preflight_spawn_base(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Option<String>, String> {
        host().preflight_spawn_base(root, repo, task, branch)
    }

    pub(crate) fn spawn_brief_note(brief: &str, at: DateTime<Utc>) -> String {
        host().spawn_brief_note(brief, at)
    }

    pub fn enqueue_context_resume_brief(
        root: &Path,
        supervisor: &str,
        session: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<Option<i64>> {
        host().enqueue_context_resume_brief(root, supervisor, session, worker)
    }

    pub(crate) fn orphaned_reminder_count(
        root: &Path,
        now: DateTime<Utc>,
        alive: &dyn Fn(&cas_types::Agent) -> bool,
    ) -> usize {
        host().orphaned_reminder_count(root, now, alive)
    }

    pub(crate) fn kill_process_tree_fingerprinted(
        pid: u32,
        starttime: Option<u64>,
    ) -> io::Result<bool> {
        host().kill_process_tree_fingerprinted(pid, starttime)
    }

    pub async fn reap_group(
        root: &Path,
        group: &TrackedProcessGroup,
    ) -> io::Result<ReapOutcome> {
        host().reap_group(root, group).await
    }

    pub fn cleanup_orphans(
        root: &Path,
        report: &OrphanReport,
        authorized: bool,
    ) -> CleanupSummary {
        host().cleanup_orphans(root, report, authorized)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn create_metadata(
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> SessionMetadata {
        host().create_metadata(session, pid, supervisor, workers, project)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn init_team(
        session: &str,
        workers: &[String],
        project: &Path,
        supervisor: &str,
    ) -> anyhow::Result<()> {
        host().init_team(session, workers, project, supervisor)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn inbox_has_unread_copy(
        session: &str,
        worker: &str,
        from: &str,
        row: &cas_store::QueuedPrompt,
    ) -> bool {
        host().inbox_has_unread_copy(session, worker, from, row)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn worker_spawn_prompt(
        root: &Path,
        worker: &str,
        task: &str,
        title: &str,
        cli: cas_mux::SupervisorCli,
        review: Option<&str>,
    ) -> String {
        host().worker_spawn_prompt(root, worker, task, title, cli, review)
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn track_group(
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<TrackedProcessGroup> {
        host().track_group(root, worker, session, pgid)
    }

}
