//! Application bindings for MCP coordination messages and factory operations.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no MCP caller sees the services without it.

use super::factory::daemon::runtime::{
    ci_watch, external_wake, queue_and_events, teams::TeamsManager,
};
use super::factory::{
    self, orphan_gc,
    process_groups::{self, ProcessGroupStatus},
    server_registry,
};
use super::factory::{OperatorReplyPayload, OperatorTurnKind, SessionManager, valid_secret_name};
use crate::mcp::tools::HostValue;
use crate::mcp::tools::service::agent_search_system::message::delivery::{
    MessageDelivery, ReceiptPolicy,
};
use crate::mcp::tools::service::factory_ops::ui_hooks::{
    self, CleanupSummary, FactoryOpsUiHooks, OrphanCandidate, OrphanReport, ReapFuture,
    ReapOutcome, SessionInfo, SessionMetadata, TrackedProcessGroup,
};
use crate::mcp::tools::service::{ServiceUiHooks, install_service_ui_hooks};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Host;

static HOST: Host = Host;

/// Install this application as the MCP service and factory operations host.
/// Loading the library already did.
pub(crate) fn install_message_delivery_host() {
    install_service_ui_hooks(&HOST);
    ui_hooks::install(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_message_delivery_host();
    }
}

impl ServiceUiHooks for Host {
    fn messages(&self) -> &'static MessageDelivery {
        &FACTORY_MESSAGES
    }

    fn receipt_policy(&self) -> &'static ReceiptPolicy {
        &RECEIPT_POLICY
    }

    fn record_supervisor_mcp_call(&self) {
        super::factory::record_supervisor_mcp_call();
    }
}

static RECEIPT_POLICY: ReceiptPolicy = ReceiptPolicy {
    stalled_threshold: queue_and_events::delivery_stalled_threshold_before_abandonment,
    urgent_hold: queue_and_events::URGENT_TOOL_CALL_HOLD,
    urgent_detail: queue_and_events::URGENT_TOOL_CALL_DETAIL,
};

static FACTORY_MESSAGES: MessageDelivery = MessageDelivery {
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
        let body = queue_and_events::teams_body_fallback_text(None, row);
        view.as_ref().unwrap_or(&teams).write_to_inbox(
            &worker.name,
            &row.source,
            &body,
            row.summary.as_deref(),
            None,
        )
    },
    operator_kind: |kind| {
        let kind = match kind {
            "answer" => OperatorTurnKind::Answer,
            "status" => OperatorTurnKind::Status,
            "receipt" => OperatorTurnKind::Receipt,
            "ask" => OperatorTurnKind::Ask,
            "blocker" => OperatorTurnKind::Blocker,
            "secret" => OperatorTurnKind::Secret,
            _ => return None,
        };
        Some(HostValue::new(kind))
    },
    valid_secret_name,
    encode_reply: |reply| {
        let kind = *reply.kind.get::<OperatorTurnKind>().ok_or_else(|| {
            <serde_json::Error as serde::ser::Error>::custom(
                "operator reply kind was not produced by operator_kind",
            )
        })?;
        serde_json::to_string(&OperatorReplyPayload {
            answered_ids: Vec::new(),
            schema_version: 2,
            reply_to: reply.reply_to,
            message: reply.message,
            summary: reply.summary,
            device_id: reply.device_id,
            operator_label: reply.operator_label,
            kind,
            attachments: reply.attachments,
            options: reply.options,
            reply_to_session: reply.reply_to_session,
            task_id: reply.task_id,
        })
    },
};

/// Session metadata crosses as JSON, so every field the MCP layer does not
/// name survives the round trip.
fn metadata_from(metadata: &factory::SessionMetadata) -> serde_json::Result<SessionMetadata> {
    serde_json::from_value(serde_json::to_value(metadata)?)
}

fn metadata_into(metadata: &SessionMetadata) -> serde_json::Result<factory::SessionMetadata> {
    serde_json::from_value(serde_json::to_value(metadata)?)
}

fn group_from(group: process_groups::TrackedProcessGroup) -> TrackedProcessGroup {
    let process_groups::TrackedProcessGroup {
        worker_name,
        factory_session,
        pgid,
        pid_starttime,
        cgroup,
        recorded_at,
    } = group;
    TrackedProcessGroup {
        worker_name,
        factory_session,
        pgid,
        pid_starttime,
        cgroup,
        recorded_at,
    }
}

fn group_into(group: &TrackedProcessGroup) -> process_groups::TrackedProcessGroup {
    let TrackedProcessGroup {
        worker_name,
        factory_session,
        pgid,
        pid_starttime,
        cgroup,
        recorded_at,
    } = group;
    process_groups::TrackedProcessGroup {
        worker_name: worker_name.clone(),
        factory_session: factory_session.clone(),
        pgid: *pgid,
        pid_starttime: *pid_starttime,
        cgroup: cgroup.clone(),
        recorded_at: *recorded_at,
    }
}

