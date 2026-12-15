use super::*;
use crate::test_env_guard::TestEnvGuard;
use cas_types::Task;
use std::path::PathBuf;

fn paths(sandbox: &serde_json::Value, key: &str) -> Vec<PathBuf> {
    sandbox["filesystem"][key]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| PathBuf::from(path.as_str().unwrap()))
        .collect()
}

/// The same rule Seatbelt applies: under an allowed path and no denied one.
fn writable(sandbox: &serde_json::Value, path: &Path) -> bool {
    paths(sandbox, "allowWrite").iter().any(|allow| path.starts_with(allow))
        && !paths(sandbox, "denyWrite").iter().any(|deny| path.starts_with(deny))
}

fn running(tasks: &dyn cas_store::TaskStore, id: &str, assignee: &str) {
    let mut task = Task::new(id.into(), id.into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(assignee.into());
    tasks.add(&task).unwrap();
}

/// cas-f157 (plan art-d47c67a6 §2): verifier vdispatch-3941b5cb found the
/// profile granting the project's whole artifact namespace and the staging
/// scratch root. The profile a worker launches with now writes only its own
/// task's artifact dir and its checkout's temporary dir; after the worker's
/// assignment moves, the relaunch profile writes the new task's dir and no
/// longer the old one.
#[test]
fn sandbox_profile_grants_only_the_current_task_and_checkout_scratch() {
    let env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = crate::store::init_cas_dir(&base.join("repo")).unwrap();
    let artifacts_base = base.join("artifacts");
    std::fs::write(
        root.join("config.toml"),
        format!("[factory]\nartifacts_root = \"{}\"\n", artifacts_base.display()),
    )
    .unwrap();
    let artifacts =
        crate::config::resolved_factory_artifact_paths(&root, Some(artifacts_base.to_str().unwrap())).project_root;
    std::fs::create_dir_all(&artifacts).unwrap();
    let checkout = base.join("repo/.cas/worktrees/w");
    let other_checkout = base.join("repo/.cas/worktrees/v");
    std::fs::create_dir_all(&checkout).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    running(tasks.as_ref(), "cas-own", "w");
    running(tasks.as_ref(), "cas-sibling", "v");
    let mut sibling = tasks.get("cas-sibling").unwrap();
    sibling.labels = vec!["qa-walk".into()];
    tasks.update(&sibling).unwrap();

    let profile = |worker: &str| {
        let (mut sandbox, launch) = profile_for(&root, Some("s"), worker).expect("macOS profile");
        let launch: LaunchInputs = serde_json::from_value(launch).unwrap();
        let cache = cas_mux::worker_sandbox::apply_worktree(&mut sandbox, &checkout, None, &launch);
        let expected = canonical_spelling(&crate::factory_scratch::test_tmp_dir(&root, &checkout)).join("sc");
        assert_eq!(cache.as_ref(), Some(&expected));
        assert_eq!(sandbox["network"]["allowUnixSockets"], serde_json::json!([expected]));
        (sandbox, launch)
    };
    let tmp_root = canonical_spelling(&crate::factory_scratch::test_tmp_root(&root));
    let (sandbox, launch) = profile("w");
    assert_eq!(launch.tasks.as_deref(), Some(&["cas-own".to_string()][..]));
    for (path, expected) in [
        (artifacts.join("cas-own/EVIDENCE.md"), true),
        (artifacts.join("cas-sibling/EVIDENCE.md"), false),
        (artifacts.join("stray.md"), false),
        (canonical_spelling(&crate::factory_scratch::test_tmp_dir(&root, &checkout)).join("f"), true),
        (canonical_spelling(&crate::factory_scratch::test_tmp_dir(&root, &other_checkout)).join("f"), false),
        (tmp_root.join("f"), false),
    ] {
        assert_eq!(writable(&sandbox, &path), expected, "{}", path.display());
    }
    // GH #2387: loopback binding follows a held QA walk, never the code task.
    assert_eq!(sandbox["network"].get("allowLocalBinding"), None);

    // Reassignment: the own task parks, the sibling moves to this worker.
    let mut own = tasks.get("cas-own").unwrap();
    own.status = TaskStatus::AwaitingMerge;
    tasks.update(&own).unwrap();
    let mut moved = tasks.get("cas-sibling").unwrap();
    moved.assignee = Some("w".into());
    tasks.update(&moved).unwrap();
    let (sandbox, launch) = profile("w");
    assert_eq!(launch.tasks.as_deref(), Some(&["cas-sibling".to_string()][..]));
    assert!(writable(&sandbox, &artifacts.join("cas-sibling/EVIDENCE.md")));
    assert!(!writable(&sandbox, &artifacts.join("cas-own/EVIDENCE.md")));
    assert_eq!(sandbox["network"]["allowLocalBinding"], true);
    drop(env);
}
