use crate::factory::daemon::mcp_hooks::mcp;
use super::commander::read_operator_replies;
use super::delivery_attention::{
    prompt_poison_sweep_targets,
    registered_prompt_sweep_agents,
};
use crate::store::{open_agent_store, open_spawn_queue_store};

/// The checkout a work target resolves to on this host, if one does.
fn target_repo_root(cas_dir: &std::path::Path, target: &cas_types::WorkTarget) -> Option<std::path::PathBuf> {
    cas_repo_facts::repo_context::resolve_repo_context(cas_dir, target)
        .ok()
        .map(|repo| repo.repo_root)
}

/// Withdraw obsolete task alarms at the probe cadence, even for a busy pane.
/// Whether a daemon stall nudge's worker no longer holds its task (read
/// only; the withdrawal is a stamp). cas-786a6: read in the selecting job.
fn stall_nudge_task_stale(
    tasks: &dyn cas_store::TaskStore,
    row: &cas_store::QueuedPrompt,
    agents: &[cas_types::Agent],
) -> anyhow::Result<bool> {
    if row.kind.as_deref() != Some("worker_stall_nudge")
        || row.origin != Some(cas_store::QueueOrigin::Daemon) {
        return Ok(false);
    }
    let Some(task_id) = row.summary.as_deref().and_then(|s| s.strip_prefix("Worker stall nudge: ")) else {
        return Ok(false);
    };
    let worker = agents.iter().filter(|agent| agent.name == row.target)
        .max_by_key(|agent| (agent.status == cas_types::AgentStatus::Active, agent.registered_at));
    let task = tasks.get(task_id);
    let stale_task = match task {
        Ok(task) => task.status != cas_types::TaskStatus::InProgress
            || !cas_types::task_assignee_matches(
                task.assignee.as_deref(), worker.map_or("", |agent| &agent.id), &row.target,
            ),
        Err(cas_store::StoreError::TaskNotFound(_)) => true,
        Err(error) => return Err(error.into()),
    };
    Ok(stale_task)
}

/// Read activity only when the held alarm becomes eligible for transport.
fn stall_nudge_resumed(
    events: &dyn cas_store::EventStore,
    row: &cas_store::QueuedPrompt,
    agents: &[cas_types::Agent],
) -> anyhow::Result<bool> {
    let worker = agents.iter().filter(|agent| agent.name == row.target)
        .max_by_key(|agent| (agent.status == cas_types::AgentStatus::Active, agent.registered_at));
    // Read the subject's own history; fleet traffic cannot hide its progress.
    let event_activity = if let Some(worker) = worker {
        events.latest_worker_activity(&worker.id, &worker.name)?
            .is_some_and(|event| event.created_at > row.created_at)
    } else { false };
    let transcript_activity = worker.and_then(|agent| {
        cas_observe::transcripts::resolve_worker_transcript_path_for_account(
            agent.metadata.get("clone_path").map(String::as_str),
            agent.cc_session_id.as_deref().unwrap_or(&agent.id),
            cas_factory_ops::worker_cli::worker_cli_from_agent(agent),
            agent.metadata.get("worker_account_dir").map(String::as_str))
    }).and_then(|path| std::fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok())
        .is_some_and(|modified| chrono::DateTime::<chrono::Utc>::from(modified) > row.created_at);
    Ok(event_activity || transcript_activity)
}

pub(super) fn worker_recipient_shut_down(
    target: &str,
    dead: &std::collections::HashSet<String>,
    live: &[String],
    agents: &[cas_types::Agent],
    replacements: &std::collections::HashSet<String>,
) -> bool {
    // A retired registration cannot withdraw mail addressed to its reusable
    // name while its successor is launching. Explicit old registration IDs
    // remain retired: replacement intent is keyed by worker name only.
    if replacements.contains(target) {
        return false;
    }
    // Registration IDs retire independently of reusable pane names. Only the
    // newest registration for a name may veto a live replacement.
    if agents
        .iter()
        .filter(|agent| agent.name == target || agent.id == target)
        .max_by_key(|agent| agent.registered_at)
        .is_some_and(|agent| agent.status == cas_types::AgentStatus::Shutdown)
    {
        return true;
    }
    dead.contains(target) && !live.iter().any(|name| name == target)
}

