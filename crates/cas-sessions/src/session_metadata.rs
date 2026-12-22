//! Reads and locked updates of one session's metadata file.

use super::session::metadata_path;
use cas_delivery::factory_wire::protocol::SessionMetadata;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;

pub fn persist_session_metadata_delivery_mode_at(
    path: &std::path::Path,
    delivery_mode: cas_types::DeliveryMode,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.delivery_mode = delivery_mode;
    })
}

/// Read the worker hold set for one factory session.
///
/// `None` distinguishes unavailable/malformed metadata from an intentionally
/// empty set, allowing the live detector to preserve holds across a transient
/// read failure rather than releasing them accidentally.
pub fn worker_holds_from_session_metadata_named(
    session_name: &str,
) -> Option<HashSet<String>> {
    let metadata = session_metadata_named(session_name)?;
    Some(metadata.held_workers.into_iter().collect())
}

pub fn persist_session_metadata_worker_hold_at(
    path: &std::path::Path,
    worker_name: &str,
    held: bool,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.held_workers.retain(|name| name != worker_name);
        if held {
            metadata.held_workers.push(worker_name.to_string());
        }
        metadata.held_workers.sort();
        metadata.held_workers.dedup();
    })
}

/// Record a supervisor MCP call in the named factory session. Factory worker
/// MCP servers share the same environment shape, so identity is corroborated
/// against the metadata supervisor name before the timestamp is changed.
pub fn record_supervisor_mcp_call() {
    if !crate::harness_policy::is_supervisor_from_env() {
        return;
    }
    let Some(session) = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    let Some(agent_name) = std::env::var("CAS_AGENT_NAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    let path = metadata_path(&session);
    let _ = update_session_metadata_at(&path, |metadata| {
        if metadata.supervisor.name == agent_name {
            metadata.last_supervisor_mcp_call_at = Some(chrono::Utc::now());
        }
    });
}

pub fn supervisor_progress_from_session_metadata_named(
    session: &str,
) -> Option<(
    Option<chrono::DateTime<chrono::Utc>>,
    cas_delivery::factory_wire::session::SupervisorStallTracker,
)> {
    let metadata = session_metadata_named(session)?;
    Some((
        metadata.last_supervisor_mcp_call_at,
        metadata.supervisor_stall,
    ))
}

pub fn session_metadata_named(session: &str) -> Option<SessionMetadata> {
    let json = crate::config::read_cached_text(&metadata_path(session)).ok()?;
    serde_json::from_str(&json).ok()
}

pub fn update_session_metadata_at(
    path: &std::path::Path,
    mutator: impl FnOnce(&mut SessionMetadata),
) -> std::io::Result<()> {
    // cas-5e72: a locked read-modify-write of the session file; reported when
    // it runs on a daemon lane.
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Store,
        "session metadata write",
    );
    use fs2::FileExt;

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("session metadata path has no parent: {}", path.display()),
        )
    })?;
    fs::create_dir_all(parent)?;
    let lock_path = path.with_extension("json.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock_exclusive()?;

    let result = (|| {
        let data = fs::read_to_string(path)?;
        let mut metadata = serde_json::from_str::<SessionMetadata>(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        mutator(&mut metadata);
        let json = serde_json::to_string_pretty(&metadata)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write_session_metadata(path, &json)
    })();
    // cas-cef2: release explicitly so a forked child cannot extend this
    // metadata critical section merely by inheriting the descriptor.
    let unlock_result = FileExt::unlock(&lock_file);
    match (result, unlock_result) {
        (Err(error), _) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) => Err(error),
    }
}

pub fn atomic_write_session_metadata(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("session metadata path has no parent: {}", path.display()),
        )
    })?;
    let file_name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("non-UTF8 session metadata file name: {}", path.display()),
        )
    })?;

    if let Ok(md) = fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symlink; refusing to write through it",
                    path.display()
                ),
            ));
        }
    }

    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{file_name}.cas-session.{}.{sequence}.tmp",
        std::process::id()
    ));

    atomic_write_session_metadata_via_temp_path(path, contents, &tmp_path)
}

pub fn atomic_write_session_metadata_via_temp_path(
    path: &std::path::Path,
    contents: &str,
    tmp_path: &std::path::Path,
) -> std::io::Result<()> {
    // A failed create_new means another writer owns the path. Return without
    // cleanup so this invocation can never delete a peer's tempfile.
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .open(tmp_path)?;

    let result = (|| -> std::io::Result<()> {
        f.write_all(contents.as_bytes())?;
        f.flush()?;
        drop(f);
        fs::rename(tmp_path, path)
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(tmp_path);
        return Err(err);
    }
    Ok(())
}
