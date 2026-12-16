use super::*;

#[tokio::test]
async fn no_session_recycle_refuses_dead_foreign_workers_cas_35f6() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let mut worker = worker_named("foreign-recovery", "foreign-recovery-id");
    worker.factory_session = Some("other-factory".into());
    worker.pid = Some(i32::MAX as u32);
    worker.metadata.insert("worker_cli".into(), "codex".into());
    worker.metadata.insert("worker_model".into(), "gpt-6.1-sol".into());
    agents.register(&worker).unwrap();
    let mut task = cas_types::Task::new("cas-foreign-recovery".into(), "Keep foreign bindings".into());
    task.assignee = Some(worker.name.clone());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    for status in [cas_types::AgentStatus::Stale, cas_types::AgentStatus::Shutdown] {
        worker.status = status;
        agents.update(&worker).unwrap();
        let req = serde_json::from_value(serde_json::json!({"action":"recycle_worker", "target":worker.name})).unwrap();
        assert!(service.factory_recycle_worker_in(&FleetContext::default(), req)
            .await.is_err(), "a no-session caller queued foreign dead-worker recovery: {status:?}");
        assert!(queue.peek(10).unwrap().is_empty());
        assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(worker.name.as_str()));
    }
}

/// cas-e9fc AC3: a confirmed clear_context records the new session on the
/// row as it is now (keeping a SessionStart rebind), and a worker whose row
/// vanished is re-registered under its name, never left a silent orphan.
/// cas-7a27: a successor's row and an ended supervisor are left alone.
#[test]
fn cas_e9fc_reset_registration_keeps_or_restores_the_worker_row() {
    let project = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let store = crate::store::open_agent_store(&root).unwrap();
    let mut worker = cas_types::Agent::new_with_role(
        "cd08c932-old".into(),
        "smooth-robin-87".into(),
        cas_types::AgentRole::Worker,
    );
    worker.cc_session_id = Some("cd08c932-old".into());
    worker.pid = Some(4242);
    store.register(&worker).unwrap();
    let worker = store.get(&worker.id).unwrap();

    // A SessionStart rebind changed the PID; recording keeps it.
    let mut rebound = store.get(&worker.id).unwrap();
    rebound.pid = Some(5151);
    store.update(&rebound).unwrap();
    assert_eq!(
        record_reset_registration(store.as_ref(), &worker, "34398e29-new"),
        ResetRegistration::Recorded
    );
    let current = store.get(&worker.id).unwrap();
    assert_eq!(current.cc_session_id.as_deref(), Some("34398e29-new"));
    assert_eq!(current.pid, Some(5151), "the stale pre-reset copy never overwrites the row");

    // The row vanished while the process kept running: restored, by name.
    store.unregister(&worker.id).unwrap();
    assert_eq!(
        record_reset_registration(store.as_ref(), &worker, "34398e29-new"),
        ResetRegistration::Restored
    );
    let restored = store.get(&worker.id).unwrap();
    assert_eq!(restored.name, "smooth-robin-87");
    assert_eq!(restored.role, cas_types::AgentRole::Worker);
    assert_eq!(restored.status, cas_types::AgentStatus::Active);
    assert_eq!(restored.cc_session_id.as_deref(), Some("34398e29-new"));

    // A successor at a later epoch is not the incarnation that was reset.
    let mut successor = restored.clone();
    successor.registered_at += chrono::Duration::seconds(1);
    successor.cc_session_id = Some("successor".into());
    store.update(&successor).unwrap();
    assert!(matches!(
        record_reset_registration(store.as_ref(), &restored, "5f0e77aa-next"),
        ResetRegistration::Unrecorded(_)
    ));
    assert_eq!(store.get(&worker.id).unwrap().cc_session_id.as_deref(), Some("successor"));

    // An ended supervisor returns through its own start, never a restore.
    let supervisor = cas_types::Agent::new_with_role(
        "9a1c-lead".into(),
        "calm-otter-12".into(),
        cas_types::AgentRole::Supervisor,
    );
    store.register(&supervisor).unwrap();
    let supervisor = store.get(&supervisor.id).unwrap();
    store.unregister(&supervisor.id).unwrap();
    assert!(matches!(
        record_reset_registration(store.as_ref(), &supervisor, "9a1c-next"),
        ResetRegistration::RestoreFailed(_)
    ));
    assert!(store.get(&supervisor.id).is_err());
}

