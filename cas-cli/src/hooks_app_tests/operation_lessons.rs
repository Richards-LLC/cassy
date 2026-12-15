//! Hook tests from `crates/cas-hooks/src/operation_lessons.rs` that need the `cas` application.

use crate::hooks::HookInput;
use crate::hooks::operation_lessons::*;
use crate::types::Entry;
use std::path::Path;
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

#[test]
fn spawn_lessons_match_harness_and_surface_once_per_session() {
    let _env = super::fixtures::home_env();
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
