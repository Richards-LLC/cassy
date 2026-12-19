use crate::store::open_prompt_queue_store;
use crate::factory::daemon::{FactoryDaemon, hooks};
use std::sync::Arc;
use std::time::Duration;

/// Stale expiry self-heals on the next 2-second tick, so never spend the
/// shared store's 5-second busy timeout (plus blocking retries) on this path.
const REMINDER_EXPIRY_BUSY_BUDGET: Duration = Duration::from_millis(100);

/// Pending `ci_completed` reminders this factory session may fire. Runs on
/// the GitHub watcher's blocking task, not the daemon loop.
pub(in super::super) fn ci_completed_candidates(
    cas_dir: &std::path::Path,
    session_name: &str,
) -> Vec<(cas_store::Reminder, super::super::ci_watch::CiCompleted)> {
    let event = super::super::ci_watch::EXTERNAL_CI_COMPLETED_EVENT;
    let store = crate::store::open_reminder_store(cas_dir).ok();
    let tasks = crate::store::open_task_store_local(cas_dir).ok();
    let reminders = store
        .as_ref()
        .and_then(|store| store.get_event_reminders(event).ok())
        .unwrap_or_default();
    reminders
        .into_iter()
        .filter(|r| {
            reminder_matches_factory_session(r.session_id.as_deref(), r.cross_session, session_name)
        })
        .filter(|r| {
            let replaced = tasks.as_deref().is_some_and(|tasks| crate::factory_delivery_wake::replaced(tasks, r));
            if replaced && let Some(store) = &store {
                let _ = store.cancel(r.id, &r.owner_id);
            }
            !replaced
        })
        .filter_map(|r| {
            let condition = super::super::ci_watch::parse_ci_completed(r.trigger_filter.as_ref()?).ok()?;
            Some((r, condition))
        })
        // cas-be96: a selector this repository does not define never matches
        // a run; probing it would poll GitHub every tick forever.
        .filter(|(_, condition)| condition.workflow.as_deref().is_none_or(|workflow| {
            super::super::ci_watch::local_workflow_defined(cas_dir.parent().unwrap_or(cas_dir), workflow)
        }))
        .collect()
}

/// Fire a reminder by delivering it to both the notification queue
/// (for web UI / structured data) and the prompt queue (for PTY injection).
///
/// `agent_id_to_name` maps agents in this factory to pane names. A target
/// missing from that map must be resolved before the reminder is marked fired.
///
/// `triggering_event` is the event or external condition that caused this
/// reminder to fire. Its context is included in the durable payload and
/// delivered prompt so the recipient knows what happened.
#[derive(Clone)]
pub struct ReminderTriggerContext {
    pub(super) event_type: String,
    pub(super) data: serde_json::Value,
    pub(super) description: String,
}

impl ReminderTriggerContext {
    pub(super) fn director(event: &crate::factory::director::DirectorEvent) -> Self {
        Self {
            event_type: event.event_type().to_string(),
            data: event.to_json(),
            description: event.description(),
        }
    }

    /// The persisted shape `fire_reminder` writes to `fired_event`.
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "event_type": self.event_type,
            "data": self.data,
            "description": self.description,
        })
    }

    /// The event a suspended reminder caught during its worker's hold.
    fn caught_during_hold(event: &serde_json::Value) -> Option<Self> {
        Some(Self {
            event_type: event.get("event_type")?.as_str()?.to_string(),
            data: event.get("data").cloned().unwrap_or(serde_json::Value::Null),
            description: format!(
                "{} (while you were held)",
                event.get("description")?.as_str()?
            ),
        })
    }

    pub fn ci(wake: &super::super::ci_watch::CiWake) -> Self {
        Self {
            event_type: super::super::ci_watch::EXTERNAL_CI_COMPLETED_EVENT.to_string(),
            data: wake.to_json(),
            description: wake.description(),
        }
    }

    pub fn external(
        condition: &super::super::ci_watch::ExternalWakeCondition,
        observation: &super::super::ci_watch::ExternalWakeObservation,
    ) -> Self {
        let mut data = condition.to_json();
        let mut description = condition.description_with_observation(observation);
        if let Some(sha) = &observation.landed_sha {
            data["landed_sha"] = sha.clone().into();
            description.push_str(&format!("; delivery landed at {sha}"));
        }
        Self {
            event_type: condition.event_type().to_string(),
            data,
            description,
        }
    }
}

