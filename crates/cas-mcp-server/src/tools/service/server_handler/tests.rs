use super::potentially_mutating_call;

#[cfg(unix)]
#[tokio::test]
async fn worker_catalog_readiness_survives_sibling_front_exit_cas_a43b() {
    use crate::factory_tools_ready::{FRONT_PID_ENV, await_launch_listing, await_listing, path_for_test, tools_listed};
    use crate::{CasCore, CasService, daemon::pid_alive};
    use rmcp::ServiceExt;
    use std::process::Stdio;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_SESSION", "factory-test");
    env.set("CAS_AGENT_NAME", "worker-test");
    let first_launch = "codex-worker-test-first";
    let next_launch = "codex-worker-test-next";
    env.set("CAS_SESSION_ID", first_launch);
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let service = CasService::new(CasCore::with_daemon(root.clone(), None, None),
        #[cfg(feature = "mcp-proxy")] None);
    let ready = || tools_listed(&root, "factory-test", "worker-test", pid_alive);
    let spawn_front = || {
        crate::bounded_process::AsyncCommand::new("/bin/cat").stdin(Stdio::piped())
            .stdout(Stdio::null()).kill_on_drop(true).spawn().unwrap()
    };
    let connect = async || {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let service = service.clone();
        let server = tokio::spawn(async move {
            service.serve(server_io).await.unwrap().waiting().await.unwrap();
        });
        (().serve(client_io).await.unwrap(), server)
    };

    await_launch_listing(&root, "factory-test", "worker-test", first_launch).unwrap();
    let marker = path_for_test(&root, "factory-test", "worker-test");
    let legacy_list = |pid: u32| {
        let staged = marker.with_extension(format!("pid{pid}"));
        std::fs::write(&staged, pid.to_string()).unwrap();
        std::fs::rename(staged, &marker).unwrap();
    };
    let mut primary_front = spawn_front();
    let (primary, primary_server) = connect().await;
    assert!(!ready());
    let primary_pid = primary_front.id().unwrap();
    env.set(FRONT_PID_ENV, &primary_pid.to_string());
    env.set("CAS_AGENT_NAME", "foreign-worker");
    primary.list_tools(None).await.unwrap();
    assert!(!ready());
    env.set("CAS_AGENT_NAME", "worker-test");
    assert!(primary.list_tools(None).await.unwrap().tools.iter().any(|tool| tool.name == "task"));
    assert!(ready());

    let mut sibling_front = spawn_front();
    let (sibling, sibling_server) = connect().await;
    env.set(FRONT_PID_ENV, &sibling_front.id().unwrap().to_string());
    sibling.list_tools(None).await.unwrap();
    sibling.cancel().await.unwrap();
    sibling_server.await.unwrap();
    sibling_front.kill().await.unwrap();
    primary.send_request(rmcp::model::PingRequest::default().into()).await.unwrap();
    assert!(ready(), "a listed live front must survive a sibling's exit");
    assert_eq!(std::fs::read_to_string(&marker).unwrap().parse::<u32>().unwrap(), primary_pid);

    let mut successor_front = spawn_front();
    let (successor, successor_server) = connect().await;
    let successor_pid = successor_front.id().unwrap();
    env.set(FRONT_PID_ENV, &successor_pid.to_string());
    successor.list_tools(None).await.unwrap();
    primary.cancel().await.unwrap();
    primary_server.await.unwrap();
    primary_front.kill().await.unwrap();
    assert!(ready(), "a genuinely listed successor keeps the same launch ready");

    await_launch_listing(&root, "factory-test", "worker-test", next_launch).unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "awaiting");
    successor.list_tools(None).await.unwrap();
    assert!(!ready(), "a live predecessor's fresh catalog cannot open the next launch");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "awaiting");
    legacy_list(successor_pid);
    assert!(!ready(), "an old writer cannot acknowledge a stamped launch");

    let mut next_front = spawn_front();
    let (next_client, next_server) = connect().await;
    let next_pid = next_front.id().unwrap();
    env.set(FRONT_PID_ENV, &next_pid.to_string());
    env.set("CAS_SESSION_ID", next_launch);
    assert!(!ready());
    next_client.list_tools(None).await.unwrap();
    assert!(ready());
    assert_eq!(std::fs::read_to_string(&marker).unwrap().parse::<u32>().unwrap(), next_pid);
    legacy_list(primary_pid);
    assert!(ready(), "a legacy writer does not replace stamped acknowledgments");

    await_listing(&root, "factory-test", "worker-test");
    assert!(!ready());
    legacy_list(successor_pid);
    assert!(ready(), "an unstamped launch still accepts a legacy listing");
    next_client.cancel().await.unwrap();
    next_server.await.unwrap();
    next_front.kill().await.unwrap();
    successor.cancel().await.unwrap();
    successor_server.await.unwrap();
    successor_front.kill().await.unwrap();
}

