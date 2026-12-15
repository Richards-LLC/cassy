use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn worker_git_push_hook_bypass_is_flagged_but_supervisor_is_unaffected() {
    let repo = make_git_repo();
    let repo_path = repo.path().to_string_lossy().to_string();
    let switched = crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/guard-test"])
        .current_dir(repo.path())
        .output()
        .expect("create a worker branch");
    assert!(switched.status.success());
    #[cfg(unix)]
    let _probe_remote = attach_failing_pre_push_probe(repo.path());

    let variants = [
        "git push --no-verify origin factory/guard-test".to_string(),
        "git push --no-verif origin factory/guard-test".to_string(),
        "git push -n origin factory/guard-test".to_string(),
        "git push --dry-run origin factory/guard-test".to_string(),
        "git -c core.hooksPath=/tmp/empty-hooks push origin factory/guard-test".to_string(),
        format!(
            "git -C '{repo_path}' -c core.hooksPath=/tmp/empty-hooks push origin factory/guard-test"
        ),
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/tmp/empty-hooks git push origin factory/guard-test".to_string(),
        "GIT_CONFIG_PARAMETERS=\"'core.hooksPath'='/tmp/empty-hooks'\" git push origin factory/guard-test".to_string(),
        "env GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/tmp/empty-hooks git push origin factory/guard-test".to_string(),
        "git -c alias.p='push --no-verify' p origin factory/guard-test".to_string(),
        "bash -c 'git push --no-verify origin factory/guard-test'".to_string(),
        "eval 'git push --no-verify origin factory/guard-test'".to_string(),
        "env -S 'git push --no-verify origin factory/guard-test'".to_string(),
        "export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/tmp/empty-hooks; git push origin factory/guard-test".to_string(),
        "export GIT_CONFIG_PARAMETERS=\"'core.hooksPath'='/tmp/empty-hooks'\" && git push origin factory/guard-test".to_string(),
        "git config core.hooksPath /tmp/empty-hooks && git push origin factory/guard-test".to_string(),
        "git config --worktree core.hooksPath /tmp/empty-hooks".to_string(),
        "git config unset core.hooksPath".to_string(),
        "GIT_CONFIG_PARAMETERS=\"'core.hooksPath'='/tmp/empty-hooks'\" bash -c 'git push origin factory/guard-test'".to_string(),
        "GIT_CONFIG_COUNT=1; GIT_CONFIG_KEY_0=core.hooksPath; GIT_CONFIG_VALUE_0=/tmp/empty-hooks; export GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0; git push origin factory/guard-test".to_string(),
        "declare -x GIT_CONFIG_PARAMETERS=\"'core.hooksPath'='/tmp/empty-hooks'\"; git push origin factory/guard-test".to_string(),
        "set -a; GIT_CONFIG_PARAMETERS=\"'core.hooksPath'='/tmp/empty-hooks'\"; git push origin factory/guard-test".to_string(),
        "set -ae; GIT_CONFIG_KEY_0=core.hooksPath; git push origin factory/guard-test".to_string(),
        "set -euax; GIT_CONFIG_KEY_0=core.hooksPath; git push origin factory/guard-test".to_string(),
        "set -o allexport; GIT_CONFIG_KEY_0=core.hooksPath; git push origin factory/guard-test".to_string(),
        "declare -gx GIT_CONFIG_KEY_0=core.hooksPath; git push origin factory/guard-test".to_string(),
        "declare -g -x GIT_CONFIG_KEY_0=core.hooksPath; git push origin factory/guard-test".to_string(),
        "git config --remove-section core".to_string(),
        "git config --worktree --remove-section core".to_string(),
        "git config remove-section core".to_string(),
        "git config rename-section core oldcore".to_string(),
    ];

    let mut mismatches = Vec::new();
    for role in ["worker", "reviewer"] {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some(role)),
            ("CAS_FACTORY_MODE", Some("1")),
            ("CAS_CLONE_PATH", Some(repo_path.as_str())),
            ("CAS_AGENT_NAME", Some("guard-test")),
        ]);
        for command in &variants {
            let mut input = hook_git_write_input(&repo_path, command);
            input.agent_role = Some(role.to_string());
            let output = handle_pre_tool_use(&input, None).expect("pre-tool hook");
            if crate::test_support::pretool_blocked(&output)
                || !crate::test_support::pretool_warned(&output).contains(&"H-15")
            {
                mismatches.push(format!("{role}: expected a warning, not a block: {command}: {output:?}"));
            }
        }
    }

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(repo_path.as_str())),
        ("CAS_AGENT_NAME", Some("factory-supervisor")),
    ]);
    let mut input = hook_git_write_input(&repo_path, "git push --no-verify origin factory/guard-test");
    input.agent_role = Some("supervisor".to_string());
    let output = handle_pre_tool_use(&input, None).expect("supervisor pre-tool hook");
    let value = serde_json::to_value(output).expect("serialize hook result");
    assert_ne!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "supervisors retain the approved exception route: {value}"
    );
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn plain_worker_git_push_remains_allowed() {
    let repo = make_git_repo();
    let repo_path = repo.path().to_string_lossy().to_string();
    let switched = crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/guard-test"])
        .current_dir(repo.path())
        .output()
        .expect("create a worker branch");
    assert!(switched.status.success());

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(repo_path.as_str())),
        ("CAS_AGENT_NAME", Some("guard-test")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ("GIT_CONFIG_GLOBAL", Some("/tmp/worker-global-config")),
    ]);
    let mut input = hook_git_write_input(&repo_path, "git push origin factory/guard-test");
    input.agent_role = Some("worker".to_string());
    let output = handle_pre_tool_use(&input, None).expect("pre-tool hook");
    let value = serde_json::to_value(output).expect("serialize hook result");
    assert_ne!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "plain worker push remains allowed: {value}"
    );

    let mut input = hook_git_write_input(
        &repo_path,
        "GIT_CONFIG_KEY_0=core.hooksPath git status; git push origin factory/guard-test",
    );
    input.agent_role = Some("worker".to_string());
    let output = handle_pre_tool_use(&input, None).expect("prefixed read then push");
    let value = serde_json::to_value(output).expect("serialize hook result");
    assert_ne!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "one-command environment prefix must not persist: {value}"
    );
}

