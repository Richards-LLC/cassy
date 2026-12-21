use super::*;

impl FactoryApp {
    /// Defer epic-focus writes to the caller (the daemon's store worker).
    pub fn set_deferred_session_metadata_writes(&mut self, deferred: bool) {
        self.deferred_session_metadata_writes = deferred;
    }

    /// Publish changed pane identities, including a same-name replacement's
    /// new PID. This never performs filesystem work on the daemon loop.
    pub fn take_worker_roster_write(
        &mut self,
    ) -> Option<(PathBuf, Vec<crate::factory::protocol::AgentInfo>)> {
        let session = self.factory_session.as_deref()?;
        let roster: Vec<_> = self
            .worker_names
            .iter()
            .map(|name| (name.clone(), self.mux.pane_process_group_id(name)))
            .collect();
        if self.last_worker_roster_write.as_ref() == Some(&roster) {
            return None;
        }
        self.last_worker_roster_write = Some(roster.clone());
        let workers = roster.into_iter().map(|(name, pid)| {
            let worktree_path = self.worktree_manager.as_ref().map(|manager| {
                manager.worktree_path_for_worker(&name).to_string_lossy().into_owned()
            });
            crate::factory::protocol::AgentInfo { name, pid, worktree_path }
        }).collect();
        Some((crate::factory::session::metadata_path(session), workers))
    }

    /// Reconcile the durable, session-scoped supervisor hold set into the
    /// director's live idle/stall gate. A transient metadata read failure is
    /// deliberately a no-op: it must not silently release an existing hold.
    pub(super) fn apply_session_metadata_worker_holds(&mut self) {
        let Some(session_name) = self.factory_session.as_deref() else {
            return;
        };
        let Some(held_workers) = worker_holds_from_session_metadata_named(session_name) else {
            return;
        };
        self.apply_worker_holds(&held_workers);
    }

    /// The holds the latest snapshot job read (cas-3b16); unavailable
    /// metadata keeps the current holds.
    pub(in crate::factory) fn apply_snapshot_worker_holds(&mut self) {
        if self.factory_session.is_none() {
            return;
        }
        let Some(held_workers) = self.session_progress.held_workers.clone() else {
            return;
        };
        self.apply_worker_holds(&held_workers);
    }

    /// A changed supervisor-stall tracker to write to the session metadata,
    /// off the loop (cas-3b16).
    pub fn take_supervisor_stall_write(
        &mut self,
    ) -> Option<(PathBuf, crate::factory::director::SupervisorStallTracker)> {
        self.pending_supervisor_stall_write.take()
    }

    fn apply_worker_holds(&mut self, held_workers: &HashSet<String>) {
        for worker in self.worker_names.clone() {
            if held_workers.contains(&worker) && !self.event_detector.is_worker_held(&worker) {
                self.event_detector.mark_worker_hold(&worker);
            } else if !held_workers.contains(&worker) && self.event_detector.is_worker_held(&worker)
            {
                self.event_detector.clear_worker_hold(&worker);
            }
        }
    }
}

pub fn persist_session_metadata_delivery_mode_at(
    path: &std::path::Path,
    delivery_mode: cas_types::DeliveryMode,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.delivery_mode = delivery_mode;
    })
}

