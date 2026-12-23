//! Factory session files and queue notifications shared by producers.

use std::path::{Path, PathBuf};

pub fn metadata_path(session_name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join("sessions")
        .join(format!("{session_name}.json"))
}

/// The epic a session's metadata pins, or else the one it started with.
pub fn preferred_epic_id(session_name: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Focus {
        pinned_epic_id: Option<String>,
        epic_id: Option<String>,
    }
    let json = crate::config::read_cached_text(&metadata_path(session_name)).ok()?;
    let focus: Focus = serde_json::from_str(&json).ok()?;
    [focus.pinned_epic_id, focus.epic_id].into_iter().flatten().find(|id| !id.trim().is_empty())
}

/// The queue is durable even when the daemon cannot be reached.
pub fn wake_daemon_after_enqueue(cas_dir: &Path) {
    if let Err(error) = cas_factory::notify_daemon(cas_dir) {
        tracing::debug!(
            target: "cas::coordination",
            %error,
            "prompt_queue enqueue wake signal could not reach the daemon"
        );
    }
}
