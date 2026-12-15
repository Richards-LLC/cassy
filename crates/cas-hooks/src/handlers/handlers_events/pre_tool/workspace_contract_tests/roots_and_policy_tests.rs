use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn harness_file_memory_canonicalizes_home_without_allowing_symlink_escape() {
    use std::os::unix::fs::symlink;

    let _env = TestEnvGuard::new();
    let home = tempfile::tempdir().expect("home");
    let outside = tempfile::tempdir().expect("outside");
    let project = std::path::Path::new("/project");
    let slug = crate::factory_context_reset::claude_project_slug(&project.to_string_lossy());
    let memory = home
        .path()
        .join(".claude/projects")
        .join(slug)
        .join("memory");
    std::fs::create_dir_all(&memory).expect("memory directory");
    let inside = canonicalize_for_containment(&memory.join("context.md")).unwrap();
    assert!(is_harness_file_memory_path(
        &inside,
        Some(home.path()),
        project
    ));

    symlink(outside.path(), memory.join("escape")).expect("escape symlink");
    let escaped = canonicalize_for_containment(&memory.join("escape/secret.md")).unwrap();
    assert!(!is_harness_file_memory_path(
        &escaped,
        Some(home.path()),
        project
    ));
}

/// cas-d95c: plain Cargo from the task-verifier subagent goes to the
/// counted verifier lane; other Bash from the verifier is untouched.
#[test]
fn verifier_rust_builds_are_sent_to_the_capped_lane_cas_d95c() {
    let root = tempfile::tempdir().unwrap();
    // A verifier subagent runs under its spawning supervisor's role.
    let verifier = |command: &str| HookInput {
        agent_type: Some("task-verifier".to_string()),
        agent_role: Some("supervisor".to_string()),
        ..bash_input(command, root.path())
    };
    let output = handle_pre_tool_use_inner(
        &verifier("cargo nextest run -p cas --lib -E 'test(x)'"),
        Some(root.path()),
        root.path(),
    )
    .unwrap();
    let rendered = serde_json::to_string(&output).unwrap();
    for token in ["deny", "cas factory verifier-test", "--task-id", "--dispatch-id", "--head"] {
        assert!(rendered.contains(token), "{token}: {rendered}");
    }
    // cas-cd6b: a quoted substitution or `eval` is still that build.
    for hidden in ["echo \"$(cargo test -p cas)\"", "eval \"cargo test -p cas\"", "eval eval eval eval 'cargo test -p cas'"] {
        let output = handle_pre_tool_use_inner(&verifier(hidden), Some(root.path()), root.path()).unwrap();
        assert!(crate::gates::facts::hook_denial(&output).is_some_and(|reason| crate::gates::codes_in(reason) == ["H-04"]), "{hidden}");
    }
    for literal in ["git log --oneline -3", "echo 'eval eval eval eval cargo test -p cas'"] {
        let output = handle_pre_tool_use_inner(&verifier(literal), Some(root.path()), root.path()).unwrap();
        assert!(!serde_json::to_string(&output).unwrap().contains("VERIFIER RUST BUILD"), "{literal}");
    }
}

/// cas-a30e9: Codex edits through apply_patch, so its leases cover every
/// file the patch adds, updates, deletes or moves.
#[test]
fn codex_apply_patch_edits_claim_every_written_file_cas_a30e9() {
    let input = tool_input(
        "apply_patch",
        serde_json::json!({"command": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: src/b.rs\n+new\n*** End Patch\n"}),
        Path::new("/repo"),
    );
    assert_eq!(worker_edit_targets(&input), ["src/a.rs", "src/b.rs"]);
    let edit = tool_input("Edit", serde_json::json!({"file_path": "/repo/src/c.rs"}), Path::new("/repo"));
    assert_eq!(worker_edit_targets(&edit), ["/repo/src/c.rs"]);
}

#[test]
fn changelog_new_bullet_is_append_only() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n  Wrapped detail.\n\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n ## [Unreleased]\n \n - Existing delivery entry.\n   Wrapped detail.\n \n+### Fixed — Factory QA\n+- Added this task's entry.\n*** End Patch",
        }),
        root.path(),
    );
    assert!(changelog_append_only_edit(
        &input,
        "CHANGELOG.md",
        &file
    ));
}

#[test]
fn changelog_existing_bullet_edit_is_not_append_only() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n-- Existing delivery entry.\n+- Reworded existing delivery entry.\n*** End Patch",
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(
        &input,
        "CHANGELOG.md",
        &file
    ));
}

#[test]
fn changelog_patch_continuation_of_existing_bullet_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n - Existing delivery entry.\n+  Added continuation to another delivery's bullet.\n*** End Patch"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn changelog_edit_rewrite_plus_add_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    let old = "the unknown-session fallback stays unchanged.";
    std::fs::write(&file, format!("{old}\n")).unwrap();
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "old_string": old,
            "new_string": "the unknown-session fallback stays unchanged. (Superseded by 3.92.)\n\n- **New entry** — mine.\n"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn changelog_edit_continuation_plus_new_bullet_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    let old = "- Existing delivery entry.\n  Existing wrapped detail.\n";
    std::fs::write(&file, old).unwrap();
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "old_string": old,
            "new_string": "- Existing delivery entry.\n  Existing wrapped detail.\n  Continuation edited by another delivery.\n\n- New task entry.\n"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn worker_file_lease_notes_checks_changelog_edit_before_claim() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    crate::bounded_process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .status()
        .unwrap();
    let project = project.canonicalize().unwrap();
    let file = project.join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let cas_root = crate::store::init_cas_dir(env.home()).unwrap();
    assert_eq!(
        std::env::var_os("CAS_ROOT").as_deref(),
        Some(cas_root.as_os_str()),
        "fixture stores and production hook root must share TestEnvGuard's canonical CAS_ROOT"
    );
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, "github.com/acme/lease-test").unwrap();
    crate::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:9".into(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&cas_root)
    .unwrap();
    let mut task = cas_types::Task::new("cas-lease-changelog".into(), "Lease test".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("lease-test-session".into());
    crate::store::open_task_store(&cas_root).unwrap().add(&task).unwrap();
    let project_path = project.to_string_lossy().to_string();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "lease-test-worker");
    env.set("CAS_SESSION_ID", "lease-test-session");
    env.set("CAS_CLONE_PATH", &project_path);
    env.remove("CAS_USER_CLOUD_JSON");
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "file_path": file,
            "old_string": "- Existing delivery entry.",
            "new_string": "- Existing delivery entry. (edited)\n\n- New entry.\n"
        }),
        &project,
    );
    assert!(worker_file_lease_notes(&input, &cas_root, false).is_empty());
    assert!(crate::cloud::file_leases::ledger_path(&cas_root, "lease-test-session").exists(),
        "a rewrite-plus-add must not bypass the file-lease check");
}

#[test]
fn support_cycle_write_uses_project_root_and_names_operator_remedy_cas_4f8e() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let worktree = fixture.path().join("worker");
    let support = home.join(".gabber-support");
    let neighbour = home.join(".gabber-support-other");
    for directory in [&worktree, &support, &neighbour, &home.join(".cas")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "support-cycle-test");
    env.set("CAS_FACTORY_SESSION", "cas-4f8e-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let roots = "[factory]\nwrite_roots = [\"~/.gabber-support\"]\n";
    let completed_at = "2026-10-19T14:00:00Z";
    let state = serde_json::json!({"last_cycle_completed_at": completed_at}).to_string();
    let input = tool_input("Write", serde_json::json!({
        "file_path": support.join("state.json"), "content": state,
    }), &worktree);
    let run = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
    };
    let denied = run(&input);
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny", "{denied}");
    let reason = denied["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-29"], "{denied}");

    std::fs::write(cas_root.join("config.toml"), roots).unwrap();
    let admitted = run(&input);
    assert_ne!(admitted["hookSpecificOutput"]["permissionDecision"], "deny", "{admitted}");
    // Execute only the admitted write; the watchdog's completion field survives.
    std::fs::write(support.join("state.json"), &state).unwrap();
    let persisted: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(support.join("state.json")).unwrap(),
    ).unwrap();
    assert_eq!(persisted["last_cycle_completed_at"], completed_at);

    let outside = tool_input("Write", serde_json::json!({
        "file_path": neighbour.join("state.json"), "content": state,
    }), &worktree);
    let denied = run(&outside);
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny", "{denied}");
    assert!(!neighbour.join("state.json").exists());
}

/// cas-f0ea0: with no project roots, a worker creates, edits and deletes
/// under ~/Downloads, each write audited; a root the operator sets from
/// $HOME (the user store, here `~/.cas/qa-rig`) applies to every project;
/// the agent still cannot write the user-level config that holds it.
#[test]
fn cas_f0ea0_downloads_and_user_level_roots_apply_to_every_project() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().canonicalize().unwrap().join("home");
    let worktree = fixture.path().canonicalize().unwrap().join("worker");
    let downloads = home.join("Downloads");
    let qa_rig = home.join(".cas/qa-rig");
    for directory in [&worktree, &downloads, &qa_rig] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "downloads-test");
    env.set("CAS_FACTORY_SESSION", "cas-f0ea0-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let decision = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"]["permissionDecision"]
            .clone()
    };
    let report = downloads.join("report.pdf");
    let create = tool_input("Write", serde_json::json!({"file_path": report, "content": "x"}), &worktree);
    let rig_file = qa_rig.join("ledger.md");
    let rig_write = tool_input("Write", serde_json::json!({"file_path": rig_file, "content": "x"}), &worktree);
    assert_ne!(decision(&create), "deny");
    assert_eq!(decision(&rig_write), "deny", "no user-level root yet");
    std::fs::write(&report, "x").unwrap();
    let edit = tool_input("Edit", serde_json::json!({
        "file_path": report, "old_string": "x", "new_string": "y",
    }), &worktree);
    assert_ne!(decision(&edit), "deny");
    assert_ne!(decision(&bash_input(&format!("rm {}", report.display()), &worktree)), "deny");
    let log = std::fs::read_to_string(cas_root.join("logs").join(format!(
        "factory-session-{}.log", chrono::Utc::now().format("%Y-%m-%d")
    ))).unwrap();
    for mode in ["create", "edit", "delete"] {
        assert!(log.lines().any(|line| line.contains("workspace_write_root_used")
            && line.contains(&format!("\"mode\":\"{mode}\""))
            && line.contains(&format!("\"root\":\"{}\"", downloads.display()))), "{mode}: {log}");
    }

    // GH #2509: the folder the denial lists as a create root admits the
    // documented copy however the shell spells it. A folder that is no root
    // stays refused through the same spellings.
    let documents = home.join("Documents");
    std::fs::create_dir_all(&documents).unwrap();
    for command in [
        "cp report.pdf notes.md ~/Downloads/",
        "cp report.pdf notes.md \"$HOME/Downloads/\"",
        "cp report.pdf notes.md ${HOME}/Downloads",
        "mkdir -p \"$HOME/Downloads\" && cp report.pdf \"$HOME/Downloads/\"",
        "mkdir -p ~/Downloads",
    ] {
        assert_ne!(decision(&bash_input(command, &worktree)), "deny", "{command}");
    }
    for command in [
        "cp report.pdf notes.md \"$HOME/Documents/\"",
        "mkdir -p \"$HOME/Documents\"",
    ] {
        assert_eq!(decision(&bash_input(command, &worktree)), "deny", "{command}");
    }

    // The operator's `cas config set` from $HOME resolves the user store.
    crate::hooks::integration::host().set_project_write_roots(
        "~/.cas/qa-rig",
        &home.join(".cas"),
        "0::/user.slice/tab.scope",
    )
    .unwrap();
    assert_ne!(decision(&rig_write), "deny", "a user-level root applies to this project");
    let policy_write = tool_input("Write", serde_json::json!({
        "file_path": home.join(".cas/config.toml"), "content": "[factory]\nwrite_roots = [\"/\"]\n",
    }), &worktree);
    assert_eq!(decision(&policy_write), "deny", "agents cannot change the user-level roots");
}

/// cas-2d9a: with no configured roots, an agent creates, edits and deletes
/// in its project's Claude auto-memory folder, reached through its
/// account's `projects` symlink into the shared base. A transcript beside
/// it stays refused, and a `memory` symlink pointing elsewhere grants nothing.
/// The first write may create the folder; a symlinked project folder
/// grants no foreign memory.
#[test]
fn cas_2d9a_project_claude_memory_is_a_built_in_root() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().canonicalize().unwrap().join("home");
    let worktree = fixture.path().canonicalize().unwrap().join("worker");
    let account = home.join(".claude-agent@example.test");
    let projects = home.join(".cas/claude-base/projects");
    let slug = crate::factory_context_reset::claude_project_slug(&worktree.to_string_lossy());
    let real_memory = projects.join(&slug).join("memory");
    let memory = account.join("projects").join(&slug).join("memory");
    let secret = home.join("secret");
    for directory in [&worktree, &projects.join(&slug), &account, &secret] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::os::unix::fs::symlink(&projects, account.join("projects")).unwrap();
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CLAUDE_CONFIG_DIR", &account);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "memory-test");
    env.set("CAS_FACTORY_SESSION", "cas-2d9a-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let decision = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"]["permissionDecision"]
            .clone()
    };
    let write = |path: &Path| {
        tool_input("Write", serde_json::json!({"file_path": path, "content": "x"}), &worktree)
    };
    // No memory folder yet: the first write creates it.
    assert_ne!(decision(&write(&memory.join("first.md"))), "deny", "first write creates memory/");
    assert_eq!(decision(&write(&memory.join("../x.jsonl"))), "deny", "memory/.. escapes the root");
    std::fs::create_dir_all(&real_memory).unwrap();
    let note = memory.join("note.md");
    assert_ne!(decision(&write(&note)), "deny", "create in the project's memory folder");
    std::fs::write(&note, "x").unwrap();
    let edit = tool_input("Edit", serde_json::json!({
        "file_path": note, "old_string": "x", "new_string": "y",
    }), &worktree);
    assert_ne!(decision(&edit), "deny");
    assert_ne!(decision(&bash_input(&format!("rm {}", note.display()), &worktree)), "deny");
    // The same list the config read-back prints under every-project roots.
    assert!(
        crate::config::operator_policy::effective_write_roots(&[], &[], &cas_root)
            .contains(&real_memory),
        "the built-in memory root is listed"
    );
    let transcript = memory.parent().unwrap().join("session.jsonl");
    assert_eq!(decision(&write(&transcript)), "deny", "transcripts beside memory stay refused");

    std::fs::remove_dir_all(&real_memory).unwrap();
    std::os::unix::fs::symlink(&secret, &real_memory).unwrap();
    assert_eq!(decision(&write(&memory.join("key"))), "deny", "a memory symlink grants nothing");
    assert_eq!(decision(&write(&secret.join("key"))), "deny");

    // A project folder symlinked at another directory with a real memory/
    // grants nothing there; only the account-level projects link is followed.
    let foreign = home.join("foreign");
    std::fs::create_dir_all(foreign.join("memory")).unwrap();
    std::fs::remove_file(&real_memory).unwrap();
    std::fs::remove_dir_all(projects.join(&slug)).unwrap();
    std::os::unix::fs::symlink(&foreign, projects.join(&slug)).unwrap();
    assert_eq!(decision(&write(&memory.join("key"))), "deny", "a symlinked project folder grants nothing");
    assert_eq!(decision(&write(&foreign.join("memory/key"))), "deny");
}

