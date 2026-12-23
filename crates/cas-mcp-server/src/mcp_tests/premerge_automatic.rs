//! `premerge_automatic` tests that need nothing from the `cas` application.

use std::path::Path;
use cas_types::Task;
use crate::bounded_process::Command;
use crate::CasCore;
use crate::tools::core::workflow::premerge_verification::automatic::{
    LaunchError,
    Retry,
    codex_exec_args,
    codex_verifier_model,
    prompt,
    request_with_retry,
};
use crate::test_env_guard::TestEnvGuard;

/// GH #2023: Codex `exec` runs with approval: never, so the verifier's
/// Cassy server must be pre-approved and launchable from its own overrides.
#[test]
fn codex_verifier_preapproves_only_the_cassy_server_gh_2023() {
    let args = codex_exec_args("model", "high", Path::new("/out/verdict.json"));
    let mut config = toml::Table::new();
    for pair in args.windows(2).filter(|pair| pair[0] == "-c") {
        let (key, value) = pair[1].to_str().unwrap().split_once('=').unwrap();
        let value: toml::Table = toml::from_str(&format!("v = {value}")).unwrap();
        let mut table = &mut config;
        let path: Vec<_> = key.split('.').collect();
        for part in &path[..path.len() - 1] {
            table = table
                .entry(*part)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .unwrap();
        }
        table.insert(path[path.len() - 1].into(), value["v"].clone());
    }
    let servers = config.get("mcp_servers").and_then(|v| v.as_table());
    let cs = servers.and_then(|servers| servers.get("cs"));
    assert_eq!(
        cs.cloned(),
        Some(toml::Value::Table(
            toml::from_str(
                "command = \"cas\"\nargs = [\"serve\"]\ndefault_tools_approval_mode = \"approve\"",
            )
            .unwrap()
        )),
        "{config:?}"
    );
    assert_eq!(servers.map(|servers| servers.len()), Some(1), "{config:?}");
    assert!(args.windows(2).any(|pair| pair[0] == "--sandbox" && pair[1] == "read-only"));
    for (section, key) in [("features", "apps"), ("features", "plugins"), ("features", "memories"), ("skills", "include_instructions")] {
        assert_eq!(config[section][key].as_bool(), Some(false));
    }
}

#[test]
fn failed_launch_is_retried_unless_permanent_cas_d824() {
    let refusal = |retry, message: &str| LaunchError { retry, message: message.into() };
    let calls = std::cell::Cell::new(0);
    let transient = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        if calls.get() < 3 { Err(refusal(Retry::Backoff, "verifier_factory_launch: busy")) } else { Ok(()) }
    });
    assert_eq!((transient, calls.get()), (Ok(()), 3));
    calls.set(0);
    let permanent = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        Err(refusal(Retry::Never, "verifier_factory_scope: not this session"))
    });
    assert_eq!((permanent.is_err(), calls.get()), (true, 1));
    calls.set(0);
    let exhausted = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        Err(refusal(Retry::Backoff, "verifier_factory_launch: busy"))
    });
    assert_eq!((exhausted.map_err(|(attempts, _)| attempts), calls.get()), (Err(4), 4));
}

#[test]
fn daemon_bound_owner_is_a_live_supervisor_even_when_its_process_is_another_harness_cas_d824() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    // The supervisor's own harness process, alive and not this daemon.
    let mut harness = Command::new("sleep").arg("30").spawn().unwrap();
    let mut owner = cas_types::Agent::new("supervisor-owner-d824".into(), "supervisor-owner".into());
    owner.role = cas_types::AgentRole::Supervisor;
    owner.pid = Some(harness.id());
    crate::daemon::stamp_pid_fingerprint(&mut owner, harness.id());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let bound = CasCore::with_daemon(root.clone(), None, None);
    bound.bind_agent_identity(owner.id.clone(), crate::AgentIdentitySource::ServerInternal).unwrap();
    let resolved = bound.resolve_live_supervisor_authority();
    // An identity inherited from the environment is still refused.
    let inherited = CasCore::with_daemon(root.clone(), None, None);
    env.set("CAS_SESSION_ID", &owner.id);
    let refused = inherited.resolve_live_supervisor_authority();
    harness.kill().unwrap();
    harness.wait().unwrap();
    assert_eq!(resolved.map(|agent| agent.id).ok(), Some(owner.id));
    assert!(refused.is_err());
}

