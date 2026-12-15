//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/spawn_lifecycle_tests/cases.rs`
//! that need the `cas` application.

use crate::mcp::tools::service::factory_ops::account_preflight::preflight_account_auth;
use crate::mcp::tools::service::factory_ops::spawn_specs::recommend_spawn_accounts;

fn codex_spec() -> cas_mux::WorkerSpec {
    cas_mux::WorkerSpec { cli: cas_mux::SupervisorCli::Codex, ..Default::default() }
}

#[cfg(unix)]
#[test]
fn codex_spawn_requires_selected_account_cas_cba9() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.163.0'; exit 0; fi\nif [ -f \"$CODEX_HOME/auth.json\" ]; then echo 'Logged in'; else echo 'Not logged in'; exit 1; fi\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    if std::env::var_os("CODEX_SPAWN_FIXTURE_CHILD").is_none() {
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp_app_tests::codex_spawn_accounts::codex_spawn_requires_selected_account_cas_cba9", "--nocapture"])
            .env("PATH", &bin)
            .env("CODEX_SPAWN_FIXTURE_CHILD", "1")
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let logged_in = env.home().join(".codex-b@example.com");
    std::fs::create_dir_all(&logged_in).unwrap();
    std::fs::write(logged_in.join("auth.json"), "{}").unwrap();
    let logged_out = env.home().join(".codex-a@example.com");
    std::fs::create_dir_all(&logged_out).unwrap();
    let mut spec = codex_spec();
    let error = preflight_account_auth(&[spec.clone()])
        .expect_err("unselected account must refuse before launch");
    for detail in [
        "config_dir",
        logged_in.to_str().unwrap(),
        "No worktree was created",
    ] {
        assert!(error.contains(detail), "missing {detail:?}: {error}");
    }
    assert!(
        !error.contains(logged_out.to_str().unwrap()),
        "logged-out home must not be offered: {error}"
    );
    // cas-2ece: a transiently missing usage report must not send the
    // spawn back to the logged-out default when one home is logged in.
    let default = env.home().join(".codex");
    std::fs::create_dir_all(&default).unwrap();
    let mut unresolved = vec![spec.clone()];
    let selection_notice = recommend_spawn_accounts(
        &mut unresolved,
        false, // Direct Codex spawn without a lane or explicit account.
        &Default::default(),
        &Default::default(),
        chrono::Utc::now(),
        |provider| crate::account_registry::collect_for(provider, env.home(), false),
    ).unwrap();
    assert_eq!(unresolved[0].config_dir.as_deref(), logged_in.to_str(), "{selection_notice}");
    assert!(selection_notice.contains("usage unknown"), "{selection_notice}");
    preflight_account_auth(&unresolved)
        .expect("the recommended logged-in home passes spawn auth despite unknown usage");
    spec.config_dir = Some(logged_in.to_str().unwrap().to_string());
    preflight_account_auth(&[spec.clone()]).expect("explicit account passes auth preflight");
    spec.requester_config_dir = spec.config_dir.take();
    preflight_account_auth(&[spec]).expect("captured CODEX_HOME passes auth preflight");
    // An implicit default is already the worker's launch target; accepting
    // its authenticated login never chooses a different registered account.
    let logged_out = preflight_account_auth(&[codex_spec()])
        .expect_err("an existing logged-out default must be distinguished from a missing directory");
    // pin: filesystem absence and affirmative login-status refusal are distinct user remedies.
    assert!(logged_out.contains("logged out") && !logged_out.contains("is missing"), "{logged_out}");
    std::fs::write(default.join("auth.json"), "{}").unwrap();
    preflight_account_auth(&[codex_spec()])
        .expect("authenticated default account remains usable without an explicit selector");
    preflight_account_auth(&[codex_spec()])
        .expect("consecutive calls resolve the same authenticated default");
}

/// cas-9ab7: parallel spawns refused for a missing default Codex home
/// right after a single spawn succeeded. Their concurrent `codex login
/// status` probes outlast the 2 s timeout, so no registry read confirms
/// the account the single spawn took.
#[cfg(unix)]
#[test]
fn parallel_codex_spawns_resolve_the_single_spawn_account_cas_9ab7() {
    use std::os::unix::fs::PermissionsExt;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.163.0'; exit 0; fi\n\
            if [ -f \"$HOME/contended\" ]; then sleep 3; fi\n\
            if [ -f \"$CODEX_HOME/auth.json\" ]; then echo 'Logged in'; else echo 'Not logged in'; exit 1; fi\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    if std::env::var_os("CODEX_SPAWN_FIXTURE_CHILD").is_none() {
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp_app_tests::codex_spawn_accounts::parallel_codex_spawns_resolve_the_single_spawn_account_cas_9ab7", "--nocapture"])
            // `sleep` for the contended probe; the fake codex stays first.
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("CODEX_SPAWN_FIXTURE_CHILD", "1")
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let account = env.home().join(".codex-b@example.com");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("auth.json"), "{}").unwrap();
    let home = env.home().to_path_buf();
    let resolve = || {
        let mut specs = vec![codex_spec()];
        let notice = recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(),
            chrono::Utc::now(), |provider| crate::account_registry::collect_for(provider, &home, false))?;
        preflight_account_auth(&specs).map(|()| specs[0].config_dir.clone()).map_err(|error| format!("{error}{notice}"))
    };
    // A single spawn is the baseline; the parallel ones then overlap
    // while every login probe outlasts its timeout.
    let baseline = resolve().unwrap();
    assert_eq!(baseline.as_deref(), account.to_str());
    std::fs::write(home.join("contended"), "").unwrap();
    let start = std::sync::Barrier::new(4);
    let parallel: Vec<_> = std::thread::scope(|scope| {
        let spawns: Vec<_> = (0..4).map(|_| scope.spawn(|| { start.wait(); resolve() })).collect();
        spawns.into_iter().map(|spawn| spawn.join().unwrap()).collect()
    });
    for result in parallel {
        assert_eq!(result.unwrap_or_else(|error| panic!("{error}")), baseline);
    }
}
