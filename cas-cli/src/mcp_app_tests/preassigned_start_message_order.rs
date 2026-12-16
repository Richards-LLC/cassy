//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/preassigned_start_message_order_tests.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::tools::types::TaskStartRequest;
use crate::store::AgentStore;
use crate::types::{Agent, AgentRole, AgentType, Task, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;

fn register_agent(
    store: &dyn AgentStore,
    id: &str,
    name: &str,
    role: AgentRole,
    factory_session: &str,
) {
    let mut agent = Agent::new(id.to_string(), name.to_string());
    agent.role = role;
    agent.agent_type = match role {
        AgentRole::Worker => AgentType::Worker,
        _ => AgentType::Primary,
    };
    agent.factory_session = Some(factory_session.to_string());
    store.register(&agent).expect("register agent");
}

/// GH #1889: replay the cas-0e54 handoff after the peer supervisor exits.
/// Follow the emitted coordination target through the real message router.
#[tokio::test]
async fn forced_peer_takeover_notice_routes_to_own_supervisor_cas_c2b0() {
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::model::{ContentBlock, ErrorCode};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"cas-src\"\n").unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    let agents = core.open_agent_store().unwrap();
    register_agent(agents.as_ref(), "replacement", "smooth-shark-58", AgentRole::Worker, "soundwave");
    register_agent(agents.as_ref(), "owner", "local-supervisor", AgentRole::Supervisor, "soundwave");
    core.set_agent_id_for_testing("replacement".into());
    let tasks = core.open_task_store().unwrap();
    let mut task = Task::new("cas-0e54".into(), "Authorized takeover".into());
    task.assignee = Some("smooth-shark-58".into());
    tasks.add(&task).unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()), ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let key = crate::cloud::peer_claims::claim_key("cas-src", &task.id);
    Mock::given(method("POST")).and(path(format!("/api/agents/tasks/{key}/claim")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error":"already_claimed", "owner_agent_id":"former-worker",
            "expires_at":chrono::Utc::now() + chrono::Duration::minutes(10),
        }))).mount(&server).await;
    // The peer worker's registration/claim survives its supervisor's exit;
    // its missing owner means it is no longer a routable worker peer.
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"agents":[
            {"id":"former-worker", "name":"rapid-bear-57", "agent_type":"worker",
             "user_id":"account", "status":"active", "last_heartbeat":chrono::Utc::now(),
             "active_tasks":1, "machine_id":"prowl",
             "metadata":{"role":"worker", "factory_session":"ended-peer", "canonical_id":"cas-src", "hostname":"prowl"}},
            {"id":"replacement", "name":"smooth-shark-58", "agent_type":"worker",
             "user_id":"account", "status":"active", "last_heartbeat":chrono::Utc::now(),
             "active_tasks":0, "machine_id":"soundwave",
             "metadata":{"role":"worker", "factory_session":"soundwave", "canonical_id":"cas-src", "hostname":"soundwave"}}
        ]}))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/agents/locks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"success", "locks":[]})))
        .mount(&server).await;

    let refusal = core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: task.id.clone(), brief: Some(true), force: None,
    })).await.unwrap_err();
    assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
    assert!(agents.get_lease(&task.id).unwrap().is_none());

    let result = core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: task.id.clone(), brief: Some(true), force: Some(true),
    })).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, "replacement");
    let output = result.content.into_iter().filter_map(|item| match item {
        ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    // target= is a machine tool argument; execute it instead of pinning prose.
    let target = output.split_whitespace().find_map(|word| word.strip_prefix("target="))
        .expect("takeover supplies a coordination target");
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    service.coordination(Parameters(serde_json::from_value(json!({
        "action":"message", "target":target, "summary":"takeover", "message":"cas-0e54 takeover completed",
    })).unwrap())).await.expect("the takeover's suggested route must accept the replacement");
    let rows = crate::store::open_prompt_queue_store(root).unwrap().poll_all(10).unwrap();
    let notices = rows.iter().filter(|row| row.summary.as_deref() == Some("takeover"))
        .collect::<Vec<_>>();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].target, "local-supervisor");
    assert_eq!(notices[0].factory_session.as_deref(), Some("soundwave"));
}