/// A lifecycle envelope's task, as the selecting job read it (cas-786a6).
#[derive(Debug, Clone)]
pub enum LifecycleTaskRead {
    Found(Box<cas_types::Task>),
    NotFound,
    Unavailable(String),
}

/// A held worker-stall nudge's premise checks, read in the selecting job
/// (cas-786a6). `Err` is an unavailable store.
#[derive(Debug, Clone)]
pub struct StallNudgeRead {
    /// The worker no longer holds the stalled task.
    pub stale_task: Result<bool, String>,
    /// The worker showed activity after the nudge was queued.
    pub resumed: Result<bool, String>,
}

/// The store reads one row's delivery decision needs, read by `QueueSelect`
/// off the loop (cas-786a6, factory loop v2 H3). Control decides from these
/// and never opens a store for them.
#[derive(Debug, Clone, Default)]
pub struct RowFacts {
    pub answered_blocker: bool,
    /// Live measured prerequisite failure; read off the control lane.
    pub outcome_hold: Option<String>,
    /// Daemon green readiness, refreshed off the loop. Ok(None) withdraws a
    /// positively stale signal; Err retains the action for a later retry.
    pub director_ready: Option<Result<Option<crate::factory::director::Prompt>, String>>,
    pub message_batch: Vec<cas_store::QueuedPrompt>,
    pub message_senders: Vec<String>,
    /// `wake_gate_state`: consecutive declines and the last wake attempt.
    /// `None` when the read failed.
    pub wake_gate: Option<(u32, Option<chrono::DateTime<chrono::Utc>>)>,
    /// `deferred_inbox_state` (GH #751 durable handoff marker).
    pub deferred_inbox: Option<(chrono::DateTime<chrono::Utc>, u64)>,
    /// cas-8aee: a queued assignment whose task moved on.
    pub assignment_stale: Option<(String, cas_types::TaskStatus)>,
    /// cas-bc8c: the lifecycle envelope's task. `None`: no envelope, or the
    /// task store could not be opened (delivery proceeds, as before).
    pub lifecycle_task: Option<LifecycleTaskRead>,
    /// cas-6eab/cas-b17c: a merge request's task and live git decision.
    pub merge_request: Option<(
        Option<cas_types::Task>,
        crate::prompt_revalidation::MergeRequestDecision,
    )>,
    /// A daemon worker-stall nudge's premise checks.
    pub stall_nudge: Option<StallNudgeRead>,
}

impl crate::supervisor_message_wakes::RowBatchFacts for RowFacts {
    fn can_batch(&self) -> bool {
        self.assignment_stale.is_none()
            && self.deferred_inbox.is_none()
            && self.lifecycle_task.is_none()
            && self.merge_request.is_none()
    }

    fn set_senders(&mut self, senders: Vec<String>) {
        self.message_senders = senders;
    }

    fn set_batch(&mut self, passengers: Vec<cas_store::QueuedPrompt>, senders: Vec<String>) {
        self.message_batch = passengers;
        self.message_senders = senders;
    }
}

