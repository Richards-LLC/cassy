//! Factory services supplied by the application. The MCP layer owns the
//! session and process records it reads; the host converts its own records
//! into these and keeps whatever it alone reads in an opaque [`HostValue`].

use crate::tools::HostValue;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

pub struct Application;

/// A factory session's metadata file. Fields the MCP layer does not read stay
/// in `rest`, so writing a decoded record back loses nothing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub daemon_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_build_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid_starttime: Option<u64>,
    pub workers: Vec<AgentInfo>,
    pub epic_id: Option<String>,
    #[serde(default)]
    pub pinned_epic_id: Option<String>,
    #[serde(default)]
    pub delivery_mode: cas_types::DeliveryMode,
    #[serde(default)]
    pub project_dir: Option<String>,
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

/// One agent recorded in session metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AgentInfo {
    pub name: String,
    pub pid: Option<u32>,
    pub worktree_path: Option<String>,
}

/// A running factory session.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub name: String,
    pub metadata: SessionMetadata,
}

/// A worker's tracked process group, as persisted in the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedProcessGroup {
    pub worker_name: String,
    pub factory_session: String,
    pub pgid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_starttime: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<PathBuf>,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapOutcome {
    Reaped,
    AlreadyGone,
    FingerprintMismatch,
}

/// An orphan scan. `scan` is the host's own report, which rendering and
/// cleanup read back so each kill revalidates the host's fingerprint.
pub struct OrphanReport {
    pub processes: Vec<OrphanCandidate>,
    pub servers: Vec<OrphanCandidate>,
    pub scan: HostValue,
}

