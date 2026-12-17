pub mod delivery;
mod dispatch;
pub mod formatting;
mod inbox;
pub mod operator;
mod receipts;
mod routing;

pub use formatting::{first_message_provenance, operator_clock_at, parse_peer_copy, peer_copy_text, wake_attempt_narrative};
pub(crate) use formatting::{operator_turn_waiting_for_commander, recipient_receipt_narrative, recipient_transport_warning, recipient_verdict};
pub use operator::{commander_reply_framing};
pub(crate) use operator::{COMMANDER_SOURCE_PREFIX, OperatorClass, operator_class};
pub(crate) use routing::{resolve_worker_supervisor_target, target_is_reserved_source};

/// Message `kind`s a worker may send (cas-e06d). `message_send` refuses any
/// other, and the coordination schema publishes this list, so the two agree.
/// status, ready and respawn go to the same-session supervisor only; blocker
/// is the `blocker=true` flag.
pub const WORKER_MESSAGE_KINDS: &[&str] =
    &["status", "ready", "respawn", "receipt", "answer", "ask", "blocker"];

/// The refusal for a worker message `kind` outside [`WORKER_MESSAGE_KINDS`].
pub(crate) fn worker_kind_refusal(kind: &str) -> Option<String> {
    (!WORKER_MESSAGE_KINDS.contains(&kind)).then(|| {
        format!(
            "worker messages support kind {}; status/ready/respawn require the same-session supervisor, not '{kind}'",
            WORKER_MESSAGE_KINDS.join("|")
        )
    })
}

/// Message `kind`s a supervisor may send to `operator` or `commander:<label>`.
pub const OPERATOR_MESSAGE_KINDS: &[&str] =
    &["answer", "status", "receipt", "ask", "blocker", "secret"];

/// Marker prefixed to any inbox row this poll is handing over for a second
/// time (cas-99d2, GH #127).
///
/// Recipients — human or agent — must be able to tell a repeat from a new
/// instruction mechanically, without reasoning about timestamps. The daemon's
/// teams-inbox writer already treats this exact token as the signal for an
/// *intentional* redelivery (see `daemon::runtime::teams`), so the same marker
/// means the same thing on both delivery channels.
pub const INBOX_REDELIVERY_MARKER: &str = "[redelivery]";

/// Durable provenance rendered with every queue-backed message (cas-4a27).
///
/// A plain sender prefix cannot distinguish a late spawn task brief from a
/// fresh supervisor reply. The queue already knows the facts a worker needs;
/// keep them visible at the final render boundary instead of asking an agent
/// to reconstruct them from prose and timing. Five minutes is an operational
/// freshness marker, not the 24-hour terminal quarantine TTL: a message can be
/// valid but still worth calling out as late to the recipient.
pub(crate) const MESSAGE_PROVENANCE_STALE_AFTER_SECS: i64 = 5 * 60;

pub const COMMANDER_REPLY_CONTRACT_POINTER: &str =
    "Reply contract, with the diagram, callout, table and colored-code forms Commander renders: see `cas-supervisor/references/operator-reply.md`.";

pub fn queued_message_provenance_at(
    message: &cas_store::QueuedPrompt,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> String {
    format!(
        "{} [{}]",
        formatting::message_provenance_at(message, observed_at),
        operator_clock_at(observed_at)
    )
}

pub fn queued_message_provenance(message: &cas_store::QueuedPrompt) -> String {
    queued_message_provenance_at(message, chrono::Utc::now())
}

/// cas-99d2 (GH #127): what to do with one row an inbox poll selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InboxRedelivery {
    /// Never handed to a transport before — render it plainly.
    FirstDelivery,
    /// Already transport-delivered once; render it, marked as a repeat.
    MarkRedelivery,
    /// Already transport-delivered AND the action it solicited demonstrably
    /// happened — re-rendering it verbatim would read as a fresh instruction.
    WithholdConsumed,
}

/// cas-99d2 (GH #127): decide how an inbox poll should render a selected row.
///
/// Pure so the reported shape is testable without a store, a daemon or a clock.
///
/// `already_transport_delivered` is the daemon's own handoff stamp. Note that
/// this is deliberately NOT a reason to drop the row outright: the whole point
/// of the polling API is to surface rows the transport wrote to a file nobody
/// read. What it does establish is that this is not the recipient's first look
/// at the content, which is exactly what the recipient needs told.
///
/// `solicited_action_observed` is real consumption evidence: the state
/// transition the message asked for is already in the store, attributed to this
/// recipient. For an assignment that means the named task has been started by
/// the addressed worker. When a message has both — it was delivered, and what
/// it asked for happened — handing it back verbatim 15 minutes later is a
/// fabricated instruction, which is the reported bug (notification 7112).
pub(crate) fn inbox_redelivery_decision(
    already_transport_delivered: bool,
    solicited_action_observed: bool,
) -> InboxRedelivery {
    if !already_transport_delivered {
        return InboxRedelivery::FirstDelivery;
    }
    if solicited_action_observed {
        return InboxRedelivery::WithholdConsumed;
    }
    InboxRedelivery::MarkRedelivery
}

