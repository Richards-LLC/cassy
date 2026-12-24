use super::task_assignments::retire_worker_identities;
use super::*;

pub(super) fn worker_registry_rows_for_shutdown<'a>(
    agents: &'a [cas_types::Agent],
    name: &str,
    factory_session: Option<&str>,
) -> Vec<&'a cas_types::Agent> {
    let mut matching: Vec<_> = agents
        .iter()
        .filter(|agent| {
            agent.name == name
                && agent.role == cas_types::AgentRole::Worker
                && factory_session
                    .is_none_or(|session| agent.factory_session.as_deref() == Some(session))
        })
        .collect();
    matching.sort_by_key(|agent| agent.registered_at);
    matching
}

/// Metadata key written on the agent record when shutdown preserved a dirty
/// worktree. The daemon reaper (Unit 3) reads this to drive TTL-based salvage.
const DIRTY_ON_SHUTDOWN_KEY: &str = "dirty_on_shutdown";

/// Longest a worker's kill-and-drop may hold a shutdown (GH #1363): the
/// 3 s TERM grace, SIGKILL and reap, with margin.
const WORKER_TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// cas-58a3: what a crashed worker's off-loop cleanup needs.
#[derive(Debug, Clone)]
pub struct CrashCleanup {
    pub cas_dir: std::path::PathBuf,
    pub factory_session: Option<String>,
    pub worker: String,
    /// The worker's tracked worktree, if any; reclaimed only when it holds no
    /// open task and is clean.
    pub worktree: Option<crate::worktree::WorkerRemovalPlan>,
}

/// cas-58a3: what the off-loop crash cleanup did to the worktree. `None` when
/// it was left alone (open tasks, or none tracked).
#[derive(Debug)]
pub struct CrashCleanupOutcome {
    pub worktree: Option<crate::worktree::WorktreeResult<RemoveOutcome>>,
}

pub const WORKER_CLEANUP_WARN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// cas-c7bf: longest an unfinished cleanup may block reexec. Its intent stays
/// on disk, and the next daemon image adopts and retries it.
pub const WORKER_CLEANUP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

pub struct WorkerCleanupJob {
    pub worker: String,
    pub occurrence: String,
    pub started: Instant,
    pub warned: bool,
    /// cas-c7bf: unfinished past [`WORKER_CLEANUP_DEADLINE`]; marked failed
    /// and no longer a reexec blocker.
    pub expired: bool,
    pub handle: std::thread::JoinHandle<CrashCleanupOutcome>,
    pub recovery_path: Option<PathBuf>,
}

impl WorkerCleanupJob {
    pub fn new(worker: String, handle: std::thread::JoinHandle<CrashCleanupOutcome>) -> Self {
        Self { worker, occurrence: uuid::Uuid::new_v4().to_string(), started: Instant::now(), warned: false, expired: false, handle, recovery_path: None }
    }
}

const WORKER_CLEANUP_QUEUE_SETTLE_AGE: std::time::Duration = std::time::Duration::from_secs(2);

/// Runs one persisted cleanup intent. `DeferredWorkerCleanup` lives in
/// `cas-workflow`, so the application's half is a function here.
fn run_deferred_cleanup(request: &DeferredWorkerCleanup, root: &std::path::Path) -> anyhow::Result<CrashCleanupOutcome> {
    let checkout = request.agent.metadata.get("clone_path").map(std::path::Path::new);
    if request.sweep_candidate_refs
        && let Some(repo) = request.worktree.as_ref().map(|(_, repo)| repo.as_path())
            .or(checkout).or_else(|| root.parent())
    {
        crate::factory_ci_retry::sweep_candidate_ci(repo, &request.agent.name, |_| true);
    }
    let Some(path) = checkout else { return Ok(CrashCleanupOutcome { worktree: None }); };
    if !path.exists() && !crate::factory_scratch::worker_target_dir(path).exists() {
        return Ok(CrashCleanupOutcome { worktree: None });
    }
    if let Some((worktree, _)) = &request.worktree {
        anyhow::ensure!(worktree.path.canonicalize()? == path.canonicalize()?, "cleanup worktree differs from its retired owner");
    }
    let agents: Vec<_> = std::iter::once(&request.agent).chain(&request.additional_agents).cloned().collect();
    if !crate::factory_target_cache::retirement::retire_workers_with_snapshot(root, &agents, &request.tasks)? {
        // A deliberate hold completes this attempt; frozen snapshots cannot
        // make progress by replaying at every subsequent daemon startup.
        return Ok(CrashCleanupOutcome { worktree: None });
    }
    let Some((worktree, repo_root)) = &request.worktree else {
        return Ok(CrashCleanupOutcome { worktree: None });
    };
    let outcome = crate::worktree::remove_worker_worktree_io(
        root,
        &crate::worktree::WorkerRemovalPlan {
            worker_name: request.agent.name.clone(),
            worktree: worktree.clone(),
            repo_root: repo_root.clone(),
        },
    );
    if let Ok(RemoveOutcome::DirtyDeferred(warning)) = &outcome {
        if let Err(error) = (|| -> anyhow::Result<()> {
            let agents = open_agent_store(root)?;
            flag_agent_dirty_on_shutdown(agents.as_ref(), &request.agent.id, &warning.path, warning.file_count)
        })()
        {
            tracing::warn!(%error, worker = %request.agent.name, "could not flag dirty cleanup output");
        }
    }
    Ok(CrashCleanupOutcome { worktree: Some(outcome) })
}

