//! cas-ee9ab: a slow store never extends a daemon loop pass.
// Drives `cas_factory_runtime::factory::daemon::runtime::director_refresh` through hosts only this application installs.

use cas_observe::worker_liveness::Liveness;
use crate::ui::factory::daemon::runtime::director_refresh::tests::*;
use crate::store::{AgentStore, TaskStore, open_agent_store, open_prompt_queue_store};
use crate::ui::factory::daemon::mcp_hooks::mcp;
use crate::ui::factory::daemon::runtime::director_refresh::DirectorRefresh;
use crate::ui::factory::daemon::runtime::test_mcp_hooks::{LifecycleTransition, test_hooks};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

#[tokio::test]
async fn resumed_blocker_replay_does_not_claim_its_delivered_notice_was_lost_cas_25e1() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for case in ["same", "unseen", "claimed", "handoff", "occurrence", "actor", "status", "recipient", "session", "deadline"] {
        resumed_blocker_replay(&mut env, case).await;
    }
}

async fn resumed_blocker_replay(env: &mut crate::test_env_guard::TestEnvGuard, case: &str) {
    use cas_store::{DeliveryStage, PendingReason, SurfacingSource};
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&root);
    let name = daemon.app.supervisor_name().to_string();
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    env.set("CAS_AGENT_NAME", &name);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let core = test_hooks().core(root.clone());
    let agents = core.open_agent_store().unwrap();
    for (id, label, role) in [("lead-id", name.as_str(), AgentRole::Supervisor), ("worker-id", "worker", AgentRole::Worker)] {
        let mut agent = Agent::new_with_role(id.into(), label.into(), role);
        agent.factory_session = Some(daemon.session_name.clone());
        agents.register(&agent).unwrap();
    }
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = Task::new("cas-25e1-replay".into(), "worker hold".into());
    task.assignee = Some("worker-id".into());
    task.status = TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    task.status = TaskStatus::Blocked;
    let start = tasks.update(&task).unwrap();
    tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
        "reason": "Waiting for supervisor", "who": "worker-id", "when": start
    }})).unwrap();
    let push = |actor, old_status, occurrence: chrono::DateTime<chrono::Utc>| {
        core.push_task_lifecycle(&task.id, &task.title, old_status,
            TaskStatus::Blocked, actor, None, LifecycleTransition::Blocked, &occurrence.to_rfc3339())
    };
    let mut worker = agents.get("worker-id").unwrap();
    test_hooks().record_blocker_ask(&root, &worker, &task.id, "First question").unwrap();
    push("worker-id", TaskStatus::InProgress, start).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let original = queue.peek_all(10).unwrap().pop().unwrap();
    match case {
        "unseen" => {}
        "claimed" => queue.record_recipient_surfaced(original.id, &name, SurfacingSource::TransportClaimed).unwrap(),
        "handoff" => queue.record_recipient_transport_delivered(original.id, &name).unwrap(),
        _ => {
            let rendered = test_hooks().surface_factory_inbox(Some(&root), &cas_core::hooks::types::HookInput {
                session_id: "supervisor-turn".into(), agent_role: Some("supervisor".into()), ..Default::default()
            }).expect("the real turn hook injects the lifecycle body");
            assert!(rendered.contains(&original.prompt));
            assert_eq!(queue.recipient_receipt(original.id, &name).unwrap(), Some(SurfacingSource::HookSurfaced));
        }
    }

    test_hooks().record_blocker_ask(&root, &worker, &task.id, "Renewed question").unwrap();
    let mut lead = agents.get("lead-id").unwrap();
    if case == "recipient" {
        lead.name = "successor".into();
        agents.update(&lead).unwrap();
    } else if case == "session" {
        lead.factory_session = Some("successor-session".into());
        worker.factory_session = lead.factory_session.clone();
        agents.update(&lead).unwrap();
        agents.update(&worker).unwrap();
    }
    let occurrence = if case == "occurrence" { start + chrono::Duration::seconds(1) } else { start };
    let actor = if case == "actor" { "worker" } else { "worker-id" };
    let old_status = if case == "status" { TaskStatus::Open } else { TaskStatus::InProgress };
    push(actor, old_status, occurrence).unwrap();
    let renewed = queue.peek_all(10).unwrap().into_iter().find(|row| row.id > original.id).unwrap();
    let replay = if case == "deadline" {
        mcp().reconcile_blocked_task_alert(&root, &task.id, chrono::Utc::now() + chrono::Duration::minutes(10)).unwrap();
        queue.peek_all(10).unwrap().into_iter().find(|row| row.id > renewed.id).unwrap()
    } else {
        renewed
    };
    assert_eq!(cas_types::parse_lifecycle_envelope(&replay.prompt).unwrap().occurrence, occurrence, "{case}");
    assert_eq!(replay.target, lead.name, "{case}");
    assert_eq!(replay.factory_session, lead.factory_session, "{case}");

    // Resume clears the structured hold. A stale reconciler still holds the
    // old Blocked emission; its fallback event timestamp creates a new key.
    task.status = TaskStatus::Open;
    tasks.update(&task).unwrap();
    tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": null})).unwrap();
    push(actor, old_status, occurrence).unwrap();
    assert!(queue.peek_all(10).unwrap().iter().all(|row| row.id <= replay.id));
    if case != "same" {
        crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueStamp::UndeliveredRelay { notice: "stale blocker".into() }
            .apply(queue.as_ref(), replay.id, &replay.target).unwrap();
        assert_eq!(queue.message_delivery_report(replay.id).unwrap().unwrap().pending_reason,
            Some(PendingReason::UndeliveredLifecycleRelay), "{case}");
        assert!(queue.peek_all(10).unwrap().iter().any(|row| row.source == "delivery-watchdog" && row.target == replay.target), "{case}");
        return;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while queue.queued_prompt(replay.id).unwrap().unwrap().processed_at.is_none() {
            daemon.process_prompt_queue().await.unwrap();
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let replay_report = queue.message_delivery_report(replay.id).unwrap().unwrap();
    assert_eq!(replay_report.stage, DeliveryStage::Suppressed);
    assert_eq!(replay_report.delivered_at, None);
    assert_eq!(queue.queued_prompt(replay.id).unwrap().unwrap().acked_at, None);
    assert_eq!(queue.recipient_receipt(replay.id, &name).unwrap(), None);
    assert!(queue.list_undelivered_lifecycle_relays(10).unwrap().is_empty());
    assert_eq!(queue.undelivered_lifecycle_relay_count().unwrap(), 0);
    assert!(queue.peek_all(10).unwrap().iter().all(|row| row.source != "delivery-watchdog"));
    assert_eq!(queue.message_delivery_report(original.id).unwrap().unwrap().stage, DeliveryStage::Confirmed);

    // A genuinely new blocked transition still emits its own notice.
    task.status = TaskStatus::Blocked;
    tasks.update(&task).unwrap();
    tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
        "reason": "A different prerequisite", "who": "worker-id", "when": start + chrono::Duration::seconds(1)
    }})).unwrap();
    push("worker-id", TaskStatus::InProgress, start + chrono::Duration::seconds(1)).unwrap();
    assert_eq!(queue.peek_all(10).unwrap().len(), 1);
}

