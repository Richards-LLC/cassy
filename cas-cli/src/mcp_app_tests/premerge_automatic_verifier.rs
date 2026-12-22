//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/automatic/tests.rs` that need the `cas` application.

use std::path::Path;

use cas_types::{Task, VerificationDispatch, VerificationStatus};

use crate::bounded_process::Command;
use crate::mcp::CasCore;
#[cfg(target_os = "linux")]
use crate::mcp::tools::core::workflow::premerge_verification::automatic::request_with_retry;
use crate::mcp::tools::core::workflow::premerge_verification::automatic::{
    DispatchTiming, HarnessRun, OWNER_KEY, delivery_harness, launch_local, launch_with_preparation,
    launch_with_runner, owns, run_harness_with_timing, verifier_order,
};
use crate::mcp::tools::core::workflow::premerge_verification::{
    candidate_for_dispatch, context_digest, factory_launch, git, queued_dispatch,
};
use crate::test_env_guard::TestEnvGuard;
use cas_review_facts::verdict::waiting_on_exhausted_accounts;

fn run(repo: &Path, args: &[&str]) -> String {
    git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.invalid"].iter().chain(args).copied().collect::<Vec<_>>()).unwrap()
}

fn commit_file(repo: &Path, path: &str, body: &str, message: &str) -> String {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
    run(repo, &["add", "-A"]);
    run(repo, &["commit", "-q", "-m", message]);
    run(repo, &["rev-parse", "HEAD"])
}

/// A real store with one live supervisor owner and a pending dispatch per task.
fn contention_fixture(tasks: &[&str]) -> (tempfile::TempDir, CasCore, cas_types::Agent, Vec<(Task, VerificationDispatch)>) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let dispatches = tasks.iter().map(|id| {
        let task = Task::new((*id).into(), (*id).into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        (task, dispatch)
    }).collect();
    (dir, core, owner, dispatches)
}

#[cfg(target_os = "linux")]
#[test]
fn merge_retry_replaces_only_a_failed_or_stalled_verifier_gh_2023_gh_2325() {
    for case in ["harness-failure", "stalled", "legacy-stalled", "heartbeat", "lane"] {
        merge_retry(case);
    }
}

#[cfg(target_os = "linux")]
fn age_claim(root: &Path, claim: &VerificationDispatch, by: chrono::Duration) {
    let aged = |at: &str| (chrono::DateTime::parse_from_rfc3339(at).unwrap() - by).to_rfc3339();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (table, key, id, columns) in [
        ("verification_dispatches", "id", Some(&claim.id), &["requested_at", "deadline_at"][..]),
        ("verification_capabilities", "id", claim.capability_id.as_ref(), &["issued_at", "expires_at", "bound_at"][..]),
        ("verification_handoffs", "capability_id", claim.capability_id.as_ref(), &["created_at", "bound_at"][..]),
        ("agents", "id", claim.verifier_agent_id.as_ref(), &["registered_at", "last_heartbeat"][..]),
    ] {
        for column in columns {
            let at: String = conn.query_row(
                &format!("SELECT {column} FROM {table} WHERE {key}=?1"), [id], |row| row.get(0),
            ).unwrap();
            conn.execute(&format!("UPDATE {table} SET {column}=?2 WHERE {key}=?1"),
                rusqlite::params![id, aged(&at)]).unwrap();
        }
    }
    let checkout = Path::new(&claim.repository.as_ref().unwrap().worktree_root)
        .parent().unwrap().join("owner.json");
    let mut owner: serde_json::Value = serde_json::from_slice(&std::fs::read(&checkout).unwrap()).unwrap();
    for field in ["created_at", "last_used_at"] {
        owner[field] = aged(owner[field].as_str().unwrap()).into();
    }
    std::fs::write(&checkout, owner.to_string()).unwrap();
}

