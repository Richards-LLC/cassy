//! Fleet operations (fleet-operations brief S1, cas-566b).
//!
//! The operator facade the MCP actions and the Commander hub both call:
//!
//! - O1, ask the supervisor to merge: one operator turn on the Commander
//!   lane ([`enqueue_commander_message`]), the same row a Commander
//!   `SendMessage` makes. MCP `message_send` is not reused: it derives its
//!   sender from the MCP caller's registered agent, which a hub device has not.
//! - O2, focus an epic: [`focus_epic`], the body of MCP `focus_epic`, with
//!   [`focus_epic_inverse`] for Undo (S3, cas-31f0).
//! - O5, assign or unassign a task: [`assign_task`], the supervisor's own
//!   `task_update` (S3, cas-31f0).
//!
//! Each hub operation states what the operator saw (`expected`); a mismatch
//! is [`OperationError::Stale`] and changes nothing.

use std::path::Path;

/// Why an operation did not run.
#[derive(Debug)]
pub(crate) enum OperationError {
    /// The fleet no longer matches `expected`; `current` is what it is now.
    Stale(serde_json::Value),
    /// A named task or session does not exist.
    NotFound(String),
    /// The request cannot run as asked; nothing changed.
    Invalid(String),
    /// The operation failed while running.
    Failed(String),
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale(current) => write!(f, "stale: now {current}"),
            Self::NotFound(detail) | Self::Invalid(detail) | Self::Failed(detail) => {
                f.write_str(detail)
            }
        }
    }
}

/// What the operator saw when asking for a merge (brief: O1's precondition).
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct RequestMergeExpected {
    pub status: String,
    #[serde(default)]
    pub tip: Option<String>,
}

/// O1: ask the session's supervisor to merge an awaiting-merge task, as an
/// operator turn carrying the device's verified attribution. Returns the
/// queued notification id.
pub(crate) fn request_merge(
    cas_dir: &Path,
    factory_session: &str,
    task_id: &str,
    expected: &RequestMergeExpected,
    attribution: &crate::ui::factory::MessageAttribution,
) -> Result<i64, OperationError> {
    let store = crate::store::open_task_store(cas_dir)
        .map_err(|error| OperationError::Failed(format!("task store unavailable: {error}")))?;
    let task = store
        .get(task_id)
        .map_err(|_| OperationError::NotFound(format!("task {task_id} not found")))?;
    let status = task.status.to_string();
    let tip = task.deliverables.factory_branch_anchor.clone();
    if status != expected.status || tip != expected.tip {
        return Err(OperationError::Stale(serde_json::json!({
            "status": status,
            "tip": tip,
        })));
    }
    if task.status != cas_types::TaskStatus::AwaitingMerge {
        return Err(OperationError::Invalid(format!(
            "{task_id} is {status}; only an awaiting_merge task can be sent to the supervisor to merge"
        )));
    }
    let text = request_merge_text(
        task_id,
        &task.title,
        task.deliverables.parked_branch.as_deref(),
        tip.as_deref(),
    );
    let summary = format!("Merge request from Commander: {task_id}");
    let outcome = enqueue_commander_message(
        cas_dir,
        factory_session,
        "supervisor",
        &text,
        Some(&summary),
        false,
        None,
        attribution,
    )
    .map_err(|error| OperationError::Failed(format!("could not queue the request: {error}")))?;
    if matches!(outcome, cas_store::EnqueueOutcome::Created(_)) {
        crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(cas_dir);
    }
    Ok(outcome.id())
}

/// The message an operator's "ask the supervisor to merge" sends: the task,
/// the branch it is parked on and the tip the operator saw.
pub(crate) fn request_merge_text(
    task_id: &str,
    title: &str,
    branch: Option<&str>,
    tip: Option<&str>,
) -> String {
    format!(
        "Operator request from Commander: please merge {task_id} ({title}).\n\
         Branch: {}\nTip: {}\n\
         It is awaiting merge. Merge it into its epic, or reply with what blocks it.",
        branch.unwrap_or("<not recorded>"),
        tip.unwrap_or("<not recorded>"),
    )
}