/// Choose a recipient from this project's agent store before consuming a
/// cross-session reminder. The director snapshot contains only this factory's
/// live agents; its missing target must never become an arbitrary pane.
fn resolve_reminder_delivery_target(
    reminder: &cas_store::Reminder,
    supervisor_name: &str,
    agent_id_to_name: &std::collections::HashMap<String, String>,
    cas_dir: &std::path::Path,
) -> Option<String> {
    if let Some(name) = agent_id_to_name.get(&reminder.target_id) {
        return Some(name.clone());
    }
    // Cross-session rows can outlive their original daemon. A replacement
    // factory may take over only a supervisor target that shut down in the
    // factory that created the reminder. A retired worker is not a delegation
    // to its supervisor: leave that row pending for its actual target. Unknown,
    // stale, or still-active agents also leave the row pending.
    let agent = crate::store::open_agent_store(cas_dir)
        .ok()?
        .get(&reminder.target_id)
        .ok()?;
    if reminder.session_id.is_some()
        && agent.factory_session.as_deref() != reminder.session_id.as_deref()
    {
        return None;
    }
    (agent.role == cas_types::AgentRole::Supervisor
        && agent.status == cas_types::AgentStatus::Shutdown)
        .then(|| supervisor_name.to_string())
}

/// What one reminder pass needs, captured on the loop (cas-223f).
#[derive(Clone)]
pub(super) struct ReminderScanInput {
    pub(super) cas_dir: std::path::PathBuf,
    pub(super) session_name: String,
    pub(super) supervisor_name: String,
    pub(super) agent_id_to_name: std::collections::HashMap<String, String>,
    pub(super) events: Vec<crate::factory::director::DirectorEvent>,
    pub(super) external_ready: Vec<(cas_store::Reminder, ReminderTriggerContext)>,
    pub(super) ci_wakes: Vec<super::super::ci_watch::CiWake>,
}

/// Reconcile each pending row independently: an orphan or a failed notice
/// must not prevent another reminder from firing or reaching its deadline.
fn reconcile_task_reminders(scan: &ReminderScanInput) -> Result<(), crate::error::CasError> {
    let reminders = crate::store::open_reminder_store(&scan.cas_dir)?;
    let mut pending = reminders.list_all_pending()?;
    pending.extend(reminders.list_suspended(None)?);
    if pending.is_empty() { return Ok(()) }
    let tasks = crate::store::open_task_store_local(&scan.cas_dir)?;
    for reminder in pending {
        if let Err(error) = reconcile_task_reminder(scan, &reminder, &reminders, tasks.as_ref()) {
            tracing::warn!(reminder_id = reminder.id, %error,
                "reminder reconciliation failed; retrying this reminder next pass");
        }
    }
    Ok(())
}

fn task_reminder_notice(
    scan: &ReminderScanInput,
    reminder: &cas_store::Reminder,
    kind: &str,
    detail: &str,
) -> Result<(), crate::error::CasError> {
    let agents = crate::store::open_agent_store(&scan.cas_dir)?.list(None)?;
    let recipient = agents.iter().find(|agent| agent.id == reminder.owner_id && agent.is_alive())
        .map(crate::supervisor_notices::Recipient::agent)
        .unwrap_or_else(|| crate::supervisor_notices::resolve(
            &agents, Some(&reminder.owner_id), reminder.session_id.as_deref()));
    crate::supervisor_notices::enqueue(&scan.cas_dir, &recipient, kind, detail, &reminder.id.to_string())
}

pub(super) fn cancel_task_reminder(
    reminders: &dyn cas_store::ReminderStore,
    reminder: &cas_store::Reminder,
) -> cas_store::Result<()> {
    match reminders.cancel(reminder.id, &reminder.owner_id) {
        // Another daemon may have fired/cancelled the row since the snapshot.
        Err(cas_store::StoreError::NotFound(_)) => Ok(()),
        result => result,
    }
}

