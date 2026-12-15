//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/spawn_lifecycle_tests/cases.rs`
//! (formerly `cas-cli/src/mcp/tools/service/factory_ops/spawn_lifecycle_tests/cases.rs`)
//! that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::fleet::FleetContext;
use crate::mcp::tools::service::CasService;
use crate::mcp::tools::service::factory_ops::account_preflight::preflight_account_auth;
use crate::mcp::tools::service::factory_ops::spawn_specs::recommend_spawn_accounts;
use crate::mcp::tools::service::factory_ops::spawn_specs::{build_lane_spawn_specs, resolve_spawn_lane_accounts};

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

#[cfg(unix)]
#[tokio::test]
async fn codex_lane_account_admission_cas_8f40() {
    use cas_store::SpawnQueueStore;
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 99.0.0'; else echo 'Logged in using ChatGPT'; fi\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let test_name = "mcp_app_tests::codex_spawn_accounts::codex_lane_account_admission_cas_8f40";
    if std::env::var_os("CODEX_LANE_ADMISSION_CHILD").is_none() {
        let paths = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", paths).env("CODEX_LANE_FIXTURE_BIN", &bin).env("CODEX_LANE_ADMISSION_CHILD", "1")
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), test_name);
        return;
    }
    env.set("CAS_TEST_HUB_PATH", std::env::var_os("CODEX_LANE_FIXTURE_BIN").unwrap());
    env.remove("CODEX_HOME");
    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(project.path()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-m", "fixture"]);
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-lane-epic".into(), "Lane admission".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    let account = env.home().join(".codex-selected");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    // A different account's primary support must not authorize this account.
    let other = env.home().join(".codex");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    std::fs::write(other.join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version":"99.0.0", "models":[{"slug":"gpt-6.2-sol"}]
    }).to_string()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let ctx = FleetContext::operator("lane-fixture");
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    for (case, age, models, explicit, expected) in [
        ("stale", 8, vec!["gpt-6-sol"], false, None),
        ("unsupported", 0, vec!["gpt-5.6-sol"], false, None),
        ("explicit", 0, vec!["gpt-6-sol"], true, None),
        ("primary", 0, vec!["gpt-6.2-sol"], false, Some("gpt-6.2-sol")),
    ] {
        std::fs::write(account.join("models_cache.json"), serde_json::json!({
            "fetched_at": chrono::Utc::now() - chrono::Duration::days(age),
            "client_version":"99.0.0", "models":models.iter().map(|slug| serde_json::json!({"slug":slug})).collect::<Vec<_>>()
        }).to_string()).unwrap();
        let mut request = serde_json::json!({"action":"spawn_workers", "count":1, "isolate":true,
            "worker_names":case, "config_dir":account});
        if explicit { request["cli"] = "codex".into(); request["model"] = "gpt-6.1-sol".into(); }
        else { request["lane"] = "light".into(); }
        let before = queue.peek(10).unwrap().len();
        let result = service.factory_spawn_workers_in_with_name_source(&ctx, serde_json::from_value(request).unwrap(), None,
            &mut || panic!("explicit identity")).await;
        if let Some(model) = expected {
            result.unwrap_or_else(|error| panic!("{case}: {error}"));
            let rows = queue.peek(10).unwrap();
            assert_eq!(rows.len(), before + 1);
            let spec: cas_mux::WorkerSpec = serde_json::from_str(rows.last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
            assert_eq!(spec.model.as_deref(), Some(model));
            assert_eq!(spec.config_dir.as_deref(), account.to_str());
        } else {
            assert!(result.is_err(), "{case}: unverified or unsupported lane must refuse before queueing");
            assert_eq!(queue.peek(10).unwrap().len(), before);
        }
        assert!(!root.join("worktrees").join(case).exists());
    }
    std::fs::remove_file(account.join("models_cache.json")).unwrap();
    let mut alternate = crate::account_selection::tests::row(crate::accounts::Provider::Codex, "alternate", 6, 30.0, 10.0);
    alternate.folder = other.clone();
    for automatic in [false, true] {
        let mut specs = build_lane_spawn_specs(1, "light", Some(account.to_str().unwrap()), None, &Default::default()).unwrap().0;
        let result = resolve_spawn_lane_accounts("light", &mut specs, &[automatic], &Default::default(), None, &Default::default(), chrono::Utc::now(), || Ok(vec![alternate.clone()]));
        assert_eq!(result.is_ok(), automatic);
        assert_eq!(specs[0].config_dir.as_deref(), Some(if automatic { &other } else { &account }.to_str().unwrap()));
    }
}