#[cfg(target_os = "linux")]
fn merge_retry(case: &'static str) {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| self::run(repo, args);
    run(&["init", "-q", "-b", "epic/train"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
    commit_file(repo, "README.md", "base\n", "base");
    run(&["branch", "main"]);
    let lane = root.join("worktrees/worker");
    run(&["worktree", "add", "-q", "-b", "factory/worker", lane.to_str().unwrap()]);
    let source = commit_file(&lane, "README.md", "delivery\n", "delivery");
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let mut owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    owner.factory_session = Some("gh-2023".into());
    owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut task = Task::new("cas-2023-retry".into(), "Retry after harness failure".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.depth = cas_types::TaskDepth::Deep;
    task.assignee = Some("worker".into());
    task.deliverables.factory_branch_anchor = Some(source);
    task.deliverables.parked_branch = Some("factory/worker".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let socket = gui_socket_path("gh-2023");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let serve_launch = |attempt: usize, expected_dispatch: &str| {
        let mut ready = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        assert!(unsafe { libc::poll(&mut ready, 1, 10000) } > 0, "{case}: launch {attempt}");
        let (mut client, _) = listener.accept().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        client.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        client.write_all(&encode_message(&DaemonMessage::Welcome {
            session_name: "gh-2023".into(),
            state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                epic_title: None, cols: 80, rows: 24 },
            scrollback: None, protocol_version: PROTOCOL_VERSION,
            capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
            supervisor_commands: Vec::new(),
        }).unwrap()).unwrap();
        let mut header = [0; FRAME_HEADER_SIZE];
        client.read_exact(&mut header).unwrap();
        let mut body = vec![0; decode_length(&header)];
        client.read_exact(&mut body).unwrap();
        let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
        else {
            panic!("unexpected factory control");
        };
        assert_eq!(dispatch_id, expected_dispatch, "{case}");
        let harness_fails = case == "harness-failure" && attempt == 1;
        let output = root.join("verification-runs").join(&dispatch_id)
            .join(format!("attempt-{attempt}")).join("verdict.json");
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        let (resume, provider_held) = std::sync::mpsc::channel::<()>();
        let started = factory_launch::launch_with(&root, "gh-2023", &dispatch_id,
            |core, task, dispatch| launch_with_preparation(core, task, dispatch, output, move |_| {
                if harness_fails {
                    let mut harness = Command::new("sh");
                    harness.args(["-c", "exit 1"]);
                    return Ok((harness, None));
                }
                provider_held.recv().ok();
                Err("provider released".into())
            }));
        client.write_all(&encode_message(&match &started {
            Ok(_) => DaemonMessage::VerifierLaunched { dispatch_id },
            Err(message) => DaemonMessage::Error {
                message: message.clone(), client_ref: Some(dispatch_id),
            },
        }).unwrap()).unwrap();
        started.unwrap().map(|review| (review, resume))
    };

    assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").is_err());
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    let (first, resume_first) = serve_launch(1, &dispatch.id).expect("the first request claims the dispatch");
    let stalled = if case == "harness-failure" {
        first.join().unwrap();
        None
    } else {
        let claimed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(claimed.state, cas_types::VerificationDispatchState::Claimed);
        assert!(owns(&root, &claimed));
        age_claim(&root, &claimed, chrono::Duration::minutes(11));
        let child = claimed.verifier_agent_id.unwrap();
        match case {
            "legacy-stalled" => {
                rusqlite::Connection::open(root.join("cas.db")).unwrap()
                    .execute("UPDATE agents SET machine_id=NULL WHERE id=?1", [&child]).unwrap();
            }
            "heartbeat" => core.open_agent_store().unwrap().heartbeat(&child).unwrap(),
            "lane" => drop(crate::factory_review_scratch::create(
                &root, repo, &task.id, Some(&dispatch.id),
                &dispatch.repository.as_ref().unwrap().head_commit,
            ).unwrap()),
            _ => {}
        }
        Some(first)
    };
    let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(before.state, if stalled.is_some() {
        cas_types::VerificationDispatchState::Claimed
    } else {
        cas_types::VerificationDispatchState::Pending
    });

    let held = core
        .prepare_premerge_verification(&task, repo, "factory/worker", "epic/train")
        .err()
        .expect("an unreviewed delivery stays held");

    let second = serve_launch(2, &dispatch.id);
    let after = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    let count = |sql: &str| -> i64 {
        rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row(sql, [&dispatch.id], |row| row.get(0)).unwrap()
    };
    let recoveries = count("SELECT COUNT(*) FROM events WHERE json_extract(metadata,'$.code')='expired_verifier_claim_recovered' AND json_extract(metadata,'$.dispatch_id')=?1");
    let claims = count("SELECT COUNT(*) FROM verification_capabilities WHERE dispatch_id=?1 AND verifier_agent_id IS NOT NULL");
    if matches!(case, "heartbeat" | "lane") {
        assert!(second.is_none(), "{case}");
        assert_eq!(serde_json::to_value(&after).unwrap(), serde_json::to_value(&before).unwrap(), "{case}");
        assert_eq!((recoveries, claims), (0, 1), "{case}");
        assert_eq!(queued_dispatch(&held), Some(dispatch.id.as_str()), "{case}: {held:?}");
        drop(resume_first);
        stalled.unwrap().join().unwrap();
        return;
    }
    assert_eq!(
        held.data.as_ref().map(|data| data["reason"].clone()),
        Some(serde_json::json!("verifier_replacement_scheduled")),
        "{case}: {held:?}"
    );
    let (replacement, finish) = second.expect("the retry's request claims the released dispatch");
    assert_eq!((&after.id, &after.repository), (&dispatch.id, &dispatch.repository), "{case}");
    assert_eq!(after.state, cas_types::VerificationDispatchState::Claimed, "{case}");
    assert!(after.verifier_agent_id.is_some() && after.verifier_agent_id != before.verifier_agent_id, "{case}");
    assert_eq!((recoveries, claims), (i64::from(stalled.is_some()), 2), "{case}");
    if let Some(stalled) = stalled {
        drop(resume_first);
        stalled.join().unwrap();
        let kept = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(serde_json::to_value(&kept).unwrap(), serde_json::to_value(&after).unwrap(), "{case}");
    }
    drop(finish);
    replacement.join().unwrap();
}

/// cas-4fd6: the retry class comes from the code the daemon names, read
/// through the real request, not from words in the message. A NotLive owner
/// and an old daemon are never retried; six contention refusals still leave
/// the first attempt, then an exact-dispatch mismatch is terminal; a
/// transient failure whose text merely mentions a permanent code is retried.
#[cfg(target_os = "linux")]
#[test]
fn launch_retry_class_is_the_daemons_code_not_its_text_cas_4fd6() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    let _env = TestEnvGuard::temp_home();
    let owner = "verifier_factory_owner: live registered supervisor required (agent a is supervisor with status Shutdown)";
    let busy = "verifier_factory_store_busy: held";
    let mut cases: Vec<(&str, Vec<Option<&str>>, Result<(), u32>)> = vec![
        ("owner", vec![Some(owner)], Err(1)),
        ("old-daemon", vec![None], Err(1)),
        ("text-only", vec![Some("verifier_factory_launch_failed: see verifier_factory_scope"); 4], Err(4)),
    ];
    let mut contended = vec![Some(busy); 6];
    contended.push(Some("verifier_handoff_not_active: vdispatch-test"));
    cases.push(("contended", contended, Err(1)));
    for (session, replies, expected) in cases {
        let socket = gui_socket_path(session);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let connections = replies.len();
        let daemon = std::thread::spawn(move || {
            for reply in replies {
                let (mut client, _) = listener.accept().unwrap();
                let capabilities = if reply.is_some() { local_gui_capabilities() } else { vec![] };
                client.write_all(&encode_message(&DaemonMessage::Welcome {
                    session_name: session.into(),
                    state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                        epic_title: None, cols: 80, rows: 24 },
                    scrollback: None, protocol_version: PROTOCOL_VERSION,
                    capabilities, pane_bootstrap: vec![],
                    supervisor_commands: Vec::new(),
                }).unwrap()).unwrap();
                let Some(message) = reply else { continue };
                let mut header = [0; FRAME_HEADER_SIZE];
                client.read_exact(&mut header).unwrap();
                let mut body = vec![0; decode_length(&header)];
                client.read_exact(&mut body).unwrap();
                let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
                else { panic!("unexpected factory control") };
                client.write_all(&encode_message(&DaemonMessage::Error {
                    message: message.into(), client_ref: Some(dispatch_id),
                }).unwrap()).unwrap();
            }
        });
        let attempts = std::cell::Cell::new(0);
        let result = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::from_secs(5), || {
            attempts.set(attempts.get() + 1);
            crate::mcp::tools::core::workflow_bindings::request_verifier(session, "vdispatch-test")
        });
        assert_eq!(result.map_err(|(spent, _)| spent), expected, "{session}");
        assert_eq!(attempts.get() as usize, connections, "{session}: one connection per attempt");
        daemon.join().unwrap();
    }
}

/// cas-7caf (GH2241): on a loaded Mac the daemon took longer than the
/// request's response deadline, the timed-out socket read surfaced as
/// "Resource temporarily unavailable (os error 35)", and four attempts gave
/// up while the daemon went on to launch the verifier anyway. A busy daemon
/// is contention: the request waits and asks again, spending no attempt,
/// and the replay sees the launch the daemon finished meanwhile.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_slower_than_the_response_deadline_is_waited_for_cas_7caf() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    let _env = TestEnvGuard::temp_home();
    let session = "slow-daemon";
    let socket = gui_socket_path(session);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let mut held = Vec::new();
        for answer in [false, true] {
            let (mut client, _) = listener.accept().unwrap();
            client.write_all(&encode_message(&DaemonMessage::Welcome {
                session_name: session.into(),
                state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                    epic_title: None, cols: 80, rows: 24 },
                scrollback: None, protocol_version: PROTOCOL_VERSION,
                capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            }).unwrap()).unwrap();
            let mut header = [0; FRAME_HEADER_SIZE];
            client.read_exact(&mut header).unwrap();
            let mut body = vec![0; decode_length(&header)];
            client.read_exact(&mut body).unwrap();
            let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
            else { panic!("unexpected factory control") };
            if answer {
                client.write_all(&encode_message(&DaemonMessage::VerifierLaunched { dispatch_id })
                    .unwrap()).unwrap();
            } else {
                held.push(client); // busy: no answer before the deadline
            }
        }
    });
    let connections = std::cell::Cell::new(0);
    let result = request_with_retry(1, std::time::Duration::ZERO, std::time::Duration::from_secs(60), || {
        connections.set(connections.get() + 1);
        crate::mcp::tools::core::workflow_bindings::request_verifier(session, "vdispatch-test")
    });
    assert_eq!(result, Ok(()));
    assert_eq!(connections.get(), 2, "the deadline costs a wait, not the only attempt");
    daemon.join().unwrap();
}

