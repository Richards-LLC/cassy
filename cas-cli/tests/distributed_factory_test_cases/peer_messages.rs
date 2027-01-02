//! cas-f9c7: cross-machine supervisor messaging through a fake Cassy Cloud
//! peer mailbox, between "machines" (separate CAS directories).
//!
//! The fake implements the Richards-LLC/petra-stella-cloud#152 contract on
//! top of the cas-e477 fake agent registry: send (sender and recipient must
//! be registered, the recipient under the same repo; sender identity is
//! stamped from the registry; `dedupe_key` collapses resends), claim (only
//! queued messages of the named recipients, in send order), ack and status.

use std::path::Path;
use std::sync::{Arc, Mutex};

use cas::cloud::peer_mailbox::{
    DeliveryReport, PeerMailbox, PeerSend, http_mailbox, parse_envelope, reply_to_peer_row,
    resolve_peer_target, send_to_peer,
};
use cas::store::{open_agent_store, open_prompt_queue_store};
use cas::types::{Agent, AgentRole};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::TestMachine;
use super::fake_cloud::FakeCloud;
use super::peers::{Registry, fake_cloud, peers_of, register_supervisor, seed_project};

type Mailbox = Arc<Mutex<Vec<Value>>>;

struct Send(Registry, Mailbox);
impl Respond for Send {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let registry = self.0.lock().unwrap();
        let (Some(sender), Some(recipient)) = (
            registry.get(body["sender_agent_id"].as_str().unwrap()),
            registry.get(body["recipient_agent_id"].as_str().unwrap()),
        ) else {
            return ResponseTemplate::new(404).set_body_json(json!({"error": "unknown agent"}));
        };
        let project = body["project_id"].as_str().unwrap();
        let recipient_repo = recipient["metadata"]["canonical_id"].as_str().unwrap_or("");
        let addressable = if body["scope"] == "user" {
            sender["user_id"].as_str().is_some()
                && sender["user_id"] == recipient["user_id"]
                && recipient["metadata"]["role"] == "supervisor"
        } else {
            cas::cloud::project_ids_match_with_aliases(recipient_repo, project, &[])
        };
        if !addressable {
            return ResponseTemplate::new(403)
                .set_body_json(json!({"error": "recipient is not in this project"}));
        }
        let mut mailbox = self.1.lock().unwrap();
        if let Some(existing) = mailbox
            .iter()
            .find(|m| m["dedupe_key"] == body["dedupe_key"])
        {
            return ResponseTemplate::new(200)
                .set_body_json(json!({"id": existing["id"], "status": "duplicate"}));
        }
        let id = format!("pm_{}", mailbox.len() + 1);
        mailbox.push(json!({
            "id": id,
            "project_id": project,
            "scope": body.get("scope").cloned().unwrap_or_else(|| json!("project")),
            "recipient_agent_id": body["recipient_agent_id"],
            "sender_agent_id": body["sender_agent_id"],
            "sender_name": sender["name"],
            "sender_machine_id": sender["machine_id"],
            "sender_session": sender["metadata"]["factory_session"],
            "body": body["body"],
            "summary": body["summary"],
            "in_reply_to": body["in_reply_to"],
            "dedupe_key": body["dedupe_key"],
            "created_at": chrono::Utc::now().to_rfc3339(),
            "attempts": 0,
            "status": "queued",
            "delivered_at": null,
        }));
        ResponseTemplate::new(200).set_body_json(json!({"id": id, "status": "queued"}))
    }
}

struct Claim(Mailbox);
impl Respond for Claim {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let recipients: Vec<&str> = body["recipient_agent_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let mut mailbox = self.0.lock().unwrap();
        let mut messages = Vec::new();
        for message in mailbox.iter_mut() {
            let mine = recipients.contains(&message["recipient_agent_id"].as_str().unwrap());
            if mine && message["status"] == "queued" {
                message["status"] = json!("leased");
                message["attempts"] = json!(message["attempts"].as_u64().unwrap() + 1);
                messages.push(message.clone());
            }
        }
        ResponseTemplate::new(200).set_body_json(json!({"messages": messages,"denied":[]} ))
    }
}

struct Ack(Mailbox);
impl Respond for Ack {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let mut mailbox = self.0.lock().unwrap();
        for ack in body["acks"].as_array().unwrap() {
            if let Some(message) = mailbox.iter_mut().find(|m| m["id"] == ack["id"]) {
                message["status"] = ack["outcome"].clone();
                message["delivered_at"] = json!(chrono::Utc::now().to_rfc3339());
            }
        }
        let results: Vec<_> = body["acks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ack| json!({"id":ack["id"],"status":200}))
            .collect();
        ResponseTemplate::new(200).set_body_json(json!({"results":results}))
    }
}

struct Status(Mailbox);
impl Respond for Status {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let id = request.url.path().rsplit('/').next().unwrap();
        match self.0.lock().unwrap().iter().find(|m| m["id"] == id) {
            Some(message) => ResponseTemplate::new(200).set_body_json(json!({
                "id": message["id"],
                "status": message["status"],
                "delivered_at": message["delivered_at"],
                "attempts": message["attempts"],
            })),
            None => ResponseTemplate::new(404),
        }
    }
}

