use super::*;
use tempfile::TempDir;

#[test]
fn test_post_tool_use_stores_attribution_without_dev_mode() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp); // dev_mode=false (default)

    // Write attribution is durable independently of the optional dev tracer.
    let session_id = "test-session-001";
    let file_path = "/project/src/main.rs";
    let input = write_tool_input(session_id, file_path);
    send_hook(&temp, "PostToolUse", &input);

    let changes = file_changes(&temp);
    assert_eq!(
        changes.len(),
        1,
        "Write should create one attribution record"
    );
    assert_eq!(changes[0].session_id, session_id);
    assert_eq!(changes[0].tool_name, "Write");
    assert_eq!(changes[0].file_path, file_path);
    assert!(
        buffered_observations(&temp).is_empty(),
        "dev_mode=false must not persist raw tracer observations"
    );
}

#[test]
fn test_post_tool_use_without_session_does_not_create_orphan_observation() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);

    send_hook(&temp, "PostToolUse", &bash_tool_input("", "cargo test", 1));

    assert_eq!(
        count_buffered_observations(&temp),
        0,
        "a missing harness session must not create an unconsumable buffer row"
    );
}

#[test]
fn test_post_tool_use_filters_simple_commands() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send simple commands that should be filtered
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "ls -la", 0),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "cd /tmp", 0),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "pwd", 0),
    );

    // These should be filtered out
    let count = count_entries(&temp);
    assert_eq!(
        count, 0,
        "Simple commands (ls, cd, pwd) should be filtered out. Got {} entries",
        count
    );
}

#[test]
fn test_post_tool_use_captures_errors() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);

    // Send failed Bash command
    let input = bash_tool_input("test-session-err", "cargo test", 1);
    send_hook(&temp, "PostToolUse", &input);

    // Raw observations are buffered by the enabled dev tracer. The error
    // flag, exit code, and useful command content must survive the hook.
    let observations = buffered_observations(&temp);
    assert_eq!(observations.len(), 1, "failed Bash should be buffered once");
    let (tool, content, is_error, exit_code) = &observations[0];
    assert_eq!(tool, "Bash");
    assert!(
        content.contains("cargo test"),
        "buffered content: {content}"
    );
    assert!(*is_error, "failed Bash must retain error metadata");
    assert_eq!(*exit_code, Some(1));
}

#[test]
fn test_post_tool_use_captures_significant_edits() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send significant edit (15 lines changed)
    let input = edit_tool_input("test-session-edit", "/project/big_change.rs", 5, 20);
    send_hook(&temp, "PostToolUse", &input);

    let changes = file_changes(&temp);
    assert_eq!(
        changes.len(),
        1,
        "Edit should create one attribution record"
    );
    assert_eq!(changes[0].session_id, "test-session-edit");
    assert_eq!(changes[0].tool_name, "Edit");
    assert_eq!(changes[0].file_path, "/project/big_change.rs");
}

#[test]
fn test_post_tool_use_ignores_small_edits() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send small edit (2 lines changed)
    let input = edit_tool_input("test-session-small", "/project/small.rs", 3, 5);
    send_hook(&temp, "PostToolUse", &input);

    // Small edits should be ignored (less than 10 line diff, less than 50 total)
    let count = count_entries(&temp);
    assert_eq!(
        count, 0,
        "Small edits should be ignored. Got {} entries",
        count
    );
}

#[test]
fn test_post_tool_use_captures_writes() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send Write tool event (new file creation)
    let input = write_tool_input("test-session-write", "/project/new_file.rs");
    send_hook(&temp, "PostToolUse", &input);

    let changes = file_changes(&temp);
    assert_eq!(
        changes.len(),
        1,
        "Write should create one attribution record"
    );
    assert_eq!(changes[0].session_id, "test-session-write");
    assert_eq!(changes[0].tool_name, "Write");
    assert_eq!(changes[0].file_path, "/project/new_file.rs");
}

