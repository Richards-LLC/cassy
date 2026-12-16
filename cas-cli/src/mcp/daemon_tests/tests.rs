use crate::mcp::daemon::*;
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

    // Exercise stderr itself in a child without redirecting sibling tests.
    const CHILD: &str = "CAS_TEST_CLOSED_MCP_STDERR";
    const TEST: &str = "mcp::daemon::tests::watcher_and_socket_tolerate_disconnected_stderr";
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
    assert!(crate::mcp::socket::read_event(&mut server).await.is_none());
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
#[tokio::test]
async fn nested_harness_cannot_take_over_live_factory_identity_cas_b815() {
    use crate::hooks::{HookInput, handle_hook};
    use crate::mcp::server::CasCore;
    use crate::bounded_process::Command;
    use std::process::Stdio;

    struct Owner(std::process::Child);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // A disposable, independently live process owns the fixture. EOF ends it;
    // no sleeps, host PIDs, real factory rows or timing assumptions are needed.
    let owner = Owner(
        Command::new("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &project);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "factory-nested-review");
    env.set("CAS_HOOK_HARNESS", "codex");
    let agents = crate::store::open_agent_store(&root).unwrap();
    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root.clone(),
        index_code: false,
        ..Default::default()
    });
    for role in [AgentRole::Supervisor, AgentRole::Worker] {
        let id = format!("parent-{role}");
        env.set("CAS_SESSION_ID", &id);
        env.set("CAS_AGENT_NAME", "parent");
        env.set("CAS_AGENT_ROLE", role.to_string());
        let mut parent = Agent::new(id.clone(), "parent".into());
        parent.role = role;
        parent.factory_session = Some("factory-nested-review".into());
        parent.pid = Some(owner.0.id());
        stamp_pid_fingerprint(&mut parent, owner.0.id());
        agents.register(&parent).unwrap();

        let core = CasCore::with_daemon(root.clone(), None, None);
        assert!(
            core.register_agent(id.clone(), "parent".into(), None)
                .is_err(),
            "an inherited CAS_SESSION_ID must not bind another live {role}'s MCP identity"
        );
        assert!(core.get_registered_agent_id_read_only().is_err(),
            "read-only guidance must not cache another live {role}'s identity");
        assert!(core.get_agent_id().is_err(),
            "a refused read-only lookup must not authorize later tools");
        let nested_pid = std::process::id();
        for event in [
            DaemonEvent::SessionStart {
                session_id: id.clone(),
                agent_name: Some("parent".into()),
                agent_role: Some(role.to_string()),
                cc_pid: nested_pid,
                clone_path: None,
            },
            DaemonEvent::SessionEnd {
                session_id: id.clone(),
                cc_pid: Some(nested_pid),
            },
        ] {
            assert!(matches!(
                daemon.handle_socket_event(event).await,
                DaemonResponse::Error { .. }
            ));
        }
        assert!(
            matches!(
                daemon
                    .handle_socket_event(DaemonEvent::GetSession { cc_pid: nested_pid })
                    .await,
                DaemonResponse::NoSession
            ),
            "rejected registration must not publish the parent's identity in the socket map"
        );
        for event in ["SessionStart", "Stop", "SessionEnd"] {
            handle_hook(
                event,
                HookInput {
                    session_id: "nested-codex-thread".into(),
                    cwd: project.to_string_lossy().into_owned(),
                    hook_event_name: event.into(),
                    ..Default::default()
                },
            )
            .unwrap();
            let kept = agents
                .get(&id)
                .expect("nested lifecycle cannot retire its parent");
            assert_eq!(kept.pid, parent.pid, "{role}: {event}");
            assert_eq!(kept.status, parent.status, "{role}: {event}");
            assert_eq!(kept.factory_session, parent.factory_session);
        }
        // Identity isolation must preserve tool-policy enforcement even when
        // the caller belongs to a different process (verifier cas-b815).
        for (tool, tool_input) in [
            (
                "mcp__claude_ai_Slack__slack_send_message",
                serde_json::json!({
                    "channel": "synthetic-proof-channel", "text": "must not be sent"
                }),
            ),
            (
                "Write",
                serde_json::json!({
                    "file_path": env.home().join("outside-worktree.txt"), "content": "denied"
                }),
            ),
            ("Bash", serde_json::json!({"command": "cargo build"})),
        ] {
            if tool == "Bash" && role != AgentRole::Worker {
                continue;
            }
            let output = handle_hook(
                "PreToolUse",
                HookInput {
                    session_id: "nested-codex-thread".into(),
                    cwd: project.to_string_lossy().into_owned(),
                    hook_event_name: "PreToolUse".into(),
                    tool_name: Some(tool.into()),
                    tool_input: Some(tool_input),
                    ..Default::default()
                },
            )
            .unwrap();
            let wire = serde_json::to_value(output).unwrap();
            assert_eq!(
                wire.pointer("/hookSpecificOutput/permissionDecision")
                    .and_then(serde_json::Value::as_str),
                Some("deny"),
                "foreign-process {role} must retain {tool} policy denial: {wire}"
            );
            assert_eq!(agents.get(&id).unwrap().pid, parent.pid);
        }
        agents.heartbeat(&id).unwrap();
    }
    assert_eq!(
        agents.list(None).unwrap().len(),
        2,
        "no nested ghost identities"
    );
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
        // OpenCode-style legacy rows have a real MCP parent but no parent
        // fingerprint because its name was not recognised as a harness.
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

        // A reconnecting MCP must authenticate the same owner before treating
        // its old hostname as another machine, and refresh the persisted name.
        let mut renamed_again = agents.get(&id).unwrap();
        renamed_again.machine_id = previous.machine_id;
        agents.update(&renamed_again).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
        core.register_agent(id.clone(), id.clone(), None)
            .expect("MCP reconnect under the live owner survives a hostname change");
        assert_eq!(
            agents.get(&id).unwrap().machine_id,
            Some(Agent::get_or_generate_machine_id())
        );
    }
}

