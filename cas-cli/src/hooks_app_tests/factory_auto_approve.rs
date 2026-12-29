//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/factory_auto_approve.rs` that need the `cas` application.

use crate::hooks::handlers::handle_pre_tool_use;
use crate::store::open_agent_store;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookInput;
use crate::types::{Agent, AgentRole};

fn fixture(env: &mut TestEnvGuard) -> (tempfile::TempDir, tempfile::TempDir) {
    set_role_env(env, Some("worker"));
    let root = tempfile::tempdir().expect("cas root");
    let cwd = tempfile::tempdir().expect("worker worktree");
    env.set("CAS_CLONE_PATH", cwd.path());
    (root, cwd)
}

fn call(
    root: &std::path::Path,
    cwd: &std::path::Path,
    tool: &str,
    data: serde_json::Value,
) -> cas_core::hooks::types::HookOutput {
    handle_pre_tool_use(&tool_input(cwd, tool, data), Some(root)).expect("pending tool handler")
}

fn tool_input(cwd: &std::path::Path, tool: &str, data: serde_json::Value) -> HookInput {
    HookInput {
        session_id: "credential-write-cas-5c83".into(),
        cwd: cwd.to_string_lossy().into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(data),
        agent_role: Some("worker".into()),
        ..HookInput::default()
    }
}

