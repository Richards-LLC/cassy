use super::*;
use crate::tools::core::task::lifecycle::supervisor_push::agent_in_session;
use cas_store::SqliteAgentStore;
use cas_types::AgentStatus;
use tempfile::TempDir;

/// The recency tiebreak must never outrank liveness: a freshly registered
/// but dead identity must not steal relays from a live supervisor.
#[test]
fn a_newer_but_shutdown_supervisor_row_does_not_capture_relays() {
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();

    // Keep names ordered opposite to registration recency so this still
    // proves the liveness rank rather than the legacy name tiebreak. The
    // store now retires active same-name supervisors on registration.
    let mut live = agent_in_session("live-id", "z-sup", AgentRole::Supervisor, "sess");
    live.registered_at = chrono::Utc::now() - chrono::Duration::minutes(10);
    live.status = AgentStatus::Active;
    agents.register(&live).unwrap();

    let mut newer_dead =
        agent_in_session("newer-dead-id", "a-sup", AgentRole::Supervisor, "sess");
    newer_dead.registered_at = chrono::Utc::now();
    newer_dead.status = AgentStatus::Shutdown;
    agents.register(&newer_dead).unwrap();

    let resolved = resolve_owning_supervisor(&agents, Some("sess")).unwrap();
    assert_eq!(
        resolved.agent_id, "live-id",
        "liveness still outranks recency — a shut-down successor must not swallow relays"
    );
}

#[test]
fn resolve_owning_supervisor_session_isolation() {
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-a-id",
            "sup-a",
            AgentRole::Supervisor,
            "sess-a",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "sup-b-id",
            "sup-b",
            AgentRole::Supervisor,
            "sess-b",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "worker-a",
            "worker-a",
            AgentRole::Worker,
            "sess-a",
        ))
        .unwrap();

    let a = resolve_owning_supervisor(&agents, Some("sess-a")).unwrap();
    assert_eq!(a.agent_id, "sup-a-id");
    assert_eq!(a.name, "sup-a");

    let b = resolve_owning_supervisor(&agents, Some("sess-b")).unwrap();
    assert_eq!(b.agent_id, "sup-b-id");

    assert!(resolve_owning_supervisor(&agents, Some("sess-empty")).is_none());
}

#[test]
fn worker_status_dedupe_prefers_freshest_heartbeat_across_factory_sessions() {
    let mut parent = cas_types::Agent::new("parent-session".into(), "worker-one".into());
    parent.role = cas_types::AgentRole::Worker;
    parent.factory_session = Some("factory-a".into());
    parent.registered_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    parent.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(1);
    parent.metadata.insert("worker_cli".into(), "codex".into());

    let mut nested = parent.clone();
    nested.id = "nested-knowledge-session".into();
    nested.cc_session_id = Some("nested-transcript".into());
    nested.factory_session = None;
    nested.registered_at = chrono::Utc::now();
    nested.last_heartbeat = chrono::Utc::now();
    nested.metadata.insert("worker_cli".into(), "claude".into());

    let mut other = cas_types::Agent::new("other-session".into(), "worker-two".into());
    other.role = cas_types::AgentRole::Worker;
    other.factory_session = Some("factory-a".into());

    let (rows, removed) = dedupe_authoritative_agents(vec![nested, other, parent]);
    assert_eq!(removed, 1);
    assert_eq!(rows.len(), 2);
    let worker_one = rows.iter().find(|row| row.name == "worker-one").unwrap();
    assert_eq!(worker_one.id, "nested-knowledge-session");
    assert_eq!(
        cas_factory_ops::worker_cli::worker_cli_from_agent(worker_one),
        cas_mux::SupervisorCli::Claude,
        "the fresh Claude registration must not inherit the stale Codex row's resolver"
    );
}
