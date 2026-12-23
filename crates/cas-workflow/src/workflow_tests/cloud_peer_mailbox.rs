//! `cloud_peer_mailbox` tests that need nothing from the `cas` application.

use crate::cloud::peer_mailbox::tests::{FakeMailbox, Machine, REPO, history_delivery, message};
use crate::cloud::peer_mailbox::*;
use crate::store::open_agent_store;
use crate::types::{Agent, AgentRole, AgentStatus};

#[test]
fn delivery_rejects_other_repos_and_never_reaches_a_worker() {
    let machine = Machine::new();
    machine.register(
        "local-sup",
        "bright-lark-8",
        AgentRole::Supervisor,
        "factory-a",
    );
    machine.register(
        "local-worker",
        "quick-otter-2",
        AgentRole::Worker,
        "factory-a",
    );
    let mailbox = FakeMailbox::default();
    *mailbox.inbox.lock().unwrap() = vec![
        message("pm_x", "local-sup", "github.com/acme/gadgets", "wrong repo"),
        message("pm_w", "local-worker", REPO, "go do something"),
    ];

    let report = machine.deliver(&mailbox);
    assert_eq!(
        mailbox.claims.lock().unwrap()[0],
        ["local-sup"],
        "only supervisors are claimed for"
    );
    assert_eq!(report.rejected, 2);
    assert!(machine.rows().is_empty());
    assert_eq!(
        *mailbox.acks.lock().unwrap(),
        [
            ("pm_x".to_string(), PeerAckOutcome::Rejected),
            ("pm_w".to_string(), PeerAckOutcome::Rejected),
        ]
    );
}

#[test]
fn delivery_does_not_claim_without_a_live_local_supervisor() {
    let machine = Machine::new();
    machine.register(
        "other-session",
        "calm-owl-1",
        AgentRole::Supervisor,
        "factory-z",
    );
    let mailbox = FakeMailbox::default();
    let report = machine.deliver(&mailbox);
    assert_eq!(report.claimed, 0);
    assert!(
        !report.errors.is_empty(),
        "missing recipient must be an observable retry state"
    );
    assert!(
        mailbox.claims.lock().unwrap().is_empty(),
        "messages wait in the cloud until a supervisor of this session is live"
    );
}

#[test]
fn cas_8063_retired_routes_require_same_identity_and_no_live_competitor() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "")]);
    for case in [
        "name",
        "machine",
        "worker",
        "nonfactory",
        "earlier-successor",
        "live",
        "unknown-machine",
        "stale-current",
        "ambiguous",
    ] {
        let machine = Machine::new();
        let agents = open_agent_store(&machine.cas).unwrap();
        let mut old = Agent::new("old".into(), "same".into());
        old.role = AgentRole::Supervisor;
        old.status = AgentStatus::Shutdown;
        old.machine_id = Some("box".into());
        old.factory_session = Some("factory-a".into());
        match case {
            "name" => old.name = "other".into(),
            "machine" => old.machine_id = Some("other-box".into()),
            "worker" => old.role = AgentRole::Worker,
            "nonfactory" => old.factory_session = None,
            "earlier-successor" => {
                old.registered_at = chrono::Utc::now() + chrono::Duration::days(1)
            }
            "live" => {
                old.status = AgentStatus::Active;
                // An active address in another factory must not become this
                // factory's restart alias. Current IDs in our own factory
                // remain legitimate direct mailbox recipients.
                old.factory_session = Some("other-factory".into());
            }
            "unknown-machine" => old.machine_id = None,
            _ => {}
        }
        agents.register(&old).unwrap();
        let mut current = Agent::new("current".into(), "same".into());
        current.role = AgentRole::Supervisor;
        current.machine_id = Some("box".into());
        current.factory_session = Some("factory-a".into());
        if case == "stale-current" {
            current.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(301);
        }
        agents.register(&current).unwrap();
        if case == "live" {
            agents.update(&old).unwrap();
        }
        if case == "ambiguous" {
            let mut other = current.clone();
            other.id = "other-current".into();
            other.factory_session = Some("factory-a".into());
            agents.register(&other).unwrap();
            agents.update(&current).unwrap();
        }
        let mailbox = FakeMailbox::default();
        mailbox
            .inbox
            .lock()
            .unwrap()
            .push(message("old-mail", "old", REPO, "must not route"));
        let report = machine.deliver(&mailbox);
        assert!(
            mailbox
                .claims
                .lock()
                .unwrap()
                .iter()
                .all(|ids| !ids.iter().any(|id| id == "old")),
            "{case}: {report:?}"
        );
        assert!(machine.rows().is_empty(), "{case}: {report:?}");
        if case == "ambiguous" {
            assert!(report.errors.is_empty());
            assert!(!report.warnings.is_empty());
        }
    }
}

