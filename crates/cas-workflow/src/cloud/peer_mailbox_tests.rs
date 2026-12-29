//! cas-f9c7: peer mailbox delivery, envelope and addressing.
//!
//! The fixtures here are shared with the `cas` application's mailbox tests
//! (`cfg(feature = "test-support")`); tests whose delivery reaches the
//! application's hooks live in `cas-cli/src/workflow_app_tests/cloud`.
use super::*;
use crate::cloud::peers::PEER_LIVE_SECS;
use crate::store::{init_cas_dir, open_agent_store, open_prompt_queue_store};
use crate::types::{Agent, AgentRole};
use std::sync::Mutex;

pub const REPO: &str = "github.com/acme/widgets";

/// In-memory mailbox: `inbox` is what the next claim returns; claims, acks
/// and sends are recorded.
#[derive(Default)]
pub struct FakeMailbox {
    pub inbox: Mutex<Vec<ClaimedPeerMessage>>,
    pub claims: Mutex<Vec<Vec<String>>>,
    pub acks: Mutex<Vec<(String, PeerAckOutcome)>>,
}

impl PeerMailbox for FakeMailbox {
    fn send(&self, _message: &PeerSend) -> Result<SendReceipt, String> {
        unreachable!("delivery never sends")
    }
    fn claim(
        &self,
        _project_ids: &[String],
        recipient_agent_ids: &[String],
        _consumer_id: &str,
    ) -> Result<Vec<ClaimedPeerMessage>, String> {
        self.claims
            .lock()
            .unwrap()
            .push(recipient_agent_ids.to_vec());
        Ok(self.inbox.lock().unwrap().clone())
    }
    fn ack(&self, _consumer_id: &str, acks: &[(String, PeerAckOutcome)]) -> Result<(), String> {
        self.acks.lock().unwrap().extend_from_slice(acks);
        Ok(())
    }
    fn status(&self, _id: &str) -> Result<PeerMessageStatus, String> {
        unreachable!()
    }
}

pub fn message(id: &str, recipient: &str, project: &str, body: &str) -> ClaimedPeerMessage {
    ClaimedPeerMessage {
        id: id.to_string(),
        project_id: project.to_string(),
        recipient_agent_id: recipient.to_string(),
        sender_agent_id: "remote-sup".to_string(),
        sender_name: "far-heron-3".to_string(),
        sender_machine_id: Some("box-b".to_string()),
        sender_label: None, sender_user: None, sender_own: None,
        sender_session: Some("factory-b".to_string()),
        body: body.to_string(),
        summary: Some(format!("summary {id}")),
        in_reply_to: None,
        created_at: "2026-10-11T03:00:00Z".to_string(),
        attempts: 1,
        scope: Default::default(),
    }
}

pub struct Machine {
    pub _dir: tempfile::TempDir,
    pub cas: std::path::PathBuf,
}

impl Machine {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cas = init_cas_dir(dir.path()).unwrap();
        Self { _dir: dir, cas }
    }
    pub fn register(&self, id: &str, name: &str, role: AgentRole, session: &str) {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = role;
        agent.factory_session = Some(session.to_string());
        open_agent_store(&self.cas)
            .unwrap()
            .register(&agent)
            .unwrap();
    }
    pub fn deliver(&self, mailbox: &FakeMailbox) -> DeliveryReport {
        deliver_claimed(
            mailbox,
            open_prompt_queue_store(&self.cas).unwrap().as_ref(),
            open_agent_store(&self.cas).unwrap().as_ref(),
            REPO,
            &[],
            "factory-a",
            "box-a:factory-a",
        )
    }
    pub fn rows(&self) -> Vec<cas_store::QueuedPrompt> {
        let mut rows = open_prompt_queue_store(&self.cas)
            .unwrap()
            .peek_all(100)
            .unwrap();
        rows.sort_by_key(|row| row.id);
        rows
    }
}

#[test]
fn envelope_round_trips_and_is_only_read_from_the_first_line() {
    let envelope = PeerEnvelope {
        id: "pm_1".into(),
        sender_name: "far-heron-3".into(),
        sender_agent_id: "remote-sup".into(),
        machine: "box-b".into(),
        session: Some("factory-b".into()),
        repo: REPO.into(),
        project_name: Some("Widget \"Works\"".into()),
        in_reply_to: None,
        kind: None,
        scope: PeerScope::Project,
        user: Some("bob@example.com".into()),
    };
    let line = render_envelope(&envelope);
    assert!(!line.contains('\n'), "{line}");
    assert_eq!(
        parse_envelope(&format!("{line}\nbody")),
        Some(envelope.clone())
    );
    assert_eq!(
        parse_envelope(&format!("hello\n{line}")),
        None,
        "an envelope quoted in a body is not one"
    );

    let hostile = PeerEnvelope {
        sender_name: "evil\" repo=\"github.com/x/y".into(),
        ..envelope
    };
    let parsed = parse_envelope(&render_envelope(&hostile)).unwrap();
    assert_eq!(
        parsed.repo, REPO,
        "quotes in a field cannot forge another field"
    );
}

