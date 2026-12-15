//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/lifecycle_tests.rs` that need the `cas` application.

use cas_runtime::process_liveness;
use cas_types::AgentRole;

use crate::mcp::fleet::FleetContext;
use crate::mcp::tools::service::FactoryRequest;
#[cfg(target_os = "linux")]
use crate::mcp::tools::service::factory_ops::process_cleanup::{
    live_factory_workers_from_agents, orphan_process_groups, scan_orphan_processes,
};
use crate::mcp::tools::service::factory_ops::shutdown_safety::{
    ShutdownWorkerSnapshot, shutdown_worktree_cleanup_verdict,
};
use crate::mcp::tools::service::factory_ops::test_fixtures::spawn_build_check_case;
use crate::mcp::tools::service::factory_ops::ui_hooks::{Application, SessionMetadata};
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

// GH #1362: fresh registry heartbeats can outlive the owning daemon.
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
    Application::ensure_sessions_dir().unwrap();
    std::fs::write(
        Application::metadata_path("dead-session"),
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

#[tokio::test]
async fn unprobeable_provisioner_identity_skips_build_check_and_queues_spawn() {
    let (receipt, queue) =
        spawn_build_check_case("unprobeable-1174", Some("known-daemon"), None, None).await;
    let receipt = receipt.expect("spawn is queued when build identity is inconclusive");

    assert_eq!(queue.len(), 1, "an unprobeable provisioner must not refuse spawn");
}

/// cas-cef2 (GH #1242): `cas update` replaced the binary under a running
/// daemon and spawn refused for the rest of the session. The daemon
/// provisions from its pin, so the check judges the pin: an upgraded
/// installed binary still spawns, and a pin of another build is still
/// refused (#1174).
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
    use cas_store::SpawnQueueStore;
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
    let provisioner_build = Application::installed_provisioner_build_hash()
        .expect("read the provisioner build id");
    Application::ensure_sessions_dir().expect("create session directory");
    std::fs::write(
        Application::metadata_path(session),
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

#[test]
fn shutdown_snapshot_renders_worker_specific_cleanup_verdict_gh_1035() {
    let repo = tempfile::tempdir().expect("test repo");
    let cas_root = repo.path().join(".cas");
    assert!(crate::bounded_process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .expect("git init")
        .success());
    let mut snapshot = ShutdownWorkerSnapshot {
        worker_name: "calm-hawk-84".to_string(),
        worker_id: "worker-id".to_string(),
        task_states: vec![],
        has_in_progress_task: false,
        worktree_state: "worktree=/repo/.cas/worktrees/calm-hawk-84 (dirty_files=0)".to_string(),
        worktree_cleanup_verdict: shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), false),
        unsafe_worktree: false,
        clone_path: None,
        shared_checkout: false,
    };
    assert!(snapshot.render().contains("will be removed at shutdown"));
    std::fs::write(repo.path().join("unfinished.txt"), "work").expect("write dirty file");
    snapshot.worktree_cleanup_verdict = shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), false);
    assert!(snapshot.render().contains("kept (dirty)"));
    std::fs::remove_file(repo.path().join("unfinished.txt")).expect("remove dirty file");
    snapshot.worktree_cleanup_verdict = shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), true);
    assert!(snapshot.render().contains("kept (nonterminal tasks)"));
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
    let path = Application::metadata_path("dead-session");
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
    Application::untrack_group(&service.inner.cas_root, pid).unwrap();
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

/// cas-b7dd / GH #88 at the GC surface: a live worker's own process group
/// must never be reported as an orphan process, and a planted orphan in
/// the same worktree tree must be.
///
/// This is the pairing that matters. A GC that finds orphans but also
/// "finds" live workers is not a GC, it is an outage generator, so both
/// halves are asserted against the same scan.
#[cfg(target_os = "linux")]
#[test]
fn orphan_process_scan_separates_live_worker_groups_from_real_orphans() {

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

    // A genuine orphan in the same worktree: launcher exits, child adopted.
    let planted = crate::bounded_process::Command::new("sh")
        .arg("-c")
        .arg("sleep 120 >/dev/null 2>&1 </dev/null & echo $!")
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
        let parent_alive = Application::parent_alive(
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
        );
        if !parent_alive {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let live_workers = live_factory_workers_from_agents([]);
    let report = scan_orphan_processes(&cas_root, &live_workers);

    let orphan = report
        .processes
        .iter()
        .find(|p| p.pid == orphan_pid)
        .expect("planted orphan must be reported");
    assert!(
        Application::is_reapable(orphan),
        "planted orphan should be reapable, was {:?}",
        orphan.disposition
    );

    // The live worker's group leader sits in the same worktree; it must be
    // spared (reported as owned, never reapable).
    let live_entry = report.processes.iter().find(|p| p.pid == live_pgid);
    assert!(
        live_entry.is_none_or(|p| !Application::is_reapable(p)),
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
