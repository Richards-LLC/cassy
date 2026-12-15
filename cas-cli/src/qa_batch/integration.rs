//! Ports for delivery and review evidence owned by the application.

use cas_types::{Agent, Task, WorkTarget};
use std::path::{Path, PathBuf};

pub(crate) struct Application;

pub(crate) enum DeliveryContent {
    Present,
    Dropped(Vec<String>),
    Unknown,
}

pub(crate) struct DeliveryRange<'a> {
    pub base: Option<&'a str>,
    pub anchor: &'a str,
    pub shipped: &'a str,
    pub task_id: &'a str,
}

pub(crate) trait DeliveryEvidence {
    type ReceiptWindow;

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
    fn squash_qa_anchor(
        &self, repo: &Path, target: &str, window: &Self::ReceiptWindow, task: &Task, head: &str,
    ) -> Option<String>;
    fn qa_paths(
        &self, repo: &Path, target: &str, history: &[cas_store::LeaseHistoryEntry], task: &Task, anchor: &str,
    ) -> Option<Vec<String>>;
    fn content(&self, repo: &Path, target: &str, delivery: &DeliveryRange<'_>) -> DeliveryContent;
    fn prewalk<'a>(&self, repo: &Path, target: &str, deliveries: impl Iterator<Item = DeliveryRange<'a>>);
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

pub(crate) trait ReportVerdict {
    fn covered(&self) -> bool;
    fn approved(&self) -> bool;
    fn retire_stale(self, root: &Path) -> Result<(), String>;
    fn recheck(&self, conn: &rusqlite::Connection, task: &Task) -> Result<(), &'static str>;
}

pub(crate) enum MemberClose {
    NotEligible,
    Closed { notice: String },
    AlreadyClosed,
    Held(String),
}

#[derive(Clone, Copy)]
pub(crate) enum DeliveryApproval {
    Current,
    Legacy,
}

pub(crate) trait ReviewEvidence {
    type Verdict: ReportVerdict;
    type CloseOutcome: Clone;

    fn resolve_agent(&self, agents: &dyn cas_store::AgentStore, token: &str) -> Option<Agent>;
    fn mechanical(&self, task: &Task, repo: &Path) -> bool;
    fn forces_verifier(&self, task: &Task) -> bool;
    fn reviewed_delivery(
        &self, root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
    ) -> Result<Option<DeliveryApproval>, String>;
    fn read_report(
        &self, conn: &rusqlite::Connection, verification_on: bool, task: &Task,
    ) -> Result<Self::Verdict, String>;
    fn green_ci(&self, repo: &Path, anchor: &str) -> bool;
    fn release_outcome(&self, outcome: MemberClose) -> Self::CloseOutcome;

    #[cfg(test)]
    fn before_member_write(&self, task: &str);
    #[cfg(test)]
    fn before_member_cas(&self, task: &str);
}

#[cfg(test)]
pub(crate) trait BatchTestEvidence: ReviewEvidence {
    type Candidate: serde::Serialize;
    type CycleStamp: serde::Serialize;
    type Preview: serde::Serialize;

    fn ledger_check(&self, path: &Path, task: Option<&Task>) -> crate::qa_ledger::Report;
    fn ledger_check_task(&self, root: &Path, path: &Path, task: &Task) -> crate::qa_ledger::Report;
    fn raw_merge_denial(&self, root: &Path, repo: &Path, role: &str, command: &str) -> Option<String>;
    fn candidate_prefix(&self) -> &'static str;
    fn visual_evidence(
        &self, root: &Path, task: &Task, dir: &Path, repo: &Path, head: &str, base: Option<&str>,
    ) -> Result<Vec<PathBuf>, String>;
    fn cli_has_agent(&self, root: &Path) -> bool;
    fn report_proof(&self, root: &Path, task: &Task) -> Result<Option<String>, String>;
    fn current_cycle(
        &self, conn: &rusqlite::Connection, task: &Task, anchor: &str,
    ) -> Result<Option<String>, String>;
    fn preview(
        &self, scope: super::ReleaseScope, members: std::collections::BTreeMap<String, Self::CloseOutcome>,
    ) -> Self::Preview;
    fn before_terminal_write(&self, task: &str, hook: impl FnOnce() + Send + 'static);
    fn before_terminal_cas(&self, task: &str, hook: impl FnOnce() + Send + 'static);
}
