use super::potentially_mutating_call;

#[cfg(unix)]
#[tokio::test]
async fn worker_catalog_readiness_survives_sibling_front_exit_cas_a43b() {
    use crate::factory_tools_ready::{FRONT_PID_ENV, await_launch_listing, await_listing, path_for_test, tools_listed};
    use crate::mcp::{CasCore, CasService, daemon::pid_alive};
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
    use crate::mcp::server::{AgentIdentitySource, CasCore};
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
    use crate::mcp::server::{AgentIdentitySource, CasCore};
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
    use crate::mcp::server::{AgentIdentitySource, CasCore};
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
    use crate::mcp::server::{CasCore, AgentIdentitySource};
    use crate::mcp::tools::service::CasService;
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
    use crate::mcp::server::{CasCore, AgentIdentitySource};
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
    use crate::mcp::server::{CasCore, AgentIdentitySource};
    use crate::mcp::tools::service::CasService;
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
    use crate::mcp::tools::service::CasService;
    use rmcp::model::CallToolResult;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    let worker = cas_types::Agent::new_with_role("worker-session".into(), "worker".into(), cas_types::AgentRole::Worker);
    core.open_agent_store().unwrap().register(&worker).unwrap();
    core.bind_agent_identity(worker.id.clone(), crate::mcp::server::AgentIdentitySource::ServerInternal).unwrap();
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
    use crate::mcp::tools::service::CasService;
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
    let mut supervisor = Agent::new_with_role("supervisor-session".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.last_heartbeat = chrono::Utc::now()
        - chrono::Duration::seconds(crate::factory_supervisor_overlap::SUPERVISOR_LIVE_SECS + 120);
    let agents = core.open_agent_store().unwrap();
    agents.register(&supervisor).unwrap();
    agents.update(&supervisor).unwrap();
    core.bind_agent_identity(supervisor.id.clone(), crate::mcp::server::AgentIdentitySource::ServerInternal).unwrap();
    assert!(!crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()), "fixture heartbeat must be stale");

    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();

    assert!(crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()),
        "an MCP call from the registered supervisor must refresh the heartbeat train authority reads");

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

fn result_text(result: &rmcp::model::CallToolResult) -> String {
    serde_json::to_string(result).unwrap()
}

/// cas-b1dd: a note append commits, then post-commit work stalls. The
/// caller is answered COMMITTED (a success, no retry invited) once the
/// grace elapses, well inside the budget; the stalled work is not dropped
/// and finishes in the background; the note exists exactly once.
#[tokio::test]
async fn stalled_post_commit_work_after_a_note_answers_committed_and_keeps_running_cas_b1dd() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use rmcp::handler::server::wrapper::Parameters;
    use std::sync::atomic::{AtomicBool, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    tasks
        .add(&crate::types::Task::new("cas-note".into(), "existing".into()))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action":"notes", "id":"cas-note", "notes":"progress after the commit"});
    let finished = std::sync::Arc::new(AtomicBool::new(false));
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let done = finished.clone();
    let call = async move {
        let result = sender.task(Parameters(request)).await;
        // Post-commit work that outlives the grace (a blocked lock, the network).
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        done.store(true, Ordering::SeqCst);
        result
    };
    let started = std::time::Instant::now();
    let answered = service
        .call_with_deadline_and_grace(
            "task",
            arguments.as_object(),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_millis(50),
            call,
        )
        .await
        .expect("a committed note is a success, not a tool error");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "answered within the grace, not the 10s budget");
    let text = result_text(&answered);
    assert_eq!(answered.is_error, Some(false));
    assert!(text.contains("cas-note"), "{text}");

    assert!(!finished.load(Ordering::SeqCst), "answered while post-commit work was still running");
    for _ in 0..50 {
        if finished.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(finished.load(Ordering::SeqCst), "post-commit work kept running after the answer");
    let notes = tasks.get("cas-note").unwrap().notes;
    assert_eq!(notes.matches("progress after the commit").count(), 1, "{notes}");
}

/// cas-b1dd: the terminal mark belongs to the close's Closed write. A
/// close that commits and then stalls is answered COMMITTED within the
/// grace, and the task is Closed exactly once.
#[tokio::test]
async fn stalled_post_commit_work_after_a_close_answers_committed_once_cas_b1dd() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use rmcp::handler::server::wrapper::Parameters;
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[verification]\nenabled = false\n").unwrap();
    let core = CasCore::with_daemon(cas_root, None, None);
    let tasks = core.open_task_store().unwrap();
    let mut task = crate::types::Task::new("cas-done".into(), "planning chore".into());
    task.task_type = crate::types::TaskType::Chore;
    task.status = crate::types::TaskStatus::InProgress;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.com/runbook".into());
    tasks.add(&task).unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );

    // The close commits its Closed write, then its post-commit work stalls past the grace.
    let arguments = serde_json::json!({"action":"close", "id":"cas-done", "reason":"runbook updated"});
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let close = async move {
        let result = sender.task(Parameters(request)).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        result
    };
    let answered = service
        .call_with_deadline_and_grace(
            "task",
            arguments.as_object(),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_millis(50),
            close,
        )
        .await;
    let closed = tasks.get("cas-done").unwrap();
    if closed.status == crate::types::TaskStatus::Closed {
        let text = result_text(&answered.expect("a committed close is a success"));
        assert!(text.contains("cas-done"), "{text}");
        assert_eq!(closed.notes.matches("Closed: runbook updated").count(), 1, "{}", closed.notes);
    } else {
        // A close the gates refused never committed its Closed write, so
        // nothing may claim COMMITTED.
        let text = match &answered {
            Ok(result) => result_text(result),
            Err(error) => error.message.to_string(),
        };
        assert!(!text.contains("COMMITTED"), "{text}");
        panic!("fixture close was refused, so the close path was not exercised: {text}");
    }
}

const SPAWN_FIXTURE_SESSION: &str = "spawn-receipt-fixture";

fn task_scoped_spawn_fixture(
    env: &mut crate::test_env_guard::TestEnvGuard,
    task_id: &str,
) -> (tempfile::TempDir, std::path::PathBuf, crate::mcp::CasService) {
    use crate::mcp::{CasCore, CasService};

    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", SPAWN_FIXTURE_SESSION);
    env.set("CAS_FACTORY_SESSION", SPAWN_FIXTURE_SESSION);
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let temp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args)
            .current_dir(temp.path()).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
        "commit", "--allow-empty", "-m", "fixture"]);
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    tasks.add(&cas_types::Task::new(task_id.into(), "Spawn receipt fixture".into())).unwrap();
    let service = CasService::new(CasCore::with_daemon(root.clone(), None, None),
        #[cfg(feature = "mcp-proxy")] None);
    (temp, root, service)
}

