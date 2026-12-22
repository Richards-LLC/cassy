//! Factory operations supplied by the application.

pub struct MessageDelivery {
    pub session_targets: fn(&str) -> std::io::Result<Vec<String>>,
    pub write_recovery: fn(&str, &cas_types::Agent, &cas_store::QueuedPrompt) -> anyhow::Result<()>,
}

/// The standalone receipt formatters share the daemon's deadlines and marker.
pub struct ReceiptPolicy {
    pub stalled_threshold: fn(u64) -> i64,
    pub urgent_hold: std::time::Duration,
    pub urgent_detail: &'static str,
}