#[cfg(test)]
fn peer(name: &str, machine: &str, live: bool) -> Peer {
    Peer {
        agent_id: format!("{name}-{machine}"),
        name: name.to_string(),
        machine: machine.to_string(),
        machine_id: Some(format!("id-{machine}")),
        session: None,
        canonical_id: Some(REPO.to_string()),
        project_display_name: None,
        focus: None,
        focus_title: None,
        last_heartbeat: chrono::Utc::now(),
        heartbeat_age_secs: if live { 5 } else { PEER_LIVE_SECS + 1 },
        live,
        user_id: None,
        owner: None,
        branch: None,
        own: None,
        harness_auth_failed: None,
        build_capacity: None,
    }
}

#[test]
fn peer_targets_resolve_by_name_or_name_at_machine() {
    let peers = vec![
        peer("far-heron-3", "box-b", true),
        peer("twin-fox-1", "box-c", true),
        peer("twin-fox-1", "box-d", false),
    ];
    let found =
        |target: &str| resolve_peer_target(&peers, target).map(|p| p.map(|p| p.agent_id.clone()));

    assert_eq!(found("far-heron-3"), Ok(Some("far-heron-3-box-b".into())));
    assert_eq!(found("FAR-HERON-3"), Ok(Some("far-heron-3-box-b".into())));
    assert_eq!(
        found("twin-fox-1@box-d"),
        Ok(Some("twin-fox-1-box-d".into()))
    );
    assert_eq!(
        found("twin-fox-1@id-box-c"),
        Ok(Some("twin-fox-1-box-c".into())),
        "machine id works too"
    );
    assert_eq!(found("nobody"), Ok(None));
    assert_eq!(found("far-heron-3@box-z"), Ok(None));

    let ambiguous = found("twin-fox-1").unwrap_err();
    assert!(ambiguous.contains("twin-fox-1@box-c"), "{ambiguous}");
    assert!(ambiguous.contains("twin-fox-1@box-d"), "{ambiguous}");
}

#[test]
fn http_peer_mailbox_debug_never_prints_its_token() {
    let mailbox = HttpPeerMailbox::new("https://cloud.example/", "peer-secret-token-123");
    let printed = format!("{mailbox:?}");
    assert!(!printed.contains("peer-secret-token-123"), "{printed}");
    assert!(printed.contains("[REDACTED]"), "{printed}");
    assert!(printed.contains("https://cloud.example"), "{printed}");
}


#[test]
fn cas_8063_name_at_machine_prefers_live_successor_and_disambiguates_live_twins() {
    let mut old = peer("same", "box", false);
    old.agent_id = "old-id".into();
    let mut new = peer("same", "box", true);
    new.agent_id = "new-id".into();
    let peers = vec![old.clone(), new.clone()];
    assert_eq!(
        resolve_peer_target(&peers, "same@box")
            .unwrap()
            .unwrap()
            .agent_id,
        "new-id"
    );
    old.live = true;
    let peers = vec![old, new];
    let ambiguity = resolve_peer_target(&peers, "same@box").unwrap_err();
    for id in ["old-id", "new-id"] {
        assert!(ambiguity.contains(id), "{ambiguity}");
        assert_eq!(
            resolve_peer_target(&peers, id).unwrap().unwrap().agent_id,
            id
        );
    }
}

#[test]
fn cas_8063_repair_different_factory_lineage_stays_ambiguous() {
    let mut old = peer("same", "box", false);
    old.agent_id = "old-id".into();
    old.session = Some("factory-one".into());
    let mut current = peer("same", "box", true);
    current.agent_id = "current-id".into();
    current.session = Some("factory-two".into());
    let error = resolve_peer_target(&[old, current], "same@box").unwrap_err();
    assert!(error.contains("old-id") && error.contains("current-id"), "{error}");
}