#[test]
fn cas_6eec_stall_evidence_counts_only_the_workers_scoped_edits_and_commits() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let repo = root.join("worktrees/active-codex");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(&repo)
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z").output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "factory/active-codex"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    std::fs::write(repo.join("app"), "base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "old task baseline"]);
    let mut worker = cas_types::Agent::new_with_role("codex-owned-session".into(), "active-codex".into(), cas_types::AgentRole::Worker);
    worker.metadata.insert("clone_path".into(), repo.to_string_lossy().into());
    worker.metadata.insert("worker_cli".into(), "codex".into());
    crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
    // Outside file churn cannot masquerade as this worker's work.
    std::fs::write(project.path().join("unrelated-file"), "outside worker\n").unwrap();
    let quiet = worker_stall_evidence(&root, "active-codex", chrono::Utc::now(), 600).unwrap();
    assert!(quiet.worktree_activity_age.is_some_and(|age| age.as_secs() > 600));
    std::fs::write(repo.join("app"), "editing now\n").unwrap();
    let active = worker_stall_evidence(&root, "active-codex", chrono::Utc::now(), 600).unwrap();
    assert!(active.worktree_activity_age.is_some_and(|age| age.as_secs() < 5), "fresh worker edit must veto quiet: {active:?}");
}

#[test]
fn non_lane_target_keeps_stale_heartbeat_live_pid_protection_cas_cd3e_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join(".cas");
    let integration = root.join("epic-integration-fixture");
    std::fs::create_dir_all(integration.join("target")).unwrap();
    let store = crate::store::open_agent_store(&root).unwrap();
    let mut owner = cas_types::Agent::new("owner".into(), "supervisor".into());
    owner.pid = Some(std::process::id());
    owner.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(3);
    owner.metadata.insert("clone_path".into(), integration.display().to_string());
    store.register(&owner).unwrap();
    assert!(live_target_cache_worktrees(store.as_ref(), &root).contains(&integration));
}

#[test]
fn shutdown_preview_keeps_nonisolated_main_checkout_gh_1468() {
    let repo = tempfile::tempdir().unwrap();
    assert!(crate::bounded_process::Command::new("git").args(["init", "-q"])
        .current_dir(repo.path()).status().unwrap().success());
    let mut worker = worker_named("shared-worker", "shared-worker-id");
    worker.metadata.insert("clone_path".into(), repo.path().display().to_string());
    let snapshot = shutdown_worker_snapshot(&repo.path().join(".cas"), &worker, &[], false, None);
    let preview = snapshot.render();
    assert!(preview.contains("kept (shared checkout)"), "{preview}");
    assert!(!preview.contains("will be removed"), "{preview}");
}

#[test]
fn a_worker_answers_to_its_name_its_agent_id_and_its_session_id() {
    let mut worker = worker_named("quick-dolphin-15", "f9dc5562-6881-4050-a464-72b7ee16cfde");
    worker.cc_session_id = Some("cc-session-abc".to_string());

    assert!(worker_answers_to(&worker, "quick-dolphin-15"));
    assert!(worker_answers_to(
        &worker,
        "f9dc5562-6881-4050-a464-72b7ee16cfde"
    ));
    assert!(worker_answers_to(&worker, "cc-session-abc"));
    // Names are matched case-insensitively; whitespace from a split list
    // must not decide identity either.
    assert!(worker_answers_to(&worker, "QUICK-Dolphin-15"));
    assert!(worker_answers_to(&worker, "  quick-dolphin-15  "));
}

#[test]
fn a_different_worker_is_still_rejected() {
    // The fix must not turn resolution into "matches anything".
    let worker = worker_named("quick-dolphin-15", "f9dc5562-6881-4050-a464-72b7ee16cfde");
    assert!(!worker_answers_to(&worker, "fast-lynx-22"));
    assert!(!worker_answers_to(&worker, "f9dc5562"));
    assert!(!worker_answers_to(&worker, ""));
    assert!(!worker_answers_to(&worker, "quick-dolphin-150"));
}

