//! Daemon peer mailbox through the real HTTP client and application hooks.

use crate::cloud::peer_mailbox::*;
use cas_types::{Agent, AgentRole, AgentStatus};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const REPO: &str = "github.com/acme/widgets";
const SESSION: &str = "factory-mailbox";
const CLAIM: &str = "/api/peer-messages/claim";
const ACK: &str = "/api/peer-messages/ack";

fn mailbox_fixture(home: &Path, server: &MockServer) -> std::path::PathBuf {
    let root = crate::store::init_cas_dir(home).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    register(&root, "supervisor");
    root
}

fn register(root: &Path, id: &str) -> Agent {
    let mut agent = Agent::new_with_role(id.into(), id.into(), AgentRole::Supervisor);
    agent.pid = Some(std::process::id());
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
    agent.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(root)
        .unwrap()
        .register(&agent)
        .unwrap();
    agent
}

async fn completed(poller: &mut PeerMailboxPoller, now: impl Fn() -> Instant) -> DeliveryReport {
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    loop {
        tick.tick().await;
        if let Some(report) = poller.poll(now()) {
            return report;
        }
    }
}

#[tokio::test]
async fn cas_4ac8_mailbox_poller_honors_retry_after_outside_http_budget() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CLAIM))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "600"))
        .expect(1)
        .mount(&server)
        .await;
    let root = mailbox_fixture(env.home(), &server);
    let mut poller = PeerMailboxPoller::new(&root, SESSION);
    let report = tokio::time::timeout(Duration::from_secs(5), completed(&mut poller, Instant::now))
        .await
        .unwrap();
    assert!(
        report
            .errors
            .iter()
            .any(|cause| cause.contains("rate limited"))
    );
    let early = Instant::now() + Duration::from_secs(30);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), completed(&mut poller, || early))
            .await
            .is_err(),
        "retried before Retry-After"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cas_62de_waiting_mailbox_admits_and_acks_live_recipient_while_maintenance_runs() {
    use std::sync::{Arc, Mutex, mpsc};
    use tokio::sync::Notify;

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let root = mailbox_fixture(env.home(), &server);
    let mut departed = register(&root, "departed");
    let agents = crate::store::open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    // The fixture receives the HTTP request before the test supplies any mail.
    let claimed = Arc::new(Notify::new());
    let claimed_on_server = Arc::clone(&claimed);
    let (enqueue, incoming) = mpsc::channel::<Value>();
    let incoming = Mutex::new(incoming);
    Mock::given(method("POST"))
        .and(path(CLAIM))
        .respond_with(move |request: &Request| {
            let request = request.body_json::<Value>().unwrap();
            assert_eq!(request["wait_ms"], 25_000);
            assert_eq!(
                request["recipient_agent_ids"],
                json!(["departed", "supervisor"])
            );
            claimed_on_server.notify_one();
            let messages = incoming
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(8))
                .unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "messages": messages, "denied": [], "wait_supported": true
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(ACK))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{"id": "pm-current", "status": 200}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let outbound = enqueue_notice(
        &root,
        PeerSend {
            project_id: REPO.into(),
            sender_agent_id: "supervisor".into(),
            recipient_agent_id: "remote".into(),
            body: "expired fixture notice".into(),
            summary: None,
            in_reply_to: None,
            dedupe_key: "mailbox-fixture-expiry".into(),
            scope: PeerScope::Project,
            recipient_project_id: None,
        },
        "remote",
    )
    .unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    db.execute(
        "UPDATE peer_message_outbox SET created_at=0,next_attempt_at=0 WHERE id=?1",
        [outbound],
    )
    .unwrap();

    let mut poller = PeerMailboxPoller::new(&root, SESSION);
    assert!(poller.poll(Instant::now()).is_none());
    tokio::time::timeout(Duration::from_secs(5), claimed.notified())
        .await
        .unwrap();
    departed.status = AgentStatus::Shutdown;
    agents.update(&departed).unwrap();
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tick.tick().await;
            let state: String = db
                .query_row(
                    "SELECT state FROM peer_message_outbox WHERE id=?1",
                    [outbound],
                    |row| row.get(0),
                )
                .unwrap();
            if state == "abandoned" {
                break;
            }
            assert!(poller.poll(Instant::now()).is_none());
        }
    })
    .await
    .expect("outbox maintenance stalled behind the inbound claim");

    let message = |id, recipient| {
        json!({
            "id": id, "project_id": REPO, "recipient_agent_id": recipient,
            "sender_agent_id": "remote", "sender_name": "remote",
            "sender_label": "visible-host", "body": "arrived during the wait",
            "created_at": chrono::Utc::now().to_rfc3339(),
        })
    };
    let arrived = Instant::now();
    enqueue
        .send(json!([
            message("pm-current", "supervisor"),
            message("pm-stale", "departed")
        ]))
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(2), completed(&mut poller, Instant::now))
        .await
        .expect("admission and ACK missed the next ordinary refresh");
    let elapsed = arrived.elapsed();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(
        (report.claimed, report.delivered, report.rejected),
        (2, 1, 0)
    );
    let [id] = report.admitted.as_slice() else {
        panic!("{report:?}")
    };
    let row = queue.queued_prompt(*id).unwrap().unwrap();
    assert_eq!(row.target, "supervisor");
    assert!(row.prompt.contains("arrived during the wait"));
    assert!(row.summary.unwrap().contains("@visible-host"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests.len(),
        2,
        "one claim and ACK, zero label directory requests"
    );
    let claim = requests[0].body_json::<Value>().unwrap();
    let ack = requests[1].body_json::<Value>().unwrap();
    assert_eq!(ack["consumer_id"], claim["consumer_id"]);
    assert_eq!(
        ack["acks"],
        json!([{"id":"pm-current","outcome":"delivered"}])
    );
    println!(
        "supported fixture enqueue-to-ACK: {} ms; claims: 1; ACKs: 1; label GETs: 0",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn cas_62de_mailbox_idle_cadence_handles_legacy_and_early_empty_responses() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (case, capability, elapsed_seconds, restart_seconds) in [
        ("legacy", None, 1, 16),
        ("fallback", Some(false), 1, 16),
        ("early supported empty", Some(true), 1, 15),
        ("full supported wait", Some(true), 25, 25),
    ] {
        let server = MockServer::start().await;
        let project = tempfile::tempdir_in(env.home()).unwrap();
        let root = mailbox_fixture(project.path(), &server);
        let mut response = json!({"messages":[]});
        if let Some(capability) = capability {
            response["wait_supported"] = json!(capability);
        }
        Mock::given(method("POST"))
            .and(path(CLAIM))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(2)
            .mount(&server)
            .await;

        let mut poller = PeerMailboxPoller::new(&root, SESSION);
        let started = Instant::now();
        assert!(poller.poll(started).is_none());
        let finished = started + Duration::from_secs(elapsed_seconds);
        let first =
            tokio::time::timeout(Duration::from_secs(5), completed(&mut poller, || finished))
                .await
                .unwrap();
        assert!(first.errors.is_empty(), "{case}: {first:?}");
        let restart = started + Duration::from_secs(restart_seconds);
        if restart > finished {
            let early = restart - Duration::from_millis(1);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), completed(&mut poller, || early))
                    .await
                    .is_err(),
                "{case}: claimed too early"
            );
            assert_eq!(server.received_requests().await.unwrap().len(), 1, "{case}");
        }

        let second =
            tokio::time::timeout(Duration::from_secs(5), completed(&mut poller, || restart))
                .await
                .unwrap();
        assert!(second.errors.is_empty(), "{case}: {second:?}");
        assert_eq!(server.received_requests().await.unwrap().len(), 2, "{case}");
        println!("{case}: one idle request before the simulated {restart_seconds}s rearm deadline");
    }
}
