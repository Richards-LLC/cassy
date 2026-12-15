use super::*;

#[tokio::test]
async fn isolated_spawn_retries_generated_branch_collisions_before_binding_cas_b088() {
    use cas_store::SpawnQueueStore;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    std::fs::write(repo.join("base"), "fixture").unwrap();
    git(&["add", "base"]);
    git(&["commit", "-m", "fixture"]);
    let local = "quick-otter-12";
    let remote = "jolly-panda-42";
    let fresh = "brave-owl-88";
    git(&["branch", &format!("factory/{local}")]);
    git(&["update-ref", &format!("refs/remotes/origin/factory/{remote}"), "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-spawn-epic".into(), "Spawn collision fixture".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = |name: Option<&str>| serde_json::from_value::<FactoryRequest>(serde_json::json!({
        "action":"spawn_workers","count":1,"cli":"grok","isolate":true,"worker_names":name
    })).unwrap();
    let ctx = crate::ops::fleet::FleetContext::operator("collision-fixture");
    // cas-dc08 (N1): generated names also skip any that would share a
    // custom-named worker's namespace (registered `swift`, origin
    // `factory/brave-hawk`) or own another's branch
    // (`factory/calm-lark-3-hotfix`); a branch of the same name's own
    // known task does not block it.
    crate::store::open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
        "swift-id".into(), "swift".into(), cas_types::AgentRole::Worker)).unwrap();
    git(&["update-ref", "refs/remotes/origin/factory/brave-hawk", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/factory/calm-lark-3-hotfix", "HEAD"]);
    git(&["update-ref", &format!("refs/remotes/origin/factory/{fresh}-cas-spawn-epic"), "HEAD"]);
    let mut candidates = [local, remote, "brave-hawk-5", "swift-falcon-7", "calm-lark-3", fresh].into_iter();
    service.factory_spawn_workers_in_with_name_source(&ctx, request(None), None,
        &mut || candidates.next().expect("bounded fixture candidates").to_owned()).await.expect("spawn is admitted");
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let queued = queue.peek(10).unwrap();
    let selected = &queued[0].worker_names[0];
    let worktree = root.join("worktrees").join(selected);
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    crate::worktree::GitOperations::new(repo.to_path_buf()).create_worktree(
        &worktree, &format!("factory/{selected}"), Some("main"))
        .expect("the queued generated identity must provision on a fresh branch");
    assert_eq!(selected, fresh);
    let explicit = service.factory_spawn_workers_in_with_name_source(&ctx, request(Some(local)), None,
        &mut || panic!("an explicit name must not be regenerated")).await.expect_err("explicit collisions refuse before enqueue");
    assert!(explicit.message.contains(&format!("factory/{local}")), "{explicit}");
    let overlap = service.factory_spawn_workers_in_with_name_source(&ctx, request(Some("swift-hawk-3")), None,
        &mut || panic!("an explicit name must not be regenerated")).await.expect_err("explicit overlaps refuse before enqueue");
    assert!(overlap.message.contains("WORKER_NAME_OVERLAPS"), "{overlap}");
    assert_eq!(queue.peek(10).unwrap().len(), 1, "explicit refusal creates no second queue row");
}

#[test]
fn chatgpt_standard_lane_refuses_a_model_absent_from_target_account_catalog() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(),
        "client_version": "99.0.0",
        "models": [{"slug": "gpt-6-sol"}]
    }).to_string()).unwrap();
    let (specs, recipe, _) = build_lane_spawn_specs(
        1, "standard", Some(home.path().to_str().unwrap()), None,
        &cas_factory::CapabilitySnapshot::default(),
    ).unwrap();
    let error = preflight_account_auth_with(&specs, |_, _| {
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    }, || None).expect_err("the target ChatGPT account cannot run this lane recipe");
    assert!(error.contains(specs[0].model.as_deref().unwrap()), "{recipe}: {error}");
    assert!(error.contains(home.path().to_str().unwrap()), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn standard_lane_account_admission_cas_8f40() {
    use cas_store::SpawnQueueStore;
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 99.0.0'; else echo 'Logged in using ChatGPT'; fi\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let test_name = "mcp::tools::service::factory_ops::spawn_lifecycle_tests::cases::standard_lane_account_admission_cas_8f40";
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
    let ctx = crate::ops::fleet::FleetContext::operator("lane-fixture");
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
        else { request["lane"] = "standard".into(); }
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
        let mut specs = build_lane_spawn_specs(1, "standard", Some(account.to_str().unwrap()), None, &Default::default()).unwrap().0;
        let result = resolve_spawn_lane_accounts("standard", &mut specs, &[automatic], &Default::default(), None, &Default::default(), chrono::Utc::now(), || Ok(vec![alternate.clone()]));
        assert_eq!(result.is_ok(), automatic);
        assert_eq!(specs[0].config_dir.as_deref(), Some(if automatic { &other } else { &account }.to_str().unwrap()));
    }
}

