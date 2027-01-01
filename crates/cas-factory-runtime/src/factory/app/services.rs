//! Host callbacks for operations owned by the CLI, session hooks and task service.
//! The application installs its host when the library loads, so off-loop reads
//! and standalone spawn helpers that run without a FactoryApp instance use it.

use cas_types::Task;
use std::path::Path;
use std::sync::OnceLock;

static HOST: crate::host_slot::Slot<dyn Host> = OnceLock::new();

pub fn install<H: Host + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn Host, std::any::TypeId::of::<H>());
}

#[track_caller]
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

    fn adopt_delivery(
        &self,
        root: &Path,
        id: &str,
        worker: &str,
        cwd: &Path,
        supervisor: &str,
    ) -> anyhow::Result<Option<SpawnAdoption>>;

    fn ci_pending(&self, root: &Path, branch: &str, target: &str, repo: &Path) -> bool;
    fn tag_ships_delivery(&self, repo: &Path, task: &Task, tag_sha: &str) -> bool;
    fn delivery_merged(&self, record: &Task, target: &str, repo: &Path) -> Option<bool>;
}
