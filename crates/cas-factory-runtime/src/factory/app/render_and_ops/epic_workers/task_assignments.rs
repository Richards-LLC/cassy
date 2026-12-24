use super::*;

/// cas-6913 / cas-7a94: pre-assign `task_id` to `worker_name` so the worker's
/// first `task action=mine` shows it without a follow-up assignment message.
/// Assignees are display names, not session IDs (cas-dbbb).
///
/// Called once the worker name is known (after `prepare_worker_spawn`, before
/// the isolate worktree finishes) and again at `finish_worker_spawn` as a
/// confirm path — so codex+isolate async gaps cannot skip the binding.
///
/// Best-effort and silent on failure by design: callers may already have a
/// live PTY, so raising here has nowhere useful to go. Every failure path is
/// logged instead. Never overwrites a *different* assignee; re-assigning to
/// the same worker is a no-op success (finish-path confirm after early assign).
///
/// Returns `true` when the task is assigned to `worker_name` after this call
/// (including already-ours), `false` on any miss/skip/error.
#[cfg(any(test, feature = "test-support"))]
pub fn assign_task_to_new_worker(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker_name: &str,
) -> bool {
    assign_task_to_new_worker_with_review(cas_dir, task_id, worker_name).is_ok()
}

pub fn assign_task_to_new_worker_with_review(
    cas_dir: &std::path::Path, task_id: &str, worker_name: &str,
) -> Result<Option<String>, String> {
    let store = match open_task_store_cached(cas_dir) {
        Ok(store) => store,
        Err(e) => {
            tracing::error!(
                task_id, worker_name, error = %e,
                "cas-6913: failed to open task store for spawn-time task pre-assignment"
            );
            return Err(format!("could not open the task store to confirm the pre-assignment: {e}"));
        }
    };

    let task = match store.get(task_id) {
        Ok(task) => task,
        Err(e) => {
            tracing::error!(
                task_id, worker_name, error = %e,
                "cas-6913: task not found for spawn-time pre-assignment"
            );
            return Err(format!("task {task_id} could not be read: {e}"));
        }
    };

    if matches!(
        task.status,
        cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
    ) {
        tracing::warn!(
            task_id,
            worker_name,
            status = %task.status,
            "cas-8aee: refusing spawn-time pre-assignment for terminal task"
        );
        return Err(format!("task {task_id} is terminal ({}) and must not be pre-assigned or briefed", task.status));
    }

    crate::task_assignment::ensure_worker_staffing(&task)?;
    if let Err(error) = crate::task_assignment::ensure_review_assignment(task.review_dispatch_id.as_deref(), None) {
        tracing::warn!(task_id, %error, "refused worker review assignment");
        return Err(error.to_string());
    }

    let review = cas_review_facts::rejections::require_review(cas_dir, &task.id)
        .map_err(|error| error.message.into_owned())?;
    if cas_types::task_assignee_matches(task.assignee.as_deref(), "", worker_name) {
        return Ok(review);
    }

    let task = if let Some(ref existing) = task.assignee {
        if let Err(reason) = reset_stale_preassign_holder(cas_dir, &task, existing) {
            tracing::warn!(
                task_id, worker_name, existing_assignee = %existing, reason,
                "cas-2327: refused spawn-time pre-assignment holder"
            );
            return Err(format!("task {task_id} is assigned to '{existing}', not '{worker_name}': {reason}"));
        }
        // Reset persisted successfully; reload before assigning so the normal
        // write below never carries stale status/assignee data forward.
        match store.get(task_id) {
            Ok(task) => task,
            Err(e) => {
                tracing::error!(task_id, worker_name, error = %e, "cas-2327: stale-holder reset succeeded but task reload failed");
                return Err(format!("task {task_id} was reset but could not be re-read: {e}"));
            }
        }
    } else { task };
    assign_unassigned_task(&*store, task, task_id, worker_name)
        .then_some(review).ok_or_else(|| format!("the pre-assignment did not persist for task {task_id}"))
}

/// A block belongs to the worker that made it. Once its task is reopened for
/// someone else, the hold (with its timestamp) and any answer to it are the
/// departed worker's and must not outlive the binding (cas-a706).
fn clear_departed_block(store: &dyn cas_store::TaskStore, task_id: &str) {
    if let Err(error) = store.patch_execution_state(
        task_id,
        &serde_json::json!({"blocked_hold": null, "answered_blocker": null}),
    ) {
        tracing::warn!(task_id, %error, "cas-a706: could not clear the departed worker's block");
    }
}