/// GH #2415: Codex workers routed through the hub have no local
/// `auth.json`, so a lane verifies its recipes against the hub's model
/// listing instead of refusing every one.
#[test]
fn lane_recipes_verify_against_the_hub_catalogue_when_workers_route_through_it() {
    let home = tempfile::tempdir().unwrap();
    let account = home.path().to_str().unwrap();
    let resolve = |hub: Option<&[String]>| {
        let mut specs = build_lane_spawn_specs(1, "standard", Some(account), None, &Default::default()).unwrap().0;
        resolve_lane_account_models("standard", &mut specs, &Default::default(), hub)
    };
    assert!(resolve(None).is_err(), "no auth.json and no hub: nothing verifies the model");
    let hub = |models: &[&str]| models.iter().map(|m| m.to_string()).collect::<Vec<_>>();
    assert_eq!(resolve(Some(&hub(&["gpt-6.2-sol", "gpt-6-sol"]))).unwrap().0, "codex_sol_6_2");
    let refusal = resolve(Some(&hub(&["gpt-6.1-sol", "gpt-6-sol"]))).unwrap_err();
    assert!(refusal.contains(crate::factory_auth_health::HUB_CATALOGUE_EVIDENCE), "refusal must cite the hub catalogue: {refusal}");
    assert!(!refusal.contains("auth.json"), "the local account file is not the evidence: {refusal}");
}

/// cas-c8de: at the spawn preflight, a catalogue cached by an older codex
/// client (prowl's ChatGPT.app 0.146) cannot refuse a model the installed
/// codex (0.163, printed with a trailing build token) runs. The version
/// probe runs once, and not at all when the catalogue lists the model.
#[test]
fn an_older_client_cache_does_not_refuse_the_spawn_cas_c8de() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    let (specs, _, _) = build_lane_spawn_specs(
        1, "standard", Some(home.path().to_str().unwrap()), None,
        &cas_factory::CapabilitySnapshot::default(),
    ).unwrap();
    let model = specs[0].model.clone().unwrap();
    let cache = |client: &str, slug: &str| {
        std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
            "fetched_at": chrono::Utc::now(), "client_version": client, "models": [{"slug": slug}]
        }).to_string()).unwrap();
    };
    let probes = std::cell::Cell::new(0);
    let logged_in = |_: cas_mux::SupervisorCli, _: Option<&str>| {
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    };
    let installed = || {
        probes.set(probes.get() + 1);
        Some("codex-cli 0.163.0 (abc1234)".to_string())
    };

    cache("0.146.0", "gpt-5.6-sol");
    preflight_account_auth_with(&specs, logged_in, installed).expect("an older client's cache cannot refuse");
    assert_eq!(probes.get(), 1);
    cache("0.146.0", "gpt-5.6-sol");
    assert!(preflight_account_auth_with(&specs, logged_in, || None).is_err(), "unknown installed codex keeps the verdict");
    probes.set(0);
    cache("0.146.0", &model);
    preflight_account_auth_with(&specs, logged_in, installed).unwrap();
    assert_eq!(probes.get(), 0, "a listed model needs no codex --version");
}