/// cas-58a3: the I/O half of [`FactoryApp::mark_worker_crashed`], for a job
/// lane. The interactive leader may have exited while a long-lived child
/// remains in its process group: reap the durable group before the lane is
/// eligible for respawn. Then reclaim the worktree only when all of the
/// worker's tasks are Closed (the supervisor has moved on) and the tree is
/// clean; by default it is preserved for respawn.
pub fn crash_cleanup_io(cleanup: &CrashCleanup) -> CrashCleanupOutcome {
    let name = cleanup.worker.as_str();
    if let Some(record) = crate::factory::process_groups::list(&cleanup.cas_dir)
        .unwrap_or_default()
        .into_iter()
        .find(|record| {
            record.worker_name == name
                && cleanup
                    .factory_session
                    .as_deref()
                    .is_none_or(|session| record.factory_session == session)
        })
    {
        if let Err(error) = crate::factory::process_groups::reap_blocking(&cleanup.cas_dir, &record) {
            tracing::warn!(
                worker = %name,
                pgid = record.pgid,
                error = %error,
                "crashed worker process group survived reap; retaining GC record"
            );
        }
    }

    let Some(plan) = cleanup.worktree.as_ref() else {
        return CrashCleanupOutcome { worktree: None };
    };
    let Ok(agent_store) = open_agent_store(&cleanup.cas_dir) else {
        return CrashCleanupOutcome { worktree: None };
    };
    let Some(agent) = agent_store
        .list(None)
        .ok()
        .and_then(|agents| agents.into_iter().find(|a| a.name == name))
    else {
        return CrashCleanupOutcome { worktree: None };
    };
    let agent_id = agent.id.clone();
    if worker_has_open_tasks(&cleanup.cas_dir, name, std::slice::from_ref(&agent_id)) {
        return CrashCleanupOutcome { worktree: None };
    }
    // Never orphan relocated output by deleting its checkout/provenance first.
    if crate::factory_scratch::worker_target_dir(&plan.worktree.path).exists()
        && !crate::factory_target_cache::retirement::retire_worker(&cleanup.cas_dir, &agent).unwrap_or(false)
    {
        return CrashCleanupOutcome { worktree: None };
    }
    let outcome = crate::worktree::remove_worker_worktree_io(&cleanup.cas_dir, plan);
    if let Ok(RemoveOutcome::DirtyDeferred(warning)) = &outcome
        && let Err(e) = flag_agent_dirty_on_shutdown(
            agent_store.as_ref(),
            &agent_id,
            &warning.path,
            warning.file_count,
        )
    {
        tracing::warn!("Failed to flag dirty_on_shutdown for agent '{agent_id}': {e}");
    }
    CrashCleanupOutcome {
        worktree: Some(outcome),
    }
}

/// Stamp `dirty_on_shutdown=true` (plus path + file count) onto the agent
/// record so the daemon reaper (Unit 3) can later salvage and reclaim the
/// orphaned worktree. Returns error only on store-level failures.
fn flag_agent_dirty_on_shutdown(
    agent_store: &dyn cas_store::AgentStore,
    agent_id: &str,
    path: &std::path::Path,
    file_count: usize,
) -> anyhow::Result<()> {
    let mut agent = agent_store.get(agent_id)?;
    let read = agent.clone();
    agent
        .metadata
        .insert(DIRTY_ON_SHUTDOWN_KEY.to_string(), "true".to_string());
    agent.metadata.insert(
        "dirty_worktree_path".to_string(),
        path.display().to_string(),
    );
    agent
        .metadata
        .insert("dirty_worktree_files".to_string(), file_count.to_string());
    agent_store.update_if_current(&read, &agent)?;
    Ok(())
}

/// Does this worker hold any non-Closed task, by name or by registered id? Used to decide whether
/// graceful shutdown can reclaim the worktree. On lookup failure we err on the
/// side of caution and treat the worker as still-busy so we never destroy work.
pub(super) fn worker_has_open_tasks(
    cas_dir: &std::path::Path,
    worker_name: &str,
    agent_ids: &[String],
) -> bool {
    match open_task_store_cached(cas_dir) {
        Ok(store) => match store.list(None) {
            Ok(tasks) => tasks
                .iter()
                .any(|t| held_by_worker(t, worker_name, agent_ids) && !t.is_terminal()),
            Err(e) => {
                tracing::warn!(
                    "worker_has_open_tasks: task list failed for worker '{worker_name}': {e} — assuming busy"
                );
                true
            }
        },
        Err(e) => {
            tracing::warn!("worker_has_open_tasks: open_task_store_cached failed: {e} — assuming busy");
            true
        }
    }
}

/// What one shutdown request did to each targeted worker (cas-b06f): the
/// basis of the single receipt the supervisor gets instead of one death alarm
/// per worker (spec-6194 P2.6).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Workers stopped, each with the task ids its shutdown released to Open.
    pub stopped: Vec<(String, Vec<String>)>,
    /// Workers stopped whose tasks were preserved in AwaitingMerge with unmerged
    /// pending deliveries (not released to Open).
    pub preserved_deliveries: Vec<(String, Vec<String>)>,
    /// Workers that could not be stopped, each with the reason.
    pub failed: Vec<(String, String)>,
}

fn shutdown_scope(count: Option<usize>, names: &[String]) -> &'static str {
    if !names.is_empty() {
        "named"
    } else if count.unwrap_or(0) == 0 {
        "all"
    } else {
        "count"
    }
}

impl FactoryApp {
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_dead_worker_cleanup(root: &std::path::Path, agents: &[cas_types::Agent]) -> std::io::Result<()> {
        crate::factory_isolation::stage_dead_worker_cleanup(root, agents)
    }

