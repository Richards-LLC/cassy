//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/pre_tool/worker_commit_guard_tests/pre_tool_integration_tests.rs` that need the `cas` application.

use crate::test_support::{pretool_blocked, pretool_warned};
use crate::hooks::handle_pre_tool_use;
use crate::hooks::handlers::handlers_events::with_test_verifier_handoff_secret;
use crate::store::{open_agent_store, open_task_store};
use crate::types::{Agent, AgentRole, Task};

#[test]
fn task_verifier_spawn_uses_secret_free_server_handoff() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = super::fixtures::home_env_with(&[
        ("CAS_FACTORY_MODE", None),
        ("CAS_SESSION_ID", None),
        ("CAS_AGENT_ROLE", None),
    ]);
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agent_store = open_agent_store(&cas_root).expect("agent store");
    let task_store = open_task_store(&cas_root).expect("task store");
    let parent_id = "registered-parent";
    agent_store
        .register(&Agent::new(
            parent_id.to_string(),
            "standard-parent".to_string(),
        ))
        .expect("register parent");
    task_store
        .add(&Task::new(
            "cas-hook-capability".to_string(),
            "Hook authority".to_string(),
        ))
        .expect("task");

    let mut input = crate::hooks::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.session_id = parent_id.to_string();
    input.cwd = tmp.path().to_string_lossy().to_string();
    input.tool_name = Some("Agent".to_string());
    input.tool_use_id = Some("tool-use-verifier-6939".to_string());
    input.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier",
        "prompt": "Review Cassy task cas-hook-capability"
    }));

    let flagged = handle_pre_tool_use(&input, Some(&cas_root)).expect("pretool warning");
    assert!(
        !pretool_blocked(&flagged)
            && pretool_warned(&flagged).contains(&"H-35"),
        "a spawn without an active dispatch is flagged, not blocked"
    );

    cas_store::create_verification_dispatch_bound(
        &cas_root,
        "cas-hook-capability",
        parent_id,
        parent_id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .expect("create proof-cycle dispatch");

    let mut missing_tool_use = input.clone();
    missing_tool_use.tool_use_id = None;
    let missing_output =
        handle_pre_tool_use(&missing_tool_use, Some(&cas_root)).expect("missing correlation");
    assert!(
        !pretool_blocked(&missing_output)
            && pretool_warned(&missing_output).contains(&"H-35"),
        "a missing PreToolUse tool_use_id is flagged, not blocked"
    );

    let sentinel = b"CAS_SENTINEL_RAW_VERIFIER_CREDENTIAL_6939";
    let output = with_test_verifier_handoff_secret(sentinel, || {
        handle_pre_tool_use(&input, Some(&cas_root)).expect("pretool")
    });
    let value = serde_json::to_value(output).expect("serialize output");
    assert_eq!(
        value,
        serde_json::json!({}),
        "successful verifier spawn must not emit updatedInput or context"
    );
    let original_input = serde_json::to_string(&input.tool_input).expect("serialize input");
    let sentinel_text = std::str::from_utf8(sentinel).expect("utf8 sentinel");
    assert!(!original_input.contains(sentinel_text));
    assert!(!value.to_string().contains(sentinel_text));

    let mut concurrent = input.clone();
    concurrent.tool_use_id = Some("tool-use-concurrent-6939".to_string());
    let concurrent_output =
        handle_pre_tool_use(&concurrent, Some(&cas_root)).expect("concurrent spawn warning");
    let concurrent_json =
        serde_json::to_value(&concurrent_output).expect("serialize concurrent warning");
    assert!(
        !pretool_blocked(&concurrent_output)
            && pretool_warned(&concurrent_output).contains(&"H-35"),
        "the concurrent spawn is flagged as already pending: {concurrent_json}"
    );
    assert!(!concurrent_json.to_string().contains(sentinel_text));

    let conn = rusqlite::Connection::open(cas_root.join("cas.db")).expect("db");
    let (persisted_hash, tool_use_id_hash): (String, String) = conn
        .query_row(
            "SELECT c.token_hash, h.tool_use_id_hash
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 WHERE c.task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("capability row");
    assert!(!persisted_hash.contains(sentinel_text));
    assert!(!tool_use_id_hash.contains(sentinel_text));

    let wrong_type: crate::hooks::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "wrong-type-child",
            "agent_type": "Explore",
            "cwd": cas_root.clone(),
        }))
        .expect("wrong-type payload");
    crate::hooks::handlers::handle_subagent_start(&wrong_type, Some(&cas_root))
        .expect("wrong type ignored");
    assert!(
        agent_store.get("wrong-type-child").is_err(),
        "non-verifier child must never claim the sealed handoff"
    );

    let missing_child: crate::hooks::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_type": "task-verifier",
            "cwd": cas_root.clone(),
        }))
        .expect("missing-child payload");
    let missing_child_output =
        crate::hooks::handlers::handle_subagent_start(&missing_child, Some(&cas_root))
            .expect("missing child denial");
    assert!(
        serde_json::to_value(missing_child_output)
            .expect("serialize missing child denial")
            .get("systemMessage")
            .is_some(),
        "missing official child agent_id must fail closed"
    );

    let other_parent_id = "unrelated-registered-parent";
    agent_store
        .register(&Agent::new(
            other_parent_id.to_string(),
            "unrelated-parent".to_string(),
        ))
        .expect("register unrelated parent");
    task_store
        .add(&Task::new(
            "cas-hook-unrelated".to_string(),
            "Unrelated hook authority".to_string(),
        ))
        .expect("unrelated task");
    cas_store::create_verification_dispatch_bound(
        &cas_root,
        "cas-hook-unrelated",
        other_parent_id,
        other_parent_id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .expect("create unrelated dispatch");
    let mut other_pre_tool = input.clone();
    other_pre_tool.session_id = other_parent_id.to_string();
    other_pre_tool.tool_use_id = Some("tool-use-unrelated-6939".to_string());
    other_pre_tool.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier",
        "prompt": "Review Cassy task cas-hook-unrelated"
    }));
    assert_eq!(
        serde_json::to_value(
            handle_pre_tool_use(&other_pre_tool, Some(&cas_root))
                .expect("issue unrelated handoff")
        )
        .expect("serialize unrelated issuance"),
        serde_json::json!({})
    );
    let other_child_start: crate::hooks::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": other_parent_id,
            "agent_id": "unrelated-verifier-child",
            "agent_type": "task-verifier",
            "cwd": cas_root,
        }))
        .expect("unrelated production-shaped child payload");
    assert_eq!(
        serde_json::to_value(
            crate::hooks::handlers::handle_subagent_start(&other_child_start, Some(&cas_root))
                .expect("bind unrelated child")
        )
        .expect("serialize unrelated child output"),
        serde_json::json!({})
    );
    let unrelated_before: (String, String, String, String) = conn
        .query_row(
            "SELECT c.id, h.state, d.id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1 AND c.verifier_agent_id = ?2
                       AND d.verifier_agent_id = ?2",
            rusqlite::params!["cas-hook-unrelated", "unrelated-verifier-child"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("snapshot unrelated bound authority");
    assert_eq!(unrelated_before.1, "bound");
    assert_eq!(unrelated_before.3, "claimed");

    conn.execute_batch(
        "CREATE TRIGGER fail_verifier_child_registration
             BEFORE INSERT ON agents
             WHEN NEW.id = 'failed-verifier-child'
             BEGIN
                 SELECT RAISE(FAIL, 'injected verifier child registry failure');
             END;",
    )
    .expect("install registry failure injection");
    let failed_child_start: crate::hooks::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "failed-verifier-child",
            "agent_type": "task-verifier",
            "cwd": cas_root,
        }))
        .expect("failed production-shaped child payload");
    let failed_child_output =
        crate::hooks::handlers::handle_subagent_start(&failed_child_start, Some(&cas_root))
            .expect("failure-atomic child denial");
    let failed_child_json =
        serde_json::to_value(failed_child_output).expect("serialize child denial");
    assert!(
        failed_child_json.get("systemMessage").is_some(),
        "registry failure must fail closed: {failed_child_json}"
    );
    assert!(!failed_child_json.to_string().contains(sentinel_text));
    assert!(
        agent_store.get("failed-verifier-child").is_err(),
        "failed registry write must not leave a child row"
    );
    let failed_flow_state: (
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT c.verifier_agent_id, h.verifier_agent_id, h.state,
                        d.verifier_agent_id, d.capability_id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .expect("failure-atomic authority state");
    assert_eq!(
        failed_flow_state,
        (
            None,
            None,
            "pending".to_string(),
            None,
            None,
            "pending".to_string()
        ),
        "registry failure must roll back capability, handoff, and dispatch together"
    );
    let unrelated_after: (String, String, String, String) = conn
        .query_row(
            "SELECT c.id, h.state, d.id, d.state
                 FROM verification_capabilities c
                 JOIN verification_handoffs h ON h.capability_id = c.id
                 JOIN verification_dispatches d ON d.id = c.dispatch_id
                 WHERE c.task_id = ?1 AND c.verifier_agent_id = ?2
                       AND d.verifier_agent_id = ?2",
            rusqlite::params!["cas-hook-unrelated", "unrelated-verifier-child"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("reload unrelated authority");
    assert_eq!(
        unrelated_after, unrelated_before,
        "rollback for one exact flow must not mutate another bound flow"
    );
    conn.execute_batch("DROP TRIGGER fail_verifier_child_registration")
        .expect("remove registry failure injection");

    let child_start: crate::hooks::HookInput =
        serde_json::from_value(serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": parent_id,
            "agent_id": "registered-verifier-child",
            "agent_type": "task-verifier",
            "agent_transcript_path": "/portable/child.jsonl",
            "cwd": cas_root,
            "permission_mode": "default"
        }))
        .expect("deserialize official production-shaped SubagentStart payload");
    let child_output =
        crate::hooks::handlers::handle_subagent_start(&child_start, Some(&cas_root))
            .expect("bind child");
    assert_eq!(
        serde_json::to_value(child_output).expect("serialize child output"),
        serde_json::json!({}),
        "successful bind must not inject model-visible context"
    );

    let child = agent_store
        .get("registered-verifier-child")
        .expect("registered child");
    assert_eq!(child.agent_type, crate::types::AgentType::SubAgent);
    assert_eq!(child.role, AgentRole::Standard);
    assert_eq!(child.parent_id.as_deref(), Some(parent_id));
    let bound_to: String = conn
        .query_row(
            "SELECT verifier_agent_id FROM verification_capabilities WHERE task_id = ?1",
            rusqlite::params!["cas-hook-capability"],
            |row| row.get(0),
        )
        .expect("bound capability");
    assert_eq!(bound_to, child.id);
    let replay_output =
        crate::hooks::handlers::handle_subagent_start(&child_start, Some(&cas_root))
            .expect("replayed child start denial");
    assert!(
        serde_json::to_value(replay_output)
            .expect("serialize replay denial")
            .get("systemMessage")
            .is_some(),
        "an already-bound handoff must remain one-time"
    );

    let parent_transcript = tmp.path().join("parent.jsonl");
    let child_transcript = tmp.path().join("child.jsonl");
    std::fs::write(&parent_transcript, format!("{original_input}\n{value}\n"))
        .expect("parent transcript fixture");
    std::fs::write(
        &child_transcript,
        serde_json::to_string(&child).expect("child session payload"),
    )
    .expect("child transcript fixture");
    let mut pending = vec![tmp.path().to_path_buf()];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(&path)
                    .expect("scan observable surfaces")
                    .filter_map(|entry| entry.ok().map(|entry| entry.path())),
            );
        } else if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes
                    .windows(sentinel.len())
                    .any(|window| window == sentinel),
                "raw sentinel leaked into observable/persisted surface {}",
                path.display()
            );
        }
    }
}