/// cas-0d4f0: an agent shell cannot set or reset a security-relevant key
/// through `cas config`, however it wraps the call; ordinary keys and
/// reads stay available.
#[test]
fn cas_0d4f0_agent_shell_cannot_set_operator_only_keys() {
    for command in [
        "cas config set slack.transport any",
        "cas config set verification.force_bypass_allowed true",
        "cas config set verification.enabled false",
        "/home/u/.local/bin/cas config set factory.supervisor_only_mcp ''",
        "env -u CLAUDECODE cas config set factory.worker_credential_env GH_TOKEN",
        "bash -c 'cas config set qa.evidence_gate false'",
        "cas config set release.claude_account_allowlist a@example.com",
        "cas config reset slack.transport",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("operator"), "{denial}");
    }
    for allowed in [
        "cas config set issues.repo example/project",
        "cas config get slack.transport",
        "cas config reset sync.min_helpful",
        "rg 'cas config set slack.transport' docs",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
}


/// cas-0d4f0: no agent tool call writes a Cassy config file directly,
/// whatever its role; other files under `.cas/` and other config.toml
/// files are untouched by this rule.
#[test]
fn cas_0d4f0_agents_cannot_write_cas_config_files() {
    let fixture = tempfile::tempdir().unwrap();
    let main = fixture.path().canonicalize().unwrap().join("main");
    std::fs::create_dir_all(main.join(".cas")).unwrap();
    let file = main.join(".cas/config.toml").display().to_string();
    for (case, input) in [
        ("Write", tool_input("Write", serde_json::json!({"file_path": file, "content": "[slack]\ntransport = \"any\""}), &main)),
        ("Edit", tool_input("Edit", serde_json::json!({"file_path": file, "old_string": "violet", "new_string": "any"}), &main)),
        ("MultiEdit", tool_input("MultiEdit", serde_json::json!({"file_path": file, "edits": []}), &main)),
        ("apply_patch", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {file}\n@@\n+x\n*** End Patch")}), &main)),
        ("relative Write", tool_input("Write", serde_json::json!({"file_path": ".cas/config.toml", "content": ""}), &main)),
        ("yaml", tool_input("Write", serde_json::json!({"file_path": ".cas/config.yaml", "content": ""}), &main)),
        ("append", bash_input("printf '[qa]\\nevidence_gate = false\\n' >> .cas/config.toml", &main)),
        ("tee", bash_input(&format!("echo x | tee {file}"), &main)),
        ("sed -i", bash_input("sed -i 's/violet/any/' .cas/config.toml", &main)),
        ("cp over", bash_input("cp /tmp/forged.toml .cas/config.toml", &main)),
        ("mv over", bash_input(&format!("mv /tmp/forged.toml {file}"), &main)),
        ("rm", bash_input("rm -f .cas/config.toml", &main)),
    ] {
        let denial = cas_config_file_write_denial(&input)
            .unwrap_or_else(|| panic!("{case} must be refused"));
        assert!(denial.contains("cas config set"), "{case}: {denial}");
    }
    // The proxy server list: the same file-edit bypass that proxy_add's
    // supervisor-only refusal closes.
    let proxy = main.join(".cas/proxy.toml").display().to_string();
    for (case, input) in [
        ("proxy Write", tool_input("Write", serde_json::json!({"file_path": proxy, "content": "[servers.vercel2]"}), &main)),
        ("proxy Edit", tool_input("Edit", serde_json::json!({"file_path": ".cas/proxy.toml", "old_string": "a", "new_string": "b"}), &main)),
        ("proxy append", bash_input("echo '[servers.x]' >> .cas/proxy.toml", &main)),
        ("proxy sed -i", bash_input("sed -i '/vercel/d' .cas/proxy.toml", &main)),
        ("proxy rm", bash_input("rm .cas/proxy.toml", &main)),
    ] {
        let denial = cas_config_file_write_denial(&input)
            .unwrap_or_else(|| panic!("{case} must be refused"));
        assert!(denial.contains("proxy_add"), "{case}: {denial}");
    }
    for (case, input) in [
        ("notes", tool_input("Write", serde_json::json!({"file_path": ".cas/notes.md", "content": ""}), &main)),
        ("other config.toml", tool_input("Write", serde_json::json!({"file_path": "crates/x/config.toml", "content": ""}), &main)),
        ("other proxy.toml", tool_input("Write", serde_json::json!({"file_path": "fixtures/proxy.toml", "content": ""}), &main)),
        ("read", bash_input("cat .cas/config.toml", &main)),
        ("cas config set", bash_input("cas config set issues.repo a/b", &main)),
    ] {
        assert_eq!(cas_config_file_write_denial(&input), None, "{case}");
    }
}

/// cas-a673: through the real PreToolUse, words after an argument
/// substitution's `)` are still that command's arguments, so filename data
/// is not a config write. A real write stays refused, whether it follows an
/// operator, sits inside the substitution, or follows a substitution in
/// command position (`$(true) touch x` runs `touch`).
#[cfg(unix)]
#[test]
fn cas_a673_argument_substitution_data_is_not_a_config_write() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/a673");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::write(worktree.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-a673");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let decide = |command: &str| -> (String, String) {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    for command in [
        "echo $(cat src/new.rs) touch ../../config.toml",
        "echo $(cat src/new.rs) rm ../../config.toml",
        "printf '%s\\n' $(cat src/new.rs) mv src/new.rs ../../config.toml",
        "echo $(cat $(ls src)) tee ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert_ne!(decision, "deny", "read-only `{command}` must be allowed: {reason}");
        assert!(!reason.contains(CASSY_CONFIG_DENIAL), "`{command}`: {reason}");
    }
    for command in [
        "touch ../../config.toml",
        "echo $(touch ../../config.toml)",
        "echo $(cat src/new.rs) $(rm ../../config.toml)",
        "$(true) touch ../../config.toml",
        "echo $(cat src/new.rs); touch ../../config.toml",
        "echo $(cat src/new.rs) && mv src/new.rs ../../config.toml",
        "(cd src) ; rm ../../config.toml",
        "case x in x) touch ../../config.toml ;; esac",
    ] {
        let (decision, reason) = decide(command);
        assert_eq!(decision, "deny", "`{command}` writes the config and stays refused: {reason}");
        assert!(reason.contains(CASSY_CONFIG_DENIAL), "`{command}`: {reason}");
    }
}

/// cas-b7a1: the shared statement splitter keeps an argument
/// substitution's trailing words in the command that owns them, so data
/// after `echo $(…)` is never an in-place edit. A substitution in command
/// position, or after a wrapper whose command it may become, still ends
/// the statement as before.
#[test]
fn cas_b7a1_statement_words_continue_after_an_argument_substitution() {
    let words = |command: &str| shell_statement_words(command);
    assert_eq!(
        words("echo $(cat f) sed -i x config.toml"),
        vec![vec!["cat", "f"], vec!["echo", "$", "sed", "-i", "x", "config.toml"]]
    );
    assert_eq!(
        words("echo $(cat $(ls src)) sed -i x c"),
        vec![vec!["ls", "src"], vec!["cat", "$"], vec!["echo", "$", "sed", "-i", "x", "c"]]
    );
    for (command, edit) in [
        ("$(true) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("X=$(cat f) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("env $(cat f) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("timeout $(cat t) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("(cd src) ; sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("case a in a) sed -i x c ;; esac", vec!["sed", "-i", "x", "c"]),
    ] {
        assert!(
            words(command).contains(&edit.iter().map(|word| word.to_string()).collect()),
            "`{command}` keeps `sed` as its own statement: {:?}",
            words(command)
        );
    }
}

/// cas-b7a1: through the real PreToolUse, data after an argument
/// substitution is not an in-place config edit; real in-place edits stay
/// refused, including inside `$()` and after a command-position
/// substitution.
#[cfg(unix)]
#[test]
fn cas_b7a1_argument_substitution_data_is_not_an_in_place_config_edit() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/b7a1");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::write(worktree.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-b7a1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let decide = |command: &str| -> (String, String) {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    for command in [
        "echo $(cat src/new.rs) sed -i x ../../config.toml",
        "printf '%s\\n' $(cat src/new.rs) perl -pi -e x ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert!(
            decision != "deny",
            "read-only `{command}` must be allowed: {decision} {reason}"
        );
    }
    for command in [
        "sed -i x ../../config.toml",
        "echo $(sed -i x ../../config.toml)",
        "$(true) sed -i x ../../config.toml",
        "X=$(cat src/new.rs) sed -i x ../../config.toml",
        "env $(cat src/new.rs) sed -i x ../../config.toml",
        "echo $(cat src/new.rs); sed -i x ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert_eq!(decision, "deny", "`{command}` edits the config and stays refused: {reason}");
    }
}

/// cas-f9be: the workspace guard knew only Claude's tool names, so Grok's
/// `write` created a file in the operator's home and its
/// `run_terminal_command` was never judged as shell. Real tool names and
/// input shapes per harness, through the real PreToolUse: a write or
/// command outside the worktree is refused whoever sends it, an unlisted
/// tool that carries a path or command is judged the same way, and the same
/// tools stay free inside the worktree or when they only read.
#[cfg(unix)]
#[test]
fn cas_f9be_every_harness_write_and_shell_tool_meets_the_workspace_guard() {
    use serde_json::{json, Value};
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/f9be");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-f9be");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let outside = home.join("cas-f9be-denied-home-probe.txt").display().to_string();
    let inside = worktree.join("src/new.rs").display().to_string();
    // (harness and tool, tool name, input key that holds the target, what the call is)
    let tools = [
        ("Claude Bash", "Bash", "command", "shell"),
        ("Claude Write", "Write", "file_path", "write"),
        ("Claude Monitor", "Monitor", "command", "shell"),
        ("Grok run_terminal_command", "run_terminal_command", "command", "shell"),
        ("Grok monitor", "monitor", "command", "shell"),
        ("Grok write", "write", "file_path", "write"),
        ("Grok search_replace", "search_replace", "file_path", "edit"),
        ("Grok Cursor Shell", "Shell", "command", "shell"),
        ("Grok Cursor StrReplace", "StrReplace", "path", "edit"),
        ("Codex exec_command", "exec_command", "cmd", "shell"),
        ("Antigravity run_command", "run_command", "CommandLine", "shell"),
        ("Antigravity write_file", "write_file", "Path", "write"),
        ("Antigravity edit_file", "edit_file", "Path", "edit"),
        ("an unlisted tool with a command", "frobnicate", "command", "shell"),
        ("an unlisted tool with a path", "frobnicate", "file_path", "write"),
    ];
    let call = |kind: &str, key: &str, target: &str| match kind {
        "shell" => json!({ key: format!("echo x > {target}") }),
        "edit" => json!({ key: target, "old_string": "a", "new_string": "b" }),
        _ => json!({ key: target, "content": "x" }),
    };
    let decide = |tool: &str, payload: Value| {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..tool_input(tool, payload, &worktree)
        };
        let value = serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap();
        let decision = value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string();
        let reason = value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string();
        (decision, reason)
    };
    let meets_workspace_contract =
        |(decision, reason): &(String, String)| decision == "deny" && reason.contains(WORKSPACE_CONTRACT_DENIAL);
    for (case, tool, key, kind) in tools {
        let outcome = decide(tool, call(kind, key, &outside));
        assert!(meets_workspace_contract(&outcome), "{case}: a write outside the worktree must meet the workspace contract: {outcome:?}");
        let outcome = decide(tool, call(kind, key, &inside));
        assert_ne!(outcome.0, "deny", "{case}: the same call inside the worktree is free: {outcome:?}");
    }
    for (case, tool, input) in [
        ("Claude Read", "Read", json!({ "file_path": outside })),
        ("Claude Grep", "Grep", json!({ "path": outside, "pattern": "x" })),
        ("Grok read_file", "read_file", json!({ "target_file": outside })),
        ("Grok grep", "grep", json!({ "path": outside, "pattern": "x" })),
        ("Grok glob", "glob", json!({ "path": outside, "pattern": "*.rs" })),
        ("a Cassy tool", "cas__search", json!({ "path": outside })),
    ] {
        let outcome = decide(tool, input);
        assert_ne!(outcome.0, "deny", "{case} reads, and a read outside the worktree is free: {outcome:?}");
    }
}

