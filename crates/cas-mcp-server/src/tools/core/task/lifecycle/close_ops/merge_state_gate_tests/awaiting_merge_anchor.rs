use super::*;

#[test]
fn stale_anchor_that_no_longer_resolves_falls_back_to_branch_head() {
    // If the recorded anchor sha is garbage (e.g. from a rewritten
    // history), the gate must gracefully fall back to the live branch
    // name rather than erroring or silently Proceeding.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let mut task = worker_task("worker");
    task.deliverables.factory_branch_anchor =
        Some("0000000000000000000000000000000000dead".to_string());
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit"),
                "must fall back to counting the live branch's 1 stranded commit: {msg}"
            );
        }
        other => panic!("expected Reject via branch-name fallback, got {other:?}"),
    }
}

#[test]
fn no_anchor_recorded_uses_branch_head_unchanged() {
    // First-attempt behavior (no anchor recorded yet) must be byte-for-
    // byte identical to before cas-4b3f: use the live branch HEAD.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker"); // deliverables.factory_branch_anchor == None
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "no-anchor first attempt must still reject on the real stranded commit, got {out:?}"
    );
}

/// cas-cf64 (P2, anchor freshness): an anchor present on a task whose
/// `status` is NOT `AwaitingMerge` must be ignored — this is a defense-
/// in-depth guard against legacy/corrupt data bypassing the task-store
/// transition invariant. The gate must fall back to the live branch name
/// (first-attempt behavior) rather than trusting a sha that no longer
/// corresponds to "this task is genuinely parked awaiting merge."
#[test]
fn anchor_present_but_status_not_awaiting_merge_is_ignored() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Commit + merge into main (this WOULD make the anchor-based check
    // Proceed if the anchor were trusted).
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    let merged_tip = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    // Now add a NEW, genuinely unmerged commit — simulating reworked
    // code after some state transition that left a stale anchor
    // pointing at the OLD (already-merged) tip.
    std::fs::write(p.join("b.rs"), "// b, reworked, unmerged\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: b (reworked, unmerged)"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::InProgress; // NOT AwaitingMerge
    task.deliverables.factory_branch_anchor = Some(merged_tip);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "a stale anchor on a non-AwaitingMerge task must be ignored, \
             falling back to the live branch (which has 1 genuinely \
             unmerged commit), got {out:?}"
    );
}

/// Reproduces BUG-awaitingmerge-anchor-squash-merge-2026-07-09.md:
/// park with tip A, squash-merge into parent as B (A is not an ancestor
/// of B), force-align factory tip to B. Historical anchor A still looks
/// stranded; live factory has 0 commits ahead → must Proceed.
#[test]
fn squash_merged_awaiting_merge_with_live_ref_aligned_to_integration_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task work as commit A on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // GitHub-style squash: apply factory tip as a NEW commit B on main
    // that does not have A as an ancestor.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);
    let integration_b = rev_parse_local(p, "HEAD");
    assert_ne!(
        anchor_a, integration_b,
        "precondition: squash must rewrite SHA (A ≠ B)"
    );
    // A is not an ancestor of B after squash.
    let is_ancestor = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, &integration_b])
        .current_dir(p)
        .status()
        .expect("merge-base --is-ancestor");
    assert!(
        !is_ancestor.success(),
        "precondition: A must NOT be an ancestor of squash tip B"
    );

    // Worker force-aligns factory/<name> to the integration tip B.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "-q", "--hard", &integration_b]);
    assert_eq!(
        rev_parse_local(p, "factory/worker"),
        integration_b,
        "precondition: live factory ref must equal integration tip B"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: live factory must have 0 commits ahead of main"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: historical anchor A still looks stranded vs main"
    );

    // Task still AwaitingMerge with park-time anchor A.
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "squash-integrated + live-ref-aligned AwaitingMerge close must \
             Proceed (cas-2938), got {out:?}"
    );
}

/// Clean squash preserves tip tree: even without force-aligning the
/// factory ref to B, content reachability of A's tree on main must
/// clear the gate (better UX than requiring a manual reset).
#[test]
fn squash_merged_content_equivalent_without_live_ref_align_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Squash onto main as B, leave factory/worker at A.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    assert_eq!(
        rev_parse_local(p, "factory/worker"),
        anchor_a,
        "precondition: factory tip still at historical A"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: ancestry still counts A as stranded"
    );
    assert!(
        commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: tip tree of A must be on main after clean squash"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "clean squash must clear via tip-tree reachability even without \
             live-ref alignment, got {out:?}"
    );
}