/// End pending and suspended waits when workers leave this factory. Captured
/// IDs keep cancellation possible after SessionEnd has deleted the agent row.
pub fn cancel_worker_reminders(
    cas_dir: &std::path::Path,
    session_name: &str,
    workers: &[String],
    known_ids: &[String],
) {
    let reminders = match crate::store::open_reminder_store(cas_dir) {
        Ok(reminders) => reminders,
        Err(error) => {
            tracing::warn!(factory_session = %session_name, %error, "failed to open leaving workers reminder store");
            return;
        }
    };
    let mut ids: Vec<String> = known_ids.to_vec();
    match crate::store::open_agent_store(cas_dir).map_err(|error| error.to_string())
        .and_then(|store| store.list(None).map_err(|error| error.to_string()))
    {
        Ok(agents) => ids.extend(agents.into_iter().filter(|agent| {
            workers.contains(&agent.name) && agent.factory_session.as_deref() == Some(session_name)
        }).map(|agent| agent.id)),
        Err(error) => tracing::warn!(factory_session = %session_name, %error, "failed to list leaving workers"),
    }
    ids.sort();
    ids.dedup();
    let rows = reminders.list_all_pending().and_then(|mut pending| {
        pending.extend(reminders.list_suspended(None)?);
        Ok(pending)
    });
    match rows {
        Ok(rows) => for row in rows.into_iter().filter(|row| ids.contains(&row.owner_id) || ids.contains(&row.target_id)) {
            if let Err(error) = reminders.cancel(row.id, &row.owner_id) {
                tracing::warn!(reminder_id = row.id, %error, "failed to cancel leaving worker reminder");
            }
        },
        Err(error) => tracing::warn!(%error, "failed to read leaving workers reminders"),
    }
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
    if std::env::var("CAS_AGENT_ROLE").ok().as_deref() != Some("supervisor") {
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
    let path = crate::factory::session::metadata_path(&session);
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
    crate::factory::director::SupervisorStallTracker,
)> {
    let metadata = session_metadata_named(session)?;
    Some((
        metadata.last_supervisor_mcp_call_at,
        metadata.supervisor_stall,
    ))
}

/// One read of the session metadata the supervisor-stall check and the
/// worker-hold gate use (cas-3b16: taken by the snapshot and delivery jobs,
/// never on the loop).
#[derive(Debug, Clone, Default)]
pub struct SessionProgressRead {
    /// The supervisor's last MCP call and the persisted stall tracker;
    /// `None` when the metadata is unavailable or malformed.
    pub progress: Option<(
        Option<chrono::DateTime<chrono::Utc>>,
        crate::factory::director::SupervisorStallTracker,
    )>,
    /// The worker hold set; `None` when the metadata is unavailable.
    pub held_workers: Option<HashSet<String>>,
    /// The operator holds the next move: an open operator ask, or the
    /// session is on operator-requested standby (cas-bff7). No stall wakes.
    pub awaiting_operator: bool,
    /// cas-2f10: the other supervisor (`name@machine`) holding the live crown,
    /// whom the idle staffing nudge sends this one to for a share of the work.
    pub crown_peer: Option<String>,
    /// cas-25ad: parked deliveries whose effective target is their
    /// repository's default branch, by task id, with that branch. Read only
    /// beside a crown peer: merging there is lead-only, so they are the peer's.
    pub crown_merges: std::collections::HashMap<String, String>,
    /// The idle-factory wake could not land right now: the project is held or
    /// no worker slot is free (cas-979c). Read with the delivery, never the
    /// snapshot, so it costs a machine census only when a wake is due.
    pub idle_wake_blocked: bool,
    /// The focused epic, when its notes already carry a passing
    /// `ASSEMBLY_PROOF` (GH #2825): its integration gate has run, so "assemble
    /// the epic" is no next step however long its close stays held.
    pub assembled_epic: Option<String>,
    /// Future measurements backed by a successful release, by epic.
    pub post_release_until: HashMap<String, DateTime<Utc>>,
}

pub(super) fn session_metadata_named(session: &str) -> Option<SessionMetadata> {
    let json = crate::config::read_cached_text(&metadata_path(session)).ok()?;
    serde_json::from_str(&json).ok()
}

/// Read [`SessionProgressRead`] for one factory session. Blocks on the file.
pub fn session_progress_named(session: &str) -> SessionProgressRead {
    let Some(metadata) = session_metadata_named(session) else {
        return SessionProgressRead::default();
    };
    SessionProgressRead {
        progress: Some((metadata.last_supervisor_mcp_call_at, metadata.supervisor_stall)),
        held_workers: Some(metadata.held_workers.into_iter().collect()),
        awaiting_operator: false,
        crown_peer: None,
        crown_merges: std::collections::HashMap::new(),
        idle_wake_blocked: false,
        assembled_epic: None,
        post_release_until: HashMap::new(),
    }
}

pub(super) fn stall_session_progress_named(
    cas_dir: &std::path::Path,
    session: &str,
    focused_epic: Option<&str>,
) -> SessionProgressRead {
    let mut progress = session_progress_named(session);
    if progress.progress.is_none() { return progress }
    progress.crown_peer = crate::cloud::crown::snapshot(cas_dir)
        .filter(|crown| {
            crown.holder.expires_at > Utc::now()
                && crate::cloud::crown::session_supervisor(cas_dir, session)
                    .is_some_and(|supervisor| crown.holder.agent_id != supervisor)
        })
        .map(|crown| format!("{}@{}", crown.holder.name, crown.holder.machine));
    if progress.crown_peer.is_some()
        && let Ok(tasks) = crate::store::open_task_store(cas_dir)
    {
        use cas_store::TaskStore as _;
        progress.crown_merges = tasks
            .list(Some(cas_types::TaskStatus::AwaitingMerge))
            .unwrap_or_default()
            .iter()
            .filter_map(|task| {
                crate::factory_delivery_wake::crown_merge(cas_dir, task)
                    .map(|(_, trunk)| (task.id.clone(), trunk))
            })
            .collect();
    }
    progress.assembled_epic = focused_epic
        .and_then(|epic| {
            use cas_store::TaskStore as _;
            crate::store::open_task_store(cas_dir).ok()?.get(epic).ok()
        })
        .filter(|epic| {
            services().assembly_proof_line(&epic.notes).is_some()
        })
        .map(|epic| epic.id);
    // cas-bff7: standby wakes the pane for lifecycle rows, and a stall relay
    // is one, so the stall check itself must stand down.
    progress.awaiting_operator = crate::factory_standby::active(cas_dir, session)
        || crate::store::open_prompt_queue_store(cas_dir)
            .ok()
            .and_then(|queue| queue.conversation_open_attention(session, "*").ok())
            .map(|rows| rows.into_iter().any(|row| {
                row.kind.as_deref() == Some("ask") || (row.kind.is_none()
                    && serde_json::from_str::<serde_json::Value>(&row.prompt).is_ok_and(|body| body["kind"] == "ask"))
            }))
            .unwrap_or(true);
    progress
}

pub fn persist_session_metadata_supervisor_stall_at(
    path: &std::path::Path,
    tracker: &crate::factory::director::SupervisorStallTracker,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.supervisor_stall = tracker.clone();
    })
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

pub(super) fn atomic_write_session_metadata(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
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

pub(super) fn atomic_write_session_metadata_via_temp_path(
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
