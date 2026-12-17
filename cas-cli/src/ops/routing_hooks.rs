//! Bind build routing and durable retries to live factory sessions and MCP admission.
use std::path::Path;

use super::workflow_host::Host;
use crate::factory_build_routing::{BuildRoutingHooks, Recipe, RoutingSession};
use crate::factory_ci_retry::{CiRetryHooks, CiStatus, MergeFuture, MergeOutcome, Retry};
use crate::mcp::tools::core::workflow::{self, gate_hold};
use crate::mcp::tools::service::factory_ops;
use crate::mcp::tools::service::merge_response::{self, Settled};
use crate::mcp::{AgentIdentitySource, CasCore};
use crate::ui::factory::SessionManager;

impl BuildRoutingHooks for Host {
    fn sessions(&self) -> Result<Vec<RoutingSession>, String> {
        let sessions = SessionManager::new()
            .list_sessions_read_only()
            .map_err(|error| error.to_string())?;
        Ok(sessions
            .into_iter()
            .map(|session| RoutingSession {
                name: session.name,
                project_dir: session.metadata.project_dir,
                workers: session
                    .metadata
                    .workers
                    .into_iter()
                    .map(|worker| (worker.name, worker.pid))
                    .collect(),
            })
            .collect())
    }

    fn worker_spec(&self, root: &Path, recipe: &Recipe) -> Result<String, String> {
        if let Some(lane) = recipe.lane.as_deref() {
            let snapshot = crate::factory_preflight::collect_live_capability_snapshot();
            let mut specs = factory_ops::build_lane_spawn_specs(1, lane, None, None, &snapshot)?.0;
            return serde_json::to_string(&specs.remove(0)).map_err(|error| error.to_string());
        }
        factory_ops::build_spawn_spec_json_with_project_config(
            recipe.cli.as_deref(),
            recipe.model.as_deref(),
            recipe.effort.as_deref(),
            Some(root.join("config.toml")),
        )
    }

    fn worker_tool_prefix(&self, worker: &cas_types::Agent) -> &'static str {
        factory_ops::worker_cli_from_agent(worker)
            .backend()
            .capabilities()
            .tool_prefix
    }
}

impl CiRetryHooks for Host {
    fn gate_released(&self, root: &Path, request: &Retry) -> bool {
        gate_hold::in_flight(root, &request.repo, &request.target).is_none()
    }

    fn ci_status(&self, root: &Path, request: &Retry) -> CiStatus {
        let lane = request
            .fast_lane
            .then(|| crate::fast_lane::configured(root))
            .flatten();
        workflow::retry_ci_status(
            lane.as_ref(),
            &request.sha,
            &request.target,
            &request.repo,
            &request.ci_sha,
        )
    }

    fn rerun(&self, cwd: &Path, repo: &str, run: &str) -> bool {
        workflow::rerun_workflow_run(cwd, repo, run)
    }

    fn merge_checked(
        &self,
        root: &Path,
        request: &Retry,
        supervisor: &cas_types::Agent,
        gate_released: bool,
    ) -> MergeFuture<'_> {
        let root = root.to_path_buf();
        let request = request.clone();
        let supervisor = supervisor.id.clone();
        Box::pin(async move {
            let core = CasCore::with_daemon(root, None, None);
            core.bind_agent_identity(supervisor, AgentIdentitySource::ServerInternal)
                .map_err(|e| anyhow::anyhow!("retry identity binding failed: {e}"))?;
            let result = core
                .worktree_merge_checked(
                    &request.worktree,
                    request.force,
                    request.task_id(),
                    request.allow_trunk,
                    request.cleanup,
                    Some(&request),
                    None,
                    gate_released,
                )
                .await;
            let settled = merge_response::settle(&core, request.task_id(), request.allow_trunk, &Ok(result), ());
            Ok::<_, anyhow::Error>(merge_outcome(settled))
        })
    }
}

/// cas-38c3: the daemon re-entry's outcome, mapped directly from the merge
/// handler's one post-processor. A verdict-held merge with a production batch
/// QA ask still needs its walk staffed, so it is not quiet.
pub(crate) fn merge_outcome(settled: Settled) -> MergeOutcome {
    match settled {
        Settled::Landed { close_held } => MergeOutcome::Landed { close_held },
        Settled::QueuedOnVerdict { batch: None, .. } | Settled::HeldQuiet => MergeOutcome::HeldQuiet,
        Settled::QueuedOnVerdict { dispatch, batch: Some(batch) } => MergeOutcome::HeldNeedsAction {
            hold: merge_response::PRODUCTION_BATCH_QA_REQUIRED.to_string(),
            detail: format!("verification dispatch {dispatch} reviews this candidate, and the approved merge also needs production batch QA; staff its browser walk now: {batch}"),
        },
        Settled::Pending => MergeOutcome::Pending,
        Settled::GateHeld(message) => MergeOutcome::GateHeld(message),
        Settled::HeldNeedsAction { hold, message } => MergeOutcome::HeldNeedsAction { hold, detail: message },
        Settled::Refused { message, ci_red } => MergeOutcome::Refused { detail: message, ci_red },
    }
}
