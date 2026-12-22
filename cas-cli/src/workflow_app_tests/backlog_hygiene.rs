//! cas-e8d1 (GH #1233): the detectors and the scan that read delivery
//! commits through the `cas` application's close-ops subject matching and
//! default-branch resolution.

use crate::backlog_hygiene::*;
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use chrono::{Duration, Utc};
use std::path::Path;

fn task(id: &str, status: TaskStatus, task_type: TaskType, updated_days_ago: i64) -> Task {
    let mut task = Task::new(id.to_string(), format!("title of {id}"));
    task.status = status;
    task.task_type = task_type;
    task.updated_at = Utc::now() - Duration::days(updated_days_ago);
    task.created_at = task.updated_at;
    task
}

fn commit(sha: &str, subject: &str, days_ago: i64) -> CommitRecord {
    CommitRecord {
        sha: sha.to_string(),
        committed_at: Utc::now() - Duration::days(days_ago),
        subject: subject.to_string(),
    }
}

fn child(child: &str, parent: &str) -> Dependency {
    Dependency::new(child.to_string(), parent.to_string(), DependencyType::ParentChild)
}

/// Kind 1: an open task whose subject-named commit is on the default branch
/// is reported with that commit; a closed one, an epic, a body-only mention
/// and a prefix collision are not.
#[test]
fn delivered_open_names_the_commit_that_delivered_it() {
    let tasks = vec![
        task("cas-a1", TaskStatus::Open, TaskType::Task, 1),
        task("cas-a1b", TaskStatus::InProgress, TaskType::Task, 1),
        task("cas-c3", TaskStatus::Closed, TaskType::Task, 1),
        task("cas-e4", TaskStatus::Open, TaskType::Epic, 1),
        task("cas-f5", TaskStatus::AwaitingMerge, TaskType::Bug, 1),
        task("cas-r1", TaskStatus::Open, TaskType::Task, 1),
        task("cas-r2", TaskStatus::Open, TaskType::Task, 1),
        task("cas-r3", TaskStatus::Open, TaskType::Task, 1),
        task("cas-r4", TaskStatus::Open, TaskType::Task, 1),
    ];
    let commits = vec![
        commit("re-landed", "fix(cas-r4): restore the delivery", 0),
        commit("revert-only", "revert(cas-r1): withdraw the delivery", 0),
        commit("git-revert-only", "Revert \"feat(cas-r2): original delivery\"", 0),
        commit("reverted", "revert(cas-r3): withdraw the delivery", 0),
        commit("older-revert", "revert(cas-r4): withdraw the delivery", 1),
        commit("older-delivery", "feat(cas-r3): original delivery", 1),
        commit("1111111111111111111111111111111111111111", "fix(cas-a1): the actual fix", 2),
        commit("2222222222222222222222222222222222222222", "test(cas-a1): red first", 3),
        commit("3333333333333333333333333333333333333333", "fix(cas-c3): already closed", 2),
        commit("4444444444444444444444444444444444444444", "chore(cas-e4): epic bookkeeping", 2),
        commit("5555555555555555555555555555555555555555", "feat(cas-f5): merged ahead of its close", 2),
        commit("6666666666666666666666666666666666666666", "docs: mention cas-a1bx in passing", 2),
    ];
    let found = delivered_open(&tasks, &commits);
    let ids: Vec<&str> = found.iter().map(|f| f.task_id.as_str()).collect();
    assert_eq!(ids, vec!["cas-a1", "cas-f5", "cas-r4"], "{found:#?}");
    // The newest subject-matching commit is the evidence; the rest count.
    assert_eq!(found[0].commit.sha, "1111111111111111111111111111111111111111");
    assert_eq!(found[0].more_commits, 1);
    assert_eq!(found[1].status, "awaiting_merge");
    assert_eq!(found[2].commit.sha, "re-landed");
    let reverted = reverted_open(&tasks, &commits);
    assert_eq!(reverted.iter().map(|f| f.task_id.as_str()).collect::<Vec<_>>(),
        vec!["cas-r1", "cas-r2", "cas-r3"]);
    let only_reverted = BacklogReport { reverted, ..BacklogReport::default() };
    assert!(!only_reverted.is_clean());
    let (text, _) = session_start_block(&only_reverted).unwrap();

    assert!(!text.contains("commit_receipt=") && !text.contains("task action=close"), "{text}");
}

