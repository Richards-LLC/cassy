use super::*;

/// Resolve the branch recorded on the active epic task.
///
/// The task store is authoritative because an operator may deliberately move
/// or rename an epic branch after creation (stacked epics are one example).
/// Title-derived naming remains only as a compatibility fallback for legacy
/// epic summaries that predate persisted `branch` metadata.
pub fn epic_branch_for_state(data: &DirectorData, state: &EpicState) -> Option<String> {
    let EpicState::Active {
        epic_id,
        epic_title,
    } = state
    else {
        return None;
    };

    data.epic_tasks
        .iter()
        .find(|epic| epic.id == *epic_id)
        .and_then(|epic| epic.branch.clone())
        .or_else(|| Some(epic_branch_name(epic_title, epic_id)))
}

/// cas-889d / cas-9eae: determine whether a task belongs to the current
/// factory session for director visibility purposes (i.e. whether it
/// should remain in the `ready_tasks`/`in_progress_tasks` buckets the
/// event detector watches for disappearance).
///
/// A task is visible when either:
///   - its `epic` field matches the currently-tracked `epic_id`, OR
///   - it has no epic link yet (a read race between the task-list and
///     dependency-list queries — a newly created task may not yet have
///     its parent-child dependency visible) AND its assignee is a
///     current-session worker, checked by BOTH display name
///     (`allowed_names`) and session ID (`allowed_session_ids`).
///
/// The dual assignee check exists because `Task.assignee` is always a
/// session ID in the DB, but some construction paths (tests, legacy
/// manual assignment) use the display name. Dropping a genuinely
/// in-progress task from this view — because only one of the two
/// representations was checked — causes the event detector
/// (`DirectorEventDetector::detect_changes_at`) to see it "disappear"
/// from the tracked active sets and fire a fabricated `TaskCompleted`,
/// which the director then broadcasts as "has closed task X" even though
/// the task's real status never left `InProgress`. This is the standalone,
/// directly-testable form of the predicate used by
/// `filter_director_agents_to_current_session` — extracted so the
/// invariant that ultimately gates the "has closed task" broadcast has
/// unit coverage without constructing a full `FactoryApp`.
pub fn task_belongs_to_current_session(
    task: &cas_factory::TaskSummary,
    epic_id: &str,
    allowed_names: &std::collections::HashSet<String>,
    allowed_session_ids: &std::collections::HashSet<String>,
) -> bool {
    task.epic.as_deref() == Some(epic_id)
        || (task.epic.is_none()
            && (allowed_names.iter().any(|name| cas_types::task_assignee_matches(task.assignee.as_deref(), "", name))
                || allowed_session_ids.iter().any(|id| cas_types::task_assignee_matches(task.assignee.as_deref(), id, ""))))
}

impl FactoryApp {
    pub(super) fn set_active_epic(
        &mut self,
        epic_id: &str,
        epic_title: &str,
        source: EpicFocusSource,
    ) -> EpicState {
        let previous = std::mem::replace(
            &mut self.epic_state,
            EpicState::Active {
                epic_id: epic_id.to_string(),
                epic_title: epic_title.to_string(),
            },
        );
        self.current_epic_id = Some(epic_id.to_string());
        self.current_epic_source = Some(source);
        if source == EpicFocusSource::SessionDefault {
            self.persist_current_epic_id();
        }
        previous
    }

    pub(super) fn source_for_detected_epic_started(&self, epic_id: &str) -> EpicFocusSource {
        // cas-4491f: the focus the latest snapshot job read; a caller that
        // never applied one (a direct test, say) reads the metadata itself.
        let focus = self
            .session_focus
            .clone()
            .unwrap_or_else(preferred_epic_focus_from_session_metadata);
        if focus.epic_id.as_deref() == Some(epic_id) {
            focus.source.unwrap_or(EpicFocusSource::Inference)
        } else {
            EpicFocusSource::Inference
        }
    }

    pub(super) fn can_adopt_detected_epic_started(&self, epic_id: &str, source: EpicFocusSource) -> bool {
        match source {
            EpicFocusSource::Pinned | EpicFocusSource::SessionDefault => true,
            EpicFocusSource::Inference => {
                inferred_epic_is_displayable(&self.director_data, epic_id)
            }
        }
    }

    fn persist_current_epic_id(&mut self) {
        let Some(epic_id) = self.current_epic_id.clone() else {
            return;
        };
        self.write_epic_focus(Some(epic_id));
    }

    pub(super) fn clear_persisted_current_epic_id(&mut self) {
        self.write_epic_focus(None);
    }

