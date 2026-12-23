//! Fixtures shared by `mcp_tests::identical_delivery` and `cas-cli/src/mcp_app_tests/identical_delivery.rs`.

use std::path::Path;
use crate::bounded_process::Command;
use cas_types::{Task, TaskStatus};
use crate::tools::TaskCloseRequest;
use crate::tools::core::task::lifecycle::close_ops::delivery_content_gate::run_factory_branch_merge_gate;
use crate::tools::core::task::lifecycle::close_ops::epic_branch_status::EpicChildBranchStatus;
use crate::tools::core::task::lifecycle::close_ops::merge_gate::MergeStateGateOutcome;
use crate::tools::core::task::lifecycle::close_ops::collect_epic_branch_statuses;

pub const DIST: &str = "hub-web/dist/app.js";

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub fn commit(repo: &Path, path: &str, contents: &str, subject: &str) -> String {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, contents).unwrap();
    git(repo, &["add", path]);
    git(repo, &["commit", "-qm", subject]);
    git(repo, &["rev-parse", "HEAD"])
}

// The sync merge imports sibling docs; its first-parent effect is not dist.
pub fn fixture(drop_on_merge: bool, revert_on_lane: bool) -> (tempfile::TempDir, Task, String) {
    fixture_with_return(
        drop_on_merge,
        revert_on_lane.then_some(("(()=>base())();\n", "revert: abandon cas-test1 bundle")),
    )
}

pub fn fixture_with_return(
    drop_on_merge: bool,
    return_to: Option<(&str, &str)>,
) -> (tempfile::TempDir, Task, String) {
    fixture_with_subjects(drop_on_merge, return_to, true, DIST, false)
}

pub fn fixture_with_subjects(
    drop_on_merge: bool,
    return_to: Option<(&str, &str)>,
    named: bool,
    delivery_path: &str,
    rebuild_on_sync: bool,
) -> (tempfile::TempDir, Task, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    commit(repo, delivery_path, "(()=>base())();\n", "seed bundle");
    git(repo, &["checkout", "-qb", "factory/worker"]);
    commit(
        repo,
        delivery_path,
        "(()=>draft())();\n",
        if named {
            "build(cas-test1): draft bundle"
        } else {
            "build: draft bundle"
        },
    );
    git(repo, &["checkout", "-q", "main"]);
    commit(
        repo,
        delivery_path,
        "(()=>epicBuild())();\n",
        "build(cas-aaaa): epic bundle",
    );
    git(repo, &["checkout", "-q", "factory/worker"]);
    // Recovery discards the obsolete draft in favor of the imported epic
    // bundle. The later reviewed rebuild is the task's final delivery.
    git(
        repo,
        &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
    );
    commit(
        repo,
        delivery_path,
        "(()=>epicBuild())();\n",
        if named {
            "merge(cas-test1): recover onto epic"
        } else {
            "merge: recover onto epic"
        },
    );
    commit(
        repo,
        delivery_path,
        "(()=>finalBuild())();\n",
        if named {
            "build(cas-test1): final bundle"
        } else {
            "build: final bundle"
        },
    );
    if let Some((contents, subject)) = return_to {
        commit(repo, delivery_path, contents, subject);
    }
    git(repo, &["checkout", "-q", "main"]);
    commit(
        repo,
        "docs/sibling.md",
        "sibling\n",
        "docs(cas-aaaa): sibling delivery",
    );
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "main",
            "-m",
            if named {
                "sync epic (cas-test1)"
            } else {
                "sync epic"
            },
        ],
    );
    if rebuild_on_sync {
        // A generated merge driver can produce output unlike either parent.
        std::fs::write(repo.join(delivery_path), "(()=>syncBuild())();\n").unwrap();
        git(repo, &["add", delivery_path]);
        git(repo, &["commit", "--amend", "--no-edit", "-q"]);
    }
    let anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    if drop_on_merge {
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "-s",
                "ours",
                "factory/worker",
                "-m",
                "drop worker bundle",
            ],
        );
    } else {
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "factory/worker",
                "-m",
                "integrate worker",
            ],
        );
    }
    let integration = git(repo, &["rev-parse", "HEAD"]);
    let mut task = Task {
        id: "cas-test1".into(),
        title: "minified bundle delivery".into(),
        status: TaskStatus::AwaitingMerge,
        assignee: Some("worker".into()),
        created_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        ..Default::default()
    };
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.factory_branch_anchor = Some(anchor);
    (dir, task, integration)
}

pub fn close_gate(repo: &Path, task: &Task) -> MergeStateGateOutcome {
    run_factory_branch_merge_gate(
        task,
        &TaskCloseRequest {
            no_delivery: None,
            id: task.id.clone(),
            reason: None,
            supervisor_override: None,
            search_manifest: None,
            commit_receipt: None,
            stranded_branch_override: None,
        },
        "main",
        repo,
    )
}

pub fn epic_row(repo: &Path, task: &Task) -> EpicChildBranchStatus {
    collect_epic_branch_statuses(std::slice::from_ref(task), "main", repo).remove(0)
}
