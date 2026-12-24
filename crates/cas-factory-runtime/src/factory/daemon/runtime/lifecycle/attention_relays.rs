use super::super::{delivery, queue_and_events};
use super::{attention_episode_key, page_operator_for_idle_supervisor};

/// cas-47d4: an idle-factory wake asks the supervisor to spawn workers, so it
/// waits for a free machine and project slot. A census that cannot be read
/// wakes anyway: a refused spawn names the limit, a missed wake names nothing.
fn worker_slot_free(cas_dir: &std::path::Path) -> bool {
    let config = crate::config::Config::load(cas_dir).unwrap_or_default();
    crate::factory_build_routing::live_workers(cas_dir)
        .map_or(true, |live| live.remaining(&config) > 0)
}

/// cas-244b8b12: the tasks that can start now, named by the two wakes that
/// used to leave them out. Idle with ready work said "read the ready list";
/// a finished focused epic said "assemble it" while other work could start
/// (2026-12-22, three times). Either keeps its own text when nothing can.
fn startable_now(
    cas_dir: &std::path::Path,
    next_step: &crate::factory::director::SupervisorActionableState,
) -> Option<String> {
    use crate::factory::director::SupervisorActionableState::{AssembleGatePipeline, IdleFactoryReadyWork};
    let idle = match next_step {
        IdleFactoryReadyWork { crown_holder: None, .. } => "no workers are running. ",
        AssembleGatePipeline { .. } => "",
        _ => return None,
    };
    let session = std::env::var("CAS_FACTORY_SESSION").ok();
    let advice = cas_workflow::start_advice::current(cas_dir, session.as_deref());
    (!advice.start.is_empty()).then(|| format!("Drive to the exit: {idle}{}", advice.sentence()))
}

/// cas-979c: whether the relay below would drop an idle-factory wake now, for
/// a held project or a full machine. The delivery read asks first, so a wake
/// that cannot land is dropped before its ready-set key is spent.
pub fn idle_wake_blocked(cas_dir: &std::path::Path) -> bool {
    cas_store::project_hold::is_held(cas_dir) || !worker_slot_free(cas_dir)
}

