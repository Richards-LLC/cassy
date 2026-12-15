//! CLI bindings for workflow operations that need live hooks, task lifecycle or CI.

use std::path::{Path, PathBuf};

use cas_core::hooks::{ContextScorer, ContextStores, HookInput};
use cas_types::{Entry, Task};

use crate::factory_build_routing::Application;
use crate::hooks;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::{self, lifecycle::close_ops, repo_context};
use crate::qa_batch::ReleaseInventory;
use crate::release_reconcile::{ParentOutcome, ReleaseHooks};
use crate::ui::factory::daemon::runtime::{
    ci_watch::{CiTransport, GhCiTransport},
    queue_and_events,
};

impl crate::retrieval_eval::RetrievalHooks for Application {
    fn build_context(&self, input: &HookInput, limit: usize, root: &Path) -> crate::Result<String> {
        hooks::build_context(input, limit, root)
    }

    fn open_scorer(&self, root: &Path) -> crate::Result<impl ContextScorer + 'static> {
        hooks::HybridContextScorer::open_with_graph(root)
    }

    fn session_stores<'a>(&self, root: &Path, input: &HookInput) -> ContextStores<'a> {
        let session = hooks::handlers::session_query::session_query_context(root, input);
        ContextStores {
            recent_files: session.recent_files,
            carried_prompt: session.carried_prompt,
            git_branch: session.git_branch,
            agent_id: session.agent_id,
            ..ContextStores::empty()
        }
    }

    fn contextual_overlap_bonus(&self, entry: &Entry, query: &str) -> f32 {
        hooks::scorer::contextual_overlap_bonus(entry, query)
    }
}

impl ReleaseHooks for Application {
    type MemberOutcome = task::lifecycle::merge_close::CassyMergeClose;
    type Core = CasCore;

    fn release_repo(&self, root: &Path) -> Result<PathBuf, String> {
        close_ops::resolve_close_gate_repo_root(root)
    }

    fn release_core(&self, root: &Path) -> Self::Core {
        CasCore::for_cli(root.into())
    }

    fn owns_proof(&self, owner: &Task, root: &Path, project_id: &str) -> bool {
        task::task_owned_by_project(owner, root, Some(project_id))
    }

    async fn close_members(
        &self,
        core: &Self::Core,
        inventory: &ReleaseInventory,
        checkpoint: &mut impl FnMut(&str, Self::MemberOutcome) -> Result<(), String>,
    ) -> Result<(), String> {
        core.close_release_inventory_with_checkpoint(inventory, checkpoint)
            .await?;
        Ok(())
    }

    async fn close_parent(
        &self,
        core: &Self::Core,
        inventory: &ReleaseInventory,
        id: &str,
    ) -> ParentOutcome {
        core.close_release_parent(inventory, id).await
    }
}

impl crate::pinned_lane::LaneRepository for Application {
    fn repo_answers_to(&self, repo: &Path, selector: &str) -> bool {
        repo_context::repo_answers_to(repo, selector)
    }

    fn default_branch(&self, repo: &Path) -> Option<String> {
        repo_context::resolve_default_branch(repo).ok()
    }
}

impl crate::pending_delivery::DeliveryHooks for Application {
    fn delivery_target(
        &self,
        root: &Path,
        task: &Task,
        epic: Option<Task>,
    ) -> Option<(PathBuf, String)> {
        if let Some(target) = close_ops::effective_close_work_target(task, epic.as_ref()) {
            let context = repo_context::resolve_repo_context(root, &target).ok()?;
            return Some((context.repo_root, context.target_branch));
        }
        let repo = close_ops::resolve_close_gate_repo_root(root).ok()?;
        let target = close_ops::resolve_close_parent_branch(
            None,
            epic.and_then(|epic| epic.branch),
            None,
            &repo,
        )
        .ok()?;
        Some((repo, target))
    }

    fn has_open_pull(
        &self,
        repo: &Path,
        branch: &str,
        matches: impl Fn(&str, &str) -> bool,
    ) -> bool {
        let Ok(github) = GhCiTransport::from_project(repo) else {
            return false;
        };
        let Ok(pulls) = github.merge_queue_pull_requests() else {
            return false;
        };
        pulls
            .iter()
            .any(|pr| matches(&pr.head_branch, &pr.head_sha))
            || (pulls.len() == 100
                && github.delivery_pull_requests(branch).is_ok_and(|pulls| {
                    pulls
                        .iter()
                        .any(|pr| pr.state == "OPEN" && matches(&pr.head_branch, &pr.head_sha))
                }))
    }
}

impl crate::rule_refs::SpawnBrief for Application {
    fn latest_spawn_brief<'a>(&self, notes: &'a str) -> Option<&'a str> {
        queue_and_events::latest_spawn_brief(notes)
    }
}

impl crate::rapid_response::VerificationCycle for Application {
    fn current_cycle(
        &self,
        conn: &rusqlite::Connection,
        task: &Task,
        anchor: &str,
    ) -> Result<Option<String>, String> {
        crate::mcp::tools::core::workflow::premerge_verification::cycle::current(conn, task, anchor)
    }
}

#[cfg(test)]
mod project_hold {
    use super::*;
    use crate::mcp::CasService;
    use crate::project_hold_tests::{ProjectHoldHooks, Response};
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, from_value, json};

    impl ProjectHoldHooks for Application {
        type Client = CasCore;

        fn session_start(
            &self,
            input: &HookInput,
            root: &Path,
        ) -> crate::Result<cas_core::hooks::HookOutput> {
            hooks::handle_session_start(input, Some(root))
        }

        fn hold_client(&self, root: &Path) -> Self::Client {
            CasCore::with_daemon(root.into(), None, None)
        }

        async fn ready(&self, client: &Self::Client) -> Response {
            client
                .cas_task_ready(Parameters(from_value(json!({})).unwrap()))
                .await
        }

        async fn list(&self, client: &Self::Client, query: Value) -> Response {
            client
                .cas_task_list(Parameters(from_value(query).unwrap()))
                .await
        }

        async fn merge_with_overrides(
            &self,
            client: &Self::Client,
            worker: &str,
            task: &str,
        ) -> Response {
            client
                .worktree_merge(
                    worker,
                    true,
                    Some(task),
                    true,
                    Some(true),
                    true,
                    Some("override"),
                )
                .await
        }

        async fn spawn(&self, client: Self::Client, session: &str, request: Value) -> Response {
            #[cfg(feature = "mcp-proxy")]
            let service = CasService::new(client, None);
            #[cfg(not(feature = "mcp-proxy"))]
            let service = CasService::new(client);
            service
                .factory_spawn_workers_in(
                    &crate::ops::fleet::FleetContext::operator(session),
                    from_value(request).unwrap(),
                )
                .await
        }
    }
}
