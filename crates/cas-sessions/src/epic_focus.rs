//! The epic a session's metadata pins or defaults to.

use super::session_metadata::session_metadata_named;
use cas_delivery::factory_wire::protocol::SessionMetadata;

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

/// The pinned/default epic is shared session state, not only a TUI concern.
/// Keep the private focus-source detail inside `app`; hook consumers only need
/// the resolved identifier for bounded domain conditioning.
pub fn preferred_epic_id_from_session_metadata() -> Option<String> {
    preferred_epic_focus_from_session_metadata().epic_id
}

/// The same resolution for a NAMED session rather than this process's own
/// (cas-5087).
///
/// Session metadata lives in one shared `~/.cas/sessions/` directory, so a
/// supervisor can read what another live supervisor on this clone declared it
/// is running. That is the whole point: `worker_status` is read before a gate,
/// and "who else is here" is only half the answer without "and what are they
/// in the middle of".
pub fn preferred_epic_id_from_session_metadata_named(session: &str) -> Option<String> {
    preferred_epic_focus_from_session_metadata_named(session).epic_id
}