fn assign_unassigned_task(
    store: &dyn cas_store::TaskStore,
    task: cas_types::Task,
    task_id: &str,
    worker_name: &str,
) -> bool {
    let mut updated = task;
    updated.assignee = Some(worker_name.to_string());
    updated.updated_at = chrono::Utc::now();
    match store.update(&updated) {
        Ok(_) => {
            tracing::info!(
                task_id,
                worker_name,
                "cas-6913: pre-assigned task to newly spawned worker"
            );
            true
        }
        Err(e) => {
            tracing::error!(
                task_id, worker_name, error = %e,
                "cas-6913: failed to persist spawn-time task pre-assignment"
            );
            false
        }
    }
}

/// Reset exactly one dead assignee before a replacement worker is bound.
///
/// Unlike a destructive task wipe, this preserves the task's notes, branch,
/// deliverables, and prior-status evidence. The explicit audit note is vital:
/// an orphan may have pushed real work before its session died.
fn reset_stale_preassign_holder(
    cas_dir: &std::path::Path,
    task: &cas_types::Task,
    holder: &str,
) -> Result<(), String> {
    let agents = open_agent_store(cas_dir)
        .map_err(|e| format!("could not inspect current assignee '{holder}': {e}"))?;
    // Listing failure means ownership is uncertain and must refuse the
    // destructive reset (cas-2327).
    let registered_agents = agents
        .list(None)
        .map_err(|e| format!("could not list current assignee '{holder}': {e}"))?;
    if cas_runtime::agent_liveness::has_live_assignee(&registered_agents, holder) {
        return Err(format!("task is still held by live worker '{holder}'"));
    }
    let tasks = open_task_store_cached(cas_dir)
        .map_err(|e| format!("could not open task store to inspect '{holder}' hold: {e}"))?;
    if task.status == cas_types::TaskStatus::Blocked
        && cas_factory_ops::answered_blocker::read(tasks.as_ref(), &task.id)?
            .is_some_and(|hold| hold.who.starts_with(INTERRUPTED_HOLD_WHO))
    {
        return Err(format!(
            "task holds work interrupted under '{holder}'; recover it with factory \
             action=recover_branch and task action=transfer adopt_branch=true, or discard it with \
             task action=reset"
        ));
    }

    let reason = "Stale pre-assignment force-release";
    let lease_released = agents
        .release_lease_for_task(&task.id, reason)
        .map_err(|e| format!("could not release stale holder '{holder}' lease: {e}"))?;

    let store = open_task_store_cached(cas_dir)
        .map_err(|e| format!("could not open task store for stale-holder reset: {e}"))?;
    let mut reset = store
        .get(&task.id)
        .map_err(|e| format!("could not reload task after lease release: {e}"))?;
    // not ownership: the same stored assignee, re-read
    if reset.assignee.as_deref() != Some(holder) {
        return Err(format!(
            "task assignee changed from stale holder '{holder}' while preparing reset"
        ));
    }
    cas_store::release_qa_claim_for_reviewer(cas_dir, &task.id, holder)
        .map_err(|e| format!("could not release stale QA reviewer '{holder}' claim: {e}"))?;
    let prior_status = reset.status;
    reset.status = cas_types::TaskStatus::Open;
    reset.assignee = None;
    let now = chrono::Utc::now();
    let audit = cas_project::task_audit::reset_note(
        now, prior_status, Some(holder), lease_released, reason,
    );
    reset.notes = if reset.notes.is_empty() {
        audit
    } else {
        format!("{}\n\n{audit}", reset.notes)
    };
    reset.updated_at = now;
    store.update(&reset)
        .map_err(|e| format!("could not persist stale-holder reset: {e}"))?;
    clear_departed_block(&*store, &task.id);
    // Reset settles only the retired identities captured above. A replacement
    // that wins between persistence and this cloud call must keep its claim.
    let retired_ids: std::collections::HashSet<_> =
        cas_runtime::agent_liveness::assignee_registrations(&registered_agents, holder)
            .map(|agent| agent.id.clone()).collect();
    {
        let cas_dir = cas_dir.to_path_buf();
        let task_id = task.id.clone();
        let holder = holder.to_string();
        let release = move || {
            let Some(claims) = crate::cloud::peer_claims::PeerClaims::for_project(&cas_dir) else {
                return;
            };
            if let Err(error) = claims.release_reset_holder(&task_id, &holder, &retired_ids) {
                tracing::debug!(task = %task_id, %error, "stale assignee cloud release failed; start will retry");
            }
        };
        // Config, Git discovery, registry/event reads and network all stay off
        // the factory loop. The exact retired owner
        // remains fenced if task start wins before this best-effort release.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            drop(runtime.spawn_blocking(release));
        } else {
            std::thread::spawn(release);
        }
    }
    Ok(())
}