/// The actual daemon must keep pulling while its index worker is held, and
/// quality-event HTTP must not own the entity-sync lease.
#[tokio::test]
async fn cloud_pull_ticks_while_indexing_is_held_cas_154b() {
    use std::sync::atomic::AtomicUsize;
    let env = TestEnvGuard::temp_home();
    let root = init_cas_dir(&env.home().join("project")).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "pull-schedule").unwrap();
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-schedule-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let pulls = Arc::new(AtomicUsize::new(0));
    let pulled_again = Arc::new(tokio::sync::Notify::new());
    let count = pulls.clone();
    let again = pulled_again.clone();
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            if count.fetch_add(1, Ordering::SeqCst) == 1 { again.notify_one(); }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-11-12T00:00:00Z",
            }))
        }).mount(&server).await;
    let quality_seen = Arc::new(tokio::sync::Notify::new());
    let quality_released_entity = Arc::new(AtomicBool::new(false));
    let seen = quality_seen.clone();
    let released = quality_released_entity.clone();
    let lease_root = root.clone();
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/quality-events")))
        .respond_with(move |_: &wiremock::Request| {
            released.store(crate::cloud::sync_lease::SyncLease::try_acquire(&lease_root).unwrap().is_some(), Ordering::SeqCst);
            seen.notify_one();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"events": [], "next_cursor": null}))
        }).mount(&server).await;
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root, index_code: true, min_idle_secs: 0, code_index_interval_secs: 1000,
        cloud_sync_interval_secs: 2000, maintenance_interval_secs: 10000,
        index_history: false, index_history_docs: false, embed_drain: false,
        ..Default::default()
    }));
    let watcher = daemon.code_watcher.as_ref().unwrap().clone();
    let (locked, acquired) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = watcher.lock().unwrap();
        locked.send(()).unwrap();
        let _ = held.recv();
    });
    acquired.recv().unwrap();
    let worker = daemon.clone();
    let run = tokio::spawn(async move { worker.run().await });
    tokio::time::timeout(Duration::from_secs(10), quality_seen.notified()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1000)).await;
    daemon.code_index_started.notified().await;
    tokio::time::advance(Duration::from_secs(1000)).await;
    tokio::time::resume();
    let periodic_pull = tokio::time::timeout(Duration::from_secs(5), pulled_again.notified()).await;
    daemon.shutdown();
    drop(release);
    holder.join().unwrap();
    tokio::time::timeout(Duration::from_secs(10), run).await.unwrap().unwrap().unwrap();
    assert!(periodic_pull.is_ok(), "an indexing job suppressed the next scheduled pull");
    assert!(quality_released_entity.load(Ordering::SeqCst), "quality events retained the entity-sync lease");
}

/// cas-2c75: a shutdown that lands while the entity-sync worker is mid-pull
/// lets that pull finish, so the final sync gets the store lease and runs
/// instead of finding it busy and reporting nothing pending.
#[tokio::test]
async fn shutdown_mid_sync_still_runs_the_final_sync_cas_2c75() {
    use std::sync::atomic::AtomicUsize;
    let env = TestEnvGuard::temp_home();
    let root = init_cas_dir(&env.home().join("project")).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "shutdown-sync").unwrap();
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-shutdown-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    // Pull 1 is the startup sync; pull 2 is the worker's, still in flight at
    // shutdown; pull 3 can only be the final sync.
    let pulls = Arc::new(AtomicUsize::new(0));
    let worker_pulling = Arc::new(tokio::sync::Notify::new());
    let (count, pulling) = (pulls.clone(), worker_pulling.clone());
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            let body = ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-11-21T00:00:00Z",
            }));
            if count.fetch_add(1, Ordering::SeqCst) == 1 {
                pulling.notify_one();
                return body.set_delay(Duration::from_secs(3));
            }
            body
        }).mount(&server).await;
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root, index_code: false, min_idle_secs: 0, code_index_interval_secs: 1000,
        cloud_sync_interval_secs: 1, maintenance_interval_secs: 10000,
        index_history: false, index_history_docs: false, embed_drain: false,
        ..Default::default()
    }));
    let worker = daemon.clone();
    let run = tokio::spawn(async move { worker.run().await });
    tokio::time::timeout(Duration::from_secs(20), worker_pulling.notified()).await.unwrap();
    daemon.shutdown();
    tokio::time::timeout(Duration::from_secs(30), run).await.unwrap().unwrap().unwrap();
    assert_eq!(pulls.load(Ordering::SeqCst), 3, "the final sync found the store lease still held");
}

/// cas-f1fb: exercise the serve's real sync entrypoint, including the lease
/// around queue writes and HTTP. A hub sweep already in flight must win;
/// after it releases, the daemon must sync and keep competing holders out.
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

    // Observe contention at the network boundary, while run_cloud_sync is
    // still in flight. This also catches a lease dropped before HTTP begins.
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
    // The paced quality-ledger round is team-scoped too: with an empty local
    // ledger it skips the push and makes one pull of the team's events.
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
    // Legacy personal rows and sessions must not cause even an empty personal request.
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

