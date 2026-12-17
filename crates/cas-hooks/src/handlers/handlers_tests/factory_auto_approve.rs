//! Tests for factory-agent filesystem-tool auto-approve in PreToolUse.
//!
//! Root cause: Claude Code 2.1.116 team-mode escalates any "ask" permission
//! decision to the team leader via `Mq4()`, gated on a broken self-check
//! (`UG9()`) that compares the agent's `hP()` to the literal string
//! `"team-lead"`. Cassy agents have `agentId = "<name>@<team>"`, so the check
//! always fails, every Write/Edit/Bash escalates, and the supervisor ends
//! up asking itself for approval — self-deadlock.
//!
//! Fix: PreToolUse runs before the classifier. Returning
//! `{permissionDecision:"allow"}` short-circuits the whole decision flow so
//! `Mq4()` never fires. Scope is deliberately narrow — the same filesystem
//! tool list Cassy ships in the supervisor/worker `--settings` files.
//!
//! On main, the gate reads role from `CAS_AGENT_ROLE` env (the
//! `HookInput.agent_role` field landed later on the worktree-leak epic).
//! All tests that exercise the gate mutate process env and therefore
//! serialize on a local mutex, matching the pattern in
//! `agent_worktree_block`'s env-fallback test.

use crate::handlers::handle_pre_tool_use;
use crate::handlers::handlers_events::is_harness_session_scratchpad;
use crate::store::open_agent_store;
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole};
use cas_core::hooks::types::HookInput;

fn input_for(tool: &str, file_path: Option<&str>) -> HookInput {
    let tool_input = match file_path {
        Some(p) => serde_json::json!({"file_path": p, "content": "x"}),
        None => serde_json::json!({"command": "echo hi"}),
    };
    HookInput {
        session_id: "test-session".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(tool_input),
        ..HookInput::default()
    }
}

fn allow_reason(out: &cas_core::hooks::types::HookOutput) -> Option<String> {
    let specific = out.hook_specific_output.as_ref()?;
    let value = serde_json::to_value(specific).ok()?;
    let decision = value.get("permissionDecision")?.as_str()?;
    if decision != "allow" {
        return None;
    }
    value
        .get("permissionDecisionReason")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn deny_reason(out: &cas_core::hooks::types::HookOutput) -> Option<String> {
    let specific = out.hook_specific_output.as_ref()?;
    let value = serde_json::to_value(specific).ok()?;
    if value.get("permissionDecision")?.as_str()? != "deny" {
        return None;
    }
    value
        .get("permissionDecisionReason")
        .and_then(|reason| reason.as_str())
        .map(str::to_string)
}

// ============================================================================
// Positive: factory agents get auto-approve for filesystem tool families.
// ============================================================================

#[test]
fn supervisor_write_is_auto_approved() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("supervisor"));
    let input = input_for("Write", Some("/test/foo.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    let reason = allow_reason(&out).expect("expected allow");
}

#[test]
fn worker_write_is_auto_approved() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("Write", Some("/test/foo.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "worker Write must auto-approve"
    );
}

#[test]
fn worker_edit_is_auto_approved() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("Edit", Some("/test/foo.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "worker Edit must auto-approve"
    );
}

#[test]
fn supervisor_read_is_auto_approved() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("supervisor"));
    let input = input_for("Read", Some("/tmp/foo.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(allow_reason(&out).is_some());
}

#[test]
fn read_auto_approval_still_excludes_held_rules() {
    let mut env = TestEnvGuard::temp_home();
    env.remove("MEM_SYNC_DISABLED");
    set_role_env(&mut env, None);
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let config = crate::config::Config::load(&root).unwrap();
    let rules = crate::store::open_rule_store_local(&root).unwrap();
    let mut rule = cas_types::Rule::new("rule-held".into(), "Read fixture".into());
    rule.status = cas_types::RuleStatus::Proven;
    rule.helpful_count = config.sync.min_helpful;
    rule.auto_approve_tools = Some("Read".into());
    rules.add(&rule).unwrap();
    let receipt = crate::store::SyncingRuleStore::receipt_path(project.path(), &rule.id);
    std::fs::write(receipt, serde_json::to_vec(&("held", &config.sync.target)).unwrap()).unwrap();

    let output = handle_pre_tool_use(&input_for("Read", None), Some(&root)).unwrap();
    assert!(allow_reason(&output).is_none(), "{output:?}");
    assert_eq!(rules.get(&rule.id).unwrap().status, cas_types::RuleStatus::Stale);
}

#[test]
fn supervisor_notebook_edit_is_auto_approved() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("supervisor"));
    let input = input_for("NotebookEdit", Some("/test/n.ipynb"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(allow_reason(&out).is_some());
}

#[test]
fn factory_write_to_bare_tmp_is_denied_with_durable_remediation() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("Write", Some("/tmp/cas-4060-proof.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    let reason = deny_reason(&out).expect("bare tmp write must be denied");

    assert!(reason.contains(".cas/artifacts"), "{reason}");
}

#[test]
fn factory_write_under_worktree_is_allowed() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("Write", Some("/test/under-worktree.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "a write under the worktree must be allowed"
    );
}

#[test]
fn factory_write_under_configured_artifacts_root_is_allowed() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let artifacts_root = tmp.path().join("durable-artifacts");
    std::fs::create_dir_all(&artifacts_root).expect("artifacts root");
    std::fs::write(
        tmp.path().join("config.toml"),
        format!(
            "[factory]\nartifacts_root = {:?}\n",
            artifacts_root.display().to_string()
        ),
    )
    .expect("factory config");

    let artifact_path = crate::config::project_factory_artifacts_root(tmp.path(), &artifacts_root)
        .join("cas-4060")
        .join("proof.txt");
    let input = input_for("Write", artifact_path.to_str());
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "a write under the configured durable artifacts root must be allowed"
    );
}