#[test]
fn pre_tool_allows_git_dir_and_work_tree_commit_in_linked_factory_worktree() {
    let repo = make_git_repo();
    let linked = tempfile::tempdir().expect("linked worktree path");
    add_linked_worktree(repo.path(), linked.path(), "factory/explicit-target");
    let repo_path = repo.path().to_string_lossy().to_string();
    let linked_path = linked.path().to_string_lossy().to_string();
    let git_dir = crate::bounded_process::Command::new("git")
        .args(["-C", &linked_path, "rev-parse", "--git-dir"])
        .output()
        .expect("resolve linked worktree git dir");
    assert!(git_dir.status.success());
    let git_dir = String::from_utf8_lossy(&git_dir.stdout).trim().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("explicit-target")),
    ]);

    let input = hook_git_write_input(
        &repo_path,
        &format!("git --git-dir '{git_dir}' --work-tree '{linked_path}' commit -m work"),
    );
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_ne!(
        decision,
        Some("deny"),
        "explicit linked worktree target must be honored: {val}"
    );
}

#[test]
fn pre_tool_allows_commit_when_hook_cwd_is_linked_factory_worktree() {
    let repo = make_git_repo();
    let scratch = tempfile::tempdir().expect("linked worktree parent");
    let linked = scratch.path().join("work tree");
    std::fs::create_dir(&linked).unwrap();
    add_linked_worktree(repo.path(), &linked, "factory/cwd-worker");
    let linked_path = linked.to_string_lossy().to_string();
    let backend = linked.join("apps/backend");
    std::fs::create_dir_all(&backend).unwrap();
    let backend_path = backend.to_string_lossy().to_string();
    let reflog = || crate::bounded_process::Command::new("git")
        .args(["reflog", "show", "--format=%H"]).current_dir(&linked)
        .output().unwrap().stdout;
    let original = reflog();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("cwd-worker")),
        ("TASK_WORKTREE_UNSET", None),
    ]);

    // cas-84ea: the guard inspects the directory of the actual commit,
    // including relative traversal and a prior literal variable binding.
    for (cwd, command, denied, unresolved) in [
        (&linked_path, "git commit -m work".to_string(), false, false),
        (&backend_path, "cd ../..; git commit -m work".into(), false, false),
        (&linked_path, "cd apps/backend; cd ../..; git commit -m work".into(), false, false),
        (&backend_path, format!("W='{linked_path}'; cd \"$W\"; git commit -m work"), false, false),
        (&backend_path, format!("W='{linked_path}'; cd \"${{W}}\"; git commit -m work"), false, false),
        (&linked_path, format!("W='{}'; cd \"$W\"; git commit -m work", repo.path().display()), true, false),
        (&linked_path, "cd \"$TASK_WORKTREE_UNSET\"; git commit -m work".into(), true, true),
        (&linked_path, format!("cd '{linked_path}/missing'; git commit -m work"), true, true),
        (&linked_path, format!("printf '%s' 'W={linked_path}'; cd \"$W\"; git commit -m work"), true, true),
        (&linked_path, format!("if false; then W='{linked_path}'; fi; cd \"$W\"; git commit -m work"), true, true),
        (&linked_path, format!("W='{linked_path}'; cd '$W'; git commit -m work"), true, true),
        (&linked_path, "W=''; cd $W; git commit -m work".into(), true, true),
        (&linked_path, format!("W='{linked_path}'; printf -v W '%s' '{}'; cd \"$W\"; git commit -m work", repo.path().display()), true, true),
    ] {
        let input = hook_git_write_input(cwd, &command);
        let out = handle_pre_tool_use(&input, None).expect("handler ok");
        let val = serde_json::to_value(&out).unwrap();
        assert_eq!(val["hookSpecificOutput"]["permissionDecision"] == "deny", denied,
            "cwd={cwd}, command={command}: {val}");
        if unresolved {
            assert!(val["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .unwrap_or_default().contains("WORKER_GIT_TARGET_UNRESOLVED"), "{val}");
        }
    }
    assert_eq!(reflog(), original);
}

#[test]
fn pre_tool_still_denies_shared_checkout_commit_on_staging() {
    let repo = make_git_repo();
    let output = crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "staging"])
        .current_dir(repo.path())
        .output()
        .expect("switch to staging");
    assert!(output.status.success());
    let repo_path = repo.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("shared-worker")),
    ]);

    let input = hook_git_write_input(&repo_path, "git commit -m work");
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_eq!(
        decision,
        Some("deny"),
        "shared protected checkout must remain denied: {val}"
    );
}

