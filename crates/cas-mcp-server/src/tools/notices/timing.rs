//! How long the factory waits on a review, a message or a new worker.

pub struct DispatchTiming {
    pub ceiling: chrono::Duration,
    pub extension: chrono::Duration,
    pub extension_lead: chrono::Duration,
    pub answer_quiet: chrono::Duration,
}

/// How long a reviewer that has printed its verdict must write nothing before
/// it counts as finished.
pub const ANSWER_QUIET: chrono::Duration = chrono::Duration::seconds(30);

/// Recent unresolved dispatches use the daemon's expiry relay. Older active
/// waits retain the generic deadline alert instead of disappearing as history.
pub const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64 = 24;

pub const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64 = 60;