#[test]
fn factory_write_under_declared_scratchpad_is_allowed() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let scratchpad = tmp.path().join("harness-scratchpad");
    env.set("CAS_SCRATCHPAD", scratchpad.as_os_str());

    let scratchpad_path = scratchpad.join("ephemeral-note.txt");
    let input = input_for("Write", scratchpad_path.to_str());
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "a write under the declared harness scratchpad must be allowed"
    );
}

#[test]
fn harness_file_memory_is_writable_for_default_and_account_configs() {
    use std::os::unix::fs::symlink;

    let mut env = TestEnvGuard::temp_home();
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project");
    let cas_root = project.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let slug = crate::factory_context_reset::claude_project_slug(&project.to_string_lossy());
    let default = env.home().join(".claude");
    let canonical = env.home().join(".cas/claude-base");
    let account = env.home().join(".claude-test@example.invalid");
    for root in [&default, &canonical] {
        std::fs::create_dir_all(root.join("projects").join(&slug).join("memory")).unwrap();
    }
    symlink(&canonical, &account).unwrap();

    for config in [Some(account.as_path()), None] {
        match config {
            Some(path) => env.set("CLAUDE_CONFIG_DIR", path),
            None => env.remove("CLAUDE_CONFIG_DIR"),
        }
        let active = config.unwrap_or(&default);
        let resolved = if config.is_some() {
            &canonical
        } else {
            &default
        };
        let inactive = if config.is_some() { &default } else { &account };
        let memory = |root: &std::path::Path, project_slug: &str| {
            root.join("projects")
                .join(project_slug)
                .join("memory/note.md")
        };
        for role in ["supervisor", "worker"] {
            set_role_env(&mut env, Some(role));
            env.set("CAS_CLONE_PATH", &project);
            for (path, active_memory) in [
                (memory(active, &slug), true),
                (memory(resolved, &slug), true),
                (memory(resolved, "other-project"), false),
                (resolved.join("settings.json"), false),
                (memory(inactive, &slug), false),
            ] {
                let input = input_for("Write", path.to_str());
                let out = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
                // cas-2d9a (supervisor decision, Nov 4): the operator asked for
                // memory writes "for all projects… like downloads", and
                // Downloads applies to every role, so a worker writes its own
                // project's memory too. Other projects, settings and the
                // inactive config stay refused for both roles.
                let expected_allow = active_memory;
                assert_eq!(
                    allow_reason(&out).is_some(),
                    expected_allow,
                    "role={role}, active={active:?}, target={path:?}: {out:?}"
                );
                if !expected_allow {
                    assert!(deny_reason(&out).is_some(), "{out:?}");
                }
            }
        }
    }
}

/// cas-2d9a: a worker may write its own project's memory under its active
/// config (see above), but not another project's memory in a config dir that
/// is not its own.
#[test]
fn worker_write_under_foreign_harness_file_memory_remains_denied() {
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("worker"));
    let path = env
        .home()
        .join(".claude-work/projects/-home-pippenz-Petrastella-cas-src/memory/task-context.md");
    let input = input_for("Write", path.to_str());
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        deny_reason(&out).is_some(),
        "worker scope must not expand into another config's project memory"
    );
}

