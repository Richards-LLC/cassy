use super::*;
use std::path::Path;
use crate::bounded_process::Command;


#[test]
fn rebuilt_bundle_drop_never_hides_an_unfinished_proof_cas_2430() {
    let bundle = DeliveryContentPresence::Dropped { paths: vec!["hub-web/dist/app.js".into()] };
    let unknown = DeliveryContentPresence::Unknown { reason: "ancestry not proven".into() };
    assert!(matches!(
        judge_presence(Some(bundle), Some(unknown), |_| true),
        Some(DeliveryContentPresence::Unknown { .. })
    ));
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .env("GIT_AUTHOR_DATE", "2026-09-01T12:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-09-01T12:00:00Z")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}
fn commit(repo: &Path, file: &str, contents: &str, message: &str) -> String {
    std::fs::write(repo.join(file), contents).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "-qm", message]);
    git(repo, &["rev-parse", "HEAD"])
}
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    commit(dir.path(), "copy.txt", "old\n", "baseline");
    git(dir.path(), &["checkout", "-qb", "factory/worker"]);
    dir
}
fn window() -> TaskCommitReceiptWindow {
    let floor = chrono::DateTime::parse_from_rfc3339("2026-09-01T11:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: floor,
        task_floor: floor,
        basis: "fixture",
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-taskb".into()),
            known_commits: vec![],
        },
    }
}

fn parallel_merge_fixture(
    base: &str,
    delivered: &str,
    sibling: &str,
    merged: &str,
) -> (tempfile::TempDir, String) {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", base, "list baseline");
    git(repo, &["branch", "-f", "main", "HEAD"]);
    let delivery = commit(repo, "copy.txt", delivered, "cas-taskb: delivery list");
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", sibling, "sibling list");
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "--no-commit",
            "-s",
            "ours",
            "factory/worker",
        ],
    );
    commit(repo, "copy.txt", merged, "integrate list resolution");
    (dir, delivery)
}

fn draft_handoff_fixture(
    delete_draft: bool,
    foreign_delete: bool,
    lose_after: bool,
    restore_baseline: bool,
) -> (tempfile::TempDir, String) {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", "base();\nkept();\n", "baseline");
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
        repo,
        "copy.txt",
        "draft();\nkept();\n",
        "cas-taskb: initial draft",
    );
    if delete_draft {
        commit(
            repo,
            "copy.txt",
            "kept();\n",
            if foreign_delete {
                "cas-aaaa: remove foreign work"
            } else {
                "cas-taskb: retire obsolete draft"
            },
        );
    }
    commit(
        repo,
        "copy.txt",
        "final();\nkept();\n",
        "cas-taskb: revised delivery",
    );
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", "target();\nkept();\n", "target work");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let handoff = commit(
        repo,
        "copy.txt",
        if restore_baseline {
            "base();\nnovel_neighbor();\nkept();\n"
        } else {
            "handoff();\nkept();\n"
        },
        "cas-taskb: QA resolution",
    );
    git(repo, &["checkout", "main"]);
    if lose_after {
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "-s",
                "ours",
                "factory/worker",
                "-m",
                "lose handoff",
            ],
        );
    } else {
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
    }
    (dir, handoff)
}

#[test]
fn task_internal_replacement_proves_final_handoff_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(false, false, false, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert!(
        matches!(merge_tip_content_presence(dir.path(), "main", &handoff,
        Some(&window), &window.identity, None), Some(DeliveryContentPresence::Superseded { commits, .. })
        if commits.contains(&handoff))
    );
}