/// Store one Commander semantic message in the exact prompt queue drained by
/// coordination delivery. Split from the daemon method so parity tests can
/// compare a Commander row with an MCP coordination row in one isolated DB.
///
/// `in_reply_to` (cas-a8ea8) names the supervisor's Commander turn — an ask —
/// that this message answers. It gets the same treatment as a worker reply's
/// `in_reply_to` in the coordination `message` tool: the referenced row must
/// exist and be a supervisor→operator turn of this factory session, the
/// queued text carries the explicit reply reference the supervisor's inbox
/// renders, and the ask is confirmed (`acked_via = 'explicit_ack'`) so it
/// stops reading as unanswered.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_commander_message(
    cas_dir: &std::path::Path,
    factory_session: &str,
    target: &str,
    text: &str,
    summary: Option<&str>,
    urgent: bool,
    in_reply_to: Option<i64>,
    attribution: &crate::ui::factory::MessageAttribution,
) -> anyhow::Result<cas_store::EnqueueOutcome> {
    enqueue_commander_message_with_client_ref(
        cas_dir, factory_session, target, text, summary, urgent, in_reply_to, None, attribution,
    )
}

/// Retain the browser's send identity in the same transaction as its durable turn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_commander_message_with_client_ref(
    cas_dir: &std::path::Path,
    factory_session: &str,
    target: &str,
    text: &str,
    summary: Option<&str>,
    urgent: bool,
    in_reply_to: Option<i64>,
    client_ref: Option<&str>,
    attribution: &crate::ui::factory::MessageAttribution,
) -> anyhow::Result<cas_store::EnqueueOutcome> {
    use anyhow::Context as _;

    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let mut attribution_json = serde_json::to_value(attribution)?;
    if let Some(client_ref) = client_ref.filter(|value| !value.trim().is_empty()) {
        attribution_json["client_ref"] = serde_json::Value::String(client_ref.to_string());
    }
    let priority = urgent.then_some(cas_store::NotificationPriority::Critical);
    let operator = operator_stamp(attribution);
    let bound_text;
    let text = if let Some(notification_id) = in_reply_to {
        let prior = queue
            .message_delivery_report(notification_id)
            .with_context(|| format!("failed to inspect in_reply_to message {notification_id}"))?
            .ok_or_else(|| anyhow::anyhow!("in_reply_to notification {notification_id} does not exist"))?;
        if !prior.target.eq_ignore_ascii_case(OPERATOR_TARGET) {
            anyhow::bail!(
                "in_reply_to notification {notification_id} is {} -> {}, not a supervisor turn addressed to the operator",
                prior.source,
                prior.target
            );
        }
        if prior
            .factory_session
            .as_deref()
            .is_some_and(|session| session != factory_session)
        {
            anyhow::bail!(
                "in_reply_to notification {notification_id} belongs to factory session {}, not {factory_session}",
                prior.factory_session.as_deref().unwrap_or_default()
            );
        }
        // Server-owned structured binding for automatic domain decisions. The
        // rendered acknowledgement prefix remains display text, never authority.
        attribution_json["in_reply_to"] = serde_json::json!(notification_id);
        attribution_json["reply_text"] = serde_json::json!(text);
        bound_text = commander_reply_text(notification_id, text);
        bound_text.as_str()
    } else {
        text
    };
    let outcome = queue.enqueue_operator_message(
        &attribution.queue_source(),
        target,
        text,
        Some(factory_session),
        summary,
        priority,
        urgent,
        Some(&attribution_json),
        &operator,
    )?;
    if let Some(notification_id) = in_reply_to {
        queue
            .ack(notification_id)
            .context(ReplyQueuedAskUnconfirmed)
            .with_context(|| {
                format!(
                    "Commander reply {} queued but ask {notification_id} could not be confirmed",
                    outcome.id()
                )
            })?;
    }
    Ok(outcome)
}

/// The reply row is already queued; only confirming its ask failed, so sending
/// it again would queue it twice (cas-bcf50).
#[derive(Debug)]
pub(crate) struct ReplyQueuedAskUnconfirmed;

impl std::fmt::Display for ReplyQueuedAskUnconfirmed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("reply queued; its ask is unconfirmed")
    }
}

/// Recipient name of supervisor→operator Commander turns (`message.rs`).
const OPERATOR_TARGET: &str = "operator";

/// The explicit reply reference a supervisor's inbox renders — byte-identical
/// to the one the coordination `message` tool prefixes on a worker reply.
fn commander_reply_text(notification_id: i64, text: &str) -> String {
    format!("[CAS reply: explicitly acknowledges notification_id={notification_id}]\n{text}")
}

