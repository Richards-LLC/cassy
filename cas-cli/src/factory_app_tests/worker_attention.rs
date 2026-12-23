// Drives `cas_factory_runtime::factory::daemon::runtime::lifecycle::worker_attention_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::lifecycle::enqueue_worker_attention_relay;
use crate::ui::factory::daemon::runtime::lifecycle::worker_attention_tests::*;
use crate::ui::factory::daemon::runtime::lifecycle::*;
use cas_types::{Agent, AgentRole, AgentStatus};
use crate::store::{AgentStore, TaskStore, open_agent_store, open_prompt_queue_store, open_spawn_queue_store};
use crate::ui::factory::daemon::runtime::lifecycle::attention_relays::{WorkerAttentionRelayOutcome, enqueue_worker_attention_relay_for_episode, relay_delivery_events};
use crate::ui::factory::daemon::runtime::lifecycle::delivery_ci::{MergeQueueExit, enqueue_delivery_pr_merged_wake, enqueue_merge_queue_ejection_relay, enqueue_pr_lane_failure_relay};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn idle_factory_wake_waits_for_a_free_worker_slot_cas_47d4() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "idle-factory");
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    register_supervisor(&cas_dir, "idle-factory");
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut live = Agent::new("other-id".into(), "other-worker".into());
    live.role = AgentRole::Worker;
    live.pid = Some(std::process::id());
    agents.register(&live).unwrap();
    let set_project_cap = |cap| {
        let mut config = crate::config::Config::load(&cas_dir).unwrap();
        config.factory.get_or_insert_with(Default::default).max_workers = Some(cap);
        config.save(&cas_dir).unwrap();
    };
    let event = crate::ui::factory::director::DirectorEvent::SupervisorStalled {
        next_step: crate::ui::factory::director::SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-ready".into()], crown_holder: None },
        occurrence: chrono::Utc::now().to_rfc3339(),
        actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    let relay = || enqueue_worker_attention_relay_for_episode(&cas_dir, &event, Some(chrono::Utc::now()));

    set_project_cap(1);
    assert_eq!(relay(), WorkerAttentionRelayOutcome::NotApplicable);
    set_project_cap(2);
    crate::store::open_task_store_local(&cas_dir).unwrap()
        .add(&cas_types::Task::new("cas-ready".into(), "Ready work".into())).unwrap();
    assert!(matches!(relay(), WorkerAttentionRelayOutcome::Persisted { .. }));
    // cas-244b8b12: the wake names what can start. On 2026-12-22 it named
    // a focused epic whose children were all finished, three times, while
    // ready work waited; it now names that work instead.
    let finished_focus = crate::ui::factory::director::DirectorEvent::SupervisorStalled {
        next_step: crate::ui::factory::director::SupervisorActionableState::AssembleGatePipeline { epic_id: "cas-done".into() },
        occurrence: (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339(),
        actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    assert!(matches!(
        enqueue_worker_attention_relay_for_episode(&cas_dir, &finished_focus, Some(chrono::Utc::now())),
        WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    let wakes = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
    assert_eq!(wakes.len(), 2);
    for wake in &wakes {
        assert!(wake.prompt.contains("Can start now, side by side: cas-ready (files unknown)."), "{}", wake.prompt);
        assert!(!wake.prompt.contains("cas-done"), "{}", wake.prompt);
    }

    // cas-979c: the store-worker relay is the last place a wake can drop.
    // A dropped one raises the flag the loop drains to release the key the
    // tracker recorded, so the set wakes again one interval later; a
    // delivered one raises nothing and keeps its key.
    use crate::ui::factory::director::{SupervisorActionableState, SupervisorStallDetector, SupervisorStallTracker};
    let now = chrono::Utc::now();
    let silent = Some(now - chrono::Duration::seconds(3600));
    let wake = |tracker: &mut SupervisorStallTracker, at: i64| {
        let idle = SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-ready".into()], crown_holder: None };
        tracker.observe(Some(idle), silent, false, now + chrono::Duration::seconds(at), 600).wake.is_some()
    };
    let dropped = std::sync::atomic::AtomicBool::new(false);
    let relayed = [(event.clone(), Some(now))];
    let mut tracker = SupervisorStallTracker::default();
    assert!(!wake(&mut tracker, 0));
    assert!(wake(&mut tracker, 600));
    set_project_cap(1);
    relay_delivery_events(&cas_dir, &relayed, &dropped);
    assert!(dropped.swap(false, std::sync::atomic::Ordering::AcqRel), "the relay dropped the wake");
    assert!(tracker.release_undelivered_idle_wake());
    assert!(!wake(&mut tracker, 700), "the retry waits one interval");
    assert!(wake(&mut tracker, 1200), "the dropped wake is retried");
    set_project_cap(2);
    relay_delivery_events(&cas_dir, &relayed, &dropped);
    assert!(!dropped.load(std::sync::atomic::Ordering::Acquire), "a delivered wake raises nothing");
    assert!(!wake(&mut tracker, 1800), "a delivered wake keeps its key");
}

#[test]
fn lifecycle_recovery_missing_and_shutdown_recipient_route_to_operator() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_SESSION", "recovery-unknown"),
        ("CAS_FACTORY_SUPERVISOR_CLI", "codex"),
    ]);
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let event = crate::ui::factory::director::DirectorEvent::WorkerIdle {
        worker: "gold-fox".into(),
        active_task: None,
    };
    assert!(matches!(
        enqueue_worker_attention_relay(&cas_dir, &event),
        WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    let initial = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].target, "operator");
    assert_eq!(
        initial[0].factory_session.as_deref(),
        Some("recovery-unknown")
    );
    register_supervisor(&cas_dir, "recovery-unknown");
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut supervisor = agents.get("supervisor-id").unwrap();
    supervisor.status = AgentStatus::Shutdown;
    supervisor
        .metadata
        .insert("supervisor_cli".into(), "unknown".into());
    agents.update(&supervisor).unwrap();
    // A newly registered but shutdown row cannot capture the same event;
    // the operator fallback is idempotent and remains harness-neutral.
    assert!(matches!(
        enqueue_worker_attention_relay(&cas_dir, &event),
        WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    let rows = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "operator");
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&rows[0].prompt).unwrap();
    // pin: operator fallback must provide the harness-neutral recovery command.
    assert!(payload.message.contains("`factory action=worker_status`"));
    assert!(!rows[0].prompt.contains("mcp__"));
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
}

/// cas-1909: the ejection already returned the task and queued its prompt,
/// but a retired owner never read it. The same relay now relaunches it.
#[test]
fn merge_queue_ejection_relaunches_a_retired_owner_cas_1909() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "retired-owner-ejection");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    register_supervisor(&root, "retired-owner-ejection");
    let mut worker = Agent::new_with_role("worker-id".into(), "retired-worker".into(), AgentRole::Worker);
    worker.factory_session = Some("retired-owner-ejection".into());
    worker.status = AgentStatus::Shutdown;
    crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
    let tasks = crate::store::open_task_store_cached(&root).unwrap();
    let head = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
    let mut task = cas_types::Task::new("cas-retired-eject".into(), "Parked delivery".into());
    (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some(worker.name.clone()));
    task.deliverables.factory_branch_anchor = Some(head.into());
    tasks.add(&task).unwrap();

    let outcome = enqueue_merge_queue_ejection_relay(
        &root, &task.id, &worker.name, 556, Some(601),
        "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
        MergeQueueExit { head_sha: head, group_mate_failed: false },
    );
    assert!(matches!(outcome, WorkerAttentionRelayOutcome::Persisted { .. }));
    assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::Open);
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("601")).count(), 1, "{rows:?}");
    assert!(crate::store::open_spawn_queue_store(&root).unwrap()
        .has_pending_spawn(&worker.name, Some("retired-owner-ejection")).unwrap());
}

