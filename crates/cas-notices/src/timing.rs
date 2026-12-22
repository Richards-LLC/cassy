//! How long the factory waits on a review, a message or a new worker.

#[cfg(test)]
mod tests;

pub struct DispatchTiming {
    pub ceiling: chrono::Duration,
    pub extension: chrono::Duration,
    pub extension_lead: chrono::Duration,
    pub answer_quiet: chrono::Duration,
}

/// A due-soon deadline of a progressing verifier is extended this close to it.
/// The sweep runs every 60 s; extend before the deadline can lapse.
pub const DISPATCH_EXTENSION_LEAD: chrono::Duration = chrono::Duration::minutes(2);
/// How far one extension moves the deadline from now.
pub const DISPATCH_EXTENSION: chrono::Duration = chrono::Duration::minutes(10);
/// The one hard ceiling after the request, shared with the daemon-owned
/// harness wait (cas-aeda). It is the verifier credential's lifetime: the
/// credential is issued at or after the request and refuses a verdict once it
/// expires, so a deadline extended past it only wastes the review.
pub const DISPATCH_CEILING: chrono::Duration =
    chrono::Duration::minutes(cas_store::VERIFIER_CAPABILITY_TTL_MINUTES);

impl DispatchTiming {
    /// The deadlines the factory daemon and its verifier harness share.
    pub const FACTORY: Self = Self {
        ceiling: DISPATCH_CEILING,
        extension: DISPATCH_EXTENSION,
        extension_lead: DISPATCH_EXTENSION_LEAD,
        answer_quiet: ANSWER_QUIET,
    };
}

/// How long a reviewer that has printed its verdict must write nothing before
/// it counts as finished.
pub const ANSWER_QUIET: chrono::Duration = chrono::Duration::seconds(30);

/// Recent unresolved dispatches use the daemon's expiry relay. Older active
/// waits retain the generic deadline alert instead of disappearing as history.
pub const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64 = 24;

pub const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64 = 60;

fn delivery_stalled_threshold_i64(configured_secs: u64) -> i64 {
    i64::try_from(configured_secs).unwrap_or(i64::MAX)
}

/// cas-b5ad: how long before the delivery deadline a stalled message's
/// sender is told at the latest.
const DELIVERY_STALLED_DEADLINE_MARGIN_SECS: i64 = 3 * 60;

/// cas-b5ad: a configured stall threshold, capped so the sender hears of an
/// unread message before the queue abandons it. The default normal threshold
/// (30 minutes) outlasted the 15-minute abandonment deadline, so a
/// supervisor's decision to a busy worker could be dropped without its
/// sender ever being told.
pub fn delivery_stalled_threshold_before_abandonment(configured_secs: u64) -> i64 {
    delivery_stalled_threshold_i64(configured_secs)
        .min(cas_store::PROMPT_RETRY_MAX_AGE_SECS - DELIVERY_STALLED_DEADLINE_MARGIN_SECS)
}

/// cas-73f7: how long an urgent row waits for the recipient's in-flight tool
/// call to end before it interrupts anyway, and what the hold and the late
/// interrupt say.
pub const URGENT_TOOL_CALL_HOLD: std::time::Duration = std::time::Duration::from_secs(60);

pub const URGENT_TOOL_CALL_DETAIL: &str =
    "urgent held: recipient has a tool call in flight; surfaces when the call ends";
