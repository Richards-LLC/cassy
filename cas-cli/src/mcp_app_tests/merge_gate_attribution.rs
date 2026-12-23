//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/attribution.rs` that need the `cas` application.

use cas_types::TaskStatus;

use crate::git_evidence::{git_commit_is_ancestor, git_commit_parent_count};
use crate::mcp::CasCore;
use crate::mcp::tools::TaskCloseRequest;
use crate::mcp::tools::core::task::lifecycle::close_ops::commit_identity::TaskCommitIdentity;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::run_factory_branch_merge_gate;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::{
    MergeStateGateOutcome, TaskCommitAttribution, run_factory_branch_merge_gate_with_attribution,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    base_req, commit_local, git, git_command, head_sha, init_factory_repo, rev_parse_local, window_at,
    worker_task,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, delivery_content_presence_on_target, delivery_evolution, task_attribution,
};

/// cas-fe81: sequential batch merges may edit adjacent context in one
/// file without removing any earlier lane's added hunk. Every lane must
/// remain provably delivered after the last merge.
#[test]
fn adjacent_same_file_batch_lanes_preserve_each_delivery_hunk_cas_fe81() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared file"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    std::fs::write(p.join("shared.rs"), "alpha\nworker\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: worker lane"]);
    let worker = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/second", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\nsecond\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: second lane"]);
    let second = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/third", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\nthird\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: third lane"]);
    let third = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    for lane in ["factory/worker", "factory/second", "factory/third"] {
        git(p, &["merge", "-q", "--no-ff", lane]);
    }

    for delivery in [&worker, &second, &third] {
        assert_eq!(
            delivery_content_presence_on_target(p, delivery, "main"),
            DeliveryContentPresence::Present {
                paths: vec!["shared.rs".to_string()]
            },
            "adjacent sibling context must not erase delivery proof for {delivery}"
        );
    }
}

/// cas-0c19: a task may evolve its own delivery in a second commit after
/// the first close attempt records the first commit as the parked anchor.
/// Once the whole branch tip is merged, the close gate must prove that
/// final tip, rather than misclassifying the older implementation's
/// replaced hunks as delivery content dropped by integration.
#[test]
fn same_task_descendant_tip_merged_with_evolved_hunks_proceeds_cas_0c19() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("review.rs"), "pub fn delivery() { legacy(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-0c19): add delivery"]);
    let first_attempt_anchor = rev_parse_local(p, "HEAD");

    // The same task corrects its own implementation before the branch is
    // merged. This replaces the exact hunk from the parked first attempt.
    std::fs::write(p.join("review.rs"), "pub fn delivery() { evolved(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-0c19): evolve delivery"]);
    let merged_branch_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    assert!(git_commit_is_ancestor(p, &first_attempt_anchor, "main"));
    assert!(git_commit_is_ancestor(p, &merged_branch_tip, "main"));
    assert_eq!(
        delivery_content_presence_on_target(p, &first_attempt_anchor, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["review.rs".to_string()],
            commits: vec![merged_branch_tip.clone()],
        },
        "precondition: the old anchor's exact hunk was intentionally replaced"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &merged_branch_tip, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["review.rs".to_string()]
        },
        "precondition: the merged branch tip's final effect is present"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(first_attempt_anchor);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "same-task descendant tip merged intact must close rather than claim content loss"
    );
}