    /// Persist the session's epic focus (`None` clears it). With deferred
    /// writes (the daemon, cas-5e72) this only records the write, replacing
    /// any earlier one not yet handed off; the daemon runs it on its store
    /// worker, in order, so the last focus change wins.
    fn write_epic_focus(&mut self, epic_id: Option<String>) {
        let Some(session_name) = self.factory_session.as_deref() else {
            return;
        };
        let path = metadata_path(session_name);
        if self.deferred_session_metadata_writes {
            self.pending_epic_focus_write = Some((path, epic_id));
            return;
        }
        persist_epic_focus_at(&path, epic_id.as_deref());
    }

    /// Set the epic focus the latest snapshot read (tests).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_session_focus_for_test(&mut self, epic_id: &str, source: EpicFocusSource) {
        self.session_focus = Some(SessionEpicFocus {
            epic_id: Some(epic_id.to_string()),
            source: Some(source),
        });
    }

    /// The latest deferred epic-focus write, for [`persist_epic_focus_at`]
    /// off the loop.
    pub fn take_epic_focus_write(&mut self) -> Option<(PathBuf, Option<String>)> {
        self.pending_epic_focus_write.take()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn apply_session_metadata_focus(&mut self) {
        let focus = preferred_epic_focus_from_session_metadata();
        self.apply_epic_focus(focus);
    }

    /// Adopt the session's epic focus (cas-4491f: as read by the snapshot
    /// job, never on the loop).
    pub(in crate::factory) fn apply_epic_focus(&mut self, focus: SessionEpicFocus) {
        self.session_focus = Some(focus.clone());

        // cas-6945: only short-circuit when something is already tracked.
        // The event detector's `EpicStarted` is edge-triggered on the
        // epic's Open+branch/InProgress transition (see
        // events::test_no_duplicate_epic_started_for_existing_open_with_branch).
        // In the normal supervisor sequence the epic branch is auto-created
        // at `task create` time, before any worker exists — so that
        // transition happens, `EpicStarted` fires once, gets rejected by
        // `inferred_epic_is_displayable` (no subtask has an assignee yet),
        // and never refires even after a worker later starts a subtask and
        // picks up an assignee (the `task action=start` fix, also
        // cas-6945). Without retrying resolution on every tick while
        // nothing is tracked, the epic silently never adopts. Once
        // something IS tracked, behavior is unchanged from before.
        let already_synced = self.current_epic_id.is_some()
            && self.current_epic_id.as_deref() == focus.epic_id.as_deref()
            && (focus.epic_id.is_none() || self.current_epic_source == focus.source);
        if already_synced {
            // Branch metadata can change while the focused epic ID stays the
            // same. Keep spawn state live even on this fast path.
            self.epic_branch = epic_branch_for_state(&self.director_data, &self.epic_state);
            return;
        }

        let epic_state = resolve_epic_state_for_focus(&self.director_data, &focus);
        self.current_epic_id = epic_state.epic_id().map(str::to_string);
        self.current_epic_source = epic_state
            .epic_id()
            .map(|_| focus.source.unwrap_or(EpicFocusSource::Inference));
        self.epic_branch = epic_branch_for_state(&self.director_data, &epic_state);
        self.epic_state = epic_state;
    }
}