/// cas-979c: relay the delivered events, in order. An idle-factory wake the
/// relay drops (a held project, a full machine) never reached the supervisor,
/// so `dropped_idle_wake` tells the loop to forget its ready-set key.
pub fn relay_delivery_events(
    cas_dir: &std::path::Path,
    events: &[(crate::factory::director::DirectorEvent, Option<chrono::DateTime<chrono::Utc>>)],
    dropped_idle_wake: &std::sync::atomic::AtomicBool,
) {
    for (event, episode_start) in events {
        let outcome = enqueue_worker_attention_relay_for_episode(cas_dir, event, *episode_start);
        if outcome == WorkerAttentionRelayOutcome::NotApplicable && event.is_idle_factory_wake() {
            dropped_idle_wake.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

pub fn enqueue_worker_attention_relay_for_episode(
    cas_dir: &std::path::Path,
    event: &crate::factory::director::DirectorEvent,
    episode_start: Option<chrono::DateTime<chrono::Utc>>,
) -> WorkerAttentionRelayOutcome {
    if let crate::factory::director::DirectorEvent::SupervisorStalled {
        next_step,
        occurrence,
        actionable_idle_secs,
        operator_page_episode,
    } = event
    {
        if cas_store::project_hold::is_held(cas_dir) {
            return WorkerAttentionRelayOutcome::NotApplicable;
        }
        if matches!(next_step, crate::factory::director::SupervisorActionableState::IdleFactoryReadyWork { .. })
            && !worker_slot_free(cas_dir)
        {
            return WorkerAttentionRelayOutcome::NotApplicable;
        }
        if let Some(episode) = operator_page_episode {
            page_operator_for_idle_supervisor(cas_dir, next_step, *episode);
        }
        // gate[W-47 watchdog]: Merged-close-blocked relay (merged_close_blocked)
        if let Some(tasks) = next_step.merged_close_blocked_tasks().filter(|tasks| !tasks.is_empty()) {
            // Each delivery owns one durable notice, even when the mixed queue
            // gains another task or the supervisor/daemon starts a new turn.
            let mut merged = WorkerAttentionRelayOutcome::Pending;
            let mut pending = false;
            for task in tasks {
                let single = crate::factory::director::SupervisorActionableState::MergeCloseBlocked {
                    tasks: vec![task.clone()],
                };
                let stable_key = single.merged_close_blocked_relay_key().unwrap();
                let outcome = enqueue_worker_attention_relay_detail_with_key(
                    cas_dir, "merged_close_blocked", "supervisor", Some(&task.task_id),
                    Some(*actionable_idle_secs),
                    |prefix| format!("Supervisor actionable-idle for {}m. {}",
                        actionable_idle_secs / 60, single.next_step_text_for(prefix)),
                    occurrence, Some(&stable_key),
                );
                pending |= matches!(outcome, WorkerAttentionRelayOutcome::Pending);
                merged = outcome;
            }
            if pending { merged = WorkerAttentionRelayOutcome::Pending; }

            // A mixed queue still needs the old genuinely-unmerged merge
            // demand. Its occurrence-based key preserves the prior refire
            // behavior, while the merged task remains stable-key deduped.
            if let Some(unmerged) = next_step.unmerged_merge_state() {
                let unmerged_detail = format!(
                    "Supervisor actionable-idle for {}m. {}",
                    actionable_idle_secs / 60,
                    unmerged.next_step_text()
                );
                let unmerged_outcome = enqueue_worker_attention_relay_detail(
                    cas_dir,
                    "supervisor_stalled",
                    "supervisor",
                    None,
                    Some(*actionable_idle_secs),
                    &unmerged_detail,
                    occurrence,
                );
                return if matches!(merged, WorkerAttentionRelayOutcome::Pending) {
                    unmerged_outcome
                } else {
                    merged
                };
            }
            return merged;
        }
        let detail = format!(
            "Supervisor actionable-idle for {}m. {}",
            actionable_idle_secs / 60,
            startable_now(cas_dir, next_step).unwrap_or_else(|| next_step.next_step_text())
        );
        return enqueue_worker_attention_relay_detail(
            cas_dir,
            "supervisor_stalled",
            "supervisor",
            None,
            Some(*actionable_idle_secs),
            &detail,
            occurrence,
        );
    }
    let (kind, worker, task_id, elapsed_secs) = match event {
        crate::factory::director::DirectorEvent::WorkerIdle {
            worker,
            active_task: None,
        } => ("worker_idle", worker.as_str(), None, None),
        crate::factory::director::DirectorEvent::WorkerStalled {
            worker,
            task_id,
            elapsed_secs,
            escalate: true,
        } => (
            "worker_stalled",
            worker.as_str(),
            Some(task_id.as_str()),
            Some(*elapsed_secs),
        ),
        _ => return WorkerAttentionRelayOutcome::NotApplicable,
    };
    if let Some(task_id) = task_id {
        match cas_notices::close_recovery::route_held_no_delivery_close(cas_dir, task_id) {
            Ok(true) => return WorkerAttentionRelayOutcome::NotApplicable,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%task_id, %error, "held no-delivery close routing failed");
                return WorkerAttentionRelayOutcome::Pending;
            }
        }
    }
    let detail = match (kind, task_id, elapsed_secs) {
        ("worker_stalled", Some(task), Some(elapsed)) => format!(
            "Worker {worker} is stalled on {task} after {}m without activity.",
            elapsed / 60
        ),
        _ => format!("Worker {worker} is idle with no active task and needs supervisor attention."),
    };
    let Some(episode_start) = episode_start else {
        // No timestamp evidence is not a new occurrence. Never substitute
        // delivery time, which would manufacture a fresh alarm on every retry.
        return WorkerAttentionRelayOutcome::Pending;
    };
    let subject = task_id
        .map(|task| serde_json::json!([worker, task]).to_string())
        .unwrap_or_else(|| worker.to_string());
    let episode_key = attention_episode_key(kind, &subject, episode_start);
    if kind == "worker_stalled" {
        crate::quality_ledger::intervention(
            cas_dir,
            cas_store::InterventionKind::StaleAlert,
            format!("stale_alert|{episode_key}"),
            task_id,
            Some(worker),
            None,
        );
    }
    // cas-3e412: one stall alarm per (worker, task); a later stall episode on
    // the same task is the same unanswered alarm, not a new one.
    let stable_key = (kind == "worker_stalled").then_some(subject.as_str());
    enqueue_worker_attention_relay_detail_with_key(
        cas_dir,
        kind,
        worker,
        task_id,
        elapsed_secs,
        |_| detail.clone(),
        &episode_key,
        stable_key,
    )
}


/// Persist one confirmed worker stoppage through the same durable supervisor
/// relay used by director-detected idle and stall events.  This is deliberately
/// narrower than a normal-message delivery failure: callers invoke it only
/// after a bounded wake retry has also started no harness turn (cas-ac97).
/// GH #1163: one durable incident per worker per fixed five-minute UTC window.
pub(in super::super) fn enqueue_worker_delivery_stalled_relay(
    cas_dir: &std::path::Path,
    worker: &str,
    message_id: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> WorkerAttentionRelayOutcome {
    let detail = format!(
        "Worker {worker} started no harness turn after normal message {message_id} and its bounded retry."
    );
    enqueue_worker_attention_relay_detail(
        cas_dir,
        "worker_delivery_stalled",
        worker,
        None,
        None,
        &detail,
        // A durable worker/window identity coalesces concurrent probes and
        // retries after daemon restarts. Distinct workers retain separate keys.
        &format!("delivery-window:{}", now.timestamp().div_euclid(5 * 60)),
    )
}

pub(in super::super) fn enqueue_usage_limit_relay(
    cas_dir: &std::path::Path, worker: &str, occurrence: &str, detail: &str,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_inner(cas_dir, "worker_unavailable", worker, None, None,
        |_| detail.to_owned(), occurrence, None, &[], true).0
}

/// cas-2589: occurrences of a worker turn the provider refused. The worker
/// sits idle until its supervisor acts, so the wake carries a blocker.
const TURN_REFUSED_OCCURRENCE: &str = "turn-refused:";

pub(in super::super) fn enqueue_worker_turn_refused_relay(
    cas_dir: &std::path::Path, worker: &str, task_id: Option<&str>, turn: &str, detail: &str,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_inner(cas_dir, "worker_unavailable", worker, task_id, None,
        |_| detail.to_owned(), &format!("{TURN_REFUSED_OCCURRENCE}{turn}"), None, &[], true).0
}

pub(in super::super) fn enqueue_worker_mcp_disconnect_relay(
    cas_dir: &std::path::Path, worker: &str, front_pid: u32, occurrence: &str,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_inner(
        cas_dir, "worker_unavailable", worker, None, None,
        |prefix| format!(
            "Worker {worker} lost its Cassy MCP channel (last listed front PID {front_pid} exited). \
             Reconnect Cassy MCP in the worker pane if supported. To resume in a fresh pane, \
             checkpoint any uncommitted work and run `{prefix}factory action=recycle_worker target={worker}`."
        ),
        occurrence, None, &[], false,
    ).0
}


/// cas-2ffe (GH #915): several workers' harnesses exited within the
/// correlation window. One wake names every worker and its exit status, keyed
/// on the first exit so a retry or daemon restart cannot repeat it.
#[cfg(any(test, feature = "test-support"))]
pub(in super::super) fn enqueue_correlated_worker_deaths_relay(
    cas_dir: &std::path::Path,
    group: &[queue_and_events::ObservedWorkerExit],
) -> WorkerAttentionRelayOutcome {
    enqueue_folded_worker_deaths_relay(cas_dir, group).outcome
}

/// cas-26c8: [`enqueue_correlated_worker_deaths_relay`] plus whether the
/// fold's durable row is recorded and its prompt enqueued, which decide what
/// happens to the held per-worker relays.
pub(in super::super) fn enqueue_folded_worker_deaths_relay(
    cas_dir: &std::path::Path,
    group: &[queue_and_events::ObservedWorkerExit],
) -> super::FoldedRelayAttempt {
    let Some(first) = group.first() else {
        return FoldedRelayAttempt {
            outcome: WorkerAttentionRelayOutcome::NotApplicable,
            recorded: false,
            prompt_enqueued: false,
            recipient: None,
        };
    };
    let last = group.last().unwrap_or(first);
    let spread_ms = (last.at - first.at).num_milliseconds().max(0);
    let workers = group
        .iter()
        .map(|exit| format!("{} ({})", exit.worker, exit.status))
        .collect::<Vec<_>>()
        .join("; ");
    // cas-26c8 (ct2_p2_died_together_folds): this relay replaces the
    // per-worker worker_died relays, so each worker's tasks and cleaned tail
    // (12 lines / 600 chars, clean_death_tail) are listed here.
    let entries = group
        .iter()
        .map(|exit| {
            let Some(death) = exit.death.as_ref() else {
                return format!("- {} ({})", exit.worker, exit.status);
            };
            let list = |ids: &[String]| {
                if ids.is_empty() { "none".to_string() } else { ids.join(", ") }
            };
            let tail = death
                .exit
                .output_tail
                .as_deref()
                .map(|tail| {
                    let quoted = tail.lines().map(|line| format!("    > {line}")).collect::<Vec<_>>();
                    format!("\n  last output:\n{}", quoted.join("\n"))
                })
                .unwrap_or_default();
            let preserved = if death.summary.preserved_delivery_task_ids.is_empty() {
                String::new()
            } else {
                format!(
                    "; preserved pending deliveries {} (not released to Open; review/merge or `task action=request_changes`)",
                    list(&death.summary.preserved_delivery_task_ids),
                )
            };
            format!(
                "- {} ({}): held tasks {}; parked {}{}{tail}",
                exit.worker,
                exit.status,
                list(&death.summary.held_task_ids),
                list(&death.summary.recovered_task_ids),
                preserved,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let detail = format!(
        "{count} worker harnesses exited within {spread_ms} ms of each other, starting {start}: \
         {workers}. Treat this as one incident with a shared cause (host, harness binary, \
         account or network) before respawning. This relay replaces the per-worker \
         worker-died relays:\n{entries}",
        count = group.len(),
        start = first.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    );
    let occurrence = format!("{}:{}", first.worker, first.at.timestamp_millis());
    let folded_incidents = group
        .iter()
        .filter_map(|exit| exit.death.as_ref())
        .map(|death| cas_observe::orphan_recovery::death_incident_key(&death.agent))
        .collect::<Vec<_>>();
    let (outcome, prompt_enqueued, recorded, recipient) = enqueue_worker_attention_relay_inner(
        cas_dir,
        "workers_died_together",
        &first.worker,
        None,
        None,
        |_| detail.clone(),
        &occurrence,
        None,
        &folded_incidents,
        true,
    );
    FoldedRelayAttempt {
        outcome,
        recorded,
        prompt_enqueued,
        recipient,
    }
}

/// cas-ff42 L2: inject the prompt of a fold's per-recipient copy (a live
/// Director's, say) to that recipient, as the per-worker prompts the fold
/// replaced would have been. The row is re-read on the write lane first.
pub(in super::super) fn inject_fold_copy_prompt(
    cas_dir: &std::path::Path,
    notification_id: i64,
    payload: &serde_json::Value,
) -> WorkerAttentionRelayOutcome {
    use cas_store::{NotificationPriority, SupervisorQueueStore};
    let Ok(queue) = crate::store::open_supervisor_queue_store(cas_dir) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    match queue.get(notification_id) {
        Ok(Some(row)) if row.prompt_delivered_at.is_none() && row.processed_at.is_none() => {}
        _ => return WorkerAttentionRelayOutcome::NotApplicable,
    }
    let text = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
    let (Some(recipient), Some(worker), Some(detail)) =
        (text("fold_copy_for"), text("worker"), text("detail"))
    else {
        return WorkerAttentionRelayOutcome::NotApplicable;
    };
    let (Ok(agents), Ok(prompt_queue)) = (
        crate::store::open_agent_store(cas_dir),
        crate::store::open_prompt_queue_store(cas_dir),
    ) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let Ok(agent) = agents.get(recipient) else {
        return WorkerAttentionRelayOutcome::NotApplicable;
    };
    let prefix = crate::harness_policy::agent_tool_prefix(&agent).unwrap_or("");
    let body = format!(
        "<worker-attention kind=\"workers_died_together\" worker=\"{worker}\" notification_id=\"{notification_id}\">\n{detail}\nRun `{prefix}factory action=worker_status` and reassign or recover the worker as needed.\n</worker-attention>"
    );
    if prompt_queue
        .enqueue_idempotent(
            &format!("{}worker-attention:{notification_id}", cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX),
            &agent.name,
            &body,
            agent.factory_session.as_deref(),
            Some(&format!("workers_died_together: {worker}")),
            Some(NotificationPriority::Critical),
            &format!("worker-attention-outbox:{notification_id}"),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .is_err()
    {
        return WorkerAttentionRelayOutcome::Pending;
    }
    delivery::wake_daemon_after_enqueue(cas_dir);
    let _ = queue.mark_prompt_delivered(notification_id);
    WorkerAttentionRelayOutcome::Persisted { notification_id }
}

/// cas-26c8 review M1: re-drive a folded relay whose durable row (with its
/// members already stamped) exists but whose prompt never reached the queue,
/// e.g. the daemon stopped between the two. The stored detail and occurrence
/// replay the same idempotent key.
pub(in super::super) fn redrive_folded_worker_deaths_relay(
    cas_dir: &std::path::Path,
    notification_id: i64,
    payload: &serde_json::Value,
) -> WorkerAttentionRelayOutcome {
    use cas_store::SupervisorQueueStore;
    // Re-read on the write lane: a prompt injected since the sweep's read
    // means there is nothing to re-drive.
    match crate::store::open_supervisor_queue_store(cas_dir).map(|queue| queue.get(notification_id)) {
        Ok(Ok(Some(row))) if row.prompt_delivered_at.is_none() => {}
        _ => return WorkerAttentionRelayOutcome::NotApplicable,
    }
    let text = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
    let (Some(worker), Some(detail), Some(occurrence)) =
        (text("worker"), text("detail"), text("occurrence"))
    else {
        return WorkerAttentionRelayOutcome::NotApplicable;
    };
    let folded_incidents = payload
        .get("folded_incidents")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    enqueue_worker_attention_relay_inner(
        cas_dir,
        "workers_died_together",
        worker,
        None,
        None,
        |_| detail.to_string(),
        occurrence,
        None,
        &folded_incidents,
        true,
    )
    .0
}

/// cas-4143: a teammate permission request CAS did not pre-approve has waited
/// past the threshold. Name the worker, tool, command and age, and give the
/// supervisor the approve/deny commands. One wake per request id.
pub(in super::super) fn enqueue_worker_approval_pending_relay(
    cas_dir: &std::path::Path,
    request: &crate::factory_permission_relay::WorkerPermissionRequest,
) -> WorkerAttentionRelayOutcome {
    let worker = request.worker.as_str();
    let id = request.request_id.as_str();
    let detail = format!(
        "Worker {worker} has waited {age}s for a {tool} permission that Claude Code parked for a \
         team lead nobody plays (request {id}): `{command}`. CAS did not pre-approve this call. \
         Approve with `cas factory approve {worker} --request {id}` or deny with \
         `cas factory deny {worker} --request {id} --reason \"...\"`.",
        age = request.age_secs,
        tool = request.tool_name,
        command = request.command_excerpt,
    );
    enqueue_worker_attention_relay_detail(
        cas_dir,
        "worker_approval_pending",
        worker,
        None,
        Some(request.age_secs),
        &detail,
        id,
    )
}

/// Tasks replicate between machines; worker registrations do not. Delivery
/// relays belong to the registered worker's factory, never an ambient watcher.
/// Retired registrations still support successor/operator recovery. An empty
/// worker is a supervisor-owned epic PR and retains ambient session routing.
pub(super) fn delivery_relay_factory_session(
    agents: &dyn cas_store::AgentStore,
    worker: &str,
) -> Result<Option<String>, WorkerAttentionRelayOutcome> {
    if worker.is_empty() {
        return Ok(std::env::var("CAS_FACTORY_SESSION").ok());
    }
    agents
        .list(None)
        .map_err(|_| WorkerAttentionRelayOutcome::Pending)?
        .into_iter()
        .filter(|agent| {
            agent.role == cas_types::AgentRole::Worker
                && cas_types::task_assignee_matches(Some(worker), &agent.id, &agent.name)
        })
        .max_by_key(|agent| (agent.id == worker, agent.registered_at))
        .and_then(|agent| agent.factory_session)
        .filter(|session| !session.trim().is_empty())
        .map(Some)
        .ok_or(WorkerAttentionRelayOutcome::Pending)
}

/// The fail-safe for supervisor traffic that is NOT wake-eligible (cas-d9a8).
///
/// A worker's blocker, verification handoff or plan carries no CAS-emitted
/// envelope, so it stays inbox-only — waking on those would mean waking on a
/// keyword, which is the class of check cas-d9a8 removed. But "inbox-only"
/// became "discovered by polling", and on 2026-09-04 that hid a verification
/// dispatch-id handoff that blocked a task close for hours.
///
/// So the messages themselves stay quiet and CAS says the COUNT out loud
/// instead: one relay naming how many supervisor-addressed messages have gone
/// unread past their delivery-stalled threshold, and who sent the oldest.
///
/// `oldest_id` is the dedupe key, which sets the cadence for free: the relay
/// fires once per distinct backlog head. A supervisor who reads the oldest
/// moves the head and gets told about what is still waiting; a supervisor who
/// reads nothing is not told twice about the same message.
pub fn enqueue_supervisor_unread_relay(
    cas_dir: &std::path::Path,
    oldest_sender: &str,
    oldest_id: i64,
    unread: usize,
) -> WorkerAttentionRelayOutcome {
    let detail = if unread == 1 {
        format!(
            "1 message addressed to you has gone unread past its delivery threshold — message {oldest_id}, from {oldest_sender}. No message-specific read or wake confirmation has been recorded."
        )
    } else {
        format!(
            "{unread} messages addressed to you have gone unread past their delivery threshold. The oldest is message {oldest_id}, from {oldest_sender}. No message-specific read or wake confirmation has been recorded for this backlog."
        )
    };
    let key = format!("supervisor-unread:{oldest_id}");
    enqueue_worker_attention_relay_detail_with_key(
        cas_dir,
        "supervisor_unread",
        oldest_sender,
        None,
        None,
        |_| detail.clone(),
        &key,
        Some(&key),
    )
}

/// A relay is consumed by an in-memory detector only after both durable lanes
/// are confirmed. `Pending` deliberately leaves that detector eligible for a
/// retry; the occurrence key makes the replay idempotent after a partial write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerAttentionRelayOutcome {
    Persisted { notification_id: i64 },
    Pending,
    NotApplicable,
}

/// The daemon observed one original physical write past its outcome bound.
/// Retry the same durable episode, never the prompt's PTY bytes.
pub(in super::super) fn enqueue_blocked_pty_write_relay(
    cas_dir: &std::path::Path,
    pane: &str,
    detail: &str,
    occurrence: &str,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_detail(
        cas_dir,
        "pty_write_stalled",
        pane,
        None,
        None,
        detail,
        occurrence,
    )
}

pub(super) fn enqueue_worker_attention_relay_detail(
    cas_dir: &std::path::Path,
    kind: &str,
    worker: &str,
    task_id: Option<&str>,
    elapsed_secs: Option<u64>,
    detail: &str,
    occurrence: &str,
) -> WorkerAttentionRelayOutcome {
    enqueue_worker_attention_relay_detail_with_key(
        cas_dir,
        kind,
        worker,
        task_id,
        elapsed_secs,
        |_| detail.to_string(),
        occurrence,
        None,
    )
}

pub(in super::super) fn enqueue_worker_attention_relay_detail_with_key(
    cas_dir: &std::path::Path,
    kind: &str,
    worker: &str,
    task_id: Option<&str>,
    elapsed_secs: Option<u64>,
    detail: impl Fn(&str) -> String,
    occurrence: &str,
    stable_key: Option<&str>,
) -> WorkerAttentionRelayOutcome {
    // Held close/freeze notices name a gate action, not a worker to recover.
    let needs_recovery = !matches!(kind, "progress_operator_held" | "progress_close_refused");
    enqueue_worker_attention_relay_inner(
        cas_dir, kind, worker, task_id, elapsed_secs, detail, occurrence, stable_key, &[], needs_recovery,
    )
    .0
}

/// cas-26c8 / cas-ff42: one folded-relay attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct FoldedRelayAttempt {
    pub outcome: WorkerAttentionRelayOutcome,
    /// The fold's durable row is committed, which stamped its members in the
    /// same transaction. From here the death sweep owns its prompt.
    pub recorded: bool,
    pub prompt_enqueued: bool,
    /// cas-ff42 review: who the fold went to, for whether the death sweep
    /// re-drives its prompt.
    pub recipient: Option<String>,
}

/// The durable dedupe key of one worker-attention episode (its
/// `supervisor_queue.transition_key`), shared by the relay writer and the
/// sweeps that ask whether an episode was already relayed (cas-b080).
pub(super) fn worker_attention_relay_key(
    factory_session: Option<&str>,
    kind: &str,
    worker: &str,
    occurrence: &str,
) -> String {
    format!(
        "worker-attention:{}:{kind}:{worker}:{occurrence}",
        factory_session.unwrap_or("")
    )
}

/// The relay, whether its supervisor prompt is enqueued, and whether its
/// durable row is recorded. A `Pending` outcome whose prompt is enqueued
/// failed only to stamp the durable row: the supervisor will still hear it
/// (cas-26c8 L2). A recorded row the prompt never reached is re-driven by the
/// death sweep (cas-ff42 L1).
#[allow(clippy::too_many_arguments)]
fn enqueue_worker_attention_relay_inner(
    cas_dir: &std::path::Path,
    kind: &str,
    worker: &str,
    task_id: Option<&str>,
    elapsed_secs: Option<u64>,
    detail: impl Fn(&str) -> String,
    occurrence: &str,
    stable_key: Option<&str>,
    folded_incidents: &[String],
    needs_recovery: bool,
) -> (WorkerAttentionRelayOutcome, bool, bool, Option<String>) {
    use cas_store::{NotificationPriority, NotifyIdempotentResult};

    // cas-b1a5: every kind relayed here wakes the supervisor only if cas_types
    // declares it (the wake gate and the store both read that list). The
    // others are woken by their blocker envelope, or are held-close notices.
    debug_assert!(
        cas_types::is_supervisor_wake_attention_kind(kind)
            || matches!(
                kind,
                "progress_stalled" | "pty_write_stalled" | "progress_close_refused" | "progress_operator_held"
            ),
        "worker-attention kind {kind} is not declared in cas_types::SUPERVISOR_WAKE_ATTENTION_KINDS"
    );
    let Ok(agent_store) = crate::store::open_agent_store(cas_dir) else {
        tracing::warn!("worker attention relay skipped: agent store unavailable");
        return (WorkerAttentionRelayOutcome::Pending, false, false, None);
    };
    // Merged approval recovery reuses the typed delivery-stall lane, but
    // belongs to the delivering worker's factory just like other PR relays.
    let delivery_recovery = kind == "worker_delivery_stalled"
        && stable_key.is_some_and(|key| key.starts_with("delivery-pr-merged:"));
    let factory_session = if delivery_recovery || matches!(kind, "pr_lane_failed" | "delivery_pr_merge_timeout") {
        match delivery_relay_factory_session(agent_store.as_ref(), worker) {
            Ok(session) => session,
            Err(outcome) => return (outcome, false, false, None),
        }
    } else {
        std::env::var("CAS_FACTORY_SESSION").ok()
    };
    let supervisor = cas_notices::supervisors::resolve_notice_recipient(agent_store.as_ref(), factory_session.as_deref());
    let Ok(supervisor_queue) = crate::store::open_supervisor_queue_store(cas_dir) else {
        tracing::warn!(worker = %worker, kind, "worker attention relay skipped: supervisor queue unavailable");
        return (WorkerAttentionRelayOutcome::Pending, false, false, Some(supervisor.id.clone()));
    };
    // `occurrence` identifies the detected episode, not this delivery attempt.
    // A retry after a durable-only write must reuse it across daemon restarts.
    let key = stable_key
        .map(|key| {
            format!(
                "worker-attention:{}:{kind}:{key}",
                factory_session.as_deref().unwrap_or("")
            )
        })
        .unwrap_or_else(|| {
            worker_attention_relay_key(factory_session.as_deref(), kind, worker, occurrence)
        });
    let payload = serde_json::json!({
        "kind": kind,
        "worker": worker,
        "task_id": task_id,
        "elapsed_secs": elapsed_secs,
        "detail": detail(""),
        "factory_session": factory_session,
        "occurrence": occurrence,
        "folded_incidents": folded_incidents,
        "needs_recovery": needs_recovery,
    })
    .to_string();
    // cas-26c8: a folded multi-worker death replaces Critical worker_died
    // relays, so it keeps their priority.
    let priority = if kind == "workers_died_together" {
        NotificationPriority::Critical
    } else {
        NotificationPriority::High
    };
    // cas-26c8 review M1: a folded relay is recorded in the same transaction
    // that stamps the per-worker worker_died rows it replaces.
    let recorded = if folded_incidents.is_empty() {
        supervisor_queue.notify_idempotent(&supervisor.id, kind, &payload, priority, &key)
    } else {
        supervisor_queue.notify_idempotent_folding(
            &supervisor.id,
            kind,
            &payload,
            priority,
            &key,
            "worker_died",
            folded_incidents,
        )
    };
    let notification_id = match recorded {
        Ok(NotifyIdempotentResult::Created(id)) => id,
        Ok(NotifyIdempotentResult::AlreadyExists {
            id,
            prompt_delivered: true,
        }) => {
            return (
                WorkerAttentionRelayOutcome::Persisted {
                    notification_id: id,
                },
                true,
                true,
                Some(supervisor.id.clone()),
            );
        }
        Ok(NotifyIdempotentResult::AlreadyExists {
            id,
            prompt_delivered: false,
        }) => id,
        Err(error) => {
            tracing::error!(worker = %worker, kind, %error, "worker attention relay durable enqueue failed");
            return (WorkerAttentionRelayOutcome::Pending, false, false, Some(supervisor.id.clone()));
        }
    };
    let Ok(prompt_queue) = crate::store::open_prompt_queue_store(cas_dir) else {
        tracing::error!(worker = %worker, kind, notification_id, "worker attention relay left pending: prompt queue unavailable");
        return (WorkerAttentionRelayOutcome::Pending, false, true, Some(supervisor.id.clone()));
    };
    // Resolve the registered receiver at this enqueue attempt, including retries
    // after a durable-only write. Missing harness evidence stays neutral; the
    // daemon's own process environment does not describe the receiving agent.
    let prefix = agent_store
        .get(&supervisor.id)
        .ok()
        .as_ref()
        .and_then(crate::harness_policy::agent_tool_prefix)
        .unwrap_or("");
    let detail = detail(prefix);
    let recovery = if needs_recovery {
        format!("\nRun `{prefix}factory action=worker_status` and reassign or recover the worker as needed.")
    } else {
        String::new()
    };
    // cas-58aa (GH #2201): the recipient drain retires a task-scoped relay
    // once its task is terminal, but it can only read the task from the tag.
    let task_attr = task_id.filter(|id| !id.is_empty())
        .map(|id| format!(" task_id=\"{id}\"")).unwrap_or_default();
    let mut body = format!(
        "<worker-attention kind=\"{kind}\" worker=\"{worker}\"{task_attr} notification_id=\"{notification_id}\">\n{detail}{recovery}\n</worker-attention>"
    );
    // cas-207e: merges or assembly waiting on an actionable-idle supervisor
    // are a blocker, not routine: parked deliveries burn wall clock.
    if kind == "supervisor_stalled" {
        body = crate::prompt_revalidation::attach_blocker_envelope(&body, "ready work", task_id);
    } else if kind == "progress_stalled" {
        // cas-ddae: nothing has moved with work in flight; a blocker, not routine.
        body = crate::prompt_revalidation::attach_blocker_envelope(&body, "no factory progress", task_id);
    } else if kind == "pty_write_stalled" {
        body = crate::prompt_revalidation::attach_blocker_envelope(&body, "PTY write blocked", task_id);
    } else if kind == "worker_unavailable" && occurrence.starts_with(TURN_REFUSED_OCCURRENCE) {
        body = crate::prompt_revalidation::attach_blocker_envelope(&body, worker, task_id);
    }
    if supervisor.id == "operator" {
        body = match crate::supervisor_notices::operator_prompt(&body, kind) {
            Ok(body) => body,
            Err(_) => return (WorkerAttentionRelayOutcome::Pending, false, true, Some(supervisor.id.clone())),
        };
    }
    let source = format!("{}worker-attention:{notification_id}", cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX);
    if let Err(error) = prompt_queue.enqueue_idempotent(
        &source,
        &supervisor.name,
        &body,
        supervisor.session.as_deref(),
        Some(&format!("{kind}: {worker}")),
        Some(priority),
        &format!("worker-attention-outbox:{notification_id}"),
        Some(&cas_store::QueueOrigin::Daemon),
    ) {
        tracing::error!(worker = %worker, kind, notification_id, %error, "worker attention relay prompt enqueue failed");
        return (WorkerAttentionRelayOutcome::Pending, false, true, Some(supervisor.id.clone()));
    }
    delivery::wake_daemon_after_enqueue(cas_dir);
    if let Err(error) = supervisor_queue.mark_prompt_delivered(notification_id) {
        tracing::warn!(notification_id, %error, "worker attention relay prompt stamp failed; idempotent replay remains safe");
        return (WorkerAttentionRelayOutcome::Pending, true, true, Some(supervisor.id.clone()));
    }
    (WorkerAttentionRelayOutcome::Persisted { notification_id }, true, true, Some(supervisor.id.clone()))
}