fn reconcile_task_reminder(
    scan: &ReminderScanInput,
    reminder: &cas_store::Reminder,
    reminders: &Arc<dyn cas_store::ReminderStore>,
    tasks: &dyn cas_store::TaskStore,
) -> Result<(), crate::error::CasError> {
    // A retired worker cannot delegate its wait to the supervisor, including
    // cross-session waits. Reconcile before expiry or any event delivery.
    let agents = crate::store::open_agent_store(&scan.cas_dir)?;
    let owner = agents.get(&reminder.owner_id).ok();
    let target_shutdown = reminder.target_id != reminder.owner_id
        && agents.get(&reminder.target_id).is_ok_and(|target| {
            target.role == cas_types::AgentRole::Worker && target.status == cas_types::AgentStatus::Shutdown
        });
    let worker_owned = owner.as_ref().is_some_and(|owner| owner.role == cas_types::AgentRole::Worker);
    if target_shutdown || (worker_owned && owner.as_ref().is_some_and(|owner| owner.status == cas_types::AgentStatus::Shutdown)) {
        cancel_task_reminder(reminders.as_ref(), reminder)?;
        return Ok(());
    }
    let retired_supervisor = owner.as_ref().is_some_and(|owner|
        owner.role == cas_types::AgentRole::Supervisor && owner.status == cas_types::AgentStatus::Shutdown);
    if (worker_owned || retired_supervisor) && let Some(id) = reminder.task_id.as_deref() {
        match tasks.get(id) {
            Ok(task) if task.is_terminal() => {
                cancel_task_reminder(reminders.as_ref(), reminder)?;
                return Ok(());
            }
            Ok(_) | Err(cas_store::StoreError::TaskNotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let event = reminder.trigger_event.as_deref();
    let filtered_task = matches!(event, Some("task_completed" | "task_blocked"))
        .then(|| reminder.trigger_filter.as_ref().and_then(|filter| filter.get("task_id"))
            .and_then(serde_json::Value::as_str))
        .flatten().map(str::trim).filter(|id| !id.is_empty());
    let task_id = filtered_task.or(reminder.task_id.as_deref());
    let task = match task_id.map(|id| tasks.get(id)) {
        Some(Ok(task)) => Some(task),
        Some(Err(cas_store::StoreError::TaskNotFound(_))) | None => None,
        Some(Err(error)) => return Err(error.into()),
    };
    if reminder.status == cas_store::ReminderStatus::Suspended { return Ok(()); }
    if let Some(task) = task.as_ref().filter(|_| filtered_task.is_some()) {
        if reminder_matches_factory_session(reminder.session_id.as_deref(), reminder.cross_session, &scan.session_name) {
            let worker = task.assignee.as_deref().unwrap_or("remote");
            let worker = scan.agent_id_to_name.get(worker).map(String::as_str).unwrap_or(worker).to_string();
            let edge = match (event, task.status) {
                (Some("task_completed"), cas_types::TaskStatus::Closed) => Some(crate::factory::director::DirectorEvent::TaskCompleted {
                    task_id: task.id.clone(), task_title: task.title.clone(), worker,
                }),
                (Some("task_blocked"), cas_types::TaskStatus::Blocked) => Some(crate::factory::director::DirectorEvent::TaskBlocked {
                    task_id: task.id.clone(), task_title: task.title.clone(), worker,
                }),
                _ => None,
            };
            if let Some(edge) = edge.filter(|edge| matches_event_filter(reminder, edge)) {
                fire_reminder(reminder, reminders,
                    &Some(crate::store::open_supervisor_queue_store(&scan.cas_dir)?),
                    &Some(crate::store::open_prompt_queue_store(&scan.cas_dir)?),
                    &scan.session_name, &scan.supervisor_name, &scan.agent_id_to_name,
                    Some(&ReminderTriggerContext::director(&edge)), &scan.cas_dir);
                return Ok(());
            }
            if task.is_terminal() {
                if task.status == cas_types::TaskStatus::Cancelled {
                    task_reminder_notice(scan, reminder, "reminder_cancelled",
                        &format!("Reminder #{} ended because task {} was cancelled. Inspect the task before continuing. {}",
                            reminder.id, task.id, reminder.message))?;
                }
                cancel_task_reminder(reminders.as_ref(), reminder)?;
                return Ok(());
            }
        }
    }
    let ttl_start = reminder.trigger_at.filter(|_| reminder.trigger_type == cas_store::ReminderTriggerType::Time)
        .unwrap_or(reminder.created_at);
    if reminder.ttl_secs > 0
        && chrono::Utc::now().signed_duration_since(ttl_start).num_seconds() > reminder.ttl_secs
    {
        // Keep contention bounded; a failed notification retains only this row.
        let _expiry_budget = cas_store::wait_budget::bound_waits_for(REMINDER_EXPIRY_BUSY_BUDGET);
        if let Some(task_id) = task_id.filter(|_| task.as_ref().is_none_or(|task| !task.is_terminal())) {
            task_reminder_notice(scan, reminder, "reminder_expiring",
                &format!("Reminder #{} reached its {}s deadline while task {} is still unfinished. This wait will expire; inspect the task and re-arm it if needed. {}",
                    reminder.id, reminder.ttl_secs, task_id, reminder.message))?;
        }
        reminders.expire(reminder.id)?;
    }
    Ok(())
}

/// One reminder pass (`ReminderScan`): expire stale reminders, fire due time
/// reminders, the external and CI conditions observed true, and event
/// reminders matching the tick's director events. Store reads and writes, so
/// it runs as a job on the write lane, never on the loop.
pub(super) fn run_reminder_scan(scan: ReminderScanInput) {
    if let Err(error) = reconcile_task_reminders(&scan) {
        tracing::warn!(%error, "could not read pending reminders for reconciliation; retrying next pass");
    }
    use crate::store::{
        open_prompt_queue_store, open_reminder_store, open_supervisor_queue_store,
    };
    let ReminderScanInput {
        cas_dir,
        session_name,
        supervisor_name,
        agent_id_to_name,
        events,
        external_ready,
        ci_wakes,
    } = scan;

    if let Err(error) = crate::factory_capacity_wait::reconcile(
        &cas_dir, Some(&session_name), chrono::Utc::now())
    { tracing::warn!(%error, "capacity wait reconciliation failed; retrying next reminder scan"); }
    if let Err(error) = crate::factory_worker_runs::reconcile(
        &cas_dir, Some(&session_name), chrono::Utc::now())
    { tracing::warn!(%error, "detached worker completion reconciliation failed; retrying next reminder scan"); }

    let reminder_store = match open_reminder_store(&cas_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!("Failed to open reminder store: {}", e);
            return;
        }
    };

    // Check time-based reminders
    let due_reminders = match reminder_store.get_due_time_reminders() {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("Failed to get due reminders: {}", e);
            Vec::new()
        }
    };

    let split_ready: Vec<_> = reminder_store.get_event_reminders("epic_split_decided")
        .unwrap_or_default().into_iter().filter_map(|reminder| {
            let id = reminder.trigger_filter.as_ref()?.get("split_id")?.as_str()?;
            let split = cas_store::get_epic_split(&cas_dir, id).ok()??;
            let data = crate::cloud::epic_split::decision_data(&split)?;
            if !matches_json_filter(reminder.trigger_filter.as_ref(), &data) { return None }
            let context = ReminderTriggerContext {
                event_type: "epic_split_decided".into(),
                description: format!("Epic split {}: {} (decider {})", split.id, split.state.as_str(),
                    split.decided_by.as_deref().unwrap_or("unknown")),
                data,
            };
            Some((reminder, context))
        }).collect();
    let any_due = !due_reminders.is_empty()
        || !split_ready.is_empty()
        || !events.is_empty()
        || !external_ready.is_empty()
        || !ci_wakes.is_empty();
    let supervisor_queue = any_due
        .then(|| open_supervisor_queue_store(&cas_dir).ok())
        .flatten();

    // Open prompt queue for PTY injection of fired reminders
    let prompt_queue = any_due
        .then(|| open_prompt_queue_store(&cas_dir).ok())
        .flatten();

    for reminder in &due_reminders {
        if !reminder_matches_factory_session(
            reminder.session_id.as_deref(),
            reminder.cross_session,
            &session_name,
        ) {
            continue;
        }
        // cas-73b89: a reminder whose event arrived during a worker hold is
        // re-armed as due now and still carries that event.
        let caught = reminder.fired_event.as_ref().and_then(ReminderTriggerContext::caught_during_hold);
        fire_reminder(
            reminder,
            &reminder_store,
            &supervisor_queue,
            &prompt_queue,
            &session_name,
            &supervisor_name,
            &agent_id_to_name,
            caught.as_ref(),
            &cas_dir,
        );
    }

    for (reminder, context) in &external_ready {
        if let Err(error) = crate::qa_post_release::start_from_reminder(&cas_dir,reminder) {
            if !crate::qa_post_release::lock_contention(&error) {
                tracing::warn!(%error,"post-release fallback start failed; reminder remains pending");
            }
            continue;
        }
        if let Err(error) = hooks().promotion_from_reminder(&cas_dir, reminder) {
            tracing::warn!(%error, "pending promotion closeout did not start; reminder remains pending");
            continue;
        }
        fire_reminder(
            reminder,
            &reminder_store,
            &supervisor_queue,
            &prompt_queue,
            &session_name,
            &supervisor_name,
            &agent_id_to_name,
            Some(context),
            &cas_dir,
        );
    }

    for wake in &ci_wakes {
        fire_reminder(
            &wake.reminder,
            &reminder_store,
            &supervisor_queue,
            &prompt_queue,
            &session_name,
            &supervisor_name,
            &agent_id_to_name,
            Some(&ReminderTriggerContext::ci(wake)),
            &cas_dir,
        );
    }

    for (reminder, context) in &split_ready {
        if reminder_matches_factory_session(reminder.session_id.as_deref(), reminder.cross_session, &session_name) {
            fire_reminder(reminder, &reminder_store, &supervisor_queue, &prompt_queue,
                &session_name, &supervisor_name, &agent_id_to_name, Some(context), &cas_dir);
        }
    }

    // Check event-based reminders against detected events
    for event in &events {
        let event_type = event.event_type();
        // cas-73b89: a held worker's reminder does not fire, but keeps the
        // first matching event so release can deliver it at once. A store
        // error here would lose that wake, so it is logged (cas-c5ab).
        let suspended = reminder_store
            .get_suspended_event_reminders(event_type)
            .unwrap_or_else(|error| {
                tracing::warn!(event_type, %error, "failed to read held workers' reminders; this event will not reach them");
                Vec::new()
            });
        for reminder in suspended {
            if reminder_matches_factory_session(
                reminder.session_id.as_deref(),
                reminder.cross_session,
                &session_name,
            ) && matches_event_filter(&reminder, event)
                && let Err(error) = reminder_store
                    .catch_suspended_event(reminder.id, &ReminderTriggerContext::director(event).to_json())
            {
                tracing::warn!(reminder_id = reminder.id, event_type, %error, "failed to record an event for a held worker's reminder; release will not deliver it");
            }
        }
        let candidates = match reminder_store.get_event_reminders(event_type) {
            Ok(r) => r,
            Err(_) => continue,
        };

        for reminder in &candidates {
            // cas-fcd4: only fire reminds registered in this factory session
            // (shared cas.db otherwise cross-fires concurrent sessions).
            if !reminder_matches_factory_session(
                reminder.session_id.as_deref(),
                reminder.cross_session,
                &session_name,
            ) {
                continue;
            }
            if matches_event_filter(reminder, event) {
                let context = ReminderTriggerContext::director(event);
                fire_reminder(
                    reminder,
                    &reminder_store,
                    &supervisor_queue,
                    &prompt_queue,
                    &session_name,
                    &supervisor_name,
                    &agent_id_to_name,
                    Some(&context),
                    &cas_dir,
                );
            }
        }
    }
}

pub fn fire_reminder(
    reminder: &cas_store::Reminder,
    reminder_store: &std::sync::Arc<dyn cas_store::ReminderStore>,
    supervisor_queue: &Option<std::sync::Arc<dyn cas_store::SupervisorQueueStore>>,
    prompt_queue: &Option<std::sync::Arc<dyn cas_store::PromptQueueStore>>,
    session_name: &str,
    supervisor_name: &str,
    agent_id_to_name: &std::collections::HashMap<String, String>,
    triggering_event: Option<&ReminderTriggerContext>,
    cas_dir: &std::path::Path,
) {
    let Some(target) = resolve_reminder_delivery_target(
        reminder,
        supervisor_name,
        agent_id_to_name,
        cas_dir,
    ) else {
        // Another factory can see a cross-session due row in the shared
        // project DB. Keep it pending until the target or a proven fallback
        // can receive it; marking it fired here would lose the owner wake.
        return;
    };

    // Build event JSON for persistence
    let event_json = triggering_event.map(ReminderTriggerContext::to_json);

    // Mark as fired first to prevent double-fire on next tick
    match reminder_store.mark_fired(reminder.id, event_json.as_ref()) {
        Ok(true) => {}
        Ok(false) | Err(cas_store::StoreError::NotFound(_)) => return,
        Err(e) => {
            tracing::error!("Failed to mark reminder {} as fired: {}", reminder.id, e);
            return;
        }
    }

    let mut payload = serde_json::json!({
        "reminder_id": reminder.id,
        "message": reminder.message,
        "target_id": reminder.target_id,
        "trigger_type": reminder.trigger_type.to_string(),
    });
    if let Some(event) = triggering_event {
        payload["event_type"] = serde_json::Value::String(event.event_type.clone());
        payload["event"] = event.data.clone();
    }
    let payload = payload.to_string();

    // Enqueue to notification queue (for web UI / structured data).
    // Notify the owner so they know their reminder fired.
    let record_id = supervisor_queue.as_ref().and_then(|queue| {
        queue
            .notify(
                &reminder.owner_id,
                "reminder_fired",
                &payload,
                cas_store::NotificationPriority::Normal,
            )
            .inspect_err(|e| tracing::error!("Failed to enqueue reminder notification: {}", e))
            .ok()
    });

    // Enqueue to prompt queue for PTY injection into the resolved recipient.
    if let Some(queue) = prompt_queue {

        // Include triggering event context for event-based reminders.
        //
        // cas-f08d (GH #147): the wire format is owned by cas_store so that
        // `worker_status`, which must tell a reminder delivery apart from real
        // mail to avoid accusing a healthy waiting worker of being wedged,
        // parses exactly what is written here.
        let event_context = triggering_event.map(|event| event.description.clone());
        let task_record = reminder.task_id.as_deref().and_then(|task_id| {
            crate::store::open_task_store_cached(cas_dir)
                .ok()
                .and_then(|store| store.get(task_id).ok())
        });
        let task_status = task_record.as_ref().map(|task| task.status.to_string());
        let mut prompt = if reminder.cross_session {
            cas_store::format_cross_session_reminder_delivery(
                reminder,
                event_context.as_deref(),
                task_status.as_deref(),
            )
        } else {
            cas_store::format_reminder_delivery_with_provenance(
                reminder,
                event_context.as_deref(),
                task_status.as_deref(),
            )
        };
        let operator_ask = reminder
            .trigger_filter
            .as_ref()
            .is_some_and(|filter| filter.get("operator_ask").is_some());
        let state_only = !operator_ask
            && reminder_is_state_only(
                reminder,
                &target,
                supervisor_name,
                task_record.as_ref(),
                cas_dir,
            );
        if state_only {
            prompt = format!("{}\n{prompt}", crate::supervisor_message_wakes::QUIET);
        }

        // cas-207e: a Commander ask's deadline wakes the supervisor as a
        // blocker, stamped by the daemon, so an idle pane acts on it now.
        let enqueued = if operator_ask {
            queue
                .enqueue_idempotent(
                    &format!("operator-ask-deadline:{}", reminder.id),
                    &target,
                    &crate::prompt_revalidation::attach_blocker_envelope(
                        &prompt,
                        "operator ask deadline",
                        None,
                    ),
                    Some(session_name),
                    Some("operator ask deadline"),
                    Some(cas_store::NotificationPriority::High),
                    &format!("operator-ask-deadline:{}", reminder.id),
                    Some(&cas_store::QueueOrigin::Daemon),
                )
                .map(|_| ())
        } else {
            // cas-835e: the daemon fires reminders, so it stamps the row with
            // its own origin; an unstamped row can never wake a pane. The
            // source names the owner by agent name, as other mail does, and
            // the dedupe key keeps a stale snapshot from writing it twice.
            // A self reminder stays self-addressed if a replacement supervisor
            // takes over its Shutdown owner's wake. The reminder record keeps
            // the original owner and target IDs; delegated reminders retain
            // their actual sender for inter-agent delivery accounting.
            let owner = if reminder.owner_id == reminder.target_id {
                target.clone()
            } else {
                reminder_owner_name(reminder, agent_id_to_name, cas_dir)
            };
            queue
                .enqueue_idempotent(
                    &owner,
                    &target,
                    &prompt,
                    Some(session_name),
                    None,
                    None,
                    &format!("reminder-fired:{}", reminder.id),
                    Some(&cas_store::QueueOrigin::Daemon),
                )
                .map(|_| ())
        };
        if let Err(e) = enqueued {
            tracing::error!("Failed to enqueue reminder prompt: {}", e);
        } else {
            // cas-5871: the prompt row is the delivery; the record is
            // consumed, or it would sit unprocessed forever.
            if let (Some(records), Some(id)) = (supervisor_queue, record_id)
                && let Err(error) = records.ack(id)
            {
                tracing::warn!(reminder = reminder.id, %error, "could not consume the reminder record");
            }
            if !state_only {
                super::super::delivery::wake_daemon_after_enqueue(cas_dir);
            }
            tracing::info!(
                "Fired reminder #{} → {} ({}){}: {}",
                reminder.id,
                target,
                reminder.target_id,
                if state_only { " [state-only]" } else { "" },
                reminder.message
            );
        }
    }
}

fn reminder_is_state_only(
    reminder: &cas_store::Reminder,
    target: &str,
    supervisor_name: &str,
    task: Option<&cas_types::Task>,
    cas_dir: &std::path::Path,
) -> bool {
    let Some(task_id) = reminder.task_id.as_deref() else {
        return false;
    };
    let target_is_supervisor = target == supervisor_name
        || crate::store::open_agent_store(cas_dir)
            .ok()
            .and_then(|agents| agents.get(&reminder.target_id).ok())
            .is_some_and(|agent| agent.role == cas_types::AgentRole::Supervisor);
    if !target_is_supervisor {
        return false;
    }
    let delivery_wake = reminder
        .trigger_filter
        .as_ref()
        .is_some_and(|filter| filter.get("delivery_wake") == Some(&serde_json::Value::Bool(true)));
    let in_flight = || match task {
        Some(task) => cas_factory::task_merge_in_flight(cas_dir, task),
        None => cas_factory::task_id_merge_in_flight(cas_dir, task_id),
    };
    match reminder.trigger_event.as_deref() {
        Some("ci_completed") => {
            if delivery_wake {
                in_flight() || task.is_some_and(cas_types::Task::is_terminal)
            } else {
                let Some(task) = task else {
                    return false;
                };
                if task.is_terminal() {
                    return false;
                }
                let Some(filter_sha) = reminder
                    .trigger_filter
                    .as_ref()
                    .and_then(|filter| filter.get("sha"))
                    .and_then(serde_json::Value::as_str)
                else {
                    return false;
                };
                let watches_delivery_anchor = task
                    .deliverables
                    .factory_branch_anchor
                    .as_deref()
                    .is_some_and(|anchor| anchor.eq_ignore_ascii_case(filter_sha))
                    && task
                        .deliverables
                        .green_merge_commit
                        .as_deref()
                        .is_none_or(|merge| !merge.eq_ignore_ascii_case(filter_sha));
                watches_delivery_anchor && in_flight()
            }
        }
        Some("branch_contained_in") if delivery_wake => {
            in_flight() || task.is_some_and(cas_types::Task::is_terminal)
        }
        _ => false,
    }
}

/// cas-835e: the reminder owner's agent name. Reminders record the owner's
/// agent id (a harness session id for workers, e.g. `codex-steady-swan-22-…`);
/// mail elsewhere names its sender. Falls back to the id when the owner no
/// longer resolves.
fn reminder_owner_name(
    reminder: &cas_store::Reminder,
    agent_id_to_name: &std::collections::HashMap<String, String>,
    cas_dir: &std::path::Path,
) -> String {
    agent_id_to_name
        .get(&reminder.owner_id)
        .cloned()
        .or_else(|| {
            crate::store::open_agent_store(cas_dir)
                .ok()?
                .get(&reminder.owner_id)
                .ok()
                .map(|agent| agent.name)
        })
        .unwrap_or_else(|| reminder.owner_id.clone())
}

/// Whether this factory daemon session may fire the reminder (cas-fcd4).
///
/// Reminders registered with a non-empty `session_id` only fire when the
/// processing daemon's session name matches. Legacy / non-factory reminds
/// (`session_id` unset) still fire in any session so single-session behavior
/// is unchanged.
pub fn reminder_matches_factory_session(
    reminder_session_id: Option<&str>,
    cross_session: bool,
    current_session: &str,
) -> bool {
    if cross_session {
        return true;
    }
    match reminder_session_id.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(sid) => sid == current_session,
    }
}