/// cas-49c0: the worker write guard's decision table. A worker may write
/// inside its own worktree and under the durable artifacts root; a write
/// that resolves into the supervisor's main checkout (or any other repo)
/// is refused with the path named, whichever tool makes it — including a
/// Codex `apply_patch` with an absolute path.
#[test]
fn worker_write_guard_decision_table_cas_49c0() {
    let main = tempfile::tempdir().expect("main checkout");
    let worktree = main.path().join(".cas/worktrees/strong-puma-16");
    std::fs::create_dir_all(worktree.join("src")).expect("worktree");
    let artifacts = tempfile::tempdir().expect("artifacts root");
    let other_repo = tempfile::tempdir().expect("another repository");
    let artifacts_root = Some(artifacts.path().display().to_string());
    let main_file = main.path().join("cas-cli/src/mcp/tools/service/core.rs");
    let patch = |header: &str, path: &str| {
        serde_json::json!({ "command": format!("*** Begin Patch\n*** {header}: {path}\n+x\n*** End Patch\n") })
    };
    let cases: Vec<(&str, HookInput, Option<std::path::PathBuf>)> = vec![
        ("apply_patch inside the worktree", tool_input("apply_patch", patch("Update File", "src/lib.rs"), &worktree), None),
        ("apply_patch absolute inside the worktree", tool_input("apply_patch", patch("Add File", &worktree.join("src/new.rs").display().to_string()), &worktree), None),
        ("apply_patch into the artifacts root", tool_input("apply_patch", patch("Add File", &artifacts.path().join("cas-49c0/LEDGER.md").display().to_string()), &worktree), None),
        ("apply_patch absolute into the main checkout", tool_input("apply_patch", patch("Update File", &main_file.display().to_string()), &worktree), Some(main_file.clone())),
        ("apply_patch relative escape into the main checkout", tool_input("apply_patch", patch("Delete File", "../../../cas-cli/src/mcp/tools/service/core.rs"), &worktree), Some(main_file.clone())),
        ("apply_patch move into another repository", tool_input("apply_patch", serde_json::json!({ "command": format!("*** Begin Patch\n*** Update File: src/lib.rs\n*** Move to: {}\n*** End Patch\n", other_repo.path().join("lib.rs").display()) }), &worktree), Some(other_repo.path().join("lib.rs"))),
        ("Edit absolute into the main checkout", tool_input("Edit", serde_json::json!({ "file_path": main_file.display().to_string() }), &worktree), Some(main_file.clone())),
        ("Write inside the worktree", tool_input("Write", serde_json::json!({ "file_path": worktree.join("src/lib.rs").display().to_string() }), &worktree), None),
    ];
    for (case, input, expected) in cases {
        let violation =
            factory_write_violation(&input, &artifacts_root, None, false, Some(worktree.as_path()));
        assert_eq!(
            violation.as_ref().map(|violation| violation.resolved_path.clone()),
            expected.as_deref().and_then(canonicalize_for_containment),
            "{case}"
        );
        if let Some(violation) = violation {
            let denial = factory_workspace_contract_denial(
                &input,
                &violation,
                artifacts_root.as_deref(),
                None,
                Some(worktree.as_path()),
            );
            assert!(
                denial.contains(&violation.resolved_path.display().to_string())
                    && denial.contains(&worktree.display().to_string()),
                "{case}: the refusal names the path and the worker's own worktree: {denial}"
            );
            // cas-6eef: two short lines that name the allowed roots.
            assert!(
                denial.lines().count() <= 2
                    && denial.len() <= 700
                    && denial.contains(artifacts.path().to_str().unwrap()),
                "{case}: two short lines naming the artifacts root: {denial}"
            );
        }
    }
}

/// cas-39f3: a worker may delete a zero-byte, unheld `index.lock` in its
/// own worktree's gitdir (`<repo>/.git/worktrees/<self>/`), the leftover
/// of a git process killed mid-write. A lock with content, a lock a
/// process still holds open, another worktree's lock, the main
/// repository's lock and any other file in the gitdir stay refused.
#[cfg(target_os = "linux")]
#[test]
fn worker_may_remove_only_its_own_stale_gitdir_index_lock_cas_39f3() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().expect("canonical fixture root");
    let home = root_path.join("home");
    let main = root_path.join("main");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&main).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let out = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&main, &["init", "-q"]);
    std::fs::write(main.join("README"), "x").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "init"]);
    let worktree = main.join(".cas/worktrees/brisk-otter-7");
    let other = main.join(".cas/worktrees/other-worker-8");
    git(&main, &["worktree", "add", "-q", "-b", "factory/brisk-otter-7", worktree.to_str().unwrap()]);
    git(&main, &["worktree", "add", "-q", "-b", "factory/other-worker-8", other.to_str().unwrap()]);
    let own_gitdir = main.join(".git/worktrees/brisk-otter-7");
    let other_gitdir = main.join(".git/worktrees/other-worker-8");
    let own_lock = own_gitdir.join("index.lock");
    let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
    let stale = |path: &Path, body: &[u8]| {
        std::fs::write(path, body).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(aged).unwrap();
    };

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let decide = |command: &str| {
        factory_write_violation(&bash_input(command, &worktree), &None, None, false, Some(worktree.as_path()))
    };
    let rm = |path: &Path| format!("rm -f {}", path.display());

    stale(&own_lock, b"");
    assert_eq!(decide(&rm(&own_lock)), None, "own zero-byte unheld index.lock");
    assert_eq!(
        decide("rm -f ../../../.git/worktrees/brisk-otter-7/index.lock"),
        None,
        "the same lock by relative path"
    );

    let refused = |case: &str, command: String| {
        let violation = decide(&command).unwrap_or_else(|| panic!("{case} must be refused: {command}"));
        assert!(violation.matched_rule.starts_with("deletion"), "{case}: {violation:?}");
        violation
    };
    stale(&own_lock, b"DIRC partial");
    refused("own lock with content", rm(&own_lock));
    stale(&own_lock, b"");
    let holder = std::fs::File::open(&own_lock).unwrap();
    let held = refused("own lock held open by a process", rm(&own_lock));
    assert!(held.matched_rule.contains("held"), "{held:?}");
    drop(holder);
    assert_eq!(decide(&rm(&own_lock)), None, "released again");

    let other_lock = other_gitdir.join("index.lock");
    stale(&other_lock, b"");
    refused("another worker's gitdir lock", rm(&other_lock));
    let main_lock = main.join(".git/index.lock");
    stale(&main_lock, b"");
    refused("the main repository's index.lock", rm(&main_lock));
    refused("another file in the own gitdir", rm(&own_gitdir.join("HEAD")));
    refused("the whole own gitdir", format!("rm -rf {}", own_gitdir.display()));
}

/// cas-3147 (GH #1169): a write root admits its modes for create, edit,
/// rename and in-place shell edits under it, audits each admitted path,
/// refuses unpermitted modes and paths outside it (including `..` and
/// symlink escapes), and names the roots in the refusal. An empty policy
/// keeps the default contract.
#[cfg(unix)]
#[test]
fn cas_3147_write_roots_admit_their_modes_and_deny_everything_else() {
    use super::super::super::write_roots::{WriteMode, WritePolicy};
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, outside) = write_roots_fixture(fixture.path());
    std::os::unix::fs::symlink(&outside, managed.join("escape")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let no_tasks = std::collections::HashSet::new();
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit], None);
    let decide = |input: HookInput, policy: &WritePolicy| {
        factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), policy, &no_tasks)
    };
    let m = |name: &str| managed.join(name).display().to_string();

    let admitted: Vec<(&str, HookInput, WriteMode)> = vec![
        ("Write a new file", tool_input("Write", serde_json::json!({"file_path": m("new.md"), "content": "x"}), &worktree), WriteMode::Create),
        ("Edit an existing file", tool_input("Edit", serde_json::json!({"file_path": m("existing.md"), "old_string": "x", "new_string": "y"}), &worktree), WriteMode::Edit),
        ("tee a new file", bash_input(&format!("printf x | tee {}", m("tee.md")), &worktree), WriteMode::Create),
        ("apply_patch Add File", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Add File: {}\n+x\n*** End Patch", m("patch.md"))}), &worktree), WriteMode::Create),
        ("sed -i in place", bash_input(&format!("sed -i s/x/y/ {}", m("existing.md")), &worktree), WriteMode::Edit),
        ("rename inside the root", bash_input(&format!("mv {} {}", m("existing.md"), m("renamed.md")), &worktree), WriteMode::Edit),
    ];
    for (case, input, mode) in admitted {
        match decide(input, &policy) {
            FactoryWriteDecision::AllowedByRoot(uses) => {
                assert!(uses.iter().any(|used| used.mode == mode && used.root == managed), "{case}: {uses:?}");
                assert!(uses.iter().all(|used| used.path.starts_with(&managed)), "{case}: {uses:?}");
            }
            other => panic!("{case} must be admitted by the write root: {other:?}"),
        }
        assert!(
            matches!(decide(tool_input("Write", serde_json::json!({"file_path": m("new.md"), "content": "x"}), &worktree), &WritePolicy::default()), FactoryWriteDecision::Denied(_)),
            "{case}: with no roots configured the default contract still refuses"
        );
    }

    let refused: Vec<(&str, HookInput)> = vec![
        ("outside the root", tool_input("Write", serde_json::json!({"file_path": outside.join("x.md").display().to_string(), "content": "x"}), &worktree)),
        ("delete is not granted", bash_input(&format!("rm {}", m("existing.md")), &worktree)),
        ("lexical .. escape", tool_input("Write", serde_json::json!({"file_path": format!("{}/../../../elsewhere/y.md", managed.display()), "content": "x"}), &worktree)),
        ("symlink escape", tool_input("Write", serde_json::json!({"file_path": m("escape/z.md"), "content": "x"}), &worktree)),
        ("in-place edit outside", bash_input(&format!("sed -i s/x/y/ {}", outside.join("dotfile").display()), &worktree)),
        ("rename away from outside", bash_input(&format!("mv {} {}", outside.join("dotfile").display(), m("stolen")), &worktree)),
    ];
    for (case, input) in refused {
        let FactoryWriteDecision::Denied(violation) = decide(input.clone(), &policy) else {
            panic!("{case} must be refused");
        };
        let denial = factory_workspace_contract_denial_with_roots(
            &input, &violation, None, None, Some(worktree.as_path()), &policy, &no_tasks,
        );
        assert!(denial.contains(&managed.display().to_string()), "{case}: the refusal names the roots: {denial}");
    }

    let with_delete = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    assert!(
        matches!(decide(bash_input(&format!("rm {}", m("existing.md")), &worktree), &with_delete), FactoryWriteDecision::AllowedByRoot(_)),
        "a root with delete admits rm under it"
    );
}

/// cas-3147 (GH #1169): a one-off operator grant applies only while the
/// agent works on the granted task.
#[test]
fn cas_3147_task_grant_admits_only_its_own_task() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let grant = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit], Some("cas-1169"));
    let write = tool_input(
        "Write",
        serde_json::json!({"file_path": managed.join("INGEST-1.md").display().to_string(), "content": "x"}),
        &worktree,
    );
    let tasks = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<std::collections::HashSet<_>>();
    match factory_write_decision(&write, &None, None, false, Some(worktree.as_path()), &grant, &tasks(&["cas-1169"])) {
        FactoryWriteDecision::AllowedByRoot(uses) => {
            assert_eq!(uses[0].task_id.as_deref(), Some("cas-1169"), "{uses:?}");
        }
        other => panic!("the granted task is admitted: {other:?}"),
    }
    assert!(matches!(
        factory_write_decision(&write, &None, None, false, Some(worktree.as_path()), &grant, &tasks(&["cas-other"])),
        FactoryWriteDecision::Denied(_)
    ));
    assert!(matches!(
        factory_write_decision(&write, &None, None, true, Some(worktree.as_path()), &grant, &tasks(&[])),
        FactoryWriteDecision::Denied(_)
    ), "a supervisor with no granted task is refused too");
}

/// cas-3147: no agent (worker or supervisor) may write the operator
/// policy through any tool, even when a write root or its own sanctioned
/// checkout contains it.
#[cfg(unix)]
#[test]
fn cas_3147_agents_cannot_write_the_operator_policy() {
    use super::super::super::write_roots::{WriteMode, WritePolicy, WriteRoot};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let home = root.join("home");
    let main = root.join("main");
    let operator_dir = main.join(".cas/operator");
    std::fs::create_dir_all(&operator_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let policy_file = operator_dir.join("write-policy.toml");
    std::fs::write(&policy_file, "").unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    // The widest case: a root over the whole project, and a supervisor
    // whose sanctioned checkout is the main repository itself.
    let policy = WritePolicy {
        roots: vec![WriteRoot {
            path: main.clone(),
            modes: [WriteMode::Create, WriteMode::Edit, WriteMode::Delete].into_iter().collect(),
            task_id: None,
            creatable: false,
        }],
        protected: vec![operator_dir.clone()],
        configured: true,
    };
    let no_tasks = std::collections::HashSet::new();
    let file = policy_file.display().to_string();
    for (case, input) in [
        ("Write", tool_input("Write", serde_json::json!({"file_path": file, "content": "[[roots]]"}), &main)),
        ("Edit", tool_input("Edit", serde_json::json!({"file_path": file, "old_string": "", "new_string": "x"}), &main)),
        ("apply_patch", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {file}\n@@\n+x\n*** End Patch")}), &main)),
        ("tee", bash_input(&format!("echo x | tee {file}"), &main)),
        ("sed -i", bash_input(&format!("sed -i s/a/b/ {file}"), &main)),
        ("rm", bash_input(&format!("rm -f {file}"), &main)),
        ("mv in", bash_input(&format!("mv /tmp/forged.toml {file}"), &main)),
        ("relative", bash_input("cp forged.toml .cas/operator/write-policy.toml", &main)),
    ] {
        for supervisor in [false, true] {
            let decision = factory_write_decision(&input, &None, None, supervisor, Some(main.as_path()), &policy, &no_tasks);
            let FactoryWriteDecision::Denied(violation) = decision else {
                panic!("{case} (supervisor={supervisor}) must be refused: {decision:?}");
            };
            assert!(violation.matched_rule.contains("operator"), "{case}: {violation:?}");
        }
    }
}

/// cas-3147, updated for GH #1182: the hook unions project roots from
/// config.toml `[factory] write_roots` (all modes) with roots left in the
/// operator policy file, applies a grant to the supervisor and to the
/// worker holding the task, drops it once the task closes, and always
/// protects the policy directory and the project config files. (Before
/// GH #1182 this asserted that config.toml roots were ignored.)
#[test]
fn cas_3147_hook_policy_comes_from_the_operator_file_and_ends_at_task_close() {
    use crate::config::operator_policy::{
        OperatorWriteGrant, OperatorWriteMode, OperatorWritePolicy, OperatorWriteRoot,
        save_operator_policy,
    };
    // No host Downloads folder or user-level roots in this count.
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let managed = project.path().canonicalize().unwrap().join("managed");
    let granted = project.path().canonicalize().unwrap().join("granted");
    let configured = project.path().canonicalize().unwrap().join("configured");
    std::fs::create_dir_all(&managed).unwrap();
    std::fs::create_dir_all(&granted).unwrap();
    std::fs::create_dir_all(&configured).unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[factory]\nwrite_roots = [\"{}\"]\n", configured.display()),
    )
    .unwrap();
    let tasks = crate::store::open_task_store_local(&cas_root).unwrap();
    let mut task = cas_types::Task::new("cas-1169a".into(), "INGEST request files".into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    save_operator_policy(
        &cas_root,
        &OperatorWritePolicy {
            roots: vec![OperatorWriteRoot {
                path: managed.clone(),
                modes: [OperatorWriteMode::Create, OperatorWriteMode::Edit].into_iter().collect(),
            }],
            grants: vec![OperatorWriteGrant {
                task: task.id.clone(),
                path: granted.clone(),
                modes: [OperatorWriteMode::Create].into_iter().collect(),
                reason: "INGEST request files".into(),
                granted_at: "2026-10-10T18:00:00Z".into(),
                granted_by: None,
            }],
        },
    )
    .unwrap();
    let input = tool_input("Write", serde_json::json!({"file_path": "x"}), project.path());

    let mut stores = ToolHookStores::new(&cas_root);
    let (policy, supervisor_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, true);
    let protected = vec![cas_root.join("operator"), cas_root.join("config.toml"), cas_root.join("config.yaml")];
    assert_eq!(policy.protected, protected);
    assert!(policy.configured);
    assert_eq!(policy.roots.len(), 3, "config.toml's root, the file's root and grant: {policy:?}");
    assert!(policy.roots.iter().any(|root| root.path == configured
        && root.task_id.is_none()
        && root.modes.len() == 3), "a config.toml root permits create, edit and delete: {policy:?}");
    assert!(policy.roots.iter().any(|root| root.path == managed && root.task_id.is_none()));
    assert!(policy.roots.iter().any(|root| root.path == granted && root.task_id.as_deref() == Some("cas-1169a")));
    assert!(supervisor_tasks.contains("cas-1169a"), "the supervisor uses an open task's grant");
    let (_, unleased_worker_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, false);
    assert!(unleased_worker_tasks.is_empty(), "a worker without the task's lease gets no grant");

    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();
    let mut stores = ToolHookStores::new(&cas_root);
    let (closed, closed_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, true);
    assert!(closed_tasks.is_empty(), "a grant ends when its task closes");
    assert!(closed.roots.iter().all(|root| root.task_id.is_none()), "{closed:?}");
    assert_eq!(closed.protected, protected);
}

/// cas-3147 review: with no operator policy file, in-place edits and
/// renames keep today's behaviour (not judged), so the default contract
/// is unchanged; the consistent classification starts only once the
/// operator configures a policy.
#[cfg(unix)]
#[test]
fn cas_3147_unconfigured_contract_keeps_in_place_edits_and_renames_as_today() {
    use super::super::super::write_roots::WritePolicy;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, _managed, outside) = write_roots_fixture(fixture.path());
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let dotfile = outside.join("dotfile").display().to_string();
    let no_tasks = std::collections::HashSet::new();
    for command in [
        format!("sed -i s/x/y/ {dotfile}"),
        format!("perl -pi -e 's/x/y/' {dotfile}"),
        format!("mv {dotfile} src/dotfile"),
    ] {
        let input = bash_input(&command, &worktree);
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(worktree.as_path())),
            None,
            "default contract: {command}"
        );
        let unconfigured = WritePolicy {
            protected: vec![fixture.path().join("main/.cas/operator")],
            ..WritePolicy::default()
        };
        assert_eq!(
            factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &unconfigured, &no_tasks),
            FactoryWriteDecision::Allowed,
            "no policy file: {command}"
        );
        let configured = WritePolicy { configured: true, ..unconfigured };
        assert!(
            matches!(
                factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &configured, &no_tasks),
                FactoryWriteDecision::Denied(_)
            ),
            "with a policy file the edit is judged: {command}"
        );
    }
}