/// The durable operator columns for one Commander row (cas-e8df).
///
/// `verified` is true only when the hub said so AND named both the device and
/// its credential; a frame that claims verification without a principal is
/// treated as a client claim, and the row's origin becomes `Unattributed`.
pub(crate) fn operator_stamp(
    attribution: &crate::ui::factory::MessageAttribution,
) -> cas_store::OperatorStamp {
    let verified = attribution.operator_verified
        && attribution.device_id.as_deref().is_some_and(|id| !id.is_empty())
        && attribution
            .credential_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
    cas_store::OperatorStamp {
        operator: attribution.operator_label.clone().unwrap_or_default(),
        device_id: attribution.device_id.clone().unwrap_or_default(),
        device_label: attribution.device_label.clone().unwrap_or_default(),
        scopes: attribution.scopes.clone(),
        verified,
    }
}


/// What the operator saw when assigning (brief: O5's precondition).
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct AssignTaskExpected {
    /// The task's `updated_at` (RFC 3339) as the status read showed it.
    pub updated_at: String,
    #[serde(default)]
    pub assignee: Option<String>,
}

/// The task note an operator's assignment leaves, naming the device so the
/// task history says who assigned it, as a supervisor's update note does.
pub(crate) fn assign_note(
    assignee: Option<&str>,
    attribution: &crate::ui::factory::MessageAttribution,
) -> String {
    let who = attribution
        .operator_label
        .as_deref()
        .or(attribution.device_label.as_deref())
        .filter(|label| !label.trim().is_empty())
        .unwrap_or("an operator");
    match assignee {
        Some(assignee) => format!("Assigned to {assignee} from Commander by {who}."),
        None => format!("Unassigned from Commander by {who}."),
    }
}

/// O5: assign a task to a worker, or unassign it (`assignee: None`), through
/// the supervisor's own `task_update`, so the assignee, the handoff record and
/// the `task_assigned` session event are the ones that call makes. The
/// precondition is the task's `updated_at` and assignee as the operator saw
/// them; any change since is [`OperationError::Stale`] and nothing is written.
/// The outcome names the inverse operation Undo sends.
pub(crate) async fn assign_task(
    cas_dir: &Path,
    task_id: &str,
    assignee: Option<&str>,
    expected: &AssignTaskExpected,
    attribution: &crate::ui::factory::MessageAttribution,
) -> Result<serde_json::Value, OperationError> {
    let assignee = assignee.map(str::trim).filter(|assignee| !assignee.is_empty());
    let seen_at = chrono::DateTime::parse_from_rfc3339(&expected.updated_at)
        .map_err(|error| {
            OperationError::Invalid(format!(
                "expected.updated_at must be the task's RFC 3339 updated_at: {error}"
            ))
        })?
        .with_timezone(&chrono::Utc);
    let store = crate::store::open_task_store(cas_dir)
        .map_err(|error| OperationError::Failed(format!("task store unavailable: {error}")))?;
    let task = store
        .get(task_id)
        .map_err(|_| OperationError::NotFound(format!("task {task_id} not found")))?;
    if task.updated_at != seen_at || task.assignee != expected.assignee {
        return Err(OperationError::Stale(serde_json::json!({
            "updated_at": task.updated_at.to_rfc3339(),
            "assignee": task.assignee,
        })));
    }
    let prior = task.assignee.clone();

    let request: crate::mcp::tools::TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task_id,
        // An empty assignee is task_update's explicit unassign (cas-bf98).
        "assignee": assignee.unwrap_or(""),
        "notes": assign_note(assignee, attribution),
    }))
    .map_err(|error| OperationError::Failed(format!("could not build the task update: {error}")))?;
    let core = crate::mcp::CasCore::with_daemon(cas_dir.to_path_buf(), None, None);
    core.cas_task_update_with_target(request, None, None, false, None, None)
        .await
        .map_err(|error| OperationError::Failed(error.message.to_string()))?;

    let task = store
        .get(task_id)
        .map_err(|error| OperationError::Failed(format!("task {task_id} could not be re-read: {error}")))?;
    let updated_at = task.updated_at.to_rfc3339();
    Ok(serde_json::json!({
        "kind": "assign_task",
        "task_id": task_id,
        "assignee": task.assignee,
        "prior_assignee": prior,
        "updated_at": updated_at,
        "inverse": {
            "op": {"kind": "assign_task", "task_id": task_id, "assignee": prior},
            "expected": {"updated_at": updated_at, "assignee": task.assignee},
        },
    }))
}