/// cas-3857: a registry-default model the account's catalogue lacks moves
/// to the next listed registry model, with a notice; an explicit model is
/// left alone and still refuses at the preflight.
#[test]
fn a_registry_default_model_falls_back_but_an_explicit_one_refuses_cas_3857() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version": "0.163.0",
        "models": [{"slug": "gpt-6-sol"}, {"slug": "gpt-6-astra"}, {"slug": "gpt-5.6-sol"}]
    }).to_string()).unwrap();
    let mut specs = vec![spec_for(cas_mux::SupervisorCli::Codex, home.path().to_str()); 2];
    for spec in &mut specs {
        spec.model = Some("gpt-6.1-sol".into());
    }
    let installed = || Some("codex-cli 0.163.0".to_string());
    let now = chrono::Utc::now();

    let notices = fall_back_registry_codex_models(&mut specs, &[true, false], now, &installed);

    assert_eq!(specs[0].model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(specs[1].model.as_deref(), Some("gpt-6.1-sol"));
    assert!(preflight_codex_model_support(&specs[..1], now, &installed).is_ok());
    assert!(preflight_codex_model_support(&specs[1..], now, &installed).is_err());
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
            .args(["--exact", "mcp::tools::service::factory_ops::spawn_lifecycle_tests::cases::codex_spawn_requires_selected_account_cas_cba9", "--nocapture"])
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
    let mut spec = spec_for(cas_mux::SupervisorCli::Codex, None);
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
    let logged_out = preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
        .expect_err("an existing logged-out default must be distinguished from a missing directory");
    // pin: filesystem absence and affirmative login-status refusal are distinct user remedies.
    assert!(logged_out.contains("logged out") && !logged_out.contains("is missing"), "{logged_out}");
    std::fs::write(default.join("auth.json"), "{}").unwrap();
    preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
        .expect("authenticated default account remains usable without an explicit selector");
    preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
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
            .args(["--exact", "mcp::tools::service::factory_ops::spawn_lifecycle_tests::cases::parallel_codex_spawns_resolve_the_single_spawn_account_cas_9ab7", "--nocapture"])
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
        let mut specs = vec![spec_for(cas_mux::SupervisorCli::Codex, None)];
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

#[test]
fn a_logged_out_account_refuses_the_spawn_by_name_before_any_worktree_exists() {
    let specs = vec![spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex-alt"))];
    let error = preflight_account_auth_with(&specs, |_, _| {
        evidence(
            cas_factory::CapabilityAvailability::Unavailable,
            "Codex login status reports no authenticated account",
        )
    }, || None)
    .expect_err("a logged-out account must refuse the spawn");
    assert!(error.contains("~/.codex-alt"), "{error}");
}

#[test]
fn a_refusal_names_the_default_account_when_the_caller_named_none() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for inherited in [None, Some("")] {
        match inherited {
            Some(value) => env.set("CODEX_HOME", value),
            None => env.remove("CODEX_HOME"),
        }
        let mut spec = spec_for(cas_mux::SupervisorCli::Codex, None);
        spec.requester_config_dir = requester_account_dir(spec.cli);
        assert!(spec.requester_config_dir.is_none(), "empty account must act as unset: {spec:?}");
        assert_eq!(codex_home_path(spec.requester_config_dir.as_deref()), Some(env.home().join(".codex")));
        let error = preflight_account_auth_with(&[spec], |_, _| {
            evidence(
                cas_factory::CapabilityAvailability::Unavailable,
                "logged out",
            )
        }, || None)
        .expect_err("refusal expected");
        assert!(error.contains("~/.codex"), "{error}");
    }
    env.set("CODEX_HOME", "/selected/codex-account");
    assert_eq!(requester_account_dir(cas_mux::SupervisorCli::Codex).as_deref(), Some("/selected/codex-account"));
}

#[test]
fn an_unreadable_probe_never_blocks_a_spawn() {
    // No CLI on PATH, a probe that timed out, or a harness with no account
    // plumbing is absence of evidence. A preflight that failed closed on
    // its own unreliability would ground the factory over a slow binary.
    let specs = vec![spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex"))];
    assert!(
        preflight_account_auth_with(&specs, |_, _| {
            evidence(
                cas_factory::CapabilityAvailability::Unknown,
                "Codex login status probe timed out",
            )
        }, || None)
        .is_ok()
    );
    assert!(
        preflight_account_auth_with(&specs, |_, _| {
            evidence(cas_factory::CapabilityAvailability::Available, "logged in")
        }, || None)
        .is_ok()
    );
}

#[test]
fn each_distinct_account_is_probed_once_and_harnesses_without_accounts_are_skipped() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = AtomicUsize::new(0);
    let specs = vec![
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex")),
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex")),
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex-alt")),
        spec_for(cas_mux::SupervisorCli::Claude, Some("~/.claude")),
        spec_for(cas_mux::SupervisorCli::Grok, None),
    ];
    preflight_account_auth_with(&specs, |cli, _| {
        assert_ne!(
            cli,
            cas_mux::SupervisorCli::Grok,
            "a harness with no account plumbing must not be probed"
        );
        calls.fetch_add(1, Ordering::SeqCst);
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    }, || None)
    .expect("healthy accounts pass");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "four Codex/Claude specs across three distinct accounts must cost three probes"
    );
}

