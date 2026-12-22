//! Session records: where a factory session's files live, the metadata and
//! end receipts in them, and the manager that lists and removes them.

use cas_delivery::factory_wire::protocol::SessionMetadata;
use cas_delivery::factory_wire::session::same_session_birth;
use cas_delivery::factory_wire::session::{
    EndedSession, SessionEndOutcome, SessionInfo, daemon_identity_is_live,
};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub mod socket_cleanup;

fn write_end_receipt(sessions: &Path, receipt: &EndedSession) -> std::io::Result<()> {
    if !valid_session_name(&receipt.metadata.name) {
        return Err(std::io::Error::other("invalid session name in end receipt"));
    }
    let dir = sessions.join("ended");
    fs::create_dir_all(&dir)?;
    let temporary = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(temporary.as_file(), receipt)?;
    temporary.as_file().sync_all()?;
    temporary.persist(dir.join(format!("{}.json", receipt.metadata.name)))?;
    Ok(())
}

/// Called under the namespace lock, before metadata is unlinked. Retain a
/// richer shutdown receipt for this birth; never attribute an old stop to a
/// replacement by loading the name again after ownership changes.
fn retain_end_receipt(sessions: &Path, metadata: &SessionMetadata) -> std::io::Result<()> {
    match fs::read(sessions.join("ended").join(format!("{}.json", metadata.name))) {
        Ok(bytes) => {
            if let Ok(receipt) = serde_json::from_slice::<EndedSession>(&bytes)
                && same_session_birth(&receipt.metadata, metadata) {
                return Ok(());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    write_end_receipt(sessions, &EndedSession {
        metadata: metadata.clone(),
        ended: SessionEndOutcome {
            at: Utc::now().to_rfc3339(), reason: "metadata_removed".into(),
            workers_stopped: Vec::new(), orphans: Vec::new(),
            worker_states: Vec::new(),
            // Metadata removal proves the session ended, not its workers.
            unverified: metadata.workers.iter().map(|worker| worker.name.clone()).collect(),
        },
    })
}

/// Directory for factory session data
const SESSIONS_DIR: &str = "sessions";
/// Directory for factory logs (under ~/.cas)
const LOGS_DIR: &str = "logs/factory";

/// Get the sessions directory path
pub fn sessions_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join(SESSIONS_DIR)
}

/// Get the base logs directory path
pub fn logs_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join(LOGS_DIR)
}

/// Get the log directory for a specific session
pub fn session_log_dir(session_name: &str) -> PathBuf {
    logs_dir().join(session_name)
}

/// Log file path for daemon stderr
pub fn daemon_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("daemon.log")
}

/// Get the metadata file path for a session
pub fn metadata_path(session_name: &str) -> PathBuf {
    sessions_dir().join(format!("{session_name}.json"))
}

/// cas-cef2 (GH #1242): the session daemon's pinned provisioner, a link to
/// (or copy of) the executable the daemon started from. Worker provisioning
/// runs this file, so `cas update` replacing the installed binary cannot
/// change the build a running session provisions with.
pub fn provisioner_pin_path(session_name: &str) -> PathBuf {
    provisioner_pin_dir(&sessions_dir(), session_name).join("cas")
}

fn provisioner_pin_dir(sessions_dir: &Path, session_name: &str) -> PathBuf {
    sessions_dir.join(format!("{session_name}.provisioner"))
}

/// Generate a unique session name using project + friendly adjective-noun format
///
/// Produces names like "cas-internal-swift-falcon-42" when given a project dir,
/// or "swift-falcon-42" without one.
pub fn generate_session_name(project_dir: Option<&str>) -> String {
    use crate::orchestration::names;

    let prefix = project_dir
        .map(|p| {
            Path::new(p)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        })
        .filter(|s| !s.is_empty());

    // Generate names until we find one not already in use
    for _ in 0..100 {
        let friendly = names::generate();
        let name = match &prefix {
            Some(p) => format!("{p}-{friendly}"),
            None => friendly,
        };
        if !metadata_path(&name).exists() {
            return name;
        }
    }

    // Fallback: append timestamp suffix for guaranteed uniqueness
    let friendly = names::generate();
    let ts = chrono::Local::now().format("%H%M%S");
    match &prefix {
        Some(p) => format!("{p}-{friendly}-{ts}"),
        None => format!("{friendly}-{ts}"),
    }
}

/// Session manager for factory sessions
pub struct SessionManager {
    /// Base directory for session data
    pub sessions_dir: PathBuf,
}

impl SessionManager {
    /// Create a new session manager
    pub fn new() -> Self {
        Self {
            sessions_dir: sessions_dir(),
        }
    }

    pub fn for_home_read_only(home: &Path) -> Self {
        Self {
            sessions_dir: home.join(".cas").join(SESSIONS_DIR),
        }
    }

