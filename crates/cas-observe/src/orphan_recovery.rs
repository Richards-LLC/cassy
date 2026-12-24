//! Parking a dead worker's tasks and telling its supervisor.

use std::path::Path;
use std::sync::Arc;

use cas_types::{Agent, AgentRole, AgentStatus, Event, EventEntityType, EventType, TaskStatus};
use chrono::Utc;

use crate::store::{
    AgentStore, NotificationPriority, TaskStore, open_event_store, open_prompt_queue_store,
    open_supervisor_queue_store, open_task_store,
};
use cas_store::{NotifyIdempotentResult, PromptQueueStore, SupervisorQueueStore};

/// Marker prefix on a `prompt_queue.source` whose row may wake an idle
/// supervisor pane (cas-f02b).
///
/// The delivery lane needs to tell "a worker sent the supervisor a message"
/// (inbox-only — see cas-dab2) from "the factory is stalled behind the
/// supervisor" (wake-eligible). Rather than have the daemon sniff prompt text,
/// the emitting side states the intent in the one field it already synthesizes.
pub const LIFECYCLE_WAKE_SOURCE_PREFIX: &str = "lifecycle-wake:";

/// Summary of a single recovery pass.
#[derive(Debug, Default, Clone)]
pub struct OrphanRecoverySummary {
    /// Tasks parked back to Open (unassigned and claimable again).
    pub recovered_task_ids: Vec<String>,
    /// Tasks preserved in AwaitingMerge with an unmerged pending delivery
    /// (for review/merge or `task action=request_changes`, never released to Open).
    pub preserved_delivery_task_ids: Vec<String>,
    pub held_task_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkOutcome {
    Unchanged,
    ParkedOpen,
    PreservedPendingDelivery,
}

/// Statuses that must NOT be auto-parked while work is already parked or done.
fn is_protected_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Closed
            | TaskStatus::Cancelled
            | TaskStatus::Open
            | TaskStatus::AwaitingMerge
            | TaskStatus::Blocked
    )
}

/// Whether a worker's end reaches the supervisor as a death alarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeathRelay {
    /// An unexpected death: one blocker-class `worker_died` relay (P2.6).
    Alarm,
    /// The supervisor asked for this stop (cas-b06f, spec-6194 P2.6). Tasks
    /// are still parked and released as GH #197 requires and the activity
    /// event is still recorded, but the supervisor hears about it once, in
    /// the shutdown receipt, not as one Critical alarm per worker.
    Requested,
    /// cas-26c8 (spec-6194 P2.6, ct2_p2_died_together_folds): an unexpected
    /// death whose relay the daemon holds until the death-correlation window
    /// closes. A lone death is then relayed with [`relay_worker_death`]; a
    /// group folds into one `workers_died_together` relay.
    Deferred,
}

/// cas-26c8: recover a worker whose death relay the caller defers. Returns
/// the recovery summary only when a death was actually recorded (not a live
/// successor or a still-running process), for a later
/// [`relay_worker_death`] or folded group relay.
pub fn recover_worker_deferring_relay(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
) -> Option<OrphanRecoverySummary> {
    let (summary, died) = recover_worker_inner(
        cas_root,
        agent_store,
        agent,
        held_task_ids,
        reason,
        exit,
        DeathRelay::Deferred,
    );
    (died && agent.role == AgentRole::Worker).then_some(summary)
}

pub fn recover_worker(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    relay: DeathRelay,
) -> OrphanRecoverySummary {
    recover_worker_inner(cas_root, agent_store, agent, held_task_ids, reason, exit, relay).0
}

