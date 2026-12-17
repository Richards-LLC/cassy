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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tools::service::merge_response::{Joined, PRODUCTION_BATCH_QA_REQUIRED, settle};
    use serde_json::json;

    fn refused(message: &str, data: Option<serde_json::Value>) -> Joined {
        Ok(Err(rmcp::ErrorData::invalid_params(message.to_string(), data)))
    }

    /// cas-38c3 repair 5: the daemon re-entry classifies from structured
    /// reasons and gate codes only. Every hold it cannot continue is named;
    /// a verdict hold with a production batch QA ask keeps that staffing ask.
    #[test]
    fn a_reentry_names_every_hold_it_cannot_continue_cas_38c3() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let outcome = |joined: Joined| merge_outcome(settle(&core, Some("cas-x"), false, &joined, ()));
        fn held(hold: &str, detail: &str, outcome: MergeOutcome) -> bool {
            matches!(&outcome, MergeOutcome::HeldNeedsAction { hold: named, detail: text }
                if named == hold && text.contains(detail))
        }

        let batch = outcome(refused("verifier scheduled", Some(json!({"reason":"automatic_verifier_scheduled",
            "dispatch_id":"d-batch", "production_batch_qa":"PRODUCTION_BATCH_QA_REQUIRED candidate_sha=abc"}))));
        assert!(held(PRODUCTION_BATCH_QA_REQUIRED, "candidate_sha=abc", batch), "the staffing ask survives");
        assert!(root.join("verification-queued-merges/d-batch").exists(), "the verdict still continues the merge");
        assert_eq!(outcome(refused("verifier pending", Some(json!({"reason":"manual_verifier_pending","dispatch_id":"d-quiet"})))),
            MergeOutcome::HeldQuiet);
        let project = crate::gates::tag("G-92", "Project hold: Review plan");
        assert!(held("G-92", "Review plan", outcome(refused(&project, None))));
        assert!(held(PRODUCTION_BATCH_QA_REQUIRED, "candidate_sha=abc", outcome(refused(
            "PRODUCTION_BATCH_QA_REQUIRED candidate_sha=abc", Some(json!({"reason": PRODUCTION_BATCH_QA_REQUIRED}))))));
        assert!(held("review_recheck_failed", "recheck", outcome(refused("recheck", Some(json!({"reason":"review_recheck_failed"}))))));
        assert_eq!(outcome(refused("CI red", Some(json!({"reason":"ci_red","sha":"abc"})))),
            MergeOutcome::Refused { detail: "merge admission refused: CI red".into(), ci_red: Some("abc".into()) });
        assert_eq!(outcome(refused("queued", Some(json!({"reason": cas_types::TARGET_LOCK_QUEUED_RETRY})))), MergeOutcome::Pending);
        // An untagged mention is text, not a hold.
        assert!(matches!(outcome(refused("see the G-92 runbook", None)), MergeOutcome::Refused { ci_red: None, .. }));
    }
}
