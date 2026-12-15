//! Bind factory checks to the same repository and delivery evidence as MCP.
use std::path::Path;

use super::tools::core::task::repo_context::{self, BoundedRepoError, BoundedRepoProbe};
use crate::bounded_process::BoundedCommandError;
use crate::factory_preflight::{RepositoryFacts, RepositoryFailure, RepositoryProbe};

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