    /// Shutdown a worker by name
    ///
    /// Kills the worker's PTY process tree and cleans up its clone (if any).
    ///
    /// # Arguments
    /// * `name`  - Worker name to shutdown
    /// * `force` - `true` → SIGKILL the process group immediately;
    ///             `false` → SIGTERM with group-wide SIGKILL escalation
    /// Returns the task ids the shutdown parked (cas-b06f receipt).
    pub async fn shutdown_worker(&mut self, name: &str, force: bool) -> anyhow::Result<Vec<String>> {
        self.shutdown_worker_inner(name, force, false)
            .await
            .map(|(released, _)| released)
    }

    /// Stop a worker while retaining its existing isolated worktree for an
    /// immediate in-place recycle. Ordinary shutdowns reclaim a clean tree
    /// once all tasks are terminal; recycling must preserve that path so the
    /// replacement starts from the same checkout and branch.
    pub async fn shutdown_worker_for_recycle(
        &mut self,
        name: &str,
    ) -> anyhow::Result<()> {
        self.shutdown_worker_inner(name, false, true).await.map(|_| ())
    }

    // gate-audit[force]: selector Chooses SIGKILL instead of SIGTERM; this operation has no active-task refusal to waive. MCP admission owns G-136.
    // gate-audit[preserve_worktree]: selector Recycle retains the worktree; does not suppress shutdown authorization.
    async fn shutdown_worker_inner(
        &mut self,
        name: &str,
        force: bool,
        preserve_worktree: bool,
    ) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        // cas-00d5 (GH #1190, #1195): the daemon runs this inside a loop pass
        // whose store-wait budget earlier work has often spent. Every store
        // call below then failed fast, retirement bailed, and the worker kept
        // running. The shutdown gets its own bounded budget instead.
        let _store_budget = cas_store::wait_budget::grant_waits_for(
            crate::factory::daemon::runtime::store_worker::SHUTDOWN_STORE_WAIT_BUDGET,
        );
        // Shutdown authorization must not queue behind a background writer's
        // process-shared connection mutex. Read the same committed registry on
        // an independent connection (no schema writes). Ordinary dead-pane
        // cleanup is deferred; recycle retires the old identity before relaunch.
        let agent_store: std::sync::Arc<dyn cas_store::AgentStore> = std::sync::Arc::new(
            cas_store::SqliteAgentStore::with_connection(
                cas_store::shared_db::dedicated_connection(&self.cas_dir().join("cas.db"))?,
            ),
        );
        let agents = agent_store.list(None)?;
        // Crash/recycle handling can remove the pane before shutdown arrives.
        // A dead registration in our session is still a valid cleanup target.
        if !self.worker_names.contains(&name.to_string()) {
            let matching: Vec<_> = agents
                .iter()
                .filter(|agent| {
                    agent.name == name
                        && agent.role == cas_types::AgentRole::Worker
                        && agent.visible_to_factory_session(self.factory_session.as_deref())
                })
                .collect();
            if !matching.is_empty()
                && !cas_runtime::agent_liveness::has_live_agent_named(matching.iter().copied(), name)
            {
                if preserve_worktree {
                    crate::factory_worker_runs::stop_before_recycle(
                        self.cas_dir(), &matching,
                    ).await?;
                    // Recycle must finish retiring the old identities before
                    // launching the same-name replacement. Deferred shutdown
                    // cleanup could cancel its resume brief before registration.
                    // Like a live-pane recycle, release only the old leases:
                    // task bindings and unread mail belong to the replacement.
                    let group: Vec<_> = matching.iter().map(|agent| (**agent).clone()).collect();
                    let tasks = crate::factory_target_cache::retirement::snapshot_workers_tasks(self.cas_dir(), &group);
                    let identities: Vec<_> = matching.iter().map(|agent| (*agent, Vec::new())).collect();
                    if let (Some(detail), _) = retire_worker_identities(self.cas_dir(), agent_store.as_ref(), name, &identities, false) {
                        tracing::warn!(worker = name, "{detail}");
                        self.set_error(detail);
                    }
                    self.queue_workers_cleanup(&agent_store, group, tasks, false, false);
                    self.last_db_fingerprint = None;
                    return Ok((Vec::new(), Vec::new()));
                }
                // The process is already dead. Inline notification/identity
                // cleanup can spend this worker's entire budget and falsely
                // report a failed stop. Revalidate on the store worker before
                // cleanup, so a live replacement keeps its identity and mail.
                let cas_dir = self.cas_dir().to_path_buf();
                let worker_name = name.to_string();
                let session = self.factory_session.clone();
                let queued = crate::factory::daemon::runtime::store_worker::submit_write(
                    "retire dead worker after shutdown",
                    move || {
                        cas_recovery::dead_workers::retire_dead_worker_for_shutdown(
                            &cas_dir,
                            &worker_name,
                            session.as_deref(),
                        )
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                    },
                );
                if queued == crate::factory::daemon::runtime::store_worker::Persisted::Dropped {
                    anyhow::bail!("Dead worker '{name}' cleanup could not be queued");
                }
                self.last_db_fingerprint = None;
                return Ok((Vec::new(), Vec::new()));
            }
            anyhow::bail!("Worker '{name}' not found");
        }

        let cas_dir = self.cas_dir().to_path_buf();

        // Resolve the exact old identities before teardown; the replacement
        // must never be included in their retirement.
        let matching_agents =
            worker_registry_rows_for_shutdown(&agents, name, self.factory_session.as_deref());
        let agent = matching_agents.first().copied().ok_or_else(|| {
            let known_workers: Vec<String> = agents
                .iter()
                .filter(|a| a.role == cas_types::AgentRole::Worker)
                .map(|a| a.name.clone())
                .collect();
            anyhow::anyhow!(
                "Cannot shutdown worker '{}': no exact Cassy agent record found. Known worker records: {}",
                name,
                if known_workers.is_empty() {
                    "(none)".to_string()
                } else {
                    known_workers.join(", ")
                }
            )
        })?;

