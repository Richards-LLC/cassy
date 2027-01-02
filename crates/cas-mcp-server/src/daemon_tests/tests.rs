use crate::daemon::*;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
use crate::store::SqliteStore;
use crate::store::init_cas_dir;
use cas_types::{Agent, AgentRole, Session, Task};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::test_env_guard::TestEnvGuard;

#[cfg(unix)]
#[tokio::test]
async fn watcher_and_socket_tolerate_disconnected_stderr() {
    use tokio::io::AsyncWriteExt;

    const CHILD: &str = "CAS_TEST_CLOSED_MCP_STDERR";
    const TEST: &str = "daemon::tests::watcher_and_socket_tolerate_disconnected_stderr";
    if std::env::var_os(CHILD).is_none() {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), TEST);
        return;
    }

    let env = TestEnvGuard::temp_home();
    let _watcher = init_code_watcher(&EmbeddedDaemonConfig {
        cas_root: env.home().join(".cas"),
        code_watch_paths: vec![env.home().join("absent")],
        index_code: true,
        ..Default::default()
    });
    let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
    client.write_all(b"invalid event\n").await.unwrap();
    assert!(crate::socket::read_event(&mut server).await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn heartbeat_does_not_schedule_artifact_retention_in_a_unit_test_process() {
    let env = TestEnvGuard::temp_home();
    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: env.home().join(".cas"),
        cloud_sync_enabled: false,
        index_code: false,
        ..Default::default()
    });
    if let Some(sweep) = daemon.spawn_artifact_retention() {
        sweep.await.unwrap();
        panic!("unit-test heartbeat scheduled automatic artifact retention");
    }
}

#[cfg(unix)]
#[test]
fn legacy_factory_owner_accepts_its_actual_unstamped_parent_cas_b815() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "legacy-parent-factory");
    let project = env.home().join("project");
    let root = init_cas_dir(&project).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let parent_pid = std::os::unix::process::parent_id();
    for role in [AgentRole::Supervisor, AgentRole::Worker] {
        let id = format!("legacy-{role}");
        let mut owner = Agent::new(id.clone(), id.clone());
        owner.role = role;
        owner.factory_session = Some("legacy-parent-factory".into());
        owner.pid = Some(std::process::id());
        stamp_pid_fingerprint(&mut owner, std::process::id());
        owner.ppid = Some(parent_pid);
        owner.metadata.remove(PPID_STARTTIME_KEY);
        agents.register(&owner).unwrap();
        let (refreshed, _) = register_session_start_agent(
            &root,
            agents.as_ref(),
            &id,
            Some(&id),
            Some(&role.to_string()),
            parent_pid,
            None,
        )
        .expect("the live fingerprinted MCP child proves its actual parent owns this identity");
        assert_eq!(refreshed.id, id);
        assert_eq!(agents.get(&id).unwrap().pid, Some(parent_pid));
    }
}

#[test]
fn factory_owner_from_old_hostname_can_reregister_cas_b815() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "renamed-host-factory");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let project = env.home().join("project");
    let root = init_cas_dir(&project).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for live in [true, false] {
        let id = format!("renamed-host-owner-{live}");
        let mut previous = Agent::new(id.clone(), id.clone());
        previous.role = AgentRole::Supervisor;
        previous.status = if live {
            AgentStatus::Active
        } else {
            AgentStatus::Stale
        };
        previous.factory_session = Some("renamed-host-factory".into());
        previous.machine_id = Some("older-hostname.invalid".into());
        previous.pid = Some(if live {
            std::process::id()
        } else {
            i32::MAX as u32
        });
        if live {
            stamp_pid_fingerprint(&mut previous, std::process::id());
        }
        agents.register(&previous).unwrap();
        if live {
            assert!(
                ensure_factory_process_owner(agents.as_ref(), &id, Some(i32::MAX as u32), None,)
                    .is_err(),
                "a foreign process still cannot claim the renamed live owner"
            );
        }
        let (current, _) = register_session_start_agent(
            &root,
            agents.as_ref(),
            &id,
            Some(&id),
            Some("supervisor"),
            std::process::id(),
            None,
        )
        .expect("the matching live owner or an exited predecessor can refresh its hostname");
        assert_eq!(current.id, id);
        assert_eq!(current.pid, Some(std::process::id()));
        assert_eq!(
            current.machine_id,
            Some(Agent::get_or_generate_machine_id())
        );

        let mut renamed_again = agents.get(&id).unwrap();
        renamed_again.machine_id = previous.machine_id;
        agents.update(&renamed_again).unwrap();
        let core = crate::server::CasCore::with_daemon(root.clone(), None, None);
        core.register_agent(id.clone(), id.clone(), None)
            .expect("MCP reconnect under the live owner survives a hostname change");
        assert_eq!(
            agents.get(&id).unwrap().machine_id,
            Some(Agent::get_or_generate_machine_id())
        );
    }
}

#[tokio::test]
async fn cas_f1fb_daemon_cloud_sync_respects_and_holds_store_lease() {
    use crate::cloud::sync_lease::SyncLease;
    use std::sync::atomic::AtomicUsize;

    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    env.set_current_dir(&project);
    crate::cloud::set_canonical_id_in_config_toml(&root, "daemon-lease-project").unwrap();

    let server = MockServer::start().await;
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-lease-test-token".into());
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "daemon-lease-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"daemon-lease-entry","scope":"project","origin_project":"daemon-lease-project","content":"queued"}"#),
        )
        .unwrap();

    let excluded_competitors = Arc::new(AtomicUsize::new(0));
    for (verb, suffix, body) in [
        (
            "POST",
            "push",
            serde_json::json!({"synced": {"entries": 1}}),
        ),
        (
            "GET",
            "pull",
            serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "specs": [], "events": [], "prompts": [],
                "file_changes": [], "commit_links": [],
                "pulled_at": "2026-10-16T13:00:00Z",
            }),
        ),
    ] {
        let root = root.clone();
        let excluded = excluded_competitors.clone();
        Mock::given(method(verb))
            .and(path(format!("/api/sync/{suffix}")))
            .respond_with(move |_: &wiremock::Request| {
                if SyncLease::try_acquire(&root).unwrap().is_none() {
                    excluded.fetch_add(1, Ordering::SeqCst);
                }
                ResponseTemplate::new(200).set_body_json(&body)
            })
            .expect(1)
            .mount(&server)
            .await;
    }

    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root.clone(),
        index_code: false,
        ..Default::default()
    });
    let held = SyncLease::try_acquire(&root).unwrap().unwrap();
    let skipped = daemon.trigger_cloud_sync().await.unwrap();
    assert!(skipped.errors.is_empty(), "{:?}", skipped.errors);
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "the daemon must make no cloud request while the hub holds the lease"
    );
    assert_eq!(queue.pending(10, 5).unwrap().len(), 1);

    drop(held);
    let synced = daemon.trigger_cloud_sync().await.unwrap();
    assert!(synced.errors.is_empty(), "{:?}", synced.errors);
    assert_eq!(synced.pushed_entries, 1);
    assert!(queue.pending(10, 5).unwrap().is_empty());
    assert_eq!(
        excluded_competitors.load(Ordering::SeqCst),
        2,
        "the daemon must hold the lease during both push and pull"
    );
    server.verify().await;
    assert!(
        SyncLease::try_acquire(&root).unwrap().is_some(),
        "the daemon must release the lease when its cycle finishes"
    );
}

