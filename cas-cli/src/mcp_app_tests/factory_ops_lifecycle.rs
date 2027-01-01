//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/lifecycle_tests.rs` that need the `cas` application.

use cas_runtime::process_liveness;
use cas_types::AgentRole;

use crate::mcp::fleet::FleetContext;
use crate::mcp::tools::service::FactoryRequest;
use crate::mcp::tools::service::agent_liveness::agent_process_is_alive;
use crate::mcp::tools::service::agent_search_system::message::response_text;
#[cfg(target_os = "linux")]
use crate::mcp::tools::service::factory_ops::process_cleanup::{
    live_factory_workers_from_agents, orphan_process_groups, scan_orphan_processes,
};
use cas_recovery::dead_workers::retire_dead_worker_for_shutdown;
use crate::mcp::tools::service::factory_ops::test_fixtures::{spawn_build_check_case, valid_claude_config};
use crate::mcp::tools::service::factory_ops::ui_hooks::Application;
use cas_delivery::factory_wire::protocol::SessionMetadata;
use cas_sessions::orphan_gc;
use crate::mcp::{CasCore, CasService};

fn worker_named(name: &str, id: &str) -> cas_types::Agent {
    let mut agent = cas_types::Agent::new(id.to_string(), name.to_string());
    agent.role = AgentRole::Worker;
    // The reporter's worker had just closed its last task: idle, no task
    // assigned. If identity resolution filtered on a non-idle state this
    // is the case that would fail.
    agent.status = cas_types::AgentStatus::Idle;
    agent
}