/// cas-aeda replays cas-bf95 (Dec 4 3:48 PM ET): the daemon-owned review
/// was still working when the deadline read at launch killed it, and its
/// review was lost. A review whose output grows now runs past that
/// deadline and records its verdict; a silent review, and one at the
/// ceiling, are still stopped at their deadline before they print one.
/// GH #2930: an attempt whose claim a replacement took, or proof drift
/// retired, is stopped instead of running on another attempt's deadline.
#[test]
fn a_progressing_daemon_review_outlives_its_launch_deadline_until_the_ceiling_cas_aeda() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::DISPATCH_CEILING;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let verdict = r#"echo '{"status":"error","summary":"late review"}'"#;
    // (task, seconds until the launch deadline, request already at the ceiling, harness)
    let cases = [
        ("cas-aeda-progressing", 3, false, format!("echo reviewing >&2; sleep 5; {verdict}")),
        ("cas-aeda-stalled", 2, false, format!("sleep 5; {verdict}")),
        ("cas-aeda-ceiling", 2, true,
            format!("i=0; while [ $i -lt 25 ]; do echo reviewing >&2; sleep 0.2; i=$((i+1)); done; {verdict}")),
        ("cas-aeda-replaced", 3, false, format!("echo reviewing >&2; sleep 5; {verdict}")),
        ("cas-aeda-invalidated", 10, false, format!("echo reviewing >&2; sleep 4; {verdict}")),
    ];
    let launched = cases.map(|(id, seconds, at_ceiling, script)| {
        let task = Task::new(id.into(), id.into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let directory = root.join("verification-runs").join(&dispatch.id);
        std::fs::create_dir_all(&directory).unwrap();
        let (cas_dir, db, dispatch_id) = (root.clone(), root.join("cas.db"), dispatch.id.clone());
        let handle = launch_with_preparation(&core, &task, &dispatch, directory.join("verdict.json"), move |_| {
            // The launch deadline starts with the harness, so building the
            // prompt cannot use it up.
            let deadline = chrono::Utc::now() + chrono::Duration::seconds(seconds);
            let requested = at_ceiling.then(|| (deadline - DISPATCH_CEILING).to_rfc3339());
            rusqlite::Connection::open(&db).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2, requested_at = COALESCE(?3, requested_at) WHERE id = ?1",
                rusqlite::params![dispatch_id, deadline.to_rfc3339(), requested],
            ).unwrap();
            match id {
                // Recovery hands the dispatch to a replacement attempt with a
                // fresh deadline while this attempt's harness still runs.
                "cas-aeda-replaced" => {
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        rusqlite::Connection::open(db).unwrap().execute(
                            "UPDATE verification_dispatches SET verifier_agent_id = 'replacement', capability_id = 'cap-replacement', deadline_at = ?2 WHERE id = ?1",
                            rusqlite::params![dispatch_id, (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339()],
                        ).unwrap();
                    });
                }
                // A delivery advance retires the claim but keeps its capability ID.
                "cas-aeda-invalidated" => {
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        cas_store::invalidate_verification_dispatch_for_proof_drift(&cas_dir, &dispatch_id).unwrap();
                    });
                }
                _ => {}
            }
            let mut command = Command::new("sh");
            command.arg("-c").arg(&script);
            Ok((command, None))
        }).unwrap().expect("the verifier was launched");
        (dispatch.id, directory, handle)
    });
    let [progressing, stalled, ceiling, replaced, invalidated] = launched.map(|(id, directory, handle)| {
        handle.join().unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&root, &id).unwrap();
        let read = |name: &str| std::fs::read_to_string(directory.join(name)).unwrap();
        let failure = std::fs::read_to_string(directory.join("failure.log")).unwrap_or_default();
        (verdict, read("harness.stdout"), read("harness.log"), failure)
    });
    assert!(progressing.0.is_some(), "a progressing review records its verdict after its launch deadline");
    assert_eq!((stalled.0.is_none(), stalled.1.as_str()), (true, ""), "a silent review is stopped at its deadline");
    assert!(!ceiling.2.is_empty(), "the ceiling review was progressing");
    assert_eq!((ceiling.0.is_none(), ceiling.1.as_str()), (true, ""), "no extension passes the ceiling");
    for (case, run) in [("replaced", replaced), ("invalidated", invalidated)] {
        assert_eq!((run.0.is_none(), run.1.as_str()), (true, ""), "a {case} attempt kept running");
        assert!(run.3.starts_with("verifier_attempt_revoked"), "{case}: {}", run.3);
    }
}

/// cas-0b5b298b (Dec 22 8:49 AM ET): a reviewer printed its approval, but a
/// `cat` it had left waiting kept it alive, and the verdict went unread for
/// seven minutes. Claude starts such commands in their own session, so each
/// leftover here does too.
#[test]
fn a_finished_verdict_is_recorded_while_a_leftover_command_runs_cas_0b5b298b() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let first = r#"echo '{"status":"error","summary":"first"}'"#;
    let leftover = "mkfifo held; perl -MPOSIX -e 'setsid; exec @ARGV' cat held & echo $! > leftover; wait";
    // Quiet is two seconds here. (task, seconds until the deadline, harness, recorded summary)
    let cases = [
        ("cas-0b5b-leftover", 60, format!("{first}; {leftover}"), "first"),
        // Still printing progress when the deadline comes, so never quiet.
        ("cas-0b5b-deadline", 8,
            format!("(for i in $(seq 100); do echo working >&2; sleep 0.3; done) & {first}; {leftover}"), "first"),
        // An answer it goes on from, then half of the next one and a silence.
        ("cas-0b5b-working", 60, format!(
            r#"{first}; for i in 1 2 3 4 5 6 7 8; do echo working >&2; sleep 0.5; done
            printf '{{"status":"error","duration_ms":[{{"half":1}}'; sleep 5; echo '],"summary":"last"}}'"#,
        ), "last"),
    ];
    let launched = cases.map(|(id, seconds, script, expected)| {
        let task = Task::new(id.into(), id.into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let directory = root.join("verification-runs").join(&dispatch.id);
        std::fs::create_dir_all(&directory).unwrap();
        let (cas_dir, cwd) = (root.clone(), directory.clone());
        let handle = launch_with_runner(&core, &task, &dispatch, directory.join("verdict.json"), move |live, _, output| {
            let mut live = live.clone();
            live.deadline_at = chrono::Utc::now() + chrono::Duration::seconds(seconds);
            rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
                rusqlite::params![live.id, live.deadline_at.to_rfc3339()],
            ).unwrap();
            let mut command = Command::new("sh");
            command.arg("-c").arg(&script).current_dir(&cwd);
            let timing = DispatchTiming {
                ceiling: chrono::Duration::zero(),
                extension: chrono::Duration::zero(),
                extension_lead: chrono::Duration::zero(),
                answer_quiet: chrono::Duration::seconds(2),
            };
            run_harness_with_timing(&cas_dir, &live, &mut command, &output.with_file_name("prompt.txt"), output, None, timing)
                .map(|result| (HarnessRun::Exited(result), None))
        }).unwrap().expect("the verifier was launched");
        (id, dispatch.id, directory, expected, handle, std::time::Instant::now())
    });
    for (id, dispatch, directory, expected, handle, started) in launched {
        handle.join().unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch).unwrap();
        assert_eq!(verdict.map(|verdict| verdict.summary).as_deref(), Some(expected), "{id}: {}",
            std::fs::read_to_string(directory.join("failure.log")).unwrap_or_default());
        assert!(started.elapsed().as_secs() < 45, "{id} waited for its deadline");
        if let Ok(pid) = std::fs::read_to_string(directory.join("leftover")) {
            assert!(!cas_runtime::server_signals::pid_alive(pid.trim().parse().unwrap()), "{id} left its command running");
        }
    }
}

