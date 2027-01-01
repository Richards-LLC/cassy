//! GH #2931: one message to all of the operator's own live supervisors. Every
//! project, queue and pairing here is a temporary fixture; no session runs.
use super::*;
use crate::hub::operator_inbox::machine::{MachinePrincipal, PrincipalStore};
use p256::ecdsa::SigningKey;
use std::collections::BTreeSet;
use std::sync::Mutex;

const ORIGIN: &str = "https://controller.example";

/// A catalog whose sessions can end between two requests.
#[derive(Clone, Default)]
struct Sessions(Arc<Mutex<Vec<HubSession>>>);

impl SessionReadModel for Sessions {
    fn list_sessions(&self) -> anyhow::Result<Vec<HubSession>> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Device {
    signing: SigningKey,
    credential: String,
    context: AuthContext,
}

struct Hub {
    temp: tempfile::TempDir,
    auth: AuthStore,
    sessions: Sessions,
    app: axum::Router,
}

fn input_scopes() -> BTreeSet<Scope> {
    [Scope::SessionRead, Scope::PaneRead, Scope::PaneInput, Scope::MessageSend].into()
}

/// A broadcast reads no usage and ends no session.
pub(super) fn unused_hooks() -> HubRuntimeHooks {
    HubRuntimeHooks {
        worker_stale_secs: 60,
        quality_reports: |_, _| unreachable!(),
        end_session: |_| unreachable!(),
        summarize_account: |_, _| unreachable!(),
        check_usage: |_, _, _| unreachable!(),
        gateway_reason: |_| unreachable!(),
        account_usage: |_, _| unreachable!(),
        grok_usage: |_| unreachable!(),
        antigravity_usage: || unreachable!(),
    }
}

impl Hub {
    /// Two live supervisors, alpha and beta, beside every kind of session a
    /// broadcast must skip.
    fn new() -> Self {
        let temp = private_tempdir();
        let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
        let sessions = Sessions::default();
        let session = |name: &str| {
            let project = temp.path().join(name);
            std::fs::create_dir_all(&project).unwrap();
            crate::store::init_cas_dir(&project).unwrap();
            HubSession {
                project_dir: Some(project.display().to_string()),
                started_at: Some("2026-12-24T12:00:00Z".into()),
                ..fixture_session(name)
            }
        };
        *sessions.0.lock().unwrap() = vec![
            session("alpha"),
            session("beta"),
            HubSession { liveness: DaemonLiveness::StaleMetadata, ..session("stopped") },
            HubSession { dormant: true, ..session("dormant") },
            HubSession {
                worker_host: Some(WorkerHostOwner { machine: "Mac".into(), session: "elsewhere".into(), name: "supervisor".into() }),
                ..session("worker-host")
            },
        ];
        let events = MachineEventBus::new(16);
        let app = router(HubState::new_with_hooks(
            SessionCatalog::new(sessions.clone()),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity { id: "machine-test".into() },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
            unused_hooks(),
        ).with_auth(auth.clone()).with_effective_origin(ORIGIN));
        Self { temp, auth, sessions, app }
    }

    /// Put this machine in `account`.
    fn enroll_machine(&self, account: &str) {
        PrincipalStore::new(self.auth.state_dir()).save(&MachinePrincipal {
            wire_version: 1,
            cloud_origin: "https://cloud.example".into(),
            account_id: account.into(),
            machine_id: "mch-1".into(),
            hub_id: "machine-test".into(),
            grant_id: "mch-1".into(),
            grant_generation: "1".into(),
            feed_generation: "1".into(),
            active_epoch: "1".into(),
            label: "test".into(),
            projects: vec![],
            capabilities: vec![],
            signing_secret: String::new(),
            command_secret: String::new(),
            command_public: String::new(),
            command_key_id: String::new(),
            policy_version: None,
            enrolled_at: "2026-12-24T12:00:00Z".into(),
        }).unwrap();
    }

    fn pair(&self, scopes: BTreeSet<Scope>) -> Device {
        let now = chrono::Utc::now();
        let signing = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let invitation = self.auth.mint_pairing(ORIGIN, scopes.clone(), now).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", ORIGIN, scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        let paired = self.auth.exchange_pairing(exchange, now).unwrap();
        let context = AuthContext {
            device_id: paired.device_id,
            credential_id: paired.credential_id,
            scopes: paired.scopes.clone(),
            ..AuthContext::test_fixture("", ORIGIN, paired.scopes)
        };
        Device { signing, credential: paired.credential, context }
    }

