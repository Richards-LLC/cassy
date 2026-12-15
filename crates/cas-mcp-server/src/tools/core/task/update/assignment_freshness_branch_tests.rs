use super::*;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Dependency, DependencyType, Task, TaskType, WorkTarget};
use tempfile::TempDir;

fn open_store() -> (TempDir, std::sync::Arc<dyn cas_store::TaskStore>) {
    let temp = TempDir::new().unwrap();
    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    let store = crate::store::open_task_store(&cas_dir).expect("open task store");
    store.init().expect("init task store");
    (temp, store)
}

#[test]
fn prefers_parent_epic_branch_over_unrelated_epic() {
    let (_tmp, store) = open_store();

    let mut epic_a = Task::new("cas-epica".into(), "Epic A".into());
    epic_a.task_type = TaskType::Epic;
    epic_a.branch = Some("epic/a".into());
    store.add(&epic_a).unwrap();

    let mut epic_b = Task::new("cas-epicb".into(), "Epic B".into());
    epic_b.task_type = TaskType::Epic;
    epic_b.branch = Some("epic/z-last".into());
    store.add(&epic_b).unwrap();

    let child = Task::new("cas-childa".into(), "Child of A".into());
    store.add(&child).unwrap();
    store
        .add_dependency(&Dependency::new(
            child.id.clone(),
            epic_a.id.clone(),
            DependencyType::ParentChild,
        ))
        .unwrap();

    let branch = resolve_assignment_freshness_branch(store.as_ref(), &child);
    assert_eq!(
        branch.as_deref(),
        Some("epic/a"),
        "must use parent epic A branch, not concurrent epic B"
    );
    assert_ne!(branch.as_deref(), Some("epic/z-last"));
}

#[test]
fn epic_task_uses_own_branch() {
    let (_tmp, store) = open_store();
    let mut epic = Task::new("cas-epic1".into(), "Epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/self".into());
    store.add(&epic).unwrap();

    let branch = resolve_assignment_freshness_branch(store.as_ref(), &epic);
    assert_eq!(branch.as_deref(), Some("epic/self"));
}

#[test]
fn standalone_task_without_focus_returns_none() {
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
    let (_tmp, store) = open_store();
    let task = Task::new("cas-solo".into(), "Standalone".into());
    store.add(&task).unwrap();

    let branch = resolve_assignment_freshness_branch(store.as_ref(), &task);
    assert_eq!(
        branch, None,
        "no parent epic and no focus pin → None (caller uses base/main)"
    );
}

#[test]
fn declared_work_target_beats_parent_epic_and_focus_pin() {
    let session = format!("test-focus-{}", std::process::id());
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", Some(session.as_str()))]);
    let (_tmp, store) = open_store();

    let mut parent = Task::new("cas-parent".into(), "Parent Epic".into());
    parent.task_type = TaskType::Epic;
    parent.branch = Some("epic/parent".into());
    store.add(&parent).unwrap();

    let mut focused = Task::new("cas-focused".into(), "Focused Epic".into());
    focused.task_type = TaskType::Epic;
    focused.branch = Some("epic/focused".into());
    store.add(&focused).unwrap();

    let mut task = Task::new("cas-solof".into(), "Declared delivery".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "remote:example.invalid/acme/cas".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    store
        .add_dependency(&Dependency::new(
            task.id.clone(),
            parent.id.clone(),
            DependencyType::ParentChild,
        ))
        .unwrap();

    // Write session metadata with pinned focus on epic A.
    let meta_path = cas_runtime::factory_session::metadata_path(&session);
    if let Some(parent) = meta_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let meta = serde_json::json!({
        "name": session,
        "created_at": "2026-07-21T00:00:00Z",
        "daemon_pid": 1,
        "socket_path": "/tmp/test.sock",
        "supervisor": { "name": "sup", "pid": null },
        "workers": [],
        "epic_id": null,
        "pinned_epic_id": "cas-focused",
        "project_dir": null
    });
    std::fs::write(&meta_path, meta.to_string()).unwrap();
    let branch = resolve_assignment_freshness_branch(store.as_ref(), &task);
    let _ = std::fs::remove_file(&meta_path);

    assert_eq!(
        branch.as_deref(),
        Some("main"),
        "the declared WorkTarget is the delivery contract; neither parent nor focus may override it"
    );
}
