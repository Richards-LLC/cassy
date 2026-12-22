//! The one rule for whether a task belongs to an agent.

/// Whether `assignee` names the agent with this id and display name.
///
/// A task row stores either form. A stored id matches only that id, so agents
/// that share a display name across sessions never match each other's id. Pass
/// an empty string for a form the caller does not know; it matches nothing.
///
/// `cas_store::task_assignee_matches_agent` adds the registry lookup that
/// decides which of several same-name agents a stored name means.
pub fn task_assignee_matches(assignee: Option<&str>, agent_id: &str, agent_name: &str) -> bool {
    assignee.map(str::trim).filter(|token| !token.is_empty()).is_some_and(|token| {
        token.eq_ignore_ascii_case(agent_id.trim()) || token.eq_ignore_ascii_case(agent_name.trim())
    })
}
