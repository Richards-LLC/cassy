use super::{
    recipient_receipt_narrative, recipient_transport_warning, recipient_verdict,
    wake_attempt_narrative,
};
use crate::tools::service::imports::*;

impl CasService {
    pub(in crate::tools::service) async fn message_status_query(
        &self,
        req: AgentRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::open_prompt_queue_store;

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open prompt queue: {error}"),
            )
        })?;
        // cas-cd0f (GH #2187): a send answered IN_PROGRESS at its deadline is
        // reconciled by its continuation id, never by resending it.
        if req.notification_id.is_none()
            && let Some(id) = req.id.as_deref().map(str::trim)
                .filter(|id| id.starts_with(crate::tools::service::server_handler::SEND_CONTINUATION_PREFIX))
        {
            return crate::tools::service::server_handler::send_continuation_status(&self.inner.cas_root, id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error));
        }
        let notification_id = match req.notification_id {
            Some(id) => id,
            None => {
                let Some(given) = req.id.clone().filter(|id| !id.trim().is_empty()) else {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "notification_id required for message_status (the prompt queue message ID), \
                         or id=<peer message id> for a message sent to a peer supervisor",
                    ));
                };
                // cas-f9c7: `id` names a message sent to a peer supervisor on
                // another machine; its receipt lives in the Cassy Cloud peer
                // mailbox. cas-6021: a number this queue holds is its own
                // message, answered here rather than as a peer 404.
                // cas-6021 review: a local read error is reported as one,
                // not hidden behind a peer lookup's unrelated failure.
                let local = match given.trim().parse::<i64>() {
                    Ok(id) => queue
                        .message_delivery_report(id)
                        .map_err(|error| {
                            Self::error(
                                ErrorCode::INTERNAL_ERROR,
                                format!("Failed to query message status: {error}"),
                            )
                        })?
                        .map(|_| id),
                    Err(_) => None,
                };
                match local {
                    Some(local) => local,
                    None => return self.peer_message_status(given).await,
                }
            }
        };

        let report = queue
            .message_delivery_report(notification_id)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to query message status: {error}"),
                )
            })?;

        match report {
            Some(mut r) => {
                // The store's only wake observation is the hook receipt.
                let hook_surfaced_at = r.wake_observed_at;
                enrich_report_from_harness_artifact(&self.inner.cas_root, &mut r);
                // cas-893c AC2: `delivered_at` is only transport handoff (the
                // teams-inbox write / PTY inject succeeding). cas-4fb9 adds
                // artifact-backed wake/reaction observations where the
                // recipient harness exposes them; a missing artifact remains
                // `Unobserved`. `confirmed_at` is still the only field that means
                // "the recipient told us it got this" (an explicit
                // `message_ack`), which most recipients never call. So the
                // honest "how long has this been undelivered" clock runs
                // from `enqueued_at` until `confirmed_at`, not until
                // `delivered_at` — a message can sit "delivered" (transport
                // succeeded) but functionally unread for a long time, which
                // is exactly the failure mode this task exists to surface.
                let now = chrono::Utc::now();
                let undelivered_after_secs = if r.confirmed_at.is_none() {
                    Some((now - r.enqueued_at).num_seconds().max(0))
                } else {
                    None
                };

                let mut json_value = serde_json::to_value(&r).unwrap_or_else(|_| {
                    serde_json::json!({
                        "id": r.id,
                        "legacy_status": r.legacy_status,
                        "stage": r.stage,
                    })
                });
                if let Some(obj) = json_value.as_object_mut() {
                    obj.insert(
                        "undelivered_after_secs".to_string(),
                        match undelivered_after_secs {
                            Some(secs) => serde_json::Value::Number(secs.into()),
                            None => serde_json::Value::Null,
                        },
                    );
                }
                let json = serde_json::to_string_pretty(&json_value).unwrap_or_else(|_| {
                    format!(
                        "{{\"id\":{},\"legacy_status\":\"{}\",\"stage\":\"{}\"}}",
                        r.id, r.legacy_status, r.stage
                    )
                });
                let reason = r
                    .pending_reason
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "none".into());
                let undelivered_line = match undelivered_after_secs {
                    Some(secs) => format!(
                        "undelivered_after: {secs}s (not yet confirmed received — \
                         transport handoff succeeding is not the same as the recipient \
                         reading it; escalate if this is climbing and the target is idle)\n"
                    ),
                    // cas-45c4 (GH #102): an ack inferred from a later reply is
                    // evidence the recipient took a turn, NOT that this
                    // message's content was surfaced to it. Reporting both the
                    // same way is what let status claim a confirmation the
                    // recipient never made.
                    None => format!(
                        "undelivered_after: n/a (confirmation_source: {}{})\n",
                        r.confirmation_source,
                        if r.confirmation_source.is_recipient_claim() {
                            " — the recipient's own claim about this message"
                        } else {
                            " — Cassy inferred this from later activity; the recipient never \
                             claimed to have read THIS message"
                        }
                    ),
                };
                // cas-ac7e (GH #130): stage=delivered used to be the writer's
                // unchecked claim about itself. Say out loud when the
                // recipient side cannot corroborate it, instead of reporting
                // "delivered" and leaving the operator to discover from the
                // recipient that nothing arrived.
                let transport_line = recipient_transport_warning(
                    r.stage,
                    &r.target,
                    r.recipient_transport_at.is_some(),
                )
                .unwrap_or("");
                // cas-7a01 (GH #155): `wake: unobserved` used to be a
                // hardcoded constant with no backing column — three incidents
                // read it and learned nothing, because it could not tell "Cassy
                // never nudged this recipient" from "Cassy nudged it and the
                // harness started a turn without surfacing the message".
                // `wake_attempt` is the daemon's own record of which of those
                // happened; `wake` remains recipient-side evidence.
                let wake_attempt_line = wake_attempt_narrative(r.wake_attempt, r.wake);
                let receipt_line = recipient_receipt_narrative(
                    r.recipient_receipt,
                    r.recipient_poll_settled.as_deref(),
                );
                // cas-15f2: a row that no daemon can select used to read
                // "awaiting_delivery" for a full 15 minutes and then flip to
                // abandoned, so the operator watching it had no way to tell
                // "in flight" from "already doomed" — two supervisors waited on
                // exactly this. State the deadline while it is still pending,
                // and say the reason out loud once it is terminal.
                let handoff = if r.stage == cas_store::DeliveryStage::Gated
                    && r.pending_reason == Some(cas_store::PendingReason::GatedNotReady)
                {
                    queue
                        .inbox_handoff_state(notification_id)
                        .map_err(|error| {
                            Self::error(
                                ErrorCode::INTERNAL_ERROR,
                                format!("Failed to query deferred inbox status: {error}"),
                            )
                        })?
                } else {
                    cas_store::InboxHandoffState::NotHeld
                };
                // Commander expires from first selection, and a late receipt
                // can supersede expiry. The agent deadline describes neither.
                let pending_deadline_line = if r.commander_receipt.is_some() {
                    String::new()
                } else {
                    pending_deadline_narrative(
                        r.stage,
                        r.pending_reason,
                        r.pending_detail.as_deref(),
                        undelivered_after_secs,
                        handoff,
                    )
                };
                let factory = crate::config::Config::load(&self.inner.cas_root)
                    .unwrap_or_default()
                    .factory();
                let escalate_after_secs = if r.urgent || r.priority <= 1 {
                    factory.delivery_stalled_priority_secs
                } else {
                    factory.delivery_stalled_normal_secs
                };
                let verdict_line = recipient_verdict(&r, now, escalate_after_secs);
                let agents = crate::store::open_agent_store(&self.inner.cas_root).ok()
                    .and_then(|store| store.list(None).ok()).unwrap_or_default();
                let supervisor = agents.iter().filter(|agent| agent.role == cas_types::AgentRole::Supervisor
                        && if r.target == "supervisor" { agent.factory_session == r.factory_session } else { agent.name == r.target })
                    .max_by_key(|agent| agent.registered_at).map(|agent| agent.name.clone());
                let wake_target = supervisor.clone().unwrap_or_else(|| r.target.clone());
                let wake_cost_line = crate::supervisor_message_wakes::report(&self.inner.cas_root, &wake_target)
                    .unwrap_or_else(|error| format!("directed_message_wake_cost: unavailable ({error})\n"));
                // GH #2949: what the sender asked for, what Cassy did and a
                // later turn's hook showing the row are separate facts.
                let wake_request_line = supervisor.as_deref().and_then(|supervisor| {
                    let row = queue.queued_prompt(notification_id).ok().flatten()?;
                    crate::supervisor_message_wakes::wake_request(&row, supervisor, &agents,
                        |prompt| super::parse_peer_copy(prompt).is_some())
                }).map(|request| format!("wake_request: {request}\n")).unwrap_or_default();
                // Proven passive only when nothing reached the pane or inbox
                // before the hook receipt: the hook stamps transport after it.
                let passive_line = match hook_surfaced_at {
                    Some(at) if r.wake_observed_at == Some(at)
                        && r.wake_attempt != cas_store::WakeAttempt::Fired
                        && r.delivered_at.is_none_or(|delivered| delivered >= at) => {
                        let hold = match r.holding_detail.as_deref().or(r.wake_attempt_detail.as_deref()) {
                            Some(detail) => format!("last recorded hold: {detail}"),
                            None if r.wake_gate_declines > 0 => format!("{} declined wakes", r.wake_gate_declines),
                            None => "no hold, declined wake or wake attempt is recorded".into(),
                        };
                        format!(
                            "passive_surfacing: nothing reached {wake_target} before a later turn's hook showed \
                             this message {}s after it was queued; that turn was not its wake ({hold}).\n",
                            (at - r.enqueued_at).num_seconds().max(0)
                        )
                    }
                    _ => String::new(),
                };
                let headline_status = if r.stage == cas_store::DeliveryStage::Suppressed {
                    r.stage.to_string()
                } else {
                    r.legacy_status.to_string()
                };
                Ok(Self::success(format!(
                    "Message {notification_id} status: {headline_status}\n\
                     {verdict_line}\
                     {wake_cost_line}\
                     stage: {}  pending_reason: {}  wake: {}  wake_attempt: {}  wake_gate_declines: {}  \
                     reaction: {}  confirmation_source: {}\n\
                     {wake_request_line}\
                     {wake_attempt_line}\
                     {passive_line}\
                     {receipt_line}\
                     {transport_line}\
                     {pending_deadline_line}\
                     {undelivered_line}\
                     {json}",
                    r.stage,
                    reason,
                    r.wake,
                    r.wake_attempt,
                    r.wake_gate_declines,
                    r.reaction,
                    r.confirmation_source
                )))
            }
            None => Ok(Self::success(format!(
                "Message {notification_id} not found"
            ))),
        }
    }
}

