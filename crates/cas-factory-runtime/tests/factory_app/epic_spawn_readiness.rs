pub(super) fn with_fixture_env(extra_env: &[(&str, &str)], check: impl FnOnce(&mut Fixture)) {
    let temp = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let mut _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("XDG_CONFIG_HOME", home.path().join(".config").to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "bfa1-round2"),
        ("CAS_PUSH_EPIC_BRANCH", "0"),
        (
            "GIT_TRACE2_EVENT",
            temp.path().join("git-trace.json").to_str().unwrap(),
        ),
    ]);
    for (key, value) in extra_env {
        _env.set(key, value);
    }
    let repo = temp.path().join("repo");
    let origin = temp.path().join("origin.git");
    std::fs::create_dir(&repo).unwrap();
    git(temp.path(), &["init", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Cassy Test"]);
    git(&repo, &["config", "user.email", "test@cas.test"]);
    commit(&repo, "initial");
    let old = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["branch", "epic/round2"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "origin", "main"]);
    let root = crate::store::init_cas_dir(&repo).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"bfa1-round2\"\n",
    )
    .unwrap();
    let tasks = open_task_store_cached(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-round2-epic".into(), "Round 2".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/round2".into());
    epic.deliverables.epic_branch_origin =
        crate::mcp::tools::core::task::lifecycle::epic_lane::branch_origin("epic/round2");
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:bfa1-round2".into(),
        target_branch: "main".into(),
    });
    tasks.add(&epic).unwrap();
    tasks
        .add(&cas_types::Task::new(
            "cas-round2-child".into(),
            "Child".into(),
        ))
        .unwrap();
    tasks
        .add_dependency(&cas_types::Dependency {
            from_id: "cas-round2-child".into(),
            to_id: epic.id.clone(),
            dep_type: cas_types::DependencyType::ParentChild,
            created_at: chrono::Utc::now(),
            created_by: None,
        })
        .unwrap();
    let path = crate::ui::factory::metadata_path("bfa1-round2");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut metadata = crate::ui::factory::create_metadata(
        "bfa1-round2",
        12345,
        "supervisor",
        &[],
        None,
        repo.to_str(),
        None,
    );
    metadata.pinned_epic_id = Some(epic.id);
    std::fs::write(path, serde_json::to_string(&metadata).unwrap()).unwrap();
    let app = make_app(&repo, &root);
    check(&mut Fixture {
        repo,
        origin,
        root,
        base: old.clone(),
        old,
        app,
    });
}

fn peer_epic_creator(f: &Fixture) -> impl Fn(&str, Option<&str>) -> cas_types::Task {
    let core = crate::mcp::CasCore::with_daemon(f.root.clone(), None, None);
    crate::store::known_repos::ensure_host_schema().unwrap();
    core.register_agent("peer-lane-creator".into(), "peer-lane-creator".into(), None)
        .unwrap();
    move |title, branch| {
        let request = serde_json::from_value(serde_json::json!({
            "title": title, "task_type": "epic", "risk": "none"
        }))
        .unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(core.cas_task_create_with_target(
                request,
                branch.and_then(|_| f.repo.to_str()),
                branch,
                true,
            ))
            .unwrap();
        core.open_task_store()
            .unwrap()
            .list(None)
            .unwrap()
            .into_iter()
            .find(|task| task.title == title)
            .unwrap()
    }
}