#[tokio::test]
async fn queued_spawn_time_supervisor_message_is_surfaced_before_preassigned_start() {
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("task store");
    let agent_store = core.open_agent_store().expect("agent store");
    let prompt_queue =
        crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
    let factory_session = "factory-spawn-order";
    let worker_name = "patient-otter-42";
    let supervisor_name = "careful-supervisor-7";

    register_agent(
        agent_store.as_ref(),
        "supervisor-agent",
        supervisor_name,
        AgentRole::Supervisor,
        factory_session,
    );

    let correction_id = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            worker_name,
            "Spawn-time correction: do not touch generated files.",
            factory_session,
        )
        .expect("queue correction before worker registration");

    let mut task = Task::new("cas-spawn-order".into(), "pre-assigned task".into());
    task.assignee = Some(worker_name.into());
    task_store.add(&task).expect("pre-assign task");

    // Registration completes only after the correction is durable. The
    // daemon-generated task brief arrives later and must not itself defer
    // the normal start path.
    register_agent(
        agent_store.as_ref(),
        "worker-agent",
        worker_name,
        AgentRole::Worker,
        factory_session,
    );
    let brief_id = prompt_queue
        .enqueue_with_session(
            "director",
            worker_name,
            "You were spawned for cas-spawn-order; start it now.",
            factory_session,
        )
        .expect("queue task brief after registration");
    core.set_agent_id_for_testing("worker-agent".into());

    let deferred = core
        .cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect_err("the correction must win the race with start");

    assert_eq!(
        task_store.get(&task.id).unwrap().status,
        TaskStatus::Open,
        "the message must be delivered before the start transition"
    );
    assert!(
        agent_store
            .list_agent_leases("worker-agent")
            .unwrap()
            .is_empty(),
        "a deferred start must not claim a lease"
    );
    assert_eq!(
        prompt_queue
            .peek_unseen_for_recipient(worker_name, Some(factory_session), 10)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![brief_id],
        "only the supervisor correction is surfaced; the task brief stays on its normal path"
    );

    core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: task.id.clone(),
        brief: Some(true),
        force: None,
    }))
    .await
    .expect("the retry starts immediately once corrections are drained");
    assert_eq!(
        task_store.get(&task.id).unwrap().status,
        TaskStatus::InProgress
    );
    // cas-3e412: the supervisor assigned this work; a start is not relayed back.
    assert!(
        prompt_queue
            .peek_unseen_for_recipient(supervisor_name, Some(factory_session), 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        crate::store::open_supervisor_queue_store(temp.path())
            .unwrap()
            .pending_count("supervisor-agent")
            .unwrap(),
        0
    );
}

/// Communication contract v2, P3.7 (cas-ee68 with cas-6853): an ordinary
/// broadcast sent before a worker registered never defers its task start.
/// Standing policy marked sticky is still delivered before the start.
#[tokio::test]
async fn ct2_p3_pre_registration_broadcast_never_gates_start() {
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("task store");
    let agent_store = core.open_agent_store().expect("agent store");
    let prompt_queue =
        crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
    let factory_session = "factory-p37";
    let supervisor_name = "careful-supervisor-8";
    register_agent(
        agent_store.as_ref(),
        "supervisor-agent",
        supervisor_name,
        AgentRole::Supervisor,
        factory_session,
    );
    let stale = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            "all_workers",
            "Merge the epic before you park.",
            factory_session,
        )
        .expect("old broadcast");
    let policy = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            "all_workers",
            "Standing policy: never merge newer epic tips.",
            factory_session,
        )
        .expect("policy broadcast");
    prompt_queue
        .stamp_broadcast_policy(policy, None, true)
        .expect("mark policy sticky");
    {
        let conn = rusqlite::Connection::open(temp.path().join("cas.db")).expect("db");
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id IN (?2, ?3)",
            rusqlite::params![
                (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
                stale,
                policy
            ],
        )
        .expect("backdate broadcasts");
    }

    for (agent_id, worker_name, task_id) in [
        ("late-a", "late-worker-a", "cas-p37a"),
        ("late-b", "late-worker-b", "cas-p37b"),
    ] {
        let mut task = Task::new(task_id.into(), "pre-assigned task".into());
        task.assignee = Some(worker_name.into());
        task_store.add(&task).expect("pre-assign task");
        register_agent(
            agent_store.as_ref(),
            agent_id,
            worker_name,
            AgentRole::Worker,
            factory_session,
        );
    }

    core.set_agent_id_for_testing("late-a".into());
    let deferred = core
        .cas_task_start_with_options(Parameters(TaskStartRequest {
            id: "cas-p37a".into(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect_err("standing policy is delivered before the start");

    core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: "cas-p37a".into(),
        brief: Some(true),
        force: None,
    }))
    .await
    .expect("the stale broadcast never gates the retry");

    assert_eq!(
        prompt_queue
            .peek_unseen_for_recipient("late-worker-b", Some(factory_session), 10)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![policy],
        "the stale broadcast is not in a late worker's inbox at all"
    );
    assert_eq!(task_store.get("cas-p37a").unwrap().status, TaskStatus::InProgress);
}