#[test]
fn harness_session_scratchpad_accepts_macos_private_tmp_alias() {
    let path = std::path::Path::new(
        "/private/tmp/claude-501/project/f54c4e08-831c-4cb6-ae05-5bd663ec1fed/scratchpad/req.json",
    );
    assert!(is_harness_session_scratchpad(
        path,
        "f54c4e08-831c-4cb6-ae05-5bd663ec1fed"
    ));
    assert!(!is_harness_session_scratchpad(path, "another-session"));
    assert!(is_harness_session_scratchpad(
        std::path::Path::new("/private/tmp/claude-501/project/session/scratchpad"),
        "session"
    ));
    assert!(!is_harness_session_scratchpad(
        std::path::Path::new("/private/tmp/claude-501/project/session/scratchpad/../escape"),
        "session"
    ));
}

/// cas-cbb4: a Codex session has no Claude scratchpad. It gets
/// `/tmp/codex-<uid>/<session>/scratchpad`, may create it, and its refusals
/// name that root instead of Claude's pattern; another session's stays refused.
#[test]
fn codex_session_writes_its_own_scratch_and_refusals_name_it() {
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_HOOK_HARNESS", "codex");
    let tmp = tempfile::tempdir().expect("tempdir");
    let tmp_root = std::path::Path::new("/tmp").canonicalize().unwrap();
    // SAFETY: geteuid has no preconditions.
    let own = tmp_root.join(format!("codex-{}/codex-session/scratchpad", unsafe { libc::geteuid() }));
    let codex = |command: String| {
        let mut input = input_for("Bash", None);
        input.session_id = "codex-session".into();
        input.tool_input = Some(serde_json::json!({"command": command, "workdir": "/test"}));
        handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok")
    };
    let own = own.display();
    for command in [format!("mkdir -p {own}"), format!("echo x > {own}/pack.py")] {
        assert!(allow_reason(&codex(command.clone())).is_some(), "{command}");
    }
    let other = format!("{}", own).replace("codex-session", "other-session");
    for command in [format!("echo x > {other}/pack.py"), "echo x > /tmp/crisp-merlin-46-merge.log".into()] {
        let reason = deny_reason(&codex(command.clone())).expect(&command);
        assert!(reason.contains(&format!("`{own}/`")) && !reason.contains("/tmp/claude-"), "{reason}");
    }
}

/// cas-cbb4: an agy session writes its own conversation's native
/// `brain/<conversation>/scratch` (named by the hook's transcript path), and
/// its refusals name that root; another conversation's stays refused.
#[test]
fn agy_session_writes_its_own_brain_scratch_and_refusals_name_it() {
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_HOOK_HARNESS", "agy");
    let brain = env.home().join(".gemini/antigravity-cli/brain");
    std::fs::create_dir_all(brain.join("0b0740ae-conv/scratch")).unwrap();
    let own = brain.canonicalize().unwrap().join("0b0740ae-conv/scratch");
    let tmp = tempfile::tempdir().expect("tempdir");
    let agy = |path: std::path::PathBuf| {
        let mut input = input_for("Write", path.to_str());
        input.session_id = "agy-quiet-wren-12-registered".into();
        input.transcript_path = Some(
            brain.join("0b0740ae-conv/.system_generated/logs/transcript_full.jsonl").display().to_string(),
        );
        handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok")
    };
    assert!(allow_reason(&agy(own.join("notes.md"))).is_some());
    for path in [brain.join("90964bd6-conv/scratch/notes.md"), "/tmp/agy-notes.md".into()] {
        let reason = deny_reason(&agy(path.clone())).expect("refused");
        assert!(reason.contains(&format!("`{}/`", own.display())) && !reason.contains("/tmp/claude-"), "{path:?}: {reason}");
    }
    // Adversarial probe: a scratch replaced by a link elsewhere is not the root.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    std::fs::remove_dir(&own).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &own).unwrap();
    assert!(deny_reason(&agy(own.join("notes.md"))).is_some());
}

