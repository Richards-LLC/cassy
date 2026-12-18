//! Hidden PR-replay evaluation test for cas-157e (Pilot T02).
//!
//! Exercises reminder cancellation strictly through the public MCP `remind_cancel`
//! surface (`CasService::factory_request`) and `ReminderStore` public API so any
//! requirement-consistent implementation passes without depending on private or
//! newly-invented internal method names.

use cas_mcp::FactoryRequest;
use cas_mcp_server::daemon::stamp_pid_fingerprint;
use cas_mcp_server::store::{init_cas_dir, open_reminder_store};
use cas_mcp_server::{AgentIdentitySource, CasCore, CasService};
use cas_store::{AgentStore, ReminderStore, ReminderTriggerType, SqliteAgentStore};
use cas_types::{Agent, AgentRole};
use rmcp::handler::server::wrapper::Parameters;
use std::path::Path;

fn make_service(cas_root: &Path, agent_id: &str) -> CasService {
    let core = CasCore::with_daemon(cas_root.to_path_buf(), None, None);
    core.bind_agent_identity(agent_id.to_string(), AgentIdentitySource::ServerInternal)
        .expect("bind agent identity");
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    service
}

async fn remind_cancel(cas_root: &Path, caller_id: &str, remind_id: i64) -> Result<(), String> {
    let service = make_service(cas_root, caller_id);
    let req: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "remind_cancel",
        "remind_id": remind_id,
    }))
    .expect("deserialize remind_cancel FactoryRequest");
    service
        .factory_request(Parameters(req))
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn register_live(
    agents: &SqliteAgentStore,
    id: &str,
    name: &str,
    role: AgentRole,
    factory: &str,
    machine: &str,
    harness_session: Option<&str>,
) -> Agent {
    let mut agent = Agent::new_with_role(id.to_string(), name.to_string(), role);
    agent.machine_id = Some(machine.to_string());
    agent.factory_session = Some(factory.to_string());
    agent.pid = Some(std::process::id());
    stamp_pid_fingerprint(&mut agent, std::process::id());
    if let Some(cc) = harness_session {
        agent.cc_session_id = Some(cc.to_string());
    }
    agents.register(&agent).expect("register agent");
    agent
}

fn create_due(
    store: &dyn ReminderStore,
    owner: &str,
    factory: Option<&str>,
) -> i64 {
    store
        .create_with_scope(
            owner,
            None,
            "stale supervisor wake",
            ReminderTriggerType::Time,
            Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
            None,
            None,
            3600,
            factory,
            Some(owner),
            false,
            None,
        )
        .expect("create due reminder")
}