const CLAUDE_INTERRUPT_CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const CLAUDE_INTERRUPT_CONFIRM_POLL: std::time::Duration = std::time::Duration::from_millis(100);

fn interrupt_delivery_is_observed(report: &cas_store::MessageDeliveryReport) -> bool {
    matches!(
        report.stage,
        cas_store::DeliveryStage::Delivered | cas_store::DeliveryStage::Confirmed
    ) && report.delivered_at.is_some()
        && report.recipient_transport_at.is_some()
}

/// cas-5463 (GH #2275): the daemon holds an urgent row while the recipient
/// has a tool call in flight (cas-73f7). Not a failed interrupt: it surfaces
/// when the call ends, or Cassy interrupts once the hold runs out.
pub(super) fn interrupt_held_for_tool_call(report: &cas_store::MessageDeliveryReport) -> bool {
    report.urgent
        && report.pending_reason == Some(cas_store::PendingReason::AwaitingBusyRecipient)
        && report.pending_detail.as_deref() == Some(cas_notices::timing::URGENT_TOOL_CALL_DETAIL)
}

fn interrupt_delivery_failure(report: &cas_store::MessageDeliveryReport) -> Option<String> {
    report.stage.is_terminal_non_delivery().then(|| {
        format!(
            "delivery reached terminal stage {}{}",
            report.stage,
            report
                .pending_detail
                .as_deref()
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )
    })
}