#[test]
fn test_post_tool_use_captures_significant_bash() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);

    // Send significant bash commands
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "cargo build", 0),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "cargo test", 0),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input("test-session", "git commit -m 'test'", 0),
    );

    let observations = buffered_observations(&temp);
    assert_eq!(
        observations.len(),
        3,
        "each significant Bash should be buffered"
    );
    for expected_command in ["cargo build", "cargo test", "git commit"] {
        let observation = observations
            .iter()
            .find(|(_, content, _, _)| content.contains(expected_command));
        let (tool, content, is_error, exit_code) =
            observation.unwrap_or_else(|| panic!("missing buffered command {expected_command:?}"));
        assert_eq!(tool, "Bash");
        assert!(
            !content.is_empty(),
            "buffered Bash content must be retained"
        );
        assert!(
            !is_error,
            "successful Bash should not be marked as an error"
        );
        assert_eq!(*exit_code, Some(0));
    }
}

// =============================================================================
// Part B: Stop Hook Synthesis Tests
// =============================================================================

#[test]
fn test_stop_handles_empty_session() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send stop without any prior observations
    let input = stop_input("empty-session");
    let output = send_hook(&temp, "Stop", &input);

    // Should succeed without error
    assert!(
        !output.contains("error"),
        "Stop should handle empty sessions gracefully"
    );
}

#[test]
fn test_stop_discards_buffer_without_creating_memories() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);
    let session_id = "summary-session";
    for (tool, content, error) in [
        ("Write", "Write: /src/main.rs", false),
        ("Edit", "Edit: /src/a.rs", false),
        ("Edit", "Edit: /src/b.rs", false),
        ("Edit", "Edit: /src/c.rs", false),
        ("Bash", "Bash: cargo build", false),
        ("Bash", "Bash: cargo test", true),
    ] {
        seed_buffered_observation(
            &temp,
            session_id,
            tool,
            content,
            Some(i32::from(error)),
            error,
        );
    }
    send_hook(&temp, "Stop", &stop_input(session_id));
    assert_eq!(count_entries(&temp), 0);
    assert_eq!(count_buffered_observations(&temp), 0);
}

// =============================================================================
// Part C: SessionStart Context Injection Tests
// =============================================================================

#[test]
fn test_session_start_returns_json() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Send SessionStart
    let input = session_start_input("context-session");
    let output = send_hook(&temp, "SessionStart", &input);

    // Should return valid JSON
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(&output);
    assert!(
        parsed.is_ok(),
        "SessionStart should return valid JSON. Got: {}",
        output
    );
}

#[test]
fn test_session_start_includes_tasks() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Create a task through the local task-store fixture.
    create_task(&temp, "Test task for context");

    // Send SessionStart
    let input = session_start_input("task-context-session");
    let output = send_hook(&temp, "SessionStart", &input);

    // Should include task info (may be in context or systemReminder)
    // The context should at least be non-empty if tasks exist
    assert!(
        !output.is_empty(),
        "SessionStart should return context with tasks"
    );
}