// app-test #[test]
pub fn dead_epic_target_moves_to_trunk_or_is_listed_apart_cas_3798() {
    with_fixture(|fixture| {
        let tasks = open_task_store_cached(&fixture.root).unwrap();
        let pin = |id: &str| {
            let mut task = cas_types::Task::new(id.into(), "Pinned task".into());
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:bfa1-round2".into(), target_branch: "epic/round2".into(),
            });
            tasks.add(&task).unwrap();
            task.id
        };
        let target = |id: &str| tasks.get(id).unwrap().deliverables.work_target.unwrap().target_branch;
        let preflight = |fixture: &Fixture, id: &str| preflight_spawn_base(&fixture.root, &fixture.repo, Some(id), None);

        let behind = pin("cas-behind");
        fixture.advance_parent();
        commit(&fixture.repo, "second-parent-change");
        git(&fixture.repo, &["push", "origin", "main"]);
        for lane_work in [false, true] {
            if lane_work {
                git(&fixture.repo, &["checkout", "-q", "epic/round2"]);
                commit(&fixture.repo, "epic-work");
                git(&fixture.repo, &["checkout", "-q", "main"]);
            }
            let report = preflight(fixture, &behind).unwrap().expect("a lane behind trunk reports the gap");
            assert!(report.contains("2 commit(s) behind main"), "{report}");
            assert_eq!(target(&behind), "epic/round2");
        }
        let (ready, _) = crate::mcp::tools::core::task::list_ready_tasks(&fixture.root, tasks.as_ref()).unwrap();
        assert!(ready.iter().any(|task| task.id == behind));

        git(&fixture.repo, &["branch", "-f", "epic/round2", "main"]);
        let mut epic = tasks.get("cas-round2-epic").unwrap();
        epic.status = cas_types::TaskStatus::Closed;
        tasks.update(&epic).unwrap();
        let absorbed = pin("cas-absorbed");
        let note = preflight(fixture, &absorbed).unwrap().expect("an absorbed lane moves to trunk");
        assert_eq!(target(&absorbed), "main");
        let notes = tasks.get(&absorbed).unwrap().notes;
        assert!(notes.ends_with(&note));
        assert_eq!(preflight(fixture, &absorbed).unwrap(), None);
        assert_eq!(tasks.get(&absorbed).unwrap().notes, notes, "one decision note");
        let prepared = fixture.app.prepare_worker_spawn(Some("round2-worker"), true, Some(&absorbed)).unwrap();
        assert_eq!(prepared.worktree_info.unwrap().parent_branch, "main");

        let epic_target = epic.deliverables.work_target.clone();
        epic.deliverables.work_target.as_mut().unwrap().target_branch = "epic/round2".into();
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &epic.id).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
        assert_eq!(target(&epic.id), "epic/round2");

        let stranded = pin("cas-stranded");
        git(&fixture.repo, &["checkout", "-q", "epic/round2"]);
        commit(&fixture.repo, "unlanded-epic-work");
        git(&fixture.repo, &["checkout", "-q", "main"]);
        epic.deliverables.work_target = epic_target;
        epic.status = cas_types::TaskStatus::Closed;
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &stranded).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
        assert!(fixture.app.prepare_worker_spawn(Some("round2-worker"), true, Some(&stranded))
            .err().unwrap().to_string().starts_with("SPAWN_TARGET_STALE:"));
        assert_eq!(target(&stranded), "epic/round2");
        let (ready, needs_target) =
            crate::mcp::tools::core::task::list_ready_tasks(&fixture.root, tasks.as_ref()).unwrap();
        assert!(ready.iter().any(|task| task.id == absorbed));
        assert!(!ready.iter().any(|task| task.id == stranded));
        assert!(needs_target.iter().any(|(task, _)| task.id == stranded));
        let mut data = crate::ui::factory::director::DirectorData::load_fast(&fixture.root).unwrap();
        crate::pinned_lane::gate_unstaffable(&fixture.root, &mut data);
        assert!(data.start_gated_task_ids.contains(&stranded));
        assert!(!data.start_gated_task_ids.contains(&absorbed));

        git(&fixture.repo, &["branch", "-D", "epic/round2"]);
        assert!(preflight(fixture, &stranded).unwrap().is_some());
        assert_eq!(target(&stranded), "main");
        epic.deliverables.work_target.as_mut().unwrap().target_branch = "epic/round2".into();
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &epic.id).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
    });
}
