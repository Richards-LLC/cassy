//! Fixtures shared by `hooks_tests::operation_lessons` and `cas-cli/src/hooks_app_tests/operation_lessons.rs`.

use crate::HookInput;
use crate::types::Entry;
use std::path::Path;
use crate::store::{SqliteStore, Store};

pub fn input(tool: &str, tool_input: serde_json::Value) -> HookInput {
    serde_json::from_value(serde_json::json!({
        "session_id": "session-operation-lessons",
        "transcript_path": "/tmp/operation-lessons.jsonl",
        "cwd": "/tmp",
        "hook_event_name": "PostToolUse",
        "tool_name": tool,
        "tool_input": tool_input,
    }))
    .unwrap()
}

pub fn lesson(store: &SqliteStore, title: &str, tags: &[&str], importance: f32) -> String {
    let entry = Entry {
        id: store.generate_id().unwrap(),
        title: Some(title.to_string()),
        content: format!("{title}. Body detail."),
        tags: tags.iter().map(|tag| tag.to_string()).collect(),
        importance,
        ..Default::default()
    };
    store.add(&entry).unwrap();
    entry.id
}

pub fn surfaced(root: &Path, hook: &HookInput) -> String {
    let output = crate::handle_post_tool_use(hook, Some(root)).unwrap();
    match output.hook_specific_output {
        Some(crate::HookSpecificOutput::PostToolUse {
            additional_context: Some(context),
            ..
        }) => context,
        _ => String::new(),
    }
}