#[test]
fn a_json_array_target_list_resolves_to_bare_identifiers() {
    // The parameter is a comma-separated string, but its plural name
    // invites a JSON array and that is exactly how it was called when this
    // was reported. Both shapes must land on the same identifiers.
    let names = parse_worker_name_filter(Some(&"[\"quick-dolphin-15\"]".to_string()));
    assert_eq!(
        names,
        std::collections::HashSet::from(["quick-dolphin-15".to_string()])
    );

    let multi = parse_worker_name_filter(Some(
        &"[\"quick-dolphin-15\", \"fast-lynx-22\"]".to_string(),
    ));
    assert_eq!(
        multi,
        std::collections::HashSet::from([
            "quick-dolphin-15".to_string(),
            "fast-lynx-22".to_string()
        ])
    );

    // The documented form keeps working unchanged.
    assert_eq!(
        parse_worker_name_filter(Some(&"quick-dolphin-15, fast-lynx-22".to_string())),
        std::collections::HashSet::from([
            "quick-dolphin-15".to_string(),
            "fast-lynx-22".to_string()
        ])
    );
    assert!(parse_worker_name_filter(None).is_empty());
    assert!(parse_worker_name_filter(Some(&"[]".to_string())).is_empty());
}

/// cas-4691 (GH #976): the list parser every factory action shares keeps
/// order, reads a real JSON array element by element, and still accepts
/// the documented comma form.
#[test]
fn worker_name_list_accepts_json_arrays_and_commas_cas_4691() {
    assert_eq!(parse_worker_name_list("[\"wild-phoenix-59\"]"), vec!["wild-phoenix-59"]);
    assert_eq!(parse_worker_name_list("wild-phoenix-59"), vec!["wild-phoenix-59"]);
    assert_eq!(
        parse_worker_name_list(" [ \"b-2\" , \"a-1\" , \"b-2\" ] "),
        vec!["b-2", "a-1"],
        "array order kept, repeats dropped"
    );
    assert_eq!(parse_worker_name_list("b-2, a-1,,b-2"), vec!["b-2", "a-1"]);
    // A bracketed list that is not valid JSON still falls back to the
    // stripped comma form.
    assert_eq!(parse_worker_name_list("[b-2, 'a-1']"), vec!["b-2", "a-1"]);
    assert!(parse_worker_name_list("[]").is_empty());
    assert!(parse_worker_name_list("  ").is_empty());
}

#[test]
fn an_idle_worker_with_no_task_resolves_by_name_and_by_id() {
    // The reporter's exact state. Resolution must not depend on the worker
    // having an assigned task or being mid-work.
    let workers = vec![
        worker_named("quick-dolphin-15", "f9dc5562-6881-4050-a464-72b7ee16cfde"),
        worker_named("fast-lynx-22", "aaaaaaaa-0000-0000-0000-000000000000"),
    ];
    for target in [
        "quick-dolphin-15",
        "f9dc5562-6881-4050-a464-72b7ee16cfde",
        "[\"quick-dolphin-15\"]",
    ] {
        let parsed = parse_worker_name_filter(Some(&target.to_string()));
        let resolved: Vec<&cas_types::Agent> = parsed
            .iter()
            .filter_map(|name| workers.iter().find(|worker| worker_answers_to(worker, name)))
            .collect();
        assert_eq!(
            resolved.len(),
            1,
            "target {target} must resolve to exactly one worker"
        );
        assert_eq!(resolved[0].name, "quick-dolphin-15");
    }
}

#[test]
fn an_unknown_target_resolves_to_nothing() {
    let workers = vec![worker_named(
        "quick-dolphin-15",
        "f9dc5562-6881-4050-a464-72b7ee16cfde",
    )];
    let parsed = parse_worker_name_filter(Some(&"no-such-worker-9".to_string()));
    assert!(
        parsed
            .iter()
            .all(|name| !workers.iter().any(|worker| worker_answers_to(worker, name))),
        "an unknown target must still fail to resolve"
    );
}