/// GH #873: after the supervisor merges the parked factory tip, the lane
/// ref may be fast-forwarded to that merge commit before the worker retries
/// close. The parked anchor remains the task's content boundary even when
/// the live ref is a merge whose first-parent effect is empty.
#[test]
fn parked_delivery_survives_lane_fast_forward_to_supervisor_merge_without_receipt_gh_873() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    for (name, body) in [
        ("first.rs", "// first delivery\n"),
        ("second.rs", "// second delivery\n"),
        ("third.rs", "// third delivery\n"),
    ] {
        std::fs::write(p.join(name), body).unwrap();
        git(p, &["add", name]);
        git(
            p,
            &["commit", "-q", "-m", &format!("feat(cas-test1): {name}")],
        );
    }
    let parked_anchor = rev_parse_local(p, "factory/worker");

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge parked worker delivery",
        ],
    );
    let supervisor_merge = rev_parse_local(p, "main");
    git(
        p,
        &[
            "update-ref",
            "refs/heads/factory/worker",
            &supervisor_merge,
        ],
    );

    assert!(git_commit_is_ancestor(p, &parked_anchor, "main"));
    assert!(git_commit_parent_count(p, &supervisor_merge) >= 2);
    assert_eq!(rev_parse_local(p, "factory/worker"), supervisor_merge);

    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut advanced,
            &supervisor_merge,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "a supervisor merge carrying the parked anchor must not become a new delivery boundary"
    );
    assert_eq!(
        advanced.deliverables.factory_branch_anchor.as_deref(),
        Some(parked_anchor.as_str())
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "a parked delivery must close from its recorded content commit even when the lane ref is a supervisor merge"
    );

    let req = TaskCloseRequest {
        no_delivery: None,
        commit_receipt: Some(parked_anchor.clone()),
        ..base_req(&task.id)
    };
    let window = window_at(0, "recorded delivery receipt");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: req.commit_receipt.as_deref(),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "an original content commit receipt must be accepted when it is an ancestor of the merged target, got {out:?}"
    );

    // cas-189f: content proof can be Unknown for a real target-reachable
    // delivery (here B has no first-parent effect). Its supervisor merge
    // is still a container and must not replace the content boundary B.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["commit", "-q", "--allow-empty", "-m", "feat(cas-test1): empty delivery boundary"]);
    let unknown_anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge unknown-content delivery"]);
    let supervisor_merge = rev_parse_local(p, "main");
    assert!(matches!(
        delivery_content_presence_on_target(p, &unknown_anchor, "main"),
        DeliveryContentPresence::Unknown { .. }
    ));
    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(unknown_anchor.clone());
    assert!(CasCore::apply_awaiting_merge_anchor_advance(
        &mut advanced, &supervisor_merge, chrono::Utc::now(), Some(p), Some("main"),
    ).is_none(), "a target-reachable merge must retain B even when content proof is Unknown");
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(unknown_anchor.as_str()));
}

#[test]
fn merged_parked_anchor_does_not_follow_reused_factory_branch() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");
    std::fs::write(p.join("a.rs"), "// task A\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "task A"]);
    let anchor_a = rev_parse_local(p, "factory/worker");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "--hard", &base]);
    std::fs::write(p.join("b.rs"), "// unrelated task B\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "task B"]);
    let tip_b = rev_parse_local(p, "factory/worker");
    assert!(!git_commit_is_ancestor(p, &anchor_a, &tip_b));

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut task_a,
            &tip_b,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "merged task A must not absorb task B's branch tip"
    );
    assert_eq!(
        task_a.deliverables.factory_branch_anchor.as_deref(),
        Some(anchor_a.as_str())
    );
}

/// cas-43d2: a parked push delivery never advances to a commit origin
/// lacks; once that commit is pushed, the same advance succeeds.
#[test]
fn parked_anchor_never_advances_to_an_unpushed_commit_cas_43d2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    let parked_at = commit_local(p, "a.rs", "task A delivery");
    git(p, &["push", "-q", "origin", "main", "factory/worker"]);
    let mut parked = worker_task("worker");
    parked.id = "cas-a0a0".to_string();
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(parked_at.clone());
    let own = commit_local(p, "a2.rs", "fix(cas-a0a0): review follow-up");
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone()]);
    let anchor = |store: &crate::store::mock::MockTaskStore| {
        use cas_store::TaskStore;
        store.get(&parked.id).unwrap().deliverables.factory_branch_anchor
    };
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    assert_eq!(anchor(&store), Some(parked_at), "an unpushed commit is not the delivery");
    git(p, &["push", "-q", "origin", "factory/worker"]);
    // cas-16e1: the lane's own origin branch answers before any scan of
    // every remote ref.
    let trace = temp.path().join("git-trace.log");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE", &trace);
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    drop(env);
    assert_eq!(anchor(&store), Some(own), "the pushed continuation advances it");
    let scans = std::fs::read_to_string(&trace).unwrap_or_default().lines()
        .filter(|line| line.contains("for-each-ref") && line.contains("refs/remotes/origin")).count();
    assert_eq!(scans, 0);
}

