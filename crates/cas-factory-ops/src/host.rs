//! Application services the factory operations call back into.
//!
//! The `cas` application owns MCP handlers, hooks, the factory UI, accounts
//! and the QA batch, which all depend on this crate. It installs one
//! [`FactoryOpsHost`] at startup; the operations reach those services only
//! through it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use cas_factory::{CapabilityEvidence, RouteIdentity};
use cas_pty::{Harness, HarnessConformanceReceipt};
use cas_runtime::bounded_process::Deadline;
use cas_store::{AgentStore, ProductionCandidate, TaskStore};
use cas_types::{Agent, Rule, Task, WorkTarget};

use crate::factory_preflight::BinaryObservation;
use crate::qa_registry::Safety;

/// One heredoc body in a shell command.
pub struct HeredocBody {
    /// The program the heredoc feeds, when the header names one.
    pub program: Option<String>,
    pub text: String,
    /// Whether the closing delimiter was found.
    pub terminated: bool,
}

/// A journey the impact engine selected: status, kind, required evidence and
/// invariants by ID as (statement, check).
pub type JourneySelection = (String, Option<String>, String, BTreeMap<String, (String, String)>);

/// One managed review-scratch row the host sweep visited.
pub struct ReviewScratchRow {
    pub path: PathBuf,
    pub bytes: u64,
    pub reclaimed_bytes: u64,
    pub disposition: String,
}

/// The host's managed review-scratch sweep for one project.
pub struct ReviewScratchSweep {
    pub incomplete: bool,
    pub rows: Vec<ReviewScratchRow>,
    /// The sweep's own report, rendered.
    pub rendered: String,
}

/// The merge a verifier hold is looked up for.
pub struct MergeSubject {
    pub pr: Option<u64>,
    pub branch: Option<String>,
    /// `owner/repo` the PR merges in, when known.
    pub repo: Option<String>,
}

/// Services the `cas` application provides to the factory operations.
pub trait FactoryOpsHost: Send + Sync {
    // Worktrees.