#[tokio::test]
async fn r1_approved_verdict_leaves_close_recovery_with_supervisor() {
    r1_verification_wait_wakes("verdict").await;
}

#[test]
fn recorded_dependency_owns_blocker_deadline_until_closed_cas_f8c7() {
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, Task, TaskStatus};
    // One state-transition table: only a recorded wait from this hold owns the
    // deadline; all its blockers must finish, including when an answer exists.
    for (case, edge_type, seconds, second_blocker, answered, terminal) in [
        ("recorded", DependencyType::Blocks, 1, false, false, TaskStatus::Closed),
        ("answered", DependencyType::Blocks, 1, false, true, TaskStatus::Closed),
        ("multiple", DependencyType::Blocks, 1, true, false, TaskStatus::Closed),
        ("cancelled", DependencyType::Blocks, 1, false, false, TaskStatus::Cancelled),
        ("older edge", DependencyType::Blocks, -1, false, false, TaskStatus::Closed),
        ("related", DependencyType::Related, 1, false, false, TaskStatus::Closed),
    ] {
        let fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
        let root = fixture.app.cas_dir().to_path_buf();
        let lead = Agent::new_with_role("lead-id".into(), fixture.app.supervisor_name().into(), AgentRole::Supervisor);
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&lead).unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task = tasks.get("cas-9efb-test").unwrap();
        let start = chrono::Utc::now();
        task.status = TaskStatus::Blocked;
        tasks.update(&task).unwrap();
        tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
            "reason": "Wait for the main-sync prerequisite", "who": "merge-w", "when": start
        }})).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        mcp().reconcile_blocked_task_alert(&root, &task.id, start).unwrap();
        assert_eq!(queue.peek_all(20).unwrap().len(), 1, "{case}: initial blocker reaches the supervisor");
        let mut dependency = Task::new("cas-f8c7-dep".into(), "main sync in flight".into());
        dependency.status = TaskStatus::InProgress;
        tasks.add(&dependency).unwrap();
        let mut edge = Dependency::new(task.id.clone(), dependency.id.clone(), edge_type);
        edge.created_at = start + chrono::Duration::seconds(seconds);
        tasks.add_dependency(&edge).unwrap();
        let mut other = Task::new("cas-f8c7-other".into(), "another prerequisite".into());
        if second_blocker {
            tasks.add(&other).unwrap();
            // Even an older, still-open blocker must finish before the wake.
            let mut older = Dependency::new(task.id.clone(), other.id.clone(), DependencyType::Blocks);
            older.created_at = start - chrono::Duration::seconds(1);
            tasks.add_dependency(&older).unwrap();
        }
        if answered {
            test_hooks().record_supervisor_answer(&root, &lead, &agents.get("merge-w").unwrap(), Some(&task.id), 42).unwrap();
        }
        let owns_wait = edge_type == DependencyType::Blocks && seconds >= 0;
        for minutes in [10, 20] {
            mcp().reconcile_blocked_task_alert(&root, &task.id, start + chrono::Duration::minutes(minutes)).unwrap();
            assert_eq!(queue.peek_all(20).unwrap().len(), if owns_wait { 1 } else { 2 },
                "{case}: only a new blocking edge owns the next wake");
        }
        dependency.status = terminal;
        tasks.update(&dependency).unwrap();
        if second_blocker {
            mcp().reconcile_blocked_task_alert(&root, &task.id, start + chrono::Duration::minutes(25)).unwrap();
            assert_eq!(queue.peek_all(20).unwrap().len(), 1, "{case}: one unresolved blocker still owns the wait");
            other.status = TaskStatus::Closed;
            tasks.update(&other).unwrap();
        }
        for _ in 0..3 {
            mcp().reconcile_blocked_task_alert(&root, &task.id, start + chrono::Duration::minutes(30)).unwrap();
        }
        let rows = queue.peek_all(20).unwrap();
        assert_eq!(rows.len(), 2, "{case}: exactly one follow-up");
        if owns_wait {
            let completed = rows.iter().find(|row| row.prompt.contains(&dependency.id)
                && row.prompt.contains(&terminal.to_string())).unwrap();
            assert!(cas_notices::provenance::is_lifecycle_wake_source(&completed.source), "{case}");
            assert!(!cas_factory_ops::answered_blocker::answered_blocker_alert(&root, completed), "{case}: a linked answer cannot withdraw completion at delivery");
        }
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Blocked, "{case}: preserve the explicit hold");
    }
}