pub(super) fn interrupt_unconfirmed_message(
    notification_id: i64,
    report: Option<&cas_store::MessageDeliveryReport>,
) -> String {
    let state = report.map_or_else(
        || "no delivery report was readable".to_string(),
        |report| {
            format!(
                "stage={}, wake_attempt={}, recipient_transport={}",
                report.stage,
                report.wake_attempt,
                if report.recipient_transport_at.is_some() {
                    "observed"
                } else {
                    "unobserved"
                }
            )
        },
    );
    format!(
        "Could not confirm Claude interrupt delivery for notification {notification_id} within {}s ({state}). The queue row remains durable for retry, but this call did not silently claim the teammate was interrupted; inspect `coordination action=message_status notification_id={notification_id}` before proceeding.",
        CLAUDE_INTERRUPT_CONFIRM_TIMEOUT.as_secs()
    )
}

pub(super) async fn wait_for_claude_interrupt_delivery(
    queue: &dyn cas_store::PromptQueueStore,
    notification_id: i64,
) -> std::result::Result<(), String> {
    let deadline = tokio::time::Instant::now() + CLAUDE_INTERRUPT_CONFIRM_TIMEOUT;
    let mut last_report = None;
    loop {
        match queue.message_delivery_report(notification_id) {
            Ok(Some(report)) => {
                if interrupt_delivery_is_observed(&report) || interrupt_held_for_tool_call(&report) {
                    return Ok(());
                }
                if let Some(failure) = interrupt_delivery_failure(&report) {
                    return Err(format!(
                        "Could not interrupt Claude teammate for notification {notification_id}: {failure}"
                    ));
                }
                last_report = Some(report);
            }
            Ok(None) => {}
            Err(error) => {
                return Err(format!(
                    "Could not verify Claude interrupt notification {notification_id}: {error}"
                ));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(interrupt_unconfirmed_message(
                notification_id,
                last_report.as_ref(),
            ));
        }
        tokio::time::sleep(CLAUDE_INTERRUPT_CONFIRM_POLL).await;
    }
}

/// Enrich the store's deliberately conservative report with real harness
/// records. Failure at any lookup/parse step leaves both stages unobserved.
///
/// The delivery timestamp is only an ordering floor: it never becomes an
/// observation itself. A non-Unobserved value requires a concrete record in
/// the target worker's resolved artifact, and the record timestamp + path are
/// attached to the report as provenance.
pub(super) fn enrich_report_from_harness_artifact(
    cas_root: &std::path::Path,
    report: &mut cas_store::MessageDeliveryReport,
) {
    use cas_store::ObservationStatus;

    let Some(delivered_at) = report.delivered_at else {
        return;
    };
    let Ok(store) = crate::store::open_agent_store(cas_root) else {
        return;
    };
    let Ok(agents) = store.list(None) else {
        return;
    };
    let Some(agent) = agents.into_iter().find(|agent| {
        (agent.name == report.target || agent.id == report.target)
            && report
                .factory_session
                .as_ref()
                .is_none_or(|session| agent.factory_session.as_ref() == Some(session))
    }) else {
        return;
    };
    let cli = crate::tools::service::factory_ops::worker_cli_from_agent(&agent);
    if cli == cas_mux::SupervisorCli::OpenCode {
        let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let Some(observation) = crate::tools::service::opencode_liveness::observe(
            cas_root,
            session_id,
            now_ms,
            crate::tools::service::agent_liveness::agent_process_is_alive(&agent),
        ) else {
            return;
        };
        let Some(mapped_session) =
            crate::tools::service::opencode_liveness::mapped_session_id(&observation)
        else {
            return;
        };
        let evidence_prefix = format!("OpenCode mapped session {mapped_session}");
        if let Some(at) = observation
            .state
            .last_activity_at
            .and_then(|at| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at as i64))
            .filter(|at| *at >= delivered_at)
        {
            report.wake = ObservationStatus::Observed;
            report.wake_observed_at = Some(at);
            report.wake_evidence = Some(format!(
                "{evidence_prefix} plugin activity signal at {}",
                at.to_rfc3339()
            ));
        }
        if let Some(at) = observation
            .state
            .last_tool
            .as_ref()
            .and_then(|tool| tool.completed_at)
            .and_then(|at| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at as i64))
            .filter(|at| *at >= delivered_at)
        {
            report.reaction = ObservationStatus::Observed;
            report.reaction_observed_at = Some(at);
            report.reaction_evidence = Some(format!(
                "{evidence_prefix} completed tool attribution at {}",
                at.to_rfc3339()
            ));
        }
        return;
    }
    let Some(path) =
        crate::tools::service::factory_ops::worker_transcript_path_for_agent(cas_root, &agent)
    else {
        return;
    };
    let observations = crate::tools::service::harness_observation::observations_after_delivery(
        &path,
        cli,
        delivered_at,
        &report.prompt,
    );
    if let Some(wake) = observations.wake {
        report.wake = ObservationStatus::Observed;
        report.wake_observed_at = Some(wake.at);
        report.wake_evidence = Some(wake.evidence);
    }
    if let Some(reaction) = observations.reaction {
        report.reaction = ObservationStatus::Observed;
        report.reaction_observed_at = Some(reaction.at);
        report.reaction_evidence = Some(reaction.evidence);
    }
}

