//! `factory_preflight` tests that need nothing from the `cas` application.

use std::path::PathBuf;
use std::time::Duration;
use crate::bounded_process::{Command, Deadline};
use crate::factory_preflight::collect_live_capability_snapshot;
use crate::factory_preflight::test_support::capability_snapshot_without_binaries;

#[test]
fn application_repo_probe_distinguishes_git_failure_from_deadline() {
    use crate::bounded_process::BoundedCommandError;
    use crate::factory_preflight::{Application, FactoryPreflightHooks, RepositoryFailure, RepositoryProbe};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = env.home();
    let missing = root.join("missing");
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "preflight"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());

    let budget = Duration::from_secs(3);
    let probe = Application.repo_probe(Deadline::after(budget), budget, 1);
    let branch = &["symbolic-ref", "--short", "HEAD"];
    assert_eq!(probe.git_output(root, branch).unwrap(), "preflight");
    assert!(matches!(probe.git_output(&missing, branch), Err(BoundedCommandError::Io)));
    assert!(matches!(
        probe.collect_repository_facts(&missing, &missing.join(".cas")),
        Err(RepositoryFailure::Missing(_))
    ));

    let expired = Application.repo_probe(Deadline::after(Duration::ZERO), budget, 1);
    assert!(matches!(expired.git_output(root, branch), Err(BoundedCommandError::TimedOut)));
    assert!(matches!(
        expired.collect_repository_facts(root, &root.join(".cas")),
        Err(RepositoryFailure::TimedOut)
    ));
}
