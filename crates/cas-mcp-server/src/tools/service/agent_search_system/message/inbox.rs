use super::{
    INBOX_REDELIVERY_MARKER, INBOX_REPLAY_AFTER_SECS, InboxRedelivery, operator::inbox_body_framing,
    first_message_provenance, inbox_redelivery_decision, inbox_row_is_stale_replay,
    queued_message_provenance, withhold_lifecycle_at_inbox_pop,
};
use crate::tools::service::imports::*;
use crate::prompt_revalidation::{assignment_solicited_task_id, assignment_stale_task};

pub(super) fn resolve_inbox_recipient(
    registered_name: Option<String>,
    environment_name: Option<String>,
) -> Option<String> {
    registered_name
        .or(environment_name)
        .filter(|name| !name.trim().is_empty())
}

/// The delivery evidence [`inbox_row_is_stale_replay`] asks for: a wake
/// observed carrying the row, or later recipient activity recorded against it.
fn recipient_had_delivery(report: Option<&cas_store::MessageDeliveryReport>) -> bool {
    report.is_some_and(|report| {
        report.wake == cas_store::ObservationStatus::Observed || report.assumed_seen_at.is_some()
    })
}

impl CasService {
    pub async fn inbox_poll(
        &self,
        req: AgentRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_prompt_queue_store};

