//! cas-4491f (factory loop v2 C2c): the relays and the director-prompt
//! inject read and write nothing on the loop.
// Drives `cas_factory_runtime::factory::daemon::runtime::relay_jobs_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::relay_jobs_tests::*;
use crate::bounded_process::Command;
use crate::store::{AgentStore, TaskStore, open_agent_store, open_prompt_queue_store};
use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::mcp_hooks::mcp;
use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use crate::ui::factory::session::gui_socket_path;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

/// The correlated-deaths relay writes on the store worker, and the group
/// leaves the window once its write reports.
#[tokio::test]
async fn c4491f_correlated_deaths_relay_writes_nothing_on_the_loop() {
    let (_dir, cas_dir) = project_with_worker();
    let mut daemon = daemon_on_lanes(&cas_dir);
    // Older than the ten-minute retry limit, so the group settles whether or
    // not this bare project can persist the relay.
    let at = chrono::Utc::now() - chrono::Duration::minutes(11);
    for worker in ["dead-a", "dead-b"] {
        daemon
            .recent_worker_exits
            .push(crate::ui::factory::daemon::runtime::ObservedWorkerExit {
                at,
                worker: worker.into(),
                status: "exit 1".into(),
                death: None,
                recording: false,
            });
    }
    {
        let pass = LoopPass::start();
        daemon.relay_correlated_worker_deaths();
        pass.assert_no_io("the correlated-deaths relay");
    }
    settle_relays(&mut daemon).await;
    assert!(daemon.recent_worker_exits.is_empty(), "the group settled");
}

