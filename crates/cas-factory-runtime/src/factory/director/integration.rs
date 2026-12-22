//! The director shares transcript checks with is-wedged, liveness with
//! worker_status and delivery validation with task close. The factory app
//! installs their host when the library loads.

use std::path::Path;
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

#[track_caller]
pub(super) fn host() -> &'static dyn DirectorHost {
    crate::host_slot::get(&HOST).expect("Cassy director host is not installed")
}

pub use cas_observe::worker_liveness::{Liveness, Observation};

pub trait DirectorHost: Send + Sync {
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
    cas_review_facts::pushed_delivery::pushed_delivery_tip(repo, task, branch, tip).is_ok()
        && cas_landing::commit_identity::delivery_tip_belongs_to_task(repo, task, branch, tip)
}