#[tokio::test]
async fn r1_expired_dispatch_wakes_supervisor_once() {
    for release in ["deadline", "close-timeout", "sweep-before-close-timeout"] {
        r1_verification_wait_wakes(release).await;
    }
}

async fn r1_verification_wait_wakes(release: &str) {
    use cas_types::{Agent, AgentRole, TaskStatus};
    let mut fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
    let root = fixture.app.cas_dir().to_path_buf();
    let lead = Agent::new_with_role(
        "lead-id".into(),
        fixture.app.supervisor_name().into(),
        AgentRole::Supervisor,
    );
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&lead)
        .unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = tasks.get("cas-9efb-test").unwrap();
    // This wait exercises a repository-independent proof, not the merge fixture's selector.
    task.deliverables.work_target = None;
    tasks.update(&task).unwrap();
    let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
    let dispatch = cas_store::create_verification_dispatch(
        &root,
        "cas-9efb-test",
        "merge-w",
        &lead.id,
        deadline,
    )
    .unwrap();
    task.status = TaskStatus::Blocked;
    task.pending_verification = true;
    task.notes = format!(
        "[{}] 🚫 BLOCKER {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        test_hooks().verification_wait_note(&dispatch.id)
    );
    tasks.update(&task).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    test_hooks().emit_verification_dispatch_handoff(
        &root,
        queue.as_ref(),
        &dispatch.id,
        &task.id,
        &lead.id,
        deadline,
        "merge-w",
        None,
        None,
        None,
    )
    .unwrap();
    let core = test_hooks().core(root.clone());
    core.push_task_lifecycle(
        &task.id,
        &task.title,
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        "merge-w",
        None,
        LifecycleTransition::Blocked,
        &chrono::Utc::now().to_rfc3339(),
    )
    .unwrap();
    for _ in 0..3 {
        let idle = crate::ui::factory::director::DirectorEvent::WorkerIdle {
            worker: "merge-w".into(),
            active_task: None,
        };
        let mut inputs = fixture
            .app
            .delivery_request(std::slice::from_ref(&idle))
            .read(None);
        inputs.set_idle_liveness(
            [(
                "merge-w".into(),
                Some(crate::ui::factory::director::Observation {
                    state: Liveness::WaitingForInput,
                    evidence: "recorded task_complete".into(),
                }),
            )]
            .into(),
        );
        let (_, prompts, _) = fixture
            .app
            .revalidate_and_prompt_for_delivery_from(&[idle], inputs);
        assert!(prompts.is_empty());
        core.push_task_lifecycle(
            &task.id,
            &task.title,
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            "merge-w",
            None,
            LifecycleTransition::Blocked,
            &chrono::Utc::now().to_rfc3339(),
        )
        .unwrap();
    }
    let rows = queue.peek_all(20).unwrap();
    // pin: dispatch handoff is the only waking source during this owned episode.
    assert_eq!(
        queue.peek_for_targets(&[&lead.name, "supervisor"], lead.factory_session.as_deref(), 20).unwrap().len(),
        1,
        "the dispatch handoff is the sole wake while verification owns the next step"
    );
    assert_eq!(rows.len(), 2);
    mcp().reconcile_blocked_task_alert(&root, &task.id, deadline - chrono::Duration::seconds(1)).unwrap();
    assert_eq!(queue.peek_all(20).unwrap().len(), 2);
    if release == "verdict" {
        fixture._env.set("CAS_AGENT_ROLE", "supervisor");
        core.set_agent_id(lead.id.clone());
        let result = core.verification_add(
            rmcp::handler::server::wrapper::Parameters(
                serde_json::from_value(serde_json::json!({
                    "task_id": task.id,
                    "dispatch_id": dispatch.id,
                    "status": "approved",
                    "summary": "Review passed; supervisor owns close recovery."
                }))
                .unwrap(),
            ),
        ).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let rows = queue.peek_all(20).unwrap();
        assert_eq!(
            rows.iter().filter(|row| row.target == "merge-w").count(),
            0,
            "an approved verdict cannot ask the worker to re-close: {rows:?}"
        );
    }
    let released_at = if release != "verdict" {
        deadline + chrono::Duration::seconds(1)
    } else {
        chrono::Utc::now()
    };
    if release == "sweep-before-close-timeout" {
        crate::ui::factory::daemon::runtime::lifecycle::verification_dispatches::escalate_expired_verification_dispatches(
            &root, released_at,
        );
    }
    if release.contains("close-timeout") {
        // The close retry persists this transition before the daemon sees it.
        let timed_out = cas_store::timeout_verification_dispatch(&root, &task.id, released_at)
            .unwrap().unwrap();
        assert_eq!(timed_out.state, cas_types::VerificationDispatchState::TimedOut);
    }
    for _ in 0..3 {
        mcp().reconcile_blocked_task_alert(&root, &task.id, released_at).unwrap();
        crate::ui::factory::daemon::runtime::lifecycle::verification_dispatches::escalate_expired_verification_dispatches(
            &root,
            released_at,
        );
    }
    let rows = queue.peek_all(20).unwrap();
    assert_eq!(
        queue.peek_for_targets(&[&lead.name, "supervisor"], lead.factory_session.as_deref(), 20).unwrap().len(),
        2,
        "after the dispatch handoff, expiry or supervisor close recovery needs one wake: {rows:?}"
    );
    if release == "verdict" {
        let resolved_at = cas_store::get_latest_verification_dispatch(&root, &task.id)
            .unwrap().unwrap().resolved_at.unwrap();
        let close_deadline = resolved_at + chrono::Duration::minutes(5);
        mcp().reconcile_blocked_task_alert(&root, &task.id, close_deadline - chrono::Duration::seconds(1)).unwrap();
        assert_eq!(queue.peek_all(20).unwrap().len(), rows.len(),
            "approval gives the supervisor a bounded chance to complete recovery");
        for _ in 0..3 {
            mcp().reconcile_blocked_task_alert(&root, &task.id, close_deadline).unwrap();
            crate::ui::factory::daemon::runtime::lifecycle::verification_dispatches::escalate_expired_verification_dispatches(
                &root, close_deadline,
            );
        }
        let rows = queue.peek_all(20).unwrap();
        assert_eq!(queue.peek_for_targets(&[&lead.name, "supervisor"], lead.factory_session.as_deref(), 20).unwrap().len(), 3,
            "an unfinished supervisor recovery must escalate exactly once after its grace period: {rows:?}");
    }
}