async fn fake_cloud_with_mailbox() -> (MockServer, Registry, Mailbox) {
    let (server, registry) = fake_cloud().await;
    let mailbox: Mailbox = Arc::default();
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(Send(registry.clone(), mailbox.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(Claim(mailbox.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(Ack(mailbox.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/peer-messages/pm_[0-9]+$"))
        .respond_with(Status(mailbox.clone()))
        .mount(&server)
        .await;
    (server, registry, mailbox)
}

/// A supervisor registered both in the cloud and in the machine's own store,
/// as a live factory session does.
fn supervisor(machine: &TestMachine, id: &str) {
    supervisor_at(&machine.cas_dir, &machine.name, id);
}

fn supervisor_at(cas_dir: &Path, machine_name: &str, id: &str) {
    register_supervisor(cas_dir, id, machine_name, "cas-571d");
    let mut agent = Agent::new(id.to_string(), format!("sup-{id}"));
    agent.role = AgentRole::Supervisor;
    agent.machine_id = Some(machine_name.to_string());
    agent.factory_session = Some(format!("factory-{id}"));
    open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
}

/// One recipient-daemon tick for supervisor `id`'s session.
fn tick(cas_dir: &Path, id: &str) -> DeliveryReport {
    cas::cloud::peer_mailbox::PeerMailboxRuntime::start(cas_dir, &format!("factory-{id}"))
        .expect("mailbox runtime survives missing startup credentials")
        .tick_blocking()
}

fn inbox(cas_dir: &Path) -> Vec<cas::store::QueuedPrompt> {
    let mut rows = open_prompt_queue_store(cas_dir)
        .unwrap()
        .peek_all(100)
        .unwrap();
    rows.sort_by_key(|row| row.id);
    rows
}

async fn daemon_poll(
    poller: &mut cas::cloud::peer_mailbox::PeerMailboxPoller,
    now: std::time::Instant,
) -> DeliveryReport {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut ticks = tokio::time::interval(std::time::Duration::from_millis(5));
        loop {
            ticks.tick().await;
            if let Some(report) = poller.poll(now) {
                return report;
            }
        }
    })
    .await
    .expect("daemon mailbox duty did not complete")
}

#[tokio::test]
async fn cas_13c7_daemon_recovers_when_login_arrives_after_startup() {
    use cas::cloud::peer_mailbox::{PeerMailboxPoller, mailbox_status_section};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _registry, _mailbox) = fake_cloud_with_mailbox().await;
    let endpoint = server.uri();
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    let mut poller = PeerMailboxPoller::new(&beta.cas_dir, "factory-b");
    let start = std::time::Instant::now();
    let unavailable = daemon_poll(&mut poller, start).await;
    assert!(
        unavailable.errors[0].contains("not logged in"),
        "{unavailable:?}"
    );
    assert!(mailbox_status_section(&beta.cas_dir, Some("factory-b")).contains("not logged in"));
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    let (_alpha, _beta, receipt) = tokio::task::spawn_blocking(move || {
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let peers = peers_of(&alpha.cas_dir, "a");
        let receipt = send_to_peer(
            &alpha.cas_dir,
            "a",
            &peers[0],
            "late login delivery",
            None,
            None,
        )
        .unwrap();
        (alpha, beta, receipt)
    })
    .await
    .unwrap();
    // The first retry is due in five seconds, comfortably inside one minute.
    assert!(
        poller
            .poll(start + std::time::Duration::from_secs(4))
            .is_none()
    );
    let report = daemon_poll(&mut poller, start + std::time::Duration::from_secs(5)).await;
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(report.delivered, 1, "{report:?}");
    // This fixture models the legacy response, which omits wait_supported.
    let requests = server.received_requests().await.unwrap();
    let claims: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path() == "/api/peer-messages/claim")
        .collect();
    let [claim] = claims.as_slice() else {
        panic!("expected one claim after login");
    };
    assert_eq!(claim.body_json::<Value>().unwrap()["wait_ms"], 25_000);
    // pin: a retried peer delivery must retain its original message body.
    assert!(inbox(&b)[0].prompt.ends_with("late login delivery"));
    assert!(mailbox_status_section(&b, Some("factory-b")).contains(": receiving."));
    let service = service_for(&b, "b");
    let peers_text = coordinate(&service, json!({"action":"peers"}))
        .await
        .unwrap();
    assert!(
        peers_text.contains("Peer mailbox: receiving."),
        "{peers_text}"
    );
    for summary in [false, true] {
        let req =
            serde_json::from_value(json!({"action":"worker_status","summary":summary})).unwrap();
        let result = service
            .factory_request(rmcp::handler::server::wrapper::Parameters(req))
            .await
            .unwrap();
        let text = result
            .content
            .iter()
            .filter_map(|c| match c {
                rmcp::model::ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Peer mailbox: receiving."),
            "summary={summary}: {text}"
        );
    }
    tokio::task::spawn_blocking(move || {
        assert_eq!(
            http_mailbox(&a)
                .unwrap()
                .status(&receipt.id)
                .unwrap()
                .status,
            "delivered"
        );
        let section = cas::cloud::peers::peers_section(&b, Some("b"));
        assert!(section.contains("Peer mailbox: receiving."), "{section}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_supervisor_messages_a_peer_on_another_machine_and_gets_the_reply() {
    let (server, _registry, mailbox) = fake_cloud_with_mailbox().await;
    let endpoint = server.uri();
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    seed_project(&alpha, &endpoint, "github.com/acme/widgets");
    seed_project(&beta, &endpoint, "git@github.com:acme/widgets.git");
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());

    tokio::task::spawn_blocking(move || {
        supervisor(&alpha, "a");
        supervisor(&beta, "b");

        // A finds B by name and sends twice while B's daemon is offline.
        let peers = peers_of(&a, "a");
        let to_b = resolve_peer_target(&peers, "sup-b")
            .unwrap()
            .expect("B is a peer");
        let first = send_to_peer(
            &a,
            "a",
            to_b,
            "can you take cas-1234?",
            Some("take cas-1234?"),
            None,
        )
        .unwrap();
        assert_eq!(first.status, "queued");
        send_to_peer(
            &a,
            "a",
            to_b,
            "and cas-5678 after",
            Some("then cas-5678"),
            None,
        )
        .unwrap();
        let receipts = http_mailbox(&a).unwrap();
        assert_eq!(receipts.status(&first.id).unwrap().status, "queued");

        // B comes online: both arrive, in order, with sender and machine.
        let report = tick(&b, "b");
        assert_eq!((report.claimed, report.delivered), (2, 2));
        let rows = inbox(&b);
        assert_eq!(rows.len(), 2);
        // pin: the first queued body must remain first after mailbox delivery.
        assert!(rows[0].prompt.ends_with("can you take cas-1234?"));
        // pin: the second queued body must remain second after mailbox delivery.
        assert!(rows[1].prompt.ends_with("and cas-5678 after"));
        let envelope = parse_envelope(&rows[0].prompt).unwrap();
        assert_eq!(envelope.sender_name, "sup-a");
        assert_eq!(envelope.machine, "machine-alpha");
        // pin: the reply address must retain the sender and machine qualification.
        assert!(rows[0].prompt.contains("sup-a@machine-alpha"));
        assert_eq!(rows[0].target, "sup-b");
        assert!(!rows[0].urgent);
        assert_eq!(receipts.status(&first.id).unwrap().status, "delivered");

        // No duplicates on the next tick.
        assert_eq!(tick(&b, "b").claimed, 0);
        assert_eq!(inbox(&b).len(), 2);

        // B replies to the first message; its row is acked locally.
        let queue_b = open_prompt_queue_store(&b).unwrap();
        let reply = reply_to_peer_row(
            &b,
            queue_b.as_ref(),
            rows[0].id,
            "b",
            "sup-b",
            "yes, taking it",
            Some("taking cas-1234"),
            None,
        )
        .unwrap()
        .expect("row is a peer message");
        assert_eq!(reply.to, "sup-a@machine-alpha");
        assert!(
            queue_b
                .queued_prompt(rows[0].id)
                .unwrap()
                .unwrap()
                .acked_at
                .is_some()
        );

        // A receives the reply, linked to its message.
        let report = tick(&a, "a");
        assert_eq!(report.delivered, 1);
        let replies = inbox(&a);
        assert_eq!(replies.len(), 1);
        // pin: reply delivery must retain the original reply body.
        assert!(replies[0].prompt.ends_with("yes, taking it"));
        assert!(
            replies[0]
                .prompt
                .contains(&format!("in reply to {}", first.id)),
            "{}",
            replies[0].prompt
        );
        assert_eq!(
            parse_envelope(&replies[0].prompt).unwrap().sender_name,
            "sup-b"
        );
    })
    .await
    .unwrap();

    let stored = mailbox.lock().unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[2]["in_reply_to"], stored[0]["id"]);
}

#[tokio::test]
async fn a_peer_message_to_another_repo_is_refused_and_a_resend_is_one_message() {
    let (server, _registry, mailbox) = fake_cloud_with_mailbox().await;
    let endpoint = server.uri();
    let alpha = TestMachine::new("machine-alpha");
    let gamma = TestMachine::new("machine-gamma");
    seed_project(&alpha, &endpoint, "github.com/acme/widgets");
    seed_project(&gamma, &endpoint, "github.com/acme/gadgets");
    let a = alpha.cas_dir.clone();

    tokio::task::spawn_blocking(move || {
        supervisor(&alpha, "a");
        supervisor(&gamma, "g");
        // Discovery never offers another repo's supervisor ...
        assert!(
            resolve_peer_target(&peers_of(&a, "a"), "sup-g")
                .unwrap()
                .is_none()
        );
        // ... and the mailbox refuses an addressed send anyway.
        let mailbox = http_mailbox(&a).unwrap();
        let refused = mailbox.send(&PeerSend {
            project_id: "github.com/acme/widgets".into(),
            sender_agent_id: "a".into(),
            recipient_agent_id: "g".into(),
            body: "hi".into(),
            summary: None,
            in_reply_to: None,
            dedupe_key: "k1".into(),
            scope: Default::default(),
            recipient_project_id: None,
        });
        assert!(refused.unwrap_err().contains("403"));

        let resend = PeerSend {
            project_id: "github.com/acme/widgets".into(),
            sender_agent_id: "a".into(),
            recipient_agent_id: "a".into(),
            body: "note to self".into(),
            summary: None,
            in_reply_to: None,
            dedupe_key: "k2".into(),
            scope: Default::default(),
            recipient_project_id: None,
        };
        assert_eq!(mailbox.send(&resend).unwrap().status, "queued");
        assert_eq!(mailbox.send(&resend).unwrap().status, "duplicate");
    })
    .await
    .unwrap();
    assert_eq!(mailbox.lock().unwrap().len(), 1);
}

fn service_for(cas_dir: &Path, agent_id: &str) -> cas::mcp::CasService {
    let core = cas::mcp::CasCore::with_daemon(cas_dir.to_path_buf(), None, None);
    core.set_agent_id_for_testing(agent_id.to_string());
    cas::mcp::CasService::new(core, None)
}

async fn coordinate(service: &cas::mcp::CasService, request: Value) -> Result<String, String> {
    let request: cas_mcp::types::CoordinationRequest = serde_json::from_value(request).unwrap();
    service
        .coordination(rmcp::handler::server::wrapper::Parameters(request))
        .await
        .map(|result| {
            result
                .content
                .iter()
                .filter_map(|content| match content {
                    rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .map_err(|error| error.message.to_string())
}

/// The MCP surface: `coordination action=message` to `name@machine` goes
/// through the mailbox, an urgent peer message is refused, the recipient
/// replies with `in_reply_to`, and `message_status id=` reads the receipt.
#[tokio::test]
async fn coordination_message_reaches_a_peer_and_message_status_reads_the_receipt() {
    // The MCP caller identity comes from the registry, never from the runner's
    // ambient CAS_* environment (a factory worker runs these tests).
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cloud = FakeCloud::start();
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    cloud.seed(&alpha.cas_dir, "github.com/acme/widgets");
    cloud.seed(&beta.cas_dir, "github.com/acme/widgets");
    // The machines (and their temp directories) live for the whole test.
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    let (a2, b2) = (a.clone(), b.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a2, "machine-alpha", "a");
        supervisor_at(&b2, "machine-beta", "b");
    })
    .await
    .unwrap();
    let (service_a, service_b) = (service_for(&a, "a"), service_for(&b, "b"));

    let urgent = coordinate(
        &service_a,
        json!({"action": "message", "target": "sup-b@machine-beta", "summary": "now", "message": "stop", "urgent": true}),
    )
    .await
    .unwrap_err();
    assert!(urgent.contains("cannot be urgent"), "{urgent}");

    let notice_id = cas::store::open_supervisor_queue_store(&a)
        .unwrap()
        .notify(
            "a",
            "supervisor_notice",
            &json!({"kind": "premerge_verification", "detail": "review dispatched", "recipient": "sup-a", "factory_session": "factory-a"}).to_string(),
            cas_store::NotificationPriority::High,
        )
        .unwrap();
    let request = serde_json::from_value(json!({
        "action": "message", "target": "sup-b@machine-beta", "summary": "take cas-1234?",
        "message": "can you take cas-1234?", "kind": "ask", "in_reply_to": notice_id,
    }))
    .unwrap();
    let error = service_a
        .coordination(rmcp::handler::server::wrapper::Parameters(request))
        .await
        .unwrap_err();
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS, "{error}");

    let sent = coordinate(
        &service_a,
        json!({"action": "message", "target": "sup-b@machine-beta", "summary": "take cas-1234?", "message": "can you take cas-1234?"}),
    )
    .await
    .unwrap();
    assert!(
        sent.contains("sup-b@machine-beta"),
        "{sent}"
    );
    // pin: a queued Cloud send is not delivery to the recipient's machine or supervisor (GH #1626).
    assert!(sent.contains("queued") && !sent.contains("delivered"), "{sent}");

    let bb = b.clone();
    let rows = tokio::task::spawn_blocking(move || {
        tick(&bb, "b");
        inbox(&bb)
    })
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    let incoming = parse_envelope(&rows[0].prompt).unwrap();
    let peer_message_id = incoming.id.as_str();
    assert!(sent.contains(peer_message_id), "{sent}");

    // pin: cas-7dd1d, an untyped peer message must arrive as an ask for the wake gate.
    assert!(rows[0].prompt.lines().next().unwrap().contains("kind=\"ask\""), "untyped peer mail must arrive as an ask: {}", rows[0].prompt);

    let replied = coordinate(
        &service_b,
        json!({"action": "message", "target": "sup-a", "summary": "taking it", "message": "yes", "in_reply_to": rows[0].id}),
    )
    .await
    .unwrap();
    assert!(
        replied.contains("Reply sent to peer supervisor sup-a@machine-alpha"),
        "{replied}"
    );

    let status = coordinate(
        &service_a,
        json!({"action": "message_status", "id": peer_message_id}),
    )
    .await
    .unwrap();
    // pin: Cloud's delivered status proves machine acceptance, never supervisor surfacing.
    assert!(status.contains("accepted by recipient machine"), "{status}");
    assert!(status.contains("surfacing not confirmed"), "{status}");

    let aa = a.clone();
    let replies = tokio::task::spawn_blocking(move || {
        tick(&aa, "a");
        inbox(&aa)
    })
    .await
    .unwrap();
    assert_eq!(replies.len(), 1);
    assert!(replies[0].prompt.ends_with("yes"));
    let reply = parse_envelope(&replies[0].prompt).unwrap();
    assert_eq!(reply.in_reply_to.as_deref(), Some(peer_message_id));
    assert!(reply.wakes_idle(),
        "an untyped answer must wake the supervisor that asked");
    let answer_body = "I will take it";
    coordinate(&service_b, json!({"action":"message", "target":"sup-a", "summary":"answer", "message":answer_body, "kind":"answer", "in_reply_to":rows[0].id})).await.unwrap();
    let aa = a.clone();
    let answers = tokio::task::spawn_blocking(move || { tick(&aa, "a"); inbox(&aa) }).await.unwrap();
    let answer = answers.iter().find(|row| row.prompt.ends_with(answer_body)).unwrap();
    assert!(parse_envelope(&answer.prompt).unwrap().wakes_idle());
    let invalid = coordinate(&service_b, json!({"action":"message", "target":"sup-a", "summary":"invalid", "message":"unknown kind", "kind":"answr", "in_reply_to":rows[0].id})).await.unwrap_err();
    // pin: an unsupported kind must return an actionable validation error.
    assert!(invalid.contains("unknown peer message kind"), "{invalid}");
    for (kind, blocker, wake, wakes) in [
        (None, false, None, true), (None, false, Some(false), false),
        (Some("ask"), false, Some(false), false),
        (Some("blocker"), false, None, true), (None, true, None, true), (Some("status"), false, None, true),
        (Some("receipt"), false, None, false), (Some("quiet"), false, None, false),
    ] {
        let body = format!("peer intent {kind:?} blocker={blocker} wake={wake:?}");
        coordinate(&service_a, json!({"action":"message", "target":"sup-b@machine-beta", "summary":"peer intent", "message":body, "kind":kind, "blocker":blocker, "wake":wake})).await.unwrap();
        let bb = b.clone();
        let rows = tokio::task::spawn_blocking(move || { tick(&bb, "b"); inbox(&bb) }).await.unwrap();
        let row = rows.iter().find(|row| row.prompt.ends_with(&body)).unwrap();
        let envelope = parse_envelope(&row.prompt).unwrap();
        assert_eq!(envelope.wakes_idle(), wakes, "{envelope:?}");
    }
}

fn public_outbox_status(root: &Path, id: &str) -> String {
    tokio::runtime::Handle::current()
        .block_on(coordinate(
            &service_for(root, "a"),
            json!({"action":"message_status","id":id}),
        ))
        .unwrap()
}

/// The cloud accepted the first send but its receipt was lost. Automatic
/// retry must reuse the local row key; a deliberate identical send is new.
struct AcceptThenFail {
    send: Send,
    first: std::sync::atomic::AtomicBool,
}
impl Respond for AcceptThenFail {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let accepted = self.send.respond(request);
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            ResponseTemplate::new(503).set_body_string("receipt lost after acceptance")
        } else {
            accepted
        }
    }
}

#[tokio::test]
async fn linked_peer_reply_stops_only_its_due_retry_cas_1230() {
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let send = Send(registry, mailbox);
    let accepted = Mutex::new(std::collections::HashSet::new());
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(move |request: &Request| {
            let receipt = send.respond(request);
            let payload: Value = serde_json::from_slice(&request.body).unwrap();
            let key = payload["dedupe_key"].as_str().unwrap();
            if payload["sender_agent_id"] == "a" && accepted.lock().unwrap().insert(key.to_owned()) {
                ResponseTemplate::new(503)
            } else {
                receipt
            }
        })
        .with_priority(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let alpha = TestMachine::new("machine-alpha");
        let beta = TestMachine::new("machine-beta");
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let peers = peers_of(&alpha.cas_dir, "a");
        for body in ["Please approve the train", "Please inspect the lane"] {
            assert!(send_to_peer(&alpha.cas_dir, "a", &peers[0], body, Some(body), None).is_err());
        }
        assert_eq!(tick(&beta.cas_dir, "b").delivered, 2);
        let rows = inbox(&beta.cas_dir);
        let original = rows.iter().find(|row| parse_envelope(&row.prompt).unwrap().id == "pm_1").unwrap();
        let queue = open_prompt_queue_store(&beta.cas_dir).unwrap();
        assert!(reply_to_peer_row(&beta.cas_dir, queue.as_ref(), original.id, "b", "sup-b",
            "Ready to proceed", Some("Train approved"), None).unwrap().is_some());

        let conn = rusqlite::Connection::open(alpha.cas_dir.join("cas.db")).unwrap();
        assert_eq!(conn.execute(
            "UPDATE peer_message_outbox SET next_attempt_at=0 WHERE state='retrying' AND cloud_id IS NULL", [],
        ).unwrap(), 2);
        let received = tick(&alpha.cas_dir, "a");
        assert!(received.errors.is_empty(), "{received:?}");
        assert_eq!(received.delivered, 1);
        let state = |row_id: i64| conn.query_row(
            "SELECT state,cloud_id,attempts FROM peer_message_outbox WHERE id=?1", [row_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, u32>(2)?)),
        ).unwrap();
        assert_eq!(state(1), ("sent".into(), "pm_1".into(), 1));
        assert_eq!(state(2), ("sent".into(), "pm_2".into(), 2));
    }).await.unwrap();
}

#[tokio::test]
async fn cas_13c7_automatic_retry_keeps_logical_send_key_and_identical_sends_distinct() {
    use cas::cloud::peer_mailbox::{PeerMailboxRuntime, outbox_status_text};
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(AcceptThenFail {
            send: Send(registry, mailbox.clone()),
            first: std::sync::atomic::AtomicBool::new(true),
        })
        .with_priority(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let alpha = TestMachine::new("machine-alpha");
        let beta = TestMachine::new("machine-beta");
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let peers = peers_of(&alpha.cas_dir, "a");
        let error = send_to_peer(&alpha.cas_dir, "a", &peers[0], "hold merges", None, None)
            .unwrap_err()
            .to_string();

        let retrying = outbox_status_text(&alpha.cas_dir, "peer-outbox:1")
            .unwrap()
            .unwrap();
        assert!(
            retrying.contains(": retrying") && retrying.contains("503"),
            "{retrying}"
        );
        assert!(public_outbox_status(&alpha.cas_dir, "peer-outbox:1").contains(": retrying"));
        let second =
            send_to_peer(&alpha.cas_dir, "a", &peers[0], "hold merges", None, None).unwrap();
        assert_ne!(second.id, "pm_1");
        // Simulate restart after local enqueue but before taking the retry lease.
        let conn = rusqlite::Connection::open(alpha.cas_dir.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE peer_message_outbox SET state='pending',next_attempt_at=0 WHERE id=1",
            [],
        )
        .unwrap();
        assert!(
            outbox_status_text(&alpha.cas_dir, "peer-outbox:1")
                .unwrap()
                .unwrap()
                .contains(": pending")
        );
        assert!(public_outbox_status(&alpha.cas_dir, "peer-outbox:1").contains(": pending"));
        // Competing daemon consumers share a project outbox; its atomic row
        // lease permits one HTTP retry even when both observe a due send.
        let mut second_supervisor = Agent::new("second-local".into(), "sup-second".into());
        second_supervisor.role = AgentRole::Supervisor;
        second_supervisor.factory_session = Some("other-session".into());
        open_agent_store(&alpha.cas_dir)
            .unwrap()
            .register(&second_supervisor)
            .unwrap();
        std::thread::scope(|scope| {
            for session in ["factory-a", "other-session"] {
                let root = &alpha.cas_dir;
                scope.spawn(move || {
                    let report = PeerMailboxRuntime::start(root, session)
                        .unwrap()
                        .tick_blocking();
                    assert!(report.errors.is_empty(), "{report:?}");
                });
            }
        });
        assert_eq!(
            conn.query_row(
                "SELECT attempts FROM peer_message_outbox WHERE id=1",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            2
        );
        let sent = outbox_status_text(&alpha.cas_dir, "peer-outbox:1")
            .unwrap()
            .unwrap();
        assert!(
            sent.contains(": sent") && sent.contains("cloud message pm_1"),
            "{sent}"
        );
        assert!(public_outbox_status(&alpha.cas_dir, "peer-outbox:1").contains(": sent"));
        assert_eq!(tick(&beta.cas_dir, "b").delivered, 2);
        assert_eq!(inbox(&beta.cas_dir).len(), 2);
        assert_eq!(
            mailbox.lock().unwrap().len(),
            2,
            "cloud retry must not duplicate accepted send"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cas_13c7_outbox_expires_once_and_notifies_sender_after_restart() {
    use cas::cloud::peer_mailbox::{OUTBOX_TTL_SECS, PeerMailboxRuntime, outbox_status_text};
    let (server, _registry, _mailbox) = fake_cloud_with_mailbox().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(503).set_body_string("temporarily unavailable"))
        .with_priority(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let alpha = TestMachine::new("machine-alpha");
        let beta = TestMachine::new("machine-beta");
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let peers = peers_of(&alpha.cas_dir, "a");
        assert!(send_to_peer(&alpha.cas_dir, "a", &peers[0], "will expire", None, None).is_err());
        let conn = rusqlite::Connection::open(alpha.cas_dir.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE peer_message_outbox SET created_at=?1,next_attempt_at=0 WHERE id=1",
            [chrono::Utc::now().timestamp() - OUTBOX_TTL_SECS - 1],
        )
        .unwrap();
        let agents = open_agent_store(&alpha.cas_dir).unwrap();
        let mut sender = agents.get("a").unwrap();
        sender.factory_session = Some("restarted-session".into());
        agents.update(&sender).unwrap();
        for _ in 0..2 {
            let report = PeerMailboxRuntime::start(&alpha.cas_dir, "restarted-session")
                .unwrap()
                .tick_blocking();
            assert!(report.errors.is_empty(), "{report:?}");
        }
        let expired = outbox_status_text(&alpha.cas_dir, "peer-outbox:1")
            .unwrap()
            .unwrap();
        assert!(
            expired.contains(": abandoned") && expired.contains("TTL expired"),
            "{expired}"
        );
        assert!(public_outbox_status(&alpha.cas_dir, "peer-outbox:1").contains(": abandoned"));
        let notices = inbox(&alpha.cas_dir);
        assert_eq!(
            notices.len(),
            1,
            "restart must not duplicate sender abandonment notice"
        );
        assert_eq!(notices[0].target, "sup-a");
        // pin: abandonment must identify the durable outbox receipt for status lookup.
        assert!(notices[0].prompt.contains("peer-outbox:1"));
    })
    .await
    .unwrap();
}

/// GH #1731 §4: Cloud accepted a send ("queued") and the peer read it 613 s
/// later. Only the late, still-queued message alerts its sender, once.
#[tokio::test]
async fn gh_1731_accepted_peer_message_still_undelivered_alerts_sender_once() {
    let (server, _registry, _mailbox) = fake_cloud_with_mailbox().await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let alpha = TestMachine::new("machine-alpha");
        let beta = TestMachine::new("machine-beta");
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let peers = peers_of(&alpha.cas_dir, "a");
        let read = send_to_peer(&alpha.cas_dir, "a", &peers[0], "read promptly", None, None).unwrap();
        assert_eq!(tick(&beta.cas_dir, "b").delivered, 1);
        let held = send_to_peer(&alpha.cas_dir, "a", &peers[0], "open the test window", None, None).unwrap();
        let conn = rusqlite::Connection::open(alpha.cas_dir.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE peer_message_outbox SET created_at=?1",
            [chrono::Utc::now().timestamp() - 600],
        )
        .unwrap();
        let fresh = send_to_peer(&alpha.cas_dir, "a", &peers[0], "just sent", None, None).unwrap();
        for _ in 0..2 {
            assert!(tick(&alpha.cas_dir, "a").errors.is_empty());
        }
        let notices = inbox(&alpha.cas_dir);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].target, "sup-a");
        assert!(notices[0].prompt.contains(&held.id));
        assert!(!notices[0].prompt.contains(&read.id) && !notices[0].prompt.contains(&fresh.id));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cas_13c7_auth_failure_does_not_retry_and_nonfactory_recipient_is_typed_refusal() {
    use cas::cloud::peer_mailbox::{PeerMailboxRuntime, PeerSendError, outbox_status_text};
    let (server, _registry, mailbox) = fake_cloud_with_mailbox().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(401).set_body_string("login expired"))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let alpha = TestMachine::new("machine-alpha");
        let beta = TestMachine::new("machine-beta");
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        supervisor(&beta, "b");
        let mut peer = peers_of(&alpha.cas_dir, "a").remove(0);
        peer.session = None;
        assert!(matches!(
            send_to_peer(&alpha.cas_dir, "a", &peer, "hello", None, None),
            Err(PeerSendError::NoReceivingDaemon(_))
        ));
        peer.session = Some("factory-b".into());
        let error = send_to_peer(&alpha.cas_dir, "a", &peer, "hello", None, None)
            .unwrap_err()
            .to_string();

        assert!(
            outbox_status_text(&alpha.cas_dir, "peer-outbox:1")
                .unwrap()
                .unwrap()
                .contains(": abandoned")
        );
        PeerMailboxRuntime::start(&alpha.cas_dir, "factory-a")
            .unwrap()
            .tick_blocking();
        assert!(mailbox.lock().unwrap().is_empty());
        std::fs::remove_file(alpha.cas_dir.join("cloud.json")).unwrap();
        assert!(send_to_peer(&alpha.cas_dir, "a", &peer, "logged out", None, None).is_err());
        let conn = rusqlite::Connection::open(alpha.cas_dir.join("cas.db")).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM peer_message_outbox", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1,
            "no retry row while logged out"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cas_13c7_ack_checks_each_result_and_claim_denial_is_visible() {
    let (server, _registry, _mailbox) = fake_cloud_with_mailbox().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"results":[{"id":"pm_1","status":409}]})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/peer-messages/pm_1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"pm_1","status":"leased","attempts":2})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"messages":[],"denied":["github.com/acme/widgets"]})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let machine = TestMachine::new("machine-alpha");
        seed_project(&machine, &endpoint, "github.com/acme/widgets");
        supervisor(&machine, "a");
        let mailbox = http_mailbox(&machine.cas_dir).unwrap();
        let error = mailbox
            .ack(
                "same-consumer",
                &[(
                    "pm_1".into(),
                    cas::cloud::peer_mailbox::PeerAckOutcome::Delivered,
                )],
            )
            .unwrap_err();
        assert!(error.contains("409"), "{error}");
        let report = tick(&machine.cas_dir, "a");
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("denied") && e.contains("github.com/acme/widgets")),
            "{report:?}"
        );
    })
    .await
    .unwrap();
}

