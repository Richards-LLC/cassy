use super::{
    MESSAGE_PROVENANCE_STALE_AFTER_SECS, OperatorClass, operator_class, queued_message_provenance,
};
use crate::tools::service::receipt_policy;

/// The operator's host-local clock, including its actual zone abbreviation.
/// Chrono's Local offset formats `%Z` as a numeric offset; libc retains the
/// host/TZ zone name and DST rules. Keep the numeric offset as a truthful fallback.
pub fn operator_clock_at(observed_at: chrono::DateTime<chrono::Utc>) -> String {
    #[cfg(unix)]
    {
        let timestamp = observed_at.timestamp() as libc::time_t;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        let mut buffer = [0u8; 80];
        // SAFETY: timestamp is valid for this call, local points to writable tm
        // storage, and strftime reads it only after localtime_r initializes it.
        // The output buffer and NUL-terminated format have their stated lengths.
        let len = unsafe {
            if libc::localtime_r(&timestamp, local.as_mut_ptr()).is_null() {
                0
            } else {
                libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), c"%I:%M %p %Z".as_ptr(), local.as_ptr())
            }
        };
        if len > 0 && let Ok(clock) = std::str::from_utf8(&buffer[..len]) {
            let clock = clock.trim_start_matches('0');
            // ET names the same operator zone in standard and daylight time.
            if let Some(time) = clock.strip_suffix(" EST").or_else(|| clock.strip_suffix(" EDT")) {
                return format!("{time} ET");
            }
            return clock.to_owned();
        }
    }
    observed_at.with_timezone(&chrono::Local).format("%-I:%M %p %:z").to_string()
}