#[tokio::test]
async fn host_operations_spawn_routes_to_operator_before_queueing() {
    use rmcp::model::ErrorCode;
    use serde_json::json;
    use std::time::Duration;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let task_id = "cas-host-operations";
    let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = tasks.get(task_id).unwrap();
    task.labels.push("host-operations".into());
    tasks.update(&task).unwrap();

    let request = serde_json::from_value(json!({
        "action": "spawn_workers", "task_id": task_id, "cli": "codex",
        "isolate": true, "force": true,
    })).unwrap();
    let refusal = service.factory_with_budget_for_testing(
        request, Duration::from_secs(5), Duration::ZERO,
    ).await.unwrap_err();
    assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(refusal.data.unwrap(), json!({
        "error_code": "host_operations_handoff", "task_id": task_id,
    }));
    assert!(crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap().is_empty());
    let task = tasks.get(task_id).unwrap();
    assert_eq!(task.status, cas_types::TaskStatus::Open);
    assert!(task.assignee.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn isolated_spawn_deadline_reconciles_one_queue_admission_cas_b5f3() {
    use rmcp::model::ErrorCode;
    use serde_json::{Value, json};
    use std::time::Duration;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let task_id = "cas-spawn-receipt";
    let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
    let tasks = crate::store::open_task_store(&root).unwrap();
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let request = |count| serde_json::from_value(json!({
        "action": "spawn_workers", "count": count, "isolate": true,
        "task_id": task_id, "cli": "grok"
    })).unwrap();

    let refused = service.factory_with_budget_for_testing(
        request(2), Duration::from_secs(5), Duration::ZERO).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
    let mut receipts = std::fs::read_dir(root.join("spawn-receipts")).unwrap();
    let refusal = serde_json::from_slice::<Value>(
        &std::fs::read(receipts.next().unwrap().unwrap().path()).unwrap(),
    ).unwrap();
    assert!(receipts.next().is_none());
    assert_eq!(refusal["mutation_outcome"], "NOT_ADMITTED");
    assert_eq!(refusal["result"]["error"], json!(refused));
    assert!(queue.peek(10).unwrap().is_empty());

    let read = |path: &std::path::Path| {
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()
    };
    let completed = async |answer: &Value| {
        let receipt_id = answer["receipt_id"].as_str().expect("receipt ID");
        let path = std::path::Path::new(answer["receipt_path"].as_str().expect("receipt path"));
        assert!(path.starts_with(&root));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let outcome = read(path);
                assert_eq!(outcome["receipt_id"], receipt_id);
                if outcome["state"] == "completed" {
                    break outcome;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("spawn receipt must reach its final state")
    };

    let writer = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let result = service.factory_with_budget_for_testing(
        request(1), Duration::from_millis(120), Duration::ZERO).await;
    let retry = service.factory_with_budget_for_testing(
        request(1), Duration::from_millis(120), Duration::ZERO).await;
    let pending_rows: i64 = writer.query_row("SELECT count(*) FROM spawn_queue", [], |row| row.get(0)).unwrap();
    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(pending_rows, 0);
    let answer = result.expect("deadline must return a durable spawn continuation");
    let answer = answer.structured_content.expect("structured continuation");
    assert_eq!(answer["mutation_outcome"], "IN_PROGRESS");
    let retry = retry.unwrap().structured_content.unwrap();
    assert_eq!(retry["receipt_id"], answer["receipt_id"]);
    let outcome = completed(&answer).await;
    assert_eq!(outcome["mutation_outcome"], "COMMITTED", "{outcome}");
    let admitted = queue.peek(10).unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(outcome["request_id"], admitted[0].id);
    assert_eq!(admitted[0].count, Some(1));
    assert!(admitted[0].isolate);
    assert_eq!(admitted[0].task_id.as_deref(), Some(task_id));
    assert_eq!(read(answer["receipt_path"].as_str().unwrap().as_ref()), outcome);
    let settled = service.factory_with_budget_for_testing(
        request(1), Duration::from_secs(5), Duration::ZERO).await.unwrap().structured_content.unwrap();
    assert_eq!(settled["request_id"], outcome["request_id"]);
    assert_eq!(queue.peek(10).unwrap().len(), 1);
    assert_eq!(tasks.get(task_id).unwrap().status, cas_types::TaskStatus::Open);

    let mut abnormal_request: cas_mcp::types::CoordinationRequest = request(1);
    abnormal_request.request_id = Some(uuid::Uuid::new_v4().to_string());
    let arguments = serde_json::to_value(abnormal_request).unwrap();
    let (release, wait) = tokio::sync::oneshot::channel();
    let (capture, original) = tokio::sync::oneshot::channel();
    let answer = service.call_with_deadline(
        "factory", arguments.as_object(), Duration::from_millis(120), async move {
            let error = super::super::panic_catch::dispatch_with_catch("factory", async move {
                wait.await.unwrap();
                panic!("spawn receipt fixture panic");
            }).await.unwrap_err();
            capture.send(json!(&error)).unwrap();
            Err(error)
        },
    ).await.unwrap().structured_content.unwrap();
    assert_eq!(answer["mutation_outcome"], "IN_PROGRESS");
    release.send(()).unwrap();
    let abnormal = completed(&answer).await;
    assert!(abnormal["request_id"].is_null());
    assert_eq!(abnormal["result"]["error"]["code"], json!(ErrorCode::INTERNAL_ERROR));
    assert_eq!(abnormal["result"]["error"], original.await.unwrap());
    assert_eq!(abnormal["mutation_outcome"], "UNKNOWN", "{abnormal}");
    assert_eq!(queue.peek(10).unwrap().len(), 1);

    let mut deliberate: cas_mcp::types::CoordinationRequest = request(1);
    deliberate.request_id = Some(uuid::Uuid::new_v4().to_string());
    let refused = service.factory_with_budget_for_testing(
        deliberate, Duration::from_secs(5), Duration::ZERO).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::INVALID_REQUEST);
    assert_eq!(queue.peek(10).unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_scoped_spawn_can_restaff_after_shutdown_cas_3a51() {
    use crate::mcp::tools::Application;
    use cas_store::{SpawnLifecycleState, SpawnRequest};
    use std::time::Duration;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let task_id = "cas-restaff";
    let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let spawn = async || {
        let request = serde_json::from_value(serde_json::json!({
            "action":"spawn_workers", "isolate":true, "task_id":task_id, "cli":"grok"
        })).unwrap();
        let answer = service
            .factory_with_budget_for_testing(request, Duration::from_secs(5), Duration::ZERO)
            .await.unwrap();
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        tokio::time::timeout(Duration::from_secs(10), service.tool_work.wait_idle())
            .await.unwrap();
        answer
    };

    spawn().await;
    let [admitted]: [SpawnRequest; 1] = queue.poll(SPAWN_FIXTURE_SESSION, 10).unwrap().try_into().unwrap();
    let worker = &admitted.worker_names[0];
    queue.record_spawn_state(admitted.id, SpawnLifecycleState::Launched, Some(worker), None).unwrap();
    assert_eq!(spawn().await.structured_content.unwrap()["request_id"], admitted.id);
    assert!(queue.peek(10).unwrap().is_empty());

    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut agent = cas_types::Agent::new_with_role("registered-worker".into(), worker.clone(), cas_types::AgentRole::Worker);
    agent.agent_type = cas_types::AgentType::Worker;
    agent.factory_session = Some(SPAWN_FIXTURE_SESSION.into());
    agents.register(&agent).unwrap();
    Application::assign_worker(&root, task_id, worker);
    queue.record_spawn_state(admitted.id, SpawnLifecycleState::Registered, Some(worker), None).unwrap();

    agents.unregister(&agent.id).unwrap();
    assert_eq!(Application::settle_shutdown(&root, agents.as_ref(), &agent), 1);

    spawn().await;
    let [queued]: [SpawnRequest; 1] = queue.peek(10).unwrap().try_into().unwrap();
    assert_ne!(queued.id, admitted.id);
    assert_eq!(queued.task_id.as_deref(), Some(task_id));
}

#[tokio::test]
async fn message_timeout_after_commit_reports_notification_id_cas_e4a8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", "timeout-supervisor");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    core.register_agent("timeout-sender".into(), "timeout-supervisor".into(), None)
        .unwrap();
    // Unknown targets are refused before enqueue (cas-a19b). This
    // post-commit timeout fixture needs a routable local recipient.
    crate::store::open_agent_store(&core.cas_root)
        .unwrap()
        .register(&crate::types::Agent::new(
            "timeout-recipient-id".into(),
            "timeout-recipient".into(),
        ))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({
        "action": "message", "target": "timeout-recipient",
        "summary": "committed before slow handoff", "message": "durable message"
    });
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let call = async move {
        sender.coordination(Parameters(request)).await.unwrap();
        // Simulate post-commit work that outlives the response budget.
        std::future::pending::<Result<rmcp::model::CallToolResult, rmcp::ErrorData>>().await
    };
    let started = std::time::Instant::now();
    let error = service
        .call_with_deadline(
            "coordination",
            arguments.as_object(),
            std::time::Duration::from_millis(50),
            call,
        )
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "post-commit work blocked response"
    );
    let rows = crate::store::open_prompt_queue_store(&service.inner.cas_root)
        .unwrap()
        .peek_all(10)
        .unwrap();
    let row = rows
        .iter()
        .find(|row| row.target == "timeout-recipient")
        .unwrap();
    let outcome = error.message.to_string();
    assert_eq!(
        error.data.as_ref().unwrap()["mutation_outcome"],
        "COMMITTED"
    );
    assert_eq!(error.data.as_ref().unwrap()["notification_id"], row.id);
}

/// GH #2187: a send whose enqueue is delayed past the response deadline
/// returns a continuation id instead of a bare UNKNOWN. message_status on
/// that id reports the send as still running, then as committed with the
/// one notification it wrote, so the caller never has to resend.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_send_deadline_is_reconciled_by_continuation_id_cas_cd0f() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", "slow-sender");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.register_agent("slow-sender-id".into(), "slow-sender".into(), None).unwrap();
    crate::store::open_agent_store(&root).unwrap()
        .register(&crate::types::Agent::new("slow-recipient-id".into(), "slow-recipient".into()))
        .unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({
        "action": "message", "target": "slow-recipient",
        "summary": "handoff", "message": "durable handoff",
    });
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let (resume, blocked) = std::sync::mpsc::channel::<()>();
    let sender = service.clone();
    let future = async move {
        mutation_receipt::run_on_blocking_pool(async move {
            blocked.recv().unwrap();
            sender.coordination(Parameters(request)).await
        }).await.unwrap()
    };
    let error = service.call_with_deadline("coordination", arguments.as_object(),
        std::time::Duration::from_millis(50), future).await.unwrap_err();
    let data = error.data.unwrap();
    let status = |service: CasService, id: String| async move {
        let request = serde_json::from_value(serde_json::json!({"action": "message_status", "id": id})).unwrap();
        service.coordination(Parameters(request)).await.unwrap().structured_content.unwrap()
    };
    // Dropping `resume` on a failed assertion releases the blocked handler.
    let continuation = data["continuation_id"].as_str().map(str::to_string)
        .expect("an uncertain send must name its continuation");
    assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
    assert_eq!(status(service.clone(), continuation.clone()).await["mutation_outcome"], "IN_PROGRESS");
    resume.send(()).unwrap();

    service.tool_work.wait_idle().await;
    let settled = status(service.clone(), continuation.clone()).await;
    let rows: Vec<_> = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
        .into_iter().filter(|row| row.target == "slow-recipient").collect();
    assert_eq!(rows.len(), 1, "the send is delivered at most once");
    assert_eq!(settled["mutation_outcome"], "COMMITTED");
    assert_eq!(settled["notification_id"], rows[0].id);
}

/// cas-cd0f review: a send that finishes after its deadline is reported
/// NOT_COMMITTED (safe to resend) only when it errored without recording a
/// write. A success without a receipt was reported safe to resend, which
/// invited a duplicate; a write followed by a failure is still committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_send_outcome_needs_a_recorded_write_cas_cd0f() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", "slow-sender");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.register_agent("slow-sender-id".into(), "slow-sender".into(), None).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action": "message", "target": "peer", "summary": "s", "message": "m"});
    for (wrote, errored, expected) in [(false, false, "UNKNOWN"), (true, true, "COMMITTED"), (false, true, "NOT_COMMITTED")] {
        let (resume, blocked) = std::sync::mpsc::channel::<()>();
        let future = async move {
            mutation_receipt::run_on_blocking_pool(async move {
                blocked.recv().unwrap();
                if wrote { mutation_receipt::message_ref_committed("peer-outbox:7"); }
                let text = vec![rmcp::model::ContentBlock::text("sent")];
                Ok(if errored { rmcp::model::CallToolResult::error(text) } else { rmcp::model::CallToolResult::success(text) })
            }).await.unwrap()
        };
        let error = service.call_with_deadline("coordination", arguments.as_object(),
            std::time::Duration::from_millis(50), future).await.unwrap_err();
        let continuation = error.data.unwrap()["continuation_id"].as_str().unwrap().to_string();
        resume.send(()).unwrap();
        service.tool_work.wait_idle().await;
        let request = serde_json::from_value(serde_json::json!({"action": "message_status", "id": continuation})).unwrap();
        let status = service.coordination(Parameters(request)).await.unwrap().structured_content.unwrap();
        assert_eq!(status["mutation_outcome"], expected, "wrote={wrote} errored={errored}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registration_deadline_surfaces_blocked_late_commit_cas_1550() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "late-registration-owner");
    for action in ["register", "session_start"] {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.register_agent("durable-owner".into(), "late-registration-owner".into(), None).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({
            "action": action, "name": "late-registration-owner", "agent_type": "supervisor",
            "session_id": "late-harness",
        });
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let (resume, blocked) = std::sync::mpsc::channel();
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (finished, committed) = tokio::sync::oneshot::channel();
        let sender = service.clone();
        let future = async move {
            mutation_receipt::run_on_blocking_pool(async move {
                let _ = started.send(());
                blocked.recv().unwrap();
                let result = sender.coordination(Parameters(request)).await;
                let _ = finished.send(());
                result
            }).await.unwrap()
        };
        let caller = service.clone();
        let call = tokio::spawn(async move {
            caller.call_with_deadline("coordination", arguments.as_object(),
                std::time::Duration::from_millis(20), future).await
        });
        waiting.await.unwrap();
        let error = call.await.unwrap().unwrap_err();
        // Release the owned blocking handler before assertions, including
        // on the red path where abort cannot stop its pending write.
        resume.send(()).unwrap();
        committed.await.unwrap();
        service.tool_work.wait_idle().await;
        let data = error.data.unwrap();
        assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
        assert!(data["continuation_id"].as_str().is_some_and(|id| !id.is_empty()));
        let rows = crate::store::open_supervisor_queue_store(&root).unwrap()
            .poll("durable-owner", 10).unwrap();
        assert_eq!(rows.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&rows[0].payload).unwrap();
        assert_eq!(payload["kind"], "registration_outcome");
        assert_eq!(payload["context"]["continuation_id"], data["continuation_id"]);
        assert_eq!(payload["context"]["mutation_outcome"], "COMMITTED");
        assert_eq!(payload["context"]["session_id"], "late-harness");
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(crate::supervisor_notices::is_action_envelope(&prompts[0].prompt));
        assert_eq!(service.inner.open_agent_store().unwrap().list(None).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn task_create_and_notes_timeouts_confirm_only_their_write_cas_e4a8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    // Start must observe its own commit even without a notifying/syncing
    // wrapper marking the SQLite write for it (cas-d5f4).
    std::fs::write(core.cas_root.join("config.toml"), "[notifications]\nenabled=false\n").unwrap();
    let agent = crate::types::Agent::new_with_role("start-agent".into(), "start-agent".into(), crate::types::AgentRole::Standard);
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.set_agent_id_for_testing(agent.id.clone());
    let tasks = core.open_task_store().unwrap();
    tasks
        .add(&crate::types::Task::new(
            "cas-note".into(),
            "existing".into(),
        ))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    for arguments in [
        serde_json::json!({"action":"create", "title":"timeout creation", "risk":"none"}),
        serde_json::json!({"action":"notes", "id":"cas-note", "notes":"committed note"}),
        serde_json::json!({"action":"start", "id":"cas-note", "brief":true}),
    ] {
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let call = async move {
            sender.task(Parameters(request)).await.unwrap();
            std::future::pending().await
        };
        let result = service
            .call_with_deadline(
                "task",
                arguments.as_object(),
                std::time::Duration::from_millis(100),
                call,
            )
            .await;

        let data = if arguments["action"] == "start" {
            // A terminal start now acknowledges assignment acceptance.
            // Create/note deadline errors still report their own commits.
            let answer = result.unwrap();
            assert_eq!(answer.is_error, Some(false));
            let data = answer.structured_content.unwrap();
            assert_eq!(data["action"], "start");
            assert_eq!(data["task_id"], "cas-note");
            assert_eq!(data["recovery"]["kind"], "start_context");
            data
        } else {
            result.unwrap_err().data.unwrap()
        };
        assert_eq!(data["mutation_outcome"], "COMMITTED");
    }
    assert_eq!(tasks.list(None).unwrap().len(), 2);
    assert_eq!(tasks.get("cas-note").unwrap().status, crate::types::TaskStatus::InProgress);
    assert!(
        tasks
            .get("cas-note")
            .unwrap()
            .notes
            .contains("committed note")
    );
}

/// cas-3937: a worktree_merge whose merge and push committed, followed
/// by a slow phase (the close gate and verifier dispatch), reports the
/// merged commit and push state: COMMITTED at the deadline, and an early
/// success once the post-commit grace runs out. Never UNKNOWN.
#[tokio::test]
async fn a_committed_merge_with_a_slow_close_reports_its_outcome_cas_3937() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.open_task_store().unwrap().add(&crate::types::Task::new(
        "cas-3fb4".into(), "published merge".into())).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action":"worktree_merge", "id":"sharp-cobra-83", "task_id":"cas-3fb4"});
    for (budget, grace) in [
        (std::time::Duration::from_secs(1), std::time::Duration::from_secs(30)),
        (std::time::Duration::from_secs(30), std::time::Duration::from_millis(50)),
    ] {
        let (resume, held) = tokio::sync::oneshot::channel();
        let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
            budget, grace, async move {
                super::super::mutation_receipt::merge_committed("4dd898a71", "epic/v57", "pushed to origin");
                held.await.unwrap();
                Ok(rmcp::model::CallToolResult::success(vec![]))
            }).await;
        let published = answer.as_ref().ok().and_then(|result| result.structured_content.as_ref())
            .and_then(|data| data["receipt_path"].as_str()).and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        resume.send(()).unwrap();
        service.tool_work.wait_idle().await;
        let answered = answer.expect("published merge must return its receipt");
        assert_eq!(answered.structured_content.as_ref().unwrap()["mutation_outcome"], "COMMITTED");
        assert_eq!(answered.structured_content.as_ref().unwrap()["state"], "merged");
        let published = published.expect("publication must be persisted while close is waiting");
        assert_eq!(published["state"], "merged");
        assert_eq!(published["mutation_outcome"], "COMMITTED");
        assert!(published["commit"].as_str().unwrap().contains("4dd898a71"));
    }
}

/// The real receipt handler must release its response budget once its
/// immutable verdict exists, even while subsequent close work is held.
#[tokio::test(start_paused = true)]
async fn batch_receipt_returns_committed_before_slow_followup_cas_343c() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='batch-response'\n[qa]\nmode='batch'\n").unwrap();
    let git = |args: &[&str]| {
        let out = crate::bounded_process::Command::new("git").args(args).current_dir(repo)
            .env("GIT_AUTHOR_NAME", "implementer").env("GIT_AUTHOR_EMAIL", "impl@example.test")
            .env("GIT_COMMITTER_NAME", "implementer").env("GIT_COMMITTER_EMAIL", "impl@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "delivery").unwrap();
    git(&["add", "README.md"]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "delivery"]);
    let head = git(&["rev-parse", "HEAD"]);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let tasks = core.open_task_store().unwrap();
    for id in ["cas-batch-a", "cas-batch-b"] {
        let mut task = cas_types::Task::new(id.into(), "receipt delivery".into());
        task.assignee = Some("implementer".into());
        task.origin_project = Some("batch-response".into());
        task.deliverables.factory_branch_anchor = Some(head.clone());
        tasks.add(&task).unwrap();
    }
    let supervisor = cas_types::Agent::new_with_role("batch-recorder".into(), "batch-recorder".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id);
    let ledger = repo.join("LEDGER.md");
    std::fs::write(&ledger, crate::qa_ledger::scaffold_with_coverage(
        &tasks.get("cas-batch-a").unwrap(), &[], &head, &["cas-batch-a".into(), "cas-batch-b".into()])).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    let context = crate::artifacts::PublishContext {
        store: &artifacts,
        roots: crate::artifacts::paths::PublishRoots::new(&root, &repo.join("artifacts"), "cas-batch-a"),
        task_id: "cas-batch-a".into(), cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact.id;
    let arguments = serde_json::json!({"action":"batch_receipt", "verification_type":"task",
        "task_ids":["cas-batch-a","cas-batch-b"], "staging_sha":head,
        "ledger_artifact_id":artifact, "ledger_path":ledger, "ledger_author":"independent-reviewer"});
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let sender = service.clone();
    let (release, held) = tokio::sync::oneshot::channel();
    let (finished, continued) = tokio::sync::oneshot::channel();
    let started = tokio::time::Instant::now();
    let answered = service.call_with_deadline_and_grace(
        "verification", arguments.as_object(), std::time::Duration::from_secs(7200),
        std::time::Duration::from_secs(3600), async move {
            let recorded = sender.verification(Parameters(request)).await?;
            held.await.unwrap();
            finished.send(()).unwrap();
            Ok(recorded)
        }).await.expect("the persisted batch must answer before its held continuation");
    // Not a wall-clock bound: the caller's grace is an hour, so only the batch
    // receipt's own short grace can answer in under half of it, however slow
    // the git and store work before the commit runs on a loaded host.
    assert!(started.elapsed() < std::time::Duration::from_secs(1800), "receipt waited on the caller's grace");
    let text = format!("{answered:?}");
    let receipts = cas_store::list_qa_batch_receipts(&root, "batch-response").unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(answered.is_error, Some(false));
    assert!(text.contains(&receipts[0].id), "{text}");
    assert_eq!(receipts[0].task_heads.len(), 2);
    release.send(()).unwrap();
    continued.await.expect("post-commit work must survive the early answer");
}

#[tokio::test(start_paused = true)]
async fn verification_add_answers_after_verdict_commit_while_merge_continues() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let task = cas_types::Task::new("cas-add-response".into(), "review".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let arguments = serde_json::json!({"action":"add", "task_id":task.id});
    let request = async {
        super::super::mutation_receipt::verification_add_committed(
            "cas-add-response", "ver-recorded",
        );
        let _phase = super::super::mutation_receipt::phase("verification_auto_merge");
        std::future::pending::<super::ToolResult>().await
    };
    let answered = service.call_with_deadline_and_grace(
        "verification",
        arguments.as_object(),
        std::time::Duration::from_secs(55),
        super::response_grace("verification", arguments.as_object()),
        request,
    ).await.expect("a committed verdict must answer before its merge finishes");
    let text = format!("{answered:?}");
    assert_eq!(answered.is_error, Some(false));
    assert!(text.contains("COMMITTED:"), "{text}");
    assert!(text.contains("verification_auto_merge="), "{text}");
}

#[tokio::test]
async fn batch_close_failure_is_recorded_on_every_delivery_cas_343c() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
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

/// Whole-close response budget spans preflight, evidence sync and follow-up.
/// A retained execution has a durable identity, not a transport failure.
#[tokio::test]
async fn close_deadline_after_an_intermediate_write_reports_in_progress_cas_24d8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let service = CasService::new(
        CasCore::with_daemon(temp.path().join(".cas"), None, None),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    std::fs::create_dir_all(&service.inner.cas_root).unwrap();
    let tasks = service.inner.open_task_store().unwrap();
    for (id, phase, intermediate, committed) in [
        ("cas-preflight", "preflight", false, false),
        ("cas-evidence", "close_gates", true, false),
        ("cas-followup", "close_gates", true, true),
        ("cas-proof", "G-56", true, false),
    ] {
        tasks.add(&crate::types::Task::new(id.into(), "slow close".into())).unwrap();
        let arguments = serde_json::json!({"action":"close", "id":id});
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = calls.clone();
        let store = tasks.clone();
        let (release, held) = tokio::sync::oneshot::channel();
        let outcome = serde_json::json!({"task_id":id, "status":"awaiting_merge"}).to_string();
        let supplied_outcome = outcome.clone();
        let refusal = serde_json::json!({"code":"MERGE_REQUIRED", "task_id":id}).to_string();
        let supplied_refusal = refusal.clone();
        let answer = service.call_with_deadline(
            "task", arguments.as_object(), std::time::Duration::from_millis(20), async move {
                started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _phase = mutation_receipt::phase(phase);
                if intermediate { mutation_receipt::task_committed(id); }
                if committed {
                    let mut task = store.get(id).unwrap();
                    task.status = crate::types::TaskStatus::AwaitingMerge;
                    store.update(&task).unwrap();
                    mutation_receipt::task_disposition_committed(id, &supplied_outcome);
                }
                held.await.unwrap();
                if !committed && mutation_receipt::current().unwrap().close_gate_timeout.get().is_none() {
                    let mut task = store.get(id).unwrap();
                    task.status = crate::types::TaskStatus::AwaitingMerge;
                    store.update(&task).unwrap();
                    mutation_receipt::task_disposition_committed(id, &supplied_outcome);
                }
                // Older parks returned this error even after committing.
                Ok(CasCore::tool_error(supplied_refusal))
            },
        ).await.expect("retained close must return a normal tool result");
        if phase == "G-56" {
            assert_eq!(answer.is_error, Some(true), "{answer:?}");
            assert!(crate::gates::codes_in(answer.content[0].as_text().unwrap().text.as_str()).contains(&"G-56"));
            assert!(answer.structured_content.is_none());
            release.send(()).unwrap();
            service.tool_work.wait_idle().await;
            assert_eq!(tasks.get(id).unwrap().status, crate::types::TaskStatus::Open);
            continue;
        }
        assert_eq!(answer.is_error, Some(false));
        let data = answer.structured_content.unwrap();
        assert_eq!(data["mutation_outcome"], if committed { "COMMITTED" } else { "IN_PROGRESS" });
        assert_eq!(data["task_id"], id);
        let continuation = data["continuation_id"].as_str().unwrap();
        uuid::Uuid::parse_str(continuation).unwrap();
        let journal = service.inner.cas_root.join("close-continuations").join(format!("{continuation}.json"));
        let pending: serde_json::Value = serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        assert_eq!(pending["id"], continuation);
        assert_eq!(pending["task_id"], id);
        assert!(pending["note"].is_null());
        assert_eq!(tasks.get(id).unwrap().status, if committed {
            crate::types::TaskStatus::AwaitingMerge
        } else { crate::types::TaskStatus::Open });
        release.send(()).unwrap();
        service.tool_work.wait_idle().await;
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, crate::types::TaskStatus::AwaitingMerge);
        assert_eq!(task.notes.matches(&format!("CLOSE_OUTCOME: continuation={continuation}")).count(), 1);
        // Exact caller payloads identify the original committed disposition.
        assert!(task.notes.contains(&outcome), "{}", task.notes);
        assert!(!task.notes.contains(&refusal), "{}", task.notes);
        assert!(!journal.exists());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    for (id, status, disposition) in [
        ("cas-closed", crate::types::TaskStatus::Closed, "closed"),
        ("cas-parked", crate::types::TaskStatus::AwaitingMerge, "parked awaiting_merge"),
    ] {
        let task = crate::types::Task::new(id.into(), "checked disposition".into());
        tasks.add(&task).unwrap();
        let arguments = serde_json::json!({"action":"close", "id":id});
        let (resume, held) = tokio::sync::oneshot::channel();
        let (finished, continued) = tokio::sync::oneshot::channel();
        let store = tasks.clone();
        let started = tokio::time::Instant::now();
        tokio::time::pause();
        let answer = service.call_with_deadline_and_grace(
            "task", arguments.as_object(), std::time::Duration::from_secs(55),
            super::response_grace("task", arguments.as_object()), async move {
                let mut task = store.get(id).unwrap();
                task.status = status;
                store.update(&task).unwrap();
                super::super::mutation_receipt::task_disposition_committed(id, disposition);
                held.await.unwrap();
                finished.send(()).unwrap();
                Ok(rmcp::model::CallToolResult::success(vec![]))
            },
        ).await.expect("a durable disposition answers before held follow-up");
        let elapsed = started.elapsed();
        tokio::time::resume();
        assert_eq!(answer.is_error, Some(false));
        let data = answer.structured_content.unwrap();
        assert_eq!(data["mutation_outcome"], "COMMITTED");
        assert_eq!(data["task_id"], id);
        uuid::Uuid::parse_str(data["continuation_id"].as_str().unwrap()).unwrap();

        assert!(elapsed < std::time::Duration::from_secs(1), "committed close waited {elapsed:?}");
        assert_eq!(tasks.get(id).unwrap().status, status);
        resume.send(()).unwrap();
        continued.await.unwrap();
    }
}

/// cas-3fc8: after a merge's early COMMITTED answer, the task note says
/// what its close concluded ("not eligible" rather than a blank) and,
/// when the merge itself then fails, that failure too.
#[tokio::test]
async fn post_commit_note_names_an_ineligible_close_and_a_later_merge_failure_cas_3fc8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    tasks.add(&crate::types::Task::new("cas-merged".into(), "merged".into())).unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action": "worktree_merge", "id": "wt", "task_id": "cas-merged"});
    let merge = async {
        super::super::mutation_receipt::merge_committed("abc123", "epic/x", "pushed to origin");
        // Cassy's close found the task not eligible: its receipt is empty.
        super::super::mutation_receipt::merge_followup(
            &crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::NotEligible
                .followup("cas-merged"),
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Err(rmcp::ErrorData {
            code: rmcp::model::ErrorCode::INTERNAL_ERROR,
            message: "Failed to mark worker delivery complete: disk full".into(),
            data: None,
        })
    };
    let answered = service
        .call_with_deadline_and_grace(
            "factory",
            arguments.as_object(),
            std::time::Duration::from_secs(30),
            std::time::Duration::ZERO,
            merge,
        )
        .await
        .expect("the committed merge answers early");
    assert_eq!(answered.is_error, Some(false));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let notes = loop {
        let notes = tasks.get("cas-merged").unwrap().notes;
        if notes.contains("POST_COMMIT_OUTCOME") || std::time::Instant::now() > deadline {
            break notes;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };

    service.tool_work.wait_idle().await;
    assert!(notes.contains("disk full"), "{notes}");
}

#[tokio::test]
async fn late_close_continuation_loss_cas_eeda() {
    use crate::mcp::{CasCore, CasService};
    // A hard exit exercises the deadline path without running destructors.
    // Only the disposable child receives this selector and CAS root.
    if let Some(root) = std::env::var_os("CAS_EEDA_CRASH_ROOT") {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let service = CasService::new(CasCore::with_daemon(root.into(), None, None),
            #[cfg(feature = "mcp-proxy")] None);
        let args = serde_json::json!({"action":"close", "id":"cas-crash"});
        let answer = service.call_with_deadline("task", args.as_object(),
            std::time::Duration::from_millis(20), std::future::pending()).await.unwrap();
        assert_eq!(answer.is_error, Some(false));
        assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "IN_PROGRESS");
        std::process::exit(0);
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    let root = core.cas_root.clone();
    let owner = cas_types::Agent::new_with_role("close-owner".into(), "close-owner".into(), cas_types::AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    tasks.add(&crate::types::Task::new("cas-lost".into(), "lost close".into())).unwrap();
    let receipt = super::super::mutation_receipt::Receipt::new("task", "close", Some("cas-lost"));
    let handler = tokio::spawn(std::future::pending());
    let abort_handler = handler.abort_handle();
    let (_, watcher) = service.record_late_close_outcome(
        handler, receipt, std::time::Instant::now(), std::time::Duration::from_secs(55),
    ).unwrap();
    super::super::close_continuation::recover(&root);
    assert!(tasks.get("cas-lost").unwrap().notes.is_empty());
    // Drop the real continuation before its first poll, as runtime
    // retirement can do. The handler's outcome remains unknown.
    watcher.abort();
    assert!(watcher.await.unwrap_err().is_cancelled());
    service.tool_work.wait_idle().await;
    abort_handler.abort();
    let task = tasks.get("cas-lost").unwrap();
    assert_eq!(task.status, crate::types::TaskStatus::Open);
    assert_eq!(task.notes.matches("CLOSE_OUTCOME:").count(), 1, "{}", task.notes);
    let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
    assert_eq!(queue.list_pending(&owner.id).unwrap().len(), 1);

    tasks.add(&crate::types::Task::new("cas-panic".into(), "panicking close".into())).unwrap();
    let receipt = super::super::mutation_receipt::Receipt::new("task", "close", Some("cas-panic"));
    let handler = tokio::spawn(async { panic!("injected handler loss") });
    service.record_late_close_outcome(handler, receipt, std::time::Instant::now(),
        std::time::Duration::from_secs(55)).unwrap().1.await.unwrap();
    assert_eq!(tasks.get("cas-panic").unwrap().notes.matches("CLOSE_OUTCOME:").count(), 1);

    tasks.add(&crate::types::Task::new("cas-crash".into(), "backend exit".into())).unwrap();
    let crash_root = root.clone();
    let child = tokio::task::spawn_blocking(move || crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "mcp::tools::service::server_handler::tests::late_close_continuation_loss_cas_eeda", "--nocapture"])
        .env("CAS_EEDA_CRASH_ROOT", crash_root).output().unwrap()).await.unwrap();
    assert!(child.status.success(), "{child:?}");
    assert!(tasks.get("cas-crash").unwrap().notes.is_empty());
    // Replay a saved pending journal after recovery, as a crash between
    // note append and cleanup would do. Both writes must remain singular.
    let journal_path = std::fs::read_dir(root.join("close-continuations")).unwrap()
        .map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|s| s == "json")).unwrap();
    let journal = std::fs::read(&journal_path).unwrap();
    super::super::close_continuation::recover(&root);
    std::fs::write(journal_path, journal).unwrap();
    super::super::close_continuation::recover(&root);
    assert_eq!(tasks.get("cas-crash").unwrap().notes.matches("CLOSE_OUTCOME:").count(), 1);
    assert_eq!(queue.list_pending(&owner.id).unwrap().len(), 3);
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(prompts.iter().all(|p| crate::supervisor_notices::is_action_envelope(&p.prompt)));

    // The terminal commit lands between the grace poll's first check
    // and its next 20ms wake. The 10ms response deadline wins while
    // follow-up is still held; COMMITTED must retain its writer too.
    tasks.add(&crate::types::Task::new("cas-committed-deadline".into(), "committed before deadline".into())).unwrap();
    let args = serde_json::json!({"action":"close", "id":"cas-committed-deadline"});
    let store = tasks.clone();
    let (release, held) = tokio::sync::oneshot::channel();
    tokio::time::pause();
    let answer = service.call_with_deadline_and_grace("task", args.as_object(),
        std::time::Duration::from_millis(10), std::time::Duration::ZERO, async move {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let mut task = store.get("cas-committed-deadline").unwrap();
            task.status = crate::types::TaskStatus::Closed;
            store.update(&task).unwrap();
            super::super::mutation_receipt::task_disposition_committed(&task.id, "closed");
            held.await.unwrap();
            Ok(rmcp::model::CallToolResult::success(vec![]))
        }).await.unwrap();
    tokio::time::resume();
    assert_eq!(answer.is_error, Some(false));
    assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "COMMITTED");
    release.send(()).unwrap();
    service.tool_work.wait_idle().await;
    let committed = tasks.get("cas-committed-deadline").unwrap();
    assert_eq!(committed.status, crate::types::TaskStatus::Closed);
    assert_eq!(committed.notes.matches("CLOSE_OUTCOME:").count(), 1, "{}", committed.notes);
}

/// cas-3b81 (GH #1142): a close still running at the deadline with
/// nothing committed is not "UNKNOWN". It keeps running, the caller is
/// told so, and its final outcome lands on the task as a note.
#[tokio::test]
async fn close_deadline_before_any_write_records_the_late_outcome_cas_3b81() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::park_reply;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    tasks
        .add(&crate::types::Task::new(
            "cas-late".into(),
            "slow close".into(),
        ))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action":"close", "id":"cas-late"});
    let gates = [
        ("G3", "docs/qa/journeys.yaml"),
        ("G5", ".claude/CODEMAP.md"),
        ("G6", "docs/PRODUCT_OVERVIEW.md"),
    ];
    let [first, second, third] = gates.map(|(code, action)| {
        format!(
            "⚠️ UPKEEP ({code})\n\n{}\n\nNext: Fix {action} in this branch. {} Then retry `task action=close id=cas-late`.",
            "é".repeat(400),
            if code == "G3" { "é".repeat(200) } else { String::new() },
        )
    });
    let refusals = vec![format!("{first}\n\n{second}"), third];
    let refusal_payload = park_reply(refusals.clone());
    let close = async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        Ok(CasCore::tool_error(park_reply(refusals)))
    };
    let answer = service
        .call_with_deadline(
            "task",
            arguments.as_object(),
            std::time::Duration::from_millis(20),
            close,
        )
        .await
        .unwrap();

    assert_eq!(answer.is_error, Some(false));
    assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "IN_PROGRESS");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let notes = loop {
        let notes = tasks.get("cas-late").unwrap().notes;
        if notes.contains("CLOSE_OUTCOME") {
            break notes;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "late close outcome never recorded: {notes}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(tasks.get("cas-late").unwrap().status, crate::types::TaskStatus::Open);
    for (code, action) in gates {
        let row = notes.lines().find(|line| line.contains(code) && line.contains(action))
            .unwrap_or_else(|| panic!("missing {code} and {action}: {notes}"));
        assert!(row.len() <= 425, "{row}");
    }
    assert!(notes.len() < refusal_payload.len(), "{notes}");
    let detail = notes.split_whitespace()
        .find(|part| part.ends_with(".txt") && part.contains("/cas-late/receipts/"))
        .expect("a task-scoped receipt path");
    assert_eq!(std::fs::read_to_string(detail).unwrap(), refusal_payload);
    assert_eq!(notes.matches("CLOSE_OUTCOME").count(), 1, "{notes}");
}

/// Replay GH #1757: a 55s deadline, then a committed park at 142.5s
/// returned in a legacy error-shaped result. A different request's old
/// parked row must not turn a genuine refusal into a committed outcome.
#[tokio::test]
async fn late_close_outcome_prefers_own_park_receipt_cas_fd21() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    for own_park in [true, false] {
        let id = if own_park { "cas-own-park" } else { "cas-prior-park" };
        let mut task = crate::types::Task::new(id.into(), "late close disposition".into());
        if !own_park { task.status = crate::types::TaskStatus::AwaitingMerge; }
        tasks.add(&task).unwrap();
        let outcome = serde_json::json!({"task_id": id, "status": "awaiting_merge", "tip": "80330ed198c34a786be90a4348c2068ab2dd65cb"}).to_string();
        let refusal = serde_json::json!({"code": "MERGE_REQUIRED", "task_id": id}).to_string();
        let receipt = mutation_receipt::Receipt::new("task", "close", Some(id));
        let store = tasks.clone();
        let supplied_outcome = outcome.clone();
        let supplied_refusal = refusal.clone();
        let handle = tokio::spawn(mutation_receipt::scope(receipt.clone(), async move {
            if own_park {
                let mut task = store.get(id).unwrap();
                task.status = crate::types::TaskStatus::AwaitingMerge;
                store.update(&task).unwrap();
                mutation_receipt::task_disposition_committed(id, &supplied_outcome);
            }
            Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(supplied_refusal)]))
        }));
        service.record_late_close_outcome(
            handle, receipt, std::time::Instant::now() - std::time::Duration::from_millis(142_500),
            std::time::Duration::from_secs(55),
        ).unwrap().1.await.unwrap();
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, crate::types::TaskStatus::AwaitingMerge);
        // These are exact caller payloads, not assertions on human wording.
        assert!(task.notes.contains(if own_park { &outcome } else { &refusal }), "{}", task.notes);
        if own_park { assert!(!task.notes.contains(&refusal), "{}", task.notes); }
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
async fn concurrent_timeout_receipts_do_not_turn_unknown_into_committed_cas_e4a8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    let temp = tempfile::tempdir().unwrap();
    let service = CasService::new(
        CasCore::with_daemon(temp.path().to_path_buf(), None, None),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action":"message"});
    let budget = std::time::Duration::from_millis(10);
    let committed = async {
        super::super::mutation_receipt::message_committed(42);
        std::future::pending().await
    };
    let (committed, unknown) = tokio::join!(
        service.call_with_deadline("coordination", arguments.as_object(), budget, committed),
        service.call_with_deadline(
            "coordination",
            arguments.as_object(),
            budget,
            std::future::pending()
        ),
    );
    let committed = committed.unwrap_err().data.unwrap();
    assert_eq!(committed["mutation_outcome"], "COMMITTED");
    assert_eq!(committed["notification_id"], 42);
    let unknown = unknown.unwrap_err();
    let data = unknown.data.unwrap();
    // cas-cd0f: the uncommitted send keeps running under its continuation.
    assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
    assert!(data["notification_id"].is_null());
    assert_eq!(data["budget_ms"], 10);
    assert!(data["elapsed_ms"].as_u64().unwrap() >= 10);
}

