//! `factory_target_cache_named` tests that need nothing from the `cas` application.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::time::{Duration, SystemTime};

use crate::factory_target_cache::*;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

fn service(core: crate::CasCore) -> crate::CasService {
    #[cfg(feature = "mcp-proxy")]
    let service = crate::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::CasService::new(core);
    service
}

fn fixture() -> (
    crate::test_env_guard::TestEnvGuard,
    PathBuf,
    PathBuf,
    cas_types::Task,
    TargetCachePolicy,
) {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().canonicalize().unwrap().join("repo");
    let cas = crate::store::init_cas_dir(&repo).unwrap();
    let scratch = env.home().canonicalize().unwrap().join("scratch");
    fs::write(
        cas.join("config.toml"),
        format!("[factory]\nscratch_root = {:?}\n", scratch),
    )
    .unwrap();
    let worker = cas.join("worktrees/retired");
    fs::create_dir_all(&worker).unwrap();
    fs::write(worker.join("source.rs"), b"keep source").unwrap();
    drop(owner::acquire(&cas, &worker).unwrap().unwrap());
    let target = crate::factory_scratch::worker_target_dir(&worker);
    fs::create_dir_all(target.join("debug")).unwrap();
    fs::write(target.join("debug/output"), b"regenerable").unwrap();
    fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
    let mut agent = cas_types::Agent::new("retired-owner".into(), "retired".into());
    agent.pid = Some(i32::MAX as u32);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
    agent.pid_starttime = Some(1);
    agent.status = cas_types::AgentStatus::Shutdown;
    agent
        .metadata
        .insert("clone_path".into(), worker.display().to_string());
    crate::store::open_agent_store(&cas)
        .unwrap()
        .register(&agent)
        .unwrap();
    let mut task = cas_types::Task::new("cas-done".into(), "finished work".into());
    task.assignee = Some(agent.id);
    task.status = cas_types::TaskStatus::Closed;
    crate::store::open_task_store(&cas)
        .unwrap()
        .add(&task)
        .unwrap();
    let old =
        filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(7200));
    for entry in WalkDir::new(&target).contents_first(true) {
        filetime::set_file_mtime(entry.unwrap().path(), old).unwrap();
    }
    let unrelated = worker.join("target");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("proof.txt"), b"keep proof").unwrap();
    let policy = TargetCachePolicy {
        high_watermark_percent: 100,
        low_watermark_percent: 99,
        min_idle_secs: 60,
        retention_count: 1,
    };
    (env, cas, target, task, policy)
}

#[tokio::test]
async fn named_consent_mcp_route_is_narrow_and_dry_by_default() {
    use rmcp::handler::server::wrapper::Parameters;
    #[cfg(target_os = "macos")]
    if run_test_in_lsof_denied_child() {
        return;
    }

    let (_env, cas, target, _task, _policy) = fixture();
    let config = fs::read_to_string(cas.join("config.toml")).unwrap();
    fs::write(
        cas.join("config.toml"),
        format!("{config}target_cache_min_idle_secs = 60\n"),
    )
    .unwrap();
    let supervisor = cas_types::Agent::new_with_role(
        "supervisor".into(),
        "supervisor".into(),
        cas_types::AgentRole::Supervisor,
    );
    let agents = crate::store::open_agent_store(&cas).unwrap();
    agents.register(&supervisor).unwrap();
    let core = crate::CasCore::with_daemon(cas.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id.clone());
    let service = service(core);
    let request = |force, dry_run| {
        serde_json::json!({"action":"gc_cleanup", "full":true,
        "reclaim_unknown_target": target, "force":force, "dry_run":dry_run})
    };
    for (force, dry_run) in [(true, None), (false, Some(false))] {
        let result = service
            .factory_request(Parameters(
                serde_json::from_value(request(force, dry_run)).unwrap(),
            ))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(
            target.join("debug/output").is_file(),
            "incomplete consent reclaimed cache"
        );
    }
    // JSON carries both the summary and the full text of the named preview.
    let mut preview = request(false, Some(true));
    preview.as_object_mut().unwrap().remove("full");
    preview["json"] = true.into();
    let preview = service
        .factory_request(Parameters(serde_json::from_value(preview).unwrap()))
        .await
        .unwrap();
    let preview = format!("{preview:?}");
    assert!(preview.contains("same reclaim_unknown_target with dry_run=true full=true"), "{preview}");
    for broader in ["gc_cleanup force=true", "gc cleanup --full", "gc cleanup --json"] {
        assert!(!preview.contains(broader), "named preview suggests {broader}: {preview}");
    }
    let mut incompatible = request(true, Some(false));
    incompatible["artifacts"] = true.into();
    assert!(
        service
            .factory_request(Parameters(serde_json::from_value(incompatible).unwrap()))
            .await
            .is_err()
    );
    assert!(target.exists());
    let result = service
        .factory_request(Parameters(
            serde_json::from_value(request(true, Some(false))).unwrap(),
        ))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    #[cfg(target_os = "macos")]
    {
        let report = target_cache_status(&result);
        assert_eq!(report["dry_run"], true);
        assert_eq!(report["reclaimed_bytes"], 0);
        assert!(target.join("debug/output").is_file());
        assert_eq!(report["terminal_reclaim_command"].as_str(), Some(TERMINAL_RECLAIM_COMMAND));
        let mut default_view = request(true, Some(false));
        default_view.as_object_mut().unwrap().remove("full");
        let result = service
            .factory_request(Parameters(serde_json::from_value(default_view).unwrap()))
            .await
            .unwrap();
        let text = result
            .content
            .iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(text.contains(TERMINAL_RECLAIM_COMMAND), "default view dropped the terminal handoff: {text}");
        assert!(target.join("debug/output").is_file());
    }
    #[cfg(not(target_os = "macos"))]
    assert!(!target.exists(), "native MCP named reclaim failed: {result:?}");
    assert!(cas.join("worktrees/retired/source.rs").is_file());
    assert!(cas.join("worktrees/retired/target/proof.txt").is_file());
    assert!(
        agents.get("retired-owner").is_ok(),
        "named route entered unrelated stale-agent GC"
    );
}