fn adopted_fleet_gh1362(
    caller: &str,
) -> (
    crate::test_env_guard::TestEnvGuard,
    CasService,
    cas_types::Agent,
) {
    use cas_types::{Dependency, DependencyType, Task, TaskType};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "adopter-session");
    env.set("CAS_AGENT_NAME", "adopter");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_SUPERVISOR_NAME", "old-supervisor");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for (name, session) in [
        ("old-supervisor", "dead-session"),
        ("adopter", "adopter-session"),
    ] {
        let mut supervisor = worker_named(name, &format!("id-{name}"));
        supervisor.role = AgentRole::Supervisor;
        supervisor.factory_session = Some(session.into());
        agents.register(&supervisor).unwrap();
    }
    let mut worker = worker_named("orphan-worker", "orphan-id");
    worker.factory_session = Some("dead-session".into());
    worker.metadata.insert("worker_cli".into(), "claude".into());
    agents.register(&worker).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = Task::new("cas-adopted-epic".into(), "Adopted epic".into());
    epic.task_type = TaskType::Epic;
    epic.epic_verification_owner = Some("adopter".into());
    tasks.add(&epic).unwrap();
    let mut task = Task::new("cas-orphan-work".into(), "Orphan work".into());
    task.assignee = Some(worker.name.clone());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    agents.add_working_epic(&worker.id, &epic.id).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            task.id,
            epic.id,
            DependencyType::ParentChild,
        ))
        .unwrap();
    let mut metadata = Application::create_metadata(
        "dead-session",
        i32::MAX as u32,
        "old-supervisor",
        std::slice::from_ref(&worker.name),
        env.home().to_str(),
    );
    metadata.daemon_pid_starttime = Some(1);
    cas_sessions::session::SessionManager::new().ensure_dir().unwrap();
    std::fs::write(
        cas_sessions::session::metadata_path("dead-session"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    Application::init_team(
        "dead-session",
        std::slice::from_ref(&worker.name),
        env.home(),
        "old-supervisor",
    )
    .unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.set_agent_id_for_testing(if caller == "orphan-id" {
        caller.into()
    } else {
        format!("id-{caller}")
    });
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (env, service, worker)
}

#[tokio::test]
async fn adopter_delivers_to_original_claude_inbox_gh1362() {
    let (mut env, service, worker) = adopted_fleet_gh1362("adopter");
    let request = serde_json::from_value(serde_json::json!({
        "action": "message", "target": worker.name,
        "summary": "recovery", "message": "Preserve your committed work"
    }))
    .unwrap();
    service.message_send(request).await.unwrap();
    let queue = crate::store::open_prompt_queue_store(&service.inner.cas_root).unwrap();
    let row = queue
        .latest_session_activity("dead-session")
        .unwrap()
        .unwrap();
    assert!(
        Application::inbox_has_unread_copy("dead-session", &worker.name, "supervisor", &row),
        "orphan Claude must receive its body in the original team inbox"
    );
    env.set("CAS_AGENT_NAME", &worker.name);
    env.set("CAS_FACTORY_SESSION", "dead-session");
    env.set("CAS_AGENT_ROLE", "worker");
    let input = cas_core::hooks::types::HookInput {
        hook_event_name: "PostToolUse".into(),
        agent_role: Some("worker".into()),
        ..Default::default()
    };
    let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
    let context =
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox_after_tool_result(
            Some(&service.inner.cas_root), &input, None, &mut budget,
        )
        .and_then(|outcome| outcome.text)
        .expect("the next actual tool boundary renders the recovery body");
    assert!(context.contains("Preserve your committed work"));
    let queue = crate::store::open_prompt_queue_store(&service.inner.cas_root).unwrap();
    let report = queue.message_delivery_report(row.id).unwrap().unwrap();
    assert_eq!(
        report.recipient_receipt,
        Some(cas_store::SurfacingSource::HookSurfaced)
    );
    let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
    assert!(
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox_after_tool_result(
            Some(&service.inner.cas_root), &input, None, &mut budget,
        )
        .and_then(|outcome| outcome.text).is_none(),
        "a second hook cannot render the same recovery body again"
    );
}

#[cfg(feature = "mcp-proxy")]
#[tokio::test]
async fn local_only_refuses_external_verify_before_proxy_access() {
    use rmcp::handler::server::wrapper::Parameters;
    let (_env, service, _) = adopted_fleet_gh1362("adopter");
    let config = service.inner.cas_root.join("config.toml");
    for enabled in [true, false] {
        std::fs::write(&config, format!("[llm]\nlocal_only = {enabled}\n")).unwrap();
        let req = serde_json::from_value(serde_json::json!({"action": "external_verify"})).unwrap();
        let err = service.verification(Parameters(req)).await.unwrap_err();
        let reason = if enabled { "llm.local_only=true refused external_verify" } else { "requires a configured MCP proxy" };
        assert!(err.message.contains(reason), "{err:?}");
    }
}

#[tokio::test]
async fn local_only_rejects_external_spawn_and_lane_before_queueing() {
    use cas_store::SpawnQueueStore;
    let (_env, service, _) = adopted_fleet_gh1362("adopter");
    let root = &service.inner.cas_root;
    std::fs::write(root.join("config.toml"), "[llm]\nlocal_only = true\n").unwrap();
    for request in [
        serde_json::json!({"action":"spawn_workers", "count":1, "cli":"codex"}),
        serde_json::json!({"action":"spawn_workers", "count":1, "lane":"standard"}),
    ] {
        let req = serde_json::from_value(request).unwrap();
        let err = service.factory_spawn_workers_in(&FleetContext::operator("adopter-session"), req).await.unwrap_err();
        assert!(err.message.contains("llm.worker.harness"), "{err:?}");
    }
    assert!(crate::store::open_spawn_queue_store(root).unwrap().peek(1).unwrap().is_empty());
}

#[tokio::test]
async fn unprobeable_provisioner_identity_skips_build_check_and_queues_spawn() {
    let (receipt, queue) =
        spawn_build_check_case("unprobeable-1174", Some("known-daemon"), None, None).await;
    let receipt = receipt.expect("spawn is queued when build identity is inconclusive");

    assert_eq!(queue.len(), 1, "an unprobeable provisioner must not refuse spawn");
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_judges_the_daemons_pinned_build_not_the_installed_binary_cas_cef2() {
    let (receipt, queue) = spawn_build_check_case(
        "pinned-cef2",
        Some("ee41e82"),
        Some("f15ccb5"),
        Some("ee41e82"),
    )
    .await;
    assert!(receipt.is_ok(), "{receipt:?}");
    assert_eq!(queue.len(), 1);

    let (refusal, queue) = spawn_build_check_case(
        "foreign-pin-cef2",
        Some("ee41e82"),
        Some("ee41e82"),
        Some("other-build"),
    )
    .await;
    let refusal = refusal.expect_err("a pin of another build must not provision");
    assert!(refusal.contains("provision_build_mismatch"), "{refusal}");
    assert!(refusal.contains("other-build"), "{refusal}");
    assert!(queue.is_empty());
}

#[tokio::test]
async fn older_factory_daemon_build_is_reported_before_spawn_is_queued_gh_1174() {
    use cas_types::TaskType;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().expect("temp project");
    let cas_root = crate::store::init_cas_dir(project.path()).expect("CAS root");
    let tasks = crate::store::open_task_store(&cas_root).expect("open task store");
    tasks.init().expect("initialize task store");
    let mut epic = cas_types::Task::new("cas-1174-epic".into(), "worker build check".into());
    epic.task_type = TaskType::Epic;
    tasks.add(&epic).expect("add active epic");
    let session = "older daemon 1174";
    let metadata = Application::create_metadata(
        session,
        std::process::id(),
        "supervisor",
        &[],
        Some(cas_root.to_string_lossy().as_ref()),
    );
    let mut metadata = serde_json::to_value(metadata).expect("serialize metadata");
    assert!(metadata["daemon_build_hash"].is_string());
    metadata["daemon_build_hash"] = serde_json::json!("older-daemon-build");
    let provisioner_build = cas_sessions::provisioner::installed_provisioner_build_hash()
        .expect("read the provisioner build id");
    cas_sessions::session::SessionManager::new().ensure_dir().expect("create session directory");
    std::fs::write(
        cas_sessions::session::metadata_path(session),
        serde_json::to_vec(&metadata).expect("encode metadata"),
    )
    .expect("write old daemon identity");

    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let req: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "grok"
    }))
    .expect("valid spawn request");

    let error = service
        .factory_spawn_workers_in(&FleetContext::operator(session), req)
        .await
        .expect_err("stale daemon must be rejected before queueing a worker");
    let message = error.to_string();
    assert!(message.contains("provision_build_mismatch"), "{message}");
    assert!(message.contains("older-daemon-build"), "{message}");
    assert!(message.contains(&provisioner_build), "{message}");
    // The recovery commands are copy-pasted into a shell, so a session
    // with a space must still parse back to one session argument.
    let command_args = |command: &str| {
        let start = message.find(command).expect("recovery command");
        shell_words::split(message[start..].split('`').next().unwrap())
            .expect("recovery command parses")
    };
    assert_eq!(
        command_args("cas factory reexec"),
        ["cas", "factory", "reexec", &format!("--session={session}")]
    );
    assert_eq!(command_args("cas kill"), ["cas", "kill", session]);

    let queue = crate::store::open_spawn_queue_store(&cas_root).expect("open spawn queue");
    assert!(queue.peek(10).expect("read spawn queue").is_empty());
}

#[tokio::test]
async fn adopted_worker_routes_and_replies_to_current_supervisor_gh1362() {
    let (_env, service, _) = adopted_fleet_gh1362("orphan-id");
    let request = serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "kind": "status",
        "summary": "adopted worker status", "message": "Ready for recovery"
    }))
    .unwrap();
    service.message_send(request).await.unwrap();
    let queue = crate::store::open_prompt_queue_store(&service.inner.cas_root).unwrap();
    let rows = queue.poll_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "adopter");
    assert_eq!(rows[0].factory_session.as_deref(), Some("adopter-session"));
}

