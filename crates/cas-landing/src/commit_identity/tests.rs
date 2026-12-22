use super::*;

/// `commit_receipt` accepts unambiguous abbreviations, so prefix
/// equality — not string equality — is the right comparison.
#[test]
fn commit_ids_match_handles_abbreviations_and_empties() {
    let full = "1234567890abcdef1234567890abcdef12345678";
    assert!(commit_ids_match(full, full));
    assert!(commit_ids_match(full, "1234567"));
    assert!(commit_ids_match("1234567", full));
    assert!(!commit_ids_match(full, "1234568"));
    assert!(!commit_ids_match(full, ""));
    assert!(!commit_ids_match("", ""));
}

#[test]
fn task_commit_identity_collects_every_durable_task_commit() {
    let mut task = Task::new("cas-f1b1".to_string(), "same-task WIP".to_string());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    task.deliverables
        .historical_factory_branch_anchors
        .push("c".repeat(40));
    let identity = task_commit_identity(&task, Some("b".repeat(40)));
    assert_eq!(identity.task_id.as_deref(), Some("cas-f1b1"));
    assert_eq!(
        identity.known_commits,
        vec!["a".repeat(40), "c".repeat(40), "b".repeat(40)],
        "active anchor, historical anchor, and delivery receipt are all task-owned commit evidence"
    );

    let bare = Task::new("cas-f1b1".to_string(), "no durable commits".to_string());
    let identity = task_commit_identity(&bare, None);
    assert!(identity.known_commits.is_empty());
    assert!(
        !identity.is_empty(),
        "the task id alone still supports message attribution"
    );
}

#[test]
fn task_id_attribution_requires_a_whole_token_match() {
    assert!(message_references_task(
        "feat(cas-f1b1): finish the feature",
        "cas-f1b1"
    ));
    assert!(message_references_task(
        "body mentions cas-f1b1.\n",
        "cas-f1b1"
    ));
    assert!(
        !message_references_task("feat(cas-f1b12): different task", "cas-f1b1"),
        "a longer id must not be attributed to its prefix"
    );
    assert!(!message_references_task(
        "no task reference here",
        "cas-f1b1"
    ));
}
