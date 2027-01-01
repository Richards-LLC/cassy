use super::*;
use cas_types::{IssueSeverity, Verification, VerificationIssue, VerificationStatus};

#[test]
fn whole_flow_review_predicate_gh2373() {
    let header = "| Actor | Operation | Design | Observed |";
    let row = "| Owner | Abort | Allowed | Unreachable |";
    let mismatches = "## Mismatches\n\n- Abort is unreachable.";
    for (head, body, tail, valid) in [
        (header, row, mismatches, true),
        (
            "| Actor | Design | Operation | Observed |",
            row,
            mismatches,
            false,
        ),
        (
            header,
            "| Owner | Abort | | Unreachable |",
            mismatches,
            false,
        ),
        (header, row, "## Mismatches\n\nAbort is unreachable.", false),
        (
            header,
            row,
            "## Mismatches\n\n## Other\n\n- Abort is unreachable.",
            false,
        ),
    ] {
        let markdown = format!("{head}\n| --- | --- | --- | --- |\n{body}\n\n{tail}\n");
        assert_eq!(is_whole_flow_review(&markdown), valid, "{markdown}");
    }
}

#[test]
fn recurring_blocking_files_matches_only_two_distinct_rejections_with_blocking_findings() {
    let temp = tempfile::TempDir::new().unwrap();
    let store = SqliteVerificationStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let add_verdict = |id: &str, task_id: &str, issues: Vec<VerificationIssue>| {
        let mut v = Verification::new(id.into(), task_id.into());
        v.status = VerificationStatus::Rejected;
        v.issues = issues;
        store.add(&v).unwrap();
    };

    // Single rejection with 2 blocking issues in the same file -> not recurring.
    add_verdict("ver-single-1", "cas-single", vec![
        VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "First".into()),
        VerificationIssue::new("src/flow.rs".into(), "safety".into(), "Second".into()),
    ]);
    assert!(recurring_blocking_files(temp.path(), "cas-single").unwrap().is_empty());

    // Two rejections with blocking issues in different files -> not recurring.
    add_verdict("ver-diff-1", "cas-diff", vec![
        VerificationIssue::new("src/a.rs".into(), "correctness".into(), "Bug A".into()),
    ]);
    add_verdict("ver-diff-2", "cas-diff", vec![
        VerificationIssue::new("src/b.rs".into(), "correctness".into(), "Bug B".into()),
    ]);
    assert!(recurring_blocking_files(temp.path(), "cas-diff").unwrap().is_empty());

    // Two rejections with only warnings in the same file -> not recurring.
    let warning = |problem: &str| VerificationIssue {
        severity: IssueSeverity::Warning,
        ..VerificationIssue::new("src/warn.rs".into(), "style".into(), problem.into())
    };
    add_verdict("ver-warn-1", "cas-warn", vec![warning("Warn 1")]);
    add_verdict("ver-warn-2", "cas-warn", vec![warning("Warn 2")]);
    assert!(recurring_blocking_files(temp.path(), "cas-warn").unwrap().is_empty());

    // Two distinct rejections with blocking findings in the same file -> recurring.
    add_verdict("ver-same-1", "cas-same", vec![
        VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "Missing guard".into()),
    ]);
    add_verdict("ver-same-2", "cas-same", vec![
        VerificationIssue::new("src/flow.rs".into(), "edge_case".into(), "Reverse transition".into()),
    ]);
    let recurring = recurring_blocking_files(temp.path(), "cas-same").unwrap();
    assert_eq!(recurring.len(), 1);
    assert_eq!(recurring[0].file, "src/flow.rs");
    assert_eq!(recurring[0].rejection_count, 2);
    assert_eq!(recurring[0].total_rejections, 2);
    assert_eq!(recurring[0].categories, vec!["correctness", "edge_case"]);
}

#[test]
fn advisory_verification_suppresses_repeat_rejection_holds() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let id = "cas-advisory";
    crate::store::open_task_store(root).unwrap()
        .add(&cas_types::Task::new(id.into(), "Review policy".into())).unwrap();
    let store = SqliteVerificationStore::open(root).unwrap();
    store.init().unwrap();
    for round in 1..=3 {
        let mut verdict = Verification::new(format!("ver-{round}"), id.into());
        verdict.status = VerificationStatus::Rejected;
        store.add(&verdict).unwrap();
    }
    let notices = crate::store::open_supervisor_queue_store(root).unwrap();
    let operator_asks = || notices.list_pending_prompt_outbox("operator", "supervisor_notice", 10).unwrap().len();
    assert!(approach_ruling_owed(root, id, Some("repair")).unwrap().is_none());
    refuse_past_limit(root, id).unwrap();
    ask_operator(root, id).unwrap();
    settle_repeated_rejections(root, chrono::Utc::now()).unwrap();
    assert!(cas_store::repair_limit(root, id, false, "").unwrap().is_none());
    assert_eq!(operator_asks(), 0);

    std::fs::write(root.join("config.toml"), "[verification]\nadvisory_only=false\n").unwrap();
    assert!(approach_ruling_owed(root, id, None).unwrap().is_some());
    assert!(refuse_past_limit(root, id).unwrap_err().message.contains("G-172"));
    ask_operator(root, id).unwrap();
    assert_eq!(operator_asks(), 1);
}
