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
        v.sanitize_verifier_authored_content();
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

    // A shared file is insufficient. The same blocker at another line still counts.
    add_verdict("ver-same-1", "cas-same", vec![
        VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "Missing guard".into()),
    ]);
    add_verdict("ver-same-2", "cas-same", vec![
        VerificationIssue::new("src/flow.rs".into(), "edge_case".into(), "Reverse transition".into()),
    ]);
    assert!(recurring_blocking_files(temp.path(), "cas-same").unwrap().is_empty());
    add_verdict("ver-same-3", "cas-same", vec![VerificationIssue {
        line: Some(42),
        ..VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "Missing guard".into())
    }]);
    let recurring = recurring_blocking_files(temp.path(), "cas-same").unwrap();
    assert_eq!(recurring.len(), 1);
    assert_eq!(recurring[0].file, "src/flow.rs");
    assert_eq!(recurring[0].rejection_count, 2);
    assert_eq!(recurring[0].total_rejections, 3);
    assert_eq!(recurring[0].categories, vec!["correctness"]);

    for (task, one, two) in [
        ("cas-route", "GET /private/one failed", "GET /private/two failed"),
        ("cas-token", "token=alpha", "token=beta"),
    ] {
        let record = |round, problem: &str| add_verdict(&format!("ver-{task}-{round}"), task, vec![
            VerificationIssue::new("src/flow.rs".into(), "correctness".into(), problem.into()),
        ]);
        record(1, one);
        record(2, two);
        let stored = store.get_for_task(task).unwrap();
        assert_eq!(stored[0].issues[0].problem, stored[1].issues[0].problem);
        assert!(stored[0].issues[0].problem.contains("[REDACTED_"));
        assert!(recurring_blocking_files(temp.path(), task).unwrap().is_empty());
        record(3, one);
        assert_eq!(recurring_blocking_files(temp.path(), task).unwrap()[0].rejection_count, 2);
    }
}

#[test]
fn held_review_and_verdict_count_once_for_the_same_delivery_in_either_order() {
    use cas_store::{EventStore, RepairLimit, SqliteAgentStore, SqliteEventStore};
    use cas_types::{Agent, AgentRole, RepositoryProofBoundary, VerificationProofBoundary, VerificationProvenance};
    use chrono::{Duration, Utc};

    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(root.join("config.toml"), "[verification]\nadvisory_only=false\n").unwrap();
    let agents = SqliteAgentStore::open(root).unwrap();
    agents.init().unwrap();
    let owner = Agent::new_with_role("owner".into(), "supervisor".into(), AgentRole::Supervisor);
    agents.register(&owner).unwrap();
    let events = SqliteEventStore::open(root).unwrap();
    let store = SqliteVerificationStore::open(root).unwrap();
    let head = "a".repeat(40);
    let other = "b".repeat(40);
    for (id, offset, held_head, separated, expected) in [
        ("before", -2, &head, false, 1),
        ("after", 2, &head, false, 1),
        ("tie", 0, &head, false, 1),
        ("unrelated", -2, &other, false, 2),
        ("returned", 2, &head, true, 2),
    ] {
        let proof = VerificationProofBoundary::task_at(RepositoryProofBoundary {
            head_commit: head.clone(), state_digest: other.clone(), peer_premerge: None,
            repository_root: ".".into(), worktree_root: ".".into(), target_branch: None, anchor_commits: vec![],
        });
        let dispatch = cas_store::create_verification_dispatch_bound(root, id, &owner.id, &owner.id,
            &proof, Utc::now() + Duration::minutes(10), false).unwrap();
        let mut verdict = Verification::new(format!("ver-{id}"), id.into());
        verdict.status = VerificationStatus::Rejected;
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id);
        store.add(&verdict).unwrap();
        let record = |seconds, held: bool| {
            let mut event = Event::new(EventType::TaskNoteAdded, EventEntityType::Task, id, "Review")
                .with_metadata(serde_json::json!({"supervisor_return":{"held":held,"rejection":held,"head":held_head}}));
            event.created_at = verdict.created_at + Duration::seconds(seconds);
            events.record(&event).unwrap();
        };
        if separated { record(1, false); }
        record(offset, true);
        assert_eq!(RepairLimit::rejected_heads(root, id).unwrap().len(), expected, "{id}");
    }
}
