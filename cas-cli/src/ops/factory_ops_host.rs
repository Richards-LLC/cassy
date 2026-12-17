//! The application services `cas_factory_ops` calls back into: MCP handlers,
//! hooks, the factory UI, accounts, rule references and the QA batch.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no caller sees the operations without it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cas_factory::{CapabilityEvidence, RouteIdentity};
use cas_factory_ops::factory_preflight::{BinaryObservation, RepositoryProbe};
use cas_factory_ops::host::{
    FactoryOpsHost, HeredocBody, JourneySelection, MergeSubject, ReviewScratchRow,
    ReviewScratchSweep,
};
use cas_factory_ops::prompt_revalidation::DeliveryContent;
use cas_factory_ops::qa_registry::Safety;
use cas_pty::{Harness, HarnessConformanceReceipt};
use cas_store::{AgentStore, ProductionCandidate, TaskStore};
use cas_types::{Agent, FindingTriage, Rule, Task, WorkTarget};

use crate::bounded_process::Deadline;
use crate::mcp::tools::core::task::lifecycle::close_ops::{self, DeliveryContentPresence};
use crate::mcp::tools::core::task::repo_context;

struct CasCliFactoryOpsHost;

static HOST: CasCliFactoryOpsHost = CasCliFactoryOpsHost;

/// Install this application as the factory operations' host. Loading the
/// library already did; `main` repeats it so the binary never depends on
/// the loader alone.
pub fn install_factory_ops_host() {
    cas_factory_ops::host::install(&HOST);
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
        super::install_factory_ops_host();
    }
}


impl FactoryOpsHost for CasCliFactoryOpsHost {
    fn mutation_phase(&self, name: &'static str) -> Box<dyn std::any::Any> {
        Box::new(crate::mcp::tools::service::mutation_receipt::phase(name))
    }

    fn merge_outcome_unconfirmed(&self) {
        crate::mcp::tools::service::mutation_receipt::merge_outcome_unconfirmed();
    }

    fn ensure_worktree_unused_by_shared_servers(
        &self,
        cas_root: &Path,
        worktree: &Path,
    ) -> std::io::Result<()> {
        crate::ui::factory::server_registry::ensure_worktree_unused_by_shared_servers(
            cas_root, worktree,
        )
    }

    fn staged_sync_only(&self, repo_root: &Path) -> bool {
        crate::cli::project_files::staged_sync_only(repo_root).unwrap_or(false)
    }

    fn capture_runtime_inventory(
        &self,
        reap: bool,
    ) -> Box<dyn cas_factory_ops::coordination::binding_repair::RuntimeInventorySource> {
        Box::new(crate::coordination::binding_repair::RuntimeSnapshot::capture(reap))
    }

    fn recover_worker_vanished(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        agent: &Agent,
        held_task_ids: &[String],
        reason: &str,
    ) -> Vec<String> {
        crate::mcp::tools::service::orphan_recovery::recover_worker_vanished(
            cas_root,
            agent_store,
            agent,
            held_task_ids,
            reason,
        )
        .recovered_task_ids
    }

    fn recover_expired_leases_for_dead_holders(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        expired: &[(String, String)],
        stale_threshold_secs: i64,
    ) -> Vec<Vec<String>> {
        crate::mcp::tools::service::orphan_recovery::recover_expired_leases_for_dead_holders(
            cas_root,
            agent_store,
            expired,
            stale_threshold_secs,
        )
        .into_iter()
        .map(|summary| summary.recovered_task_ids)
        .collect()
    }

    fn file_retired_rule_cleanup(
        &self,
        cas_root: &Path,
        tasks: &dyn TaskStore,
        rule: &Rule,
        version: &str,
    ) -> anyhow::Result<()> {
        crate::rule_refs::file_cleanup(
            cas_root,
            tasks,
            rule,
            &[crate::rule_refs::RuleChange::Retired],
            version,
        )
        .map(drop)
    }

    fn file_expired_review_cleanups(&self, cas_root: &Path) -> anyhow::Result<usize> {
        crate::rule_refs::file_expired_review_cleanups(cas_root)
    }

    fn visible_tasks(&self, root: &Path) -> Box<dyn Fn(&Task) -> bool> {
        let scope = crate::mcp::tools::core::task::ProjectScope::current(root);
        Box::new(move |task| scope.shows(task))
    }

    fn evidence_dir(&self, root: &Path, task: &Task) -> anyhow::Result<PathBuf> {
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(root, task)
            .map_err(anyhow::Error::msg)
    }

    fn automatic_retention_allowed(&self, root: &Path) -> bool {
        matches!(crate::mcp::qa_sandbox(root), Ok(None))
    }

    fn routed_from(&self, task: &Task) -> Option<String> {
        crate::factory_build_routing::routed_from(task)
    }

    fn has_train_park_host_worker(&self, cas_root: &Path, task: &Task) -> bool {
        crate::cloud::peer_mailbox::train_parks::host_worker(cas_root, task).is_some()
    }

