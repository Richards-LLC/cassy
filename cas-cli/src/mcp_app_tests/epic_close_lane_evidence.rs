//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/epic_status_gate_tests/lane_evidence.rs` that need the `cas` application.
//! Also one test from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/epic_status_gate_tests.rs`.

use cas_types::TaskStatus;

use crate::git_evidence::{KnownUnmergedCount, git_ref_exists, known_unmerged_factory_commits};
use crate::mcp::tools::core::task::lifecycle::close_ops::epic_branch_status::{
    EpicCloseGateOutcome, ReanchoredDeliveryContent, reanchored_delivery_content_in_parent,
    render_epic_status_report,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::epic_status_gate_tests::{
    base_req, child, epic, epic_git_stdout, git, init_anchor_repo, init_epic_repo,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::{
    anchor_work_patches_equivalent_on_parent, commit_patches_cherry_equivalent_on_parent,
    count_unmerged_factory_commits,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    collect_epic_branch_statuses, run_epic_close_merge_gate,
};

#[test]
fn epic_close_accepts_merged_live_tip_when_recorded_anchor_was_superseded() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let recorded_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);

    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "--amend",
            "-m",
            "feat: worker patch with amended metadata",
        ],
    );
    let live_tip = epic_git_stdout(p, &["rev-parse", "HEAD"]);
    assert_ne!(recorded_anchor, live_tip);
    assert!(
        git_ref_exists(p, &recorded_anchor),
        "the superseded commit object must remain resolvable"
    );

    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "factory/worker"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge amended tip",
            "factory/worker",
        ],
    );

    assert_eq!(
        count_unmerged_factory_commits(p, &recorded_anchor, "main"),
        1,
        "precondition: the superseded recorded commit is not an ancestor of main"
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));
    assert!(matches!(
        known_unmerged_factory_commits(p, "origin/factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut child = child("cas-superseded-anchor", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(recorded_anchor.clone());
    child.deliverables.parked_branch = Some("factory/worker".to_string());
    let task = epic("cas-epic-superseded-anchor");
    let req = base_req(&task.id);

    match run_epic_close_merge_gate(&task, &req, "main", p, &[child.clone()]) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&recorded_anchor), "{note}");
            assert!(
                note.contains(&live_tip) || note.contains("accepted squash re-anchor"),
                "{note}"
            );
            assert!(
                note.contains("superseded") || note.contains("task-specific effect survives"),
                "{note}"
            );
        }
        other => panic!("merged live tip must clear a superseded anchor; got {other:?}"),
    }

    let statuses = collect_epic_branch_statuses(&[child], "main", p);
    let report = render_epic_status_report(&task.id, "main", &statuses);
    assert!(
        report.contains("Recorded/live merge-evidence reconciliation"),
        "{report}"
    );
    assert!(report.contains(&recorded_anchor), "{report}");
    assert!(report.contains("factory/worker"), "{report}");
    assert!(
        report.contains(&live_tip) || report.contains("accepted squash re-anchor"),
        "{report}"
    );
}

/// GH #404 / cas-32ee: an epic integration squash can carry a child's
/// patch, followed by a routine bundle rebuild that changes the same file.
/// The original factory anchor is no longer an ancestor, so epic close
/// must re-anchor at the accepted squash and reuse child-close evolution
/// proof instead of reporting the old anchor as stranded.
#[test]
fn epic_close_accepts_squash_then_evolved_child_and_uses_live_lane_count_cas_32ee() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();

    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "const version = 'base';\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander bundle"]);
    git(p, &["branch", "-f", "factory/worker", "main"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    std::fs::write(
        p.join("hub-web/dist/app.js"),
        "const version = 'delivered-child';\n",
    )
    .unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "fix(cas-child): ship Commander change",
        ],
    );
    let anchor = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--squash", "factory/worker"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "integrate: Commander child batch (cas-child)",
        ],
    );
    let integration = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    std::fs::write(
        p.join("hub-web/dist/app.js"),
        "const version = 'rebuilt-after-integration';\n",
    )
    .unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "build: rebuild Commander bundle after integration",
        ],
    );
    let rebuild = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    // A factory lane can be realigned after delivery. Its current tip is
    // the only valid stranded-count source; the preserved anchor remains
    // delivery evidence and must not contribute a stale count.
    git(p, &["branch", "-f", "factory/worker", "main"]);
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: the live lane is fully integrated"
    );
    assert!(
        count_unmerged_factory_commits(p, &anchor, "main") > 0,
        "precondition: the historical squash anchor remains non-ancestral"
    );

    assert_eq!(
        reanchored_delivery_content_in_parent(p, &anchor, "main"),
        Some(ReanchoredDeliveryContent::Superseded {
            integration: integration.clone(),
            paths: vec!["hub-web/dist/app.js".to_string()],
            commits: vec![rebuild.clone()],
        })
    );

    let mut child = child("cas-child", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(anchor.clone());
    child.deliverables.parked_branch = Some("factory/worker".to_string());
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&child), "main", p);
    let row = &statuses[0];
    assert_eq!(row.unmerged_count, 0, "{row:?}");
    assert_eq!(row.checked_refs_label(), "factory/worker");
    let evolution = row
        .content_evolution_note
        .as_deref()
        .expect("the squash re-anchor and rebuild must be named");
    assert!(evolution.contains(&integration), "{evolution}");
    assert!(evolution.contains(&rebuild), "{evolution}");

    match run_epic_close_merge_gate(
        &epic("cas-epic-evolved-squash"),
        &base_req("cas-epic-evolved-squash"),
        "main",
        p,
        &[child],
    ) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&integration), "{note}");
            assert!(note.contains(&rebuild), "{note}");
        }
        other => panic!("evolved squash child must not strand the epic: {other:?}"),
    }
}