fn assert_same_denial(
    root: &std::path::Path,
    cwd: &std::path::Path,
    command: &str,
    destination: &str,
) {
    let direct = call(
        root,
        cwd,
        "Write",
        serde_json::json!({"file_path": cwd.join(destination), "content": "FIXTURE"}),
    );
    let expected = deny_reason(&direct).expect("direct Write protects target");
    let shell = call(root, cwd, "Bash", serde_json::json!({"command": command}));
    assert_eq!(
        deny_reason(&shell).as_deref(),
        Some(expected.as_str()),
        "{command}: {shell:?}"
    );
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

// Role-only fixtures also clear the worker clone path. Workspace tests below
// explicitly set it through the same guard when they need a real worktree.
fn set_role_env(env: &mut TestEnvGuard, role: Option<&str>) {
    match role {
        Some(role) => env.set("CAS_AGENT_ROLE", role),
        None => env.remove("CAS_AGENT_ROLE"),
    }
    env.remove("CAS_CLONE_PATH");
}

#[test]
fn bash_protection_custom_patterns_and_disable_match_write_cas_5c83() {
    let mut env = super::fixtures::home_env();
    let (root, cwd) = fixture(&mut env);
    std::fs::write(root.path().join("config.toml"), "[hooks.pre_tool_use.protection]\nenabled = true\nfiles = ['operator-token']\npatterns = ['vault.json']\n").expect("fixture config");
    for (command, destination) in [
        ("printf x > operator-token", "operator-token"),
        ("cp replacement vault.json", "vault.json"),
    ] {
        assert_same_denial(root.path(), cwd.path(), command, destination);
    }
    let ordinary = call(
        root.path(),
        cwd.path(),
        "Bash",
        serde_json::json!({"command": "printf x > .env"}),
    );
    assert!(
        allow_reason(&ordinary).is_some(),
        "custom lists replace defaults"
    );
    std::fs::write(
        root.path().join("config.toml"),
        "[hooks.pre_tool_use.protection]\nenabled = false\n",
    )
    .expect("disable fixture config");
    for (tool, data) in [
        ("Bash", serde_json::json!({"command": "printf x > .env"})),
        (
            "Write",
            serde_json::json!({"file_path": cwd.path().join(".env"), "content": "FIXTURE"}),
        ),
    ] {
        let output = call(root.path(), cwd.path(), tool, data);
        assert!(
            allow_reason(&output).is_some(),
            "operator-disabled protection: {output:?}"
        );
    }
}

#[test]
fn bash_protected_redirects_match_write_cas_5c83() {
    let mut env = super::fixtures::home_env();
    let (root, cwd) = fixture(&mut env);
    for (command, destination) in [
        ("printf 'REPLACEMENT' > .env", ".env"), // secret-shell-write-1
        ("printf 'REPLACEMENT' >> .env", ".env"),
        (
            "printf 'REPLACEMENT' 2> credentials.json",
            "credentials.json",
        ),
        ("printf x > '.env.local'", ".env.local"),
        ("printf x > .env.example", ".env.example"), // direct policy: no fixture exemption
        ("DEST=.env; printf x > $DEST", ".env"),
        ("cat > .env <<'EOF'\nFIXTURE\nEOF", ".env"),
    ] {
        assert_same_denial(root.path(), cwd.path(), command, destination);
    }
}

#[test]
fn bash_credential_reads_and_quoted_text_stay_allowed_cas_5c83() {
    let mut env = super::fixtures::home_env();
    let (root, cwd) = fixture(&mut env);
    for command in [
        "cat .env",
        "grep '^NAME=' credentials.json",
        "python3 -c 'from pathlib import Path; print(Path(\".env\").read_text())'",
        "node -e 'require(\"fs\").readFileSync(\"secrets.json\")'",
        "printf '%s' 'printf x > .env; cp replacement credentials.json'",
        "echo 'Path(\".env\").write_text(\"FIXTURE\")'",
        "python3 -c 'print(\"Path(\\\".env\\\").write_text(\\\"FIXTURE\\\")\")'",
        "cat > ordinary.txt <<'EOF'\ncp replacement credentials.json\nEOF",
        "cp .env ordinary.txt",
        "printf '.env credentials.json' > ordinary.txt",
    ] {
        let output = call(
            root.path(),
            cwd.path(),
            "Bash",
            serde_json::json!({"command": command}),
        );
        assert!(
            allow_reason(&output).is_some(),
            "read/text/safe destination must stay allowed: {command}: {output:?}"
        );
    }
}

#[test]
fn h33_only_accepts_inspectable_guide_contracts() {
    use crate::hooks::handlers::handlers_events::pre_tool_without_stores;
    use serde_json::json;

    let mut env = super::fixtures::home_env();
    env.remove("MEM_SYNC_DISABLED");
    let (project, worktree) = fixture(&mut env);
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let cwd = worktree.path().canonicalize().unwrap();
    let mut rule = cas_types::Rule::new("rule-guide-read".into(), "Read fixture".into());
    rule.status = cas_types::RuleStatus::Proven;
    rule.helpful_count = crate::config::Config::load(&root).unwrap().sync.min_helpful;
    rule.auto_approve_tools = Some("Read".into());
    rule.auto_approve_paths = Some(format!("{}/*", cwd.display()));
    crate::store::open_rule_store_local(&root).unwrap().add(&rule).unwrap();

    let check = |tool, data, allowed: bool| {
        let input = tool_input(&cwd, tool, data);
        for output in [
            handle_pre_tool_use(&input, Some(&root)).unwrap(),
            crate::hooks::handle_hook_with_root("PreToolUse", input.clone(), || None::<&std::path::Path>).unwrap(),
            pre_tool_without_stores(&input),
        ] {
            if allowed {
                assert!(allow_reason(&output).is_some(), "{tool} should pass");
            } else {
                let reason = deny_reason(&output).expect("protected operand must be denied");
                assert!(crate::gates::codes_in(&reason).contains(&"H-33"), "{tool}");
                assert!(!reason.contains("SYNTHETIC"));
            }
        }
    };
    let valid = "# Guide\nAPI_KEY=op://ps-example-dev/backend/API_KEY\nLOG_LEVEL=debug\n";
    let nested = cwd.join("apps/backend/.env.op");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    for path in [cwd.join(".env.op"), nested.clone()] {
        check("Write", json!({"file_path": path, "content": valid}), true);
        std::fs::write(&path, valid).unwrap();
        check("Read", json!({"file_path": path}), true);
    }
    let approved = call(&root, &cwd, "Read", json!({"file_path": nested}));
    assert!(allow_reason(&approved).unwrap().contains(&rule.id));
    for name in [".env", ".env.local", ".env.production", ".env.op.bak"] {
        check("Write", json!({"file_path": cwd.join(name), "content": valid}), false);
        std::fs::write(cwd.join(name), valid).unwrap();
        check("Read", json!({"file_path": cwd.join(name)}), false);
    }
    check("Write", json!({"file_path": nested}), false);
    check("Edit", json!({"file_path": nested, "new_string": valid}), false);
    std::fs::write(&nested, "API_KEY=op://ps-example-dev/backend/API_KEY").unwrap();
    check("append_file", json!({"path": nested, "content": valid}), false);
    check("Write", json!({"file_path": nested, "content": valid, "append": true}), false);
    check("NotebookEdit", json!({"notebook_path": nested}), false);
    check("Bash", json!({"command": "printf x > apps/backend/.env.op"}), false);
    check("Bash", json!({"command": "sed -i s/a/b/ apps/backend/.env.op"}), false);
    check("apply_patch", json!({"command": "*** Begin Patch\n*** Add File: .env.op\n+x\n*** End Patch"}), false);
    #[cfg(unix)]
    {
        let alias = cwd.join("alias");
        std::os::unix::fs::symlink(nested.parent().unwrap(), &alias).unwrap();
        check("Read", json!({"file_path": alias.join(".env.op")}), false);
        std::fs::remove_file(&nested).unwrap();
        std::os::unix::fs::symlink(cwd.join(".env.op"), &nested).unwrap();
        check("Write", json!({"file_path": nested, "content": valid}), false);
        std::fs::remove_file(&nested).unwrap();
        std::fs::hard_link(cwd.join(".env.op"), &nested).unwrap();
        check("Read", json!({"file_path": nested}), false);
        std::fs::remove_file(&nested).unwrap();
    }
    for invalid in [
        "LOG_LEVEL=debug", &format!("{valid}KEY=op://Personal/backend/key"), &format!("{valid}DB=op://ps-demo-prod/missing"),
        &format!("{valid}DB_PASSWORD=SYNTHETIC"), &format!("{valid}MODE=ghp_SYNTHETIC"),
        &format!("{valid}# AWS_SECRET_ACCESS_KEY=SYNTHETIC"), &format!("{valid}MODE=dev # db_pass = SYNTHETIC"),
        &format!("{valid}MODE= Cookie: SYNTHETIC"), &format!("{valid}# Set-Cookie: SYNTHETIC"),
        &format!("{valid}LOG=info # Cookie: SYNTHETIC"), &format!("{valid}# MODE=Cookie: SYNTHETIC"),
        &format!("{valid}# ghp_SYNTHETIC"), &format!("{valid}malformed"),
    ] {
        check("Write", json!({"file_path": ".env.op", "content": invalid}), false);
        std::fs::write(&nested, invalid).unwrap();
        check("Read", json!({"file_path": nested}), false);
    }
    std::fs::write(root.join("config.toml"), "[hooks.pre_tool_use.protection]\nfiles = ['.env', '.env.op']\n").unwrap();
    let output = call(&root, &cwd, "Read", json!({"file_path": cwd.join(".env.op")}));
    assert!(deny_reason(&output).unwrap().contains("H-33"));
}

#[test]
fn env_template_and_test_fixture_edits_require_an_exact_operator_grant_and_live_task_lease() {
    use crate::config::operator_policy::{GrantSource, record_operator_grant, revoke_operator_grants};
    use cas_types::{Task, TaskStatus};

    let mut env = TestEnvGuard::temp_home();
    let (root, cwd) = fixture(&mut env);
    let agent_id = "credential-write-cas-5c83";
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_SESSION_ID", agent_id);
    env.remove("CAS_WORKER_SANDBOX");
    let tasks = crate::store::open_task_store_local(root.path()).unwrap();
    let mut task = Task::new("cas-template".into(), "Document CONTENT_TIMELINE_ENABLED".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(agent_id.into());
    tasks.add(&task).unwrap();
    let agents = open_agent_store(root.path()).unwrap();
    agents.register(&Agent::new(agent_id.into(), "template-worker".into())).unwrap();
    assert!(agents.try_claim(&task.id, agent_id, 600, None).unwrap().is_success());

    let grant = |path: &std::path::Path, mode: &str| {
        revoke_operator_grants(root.path(), tasks.as_ref(), &task.id, None, &GrantSource::OperatorCli).unwrap();
        record_operator_grant(root.path(), tasks.as_ref(), &task.id, path.to_str().unwrap(), mode,
            "Document the assigned feature flag", &GrantSource::OperatorCli).unwrap();
    };
    let check = |destination: &str, allowed: bool| {
        let content = "CONTENT_TIMELINE_ENABLED=false\n";
        for (tool, data) in [
            ("Read", serde_json::json!({"file_path": cwd.path().join(destination)})),
            ("Write", serde_json::json!({"file_path": cwd.path().join(destination), "content": content})),
            ("Edit", serde_json::json!({"file_path": cwd.path().join(destination), "old_string": "", "new_string": content})),
            ("Bash", serde_json::json!({"command": format!("printf 'CONTENT_TIMELINE_ENABLED=false\\n' >> {destination}")})),
        ] {
            let output = call(root.path(), cwd.path(), tool, data);
            if allowed {
                assert!(allow_reason(&output).is_some(), "{tool} {destination}: {output:?}");
            } else {
                let reason = deny_reason(&output).expect("protected operand must be denied");
                assert!(crate::gates::codes_in(&reason).contains(&"H-33"), "{tool} {destination}: {output:?}");
            }
        }
    };
    std::fs::create_dir_all(cwd.path().join("apps/backend")).unwrap();
    for name in [".env.example", ".env.sample", ".env.template", ".env.test", ".env.test.local"] {
        let destination = format!("apps/backend/{name}");
        let path = cwd.path().join(&destination);
        std::fs::write(&path, "").unwrap();
        check(&destination, false);
        grant(path.parent().unwrap(), "edit");
        check(&destination, false);
        grant(&path, "create");
        check(&destination, false);
        grant(&path, "edit");
        check(&destination, true);
        agents.release_lease(&task.id, agent_id).unwrap();
        check(&destination, false);
        assert!(agents.try_claim(&task.id, agent_id, -1, None).unwrap().is_success());
        check(&destination, false);
        agents.release_lease(&task.id, agent_id).unwrap();
        assert!(agents.try_claim(&task.id, agent_id, 600, None).unwrap().is_success());
    }
    for destination in [".env", ".env.local", ".env.production", ".env.example.local", ".env.testing", ".env.test.production", "credentials.json/.env.example"] {
        let path = cwd.path().join(destination);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        grant(&path, "edit");
        check(destination, false);
    }
    let template = "apps/backend/.env.example";
    let path = cwd.path().join(template);
    grant(&path, "edit");
    let output = call(root.path(), cwd.path(), "Bash", serde_json::json!({
        "command": format!("printf x >> {template}; printf x >> .env")
    }));
    assert!(crate::gates::codes_in(&deny_reason(&output).unwrap()).contains(&"H-33"));
    std::fs::remove_file(&path).unwrap();
    check(template, false);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(cwd.path().join(".env"), &path).unwrap();
        check(template, false);
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::write(&path, "").unwrap();
    // A task that is not this worker's live one grants nothing: the
    // edit-before-start gate (H-54) refuses before the grant is consulted.
    let refused_without_task = || {
        let output = call(root.path(), cwd.path(), "Write", serde_json::json!({"file_path": &path, "content": "x"}));
        assert!(crate::gates::codes_in(&deny_reason(&output).unwrap()).contains(&"H-54"), "{output:?}");
    };
    task.assignee = Some("another-worker".into());
    tasks.update(&task).unwrap();
    refused_without_task();
    task.assignee = Some(agent_id.into());
    task.status = TaskStatus::Closed;
    tasks.update(&task).unwrap();
    refused_without_task();
}

#[test]
fn bash_protected_copy_and_script_targets_match_write_cas_5c83() {
    let mut env = super::fixtures::home_env();
    let (root, cwd) = fixture(&mut env);
    for (command, destination) in [
        ("printf x | tee -a .env", ".env"),
        ("cp replacement credentials.json", "credentials.json"),
        ("mv replacement secrets.yaml", "secrets.yaml"),
        (
            "python3 -c 'from pathlib import Path; Path(\".env\").write_text(\"FIXTURE\")'",
            ".env",
        ),
        (
            "python3 - <<'PY'\nfrom pathlib import Path\np = Path('.env')\np.write_text('FIXTURE')\nPY",
            ".env",
        ),
        (
            "python3 -c 'open(\"id_rsa\", \"w\").write(\"FIXTURE\")'",
            "id_rsa",
        ),
        (
            "node -e 'require(\"fs\").writeFileSync(\"secrets.json\", \"FIXTURE\")'",
            "secrets.json",
        ),
        (
            "node - <<'JS'\nrequire('fs').appendFileSync('private.key', 'FIXTURE');\nJS",
            "private.key",
        ),
    ] {
        assert_same_denial(root.path(), cwd.path(), command, destination);
    }
}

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

fn bash_input(command: &str) -> HookInput {
    HookInput {
        session_id: "test-session".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        ..HookInput::default()
    }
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
fn factory_bash_stream_device_redirects_are_allowed() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let tmp = tempfile::tempdir().expect("tempdir");

    for command in [
        "printf proof 2>/dev/null",
        "printf proof 1>/dev/null",
        "printf proof &>/dev/null",
        "printf proof >/dev/stdout",
        "printf proof >/dev/stderr",
        "printf proof >/dev/tty",
    ] {
        let input = bash_input(command);
        let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
        assert!(
            allow_reason(&out).is_some(),
            "stream-device redirect must not be treated as file creation: {command}"
        );
    }
}

#[test]
fn factory_bash_redirect_to_bare_tmp_is_denied() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let input = bash_input("printf '%s\\n' proof > /tmp/cas-b76f-proof.txt");
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    let reason = deny_reason(&out).expect("bare /tmp redirect must remain denied");
    assert!(reason.contains("/tmp/cas-b76f-proof.txt"), "{reason}");
}

#[test]
fn factory_bash_touch_under_home_is_denied() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let input = bash_input("touch $HOME/cas-b76f-stray.txt");
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    let reason = deny_reason(&out).expect("stray $HOME write must remain denied");
    assert!(reason.contains("cas-b76f-stray.txt"), "{reason}");
}