/// O2's Undo: the operation that restores `prior` once the session is pinned
/// to `now`, preconditioned on `now` so a late Undo is stale.
pub(crate) fn focus_epic_inverse(prior: Option<&str>, now: Option<&str>) -> serde_json::Value {
    let op = match prior {
        Some(epic_id) => serde_json::json!({"kind": "focus_epic", "epic_id": epic_id}),
        None => serde_json::json!({"kind": "focus_epic", "clear": true}),
    };
    serde_json::json!({"op": op, "expected": {"epic_id": now}})
}

/// O2's request: pin the session to an epic, or clear the pin.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FocusEpic<'a> {
    Pin {
        epic_id: &'a str,
        delivery_mode: Option<cas_types::DeliveryMode>,
    },
    Clear,
}

/// The epic a factory session is pinned to now, from its metadata.
pub(crate) fn pinned_epic(factory_session: &str) -> Option<String> {
    let data = crate::config::read_cached_text(&crate::ui::factory::metadata_path(factory_session)).ok()?;
    serde_json::from_str::<crate::ui::factory::SessionMetadata>(&data)
        .ok()?
        .pinned_epic_id
}

fn persist_epic_focus(factory_session: &str, epic: &cas_types::Task) -> Result<(), OperationError> {
    let path = crate::ui::factory::metadata_path(factory_session);
    crate::ui::factory::persist_session_metadata_pinned_epic_id_at(&path, Some(&epic.id))
        .map_err(|error| OperationError::Failed(format!("Failed to persist pinned epic focus: {error}")))?;
    crate::ui::factory::persist_session_metadata_delivery_mode_at(&path, epic.delivery_mode)
        .map_err(|error| OperationError::Failed(format!("Failed to persist factory delivery mode: {error}")))
}

/// Restore a durable focus, following any cuts that happened during the handoff.
/// This is local session state, never an epic ownership transfer.
pub(crate) fn restore_epic_focus(root: &Path, session: &str, epic_id: &str) -> String {
    let Ok(tasks) = crate::store::open_task_store(root) else { return String::new() };
    let Ok(epic) = tasks.get(epic_id) else { return String::new() };
    if epic.task_type != cas_types::TaskType::Epic || epic.is_terminal()
        || pinned_epic(session).as_deref() == Some(epic.id.as_str())
    { return String::new() }
    if let Err(error) = persist_epic_focus(session, &epic) {
        return format!("\nEpic focus could not be restored: {error}");
    }
    record_focus_epic_event(root, session, Some(&epic.id), Some(epic.delivery_mode));
    let cadence = epic.epic_qa_walk_cadence().unwrap_or_default();
    format!("\nPinned epic focus to {} for factory session {session} (qa_walk_cadence={cadence}).", epic.id)
}

pub(crate) fn bestow_crown(root: &Path, factory_session: &str) -> Result<serde_json::Value, OperationError> {
    use crate::cloud::crown::{BestowError, Bestowed, bestow_local, session_supervisor};
    let supervisor = session_supervisor(root, factory_session)
        .ok_or_else(|| OperationError::NotFound(format!("session {factory_session} has no supervisor")))?;
    let (bestowed, unchanged) = match bestow_local(root, &supervisor) {
        Ok(Bestowed::Moved(holder)) => (holder, false),
        Ok(Bestowed::Unchanged(holder)) => (holder, true),
        Err(error @ (BestowError::Offline { .. } | BestowError::OtherAccount { .. })) => return Err(OperationError::Invalid(error.to_string())),
        Err(error) => return Err(OperationError::Failed(error.to_string())),
    };
    Ok(serde_json::json!({
        "kind": "bestow_crown",
        "holder": bestowed.name,
        "machine": bestowed.machine,
        "unchanged": unchanged,
    }))
}

/// Keep an intentional live focus; recover an unset, missing or retired focus.
pub(crate) fn auto_focus_epic(root: &Path, session: &str, epic_id: &str) -> String {
    if let Some(current) = pinned_epic(session)
        && let Ok(tasks) = crate::store::open_task_store(root)
        && let Ok(epic) = tasks.get(&current)
        && !epic.is_terminal()
    { return String::new() }
    restore_epic_focus(root, session, epic_id)
}

