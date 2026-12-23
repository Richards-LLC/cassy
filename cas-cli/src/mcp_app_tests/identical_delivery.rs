//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/identical_delivery_tests.rs` that need the `cas` application.
//!
//! Final minified delivery snapshots and their preceding history (cas-5f0b).
use cas_types::{Task, TaskStatus};

use crate::git_evidence::tree_path_blob;
use crate::mcp::tools::TaskCloseRequest;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::{
    anchored_delivery_content_gate,
    epic_anchor_content_presence,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::{
    MergeStateGateOutcome, TaskCommitAttribution, run_factory_branch_merge_gate_with_attribution,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence,
    TaskCommitReceiptWindow,
    task_attribution,
    task_commit_identity,
    validated_delivery_drop_review,
};
pub(super) use crate::mcp::test_fixtures::identical_delivery::*;
use crate::mcp::test_fixtures::identical_delivery::fixture;

#[test]
fn genuine_minified_drop_close_and_epic_reject_cas_5f0b() {
    let (dir, task, _) = fixture(true, false);
    match close_gate(dir.path(), &task) {
        MergeStateGateOutcome::Reject(message) => assert!(
            message.contains("DELIVERY CONTENT DROPPED") && message.contains(DIST),
            "{message}"
        ),
        other => panic!("dropping integration must reject: {other:?}"),
    }
    let row = epic_row(dir.path(), &task);
    assert!(
        row.blocks_epic_close() && row.dropped_paths.contains(&DIST.into()),
        "{row:?}"
    );
}

#[test]
fn identical_reverted_minified_snapshot_rejects_cas_5f0b() {
    let (dir, task, _) = fixture(false, true);
    assert!(matches!(
        close_gate(dir.path(), &task),
        MergeStateGateOutcome::Reject(_)
    ));
    let row = epic_row(dir.path(), &task);
    assert!(
        row.blocks_epic_close() && row.dropped_paths.contains(&DIST.into()),
        "{row:?}"
    );
}

#[test]
fn minified_drop_requires_audited_superseding_commit_cas_5f0b() {
    let (dir, task, integration) = fixture(true, false);
    let repo = dir.path();
    let anchor = task.deliverables.factory_branch_anchor.as_deref().unwrap();
    let paths = vec![DIST.into()];
    assert!(
        validated_delivery_drop_review(
            repo,
            anchor,
            "main",
            &paths,
            Some(&format!(
                "reviewed-drop: {integration} -- merge threw away bundle"
            ))
        )
        .is_err()
    );
    let replacement = commit(
        repo,
        DIST,
        "(()=>reviewedBuild())();\n",
        "build: reviewed replacement",
    );
    let review = validated_delivery_drop_review(
        repo,
        anchor,
        "main",
        &paths,
        Some(&format!(
            "reviewed-drop: {replacement} -- rebuilt reviewed bundle"
        )),
    )
    .unwrap()
    .unwrap();
    assert!(
        review.contains(anchor) && review.contains(&replacement) && review.contains(DIST),
        "{review}"
    );
    let identity = task_commit_identity(&task, None);
    let reason = format!("reviewed-drop: {replacement} -- rebuilt reviewed bundle");
    match anchored_delivery_content_gate(
        &task,
        repo,
        anchor,
        "main",
        None,
        &identity,
        None,
        Some(&reason),
    ) {
        Some(MergeStateGateOutcome::ProceedWithNote(note)) => {
            assert!(
                note.contains(anchor) && note.contains(&replacement) && note.contains(DIST),
                "{note}"
            );
        }
        other => panic!("a valid supersession must keep an audited decision: {other:?}"),
    }

    assert!(matches!(
        close_gate(repo, &task),
        MergeStateGateOutcome::Reject(_)
    ));
    assert!(epic_row(repo, &task).blocks_epic_close());
}

#[test]
fn frozen_epic_review_uses_shipped_integration_cas_161f() {
    const SOURCE: &str = "src/footer.rs";
    const EPIC: &str = "epic/frozen";
    for (integration, dropped) in [("staging", true), ("main", true), ("unrelated", true), ("staging", false)] {
        let (dir, task, frozen) = fixture_with_subjects(dropped, None, true, SOURCE, false);
        let repo = dir.path();
        let anchor = task.deliverables.factory_branch_anchor.as_deref().unwrap();
        git(repo, &["branch", EPIC]);
        git(
            repo,
            &[
                "update-ref",
                &format!("refs/remotes/origin/{EPIC}"),
                &frozen,
            ],
        );
        let identity = task_commit_identity(&task, None);
        let judge = |reason: Option<&str>| {
            anchored_delivery_content_gate(&task, repo, anchor, EPIC, None, &identity, None, reason)
        };
        // The merge discarded this source and no subsequent edit replaces it.
        if dropped {
            assert!(matches!(judge(None), Some(MergeStateGateOutcome::Reject(_))));
        } else {
            assert!(matches!(judge(None), None | Some(MergeStateGateOutcome::ProceedWithNote(_))));
        }
        if integration != "main" {
            git(repo, &["checkout", "-qb", integration]);
        }
        let replacement = commit(
            repo,
            SOURCE,
            "fn footer() { render_status(); }\n",
            "fix: reviewed footer rewrite",
        );
        // Simulate a refreshed remote with a stale local integration branch.
        git(
            repo,
            &[
                "update-ref",
                &format!("refs/remotes/origin/{integration}"),
                &replacement,
            ],
        );
        git(repo, &["checkout", "-q", EPIC]);
        git(repo, &["branch", "-f", integration, &frozen]);
        assert_eq!(git(repo, &["rev-parse", EPIC]), frozen);
        let reason =
            format!("reviewed-drop: {replacement} -- footer rewritten after the epic shipped");
        let review =
            validated_delivery_drop_review(repo, anchor, EPIC, &[SOURCE.into()], Some(&reason));
        let outcome = judge(Some(&reason));
        if integration == "unrelated" {
            assert!(
                review.is_err(),
                "an arbitrary side branch cannot prove shipment"
            );
            assert!(
                matches!(outcome, Some(MergeStateGateOutcome::Reject(_))),
                "{outcome:?}"
            );
        } else {
            assert!(review.is_ok(), "{integration}: {review:?}");
            if dropped {
                assert!(matches!(outcome, Some(MergeStateGateOutcome::ProceedWithNote(_))), "{integration}: {outcome:?}");
                // Epic accounting consumes the persisted protocol receipt too.
                let mut reviewed = task.clone();
                reviewed.notes = format!("DECISION: reviewed delivery content supersession accepted for task {}; {}", task.id, review.unwrap().unwrap());
                let (presence, _) = epic_anchor_content_presence(&reviewed, &[], repo, anchor, EPIC);
                assert!(matches!(presence, DeliveryContentPresence::Superseded { .. }), "{presence:?}");
            } else {
                assert!(matches!(judge(None), None | Some(MergeStateGateOutcome::ProceedWithNote(_))), "ordinary evolution needs no review");
                let (presence, _) = epic_anchor_content_presence(&task, &[], repo, anchor, EPIC);
                assert!(matches!(presence, DeliveryContentPresence::Superseded { .. }), "{presence:?}");
            }
            // A persisted review snapshot remains immutable despite new refs.
            assert!(validated_delivery_drop_review(repo, anchor, &frozen, &[SOURCE.into()], Some(&reason)).is_err());
        }
    }
}

#[test]
fn imported_baseline_inverse_close_and_epic_reject_cas_5f0b() {
    // Both explicit and unlabeled inverses remove the task's final bundle.
    // The imported epic baseline differs from the task's earliest baseline,
    // so final-target equality and earliest-base inequality are insufficient.
    for subject in [
        "revert: abandon cas-test1 bundle",
        "build(cas-test1): restore imported bundle",
    ] {
        let (dir, task, _) = fixture_with_return(false, Some(("(()=>epicBuild())();\n", subject)));
        let repo = dir.path();
        let anchor = task.deliverables.factory_branch_anchor.as_deref().unwrap();
        let root = git(repo, &["rev-list", "--max-parents=0", "HEAD"]);
        let target_blob = git(repo, &["rev-parse", &format!("main:{DIST}")]);
        assert_eq!(
            target_blob,
            git(repo, &["rev-parse", &format!("{anchor}:{DIST}")])
        );
        assert_ne!(
            target_blob,
            git(repo, &["rev-parse", &format!("{root}:{DIST}")])
        );
        match close_gate(repo, &task) {
            MergeStateGateOutcome::Reject(message) => assert!(
                message.contains("DELIVERY CONTENT DROPPED") && message.contains(DIST),
                "{subject}: {message}"
            ),
            other => panic!(
                "an imported baseline is not this task's final delivery: {subject}: {other:?}"
            ),
        }
        let row = epic_row(repo, &task);
        assert!(
            row.blocks_epic_close() && row.dropped_paths.contains(&DIST.into()),
            "{subject}: {row:?}"
        );
    }
}

#[test]
fn attributed_shared_helper_survival_close_and_epic_cas_5f0b() {
    for (rebound, remove_all) in [(false, false), (false, true), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        let start = commit(repo, "shared.rs", "original();\n", "seed shared helper");
        git(repo, &["checkout", "-qb", "factory/worker"]);
        let original = commit(
            repo,
            "worker.rs",
            "task();\n",
            "feat(cas-test1): worker delivery",
        );
        git(repo, &["checkout", "-qb", "factory/other", "main"]);
        commit(
            repo,
            "shared.rs",
            "imported();\n",
            "chore(cas-aaaa): newer baseline",
        );
        commit(
            repo,
            "shared.rs",
            "imported();\nadded();\nremoved();\n",
            "chore: shared helper\n\nUnblocks cas-test1.",
        );
        commit(
            repo,
            "shared.rs",
            if remove_all {
                "imported();\n"
            } else {
                "imported();\nadded();\n"
            },
            if rebound { "chore(cas-aaaa): trim helper" } else { "chore: trim helper" },
        );
        git(repo, &["checkout", "-q", "main"]);
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "factory/other",
                "-m",
                "integrate shared helper",
            ],
        );
        let branch = if rebound {
            // GH #2168: a carry-over is rebound onto a fresh branch cut from
            // the moved target, retaining its original start for audit.
            git(repo, &["checkout", "-qb", "factory/rebound", "main"]);
            git(repo, &["merge", "--no-ff", "factory/worker", "-m", "carry over cas-test1"]);
            "factory/rebound"
        } else {
            git(repo, &["checkout", "-q", "factory/worker"]);
            git(repo, &["merge", "--no-ff", "main", "-m", "sync epic (cas-test1)"]);
            "factory/worker"
        };
        let anchor = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                branch,
                "-m",
                "integrate worker",
            ],
        );
        let mut task = Task {
            id: "cas-test1".into(),
            title: "shared helper delivery".into(),
            status: TaskStatus::AwaitingMerge,
            assignee: Some("worker".into()),
            created_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
            ..Default::default()
        };
        task.deliverables.parked_branch = Some(branch.into());
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        if rebound {
            let target = cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() };
            task.deliverables.work_target = Some(target.clone());
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target, assignee: "worker".into(), branch: branch.into(), base_sha: start,
            });
            task.deliverables.historical_factory_branch_anchors.push(original);
            assert_eq!(tree_path_blob(repo, &anchor, "shared.rs"), tree_path_blob(repo, "main", "shared.rs"));
        }
        if rebound {
            commit(repo, "target.rs", "unrelated();\n", "advance target after integrating the carry-over");
        }
        let result = close_gate(repo, &task);
        match (remove_all && !rebound, result) {
            (false, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)) => {
            }
            (true, MergeStateGateOutcome::Reject(message)) => assert!(
                crate::gates::codes_in(&message).contains(&"G-56"),
                "{message}"
            ),
            (_, other) => {
                panic!("side-parent attributed effect remove_all={remove_all}: {other:?}")
            }
        }
        if rebound {
            // Real loss of this delivery still fails, even with identical
            // inherited baseline blobs and a stale original start.
            git(repo, &["rm", "worker.rs"]);
            git(repo, &["commit", "-qm", "discard worker delivery"]);
            match close_gate(repo, &task) {
                MergeStateGateOutcome::Reject(message) => assert!(crate::gates::codes_in(&message).contains(&"G-56"), "{message}"),
                other => panic!("dropped carry-over must refuse: {other:?}"),
            }
        } else {
            let row = epic_row(repo, &task);
            assert_eq!(row.blocks_epic_close(), remove_all, "{row:?}");
        }
    }
}