#[tokio::test]
async fn b8916_owned_verification_block_is_a_non_waking_receipt() {
    use cas_types::{Agent, AgentRole, TaskStatus};
    for cause in ["owned", "foreign", "expired", "timed-out", "independent", "successor", "reminded"] {
        let mut fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
        let cas_dir = fixture.app.cas_dir().to_path_buf();
        let supervisor = Agent::new_with_role(
            "lead-id".into(),
            fixture.app.supervisor_name().into(),
            AgentRole::Supervisor,
        );
        crate::store::open_agent_store(&cas_dir)
            .unwrap()
            .register(&supervisor)
            .unwrap();
        if cause == "successor" {
            let mut successor = supervisor.clone();
            successor.id = "successor-id".into();
            successor.registered_at += chrono::Duration::seconds(1);
            crate::store::open_agent_store(&cas_dir)
                .unwrap()
                .register(&successor)
                .unwrap();
        }
        let dispatch = cas_store::create_verification_dispatch(
            &cas_dir,
            "cas-9efb-test",
            "merge-w",
            if cause == "foreign" {
                "other-lead"
            } else {
                "lead-id"
            },
            chrono::Utc::now()
                + chrono::Duration::minutes(if matches!(cause, "expired" | "timed-out") { -1 } else { 10 }),
        )
        .unwrap();
        if cause == "timed-out" {
            cas_store::timeout_verification_dispatch(&cas_dir, "cas-9efb-test", chrono::Utc::now()).unwrap();
        }
        let store = crate::store::open_task_store_local(&cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.status = TaskStatus::Blocked;
        task.notes = format!(
            "[{}] 🚫 BLOCKER Verification required: exact dispatch {} must record a verdict before close.",
            chrono::Utc::now().format("%Y-%m-%d %H:%M"),
            dispatch.id
        );
        store.update(&task).unwrap();
        if matches!(cause, "independent" | "reminded") {
            store.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
                "reason": "Operator must restore credentials", "who": "merge-w", "when": chrono::Utc::now()
            }})).unwrap();
        }
        if cause == "reminded" {
            // cas-d511: the worker named its own wake for this task.
            use cas_store::ReminderStore;
            let reminders = cas_store::SqliteReminderStore::open(&cas_dir).unwrap();
            reminders.init().unwrap();
            reminders.create_with_scope("merge-w", Some("merge-w"), "resume when cas-dd05 lands",
                cas_store::ReminderTriggerType::Event, None, Some("task_completed"), None, 3600,
                None, Some("merge-w"), false, Some("cas-9efb-test")).unwrap();
        }
        let event = crate::ui::factory::director::DirectorEvent::TaskBlocked {
            task_id: task.id,
            task_title: task.title,
            worker: "merge-w".into(),
        };
        let (_, prompts, _) = fixture
            .app
            .revalidate_and_prompt_for_delivery(std::slice::from_ref(&event));
        assert!(prompts.is_empty());
        let core = test_hooks().core(cas_dir.clone());
        core.push_task_lifecycle(
            "cas-9efb-test",
            "verification wait",
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            "merge-w",
            None,
            LifecycleTransition::Blocked,
            &chrono::Utc::now().to_rfc3339(),
        )
        .unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1);
        let owned = matches!(cause, "owned" | "expired" | "timed-out");
        // pin: owned dispatches use their handoff/expiry relay instead of a generic blocker wake.
        assert_eq!(
            cas_notices::provenance::is_lifecycle_wake_source(&rows[0].source),
            !owned,
            "{cause}: lifecycle routing must use the same sole-blocker classification"
        );
        let transport = queue.peek_for_targets(&[&supervisor.name], None, 10).unwrap();
        assert_eq!(transport.iter().any(|row| row.id == rows[0].id), !owned, "{cause}");
        if owned {
            assert!(queue.surface_for_recipient_within_budget(&supervisor.name, None,
                cas_store::HookDrain::Unseen, 10, 10000).unwrap().rows.is_empty());
            assert!(queue.surface_for_recipient_within_budget(&supervisor.name, None,
                cas_store::HookDrain::NoticeDigest, 10, 10000).unwrap().rows.is_empty());
        }
        for _ in 0..3 {
            mcp().reconcile_blocked_task_alert(&cas_dir, "cas-9efb-test", chrono::Utc::now()).unwrap();
        }
        assert_eq!(queue.peek_all(10).unwrap().len(), 1);
        for _ in 0..3 {
            mcp().reconcile_blocked_task_alert(
                &cas_dir,
                "cas-9efb-test",
                chrono::Utc::now() + chrono::Duration::minutes(20),
            )
            .unwrap();
        }
        assert_eq!(queue.peek_all(10).unwrap().len(), if owned || cause == "reminded" { 1 } else { 2 },
            "{cause}: a worker's own task reminder replaces the deadline escalation");
        if owned {
            for _ in 0..2 {
                mcp().reconcile_blocked_task_alert(&cas_dir, "cas-9efb-test",
                    dispatch.deadline_at + chrono::Duration::hours(24)).unwrap();
            }
            assert_eq!(queue.peek_all(10).unwrap().len(), 2,
                "{cause}: verification outside the expiry relay window gets one deadline alert");
            assert_eq!(queue.poll_named_for_recipient(&supervisor.name, None, &[rows[0].id])
                .unwrap().iter().map(|row| row.id).collect::<Vec<_>>(), vec![rows[0].id]);
        }
    }
}