/// cas-2938 + cas-4b3f: after squash of A, a later unmerged task B on the
/// same factory branch must NOT re-strand task A's close — content of A
/// is on main even though live HEAD is ahead with B.
#[test]
fn squash_then_serial_second_task_does_not_restrand_first_close() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task A tip.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Squash A onto main as B (A not ancestor of main).
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);

    // Align factory to B, then start task B with a new unmerged commit.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "-q", "--hard", "main"]);
    std::fs::write(p.join("b.rs"), "// b (task B, unmerged)\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        1,
        "precondition: live factory carries task B's unmerged commit"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A's squash-integrated content must clear close even while \
             task B's later unmerged commits ride on the live factory HEAD, \
             got {out:?}"
    );
}

/// Genuinely unmerged parked work still rejects: anchor A not on main
/// by ancestry or tip tree, live factory still carries A.
#[test]
fn genuinely_unmerged_awaiting_merge_anchor_still_rejects() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: A is stranded vs main"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: A's tree must not be on main"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "genuinely unmerged parked work must still Reject, got {out:?}"
    );
}

/// cas-2938 P0 integrity: missing live factory ref must not authorize
/// close. Legacy `count_unmerged_factory_commits` returns 0 for a missing
/// factory ref; the live-ref path must use KnownZero-only and Reject.
#[test]
fn live_ref_fallback_rejects_when_live_factory_ref_missing() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");

    // Drop the live factory branch while keeping the parked anchor sha
    // resolvable as a dangling commit object.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);

    assert!(
        git_ref_exists(p, &anchor_a),
        "precondition: parked anchor commit object still resolves"
    );
    assert!(
        !git_ref_exists(p, "factory/worker"),
        "precondition: live factory ref is gone"
    );
    // Legacy helper fail-opens to 0 — pins the bug class under test.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: legacy count treats missing factory ref as 0"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown for missing factory ref"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: content path must not clear (A never integrated)"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Unresolved(_)),
        "missing live factory ref must not authorize close via live-ref \
             fallback (unknown Git state ≠ KnownZero), got {out:?}"
    );
}

/// cas-2938 P0 integrity: when live factory merge-base cannot be computed
/// (unrelated histories), live-ref must not treat fail-open count==0 as
/// convergence. Primary path still uses the historical anchor (known
/// stranded); live-ref must not clear on Unknown.
#[test]
fn live_ref_fallback_rejects_when_merge_base_unknowable() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Parked anchor A: related history, genuinely unmerged (KnownPositive).
    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: primary anchor ancestry must still see 1 stranded"
    );

    // Rewrite live factory/worker onto an orphan history so merge-base
    // with main fails — legacy count fail-opens to 0; Known* is Unknown.
    git(p, &["checkout", "-q", "--orphan", "factory-orphan"]);
    let _ = crate::bounded_process::Command::new("git")
        .args(["rm", "-rf", "--cached", "."])
        .current_dir(p)
        .output();
    std::fs::write(p.join("orphan.txt"), "orphan\n").unwrap();
    git(p, &["add", "orphan.txt"]);
    git(p, &["commit", "-q", "-m", "orphan factory tip"]);
    git(p, &["branch", "-f", "factory/worker", "HEAD"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    let mb = crate::bounded_process::Command::new("git")
        .args(["merge-base", "main", "factory/worker"])
        .current_dir(p)
        .status()
        .expect("merge-base");
    assert!(
        !mb.success(),
        "precondition: live factory must have no merge-base with main"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: legacy count fail-opens to 0 on merge-base failure"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown when merge-base fails"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: content path must not clear"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Unresolved(_)),
        "unknowable live merge-base must not authorize close via live-ref \
             fallback, got {out:?}"
    );
}

/// Unit coverage: known_unmerged_factory_commits is KnownZero only for a
/// real zero-ahead tip, not for missing refs.
#[test]
fn known_unmerged_count_distinguishes_known_zero_from_unknown() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // factory tip == main tip after init (no extra commits) → KnownZero.
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownZero
        ),
        "fully-merged live factory must be KnownZero"
    );

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(1)
        ),
        "one stranded commit must be KnownPositive(1)"
    );

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/ghost", "main"),
            KnownUnmergedCount::Unknown
        ),
        "missing factory ref must be Unknown, not KnownZero"
    );
}

