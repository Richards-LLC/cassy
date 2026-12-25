use super::subdir_test_hooks::subdir_hooks;
use super::spawn_verification::deliver_or_defer_worker_task_brief;
use super::super::store_worker::{self, Persisted};
use super::{
    SupervisorWakeClass, WakeSender,
    append_spawn_audit, append_spawn_audit_line, boot_hook_review_detail, boot_model_error_detail,
    cancel_targeted_in_flight_spawn, deliver_worker_task_brief, describe_pending_spawn,
    enqueue_preassign_failure_lifecycle_relay, enqueue_spawn_cancelled_notice,
    enqueue_spawn_outcome_notice, ensure_worker_preassignment, preassign_failure_reason,
    registration_timeout_detail, shutdown_targets, spawn_predates_shutdown,
    spawn_provisioning_timed_out, spawn_queue_reset_report, stalled_spawn_requests,
    take_next_pending_spawn, take_spawn_cancellation, take_unverified_spawn_on_exit,
    timeout_pane_tail,
};
use crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound;
use crate::factory::daemon::{FactoryDaemon, PendingSpawn, SpawnVerification};
use cas_types::{AgentStatus, Task, TaskStatus};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Trust is a possible diagnosis only with a missing project entry in the
/// launched profile. Existing entries and malformed config never imply it.
#[test]
pub fn registration_timeout_names_the_codex_trust_cause() {
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config.toml");
    let cwd = fixture.path().join("worker");
    let timeout = Duration::from_secs(60);
    let base = registration_timeout_detail(timeout, cas_mux::SupervisorCli::Grok, None, None);
    assert!(super::codex_project_entry_missing(&config, &cwd));
    assert_ne!(registration_timeout_detail(timeout, cas_mux::SupervisorCli::Codex, None, Some((&config, &cwd))), base);
    let key = serde_json::to_string(cwd.to_str().unwrap()).unwrap();
    for (contents, missing) in [
        (String::new(), true),
        (format!("[projects.{key}]\ntrust_level = \"trusted\"\n"), false),
        (format!("projects = {{ {key} = {{ trust_level = \"untrusted\" }} }}\n"), false),
        ("[malformed".into(), false),
    ] {
        std::fs::write(&config, contents).unwrap();
        assert_eq!(super::codex_project_entry_missing(&config, &cwd), missing);
        let detail = registration_timeout_detail(timeout, cas_mux::SupervisorCli::Codex, None, Some((&config, &cwd)));
        assert_eq!(detail == base, !missing);
    }
    for other in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Grok] {
        assert_eq!(registration_timeout_detail(timeout, other, None, None), base);
    }
}

#[test]
pub fn registration_timeout_includes_bounded_pane_tail() {
    let detail = registration_timeout_detail(
        Duration::from_secs(60),
        cas_mux::SupervisorCli::Claude,
        Some("Claude failed to load settings.json"),
        None,
    );

    assert!(detail.contains("failed to load settings.json"), "{detail}");
}

#[test]
pub fn registration_timeout_extracts_a_plain_bounded_pane_tail() {
    let mut pane = super::super::relay::PaneBuffer::default();
    let output = format!("\x1b[31m{}tail from Claude\x1b[0m", "x".repeat(2_100));
    pane.append(output.as_bytes());

    let tail = timeout_pane_tail(Some(&pane)).expect("non-empty pane has a tail");

    assert_eq!(tail.chars().count(), 2_000, "tail must remain bounded");
    assert!(tail.ends_with("tail from Claude"), "tail: {tail}");
    assert!(!tail.contains("\x1b["), "ANSI must be stripped: {tail}");
}

fn deliver_new_task_brief(
    cas_dir: &std::path::Path,
    worker: &str,
    id: &str,
    title: &str,
    cli: cas_mux::SupervisorCli,
) -> i64 {
    let mut task = Task::new(id.into(), title.into());
    task.assignee = Some(worker.into());
    crate::store::open_task_store_cached(cas_dir).unwrap().add(&task).unwrap();
    deliver_worker_task_brief(cas_dir, "factory-session", worker, id, title, cli, None).unwrap()
}

/// GH #589: the registration-time assignment brief must wake the daemon
/// in the same enqueue transaction boundary as an MCP message. A queued
/// row without this signal is only picked up by the fallback timer and,
/// once written to a Teams inbox, may wait for an unrelated turn boundary.
#[tokio::test]
pub async fn spawn_assignment_brief_wakes_daemon_within_transport_budget() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut notifier = cas_factory::DaemonNotifier::bind(&cas_dir).unwrap();

    let message_id = deliver_new_task_brief(
        &cas_dir,
        "worker-1",
        "cas-5890",
        "wake the worker",
        cas_mux::SupervisorCli::Claude,
    );

    tokio::time::timeout(Duration::from_millis(100), notifier.recv())
        .await
        .expect("spawn assignment enqueue must wake the daemon promptly")
        .expect("daemon notification socket must receive the wake datagram");
    let queued = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, message_id);
    assert_eq!(queued[0].target, "worker-1");
}

/// cas-ea9c (GH #1005): the spawn brief points the worker at the issues
/// its task cites, after the assignment header so the header still
/// names the assigned task.
#[test]
pub fn spawn_brief_points_at_cited_issue_attachments_cas_ea9c() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set(crate::github_issue_attach::GH_BIN_ENV, "/nonexistent/gh");
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let artifacts = temp.path().join("artifacts");
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", artifacts.display().to_string()),
    )
    .unwrap();
    let mut task = cas_types::Task::new("cas-cite2".into(), "Fix uploads".into());
    task.assignee = Some("worker-1".into());
    task.description = "See https://github.com/acme/widgets/issues/77.".into();
    crate::store::open_task_store_cached(&cas_dir).unwrap().add(&task).unwrap();

    deliver_worker_task_brief(
        &cas_dir,
        "factory-session",
        "worker-1",
        "cas-cite2",
        "Fix uploads",
        cas_mux::SupervisorCli::Claude,
        None,
    )
    .unwrap();
    let queued = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    let prompt = &queued[0].prompt;
    // pin: Spawn briefs give GitHub issue context a stable heading so workers can find it.
    assert!(prompt.contains("Cited GitHub issues"), "{prompt}");
    // pin: attached issue identities are normalized to canonical owner/repo#number form.
    assert!(prompt.contains("acme/widgets#77"), "{prompt}");
    assert!(
        prompt.contains(
            &crate::github_issue_attach::attachment_dir(
                &crate::config::project_factory_artifacts_root(&cas_dir, &artifacts),
                "cas-cite2"
            )
                .display()
                .to_string()
        ),
        "{prompt}"
    );
    assert_eq!(
        crate::prompt_revalidation::assignment_solicited_task_id(prompt).as_deref(),
        Some("cas-cite2"),
        "the header still names the assigned task"
    );
    // The background fetch ran with this test's `gh`; let it finish
    // before the environment is restored.
    let stated = crate::github_issue_attach::attachment_dir(
        &crate::config::project_factory_artifacts_root(&cas_dir, &artifacts),
        "cas-cite2",
    )
    .join("acme__widgets__77.unavailable.md");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !stated.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(stated.is_file(), "a failed fetch leaves a stated boundary");
}