#[test]
fn cas_4e19_authenticated_non_worker_verdict_skips_store_access_across_clones() {
    use crate::server::{AgentIdentitySource, CasCore};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for role in [cas_types::AgentRole::Supervisor, cas_types::AgentRole::Director] {
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let supervisor = cas_types::Agent::new_with_role("cached-supervisor".into(), "cached-supervisor".into(), role);
        core.open_agent_store().unwrap().register(&supervisor).unwrap();
        core.bind_agent_identity(supervisor.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
        super::record_worker_mcp_activity(&core, "task", "notes");
        let before = cas_store::wait_budget::store_access_violations();
        {
            let _forbid = cas_store::wait_budget::forbid_store_access();
            for _ in 0..16 {
                super::record_worker_mcp_activity(&core.clone(), "task", "notes");
            }
        }
        assert_eq!(cas_store::wait_budget::store_access_violations(), before,
            "a confirmed non-worker core must not read the store again");
        assert!(crate::store::open_event_store(&root).unwrap().list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().is_empty());

        let worker_core = CasCore::with_daemon(root.clone(), None, None);
        let worker = cas_types::Agent::new_with_role("independent-worker".into(), "independent-worker".into(), cas_types::AgentRole::Worker);
        worker_core.open_agent_store().unwrap().register(&worker).unwrap();
        worker_core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
        super::record_worker_mcp_activity(&worker_core, "task", "notes");
        assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_some(),
            "a non-worker verdict belongs only to that immutable caller core");
    }
}

#[test]
fn cas_4e19_inactive_worker_verdict_is_retryable() {
    use crate::server::{AgentIdentitySource, CasCore};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let mut worker = cas_types::Agent::new_with_role("recovering-worker".into(), "recovering-worker".into(), cas_types::AgentRole::Worker);
    worker.status = cas_types::AgentStatus::Shutdown;
    core.open_agent_store().unwrap().register(&worker).unwrap();
    core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
    super::record_worker_mcp_activity(&core, "task", "notes");
    assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_none());
    worker.status = cas_types::AgentStatus::Active;
    core.open_agent_store().unwrap().update(&worker).unwrap();
    super::record_worker_mcp_activity(&core, "task", "notes");
    assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_some(),
        "inactive workers must not be cached as non-workers");
}

#[test]
fn cas_4e19_standard_to_worker_reconciliation_records_activity() {
    use crate::server::{AgentIdentitySource, CasCore};
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let caller = Agent::new("bootstrap-worker".into(), "bootstrap-worker".into());
    core.open_agent_store().unwrap().register(&caller).unwrap();
    core.bind_agent_identity(caller.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
    super::record_worker_mcp_activity(&core, "task", "notes");
    let events = crate::store::open_event_store(&root).unwrap();
    assert!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_none());

    core.register_agent_with_hints(caller.id.clone(), caller.name.clone(), None, None,
        Some(AgentRole::Worker), AgentIdentitySource::ServerInternal).unwrap();
    assert_eq!(core.open_agent_store().unwrap().get(&caller.id).unwrap().role, AgentRole::Worker);
    super::record_worker_mcp_activity(&core.clone(), "task", "notes");
    assert!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_some(),
        "a hook-created Standard row corrected to Worker must record MCP activity on the same core");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cas_6eec_mcp_burst_records_one_activity_across_service_clones() {
    use crate::server::{CasCore, AgentIdentitySource};
    use crate::tools::service::CasService;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let worker = cas_types::Agent::new_with_role("burst-worker".into(), "burst-worker".into(), cas_types::AgentRole::Worker);
    core.open_agent_store().unwrap().register(&worker).unwrap();
    core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let calls = (0..16).map(|_| {
        let service = service.clone();
        tokio::spawn(async move {
            service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
                std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
        })
    });
    for call in futures::future::join_all(calls).await { call.unwrap(); }
    let events = crate::store::open_event_store(&root).unwrap();
    let rows = events.list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap();
    assert_eq!(rows.len(), 1, "rapid concurrent MCP calls must share one throttled activity row");
    service.inner.worker_mcp_activity.lock().unwrap().last_recorded_at =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(31));
    service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
    assert_eq!(events.list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().len(), 2,
        "activity resumes when the 30-second interval expires");
}

