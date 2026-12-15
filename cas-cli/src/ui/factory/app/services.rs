//! Host callbacks for operations owned by the CLI, session hooks and task service.
//! The factory binds these at compile time, including for off-loop reads and
//! standalone spawn helpers that run without a FactoryApp instance.

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task, TaskBlockedHold, TaskStatus, WorkTarget};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

pub(crate) trait Host {
    /// Shared with the director, which produces and consumes the observation.
    type Observation: Clone;
    const SERVICES: AppServices;
}

pub(crate) struct SpawnAdoption {
    pub branch: Option<String>,
    pub brief: String,
    pub notice: String,
}

pub(crate) struct AppServices {
    pub claim_fallback: fn(&Path, &str) -> bool,
    pub session_context: fn(&cas_core::hooks::HookInput, usize, &Path) -> Option<String>,
    pub queued_context: fn(&str, String) -> String,
    pub supervisor_prefix: fn() -> &'static str,

    pub epic_branch_name: fn(&str, &str) -> String,
    pub repo_answers_to: fn(&Path, &str) -> bool,
    pub resolve_repo_root: fn(&Path, &WorkTarget) -> Result<PathBuf, String>,
    pub default_child_target: fn(&Task, &Task) -> Option<WorkTarget>,
    pub adopt_delivery: fn(&Path, &str, &str, &Path, &str) -> Option<SpawnAdoption>,
    pub require_review: fn(&Path, &str) -> Result<Option<String>, String>,
    pub block_hold: fn(&dyn TaskStore, &str) -> Result<Option<TaskBlockedHold>, String>,
    pub answered_blocker: fn(&Path, &str, &str) -> bool,
    pub reset_note: fn(DateTime<Utc>, TaskStatus, Option<&str>, bool, &str) -> String,

    pub background_active: fn(u32) -> bool,
    pub retire_dead_worker: fn(&Path, &str, Option<&str>) -> crate::Result<Option<usize>>,
    pub shutdown_guards: fn(&Path, &[&Agent]) -> Result<Vec<std::fs::File>, String>,
    pub recover_retired: fn(&Path, &dyn AgentStore, &Agent, &[String], &str) -> Vec<String>,

    pub assembly_proof_line: fn(&str) -> Option<String>,
    pub delivery_belongs: fn(&Path, &Task, &str, &str) -> bool,
    pub pushed_delivery: fn(&Path, &Task, &str, &str) -> Result<(), String>,
    pub tip_ci: fn(&str, &Path) -> (&'static str, String),
    pub ci_pending: fn(&Path, &str, &str, &Path) -> bool,
    pub delivery_merged: fn(&Task, &str, &Path) -> Option<bool>,
}
