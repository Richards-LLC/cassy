//! `factory_autostaff` through the `cas` application: a pass spawns through
//! the host's spawner, and the morning report through its operator reply.


use cas_types::{TaskStatus, TaskType};

use crate::factory_autostaff::*;
pub(super) use crate::mcp::test_fixtures::factory_autostaff::*;
use crate::mcp::test_fixtures::factory_autostaff::fixture;

/// The overnight incident: capacity sat idle while eligible bugs waited.
/// AC1-3: disabled spawns nothing; enabled fills exactly the free slots with
/// the highest-priority eligible tasks, then waits until a slot frees;
/// ineligible tasks are never staffed.
#[tokio::test]
async fn autostaff_fills_free_slots_with_eligible_tasks_only() {
    let fx = fixture();
    fx.live_worker("busy-worker");
    fx.task("cas-p1-old", 1, |_| {});
    fx.task("cas-p0", 0, |_| {});
    fx.task("cas-p1-new", 1, |_| {});
    fx.task("cas-p1-newer", 1, |_| {});
    fx.task("cas-p1-newest", 1, |_| {});
    fx.task("cas-p2", 2, |_| {});
    fx.task("cas-no-issue", 0, |task| task.description = "No citation".into());
    fx.task("cas-epic-target", 0, |task| {
        task.deliverables.work_target.as_mut().unwrap().target_branch = "epic/cas-old".into();
    });
    fx.task("cas-no-target", 0, |task| task.deliverables.work_target = None);
    fx.task("cas-blocked", 0, |task| task.status = TaskStatus::Blocked);
    fx.task("cas-feature", 0, |task| task.task_type = TaskType::Feature);
    // S2: open unassigned task awaiting a supervisor decision must be skipped by autostaff.
    fx.task("cas-decision-wait", 0, |task| {
        task.notes = "[2026-06-01 12:00] 🚫 BLOCKER Needs supervisor ruling before starting".into();
    });
    // S8: open task with a live lease held by busy-worker must not be staffed;
    // an open unassigned task whose lease expired without reclaim remains claimable.
    fx.task("cas-live-leased", 0, |_| {});
    let agents = crate::store::open_agent_store(&fx.root).unwrap();
    assert!(agents.try_claim("cas-live-leased", "busy-worker-id", 1800, None).unwrap().is_success());

    fx.policy(false, 3);
    assert!(staff_pass(&fx.root, SESSION).await.is_empty());
    assert!(fx.queued_tasks().is_empty());

    fx.policy(true, 3);
    let decisions = staff_pass(&fx.root, SESSION).await;
    assert_eq!(
        decisions,
        vec![
            Decision::Spawned { task_id: "cas-p0".into() },
            Decision::Spawned { task_id: "cas-p1-old".into() },
        ]
    );
    assert_eq!(fx.queued_tasks(), ["cas-p0", "cas-p1-old"]);
    assert_eq!(fx.supervisor_receipts(), 2);

    let decisions = staff_pass(&fx.root, SESSION).await;
    assert!(matches!(decisions[..], [Decision::Full { live: 1, booting: 2, cap: 3 }]), "{decisions:?}");

    // One spawn dies before registering: its slot is refilled once.
    let queue = crate::store::open_spawn_queue_store(&fx.root).unwrap();
    let failed = queue.recent_spawn_lifecycle(SESSION, 50).unwrap()[0].id;
    queue
        .record_spawn_state(failed, cas_store::SpawnLifecycleState::Failed, None, Some("pane died"))
        .unwrap();
    let decisions = staff_pass(&fx.root, SESSION).await;
    assert_eq!(decisions, vec![Decision::Spawned { task_id: "cas-p1-new".into() }]);
    assert_eq!(fx.queued_tasks(), ["cas-p0", "cas-p1-new", "cas-p1-old"]);
}