/// Why a worker's process was retired, which decides what happens to the
/// tasks it was bound to (cas-a622).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerRetirement {
    /// The worker is gone for good: park what it held and release its
    /// bindings so another worker can take them.
    Shutdown,
    /// The same name is respawned at once in the same worktree to reset its
    /// context. Assignees are display names (cas-dbbb), so every binding
    /// already belongs to the replacement process.
    Recycle,
}

/// Outcome of settling a retired worker's tasks on shutdown (cas-b06f, cas-5bb2).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RetiredWorkerSettlement {
    /// Count of remaining bindings released to Open by binding cleanup.
    pub released_count: usize,
    /// Task ids parked or released back to Open (claimable for reassignment).
    pub released_task_ids: Vec<String>,
    /// Task ids preserved in AwaitingMerge with an unmerged pending delivery
    /// (not released to Open).
    pub preserved_delivery_task_ids: Vec<String>,
}

/// Classify candidate task ids from their actual final status in the store:
/// `(released_to_open, preserved_awaiting_merge)`.
pub(crate) fn classify_shutdown_tasks(
    cas_dir: &std::path::Path,
    task_ids: impl IntoIterator<Item = String>,
) -> (Vec<String>, Vec<String>) {
    let candidates: std::collections::BTreeSet<String> = task_ids.into_iter().collect();
    if candidates.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Ok(store) = open_task_store_cached(cas_dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut released = Vec::new();
    let mut preserved = Vec::new();
    for id in candidates {
        let Ok(task) = store.get(&id) else {
            continue;
        };
        if task.status == cas_types::TaskStatus::Open && task.assignee.is_none() {
            released.push(id);
        } else if task.status == cas_types::TaskStatus::AwaitingMerge {
            preserved.push(id);
        }
    }
    (released, preserved)
}

/// Settle the task bindings of a worker whose process has just been retired.
/// Returns how many bindings were released.
#[cfg(any(test, feature = "test-support"))]
pub fn settle_retired_worker_bindings(
    cas_dir: &std::path::Path,
    agent_store: &dyn cas_store::AgentStore,
    agent: &cas_types::Agent,
    held_task_ids: &[String],
    retirement: WorkerRetirement,
) -> usize {
    settle_retired_worker_bindings_reporting(cas_dir, agent_store, agent, held_task_ids, retirement)
        .released_count
}

/// [`settle_retired_worker_bindings`], also returning the task ids released to
/// Open vs preserved with pending deliveries so shutdown receipts stay truthful
/// (cas-b06f, cas-5bb2).
pub fn settle_retired_worker_bindings_reporting(
    cas_dir: &std::path::Path,
    agent_store: &dyn cas_store::AgentStore,
    agent: &cas_types::Agent,
    held_task_ids: &[String],
    retirement: WorkerRetirement,
) -> RetiredWorkerSettlement {
    if retirement == WorkerRetirement::Recycle {
        // cas-a622: parking or releasing here is what cost proud-newt-45 its
        // assignment. The replacement is the same name in the same worktree,
        // so it already owns every binding; graceful_shutdown released only
        // the old process's leases, which `task action=start` re-takes from
        // the resume brief (`enqueue_recycle_resume_brief`).
        tracing::info!(
            worker = %agent.name,
            held = held_task_ids.len(),
            "cas-a622: recycle keeps the worker's task bindings"
        );
        return RetiredWorkerSettlement::default();
    }
    // Park any task held at termination through the same recovery used for
    // unexpected PTY exits (GH #197). The process is already gone, and this
    // runs before the legacy binding cleanup. The supervisor asked for this
    // stop, so it gets one shutdown receipt naming these tasks instead of a
    // Critical death alarm per worker (cas-b06f, spec-6194 P2.6).
    // cas-94a0: a standby worker's tasks stay as they are, for Resume.
    let recovery = if crate::factory_standby::holds(cas_dir, &agent.name) {
        cas_observe::orphan_recovery::OrphanRecoverySummary::default()
    } else {
        cas_recovery::worker_deaths::recover_worker_retired_on_request(
            cas_dir,
            agent_store,
            agent,
            held_task_ids,
            "worker terminated by shutdown request",
        )
    };

    // cas-7a94: clear pure Open pre-assigns and any binding the recovery
    // path could not inspect.
    let bindings =
        settle_worker_task_bindings(cas_dir, &agent.name, std::slice::from_ref(&agent.id), None);
    if bindings.released > 0 {
        tracing::info!(
            worker = %agent.name,
            released = bindings.released,
            "cas-7a94: released remaining task bindings on shutdown_worker"
        );
    }
    let (released_task_ids, preserved_delivery_task_ids) = classify_shutdown_tasks(
        cas_dir,
        recovery
            .recovered_task_ids
            .into_iter()
            .chain(recovery.preserved_delivery_task_ids)
            .chain(bindings.released_ids)
            .chain(bindings.preserved_deliveries),
    );
    RetiredWorkerSettlement {
        released_count: bindings.released,
        released_task_ids,
        preserved_delivery_task_ids,
    }
}

/// The brief a recycled worker receives so its fresh conversation resumes its
/// assigned work (cas-a622). `None` when it holds no nonterminal task.
pub fn recycle_resume_brief(
    cas_dir: &std::path::Path,
    worker_name: &str,
    factory_session: &str,
) -> Option<String> {
    let task_store = open_task_store_cached(cas_dir).ok()?;
    let all_tasks = task_store.list(None).ok()?;
    let agent_ids = registered_worker_ids(cas_dir, worker_name, Some(factory_session));
    let mut held: Vec<cas_types::Task> = all_tasks
        .iter()
        .filter(|task| held_by_worker(task, worker_name, &agent_ids) && !task.is_terminal())
        .cloned()
        .collect();
    if held.is_empty() {
        return None;
    }
    held.sort_by(|a, b| a.id.cmp(&b.id));
    let mut brief =
        "Your context was reset; your worktree and every task binding were kept.\n"
            .to_string();
    brief.push_str(&crate::finding_triage::focus_brief(cas_dir));
    let config = crate::config::Config::load(cas_dir).unwrap_or_default();
    let artifacts = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let line = |task: &cas_types::Task| format!("- {} [{}] {}", task.id, task.status, task.title);
    for task in held
        .iter()
        .filter(|task| task.status == cas_types::TaskStatus::InProgress)
    {
        brief.push_str(&format!(
            "{}\n  Resume it: run `task action=start id={}` to re-take its lease, read its notes with \
             `task action=notes id={}`, then continue from the last checkpoint.\n",
            line(task),
            task.id,
            task.id
        ));
        if let Some(handoff) = crate::config::factory_task_artifact_dirs(cas_dir, &artifacts, &task.id)
            .into_iter().map(|directory| directory.join("HANDOFF.md")).find(|path| path.is_file())
        {
            brief.push_str(&format!("  Read the saved checkpoint before continuing: {}\n", handoff.display()));
        }
    }
    let parked: Vec<String> = held
        .iter()
        .filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge)
        .map(line)
        .collect();
    if !parked.is_empty() {
        brief.push_str(&format!(
            "Awaiting merge (the merge verdict closes or reopens each task; do not start it):\n{}\n",
            parked.join("\n")
        ));
    }
    let other: Vec<String> = held
        .iter()
        .filter(|task| {
            !matches!(
                task.status,
                cas_types::TaskStatus::InProgress | cas_types::TaskStatus::AwaitingMerge
            )
        })
        .map(line)
        .collect();
    if !other.is_empty() {
        brief.push_str(&format!(
            "Also assigned to you (start only when the supervisor directs):\n{}\n",
            other.join("\n")
        ));
    }
    append_recycle_received_messages(
        cas_dir,
        worker_name,
        factory_session,
        &held,
        &all_tasks,
        &mut brief,
    );
    Some(brief)
}

