//! Factory preflight capability snapshots through the application's harness
//! probes and account discovery.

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

#[test]
fn doctor_preflight_snapshot_includes_fable_taste_route() {
    let _env =
        crate::test_env_guard::TestEnvGuard::with_optional_vars(&[("CLAUDE_CONFIG_DIR", None)]);
    // Missing binaries produce deterministic unavailable evidence without auth/network probes.
    let snapshot = capability_snapshot_without_binaries(Deadline::after(Duration::from_secs(1)));
    let (identity, evidence) = snapshot
        .availability
        .iter()
        .find(|(identity, _)| identity.model == "claude-fable-5-2")
        .expect("doctor/preflight must collect the registry's taste recipe");
    assert_eq!(identity.harness, "claude");
    assert_eq!(identity.provider, "anthropic");
    assert_eq!(
        evidence.availability,
        cas_factory::CapabilityAvailability::Unavailable
    );
    assert!(cas_factory::resolve_lane("taste", &snapshot).is_err());
}

#[cfg(unix)]
#[test]
fn codex_light_lane_uses_registered_codex_accounts_cas_09fe() {
    use std::os::unix::fs::PermissionsExt;

    if let Some(home) = std::env::var_os("CAS_09FE_CAPABILITY_CHILD") {
        let home = PathBuf::from(home);
        let account = home.join(".codex-z-requester@example.test");
        let snapshot = collect_live_capability_snapshot();
        let decision = cas_factory::resolve_lane("light", &snapshot)
            .expect("a logged-out default must not hide a usable registered Codex account");
        assert_eq!(decision.spec.cli, cas_mux::SupervisorCli::Codex);
        assert_eq!(decision.spec.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(decision.spec.effort, Some(cas_mux::Effort::Medium));
        assert!(
            decision.spec.config_dir.is_none()
                || decision.spec.config_dir.as_deref() == account.to_str(),
            "lane routing must preserve the requester's account, even when another usable account sorts first: {:?}",
            decision.spec.config_dir
        );
        assert!(decision.warnings.is_empty());

        if std::env::var_os("CODEX_HOME").is_none() {
            assert!(
                decision.spec.config_dir.is_none(),
                "the shared recommender chooses the unscoped account"
            );
            for name in [
                ".codex-z-requester@example.test",
                ".codex-usable@example.test",
            ] {
                std::fs::remove_file(home.join(name).join("auth.json")).unwrap();
            }
            assert!(
                cas_factory::resolve_lane("light", &collect_live_capability_snapshot())
                    .is_err(),
                "registered directories without usable logins cannot activate a lane"
            );
        }
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CODEX_HOME");
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex 1.0'; exit 0; fi\nif [ -f \"${CODEX_HOME:-$HOME/.codex}/auth.json\" ]; then echo 'Logged in using ChatGPT'; else echo 'Not logged in'; exit 1; fi\n",
    ).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let default = env.home().join(".codex");
    std::fs::create_dir_all(&default).unwrap();
    std::fs::write(default.join("config.toml"), "").unwrap();
    let account = env.home().join(".codex-usable@example.test");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("auth.json"), "{}").unwrap();
    let requester = env.home().join(".codex-z-requester@example.test");
    std::fs::create_dir_all(&requester).unwrap();
    std::fs::write(requester.join("auth.json"), "{}").unwrap();

    // Keep the fake CLI on this child's PATH, never the process-global PATH.
    for selected in [Some(&requester), None] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "factory_ops_app_tests::factory_preflight::codex_light_lane_uses_registered_codex_accounts_cas_09fe",
            "--nocapture",
        ])
        .env("CAS_09FE_CAPABILITY_CHILD", env.home())
        .env("PATH", &bin);
        if let Some(selected) = selected {
            command.env("CODEX_HOME", selected);
        } else {
            command.env_remove("CODEX_HOME");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