pub(crate) fn auto_focus_target(root: &Path, actor: &str, target: &str) -> String {
    let Some(agent) = crate::store::open_agent_store(root).ok().and_then(|agents| agents.get(actor).ok()) else { return String::new() };
    if agent.role != cas_types::AgentRole::Supervisor { return String::new() }
    let Some(session) = agent.factory_session.as_deref() else { return String::new() };
    let Some(epic) = crate::store::open_task_store(root).ok().and_then(|tasks| tasks.list(None).ok())
        .and_then(|tasks| tasks.into_iter().find(|task| task.task_type == cas_types::TaskType::Epic
            && task.effective_epic_branch() == Some(target) && !task.is_terminal()))
    else { return String::new() };
    auto_focus_epic(root, session, &epic.id)
}

/// O2: focus a factory session on an epic, or clear the focus. The body of
/// MCP `factory action=focus_epic`; its success text is that action's reply.
pub(crate) fn focus_epic(
    cas_root: &Path,
    factory_session: &str,
    request: FocusEpic<'_>,
) -> Result<String, OperationError> {
    use crate::store::open_task_store;
    use crate::ui::factory::{
        metadata_path,
        persist_session_metadata_pinned_epic_id_at,
    };
    use cas_types::{TaskStatus, TaskType};

    let metadata_path = metadata_path(factory_session);
    let (epic_id, requested_delivery_mode) = match request {
        FocusEpic::Clear => {
            persist_session_metadata_pinned_epic_id_at(&metadata_path, None).map_err(|e| {
                OperationError::Failed(format!("Failed to clear pinned epic focus: {e}"))
            })?;
            record_focus_epic_event(cas_root, factory_session, None, None);
            return Ok(format!(
                "Cleared pinned epic focus for factory session {factory_session}"
            ));
        }
        FocusEpic::Pin {
            epic_id,
            delivery_mode,
        } => (epic_id, delivery_mode),
    };

    let task_store = open_task_store(cas_root)
        .map_err(|e| OperationError::Failed(format!("Failed to open task store: {e}")))?;

    let mut epic = task_store
        .get(epic_id)
        .map_err(|e| OperationError::NotFound(format!("Task not found: {epic_id}: {e}")))?;

    if epic.task_type != TaskType::Epic {
        return Err(OperationError::Invalid(format!(
            "focus_epic: task {epic_id} is not an Epic (task_type={:?}). \
             This action only operates on Epic-type tasks.",
            epic.task_type
        )));
    }
    if epic.is_terminal() {
        return Err(OperationError::Invalid(format!(
            "focus_epic: task {epic_id} is {}. Terminal epics cannot be pinned as the active factory focus.", epic.status,
        )));
    }

    let delivery_mode = requested_delivery_mode.unwrap_or(epic.delivery_mode);
    if requested_delivery_mode.is_some() {
        epic.delivery_mode = delivery_mode;
        task_store.update(&epic).map_err(|error| {
            OperationError::Failed(format!("Failed to persist epic delivery mode: {error}"))
        })?;
    }

    persist_epic_focus(factory_session, &epic)?;
    let branch_receipt = focus_epic_branch_receipt(cas_root, &epic);
    record_focus_epic_event(
        cas_root,
        factory_session,
        Some(epic_id),
        Some(delivery_mode),
    );
    if let Err(error) =
        crate::supervisor_notices::integration_overlap(cas_root, &epic, factory_session)
    {
        tracing::warn!(%error, epic_id, "integration overlap notice failed");
    }

    let cadence = epic.epic_qa_walk_cadence().unwrap_or_default();
    Ok(format!(
        "Pinned epic focus to {epic_id} for factory session {factory_session} (delivery_mode={delivery_mode}, qa_walk_cadence={cadence}){branch_receipt}"
    ))
}

fn focus_epic_branch_receipt(cas_root: &Path, epic: &cas_types::Task) -> String {
    epic_branch_readiness_note(cas_root, epic, true).unwrap_or_default()
}

/// Publish the epic branch when origin lacks it (cas-bfa1). Every path that
/// puts the first child in a worker's hands calls this: focus, spawn, and a
/// later assignment (cas-2c0b). `None` means the branch was already published.
pub(crate) fn epic_branch_readiness(cas_root: &Path, epic: &cas_types::Task) -> Option<String> {
    epic_branch_readiness_note(cas_root, epic, false)
}