#[tokio::test]
async fn answered_blocker_episode_retires_legacy_reply_or_decision_cas_9e1e() {
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use rmcp::handler::server::wrapper::Parameters;

    for decision in [false, true] {
        let mut fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
        fixture._env.set("CAS_AGENT_NAME", fixture.app.supervisor_name());
        let root = fixture.app.cas_dir().to_path_buf();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let lead = Agent::new_with_role("lead-id".into(), fixture.app.supervisor_name().into(), AgentRole::Supervisor);
        agents.register(&lead).unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task = tasks.get("cas-9efb-test").unwrap();
        let start = chrono::Utc::now();
        task.status = TaskStatus::Blocked;
        tasks.update(&task).unwrap();
        tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
            "reason": "Start refused after requested rebase", "who": "merge-w", "when": start
        }})).unwrap();
        let mut other = Task::new("cas-unrelated".into(), "Another task on the same worker".into());
        other.assignee = task.assignee.clone();
        other.status = TaskStatus::Blocked;
        tasks.add(&other).unwrap();
        tasks.patch_execution_state(&other.id, &serde_json::json!({"blocked_hold": {
            "reason": "Another question", "who": "merge-w", "when": start
        }})).unwrap();
        let service = test_hooks().service_for(&root, lead.id.clone());
        let worker_service = test_hooks().service_for(&root, "merge-w".into());
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        mcp().reconcile_blocked_task_alert(&root, &task.id, start).unwrap();
        let initial = queue.peek_all(30).unwrap().into_iter()
            .find(|row| cas_notices::provenance::is_lifecycle_wake_source(&row.source)).unwrap();
        let worker_note = worker_service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action": "notes", "id": task.id, "note_type": "decision",
            "notes": "The worker has picked a recovery approach."
        })).unwrap())).await.unwrap();
        assert!(!worker_note.is_error.unwrap_or(false), "{worker_note:?}");
        assert!(!cas_factory_ops::answered_blocker::answered_blocker_alert(&root, &initial), "a worker decision is not a supervisor answer");
        // Same recipient, wrong task: neither kind of answer may swallow this blocker.
        for id in [&other.id, &task.id] {
            let request = if decision {
                serde_json::json!({"action": "notes", "id": id, "note_type": "decision",
                    "notes": "The rebase is accepted; resume this task."})
            } else {
                serde_json::json!({"action": "message", "target": "merge-w", "task_id": id,
                    "summary": "Rebase accepted", "message": "The rebase is accepted; resume this task."})
            };
            let result = if decision {
                service.task(Parameters(serde_json::from_value(request).unwrap())).await.unwrap()
            } else {
                service.coordination(Parameters(serde_json::from_value(request).unwrap())).await.unwrap()
            };
            assert!(!result.is_error.unwrap_or(false), "{result:?}");
            assert_eq!(cas_factory_ops::answered_blocker::answered_blocker_alert(&root, &initial), id == &task.id,
                "only an answer to this task retires its queued wake (decision={decision})");
        }
        let count = queue.peek_all(100).unwrap().len();
        for minutes in 6..=26 {
            mcp().reconcile_blocked_task_alert(&root, &task.id, start + chrono::Duration::minutes(minutes)).unwrap();
        }
        assert_eq!(queue.peek_all(100).unwrap().len(), count, "answered episode must not escalate");
        // A different question re-arms the same hold without waiting for a status write.
        let question = worker_service.coordination(Parameters(serde_json::from_value(serde_json::json!({
            "action": "message", "target": "supervisor", "task_id": task.id, "blocker": true,
            "summary": "New blocker", "message": "A new credential is required."
        })).unwrap())).await.unwrap();
        assert!(!question.is_error.unwrap_or(false), "{question:?}");
        assert!(!cas_factory_ops::answered_blocker::answered_blocker_alert(&root, &initial));
        let before = queue.peek_all(100).unwrap().len();
        let next_start = test_hooks().read_hold(tasks.as_ref(), &task.id).unwrap().unwrap().when;
        for minutes in [0, 4] {
            mcp().reconcile_blocked_task_alert(&root, &task.id, next_start + chrono::Duration::minutes(minutes)).unwrap();
            assert_eq!(queue.peek_all(100).unwrap().len(), before + 1, "new question gets its own deadline");
        }
        for minutes in [5, 6, 7] {
            mcp().reconcile_blocked_task_alert(&root, &task.id, next_start + chrono::Duration::minutes(minutes)).unwrap();
        }
        assert_eq!(queue.peek_all(100).unwrap().len(), before + 2,
            "one initial notice and one deadline escalation for the new question");
        for status in [TaskStatus::AwaitingMerge, TaskStatus::Closed] {
            task.status = status;
            tasks.update(&task).unwrap();
            mcp().reconcile_blocked_task_alert(&root, &task.id, start + chrono::Duration::minutes(30)).unwrap();
            assert_eq!(queue.peek_all(100).unwrap().len(), before + 2, "terminal episode stays retired");
        }
    }
}