#[tokio::test]
async fn adopter_can_reset_only_after_original_daemon_dies_gh1362() {
    let (_env, service, _) = adopted_fleet_gh1362("adopter");
    let other_project = tempfile::tempdir().unwrap();
    let path = cas_sessions::session::metadata_path("dead-session");
    let mut metadata: SessionMetadata =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    metadata.daemon_pid = std::process::id();
    metadata.daemon_pid_starttime = process_liveness::read_pid_starttime(metadata.daemon_pid);
    std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let request = || {
        rmcp::handler::server::wrapper::Parameters(crate::mcp::tools::TaskReleaseRequest {
            task_id: "cas-orphan-work".into(),
            force: Some(true),
        })
    };
    assert!(
        service.inner.cas_task_reset(request()).await.is_err(),
        "live daemon retains ownership even after epic transfer"
    );
    metadata.daemon_pid = i32::MAX as u32;
    metadata.daemon_pid_starttime = Some(1);
    std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let agents = crate::store::open_agent_store(&service.inner.cas_root).unwrap();
    let tasks = crate::store::open_task_store(&service.inner.cas_root).unwrap();
    // Authorization identities and evidence combinations share the real reset path.
    for refusal in [
        "missing fingerprint",
        "wrong epic owner",
        "worker caller",
        "stale adopter",
        "project directory mismatch",
    ] {
        let mut evidence = metadata.clone();
        let mut epic = tasks.get("cas-adopted-epic").unwrap();
        let mut caller = agents.get("id-adopter").unwrap();
        match refusal {
            "missing fingerprint" => evidence.daemon_pid_starttime = None,
            "wrong epic owner" => epic.epic_verification_owner = Some("old-supervisor".into()),
            "worker caller" => caller.role = AgentRole::Worker,
            "stale adopter" => caller.last_heartbeat -= chrono::Duration::seconds(600),
            "project directory mismatch" => {
                evidence.project_dir = Some(other_project.path().to_string_lossy().into_owned())
            }
            _ => unreachable!(),
        }
        std::fs::write(&path, serde_json::to_vec(&evidence).unwrap()).unwrap();
        tasks.update(&epic).unwrap();
        agents.update(&caller).unwrap();
        assert!(
            service.inner.cas_task_reset(request()).await.is_err(),
            "{refusal} must not authorize recovery"
        );
        assert!(tasks.get("cas-orphan-work").unwrap().assignee.is_some());
        epic.epic_verification_owner = Some("id-adopter".into());
        caller.role = AgentRole::Supervisor;
        caller.last_heartbeat = chrono::Utc::now();
        tasks.update(&epic).unwrap();
        agents.update(&caller).unwrap();
    }
    std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    service
        .inner
        .cas_task_reset(request())
        .await
        .expect("adopter resets orphan task");
    let worker = agents.get("orphan-id").unwrap();
    assert_eq!(
        crate::factory_session_scope::adopted_worker_supervisor(
            &service.inner.cas_root,
            &worker
        )
        .unwrap()
        .id,
        "id-adopter",
        "reset must preserve the worker's epic association for later shutdown"
    );
    let task = crate::store::open_task_store(&service.inner.cas_root)
        .unwrap()
        .get("cas-orphan-work")
        .unwrap();
    assert_eq!(task.status, cas_types::TaskStatus::Open);
    assert!(task.assignee.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn adopter_shutdown_stops_original_worker_process_gh1362() {
    let (_env, service, worker) = adopted_fleet_gh1362("adopter");
    use tokio::io::AsyncBufReadExt;
    let mut command = crate::bounded_process::Command::new("python3");
    command.args(["-c", "import subprocess; p = subprocess.Popen(['sleep', '300'], start_new_session=True); print(p.pid, flush=True); p.wait()"])
        .stdout(std::process::Stdio::piped()).process_group(0);
    let mut command = crate::bounded_process::AsyncCommand::from(command);
    command.kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let pid = child.id().unwrap();
    let mut ready = String::new();
    tokio::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .await
        .unwrap();
    let escaped_pid: u32 = ready.trim().parse().unwrap();
    let escaped_start = process_liveness::read_pid_starttime(escaped_pid).unwrap();
    struct EscapedChild(u32, u64);
    impl Drop for EscapedChild {
        fn drop(&mut self) {
            if process_liveness::pid_matches_fingerprint(self.0, self.1) {
                // SAFETY: this fixture captured and rechecked its disposable child identity.
                unsafe {
                    libc::kill(self.0 as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }
    let escaped = EscapedChild(escaped_pid, escaped_start);
    let mut record = Application::track_group(
        &service.inner.cas_root,
        &worker.name,
        "dead-session",
        pid,
    )
    .unwrap();
    let original_start = record.pid_starttime.unwrap();
    record.pid_starttime = Some(original_start.wrapping_add(1));
    let record_path = service
        .inner
        .cas_root
        .join("factory-process-groups")
        .join(format!("{pid}.json"));
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "id": worker.id, "force": true
    }))
    .unwrap();
    service
        .factory_shutdown_workers(request)
        .await
        .expect_err("a live PID with a mismatched fingerprint must refuse shutdown");
    assert!(
        child.try_wait().unwrap().is_none(),
        "fingerprint refusal must preserve the live process"
    );
    Application::track_group(
        &service.inner.cas_root,
        &worker.name,
        "dead-session",
        pid,
    )
    .unwrap();
    let agents = crate::store::open_agent_store(&service.inner.cas_root).unwrap();
    // The daemon marks Shutdown before killing. If it dies in that window,
    // adoption must still stop the live, fingerprinted group.
    agents.graceful_shutdown(&worker.id).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    let mut unrecorded = worker_named("unrecorded-orphan", "unrecorded-id");
    unrecorded.factory_session = worker.factory_session.clone();
    agents.register(&unrecorded).unwrap();
    agents
        .add_working_epic(&unrecorded.id, "cas-adopted-epic")
        .unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "worker_names": ([worker.name.clone(), unrecorded.name.clone()].join(",")), "force": true
    }))
    .unwrap();
    let partial = service
        .factory_shutdown_workers(request)
        .await
        .expect_err("a later unrecorded orphan refuses after the earlier worker stopped");
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
        .await
        .expect("Shutdown status must not skip the live recorded process")
        .unwrap();
    assert!(!status.success());
    let state = crate::bounded_process::Command::new("ps")
        .args(["-p", &escaped.0.to_string(), "-o", "stat="])
        .output().unwrap();
    assert!(
        !process_liveness::pid_matches_fingerprint(escaped.0, escaped.1)
            || String::from_utf8_lossy(&state.stdout).trim_start().starts_with('Z'),
        "worker shutdown must also stop a child that started its own session"
    );
    assert_eq!(
        crate::store::open_agent_store(&service.inner.cas_root)
            .unwrap()
            .get(&worker.id)
            .unwrap()
            .status,
        cas_types::AgentStatus::Shutdown
    );
    // Model GC dropping the stopped parent's record after its handle is reaped.
    cas_sessions::process_groups::untrack(&service.inner.cas_root, pid).unwrap();
    agents.graceful_shutdown(&unrecorded.id).unwrap();
    let mut own = worker_named("local-worker", "local-id");
    own.factory_session = Some("adopter-session".into());
    agents.register(&own).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "worker_names": ([worker.name, unrecorded.name].join(",")), "force": true
    })).unwrap();
    service
        .factory_shutdown_workers(request)
        .await
        .expect("naming retired adopted workers succeeds without a process-group record");
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "force": true
    }))
    .unwrap();
    service
        .factory_shutdown_workers(request)
        .await
        .expect("retired adopted rows cannot block local-worker shutdown");
    let queued = crate::store::open_spawn_queue_store(&service.inner.cas_root)
        .unwrap()
        .poll("adopter-session", 10)
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].worker_names, vec![own.name]);
}