/// [`recover_worker`], also saying whether a death was recorded.
fn recover_worker_inner(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    relay: DeathRelay,
) -> (OrphanRecoverySummary, bool) {
    let mut summary = OrphanRecoverySummary {
        held_task_ids: held_task_ids.to_vec(),
        ..Default::default()
    };

    let task_store = match open_task_store(cas_root) {
        Ok(s) => s,
        Err(_) => {
            emit_worker_died_signals_with_exit(
                cas_root, agent_store, agent, &summary, reason, exit, relay,
            );
            return (summary, true);
        }
    };

    // GH #924: this row may be a superseded registration of a worker that is
    // alive under a newer row with the same name. The worker did not vanish,
    // so nothing is parked and no death is reported; its leases move to the
    // live row.
    if let Some(live) = live_successor(agent_store, agent) {
        rehome_leases_to_live_successor(&task_store, agent_store, agent, &live, held_task_ids);
        return (summary, false);
    }

    let mut candidate_ids: Vec<String> = held_task_ids.to_vec();

    // Also pick up every non-terminal task still assigned to this worker.
    // Shutdown/crash paths can lose the lease before recovery runs; the death
    // relay must still enumerate that work rather than claim "none".
    if let Ok(tasks) = task_store.list(None) {
        for t in tasks {
            if !matches!(t.status, TaskStatus::Closed | TaskStatus::Cancelled)
                && cas_types::task_assignee_matches(t.assignee.as_deref(), &agent.id, &agent.name)
            {
                candidate_ids.push(t.id);
            }
        }
    }
    candidate_ids.sort();
    candidate_ids.dedup();
    summary.held_task_ids = candidate_ids.clone();

    // Heartbeat maintenance may already have revoked leases/marked the row
    // stale. The harness/PTY process is independent evidence of ownership;
    // never report it dead merely because timers lapsed under CPU starvation.
    if agent.role == AgentRole::Worker && cas_runtime::agent_liveness::agent_process_is_alive(agent) {
        keep_live_worker_leases(cas_root, &task_store, agent_store, agent, &candidate_ids);
        return (summary, false);
    }

    for task_id in &candidate_ids {
        let outcome = park_orphaned_task(cas_root, &task_store, task_id, agent, reason);
        // Derive recovered (Open) vs preserved (AwaitingMerge) from the actual
        // persisted task state so worker-death relays never contradict the store.
        let Ok(final_task) = task_store.get(task_id) else {
            continue;
        };
        if final_task.status == TaskStatus::AwaitingMerge {
            summary.preserved_delivery_task_ids.push(task_id.clone());
        } else if outcome == ParkOutcome::ParkedOpen
            && final_task.status == TaskStatus::Open
            && final_task.assignee.is_none()
        {
            summary.recovered_task_ids.push(task_id.clone());
        }
    }

    emit_worker_died_signals_with_exit(
        cas_root, agent_store, agent, &summary, reason, exit, relay,
    );
    (summary, true)
}

/// A different, heartbeating registry row for the same worker: same name
/// (case-insensitive) and role. A superseded row must never speak for it.
fn live_successor(agent_store: &dyn AgentStore, agent: &Agent) -> Option<Agent> {
    agent_store
        .list(None)
        .ok()?
        .into_iter()
        .filter(|candidate| {
            candidate.id != agent.id
                && candidate.role == agent.role
                && candidate.name.eq_ignore_ascii_case(&agent.name)
                && holder_is_alive(candidate, cas_runtime::agent_liveness::LIVE_SUCCESSOR_STALE_SECS)
        })
        .max_by_key(|candidate| (candidate.last_heartbeat, candidate.registered_at))
}