#[tokio::test]
async fn answered_blocker_stays_quiet_across_verifier_reject_and_reblock_cas_4e8e() {
    use cas_types::{Agent, AgentRole, TaskStatus, Verification, VerificationStatus};
    use rmcp::handler::server::wrapper::Parameters;
    let mut fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
    // Explicit reply validation recognizes the supervisor's registered name
    // through its normal factory environment as well as the logical alias.
    fixture._env.set("CAS_AGENT_NAME", fixture.app.supervisor_name());
    let root = fixture.app.cas_dir().to_path_buf();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let lead = Agent::new_with_role("lead-id".into(), fixture.app.supervisor_name().into(), AgentRole::Supervisor);
    agents.register(&lead).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = tasks.get("cas-9efb-test").unwrap();
    let block = |task: &mut cas_types::Task, reason: &str| {
        task.status = TaskStatus::Blocked;
        tasks.update(task).unwrap();
        tasks.patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": {
            "reason": reason, "who": "merge-w", "when": chrono::Utc::now()
        }})).unwrap();
    };
    block(&mut task, "Awaiting operator decision");
    let core = test_hooks().core(root.clone());
    core.set_agent_id(lead.id.clone());
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    core.push_task_lifecycle(&task.id, &task.title, TaskStatus::InProgress, TaskStatus::Blocked,
        "merge-w", None, LifecycleTransition::Blocked, &chrono::Utc::now().to_rfc3339()).unwrap();
    assert!(queue.peek_all(20).unwrap().iter().any(|row| cas_notices::provenance::is_lifecycle_wake_source(&row.source)),
        "an unanswered blocker must still wake its supervisor");
    let service = core.service();
    let worker_service = test_hooks().service_for(&root, "merge-w".into());
    let ask = worker_service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "task_id": task.id, "blocker": true,
        "summary": "Operator decision needed", "message": "Which option should I implement?"
    })).unwrap())).await.unwrap();
    assert!(!ask.is_error.unwrap_or(false), "{ask:?}");
    let blocker_id = queue.peek_all(30).unwrap().into_iter()
        .find(|row| crate::prompt_revalidation::parse_blocker_envelope(&row.prompt).is_some()).unwrap().id;
    let status = worker_service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "task_id": task.id,
        "summary": "Progress", "message": "The completed checks are recorded."
    })).unwrap())).await.unwrap();
    assert!(!status.is_error.unwrap_or(false), "{status:?}");
    let status_id = queue.peek_all(30).unwrap().into_iter()
        .filter(|row| row.source == "merge-w").max_by_key(|row| row.id).unwrap().id;
    // Neither a typed status ping nor a reply to ordinary status owns the blocker.
    for reply_to in [None, Some(status_id)] {
        let ping = service.coordination(Parameters(serde_json::from_value(serde_json::json!({
            "action": "message", "target": "merge-w", "task_id": task.id, "in_reply_to": reply_to,
            "kind": "status",
            "summary": "Status query", "message": "Are your checks complete?"
        })).unwrap())).await.unwrap();
        assert!(!ping.is_error.unwrap_or(false), "{ping:?}");
        let event = crate::ui::factory::director::DirectorEvent::TaskBlocked {
            task_id: task.id.clone(), task_title: task.title.clone(), worker: "merge-w".into(),
        };
        assert_eq!(fixture.app.revalidate_and_prompt_for_delivery(&[event]).0.len(), 1,
            "an unrelated supervisor message must leave the blocker armed (reply_to={reply_to:?})");
    }
    let answered = service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "merge-w",
        "in_reply_to": blocker_id, "summary": "Decision relayed", "message": "I relayed your question to the operator; wait for their decision."
    })).unwrap())).await.unwrap();
    assert!(!answered.is_error.unwrap_or(false), "{answered:?}");
    let before_answer = queue.peek_all(20).unwrap().into_iter()
        .find(|row| cas_notices::provenance::is_lifecycle_wake_source(&row.source)).unwrap();
    assert!(crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
        &root, queue.as_ref(), Some(tasks.as_ref()), &agents.list(None).unwrap(), &before_answer,
    ).answered_blocker, "already-queued blocker wake must also be withdrawn after the answer");
    let idle_id = queue.enqueue_urgent_with_outcome(
        "lifecycle-wake:worker-attention:42", fixture.app.supervisor_name(),
        "<worker-attention kind=\"worker_idle\" worker=\"merge-w\" notification_id=\"42\">Idle episode restarted</worker-attention>",
        None, None, None, false, Some(&cas_store::QueueOrigin::Daemon),
    ).unwrap().id();
    let idle_row = queue.peek_all(30).unwrap().into_iter().find(|row| row.id == idle_id).unwrap();
    assert!(crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
        &root, queue.as_ref(), Some(tasks.as_ref()), &agents.list(None).unwrap(), &idle_row,
    ).answered_blocker);
    for row in queue.peek_all(30).unwrap() {
        if row.id != before_answer.id && row.id != idle_id { queue.mark_processed(row.id).unwrap(); }
    }
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&root);
    std::mem::swap(&mut daemon.app, &mut fixture.app);
    daemon.process_prompt_queue().await.unwrap();
    assert!(daemon.finish_shutdown_writes(crate::ui::factory::daemon::runtime::store_worker::global(), Duration::from_secs(10)));
    for id in [before_answer.id, idle_id] {
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        assert!(report.delivered_at.is_none());
        if id == before_answer.id {
            // pin: an outstanding blocker wake is parked after its explicit answer.
            assert!(report.pending_detail.is_some());
        }
    }
    let digest = queue.surface_for_recipient_within_budget(
        fixture.app.supervisor_name(), None, cas_store::HookDrain::NoticeDigest, 30, 0,
    ).unwrap().rows;
    assert!(digest.is_empty());
    let explicit = queue.poll_named_for_recipient(fixture.app.supervisor_name(), None, &[idle_id]).unwrap();
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0].prompt, idle_row.prompt);
    assert_eq!(queue.peek_all(30).unwrap().into_iter().find(|row| row.id == before_answer.id).unwrap().prompt,
        before_answer.prompt);
    // Release the held lifecycle alert after the worker resumes: it must be
    // retired as stale, never transported as a fresh blocked notification.
    task.status = TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    queue.park_for_busy_recipient(before_answer.id, None,
        chrono::Utc::now() - chrono::Duration::seconds(1)).unwrap();
    daemon.process_prompt_queue().await.unwrap();
    assert!(daemon.finish_shutdown_writes(crate::ui::factory::daemon::runtime::store_worker::global(), Duration::from_secs(10)));
    let retired = queue.message_delivery_report(before_answer.id).unwrap().unwrap();
    assert!(retired.delivered_at.is_none(), "a stale held blocker must never be transported");
    assert!(!queue.peek_all(30).unwrap().iter().any(|row| row.id == before_answer.id),
        "a held blocker must leave the pending queue once the task leaves Blocked: {retired:?}");
    block(&mut task, "Awaiting operator decision");
    std::mem::swap(&mut daemon.app, &mut fixture.app);

    for rejected in [false, true] {
        if rejected {
            let mut verdict = Verification::new(task.id.clone(), "reviewer".into());
            verdict.status = VerificationStatus::Rejected;
            verdict.summary = "Operator decision remains outstanding; re-open to finish after the answer.".into();
            let mut warning = cas_types::VerificationIssue::new("src/late.rs".into(), "race".into(), "stale read ".repeat(100));
            warning.severity = cas_types::IssueSeverity::Warning;
            warning.line = Some(77);
            verdict.issues = vec![warning];
            core.return_rejected_merged_delivery(&task.id, &verdict);
            // Every finding reaches the worker in full, warnings included (GH #2969).
            assert!(queue.peek_all(30).unwrap().iter().any(|row| row.target == "merge-w"
                && row.prompt.contains(&serde_json::to_string(&verdict.issues).unwrap())));
            task = tasks.get(&task.id).unwrap();
            assert_eq!(task.status, TaskStatus::Open);
            task.status = TaskStatus::InProgress;
            tasks.update(&task).unwrap();
            block(&mut task, "Awaiting operator decision");
        }
        let events = [
            crate::ui::factory::director::DirectorEvent::WorkerIdle { worker: "merge-w".into(), active_task: None },
            crate::ui::factory::director::DirectorEvent::TaskBlocked {
                task_id: task.id.clone(), task_title: task.title.clone(), worker: "merge-w".into(),
            },
        ];
        let (current, prompts, _) = fixture.app.revalidate_and_prompt_for_delivery(&events);
        assert!(current.is_empty() && prompts.is_empty(),
            "answered blocker must suppress idle and director-blocked wakes (rejected={rejected}): {prompts:?}");
        for row in queue.peek_all(30).unwrap() { queue.mark_processed(row.id).unwrap(); }
        core.push_task_lifecycle(&task.id, &task.title, TaskStatus::InProgress, TaskStatus::Blocked,
            "merge-w", None, LifecycleTransition::Blocked, &chrono::Utc::now().to_rfc3339()).unwrap();
        let rows = queue.peek_all(30).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(cas_notices::provenance::is_lifecycle_wake_source(&rows[0].source));
        assert!(crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
            &root, queue.as_ref(), Some(tasks.as_ref()), &agents.list(None).unwrap(), &rows[0],
        ).answered_blocker);
    }
    let asked = worker_service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "task_id": task.id, "blocker": true,
        "summary": "New operator question", "message": "The operator must now decide a different question."
    })).unwrap())).await.unwrap();
    assert!(!asked.is_error.unwrap_or(false), "{asked:?}");
    let event = crate::ui::factory::director::DirectorEvent::TaskBlocked {
        task_id: task.id.clone(), task_title: task.title.clone(), worker: "merge-w".into(),
    };
    let (events, prompts, _) = fixture.app.revalidate_and_prompt_for_delivery(&[event]);
    assert_eq!(events.len(), 1);
    assert!(prompts.is_empty());
    let answered_again = service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "merge-w", "task_id": task.id,
        "kind": "answer", "summary": "New question relayed", "message": "I also relayed your new question; wait for that answer."
    })).unwrap())).await.unwrap();
    assert!(!answered_again.is_error.unwrap_or(false), "{answered_again:?}");
    let reply_id = queue.peek_all(30).unwrap().into_iter()
        .filter(|row| row.source == "supervisor" && row.target == "merge-w")
        .max_by_key(|row| row.id).unwrap().id;
    let repeated = worker_service.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "task_id": task.id, "blocker": true,
        "in_reply_to": reply_id, "summary": "Same pending question",
        "message": "The operator must now decide a different question."
    })).unwrap())).await.unwrap();
    assert!(!repeated.is_error.unwrap_or(false), "{repeated:?}");
    let event = crate::ui::factory::director::DirectorEvent::TaskBlocked {
        task_id: task.id.clone(), task_title: task.title.clone(), worker: "merge-w".into(),
    };
    assert!(fixture.app.revalidate_and_prompt_for_delivery(&[event]).1.is_empty());
    // A different hold is a new question even on the same task and assignee.
    block(&mut task, "Credentials are now missing");
    let event = crate::ui::factory::director::DirectorEvent::TaskBlocked {
        task_id: task.id.clone(), task_title: task.title.clone(), worker: "merge-w".into(),
    };
    let (events, prompts, _) = fixture.app.revalidate_and_prompt_for_delivery(&[event]);
    assert_eq!(events.len(), 1);
    assert!(prompts.is_empty());
    let opened = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action": "update", "id": task.id, "status": "open"
    })).unwrap())).await.unwrap();
    assert!(!opened.is_error.unwrap_or(false), "{opened:?}");
    assert!(tasks.get_execution_state(&task.id).unwrap().unwrap().get("answered_blocker").is_none());
}