#[cfg(target_os = "linux")]
struct SyntheticProcessGroup {
    child: std::process::Child,
    pgid: u32,
}

#[cfg(target_os = "linux")]
impl Drop for SyntheticProcessGroup {
    fn drop(&mut self) {
        // SAFETY: the test child starts a dedicated session/process group.
        unsafe { libc::killpg(self.pgid as libc::pid_t, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn orphan_gc_skips_stale_heartbeat_worker_with_live_registered_process() {

    let temp = tempfile::tempdir().unwrap();
    let mut command = crate::bounded_process::Command::new("sh");
    command.args(["-c", "sleep 300 & wait"]);
    // SAFETY: isolate this synthetic lane from cargo's process group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    let pgid = child.id();
    let mut group = SyntheticProcessGroup { child, pgid };
    let session = format!("dead-test-session-{}", uuid::Uuid::new_v4());
    let record = Application::track_group(
        temp.path(),
        "synthetic-live-worker",
        &session,
        pgid,
    )
    .unwrap();

    let mut agent = cas_types::Agent::new(
        "synthetic-live-agent".into(),
        "synthetic-live-worker".into(),
    );
    agent.role = cas_types::AgentRole::Worker;
    agent.status = cas_types::AgentStatus::Stale;
    agent.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(10);
    agent.pid = Some(pgid);
    process_liveness::stamp_pid_fingerprint(&mut agent, pgid);
    // Legacy/malformed registrations may lack this field; liveness must
    // still protect the matching named lane.
    agent.factory_session = None;

    let live_workers = live_factory_workers_from_agents([agent]);
    let (orphans, skipped_live, _, unverifiable) =
        orphan_process_groups(temp.path(), 0, &live_workers);
    assert!(
        orphans.is_empty(),
        "live owner must never enter the reap set"
    );
    assert_eq!(skipped_live, vec![record.clone()]);
    assert!(unverifiable.is_empty());
    assert!(
        process_liveness::pid_alive(pgid),
        "GC classification must not signal a stale-heartbeat live owner"
    );

    assert_eq!(
        Application::reap_group(temp.path(), &record)
            .await
            .unwrap(),
        Application::REAPED
    );
    let _ = group.child.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn orphan_process_scan_separates_live_worker_groups_from_real_orphans() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().to_path_buf();
    let worktree = cas_root.join("worktrees/worker-a");
    std::fs::create_dir_all(&worktree).unwrap();

    // A live worker: its own session/process group, tracked, still running.
    let mut command = crate::bounded_process::Command::new("sh");
    command.args(["-c", "sleep 120 & wait"]);
    command.current_dir(&worktree);
    // SAFETY: isolate this synthetic lane from cargo's process group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    let live_pgid = child.id();
    // RAII: `SyntheticProcessGroup::drop` killpg's the group and only then
    // waits. Do NOT call `child.wait()` directly while it is still alive —
    // that blocks for the full sleep and turns a fast test into a
    // two-minute one.
    let _group = SyntheticProcessGroup {
        child,
        pgid: live_pgid,
    };
    Application::track_group(&cas_root, "worker-a", "live-session", live_pgid)
        .unwrap();

    // A worker's detached test run in the same worktree, launched as production
    // does: the launcher exits, so the `sh` wrapper is adopted, not the runner.
    let mut owner = cas_types::Agent::new_with_role("runner-id".into(), "worker-a".into(), cas_types::AgentRole::Worker);
    owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    owner.metadata.insert("clone_path".into(), worktree.display().to_string());
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    agents.init().unwrap();
    crate::store::open_task_store(&cas_root).unwrap().init().unwrap();
    agents.register(&owner).unwrap();
    let log = cas_root.join("run.log");
    std::fs::write(&log, "").unwrap();
    let run = crate::factory_worker_runs::register(&cas_root, &worktree, &log, chrono::Utc::now())
        .unwrap().unwrap();
    // `/bin/sh factory worker-check ...` reads this file in place of `cas`.
    std::fs::write(worktree.join("factory"), "exec sleep 120\n").unwrap();
    let wrapper = crate::factory_worker_check::detached_runner_command_with_run(
        std::path::Path::new("/bin/sh"), &cas_root, &["test".into()], None, Some(&run), &[],
    );
    let planted = crate::bounded_process::Command::new("sh")
        .args(["-c", "\"$@\" >/dev/null 2>&1 </dev/null & echo $!", "launcher"])
        .arg(wrapper.get_program())
        .args(wrapper.get_args())
        .current_dir(&worktree)
        .output()
        .unwrap();
    let orphan_pid: u32 = String::from_utf8_lossy(&planted.stdout)
        .trim()
        .parse()
        .unwrap();
    // Let the launcher exit so the child is adopted.
    for _ in 0..200 {
        if !process_liveness::pid_alive(orphan_pid) {
            break;
        }
        let parent_alive = orphan_gc::parent_state(
            std::fs::read_to_string(format!("/proc/{orphan_pid}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rsplit_once(')')?
                        .1
                        .split_whitespace()
                        .nth(1)?
                        .parse::<u32>()
                        .ok()
                })
                .unwrap_or(1),
        ) == orphan_gc::ParentState::Alive;
        if !parent_alive {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    // `monitor` records the inner runner's PID, not the wrapper's.
    let children = format!("/proc/{orphan_pid}/task/{orphan_pid}/children");
    let runner = (0..200).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::read_to_string(&children).ok()?.split_whitespace().next()?.parse::<u32>().ok()
    }).expect("wrapper starts its runner");
    crate::factory_worker_runs::bind(&cas_root, &run, runner).unwrap();

    let live_workers = live_factory_workers_from_agents([]);
    let owned = scan_orphan_processes(&cas_root, &live_workers);
    assert!(owned.processes.iter().all(|process| process.pid != orphan_pid), "{:?}", owned.processes);
    owner.status = cas_types::AgentStatus::Shutdown;
    agents.update(&owner).unwrap();
    let report = scan_orphan_processes(&cas_root, &live_workers);

    let orphan = report
        .processes
        .iter()
        .find(|p| p.pid == orphan_pid)
        .expect("planted orphan must be reported");
    assert!(
        orphan.disposition.is_reapable(),
        "planted orphan should be reapable, was {:?}",
        orphan.disposition
    );

    // The live worker's group leader sits in the same worktree; it must be
    // spared (reported as owned, never reapable).
    let live_entry = report.processes.iter().find(|p| p.pid == live_pgid);
    assert!(
        live_entry.is_none_or(|p| !p.disposition.is_reapable()),
        "a tracked live worker process must never be reapable: {live_entry:?}"
    );

    // Preview must kill nothing at all.
    let preview = Application::cleanup_orphans(&cas_root, &report, false);
    assert!(preview.killed.is_empty());
    assert!(process_liveness::pid_alive(orphan_pid));

    let done = Application::cleanup_orphans(&cas_root, &report, true);
    assert!(
        done.killed.contains(&orphan_pid),
        "authorized cleanup must reap the orphan; errors {:?}",
        done.errors
    );
    assert!(
        !done.killed.contains(&live_pgid),
        "and must never reap the live worker"
    );
    assert!(process_liveness::pid_alive(live_pgid));

    // SAFETY: test cleanup for a pid this test planted.
    unsafe { libc::kill(orphan_pid as libc::pid_t, libc::SIGKILL) };
}

#[tokio::test]
async fn missing_factory_session_metadata_skips_build_check_and_queues_spawn() {
    let (receipt, queue) =
        spawn_build_check_case("missing-metadata-1174", None, Some("known-provisioner"), None)
            .await;
    let receipt = receipt.expect("spawn is queued when build identity is inconclusive");

    assert_eq!(queue.len(), 1, "an unknown daemon build must not refuse spawn");
}

#[tokio::test]
async fn detailed_worker_status_lists_every_held_relay_with_age_and_next_action() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "draft-session");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role(
        "draft-supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("draft-session".into());
    supervisor.pid = Some(std::process::id());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let next = chrono::Utc::now() + chrono::Duration::seconds(60);
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for index in 0..12 {
        let label = format!("held-relay-{index:02}");
        let id = match queue.enqueue_idempotent(
            &format!("lifecycle-wake:{index}"), "supervisor", &label,
            Some("draft-session"), Some(&label), None, &label,
            Some(&cas_store::QueueOrigin::Daemon),
        ).unwrap() {
            cas_store::EnqueueIdempotentResult::Created(id) => id,
            _ => panic!("fresh relay"),
        };
        queue.park_for_busy_recipient(id, Some("operator composer is dirty"), next).unwrap();
        // Both a fresh protected draft and one older than the ordinary
        // display window must remain inspectable in detail mode.
        let age = if index == 0 { 0 } else { 2 * 24 * 60 * 60 };
        conn.execute("UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
            rusqlite::params![(chrono::Utc::now() - chrono::Duration::seconds(age)).to_rfc3339(), id]).unwrap();
    }
    let core = CasCore::with_daemon(root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let ordinary = serde_json::from_value(serde_json::json!({"action":"worker_status"})).unwrap();
    let ordinary = response_text(service.factory_worker_status(ordinary).await.unwrap());
    assert!(!ordinary.contains("held-relay-00"), "fresh busy holds keep the diagnostic grace: {ordinary}");
    let request = serde_json::from_value(serde_json::json!({"action":"worker_status", "detail":true})).unwrap();
    let output = response_text(service.factory_worker_status(request).await.unwrap());
    for index in 0..12 {
        assert!(output.contains(&format!("held-relay-{index:02}")), "detail hides a deferred relay: {output}");
    }
    assert_eq!(output.lines().filter(|line| line.trim_start().starts_with("age ")).count(), 12,
        "each deferred relay needs its age: {output}");
    assert_eq!(output.matches("next: recheck ").count(), 12, "each deferred relay needs its next action: {output}");
    assert!(output.contains(&next.to_rfc3339()), "next action uses the durable recheck time: {output}");
}

#[tokio::test]
async fn shutdown_dead_session_worker_cancels_notifications_cas_c653() {
    use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore};
    use cas_types::AgentStatus;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "shutdown-c653");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_WORKER_NAMES", "live-worker");
    let project = tempfile::tempdir().expect("temp project");
    let cas_root = crate::store::init_cas_dir(project.path()).expect("CAS root");
    let agents = SqliteAgentStore::open(&cas_root).expect("agents");
    let queue = SqlitePromptQueueStore::open(&cas_root).expect("queue");
    queue.init().expect("initialize queue");
    let mut sender = cas_types::Agent::new("sender-c653".into(), "scope-supervisor".into());
    sender.role = AgentRole::Supervisor;
    sender.factory_session = Some("shutdown-c653".into());
    agents.register(&sender).expect("register watchdog sender");
    let mut cancelled = Vec::new();
    for (name, status) in [
        ("proud-newt-45", AgentStatus::Stale),
        ("bold-stork-90", AgentStatus::Shutdown),
    ] {
        let mut worker = worker_named(name, &format!("id-{name}"));
        worker.factory_session = Some("shutdown-c653".into());
        worker.status = status;
        worker.cc_session_id = Some(format!("session-{name}"));
        worker.pid = Some(i32::MAX as u32);
        worker.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(10);
        assert!(!agent_process_is_alive(&worker), "fixture PID must be dead");
        agents.register(&worker).expect("register dead worker");
        for target in [
            name,
            worker.id.as_str(),
            worker.cc_session_id.as_deref().unwrap(),
        ] {
            let id = queue
                .enqueue_with_session("supervisor", target, "unfinished message", "shutdown-c653")
                .expect("enqueue");
            cancelled.push(id);
        }
    }
    // Already handed to the transport, but unread: cancellation must not
    // rely on processed_at being NULL or pretend the recipient read it.
    queue
        .mark_transport_delivered(cancelled[0])
        .expect("handoff");
    let broadcast = queue
        .enqueue_with_session("supervisor", "all_workers", "broadcast", "shutdown-c653")
        .unwrap();
    let foreign = queue
        .enqueue_with_session(
            "supervisor",
            "proud-newt-45",
            "foreign message",
            "other-session",
        )
        .unwrap();
    let unrelated = queue
        .enqueue_with_session("supervisor", "live-worker", "live message", "shutdown-c653")
        .unwrap();

    // Watchdog eligibility requires a registered sender. Prove that the
    // incident rows would alert before cancellation, then disappear from
    // that same read path after shutdown.
    let before = queue
        .delivery_stalled_candidates("shutdown-c653", 0, 0, 100)
        .unwrap();
    assert!(
        cancelled
            .iter()
            .all(|id| before.iter().any(|row| row.id == *id))
    );

    let core = CasCore::with_daemon(cas_root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "worker_names": "proud-newt-45,bold-stork-90"
    }))
    .unwrap();
    service
        .factory_shutdown_workers(request)
        .await
        .expect("same-session dead workers remain shutdownable without panes");
    // A repeated shutdown by opaque ID remains accepted and must not
    // resurrect or reclassify already-cancelled mail.
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "id": "id-proud-newt-45"
    }))
    .unwrap();
    service.factory_shutdown_workers(request).await.unwrap();
    assert!(
        queue
            .message_delivery_report(cancelled[0])
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    );
    assert!(
        queue
            .delivery_stalled_candidates("shutdown-c653", 0, 0, 100)
            .unwrap()
            .iter()
            .all(|row| !cancelled.contains(&row.id))
    );
    for id in cancelled {
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.stage, cas_store::DeliveryStage::Suppressed);
        assert_eq!(
            report.pending_reason,
            Some(cas_store::PendingReason::ShutdownCancelled)
        );
        let _ = report
                .pending_detail
                .as_deref()
                .unwrap();
        assert!(queue.queued_prompt(id).unwrap().unwrap().acked_at.is_none());
    }
    for id in [broadcast, foreign, unrelated] {
        assert_eq!(
            queue.message_delivery_report(id).unwrap().unwrap().stage,
            cas_store::DeliveryStage::Enqueued
        );
    }
    for name in ["proud-newt-45", "bold-stork-90"] {
        assert_eq!(
            agents.get(&format!("id-{name}")).unwrap().status,
            AgentStatus::Shutdown
        );
    }
}

