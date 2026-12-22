//! One worker's OpenCode session, from the plugin's CAS-side projection.

use cas_mux::{
    OpenCodeLivenessVerdict, OpenCodeSessionState, load_opencode_session_state,
    opencode_session_state_path,
};
use std::path::Path;

/// Plugin signals are authoritative only for this bounded interval. After
/// expiry, a live process is reported as process evidence rather than as a
/// stale session claim.
pub const OPENCODE_SIGNAL_TTL_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeObservation {
    pub state: OpenCodeSessionState,
    pub verdict: OpenCodeLivenessVerdict,
}

/// Read one worker's CAS↔OpenCode projection. A missing or invalid mapping is
/// deliberately distinguishable from a Claude/Codex transcript miss.
pub fn observe(
    cas_root: &Path,
    cas_session_id: &str,
    now_ms: u64,
    process_alive: bool,
) -> Option<OpenCodeObservation> {
    if !valid_cas_session_key(cas_session_id) {
        return None;
    }
    let path = opencode_session_state_path(cas_root, cas_session_id);
    let state = load_opencode_session_state(&path).ok()?;
    if state.schema_version != cas_mux::OPENCODE_STATE_SCHEMA_VERSION
        || state.cas_session_id != cas_session_id
    {
        return None;
    }
    let verdict = state.liveness_verdict(now_ms, OPENCODE_SIGNAL_TTL_MS, process_alive);
    Some(OpenCodeObservation { state, verdict })
}

pub fn active_tool(observation: &OpenCodeObservation) -> bool {
    observation.state.active_tool.is_some()
}

fn valid_cas_session_key(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains("..")
}