fn reap_from(outcome: process_groups::ReapOutcome) -> ReapOutcome {
    match outcome {
        process_groups::ReapOutcome::Reaped => ReapOutcome::Reaped,
        process_groups::ReapOutcome::AlreadyGone => ReapOutcome::AlreadyGone,
        process_groups::ReapOutcome::FingerprintMismatch => ReapOutcome::FingerprintMismatch,
    }
}

fn candidate(pid: u32, disposition: orphan_gc::OrphanDisposition) -> OrphanCandidate {
    OrphanCandidate {
        pid,
        disposition: disposition.label(),
        reapable: disposition.is_reapable(),
    }
}

fn report_from(report: orphan_gc::OrphanReport) -> OrphanReport {
    OrphanReport {
        processes: report
            .processes
            .iter()
            .map(|process| candidate(process.pid, process.disposition))
            .collect(),
        servers: report
            .servers
            .iter()
            .map(|server| candidate(server.record.pid, server.disposition))
            .collect(),
        scan: HostValue::new(report),
    }
}

fn scan_of(report: &OrphanReport) -> Option<&orphan_gc::OrphanReport> {
    report.scan.get::<orphan_gc::OrphanReport>()
}

fn summary_from(summary: orphan_gc::CleanupSummary) -> CleanupSummary {
    let orphan_gc::CleanupSummary {
        killed,
        records_cleared,
        skipped,
        would_kill,
        errors,
    } = summary;
    CleanupSummary {
        killed,
        records_cleared,
        skipped,
        would_kill,
        errors,
    }
}

impl FactoryOpsUiHooks for Host {
    fn metadata_path(&self, session: &str) -> PathBuf {
        factory::metadata_path(session)
    }

    fn decode_session_metadata(&self, raw: &str) -> serde_json::Result<SessionMetadata> {
        metadata_from(&serde_json::from_str::<factory::SessionMetadata>(raw)?)
    }

    fn preferred_epic_id(&self, session: &str) -> Option<String> {
        factory::preferred_epic_id_from_session_metadata_named(session)
    }

    fn worker_holds(&self, session: &str) -> Option<HashSet<String>> {
        factory::worker_holds_from_session_metadata_named(session)
    }

    fn persist_delivery_mode(&self, path: &Path, mode: cas_types::DeliveryMode) -> io::Result<()> {
        factory::persist_session_metadata_delivery_mode_at(path, mode)
    }

    fn persist_worker_hold(&self, path: &Path, worker: &str, held: bool) -> io::Result<()> {
        factory::persist_session_metadata_worker_hold_at(path, worker, held)
    }