// --- cas-5485: stale pre-rebase factory SHA ----------------------------

/// Reproduces BUG-factory-close-stale-pre-rebase-sha.md:
/// park with tip A, parent advances, rebase A→A', integrate A'.
/// Historical anchor A is no longer an ancestor of parent; close must
/// still Proceed when the post-rebase tip is integrated.
#[test]
fn rebased_awaiting_merge_anchor_proceeds_after_post_rebase_tip_integrated() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task work as commit A on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Parent advances with an unrelated commit (other workers).
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other worker"]);

    // Rebase factory/worker onto advanced main → A' (new SHA).
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    let tip_a_prime = rev_parse_local(p, "HEAD");
    assert_ne!(
        anchor_a, tip_a_prime,
        "precondition: rebase must rewrite SHA (A ≠ A')"
    );
    let a_still_ancestor = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, "main"])
        .current_dir(p)
        .status()
        .expect("is-ancestor A main");
    assert!(
        !a_still_ancestor.success(),
        "precondition: pre-rebase A must not be an ancestor of main yet"
    );

    // Integrate post-rebase tip A' into main.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: stale pre-rebase A still looks stranded by ancestry"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownZero
        ),
        "precondition: live post-rebase tip is fully integrated (KnownZero)"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "integrated post-rebase tip must clear close despite stale \
             pre-rebase anchor A (cas-5485), got {out:?}"
    );
}

/// Characterization of the false reject: evaluating *only* the stale
/// pre-rebase anchor (primary ancestry path) reports stranded after a
/// successful rebase+integrate of A'. Pins the bug class so the full
/// gate's Proceed cannot pass for the wrong reason.
#[test]
fn stale_pre_rebase_anchor_alone_is_stranded_after_rebase_integrate() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "stale pre-rebase SHA alone must still look stranded (the bug \
             the refresh path must clear)"
    );
    // A is not an ancestor of live factory tip after rewrite either.
    let live = rev_parse_local(p, "factory/worker");
    let a_anc_of_live = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, &live])
        .current_dir(p)
        .status()
        .expect("is-ancestor");
    assert!(
        !a_anc_of_live.success(),
        "precondition: rebase rewrote history — A is not ancestor of live tip"
    );
}

/// cas-5485 safety: after rebase of A→A', if A' is NOT integrated and
/// live tip is still ahead, close must Reject (absent work).
#[test]
fn rebased_but_unmerged_work_still_rejects() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    // Do NOT merge into main — work is absent from integration.

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(_)
        ),
        "precondition: rebased tip still genuinely unmerged"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "rebased but unmerged work must still Reject, got {out:?}"
    );
}

/// cas-5485 P2: park A → rebase A' → integrate A' → unmerged serial B
/// on the same factory branch. Live KnownZero fails (B ahead); tip-tree
/// of pre-rebase A differs from A' after rebase onto parent files.
/// Cherry-equivalence of parked A must still clear task A without
/// letting B satisfy the gate.
#[test]
fn rebased_integrated_a_with_later_unmerged_b_still_closes_a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Parent advances; rebase A→A'; integrate A'.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    let tip_a_prime = rev_parse_local(p, "HEAD");
    assert_ne!(anchor_a, tip_a_prime, "precondition: rebase rewrites SHA");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    // Serial task B unmerged on the same factory branch.
    std::fs::write(p.join("b.rs"), "// b task B unmerged\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(_)
        ),
        "precondition: live tip carries B — KnownZero path must not apply"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: pre-rebase A still ancestry-stranded"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: tip-tree of pre-rebase A is not on main after \
             rebase onto parent-with-other (trees differ)"
    );
    assert!(
        commit_patches_cherry_equivalent_on_parent(p, &anchor_a, "main"),
        "precondition: patch of A must be cherry-equivalent on main via A'"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A must close after A' integrated even with later unmerged \
             B on live factory HEAD (cas-5485 P2), got {out:?}"
    );
}