/// Move the dead row's task leases to the live row of the same worker, so the
/// task stays InProgress under its real holder (GH #924). Only non-terminal
/// tasks still assigned to that worker are claimed; a lease the live row
/// cannot take (someone else holds it) is left alone.
fn rehome_leases_to_live_successor(
    task_store: &Arc<dyn TaskStore>,
    agent_store: &dyn AgentStore,
    dead: &Agent,
    live: &Agent,
    task_ids: &[String],
) {
    for task_id in task_ids {
        let Ok(mut task) = task_store.get(task_id) else {
            continue;
        };
        if matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
            || !(cas_types::task_assignee_matches(task.assignee.as_deref(), &dead.id, &dead.name)
                || cas_types::task_assignee_matches(task.assignee.as_deref(), &live.id, &live.name))
        {
            continue;
        }
        if let Some(lease) = agent_store.get_lease(task_id).ok().flatten()
            && lease.agent_id == dead.id
        {
            let _ = agent_store.release_lease(task_id, &dead.id);
        }
        let claimed = agent_store.try_claim(
            task_id,
            &live.id,
            cas_runtime::agent_liveness::LIVE_SUCCESSOR_STALE_SECS,
            Some("lease moved from a superseded registry row to the live worker (GH #924)"),
        );
        if claimed.is_ok_and(|result| result.is_success()) {
            let ts = Utc::now().format("%Y-%m-%d %H:%M");
            let audit = format!(
                "[{ts}] lease kept: registry row {} of worker {} was superseded; the lease moved \
                 to its live row {} and the task stays {:?} (GH #924).",
                &dead.id[..8.min(dead.id.len())],
                live.name,
                &live.id[..8.min(live.id.len())],
                task.status,
            );
            task.notes = if task.notes.is_empty() {
                audit
            } else {
                format!("{}\n\n{}", task.notes, audit)
            };
            let _ = task_store.update(&task);
        }
    }
}

pub fn holder_is_alive(agent: &Agent, stale_threshold_secs: i64) -> bool {
    use cas_runtime::agent_liveness::{agent_process_is_alive, evaluate_supervision_liveness_with};
    let process_alive = agent.role == AgentRole::Worker && agent_process_is_alive(agent);
    evaluate_supervision_liveness_with(agent, process_alive, stale_threshold_secs).is_live()
}

/// Restore an expired/revoked lease only while its working task is still
/// assigned to this live holder. Never take another agent's lease, revive a
/// parked/terminal task, or reopen a blocker to restore ownership.
pub fn keep_live_worker_leases(
    cas_root: &Path,
    tasks: &Arc<dyn TaskStore>,
    agents: &dyn AgentStore,
    agent: &Agent,
    task_ids: &[String],
) {
    if agent.role == AgentRole::Worker && agent.status == AgentStatus::Stale {
        let _ = agents.revive(&agent.id);
    }
    let duration = crate::config::Config::load(cas_root)
        .map(|config| i64::from(config.lease().default_duration_mins.max(1)) * 60)
        .unwrap_or(30 * 60);
    for id in task_ids {
        let Ok(task) = tasks.get(id) else {
            continue;
        };
        if !matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
            || !cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
        {
            continue;
        }
        let lease = match agents.get_lease(id) {
            Ok(lease) => lease,
            Err(_) => continue,
        };
        if let Some(lease) = lease {
            if lease.agent_id != agent.id {
                continue;
            }
            if agents.renew_lease(id, &agent.id, duration).is_ok() {
                continue;
            }
        }
        // try_claim is atomic and refuses a competing valid lease which
        // appeared after the read above. A missed renewal never parks work.
        let _ = agents.try_claim(
            id,
            &agent.id,
            duration,
            Some("live worker ownership preserved after lease expiry (GH #1065)"),
        );
    }
}

