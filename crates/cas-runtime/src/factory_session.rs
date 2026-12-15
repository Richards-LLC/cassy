//! Factory session files and queue notifications shared by producers.

use std::path::{Path, PathBuf};

pub fn metadata_path(session_name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join("sessions")
        .join(format!("{session_name}.json"))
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