/// Read one selected row's [`RowFacts`] on the selecting job's thread.
pub fn read_row_facts(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    tasks: Option<&dyn cas_store::TaskStore>,
    agents: &[cas_types::Agent],
    row: &cas_store::QueuedPrompt,
) -> RowFacts {
    let mut facts = RowFacts {
        answered_blocker: cas_factory_ops::answered_blocker::answered_blocker_alert(cas_dir, row),
        wake_gate: queue.wake_gate_state(row.id).ok(),
        deferred_inbox: queue.deferred_inbox_state(row.id).ok().flatten(),
        assignment_stale: if match queue.is_abandonment_recovery(row.id) {
            Ok(recovery) => recovery,
            Err(error) => {
                tracing::warn!(prompt_id = row.id, %error, "could not classify abandonment recovery");
                false
            }
        } {
            None
        } else {
            super::super::delivery::assignment_stale_status(cas_dir, &row.prompt, &row.target)
        },
        ..RowFacts::default()
    };
    if row.origin == Some(cas_store::QueueOrigin::Daemon)
        && row.source == super::super::teams::DIRECTOR_AGENT_NAME
        && let Some(mut prompt) = super::super::delivery::parse_director_prompt(&row.target, &row.prompt)
    {
        facts.director_ready = Some(if crate::factory::app::prompt_needs_inject_read(&prompt) {
            // Use the immutable delivery identity, including its declared repo,
            // when a queued non-green signal outlives request_changes or a merge.
            let repo_root = prompt.merge_alert.as_ref()
                .and_then(|evidence| tasks.and_then(|tasks| tasks.get(&evidence.task_id).ok()))
                .and_then(|task| task.deliverables.work_target
                    .and_then(|target| target_repo_root(cas_dir, &target)))
                .unwrap_or_else(|| cas_dir.parent().unwrap_or(cas_dir).to_path_buf());
            crate::factory::director::DirectorData::load_with_stores_for_project(
                cas_dir, None, false, None, None,
            ).map_err(|error| error.to_string()).map(|data| {
                crate::factory::director::refresh_ci_merge_signal(
                    &mut prompt, &data, cas_dir, &repo_root,
                ).then_some(prompt)
            })
        } else {
            Ok(Some(prompt))
        });
    }
    if row.origin == Some(cas_store::QueueOrigin::Daemon)
        && let Some(mut prompt) = super::super::delivery::parse_merge_ready_prompt(&row.target, &row.prompt)
    {
        let evidence = prompt.merge_alert.as_ref().expect("parsed readiness evidence").clone();
        let task = tasks.and_then(|tasks| tasks.get(&evidence.task_id).ok());
        let repo_root = task.as_ref()
            .and_then(|task| task.deliverables.work_target.as_ref())
            .and_then(|target| target_repo_root(cas_dir, target))
            .unwrap_or_else(|| cas_dir.parent().unwrap_or(cas_dir).to_path_buf());
        facts.director_ready = Some(crate::factory::director::DirectorData::load_with_stores_for_project(
            cas_dir, None, false, None, None,
        ).map_err(|error| error.to_string()).and_then(|data| {
            if data
                .merge_pipeline_states
                .get(&evidence.task_id)
                .is_some_and(cas_factory::MergePipelineState::is_merge_in_flight)
            {
                return Ok(None);
            }
            if crate::factory::director::refresh_ci_merge_signal(
                &mut prompt, &data, cas_dir, &repo_root,
            ) {
                return Ok(Some(prompt));
            }
            // A failed fetch is not evidence that the merge action went away.
            // Releasing its episode would leave the later digest copies with
            // no action to supplement. Only positive live evidence withdraws.
            if let Some(task) = task {
                let active = matches!(task.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked);
                let moved = active && crate::git_evidence::resolve_ref_commit_sha(&repo_root, &evidence.factory_branch)
                    .is_some_and(|head| head != evidence.factory_tip);
                let integrated = task.deliverables.work_target.as_ref().is_some_and(|target| matches!(
                    crate::prompt_revalidation::revalidate_merge_request(&repo_root, &evidence.factory_tip, &target.target_branch),
                    crate::prompt_revalidation::MergeRequestDecision::AlreadyIntegrated { .. }
                ));
                // cas-3e412: a declined or replaced tip is withdrawn, not retained.
                let superseded = task.deliverables.declined_factory_anchors().contains(&evidence.factory_tip)
                    || task.deliverables.factory_branch_anchor.as_ref().is_some_and(|anchor|
                        task.status == cas_types::TaskStatus::AwaitingMerge && anchor != &evidence.factory_tip);
                if (!active && task.status != cas_types::TaskStatus::AwaitingMerge) || moved || integrated || superseded {
                    return Ok(None);
                }
            }
            Err("live readiness evidence unavailable; retaining queued action".into())
        }));
    }
    if let Some(envelope) = crate::prompt_revalidation::parse_lifecycle_envelope(&row.prompt)
        && let Some(tasks) = tasks
    {
        facts.lifecycle_task = Some(match tasks.get(&envelope.task_id) {
            Ok(task) => LifecycleTaskRead::Found(Box::new(task)),
            Err(cas_store::StoreError::TaskNotFound(_)) => LifecycleTaskRead::NotFound,
            Err(error) => LifecycleTaskRead::Unavailable(error.to_string()),
        });
    }
    if let Some(envelope) = crate::prompt_revalidation::parse_merge_request_envelope(&row.prompt) {
        let task = tasks.and_then(|tasks| tasks.get(&envelope.task_id).ok());
        let repo_root = task
            .as_ref()
            .and_then(|task| task.deliverables.work_target.clone())
            .and_then(|work_target| target_repo_root(cas_dir, &work_target))
            .unwrap_or_else(|| cas_dir.parent().unwrap_or(cas_dir).to_path_buf());
        let git = crate::prompt_revalidation::queued_merge_request_decision(
            &repo_root,
            task.as_ref(),
            &envelope,
        );
        facts.outcome_hold = tasks.and_then(|tasks|
            crate::phase_outcome::check(cas_dir, tasks, &envelope.task_id, true).err());
        facts.merge_request = Some((task, git));
    }
    if facts.director_ready.as_ref().and_then(|read| read.as_ref().ok())
        .and_then(|prompt| prompt.as_ref()).and_then(|prompt| prompt.merge_alert.as_ref())
        .is_some_and(|alert| crate::phase_outcome::merge_hold(cas_dir, &alert.task_id).is_some())
    {
        facts.director_ready = Some(Ok(None));
    }
    if facts.director_ready.is_some()
        && let Some(alert) = super::super::delivery::parse_merge_ready_prompt(&row.target, &row.prompt)
            .or_else(|| super::super::delivery::parse_director_prompt(&row.target, &row.prompt))
            .filter(|prompt| prompt.is_merge_ready())
            .and_then(|prompt| prompt.merge_alert)
        && let Some(task) = tasks.and_then(|tasks| tasks.get(&alert.task_id).ok())
        && let Some((holder, _)) = crate::factory_delivery_wake::crown_merge(cas_dir, &task)
        // cas-25ad: the row names a supervisor and the crown names an agent.
        // As the merge relay does, the holder is the row's recipient only when
        // this registry has it under that name.
        && holder.agent_id != row.target
        && crate::store::open_agent_store(cas_dir).is_ok_and(|agents|
            agents.get(&holder.agent_id).ok().is_none_or(|agent| agent.name != row.target))
    {
        facts.director_ready = Some(Ok(None));
    }
    if row.kind.as_deref() == Some("worker_stall_nudge")
        && row.origin == Some(cas_store::QueueOrigin::Daemon)
    {
        let stale_task = match tasks {
            Some(tasks) => stall_nudge_task_stale(tasks, row, agents).map_err(|error| error.to_string()),
            None => Err("nudge task store unavailable".to_string()),
        };
        let resumed = super::super::prompt_queue_jobs::job_thread_store("event", cas_dir, |dir| {
            Ok(crate::store::open_event_store(dir)?)
        })
        .map_err(|error| format!("nudge event store unavailable: {error}"))
        .and_then(|events| {
            stall_nudge_resumed(events.as_ref(), row, agents).map_err(|error| error.to_string())
        });
        facts.stall_nudge = Some(StallNudgeRead { stale_task, resumed });
    }
    facts
}

