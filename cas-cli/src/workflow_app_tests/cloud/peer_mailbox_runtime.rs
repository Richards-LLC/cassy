//! Daemon peer mailbox through the real HTTP client and application hooks.

use crate::cloud::peer_mailbox::*;
use cas_types::AgentStatus;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
pub(super) use cas_workflow::test_fixtures::cloud_peer_mailbox_runtime::*;
const ACK: &str = "/api/peer-messages/ack";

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
