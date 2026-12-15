//! `rapid_response` through the `cas` application: the batch QA receipt gate
//! resolves the delivery's repository and target through the host.

use crate::rapid_response::*;
use cas_types::{Task, TaskType};
use chrono::{Duration, Utc};
use std::path::{Path, PathBuf};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Commit `file` on the epic branch and record it as `task`'s delivery.
fn deliver(dir: &Path, store: &dyn cas_store::TaskStore, task: &mut Task, file: &str, body: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", file]);
    task.deliverables.factory_branch_anchor = Some(git(dir, &["rev-parse", "HEAD"]));
    store.update(task).unwrap();
}

/// An epic on branch `epic/hot` with one delivery of `src/fix.rs`.
fn epic_fixture() -> (tempfile::TempDir, PathBuf, std::sync::Arc<dyn cas_store::TaskStore>, Task) {
    let dir = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("README.md"), "seed\n").unwrap();
    git(dir.path(), &["add", "README.md"]);
    git(dir.path(), &["commit", "-q", "-m", "seed"]);
    let base = git(dir.path(), &["rev-parse", "HEAD"]);
    git(dir.path(), &["checkout", "-q", "-b", "epic/hot"]);
    let mut epic = Task::new("cas-ep1c".to_string(), "Hotfix epic".to_string());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/hot".to_string());
    store.add(&epic).unwrap();
    let mut delivery = Task::new("cas-de11".to_string(), "Fix".to_string());
    delivery.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:test".into(), target_branch: "epic/hot".into() },
        assignee: "worker".into(),
        branch: "factory/worker".into(),
        base_sha: base,
    });
    store.add(&delivery).unwrap();
    store
        .add_dependency(&cas_types::Dependency::new(
            delivery.id.clone(),
            epic.id.clone(),
            cas_types::DependencyType::ParentChild,
        ))
        .unwrap();
    deliver(dir.path(), store.as_ref(), &mut delivery, "src/fix.rs", "pub fn fix() {}\n");
    (dir, cas_dir, store, delivery)
}

fn open(cas: &Path, store: &dyn cas_store::TaskStore) -> Window {
    enable(cas, store, "cas-ep1c", Duration::hours(1), "outage", "revert", Utc::now()).unwrap()
}

/// The batch receipt wait is skipped in a window, so each fix closes as it lands.
#[test]
fn window_skips_the_batch_receipt_wait() {
    let (_dir, cas, store, delivery) = epic_fixture();
    cas_store::defer_qa_batch_evidence(&cas, &delivery.id, delivery.deliverables.factory_branch_anchor.as_deref().unwrap()).unwrap();
    assert!(crate::qa_batch::ensure_deferred_close(&cas, &delivery, None, None).is_err());
    let window = open(&cas, store.as_ref());
    assert!(crate::qa_batch::ensure_deferred_close(&cas, &delivery, None, None).is_ok());
    assert_eq!(ledger(&cas, &window)[0].check, "batch-qa-receipt");
}