/// One orphan candidate and what GC may do with it. The GC tests read `pid`
/// and `disposition`; the counts read `reapable`.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct OrphanCandidate {
    pub pid: u32,
    pub disposition: &'static str,
    pub reapable: bool,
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
    fn metadata_path(&self, session: &str) -> PathBuf;
    /// Decode a metadata file as strictly as the host does.
    fn decode_session_metadata(&self, raw: &str) -> serde_json::Result<SessionMetadata>;
    fn preferred_epic_id(&self, session: &str) -> Option<String>;
    fn worker_holds(&self, session: &str) -> Option<HashSet<String>>;
    fn persist_delivery_mode(&self, path: &Path, mode: cas_types::DeliveryMode) -> io::Result<()>;
    fn persist_worker_hold(&self, path: &Path, worker: &str, held: bool) -> io::Result<()>;
    fn running_sessions(&self) -> Vec<SessionInfo>;
    fn actionable_idle_minutes(&self, session: &str, now: DateTime<Utc>) -> Option<u64>;
    fn effective_stall_threshold_secs(&self, base: u64, effort: Option<cas_mux::Effort>) -> u64;

    fn daemon_identity_is_live(&self, metadata: &SessionMetadata) -> bool;
    fn installed_provisioner_build_hash(&self) -> anyhow::Result<String>;
    fn pinned_provisioner_build_hash(&self, session: &str) -> Option<anyhow::Result<String>>;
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

    fn ensure_worktree_unused_by_shared_servers(&self, root: &Path, path: &Path)
    -> io::Result<()>;
    fn kill_process_tree_fingerprinted(&self, pid: u32, starttime: Option<u64>)
    -> io::Result<bool>;
    fn process_groups(&self, root: &Path) -> io::Result<Vec<TrackedProcessGroup>>;
    fn group_is_live(&self, group: &TrackedProcessGroup) -> bool;
    fn group_is_stale(&self, group: &TrackedProcessGroup) -> bool;
    fn group_is_unverifiable(&self, group: &TrackedProcessGroup) -> bool;
    fn group_age(&self, group: &TrackedProcessGroup) -> Duration;
    fn untrack_group(&self, root: &Path, pgid: u32) -> io::Result<()>;
    fn reap_group<'a>(&'a self, root: &'a Path, group: &'a TrackedProcessGroup) -> ReapFuture<'a>;

    fn scan_orphans(
        &self,
        root: &Path,
        sessions: &HashSet<String>,
        protected: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> OrphanReport;
    fn render_orphans(&self, report: &OrphanReport) -> String;
    fn cleanup_orphans(&self, root: &Path, report: &OrphanReport, authorized: bool)
    -> CleanupSummary;

    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn ensure_sessions_dir(&self) -> io::Result<()> {
        unreachable!("the cas application implements this test hook")
    }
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
    #[cfg(all(any(test, feature = "test-support"), unix))]
    #[allow(unused_variables)]
    fn provisioner_pin_path(&self, session: &str) -> PathBuf {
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
    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    #[allow(unused_variables)]
    fn parent_alive(&self, pid: u32) -> bool {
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
    pub(crate) const REAPED: ReapOutcome = ReapOutcome::Reaped;
    pub(crate) const FINGERPRINT_MISMATCH: ReapOutcome = ReapOutcome::FingerprintMismatch;

    pub fn metadata_path(session: &str) -> PathBuf {
        host().metadata_path(session)
    }

    pub(crate) fn decode_session_metadata(raw: &str) -> serde_json::Result<SessionMetadata> {
        host().decode_session_metadata(raw)
    }

    pub(crate) fn preferred_epic_id(session: &str) -> Option<String> {
        host().preferred_epic_id(session)
    }

    pub(crate) fn worker_holds(session: &str) -> Option<HashSet<String>> {
        host().worker_holds(session)
    }

    pub(crate) fn persist_delivery_mode(
        path: &Path,
        mode: cas_types::DeliveryMode,
    ) -> io::Result<()> {
        host().persist_delivery_mode(path, mode)
    }

    pub(crate) fn persist_worker_hold(path: &Path, worker: &str, held: bool) -> io::Result<()> {
        host().persist_worker_hold(path, worker, held)
    }

    pub(crate) fn running_sessions() -> impl Iterator<Item = SessionInfo> {
        host().running_sessions().into_iter()
    }

    pub(crate) fn actionable_idle_minutes(session: &str, now: DateTime<Utc>) -> Option<u64> {
        host().actionable_idle_minutes(session, now)
    }

    pub(crate) fn effective_stall_threshold_secs(
        base: u64,
        effort: Option<cas_mux::Effort>,
    ) -> u64 {
        host().effective_stall_threshold_secs(base, effort)
    }

    pub(crate) fn daemon_identity_is_live(metadata: &SessionMetadata) -> bool {
        host().daemon_identity_is_live(metadata)
    }

    pub(crate) fn installed_provisioner_build_hash() -> anyhow::Result<String> {
        host().installed_provisioner_build_hash()
    }

    pub(crate) fn pinned_provisioner_build_hash(session: &str) -> Option<anyhow::Result<String>> {
        host().pinned_provisioner_build_hash(session)
    }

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

    pub(crate) fn ensure_worktree_unused_by_shared_servers(
        root: &Path,
        path: &Path,
    ) -> io::Result<()> {
        host().ensure_worktree_unused_by_shared_servers(root, path)
    }

    pub(crate) fn kill_process_tree_fingerprinted(
        pid: u32,
        starttime: Option<u64>,
    ) -> io::Result<bool> {
        host().kill_process_tree_fingerprinted(pid, starttime)
    }

    pub(crate) fn process_groups(root: &Path) -> io::Result<Vec<TrackedProcessGroup>> {
        host().process_groups(root)
    }

    pub(crate) fn group_is_live(group: &TrackedProcessGroup) -> bool {
        host().group_is_live(group)
    }

    pub(crate) fn group_is_stale(group: &TrackedProcessGroup) -> bool {
        host().group_is_stale(group)
    }

    pub(crate) fn group_is_unverifiable(group: &TrackedProcessGroup) -> bool {
        host().group_is_unverifiable(group)
    }

    pub(crate) fn group_age(group: &TrackedProcessGroup) -> Duration {
        host().group_age(group)
    }

    pub(crate) fn untrack_group(root: &Path, pgid: u32) -> io::Result<()> {
        host().untrack_group(root, pgid)
    }

    pub(crate) async fn reap_group(
        root: &Path,
        group: &TrackedProcessGroup,
    ) -> io::Result<ReapOutcome> {
        host().reap_group(root, group).await
    }

    pub(crate) fn scan_orphans(
        root: &Path,
        sessions: &HashSet<String>,
        protected: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> OrphanReport {
        host().scan_orphans(root, sessions, protected, worktrees)
    }

    pub(crate) fn reapable_count(report: &OrphanReport) -> usize {
        report
            .processes
            .iter()
            .chain(&report.servers)
            .filter(|candidate| candidate.reapable)
            .count()
    }

    pub(crate) fn render_orphans(report: &OrphanReport) -> String {
        host().render_orphans(report)
    }

    pub(crate) fn orphans_empty(report: &OrphanReport) -> bool {
        report.processes.is_empty() && report.servers.is_empty()
    }

    pub(crate) fn cleanup_orphans(
        root: &Path,
        report: &OrphanReport,
        authorized: bool,
    ) -> CleanupSummary {
        host().cleanup_orphans(root, report, authorized)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn ensure_sessions_dir() -> io::Result<()> {
        host().ensure_sessions_dir()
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

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn provisioner_pin_path(session: &str) -> PathBuf {
        host().provisioner_pin_path(session)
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

    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    pub fn parent_alive(pid: u32) -> bool {
        host().parent_alive(pid)
    }

    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    pub fn is_reapable(process: &OrphanCandidate) -> bool {
        process.reapable
    }
}
