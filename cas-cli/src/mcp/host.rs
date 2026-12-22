//! Bind the MCP server to the application: the host its hook, fleet and
//! factory-daemon calls reach, and the server's own process hooks.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cas_core::hooks::{HookInput, HookOutput};
use cas_mcp_server::host::{HostFuture, McpAppHost};
use cas_types::{DeliveryMode, Scope, Task};

use cas_mcp_server::server::{ServerHooks, parent_watchdog::ParentState};
use super::tools::core::workflow::premerge_verification::automatic::{ANSWER_QUIET, DispatchTiming};
#[cfg(unix)]
use super::tools::core::workflow::premerge_verification::LaunchError;
use super::tools::service::factory_remind::{ReminderHooks, WorkflowSelection};
#[cfg(feature = "mcp-proxy")]
use crate::cli::integrate::violet::load_machine_credentials_into_process_env_except;
use crate::error::MemError;
use crate::ops::fleet::{self, FocusEpic, OperationError};
use crate::ui::factory::daemon::runtime::lifecycle::{
    DISPATCH_CEILING, DISPATCH_EXTENSION, DISPATCH_EXTENSION_LEAD,
};
use crate::ui::factory::{SessionManager, daemon::runtime::ci_watch, orphan_gc, process_groups};
use crate::worktree::GitOperations;
use crate::worktree::git::PorcelainEntry;

struct Host;

static HOST: Host = Host;

/// Install this application's MCP host. Safe to call more than once.
pub fn ensure_mcp_host_installed() {
    cas_mcp_server::host::install(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_mcp_host_installed();
    }
}

impl McpAppHost for Host {
    fn build_context(
        &self,
        input: &HookInput,
        limit: usize,
        cas_root: &Path,
    ) -> Result<String, MemError> {
        crate::hooks::build_context(input, limit, cas_root)
    }

    fn build_context_with_scope(
        &self,
        input: &HookInput,
        limit: usize,
        cas_root: &Path,
        token_budget: Option<usize>,
        memory_scope: Option<Scope>,
    ) -> Result<String, MemError> {
        crate::hooks::build_context_with_scope(input, limit, cas_root, token_budget, memory_scope)
    }

    fn handle_session_start(
        &self,
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError> {
        crate::hooks::handle_session_start(input, cas_root)
    }

    fn handle_session_end(
        &self,
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError> {
        crate::hooks::handle_session_end(input, cas_root)
    }

    fn turn_fallback_context(&self, root: &Path, input: &HookInput) -> Option<String> {
        crate::hooks::turn_context::fallback_context(root, input)
    }

    fn claim_session_item(&self, cas_root: &Path, session: &str, id: &str) -> bool {
        crate::hooks::operation_lessons::claim_session_item(cas_root, session, id)
    }

    fn wip_candidates(&self, cas_root: &Path) -> Option<(PathBuf, Vec<PorcelainEntry>)> {
        crate::hooks::handlers::session_hygiene::wip_candidates(cas_root)
            .map(|summary| (summary.worktree, summary.entries))
    }

    fn focus_epic(
        &self,
        root: &Path,
        session: &str,
        epic_id: Option<&str>,
        delivery_mode: Option<DeliveryMode>,
    ) -> Result<String, OperationError> {
        let request = match epic_id {
            Some(epic_id) => FocusEpic::Pin {
                epic_id,
                delivery_mode,
            },
            None => FocusEpic::Clear,
        };
        fleet::focus_epic(root, session, request)
    }

    fn auto_focus_target(&self, root: &Path, actor: &str, target: &str) -> String {
        fleet::auto_focus_target(root, actor, target)
    }

    fn epic_branch_readiness(&self, root: &Path, epic: &Task) -> Option<String> {
        fleet::epic_branch_readiness(root, epic)
    }

    fn returned_delivery_tips(&self, git: &GitOperations, task: &Task, tip: &str) -> Vec<String> {
        crate::cli::hook::returned_delivery_tips(git, task, tip)
    }

    fn reminder_hooks(&self) -> &'static ReminderHooks {
        &REMINDER_HOOKS
    }

    fn dispatch_timing(&self) -> DispatchTiming {
        DispatchTiming {
            ceiling: DISPATCH_CEILING,
            extension: DISPATCH_EXTENSION,
            extension_lead: DISPATCH_EXTENSION_LEAD,
            answer_quiet: ANSWER_QUIET,
        }
    }

    #[cfg(unix)]
    fn request_verifier(&self, session: &str, dispatch: &str) -> Result<(), LaunchError> {
        super::tools::core::workflow_bindings::request_verifier(session, dispatch)
    }

    fn reap_worker_groups<'a>(
        &'a self,
        cas_root: &'a Path,
        worker_name: &'a str,
        owner_session: Option<&'a str>,
    ) -> HostFuture<'a, Result<(), String>> {
        Box::pin(reap_worker_groups(cas_root, worker_name, owner_session))
    }

    fn load_knowledge_symbols(
        &self,
        cas_root: &Path,
    ) -> (Vec<crate::knowledge::sources::SymbolLite>, bool) {
        let crate::cli::SymbolLoad { symbols, truncated } =
            crate::cli::knowledge_symbols_with_limit(cas_root, crate::cli::KNOWLEDGE_MAX_SYMBOLS);
        (symbols, truncated)
    }

    fn confirm_secret_use(
        &self,
        cas_dir: &Path,
        factory_session: &str,
        answered: i64,
    ) -> anyhow::Result<Vec<String>> {
        crate::hub::secret_auto_delete::confirm_use(cas_dir, factory_session, answered)
    }
}