/// A change in epic state
#[derive(Debug, Clone)]
pub enum EpicStateChange {
    /// An epic was started
    Started {
        epic_id: String,
        epic_title: String,
        previous_state: EpicState,
    },
    /// An epic was completed
    Completed { epic_id: String, epic_title: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpicFocusSource {
    Pinned,
    SessionDefault,
    Inference,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionEpicFocus {
    pub epic_id: Option<String>,
    pub source: Option<EpicFocusSource>,
}

/// Detect the initial epic state from loaded data.
///
/// If `preferred_epic_id` is set (from session metadata or explicit tracking),
/// look it up directly instead of scanning all epics. Falls back to scanning
/// if the preferred epic is not found or is closed.
pub fn detect_epic_state(data: &DirectorData, preferred_epic_id: Option<&str>) -> EpicState {
    use cas_types::TaskStatus;

    // If we have an explicit epic ID, try to use it directly (skip scanning)
    if let Some(epic_id) = preferred_epic_id {
        if let Some(epic) = data.epic_tasks.iter().find(|e| e.id == epic_id) {
            if epic.status != TaskStatus::Closed {
                return EpicState::Active {
                    epic_id: epic.id.clone(),
                    epic_title: epic.title.clone(),
                };
            }
        }
    }

    // Find an in-progress epic first (highest priority)
    for epic in &data.epic_tasks {
        if epic.status == TaskStatus::InProgress {
            return EpicState::Active {
                epic_id: epic.id.clone(),
                epic_title: epic.title.clone(),
            };
        }
    }

    // Fall back to open epics that have a branch set (auto-created branch).
    // Prefer epics with active subtasks (in-progress > ready) over stale ones.
    // This prevents stale cross-project epics from shadowing the active epic.
    // The picker is shared with the runtime EpicStarted event detector so the
    // two paths cannot disagree on which Open-with-branch epic is "best" —
    // divergence there caused a mid-session hijack bug (see task cas-4181).
    if let Some(best) = crate::factory::director::pick_best_open_branch_epic(
        &data.epic_tasks,
        &data.in_progress_tasks,
        &data.ready_tasks,
    ) {
        return EpicState::Active {
            epic_id: best.id.clone(),
            epic_title: best.title.clone(),
        };
    }

    // Completing state is transitioned to via handle_epic_events() when EpicCompleted fires
    // Initial state detection only identifies Active epics; Completing is a transient state
    EpicState::Idle
}

pub fn resolve_epic_state_for_focus(
    data: &DirectorData,
    focus: &SessionEpicFocus,
) -> EpicState {
    match focus.source {
        Some(EpicFocusSource::Pinned | EpicFocusSource::SessionDefault) => {
            detect_epic_state(data, focus.epic_id.as_deref())
        }
        Some(EpicFocusSource::Inference) | None => {
            let state = detect_epic_state(data, None);
            match state.epic_id() {
                Some(epic_id) if inferred_epic_is_displayable(data, epic_id) => state,
                Some(_) => EpicState::Idle,
                None => state,
            }
        }
    }
}

pub fn inferred_epic_is_displayable(data: &DirectorData, epic_id: &str) -> bool {
    data.in_progress_tasks
        .iter()
        .chain(data.ready_tasks.iter())
        .any(|task| {
            task.epic.as_deref() == Some(epic_id)
                && crate::factory::director::tasks::task_assigned_to_session_agent(task, data)
        })
}

#[cfg(any(test, feature = "test-support"))]
pub fn preferred_epic_id_from_session_metadata_named(session_name: &str) -> Option<String> {
    preferred_epic_focus_from_session_metadata_named(session_name).epic_id
}

pub fn preferred_epic_focus_from_session_metadata() -> SessionEpicFocus {
    let Some(session_name) = std::env::var("CAS_FACTORY_SESSION").ok() else {
        return SessionEpicFocus::default();
    };
    preferred_epic_focus_from_session_metadata_named(&session_name)
}

pub fn preferred_epic_focus_from_session_metadata_named(
    session_name: &str,
) -> SessionEpicFocus {
    let Some(metadata) = session_metadata_named(session_name) else {
        return SessionEpicFocus::default();
    };
    preferred_epic_focus_from_metadata(&metadata)
}

#[cfg(any(test, feature = "test-support"))]
pub fn preferred_epic_id_from_metadata(metadata: &SessionMetadata) -> Option<String> {
    preferred_epic_focus_from_metadata(metadata).epic_id
}

pub fn preferred_epic_focus_from_metadata(metadata: &SessionMetadata) -> SessionEpicFocus {
    if let Some(epic_id) = metadata
        .pinned_epic_id
        .as_ref()
        .filter(|id| !id.trim().is_empty())
    {
        return SessionEpicFocus {
            epic_id: Some(epic_id.clone()),
            source: Some(EpicFocusSource::Pinned),
        };
    }

    if let Some(epic_id) = metadata.epic_id.as_ref().filter(|id| !id.trim().is_empty()) {
        return SessionEpicFocus {
            epic_id: Some(epic_id.clone()),
            source: Some(EpicFocusSource::SessionDefault),
        };
    }

    SessionEpicFocus::default()
}

pub fn persist_session_metadata_epic_id_at(
    path: &std::path::Path,
    epic_id: &str,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.epic_id = Some(epic_id.to_string());
    })
}

/// Write (or with `None`, clear) the session's epic focus. Blocks on the
/// metadata file and its lock, so the daemon runs it on its store worker
/// (cas-5e72).
pub fn persist_epic_focus_at(path: &std::path::Path, epic_id: Option<&str>) {
    let result = match epic_id {
        Some(epic_id) => persist_session_metadata_epic_id_at(path, epic_id),
        None => clear_session_metadata_epic_id_at(path),
    };
    if let Err(err) = result {
        tracing::warn!(
            path = %path.display(),
            epic_id = ?epic_id,
            error = %err,
            "failed to persist factory session epic focus"
        );
    }
}

pub fn clear_session_metadata_epic_id_at(path: &std::path::Path) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.epic_id = None;
    })
}

pub fn persist_session_metadata_pinned_epic_id_at(
    path: &std::path::Path,
    pinned_epic_id: Option<&str>,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.pinned_epic_id = pinned_epic_id.map(str::to_string);
    })
}