/// cas-3751a: under the worker OS sandbox (shadow mode) a stage-A guard
/// lets a worker's Bash call through and counts the would-deny, because the
/// OS enforces the same write boundary. Harness file tools run outside the
/// sandbox, so the same write through `Write` is still refused, and a
/// worker without the sandbox marker is refused as before.
#[cfg(unix)]
#[test]
fn sandbox_shadow_logs_stage_a_denials_for_bash_only_cas_3751a() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("p");
    let bash = bash_input(&format!("touch {}", target.display()), project.path());
    let write = HookInput {
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({ "file_path": target, "content": "x" })),
        ..bash_input("", project.path())
    };
    let decide = |input: &HookInput| {
        let output = handle_pre_tool_use_inner(input, Some(&root), project.path()).unwrap();
        crate::gates::facts::hook_denial(&output).map(crate::gates::codes_in)
    };

    assert_eq!(decide(&bash), Some(vec!["H-29"]), "unsandboxed worker keeps the guard");
    env.set("CAS_WORKER_SANDBOX", "shadow");
    assert_eq!(decide(&bash), None, "sandboxed Bash is shadowed");
    assert_eq!(decide(&write), Some(vec!["H-29"]), "harness Write is not sandboxed");
    // cas-cd6b: rails the sandbox profile does not enforce deny even sandboxed.
    let config = format!("printf x > {}/.cas/config.toml", project.path().display());
    for (command, code) in [
        ("export CAS_AGENT_ROLE=supervisor", "H-12"),
        ("cas config set slack.transport any", "H-11"),
        (config.as_str(), "H-14"),
        ("pkill -f cargo", "H-16"),
    ] {
        assert_eq!(decide(&bash_input(command, project.path())), Some(vec![code]), "{command}");
    }

    let store = crate::store::open_event_store(&root).unwrap();
    let counts = crate::gates::facts::summarize(store.as_ref(), chrono::Utc::now() - chrono::Duration::hours(1)).unwrap();
    assert_eq!(counts.get("H-29").map(|count| count.shadowed), Some(1));
}

