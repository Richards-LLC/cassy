//! Fixtures shared by `hooks_tests::publication_gate` and `cas-cli/src/hooks_app_tests/publication_gate.rs`.

use cas_core::hooks::types::{HookInput, HookOutput};
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use serde_json::Value;

pub fn input(tool: &str, args: Value, cwd: &std::path::Path) -> HookInput {
    HookInput {
        session_id: "publication-gate-session".into(),
        cwd: cwd.display().to_string(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(args),
        ..HookInput::default()
    }
}

/// The warning a flagged deliverable share carries; never a block.
pub fn flagged(output: HookOutput) -> Option<String> {
    assert!(!crate::test_fixtures::app::pretool_blocked(&output), "a demoted guard never blocks");
    crate::test_fixtures::app::pretool_warned(&output).contains(&"H-07").then(|| "H-07".to_string())
}

/// An epic with one open verification task and one ordinary closed child.
pub fn epic_store(root: &std::path::Path) -> std::sync::Arc<dyn cas_store::TaskStore> {
    let cas = root.join(".cas");
    std::fs::create_dir_all(&cas).unwrap();
    let store = crate::store::open_task_store_local(&cas).unwrap();
    store.init().unwrap();
    let mut epic = Task::new("cas-pub-epic".into(), "client report epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    store.add(&epic).unwrap();
    let mut verify = Task::new("cas-pub-verify".into(), "Verify the client report".into());
    verify.status = TaskStatus::InProgress;
    verify.labels = vec!["verification".into()];
    store.add(&verify).unwrap();
    let mut work = Task::new("cas-pub-work".into(), "Write the report".into());
    work.status = TaskStatus::Closed;
    store.add(&work).unwrap();
    for child in ["cas-pub-verify", "cas-pub-work"] {
        store
            .add_dependency(&Dependency::new(child.into(), epic.id.clone(), DependencyType::ParentChild))
            .unwrap();
    }
    store
}