/// Notes have minute precision. Include that whole minute to avoid losing an
/// answer received after a note in the same minute. Lifecycle `updated_at` is
/// not a checkpoint: a reclaim/start may have just advanced it.
fn recycle_task_checkpoint(task: &cas_types::Task) -> chrono::DateTime<chrono::Utc> {
    task.notes
        .lines()
        .filter_map(|line| {
            let (timestamp, _) = line.strip_prefix('[')?.split_once(']')?;
            chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M")
                .ok()
                .map(|at| at.and_utc())
        })
        .max()
        .unwrap_or(task.created_at)
}

pub(super) fn append_recycle_received_messages(
    cas_dir: &std::path::Path,
    worker_name: &str,
    factory_session: &str,
    held: &[cas_types::Task],
    all_tasks: &[cas_types::Task],
    brief: &mut String,
) {
    let checkpoints: Vec<_> = held
        .iter()
        .map(|task| (task.id.as_str(), recycle_task_checkpoint(task)))
        .collect();
    let Some(since) = checkpoints.iter().map(|(_, at)| *at).min() else {
        return;
    };
    let known_tasks: std::collections::HashSet<_> =
        all_tasks.iter().map(|task| task.id.as_str()).collect();
    // Assignment envelopes bind even unknown tasks. Generic replies use this
    // worker's checkpoint window; known task mentions use only the
    // corresponding bound-task windows.
    let in_scope = |row: &cas_store::QueuedPrompt, received_at: chrono::DateTime<chrono::Utc>| {
        let assignment = crate::prompt_revalidation::assignment_solicited_task_id(&row.prompt);
        let tokens: std::collections::HashSet<_> = row
            .prompt
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .collect();
        let mentions_task = tokens.iter().any(|token| known_tasks.contains(token));
        checkpoints
            .iter()
            .filter(|(id, _)| {
                if let Some(assignment) = assignment.as_deref() {
                    *id == assignment
                } else {
                    !mentions_task || tokens.contains(id)
                }
            })
            .map(|(_, at)| *at)
            .min()
            .is_some_and(|cutoff| received_at >= cutoff)
    };
    let history = cas_store::SqlitePromptQueueStore::open_read_only(cas_dir).and_then(|queue| {
        queue.received_supervisor_messages_since_matching(
            worker_name,
            factory_session,
            since,
            8,
            &in_scope,
        )
    });
    let history = match history {
        Ok(history) => history,
        Err(error) => {
            tracing::warn!(worker = worker_name, %error, "recycle message history unavailable");
            brief.push_str("Recent supervisor message history could not be read; check `coordination action=inbox_poll` and task notes before asking again.\n");
            return;
        }
    };
    let intro = "Recent received supervisor messages (newest first; up to 8). These answers survived the reset; read them before repeating a question.\n";
    let mut included = 0;
    let mut remaining = 12_000usize - intro.len();
    for (row, received_at) in history {
        let header = format!(
            "#{} from {} (received {}):\n",
            row.id,
            row.source,
            received_at.to_rfc3339()
        );
        let body = if header.len() + row.prompt.len() + 1 <= remaining {
            format!("{header}{}\n", row.prompt)
        } else {
            format!(
                "#{}: message exceeds remaining brief budget; read the complete answer with `coordination action=inbox_poll notification_id={}`.\n",
                row.id, row.id
            )
        };
        if body.len() > remaining {
            break;
        }
        if included == 0 {
            brief.push_str(intro);
        }
        remaining -= body.len();
        brief.push_str(&body);
        included += 1;
    }
    // cas-cab2 (GH #2574): a decision the transport only claimed for the old
    // process is neither shown above nor returned by an unnamed `inbox_poll`.
    // Name it, without its body, so a named read recovers it before dependent
    // work.
    let claimed = cas_store::SqlitePromptQueueStore::open_read_only(cas_dir).and_then(|queue| {
        queue.claimed_supervisor_messages_since_matching(
            worker_name,
            factory_session,
            since,
            8,
            &in_scope,
        )
    });
    let claimed = claimed.unwrap_or_else(|error| {
        tracing::warn!(worker = worker_name, %error, "recycle claimed-message list unavailable");
        Vec::new()
    });
    let intro = "Handed to your previous session but never confirmed shown (newest first; up to 8). A reset can drop a body that was only handed off, and a plain `coordination action=inbox_poll` skips it; read each with `coordination action=inbox_poll notification_id=<id>` before acting on the work it answers.\n";
    for (index, (row, received_at)) in claimed.iter().enumerate() {
        let line = format!("#{} (handed off {})\n", row.id, received_at.to_rfc3339());
        let cost = line.len() + if index == 0 { intro.len() } else { 0 };
        if cost > remaining {
            break;
        }
        if index == 0 {
            brief.push_str(intro);
        }
        remaining -= cost;
        brief.push_str(&line);
    }
}