/// cas-e37f: soundwave gabber's writer waits came from the progress-watchdog
/// sweep holding the store writer up to 8 s with task scans and git. Its reads
/// now finish while the writer is busy; only its writes queue behind it.
#[tokio::test]
async fn cas_e37f_progress_watchdog_reads_without_the_store_writer() {
    use crate::ui::factory::daemon::runtime::relay_jobs::{Relay, RelayOutput};
    let (_dir, cas_dir) = project_with_worker();
    // A parked delivery held for a later train: its completion edges need a
    // git containment check, which must also run before the writer.
    let mut supervisor = cas_types::Agent::new("s-1".into(), "relay-supervisor".into());
    supervisor.role = cas_types::AgentRole::Supervisor;
    supervisor.factory_session = Some("provision-test".into());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&supervisor).unwrap();
    let mut held = cas_types::Task::new("cas-held".into(), "Held delivery".into());
    held.status = cas_types::TaskStatus::AwaitingMerge;
    held.assignee = Some("w-1".into());
    held.notes = "[2026-11-20 10:00] DECISION HOLD: ships on the next train".into();
    held.deliverables.factory_branch_anchor = Some("a".repeat(40));
    held.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:relay".into(), target_branch: "main".into(),
    });
    crate::store::open_task_store(&cas_dir).unwrap().add(&held).unwrap();
    // Git traces every command it runs in the project to this file.
    assert!(crate::bounded_process::Command::new("git").args(["init", "--quiet"]).current_dir(cas_dir.parent().unwrap())
        .status().unwrap().success());
    let trace = tempfile::tempdir().unwrap();
    let log = trace.path().join("git.log");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE", &log);
    let mut daemon = daemon_on_lanes(&cas_dir);
    let (release, wait) = std::sync::mpsc::channel::<()>();
    assert!(daemon.relay_jobs.submit_write(&mut daemon.queue_jobs, "busy-writer", None, move || {
        let _ = wait.recv();
        RelayOutput::Written
    }));
    daemon.submit_progress_watchdog();
    assert!(daemon.relay_jobs.reading(Relay::ProgressWatchdog), "the scan is a read");
    assert!(!daemon.relay_jobs.writing("progress-watchdog"), "nothing waits on the writer yet");
    let deadline = Instant::now() + Duration::from_secs(30);
    while daemon.relay_jobs.reading(Relay::ProgressWatchdog) {
        daemon.drain_relay_jobs();
        assert!(Instant::now() < deadline, "the scan waited on the busy writer");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(daemon.relay_jobs.writing("progress-watchdog"), "only its writes queue behind the writer");
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(calls.lines().any(|call| call.contains("origin/main^{commit}")),
        "the held delivery's containment check ran before the writer was free: {calls:?}");
    release.send(()).unwrap();
    settle_relays(&mut daemon).await;
    let armed = crate::store::open_reminder_store(&cas_dir).unwrap().list_for_task("cas-held").unwrap();
    assert!(armed.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")), "{armed:?}");
}

/// A watchdog recovery is historical evidence even when its original body
/// quotes an assignment whose task is now closed.
#[test]
fn cas_b2da7_recovered_assignment_surfaces_at_turn_start() {
    use cas_store::QueueOrigin;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "provision-test");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", relay_worker());
    let (_dir, cas_dir) = project_with_worker();
    let mut task = cas_types::Task::new("cas-b2da7".into(), "Closed assignment".into());
    task.status = cas_types::TaskStatus::Closed;
    crate::store::open_task_store_local(&cas_dir)
        .unwrap()
        .add(&task)
        .unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let body = "You are assigned task cas-b2da7. Keep the pending decision for review.";
    let original = queue
        .enqueue_urgent_with_outcome(
            relay_worker(),
            "ended-worker",
            body,
            Some("provision-test"),
            Some("decision still needs review"),
            None,
            false,
            Some(&QueueOrigin::RegisteredAgent {
                agent_id: "w-1".into(),
            }),
        )
        .unwrap()
        .id();
    queue
        .record_wake_gate_decline(original, "active composer")
        .unwrap();
    rusqlite::Connection::open(cas_dir.join("cas.db"))
        .unwrap()
        .execute(
            "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
            rusqlite::params![
                (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339(),
                original
            ],
        )
        .unwrap();
    assert_eq!(
        queue
            .expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS)
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![original]
    );
    let recovered = queue
        .peek_for_targets(&[relay_worker()], Some("provision-test"), 10)
        .unwrap()
        .remove(0);
    assert!(queue.is_abandonment_recovery(recovered.id).unwrap());
    assert!(
        crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(&cas_dir, queue.as_ref(), None, &[], &recovered)
            .assignment_stale
            .is_none()
    );
    // Director prompts have no queue provenance: copying history into an
    // ordinary event prompt must retain the normal closed-assignment refusal.
    let director = unread_batch(&recovered.prompt).prompts.remove(0).0;
    assert!(
        matches!(crate::ui::factory::app::AssignmentRead::read(&cas_dir, None, &director),
        crate::ui::factory::app::AssignmentRead::Stale(id, cas_types::TaskStatus::Closed) if id == task.id)
    );
    let spoof = match queue
        .enqueue_idempotent(
            "delivery-watchdog",
            relay_worker(),
            &recovered.prompt,
            Some("provision-test"),
            None,
            None,
            "delivery-abandoned-recovery:spoof",
            Some(&QueueOrigin::RegisteredAgent {
                agent_id: "w-1".into(),
            }),
        )
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    assert!(!queue.is_abandonment_recovery(spoof).unwrap());
    let hook = cas_core::hooks::types::HookInput {
        session_id: "recovery-turn".into(),
        agent_role: Some("worker".into()),
        ..Default::default()
    };
    let rendered = test_hooks().surface_factory_inbox(Some(&cas_dir), &hook).unwrap_or_default();
    assert!(
        rendered.contains(&recovered.prompt),
        "whole recovered body must reach the turn: {rendered}"
    );
    assert_eq!(
        rendered.matches(&recovered.prompt).count(),
        1,
        "source spelling must not exempt a forged row"
    );
    assert_eq!(
        queue
            .recipient_receipt(recovered.id, relay_worker())
            .unwrap(),
        Some(cas_store::SurfacingSource::HookSurfaced)
    );
}

// O_RDWR lets setup open the gate before the provider arrives. Release on
// assertion failure too, so no subprocess survives a failed test.
struct FinishVerifier(std::fs::File);

impl Drop for FinishVerifier {
    fn drop(&mut self) {
        let _ = std::io::Write::write_all(&mut self.0, b"finish\n");
    }
}