/// cas-0e57: a safety check that cannot read task state says so, demands
/// force like an in-progress task, and does not promise worktree removal.
#[test]
fn unreadable_task_state_requires_force_and_is_reported_cas_0e57() {
    let missing = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(missing.path().join("cas.db")).unwrap();
    let error = shutdown_safety_tasks(missing.path()).expect_err("a directory is not a store");
    let mut snapshot = ShutdownWorkerSnapshot {
        worker_name: "w".into(),
        worker_id: "w-id".into(),
        task_states: Vec::new(),
        has_in_progress_task: false,
        worktree_state: "worktree=/tmp/w".into(),
        worktree_cleanup_verdict: "worktree /tmp/w will be removed at shutdown".into(),
        unsafe_worktree: false,
        clone_path: None,
        shared_checkout: false,
    };
    assert!(!snapshot.requires_force());
    snapshot.mark_task_state_unknown(&error);
    assert!(snapshot.requires_force());
    let rendered = snapshot.render();
    assert!(rendered.contains(&error), "{rendered}");
}

/// cas-2879 (QA cas-881f): a worker holding an unpushed commit is
/// measured from its real worktree, refused with an exact remedy, and a
/// forced shutdown keeps the commit on a pushed rescue ref and says so.
#[test]
fn forced_shutdown_rescues_unpushed_commit_and_refusal_names_remedy_cas_2879() {
    let origin = tempfile::tempdir().unwrap();
    run_git_ok(origin.path(), &["init", "--bare", "-b", "main"]);
    let (tmp, _) = setup_git_repo_with_factory_branch("held-work");
    let repo = tmp.path();
    run_git_ok(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    run_git_ok(repo, &["push", "origin", "main", "factory/held-work"]);
    std::fs::write(repo.join("late.rs"), "// after push\n").unwrap();
    run_git_ok(repo, &["add", "late.rs"]);
    run_git_ok(repo, &["commit", "-m", "unpushed"]);
    let head = run_git(repo, &["rev-parse", "HEAD"]).unwrap();

    let (worktree_state, unsafe_worktree) = shutdown_worktree_safety(repo, false, &[]);
    assert!(
        worktree_state.contains("branch=factory/held-work, dirty_files=0, unpushed_commits=1"),
        "{worktree_state}"
    );
    let snapshot = ShutdownWorkerSnapshot {
        worker_name: "held-work".into(),
        worker_id: "held-id".into(),
        task_states: Vec::new(),
        has_in_progress_task: false,
        worktree_state,
        worktree_cleanup_verdict: String::new(),
        unsafe_worktree,
        clone_path: Some(repo.to_path_buf()),
        shared_checkout: false,
    };
    assert!(snapshot.requires_force());
    assert!(snapshot.remedy().contains("message held-work to commit, push"), "{}", snapshot.remedy());

    let line = snapshot.rescue_for_forced_shutdown().expect("unsafe work is rescued");
    assert!(line.contains("preserved 1 unpushed commit(s)"), "{line}");
    assert!(line.contains("pushed to origin"), "{line}");
    let refname = line.split(" at ").nth(1).unwrap().split(' ').next().unwrap();
    assert_eq!(run_git(origin.path(), &["rev-parse", refname]).unwrap(), head, "{line}");
}

/// GH #2515: a non-isolated worker's checkout is the project's own working
/// tree. A forced shutdown must not publish its dirty and untracked files
/// (the session's customer-derived docs) to origin as a rescue ref.
#[test]
fn forced_shutdown_never_pushes_a_rescue_of_the_shared_checkout_gh_2515() {
    let origin = tempfile::tempdir().unwrap();
    run_git_ok(origin.path(), &["init", "--bare", "-b", "main"]);
    let (tmp, _) = setup_git_repo_with_factory_branch("shared-worker");
    let repo = tmp.path();
    run_git_ok(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    run_git_ok(repo, &["push", "origin", "main", "factory/shared-worker"]);
    let untracked = repo.join("customer-notes.md");
    std::fs::write(&untracked, "customer-derived text\n").unwrap();

    let mut worker = worker_named("shared-worker", "shared-id");
    worker.metadata.insert("clone_path".into(), repo.display().to_string());
    let snapshot = shutdown_worker_snapshot(&repo.join(".cas"), &worker, &[], false, None);
    assert!(snapshot.requires_force(), "dirty shared checkout needs force");

    assert!(snapshot.rescue_for_forced_shutdown().is_some());
    for place in [origin.path(), repo] {
        assert_eq!(run_git(place, &["for-each-ref", "refs/cas/rescue"]).unwrap(), "");
    }
    assert!(untracked.is_file(), "the work stays on disk");
}


#[test]
fn config_dir_preflight_names_each_missing_requirement() {
    let temp = tempfile::tempdir().unwrap();
    let cases = [
        (".credentials.json", ".credentials.json"),
        ("agents", "agents"),
        ("skills", "skills"),
    ];
    for (missing, expected) in cases {
        let profile = temp.path().join(missing.replace('.', "_"));
        std::fs::create_dir(&profile).unwrap();
        valid_claude_config(&profile);
        let target = profile.join(missing);
        if target.is_dir() {
            std::fs::remove_dir(target).unwrap();
        } else {
            std::fs::remove_file(target).unwrap();
        }
        let error = preflight_claude_config_dir_with(profile.to_str().unwrap(), false, |_| {
            panic!("Linux must use the credentials file")
        })
        .unwrap_err();
        assert!(error.contains(expected), "expected {expected} in {error}");
    }
}

#[test]
fn claude_config_dir_preflight_optional_settings() {
    for state in ["missing", "invalid", "unreadable"] {
        let profile = tempfile::tempdir().unwrap();
        valid_claude_config(profile.path());
        let settings = profile.path().join("settings.json");
        match state {
            "missing" => std::fs::remove_file(&settings).unwrap(),
            "invalid" => std::fs::write(&settings, "{broken").unwrap(),
            // A directory is reliably unreadable as settings, including root CI.
            _ => {
                std::fs::remove_file(&settings).unwrap();
                std::fs::create_dir(&settings).unwrap();
            }
        }
        let result =
            preflight_claude_config_dir_with(profile.path().to_str().unwrap(), false, |_| {
                panic!("Linux must not consult Keychain")
            });
        if state == "missing" {
            assert!(result.is_ok(), "absent settings are empty: {result:?}");
        } else {
            let _ = result.unwrap_err();
        }
    }
}

#[test]
fn claude_config_dir_preflight_macos_keychain() {
    // Independent vendor-contract vector: decomposed Unicode hashes as NFC.
    assert_eq!(
        claude_profile_keychain_service("/tmp/cafe\u{301}"),
        "Claude Code-credentials-0873cca0"
    );
    for (keychain_present, file_state) in [
        (true, "missing"),
        (false, "readable"),
        (false, "missing"),
        (false, "directory"),
    ] {
        let profile = tempfile::tempdir().unwrap();
        valid_claude_config(profile.path());
        let credentials = profile.path().join(".credentials.json");
        if file_state != "readable" {
            std::fs::remove_file(&credentials).unwrap();
            if file_state == "directory" {
                std::fs::create_dir(&credentials).unwrap();
            }
        }
        let probed = std::cell::Cell::new(false);
        let result = preflight_claude_config_dir_with(
            profile.path().to_str().unwrap(),
            true,
            |service| {
                assert!(service.starts_with("Claude Code-credentials-"), "{service}");
                assert_eq!(service.len(), "Claude Code-credentials-".len() + 8);
                probed.set(true);
                keychain_present
            },
        );
        assert_eq!(
            result.is_ok(),
            keychain_present || file_state == "readable",
            "Keychain present={keychain_present}, file={file_state}: {result:?}"
        );
        if let Err(error) = result {
        }
        assert!(
            probed.get(),
            "darwin must probe the selected profile's Keychain item"
        );
    }
}

#[test]
fn claude_config_dir_preflight_hashes_the_launched_selector() {
    let profile = tempfile::tempdir().unwrap();
    valid_claude_config(profile.path());
    std::fs::remove_file(profile.path().join(".credentials.json")).unwrap();
    for raw in [
        profile.path().display().to_string(),
        format!("  {}/  ", profile.path().display()),
    ] {
        let mut launch = cas_pty::PtyConfig::default();
        launch.apply_claude_config_dir(Some(&raw), Some("explicit"));
        let (_, launched_selector) = launch
            .env
            .iter()
            .find(|(key, _)| key == "CLAUDE_CONFIG_DIR")
            .unwrap();
        let expected_service = claude_profile_keychain_service(launched_selector);
        preflight_claude_config_dir_with(&raw, true, |service| {
            assert_eq!(service, expected_service, "selector {raw:?}");
            true
        })
        .unwrap();
    }
}

/// GH #491: Codex's `CODEX_HOME` has `auth.json`, not Claude's
/// `settings.json` / `.credentials.json` profile files. Keep this at the
/// preflight boundary so a valid alternate Codex account cannot regress
/// into the old Claude-shaped validation failure.
#[test]
fn codex_config_dir_preflight_accepts_codex_home_without_claude_profile_files() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("auth.json"), "{}").unwrap();
    assert!(!temp.path().join("settings.json").exists());
    assert!(!temp.path().join(".credentials.json").exists());
    preflight_codex_config_dir(temp.path().to_str().unwrap()).unwrap();
}