#[test]
fn automatic_context_carries_configured_qa_mode_cas_8f8b() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let task = Task::new("cas-8f8b-context".into(), "Review context".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, "owner", "owner",
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    // cas-ac975: the criteria-only switch (default on) drops the Quality phase; off restores it.
    const QUALITY_SECTIONS: [&str; 5] = ["## Phase 2: Quality", "PLAN-FIT", "RULING-FIT", "MODEL-BOUNDARY", "SIMPLICITY"];
    for (mode, criteria_only) in [(crate::config::QaMode::Batch, None), (crate::config::QaMode::PerTask, Some(false))] {
        let switch = criteria_only.map(|on| format!("[verification]\ncriteria_only = {on}\n")).unwrap_or_default();
        std::fs::write(root.join("config.toml"), format!("[qa]\nmode = '{mode}'\n{switch}")).unwrap();
        // Each configured server loads its mode once; this is not a
        // hot-reload contract for an already-running server.
        let core = CasCore::with_daemon(root.clone(), None, None);
        let input = prompt(&core, &task, &dispatch).unwrap();
        let present = QUALITY_SECTIONS.map(|section| input.contains(section));
        assert_eq!(present, [criteria_only.is_some(); 5], "criteria_only={criteria_only:?}");
        let context = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("qa").is_some())
            .unwrap_or(serde_json::Value::Null);
        assert_eq!(context["qa"]["mode"], serde_json::to_value(mode).unwrap());
        // GH #2047: repair history must not exceed the harness's 1 MiB input
        // limit. Keep the full source available rather than dropping criteria.
        let mut large = task.clone();
        large.notes = "history 🦀\n".repeat(120_000);
        large.acceptance_criteria = "Keep the caller's result exactly.".into();
        let input = prompt(&core, &large, &dispatch).unwrap();
        assert!(input.len() < 524_288, "prompt bytes: {}", input.len());
        let pointer = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|value| value["review_input_file"].as_str().map(str::to_owned))
            .expect("oversized input stays available in a bound file");
        let full: serde_json::Value = serde_json::from_slice(&std::fs::read(pointer).unwrap()).unwrap();
        assert_eq!(full["task"], serde_json::to_value(&large).unwrap());
        assert_eq!(full["dispatch"], serde_json::to_value(&dispatch).unwrap());
        assert_eq!(full["qa"]["mode"], serde_json::to_value(mode).unwrap());
    }
}

/// cas-3857 (2026-12-07): the verifier crashed with model_not_found on a
/// ChatGPT account whose catalogue lacks its model. It now runs the next
/// listed registry model and names the model it replaced.
#[test]
fn verifier_runs_the_next_listed_model_when_the_account_lacks_its_recipe_cas_3857() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    let mut account = crate::account_selection::tests::row(crate::accounts::Provider::Codex, "review", 6, 30.0, 10.0);
    account.folder = home.path().to_path_buf();
    let catalogue = |slugs: &[&str]| std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version": "99.0.0",
        "models": slugs.iter().map(|slug| serde_json::json!({"slug": slug})).collect::<Vec<_>>(),
    }).to_string()).unwrap();
    let installed = || Some("codex-cli 99.0.0".to_string());

    let recipe = cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Codex).unwrap().model.clone();

    catalogue(&["gpt-6-sol", "gpt-6-astra", "gpt-5.6-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6-sol".to_string(), Some(recipe.clone()))));
    catalogue(&["gpt-6.1-sol", "gpt-6-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6.1-sol".to_string(), Some(recipe.clone()))));
    catalogue(&["gpt-6.2-sol", "gpt-6.1-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6.2-sol".to_string(), Some(recipe.clone()))));
    catalogue(&[&recipe, "gpt-6.1-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok((recipe.clone(), None)));
    catalogue(&["gpt-6-astra"]);
    assert!(codex_verifier_model(&Default::default(), &account, &installed).is_err());
}
