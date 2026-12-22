//! Application bindings for MCP coordination messages and factory operations.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no MCP caller sees the services without it.

use super::factory::daemon::runtime::{
    ci_watch, external_wake, queue_and_events, teams::TeamsManager,
};
use super::factory::{
    self, orphan_gc, process_groups, server_registry,
};
use crate::mcp::tools::service::agent_search_system::message::delivery::{
    MessageDelivery, ReceiptPolicy,
};
use crate::mcp::tools::service::factory_ops::ui_hooks::{
    self, CleanupSummary, FactoryOpsUiHooks, ReapFuture, ReapOutcome,
};
use cas_sessions::{orphan_gc::OrphanReport, process_groups::TrackedProcessGroup};
use crate::mcp::tools::service::{ServiceUiHooks, install_service_ui_hooks};
use chrono::{DateTime, Utc};
use std::io;
use std::path::{Path, PathBuf};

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
}

static RECEIPT_POLICY: ReceiptPolicy = ReceiptPolicy {
    stalled_threshold: queue_and_events::delivery_stalled_threshold_before_abandonment,
    urgent_hold: queue_and_events::URGENT_TOOL_CALL_HOLD,
    urgent_detail: queue_and_events::URGENT_TOOL_CALL_DETAIL,
};

static FACTORY_MESSAGES: MessageDelivery = MessageDelivery {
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
};

fn reap_from(outcome: process_groups::ReapOutcome) -> ReapOutcome {
    match outcome {
        process_groups::ReapOutcome::Reaped => ReapOutcome::Reaped,
        process_groups::ReapOutcome::AlreadyGone => ReapOutcome::AlreadyGone,
        process_groups::ReapOutcome::FingerprintMismatch => ReapOutcome::FingerprintMismatch,
    }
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

    fn kill_process_tree_fingerprinted(
        &self,
        pid: u32,
        starttime: Option<u64>,
    ) -> io::Result<bool> {
        server_registry::kill_process_tree_fingerprinted(pid, starttime)
    }

    fn reap_group<'a>(&'a self, root: &'a Path, group: &'a TrackedProcessGroup) -> ReapFuture<'a> {
        Box::pin(async move { process_groups::reap(root, group).await.map(reap_from) })
    }

    fn cleanup_orphans(
        &self,
        root: &Path,
        report: &OrphanReport,
        authorized: bool,
    ) -> CleanupSummary {
        summary_from(orphan_gc::cleanup(root, report, authorized))
    }

    #[cfg(test)]
    fn create_metadata(
        &self,
        session: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        project: Option<&str>,
    ) -> factory::SessionMetadata {
        factory::create_metadata(session, pid, supervisor, workers, None, project, None)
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
        process_groups::track(root, worker, session, pgid)
    }
}