#[test]
pub fn shutdown_bypasses_an_in_flight_spawn_without_reordering_other_actions() {
    let mut pending = VecDeque::from([
        PendingSpawn::Shell {
            name: "later-shell".into(),
            shell: None,
        },
        PendingSpawn::Shutdown {
            request_id: None,
            count: None,
            names: vec!["booting-worker".into()],
            force: false,
            expected_generation: None,
        },
    ]);

    assert!(matches!(
        take_next_pending_spawn(&mut pending, true),
        Some(PendingSpawn::Shutdown { .. })
    ));
    assert!(matches!(
        pending.front(),
        Some(PendingSpawn::Shell { name, .. }) if name == "later-shell"
    ));
    assert!(take_next_pending_spawn(&mut pending, true).is_none());
    assert!(matches!(
        take_next_pending_spawn(&mut pending, false),
        Some(PendingSpawn::Shell { .. })
    ));

    let live = vec!["live-worker".to_string()];
    assert_eq!(
        shutdown_targets(&live, Some("booting-worker"), Some(0), &[]),
        vec!["live-worker".to_string(), "booting-worker".to_string()],
        "shutdown-all must mark the in-flight worker dead so its late spawn result is discarded"
    );
}

/// cas-421c live repro: once worker N's first generation has completed,
/// shutdown-all must not leave a cancellation token that kills a later
/// independent spawn reusing N.
#[test]
pub fn spawn_shutdown_all_then_same_name_spawn_is_not_cancelled() {
    let worker = "clock-fixer";
    let mut cancelled = HashSet::new();

    // First generation came up normally.
    assert!(!take_spawn_cancellation(&mut cancelled, worker));

    // Shutdown-all after completion has no in-flight generation to cancel.
    cancel_targeted_in_flight_spawn(&mut cancelled, None, &[worker.to_string()], None);

    // A later spawn reusing the same name is allowed to finish and come up.
    assert!(
        !take_spawn_cancellation(&mut cancelled, worker),
        "completed shutdown must not permanently tombstone a reusable worker name"
    );
}

#[test]
pub fn spawn_after_shutdown_all_remains_dequeueable() {
    let mut pending = VecDeque::from([PendingSpawn::Shutdown {
        request_id: Some(407),
        count: Some(0),
        names: vec![],
        force: false,
        expected_generation: None,
    }]);

    assert!(matches!(
        take_next_pending_spawn(&mut pending, false),
        Some(PendingSpawn::Shutdown { count: Some(0), .. })
    ));
    assert!(
        !spawn_predates_shutdown(Some(408), Some(407)),
        "a later queue request must survive shutdown-all"
    );
    assert!(
        spawn_predates_shutdown(Some(406), Some(407)),
        "a generation already queued when shutdown was issued remains cancellable"
    );
    pending.push_back(PendingSpawn::Named {
        request_id: Some(408),
        name: "fresh-worker".into(),
        isolate: true,
        spec: None,
        task_id: None,
    });

    assert!(matches!(
        take_next_pending_spawn(&mut pending, false),
        Some(PendingSpawn::Named {
            request_id: Some(408),
            name,
            ..
        }) if name == "fresh-worker"
    ));
}

/// Preserve cas-7a94: shutdown that lands during worker N's current build
/// cancels exactly that generation, and consuming the token makes it
/// impossible for the cancellation to bleed into a later spawn.
#[test]
pub fn shutdown_during_build_cancels_only_that_spawn_generation() {
    let worker = "booting-worker";
    let task_id = "cas-preassigned";
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new(task_id.to_string(), "preassigned task".to_string());
    task.assignee = Some(worker.to_string());
    store.add(&task).unwrap();

    let mut cancelled = HashSet::new();
    cancel_targeted_in_flight_spawn(&mut cancelled, Some(worker), &[worker.to_string()], None);

    assert!(
        take_spawn_cancellation(&mut cancelled, worker),
        "shutdown must cancel the currently-building spawn"
    );
    release_preassign_if_bound(&cas_dir, task_id, worker);
    let released = store.get(task_id).unwrap();
    assert_eq!(released.status, TaskStatus::Open);
    assert_eq!(
        released.assignee, None,
        "cancelled in-flight spawn must not leave its task pinned"
    );
    assert!(
        !take_spawn_cancellation(&mut cancelled, worker),
        "cancellation must be consumed so a later same-name spawn can proceed"
    );
}

#[test]
pub fn cancelled_spawn_enqueues_supervisor_visible_notice() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    enqueue_spawn_cancelled_notice(
        &cas_dir,
        "keen-crane",
        "factory-session",
        "clock-fixer",
        "The newly-created worktree and branch were removed.",
    )
    .unwrap();

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let prompts = queue.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].source, "director");
    assert_eq!(prompts[0].target, "keen-crane");
    // cas-7a05: the supervisor asked for the shutdown, so the receipt is
    // state: inbox_poll reads it and it never wakes.
    let row = queue.queued_prompt(prompts[0].id).unwrap().unwrap();
    assert_eq!(row.kind.as_deref(), Some("state:supervisor_digest:quiet"));
}

/// GH #60: every audit stage the daemon logs is ALSO persisted on the
/// queue row, so `worker_status` can answer "what became of request N?".
/// Hooked inside `append_spawn_audit` precisely so no call site can report
/// a stage to the log and forget the store — this test pins that coupling.
#[test]
pub fn spawn_audit_persists_queryable_lifecycle_state() {
    use cas_store::SpawnLifecycleState;

    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = queue
        .enqueue_spawn(1, &[], false, None, Some("session-a"), None)
        .unwrap();

    // The daemon's real stage sequence for a healthy anonymous spawn.
    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        None,
        "dequeue",
        "accepted",
        "spawn",
    );
    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        Some("brave-otter-9"),
        "launch",
        "started",
        "Worker PTY process started; awaiting Cassy registration.",
    );

    let rows = queue.recent_spawn_lifecycle("session-a", 10).unwrap();
    let row = rows.iter().find(|r| r.id == request_id).unwrap();
    assert_eq!(row.state, SpawnLifecycleState::Launched);
    assert_eq!(row.worker_name.as_deref(), Some("brave-otter-9"));

    // Registration timeout is the silence GH #60 reported — it must land
    // as FAILED with a reason, not leave the row at `launched` forever.
    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        Some("brave-otter-9"),
        "register",
        "timeout",
        "did not register with Cassy within 120 seconds",
    );

    let rows = queue.recent_spawn_lifecycle("session-a", 10).unwrap();
    let row = rows.iter().find(|r| r.id == request_id).unwrap();
    assert_eq!(row.state, SpawnLifecycleState::Failed);
}

/// A `preassign` failure reports a task-binding problem, not a spawn
/// failure — it must not mark a live, registered worker as FAILED.
#[test]
pub fn preassign_failure_does_not_fail_a_registered_spawn() {
    use cas_store::SpawnLifecycleState;

    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = queue
        .enqueue_spawn(1, &[], false, None, Some("session-a"), Some("cas-1234"))
        .unwrap();

    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        Some("worker-x"),
        "launch",
        "started",
        "",
    );
    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        Some("worker-x"),
        "preassign",
        "failed",
        "task already assigned to another agent",
    );
    append_spawn_audit(
        &cas_dir,
        "session-a",
        Some(request_id),
        Some("worker-x"),
        "register",
        "confirmed",
        "",
    );

    let rows = queue.recent_spawn_lifecycle("session-a", 10).unwrap();
    let row = rows.iter().find(|r| r.id == request_id).unwrap();
    assert_eq!(
        row.state,
        SpawnLifecycleState::Registered,
        "a preassign failure must not mask a worker that really did come up"
    );
}