fn mixed_handoff_fixture(drop_present_path: bool) -> (tempfile::TempDir, String, String) {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", "base();\n", "baseline copy");
    commit(repo, "other.txt", "base_other();\n", "baseline other");
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(repo, "copy.txt", "draft();\n", "cas-taskb: draft copy");
    commit(
        repo,
        "other.txt",
        "draft_other();\n",
        "cas-taskb: draft other",
    );
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", "target();\n", "target copy");
    commit(repo, "other.txt", "target_other();\n", "target other");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    std::fs::write(repo.join("copy.txt"), "handoff();\n").unwrap();
    git(repo, &["add", "copy.txt"]);
    let handoff = commit(
        repo,
        "other.txt",
        "handoff_other();\n",
        "cas-taskb: QA resolution",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let evolution = commit(repo, "other.txt", "evolved_other();\n", "evolve other");
    if drop_present_path {
        commit(repo, "copy.txt", "", "delete copy after handoff");
    }
    (dir, handoff, evolution)
}

#[test]
fn mixed_resolution_preserves_present_path_authorization_cas_0930() {
    let (dir, handoff, evolution) = mixed_handoff_fixture(false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    let measured = merge_tip_content_presence(
        dir.path(),
        "main",
        &handoff,
        Some(&window),
        &window.identity,
        None,
    );
    assert!(
        matches!(&measured, Some(DeliveryContentPresence::Superseded { paths, commits })
        if paths.contains(&"copy.txt".to_string()) && paths.contains(&"other.txt".to_string())
        && commits.contains(&handoff) && commits.contains(&evolution)),
        "{measured:?}"
    );
}

#[test]
fn mixed_resolution_cannot_authorize_dropped_neighbour_cas_0930() {
    let (dir, handoff, _) = mixed_handoff_fixture(true);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()],
        })
    );
}

#[test]
fn deletion_of_baseline_is_not_retired_draft_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "base();\nold_baseline();\nkept();\n",
        "baseline",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
        repo,
        "copy.txt",
        "draft();\nold_baseline();\nkept();\n",
        "cas-taskb: draft",
    );
    commit(
        repo,
        "copy.txt",
        "draft();\nkept();\n",
        "cas-taskb: delete baseline",
    );
    git(repo, &["checkout", "main"]);
    commit(
        repo,
        "copy.txt",
        "target();\nold_baseline();\nkept();\n",
        "target",
    );
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let handoff = commit(
        repo,
        "copy.txt",
        "handoff();\nkept();\n",
        "cas-taskb: QA resolution",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "handoff();\nold_baseline();\nkept();\n",
        "restore deleted baseline",
    );
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            repo,
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()],
        })
    );
}

#[test]
fn retired_draft_requires_surviving_handoff_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(true, false, false, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    let retirement = git(dir.path(), &["rev-parse", &format!("{handoff}^1^1")]);
    let observed = merge_tip_content_presence(
        dir.path(),
        "main",
        &handoff,
        Some(&window),
        &window.identity,
        None,
    );
    assert!(
        matches!(&observed, Some(DeliveryContentPresence::Superseded { commits, .. })
        if commits.contains(&retirement) && commits.contains(&handoff)),
        "retirement={retirement} handoff={handoff} observed={observed:?}"
    );
}

#[test]
fn post_handoff_merge_loss_cannot_retire_draft_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(false, false, true, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

#[test]
fn draft_retirement_cannot_prove_missing_final_path_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(true, false, true, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

#[test]
fn foreign_pre_handoff_deletion_cannot_retire_owner_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(true, true, false, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

#[test]
fn retired_draft_baseline_restore_with_novel_neighbor_rejects_cas_0930() {
    let (dir, handoff) = draft_handoff_fixture(true, false, false, true);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

#[test]
fn ordinary_anchor_gets_task_owned_integration_resolution_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", "6. original item\n", "baseline");
    git(repo, &["branch", "-f", "main", "HEAD"]);
    let delivery = commit(repo, "copy.txt", "6. delivered item\n", "cas-taskb: docs");
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", "6. other item\n", "target item");
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "--no-commit",
            "-s",
            "ours",
            "factory/worker",
        ],
    );
    let integration = commit(
        repo,
        "copy.txt",
        "6. other item\n7. delivered item\n",
        "cas-taskb: integrate docs",
    );
    assert_eq!(
        ordinary_anchor_content_presence(repo, "main", &delivery, &window().identity),
        DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![integration]
        }
    );
}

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
fn parallel_block_partial_deletion_rejects_cas_0930() {
    let (dir, delivery) = parallel_merge_fixture(
        "base();\ntimeout(10);\n",
        "delivered();\ntimeout(10);\n",
        "base();\ntimeout(30);\nretry();\n",
        "delivered();\ntimeout(30);\nretry();\n",
    );
    let base = git(dir.path(), &["rev-parse", &format!("{delivery}^1")]);
    commit(
        dir.path(),
        "copy.txt",
        "delivered();\ntimeout(30);\n",
        "lose retry",
    );
    assert_eq!(
        delivery_evolution::line_content_presence(
            dir.path(),
            &format!("{base}^1"),
            &base,
            "main",
            "copy.txt"
        )
        .unwrap(),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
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
fn resolution_owns_novel_lines_not_imported_side_lines_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "base_owned();\nbase_inherited();\n",
        "baseline",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
        repo,
        "copy.txt",
        "worker();\nbase_inherited();\n",
        "cas-taskb: delivery",
    );
    git(repo, &["checkout", "main"]);
    commit(
        repo,
        "copy.txt",
        "target();\ninherited();\n",
        "target changes",
    );
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let tip = commit(
        repo,
        "copy.txt",
        "resolved();\ninherited();\n",
        "cas-taskb: QA resolution",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "resolved();\n",
        "delete unrelated imported side line",
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![tip]
        })
    );
}