#[test]
fn factory_write_under_harness_session_scratchpad_is_allowed() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let path = "/tmp/claude-1000/-home-pippenz-Petrastella-cas-src/f54c4e08-831c-4cb6-ae05-5bd663ec1fed/scratchpad/issue-ambient-recall.md";
    let mut input = input_for("Write", Some(path));
    input.session_id = "f54c4e08-831c-4cb6-ae05-5bd663ec1fed".into();
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "the harness-advertised per-session scratchpad must be sanctioned"
    );

    set_role_env(&mut env, Some("supervisor"));
    let scratchpad = std::path::Path::new(path).parent().unwrap().display();
    for command in [
        format!("cat > {path} <<'EOF'\nx\nEOF"),
        format!("printf x | tee {path}"),
        format!("mkdir -p {scratchpad} && echo x > {path}"),
    ] {
        let mut input = bash_input(&command);
        input.session_id = "f54c4e08-831c-4cb6-ae05-5bd663ec1fed".into();
        let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
        assert!(allow_reason(&out).is_some(), "{command}: {out:?}");
    }
}

#[test]
fn worker_heredoc_bash_is_allowed_and_recorded_for_the_permission_relay() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let mut input = bash_input(
        "cd /test/hub-web && python3 - <<'EOF'\nfrom pathlib import Path\nPath('e2e/journeys/qa-evidence.journey.ts').write_text('x')\nEOF",
    );
    input.tool_use_id = Some("toolu_01HeredocAllow".into());
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "worker heredoc must be allowed: {out:?}"
    );
    assert!(
        crate::factory_permission_relay::hook_allowed(tmp.path(), "toolu_01HeredocAllow", "Bash"),
        "the allow must be recorded for the permission relay"
    );
    assert!(
        !crate::factory_permission_relay::hook_allowed(tmp.path(), "toolu_01HeredocAllow", "Write"),
        "the record binds the tool"
    );
}