    /// Ensure the sessions directory exists
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.sessions_dir)
    }

    /// List all active sessions
    pub fn list_sessions(&self) -> std::io::Result<Vec<SessionInfo>> {
        self.ensure_dir()?;
        self.cleanup_orphan_sockets()?;
        self.list_sessions_read_only()
    }

    /// A status receipt must not create session state just to inspect it.
    pub fn list_sessions_read_only(&self) -> std::io::Result<Vec<SessionInfo>> {
        let paths = match crate::fs_stamp::listed(&self.sessions_dir, |path| {
            path.extension().is_some_and(|ext| ext == "json")
        }) {
            Ok(paths) => paths,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };

        let mut sessions = Vec::new();

        for path in paths {
            if let Ok(metadata) = self.load_metadata(&path) {
                let is_running = daemon_identity_is_live(&metadata);
                let socket_exists = Path::new(&metadata.socket_path).exists();

                sessions.push(SessionInfo {
                    name: metadata.name.clone(),
                    metadata,
                    is_running,
                    socket_exists,
                });
            }
        }

        // Sort by creation time (newest first)
        sessions.sort_by(|a, b| b.metadata.created_at.cmp(&a.metadata.created_at));

        Ok(sessions)
    }

    /// Find a running session by name (or return the most recent if no name given)
    pub fn find_session(&self, name: Option<&str>) -> std::io::Result<Option<SessionInfo>> {
        let sessions = self.list_sessions()?;

        if let Some(name) = name {
            // Find by exact name
            Ok(sessions.into_iter().find(|s| s.name == name))
        } else {
            // Return the most recent running session
            Ok(sessions.into_iter().find(|s| s.can_attach()))
        }
    }

    /// Find a running session for the current project
    pub fn find_session_for_project(
        &self,
        name: Option<&str>,
        project_dir: &str,
    ) -> std::io::Result<Option<SessionInfo>> {
        let sessions = self.list_sessions()?;

        if let Some(name) = name {
            // Find by exact name (ignore project filter when name is explicit)
            Ok(sessions.into_iter().find(|s| s.name == name))
        } else {
            // Return the most recent running session that matches this project
            Ok(sessions.into_iter().find(|s| {
                s.can_attach()
                    && s.metadata
                        .project_dir
                        .as_ref()
                        .is_some_and(|p| p == project_dir)
            }))
        }
    }

    /// Save the metadata a running daemon publishes, naming the store it
    /// tracks its worker process groups in. Every daemon start path saves
    /// through here, so `cas kill` can reap a SIGKILLed daemon's workers
    /// even when it ran under CAS_ROOT (cas-4b42, cas-fcb0).
    pub fn save_daemon_metadata(
        &self,
        mut metadata: SessionMetadata,
        cas_dir: &Path,
    ) -> std::io::Result<SessionMetadata> {
        metadata.cas_root = Some(cas_dir.to_string_lossy().to_string());
        self.save_metadata(&metadata)?;
        crate::timings::launch_mark(&metadata.name, "daemon_up");
        Ok(metadata)
    }

    pub fn live_metadata(&self, name: &str) -> Option<SessionMetadata> {
        if !valid_session_name(name) { return None; }
        let metadata = self.load_metadata(&self.sessions_dir.join(format!("{name}.json"))).ok()?;
        (metadata.name == name && daemon_identity_is_live(&metadata)).then_some(metadata)
    }

    /// Separate from active discovery, so a receipt never becomes a daemon candidate.
    pub fn record_ended(&self, name: &str, ended: SessionEndOutcome) -> std::io::Result<()> {
        if !valid_session_name(name) {
            return Err(std::io::Error::other("invalid session name"));
        }
        let metadata = self.load_metadata(&self.sessions_dir.join(format!("{name}.json")))?;
        if metadata.name != name { return Err(std::io::Error::other("session metadata name mismatch")); }
        write_end_receipt(&self.sessions_dir, &EndedSession { metadata, ended })
    }

    /// A daemon that never came up saved no metadata, so its receipt carries the start's own.
    pub fn record_failed_start(&self, metadata: SessionMetadata, reason: String) -> std::io::Result<()> {
        write_end_receipt(&self.sessions_dir, &EndedSession {
            metadata,
            ended: SessionEndOutcome {
                at: Utc::now().to_rfc3339(), reason,
                workers_stopped: Vec::new(), worker_states: Vec::new(), orphans: Vec::new(), unverified: Vec::new(),
            },
        })
    }

    /// The one recorded birth that owns a name, without creating session
    /// state: its end receipt, or the active metadata a crashed daemon leaves.
    /// A newer active birth owns the name over an older end receipt.
    pub fn recorded_birth(&self, name: &str) -> Option<SessionMetadata> {
        if !valid_session_name(name) { return None; }
        let active = self.load_metadata(&self.sessions_dir.join(format!("{name}.json"))).ok()
            .filter(|metadata| metadata.name == name);
        let ended = fs::read(self.sessions_dir.join("ended").join(format!("{name}.json"))).ok()
            .and_then(|bytes| serde_json::from_slice::<EndedSession>(&bytes).ok())
            .map(|receipt| receipt.metadata)
            .filter(|metadata| metadata.name == name);
        match (active, ended) {
            (Some(active), Some(ended)) => {
                let born = |metadata: &SessionMetadata| chrono::DateTime::parse_from_rfc3339(&metadata.created_at).ok();
                Some(if born(&active).zip(born(&ended)).is_some_and(|(active, ended)| active > ended) { active } else { ended })
            }
            (active, ended) => ended.or(active),
        }
    }

    /// Receipts land by rename, so the directory's stamp changes with each
    /// one; the hub lists them on every Commander poll, so they are reread
    /// only then. A receipt that fails to read leaves nothing cached.
    pub fn ended_sessions(&self) -> std::io::Result<Vec<EndedSession>> {
        static CACHE: std::sync::Mutex<Option<HashMap<PathBuf, (crate::fs_stamp::Stamp, Vec<EndedSession>)>>> =
            std::sync::Mutex::new(None);
        let lock = || CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = self.sessions_dir.join("ended");
        let stamp = crate::fs_stamp::settled(&dir);
        if let Some(stamp) = stamp
            && let Some((seen, receipts)) = lock().get_or_insert_default().get(&dir)
            && *seen == stamp
        {
            return Ok(receipts.clone());
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut complete = true;
        let mut receipts: Vec<EndedSession> = entries.filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()?.to_str()? != "json" { return None; }
            let receipt = fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
            complete &= receipt.is_some();
            receipt
        }).collect();
        receipts.sort_by(|a, b| b.ended.at.cmp(&a.ended.at));
        receipts.truncate(100);
        let mut cache = lock();
        let cache = cache.get_or_insert_default();
        match stamp.filter(|_| complete) {
            Some(stamp) => cache.insert(dir, (stamp, receipts.clone())),
            None => cache.remove(&dir),
        };
        Ok(receipts)
    }

    /// Recorded and ended session names, reread only when either directory's
    /// entries change since `seen`; `Ok(None)` means unchanged. A record that
    /// fails to parse (one caught mid-write) leaves `seen` empty so the next
    /// call reads again.
    pub fn names_if_changed(&self, seen: &mut Option<[crate::fs_stamp::Stamp; 2]>) -> std::io::Result<Option<Vec<String>>> {
        let ended = self.sessions_dir.join("ended");
        let stamp = crate::fs_stamp::settled(&self.sessions_dir).zip(crate::fs_stamp::settled(&ended))
            .map(|(sessions, ended)| [sessions, ended]);
        if stamp.is_some() && *seen == stamp {
            return Ok(None);
        }
        let mut complete = true;
        let mut names = Vec::new();
        match fs::read_dir(&self.sessions_dir) {
            Ok(entries) => for entry in entries {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    match self.load_metadata(&path) {
                        Ok(metadata) => names.push(metadata.name),
                        Err(_) => complete = false,
                    }
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        names.extend(self.ended_sessions()?.into_iter().map(|receipt| receipt.metadata.name));
        *seen = stamp.filter(|_| complete);
        Ok(Some(names))
    }

    /// Save session metadata
    pub fn save_metadata(&self, metadata: &SessionMetadata) -> std::io::Result<()> {
        if !valid_session_name(&metadata.name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid session name",
            ));
        }
        self.ensure_dir()?;
        let base = self
            .sessions_dir
            .parent()
            .ok_or_else(|| std::io::Error::other("missing session base"))?;
        let _lock = socket_cleanup::namespace_lock(base)?;
        let path = self.sessions_dir.join(format!("{}.json", metadata.name));
        let json = serde_json::to_string_pretty(metadata)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }

    pub fn lock_inventory(&self, reap: bool) -> std::io::Result<Option<fs::File>> {
        socket_cleanup::inventory_lock(&self.sessions_dir, reap)
    }

    pub fn reap_dead_record_locked(
        &self,
        path: &Path,
        expected: &[u8],
        gui_identity: Option<(u64, u64)>,
    ) -> std::io::Result<bool> {
        socket_cleanup::reap_metadata_locked(&self.sessions_dir, path, expected, gui_identity)
    }

    /// Load session metadata from a file
    fn load_metadata(&self, path: &Path) -> std::io::Result<SessionMetadata> {
        let json = crate::config::read_cached_text(path)?;
        serde_json::from_str(&json)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Remove session metadata (called on clean shutdown).
    pub fn remove_metadata(&self, session_name: &str) -> std::io::Result<()> {
        self.remove_metadata_matching(session_name, None, false).map(|_| ())
    }

    /// A lifecycle caller already inspected this birth. A replacement saved
    /// while it waited must keep both its metadata and its live status.
    pub fn remove_metadata_if_current(&self, expected: &SessionMetadata) -> std::io::Result<bool> {
        self.remove_metadata_matching(&expected.name, Some(expected), false)
    }

    fn remove_metadata_matching(&self, session_name: &str, expected: Option<&SessionMetadata>, require_dead: bool) -> std::io::Result<bool> {
        if !valid_session_name(session_name) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid session name"));
        }
        let base = self.sessions_dir.parent().ok_or_else(|| std::io::Error::other("missing session base"))?;
        // Socket cleanup supplies its own namespace lock and native holder
        // proof. Acquire the metadata lock only after those operations finish.
        for socket in [format!("factory-{session_name}.sock"), format!("factory-{session_name}.gui.sock")] {
            socket_cleanup::remove_if_unheld(&base.join(socket), &self.sessions_dir)?;
        }
        if !self.sessions_dir.exists() { return Ok(false); }
        let _lock = socket_cleanup::namespace_lock(base)?;
        let path = self.sessions_dir.join(format!("{session_name}.json"));
        let _record_lock = socket_cleanup::metadata_lock(&path)?;
        let removed = match self.load_metadata(&path) {
            Ok(metadata) => {
                if metadata.name != session_name { return Err(std::io::Error::other("session metadata name mismatch")); }
                if expected.is_some_and(|expected| !same_session_birth(expected, &metadata))
                    || (require_dead && daemon_identity_is_live(&metadata)) {
                    return Ok(false);
                }
                retain_end_receipt(&self.sessions_dir, &metadata)?;
                fs::remove_file(path)?;
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        // The pinned provisioner lives exactly as long as its session.
        match fs::remove_dir_all(provisioner_pin_dir(&self.sessions_dir, session_name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        Ok(removed)
    }

    /// Clean up stale sessions (daemon not running)
    pub fn cleanup_stale(&self) -> std::io::Result<usize> {
        let sessions = self.list_sessions()?;
        let mut cleaned = 0;

        for session in sessions {
            if !session.is_running {
                if self.remove_metadata_matching(&session.name, Some(&session.metadata), true).unwrap_or(false) {
                    cleaned += 1;
                }
            }
        }

        Ok(cleaned)
    }

    /// Reclaim only owned, unheld factory socket entries. Dead records remain
    /// visible as dead until explicitly cleaned; read-only discovery never GCs.
    fn cleanup_orphan_sockets(&self) -> std::io::Result<()> {
        let Some(base) = self.sessions_dir.parent() else {
            return Ok(());
        };
        let sockets = crate::fs_stamp::listed(base, |path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("factory-") && name.ends_with(".sock"))
        })?;
        for socket in sockets {
            socket_cleanup::remove_if_unheld(&socket, &self.sessions_dir)?;
        }
        Ok(())
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

/// One filename component, shared by the CLI registry and the hub's session operations.
pub fn valid_session_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// The running executable's build, even after the installed binary changes.
pub fn build_hash() -> &'static str {
    cas_factory_ops::host::host().build_identity().0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_absent_metadata_is_idempotent_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        SessionManager::new().remove_metadata("absent").unwrap();
        assert!(!sessions_dir().exists());
    }

    #[test]
    fn test_generate_session_name_without_project() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let name = generate_session_name(None);
        // Should be adjective-noun-number format (e.g., "swift-falcon-42")
        let parts: Vec<&str> = name.split('-').collect();
        assert_eq!(parts.len(), 3, "Name should have 3 parts: {name}");
    }

    #[test]
    fn test_generate_session_name_with_project() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let name = generate_session_name(Some("/home/user/my-project"));
        // Should be project-adjective-noun-number (e.g., "my-project-swift-falcon-42")
        assert!(
            name.starts_with("my-project-"),
            "Name should start with project name: {name}"
        );
    }

    #[test]
    fn test_find_session_for_project() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();

        // When no sessions exist, should return None
        let result = manager
            .find_session_for_project(None, "/some/project")
            .unwrap();
        assert!(
            result.is_none()
                || result.unwrap().metadata.project_dir != Some("/some/project".to_string())
        );
    }

    #[test]
    fn test_session_manager_no_sessions() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        // Characterization: find_session_for_project returns None when no sessions exist
        let manager = SessionManager::new();
        let result = manager
            .find_session_for_project(None, "/nonexistent/project/path")
            .unwrap();
        assert!(result.is_none());
    }
}