#[test]
fn pre_tool_denies_git_commit_on_protected_branch() {
    let tmp = make_git_repo(); // on main
    let p = tmp.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(&p)),
    ]);

    let mut mismatches = Vec::new();
    for command in [
        "git commit -m 'oops'",
        r"find . -exec git commit -m x \;",
        r"find . -execdir git commit -m x \;",
        "command git commit -m x",
        "sudo git commit -m x",
        "exec git commit",
        "builtin git -C . commit -m x",
        "xargs -I{} git commit",
    ] {
        let input = hook_git_write_input(&p, command);
        let out = handle_pre_tool_use(&input, None).expect("handler ok");
        let val = serde_json::to_value(&out).unwrap();
        if val["hookSpecificOutput"]["permissionDecision"] != "deny" {
            mismatches.push(format!("{command}: expected deny: {val}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn pre_tool_allows_git_commit_on_epic_branch() {
    // cas-7e7b: epic/* branches are now allowed (denylist semantics).
    // Previously these were denied; the over-broad allowlist caused worker
    // stalls in gabber-studio (true-wolf-20, 2026-06-26).
    let tmp = make_git_repo();
    let p = tmp.path();

    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "epic/big-feature"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("isolated-worker")),
    ]);

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.tool_name = Some("Bash".to_string());
    input.cwd = ps.clone();
    input.tool_input =
        Some(serde_json::json!({"command": "git commit -m 'work on epic branch'"}));

    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_ne!(
        decision,
        Some("deny"),
        "epic/* branch must be allowed now, got: {val}"
    );
}

#[test]
fn pre_tool_allows_git_commit_on_feature_branch() {
    // cas-7e7b: feature/* branches are allowed (denylist semantics).
    let tmp = make_git_repo();
    let p = tmp.path();

    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "feature/my-widget"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("isolated-worker")),
    ]);

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.tool_name = Some("Bash".to_string());
    input.cwd = ps.clone();
    input.tool_input = Some(serde_json::json!({"command": "git commit -m 'add widget'"}));

    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_ne!(
        decision,
        Some("deny"),
        "feature/* branch must be allowed, got: {val}"
    );
}

