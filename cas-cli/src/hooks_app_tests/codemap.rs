//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/codemap.rs` that need the `cas` application.

use crate::hooks::handlers::handlers_events::codemap::{
    CodemapChange, CodemapPending, CodemapStaleness, evaluate_codemap_freshness,
};
use crate::hooks::handlers::handlers_events::{docs_freshness, project_overview};

#[test]
fn cas_2aab_freshness_uses_worktree_task_target_instead_of_stale_store() {
    // Re-enter this existing test only to capture the real CLI renderer.
    if let Ok(command) = std::env::var("CAS_DC98_CAPTURE") {
        super::fixtures::run_cli(&["cas", "codemap", &command]).unwrap();
        return;
    }
    use crate::store::{SqliteTaskStore, TaskStore};
    use crate::types::{Task, TaskStatus, WorkTarget};
    use crate::bounded_process::Command;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let fixture_root = fixture.path().canonicalize().unwrap();
    let repo = fixture_root.join("main");
    let worker = fixture_root.join("worker");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[project]\ncanonical_id = \"upkeep-fixture\"\n[factory]\nepic_base_branch = \"main\"\n").unwrap();
    std::fs::write(repo.join(".claude/CODEMAP.md"), "# Initial map\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["add", ".claude"]);
    git(&["commit", "-qm", "initial"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["checkout", "-qb", "epic/{a,b}!e"]);
    std::fs::create_dir(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/PRODUCT_OVERVIEW.md"), "# Product\n<!-- cas:project-overview\ndomain_paths = []\nwatch_dirs = [\"src\"]\n-->\n").unwrap();
    std::fs::write(repo.join(".claude/CODEMAP.md"), "# Current map\n").unwrap();
    git(&["add", "docs", ".claude"]);
    git(&["commit", "-qm", "document product"]);
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/new.rs"), "pub fn added() {}\n").unwrap();
    git(&["add", "src"]);
    git(&["commit", "-qm", "one relevant change"]);
    git(&["update-ref", "refs/remotes/origin/epic/{a,b}!e", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    git(&["worktree", "add", "-qb", "factory/upkeep-worker", worker.to_str().unwrap(), "main"]);
    let store = SqliteTaskStore::open(&cas_root).unwrap();
    store.init().unwrap();
    let mut task = Task::new("cas-fixture".into(), "Upkeep fixture".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("upkeep-worker".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:upkeep-fixture".into(),
        target_branch: "epic/{a,b}!e".into(),
    });
    store.add(&task).unwrap();
    // Another assignment can be queued without changing the active task.
    let mut queued = Task::new("cas-next".into(), "Queued task".into());
    queued.assignee = task.assignee.clone();
    queued.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:upkeep-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&queued).unwrap();
    env.set("CAS_ROOT", &cas_root);
    env.set("CAS_AGENT_NAME", "upkeep-worker");
    env.set_current_dir(&worker);

    let measurement = docs_freshness::Measurement::for_store(&cas_root);
    assert_eq!(measurement.root, worker);
    let message = measurement.annotate("<codemap-freshness>\nDrift\n</codemap-freshness>".into());
    assert!(message.contains("origin/epic/{a,b}!e"));
    let evaluation = evaluate_codemap_freshness(&cas_root).unwrap();
    assert_eq!(evaluation.evaluated_ref, "origin/epic/{a,b}!e");
    assert!(matches!(evaluation.staleness, Some(CodemapStaleness::Stale { total_changes: 1, .. })));
    let overview = project_overview::check_freshness(&worker, None).unwrap();
    assert!(matches!(overview, Some(project_overview::ProjectOverviewStaleness::Stale { total_changes: 1, .. })), "{overview:?}");

    // cas-dc98: each row exercises the real reader/handler, sharing this
    // worktree/store fixture rather than duplicating a new test per case.
    let mut failures = Vec::new();
    let pending = CodemapPending {
        changes: vec![CodemapChange { change_type: "A".into(), path: "src/ledger.rs".into(), old_path: None }],
        commit: "fixture".into(), recorded_at: chrono::Utc::now().to_rfc3339(),
    };
    std::fs::write(cas_root.join("codemap-pending.json"),
        format!("{}\n", serde_json::to_string(&pending).unwrap())).unwrap();
    let name = concat!(module_path!(), "::cas_2aab_freshness_uses_worktree_task_target_instead_of_stale_store");
    let name = name.strip_prefix("cas::").unwrap_or(name);
    for (command, expected) in [
        ("status", "Pending ledger: 1 in-session structural change(s) recorded"),
        ("pending", "+ src/ledger.rs"),
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("CAS_DC98_CAPTURE", command).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout} {}", String::from_utf8_lossy(&output.stderr));
        crate::test_child::assert_passed(&stdout, name);
        if !stdout.contains(expected) {
            failures.push(format!("codemap {command} must read shared ledger: {stdout}"));
        }
    }
    let plain = fixture.path().join("plain");
    let plain_store = plain.join(".cas");
    let nested = plain.join("subdir");
    std::fs::create_dir_all(plain.join(".claude")).unwrap();
    std::fs::create_dir_all(&plain_store).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(plain.join(".claude/CODEMAP.md"), "# Plain map\n").unwrap();
    let plain_measurement = docs_freshness::Measurement::at(&nested, &plain_store);
    if plain_measurement.root != plain || plain_measurement.store != plain_store
        || plain_measurement.read(".claude/CODEMAP.md").as_deref() != Some("# Plain map\n")
    {
        failures.push(format!("non-Git subdirectory must retain project root/store: {:?}, {:?}",
            plain_measurement.root, plain_measurement.store));
    }
    // The stale-map PreToolUse denial (cas-dc98) was removed with the codemap
    // gate in cas-4b33 (5e5df4d02d); freshness is measured, not enforced.
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn session_start_suppresses_codemap_nag_with_journey_registry_while_status_stays_truthful() {
    if std::env::var("CAS_14ED_STATUS_CAPTURE").is_ok() {
        super::fixtures::run_cli(&["cas", "codemap", "status"]).unwrap();
        return;
    }
    use crate::bounded_process::Command;
    use crate::hooks::{HookInput, handle_session_start};
    use crate::store::init_cas_dir;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.remove("CAS_CLONE_PATH");
    env.remove("CAS_AGENT_NAME");

    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path().canonicalize().unwrap();
    let cas_root = init_cas_dir(&repo).unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::write(repo.join(".claude/CODEMAP.md"), "# Initial map\n").unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["add", ".gitignore", ".claude/CODEMAP.md"]);
    git(&["commit", "-qm", "initial"]);

    std::fs::write(repo.join("src/later.rs"), "pub fn later() {}\n").unwrap();
    git(&["add", "src/later.rs"]);
    git(&["commit", "-qm", "add later source"]);

    env.set("CAS_ROOT", &cas_root);
    env.set_current_dir(&repo);

    let run_session_start = |session_id: &str| {
        let input = HookInput {
            session_id: session_id.to_string(),
            cwd: repo.to_string_lossy().into_owned(),
            hook_event_name: "SessionStart".to_string(),
            ..HookInput::default()
        };
        serde_json::to_value(handle_session_start(&input, Some(&cas_root)).unwrap())
            .unwrap()
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(|v| v.as_str())
            .expect("SessionStart additionalContext")
            .to_string()
    };

    // Negative control: without a journey registry, SessionStart still injects the codemap nag.
    let without_registry = run_session_start("cas-14ed-no-registry");
    assert!(
        without_registry.contains("<codemap-freshness")
            && without_registry.contains("src/later.rs"),
        "repo without journey registry must keep SessionStart codemap warning: {without_registry}"
    );
    assert!(matches!(
        evaluate_codemap_freshness(&cas_root).and_then(|e| e.staleness),
        Some(CodemapStaleness::Stale { total_changes: 1, .. })
    ));

    // With a journey registry, SessionStart suppresses the codemap nag completely...
    std::fs::create_dir_all(repo.join("docs/qa")).unwrap();
    std::fs::write(
        repo.join("docs/qa/journeys.yaml"),
        "version: 1\nupdated: '2026-12-18'\njourneys: []\n",
    )
    .unwrap();
    git(&["add", "docs/qa/journeys.yaml"]);
    git(&["commit", "-qm", "add journey registry"]);

    let with_registry = run_session_start("cas-14ed-with-registry");
    assert!(
        !with_registry.contains("<codemap-freshness"),
        "repo with journey registry must suppress SessionStart codemap warning: {with_registry}"
    );

    // ...while evaluate_codemap_freshness and `cas codemap status` still report real drift.
    assert!(matches!(
        evaluate_codemap_freshness(&cas_root).and_then(|e| e.staleness),
        Some(CodemapStaleness::Stale { total_changes: 2, .. })
    ));
    let name = concat!(
        module_path!(),
        "::session_start_suppresses_codemap_nag_with_journey_registry_while_status_stays_truthful"
    );
    let name = name.strip_prefix("cas::").unwrap_or(name);
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .current_dir(&repo)
        .env("CAS_14ED_STATUS_CAPTURE", "1")
        .env("CAS_ROOT", &cas_root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    crate::test_child::assert_passed(&stdout, name);
    assert!(
        stdout.contains("+src/later.rs") && stdout.contains("+docs/qa/journeys.yaml"),
        "`cas codemap status` must still report real staleness when a journey registry exists: {stdout}"
    );
}