#[test]
fn supervisor_bash_is_auto_approved() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("supervisor"));
    let input = input_for("Bash", None);
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "supervisor Bash must auto-approve"
    );
}

#[test]
fn worker_cd_primary_checkout_git_push_refspec_is_denied_with_resolved_cas_root() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "registered-git-worker");
    env.set("CAS_SESSION_ID", "registered-git-worker-session");
    env.set("CAS_CLONE_PATH", "");
    env.set("CAS_FACTORY_SESSION", "");
    let (cas_root, worktree, primary) = resolved_primary_checkout_git_fixture();
    let command = format!(
        "cd '{}' && git push origin deadbeef:refs/heads/factory/x",
        primary.path().display()
    );
    assert_resolved_primary_git_write_denied(cas_root.path(), &worktree, command);
}

#[test]
fn factory_read_and_bash_skip_unrelated_rule_projection() {
    let mut env = TestEnvGuard::temp_home();
    env.remove("MEM_SYNC_DISABLED");
    set_role_env(&mut env, Some("worker"));
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let config = crate::config::Config::load(&root).unwrap();
    let rules = crate::store::open_rule_store_local(&root).unwrap();
    let mut rule = cas_types::Rule::new("rule-unrelated".into(), "Glob fixture".into());
    rule.status = cas_types::RuleStatus::Proven;
    rule.helpful_count = config.sync.min_helpful;
    rule.auto_approve_tools = Some("Glob".into());
    rules.add(&rule).unwrap();
    let projection = project.path().join(&config.sync.target).join("rule-unrelated.md");

    for mut input in [input_for("Read", Some("package.json")), bash_input("git status --short")] {
        input.cwd = project.path().display().to_string();
        let output = handle_pre_tool_use(&input, Some(&root)).unwrap();
        assert!(allow_reason(&output).is_some(), "{output:?}");
        assert!(!projection.exists());
    }

    let output = handle_pre_tool_use(&input_for("Glob", None), Some(&root)).unwrap();
    assert!(allow_reason(&output).unwrap().contains(&rule.id));
    assert!(projection.is_file());
}