#[test]
fn pre_tool_allows_git_commit_on_worker_branch() {
    let tmp = make_git_repo();
    let p = tmp.path();

    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "factory/guards"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    // cas-30c6: factory/guards is this worker's own branch — name it so the
    // canonical binding check has an identity to compare against instead of
    // whatever CAS_AGENT_NAME the test process inherited.
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("guards")),
    ]);

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.tool_name = Some("Bash".to_string());
    input.cwd = ps.clone();
    input.tool_input = Some(serde_json::json!({"command": "git commit -m 'wip'"}));

    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    // On a factory branch with correct cwd, guard must not deny
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_ne!(decision, Some("deny"), "expected allow/empty, got: {val}");
}

#[test]
fn pre_tool_passes_through_for_non_worker() {
    // No CAS_AGENT_ROLE set → guard must not fire
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_FACTORY_MODE", None),
        ("CAS_CLONE_PATH", Some("/tmp/some-worktree")),
    ]);

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.tool_name = Some("Bash".to_string());
    input.cwd = "/tmp/other".to_string();
    input.tool_input = Some(serde_json::json!({"command": "git commit -m 'foo'"}));

    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let val = serde_json::to_value(&out).unwrap();
    let decision = val
        .get("hookSpecificOutput")
        .and_then(|h| h.get("permissionDecision"))
        .and_then(|v| v.as_str());
    assert_ne!(decision, Some("deny"), "non-worker must not be denied");
}

/// cas-beaf incident (cas-06f53): the daemon's bound verifier claimed the
/// dispatch, then the factory supervisor spawned a second task-verifier.
/// That spawn is refused while the bound verifier runs, and allowed again
/// once it has finished.
#[test]
fn factory_verifier_spawn_waits_for_the_running_bound_verifier_cas_beaf() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agents = open_agent_store(&cas_root).expect("agent store");
    let owner = Agent::new_with_role("factory-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    agents.register(&owner).expect("register supervisor");
    open_task_store(&cas_root)
        .expect("task store")
        .add(&Task::new("cas-beaf-two".into(), "Two verifiers".into()))
        .expect("task");
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_root, "cas-beaf-two", &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    )
    .expect("dispatch");
    let bound = Agent::new_sub_agent(format!("task-verifier-{}", dispatch.id), "task-verifier".into(), owner.id.clone());
    cas_store::issue_server_verifier_handoff(&cas_root, "cas-beaf-two", &dispatch.id, &owner.id, "daemon")
        .expect("handoff");
    cas_store::bind_server_verifier_handoff_and_register_child(&cas_root, &owner.id, &bound)
        .expect("bound verifier claims the dispatch");

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.session_id = owner.id.clone();
    input.agent_role = Some("supervisor".into());
    input.cwd = tmp.path().to_string_lossy().to_string();
    input.tool_name = Some("Agent".to_string());
    input.tool_use_id = Some("tool-use-second-verifier".to_string());
    input.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier", "prompt": "Verify task cas-beaf-two"
    }));
    let decision = |input: &crate::hooks::handlers::HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).expect("pretool"))
            .expect("serialize")["hookSpecificOutput"]
            .clone()
    };
    let refused = decision(&input);
    assert_ne!(refused["permissionDecision"], "deny", "{refused}");
    assert!(refused["additionalContext"].as_str().is_some_and(|context| crate::gates::codes_in(context).contains(&"H-34")), "{refused}");

    agents.graceful_shutdown(&bound.id).expect("bound verifier finished");
    assert_ne!(decision(&input)["permissionDecision"], "deny");
}