#[test]
fn explicit_resolution_receipt_may_discuss_other_tasks_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "base_owned();\nbase_inherited();\n",
        "baseline",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
        repo,
        "copy.txt",
        "worker();\nbase_inherited();\n",
        "cas-taskb: delivery",
    );
    git(repo, &["checkout", "main"]);
    commit(
        repo,
        "copy.txt",
        "target();\ninherited();\n",
        "target changes",
    );
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let tip = commit(
        repo,
        "copy.txt",
        "resolved();\ninherited();\n",
        "cas-taskb: QA resolution\n\nIntegrates cas-aaaa and preserves cas-bbbb behaviour.",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "resolved();\n",
        "delete unrelated imported side line",
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![tip]
        })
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
fn earlier_worker_resolution_cannot_revive_deleted_content_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", "worker();\n", "cas-taskb: delivery");
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", "target();\n", "target edit");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    commit(
        repo,
        "copy.txt",
        "resolved();\n",
        "unnamed worker resolution",
    );
    commit(
        repo,
        "follow-up.rs",
        "follow_up();\n",
        "cas-taskb: follow up",
    );
    git(repo, &["checkout", "main"]);
    commit(repo, "target.rs", "target();\n", "advance target");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "main", "-m", "cas-taskb: target sync"],
    );
    let tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "copy.txt",
        "",
        "delete resolution without replacement",
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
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
fn task_owned_resolution_cannot_restore_stale_superset_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(
        repo,
        "copy.txt",
        "grant(user, ADMIN);\nneighbor();\n",
        "baseline authorization",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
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
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let tip = commit(
        repo,
        "copy.txt",
        "grant(user, ADMIN);\nnovel_neighbor();\n",
        "cas-taskb: stale resolution",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_resolution_paths(repo, &tip, &window.identity).unwrap(),
        vec!["copy.txt"]
    );
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

fn expanded_grant_resolution_fixture(
    adjacent: bool,
    novel_grant: bool,
) -> (tempfile::TempDir, String) {
    let dir = fixture();
    let repo = dir.path();
    let separation = if adjacent {
        ""
    } else {
        "kept_one();\nkept_two();\n"
    };
    commit(
        repo,
        "copy.txt",
        &format!("grant(user, ADMIN);\n{separation}old_qa();\n"),
        "baseline authorization",
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    commit(
        repo,
        "copy.txt",
        &format!("grant(user);\n{separation}old_qa();\n"),
        "cas-taskb: restrict grant",
    );
    git(repo, &["checkout", "main"]);
    commit(
        repo,
        "copy.txt",
        &format!("grant(user, ADMIN, audit);\n{separation}foreign_qa();\n"),
        "expand baseline grant",
    );
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    let grant = if novel_grant {
        "grant(user, audit);"
    } else {
        "grant(user, ADMIN, audit);"
    };
    let handoff = commit(
        repo,
        "copy.txt",
        &format!("{grant}\n{separation}novel_qa();\n"),
        "cas-taskb: QA resolution",
    );
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    (dir, handoff)
}

#[test]
fn task_owned_resolution_cannot_import_expanded_stale_grant_cas_0930() {
    let (dir, handoff) = expanded_grant_resolution_fixture(false, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_resolution_paths(dir.path(), &handoff, &window.identity).unwrap(),
        vec!["copy.txt"]
    );
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()],
        })
    );
}

#[test]
fn adjacent_novel_resolution_cannot_own_imported_stale_grant_cas_0930() {
    let (dir, handoff) = expanded_grant_resolution_fixture(true, false);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_resolution_paths(dir.path(), &handoff, &window.identity).unwrap(),
        vec!["copy.txt"]
    );
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()],
        })
    );
}