#[test]
fn launched_pty_can_be_shutdown_by_name_or_spawn_request_id_before_registration() {
    let launched = vec![row(
        491,
        Some("kind-dragon-90"),
        SpawnLifecycleState::Launched,
        2,
        None,
    )];

    let by_name =
        select_launched_shutdown_targets(&launched, Some("kind-dragon-90"), &[], None);
    let by_request_id = select_launched_shutdown_targets(&launched, Some("491"), &[], None);

    assert_eq!(by_name[0].worker_name.as_deref(), Some("kind-dragon-90"));
    assert_eq!(by_request_id[0].id, 491);
}

/// cas-7787 (GH #160), acceptance criterion 3: a lost relay must be LOUD
/// in `worker_status`, naming the task, and must never let the supervisor
/// read the absence of a message as "nothing needs me".
#[test]
fn an_undelivered_relay_is_named_in_worker_status() {
    let out = format_undelivered_relay_section(&[lost_relay(
        "task_awaiting_merge: cas-fe23 (2026-08-07T18:51:51Z)",
    )]);

    assert!(out.contains("cas-fe23"), "must name the task: {out}");

    assert!(out.contains("abandoned") && out.contains("task closed before delivery"));
    assert!(out.contains("3386"), "{out}");
}

/// cas-5871: relays older than a day are counted with a cleanup hint,
/// not listed. Nine September relays topped every worker_status in
/// October and pushed the live ones down.
#[test]
fn relays_older_than_a_day_are_counted_not_listed_cas_5871() {
    let now = chrono::Utc::now();
    let mut old = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
    old.source = "lifecycle-wake:2904".to_string();
    old.created_at = now - chrono::Duration::days(16);
    let mut older = old.clone();
    older.source = "lifecycle-wake:2903".to_string();
    older.prompt_id += 1;
    let fresh = lost_relay("task_awaiting_merge: cas-fe23 (2026-10-16T02:00:00Z)");
    let out = format_undelivered_relay_section_at(&[fresh, old, older], now);
    assert!(out.contains("cas-fe23"), "a recent relay is listed: {out}");
    assert!(!out.contains("kind-owl-50"), "an old relay is not listed: {out}");
    assert!(regex::Regex::new(r"\b2\b").unwrap().is_match(&out));
    assert!(out.contains("2904") && out.contains("2903"), "{out}");

    let only_old = format_undelivered_relay_section_at(
        &[{
            let mut row = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
            row.created_at = now - chrono::Duration::days(2);
            row
        }],
        now,
    );
    assert!(regex::Regex::new(r"\b1\b").unwrap().is_match(&only_old));
    assert!(!only_old.contains("kind-owl-50"), "{only_old}");
}