/// Writer labels of `QueueSelect`'s two hops (cas-1da2), so a writer-hold WARN
/// names the hop: the row hop (QA retarget, shutdown cancels, death coalesce,
/// `select_for_targets`) and the replies hop (operator replies, wake batching).
pub const QUEUE_SELECT_ROWS_HOP: &str = "QueueSelect rows";

pub const QUEUE_SELECT_REPLIES_HOP: &str = "QueueSelect replies";

/// Factory loop v2 `QueueSelect` (cas-d2a2, spec §4.3 and §4.5 rule 1). Runs
/// on [`super::super::jobs::Lane::Select`], never on the loop: read the roster,
/// re-target QA rejections, withdraw rows for recipients that shut down,
/// collapse duplicate worker deaths and stamp the batch `Selected`, then read
/// each row's facts. cas-b355: only the writes take the store writer
/// ([`super::super::jobs::on_writer`]); the roster, death scan, notice checks and the
/// facts' git and director reads run on the select lane.
pub fn run_queue_select(
    request: &super::super::prompt_queue_jobs::QueueSelectRequest,
    generation: u64,
) -> anyhow::Result<super::super::prompt_queue_jobs::QueueSelection> {
    let session = request.session_name.as_str();
    // Review round 1, M4: this job thread opens each store once.
    let queue = super::super::prompt_queue_jobs::job_thread_prompt_queue(&request.cas_dir)?;
    let registered_agents = super::super::prompt_queue_jobs::job_thread_store(
        "agent",
        &request.cas_dir,
        |dir| Ok(open_agent_store(dir)?),
    )?
    .list(None)?;
    let mut retired_candidates = registered_prompt_sweep_agents(&registered_agents, session);
    retired_candidates.extend(request.dead_workers.iter().cloned());
    retired_candidates.sort();
    retired_candidates.dedup();
    let spawn_queue = super::super::prompt_queue_jobs::job_thread_store(
        "spawn_queue", &request.cas_dir, |dir| Ok(open_spawn_queue_store(dir)?),
    )?;
    let mut replacement_workers = request.replacement_workers.clone();
    let mut shut_down_recipients = Vec::new();
    for name in retired_candidates {
        if worker_recipient_shut_down(&name, &request.dead_workers, &request.worker_names, &registered_agents, &replacement_workers) {
            // Read durable intent at selection too: a recycle may have been
            // queued after control submitted this selection snapshot.
            if spawn_queue.has_pending_spawn(&name, Some(session))? {
                replacement_workers.insert(name);
                continue;
            }
            shut_down_recipients.push(name);
        }
    }

    // Native-extension agents consume their own queue rows. Excluding them
    // from the daemon's target universe prevents this PTY/inbox processor
    // from repeatedly selecting rows it deliberately cannot consume.
    let native_agents: std::collections::HashSet<String> = registered_agents
        .iter()
        .filter(|agent| {
            agent
                .metadata
                .get("native_extension")
                .is_some_and(|value| value == "true")
        })
        .map(|agent| agent.name.clone())
        .collect();
    let registered_session_agents = registered_prompt_sweep_agents(&registered_agents, session);
    // cas-73c8: `director` is a valid target (see prompt_poison_sweep_targets).
    let valid_target_names = prompt_poison_sweep_targets(
        &request.supervisor_name,
        &request.worker_names,
        &registered_session_agents,
    );
    let mut targets: Vec<String> = valid_target_names
        .into_iter()
        .filter(|target| !native_agents.contains(target))
        .collect();
    targets.sort_unstable();
    // cas-20ac: stale cleanup can expose many registration UUIDs for one
    // logical worker. Task-free duplicate deaths collapse BEFORE the delivery
    // batch is selected, otherwise each UUID steals a supervisor turn even
    // though none carries work. The scan is a read; only a scan that finds
    // duplicates takes the writer to collapse them.
    let coalesce_deaths = !targets.is_empty() && {
        let target_refs: Vec<&str> = targets.iter().map(String::as_str).collect();
        cas_recovery::worker_deaths::has_coalescible_worker_deaths(&queue.peek_for_targets(
            &target_refs,
            Some(session),
            cas_recovery::worker_deaths::WORKER_DEATH_COALESCE_SCAN_LIMIT,
        )?)
    };

    let (retargeted_rows, rows) = {
        let (cas_dir, session, limit) = (request.cas_dir.clone(), session.to_string(), request.limit);
        let (targets, shut_down) = (targets.clone(), shut_down_recipients.clone());
        super::super::jobs::on_writer(QUEUE_SELECT_ROWS_HOP, move || -> anyhow::Result<_> {
            let queue = super::super::prompt_queue_jobs::job_thread_prompt_queue(&cas_dir)?;
            // Revalidate before roster selection: an old assignee may already
            // have left the roster, but its task's notice is still live.
            let retargeted_rows = queue.refresh_qa_rejection_targets(&session, None)?;
            for name in &shut_down {
                queue.cancel_unread_for_shutdown(name, Some(&session),
                    "wake withdrawn: recipient has shut down")?;
            }
            // An all-native session has no rows for the PTY/inbox delivery
            // path. The store rejects an empty target universe so accidental
            // session-wide peeks fail loudly.
            if targets.is_empty() {
                return Ok((retargeted_rows, Vec::new()));
            }
            let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
            if coalesce_deaths {
                coalesce_worker_deaths(&cas_dir, queue.as_ref(), &targets, &session)?;
            }
            // Filter by targets AND session to prevent cross-session message
            // theft. A row is only acked after its delivery (at-least-once).
            // No claim is taken here: the loop claims each row just before
            // its transport handoff (review round 1, H1/H2).
            Ok((retargeted_rows, queue.select_for_targets(&targets, Some(&session), limit)?))
        })??
    };

    let mut selection = super::super::prompt_queue_jobs::QueueSelection {
        generation,
        retargeted_rows,
        shut_down_recipients,
        replacement_workers,
        rows,
        ..Default::default()
    };
    selection.rows.retain(|row| {
        crate::qa_post_release::batch_notice_deliverable(&request.cas_dir, queue.as_ref(), row)
            .unwrap_or_else(|error| {
                tracing::warn!(prompt_id = row.id, %error, "batch notice revalidation deferred");
                false
            })
    });
    // cas-786a6 (H3): the decision reads for each row, here, so control
    // decides without a store.
    let tasks = super::super::prompt_queue_jobs::job_thread_store("task_local", &request.cas_dir, |dir| {
        Ok(crate::store::open_task_store_local(dir)?)
    })
    .ok();
    for row in &selection.rows {
        let facts = read_row_facts(
            &request.cas_dir,
            queue.as_ref(),
            tasks.as_deref(),
            &registered_agents,
            row,
        );
        selection.facts.insert(row.id, facts);
    }
    // cas-1d2a: `operator_replies` is true on every pass while Commander is
    // connected, so this second writer hop (two uncached store opens, each
    // running its schema init, to adopt notices) ran on every pass even with
    // nothing to read or adopt. Look first, on the select lane.
    if (request.operator_replies && operator_work_pending(request, queue.as_ref()))
        || !selection.rows.is_empty()
    {
        let cas_dir = request.cas_dir.clone();
        let (session, supervisor) = (session.to_string(), request.supervisor_name.clone());
        let (operator_replies, adopt, deferred) = (
            request.operator_replies,
            request.adopt_operator_notices,
            request.deferred_operator_replies.clone(),
        );
        let agents = registered_agents.clone();
        let (rows, facts) = (selection.rows.clone(), selection.facts.clone());
        let (replies, (rows, facts)) = super::super::jobs::on_writer(QUEUE_SELECT_REPLIES_HOP, move || {
            let replies = operator_replies.then(|| {
                let queue = super::super::prompt_queue_jobs::job_thread_prompt_queue(&cas_dir)?;
                read_operator_replies(&cas_dir, queue.as_ref(), &session, adopt, &deferred)
            });
            // Batching is optional. Even a late park-write error must leave
            // the original action rows available to the normal delivery path
            // this pass.
            let (mut batched_rows, mut batched_facts) = (rows.clone(), facts.clone());
            let batched = match crate::supervisor_message_wakes::schedule(
                &cas_dir, &session, &supervisor, &agents,
                &mut batched_rows, &mut batched_facts, chrono::Utc::now(),
            ) {
                Ok(()) => (batched_rows, batched_facts),
                Err(error) => {
                    crate::supervisor_message_wakes::warn_batching_failure(
                        &cas_dir, &error, std::time::Instant::now(),
                    );
                    (rows, facts)
                }
            };
            (replies, batched)
        })?;
        match replies {
            Some(Ok(replies)) => selection.operator_replies = replies,
            Some(Err(error)) => tracing::debug!(%error, "operator replies unavailable this selection"),
            None => {}
        }
        selection.rows = rows;
        selection.facts = facts;
    }
    // cas-7aca: a Codex supervisor has no turn-start hook, so its typed wake
    // carries the snapshot. Rendered here, off the control lane, and only
    // when a supervisor row can become a wake (cas-7a05): whole rows carry none.
    if request.supervisor_cli == cas_mux::SupervisorCli::Codex
        && selection.rows.iter().any(|row| {
            (row.target == "supervisor" || row.target == request.supervisor_name)
                && !crate::state_snapshot::shown_whole(row)
        })
    {
        selection.supervisor_state = Some(crate::state_snapshot::for_pane(
            &request.cas_dir, session, &request.supervisor_name,
        ));
    }
    selection.native_agents = native_agents;
    selection.registered_agents = registered_agents;
    // Wake the loop so the batch is delivered now, not after its idle sleep
    // (up to 500 ms headless). One wake per selection: no spin.
    if !selection.rows.is_empty() {
        let _ = cas_factory::notify_daemon(&request.cas_dir);
    }
    Ok(selection)
}

