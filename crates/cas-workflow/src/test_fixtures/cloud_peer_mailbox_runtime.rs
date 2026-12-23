//! Fixtures shared by `workflow_tests::cloud_peer_mailbox_runtime` and `cas-cli/src/workflow_app_tests/cloud/peer_mailbox_runtime.rs`.

use crate::cloud::peer_mailbox::*;
use cas_types::{Agent, AgentRole};
use std::path::Path;
use std::time::{Duration, Instant};
use wiremock::matchers::path;
use wiremock::MockServer;

pub const REPO: &str = "github.com/acme/widgets";

pub const SESSION: &str = "factory-mailbox";

pub const CLAIM: &str = "/api/peer-messages/claim";

pub fn mailbox_fixture(home: &Path, server: &MockServer) -> std::path::PathBuf {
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

pub fn register(root: &Path, id: &str) -> Agent {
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

pub async fn completed(poller: &mut PeerMailboxPoller, now: impl Fn() -> Instant) -> DeliveryReport {
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    loop {
        tick.tick().await;
        if let Some(report) = poller.poll(now()) {
            return report;
        }
    }
}