/// Queue [`recycle_resume_brief`] to the recycled worker. Returns the prompt
/// id, or `None` when there was nothing to resume.
pub fn enqueue_recycle_resume_brief(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    worker_name: &str,
) -> anyhow::Result<Option<i64>> {
    enqueue_context_resume_brief(cas_dir, supervisor_name, Some(factory_session), worker_name)
}

/// How a new worker's first assignment reaches its harness. A Codex or agy worker's
/// Cassy tools may not exist when it launches (GH #2128; cas-6527: agy's `-i` turn
/// ran on its built-in tools alone), so it starts with no actionable prompt and its
/// assignment travels the readiness-gated prompt queue. OpenCode runs a launch
/// prompt before Cassy's agent has loaded, so it takes the same route.
#[derive(Debug, PartialEq, Eq)]
pub enum StartupHandoff {
    LaunchArgument,
    GatedQueue,
}

pub fn startup_handoff(cli: cas_mux::SupervisorCli) -> StartupHandoff {
    match cli {
        cas_mux::SupervisorCli::Codex | cas_mux::SupervisorCli::Agy | cas_mux::SupervisorCli::OpenCode => StartupHandoff::GatedQueue,
        _ => StartupHandoff::LaunchArgument,
    }
}

/// Shared by daemon recycle completion and a confirmed in-place context reset.
/// Legacy callers without a factory session still receive their task brief;
/// received-message history requires an authenticated session.
pub fn enqueue_context_resume_brief(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: Option<&str>,
    worker_name: &str,
) -> anyhow::Result<Option<i64>> {
    let Some(brief) =
        recycle_resume_brief(cas_dir, worker_name, factory_session.unwrap_or_default())
    else {
        return Ok(None);
    };
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let id = queue.enqueue_with_summary(
        supervisor_name,
        worker_name,
        &brief,
        factory_session,
        Some("Context reset: resume your assigned work"),
    )?;
    Ok(Some(id))
}

