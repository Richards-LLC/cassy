//! MCP tests from `crates/cas-mcp-server/src/daemon_tests/tests.rs` that need the `cas` application.

use tempfile::TempDir;

use crate::mcp::daemon::register_session_start_agent;
use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
use crate::store::init_cas_dir;
use cas_runtime::process_liveness::stamp_pid_fingerprint;
use cas_types::{Agent, AgentRole, Task};

use crate::test_env_guard::TestEnvGuard;

#[cfg(unix)]
#[tokio::test]
async fn nested_harness_cannot_take_over_live_factory_identity_cas_b815() {
    use crate::hooks::{HookInput, handle_hook};
    use crate::mcp::CasCore;
    use crate::mcp::daemon::{EmbeddedDaemon, EmbeddedDaemonConfig};
    use crate::mcp::socket::{DaemonEvent, DaemonResponse};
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

#[cfg(target_os = "linux")]
#[test]
fn agy_hooks_and_mcp_own_their_identity_while_another_agy_stays_nested_cas_92f3() {
    use crate::agent_id::{agy_harness_above_wrappers, get_parent_of_pid, mcp_front_harness};
    use crate::bounded_process::Command;
    use crate::mcp::daemon::{ensure_factory_process_owner, stamp_harness_parent_fingerprint};
    use std::io::BufRead;
    use std::process::Stdio;

    // Each private backend binds its front once per process.
    const TEST: &str = "mcp_app_tests::daemon_session_identity::agy_hooks_and_mcp_own_their_identity_while_another_agy_stays_nested_cas_92f3";
    if let Ok(stage) = std::env::var("CAS_AGY_BACKEND_TEST") {
        let front = std::os::unix::process::parent_id();
        let launcher = get_parent_of_pid(front).unwrap();
        let harness = mcp_front_harness(launcher);
        assert_eq!(Some(harness), get_parent_of_pid(launcher));
        crate::agent_id::bind_mcp_front_harness(harness).unwrap();
        let root = std::path::PathBuf::from(std::env::var_os("CAS_ROOT").unwrap());
        let agents = crate::store::open_agent_store(&root).unwrap();
        let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
        let id = "wrapped-supervisor";
        if stage == "eager" {
            assert_eq!(core.get_agent_id().unwrap(), id);
            assert_eq!(agents.get(id).unwrap().ppid, Some(harness));
            register_session_start_agent(&root, agents.as_ref(), id, Some("wrapped"),
                Some("supervisor"), harness, None).unwrap();
        }
        assert_eq!(agents.get(id).unwrap().pid, Some(harness));
        assert_eq!(core.get_registered_agent_id_read_only().unwrap(), id);
        assert_eq!(core.get_agent_id().unwrap(), id);
        return;
    }

    struct Live(std::process::Child);
    impl Drop for Live {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink("/bin/sh", bin.join("agy")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", bin.join("cas")).unwrap();
    let agy = || {
        // Hold agy → sh → cas serve → cas serve --backend open on stdin.
        let mut child = Command::new(bin.join("agy"))
            .env("MCP", bin.join("cas"))
            .env("FRONT", r#"echo $$; "$MCP" -c 'echo $$; read a' serve --backend; read b"#)
            .env("LAUNCHER", r#"echo $$; "$MCP" -c "$FRONT" serve; read c"#)
            .args(["-c", r#"/bin/sh -c "$LAUNCHER"; read d"#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut pid = || lines.next().unwrap().unwrap().parse::<u32>().unwrap();
        (Live(child), pid(), pid(), pid())
    };
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = init_cas_dir(&project).unwrap();
    env.set("CAS_FACTORY_SESSION", "factory-agy");
    let agents = crate::store::open_agent_store(&root).unwrap();
    let (agy_owner, shell, front, backend) = agy();
    let harness = agy_owner.0.id();
    let hook_pid = agy_harness_above_wrappers(shell).unwrap();
    assert_eq!(hook_pid, harness, "the launcher belongs to agy");

    // Only a fingerprinted report can cross the shell between front and agy.
    use cas_runtime::server_signals::read_pid_starttime;
    let path = root.join("mcp-fronts").join(format!("{front}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut report = serde_json::json!({
        "front_pid":front, "backend_pid":backend, "harness_pid":harness,
        "front_version":"1", "backend_version":"2",
        "front_starttime":read_pid_starttime(front).unwrap(),
        "backend_starttime":read_pid_starttime(backend).unwrap(),
    });
    let serving = |report: &serde_json::Value| {
        std::fs::write(&path, serde_json::to_vec(report).unwrap()).unwrap();
        crate::mcp::serving_state(&root, front)
    };
    assert!(serving(&report).is_none());
    for stamp in [None, Some(0), Some(u64::MAX)] {
        report["harness_starttime"] = serde_json::json!(stamp);
        assert!(serving(&report).is_none());
    }
    report["harness_starttime"] = serde_json::json!(read_pid_starttime(harness).unwrap());
    assert_eq!(serving(&report).unwrap().harness_pid, harness);

    for name in ["claude", "codex", "grok"] {
        let program = bin.join(name);
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        let direct = Live(Command::new(program).args(["-c", "read x"])
            .stdin(Stdio::piped()).spawn().unwrap());
        assert_eq!(agy_harness_above_wrappers(direct.0.id()), None);
        assert_eq!(mcp_front_harness(direct.0.id()), direct.0.id());
    }
    let output = Command::new(bin.join("agy"))
        .env("CAS_ROOT", &root).env("CAS_AGENT_NAME", "wrapped")
        .env("CAS_FACTORY_MODE", "1").env("CAS_AGENT_ROLE", "supervisor")
        .env("CAS_SESSION_ID", "wrapped-supervisor")
        .env("TEST", TEST).env("EXE", std::env::current_exe().unwrap())
        .env("MCP", bin.join("cas"))
        .env("FRONT", r#"for stage in eager replacement; do CAS_AGY_BACKEND_TEST=$stage "$EXE" --exact "$TEST" --nocapture || exit 1; done"#)
        .env("LAUNCHER", r#""$MCP" -c "$FRONT" serve; exit $?"#)
        .args(["-c", r#"/bin/sh -c "$LAUNCHER"; exit $?"#])
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(stdout.matches("1 passed").count(), 2, "{stdout}");

    let (mut row, _) = register_session_start_agent(
        &root, agents.as_ref(), "agy-supervisor", Some("kind-heron-37"), Some("supervisor"),
        hook_pid, None,
    )
    .unwrap();
    ensure_factory_process_owner(agents.as_ref(), &row.id, Some(backend), Some(harness))
        .expect("agy's own MCP owns the row its SessionStart registered");

    let (nested, _, _, nested_backend) = agy();
    for (pid, ppid, stamped) in [
        (backend, Some(harness), true),
        (backend, Some(harness), false),
        (backend, Some(front), false),
        (backend, Some(shell), false),
        (front, None, false),
    ] {
        row.pid = Some(pid);
        stamp_pid_fingerprint(&mut row, pid);
        row.ppid = ppid;
        row.metadata.remove("ppid_starttime");
        if stamped {
            stamp_harness_parent_fingerprint(&mut row, harness);
        }
        agents.register(&row).unwrap();
        ensure_factory_process_owner(agents.as_ref(), &row.id, Some(hook_pid), None)
            .expect("agy's own hook owns the row its MCP registered");
        for (pid, ppid) in [(nested.0.id(), None), (nested_backend, Some(nested.0.id()))] {
            assert!(
                ensure_factory_process_owner(agents.as_ref(), &row.id, Some(pid), ppid).is_err(),
                "nested agy ({pid}, {ppid:?}) must not own the supervisor's identity"
            );
        }
    }
    row.ppid = Some(harness);
    row.metadata.insert("ppid_starttime".into(), "0".into());
    agents.register(&row).unwrap();
    assert!(ensure_factory_process_owner(agents.as_ref(), &row.id, Some(hook_pid), None).is_err(),
        "a stale fingerprint must never fall back to live ancestry");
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
            &cas_core::hooks::HookInput {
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