#[tokio::test]
async fn shutdown_limits_scope_and_retires_clean_worker_cas_c653() {
    use cas_types::{AgentStatus, Task, TaskStatus};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "shutdown-guards");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_WORKER_NAMES", "unrelated-pane");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut worker = worker_named("dead-guard-worker", "dead-guard-id");
    worker.factory_session = Some("shutdown-guards".into());
    worker.status = AgentStatus::Stale;
    worker.pid = Some(i32::MAX as u32);
    agents.register(&worker).unwrap();
    let mut foreign = worker_named("foreign-worker", "foreign-id");
    foreign.factory_session = Some("foreign-session".into());
    foreign.status = AgentStatus::Shutdown;
    agents.register(&foreign).unwrap();
    let mut supervisor = worker_named("guard-supervisor", "supervisor-id");
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("shutdown-guards".into());
    agents.register(&supervisor).unwrap();
    let message = queue
        .enqueue_with_session("supervisor", &worker.name, "work", "shutdown-guards")
        .unwrap();
    let mut task = Task::new("cas-shutdown-guard".into(), "Retain unfinished work".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    for target in ["foreign-worker", "guard-supervisor", "unknown-worker"] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "shutdown_workers", "id": target
        }))
        .unwrap();
        service
            .factory_shutdown_workers(request)
            .await
            .expect_err("policy refusal");
        assert_eq!(
            queue
                .message_delivery_report(message)
                .unwrap()
                .unwrap()
                .stage,
            cas_store::DeliveryStage::Enqueued
        );
        assert_eq!(agents.get(&worker.id).unwrap().status, AgentStatus::Stale);
    }
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "id": "dead-guard-id"
    }))
    .unwrap();
    service
        .factory_shutdown_workers(request)
        .await
        .expect("clean worker can stop while assigned");
    assert_eq!(
        queue
            .message_delivery_report(message)
            .unwrap()
            .unwrap()
            .stage,
        cas_store::DeliveryStage::Suppressed
    );
    assert_ne!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert_eq!(
        agents.get(&foreign.id).unwrap().status,
        AgentStatus::Shutdown
    );
    assert_eq!(
        agents.get(&supervisor.id).unwrap().status,
        AgentStatus::Idle
    );
}