/// cas-7a94: release tasks bound to a dead/shutting-down worker so they are
/// claimable again without a manual `task action=reset`.
///
/// Covers pure spawn-time pre-assigns (`Open` + assignee, no lease) and the
/// ghost `InProgress`/`Blocked` state left when a worker dies before a real
/// lease is held. For each matching non-Closed task assigned to
/// `worker_name` or one of its registered `agent_ids`: force-release any
/// lease, force status to `Open`, clear assignee. Closed and AwaitingMerge tasks are left alone (supervisor-owned
/// merge parking must not be clobbered by worker teardown).
///
/// Best-effort: store failures are logged; returns the number of tasks cleared.
pub fn release_worker_task_bindings(
    cas_dir: &std::path::Path,
    worker_name: &str,
    agent_ids: &[String],
) -> usize {
    settle_worker_task_bindings(cas_dir, worker_name, agent_ids, None).released
}

pub fn settle_worker_task_bindings_detailed(
    cas_dir: &std::path::Path,
    worker_name: &str,
    agent_ids: &[String],
) -> SettledBindings {
    settle_worker_task_bindings(cas_dir, worker_name, agent_ids, None)
}

/// Registered ids of this session's worker called `worker_name`, newest last.
/// Read them before a stop, which may delete the registration.
pub fn registered_worker_ids(
    cas_dir: &std::path::Path,
    worker_name: &str,
    factory_session: Option<&str>,
) -> Vec<String> {
    let agents = open_agent_store(cas_dir)
        .ok()
        .and_then(|store| store.list(None).ok())
        .unwrap_or_default();
    super::shutdown::worker_registry_rows_for_shutdown(&agents, worker_name, factory_session)
        .into_iter()
        .map(|agent| agent.id.clone())
        .collect()
}

/// Whether `task` is held by the worker called `worker_name` or registered
/// under one of `agent_ids`. Pass only the ids of this session's worker: the
/// same name in another session is another worker.
pub fn held_by_worker(task: &cas_types::Task, worker_name: &str, agent_ids: &[String]) -> bool {
    let assignee = task.assignee.as_deref();
    cas_types::task_assignee_matches(assignee, "", worker_name)
        || agent_ids.iter().any(|id| cas_types::task_assignee_matches(assignee, id, ""))
}

pub const INTERRUPTED_HOLD_WHO: &str = "factory-session-end:";

pub struct Interruption<'a> {
    pub session: &'a str,
    pub reason: &'a str,
    pub evidence: &'a str,
}

pub fn settle_interrupted_worker_tasks(
    cas_dir: &std::path::Path, worker_name: &str, interruption: &Interruption<'_>,
) -> SettledBindings {
    settle_worker_task_bindings(cas_dir, worker_name, &[], Some(interruption))
}

fn settle_worker_task_bindings(
    cas_dir: &std::path::Path, worker_name: &str, agent_ids: &[String],
    interruption: Option<&Interruption<'_>>,
) -> SettledBindings {
    // cas-94a0: a worker parked by /standby keeps its tasks, status and assignee
    // for Resume. Only the standby marker's workers skip; every other shutdown
    // and every other release path is unchanged.
    if crate::factory_standby::holds(cas_dir, worker_name) {
        return SettledBindings::default();
    }
    let task_store = match open_task_store_cached(cas_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(
                worker_name, error = %e,
                "cas-7a94: failed to open task store for shutdown task release"
            );
            return SettledBindings::default();
        }
    };
    let agent_store = match open_agent_store(cas_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                worker_name, error = %e,
                "cas-7a94: failed to open agent store for lease release — continuing with assignee clear"
            );
            // Continue without lease release — clearing assignee is still useful.
            // agent_store calls below are skipped when this is None-equivalent by
            // using a local flag.
            return release_worker_task_bindings_tasks_only(
                cas_dir,
                &*task_store,
                worker_name,
                agent_ids,
                None,
                interruption,
            );
        }
    };

    release_worker_task_bindings_tasks_only(
        cas_dir, &*task_store, worker_name, agent_ids, Some(&*agent_store), interruption,
    )
}