#[test]
pub fn child_exits_immediately_before_registration_notifies_supervisor() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut verifications = HashMap::from([(
        "short-lived-worker".to_string(),
        SpawnVerification {
            request_id: Some(407),
            launched_at: Instant::now(),
            registered_at: None,
            task_id: None,
            assignment_unsettled: false,
            launched_wall: std::time::SystemTime::now(),
        },
    )]);

    let verification = take_unverified_spawn_on_exit(&mut verifications, "short-lived-worker")
        .expect("an exit before registration must retain request correlation");
    assert_eq!(verification.request_id, Some(407));
    assert!(verifications.is_empty());

    enqueue_spawn_outcome_notice(
        &cas_dir,
        "keen-crane",
        "factory-session",
        verification.request_id,
        "short-lived-worker",
        None,
        "register",
        false,
        "Worker process exited before Cassy agent registration.",
    )
    .unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let prompts = queue.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(
        prompts[0].summary.as_deref(),
        Some("Worker spawn failed at register: short-lived-worker")
    );
    assert!(prompts[0].prompt.contains("request 407"));
    // pin: worker status relies on the registration-failure stage saved in the notice.
    assert!(prompts[0].prompt.contains("stage=register"));
    assert_eq!(prompts[0].priority, cas_store::NotificationPriority::Critical);
    assert_eq!(prompts[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(
        FactoryDaemon::supervisor_wake_class(
            &WakeSender::Daemon, "keen-crane", &prompts[0].source, &prompts[0].prompt,
        ),
        Some(SupervisorWakeClass::Blocker),
    );
}

/// cas-73fa: a supervisor notice that asks nothing of its recipient is not
/// sent. A verified spawn, a clean shutdown with nothing to reassign and an
/// informational spawn base stay in the spawn audit; failures and
/// unpublished, unverified, local-only or diverged bases still reach the
/// supervisor.
#[test]
pub fn notices_that_ask_nothing_are_not_sent_cas_73fa() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let rows = || queue.peek_all(20).unwrap().into_iter().map(|row| row.summary.unwrap_or_default()).collect::<Vec<_>>();
    enqueue_spawn_outcome_notice(&cas_dir, "keen-crane", "factory-session", Some(1), "tender-owl-85",
        None,
        "register", true, "Worker is active in the Cassy agent registry for this factory session.").unwrap();
    super::record_shutdown_outcome(&cas_dir, "factory-session", "keen-crane", Some(2),
        &crate::factory::app::render_and_ops::epic_workers::ShutdownReport {
            stopped: vec![("idle-claude".into(), Vec::new())],
            preserved_deliveries: Vec::new(),
            failed: Vec::new(),
        });
    super::report_spawn_warnings(&cas_dir, "keen-crane", "factory-session", Some(3), "ready-jay-11", &[
        "SPAWN BASE: 'main' — task cas-d8e0's WorkTarget; declared delivery branch wins over ambient trunk and pinned focus.".into(),
        "SPAWN BASE REFRESHED: local 'main' (aaa) is 2 commit(s) behind 'origin/main' (bbb); local branch FAST-FORWARDED to the published tip.".into(),
        "EPIC BRANCH READY: 'epic/x' already published on origin.".into(),
    ]);
    assert!(rows().is_empty(), "nothing here asks the supervisor to act: {:?}", rows());

    enqueue_spawn_outcome_notice(&cas_dir, "keen-crane", "factory-session", Some(4), "happy-shark-29",
        None,
        "provision", false, "worktree add failed").unwrap();
    super::record_shutdown_outcome(&cas_dir, "factory-session", "keen-crane", Some(5),
        &crate::factory::app::render_and_ops::epic_workers::ShutdownReport {
            stopped: vec![("idle-codex".into(), vec!["cas-held1".into()])],
            preserved_deliveries: vec![("idle-codex".into(), vec!["cas-repair".into()])],
            failed: vec![("stuck".into(), "pid alive".into())],
        });
    super::record_shutdown_outcome(&cas_dir, "factory-session", "keen-crane", Some(7),
        &crate::factory::app::render_and_ops::epic_workers::ShutdownReport {
            stopped: vec![("repair-codex".into(), Vec::new())],
            preserved_deliveries: vec![("repair-codex".into(), vec!["cas-repair-only".into()])],
            failed: vec![("stuck-2".into(), "pid alive".into())],
        });
    super::report_spawn_warnings(&cas_dir, "keen-crane", "factory-session", Some(6), "ready-jay-12", &[
        "EPIC BRANCH UNPUBLISHED: 'epic/x' (ccc) could not be published to origin.".into(),
        // Any warning not known to be informational still names a repair.
        "WORKER BASE MISMATCH: resolved base 'epic/x' (ddd) does not contain the task's start commit.".into(),
    ]);
    let sent = rows();
    assert_eq!(sent.len(), 5, "{sent:?}");
    assert!(sent.iter().any(|s| s.starts_with("Worker spawn failed at provision")), "{sent:?}");
    assert!(sent.iter().any(|s| s.starts_with("Worker shutdown: 1 stopped, 1 failed")), "{sent:?}");
    assert!(sent.iter().any(|s| s.starts_with("Worker spawn base warning")), "{sent:?}");
    let queued = queue.peek_all(20).unwrap();
    let mixed = queued.iter().find(|r| r.prompt.contains("shutdown request 5")).unwrap();
    assert!(mixed.prompt.contains("released cas-held1"), "{}", mixed.prompt);
    assert!(mixed.prompt.contains("preserved pending deliveries cas-repair"), "{}", mixed.prompt);
    assert!(mixed.prompt.contains("Next action: reassign cas-held1."), "{}", mixed.prompt);
    assert!(!mixed.prompt.contains("reassign cas-repair"), "{}", mixed.prompt);
    assert!(mixed.prompt.contains("task action=request_changes"), "{}", mixed.prompt);
    let preserved_only = queued.iter().find(|r| r.prompt.contains("shutdown request 7")).unwrap();
    assert!(preserved_only.prompt.contains("preserved pending deliveries cas-repair-only"), "{}", preserved_only.prompt);
    assert!(!preserved_only.prompt.contains("Next action: reassign"), "{}", preserved_only.prompt);
    assert!(preserved_only.prompt.contains("task action=request_changes"), "{}", preserved_only.prompt);
}

// -----------------------------------------------------------------------
// cas-2702 (GH #58 / #59): the spawn-queue consumer must never wedge, and
// every queued request must end in a launch or a supervisor-visible FAILED.
// -----------------------------------------------------------------------

/// GH #59: worktree provisioning that never returns (hung `git`, blocked
/// hook, stuck FD) leaves `spawn_task` occupied forever. Because the FIFO
/// refuses to pop while a spawn is in flight, every later spawn request
/// silently accumulates for the rest of the session. Provisioning must
/// therefore be bounded.
#[test]
pub fn provisioning_that_never_returns_is_declared_timed_out() {
    let started = Instant::now();
    let timeout = Duration::from_secs(300);

    assert!(
        !spawn_provisioning_timed_out(started, started + Duration::from_secs(30), timeout),
        "a normal (slow) worktree build must not be killed"
    );
    assert!(
        spawn_provisioning_timed_out(started, started + Duration::from_secs(301), timeout),
        "a spawn stuck past the provisioning budget must be declared failed"
    );
}

/// GH #59: once the wedged generation is cleared, the queued requests that
/// piled up behind it must drain — including one enqueued after a
/// `shutdown_workers count=0`.
#[test]
pub fn queue_drains_again_once_a_wedged_spawn_is_cleared() {
    let mut pending = VecDeque::from([PendingSpawn::Named {
        request_id: Some(368),
        name: "strong-bear-16".into(),
        isolate: true,
        spec: None,
        task_id: Some("cas-8f06".into()),
    }]);

    assert!(
        take_next_pending_spawn(&mut pending, true).is_none(),
        "a spawn in flight blocks the FIFO — this is what wedges the queue"
    );
    assert!(
        matches!(
            take_next_pending_spawn(&mut pending, false),
            Some(PendingSpawn::Named { name, .. }) if name == "strong-bear-16"
        ),
        "clearing the wedged spawn must let the next request through"
    );
}

