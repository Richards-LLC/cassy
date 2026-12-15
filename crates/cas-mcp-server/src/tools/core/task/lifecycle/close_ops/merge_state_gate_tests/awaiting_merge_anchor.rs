use super::*;

/// cas-b278 / GH #324: ancestry survives a later conflicting merge even
/// when that merge's resolution removes the delivery. Both the task close
/// gate and epic_status must inspect the current target tree, refuse the
/// false all-clear, and name the dropped path.
#[test]
// pin: Inspect actual Git-merged fixture content to distinguish a dropped delivery from a legitimate later source refactor.
fn reachable_anchor_with_dropped_content_blocks_close_and_epic_status_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");

    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\nimpl CreditsService {\n    pub fn restore_cancellation_wiped_promo_grant() {}\n}\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: restore wiped promo grant"],
    );
    let delivery = rev_parse_local(p, "HEAD");

    // A competing branch edits the same base file without the delivery.
    git(p, &["checkout", "-q", "-b", "factory/other", &base]);
    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\n// competing credits refactor\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "refactor: competing credits work"],
    );

    // Land the delivery first, then merge the competing branch and resolve
    // its conflict by dropping the delivery method — the exact #324 shape.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/other"])
        .status()
        .expect("start conflicting merge");
    assert!(
        !conflict.success(),
        "fixture must produce a real merge conflict"
    );
    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\n// competing credits refactor\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "merge: resolve credits without restore",
        ],
    );

    assert!(
        git_commit_is_ancestor(p, &delivery, "main"),
        "precondition: reachability remains true forever"
    );
    assert!(
        !std::fs::read_to_string(p.join("credits.rs"))
            .unwrap()
            .contains("restore_cancellation_wiped_promo_grant"),
        "precondition: delivery content is absent from the target tree"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["credits.rs".to_string()]
        }
    );
    assert!(
        commit_is_merged_into_parent(p, &delivery, "main"),
        "topology predicate must remain ancestry-only for established callers"
    );
    assert!(
        !delivery_is_proven_on_parent(p, &delivery, "main", None),
        "delivery authorization must add content proof to topology"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    let close = run_factory_branch_merge_gate(&task, &req, "main", p);
    match close {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("credits.rs"), "{message}");
        }
        other => panic!("reachable-but-dropped delivery must reject close, got {other:?}"),
    }

    let rows = collect_epic_branch_statuses(&[task], "main", p);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].dropped_paths, vec!["credits.rs".to_string()]);
    assert_eq!(
        rows[0].unmerged_count, 0,
        "content failure must not fabricate an unmerged commit count"
    );
    let report = render_epic_status_report("cas-epic", "main", &rows);
    assert!(report.contains("content dropped"), "{report}");
    assert!(report.contains("credits.rs"), "{report}");
    assert!(
        !report.contains("All child factory branches are merged"),
        "{report}"
    );
}