#[test]
fn test_session_start_plan_mode_filters_pinned_memories() {
    use cas_store::{MemoryPageRecord, MemoryRevision, MemorySyncScope, SqliteStore, Store};
    use cas_types::{MemoryTier, ShareScope};

    let temp = TempDir::new().unwrap();
    init_cas(&temp);
    let root = temp.path().join(".cas");
    let store = SqliteStore::open(&root).unwrap();
    let now = chrono::Utc::now();
    let mut cloud = cas::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:0".into(),
        token: Some("fixture-access".into()),
        ..Default::default()
    };
    cloud.set_team("plan-team", "plan-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let scope = MemorySyncScope {
        viewer_id: "viewer".into(),
        auth_fingerprint: cloud.memory_auth_fingerprint().unwrap(),
        endpoint_fingerprint: "fixture-endpoint".into(),
        project_canonical_id: cas::cloud::resolve_canonical_id(&root).unwrap(),
        team_id: Some("plan-team".into()),
    };
    let state = store
        .record_memory_scope_access(&scope, None, true)
        .unwrap();
    let state = store
        .apply_memory_sync_page(
            &scope,
            &state,
            &[MemoryPageRecord::Snapshot {
                id: "plan-accepted".into(),
                revision: MemoryRevision {
                    revision: "1".into(),
                    supersedes_revision: None,
                    author_id: "teammate".into(),
                    recorded_at: now,
                    valid_from: now,
                    valid_until: None,
                    change_reason: None,
                    source_ids: Vec::new(),
                    data: serde_json::from_value(serde_json::json!({
                        "content": "Authorized team pin", "memory_tier": MemoryTier::InContext
                    }))
                    .unwrap(),
                },
            }],
            "plan-pins",
        )
        .unwrap();

    let pin = |id: &str, content: &str| Entry {
        memory_tier: MemoryTier::InContext,
        share: Some(ShareScope::Private),
        ..Entry::new(id.into(), content.into())
    };
    store
        .add(&pin("plan-current", "Applicable local pin"))
        .unwrap();
    let hidden = [
        Entry {
            valid_from: Some(now + chrono::Duration::days(1)),
            ..pin("plan-future", "Future startup instruction")
        },
        Entry {
            valid_until: Some(now - chrono::Duration::days(1)),
            ..pin("plan-expired", "Expired startup instruction")
        },
        Entry {
            tags: vec!["superseded".into()],
            ..pin("plan-superseded", "Superseded startup instruction")
        },
        Entry {
            origin_project: Some("foreign-project".into()),
            ..pin("plan-foreign", "Foreign startup instruction")
        },
        Entry {
            team_id: scope.team_id.clone(),
            ..pin("plan-team-projection", "Legacy team projection")
        },
    ];
    for entry in &hidden {
        store.add(entry).unwrap();
    }

    let plan_context = |session_id: &str| {
        let input = serde_json::json!({
            "session_id": session_id,
            "cwd": temp.path(),
            "hook_event_name": "SessionStart",
            "permission_mode": "plan"
        });
        let output = send_hook(&temp, "SessionStart", &input);
        let response: serde_json::Value = serde_json::from_str(&output).unwrap();
        response["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("plan context should be injected")
            .to_string()
    };
    let current = plan_context("plan-mode-session");
    assert!(current.contains("Applicable local pin"), "{current}");
    assert!(current.contains("Authorized team pin"), "{current}");
    for entry in &hidden {
        assert!(!current.contains(&entry.content), "{} leaked", entry.id);
    }

    store
        .record_memory_scope_access(&scope, Some(&state), false)
        .unwrap();
    let revoked = plan_context("plan-mode-revoked-session");
    assert!(revoked.contains("Applicable local pin"), "{revoked}");
    assert!(!revoked.contains("Authorized team pin"), "{revoked}");
    assert!(!revoked.contains("Legacy team projection"), "{revoked}");
}

// =============================================================================
// Part D: End-to-End Flow Tests
// =============================================================================

#[test]
fn test_e2e_tool_use_to_entry() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);

    let session_id = "e2e-session";
    let other_session_id = "other-e2e-session";

    for prompt in [
        "Please implement the assigned project feature",
        "Read the complete worker startup brief and implement the assigned task before returning.",
    ] {
        send_hook(&temp, "UserPromptSubmit", &serde_json::json!({
            "session_id": session_id,
            "cwd": temp.path(),
            "hook_event_name": "UserPromptSubmit",
            "prompt": prompt,
        }));
    }
    for file in ["/src/a.rs", "/src/b.rs", "/src/c.rs"] {
        send_hook(&temp, "PostToolUse", &edit_tool_input(session_id, file, 5, 20));
    }

    // Simulate session with tool uses
    send_hook(
        &temp,
        "PostToolUse",
        &write_tool_input(session_id, "/src/main.rs"),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input(session_id, "cargo build", 0),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input(session_id, "cargo test", 1),
    ); // error
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input(other_session_id, "cargo check", 1),
    ); // must survive the first session's Stop

    // End session
    send_hook(&temp, "Stop", &stop_input(session_id));

    // Write attribution and dev-tracer buffering are the current durable
    // capture paths exercised by this full hook flow.
    let changes = file_changes(&temp);
    assert!(
        changes.iter().any(|change| {
            change.session_id == session_id
                && change.tool_name == "Write"
                && change.file_path == "/src/main.rs"
        }),
        "E2E flow should retain Write attribution"
    );
    let observations = buffered_observations_with_sessions(&temp);
    assert!(
        observations
            .iter()
            .all(|(session, ..)| session == other_session_id),
        "E2E Stop should clear only the matching buffered observations: {observations:?}"
    );
    assert_eq!(
        observations.len(),
        1,
        "E2E Stop should retain one unrelated session row"
    );
    assert!(
        observations
            .iter()
            .any(|(session, tool, content, is_error, exit_code)| {
                session == other_session_id
                    && tool == "Bash"
                    && content.contains("cargo check")
                    && *is_error
                    && *exit_code == Some(1)
            }),
        "unrelated session observation should retain its error metadata"
    );
    assert!(open_entries(&temp).is_empty());
}

