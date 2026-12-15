//! MCP tests from `crates/cas-mcp-server/src/tools/service/memory_lifecycle_tests.rs` that need the `cas` application.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::config::Config;
use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
use crate::mcp::{CasCore, CasService};

fn policy_service() -> (TempDir, CasService) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    assert!(core.cached_config.set(Config::default()).is_ok());
    core.open_rule_store().unwrap().init().unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (dir, service)
}

fn register_policy_supervisor(service: &CasService) {
    let core = &service.inner;
    let mut agent = crate::types::Agent::new("policy-supervisor".into(), "supervisor".into());
    agent.role = crate::types::AgentRole::Supervisor;
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.bind_agent_identity(
        agent.id,
        crate::mcp::AgentIdentitySource::ServerInternal,
    )
    .unwrap();
}

async fn rule_request(
    service: &CasService,
    value: Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    service
        .rule(Parameters(serde_json::from_value(value).unwrap()))
        .await
}

#[tokio::test]
async fn relayed_hard_rule_approval_accepts_a_verified_reply_to_an_ask() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let cas_dir = dir.path().join(".cas");
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let ask = queue
        .enqueue_urgent_with_outcome(
            "supervisor",
            "operator",
            "Keep the review rule?",
            Some("factory-1"),
            Some("ask"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
        .id();
    let words = "Review prompt changes in pull requests.";
    // The real Commander ingress wraps a reply's stored prompt.
    let reply = FactoryTestHost::enqueue_verified_operator_reply(
        &cas_dir, "factory-1", "supervisor", words, ask,
    )
    .unwrap()
    .id();
    let wrapped = queue.queued_prompt(reply).unwrap().unwrap().prompt;
    assert_ne!(wrapped, words);

    let create = |quote: &str| {
        json!({
            "action": "create", "content": format!("HARD RULE: {quote}"), "stakeholder": "Operator",
            "stakeholder_quote": quote, "stakeholder_scope": "Prompt changes",
            "review_after": "2100-01-01T00:00:00Z", "approval_notification_id": reply,
        })
    };
    let store = service.inner.open_rule_store().unwrap();
    let error = rule_request(&service, create("Use pull requests."))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(store.list().unwrap().is_empty());
    rule_request(&service, create(words)).await.unwrap();
    let saved = store.list().unwrap().pop().unwrap().stakeholder.unwrap();
    assert_eq!(saved.quote, words);
    assert_eq!(saved.approval.unwrap().notification_id, reply);
}