#[test]
fn task_owned_novel_grant_resolution_records_supersession_cas_0930() {
    let (dir, handoff) = expanded_grant_resolution_fixture(false, true);
    let mut window = window();
    window.identity.known_commits.push(handoff.clone());
    assert_eq!(
        merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None
        ),
        Some(DeliveryContentPresence::Superseded {
            paths: vec!["copy.txt".into()],
            commits: vec![handoff],
        })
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
fn revert_of_task_commit_rejects_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(repo, "copy.txt", "delivery\n", "cas-taskb: delivery");
    git(repo, &["revert", "--no-edit", &delivery]);
    git(repo, &["checkout", "main"]);
    commit(repo, "target.rs", "target();\n", "advance target");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "main", "-m", "cas-taskb: target sync"],
    );
    let tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}

#[test]
fn merge_tip_cannot_supersede_non_resolution_path_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "lost.rs", "delivered();\n", "cas-taskb: delivery");
    commit(repo, "qa.rs", "worker();\n", "cas-taskb: QA path");
    git(repo, &["checkout", "main"]);
    commit(repo, "qa.rs", "target();\n", "advance QA path");
    git(repo, &["checkout", "factory/worker"]);
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    std::fs::remove_file(repo.join("lost.rs")).unwrap();
    std::fs::write(repo.join("qa.rs"), "novel_resolution();\n").unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "cas-taskb: QA resolution"]);
    let tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    commit(
        repo,
        "lost.rs",
        "unrelated_later_edit();\n",
        "later main edit",
    );
    let mut window = window();
    window.identity.known_commits.push(tip.clone());
    assert_eq!(
        merge_resolution_paths(repo, &tip, &window.identity).unwrap(),
        vec!["qa.rs"]
    );
    assert_eq!(
        merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["lost.rs".into()]
        })
    );
}

#[test]
fn clean_auto_merge_path_is_not_resolution_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "copy.txt", "worker\nold\n", "unnamed worker change");
    git(repo, &["checkout", "main"]);
    commit(repo, "copy.txt", "old\ntarget\n", "unnamed target change");
    git(repo, &["checkout", "factory/worker"]);
    git(repo, &["merge", "--no-ff", "main", "-m", "cas-taskb: sync"]);
    let tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
    );
    let identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some("cas-taskb".into()),
        known_commits: vec![tip.clone()],
    };
    assert!(
        merge_resolution_paths(repo, &tip, &identity)
            .unwrap()
            .is_empty()
    );
    assert!(merge_tip_content_presence(repo, "main", &tip, None, &identity, None).is_none());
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
fn override_naming_dropping_merge_rejects_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    let delivery = commit(repo, "copy.txt", "delivery\n", "cas-taskb: delivery");
    git(repo, &["checkout", "main"]);
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "drop delivery",
        ],
    );
    let dropping = git(repo, &["rev-parse", "HEAD"]);
    let review =
        format!("reviewed-drop: {dropping} -- should not count its second-parent diff");
    let error = validated_delivery_drop_review(
        repo,
        &delivery,
        "main",
        &["copy.txt".into()],
        Some(&review),
    )
    .unwrap_err();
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

#[test]
fn merge_resolution_itself_is_task_content_cas_0930() {
    let dir = fixture();
    let repo = dir.path();
    commit(repo, "work.rs", "legacy();\n", "cas-taskb: delivery");
    git(repo, &["checkout", "main"]);
    git(repo, &["merge", "--no-ff", "--no-commit", "factory/worker"]);
    let merge = commit(repo, "work.rs", "modern();\n", "cas-taskb: QA resolution");
    let mut window = window();
    window.identity.known_commits.push(merge.clone());
    assert_eq!(
        merge_tip_content_presence(repo, "main", &merge, Some(&window), &window.identity, None),
        Some(DeliveryContentPresence::Superseded {
            paths: vec!["work.rs".into()],
            commits: vec![merge.clone()],
        })
    );
}

#[test]
fn the_delivery_base_is_the_first_parent_of_the_earliest_task_commit() {
    let dir = fixture();
    let p = dir.path();
    let parent = git(p, &["rev-parse", "HEAD"]);
    let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");

    let base = delivery_base(p, "main", &window(), Some(&tip))
        .expect("an attributable delivery must yield a base");
    assert_eq!(
        base, parent,
        "the base is the commit the delivery is measured against, not the delivery itself"
    );
}