#[test]
fn task_verifier_spawn_uses_secret_free_server_handoff() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None),
        ("CAS_SESSION_ID", None),
        ("CAS_AGENT_ROLE", None),
    ]);
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agent_store = open_agent_store(&cas_root).expect("agent store");
    let task_store = open_task_store(&cas_root).expect("task store");
    let parent_id = "registered-parent";
    agent_store
        .register(&Agent::new(
            parent_id.to_string(),
            "standard-parent".to_string(),
        ))
        .expect("register parent");
    task_store
        .add(&Task::new(
            "cas-hook-capability".to_string(),
            "Hook authority".to_string(),
        ))
        .expect("task");

    let mut input = crate::hooks::handlers::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.session_id = parent_id.to_string();
    input.cwd = tmp.path().to_string_lossy().to_string();
    input.tool_name = Some("Agent".to_string());
    input.tool_use_id = Some("tool-use-verifier-6939".to_string());
    input.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier",
        "prompt": "Review Cassy task cas-hook-capability"
    }));

    let flagged = handle_pre_tool_use(&input, Some(&cas_root)).expect("pretool warning");
    assert!(
        !crate::test_support::pretool_blocked(&flagged)
            && crate::test_support::pretool_warned(&flagged).contains(&"H-35"),
        "a spawn without an active dispatch is flagged, not blocked"
    );

    cas_store::create_verification_dispatch_bound(
        &cas_root,
        "cas-hook-capability",
        parent_id,
        parent_id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .expect("create proof-cycle dispatch");

    let mut missing_tool_use = input.clone();
    missing_tool_use.tool_use_id = None;
    let missing_output =
        handle_pre_tool_use(&missing_tool_use, Some(&cas_root)).expect("missing correlation");
    assert!(
        !crate::test_support::pretool_blocked(&missing_output)
            && crate::test_support::pretool_warned(&missing_output).contains(&"H-35"),
        "a missing PreToolUse tool_use_id is flagged, not blocked"
    );

    let sentinel = b"CAS_SENTINEL_RAW_VERIFIER_CREDENTIAL_6939";
    let output = with_test_verifier_handoff_secret(sentinel, || {
        handle_pre_tool_use(&input, Some(&cas_root)).expect("pretool")
    });
    let value = serde_json::to_value(output).expect("serialize output");
    assert_eq!(
        value,
        serde_json::json!({}),
        "successful verifier spawn must not emit updatedInput or context"
    );
    let original_input = serde_json::to_string(&input.tool_input).expect("serialize input");
    let sentinel_text = std::str::from_utf8(sentinel).expect("utf8 sentinel");
    assert!(!original_input.contains(sentinel_text));
    assert!(!value.to_string().contains(sentinel_text));

    let mut concurrent = input.clone();
    concurrent.tool_use_id = Some("tool-use-concurrent-6939".to_string());
    let concurrent_output =
        handle_pre_tool_use(&concurrent, Some(&cas_root)).expect("concurrent spawn warning");
    let concurrent_json =
        serde_json::to_value(&concurrent_output).expect("serialize concurrent warning");
    assert!(
        !crate::test_support::pretool_blocked(&concurrent_output)
            && crate::test_support::pretool_warned(&concurrent_output).contains(&"H-35"),
        "the concurrent spawn is flagged as already pending: {concurrent_json}"
    );
    assert!(!concurrent_json.to_string().contains(sentinel_text));

    let conn = rusqlite::Connection::open(cas_root.join("cas.db")).expect("db");
    let (persisted_hash, tool_use_id_hash): (String, String) = conn
        .query_row(
            "SELECT c.token_hash, h.tool_use_id_hash
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 WHERE c.task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("capability row");
    assert!(!persisted_hash.contains(sentinel_text));
    assert!(!tool_use_id_hash.contains(sentinel_text));

    let wrong_type: crate::hooks::handlers::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "wrong-type-child",
            "agent_type": "Explore",
            "cwd": cas_root.clone(),
        }))
        .expect("wrong-type payload");
    crate::hooks::handlers::handle_subagent_start(&wrong_type, Some(&cas_root))
        .expect("wrong type ignored");
    assert!(
        agent_store.get("wrong-type-child").is_err(),
        "non-verifier child must never claim the sealed handoff"
    );

    let missing_child: crate::hooks::handlers::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_type": "task-verifier",
            "cwd": cas_root.clone(),
        }))
        .expect("missing-child payload");
    let missing_child_output =
        crate::hooks::handlers::handle_subagent_start(&missing_child, Some(&cas_root))
            .expect("missing child denial");
    assert!(
        serde_json::to_value(missing_child_output)
            .expect("serialize missing child denial")
            .get("systemMessage")
            .is_some(),
        "missing official child agent_id must fail closed"
    );

    let other_parent_id = "unrelated-registered-parent";
    agent_store
        .register(&Agent::new(
            other_parent_id.to_string(),
            "unrelated-parent".to_string(),
        ))
        .expect("register unrelated parent");
    task_store
        .add(&Task::new(
            "cas-hook-unrelated".to_string(),
            "Unrelated hook authority".to_string(),
        ))
        .expect("unrelated task");
    cas_store::create_verification_dispatch_bound(
        &cas_root,
        "cas-hook-unrelated",
        other_parent_id,
        other_parent_id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .expect("create unrelated dispatch");
    let mut other_pre_tool = input.clone();
    other_pre_tool.session_id = other_parent_id.to_string();
    other_pre_tool.tool_use_id = Some("tool-use-unrelated-6939".to_string());
    other_pre_tool.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier",
        "prompt": "Review Cassy task cas-hook-unrelated"
    }));
    assert_eq!(
        serde_json::to_value(
            handle_pre_tool_use(&other_pre_tool, Some(&cas_root))
                .expect("issue unrelated handoff")
        )
        .expect("serialize unrelated issuance"),
        serde_json::json!({})
    );
    let other_child_start: crate::hooks::handlers::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": other_parent_id,
            "agent_id": "unrelated-verifier-child",
            "agent_type": "task-verifier",
            "cwd": cas_root,
        }))
        .expect("unrelated production-shaped child payload");
    assert_eq!(
        serde_json::to_value(
            crate::hooks::handlers::handle_subagent_start(&other_child_start, Some(&cas_root))
                .expect("bind unrelated child")
        )
        .expect("serialize unrelated child output"),
        serde_json::json!({})
    );
    let unrelated_before: (String, String, String, String) = conn
        .query_row(
            "SELECT c.id, h.state, d.id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1 AND c.verifier_agent_id = ?2
                       AND d.verifier_agent_id = ?2",
            rusqlite::params!["cas-hook-unrelated", "unrelated-verifier-child"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("snapshot unrelated bound authority");
    assert_eq!(unrelated_before.1, "bound");
    assert_eq!(unrelated_before.3, "claimed");

    conn.execute_batch(
        "CREATE TRIGGER fail_verifier_child_registration
             BEFORE INSERT ON agents
             WHEN NEW.id = 'failed-verifier-child'
             BEGIN
                 SELECT RAISE(FAIL, 'injected verifier child registry failure');
             END;",
    )
    .expect("install registry failure injection");
    let failed_child_start: crate::hooks::handlers::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "failed-verifier-child",
            "agent_type": "task-verifier",
            "cwd": cas_root,
        }))
        .expect("failed production-shaped child payload");
    let failed_child_output =
        crate::hooks::handlers::handle_subagent_start(&failed_child_start, Some(&cas_root))
            .expect("failure-atomic child denial");
    let failed_child_json =
        serde_json::to_value(failed_child_output).expect("serialize child denial");
    assert!(
        failed_child_json.get("systemMessage").is_some(),
        "registry failure must fail closed: {failed_child_json}"
    );
    assert!(!failed_child_json.to_string().contains(sentinel_text));
    assert!(
        agent_store.get("failed-verifier-child").is_err(),
        "failed registry write must not leave a child row"
    );
    let failed_flow_state: (
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT c.verifier_agent_id, h.verifier_agent_id, h.state,
                        d.verifier_agent_id, d.capability_id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .expect("failure-atomic authority state");
    assert_eq!(
        failed_flow_state,
        (
            None,
            None,
            "pending".to_string(),
            None,
            None,
            "pending".to_string()
        ),
        "registry failure must roll back capability, handoff, and dispatch together"
    );
    let unrelated_after: (String, String, String, String) = conn
        .query_row(
            "SELECT c.id, h.state, d.id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1 AND c.verifier_agent_id = ?2
                       AND d.verifier_agent_id = ?2",
            rusqlite::params!["cas-hook-unrelated", "unrelated-verifier-child"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("reload unrelated authority");
    assert_eq!(
        unrelated_after, unrelated_before,
        "rollback for one exact flow must not mutate another bound flow"
    );
    conn.execute_batch("DROP TRIGGER fail_verifier_child_registration")
        .expect("remove registry failure injection");

    let child_start: crate::hooks::handlers::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "registered-verifier-child",
            "agent_type": "task-verifier",
            "agent_transcript_path": "/portable/child.jsonl",
            "cwd": cas_root,
            "permission_mode": "default"
        }))
        .expect("deserialize official production-shaped SubagentStart payload");
    let child_output =
        crate::hooks::handlers::handle_subagent_start(&child_start, Some(&cas_root))
            .expect("bind child");
    assert_eq!(
        serde_json::to_value(child_output).expect("serialize child output"),
        serde_json::json!({}),
        "successful bind must not inject model-visible context"
    );

    let child = agent_store
        .get("registered-verifier-child")
        .expect("registered child");
    assert_eq!(child.agent_type, crate::types::AgentType::SubAgent);
    assert_eq!(child.role, AgentRole::Standard);
    assert_eq!(child.parent_id.as_deref(), Some(parent_id));
    let bound_to: String = conn
        .query_row(
            "SELECT verifier_agent_id FROM verification_capabilities WHERE task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| row.get(0),
        )
        .expect("bound capability");
    assert_eq!(bound_to, child.id);
    let replay_output =
        crate::hooks::handlers::handle_subagent_start(&child_start, Some(&cas_root))
            .expect("replayed child start denial");
    assert!(
        serde_json::to_value(replay_output)
            .expect("serialize replay denial")
            .get("systemMessage")
            .is_some(),
        "an already-bound handoff must remain one-time"
    );

    let parent_transcript = tmp.path().join("parent.jsonl");
    let child_transcript = tmp.path().join("child.jsonl");
    std::fs::write(&parent_transcript, format!("{original_input}\n{value}\n"))
        .expect("parent transcript fixture");
    std::fs::write(
        &child_transcript,
        serde_json::to_string(&child).expect("child session payload"),
    )
    .expect("child transcript fixture");
    let mut pending = vec![tmp.path().to_path_buf()];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(&path)
                    .expect("scan observable surfaces")
                    .filter_map(|entry| entry.ok().map(|entry| entry.path())),
            );
        } else if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes
                    .windows(sentinel.len())
                    .any(|window| window == sentinel),
                "raw sentinel leaked into observable/persisted surface {}",
                path.display()
            );
        }
    }
}