/// Whether the operator half of a selection has a reply to read or a notice to
/// adopt (cas-1d2a). Reads only. An error counts as pending, so the writer hop
/// then does what it always did.
fn operator_work_pending(
    request: &super::super::prompt_queue_jobs::QueueSelectRequest,
    queue: &dyn cas_store::PromptQueueStore,
) -> bool {
    let deferred = &request.deferred_operator_replies;
    let replies = queue.peek_operator_replies(
        &request.session_name,
        10usize.saturating_add(deferred.len()),
    );
    if replies.map_or(true, |rows| rows.iter().any(|row| !deferred.contains(&row.id))) {
        return true;
    }
    request.adopt_operator_notices
        && super::super::prompt_queue_jobs::job_thread_store("supervisor_queue", &request.cas_dir, |dir| {
            Ok(crate::store::open_supervisor_queue_store(dir)?)
        })
        .and_then(|notices| {
            notices
                .list_pending_prompt_outbox("operator", "supervisor_notice", 1)
                .map_err(anyhow::Error::from)
        })
        .map_or(true, |pending| !pending.is_empty())
}

/// cas-20ac: collapse task-free duplicate worker deaths. Runs on the writer.
fn coalesce_worker_deaths(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    targets: &[&str],
    session: &str,
) -> anyhow::Result<()> {
    let death_candidates = queue.peek_for_targets(
        targets,
        Some(session),
        cas_recovery::worker_deaths::WORKER_DEATH_COALESCE_SCAN_LIMIT,
    )?;
    let supervisor_queue = super::super::prompt_queue_jobs::job_thread_store(
        "supervisor_queue",
        cas_dir,
        |dir| Ok(crate::store::open_supervisor_queue_store(dir)?),
    )
    .ok();
    match cas_recovery::worker_deaths::coalesce_pending_worker_deaths(
        queue,
        supervisor_queue.as_deref(),
        &death_candidates,
    ) {
        Ok(report) if report.duplicates > 0 => tracing::info!(
            target: "cas::coordination",
            stage = "worker_death_coalesced",
            families = report.families,
            duplicates = report.duplicates,
            "cas-20ac: collapsed duplicate no-task worker deaths before supervisor delivery"
        ),
        Err(error) => tracing::warn!(
            target: "cas::coordination",
            stage = "worker_death_coalesce_failed",
            %error,
            "cas-20ac: duplicate worker-death coalescing failed; rows remain pending"
        ),
        _ => {}
    }
    Ok(())
}

/// Shared by the inline budget preview and the admitted transport payload.
pub(super) fn batch_member_body(member: &cas_store::QueuedPrompt) -> String {
    format!("\n\n{}\nFrom: {}\n{}",
        cas_notices::provenance::first_message_provenance(member),
        member.source, member.prompt)
}