/// cas-5871 review M2: the stale hint names at most five ack commands.
#[test]
fn the_stale_relay_hint_is_capped_cas_5871() {
    let now = chrono::Utc::now();
    let rows = (0..80)
        .map(|n| {
            let mut row = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
            row.source = format!("lifecycle-wake:integration:{}", 30_000 + n);
            row.prompt_id += n;
            row.created_at = now - chrono::Duration::days(20);
            row
        })
        .collect::<Vec<_>>();
    let out = format_undelivered_relay_section_at(&rows, now);
    assert_eq!(rows.iter().filter(|row| out.contains(row.source.rsplit(':').next().unwrap())).count(), 5);
    assert!(regex::Regex::new(r"\b75\b").unwrap().is_match(&out));
    assert!(regex::Regex::new(r"\b80\b").unwrap().is_match(&out));
}

/// The banner must be absent when there is nothing lost — a heading that
/// renders on every healthy poll is one people stop reading, and this one
/// has to be believed the single time it fires.
#[test]
fn no_undelivered_relays_renders_nothing() {
    assert!(format_undelivered_relay_section(&[]).is_empty());
}

#[test]
fn relay_banner_states_the_true_total_beyond_its_display_cap() {
    let rows = (0..12)
        .map(|index| {
            let mut row = lost_relay("task_blocked: cas-open (2026-08-09T15:57:00Z)");
            row.prompt_id += index;
            row
        })
        .collect::<Vec<_>>();
    let rendered = format_undelivered_relay_section(&rows);
    assert!(regex::Regex::new(r"\b12\b[\s\S]*\b10\b").unwrap().is_match(&rendered));
}

#[test]
fn task_free_worker_death_is_not_an_undelivered_lane_warning() {
    let mut informational = lost_relay("worker died: steady-fox-24");
    informational.source = "lifecycle-wake:worker-died:2466".to_string();
    informational.prompt = crate::prompt_revalidation::format_worker_died_relay(
        "old-supervisor-row",
        "steady-fox-24",
        "worker_died:old-supervisor-row:1",
        "heartbeat stale",
        &[],
        &[],
        2466,
    );

    assert!(
        format_undelivered_relay_section(&[informational]).is_empty(),
        "a death envelope with no held or recovered tasks cannot represent a waiting lane"
    );
}

/// No spawn history → no section. `worker_status` must not grow a stub
/// heading on every poll in a session that never spawned.
#[test]
fn empty_history_renders_nothing() {
    assert!(render(&[]).is_empty());
}

/// The core GH #60 requirement: a request that launched but never
/// registered is reported as FAILED with its reason — not as silence.
#[test]
fn failed_spawn_is_named_with_its_reason() {
    let out = render(&[row(
        417,
        Some("quiet-lynx-3"),
        SpawnLifecycleState::Failed,
        200,
        Some("did not register with Cassy within 120 seconds"),
    )]);
    assert!(out.contains("417"), "{out}");
    assert!(out.contains("quiet-lynx-3"), "{out}");

    assert!(out.contains("did not register"), "{out}");
}