/// Reap the worker's tracked process groups that belong to this lane.
async fn reap_worker_groups(
    cas_root: &Path,
    worker_name: &str,
    owner_session: Option<&str>,
) -> Result<(), String> {
    let running_sessions: HashSet<String> = SessionManager::new()
        .list_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.is_running)
        .map(|session| session.name)
        .collect();

    for record in process_groups::list(cas_root).unwrap_or_default() {
        if record.worker_name != worker_name {
            continue;
        }
        let belongs_to_lane = owner_session
            .is_some_and(|session| record.factory_session == session)
            || (owner_session.is_none() && !running_sessions.contains(&record.factory_session));
        if !belongs_to_lane {
            continue;
        }
        process_groups::reap(cas_root, &record)
            .await
            .map_err(|error| {
                format!(
                    "worker process group {} could not be reaped before worktree removal: {error}",
                    record.pgid
                )
            })?;
    }
    Ok(())
}

pub(super) const SERVER_HOOKS: ServerHooks = ServerHooks {
    classify_parent: |pid| match orphan_gc::parent_state(pid) {
        orphan_gc::ParentState::Alive => ParentState::Alive,
        orphan_gc::ParentState::Reaped => ParentState::Reaped,
        orphan_gc::ParentState::Gone => ParentState::Gone,
    },
    #[cfg(unix)]
    format_error: crate::cli::human_error_message,
    #[cfg(feature = "mcp-proxy")]
    load_proxy_credentials: load_machine_credentials_into_process_env_except,
};

static REMINDER_HOOKS: ReminderHooks = ReminderHooks {
    filter_string: ci_watch::external_filter_string,
    normalize_target: ci_watch::normalize_external_target_branch,
    valid_ci_filter: |filter| ci_watch::parse_ci_completed(filter).is_ok(),
    resolve_workflow,
};

fn resolve_workflow(
    project: &Path,
    selector: &str,
    sha: &str,
) -> Result<WorkflowSelection, String> {
    let selection = ci_watch::GhCiTransport::from_project(project)
        .and_then(|transport| transport.resolve_workflow(selector, sha))
        .map_err(|error| error.to_string())?;
    Ok(match selection {
        ci_watch::WorkflowSelection::Resolved(id) => WorkflowSelection::Resolved(id),
        ci_watch::WorkflowSelection::Unknown => WorkflowSelection::Unknown,
        ci_watch::WorkflowSelection::Ambiguous(candidates) => {
            WorkflowSelection::Ambiguous(candidates)
        }
    })
}

#[cfg(test)]
pub(crate) mod task_tests {
    use super::{Path, ci_watch, fleet};
    use crate::ui::factory::{
        MessageAttribution, OperatorReplyPayload,
        daemon::runtime::{
            external_wake, merge_queue_ejection, progress_watchdog, queue_and_events,
        },
    };
    use chrono::{DateTime, Utc};
    use serde_json::Value;

    pub(crate) fn check_qa_ledger(
        path: &Path,
        task: &cas_types::Task,
    ) -> crate::qa_ledger::Report {
        crate::cli::qa_ledger::check(path, Some(task))
    }

    pub(crate) fn quality_reports(root: &Path, published: usize) -> anyhow::Result<Value> {
        crate::cli::ledger::quality_reports(root, published)
    }

    pub(crate) fn sweep_progress(root: &Path, session: &str, at: DateTime<Utc>) {
        progress_watchdog::sweep(root, session, at);
    }

    pub(crate) fn poll_ci_failure_count(
        root: &Path,
        repo: &Path,
        session: &str,
        branch: &str,
    ) -> usize {
        ci_watch::read_github(
            root,
            repo,
            session,
            &std::collections::BTreeSet::from([branch.to_owned()]),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &merge_queue_ejection::FailedRunLookups::default(),
        )
        .unwrap()
        .failures
        .len()
    }

