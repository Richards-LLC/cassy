//! Application policies supplied to artifact and factory operations.

use std::path::{Path, PathBuf};

use cas_store::AgentStore;
use cas_types::{Agent, WorkTarget};

use crate::{factory_capacity_wait, factory_review_scratch, factory_worker_check};

impl factory_capacity_wait::FactoryCapacityHooks for factory_capacity_wait::Application {
    fn task_assignee_matches_agent(
        &self,
        agents: &dyn AgentStore,
        assignee: Option<&str>,
        worker: &Agent,
    ) -> bool {
        crate::mcp::tools::core::task::task_assignee_matches_agent(agents, assignee, worker)
    }

    fn supervisor_name(&self, agents: &dyn AgentStore, session: &str) -> Option<String> {
        use crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor;

        resolve_worker_supervisor(agents, Some(session)).map(|owner| owner.name)
    }
}

impl factory_review_scratch::ReviewScratchHooks for factory_review_scratch::Application {
    fn repo_root(&self, cas: &Path, target: &WorkTarget) -> anyhow::Result<PathBuf> {
        crate::mcp::tools::core::task::repo_context::resolve_repo_context(cas, target)
            .map(|context| context.repo_root)
            .map_err(anyhow::Error::msg)
    }

    fn resolve_agent_identity(&self, agents: &dyn AgentStore, assignee: &str) -> Option<Agent> {
        crate::mcp::tools::core::task::resolve_agent_identity(agents, assignee)
    }

    fn seed_review_target_from_worker(
        &self,
        cas: &Path,
        source: &Path,
        checkout: &Path,
    ) -> anyhow::Result<Option<(String, u64, u64)>> {
        let seed = crate::ui::factory::seed_review_target_from_worker(cas, source, checkout)?;
        Ok(seed.map(|stats| (stats.snapshot, stats.files, stats.bytes)))
    }
}

impl factory_worker_check::WorkerCheckHooks for factory_worker_check::Application {
    type Core = crate::mcp::CasCore;

    fn cli_core(&self, cas_root: &Path) -> Self::Core {
        Self::Core::for_cli(cas_root.to_path_buf())
    }

    fn supervisor_context<'a>(&self, core: &'a Self::Core) -> Option<(&'a Path, String)> {
        let supervisor = core.resolve_live_supervisor_authority().ok()?;
        Some((&core.cas_root, supervisor.id))
    }

    fn resolve_agent_identity(&self, agents: &dyn AgentStore, assignee: &str) -> Option<Agent> {
        crate::mcp::tools::core::task::resolve_agent_identity(agents, assignee)
    }

    fn seed_worker_target_from_baseline(&self, cas_root: &Path, repo: &Path) -> anyhow::Result<()> {
        crate::ui::factory::seed_worker_target_from_baseline(cas_root, repo).map(|_| ())
    }
}

#[cfg(all(test, unix))]
impl factory_worker_check::WorkerHookTest for factory_worker_check::Application {
    fn handle_pre_tool_use(
        &self,
        request: &cas_core::hooks::types::HookInput,
        root: Option<&Path>,
    ) -> Result<cas_core::hooks::types::HookOutput, crate::error::MemError> {
        crate::hooks::handlers::handle_pre_tool_use(request, root)
    }
}
