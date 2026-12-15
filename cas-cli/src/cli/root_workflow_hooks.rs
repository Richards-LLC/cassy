//! CLI bindings for workflow operations that need live hooks, task lifecycle or CI.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use cas_core::hooks::{ContextScorer, ContextStores, HookInput};
use cas_types::{Entry, Task};

use crate::hooks;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose;
use crate::mcp::tools::core::task::{self, lifecycle::close_ops, repo_context};
use crate::qa_batch::ReleaseInventory;
use crate::qa_batch::integration::MemberClose;
use crate::release_reconcile::{ParentOutcome, ReleaseCore, ReleaseHooks};
use crate::ui::factory::daemon::runtime::{
    ci_watch::{CiTransport, GhCiTransport},
    queue_and_events,
};

impl cas_delivery::retrieval_eval::RetrievalHooks for crate::ops::delivery_host::Host {
    fn build_context(&self, input: &HookInput, limit: usize, root: &Path) -> crate::Result<String> {
        hooks::build_context(input, limit, root)
    }

    fn open_scorer(&self, root: &Path) -> crate::Result<Box<dyn ContextScorer>> {
        hooks::HybridContextScorer::open_with_graph(root)
            .map(|scorer| Box::new(scorer) as Box<dyn ContextScorer>)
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

impl ReleaseHooks for crate::ops::workflow_host::Host {
    fn release_repo(&self, root: &Path) -> Result<PathBuf, String> {
        close_ops::resolve_close_gate_repo_root(root)
    }

    fn release_core(&self, root: &Path) -> ReleaseCore {
        Arc::new(CasCore::for_cli(root.into()))
    }

    fn owns_proof(&self, owner: &Task, root: &Path, project_id: &str) -> bool {
        task::task_owned_by_project(owner, root, Some(project_id))
    }

    // `CasCore::close_release_inventory_with_checkpoint` without its async
    // wrapper: the member close is synchronous and checkpoints each outcome.
    fn close_members(
        &self,
        core: &(dyn Any + Send + Sync),
        inventory: &ReleaseInventory,
        checkpoint: &mut dyn FnMut(&str, MemberClose) -> Result<(), String>,
    ) -> Result<(), String> {
        let core = release_cas_core(core);
        let repo = core.cas_root.parent().unwrap_or(&core.cas_root);
        crate::qa_batch::release_close::reconcile_members(
            &core.cas_root,
            repo,
            inventory,
            true,
            &mut |id: &str, outcome: MemberClose| checkpoint(id, outcome),
        )?;
        Ok(())
    }

    fn close_parent(
        &self,
        core: ReleaseCore,
        inventory: ReleaseInventory,
        id: String,
    ) -> Pin<Box<dyn Future<Output = ParentOutcome>>> {
        Box::pin(async move { release_cas_core(&*core).close_release_parent(&inventory, &id).await })
    }
}

/// The core `release_core` built; release reconciliation hands it back unchanged.
fn release_cas_core(core: &(dyn Any + Send + Sync)) -> &CasCore {
    core.downcast_ref::<CasCore>()
        .expect("the release core is the CasCore this host built")
}

/// `crate::release_reconcile::preview_release` in this application's
/// merge-close outcome, for callers that read `CassyMergeClose`.
pub(crate) fn preview_release(
    root: &Path,
    repo: &Path,
    inventory: &ReleaseInventory,
) -> Result<BTreeMap<String, CassyMergeClose>, String> {
    let members = cas_workflow::release_reconcile::preview_release(root, repo, inventory)?;
    Ok(members
        .into_iter()
        .map(|(id, outcome)| (id, CassyMergeClose::from(outcome)))
        .collect())
}

impl cas_delivery::pinned_lane::LaneRepository for crate::ops::delivery_host::Host {
    fn repo_answers_to(&self, repo: &Path, selector: &str) -> bool {
        repo_context::repo_answers_to(repo, selector)
    }

    fn default_branch(&self, repo: &Path) -> Option<String> {
        repo_context::resolve_default_branch(repo).ok()
    }
}

impl cas_delivery::pending_delivery::DeliveryHooks for crate::ops::delivery_host::Host {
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
        matches: &dyn Fn(&str, &str) -> bool,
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

impl cas_delivery::rule_refs::SpawnBrief for crate::ops::delivery_host::Host {
    fn latest_spawn_brief<'a>(&self, notes: &'a str) -> Option<&'a str> {
        queue_and_events::latest_spawn_brief(notes)
    }
}

impl crate::rapid_response::VerificationCycle for crate::ops::workflow_host::Host {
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
    use crate::delivery_app_tests::project_hold::{ProjectHoldHooks, Response};
    use crate::factory_build_routing::Application;
    use crate::mcp::CasService;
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

#[cfg(test)]
impl super::init::StyledColors for crate::test_env_guard::TestEnvGuard {
    type Guard = crate::test_support::StyledColorGuard;

    fn styled_colors(&self) -> Self::Guard {
        Self::Guard::new(self)
    }
}

impl cas_workflow::accounts::FinalRootCleanupHooks for crate::ops::workflow_host::Host {
    fn is_account_profile_name(&self, name: &str) -> bool {
        super::account_picker::is_account_profile_name(name)
    }