#[test]
fn verifier_spawn_terminal_cleanup_is_exact_and_unbound_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None),
        ("CAS_SESSION_ID", None),
        ("CAS_AGENT_ROLE", None),
    ]);
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agent_store = open_agent_store(&cas_root).expect("agent store");
    let task_store = open_task_store(&cas_root).expect("task store");
    let parent_id = "cleanup-parent";
    agent_store
        .register(&Agent::new(
            parent_id.to_string(),
            "cleanup-parent".to_string(),
        ))
        .expect("register parent");
    task_store
        .add(&Task::new(
            "cas-hook-cleanup".to_string(),
            "Hook cleanup".to_string(),
        ))
        .expect("task");
    cas_store::create_verification_dispatch(
        &cas_root,
        "cas-hook-cleanup",
        parent_id,
        parent_id,
        chrono::Utc::now() + chrono::Duration::minutes(10),
    )
    .expect("dispatch");

    let mut input = crate::hooks::handlers::HookInput {
        session_id: parent_id.to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        hook_event_name: "PreToolUse".to_string(),
        tool_name: Some("Agent".to_string()),
        tool_input: Some(serde_json::json!({
            "subagent_type": "task-verifier",
            "prompt": "Review cas-hook-cleanup",
        })),
        tool_use_id: Some("tool-use-cleanup".to_string()),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(
            handle_pre_tool_use(&input, Some(&cas_root)).expect("issue handoff")
        )
        .expect("serialize"),
        serde_json::json!({})
    );

    let mut wrong = input.clone();
    wrong.hook_event_name = "PermissionDenied".to_string();
    wrong.tool_use_id = Some("tool-use-wrong".to_string());
    crate::hooks::handlers::handle_verifier_spawn_cleanup(&wrong, Some(&cas_root))
        .expect("wrong cleanup no-op");
    let conn = rusqlite::Connection::open(cas_root.join("cas.db")).expect("db");
    let pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM verification_handoffs WHERE state = 'pending'",
            [],
            |row| row.get(0),
        )
        .expect("pending count");
    assert_eq!(pending, 1, "wrong tool_use_id must not remove the handoff");
    drop(conn);
    input.hook_event_name = "PostToolUseFailure".to_string();
    crate::hooks::handlers::handle_verifier_spawn_cleanup(&input, Some(&cas_root))
        .expect("exact failure cleanup");
    assert!(
        cas_store::bind_server_verifier_handoff(&cas_root, parent_id, "child-after-failure")
            .is_err(),
        "exact failed-spawn cleanup must remove the still-unbound handoff"
    );
}
