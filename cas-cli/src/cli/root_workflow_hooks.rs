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

#[cfg(test)]
impl super::init::StyledColors for crate::test_env_guard::TestEnvGuard {
    type Guard = crate::test_support::StyledColorGuard;

    fn styled_colors(&self) -> Self::Guard {
        Self::Guard::new(self)
    }
}

impl crate::accounts::FinalRootCleanupHooks for Application {
    type LaunchEnvironment = crate::hub::launch_env::LaunchEnvironment;

    fn is_account_profile_name(name: &str) -> bool {
        super::account_picker::is_account_profile_name(name)
    }

    fn claude_login_state(profile: &str, folder: &Path) -> crate::account_registry::LoginState {
        super::claude::probe_login_state(profile, folder)
    }

    fn launch_environment(
        cli: cas_mux::SupervisorCli,
        profile: &str,
        root: &Path,
    ) -> Result<Self::LaunchEnvironment, String> {
        crate::hub::launch_env::resolve_for_project(cli, Some(profile), Some(root))
            .map_err(|error| error.to_string())
    }
}

impl crate::factory_target_cache::TargetCacheHooks for Application {
    type ProcessGroup = crate::ui::factory::process_groups::TrackedProcessGroup;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    type Core = CasCore;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    type Service = crate::mcp::CasService;

    #[cfg(target_os = "macos")]
    fn live_target_cache_worktrees(
        agents: &dyn cas_store::AgentStore,
        root: &Path,
    ) -> Vec<PathBuf> {
        crate::mcp::tools::service::factory_ops::live_target_cache_worktrees(agents, root)
    }

    fn shutdown_worktree_safety(path: &Path, local: bool, targets: &[String]) -> (String, bool) {
        crate::mcp::tools::service::factory_ops::shutdown_worktree_safety(path, local, targets)
    }

    fn process_groups(root: &Path) -> std::io::Result<Vec<Self::ProcessGroup>> {
        crate::ui::factory::process_groups::list(root)
    }

    fn group_may_be_live(group: &Self::ProcessGroup) -> bool {
        crate::ui::factory::process_groups::may_be_live(group)
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn track_group(
        root: &Path,
        worker: &str,
        session: &str,
        pgid: u32,
    ) -> std::io::Result<Self::ProcessGroup> {
        crate::ui::factory::process_groups::track(root, worker, session, pgid)
    }
}

mod snapshot {
    use super::*;
    use crate::hooks::handlers::handlers_middle::factory_inbox;
    use crate::mcp::tools::service::{agent_search_system::message, factory_ops};
    use crate::supervisor_message_wakes::{self, BatchFacts};
    use crate::ui::factory::daemon::runtime::{
        progress_watchdog, prompt_queue_jobs, queue_and_events::RowFacts,
    };
    use cas_store::QueuedPrompt;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    impl crate::state_snapshot::host::SnapshotHooks for Application {
        type RowFacts = RowFacts;

        const STALL_WINDOWS: &'static [(&'static str, i64)] = &[
            (
                "supervisor_stalled",
                crate::ui::factory::SUPERVISOR_STALL_REFIRE_SECS,
            ),
            ("progress_stalled", progress_watchdog::QUIET_SECS),
        ];
        const STARTUP_SOURCE: &'static str = queue_and_events::SUPERVISOR_STARTUP_SOURCE;

        fn answered_blocker_alert(root: &Path, row: &QueuedPrompt) -> bool {
            task::block_hold::answered_blocker_alert(root, row)
        }

        fn operator_clock() -> String {
            message::operator_clock_at(chrono::Utc::now())
        }

        fn owns_factory_inbox(input: &HookInput) -> bool {
            factory_inbox::owns_factory_inbox(input)
        }

        fn is_peer_copy(prompt: &str) -> bool {
            message::parse_peer_copy(prompt).is_some()
        }

        fn wake_ledger(root: &Path) -> anyhow::Result<Arc<Mutex<rusqlite::Connection>>> {
            prompt_queue_jobs::job_thread_store(
                "supervisor_message_wakes",
                root,
                supervisor_message_wakes::open_ledger,
            )
        }

        fn prompt_queue(root: &Path) -> anyhow::Result<Arc<dyn cas_store::PromptQueueStore>> {
            prompt_queue_jobs::job_thread_prompt_queue(root)
        }

        fn transcript_path(root: &Path, agent: &cas_types::Agent) -> Option<PathBuf> {
            factory_ops::worker_transcript_path_for_agent(root, agent)
        }

        fn wake_named_ids(prompt: &str) -> Vec<i64> {
            factory_inbox::wake_named_ids(prompt)
        }
    }

    impl BatchFacts for HashMap<i64, RowFacts> {
        fn can_batch(&self, id: i64) -> bool {
            self.get(&id).is_some_and(|fact| {
                fact.assignment_stale.is_none()
                    && fact.deferred_inbox.is_none()
                    && fact.lifecycle_task.is_none()
                    && fact.merge_request.is_none()
            })
        }

        fn set_senders(&mut self, id: i64, senders: Vec<String>) {
            self.entry(id).or_default().message_senders = senders;
        }

        fn set_batch(&mut self, id: i64, passengers: Vec<QueuedPrompt>, senders: Vec<String>) {
            let fact = self.get_mut(&id).unwrap();
            fact.message_batch = passengers;
            fact.message_senders = senders;
        }
    }
}