fn release_worker_task_bindings_tasks_only(
    cas_dir: &std::path::Path,
    task_store: &dyn cas_store::TaskStore,
    worker_name: &str,
    agent_ids: &[String],
    agent_store: Option<&dyn cas_store::AgentStore>,
    interruption: Option<&Interruption<'_>>,
) -> SettledBindings {
    let assigned: Vec<_> = match task_store.list(None) {
        Ok(tasks) => tasks
            .into_iter()
            .filter(|t| {
                held_by_worker(t, worker_name, agent_ids)
                    && matches!(
                        t.status,
                        cas_types::TaskStatus::Open
                            | cas_types::TaskStatus::InProgress
                            | cas_types::TaskStatus::Blocked
                    )
            })
            .collect(),
        Err(e) => {
            tracing::error!(
                worker_name, error = %e,
                "cas-7a94: failed to list tasks for shutdown release"
            );
            return SettledBindings::default();
        }
    };

    let mut settled = SettledBindings::default();
    for mut t in assigned {
        if let Err(e) = cas_store::release_qa_claim_for_reviewer(cas_dir, &t.id, worker_name) {
            tracing::error!(task_id = %t.id, worker_name, error = %e,
                "cas-3172: QA claim release failed; retaining shutdown task binding for retry");
            continue;
        }
        if let Some(agents) = agent_store {
            let _ = agents.release_lease_for_task(&t.id, "Worker shutdown/cancel cleanup");
        }
        let now = chrono::Utc::now();
        let interrupted = interruption.filter(|_| t.status != cas_types::TaskStatus::Open);
        let pending_delivery = if interrupted.is_none() {
            cas_delivery::pending_delivery::pending_delivery(cas_dir, task_store, &t)
                .map(|delivery| (delivery.branch.to_string(), delivery.tip))
        } else {
            None
        };
        let prior_status = t.status;
        if let Some(interruption) = interrupted {
            let note = format!(
                "[{}] ⏸ Interrupted: factory session {} ended ({}) while {worker_name} held this \
                 task. Held Blocked under {worker_name}, outside the ready queue. Evidence: {}. \
                 Recover with factory action=recover_branch and task action=transfer \
                 adopt_branch=true, or discard with task action=reset.",
                now.format("%Y-%m-%d %H:%M"), interruption.session, interruption.reason,
                interruption.evidence,
            );
            t.notes = if t.notes.is_empty() { note } else { format!("{}\n\n{note}", t.notes) };
            t.status = cas_types::TaskStatus::Blocked;
        } else if let Some((branch, tip)) = pending_delivery.as_ref() {
            // cas-5bb2: preserve unmerged pending deliveries (anchored or
            // start-only open PR) at AwaitingMerge with the single verified
            // branch+tip recorded via record_park, instead of dropping to Open.
            let delivery = cas_delivery::pending_delivery::PendingDelivery {
                branch,
                tip: tip.clone(),
            };
            delivery.record_on(&mut t);
            let note = format!(
                "[{}] ⚠ Worker {worker_name} stopped while unmerged delivery `{branch}` remained \
                 pending — parked {prior_status:?}→AwaitingMerge (assignee preserved: {}). \
                 Review or merge the pending delivery, or decline it with `task action=request_changes` \
                 before spawning or reassigning a worker.",
                now.format("%Y-%m-%d %H:%M"),
                t.assignee.as_deref().unwrap_or("<none>"),
            );
            t.notes = if t.notes.is_empty() { note } else { format!("{}\n\n{note}", t.notes) };
            t.status = cas_types::TaskStatus::AwaitingMerge;
        } else {
            t.status = cas_types::TaskStatus::Open;
            t.assignee = None;
        }
        t.updated_at = now;
        match (task_store.update(&t), interrupted, pending_delivery) {
            (Ok(_), Some(interruption), _) => {
                let hold = cas_types::TaskBlockedHold {
                    reason: format!(
                        "Interrupted mid-task: factory session {} ended ({}); evidence in task notes.",
                        interruption.session, interruption.reason,
                    ),
                    who: format!("{INTERRUPTED_HOLD_WHO}{}", interruption.session),
                    when: now,
                };
                if let Err(error) = task_store.patch_execution_state(
                    &t.id, &serde_json::json!({"blocked_hold": hold, "answered_blocker": null}),
                ) {
                    tracing::warn!(task_id = %t.id, %error, "interrupted task hold not recorded; status stays Blocked");
                }
                settled.held += 1;
            }
            (Ok(_), None, Some((branch, _))) => {
                clear_departed_block(task_store, &t.id);
                settled.preserved_deliveries.push(t.id.clone());
                tracing::info!(
                    task_id = %t.id,
                    worker_name,
                    %branch,
                    "cas-5bb2: preserved pending delivery at AwaitingMerge on worker shutdown"
                );
            }
            (Ok(_), None, None) => {
                clear_departed_block(task_store, &t.id);
                settled.released += 1;
                settled.released_ids.push(t.id.clone());
                tracing::info!(
                    task_id = %t.id,
                    worker_name,
                    "cas-7a94: released task binding on worker shutdown/cancel"
                );
            }
            (Err(e), _, _) => {
                tracing::error!(
                    task_id = %t.id, worker_name, error = %e,
                    "cas-7a94: failed to clear assignee on worker shutdown"
                );
            }
        }
    }
    settled
}

