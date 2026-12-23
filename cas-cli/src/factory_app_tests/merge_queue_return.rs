//! An ejection from the merge queue after a delivery was rejected twice.
// Drives `cas_factory_runtime::factory::daemon::runtime::lifecycle::merge_queue_return_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::lifecycle::*;
use cas_types::{Agent, AgentRole};
use crate::store::{AgentStore, TaskStore, open_agent_store, open_prompt_queue_store};
use crate::ui::factory::daemon::runtime::lifecycle::attention_relays::WorkerAttentionRelayOutcome;
use crate::ui::factory::daemon::runtime::lifecycle::delivery_ci::{MergeQueueExit, enqueue_merge_queue_ejection_relay};
use crate::ui::factory::daemon::runtime::lifecycle::worker_attention_tests::{record_bound_rejection, record_bound_verdict, register_supervisor};
use std::io::{Read, Write};

#[tokio::test]
async fn late_listed_merge_queue_run_still_returns_task_for_repair_cas_738f() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "late-queue-run");
    let cas_dir = crate::store::init_cas_dir(env.home()).unwrap();
    register_supervisor(&cas_dir, "late-queue-run");
    let mut worker = Agent::new_with_role("worker-id".into(), "late-worker".into(), AgentRole::Worker);
    worker.factory_session = Some("late-queue-run".into());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
    let task_store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-late-run".into(), "parked delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some("late-worker".into());
    let head_sha = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
    task.deliverables.factory_branch_anchor = Some(head_sha.into());
    task_store.add(&task).unwrap();
    let eject = |run| enqueue_merge_queue_ejection_relay(
        &cas_dir, "cas-late-run", "late-worker", 556, run,
        "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
        MergeQueueExit { head_sha, group_mate_failed: false },
    );
    let first = eject(None);
    assert!(matches!(first, WorkerAttentionRelayOutcome::Persisted { .. }));
    assert_eq!(task_store.get("cas-late-run").unwrap().status, cas_types::TaskStatus::AwaitingMerge);
    record_bound_rejection(&cas_dir, &task.id, "ver-first");
    record_bound_rejection(&cas_dir, &task.id, "ver-second");
    let review = lifecycle_test_hooks().publish_test_review(
        &cas_dir, &task.id, "supervisor-id",
    ).await;
    // A delivery enters the queue on an approval, which settles its rejections.
    record_bound_verdict(&cas_dir, &task.id, "ver-approved", cas_types::VerificationStatus::Approved);

    let late = eject(Some(601));
    assert_eq!(task_store.get(&task.id).unwrap().status, cas_types::TaskStatus::Open);
    let WorkerAttentionRelayOutcome::Persisted { notification_id } = late else { panic!("{late:?}") };
    assert_ne!(late, first);
    assert_eq!(eject(Some(601)), late);
    let repaired = task_store.get(&task.id).unwrap();
    assert_eq!(repaired.notes.matches(&format!("merge-queue-repair run=601 head={head_sha}")).count(), 1);
    let rows = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
    assert_eq!(rows.iter().filter(|row| row.target == "supervisor"
        && row.prompt.contains(&format!("notification_id=\"{notification_id}\""))).count(), 1);
    assert_eq!(rows.iter().filter(|row| row.target == worker.name && row.prompt.contains(&review)).count(), 1);
    assert_eq!(rows.len(), 4);
}

/// The approval that let the delivery into the queue settles its two
/// rejections, so an ejection returns it. A rejection recorded after that
/// approval owes the supervisor's ruling: only the supervisor hears of it.
#[test]
fn merge_queue_ejection_after_repeat_rejection_returns_worker_cas_09b9() {
    use cas_types::{TaskStatus, VerificationStatus::{Approved, Rejected}};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "repeat-review-ejection");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    register_supervisor(&root, "repeat-review-ejection");
    let tasks = crate::store::open_task_store_cached(&root).unwrap();
    let head_sha = "1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa";
    for (case, verdicts, status) in [
        ("settled", [Rejected, Rejected, Approved], TaskStatus::Open),
        ("owed", [Rejected, Approved, Rejected], TaskStatus::AwaitingMerge),
    ] {
        let mut worker = Agent::new_with_role(format!("{case}-id"), format!("{case}-worker"), AgentRole::Worker);
        worker.factory_session = Some("repeat-review-ejection".into());
        crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
        let mut task = cas_types::Task::new(format!("cas-2373-{case}"), "Parked delivery".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some(worker.name.clone());
        task.deliverables.factory_branch_anchor = Some(head_sha.into());
        tasks.add(&task).unwrap();
        for (round, verdict) in verdicts.into_iter().enumerate() {
            record_bound_verdict(&root, &task.id, &format!("ver-{case}-{round}"), verdict);
        }

        let outcome = enqueue_merge_queue_ejection_relay(
            &root, &task.id, &worker.name, 556, Some(601),
            "queue-exit:2026-11-05T23:30:00Z", Some("Fast Validation"),
            MergeQueueExit { head_sha, group_mate_failed: false },
        );
        assert!(matches!(outcome, WorkerAttentionRelayOutcome::Persisted { .. }), "{case}");
        assert_eq!(tasks.get(&task.id).unwrap().status, status, "{case}");
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        let held = status == TaskStatus::AwaitingMerge;
        assert_eq!(rows.iter().any(|row| row.target == worker.name), !held, "{case}: {rows:?}");
        let notices: Vec<_> = rows.iter().filter(|row| row.target == "supervisor" && row.prompt.contains(&task.id)).collect();
        assert_eq!(notices.len(), 1, "{case}: {rows:?}");
        assert_eq!(notices[0].prompt.contains("G-172"), held, "{case}: {}", notices[0].prompt);
    }
}