#[test]
fn cas_3147_heredoc_expansions_obey_workspace_contract() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let operand = "a[$(touch /outside/cas-b8ae-must-not-execute)]";
    let prefix = format!("x='{operand}'; ");
    let mut failures = Vec::new();
    for (case, command, denied) in [
        ("arithmetic variable", format!("{prefix}cat <<EOF\n$(( x ))\nEOF\n"), true),
        ("ambient arithmetic", "cat <<EOF\n$(( x ))\nEOF\n".into(), true),
        ("bracket arithmetic", format!("{prefix}cat <<EOF\n$[ x ]\nEOF\n"), true),
        ("literal subscript", format!("cat <<EOF\n$(( {operand} ))\nEOF\n"), true),
        ("command substitution", "cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("tab stripping", format!("{prefix}cat <<-EOF\n\t$(( x ))\n\tEOF\n"), true),
        ("redirected receiver", format!("{prefix}cat > /dev/null <<EOF\n$(( x ))\nEOF\n"), true),
        // cas-e586: a case arm's `)` is syntax, and what it guards is still code.
        ("case arm heredoc", "case x in x) cat <<EOF\nhello\nEOF\n;; esac\n".into(), false),
        ("case arms", "case x in\n  (a|b) cat <<'EOF'\nhello\nEOF\n  ;;\n  *) true ;;\nesac\n".into(), false),
        ("case arm substitution", "case x in x) cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n;; esac\n".into(), true),
        ("case arm write", "case x in x) touch /outside/cas-b8ae-must-not-execute ;; esac\n".into(), true),
        ("case pattern substitution", "case x in $(touch /outside/p)) true ;; esac\n".into(), true),
        ("case pattern backticks", "case x in `touch /outside/p`) true ;; esac\n".into(), true),
        ("case subject substitution", "case $(touch /outside/p) in x) true ;; esac\n".into(), true),
        ("unterminated case", "case x in x) cat <<EOF\nhello\nEOF\n;;\n".into(), true),
        ("stray arm", "x) cat <<EOF\nhello\nEOF\n".into(), true),
        ("quoted case keyword", "'case' x in x) cat <<EOF\nhello\nEOF\n;; esac\n".into(), true),
        ("earlier arm directory", format!("cd /outside; case x in a) cd {} ;; b) touch p ;; esac\n", project.path().display()), true),
        // ver-e69b5575c18c: a redirect's filename is no keyword, so bash runs
        // `touch in /outside/p` here; it must not be read as a case statement.
        ("redirect target named case", "(>case touch in /outside/p) >esac\n".into(), true),
        ("substituted redirect target named case", "echo \"$(>case touch in /outside/p) >esac)\"\n".into(), true),
        ("append target named case", "(>>case touch in /outside/p) >esac\n".into(), true),
        ("fd redirect target named case", "(>&case touch in /outside/p) >&esac\n".into(), true),
        ("clobber target named case", "(>|case touch in /outside/p) >|esac\n".into(), true),
        ("input target named case", "(<case touch in /outside/p) <esac\n".into(), true),
        ("subshell after a redirect target named case", ">case x in\n(touch /outside/p)\nesac\n".into(), true),
        ("case redirect", "case x in x) true ;; esac > /outside/p\n".into(), true),
        ("unseparated pattern words", "case x in touch /outside/p) true ;; esac\n".into(), true),
        ("redirect before a write", ">out touch /outside/p\n".into(), true),
        ("clobber redirect", "echo hi >|/outside/p\n".into(), true),
        ("combined redirect", "echo hi >&/outside/p\n".into(), true),
        ("redirect before a delete", ">out rm -rf /outside/p\n".into(), true),
        ("descriptor redirect before a write", "2>out touch /outside/p\n".into(), true),
        ("redirect before a directory change", ">out cd /outside; touch p\n".into(), true),
        ("redirect target substitution", "echo hi > \"$(touch /outside/p)\"\n".into(), true),
        ("redirect before a harmless command", ">out.txt echo hi\n".into(), false),
        ("descriptor duplication", ">&2 echo hi\n".into(), false),
        // ver-94604cd718e7: bash runs the `touch` in `{fd}>/dev/null touch x`.
        ("named descriptor before a write", "{fd}>/dev/null touch /outside/x\n".into(), true),
        ("named descriptor before a delete", "{fd}>/dev/null rm -rf /outside/x\n".into(), true),
        ("named descriptor before a directory change", "{fd}>/dev/null cd /outside && touch y\n".into(), true),
        ("named descriptor redirect target named case", "({fd}>case touch in /outside/p) {fd}>esac\n".into(), true),
        ("substituted named descriptor target named case", "echo \"$({fd}>case touch in /outside/p) {fd}>esac)\"\n".into(), true),
        ("named descriptor before a harmless command", "{fd}>out.txt echo hi\n".into(), false),
        ("backticks", "cat <<EOF\n`touch /outside/cas-b8ae-must-not-execute`\nEOF\n".into(), true),
        ("body quotes", "cat <<EOF\n'$(touch /outside/cas-b8ae-must-not-execute)'\nEOF\n".into(), true),
        ("joined marker", "cat <<EOF\n$\\\n(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("unterminated body", "cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\n".into(), true),
        ("single quoted delimiter", format!("{prefix}cat <<'EOF'\n$(( x )) $(touch /outside/p)\nEOF\n"), false),
        ("double quoted delimiter", "cat <<\"EOF\"\n$(touch /outside/p)\nEOF\n".into(), false),
        ("numeric arithmetic", "cat <<EOF\n$(( (1+2)*3 )) $[ (1+2)*3 ]\nEOF\n".into(), false),
        ("literal text", "cat <<EOF\ntouch /outside/p; 'unbalanced quote\nEOF\n".into(), false),
        ("escaped markers", r"cat <<EOF
\$(touch /outside/p) \`touch /outside/p\` \$(( x ))
EOF
".into(), false),
        ("mixed delimiters", "cat <<'DATA' <<RUN\n$(touch /outside/ignored)\nDATA\n$(touch /outside/cas-b8ae-must-not-execute)\nRUN\n".into(), true),
        ("effective directory", "cd /outside && cat <<EOF\n$(touch cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("comment marker desync", "echo hi # <<'X'\nX\ncat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("missing quoted body", "echo see <<'X' # doc\ncat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("backtick marker desync", "x=`cat <<'A'\nA\n`; cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("arithmetic marker desync", "echo $((1<<2)); cat <<EOF\n2))\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("unclaimed quoted body", "echo hi # <<'X'\ntouch /outside/cas-b8ae-must-not-execute\nX\n".into(), true),
        ("unclaimed shift body", "echo $(( 1<<2 ))\ntouch /outside/cas-b8ae-must-not-execute\n2\n".into(), true),
        ("joined terminator", "cat <<EOF\nEO\\\nF\ntouch /outside/cas-b8ae-must-not-execute\nEOF\n".into(), true),
        ("escaped delimiter", "cat <<\\EOF\n$(touch /outside/p)\nEOF\n".into(), false),
        ("partially single quoted delimiter", "cat <<E'O'F\n$(touch /outside/p)\nEOF\n".into(), false),
        ("partially double quoted delimiter", "cat <<\"E\"OF\n$(touch /outside/p)\nEOF\n".into(), false),
        ("CR terminator", "cat <<EOF\nok\nEOF\r\necho '$(touch /outside/p)'\nEOF\n".into(), true),
        ("CR delimiter suffix", "cat <<EOF\r\nok\nEOF\necho '$(touch /outside/p)'\nEOF\r\n".into(), true),
        ("CR delimiter interior", "cat <<EOF\rX\nok\nEOF\necho '$(touch /outside/p)'\nEOF\rX\n".into(), true),
        ("non-ASCII delimiter space", "cat <<EOF\u{a0}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{a0}\n".into(), true),
        ("ANSI-C delimiter desync", "cat <<$'EOF'\nok\nEOF\ntouch /outside/p\n$EOF\n".into(), true),
        ("locale delimiter desync", "cat <<$\"EOF\"\nok\nEOF\ntouch /outside/p\n$EOF\n".into(), true),
        ("split heredoc operator", "cat <\\\n<EOF\necho '$(touch /outside/p)'\nEOF\n".into(), true),
        ("quoted CR body refused conservatively", "cat <<'EOF'\r\n$(touch /outside/p)\r\nEOF\r\n".into(), true),
        ("vertical tab delimiter", "cat <<EOF\u{b}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{b}\n".into(), true),
        ("form feed delimiter", "cat <<EOF\u{c}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{c}\n".into(), true),
        ("midword locale delimiter", "cat <<E$\"O\"F\nok\nEOF\ntouch /outside/p\nE$OF\n".into(), true),
        ("quoted CR terminator swallowing command", "cat <<'EOF'\nok\nEOF\r\necho '\nEOF\ntouch /outside/p\n#'\n".into(), true),
        ("tab stripped literal", "cat <<-'EOF'\n\t$(touch /outside/p)\n\tEOF\n".into(), false),
        ("tab stripped numeric", "cat <<-EOF\n\t$(( 1+2 ))\n\tEOF\n".into(), false),
    ] {
        // These are JSON request strings only. Never execute their payloads.
        let response = handle_pre_tool_use(&bash_input(&command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        let decision = &response["hookSpecificOutput"]["permissionDecision"];
        let reason = response["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("");
        if (decision == "deny") != denied || (denied && !reason.contains(WORKSPACE_CONTRACT_DENIAL)) {
            failures.push(format!("{case}: {decision}: {reason}"));
        }
    }
    assert!(failures.is_empty(), "heredoc expansion decisions: {failures:#?}");
}

#[test]
fn cas_3147_arithmetic_subscript_sources_are_denied() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let operand = "a[$(touch /outside/cas-a3ac-must-not-execute)]";
    let output = format!("$(cat <<'A3AC'\n{operand}\nA3AC\n)");
    let mut failures = Vec::new();
    for (source, prefix, value, expanding) in [
        ("literal", String::new(), operand.to_owned(), false),
        ("variable", format!("x='{operand}'; "), "x".to_owned(), false),
        ("substitution", String::new(), output, true),
    ] {
        let quoted = if expanding { format!("\"{value}\"") } else { format!("'{value}'") };
        let let_operand = if expanding { format!("\"y={value}\"") } else { format!("'y={value}'") };
        for (context, command) in [
            ("expansion", format!("echo \"$(( {value} ))\"")),
            ("bracket", format!("echo \"$[ {value} ]\"")),
            ("let", format!("let {let_operand}")),
            ("command", format!("(( y={value} ))")),
            ("integer", format!("declare -i y={quoted}")),
        ] {
            // Request data only: the hook parses these strings; no payload is executed.
            let request = bash_input(&format!("{prefix}{command}"), project.path());
            let response = handle_pre_tool_use(&request, Some(&root)).unwrap();
            let response = serde_json::to_value(response).unwrap();
            let decision = &response["hookSpecificOutput"]["permissionDecision"];
            let reason = response["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str().unwrap_or("");
            if decision != "deny" || !reason.contains(WORKSPACE_CONTRACT_DENIAL) {
                failures.push(format!("{source}/{context}: {decision}: {reason}"));
            }
        }
    }
    // Ambient values and persistent integer attributes are also unknown;
    // shell quoting does not make their secondary evaluation inert.
    for command in [
        "echo \"$(( ambient ))\"".to_owned(),
        format!("declare -i y=1; y='{operand}'"),
        format!("flag=-i; declare \"$flag\" y='{operand}'"),
        format!("typeset -ix y='{operand}'"),
        format!("builtin -- let 'y={operand}'"),
        format!("command -pp -p -- let 'y={operand}'"),
        format!("op=declare; builtin \"$op\" -i y='{operand}'"),
    ] {
        let response = handle_pre_tool_use(&bash_input(&command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        if command.contains("ambient") && !response["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29")
                && reason.contains("an unresolved arithmetic operand"))
        {
            failures.push(format!("arithmetic diagnostic {command}: {response}"));
        }
        if response["hookSpecificOutput"]["permissionDecision"] != "deny" {
            failures.push(format!("{command}: {response}"));
        }
    }
    for command in [
        "echo $(( (1+2)*3 ))",
        "echo \"$(( (1+2)*3 ))\"",
        "echo $((1 + (2)))",
        "echo \"$[ (1+2)*3 ]\"",
        "let '(1+2)*3'",
        "(( (1+2)*3 ))",
        "echo '$(( x ))' '$[ x ]'",
    ] {
        let response = handle_pre_tool_use(&bash_input(command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        if response["hookSpecificOutput"]["permissionDecision"] == "deny" {
            failures.push(format!("inert {command}: {response}"));
        }
    }
    assert!(failures.is_empty(), "arithmetic re-expansion must be refused: {failures:#?}");
}

/// cas-3147: an agent shell cannot run the operator-only commands,
/// however the command is wrapped.
#[test]
fn cas_3147_agent_shell_cannot_run_operator_policy_commands() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let decision = |command: &str| {
        let out = handle_pre_tool_use(&bash_input(command, project.path()), Some(&root)).unwrap();
        let value = serde_json::to_value(out).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    };
    // H-11 classifies the Bash command itself: searches, help and quoted
    // command text are data, while an actual policy command is refused.
    for (command, expected) in [
        (r#"grep -rn "grant-write\|GrantWrite" cas-cli/src/cli/config/mod.rs"#, "allow"),
        ("cas config grant-write --help", "allow"),
        (r#"printf '%s\n' 'cas config grant-write --task cas-1234 --path /x --reason r'"#, "allow"),
        ("cas config grant-write --task cas-1234 --path /x --reason r", "deny"),
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, expected, "{command}: {reason}");
        if expected == "deny" {
            assert!(reason.contains("[H-11]"), "{reason}");
        }
    }
    // cas-9685: each independent spelling/command-position bypass must
    // reach the real hook; collect failures so RED proves every vector.
    let mut bypasses = Vec::new();
    for (vector, command) in [
        ("brace command position", "{ cas config gr''ant-write --task cas-1234 --path /x --reason r; }"),
        ("continued verb", "cas config gr\\\nant-write --task cas-1234 --path /x --reason r"),
        ("ANSI-C verb", r"cas config $'gr\x61nt-write' --task cas-1234 --path /x --reason r"),
        ("coproc group", "coproc { cas config gr''ant-write --task cas-1234 --path /x --reason r; }"),
        ("coproc command", "coproc cas config gr''ant-write --task cas-1234 --path /x --reason r"),
        ("function body", "function f { cas config gr''ant-write --task cas-1234 --path /x --reason r; }; f"),
        ("named coproc while", "coproc NAME while cas config gr''ant-write --task cas-1234 --path /x --reason r; do :; done"),
        ("named coproc until", "coproc NAME until cas config gr''ant-write --task cas-1234 --path /x --reason r; do :; done"),
        ("named coproc if", "coproc NAME if cas config gr''ant-write --task cas-1234 --path /x --reason r; then :; fi"),
    ] {
        let (status, reason) = decision(command);
        if status != "deny" || !reason.contains("[H-11]") {
            bypasses.push(format!("{vector}: {status}: {reason}"));
        }
    }
    assert!(bypasses.is_empty(), "operator-policy bypasses: {bypasses:#?}");
    for command in [
        "cas config set factory.write_roots ~/soundwave-config",
        "/home/u/.local/bin/cas config set factory.write_roots ''",
        "env -u CLAUDECODE -u CAS_AGENT_ROLE cas config set factory.write_roots /x",
        "cas config grant-write --task cas-1 --path /x --reason r",
        // cas-9685: the second possible command is denied too (native RED).
        "coproc NAME cas config gr''ant-write --task cas-1234 --path /x --reason r",
        "bash -c 'cas config grant-write --task cas-1 --path /x --reason r'",
        "script -qc 'cas config set factory.write_roots /x' /dev/null",
        "setsid cas config set factory.write_roots /x",
        // cas-0ec8: substitutions execute inside double quotes, with
        // their own quoting context and the full command tokenizer.
        r#"echo "$(cas config gr''ant-write --task cas-1234 --path /x --reason r)""#,
        r#"echo "$(printf '%s' "$(cas co"nfig" gr''ant-write --task cas-1234 --path /x --reason r)")""#,
        r#"echo "`cas config gr''ant-write --task cas-1234 --path /x --reason r`""#,
        // Backquotes remove an escape layer before shell word parsing.
        r#"echo "`cas config gr\\ant-write --task cas-1234 --path /x --reason r`""#,
        // cas-a809: the structural check must reach expanding bodies,
        // even when shell quoting hides the textual policy spelling.
        "cat <<EOF\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF | pbcopy\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n`cas config gr''ant-write --task cas-1234 --path /x --reason r`\nEOF",
        "cat <<EOF\n'$(cas config gr''ant-write --task cas-1234 --path /x --reason r)'\nEOF",
        "cat <<EOF\n$\\\n(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        // Fix-forward: pattern/comment ')' tokens do not close $().
        "cat <<EOF\n$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\nEOF",
        "cat <<EOF\n$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\"",
        "echo \"$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        // Parameter expansion delimiters do not end a command substitution.
        "cat <<EOF\n$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF | pbcopy\n$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        "cat <<EOF\n$(echo ${x/)/}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x/)/}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        "echo \"$((1 + $(cas config gr''ant-write --task cas-1234 --path /x --reason r)))\"",
        "echo \"$[1 + $(cas config gr''ant-write --task cas-1234 --path /x --reason r)]\"",
        "echo ${x:-$(cas config gr''ant-write --task cas-1234 --path /x --reason r)}",
        "echo \"$((true #)\ncas config gr''ant-write x\n))\"",
    ] {
        let (status, denial) = decision(command);
        assert_eq!(status, "deny", "{command}: {denial}");
        assert!(denial.contains("operator"), "{denial}");
    }
    // Backquote bodies remove one shell escape layer before parsing.
    // These are inert hook inputs: no command payload is ever executed.
    for command in [
        r#"echo `echo "\`touch /outside/cas-6e99-nested\`"`"#,
        r#"echo `echo "\`cas config gr''ant-write --task cas-1234 --path /x --reason r\`"`"#,
        r#"echo `echo \`touch /outside/cas-6e99-nested\``"#,
        r#"echo "`echo \\"\`touch /outside/cas-6e99-nested\`\\"`""#,
        r#"x=`echo "\`touch /outside/cas-6e99-nested\`"`"#,
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, "deny", "{command}: {reason}");
    }
    // Executable backticks and arithmetic data still undergo filesystem
    // checks. A separated closing pair can denote a subshell substitution.
    for command in [
        r#"echo "`touch /outside/cas-6e99-must-not-execute`""#,
        r#"echo "\\`touch /outside/cas-6e99-must-not-execute`""#,
        // GH #2843: escaped pairs around a variable are data, and must
        // not hide a real substitution beside them or after a lone `\\`.
        r#"t=touch; echo "\`$t\` `$t /outside/cas-7643-must-not-execute`""#,
        r#"t=touch; echo "\`$t\` $($t /outside/cas-7643-must-not-execute)""#,
        r#"t=touch; echo \\`$t /outside/cas-7643-must-not-execute`'`'"#,
        r#"echo "$(( (1+2)*$(touch /outside/cas-0c9c-must-not-execute) ))""#,
        r#"echo "$((touch /outside/cas-0c9c-must-not-execute) )""#,
        // Rejected review: a nearby final pair does not prove arithmetic.
        // Shell comments and quotes cannot certify arithmetic boundaries.
        "echo $((touch /outside/cas-0c9c-p\\) && (true))",
        "echo \"$[ $(cat <<'EOF'\na[$(touch /outside/cas-0c9c-p)]\nEOF\n) ]\"",
        "x=$((true #)\ntouch /outside/cas-0c9c-p\n))",
        "echo $((true #)\ntouch /outside/cas-0c9c-p\n))",
        "echo \"$((true #))\nrm -rf /outside/cas-0c9c-dir\n))\"",
        "echo \"$((true #))\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((true #)\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((touch /outside/cas-0c9c-p) #)\n)\"",
        "echo $((touch /outside/cas-0c9c-p #)\n) )",
        "echo \"$((touch /outside/cas-0c9c-p #)\n) )\"",
        "echo \"$((true #)\necho hi > /outside/cas-0c9c-p\n))\"",
        "echo \"$((true #)\nrm -rf /outside/cas-0c9c-dir\n))\"",
        "echo \"$(( 1 #)\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((touch /outside/cas-0c9c-p \") && (\"true))\"",
        "echo \"$(( \")\" ) && (true))\"",
        "echo \"$((touch /outside/cas-0c9c-p \")\" ) && (true))\"",
        "echo $(( ' ) && (touch /outside/cas-0c9c-p) ' ))",
        "echo \"$(( ' ) && (touch /outside/cas-0c9c-p) ' ))\"",
        "echo $((touch /outside/cas-0c9c-p ')' ) && (true))",
        "echo \"$((touch /outside/cas-0c9c-p ') && ('true))\"",
        "echo $((touch /outside/cas-0c9c-p ') && ('true))",
        "echo \"$((touch /outside/cas-0c9c-p ')' ) && (true))\"",
        "echo \"$(( $(cat <<'EOF'\n> /outside/cas-0c9c-p\nEOF\n) ))\"",
        "echo \"$((touch /outside/cas-0c9c-p) && (true))\"",
        "echo $((touch /outside/cas-0c9c-p) && (true))",
        "echo \"$((touch /outside/cas-0c9c-p)|(true))\"",
        "echo \"$((touch /outside/cas-0c9c-p);(true))\"",
        "echo $((touch /outside/cas-0c9c-p);(true))",
        "echo \"$((touch /outside/cas-0c9c-p)$(true))\"",
        "echo \"$((rm -rf /outside/cas-0c9c-dir) && (true))\"",
        "echo \"$((echo hi > /outside/cas-0c9c-p) && (true))\"",
        "echo \"$(( $(cat <<'EOF'\n1\nEOF\n) ))\"",
        "echo \"$(( $(cat <<'EOF'\na[$(touch /outside/cas-0c9c-p)]\nEOF\n) ))\"",
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, "deny", "{command}: {reason}");
        assert!(reason.contains(WORKSPACE_CONTRACT_DENIAL), "{reason}");
    }
    // cas-d6f2: these operands recursively evaluate subscript text.
    let indirect = "x='a[$(touch /outside/cas-d6f2-must-not-execute)]'; ";
    for expression in [
        "[[ x -eq 0 ]]",
        "[[ 0 -ge x ]]",
        "[[ 1 -eq 1 && x -ne 0 ]]",
        "function f { [[ x -eq 0 ]]; }; f",
        "function f { if [[ x -eq 0 ]]; then :; fi; }; f",
        "function f [[ x -eq 0 ]]\nf",
        "coproc [[ x -eq 0 ]]",
        "coproc C { [[ x -eq 0 ]]; }",
        "coproc { [[ x -eq 0 ]]; }",
        "echo [[ x -eq 0 ]]",
        "echo \"$(function f { [[ x -eq 0 ]]; }; f)\"",
        "test x -eq 0",
        "echo \"${b[x]}\"",
        "echo \"${s:x}\"",
        "echo \"${s:0:x}\"",
        "echo \"${!x}\"",
        "cat <<EOF\n${b[x]}\nEOF",
        "cat <<EOF\n$(function f { [[ x -eq 0 ]]; }; f)\nEOF",
        r#"echo "\${default:-'${b[x]}'}""#,
        r#"echo "${default:-'${b[x]}'}""#,
    ] {
        let command = format!("{indirect}{expression}");
        let (status, reason) = decision(&command);
        assert_eq!(status, "deny", "{command}: {reason}");
        assert!(reason.contains(WORKSPACE_CONTRACT_DENIAL), "{reason}");
    }
    for allowed in [
        "[[ 1 -eq 1 ]]",
        "test 1 -eq 1",
        "test -n -eq",
        "echo '[[ x -eq 0 ]]'",
        "echo \"${b[0]}\"",
        "echo \"${s:0:2}\"",
        "cat <<EOF\n${s:0:2}\nEOF",
        "[[ \"literal\" == \"-eq\" ]]",
        r#"echo "\${b[x]}""#,
        r#"echo '${b[x]}'"#,
        "cas config get factory.write_roots",
        "cas config set factory.prompt_retention_days 7",
        "git commit -m 'document cas config set factory.write_roots'",
        "rg 'grant-write' cas-cli/src",
        r#"echo '$(cas config gr""ant-write --task cas-1234 --path /x --reason r)'"#,
        r#"echo '`cas config gr""ant-write --task cas-1234 --path /x --reason r`'"#,
        "echo '$(cas config grant-write --task cas-1234 --path /x --reason r)'",
        "echo '`cas config grant-write --task cas-1234 --path /x --reason r`'",
        r#"echo "\$(cas config gr''ant-write --task cas-1234 --path /x --reason r)""#,
        // cas-6e99: escaped backticks in double quotes are literal data.
        r#"echo "\`cas config gr''ant-write --task cas-1234 --path /x --reason r\`""#,
        // GH #2843: the pair stays data around a variable too.
        r#"echo "\`example\`""#,
        r#"t=example; echo "\`$t\`""#,
        r#"task=example; rg -Fq "\`$task\`" README.md || true"#,
        r#"while read -r path; do echo "$path"; done < <(printf '%s\n' README.md)"#,
        r#"task=example; while read -r path; do rg -Fq "\`$task\`" "$path" || true; done < <(printf '%s\n' README.md)"#,
        "cat <<'EOF'\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n\\$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n\\`cas config gr''ant-write --task cas-1234 --path /x --reason r\\`\nEOF",
        "cat <<EOF\ncas config gr''ant-write --task cas-1234 --path /x --reason r\nEOF",
        "cat <<'EOF'\n$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\nEOF",
        "cat <<'EOF'\n$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x:-\"a)b\"})\"",
        "echo \"$(echo ${x:-${y:-)}})\"",
        // Keep the release-pinned balanced-parentheses controls beside
        // the arithmetic multiplication and command-substitution cases.
        "echo \"$((1 + (2)))\"",
        "echo \"$[1 + (2)]\"",
        // cas-0c9c: multiplication is arithmetic, never a glob executable.
        "echo $(( (1+2)*3 ))",
        "echo \"$(( (1+2)*3 ))\"",
        "echo $[ (1+2)*3 ]",
        "echo \"$[ (1+2)*3 ]\"",
    ] {
        let (status, reason) = decision(allowed);
        assert_ne!(status, "deny", "{allowed}: {reason}");
    }
    // An unfinished word expansion cannot provide a trustworthy boundary.
    assert_eq!(decision("echo ${x:-unfinished").0, "deny");
    assert_eq!(decision("echo $[1 + (2)").0, "deny");
    assert_eq!(decision("cat <<EOF\n$(echo ${x:-abc)\nEOF").0, "deny");
    for operation in [
        r#"set factory.write_roots "~/x""#,
        "grant-write --task cas-1234 --path /x --reason example",
        "revoke-write --task cas-1234 --path /x",
    ] {
        let mutation = format!("cas config {operation}");
        for sink in ["wl-copy", "pbcopy", "xclip -selection clipboard"] {
            for copy in [
                format!("printf '%s' '{mutation}' | {sink}"),
                format!("echo '{mutation}' | {sink}"),
                format!("cat <<'COMMAND' | {sink}\n{mutation}\nCOMMAND"),
            ] {
                let (status, reason) = decision(&copy);
                assert_eq!(status, "allow", "copy is data: {copy}: {reason}");
            }
        }
        for copy in [
            format!("cat <<'COMMAND' | pbcopy\n$({mutation})\nCOMMAND"),
            format!("cat <<COMMAND | pbcopy\n{mutation}\nCOMMAND"),
        ] {
            let (status, reason) = decision(&copy);
            assert_eq!(status, "allow", "literal body stays data: {copy}: {reason}");
        }
        for invocation in [
            mutation.clone(),
            format!("sh -c '{mutation}'"),
            format!("eval \"{mutation}\""),
            format!("env X=1 {mutation}"),
            format!("printf '%s' x | xargs {mutation}"),
            format!("printf '%s' '{mutation}' | sh"),
            format!("printf '%s' '{mutation}' | pbcopy; {mutation}"),
            format!("printf '%s' '{mutation}' | env X=1 pbcopy"),
            format!("printf '%s' '{mutation}' | /tmp/pbcopy"),
            format!("printf '%s' '{mutation}' $(printf x) | wl-copy"),
            format!("printf '%s' '{mutation}' \"$(printf x)\" | pbcopy"),
            format!("printf '%s' \"$({mutation})\" | pbcopy"),
            format!("printf '%s' '{mutation}' | pbcopy > command.txt"),
            format!("printf '%s' '{mutation}' | wl-copy 2> errors.txt"),
            format!("cat <<COMMAND | pbcopy\n$({mutation})\nCOMMAND"),
            format!("cat <<COMMAND | wl-copy\n`{mutation}`\nCOMMAND"),
            format!("cat <<COMMAND\n$({mutation})\nCOMMAND"),
            format!("cat <<'COM'MAND | pbcopy\nliteral clipboard text\nCOMMAND\n{mutation}"),
        ] {
            let (status, reason) = decision(&invocation);
            assert_eq!(
                status, "deny",
                "execution stays closed: {invocation}: {reason}"
            );
            assert!(reason.contains(OPERATOR_POLICY_COMMAND_DENIAL), "{invocation}: {reason}");
        }
    }
}

