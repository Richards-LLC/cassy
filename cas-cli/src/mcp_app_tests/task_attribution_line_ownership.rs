//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/task_attribution/tests.rs` that need the `cas` application.

use cas_types::{Task, TaskRisk, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_evolution;
use crate::mcp::tools::core::task::lifecycle::close_ops::task_attribution::tests::{
    commit, fixture, git, parallel_merge_fixture, window,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, delivery_content_presence_on_target, render_close_diff_stat,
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

#[tokio::test]
async fn receipt_upper_boundary_excludes_later_sibling_commit() {
    use crate::mcp::CasService;

    let dir = fixture();
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let p = dir.path();
    commit(p, "first.md", "first\n", "first part");
    let receipt = commit(p, "second.md", "second\n", "second part");
    commit(p, "sibling.rs", "foreign\n", "cas-sibling: other task");
    let stat = render_close_diff_stat(p, "main", Some(&window()), Some(&receipt));
    assert!(
        stat.contains("first.md") && stat.contains("second.md") && !stat.contains("sibling.rs"),
        "{stat}"
    );

    git(p, &["reset", "--hard", &receipt]);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-m", "merge delivered task", "factory/worker"]);
    git(p, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(p, &["update-ref", "refs/remotes/origin/factory/worker", &receipt]);
    std::fs::write(p.join(".git/info/exclude"), ".cas/\n").unwrap();
    let root = crate::store::init_cas_dir(p).unwrap();
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = false\n[verification]\nenabled = false\n").unwrap();
    env.set("CAS_ROOT", &root);
    let wt = root.join("worktrees/worker");
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(p, &["worktree", "add", "-q", "-b", "factory/worker-cas-next", wt.to_str().unwrap(), "main"]);
    let next_tip = commit(&wt, "next.md", "unrelated work\n", "follow-up on another task");
    let store = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-taskb".into(), "Delivered task".into());
    task.created_at = window().task_floor;
    task.depth = cas_types::TaskDepth::Light;
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(receipt.clone());
    task.deliverables.parked_branch = Some("factory/worker".into());
    store.add(&task).unwrap();
    let mut next = Task::new("cas-next".into(), "Active next task".into());
    next.status = TaskStatus::InProgress;
    next.assignee = Some("worker".into());
    next.deliverables.factory_branch_anchor = Some(next_tip.clone());
    next.deliverables.parked_branch = Some("factory/worker-cas-next".into());
    store.add(&next).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "worker".into(), "worker".into(), cas_types::AgentRole::Worker,
    )).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("worker".into());
    let service = CasService::new(core, None);
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "delivery already merged",
    })).unwrap();
    let result = service.task(Parameters(request)).await.unwrap();
    let text = result.content.into_iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    let detail = if let Some((_, reference)) = text.split_once("Details: ") {
        let path = reference.split_once(" (SHA-256 ").unwrap().0;
        std::fs::read_to_string(path).expect("close detail artifact exists")
    } else {
        text
    };
    assert!(detail.contains("first.md") && detail.contains("second.md"), "{detail}");
    assert!(
        !detail.contains("next.md"),
        "next task's diff was attributed to the old delivery: {detail}"
    );
    assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Closed);
    assert_eq!(store.get(&next.id).unwrap().status, TaskStatus::InProgress);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), next_tip);
}