pub(super) fn message_provenance_at(
    message: &cas_store::QueuedPrompt,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> String {
    let delivery = if message.processed_at.is_some() {
        "replay"
    } else {
        "first"
    };
    let age_secs = (observed_at - message.created_at).num_seconds().max(0);
    match operator_class(message) {
        Some(OperatorClass::Verified { operator, device }) => {
            return format!(
                "[cas #{} operator {operator}@{device} verified {age_secs}s {delivery}]",
                message.id
            );
        }
        Some(OperatorClass::Unverified { label }) => {
            return format!(
                "[cas #{} unverified:{label} {age_secs}s {delivery}]",
                message.id
            );
        }
        None => {}
    }
    let origin = if message.source.eq_ignore_ascii_case("supervisor") {
        "supervisor-authored"
    } else if message.source.eq_ignore_ascii_case("director")
        && message
            .summary
            .as_deref()
            .is_some_and(|summary| summary.starts_with("Assigned task:"))
    {
        "spawn-boilerplate"
    } else if message.source.eq_ignore_ascii_case("director") {
        "director-generated"
    } else if message.source.starts_with("lifecycle-wake:")
        || message.source.starts_with("lifecycle:")
    {
        // cas-8cbe: the non-waking progress relays (started/ready/closed) are
        // CAS-written too; labelling them agent-authored misread them as a
        // worker talking.
        "lifecycle-relay"
    } else if message.origin == Some(cas_store::QueueOrigin::Daemon)
        && let Some(peer) = crate::cloud::peer_mailbox::parse_envelope(&message.prompt)
    {
        // cas-f9c7: never operator authority; named for what it is.
        // cas-2a5a: a supervisor of another project of the same account
        // names its project.
        let project = (peer.scope == crate::cloud::peer_mailbox::PeerScope::User)
            .then(|| crate::cloud::peers::project_name(&peer.repo))
            .flatten()
            .map(|project| format!(" project={project}"))
            .unwrap_or_default();
        return format!(
            "[cas #{} peer-supervisor {}@{}{project} via-cloud {age_secs}s {delivery}]",
            message.id, peer.sender_name, peer.machine
        );
    } else {
        "agent-authored"
    };
    format!(
        "[cas #{} {} {}s {}]",
        message.id,
        origin,
        age_secs,
        delivery,
    )
}

/// cas-8cbe: the lead of the supervisor's copy of a worker-to-worker message.
const PEER_COPY_LEAD: &str = "Peer worker message copy — from ";

/// The text of the supervisor's copy of a worker peer message.
pub fn peer_copy_text(from: &str, to: &str, message: &str) -> String {
    format!("{PEER_COPY_LEAD}{from} to {to}.\n\n{message}")
}

/// `(from, to, body)` of a supervisor peer copy built by [`peer_copy_text`].
pub fn parse_peer_copy(prompt: &str) -> Option<(&str, &str, &str)> {
    let (header, body) = prompt.strip_prefix(PEER_COPY_LEAD)?.split_once(".\n\n")?;
    let (from, to) = header.split_once(" to ")?;
    Some((from, to, body))
}

/// A successful shared delivery claim is the first handoff for this recipient.
/// Queue processing timestamps describe transport work, not earlier model delivery.
pub fn first_message_provenance(message: &cas_store::QueuedPrompt) -> String {
    let mut claimed = message.clone();
    claimed.processed_at = None;
    queued_message_provenance(&claimed)
}

/// Whether an operator turn is waiting for a Commander client to reconnect.
/// This is receipt text only: the durable operator thread must record the
/// turn even when no client is currently counted (cas-c797).
///
/// The daemon records its client count in `loop.json` at the end of each loop
/// pass. The watchdog rewrites the file every 5 s even while the loop is
/// wedged, so the count is current only when the file is fresh
/// ([`STATUS_STALE_SECS`](crate::factory_daemon_health::STATUS_STALE_SECS))
/// and the last pass is recent
/// ([`LOOP_WEDGED_SECS`](crate::factory_daemon_health::LOOP_WEDGED_SECS)).
/// Anything else is unknown and keeps the ordinary queued receipt. A client
/// can attach after this sample; its history and stable notification ID still
/// recover the same turn. An unreadable cloud binding is unknown too.
pub(crate) fn operator_turn_waiting_for_commander(
    cas_root: &std::path::Path,
    factory_session: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    use crate::factory_daemon_health::{LOOP_WEDGED_SECS, STATUS_STALE_SECS};
    let Some(status) = crate::factory_daemon_health::read_status(cas_root, factory_session) else {
        return false;
    };
    let fresh = now.signed_duration_since(status.written_at).num_seconds() <= STATUS_STALE_SECS
        && now.signed_duration_since(status.last_pass_at).num_seconds() <= LOOP_WEDGED_SECS;
    if !fresh || status.commander_clients != Some(0) {
        return false;
    }
    let cloud_feed = cas_store::SqlitePromptQueueStore::open(cas_root)
        .and_then(|store| store.operator_feed_binding())
        .map(|binding| binding.is_some())
        // An unreadable binding is unknown, not absent.
        .unwrap_or(true);
    !cloud_feed
}

/// cas-7a01 (GH #155): render the wake evidence pair as a sentence.
///
/// The two fields answer different questions and the failure the issue reported
/// lives precisely in their disagreement, so an operator must not have to
/// derive it. `wake_attempt` is what Cassy did; `wake` is whether a turn
/// demonstrably carried the content. `nudge_fired` + `unobserved` is the
/// GH #155 signature and is called out by name — that combination used to be
/// completely invisible.
pub fn wake_attempt_narrative(
    attempt: cas_store::WakeAttempt,
    wake: cas_store::ObservationStatus,
) -> String {
    use cas_store::{ObservationStatus, WakeAttempt};
    let line = match (attempt, wake) {
        // GH #2949: the observation may be a hook receipt or harness activity
        // that names no message; only `wake_attempt` says what Cassy did.
        (WakeAttempt::Fired, ObservationStatus::Observed) => {
            "wake evidence: Cassy nudged this recipient, and recipient activity was observed \
             (see wake_evidence)."
        }
        (WakeAttempt::Failed, ObservationStatus::Observed) => {
            "wake evidence: Cassy's wake FAILED (see wake_attempt_detail); recipient activity \
             was observed (see wake_evidence)."
        }
        (WakeAttempt::NotAttempted, ObservationStatus::Observed) => {
            "wake evidence: Cassy attempted no wake for this message; recipient activity was \
             observed (see wake_evidence)."
        }
        (WakeAttempt::Fired, ObservationStatus::Unobserved) => {
            "wake evidence: Cassy DID nudge this recipient's pane, and no turn is recorded as \
             having carried this message — harness surfacing remains unverified \
             (possible GH #155 signature)."
        }
        (WakeAttempt::Failed, ObservationStatus::Unobserved) => {
            "wake evidence: Cassy recorded a FAILED wake (see wake_attempt_detail); no \
             message-specific turn receipt is recorded."
        }
        (WakeAttempt::NotAttempted, ObservationStatus::Unobserved) => {
            "wake evidence: no separate wake nudge is recorded for this message. On PTY, \
             the typed payload can itself wake the recipient. A transport handoff proves \
             neither a turn nor a scheduled repeat nudge (GH #1153)."
        }
    };
    format!("{line}\n")
}

/// cas-badb (GH #1302): the sender's one-line answer to "did it arrive?".
/// Received means the recipient's own session saw this message: a turn
/// observed carrying it, its own hook rendering it into its turn, its own
/// inbox_poll, or its explicit acknowledgement. A pane handoff or transport
/// claim alone is still pending.
pub fn recipient_verdict(
    report: &cas_store::MessageDeliveryReport,
    now: chrono::DateTime<chrono::Utc>,
    escalate_after_secs: u64,
) -> String {
    use cas_store::{CommanderReceipt, DeliveryStage, SurfacingSource};
    // GH #2949: a hook receipt proves a turn showed the message, not that the
    // message started that turn, so it is read before the wake observation.
    let how = if report.recipient_receipt == Some(SurfacingSource::HookSurfaced) {
        Some("this message was shown in its own turn")
    } else if report.wake == cas_store::ObservationStatus::Observed {
        Some("recipient activity was observed after delivery (see wake_evidence)")
    } else {
        match report.recipient_receipt {
            Some(SurfacingSource::ObservedWake) => Some("its turn started with this message"),
            Some(SurfacingSource::InboxPoll) if report.recipient_poll_settled.is_none() => {
                Some("it read this message with inbox_poll")
            }
            _ => (report.confirmation_source == cas_store::ConfirmationSource::ExplicitAck)
                .then_some("it acknowledged this message"),
        }
    };
    if let Some(how) = how {
        let at = report
            .wake_observed_at
            .or(report.confirmed_at)
            .map(|at| format!(" at {}", at.to_rfc3339()))
            .unwrap_or_default();
        return format!("recipient: RECEIVED by {}: {how}{at}.\n", report.target);
    }
    if let Some(receipt) = report.commander_receipt {
        if report.pending_reason == Some(cas_store::PendingReason::OperatorDeliveryExpired) {
            return format!(
                "recipient: Commander delivery expired. {}. Check for a late receipt or reply before resending.\n",
                report.pending_detail.as_deref().unwrap_or("No recipient receipt at expiry")
            );
        }
        if !report.stage.is_terminal_non_delivery() {
            let evidence = match receipt {
                CommanderReceipt::Missing => "No Commander device receipt recorded",
                CommanderReceipt::OtherDeviceOnly => "Another Commander device saved the reply. No receipt from the addressed device",
                CommanderReceipt::Recipient => "A Commander recipient device saved the reply",
            };
            return format!("recipient: {evidence}. Operator acknowledgement pending. {}.\n", report.retry.narrative());
        }
    }
    let waited = (now - report.enqueued_at).num_seconds().max(0);
    if matches!(
        report.stage,
        DeliveryStage::Dropped | DeliveryStage::Suppressed | DeliveryStage::Abandoned
    ) {
        return format!(
            "recipient: NOT RECEIVED by {}: delivery ended ({}) after {waited}s; resend or reach it another way.\n",
            report.target, report.stage
        );
    }
    let threshold = (receipt_policy().stalled_threshold)(escalate_after_secs);
    let escalation = if let Some(notice) = report.channel_stalled_notice_id {
        format!("sender alert: notice {notice} recorded; further notices paused until the recipient reads or acknowledges a message")
    } else if let Some(at) = report.delivery_stalled_notified_at {
        format!("sender alert: recorded at {}; channel has since resumed", at.to_rfc3339())
    } else {
        let eligible_at = report.enqueued_at + chrono::Duration::seconds(threshold);
        format!("sender alert: not recorded; eligible at {} (threshold {threshold}s); watchdog evaluates actionable messages", eligible_at.to_rfc3339())
    };
    format!(
        "recipient: PENDING for {}: no message-specific recipient receipt is recorded after {waited}s \
         (stage {}, last wake {}, declined wakes {}). {}; {escalation}.\n",
        report.target, report.stage, report.wake_attempt, report.wake_gate_declines, report.retry.narrative()
    )
}

/// cas-ad92: say whether the body reached the recipient's turn or was only
/// claimed by the daemon's transport. A Claude teams handoff is claimed when
/// the inbox file is written, but Claude Code renders it only at a turn
/// boundary, so "claimed" is not "rendered".
pub(crate) fn recipient_receipt_narrative(
    receipt: Option<cas_store::SurfacingSource>,
    poll_settled: Option<&str>,
) -> String {
    use cas_store::SurfacingSource;
    // cas-6ccb: an inbox_poll that withheld the row, did not replay it, or
    // showed it as a redelivery settled it; the recipient confirmed nothing.
    if let (Some(SurfacingSource::InboxPoll), Some(reason)) = (receipt, poll_settled) {
        return format!(
            "recipient_receipt: {reason} (poll_settled; not an acknowledgement, and not repeated \
             at the next turn).\n"
        );
    }
    let line = match receipt {
        None => return String::new(),
        Some(SurfacingSource::HookSurfaced) => {
            "recipient_receipt: rendered — the body was injected into the recipient's turn \
             (hook_surfaced)."
        }
        Some(SurfacingSource::InboxPoll) => {
            "recipient_receipt: rendered — the recipient read the body with inbox_poll."
        }
        Some(SurfacingSource::ObservedWake) => {
            "recipient_receipt: rendered — Cassy observed the recipient take a turn carrying \
             the body (observed_wake)."
        }
        Some(SurfacingSource::TransportClaimed) => {
            "recipient_receipt: claimed, not rendered — the transport handed the body to the \
             recipient's harness, which has not shown it in a turn yet (transport_claimed)."
        }
        Some(SurfacingSource::TransportDelivered) => {
            "recipient_receipt: handed off, not rendered — still claimable by the recipient's \
             inbox_poll (transport_delivered)."
        }
    };
    format!("{line}\n")
}

/// cas-ac7e (GH #130): the operator-facing warning for a row that claims
/// `stage=delivered` with no recipient-side transport stamp.
///
/// A free function, not an inline condition, because this warning IS the fix's
/// visible surface: it is how an operator tells notification 7183's shape
/// (delivered per the writer, unrecorded per the recipient) from a genuinely
/// corroborated delivery. Three independent clauses have to be right and an
/// inline expression let all three be wrong silently.
///
/// `all_workers` is exempt: a broadcast's per-recipient transport is its
/// broadcast counts, so it legitimately has no single-recipient stamp.
pub(crate) fn recipient_transport_warning(
    stage: cas_store::DeliveryStage,
    target: &str,
    has_recipient_transport: bool,
) -> Option<&'static str> {
    if stage != cas_store::DeliveryStage::Delivered
        || target == "all_workers"
        || has_recipient_transport
    {
        return None;
    }
    Some(
        "recipient_transport: MISSING — this row reports stage=delivered with no \
         per-recipient transport stamp. Either it was delivered before Cassy \
         recorded them, or the stamp and the stage have diverged; treat the \
         delivery as unproven and re-send.\n",
    )
}
