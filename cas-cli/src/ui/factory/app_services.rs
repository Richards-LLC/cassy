//! Bind the factory app's callbacks to Cassy's production services.
use std::path::{Path, PathBuf};
use std::time::Duration;

use cas_mux::SupervisorCli;
use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, WorkTarget};
use chrono::{DateTime, Utc};

use super::app::services::{self, Host, SpawnAdoption};
use super::director::{self, DirectorHost, Liveness, Observation, StallEvidence, WorkerTranscript};
use super::model_catalog::{self, ModelSource};
use crate::cli::factory::wedged;
use crate::hooks::{self, handlers::session_budget::SessionContextAssembler};
use crate::mcp::tools::{
    self,
    core::{
        self,
        task::{
            self,
            lifecycle::{close_ops, merge_close},
            repo_context,
        },
        workflow,
    },
    service,
};

struct CliHost;

static HOST: CliHost = CliHost;

pub(crate) fn ensure_app_host_installed() {
    services::install(&HOST);
    model_catalog::install(&HOST);
    director::install(&HOST);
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
        super::ensure_app_host_installed();
    }
}

#[cfg(test)]
pub(crate) fn project_syncer(
    cas_dir: &Path,
    config: crate::cloud::CloudConfig,
    project_id: &str,
) -> cas_cloud::CloudSyncer {
    let queue = std::sync::Arc::new(crate::cloud::SyncQueue::open(cas_dir).unwrap());
    queue.init().unwrap();
    crate::cloud::CloudSyncer::new_for_project(
        queue,
        config,
        crate::cloud::CloudSyncerConfig::default(),
        project_id.into(),
        cas_dir,
    )
    .0
}

impl ModelSource for CliHost {
    fn agy_models_text(&self) -> Option<String> {
        crate::cli::limits::agy_models_text()
    }
}

impl DirectorHost for CliHost {
    fn resolve_worker_transcript(&self, cas_root: &Path, worker: &str) -> Option<WorkerTranscript> {
        let resolved = wedged::resolve_worker(cas_root, worker).ok()?;
        Some(WorkerTranscript { transcript_path: resolved.transcript_path, cli: resolved.cli })
    }

    fn transcript_fresh_window(&self) -> Duration {
        wedged::TRANSCRIPT_FRESH_WINDOW
    }

    fn activity_fresh_window(&self, cli: SupervisorCli) -> Duration {
        wedged::activity_fresh_window(cli)
    }

    fn transcript_mtime_age(&self, path: &Path) -> Option<Duration> {
        wedged::transcript_mtime_age(path)
    }

    fn transcript_has_in_flight_tool_call(&self, path: &Path, cli: SupervisorCli) -> bool {
        wedged::transcript_has_in_flight_tool_call(path, cli)
    }

    fn child_progress(&self, agent: &Agent, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        service::worker_liveness::child_progress(agent, now)
    }

