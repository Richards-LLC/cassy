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

static HOST: crate::host_slot::Slot<dyn DirectorHost> = OnceLock::new();

pub fn install<H: DirectorHost + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn DirectorHost, std::any::TypeId::of::<H>());
}

pub(super) fn host() -> &'static dyn DirectorHost {
    crate::host_slot::get(&HOST).expect("Cassy director host is not installed")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    AwaitingFirstPrompt,
    Executing,
    WaitingForInput,
    BudgetAborted,
    Stalled,
    Dead,
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub state: Liveness,
    pub evidence: String,
}

impl Observation {
    pub fn detail(&self) -> String {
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

pub struct WorkerTranscript {
    pub transcript_path: Option<PathBuf>,
    pub cli: SupervisorCli,
}

pub struct StallEvidence {
    pub executing: bool,
    pub worktree_activity_age: Option<Duration>,
}

pub trait DirectorHost: Send + Sync {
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

    #[cfg(any(test, feature = "test-support"))]
    fn codex_transcript_fresh_window(&self) -> Duration {
        unreachable!("installed by the cas test build")
    }
    #[cfg(any(test, feature = "test-support"))]
    fn grok_transcript_fresh_window(&self) -> Duration {
        unreachable!("installed by the cas test build")
    }
    #[cfg(any(test, feature = "test-support"))]
    fn assert_codex_rollout(&self, _root: &tempfile::TempDir, _worker: &Agent, _rollout: &Path) {
        unreachable!("installed by the cas test build")
    }
    #[cfg(any(test, feature = "test-support"))]
    fn route_qa_rejection(&self, _root: &Path, _rejected: &cas_types::QaPass, _reviewer: &str)
    -> String {
        unreachable!("installed by the cas test build")
    }
    #[cfg(any(test, feature = "test-support"))]
    fn for_each_terminal_notice(&self, _check: &dyn Fn(super::DirectorData, Task, &str, bool)) {
        unreachable!("installed by the cas test build")
    }
}

/// Before park, a CI signal must prove both publication and task ownership.
pub(super) fn is_pushed_task_delivery(repo: &Path, task: &Task, branch: &str, tip: &str) -> bool {
    let services = crate::factory::app::services::services();
    services.pushed_delivery(repo, task, branch, tip).is_ok()
        && cas_landing::commit_identity::delivery_tip_belongs_to_task(repo, task, branch, tip)
}