    /// Request-local elapsed phase; the phase ends when the guard drops.
    fn mutation_phase(&self, name: &'static str) -> Box<dyn std::any::Any>;
    /// Mark the current request's merge outcome unconfirmed.
    fn merge_outcome_unconfirmed(&self);
    /// Refuse while a registered shared server still runs from `worktree`.
    fn ensure_worktree_unused_by_shared_servers(
        &self,
        cas_root: &Path,
        worktree: &Path,
    ) -> std::io::Result<()>;
    /// Whether only Cassy-managed sync changes are staged in `repo_root`.
    fn staged_sync_only(&self, repo_root: &Path) -> bool;

    // Coordination.

    /// Scan live factory runtimes for a binding repair, reaping dead receipts
    /// when `reap`.
    fn capture_runtime_inventory(
        &self,
        reap: bool,
    ) -> Box<dyn crate::coordination::binding_repair::RuntimeInventorySource>;

    // Daemon maintenance.

    /// Recover a vanished worker's held tasks; returns the recovered task IDs.
    fn recover_worker_vanished(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        agent: &Agent,
        held_task_ids: &[String],
        reason: &str,
    ) -> Vec<String>;
    /// Recover expired leases whose holders died; one task-ID list per holder.
    fn recover_expired_leases_for_dead_holders(
        &self,
        cas_root: &Path,
        agent_store: &dyn AgentStore,
        expired: &[(String, String)],
        stale_threshold_secs: i64,
    ) -> Vec<Vec<String>>;
    /// File the cleanup task for a retired draft rule.
    fn file_retired_rule_cleanup(
        &self,
        cas_root: &Path,
        tasks: &dyn TaskStore,
        rule: &Rule,
        version: &str,
    ) -> anyhow::Result<()>;
    /// File cleanup tasks for expired stakeholder rule reviews.
    fn file_expired_review_cleanups(&self, cas_root: &Path) -> anyhow::Result<usize>;

    // Artifacts.

    /// Which tasks the current project shows, snapshotted once per lookup.
    fn visible_tasks(&self, root: &Path) -> Box<dyn Fn(&Task) -> bool>;
    /// The task's QA evidence directory.
    fn evidence_dir(&self, root: &Path, task: &Task) -> anyhow::Result<PathBuf>;
    /// Whether no QA sandbox (known or unknown) suppresses host cleanup.
    fn automatic_retention_allowed(&self, root: &Path) -> bool;
    /// The source machine a routed build came from.
    fn routed_from(&self, task: &Task) -> Option<String>;
    /// Whether a train park names a host worker for `task`.
    fn has_train_park_host_worker(&self, cas_root: &Path, task: &Task) -> bool;
    /// The task-note prefix a sealed train park writes.
    fn train_park_note(&self) -> &'static str;
    /// Whether a live or unverifiable native process still uses review output.
    fn review_output_in_use_until(&self, path: &Path, lease: &std::fs::File, deadline: Instant) -> bool;
    /// Sweep the project's managed review scratch.
    fn collect_review_scratch(&self, cas_root: &Path, apply: bool, deadline: Option<Instant>) -> ReviewScratchSweep;

    // Preflight.

    /// Bounded capability evidence for one harness route.
    #[allow(clippy::too_many_arguments)]
    fn probe_harness(
        &self,
        harness: Harness,
        model: &str,
        account_dir: Option<&str>,
        binary: &BinaryObservation,
        receipt: Option<&HarnessConformanceReceipt>,
        now_ms: u64,
        deadline: Deadline,
    ) -> (RouteIdentity, CapabilityEvidence);
    /// Signed-in, non-retiring Codex account directories under `home`.
    fn codex_account_dirs(&self, home: &Path) -> Vec<String>;
    /// Every Codex home Cassy may launch a worker with: the default home and
    /// each discovered account, whatever its login state (cas-7ffa).
    fn codex_homes(&self) -> Vec<PathBuf>;
    /// The running binary's Git hash and build date, each `unknown` when unset.
    fn build_identity(&self) -> (&'static str, &'static str);
    /// A repository probe sharing one collection deadline.
    fn repo_probe(
        &self,
        deadline: Deadline,
        timeout: std::time::Duration,
        limit: usize,
    ) -> Box<dyn crate::factory_preflight::RepositoryProbe>;
    /// The CAS tool names this build registers.
    fn compiled_cas_tool_names(&self) -> Vec<String>;
    /// The cached upstream MCP proxy health snapshot.
    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(
        &self,
        cas_root: &Path,
    ) -> Result<crate::factory_preflight::ProxySnapshotInput, crate::factory_preflight::ProxyEvidenceFailure>;

    // Prompt revalidation.

    /// The factory branch a close measures for `task` and `assignee`.
    fn measured_branch(&self, repo: &Path, task: &Task, assignee: &str) -> String;
    /// Whether a delivery's content is present on the target.
    fn delivery_content(
        &self,
        repo: &Path,
        branch_tip: &str,
        target_tip: &str,
    ) -> crate::prompt_revalidation::DeliveryContent;
    /// The prefix supervisor guidance starts with.
    fn supervisor_prefix(&self) -> &'static str;

    // Gates.

    /// Record a successful tool call for the efficiency ledger.
    fn tool_succeeded(&self, cas_root: &Path, actor: &str, tool: &str, action: &str, task_id: Option<&str>);

    // QA evidence and passes.

    /// The impact engine's journeys and safety for `files` changed at `head`.
    fn impact_selection(
        &self,
        repo: &Path,
        qa: &cas_runtime::config::QaConfig,
        files: &[String],
        head: &str,
    ) -> Result<(BTreeMap<String, JourneySelection>, Option<Safety>), String>;
    /// The registered agent an assignee names, by ID or name.
    fn resolve_agent_identity(&self, agents: &dyn AgentStore, assignee: &str) -> Option<Agent>;
    /// The repository root a work target resolves to.
    fn repo_root(&self, cas_root: &Path, target: &WorkTarget) -> Result<PathBuf, String>;
    /// The work target a child inherits from its epic, unless pinned.
    fn default_child_work_target_from_epic(&self, child: &Task, epic: &Task) -> Option<WorkTarget>;
    /// The finding-origin note a follow-up task carries.
    fn origin_note(&self, origin: &str, repro: &str, affected: &str) -> String;
    /// The label every review or QA finding carries.
    fn finding_label(&self) -> &'static str;
    /// Replace a task's severity, reach and journey labels from its triage.
    fn finding_labels(&self, labels: &mut Vec<String>, triage: &cas_types::FindingTriage);
    /// Program invocations in a shell command, as (name, arguments).
    fn shell_command_invocations(&self, command: &str) -> Vec<(String, Vec<String>)>;
    /// Heredoc bodies in a shell command.
    fn shell_heredocs(&self, command: &str) -> Vec<HeredocBody>;
    /// Whether `from` is an ancestor of `to`; `None` when Git cannot tell.
    fn ancestor(&self, repo: &Path, from: &str, to: &str) -> Option<bool>;
    /// Production-batch journeys a PR affects, as (journey, reason).
    fn production_affected(
        &self,
        cas_root: &Path,
        repo: &Path,
        target: &str,
        base: &str,
        source: &str,
    ) -> Result<Vec<(String, String)>, String>;
    /// The merge-tree candidate a PR would ship.
    fn production_merge_tree_candidate(&self, repo: &Path, base: &str, source: &str) -> Result<ProductionCandidate, String>;
    /// Admit a production candidate against its batch QA scope.
    fn production_admit_scoped(
        &self,
        cas_root: &Path,
        repo: &Path,
        candidate: &ProductionCandidate,
        scope: &[(String, String)],
    ) -> Result<(), String>;
    /// Open deliveries a merge would land.
    fn merged_deliveries(&self, cas_root: &Path, subject: &MergeSubject) -> Vec<Task>;

    /// Run one premerge verification attempt for a test peer reviewer.
    #[cfg(any(test, feature = "test-support"))]
    fn premerge_attempt(&self, root: &Path, repo: &Path, task: &Task) -> Result<String, String> {
        let _ = (root, repo, task);
        Err("premerge attempts need the cas application host".into())
    }
}

static HOST: OnceLock<&'static dyn FactoryOpsHost> = OnceLock::new();

/// Install the application host. Later installs are ignored.
pub fn install(host: &'static dyn FactoryOpsHost) {
    let _ = HOST.set(host);
}

/// The installed application host.
///
/// # Panics
///
/// When no host is installed: every `cas` entry point installs one before it
/// reaches the factory operations. This crate's own unit tests fall back to
/// [`UnitTestHost`].
pub fn host() -> &'static dyn FactoryOpsHost {
    if let Some(host) = HOST.get() {
        return *host;
    }
    #[cfg(test)]
    {
        &UnitTestHost
    }
    #[cfg(not(test))]
    panic!("cas-factory-ops host not installed; call cas_factory_ops::host::install first")
}