#[test]
fn cas_6eec_activity_throttle_releases_failed_attempts_and_inflight_reservations() {
    use crate::server::{CasCore, AgentIdentitySource};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.bind_agent_identity("late-worker".into(), AgentIdentitySource::ServerInternal).unwrap();
    super::record_worker_mcp_activity(&core, "task", "notes");
    assert!(core.worker_mcp_activity.lock().unwrap().last_recorded_at.is_none());
    let worker = cas_types::Agent::new_with_role("late-worker".into(), "late-worker".into(), cas_types::AgentRole::Worker);
    core.open_agent_store().unwrap().register(&worker).unwrap();
    let permit = super::WorkerMcpActivityPermit::acquire(&core).unwrap();
    assert!(super::WorkerMcpActivityPermit::acquire(&core.clone()).is_none(), "inflight reservation is shared");
    drop(permit);
    super::record_worker_mcp_activity(&core, "task", "notes");
    assert_eq!(crate::store::open_event_store(&root).unwrap().list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().len(), 1,
        "failed attempts must not silence a now-registered worker for 30s");
}

#[tokio::test]
async fn cas_6eec_activity_rejects_payload_identity_and_heartbeat_or_public_registration() {
    use crate::server::{CasCore, AgentIdentitySource};
    use crate::tools::service::CasService;
    use cas_types::{Agent, AgentRole, AgentStatus};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (index, (role, status, source, tool, action, expected)) in [
        (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "task", "notes", true),
        (AgentRole::Supervisor, AgentStatus::Active, AgentIdentitySource::ServerInternal, "task", "notes", false),
        (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::PublicRegistration, "task", "notes", false),
        (AgentRole::Worker, AgentStatus::Shutdown, AgentIdentitySource::ServerInternal, "task", "notes", false),
        (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "coordination", "heartbeat", false),
        (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "coordination", "register", false),
    ].into_iter().enumerate() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut caller = Agent::new_with_role(format!("caller-{index}"), format!("caller-{index}"), role);
        caller.status = status;
        core.open_agent_store().unwrap().register(&caller).unwrap();
        core.bind_agent_identity(caller.id.clone(), source).unwrap();
        let victim = Agent::new_with_role(format!("victim-{index}"), format!("victim-{index}"), AgentRole::Worker);
        core.open_agent_store().unwrap().register(&victim).unwrap();
        let args = serde_json::json!({"action": action, "id": victim.id, "target": victim.name, "session_id": victim.id});
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        service.call_with_deadline_and_grace(tool, args.as_object(), std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
        let events = crate::store::open_event_store(&root).unwrap();
        assert_eq!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_some(), expected, "case {index}");
        assert!(events.latest_worker_activity(&victim.id, &victim.name).unwrap().is_none(), "payload must not spoof another worker's activity");
    }
}

#[tokio::test]
async fn cas_6eec_mcp_dispatch_records_its_authenticated_workers_activity() {
    use crate::tools::service::CasService;
    use rmcp::model::CallToolResult;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = crate::server::CasCore::with_daemon(root.clone(), None, None);
    let worker = cas_types::Agent::new_with_role("worker-session".into(), "worker".into(), cas_types::AgentRole::Worker);
    core.open_agent_store().unwrap().register(&worker).unwrap();
    core.bind_agent_identity(worker.id.clone(), crate::server::AgentIdentitySource::ServerInternal).unwrap();
    let events = crate::store::open_event_store(&root).unwrap();
    let worker_id = worker.id.clone();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5), std::time::Duration::from_secs(5), async move {
        // A call in flight must already be visible, even before its result.
        let activity = events.latest_worker_activity(&worker_id, "worker").unwrap()
            .expect("authenticated MCP calls are worker activity");
        assert_eq!(activity.session_id.as_deref(), Some(worker_id.as_str()));
        assert_eq!(activity.event_type, cas_types::EventType::WorkerActivity);
        assert!((chrono::Utc::now() - activity.created_at).num_seconds() < 5);
        Ok(CallToolResult::success(vec![]))
    }).await.unwrap();
}