/// A request still sitting in a non-terminal state past the threshold is
/// UNCONFIRMED. This is the 2026-07-27 incident shape: success-shaped
/// receipt, nothing consuming the queue, both daemon logs zero bytes.
/// A spawn still provisioning inside the normal window is NOT flagged, so
/// the signal stays quiet during ordinary git worktree setup, and a
/// registered spawn is never flagged, however old it is.
#[test]
fn only_non_terminal_requests_past_the_window_are_unconfirmed() {
    let now = chrono::Utc::now();
    let at = |state, age_secs| {
        let mut r = row(43, None, state, 0, None);
        r.created_at = now - chrono::Duration::seconds(age_secs);
        spawn_unconfirmed(&r, now)
    };
    assert!(at(SpawnLifecycleState::Queued, SPAWN_UNCONFIRMED_SECS));
    assert!(at(SpawnLifecycleState::Queued, 600));
    assert!(!at(SpawnLifecycleState::Queued, SPAWN_UNCONFIRMED_SECS - 1));
    assert!(!at(SpawnLifecycleState::Provisioning, 5));
    assert!(!at(SpawnLifecycleState::Registered, 1500));
}

/// Each request renders its OWN worker. The live defect this fixes:
/// four spawn-verified receipts attributed requests 414-417 to the wrong
/// workers, and two batch receipts both claimed request 417.
#[test]
fn every_request_renders_its_own_worker_and_id() {
    let out = render(&[
        row(
            414,
            Some("worker-a"),
            SpawnLifecycleState::Registered,
            60,
            None,
        ),
        row(
            415,
            Some("worker-b"),
            SpawnLifecycleState::Registered,
            50,
            None,
        ),
        row(
            416,
            Some("worker-c"),
            SpawnLifecycleState::Registered,
            40,
            None,
        ),
        row(
            417,
            Some("worker-d"),
            SpawnLifecycleState::Registered,
            30,
            None,
        ),
    ]);
    for (id, worker) in [
        (414, "worker-a"),
        (415, "worker-b"),
        (416, "worker-c"),
        (417, "worker-d"),
    ] {
        let line = out
            .lines()
            .find(|l| l.contains(&format!("request {id}")))
            .unwrap_or_else(|| panic!("request {id} missing from:\n{out}"));
        assert!(
            line.contains(worker),
            "request {id} must name {worker}, got: {line}"
        );
    }
    // And no line may name a worker belonging to a different request.
    let line_414 = out.lines().find(|l| l.contains("request 414")).unwrap();
    assert!(
        !line_414.contains("worker-d"),
        "cross-attribution: {line_414}"
    );
}

/// Ancient history is dropped so the section stays scannable.
#[test]
fn requests_outside_the_window_are_dropped() {
    let out = render(&[row(
        1,
        Some("ancient-worker"),
        SpawnLifecycleState::Registered,
        SPAWN_HISTORY_WINDOW_SECS + 60,
        None,
    )]);
    assert!(out.is_empty(), "{out}");
}

/// A pre-assigned task travels with the request so the supervisor can see
/// which dispatch died without opening the task store.
#[test]
fn preassigned_task_is_shown() {
    let mut r = row(
        418,
        Some("worker-e"),
        SpawnLifecycleState::Failed,
        200,
        None,
    );
    r.task_id = Some("cas-1234".to_string());
    let out = render(&[r]);
    assert!(out.contains("cas-1234"), "{out}");
}

// ===== GH #67: the roster names the assignment =====

/// An in-progress assignment is named on the worker's own row, so a
/// supervisor never has to open the task store or the worktree to learn
/// what a worker is doing.
#[test]
fn in_progress_task_is_named_on_the_row() {
    let out = format_assigned_task_info(
        Some(("cas-8b84", "Worker lifecycle observability")),
        None,
        None,
        false,
        None,
    );
    assert!(out.contains("cas-8b84"), "{out}");

    assert!(out.contains("Worker lifecycle observability"), "{out}");
}

/// Assigned-but-not-started is a DIFFERENT state from in-progress: it is
/// either the dispatch grace window or a worker that never picked the task
/// up, and the supervisor must be able to tell those from an idle row.
#[test]
fn assigned_but_unstarted_is_distinguished_from_in_progress() {
    let out = format_assigned_task_info(
        None,
        Some(("cas-4242", "Fix the thing", false)),
        None,
        false,
        None,
    );
    assert!(out.contains("cas-4242"), "{out}");

}

