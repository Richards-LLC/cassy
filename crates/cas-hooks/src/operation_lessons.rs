//! Operation-scoped lesson recall (cas-9734).
//!
//! Ambient recall matches a turn's words, so the release lessons lost to
//! whatever shared vocabulary with the prompt. Here the operation selects the
//! lessons: a memory tagged `operation:<op>` is surfaced as a checklist in
//! PostToolUse when a tool call starts that operation.

use std::path::Path;

use crate::HookInput;
use crate::types::Entry;

const MAX_LESSONS: usize = 6;
const MAX_LESSON_CHARS: usize = 160;

/// The operation a tool call starts: `release-cut`, `spawn`, `report` or
/// `epic-close`. `is_epic` is consulted only for a task close.
pub(crate) fn operation(
    input: &HookInput,
    tool_prefix: &str,
    is_epic: impl FnOnce(&str) -> bool,
) -> Option<&'static str> {
    let field = |name: &str| input.tool_input.as_ref()?.get(name)?.as_str();
    let tool = input.tool_name.as_deref()?;
    if tool == "Skill" {
        return match field("skill")?.rsplit(':').next()? {
            "cas-cut-release" => Some("release-cut"),
            "cas-release-report" | "cas-html-reports" => Some("report"),
            _ => None,
        };
    }
    if tool == "Bash" {
        let words: Vec<&str> = field("command")?.split_whitespace().collect();
        let starts = |program: &str, args: &[&str]| {
            words.iter().enumerate().any(|(index, word)| {
                word.rsplit('/').next() == Some(program)
                    && args
                        .iter()
                        .enumerate()
                        .all(|(offset, arg)| words.get(index + 1 + offset) == Some(arg))
            })
        };
        if starts("release.sh", &[])
            && !words.iter().any(|word| matches!(*word, "--next-version" | "--help" | "-h"))
        {
            return Some("release-cut");
        }
        return starts("cas", &["release", "report"]).then_some("report");
    }
    let action = field("action");
    if tool == format!("{tool_prefix}factory")
        && matches!(action, Some("spawn_workers" | "spawn_worker"))
    {
        return Some("spawn");
    }
    (tool == format!("{tool_prefix}task")
        && action == Some("close")
        && field("id").is_some_and(is_epic))
    .then_some("epic-close")
}

/// Render the already scoped, ordered and session-filtered lessons.
pub(crate) fn checklist(entries: &[Entry], operation: &str) -> Option<String> {
    if entries.is_empty() { return None; }
    let mut out = format!("[operation lessons: {operation}] Check each before you continue:");
    for entry in entries {
        let text = entry
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(&entry.content);
        let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
        let clipped: String = line.chars().take(MAX_LESSON_CHARS).collect();
        let ellipsis = if clipped.len() < line.len() { "…" } else { "" };
        out.push_str(&format!("\n- [ ] [{}] {clipped}{ellipsis}", entry.id));
    }
    Some(out)
}

/// PostToolUse context for a tool call that starts a tagged operation.
pub(crate) fn context_for_tool(cas_root: &Path, input: &HookInput) -> Option<String> {
    let operation = operation(input, crate::harness_policy::own_tool_prefix(), |id| {
        crate::store::open_task_store(cas_root)
            .ok()
            .and_then(|store| store.get(id).ok())
            .is_some_and(|task| task.task_type == crate::types::TaskType::Epic)
    })?;
    let store = crate::store::open_store(cas_root).ok()?;
    let recall = crate::memory_recall::MemoryRecall::open(cas_root, None).ok()?;
    let mut entries = recall.current_entries(Some(store.as_ref())).ok()?;
    let response = input.tool_response.as_ref().map(serde_json::Value::to_string).unwrap_or_default();
    let request = input.tool_input.as_ref();
    let matches_harness = |harness: &str| {
        // The resolved spec wins over the request, including provider fallback.
        if response.contains("Worker spec:") {
            return response.contains(&format!(": {harness} model="));
        }
        request.is_some_and(|request| {
            request.get("cli").and_then(serde_json::Value::as_str) == Some(harness)
                || request.get("workers").and_then(serde_json::Value::as_array)
                    .is_some_and(|workers| workers.iter().any(|worker| {
                        worker.get("cli").and_then(serde_json::Value::as_str) == Some(harness)
                    }))
        })
    };
    entries.retain(|entry| {
        let scopes: Vec<_> = ["codex", "claude", "grok", "opencode"].into_iter()
            .filter(|harness| entry.tags.iter().any(|tag| {
                tag.eq_ignore_ascii_case(harness)
                    || tag.eq_ignore_ascii_case(&format!("harness:{harness}"))
                    || tag.eq_ignore_ascii_case(&format!("cli:{harness}"))
            })).collect();
        !entry.archived
            && entry.tags.iter().any(|tag| tag.eq_ignore_ascii_case(&format!("operation:{operation}")))
            && (operation != "spawn" || scopes.is_empty() || scopes.into_iter().any(matches_harness))
    });
    entries.sort_by(|left, right| right.importance.total_cmp(&left.importance).then_with(|| right.created.cmp(&left.created)));
    let entries: Vec<_> = entries.into_iter()
        .filter(|entry| claim_session_item(cas_root, &input.session_id, &entry.id))
        .take(MAX_LESSONS).collect();
    checklist(&entries, operation)
}

/// Atomic session-scoped recall dedupe shared by the hook and MCP receipts.
/// Only IDs are retained; neither memory text nor request contents reach disk.
/// Missing session identity or an unavailable marker store stays quiet.
pub fn claim_session_item(cas_root: &Path, session: &str, id: &str) -> bool {
    use sha2::{Digest, Sha256};
    if session.trim().is_empty() { return false; }
    let directory = cas_root.join("session-context-fingerprints")
        .join(format!("{:x}", Sha256::digest(session.as_bytes())));
    if std::fs::create_dir_all(&directory).is_err() { return false; }
    std::fs::OpenOptions::new().write(true).create_new(true)
        .open(directory.join(format!("{:x}.seen", Sha256::digest(id.as_bytes())))).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SqliteStore, Store};
    use tempfile::TempDir;

    fn input(tool: &str, tool_input: serde_json::Value) -> HookInput {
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

    #[test]
    fn spawn_and_epic_close_are_recognized_on_the_callers_tool_prefix() {
        let spawn = input(
            "mcp__cs__factory",
            serde_json::json!({ "action": "spawn_workers", "count": 1 }),
        );
        assert_eq!(operation(&spawn, "mcp__cs__", |_| false), Some("spawn"));
        let close = input(
            "mcp__cas__task",
            serde_json::json!({ "action": "close", "id": "cas-a229" }),
        );
        assert_eq!(operation(&close, "mcp__cas__", |id| id == "cas-a229"), Some("epic-close"));
        assert_eq!(operation(&close, "mcp__cas__", |_| false), None);
    }
}