#[test]
fn the_delivery_base_survives_a_merge_into_the_target_before_close() {
    // cas-9c1e: the exact shape that made the close gate unsatisfiable.
    // `merge-base(HEAD, main)` becomes the delivery commit once the
    // supervisor merges, which would leave an empty proof surface.
    let dir = fixture();
    let p = dir.path();
    let parent = git(p, &["rev-parse", "HEAD"]);
    let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge worker",
            "factory/worker",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    assert_eq!(
        git(p, &["merge-base", "HEAD", "main"]),
        tip,
        "precondition: the old merge-base rule would have returned the delivery commit"
    );
    assert_eq!(
        delivery_base(p, "main", &window(), Some(&tip)).as_deref(),
        Some(parent.as_str()),
        "the base must still be the delivery's own first parent after the merge"
    );
    assert!(
        !paths(p, "main", &window(), Some(&tip))
            .expect("paths must resolve")
            .is_empty(),
        "the proof surface must not be empty: that is what made the gate unsatisfiable"
    );
}

#[test]
fn qa_attribution_ignores_incoming_merge_and_whitespace_only_vue_gh_1037() {
    let dir = fixture();
    let repo = dir.path();
    assert_eq!(qa_paths(repo, "main", &window(), None), None);
    git(repo, &["checkout", "-q", "main"]);
    commit(
        repo,
        "incoming.vue",
        "<template><p>Incoming</p></template>\n",
        "staging UI",
    );
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(
        repo,
        &["merge", "-q", "--no-ff", "-m", "sync staging", "main"],
    );
    let merge_tip = git(repo, &["rev-parse", "HEAD"]);
    // GH #1037 and cas-2664 (7) state the same fact from two gates:
    // `incoming.vue` reached the lane through a merge of the target, so
    // it is target content, not this task's delivery. QA must not demand
    // evidence for it (#1037), and proof/attribution must not charge it
    // to the task (cas-2664). This assertion used to pin the raw-path
    // behaviour that predates cas-2664; both views now exclude it.
    assert!(
        !paths(repo, "main", &window(), Some(&merge_tip))
            .unwrap()
            .contains(&"incoming.vue".into())
    );
    // The empty QA set stays authoritative (`Some`), not "unattributable"
    // (`None`), so the QA gate cannot fall back to the merge's whole diff.
    assert_eq!(
        qa_paths(repo, "main", &window(), Some(&merge_tip)),
        Some(vec![])
    );

    commit(
        repo,
        "app.vue",
        "<template><p>Hello</p></template>\n",
        "initial UI",
    );
    let base = git(repo, &["rev-parse", "HEAD"]);
    std::fs::write(
        repo.join("app.vue"),
        "<template> <p>Hello</p> </template>\n",
    )
    .unwrap();
    git(repo, &["add", "app.vue"]);
    git(repo, &["commit", "-qm", "format only"]);
    let formatted = git(repo, &["rev-parse", "HEAD"]);
    assert!(
        crate::qa_pass::delivery_content_paths(repo, &base, &formatted)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_delivery_base_does_not_move_when_the_checkout_does() {
    // The second observed failure: with the worker idle, the gate inspected
    // a checkout parked on another branch and demanded proof over that
    // branch's whole diff. The base must depend on the delivery, not on
    // whatever HEAD happens to be.
    let dir = fixture();
    let p = dir.path();
    let parent = git(p, &["rev-parse", "HEAD"]);
    let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");
    let from_worker = delivery_base(p, "main", &window(), Some(&tip));

    git(p, &["checkout", "-q", "main"]);
    assert_eq!(
        delivery_base(p, "main", &window(), Some(&tip)),
        from_worker,
        "the same delivery must resolve the same base from any checkout"
    );
    assert_eq!(from_worker.as_deref(), Some(parent.as_str()));
}

#[test]
fn a_multi_commit_unmerged_delivery_still_bases_on_its_branch_point() {
    // Guards the unchanged case: the base spans the whole delivery, not
    // just its last commit.
    let dir = fixture();
    let p = dir.path();
    let branch_point = git(p, &["rev-parse", "HEAD"]);
    commit(p, "first.rs", "one\n", "cas-taskb: first");
    let tip = commit(p, "second.rs", "two\n", "cas-taskb: second");

    assert_eq!(
        delivery_base(p, "main", &window(), Some(&tip)).as_deref(),
        Some(branch_point.as_str()),
        "an unmerged multi-commit delivery is proven from its branch point"
    );
    let changed = paths(p, "main", &window(), Some(&tip)).unwrap();
    assert!(
        changed.contains(&"first.rs".to_string()) && changed.contains(&"second.rs".to_string()),
        "both commits are in the surface: {changed:?}"
    );
}

#[test]
fn crate_names_are_not_foreign_task_ids() {
    let dir = fixture();
    let p = dir.path();
    commit(
        p,
        "crate_change.rs",
        "own\n",
        "fix cas-cli build and cas-core integration",
    );
    commit(p, "foreign.rs", "foreign\n", "cas-a1b2: unrelated task");
    // cas-26d0: squash PR numbers must not hide earlier trailing task tags.
    let squashed = commit(p, "squashed.rs", "foreign\n", "fix: unrelated delivery (cas-a1b2) (#123)");
    let bracketed = commit(p, "bracketed.rs", "foreign\n", "fix: unrelated delivery [cas-a1b2] (#124)");
    commit(
        p,
        "explicit.rs",
        "explicit\n",
        "cas-taskb: follow up on cas-a1b2",
    );
    let known = commit(p, "recorded.rs", "known\n", "cas-cafe: recorded delivery");
    let mut scope = window();
    scope.identity.known_commits.push(known);
    for sha in [squashed, bracketed] {
        assert!(commit_claims_another_task(p, &sha, &scope.identity),
            "trailing PR annotation must not hide task ownership: {sha}");
    }
    let stat = diff_stat(p, "main", &scope, None).unwrap().stat;
    assert!(
        stat.contains("crate_change.rs"),
        "crate wording must remain attributed: {stat}"
    );
    assert!(
        !stat.contains("foreign.rs") && !stat.contains("squashed.rs") && !stat.contains("bracketed.rs"),
        "other task IDs must remain excluded: {stat}"
    );
    assert!(
        stat.contains("explicit.rs") && stat.contains("recorded.rs"),
        "own task ID and known commit must take precedence: {stat}"
    );
}

#[test]
fn historical_record_receipt_requires_audited_supervisor_exception() {
    let dir = fixture();
    let p = dir.path();
    commit(
        p,
        "hotfix.rs",
        "pub fn fixed() {}\n",
        "hotfix delivered before record task",
    );
    git(p, &["checkout", "main"]);
    git(
        p,
        &["merge", "--no-ff", "factory/worker", "-m", "hotfix merge"],
    );
    let receipt = git(p, &["rev-parse", "HEAD"]);
    let mut scope = window();
    scope.not_before += chrono::Duration::days(2);
    scope.task_floor = scope.not_before;
    let _ = validate_task_commit_receipt(p, &receipt, "main", &scope)
            .unwrap_err();
    scope.supervisor_override_reason = Some("record previously delivered hotfix".into());
    validate_task_commit_receipt(p, &receipt, "main", &scope).unwrap();
    let outcome = check_zero_commit_close(
        p,
        "main",
        "cas-taskb",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&receipt),
        Some(&scope),
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
        "{outcome:?}"
    );
    // An epoch exception does not authorize an unmerged receipt.
    git(p, &["checkout", "factory/worker"]);
    let unmerged = commit(p, "other.rs", "unmerged\n", "another change");
    let _ = validate_task_commit_receipt(p, &unmerged, "main", &scope)
            .unwrap_err();
}

/// cas-aacc: a cancelled delivery explicitly assigned to a successor can
/// be re-landed unchanged, including a port whose subject names its sources.
#[test]
fn cancelled_delivery_transfers_only_to_its_successor_cas_aacc() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (status, successor, repo_selector, foreign_tail, integrated, allowed) in [
        (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", false, false, true),
        (TaskStatus::Cancelled, Some("cas-bbbc"), "project:handoff", false, false, false),
        (TaskStatus::Cancelled, Some("cas-bbbb5"), "project:handoff", false, false, false),
        (TaskStatus::Cancelled, None, "project:handoff", false, false, false),
        (TaskStatus::Open, Some("cas-bbbb"), "project:handoff", false, false, false),
        (TaskStatus::Cancelled, Some("cas-bbbb"), "project:another", false, false, false),
        (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", true, false, false),
        (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", false, true, true),
    ] {
        let dir = fixture();
        let repo = dir.path();
        std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='handoff'\n").unwrap();
        let base = git(repo, &["rev-parse", "main"]);
        let first = commit(repo, "one.rs", "first\n", "fix(cas-aaaa): repair part one");
        let port = commit(repo, "two.rs", "second\n", "fix: reviewed port (cas-cccc)");
        git(repo, &["update-ref", "refs/remotes/origin/factory/old-cas-aaaa", &port]);
        if integrated {
            git(repo, &["branch", "-f", "main", &port]);
        }
        git(repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        let target = cas_types::WorkTarget { repo_selector: "project:handoff".into(), target_branch: "main".into() };
        let mut previous = Task::new("cas-aaaa".into(), "Cancelled repair".into());
        previous.status = status;
        previous.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Cancelled {
            superseded_by: successor.map(str::to_owned),
        });
        previous.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: repo_selector.into(), target_branch: "main".into() });
        previous.deliverables.historical_factory_branch_anchors = vec![port.clone()];
        // The incident's invalid old start boundary cannot be reused as
        // the successor's boundary or prevent exact-receipt handoff.
        previous.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target.clone(), assignee: "old".into(), branch: "factory/old-cas-aaaa".into(), base_sha: "a".repeat(40),
        });
        let store = crate::store::open_task_store(&root).unwrap();
        store.add(&previous).unwrap();
        let previous_snapshot = serde_json::to_value(store.get(&previous.id).unwrap()).unwrap();
        let mut task = Task::new("cas-bbbb".into(), "Successor repair".into());
        task.assignee = Some("worker".into());
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target, assignee: "worker".into(), branch: "factory/worker".into(),
            base_sha: if integrated { port.clone() } else { base },
        });
        if status == TaskStatus::Open {
            task.deliverables.factory_branch_anchor = Some(port.clone());
        }
        if foreign_tail {
            commit(repo, "foreign.rs", "foreign\n", "fix(cas-dddd): unrelated delivery");
        } else if integrated {
            commit(repo, "new.rs", "new\n", "fix(cas-bbbb): new successor work");
        }
        let result = task_commit_identity_in_repo(repo, &task, None);
        assert_eq!(result.is_ok(), allowed, "{status:?}, {successor:?}, foreign={foreign_tail}, integrated={integrated}: {result:?}");
        if let Ok(identity) = result {
            assert_eq!(identity.matches_known_commit(&first), !integrated);
            assert_eq!(identity.matches_known_commit(&port), !integrated);
        }
        assert_eq!(serde_json::to_value(store.get(&previous.id).unwrap()).unwrap(), previous_snapshot);
    }
}