/// GH #58: requests that reach the queue but are never dequeued are the
/// worst outcome — the supervisor believes workers are booting. Rows older
/// than the stall budget must be reported (once each).
/// cas-73b5 (GH #970): a spawn-queue restart names every dequeued action
/// it drops, with its originating request, and releases exactly the
/// spawn slots those actions held.
#[test]
pub fn spawn_queue_restart_names_what_it_drops() {
    use crate::factory::daemon::PendingSpawn;
    let dropped = [
        PendingSpawn::Anonymous {
            request_id: Some(2204),
            isolate: true,
            spec: None,
            task_id: None,
        },
        PendingSpawn::Named {
            request_id: Some(2205),
            name: "vivid-finch-91".to_string(),
            isolate: true,
            spec: None,
            task_id: Some("cas-73b5".to_string()),
        },
        PendingSpawn::Shutdown {
            request_id: Some(2206),
            count: None,
            names: vec!["calm-otter-4".to_string()],
            force: false,
            expected_generation: None,
        },
        PendingSpawn::Respawn("steady-wren-3".to_string()),
    ];
    let described: Vec<_> = dropped.iter().map(describe_pending_spawn).collect();
    assert_eq!(
        described,
        vec![
            ("queued spawn of one worker".to_string(), Some(2204), true),
            (
                "queued spawn of 'vivid-finch-91'".to_string(),
                Some(2205),
                true
            ),
            (
                "queued shutdown of calm-otter-4".to_string(),
                Some(2206),
                false
            ),
            ("queued respawn of 'steady-wren-3'".to_string(), None, false),
        ]
    );

    let at = chrono::Utc::now();
    let (outcome, message) = spawn_queue_reset_report(
        at,
        "sup-1",
        &["queued shutdown of calm-otter-4 (request 2206)".to_string()],
    );
    assert!(
        outcome.contains("(requested by sup-1): dropped queued shutdown"),
        "{outcome}"
    );
    assert!(
        message.contains("queued shutdown of calm-otter-4 (request 2206)"),
        "{message}"
    );
    let (outcome, _message) = spawn_queue_reset_report(at, "sup-1", &[]);
    assert!(
        outcome.ends_with("nothing was in flight; the queue keeps draining"),
        "{outcome}"
    );
}

#[test]
pub fn only_rows_past_the_stall_budget_are_stalled() {
    let now = chrono::Utc::now();
    let row = |id: i64, session: Option<&str>, age_secs: i64| cas_store::SpawnRequest {
        id,
        action: crate::store::SpawnAction::Spawn,
        count: Some(1),
        worker_names: vec![],
        force: false,
        isolate: true,
        worker_spec: None,
        factory_session: session.map(str::to_string),
        task_id: None,
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        created_at: now - chrono::Duration::seconds(age_secs),
        processed_at: None,
    };
    let pending = vec![
        row(1, Some("woodworking-silent-cheetah-22"), 900),
        row(2, Some("woodworking-silent-cheetah-22"), 2),
        row(3, None, 900),
    ];
    let stalled: Vec<i64> =
        stalled_spawn_requests(&pending, now, chrono::Duration::seconds(60))
            .iter()
            .map(|r| r.id)
            .collect();
    assert_eq!(
        stalled,
        vec![1, 3],
        "only rows older than the stall budget are anomalies"
    );
}

/// Adjacent defect observed alongside GH #59: `task_id` pre-assignment can
/// silently fail to land (task already assigned), leaving a worker booted
/// with no task and the supervisor none the wiser.
#[test]
pub fn preassign_that_did_not_stick_is_reported_with_a_reason() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();

    let mut mine = Task::new("cas-2702".to_string(), "assigned to me".to_string());
    mine.assignee = Some("cosmic-crow-41".to_string());
    store.add(&mine).unwrap();
    let mut theirs = Task::new("cas-8f06".to_string(), "assigned elsewhere".to_string());
    theirs.assignee = Some("quiet-swan-82".to_string());
    store.add(&theirs).unwrap();

    assert_eq!(
        preassign_failure_reason(&cas_dir, "cas-2702", "cosmic-crow-41"),
        None,
        "a pre-assign that landed reports no failure"
    );

    let stolen = preassign_failure_reason(&cas_dir, "cas-8f06", "cosmic-crow-41")
        .expect("a pre-assign that did not stick must report a reason");
    assert!(
        stolen.contains("quiet-swan-82"),
        "reason names the holder: {stolen}"
    );

    assert!(
        preassign_failure_reason(&cas_dir, "cas-missing", "cosmic-crow-41").is_some(),
        "a missing task must surface as a pre-assign failure, not silence"
    );
}

// -----------------------------------------------------------------------
// cas-28a4 (GH #84): the pre-assignment promised in the spawn receipt must
// actually execute once the worker registers — or fail loudly. Reproduced
// live in session cas-src-mighty-crane-74 (requests 414-416): three
// task_id spawns booted healthy workers, every pre-assignment no-oped, and
// nothing was surfaced to the supervisor.
// -----------------------------------------------------------------------

/// Registration-time pre-assignment binds a free task and reports the
/// title, so the worker can be briefed with real context.
#[test]
pub fn registration_preassignment_binds_a_free_task() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&Task::new(
            "cas-aee6".to_string(),
            "awaiting_merge lifecycle".to_string(),
        ))
        .unwrap();

    let (title, _) = ensure_worker_preassignment(&cas_dir, "cas-aee6", "cosmic-crow-41")
        .expect("a free task must bind at registration");

    assert_eq!(title, "awaiting_merge lifecycle");
    assert_eq!(
        store.get("cas-aee6").unwrap().assignee.as_deref(),
        Some("cosmic-crow-41"),
        "GH #84: the promised assignee must actually be persisted"
    );
}

/// The spawn path attempts the bind twice (once optimistically at prepare
/// time, once at registration). The second attempt must confirm, not fail.
#[test]
pub fn registration_preassignment_is_idempotent() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-2702".to_string(), "spawn queue".to_string());
    task.assignee = Some("cosmic-crow-41".to_string());
    store.add(&task).unwrap();

    assert!(
        ensure_worker_preassignment(&cas_dir, "cas-2702", "cosmic-crow-41").is_ok(),
        "re-confirming our own binding must succeed"
    );
}