/// Parks an orphaned working task: tasks with a verified unmerged pending
/// delivery (anchored or start-only open PR, from InProgress or Blocked) move
/// to AwaitingMerge with the single verified branch+tip recorded via
/// `record_park`; ordinary Blocked tasks stay Blocked; ordinary InProgress
/// tasks park back to Open.
fn park_orphaned_task(
    cas_root: &Path,
    task_store: &Arc<dyn TaskStore>,
    task_id: &str,
    agent: &Agent,
    reason: &str,
) -> ParkOutcome {
    let mut task = match task_store.get(task_id) {
        Ok(t) => t,
        Err(_) => return ParkOutcome::Unchanged,
    };
    if is_protected_status(task.status) && task.status != TaskStatus::Blocked {
        return ParkOutcome::Unchanged;
    }
    // A held-task snapshot can outlive its old binding. Never clear another
    // worker's assignment or QA claim while recovering this death incident.
    if task.assignee.is_some()
        && !cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
    {
        return ParkOutcome::Unchanged;
    }
    let pending_delivery = cas_delivery::pending_delivery::pending_delivery(
        cas_root,
        task_store.as_ref(),
        &task,
    )
    .map(|delivery| (delivery.branch.to_string(), delivery.tip));
    if task.status == TaskStatus::Blocked && pending_delivery.is_none() {
        return ParkOutcome::Unchanged;
    }
    if let Err(error) = cas_store::release_qa_claim_for_reviewer(cas_root, task_id, &agent.name) {
        tracing::error!(task_id, worker = %agent.name, %error,
            "cas-3172: QA claim release failed; retaining orphaned task binding for retry");
        return ParkOutcome::Unchanged;
    }

    let prior_status = task.status;
    let prior_assignee = task.assignee.clone();
    let now = Utc::now();
    let ts = now.format("%Y-%m-%d %H:%M");
    let (outcome, clear_blocked_hold, audit) = match pending_delivery {
        Some((branch, tip)) => {
            // cas-5bb2: a worker stopping mid-repair while an unmerged delivery
            // is still pending must not drop the task to Open, where
            // spawn_workers refuses and request_changes rejects Open. Park it
            // at AwaitingMerge with its verified branch+tip recorded via
            // record_park (preserving existing anchors and ordinary verification
            // gates).
            task.status = TaskStatus::AwaitingMerge;
            let delivery = cas_delivery::pending_delivery::PendingDelivery {
                branch: &branch,
                tip,
            };
            delivery.record_on(&mut task);
            let audit = format!(
                "[{ts}] ⚠ orphan recovery: worker stopped mid-task while unmerged delivery `{branch}` \
                 remained pending — parked {prior_status:?}→AwaitingMerge \
                 (assignee preserved: {}, worker: {} / {}, reason: {reason}). \
                 Review or merge the pending delivery, or decline it with `task action=request_changes` \
                 before spawning or reassigning a worker.",
                prior_assignee.as_deref().unwrap_or("<none>"),
                agent.name,
                &agent.id[..8.min(agent.id.len())],
            );
            (
                ParkOutcome::PreservedPendingDelivery,
                prior_status == TaskStatus::Blocked,
                audit,
            )
        }
        None => {
            task.status = TaskStatus::Open;
            task.assignee = None;
            let audit = format!(
                "[{ts}] ⚠ orphan recovery: worker vanished mid-task — parked {prior_status:?}→Open \
                 (prior assignee: {}, worker: {} / {}, reason: {reason}). \
                 Use `task action=reset` only if still stuck; task is now claimable.",
                prior_assignee.as_deref().unwrap_or("<none>"),
                agent.name,
                &agent.id[..8.min(agent.id.len())],
            );
            (ParkOutcome::ParkedOpen, false, audit)
        }
    };
    task.notes = if task.notes.is_empty() {
        audit
    } else {
        format!("{}\n\n{}", task.notes, audit)
    };
    task.updated_at = now;
    if task_store.update(&task).is_err() {
        return ParkOutcome::Unchanged;
    }
    if clear_blocked_hold {
        let _ = task_store.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": null}));
    }
    outcome
}

