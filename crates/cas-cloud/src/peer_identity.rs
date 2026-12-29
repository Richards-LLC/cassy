//! The identity a registration publishes so peers can find each other: the
//! metadata keys, this machine's label and the per-request discovery cap.
//! Peer discovery itself stays with the CLI.

use std::collections::HashMap;

use crate::types::Agent;

/// Metadata key carrying the repo's canonical id (e.g. `github.com/o/r`).
pub const META_CANONICAL_ID: &str = "canonical_id";
/// Metadata key carrying the project's configured `[project] display_name`,
/// for display only; [`META_CANONICAL_ID`] stays the identity. Empty when
/// none is configured.
pub const META_PROJECT_NAME: &str = "project_name";
/// Metadata key carrying the agent role (`supervisor`, `worker`, ...).
pub const META_ROLE: &str = "role";
/// Metadata key carrying the supervisor's epic focus.
pub const META_FOCUS: &str = "focus";
/// Metadata key carrying the title of the focused epic (cas-8522), so a
/// peer's declared ownership reads without a lookup in its store.
pub const META_FOCUS_TITLE: &str = "focus_title";
/// Metadata key carrying the factory session name.
pub const META_FACTORY_SESSION: &str = "factory_session";
/// Metadata key carrying the machine's hostname, for display.
pub const META_HOSTNAME: &str = "hostname";
/// Metadata key carrying the email of the Cassy Cloud user that registered
/// the agent (cas-d58d), so a peer can be labelled with its owner.
pub const META_OWNER: &str = "owner";
/// Metadata key carrying the branch checked out where the agent works
/// (cas-f707). Optional; empty when unknown or detached.
pub const META_BRANCH: &str = "branch";
/// Metadata key a supervisor publishes while its own harness refuses every
/// turn for an account reason (GH #1319): the harness's message, e.g.
/// "Login expired · Please run /login". Empty or absent when healthy.
pub const META_HARNESS_AUTH_FAILED: &str = "harness_auth_failed";
/// Metadata key carrying a JSON array of locally retired predecessor agent IDs
/// proven superseded by this supervisor registration within the same machine,
/// project, supervisor name and factory session (cas-6383).
pub const META_SUPERSEDES: &str = "supersedes_agent_ids";

/// Per-request cap for a peer lookup; status views must not hang on the cloud.
pub const DISCOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// This machine's label, as registration metadata ([`META_HOSTNAME`]) and
/// claim holders both record it: the hostname, else the generated machine
/// id. One function, so a claim and discovery name a machine the same way
/// (cas-f707).
pub fn machine_label() -> String {
    crate::device::DeviceConfig::hostname()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(Agent::get_or_generate_machine_id)
}

/// The cloud metadata a registration carries so peers can find each other:
/// the agent's own metadata plus role, repo identity, focus, factory session
/// and hostname. Empty values are omitted.
pub fn identity_metadata(
    agent: &Agent,
    canonical_id: Option<&str>,
    focus: Option<&str>,
    hostname: Option<&str>,
) -> HashMap<String, String> {
    let mut metadata = agent.metadata.clone();
    let mut put = |key: &str, value: Option<&str>| {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            metadata.insert(key.to_string(), value.to_string());
        }
    };
    put(META_ROLE, Some(&agent.role.to_string().to_lowercase()));
    put(META_CANONICAL_ID, canonical_id);
    put(META_FOCUS, focus);
    put(META_FACTORY_SESSION, agent.factory_session.as_deref());
    put(META_HOSTNAME, hostname);
    metadata
}