/// GH #1186's unqualified target must receive an honest, immediate outcome.
#[tokio::test]
async fn cas_a19b_unknown_target_never_promises_registration() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let machine = TestMachine::new("soundwave");
    seed_project(&machine, &server.uri(), "github.com/acme/widgets");
    let root = machine.cas_dir.clone();
    tokio::task::spawn_blocking(move || supervisor_at(&root, "soundwave", "a"))
        .await
        .unwrap();
    for target in ["calm-marten-67", "calm-marten-67@prowl"] {
        let result = coordinate(
            &service_for(&machine.cas_dir, "a"),
            json!({
                "action": "message", "target": target, "summary": "hold staging",
                "message": "Please hold staging merges while I promote staging to main."
            }),
        )
        .await
        .unwrap_err();
        assert!(
            result.contains(&format!(
                "no supervisor or worker named {target} in this project or its peers"
            )),
            "{result}"
        );
        assert!(!result.contains("will deliver on registration"), "{result}");
        assert!(inbox(&machine.cas_dir).is_empty());
    }
}

#[tokio::test]
async fn cas_a19b_named_remote_target_returns_a_mailbox_receipt() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let alpha = TestMachine::new("soundwave");
    let beta = TestMachine::new("prowl");
    seed_project(&alpha, &server.uri(), "github.com/acme/widgets");
    seed_project(&beta, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a, "soundwave", "a");
        supervisor_at(&b, "prowl", "b");
    })
    .await
    .unwrap();
    registry.lock().unwrap().get_mut("b").unwrap()["name"] = json!("calm-marten-67");
    let sent = coordinate(
        &service_for(&alpha.cas_dir, "a"),
        json!({
            "action": "message", "target": "calm-marten-67", "summary": "hold staging",
            "message": "Please hold staging merges while I promote staging to main."
        }),
    )
    .await
    .unwrap();
    assert!(
        sent.contains("calm-marten-67@prowl"),
        "{sent}"
    );
    // pin: queued receipt must not claim recipient delivery even for a resolved named peer.
    assert!(sent.contains("queued") && !sent.contains("delivered"), "{sent}");
    assert!(sent.contains("pm_1"), "{sent}");
    assert_eq!(mailbox.lock().unwrap().len(), 1);
    assert!(inbox(&alpha.cas_dir).is_empty());
}

