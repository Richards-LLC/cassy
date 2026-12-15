//! `cloud::peer_mailbox` runtime through the `cas` application: the poller
//! asks the application's hooks whether its supervisor is live.

use crate::cloud::peer_mailbox::*;
use cas_types::AgentRole;
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn cas_4ac8_mailbox_poller_honors_retry_after_outside_http_budget() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "600"))
        .expect(1)
        .mount(&server)
        .await;
    crate::cloud::set_canonical_id_in_config_toml(&root, "github.com/acme/widgets").unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    let mut agent = crate::types::Agent::new("supervisor".into(), "supervisor".into());
    agent.role = AgentRole::Supervisor;
    agent.pid = Some(std::process::id());
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
    agent.factory_session = Some("factory-retry".into());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&agent)
        .unwrap();
    let mut poller = PeerMailboxPoller::new(&root, "factory-retry");
    let now = Instant::now();
    assert!(poller.poll(now).await.is_none());
    let deadline = Instant::now() + Duration::from_secs(2);
    let report = loop {
        if let Some(report) = poller.poll(Instant::now()).await {
            break report;
        }
        assert!(Instant::now() < deadline, "off-loop poll never completed");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(
        report
            .errors
            .iter()
            .any(|cause| cause.contains("rate limited"))
    );
    poller.poll(now + Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "retried before Retry-After"
    );
}