/// How long a never-selected row waits before the poison sweep abandons it
/// (`PROMPT_RETRY_MAX_AGE_SECS` in cas-store).
const PROMPT_ABANDON_DEADLINE_SECS: i64 = 15 * 60;

/// Say whether a still-pending row is in flight or already doomed, and name the
/// reason once it is terminal (cas-15f2).
///
/// The old status text reported `stage=enqueued / pending_reason=awaiting_delivery`
/// identically for a row about to be delivered and for one no daemon could ever
/// select. Two supervisors watched that line for 15 minutes before it flipped to
/// `abandoned`, which is the whole "pending forever with no reason" complaint.
pub(super) fn pending_deadline_narrative(
    stage: cas_store::DeliveryStage,
    pending_reason: Option<cas_store::PendingReason>,
    pending_detail: Option<&str>,
    undelivered_after_secs: Option<i64>,
    handoff: cas_store::InboxHandoffState,
) -> String {
    use cas_store::DeliveryStage;
    // cas-d1659: a row parked for a busy recipient is neither doomed nor on
    // the 15-minute selection deadline. Say what will actually happen to it.
    if stage == DeliveryStage::Gated
        && pending_reason == Some(cas_store::PendingReason::AwaitingBusyRecipient)
    {
        if let Some(detail)=pending_detail.filter(|detail|detail.starts_with("directed supervisor message ")
            || detail.starts_with("quiet acknowledgement or wake=false")) {
            return format!("supervisor wake policy: still pending — {detail}; readable at the next turn start or tool call\n");
        }
        return format!(
            "busy recipient: still pending — wake retries stopped while the recipient works; \
             the message surfaces at its next turn start or tool call — {}\n",
            pending_detail.unwrap_or("no detail was recorded")
        );
    }
    // GatedNotReady also covers composer retries. Only the durable Teams
    // handoff marker promises tool-boundary surfacing without a retry deadline.
    if stage == DeliveryStage::Gated
        && pending_reason == Some(cas_store::PendingReason::GatedNotReady)
    {
        let detail = pending_detail.unwrap_or("no detail was recorded");
        return if handoff == cas_store::InboxHandoffState::HeldTeamsInbox {
            format!(
                "held inbox: still pending — surfaces at its next tool call or turn start; \
                 does not expire while the recipient stays in the session — {detail}\n"
            )
        } else {
            format!(
                "delivery retry: still pending — no held inbox handoff is recorded; \
                 transport retries (for example behind an operator draft) are abandoned \
                 once the {PROMPT_ABANDON_DEADLINE_SECS}s retry budget runs out — {detail}\n"
            )
        };
    }
    match stage {
        DeliveryStage::Abandoned => format!(
            "undeliverable: this row was abandoned and will never be delivered — {}\n",
            pending_detail.unwrap_or("no reason was recorded")
        ),
        DeliveryStage::Enqueued | DeliveryStage::Gated | DeliveryStage::Selected => {
            let Some(waited) = undelivered_after_secs else {
                return String::new();
            };
            let remaining = PROMPT_ABANDON_DEADLINE_SECS - waited;
            if remaining > 0 {
                format!(
                    "delivery deadline: abandoned as undeliverable in {remaining}s if no daemon \
                     selects it (waited {waited}s of {PROMPT_ABANDON_DEADLINE_SECS}s)\n"
                )
            } else {
                format!(
                    "delivery deadline: PAST ({waited}s waited, limit \
                     {PROMPT_ABANDON_DEADLINE_SECS}s) — the sweep will mark this undeliverable; \
                     it is not still in flight\n"
                )
            }
        }
        _ => String::new(),
    }
}

