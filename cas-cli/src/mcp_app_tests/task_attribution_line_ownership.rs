//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/task_attribution/tests.rs` that need the `cas` application.

use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_evolution;
use crate::mcp::tools::core::task::lifecycle::close_ops::task_attribution::tests::{
    commit, fixture, git, parallel_merge_fixture,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, delivery_content_presence_on_target,
};

#[test]
fn parallel_ordinary_edit_records_actual_side_commit_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "render(title, disabled);\n",
        "render(delivered_title, disabled);\n",
        "render(title, described);\n",
        "render(delivered_title, described);\n",
    );
    let side = git(dir.path(), &["rev-parse", "main^1"]);
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![side]
        }
    );
}

#[test]
fn conflicting_parallel_edits_cannot_certify_merge_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "render(title, disabled);\n",
        "render(delivered_title, disabled);\n",
        "render(replaced_title, disabled);\n",
        "render(delivered_title, described);\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn parallel_import_union_preserves_every_parent_name_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "import { Alpha, Beta } from \"./api\";\n",
        "import { Beta, Delivery, Alpha } from \"./api\";\n",
        "import { Alpha, Side, Beta } from \"./api\";\n",
        "import { Beta, Delivery, Side, Alpha } from \"./api\";\n",
    );
    let side = git(dir.path(), &["rev-parse", "main^1"]);
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![side]
        }
    );
}

#[test]
fn parallel_import_union_cannot_restore_removed_name_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "import { Alpha, ADMIN, Beta } from \"./api\";\n",
        "import { Alpha, Delivery, Beta } from \"./api\";\n",
        "import { Alpha, ADMIN, Side, Beta } from \"./api\";\n",
        "import { Alpha, Delivery, ADMIN, Side, Beta } from \"./api\";\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn parallel_edit_cannot_restore_removed_privilege_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "grant(user, ADMIN); render(title);\n",
        "grant(user); render(title);\n",
        "grant(user, ADMIN); render(described);\n",
        "grant(user, ADMIN); render(described);\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn parallel_edit_requires_final_survival_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "render(title, disabled);\n",
        "render(delivered_title, disabled);\n",
        "render(title, described);\n",
        "render(delivered_title, described);\n",
    );
    commit(dir.path(), "copy.txt", "", "delete combined delivery");
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn parallel_complete_block_evolution_records_side_commit_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "base();\ntimeout(10);\n",
        "delivered();\ntimeout(10);\n",
        "base();\ntimeout(30);\nretry();\n",
        "delivered();\ntimeout(30);\nretry();\n",
    );
    let side = git(dir.path(), &["rev-parse", "main^1"]);
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["copy.txt".into()]
        }
    );
    // Anchor ownership in the timeout before the side fork, then force
    // its actual edit through a merge where the sibling route is lost.
    let base = git(dir.path(), &["rev-parse", &format!("{delivery}^1")]);
    assert_eq!(
        delivery_evolution::line_content_presence(
            dir.path(),
            &format!("{base}^1"),
            &base,
            "main",
            "copy.txt"
        )
        .unwrap(),
        Some(DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![delivery, side]
        })
    );
}