        let _close_guards = cas_recovery::close_guards::shutdown_guards(
            &cas_dir,
            matching_agents.iter().map(|agent| agent.id.as_str()),
        )
            .map_err(|refusal| if refusal.contains("code=worker_close_pending") {
                anyhow::Error::new(crate::factory_worker_runs::TransientOwner(refusal))
            } else {
                anyhow::Error::msg(refusal)
            })?;

        if preserve_worktree {
            crate::factory_worker_runs::stop_before_recycle(
                &cas_dir, &matching_agents,
            ).await?;
        }

        // `graceful_shutdown` revokes leases. Preserve this snapshot so the
        // death relay can enumerate and park leased tasks even if no assignee
        // column was populated for them.
        let identities: Vec<_> = matching_agents
            .iter()
            .map(|matching| {
                let held = agent_store
                    .list_agent_leases(&matching.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|lease| lease.task_id)
                    .collect::<Vec<_>>();
                (*matching, held)
            })
            .collect();
        let held_task_ids = identities
            .iter()
            .flat_map(|(_, held)| held.iter().cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();

        // SessionEnd can delete these registrations before the final director
        // refresh. Keep the exact session-scoped IDs now so reminder cleanup
        // does not have to recover them from a name-only snapshot afterward.
        let matching_agent_ids = matching_agents
            .iter()
            .map(|matching| matching.id.clone())
            .collect::<Vec<_>>();

        // Snapshot task state AFTER release — should be free of this worker's
        // Open/InProgress/Blocked bindings. Remaining non-Closed work (e.g.
        // AwaitingMerge) still blocks worktree reclaim.
        let agent_id = agent.id.clone();
        let has_open_tasks = worker_has_open_tasks(&cas_dir, name, &matching_agent_ids);

        // Kill the worker's PTY process tree and remove from mux (cas-8c5a).
        // kill_worker signals the entire process group (SIGKILL when force=true,
        // SIGTERM when false), ensuring the full node→codex tree is terminated,
        // not just the direct PTY child that SIGHUP-on-drop would reach.
        let process_group = self.mux.pane_process_group_id(name);
        // GH #1363: this runs on the daemon loop. A teardown that never
        // returned here silenced the whole factory, so it runs off the loop
        // and a stall is named instead.
        let teardown = self
            .mux
            .kill_worker_within(name, force, WORKER_TEARDOWN_DEADLINE)
            .await?;
        if let cas_mux::WorkerTeardown::Stalled { stage, process_group } = teardown {
            let detail = format!(
                "Worker '{name}' teardown stalled in {stage} (process group {}) for {}s; \
                 the daemon continues and the teardown thread finishes when the call returns",
                process_group.map_or_else(|| "unknown".to_string(), |pgid| pgid.to_string()),
                WORKER_TEARDOWN_DEADLINE.as_secs(),
            );
            tracing::error!(worker = name, stage, ?process_group, "GH #1363: {detail}");
            if let Some(session) = self.factory_session.as_deref() {
                crate::factory::record_daemon_lifecycle(session, "teardown_stalled", &detail);
            }
            self.set_error(detail);
        }
        if let Some(pgid) = process_group {
            self.untrack_worker_process_group_if_gone(pgid).await;
        }

        // cas-625c: release leases after teardown. An in-flight task start
        // can still claim while the old process is handling SIGTERM. Retiring
        // before the kill leaves that later lease blocking its replacement.
        // Retire every captured same-name row, including nested sessions.
        let release_claims = !preserve_worktree && teardown == cas_mux::WorkerTeardown::Completed;
        if release_claims {
            // A recycle keeps the name and so the port range (cas-1163).
            cas_mux::port_slots::release(&cas_dir, name);
        }
        let (retirement_detail, retired_claims) =
            retire_worker_identities(&cas_dir, agent_store.as_ref(), name, &identities, release_claims);
        if let Some(detail) = retirement_detail {
            tracing::warn!(worker = name, "{detail}");
            self.set_error(detail);
        }

        // Reclaim safe terminal/parked output for shutdown AND replacement.
        // Check before settling bindings: that step can clear task assignees.
        // Retirement checks the configured scratch path and preserves evidence
        // before deleting; no absent in-tree target can stand in for success.
        let retirement_tasks = if agent.metadata.contains_key("clone_path") {
            crate::factory_target_cache::retirement::snapshot_worker_tasks(&cas_dir, agent)
        } else { Ok(Vec::new()) };

        // Only after the process is actually gone: a shutdown parks and
        // releases what the worker held; a recycle keeps it (cas-a622).
        let settlement = settle_retired_worker_bindings_reporting(
            &cas_dir,
            agent_store.as_ref(),
            agent,
            &held_task_ids,
            if preserve_worktree {
                WorkerRetirement::Recycle
            } else {
                WorkerRetirement::Shutdown
            },
        );

        // Remove from tracking
        self.worker_names.retain(|n| n != name);

        // Force a DB reload next refresh; relying only on mtime can miss rapid same-second writes.
        self.last_db_fingerprint = None;
        // Refresh director data immediately so UI shows updated state
        let _ = self.refresh_data();

        // Update event detector
        self.remove_worker_from_event_detector_with_known_ids(name, &matching_agent_ids);

        // Update pane grid for navigation
        self.pane_grid = PaneGrid::new(&self.worker_names, &self.supervisor_name, self.is_tabbed);

        // Ensure selected tab is still valid
        self.clamp_selected_worker_tab();

        // Teardown the worker's worktree when it's safe. "Safe" means all of its
        // tasks are Closed AND the tree is clean — we never destroy in-progress
        // work. Dirty trees are preserved for the daemon reaper (Unit 3) to
        // salvage later, and we flag the agent record + warn the supervisor so
        // nothing is silently abandoned.
        self.queue_worker_cleanup(&agent_store, agent.clone(), retirement_tasks,
            crate::worktree::should_finalize_worker_worktree(preserve_worktree, has_open_tasks),
            release_claims);

        // Sync pane sizes to adjust layout
        let _ = self.sync_pane_sizes();

        crate::cloud::peer_claims::release_retired_worker_claims_off_runtime(&cas_dir, retired_claims).await;
        Ok((settlement.released_task_ids, settlement.preserved_delivery_task_ids))
    }