/// GH #819: the worker syncs the current target into its factory branch
/// before `worktree_merge`, leaving a merge tip with no first-parent tree
/// effect. The task's earlier first-parent content commits are the
/// delivery proof; the sync merge itself is not.
#[test]
fn merge_tip_uses_task_content_commits_for_delivery_proof_cas_f7c8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("first.rs"), "// first task change\n").unwrap();
    git(p, &["add", "first.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): first delivery"],
    );
    std::fs::write(p.join("second.rs"), "// second task change\n").unwrap();
    git(p, &["add", "second.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-test1): second delivery"],
    );

    // Advance main independently, then reproduce the worker's sync
    // commit with the same tree content. The following merge is real
    // history but has an empty first-parent tree effect.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "sync integration target"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "sync current integration target",
        ],
    );
    let merge_tip = rev_parse_local(p, "HEAD");
    assert!(
        git_command(
            p,
            &["diff", "--quiet", &format!("{merge_tip}^1"), &merge_tip],
        )
        .status()
        .expect("git diff")
        .success(),
        "precondition: the target-sync merge tip has no first-parent tree effect"
    );

    // Mirrors worktree_merge: the target branch now contains the worker
    // merge tip, but its first-parent tree effect remains empty.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );
    assert!(git_commit_is_ancestor(p, &merge_tip, "main"));
    assert!(matches!(delivery_content_presence_on_target(p, &merge_tip, "main"), DeliveryContentPresence::Unknown { .. }));

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "a target-sync merge tip must be proven from task content commits"
    );
}

#[test]
fn reverted_executable_bit_is_dropped_cas_afbc_improvements() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["config", "core.filemode", "false"]);
    git(p, &["checkout", "-q", "main"]);
    let path = "release.sh";
    std::fs::write(p.join(path), "echo release\n").unwrap();
    git(p, &["add", path]);
    git(p, &["update-index", "--chmod=-x", path]);
    git(p, &["commit", "-qm", "seed release script"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "--ff-only", "main"]);
    git(p, &["update-index", "--chmod=+x", path]);
    git(p, &["commit", "-qm", "cas-test1: make release executable"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "merge executable delivery"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![path.into()] });
    for changed_text in [false, true] {
        if changed_text {
            std::fs::write(p.join(path), "echo later release\n").unwrap();
            git(p, &["add", path]);
        }
        git(p, &["update-index", "--chmod=-x", path]);
        git(p, &["commit", "-qm", "revert executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![path.into()] });
        git(p, &["update-index", "--chmod=+x", path]);
        git(p, &["commit", "-qm", "restore executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![path.into()] });
    }
    git(p, &["checkout", "-qb", "factory/added"]);
    let added_base = head_sha(p);
    let added = "added.sh";
    std::fs::write(p.join(added), "echo added\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "add a non-executable script"]);
    let added_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/added", "-m", "merge added script"]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "make the added script executable on main"]);
    assert_eq!(delivery_content_presence_on_target(p, &added_delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![added.into()] });
    assert!(crate::delivery_identity::effect_stands(p, &added_base, &added_delivery, "main", added).unwrap());
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "seed non-executable rename script"]);
    let rename_base = head_sha(p);
    git(p, &["checkout", "-qb", "factory/renamed"]);
    std::fs::write(p.join(added), "echo added\necho delivered\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "cas-test1: change script text and executable mode"]);
    let renamed_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/renamed", "-m", "merge rename delivery"]);
    let renamed = "renamed.sh";
    git(p, &["mv", added, renamed]);
    git(p, &["update-index", "--chmod=-x", renamed]);
    git(p, &["commit", "-qm", "rename script and drop executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
        // The ordinary-anchor fallback re-walks dropped paths and must not
        // turn a reverted mode into Superseded by line ownership alone.
        assert_eq!(
            task_attribution::ordinary_anchor_content_presence(p, "main", &renamed_delivery, &TaskCommitIdentity::default()),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
    }
    assert!(!crate::delivery_identity::mode_effect_stands(
        p, &rename_base, &renamed_delivery, "main", added, added,
    ).unwrap());
    git(p, &["update-index", "--chmod=+x", renamed]);
    git(p, &["commit", "-qm", "restore renamed script executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![added.into()] });
    }
}