#[test]
fn automatic_verifier_records_exact_dispatch_without_hand_launch_cas_381f() {
    let child = std::env::var_os("CAS_TEST_PREMERGE_ACCOUNT_CHILD").is_some();
    let mut env = TestEnvGuard::temp_home();
    // cas-3f0a: the review broker binds the real GUI socket path,
    // HOME/.cas/factory-<session>.gui.sock (ui/factory/session.rs:252).
    // Production refuses an over-long one at startup (validate_daemon_start,
    // session.rs:238); the fixture's HOME under the capped runner's deep
    // TMPDIR exceeds macOS SUN_LEN, so HOME is a short alias of it.
    let socket_home = crate::test_paths::short_socket_tempdir();
    let home_alias = socket_home.path().join("h");
    std::os::unix::fs::symlink(env.home(), &home_alias).unwrap();
    env.set("HOME", &home_alias);
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    env.set("CAS_TEST_HUB_PATH", &bin);
    env.remove("CODEX_HOME");
    // cas-c386: the default home is logged out and the logged-in account
    // has no usage yet, so no account is recommended on capacity alone.
    std::fs::create_dir_all(env.home().join(".codex")).unwrap();
    let account = env.home().join(".codex-review");
    std::fs::create_dir_all(account.join("sessions")).unwrap();
    std::fs::write(account.join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let script = bin.join("codex");
    std::fs::write(
        &script,
        r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.174.0'; exit 0; }
codex_home=${CODEX_HOME:-"$HOME/.codex"}
if [ "$1" = login ]; then
    [ -f "$codex_home/auth.json" ] || exit 1
    echo 'Logged in using ChatGPT'
    exit 0
fi
if [ "$1" = exec ] && [ -n "$CAS_TEST_VERIFIER_ACCOUNTS" ]; then
    printf '%s\n' "${codex_home##*/}" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    if [ "${codex_home##*/}" = .codex ] || [ "$CAS_TEST_VERIFIER_STATUS" = all_exhausted ]; then
        echo 'ERROR: Your workspace is out of credits. Add credits to continue.' >&2
        exit 1
    fi
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = late_error ] || [ "$CAS_TEST_VERIFIER_STATUS" = harness_failed ] || [ "$CAS_TEST_VERIFIER_STATUS" = malformed ] || [ "$CAS_TEST_VERIFIER_STATUS" = target_move ] || [ "$CAS_TEST_VERIFIER_STATUS" = no_code ]; then
    while [ ! -f "$CAS_TEST_VERIFIER_GATE" ]; do sleep 0.05; done
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = target_move ] && ! mkdir "$CAS_TEST_VERIFIER_GATE-reviewed" 2>/dev/null; then
    echo '{"status":"supervisor_call","summary":"Review the new target before publication","confidence":0.95,"files_reviewed":"README.md","issues":"[]"}'
    exit 0
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = late_error ]; then
    echo 'Task is already Closed' >&2
    exit 1
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = harness_failed ]; then
    echo 'old diagnostic excluded from bounded tail' >&2
    i=0; while [ "$i" -lt 12 ]; do echo 'retrying transport' >&2; i=$((i+1)); done
    echo '401 Unauthorized: Missing bearer or basic authentication in header' >&2
    exit 1
fi
[ -f "$CODEX_HOME/auth.json" ] || { echo '401 Unauthorized: Missing bearer' >&2; exit 1; }
[ "$CAS_INTERNAL_LLM" = 1 ] && [ -z "$CAS_AGENT_ROLE$CAS_AGENT_ID$CAS_SESSION_ID" ] || exit 2
while [ "$#" -gt 1 ] && [ "$1" != --model ]; do shift; done
expected_model=STOCK_CODEX
if [ "$CAS_TEST_VERIFIER_STATUS" = narrow_catalogue ]; then
    printf '%s\n' "$2" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    expected_model=gpt-6-sol