    /// Queue target retirement and optional worktree removal after shutdown.
    /// Git, evidence copies and deletion must not hold the control loop.
    /// Reserve the name until its outcome lands, just as crash cleanup does.
    fn queue_worker_cleanup(
        &mut self,
        _agent_store: &std::sync::Arc<dyn cas_store::AgentStore>,
        agent: cas_types::Agent,
        tasks: std::io::Result<Vec<cas_types::Task>>,
        remove_worktree: bool,
        sweep_candidate_refs: bool,
    ) {
        self.queue_workers_cleanup(_agent_store, vec![agent], tasks, remove_worktree, sweep_candidate_refs);
    }

    fn queue_workers_cleanup(
        &mut self,
        _agent_store: &std::sync::Arc<dyn cas_store::AgentStore>,
        mut agents: Vec<cas_types::Agent>,
        tasks: std::io::Result<Vec<cas_types::Task>>,
        remove_worktree: bool,
        sweep_candidate_refs: bool,
    ) {
        let Some(index) = agents.iter().position(|agent| agent.metadata.contains_key("clone_path"))
            .or_else(|| (sweep_candidate_refs && !agents.is_empty()).then_some(0))
        else { return; };
        let agent = agents.remove(index);
        let tasks = match tasks {
            Ok(tasks) => tasks,
            Err(error) => {
                tracing::warn!(%error, worker = %agent.name, "cleanup snapshot unavailable; output retained");
                return;
            }
        };
        let name = agent.name.clone();
        let plan = remove_worktree.then(|| self.worktree_manager.as_ref()
            .and_then(|manager| manager.worker_removal_plan(&name))).flatten();
        self.start_worker_cleanup(DeferredWorkerCleanup {
            occurrence: uuid::Uuid::new_v4().to_string(), agent, additional_agents: agents, tasks,
            worktree: plan.map(|plan| (plan.worktree, plan.repo_root)),
            staging_complete: None,
            sweep_candidate_refs,
        });
    }

    pub fn start_worker_cleanup(&mut self, request: DeferredWorkerCleanup) {
        let name = request.agent.name.clone();
        let cas_dir = self.cas_dir().to_path_buf();
        let recovery_path = request.path(&cas_dir);
        let occurrence = request.occurrence.clone();
        let started = std::thread::Builder::new()
            .name(format!("worktree-cleanup-{name}"))
            .spawn(move || {
                // Commit the recovery intent before any probes, copies or deletion.
                if let Err(error) = request.persist(&cas_dir) {
                    tracing::error!(%error, worker = %request.agent.name, "cleanup intent could not be persisted; output retained");
                    return CrashCleanupOutcome { worktree: None };
                }
                match run_deferred_cleanup(&request, &cas_dir) {
                    Ok(outcome) => {
                        if !matches!(&outcome.worktree, Some(Err(_))) {
                            if let Err(error) = std::fs::remove_file(request.path(&cas_dir)) {
                                tracing::warn!(%error, "completed cleanup intent could not be removed");
                            }
                        }
                        outcome
                    }
                    Err(error) => {
                        tracing::warn!(%error, worker = %request.agent.name, "cleanup deferred; recovery intent retained");
                        CrashCleanupOutcome { worktree: None }
                    }
                }
            });
        match started {
            Ok(handle) => {
                let mut job = WorkerCleanupJob::new(name, handle);
                job.occurrence = occurrence;
                job.recovery_path = Some(recovery_path);
                self.register_worker_cleanup(job);
            }
            Err(error) => {
                self.set_error(format!("Worker '{name}' worktree cleanup failed: {error}"));
            }
        }
    }

    /// Run before accepting spawn controls, restoring the old name fences first.
    pub fn resume_deferred_worker_cleanups(&mut self) {
        self.adopt_worker_cleanup_intents(false);
        self.adopt_worker_cleanup_intents(true);
    }