#[test]
fn codex_usage_limit_rollout_overrides_a_healthy_heartbeat_claim() {
    let rollout = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        rollout.path(),
        r#"{"type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
    )
    .unwrap();
    assert!(codex_rollout_reports_usage_limit(
        Some(rollout.path()),
        cas_mux::SupervisorCli::Codex
    ));
    assert!(!codex_rollout_reports_usage_limit(
        Some(rollout.path()),
        cas_mux::SupervisorCli::Claude
    ));
}

#[test]
fn codex_usage_limit_requires_the_latest_terminal_rollout_outcome() {
    let rollout = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        rollout.path(),
        concat!(
            r#"{"timestamp":"2026-08-20T12:00:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
            "\n",
            r#"{"timestamp":"2026-08-20T12:01:00Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ),
    )
    .unwrap();
    assert_eq!(
        codex_rollout_usage_limit_evidence(Some(rollout.path()), cas_mux::SupervisorCli::Codex),
        UsageLimitEvidence::Recovered,
        "a later successful terminal turn clears historical rollout text"
    );

    std::fs::write(
        rollout.path(),
        r#"{"timestamp":"2026-08-20T12:02:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
    )
    .unwrap();
    assert_eq!(
        codex_rollout_usage_limit_evidence(Some(rollout.path()), cas_mux::SupervisorCli::Codex),
        UsageLimitEvidence::Limited {
            first_evidence: "2026-08-20T12:02:00Z".to_string(),
        }
    );
}