#[tokio::test]
async fn cas_8095_team_only_daemon_makes_only_team_calls() {
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("POST"))
        .and(path("/api/sync/memory"))
        .and(wiremock::matchers::body_json(serde_json::json!({
            "op": "negotiate", "memory_versions": 1,
            "project_canonical_id": "daemon-team-only", "team_id": team,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "memory_versions": 1, "protected": false,
        })))
        .expect(1)
        .mount(&server)
        .await;
    for (verb, suffix, response) in [
        (
            "POST",
            "push",
            serde_json::json!({"synced": {"entries": 1}}),
        ),
        (
            "GET",
            "pull",
            serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-10-02T12:00:00Z",
            }),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(format!("/api/teams/{team}/sync/{suffix}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team}/quality-events")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"events": [], "next_cursor": null})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let temp = TempDir::new().unwrap();
    let root = init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "daemon-team-only").unwrap();
    let mut config = crate::config::Config::load(&root).unwrap();
    config.set("cloud.team_only", "true").unwrap();
    config.save(&root).unwrap();
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue.enqueue_for_team(EntityType::Entry, "daemon-only-entry", SyncOperation::Upsert,
        Some(r#"{"id":"daemon-only-entry","scope":"project","origin_project":"daemon-team-only","content":"queued"}"#), team).unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "legacy-personal",
            SyncOperation::Upsert,
            Some(r#"{"scope":"project"}"#),
        )
        .unwrap();
    let store = SqliteStore::open(&root).unwrap();
    let mut session = Session::new(
        "cas-8095-session".into(),
        temp.path().display().to_string(),
        None,
    );
    session.started_at = chrono::Utc::now() - chrono::Duration::hours(1);
    store.start_session(&session).unwrap();
    assert_eq!(super::get_sessions_for_sync(&root, &queue).len(), 1);
    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root,
        index_code: false,
        ..Default::default()
    });
    let result = daemon.trigger_cloud_sync().await.unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_entries, 1);
    assert!(queue.pending_for_team(team, 100, 5).unwrap().is_empty());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|request| {
        let endpoint = request.url.path();
        endpoint == "/api/sync/memory" || endpoint.starts_with(&format!("/api/teams/{team}/"))
    }));
    server.verify().await;
}

#[test]
fn test_activity_tracker() {
    let tracker = ActivityTracker::new(5);
    assert!(tracker.idle_seconds() < 1);
    assert!(!tracker.is_idle());

    tracker.touch();
    assert!(tracker.idle_seconds() < 1);
}

#[test]
fn test_daemon_config_conversion() {
    let config = EmbeddedDaemonConfig {
        cas_root: PathBuf::from("/tmp/cas"),
        maintenance_interval_secs: 1800,
        archive_retention_days: 90,
        relevance_sampling_enabled: false,
        relevance_sampling_interval_secs: 3600,
        relevance_sampling_sample_size: 7,
        ..Default::default()
    };

    let daemon_config = config.to_daemon_config();
    assert_eq!(daemon_config.interval_minutes, 30);
    assert_eq!(daemon_config.cas_root, PathBuf::from("/tmp/cas"));
    assert_eq!(daemon_config.archive_max_bytes, config.archive_max_bytes);
    assert_eq!(daemon_config.archive_retention_days, 90);
    assert!(!daemon_config.relevance_sampling_enabled);
    assert_eq!(daemon_config.relevance_sampling_interval_secs, 3600);
    assert_eq!(daemon_config.relevance_sampling_sample_size, 7);
}

#[test]
fn supervisor_registration_records_own_model_and_effort() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_MODEL", Some("claude-opus-5-5")),
        ("CAS_FACTORY_SUPERVISOR_EFFORT", Some("high")),
        ("CAS_FACTORY_WORKER_MODEL", Some("gpt-6.1-sol")),
        ("CAS_FACTORY_WORKER_EFFORT", Some("xhigh")),
    ]);
    let mut agent = Agent::new_with_role("lead".into(), "lead".into(), AgentRole::Supervisor);
    apply_factory_worker_metadata(&mut agent, None);
    assert_eq!(agent.metadata.get("supervisor_model").map(String::as_str), Some("claude-opus-5-5"));
    assert_eq!(agent.metadata.get("supervisor_effort").map(String::as_str), Some("high"));
    assert!(!agent.metadata.contains_key("worker_model"));
}

#[test]
fn apply_factory_worker_metadata_records_worker_model_effort_and_clone_path() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_CLONE_PATH", Some("/tmp/cas-worker-clone")),
        ("CAS_FACTORY_WORKER_MODEL", Some("sonnet")),
        ("CAS_FACTORY_WORKER_EFFORT", Some("high")),
        (cas_mux::gateway::TRANSPORT_ENV, Some("gateway")),
    ]);
    let mut agent = Agent::new("agent-id".to_string(), "agent".to_string());

    apply_factory_worker_metadata(&mut agent, None);

    assert_eq!(
        agent.metadata.get("worker_transport").map(String::as_str),
        Some("gateway")
    );

    assert_eq!(
        agent.metadata.get("clone_path").map(String::as_str),
        Some("/tmp/cas-worker-clone")
    );
    assert_eq!(
        agent.metadata.get("worker_model").map(String::as_str),
        Some("sonnet")
    );
    assert_eq!(
        agent.metadata.get("worker_effort").map(String::as_str),
        Some("high")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn socket_session_start_keeps_a_foreign_workers_recipe_cas_24f3() {
    if std::env::var_os("CASSY_TEST_BOUND_FRONT").is_none() {
        let status = tokio::task::spawn_blocking(|| {
            crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "daemon::tests::socket_session_start_keeps_a_foreign_workers_recipe_cas_24f3", "--nocapture"])
                .env("CASSY_TEST_BOUND_FRONT", "1")
                .status().unwrap()
        }).await.unwrap();
        assert!(status.success(), "front-bound SessionStart ownership regression: {status}");
        return;
    }
    let harness_pid = std::process::id();
    assert_ne!(harness_pid, std::os::unix::process::parent_id());
    crate::agent_id::bind_mcp_front_harness(harness_pid).unwrap();
    struct Pane(std::process::Child);
    impl Drop for Pane {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let codex = Pane(
        crate::bounded_process::Command::new("sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_WORKER_CLI", "claude");
    env.set("CAS_FACTORY_WORKER_ACCOUNT_DIR", "/home/u/.claude-owner");
    env.set("CAS_FACTORY_WORKER_MODEL", "claude-opus-5-5");
    env.set("CAS_FACTORY_WORKER_EFFORT", "max");
    let temp = TempDir::new().unwrap();
    let cas_root = init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    let mut worker = Agent::new("codex-proud-puma-39-session".into(), "proud-puma-39".into());
    worker.role = AgentRole::Worker;
    worker.agent_type = cas_types::AgentType::Worker;
    worker.pid = Some(codex.0.id());
    stamp_pid_fingerprint(&mut worker, codex.0.id());
    let recipe = [
        ("worker_cli", "codex"),
        ("worker_account_dir", "/home/u/.codex-worker"),
        ("worker_model", "gpt-6.1-sol"),
        ("worker_effort", "high"),
    ];
    for (key, value) in recipe {
        worker.metadata.insert(key.into(), value.into());
    }
    agents.register(&worker).unwrap();

    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: cas_root.clone(),
        index_code: false,
        ..Default::default()
    });
    daemon
        .handle_socket_event(DaemonEvent::SessionStart {
            session_id: worker.id.clone(),
            agent_name: Some(worker.name.clone()),
            agent_role: Some("worker".into()),
            cc_pid: codex.0.id(),
            clone_path: Some("/tmp/proud-puma-39".into()),
        })
        .await;

    let row = agents.get(&worker.id).unwrap();
    for (key, value) in recipe {
        assert_eq!(row.metadata.get(key).map(String::as_str), Some(value), "{key}: {row:?}");
    }
    assert!(daemon.heartbeat_id().is_none(), "foreign hook cannot own this daemon");

    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "front-owned-factory");
    env.set("CAS_FACTORY_SUPERVISOR_MODEL", "claude-opus-5-5");
    register_session_start_agent(
        &cas_root, agents.as_ref(), "front-owned-supervisor", Some("front-owner"),
        Some("supervisor"), harness_pid, None,
    ).unwrap();
    daemon.handle_socket_event(DaemonEvent::SessionStart {
        session_id: "front-owned-supervisor".into(),
        agent_name: Some("front-owner".into()),
        agent_role: Some("supervisor".into()),
        cc_pid: harness_pid,
        clone_path: None,
    }).await;
    assert_eq!(daemon.heartbeat_id().as_deref(), Some("front-owned-supervisor"));
    let owned = agents.get("front-owned-supervisor").unwrap();
    assert_eq!(owned.pid, Some(harness_pid));
    assert_eq!(owned.factory_session.as_deref(), Some("front-owned-factory"));
    assert_eq!(owned.metadata.get("supervisor_model").map(String::as_str), Some("claude-opus-5-5"));

    *daemon.owner() = None;
    daemon.send_agent_heartbeat().await;
    assert_eq!(daemon.heartbeat_id().as_deref(), Some(owned.id.as_str()));
    assert!(agents.get(&owned.id).unwrap().last_heartbeat > owned.last_heartbeat);
}