// ============================================================================
// cas_root=None path — the case the deadlock reporter was hitting.
//
// When Cassy is not initialized in the supervisor's cwd at hook-dispatch time,
// `handle_pre_tool_use(&input, None)` is invoked. Prior to cas-7f33 this
// returned `HookOutput::empty()` immediately, causing Claude Code's classifier
// to fall through to team-mode leader-escalation (UG9 bug) and self-deadlock.
// The factory auto-approve must fire even without a Cassy root.
// ============================================================================

#[test]
fn supervisor_write_is_auto_approved_without_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("supervisor"));
    let input = input_for("Write", Some("/test/foo.txt"));
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let reason = allow_reason(&out)
        .expect("supervisor Write must auto-approve even when cas_root is None (deadlock case)");
}

#[test]
fn worker_edit_is_auto_approved_without_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("Edit", Some("/test/foo.txt"));
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "worker Edit must auto-approve even when cas_root is None (deadlock case)"
    );
}

#[test]
fn worker_edit_on_primary_checkout_is_denied_with_resolved_cas_root() {
    // A temp HOME keeps the host's operator write roots from covering the fixtures.
    let mut env = TestEnvGuard::temp_home();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_SESSION_ID", "registered-worker-session");
    let cas_root = tempfile::tempdir().expect("cas root");
    let worktree = tempfile::tempdir().expect("worker worktree");
    let primary = tempfile::tempdir().expect("primary checkout");

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new(
        "registered-worker-session".to_string(),
        "registered-worker".to_string(),
    );
    agent.role = AgentRole::Worker;
    agent.metadata.insert(
        "clone_path".to_string(),
        worktree.path().to_string_lossy().into_owned(),
    );
    agent_store.register(&agent).expect("register worker");

    for tool_name in ["Edit", "MultiEdit"] {
        let input = HookInput {
            session_id: "native-hook-session".into(),
            cwd: worktree.path().to_string_lossy().into_owned(),
            hook_event_name: "PreToolUse".into(),
            tool_name: Some(tool_name.into()),
            tool_input: Some(serde_json::json!({
                "file_path": primary.path().join("cas-cli/src/lib.rs"),
                "old_string": "old",
                "new_string": "new",
            })),
            agent_role: Some("worker".into()),
            ..HookInput::default()
        };

        let out = handle_pre_tool_use(&input, Some(cas_root.path())).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| {
            panic!("primary-checkout {tool_name} must be denied");
        });

        assert!(
            reason.contains(worktree.path().to_string_lossy().as_ref()),
            "{reason}"
        );
    }
}

#[test]
fn worker_cd_primary_checkout_git_add_commit_is_denied_with_resolved_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "registered-git-worker");
    env.set("CAS_SESSION_ID", "registered-git-worker-session");
    let cas_root = tempfile::tempdir().expect("cas root");
    let worktree = tempfile::tempdir().expect("worker worktree");
    let primary = tempfile::tempdir().expect("primary checkout");
    std::fs::create_dir_all(primary.path().join("scripts")).expect("primary scripts");
    crate::bounded_process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(primary.path())
        .output()
        .expect("initialize primary checkout");
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/registered-git-worker"])
        .current_dir(primary.path())
        .output()
        .expect("switch primary checkout to feature branch");

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new(
        "registered-git-worker-session".to_string(),
        "registered-git-worker".to_string(),
    );
    agent.role = AgentRole::Worker;
    agent.metadata.insert(
        "clone_path".to_string(),
        worktree.path().to_string_lossy().into_owned(),
    );
    agent_store.register(&agent).expect("register worker");

    let command = format!(
        "cd '{}' && git add -A && git commit -m x",
        primary.path().display()
    );
    let input = HookInput {
        session_id: "native-hook-session".into(),
        cwd: worktree.path().to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        agent_role: Some("worker".into()),
        ..HookInput::default()
    };

    let out = handle_pre_tool_use(&input, Some(cas_root.path())).expect("handler ok");
    let reason = deny_reason(&out).expect("primary-checkout git write must be denied");
}

fn resolved_primary_checkout_git_fixture()
-> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let cas_root = tempfile::tempdir().expect("cas root");
    let worktree = tempfile::tempdir().expect("worker worktree");
    let primary = tempfile::tempdir().expect("primary checkout");
    std::fs::create_dir_all(primary.path().join("scripts")).expect("primary scripts");

    let output = crate::bounded_process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(primary.path())
        .output()
        .expect("initialize primary checkout");
    assert!(
        output.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/registered-git-worker"])
        .current_dir(primary.path())
        .output()
        .expect("switch primary checkout to feature branch");
    assert!(
        output.status.success(),
        "git switch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new(
        "registered-git-worker-session".to_string(),
        "registered-git-worker".to_string(),
    );
    agent.role = AgentRole::Worker;
    agent.metadata.insert(
        "clone_path".to_string(),
        worktree.path().to_string_lossy().into_owned(),
    );
    agent_store.register(&agent).expect("register worker");

    (cas_root, worktree, primary)
}