/// cas-be49 / GH #161: a repeated SessionStart for a still-live factory
/// worker used to insert the fresh hook session id as a second agent row.
/// This is the narrow durable reproduction of the urgent-interrupt symptom:
/// the first row represents the eager MCP/bootstrap registration, then the
/// socket reports a different session id for the same Claude Code PID.
#[test]
fn repeated_factory_worker_session_start_reuses_live_pid_identity() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().expect("temp project");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let agent_store = crate::store::open_agent_store(&cas_root).expect("open agent store");
    let cc_pid = std::process::id();
    struct Bootstrap(std::process::Child);
    impl Drop for Bootstrap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // Hold an owned child on stdin, so PID liveness cannot depend on the
    // host assigning cc_pid + 1 to an unrelated short-lived process.
    let bootstrap = Bootstrap(crate::bounded_process::Command::new("sh")
        .args(["-c", "read line"]).stdin(std::process::Stdio::piped()).spawn().unwrap());

    let mut original = Agent::new(
        "worker-established-session".to_string(),
        "strong-bear-44".to_string(),
    );
    original.role = AgentRole::Worker;
    original.agent_type = cas_types::AgentType::Worker;
    // Eager MCP bootstrap runs in a child process: it records its own PID
    // and the Claude Code process as `ppid`. The follow-up socket event
    // carries that Claude Code PID directly.
    original.pid = Some(bootstrap.0.id());
    original.ppid = Some(cc_pid);
    // Real MCP bootstrap fingerprints its process. That evidence lets the
    // ownership check validate this child's actual parent, even when the
    // parent is a test binary rather than a named harness.
    stamp_pid_fingerprint(&mut original, bootstrap.0.id());
    agent_store
        .register(&original)
        .expect("register original worker");

    let (resolved, reused) = register_session_start_agent(
        &cas_root,
        agent_store.as_ref(),
        "fresh-session-after-urgent-interrupt",
        Some("strong-bear-44"),
        Some("worker"),
        cc_pid,
        Some("/tmp/strong-bear-44"),
    )
    .expect("reconcile repeated SessionStart");

    assert!(
        reused,
        "same live worker PID must reuse its durable identity"
    );
    assert_eq!(resolved.id, original.id);
    assert!(
        agent_store
            .get("fresh-session-after-urgent-interrupt")
            .is_err(),
        "the fresh SessionStart id must not mint a ghost row"
    );
    let same_worker_rows = agent_store
        .list(None)
        .expect("list agents")
        .into_iter()
        .filter(|agent| agent.name == "strong-bear-44")
        .count();
    assert_eq!(same_worker_rows, 1, "worker identity must remain singular");

    // First registration on a worker host has no prior local row or supervisor.
    let project = TempDir::new().unwrap();
    let root = init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut epic = Task::new("cas-owner-train".into(), "train".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.epic_verification_owner = Some("remote-owner-id".into());
    tasks.add(&epic).unwrap();
    let host = crate::factory_session_scope::WorkerHost {
        train: epic.id.clone(), owner: "remote-owner-id".into(),
        generation: crate::factory_session_scope::train_owner_generation(&epic).unwrap(),
        name: "remote-owner".into(), session: "remote-owner-session".into(), machine: "remote-machine".into(),
        predecessor: None,
    };
    let mut metadata = FactoryTestHost::create_metadata(&host.session, 0, &host.name,
        &["host-worker".into()], Some(&epic.id), project.path().to_str());
    metadata.worker_host = Some(host.clone());
    FactoryTestHost::save_daemon_metadata(metadata, &root).unwrap();
    env.set("CAS_FACTORY_SESSION", &host.session);
    let agents = crate::store::open_agent_store(&root).unwrap();
    let (worker, _) = register_session_start_agent(&root, agents.as_ref(), "host-native-session",
        Some("host-worker"), Some("worker"), cc_pid, None).unwrap();
    assert_eq!(worker.factory_session.as_deref(), Some(host.session.as_str()));
    assert_eq!(worker.parent_id.as_deref(), Some("remote-owner-id"));
    assert_eq!(worker.metadata.get("train_owner_generation"), Some(&host.generation));
    assert!(agents.list(None).unwrap().iter().all(|agent| agent.role == AgentRole::Worker));

}