#[test]
fn ordinary_loop_rewrite_spanning_closing_brace_supersedes_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "function labels() {\nfor (const item of group) {\nprepare();\n}\nbase();\nreturn labels;\n}\n",
        "baseline",
    );
    let delivery = commit(
        repo,
        "copy.txt",
        "function labels() {\nfor (const item of group) {\nprepare();\n}\ngroup.forEach((item) => {\nlabels.set(item, oldTag);\n});\nreturn labels;\n}\n",
        "cas-taskb: labels",
    );
    let edit = commit(
        repo,
        "copy.txt",
        "function labels() {\nfor (const item of group) {\nlabels.set(item, newTag);\n}\nreturn labels;\n}\n",
        "ordinary labels rewrite",
    );
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "HEAD"),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![edit]
        }
    );
    commit(
        repo,
        "copy.txt",
        "function labels() {\nfor (const item of group) {\n}\nreturn labels;\n}\n",
        "delete replacement",
    );
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "HEAD"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn merge_invention_without_ordinary_side_patch_rejects_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "render(title, disabled);\nneighbor();\n",
        "render(delivered_title, disabled);\nneighbor();\n",
        "render(title, disabled);\nother_neighbor();\n",
        "render(delivered_title, invented);\nother_neighbor();\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn union_cannot_restore_removed_baseline_list_member_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "Alpha, ADMIN, Beta,\nneighbor();\n",
        "Alpha, DeliveryProbe, Beta,\nneighbor();\n",
        "Alpha, ADMIN, SiblingProbe, Beta,\nneighbor();\n",
        "Alpha, ADMIN, DeliveryProbe, SiblingProbe, Beta,\nnew_neighbor();\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn union_cannot_introduce_items_absent_from_both_parents_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "Alpha, Beta,\n",
        "Alpha, DeliveryProbe, Beta,\n",
        "Alpha, SiblingProbe, Beta,\n",
        "Alpha, DeliveryProbe, SiblingProbe, Invented, Beta,\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn union_cannot_ignore_sibling_removal_of_baseline_item_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "Alpha, Beta,\n",
        "Alpha, DeliveryProbe, Beta,\n",
        "Alpha, SiblingProbe,\n",
        "Alpha, DeliveryProbe, SiblingProbe, Beta,\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn union_transport_still_requires_later_line_survival_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "Alpha, Beta,\n",
        "Alpha, DeliveryProbe, Beta,\n",
        "Alpha, SiblingProbe, Beta,\n",
        "Alpha, DeliveryProbe, SiblingProbe, Beta,\n",
    );
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["copy.txt".into()]
        }
    );
    commit(dir.path(), "copy.txt", "", "delete union line");
    assert_eq!(
        delivery_content_presence_on_target(dir.path(), &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn stale_merge_restoring_pre_delivery_superset_rejects_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "grant(user, ADMIN);\nneighbor();\n",
        "baseline authorization",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    let delivery = commit(
        repo,
        "copy.txt",
        "grant(user);\nneighbor();\n",
        "cas-taskb: restrict grant",
    );
    git(repo, &["checkout", "main"]);
    commit(
        repo,
        "copy.txt",
        "grant(user, ADMIN);\nstale_neighbor();\n",
        "stale branch edit",
    );
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "stale integration",
        ],
    );
    // The neighbor changes in the same hunk, defeating an exact inverse-block check.
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn commented_out_delivered_line_records_superseding_commit_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(
        repo,
        "copy.txt",
        "check_auth(user)?;\n",
        "cas-taskb: check authorization",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let commenting = commit(
        repo,
        "copy.txt",
        "// check_auth(user)?;\n",
        "disable authorization check",
    );
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![commenting],
        }
    );
}

#[test]
fn ordinary_line_extension_records_superseding_commit_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(repo, "copy.txt", "grant(user);\n", "cas-taskb: grant");
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let extension = commit(repo, "copy.txt", "grant(user, ADMIN);\n", "extend grant");
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![extension],
        }
    );
}

#[test]
fn revert_of_edit_then_delete_rejects_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(repo, "copy.txt", "delivered\nkeep\n", "cas-taskb: delivery");
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let edit = commit(repo, "copy.txt", "edited\nkeep\n", "edit delivery");
    git(repo, &["revert", "--no-edit", &edit]);
    commit(repo, "copy.txt", "keep\n", "delete without replacement");
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn deleting_one_duplicate_does_not_transfer_line_ownership_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "duplicate();\nseparator();\n",
        "baseline duplicate",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    let delivery = commit(
        repo,
        "copy.txt",
        "duplicate();\nseparator();\nduplicate();\n",
        "cas-taskb: second duplicate",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "duplicate();\nseparator();\n",
        "delete owned duplicate",
    );
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}

#[test]
fn unlabeled_inverse_patch_cannot_certify_supersession_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(
        repo,
        "copy.txt",
        "modern();\n",
        "cas-taskb: change existing line",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "old\n",
        "restore baseline with an ordinary subject",
    );
    assert_eq!(
        delivery_content_presence_on_target(repo, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        }
    );
}