fi
[ "$2" = "$expected_model" ] && [ "$3" = -c ] && [ "$4" = 'model_reasoning_effort="high"' ] || {
    printf 'unexpected verifier route: %s\n' "$*" >&2
    exit 2
}
cat "$CAS_TEST_VERIFIER_RESPONSE"
"#
        .replace("STOCK_CODEX", &cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Codex).unwrap().model),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // cas-bdde: a logged-in Claude CLI, written before any child runs.
    let claude = bin.join("claude");
    std::fs::write(&claude, r#"#!/bin/sh
[ "$1" = --version ] && { echo '9.9.9 (Claude Code)'; exit 0; }
if [ "$1" = -p ] && [ -n "$CAS_TEST_VERIFIER_ACCOUNTS" ]; then
    account=${CLAUDE_CONFIG_DIR##*/}
    printf '%s\n' "$account" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    [ "$3" = STOCK_CLAUDE ] && [ "$5" = xhigh ] || { printf 'unexpected verifier route: %s\n' "$*" >&2; exit 2; }
    # cas-7323: the spare account answers; every other one is refused. A refusal
    # prints CAS_TEST_CLAUDE_STDOUT and may record CAS_TEST_CLAUDE_RECORD in the
    # run's own session transcript, where Claude Code writes it.
    [ "$account" = .claude-spare ] && { cat "$CAS_TEST_VERIFIER_RESPONSE"; exit 0; }
    if [ -n "$CAS_TEST_CLAUDE_RECORD" ]; then
        while [ "$#" -gt 1 ] && [ "$1" != --session-id ]; do shift; done
        transcripts="$CLAUDE_CONFIG_DIR/projects/$(pwd -P | sed 's/[^A-Za-z0-9]/-/g')"
        mkdir -p "$transcripts" && printf '%s\n' "$CAS_TEST_CLAUDE_RECORD" > "$transcripts/$2.jsonl"
    fi
    default_limit_message="You've hit your limit"
    echo "${CAS_TEST_CLAUDE_STDOUT-$default_limit_message}"
    exit 1
fi
echo '{"loggedIn":true}'
"#.replace("STOCK_CLAUDE", &cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Claude).unwrap().model))
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    // cas-40040: the read-only sandbox preflight probes `bwrap` on PATH.
    // This test proves dispatch recording, not the host's namespace
    // policy, so the isolated PATH answers the probe as a capable host.
    let bwrap = bin.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Registry login probes use the CLI on PATH. Isolate that PATH in a
    // child test process, never mutate the library test process's PATH.
    if !child {
        let ambient = env.home().join("ambient-bin");
        std::fs::create_dir_all(&ambient).unwrap();
        let ambient_codex = ambient.join("codex");
        std::fs::write(&ambient_codex, r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.175.0'; exit 0; }
exec "$CAS_TEST_HUB_PATH/codex" "$@"
"#).unwrap();
        std::fs::set_permissions(&ambient_codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path =
            std::env::join_paths([ambient, bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::automatic_verifier_records_exact_dispatch_without_hand_launch_cas_381f"), "--nocapture"])
            .env("PATH", path)
            .env("CAS_TEST_PREMERGE_ACCOUNT_CHILD", "1")
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        eprintln!("{}", String::from_utf8_lossy(&result.stderr));
        return;
    }
    for status in [
        "harness_failed",
        "approved",
        "rejected",
        "supervisor_call",
        "malformed",
        "late_error",
        "target_move",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| self::run(repo, args);
        run(&["init", "-q", "-b", "epic/train"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
        commit_file(repo, "README.md", "heading\n\nbase\n\nfooter\n", "base");
        run(&["branch", "main"]);
        let lane = root.join("worktrees/worker");
        run(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            lane.to_str().unwrap(),
        ]);
        let source =
            commit_file(&lane, "README.md", "heading\n\ndelivery\n\nfooter\n", "delivery");
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let daemon =
            crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
                cas_root: root.clone(),
                ..Default::default()
            });
        let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
        let owner = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(
            owner.id.clone(),
            crate::mcp::AgentIdentitySource::ServerInternal,
        )
        .unwrap();
        // cas-a79e: a Codex worker's delivery is reviewed by the Codex stub.
        let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
        worker.metadata.insert("worker_cli".into(), "codex".into());
        core.open_agent_store().unwrap().register(&worker).unwrap();
        let mut task = Task::new("cas-381f-auto".into(), "Automatic verifier fixture".into());
        // This fixture has a local-only target and no publication remote.
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.acceptance_criteria = "Preserve the delivery".into();
        task.notes =
            "Supervisor adversarial note: preserve drafts. Receipt: scoped worker proof."
                .into();
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.parked_close_reason = Some("PASS fixture".into());
        // The delivery lane the approved merge lands on is the parent epic's.
        let mut epic = Task::new("cas-381f-epic".into(), "Train".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some("epic/train".into());
        let tasks = core.open_task_store().unwrap();
        tasks.add(&epic).unwrap();
        tasks.add(&task).unwrap();
        tasks
            .add_dependency(&cas_types::Dependency::new(
                task.id.clone(),
                epic.id.clone(),
                cas_types::DependencyType::ParentChild,
            ))
            .unwrap();
        core.open_worktree_store()
            .unwrap()
            .add(&cas_types::Worktree::new(
                "factory/worker".into(),
                "factory/worker".into(),
                "epic/train".into(),
                lane,
            ))
            .unwrap();
        let response = if status == "malformed" {
            "not a verdict".into()
        } else {
            let verdict_status = if status == "target_move" { "approved" } else { status };
            let issues = if verdict_status == "approved" {
                r#"[{"category":"scope","problem":"Touches shared wiring","severity":"warning"},{"file":null,"category":"scope","problem":"Null file reads the same","severity":"warning"}]"#
            } else {
                "[]"
            };
            let verdict = serde_json::json!({"status": verdict_status, "coverage": {"criterion 1": "findings"}, "summary": format!("{status}: operator draft probe"),
                "confidence":0.95,"files_reviewed":"README.md","issues":issues,
                "task_id":"cas-other","dispatch_id":"vdispatch-other", "verifier_capability":"forged",
                "verification_type":"epic", "duration_ms":0}).to_string();
            // cas-2b80b: `claude -p` prints the model's final text, which
            // can lead with prose and fence the object (serde: "expected
            // value at line 1 column 1"). The verdict is the last object.
            if verdict_status == "approved" {
                format!("Review complete; {{draft}} preserved.\n\n```json\n{verdict}\n```\n")
            } else {
                verdict
            }
        };
        let response_path = root.join("provider-response.json");
        std::fs::write(&response_path, response).unwrap();
        let gate = root.join("verifier-gate");
        env.set("CAS_TEST_VERIFIER_GATE", &gate);
        env.set("CAS_TEST_VERIFIER_RESPONSE", &response_path);
        env.set("CAS_TEST_VERIFIER_STATUS", status);
        // cas-f2dc: drive the real merge refusal with automatic review on;
        // the refusal leaves the one running verifier's dispatch in place.
        let held = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train")
            .err().unwrap_or_else(|| panic!("{status}: an unreviewed delivery cannot merge"));
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id)
            .unwrap()
            .unwrap();
        assert_eq!(queued_dispatch(&held), Some(dispatch.id.as_str()), "{status}: {held:?}");
        let candidate = candidate_for_dispatch(&root, &dispatch).unwrap().unwrap();
        let directory = std::fs::read_dir(root.join("verification-runs").join(&dispatch.id))
            .unwrap().next().unwrap().unwrap().path();
        let output = directory.join("verdict.json");
        assert!(
            core.emit_premerge_review_handoff(&task, &dispatch)
                .unwrap()
                .is_none(),
            "a retried merge cannot launch a second reviewer"
        );
        if status == "late_error" {
            // The dispatch settles while the verifier is still in flight.
            let tasks = core.open_task_store().unwrap();
            let mut settled = tasks.get(&task.id).unwrap();
            settled.status = cas_types::TaskStatus::Closed;
            tasks.update(&settled).unwrap();
        }
        if status == "target_move" {
            // GH #1837: the approved review is about to finish against an
            // old target. The adjacent edit touches the delivered path,
            // so the stale result cannot approve or publish a new candidate.
            commit_file(repo, "README.md",
                "new heading\n\nbase\n\nfooter\n", "target moved during review");
        }
        std::fs::write(&gate, "go").unwrap();
        let child_done = || {
            !core.open_agent_store().unwrap().list(None).unwrap().iter().any(|agent| {
                agent.metadata.contains_key(OWNER_KEY)
                    && agent.status == cas_types::AgentStatus::Active
            })
        };
        // Supervisor notices only: the registered worker (cas-a79e) also
        // receives its own close message, which is not a supervisor wake.
        let notices = || crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
            .into_iter()
            .filter(|prompt| prompt.target != worker.name && prompt.summary.as_deref() != Some("epic_close_held"))
            .collect::<Vec<_>>();
        // The verdict paths finish their merge or notice around the child's
        // exit, so also wait for each status's own end state.
        let settled = || {
            child_done()
                && match status {
                    "approved" => Command::new("git")
                        .current_dir(repo)
                        .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                        .status()
                        .is_ok_and(|s| s.success())
                        && !notices().is_empty(),
                    "target_move" => cas_store::get_latest_verification_dispatch(&root, &task.id)
                        .unwrap().is_some_and(|latest| latest.id != dispatch.id
                            && cas_store::get_verification_for_dispatch(&root, &latest.id).unwrap()
                                .is_some_and(|verdict| verdict.status == VerificationStatus::SupervisorCall)),
                    "rejected" | "supervisor_call" => !notices().is_empty(),
                    _ => true,
                }
        };
        for _ in 0..600 {
            if settled() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            settled(),
            "{status}: verifier never finished; child_done={} dispatch={:?} prompts={:?}",
            child_done(),
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap()
        );
        let claimed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        if status == "target_move" {
            assert_eq!(claimed.state, cas_types::VerificationDispatchState::Invalidated);
            let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_ne!(latest.id, dispatch.id);
            assert_ne!(latest.verifier_agent_id, claimed.verifier_agent_id);
            let verdict = cas_store::get_verification_for_dispatch(&root, &latest.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::SupervisorCall);
            assert_eq!(verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
            assert!(!Command::new("git").current_dir(repo)
                .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                .status().unwrap().success());
            continue;
        }
        if matches!(status, "harness_failed" | "malformed") {
            assert_eq!(claimed.state, cas_types::VerificationDispatchState::Pending);
            assert!(!owns(&root, &claimed));
        } else {
            assert!(owns(&root, &claimed));
        }
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
        if matches!(status, "malformed" | "harness_failed" | "late_error") {
            assert!(verdict.is_none(), "failed transport cannot approve");
        } else {
            let verdict = verdict.unwrap_or_else(|| {
                panic!(
                    "{status}: no verdict; output {:?}",
                    crate::store::open_prompt_queue_store(&root)
                        .unwrap()
                        .peek_all(10)
                        .unwrap()
                )
            });
            assert_eq!(verdict.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
            assert_eq!(
                verdict.provenance,
                cas_types::VerificationProvenance::TaskVerifier
            );
            assert_eq!(verdict.agent_id, claimed.verifier_agent_id);
            if status == "approved" {
                assert!(verdict.issues.len() == 2 && verdict.issues.iter().all(|issue|
                    issue.file.is_empty() && issue.location() == "(delivery-level)"), "{:?}", verdict.issues);
            }
        }
        let body = std::fs::read_to_string(output.with_file_name("prompt.txt")).unwrap();
        assert!(body.contains(&candidate.proof.worktree_root));
        assert!(body.contains("preserve drafts"));
        assert!(body.contains("scoped worker proof"));
        // cas-e17a: the verifier reads the evidence where park wrote it.
        let base = crate::config::resolved_factory_artifacts_root(None);
        let [evidence, _] = crate::config::factory_task_artifact_dirs(&root, &base, &task.id);
        assert!(body.contains(&evidence.display().to_string()), "{status}: {}", evidence.display());
        let prompts = notices();
        if status == "approved" {
            assert!(
                self::run(
                    repo,
                    &["merge-base", "--is-ancestor", &source, "epic/train"]
                )
                .is_empty()
            );
            // GH #2365: the landed merge opens the supervisor's next step,
            // so it wakes it exactly once.
            assert_eq!(prompts.len(), 1, "a landed automatic merge wakes the supervisor once: {prompts:?}");
            assert!(prompts[0].prompt.contains(&dispatch.id), "{prompts:?}");
        } else if status == "late_error" {
            // A late verifier error on a settled dispatch stays silent.
            assert!(prompts.is_empty(), "no recovery notice: {prompts:?}");
        } else {
            assert_eq!(
                prompts.len(),
                1,
                "{status}: exactly one actionable notice: {prompts:?}"
            );
            assert!(
                prompts[0].prompt.contains(match status {
                    // The refused output itself, not just the parse error.
                    "malformed" => "not a verdict",
                    "harness_failed" =>
                        "401 Unauthorized: Missing bearer or basic authentication in header",
                    _ => "operator draft probe",
                }),
                "{status}: {:?}",
                prompts[0]
            );
            if status == "rejected" {
                assert!(!Command::new("git").current_dir(repo)
                    .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                    .status().unwrap().success(), "rejected code never lands");
            }
            if status == "harness_failed" {
                let diagnostics =
                    std::fs::read_to_string(output.with_file_name("harness.log")).unwrap();
                assert!(
                    !prompts[0]
                        .prompt
                        .contains(diagnostics.lines().next().unwrap())
                );
            }
        }
        if status == "supervisor_call" {
            // cas-d5bb / cas-44eb: an answer is context for the verifier,
            // not a supervisor-authored final approval.
            let question = cas_store::get_verification_for_dispatch(&root, &dispatch.id)
                .unwrap().unwrap().summary;
            let answer = "Scope reviewed: preserve drafts and use the existing scoped receipt.";
            std::fs::write(&response_path, serde_json::json!({
                "status":"approved", "summary":"Independent verdict after scope answer",
                "confidence":0.95, "files_reviewed":"README.md", "issues":"[]",
            }).to_string()).unwrap();
            env.set("CAS_TEST_VERIFIER_STATUS", "approved");
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id":task.id, "dispatch_id":dispatch.id,
                "status":"supervisor_call", "summary":answer,
            })).unwrap();
            runtime.block_on(core.cas_verification_add(
                rmcp::handler::server::wrapper::Parameters(request),
            )).unwrap();
            let resumed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            assert_eq!(resumed.id, dispatch.id);
            assert_ne!(resumed.verifier_agent_id, claimed.verifier_agent_id);
            for _ in 0..600 {
                if settled() { break; }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(settled());
            let final_dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            let final_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            assert_eq!(final_dispatch.state, cas_types::VerificationDispatchState::Resolved);
            assert_eq!(final_verdict.status, VerificationStatus::Approved);
            assert_eq!(final_verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
            assert_eq!(final_verdict.agent_id, resumed.verifier_agent_id);
            let conversation = std::fs::read_dir(root.join("verification-runs").join(&dispatch.id))
                .unwrap().map(|entry| entry.unwrap().path().join("prompt.txt"))
                .filter(|path| path != &output.with_file_name("prompt.txt"))
                .map(|path| std::fs::read_to_string(path).unwrap())
                .find_map(|body| body.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find_map(|value| value.get("supervisor_calls").cloned()))
                .unwrap();
            let summaries = conversation.as_array().unwrap().iter()
                .map(|call| call["summary"].as_str().unwrap()).collect::<Vec<_>>();
            assert!(summaries.contains(&question.as_str()));
            assert!(summaries.contains(&answer));
            assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().is_some());
        }
        if status == "harness_failed" {
            let old_child = dispatch.verifier_agent_id.as_deref().unwrap();
            let old_stderr = std::fs::read(output.with_file_name("harness.log")).unwrap();
            std::fs::write(&response_path, serde_json::json!({
                "status":"approved", "summary":"replacement reviewed the candidate",
                "confidence":0.95, "files_reviewed":"README.md", "issues":"[]",
            }).to_string()).unwrap();
            env.set("CAS_TEST_VERIFIER_STATUS", "approved");
            // GH #2135: the first attempt's deadline lapses before the retry,
            // so the replacement must refresh and review the same dispatch.
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
                rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
            ).unwrap();
            // Retry the merge's automatic handoff once, retaining its join
            // handle so completion needs no new timer or polling loop.
            let handle = core.emit_premerge_review_handoff(&task, &claimed).unwrap().unwrap();
            let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_eq!(replacement.id, dispatch.id);
            assert_ne!(replacement.verifier_agent_id.as_deref(), Some(old_child));
            assert!(core.emit_premerge_review_handoff(&task, &replacement).unwrap().is_none());
            let stale = CasCore::with_daemon(root.clone(), None, core.daemon.clone());
            stale.bind_agent_identity(old_child.into(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id":task.id, "dispatch_id":dispatch.id, "coverage":r#"{"task goal":"findings"}"#, "status":"rejected",
                "summary":"stale child's competing verdict", "issues":"[]",
            })).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            assert!(runtime.block_on(stale.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).is_err());
            handle.join().unwrap();
            let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::Approved);
            assert_eq!(verdict.agent_id, replacement.verifier_agent_id);
            assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().is_some());
            assert_eq!(std::fs::read(output.with_file_name("harness.log")).unwrap(), old_stderr);
        }
        eprintln!(
            "AUTOMATIC_VERIFIER row={status} hand_launches=0 dispatch={} candidate={}",
            dispatch.id, candidate.proof.head_commit
        );
    }
    // GH #1867: a no-code close dispatch has no candidate proof. The same
    // daemon-owned verifier reviews it and records the exact verdict, and
    // the owner hears about either outcome. GH #2383: an approval of a
    // train delivery whose worker blocked on the wait closes it for the
    // train owner; a real gate stays held and is recorded on the task.
    for case in ["approved", "foreign-train", "rejected", "candidate-lane"] {
        let status = if case == "rejected" { "rejected" } else { "approved" };
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        self::run(repo, &["init", "-q", "-b", "main"]);
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        commit_file(repo, "README.md", "base\n", "base");
        std::fs::write(root.join("config.toml"), "[verification]\nenabled = true\n[worktrees]\nenabled = false\n[qa]\nmode = 'batch'\nevidence_gate = false\n").unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_TEST_VERIFIER_STATUS", "no_code");
        let gate = root.join("verifier-gate");
        env.set("CAS_TEST_VERIFIER_GATE", &gate);
        let response = root.join("provider-response.json");
        std::fs::write(&response, serde_json::json!({"status": status, "coverage": {"task goal": "findings"},
            "summary": "no-code proof reviewed", "confidence": 0.9,
            "files_reviewed": "", "issues": "[]"}).to_string()).unwrap();
        env.set("CAS_TEST_VERIFIER_RESPONSE", &response);
        let daemon = crate::mcp::daemon::EmbeddedDaemon::new(
            crate::mcp::daemon::EmbeddedDaemonConfig { cas_root: root.clone(), ..Default::default() },
        );
        let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
        let mut owner = cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        owner.factory_session = Some("no-code-session".into());
        core.open_agent_store().unwrap().register(&owner).unwrap();
        let mut worker = cas_types::Agent::new_with_role(
            "worker".into(), "worker".into(), cas_types::AgentRole::Worker,
        );
        worker.factory_session = owner.factory_session.clone();
        // cas-a79e: a Codex worker's delivery is reviewed by the Codex stub.
        worker.metadata.insert("worker_cli".into(), "codex".into());
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(worker.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut candidate_head = None;
        if case == "candidate-lane" {
            run(repo, &["config", "user.name", "Fixture"]);
            run(repo, &["config", "user.email", "fixture@example.invalid"]);
            run(repo, &["checkout", "-q", "-b", "factory/walked"]);
            let walked_tip = commit_file(repo, "walked.rs", "delivery\n", "delivery");
            run(repo, &["checkout", "-q", "main"]);
            let mut walked = Task::new("cas-8d35-walked".into(), "Walked delivery".into());
            walked.status = cas_types::TaskStatus::AwaitingMerge;
            walked.deliverables.factory_branch_anchor = Some(walked_tip);
            core.open_task_store().unwrap().add(&walked).unwrap();
            let preparer = CasCore::with_daemon(root.clone(), None, None);
            preparer.set_agent_id_for_testing(owner.id.clone());
            let candidate = preparer.build_verification_candidate_sync(
                &walked, repo, "factory/walked", "main",
                context_digest(&root, &walked).unwrap(), None,
            ).unwrap();
            run(repo, &["checkout", "-q", "--detach", &candidate.proof.head_commit]);
            candidate_head = Some(candidate.proof.head_commit);
        }
        // Factory reviews cross the real local control boundary. A session
        // name alone cannot stand in for the daemon that claims the review.
        use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
            ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
            decode_length, encode_message, gui_socket_path, local_gui_capabilities,
        };
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let session = owner.factory_session.clone().unwrap();
        let socket = gui_socket_path(&session);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let broker_root = root.clone();
        let (claimed, claim) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || {
            let mut ready = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            assert!(unsafe { libc::poll(&mut ready, 1, 10000) } > 0);
            let (mut client, _) = listener.accept().unwrap();
            client.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            client.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            client.write_all(&encode_message(&DaemonMessage::Welcome {
                session_name: session.clone(),
                state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                    epic_title: None, cols: 80, rows: 24 },
                scrollback: None, protocol_version: PROTOCOL_VERSION,
                capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            }).unwrap()).unwrap();
            let mut header = [0; FRAME_HEADER_SIZE];
            client.read_exact(&mut header).unwrap();
            let mut body = vec![0; decode_length(&header)];
            client.read_exact(&mut body).unwrap();
            let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
                else { panic!("unexpected factory control"); };
            let review = factory_launch::launch(&broker_root, &session, &dispatch_id)
                .unwrap().unwrap();
            client.write_all(&encode_message(&DaemonMessage::VerifierLaunched {
                dispatch_id: dispatch_id.clone(),
            }).unwrap()).unwrap();
            claimed.send(dispatch_id).unwrap();
            review.join().unwrap();
            std::fs::remove_file(socket).unwrap();
        });
        let mut task = Task::new("cas-e50f-no-code".into(), "No-code close".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.task_type = cas_types::TaskType::Chore;
        task.assignee = Some(worker.name.clone());
        task.risk = vec![cas_types::TaskRisk::None];
        task.execution_note = Some("no-code".into());
        task.external_ref = Some("artifact:cas-e50f/report".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let mut train = Task::new("cas-2383-train".into(), "Train".into());
        train.task_type = cas_types::TaskType::Epic;
        train.epic_verification_owner = Some(if case == "foreign-train" { "other-owner".into() } else { owner.id.clone() });
        core.open_task_store().unwrap().add(&train).unwrap();
        core.open_task_store().unwrap().add_dependency(&cas_types::Dependency::new(
            task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "id": task.id, "reason": "External artifact published; no source changes",
        })).unwrap();
        let close = runtime.block_on(crate::async_runtime::heap_future(|| {
            core.cas_task_close(rmcp::handler::server::wrapper::Parameters(request))
        })).unwrap();
        assert_eq!(close.is_error, Some(true), "initial close must await review: {close:?}");
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("real close did not dispatch: {close:?}"));
        assert_eq!(claim.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), dispatch.id);
        let dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(dispatch.requester_agent_id, worker.id);
        assert_eq!(dispatch.owner_agent_id, owner.id);
        if let Some(head) = candidate_head {
            assert_eq!(dispatch.repository.as_ref().map(|proof| &proof.head_commit), Some(&head));
        }
        assert!(core.open_task_store().unwrap().get(&task.id).unwrap().pending_verification);
        assert!(owns(&root, &dispatch));
        assert_ne!(dispatch.verifier_agent_id.as_deref(), Some(worker.id.as_str()));
        assert_ne!(dispatch.verifier_agent_id.as_deref(), Some(owner.id.as_str()));
        // The worker records the documented verification wait (GH #2383).
        let wait = crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id);
        let blocked = runtime.block_on(core.cas_task_update(rmcp::handler::server::wrapper::Parameters(
            serde_json::from_value(serde_json::json!({"id": task.id, "status": "blocked", "notes": wait})).unwrap(),
        ))).unwrap();
        assert_ne!(blocked.is_error, Some(true), "{blocked:?}");
        std::fs::write(&gate, "go").unwrap();
        broker.join().unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()
            .unwrap_or_else(|| panic!("{status}: no verdict; notices {prompts:?}"));
        assert_eq!(verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
        assert_eq!(verdict.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        assert_eq!(verdict.status.to_string(), status);
        assert_eq!(verdict.agent_id,
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id);
        let closed = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert_eq!(closed.status == cas_types::TaskStatus::Closed, status == "approved",
            "{case}: {:?} notes {}; notices {prompts:?}", closed.status, closed.notes);
        // Approval closes and tells the worker; a held verdict queues its
        // own notice. Either way one row names the dispatch.
        assert_eq!(
            prompts.iter().filter(|row| row.prompt.contains(&dispatch.id)).count(),
            1,
            "{status}: {prompts:?}"
        );
        eprintln!("NO_CODE_CLOSE case={case} status={status} dispatch={} verifier={:?} verdict={}",
            dispatch.id, verdict.agent_id, verdict.id);
    }
    let claude_home = env.home().join(".claude-review");
    std::fs::create_dir_all(&claude_home).unwrap();
    let reset = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
    std::fs::write(
        claude_home.join(".cas-claude-usage.json"),
        serde_json::json!({"identity": null, "observed_at": chrono::Utc::now(), "windows": [
            {"name": "5h", "used_percent": 10.0, "reset_at": reset, "spend_dollars": null},
            {"name": "weekly", "used_percent": 20.0, "reset_at": reset, "spend_dollars": null},
        ]})
        .to_string(),
    )
    .unwrap();
    let launches = env.home().join("verifier-accounts");
    let response = env.home().join("quota-response.json");
    std::fs::write(&response, r#"{"status":"rejected","summary":"Fixture verdict","coverage":{"task goal":"findings"}}"#).unwrap();
    env.set("CAS_TEST_VERIFIER_ACCOUNTS", &launches);
    env.set("CAS_TEST_VERIFIER_RESPONSE", &response);
    // cas-7323: Claude's refusal wording has drifted ("session limit", then
    // "5-hour limit", then "weekly limit"), so a refused account hands over to
    // the next one by what the run's own transcript records; the printed text
    // is the fallback. (id, printed text, transcript record, hands over)
    let refusal = |api_error: Option<&str>, text: &str| {
        let mut record = serde_json::json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit",
            "message": {"content": [{"type": "text", "text": text}]}});
        if let Some(api_error) = api_error {
            record["apiError"] = api_error.into();
        }
        Some(record.to_string())
    };
    let claude_cases = [
        ("cas-7323-record", "", refusal(Some("usage_limit_reached"), "Quota spent until Friday"), true),
        ("cas-7323-weekly", "You've hit your weekly limit · resets Nov 29, 4pm (America/New_York)", None, true),
        ("cas-7323-five-hour", "You've hit your 5-hour limit · resets 3pm", None, true),
        ("cas-7323-session", "You've hit your session limit · resets 3pm", None, true),
        ("cas-7323-mention", "Reviewer note: the author says you've hit your limit of retries", None, false),
        ("cas-7323-transient", "API Error: Request rejected (429)", refusal(None, "API Error: Request rejected (429)"), false),
    ];
    let mut ids = vec!["cas-credit-retry", "cas-credit-exhausted"];
    ids.extend(claude_cases.iter().map(|case| case.0));
    ids.push("cas-a79e-claude-delivery");
    ids.push("cas-verifier-catalogue");
    let (_dir, core, _, dispatches) = contention_fixture(&ids);
    env.set("CAS_ROOT", &core.cas_root);
    // cas-a79e (#597615): a delivery is reviewed by its own provider first.
    // The fixture's tasks have no registered assignee, so they are Claude's;
    // the Codex account cases below review a Codex worker's delivery.
    let mut codex_worker = cas_types::Agent::new_with_role("codex-delivery".into(), "codex-delivery".into(), cas_types::AgentRole::Worker);
    codex_worker.metadata.insert("worker_cli".into(), "codex".into());
    core.open_agent_store().unwrap().register(&codex_worker).unwrap();
    let codex = |task: &Task| Task { assignee: Some(codex_worker.name.clone()), ..task.clone() };
    // cas-dddb: the preferred account lists no verifier model, so a second
    // logged-in Codex account reviews before Claude, on its own catalogue's
    // fallback model (cas-3857).
    let second = env.home().join(".codex-spare");
    std::fs::create_dir_all(second.join("sessions")).unwrap();
    std::fs::write(second.join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    for (folder, slug) in [(&account, "gpt-6-astra"), (&second, "gpt-6-sol")] {
        std::fs::write(folder.join("models_cache.json"), serde_json::json!({
            "fetched_at": chrono::Utc::now(), "client_version": "0.174.0",
            "models": [{"slug": slug}],
        }).to_string()).unwrap();
    }
    env.set("CAS_TEST_VERIFIER_STATUS", "narrow_catalogue");
    let ((task, dispatch), quota_dispatches) = dispatches.split_last().unwrap();
    launch_local(&core, &codex(task), dispatch).unwrap().unwrap().join().unwrap();
    let attempts = std::fs::read_to_string(&launches).unwrap();
    assert_eq!(attempts.lines().collect::<Vec<_>>(), [".codex-spare", "gpt-6-sol"]);
    let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Rejected);
    std::fs::remove_file(account.join("models_cache.json")).unwrap();
    std::fs::remove_dir_all(second).unwrap();
    std::fs::write(env.home().join(".codex/auth.json"), "{}").unwrap();
    for ((task, dispatch), mode, attempts, status) in [
        (&quota_dispatches[0], "one_exhausted", vec![".codex", ".codex-review"], VerificationStatus::Rejected),
        (&quota_dispatches[1], "all_exhausted", vec![".codex-review", ".claude-review"], VerificationStatus::SupervisorCall),
    ] {
        let task = &codex(task);
        env.set("CAS_TEST_VERIFIER_STATUS", mode);
        std::fs::write(&launches, "").unwrap();
        launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
        assert_eq!(std::fs::read_to_string(&launches).unwrap().lines().collect::<Vec<_>>(), attempts);
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, status);
        assert!(launch_local(&core, task, dispatch).unwrap().is_none());
        let prompts = crate::store::open_prompt_queue_store(&core.cas_root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.iter().filter(|row| row.prompt.contains(&dispatch.id)).count(), 1);
        if status == VerificationStatus::SupervisorCall {
            assert!(waiting_on_exhausted_accounts(&verdict));
            for name in attempts {
                assert!(verdict.summary.contains(name));
            }
        }
    }
    let spare = env.home().join(".claude-spare");
    std::fs::create_dir_all(&spare).unwrap();
    // Busier than the first account, so it is only chosen once that one is refused.
    std::fs::write(
        spare.join(".cas-claude-usage.json"),
        serde_json::json!({"identity": null, "observed_at": chrono::Utc::now(), "windows": [
            {"name": "5h", "used_percent": 50.0, "reset_at": reset, "spend_dollars": null},
            {"name": "weekly", "used_percent": 60.0, "reset_at": reset, "spend_dollars": null},
        ]})
        .to_string(),
    )
    .unwrap();
    for ((task, dispatch), (id, stdout, record, hands_over)) in quota_dispatches[2..].iter().zip(claude_cases) {
        for folder in [&claude_home, &spare] {
            let _ = std::fs::remove_file(folder.join(crate::account_selection::EXHAUSTION_MARKER));
        }
        env.set("CAS_TEST_CLAUDE_STDOUT", stdout);
        match &record {
            Some(record) => env.set("CAS_TEST_CLAUDE_RECORD", record),
            None => env.remove("CAS_TEST_CLAUDE_RECORD"),
        }
        std::fs::write(&launches, "").unwrap();
        launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
        let attempted = std::fs::read_to_string(&launches).unwrap();
        let expected: &[&str] = if hands_over { &[".claude-review", ".claude-spare"] } else { &[".claude-review"] };
        assert_eq!(attempted.lines().collect::<Vec<_>>(), expected, "{id}");
        assert_eq!(crate::account_selection::exhausted_until(&claude_home).is_some(), hands_over, "{id}");
        if hands_over {
            let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::Rejected, "{id}");
        }
    }
    let provider = crate::accounts::Provider::Codex;
    let accounts = crate::account_registry::collect_for(provider, env.home(), false).unwrap();
    let policy = crate::account_selection::load_policy(Some(&core.cas_root));
    let now = chrono::Utc::now();
    assert!(crate::account_selection::launch_choice(&accounts, provider, now, &policy).recommended.is_none());
    let eligible = crate::account_selection::launch_choice(&accounts, provider, now + chrono::Duration::hours(1), &policy);
    assert_eq!(eligible.recommended.unwrap().account.name, "main");

    // cas-a79e (#597615): a Codex supervisor's or worker's delivery is
    // reviewed by Codex first and a Claude delivery by Claude. Once every
    // Claude account is spent, a Claude delivery falls back to Codex.
    use cas_mux::SupervisorCli::{Agy, Claude, Codex};
    let (task, dispatch) = quota_dispatches.last().unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("codex-supervisor".into(), "codex-supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    let mut agy_worker = cas_types::Agent::new_with_role("agy-delivery".into(), "agy-delivery".into(), cas_types::AgentRole::Worker);
    agy_worker.metadata.insert("worker_cli".into(), "agy".into());
    core.open_agent_store().unwrap().register(&agy_worker).unwrap();
    let supervised = Task { assignee: Some(supervisor.name.clone()), ..task.clone() };
    let agy_task = Task { assignee: Some(agy_worker.name.clone()), ..task.clone() };
    assert_eq!(verifier_order(delivery_harness(&core, &supervised)), [Codex, Claude, Agy]);
    assert_eq!(verifier_order(delivery_harness(&core, &codex(task))), [Codex, Claude, Agy]);
    assert_eq!(verifier_order(delivery_harness(&core, task)), [Claude, Codex, Agy]);
    assert_eq!(verifier_order(delivery_harness(&core, &agy_task)), [Agy, Claude, Codex]);
    for folder in [".codex", ".codex-review", ".claude-review"] {
        let _ = std::fs::remove_file(env.home().join(folder).join(crate::account_selection::EXHAUSTION_MARKER));
    }
    crate::account_selection::mark_exhausted(&spare, chrono::Utc::now()).unwrap();
    env.remove("CAS_TEST_CLAUDE_STDOUT");
    env.remove("CAS_TEST_CLAUDE_RECORD");
    env.set("CAS_TEST_VERIFIER_STATUS", "one_exhausted");
    std::fs::write(&launches, "").unwrap();
    launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&launches).unwrap().lines().collect::<Vec<_>>(), [".claude-review", ".codex", ".codex-review"]);
    let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Rejected);
    // cas-416f: each model reads its own wording, also after a failover.
    let asked: Vec<_> = std::fs::read_dir(core.cas_root.join("verification-runs").join(&dispatch.id)).unwrap()
        .map(|attempt| std::fs::read_to_string(attempt.unwrap().path().join("prompt.txt")).unwrap().contains("review_areas")).collect();
    assert_eq!((asked.len(), asked.iter().filter(|asked| **asked).count()), (3, 1), "only Claude's attempt asks for review areas");
}