/// This crate's unit tests run without the `cas` application. Worktree
/// instrumentation has no request, shared server or managed sync to consult,
/// so those calls are neutral; every other call fails the test, which then
/// belongs in the application's tests.
#[cfg(test)]
struct UnitTestHost;

#[cfg(test)]
fn needs_application(service: &str) -> ! {
    panic!("{service} needs the cas application host; test this path from cas-cli")
}

#[cfg(test)]
impl FactoryOpsHost for UnitTestHost {
    fn mutation_phase(&self, _name: &'static str) -> Box<dyn std::any::Any> {
        Box::new(())
    }
    fn merge_outcome_unconfirmed(&self) {}
    fn ensure_worktree_unused_by_shared_servers(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        Ok(())
    }
    fn staged_sync_only(&self, _: &Path) -> bool {
        false
    }
    fn capture_runtime_inventory(
        &self,
        _: bool,
    ) -> Box<dyn crate::coordination::binding_repair::RuntimeInventorySource> {
        needs_application("capture_runtime_inventory")
    }
    fn recover_worker_vanished(&self, _: &Path, _: &dyn AgentStore, _: &Agent, _: &[String], _: &str) -> Vec<String> {
        needs_application("recover_worker_vanished")
    }
    fn recover_expired_leases_for_dead_holders(
        &self,
        _: &Path,
        _: &dyn AgentStore,
        _: &[(String, String)],
        _: i64,
    ) -> Vec<Vec<String>> {
        needs_application("recover_expired_leases_for_dead_holders")
    }
    fn file_retired_rule_cleanup(&self, _: &Path, _: &dyn TaskStore, _: &Rule, _: &str) -> anyhow::Result<()> {
        needs_application("file_retired_rule_cleanup")
    }
    fn file_expired_review_cleanups(&self, _: &Path) -> anyhow::Result<usize> {
        needs_application("file_expired_review_cleanups")
    }
    fn visible_tasks(&self, _: &Path) -> Box<dyn Fn(&Task) -> bool> {
        needs_application("visible_tasks")
    }
    fn evidence_dir(&self, _: &Path, _: &Task) -> anyhow::Result<PathBuf> {
        needs_application("evidence_dir")
    }
    fn automatic_retention_allowed(&self, _: &Path) -> bool {
        needs_application("automatic_retention_allowed")
    }
    fn routed_from(&self, _: &Task) -> Option<String> {
        needs_application("routed_from")
    }
    fn has_train_park_host_worker(&self, _: &Path, _: &Task) -> bool {
        needs_application("has_train_park_host_worker")
    }
    fn train_park_note(&self) -> &'static str {
        needs_application("train_park_note")
    }
    fn review_output_in_use_until(&self, _: &Path, _: &std::fs::File, _: Instant) -> bool {
        needs_application("review_output_in_use_until")
    }
    fn collect_review_scratch(&self, _: &Path, _: bool, _: Option<Instant>) -> ReviewScratchSweep {
        needs_application("collect_review_scratch")
    }
    fn probe_harness(
        &self,
        _: Harness,
        _: &str,
        _: Option<&str>,
        _: &BinaryObservation,
        _: Option<&HarnessConformanceReceipt>,
        _: u64,
        _: Deadline,
    ) -> (RouteIdentity, CapabilityEvidence) {
        needs_application("probe_harness")
    }
    fn codex_account_dirs(&self, _: &Path) -> Vec<String> {
        needs_application("codex_account_dirs")
    }
    fn codex_homes(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn build_identity(&self) -> (&'static str, &'static str) {
        ("unknown", "unknown")
    }
    fn repo_probe(
        &self,
        _: Deadline,
        _: std::time::Duration,
        _: usize,
    ) -> Box<dyn crate::factory_preflight::RepositoryProbe> {
        needs_application("repo_probe")
    }
    fn compiled_cas_tool_names(&self) -> Vec<String> {
        needs_application("compiled_cas_tool_names")
    }
    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(
        &self,
        _: &Path,
    ) -> Result<crate::factory_preflight::ProxySnapshotInput, crate::factory_preflight::ProxyEvidenceFailure> {
        needs_application("proxy_snapshot")
    }
    fn measured_branch(&self, _: &Path, _: &Task, _: &str) -> String {
        needs_application("measured_branch")
    }
    fn delivery_content(&self, _: &Path, _: &str, _: &str) -> crate::prompt_revalidation::DeliveryContent {
        needs_application("delivery_content")
    }
    fn supervisor_prefix(&self) -> &'static str {
        needs_application("supervisor_prefix")
    }
    fn tool_succeeded(&self, _: &Path, _: &str, _: &str, _: &str, _: Option<&str>) {
        needs_application("tool_succeeded")
    }
    fn impact_selection(
        &self,
        _: &Path,
        _: &cas_runtime::config::QaConfig,
        _: &[String],
        _: &str,
    ) -> Result<(BTreeMap<String, JourneySelection>, Option<Safety>), String> {
        needs_application("impact_selection")
    }
    fn resolve_agent_identity(&self, _: &dyn AgentStore, _: &str) -> Option<Agent> {
        needs_application("resolve_agent_identity")
    }
    fn repo_root(&self, _: &Path, _: &WorkTarget) -> Result<PathBuf, String> {
        needs_application("repo_root")
    }
    fn default_child_work_target_from_epic(&self, _: &Task, _: &Task) -> Option<WorkTarget> {
        needs_application("default_child_work_target_from_epic")
    }
    fn origin_note(&self, _: &str, _: &str, _: &str) -> String {
        needs_application("origin_note")
    }
    fn finding_label(&self) -> &'static str {
        needs_application("finding_label")
    }
    fn finding_labels(&self, _: &mut Vec<String>, _: &cas_types::FindingTriage) {
        needs_application("finding_labels")
    }
    fn shell_command_invocations(&self, _: &str) -> Vec<(String, Vec<String>)> {
        needs_application("shell_command_invocations")
    }
    fn shell_heredocs(&self, _: &str) -> Vec<HeredocBody> {
        needs_application("shell_heredocs")
    }
    fn ancestor(&self, _: &Path, _: &str, _: &str) -> Option<bool> {
        needs_application("ancestor")
    }
    fn production_affected(&self, _: &Path, _: &Path, _: &str, _: &str, _: &str) -> Result<Vec<(String, String)>, String> {
        needs_application("production_affected")
    }
    fn production_merge_tree_candidate(&self, _: &Path, _: &str, _: &str) -> Result<ProductionCandidate, String> {
        needs_application("production_merge_tree_candidate")
    }
    fn production_admit_scoped(
        &self,
        _: &Path,
        _: &Path,
        _: &ProductionCandidate,
        _: &[(String, String)],
    ) -> Result<(), String> {
        needs_application("production_admit_scoped")
    }
    fn merged_deliveries(&self, _: &Path, _: &MergeSubject) -> Vec<Task> {
        needs_application("merged_deliveries")
    }
}