#[tokio::test]
async fn cas_a19b_unqualified_target_names_cloud_lookup_failures() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let machine = TestMachine::new("soundwave");
    seed_project(&machine, &server.uri(), "github.com/acme/widgets");
    let root = machine.cas_dir.clone();
    tokio::task::spawn_blocking(move || supervisor_at(&root, "soundwave", "a"))
        .await
        .unwrap();
    let service = service_for(&machine.cas_dir, "a");
    let request = json!({"action": "message", "target": "calm-marten-67", "summary": "hold staging", "message": "hold staging"});
    for status in [401, 503] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(status))
            .with_priority(1)
            .mount(&server)
            .await;
        let error = coordinate(&service, request.clone()).await.unwrap_err();
        assert!(
            error.contains(&status.to_string()) && error.contains("calm-marten-67"),
            "{error}"
        );
        assert!(inbox(&machine.cas_dir).is_empty());
    }
    let mut config = cas::cloud::CloudConfig::load_from_cas_dir(&machine.cas_dir).unwrap();
    config.token = None;
    config.save_to_cas_dir(&machine.cas_dir).unwrap();
    let error = coordinate(&service, request.clone()).await.unwrap_err();

    config.token = Some("test-token".to_string());
    // A closed loopback listener deterministically refuses the connection.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    config.endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    config.save_to_cas_dir(&machine.cas_dir).unwrap();
    let error = coordinate(&service, request).await.unwrap_err();
    assert!(
        error.contains("calm-marten-67"),
        "{error}"
    );
    assert!(inbox(&machine.cas_dir).is_empty());
}

#[tokio::test]
async fn cas_a19b_known_peer_names_mailbox_failure() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let alpha = TestMachine::new("soundwave");
    let beta = TestMachine::new("prowl");
    seed_project(&alpha, &server.uri(), "github.com/acme/widgets");
    seed_project(&beta, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a, "soundwave", "a");
        supervisor_at(&b, "prowl", "b");
    })
    .await
    .unwrap();
    for (status, cause) in [
        (401, "unauthorized"),
        (404, "recipient_not_found"),
        (403, "sender_not_owned"),
        (409, "dedupe_key_conflict"),
        (400, "invalid_project"),
        (400, "invalid_in_reply_to"),
        (400, "invalid_request"),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"error": cause})))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let error = coordinate(&service_for(&alpha.cas_dir, "a"), json!({
        "action": "message", "target": "sup-b", "summary": "hold staging", "message": format!("hold staging ({cause})")
    })).await.unwrap_err();
        assert!(
            error.contains(&status.to_string())
                && error.contains(cause)
                && error.contains("sup-b@prowl"),
            "{error}"
        );
        assert!(inbox(&alpha.cas_dir).is_empty());
    }
}

#[tokio::test]
async fn cas_a19b_status_404_names_visibility_without_claiming_delivery() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let machine = TestMachine::new("soundwave");
    seed_project(&machine, &server.uri(), "github.com/acme/widgets");
    let root = machine.cas_dir.clone();
    tokio::task::spawn_blocking(move || supervisor_at(&root, "soundwave", "a"))
        .await
        .unwrap();
    let error = coordinate(
        &service_for(&machine.cas_dir, "a"),
        json!({
            "action": "message_status", "id": "pm_404"
        }),
    )
    .await
    .unwrap_err();
}

#[tokio::test]
async fn cas_a19b_only_a_pending_local_spawn_can_wait_for_registration() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let machine = TestMachine::new("soundwave");
    let mut agent = Agent::new("a".into(), "sup-a".into());
    agent.role = AgentRole::Supervisor;
    agent.factory_session = Some("factory-a".into());
    open_agent_store(&machine.cas_dir)
        .unwrap()
        .register(&agent)
        .unwrap();
    let spawns = cas::store::open_spawn_queue_store(&machine.cas_dir).unwrap();
    let id = spawns
        .enqueue_spawn(
            1,
            &["new-fox-1".into()],
            true,
            None,
            Some("factory-a"),
            None,
        )
        .unwrap();
    let request =
        json!({"action": "message", "target": "new-fox-1", "summary": "hello", "message": "hello"});
    let service = service_for(&machine.cas_dir, "a");
    let sent = coordinate(&service, request.clone()).await.unwrap();
    let rows = inbox(&machine.cas_dir);
    assert_eq!(rows.len(), 1);
    assert!(
        sent.starts_with(&format!("queued #{} → new-fox-1 (enqueued)\n", rows[0].id)),
        "{sent}"
    );
    assert!(sent.contains("Target is not registered yet"), "{sent}");
    assert!(
        sent.contains("the row will deliver when it registers"),
        "{sent}"
    );
    assert!(
        sent.contains(&format!("message_status notification_id={}", rows[0].id)),
        "{sent}"
    );
    // Once the spawn fails, an empty cloud lookup can establish that the
    // name is unknown both locally and remotely.
    seed_project(&machine, &server.uri(), "github.com/acme/widgets");
    spawns
        .record_spawn_state(
            id,
            cas_store::SpawnLifecycleState::Failed,
            None,
            Some("launch failed"),
        )
        .unwrap();
    let error = coordinate(&service, request).await.unwrap_err();

    assert_eq!(inbox(&machine.cas_dir).len(), 1);
}

#[test]
fn cas_a19b_abandonment_notifies_sender_once_with_id_and_reason() {
    let machine = TestMachine::new("soundwave");
    let queue = open_prompt_queue_store(&machine.cas_dir).unwrap();
    let id = queue
        .enqueue_with_session("sup-a", "missing-worker", "hello", "factory-a")
        .unwrap();
    queue
        .abandon_ineligible_session_targets(&["sup-a"], "factory-a", -1)
        .unwrap();
    let notices = queue
        .poll_unseen_for_recipient("sup-a", Some("factory-a"), 10)
        .unwrap();
    assert_eq!(notices.len(), 1, "sender receives abandonment notice");
    assert!(
        notices[0].prompt.contains(&id.to_string())
            && notices[0]
                .prompt
                .contains("target no longer belongs to factory session"),
        "{}",
        notices[0].prompt
    );
    assert_eq!(
        queue
            .abandon_ineligible_session_targets(&["sup-a"], "factory-a", -1)
            .unwrap(),
        0
    );
    // Test an unread notice separately: inbox polling above correctly marks
    // delivery, so abandoning that already delivered row would be illegal.
    let another = queue
        .enqueue_with_session("sup-a", "missing-worker", "again", "factory-a")
        .unwrap();
    queue.mark_abandoned(another, Some("target gone")).unwrap();
    let pending = queue.peek_all(10).unwrap();
    assert_eq!(pending.len(), 1);
    queue
        .mark_abandoned(pending[0].id, Some("sender gone"))
        .unwrap();
    assert!(queue.peek_all(10).unwrap().is_empty());
}

#[tokio::test]
async fn cas_a19b_unconfigured_project_fails_immediately() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let machine = TestMachine::new("soundwave");
    let mut agent = Agent::new("a".into(), "sup-a".into());
    agent.role = AgentRole::Supervisor;
    open_agent_store(&machine.cas_dir)
        .unwrap()
        .register(&agent)
        .unwrap();
    for target in ["calm-marten-67", "calm-marten-67@prowl"] {
        let error = coordinate(&service_for(&machine.cas_dir, "a"), json!({
            "action": "message", "target": target, "summary": "hold staging", "message": "hold staging"
        })).await.unwrap_err();

        assert!(inbox(&machine.cas_dir).is_empty());
    }
}

/// All terminal paths notify the authenticated sender in its own session,
/// including when a supervisor's worker-facing source label is "supervisor".
#[test]
fn cas_a19b_every_abandonment_path_notifies_the_registered_sender() {
    for path in ["retry", "explicit", "stale", "manual"] {
        let machine = TestMachine::new("soundwave");
        let mut sender = Agent::new("sender-id".into(), "calm-puma-54".into());
        sender.role = AgentRole::Supervisor;
        sender.factory_session = Some("sender-session".into());
        open_agent_store(&machine.cas_dir)
            .unwrap()
            .register(&sender)
            .unwrap();
        let queue = open_prompt_queue_store(&machine.cas_dir).unwrap();
        let id = queue
            .enqueue_urgent_with_outcome(
                "supervisor",
                "lost-worker",
                "hold staging",
                Some("recipient-session"),
                None,
                None,
                false,
                Some(&cas_store::QueueOrigin::RegisteredAgent {
                    agent_id: sender.id,
                }),
            )
            .unwrap()
            .id();
        let old = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        rusqlite::Connection::open(machine.cas_dir.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at = ?1, first_attempt_at = ?1 WHERE id = ?2",
                rusqlite::params![old, id],
            )
            .unwrap();
        match path {
            "retry" => {
                queue
                    .record_retry(
                        id,
                        cas_store::PendingReason::AdapterRetryable,
                        Some("network unavailable"),
                    )
                    .unwrap();
            }
            "explicit" => {
                queue.abandon_pending_older_than(900).unwrap();
            }
            "stale" => {
                queue.expire_stale_pending(900).unwrap();
            }
            "manual" => {
                queue
                    .mark_abandoned(id, Some("target disappeared"))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.stage, cas_store::DeliveryStage::Abandoned, "{path}");
        let notices = queue
            .poll_unseen_for_recipient("calm-puma-54", Some("sender-session"), 10)
            .unwrap();
        assert_eq!(notices.len(), 1, "{path}");
        assert!(
            notices[0]
                .prompt
                .contains(&format!("Message {id} to lost-worker")),
            "{}",
            notices[0].prompt
        );
        assert!(
            notices[0]
                .prompt
                .contains(report.pending_detail.as_deref().unwrap()),
            "{}",
            notices[0].prompt
        );
        assert!(
            queue
                .poll_unseen_for_recipient("supervisor", Some("recipient-session"), 10)
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn cas_a19b_peer_without_a_factory_daemon_is_refused() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let alpha = TestMachine::new("soundwave");
    let beta = TestMachine::new("prowl");
    seed_project(&alpha, &server.uri(), "github.com/acme/widgets");
    seed_project(&beta, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a, "soundwave", "a");
        supervisor_at(&b, "prowl", "b");
    })
    .await
    .unwrap();
    registry.lock().unwrap().get_mut("b").unwrap()["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("factory_session");
    let error = coordinate(&service_for(&alpha.cas_dir, "a"), json!({
        "action": "message", "target": "sup-b", "summary": "hold staging", "message": "hold staging"
    })).await.unwrap_err();

    assert!(mailbox.lock().unwrap().is_empty());
    assert!(inbox(&alpha.cas_dir).is_empty());
}

#[test]
fn cas_a19b_peer_abandonment_survives_an_unregistered_sender() {
    let machine = TestMachine::new("soundwave");
    let agents = open_agent_store(&machine.cas_dir).unwrap();
    let mut sender = Agent::new("old-sender".into(), "calm-puma-54".into());
    sender.role = AgentRole::Supervisor;
    sender.factory_session = Some("ended-session".into());
    agents.register(&sender).unwrap();
    agents.unregister(&sender.id).unwrap();
    let mut successor = Agent::new("new-sender".into(), "new-puma-55".into());
    successor.role = AgentRole::Supervisor;
    successor.factory_session = Some("new-session".into());
    agents.register(&successor).unwrap();
    let queue = open_prompt_queue_store(&machine.cas_dir).unwrap();
    for _ in 0..2 {
        queue
            .notify_peer_send_abandoned(
                &sender.id,
                &sender.name,
                sender.factory_session.as_deref(),
                42,
                "calm-marten-67@prowl",
                "retry deadline expired",
            )
            .unwrap();
    }
    let notices = queue
        .poll_unseen_for_recipient("new-puma-55", Some("new-session"), 10)
        .unwrap();
    assert_eq!(notices.len(), 1);
    assert!(
        // pin: abandonment must retain its durable outbox receipt across sessions.
        notices[0].prompt.contains("peer-outbox:42")
            // pin: the failure reason must survive rerouting to the successor session.
            && notices[0].prompt.contains("retry deadline expired")
            // pin: the notice must name the original sender after that sender exits.
            && notices[0].prompt.contains("calm-puma-54"),
        "{}",
        notices[0].prompt
    );
    // With no live supervisor, the notice remains visible to a future session.
    agents.unregister(&successor.id).unwrap();
    queue
        .notify_peer_send_abandoned(
            &sender.id,
            &sender.name,
            sender.factory_session.as_deref(),
            43,
            "calm-marten-67@prowl",
            "retry deadline expired",
        )
        .unwrap();
    let future = queue
        .poll_unseen_for_recipient("supervisor", Some("future-session"), 10)
        .unwrap();
    assert_eq!(future.len(), 1);
    // pin: the future-session notice must identify its own durable outbox receipt.
    assert!(future[0].prompt.contains("peer-outbox:43"));
}

#[tokio::test]
async fn ct2_p3_overcap_peer_body_readable() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _registry, mailbox) = fake_cloud_with_mailbox().await;
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    seed_project(&alpha, &server.uri(), "github.com/acme/widgets");
    seed_project(&beta, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    let (aa, bb) = (a.clone(), b.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&aa, "machine-alpha", "a");
        supervisor_at(&bb, "machine-beta", "b");
    }).await.unwrap();
    let (sender, receiver) = (service_for(&a, "a"), service_for(&b, "b"));
    let body = format!("contract-v2 over-cap body\n{}\nend-of-body", "readable 体\n".repeat(400));
    assert!(body.chars().count() > cas::config::Config::default().factory().message_max_chars);
    coordinate(&sender, json!({"action":"message", "target":"sup-b@machine-beta", "summary":"long peer body", "message":body, "kind":"ask"})).await.unwrap();
    assert_eq!(mailbox.lock().unwrap()[0]["body"].as_str(), Some(format!("<cas-peer-intent kind=\"ask\"/>\n{body}").as_str()));
    let rows = tokio::task::spawn_blocking(move || { tick(&b, "b"); inbox(&b) }).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].prompt.ends_with(&body));
    let reply = format!("reply\n{body}");
    coordinate(&receiver, json!({"action":"message", "target":"sup-a@machine-alpha", "summary":"long peer reply", "message":reply, "in_reply_to":rows[0].id})).await.unwrap();
    assert_eq!(mailbox.lock().unwrap()[1]["body"].as_str(), Some(format!("<cas-peer-intent kind=\"answer\"/>\n{reply}").as_str()));
    let rows = tokio::task::spawn_blocking(move || { tick(&a, "a"); inbox(&a) }).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].prompt.ends_with(&reply));
}