/// Spawn 9007: a `QueueSelect replies` hold on the shared connection made the
/// registration read fail, and the owned task was reported as missing.
#[tokio::test]
pub async fn registration_retries_an_assignment_it_could_not_read() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let shared = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db")).unwrap();
    for name in ["owning-worker", "idle-worker", "other-worker"] {
        let mut agent = cas_types::Agent::new(format!("{name}-id"), name.into());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(daemon.session_name.clone());
        agent.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
        agents.register(&agent).unwrap();
    }
    // The second worker's task really went to someone else.
    for (worker, task_id, owner) in [
        ("owning-worker", "cas-owned", "owning-worker"),
        ("idle-worker", "cas-taken", "other-worker"),
    ] {
        crate::factory_hook_canary::record_session_start(&cas_dir, worker, worker).unwrap();
        let mut task = Task::new(task_id.into(), "promised task".into());
        task.assignee = Some(worker.into());
        tasks.add(&task).unwrap();
        // Launch already briefed the worker.
        deliver_worker_task_brief(
            &cas_dir, &daemon.session_name, worker, task_id, &task.title, daemon.app.harness_for(worker), None,
        ).unwrap();
        task.assignee = Some(owner.into());
        tasks.update(&task).unwrap();
        daemon.spawn_verifications.insert(worker.into(), SpawnVerification {
            request_id: None,
            launched_at: Instant::now(),
            registered_at: Some(Instant::now()),
            task_id: Some(task_id.into()),
            assignment_unsettled: false,
            launched_wall: std::time::SystemTime::now() - Duration::from_secs(5),
        });
        {
            let _held = shared.lock().unwrap();
            let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
            daemon.settle_worker_preassignment(worker, task_id, None, false);
        }
        assert_eq!(daemon.app.error_message, None, "a refused read is not a missing assignment");
        assert!(daemon.spawn_verifications[worker].assignment_unsettled);

        daemon.reconcile_spawn_verifications().await;

        assert!(!daemon.spawn_verifications[worker].assignment_unsettled);
        assert_eq!(tasks.get(task_id).unwrap().assignee.as_deref(), Some(owner));
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == worker).count(), 1, "one brief");
        let reports: Vec<_> = rows.iter().filter(|row| row.prompt.contains("<spawn-preassign-failed")).collect();
        if owner == worker {
            assert!(reports.is_empty(), "{reports:?}");
            assert_eq!(daemon.app.error_message, None);
        } else {
            assert_eq!(reports.len(), 1);
            assert!(reports[0].prompt.contains("other-worker"), "{}", reports[0].prompt);
        }
    }

    // Contention that outlasts the boot window is still reported.
    {
        let _held = shared.lock().unwrap();
        let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        daemon.settle_worker_preassignment("owning-worker", "cas-owned", None, true);
    }
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    assert!(store_worker::global().submit("pre-assignment report barrier", move || done_tx.send(()).unwrap()));
    done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert!(rows.iter().any(|row| row.prompt.contains("<spawn-preassign-failed task_id=\"cas-owned\"")));
}

/// Never steal another agent's work — but never stay silent about it
/// either: the reason is what reaches the supervisor.
#[test]
pub fn registration_preassignment_reports_a_conflicting_holder() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut holder = cas_types::Agent::new("holder-agent-id".into(), "happy-owl-73".into());
    holder.role = cas_types::AgentRole::Worker;
    agents.register(&holder).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-e74c".to_string(), "merge guard".to_string());
    task.assignee = Some("happy-owl-73".to_string());
    store.add(&task).unwrap();

    let reason = ensure_worker_preassignment(&cas_dir, "cas-e74c", "young-jay-62")
        .expect_err("a task held by someone else must not silently no-op");
    assert!(reason.contains("happy-owl-73"), "{reason}");
    assert_eq!(
        store.get("cas-e74c").unwrap().assignee.as_deref(),
        Some("happy-owl-73"),
        "the existing holder must be preserved"
    );

    assert!(
        ensure_worker_preassignment(&cas_dir, "cas-missing", "young-jay-62").is_err(),
        "a vanished task must surface as a failure, not silence"
    );
}

/// cas-8aee (GH #336): registration can race a completed/cancelled task.
/// Do not treat a terminal same-assignee row as a successful preassignment
/// and queue the worker a stale spawn intro with `task action=start`.
#[test]
pub fn registration_preassignment_refuses_terminal_task_without_briefing_worker() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-closed".to_string(), "already done".to_string());
    task.status = TaskStatus::Closed;
    task.assignee = Some("cosmic-crow-41".to_string());
    store.add(&task).unwrap();

    let error = ensure_worker_preassignment(&cas_dir, "cas-closed", "cosmic-crow-41")
        .expect_err("a terminal task must not confirm a spawn-time assignment");

    assert!(
        crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap()
            .is_empty(),
        "a terminal preassignment must never create a worker start brief"
    );
}

/// GH #170: a dead display-name assignee is not live ownership. Reset it
/// in-place so its pushed-work provenance and notes survive, then bind the
/// newly registered worker exactly as the spawn receipt promised.
#[test]
pub fn registration_preassignment_resets_stale_holder_and_preserves_audit_history() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-stale".to_string(), "orphaned delivery".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("dead-session-worker".to_string());
    task.notes = "original pushed-work note".to_string();
    task.branch = Some("factory/dead-session-worker".to_string());
    store.add(&task).unwrap();

    ensure_worker_preassignment(&cas_dir, "cas-stale", "replacement-worker")
        .expect("dead holder must be reset before replacement assignment");

    let updated = store.get("cas-stale").unwrap();
    assert_eq!(updated.assignee.as_deref(), Some("replacement-worker"));
    assert_eq!(updated.status, TaskStatus::Open);
    assert_eq!(
        updated.branch.as_deref(),
        Some("factory/dead-session-worker")
    );
    assert!(updated.notes.contains("original pushed-work note"));
    assert!(updated.notes.contains("dead-session-worker"));
}

#[test]
pub fn lifecycle_recovery_preassign_failure_uses_registered_recipient_harness() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_SUPERVISOR_CLI", "opencode"),
        ("CAS_FACTORY_WORKER_CLI", "codex"),
    ]);
    for (harness, prefix) in [
        ("claude", "mcp__cas__"),
        ("codex", "mcp__cs__"),
        ("grok", "cas__"),
        ("opencode", "cas_"),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut supervisor =
            cas_types::Agent::new("supervisor-id".into(), "named-supervisor".into());
        supervisor.role = cas_types::AgentRole::Supervisor;
        supervisor.factory_session = Some("recovery-matrix".into());
        supervisor
            .metadata
            .insert("supervisor_cli".into(), harness.into());
        agents.register(&supervisor).unwrap();
        for _ in 0..2 {
            enqueue_preassign_failure_lifecycle_relay(
                &cas_dir,
                "named-supervisor",
                "recovery-matrix",
                Some(823),
                "replacement-worker",
                "cas-stale",
                "task store became unreadable",
            )
            .unwrap();
        }
        let rows = crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1, "replay remains idempotent");
        let row = &rows[0];
        assert!(
            row.prompt.contains(&format!(
                "{prefix}task action=update id=cas-stale assignee=replacement-worker"
            )),
            "{harness}: {}",
            row.prompt
        );
        for foreign in ["mcp__cas__task", "mcp__cs__task", "cas__task", "cas_task"] {
            if foreign != format!("{prefix}task") {
                assert!(
                    !row.prompt.contains(&format!("`{foreign} ")),
                    "{harness}: {}",
                    row.prompt
                );
            }
        }
        assert_eq!(row.target, "named-supervisor");
        assert_eq!(row.origin, Some(cas_store::QueueOrigin::Daemon));
        assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(
            &row.prompt
        ));
    }
}

#[test]
pub fn residual_preassign_failure_uses_wake_eligible_lifecycle_relay() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();

    enqueue_preassign_failure_lifecycle_relay(
        &cas_dir,
        "supervisor",
        "factory-session",
        Some(823),
        "replacement-worker",
        "cas-stale",
        "task store became unreadable",
    )
    .expect("failure must reach lifecycle relay path");

    let row = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap()
        .pop()
        .expect("relay row");
    assert!(
        row.source.starts_with("lifecycle-wake:"),
        "{:?}",
        row.source
    );
    assert!(crate::prompt_revalidation::is_supervisor_wake_envelope(
        &row.prompt
    ));
    assert!(row.prompt.contains("cas-stale"));
}

