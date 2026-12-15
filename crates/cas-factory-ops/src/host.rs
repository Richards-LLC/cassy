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

    /// The capability route key for a harness, model and account profile.
    fn harness_route_identity(&self, harness: Harness, model: &str, account_profile: &str) -> RouteIdentity;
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
    /// The running binary's Git hash and build date, each `unknown` when unset.
    fn build_identity(&self) -> (&'static str, &'static str);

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
/// reaches the factory operations.
pub fn host() -> &'static dyn FactoryOpsHost {
    *HOST
        .get()
        .expect("cas-factory-ops host not installed; call cas_factory_ops::host::install first")
}