/// GH #495: generated shared-schema lanes can resolve a real conflict by
/// regenerating a strict superset at the integration tip. The delivery's
/// blocks remain byte-for-byte present, but another generated block may
/// split the original zero-context hunk. That is evolved delivery, not a
/// conflict resolution that dropped the worker's content.
#[test]
fn superset_conflict_resolution_preserves_delivery_content_gh_495() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "chore: seed schema"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel DeliveryOne {\n  id Int @id\n}\n\nmodel DeliveryTwo {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "feat: add delivery models"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/other", &base]);
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel OtherLane {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "feat: add other model"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/other"])
        .status()
        .expect("start conflicting schema merge");
    assert!(
        !conflict.success(),
        "fixture must produce a real merge conflict"
    );
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel DeliveryOne {\n  id Int @id\n}\n\nmodel RegeneratedSuperset {\n  id Int @id\n}\n\nmodel DeliveryTwo {\n  id Int @id\n}\n\nmodel OtherLane {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(
        p,
        &["commit", "-q", "-m", "merge: regenerate schema superset"],
    );

    assert!(git_commit_is_ancestor(p, &delivery, "main"));
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["schema.prisma".to_string()]
        },
        "the generated superset retains both delivery models"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// GH #597: reproduce the historical union merge without depending on the
/// cassy repository's own history. The worker delivery is the non-first
/// parent of a manual conflict resolution, and the supervisor follows the
/// merge with a fixup that removes a duplicate import while retaining the
/// delivery's tree effect.
#[test]
fn historical_union_merge_keeps_delivery_content_gh_597() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    Alpha, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(p.join("doctor.rs"), "use crate::factory::Doctor;\n").unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared files"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);

    std::fs::write(
        p.join("capability.rs"),
        "pub struct CapabilitySnapshot;\npub struct DeliveryProbe;\n",
    )
    .unwrap();
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    CapabilitySnapshot,\n    Alpha, DeliveryProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "capability.rs", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add capability delivery"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "main"]);
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    Alpha, SiblingProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::CapabilitySnapshot;\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add parallel delivery"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/worker"])
        .status()
        .expect("start supervisor union merge");
    assert!(!conflict.success(), "fixture must produce a merge conflict");
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    CapabilitySnapshot,\n    Alpha, DeliveryProbe, SiblingProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::CapabilitySnapshot;\nuse crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "merge: union parallel deliveries"],
    );

    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "doctor.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "fix: remove duplicate capability import",
        ],
    );
    let supervisor_fixup = rev_parse_local(p, "HEAD");

    assert!(git_commit_is_ancestor(p, &delivery, &supervisor_fixup));
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, &supervisor_fixup),
        DeliveryContentPresence::Present {
            paths: vec![
                "capability.rs".to_string(),
                "doctor.rs".to_string(),
                "exports.rs".to_string(),
            ]
        }
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// GH #597: two parallel lanes edit the same export-list line. The
/// supervisor resolves the merge by retaining both markers, which makes
/// the delivery line non-contiguous without dropping its symbols. The
/// close gate must accept the resulting union without an override.
#[test]
fn union_merged_parallel_delivery_proceeds_without_override_gh_597() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base =
        "pub use routing::{\n    Alpha, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let delivery = "pub use routing::{\n    CAPABILITY_A, CAPABILITY_B,\n    Alpha, DeliveryMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let sibling = "pub use routing::{\n    Alpha, OtherMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let union = "pub use routing::{\n    CAPABILITY_A, CAPABILITY_B,\n    Alpha, DeliveryMarker, OtherMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("exports.rs"), base).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed export list"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);

    std::fs::write(p.join("exports.rs"), delivery).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add delivery export"]);
    let delivery_commit = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "main"]);
    std::fs::write(p.join("exports.rs"), sibling).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add sibling export"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/worker"])
        .status()
        .expect("start union merge");
    assert!(!conflict.success(), "fixture must produce a merge conflict");
    std::fs::write(p.join("exports.rs"), union).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "merge: union parallel exports"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &delivery_commit, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["exports.rs".to_string()]
        }
    );
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery_commit);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// cas-b278 review amendment: reverse-apply failure after an ordinary
/// first-parent commit is intentional evolution, not evidence that a
/// merge resolution discarded the delivery. The close gate must proceed
/// and epic_status must name the superseding commit without asking a
/// worker to resurrect the older implementation.
#[test]
// pin: Inspect actual Git-merged fixture content to distinguish a dropped delivery from a legitimate later source refactor.
fn reachable_anchor_with_later_refactor_proceeds_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { legacy(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "feat: restore grant"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { modern(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: modernize restore"]);
    let refactor = rev_parse_local(p, "HEAD");

    assert!(git_commit_is_ancestor(p, &delivery, "main"));
    assert!(
        std::fs::read_to_string(p.join("credits.rs"))
            .unwrap()
            .contains("restore_grant"),
        "precondition: the delivery remains present in evolved form"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["credits.rs".to_string()],
            commits: vec![refactor.clone()],
        }
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "an explicitly evolved delivery must not hard-reject close"
    );

    let rows = collect_epic_branch_statuses(&[task], "main", p);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].unmerged_count, 0);
    assert!(rows[0].dropped_paths.is_empty());
    let evolution = rows[0]
        .content_evolution_note
        .as_deref()
        .expect("epic audit row should name intentional evolution");
    assert!(evolution.contains(&refactor), "{evolution}");
    let report = render_epic_status_report("cas-epic", "main", &rows);
    assert!(report.contains("merged (content evolved)"), "{report}");
    assert!(report.contains(&refactor), "{report}");
    assert!(!report.contains("content dropped"), "{report}");
}

/// A normal follow-up PR is commonly represented by a merge commit too.
/// Its side already descends from the delivery, which distinguishes it
/// from the stale competing side in the #324 loss fixture.
#[test]
fn reachable_anchor_with_descendant_refactor_merge_proceeds_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { legacy(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "feat: restore grant"]);
    let delivery = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    git(p, &["checkout", "-q", "-b", "factory/refactor"]);
    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { modern(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: modernize restore"]);
    let refactor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/refactor"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["credits.rs".to_string()],
            commits: vec![refactor],
        }
    );
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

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

#[test]
fn awaiting_merge_repark_advances_to_pushed_merge_that_restores_recorded_anchor() {
    use cas_store::TaskStore;

    let dir = init_factory_repo("worker");
    let p = dir.path();
    let branch = "factory/worker-cas-a0a0";
    git(p, &["branch", "-m", branch]);
    std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-a0a0): original delivery"]);
    let recorded = rev_parse_local(p, "HEAD");

    let remote_dir = tempfile::tempdir().unwrap();
    let remote = remote_dir.path().join("origin.git");
    git_command(remote_dir.path(), &["init", "--bare", "-q", remote.to_str().unwrap()])
        .status()
        .expect("initialize bare origin");
    git(p, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", branch]);

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// target update\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-b0b0): target update"]);
    git(p, &["push", "-q", "origin", "main"]);

    git(p, &["checkout", "-q", branch]);
    git(p, &["rebase", "-q", "main"]);
    let rewritten = rev_parse_local(p, "HEAD");
    assert_ne!(recorded, rewritten, "rebasing must rewrite the original delivery SHA");
    git(p, &["merge", "-q", "--no-ff", &recorded, "-m", "restore cas-a0a0 parked anchor"]);
    let restored_tip = rev_parse_local(p, "HEAD");
    assert_ne!(recorded, restored_tip);
    git(p, &["push", "-q", "origin", branch]);
    git(p, &["fetch", "-q", "origin"]);

    let mut parked = worker_task("worker");
    parked.id = "cas-a0a0".to_string();
    parked.status = TaskStatus::AwaitingMerge;
    parked.delivery_mode = cas_types::DeliveryMode::PushBranch;
    parked.deliverables.parked_branch = Some(branch.to_string());
    parked.deliverables.factory_branch_anchor = Some(recorded.clone());
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone()]);
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);

    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&restored_tip))
        .unwrap();

    assert_eq!(
        store.get(&parked.id).unwrap().deliverables.factory_branch_anchor,
        Some(restored_tip),
        "the new pushed tip should replace the old anchor after restoring it as a merge parent"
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