/// cas-d800 (G-113): a supervisor whose only activity is MCP calls reads as
/// live to train authority once any non-lifecycle call goes through dispatch.
#[tokio::test]
async fn cas_d800_any_mcp_call_keeps_a_registered_supervisor_live_for_train_authority() {
    use crate::tools::service::CasService;
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = crate::server::CasCore::with_daemon(root.clone(), None, None);
    let mut supervisor = Agent::new_with_role("supervisor-session".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.last_heartbeat = chrono::Utc::now()
        - chrono::Duration::seconds(crate::factory_supervisor_overlap::SUPERVISOR_LIVE_SECS + 120);
    let agents = core.open_agent_store().unwrap();
    agents.register(&supervisor).unwrap();
    agents.update(&supervisor).unwrap();
    core.bind_agent_identity(supervisor.id.clone(), crate::server::AgentIdentitySource::ServerInternal).unwrap();
    assert!(!crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()), "fixture heartbeat must be stale");

    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();

    assert!(crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()),
        "an MCP call from the registered supervisor must refresh the heartbeat train authority reads");

    // cas-f9c2: whoami reports the stored status (active) while the heartbeat
    // aged past the window during a long CI wait. The first call after it is a
    // merge, whose handler runs G-113 at once: the caller is live by then.
    let mut waited = agents.get(&supervisor.id).unwrap();
    waited.last_heartbeat = supervisor.last_heartbeat;
    agents.update(&waited).unwrap();
    assert!(agents.get(&supervisor.id).unwrap().is_alive() && !crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()));
    service.inner.worker_mcp_activity.lock().unwrap().last_heartbeat_at = None;
    let merge = serde_json::json!({"action": "worktree_merge"});
    let (in_handler, id) = (agents.clone(), supervisor.id.clone());
    service.call_with_deadline_and_grace("factory", merge.as_object(), std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5), async move {
            assert!(crate::supervisor_notices::is_live(&in_handler.get(&id).unwrap()),
                "G-113 refused a supervisor whoami reports active");
            Ok(rmcp::model::CallToolResult::success(vec![]))
        }).await.unwrap();

    // The ID registered again at a later epoch is a successor: a call on the
    // old core is no proof of its life.
    let mut successor = agents.get(&supervisor.id).unwrap();
    successor.registered_at += chrono::Duration::seconds(1);
    successor.last_heartbeat = supervisor.last_heartbeat;
    agents.update(&successor).unwrap();
    service.inner.worker_mcp_activity.lock().unwrap().last_heartbeat_at = None;
    service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
    assert!(!crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()),
        "an old core's call refreshed its successor's heartbeat");
}

#[tokio::test]
async fn batch_close_failure_is_recorded_on_every_delivery_cas_343c() {
    use crate::server::CasCore;
    use crate::tools::service::{CasService, mutation_receipt};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    let tasks = core.open_task_store().unwrap();
    for id in ["cas-batch-a", "cas-batch-b"] {
        tasks.add(&cas_types::Task::new(id.into(), "held delivery".into())).unwrap();
    }
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action":"batch_receipt", "task_ids":["cas-batch-a", "cas-batch-b", "cas-batch-a"]});
    let receipt = mutation_receipt::Receipt::new("verification", "batch_receipt", None);
    let handler = tokio::spawn(async {
        Err(rmcp::ErrorData { code: rmcp::model::ErrorCode::INTERNAL_ERROR,
            message: "committed selector failed".into(), data: None })
    });
    service.record_post_commit_outcome(handler, receipt, arguments.as_object(), std::time::Instant::now()).await.unwrap();
    for id in ["cas-batch-a", "cas-batch-b"] {
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, cas_types::TaskStatus::Open);
        assert!(task.notes.contains("POST_COMMIT_OUTCOME") && task.notes.contains("committed selector failed"), "{}", task.notes);
        assert_eq!(task.notes.matches("POST_COMMIT_OUTCOME").count(), 1);
    }
}

