//! The director shares transcript checks with is-wedged, liveness with
//! worker_status and delivery validation with task close. The factory app
//! installs their host when the library loads.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use cas_mux::SupervisorCli;
use cas_types::{Agent, Task};
use chrono::{DateTime, Utc};

pub(super) use cas_runtime::worker_process::BackgroundProcessState;

static HOST: OnceLock<&'static dyn DirectorHost> = OnceLock::new();

pub(crate) fn install(host: &'static dyn DirectorHost) {
    let _ = HOST.set(host);
}

pub(super) fn host() -> &'static dyn DirectorHost {
    *HOST.get().expect("Cassy director host is not installed")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Liveness {
    AwaitingFirstPrompt,
    Executing,
    WaitingForInput,
    BudgetAborted,
    Stalled,
    Dead,
}

#[derive(Debug, Clone)]
pub(crate) struct Observation {
    pub state: Liveness,
    pub evidence: String,
}

impl Observation {
    pub(crate) fn detail(&self) -> String {
        let state = match self.state {
            Liveness::AwaitingFirstPrompt => "awaiting_first_prompt",
            Liveness::Executing => "executing",
            Liveness::WaitingForInput => "waiting_for_input",
            Liveness::BudgetAborted => "budget_aborted",
            Liveness::Stalled => "stalled",
            Liveness::Dead => "dead",
        };
        format!("liveness: {state} ({})", self.evidence)
    }
}

pub(crate) struct WorkerTranscript {
    pub transcript_path: Option<PathBuf>,
    pub cli: SupervisorCli,
}

pub(crate) struct StallEvidence {
    pub executing: bool,
    pub worktree_activity_age: Option<Duration>,
}

pub(crate) trait DirectorHost: Send + Sync {
    fn resolve_worker_transcript(&self, cas_root: &Path, worker: &str) -> Option<WorkerTranscript>;
    fn transcript_fresh_window(&self) -> Duration;
    fn activity_fresh_window(&self, cli: SupervisorCli) -> Duration;
    fn transcript_mtime_age(&self, path: &Path) -> Option<Duration>;
    fn transcript_has_in_flight_tool_call(&self, path: &Path, cli: SupervisorCli) -> bool;
    fn child_progress(&self, agent: &Agent, now: DateTime<Utc>) -> Option<DateTime<Utc>>;
    fn worker_liveness_for_agent(
        &self,
        cas_root: &Path,
        agent: &Agent,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> Observation;
    fn worker_stall_evidence(
        &self,
        cas_root: &Path,
        worker: &str,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> Option<StallEvidence>;

    #[cfg(test)]
    fn codex_transcript_fresh_window(&self) -> Duration;
    #[cfg(test)]
    fn grok_transcript_fresh_window(&self) -> Duration;
    #[cfg(test)]
    fn assert_codex_rollout(&self, root: &tempfile::TempDir, worker: &Agent, rollout: &Path);
    #[cfg(test)]
    fn route_qa_rejection(&self, root: &Path, rejected: &cas_types::QaPass, reviewer: &str)
    -> String;
    #[cfg(test)]
    fn for_each_terminal_notice(&self, check: &dyn Fn(super::DirectorData, Task, &str, bool));
}

/// Before park, a CI signal must prove both publication and task ownership.
pub(super) fn is_pushed_task_delivery(repo: &Path, task: &Task, branch: &str, tip: &str) -> bool {
    let services = crate::ui::factory::app::services::services();
    services.pushed_delivery(repo, task, branch, tip).is_ok()
        && services.delivery_belongs(repo, task, branch, tip)
}