#[tokio::test]
async fn slow_factory_context_preserves_result_and_retains_late_mail_cas_e4a8() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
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

/// cas-7f57a: the worker sees its own prompt occupancy, not cumulative billing.
#[tokio::test]
async fn codex_worker_response_reports_measured_context_cas_7f57a() {
    use crate::{mcp::{CasCore, CasService}, test_env_guard::TestEnvGuard};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", "context-worker");
    env.set("CAS_AGENT_ROLE", "worker");
    env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
    let root = env.home().join("project/.cas");
    std::fs::create_dir_all(&root).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.register_agent("context-session".into(), "context-worker".into(), None).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let account = env.home().join("codex-account");
    let sessions = account.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-context-session.jsonl");
    let store = service.inner.open_agent_store().unwrap();
    let mut worker = store.get("context-session").unwrap();
    worker.metadata.insert("worker_cli".into(), "codex".into());
    worker.metadata.insert("worker_account_dir".into(), account.display().to_string());
    store.update(&worker).unwrap();
    let mut config = crate::config::Config::load(&root).unwrap();
    config.factory.get_or_insert_with(Default::default).context_recycle_threshold_percent = 50;
    for restart in [false, true] {
        config.factory.as_mut().unwrap().restart_worker_between_tasks = restart;
        config.save(&root).unwrap();
        for (input, window, expected) in [(226000, Some(475000), None),
            (268000, Some(475000), Some(Some(56))),
            (268000, Some(475000), None), // Same occupancy bucket is not repeated.
            (28000, Some(475000), None), (268000, None, Some(None))] {
            let row = serde_json::json!({"type":"event_msg", "payload":{"type":"token_count",
                "info":{"total_token_usage":{"input_tokens":9000000},
                "last_token_usage":{"input_tokens":input}, "model_context_window":window}}});
            std::fs::write(&rollout, format!("{row}\n")).unwrap();
            let original = CasCore::success("original result");
            let output = service.append_factory_context(Ok(original.clone())).await.unwrap();
            let text = serde_json::to_string(&output).unwrap();
            assert!(text.contains("original result"));
            if let Some(percent) = expected {
                if let Some(percent) = percent {
                    assert!(text.contains(&format!("{percent}%")), "{text}");
                } else {
                    assert_ne!(result_text(&output), result_text(&original));
                    assert!(!text.contains('%'), "unknown capacity must not invent a percentage: {text}");
                }
            } else {
                assert_eq!(result_text(&output), result_text(&original));
            }
        }
    }
}