fn assert_resolved_primary_git_write_denied(
    cas_root: &std::path::Path,
    worktree: &tempfile::TempDir,
    command: String,
) {
    let input = HookInput {
        session_id: "native-hook-session".into(),
        cwd: worktree.path().to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        agent_role: Some("worker".into()),
        ..HookInput::default()
    };

    let out = handle_pre_tool_use(&input, Some(cas_root)).expect("handler ok");
    let reason = deny_reason(&out).expect("primary-checkout git write must be denied");

    assert!(
        reason.contains(worktree.path().to_string_lossy().as_ref()),
        "denial must name the assigned worktree: {reason}"
    );
}

#[test]
fn worker_cd_primary_checkout_git_reset_hard_is_denied_with_resolved_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "registered-git-worker");
    env.set("CAS_SESSION_ID", "registered-git-worker-session");
    env.set("CAS_CLONE_PATH", "");
    env.set("CAS_FACTORY_SESSION", "");
    let (cas_root, worktree, primary) = resolved_primary_checkout_git_fixture();
    let command = format!(
        "cd '{}' && git reset --hard origin/main",
        primary.path().display()
    );
    assert_resolved_primary_git_write_denied(cas_root.path(), &worktree, command);
}

#[test]
fn worker_write_outside_registered_worktree_is_denied_without_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let worktree = tempfile::tempdir().expect("worktree");
    let primary = tempfile::tempdir().expect("primary checkout");
    env.set("CAS_CLONE_PATH", worktree.path().as_os_str());
    let target = primary.path().join("scripts/draft.sh");
    let input = HookInput {
        session_id: "test-session".into(),
        cwd: worktree.path().to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Write".into()),
        tool_input: Some(serde_json::json!({
            "file_path": target,
            "content": "draft",
        })),
        ..HookInput::default()
    };

    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    let reason = deny_reason(&out).expect("writes outside the worker worktree must be denied");

    assert!(
        reason.contains(worktree.path().to_string_lossy().as_ref()),
        "{reason}"
    );
}

#[test]
fn worker_shell_writes_outside_registered_worktree_are_denied_without_cas_root() {
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_FACTORY_MODE", "1");
    let worktree = tempfile::tempdir().expect("worktree");
    let primary = tempfile::tempdir().expect("primary checkout");
    env.set("CAS_CLONE_PATH", worktree.path().as_os_str());

    for (command, filename) in [
        ("echo draft >", "redirect.sh"),
        ("printf draft >>", "append.sh"),
        ("tee", "tee.sh"),
        ("cp source", "copy.sh"),
        ("mv source", "move.sh"),
    ] {
        let target = primary.path().join(filename);
        let command = format!("{command} {}", target.display());
        let input = HookInput {
            session_id: "test-session".into(),
            cwd: worktree.path().to_string_lossy().into_owned(),
            hook_event_name: "PreToolUse".into(),
            tool_name: Some("Bash".into()),
            tool_input: Some(serde_json::json!({"command": command})),
            ..HookInput::default()
        };

        let out = handle_pre_tool_use(&input, None).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| {
            panic!("shell write must be denied: {command}");
        });

        assert!(
            reason.contains(worktree.path().to_string_lossy().as_ref()),
            "{reason}"
        );
    }
}

#[test]
fn solo_user_write_without_cas_root_is_not_auto_approved() {
    // When CAS_AGENT_ROLE is unset AND cas_root is None, we must still
    // fall through to Claude Code's normal flow — the bypass is strictly
    // scoped to factory agents.
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, None);
    let input = input_for("Write", Some("/test/foo.txt"));
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    assert!(
        allow_reason(&out).is_none(),
        "standalone sessions with no cas_root must not get the factory auto-approve"
    );
}

// ============================================================================
// Negatives: must NOT auto-approve outside scope.
// ============================================================================

#[test]
fn solo_user_write_is_not_auto_approved() {
    // CAS_AGENT_ROLE unset — the handler must leave the permission decision
    // to Claude Code's normal flow so user-facing approvals keep working.
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, None);
    let input = input_for("Write", Some("/test/foo.txt"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_none(),
        "standalone sessions must not get the factory auto-approve"
    );
}