// gate[W-19 watchdog]: Heartbeat-stale worker reap (worker_died)
fn emit_worker_died_signals_with_exit(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    relay: DeathRelay,
) {
    // The maintenance callers operate on the generic agent registry.  A
    // supervisor row expiring after a restart is not a worker death and must
    // never create a self-directed critical relay (GH #678).
    if agent.role != AgentRole::Worker {
        return;
    }

    let held = summary.held_task_ids.join(",");
    let recovered = summary.recovered_task_ids.join(",");
    let preserved = summary.preserved_delivery_task_ids.join(",");
    let payload = worker_died_payload(agent, summary, reason, exit);

    // Activity feed event.
    if let Ok(event_store) = open_event_store(cas_root) {
        let summary_text = if summary.held_task_ids.is_empty() {
            format!("Worker {} died ({reason}); no held tasks", agent.name)
        } else if summary.preserved_delivery_task_ids.is_empty() {
            format!(
                "Worker {} died mid-task ({reason}); held=[{held}]; recovered=[{recovered}]",
                agent.name
            )
        } else {
            format!(
                "Worker {} died mid-task ({reason}); held=[{held}]; recovered=[{recovered}]; preserved_deliveries=[{preserved}]",
                agent.name
            )
        };
        let event = Event::new(
            EventType::WorkerDied,
            EventEntityType::Agent,
            agent.id.clone(),
            summary_text,
        )
        .with_metadata(payload.clone())
        .with_session(agent.id.clone());
        let _ = event_store.record(&event);
    }

    // cas-b06f: a requested stop is reported once, by the shutdown receipt.
    if relay == DeathRelay::Requested {
        return;
    }
    // cas-26c8: a deferred death writes its durable rows now, so a daemon
    // restart inside the correlation window cannot lose it, and holds only
    // the prompt until the window closes.
    relay_worker_death_payload(
        cas_root,
        agent_store,
        agent,
        summary,
        reason,
        exit,
        &payload,
        relay == DeathRelay::Deferred,
    );
}

/// The supervisors (or, with none live, the parent) a worker's death
/// notifies.
fn death_recipients(agent_store: &dyn AgentStore, agent: &Agent) -> Vec<String> {
    let mut recipients: Vec<String> = agent_store
        .list(None)
        .map(|agents| {
            agents
                .into_iter()
                .filter(|a| {
                    matches!(a.role, AgentRole::Supervisor | AgentRole::Director)
                        && matches!(a.status, AgentStatus::Active | AgentStatus::Idle)
                        && a.visible_to_factory_session(agent.factory_session.as_deref())
                })
                .map(|a| a.id)
                .collect()
        })
        .unwrap_or_default();
    // If no live supervisor rows, still notify parent_id when set.
    if recipients.is_empty() {
        if let Some(parent) = agent.parent_id.clone() {
            recipients.push(parent);
        }
    }
    recipients
}

#[allow(clippy::too_many_arguments)]
pub fn relay_worker_death_payload(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    payload: &serde_json::Value,
    hold_prompt: bool,
) {
    // Supervisor queue — critical priority.
    if let Ok(queue) = open_supervisor_queue_store(cas_root) {
        let payload_str = payload.to_string();
        let prompt_queue = open_prompt_queue_store(cas_root).ok();
        let incident = death_incident_key(agent);
        for recipient in &death_recipients(agent_store, agent) {
            let Some((notification_id, prompt_delivered)) =
                record_worker_died_notice(queue.as_ref(), recipient, agent, &incident, &payload_str)
            else {
                continue;
            };
            if prompt_delivered || hold_prompt {
                continue;
            }
            inject_worker_died_prompt(
                queue.as_ref(),
                prompt_queue.as_deref(),
                recipient,
                notification_id,
                agent,
                summary,
                reason,
                &incident,
                exit,
            );
        }
    }
}

/// cas-26c8 review H1: the ids of this factory session's live supervisors.
pub fn live_session_supervisors(agent_store: &dyn AgentStore, factory_session: &str) -> Vec<String> {
    agent_store
        .list(None)
        .map(|agents| {
            agents
                .into_iter()
                .filter(|a| {
                    matches!(a.role, AgentRole::Supervisor | AgentRole::Director)
                        && matches!(a.status, AgentStatus::Active | AgentStatus::Idle)
                        && a.factory_session.as_deref() == Some(factory_session)
                })
                .map(|a| a.id)
                .collect()
        })
        .unwrap_or_default()
}

