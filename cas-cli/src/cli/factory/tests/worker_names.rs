use super::*;

/// cas-2567 (AC3): `--worker-spec` names become the initial workers'
/// names, and a clash is rejected instead of silently ignored.
#[test]
fn cas_2567_worker_spec_names_name_the_initial_workers() {
    let named = |name: Option<&str>| cas_mux::WorkerSpec {
        name: name.map(str::to_string),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let mut names = vec!["gen-one".to_string(), "gen-two".to_string()];
    apply_worker_spec_names(&mut names, &[named(Some("busy-bee")), named(None)], "lead")
        .unwrap();
    assert_eq!(names, vec!["busy-bee".to_string(), "gen-two".to_string()]);

    let mut names = vec!["gen-one".to_string(), "gen-two".to_string()];
    assert!(
        apply_worker_spec_names(&mut names, &[named(Some("gen-two")), named(None)], "lead")
            .is_err(),
        "two workers may not share a name"
    );
    let mut names = vec!["gen-one".to_string()];
    assert!(
        apply_worker_spec_names(&mut names, &[named(Some("lead"))], "lead").is_err(),
        "a worker may not take the supervisor's name"
    );
}

/// cas-dc08: generated initial worker names never take the supervisor's
/// name. Every minion name is asked for, so an unchecked draw would.
#[test]
fn generated_worker_names_exclude_the_supervisor_name_cas_dc08() {
    let registry = crate::factory_isolation::WorkerNameRegistry::default();
    let names = generate_worker_names(true, 20, "kevin", &registry);
    assert_eq!(names.len(), 20, "{names:?}");
    assert!(!names.iter().any(|name| name == "kevin"), "{names:?}");
    // A worker host's own name is the final supervisor name, so it is the
    // one workers must avoid.
    let (supervisor, workers) = initial_fleet_names(true, 20, Some("kevin"), &registry);
    assert_eq!(supervisor, "kevin");
    assert_eq!(workers.len(), 20, "{workers:?}");
    assert!(!workers.iter().any(|name| name == "kevin"), "{workers:?}");
}

/// cas-dc08 (N1): a name a `--worker-spec` entry gives an initial worker
/// is checked after it replaces the generated one, against registered
/// workers, factory branches and the other names in the same launch.
#[test]
fn worker_spec_names_keep_clear_of_other_namespaces_cas_dc08() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=f", "-c", "user.email=f@example.test", "commit", "--allow-empty", "-m", "base"]);
    git(&["update-ref", "refs/remotes/origin/factory/calm-lark", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    crate::store::open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
        "swift-id".into(), "swift".into(), cas_types::AgentRole::Worker)).unwrap();
    let spec = |name: &str| cas_mux::WorkerSpec {
        name: Some(name.to_string()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let launch = |spec_names: &[&str]| {
        let mut generated: Vec<String> = (1..=spec_names.len()).map(|at| format!("quick-otter-{at}")).collect();
        let specs: Vec<_> = spec_names.iter().map(|name| spec(name)).collect();
        apply_worker_spec_names(&mut generated, &specs, "lead")?;
        let mut names = crate::factory_isolation::WorkerNameRegistry::load(&root, repo).map_err(anyhow::Error::msg)?;
        refuse_overlapping_worker_names(&mut names, &generated)
    };
    launch(&["brave-owl-88", "keen-fox-1"]).expect("clear names launch");
    for (taken, why) in [
        (&["swift-hawk-3"][..], "registered worker swift"),
        (&["calm-lark-3"][..], "branch factory/calm-lark"),
        (&["keen-fox-1", "keen-fox-1-x"][..], "the first name of this launch"),
    ] {
        let error = launch(taken).expect_err(why).to_string();
        assert!(error.contains("WORKER_NAME_OVERLAPS"), "{why}: {error}");
    }
}