/// cas-098d (GH #904): how long after its transport handoff a row still reads
/// as the delivery a wake is pointing at. A wake follows the handoff within
/// seconds; a row handed over longer ago than this, still unread in the
/// durable inbox, is a replay of mail the recipient's harness already received.
pub(crate) const INBOX_REPLAY_AFTER_SECS: i64 = MESSAGE_PROVENANCE_STALE_AFTER_SECS;

/// cas-098d (GH #904): a transport-delivered row that an inbox poll lists by
/// id instead of replaying its body: it was handed over longer ago than the
/// replay window, and the recipient has demonstrably had it since (a turn
/// observed carrying it, or the recipient acted after the delivery).
///
/// Replaying those bodies is what buried the message a wake named under a
/// limit's worth of already-handled mail, and made hour-old merge requests,
/// reminders and acks read as live instructions. The row is still claimed and
/// named in the poll's output. A delivery with no such evidence may be one a
/// harness dropped (GH #155), so its body is still handed over in full.
pub(crate) fn inbox_row_is_stale_replay(
    transport_delivered_at: Option<chrono::DateTime<chrono::Utc>>,
    recipient_had_it: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    recipient_had_it
        && transport_delivered_at
            .is_some_and(|at| (now - at).num_seconds() > INBOX_REPLAY_AFTER_SECS)
}


/// Inbox polling is a delivery surface, not an authority to discard a relay.
/// A failed task read is uncertainty, so only a freshly-read task whose
/// lifecycle occurrence is positively stale may be withheld.
/// Whether inbox_poll withholds `row` as a stale lifecycle relay.
///
/// cas-8cbe: a progress relay (`lifecycle:` source: started, ready again,
/// closed) asks nothing of the supervisor, and a compacted card names it as
/// the read-in-full escape. When the reader names it, it is shown whatever
/// the task did since. Waking relays keep the stale guard even when named.
pub(crate) fn withhold_lifecycle_at_inbox_pop(
    row: &cas_store::QueuedPrompt,
    named: bool,
    task: Option<&cas_types::Task>,
) -> bool {
    use crate::tools::core::task::lifecycle::supervisor_push::LIFECYCLE_SOURCE_PREFIX;
    if named && row.source.starts_with(LIFECYCLE_SOURCE_PREFIX) {
        return false;
    }
    lifecycle_relay_is_stale_at_inbox_pop(&row.prompt, task)
}

pub(crate) fn lifecycle_relay_is_stale_at_inbox_pop(
    prompt: &str,
    task: Option<&cas_types::Task>,
) -> bool {
    let Some(task) = task else {
        return false;
    };
    matches!(
        crate::prompt_revalidation::revalidate_lifecycle_prompt_against_task(prompt, task),
        crate::prompt_revalidation::LifecyclePromptDecision::SuppressStale { .. }
    )
}

#[cfg(test)]
mod cas99d2_redelivery_tests;
/// Regression coverage for GH #328. A task can remain AwaitingMerge briefly
/// after its branch lands, precisely when a worker may need supervisor help to
/// escape a rejected close gate. Only a typed merge request may be withheld in
/// that state; the same worker's ordinary escalation must still be queued.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod cas_89e1_post_merge_message_type_tests;

/// cas-d5ab (communication contract v2, P1.6): how a send names the row's
/// current outcome. The end-to-end `ct2_p1_send_returns_named_outcome` drives
/// the real daemon (`ui::factory::daemon::runtime::busy_claude_delivery_tests`);
/// these exercise queue and notification state against the daemon path.
#[cfg(test)]
mod cas_d5ab_send_outcome_tests;
#[cfg(test)]
mod cross_session_routing_tests;
#[cfg(test)]
mod inbox_poll_identity_tests;
#[cfg(test)]
mod operator_delivery_tests;
#[cfg(test)]
mod pending_deadline_tests;
#[cfg(test)]
mod provenance_tests;

#[cfg(any(test, feature = "test-support"))]
pub fn response_text(result: rmcp::model::CallToolResult) -> String {
    result
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
