use std::path::Path;
use std::time::Duration;

use crate::bounded_process::{Command, Deadline};
use crate::factory_preflight::{
    RepositoryFacts, RepositoryFailure, RepositoryProbe, classify_repository,
};

#[test]
fn repository_collection_keeps_host_home_separate_from_project_cas_root() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(project.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "fixture@example.invalid:/org/preflight-boundary.git",
    ]);
    std::fs::create_dir(project.path().join(".cas")).unwrap();

    let active =
        crate::tools::core::task::repo_context::resolve_path_context(project.path(), "main")
            .unwrap();
    let configured =
        crate::tools::core::task::repo_context::resolve_path_context(project.path(), "main")
            .unwrap();
    assert_eq!(
        active.repo_selector,
        "remote:example.invalid/org/preflight-boundary"
    );
    assert_eq!(active.repo_selector, configured.repo_selector);
    let resolved = crate::tools::core::task::repo_context::resolve_repo_context(
        &project.path().join(".cas"),
        &cas_types::WorkTarget {
            repo_selector: active.repo_selector.clone(),
            target_branch: "main".to_string(),
        },
    );
    assert!(resolved.is_ok(), "direct resolution failed: {resolved:?}");

    let probe = crate::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let facts = probe.collect_repository_facts(project.path(), &project.path().join(".cas"));
    assert!(
        matches!(facts, Ok(RepositoryFacts { ref selector, ref target_branch })
            if selector == "remote:example.invalid/org/preflight-boundary" && target_branch == "main"),
        "unexpected repository facts: {facts:?}"
    );
}

#[test]
fn repository_preflight_honors_binding_without_disclosing_host_paths() {
    use cas_store::KnownRepoStore;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let home = dirs::home_dir().unwrap();
    let clone_a = home.join("clone-a");
    let clone_b = home.join("clone-b");
    let git = |repo: &Path, args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    for repo in [&clone_a, &clone_b] {
        std::fs::create_dir(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:org/preflight-shared.git",
            ],
        );
        std::fs::create_dir(repo.join(".cas")).unwrap();
        crate::store::known_repos::register_repo_strict(repo).unwrap();
    }
    let (selector, root_b, common_b) =
        crate::tools::core::task::repo_context::binding_identity_for_path(&clone_b).unwrap();
    crate::store::known_repos::open_host_known_repo_store()
        .unwrap()
        .bind(&selector, &root_b, &common_b)
        .unwrap();

    let probe = crate::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let ready = probe.collect_repository_facts(&clone_b, &clone_b.join(".cas"));
    assert!(matches!(ready, Ok(RepositoryFacts { ref selector, .. })
        if selector == "remote:github.com/org/preflight-shared"));
    assert!(matches!(
        probe.collect_repository_facts(&clone_a, &clone_a.join(".cas")),
        Err(RepositoryFailure::Wrong)
    ));

    git(
        &clone_b,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:org/changed.git",
        ],
    );
    let stale = probe.collect_repository_facts(&clone_a, &clone_a.join(".cas"));
    assert!(matches!(stale, Err(RepositoryFailure::StaleBinding)));
    let mut findings = Vec::new();
    let report = classify_repository(stale, &mut findings);
    let serialized = serde_json::to_string(&(report, findings)).unwrap();
    assert!(serialized.contains("repository.binding_stale"));
    assert!(!serialized.contains(home.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_a.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_b.to_string_lossy().as_ref()));
}