/// cas-5485 P2 safety: later unmerged B must not clear close for an
/// anchor whose patches are still absent from the parent.
#[test]
fn later_unmerged_b_does_not_satisfy_unintegrated_anchor_a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Anchor A — never integrated (no rebase, no merge).
    std::fs::write(p.join("a.rs"), "// a only on factory\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A never integrated"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Task B on same branch — also unmerged.
    std::fs::write(p.join("b.rs"), "// b\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B"]);

    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, &anchor_a, "main"),
        "precondition: A's patch is not on main"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "unintegrated A must still Reject even when live HEAD has later \
             commits (B must not satisfy A), got {out:?}"
    );
}

#[test]
fn cherry_equivalent_fails_closed_on_missing_ref() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, "factory/ghost", "main"),
        "missing commit-ish must fail closed"
    );
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, "factory/worker", "no-such-parent"),
        "missing parent must fail closed"
    );
}

// --- cas-38e2: stale local parent-branch ref vs. origin ----------------

fn rev_parse(dir: &std::path::Path, refname: &str) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", refname])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "rev-parse {refname} failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Reproduces the exact live incident (cas-38e2 AC): the worker's
/// commit was merged into the epic branch and PUSHED to origin (so
/// `origin/<parent_branch>` genuinely contains it), but this repo's
/// LOCAL `<parent_branch>` ref is still at the pre-merge tip — the gate
/// must not bounce off that stale local view when origin already has
/// the work.
#[test]
fn stale_local_parent_branch_falls_back_to_origin_and_proceeds() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    // Snapshot the epic branch's pre-merge tip before anything lands.
    let old_epic_tip = rev_parse(p, "epic/x");

    // Worker's commit on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    // Supervisor (simulated in the same repo): merge + push epic/x to
    // origin. This is what makes `origin/epic/x` genuinely contain the
    // work.
    git(p, &["checkout", "-q", "epic/x"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker",
        ],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    // Now force the LOCAL epic/x ref back to the pre-merge tip —
    // simulating the closing worker's own checkout not having observed
    // the merge, while `origin/epic/x` (already fetched via the push
    // above) still correctly reflects it.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["branch", "-f", "epic/x", &old_epic_tip]);

    // Precondition: the LOCAL epic/x view alone really would strand
    // this close (proves the test exercises the origin-fallback path,
    // not a no-op).
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x must look stranded before the origin fallback kicks in"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a commit already reachable from origin/epic/x must not bounce off \
             a stale local epic/x ref, got {out:?}"
    );
}

/// Negative control: `origin/<parent_branch>` exists but genuinely does
/// NOT contain the worker's commit either — the fallback must not
/// paper over a real integration gap.
#[test]
fn origin_parent_branch_without_the_commit_still_rejects() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Push epic/x to origin BEFORE the worker's commit exists — origin
    // has a real ref for epic/x, but it's never seen this work.
    git(p, &["push", "-q", "origin", "epic/x"]);

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit"),
                "expected stranded count of 1: {msg}"
            );
        }
        other => panic!(
            "commit reachable from neither local nor origin epic/x must still reject, got {other:?}"
        ),
    }
}

/// No `origin` remote configured at all (the common local-only dev/test
/// case) — the best-effort fetch + origin lookup must no-op gracefully,
/// with behavior identical to before cas-38e2.
#[test]
fn no_origin_remote_configured_degrades_to_existing_behavior() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "no-origin-remote case must still reject on the real stranded commit, got {out:?}"
    );
}

// --- cas-f522: origin-parent ancestry fallback fail-closed on Unknown ---

/// AC1: origin/<parent> KnownZero is the only origin-ancestry signal that
/// may authorize close when local parent still looks stranded. Pins the
/// success-bearing helper (not fail-open count==0) for the happy path.
#[test]
fn origin_parent_known_zero_authorizes_close_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    let old_epic_tip = rev_parse(p, "epic/x");

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    git(p, &["checkout", "-q", "epic/x"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker",
        ],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["branch", "-f", "epic/x", &old_epic_tip]);

    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x still looks stranded"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::KnownZero
        ),
        "precondition: origin/epic/x must be KnownZero vs factory tip"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "origin/<parent> KnownZero must authorize close despite stale local parent, got {out:?}"
    );
}

