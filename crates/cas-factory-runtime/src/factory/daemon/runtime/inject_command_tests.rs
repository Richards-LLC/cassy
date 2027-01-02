//! Factory loop v2 C4a (cas-786a6, spec §4.3 and §7): an urgent inject is a
//! command on the loop. Its 1.2 s settle is a per-pane state, so no control
//! pass waits for it.
use super::test_mcp_hooks::test_hooks;
use std::time::{Duration, Instant};

use crate::store::{open_agent_store, open_prompt_queue_store};
use crate::factory::daemon::FactoryDaemon;

const WORKER: &str = "worker-a";
const SESSION: &str = "provision-test";

/// Control the physical writer, without replacing mux receipts or daemon state.
struct InjectWritePort {
    release: std::sync::mpsc::Sender<()>,
    started: std::sync::mpsc::Receiver<()>,
    writes: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    input: cas_pty::PtyInput,
}

impl InjectWritePort {
    async fn pane() -> (cas_mux::Pane, Self) {
        struct Writer {
            release: std::sync::mpsc::Receiver<()>,
            started: Option<std::sync::mpsc::Sender<()>>,
            writes: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        }
        impl std::io::Write for Writer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.writes.lock().unwrap().push(bytes.to_vec());
                if let Some(started) = self.started.take() {
                    let _ = started.send(());
                    self.release
                        .recv()
                        .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let pty = cas_mux::Pty::spawn(
            WORKER,
            cas_mux::PtyConfig {
                command: "sh".into(),
                args: vec!["-c".into(), "exec cat".into()],
                cwd: Some(std::env::temp_dir()),
                env: vec![],
                env_remove: vec![],
                rows: 24,
                cols: 80,
            },
        )
        .unwrap();
        let input = pty.input();
        let (release, released) = std::sync::mpsc::channel();
        let (start, started) = std::sync::mpsc::channel();
        let writes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        *pty.writer_handle().lock().await = Box::new(Writer {
            release: released,
            started: Some(start),
            writes: writes.clone(),
        });
        let mut pane = cas_mux::Pane::with_pty(
            WORKER,
            cas_mux::PaneKind::Worker,
            pty,
            24,
            80,
            cas_mux::SupervisorCli::Claude,
        )
        .unwrap();
        pane.backdate_spawn_for_test(Duration::from_secs(6));
        (
            pane,
            Self {
                release,
                started,
                writes,
                input,
            },
        )
    }
}

/// Exercise the real completion handler, claims, tally and authenticated outbox.
/// Clock/write/persistence ports control ordering; no timeout is simulated as a receipt.
#[tokio::test(start_paused = true)]
pub async fn cas_bdbc_blocked_write_escalates_once_without_retyping() {
    use super::inject_commands::{BroadcastTally, UrgentInject};
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[(
        "CAS_FACTORY_SESSION",
        Some(SESSION),
    )]);
    for case in ["slow", "stuck", "respawn"] {
        let (_root, cas_dir) = project_with_worker();
        let mut supervisor = cas_types::Agent::new_with_role(
            "supervisor-id".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some(SESSION.into());
        supervisor.status = cas_types::AgentStatus::Active;
        open_agent_store(&cas_dir)
            .unwrap()
            .register(&supervisor)
            .unwrap();
        let mut daemon = super::provisioning_tests::daemon(&cas_dir);
        let (pane, port) = InjectWritePort::pane().await;
        daemon.app.adopt_worker_pane_for_test(pane);
        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let row = queue
            .enqueue_with_session("supervisor", "all_workers", case, SESSION)
            .unwrap();
        let queued = queue.queued_prompt(row).unwrap().unwrap();
        let claim_token = queue
            .claim_recipient_transport_token(row, WORKER)
            .unwrap()
            .unwrap();
        let t0 = Instant::now();
        let cas_mux::InjectStart::Started(ticket) =
            daemon.app.mux.begin_inject_at(WORKER, case, t0).unwrap()
        else {
            panic!("clean pane starts write")
        };
        daemon.urgent_injects.owners.insert(
            ticket,
            UrgentInject::BroadcastMember {
                row,
                worker: WORKER.into(),
                claim_token,
            },
        );
        let mut tally = BroadcastTally::new(queued, 1);
        tally.pending = 1;
        daemon.urgent_injects.broadcasts.insert(row, tally);
        port.started.recv_timeout(Duration::from_secs(5)).unwrap();
        // Let the real submit task enqueue its CR using virtual time. The
        // native writer stays blocked until this test explicitly releases it.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        let (drained, drain) = std::sync::mpsc::channel();
        port.input
            .write_then(
                b"",
                Box::new(move |result| {
                    let _ = drained.send(result);
                }),
            )
            .unwrap();
        let mut notices = Vec::new();
        daemon
            .advance_urgent_injects_with_ports(t0 + Duration::from_secs(9), |write| {
                notices.push(write)
            })
            .await;
        assert!(
            notices.is_empty(),
            "{case}: a normal slow write has not crossed the bound"
        );
        assert!(
            daemon.app.mux.pane_inject_busy(WORKER),
            "{case}: pending writer remains busy"
        );
        assert_eq!(
            queue.recipient_receipt(row, WORKER).unwrap(),
            Some(cas_store::SurfacingSource::TransportClaimed),
            "{case}: pending writer retains its claim"
        );
        assert!(
            !queue.recipient_handed_off(row, WORKER).unwrap(),
            "{case}: pending writer has no physical handoff"
        );

        if case != "slow" {
            for elapsed in [10, 11, 60] {
                daemon
                    .advance_urgent_injects_with_ports(t0 + Duration::from_secs(elapsed), |write| {
                        notices.push(write)
                    })
                    .await;
            }
            for write in &notices {
                write().unwrap();
                write().unwrap();
            }
            let events = crate::store::open_supervisor_queue_store(&cas_dir)
                .unwrap()
                .list_pending("supervisor-id")
                .unwrap();
            assert_eq!(
                events.len(),
                1,
                "a persistently blocked physical write must raise exactly one escalation across repeated ticks ({case})"
            );
            let relays = queue.peek_all(100).unwrap();
            let relay = relays
                .iter()
                .find(|row| row.target == "supervisor")
                .expect("durable supervisor relay");
            assert!(
                matches!(relay.origin.as_ref(), Some(cas_store::QueueOrigin::Daemon)),
                "{case}: relay has authenticated daemon authority"
            );
            assert!(
                crate::prompt_revalidation::parse_blocker_envelope(&relay.prompt).is_some(),
                "{case}: relay carries a blocker envelope"
            );
            assert!(
                relay.prompt.contains(WORKER)
                    && relay.prompt.contains("partial")
                    && relay.prompt.contains("resend"),
                "{case}: the blocker must identify the pane and explain safe recovery: {}",
                relay.prompt
            );
            assert_eq!(
                notices.len(),
                1,
                "{case}: enqueue the escalation once, not once per tick"
            );
            assert!(
                daemon.app.mux.pane_inject_busy(WORKER),
                "{case}: stalled writer remains busy"
            );
            assert!(
                daemon.urgent_injects.holds_row(row),
                "{case}: stalled writer retains its owner"
            );
            assert_eq!(
                queue.recipient_receipt(row, WORKER).unwrap(),
                Some(cas_store::SurfacingSource::TransportClaimed),
                "{case}: deadline retains the claim"
            );
            assert!(
                !queue.recipient_handed_off(row, WORKER).unwrap(),
                "{case}: deadline never invents a handoff"
            );
            assert!(
                queue
                    .message_delivery_report(row)
                    .unwrap()
                    .unwrap()
                    .delivered_at
                    .is_none(),
                "{case}: no false Delivered"
            );
            assert_eq!(
                port.writes.lock().unwrap().len(),
                1,
                "{case}: a deadline must never resend payload bytes"
            );
        }
        let replacement = if case == "respawn" {
            drop(daemon.app.mux.remove_pane(WORKER).unwrap());
            let (pane, replacement) = InjectWritePort::pane().await;
            daemon.app.adopt_worker_pane_for_test(pane);
            Some(replacement)
        } else {
            None
        };
        port.release.send(()).unwrap();
        drain.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        daemon
            .advance_urgent_injects_with_ports(
                t0 + Duration::from_secs(if case == "slow" { 9 } else { 61 }),
                |write| notices.push(write),
            )
            .await;
        assert!(
            !daemon.app.mux.pane_inject_busy(WORKER),
            "{case}: terminal receipt or incarnation loss releases busy"
        );
        assert!(
            !daemon.urgent_injects.holds_row(row),
            "{case}: terminal receipt or incarnation loss releases ownership"
        );
        assert!(
            daemon
                .queue_jobs
                .drain_for_shutdown(&cas_dir, Duration::from_secs(5)),
            "{case}: terminal stamps finish"
        );
        let report = queue.message_delivery_report(row).unwrap().unwrap();
        if let Some(replacement) = replacement {
            assert!(
                replacement.writes.lock().unwrap().is_empty(),
                "{case}: old ticket must never write to the new incarnation"
            );
            assert_eq!(
                report.broadcast_failed,
                Some(1),
                "{case}: incarnation loss settles failed tally"
            );
            assert!(
                queue.recipient_receipt(row, WORKER).unwrap().is_none(),
                "{case}: old incarnation releases only its claim"
            );
        } else {
            assert_eq!(
                report.broadcast_succeeded,
                Some(1),
                "{case}: receipt completion settles the tally"
            );
            // The store preserves source=transport_claimed and stamps delivered_at.
            assert!(
                queue.recipient_handed_off(row, WORKER).unwrap(),
                "{case}: real completion records a physical handoff"
            );
        }
        assert_eq!(
            notices.len(),
            usize::from(case != "slow"),
            "{case}: slow success must produce zero escalations"
        );
        assert_eq!(
            &*port.writes.lock().unwrap(),
            &[
                format!("\x1b[200~{case}\x1b[201~").into_bytes(),
                b"\r".to_vec(),
            ],
            "{case}: exactly one payload and submit, including after recovery"
        );
    }
}

/// A raw, non-echoing Claude stand-in running `cat`, past its injection grace period
/// (backdated, not slept: review L4).
pub(super) async fn ready_claude_worker(daemon: &mut FactoryDaemon) {
    ready_claude_worker_named(daemon, WORKER).await;
}

pub(super) async fn ready_claude_worker_named(daemon: &mut FactoryDaemon, name: &str) {
    ready_claude_worker_running(daemon, name, "stty raw -echo; printf ready; exec cat").await;
}

/// A ready Claude worker pane running `script` (it must print something).
pub(super) async fn ready_claude_worker_running(daemon: &mut FactoryDaemon, name: &str, script: &str) {
    let pty = cas_mux::Pty::spawn(
        name,
        cas_mux::PtyConfig {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: Some(std::env::temp_dir()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        },
    )
    .unwrap();
    let mut pane = cas_mux::Pane::with_pty(
        name,
        cas_mux::PaneKind::Worker,
        pty,
        24,
        80,
        cas_mux::SupervisorCli::Claude,
    )
    .unwrap();
    pane.backdate_spawn_for_test(Duration::from_secs(6));
    #[allow(deprecated)]
    daemon.app.mux.set_worker_cli(cas_mux::SupervisorCli::Claude);
    daemon.app.adopt_worker_pane_for_test(pane);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !daemon.app.mux.pane_ready_for_injection(name) && Instant::now() < deadline {
        drain(daemon);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(daemon.app.mux.pane_ready_for_injection(name));
}

/// What the loop's PTY exchange does each pass: drain pane output.
pub(super) fn drain(daemon: &mut FactoryDaemon) -> String {
    let mut seen = String::new();
    for pane in daemon.app.mux.panes_mut() {
        let (bytes, _) = pane.drain_output();
        seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    seen
}

pub(super) fn project_with_worker() -> (tempfile::TempDir, std::path::PathBuf) {
    project_with_workers(&[WORKER])
}

pub(super) fn project_with_workers(names: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
    for name in names {
        let mut worker = cas_types::Agent::new_with_role(
            format!("{name}-id"),
            (*name).into(),
            cas_types::AgentRole::Worker,
        );
        worker.factory_session = Some(SESSION.into());
        open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
    }
    (root, cas_dir)
}

pub(super) fn enqueue_urgent(cas_dir: &std::path::Path, text: &str) -> i64 {
    enqueue_urgent_to(cas_dir, WORKER, text)
}

pub(super) fn enqueue_urgent_to(cas_dir: &std::path::Path, target: &str, text: &str) -> i64 {
    open_prompt_queue_store(cas_dir)
        .unwrap()
        .enqueue_urgent_with_outcome(
            "supervisor",
            target,
            text,
            Some(SESSION),
            Some(text),
            Some(cas_store::NotificationPriority::High),
            true,
            None,
        )
        .unwrap()
        .id()
}

/// spec §7 `flv2_inject_is_a_command`: an urgent inject with a 1.2 s settle
/// is a command, not a wait. The control pass that starts it returns while its
/// settle is still pending, and the redirect still reaches the pane after the
/// settle.
///
/// cas-a8dc: the passes run on the daemon's job lanes, as `run` drives them.
/// cas-ae6ae: the property is observed from the mux, not timed. A 100 ms
/// wall-clock budget measured the shared runner (260 ms on CI) instead.
#[tokio::test]
pub async fn flv2_inject_is_a_command() {
    let (_root, cas_dir) = project_with_worker();
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with_private_writer(
        cas_dir.clone(),
        daemon.app.project_scope(),
    );
    // Opened once before the loop runs, as `run` does.
    daemon.queue_jobs.store(&cas_dir).unwrap();
    ready_claude_worker(&mut daemon).await;
    assert_eq!(daemon.urgent_settle_duration(WORKER), Duration::from_millis(1200));
    let id = enqueue_urgent(&cas_dir, "urgent redirect C4A-MARKER");

    let started = Instant::now();
    let mut returned_while_settling = false;
    let mut echoed = String::new();
    while started.elapsed() < Duration::from_secs(6) {
        let settling_before = daemon.app.mux.inject_pending(WORKER);
        daemon.process_prompt_queue().await.unwrap();
        echoed.push_str(&drain(&mut daemon));
        // The pass that starts the urgent inject hands its settle to the mux
        // and returns: the inject is pending and its payload is not typed yet.
        if !settling_before && !returned_while_settling && daemon.app.mux.inject_pending(WORKER) {
            assert!(!echoed.contains("C4A-MARKER"), "the starting pass waited out the settle: {echoed:?}");
            returned_while_settling = true;
        }
        // The payload's write receipt, and so the row's bookkeeping, may
        // land a pass after its echo.
        if echoed.contains("C4A-MARKER") && !daemon.app.mux.has_pending_injects() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        returned_while_settling,
        "a control pass returned while the urgent inject's settle was still pending"
    );
    assert!(echoed.contains("C4A-MARKER"), "the redirect reached the pane: {echoed:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "the payload still waits out the settle"
    );
    assert!(
        daemon.queue_jobs.drain_for_shutdown(&cas_dir, Duration::from_secs(5)),
        "every stamp landed"
    );
    // The outcome came back as an event on a later pass and was recorded as
    // before C4a: the wake fired, and the row waits for (or already has)
    // evidence the pane took the turn rather than being consumed on the
    // keystrokes alone.
    let report = open_prompt_queue_store(&cas_dir)
        .unwrap()
        .message_delivery_report(id)
        .unwrap()
        .unwrap();
    assert_eq!(report.wake_attempt, cas_store::WakeAttempt::Fired, "{report:?}");
    assert!(
        daemon.urgent_wake_probes.contains_key(&id)
            || open_prompt_queue_store(&cas_dir)
                .unwrap()
                .queued_prompt(id)
                .unwrap()
                .unwrap()
                .processed_at
                .is_some(),
        "the urgent row is held for its wake probe or consumed on an observed wake"
    );
}

/// cas-786a6 (H3 from cas-4272): on the daemon's job lanes the fresh claim is
/// a two-phase `ClaimForInject` (the claim job first, the inject on a later
/// pass), the row's decision reads come with its `QueueSelect` snapshot, and
/// no pass from selection to inject outcome makes a blocking call on the
/// control lane.
#[tokio::test]
pub async fn flv2_inject_path_claims_in_two_phases_with_no_lane_violation() {
    use cas_store::lane_guard::{self, Lane};

    let (_root, cas_dir) = project_with_worker();
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with_private_writer(
        cas_dir.clone(),
        daemon.app.project_scope(),
    );
    // Opened once before the loop becomes a lane, as `run` does.
    daemon.queue_jobs.store(&cas_dir).unwrap();
    ready_claude_worker(&mut daemon).await;
    let id = enqueue_urgent(&cas_dir, "urgent redirect C4A-LANES");

    let progress = super::loop_watchdog::LoopProgress::new();
    let lane = super::loop_watchdog::enforced_daemon_step(
        &progress,
        super::loop_watchdog::LoopPhase::PromptQueue,
    );
    assert_eq!(lane_guard::current_lane(), Some(Lane::Control));
    assert_eq!(lane_guard::current_mode(), Some(lane_guard::GuardMode::Enforce));
    let before = lane_guard::thread_violations();
    let started = Instant::now();
    let mut pass = 0usize;
    let mut claim_pass = None;
    let mut inject_pass = None;
    let mut slowest = Duration::ZERO;
    let mut echoed = String::new();
    while started.elapsed() < Duration::from_secs(8) {
        pass += 1;
        let at = Instant::now();
        // The pass as `run` drives it inside the enforced scope.
        daemon.app.mux.flush_deferred_injections().await;
        daemon.advance_urgent_injects().await;
        daemon.process_prompt_queue().await.unwrap();
        slowest = slowest.max(at.elapsed());
        if claim_pass.is_none() && daemon.queue_jobs.has_claim(id, WORKER) {
            claim_pass = Some(pass);
            assert!(
                !daemon.app.mux.inject_pending(WORKER),
                "the pass that submits the claim does not inject"
            );
        }
        if inject_pass.is_none() && daemon.app.mux.inject_pending(WORKER) {
            inject_pass = Some(pass);
        }
        echoed.push_str(&drain(&mut daemon));
        if echoed.contains("C4A-LANES") && !daemon.app.mux.has_pending_injects() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let violations = lane_guard::thread_violations() - before;
    let last = lane_guard::last_thread_violation();
    drop(lane);

    assert!(echoed.contains("C4A-LANES"), "the redirect reached the pane: {echoed:?}");
    let (claim_pass, inject_pass) = (claim_pass.expect("a claim job ran"), inject_pass.expect("the inject began"));
    assert!(
        inject_pass > claim_pass,
        "the inject (pass {inject_pass}) follows the claim job (pass {claim_pass}) on a later pass"
    );
    assert_eq!(violations, 0, "blocking calls on the control lane; last: {last:?}");
    assert!(slowest < Duration::from_millis(100), "slowest pass {slowest:?}");
    assert!(
        daemon.queue_jobs.drain_for_shutdown(&cas_dir, Duration::from_secs(5)),
        "every stamp landed"
    );
    let report = open_prompt_queue_store(&cas_dir)
        .unwrap()
        .message_delivery_report(id)
        .unwrap()
        .unwrap();
    assert_eq!(report.wake_attempt, cas_store::WakeAttempt::Fired, "{report:?}");
}

/// Run passes, draining pane output, until `done` holds over the output or
/// `limit` passes.
async fn passes_until(
    daemon: &mut FactoryDaemon,
    limit: Duration,
    mut done: impl FnMut(&str) -> bool,
) -> String {
    let started = Instant::now();
    let mut echoed = String::new();
    while started.elapsed() < limit {
        daemon.process_prompt_queue().await.unwrap();
        echoed.push_str(&drain(daemon));
        if done(&echoed) && !daemon.app.mux.has_pending_injects() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    echoed
}

#[tokio::test]
pub async fn a_context_reset_the_daemon_took_refuses_withdrawal_and_is_typed() {
    let (_root, cas_dir) = project_with_worker();
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    ready_claude_worker(&mut daemon).await;
    let id = enqueue_urgent(&cas_dir, crate::factory_context_reset::CONTEXT_RESET_CONTROL);
    let queue = open_prompt_queue_store(&cas_dir).unwrap();

    let started = Instant::now();
    let mut echoed = String::new();
    while !daemon.app.mux.inject_pending(WORKER) && started.elapsed() < Duration::from_secs(6) {
        daemon.process_prompt_queue().await.unwrap();
        echoed.push_str(&drain(&mut daemon));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(daemon.app.mux.inject_pending(WORKER), "the reset's turn break began");
    assert!(!echoed.contains("/clear"), "the command waits out the settle: {echoed:?}");
    assert!(!queue.withdraw_unclaimed(id, "not confirmed").unwrap());

    echoed.push_str(&passes_until(&mut daemon, Duration::from_secs(6), |echoed| {
        echoed.contains("/clear")
    }).await);
    assert!(echoed.contains("/clear"), "the claimed reset was typed: {echoed:?}");
    assert!(daemon.queue_jobs.drain_for_shutdown(&cas_dir, Duration::from_secs(5)));
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Delivered, "{report:?}");
}

/// cas-786a6 review L4: an urgent all-workers broadcast is a command per
/// member; both members get the redirect after the settle and the outcome
/// counts both.
#[tokio::test]
pub async fn urgent_broadcast_members_settle_as_commands_and_count_once() {
    let (root, cas_dir) = project_with_workers(&[WORKER, "worker-b"]);
    // A broadcast is delivered per member; without Agent Teams the daemon
    // gates `all_workers` like a pane (pre-existing), so run with a team tree.
    let claude_config = root.path().join("claude-config");
    std::fs::create_dir_all(claude_config.join("teams").join(SESSION).join("inboxes")).unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[(
        "CLAUDE_CONFIG_DIR",
        claude_config.to_str(),
    )]);
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    daemon.teams = Some(super::teams::TeamsManager::new(SESSION));
    ready_claude_worker(&mut daemon).await;
    ready_claude_worker_named(&mut daemon, "worker-b").await;
    let id = enqueue_urgent_to(&cas_dir, "all_workers", "everyone C4A-BCAST");

    let echoed = passes_until(&mut daemon, Duration::from_secs(6), |echoed| {
        echoed.matches("C4A-BCAST").count() >= 2
    })
    .await;
    assert_eq!(echoed.matches("C4A-BCAST").count(), 2, "both members typed: {echoed:?}");
    // The outcome is stamped once the last member reports.
    for _ in 0..20 {
        daemon.process_prompt_queue().await.unwrap();
    }
    let report = open_prompt_queue_store(&cas_dir)
        .unwrap()
        .message_delivery_report(id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (report.broadcast_attempted, report.broadcast_succeeded, report.broadcast_failed),
        (Some(2), Some(2), Some(0)),
        "the broadcast outcome counts both members once: {report:?}"
    );
    assert!(!daemon.urgent_injects.broadcasts.contains_key(&id));
}

/// cas-786a6 review M2/L4: a daemon that died between the claim and the
/// inject leaves a bare claim. The next daemon releases it at start and
/// delivers the row.
#[tokio::test]
pub async fn a_restart_between_claim_and_inject_releases_the_claim() {
    let (_root, cas_dir) = project_with_worker();
    let id = enqueue_urgent(&cas_dir, "claimed then crashed C4A-RESTART");
    {
        let mut first = super::provisioning_tests::daemon(&cas_dir);
        assert!(matches!(
            first.queue_jobs.claim_for_inject(&cas_dir, SESSION, id, WORKER, WORKER),
            super::prompt_queue_jobs::ClaimStep::Claimed(_)
        ));
        // The daemon dies here: no inject, no stamp.
    }
    let _ = std::fs::remove_file(cas_dir.join("test.sock"));
    let _ = std::fs::remove_file(cas_dir.join("gui.sock"));
    let mut second = super::provisioning_tests::daemon(&cas_dir);
    second.release_orphaned_claims_at_start();
    ready_claude_worker(&mut second).await;
    let echoed = passes_until(&mut second, Duration::from_secs(6), |echoed| {
        echoed.contains("C4A-RESTART")
    })
    .await;
    assert!(echoed.contains("C4A-RESTART"), "the row is delivered after the restart: {echoed:?}");
}

/// cas-786a6 review M4: an operator urgent inject that arrives while another
/// settles on the same pane waits for it, and both are typed in order.
#[tokio::test]
pub async fn an_operator_urgent_inject_queues_behind_a_settling_one() {
    let (_root, cas_dir) = project_with_worker();
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    ready_claude_worker(&mut daemon).await;
    let settle = Duration::from_millis(100);
    daemon.begin_operator_urgent_inject(WORKER, "first C4A-OP1", settle).await;
    daemon.begin_operator_urgent_inject(WORKER, "second C4A-OP2", settle).await;
    assert_eq!(daemon.urgent_injects.operator_backlog.len(), 1, "the second waits");

    let started = Instant::now();
    let mut echoed = String::new();
    while started.elapsed() < Duration::from_secs(5) && !echoed.contains("C4A-OP2") {
        daemon.advance_urgent_injects().await;
        echoed.push_str(&drain(&mut daemon));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (first, second) = (echoed.find("C4A-OP1"), echoed.find("C4A-OP2"));
    assert!(first.is_some() && second.is_some(), "both typed: {echoed:?}");
    assert!(first < second, "in order");
}

/// Each pass, as `passes_until`, but keeps every pane's output apart.
async fn passes_per_pane(
    daemon: &mut FactoryDaemon,
    limit: Duration,
    mut done: impl FnMut(&std::collections::HashMap<String, String>) -> bool,
) -> std::collections::HashMap<String, String> {
    let started = Instant::now();
    let mut echoed = std::collections::HashMap::<String, String>::new();
    while started.elapsed() < limit {
        daemon.process_prompt_queue().await.unwrap();
        for pane in daemon.app.mux.panes_mut() {
            let (bytes, _) = pane.drain_output();
            echoed.entry(pane.id().to_string()).or_default().push_str(&String::from_utf8_lossy(&bytes));
        }
        if done(&echoed) && !daemon.app.mux.has_pending_injects() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    echoed
}

/// Replay a direct urgent row and a mixed all-workers broadcast at the ACP host's
/// input boundary. Raw mode makes Ctrl+C observable as the exact cancel byte.
#[tokio::test]
pub async fn urgent_acp_queue_steers_per_recipient_and_preserves_drafts() {
    use cas_mux::{Pane, PaneKind, Pty, PtyConfig, SupervisorCli, UserInputKind, WorkerSpec};
    const OTHER: &str = "worker-b";
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let config = env.home().join(".claude");
    std::fs::create_dir_all(config.join("teams").join(SESSION).join("inboxes")).unwrap();
    env.set("CLAUDE_CONFIG_DIR", &config);

    for target in [WORKER, "all_workers"] {
        let (_root, cas_dir) = project_with_workers(&[WORKER, OTHER]);
        let mut daemon = super::provisioning_tests::daemon(&cas_dir);
        daemon.teams = Some(super::teams::TeamsManager::new(SESSION));
        for (name, cli) in [(WORKER, SupervisorCli::Agy), (OTHER, SupervisorCli::OpenCode)] {
            let pty = Pty::spawn(name, PtyConfig {
                command: "sh".into(),
                args: vec!["-c".into(), "stty raw -echo; printf 'ready Cassy-Worker'; exec cat".into()],
                ..Default::default()
            }).unwrap();
            let pane = Pane::with_pty(name, PaneKind::Worker, pty, 24, 80, cli).unwrap()
                .with_transport(&cas_mux::transport::AcpTransport);
            daemon.app.mux.set_worker_spec(name, WorkerSpec { cli, ..Default::default() });
            daemon.app.adopt_worker_pane_for_test(pane);
            super::provisioning_tests::await_ready_fixture_pane(&mut daemon, name).await;
        }
        let urgent_id = enqueue_urgent_to(&cas_dir, target, "ACP-URGENT");
        let output = passes_per_pane(&mut daemon, Duration::from_secs(8), |echoed| {
            echoed.get(WORKER).is_some_and(|text| text.contains("ACP-URGENT"))
                && (target == WORKER || echoed.get(OTHER).is_some_and(|text| text.contains("ACP-URGENT")))
        }).await;
        let steered = &output[WORKER];
        assert!(steered.contains("ACP-URGENT") && !steered.contains('\x03'), "{target}: {output:?}");
        if target == "all_workers" {
            let interrupted = &output[OTHER];
            assert!(interrupted.find('\x03').zip(interrupted.find("ACP-URGENT"))
                .is_some_and(|(cancel, prompt)| cancel < prompt), "{output:?}");
        } else {
            let queue = open_prompt_queue_store(&cas_dir).unwrap();
            let report = queue.message_delivery_report(urgent_id).unwrap().unwrap();
            assert_eq!(report.wake_attempt_detail.as_deref(), Some("urgent steer"));
            let pane = daemon.app.mux.get(WORKER).unwrap();
            pane.deliver_user_input(b"draft", UserInputKind::KeyStream).await.unwrap();
            let id = enqueue_urgent_to(&cas_dir, target, "ACP-DRAFT");
            let held = passes_until(&mut daemon, Duration::from_secs(5), |_| {
                queue.message_delivery_report(id).unwrap().is_some_and(|report|
                    report.holding_detail.as_deref() == Some(super::queue_and_events::COMPOSER_HOLD_DETAIL))
            }).await;
            assert_eq!(queue.message_delivery_report(id).unwrap().unwrap().holding_detail.as_deref(),
                Some(super::queue_and_events::COMPOSER_HOLD_DETAIL));
            assert!(!held.contains("ACP-DRAFT") && !held.contains('\x03'), "{held:?}");
        }
    }
}

/// cas-73f7: replay #4226952. An urgent Esc into zealous-condor-27's in-flight
/// `task show` read to Claude as the operator rejecting the call. While the
/// transcript shows a call in flight the urgent row is held, nothing typed;
/// past the hold it interrupts and says Cassy did it, not the operator.
/// cas-922d / cas-99b5: the same for the busy member of an urgent all-workers
/// broadcast, while an idle member gets it at once and only once.
#[tokio::test]
pub async fn urgent_row_holds_for_an_in_flight_tool_call_then_names_cassy_cas_73f7() {
    const IDLE: &str = "worker-b";
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // A broadcast needs an Agent Teams tree (see the broadcast test above).
    let claude_config = env.home().join(".claude");
    std::fs::create_dir_all(claude_config.join("teams").join(SESSION).join("inboxes")).unwrap();
    env.set("CLAUDE_CONFIG_DIR", &claude_config);
    for target in [WORKER, "all_workers"] {
        let broadcast = target == "all_workers";
        let (root, cas_dir) = if broadcast { project_with_workers(&[WORKER, IDLE]) } else { project_with_worker() };
        super::queue_and_events::reminder_dispatch_tests::write_agent_transcript(root.path(), &cas_dir,
            &format!("{WORKER}-id"), &[
            r#"{"type":"assistant","timestamp":"2026-11-05T14:37:56Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_73f7","name":"mcp__cas__task","input":{"action":"show"}}],"stop_reason":"tool_use"}}"#.to_string(),
        ]);
        let id = enqueue_urgent_to(&cas_dir, target, "start the task C4A-HOLD");
        let mut daemon = super::provisioning_tests::daemon(&cas_dir);
        daemon.teams = Some(super::teams::TeamsManager::new(SESSION));
        ready_claude_worker(&mut daemon).await;
        if broadcast {
            ready_claude_worker_named(&mut daemon, IDLE).await;
        }
        let typed = |echoed: &std::collections::HashMap<String, String>, pane: &str| {
            echoed.get(pane).map_or(0, |text| text.matches("C4A-HOLD").count())
        };
        let held = passes_per_pane(&mut daemon, Duration::from_secs(3), |echoed| {
            !broadcast || typed(echoed, IDLE) == 1
        }).await;
        let busy = held.get(WORKER).cloned().unwrap_or_default();
        assert!(!busy.contains('\x1b') && !busy.contains("C4A-HOLD"), "{target}: no Esc into the call: {busy:?}");
        if broadcast {
            assert_eq!(typed(&held, IDLE), 1, "the idle member gets it at once: {held:?}");
        }
        let row = open_prompt_queue_store(&cas_dir).unwrap().queued_prompt(id).unwrap().unwrap();
        assert!(row.processed_at.is_none(), "{target}: held for the busy member's call: {row:?}");
        rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
            .execute("UPDATE prompt_queue SET created_at=?, next_attempt_at=NULL WHERE id=?",
                rusqlite::params![(chrono::Utc::now() - chrono::Duration::seconds(61)).to_rfc3339(), id])
            .unwrap();
        let late = passes_per_pane(&mut daemon, Duration::from_secs(6), |echoed| typed(echoed, WORKER) == 1).await;
        let busy = late.get(WORKER).cloned().unwrap_or_default();
        assert!(busy.contains('\x1b') && busy.contains("this was not the operator"), "{target}: {busy:?}");
        assert_eq!(typed(&late, IDLE), 0, "{target}: the idle member is not retyped: {late:?}");
    }
}

/// cas-786a6 review M2 / round 2 L2: an urgent row typed by a daemon that
/// died before the pane's reaction was observed holds a bare claim. The next
/// daemon releases it and interrupts again: at-least-once delivery (spec §4.5
/// rule 5), documented in delivery.md.
#[tokio::test]
pub async fn a_restart_after_an_urgent_inject_reinterrupts_once() {
    // A pane that never reacts: no echo, so the wake probe stays open and
    // the row stays pending under its bare claim.
    const SILENT: &str = "stty -echo; printf ready; exec sleep 60";
    let (_root, cas_dir) = project_with_worker();
    let id = enqueue_urgent(&cas_dir, "urgent before crash C4A-AGAIN");
    {
        let mut first = super::provisioning_tests::daemon(&cas_dir);
        ready_claude_worker_running(&mut first, WORKER, SILENT).await;
        let started = Instant::now();
        while !first.urgent_wake_probes.contains_key(&id) && started.elapsed() < Duration::from_secs(6) {
            first.process_prompt_queue().await.unwrap();
            drain(&mut first);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(first.urgent_wake_probes.contains_key(&id), "the first daemon interrupted");
        // The daemon dies here: its in-memory probe and cadence are lost.
    }
    let row = open_prompt_queue_store(&cas_dir).unwrap().queued_prompt(id).unwrap().unwrap();
    assert!(row.processed_at.is_none(), "the row waits for its wake probe");
    let _ = std::fs::remove_file(cas_dir.join("test.sock"));
    let _ = std::fs::remove_file(cas_dir.join("gui.sock"));
    let mut second = super::provisioning_tests::daemon(&cas_dir);
    second.release_orphaned_claims_at_start();
    ready_claude_worker_running(&mut second, WORKER, SILENT).await;
    let started = Instant::now();
    while !second.urgent_wake_probes.contains_key(&id) && started.elapsed() < Duration::from_secs(6) {
        second.process_prompt_queue().await.unwrap();
        drain(&mut second);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        second.urgent_wake_probes.contains_key(&id),
        "the restarted daemon interrupts once more (at-least-once, spec §4.5 rule 5)"
    );
}

/// cas-786a6 review M2 / round 2 L3: a broadcast member whose row is held by
/// a bare transport claim (never handed off) counts as failed, not
/// succeeded.
#[tokio::test]
pub async fn a_bare_claimed_broadcast_member_counts_as_failed() {
    let (root, cas_dir) = project_with_workers(&[WORKER, "worker-b"]);
    let claude_config = root.path().join("claude-config");
    std::fs::create_dir_all(claude_config.join("teams").join(SESSION).join("inboxes")).unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[(
        "CLAUDE_CONFIG_DIR",
        claude_config.to_str(),
    )]);
    let mut daemon = super::provisioning_tests::daemon(&cas_dir);
    daemon.teams = Some(super::teams::TeamsManager::new(SESSION));
    ready_claude_worker(&mut daemon).await;
    ready_claude_worker_named(&mut daemon, "worker-b").await;
    let id = enqueue_urgent_to(&cas_dir, "all_workers", "everyone C4A-BARE");
    open_prompt_queue_store(&cas_dir)
        .unwrap()
        .claim_recipient_transport_token(id, "worker-b")
        .unwrap()
        .expect("a bare claim nobody handed off");

    let echoed = passes_until(&mut daemon, Duration::from_secs(6), |echoed| {
        echoed.contains("C4A-BARE")
    })
    .await;
    assert_eq!(echoed.matches("C4A-BARE").count(), 1, "only worker-a typed: {echoed:?}");
    for _ in 0..20 {
        daemon.process_prompt_queue().await.unwrap();
    }
    let report = open_prompt_queue_store(&cas_dir)
        .unwrap()
        .message_delivery_report(id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (report.broadcast_attempted, report.broadcast_succeeded, report.broadcast_failed),
        (Some(2), Some(1), Some(1)),
        "the bare claim is a failure, not a delivery: {report:?}"
    );
}
