use super::routing::{row_factory_session, row_source};
use cas_types::{Agent, AgentRole};

fn agent_in(name: &str, session: Option<&str>) -> Agent {
    let mut agent = Agent::new(format!("id-{name}"), name.to_string());
    agent.factory_session = session.map(str::to_owned);
    agent
}

fn supervisor_in(name: &str, session: Option<&str>) -> Agent {
    let mut agent = agent_in(name, session);
    agent.role = AgentRole::Supervisor;
    agent
}

/// cas-5087: the wake gate resolves `source` against the roster BY NAME,
/// and no live supervisor is named "supervisor" — so a collapsed source
/// made the cas-15f2 peer wake unreachable in production. Both ends
/// supervisors: name the sender.
#[test]
fn a_supervisor_to_supervisor_row_names_the_sending_supervisor() {
    let sender = supervisor_in("young-raven-93", Some("cas-src-young-raven-93"));
    let target = supervisor_in("noble-lynx-44", Some("cas-src-vivid-sparrow-8"));

    assert_eq!(
        row_source("supervisor", Some(&sender), Some(&target)),
        "young-raven-93",
        "a row no daemon can attribute to a registered supervisor cannot wake a pane"
    );
}

/// Worker-facing rows keep reading "from supervisor": a worker has exactly
/// one, and that string is its chain of command.
#[test]
fn a_worker_facing_row_still_reads_as_from_supervisor() {
    let sender = supervisor_in("young-raven-93", Some("cas-src-young-raven-93"));
    let worker = agent_in("swift-fox", Some("cas-src-young-raven-93"));

    assert_eq!(
        row_source("supervisor", Some(&sender), Some(&worker)),
        "supervisor"
    );
    assert_eq!(row_source("supervisor", Some(&sender), None), "supervisor");
    assert_eq!(
        row_source("swift-fox", Some(&worker), Some(&sender)),
        "swift-fox",
        "a worker's own name is already its display name"
    );
}

/// The cas-15f2 regression: supervisor A in session A messages supervisor B
/// in session B. The row must belong to B, or no daemon ever selects it.
#[test]
fn a_message_to_an_agent_in_another_session_is_stamped_with_the_recipients_session() {
    let target = agent_in("noble-lynx-44", Some("cas-src-vivid-sparrow-8"));

    let session = row_factory_session(
        "noble-lynx-44",
        Some(&target),
        Some("cas-src-young-raven-93"),
    );

    assert_eq!(session.as_deref(), Some("cas-src-vivid-sparrow-8"));
}

#[test]
fn a_same_session_message_is_unchanged() {
    let target = agent_in("daring-marten-11", Some("cas-src-young-raven-93"));

    let session = row_factory_session(
        "daring-marten-11",
        Some(&target),
        Some("cas-src-young-raven-93"),
    );

    assert_eq!(session.as_deref(), Some("cas-src-young-raven-93"));
}

/// `all_workers` means "this factory's workers". Redirecting it to some
/// other session's roster would be a broadcast into a factory the caller
/// does not run.
#[test]
fn logical_fanout_names_stay_scoped_to_the_sender() {
    for name in ["all_workers", "supervisor", "director", "ALL_WORKERS"] {
        let stray = agent_in(name, Some("cas-src-other-session"));
        let session = row_factory_session(name, Some(&stray), Some("cas-src-mine"));
        assert_eq!(
            session.as_deref(),
            Some("cas-src-mine"),
            "{name} must not redirect the stamp"
        );
    }
}

#[test]
fn an_unregistered_or_sessionless_target_keeps_the_senders_session() {
    assert_eq!(
        row_factory_session("ghost", None, Some("cas-src-mine")).as_deref(),
        Some("cas-src-mine")
    );
    let legacy = agent_in("legacy", None);
    assert_eq!(
        row_factory_session("legacy", Some(&legacy), Some("cas-src-mine")).as_deref(),
        Some("cas-src-mine")
    );
    let blank = agent_in("blank", Some("   "));
    assert_eq!(
        row_factory_session("blank", Some(&blank), Some("cas-src-mine")).as_deref(),
        Some("cas-src-mine")
    );
}

#[test]
fn a_sessionless_sender_still_routes_to_the_recipients_session() {
    let target = agent_in("noble-lynx-44", Some("cas-src-vivid-sparrow-8"));
    assert_eq!(
        row_factory_session("noble-lynx-44", Some(&target), None).as_deref(),
        Some("cas-src-vivid-sparrow-8")
    );
}
