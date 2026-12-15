//! Bind factory checks to the same repository and delivery evidence as MCP.
use std::path::Path;
use std::time::Duration;

use cas_types::Task;

use super::tools::core::task::lifecycle::close_ops::{self, DeliveryContentPresence};
use super::tools::core::task::repo_context::{self, BoundedRepoError, BoundedRepoProbe};
use crate::bounded_process::{BoundedCommandError, Deadline};
use crate::factory_preflight::{
    self, FactoryPreflightHooks, RepositoryFacts, RepositoryFailure, RepositoryProbe,
};
#[cfg(feature = "mcp-proxy")]
use crate::factory_preflight::{ProxyEvidenceFailure, ProxySnapshotInput};
use crate::prompt_revalidation::{self, DeliveryContent, PromptRevalidationHooks};

impl FactoryPreflightHooks for factory_preflight::Application {
    fn repo_probe(
        &self,
        deadline: Deadline,
        timeout: Duration,
        limit: usize,
    ) -> impl RepositoryProbe {
        BoundedRepoProbe::new(deadline, timeout, limit)
    }

    fn compiled_cas_tool_names(&self) -> Vec<String> {
        super::CasService::registered_tool_names_for_build()
    }

    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(&self, cas_root: &Path) -> Result<ProxySnapshotInput, ProxyEvidenceFailure> {
        use super::ProxySnapshotReadErrorKind as Kind;

        super::read_proxy_snapshot_cache(cas_root)
            .map(|snapshot| snapshot.health.into())
            .map_err(|error| match error.kind {
                Kind::Missing => ProxyEvidenceFailure::Missing,
                Kind::Invalid => ProxyEvidenceFailure::Invalid,
                Kind::ConfigInvalid => ProxyEvidenceFailure::ConfigInvalid,
                Kind::ConfigMismatch => ProxyEvidenceFailure::Stale,
                Kind::Unavailable => ProxyEvidenceFailure::Unavailable,
            })
    }
}

impl RepositoryProbe for BoundedRepoProbe {
    fn git_output(&self, root: &Path, args: &[&str]) -> Result<String, BoundedCommandError> {
        self.output(root, args).map_err(|error| match error {
            BoundedRepoError::TimedOut => BoundedCommandError::TimedOut,
            _ => BoundedCommandError::Io,
        })
    }

    fn collect_repository_facts(
        &self,
        project_root: &Path,
        cas_root: &Path,
    ) -> Result<RepositoryFacts, RepositoryFailure> {
        use cas_types::WorkTarget;

        let map_error = |error, unavailable| match error {
            BoundedRepoError::TimedOut => RepositoryFailure::TimedOut,
            BoundedRepoError::CandidateLimit => RepositoryFailure::CandidateLimit,
            BoundedRepoError::Unavailable => unavailable,
            BoundedRepoError::Ambiguous => RepositoryFailure::Ambiguous,
            BoundedRepoError::StaleBinding => RepositoryFailure::StaleBinding,
        };
        let branch = self
            .output(project_root, &["symbolic-ref", "--short", "HEAD"])
            .map_err(|error| {
                map_error(
                    error,
                    RepositoryFailure::Missing("Active Git branch could not be resolved; detached HEAD needs a named branch."),
                )
            })?;
        if branch.is_empty() {
            return Err(RepositoryFailure::Missing(
                "Active Git branch is empty; select the intended branch.",
            ));
        }
        let active = repo_context::resolve_path_context_bounded(
            project_root,
            &branch,
            self,
        )
        .map_err(|error| map_error(error, RepositoryFailure::Missing("Active checkout identity could not be resolved from its canonical project ID or origin remote.")))?;
        let cas_project = cas_root.parent().unwrap_or(cas_root);
        let configured = repo_context::resolve_path_context_bounded(
            cas_project,
            &branch,
            self,
        )
        .map_err(|error| map_error(error, RepositoryFailure::Missing("Cassy project identity could not be resolved from its canonical project ID or origin remote.")))?;
        if active.repo_selector != configured.repo_selector
            || active.repo_root != configured.repo_root
        {
            return Err(RepositoryFailure::Wrong);
        }
        let target = WorkTarget {
            repo_selector: active.repo_selector.clone(),
            target_branch: branch.clone(),
        };
        match repo_context::resolve_repo_context_bounded(cas_root, &target, self) {
            Ok(context)
                if context.repo_selector == active.repo_selector
                    && context.repo_root == active.repo_root =>
            {
                Ok(RepositoryFacts {
                    selector: context.repo_selector,
                    target_branch: branch,
                })
            }
            Ok(_) => Err(RepositoryFailure::Wrong),
            Err(error) => Err(map_error(error, RepositoryFailure::Wrong)),
        }
    }
}

impl PromptRevalidationHooks for prompt_revalidation::Application {
    fn measured_branch(&self, repo: &Path, task: &Task, assignee: &str) -> String {
        close_ops::close_measured_factory_branch(repo, task, assignee)
    }

    fn delivery_content(&self, repo: &Path, branch_tip: &str, target_tip: &str) -> DeliveryContent {
        match close_ops::delivery_content_presence_on_target(repo, branch_tip, target_tip) {
            DeliveryContentPresence::Present { .. }
            | DeliveryContentPresence::Superseded { .. } => DeliveryContent::Present,
            DeliveryContentPresence::Dropped { .. } => DeliveryContent::Dropped,
            DeliveryContentPresence::Unknown { .. } => DeliveryContent::Unknown,
        }
    }

    fn supervisor_prefix(&self) -> &'static str {
        super::tools::core::guidance::supervisor_prefix()
    }
}

#[cfg(test)]
mod factory_preflight_tests;

/// cas-ec74 — the producer half of cas-0147, proved end to end.
///
/// cas-0147 fixed the CONSUMER (the prompt revalidation gate) so a
/// microsecond of clock drift no longer destroyed a notification. cas-ec74
/// fixes the PRODUCER so the drift does not exist in the first place: the
/// store returns the stamp it persisted, and the occurrence is derived from
/// that return value instead of from a second `Utc::now()`.
///
/// These tests drive a real `SqliteTaskStore` rather than fabricated
/// timestamps, so they fail if either half regresses — a store that stops
/// returning its persisted stamp, or a gate that goes back to exact equality.
#[cfg(test)]
mod cas_ec74_producer_round_trip_tests;