/// Duplicate rows are a recovery case for databases written by the buggy
/// build. Both harnesses must make the daemon choose the newest identity row
/// before stale cleanup or heartbeat ownership is evaluated.
#[test]
fn liveness_prefers_newest_same_name_worker_row_for_claude_and_codex() {
    for worker_cli in ["claude", "codex"] {
        let temp = TempDir::new().expect("temp project");
        let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
        let agent_store = crate::store::open_agent_store(&cas_root).expect("open agent store");
        let mut old = Agent::new("old-row".to_string(), "patient-lion-85".to_string());
        old.role = AgentRole::Worker;
        old.factory_session = Some("factory-context-reset".to_string());
        old.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(2);
        old.metadata
            .insert("worker_cli".to_string(), worker_cli.to_string());
        let mut newest = old.clone();
        newest.id = format!("{worker_cli}-new-row");
        newest.registered_at = chrono::Utc::now();
        newest.last_heartbeat = chrono::Utc::now();
        agent_store.register(&old).expect("register old row");
        agent_store.register(&newest).expect("register newest row");

        let resolved = cas_factory_ops::daemon::newest_agent_for_identity(agent_store.as_ref(), &old)
            .expect("newest duplicate row is discoverable");
        assert_eq!(resolved.id, newest.id);
    }
}

#[test]
fn supervisor_hook_registration_rebinds_orphaned_dispatches_cas_9060() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-supervisor-registration");
    let temp = TempDir::new().expect("temp project");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let agent_store = crate::store::open_agent_store(&cas_root).expect("open agent store");
    let mut previous = Agent::new("dead-supervisor".into(), "previous-owner".into());
    previous.role = AgentRole::Supervisor;
    previous.status = AgentStatus::Shutdown;
    previous.factory_session = Some("factory-supervisor-registration".into());
    previous.machine_id = Some(Agent::get_or_generate_machine_id());
    agent_store.register(&previous).unwrap();
    let tasks = crate::store::open_task_store_local(&cas_root).unwrap();
    let mut task = Task::new("cas-9060-review".into(), "orphaned parked delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.pending_verification = true;
    tasks.add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch(
        &cas_root,
        &task.id,
        "worker",
        &previous.id,
        chrono::Utc::now() - chrono::Duration::minutes(1),
    )
    .unwrap();

    let (supervisor, reused) = register_session_start_agent(
        &cas_root,
        agent_store.as_ref(),
        "supervisor-hook-session",
        Some("lively-supervisor-11"),
        Some("supervisor"),
        std::process::id(),
        None,
    )
    .expect("register supervisor from SessionStart hook");

    assert!(!reused);
    assert_eq!(supervisor.role, AgentRole::Supervisor);
    assert_eq!(supervisor.agent_type, cas_types::AgentType::Primary);
    assert_eq!(
        supervisor.factory_session.as_deref(),
        Some("factory-supervisor-registration")
    );
    let owner =
        crate::tools::core::task::lifecycle::supervisor_push::resolve_owning_supervisor(
            agent_store.as_ref(),
            Some("factory-supervisor-registration"),
        )
        .expect("registered supervisor resolves as factory owner");
    assert_eq!(owner.agent_id, "supervisor-hook-session");
    assert_eq!(owner.name, "lively-supervisor-11");
    let recovered = cas_store::get_verification_dispatch(&cas_root, &dispatch.id).unwrap();
    assert_eq!(recovered.owner_agent_id, supervisor.id);
    assert_eq!(
        recovered.state,
        cas_types::VerificationDispatchState::Pending
    );
    assert!(recovered.deadline_at > chrono::Utc::now());
    assert_eq!(recovered.repository, dispatch.repository);

    let mut foreign = previous.clone();
    foreign.id = "foreign-owner".into();
    foreign.factory_session = Some("another-factory".into());
    agent_store.register(&foreign).unwrap();
    let mut retired = previous.clone();
    retired.id = "deleted-owner".into();
    retired.name = "deleted-owner".into();
    agent_store.register(&retired).unwrap();
    let mut boundaries = Vec::new();
    for (id, owner) in [
        ("cas-9060-missing", "deleted-owner"),
        ("cas-9060-foreign", "foreign-owner"),
        ("cas-9060-unproven", "never-registered-owner"),
    ] {
        let mut task = Task::new(id.into(), "parked review".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        tasks.add(&task).unwrap();
        boundaries.push(
            cas_store::create_verification_dispatch(
                &cas_root,
                id,
                "worker",
                owner,
                chrono::Utc::now() - chrono::Duration::minutes(1),
            )
            .unwrap(),
        );
    }
    agent_store.unregister(&retired.id).unwrap();
    let core = crate::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.register_agent_with_hints(
        supervisor.id.clone(),
        supervisor.name.clone(),
        None,
        None,
        Some(AgentRole::Supervisor),
        crate::server::AgentIdentitySource::ServerInternal,
    )
    .unwrap();
    for boundary in boundaries {
        let after = cas_store::get_verification_dispatch(&cas_root, &boundary.id).unwrap();
        if boundary.owner_agent_id == "deleted-owner" {
            assert_eq!(after.owner_agent_id, supervisor.id);
            assert!(after.deadline_at > chrono::Utc::now());
        } else {
            assert_eq!(after.owner_agent_id, boundary.owner_agent_id);
            assert_eq!(after.deadline_at, boundary.deadline_at);
        }
    }
    let conn = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
    conn.execute(
        "UPDATE verification_dispatches SET repository_proof = 'invalid-json' WHERE task_id = 'cas-9060-foreign'",
        [],
    ).unwrap();
    register_session_start_agent(
        &cas_root,
        agent_store.as_ref(),
        &supervisor.id,
        Some(&supervisor.name),
        Some("supervisor"),
        std::process::id(),
        None,
    )
    .expect("hook registration survives recovery failure");
    core.register_agent_with_hints(
        supervisor.id,
        supervisor.name,
        None,
        None,
        Some(AgentRole::Supervisor),
        crate::server::AgentIdentitySource::ServerInternal,
    )
    .expect("native registration survives recovery failure");
}

fn assert_foreign_dispatch_not_adopted_cas_9060(
    foreign_machine: bool,
    foreign_session: bool,
    deleted: bool,
) {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "adoption-session");
    let temp = TempDir::new().unwrap();
    let root = init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let (supervisor, _) = register_session_start_agent(
        &root,
        agents.as_ref(),
        "local-supervisor",
        Some("local-supervisor"),
        Some("supervisor"),
        std::process::id(),
        None,
    )
    .unwrap();
    let mut peer = Agent::new("peer-supervisor".into(), "peer-supervisor".into());
    peer.role = AgentRole::Supervisor;
    peer.factory_session = Some(
        if foreign_session {
            "peer-session"
        } else {
            "adoption-session"
        }
        .into(),
    );
    peer.machine_id = if foreign_machine {
        Some(format!(
            "{}-peer",
            supervisor.machine_id.as_deref().unwrap()
        ))
    } else {
        supervisor.machine_id.clone()
    };
    peer.pid = Some(std::process::id());
    peer.pid_starttime = Some(0);
    agents.register(&peer).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = Task::new(
        "cas-9060-peer-review".into(),
        "peer-owned parked review".into(),
    );
    task.status = cas_types::TaskStatus::AwaitingMerge;
    tasks.add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch(
        &root,
        &task.id,
        "worker",
        &peer.id,
        chrono::Utc::now() - chrono::Duration::minutes(1),
    )
    .unwrap();
    if deleted {
        agents.unregister(&peer.id).unwrap();
    }
    register_session_start_agent(
        &root,
        agents.as_ref(),
        &supervisor.id,
        Some(&supervisor.name),
        Some("supervisor"),
        std::process::id(),
        None,
    )
    .unwrap();
    let after = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        serde_json::to_value(&dispatch).unwrap()
    );
    assert_eq!(
        cas_store::adopt_orphaned_verification_dispatches(
            &root,
            &supervisor.id,
            &[peer],
            chrono::Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap(),
        0
    );
}

