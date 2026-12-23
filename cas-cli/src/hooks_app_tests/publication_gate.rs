//! cas-f6ad (GH #1057): no deliverable share before its epic's verification
//! passes. Flag, allow and the logged operator override through the real
//! PreToolUse handler.
use crate::hooks::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Task, TaskStatus, TaskType};
use serde_json::json;
pub(super) use crate::hooks::test_fixtures::publication_gate::*;

fn focus_epic(env: &mut TestEnvGuard, root: &std::path::Path, epic: &str) {
    let session = "publication-gate-session";
    env.set("CAS_FACTORY_SESSION", session);
    super::fixtures::write_session_metadata(session, 1, Some(epic), root.to_str())
        .unwrap();
    assert_eq!(
        crate::ui::factory::preferred_epic_id_from_session_metadata().as_deref(),
        Some(epic)
    );
}

#[test]
fn deliverable_post_is_flagged_while_epic_verification_is_open_cas_f6ad() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let mut clear = Task::new("cas-pub-clear".into(), "Verified report".into());
    clear.task_type = TaskType::Epic;
    store.add(&clear).unwrap();
    focus_epic(&mut env, dir.path(), &clear.id);
    let cas = dir.path().join(".cas");
    let file = json!({"channel":"client-internal","kind":"file","epic_id":"cas-pub-epic",
        "file":{"filename":"report.pdf","content":"JVBERi0=","content_encoding":"base64"}});
    for (tool, args) in [
        ("mcp__violet__violet_post", file.clone()),
        ("violet.violet_post", file.clone()),
        ("mcp__cas__mcp_execute", json!({"code":{"server":"violet","tool":"violet_post","arguments":file.clone()}})),
        ("mcp__cas__mcp_execute", json!({"code":format!("violet.violet_post({file})")})),
        // Each post retains its own epic: a verified report first must not
        // hide the pending report later in the same proxy batch (GH #2263).
        ("mcp__cas__mcp_execute", json!({"code":[
            {"server":"violet","tool":"violet_post","args":{
                "kind":"file","epic_id":"cas-pub-clear","file":{"filename":"verified.pdf"}}},
            {"server":"violet","tool":"violet_post","args":file.clone()},
        ]})),
        (
            "mcp__violet__violet_post",
            json!({"channel":"client-internal","kind":"message","text":"Report attached","deliverable":true,"task_id":"cas-pub-work"}),
        ),
        // cas-1206 (GH #1154): the 2026-10-09 contract's other file routes.
        (
            "mcp__violet__violet_post",
            json!({"channel":"client-internal","kind":"file_external","step":"complete","epic_id":"cas-pub-epic",
                "file_id":"F1","filename":"report.pdf","size_bytes":2_000_000,"sha256":"a".repeat(64)}),
        ),
        (
            "mcp__violet__violet_post",
            json!({"channel":"client-internal","kind":"thread","epic_id":"cas-pub-epic","text":"Report","idempotency_key":"k",
                "replies":[{"text":"Summary"},{"text":"PDF","files":[{"filename":"report.pdf","content":"JVBERi0=","content_encoding":"base64"}]}]}),
        ),
    ] {
        flagged(handle_pre_tool_use(&input(tool, args.clone(), dir.path()), Some(&cas)).unwrap())
            .unwrap_or_else(|| panic!("{tool} {args} must be flagged"));
    }
}

/// GH #2263: focusing a release cannot adopt a standing support loop's PDF.
#[test]
fn operational_file_posts_ignore_unrelated_focused_epic_cas_81f8() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let ops = Task::new("cas-shift-report".into(), "Support loop".into());
    store.add(&ops).unwrap();
    focus_epic(&mut env, dir.path(), "cas-pub-epic");
    let cas = dir.path().join(".cas");
    for post in [
        json!({"channel":"cas-scratch","kind":"file","epic_id":null,
            "file":{"filename":"shift-report.pdf","content":"JVBERi0="}}),
        json!({"channel":"cas-scratch","kind":"file_external","file_id":"F1"}),
        json!({"channel":"cas-scratch","kind":"thread","replies":[{"files":[{"filename":"shift-report.pdf"}]}]}),
        json!({"channel":"cas-scratch","kind":"file","task_id":ops.id,
            "file":{"filename":"shift-report.pdf"}}),
    ] {
        let result = handle_pre_tool_use(&input("mcp__violet__violet_post", post, dir.path()), Some(&cas)).unwrap();
        assert!(flagged(result).is_none(), "unattributed operational file was flagged");
    }
    assert_eq!(store.get("cas-pub-verify").unwrap().status, TaskStatus::InProgress);
}