/// cas-7a94: release a single task by id if it is still bound to `worker_name`
/// (or bound to anyone when `worker_name` is empty — used for failed pre-boots
/// where we know the task_id but want a surgical clear only when assignee
/// matches the aborted worker).
pub fn release_preassign_if_bound(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker_name: &str,
) {
    let store = match open_task_store_cached(cas_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(
                task_id, worker_name, error = %e,
                "cas-7a94: failed to open task store for pre-assign release"
            );
            return;
        }
    };
    let mut task = match store.get(task_id) {
        Ok(t) => t,
        Err(_) => return,
    };
    if !cas_types::task_assignee_matches(task.assignee.as_deref(), "", worker_name) {
        return;
    }
    if matches!(
        task.status,
        cas_types::TaskStatus::Closed | cas_types::TaskStatus::AwaitingMerge
    ) || cas_delivery::pending_delivery::pending_branch(cas_dir, &*store, &task).is_some()
    {
        return;
    }
    if let Err(e) = cas_store::release_qa_claim_for_reviewer(cas_dir, task_id, worker_name) {
        tracing::error!(task_id, worker_name, error = %e,
            "cas-3172: QA claim release failed; retaining aborted preassignment for retry");
        return;
    }
    if let Ok(agents) = open_agent_store(cas_dir) {
        let _ = agents.release_lease_for_task(task_id, "Preassigned worker startup aborted");
    }
    task.status = cas_types::TaskStatus::Open;
    task.assignee = None;
    task.updated_at = chrono::Utc::now();
    if let Err(e) = store.update(&task) {
        tracing::error!(
            task_id, worker_name, error = %e,
            "cas-7a94: failed to release pre-assign after aborted spawn"
        );
    } else {
        clear_departed_block(&*store, task_id);
        tracing::info!(
            task_id,
            worker_name,
            "cas-7a94: released pre-assign after aborted/cancelled spawn"
        );
    }
}

/// Use the same bounded retirement and visible retry fallback whether or not
/// the worker still has a pane. Recycle must not silently retain an active row.
pub(super) fn retire_worker_identities(
    cas_dir: &std::path::Path,
    agent_store: &dyn cas_store::AgentStore,
    name: &str,
    agents: &[(&cas_types::Agent, Vec<String>)],
    release_claims: bool,
) -> (Option<String>, Vec<(String, Vec<String>)>) {
    let mut failures = Vec::new();
    let mut retired = Vec::new();
    for (agent, known_leases) in agents {
        match agent_store.graceful_shutdown(&agent.id) {
            Ok(mut held) if release_claims && !(held.is_empty() && known_leases.is_empty()) => {
                held.extend(known_leases.iter().cloned());
                retired.push((agent.id.clone(), held));
            }
            Ok(_) => {}
            Err(error) => {
                let fallback = agent_store.mark_stale(&agent.id);
                failures.push(format!(
                    "{}: {error} (fallback: {})",
                    agent.id,
                    match fallback {
                        Ok(()) => "marked stale".to_string(),
                        Err(mark_error) => format!("failed: {mark_error}"),
                    }
                ));
                defer_worker_retirement(
                    cas_dir, &agent.id, &error.to_string(),
                    release_claims.then(|| known_leases.clone()),
                );
            }
        }
    }
    let detail = (!failures.is_empty()).then(|| format!(
        "Worker '{name}' is being stopped, but retiring its Cassy identity is deferred until the store frees up: {}",
        failures.join("; ")
    ));
    (detail, retired)
}

/// Retire a stopped worker's identity on the daemon's store worker, which
/// retries without the loop's wait budget (cas-00d5). `graceful_shutdown` is
/// idempotent, so a retry after a partial failure is safe.
fn defer_worker_retirement(
    cas_dir: &std::path::Path, agent_id: &str, first_error: &str, known_leases: Option<Vec<String>>,
) {
    let cas_dir = cas_dir.to_path_buf();
    let agent_id = agent_id.to_string();
    crate::factory::daemon::runtime::store_worker::defer(
        "retire shut-down worker",
        first_error,
        move || {
            let mut held = open_agent_store(&cas_dir)
                .map_err(|error| error.to_string())?
                .graceful_shutdown(&agent_id)
                .map_err(|error| error.to_string())?;
            if let Some(known_leases) = &known_leases
                && !(held.is_empty() && known_leases.is_empty())
            {
                held.extend(known_leases.iter().cloned());
                crate::cloud::peer_claims::release_retired_worker_claims(&cas_dir, &[(agent_id.clone(), held)]);
            }
            Ok::<(), String>(())
        },
    );
}