fn git(repo: &Path, args: &[&str]) {
    let status = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// The scan reads the project's default branch and task store together. A
/// supervisor's startup reports the same work without the slow search for
/// tasks whose cited code is gone.
#[test]
fn scan_reads_the_default_branch_and_the_task_store() {
    let temp = tempfile::TempDir::new().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("feature.txt"), "base\n").unwrap();
    std::fs::write(repo.join("old.txt"), "rename me\n").unwrap();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/gone.rs"), "gone\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "initial tree"]);
    std::fs::write(repo.join("feature.txt"), "task delivery\n").unwrap();
    std::fs::write(repo.join("added.txt"), "new delivery\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "feat(cas-r1): implemented"]);
    git(repo, &["mv", "old.txt", "renamed.txt"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-r1): second delivery commit"]);
    // A rollback need not name the task or use Git's generated revert subject.
    std::fs::write(repo.join("feature.txt"), "base\n").unwrap();
    std::fs::remove_file(repo.join("added.txt")).unwrap();
    git(repo, &["mv", "renamed.txt", "old.txt"]);
    git(repo, &["commit", "-q", "-am", "restore the earlier feature tree"]);
    // Unrelated work keeps the whole target tree distinct from the old base.
    std::fs::write(repo.join("other.txt"), "normal delivery\n").unwrap();
    git(repo, &["add", "other.txt"]);
    git(repo, &["rm", "-q", "src/gone.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-d1): delivered long ago"]);
    git(repo, &["switch", "-q", "-c", "side"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "fix(cas-s1): only on a side branch"]);
    git(repo, &["switch", "-q", "main"]);
    let cas_root = crate::store::init_cas_dir(repo).unwrap();
    let store = crate::store::open_task_store_local(&cas_root).unwrap();
    for (id, task_type) in [
        ("cas-d1", TaskType::Task),
        ("cas-r1", TaskType::Task),
        ("cas-s1", TaskType::Task),
        ("cas-e1", TaskType::Epic),
        ("cas-c1", TaskType::Task),
    ] {
        let mut task = Task::new(id.into(), format!("title of {id}"));
        task.task_type = task_type;
        if id == "cas-s1" {
            task.description = "Fix src/gone.rs".into();
        }
        if id == "cas-c1" {
            task.status = TaskStatus::Closed;
            task.closed_at = Some(Utc::now());
        }
        store.add(&task).unwrap();
    }
    store.add_dependency(&child("cas-c1", "cas-e1")).unwrap();

    let report = scan(&cas_root, Utc::now()).unwrap();
    assert_eq!(report.default_ref.as_deref(), Some("main"));
    assert!(report.delivery_unknown.is_none(), "{:?}", report.delivery_unknown);
    let delivered: Vec<&str> = report.delivered.iter().map(|f| f.task_id.as_str()).collect();
    assert_eq!(delivered, vec!["cas-d1"]);
    assert_eq!(report.finished_epics.len(), 1);
    assert_eq!(report.finished_epics[0].epic_id, "cas-e1");
    assert!(report.idle.is_empty());
    assert_eq!(report.stale_citations.len(), 1);
    assert_eq!(report.stale_citations[0].task_id, "cas-s1");
    let (text, _) =
        session_start_block_for_role(Some("supervisor"), &cas_root, Utc::now()).unwrap();
    assert!(text.contains("task action=close id=cas-d1") && text.contains("id=cas-e1"), "{text}");
    assert!(!text.contains("cas-s1") && !text.contains("citing"), "{text}");
    assert!(text.contains("delivered then reverted") && text.contains("cas-r1"), "{text}");
    assert!(!text.contains("task action=close id=cas-r1"), "{text}");

    // Later normal delivery restores the receipt. Partial restoration of
    // task paths must not be labelled a complete rollback either.
    std::fs::write(repo.join("feature.txt"), "delivered again\n").unwrap();
    git(repo, &["commit", "-q", "-am", "fix(cas-r1): re-deliver"]);
    let report = scan(&cas_root, Utc::now()).unwrap();
    assert_eq!(report.delivered.len(), 2);
    assert!(report.reverted.is_empty());

    // An unverifiable candidate cannot retain a close suggestion.
    let mut unknown = BacklogReport { delivered: vec![DeliveredOpen {
        commit: commit(&"f".repeat(40), "fix(cas-r1): missing history", 0),
        ..report.delivered[1].clone()
    }], ..BacklogReport::default() };
    let missing = vec![unknown.delivered[0].commit.clone()];
    assert!(verify_delivery_trees(repo, "main", &missing, &mut unknown, DeliveryBudget::DOCTOR).is_err());
    assert!(unknown.delivered.is_empty());
}

/// Without a git repository kind 1 is unknown, said so, and kinds 2 and 3
/// still run.
#[test]
fn scan_without_git_says_delivery_is_unknown() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_local(&cas_root).unwrap();
    let mut old = Task::new("cas-o1".into(), "old".into());
    old.updated_at = Utc::now() - Duration::days(40);
    old.created_at = old.updated_at;
    store.add(&old).unwrap();
    let report = scan(&cas_root, Utc::now()).unwrap();
    assert!(report.default_ref.is_none());
    assert!(report.delivery_unknown.is_some());
    assert_eq!(report.idle.len(), 1, "{:?}", report.idle);
}
