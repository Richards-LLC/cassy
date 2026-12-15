//! Allow/deny tables for the role and tool gates H-52..H-56 (cas-9fe8): each
//! row is one tool call, the gate codes that must refuse it, and the canonical
//! call that must pass.

use crate::hooks::handlers::handle_pre_tool_use;
use crate::hooks::handlers::pre_tool_test_helpers::pretool_blocked;
use crate::store::{open_agent_store, open_task_store};
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole};
use cas_core::hooks::types::{HookInput, HookOutput};
use serde_json::{Value, json};
use std::path::Path;

fn call(tool: &str, tool_input: Value, role: Option<&str>, cwd: &Path, root: Option<&Path>) -> HookOutput {
    let input = HookInput {
        session_id: "worker-session".into(),
        cwd: cwd.to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(tool_input),
        agent_role: role.map(str::to_string),
        ..HookInput::default()
    };
    handle_pre_tool_use(&input, root).expect("handler ok")
}

/// The gate codes behind a refusal; empty when the call was not refused.
fn refused_by(out: &HookOutput) -> Vec<&'static str> {
    if !pretool_blocked(out) {
        return Vec::new();
    }
    serde_json::to_value(out)
        .unwrap()
        .pointer("/hookSpecificOutput/permissionDecisionReason")
        .and_then(|reason| reason.as_str())
        .map(crate::gates::codes_in)
        .unwrap_or_default()
}

#[test]
fn builtin_tracker_is_refused_in_a_cassy_project() {
    let _env = TestEnvGuard::new();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    for (tool, tool_input, root, refused) in [
        ("TodoWrite", json!({"todos": []}), Some(root.as_path()), true),
        ("EnterPlanMode", json!({}), Some(root.as_path()), true),
        ("mcp__cas__task", json!({"action": "mine"}), Some(root.as_path()), false),
        ("TodoWrite", json!({"todos": []}), None, false),
    ] {
        let out = call(tool, tool_input, None, project.path(), root);
        assert_eq!(refused_by(&out).contains(&"H-52"), refused, "{tool} with root {root:?}");
    }
}

#[test]
fn supervisor_source_edit_is_refused_but_notes_pass() {
    let _env = TestEnvGuard::new();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    for (role, file, refused) in [
        (Some("supervisor"), "src/main.rs", true),
        (Some("supervisor"), "docs/notes.md", false),
        (Some("worker"), "src/main.rs", false),
        (None, "src/main.rs", false),
    ] {
        let path = project.path().join(file);
        let out = call("Write", json!({"file_path": path, "content": "x"}), role, project.path(), Some(&root));
        assert_eq!(refused_by(&out).contains(&"H-53"), refused, "{role:?} writes {file}");
    }
}

#[test]
fn worker_edit_waits_for_a_started_task() {
    let root = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_SESSION_ID", Some("worker-session")),
        ("CAS_AGENT_NAME", None),
        ("CAS_CLONE_PATH", None),
    ]);
    let mut agent = Agent::new("worker-session".into(), "worker-name".into());
    agent.role = AgentRole::Worker;
    agent.metadata.insert("clone_path".into(), worktree.path().to_string_lossy().into_owned());
    open_agent_store(root.path()).unwrap().register(&agent).unwrap();

    let write = |file: &Path| {
        call("Write", json!({"file_path": file, "content": "x"}), Some("worker"), worktree.path(), Some(root.path()))
    };
    let source = worktree.path().join("src/lib.rs");
    assert!(refused_by(&write(&source)).contains(&"H-54"), "no task is started");
    for untracked in [worktree.path().join(".cas/note.txt"), elsewhere.path().join("lib.rs")] {
        assert!(!refused_by(&write(&untracked)).contains(&"H-54"), "{untracked:?}");
    }

    let mut task = cas_types::Task::new("cas-started".into(), "Started work".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("worker-session".into());
    open_task_store(root.path()).unwrap().add(&task).unwrap();
    let out = write(&source);
    assert!(!pretool_blocked(&out), "a started task unlocks the edit: {:?}", refused_by(&out));
}

#[test]
fn only_a_worker_is_refused_a_verifier_spawn() {
    let _env = TestEnvGuard::new();
    let cwd = tempfile::tempdir().unwrap();
    for (tool, role, subagent, refused) in [
        ("Agent", "worker", "task-verifier", true),
        ("Task", "worker", "task-verifier", true),
        ("Agent", "worker", "Explore", false),
        ("Agent", "supervisor", "task-verifier", false),
    ] {
        let out = call(tool, json!({"subagent_type": subagent, "prompt": "go"}), Some(role), cwd.path(), None);
        assert_eq!(refused_by(&out).contains(&"H-55"), refused, "{role} {tool} {subagent}");
    }
}

#[test]
fn a_maintenance_job_spawns_no_agent() {
    let cwd = tempfile::tempdir().unwrap();
    for (job, tool, refused) in [
        (Some("1"), "Agent", true),
        (Some("1"), "Task", true),
        (Some("1"), "Bash", false),
        (None, "Agent", false),
    ] {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_MAINTENANCE_JOB", job)]);
        let tool_input = json!({"subagent_type": "Explore", "prompt": "go", "command": "true"});
        let out = call(tool, tool_input, None, cwd.path(), None);
        assert_eq!(refused_by(&out).contains(&"H-56"), refused, "{job:?} {tool}");
    }
}