    fn claude_login_state(&self, profile: &str, folder: &Path) -> crate::account_registry::LoginState {
        super::claude::probe_login_state(profile, folder)
    }

    fn launch_environment(
        &self,
        cli: cas_mux::SupervisorCli,
        profile: &str,
        root: &Path,
    ) -> Result<crate::accounts::LaunchEnvironment, String> {
        let environment = crate::hub::launch_env::resolve_for_project(cli, Some(profile), Some(root))
            .map_err(|error| error.to_string())?;
        Ok(crate::accounts::LaunchEnvironment {
            executable: environment.executable,
            set: environment.set,
            remove: environment.remove,
        })
    }
}

impl crate::factory_target_cache::TargetCacheHooks for crate::ops::workflow_host::Host {
    #[cfg(target_os = "macos")]
    fn live_target_cache_worktrees(
        &self,
        agents: &dyn cas_store::AgentStore,
        root: &Path,
    ) -> Vec<PathBuf> {
        crate::mcp::tools::service::factory_ops::live_target_cache_worktrees(agents, root)
    }

    fn shutdown_worktree_safety(&self, path: &Path, local: bool, targets: &[String]) -> (String, bool) {
        crate::mcp::tools::service::factory_ops::shutdown_worktree_safety(path, local, targets)
    }

    fn process_groups(
        &self,
        root: &Path,
    ) -> std::io::Result<Vec<Box<dyn crate::factory_target_cache::ProcessGroup>>> {
        Ok(crate::ui::factory::process_groups::list(root)?
            .into_iter()
            .map(|group| Box::new(group) as Box<dyn crate::factory_target_cache::ProcessGroup>)
            .collect())
    }
}

impl crate::factory_target_cache::ProcessGroup
    for crate::ui::factory::process_groups::TrackedProcessGroup
{
    fn worker_name(&self) -> &str {
        &self.worker_name
    }

    fn may_be_live(&self) -> bool {
        crate::ui::factory::process_groups::may_be_live(self)
    }
}

mod snapshot {
    use super::*;
    use crate::hooks::handlers::handlers_middle::factory_inbox;
    use crate::mcp::tools::service::{agent_search_system::message, factory_ops};
    use crate::supervisor_message_wakes::{self, RowBatchFacts};
    use crate::ui::factory::daemon::runtime::{
        progress_watchdog, prompt_queue_jobs, queue_and_events::RowFacts,
    };
    use cas_store::QueuedPrompt;
    use std::sync::{Arc, Mutex};

    impl crate::state_snapshot::host::SnapshotHooks for crate::ops::workflow_host::Host {
        fn stall_windows(&self) -> &'static [(&'static str, i64)] {
            const STALL_WINDOWS: &[(&str, i64)] = &[
                (
                    "supervisor_stalled",
                    crate::ui::factory::SUPERVISOR_STALL_REFIRE_SECS,
                ),
                ("progress_stalled", progress_watchdog::QUIET_SECS),
            ];
            STALL_WINDOWS
        }

        fn startup_source(&self) -> &'static str {
            queue_and_events::SUPERVISOR_STARTUP_SOURCE
        }

        fn answered_blocker_alert(&self, root: &Path, row: &QueuedPrompt) -> bool {
            task::block_hold::answered_blocker_alert(root, row)
        }

        fn operator_clock(&self) -> String {
            message::operator_clock_at(chrono::Utc::now())
        }

        fn owns_factory_inbox(&self, input: &HookInput) -> bool {
            factory_inbox::owns_factory_inbox(input)
        }

        fn is_peer_copy(&self, prompt: &str) -> bool {
            message::parse_peer_copy(prompt).is_some()
        }

        fn wake_ledger(&self, root: &Path) -> anyhow::Result<Arc<Mutex<rusqlite::Connection>>> {
            prompt_queue_jobs::job_thread_store(
                "supervisor_message_wakes",
                root,
                supervisor_message_wakes::open_ledger,
            )
        }

        fn prompt_queue(&self, root: &Path) -> anyhow::Result<Arc<dyn cas_store::PromptQueueStore>> {
            prompt_queue_jobs::job_thread_prompt_queue(root)
        }

        fn wake_transcript_path(&self, root: &Path, agent: &cas_types::Agent) -> Option<PathBuf> {
            factory_ops::worker_transcript_path_for_agent(root, agent)
        }

        fn wake_named_ids(&self, prompt: &str) -> Vec<i64> {
            factory_inbox::wake_named_ids(prompt)
        }
    }

    impl RowBatchFacts for RowFacts {
        fn can_batch(&self) -> bool {
            self.assignment_stale.is_none()
                && self.deferred_inbox.is_none()
                && self.lifecycle_task.is_none()
                && self.merge_request.is_none()
        }

        fn set_senders(&mut self, senders: Vec<String>) {
            self.message_senders = senders;
        }

        fn set_batch(&mut self, passengers: Vec<QueuedPrompt>, senders: Vec<String>) {
            self.message_batch = passengers;
            self.message_senders = senders;
        }
    }
}