/// cas-26c8: a death's durable `worker_died` row whose prompt was never
/// injected, because the daemon that held it for the correlation window
/// stopped or restarted, or because an injection failed.
#[derive(Debug, Clone)]
pub struct UnstampedWorkerDeath {
    pub supervisor: String,
    pub notification_id: i64,
    pub incident: String,
    pub payload: serde_json::Value,
}

/// cas-26c8 (relay read job): this factory session's unstamped `worker_died`
/// rows recent enough to matter. Review H1: only the session's live
/// supervisors and rows recorded for this session are read, so factories
/// sharing one cas.db never see each other's held deaths, and the cost is
/// bounded by the live supervisors.
pub fn list_unstamped_worker_deaths(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    factory_session: &str,
    now: chrono::DateTime<chrono::Utc>,
    max_age: chrono::Duration,
) -> Vec<UnstampedWorkerDeath> {
    let Ok(queue) = open_supervisor_queue_store(cas_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for supervisor in live_session_supervisors(agent_store, factory_session) {
        // cas-ff42: windowed, so rows the sweep gave up on never crowd recent
        // ones out of the limit.
        let Ok(rows) = queue.list_pending_prompt_outbox_between(
            &supervisor,
            "worker_died",
            now - max_age,
            now + chrono::Duration::seconds(1),
            20,
        ) else {
            continue;
        };
        for row in rows {
            let Some(incident) = row
                .transition_key
                .as_deref()
                .and_then(|key| key.strip_suffix(&format!(":{supervisor}")))
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&row.payload) else {
                continue;
            };
            if payload.get("factory_session").and_then(serde_json::Value::as_str)
                != Some(factory_session)
            {
                continue;
            }
            found.push(UnstampedWorkerDeath {
                supervisor: supervisor.clone(),
                notification_id: row.id,
                incident,
                payload,
            });
        }
    }
    found
}

pub fn worker_died_payload(
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
) -> serde_json::Value {
    serde_json::json!({
        "worker_id": agent.id,
        "worker_name": agent.name,
        "held_tasks": summary.held_task_ids,
        "recovered_tasks": summary.recovered_task_ids,
        "preserved_delivery_tasks": summary.preserved_delivery_task_ids,
        "reason": reason,
        "last_heartbeat": agent.last_heartbeat.to_rfc3339(),
        "factory_session": agent.factory_session,
        // cas-2ffe (GH #915): why the harness process ended, when observed.
        "exit_code": exit.and_then(|exit| exit.exit_code),
        "exit_signal": exit.and_then(|exit| exit.exit_signal.clone()),
        "exit_tail": exit.and_then(|exit| exit.output_tail.clone()),
    })
}

/// Identity of ONE death of ONE agent (cas-3dcb, GH #168).
///
/// `last_heartbeat` is the discriminator, and it is the right one: `mark_stale`
/// deliberately does not touch it, so every re-detection of the same corpse —
/// by daemon maintenance, `agent_cleanup`, or expired-lease recovery — computes
/// the same key and collapses onto the same notice. Only a genuine revive →
/// heartbeat → die-again cycle moves the heartbeat and earns a second notice.
/// This is what makes the reported 1,452-notices-for-one-agent class impossible
/// rather than merely unlikely.
pub fn death_incident_key(agent: &Agent) -> String {
    format!(
        "worker_died:{}:{}",
        agent.id,
        agent.last_heartbeat.timestamp_millis()
    )
}