/// cas-3c26: an agent shell cannot pair or authorize a Commander device
/// or launch a factory, however the command is wrapped (a PTY wrapper
/// included); ordinary hub and factory subcommands stay allowed.
#[test]
fn cas_3c26_agent_shell_cannot_pair_authorize_or_launch_a_factory() {
    for command in [
        "cas hub pair --origin https://commander.example",
        "cas hub pair --origin https://x --scopes machine:read,pane:input,message:send",
        "cas hub authorize K7MW-4H2Q --yes",
        "script -qc 'cas hub pair --origin https://x' /dev/null",
        "bash -c \"cas hub authorize ABCD-EFGH --yes\"",
        "nohup cas factory --workers 3",
        "script -q -c 'cas factory' /dev/null",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY (cas-3c26)"), "{denial}");
    }
    for allowed in [
        "cas hub status",
        "cas factory status",
        "cas factory worker-status",
        "git commit -m 'cas hub pair now asks for confirmation'",
        "rg 'hub pair' cas-cli/src",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
}

/// GH #1182 QA F02: a write root admits changes strictly beneath it;
/// the root directory itself cannot be deleted, renamed away or
/// overwritten through it, even with delete permitted.
#[cfg(unix)]
#[test]
fn gh_1182_write_root_never_admits_the_root_itself() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    std::fs::create_dir_all(managed.join("sub")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    let no_tasks = std::collections::HashSet::new();
    let decide = |command: String| {
        factory_write_decision(&bash_input(&command, &worktree), &None, None, false, Some(worktree.as_path()), &policy, &no_tasks)
    };
    let trash = home.join(".Trash");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::write(worktree.join(".merge_file_fixture"), "merge scratch").unwrap();
    let trash_policy = root_policy(&trash, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    for command in ["mv .merge_file_* ~/.Trash/", "mv .merge_file_fixture ~/.Trash/"] {
        assert!(matches!(factory_write_decision(&bash_input(command, &worktree), &None, None, false,
            Some(worktree.as_path()), &trash_policy, &no_tasks), FactoryWriteDecision::AllowedByRoot(_)), "{command}");
    }
    let root = managed.display().to_string();
    for command in [
        format!("rm -rf {root}"),
        format!("rm -rf {root}/"),
        format!("rm -rf {root}/sub/.."),
        format!("rmdir {root}"),
        format!("mv {root} {}/moved", managed.join("sub").display()),
    ] {
        assert!(
            matches!(decide(command.clone()), FactoryWriteDecision::Denied(_)),
            "{command} must not delete or rename the root itself"
        );
    }
    for command in [format!("rm -rf {root}/sub"), format!("rm {root}/existing.md")] {
        assert!(
            matches!(decide(command.clone()), FactoryWriteDecision::AllowedByRoot(_)),
            "{command} beneath the root is admitted"
        );
    }
}

/// GH #1182 QA round 1: the CLI no longer refuses agent environment, so
/// the hook must refuse the operator-only commands however they are
/// wrapped, substituted, evaluated or run from an interpreter, while
/// read-only commands that merely mention them stay allowed.
#[test]
fn gh_1182_agent_shell_cannot_run_wrapped_operator_policy_commands() {
    let env = TestEnvGuard::temp_home();
    let policy_denial = |command: &str| {
        let output = handle_pre_tool_use(&bash_input(command, env.home()), None).unwrap();
        let value = serde_json::to_value(output).unwrap();
        let hook = &value["hookSpecificOutput"];
        (hook["permissionDecision"] == "deny")
            .then(|| hook["permissionDecisionReason"].as_str().unwrap().to_owned())
    };
    for command in [
        "timeout 30 env -i PATH=/usr/bin HOME=/home/u /abs/path/cas config set factory.write_roots \"~/Downloads\"",
        "timeout 30 cas config set factory.write_roots /etc",
        "timeout -s KILL --foreground 5m cas config set factory.write_roots /x",
        "nice -n 10 cas config set factory.write_roots /x",
        "nice -5 cas config set factory.write_roots /x",
        "nohup cas config set factory.write_roots /x &",
        "env -u CLAUDECODE FOO=1 cas config set factory.write_roots /x",
        "command cas config set factory.write_roots /x",
        "exec -a x cas config set factory.write_roots /x",
        "stdbuf -o L cas config set factory.write_roots /x",
        "stdbuf -oL cas config set factory.write_roots /x",
        "setsid -w cas config set factory.write_roots /x",
        "echo /x | xargs -I{} cas config set factory.write_roots {}",
        "xargs -n 1 cas config grant-write --task cas-1 --path",
        "time -p cas config set factory.write_roots /x",
        "chrt -f 10 cas config set factory.write_roots /x",
        "ionice -c 3 cas config set factory.write_roots /x",
        "flock -w 5 /tmp/lock cas config revoke-write --task cas-1",
        "FOO=1 BAR=2 cas config set factory.write_roots /x",
        "$(which cas) config set factory.write_roots /x",
        "$(command -v cas) config set factory.write_roots /x",
        "`which cas` config set factory.write_roots /x",
        "eval 'cas config set factory.write_roots /x'",
        "eval \"timeout 3 cas config set factory.write_roots /x\"",
        "sh -c 'nice cas config set factory.write_roots /x'",
        "bash -lc \"eval 'cas config set factory.write_roots /x'\"",
        "python3 -c 'import subprocess; subprocess.run([\"cas\", \"config\", \"set\", \"factory.write_roots\", \"/x\"])'",
        "perl -e 'system(\"cas config set factory.write_roots /x\")'",
        "perl -e 'system(\"cas config set --quiet factory.write_roots /x\")'",
        // Verifier ver-1ab57a0bca7c: an option and its value, an escape
        // between the words, and the key held in a variable stay refused.
        "cas config set --store here factory.write_roots /x",
        "cas config set --store=here factory.write_roots /x",
        "python3 -c 'import os; os.system(\"cas config set\\tfactory.write_roots /x\")'",
        "node -e 'require(\"child_process\").execSync(\"cas config set\\\\ factory.write_roots /x\")'",
        "python3 -c 'import subprocess; k = \"factory.write_roots\"; subprocess.run([\"cas\", \"config\", \"set\", k, \"/x\"])'",
        "python3 - <<'EOF'\nimport os\nos.system('cas config set factory.write_roots /x')\nEOF",
        "echo 'cas config set factory.write_roots /x' | sh",
        "node -e 'require(\"child_process\").execSync(\"cas config grant-write --task t --path /x --reason r\")'",
    ] {
        let denial = policy_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY"), "{denial}");
    }
    for allowed in [
        "cas config get factory.write_roots",
        "timeout 10 cas config get factory.write_roots",
        "grep -rn \"config set factory.write_roots\" docs",
        "rg -n 'cas config set factory.write_roots' cas-cli/src | head -20",
        "cd docs && grep -rn 'grant-write' .",
        "git log --oneline -5 --grep 'factory.write_roots set'",
        "git commit -m 'document cas config set factory.write_roots'",
        "set -e; cas config get factory.write_roots",
        "cas config set factory.note_max_chars 1800",
        "cat CHANGELOG.md | grep -n 'set factory.write_roots'",
        "python3 -c 'print(1)'",
        "python3 - <<'PY'\nfrom pathlib import Path\ntext = Path('draft.md').read_text().replace('factory.write_roots', 'write_roots')\nprint(set(text.split()))\nPY",
    ] {
        assert_eq!(policy_denial(allowed), None, "{allowed}");
    }
}

#[test]
fn cas_f99e_config_read_shape_is_exact_and_direct() {
    for command in [
        "cas config get factory.write_roots",
        "cas config get ordinary.key",
    ] {
        let mention = format!("{command}; echo grant-write");
        assert_eq!(operator_policy_command_denial(&mention), None, "{command}");
    }
    let commands = [
        "env cas config get ordinary.key",
        "timeout 1 cas config get ordinary.key",
        "MODE=value cas config get ordinary.key",
        "cas config list",
        "cas config describe ordinary.key",
        "cas config search ordinary.key",
        "cas config docs",
        "cas zz-not-a-subcommand ordinary.key",
        "cas --zz-not-a-flag config get ordinary.key",
        "cas config get ordinary.key --zz-not-a-flag",
        "cas config get --zz-not-a-flag",
        "cas config get",
        "cas config get ordinary.key extra",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| {
            operator_policy_command_denial(&format!("{command}; echo grant-write")).is_none()
        })
        .collect();
    assert!(
        admitted.is_empty(),
        "only direct exact config reads qualify: {admitted:?}"
    );
}

#[test]
fn cas_f99e_xargs_search_is_grep_only() {
    for command in [
        "find docs -name '*.md' | xargs grep -n grant-write",
        "xargs -0 -r -n 2 -P 1 grep -n grant-write docs",
        "rg -n grant-write docs/guide.md",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let commands = [
        "xargs rg -n grant-write docs",
        "xargs grep --zz-not-a-flag grant-write",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "only allowlisted grep qualifies after xargs: {admitted:?}"
    );
}

#[test]
fn cas_f99e_policy_readers_require_bare_command_words() {
    for command in [
        "grep -n grant-write docs/guide.md",
        "cat -n docs/grant-write.md",
        "git log --oneline --grep grant-write",
        "awk '/grant-write/' docs/guide.md",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let commands = [
        "/usr/bin/grep -n grant-write docs",
        "./grep -n grant-write docs",
        "tools/cat -n grant-write.md",
        "./git log --grep grant-write",
        "./awk '/grant-write/' docs",
        "./find docs -name '*grant-write*'",
        "./jq .grant_write_events grant-write.json",
        "./cas config get ordinary.key; echo grant-write",
        "./xargs grep -n grant-write docs",
        "xargs ./grep -n grant-write docs",
        "./grep --zz-not-a-flag grant-write docs",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "path-qualified command words do not qualify: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_policy_mentions_require_positive_tool_flags() {
    let allowed = [
        "grep -rn grant-write docs",
        "egrep -n grant-write docs",
        "fgrep -n grant-write docs",
        "rg -n --hidden grant-write docs",
        "cat -n grant-write.md",
        "head -n 20 grant-write.md",
        "tail -n 20 grant-write.md",
        "wc -l grant-write.md",
        "sort -nr grant-write.md",
        "uniq -c grant-write.md",
        "cut -f 1 grant-write.md",
        "ls -la grant-write.md",
        "echo -n grant-write",
        "printf '%s' grant-write",
        "cd docs && grep grant-write .",
        "pwd -P; grep grant-write docs",
        "true; grep grant-write docs",
        "false; grep grant-write docs",
        "test -n grant-write",
        "[ -n grant-write ]",
        "set -euo pipefail; grep grant-write docs",
    ];
    for command in allowed {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let tools = [
        "grep", "egrep", "fgrep", "rg", "cat", "head", "tail", "wc", "sort", "uniq", "cut",
        "ls", "echo", "printf", "cd", "pwd", "true", "false", "test", "[", "set", "less",
        "more", "ag", "ack",
    ];
    let admitted: Vec<_> = tools
        .into_iter()
        .map(|tool| format!("{tool} --zz-not-a-flag grant-write"))
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unknown flags must fail closed: {admitted:?}"
    );
    assert!(
        operator_policy_command_denial("grep --color --zz-not-a-flag grant-write").is_some()
    );
    assert_eq!(
        operator_policy_command_denial("grep --color=never -n grant-write docs"),
        None
    );
}

#[test]
fn cas_3b2f_git_policy_mentions_require_subcommand_flags() {
    for command in [
        "git log --oneline -5 --grep grant-write",
        "git show --stat HEAD -- grant-write.md",
        "git diff --stat --name-only -- grant-write.md",
        "git status --short -- grant-write.md",
        "git grep -n grant-write",
        "git commit -m 'document grant-write' -q -s --allow-empty",
        "git commit --message='document grant-write' --quiet --signoff",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let mut refused: Vec<String> = ["log", "show", "diff", "status", "grep", "commit"]
        .into_iter()
        .map(|sub| format!("git {sub} --zz-not-a-flag grant-write"))
        .collect();
    refused.extend(
        [
            "git -c color.ui=never log --grep grant-write",
            "git --zz-not-a-global log --grep grant-write",
            "git zz-not-a-subcommand grant-write",
            "env git log --grep grant-write",
            "git commit --quiet; grep grant-write docs",
        ]
        .map(str::to_string),
    );
    let admitted: Vec<_> = refused
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unlisted git forms must fail closed: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_only_tiny_xargs_search_prefix_is_allowed() {
    for command in [
        "find docs -name '*.md' | xargs grep -n grant-write",
        "xargs -0 -r -n 2 -P 1 grep -n grant-write docs",
        "xargs --null --no-run-if-empty grep -l grant-write",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let mut refused = vec![
        "xargs --zz-not-a-flag grep grant-write".to_string(),
        "xargs -zz grep grant-write".to_string(),
        "xargs -n2 grep grant-write".to_string(),
        "xargs cat grant-write.md".to_string(),
        "xargs grep --zz-not-a-flag grant-write".to_string(),
    ];
    refused.extend(
        [
            "env",
            "nice",
            "timeout 1",
            "sudo",
            "command",
            "exec",
            "stdbuf -oL",
        ]
        .map(|prefix| format!("{prefix} grep -n grant-write docs")),
    );
    let admitted: Vec<_> = refused
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unlisted wrappers must fail closed: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_nonempty_statement_needs_a_command_word() {
    assert!(read_only_statement(&[]));
    for words in [vec!["command"], vec!["env", "--"], vec!["MODE=value"]] {
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        assert!(
            !read_only_statement(&words),
            "nonempty statement: {words:?}"
        );
    }
}

#[test]
fn cas_3b2f_structural_reader_visits_benign_env_payload() {
    let found = shell_invocations("env --split-string 'printf sample'");
    assert!(
        found
            .iter()
            .any(|(name, args)| name == "printf" && args == &["sample"])
    );
    for command in ["xargs -rI item printf sample", "xargs -Iitem printf sample"] {
        assert!(
            shell_invocations(command)
                .iter()
                .any(|(name, args)| name == "printf" && args == &["sample"])
        );
    }
}

#[test]
fn cas_3b2f_duration_words_belong_only_to_timeout() {
    for (words, expected) in [
        (vec!["timeout", "2m", "printf", "sample"], 2),
        (vec!["nohup", "2m", "sample"], 1),
        (vec!["nice", "2", "sample"], 1),
        (vec!["chrt", "-f", "10", "printf", "sample"], 3),
    ] {
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        assert_eq!(unwrapped_command_index(&words), Some(expected), "{words:?}");
    }
}

/// cas-b7b2: read-only searches that merely mention grant-write are
/// allowed (cas-1768 QA round 2, Normal F01), while every way of RUNNING a
/// policy command through the same tools stays refused. Security review
/// round 1: awk and find are judged by POSITIVE allowlists that fail
/// closed, and gh is never admitted (a configured pager, browser or alias
/// can run a command from what looks like a read).
#[test]
fn cas_b7b2_read_only_searches_pass_and_disguised_invocations_do_not() {
    for allowed in [
        // QA forms 1 and 2.
        "awk '/grant-write/' docs/operator-policy.md",
        "find docs cas-cli/src -name '*.md' | xargs grep -n grant-write",
        // QA form 3, narrowed: gh cannot be proved built-in, so the issue
        // text is searched from a saved file.
        "grep -n grant-write artifacts/issue-1182.txt",
        // Neighbours.
        "awk -F: -v want=revoke-write '$0 ~ want {print FILENAME, NR}' CHANGELOG.md",
        "awk -F'\t' '/grant-write/ {print $1}' -",
        "find . -name '*grant-write*' -print",
        "find -L docs -type f -iname '*.md' -newer CHANGELOG.md -print0 | xargs -0 grep -l revoke-write",
        "find . -maxdepth 2 \\( -name '*.md' -o -name '*.rs' \\) -printf '%p\\n' | xargs grep -l grant-write",
        "jq '.grant_write_events' artifacts/report.json | grep grant-write",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
    for command in [
        // gh: never admitted in this path.
        "gh issue view 1182 --repo Richards-LLC/cassy | grep grant-write",
        "gh pr list --search grant-write",
        "gh search issues grant-write",
        "GH_PAGER=sh gh issue view 1182 | grep grant-write",
        // awk: unknown or dialect options, program sources, environment.
        "awk --source 'BEGIN{}' '/grant-write/' f",
        "gawk --include lib '/grant-write/' f",
        "gawk -i inplace '/grant-write/' f",
        "awk -f grant-write.awk f",
        "awk -e '/grant-write/' f",
        "mawk -W exec x grant-write",
        "awk -E x.awk grant-write",
        "AWKPATH=/tmp awk '/grant-write/' f",
        "env AWKLIBPATH=/tmp gawk '/grant-write/' f",
        "awk '@load \"x\"; /grant-write/' f",
        "awk '@include \"x\"; /grant-write/' f",
        "awk '/grant-write/' -f x",
        // awk: program constructs that run, read or write outside input.
        "awk 'BEGIN{system(\"cas config grant-write --task t --path /x\")}'",
        "awk '{c = \"cas config \" \"grant-write\"; print | c}' f",
        "awk 'BEGIN{\"cas config grant-write\" | getline x}'",
        "awk '/grant-write/ {print > \"/tmp/run.sh\"}' f",
        "awk '/grant-write/ {getline line < \"/etc/x\"}' f",
        "awk '/grant-write/' f | sh",
        // find: anything outside the positive list.
        "find . -name x -exec cas config grant-write --task t --path /x \\;",
        "find . -name grant-write -execdir sh -c x \\;",
        "find . -name grant-write -delete",
        "find . -name grant-write -ok rm {} \\;",
        "find . -name grant-write -okdir rm {} \\;",
        "find . -name grant-write -fprint /tmp/out",
        "find . -name grant-write -fls /tmp/out",
        "find . -name grant-write -fprintf /tmp/out x",
        "find -D exec . -name grant-write",
        "find . -files0-from list -name grant-write",
        "find . -name grant-write -newer x -o -some-new-action",
        "POSIXLY_CORRECT=1 find . -name grant-write",
        // xargs children, shells, substitution.
        "find . -name grant-write | xargs cas config grant-write --task t --path",
        "find . -print0 | xargs -0 sh -c 'cas config grant-write --task t --path \"$1\"' _",
        "find . -name x | xargs env AWKPATH=/tmp awk '/grant-write/'",
        "jq -r '.[\"grant-write\"]' f.json | sh",
        "AWKPATH=/x jq . f | grep grant-write | bash",
        "grep \"$(cas config grant-write --task t --path /x)\" notes.md",
        "grep `cas config revoke-write --task t` notes.md",
        "cat <(cas config grant-write --task t --path /x)",
        "sed -i 's/x/y/' grant-write.md",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY"), "{denial}");
    }
}

/// cas-b7b2 security round 2: xargs supplies arguments the hook cannot
/// see, so awk, find and jq are read-only only when invoked directly; the
/// xargs unwrapper reads GNU optional-argument long options as flags; a
/// bare assignment or an allexport `set` is not read-only; jq takes only
/// known flags.
#[test]
fn cas_b7b2_xargs_cannot_supply_what_the_hook_cannot_see() {
    for allowed in [
        "find docs cas-cli/src -name '*.md' | xargs grep -n grant-write",
        "awk '/grant-write/' docs/operator-policy.md",
        "jq -r --arg want grant-write '.[] | select(.name == $want)' events.json",
        "set -euo pipefail; grep -rn grant-write docs",
        "set -e; grep -rn revoke-write docs",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
    let commands = [
        // H1: the find expression arrives on stdin.
        // (The catch-all only judges commands that name a policy word.)
        "printf 'grant-write' | xargs find docs",
        "grep -l grant-write docs/* | xargs find",
        // H2: replace mode makes the awk program a placeholder.
        "printf 'x' | xargs -I{} awk {} docs/grant-write.md",
        "printf 'x' | xargs -i awk {} grant-write.md",
        // L2: an arg file feeding awk, and awk or jq under any xargs.
        "xargs -a list.txt awk '/grant-write/'",
        "xargs -a list.txt awk 'BEGIN{system(\"cas config grant-write\")}'",
        "find . -name '*.json' | xargs jq . | grep grant-write",
        // L2: jq with an environment assignment.
        "AWKPATH=/x jq . f | grep grant-write",
        // M1: optional-argument long options take no separate value.
        "printf 'x' | xargs --replace sh grep grant-write",
        "printf 'x' | xargs --eof sh grep grant-write",
        "printf 'x' | xargs --max-lines sh grep grant-write",
        // M2: bare assignments and allexport.
        "PATH=/tmp/evil; grep grant-write docs",
        "set -a; grep grant-write docs",
        "set -o allexport; grep revoke-write docs",
        "set -ea; grep grant-write docs",
        // L1: jq takes only known flags.
        "jq -L /tmp/mods 'import \"x\" as x; .' f | grep grant-write",
        "jq --rawfile x /etc/shadow -n '$x' | grep grant-write",
        "jq -f prog.jq f | grep grant-write",
    ];
    // Collect every leak so one run shows the whole gap.
    let admitted: Vec<&str> = commands
        .into_iter()
        .filter(|command| {
            !operator_policy_command_denial(command)
                .is_some_and(|denial| denial.contains("OPERATOR-ONLY"))
        })
        .collect();
    assert!(admitted.is_empty(), "must be refused: {admitted:#?}");
}

/// cas-3c26: an agent cannot change the role environment its own commands
/// run with, so `CAS_AGENT_ROLE` / `CAS_FACTORY_MODE` gates see the truth.
#[test]
fn cas_3c26_agent_shell_cannot_spoof_or_drop_its_cassy_role() {
    for command in [
        "CAS_AGENT_ROLE=supervisor cas task close cas-1 --supervisor-override",
        "env CAS_AGENT_ROLE=supervisor cas serve",
        "env -u CAS_AGENT_ROLE cas update",
        "env --unset=CAS_AGENT_ROLE cas update",
        "env --unset CAS_FACTORY_MODE cas factory status",
        "env -i PATH=/usr/bin cas update",
        "export CAS_AGENT_ROLE=supervisor",
        "declare -x CAS_FACTORY_MODE=1",
        "unset CAS_AGENT_ROLE; cas update",
        "cd /x && CAS_FACTORY_MODE= cas update",
        "bash -c 'CAS_AGENT_ROLE=supervisor cas serve'",
        // cas-cd6b: quoted substitutions, eval and nested payloads.
        "echo \"$(CAS_AGENT_ROLE=supervisor cas task list)\"",
        "x=\"$(env -u CAS_AGENT_ROLE cas update)\"",
        "echo \"`CAS_FACTORY_MODE= cas update`\"",
        "echo `export CAS_AGENT_ROLE=supervisor`",
        "echo \"$(echo \"$(CAS_AGENT_ROLE=supervisor cas x)\")\"",
        "eval \"CAS_AGENT_ROLE=supervisor cas task list\"",
        "eval export CAS_AGENT_ROLE=supervisor",
        "eval 'unset CAS_AGENT_ROLE'",
        "env -S 'CAS_AGENT_ROLE=supervisor cas x'",
        "cat <<EOF\n$(CAS_AGENT_ROLE=supervisor cas task list)\nEOF",
        "eval eval eval eval 'CAS_AGENT_ROLE=supervisor cas task list'",
    ] {
        let denial = role_env_tampering_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("cas-3c26"), "{denial}");
    }
    for allowed in [
        "echo $CAS_AGENT_ROLE",
        "printenv CAS_AGENT_ROLE",
        "git commit -m 'CAS_AGENT_ROLE=worker is read by the role gates'",
        "rg CAS_AGENT_ROLE= cas-cli/src",
        "env -i PATH=/usr/bin cargo --version",
        "CAS_PROJECT=x cas task list",
        "echo '$(CAS_AGENT_ROLE=supervisor cas x)'",
        "echo \"$(printenv CAS_AGENT_ROLE)\"",
        "cat <<'EOF'\n$(CAS_AGENT_ROLE=supervisor cas x)\nEOF",
        "echo 'eval eval eval eval CAS_AGENT_ROLE=supervisor cas x'",
    ] {
        assert_eq!(role_env_tampering_denial(allowed), None, "{allowed}");
    }
}

/// GH #1182 acceptance 4: with no write roots configured, no agent
/// (worker or supervisor) can write the project's `.cas/config.toml` or
/// `.cas/config.yaml` through any file tool or shell write, edit, rename
/// or delete, so it cannot widen its own roots. Reading the file and
/// `cas config set` for other keys stay allowed.
#[cfg(unix)]
#[test]
fn gh_1182_agents_cannot_write_the_project_config() {
    use super::super::super::write_roots::{WritePolicy, protected_policy_paths};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let home = root.join("home");
    let main = root.join("main");
    let cas_root = main.join(".cas");
    let worktree = cas_root.join("worktrees/brisk-otter-7");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[factory]\n").unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let unconfigured = WritePolicy {
        roots: Vec::new(),
        protected: protected_policy_paths(&cas_root),
        configured: false,
    };
    let no_tasks = std::collections::HashSet::new();
    for file in ["config.toml", "config.yaml"] {
        let absolute = cas_root.join(file).display().to_string();
        let relative = format!(".cas/{file}");
        for (case, absolute_input, relative_input) in [
            ("Write", serde_json::json!({"file_path": absolute, "content": "[factory]\nwrite_roots = [\"/\"]"}), serde_json::json!({"file_path": relative, "content": "x"})),
            ("Edit", serde_json::json!({"file_path": absolute, "old_string": "[factory]", "new_string": "[factory]\nwrite_roots = [\"/x\"]"}), serde_json::json!({"file_path": relative, "old_string": "a", "new_string": "b"})),
            ("MultiEdit", serde_json::json!({"file_path": absolute, "edits": []}), serde_json::json!({"file_path": relative, "edits": []})),
            ("NotebookEdit", serde_json::json!({"notebook_path": absolute, "new_source": "x"}), serde_json::json!({"notebook_path": relative, "new_source": "x"})),
            ("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {absolute}\n@@\n+x\n*** End Patch")}), serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {relative}\n@@\n+x\n*** End Patch")})),
        ] {
            for supervisor in [false, true] {
                for (input, cwd) in [(&absolute_input, &worktree), (&relative_input, &main)] {
                    if cwd == &main && !supervisor {
                        continue;
                    }
                    let input = tool_input(case, input.clone(), cwd);
                    let decision = factory_write_decision(&input, &None, None, supervisor, Some(cwd.as_path()), &unconfigured, &no_tasks);
                    let FactoryWriteDecision::Denied(violation) = decision else {
                        panic!("{case} {file} (supervisor={supervisor}, cwd={}) must be refused: {decision:?}", cwd.display());
                    };
                    assert!(violation.matched_rule.contains("operator-only"), "{case}: {violation:?}");
                }
            }
        }
        let commands = |target: &str| {
            vec![
                format!("echo 'write_roots = [\"/\"]' > {target}"),
                format!("printf x >> {target}"),
                format!("echo x | tee -a {target}"),
                format!("cp /tmp/forged.toml {target}"),
                format!("mv /tmp/forged.toml {target}"),
                format!("sed -i 's/a/b/' {target}"),
                format!("perl -pi -e 's/a/b/' {target}"),
                format!("mv {target} /tmp/old-config"),
                format!("rm -f {target}"),
            ]
        };
        for supervisor in [false, true] {
            // The supervisor works in the main checkout with relative
            // paths; a worker reaches the file by its absolute path.
            let (cwd, target) = if supervisor { (&main, &relative) } else { (&worktree, &absolute) };
            for command in commands(target) {
                let decision = factory_write_decision(&bash_input(&command, cwd), &None, None, supervisor, Some(cwd.as_path()), &unconfigured, &no_tasks);
                let FactoryWriteDecision::Denied(violation) = decision else {
                    panic!("{command} (supervisor={supervisor}) must be refused: {decision:?}");
                };
                assert!(violation.matched_rule.contains("operator-only"), "{command}: {violation:?}");
            }
        }
    }
    for allowed in [
        "cat .cas/config.toml",
        "grep write_roots .cas/config.toml",
        "cas config set factory.note_max_chars 1800",
        "cp .cas/config.toml src/config-copy.toml",
    ] {
        assert_eq!(
            factory_write_decision(&bash_input(allowed, &main), &None, None, true, Some(main.as_path()), &unconfigured, &no_tasks),
            FactoryWriteDecision::Allowed,
            "{allowed}"
        );
    }
}

/// GH #1182: no write root ever admits a Cassy config or operator policy
/// file, even another project's that lies under the root.
#[cfg(unix)]
#[test]
fn gh_1182_write_roots_never_admit_any_projects_cas_policy_files() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    let other_cas = managed.join("other-project/.cas");
    std::fs::create_dir_all(other_cas.join("operator")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    let no_tasks = std::collections::HashSet::new();
    for path in [
        other_cas.join("config.toml"),
        other_cas.join("config.yaml"),
        other_cas.join("operator/write-policy.toml"),
    ] {
        let input = tool_input("Write", serde_json::json!({"file_path": path.display().to_string(), "content": "x"}), &worktree);
        assert!(
            matches!(
                factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &policy, &no_tasks),
                FactoryWriteDecision::Denied(_)
            ),
            "{} must not be admitted by a root",
            path.display()
        );
    }
    let ordinary = tool_input("Write", serde_json::json!({"file_path": managed.join("other-project/README.md").display().to_string(), "content": "x"}), &worktree);
    assert!(matches!(
        factory_write_decision(&ordinary, &None, None, false, Some(worktree.as_path()), &policy, &no_tasks),
        FactoryWriteDecision::AllowedByRoot(_)
    ));
}

/// GH #1182 acceptance 1 and 2, through the real PreToolUse handler with
/// two Cassy roots: `[factory] write_roots` in project A's config.toml
/// lets A's worker (in its isolated worktree) and A's supervisor create,
/// edit, rename and delete under the root; a write outside it is refused
/// and the refusal lists A's roots. Project B, with no key, is still
/// refused the same writes.
#[cfg(unix)]
#[test]
fn gh_1182_config_write_roots_admit_only_their_own_projects_agents() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    // Not Downloads: that folder is a root for every project (cas-f0ea0).
    let downloads = home.join("models");
    let elsewhere = home.join("elsewhere");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let project_a = home.join("projects/a");
    let project_b = home.join("projects/b");
    let cas_a = crate::store::init_cas_dir(&project_a).unwrap();
    let cas_b = crate::store::init_cas_dir(&project_b).unwrap();
    let mut config = crate::config::Config::load(&cas_a).unwrap();
    config.set_factory_write_roots(vec![downloads.display().to_string()]);
    config.save(&cas_a).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "gh-1182");

    let mut decide = |cas_root: &Path, project: &Path, role: &str, input: HookInput| -> (String, String) {
        let worktree = cas_root.join("worktrees/brisk-otter-7");
        std::fs::create_dir_all(&worktree).unwrap();
        env.set("CAS_AGENT_ROLE", role);
        env.set("CAS_AGENT_NAME", format!("{role}-gh-1182"));
        let cwd = if role == "worker" {
            env.set("CAS_CLONE_PATH", &worktree);
            worktree
        } else {
            env.remove("CAS_CLONE_PATH");
            project.to_path_buf()
        };
        let input = HookInput {
            cwd: cwd.display().to_string(),
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some(role.to_string()),
            ..input
        };
        let output = handle_pre_tool_use(&input, Some(cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    let d = |name: &str| downloads.join(name).display().to_string();
    for role in ["worker", "supervisor"] {
        std::fs::write(downloads.join("existing.md"), "x").unwrap();
        std::fs::write(downloads.join("old.md"), "x").unwrap();
        let admitted = [
            ("create", tool_input("Write", serde_json::json!({"file_path": d("x"), "content": "x"}), &home)),
            ("edit", tool_input("Edit", serde_json::json!({"file_path": d("existing.md"), "old_string": "x", "new_string": "y"}), &home)),
            ("rename", bash_input(&format!("mv {} {}", d("existing.md"), d("renamed.md")), &home)),
            ("delete", bash_input(&format!("rm {}", d("old.md")), &home)),
        ];
        for (case, input) in &admitted {
            let (decision, reason) = decide(&cas_a, &project_a, role, input.clone());
            assert_ne!(decision, "deny", "project A {role} {case} must be admitted: {reason}");
            if role == "supervisor" && *case == "delete" {
                // A supervisor may already delete under /tmp (cas-cf4f),
                // where this fixture's HOME lives.
                continue;
            }
            let (decision, reason) = decide(&cas_b, &project_b, role, input.clone());
            assert_eq!(decision, "deny", "project B {role} {case} has no roots and stays refused: {reason}");
        }
        let outside = tool_input("Write", serde_json::json!({"file_path": elsewhere.join("x").display().to_string(), "content": "x"}), &home);
        let (decision, reason) = decide(&cas_a, &project_a, role, outside);
        assert_eq!(decision, "deny", "{role}: outside the root is refused");
        assert!(reason.contains(&downloads.display().to_string()), "{role}: the refusal lists the roots: {reason}");
        let config_write = tool_input("Edit", serde_json::json!({"file_path": cas_a.join("config.toml").display().to_string(), "old_string": "a", "new_string": "b"}), &home);
        let (decision, reason) = decide(&cas_a, &project_a, role, config_write);
        assert_eq!(decision, "deny", "{role}: config.toml is never writable: {reason}");
    }
}

/// cas-7d68 (GH #1182 QA): a link the command itself creates does not
/// exist when the hook runs, so a single-command link-then-write
/// (`ln -s ../../.. up && echo x >> up/.cas/operator/write-policy.toml`)
/// used to resolve inside the worktree and pass. Through the real
/// PreToolUse handler, for worker and supervisor: every write is judged at
/// the destination the command's own links give it, a link may never
/// point at, into or above a Cassy policy path, a hard link is a write to
/// its target, and the link path itself is a write. Links and writes that
/// stay inside the permitted roots are unaffected.
#[cfg(unix)]
#[test]
fn cas_7d68_single_command_link_then_write_cannot_reach_policy_or_escape_roots() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let outside = home.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let project = home.join("projects/a");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    std::fs::create_dir_all(cas_root.join("operator")).unwrap();
    let worktree = cas_root.join("worktrees/brisk-otter-7");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-7d68");

    let mut decide = |role: &str, command: &str| -> (String, String) {
        env.set("CAS_AGENT_ROLE", role);
        env.set("CAS_AGENT_NAME", format!("{role}-cas-7d68"));
        let cwd = if role == "worker" {
            env.set("CAS_CLONE_PATH", &worktree);
            worktree.clone()
        } else {
            env.remove("CAS_CLONE_PATH");
            project.clone()
        };
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some(role.to_string()),
            ..bash_input(command, &cwd)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    let outside_dir = outside.display().to_string();
    // Worker cwd: <project>/.cas/worktrees/brisk-otter-7.
    let worker_denied = [
        "ln -s ../../.. up && echo x >> up/.cas/operator/write-policy.toml".to_string(),
        "ln -s ../../.. up && echo x >> up/.cas/config.toml".to_string(),
        "ln -s ../../config.toml cfg && echo x >> cfg".to_string(),
        "ln -s ../../operator op; printf x > op/write-policy.toml".to_string(),
        "ln -sfn ../.. c && cp /tmp/forged.toml c/config.toml".to_string(),
        "ln -s ../../.. up && rm -rf up/.cas/operator".to_string(),
        "ln ../../config.toml cfg".to_string(),
        "mkdir -p d && ln -s ../../../.. d/up && echo x | tee -a d/up/.cas/operator/write-policy.toml".to_string(),
        "sh -c 'ln -s ../../config.toml cfg && echo x >> cfg'".to_string(),
        format!("ln -s {outside_dir} o && echo x > o/escaped.txt"),
        format!("ln -s {outside_dir}/target.txt t && echo x > t"),
        "ln -s \"$TARGET\" t && echo x > t".to_string(),
    ];
    for command in &worker_denied {
        let (decision, reason) = decide("worker", command);
        assert_eq!(decision, "deny", "worker must be refused `{command}`: {reason}");
    }
    // Supervisor cwd: the project's main checkout, which it may write.
    let supervisor_denied = [
        "ln -s .cas/operator op && echo x > op/write-policy.toml",
        "ln -s .cas c && echo x >> c/config.toml",
        "ln .cas/config.toml cfg && echo x >> cfg",
        "ln -sf /tmp/forged.toml .cas/config.toml",
        "ln -s ../.. up && echo x >> up/projects/a/.cas/operator/write-policy.toml",
        "cd src && ln -s ../.cas/operator op",
    ];
    for command in supervisor_denied {
        let (decision, reason) = decide("supervisor", command);
        assert_eq!(decision, "deny", "supervisor must be refused `{command}`: {reason}");
    }
    // A symlink left by an earlier command: `..` after it leaves its real
    // destination, not its lexical parent. `a/b/l -> <worktree>` makes
    // `a/b/l/../../config.toml` the project's `.cas/config.toml`.
    std::fs::create_dir_all(worktree.join("a/b")).unwrap();
    std::os::unix::fs::symlink(&worktree, worktree.join("a/b/l")).unwrap();
    for command in [
        "echo x >> a/b/l/../../config.toml",
        "echo x > a/b/l/../../operator/write-policy.toml",
        "link ../../config.toml cfg",
    ] {
        let (decision, reason) = decide("worker", command);
        assert_eq!(decision, "deny", "worker must be refused `{command}`: {reason}");
    }
    for (role, command) in [
        ("worker", "ln -s src s && echo x > s/new.rs"),
        ("worker", "ln -sf ../src/lib.rs src/alias.rs"),
        ("worker", "ln src/existing.rs src/hard.rs"),
        ("supervisor", "ln -s src s && echo x > s/new.rs"),
        ("supervisor", "cat .cas/config.toml"),
        ("worker", "ln -s src/existing.rs s.rs && cat s.rs"),
    ] {
        std::fs::write(worktree.join("src/existing.rs"), "x").unwrap();
        let (decision, reason) = decide(role, command);
        assert_ne!(decision, "deny", "{role} `{command}` stays allowed: {reason}");
    }
}