#[test]
fn merge_queue_ejection_relays_to_supervisor_and_worker_once_and_notes_task() {
    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_SESSION",
        "merge-queue-ejection-test",
    )]);
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    register_supervisor(&cas_dir, "delivery-owner");
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut watcher = Agent::new_with_role("watcher-id".into(), "watcher".into(), AgentRole::Supervisor);
    watcher.factory_session = Some("merge-queue-ejection-test".into());
    agents.register(&watcher).unwrap();
    let mut worker = Agent::new_with_role("worker-id".into(), "fast-jaguar-59".into(), AgentRole::Worker);
    worker.factory_session = Some("delivery-owner".into());
    agents.register(&worker).unwrap();
    let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-fc35".to_string(), "parked delivery".to_string());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some("fast-jaguar-59".to_string());
    task.deliverables.factory_branch_anchor = Some("1111aaaa".to_string());
    task_store.add(&task).unwrap();
    let exit = |head_sha, group_mate_failed| MergeQueueExit { head_sha, group_mate_failed };

    let first = enqueue_merge_queue_ejection_relay(
        &cas_dir,
        "cas-fc35",
        "fast-jaguar-59",
        556,
        Some(32386300052),
        "queue-exit:2026-11-05T23:30:00Z",
        Some("Fast Validation — CI tiers › Test release publication guards"), exit("1111aaaa", false),
    );
    env.set("CAS_FACTORY_SESSION", "another-watcher");
    let replay = enqueue_merge_queue_ejection_relay(
        &cas_dir,
        "cas-fc35",
        "fast-jaguar-59",
        556,
        Some(32386300052),
        "queue-exit:2026-11-05T23:30:00Z",
        Some("Fast Validation — CI tiers › Test release publication guards"), exit("1111aaaa", false),
    );
    assert!(matches!(
        first,
        WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    assert!(matches!(
        replay,
        WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(
        rows.len(),
        2,
        "one supervisor relay plus one worker inbox row"
    );
    assert!(rows.iter().all(|row| row.factory_session.as_deref() == Some("delivery-owner")),
        "both notices must carry the delivery owner session: {rows:?}");
    // cas-fd0a: one typed wake naming the PR and the failing job.
    assert!(rows.iter().any(|row| row.target == "supervisor"
        && row.prompt.contains("failed merge_group run 32386300052")
        && row.prompt.contains("PR #556")
        && row.prompt.contains(
            "Failing job: Fast Validation — CI tiers › Test release publication guards."
        )));
    // cas-25ce replays cas-83c3/cas-5597: the first failed ejection returns
    // the parked task Open to its own worker, which is woken to start it,
    // with the failing job as the change request; no supervisor round-trip.
    assert!(
        rows.iter()
            .any(|row| row.target == "fast-jaguar-59" && row.prompt.contains("PR #556")
                && !crate::supervisor_message_wakes::quiet(&row.prompt))
    );
    let persisted = task_store.get("cas-fc35").unwrap();
    assert_eq!(persisted.status, cas_types::TaskStatus::Open);
    assert_eq!(persisted.assignee.as_deref(), Some("fast-jaguar-59"));
    assert_eq!(
        persisted
            .notes
            .matches("merge-queue-ejection occurrence=queue-exit:2026-11-05T23:30:00Z")
            .count(),
        1
    );
    // pin: the change request carries the failing job and the rule-176(5) cycle count
    assert!(persisted.notes.contains("Merge-queue repair cycle 1 of 1")
        && persisted.notes.contains("Test release publication guards"), "{}", persisted.notes);

    enqueue_delivery_pr_merged_wake(&cas_dir, "cas-fc35", "fast-jaguar-59", 556, "abcdef1234", false).unwrap();
    // A replayed ejection is one failure; the later merge is the pass.
    let outcomes: Vec<_> = cas_store::quality_events_for_task(&cas_dir, "cas-fc35")
        .unwrap()
        .into_iter()
        .map(|event| match event.payload {
            cas_store::QualityPayload::CheckRun {
                stage: cas_store::CheckStage::Queue,
                outcome,
                ..
            } => outcome,
            other => panic!("not a queue check: {other:?}"),
        })
        .collect();
    assert_eq!(
        outcomes,
        [cas_store::CheckOutcome::Fail, cas_store::CheckOutcome::Pass]
    );

    // The worker re-delivers a new tip. Each later exit must be one
    // failed run of that tip before it can spend a repair cycle.
    let mut reparked = task_store.get("cas-fc35").unwrap();
    reparked.status = cas_types::TaskStatus::AwaitingMerge;
    reparked.deliverables.factory_branch_anchor = Some("2222bbbb".to_string());
    task_store.update(&reparked).unwrap();
    let operator = || queue.peek_all(50).unwrap().into_iter().filter(|row| row.target == "operator").collect::<Vec<_>>();
    let eject = |run, at: &str, exit: MergeQueueExit<'_>| enqueue_merge_queue_ejection_relay(
        &cas_dir, "cas-fc35", "fast-jaguar-59", 556, Some(run), &format!("queue-exit:{at}"), None, exit);
    // Adversarial probe: GitHub still lists the old red run after the
    // re-park, a group-mate ahead failed the same job, and a run of the
    // old head. None of these is this tip's second cycle.
    for (run, at, exit) in [
        (32386300052, "2026-11-06T00:10:00Z", exit("2222bbbb", false)),
        (32386300070, "2026-11-06T00:20:00Z", exit("2222bbbb", true)),
        (32386300080, "2026-11-06T00:25:00Z", exit("1111aaaa", false)),
    ] {
        assert!(matches!(eject(run, at, exit), WorkerAttentionRelayOutcome::Persisted { .. }));
        assert_eq!(task_store.get("cas-fc35").unwrap().status, cas_types::TaskStatus::AwaitingMerge, "run {run}");
        assert!(operator().is_empty(), "run {run} must not page: {:?}", operator());
    }
    // A real second failed run of the current tip pages once and stays parked.
    for _ in 0..2 {
        assert!(matches!(eject(32386300099, "2026-11-06T00:40:00Z", exit("2222bbbb", false)),
            WorkerAttentionRelayOutcome::Persisted { .. }));
    }
    assert_eq!(task_store.get("cas-fc35").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
    let paged = operator();
    // pin: one P0 page names the twice-ejected task
    assert!(paged.len() == 1 && paged[0].prompt.contains("cas-fc35"), "{paged:?}");
}

/// cas-f2ea: a task repaired by hand (an ejection note, no repair
/// marker) is re-parked. GitHub still lists the old red run under a new
/// queue exit; that is not a cycle. The next real failure is the first
/// cycle, so the task returns Open instead of paging the operator.
#[test]
fn manual_repair_old_run_is_seen_and_the_next_failure_is_cycle_one_cas_f2ea() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "manual-repair")]);
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    register_supervisor(&cas_dir, "manual-repair");
    let mut worker = Agent::new_with_role("worker-id".into(), "calm-owl".into(), AgentRole::Worker);
    worker.factory_session = Some("manual-repair".into());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-manual".into(), "hand-repaired delivery".into());
    (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some("calm-owl".into()));
    task.deliverables.factory_branch_anchor = Some("3333cccc".into());
    task.notes = "[2026-11-05 19:30] 🚫 BLOCKER Delivery PR #1537 for cas-manual left the merge queue after failed merge_group run 500. (merge-queue-ejection occurrence=queue-exit:2026-11-05T19:30:00Z).\n\n[2026-11-05 19:40] decision: changes requested by supervisor.".into();
    tasks.add(&task).unwrap();
    let eject = |run, at: &str| enqueue_merge_queue_ejection_relay(&cas_dir, "cas-manual", "calm-owl", 1537,
        Some(run), &format!("queue-exit:{at}"), None, MergeQueueExit { head_sha: "3333cccc", group_mate_failed: false });
    let operator = || crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(50).unwrap()
        .into_iter().filter(|row| row.target == "operator").count();

    assert!(matches!(eject(500, "2026-11-06T00:05:00Z"), WorkerAttentionRelayOutcome::Persisted { .. }));
    assert_eq!(tasks.get("cas-manual").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
    assert_eq!(operator(), 0, "the old run is not a cycle");
    assert!(matches!(eject(501, "2026-11-06T00:30:00Z"), WorkerAttentionRelayOutcome::Persisted { .. }));
    assert_eq!(tasks.get("cas-manual").unwrap().status, cas_types::TaskStatus::Open);
    assert_eq!(operator(), 0, "the first real failure returns the task, it does not page");
}

