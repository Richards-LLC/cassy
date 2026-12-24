//! What `shutdown_workers` says about a worker's checkout.

use super::*;

#[tokio::test]
async fn test_shutdown_workers_dirty_or_unpushed_worktree_requires_force() {
    let _guard = EnvGuard::set_optional(&[]);
    let env = FactoryTestEnv::new();
    let worker_path = init_sync_repo(&env, "alice");
    let remote_path = worker_path.parent().unwrap().join("origin.git");
    git_stdout(
        &worker_path,
        &["init", "--bare", remote_path.to_str().unwrap()],
    );
    git_stdout(
        &worker_path,
        &["remote", "add", "origin", remote_path.to_str().unwrap()],
    );
    let mut metadata = HashMap::new();
    metadata.insert("clone_path".to_string(), worker_path.display().to_string());
    env.register_worker_with_metadata("alice", metadata);
    std::fs::write(worker_path.join("uncommitted.txt"), "live WIP\n").unwrap();

    let mut req = factory_req("shutdown_workers");
    req.worker_names = Some("alice".to_string());
    let err = env
        .service
        .factory_request(Parameters(req))
        .await
        .expect_err("dirty/unpushed shutdown must require force");
    assert!(
        err.message.contains("force=true"),
        "unexpected error: {err:?}"
    );
    assert!(
        err.message.contains("dirty_files=1"),
        "dirty state missing: {err:?}"
    );
    assert!(
        err.message.contains("unpushed_commits="),
        "unpushed state missing: {err:?}"
    );
    assert!(env.spawn_queue().peek(10).expect("peek").is_empty());
}

/// cas-f692: a retired worker's checkout is deleted under a dirty project.
/// Git run in the leftover directory answers for the project instead, so the
/// guard blamed the worker for its files; once the directory is gone the
/// request has nothing to do.
#[tokio::test]
async fn test_shutdown_workers_retired_worker_never_reports_the_parent_checkout_cas_f692() {
    let _guard = EnvGuard::set_optional(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SESSION", Some("retired-f692")),
    ]);
    let env = FactoryTestEnv::new();
    let worker_path = init_sync_repo(&env, "alice");
    let project = env.cas_root.parent().unwrap();
    let origin = TempDir::new().unwrap();
    git_stdout(origin.path(), &["init", "--bare"]);
    git_stdout(project, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git_stdout(project, &["push", "origin", "--all"]);
    std::fs::write(project.join("operator-notes.txt"), "not the worker's\n").unwrap();
    let id = env.register_worker_in_session("alice", "retired-f692");
    let store = env.agent_store();
    let mut worker = store.get(&id).unwrap();
    worker.status = AgentStatus::Shutdown;
    worker.metadata.insert("clone_path".into(), worker_path.display().to_string());
    store.update(&worker).unwrap();
    let shutdown = |force: bool| {
        let mut req = factory_req("shutdown_workers");
        req.worker_names = Some("alice".to_string());
        req.force = Some(force);
        env.service.factory_request(Parameters(req))
    };

    // Mid-removal: files remain, but the directory is no longer a checkout.
    std::fs::remove_file(worker_path.join(".git")).unwrap();
    let parent_before = git_stdout(project, &["status", "--porcelain"]);
    assert!(parent_before.contains("operator-notes.txt"), "{parent_before}");
    let err = shutdown(false).await.expect_err("leftover files are uncertain work");
    assert!(err.message.contains("G-136"), "{err:?}");
    shutdown(true).await.expect("force still proceeds");
    // The project's own files are never published as the worker's work.
    assert_eq!(git_stdout(project, &["for-each-ref", "refs/cas/rescue"]), "");
    assert_eq!(env.spawn_queue().poll("retired-f692", 10).unwrap().len(), 1);

    std::fs::remove_dir_all(&worker_path).unwrap();
    let parent_before = git_stdout(project, &["status", "--porcelain"]);
    let text = get_text(&shutdown(false).await.expect("a retired worker is a no-op"));
    assert!(text.contains("alice"), "{text}");
    assert!(!text.contains("dirty_files="), "{text}");
    assert!(env.spawn_queue().peek(10).unwrap().is_empty());
    assert_eq!(git_stdout(project, &["status", "--porcelain"]), parent_before);
}