async fn restart_peer_mail(unregister: bool, legacy: bool, fail_notice: bool) {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    if fail_notice {
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .and(wiremock::matchers::body_partial_json(
                json!({"sender_agent_id":"b-new"}),
            ))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    let endpoint = server.uri();
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    tokio::task::spawn_blocking(move || {
        seed_project(&alpha, &endpoint, "github.com/acme/widgets");
        seed_project(&beta, &endpoint, "github.com/acme/widgets");
        supervisor(&alpha, "a");
        let register = |id: &str| {
            let mut agent = Agent::new(id.into(), "peer-beta".into());
            agent.role = AgentRole::Supervisor;
            agent.machine_id = Some("machine-beta".into());
            // The named factory survives a full daemon restart; only its
            // supervisor agent ID/process lifetime changes.
            agent.factory_session = Some("factory-b-new".into());
            let config = cas::cloud::CloudConfig::load_from_cas_dir(&beta.cas_dir).unwrap();
            cas::cloud::CloudCoordinator::new(config)
                .unwrap()
                .with_canonical_id(Some("github.com/acme/widgets".into()))
                .register_with_focus(&agent, Some("cas-571d"))
                .unwrap();
            open_agent_store(&beta.cas_dir)
                .unwrap()
                .register(&agent)
                .unwrap();
        };
        register("b-old");
        let agents = open_agent_store(&beta.cas_dir).unwrap();
        if unregister {
            agents.unregister("b-old").unwrap();
            if legacy {
                // A pre-upgrade SessionEnd row had no typed retirement metadata.
                rusqlite::Connection::open(beta.cas_dir.join("cas.db"))
                    .unwrap()
                    .execute(
                        "UPDATE events SET metadata = NULL WHERE entity_id = 'b-old'",
                        [],
                    )
                    .unwrap();
            }
        } else {
            let mut old = agents.get("b-old").unwrap();
            old.status = cas::types::AgentStatus::Shutdown;
            agents.update(&old).unwrap();
        }
        // Cloud presence can lag a locally ended session (including a
        // missed shutdown). The stale address is still a valid mailbox.
        registry.lock().unwrap().get_mut("b-old").unwrap()["status"] = json!("stale");
        let peers = peers_of(&alpha.cas_dir, "a");
        let old_peer = resolve_peer_target(&peers, "peer-beta@machine-beta")
            .unwrap()
            .unwrap();
        let receipt =
            send_to_peer(&alpha.cas_dir, "a", old_peer, "mail while down", None, None).unwrap();
        assert_eq!(mailbox.lock().unwrap()[0]["recipient_agent_id"], "b-old");
        assert!(inbox(&beta.cas_dir).is_empty());
        register("b-new");
        let mut report = tick(&beta.cas_dir, "b-new");
        if fail_notice {
            assert_eq!((report.delivered, report.rejected), (0, 0), "{report:?}");
            assert!(!report.errors.is_empty());
            assert_eq!(
                mailbox.lock().unwrap()[0]["status"],
                "leased",
                "failed feedback must not terminally ACK original"
            );
            assert!(inbox(&beta.cas_dir).is_empty());
            // Simulate the claim lease expiring; the body remains in Cloud.
            mailbox.lock().unwrap()[0]["status"] = json!("queued");
            report = tick(&beta.cas_dir, "b-new");
        }
        if legacy {
            assert_eq!((report.delivered, report.rejected), (0, 1), "{report:?}");
            assert!(
                inbox(&beta.cas_dir).is_empty(),
                "unverified body is never admitted"
            );
            assert_eq!(mailbox.lock().unwrap()[0]["status"], "rejected");
            assert_eq!(tick(&alpha.cas_dir, "a").delivered, 1);
            let notices = inbox(&alpha.cas_dir);
            assert_eq!(notices.len(), 1);
            assert_eq!(
                parse_envelope(&notices[0].prompt)
                    .unwrap()
                    .in_reply_to
                    .as_deref(),
                Some(receipt.id.as_str())
            );
            assert!(notices[0].prompt.contains("b-new"));
            assert!(notices[0].prompt.to_ascii_lowercase().contains("resend"));
            // pin: a routing failure notice must not forward the unverified original body.
            assert!(!notices[0].prompt.contains("mail while down"));
            // A second successor must reuse the original message's feedback
            // key rather than manufacture another notice under its new ID.
            register("b-next");
            mailbox.lock().unwrap()[0]["status"] = json!("queued");
            let replay = cas::cloud::peer_mailbox::PeerMailboxRuntime::start(
                &beta.cas_dir,
                "factory-b-new",
            )
            .unwrap()
            .tick_blocking();
            assert_eq!(replay.rejected, 1);
            assert_eq!(
                mailbox.lock().unwrap().len(),
                2,
                "notice send is idempotent on redelivery"
            );
            assert_eq!(tick(&alpha.cas_dir, "a").claimed, 0);
            assert_eq!(inbox(&alpha.cas_dir).len(), 1);
            return;
        }
        assert_eq!(
            (report.claimed, report.delivered, report.rejected),
            (1, 1, 0),
            "unregister={unregister}: {report:?}"
        );
        let rows = inbox(&beta.cas_dir);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, "peer-beta");
        assert_eq!(rows[0].factory_session.as_deref(), Some("factory-b-new"));
        assert_eq!(parse_envelope(&rows[0].prompt).unwrap().id, receipt.id);
        // pin: restart recovery must preserve the original cross-machine body.
        assert!(rows[0].prompt.ends_with("mail while down"));
        assert_eq!(tick(&beta.cas_dir, "b-new").claimed, 0);
        assert_eq!(
            http_mailbox(&alpha.cas_dir)
                .unwrap()
                .status(&receipt.id)
                .unwrap()
                .status,
            "delivered"
        );
        // Model redelivery after an uncertain ACK. The durable Cloud ID
        // remains the queue idempotency key, including across restarts.
        mailbox.lock().unwrap()[0]["status"] = json!("queued");
        let replay = tick(&beta.cas_dir, "b-new");
        assert_eq!((replay.delivered, replay.duplicates), (0, 1), "{replay:?}");
        assert_eq!(inbox(&beta.cas_dir).len(), 1);
        let peers = peers_of(&alpha.cas_dir, "a");
        assert_eq!(
            resolve_peer_target(&peers, "peer-beta@machine-beta")
                .unwrap()
                .unwrap()
                .agent_id,
            "b-new"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ct2_p3_peer_mail_survives_restart() {
    restart_peer_mail(false, false, false).await;
}

#[tokio::test]
async fn cas_8063_peer_mail_survives_unregister_restart() {
    restart_peer_mail(true, false, false).await;
}

#[tokio::test]
async fn cas_8063_legacy_deleted_address_notifies_sender_to_resend_without_forwarding_body() {
    restart_peer_mail(true, true, false).await;
}

#[tokio::test]
async fn cas_8063_failed_legacy_feedback_keeps_original_retryable() {
    restart_peer_mail(true, true, true).await;
}

#[tokio::test]
async fn cas_8063_repair_claim_batch_failure_preserves_other_batches() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(|request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let first = body["recipient_agent_ids"][0].as_str().unwrap();
            if first == "r050" { return ResponseTemplate::new(503); }
            ResponseTemplate::new(200).set_body_json(json!({"messages":[{
                "id":first, "project_id":"github.com/acme/widgets", "recipient_agent_id":first,
                "sender_agent_id":"sender", "sender_name":"sender", "body":"body",
                "created_at":chrono::Utc::now().to_rfc3339()
            }],"denied":[]}))
        })
        .mount(&server).await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let mailbox = cas::cloud::peer_mailbox::HttpPeerMailbox::new(&endpoint, "test-token");
        let recipients: Vec<_> = (0..101).map(|i| format!("r{i:03}")).collect();
        let report = mailbox.claim_report(&["github.com/acme/widgets".into()], &recipients, "consumer")
            .expect("one failed claim must not discard successful batches");
        let ids: Vec<_> = report.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["r000", "r100"]);
        assert_eq!(report.errors.len(), 1, "partial failure remains visible");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cas_8063_repair_history_warning_keeps_mailbox_receiving() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, _) = fake_cloud_with_mailbox().await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let machine = TestMachine::new("machine-beta");
        seed_project(&machine, &endpoint, "github.com/acme/widgets");
        supervisor(&machine, "b");
        let events = cas::store::open_event_store(&machine.cas_dir).unwrap();
        // Mix typed and pre-metadata retirements: both must share the same
        // budget, including the legacy-name backlog seen in the incident.
        for i in 0..338 {
            let mut event = cas::types::Event::new(
                cas::types::EventType::AgentShutdown,
                cas::types::EventEntityType::Agent,
                format!("retired-{i}"),
                "Agent unregistered: sup-b",
            )
            .with_metadata(json!({"retired_agent": {
                "name":"sup-b", "role":"supervisor", "machine_id":"machine-beta",
                "factory_session":"factory-b",
                "registered_at":(chrono::Utc::now()-chrono::Duration::days(1)).to_rfc3339()
            }}));
            if i % 2 == 1 { event.metadata = None; }
            events.record(&event).unwrap();
        }
        let report = tick(&machine.cas_dir, "b");
        assert!(report.errors.is_empty(), "{report:?}");
        assert!(
            !report.warnings.is_empty(),
            "truncation must remain visible"
        );
        let text =
            cas::cloud::peer_mailbox::mailbox_status_section(&machine.cas_dir, Some("factory-b"));
        assert!(text.contains("Peer mailbox: receiving."), "{text}");
        assert!(text.contains("Warning:"), "{text}");
    })
    .await
    .unwrap();
    let requests = server.received_requests().await.unwrap();
    let recipients: Vec<String> = requests
        .iter()
        .filter(|r| r.url.path().ends_with("/claim"))
        .flat_map(|r| {
            serde_json::from_slice::<Value>(&r.body).unwrap()["recipient_agent_ids"]
                .as_array()
                .unwrap()
                .iter().map(|id| id.as_str().unwrap().to_string()).collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(recipients.len(), 101, "100 retired recipients plus current");
    assert!(recipients.iter().any(|id| id == "b"));
    assert!(recipients.iter().any(|id| id == "retired-337"), "newest retiree is included");
    assert!(!recipients.iter().any(|id| id == "retired-218"), "120th newest retiree is excluded");
}

#[tokio::test]
async fn cas_4fe2_partial_claim_survivors_are_admitted_and_acked_once() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _, cloud_mail) = fake_cloud_with_mailbox().await;
    Mock::given(method("POST")).and(path("/api/peer-messages/claim"))
        .and(wiremock::matchers::body_partial_json(json!({"recipient_agent_ids": (50..100).map(|i| format!("r{i:03}")).collect::<Vec<_>>()})))
        .respond_with(ResponseTemplate::new(503)).with_priority(1).mount(&server).await;
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let machine = TestMachine::new("machine-beta");
        seed_project(&machine, &endpoint, "github.com/acme/widgets");
        let agents = open_agent_store(&machine.cas_dir).unwrap();
        // Two current IDs plus99 retirements keeps this independent of the
        // cap-size negative control while still crossing three HTTP chunks.
        for i in 2..=100 {
            let mut old = Agent::new(format!("r{i:03}"), "sup-b".into());
            old.role = AgentRole::Supervisor;
            old.status = cas::types::AgentStatus::Shutdown;
            old.factory_session = Some("factory-b".into());
            old.machine_id = Some("machine-beta".into());
            agents.register(&old).unwrap();
        }
        let mut current = Agent::new("r000".into(), "sup-b".into());
        current.role = AgentRole::Supervisor;
        current.factory_session = Some("factory-b".into());
        current.machine_id = Some("machine-beta".into());
        agents.register(&current).unwrap();
        let mut direct = current.clone();
        direct.id = "r001".into();
        direct.name = "direct-first".into();
        agents.register(&direct).unwrap();
        for id in ["r001", "r050", "r100"] {
            cloud_mail.lock().unwrap().push(json!({
                "id":format!("mail-{id}"), "project_id":"github.com/acme/widgets",
                "recipient_agent_id":id, "sender_agent_id":"remote", "sender_name":"remote",
                "body":format!("body-{id}"), "created_at":chrono::Utc::now().to_rfc3339(),
                "status":"queued", "attempts":0
            }));
        }
        let runtime = cas::cloud::peer_mailbox::PeerMailboxRuntime::start(&machine.cas_dir, "factory-b").unwrap();
        let report = runtime.tick_blocking();
        assert_eq!((report.claimed, report.delivered), (2, 2), "{report:?}");
        assert!(!report.errors.is_empty(), "failed middle batch stays visible");
        let rows = inbox(&machine.cas_dir);
        let ids: Vec<_> = rows.iter().map(|r| parse_envelope(&r.prompt).unwrap().id).collect();
        assert_eq!(ids, ["mail-r001", "mail-r100"]);
        assert_eq!(rows.iter().map(|row| row.target.as_str()).collect::<Vec<_>>(), ["direct-first", "sup-b"]);
        for row in &rows {
            assert_eq!(row.factory_session.as_deref(), Some("factory-b"));
        }
        let mut mail = cloud_mail.lock().unwrap();
        assert_eq!(mail[0]["status"], "delivered");
        assert_eq!(mail[1]["status"], "queued", "failed chunk is neither claimed nor ACKed");
        assert_eq!(mail[2]["status"], "delivered");
        mail[0]["status"] = json!("queued");
        mail[2]["status"] = json!("queued");
        drop(mail);
        let replay = runtime.tick_blocking();
        assert_eq!((replay.delivered, replay.duplicates), (0, 2), "{replay:?}");
        assert_eq!(inbox(&machine.cas_dir).len(), 2);
        let mail = cloud_mail.lock().unwrap();
        assert_eq!(mail[0]["status"], "delivered");
        assert_eq!(mail[1]["status"], "queued");
        assert_eq!(mail[2]["status"], "delivered");
    }).await.unwrap();
}