#[tokio::test]
async fn shutdown_force_waits_out_a_brief_foreign_write_lock_cas_0e57() {
    use cas_types::{AgentStatus, Task, TaskStatus};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "shutdown-locked");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_WORKER_NAMES", "unrelated-pane");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    crate::cloud::CloudConfig {
        token: Some("cas-0e57-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut worker = worker_named("locked-worker", "locked-worker-id");
    worker.factory_session = Some("shutdown-locked".into());
    worker.status = AgentStatus::Stale;
    worker.pid = Some(i32::MAX as u32);
    agents.register(&worker).unwrap();
    let mut task = Task::new("cas-0e57-held".into(), "Held by the worker".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let locker = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(750));
        locker.execute_batch("COMMIT").unwrap();
    });
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "worker_names": "locked-worker", "force": true
    }))
    .unwrap();
    let result = service.factory_shutdown_workers(request).await;
    release.join().unwrap();
    let text = response_text(result.expect("force shutdown waits out a brief write lock"));
    assert!(text.contains("Queued shutdown request"), "{text}");
    assert!(text.contains("cas-0e57-held"), "{text}");
}

#[tokio::test]
async fn shutdown_live_successor_keeps_unread_mail_cas_c653() {
    use cas_types::AgentStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "shutdown-successor");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let mut live = worker_named("recycled-worker", "live-generation");
    live.factory_session = Some("shutdown-successor".into());
    live.pid = Some(std::process::id());
    agents.register(&live).unwrap();
    let mut dead = worker_named("recycled-worker", "dead-generation");
    dead.factory_session = live.factory_session.clone();
    dead.status = AgentStatus::Shutdown;
    dead.pid = Some(i32::MAX as u32);
    // Make the dead row win the display dedupe. Retirement must inspect
    // all registrations, including the older still-running successor.
    dead.last_heartbeat = chrono::Utc::now() + chrono::Duration::seconds(1);
    agents.register(&dead).unwrap();
    let message = queue
        .enqueue_with_session("supervisor", &live.name, "new work", "shutdown-successor")
        .unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "worker_names": "recycled-worker"
    }))
    .unwrap();
    service.factory_shutdown_workers(request).await.unwrap();
    assert_eq!(
        queue
            .message_delivery_report(message)
            .unwrap()
            .unwrap()
            .stage,
        cas_store::DeliveryStage::Enqueued
    );
    assert_eq!(agents.get(&live.id).unwrap().status, AgentStatus::Idle);
    // The absent-pane daemon path shares the same conservative check.
    assert_eq!(
        retire_dead_worker_for_shutdown(&root, &live.name, Some("shutdown-successor")).unwrap(),
        None
    );
}