/// Check if a reminder's event filter matches a detected DirectorEvent.
///
/// Uses JSON subset matching: every key-value in the filter must appear
/// in the event's JSON representation. An empty or missing filter matches
/// any event of the correct type (after session scoping — see
/// [`reminder_matches_factory_session`]).
pub(super) fn matches_event_filter(
    reminder: &cas_store::Reminder,
    event: &crate::factory::director::DirectorEvent,
) -> bool {
    matches_json_filter(reminder.trigger_filter.as_ref(), &event.to_json())
}

fn matches_json_filter(filter: Option<&serde_json::Value>, event_data: &serde_json::Value) -> bool {
    let filter = match filter {
        Some(f) => f,
        None => return true, // No filter = match any event of this type
    };

    match (filter.as_object(), event_data.as_object()) {
        (Some(filter_obj), Some(event_obj)) => {
            for (key, expected) in filter_obj {
                match event_obj.get(key) {
                    Some(actual) if actual == expected => continue,
                    _ => return false,
                }
            }
            true
        }
        _ => false,
    }
}

impl FactoryDaemon {
    /// Process pending reminders (time-based, DirectorEvent, and external)
    ///
    /// Called during the 2-second refresh cycle with the events detected in this tick.
    /// Time-based reminders fire when trigger_at <= now.
    /// Event-based reminders fire when a matching DirectorEvent is detected.
    /// External conditions are checked at a bounded low-frequency cadence;
    /// their pending row is the durable false-to-true edge state.
    /// Delivery uses both the supervisor notification queue (for structured data / web UI)
    /// and the prompt queue (for PTY injection into the supervisor's session).
    pub(in super::super) fn process_reminders(
        &mut self,
        events: &[crate::factory::director::DirectorEvent],
    ) {
        // External conditions are polled less often than the two-second
        // refresh, and never on this loop (GH #1208): the scanner fetches
        // origin on its own thread and hands back the conditions it observed
        // true. The reminder row remains pending until then, so a daemon
        // restart cannot lose the edge.
        let external_ready: Vec<_> = self
            .external_wake
            .poll(self.app.cas_dir(), self.app.project_path(), &self.session_name)
            .into_iter()
            .map(|wake| {
                let context = ReminderTriggerContext::external(&wake.condition, &wake.observation);
                (wake.reminder, context)
            })
            .collect();
        let ci_wakes = std::mem::take(&mut self.pending_ci_wakes);

        // Factory loop v2 (cas-223f): the reminder store work (expiry, the
        // due read, firing) is a `ReminderScan` job on the write lane, which
        // runs on the StoreWorker. This loop only hands it the inputs. A pass
        // carrying events, external observations or CI wakes is critical:
        // those are edges, consumed once.
        let carries_edges =
            !events.is_empty() || !external_ready.is_empty() || !ci_wakes.is_empty();
        let scan = ReminderScanInput {
            cas_dir: self.app.cas_dir().to_path_buf(),
            session_name: self.session_name.clone(),
            supervisor_name: self.app.supervisor_name().to_string(),
            agent_id_to_name: self.app.director_data().agent_id_to_name.clone(),
            events: events.to_vec(),
            external_ready,
            ci_wakes,
        };
        self.reminder_scan_generation += 1;
        // cas-3b16 (C2 review round 2, L2): edges are consumed once, so a
        // pass carrying them keeps a copy in case the runtime refuses it.
        let refused_fallback = carries_edges.then(|| scan.clone());
        let submitted = self.queue_jobs.submit_external(
            super::super::factory_jobs::reminder_scan_spec(carries_edges, self.reminder_scan_generation),
            move || {
                run_reminder_scan(scan);
                Box::new(super::super::factory_jobs::FactoryJobOutput::ReminderScan)
            },
        );
        if matches!(
            submitted,
            super::super::jobs::Submitted::Closed | super::super::jobs::Submitted::LaneMismatch { .. }
        ) {
            tracing::warn!(?submitted, "reminder scan refused by the job runtime");
            // The write lane runs on the store worker; hand the scan to it
            // directly so the pass's events and observations still fire
            // their reminders. A time-only pass is simply retried next tick.
            if let Some(scan) = refused_fallback
                && !super::super::store_worker::global()
                    .submit("reminder scan (job runtime refused)", move || run_reminder_scan(scan))
            {
                tracing::error!("reminder scan refused and the store worker is gone; its edges are lost");
            }
        }
    }
}
