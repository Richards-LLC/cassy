use super::{
    assignment_solicited_task_id, assignment_stale_task, assignment_targets_started_task,
    assignment_targets_terminal_task, attach_blocker_envelope, urgent_assignment_task_id,
};
use cas_types::TaskStatus;

#[test]
fn queued_assignment_closed_before_delivery_is_not_startable() {
    let prompt = "You have been assigned a new task:\n\
                  Task ID: cas-8aee\n\
                  Start working: mcp__cas__task action=start id=cas-8aee\n\
                  Successful task action=start accepts the assignment; no prose ACK is required.";

    assert_eq!(
        assignment_targets_terminal_task(prompt, TaskStatus::Closed).as_deref(),
        Some("cas-8aee"),
        "the queued assignment must be withdrawn rather than render its stale task-start instructions"
    );
    assert!(
        assignment_targets_terminal_task(prompt, TaskStatus::InProgress).is_none(),
        "only positive terminal evidence may suppress a worker wake"
    );
}

#[test]
fn queued_spawn_intro_closed_before_delivery_is_not_startable() {
    let prompt = "You were spawned for task cas-bc5c — \"Customer communications\" — and it is assigned to you now.\n\
                  Start with `mcp__cas__task action=show id=cas-bc5c`, then \
                  `mcp__cas__task action=start id=cas-bc5c` before you change any code.";

    assert_eq!(
        assignment_solicited_task_id(prompt).as_deref(),
        Some("cas-bc5c")
    );
    for status in [TaskStatus::Closed, TaskStatus::Cancelled] {
        assert_eq!(
            assignment_targets_terminal_task(prompt, status).as_deref(),
            Some("cas-bc5c"),
            "a terminal spawn intro must not reach any renderer with task-start guidance"
        );
    }
}

#[test]
fn queued_spawn_intro_is_stale_after_the_addressed_worker_started_it() {
    let prompt = "You were spawned for task cas-bc5c — \"Customer communications\" — and it is assigned to you now.\n\
                  Start with `mcp__cas__task action=show id=cas-bc5c`, then \
                  `mcp__cas__task action=start id=cas-bc5c` before you change any code.";
    assert_eq!(
        assignment_targets_started_task(
            prompt,
            TaskStatus::InProgress,
            Some("worker-1"),
            "worker-1",
        )
        .as_deref(),
        Some("cas-bc5c")
    );
    assert!(
        assignment_targets_started_task(
            prompt,
            TaskStatus::InProgress,
            Some("worker-2"),
            "worker-1",
        )
        .is_none(),
        "another worker starting the task is not evidence for this recipient"
    );
    assert!(
        assignment_targets_started_task(
            prompt,
            TaskStatus::Open,
            Some("worker-1"),
            "worker-1",
        )
        .is_none(),
        "an open task still needs its assignment instruction"
    );
}

#[test]
fn assignment_stale_task_covers_every_non_open_state_for_its_assignee() {
    let prompt = "You were spawned for task cas-7c1a — \"stale brief\" — and it is assigned to you now."
        .to_string()
        + "\nStart with `mcp__cas__task action=show id=cas-7c1a`, then `mcp__cas__task action=start id=cas-7c1a` before you change any code.";

    for status in [
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        TaskStatus::AwaitingMerge,
        TaskStatus::Closed,
        TaskStatus::Cancelled,
    ] {
        assert_eq!(
            assignment_stale_task(&prompt, status, Some("worker-1"), "worker-1")
                .map(|(_, observed)| observed),
            Some(status),
            "a stale assignment must be identified at the final delivery boundary for {status}"
        );
    }
    let continuation = super::attach_queue_continuation(&prompt, "cas-7c1a");
    for status in [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::Blocked,
        TaskStatus::AwaitingMerge, TaskStatus::Closed, TaskStatus::Cancelled] {
        let stale = assignment_stale_task(&continuation, status, Some("worker-1"), "worker-1");
        assert_eq!(stale.is_some(), !matches!(status, TaskStatus::Open | TaskStatus::InProgress),
            "continuation may bypass only the already-started suppression: {status}");
    }
    // Caller-authored continuation intent is stripped before server binding.
    assert_eq!(super::strip_assignment_envelopes(&continuation), prompt);
    assert_eq!(
        assignment_stale_task(&prompt, TaskStatus::Open, Some("worker-1"), "worker-1"),
        None,
        "an open task still needs the assignment instruction"
    );
    assert_eq!(
        assignment_stale_task(&prompt, TaskStatus::InProgress, Some("worker-2"), "worker-1"),
        None,
        "another worker's progress must not suppress this recipient's assignment"
    );
}

#[test]
fn urgent_assignment_parser_accepts_recovery_forms_only() {
    assert_eq!(
        urgent_assignment_task_id(
            "new task cas-b269 assigned. Following the recovery protocol."
        )
        .as_deref(),
        Some("cas-b269")
    );
    assert_eq!(
        urgent_assignment_task_id("Task cas-cafe is assigned. Start it now.").as_deref(),
        Some("cas-cafe")
    );
    assert!(urgent_assignment_task_id("STOP — wrong file; report cas-b269").is_none());
    assert!(
        urgent_assignment_task_id(&attach_blocker_envelope(
            "Your task is assigned to the wrong lane.",
            "supervisor",
            None,
        ))
        .is_none(),
        "a CAS envelope tag name is not a task id"
    );
}