/// AC2: when origin/<parent> exists but merge-base is unknowable
/// (unrelated histories), legacy count fail-opens to 0 — that must NOT
/// authorize close. Unknown never masquerades as integration.
#[test]
fn origin_parent_unknown_merge_base_rejects_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    // Unmerged factory work so local parent ancestry is KnownPositive.
    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a (never integrated)"]);

    // Push an UNRELATED orphan tip as origin/epic/x so the origin ref
    // exists but cannot compute merge-base with factory/worker.
    git(p, &["checkout", "-q", "--orphan", "origin-orphan"]);
    let _ = crate::bounded_process::Command::new("git")
        .args(["rm", "-rf", "--cached", "."])
        .current_dir(p)
        .output();
    // Clear the worktree so the orphan commit is pure.
    for entry in std::fs::read_dir(p).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
    std::fs::write(p.join("orphan.txt"), "unrelated origin tip\n").unwrap();
    git(p, &["add", "orphan.txt"]);
    git(p, &["commit", "-q", "-m", "orphan origin epic tip"]);
    // Publish orphan as epic/x on origin (creates origin/epic/x tracking).
    git(p, &["push", "-q", "origin", "HEAD:epic/x"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    // Ensure remote-tracking ref is present without re-fetching local epic.
    git(
        p,
        &["fetch", "-q", "origin", "epic/x:refs/remotes/origin/epic/x"],
    );

    assert!(
        git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must resolve"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x must still strand the factory tip"
    );
    // Pin the fail-open hole under test.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
        0,
        "precondition: legacy count fail-opens to 0 on unknowable origin merge-base"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown for origin merge-base failure"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "origin-parent Unknown (failed merge-base) must not authorize close, got {out:?}"
    );
}

/// AC2 variant: origin/<parent> ref missing entirely — no origin rescue;
/// gate must still Reject on the real local stranded work (not treat
/// absence as KnownZero).
#[test]
fn origin_parent_missing_ref_does_not_authorize_close_cas_f522() {
    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    // Remote present but never pushed — origin/epic/x does not resolve.
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    assert!(
        !git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must be missing"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::Unknown
        ),
        "missing origin ref must be Unknown, not zero"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "missing origin/<parent> must not authorize close, got {out:?}"
    );
}

/// AC3: origin/<parent> KnownPositive (genuinely unmerged vs origin) rejects.
/// Strengthens the existing negative control with the success-bearing helper.
#[test]
fn origin_parent_known_positive_rejects_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::KnownPositive(1)
        ),
        "precondition: origin must report KnownPositive(1)"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "origin KnownPositive must reject, got {out:?}"
    );
}

/// cas-93e8: a worker commit that is reachable only from the local target
/// branch must not satisfy the close gate. The local target can be ahead
/// because a worker committed in the primary checkout during merge
/// recovery; only origin/<target> is shared integration evidence for a
/// normal trunk target.
#[test]
fn local_only_trunk_merge_does_not_satisfy_close_gate_cas_93e8() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Establish origin/main at the pre-delivery tip.
    git(p, &["push", "-q", "origin", "main"]);

    std::fs::write(p.join("local-only.rs"), "// only on local main\n").unwrap();
    git(p, &["add", "local-only.rs"]);
    git(p, &["commit", "-q", "-m", "worker delivery"]);
    let worker_tip = rev_parse(p, "factory/worker");

    // Simulate the unsafe recovery: merge the worker into local main but
    // leave origin/main at the old tip.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "local merge"],
    );
    let local_main_tip = rev_parse(p, "main");
    assert!(
        git_commit_is_ancestor(p, &worker_tip, "main"),
        "precondition: worker tip must be reachable from local main"
    );
    assert!(
        !git_commit_is_ancestor(p, &worker_tip, "origin/main"),
        "precondition: worker tip must not be reachable from origin/main"
    );
    assert_ne!(
        local_main_tip,
        rev_parse(p, "origin/main"),
        "precondition: local main must be ahead of origin/main"
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "local-only trunk integration must reject until origin/main carries the work, got {out:?}"
    );
}