/// GH #84's other half: workers "booted with zero context". A confirmed
/// pre-assignment must also deliver the task brief to that worker.
#[test]
pub fn registration_preassignment_delivers_the_task_brief() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let notifier = std::os::unix::net::UnixDatagram::bind(
        cas_factory::notify_socket_path(&cas_dir),
    ).unwrap();
    notifier.set_nonblocking(true).unwrap();

    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-aee6".into(), "awaiting_merge lifecycle".into());
    task.assignee = Some("cosmic-crow-41".into());
    let brief = "Check the awaiting-merge lifecycle before editing.";
    task.notes = super::spawn_verification::spawn_brief_note(brief, chrono::Utc::now());
    tasks.add(&task).unwrap();
    let deliver = {
        let cas_dir = cas_dir.clone();
        move || deliver_worker_task_brief(
            &cas_dir, "factory-session", "cosmic-crow-41", "cas-aee6",
            "awaiting_merge lifecycle", cas_mux::SupervisorCli::Claude, None,
        )
    };

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let shared = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db")).unwrap();
    let contended = |owner: &str, status: TaskStatus| {
        {
            let conn = shared.lock().unwrap();
            let _budget = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
            assert_eq!(
                deliver_or_defer_worker_task_brief(deliver.clone()).unwrap(),
                Persisted::Deferred,
            );
            // Change the assignment before releasing the shared connection.
            // The background enqueue cannot see the old owner after this.
            assert_eq!(conn.execute(
                "UPDATE tasks SET assignee=?1, status=?2 WHERE id=?3",
                rusqlite::params![owner, status.to_string(), task.id],
            ).unwrap(), 1);
        }

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        assert!(store_worker::global().submit("spawn brief regression barrier", move || {
            done_tx.send(()).unwrap();
        }));
        done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    };

    contended("other-worker", TaskStatus::Open);
    assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some("other-worker"));
    assert!(queue.peek_all(10).unwrap().is_empty());
    contended("cosmic-crow-41", TaskStatus::InProgress);
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert!(queue.peek_all(10).unwrap().is_empty());
    let mut restored = tasks.get(&task.id).unwrap();
    restored.status = TaskStatus::Open;
    tasks.update(&restored).unwrap();
    contended("cosmic-crow-41", TaskStatus::Open);

    let prompts = queue.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(deliver().unwrap(), prompts[0].id);
    assert_eq!(notifier.recv(&mut [0_u8; 1]).unwrap(), 1);
    assert_eq!(
        notifier.recv(&mut [0_u8; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "only the newly inserted brief should wake the daemon",
    );
    assert_eq!(prompts[0].target, "cosmic-crow-41");
    assert_eq!(
        prompts[0].summary.as_deref(),
        Some("Assigned task: cas-aee6")
    );
    assert!(
        prompts[0].prompt.contains(brief),
        "{}",
        prompts[0].prompt
    );
}

#[test]
pub fn spawn_assignment_brief_authorizes_targeted_tests_for_every_harness() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let harnesses = [
        cas_mux::SupervisorCli::Claude,
        cas_mux::SupervisorCli::Codex,
        cas_mux::SupervisorCli::Grok,
        cas_mux::SupervisorCli::OpenCode,
    ];

    for (index, worker_cli) in harnesses.into_iter().enumerate() {
        let worker = format!("worker-{index}");
        let task_id = format!("cas-test-{index}");
        deliver_new_task_brief(
            &cas_dir,
            &worker,
            &task_id,
            "add targeted regression coverage",
            worker_cli,
        );
    }

    let prompts = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    assert_eq!(prompts.len(), harnesses.len());
    for prompt in prompts {
        let index = prompt.target.strip_prefix("worker-").unwrap();
        let assigned_task = format!("cas-test-{index}");
        assert!(prompt.prompt.contains(&assigned_task));
    }
}

#[test]
pub fn registration_preassignment_brief_includes_demo_statement() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-demo-brief".to_string(), "demo brief".to_string());
    task.assignee = Some("demo-worker".into());
    task.demo_statement = "As a reader, I open the page and see the result.".to_string();
    store.add(&task).unwrap();

    deliver_worker_task_brief(
        &cas_dir,
        "factory-session",
        "demo-worker",
        "cas-demo-brief",
        "demo brief",
        cas_mux::SupervisorCli::Claude,
        None,
    )
    .unwrap();

    let prompt = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap()
        .pop()
        .expect("demo task brief")
        .prompt;
    assert!(prompt.contains(&task.demo_statement));
}

/// GH #682: a Codex worker reads the `cs` MCP server namespace. Spawn-time
/// assignment boilerplate must follow the registered worker harness rather
/// than the supervisor's default Claude namespace.
#[test]
pub fn registration_preassignment_brief_uses_codex_worker_namespace() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();

    deliver_new_task_brief(
        &cas_dir,
        "codex-worker",
        "cas-2b0b-namespace",
        "harness-aware assignment",
        cas_mux::SupervisorCli::Codex,
    );

    let prompt = crate::store::open_prompt_queue_store(&cas_dir).unwrap()
        .peek_all(10).unwrap().pop().expect("spawn brief");
    assert_eq!(prompt.target, "codex-worker");
    assert!(prompt.prompt.contains("cas-2b0b-namespace"));
}

/// cas-4a4f: task prose is checked before a worker acts on a stale output
/// location, while an in-worktree location remains quiet.
#[test]
pub fn registration_brief_warns_only_for_out_of_contract_artifact_paths() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let artifacts_root = temp.path().join("artifacts");
    let mut config = crate::config::Config::default();
    let mut factory = crate::config::FactoryConfig::default();
    factory.artifacts_root = Some(artifacts_root.display().to_string());
    config.factory = Some(factory);
    config.save(&cas_dir).unwrap();
    let worktree = temp.path().join("worker-worktree");
    std::fs::create_dir(&worktree).unwrap();

    let mut worker = cas_types::Agent::new("worker-id".into(), "path-worker".into());
    worker.role = cas_types::AgentRole::Worker;
    worker
        .metadata
        .insert("clone_path".into(), worktree.to_string_lossy().into_owned());
    crate::store::open_agent_store(&cas_dir)
        .unwrap()
        .register(&worker)
        .unwrap();

    let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut stale = Task::new("cas-stale-path".into(), "stale artifact path".into());
    let stale_output = "/mnt/datacube/staging/proof.json";
    stale.description = format!("Write the receipt to {stale_output}");
    let mut clean = Task::new("cas-clean-path".into(), "clean artifact path".into());
    let clean_output = format!("{}/proof.json", worktree.display());
    clean.description = format!("Write build output to {clean_output}");
    let mut mentioned = Task::new("cas-mentioned-path".into(), "path mentioned only".into());
    let mentioned_path = "/var/lib/cas/cas.db";
    mentioned.description = format!("The database is at {mentioned_path}. A / character may appear in prose; write output in the worktree.");
    for mut task in [stale, clean, mentioned] {
        task.assignee = Some(worker.name.clone());
        task_store.add(&task).unwrap();
        deliver_worker_task_brief(
            &cas_dir, "factory-session", &worker.name, &task.id, &task.title,
            cas_mux::SupervisorCli::Claude, None,
        ).unwrap();
    }

    let prompts = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    let stale_prompt = prompts
        .iter()
        .find(|prompt| prompt.prompt.contains("cas-stale-path"))
        .expect("stale task brief");
    let clean_prompt = prompts
        .iter()
        .find(|prompt| prompt.prompt.contains("cas-clean-path"))
        .expect("clean task brief");
    let mentioned_prompt = prompts
        .iter()
        .find(|prompt| prompt.prompt.contains("cas-mentioned-path"))
        .expect("mentioned-path task brief");
    let resolved_stale_root = crate::config::project_factory_artifacts_root(&cas_dir, &crate::config::resolved_factory_artifacts_root(
        Some(artifacts_root.to_str().expect("artifacts root utf8")),
    ))
    .join("cas-stale-path");
    assert!(stale_prompt.prompt.contains(stale_output));
    assert!(
        stale_prompt
            .prompt
            .contains(&format!("{}/", resolved_stale_root.display())),
        "warning must name the resolved task artifacts root: {}",
        stale_prompt.prompt
    );
    assert!(!clean_prompt.prompt.contains(&clean_output));
    assert!(!mentioned_prompt.prompt.contains(mentioned_path));
}

