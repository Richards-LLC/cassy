//! Factory operations supplied by the application.

pub struct MessageDelivery {
    pub write_recovery: fn(&str, &cas_types::Agent, &cas_store::QueuedPrompt) -> anyhow::Result<()>,
}

/// The standalone receipt formatters share the daemon's deadlines and marker.
pub struct ReceiptPolicy {
    pub stalled_threshold: fn(u64) -> i64,
    pub urgent_hold: std::time::Duration,
    pub urgent_detail: &'static str,
}

/// Everyone a supervisor's session can address: itself, the broadcast name
/// and its workers. Empty when it has no session.
pub(super) fn session_targets(supervisor: &str) -> std::io::Result<Vec<String>> {
    let sessions = cas_sessions::session::SessionManager::new().list_sessions()?;
    let Some(session) = sessions
        .into_iter()
        .find(|s| s.metadata.supervisor.name == supervisor)
    else {
        return Ok(Vec::new());
    };
    let mut targets = vec![supervisor.to_owned(), "all_workers".to_owned()];
    targets.extend(session.metadata.workers.iter().map(|w| w.name.clone()));
    targets.sort();
    targets.dedup();
    Ok(targets)
}