#[tokio::test]
async fn receipt_upper_boundary_excludes_later_sibling_commit() {
    use crate::mcp::CasService;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = fixture();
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

#[test]
fn value_only_ignores_earlier_task_merged_on_remote_target() {
    let dir = fixture();
    let p = dir.path();
    let prior = commit(
        p,
        "prior.rs",
        "pub fn prior() {}\n",
        "cas-taska: prior delivery",
    );
    git(p, &["update-ref", "refs/remotes/origin/main", &prior]);
    commit(p, "copy.txt", "new\n", "cas-taskb: edit value");
    assert!(check_value_only_branch_violations(p, "main", None, &window().identity).is_empty());
    assert!(
        violations(p, "main", &window(), &|status| status != 'M')
            .unwrap()
            .is_empty()
    );
}
#[test]
fn receipt_diff_includes_unnamed_predecessor_of_two_commit_delivery() {
    let dir = fixture();
    let p = dir.path();
    commit(p, "first.md", "first\n", "first part");
    let receipt = commit(p, "second.md", "second\n", "second part");
    git(p, &["update-ref", "refs/remotes/origin/main", &receipt]);
    let stat = render_close_diff_stat(p, "main", Some(&window()), Some(&receipt));
    assert!(
        stat.contains("first.md") && stat.contains("second.md"),
        "{stat}"
    );
    let mut restarted = window();
    restarted.not_before += chrono::Duration::days(1);
    let stat = render_close_diff_stat(p, "main", Some(&restarted), Some(&receipt));
    assert!(
        stat.contains("first.md") && stat.contains("second.md"),
        "{stat}"
    );
}
#[test]
fn no_code_after_reset_to_remote_trunk_ignores_inherited_code() {
    let dir = fixture();
    let p = dir.path();
    let release = commit(
        p,
        "release.rs",
        "pub fn released() {}\n",
        "merged epic release",
    );
    git(p, &["update-ref", "refs/remotes/origin/main", &release]);
    git(p, &["reset", "--hard", "origin/main"]);
    commit(p, "NOTES.md", "release notes\n", "cas-taskb: documentation");
    assert_eq!(
        has_task_attributable_reviewable_changes(p, "main", &window()),
        Some(false)
    );
}

/// GH #2163: a lane bound to an epic is told to merge the released trunk,
/// whose unnamed commits changed other specs. Park and the capped runner
/// must own only the task's spec edits, before and after that sync.
#[test]
fn released_trunk_merge_brings_no_stability_obligation_gh2163() {
    use crate::factory_worker_check::{PassingTests, diff_base, javascript, stability::{self, Identity, Proof}};
    let dir = fixture();
    let p = dir.path();
    let case = |name: &str| format!("test('{name}', () => {{}});\n");
    git(p, &["checkout", "-qb", "epic", "main"]);
    commit(p, "own.test.js", &case("kept"), "cas-taska: epic work");
    git(p, &["checkout", "-q", "main"]);
    commit(p, "qbo.test.js", &(case("kept") + &case("released")), "Update QBO sync spec (#412)");
    git(p, &["checkout", "-q", "-B", "factory/worker", "epic"]);
    commit(p, "own.test.js", &(case("kept") + &case("typed")), "cas-taskb: type the renderer spec");
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "Merge remote-tracking branch 'origin/main'"]);
    let tip = commit(p, "own.test.js", &(case("kept") + &case("typed") + &case("synced")),
        "cas-taskb: retype after sync");
    let window = window();
    let paths = paths(p, "epic", &window, Some(&tip)).unwrap();
    assert_eq!(paths, ["own.test.js"]);
    let ranges = range_bounds(p, "epic", &window, Some(&tip)).unwrap();
    let (tests, widened) = stability::requirements(p, &tip, "epic", &paths, Some(&ranges)).unwrap();
    let owned = vec![Identity::exact("own.test.js", "synced"), Identity::exact("own.test.js", "typed")];
    assert_eq!((tests, widened), (owned.clone(), vec![]));
    // The runner selects the same tests from the file the worker names,
    // and its receipt alone satisfies park.
    let base = diff_base(p, Some("epic")).unwrap();
    assert_eq!(javascript::changed_tests(p, &base, &tip, &paths, None).unwrap(), owned);
    let root = tempfile::tempdir().unwrap();
    stability::record(root.path(), p, &tip, Proof { runner: "jest".into(), tests: owned.clone(),
        consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new() }).unwrap();
    let passing = PassingTests::new(root.path(), p, &tip).with_target("epic");
    assert!(stability::missing(&passing, &owned).is_empty());
}