#[test]
fn factory_agent_unknown_tool_is_not_auto_approved() {
    // Tools outside the filesystem allowlist (e.g., Agent, Task, MCP) must
    // fall through so their specialized handling still runs.
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("WebFetch", None);
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_none(),
        "WebFetch is not in the factory auto-approve list"
    );
}

#[test]
fn factory_agent_unknown_tool_without_cas_root_is_not_auto_approved() {
    // Mirror of `factory_agent_unknown_tool_is_not_auto_approved` for the
    // hoisted `cas_root=None` path. Locks in the allowlist guard on the
    // rescue branch so a future refactor that drops the `contains()`
    // check fails the suite instead of silently broadening the bypass.
    let mut env = TestEnvGuard::new();
    set_role_env(&mut env, Some("worker"));
    let input = input_for("WebFetch", None);
    let out = handle_pre_tool_use(&input, None).expect("handler ok");
    assert!(
        allow_reason(&out).is_none(),
        "WebFetch is not in the factory auto-approve list (cas_root=None path)"
    );
}

// ============================================================================
// Structural invariants documented — not exercised directly in unit tests.
// ============================================================================
//
// The factory auto-approve gate appears TWICE in `handle_pre_tool_use`
// after cas-7f33:
//
//   1. A HOISTED copy above the `cas_root` early return. Fires only when
//      `cas_root is None` (i.e. Cassy not initialized in cwd). This rescues
//      the deadlock case the bug reporter hit, where the supervisor
//      session had no Cassy root resolved at hook-dispatch time and the
//      hook was returning empty, letting Claude Code's team-mode
//      classifier escalate to the non-existent leader.
//
//   2. The original copy AFTER the protection block. Fires only on the
//      `cas_root is Some` path. This ordering is load-bearing for the
//      `.env` deny invariant: writing a `.env` file (or any file
//      matched by `hooks.pre_tool_use.protection.files` / `.patterns`)
//      returns a deny BEFORE the factory auto-approve can fire, so the
//      bypass can never silently allow a secret-file write.
//
// The invariant is preserved because protection gates live INSIDE the
// cas_root=Some section — they read config via `stores.config()` and
// cannot run when cas_root is None. Hoisting the auto-approve above the
// cas_root check therefore does not widen the surface on any path where
// the .env guard previously applied.
//
// The gate also runs AFTER the verification jail, the factory
// `SendMessage` block, the codemap freshness gate, and the
// worktrees_enabled block — all of which are inside the cas_root=Some
// section. All of those short-circuit with deny, so the auto-approve
// never overrides them either.

// Role-only fixtures also clear the worker clone path. Workspace tests below
// explicitly set it through the same guard when they need a real worktree.
fn set_role_env(env: &mut TestEnvGuard, role: Option<&str>) {
    super::set_role_env(env, role);
    env.remove("CAS_CLONE_PATH");
}

#[test]
fn workspace_artifact_writes_are_project_scoped_and_legacy_is_read_only_cas_6ebf() {
    // A temp HOME keeps the host's operator write roots from covering the fixtures.
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.remove("CAS_CLONE_PATH");
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("artifacts");
    let a = temp.path().join("one/project/.cas");
    let b = temp.path().join("two/project/.cas");
    for root in [&a, &b] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!(
                "[factory]\nartifacts_root = {:?}\n",
                base.display().to_string()
            ),
        )
        .unwrap();
    }
    let a_dirs = crate::config::factory_task_artifact_dirs(&a, &base, "cas-a4b1");
    let b_dirs = crate::config::factory_task_artifact_dirs(&b, &base, "cas-a4b1");
    for (dir, allowed) in [(&a_dirs[0], true), (&b_dirs[0], false), (&a_dirs[1], false)] {
        let file = dir.join("proof.md");
        let input = input_for("Write", file.to_str());
        let output = handle_pre_tool_use(&input, Some(&a)).unwrap();
        if allowed {
            assert!(allow_reason(&output).is_some(), "{output:?}");
        } else {
            let _ = deny_reason(&output)
                    .unwrap();
        }
    }
    let legacy_file = a_dirs[1].join("historical-proof.md");
    let read = input_for("Read", legacy_file.to_str());
    assert!(allow_reason(&handle_pre_tool_use(&read, Some(&a)).unwrap()).is_some());
}
