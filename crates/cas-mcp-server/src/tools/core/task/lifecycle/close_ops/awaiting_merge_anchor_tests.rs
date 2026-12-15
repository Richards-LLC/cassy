use super::*;
use cas_store::TaskStore;
use chrono::TimeZone;

#[test]
fn retried_awaiting_merge_close_advances_anchor_and_keeps_audit_history() {
    let mut task = Task::new("cas-ab57".to_string(), "anchor retry".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some("first-tip".to_string());
    task.deliverables.parked_branch = Some("factory/worker".to_string());
    task.notes = "initial park".to_string();
    let now = chrono::Utc
        .with_ymd_and_hms(2026, 9, 8, 14, 0, 0)
        .single()
        .expect("fixed timestamp");

    let audit = CasCore::apply_awaiting_merge_anchor_advance(&mut task, "second-tip", now, None, None)
        .expect("a pushed tip advances the parked anchor");

    assert_eq!(
        task.deliverables.factory_branch_anchor.as_deref(),
        Some("second-tip")
    );
    assert_eq!(
        task.deliverables.parked_branch.as_deref(),
        Some("factory/worker"),
        "the recovery branch name remains tied to the original park"
    );
    assert!(audit.contains("advanced from `first-tip` to `second-tip`"));
    assert!(task.notes.contains("initial park"));
    assert!(task.notes.contains("first-tip"));
    assert!(task.notes.contains("second-tip"));
    assert_eq!(task.updated_at, now);

    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(&mut task, "second-tip", now, None, None)
            .is_none(),
        "repeating close at the same tip is idempotent"
    );
}

#[test]
fn anchor_advance_ignores_non_awaiting_merge_tasks() {
    let mut in_progress = Task::new("cas-ab57".to_string(), "active".to_string());
    in_progress.status = TaskStatus::InProgress;
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut in_progress,
            "new-tip",
            chrono::Utc::now(),
            None,
            None,
        )
        .is_none()
    );
}

#[test]
fn parked_task_does_not_claim_branch_tip_owned_by_next_task() {
    for next_status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let mut parked = Task::new("cas-task-a".to_string(), "parked A".to_string());
        parked.status = TaskStatus::AwaitingMerge;
        parked.assignee = Some("worker".to_string());
        parked.deliverables.factory_branch_anchor = Some("task-a-tip".to_string());
        let mut next = Task::new("cas-task-b".to_string(), "next B".to_string());
        next.status = next_status;
        next.assignee = Some("worker".to_string());
        next.deliverables.factory_branch_anchor = Some("task-b-tip".to_string());
        let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone(), next]);
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);

        core.advance_awaiting_merge_anchor(
            &store,
            &parked,
            temp.path(),
            "main",
            Some("task-b-tip"),
        ).unwrap();
        assert_eq!(
            store.get(&parked.id).unwrap().deliverables.factory_branch_anchor,
            Some("task-a-tip".to_string()),
            "task B at {next_status} owns its own tip"
        );
    }
}