/// cas-d5ab (P1.6): the one-line reason a gated send names.
///
/// The wake decision's own detail is read first: the daemon's generic hold
/// stamp ("wake deferred — pane busy, tool call in flight, operator
/// composing, or wake slot taken") lists every reason and names none (review
/// H2). A Claude recipient sees a held message at its next tool call or turn
/// start (cas-a1ed); a PTY recipient gets it typed when its pane is free.
pub(super) fn deferral_reason(wake_detail: Option<&str>, pending_detail: Option<&str>, claude_recipient: bool) -> String {
    fn named(detail: &str) -> Option<&'static str> {
        if detail.starts_with("wake deferred") {
            return Some("recipient busy");
        }
        if detail.contains("tool call in flight") {
            Some("recipient mid tool call")
        } else if detail.contains("not been silent long enough") {
            Some("recipient busy")
        } else if detail.contains("unsubmitted draft") {
            Some("operator is typing in the recipient's pane")
        } else if detail.contains("not ready for injection") {
            Some("recipient pane not ready yet")
        } else if detail.contains("wake slot") {
            Some("another wake went first this pass")
        } else {
            None
        }
    }
    let why = wake_detail
        .and_then(named)
        .or_else(|| pending_detail.and_then(named))
        .map(str::to_string)
        .or_else(|| {
            wake_detail
                .or(pending_detail)
                .map(|detail| detail.trim_start_matches("wake_declined_by_policy: ").to_string())
        })
        .unwrap_or_else(|| "held by the wake gate".to_string());
    let surfaces = if claude_recipient {
        "surfaces at its next tool call or turn start"
    } else {
        "delivered when its pane is free"
    };
    format!("{why}; {surfaces}")
}