/// cas-24d8: the ownership walk skips edges that leave the path's blob
/// unchanged (a long run of unrelated commits, a side merge that never
/// touches the file) without losing the edge that does change it.
#[test]
fn unrelated_history_is_skipped_but_a_later_deletion_is_still_caught_cas_24d8() {
    let dir = fixture();
    let repo = dir.path();
    let base = git(repo, &["rev-parse", "HEAD"]);
    let delivery = commit(
        repo,
        "copy.txt",
        "old\ndelivered();\n",
        "cas-taskb: delivery",
    );
    for index in 0..40 {
        commit(
            repo,
            "other.txt",
            &format!("{index}\n"),
            &format!("unrelated {index}"),
        );
    }
    git(repo, &["checkout", "-qb", "side"]);
    commit(repo, "side.txt", "side\n", "side work");
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(
        repo,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    git(repo, &["branch", "-f", "main", "HEAD"]);
    assert_eq!(
        delivery_evolution::line_content_presence(repo, &base, &delivery, "main", "copy.txt")
            .unwrap(),
        Some(DeliveryContentPresence::Present {
            paths: vec!["copy.txt".into()]
        })
    );
    commit(repo, "copy.txt", "old\n", "drop the delivered line");
    git(repo, &["branch", "-f", "main", "HEAD"]);
    assert_eq!(
        delivery_evolution::line_content_presence(repo, &base, &delivery, "main", "copy.txt")
            .unwrap(),
        Some(DeliveryContentPresence::Dropped {
            paths: vec!["copy.txt".into()]
        })
    );
}