/// cas-beaf incident (cas-06f53): the daemon's bound verifier claimed the
/// dispatch, then the factory supervisor spawned a second task-verifier.
/// That spawn is refused while the bound verifier runs, and allowed again
/// once it has finished.
#[test]
fn factory_verifier_spawn_waits_for_the_running_bound_verifier_cas_beaf() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agents = open_agent_store(&cas_root).expect("agent store");
    let owner = Agent::new_with_role("factory-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    agents.register(&owner).expect("register supervisor");
    open_task_store(&cas_root)
        .expect("task store")
        .add(&Task::new("cas-beaf-two".into(), "Two verifiers".into()))
        .expect("task");
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_root, "cas-beaf-two", &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    )
    .expect("dispatch");
    let bound = Agent::new_sub_agent(format!("task-verifier-{}", dispatch.id), "task-verifier".into(), owner.id.clone());
    cas_store::issue_server_verifier_handoff(&cas_root, "cas-beaf-two", &dispatch.id, &owner.id, "daemon")
        .expect("handoff");
    cas_store::bind_server_verifier_handoff_and_register_child(&cas_root, &owner.id, &bound)
        .expect("bound verifier claims the dispatch");

    let mut input = crate::hooks::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.session_id = owner.id.clone();
    input.agent_role = Some("supervisor".into());
    input.cwd = tmp.path().to_string_lossy().to_string();
    input.tool_name = Some("Agent".to_string());
    input.tool_use_id = Some("tool-use-second-verifier".to_string());
    input.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier", "prompt": "Verify task cas-beaf-two"
    }));
    let decision = |input: &crate::hooks::HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).expect("pretool"))
            .expect("serialize")["hookSpecificOutput"]
            .clone()
    };
    let refused = decision(&input);
    assert_ne!(refused["permissionDecision"], "deny", "{refused}");
    assert!(refused["additionalContext"].as_str().is_some_and(|context| crate::gates::codes_in(context).contains(&"H-34")), "{refused}");

    agents.graceful_shutdown(&bound.id).expect("bound verifier finished");
    assert_ne!(decision(&input)["permissionDecision"], "deny");
}
