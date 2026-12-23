//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/awaiting_merge_anchor.rs` that need the `cas` application.

use cas_types::TaskStatus;

use crate::git_evidence::git_commit_is_ancestor;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::commit_receipt_gate::delivery_is_proven_on_parent;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::run_factory_branch_merge_gate;
use crate::mcp::tools::core::task::lifecycle::close_ops::epic_branch_status::render_epic_status_report;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::MergeStateGateOutcome;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    base_req, git, git_command, init_factory_repo, rev_parse_local, worker_task,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, collect_epic_branch_statuses, commit_is_merged_into_parent,
    delivery_content_presence_on_target,
};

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
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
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
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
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
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
    ));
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
