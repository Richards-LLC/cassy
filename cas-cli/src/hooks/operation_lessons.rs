//! Operation-scoped lesson recall (cas-9734).
//!
//! Ambient recall matches a turn's words, so the release lessons lost to
//! whatever shared vocabulary with the prompt. Here the operation selects the
//! lessons: a memory tagged `operation:<op>` is surfaced as a checklist in
//! PostToolUse when a tool call starts that operation.

use std::path::Path;

use crate::hooks::HookInput;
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
pub(crate) fn claim_session_item(cas_root: &Path, session: &str, id: &str) -> bool {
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

    fn lesson(store: &SqliteStore, title: &str, tags: &[&str], importance: f32) -> String {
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

    fn surfaced(root: &Path, hook: &HookInput) -> String {
        let output = crate::hooks::handle_post_tool_use(hook, Some(root)).unwrap();
        match output.hook_specific_output {
            Some(crate::hooks::HookSpecificOutput::PostToolUse {
                additional_context: Some(context),
                ..
            }) => context,
            _ => String::new(),
        }
    }

    /// AC2: starting a release cut surfaces the lessons tagged for it through
    /// the real PostToolUse hook; same-topic untagged memories do not ride along.
    #[test]
    fn release_cut_start_surfaces_tagged_release_lessons() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let store = SqliteStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let scratch = lesson(
            &store,
            "Scratch base must live on the release checkout's filesystem",
            &["release", "operation:release-cut"],
            0.9,
        );
        let literals = lesson(
            &store,
            "Tests never contain the current workspace version",
            &["operation:release-cut"],
            0.6,
        );
        let untagged = lesson(&store, "Release cut notes without an operation tag", &["release"], 1.0);
        let report = Entry {
            title: Some("Personal report checklist".into()),
            tags: vec!["operation:report".into()],
            share: Some(cas_types::ShareScope::Private),
            importance: 0.5,
            ..Entry::new("m-personal-report".into(), "Use the draft review checklist.".into())
        };
        store.add(&report).unwrap();

        let cut = input(
            "Bash",
            serde_json::json!({ "command": "cd /wt && scripts/release.sh > cut.log 2>&1 &" }),
        );
        let context = surfaced(temp.path(), &cut);
        let scratch_at = context.find(&scratch).expect("scratch-base lesson surfaced");
        assert!(scratch_at < context.find(&literals).expect("version lesson surfaced"), "{context}");
        assert!(!context.contains(&untagged) && !context.contains(&report.id), "{context}");

        let skill = input("Skill", serde_json::json!({ "skill": "cas-cut-release" }));
        assert!(!surfaced(temp.path(), &skill).contains(&scratch));
        let status = input(
            "Bash",
            serde_json::json!({ "command": "scripts/release.sh --next-version" }),
        );
        assert!(!surfaced(temp.path(), &status).contains("[operation lessons"));

        let team_report = Entry {
            id: "m-team-report".into(),
            title: Some("Authorized report checklist".into()),
            team_id: Some("report-team".into()),
            share: Some(cas_types::ShareScope::Team),
            importance: 1.0,
            ..report.clone()
        };
        let (scope, state) = crate::memory_recall::test_fixtures::authorize_team_memory(
            temp.path(), &store, &team_report,
        );
        let retained_ids = std::iter::once(team_report.id.clone())
            .chain((1..MAX_LESSONS).map(|index| format!("{}{index}", team_report.id)));
        for id in retained_ids {
            store.add(&Entry {
                id,
                title: Some("Retained report checklist".into()),
                content: "Retained report instructions".into(),
                ..team_report.clone()
            }).unwrap();
        }
        let mut report_hook = input("Skill", serde_json::json!({ "skill": "cas-html-reports" }));
        let authorized = surfaced(temp.path(), &report_hook);
        assert!(authorized.contains("[m-team-report] Authorized report checklist"), "{authorized}");
        assert!(authorized.contains(&report.id), "{authorized}");

        store.record_memory_scope_access(&scope, Some(&state), false).unwrap();
        drop(store);
        report_hook.session_id = "revoked-report-session".into();
        let revoked = surfaced(temp.path(), &report_hook);
        assert!(revoked.contains("[m-personal-report] Personal report checklist"), "{revoked}");
        for marker in [
            team_report.id.as_str(),
            "Authorized report checklist",
            "Retained report checklist",
            "Retained report instructions",
        ] {
            assert!(!revoked.contains(marker), "{revoked}");
        }
        assert!(claim_session_item(temp.path(), &report_hook.session_id, &team_report.id));
    }

    #[test]
    fn spawn_lessons_match_harness_and_surface_once_per_session() {
        let temp = TempDir::new().unwrap();
        let store = SqliteStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let codex = lesson(&store, "Codex spawn policy", &["operation:spawn", "codex"], 0.9);
        let general = lesson(&store, "Keep workers scoped", &["operation:spawn"], 0.8);
        let spawn = |cli: &str| input(&format!("{}factory", crate::harness_policy::own_tool_prefix()),
            serde_json::json!({"action": "spawn_workers", "cli": cli, "count": 1}));
        let claude = surfaced(temp.path(), &spawn("claude"));
        assert!(!claude.contains(&codex), "Claude spawn received Codex lesson: {claude}");
        assert!(claude.contains(&general), "{claude}");
        let first = surfaced(temp.path(), &spawn("codex"));
        assert!(first.contains(&codex) && !first.contains(&general), "{first}");
        let repeated = surfaced(temp.path(), &spawn("codex"));
        assert!(!repeated.contains(&codex) && !repeated.contains(&general), "{repeated}");
        let mut next = spawn("codex");
        next.session_id = "another-session".into();
        assert!(surfaced(temp.path(), &next).contains(&codex));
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