    fn running_sessions(&self) -> Vec<SessionInfo> {
        SessionManager::new()
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|session| session.is_running)
            .filter_map(|session| {
                Some(SessionInfo {
                    metadata: metadata_from(&session.metadata).ok()?,
                    name: session.name,
                })
            })
            .collect()
    }

    fn actionable_idle_minutes(&self, session: &str, now: DateTime<Utc>) -> Option<u64> {
        factory::supervisor_progress_from_session_metadata_named(session)
            .map(|(_, tracker)| tracker.actionable_idle_minutes_at(now))
    }

    fn effective_stall_threshold_secs(&self, base: u64, effort: Option<cas_mux::Effort>) -> u64 {
        factory::effective_stall_threshold_secs(base, effort)
    }

    fn daemon_identity_is_live(&self, metadata: &SessionMetadata) -> bool {
        metadata_into(metadata).is_ok_and(|metadata| factory::daemon_identity_is_live(&metadata))
    }

    fn installed_provisioner_build_hash(&self) -> anyhow::Result<String> {
        factory::installed_provisioner_build_hash()
    }

    fn pinned_provisioner_build_hash(&self, session: &str) -> Option<anyhow::Result<String>> {
        factory::pinned_provisioner_build_hash(session)
    }

    fn normalize_external_target_branch<'a>(&self, target: &'a str) -> &'a str {
        ci_watch::normalize_external_target_branch(target)
    }

    fn spawn_worktree_repo_root(
        &self,
        root: &Path,
        repo: &Path,
        task: Option<&str>,
    ) -> Result<PathBuf, String> {
        factory::spawn_worktree_repo_root(root, repo, task)
    }

    fn preflight_spawn_base(
        &self,
        root: &Path,
        repo: &Path,
        task: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Option<String>, String> {
        factory::preflight_spawn_base(root, repo, task, branch)
    }

    fn spawn_brief_note(&self, brief: &str, at: DateTime<Utc>) -> String {
        queue_and_events::spawn_brief_note(brief, at)
    }

    fn enqueue_context_resume_brief(
        &self,
        root: &Path,
        supervisor: &str,
        session: Option<&str>,
        worker: &str,
    ) -> anyhow::Result<Option<i64>> {
        factory::enqueue_context_resume_brief(root, supervisor, session, worker)
    }

    fn orphaned_reminder_count(
        &self,
        root: &Path,
        now: DateTime<Utc>,
        alive: &dyn Fn(&cas_types::Agent) -> bool,
    ) -> usize {
        external_wake::orphaned_reminder_count(root, now, alive)
    }

    fn ensure_worktree_unused_by_shared_servers(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<()> {
        server_registry::ensure_worktree_unused_by_shared_servers(root, path)
    }

    fn kill_process_tree_fingerprinted(
        &self,
        pid: u32,
        starttime: Option<u64>,
    ) -> io::Result<bool> {
        server_registry::kill_process_tree_fingerprinted(pid, starttime)
    }

    fn process_groups(&self, root: &Path) -> io::Result<Vec<TrackedProcessGroup>> {
        Ok(process_groups::list(root)?
            .into_iter()
            .map(group_from)
            .collect())
    }

    fn group_is_live(&self, group: &TrackedProcessGroup) -> bool {
        process_groups::is_live(&group_into(group))
    }

    fn group_is_stale(&self, group: &TrackedProcessGroup) -> bool {
        matches!(
            process_groups::status(&group_into(group)),
            ProcessGroupStatus::Gone | ProcessGroupStatus::FingerprintMismatch
        )
    }

    fn group_is_unverifiable(&self, group: &TrackedProcessGroup) -> bool {
        process_groups::status(&group_into(group)) == ProcessGroupStatus::Unverifiable
    }

    fn group_age(&self, group: &TrackedProcessGroup) -> Duration {
        process_groups::age(&group_into(group))
    }

    fn untrack_group(&self, root: &Path, pgid: u32) -> io::Result<()> {
        process_groups::untrack(root, pgid)
    }

    fn reap_group<'a>(&'a self, root: &'a Path, group: &'a TrackedProcessGroup) -> ReapFuture<'a> {
        let group = group_into(group);
        Box::pin(async move { process_groups::reap(root, &group).await.map(reap_from) })
    }

    fn scan_orphans(
        &self,
        root: &Path,
        sessions: &HashSet<String>,
        protected: &HashSet<u32>,
        worktrees: &HashSet<PathBuf>,
    ) -> OrphanReport {
        report_from(orphan_gc::scan(root, sessions, protected, worktrees))
    }

    fn render_orphans(&self, report: &OrphanReport) -> String {
        scan_of(report).map(orphan_gc::OrphanReport::render).unwrap_or_default()
    }

    fn cleanup_orphans(
        &self,
        root: &Path,
        report: &OrphanReport,
        authorized: bool,
    ) -> CleanupSummary {
        match scan_of(report) {
            Some(scan) => summary_from(orphan_gc::cleanup(root, scan, authorized)),
            None => CleanupSummary {
                errors: vec!["orphan report was not produced by this host's scan".to_string()],
                ..CleanupSummary::default()
            },
        }
    }

    #[cfg(test)]
    fn ensure_sessions_dir(&self) -> io::Result<()> {
        SessionManager::new().ensure_dir()
    }

    #[cfg(test)]
    fn create_metadata(
        &self,
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> SessionMetadata {
        metadata_from(&factory::create_metadata(
            session, pid, supervisor, workers, None, project, None,
        ))
        .expect("factory session metadata encodes")
    }

    #[cfg(all(test, unix))]
    fn provisioner_pin_path(&self, session: &str) -> PathBuf {
        factory::provisioner_pin_path(session)
    }

    #[cfg(test)]
    fn init_team(
        &self,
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
        &self,
        session: &str,
        worker: &str,
        from: &str,
        row: &cas_store::QueuedPrompt,
    ) -> bool {
        let body = queue_and_events::teams_body_fallback_text(None, row);
        TeamsManager::new(session).inbox_has_unread_copy(worker, from, &body)
    }

    #[cfg(test)]
    fn worker_spawn_prompt(
        &self,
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
        &self,
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> io::Result<TrackedProcessGroup> {
        process_groups::track(root, worker, session, pgid).map(group_from)
    }

    #[cfg(all(test, target_os = "linux"))]
    fn parent_alive(&self, pid: u32) -> bool {
        orphan_gc::parent_state(pid) == orphan_gc::ParentState::Alive
    }
}

/// cas-e06d: every operator kind the coordination schema publishes maps to a
/// Commander wire kind.
#[test]
fn every_published_operator_kind_has_a_wire_kind() {
    use crate::mcp::tools::service::agent_search_system::message::OPERATOR_MESSAGE_KINDS;
    for kind in OPERATOR_MESSAGE_KINDS {
        assert!((FACTORY_MESSAGES.operator_kind)(kind).is_some(), "{kind}");
    }
}