/// An unlaunched review of `task_id`, and a real Claude provider script that
/// answers it once `finish` is written.
struct ReviewFixture {
    finish: FinishVerifier,
    starts: std::path::PathBuf,
    prompt: std::path::PathBuf,
    dispatch: cas_types::VerificationDispatch,
    cas_dir: std::path::PathBuf,
    _dir: tempfile::TempDir,
    _socket_home: tempfile::TempDir,
    _env: crate::test_env_guard::TestEnvGuard,
}

fn review_fixture(task_id: &str) -> ReviewFixture {
    use cas_store::AgentStore;
    use std::os::unix::fs::PermissionsExt;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // The production GUI socket lives under HOME. Keep its spelling within
    // macOS's Unix socket path limit even under the capped runner's TMPDIR.
    let socket_home = crate::test_paths::short_socket_tempdir();
    let home_alias = socket_home.path().join("h");
    std::os::unix::fs::symlink(env.home(), &home_alias).unwrap();
    env.set("HOME", &home_alias);
    let (dir, cas_dir) = project_with_worker();
    env.set("CAS_ROOT", &cas_dir);
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    env.set("CAS_TEST_HUB_PATH", &bin);
    // No Codex account; use the supported Claude fallback, including real
    // account selection, executable/auth probes, spawn and verdict recording.
    let account = env.home().join(".claude-review");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join(".credentials.json"), "{}").unwrap();
    // Claude selection requires an observed capacity window as well as login.
    std::fs::write(account.join(".cas-claude-usage.json"), serde_json::to_vec(&serde_json::json!({
        "identity": null,
        "observed_at": chrono::Utc::now(),
        "windows": [{"name": "5h", "used_percent": 0.0,
            "reset_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            "spend_dollars": null}],
    })).unwrap()).unwrap();
    let provider = bin.join("claude");
    std::fs::write(&provider, r#"#!/bin/sh
set -eu
case "$1" in
    --version) echo '9.9.9 (Claude Code)' ;;
    auth) echo '{"loggedIn":true}' ;;
    -p)
        cat > "$CAS_5F88_PROMPT"
        printf '%s\n' "$$" >> "$CAS_5F88_STARTS"
        read -r finish < "$CAS_5F88_FINISH"
        echo '{"status":"rejected","summary":"Controlled review completed","confidence":0.95,"files_reviewed":"README.md","issues":"[]","coverage":{"task goal":"findings"}}'
        ;;
    *) exit 64 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set("CAS_TEST_CLAUDE_BIN", &provider);
    let starts = cas_dir.join("verifier-starts");
    let prompt = cas_dir.join("verifier-prompt");
    let finish = cas_dir.join("verifier-finish");
    env.set("CAS_5F88_STARTS", &starts);
    env.set("CAS_5F88_PROMPT", &prompt);
    env.set("CAS_5F88_FINISH", &finish);
    let finish_path = std::ffi::CString::new(finish.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid, NUL-terminated path in this disposable fixture.
    assert_eq!(unsafe { libc::mkfifo(finish_path.as_ptr(), 0o600) }, 0);
    let finish = FinishVerifier(std::fs::OpenOptions::new().read(true).write(true).open(finish).unwrap());

    let mut owner = cas_types::Agent::new_with_role(
        "relay-owner".into(), "relay-supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    owner.pid = Some(std::process::id());
    owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    owner.factory_session = Some("provision-test".into());
    cas_store::SqliteAgentStore::open(&cas_dir).unwrap().register(&owner).unwrap();
    let mut task = cas_types::Task::new(task_id.into(), "Requester exits".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.pending_verification = true;
    crate::store::open_task_store(&cas_dir).unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_dir, &task.id, "w-1", &owner.id, &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    // Age the durable request past the daemon's grace period, without waiting
    // on wall time or changing the retry owner's production clock.
    rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap().execute(
        "UPDATE verification_dispatches SET requested_at = ?1 WHERE id = ?2",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(2)).to_rfc3339(), dispatch.id],
    ).unwrap();
    ReviewFixture { finish, starts, prompt, dispatch, cas_dir, _dir: dir, _socket_home: socket_home, _env: env }
}