/// GH #286: an isolated Node worktree has no gitignored `node_modules`.
/// The worker must see the branch-local install command in its spawn-time
/// task brief, before it starts its task and attempts its first JS command.
#[test]
pub fn registration_preassignment_brief_names_node_modules_setup_command() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let worktree = temp.path().join("node-worker-worktree");
    std::fs::create_dir(&worktree).unwrap();
    std::fs::write(worktree.join("package.json"), "{\"name\":\"fixture\"}\n").unwrap();
    std::fs::write(
        worktree.join("package-lock.json"),
        "{\"lockfileVersion\":3}\n",
    )
    .unwrap();

    let mut worker = cas_types::Agent::new("node-worker-id".into(), "node-worker".into());
    worker.role = cas_types::AgentRole::Worker;
    worker
        .metadata
        .insert("clone_path".into(), worktree.to_string_lossy().into_owned());
    crate::store::open_agent_store(&cas_dir)
        .unwrap()
        .register(&worker)
        .unwrap();

    deliver_new_task_brief(
        &cas_dir,
        "node-worker",
        "cas-node",
        "Node worktree fixture",
        cas_mux::SupervisorCli::Claude,
    );

    let prompt = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap()
        .pop()
        .unwrap()
        .prompt;
    let setup = crate::worktree::node_modules_setup_instruction(&worktree, &cas_dir, cas_mux::SupervisorCli::Claude)
        .expect("isolated Node fixture needs setup");
    assert!(prompt.contains(&setup));
}

/// The verification record is what carries `task_id` from launch to
/// registration — without it the daemon has nothing to re-confirm.
#[test]
pub fn spawn_verification_carries_the_task_id_to_registration() {
    let mut verifications = HashMap::from([(
        "cosmic-crow-41".to_string(),
        SpawnVerification {
            request_id: Some(414),
            launched_at: Instant::now(),
            registered_at: None,
            task_id: Some("cas-aee6".to_string()),
            assignment_unsettled: false,
            launched_wall: std::time::SystemTime::now(),
        },
    )]);

    let verification = take_unverified_spawn_on_exit(&mut verifications, "cosmic-crow-41")
        .expect("verification must be retrievable at registration/exit");
    assert_eq!(verification.request_id, Some(414));
    assert_eq!(
        verification.task_id.as_deref(),
        Some("cas-aee6"),
        "request 414 carried cas-aee6 — that pairing must survive to registration"
    );
}

/// GH #2234: registration is not proof that the launch took its first prompt.
#[tokio::test]
pub async fn first_prompt_timeout_is_task_bound_and_preserves_live_progress_cas_3b23() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // The last case is GH #2338: a long first turn still running, whose
    // turn-start record has scrolled out of the transcript's tail window.
    for (has_pane, takes_prompt, long_turn) in
        [(true, false, false), (false, false, false), (true, true, false), (true, true, true)]
    {
        // GH #2343: Claude stores a `petra_stella_tools` checkout in a
        // `petra-stella-tools` folder. The fixture below spells that rule
        // out itself; it is not derived from the resolver under test.
        let temp = tempfile::Builder::new().prefix("a_b").tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let worker = "first-prompt-worker";
        let task_id = "cas-first-prompt";
        let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let mut task = Task::new(task_id.into(), "await first prompt".into());
        task.assignee = Some(worker.into());
        tasks.add(&task).unwrap();
        let spawns = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
        let request = spawns.enqueue_spawn(1, &[], false, None,
            Some(&daemon.session_name), Some(task_id)).unwrap();
        spawns.record_spawn_state(request, cas_store::SpawnLifecycleState::Registered,
            Some(worker), None).unwrap();
        daemon.app.mux.set_worker_spec(worker, cas_mux::WorkerSpec::builtin_default());
        if has_pane {
            let pty = cas_mux::Pty::spawn(worker, cas_mux::PtyConfig {
                command: "sh".into(), args: vec!["-c".into(), "read line".into()],
                cwd: Some(temp.path().to_path_buf()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
            }).unwrap();
            daemon.app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
                worker, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Claude,
            ).unwrap());
        }
        let launched_wall = std::time::SystemTime::now() - Duration::from_secs(400);
        crate::factory_hook_canary::record_session_start(&cas_dir, worker, "first-prompt-session").unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut agent = cas_types::Agent::new("first-prompt-agent".into(), worker.into());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(daemon.session_name.clone());
        agent.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
        agent.metadata.insert("clone_path".into(), temp.path().display().to_string());
        let account = temp.path().join("claude-account");
        agent.metadata.insert("worker_account_dir".into(), account.display().to_string());
        agents.register(&agent).unwrap();
        let transcript = account.join("projects")
            .join(temp.path().to_str().unwrap().replace(|c: char| !c.is_ascii_alphanumeric(), "-"))
            .join(format!("{}.jsonl", agent.id));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        // Even a recent write of an old turn cannot activate this launch.
        let turn = |at: chrono::DateTime<chrono::Utc>| format!("{}\n", serde_json::json!({
            "type":"user", "timestamp":at.to_rfc3339(),
            "message":{"role":"user", "content":"first prompt"},
        }));
        std::fs::write(&transcript, turn(chrono::DateTime::<chrono::Utc>::from(launched_wall) - chrono::Duration::seconds(1))).unwrap();
        daemon.spawn_verifications.insert(worker.into(), SpawnVerification {
            request_id: Some(request), launched_at: Instant::now() - Duration::from_secs(400),
            registered_at: Some(Instant::now() - Duration::from_secs(61)),
            task_id: Some(task_id.into()), assignment_unsettled: false, launched_wall,
        });
        daemon.reconcile_spawn_verifications().await;
        assert!(daemon.spawn_verifications.contains_key(worker));
        assert!(!daemon.dead_workers.contains(worker));
        if takes_prompt {
            let now = chrono::Utc::now();
            let mut records = turn(now);
            if long_turn {
                let record = |kind: &str, body: serde_json::Value| format!("{}\n", serde_json::json!({
                    "type": kind, "timestamp": now.to_rfc3339(), "message": body }));
                records += &record("attachment", serde_json::json!("x".repeat(300 * 1024)));
                records += &record("assistant", serde_json::json!({"role": "assistant", "content": []}));
            }
            std::fs::write(&transcript, records).unwrap();
        }
        daemon.spawn_verifications.get_mut(worker).unwrap().registered_at =
            Some(Instant::now() - Duration::from_secs(301));
        daemon.reconcile_spawn_verifications().await;
        assert!(!daemon.spawn_verifications.contains_key(worker));
        assert_eq!(daemon.dead_workers.contains(worker), !takes_prompt);
        let row = spawns.recent_spawn_lifecycle(&daemon.session_name, 10).unwrap()
            .into_iter().find(|row| row.id == request).unwrap();
        assert_eq!(row.state, if takes_prompt { cas_store::SpawnLifecycleState::Registered }
            else { cas_store::SpawnLifecycleState::Failed });
        let task = tasks.get(task_id).unwrap();
        assert_eq!(task.status, TaskStatus::Open);
        assert_eq!(task.assignee.as_deref(), if has_pane && !takes_prompt { None } else { Some(worker) });
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let notices = || queue.peek_all(20).unwrap().into_iter()
            .filter(|row| crate::prompt_revalidation::parse_blocker_envelope(&row.prompt)
                .is_some_and(|envelope| envelope.task_id.as_deref() == Some(task_id)))
            .collect::<Vec<_>>();
        assert_eq!(notices().len(), usize::from(!takes_prompt));
        // A later sweep/reopen sees the same durable outcome, never a new alarm.
        daemon.reconcile_spawn_verifications().await;
        assert_eq!(notices().len(), usize::from(!takes_prompt));
        assert_eq!(agents.get(&agent.id).unwrap().status,
            if takes_prompt { AgentStatus::Active } else { AgentStatus::Stale });
    }
}