#[test]
fn cas_8063_repair_retirement_claims_are_recent_and_bounded() {
    let machine = Machine::new();
    let agents = open_agent_store(&machine.cas).unwrap();
    for index in 0..=120 {
        let mut old = Agent::new(format!("old-{index:03}"), "same".into());
        old.role = AgentRole::Supervisor;
        old.status = AgentStatus::Shutdown;
        old.machine_id = Some("box".into());
        old.factory_session = Some("factory-a".into());
        old.registered_at -= chrono::Duration::days(10);
        old.last_heartbeat -= chrono::Duration::seconds(index);
        if index == 0 { old.last_heartbeat -= chrono::Duration::days(8); }
        agents.register(&old).unwrap();
    }
    let mut current = Agent::new("current".into(), "same".into());
    current.role = AgentRole::Supervisor;
    current.machine_id = Some("box".into());
    current.factory_session = Some("factory-a".into());
    agents.register(&current).unwrap();
    let mailbox = FakeMailbox::default();
    let report = machine.deliver(&mailbox);
    assert!(
        report.errors.is_empty(),
        "cap is not a transport failure: {report:?}"
    );
    assert!(!report.warnings.is_empty());
    let claims = mailbox.claims.lock().unwrap();
    assert_eq!(claims[0].len(), 101, "100 retirements plus current");
    assert!(claims[0].iter().any(|id| id == "current"));
    assert!(claims[0].iter().any(|id| id == "old-001"), "newest eligible retirement is included");
    assert!(!claims[0].iter().any(|id| id == "old-120"), "120th eligible retirement is excluded");
    assert!(!claims[0].iter().any(|id| id == "old-000"), "expired retirement must not be claimed");
}

#[test]
fn cas_4fe2_legacy_feedback_requires_one_live_factory() {
    let machine = Machine::new();
    let agents = open_agent_store(&machine.cas).unwrap();
    let mut supervisors = Vec::new();
    for (id, session) in [("a", "factory-a"), ("b", "factory-b")] {
        let mut agent = Agent::new(id.into(), "same".into());
        agent.role = AgentRole::Supervisor;
        agent.factory_session = Some(session.into());
        agents.register(&agent).unwrap();
        supervisors.push(agent);
    }
    for agent in &supervisors { agents.update(agent).unwrap(); }
    crate::store::open_event_store(&machine.cas).unwrap().record(&crate::types::Event::new(
        crate::types::EventType::AgentShutdown, crate::types::EventEntityType::Agent,
        "legacy", "Agent unregistered: same",
    )).unwrap();
    for session in ["factory-a", "factory-b"] {
        let history = retired_recipients(&machine.cas, session).unwrap();
        let mailbox = FakeMailbox::default();
        let report = history_delivery(&machine, &mailbox, &history, session);
        assert!(mailbox.claims.lock().unwrap().iter().flatten().all(|id| id != "legacy"), "{session}: {report:?}");
        assert!(report.errors.is_empty(), "legacy ambiguity is a warning: {report:?}");
        assert!(!report.warnings.is_empty(), "skipped legacy address must be visible");
    }
    supervisors[1].status = AgentStatus::Shutdown;
    agents.update(&supervisors[1]).unwrap();
    let history = retired_recipients(&machine.cas, "factory-a").unwrap();
    let mailbox = FakeMailbox::default();
    history_delivery(&machine, &mailbox, &history, "factory-a");
    assert!(mailbox.claims.lock().unwrap().iter().flatten().any(|id| id == "legacy"), "an ended competing factory must not block safe feedback");
}

#[test]
fn cas_4fe2_retirement_cap_warns_once_across_both_pools() {
    let machine = Machine::new();
    let agents = open_agent_store(&machine.cas).unwrap();
    for i in 0..101 {
        let mut old = Agent::new(format!("old-{i}"), "same".into());
        old.role = AgentRole::Supervisor;
        old.factory_session = Some("factory-a".into());
        old.machine_id = Some("box".into());
        old.status = AgentStatus::Shutdown;
        agents.register(&old).unwrap();
    }
    let mut current = Agent::new("current".into(), "same".into());
    current.role = AgentRole::Supervisor;
    current.factory_session = Some("factory-a".into());
    current.machine_id = Some("box".into());
    agents.register(&current).unwrap();
    let history = RecipientHistory {
        unverified: vec![UnverifiedRetirement { id: "legacy".into(), name: "same".into(), retired_at: chrono::Utc::now() }],
        ..Default::default()
    };
    let report = history_delivery(&machine, &FakeMailbox::default(), &history, "factory-a");
    assert_eq!(report.warnings.len(), 1, "one cap warning per tick: {report:?}");
    assert!(report.errors.is_empty());
}

#[tokio::test]
async fn cas_4ac8_persistent_ack_rate_limit_is_bounded_and_named_in_mailbox_health() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(ResponseTemplate::new(429))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(ResponseTemplate::new(429))
        .expect(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    let error = tokio::task::spawn_blocking(move || {
        HttpPeerMailbox::new(&endpoint, "test-token")
            .ack("consumer", &[("pm-1".into(), PeerAckOutcome::Delivered)])
    })
    .await
    .unwrap()
    .unwrap_err();

    let machine = Machine::new();
    machine.register("recipient", "recipient", AgentRole::Supervisor, "factory-a");
    crate::cloud::set_canonical_id_in_config_toml(&machine.cas, REPO).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&machine.cas)
    .unwrap();
    let root = machine.cas.clone();
    let report = tokio::task::spawn_blocking(move || {
        PeerMailboxRuntime::start(&root, "factory-a")
            .unwrap()
            .tick_blocking()
    })
    .await
    .unwrap();
    assert!(!report.errors.is_empty());
}