    /// Verify `device` into the machine's `account`, as the cloud assertion does.
    fn enroll_device(&self, device: &Device, account: &str) {
        let now = chrono::Utc::now();
        let (challenge, _) = self.auth.issue_account_challenge(&device.context, now).unwrap();
        let key = self.auth.list_devices().unwrap().into_iter()
            .find(|row| row.device_id == device.context.device_id).unwrap().key_fingerprint;
        self.auth.bind_account(&device.context, &crate::hub::auth::EnrollmentAssertion {
            issuer_kid: "kid".into(),
            aud: "cas-hub:machine-test".into(),
            hub: "machine-test".into(),
            account_id: account.into(),
            relay_device_id: "relay".into(),
            origin: ORIGIN.into(),
            installation_jkt: key,
            challenge,
            grant_generation: "1".into(),
            feed_generation: "1".into(),
            epoch: "1".into(),
            expires_at: now + chrono::Duration::minutes(5),
        }, Some(account), now).unwrap().unwrap();
    }

    async fn call(&self, device: &Device, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let method = if body.is_some() { "POST" } else { "GET" };
        let proof = sign_dpop(&device.signing, &device.credential, method, "/v1/broadcast", chrono::Utc::now(), &uuid::Uuid::new_v4().to_string());
        let request = Request::builder().method(method).uri("/v1/broadcast")
            .header("origin", ORIGIN)
            .header("authorization", format!("DPoP {}", device.credential))
            .header("dpop", proof)
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string()))).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn queue(&self, session: &str) -> Arc<dyn cas_store::PromptQueueStore> {
        crate::store::open_prompt_queue_store(&self.temp.path().join(session).join(".cas")).unwrap()
    }

    /// Prompts queued across every project, as (session, target, text).
    fn queued(&self) -> Vec<(String, String, String)> {
        ["alpha", "beta", "stopped", "dormant", "worker-host"].iter()
            .flat_map(|name| self.queue(name).peek_all(50).unwrap())
            .map(|row| (row.factory_session.unwrap(), row.target, row.prompt))
            .collect()
    }

    fn audited(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.auth.state_dir().join(AUDIT_LOG_FILE)).unwrap().lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["action"] == "broadcast")
            .map(|row| (row["target_session"].as_str().unwrap_or_default().to_owned(), row["outcome"].as_str().unwrap().to_owned()))
            .collect()
    }
}

fn message(client_ref: &str, sessions: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "client_ref": client_ref,
        "text": "Pause merges until 5 PM",
        "targets": sessions.iter().map(|name| serde_json::json!({"session": name, "started_at": "2026-12-24T12:00:00Z"})).collect::<Vec<_>>(),
    })
}

fn statuses(body: &serde_json::Value) -> Vec<(&str, &str)> {
    body["recipients"].as_array().unwrap().iter()
        .map(|row| (row["session"].as_str().unwrap(), row["status"].as_str().unwrap())).collect()
}

fn copy(session: &str) -> (String, String, String) {
    (session.into(), "supervisor".into(), "Pause merges until 5 PM".into())
}

#[tokio::test]
async fn an_enrolled_machine_answers_only_its_own_account() {
    let hub = Hub::new();
    let owner = hub.pair(input_scopes());
    let unenrolled = hub.pair(input_scopes());
    let former = hub.pair(input_scopes());
    hub.enroll_device(&former, "acct-ben");
    hub.enroll_machine("acct-daniel");
    hub.enroll_device(&owner, "acct-daniel");

    let (status, body) = hub.call(&owner, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["ownership"], &body["count"], &body["machine_id"]), (&"account".into(), &2.into(), &"machine-test".into()));
    let listed: Vec<_> = body["supervisors"].as_array().unwrap().iter()
        .map(|row| (row["session"].as_str().unwrap(), row["project"].as_str().unwrap())).collect();
    assert_eq!(listed, [("alpha", "alpha"), ("beta", "beta")]);

    // The same pairing scopes, another account or none: nothing to see or send to.
    for stranger in [&unenrolled, &former] {
        let (_, body) = hub.call(stranger, None).await;
        assert_eq!((&body["ownership"], &body["count"], &body["supervisors"]), (&"none".into(), &0.into(), &serde_json::json!([])));
        let (status, body) = hub.call(stranger, Some(message("theirs", &["alpha", "beta"]))).await;
        assert_eq!((status, &body["error"]), (StatusCode::CONFLICT, &"not_owner".into()));
    }
    assert_eq!(hub.queued(), []);
    assert_eq!(hub.audited(), [(String::new(), "denied".to_owned()), (String::new(), "denied".to_owned())]);

    let (status, body) = hub.call(&owner, Some(message("ours", &["alpha", "beta"]))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hub.queued(), [copy("alpha"), copy("beta")]);
}