fn epic_branch_readiness_note(
    cas_root: &Path,
    epic: &cas_types::Task,
    report_ready: bool,
) -> Option<String> {
    use crate::mcp::tools::core::task::repo_context;
    use crate::worktree::GitOperations;
    if repo_context::effective_epic_branch(epic).is_none() {
        return Some("\nEpic branch not checked: no recorded lane.".into());
    }
    let root = cas_root.parent().unwrap_or(cas_root);
    let Ok(mut repo) = GitOperations::detect_repo_root(root) else {
        return Some("\nEpic branch not checked: no Git repository.".into());
    };
    if let Some(target) = &epic.deliverables.work_target
        && !repo_context::repo_answers_to(&repo, &target.repo_selector)
    {
        let probe = repo_context::BoundedRepoProbe::new(
            crate::bounded_process::Deadline::after(std::time::Duration::from_secs(5)),
            std::time::Duration::from_secs(1),
            20,
        );
        match repo_context::resolve_repo_context_bounded(cas_root, target, &probe) {
            Ok(context) => repo = context.repo_root,
            Err(error) => {
                return Some(format!(
                    "\nEpic branch not checked: declared repository unavailable ({error:?}); no fallback publication."
                ));
            }
        }
    }
    let branch = repo_context::effective_epic_branch_in_repo(cas_root, &repo, epic)?;
    let git = GitOperations::new(repo.clone());
    let base = epic
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.target_branch.trim())
        .filter(|base| !base.is_empty() && *base != branch);
    match git.ensure_epic_published(branch, base, epic.deliverables.epic_branch_origin.as_ref()) {
        Ok(readiness) => readiness.notice.map(|receipt| format!("\n{receipt}"))
            .or_else(|| report_ready.then(|| format!("\nEPIC BRANCH READY: '{branch}' already published on origin."))),
        Err(error) => Some(format!(
            "\nEPIC BRANCH UNVERIFIED: {error}\nBranch readiness requires attention."
        )),
    }
}

fn record_focus_epic_event(
    cas_root: &Path,
    factory_session: &str,
    epic_id: Option<&str>,
    delivery_mode: Option<cas_types::DeliveryMode>,
) {
    use crate::store::open_event_store;
    use cas_types::{Event, EventEntityType, EventType};

    let Ok(event_store) = open_event_store(cas_root) else {
        return;
    };

    let summary = match epic_id {
        Some(epic_id) => format!("Pinned factory epic focus to {epic_id}"),
        None => "Cleared factory epic focus pin".to_string(),
    };
    let entity_type = if epic_id.is_some() {
        EventEntityType::Task
    } else {
        EventEntityType::Session
    };
    let entity_id = epic_id.unwrap_or(factory_session);
    let metadata = serde_json::json!({
        "factory_session": factory_session,
        "epic_id": epic_id,
        "delivery_mode": delivery_mode.map(|mode| mode.to_string()),
    });
    let event = Event::new(
        EventType::SupervisorInjected,
        entity_type,
        entity_id,
        summary,
    )
    .with_metadata(metadata)
    .with_session(factory_session);
    let _ = event_store.record(&event);
}

/// What a fleet operation acts with: the factory session, whose workers it
/// may touch, whether it holds supervisor authority, and whose account dirs a
/// spawned worker inherits. MCP callers derive it from their environment;
/// the hub builds it for an operator (cas-9b08).
#[derive(Debug, Clone, Default)]
pub(crate) struct FleetContext {
    pub(crate) factory_session: Option<String>,
    /// `None` means no ownership filter.
    pub(crate) owned_workers: Option<std::collections::HashSet<String>>,
    pub(crate) supervisor_authorized: bool,
    /// Spawned workers inherit this process's account dirs (an MCP
    /// supervisor). An operator's spawn uses the daemon's defaults instead.
    pub(crate) requester_from_env: bool,
}

impl FleetContext {
    /// An operator acting on one session through the hub. The hub has
    /// already checked the device's scope; the operator stands in for the
    /// session's supervisor over that session's workers.
    pub(crate) fn operator(factory_session: &str) -> Self {
        Self {
            factory_session: Some(factory_session.to_string()),
            owned_workers: None,
            supervisor_authorized: true,
            requester_from_env: false,
        }
    }
}