#[tokio::test]
async fn response_fallback_preserves_result_and_surfaces_mail_once() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{PromptQueueStore, SqlitePromptQueueStore};
    let temp = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("response-worker")),
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_SESSION", Some("response-factory")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ]);
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.register_agent("response-session".into(), "response-worker".into(), None)
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let account = temp.path().join("account");
    let slug = crate::factory_context_reset::claude_project_slug(
        &std::env::current_dir().unwrap().to_string_lossy(),
    );
    let transcripts = account.join("projects").join(slug);
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(
        transcripts.join("response-session.jsonl"),
        r#"{"type":"user","promptId":"response-turn","message":{"content":"continue"}}"#,
    )
    .unwrap();
    let store = service.inner.open_agent_store().unwrap();
    let mut agent = store.get("response-session").unwrap();
    agent.metadata.insert(
        "worker_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agent.metadata.insert("worker_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    assert_eq!(agent.role, crate::types::AgentRole::Worker);
    assert_eq!(agent.name, "response-worker");
    assert_eq!(
        service.inner.get_registered_agent_id_read_only().unwrap(),
        agent.id
    );
    assert_eq!(
        super::caller_transcript_path(&agent),
        Some(transcripts.join("response-session.jsonl"))
    );
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    queue
        .enqueue_with_session(
            "supervisor",
            "response-worker",
            "mail via MCP fallback",
            "response-factory",
        )
        .unwrap();
    let output = service
        .append_factory_context(Ok(CasCore::success("original result")))
        .await
        .unwrap();
    assert_eq!(output.content.len(), 2);
    let text = serde_json::to_string(&output).unwrap();
    assert!(text.contains("original result"));
    assert!(text.contains("mail via MCP fallback"));
    let repeated = service
        .append_factory_context(Ok(CasCore::success("next result")))
        .await
        .unwrap();
    assert_eq!(repeated.content.len(), 1);
}

