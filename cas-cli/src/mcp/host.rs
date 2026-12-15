//! Bind the MCP entry points to application operations.

use std::path::Path;

use super::server::{ServerHooks, parent_watchdog::ParentState};
use super::tools::core::task::lifecycle::close_ops::gate_preflight::ReturnedDeliveryHistory;
use super::tools::service::factory_remind::{ReminderHooks, WorkflowSelection};
#[cfg(feature = "mcp-proxy")]
use crate::cli::integrate::violet::load_machine_credentials_into_process_env_except;
use crate::ops::fleet::{self, FocusEpic};
// Commander and MCP pass the same context to the worker lifecycle handlers.
pub(super) use crate::ops::fleet::{FleetContext, OperationError};
use crate::ui::factory::{daemon::runtime::ci_watch, orphan_gc};

pub(super) struct McpHost;

impl McpHost {
    pub(super) fn focus_epic(
        root: &Path,
        session: &str,
        epic_id: Option<&str>,
        delivery_mode: Option<cas_types::DeliveryMode>,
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

    pub(super) fn auto_focus_target(root: &Path, actor: &str, target: &str) -> String {
        fleet::auto_focus_target(root, actor, target)
    }

    pub(super) fn epic_branch_readiness(root: &Path, epic: &cas_types::Task) -> Option<String> {
        fleet::epic_branch_readiness(root, epic)
    }
}

impl ReturnedDeliveryHistory for McpHost {
    fn returned_delivery_tips(
        &self,
        git: &crate::worktree::GitOperations,
        task: &cas_types::Task,
        tip: &str,
    ) -> Vec<String> {
        crate::cli::hook::returned_delivery_tips(git, task, tip)
    }
}

impl super::CasCore {
    pub(crate) fn close_requirements(&self, task: &cas_types::Task) -> String {
        self.close_requirements_with_history(task, &McpHost)
    }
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

pub(super) const REMINDER_HOOKS: ReminderHooks = ReminderHooks {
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
pub(super) mod task_tests {
    use super::{Path, ci_watch, fleet};
    use crate::ui::factory::{
        MessageAttribution, OperatorReplyPayload,
        daemon::runtime::{
            external_wake, merge_queue_ejection, progress_watchdog, queue_and_events,
        },
    };
    use chrono::{DateTime, Utc};
    use serde_json::Value;

    pub(in crate::mcp) fn check_qa_ledger(
        path: &Path,
        task: &cas_types::Task,
    ) -> crate::qa_ledger::Report {
        crate::cli::qa_ledger::check(path, Some(task))
    }

    pub(in crate::mcp) fn quality_reports(root: &Path, published: usize) -> anyhow::Result<Value> {
        crate::cli::ledger::quality_reports(root, published)
    }

    pub(in crate::mcp) fn sweep_progress(root: &Path, session: &str, at: DateTime<Utc>) {
        progress_watchdog::sweep(root, session, at);
    }

    pub(in crate::mcp) fn poll_ci_failure_count(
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

    pub(in crate::mcp) fn wake_green_unmerged(root: &Path, session: &str, run: Value) {
        let run: ci_watch::CiRun = serde_json::from_value(run).unwrap();
        crate::factory_delivery_wake::wake_green_unmerged(root, session, &[run]).unwrap();
    }

    pub(in crate::mcp) fn commander_reply_options(payload: &str) -> Vec<String> {
        serde_json::from_str::<OperatorReplyPayload>(payload)
            .unwrap()
            .options
    }

    pub(in crate::mcp) fn send_qa_walk_reply(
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

    pub(in crate::mcp) fn enqueue_operator_reply(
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

    pub(in crate::mcp) struct ProbedReminder {
        wake: external_wake::ExternalWake,
    }

    impl ProbedReminder {
        pub(in crate::mcp) fn compared_sha(&self) -> &str {
            &self.wake.observation.compared_sha
        }

        pub(in crate::mcp) fn landed_sha(&self) -> Option<&str> {
            self.wake.observation.landed_sha.as_deref()
        }

        pub(in crate::mcp) fn fire(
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

    pub(in crate::mcp) fn probe_external_reminder(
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
    pub(in crate::mcp) trait WorkerShutdown {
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
    pub(in crate::mcp) fn close_worker(root: std::path::PathBuf) -> impl WorkerShutdown {
        crate::ui::factory::FactoryApp::for_test_at(root)
    }
}