// a6be40dba / 1ecb22e52 deliberately replace direct green Teams/PTY
// fallbacks with one durable readiness episode. Reproduce the original race
// after the real batch check, then drive that queue through its final live read.
#[tokio::test]
async fn cas_91bab_merge_after_batch_check_never_reaches_teammate_inbox() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{attach_supervisor_pty, fixture_child, teams_messages};
    if !fixture_child("factory_app_tests::director_refresh::cas_91bab_merge_after_batch_check_never_reaches_teammate_inbox") {
        return;
    }
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        for outcome in ["live", "merged", "declined"] {
            let mut fixture = crate::ui::factory::app::merge_alert_tests::Fixture::new();
            let cas_dir = fixture.app.cas_dir().to_path_buf();
            let root = cas_dir.parent().unwrap();
            fixture.app.set_supervisor_cli_for_test(cli);
            let (_, mut prompts, _) = fixture.app.revalidate_and_prompt_for_delivery(
                std::slice::from_ref(&fixture.event),
            );
            assert_eq!(prompts.len(), 1);
            let mut daemon = daemon_on_lanes(&cas_dir);
            std::mem::swap(&mut daemon.app, &mut fixture.app);
            fixture._env.set("CAS_FACTORY_SESSION", &daemon.session_name);
            attach_supervisor_pty(&mut daemon, root, cli, true).await;

            assert!(prompts[0].is_merge_ready());
            let expected_text = prompts[0].text.lines().next().unwrap().to_string();
            assert_eq!(daemon.app.deliverability_request().read(None, &mut prompts), vec![true],
                "the merge must be genuinely outstanding at the batch check");
            let mut refresh = DirectorRefresh::new();
            refresh.start_deliverability_check(
                &daemon.app, &mut daemon.queue_jobs, prompts,
                vec![fixture.event.clone()], Instant::now(),
            ).unwrap();
            let batch = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(batch) = refresh.take_deliverability(&mut daemon.queue_jobs).pop() {
                        break batch;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.expect("batch recheck must finish");
            assert!(batch.prompts[0].1);

            // The target/task changes only after the successful async verdict.
            match outcome {
                "merged" => fixture.advance_target(true),
                "declined" => {
                    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
                    let mut task = tasks.get("cas-9efb-test").unwrap();
                    task.deliverables.decline_factory_branch_anchor();
                    task.status = cas_types::TaskStatus::Open;
                    tasks.update(&task).unwrap();
                }
                _ => {}
            }
            let writer = crate::ui::factory::daemon::runtime::store_worker::global();
            daemon.inject_rechecked_batch(batch, writer).await;
            assert!(writer.wait_idle(Duration::from_secs(10)));
            let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
            let rows = queue.peek_all(10).unwrap();
            assert_eq!(rows.len(), 1, "one durable readiness episode: {cli:?}/{outcome}");
            let id = rows[0].id;
            assert!(rows[0].prompt.contains(&expected_text));
            assert!(teams_messages(&daemon).is_empty(), "green readiness uses the queue");
            // cas-7aca: the live demand is typed as its one-line wake.
            let wake = format!("(msg {id})");

            let completed = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    daemon.process_prompt_queue().await.unwrap();
                    let report = queue.message_delivery_report(id).unwrap().unwrap();
                    let written = std::fs::read_to_string(root.join("input")).unwrap();
                    if outcome == "live" {
                        if report.delivered_at.is_some() && written.contains(&wake)
                            && written.ends_with('\r') && !daemon.app.mux.has_pending_injects()
                        {
                            break (report, written);
                        }
                    } else if report.pending_reason == Some(cas_store::PendingReason::SupersededStale) {
                        break (report, written);
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap_or_else(|_| panic!("queue did not settle: {cli:?}/{outcome}: {:?}",
                queue.message_delivery_report(id).unwrap()));
            let (report, written) = completed;
            assert_eq!(report.delivered_at.is_some(), outcome == "live", "{cli:?}/{outcome}: {report:?}");
            assert_eq!(written.matches(&wake).count(), usize::from(outcome == "live"),
                "only the live merge demand may reach the actual supervisor consumer: {cli:?}/{outcome}: {written:?}");
            assert!(report.confirmed_at.is_none(), "transport is not an observed model turn");
            assert!(teams_messages(&daemon).is_empty(), "no duplicate teammate body");
            assert!(daemon.finish_shutdown_writes(writer, Duration::from_secs(10)));
        }
    }
}
