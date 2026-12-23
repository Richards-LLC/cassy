//! In-process contract server. It proves adapter choreography only, not PSC
//! authorization, real database transactions, encryption or browser commits.
use super::*;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};
const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";
fn pos(n: u64) -> Position {
    Position::new(n).unwrap()
}
fn event(id: &str) -> SealedEvent {
    let bytes = b"opaque fixture, not encryption proof";
    SealedEvent {
        event_id: id.into(),
        hub_id: "hub".into(),
        project_id: "canonical-project".into(),
        session_id: "opaque-session".into(),
        key_epoch: pos(1),
        ciphertext: URL_SAFE_NO_PAD.encode(bytes),
        digest: wire::digest(bytes),
        attachment_ids: vec![],
    }
}
fn reply(status: u16, body: Value) -> Response {
    Response {
        status,
        body: serde_json::to_vec(&body).unwrap(),
    }
}
fn stored(e: &SealedEvent, seq: usize, outcome: &str) -> Value {
    json!({"event_id":e.event_id,"outcome":outcome,"sequence":seq.to_string(),"digest":e.digest,"key_epoch":e.key_epoch,"stored_at":"2026-10-05T15:00:00Z","expires_at":"2027-01-03T15:00:00Z"})
}
#[derive(Default)]
struct Server {
    feeds: HashMap<String, Vec<SealedEvent>>,
    expired: HashSet<(String, String)>,
    lose_next_append: bool,
    requests: Vec<Value>,
}
#[derive(Clone)]
struct Fake {
    state: Arc<Mutex<Server>>,
    account: String,
}
impl Fake {
    fn new(state: &Arc<Mutex<Server>>, account: &str) -> Self {
        Self {
            state: state.clone(),
            account: account.into(),
        }
    }
}
impl AuthenticatedTransport for Fake {
    fn exchange(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + '_>> {
        Box::pin(async move {
            assert_eq!(
                request.body_digest,
                URL_SAFE_NO_PAD.encode(Sha256::digest(&request.body))
            );
            assert_eq!(request.role, Role::Machine);
            assert_eq!(request.path, "/api/operator/feed/events");
            let mut s = self.state.lock().unwrap();
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            s.requests.push(body.clone());
            let events: Vec<SealedEvent> =
                serde_json::from_value(body["events"].clone()).unwrap();
            let mut rows = vec![];
            for e in events {
                if e.hub_id != "hub" || e.project_id != "canonical-project" {
                    rows.push(json!({"event_id":e.event_id,"outcome":"rejected","error":"project_not_granted"}));
                    continue;
                }
                let expired = s
                    .expired
                    .contains(&(self.account.clone(), e.event_id.clone()));
                let feed = s.feeds.entry(self.account.clone()).or_default();
                if let Some(i) = feed.iter().position(|old| old.event_id == e.event_id) {
                    if feed[i] != e {
                        rows.push(json!({"event_id":e.event_id,"outcome":"rejected","error":"event_conflict"}));
                    } else if expired {
                        rows.push(json!({"event_id":e.event_id,"outcome":"expired","sequence":(i+1).to_string(),"digest":e.digest,"expired_at":"2027-01-03T15:00:00Z"}));
                    } else {
                        rows.push(stored(&e, i + 1, "duplicate"));
                    }
                } else {
                    rows.push(stored(&e, feed.len() + 1, "stored"));
                    feed.push(e);
                }
            }
            let result = reply(
                200,
                json!({"wire_version":1,"feed_generation":"1","rows":rows}),
            );
            if s.lose_next_append {
                s.lose_next_append = false;
                return Err(Failure::Unavailable);
            }
            Ok(result)
        })
    }
}
struct Scripted(Mutex<VecDeque<Response>>);
impl Scripted {
    fn new(status: u16, value: Value) -> Self {
        Self(Mutex::new(VecDeque::from([reply(status, value)])))
    }
}
impl AuthenticatedTransport for Scripted {
    fn exchange(&self, _: Request) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + '_>> {
        Box::pin(async { Ok(self.0.lock().unwrap().pop_front().unwrap()) })
    }
}
#[test]
fn decimal_strings_preserve_bigints_and_reject_alternate_forms() {
    let raw = "\"9007199254740993\"";
    let p: Position = serde_json::from_str(raw).unwrap();
    assert_eq!(p.value(), 9_007_199_254_740_993);
    assert_eq!(serde_json::to_string(&p).unwrap(), raw);
    for raw in [
        "1",
        "\"01\"",
        "\"-1\"",
        "\"1.0\"",
        "\"1e3\"",
        "\"10000000000000000000\"",
    ] {
        assert!(
            serde_json::from_str::<Position>(raw).is_err(),
            "accepted {raw}"
        );
    }
}
#[tokio::test]
async fn lost_receipt_duplicate_conflict_and_expired_retry_preserve_identity() {
    let state = Arc::new(Mutex::new(Server {
        lose_next_append: true,
        ..Server::default()
    }));
    let machine = MachineRelay::new(Fake::new(&state, "a"));
    assert_eq!(
        machine.append(pos(1), &[event(ID)]).await.unwrap_err(),
        Failure::Unavailable
    );
    assert!(
        matches!(machine.append(pos(1),&[event(ID)]).await.unwrap().rows[0].outcome,AppendOutcome::Duplicate{sequence,..}if sequence==pos(1))
    );
    let mut changed = event(ID);
    changed.session_id = "other-session".into();
    assert!(matches!(
        machine.append(pos(1), &[changed]).await.unwrap().rows[0].outcome,
        AppendOutcome::Rejected { .. }
    ));
    state
        .lock()
        .unwrap()
        .expired
        .insert(("a".into(), ID.into()));
    assert!(matches!(
        machine.append(pos(1), &[event(ID)]).await.unwrap().rows[0].outcome,
        AppendOutcome::Expired { .. }
    ));
    let s = state.lock().unwrap();
    assert_eq!(s.feeds["a"].len(), 1);
    assert_eq!(s.requests[0], s.requests[1]);
}
#[tokio::test]
async fn append_receipts_bind_identity_digest_epoch_and_closed_outcome() {
    for (id, digest, epoch, outcome) in [
        (OTHER, event(ID).digest, "1", "stored"),
        (ID, "sha256:wrong".into(), "1", "stored"),
        (ID, event(ID).digest, "2", "stored"),
        (ID, event(ID).digest, "1", "invented"),
    ] {
        let t = Scripted::new(
            200,
            json!({"wire_version":1,"feed_generation":"1","rows":[{"event_id":id,"outcome":outcome,"sequence":"1","digest":digest,"key_epoch":epoch,"stored_at":"date","expires_at":"later"}]}),
        );
        assert!(
            MachineRelay::new(t)
                .append(pos(1), &[event(ID)])
                .await
                .is_err()
        );
    }
    let mut row = stored(&event(ID), 1, "stored");
    row["future_warning"] = json!(true);
    assert!(
        MachineRelay::new(Scripted::new(
            200,
            json!({"wire_version":1,"feed_generation":"1","future":true,"rows":[row]})
        ))
        .append(pos(1), &[event(ID)])
        .await
        .is_ok()
    );
}
#[tokio::test]
async fn malformed_and_oversized_inputs_refuse_before_transport() {
    let state = Arc::new(Mutex::new(Server::default()));
    let m = MachineRelay::new(Fake::new(&state, "a"));
    let mut bad = event(ID);
    bad.digest = wire::digest(b"wrong");
    assert!(m.append(pos(1), &[bad]).await.is_err());
    let mut large = event(ID);
    let bytes = vec![0; 65_537];
    large.ciphertext = URL_SAFE_NO_PAD.encode(&bytes);
    large.digest = wire::digest(&bytes);
    assert!(m.append(pos(1), &[large]).await.is_err());
    assert!(m.append(pos(1), &[]).await.is_err());
    let mut readable = event(ID);
    readable.session_id = "readable name with spaces".into();
    assert!(m.append(pos(1), &[readable]).await.is_err());
    assert!(state.lock().unwrap().requests.is_empty());
}
#[tokio::test]
async fn custody_outage_is_retryable_but_unknown_forbidden_error_is_not() {
    let e = MachineRelay::new(Scripted::new(
        503,
        json!({"error":"uploads_frozen","frozen_reason":"key_custody_unavailable"}),
    ))
    .append(pos(1), &[event(ID)])
    .await
    .unwrap_err();
    assert!(e.retryable());
    assert!(matches!(e, Failure::Http { status: 503, .. }));
    assert!(
        !Failure::Http {
            status: 403,
            code: "new_refusal".into()
        }
        .retryable()
    );
}

struct Hanging;
impl AuthenticatedTransport for Hanging {
    fn exchange(&self, _: Request) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}
#[tokio::test(start_paused = true)]
async fn whole_request_deadline_bounds_a_never_settling_transport() {
    assert!(matches!(
        MachineRelay::new(Hanging).append(pos(1), &[event(ID)]).await,
        Err(Failure::Deadline)
    ));
}

struct Oversized;
impl AuthenticatedTransport for Oversized {
    fn exchange(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + '_>> {
        Box::pin(async move {
            Ok(Response {
                status: 200,
                body: vec![b' '; request.max_response_bytes + 1],
            })
        })
    }
}
#[tokio::test]
async fn oversized_response_refuses_before_json_decoding() {
    assert!(matches!(
        MachineRelay::new(Oversized).append(pos(1), &[event(ID)]).await,
        Err(Failure::Protocol("response size"))
    ));
}
