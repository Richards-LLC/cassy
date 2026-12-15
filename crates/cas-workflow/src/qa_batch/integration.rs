//! Ports for delivery and review evidence owned by the application.

use cas_types::{Agent, Task, WorkTarget};
use std::path::{Path, PathBuf};

pub use crate::host::Application;

pub enum DeliveryContent {
    Present,
    Dropped(Vec<String>),
    Unknown,
}

pub struct DeliveryRange<'a> {
    pub base: Option<&'a str>,
    pub anchor: &'a str,
    pub shipped: &'a str,
    pub task_id: &'a str,
}

pub trait DeliveryEvidence {
    fn owns_task(&self, task: &Task, root: &Path, project: Option<&str>) -> bool;
    fn work_target(&self, task: &Task, parent: Option<&Task>) -> Option<WorkTarget>;
    fn repo_answers_to(&self, repo: &Path, selector: &str) -> bool;
    fn repo_context(&self, root: &Path, target: &WorkTarget) -> Result<(PathBuf, String), String>;
    fn parent_branch(
        &self, worktree: Option<String>, epic: Option<String>, epic_target: Option<String>, repo: &Path,
    ) -> Result<String, String>;
    fn default_branch(&self, repo: &Path) -> Result<String, String>;
    fn delivery_branch(&self, repo: &Path, task: &Task) -> Option<String>;
    fn delivery_tip(&self, repo: &Path, task: &Task, branch: &str) -> Option<String>;
    fn owns_tip(&self, repo: &Path, task: &Task, branch: &str, tip: &str) -> bool;
    fn owns_range_commit(&self, repo: &Path, task: &Task, commits: &str) -> bool;
    fn approved_merge_parents(&self, task: &Task) -> Vec<String>;
    fn is_integrated(&self, repo: &Path, head: &str, target: &str) -> bool;
    fn squash_match(&self, repo: &Path, head: &str, target: &str) -> Option<String>;
    /// `window` is the application's commit-receipt window, handed back unchanged.
    fn squash_qa_anchor(
        &self, repo: &Path, target: &str, window: &dyn std::any::Any, task: &Task, head: &str,
    ) -> Option<String>;
    fn qa_paths(
        &self, repo: &Path, target: &str, history: &[cas_store::LeaseHistoryEntry], task: &Task, anchor: &str,
    ) -> Option<Vec<String>>;
    fn content(&self, repo: &Path, target: &str, delivery: &DeliveryRange<'_>) -> DeliveryContent;
    fn prewalk(&self, repo: &Path, target: &str, deliveries: &mut dyn Iterator<Item = DeliveryRange<'_>>);
    fn path_reverted(&self, repo: &Path, base: &str, anchor: &str, target: &str, task: &str, path: &str) -> bool;
    fn generated_output(&self, repo: &Path, path: &str) -> bool;
    fn has_delivery_source(&self, repo: &Path, base: &str, anchor: &str, task: &str) -> bool;
    fn drop_review_matches(
        &self, repo: &Path, anchor: &str, target: &str, paths: &[String], reason: &str,
    ) -> bool;
    fn is_candidate_subject(&self, subject: &str) -> bool;
    fn prepared_tree(&self, repo: &Path, base: &str, source: &str) -> Option<String>;
    fn regenerated_tree(&self, repo: &Path, base: &str, source: &str) -> Result<String, String>;
}

pub trait ReportVerdict {
    fn covered(&self) -> bool;
    fn approved(&self) -> bool;
    fn retire_stale(self: Box<Self>, root: &Path) -> Result<(), String>;
    fn recheck(&self, conn: &rusqlite::Connection, task: &Task) -> Result<(), &'static str>;
}

/// What a release member's close did. Serialized exactly as the application's
/// own merge-close outcome, so stored receipts keep their JSON.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberClose {
    /// The task does not carry a published merge the release may close for.
    NotEligible,
    /// This call closed the task; `notice` reports the worker notification.
    Closed { notice: String },
    /// Someone else (normally the worker) closed it first.
    AlreadyClosed,
    /// A gate still holds the task open; its text is the next action.
    Held(String),
}

#[derive(Clone, Copy)]
pub enum DeliveryApproval {
    Current,
    Legacy,
}

pub trait ReviewEvidence {
    fn resolve_agent(&self, agents: &dyn cas_store::AgentStore, token: &str) -> Option<Agent>;
    fn mechanical(&self, task: &Task, repo: &Path) -> bool;
    fn forces_verifier(&self, task: &Task) -> bool;
    fn reviewed_delivery(
        &self, root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
    ) -> Result<Option<DeliveryApproval>, String>;
    fn read_report(
        &self, conn: &rusqlite::Connection, verification_on: bool, task: &Task,
    ) -> Result<Box<dyn ReportVerdict>, String>;
    fn green_ci(&self, repo: &Path, anchor: &str) -> bool;
}