    pub(crate) fn wake_green_unmerged(root: &Path, session: &str, run: Value) {
        let run: ci_watch::CiRun = serde_json::from_value(run).unwrap();
        crate::factory_delivery_wake::wake_green_unmerged(root, session, &[run]).unwrap();
    }

    pub(crate) fn commander_reply_options(payload: &str) -> Vec<String> {
        serde_json::from_str::<OperatorReplyPayload>(payload)
            .unwrap()
            .options
    }

    pub(crate) fn send_qa_walk_reply(
        root: &Path,
        session: &str,
        reply_to: i64,
        choice: &str,
        operator_verified: bool,
    ) {
        let attribution = MessageAttribution {
            device_id: Some("paired-test-device".into()),
            credential_id: Some("test-credential".into()),
            operator_label: Some("Fixture operator".into()),
            operator_verified,
            ..Default::default()
        };
        enqueue_operator_reply(root, session, "supervisor", choice, reply_to, &attribution).unwrap();
    }

    pub(crate) fn enqueue_operator_reply(
        root: &Path,
        session: &str,
        target: &str,
        words: &str,
        ask: i64,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome> {
        fleet::enqueue_commander_message(
            root,
            session,
            target,
            words,
            None,
            false,
            Some(ask),
            attribution,
        )
    }

    pub(crate) struct ProbedReminder {
        wake: external_wake::ExternalWake,
    }

    impl ProbedReminder {
        pub(crate) fn compared_sha(&self) -> &str {
            &self.wake.observation.compared_sha
        }

        pub(crate) fn landed_sha(&self) -> Option<&str> {
            self.wake.observation.landed_sha.as_deref()
        }

        pub(crate) fn fire(
            &self,
            root: &Path,
            session: &str,
            supervisor_id: &str,
            supervisor: &str,
        ) {
            let context = queue_and_events::ReminderTriggerContext::external(
                &self.wake.condition,
                &self.wake.observation,
            );
            let reminders = crate::store::open_reminder_store(root).unwrap();
            let records = crate::store::open_supervisor_queue_store(root).unwrap();
            let prompts = crate::store::open_prompt_queue_store(root).unwrap();
            let names =
                std::collections::HashMap::from([(supervisor_id.into(), supervisor.into())]);
            queue_and_events::fire_reminder(
                &self.wake.reminder,
                &reminders,
                &Some(records),
                &Some(prompts),
                session,
                supervisor,
                &names,
                Some(&context),
                root,
            );
        }
    }

    pub(crate) fn probe_external_reminder(
        repo: &Path,
        watch: &cas_store::Reminder,
    ) -> Vec<ProbedReminder> {
        let condition = ci_watch::parse_external_wake_condition(
            watch.trigger_event.as_deref().unwrap(),
            watch.trigger_filter.as_ref().unwrap(),
        )
        .unwrap();
        let mut probe = ci_watch::ExternalWakeProbe::new(|args: &[String]| {
            ci_watch::run_external_git_command(repo, args)
        });
        external_wake::probe_external_wakes(
            &mut probe,
            vec![(watch.clone(), condition)],
            &mut external_wake::ExternalWakeBackoff::default(),
            std::time::Instant::now(),
        )
        .into_iter()
        .map(|wake| ProbedReminder { wake })
        .collect()
    }

    #[cfg(unix)]
    pub(crate) trait WorkerShutdown {
        fn adopt_worker_pane_for_test(&mut self, pane: cas_mux::Pane);
        async fn shutdown_worker(&mut self, name: &str, force: bool)
        -> anyhow::Result<Vec<String>>;
        async fn shutdown_worker_for_recycle(&mut self, name: &str) -> anyhow::Result<()>;
    }

    #[cfg(unix)]
    impl WorkerShutdown for crate::ui::factory::FactoryApp {
        fn adopt_worker_pane_for_test(&mut self, pane: cas_mux::Pane) {
            self.adopt_worker_pane_for_test(pane);
        }

        async fn shutdown_worker(
            &mut self,
            name: &str,
            force: bool,
        ) -> anyhow::Result<Vec<String>> {
            self.shutdown_worker(name, force).await
        }

        async fn shutdown_worker_for_recycle(&mut self, name: &str) -> anyhow::Result<()> {
            self.shutdown_worker_for_recycle(name).await
        }
    }

    #[cfg(unix)]
    pub(crate) fn close_worker(root: std::path::PathBuf) -> impl WorkerShutdown {
        crate::ui::factory::FactoryApp::for_test_at(root)
    }
}