/// cas-1909: a red required lane returns the parked task to the worker that
/// delivered it with the failing run, no supervisor request_changes; a
/// retired owner is relaunched under its own name first.
#[test]
fn red_pr_lane_returns_the_task_to_a_live_or_retired_owner_cas_1909() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "relay-watcher")]);
    for retired in [false, true] {
        let (_temp, cas_dir) = delivery_relay_fixture(false);
        let mut worker = Agent::new_with_role("owner-id".into(), "delivery-worker".into(), AgentRole::Worker);
        worker.factory_session = Some("delivery-owner".into());
        if retired {
            worker.status = AgentStatus::Shutdown;
        }
        crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let head = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
        let mut task = cas_types::Task::new("cas-lane-return".into(), "parked delivery".into());
        (task.status, task.assignee) = (cas_types::TaskStatus::AwaitingMerge, Some(worker.name.clone()));
        task.deliverables.factory_branch_anchor = Some(head.into());
        tasks.add(&task).unwrap();
        let failure = crate::ui::factory::daemon::runtime::ci_watch::PrLaneFailure {
            branch: "factory/delivery-worker".into(), delivery: None,
            task_id: task.id.clone(), worker: worker.name.clone(), pr_number: 659, head_sha: head.into(),
            run_id: 33436155392, run_url: "https://github.test/runs/33436155392".into(),
            check_name: crate::ui::factory::daemon::runtime::ci_watch::REQUIRED_PR_LANE_CHECK.into(),
        };
        for _ in 0..2 {
            assert!(matches!(enqueue_pr_lane_failure_relay(&cas_dir, &failure), WorkerAttentionRelayOutcome::Persisted { .. }));
        }

        let returned = tasks.get(&task.id).unwrap();
        assert_eq!(returned.status, cas_types::TaskStatus::Open, "retired={retired}");
        assert_eq!(returned.assignee.as_deref(), Some("delivery-worker"));
        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("33436155392")).count(), 1, "{rows:?}");
        assert_eq!(rows.iter().filter(|row| row.target == "supervisor").count(), 1);
        let relaunch = crate::store::open_spawn_queue_store(&cas_dir).unwrap()
            .has_pending_spawn(&worker.name, Some("delivery-owner")).unwrap();
        assert_eq!(relaunch, retired);

        // A corrected head that goes red returns once more, once; the same
        // head re-parked and red again stays with the supervisor.
        let second = crate::ui::factory::daemon::runtime::ci_watch::PrLaneFailure {
            head_sha: "2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb".into(), run_id: 44436155392, ..failure.clone()
        };
        let repark = || {
            let mut parked = tasks.get(&task.id).unwrap();
            (parked.status, parked.deliverables.factory_branch_anchor) =
                (cas_types::TaskStatus::AwaitingMerge, Some(second.head_sha.clone()));
            tasks.update(&parked).unwrap();
        };
        repark();
        for _ in 0..2 {
            assert!(matches!(enqueue_pr_lane_failure_relay(&cas_dir, &second), WorkerAttentionRelayOutcome::Persisted { .. }));
        }
        assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::Open, "retired={retired}");
        let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(20).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains("44436155392")).count(), 1, "{rows:?}");
        repark();
        enqueue_pr_lane_failure_relay(&cas_dir, &second);
        assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::AwaitingMerge, "retired={retired}");
    }
}