/// The spawn generation of `worker` in `factory_session`: the id of its live
/// registration, which a restart replaces. `None` when it is not live.
pub(crate) fn worker_generation(
    cas_dir: &Path,
    factory_session: &str,
    worker: &str,
) -> Result<Option<String>, OperationError> {
    use cas_types::{AgentRole, AgentStatus};
    let agents = crate::store::open_agent_store(cas_dir)
        .map_err(|error| OperationError::Failed(format!("agent store unavailable: {error}")))?
        .list(None)
        .map_err(|error| OperationError::Failed(format!("agent registry unreadable: {error}")))?;
    Ok(agents
        .into_iter()
        .filter(|agent| {
            agent.role == AgentRole::Worker
                && matches!(agent.status, AgentStatus::Active | AgentStatus::Idle)
                && agent.name == worker
                && agent.visible_to_factory_session(Some(factory_session))
        })
        .max_by_key(|agent| agent.registered_at)
        .map(|agent| agent.id))
}

/// What the operator saw of a worker (brief: worker preconditions).
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct WorkerExpected {
    pub worker: String,
    #[serde(default)]
    pub generation: Option<String>,
}

/// Refuse as stale unless `worker` still has the generation `expected` names.
pub(crate) fn check_worker_generation(
    cas_dir: &Path,
    factory_session: &str,
    worker: &str,
    expected: &WorkerExpected,
) -> Result<(), OperationError> {
    if expected.worker != worker {
        return Err(OperationError::Invalid(format!(
            "expected names worker {}, but the operation targets {worker}",
            expected.worker
        )));
    }
    let current = worker_generation(cas_dir, factory_session, worker)?;
    if current != expected.generation {
        return Err(OperationError::Stale(serde_json::json!({
            "worker": worker,
            "generation": current,
        })));
    }
    Ok(())
}

/// O3, O4, O6 and O7 (brief S2): the worker lifecycle operations.
#[derive(Debug, Clone)]
pub(crate) enum WorkerOperation {
    Spawn { count: u8, task_id: Option<String> },
    Hold { worker: String, hold: bool },
    Recycle { worker: String },
    Shutdown { worker: String, force: bool },
}

/// Run a worker operation through the same `CasService` body its MCP action
/// runs, with an operator [`FleetContext`]. Returns the action's reply text.
pub(crate) async fn run_worker_operation(
    cas_dir: &Path,
    factory_session: &str,
    operation: WorkerOperation,
) -> Result<String, OperationError> {
    let core = crate::mcp::CasCore::with_daemon(cas_dir.to_path_buf(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::tools::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::tools::CasService::new(core);
    let ctx = FleetContext::operator(factory_session);
    let request = |value: serde_json::Value| {
        serde_json::from_value::<cas_mcp::FactoryRequest>(value)
            .map_err(|error| OperationError::Invalid(format!("bad operation fields: {error}")))
    };
    let result = match operation {
        WorkerOperation::Spawn { count, task_id } => {
            let mut fields = serde_json::json!({"action": "spawn_workers", "count": count});
            if let Some(task_id) = task_id {
                fields["task_id"] = serde_json::Value::String(task_id);
            }
            service.factory_spawn_workers_in(&ctx, request(fields)?).await
        }
        WorkerOperation::Hold { worker, hold } => {
            let action = if hold { "hold_worker" } else { "release_worker" };
            service
                .factory_set_worker_hold_in(
                    &ctx,
                    request(serde_json::json!({"action": action, "target": worker}))?,
                    hold,
                )
                .await
        }
        WorkerOperation::Recycle { worker } => {
            service
                .factory_recycle_worker_in(
                    &ctx,
                    request(serde_json::json!({"action": "recycle_worker", "target": worker}))?,
                )
                .await
        }
        WorkerOperation::Shutdown { worker, force } => {
            service
                .factory_shutdown_workers_in(
                    &ctx,
                    request(serde_json::json!({
                        "action": "shutdown_workers",
                        "worker_names": worker,
                        "force": force,
                    }))?,
                )
                .await
        }
    };
    match result {
        Ok(reply) => Ok(reply
            .content
            .iter()
            .filter_map(|content| content.as_text().map(|text| text.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")),
        Err(error)
            if error.code == rmcp::model::ErrorCode::INVALID_PARAMS
                || error.code == rmcp::model::ErrorCode::INVALID_REQUEST =>
        {
            Err(OperationError::Invalid(error.message.to_string()))
        }
        Err(error) => Err(OperationError::Failed(error.message.to_string())),
    }
}

#[cfg(test)]
#[path = "fleet_supervisor_notices_tests.rs"]
mod supervisor_notice_tests;

#[cfg(test)]
#[path = "fleet_epic_publication_tests.rs"]
mod epic_publication_tests;