/// GH #1319 (cas-c922): soundwave's supervisor restarts. Mail prowl sends to
/// the ended identity, as a reply to its message or by its old name, reaches
/// the successor's inbox instead of an unread mailbox.
#[tokio::test]
async fn gh1319_mail_for_an_ended_supervisor_reaches_its_successor() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let prowl = TestMachine::new("prowl");
    let soundwave = TestMachine::new("soundwave");
    seed_project(&prowl, &server.uri(), "github.com/acme/widgets");
    seed_project(&soundwave, &server.uri(), "github.com/acme/widgets");
    let (p, s) = (prowl.cas_dir.clone(), soundwave.cas_dir.clone());
    let (p2, s2) = (p.clone(), s.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&p2, "prowl", "a");
        supervisor_at(&s2, "soundwave", "old");
    })
    .await
    .unwrap();
    coordinate(
        &service_for(&s, "old"),
        json!({"action": "message", "target": "sup-a@prowl", "summary": "take cas-1?", "message": "can you take cas-1?", "kind": "ask"}),
    )
    .await
    .unwrap();
    let pp = p.clone();
    let asked = tokio::task::spawn_blocking(move || {
        tick(&pp, "a");
        inbox(&pp)
    })
    .await
    .unwrap();
    assert_eq!(asked.len(), 1);

    // The restart: the old session shuts down and a new supervisor takes it.
    registry.lock().unwrap().get_mut("old").unwrap()["status"] = json!("shutdown");
    let s3 = s.clone();
    tokio::task::spawn_blocking(move || supervisor_at(&s3, "soundwave", "new"))
        .await
        .unwrap();
    let service_a = service_for(&p, "a");
    for request in [
        json!({"action": "message", "target": "sup-old@soundwave", "summary": "taking it", "message": "yes, taking cas-1", "in_reply_to": asked[0].id}),
        json!({"action": "message", "target": "sup-old", "summary": "and cas-2", "message": "taking cas-2 as well"}),
    ] {
        let sent = coordinate(&service_a, request).await.unwrap();
        assert!(
            sent.contains("sup-old@soundwave ended")
                && sent.contains("delivered to its successor sup-new@soundwave"),
            "{sent}"
        );
    }
    let tasks = cas::store::open_task_store(&p).unwrap();
    let mut epic = cas::types::Task::new("cas-e1".into(), "shared epic".into());
    epic.task_type = cas::types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    tasks.add(&cas::types::Task::new("cas-c1".into(), "child".into())).unwrap();
    tasks
        .add_dependency(&cas::types::Dependency::new(
            "cas-c1".into(),
            "cas-e1".into(),
            cas::types::DependencyType::ParentChild,
        ))
        .unwrap();
    let offer: cas_mcp::types::CoordinationRequest = serde_json::from_value(
        json!({"action": "epic_split", "id": "cas-e1", "target": "sup-old", "theirs": "cas-c1"}),
    )
    .unwrap();
    let offered = service_a
        .factory(rmcp::handler::server::wrapper::Parameters(offer))
        .await
        .map(|result| format!("{:?}", result.content))
        .unwrap();
    assert!(offered.contains("delivered to its successor sup-new@soundwave"), "{offered}");
    assert!(
        mailbox.lock().unwrap()[1..]
            .iter()
            .all(|message| message["recipient_agent_id"] == "new"),
        "nothing was left in the ended supervisor's mailbox"
    );
    let ss = s.clone();
    let rows = tokio::task::spawn_blocking(move || {
        tick(&ss, "new");
        inbox(&ss)
    })
    .await
    .unwrap();
    for body in ["yes, taking cas-1", "taking cas-2 as well"] {
        assert!(
            rows.iter().any(|row| row.target == "sup-new" && row.prompt.ends_with(body)),
            "{body}: {rows:?}"
        );
    }
}

/// GH #1319: an ended supervisor with no successor on its machine is a typed
/// refusal naming why, never a send that reads as delivered.
#[tokio::test]
async fn gh1319_mail_nobody_can_read_is_refused_with_its_reason() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let prowl = TestMachine::new("prowl");
    let soundwave = TestMachine::new("soundwave");
    seed_project(&prowl, &server.uri(), "github.com/acme/widgets");
    seed_project(&soundwave, &server.uri(), "github.com/acme/widgets");
    let (p, s) = (prowl.cas_dir.clone(), soundwave.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&p, "prowl", "a");
        supervisor_at(&s, "soundwave", "old");
    })
    .await
    .unwrap();
    registry.lock().unwrap().get_mut("old").unwrap()["status"] = json!("shutdown");
    let error = coordinate(
        &service_for(&prowl.cas_dir, "a"),
        json!({"action": "message", "target": "sup-old", "summary": "hold staging", "message": "hold staging"}),
    )
    .await
    .unwrap_err();

    assert!(mailbox.lock().unwrap().is_empty());
}

/// cas-4edf: a project whose display name differs from its canonical id is
/// shown by that name in discovery and on its messages, while every send and
/// reply is still addressed by the canonical id. A project that sends no name
/// is shown by its id.
#[tokio::test]
async fn cas_4edf_display_name_is_shown_and_canonical_id_still_routes() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let cassy = TestMachine::new("soundwave");
    let widgets = TestMachine::new("prowl");
    seed_project(&cassy, &server.uri(), "cas-src");
    seed_project(&widgets, &server.uri(), "github.com/acme/widgets");
    std::fs::write(
        cassy.cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-src\"\ndisplay_name = \"Cassy\"\n",
    )
    .unwrap();
    let (c, w) = (cassy.cas_dir.clone(), widgets.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor(&cassy, "c");
        supervisor(&widgets, "w");
        for row in registry.lock().unwrap().values_mut() {
            row["user_id"] = json!("fixture-owner");
        }
        let user_peers = || match cas::cloud::peers::discover_user_peers(&w, Some("w")).unwrap() {
            cas::cloud::peers::UserPeerDiscovery::Found { peers, .. } => peers,
            other => panic!("expected peers, got {other:?}"),
        };

        let directory = cas::cloud::peers::render_user_peers(&user_peers(), false);
        assert!(directory.contains("sup-c Cassy on soundwave"), "{directory}");
        assert!(directory.contains("target=supervisor:cas-src"), "{directory}");
        let own = cas::cloud::peers::peers_section(&c, Some("c"));
        assert!(own.contains("Peers (Cassy, via Cassy Cloud):"), "{own}");

        // The canonical name still addresses it; the nameless sender shows as its id.
        let peers = user_peers();
        let to = cas::cloud::peer_mailbox::resolve_user_peer_target(&peers, "supervisor:cas-src")
            .unwrap()
            .expect("the canonical name routes");
        cas::cloud::peer_mailbox::send_to_user_peer(
            &w, "w", "fixture-owner", to, "can we reuse it?", Some("reuse?"),
        )
            .unwrap();
        assert_eq!(tick(&c, "c").delivered, 1);
        let ask = inbox(&c).remove(0);
        assert_eq!(parse_envelope(&ask.prompt).unwrap().project_name, None);
        assert!(ask.prompt.contains("(github.com/acme/widgets), via Cassy Cloud"), "{}", ask.prompt);

        let reply = |root: &Path, row: i64, id: &str, body: &str| {
            let queue = open_prompt_queue_store(root).unwrap();
            let name = format!("sup-{id}");
            reply_to_peer_row(root, queue.as_ref(), row, id, &name, body, Some(body), None)
                .unwrap()
                .expect("row is a peer message")
        };
        reply(&c, ask.id, "c", "yes, take it");
        assert_eq!(tick(&w, "w").delivered, 1);
        let answer = inbox(&w).remove(0);
        println!("{directory}\n{own}\n{}", answer.prompt);
        let envelope = parse_envelope(&answer.prompt).unwrap();
        assert_eq!(envelope.project_name.as_deref(), Some("Cassy"));
        assert_eq!(envelope.repo, "cas-src", "replies keep the canonical id");
        assert!(answer.prompt.contains("(Cassy), via Cassy Cloud"), "{}", answer.prompt);
        assert_eq!(answer.summary.as_deref(), Some("peer sup-c@soundwave: yes, take it"));

        // A preview that fills the Cloud limit gives way to the name and the
        // send reference; one the daemon sends without the outbox is named too.
        let to_w = match cas::cloud::peers::discover_user_peers(&c, Some("c")).unwrap() {
            cas::cloud::peers::UserPeerDiscovery::Found { peers, .. } => peers,
            other => panic!("expected peers, got {other:?}"),
        };
        for length in [389, 414, 500] {
            cas::cloud::peer_mailbox::send_to_user_peer(
                &c, "c", "fixture-owner", &to_w[0], "long preview", Some(&"x".repeat(length)),
            )
            .unwrap();
            assert_eq!(tick(&w, "w").delivered, 1, "{length}");
            let row = inbox(&w).pop().unwrap();
            let envelope = parse_envelope(&row.prompt).unwrap();
            assert_eq!(envelope.project_name.as_deref(), Some("Cassy"), "{length}");
            assert_eq!(row.prompt.contains("outbox_ref="), length <= 414, "{length}");
        }
        cas::cloud::peer_mailbox::transcript::request(
            &w, "w", "sup-c@soundwave", "current", "anything", 0,
        )
        .unwrap();
        tick(&c, "c");
        assert_eq!(tick(&w, "w").delivered, 1, "the daemon answered directly");
        let direct = inbox(&w).pop().unwrap();
        println!("{}", direct.prompt);
        assert!(direct.prompt.contains("Peer transcript"), "{}", direct.prompt);
        assert_eq!(parse_envelope(&direct.prompt).unwrap().project_name.as_deref(), Some("Cassy"));

        assert_eq!(reply(&w, answer.id, "w", "thanks").to, "sup-c@soundwave");
        assert_eq!(tick(&c, "c").delivered, 1, "the reply reached the same project");
    })
    .await
    .unwrap();
    let mailbox = mailbox.lock().unwrap();
    assert_eq!(mailbox.last().unwrap()["recipient_agent_id"], "c");
    for message in mailbox.iter() {
        assert!(message["summary"].as_str().unwrap().encode_utf16().count() <= 500, "{message}");
    }
}