#[tokio::test]
async fn shutdown_positive_count_skips_retired_history_cas_c653() {
    use cas_types::AgentStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "shutdown-count");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut retired = worker_named("retired-count-worker", "retired-count-id");
    retired.factory_session = Some("shutdown-count".into());
    retired.status = AgentStatus::Shutdown;
    retired.registered_at = chrono::Utc::now() - chrono::Duration::days(1);
    retired.pid = Some(i32::MAX as u32);
    agents.register(&retired).unwrap();
    let mut live = worker_named("live-count-worker", "live-count-id");
    live.factory_session = Some("shutdown-count".into());
    live.pid = Some(std::process::id());
    agents.register(&live).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = serde_json::from_value(serde_json::json!({
        "action": "shutdown_workers", "count": 1
    }))
    .unwrap();
    service.factory_shutdown_workers(request).await.unwrap();
    let requests = crate::store::open_spawn_queue_store(&root)
        .unwrap()
        .poll("shutdown-count", 10)
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].worker_names, vec![live.name]);
    assert_eq!(
        requests[0].count, None,
        "daemon receives an exact target, never a count to expand"
    );
}

#[tokio::test]
async fn restarted_supervisor_sees_rehomed_worker_on_status_and_activity_surfaces() {
    use cas_store::{AgentStore, EventStore, SqliteAgentStore, SqliteEventStore};
    use cas_types::{Agent, AgentRole, Event, EventEntityType, EventType};

    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_SESSION", "factory-session-s2"),
        ("CAS_AGENT_ROLE", "supervisor"),
        ("CAS_AGENT_NAME", "stable-supervisor"),
    ]);
    let project = tempfile::tempdir().expect("temp project");
    let cas_root = crate::store::init_cas_dir(project.path()).expect("initialize CAS root");
    let agent_store = SqliteAgentStore::open(&cas_root).expect("open agent store");

    let mut supervisor_s1 = Agent::new(
        "supervisor-session-s1".to_string(),
        "stable-supervisor".to_string(),
    );
    supervisor_s1.role = AgentRole::Supervisor;
    supervisor_s1.factory_session = Some("factory-session-s1".to_string());
    agent_store.register(&supervisor_s1).expect("register S1 supervisor");

    let mut worker = Agent::new(
        "worker-session-w1".to_string(),
        "surviving-worker".to_string(),
    );
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-session-s1".to_string());
    agent_store.register(&worker).expect("register S1 worker");

    let clone = project.path().join("worker");
    std::fs::create_dir_all(&clone).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"],
    ] {
        assert!(std::process::Command::new("git").arg("-C").arg(&clone).args(args).status().unwrap().success());
    }
    // The surviving process keeps its original session in its environment.
    let refuse = |env: &mut crate::test_env_guard::TestEnvGuard, times: usize| {
        for (key, value) in [
            ("CAS_FACTORY_SESSION", "factory-session-s1"),
            ("CAS_AGENT_ROLE", "worker"),
            ("CAS_AGENT_NAME", "surviving-worker"),
            ("CAS_FACTORY_MODE", "1"),
            ("CAS_SESSION_ID", worker.id.as_str()),
        ] {
            env.set(key, value);
        }
        env.set("CAS_CLONE_PATH", &clone);
        for _ in 0..times {
            let commit = crate::hooks::HookInput {
                session_id: worker.id.clone(),
                cwd: clone.display().to_string(),
                tool_name: Some("Bash".into()),
                tool_input: Some(serde_json::json!({"command": "git commit --allow-empty -m x"})),
                ..Default::default()
            };
            let denied = crate::hooks::handle_pre_tool_use(&commit, Some(&cas_root)).unwrap();
            assert!(serde_json::to_string(&denied).unwrap().contains("[H-22]"), "{denied:?}");
        }
        for key in ["CAS_FACTORY_MODE", "CAS_SESSION_ID", "CAS_CLONE_PATH"] {
            env.remove(key);
        }
        env.set("CAS_FACTORY_SESSION", "factory-session-s2");
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", "stable-supervisor");
        crate::store::open_prompt_queue_store(&cas_root).unwrap().peek_all(20).unwrap()
            .into_iter().filter(|row| row.prompt.contains("worker_refusal_streak"))
            .map(|row| row.factory_session).collect::<Vec<_>>()
    };
    assert!(refuse(&mut env, 2).is_empty());

    let mut supervisor_s2 = Agent::new(
        "supervisor-session-s2".to_string(),
        "stable-supervisor".to_string(),
    );
    supervisor_s2.role = AgentRole::Supervisor;
    supervisor_s2.factory_session = Some("factory-session-s2".to_string());
    agent_store.register(&supervisor_s2).expect("register S2 supervisor");

    let mut activity = Event::new(
        EventType::WorkerFileEdited,
        EventEntityType::Agent,
        worker.id.clone(),
        "edited src/lib.rs",
    );
    activity.session_id = Some(worker.id.clone());
    SqliteEventStore::open(&cas_root)
        .expect("open event store")
        .record(&activity)
        .expect("record worker activity");

    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    assert!(refuse(&mut env, 1).is_empty(), "two old and one new refusal are not a streak");
    let boundary: FactoryRequest = serde_json::from_value(serde_json::json!({"action": "worker_status"})).unwrap();
    let boundary = response_text(service.factory_worker_status(boundary).await.unwrap());
    assert!(boundary.contains("surviving-worker") && !boundary.contains("REFUSED"), "{boundary}");
    assert_eq!(refuse(&mut env, 2), [Some("factory-session-s2".to_string())]);

    let status_request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "worker_status"
    }))
    .expect("valid status request");
    let status = response_text(
        service
            .factory_worker_status(status_request)
            .await
            .expect("worker status"),
    );
    assert!(status.contains("surviving-worker"), "{status}");
    assert!(status.contains("REFUSED 3 tool calls in 5m; rule: protected branch"), "{status}");
    assert!(
        status.contains("re-homed from prior factory session factory-session-s1"),
        "{status}"
    );

    let activity_request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "worker_activity",
        "worker_names": "surviving-worker"
    }))
    .expect("valid activity request");
    let activity = response_text(
        service
            .factory_worker_activity(activity_request)
            .await
            .expect("worker activity"),
    );
    assert!(activity.contains("surviving-worker"), "{activity}");
    assert!(!activity.contains("No recent worker activity"), "{activity}");
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_receipt_reports_missing_claude_manifest_once() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    const CHILD_FLAG: &str = "CAS_CLAUDE_MANIFEST_TEST_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let bin = tempfile::tempdir().unwrap();
        let claude = bin.path().join("claude");
        std::fs::write(&claude, "#!/bin/sh\nprintf '%s\\n' '{\"loggedIn\":true}'\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(bin.path().to_path_buf())
                .chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        let test_name = concat!(
            module_path!(),
            "::spawn_receipt_reports_missing_claude_manifest_once"
        )
        .split_once("::")
        .unwrap()
        .1;
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_FLAG, "1")
            .env("PATH", path)
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_TTY")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_child::assert_passed(&stdout, test_name);
        return;
    }

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let profile = env.home().join(".claude-spawn-fixture");
    std::fs::create_dir(&profile).unwrap();
    valid_claude_config(&profile);
    let manifest = profile.join("cassy-worker-connectors.json");
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-connectors-epic".into(), "Connector notice".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    let service = CasService::new(
        CasCore::with_daemon(root.clone(), None, None),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let request = serde_json::json!({
        "action": "spawn_workers", "cli": "claude", "count": 2,
        "config_dir": profile, "request_id": uuid::Uuid::new_v4().to_string(),
    });

    for attempt in ["initial admission", "replay"] {
        let answer = service
            .factory_with_budget_for_testing(
                serde_json::from_value(request.clone()).unwrap(),
                Duration::from_secs(30),
                Duration::from_secs(30),
            )
            .await
            .unwrap();
        assert_ne!(answer.is_error, Some(true), "{attempt}: {answer:?}");
        let text = response_text(answer);
        assert_eq!(
            text.matches(manifest.to_str().unwrap()).count(),
            1,
            "{attempt}: {text}"
        );
    }
    let queued = crate::store::open_spawn_queue_store(&root)
        .unwrap()
        .peek(10)
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].count, Some(2));
}
