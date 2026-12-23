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
                            && cas_types::task_assignee_matches(
                                task.assignee.as_deref(), agent_id.as_deref().unwrap_or_default(), &recipient,
                            )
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
                // cas-02e81c1a: a body typed into the pane has no such copy;
                // a poll for it means it did not arrive.
                InboxRedelivery::MarkRedelivery
                    if !cas_store::fits_hook_surface(&message.prompt)
                        && !queue
                            .message_delivery_report(message.id)
                            .ok()
                            .flatten()
                            .and_then(|report| report.wake_attempt_detail)
                            .is_some_and(|detail| detail.starts_with(cas_store::PANE_DELIVERY_DETAIL_PREFIX))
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
        let agent_store = self.inner.open_agent_store()?;
        let agent = agent_store.get(&agent_id)
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error.to_string()))?;
        let supervisor = agent.role == cas_types::AgentRole::Supervisor;
        let aliases = crate::harness_policy::inbox_aliases(&agent.name, supervisor);

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open prompt queue: {error}"),
            )
        })?;

        if supervisor {
            let durable = crate::store::open_supervisor_queue_store(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            let notice = durable.get(notification_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            match notice {
                Some(notice) => {
                    let owned = super::super::supervisor_queue::durable_notice_owned_by_supervisor(
                        &self.inner.cas_root,
                        agent_store.as_ref(),
                        &notice,
                        &agent,
                    )
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?;
                    if owned {
                        if let Some(mut linked) = super::super::supervisor_queue::ack_linked_notice(
                            &self.inner.cas_root,
                            durable.as_ref(),
                            &notice,
                        )
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?
                        {
                            if linked.prompt_id.is_none() {
                                linked.prompt_id = queue
                                    .ack_lifecycle_wake(
                                        notification_id,
                                        &agent.name,
                                        agent.factory_session.as_deref(),
                                    )
                                    .map_err(|error| {
                                        Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())
                                    })?;
                            }
                            let detail = linked
                                .prompt_id
                                .map(|id| format!(" (linked message_id: {id})"))
                                .unwrap_or_else(|| {
                                    " (linked prompt already terminal or absent)".to_string()
                                });
                            return Ok(Self::success(format!(
                                "Lifecycle message {notification_id} acknowledged across durable and prompt queues{detail}; exact-notification redelivery is now terminal."
                            )));
                        }
                        if let Some(prompt_id) = queue
                            .ack_lifecycle_wake(
                                notification_id,
                                &agent.name,
                                agent.factory_session.as_deref(),
                            )
                            .map_err(|error| {
                                Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())
                            })?
                        {
                            if notice.processed_at.is_none() {
                                durable.ack(notification_id).map_err(|error| {
                                    Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())
                                })?;
                            }
                            return Ok(Self::success(format!(
                                "Lifecycle message {notification_id} acknowledged across durable and prompt queues (linked message_id: {prompt_id}); exact-notification redelivery is now terminal."
                            )));
                        }
                    }
                }
                None => {
                    if let Some(prompt_id) = queue
                        .ack_lifecycle_wake(
                            notification_id,
                            &agent.name,
                            agent.factory_session.as_deref(),
                        )
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                    {
                        return Ok(Self::success(format!(
                            "Lifecycle relay {notification_id} acknowledged (prompt message_id: {prompt_id}); it will no longer replay in worker_status."
                        )));
                    }
                }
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

#[cfg(test)]
mod message_ack_tests {
    use super::*;
    use crate::store::{
        NotificationPriority, open_agent_store, open_prompt_queue_store,
        open_supervisor_queue_store,
    };
    use cas_store::{EnqueueIdempotentResult, MessageStatus};
    use cas_types::{Agent, AgentRole, AgentStatus};

    fn register_agent(
        cas_root: &std::path::Path,
        id: &str,
        name: &str,
        role: AgentRole,
        status: AgentStatus,
        factory_session: Option<&str>,
    ) -> Agent {
        let mut agent = Agent::new_with_role(id.to_string(), name.to_string(), role);
        agent.status = status;
        agent.factory_session = factory_session.map(str::to_string);
        open_agent_store(cas_root)
            .expect("agent store")
            .register(&agent)
            .expect("register agent");
        agent
    }

    fn service_for(cas_root: &std::path::Path, agent_id: &str) -> CasService {
        let core = crate::server::CasCore::with_daemon(cas_root.to_path_buf(), None, None);
        core.set_agent_id_for_testing(agent_id.to_string());
        CasService::new(core, #[cfg(feature = "mcp-proxy")] None)
    }

    fn enqueue_idempotent_id(
        queue: &dyn cas_store::PromptQueueStore,
        source: &str,
        target: &str,
        prompt: &str,
        session: Option<&str>,
        dedupe_key: &str,
    ) -> i64 {
        match queue
            .enqueue_idempotent(
                source,
                target,
                prompt,
                session,
                Some(source),
                Some(NotificationPriority::High),
                dedupe_key,
                None,
            )
            .expect("enqueue idempotent")
        {
            EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
        }
    }

    #[test]
    fn non_9_kind_attention_and_unmapped_durable_relays_ack_both_lanes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).expect("cas root");
        let sup = register_agent(
            &cas_root,
            "sup-active",
            "lead",
            AgentRole::Supervisor,
            AgentStatus::Active,
            Some("sess-1"),
        );
        let queue = open_prompt_queue_store(&cas_root).expect("prompt queue");
        let durable = open_supervisor_queue_store(&cas_root).expect("supervisor queue");

        let colliding_ordinary = queue
            .enqueue_with_session("worker-1", "lead", "unrelated ordinary message", "sess-1")
            .expect("ordinary prompt");
        assert_eq!(colliding_ordinary, 1);

        let stalled_id = durable
            .notify(
                &sup.id,
                "supervisor_stalled",
                r#"{"kind":"supervisor_stalled","factory_session":"sess-1"}"#,
                NotificationPriority::High,
            )
            .expect("supervisor_stalled durable");
        assert_eq!(stalled_id, 1);
        let stalled_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-attention:{stalled_id}"),
            "lead",
            "<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"1\">stalled</worker-attention>",
            Some("sess-1"),
            &format!("worker-attention-outbox:{stalled_id}"),
        );

        let expired_id = durable
            .notify(
                &sup.id,
                "verification_dispatch_expired",
                r#"{"kind":"verification_dispatch_expired","factory_session":"sess-1"}"#,
                NotificationPriority::High,
            )
            .expect("verification_dispatch_expired durable");
        let expired_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-attention:{expired_id}"),
            "lead",
            "<worker-attention kind=\"verification_dispatch_expired\" worker=\"supervisor\" notification_id=\"2\">expired</worker-attention>",
            Some("sess-1"),
            &format!("worker-attention-outbox:{expired_id}"),
        );

        let ejected_id = durable
            .notify(
                &sup.id,
                "merge_queue_ejected",
                r#"{"kind":"merge_queue_ejected","worker":"w1"}"#,
                NotificationPriority::High,
            )
            .expect("merge_queue_ejected durable");
        let ejected_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-attention:{ejected_id}"),
            "lead",
            "<worker-attention kind=\"merge_queue_ejected\" worker=\"w1\" notification_id=\"3\">ejected</worker-attention>",
            Some("sess-1"),
            &format!("merge-queue-ejection-outbox:{ejected_id}"),
        );

        let unmapped_id = durable
            .notify(
                &sup.id,
                "integration_sweep_custom",
                r#"{"factory_session":"sess-1"}"#,
                NotificationPriority::High,
            )
            .expect("unmapped durable");
        let unmapped_prompt = queue
            .enqueue_with_session(
                &format!("lifecycle-wake:integration:{unmapped_id}"),
                "lead",
                "custom integration relay",
                "sess-1",
            )
            .expect("unmapped prompt");

        let service = service_for(&cas_root, &sup.id);
        service
            .message_ack(Some(stalled_id), None)
            .expect("single ack supervisor_stalled");
        service
            .message_ack(None, Some(vec![expired_id, ejected_id, unmapped_id]))
            .expect("batch ack remaining attention and unmapped relays");

        for (durable_id, prompt_id) in [
            (stalled_id, stalled_prompt),
            (expired_id, expired_prompt),
            (ejected_id, ejected_prompt),
            (unmapped_id, unmapped_prompt),
        ] {
            assert!(
                durable
                    .get(durable_id)
                    .expect("durable get")
                    .expect("durable row")
                    .processed_at
                    .is_some(),
                "durable row {durable_id} must be acknowledged"
            );
            assert_eq!(
                queue.message_status(prompt_id).expect("prompt status"),
                Some(MessageStatus::Confirmed),
                "linked prompt {prompt_id} for durable row {durable_id} must be confirmed"
            );
        }

        assert_ne!(
            queue
                .message_status(colliding_ordinary)
                .expect("ordinary status"),
            Some(MessageStatus::Confirmed),
            "colliding ordinary prompt must remain unconfirmed"
        );
    }

    #[test]
    fn respawned_and_same_name_successor_supervisor_acks_predecessor_durable_relay() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).expect("cas root");
        let pred_shutdown = register_agent(
            &cas_root,
            "pred-shutdown",
            "lead",
            AgentRole::Supervisor,
            AgentStatus::Shutdown,
            Some("sess-1"),
        );
        let pred_stale = register_agent(
            &cas_root,
            "pred-stale",
            "old-lead",
            AgentRole::Supervisor,
            AgentStatus::Stale,
            Some("sess-1"),
        );
        let other_ended = register_agent(
            &cas_root,
            "other-ended",
            "other-lead",
            AgentRole::Supervisor,
            AgentStatus::Shutdown,
            Some("sess-other"),
        );
        let successor = register_agent(
            &cas_root,
            "succ-active",
            "lead",
            AgentRole::Supervisor,
            AgentStatus::Active,
            Some("sess-1"),
        );

        let queue = open_prompt_queue_store(&cas_root).expect("prompt queue");
        let durable = open_supervisor_queue_store(&cas_root).expect("supervisor queue");

        let colliding_ordinary = queue
            .enqueue_with_session("worker-1", "lead", "ordinary message for successor", "sess-1")
            .expect("ordinary prompt");
        assert_eq!(colliding_ordinary, 1);

        let other_factory_notice = durable
            .notify(
                &other_ended.id,
                "worker_died",
                r#"{"worker_name":"w-other","factory_session":"sess-other"}"#,
                NotificationPriority::Critical,
            )
            .expect("other factory durable");
        assert_eq!(other_factory_notice, 1);
        let other_factory_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-died:{other_factory_notice}"),
            "supervisor",
            "other factory worker died",
            Some("sess-other"),
            &format!("worker-died-outbox:{other_factory_notice}"),
        );

        let same_name_notice = durable
            .notify(
                &pred_shutdown.id,
                "task_lifecycle",
                r#"{"supervisor_name":"lead","factory_session":"sess-old"}"#,
                NotificationPriority::High,
            )
            .expect("same-name predecessor durable");
        let same_name_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:{same_name_notice}"),
            "lead",
            "lifecycle relay recovered for same-name successor",
            Some("sess-1"),
            &format!("lifecycle-outbox:{same_name_notice}"),
        );

        let same_session_notice = durable
            .notify(
                &pred_stale.id,
                "verification_dispatch_expired",
                r#"{"kind":"verification_dispatch_expired","factory_session":"sess-1"}"#,
                NotificationPriority::High,
            )
            .expect("same-session predecessor durable");
        let same_session_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-attention:{same_session_notice}"),
            "old-lead",
            "attention relay from stale predecessor in same session",
            Some("sess-1"),
            &format!("worker-attention-outbox:{same_session_notice}"),
        );

        let linked_prompt_only_notice = durable
            .notify(
                "unregistered-pred",
                "worker_died",
                r#"{"worker_name":"lost-worker"}"#,
                NotificationPriority::Critical,
            )
            .expect("unregistered predecessor durable");
        let linked_prompt_only_prompt = enqueue_idempotent_id(
            queue.as_ref(),
            &format!("lifecycle-wake:worker-died:{linked_prompt_only_notice}"),
            "lead",
            "worker died relay delivered to successor",
            Some("sess-1"),
            &format!("worker-died-outbox:{linked_prompt_only_notice}"),
        );

        let service = service_for(&cas_root, &successor.id);
        service
            .message_ack(
                None,
                Some(vec![
                    colliding_ordinary,
                    same_name_notice,
                    same_session_notice,
                    linked_prompt_only_notice,
                ]),
            )
            .expect("successor batch ack");

        assert_eq!(
            queue
                .message_status(colliding_ordinary)
                .expect("ordinary status"),
            Some(MessageStatus::Confirmed),
            "successor must confirm its own ordinary prompt when colliding notice belongs to another ended factory"
        );
        assert!(
            durable
                .get(other_factory_notice)
                .expect("other durable get")
                .expect("other durable row")
                .processed_at
                .is_none(),
            "other ended factory durable notice must remain untouched"
        );
        assert_ne!(
            queue
                .message_status(other_factory_prompt)
                .expect("other prompt status"),
            Some(MessageStatus::Confirmed),
            "other ended factory linked prompt must remain untouched"
        );

        for (durable_id, prompt_id) in [
            (same_name_notice, same_name_prompt),
            (same_session_notice, same_session_prompt),
            (linked_prompt_only_notice, linked_prompt_only_prompt),
        ] {
            assert!(
                durable
                    .get(durable_id)
                    .expect("durable get")
                    .expect("durable row")
                    .processed_at
                    .is_some(),
                "predecessor durable row {durable_id} must be acknowledged by successor"
            );
            assert_eq!(
                queue.message_status(prompt_id).expect("prompt status"),
                Some(MessageStatus::Confirmed),
                "predecessor linked prompt {prompt_id} must be confirmed by successor"
            );
        }
    }

    #[test]
    fn other_live_supervisor_durable_notice_with_colliding_prompt_id_stays_untouched() {
        for owner_status in [AgentStatus::Active, AgentStatus::Idle] {
            let temp = tempfile::tempdir().expect("tempdir");
            let cas_root = temp.path().join(".cas");
            std::fs::create_dir_all(&cas_root).expect("cas root");

            let live_owner = register_agent(
                &cas_root,
                "live-owner-sup",
                "owner-sup",
                AgentRole::Supervisor,
                owner_status,
                None,
            );
            let other_sup = register_agent(
                &cas_root,
                "other-live-sup",
                "reader-sup",
                AgentRole::Supervisor,
                AgentStatus::Active,
                None,
            );
            let worker = register_agent(
                &cas_root,
                "worker-caller",
                "reader-worker",
                AgentRole::Worker,
                AgentStatus::Active,
                None,
            );

            let queue = open_prompt_queue_store(&cas_root).expect("prompt queue");
            let durable = open_supervisor_queue_store(&cas_root).expect("supervisor queue");

            let other_sup_ordinary_1 = queue
                .enqueue("worker-a", &other_sup.name, "ordinary message 1 for other supervisor")
                .expect("other sup ordinary 1");
            let other_sup_ordinary_2 = queue
                .enqueue("worker-b", &other_sup.name, "ordinary message 2 for other supervisor")
                .expect("other sup ordinary 2");
            let worker_ordinary = queue
                .enqueue("supervisor", &worker.name, "ordinary message for worker")
                .expect("worker ordinary");
            assert_eq!(other_sup_ordinary_1, 1);
            assert_eq!(other_sup_ordinary_2, 2);
            assert_eq!(worker_ordinary, 3);

            let owner_notice_1 = durable
                .notify(
                    &live_owner.id,
                    "supervisor_stalled",
                    r#"{"kind":"supervisor_stalled"}"#,
                    NotificationPriority::High,
                )
                .expect("owner durable 1");
            let owner_notice_2 = durable
                .notify(
                    &live_owner.id,
                    "custom_unmapped_relay",
                    "{}",
                    NotificationPriority::High,
                )
                .expect("owner durable 2");
            let owner_notice_3 = durable
                .notify(
                    &live_owner.id,
                    "worker_died",
                    r#"{"worker_name":"lost-worker"}"#,
                    NotificationPriority::Critical,
                )
                .expect("owner durable 3");
            assert_eq!(owner_notice_1, 1);
            assert_eq!(owner_notice_2, 2);
            assert_eq!(owner_notice_3, 3);

            let owner_prompt_1 = enqueue_idempotent_id(
                queue.as_ref(),
                &format!("lifecycle-wake:worker-attention:{owner_notice_1}"),
                "supervisor",
                "owner attention relay",
                None,
                &format!("worker-attention-outbox:{owner_notice_1}"),
            );
            let owner_prompt_2 = queue
                .enqueue(
                    &format!("lifecycle-wake:integration:{owner_notice_2}"),
                    "supervisor",
                    "owner unmapped lifecycle relay",
                )
                .expect("owner prompt 2");
            let owner_prompt_3 = enqueue_idempotent_id(
                queue.as_ref(),
                &format!("lifecycle-wake:worker-died:{owner_notice_3}"),
                "supervisor",
                "owner worker died relay",
                None,
                &format!("worker-died-outbox:{owner_notice_3}"),
            );

            service_for(&cas_root, &other_sup.id)
                .message_ack(None, Some(vec![other_sup_ordinary_1, other_sup_ordinary_2]))
                .expect("other live supervisor acks its own colliding prompts");
            service_for(&cas_root, &worker.id)
                .message_ack(None, Some(vec![worker_ordinary]))
                .expect("worker acks its own colliding prompt");

            for prompt_id in [other_sup_ordinary_1, other_sup_ordinary_2, worker_ordinary] {
                assert_eq!(
                    queue.message_status(prompt_id).expect("caller prompt status"),
                    Some(MessageStatus::Confirmed)
                );
            }
            for (durable_id, prompt_id) in [
                (owner_notice_1, owner_prompt_1),
                (owner_notice_2, owner_prompt_2),
                (owner_notice_3, owner_prompt_3),
            ] {
                assert!(
                    durable
                        .get(durable_id)
                        .expect("owner durable get")
                        .expect("owner durable row")
                        .processed_at
                        .is_none(),
                    "live ({owner_status}) supervisor durable row {durable_id} must stay untouched"
                );
                assert_ne!(
                    queue.message_status(prompt_id).expect("owner prompt status"),
                    Some(MessageStatus::Confirmed),
                    "live ({owner_status}) supervisor linked prompt {prompt_id} must stay untouched"
                );
            }
        }
    }
}