        let agent_id = self.inner.get_agent_id().ok();
        let registered_agent = agent_id.as_deref().and_then(|id| {
            open_agent_store(&self.inner.cas_root)
                .ok()
                .and_then(|store| store.get(id).ok())
        });
        let recipient = resolve_inbox_recipient(
            registered_agent.as_ref().map(|agent| agent.name.clone()),
            std::env::var("CAS_AGENT_NAME").ok(),
        )
        .ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "inbox_poll requires a registered agent identity",
            )
        })?;
        let factory_session = std::env::var("CAS_FACTORY_SESSION")
            .ok()
            .filter(|session| !session.trim().is_empty())
            .or_else(|| {
                registered_agent
                    .as_ref()
                    .and_then(|agent| agent.factory_session.clone())
            });
        let limit = req.limit.unwrap_or(10).min(100);

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open prompt queue: {error}"),
            )
        })?;
        crate::qa_post_release::refresh_batch_notices(&self.inner.cas_root, queue.as_ref(), &recipient, factory_session.as_deref())
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("Batch notice revalidation deferred: {error}")))?;
        // The store records recipient-seen state in the same transaction that
        // selects the rows, before this MCP response is handed back. That
        // prevents concurrent duplicate delivery; a later poll does not replay
        // a row. cas-6ccb (GH #1215): a row polled but never acknowledged with
        // message_ack is shown once more by the next turn's hook (the
        // `inbox_poll` receipt, older than that turn, with no ack), so a row
        // polled mid-turn and not acted on is not lost. Daemon transport state
        // remains independent.
        // cas-3bf1 (GH #176): poll every alias this agent answers to, not just
        // its registered pane name. A supervisor answers to two, and rows
        // addressed to the logical `supervisor` alias were previously
        // UNREACHABLE from here — the unseen predicate matches
        // `q.target = ?alias OR q.target = 'all_workers'`, and `supervisor` was
        // never passed as an alias, so supervisor-addressed mail was visible
        // only via the turn-start hook. Measured on the live queue before this
        // change: 40 of 50 `supervisor`-addressed rows never receipted, against
        // 15 of 59 for the pane name.
        let aliases = crate::harness_policy::inbox_aliases(
            &recipient,
            registered_agent
                .as_ref()
                .is_some_and(|agent| agent.role == cas_types::AgentRole::Supervisor),
        );
        // cas-ad92: a pointer wake names its notification id. Hand that row
        // over even while the daemon's transport still holds it claimed:
        // Claude Code shows the teams copy only at the next turn boundary,
        // and without hooks (cas-0f5b) this poll is the woken agent's only
        // way to read the body now. Only rows addressed to this caller match.
        let named: Vec<i64> = req.notification_id.into_iter().collect();
        let mut messages: Vec<cas_store::QueuedPrompt> = Vec::new();
        for alias in aliases.iter().filter(|_| !named.is_empty()) {
            for row in queue
                .poll_named_for_recipient(alias, factory_session.as_deref(), &named)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to poll recipient inbox: {error}"),
                    )
                })?
            {
                if !messages.iter().any(|existing| existing.id == row.id) {
                    messages.push(row);
                }
            }
        }
        // cas-8cbe (GH #123): named reads are the recipient's explicit request
        // for a retained row. Surface that id before the stale quarantine
        // sweep; otherwise the sweep terminally abandons it before the
        // store's NamedRead eligibility can return it. Automatic polling
        // below still has its own stale cutoff, and the sweep quarantines
        // every other stale pending row before that automatic drain.
        // cas-d047 (GH #69): a freshly spawned worker must never be handed a
        // months-old item addressed to a recycled name. The daemon sweeps
        // these too, but a worker can poll in a session with no daemon tick
        // yet (or none at all), so quarantine on the read path as well — the
        // store keeps the row and its forensics, it just stops being
        // deliverable, and every withheld row is named in the log.
        match queue.expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS) {
            Ok(stale) => {
                for row in &stale {
                    tracing::warn!(
                        target: "cas::coordination",
                        stage = "stale_quarantine",
                        prompt_id = row.id,
                        source = %row.source,
                        target_agent = %row.target,
                        created_at = %row.created_at.to_rfc3339(),
                        age_secs = (chrono::Utc::now() - row.created_at).num_seconds(),
                        recipient = %recipient,
                        "cas-d047: withheld stale queue item from inbox delivery"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    target: "cas::coordination",
                    stage = "stale_quarantine",
                    %error,
                    "cas-d047: stale queue sweep failed; stale rows remain filtered out of this poll"
                );
            }
        }
        for alias in &aliases {
            let remaining = limit.saturating_sub(messages.len());
            if remaining == 0 {
                break;
            }
            let found = queue
                .poll_unseen_for_recipient(alias, factory_session.as_deref(), remaining)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to poll recipient inbox: {error}"),
                    )
                })?;
            for row in found {
                // A broadcast comes back from BOTH aliases; handing it to the
                // caller twice in one response is the duplicate this task must
                // not create while removing the cross-turn one.
                if messages.iter().any(|existing| existing.id == row.id) {
                    continue;
                }
                messages.push(row);
            }
        }
        // Retire every polled row for the whole identity, so the turn-start
        // hook does not re-inject what this poll just handed over.
        crate::harness_policy::mirror_receipts_across_aliases(&*queue, &messages, &aliases);

        if messages.is_empty() {
            return Ok(Self::success(format!("No unread messages for {recipient}")));
        }

        // cas-99d2 (GH #127): a row the daemon already handed to this
        // recipient's transport is not new mail, and the poll used to render it
        // byte-identically with no way to tell. Classify each row before
        // rendering: withhold one whose solicited transition already happened,
        // and mark the rest as repeats.
        let task_store = crate::store::open_task_store_local(&self.inner.cas_root).ok();
        let mut rendered = 0usize;
        // Every withholding path below follows one policy: first identify the
        // typed action the row requests, then require fresh positive evidence
        // that action is moot. Missing/unreadable state delivers. A withheld
        // row is always retained here with its notification id and an
        // operator-readable reason; no suppression may disappear silently.
        let mut withheld: Vec<(i64, String)> = Vec::new();
        let mut shown_redeliveries: Vec<i64> = Vec::new();
        let mut sent_in_full: Vec<i64> = Vec::new();
        let mut rendered_named: Vec<i64> = Vec::new();
        // cas-098d (GH #904): older transport deliveries are claimed and named,
        // not replayed.
        let mut replays: Vec<(i64, String)> = Vec::new();
        let now = chrono::Utc::now();
        let mut body = String::new();
        for message in &messages {
            match crate::qa_post_release::batch_notice_deliverable(&self.inner.cas_root, queue.as_ref(), message) {
                Ok(true) => {}
                Ok(false) => {
                    withheld.push((message.id, "Batch notice superseded by current ownership or evidence".into()));
                    continue;
                }
                Err(error) => {
                    withheld.push((message.id, format!("Batch notice awaits revalidation: {error}")));
                    continue;
                }
            }
            if message.reference_only {
                body.push_str(&format!("**[{}] From: {}**\n{}\n\n", message.id, message.source, message.prompt));
                rendered += 1;
                continue;
            }

            // A supervisor can claim a queue row directly through inbox_poll,
            // bypassing the daemon's transport-time check. Re-run the exact
            // merge-request predicate here so an invalidated delivery anchor
            // cannot become actionable merely because this is the first
            // delivery surface the supervisor used.
            let stale_merge_request = crate::prompt_revalidation::parse_merge_request_envelope(
                &message.prompt,
            )
            .and_then(|envelope| {
                let store = task_store.as_ref()?;
                let task = store.get(&envelope.task_id).ok()?;
                use crate::tools::core::task::repo_context::resolve_repo_context;
                let repo_root = task
                    .deliverables
                    .work_target
                    .as_ref()
                    .and_then(|work_target| {
                        resolve_repo_context(&self.inner.cas_root, work_target).ok()
                    })
                    .map(|repo| repo.repo_root)
                    .unwrap_or_else(|| {
                        self.inner
                            .cas_root
                            .parent()
                            .unwrap_or(&self.inner.cas_root)
                            .to_path_buf()
                    });
                let git = crate::prompt_revalidation::revalidate_merge_request(
                    &repo_root,
                    &envelope.branch_tip,
                    &envelope.target_branch,
                );
                (!matches!(
                    crate::prompt_revalidation::merge_request_delivery_decision(
                        Some(&task),
                        &envelope,
                        &git,
                    ),
                    crate::prompt_revalidation::MergeRequestDelivery::Deliver
                ))
                .then_some(envelope.task_id)
            });
            if let Some(task_id) = stale_merge_request {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "inbox_withheld_stale_merge_request",
                    prompt_id = message.id,
                    recipient = %recipient,
                    task_id = %task_id,
                    "withheld a merge request whose delivery anchor no longer holds at inbox pop"
                );
                withheld.push((
                    message.id,
                    format!("merge request for {task_id}, no longer current against task/Git state"),
                ));
                continue;
            }

            // Lifecycle rows have the same direct-poll bypass. In particular,
            // a queued MERGE REQUIRED relay must not survive request_changes,
            // cancel, reset, or a completed merge merely because no daemon
            // tick ran before the supervisor polled.
            let lifecycle_task = crate::prompt_revalidation::parse_lifecycle_envelope(
                &message.prompt,
            )
            .and_then(|envelope| {
                task_store
                    .as_ref()
                    .and_then(|store| store.get(&envelope.task_id).ok())
            });
            let stale_lifecycle = withhold_lifecycle_at_inbox_pop(
                message,
                named.contains(&message.id),
                lifecycle_task.as_ref(),
            );
            if stale_lifecycle {
                let task_id = crate::prompt_revalidation::parse_lifecycle_envelope(&message.prompt)
                    .map(|envelope| envelope.task_id)
                    .unwrap_or_default();
                tracing::info!(
                    target: "cas::coordination",
                    stage = "inbox_withheld_stale_merge_relay",
                    prompt_id = message.id,
                    recipient = %recipient,
                    task_id = %task_id,
                    "withheld a stale lifecycle relay at inbox pop"
                );
                withheld.push((
                    message.id,
                    format!("lifecycle relay for {task_id}, superseded by current task state"),
                ));
                continue;
            }
            let solicited_task = if match queue.is_abandonment_recovery(message.id) {
                Ok(recovery) => recovery,
                Err(error) => {
                    tracing::warn!(prompt_id = message.id, %error, "could not classify abandonment recovery");
                    false
                }
            } {
                None
            } else {
                assignment_solicited_task_id(&message.prompt)
            };
            let stale_assignment = match (&solicited_task, task_store.as_ref()) {
                (Some(task_id), Some(store)) => store.get(task_id).ok().and_then(|task| {
                    assignment_stale_task(
                        &message.prompt,
                        task.status,
                        task.assignee.as_deref(),
                        &recipient,
                    )
                }),
                _ => None,
            };
            if let Some((task_id, status)) = stale_assignment {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "inbox_withheld_stale_assignment",
                    prompt_id = message.id,
                    recipient = %recipient,
                    task_id = %task_id,
                    status = %status,
                    "cas-7c1a: withheld a queued assignment whose task state makes its start instruction stale"
                );
                withheld.push((
                    message.id,
                    format!("assignment for {task_id}, task status {status}; start instruction no longer current"),
                ));
                continue;
            }
            // The transition an assignment solicits: the ADDRESSED recipient
            // started that task. `assignee` must match — another worker
            // starting the task says nothing about whether this recipient ever
            // saw the message.
            let solicited_action_observed = match (&solicited_task, task_store.as_ref()) {
                (Some(task_id), Some(store)) => store
                    .get(task_id)
                    .ok()
                    .map(|task| {
                        task.status != cas_types::TaskStatus::Open
                            && task
                                .assignee
                                .as_deref()
                                .is_some_and(|assignee| assignee.eq_ignore_ascii_case(&recipient))
                    })
                    .unwrap_or(false),
                _ => false,
            };
            let mut redelivery = inbox_redelivery_decision(
                message.processed_at.is_some(),
                solicited_action_observed,
            );
            // cas-bfef: a hook that showed only a wake line wrote the same
            // receipt as one that showed the body. This poll is the body's
            // first showing; the next one is the replay.
            if redelivery == InboxRedelivery::MarkRedelivery
                && queue
                    .take_wake_line_only(message.id, &aliases)
                    .unwrap_or_else(|error| {
                        tracing::warn!(prompt_id = message.id, %error, "cas-bfef: could not read the wake-line-only mark");
                        false
                    })
            {
                redelivery = InboxRedelivery::FirstDelivery;
            }
            match redelivery {
                InboxRedelivery::WithholdConsumed => {
                    let task_id = solicited_task.unwrap_or_default();
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "inbox_withheld_consumed",
                        prompt_id = message.id,
                        recipient = %recipient,
                        task_id = %task_id,
                        "cas-99d2: withheld an already-delivered assignment whose solicited \
                         task start is already recorded for this recipient"
                    );
                    withheld.push((
                        message.id,
                        format!("assignment for {task_id}, task no longer open for this recipient"),
                    ));
                    continue;
                }
                InboxRedelivery::MarkRedelivery
                    if !named.contains(&message.id)
                        && inbox_row_is_stale_replay(
                        message.processed_at,
                        recipient_had_delivery(
                            queue
                                .message_delivery_report(message.id)
                                .ok()
                                .flatten()
                                .as_ref(),
                        ),
                        now,
                    ) =>
                {
                    let age_mins = message
                        .processed_at
                        .map(|at| (now - at).num_minutes())
                        .unwrap_or_default();
                    replays.push((message.id, format!("delivered {age_mins} min ago")));
                    continue;
                }
                // GH #1799: a body too long for any hook went whole in the
                // transport's own copy (`claude_teams_inbox_text`), which shows
                // at the recipient's next turn boundary. A poll right after the
                // wake names it instead of paying for the body twice.
                InboxRedelivery::MarkRedelivery
                    if !cas_store::fits_hook_surface(&message.prompt)
                        && message.processed_at.is_some_and(|at| {
                            (now - at).num_seconds() <= INBOX_REPLAY_AFTER_SECS
                        }) =>
                {
                    sent_in_full.push(message.id);
                    body.push_str(&format!(
                        "**[{}] From: {} — sent in full (not repeated here)**\nSummary: {}\n\
                         Its full text was handed to you as its own message at {}; it shows at \
                         your next turn boundary. If it hasn't arrived after {} minutes, \
                         inbox_poll notification_id={} shows it.\n\n",
                        message.id,
                        message.source,
                        message.summary.as_deref().unwrap_or("(no summary)"),
                        message.processed_at.map(|at| at.to_rfc3339()).unwrap_or_default(),
                        INBOX_REPLAY_AFTER_SECS / 60,
                        message.id,
                    ));
                }
                InboxRedelivery::MarkRedelivery => {
                    // cas-6ccb: shown again in full here; no third showing.
                    shown_redeliveries.push(message.id);
                    body.push_str(&format!(
                        "**[{}] From: {} — {INBOX_REDELIVERY_MARKER} (already delivered {})**\n\
                        Summary: {}\n{}\n{}Message: {}\n\n",
                        message.id,
                        message.source,
                        message
                            .processed_at
                            .map(|at| at.to_rfc3339())
                            .unwrap_or_else(|| "earlier".to_string()),
                        message.summary.as_deref().unwrap_or("(no summary)"),
                        queued_message_provenance(message),
                        inbox_body_framing(&self.inner.cas_root, queue.as_ref(), message),
                        message.prompt,
                    ));
                }
                InboxRedelivery::FirstDelivery => {
                    body.push_str(&format!(
                        "**[{}] From: {}**\nSummary: {}\n{}\n{}Message: {}\n\n",
                        message.id,
                        message.source,
                        message.summary.as_deref().unwrap_or("(no summary)"),
                        first_message_provenance(message),
                        inbox_body_framing(&self.inner.cas_root, queue.as_ref(), message),
                        message.prompt,
                    ));
                }
            }
            rendered += 1;
            if named.contains(&message.id) && !sent_in_full.contains(&message.id) {
                rendered_named.push(message.id);
            }
        }
        // cas-6ccb (GH #1215): a row this poll withheld as no longer current, or
        // named without replaying it, is settled now, so the next turn's
        // repeat of unacknowledged polled rows never brings back its body.
        // No ack and no stage change: the recipient confirmed none of these.
        let settled: Vec<(i64, String)> = withheld
            .iter()
            .map(|(id, reason)| (*id, format!("withheld by inbox_poll: {reason}")))
            .chain(replays.iter().map(|(id, what)| {
                (*id, format!("not replayed by inbox_poll: {what}"))
            }))
            .chain(shown_redeliveries.iter().map(|id| {
                (*id, cas_store::POLL_REDELIVERY_BODY_RENDERED.to_string())
            }))
            .chain(sent_in_full.iter().map(|id| {
                (*id, "named by inbox_poll; the transport carried the full body".to_string())
            }))
            // A named read explicitly requested this full body. Do not inject
            // the batch-poll recovery repeat; this settles rendering only,
            // never an acknowledgement or subsequent model action.
            .chain(rendered_named.iter().map(|id| {
                (*id, cas_store::POLL_NAMED_BODY_RENDERED.to_string())
            }))
            .collect();
        if let Err(error) = queue.settle_polled_rows(&aliases, &settled) {
            tracing::warn!(
                target: "cas::coordination",
                recipient = %recipient,
                %error,
                "cas-6ccb: could not settle withheld inbox rows; they may be repeated once"
            );
        }

        let mut output = if rendered == 0 {
            format!("No unread messages for {recipient}")
        } else {
            format!("Pulled {rendered} unread message(s)")
        };
        if !withheld.is_empty() {
            output.push_str(&format!(
                "\n{} withheld: {}",
                withheld.len(),
                withheld
                    .iter()
                    .map(|(id, reason)| format!("{id} ({reason})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !replays.is_empty() {
            output.push_str(&format!(
                "\nNot replayed: {}",
                replays
                    .iter()
                    .map(|(id, what)| format!("{id} ({what})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !body.is_empty() {
            output.push_str("\n\n");
            output.push_str(&body);
        }

        Ok(Self::success(output))
    }

    pub(in crate::tools::service) fn message_ack(
        &self,
        id: Option<i64>,
        ids: Option<Vec<i64>>,
    ) -> Result<CallToolResult, McpError> {
        let ids = match (id, ids) {
            (Some(id), None) => return self.acknowledge_one(id),
            (None, Some(ids)) if !ids.is_empty() && ids.iter().all(|id| *id > 0) => ids,
            _ => return Err(Self::error(ErrorCode::INVALID_PARAMS,
                "message_ack requires notification_id or a nonempty notification_ids array of positive IDs")),
        };
        // Each lane commits its own receipt. On failure, name the completed
        // prefix so a caller can retry without guessing which IDs remain.
        let mut acknowledged = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if seen.insert(id) {
                self.acknowledge_one(id).map_err(|error| Self::error(error.code,
                    format!("Stopped at {id} after acknowledging {acknowledged:?}. {}", error.message)))?;
                acknowledged.push(id);
            }
        }
        Ok(Self::success(format!("Acknowledged by this session (explicit_ack): {acknowledged:?}")))
    }

    fn acknowledge_one(&self, notification_id: i64) -> Result<CallToolResult, McpError> {
        use crate::store::open_prompt_queue_store;

        let agent_id = self.inner.get_agent_id().map_err(|_| Self::error(
            ErrorCode::INVALID_REQUEST, "message_ack requires a registered agent identity"))?;
        let agent = self.inner.open_agent_store()?.get(&agent_id)
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error.to_string()))?;
        let supervisor = agent.role == cas_types::AgentRole::Supervisor;
        let aliases = crate::harness_policy::inbox_aliases(&agent.name, supervisor);

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open prompt queue: {error}"),
            )
        })?;

        // Durable IDs and prompt IDs overlap. Only the owning supervisor
        // resolves the durable lane. A foreign notice also rules out using
        // the historical source marker to confirm its linked prompt.
        if supervisor {
            let durable = crate::store::open_supervisor_queue_store(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            let notice = durable.get(notification_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            if let Some(notice) = notice {
                if notice.supervisor_id == agent_id
                    && let Some(linked) = super::super::supervisor_queue::ack_linked_notice(
                        &self.inner.cas_root, durable.as_ref(), &notice,
                    ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?
                {
                    let detail = linked.prompt_id.map(|id| format!(" (linked message_id: {id})"))
                        .unwrap_or_else(|| " (linked prompt already terminal or absent)".to_string());
                    return Ok(Self::success(format!(
                        "Lifecycle message {notification_id} acknowledged across durable and prompt queues{detail}; exact-notification redelivery is now terminal."
                    )));
                }
            } else if let Some(prompt_id) = queue.ack_lifecycle_wake(
                notification_id, &agent.name, agent.factory_session.as_deref(),
            ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))? {
                return Ok(Self::success(format!(
                    "Lifecycle relay {notification_id} acknowledged (prompt message_id: {prompt_id}); it will no longer replay in worker_status."
                )));
            }
        }

        queue.acknowledge_for_recipients(notification_id, &aliases, None).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to acknowledge message: {error}"),
            )
        })?;

        // cas-85fd/cas-dcf2: a reply after an inbox drain is intentionally
        // only `assumed_seen`, so it cannot release an urgent-stop halt. An
        // explicit acknowledgement of the *bound* urgent is the authoritative
        // receipt instead. Release no other (including newer) halt.
        use crate::tools::core::task::lifecycle::stale_close_guard::{
            clear_halt_metadata, halt_prompt_id,
        };
        if let Ok(agent_id) = self.inner.get_agent_id()
            && let Ok(agent_store) = self.inner.open_agent_store()
            && let Ok(mut agent) = agent_store.get(&agent_id)
            && halt_prompt_id(&agent.metadata) == Some(notification_id)
            && matches!(
                queue.message_status(notification_id),
                Ok(Some(cas_store::MessageStatus::Confirmed))
            )
        {
            let read = agent.clone();
            clear_halt_metadata(&mut agent.metadata);
            if let Err(error) = agent_store.update_if_current(&read, &agent) {
                tracing::warn!(
                    agent_id = %agent_id,
                    prompt_id = notification_id,
                    error = %error,
                    "could not release explicitly acknowledged urgent halt"
                );
            }
        }

        // cas-45c4 (GH #102): say what an ack actually proves. It is the
        // caller's claim that it received this message — not evidence Cassy
        // observed the content being surfaced, and not a guarantee for anyone
        // else's copy of a broadcast.
        Ok(Self::success(format!(
            "Message {notification_id} acknowledged by this session (confirmation_source: \
             explicit_ack). This records YOUR claim to have received it; Cassy does not \
             independently observe that the content was surfaced. Use message_status to see \
             transport handoff, wake/reaction observations, and confirmation provenance \
             separately."
        )))
    }
}