/// GH #1173: a registered worker may still be waiting for its CAS server.
#[tokio::test]
pub async fn post_registration_verification_tolerates_cas_server_wait_gh_1173() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let worker = "gh-1173-waiting-worker";
    daemon.session_name = "gh-1173-factory-session".into();

    let launched_wall = std::time::SystemTime::now() - Duration::from_secs(40);
    crate::factory_hook_canary::record_session_start(&cas_dir, worker, "gh-1173-session")
        .unwrap();

    // A registered MCP child can be unavailable while the Claude harness
    // is still in its CAS-server startup wait. The pane has not exited;
    // this stale child PID is only the liveness observation that currently
    // short-circuits the 60-second post-registration verification window.
    let mut agent = cas_types::Agent::new("gh-1173-agent".into(), worker.into());
    agent.role = cas_types::AgentRole::Worker;
    agent.status = AgentStatus::Active;
    agent.factory_session = Some(daemon.session_name.clone());
    let unavailable_pid = (2_000_000..2_000_100)
        .find(|pid| !cas_runtime::process_liveness::pid_alive(*pid))
        .expect("the fixture needs an unavailable MCP child pid");
    agent.pid = Some(unavailable_pid);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, unavailable_pid);
    assert!(
        !cas_runtime::agent_liveness::agent_process_is_alive(&agent),
        "the fixture must represent an unavailable server child"
    );
    crate::store::open_agent_store(&cas_dir)
        .unwrap()
        .register(&agent)
        .unwrap();

    let now = Instant::now();
    daemon.spawn_verifications.insert(
        worker.into(),
        SpawnVerification {
            request_id: Some(1173),
            launched_at: now - Duration::from_secs(40),
            registered_at: Some(now - Duration::from_secs(20)),
            task_id: None,
            assignment_unsettled: false,
            launched_wall,
        },
    );

    daemon.reconcile_spawn_verifications().await;

    assert!(
        daemon.spawn_verifications.contains_key(worker),
        "a dead MCP-child observation at 20 seconds must stay inside the boot window"
    );
    assert!(
        !daemon.dead_workers.contains(worker),
        "a worker still waiting for CAS must not be killed as boot-failed"
    );

    daemon
        .spawn_verifications
        .get_mut(worker)
        .expect("the worker remains in the boot-verification window")
        .registered_at = Some(Instant::now() - Duration::from_secs(60));
    daemon.reconcile_spawn_verifications().await;

    assert!(
        daemon.dead_workers.contains(worker),
        "a dead registered worker must still fail after the 60-second boot window"
    );
    assert!(
        !daemon.spawn_verifications.contains_key(worker),
        "completed failure must remove the spawn verification"
    );
}

/// GH #1592/#1666 and cas-c74f8: a worker shut down on purpose, after
/// registering and working or while still booting, is never a failed boot
/// and gets no death record or relay.
#[tokio::test]
pub async fn intentional_shutdown_retires_the_boot_watch_gh_1592() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let now = Instant::now();
    let mut requests = Vec::new();
    for (worker, registered) in [("gh-1592-reviewer", true), ("c74f8-booting", false)] {
        let request = queue
            .enqueue_spawn(1, &[], false, None, Some(&daemon.session_name), None)
            .unwrap();
        let state = if registered {
            cas_store::SpawnLifecycleState::Registered
        } else {
            cas_store::SpawnLifecycleState::Launched
        };
        queue.record_spawn_state(request, state, Some(worker), None).unwrap();
        daemon.spawn_verifications.insert(
            worker.into(),
            SpawnVerification {
                request_id: Some(request),
                launched_at: now - Duration::from_secs(40),
                registered_at: registered.then(|| now - Duration::from_secs(30)),
                task_id: None,
                assignment_unsettled: false,
                launched_wall: std::time::SystemTime::now() - Duration::from_secs(40),
            },
        );
        requests.push((worker, request, registered));
    }

    daemon.pending_spawns.push_back(PendingSpawn::Shutdown {
        request_id: Some(i64::MAX),
        count: None,
        names: requests.iter().map(|(worker, _, _)| worker.to_string()).collect(),
        force: false,
        expected_generation: None,
    });
    daemon.process_pending_spawns().await;
    // Both boot windows close after the stop; the workers are gone by design.
    for verification in daemon.spawn_verifications.values_mut() {
        verification.launched_at = now - Duration::from_secs(121);
        if verification.registered_at.is_some() {
            verification.registered_at = Some(now - Duration::from_secs(61));
        }
    }
    daemon.reconcile_spawn_verifications().await;

    let rows = queue.recent_spawn_lifecycle(&daemon.session_name, 20).unwrap();
    for (worker, request, registered) in requests {
        let row = rows.iter().find(|row| row.id == request).unwrap();
        let expected = if registered {
            cas_store::SpawnLifecycleState::Registered
        } else {
            cas_store::SpawnLifecycleState::Stopped
        };
        assert_eq!(row.state, expected, "{worker}");
        assert!(!daemon.spawn_verifications.contains_key(worker), "{worker}");
    }
    assert!(daemon.relay_jobs.crash_cleanups.is_empty(), "no death record or relay");
}

#[test]
pub fn spawn_stage_audit_writes_both_daemon_logs() {
    let temp = tempfile::TempDir::new().unwrap();
    let daemon = temp.path().join("daemon.log");
    let trace = temp.path().join("daemon-trace.log");
    let line = "{\"event\":\"worker_spawn_stage\",\"stage\":\"dequeue\"}\n";

    append_spawn_audit_line([daemon.clone(), trace.clone()], line);

    assert_eq!(std::fs::read_to_string(daemon).unwrap(), line);
    assert_eq!(std::fs::read_to_string(trace).unwrap(), line);
}

#[test]
pub fn claude_boot_model_error_detail_preserves_stub_output() {
    let tail = "There's an issue with the selected model: opus-5 is not a model this version of Claude Code recognizes.";
    let detail = boot_model_error_detail(cas_mux::SupervisorCli::Claude, Some(tail))
        .expect("Claude's rejected-model output must fail boot verification");
    assert!(detail.contains("selected model"), "{detail}");
    assert!(detail.contains("opus-5"), "{detail}");
    assert!(boot_model_error_detail(cas_mux::SupervisorCli::Codex, Some(tail)).is_none());
}

#[test]
pub fn codex_hook_review_prompt_fails_boot_with_named_reason() {
    // Pane text as captured: Codex moves the cursor over blank cells.
    let tail = "Hooksneed review: 2 hooks are new or changed\n1. Review hooks\n2. Trust all";
    let detail = boot_hook_review_detail(cas_mux::SupervisorCli::Codex, false, Some(tail))
        .expect("a parked hook review must fail the spawn, not time out");
    assert!(detail.starts_with("codex_hook_trust_unrecognized:"), "{detail}");
    assert!(detail.contains("2 hooks are new or changed"), "{detail}");
    assert!(boot_hook_review_detail(cas_mux::SupervisorCli::Claude, false, Some(tail)).is_none());
    // cas-6591: a registered worker is never failed by the marker.
    assert!(boot_hook_review_detail(cas_mux::SupervisorCli::Codex, true, Some(tail)).is_none());
}