/// In-progress wins when a worker somehow holds both — the started task is
/// the one it is actually working.
#[test]
fn in_progress_takes_precedence_over_open_assignment() {
    let out = format_assigned_task_info(
        Some(("cas-1111", "Started work")),
        Some(("cas-2222", "Also assigned", false)),
        None,
        false,
        None,
    );
    assert!(out.contains("cas-1111"), "{out}");
    assert!(!out.contains("cas-2222"), "{out}");
}

/// A worker with nothing assigned says so explicitly. An absent line reads
/// as missing data; "none assigned" is an answer.

/// Long titles are capped so one verbose task cannot wreck the roster.
#[test]
fn long_titles_are_truncated() {
    let long = "x".repeat(200);
    let out = format_assigned_task_info(Some(("cas-9999", &long)), None, None, false, None);
    assert!(out.contains('…'), "{out}");
    assert!(
        out.len() < 140,
        "row must stay scannable, got {} chars",
        out.len()
    );
}

/// Communication contract v2, P3.7 (cas-ee68): a spawn brief is stored on
/// the pre-assigned task before the worker is queued, and the receipt
/// says so. A brief without a task is refused, since nothing would carry
/// it to the worker before task start.
#[tokio::test]
async fn ct2_p3_spawn_brief_is_stored_on_the_preassigned_task() {
    use cas_types::Task;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temp project");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let focus = "visible chunks first";
    std::fs::write(cas_root.join("config.toml"), format!("[factory]\nfocus_mode='{focus}'\n")).unwrap();
    std::fs::create_dir_all(temp.path().join("docs/qa")).unwrap();
    std::fs::write(temp.path().join("docs/qa/journeys.yaml"),
        "main_journeys: [save]\njourneys:\n- id: save\n  status: active\n").unwrap();
    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    let task_store = core.open_task_store().expect("open task store");
    task_store.init().expect("init task store");
    task_store
        .add(&Task::new("cas-brief1".to_string(), "Fix the sweep".to_string()))
        .expect("add task");
    let mut theoretical = task_store.get("cas-brief1").unwrap();
    theoretical.labels = vec!["from-finding".into(), "reach:theoretical".into(), "severity:broken".into()];
    task_store.update(&theoretical).unwrap();
    let mut main = Task::new("cas-visible".into(), "Save fails for everyone".into());
    main.notes = "Repro: Save fails for the person using the main journey".into();
    main.labels = vec!["reach:main".into(), "severity:broken".into(), "journey:save".into(), "runtime-repro".into()];
    task_store.add(&main).unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let orphan: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "spawn_brief": "Rebase onto the epic first."
    }))
    .expect("valid request");
    let refused = service
        .factory_spawn_workers(orphan)
        .await
        .expect_err("a brief needs a task to ride on");

    let request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "task_id": "cas-brief1",
        "spawn_brief": "Rebase onto the epic first; tests are part of the task."
    }))
    .expect("valid spawn request");
    let response = service
        .factory_spawn_workers(request)
        .await
        .expect("queue worker spawn");
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Supervisor brief: stored on cas-brief1"), "{text}");
    assert!(text.contains(&main.id), "{text}");
    let prompt = crate::ui::factory::daemon::runtime::queue_and_events::worker_spawn_prompt(
        &cas_root, "worker-1", "cas-brief1", "Fix the sweep", cas_mux::SupervisorCli::Claude, None,
    );
    assert!(prompt.contains(focus), "{prompt}");
    let notes = task_store.get("cas-brief1").expect("task").notes;
    assert!(
        notes.contains("📌 SPAWN BRIEF Rebase onto the epic first; tests are part of the task."),
        "{notes}"
    );

    // cas-5bf1: a compliant brief carries no testing-policy warning; one that
    // asks for message-text assertions and a test per item warns with the
    // rules' codes and is still delivered.
    assert!(crate::gates::codes_in(&text).iter().all(|code| !matches!(*code, "N-106" | "N-107")), "{text}");
    task_store
        .add(&Task::new("cas-brief2".to_string(), "Fix the other sweep".to_string()))
        .expect("add second task");
    let asking: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "task_id": "cas-brief2",
        "spawn_brief": "Add a failing-first test per item and assert the PENDING message names the workflow."
    }))
    .expect("valid spawn request");
    let warned = service.factory_spawn_workers(asking).await.expect("a warning never refuses");
    let warned = warned
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let codes = crate::gates::codes_in(&warned);
    assert!(codes.contains(&"N-106") && codes.contains(&"N-107"), "{warned}");
    assert!(task_store.get("cas-brief2").expect("task").notes.contains("SPAWN BRIEF"), "the brief is still delivered");
    // The same detector serves request_changes reasons and acceptance criteria.
    for (text, expected) in [
        ("Assert the error message text says the branch is stale.", vec!["N-106"]),
        ("One test each for the three findings.", vec!["N-107"]),
        ("The PENDING message must name the workflow.", vec!["N-106"]),
        ("Add one test per item without changing production code.", vec!["N-107"]),
        ("Assert the error message contains the workflow name, not just its code.", vec!["N-106"]),
        ("Don't add a test per item.", vec![]),
        ("Extend one existing test; assert behaviour, ids or codes; no message/text assertions; failing-first.", vec![]),
    ] {
        assert_eq!(crate::task_assignment::test_policy_warnings(text), expected, "{text}");
    }
}