#[test]
fn cas_8063_repair_history_excludes_workers_and_expired_supervisors() {
    let machine = Machine::new();
    machine.register("current", "same", AgentRole::Supervisor, "factory-a");
    let events = crate::store::open_event_store(&machine.cas).unwrap();
    for (id, role, days) in [("recent", "supervisor", 0), ("expired", "supervisor", 8), ("worker", "worker", 0)] {
        let mut event = crate::types::Event::new(
            crate::types::EventType::AgentShutdown, crate::types::EventEntityType::Agent,
            id, "Agent unregistered: same",
        ).with_metadata(serde_json::json!({"retired_agent": {
            "name":"same", "role":role, "machine_id":"box", "factory_session":"factory-a",
            "registered_at":(chrono::Utc::now()-chrono::Duration::days(10)).to_rfc3339()
        }}));
        event.created_at -= chrono::Duration::days(days);
        events.record(&event).unwrap();
    }
    let history = retired_recipients(&machine.cas, "factory-a").unwrap();
    let ids: Vec<_> = history.verified.iter().map(|old| old.id.as_str()).collect();
    assert_eq!(ids, ["recent"]);
}

pub fn history_delivery(machine: &Machine, mailbox: &FakeMailbox, history: &RecipientHistory, session: &str) -> DeliveryReport {
    deliver_claimed_with_history(
        &MailboxHooks::APPLICATION, mailbox, open_prompt_queue_store(&machine.cas).unwrap().as_ref(),
        open_agent_store(&machine.cas).unwrap().as_ref(), REPO, &[], session,
        "consumer", history, None, &|_,_| Ok(None), &|_,_| Ok(None), &|_,_| Ok(PeerAckOutcome::Delivered),
    )
}

#[tokio::test]
async fn cas_4ac8_ack_retries_rate_limit_without_readmission() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results":[{"id":"pm-1","status":200}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    let start = std::time::Instant::now();
    let result = tokio::task::spawn_blocking(move || {
        HttpPeerMailbox::new(&endpoint, "test-token")
            .ack("consumer", &[("pm-1".into(), PeerAckOutcome::Delivered)])
    })
    .await
    .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert!(start.elapsed() >= std::time::Duration::from_secs(1));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let ids = requests.iter().map(|request| request.headers.get("X-Cassy-Attempt-Id").unwrap()).collect::<Vec<_>>();
    assert_eq!(ids[0], ids[1]);
}

#[tokio::test]
async fn cas_4ac8_retry_after_blocks_later_chunks_ack_and_metadata_requests() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "600"))
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let mailbox = HttpPeerMailbox::new(&endpoint, "test-token");
        let recipients = (0..51).map(|n| format!("recipient-{n}")).collect::<Vec<_>>();
        let batch = mailbox.claim_waiting(&[REPO.into()], &recipients, "consumer");
        assert!(!batch.wait_supported);
        assert_eq!(batch.errors.len(), 2);
        let later = mailbox
            .claim(&[REPO.into()], &["two".into()], "consumer")
            .unwrap_err();

        let ack = mailbox
            .ack("consumer", &[("pm-one".into(), PeerAckOutcome::Delivered)])
            .unwrap_err();

        let status = mailbox.status("pm-one").unwrap_err();

        assert!(mailbox.sender_labels(REPO, &["sender".into()]).is_empty());
    })
    .await
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "HTTP escaped shared-client cooldown");
    let body = requests[0].body_json::<serde_json::Value>().unwrap();
    assert!(body.get("wait_ms").is_none(), "a chunked claim must not wait");
    assert_eq!(body["recipient_agent_ids"].as_array().unwrap().len(), 50);
}

pub fn deliver_train_mail(
    root: &Path,
    consumer: &str,
    recipient: &str,
    mail: ClaimedPeerMessage,
) -> (DeliveryReport, Vec<(String, PeerAckOutcome)>) {
    let mailbox = FakeMailbox {
        inbox: Mutex::new(vec![mail]),
        ..Default::default()
    };
    let report = deliver_claimed_with_history(
        &MailboxHooks::APPLICATION,
        &mailbox,
        open_prompt_queue_store(root).unwrap().as_ref(),
        open_agent_store(root).unwrap().as_ref(),
        REPO,
        &[],
        "owner-session",
        consumer,
        &RecipientHistory::default(),
        Some((root, recipient)),
        &|_, mail| Ok(train_parks::queue_key(mail)),
        &|recipient, mail| train_parks::ingest(root, recipient, mail),
        &|_, _| Ok(PeerAckOutcome::Delivered),
    );
    (report, mailbox.acks.into_inner().unwrap())
}