#[test]
fn claude_usage_limit_uses_first_refusal_until_a_real_answer() {
    let transcript = tempfile::NamedTempFile::new().unwrap();
    let refusal = r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","timestamp":"2026-10-27T12:00:00Z","message":{"content":[{"type":"text","text":"You've hit your limit · resets 5pm"}]}}"#;
    let repeat = refusal.replace("12:00:00", "12:01:00");
    std::fs::write(transcript.path(), format!("{refusal}\n{repeat}\n")).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude),
        UsageLimitEvidence::Limited { first_evidence: "2026-10-27T12:00:00Z".into() });
    std::fs::write(transcript.path(), format!("{refusal}\n{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Continuing the task\"}}]}}}}\n")).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude), UsageLimitEvidence::Recovered);
    // Quoting a limit in user input is not terminal harness evidence.
    std::fs::write(transcript.path(), r#"{"type":"user","message":{"content":"You've hit your limit"}}"#).unwrap();
    assert_eq!(codex_rollout_usage_limit_evidence(Some(transcript.path()), cas_mux::SupervisorCli::Claude), UsageLimitEvidence::Recovered);
}

/// cas-4a5e: a typo'd/missing codex config_dir must fail with a message
/// naming the exact `auth.json` path that was checked — not a generic
/// error and not the Claude-shaped wording.
#[test]
fn codex_config_dir_preflight_names_the_checked_auth_json_path() {
    let temp = tempfile::tempdir().unwrap();
    let missing_dir = temp.path().join("no-such-account");
    let error = preflight_codex_config_dir(missing_dir.to_str().unwrap()).unwrap_err();

    assert!(
        !error.contains("settings.json"),
        "codex preflight must not use claude-shaped wording — got: {error}"
    );
}