#[test]
fn missing_attributed_base_keeps_identical_delivery_but_rejects_drops_cas_3474() {
    for mode in [
        "present",
        "source present",
        "restarted",
        "rebuilt",
        "rebuilt recreated",
        "dropped",
        "missing",
        "reverted",
        "imported baseline",
    ] {
        let return_to = match mode {
            "reverted" => Some(("(()=>base())();\n", "revert: abandon bundle")),
            "imported baseline" => {
                Some(("(()=>epicBuild())();\n", "build: restore imported bundle"))
            }
            _ => None,
        };
        let path = if mode == "source present" {
            "docs/design/brief.md"
        } else {
            DIST
        };
        let (dir, task, _) = fixture_with_subjects(
            mode == "dropped",
            return_to,
            false,
            path,
            mode.starts_with("rebuilt"),
        );
        let repo = dir.path();
        if matches!(mode, "missing" | "rebuilt recreated") {
            git(repo, &["rm", path]);
            git(repo, &["commit", "-qm", "remove integrated bundle"]);
            if mode == "rebuilt recreated" {
                commit(
                    repo,
                    path,
                    "(()=>syncBuild())();\n",
                    "build: unrelated recreation",
                );
            }
        }
        let anchor = task.deliverables.factory_branch_anchor.as_deref().unwrap();
        let window = TaskCommitReceiptWindow {
            supervisor_override_reason: None,
            not_before: if mode == "restarted" {
                chrono::Utc::now() + chrono::Duration::hours(1)
            } else {
                chrono::DateTime::from_timestamp(0, 0).unwrap()
            },
            task_floor: chrono::DateTime::from_timestamp(0, 0).unwrap(),
            basis: "unnamed delivery before integrated sync anchor",
            identity: task_commit_identity(&task, None),
        };
        assert!(
            task_attribution::delivery_base(repo, "main", &window, Some(anchor)).is_none(),
            "fixture must reproduce unavailable attributed delivery base"
        );
        assert_eq!(
            tree_path_blob(repo, anchor, path).unwrap()
                == tree_path_blob(repo, "main", path).unwrap(),
            !matches!(mode, "dropped" | "missing"),
        );
        let result = run_factory_branch_merge_gate_with_attribution(
            &task,
            &TaskCloseRequest {
                id: task.id.clone(),
                no_delivery: None,
                reason: None,
                supervisor_override: None,
                search_manifest: None,
                commit_receipt: None,
                stranded_branch_override: None,
            },
            "main",
            repo,
            TaskCommitAttribution {
                receipt: None,
                window: Some(&window),
            },
        );
        if matches!(
            mode,
            "dropped" | "missing" | "reverted" | "imported baseline" | "rebuilt recreated"
        ) {
            let expected = if mode == "imported baseline" {
                "DELIVERY CONTENT UNVERIFIABLE"
            } else {
                "DELIVERY CONTENT DROPPED"
            };
            assert!(
                matches!(&result, MergeStateGateOutcome::Reject(message)
                    if message.contains(expected)
                        && (mode != "imported baseline" || message.contains(
                            "no task-attributed non-merge content commits with a tree effect"
                        ))),
                "{mode}: {result:?}"
            );
        } else {
            assert!(
                matches!(
                    result,
                    MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
                ),
                "{mode}: identical final blobs survive missing attribution base: {result:?}"
            );
        }
    }
}