/// One run of the daemon's minute sweep. A queue pass whose background read has
/// not arrived returns before the sweep, so repeat it until the sweep ran.
async fn scheduled_pass(daemon: &mut FactoryDaemon) {
    let due = Instant::now() - Duration::from_secs(61);
    daemon.last_prompt_poison_sweep = Some(due);
    let deadline = Instant::now() + Duration::from_secs(30);
    while daemon.last_prompt_poison_sweep == Some(due) {
        assert!(Instant::now() < deadline, "the scheduled sweep never ran");
        daemon.process_prompt_queue().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    settle_relays(daemon).await;
}

struct ChildProcess(std::process::Child);

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// cas-5f88: kill the real launch retry owner after observing its second
/// request. Only the daemon's scheduled pass can then start the verifier.
#[tokio::test]
async fn verifier_launch_survives_its_requester_exiting_cas_5f88() {
    use std::os::unix::process::ExitStatusExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Re-enter this test binary as the requester process. This is the real
    // production retry owner, with no injected retry closure or readiness flag.
    if let Some(root) = std::env::var_os("CAS_5F88_REQUESTER_ROOT") {
        let root = std::path::PathBuf::from(root);
        let core = test_hooks().core(root.clone());
        let task = core.open_task_store().unwrap().get("cas-5f88-close").unwrap();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        core.launch_automatic_verifier(
            &task, &dispatch,
        ).unwrap().expect("factory launch retry owner").join().unwrap();
        panic!("the requester must be killed during its retry");
    }

    let ReviewFixture { mut finish, starts, prompt, dispatch, cas_dir, _dir, _socket_home, _env } =
        review_fixture("cas-5f88-close");
    let socket = crate::ui::factory::gui_socket_path("provision-test");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let exact = format!("{}::verifier_launch_survives_its_requester_exiting_cas_5f88",
        module_path!().split_once("::").unwrap().1);
    let mut requester = ChildProcess(crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &exact, "--nocapture", "--test-threads=1"])
        .env("CAS_5F88_REQUESTER_ROOT", &cas_dir)
        .spawn().unwrap());

    // Refuse the first actual LaunchVerifier with a retryable protocol code.
    // The second received frame proves that request_with_retry retried; leave
    // its response outstanding and SIGKILL the process that owns that retry.
    for attempt in 1..=2 {
        let mut stream = tokio::time::timeout(Duration::from_secs(60), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(&crate::ui::factory::encode_message(&crate::ui::factory::DaemonMessage::Welcome {
                session_name: "provision-test".into(),
                state: crate::ui::factory::SessionState {
                    focused_pane: None, panes: vec![], epic_id: None, epic_title: None, cols: 80, rows: 24,
                },
                scrollback: None,
                protocol_version: crate::ui::factory::PROTOCOL_VERSION,
                capabilities: crate::ui::factory::local_gui_capabilities(),
                pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            }).unwrap()).await.unwrap();
            let mut header = [0; crate::ui::factory::FRAME_HEADER_SIZE];
            stream.read_exact(&mut header).await.unwrap();
            let size = crate::ui::factory::decode_length(&header);
            assert!(size <= crate::ui::factory::MAX_MESSAGE_SIZE);
            let mut body = vec![0; size];
            stream.read_exact(&mut body).await.unwrap();
            match serde_json::from_slice::<crate::ui::factory::ClientMessage>(&body).unwrap() {
                crate::ui::factory::ClientMessage::LaunchVerifier { dispatch_id } => assert_eq!(dispatch_id, dispatch.id),
                other => panic!("unexpected request: {other:?}"),
            }
            stream
        }).await.expect("the retry owner must send an actual launch request");
        if attempt == 1 {
            stream.write_all(&crate::ui::factory::encode_message(&crate::ui::factory::DaemonMessage::Error {
                message: "verifier_factory_store_busy: controlled contention".into(),
                client_ref: Some(dispatch.id.clone()),
            }).unwrap()).await.unwrap();
        } else {
            requester.0.kill().unwrap();
            assert_eq!(requester.0.wait().unwrap().signal(), Some(libc::SIGKILL));
            let mut byte = [0];
            assert_eq!(tokio::time::timeout(Duration::from_secs(10), stream.read(&mut byte)).await.unwrap().unwrap(), 0);
        }
    }
    drop(listener);
    assert!(!starts.exists(), "no verifier ran before requester death");
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &dispatch.id).unwrap().state,
        cas_types::VerificationDispatchState::Pending);

    let mut daemon = daemon_on_lanes(&cas_dir);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !starts.exists() && Instant::now() < deadline {
        scheduled_pass(&mut daemon).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(starts.exists(), "scheduled daemon recovery never started a verifier subprocess; dispatch={:?}; events={:?}",
        cas_store::get_verification_dispatch(&cas_dir, &dispatch.id).unwrap(),
        crate::store::open_event_store(&cas_dir).unwrap()
            .list_by_type(cas_types::EventType::VerificationStarted, 10).unwrap());
    // Keep the real provider alive while later normal scheduling passes try
    // to recover the same request. Count actual process starts, not claims.
    for _ in 0..3 {
        scheduled_pass(&mut daemon).await;
    }
    let pids = std::fs::read_to_string(&starts).unwrap();
    assert_eq!(pids.lines().count(), 1, "one verifier subprocess for this dispatch");
    assert_ne!(pids.trim().parse::<u32>().unwrap(), requester.0.id());
    assert!(std::fs::read_to_string(prompt).unwrap().contains(&dispatch.id));
    std::io::Write::write_all(&mut finish.0, b"finish\n").unwrap();
    let verdict = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(verdict) = cas_store::get_verification_for_dispatch(&cas_dir, &dispatch.id).unwrap() {
                break verdict;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("the launched verifier must finish this exact dispatch");
    assert_eq!(verdict.status, cas_types::VerificationStatus::Rejected);
    assert_eq!(verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
    scheduled_pass(&mut daemon).await;
    assert_eq!(std::fs::read_to_string(starts).unwrap(), pids);
}

/// cas-0e5bcabf: at 7:24 AM on Dec 22 the daemon re-executed itself for a new release
/// while a reviewer ran. The reviewer finished two minutes later and nothing
/// read its verdict, because the daemon's pid and start time never changed.
/// The new image waits for a reviewer still running, until its deadline.
#[tokio::test]
async fn review_outliving_its_daemon_image_is_recorded_once_cas_0e5bcabf() {
    use cas_runtime::agent_liveness::{VERIFIER_HARNESS_KEY, verifier_harness, verifier_is_running};
    const SESSION: &str = "provision-test";

    // Re-enter this test binary as the daemon image that launches the review
    // and is then replaced in place, losing the thread that waits on it.
    if let Some(root) = std::env::var_os("CAS_0E5B_DAEMON_ROOT") {
        let root = std::path::PathBuf::from(root);
        let dispatch = cas_store::get_latest_verification_dispatch(&root, "cas-0e5b-restart").unwrap().unwrap();
        mcp().launch_factory_verifier(&root, SESSION, &dispatch.id).unwrap().expect("the review starts");
        let verifier = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id.unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        while !root.join("verifier-starts").exists()
            || !agents.get(&verifier).unwrap().metadata.contains_key(VERIFIER_HARNESS_KEY)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{}", crate::bounded_process::Command::new("sh")
            .args(["-c", ": > \"$0\"; exec sleep 300"]).arg(root.join("restarted")).exec());
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    for past_deadline in [false, true] {
        let mut review = review_fixture("cas-0e5b-restart");
        let (cas_dir, id) = (review.cas_dir.clone(), review.dispatch.id.clone());
        let exact = format!("{}::review_outliving_its_daemon_image_is_recorded_once_cas_0e5bcabf",
            module_path!().split_once("::").unwrap().1);
        let _old_daemon = ChildProcess(crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture", "--test-threads=1"])
            .env("CAS_0E5B_DAEMON_ROOT", &cas_dir)
            .spawn().unwrap());
        until("the daemon image is replaced mid-review", || cas_dir.join("restarted").exists()).await;
        let held = || cas_store::get_verification_dispatch(&cas_dir, &id).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let verifier = || agents.get(held().verifier_agent_id.as_deref().unwrap()).unwrap();
        let recorded = || rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
            .query_row("SELECT COUNT(*) FROM verifications WHERE dispatch_id = ?1", [&id], |row| row.get::<_, i64>(0)).unwrap();

        let mut daemon = daemon_on_lanes(&cas_dir);
        scheduled_pass(&mut daemon).await;
        assert!(verifier_is_running(&verifier()), "the reviewer still runs");
        assert_eq!(recorded(), 0);

        if past_deadline {
            // Past the heartbeat window too, or the sweep extends the deadline.
            let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
            let silent_since = (chrono::Utc::now() - chrono::Duration::minutes(4)).to_rfc3339();
            conn.execute("UPDATE agents SET last_heartbeat = ?2 WHERE id = ?1", [&verifier().id, &silent_since]).unwrap();
            conn.execute("UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
                [&id, &chrono::Utc::now().to_rfc3339()]).unwrap();
            scheduled_pass(&mut daemon).await;
            until("the reviewer is stopped at its deadline", || !verifier_is_running(&verifier())).await;
            assert_eq!(recorded(), 0);
            continue;
        }

        std::io::Write::write_all(&mut review.finish.0, b"finish\n").unwrap();
        until("a finished reviewer is not running", || !verifier_is_running(&verifier())).await;
        let server = verifier();
        assert!(cas_runtime::process_liveness::pid_matches_fingerprint(server.pid.unwrap(), server.pid_starttime.unwrap()),
            "the replaced image keeps the recorded server's pid and start time");

        // Half a verdict is not one: the claim stays for expiry to recover.
        let stdout = verifier_harness(&server).unwrap().output.with_file_name("harness.stdout");
        let verdict = std::fs::read(&stdout).unwrap();
        std::fs::write(&stdout, &verdict[..verdict.len() / 2]).unwrap();
        let sweep = || mcp().record_ended_reviews(&cas_dir, SESSION).unwrap();
        let partial = sweep();
        assert_eq!(partial.len(), 1);
        partial.into_iter().for_each(|submission| submission.join().unwrap());
        assert_eq!((recorded(), held().state), (0, cas_types::VerificationDispatchState::Claimed));

        // The daemon's own sweep and another see the same finished review.
        std::fs::write(&stdout, &verdict).unwrap();
        scheduled_pass(&mut daemon).await;
        sweep().into_iter().for_each(|submission| submission.join().unwrap());
        until("the finished verdict is recorded", || recorded() > 0).await;
        scheduled_pass(&mut daemon).await;
        let verdict = cas_store::get_verification_for_dispatch(&cas_dir, &id).unwrap().unwrap();
        assert_eq!((recorded(), verdict.status, verdict.provenance),
            (1, cas_types::VerificationStatus::Rejected, cas_types::VerificationProvenance::TaskVerifier));
        assert_eq!(std::fs::read_to_string(&review.starts).unwrap().lines().count(), 1, "the review ran once");
    }

    // A server that is still waiting submits its own review: no sweep takes it
    // in the moment between the reviewer's exit and the wait noticing it.
    let mut review = review_fixture("cas-0e5b-healthy");
    let (cas_dir, id) = (review.cas_dir.clone(), review.dispatch.id.clone());
    let wait = mcp().launch_factory_verifier(&cas_dir, SESSION, &id).unwrap().expect("the review starts");
    until("the reviewer starts", || review.starts.exists()).await;
    std::io::Write::write_all(&mut review.finish.0, b"finish\n").unwrap();
    until("the waiting server submits the verdict", || {
        assert!(mcp().record_ended_reviews(&cas_dir, SESSION).unwrap().is_empty(), "a sweep took a waited-on review");
        wait.is_finished()
    }).await;
    let verdict = cas_store::get_verification_for_dispatch(&cas_dir, &id).unwrap().unwrap();
    assert_eq!(verdict.status, cas_types::VerificationStatus::Rejected);
}