#[cfg(target_os = "linux")]
async fn legacy_mcp_request(
    service: &crate::CasService,
    target: &Path,
    dry_run: bool,
) -> serde_json::Value {
    use rmcp::handler::server::wrapper::Parameters;
    let request = serde_json::from_value(serde_json::json!({"action":"gc_cleanup", "full":true,
        "reclaim_unknown_target":target, "force":true, "dry_run":dry_run}))
    .unwrap();
    let result = service.factory_request(Parameters(request)).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    target_cache_status(&result)
}

fn target_cache_status(result: &rmcp::model::CallToolResult) -> serde_json::Value {
    let text = result
        .content
        .iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(
        text.lines()
            .find_map(|line| line.strip_prefix("TARGET_CACHE_STATUS_JSON="))
            .expect(&text),
    )
    .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn legacy_exact_mcp_routes_preserve_scope_and_destructive_guards() {
    let (_env, cas, unrelated, _task, _policy) = fixture();
    let proc_root = cas.parent().unwrap().join("proc-fixture");
    let process = proc_root.join("123");
    fs::create_dir_all(process.join("fd")).unwrap();
    fs::write(process.join("stat"), "123 (fixture process) S 0 0 0 0 0 0").unwrap();
    std::os::unix::fs::symlink("/unrelated", process.join("cwd")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/program", process.join("exe")).unwrap();
    fs::write(process.join("cmdline"), b"program\0").unwrap();
    fs::write(process.join("maps"), b"").unwrap();
    let _process_fixture = ProcessFixture::new(&cas, &proc_root);
    let config = format!(
        "{}target_cache_min_idle_secs = 60\n",
        fs::read_to_string(cas.join("config.toml")).unwrap()
    );
    fs::write(cas.join("config.toml"), &config).unwrap();
    let core = crate::CasCore::with_daemon(cas.clone(), None, None);
    core.set_agent_id_for_testing("supervisor".into());
    let supervisor = cas_types::Agent::new_with_role(
        "supervisor".into(),
        "supervisor".into(),
        cas_types::AgentRole::Supervisor,
    );
    crate::store::open_agent_store(&cas)
        .unwrap()
        .register(&supervisor)
        .unwrap();
    let service = service(core);
    let checkout = cas.join("epic-missing-gitdir");
    fs::create_dir_all(&checkout).unwrap();
    fs::write(
        checkout.join(".git"),
        "gitdir: /nonexistent-eaf7/git-admin\n",
    )
    .unwrap();
    let worker_checkout = cas.join("worktrees/missing-gitdir");
    fs::create_dir_all(&worker_checkout).unwrap();
    fs::write(
        worker_checkout.join(".git"),
        "gitdir: /nonexistent-eaf7/worker-admin\n",
    )
    .unwrap();
    let targets = [
        checkout.join("target"),
        cas.join("merge-sweeps/assembly-target"),
        worker_checkout.join("target"),
    ];
    let old =
        filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(7200));
    let age = |target: &Path| {
        for entry in WalkDir::new(target).contents_first(true) {
            filetime::set_file_mtime(entry.unwrap().path(), old).unwrap();
        }
    };
    for target in &targets {
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(target.join("debug/output"), b"regenerable").unwrap();
        fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
        fs::write(target.parent().unwrap().join("source.rs"), b"keep WIP").unwrap();
        age(target);
    }
    let proof = cas.join("artifacts/cas-proof/LEDGER.md");
    fs::create_dir_all(proof.parent().unwrap()).unwrap();
    fs::write(&proof, b"durable proof").unwrap();
    for target in &targets {
        let named = inspect_named(&cas, _policy, target, &[], true).unwrap();
        assert_eq!(named.caches.len(), 1);
        assert_eq!(named.caches[0].ownership(), CacheOwnership::Unknown);
        let preview = legacy_mcp_request(&service, target, true).await;
        assert_eq!(
            preview["caches"].as_array().unwrap().len(),
            1,
            "named route scanned unrelated caches: {preview}"
        );
        assert_eq!(
            preview["caches"][0]["path"],
            serde_json::to_value(target).unwrap()
        );
        assert_eq!(preview["reclaimed_bytes"], 0);
        let parent = legacy_mcp_request(&service, target.parent().unwrap(), false).await;
        assert_eq!(parent["reclaimed_bytes"], 0);
        let alias = target.with_file_name("alias-target");
        std::os::unix::fs::symlink(target, &alias).unwrap();
        let alias_report = legacy_mcp_request(&service, &alias, false).await;
        assert_eq!(alias_report["reclaimed_bytes"], 0);
        let output = target.join("debug/output");
        let handle = fs::File::open(&output).unwrap();
        std::os::unix::fs::symlink(&output, process.join("fd/3")).unwrap();
        let live = legacy_mcp_request(&service, target, false).await;
        assert_eq!(live["reclaimed_bytes"], 0);
        assert_eq!(live["caches"][0]["disposition"], "live_process", "{live}");
        drop(handle);
        fs::remove_file(process.join("fd/3")).unwrap();
        fs::remove_file(process.join("maps")).unwrap();
        fs::create_dir(process.join("maps")).unwrap();
        let opaque = legacy_mcp_request(&service, target, false).await;
        assert_eq!(opaque["reclaimed_bytes"], 0);
        assert_eq!(
            opaque["caches"][0]["disposition"], "indeterminate",
            "{opaque}"
        );
        fs::remove_dir(process.join("maps")).unwrap();
        fs::write(process.join("maps"), b"").unwrap();
        fs::write(&output, b"regenerable").unwrap();
        let recent = legacy_mcp_request(&service, target, false).await;
        assert_eq!(recent["reclaimed_bytes"], 0);
        assert_eq!(
            recent["caches"][0]["disposition"], "recent_write",
            "{recent}"
        );
        age(target);
        fs::write(target.join("LEDGER.md"), b"embedded proof").unwrap();
        age(target);
        let evidence = legacy_mcp_request(&service, target, false).await;
        assert_eq!(evidence["reclaimed_bytes"], 0);
        assert_eq!(
            fs::read(target.join("LEDGER.md")).unwrap(),
            b"embedded proof"
        );
        fs::remove_file(target.join("LEDGER.md")).unwrap();
        age(target);
        let dangling = target.parent().unwrap().join("dangling-evidence");
        std::os::unix::fs::symlink(target.join("absent-evidence"), &dangling).unwrap();
        fs::write(
            cas.join("config.toml"),
            format!("{config}artifacts_root = {:?}\n", dangling),
        )
        .unwrap();
        let indeterminate = legacy_mcp_request(&service, target, false).await;
        assert_eq!(indeterminate["reclaimed_bytes"], 0);
        assert_eq!(
            indeterminate["caches"][0]["disposition"], "indeterminate",
            "{indeterminate}"
        );
        fs::write(cas.join("config.toml"), &config).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"regenerable");
        let reclaimed = legacy_mcp_request(&service, target, false).await;
        assert!(!target.exists(), "legacy exact reclaim failed: {reclaimed}");
        assert_eq!(reclaimed["caches"].as_array().unwrap().len(), 1);
        assert_eq!(reclaimed["caches"][0]["disposition"], "reclaimed");
        assert_eq!(
            fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
            b"keep WIP"
        );
        assert_eq!(fs::read(&proof).unwrap(), b"durable proof");
        assert!(unrelated.join("debug/output").is_file());
    }
}
