//! `publication_gate` tests that need nothing from the `cas` application.

use crate::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::HookOutput;
use cas_types::TaskStatus;
use serde_json::json;
use crate::test_fixtures::publication_gate::*;

/// Whether a release-note post was held by the post-release watch (G-120), which only warns.
fn held(output: HookOutput) -> bool {
    assert!(!crate::test_fixtures::app::pretool_blocked(&output), "a demoted gate never blocks");
    crate::test_fixtures::app::pretool_warned(&output).contains(&"G-120")
}

#[test]
fn ordinary_messages_and_verified_epics_are_allowed_cas_f6ad() {
    let _env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let cas = dir.path().join(".cas");
    // A status message that shares no deliverable is not gated.
    let message = json!({"channel":"client-internal","kind":"message","text":"Working on it","epic_id":"cas-pub-epic"});
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", message, dir.path()), Some(&cas)).unwrap()).is_none());
    // A text-only ordered thread (cas-1206) shares no file either.
    let thread = json!({"channel":"client-internal","kind":"thread","text":"Status","idempotency_key":"k",
        "epic_id":"cas-pub-epic","replies":[{"text":"Was → Now"}]});
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", thread, dir.path()), Some(&cas)).unwrap()).is_none());
    // A file post with no epic context has nothing to wait on.
    let unbound = json!({"channel":"client-internal","kind":"file","file":{"filename":"x.txt","content":"x"}});
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", unbound, dir.path()), Some(&cas)).unwrap()).is_none());
    // Reads are never gated.
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_read", json!({"channel":"x","kind":"file"}), dir.path()), Some(&cas)).unwrap()).is_none());
    // Once verification closes, the deliverable posts.
    let mut verify = store.get("cas-pub-verify").unwrap();
    verify.status = TaskStatus::Closed;
    store.update(&verify).unwrap();
    let file = json!({"channel":"client-internal","kind":"file","epic_id":"cas-pub-epic","file":{"filename":"report.pdf","content":"x"}});
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", file, dir.path()), Some(&cas)).unwrap()).is_none());
}

#[test]
fn recorded_operator_override_allows_and_is_logged_cas_f6ad() {
    let _env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let cas = dir.path().join(".cas");
    let file = json!({"channel":"client-internal","kind":"file","epic_id":"cas-pub-epic","file":{"filename":"report.pdf","content":"x"}});
    // A stale override does not authorize a post.
    store
        .append_note("cas-pub-epic", "[2020-01-01 00:00] DECISION PUBLICATION OVERRIDE: Daniel: post the draft now")
        .unwrap();
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", file.clone(), dir.path()), Some(&cas)).unwrap()).is_some());
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    store
        .append_note("cas-pub-epic", &format!("[{now}] ✅ DECISION PUBLICATION OVERRIDE: Daniel: share it now, the client is waiting"))
        .unwrap();
    assert!(flagged(handle_pre_tool_use(&input("mcp__violet__violet_post", file, dir.path()), Some(&cas)).unwrap()).is_none());
    let notes = store.get("cas-pub-epic").unwrap().notes;
    assert!(
        notes.contains("publication gate overridden") && notes.contains("the client is waiting") && notes.contains("cas-pub-verify"),
        "each overridden post is logged on the epic: {notes}"
    );
}

