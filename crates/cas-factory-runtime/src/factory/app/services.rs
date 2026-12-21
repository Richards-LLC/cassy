//! Host callbacks for operations owned by the CLI, session hooks and task service.
//! The application installs its host when the library loads, so off-loop reads
//! and standalone spawn helpers that run without a FactoryApp instance use it.

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, WorkTarget};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static HOST: crate::host_slot::Slot<dyn Host> = OnceLock::new();

pub fn install<H: Host + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn Host, std::any::TypeId::of::<H>());
}

pub fn services() -> &'static dyn Host {
    crate::host_slot::get(&HOST).expect("Cassy factory app host is not installed")
}

pub struct SpawnAdoption {
    pub branch: Option<String>,
    pub brief: String,
    pub notice: String,
}

pub trait Host: Send + Sync {
    fn claim_fallback(&self, root: &Path, session: &str) -> bool;
    fn session_context(
        &self,
        input: &cas_core::hooks::HookInput,
        limit: usize,
        root: &Path,
    ) -> Option<String>;
    fn queued_context(&self, prompt: &str, context: String) -> String;
    fn supervisor_prefix(&self) -> &'static str;

    fn epic_branch_name(&self, title: &str, epic_id: &str) -> String;
    fn repo_answers_to(&self, root: &Path, selector: &str) -> bool;
    fn resolve_repo_root(&self, root: &Path, target: &WorkTarget) -> Result<PathBuf, String>;
    fn default_child_target(&self, task: &Task, epic: &Task) -> Option<WorkTarget>;
    fn adopt_delivery(
        &self,
        root: &Path,
        id: &str,
        worker: &str,
        cwd: &Path,
        supervisor: &str,
    ) -> Option<SpawnAdoption>;
    fn require_review(&self, root: &Path, id: &str) -> Result<Option<String>, String>;
    fn block_hold(&self, store: &dyn TaskStore, id: &str)
    -> Result<Option<TaskBlockedHold>, String>;
    fn answered_blocker(&self, root: &Path, worker: &str, recipient: &str) -> bool;
    fn reset_note(
        &self,
        at: DateTime<Utc>,
        status: TaskStatus,
        assignee: Option<&str>,
        forced: bool,
        reason: &str,
    ) -> String;

    fn background_active(&self, pid: u32) -> bool;
    fn retire_dead_worker(
        &self,
        root: &Path,
        name: &str,
        session: Option<&str>,
    ) -> crate::Result<Option<usize>>;
    fn shutdown_guards(&self, root: &Path, agents: &[&Agent])
    -> Result<Vec<std::fs::File>, String>;
    fn recover_retired(
        &self,
        root: &Path,
        store: &dyn AgentStore,
        agent: &Agent,
        held: &[String],
        reason: &str,
    ) -> Vec<String>;

    fn assembly_proof_line(&self, notes: &str) -> Option<String>;
    fn delivery_belongs(&self, repo: &Path, task: &Task, branch: &str, tip: &str) -> bool;
    fn pushed_delivery(&self, repo: &Path, task: &Task, branch: &str, tip: &str)
    -> Result<(), String>;
    fn tip_ci(&self, tip: &str, repo: &Path) -> (&'static str, String);
    fn ci_pending(&self, root: &Path, branch: &str, target: &str, repo: &Path) -> bool;
    fn tag_ships_delivery(&self, repo: &Path, task: &Task, tag_sha: &str) -> bool;
    fn delivery_merged(&self, record: &Task, target: &str, repo: &Path) -> Option<bool>;
}