/// Durable notice + prompt-path injection for one recipient (cas-3dcb).
///
/// Mirrors the cas-ecff task-lifecycle outbox exactly:
///   1. `notify_idempotent` under the death-incident key (durable, deduped)
///   2. if the prompt was not already handed off, `enqueue_idempotent` into
///      `prompt_queue` under the notification's own key
///   3. stamp `prompt_delivered_at`
///
/// Every step is replay-safe, so a crash between 2 and 3 costs at most a
/// repeated no-op enqueue — never a second prompt row.
#[allow(clippy::too_many_arguments)]
/// The durable `worker_died` row for one recipient: its id and whether its
/// prompt was already injected.
fn record_worker_died_notice(
    queue: &dyn SupervisorQueueStore,
    recipient: &str,
    agent: &Agent,
    incident: &str,
    payload_str: &str,
) -> Option<(i64, bool)> {
    let transition_key = format!("{incident}:{recipient}");
    match queue.notify_idempotent(
        recipient,
        "worker_died",
        payload_str,
        NotificationPriority::Critical,
        &transition_key,
    ) {
        Ok(NotifyIdempotentResult::Created(id)) => Some((id, false)),
        Ok(NotifyIdempotentResult::AlreadyExists {
            id,
            prompt_delivered,
        }) => Some((id, prompt_delivered)),
        Err(error) => {
            tracing::error!(
                target: "cas::coordination",
                stage = "worker_died_durable_enqueue_failed",
                worker = %agent.name,
                recipient = %recipient,
                %error,
                "cas-3dcb: could not record a worker death for the supervisor"
            );
            None
        }
    }
}

/// Inject the supervisor prompt for a recorded `worker_died` row and stamp it.
#[allow(clippy::too_many_arguments)]
pub fn inject_worker_died_prompt(
    queue: &dyn SupervisorQueueStore,
    prompt_queue: Option<&dyn PromptQueueStore>,
    recipient: &str,
    notification_id: i64,
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
    incident: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
) {
    let Some(prompt_queue) = prompt_queue else {
        tracing::error!(
            target: "cas::coordination",
            stage = "worker_died_prompt_queue_unavailable",
            worker = %agent.name,
            recipient = %recipient,
            notification_id,
            "cas-3dcb: worker death recorded but prompt_queue is unavailable; the durable row \
             is left unstamped so a later pass retries injection"
        );
        return;
    };

    let body = crate::prompt_revalidation::format_worker_died_relay_with_deliveries(
        &agent.id,
        &agent.name,
        incident,
        reason,
        &summary.held_task_ids,
        &summary.recovered_task_ids,
        &summary.preserved_delivery_task_ids,
        notification_id,
        exit,
    );
    // `lifecycle-wake:` is what makes the daemon corroborate, wake an idle
    // supervisor pane, bound re-nudges, and surface the row in
    // `list_undelivered_lifecycle_relays` if it never lands. The dead worker's
    // own name must NOT be the source: `is_dead_worker_source` drops those.
    let source = format!(
        "{}worker-died:{notification_id}",
        LIFECYCLE_WAKE_SOURCE_PREFIX
    );
    let display = format!("worker died: {}", agent.name);

    if let Err(error) = prompt_queue.enqueue_idempotent(
        &source,
        "supervisor",
        &body,
        agent.factory_session.as_deref(),
        Some(&display),
        Some(NotificationPriority::Critical),
        &format!("worker-died-outbox:{notification_id}"),
        Some(&cas_store::QueueOrigin::Daemon),
    ) {
        tracing::error!(
            target: "cas::coordination",
            stage = "worker_died_prompt_enqueue_failed",
            worker = %agent.name,
            recipient = %recipient,
            notification_id,
            %error,
            "cas-3dcb: worker death recorded but could not be injected into the supervisor's \
             session; durable row left unstamped for retry"
        );
        return;
    }

    if let Err(error) = queue.mark_prompt_delivered(notification_id) {
        // The enqueue is idempotent under its dedupe key, so an unstamped row
        // costs a repeated no-op on the next pass, not a duplicate prompt.
        tracing::warn!(
            target: "cas::coordination",
            stage = "worker_died_stamp_failed",
            notification_id,
            %error,
            "cas-3dcb: failed to stamp prompt_delivered_at for a worker-death notice"
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn emit_worker_died_signals(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
) {
    emit_worker_died_signals_with_exit(
        cas_root,
        agent_store,
        agent,
        summary,
        reason,
        None,
        DeathRelay::Alarm,
    );
}

#[cfg(test)]
mod tests;
