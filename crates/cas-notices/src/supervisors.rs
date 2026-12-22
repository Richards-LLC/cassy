//! Which supervisor a factory notice goes to.

use cas_store::AgentStore;
use cas_types::AgentRole;

#[cfg(test)]
mod tests;

/// Owning supervisor identity for lifecycle push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningSupervisor {
    /// Agent id used as `supervisor_queue.supervisor_id` (matches worker_died /
    /// queue_poll conventions — supervisors poll by agent id).
    pub agent_id: String,
    /// Display/pane name (for payloads and diagnostics).
    pub name: String,
}

/// Resolve the owning supervisor for a factory session.
///
/// Session isolation: only agents with `role == Supervisor` and matching
/// `factory_session` (via [`Agent::visible_to_factory_session`]) are considered.
/// Requires Active/Idle and a fresh heartbeat, then prefers registration recency.
pub fn resolve_owning_supervisor(
    agent_store: &dyn AgentStore,
    factory_session: Option<&str>,
) -> Option<OwningSupervisor> {
    let agents = agent_store.list(None).ok()?;
    best_supervisor(
        agents
            .into_iter()
            .filter(|a| a.role == AgentRole::Supervisor)
            .filter(|a| a.visible_to_factory_session(factory_session))
            .collect(),
    )
}

/// The supervisor row a relay should address among `candidates`.
pub fn best_supervisor(mut candidates: Vec<cas_types::Agent>) -> Option<OwningSupervisor> {
    candidates.retain(crate::supervisor_notices::is_live);
    if candidates.is_empty() {
        return None;
    }
    // Prefer Active/Idle over stale; then the SUCCESSOR identity; then stable
    // name order.
    //
    // cas-7787 (GH #160): the recency tiebreak is load-bearing, not cosmetic.
    // A supervisor whose Claude session restarts mid-factory-session
    // re-registers under the same pane name with a NEW agent id (in the
    // reported session, `smooth-octopus-84` ended up with four rows —
    // d3556091 from before the restart, then 3f2b69fa and ad32fcde registered
    // 157ms apart at 18:45:07). The old ordering broke that tie on `name` then
    // `id`, i.e. lexicographically on a UUID — an arbitrary coin flip that can
    // hand every subsequent relay to the identity the operator has already
    // walked away from. Ordering by registration recency makes the successor
    // session win deterministically, so a relay emitted after a restart is
    // addressed to the supervisor that actually exists.
    candidates.sort_by(|a, b| {
        use cas_types::AgentStatus;
        let rank = |s: &AgentStatus| match s {
            AgentStatus::Active => 0,
            AgentStatus::Idle => 1,
            _ => 2,
        };
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| b.registered_at.cmp(&a.registered_at))
            .then_with(|| b.last_heartbeat.cmp(&a.last_heartbeat))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let sup = &candidates[0];
    Some(OwningSupervisor {
        agent_id: sup.id.clone(),
        name: if sup.name.is_empty() {
            sup.id.clone()
        } else {
            sup.name.clone()
        },
    })
}

/// Owner notices may cross local supervisor sessions; worker operations may not.
pub fn resolve_notice_recipient(
    agent_store: &dyn AgentStore,
    session: Option<&str>,
) -> crate::supervisor_notices::Recipient {
    if let Some(owner) = resolve_owning_supervisor(agent_store, session)
        && let Ok(agent) = agent_store.get(&owner.agent_id)
    {
        return crate::supervisor_notices::Recipient::agent(&agent);
    }
    let agents = agent_store.list(None).unwrap_or_default();
    let name = session.and_then(session_metadata_supervisor_name);
    crate::supervisor_notices::resolve(&agents, name.as_deref(), session)
}

/// The supervisor name a factory session's metadata file records, if any.
pub fn session_metadata_supervisor_name(session: &str) -> Option<String> {
    // The session id comes from the agent registry; never let it name a path
    // outside the sessions directory.
    if session.contains('/') || session.contains('\\') || session.contains("..") {
        return None;
    }
    let text = std::fs::read_to_string(cas_runtime::factory_session::metadata_path(session)).ok()?;
    let metadata: serde_json::Value = serde_json::from_str(&text).ok()?;
    metadata
        .get("supervisor")?
        .get("name")?
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Collapse accidental duplicate registrations for one logical factory
/// identity.
///
/// The registry can contain an old row and a fresh registration for the same
/// worker after a harness restart. `worker_status` is a roster, so its stable
/// identity is the visible role + worker name, not the registration's factory
/// session. Prefer the freshest heartbeat: it is the strongest evidence of
/// which same-name process is currently answering. This keeps a live respawn
/// from being hidden behind its older ghost row.
pub fn dedupe_authoritative_agents(agents: Vec<cas_types::Agent>) -> (Vec<cas_types::Agent>, usize) {
    let original_len = agents.len();
    let mut by_identity = std::collections::BTreeMap::<(String, String), cas_types::Agent>::new();

    for candidate in agents {
        let key = (candidate.role.to_string(), candidate.name.clone());
        match by_identity.get_mut(&key) {
            None => {
                by_identity.insert(key, candidate);
            }
            Some(current) => {
                let candidate_wins = candidate.last_heartbeat > current.last_heartbeat
                    || (candidate.last_heartbeat == current.last_heartbeat
                        && candidate.registered_at > current.registered_at);
                if candidate_wins {
                    *current = candidate;
                }
            }
        }
    }

    let mut deduped: Vec<_> = by_identity.into_values().collect();
    deduped.sort_by_key(|agent| agent.registered_at);
    let removed = original_len.saturating_sub(deduped.len());
    (deduped, removed)
}