#[test]
fn late_close_summary_keeps_one_bounded_line_cas_3b81() {
    let long = format!("Closed task: cas-x - {}\nsecond line", "y".repeat(400));
    let joined = Ok(Ok(rmcp::model::CallToolResult::success(vec![
        rmcp::model::ContentBlock::text(long),
    ])));
    let summary = super::late_close_summary(&joined);
    assert!(summary.starts_with("Closed task: cas-x"), "{summary}");
    assert!(!summary.contains("second line"), "{summary}");
    assert_eq!(summary.chars().count(), 301, "{summary}");
}

#[tokio::test]
async fn slow_factory_context_preserves_result_and_retains_late_mail_cas_e4a8() {
    use crate::server::CasCore;
    use crate::tools::service::CasService;
    let temp = tempfile::tempdir().unwrap();
    let service = CasService::new(
        CasCore::with_daemon(temp.path().to_path_buf(), None, None),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    *service.factory_context.lock().await = Some(tokio::spawn(async move { rx.await.ok() }));
    let result = service
        .append_factory_context_with_budget(
            Ok(CasCore::success("notification_id: 42")),
            std::time::Duration::from_millis(10),
        )
        .await
        .unwrap();
    assert_eq!(result.content.len(), 1);
    assert!(
        service.factory_context.lock().await.is_some(),
        "late mail must remain reachable"
    );
    tx.send("late mail".into()).unwrap();
    let result = service
        .append_factory_context_with_budget(
            Ok(CasCore::success("next result")),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(result.content.len(), 2);
    assert!(
        serde_json::to_string(&result)
            .unwrap()
            .contains("late mail")
    );
    assert!(
        service.factory_context.lock().await.is_none(),
        "delivered once"
    );
}

#[test]
fn claude_tool_use_id_reads_call_meta_cas_badb() {
    let meta: rmcp::model::MetaObject =
        serde_json::from_value(serde_json::json!({"claudecode/toolUseId": "toolu_1"})).unwrap();
    assert_eq!(super::claude_tool_use_id(Some(&meta)).as_deref(), Some("toolu_1"));
    assert_eq!(super::claude_tool_use_id(None), None);
    let empty: rmcp::model::MetaObject = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(super::claude_tool_use_id(Some(&empty)), None);
}

#[test]
fn timeout_backstop_never_treats_task_close_as_read_only() {
    assert!(potentially_mutating_call("task", "close"));
    assert!(!potentially_mutating_call("task", "show"));
    assert!(potentially_mutating_call("unknown_future_tool", "anything"));
    for action in ["observe", "retrieval_feedback", "entity_extract", "future_action"] {
        assert!(potentially_mutating_call("search", action), "{action}");
    }
}

/// cas-b538: these server instructions and the worker launch contract name
/// one tool list per role. Each surface's list is read back from its
/// rendered text, in order.
#[test]
fn every_surface_names_the_same_role_tool_lists() {
    use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};
    let prefixed = |text: &str, prefix: &str| -> Vec<String> {
        text.split(prefix)
            .skip(1)
            .map(|rest| rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect())
            .collect()
    };

    let contract = cas_pty::claude_worker_contract("worker-a");
    let load = contract.split(" Load ").nth(1).and_then(|rest| rest.split(';').next()).unwrap_or_default();
    assert_eq!(prefixed(load, "mcp__cas__"), WORKER_TOOLS, "{contract}");

    let instructions = super::server_instructions();
    let listed = |segment: &str| -> Vec<String> {
        segment.split([',', ' ']).filter(|word| !word.is_empty() && *word != "and").map(str::to_string).collect()
    };
    let worker = instructions.split(" load ").nth(1).and_then(|rest| rest.split(" together").next()).unwrap_or_default();
    let added = instructions.split("supervisors add ").nth(1).map(|rest| rest.trim_end_matches('.')).unwrap_or_default();
    assert_eq!(listed(worker), WORKER_TOOLS, "{instructions}");
    assert_eq!([listed(worker), listed(added)].concat(), SUPERVISOR_TOOLS, "{instructions}");

    // No published tool description sends agents to a Grep tool they lack.
    let grep_tool = regex::Regex::new(r"\bGrep\b").unwrap();
    for tool in crate::tools::service::CasService::tool_definitions_for_build() {
        let description = tool.description.as_deref().unwrap_or_default();
        assert!(!grep_tool.is_match(description), "{}: {description}", tool.name);
    }
}
