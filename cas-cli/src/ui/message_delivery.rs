//! Application bindings for MCP coordination messages and factory operations.

use super::factory::daemon::runtime::{
    ci_watch, external_wake, queue_and_events, teams::TeamsManager,
};
use super::factory::{
    self, orphan_gc,
    process_groups::{self, ProcessGroupStatus},
    server_registry,
};
use super::factory::{OperatorReplyPayload, OperatorTurnKind, SessionManager, valid_secret_name};
use crate::mcp::tools::service::agent_search_system::message::delivery::{
    MessageDelivery, ReceiptPolicy,
};
use crate::mcp::tools::service::factory_ops::ui_hooks::{Application, FactoryOpsUiHooks};
use crate::mcp::tools::service::{Application as ServiceApplication, ServiceUiHooks};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

impl ServiceUiHooks for ServiceApplication {
    type OperatorKind = OperatorTurnKind;

    const MESSAGES: &'static FactoryMessages = &FACTORY_MESSAGES;
    const RECEIPT_POLICY: ReceiptPolicy = self::RECEIPT_POLICY;

    fn record_supervisor_mcp_call() {
        super::factory::record_supervisor_mcp_call();
    }
}

pub(crate) type FactoryMessages = MessageDelivery<OperatorTurnKind>;

pub(crate) const RECEIPT_POLICY: ReceiptPolicy = ReceiptPolicy {
    stalled_threshold: queue_and_events::delivery_stalled_threshold_before_abandonment,
    urgent_hold: queue_and_events::URGENT_TOOL_CALL_HOLD,
    urgent_detail: queue_and_events::URGENT_TOOL_CALL_DETAIL,
};

pub(crate) static FACTORY_MESSAGES: FactoryMessages = MessageDelivery {
    session_targets: |supervisor| {
        let sessions = SessionManager::new().list_sessions()?;
        let Some(session) = sessions
            .into_iter()
            .find(|s| s.metadata.supervisor.name == supervisor)
        else {
            return Ok(Vec::new());
        };
        let mut targets = vec![supervisor.to_owned(), "all_workers".to_owned()];
        targets.extend(session.metadata.workers.iter().map(|w| w.name.clone()));
        targets.sort();
        targets.dedup();
        Ok(targets)
    },
    write_recovery: |session, worker, row| {
        let teams = TeamsManager::new(session);
        let config_dir = worker
            .metadata
            .get("worker_account_dir")
            .map(String::as_str);
        let view = teams.view_for_config_dir(config_dir);
        let body = queue_and_events::teams_body_fallback_text(row);
        view.as_ref().unwrap_or(&teams).write_to_inbox(
            &worker.name,
            &row.source,
            &body,
            row.summary.as_deref(),
            None,
        )
    },
    operator_kind: |kind| match kind {
        "answer" => Some(OperatorTurnKind::Answer),
        "status" => Some(OperatorTurnKind::Status),
        "receipt" => Some(OperatorTurnKind::Receipt),
        "ask" => Some(OperatorTurnKind::Ask),
        "blocker" => Some(OperatorTurnKind::Blocker),
        "secret" => Some(OperatorTurnKind::Secret),
        _ => None,
    },
    valid_secret_name,
    encode_reply: |reply| {
        serde_json::to_string(&OperatorReplyPayload {
            schema_version: 2,
            reply_to: reply.reply_to,
            message: reply.message,
            summary: reply.summary,
            device_id: reply.device_id,
            operator_label: reply.operator_label,
            kind: reply.kind,
            attachments: reply.attachments,
            options: reply.options,
            reply_to_session: reply.reply_to_session,
            task_id: reply.task_id,
        })
    },
};

impl FactoryOpsUiHooks for Application {
    type SessionMetadata = factory::SessionMetadata;
    type SessionInfo = factory::SessionInfo;
    type TrackedProcessGroup = process_groups::TrackedProcessGroup;
    type ReapOutcome = process_groups::ReapOutcome;
    type OrphanReport = orphan_gc::OrphanReport;
    type CleanupSummary = orphan_gc::CleanupSummary;
    #[cfg(all(test, target_os = "linux"))]
    type OrphanProcess = orphan_gc::OrphanProcess;

    const REAPED: Self::ReapOutcome = process_groups::ReapOutcome::Reaped;
    const FINGERPRINT_MISMATCH: Self::ReapOutcome =
        process_groups::ReapOutcome::FingerprintMismatch;

    fn metadata_path(session: &str) -> PathBuf {
        factory::metadata_path(session)
    }

    fn preferred_epic_id(session: &str) -> Option<String> {
        factory::preferred_epic_id_from_session_metadata_named(session)
    }

    fn worker_holds(session: &str) -> Option<HashSet<String>> {
        factory::worker_holds_from_session_metadata_named(session)
    }

    fn persist_delivery_mode(path: &Path, mode: cas_types::DeliveryMode) -> io::Result<()> {
        factory::persist_session_metadata_delivery_mode_at(path, mode)
    }

    fn persist_worker_hold(path: &Path, worker: &str, held: bool) -> io::Result<()> {
        factory::persist_session_metadata_worker_hold_at(path, worker, held)
    }

