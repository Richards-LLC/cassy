//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/pre_tool/workspace_contract_tests/roots_and_policy_tests.rs` that need the `cas` application.

use std::path::Path;

use crate::hooks::{HookInput, handle_pre_tool_use};
use crate::test_env_guard::TestEnvGuard;

fn bash_input(command: &str, cwd: &Path) -> HookInput {
    HookInput {
        cwd: cwd.to_string_lossy().to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(serde_json::json!({ "command": command })),
        ..Default::default()
    }
}

fn tool_input(tool: &str, payload: serde_json::Value, cwd: &Path) -> HookInput {
    HookInput {
        cwd: cwd.to_string_lossy().to_string(),
        tool_name: Some(tool.to_string()),
        tool_input: Some(payload),
        ..Default::default()
    }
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
    super::fixtures::set_project_write_roots(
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
