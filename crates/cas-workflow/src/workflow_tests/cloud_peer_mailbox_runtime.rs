//! `cloud_peer_mailbox_runtime` tests that need nothing from the `cas` application.

use crate::cloud::peer_mailbox::*;
use serde_json::json;
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use crate::test_fixtures::cloud_peer_mailbox_runtime::*;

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