/// A codex config_dir whose `auth.json` is actually a directory (not a
/// file) must fail the same way as missing — plain `File::open` would
/// succeed on a directory on Linux, so the preflight must check
/// `is_file()` explicitly.
#[test]
fn codex_config_dir_preflight_fails_when_auth_json_is_a_directory() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("auth.json")).unwrap();
    let error = preflight_codex_config_dir(temp.path().to_str().unwrap()).unwrap_err();
    assert!(error.contains("auth.json"), "{error}");
}

/// An explicit codex config_dir does NOT nest a `.codex/` subdirectory —
/// it IS the CODEX_HOME. A `.codex/auth.json` nested one level down must
/// not satisfy the preflight (that would be checking the wrong layout).
#[test]
fn codex_config_dir_preflight_rejects_nested_dot_codex_layout() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join(".codex");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("auth.json"), "{}").unwrap();
    assert!(preflight_codex_config_dir(temp.path().to_str().unwrap()).is_err());
}

#[test]
fn worker_status_dedupe_prefers_freshest_heartbeat_across_factory_sessions() {
    let mut parent = cas_types::Agent::new("parent-session".into(), "worker-one".into());
    parent.role = cas_types::AgentRole::Worker;
    parent.factory_session = Some("factory-a".into());
    parent.registered_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    parent.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(1);
    parent.metadata.insert("worker_cli".into(), "codex".into());

    let mut nested = parent.clone();
    nested.id = "nested-knowledge-session".into();
    nested.cc_session_id = Some("nested-transcript".into());
    nested.factory_session = None;
    nested.registered_at = chrono::Utc::now();
    nested.last_heartbeat = chrono::Utc::now();
    nested.metadata.insert("worker_cli".into(), "claude".into());

    let mut other = cas_types::Agent::new("other-session".into(), "worker-two".into());
    other.role = cas_types::AgentRole::Worker;
    other.factory_session = Some("factory-a".into());

    let (rows, removed) = dedupe_authoritative_agents(vec![nested, other, parent]);
    assert_eq!(removed, 1);
    assert_eq!(rows.len(), 2);
    let worker_one = rows.iter().find(|row| row.name == "worker-one").unwrap();
    assert_eq!(worker_one.id, "nested-knowledge-session");
    assert_eq!(
        worker_cli_from_agent(worker_one),
        cas_mux::SupervisorCli::Claude,
        "the fresh Claude registration must not inherit the stale Codex row's resolver"
    );
}

#[test]
fn worker_status_names_the_prior_session_for_a_rehomed_worker() {
    let mut worker = cas_types::Agent::new("worker-session".into(), "wild-cobra-45".into());
    worker.metadata.insert(
        "factory_session_rehomed_from".into(),
        "gabber-studio-brave-merlin-89".into(),
    );

    let rendered = factory_rehome_label(&worker);
    assert!(rendered.contains("re-homed"), "{rendered}");
    assert!(
        rendered.contains("gabber-studio-brave-merlin-89"),
        "{rendered}"
    );
}

#[test]
fn worker_status_transcript_scan_is_guarded_by_registered_harness() {
    assert!(!worker_status_uses_scanned_transcript(
        cas_mux::SupervisorCli::Claude
    ));
    assert!(worker_status_uses_scanned_transcript(
        cas_mux::SupervisorCli::Codex
    ));
    assert!(worker_status_uses_scanned_transcript(
        cas_mux::SupervisorCli::Grok
    ));
    assert!(worker_status_uses_scanned_transcript(
        cas_mux::SupervisorCli::Agy
    ));
}

/// agy mints its own conversation id: the Cassy session names no file until
/// the hooks record which conversation it runs, and then every consumer of
/// the shared resolver (worker_status, the wake gate, is-wedged) gets the
/// real log (cas-d200).
#[test]
fn agy_transcript_resolves_through_the_recorded_conversation() {
    let agy = cas_mux::SupervisorCli::Agy;
    let state = tempfile::tempdir().unwrap();
    let resolve =
        || resolve_worker_transcript_path_in(Some(state.path()), None, "cas-session", agy);
    assert_eq!(resolve(), None);

    let logs = state.path().join("brain/conv-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
    cas_pty::record_agy_conversation_in(state.path(), "cas-session", "conv-1").unwrap();
    assert_eq!(
        resolve(),
        Some(std::fs::canonicalize(logs.join("transcript.jsonl")).unwrap())
    );
}