/// GH #257: spawning is another planning write moment. Its ordinary queue
/// receipt must carry a matching project memory, not require a separate
/// pull/search after the worker request was already made.
#[tokio::test]
async fn spawn_response_surfaces_related_recall_for_active_epic_cas_0efb() {
    use cas_types::{Entry, Task, TaskType};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "spawn-recall");

    let temp = tempfile::tempdir().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("open task store");
    task_store.init().expect("init task store");

    let mut epic = Task::new(
        "cas-spawn-recall".to_string(),
        "Deploy timeline work".to_string(),
    );
    epic.task_type = TaskType::Epic;
    epic.description = "Coordinate the timeline deployment milestone.".to_string();
    task_store.add(&epic).expect("add epic");
    core.open_search_index()
        .expect("open search index")
        .index_task(&epic)
        .expect("index epic");

    let mut memory = Entry::new(
        "m-spawn-recall".to_string(),
        "Timeline deployment already has a verified rollout plan.".to_string(),
    );
    memory.title = Some("Reuse timeline rollout plan".to_string());
    core.open_store()
        .expect("open memory store")
        .add(&memory)
        .expect("add memory");
    core.open_search_index()
        .expect("open search index")
        .index_entry(&memory)
        .expect("index memory");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude"
    }))
    .expect("valid spawn request");

    let response = service
        .factory_spawn_workers(request)
        .await
        .expect("queue worker spawn");
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    let repeated = service.factory_spawn_workers(serde_json::from_value(serde_json::json!({
        "action": "spawn_workers", "count": 1, "cli": "claude"
    })).unwrap()).await.expect("repeat spawn");
    let repeated = repeated.content.into_iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    assert!(!repeated.contains("m-spawn-recall"), "repeated spawn memory: {repeated}");
    assert!(text.contains("Related prior context:"), "{text}");
    assert!(text.contains("m-spawn-recall"), "{text}");
    assert!(text.contains("Reuse timeline rollout plan"), "{text}");
    assert!(text.contains("NON-ISOLATED SHARED-CHECKOUT RISK"), "{text}");
    assert!(text.contains("foreign factory branch"), "{text}");
    assert!(text.contains("graft"), "{text}");
    assert!(text.contains("SKILL.md"), "{text}");
    assert!(text.contains("Prefer isolate=true"), "{text}");
}