/// The account-wide path must preserve the same successor receipt across
/// project boundaries, and admit the message to that successor's real inbox.
#[tokio::test]
async fn cas_56c4_cross_project_ended_supervisor_reaches_successor() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let sender = TestMachine::new("prowl");
    let receiver = TestMachine::new("soundwave");
    seed_project(&sender, &server.uri(), "github.com/acme/gabber");
    seed_project(&receiver, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (sender.cas_dir.clone(), receiver.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a, "prowl", "a");
        supervisor_at(&b, "soundwave", "old");
        supervisor_at(&b, "soundwave", "new");
    }).await.unwrap();
    for row in registry.lock().unwrap().values_mut() {
        row["user_id"] = json!("fixture-owner");
    }
    registry.lock().unwrap().get_mut("old").unwrap()["status"] = json!("shutdown");
    let service = service_for(&sender.cas_dir, "a");
    for target in ["sup-old@soundwave", "supervisor:widgets"] {
        let sent = coordinate(&service, json!({"action":"message", "target":target,
            "summary":"cross-project ask", "message":target})).await.unwrap();
        if target == "sup-old@soundwave" {
            assert!(sent.contains("sup-old@soundwave ended")
                && sent.contains("delivered to its successor sup-new@soundwave"), "{sent}");
        }
    }
    let messages = mailbox.lock().unwrap().clone();
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|m| m["recipient_agent_id"] == "new" && m["scope"] == "user"));
    let b = receiver.cas_dir.clone();
    let rows = tokio::task::spawn_blocking(move || { tick(&b, "new"); inbox(&b) }).await.unwrap();
    assert_eq!(rows.len(), 2);
    for target in ["sup-old@soundwave", "supervisor:widgets"] {
        assert!(rows.iter().any(|row| row.target == "sup-new" && row.prompt.ends_with(target)), "{rows:?}");
    }
}

/// A project selector also identifies its ended session when no supervisor
/// is live; the sender must learn why nothing was sent.
#[tokio::test]
async fn cas_56c4_cross_project_without_successor_names_ended_session_and_project() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let sender = TestMachine::new("prowl");
    let receiver = TestMachine::new("soundwave");
    seed_project(&sender, &server.uri(), "github.com/acme/gabber");
    seed_project(&receiver, &server.uri(), "github.com/acme/widgets");
    let (a, b) = (sender.cas_dir.clone(), receiver.cas_dir.clone());
    tokio::task::spawn_blocking(move || {
        supervisor_at(&a, "prowl", "a");
        supervisor_at(&b, "soundwave", "old");
    }).await.unwrap();
    for row in registry.lock().unwrap().values_mut() {
        row["user_id"] = json!("fixture-owner");
    }
    registry.lock().unwrap().get_mut("old").unwrap()["status"] = json!("shutdown");
    let service = service_for(&sender.cas_dir, "a");
    for target in ["sup-old@soundwave", "supervisor:widgets"] {
        let error = coordinate(&service, json!({"action":"message", "target":target,
            "summary":"cross-project ask", "message":"hold staging"})).await.unwrap_err();
    }
    assert!(mailbox.lock().unwrap().is_empty());
    assert!(inbox(&sender.cas_dir).is_empty());
}

/// GH #1319: a supervisor whose Claude login expired heartbeats like a live
/// one. Its own transcript is published as the reason, and a peer's send to
/// it is refused instead of reported delivered.
#[tokio::test]
async fn gh1319_a_logged_out_supervisor_is_refused_not_delivered() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, _registry, mailbox) = fake_cloud_with_mailbox().await;
    let prowl = TestMachine::new("prowl");
    let soundwave = TestMachine::new("soundwave");
    seed_project(&prowl, &server.uri(), "github.com/acme/widgets");
    seed_project(&soundwave, &server.uri(), "github.com/acme/widgets");
    let (p, s) = (prowl.cas_dir.clone(), soundwave.cas_dir.clone());
    let home = env.home().to_path_buf();
    tokio::task::spawn_blocking(move || {
        supervisor_at(&s, "soundwave", "a");
        // patient-badger-31's real record: every turn it was given ended so.
        let clone = p.parent().unwrap().to_string_lossy().into_owned();
        let slug = cas::factory_context_reset::claude_project_slug(&clone);
        let dir = home.join(".claude/projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("session-b.jsonl"),
            r#"{"type":"assistant","timestamp":"2026-10-20T16:42:04.720Z","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"Login expired · Please run /login"}]},"error":"authentication_failed","isApiErrorMessage":true}
"#,
        )
        .unwrap();
        let mut b = Agent::new("b".to_string(), "sup-b".to_string());
        b.role = AgentRole::Supervisor;
        b.machine_id = Some("prowl".to_string());
        b.factory_session = Some("factory-b".to_string());
        b.cc_session_id = Some("session-b".to_string());
        b.metadata.insert("clone_path".to_string(), clone);
        // Presence publishes a supervisor only while its recorded process runs.
        b.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut b, std::process::id());
        open_agent_store(&p).unwrap().register(&b).unwrap();
        let coordinator = cas::cloud::CloudCoordinator::new(
            cas::cloud::CloudConfig::load_from_cas_dir(&p).unwrap(),
        )
        .unwrap()
        .with_canonical_id(cas::cloud::resolve_canonical_id(&p));
        cas::cloud::presence::register_now(&coordinator, &p, &b, chrono::Utc::now());
    })
    .await
    .unwrap();
    let error = coordinate(
        &service_for(&soundwave.cas_dir, "a"),
        json!({"action": "message", "target": "sup-b", "summary": "take cas-1?", "message": "can you take cas-1?"}),
    )
    .await
    .unwrap_err();

    assert!(mailbox.lock().unwrap().is_empty());
}

/// The incident: two workers on different machines exchange a contract under
/// one epic without a supervisor relay. Cloud identity/claims stay authoritative.
#[tokio::test]
async fn same_epic_workers_exchange_contracts_with_quiet_supervisor_copies_cas_cc770() {
    use cas::cloud::{CloudConfig, CloudCoordinator};
    use cas::types::{Dependency, DependencyType, Task, TaskType};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (server, registry, mailbox) = fake_cloud_with_mailbox().await;
    let alpha = TestMachine::new("machine-alpha");
    let beta = TestMachine::new("machine-beta");
    for machine in [&alpha, &beta] {
        seed_project(machine, &server.uri(), "github.com/acme/widgets");
        let tasks = cas::store::open_task_store(&machine.cas_dir).unwrap();
        let mut epic = Task::new("cas-shared".into(), "Shared epic".into());
        epic.task_type = TaskType::Epic;
        tasks.add(&epic).unwrap();
        for id in ["cas-contract-a", "cas-contract-b"] {
            tasks.add(&Task::new(id.into(), "Contract work".into())).unwrap();
            tasks.add_dependency(&Dependency::new(id.into(), epic.id.clone(), DependencyType::ParentChild)).unwrap();
        }
    }
    let (a, b) = (alpha.cas_dir.clone(), beta.cas_dir.clone());
    let (aa, bb) = (a.clone(), b.clone());
    tokio::task::spawn_blocking(move || {
        for (root, machine, id, worker_id) in [(&aa, "machine-alpha", "a", "wa"), (&bb, "machine-beta", "b", "wb")] {
            supervisor_at(root, machine, id);
            let mut worker = Agent::new(worker_id.into(), format!("worker-{id}"));
            worker.role = AgentRole::Worker;
            worker.machine_id = Some(machine.into());
            worker.factory_session = Some(format!("factory-{id}"));
            open_agent_store(root).unwrap().register(&worker).unwrap();
            CloudCoordinator::new(CloudConfig::load_from_cas_dir(root).unwrap()).unwrap()
                .with_canonical_id(Some("github.com/acme/widgets".into()))
                .register_with_focus(&worker, None).unwrap();
        }
    }).await.unwrap();
    for agent in registry.lock().unwrap().values_mut() {
        agent["user_id"] = json!("own-account");
    }
    let locks = Arc::new(Mutex::new(json!([
        {"id":"la", "task_id":cas::cloud::peer_claims::claim_key("github.com/acme/widgets", "cas-contract-a"), "agent_id":"wa", "status":"active", "renewed_at":chrono::Utc::now().to_rfc3339(), "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(), "renewal_count":0},
        {"id":"lb", "task_id":cas::cloud::peer_claims::claim_key("github.com/acme/widgets", "cas-contract-b"), "agent_id":"wb", "status":"active", "renewed_at":chrono::Utc::now().to_rfc3339(), "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(), "renewal_count":0}
    ])));
    let lock_response = locks.clone();
    Mock::given(method("GET")).and(path("/api/agents/locks"))
        .respond_with(move |_: &Request| ResponseTemplate::new(200).set_body_json(json!({"status":"success", "locks":lock_response.lock().unwrap().clone()})))
        .mount(&server).await;
    let sender = service_for(&a, "wa");
    let receiver = service_for(&b, "wb");
    coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"contract", "message":"notice API uses stable train IDs"})).await.unwrap();
    let bb = b.clone();
    let report = tokio::task::spawn_blocking(move || tick(&bb, "b")).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let worker_rows: Vec<_> = inbox(&b).into_iter().filter(|r| r.target == "worker-b").collect();
    assert_eq!(worker_rows.len(), 1, "{report:?}");
    // pin: peer delivery preserves the caller-authored payload verbatim.
    assert!(worker_rows[0].prompt.ends_with("notice API uses stable train IDs"));
    assert_eq!(parse_envelope(&worker_rows[0].prompt).unwrap().sender_agent_id, "wa");
    let aa = a.clone();
    tokio::task::spawn_blocking(move || tick(&aa, "a")).await.unwrap();
    for (root, target) in [(&a, "sup-a"), (&b, "sup-b")] {
        let copies: Vec<_> = inbox(root).into_iter().filter(|r| r.target == target).collect();
        assert_eq!(copies.len(), 1, "one copy for {target}: {copies:?}");
        // pin: supervisor copies preserve the caller-authored peer payload.
        assert!(copies[0].prompt.contains("notice API uses stable train IDs"));
        let envelope = parse_envelope(&copies[0].prompt).unwrap();
        assert!(!envelope.wakes_idle(), "supervisor copy must be inbox-only");
    }
    coordinate(&receiver, json!({"action":"message", "target":"worker-a@machine-alpha", "summary":"agreed", "message":"contract agreed", "kind":"answer", "in_reply_to":worker_rows[0].id})).await.unwrap();
    let aa = a.clone();
    let report = tokio::task::spawn_blocking(move || tick(&aa, "a")).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    // pin: peer reply transport preserves the caller-authored payload.
    assert!(inbox(&a).iter().any(|r| r.target == "worker-a" && r.prompt.ends_with("contract agreed")));
    // Re-deliver the same cloud message: worker and both supervisor copies stay once.
    for row in mailbox.lock().unwrap().iter_mut() { row["status"] = json!("queued"); }
    let bb = b.clone();
    let report = tokio::task::spawn_blocking(move || tick(&bb, "b")).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(inbox(&b).iter().filter(|r| r.target == "worker-b").count(), 1);
    // pin: count copies of this caller-authored payload, not unrelated replies.
    assert_eq!(inbox(&b).iter().filter(|r| r.target == "sup-b" && r.prompt.contains("notice API uses stable train IDs")).count(), 1);
    // The last case is over the cap: a peer machine cannot open a local attachment.
    for flags in [json!({"urgent":true}), json!({"blocker":true}), json!({"merge_request":true}), json!({"kind":"status"}), json!({"kind":"secret"}), json!({"message":"x".repeat(1201)})] {
        let before = mailbox.lock().unwrap().len();
        let mut request = json!({"action":"message", "target":"worker-b@machine-beta", "summary":"forbidden", "message":"cannot escalate a peer"});
        request.as_object_mut().unwrap().extend(flags.as_object().unwrap().clone());
        assert!(coordinate(&sender, request).await.is_err());
        assert_eq!(mailbox.lock().unwrap().len(), before);
    }
    // Authority pairs: neither endpoint may change account, role, repo,
    // heartbeat or active epic claim and retain the cross-machine channel.
    for id in ["wa", "wb"] {
        for (field, value) in [
            ("/user_id", json!("foreign-account")),
            ("/metadata/role", json!("primary")),
            ("/metadata/canonical_id", json!("github.com/acme/elsewhere")),
            ("/last_heartbeat", json!((chrono::Utc::now()-chrono::Duration::hours(1)).to_rfc3339()))
        ] {
            let old = registry.lock().unwrap()[id].pointer(field).unwrap().clone();
            *registry.lock().unwrap().get_mut(id).unwrap().pointer_mut(field).unwrap() = value;
            let before = mailbox.lock().unwrap().len();
            assert!(coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"refused", "message":"out of scope"})).await.is_err(), "{id} {field}");
            assert_eq!(mailbox.lock().unwrap().len(), before, "{id} {field}");
            *registry.lock().unwrap().get_mut(id).unwrap().pointer_mut(field).unwrap() = old;
        }
    }
    for index in [0, 1] {
        for (field, value) in [
            ("task_id", json!("cas-no-shared-epic")),
            ("task_id", json!(cas::cloud::peer_claims::claim_key("github.com/acme/elsewhere", "cas-contract-a"))),
            ("status", json!("released")), ("status", json!("unknown")),
            ("expires_at", json!((chrono::Utc::now()-chrono::Duration::seconds(1)).to_rfc3339()))
        ] {
            let old = locks.lock().unwrap()[index][field].clone();
            locks.lock().unwrap()[index][field] = value;
            let before = mailbox.lock().unwrap().len();
            assert!(coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"refused claim", "message":"out of scope"})).await.is_err(), "claim {index} {field}");
            assert_eq!(mailbox.lock().unwrap().len(), before);
            locks.lock().unwrap()[index][field] = old;
        }
    }
    // Claim expires after send, before receive: the daemon must revalidate.
    coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"expires", "message":"must not arrive"})).await.unwrap();
    locks.lock().unwrap()[0]["expires_at"] = json!((chrono::Utc::now()-chrono::Duration::seconds(1)).to_rfc3339());
    let bb = b.clone();
    tokio::task::spawn_blocking(move || tick(&bb, "b")).await.unwrap();
    // pin: this exact queued payload must never arrive after the claim expires.
    assert!(!inbox(&b).iter().any(|r| r.prompt.contains("must not arrive")));
    assert!(coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"expired", "message":"no claim"})).await.is_err());
    locks.lock().unwrap()[0]["expires_at"] = json!((chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339());
    coordinate(&sender, json!({"action":"message", "target":"worker-b@machine-beta", "summary":"quiet", "message":"contract FYI", "wake":false})).await.unwrap();
    let bb = b.clone();
    tokio::task::spawn_blocking(move || tick(&bb, "b")).await.unwrap();
    let quiet = inbox(&b).into_iter().filter(|row| row.target == "worker-b").last().unwrap();
    let intent = parse_envelope(&quiet.prompt).unwrap();
    assert!(!intent.wakes_idle(), "explicit wake=false must survive worker sanitizing");
}