    fn worker_liveness_for_agent(
        &self,
        cas_root: &Path,
        agent: &Agent,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> Observation {
        use crate::mcp::tools::service::worker_liveness::Liveness as Measured;
        let observation =
            service::factory_ops::worker_liveness_for_agent(cas_root, agent, now, stall_secs);
        let state = match observation.state {
            Measured::AwaitingFirstPrompt => Liveness::AwaitingFirstPrompt,
            Measured::Executing => Liveness::Executing,
            Measured::WaitingForInput => Liveness::WaitingForInput,
            Measured::BudgetAborted => Liveness::BudgetAborted,
            Measured::Stalled => Liveness::Stalled,
            Measured::Dead => Liveness::Dead,
        };
        Observation { state, evidence: observation.evidence }
    }

    fn worker_stall_evidence(
        &self,
        cas_root: &Path,
        worker: &str,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> Option<StallEvidence> {
        service::factory_ops::worker_stall_evidence(cas_root, worker, now, stall_secs).map(
            |evidence| StallEvidence {
                executing: evidence.executing,
                worktree_activity_age: evidence.worktree_activity_age,
            },
        )
    }

    #[cfg(test)]
    fn codex_transcript_fresh_window(&self) -> Duration {
        wedged::CODEX_TRANSCRIPT_FRESH_WINDOW
    }

    #[cfg(test)]
    fn grok_transcript_fresh_window(&self) -> Duration {
        wedged::GROK_TRANSCRIPT_FRESH_WINDOW
    }

    #[cfg(test)]
    fn assert_codex_rollout(&self, root: &tempfile::TempDir, worker: &Agent, rollout: &Path) {
        crate::cli::director_integration_tests::assert_codex_rollout(root, worker, rollout);
    }

    #[cfg(test)]
    fn route_qa_rejection(
        &self,
        root: &Path,
        rejected: &cas_types::QaPass,
        reviewer: &str,
    ) -> String {
        crate::cli::director_integration_tests::route_qa_rejection(root, rejected, reviewer)
    }

    #[cfg(test)]
    fn for_each_terminal_notice(
        &self,
        check: &dyn Fn(director::DirectorData, Task, &str, bool),
    ) {
        crate::cli::director_integration_tests::for_each_terminal_notice(check);
    }
}

impl Host for CliHost {
    fn claim_fallback(&self, root: &Path, session: &str) -> bool {
        hooks::session_start_fallback::claim(root, session)
    }

    fn session_context(
        &self,
        input: &cas_core::hooks::HookInput,
        limit: usize,
        root: &Path,
    ) -> Option<String> {
        hooks::build_context(input, limit, root).ok()
    }

    fn queued_context(&self, prompt: &str, context: String) -> String {
        // Preserve section budgets and the handoff pointer during compaction.
        let mut assembler = SessionContextAssembler::new(context)
            .with_budget(crate::builtins::SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES);
        assembler.prepend_protected(format!("{prompt}\n\n<cas-queued-session-start>"));
        assembler.append_protected("</cas-queued-session-start>".to_string());
        assembler.render()
    }

    fn supervisor_prefix(&self) -> &'static str {
        core::guidance::supervisor_prefix()
    }

    fn epic_branch_name(&self, title: &str, epic_id: &str) -> String {
        tools::epic_branch_name(title, epic_id)
    }

    fn repo_answers_to(&self, root: &Path, selector: &str) -> bool {
        repo_context::repo_answers_to(root, selector)
    }

    fn resolve_repo_root(&self, root: &Path, target: &WorkTarget) -> Result<PathBuf, String> {
        repo_context::resolve_repo_context(root, target).map(|context| context.repo_root)
    }

    fn default_child_target(&self, task: &Task, epic: &Task) -> Option<WorkTarget> {
        repo_context::default_child_work_target_from_epic(task, epic)
    }

    fn adopt_delivery(
        &self,
        root: &Path,
        id: &str,
        worker: &str,
        cwd: &Path,
        supervisor: &str,
    ) -> Option<SpawnAdoption> {
        let adoption = core::adopt_delivery_at_spawn(root, id, worker, cwd, supervisor)?;
        Some(match adoption {
            Ok(core::Adoption::Adopted(adopted)) => SpawnAdoption {
                brief: format!(
                    "\n\nDelivery adopted: your worktree is on {} at {}, this task's latest delivery. Build on it.",
                    adopted.branch, adopted.tip,
                ),
                notice: format!("DELIVERY ADOPTED: {} at {}", adopted.branch, adopted.tip),
                branch: Some(adopted.branch),
            },
            Ok(core::Adoption::Landed { target, delivery }) => SpawnAdoption {
                branch: None,
                brief: format!(
                    "\n\nDelivery already landed: {delivery} is in {target}, so there is nothing to adopt. \
                     Check the task against {target} instead of redoing the delivery."
                ),
                notice: format!("DELIVERY ALREADY LANDED on {target} at {delivery}: nothing adopted"),
            },
            Err(reason) => SpawnAdoption {
                branch: None,
                brief: core::refusal_brief(&reason),
                notice: if core::replay_conflict(&reason) {
                    format!(
                        "DELIVERY ADOPTION REFUSED: {reason}; the worker was told to merge it by hand and ask you for rebind_branch"
                    )
                } else {
                    format!("DELIVERY ADOPTION REFUSED: {reason}; the worker was told to block")
                },
            },
        })
    }

    fn require_review(&self, root: &Path, id: &str) -> Result<Option<String>, String> {
        task::repeat_review::require_review(root, id).map_err(|error| error.message.into_owned())
    }

    fn block_hold(
        &self,
        store: &dyn TaskStore,
        id: &str,
    ) -> Result<Option<TaskBlockedHold>, String> {
        task::block_hold::read(store, id)
    }

    fn answered_blocker(&self, root: &Path, worker: &str, recipient: &str) -> bool {
        task::block_hold::worker_has_answered_blocker(root, worker, recipient)
    }

    fn reset_note(
        &self,
        at: DateTime<Utc>,
        status: TaskStatus,
        assignee: Option<&str>,
        forced: bool,
        reason: &str,
    ) -> String {
        task::audit::reset_note(at, status, assignee, forced, reason)
    }

    fn background_active(&self, pid: u32) -> bool {
        wedged::background_processes_for(pid).is_active()
    }

    fn retire_dead_worker(
        &self,
        root: &Path,
        name: &str,
        session: Option<&str>,
    ) -> crate::Result<Option<usize>> {
        service::factory_ops::retire_dead_worker_for_shutdown(root, name, session)
    }

    fn shutdown_guards(
        &self,
        root: &Path,
        agents: &[&Agent],
    ) -> Result<Vec<std::fs::File>, String> {
        service::close_continuation::shutdown_guards(
            root,
            agents.iter().map(|agent| agent.id.as_str()),
        )
    }

    fn recover_retired(
        &self,
        root: &Path,
        store: &dyn AgentStore,
        agent: &Agent,
        held: &[String],
        reason: &str,
    ) -> Vec<String> {
        service::orphan_recovery::recover_worker_retired_on_request(
            root, store, agent, held, reason,
        )
        .recovered_task_ids
    }

    fn assembly_proof_line(&self, notes: &str) -> Option<String> {
        close_ops::assembly_proof_line(notes)
    }

    fn delivery_belongs(&self, repo: &Path, task: &Task, branch: &str, tip: &str) -> bool {
        merge_close::delivery_tip_belongs_to_task(repo, task, branch, tip)
    }

    fn pushed_delivery(
        &self,
        repo: &Path,
        task: &Task,
        branch: &str,
        tip: &str,
    ) -> Result<(), String> {
        merge_close::pushed_delivery_tip(repo, task, branch, tip)
    }

    fn tip_ci(&self, tip: &str, repo: &Path) -> (&'static str, String) {
        workflow::standing_ci_reads(|| workflow::delivery_tip_ci_reading(tip, repo))
    }

    fn ci_pending(&self, root: &Path, branch: &str, target: &str, repo: &Path) -> bool {
        workflow::standing_ci_reads(|| {
            workflow::delivery_ci_pending(Some(root), branch, target, repo)
        })
    }

    fn delivery_merged(&self, record: &Task, target: &str, repo: &Path) -> Option<bool> {
        let collection = close_ops::collect_epic_branch_statuses_with_options(
            std::slice::from_ref(record),
            target,
            repo,
            close_ops::EpicStatusOptions {
                offset: 0,
                limit: Some(1),
                summary: false,
                budget: std::time::Duration::from_secs(2),
            },
        );
        let row = collection.statuses.first()?;
        if row.refs_unresolved || row.content_check_error.is_some() {
            return None;
        }
        Some(row.unmerged_count == 0 && row.dropped_paths.is_empty())
    }
}
