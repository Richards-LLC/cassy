use super::declared_system_b_merge_target;

/// GH #421: the MCP task surface writes WorkTarget, not the old
/// `epic.branch` field. A branchless parent must therefore merge through
/// its declared target instead of demanding an unwriteable legacy field.
#[test]
fn declared_merge_target_uses_work_targets_before_legacy_branch_cas_0f97() {
    let mut task = cas_types::Task::new("cas-child".into(), "child".into());
    let mut epic = cas_types::Task::new("cas-epic".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-lane".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "epic/declared-lane".into(),
    });
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "release/task-lane".into(),
    });

    assert_eq!(
        declared_system_b_merge_target(&task, Some(&epic), "cas-child")
            .expect("task WorkTarget is merge authority")
            .branch,
        "release/task-lane"
    );

    task.deliverables.work_target = None;
    assert_eq!(
        declared_system_b_merge_target(&task, Some(&epic), "cas-child")
            .expect("recorded epic branch outranks epic WorkTarget")
            .branch,
        "epic/live-lane"
    );

    epic.branch = None;
    let resolved = declared_system_b_merge_target(&task, Some(&epic), "cas-child")
        .expect("branchless epic WorkTarget must replace the legacy field");
    assert_eq!(resolved.branch, "epic/declared-lane");
}

/// GH #1216 (cas-cf8e0): an epic created with target_branch=epic/x
/// records epic/x as both its branch and its WorkTarget, and its child
/// inherits it. worktree_merge must land on epic/x, as the epic's lane.
#[test]
fn declared_merge_target_for_an_adopted_explicit_epic_lane_gh_1216() {
    let lane = cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "epic/violet-log-hygiene".into(),
    };
    let mut epic = cas_types::Task::new("cas-c3da".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/violet-log-hygiene".into());
    epic.deliverables.work_target = Some(lane.clone());
    let mut child = cas_types::Task::new("cas-c3da-child".into(), "child".into());
    child.deliverables.work_target = Some(lane);

    let resolved = declared_system_b_merge_target(&child, Some(&epic), &child.id)
        .expect("the adopted lane resolves");
    assert_eq!(resolved.branch, "epic/violet-log-hygiene");
    assert!(resolved.epic_lane, "{}", resolved.reason);
    assert!(!resolved.trunk_fallback);
}

#[test]
fn declared_merge_target_moves_duplicate_child_default_to_live_epic_lane_cas_d22d() {
    let mut epic = cas_types::Task::new("cas-d22d-epic".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-lane".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });

    let mut child = cas_types::Task::new("cas-d22d-child".into(), "child".into());
    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    let resolved = declared_system_b_merge_target(&child, Some(&epic), &child.id)
        .expect("duplicate epic default must resolve through the live epic lane");
    assert_eq!(resolved.branch, "epic/live-lane");
    assert!(!resolved.trunk_fallback);

    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "release/operator-selected".into(),
    });
    assert_eq!(
        declared_system_b_merge_target(&child, Some(&epic), &child.id)
            .expect("distinct child target remains authoritative")
            .branch,
        "release/operator-selected"
    );
}