/// cas-24f3: one daemon owns `.cas/daemon.sock` and receives every agent's
/// SessionStart. Its own environment is another worker's launch recipe (here
/// a Claude worker's), so registering a Codex worker's event must not stamp
/// that recipe on the Codex row: recycle then looked for Codex hooks under a
/// Claude account and clear_context searched Claude project directories.
#[cfg(unix)]
#[tokio::test]
async fn socket_session_start_keeps_a_foreign_workers_recipe_cas_24f3() {
    // Bind in an isolated test process: the production binding is deliberately
    // one-shot and must not change ownership for other tests in this binary.
    if std::env::var_os("CASSY_TEST_BOUND_FRONT").is_none() {
        let status = tokio::task::spawn_blocking(|| {
            crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mcp::daemon::tests::socket_session_start_keeps_a_foreign_workers_recipe_cas_24f3", "--nocapture"])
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
    // The socket owner's environment: a Claude worker's MCP server.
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
    assert!(daemon.agent_id.read().await.is_none(), "foreign hook cannot own this daemon");

    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "front-owned-factory");
    env.set("CAS_FACTORY_SUPERVISOR_MODEL", "claude-opus-5-5");
    daemon.handle_socket_event(DaemonEvent::SessionStart {
        session_id: "front-owned-supervisor".into(),
        agent_name: Some("front-owner".into()),
        agent_role: Some("supervisor".into()),
        cc_pid: harness_pid,
        clone_path: None,
    }).await;
    assert_eq!(daemon.agent_id.read().await.as_deref(), Some("front-owned-supervisor"));
    let owned = agents.get("front-owned-supervisor").unwrap();
    assert_eq!(owned.pid, Some(harness_pid));
    assert_eq!(owned.factory_session.as_deref(), Some("front-owned-factory"));
    assert_eq!(owned.metadata.get("supervisor_model").map(String::as_str), Some("claude-opus-5-5"));

    // Another daemon may have handled the hook: heartbeat must adopt the same
    // validated harness PID, never the front process's immediate parent.
    *daemon.agent_id.write().await = None;
    daemon.send_agent_heartbeat().await;
    assert_eq!(daemon.agent_id.read().await.as_deref(), Some(owned.id.as_str()));
    assert!(agents.get(&owned.id).unwrap().last_heartbeat > owned.last_heartbeat);
}

/// GH #742: clear_context advances the transcript session before the old
/// SessionEnd hook arrives. The old hook must preserve the worker row and its
/// lease, and the following Claude/Codex registration must bind back to that
/// row even when no name hint is available.
#[test]
fn context_reset_rebind_preserves_worker_name_and_lease_for_claude_and_codex() {
    for worker_cli in ["claude", "codex"] {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_SESSION", Some("factory-context-reset")),
            ("CAS_FACTORY_WORKER_CLI", Some(worker_cli)),
        ]);
        let temp = TempDir::new().expect("temp project");
        let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
        let agent_store = crate::store::open_agent_store(&cas_root).expect("open agent store");
        let task_store = crate::store::open_task_store(&cas_root).expect("open task store");
        let old_session = format!("{worker_cli}-old-session");
        let new_session = format!("{worker_cli}-post-clear-session");
        task_store
            .add(&Task::new(
                "cas-742-lease".to_string(),
                "reset lease".to_string(),
            ))
            .expect("seed lease task");

        let mut original = Agent::new(old_session.clone(), "patient-lion-85".to_string());
        original.role = AgentRole::Worker;
        original.agent_type = cas_types::AgentType::Worker;
        original.cc_session_id = Some(new_session.clone());
        original
            .metadata
            .insert("worker_cli".to_string(), worker_cli.to_string());
        agent_store
            .register(&original)
            .expect("register pre-reset worker");
        agent_store
            .try_claim("cas-742-lease", &original.id, 600, Some("in progress"))
            .expect("claim task before reset");

        // SessionEnd for the old conversation must not unregister the row now
        // correlated with the post-clear session.
        let released = crate::hooks::handlers::cleanup_agent_leases(&cas_root, &old_session)
            .expect("cleanup result");
        assert!(released.is_empty());
        assert_eq!(agent_store.get(&original.id).unwrap().name, original.name);
        assert_eq!(
            agent_store
                .get_lease("cas-742-lease")
                .unwrap()
                .expect("lease survives old SessionEnd")
                .agent_id,
            original.id
        );

        let (resolved, reused) = register_session_start_agent(
            &cas_root,
            agent_store.as_ref(),
            &new_session,
            None,
            Some("worker"),
            std::process::id(),
            Some("/tmp/patient-lion-85"),
        )
        .expect("rebind post-clear worker");
        assert!(reused, "{worker_cli} registration must reuse the row");
        assert_eq!(resolved.id, original.id);
        assert_eq!(resolved.name, original.name);
        assert_eq!(resolved.cc_session_id.as_deref(), Some(new_session.as_str()));
        assert_eq!(
            agent_store
                .get_lease("cas-742-lease")
                .unwrap()
                .expect("lease remains bound to canonical worker")
                .agent_id,
            original.id
        );
        assert_eq!(agent_store.list(None).unwrap().len(), 1);
    }
}

