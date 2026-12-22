//! Bind build routing and durable retries to live factory sessions and MCP admission.
use std::path::Path;

use super::workflow_host::Host;
use crate::factory_build_routing::{BuildRoutingHooks, Recipe, RoutingSession};
use crate::factory_ci_retry::{
    CI_PENDING_RETRY_ARMED, CiRetryHooks, CiStatus, MergeFuture, MergeOutcome, PR_MERGE_QUEUED,
    Retry,
};
use crate::mcp::tools::core::task::lifecycle::merge_close::CLOSE_HELD;
use crate::mcp::tools::core::workflow::{self, gate_hold};
use crate::mcp::tools::service::factory_ops;
use crate::mcp::{AgentIdentitySource, CasCore};
use crate::ui::factory::SessionManager;
use rmcp::model::ContentBlock;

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
            let lane_ctx = crate::factory_auth_health::collect_lane_capability_context(root, lane)
                .map_err(|reason| format!("spawn refused: {reason}"))?;
            let quota_now = chrono::Utc::now();
            let provider_quota = (lane_ctx.any_gateway_harness
                && cas_factory::is_frontier_balanced_lane(lane))
            .then(|| crate::provider_quota::read_for_root(Some(root), false))
            .filter(|snapshot| snapshot.is_ok());
            let mut specs = factory_ops::build_lane_spawn_specs_with_quota(
                1,
                lane,
                None,
                None,
                &lane_ctx.snapshot,
                provider_quota.as_ref(),
                quota_now,
            )?
            .0;
            let spec = specs.remove(0);
            if cas_mux::gateway::routes_worker_client(root, spec.cli.backend().name()) {
                let agy_model = (spec.cli == cas_mux::SupervisorCli::Agy)
                    .then(|| spec.model.as_deref())
                    .flatten();
                if agy_model.is_some() || !lane_ctx.gateway_models_by_cli.contains_key(&spec.cli) {
                    cas_mux::gateway::verify_worker_route(
                        root,
                        spec.cli.backend().name(),
                        agy_model,
                    )
                    .map_err(|reason| format!("spawn refused: {reason}"))?;
                }
            }
            return serde_json::to_string(&spec).map_err(|error| error.to_string());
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
        // cas-8ac3: on a receipt target the retry waits on its landing candidate.
        if let Some(status) = workflow::candidate_ci_status(root, request, |log| {
            cas_factory_runtime::factory::daemon::runtime::ci_watch::failing_tests(log).collect()
        }) {
            return status;
        }
        let lane = request
            .fast_lane
            .then(|| crate::fast_lane::configured(root))
            .flatten();
        workflow::retry_ci_status(
            lane.as_ref(),
            request.delivery.as_ref().map(|run| (request.branch.as_str(), run)),
            &request.sha,
            &request.target,
            &request.repo,
            &request.ci_sha,
        )
    }

    fn rerun(&self, cwd: &Path, repo: &str, run: &str, failed_only: bool) -> bool {
        workflow::rerun_workflow_run(cwd, repo, run, failed_only)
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
            Ok::<_, anyhow::Error>(match result {
                Err(error) => match error.data.as_ref().and_then(|data| data["reason"].as_str()) {
                    Some(CI_PENDING_RETRY_ARMED) => MergeOutcome::Pending,
                    Some(gate_hold::GATE_HOLD_QUEUED) => {
                        MergeOutcome::Held(error.message.into_owned())
                    }
                    Some(reason) if workflow::REVIEW_HOLD_REASONS.contains(&reason) => {
                        MergeOutcome::Reviewing
                    }
                    _ => MergeOutcome::Refused(format!(
                        "merge admission refused: {}",
                        error.message
                    )),
                },
                Ok(result) if result.is_error == Some(true) => {
                    let detail = result
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    MergeOutcome::Refused(format!("merge handler refused: {detail}"))
                }
                Ok(result) => MergeOutcome::Accepted {
                    queued: result
                        .structured_content
                        .as_ref()
                        .and_then(|data| data["reason"].as_str())
                        == Some(PR_MERGE_QUEUED),
                    // A pending fast-lane receipt retries its own close.
                    close_held: result.content.iter().find_map(|content| match content {
                        ContentBlock::Text(text) => text.text.split_once(CLOSE_HELD)
                            .map(|(_, gate)| gate.trim().to_string())
                            .filter(|gate| !gate.contains("FAST LANE RECEIPT PENDING")),
                        _ => None,
                    }),
                },
            })
        })
    }
}
