//! MCP tests from `crates/cas-mcp-server/src/tools/service/coordination_external_work.rs` that need the `cas` application.

use cas_store::{PromptQueueStore, QueueOrigin};
use serde_json::{Value, json};

use crate::mcp::tools::Application;
use crate::mcp::tools::service::coordination_external_work::surface_claim_refusal;

#[test]
fn failed_mention_claim_records_one_owner_blocker_cas_0288() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home(); env.set("CAS_ROOT", temp.path());
    let mut owner = cas_types::Agent::new_with_role("owner-id".into(), "owner".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("owner-session".into());
    let agents = crate::store::open_agent_store(temp.path()).unwrap(); agents.init().unwrap(); agents.register(&owner).unwrap();
    let mut other = cas_types::Agent::new_with_role("other-id".into(), "other".into(), cas_types::AgentRole::Supervisor);
    other.factory_session = Some("other-session".into()); agents.register(&other).unwrap();
    let queue = crate::store::open_prompt_queue_store(temp.path()).unwrap(); queue.init().unwrap();
    let mention = queue.enqueue_idempotent("violet-activity:C08COORD01", "supervisor",
        "<cas-violet-activity v=\"1\" channel=\"C08COORD01\" kind=\"mention\" addressed=\"mention\" thread_ts=\"1760616000.123456\">\nClaimed delivery_id=0000de2a-1111-4111-8111-00000000de2a\n</cas-violet-activity>",
        Some("owner-session"), None, None, "mention-fixture", Some(&QueueOrigin::Daemon)).unwrap();
    let mention_id = match mention {
        cas_store::EnqueueIdempotentResult::Created(id) | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    queue.mark_processed(mention_id).unwrap();
    let result = json!({"code":"size_cap_exceeded","receipt":{"request_id":"request-fixture"}});
    let link = "https://example.slack.com/archives/C08COORD01/p1760616000123456";
    for _ in 0..2 { surface_claim_refusal(temp.path(), &owner, link, &result).unwrap(); }
    let routed = json!({"code":"size_cap_exceeded", "receipt":{"visible_owner":{"registration_id":owner.id}}});
    surface_claim_refusal(temp.path(), &other, link, &routed).unwrap();
    surface_claim_refusal(temp.path(), &owner, link, &json!({"code":"acquired"})).unwrap();
    let outbox = crate::store::open_supervisor_queue_store(temp.path()).unwrap();
    assert!(outbox.peek(&other.id, 10).unwrap().is_empty());
    let notices = outbox.peek(&owner.id, 10).unwrap();
    assert_eq!(notices.len(), 1);
    let payload: Value = serde_json::from_str(&notices[0].payload).unwrap();
    assert_eq!(payload["kind"], "blocker");
    assert_eq!(payload["context"]["code"], "size_cap_exceeded");
    assert_eq!(payload["context"]["external_ref"], link);
    let prompts = queue.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    let prompt = &prompts[0];
    assert_eq!(prompt.target, owner.name);
    assert_eq!(prompt.factory_session, owner.factory_session);
    assert_eq!(prompt.origin, Some(QueueOrigin::Daemon));
    Application::assert_blocker_wake(prompt, &owner.name);
}