#[test]
fn epic_close_accepts_content_proof_when_parked_branch_vanished() {
    let dir = init_epic_repo(&[("alice", 1), ("bob", 0)]);
    let p = dir.path();
    let stranded_anchor = epic_git_stdout(p, &["rev-parse", "factory/alice"]);
    git(p, &["cherry-pick", "--no-commit", &stranded_anchor]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "integrate alice patch under rewritten commit",
        ],
    );
    git(p, &["branch", "-D", "factory/alice"]);

    assert_eq!(
        count_unmerged_factory_commits(p, &stranded_anchor, "main"),
        1,
        "the recorded SHA remains non-ancestral"
    );
    assert!(
        commit_patches_cherry_equivalent_on_parent(p, &stranded_anchor, "main"),
        "the anchor has task-specific content proof, so only the vanished \
             parked branch should prevent reconciliation"
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/bob", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut reassigned = child("cas-missing-parked", TaskStatus::Closed, Some("bob"));
    reassigned.deliverables.parked_branch = Some("factory/alice".to_string());
    reassigned.deliverables.factory_branch_anchor = Some(stranded_anchor.clone());
    let task = epic("cas-epic-missing-parked");
    match run_epic_close_merge_gate(&task, &base_req(&task.id), "main", p, &[reassigned]) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&stranded_anchor), "{note}");
            assert!(
                note.contains("factory/alice unresolved")
                    || note.contains("accepted squash re-anchor"),
                "{note}"
            );
            assert!(
                note.contains("task-specific content is proven")
                    || note.contains("task-specific effect survives"),
                "{note}"
            );
        }
        other => panic!(
            "affirmative anchor content proof must outrank a vanished historical branch; got {other:?}"
        ),
    }
}

#[test]
fn anchor_proof_ignores_inherited_spawn_base_commit_and_clears_merged_child() {
    // Supervisor test (1): anchor = work commit + trunk-reachable base
    // commit; the work was rebased and merged. The trunk-reachable commit
    // must not poison the proof, so the row clears and the epic's close is
    // not hard-blocked.
    let (dir, _bare, anchor) = init_anchor_repo(true);
    let p = dir.path();

    let mut t = child("cas-c1", TaskStatus::Closed, Some("alpha"));
    t.deliverables.factory_branch_anchor = Some(anchor.clone());

    // Precondition: without the exclusion this anchor genuinely looks
    // stranded — that is the bug being fixed, not a no-op test.
    assert!(
        count_unmerged_factory_commits(p, &anchor, "epic/x") > 0,
        "anchor must be non-ancestor of the epic for this test to bite"
    );
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, &anchor, "epic/x"),
        "the strict whole-range proof must still fail here (inherited \
             docs.md has no equivalent on the epic) — otherwise this test \
             would pass without the cas-2a99 change"
    );
    assert!(
        anchor_work_patches_equivalent_on_parent(p, &anchor, "epic/x"),
        "excluding the trunk-reachable spawn-base commit must leave only \
             the work commit, which IS cherry-equivalent on the epic"
    );

    let subtasks = vec![t];
    let statuses = collect_epic_branch_statuses(&subtasks, "epic/x", p);
    let row = &statuses[0];
    assert_eq!(
        row.unmerged_count, 0,
        "merged work must reconcile to 0 unmerged: {row:?}"
    );
    assert!(
        row.merge_evidence_note.is_some(),
        "the reconciliation must be recorded as an auditable note: {row:?}"
    );

    let report = render_epic_status_report("cas-epic", "epic/x", &statuses);
    assert!(
        !report.contains("hard-blocked"),
        "epic close must not be hard-blocked by fully merged work: {report}"
    );

    // The gate shares this collector — the epic's close must actually pass.
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"),
        &base_req("cas-epic"),
        "epic/x",
        p,
        &subtasks,
    );
    assert!(
        matches!(out, EpicCloseGateOutcome::ProceedWithNote(_)),
        "epic close must proceed (with the reconciliation note), got {out:?}"
    );
}