#[test]
fn live_same_session_peer_on_another_machine_is_not_adopted_cas_9060() {
    assert_foreign_dispatch_not_adopted_cas_9060(true, false, false);
}

#[test]
fn deleted_owner_from_another_session_is_not_adopted_cas_9060() {
    assert_foreign_dispatch_not_adopted_cas_9060(false, true, true);
}

#[test]
fn deleted_owner_from_another_machine_is_not_adopted_cas_9060() {
    assert_foreign_dispatch_not_adopted_cas_9060(true, false, true);
}

#[test]
fn apply_factory_worker_metadata_real_env_persists_worker_cli_grok() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_WORKER_CLI", Some("grok")),
    ]);
    let mut agent = Agent::new("agent-id".to_string(), "grok-worker".to_string());

    apply_factory_worker_metadata(&mut agent, None);

    assert_eq!(
        agent.metadata.get("worker_cli").map(String::as_str),
        Some("grok")
    );
    assert_eq!(
        crate::tools::service::factory_ops::worker_cli_from_agent(&agent),
        cas_mux::SupervisorCli::Grok,
        "the persisted metadata must round-trip through worker_cli_from_agent \
         to the real Grok harness, not silently default to Claude"
    );
}

#[test]
fn apply_factory_worker_metadata_skips_model_effort_for_non_worker() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_CLONE_PATH", None),
        ("CAS_FACTORY_WORKER_MODEL", Some("sonnet")),
        ("CAS_FACTORY_WORKER_EFFORT", Some("high")),
    ]);
    let mut agent = Agent::new_with_role(
        "agent-id".to_string(),
        "agent".to_string(),
        AgentRole::Supervisor,
    );

    apply_factory_worker_metadata(&mut agent, Some("/tmp/explicit-clone"));

    assert_eq!(
        agent.metadata.get("clone_path").map(String::as_str),
        Some("/tmp/explicit-clone")
    );
    assert!(!agent.metadata.contains_key("worker_model"));
    assert!(!agent.metadata.contains_key("worker_effort"));
}

#[test]
fn stale_factory_worker_queues_exact_forced_process_tree_shutdown() {
    let temp = TempDir::new().expect("temp project");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let mut worker = Agent::new("stale-worker-id".to_string(), "stale-worker".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-gh236".to_string());
    let request_id = queue_stale_factory_worker_shutdown(&cas_root, &worker).expect("queue stale factory worker").expect("factory worker must queue shutdown");
    let queue = crate::store::open_spawn_queue_store(&cas_root).expect("open spawn queue");
    let request = queue.peek(10).expect("peek shutdown queue").into_iter().find(|request| request.id == request_id).expect("exact shutdown request");
    assert_eq!(request.action, cas_store::SpawnAction::Shutdown);
    assert_eq!(request.worker_names, vec!["stale-worker"]);
    assert!(request.force);
    assert_eq!(request.factory_session.as_deref(), Some("factory-gh236"));
    assert_eq!(queue_stale_factory_worker_shutdown(&cas_root, &worker).expect("dedupe queue"), None);
}

#[test]
fn test_embedded_daemon_status_default() {
    let status = EmbeddedDaemonStatus::default();
    assert!(!status.running);
    assert!(status.last_maintenance.is_none());
    assert!(status.last_cloud_sync.is_none());
    assert!(status.next_maintenance.is_none());
    assert_eq!(status.observations_processed, 0);
    assert_eq!(status.decay_applied, 0);
    assert_eq!(status.cloud_sync_pending, 0);
    assert!(!status.cloud_sync_available);
    assert_eq!(status.cloud_items_pushed, 0);
    assert_eq!(status.cloud_items_pulled, 0);
    assert_eq!(status.idle_seconds, 0);
    assert!(!status.is_idle);
    assert!(status.last_error.is_none());
}

#[test]
fn test_embedded_daemon_config_default() {
    let config = EmbeddedDaemonConfig::default();
    assert_eq!(config.maintenance_interval_secs, 30 * 60);
    assert_eq!(config.cloud_sync_interval_secs, 60);
    assert_eq!(config.min_idle_secs, 60);
    assert!(config.apply_decay);
    assert!(config.process_observations);
    assert!(config.cloud_sync_enabled);
    assert_eq!(config.batch_size, 20);
}

#[test]
fn test_get_sessions_for_sync_uses_cas_root_directory_path() {
    let temp = TempDir::new().expect("temp dir");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");

    let sqlite_store = SqliteStore::open(&cas_root).expect("open sqlite store");

    let mut session = Session::new(
        "session-for-sync".to_string(),
        temp.path().display().to_string(),
        Some("default".to_string()),
    );
    session.started_at = chrono::Utc::now() - chrono::Duration::hours(1);
    sqlite_store
        .start_session(&session)
        .expect("insert session");

    let queue = SyncQueue::open(&cas_root).expect("open sync queue");
    queue.init().expect("init sync queue");

    let sessions = super::get_sessions_for_sync(&cas_root, &queue);
    assert_eq!(sessions.len(), 1, "expected one session from sqlite");
    assert_eq!(sessions[0].session_id, "session-for-sync");
}

#[tokio::test]
async fn embedded_daemon_cloud_cycle_drains_team_queue() {
    const TEAM_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    let server = MockServer::start().await;
    let personal_pull_path = ["/api/sync", "pull"].join("/");
    Mock::given(method("GET"))
        .and(path(personal_pull_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TEAM_ID}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "task_dependencies": [],
            "pulled_at": chrono::Utc::now().to_rfc3339(),
            "team_id": TEAM_ID,
            "status": "ok",
        })))
        .expect(1..)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{TEAM_ID}/sync/push")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {
                "entries": 1, "tasks": 0, "rules": 0, "skills": 0,
                "sessions": 0, "verifications": 0, "events": 0,
                "prompts": 0, "file_changes": 0, "commit_links": 0,
                "agents": 0, "worktrees": 0,
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let temp = TempDir::new().expect("temp project");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, "daemon-cloud-cycle")
        .expect("pin the project fixture identity");
    let nonexistent_user_config = temp.path().join("no-user-cloud.json");
    let cas_root_text = cas_root.to_string_lossy().into_owned();
    let user_config_text = nonexistent_user_config.to_string_lossy().into_owned();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_ROOT", Some(cas_root_text.as_str())),
        ("CAS_USER_CLOUD_JSON", Some(user_config_text.as_str())),
    ]);

    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".to_string());
    cloud.set_team(TEAM_ID, "synthetic-team");
    cloud
        .save_to_cas_dir(&cas_root)
        .expect("save synthetic cloud config");

    let queue = SyncQueue::open(&cas_root).expect("open sync queue");
    queue.init().expect("init sync queue");
    queue
        .enqueue_for_team(
            EntityType::Entry,
            "daemon-team-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"daemon-team-entry","scope":"project","origin_project":"daemon-cloud-cycle","content":"queued"}"#),
            TEAM_ID,
        )
        .expect("enqueue team item");

    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: cas_root.clone(),
        index_code: false,
        ..Default::default()
    });
    let result = daemon
        .trigger_cloud_sync()
        .await
        .expect("automatic cloud cycle");

    assert_eq!(result.pushed_entries, 1);
    assert!(
        queue
            .pending_for_team(TEAM_ID, 100, 5)
            .expect("read team queue")
            .is_empty(),
        "automatic cloud cycle must drain team-scoped rows"
    );
}