/// cas-badb (GH #1302): a subagent (here a task-verifier) shares its
/// parent's MCP server. Its CAS tool calls must neither show nor consume
/// the parent's mail; the parent's own next call still receives it.
#[tokio::test]
async fn subagent_mcp_call_does_not_consume_parent_mail_cas_badb() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{DeliveryStage, PromptQueueStore, SqlitePromptQueueStore, SurfacingSource};
    let temp = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("parent-supervisor")),
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("claude")),
        ("CAS_FACTORY_SESSION", Some("badb-factory")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ]);
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.register_agent("parent-session".into(), "parent-supervisor".into(), None)
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let account = temp.path().join("account");
    let slug = crate::factory_context_reset::claude_project_slug(
        &std::env::current_dir().unwrap().to_string_lossy(),
    );
    let transcripts = account.join("projects").join(slug);
    let subagents = transcripts.join("parent-session").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let tool_use = |id: &str, sidechain: bool| {
        serde_json::json!({
            "type": "assistant",
            "isSidechain": sidechain,
            "message": {"content": [{"type": "tool_use", "id": id, "name": "mcp__cas__task"}]},
        })
        .to_string()
    };
    // The parent's transcript names the verifier's call only inside a
    // sidechain record and a tool result, never as its own tool_use.
    let parent = [
        serde_json::json!({"type":"user", "promptId":"parent-turn",
            "timestamp": (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
            "message":{"content":"continue"}})
        .to_string(),
        tool_use("toolu_parent", false),
        tool_use("toolu_sidechain", true),
        serde_json::json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_verifier"}]}})
        .to_string(),
    ]
    .join("\n");
    std::fs::write(transcripts.join("parent-session.jsonl"), &parent).unwrap();
    std::fs::write(
        subagents.join("agent-verifier.jsonl"),
        tool_use("toolu_verifier", false),
    )
    .unwrap();
    let store = service.inner.open_agent_store().unwrap();
    let mut agent = store.get("parent-session").unwrap();
    agent.metadata.insert(
        "worker_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agent.metadata.insert("worker_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let first_body = "peer ask for the parent ".to_owned() + &"a".repeat(2_600);
    let first = queue
        .enqueue_with_summary(
            "worker-a",
            "parent-supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(&first_body, "ask"),
            Some("badb-factory"),
            Some("review the pending branch"),
        )
        .unwrap();
    // The harness accepted the transport, but no recipient turn carried the body.
    queue.mark_transport_delivered(first).unwrap();
    queue
        .record_recipient_surfaced(
            first,
            "parent-supervisor",
            SurfacingSource::TransportDelivered,
        )
        .unwrap();
    let second_body = "next pending request ".to_owned() + &"b".repeat(2_600);
    let second = queue
        .enqueue_with_summary(
            "worker-b",
            "parent-supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(&second_body, "ask"),
            Some("badb-factory"),
            Some("second pending decision"),
        )
        .unwrap();
    let before = queue.message_delivery_report(first).unwrap().unwrap();
    assert_eq!(before.stage, DeliveryStage::Delivered);
    assert!(before.confirmed_at.is_none());
    // pin: the existing message_status JSON field must distinguish handoff from rendering.
    assert_eq!(
        serde_json::to_value(&before).unwrap()["recipient_receipt"],
        "transport_delivered"
    );
    let budget = std::time::Duration::from_millis(500);

    for caller in [
        Some("toolu_verifier"),
        Some("toolu_sidechain"),
        Some("toolu_unknown"),
        None,
    ] {
        let output = service
            .append_factory_context_for_caller(
                Ok(CasCore::success("verifier result")),
                budget,
                caller.map(str::to_owned),
            )
            .await
            .unwrap();
        assert_eq!(
            output.content.len(),
            1,
            "{caller:?} must not see the parent's mail"
        );
        assert_eq!(
            queue.recipient_receipt(first, "parent-supervisor").unwrap(),
            Some(SurfacingSource::TransportDelivered)
        );
        assert!(
            queue
                .message_delivery_report(first)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
    }
    // The next real parent turn automatically takes the provisional handoff.
    let next = serde_json::json!({"type":"user", "promptId":"parent-next-turn",
        "timestamp": chrono::Utc::now().to_rfc3339(), "message":{"content":"continue again"}});
    let transcript = transcripts.join("parent-session.jsonl");
    std::fs::write(
        &transcript,
        format!("{parent}\n{next}\n{}", tool_use("toolu_parent_next", false)),
    )
    .unwrap();
    let hook = crate::hooks::HookInput {
        session_id: "parent-session".into(),
        agent_role: Some("supervisor".into()),
        transcript_path: Some(transcript.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let block = crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(
        Some(temp.path()),
        &hook,
    )
    .unwrap();
    assert!(block.contains(&format!("(msg {first})")));
    assert!(!block.contains(&first_body));
    let snapshot_fields = block[block.find("<cas-state>").unwrap()..].trim().splitn(3, '\n').nth(2).unwrap();
    assert!(!block.contains(&second_body), "overflow must remain unread");
    assert!(block.contains(&second.to_string()));
    // pin: overflow is actionable by id and original summary, not an anonymous count.
    assert!(block.contains("second pending decision"), "{block}");
    let rendered = queue.message_delivery_report(first).unwrap().unwrap();
    assert_eq!(
        rendered.recipient_receipt,
        Some(SurfacingSource::HookSurfaced)
    );
    assert!(rendered.confirmed_at.is_some());
    assert!(
        queue
            .message_delivery_report(second)
            .unwrap()
            .unwrap()
            .confirmed_at
            .is_none()
    );
    // The parent's next tool boundary recovers overflow without an explicit inbox poll.
    assert!(crate::state_snapshot::reset(temp.path(), &hook).is_none());
    let output = service
        .append_factory_context_for_caller(
            Ok(CasCore::success("parent result")),
            budget,
            Some("toolu_parent_next".into()),
        )
        .await
        .unwrap();
    assert_eq!(output.content.len(), 2);
    assert!(result_text(&output).contains(&format!("(msg {second})")));
    assert!(!result_text(&output).contains(&second_body));
    assert!(output.content.iter().filter_map(|block| block.as_text()).any(|text| text.text.contains(snapshot_fields)));
    assert_eq!(
        queue
            .recipient_receipt(second, "parent-supervisor")
            .unwrap(),
        Some(SurfacingSource::HookSurfaced)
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

#[tokio::test]
async fn response_fallback_does_not_replay_transport_delivered_mail() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{PromptQueueStore, SqlitePromptQueueStore};

    let temp = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("response-worker")),
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_SESSION", Some("response-factory")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ]);
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.register_agent("response-session".into(), "response-worker".into(), None)
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let account = temp.path().join("account");
    let slug = crate::factory_context_reset::claude_project_slug(
        &std::env::current_dir().unwrap().to_string_lossy(),
    );
    let transcripts = account.join("projects").join(slug);
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(
        transcripts.join("response-session.jsonl"),
        r#"{"type":"user","promptId":"response-turn","message":{"content":"continue"}}"#,
    )
    .unwrap();
    let store = service.inner.open_agent_store().unwrap();
    let mut agent = store.get("response-session").unwrap();
    agent.metadata.insert(
        "worker_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agent.metadata.insert("worker_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let id = queue
        .enqueue_with_session(
            "supervisor",
            "response-worker",
            "mail already injected by transport",
            "response-factory",
        )
        .unwrap();
    queue.mark_transport_delivered(id).unwrap();

    let output = service
        .append_factory_context(Ok(CasCore::success("original result")))
        .await
        .unwrap();
    assert_eq!(output.content.len(), 2);
    assert!(!result_text(&output).contains('%'));
    assert!(
        !serde_json::to_string(&output)
            .unwrap()
            .contains("mail already injected by transport")
    );
}

#[tokio::test(start_paused = true)]
async fn cas_108b_committed_task_actions_preserve_identity_and_recovery() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::{CasService, mutation_receipt};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    for (action, id, status, kind, deadline) in [
        ("start", "cas-start", cas_types::TaskStatus::InProgress, "start_context", false),
        ("notes", "cas-notes", cas_types::TaskStatus::Open, "task_notes", false),
        ("close", "cas-close", cas_types::TaskStatus::Closed, "close_outcome", false),
        ("start", "cas-start-deadline", cas_types::TaskStatus::InProgress, "start_context", true),
    ] {
        tasks.add(&cas_types::Task::new(id.into(), "slow task operation".into())).unwrap();
        let args = serde_json::json!({"action":action, "id":id});
        let store = tasks.clone();
        let (resume, held) = tokio::sync::oneshot::channel();
        let (finished, continued) = tokio::sync::oneshot::channel();
        let answer = service.call_with_deadline_and_grace(
            "task", args.as_object(), std::time::Duration::from_secs(55),
            if deadline { std::time::Duration::from_secs(60) } else { std::time::Duration::ZERO }, async move {
                let mut task = store.get(id).unwrap();
                task.status = status;
                store.update(&task).unwrap();
                mutation_receipt::task_terminal_committed(id);
                held.await.unwrap();
                store.append_note(id, "caller-provided follow-up payload").unwrap();
                finished.send(()).unwrap();
                Ok(rmcp::model::CallToolResult::success(vec![]))
            },
        ).await.unwrap();
        let data = answer.structured_content.as_ref().expect("machine recovery receipt");
        assert_eq!(data["mutation_outcome"], "COMMITTED");
        assert_eq!(data["action"], action);
        assert_eq!(data["task_id"], id);
        assert_eq!(data["recovery"]["kind"], kind);
        assert_eq!(data["recovery"]["tool"], "task");
        assert_eq!(data["recovery"]["arguments"], serde_json::json!({
            "action":"notes", "id":id, "offset":0, "limit":1600,
        }));
        assert_eq!(tasks.get(id).unwrap().status, status);
        assert!(tasks.get(id).unwrap().notes.is_empty());
        resume.send(()).unwrap();
        continued.await.unwrap();
        // Recovery uses the real task dispatcher and reads the one durable payload.
        use rmcp::handler::server::wrapper::Parameters;
        let read = service.task(Parameters(serde_json::from_value(
            data["recovery"]["arguments"].clone(),
        ).unwrap())).await.unwrap();
        assert_eq!(read.is_error, Some(false));
        assert_eq!(tasks.get(id).unwrap().notes.matches("caller-provided follow-up payload").count(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn cas_108b_slow_task_reads_return_executable_pagination() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use rmcp::handler::server::wrapper::Parameters;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    let mut task = cas_types::Task::new("cas-slow-read".into(), "large task".into());
    task.notes = "caller supplied history\n".repeat(1000);
    tasks.add(&task).unwrap();
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    for (index, (action, offset, limit)) in [("show", 0, 1600), ("get", 0, 1600), ("notes", 0, 1600), ("notes", 32, 2000)].into_iter().enumerate() {
        let args = serde_json::json!({"action":action, "id":task.id, "full":true, "offset":offset, "limit":limit});
        let sender = service.clone();
        let request = serde_json::from_value(args.clone()).unwrap();
        let error = service.call_with_deadline(
            "task", args.as_object(), std::time::Duration::from_secs(55 * (index as u64 + 1)), async move {
                let read = sender.task(Parameters(request)).await.unwrap();
                assert_eq!(read.is_error, Some(false));
                std::future::pending().await
            },
        ).await.unwrap_err();
        let data = error.data.unwrap();
        assert_eq!(data["mutation_outcome"], "NOT_APPLICABLE");
        assert_eq!(data["code"], "task_read_paginate");
        assert_eq!(data["recovery"]["tool"], "task");
        assert_eq!(data["recovery"]["arguments"], serde_json::json!({
            "action":action, "id":task.id, "full":false, "offset":offset, "limit":1600,
        }));
        let read = service.task(Parameters(serde_json::from_value(
            data["recovery"]["arguments"].clone(),
        ).unwrap())).await.unwrap();
        assert_eq!(read.is_error, Some(false));
        assert!(super::first_tool_text(&read).unwrap().len() < 1800);
        assert_eq!(tasks.get(&task.id).unwrap().notes, task.notes);
    }
    // A notes write with full=true is not a read-only retry candidate.
    let args = serde_json::json!({"action":"notes", "id":task.id, "notes":"caller payload", "full":true});
    let sender = service.clone();
    let request = serde_json::from_value(args.clone()).unwrap();
    let error = service.call_with_deadline(
        "task", args.as_object(), std::time::Duration::from_secs(300), async move {
            sender.task(Parameters(request)).await.unwrap();
            std::future::pending().await
        },
    ).await.unwrap_err();
    let data = error.data.unwrap();
    assert_eq!(data["mutation_outcome"], "COMMITTED");
    assert!(data["recovery"].is_null());
    assert!(data["code"].is_null());
    assert_eq!(tasks.get(&task.id).unwrap().notes.matches("caller payload").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn read_only_search_deadline_cas_533a() {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    tasks.add(&cas_types::Task::new("cas-1214".into(), "Search evidence".into())).unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({
        "action": "search", "query": "cas-1214", "doc_type": "task",
        "limit": 3, "include_source": true, "max_tokens": 2000,
    });
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let call = async move {
        let result = sender.search(Parameters(request)).await.unwrap();
        assert!(result_text(&result).contains("cas-1214"));
        // Hold the response after the real incident's search has run.
        std::future::pending::<Result<rmcp::model::CallToolResult, rmcp::ErrorData>>().await
    };
    let error = service.call_with_deadline(
        "search", arguments.as_object(), std::time::Duration::from_secs(55), call,
    ).await.unwrap_err();
    assert_eq!(error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    let data = error.data.unwrap();
    assert_eq!(data["mutation_outcome"], "NOT_APPLICABLE");
    assert!(data["notification_id"].is_null());
    assert_eq!(data["budget_ms"], 55_000);
    let timings = data["timings"].as_str().unwrap();
    for phase in ["search_index_open=", "search_task_load=", "search_task_refresh=", "search_lookup="] {
        assert!(timings.contains(phase), "missing machine phase {phase}: {timings}");
    }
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
    for tool in crate::mcp::tools::service::CasService::tool_definitions_for_build() {
        let description = tool.description.as_deref().unwrap_or_default();
        assert!(!grep_tool.is_match(description), "{}: {description}", tool.name);
    }
}