/// cas-6383: a supervisor re-registering under a new agent ID in the same
/// verified factory session supersedes its prior Cloud presence row so
/// discovery shows one active peer and `name@machine` (including a reply to
/// the prior ID under `same_repo_scope = own`) routes to the same successor,
/// while distinct live owners on the same machine remain ambiguous.
#[tokio::test]
async fn cas_6383_reregistered_supervisor_routes_name_at_machine_and_reply_while_twins_stay_ambiguous() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cloud = FakeCloud::start();
    let prowl = TestMachine::new("prowl");
    let soundwave = TestMachine::new("soundwave");
    let seed_machine = |machine: &TestMachine, extra: &str| {
        cloud.config().save_to_cas_dir(&machine.cas_dir).unwrap();
        std::fs::write(
            machine.cas_dir.join("config.toml"),
            format!(
                "[project]\ncanonical_id = \"github.com/acme/widgets\"\n\n[cloud]\nmachine_label = \"{}\"\n{extra}",
                machine.name
            ),
        )
        .unwrap();
    };
    seed_machine(&prowl, "\n[peers]\nsame_repo_scope = \"own\"\n");
    seed_machine(&soundwave, "");

    let register_local_and_cloud = |cas_dir: &Path,
                                    id: &str,
                                    name: &str,
                                    machine_id: &str,
                                    session: &str| {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = AgentRole::Supervisor;
        agent.machine_id = Some(machine_id.to_string());
        agent.factory_session = Some(session.to_string());
        agent.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
        open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
        let stored = open_agent_store(cas_dir).unwrap().get(id).unwrap();
        let coordinator = cas::cloud::presence::project_coordinator(cas_dir).unwrap();
        let rec = cas::cloud::presence::register_now(&coordinator, cas_dir, &stored, chrono::Utc::now());
        assert_eq!(rec.state, cas::cloud::presence::PresenceState::Registered, "{rec:?}");
    };

    let (p, s) = (prowl.cas_dir.clone(), soundwave.cas_dir.clone());
    let old_id = "codex-warm-cardinal-96-4a0909b1";
    let new_id = "codex-warm-cardinal-96-5c3194b0";
    let session = "tender-swan-30";

    let (p0, s0) = (p.clone(), s.clone());
    tokio::task::spawn_blocking(move || {
        register_local_and_cloud(&p0, "sup-prowl-id", "sup-prowl", "machine-prowl", "factory-prowl");
        register_local_and_cloud(&s0, old_id, "warm-cardinal-96", "machine-soundwave", session);
    })
    .await
    .unwrap();

    // Old supervisor messages prowl so prowl has a real peer row to reply to.
    coordinate(
        &service_for(&s, old_id),
        json!({
            "action": "message",
            "target": "sup-prowl@prowl",
            "summary": "status check",
            "message": "ready for cas-b391?",
            "kind": "ask"
        }),
    )
    .await
    .unwrap();
    let p1 = p.clone();
    let asked = tokio::task::spawn_blocking(move || {
        let report = cas::cloud::peer_mailbox::PeerMailboxRuntime::start(&p1, "factory-prowl")
            .unwrap()
            .tick_blocking();
        assert_eq!(report.delivered, 1, "{report:?}");
        inbox(&p1)
    })
    .await
    .unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(parse_envelope(&asked[0].prompt).unwrap().sender_agent_id, old_id);

    // Phase 1: inject 503 on `/shutdown` so Cloud STILL holds BOTH `old_id` and
    // `new_id` as `status: "active"` (reproducing the incident window).
    cloud.inject_failure("POST", &format!("/api/agents/{old_id}/shutdown"), 503, 1);
    let s1 = s.clone();
    tokio::task::spawn_blocking(move || {
        register_local_and_cloud(&s1, new_id, "warm-cardinal-96", "machine-soundwave", session);
    })
    .await
    .unwrap();
    {
        let state = cloud.state.lock().unwrap();
        assert_eq!(state.agents[old_id].get("_shutdown"), None, "old row is still active in Cloud during 503");
        assert!(
            state.agents[new_id]["metadata"][cas::cloud::peers::META_SUPERSEDES]
                .as_str()
                .unwrap_or_default()
                .contains(old_id),
            "new registration must publish proven predecessor ID"
        );
    }

    // Discovery on prowl shows exactly ONE active peer (the successor).
    let p2 = p.clone();
    let active_ids = tokio::task::spawn_blocking(move || {
        match cas::cloud::peers::discover_peers(&p2, Some("sup-prowl-id")).unwrap() {
            cas::cloud::peers::PeerDiscovery::Found { peers, .. } => {
                peers.into_iter().map(|peer| peer.agent_id).collect::<Vec<_>>()
            }
            other => panic!("expected peers, got {other:?}"),
        }
    })
    .await
    .unwrap();
    assert_eq!(active_ids, vec![new_id.to_string()]);

    let service_p = service_for(&p, "sup-prowl-id");
    // Direct `name@machine` send routes cleanly to the successor (not ambiguous).
    let direct = coordinate(
        &service_p,
        json!({
            "action": "message",
            "target": "warm-cardinal-96@soundwave",
            "summary": "direct ping",
            "message": "routing to successor during 503"
        }),
    )
    .await
    .unwrap();
    assert!(direct.contains("warm-cardinal-96@soundwave"), "{direct}");

    // Reply (`in_reply_to`) under `peers.same_repo_scope = own` routes to the SAME successor.
    coordinate(
        &service_p,
        json!({
            "action": "message",
            "target": "warm-cardinal-96@soundwave",
            "summary": "reply to old id",
            "message": "reply reaches successor",
            "in_reply_to": asked[0].id
        }),
    )
    .await
    .unwrap();
    assert_eq!(cloud.messages_to(old_id).len(), 0, "no message sent to superseded ID");
    assert_eq!(cloud.messages_to(new_id).len(), 2, "both direct and reply routed to successor");

    // Phase 2: shutdown retry drains and marks `old_id` shut down in Cloud;
    // successor claims both delivered messages into soundwave's inbox.
    let s2 = s.clone();
    let delivered = tokio::task::spawn_blocking(move || {
        let coordinator = cas::cloud::presence::project_coordinator(&s2).unwrap();
        cas::cloud::shutdown::drain(&s2, &coordinator, chrono::Utc::now() + chrono::Duration::seconds(60)).unwrap();
        let report = cas::cloud::peer_mailbox::PeerMailboxRuntime::start(&s2, session)
            .unwrap()
            .tick_blocking();
        assert_eq!(report.delivered, 2, "{report:?}");
        inbox(&s2)
    })
    .await
    .unwrap();
    assert_eq!(
        cloud.state.lock().unwrap().agents[old_id]["_shutdown"],
        json!(true),
        "prior Cloud row must be shut down once drain retries"
    );
    for body in ["routing to successor during 503", "reply reaches successor"] {
        assert!(
            delivered.iter().any(|row| row.target == "warm-cardinal-96" && row.prompt.ends_with(body)),
            "missing '{body}' in {delivered:?}"
        );
    }

    // Phase 3: distinct live owner (different verified factory session, no
    // proven supersession) on the same machine MUST remain ambiguous for
    // `name@machine`, while exact agent IDs still route cleanly.
    let twin = TestMachine::new("soundwave-twin");
    seed_machine(&twin, "");
    let twin_dir = twin.cas_dir.clone();
    let twin_id = "codex-warm-cardinal-96-distinct-owner";
    tokio::task::spawn_blocking(move || {
        // Register with same hostname "soundwave" and same name, distinct session.
        let mut agent = Agent::new(twin_id.to_string(), "warm-cardinal-96".to_string());
        agent.role = AgentRole::Supervisor;
        agent.machine_id = Some("machine-soundwave".to_string());
        agent.factory_session = Some("other-session-99".to_string());
        agent.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
        open_agent_store(&twin_dir).unwrap().register(&agent).unwrap();
        let stored = open_agent_store(&twin_dir).unwrap().get(twin_id).unwrap();
        let coordinator = cas::cloud::presence::project_coordinator(&twin_dir).unwrap();
        let rec = cas::cloud::presence::register_now(&coordinator, &twin_dir, &stored, chrono::Utc::now());
        assert_eq!(rec.state, cas::cloud::presence::PresenceState::Registered, "{rec:?}");
    })
    .await
    .unwrap();
    // Override hostname metadata to "soundwave" so both distinct live owners share `warm-cardinal-96@soundwave`.
    cloud.state.lock().unwrap().agents.get_mut(twin_id).unwrap()["metadata"][cas::cloud::peers::META_HOSTNAME] =
        json!("soundwave");

    let ambiguous = coordinate(
        &service_p,
        json!({
            "action": "message",
            "target": "warm-cardinal-96@soundwave",
            "summary": "should refuse",
            "message": "must stay ambiguous"
        }),
    )
    .await
    .unwrap_err();
    assert!(
        ambiguous.contains(new_id) && ambiguous.contains(twin_id),
        "distinct live owners must remain ambiguous: {ambiguous}"
    );
    // Exact agent ID addressing still succeeds for either live owner.
    coordinate(
        &service_p,
        json!({
            "action": "message",
            "target": twin_id,
            "summary": "exact id",
            "message": "exact agent id still works"
        }),
    )
    .await
    .unwrap();
    assert_eq!(cloud.messages_to(twin_id).len(), 1);
}