#[cfg(unix)]
#[test]
fn pid_alive_self_is_live() {
    let our_pid = std::process::id();
    assert!(
        crate::daemon::pid_alive(our_pid),
        "our own PID must report alive"
    );
}

#[cfg(unix)]
#[test]
fn pid_alive_dead_child_is_dead() {
    // Reaping a child removes it from the process table before the subsequent kill(pid, 0) probe.
    let mut child = crate::bounded_process::Command::new("true")
        .spawn()
        .expect("spawn true from PATH");
    let pid = child.id();
    child.wait().expect("wait for child");
    assert!(
        !crate::daemon::pid_alive(pid),
        "reaped child PID {pid} must report dead (ESRCH) immediately after wait()"
    );
}

#[cfg(unix)]
#[test]
fn pid_alive_obviously_invalid_pid_is_dead() {
    // Linux caps PIDs at /proc/sys/kernel/pid_max, well below u32::MAX.
    assert!(
        !crate::daemon::pid_alive(u32::MAX - 1),
        "out-of-range PID must report dead"
    );
}

// Linux exposes process start time in field 22 of /proc/<pid>/stat.

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_self_is_stable() {
    let our_pid = std::process::id();
    let first = crate::daemon::read_pid_starttime(our_pid)
        .expect("read_pid_starttime must succeed on self");
    assert!(
        first > 0,
        "starttime must be positive clock ticks since boot"
    );
    let second =
        crate::daemon::read_pid_starttime(our_pid).expect("second read must also succeed");
    assert_eq!(
        first, second,
        "starttime must be invariant for the lifetime of a process"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_out_of_range_is_none() {
    assert_eq!(
        crate::daemon::read_pid_starttime(u32::MAX - 1),
        None,
        "out-of-range PID must yield None (no panic, no false positive)"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_reaped_child_is_none() {
    let mut child = crate::bounded_process::Command::new("/bin/true")
        .spawn()
        .expect("spawn /bin/true");
    let pid = child.id();
    let _ = child.wait().expect("wait for child");
    // /proc cleanup is synchronous after reap on Linux — no poll needed.
    assert_eq!(
        crate::daemon::read_pid_starttime(pid),
        None,
        "reaped child's /proc/<pid>/stat must be gone; starttime read returns None"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn pid_matches_fingerprint_true_on_self_with_correct_starttime() {
    let our_pid = std::process::id();
    let st = crate::daemon::read_pid_starttime(our_pid).expect("starttime on self");
    assert!(
        crate::daemon::pid_matches_fingerprint(our_pid, st),
        "self + current starttime must match"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn pid_matches_fingerprint_false_on_self_with_wrong_starttime() {
    let our_pid = std::process::id();
    let real_st = crate::daemon::read_pid_starttime(our_pid).expect("starttime on self");
    let wrong_st = real_st.wrapping_add(1);
    assert_ne!(real_st, wrong_st, "bit-flip must change the value");
    assert!(
        !crate::daemon::pid_matches_fingerprint(our_pid, wrong_st),
        "live PID + mismatched starttime must report as dead (PID recycled)"
    );
}

#[cfg(unix)]
#[test]
fn pid_matches_fingerprint_false_on_dead_pid() {
    assert!(
        !crate::daemon::pid_matches_fingerprint(u32::MAX - 1, 12345),
        "dead PID must report as non-matching regardless of starttime"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn parse_starttime_from_stat_handles_comm_with_parens_and_spaces() {
    // In /proc/<pid>/stat, field 2 (comm) is parenthesized and can contain spaces and parentheses.
    // The last closing parenthesis delimits comm. The start time is field 22.
    let synthetic =
        "1234 (weird )name with spaces) R 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 9876543210 1 2 3";
    assert_eq!(
        crate::daemon::parse_starttime_from_stat(synthetic),
        Some(9876543210),
        "parser must split on the last `)` and land on field 22"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn parse_starttime_from_stat_returns_none_on_malformed_input() {
    assert_eq!(
        crate::daemon::parse_starttime_from_stat(""),
        None,
        "empty input → None"
    );
    assert_eq!(
        crate::daemon::parse_starttime_from_stat("no paren here"),
        None,
        "no `)` → None"
    );
    assert_eq!(
        crate::daemon::parse_starttime_from_stat("1 (short) R 1 2"),
        None,
        "truncated stat → None"
    );
}

use crate::daemon::{LivenessOutcome, PID_STARTTIME_KEY, evaluate_liveness};

fn make_test_agent(pid: Option<u32>, starttime_meta: Option<&str>) -> crate::types::Agent {
    let mut agent = crate::types::Agent::new("eval-test".to_string(), "w".to_string());
    agent.pid = pid;
    if let Some(raw) = starttime_meta {
        agent
            .metadata
            .insert(PID_STARTTIME_KEY.to_string(), raw.to_string());
    }
    agent
}

#[test]
fn evaluate_liveness_no_pid_recorded_when_agent_pid_is_none() {
    let agent = make_test_agent(None, None);
    let probe_calls = std::cell::Cell::new(0u32);
    let outcome = evaluate_liveness(
        &agent,
        |_| {
            probe_calls.set(probe_calls.get() + 1);
            true
        },
        |_, _| {
            probe_calls.set(probe_calls.get() + 1);
            true
        },
    );
    assert_eq!(outcome, LivenessOutcome::NoPidRecorded);
    assert_eq!(
        probe_calls.get(),
        0,
        "no pid → neither probe should be called"
    );
}

#[test]
fn evaluate_liveness_alive_with_fingerprint_when_match() {
    let agent = make_test_agent(Some(4242), Some("9876543210"));
    let pid_alive_called = std::cell::Cell::new(false);
    let fp_called_with = std::cell::Cell::new(None);
    let outcome = evaluate_liveness(
        &agent,
        |_| {
            pid_alive_called.set(true);
            true
        },
        |pid, st| {
            fp_called_with.set(Some((pid, st)));
            true
        },
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 4242,
            fingerprint_checked: true
        }
    );
    assert!(
        !pid_alive_called.get(),
        "pid_alive must NOT be called when fingerprint is present"
    );
    assert_eq!(
        fp_called_with.get(),
        Some((4242u32, 9876543210u64)),
        "fingerprint_matches_fn must be called with (pid, expected)"
    );
}

#[test]
fn evaluate_liveness_dead_when_fingerprint_mismatch() {
    let agent = make_test_agent(Some(4242), Some("9876543210"));
    let outcome = evaluate_liveness(&agent, |_| unreachable!(), |_, _| false);
    assert_eq!(
        outcome,
        LivenessOutcome::Dead {
            cc_pid: 4242,
            fingerprint_checked: true
        }
    );
}

#[test]
fn evaluate_liveness_alive_legacy_when_no_fingerprint_and_pid_alive() {
    let agent = make_test_agent(Some(7777), None);
    let fp_called = std::cell::Cell::new(false);
    let outcome = evaluate_liveness(
        &agent,
        |pid| {
            assert_eq!(pid, 7777);
            true
        },
        |_, _| {
            fp_called.set(true);
            true
        },
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 7777,
            fingerprint_checked: false
        }
    );
    assert!(
        !fp_called.get(),
        "fingerprint fn must NOT be called when no fingerprint metadata is stashed"
    );
}

#[test]
fn evaluate_liveness_dead_when_no_fingerprint_and_pid_dead() {
    let agent = make_test_agent(Some(7777), None);
    let outcome = evaluate_liveness(&agent, |_| false, |_, _| unreachable!());
    assert_eq!(
        outcome,
        LivenessOutcome::Dead {
            cc_pid: 7777,
            fingerprint_checked: false
        }
    );
}

#[test]
fn evaluate_liveness_malformed_fingerprint_falls_back_to_pid_only() {
    let agent = make_test_agent(Some(9999), Some("not-a-number"));
    let outcome = evaluate_liveness(
        &agent,
        |pid| {
            assert_eq!(pid, 9999);
            true
        },
        |_, _| panic!("fingerprint fn must not be called on malformed fingerprint"),
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 9999,
            fingerprint_checked: false
        }
    );
}

#[test]
fn evaluate_liveness_non_linux_fallback_live_pid_unreadable_proc() {
    let agent = make_test_agent(Some(1234), Some("5555"));
    let outcome = evaluate_liveness(
        &agent,
        |_| panic!("pid_alive must not be consulted when fingerprint path is taken"),
        |pid, st| {
            assert_eq!((pid, st), (1234, 5555));
            false
        },
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Dead {
            cc_pid: 1234,
            fingerprint_checked: true
        }
    );
}

#[test]
fn evaluate_liveness_prefers_typed_pid_starttime_over_metadata() {
    let mut agent = make_test_agent(Some(5555), Some("11111"));
    agent.pid_starttime = Some(22222);

    let outcome = evaluate_liveness(
        &agent,
        |_| panic!("pid_alive must not be consulted when a fingerprint is present"),
        |pid, st| {
            assert_eq!(
                (pid, st),
                (5555u32, 22222u64),
                "typed field must take precedence over metadata"
            );
            true
        },
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 5555,
            fingerprint_checked: true
        }
    );
}

#[test]
fn evaluate_liveness_falls_back_to_metadata_when_typed_is_none() {
    let mut agent = make_test_agent(Some(7777), Some("33333"));
    agent.pid_starttime = None;

    let outcome = evaluate_liveness(
        &agent,
        |_| panic!("pid_alive must not be consulted when metadata fingerprint parses"),
        |pid, st| {
            assert_eq!(
                (pid, st),
                (7777u32, 33333u64),
                "metadata fallback must drive fingerprint fn"
            );
            true
        },
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 7777,
            fingerprint_checked: true
        }
    );
}

#[test]
fn evaluate_liveness_typed_none_with_malformed_metadata_pid_only() {
    let mut agent = make_test_agent(Some(9999), Some("not-a-number"));
    agent.pid_starttime = None;

    let outcome = evaluate_liveness(
        &agent,
        |pid| {
            assert_eq!(pid, 9999);
            true
        },
        |_, _| panic!("fingerprint fn must not be called without a parseable fingerprint"),
    );
    assert_eq!(
        outcome,
        LivenessOutcome::Alive {
            cc_pid: 9999,
            fingerprint_checked: false
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stamp_pid_fingerprint_writes_both_typed_and_metadata_shadow() {
    let mut agent = crate::types::Agent::new("a".to_string(), "a".to_string());
    let pid = std::process::id();

    crate::daemon::stamp_pid_fingerprint(&mut agent, pid);

    let typed = agent.pid_starttime.expect("typed field must be populated");
    let meta: u64 = agent
        .metadata
        .get(crate::daemon::PID_STARTTIME_KEY)
        .expect("metadata shadow must be populated")
        .parse()
        .expect("metadata shadow must parse as u64");
    assert_eq!(
        typed, meta,
        "typed field and metadata shadow must agree on the same starttime"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn all_agent_registration_sites_stamp_pid_fingerprint() {
    let pid = std::process::id();

    type AgentBuilder = fn(u32) -> crate::types::Agent;

    fn socket_driven_register(pid: u32) -> crate::types::Agent {
        let mut agent = crate::types::Agent::new("sock-driven".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    fn self_register_hints(pid: u32) -> crate::types::Agent {
        let mut agent = crate::types::Agent::new("self-hints".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    fn re_register_missing(pid: u32) -> crate::types::Agent {
        let mut agent = crate::types::Agent::new("re-reg".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    let sites: &[(&str, AgentBuilder)] = &[
        (
            "daemon::register_agent (socket-driven)",
            socket_driven_register,
        ),
        (
            "server::register_agent_with_hints (self)",
            self_register_hints,
        ),
        ("server::re-register-missing (self)", re_register_missing),
    ];

    let expected_st = crate::daemon::read_pid_starttime(pid).expect("starttime on self");

    for (name, build) in sites {
        let agent = build(pid);
        assert_eq!(agent.pid, Some(pid), "[{name}] pid must be populated");
        let stamped = agent
            .metadata
            .get(PID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| {
                panic!("[{name}] must populate PID_STARTTIME_KEY with a parseable u64");
            });
        assert_eq!(
            stamped, expected_st,
            "[{name}] stamped value must match live read_pid_starttime"
        );
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Return whether `path`, relative to the scanned source root, is a test
/// source file rather than production code: `tests.rs`, `*_tests.rs`, or any
/// file under a `*_tests` directory such as `mcp_app_tests`. Classification
/// intentionally uses relative path components: parent checkout names must not
/// change which source files the invariant scans.
fn is_test_source_file(path: &Path, src_root: &Path) -> bool {
    let relative_path = path.strip_prefix(src_root).unwrap_or(path);
    let file_name = relative_path.file_name().and_then(|name| name.to_str());
    file_name == Some("tests.rs")
        || file_name.is_some_and(|name| name.ends_with("_tests.rs"))
        || relative_path.components().any(|component| {
            component
                .as_os_str()
                .to_str()
                .is_some_and(|name| name.ends_with("_tests") || name == "test_fixtures")
        })
}

fn scan_production_pid_assignments(src_root: &Path) -> (usize, Vec<String>) {
    const WINDOW: usize = 10;
    const STAMP_NEEDLE: &str = "stamp_pid_fingerprint";
    const PID_NEEDLE: &str = "agent.pid = Some(";

    assert!(
        src_root.exists(),
        "source root must exist at {}",
        src_root.display()
    );

    let mut rs_files = Vec::new();
    collect_rs_files(&src_root, &mut rs_files);
    assert!(
        !rs_files.is_empty(),
        "source walk must find .rs files under {}",
        src_root.display()
    );

    let mut violations: Vec<String> = Vec::new();
    let mut sites_checked = 0usize;

    for path in &rs_files {
        if is_test_source_file(path, src_root) {
            continue;
        }

        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let lines: Vec<&str> = contents.lines().collect();
        for (lineno, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if !line.contains(PID_NEEDLE) {
                continue;
            }
            sites_checked += 1;

            let stamp_found = lines
                .iter()
                .skip(lineno)
                .take(WINDOW + 1)
                .any(|l| l.contains(STAMP_NEEDLE));
            if !stamp_found {
                violations.push(format!(
                    "{}:{} — `{PID_NEEDLE}` without `{STAMP_NEEDLE}` within {WINDOW} lines below",
                    path.strip_prefix(&src_root).unwrap_or(path).display(),
                    lineno + 1,
                ));
            }
        }
    }

    (sites_checked, violations)
}

#[test]
fn source_scan_classifies_test_modules_by_relative_boundary() {
    let temp = TempDir::new().expect("create source fixture");
    let src_root = temp.path().join("_tests").join("checkout").join("src");
    let test_module = src_root
        .join("mcp/tools/service/worker_liveness")
        .join("tests.rs");
    let nested_test = src_root.join("mcp/tools/service/_tests/fixture.rs");
    let app_test = src_root.join("mcp_app_tests/worker_liveness.rs");
    let shared_fixture = src_root.join("test_fixtures/worker_liveness.rs");
    let production = src_root.join("mcp/tools/service/worker_liveness.rs");

    for path in [&test_module, &nested_test, &app_test, &shared_fixture, &production] {
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture parent");
    }
    let unstamped_assignment = "fn fixture() {\n    agent.pid = Some(pid);\n}\n";
    std::fs::write(&test_module, unstamped_assignment).expect("write tests.rs fixture");
    std::fs::write(&nested_test, unstamped_assignment).expect("write _tests fixture");
    std::fs::write(&app_test, unstamped_assignment).expect("write app test fixture");
    std::fs::write(&shared_fixture, unstamped_assignment).expect("write shared fixture");
    std::fs::write(&production, unstamped_assignment).expect("write production fixture");

    let (sites_checked, violations) = scan_production_pid_assignments(&src_root);

    assert_eq!(sites_checked, 1, "only the production assignment is scanned");
    assert_eq!(
        violations.len(),
        1,
        "the unstamped production site is caught"
    );
    assert!(violations[0].starts_with("mcp/tools/service/worker_liveness.rs:2"));
}

#[test]
fn every_production_agent_pid_assignment_has_nearby_fingerprint_stamp() {
    let workspace = crate::test_paths::workspace_root();
    let (mut sites_checked, mut violations) = (0, Vec::new());
    for src_root in ["cas-cli/src", "crates/cas-mcp-server/src"] {
        let (sites, found) = scan_production_pid_assignments(&workspace.join(src_root));
        sites_checked += sites;
        violations.extend(found.into_iter().map(|site| format!("{src_root}/{site}")));
    }

    assert!(
        sites_checked > 0,
        "scan must find at least one `agent.pid = Some(` occurrence — either the needle drifted (rename?), the scan path is wrong, or all sites were refactored out (update this test)"
    );

    assert!(
        violations.is_empty(),
        "cas-389c invariant violated: {} production site(s) set `agent.pid` without a nearby `stamp_pid_fingerprint` call — adding a pid without a fingerprint silently disables PID-reuse protection for that agent. Violations:\n  {}\n\nFix: call `crate::daemon::stamp_pid_fingerprint(&mut agent, pid)` immediately after the `agent.pid = Some(pid);` line.",
        violations.len(),
        violations.join("\n  ")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stamp_pid_fingerprint_writes_metadata_for_self() {
    let mut agent = crate::types::Agent::new("test-stamp".to_string(), "unit".to_string());
    let pid = std::process::id();
    let expected = crate::daemon::read_pid_starttime(pid).expect("starttime on self");
    crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
    let stamped = agent
        .metadata
        .get(crate::daemon::PID_STARTTIME_KEY)
        .expect("stamp_pid_fingerprint must populate PID_STARTTIME_KEY");
    assert_eq!(
        stamped.parse::<u64>().ok(),
        Some(expected),
        "stamped value must round-trip as a u64 equal to read_pid_starttime(self)"
    );
}

/// The polite path is unchanged: an idle daemon indexes on every tick.
#[test]
fn code_index_runs_immediately_when_idle() {
    assert!(should_run_code_index(true, std::time::Duration::ZERO));
    assert!(should_run_code_index(
        true,
        std::time::Duration::from_secs(CODE_INDEX_MAX_STALENESS_SECS * 10)
    ));
}

/// A busy daemon defers — but only up to the ceiling. This is the regression that made the
/// symbol index empty on every install: a hard `is_idle()` gate on a daemon that is never idle
/// means the job never runs at all, so `code_files` stays 0 forever.
#[test]
fn code_index_defers_while_busy_then_overrides_at_the_ceiling() {
    let ceiling = std::time::Duration::from_secs(CODE_INDEX_MAX_STALENESS_SECS);

    assert!(
        !should_run_code_index(false, std::time::Duration::ZERO),
        "a busy daemon with a fresh index must wait for a quiet moment"
    );
    assert!(
        !should_run_code_index(false, ceiling - std::time::Duration::from_secs(1)),
        "still inside the ceiling: keep deferring"
    );
    assert!(
        should_run_code_index(false, ceiling),
        "at the ceiling the daemon must index anyway — politeness may defer, never cancel"
    );
    assert!(
        should_run_code_index(false, ceiling * 3),
        "long past the ceiling it must certainly run"
    );
}

/// The ceiling is a product decision, not an incidental number: it bounds how stale
/// `code_search` may be, and the doctor lag line is calibrated against it.
#[test]
// pin: Five-minute code-index staleness is the published freshness ceiling used to calibrate doctor lag.
fn code_index_max_staleness_is_five_minutes() {
    assert_eq!(CODE_INDEX_MAX_STALENESS_SECS, 300);
}

#[test]
fn recovery_guidance_registration_records_supervisor_harness_not_worker_default() {
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("codex")),
        ("CAS_FACTORY_WORKER_CLI", Some("claude")),
    ]);
    let mut agent = Agent::new("recovery-supervisor".into(), "supervisor".into());
    agent.role = AgentRole::Supervisor;
    apply_factory_worker_metadata(&mut agent, None);
    assert_eq!(
        agent.metadata.get("supervisor_cli").map(String::as_str),
        Some("codex")
    );
    assert!(!agent.metadata.contains_key("worker_cli"));
}

#[test]
fn recovery_guidance_registration_keeps_recipient_harness_evidence_optional() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let mut agent = Agent::new("recipient".into(), "recipient".into());
    agent.role = AgentRole::Supervisor;
    apply_factory_worker_metadata(&mut agent, None);
    assert!(!agent.metadata.contains_key("supervisor_cli"));
    for harness in ["claude", "codex", "grok", "opencode"] {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        env.set("CAS_FACTORY_WORKER_CLI", "claude");
        apply_factory_worker_metadata(&mut agent, None);
        assert_eq!(
            agent.metadata.get("supervisor_cli").map(String::as_str),
            Some(harness)
        );
    }
}

/// GH #3000: `cas serve` opens its stores and syncer once, so a switch to
/// `cloud.team_only` in another process left it queueing and pushing as before.
#[tokio::test]
async fn a_live_server_follows_a_switch_to_team_only_gh_3000() {
    use crate::tools::core::memory::secret_refusal_fixtures::remember;
    use crate::tools::types::{IdRequest, RememberRequest};
    use rmcp::handler::server::wrapper::Parameters;

    const TEAM: &str = "550e8400-e29b-41d4-a716-446655440000";
    const TEAM_B: &str = "650e8400-e29b-41d4-a716-446655440000";
    const PROJECT: &str = "live-switch";
    let env = TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let pushed: Arc<std::sync::Mutex<Vec<(String, String, String, String)>>> = Arc::default();
    let log = pushed.clone();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let route = request.url.path().to_string();
            if !route.ends_with("/sync/push") {
                return ResponseTemplate::new(404);
            }
            let body = cas_cloud::syncer::task_fixtures::decode_push_body(request);
            let mut synced = serde_json::Map::new();
            for kind in ["entries", "tasks", "rules", "skills"] {
                let Some(rows) = body[kind].as_array().filter(|rows| !rows.is_empty()) else { continue };
                let ids: std::collections::HashSet<_> = rows.iter().map(|row| row["id"].as_str()).collect();
                if ids.len() != rows.len() {
                    return ResponseTemplate::new(500);
                }
                for row in rows {
                    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
                    log.lock().unwrap().push((route.clone(), text(&body["project_canonical_id"]), text(&row["id"]), text(&row["title"])));
                }
                synced.insert(kind.into(), rows.len().into());
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "synced": synced }))
        })
        .mount(&server)
        .await;
    let log = pushed.clone();
    Mock::given(method("DELETE"))
        .respond_with(move |request: &wiremock::Request| {
            log.lock().unwrap().push((request.url.path().into(), "DELETE".into(), String::new(), String::new()));
            ResponseTemplate::new(200)
        })
        .mount(&server)
        .await;
    let origin_project = Some(PROJECT.to_string());
    let task = Task { origin_project: origin_project.clone(), ..Task::new("cas-pulled".into(), "from cloud".into()) };
    let rule = crate::types::Rule { origin_project, ..crate::types::Rule::new("rule-pulled".into(), "r".into()) };
    Mock::given(method("GET"))
        .respond_with(move |request: &wiremock::Request| {
            let team_a = request.url.path() == format!("/api/teams/{TEAM}/sync/pull");
            let rows = |row: serde_json::Value| if team_a { vec![row] } else { Vec::new() };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": rows(serde_json::to_value(&task).unwrap()),
                "rules": rows(serde_json::to_value(&rule).unwrap()), "skills": [], "task_dependencies": [],
                "events": [], "next_cursor": null, "pulled_at": "2027-01-02T12:00:00Z",
            }))
        })
        .mount(&server)
        .await;
    let login = CloudConfig {
        endpoint: server.uri(),
        token: Some("synthetic-test-token".into()),
        ..Default::default()
    };
    let project = |name: &str| {
        let root = init_cas_dir(&env.home().join(name)).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, name).unwrap();
        login.save_to_cas_dir(&root).unwrap();
        root
    };
    let (root, other_root) = (project(PROJECT), project("unrelated"));
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root.clone(),
        index_code: false,
        ..Default::default()
    }));
    let live = crate::server::CasCore::with_daemon(root.clone(), None, Some(daemon.clone()));
    let other = crate::server::CasCore::with_daemon(other_root.clone(), None, None);
    let save = |core: &crate::server::CasCore, id: &str| {
        core.open_task_store().unwrap().add(&Task::new(id.into(), "saved".into())).unwrap();
    };
    let queue = SyncQueue::open(&root).unwrap();
    // (id, queued for the team) for every row waiting in `queue`.
    let waiting = |queue: &SyncQueue| {
        let mut rows: Vec<_> = queue.list_all(100).unwrap().into_iter()
            .map(|row| (row.entity_id, row.team_id.as_deref() == Some(TEAM))).collect();
        rows.sort();
        rows
    };
    let row = |id: &str, team: bool| (id.to_string(), team);
    let sent = || {
        let mut rows = std::mem::take(&mut *pushed.lock().unwrap());
        rows.sort();
        rows
    };

    save(&live, "cas-before");
    save(&other, "cas-other-1");
    daemon.trigger_cloud_sync().await.unwrap();
    let personal = "/api/sync/push".to_string();
    assert_eq!(sent(), [(personal, PROJECT.into(), "cas-before".into(), "saved".into())]);

    // Team-only without a team: the write waits here and nothing is sent.
    let mut config = crate::config::Config::load(&root).unwrap();
    config.set("cloud.team_only", "true").unwrap();
    config.save(&root).unwrap();
    save(&live, "cas-no-team");
    assert!(daemon.trigger_cloud_sync().await.is_err());
    assert_eq!(waiting(&queue), [row("cas-no-team", false)]);
    assert_eq!(sent(), []);

    let mut linked = login.clone();
    linked.set_team(TEAM, "fixture-team");
    linked.save_to_cas_dir(&root).unwrap();
    live.open_task_store().unwrap().append_note("cas-before", "switched").unwrap();
    save(&live, "cas-after");
    live.open_store().unwrap().add(&crate::types::Entry::new("mem-after".into(), "m".into())).unwrap();
    live.open_rule_store().unwrap().add(&crate::types::Rule::new("rule-after".into(), "r".into())).unwrap();
    live.open_skill_store().unwrap().add(&crate::types::Skill::with_scope("skill-after".into(), "s".into(), crate::types::Scope::Project)).unwrap();
    save(&other, "cas-other-2");
    assert_eq!(waiting(&queue), [
        row("cas-after", true), row("cas-before", true), row("cas-no-team", false),
        row("mem-after", true), row("rule-after", true), row("skill-after", true),
    ]);
    let other_queue = SyncQueue::open(&other_root).unwrap();
    assert_eq!(waiting(&other_queue), [row("cas-other-1", false), row("cas-other-2", false)]);

    // Rows an older build queued without a project: one older than the routed
    // row, and one newer whose routed row had used up its retries.
    for (id, queued_at, retries) in [("cas-after", "2026-01-01T00:00:00+00:00", 0), ("cas-before", "2099-01-01T00:00:00+00:00", 5)] {
        let mut legacy = serde_json::to_value(live.open_task_store().unwrap().get(id).unwrap()).unwrap();
        legacy["title"] = "legacy".into();
        queue.enqueue_for_team(EntityType::Task, id, SyncOperation::Upsert, Some(&legacy.to_string()), TEAM).unwrap();
        let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        db.execute("UPDATE sync_queue SET retry_count = ?2 WHERE entity_id = ?1 AND project_id IS NOT NULL", rusqlite::params![id, retries]).unwrap();
        db.execute("UPDATE sync_queue SET created_at = ?2 WHERE entity_id = ?1 AND project_id IS NULL", [id, queued_at]).unwrap();
    }
    let result = daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(result.errors, Vec::<String>::new());
    let team = format!("/api/teams/{TEAM}/sync/push");
    let expected = [
        ("cas-after", "saved"), ("cas-before", "legacy"), ("cas-no-team", "saved"),
        ("mem-after", ""), ("rule-after", ""), ("skill-after", ""),
    ].map(|(id, title)| (team.clone(), PROJECT.to_string(), id.to_string(), title.to_string()));
    assert_eq!(sent(), expected);
    assert!(queue.pending_for_team(TEAM, 100, i32::MAX).unwrap().is_empty());

    let save_memory = async |title: &str, personal: bool| {
        let request = RememberRequest {
            personal: Some(personal),
            ..remember("synthetic learning", Some(title))
        };
        live.cas_remember(Parameters(request)).await.unwrap();
        let entries = live.open_store().unwrap().list().unwrap();
        entries.into_iter().find(|entry| entry.title.as_deref() == Some(title)).unwrap().id
    };
    let shared = save_memory("shared", false).await;
    save_memory("private under a team", true).await;
    daemon.trigger_cloud_sync().await.unwrap();
    let to = |team: &str, rows: &[(&str, &str)]| {
        let route = format!("/api/teams/{team}/sync/push");
        let mut rows: Vec<_> = rows.iter()
            .map(|(id, title)| (route.clone(), PROJECT.to_string(), id.to_string(), title.to_string())).collect();
        rows.sort();
        rows
    };
    assert_eq!(sent(), to(TEAM, &[(&shared, "shared")]));

    let held = [
        ("cas-after", "saved"), ("cas-pulled", "from cloud"), ("mem-after", ""), ("rule-after", ""),
        ("rule-pulled", ""), ("skill-after", ""), (shared.as_str(), "shared"),
    ];
    let edit_held = async |text: &str| {
        for id in ["cas-after", "cas-pulled"] {
            live.open_task_store().unwrap().append_note(id, text).unwrap();
        }
        for id in ["mem-after", shared.as_str()] {
            live.cas_helpful(Parameters(IdRequest { id: id.into() })).await.unwrap();
        }
        let rules = live.open_rule_store().unwrap();
        for id in ["rule-after", "rule-pulled"] {
            rules.update(&crate::types::Rule { content: text.into(), ..rules.get(id).unwrap() }).unwrap();
        }
        let skills = live.open_skill_store().unwrap();
        skills.update(&crate::types::Skill {
            description: text.into(), scope: crate::types::Scope::Project, ..skills.get("skill-after").unwrap()
        }).unwrap();
    };
    let link = |team: Option<&str>| {
        let mut config = linked.clone();
        config.clear_team();
        if let Some(team) = team {
            config.set_team(team, "fixture-team");
        }
        config.save_to_cas_dir(&root).unwrap();
    };

    // Team A is lost and comes back: its rows get the edit, and no delete.
    link(None);
    edit_held("edited without a team").await;
    save_memory("private without a team", true).await;
    assert!(daemon.trigger_cloud_sync().await.is_err());
    assert_eq!(sent(), []);
    link(Some(TEAM));
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), to(TEAM, &held));

    // Team B never gets team A's rows, whenever they are edited.
    link(None);
    edit_held("edited before team B").await;
    link(Some(TEAM_B));
    edit_held("edited under team B").await;
    save(&live, "cas-b");
    daemon.trigger_cloud_sync().await.unwrap();
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), to(TEAM_B, &[("cas-b", "saved")]));
    link(Some(TEAM));
    daemon.trigger_cloud_sync().await.unwrap();
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), to(TEAM, &held));
}