/// GH #875's reproduction: each hook invocation is a separate `cas` process,
/// but PostToolUse rows must use the harness session that Stop receives rather
/// than the process-local DevTracer session.
#[test]
fn test_gh_875_issue_repro_binds_post_tool_rows_to_stop_session() {
    let temp = TempDir::new().unwrap();
    init_cas_dev_mode(&temp);

    let session_id = "same-harness-session";
    let other_session_id = "unrelated-harness-session";
    let file_path = temp.path().join("src/main.rs");
    let cwd = temp.path().to_string_lossy().into_owned();

    send_hook(
        &temp,
        "PostToolUse",
        &serde_json::json!({
            "session_id": session_id,
            "cwd": cwd,
            "hook_event_name": "PostToolUse",
            "tool_name": "Write",
            "tool_input": {
                "file_path": file_path,
                "content": "fn main() {}\n"
            },
            "tool_response": {}
        }),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &serde_json::json!({
            "session_id": session_id,
            "cwd": cwd,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"},
            "tool_response": {"exitCode": 1, "stderr": "error: command failed"}
        }),
    );
    send_hook(
        &temp,
        "PostToolUse",
        &bash_tool_input(other_session_id, "cargo check", 1),
    );

    let before_stop = buffered_observations_with_sessions(&temp);
    assert_eq!(before_stop.len(), 3);
    assert!(
        before_stop
            .iter()
            .take(2)
            .all(|(session, ..)| { session == session_id })
    );
    assert_eq!(
        before_stop[2].0, other_session_id,
        "the unrelated row must be distinguishable before Stop consumes the harness rows"
    );

    send_hook(&temp, "Stop", &stop_input(session_id));

    let after_stop = buffered_observations_with_sessions(&temp);
    assert_eq!(after_stop.len(), 1);
    assert_eq!(after_stop[0].0, other_session_id);
    assert!(open_entries(&temp).is_empty());
}

#[test]
fn test_e2e_multiple_sessions() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Session 1
    send_hook(
        &temp,
        "PostToolUse",
        &write_tool_input("session-1", "/src/a.rs"),
    );
    send_hook(&temp, "Stop", &stop_input("session-1"));

    let session_1_changes = file_changes(&temp);

    // Session 2
    send_hook(
        &temp,
        "PostToolUse",
        &write_tool_input("session-2", "/src/b.rs"),
    );
    send_hook(&temp, "Stop", &stop_input("session-2"));

    let all_changes = file_changes(&temp);

    // File attribution is session-scoped; the second session must add its own
    // row without changing the first session's identity.
    assert!(
        session_1_changes
            .iter()
            .any(|change| change.session_id == "session-1" && change.file_path == "/src/a.rs"),
        "Session 1 should produce its own attribution record"
    );
    assert!(
        all_changes
            .iter()
            .any(|change| change.session_id == "session-2" && change.file_path == "/src/b.rs"),
        "Session 2 should produce its own attribution record"
    );
    assert_eq!(
        all_changes
            .iter()
            .filter(|change| change.session_id == "session-1")
            .count(),
        1,
        "Session 1 records must not be duplicated by Session 2"
    );
    assert_eq!(
        all_changes
            .iter()
            .filter(|change| change.session_id == "session-2")
            .count(),
        1,
        "Session 2 records must remain isolated"
    );
}

// =============================================================================
// Part E: Hook Configuration Tests
// =============================================================================

#[test]
fn test_hook_status_command() {
    let temp = TempDir::new().unwrap();
    init_cas(&temp);

    // Configure hooks
    cas_cmd(&temp)
        .args(["hook", "configure"])
        .assert()
        .success();

    // Check status
    cas_cmd(&temp)
        .args(["hook", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("PostModelSwitch"));

    let output = cas_cmd(&temp)
        .args(["hook", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(status["post_model_switch"], true);
    assert_eq!(status.as_object().unwrap().len(), 12);
}

// =============================================================================
// Part F: Exit Blocking Tests
// =============================================================================