/// cas-d5ab (P1.6): how long a send waits for the daemon's first decision on
/// its row. The daemon decides within tens of milliseconds of the notify;
/// tests give a loaded machine more room.
fn send_outcome_settle() -> std::time::Duration {
    if cas_runtime::in_unit_test_process() {
        std::time::Duration::from_secs(10)
    } else {
        std::time::Duration::from_millis(1000)
    }
}

const SEND_OUTCOME_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Whether the daemon has made its first decision on a fresh row: handed it
/// over, held it, or stated why it waits (review M4). A row nobody has looked
/// at reports `awaiting_delivery`; native-extension recipients, whose rows
/// keep that reason, are not waited on at all. The wake attempt is stamped
/// before the hold, so it is not the signal.
pub(super) fn send_outcome_settled(report: &cas_store::MessageDeliveryReport) -> bool {
    !matches!(
        report.stage,
        cas_store::DeliveryStage::Enqueued | cas_store::DeliveryStage::Selected
    ) || report
        .pending_reason
        .is_some_and(|reason| reason != cas_store::PendingReason::AwaitingDelivery)
}

/// Whether a daemon is listening on the notify socket. A stale socket left by
/// a killed daemon refuses the datagram, and `notify_daemon` treats that as
/// success (review M3).
pub(super) fn daemon_accepts_notify(cas_root: &std::path::Path) -> bool {
    let Ok(socket) = std::os::unix::net::UnixDatagram::unbound() else {
        return false;
    };
    let _ = socket.set_nonblocking(true);
    match socket.send_to(&[1u8], cas_factory::notify_socket_path(cas_root)) {
        Ok(_) => true,
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    }
}

/// The row's report once the daemon has decided it, and whether the settle
/// window ended first.
pub(super) async fn wait_for_send_outcome(
    queue: &dyn cas_store::PromptQueueStore,
    message_id: i64,
) -> (Option<cas_store::MessageDeliveryReport>, bool) {
    let deadline = tokio::time::Instant::now() + send_outcome_settle();
    loop {
        let report = queue.message_delivery_report(message_id).ok().flatten();
        if report.as_ref().is_none_or(send_outcome_settled) {
            return (report, false);
        }
        if tokio::time::Instant::now() >= deadline {
            return (report, true);
        }
        tokio::time::sleep(SEND_OUTCOME_POLL).await;
    }
}