    fn running_sessions() -> impl Iterator<Item = Self::SessionInfo> {
        SessionManager::new()
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|session| session.is_running)
    }

    fn actionable_idle_minutes(session: &str, now: DateTime<Utc>) -> Option<u64> {
        factory::supervisor_progress_from_session_metadata_named(session)
            .map(|(_, tracker)| tracker.actionable_idle_minutes_at(now))
    }

    fn effective_stall_threshold_secs(base: u64, effort: Option<cas_mux::Effort>) -> u64 {
        factory::effective_stall_threshold_secs(base, effort)
    }

    fn daemon_identity_is_live(metadata: &Self::SessionMetadata) -> bool {
        factory::daemon_identity_is_live(metadata)
    }

    fn installed_provisioner_build_hash() -> anyhow::Result<String> {
        factory::installed_provisioner_build_hash()
    }

    fn pinned_provisioner_build_hash(session: &str) -> Option<anyhow::Result<String>> {
        factory::pinned_provisioner_build_hash(session)
    }

    fn normalize_external_target_branch(target: &str) -> &str {
        ci_watch::normalize_external_target_branch(target)
    }

    fn spawn_worktree_repo_root(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
    ) -> Result<PathBuf, String> {
        factory::spawn_worktree_repo_root(root, repo, task)
    }

    fn preflight_spawn_base(
        root: &Path,
        repo: &Path,
        task: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Option<String>, String> {
        factory::preflight_spawn_base(root, repo, task, branch)
    }

    fn spawn_brief_note(brief: &str, at: DateTime<Utc>) -> String {
        queue_and_events::spawn_brief_note(brief, at)
    }

    fn enqueue_context_resume_brief(
        root: &Path,
        supervisor: &str,
        session: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<Option<i64>> {
        factory::enqueue_context_resume_brief(root, supervisor, session, worker)
    }

    fn orphaned_reminder_count(
        root: &Path,
        now: DateTime<Utc>,
        alive: &dyn Fn(&cas_types::Agent) -> bool,
    ) -> usize {
        external_wake::orphaned_reminder_count(root, now, alive)
    }

    fn ensure_worktree_unused_by_shared_servers(root: &Path, path: &Path) -> io::Result<()> {
        server_registry::ensure_worktree_unused_by_shared_servers(root, path)
    }

    fn kill_process_tree_fingerprinted(pid: u32, starttime: Option<u64>) -> io::Result<bool> {
        server_registry::kill_process_tree_fingerprinted(pid, starttime)
    }

    fn process_groups(root: &Path) -> io::Result<Vec<Self::TrackedProcessGroup>> {
        process_groups::list(root)
    }

    fn group_is_live(group: &Self::TrackedProcessGroup) -> bool {
        process_groups::is_live(group)
    }

    fn group_is_stale(group: &Self::TrackedProcessGroup) -> bool {
        matches!(
            process_groups::status(group),
            ProcessGroupStatus::Gone | ProcessGroupStatus::FingerprintMismatch
        )
    }

    fn group_is_unverifiable(group: &Self::TrackedProcessGroup) -> bool {
        process_groups::status(group) == ProcessGroupStatus::Unverifiable
    }

    fn group_age(group: &Self::TrackedProcessGroup) -> Duration {
        process_groups::age(group)
    }

    fn untrack_group(root: &Path, pgid: u32) -> io::Result<()> {
        process_groups::untrack(root, pgid)
    }

    async fn reap_group(
        root: &Path,
        group: &Self::TrackedProcessGroup,
    ) -> io::Result<Self::ReapOutcome> {
        process_groups::reap(root, group).await
    }

    fn scan_orphans(
        root: &Path,
        sessions: &HashSet<String>,
        protected: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> Self::OrphanReport {
        orphan_gc::scan(root, sessions, protected, worktrees)
    }

    fn reapable_count(report: &Self::OrphanReport) -> usize {
        report.reapable_count()
    }

    fn render_orphans(report: &Self::OrphanReport) -> String {
        report.render()
    }

    fn orphans_empty(report: &Self::OrphanReport) -> bool {
        report.is_empty()
    }

    fn cleanup_orphans(
        root: &Path,
        report: &Self::OrphanReport,
        authorized: bool,
    ) -> Self::CleanupSummary {
        orphan_gc::cleanup(root, report, authorized)
    }

    #[cfg(test)]
    fn ensure_sessions_dir() -> io::Result<()> {
        SessionManager::new().ensure_dir()
    }

    #[cfg(test)]
    fn create_metadata(
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> Self::SessionMetadata {
        factory::create_metadata(session, pid, supervisor, workers, None, project, None)
    }

    #[cfg(all(test, unix))]
    fn provisioner_pin_path(session: &str) -> PathBuf {
        factory::provisioner_pin_path(session)
    }

    #[cfg(test)]
    fn init_team(
        session: &str,
        workers: &[String],
        project: &Path,
        supervisor: &str,
    ) -> anyhow::Result<()> {
        TeamsManager::new(session).init_team_config(
            workers,
            project,
            &Default::default(),
            supervisor,
        )
    }

    #[cfg(test)]
    fn inbox_has_unread_copy(
        session: &str,
        worker: &str,
        from: &str,
        row: &cas_store::QueuedPrompt,
    ) -> bool {
        let body = queue_and_events::teams_body_fallback_text(row);
        TeamsManager::new(session).inbox_has_unread_copy(worker, from, &body)
    }

    #[cfg(test)]
    fn worker_spawn_prompt(
        root: &Path,
        worker: &str,
        task: &str,
        title: &str,
        cli: cas_mux::SupervisorCli,
        review: Option<&str>,
    ) -> String {
        queue_and_events::worker_spawn_prompt(root, worker, task, title, cli, review)
    }

    #[cfg(all(test, unix))]
    fn track_group(
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<Self::TrackedProcessGroup> {
        process_groups::track(root, worker, session, pgid)
    }

    #[cfg(all(test, target_os = "linux"))]
    fn parent_alive(pid: u32) -> bool {
        orphan_gc::parent_state(pid) == orphan_gc::ParentState::Alive
    }

    #[cfg(all(test, target_os = "linux"))]
    fn is_reapable(process: &Self::OrphanProcess) -> bool {
        process.disposition.is_reapable()
    }
}