#[test]
fn artifact_post_is_a_gated_deliverable_share_cassy_1148() {
    let _env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let cas = dir.path().join(".cas");
    // The record belongs to a task under the epic; its id is all the call names.
    let artifacts = cas_store::SqliteArtifactStore::open(&cas).unwrap();
    artifacts
        .record_local(&cas_store::NewArtifact {
            id: "art-gate1148".into(),
            task_id: "cas-pub-work".into(),
            name: "report.pdf".into(),
            mime: "application/pdf".into(),
            size_bytes: 11,
            sha256: "b".repeat(64),
        })
        .unwrap();
    let post = json!({"action":"post","id":"art-gate1148","channel":"client-internal"});
    for tool in ["mcp__cas__artifact", "mcp__cs__artifact", "cas_artifact"] {
        flagged(handle_pre_tool_use(&input(tool, post.clone(), dir.path()), Some(&cas)).unwrap())
            .unwrap_or_else(|| panic!("{tool} post must be flagged while verification is open"));
    }
    // Publishing or reading an artifact shares nothing.
    for action in ["publish", "show", "list"] {
        let args = json!({"action":action,"id":"art-gate1148","task_id":"cas-pub-work"});
        assert!(flagged(handle_pre_tool_use(&input("mcp__cas__artifact", args, dir.path()), Some(&cas)).unwrap()).is_none());
    }
    let mut verify = store.get("cas-pub-verify").unwrap();
    verify.status = TaskStatus::Closed;
    store.update(&verify).unwrap();
    assert!(flagged(handle_pre_tool_use(&input("mcp__cas__artifact", post, dir.path()), Some(&cas)).unwrap()).is_none());
}

#[test]
fn publication_gate_post_release_flag_and_override() {
    let _env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let store = epic_store(dir.path());
    let cas = dir.path().join(".cas");
    std::fs::write(cas.join("config.toml"), "[qa.post_release]\ncommand = './check'\n").unwrap();
    let post = json!({"channel":"release-channel","kind":"message","release_notes":true,"epic_id":"cas-pub-epic","text":"Shipped"});
    assert!(held(handle_pre_tool_use(&input("violet.violet_post",post.clone(),dir.path()),Some(&cas)).unwrap()),"pending check must flag release notes");
    std::fs::create_dir_all(dir.path().join("docs/release-notes")).unwrap();
    std::fs::write(dir.path().join("docs/release-notes/RUBRIC.md"),"- **Channel:** `#release-channel` (`C12345678`)\n").unwrap();
    let mut unmarked = post.clone();
    unmarked.as_object_mut().unwrap().remove("release_notes");
    unmarked["text"] = json!("*Live on production · User* — New capability is available.");
    assert!(held(handle_pre_tool_use(&input("violet.violet_post",unmarked.clone(),dir.path()),Some(&cas)).unwrap()));
    unmarked["text"] = json!("Staging database maintenance completed.");
    assert!(!held(handle_pre_tool_use(&input("violet.violet_post",unmarked,dir.path()),Some(&cas)).unwrap()));
    let stamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    for (note, allowed) in [
        (format!("[{stamp}] DECISION: POST-RELEASE OVERRIDE: "),false),
        ("[2020-01-01 00:00] DECISION: POST-RELEASE OVERRIDE: too old".into(),false),
        (format!("[{stamp}] POST-RELEASE 1/3 ALARM DECISION: POST-RELEASE OVERRIDE: probe text is not a decision"),false),
        (format!("[{stamp}] ✅ DECISION POST-RELEASE OVERRIDE: operator accepts the observation gap"),true),
    ] {
        store.append_note("cas-pub-epic",&note).unwrap();
        let result = held(handle_pre_tool_use(&input("violet.violet_post",post.clone(),dir.path()),Some(&cas)).unwrap());
        assert_eq!(!result,allowed);
    }
    assert!(store.get("cas-pub-epic").unwrap().notes.contains("post-release gate overridden"));
}

#[test]
fn publication_gate_non_release_post_to_rubric_channel_passes() {
    let _env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let _store = epic_store(dir.path());
    let cas = dir.path().join(".cas");
    std::fs::write(cas.join("config.toml"),"[qa.post_release]\ncommand = './check'\n").unwrap();
    std::fs::create_dir_all(dir.path().join("docs/release-notes")).unwrap();
    std::fs::write(dir.path().join("docs/release-notes/RUBRIC.md"),"- **Channel:** `#cas-internal` (`C12345678`)\n").unwrap();
    let post = json!({"channel":"cas-internal","kind":"message","epic_id":"cas-pub-epic","text":"Staging database maintenance completed; backups are healthy."});
    assert!(!held(handle_pre_tool_use(&input("violet.violet_post",post,dir.path()),Some(&cas)).unwrap()),"ordinary channel status must pass while the release check is pending");
}