/// cas-e9fc: `/clear` emits the old conversation's SessionEnd(reason=clear)
/// before the worker row names the new session. Through the real hook path it
/// must keep the worker registered with its lease, and the new SessionStart
/// must rebind that same row. cas-ec5f (GH #1215): a supervisor's MCP server
/// outlives `/clear` and caches the row id, so the supervisor keeps its row,
/// name and leases the same way instead of reappearing as
/// "Primary (re-registered)" beside a second identity.
#[test]
fn cas_e9fc_clear_session_end_before_rebind_keeps_the_agent_registered() {
    for (role, name, clone_path) in [
        ("worker", "smooth-robin-87", Some("/tmp/smooth-robin-87")),
        ("supervisor", "true-dragon-23", None),
    ] {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some(role)),
            ("CAS_AGENT_NAME", Some(name)),
            ("CAS_FACTORY_SESSION", Some("factory-e9fc")),
            ("CAS_FACTORY_WORKER_CLI", Some("claude")),
        ]);
        let temp = TempDir::new().expect("temp project");
        let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
        let agent_store = crate::store::open_agent_store(&cas_root).expect("open agent store");
        let task_store = crate::store::open_task_store(&cas_root).expect("open task store");
        task_store
            .add(&Task::new("cas-e9fc-lease".to_string(), "scratch root".to_string()))
            .expect("seed task");
        let old_session = "cd08c932-378b-4b5c-a69a-c5ade0b8aa62";
        let new_session = "34398e29-2e78-46c0-b17f-127c407f02e4";
        let cc_pid = std::process::id();

        // The agent as started: registered by its first SessionStart.
        let (original, _) = register_session_start_agent(
            &cas_root,
            agent_store.as_ref(),
            old_session,
            Some(name),
            Some(role),
            cc_pid,
            clone_path,
        )
        .expect("register agent");
        agent_store
            .try_claim("cas-e9fc-lease", &original.id, 600, Some("in progress"))
            .expect("claim task before reset");

        // /clear: the old conversation's SessionEnd lands while the row still
        // names the old session (clear_context has not recorded the new one).
        crate::hooks::handlers::handle_session_end(
            &crate::hooks::HookInput {
                session_id: old_session.into(),
                hook_event_name: "SessionEnd".into(),
                reason: Some("clear".into()),
                ..Default::default()
            },
            Some(&cas_root),
        )
        .expect("SessionEnd");
        let kept = agent_store
            .get(&original.id)
            .unwrap_or_else(|_| panic!("a /clear SessionEnd keeps the {role} registered"));
        assert_eq!(kept.name, name, "{role}");
        assert_eq!(
            agent_store
                .get_lease("cas-e9fc-lease")
                .unwrap()
                .filter(|lease| lease.status == cas_types::LeaseStatus::Active)
                .unwrap_or_else(|| panic!("the {role}'s task lease survives a /clear"))
                .agent_id,
            original.id
        );

        // The new conversation's SessionStart rebinds the same row.
        let (resolved, reused) = register_session_start_agent(
            &cas_root,
            agent_store.as_ref(),
            new_session,
            Some(name),
            Some(role),
            cc_pid,
            clone_path,
        )
        .expect("rebind after /clear");
        assert!(reused, "the post-clear SessionStart reuses the {role} row");
        assert_eq!(resolved.id, original.id, "{role}");
        assert_eq!(resolved.cc_session_id.as_deref(), Some(new_session));
        let rows = agent_store.list(None).unwrap();
        assert_eq!(rows.len(), 1, "{role}: one row, reachable by name");
        assert_eq!(rows[0].name, name, "{role}");
    }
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

        let resolved = crate::daemon::newest_agent_for_identity(agent_store.as_ref(), &old)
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
        crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_owning_supervisor(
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

    // Native MCP bootstrap also recovers a deleted owner, while a known
    // owner from another factory keeps its exact proof and deadline.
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
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.register_agent_with_hints(
        supervisor.id.clone(),
        supervisor.name.clone(),
        None,
        None,
        Some(AgentRole::Supervisor),
        crate::mcp::server::AgentIdentitySource::ServerInternal,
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
    // A corrupt recovery candidate must not break either registration path.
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
        crate::mcp::server::AgentIdentitySource::ServerInternal,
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
    // The peer's live process has a different fingerprint on its own host.
    // Looking up this PID locally must never decide that peer's liveness.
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
    // Even a stale caller snapshot cannot cross the transaction's own scope
    // check. This is independent of the startup prefilter above.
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

/// cas-921f (P1 fix-round): the real env→register→resolve chain for a
/// worker's harness, end to end — from a REAL `CAS_FACTORY_WORKER_CLI` env
/// var (not injected `Agent.metadata` directly, which is what the earlier
/// factory_ops.rs `worker_cli_from_agent` tests do and why they missed the
/// live bug: `PtyConfig::grok` never actually set this env var, so
/// `apply_factory_worker_metadata` never had anything to read). Proves the
/// full path: env var → `apply_factory_worker_metadata` → `agent.metadata`
/// → `worker_cli_from_agent` → `SupervisorCli::Grok`.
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
        crate::mcp::tools::service::factory_ops::worker_cli_from_agent(&agent),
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

// =========================================================================
// EmbeddedDaemonStatus tests
// =========================================================================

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

// =========================================================================
// EmbeddedDaemonConfig tests
// =========================================================================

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

/// cas-8248: the automatic daemon cycle must drain the same team queue that
/// `cas cloud sync` drains.  This is deliberately a daemon-level regression
/// test: direct `push_team` coverage cannot detect missing scheduler wiring.
#[tokio::test]
async fn embedded_daemon_cloud_cycle_drains_team_queue() {
    const TEAM_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    let server = MockServer::start().await;
    // cas-9b5d: a team-linked daemon pulls in team scope only (cas-421e);
    // a personal pull from it would be refused or miss teammates' rows.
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

// =========================================================================
// Agent heartbeat liveness gate (EPIC cas-9508 / cas-2749)
// =========================================================================
//
// Regression coverage: the shared `cas serve` daemon must not keep pinging
// `store.heartbeat()` for an agent whose Claude Code client has died. Without
// this gate, a crashed CC client (e.g. Bun/React-Ink unhandled-rejection
// zombie) keeps the agent's `last_heartbeat` fresh forever and supervisors see
// dead workers as "active" in `worker_status`.

#[cfg(unix)]
#[test]
fn pid_alive_self_is_live() {
    let our_pid = std::process::id();
    assert!(
        crate::mcp::daemon::pid_alive(our_pid),
        "our own PID must report alive"
    );
}

#[cfg(unix)]
#[test]
fn pid_alive_dead_child_is_dead() {
    // Spawn a short-lived child, wait for it to exit, then confirm its PID
    // is reported dead. `waitpid`/`Child::wait` returning Ok guarantees the
    // child has been reaped — the kernel removes the process synchronously
    // at reap time, so the very next `kill(pid, 0)` sees
    // ESRCH. No poll loop is needed (cas-8240: the prior 200ms poll was
    // defensive against a kernel behavior that does not actually occur on
    // post-reap; the stronger synchronous assertion catches
    // regressions a forgiving poll would mask).
    let mut child = crate::bounded_process::Command::new("true")
        .spawn()
        .expect("spawn true from PATH");
    let pid = child.id();
    child.wait().expect("wait for child");
    assert!(
        !crate::mcp::daemon::pid_alive(pid),
        "reaped child PID {pid} must report dead (ESRCH) immediately after wait()"
    );
}

#[cfg(unix)]
#[test]
fn pid_alive_obviously_invalid_pid_is_dead() {
    // PID space on Linux tops out at /proc/sys/kernel/pid_max (typically
    // 4_194_304). A PID near u32::MAX cannot be a live process. This guards
    // the liveness gate from silently treating out-of-range PIDs as live,
    // which would defeat the whole cas-2749 fix.
    assert!(
        !crate::mcp::daemon::pid_alive(u32::MAX - 1),
        "out-of-range PID must report dead"
    );
}

// =========================================================================
// PID-reuse-resistant fingerprint via /proc/<pid>/stat starttime (cas-ea46)
// =========================================================================
//
// Regression coverage: `pid_alive(pid)` alone cannot distinguish the original
// Claude Code client from a kernel-recycled occupant of the same PID slot.
// The liveness gate now pairs `pid_alive` with `read_pid_starttime` (field
// 22 of /proc/<pid>/stat) via `pid_matches_fingerprint` so PID reuse no
// longer bypasses the gate.

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_self_is_stable() {
    // Our own process starttime must parse and return a positive u64.
    // Repeated reads within a single test must yield the same value —
    // starttime is set at exec and does not drift.
    let our_pid = std::process::id();
    let first = crate::mcp::daemon::read_pid_starttime(our_pid)
        .expect("read_pid_starttime must succeed on self");
    assert!(
        first > 0,
        "starttime must be positive clock ticks since boot"
    );
    let second =
        crate::mcp::daemon::read_pid_starttime(our_pid).expect("second read must also succeed");
    assert_eq!(
        first, second,
        "starttime must be invariant for the lifetime of a process"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_out_of_range_is_none() {
    // /proc/<u32::MAX-1>/stat does not exist; the helper must return None
    // rather than panic, so callers can fall back to pid-only liveness.
    assert_eq!(
        crate::mcp::daemon::read_pid_starttime(u32::MAX - 1),
        None,
        "out-of-range PID must yield None (no panic, no false positive)"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn read_pid_starttime_reaped_child_is_none() {
    // After a child has been reaped, /proc/<pid>/stat disappears. This
    // path is the workhorse for detecting a dead CC client: the agent
    // record's stashed starttime will never again match a live process
    // under the same PID, because the stat file itself is gone.
    let mut child = crate::bounded_process::Command::new("/bin/true")
        .spawn()
        .expect("spawn /bin/true");
    let pid = child.id();
    let _ = child.wait().expect("wait for child");
    // /proc cleanup is synchronous after reap on Linux — no poll needed.
    assert_eq!(
        crate::mcp::daemon::read_pid_starttime(pid),
        None,
        "reaped child's /proc/<pid>/stat must be gone; starttime read returns None"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn pid_matches_fingerprint_true_on_self_with_correct_starttime() {
    // Positive control: the fingerprint helper must agree with itself
    // when fed the live PID and its just-read starttime.
    let our_pid = std::process::id();
    let st = crate::mcp::daemon::read_pid_starttime(our_pid).expect("starttime on self");
    assert!(
        crate::mcp::daemon::pid_matches_fingerprint(our_pid, st),
        "self + current starttime must match"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn pid_matches_fingerprint_false_on_self_with_wrong_starttime() {
    // This is the cas-ea46 core assertion: a live PID with a *different*
    // starttime than what was stashed at registration must be rejected as
    // "someone else got this PID". We fake the stashed value by flipping
    // a bit in the real starttime; the helper must return false.
    let our_pid = std::process::id();
    let real_st = crate::mcp::daemon::read_pid_starttime(our_pid).expect("starttime on self");
    let wrong_st = real_st.wrapping_add(1);
    assert_ne!(real_st, wrong_st, "bit-flip must change the value");
    assert!(
        !crate::mcp::daemon::pid_matches_fingerprint(our_pid, wrong_st),
        "live PID + mismatched starttime must report as dead (PID recycled)"
    );
}

#[cfg(unix)]
#[test]
fn pid_matches_fingerprint_false_on_dead_pid() {
    // An out-of-range PID is dead regardless of claimed starttime; the
    // pid_alive() short-circuit must return false before any /proc read.
    assert!(
        !crate::mcp::daemon::pid_matches_fingerprint(u32::MAX - 1, 12345),
        "dead PID must report as non-matching regardless of starttime"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn parse_starttime_from_stat_handles_comm_with_parens_and_spaces() {
    // Adversarial/testing review: /proc/<pid>/stat field 2 (`comm`) is wrapped
    // in parens and may itself contain spaces and parens. The parser splits
    // on the *last* `)` to preserve correct field indexing; flipping to the
    // *first* `)` would silently shift every subsequent field index by the
    // number of stray `)` inside comm. Pin the invariant with a synthetic
    // line where comm contains both a space and a `)`.
    //
    // Field layout (after comm): state=R, ppid=1, pgrp=1, session=1, tty_nr=0,
    // tpgid=-1, flags=0, minflt=0, cminflt=0, majflt=0, cmajflt=0, utime=0,
    // stime=0, cutime=0, cstime=0, priority=20, nice=0, num_threads=1,
    // itrealvalue=0, starttime=9876543210. That's 19 fields after state,
    // matching field 22 = index 19 in the post-comm tail.
    let synthetic =
        "1234 (weird )name with spaces) R 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 9876543210 1 2 3";
    assert_eq!(
        crate::mcp::daemon::parse_starttime_from_stat(synthetic),
        Some(9876543210),
        "parser must split on the last `)` and land on field 22"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn parse_starttime_from_stat_returns_none_on_malformed_input() {
    // Garbage input must not panic and must not fabricate a starttime.
    assert_eq!(
        crate::mcp::daemon::parse_starttime_from_stat(""),
        None,
        "empty input → None"
    );
    assert_eq!(
        crate::mcp::daemon::parse_starttime_from_stat("no paren here"),
        None,
        "no `)` → None"
    );
    // Too few fields after comm.
    assert_eq!(
        crate::mcp::daemon::parse_starttime_from_stat("1 (short) R 1 2"),
        None,
        "truncated stat → None"
    );
}

// =========================================================================
// evaluate_liveness outcome matrix (cas-5b1c)
// =========================================================================
//
// The heartbeat-gate branch selection was extracted from send_agent_heartbeat
// so the fingerprint-vs-pid-only decision can be unit-tested without a live
// daemon, store, or tokio runtime. These tests pin the selection logic.
// Adding a new outcome or reordering the match arms will fail at least one
// of these.

use crate::mcp::daemon::{LivenessOutcome, PID_STARTTIME_KEY, evaluate_liveness};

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
    // Legacy agent (pre-cas-2749). Neither probe should be consulted; the
    // outcome must be NoPidRecorded so the caller can emit the legacy warn.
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
    // Metadata contains a valid fingerprint and fingerprint_matches_fn agrees
    // → Alive { fingerprint_checked: true }. pid_alive must not be called
    // (the strict check is authoritative when a fingerprint is present).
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
    // Metadata contains a valid fingerprint but fingerprint_matches_fn
    // returns false → Dead with fingerprint_checked=true. This is the
    // core cas-ea46 AC in extracted form.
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
    // Pre-cas-ea46 agent: pid present but no metadata key. pid_alive_fn
    // reports alive → AliveLegacyFingerprint. fingerprint_matches_fn must
    // not be consulted because there is no expected starttime to compare.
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
    // Pre-cas-ea46 agent with dead pid: pid_alive_fn reports dead →
    // Dead with fingerprint_checked=false so caller tracing can
    // distinguish pid-only from fingerprint-verified verdicts.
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
    // If a future writer puts garbage in PID_STARTTIME_KEY (or a migration
    // mangles it), `parse::<u64>()` yields None → behavior must be
    // indistinguishable from "no fingerprint stashed": pid-only fallback.
    // This pins the graceful-degradation contract surfaced in cas-ea46
    // adversarial review.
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
    // Simulates the non-Linux / unreadable-/proc case on a host where
    // the fingerprint WAS stashed at registration but is now unverifiable.
    // Per cas-ea46 strict semantics: fingerprint_matches_fn returns false
    // → evaluate_liveness must report Dead, not silently trust pid_alive.
    // This pins the "None from /proc on a fingerprinted agent = suspicious"
    // adversarial catch.
    let agent = make_test_agent(Some(1234), Some("5555"));
    let outcome = evaluate_liveness(
        &agent,
        |_| panic!("pid_alive must not be consulted when fingerprint path is taken"),
        |pid, st| {
            // Simulate strict: live pid, /proc unreadable → fingerprint_fn
            // returns false (pid_matches_fingerprint's semantics).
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

// --- cas-b157: typed pid_starttime preferred, metadata fallback kept ----

#[test]
fn evaluate_liveness_prefers_typed_pid_starttime_over_metadata() {
    // cas-b157: when BOTH the typed field and the legacy metadata key
    // are present, the typed field wins. The fingerprint fn must be
    // called with the TYPED value, not the metadata value — otherwise
    // a worker that upgraded mid-flight would still rely on whatever
    // the legacy metadata held, defeating the typed promotion.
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
    // cas-b157: legacy agents registered before the typed-field
    // migration still carry their fingerprint in `metadata`. When
    // `pid_starttime` is None but the metadata key parses, the gate
    // must still perform the strict check against the metadata value.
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
    // cas-b157: neither source yields a usable fingerprint (typed is
    // None, metadata is garbage). Gate degrades to pid-only as before.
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
    // cas-b157: stamp must populate BOTH the typed field AND the
    // metadata shadow entry so legacy readers on an older binary that
    // restart the daemon mid-flight still see the fingerprint.
    let mut agent = crate::types::Agent::new("a".to_string(), "a".to_string());
    let pid = std::process::id();

    crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid);

    let typed = agent.pid_starttime.expect("typed field must be populated");
    let meta: u64 = agent
        .metadata
        .get(crate::mcp::daemon::PID_STARTTIME_KEY)
        .expect("metadata shadow must be populated")
        .parse()
        .expect("metadata shadow must parse as u64");
    assert_eq!(
        typed, meta,
        "typed field and metadata shadow must agree on the same starttime"
    );
}

// =========================================================================
// Registration-site fingerprint-stamp parity (cas-5b1c)
// =========================================================================
//
// Every agent-registration code path that sets `agent.pid = Some(pid)` must
// also stamp the pid_starttime fingerprint. A silent drift (one site omits
// the stamp) degrades PID-reuse protection to pid-only for that site with
// no compile-time signal. The table below enumerates the call-path shape
// each site produces; adding a 4th site is one append. If a new site is
// introduced without a row here, that is the review catch.

#[cfg(target_os = "linux")]
#[test]
fn all_agent_registration_sites_stamp_pid_fingerprint() {
    // Use this process's own PID so read_pid_starttime has a real /proc
    // entry to observe. Each builder mirrors the pid + stamp_pid_fingerprint
    // sequence from one of the three real registration code paths.
    let pid = std::process::id();

    type AgentBuilder = fn(u32) -> crate::types::Agent;

    fn socket_driven_register(pid: u32) -> crate::types::Agent {
        // Mirrors daemon::register_agent (socket-driven hook path).
        let mut agent = crate::types::Agent::new("sock-driven".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    fn self_register_hints(pid: u32) -> crate::types::Agent {
        // Mirrors server::register_agent_with_hints (MCP bootstrap path).
        let mut agent = crate::types::Agent::new("self-hints".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    fn re_register_missing(pid: u32) -> crate::types::Agent {
        // Mirrors server::mod.rs re-register-missing fallback.
        let mut agent = crate::types::Agent::new("re-reg".to_string(), "w".to_string());
        agent.pid = Some(pid);
        crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid);
        agent
    }

    // CONTRACT: adding a row here is the ONLY thing you need to do when you
    // add a new registration site. Append one (name, builder) pair; the
    // assertions below apply uniformly — same contract, same test.
    // (See cas-389c for the real-fn-invocation follow-up that will make
    // this catch a real site that forgets to stamp, not just a mirror.)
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

    let expected_st = crate::mcp::daemon::read_pid_starttime(pid).expect("starttime on self");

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

// =========================================================================
// Source-scanning invariant: every real `agent.pid = Some(...)` must be
// followed by a `stamp_pid_fingerprint` call (cas-389c)
// =========================================================================
//
// The table-driven registration-site parity test above uses mirror builders
// that reimplement the (pid + stamp) shape locally. If a real site drops
// the stamp, the mirror still passes — exactly the antipattern cas-389c
// exists to close (per MEMORY.md feedback_verify_writer_and_reader, same
// class of gap that shipped cas-3086 with reader+tests but no writer).
//
// This test scans cas-cli/src recursively for every `agent.pid = Some(`
// line in PRODUCTION code (skipping test files, doc comments, and the
// helper itself) and asserts that `stamp_pid_fingerprint` appears within
// a short window of lines below it. A real site that forgets to stamp
// fails this test at compile+run time, giving us the writer-exists guard
// the mirror test cannot provide.
//
// AC from cas-389c: "temporarily comment the stamp at one real site → the
// new test must fail." Verified before ship.

/// Recursively collect all .rs files under `dir`.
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
/// source file rather than production code. Classification intentionally uses
/// relative path components: parent checkout names must not change which
/// source files the invariant scans.
fn is_test_source_file(path: &Path, src_root: &Path) -> bool {
    let relative_path = path.strip_prefix(src_root).unwrap_or(path);
    let file_name = relative_path.file_name().and_then(|name| name.to_str());
    file_name == Some("tests.rs")
        || file_name.is_some_and(|name| name.ends_with("_tests.rs"))
        || relative_path
            .components()
            .any(|component| component.as_os_str() == std::ffi::OsStr::new("_tests"))
}

fn scan_production_pid_assignments(src_root: &Path) -> (usize, Vec<String>) {
    const WINDOW: usize = 10;
    const STAMP_NEEDLE: &str = "stamp_pid_fingerprint";
    const PID_NEEDLE: &str = "agent.pid = Some(";

    assert!(
        src_root.exists(),
        "cas-cli/src must exist at {}",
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
        // Skip test modules and the source-scanning test itself — the
        // invariant applies to production registration sites only.
        if is_test_source_file(path, src_root) {
            continue;
        }

        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let lines: Vec<&str> = contents.lines().collect();
        for (lineno, line) in lines.iter().enumerate() {
            // Strip leading whitespace to match indentation-invariant. Skip
            // lines that begin with `//` so doc/comment mentions of the
            // pattern don't trip the scan.
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if !line.contains(PID_NEEDLE) {
                continue;
            }
            sites_checked += 1;

            // Look at this line and the next WINDOW lines for the stamp
            // call. This tolerates a few intervening fields being set
            // between `agent.pid = Some(...)` and the stamp.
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
    // The checkout itself contains `_tests/` to prove classification does not
    // use an absolute-path substring that can hide the entire source tree.
    let src_root = temp.path().join("_tests").join("checkout").join("src");
    let test_module = src_root
        .join("mcp/tools/service/worker_liveness")
        .join("tests.rs");
    let nested_test = src_root.join("mcp/tools/service/_tests/fixture.rs");
    let production = src_root.join("mcp/tools/service/worker_liveness.rs");

    for path in [&test_module, &nested_test, &production] {
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture parent");
    }
    let unstamped_assignment = "fn fixture() {\n    agent.pid = Some(pid);\n}\n";
    std::fs::write(&test_module, unstamped_assignment).expect("write tests.rs fixture");
    std::fs::write(&nested_test, unstamped_assignment).expect("write _tests fixture");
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
    let src_root = crate::test_paths::crate_root().join("src");
    let (sites_checked, violations) = scan_production_pid_assignments(&src_root);

    assert!(
        sites_checked > 0,
        "scan must find at least one `agent.pid = Some(` occurrence — either the needle drifted (rename?), the scan path is wrong, or all sites were refactored out (update this test)"
    );

    assert!(
        violations.is_empty(),
        "cas-389c invariant violated: {} production site(s) set `agent.pid` without a nearby `stamp_pid_fingerprint` call — adding a pid without a fingerprint silently disables PID-reuse protection for that agent. Violations:\n  {}\n\nFix: call `crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid)` immediately after the `agent.pid = Some(pid);` line.",
        violations.len(),
        violations.join("\n  ")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stamp_pid_fingerprint_writes_metadata_for_self() {
    // cas-ea46 / maintainability review: a single helper writes the
    // pid_starttime metadata key, so every registration site gets the
    // fingerprint without drift. Assert the helper actually populates the
    // key with a parseable u64 matching read_pid_starttime.
    let mut agent = crate::types::Agent::new("test-stamp".to_string(), "unit".to_string());
    let pid = std::process::id();
    let expected = crate::mcp::daemon::read_pid_starttime(pid).expect("starttime on self");
    crate::mcp::daemon::stamp_pid_fingerprint(&mut agent, pid);
    let stamped = agent
        .metadata
        .get(crate::mcp::daemon::PID_STARTTIME_KEY)
        .expect("stamp_pid_fingerprint must populate PID_STARTTIME_KEY");
    assert_eq!(
        stamped.parse::<u64>().ok(),
        Some(expected),
        "stamped value must round-trip as a u64 equal to read_pid_starttime(self)"
    );
}

// ===== cas-499c: idle-preferred code-index scheduling =====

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