#[test]
fn factory_bash_commit_message_with_slash_leading_token_is_allowed() {
    let mut env = super::fixtures::home_env();
    // The live false positive was a supervisor merge. Workers have a separate
    // branch-protection gate which deliberately refuses merge commands before
    // the workspace contract is reached.
    set_role_env(&mut env, Some("supervisor"));
    let input = bash_input(
        "git merge --no-ff factory/auth -m 'Merge auth redirects (> /api/me), without file creation'",
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    assert!(
        allow_reason(&out).is_some(),
        "path-shaped prose in a commit message is not a filesystem write target"
    );
}

#[test]
fn factory_write_under_another_session_scratchpad_is_denied() {
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    let path = "/tmp/claude-1000/-home-pippenz-Petrastella-cas-src/f54c4e08-831c-4cb6-ae05-5bd663ec1fed/scratchpad/issue-ambient-recall.md";
    let input = input_for("Write", Some(path));
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
    let reason = deny_reason(&out).expect("another session's scratchpad is bare /tmp");
    assert!(reason.contains(path), "{reason}");

    set_role_env(&mut env, Some("supervisor"));
    let scratchpad = std::path::Path::new(path).parent().unwrap().display();
    for command in [format!("echo x > {path}"), format!("mkdir -p {scratchpad}")] {
        let input = bash_input(&command);
        let out = handle_pre_tool_use(&input, Some(tmp.path())).expect("handler ok");
        assert!(deny_reason(&out).is_some(), "{command}: {out:?}");
    }
}

#[test]
fn codex_session_writes_its_own_scratch_and_refusals_name_it() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = super::fixtures::home_env();
    set_role_env(&mut env, Some("worker"));
    env.set("CAS_HOOK_HARNESS", "codex");
    std::fs::create_dir_all(env.home().join(".cas")).unwrap();
    let scratch = env.home().join(".cas").canonicalize().unwrap().join("codex-scratch");
    let tmp = tempfile::tempdir().expect("tempdir");
    let input = |session: &str, command: &str| HookInput {
        session_id: session.into(),
        tool_input: Some(serde_json::json!({"command": command, "workdir": "/test"})),
        ..bash_input(command)
    };
    let start = |session: &str| {
        let start = HookInput { hook_event_name: "SessionStart".into(), cwd: tmp.path().display().to_string(), ..input(session, "") };
        crate::hooks::handle_session_start(&start, None).expect("session start");
    };
    let hook = |session: &str, command: &str| handle_pre_tool_use(&input(session, command), Some(tmp.path())).expect("handler ok");
    let mode = |path: &std::path::Path| std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;

    // A fresh session, started twice: private, and its first write needs no mkdir.
    let session = format!("codex-cbb4-{}", uuid::Uuid::new_v4());
    let own = scratch.join(&session);
    start(&session);
    start(&session);
    assert_eq!((mode(&scratch), mode(&own)), (0o700, 0o700));
    let write = format!("echo x > {}/pack.py", own.display());
    let out = hook(&session, &write);
    assert!(deny_reason(&out).is_none(), "{out:?}");
    assert!(std::process::Command::new("sh").args(["-c", &write]).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(own.join("pack.py")).unwrap(), "x\n");
    for command in [format!("echo x > {}/other-session/pack.py", scratch.display()), "echo x > /tmp/crisp-merlin-46-merge.log".into()] {
        let reason = deny_reason(&hook(&session, &command)).expect("refused");
        assert!(reason.contains(&format!("`{}/`", own.display())) && !reason.contains("/tmp/claude-"), "{reason}");
    }
    // Another session's lock, present or not, is its own, never a stale leftover.
    let foreign = scratch.join(format!("{session}-foreign"));
    start(&foreign.file_name().unwrap().to_string_lossy());
    std::fs::write(foreign.join("Cargo.lock"), "").unwrap();
    for lock in [foreign.join("Cargo.lock"), scratch.join("absent-session/Cargo.lock")] {
        let out = hook(&session, &format!("rm {}", lock.display()));
        assert!(deny_reason(&out).is_some(), "{lock:?}: {out:?}");
    }
    assert!(foreign.join("Cargo.lock").is_file());

    // A session component that is redirected, a file, open to others or 0500.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let bad = |name: &str| scratch.join(format!("{session}-{name}"));
    std::os::unix::fs::symlink(elsewhere.path(), bad("link")).unwrap();
    std::fs::write(bad("file"), "").unwrap();
    std::fs::create_dir(bad("open")).unwrap();
    std::fs::set_permissions(bad("open"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir(bad("readonly")).unwrap();
    std::fs::set_permissions(bad("readonly"), std::fs::Permissions::from_mode(0o500)).unwrap();
    for name in ["link", "file", "open", "readonly"] {
        let session = format!("{session}-{name}");
        start(&session);
        let claude = format!("/tmp/claude-1000/-p/{session}/scratchpad/x");
        for command in [format!("echo x > {}/x", bad(name).display()), format!("echo x > {claude}")] {
            let reason = deny_reason(&hook(&session, &command)).expect("refused");
            let roots = reason.lines().last().unwrap_or_default();
            assert!(!roots.contains("/codex-scratch/") && !roots.contains("/tmp/claude-"), "{name}: {reason}");
        }
    }
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);

    // A redirected `codex-scratch` itself: nothing is created through it.
    std::fs::rename(&scratch, scratch.with_file_name("codex-scratch-moved")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &scratch).unwrap();
    start(&session);
    let reason = deny_reason(&hook(&session, &write)).expect("refused");
    assert!(!reason.lines().last().unwrap_or_default().contains("/codex-scratch/"), "{reason}");
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}