#[tokio::test]
async fn an_unenrolled_machine_takes_a_local_pairing_with_input() {
    let hub = Hub::new();
    let phone = hub.pair(input_scopes());
    let (_, body) = hub.call(&phone, None).await;
    assert_eq!((&body["ownership"], &body["count"]), (&"local_pairing".into(), &2.into()));

    for missing in [Scope::PaneInput, Scope::MessageSend] {
        let mut scopes = input_scopes();
        scopes.remove(&missing);
        let device = hub.pair(scopes);
        for body in [None, Some(message("refused", &["alpha"]))] {
            let (status, body) = hub.call(&device, body).await;
            assert_eq!((status, &body["required_scope"]), (StatusCode::FORBIDDEN, &missing.as_str().into()));
        }
    }
    assert_eq!(hub.queued(), []);
}

#[tokio::test]
async fn a_send_reports_each_recipient_and_a_repeat_sends_nothing() {
    let hub = Hub::new();
    let phone = hub.pair(input_scopes());
    // Beta ends after the preview. Sessions the preview never offered are
    // named too, as a tampered request would.
    hub.sessions.0.lock().unwrap().retain(|session| session.name != "beta");
    let everything = ["alpha", "beta", "stopped", "dormant", "worker-host"];

    // Stand in for alpha's daemon: hand its message over once it is queued.
    let alpha = hub.queue("alpha");
    let daemon = tokio::spawn(async move {
        loop {
            if let Some(row) = alpha.peek_all(1).unwrap().first() {
                return alpha.mark_transport_delivered(row.id).unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    let send = || hub.call(&phone, Some(message("once", &everything)));
    let ((status, first), (_, together)) = tokio::join!(send(), send());
    daemon.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(statuses(&first), [("alpha", "delivered"), ("beta", "offline"), ("dormant", "offline"), ("stopped", "offline"), ("worker-host", "offline")]);
    let (_, later) = send().await;
    assert_eq!((&together, &later), (&first, &first));

    let report = hub.queue("alpha").message_delivery_report(first["recipients"][0]["notification_id"].as_i64().unwrap()).unwrap().unwrap();
    assert_eq!((report.client_ref.as_deref(), report.target.as_str(), report.factory_session.as_deref()), (Some("once"), "supervisor", Some("alpha")));
    let (sent, outcomes): (Vec<_>, Vec<_>) = hub.audited().into_iter().partition(|(_, outcome)| outcome == "requested");
    assert_eq!(sent, [("alpha".to_owned(), "requested".to_owned())]);
    assert_eq!(outcomes.len(), everything.len());
    assert!(outcomes.contains(&("alpha".into(), "delivered".into())) && outcomes.contains(&("beta".into(), "offline".into())));

    // A session replaced under the same name is not the one confirmed; one
    // whose store cannot be opened fails alone; one with no daemon yet waits.
    let restarted = { let mut rows = hub.sessions.0.lock().unwrap(); rows[0].started_at = Some("2026-12-24T13:00:00Z".into()); rows[0].clone() };
    let broken = hub.temp.path().join("broken");
    std::fs::write(&broken, "not a folder").unwrap();
    let confirmed = |name: &str, project: std::path::PathBuf| HubSession {
        project_dir: Some(project.display().to_string()), started_at: Some("2026-12-24T12:00:00Z".into()), ..fixture_session(name)
    };
    *hub.sessions.0.lock().unwrap() = vec![restarted, confirmed("beta", hub.temp.path().join("beta")), confirmed("broken", broken)];
    let (_, body) = hub.call(&phone, Some(message("twice", &["alpha", "beta", "broken"]))).await;
    assert_eq!(statuses(&body), [("alpha", "offline"), ("beta", "queued"), ("broken", "failed")]);
    let stamp = hub.queue("beta").peek_all(5).unwrap().remove(0).operator.unwrap();
    assert!(stamp.verified);
    assert_eq!(stamp.device_id, phone.context.device_id);
}