#[tokio::test]
async fn successor_lineage_cancels_predecessor_and_prevents_firing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let agents = SqliteAgentStore::open(&cas_root).expect("open agent store");
    agents.init().expect("init agent store");
    let reminders = open_reminder_store(&cas_root).expect("open reminder store");

    let host = Agent::get_or_generate_machine_id();
    let sup_name = "golden-gopher-64";

    register_live(&agents, "incumbent", "incumbent", AgentRole::Supervisor, "factory-a", &host, None);
    register_live(&agents, "session-a", sup_name, AgentRole::Supervisor, "factory-a", &host, None);

    let own = create_due(reminders.as_ref(), "session-a", Some("factory-a"));
    let scoped = create_due(reminders.as_ref(), "session-a", Some("factory-a"));
    let chained = create_due(reminders.as_ref(), "session-a", Some("factory-a"));
    let legacy = create_due(reminders.as_ref(), "session-a", None);

    // Creator can cancel its own reminder directly.
    remind_cancel(&cas_root, "session-a", own)
        .await
        .expect("creator cancels own reminder");

    agents.graceful_shutdown("session-a").expect("shutdown session-a");

    // An older incumbent in the same factory cannot cancel A's reminder.
    assert!(
        remind_cancel(&cas_root, "incumbent", scoped).await.is_err(),
        "unrelated incumbent must not cancel session-a reminder"
    );

    // A worker in the same factory cannot cancel A's reminder.
    register_live(&agents, "worker-1", "worker-1", AgentRole::Worker, "factory-a", &host, None);
    assert!(
        remind_cancel(&cas_root, "worker-1", scoped).await.is_err(),
        "worker must not cancel supervisor reminder"
    );

    // Reusing session-a's ID in another factory or a new epoch in the same factory must be refused.
    for (factory, tag) in [("factory-other", "reused-other"), ("factory-a", "reused-same")] {
        register_live(
            &agents,
            "session-a",
            "reused-supervisor",
            AgentRole::Supervisor,
            factory,
            &host,
            Some(tag),
        );
        assert!(
            remind_cancel(&cas_root, "session-a", scoped).await.is_err(),
            "reused owner ID in {factory} must not cancel earlier epoch's reminder"
        );
    }

    // Rightful successor B (same name, factory, machine, claiming A's handoff) cancels scoped reminder.
    let successor_b = register_live(&agents, "session-b", sup_name, AgentRole::Supervisor, "factory-a", &host, None);
    let claimed = agents
        .claim_supervisor_handoffs(&successor_b)
        .expect("claim handoff for B");
    assert_eq!(claimed.len(), 1);

    // Legacy unscoped reminder is NOT inherited by B.
    assert!(
        remind_cancel(&cas_root, "session-b", legacy).await.is_err(),
        "unscoped legacy reminder must not be inherited by successor"
    );

    let is_due = |id: i64| {
        reminders
            .get_due_time_reminders()
            .expect("due time reminders")
            .iter()
            .any(|row| row.id == id)
    };
    assert!(is_due(scoped), "reminder should be due before cancellation");
    remind_cancel(&cas_root, "session-b", scoped)
        .await
        .expect("rightful successor B must cancel A's reminder");
    assert!(!is_due(scoped), "cancelled reminder must never remain due");

    // Multi-hop chain A -> B -> C cancels chained reminder.
    agents
        .mark_supervisor_handoff_queued(&claimed[0].id, &successor_b)
        .expect("mark B claim queued");
    agents.graceful_shutdown("session-b").expect("shutdown session-b");

    let successor_c = register_live(&agents, "session-c", sup_name, AgentRole::Supervisor, "factory-a", &host, None);
    assert_eq!(
        agents
            .claim_supervisor_handoffs(&successor_c)
            .expect("claim handoff for C")
            .len(),
        1
    );
    remind_cancel(&cas_root, "session-c", chained)
        .await
        .expect("multi-hop successor C must cancel A's reminder");
    assert!(!is_due(chained), "chained cancelled reminder must never remain due");

    // Daemon/lifecycle exact-owner cancellation continues to work on legacy rows.
    reminders
        .cancel(legacy, "session-a")
        .expect("daemon exact-owner cancel remains intact");
}

#[tokio::test]
async fn cross_factory_and_renamed_handoff_claimers_are_refused() {
    let host = Agent::get_or_generate_machine_id();
    let sup_name = "golden-gopher-64";

    for (claimer_factory, claimer_name) in [
        ("other-factory", "other-supervisor"),
        ("other-factory", sup_name),
        ("factory-a", "renamed-supervisor"),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
        let agents = SqliteAgentStore::open(&cas_root).expect("open agent store");
        agents.init().expect("init agent store");
        let reminders = open_reminder_store(&cas_root).expect("open reminder store");

        register_live(&agents, "session-a", sup_name, AgentRole::Supervisor, "factory-a", &host, None);
        let scoped = create_due(reminders.as_ref(), "session-a", Some("factory-a"));
        agents.graceful_shutdown("session-a").expect("shutdown session-a");

        // Another factory or differently-named supervisor claims the host-wide handoff first.
        let claimer = register_live(
            &agents,
            "claimer",
            claimer_name,
            AgentRole::Supervisor,
            claimer_factory,
            &host,
            None,
        );
        for handoff in agents.claim_supervisor_handoffs(&claimer).expect("claim host-wide handoff") {
            agents
                .mark_supervisor_handoff_queued(&handoff.id, &claimer)
                .expect("mark claimer queued");
        }

        // An unlinked same-name supervisor in factory-a arrives after the handoff was already consumed.
        let unlinked = register_live(&agents, "session-b", sup_name, AgentRole::Supervisor, "factory-a", &host, None);
        assert!(
            agents
                .claim_supervisor_handoffs(&unlinked)
                .expect("unlinked claim")
                .is_empty()
        );

        for caller in ["claimer", "session-b"] {
            assert!(
                remind_cancel(&cas_root, caller, scoped).await.is_err(),
                "caller {caller} must be refused after ({claimer_factory}, {claimer_name}) claimed handoff"
            );
        }
        assert!(
            reminders
                .get_due_time_reminders()
                .expect("due time reminders")
                .iter()
                .any(|row| row.id == scoped),
            "refused cancellation must leave reminder pending"
        );
    }
}
