//! Commander operator turns in the prompt queue.

use cas_delivery::factory_wire::protocol::MessageAttribution;

/// Store one Commander semantic message in the exact prompt queue drained by
/// coordination delivery. Split from the daemon method so parity tests can
/// compare a Commander row with an MCP coordination row in one isolated DB.
///
/// `in_reply_to` (cas-a8ea8) names the supervisor's Commander turn — an ask —
/// that this message answers. It gets the same treatment as a worker reply's
/// `in_reply_to` in the coordination `message` tool: the referenced row must
/// exist and be a supervisor→operator turn of this factory session, the
/// queued text carries the explicit reply reference the supervisor's inbox
/// renders, and a verified reply confirms the ask (`acked_via = 'explicit_ack'`) so it
/// stops reading as unanswered.
#[allow(clippy::too_many_arguments)]
pub fn enqueue_commander_message(
    cas_dir: &std::path::Path,
    factory_session: &str,
    target: &str,
    text: &str,
    summary: Option<&str>,
    urgent: bool,
    in_reply_to: Option<i64>,
    attribution: &MessageAttribution,
) -> anyhow::Result<cas_store::EnqueueOutcome> {
    enqueue_commander_message_with_client_ref(
        cas_dir, factory_session, target, text, summary, urgent, in_reply_to, None, attribution,
    )
}

/// Retain the browser's send identity in the same transaction as its durable turn.
#[allow(clippy::too_many_arguments)]
pub fn enqueue_commander_message_with_client_ref(
    cas_dir: &std::path::Path,
    factory_session: &str,
    target: &str,
    text: &str,
    summary: Option<&str>,
    urgent: bool,
    in_reply_to: Option<i64>,
    client_ref: Option<&str>,
    attribution: &MessageAttribution,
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
    if let Some(notification_id) = in_reply_to.filter(|_| operator.verified) {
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
pub struct ReplyQueuedAskUnconfirmed;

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
pub fn operator_stamp(
    attribution: &MessageAttribution,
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