    fn train_park_note(&self) -> &'static str {
        crate::cloud::peer_mailbox::train_parks::NOTE
    }

    fn review_output_in_use_until(
        &self,
        path: &Path,
        lease: &std::fs::File,
        deadline: Instant,
    ) -> bool {
        crate::factory_target_cache::review_output_in_use_until(path, lease, deadline)
    }

    fn collect_review_scratch(
        &self,
        cas_root: &Path,
        apply: bool,
        deadline: Option<Instant>,
    ) -> ReviewScratchSweep {
        let report = crate::factory_review_scratch::collect_until(cas_root, apply, deadline);
        ReviewScratchSweep {
            incomplete: report.incomplete,
            rendered: report.render(),
            rows: report
                .rows
                .into_iter()
                .map(|row| ReviewScratchRow {
                    path: row.path,
                    bytes: row.bytes,
                    reclaimed_bytes: row.reclaimed_bytes,
                    disposition: row.disposition,
                })
                .collect(),
        }
    }

    fn probe_harness(
        &self,
        harness: Harness,
        model: &str,
        account_dir: Option<&str>,
        binary: &BinaryObservation,
        receipt: Option<&HarnessConformanceReceipt>,
        now_ms: u64,
        deadline: Deadline,
    ) -> (RouteIdentity, CapabilityEvidence) {
        crate::capability::probe_harness(
            harness,
            model,
            account_dir,
            binary,
            receipt,
            now_ms,
            deadline,
        )
    }

    fn codex_account_dirs(&self, home: &Path) -> Vec<String> {
        crate::accounts::discover(crate::accounts::Provider::Codex, home)
            .unwrap_or_default()
            .into_iter()
            .filter(|account| !account.retiring && account.has_login)
            .map(|account| account.path.to_string_lossy().into_owned())
            .collect()
    }

    fn codex_homes(&self) -> Vec<PathBuf> {
        let accounts = dirs::home_dir()
            .and_then(|home| {
                crate::accounts::discover(crate::accounts::Provider::Codex, &home).ok()
            })
            .unwrap_or_default();
        cas_pty::codex_home()
            .into_iter()
            .chain(accounts.into_iter().map(|account| account.path))
            .collect()
    }

    fn build_identity(&self) -> (&'static str, &'static str) {
        (
            option_env!("CAS_GIT_HASH").unwrap_or("unknown"),
            option_env!("CAS_BUILD_DATE").unwrap_or("unknown"),
        )
    }

    fn repo_probe(
        &self,
        deadline: Deadline,
        timeout: Duration,
        limit: usize,
    ) -> Box<dyn RepositoryProbe> {
        Box::new(repo_context::BoundedRepoProbe::new(deadline, timeout, limit))
    }

    fn compiled_cas_tool_names(&self) -> Vec<String> {
        crate::mcp::CasService::registered_tool_names_for_build()
    }

    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(
        &self,
        cas_root: &Path,
    ) -> Result<
        cas_factory_ops::factory_preflight::ProxySnapshotInput,
        cas_factory_ops::factory_preflight::ProxyEvidenceFailure,
    > {
        use crate::mcp::ProxySnapshotReadErrorKind as Kind;
        use cas_factory_ops::factory_preflight::ProxyEvidenceFailure;

        crate::mcp::read_proxy_snapshot_cache(cas_root)
            .map(|snapshot| snapshot.health.into())
            .map_err(|error| match error.kind {
                Kind::Missing => ProxyEvidenceFailure::Missing,
                Kind::Invalid => ProxyEvidenceFailure::Invalid,
                Kind::ConfigInvalid => ProxyEvidenceFailure::ConfigInvalid,
                Kind::ConfigMismatch => ProxyEvidenceFailure::Stale,
                Kind::Unavailable => ProxyEvidenceFailure::Unavailable,
            })
    }

    fn measured_branch(&self, repo: &Path, task: &Task, assignee: &str) -> String {
        close_ops::close_measured_factory_branch(repo, task, assignee)
    }

    fn delivery_content(&self, repo: &Path, branch_tip: &str, target_tip: &str) -> DeliveryContent {
        match close_ops::delivery_content_presence_on_target(repo, branch_tip, target_tip) {
            DeliveryContentPresence::Present { .. }
            | DeliveryContentPresence::Superseded { .. } => DeliveryContent::Present,
            DeliveryContentPresence::Dropped { .. } => DeliveryContent::Dropped,
            DeliveryContentPresence::Unknown { .. } => DeliveryContent::Unknown,
        }
    }

    fn supervisor_prefix(&self) -> &'static str {
        crate::mcp::tools::core::guidance::supervisor_prefix()
    }

    fn tool_succeeded(
        &self,
        cas_root: &Path,
        actor: &str,
        tool: &str,
        action: &str,
        task_id: Option<&str>,
    ) {
        crate::efficiency_facts::tool_succeeded(
            cas_root,
            actor,
            tool,
            action,
            task_id,
            chrono::Utc::now(),
        );
    }

    fn impact_selection(
        &self,
        repo: &Path,
        qa: &cas_runtime::config::QaConfig,
        files: &[String],
        head: &str,
    ) -> Result<(BTreeMap<String, JourneySelection>, Option<Safety>), String> {
        let changes: Vec<_> = files
            .iter()
            .map(crate::qa_impact::Change::modified)
            .collect();
        let impact = crate::qa_impact::analyze(repo, qa, &changes, None, Some(head))
            .map_err(|error| error.to_string())?;
        let journeys = impact
            .journeys
            .into_iter()
            .map(|journey| {
                let invariants = journey
                    .invariants
                    .into_iter()
                    .map(|invariant| (invariant.id, (invariant.statement, invariant.check)))
                    .collect();
                (
                    journey.id,
                    (
                        journey.status,
                        journey.kind,
                        journey.evidence_required,
                        invariants,
                    ),
                )
            })
            .collect();
        Ok((journeys, impact.safety))
    }

    fn resolve_agent_identity(&self, agents: &dyn AgentStore, assignee: &str) -> Option<Agent> {
        crate::mcp::tools::core::task::resolve_agent_identity(agents, assignee)
    }

    fn repo_root(&self, cas_root: &Path, target: &WorkTarget) -> Result<PathBuf, String> {
        repo_context::resolve_repo_context(cas_root, target).map(|context| context.repo_root)
    }

    fn default_child_work_target_from_epic(&self, child: &Task, epic: &Task) -> Option<WorkTarget> {
        repo_context::default_child_work_target_from_epic(child, epic)
    }

    fn origin_note(&self, origin: &str, repro: &str, affected: &str) -> String {
        crate::mcp::tools::core::task::lifecycle::review_loop::origin_note(origin, repro, affected)
    }

    fn finding_label(&self) -> &'static str {
        crate::mcp::tools::core::task::lifecycle::review_loop::FINDING_LABEL
    }

    fn finding_labels(&self, labels: &mut Vec<String>, triage: &FindingTriage) {
        crate::finding_triage::finding_labels(labels, triage);
    }

    fn shell_command_invocations(&self, command: &str) -> Vec<(String, Vec<String>)> {
        crate::hooks::handlers::handlers_events::shell_command_invocations(command)
    }

    fn shell_heredocs(&self, command: &str) -> Vec<HeredocBody> {
        crate::hooks::handlers::handlers_events::shell_heredocs(command)
            .into_iter()
            .map(|body| HeredocBody {
                program: body.program(),
                text: body.text.to_string(),
                terminated: body.terminated,
            })
            .collect()
    }

    fn ancestor(&self, repo: &Path, from: &str, to: &str) -> Option<bool> {
        crate::qa_batch::ancestor(repo, from, to)
    }

    fn production_affected(
        &self,
        cas_root: &Path,
        repo: &Path,
        target: &str,
        base: &str,
        source: &str,
    ) -> Result<Vec<(String, String)>, String> {
        crate::qa_batch::production::affected(cas_root, repo, target, base, source)
    }

    fn production_merge_tree_candidate(
        &self,
        repo: &Path,
        base: &str,
        source: &str,
    ) -> Result<ProductionCandidate, String> {
        crate::qa_batch::production::merge_tree_candidate(repo, base, source)
    }

    fn production_admit_scoped(
        &self,
        cas_root: &Path,
        repo: &Path,
        candidate: &ProductionCandidate,
        scope: &[(String, String)],
    ) -> Result<(), String> {
        crate::qa_batch::production::admit_scoped(cas_root, repo, candidate, None, None, scope)
    }

    fn merged_deliveries(&self, cas_root: &Path, subject: &MergeSubject) -> Vec<Task> {
        crate::peer_ask_gate::merged_deliveries(
            cas_root,
            &crate::peer_ask_gate::MergeSubject {
                pr: subject.pr,
                branch: subject.branch.clone(),
                repo: subject.repo.clone(),
                ..Default::default()
            },
        )
    }

    #[cfg(test)]
    fn premerge_attempt(&self, root: &Path, repo: &Path, task: &Task) -> Result<String, String> {
        let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing("owner".into());
        core.open_agent_store()
            .unwrap()
            .register(&Agent::new_with_role(
                "owner".into(),
                "supervisor".into(),
                cas_types::AgentRole::Supervisor,
            ))
            .unwrap();
        let held = core.prepare_premerge_verification(task, repo, "factory/w", "main");
        assert!(held.is_err(), "an unreviewed delivery cannot merge");
        match cas_store::get_latest_verification_dispatch(root, &task.id).unwrap() {
            Some(dispatch) => Ok(dispatch.id),
            None => Err(format!("{:?}", held.err())),
        }
    }
}
