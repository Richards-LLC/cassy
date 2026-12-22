//! Resolving a stored task assignee through the agent registry.

use cas_types::{Agent, task_assignee_matches};

use crate::AgentStore;

/// Resolve one task assignee/caller token to the registered agent it names.
///
/// Task rows historically stored display names, while newer assignment paths
/// can store the opaque agent id. `AgentStore::get` only accepts the latter, so
/// lifecycle code must resolve both forms through the registry before making
/// an ownership decision.
pub fn resolve_agent_identity(agent_store: &dyn AgentStore, token: &str) -> Option<Agent> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let agents = agent_store.list(None).ok()?;
    resolve_token(&agents, token, |agent| (&agent.id, &agent.name)).cloned()
}

/// The row an assignee names, from rows ordered newest first: an id wins over
/// a name, and a shared name means its newest registration.
pub(crate) fn resolve_token<'a, T>(rows: &'a [T], token: &str, identity: impl Fn(&T) -> (&str, &str)) -> Option<&'a T> {
    rows.iter()
        .find(|row| task_assignee_matches(Some(token), identity(row).0, ""))
        .or_else(|| rows.iter().find(|row| task_assignee_matches(Some(token), "", identity(row).1)))
}

/// Whether a task's assignee belongs to the supplied registered caller.
///
/// Both sides are resolved to canonical agent ids, so a stored name shared by
/// several agents means the newest registration only. When either side is not
/// registered, the caller's id or display name still matches.
pub fn task_assignee_matches_agent(
    agent_store: &dyn AgentStore,
    assignee: Option<&str>,
    caller: &Agent,
) -> bool {
    let assigned = assignee.and_then(|token| resolve_agent_identity(agent_store, token));
    let registered = resolve_agent_identity(agent_store, &caller.id)
        .or_else(|| resolve_agent_identity(agent_store, &caller.name));
    match (assigned, registered) {
        (Some(assigned), Some(caller)) => task_assignee_matches(Some(&assigned.id), &caller.id, ""),
        _ => task_assignee_matches(assignee, &caller.id, &caller.name),
    }
}

#[cfg(test)]
mod tests {
    use cas_types::AgentRole;

    use super::*;
    use crate::SqliteAgentStore;

    #[test]
    fn a_task_belongs_to_an_agent_by_id_or_by_name() {
        let temp = tempfile::TempDir::new().unwrap();
        let store = SqliteAgentStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let agent = |id: &str, name: &str, session: &str, age: i64| {
            let mut agent = Agent::new_with_role(id.into(), name.into(), AgentRole::Worker);
            agent.factory_session = Some(session.into());
            agent.registered_at -= chrono::Duration::minutes(age);
            agent
        };
        let earlier = agent("earlier-id", "shared", "session-a", 5);
        let latest = agent("latest-id", "shared", "session-b", 0);
        let unregistered = agent("unregistered-id", "loner", "session-a", 0);
        store.register(&earlier).unwrap();
        store.register(&latest).unwrap();

        // (assignee, agent, by id and name alone, through the registry)
        for (assignee, agent, plain, registry) in [
            (Some("latest-id"), &latest, true, true),
            (Some(" Latest-ID "), &latest, true, true),
            (Some("shared"), &latest, true, true),
            // Same name in another session: its id never matches, and the
            // registry gives a bare name to the newest registration.
            (Some("earlier-id"), &latest, false, false),
            (Some("latest-id"), &earlier, false, false),
            (Some("shared"), &earlier, true, false),
            (Some("loner"), &unregistered, true, true),
            (Some("unregistered-id"), &unregistered, true, true),
            (Some("someone-else"), &latest, false, false),
            (Some("  "), &latest, false, false),
            (None, &latest, false, false),
        ] {
            let case = format!("{assignee:?} against {}", agent.id);
            assert_eq!(task_assignee_matches(assignee, &agent.id, &agent.name), plain, "{case}");
            assert_eq!(task_assignee_matches_agent(&store, assignee, agent), registry, "{case} (registry)");
        }
        assert!(!task_assignee_matches(Some(""), "", ""), "an unknown form matches nothing");
    }
}