    fn adopt_worker_cleanup_intents(&mut self, incoming: bool) {
        let mut directory = self.cas_dir().join("worker-cleanups");
        if !std::fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.file_type().is_dir()) { return; }
        if incoming { directory.push("incoming"); }
        let Ok(metadata) = std::fs::symlink_metadata(&directory) else { return; };
        if !metadata.file_type().is_dir() { return; }
        // The control loop polls the queue every tick. Every write into it
        // renames a file, which moves this time, so an unchanged queue whose
        // last pass left nothing to retry is not locked or listed again.
        // A time younger than the filesystem's timestamp granularity may
        // still absorb a later write, so only an older one settles the queue.
        let modified = if incoming { metadata.modified().ok() } else { None };
        if modified.is_some() && modified == self.worker_cleanup_queue_settled { return; }
        let settles = modified.filter(|time| time.elapsed().is_ok_and(|age| age >= WORKER_CLEANUP_QUEUE_SETTLE_AGE));
        let _staging_lock = if incoming {
            let Ok(lock) = worker_cleanup_staging_lock(self.cas_dir()) else { return; };
            if fs2::FileExt::try_lock_exclusive(&lock).is_err() { return; }
            Some(lock)
        } else { None };
        // Entries skipped for a reason outside the queue (a name fence or an
        // I/O error) need another pass even when the queue does not change.
        let mut retry = false;
        for entry in std::fs::read_dir(&directory).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file())
                || entry.path().extension().is_none_or(|extension| extension != "json")
            { continue; }
            let request = std::fs::read(entry.path()).ok()
                .and_then(|bytes| serde_json::from_slice::<DeferredWorkerCleanup>(&bytes).ok());
            let Some(mut request) = request else {
                tracing::warn!(path = %entry.path().display(), "invalid deferred cleanup intent retained");
                continue;
            };
            if uuid::Uuid::parse_str(&request.occurrence).is_err()
                || directory.join(format!("{}.json", request.occurrence)) != entry.path()
            { continue; }
            // Different registrations/checkouts with one display name
            // serialize through the same existing worker-name reservation.
            if self.crash_cleanup_pending(&request.agent.name) || self.expired_cleanup_holds(&request.agent.name) {
                retry = true;
                continue;
            }
            if incoming {
                if request.staging_complete.is_none() {
                    // Upgrade an old intent once. Persist a negative result as
                    // well, so abandoned unmarked files never reopen the DB
                    // on every control tick. Staging retries commit this file.
                    let Ok(store) = open_agent_store(self.cas_dir()) else { retry = true; continue; };
                    let ready = match request.staging_committed(store.as_ref()) {
                        Ok(ready) => ready,
                        Err(error) => {
                            tracing::warn!(%error, "could not confirm staged cleanup ownership");
                            retry = true;
                            continue;
                        }
                    };
                    request.staging_complete = Some(ready);
                    if let Err(error) = request.persist_at(&entry.path()) {
                        tracing::warn!(%error, "could not record staged cleanup readiness");
                        retry = true;
                        continue;
                    }
                }
                if request.staging_complete != Some(true) { continue; }
                // Move the queue entry before launch. A crash still leaves a
                // normal recovery record; retained errors never requeue per tick.
                if let Err(error) = std::fs::rename(entry.path(), request.path(self.cas_dir())) {
                    tracing::warn!(%error, "could not adopt queued worker cleanup");
                    retry = true;
                    continue;
                }
            }
            self.start_worker_cleanup(request);
        }
        if incoming { self.worker_cleanup_queue_settled = if retry { None } else { settles }; }
    }

    /// Called only after the exit budget. Keep the name fenced for this daemon's
    /// remaining teardown; persisted intents restore that fence in the next run.
    pub fn detach_unfinished_worker_cleanups(&mut self) -> Vec<String> {
        self.poll_worker_worktree_cleanups();
        let mut unfinished = Vec::new();
        for job in std::mem::take(&mut self.worktree_cleanup_jobs) {
            if job.handle.is_finished() { self.apply_worker_cleanup(job); continue; }
            tracing::warn!(worker = %job.worker, recovery = ?job.recovery_path,
                "daemon cleanup deadline reached; unfinished cleanup detached for recovery");
            unfinished.push(job.worker);
            // Dropping the JoinHandle detaches it; its intent remains until completion.
        }
        unfinished
    }

    pub fn register_worker_cleanup(&mut self, job: WorkerCleanupJob) {
        *self.crash_cleanups_pending.entry(job.worker.clone()).or_default() += 1;
        self.worktree_cleanup_jobs.push(job);
    }

    pub fn join_worker_worktree_cleanups(&mut self) {
        for job in std::mem::take(&mut self.worktree_cleanup_jobs) {
            self.apply_worker_cleanup(job);
        }
    }

    pub fn worker_cleanup_threads_running(&self) -> bool {
        self.worktree_cleanup_jobs.iter().any(|job| !job.handle.is_finished())
    }

    /// cas-3e412: a slow cleanup is logged once, not sent to the supervisor.
    pub fn warn_worker_cleanups_at(&mut self, now: Instant) {
        for job in &mut self.worktree_cleanup_jobs {
            let elapsed = now.saturating_duration_since(job.started);
            if !job.warned && !job.handle.is_finished() && elapsed >= WORKER_CLEANUP_WARN_AFTER {
                tracing::warn!(worker = %job.worker, elapsed_secs = elapsed.as_secs(), "worker cleanup still running");
                job.warned = true;
            }
        }
    }

    /// cas-c7bf: an unfinished cleanup past [`WORKER_CLEANUP_DEADLINE`] is
    /// marked failed once, releases its name and stops blocking reexec. While
    /// its thread may still touch the worktree, a same-name spawn, respawn or
    /// recycle fails at once instead of waiting (cas-58a3 H1). Reexec ends the
    /// thread, and the next image retries the persisted intent.
    /// Returns one line per failed job still running.
    pub fn expire_worker_cleanups_at(&mut self, now: Instant) -> Vec<String> {
        let mut failed = Vec::new();
        let mut lines = Vec::new();
        for job in &mut self.worktree_cleanup_jobs {
            if job.handle.is_finished()
                || (!job.expired && now.saturating_duration_since(job.started) < WORKER_CLEANUP_DEADLINE)
            {
                continue;
            }
            let line = crate::factory::app::handoff::reexec_job_blocker(
                "worktree_cleanup", &job.worker, &job.occurrence, Some(job.started), now,
            );
            if !job.expired {
                job.expired = true;
                tracing::warn!(blocker = %line, recovery = ?job.recovery_path,
                    "worker cleanup missed its deadline; marked failed and no longer blocks reexec");
                failed.push(job.worker.clone());
            }
            lines.push(line);
        }
        for worker in failed {
            self.release_crash_cleanup(&worker);
            self.set_error(format!(
                "Worker '{worker}' worktree cleanup did not finish within {} minutes and was marked failed; \
                 it no longer blocks reexec, and the next daemon start retries it.",
                WORKER_CLEANUP_DEADLINE.as_secs() / 60,
            ));
        }
        lines
    }

    /// Held until its late finish is applied, not merely until the thread ends.
    fn expired_cleanup_holds(&self, name: &str) -> bool {
        self.worktree_cleanup_jobs.iter().any(|job| job.expired && job.worker == name)
    }

    /// cas-c7bf: a name whose failed cleanup still runs is refused, not queued.
    pub fn refuse_expired_cleanup_hold(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.expired_cleanup_holds(name),
            "Worker '{name}' worktree cleanup missed its {}-minute deadline and has not finished; \
             nothing reuses that name until it does or `cas factory reexec` replaces this daemon",
            WORKER_CLEANUP_DEADLINE.as_secs() / 60,
        );
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn worker_worktree_cleanups_pending(&self) -> bool {
        !self.worktree_cleanup_jobs.is_empty()
    }

    /// Apply finished removals without waiting for Git or filesystem work.
    pub fn poll_worker_worktree_cleanups(&mut self) {
        self.apply_finished_worker_cleanups();
        // Apply completion before adopting the next same-name queue entry, so
        // the fence transfers in this pass before any pending spawn runs.
        self.adopt_worker_cleanup_intents(true);
    }

    pub(in crate::factory::app) fn apply_finished_worker_cleanups(&mut self) {
        let mut pending = Vec::new();
        for job in std::mem::take(&mut self.worktree_cleanup_jobs) {
            if job.handle.is_finished() { self.apply_worker_cleanup(job); }
            else { pending.push(job); }
        }
        self.worktree_cleanup_jobs = pending;
    }

    fn apply_worker_cleanup(&mut self, job: WorkerCleanupJob) {
        // An expired job released its name when it expired.
        if !job.expired {
            self.release_crash_cleanup(&job.worker);
        }
        match job.handle.join() {
            Ok(outcome) => self.apply_cleanup_outcome(&job.worker, outcome),
            Err(_) => {
                self.set_error(format!("Worker '{}' worktree cleanup failed: cleanup thread panicked", job.worker));
            }
        }
    }

    /// Mark a worker as crashed (removes from tracking, keeps worktree for respawn)
    ///
    /// Called when a worker PTY exits unexpectedly. Unlike `shutdown_worker`,
    /// we do not remove the pane from mux (already gone). The worktree is
    /// preserved for respawn *unless* the worker's task has already been closed
    /// AND the tree is clean — in that case we reclaim it the same way graceful
    /// shutdown would. Dirty trees are always preserved and flagged for salvage.
    pub async fn mark_worker_crashed(&mut self, name: &str) {
        let cleanup = self.mark_worker_crashed_in_memory(name);
        let outcome = crash_cleanup_io(&cleanup);
        self.apply_crash_cleanup(name, outcome);
    }

    /// cas-58a3: the loop half of [`Self::mark_worker_crashed`]. It drops the
    /// worker from the roster, event detector, pane grid and layout, and
    /// returns what [`crash_cleanup_io`] needs: the process-group reap and the
    /// worktree reclaim check, which must not run inside the daemon loop's
    /// enforced PTY exchange (C6).
    pub fn mark_worker_crashed_in_memory(&mut self, name: &str) -> CrashCleanup {
        // cas-58a3 review H1: the name stays reserved until its cleanup is
        // applied (or abandoned), so no respawn shares its scope or worktree.
        *self.crash_cleanups_pending.entry(name.to_string()).or_default() += 1;
        // Remove from worker tracking
        self.worker_names.retain(|n| n != name);

        // Update event detector (suppresses future events from this worker)
        self.remove_worker_from_event_detector(name);

        // Update pane grid for navigation
        self.pane_grid = PaneGrid::new(&self.worker_names, &self.supervisor_name, self.is_tabbed);

        // Ensure selected tab is still valid
        self.clamp_selected_worker_tab();

        // Sync pane sizes to adjust layout
        let _ = self.sync_pane_sizes();

        let workers_remaining = self.worker_names.len().to_string();
        crate::telemetry::track(
            "factory_worker_crashed",
            vec![("workers_remaining", &workers_remaining)],
        );
        CrashCleanup {
            cas_dir: self.cas_dir().to_path_buf(),
            factory_session: self.factory_session().map(str::to_string),
            worker: name.to_string(),
            worktree: self
                .worktree_manager
                .as_ref()
                .and_then(|manager| manager.worker_removal_plan(name)),
        }
    }

    /// cas-58a3 review H1: whether `name`'s crash cleanup is still pending.
    /// Respawn and named spawn treat such a name as busy.
    pub fn crash_cleanup_pending(&self, name: &str) -> bool {
        self.crash_cleanups_pending.contains_key(name)
    }

    /// cas-58a3 review H1: release a name whose crash cleanup will never be
    /// applied (it was given up), so the name can be spawned again.
    pub fn abandon_crash_cleanup(&mut self, name: &str) {
        self.release_crash_cleanup(name);
    }

    /// cas-58a3 review L-a: one cleanup of `name` finished. The name stays
    /// reserved while another crash cleanup of the same worker is pending
    /// (a second exit of a respawn that raced the first cleanup).
    fn release_crash_cleanup(&mut self, name: &str) {
        if let Some(count) = self.crash_cleanups_pending.get_mut(name) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.crash_cleanups_pending.remove(name);
            }
        }
    }

    /// cas-58a3: the loop half after [`crash_cleanup_io`] reports: forget a
    /// reclaimed worktree, and surface a preserved or failed one.
    pub fn apply_crash_cleanup(&mut self, name: &str, outcome: CrashCleanupOutcome) {
        self.release_crash_cleanup(name);
        self.apply_cleanup_outcome(name, outcome);
    }

    fn apply_cleanup_outcome(&mut self, name: &str, outcome: CrashCleanupOutcome) {
        match outcome.worktree {
            None | Some(Ok(RemoveOutcome::NotTracked)) => {}
            Some(Ok(RemoveOutcome::Removed)) => {
                if let Some(manager) = self.worktree_manager.as_mut() {
                    manager.forget_worker(name);
                }
            }
            Some(Ok(RemoveOutcome::RemovedPreserved(rescued))) => {
                if let Some(manager) = self.worktree_manager.as_mut() {
                    manager.forget_worker(name);
                }
                // cas-2879: removal kept commits that were on no remote;
                // name every one so the next session can find them.
                let detail = format!(
                    "Worker '{name}' worktree removed; {}",
                    rescued.iter().map(RescuedWork::describe).collect::<Vec<_>>().join("; ")
                );
                tracing::warn!(worker = name, "{detail}");
                if let Some(session) = self.factory_session.as_deref() {
                    crate::factory::record_daemon_lifecycle(session, "work_rescued", &detail);
                }
                self.set_error(detail);
            }
            Some(Err(error)) => {
                self.set_error(format!("Worker '{name}' worktree cleanup failed: {error}"));
            }
            Some(Ok(RemoveOutcome::DirtyDeferred(warning))) => {
                self.set_error(format!(
                    "Worker '{}' shut down with {} uncommitted file{} at {} — worktree preserved for salvage",
                    warning.worker_name,
                    warning.file_count,
                    if warning.file_count == 1 { "" } else { "s" },
                    warning.path.display(),
                ));
            }
            Some(Ok(RemoveOutcome::ExternalSymlinksBlocked(warning))) => {
                // cas-df97: live external symlinks (e.g. dotfiles a
                // stow/install step pointed at this worktree by mistake)
                // resolve into it — removing the directory would leave every
                // one dangling. Preserve the worktree and name every
                // offending link so it's fixable without spelunking.
                let links_desc = warning
                    .links
                    .iter()
                    .map(|l| format!("{} -> {}", l.link.display(), l.target.display()))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.set_error(format!(
                    "Worker '{}' shut down but worktree at {} has {} live external symlink{} pointing into it — worktree preserved, NOT removed: {}",
                    warning.worker_name,
                    warning.path.display(),
                    warning.links.len(),
                    if warning.links.len() == 1 { "" } else { "s" },
                    links_desc,
                ));
            }
        }
    }

    /// Shutdown N workers (least recently used first, or by name)
    ///
    /// If count is 0 or None, shuts down all workers.
    ///
    /// # Arguments
    /// * `count` - Number of workers to shutdown (0 or None = all)
    /// * `names` - Specific worker names to shutdown (overrides count)
    /// * `force` - Reserved for compatibility; supervisor should pre-check worktree safety
    // gate-audit[force]: selector Forwards signal strategy (SIGKILL/SIGTERM) to shutdown_worker_inner; no active-work admission is bypassed here.
    pub async fn shutdown_workers(
        &mut self,
        count: Option<usize>,
        names: &[String],
        force: bool,
    ) -> ShutdownReport {
        let scope = shutdown_scope(count, names);
        let requested = if !names.is_empty() {
            names.len()
        } else {
            count.unwrap_or(0)
        };
        let requested_count = requested.to_string();
        crate::telemetry::track(
            "factory_worker_shutdown_requested",
            vec![
                ("scope", scope),
                ("requested_count", &requested_count),
                ("force", bool_prop(force)),
            ],
        );

        let targets: Vec<String> = if !names.is_empty() {
            names.to_vec()
        } else {
            // Shutdown by count (0 = all)
            let target = count.unwrap_or(0);
            if target == 0 {
                self.worker_names.clone()
            } else {
                self.worker_names.iter().take(target).cloned().collect()
            }
        };

        let mut report = ShutdownReport::default();
        for name in targets {
            match self.shutdown_worker_inner(&name, force, false).await {
                Ok((released, preserved)) => {
                    report.stopped.push((name.clone(), released));
                    if !preserved.is_empty() {
                        report.preserved_deliveries.push((name, preserved));
                    }
                }
                Err(error) => report.failed.push((name, error.to_string())),
            }
        }

        let shutdown_count_str = report.stopped.len().to_string();
        if !report.failed.is_empty() {
            let summary = report
                .failed
                .iter()
                .map(|(name, error)| format!("{name}: {error}"))
                .collect::<Vec<_>>()
                .join("; ");
            self.set_error(format!("Shutdown had failures: {summary}"));
            let failure_count_str = report.failed.len().to_string();
            crate::telemetry::track(
                "factory_worker_shutdown_result",
                vec![
                    ("success", "false"),
                    ("scope", scope),
                    ("shutdown_count", &shutdown_count_str),
                    ("failure_count", &failure_count_str),
                ],
            );
        } else {
            crate::telemetry::track(
                "factory_worker_shutdown_result",
                vec![
                    ("success", "true"),
                    ("scope", scope),
                    ("shutdown_count", &shutdown_count_str),
                ],
            );
        }
        report
    }
}
