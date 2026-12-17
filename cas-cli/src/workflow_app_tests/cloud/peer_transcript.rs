//! `cloud::peer_mailbox::transcript` through the `cas` application: the
//! transcript path and secret redaction come from the application's hooks.

use crate::cloud::peer_mailbox::MailboxHooks;
use crate::cloud::peer_mailbox::transcript::*;
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole};

fn agy_supervisor(session: &str) -> Agent {
    let mut agent = Agent::new(format!("cc-{session}"), "supervisor-1".into());
    agent.role = AgentRole::Supervisor;
    agent.cc_session_id = Some(session.into());
    agent.metadata.insert("supervisor_cli".into(), "agy".into());
    agent
}

fn query(pattern: &str) -> Query {
    Query {
        session: "current".into(),
        pattern: pattern.into(),
        context: 0,
    }
}

/// agy's own conversation id is not the Cassy session id; the pairing the
/// hooks recorded finds the transcript, and a session sharing the machine
/// but with no pairing reads nothing.
#[test]
fn an_agy_supervisor_excerpt_reads_its_own_redacted_conversation_only() {
    let env = TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("proj")).unwrap();
    let state = cas_pty::agy_state_dir().unwrap();
    let logs = state.join("brain/conv-mine/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("transcript.jsonl"),
        concat!(
            r#"{"step":"USER_INPUT","text":"ship the widget fix","api_key":"hunter2-planted"}"#,
            "\n",
            r#"{"step":"PLANNER_RESPONSE","text":"unrelated reply"}"#,
            "\n",
        ),
    )
    .unwrap();
    cas_pty::record_agy_conversation_in(&state, "cas-sup-1", "conv-mine").unwrap();

    let hooks = &MailboxHooks::APPLICATION;
    let (session, text, scan_truncated) =
        excerpt(hooks, &root, &agy_supervisor("cas-sup-1"), &query("widget")).unwrap();
    assert_eq!(session, "cas-sup-1");
    assert!(text.contains("ship the widget fix"), "{text}");
    assert!(!text.contains("hunter2-planted"), "{text}");
    assert!(!text.contains("unrelated reply"), "{text}");
    assert!(!scan_truncated);

    let refused = excerpt(hooks, &root, &agy_supervisor("cas-sup-2"), &query("widget")).unwrap_err();
    assert_eq!(refused, "transcript is unavailable");
}

#[test]
fn a_supervisor_reads_its_own_worker_only() {
    let mut env = TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("proj")).unwrap();
    let state = cas_pty::agy_state_dir().unwrap();
    let logs = state.join("brain/conv-worker/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("transcript.jsonl"),
        concat!(
            r#"{"step":"USER_INPUT","text":"park the widget task"}"#,
            "\n"
        ),
    )
    .unwrap();
    cas_pty::record_agy_conversation_in(&state, "cas-wrk-1", "conv-worker").unwrap();
    cas_pty::record_agy_conversation_in(&state, "cas-wrk-2", "conv-worker").unwrap();
    let clone = env.home().join("proj");
    let agent = |id: &str, name: &str, role: AgentRole, factory: &str, cli: &str| {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = role;
        agent.factory_session = Some(factory.into());
        agent.cc_session_id = Some(id.into());
        agent.metadata.insert("worker_cli".into(), cli.into());
        agent
            .metadata
            .insert("clone_path".into(), clone.to_string_lossy().into_owned());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&agent)
            .unwrap();
    };
    agent("cas-sup-1", "sup", AgentRole::Supervisor, "fs-1", "agy");
    agent("cas-wrk-1", "mine", AgentRole::Worker, "fs-1", "agy");
    agent("cas-wrk-2", "theirs", AgentRole::Worker, "fs-2", "agy");
    // cas-8681a: a factory Codex worker is registered under a synthetic
    // session and runs under a named CODEX_HOME. Codex names each rollout by
    // its own UUIDv7 thread. The worker's thread is older than the 200 newest
    // rollouts, all foreign threads sharing its cwd, and a newer file carries
    // its thread's name over another thread's metadata.
    let codex = "codex-golden-sparrow-18-6f1c2d3e-5b4a-4c3d-9e8f-7a6b5c4d3e2f";
    agent(codex, "codex", AgentRole::Worker, "fs-1", "codex");
    let named_home = env.home().join("codex-named");
    let store = crate::store::open_agent_store(&root).unwrap();
    let mut row = store.get(codex).unwrap();
    row.metadata.insert(
        "worker_account_dir".into(),
        named_home.to_string_lossy().into_owned(),
    );
    store.register(&row).unwrap();
    let rollout = |day: &str, name: &str, id: &str, marker: &str| {
        let dir = named_home.join("sessions").join(day);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-12-16T01-00-00-{name}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":clone,"source":"cli"}}),
                serde_json::json!({"type":"user","text":marker}),
            ),
        )
        .unwrap();
        path
    };
    let thread = "019f84af-3121-7950-ba14-b01db2dad6c7";
    let own = rollout("2026/12/15", thread, thread, "OWN_THREAD_MARKER");
    std::fs::File::options()
        .write(true)
        .open(&own)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(86_400))
        .unwrap();
    for index in 0..=200 {
        let foreign = format!("019f84b0-1d2e-7f00-8a3b-{index:012}");
        rollout("2026/12/16", &foreign, &foreign, "OTHER_SESSION_MARKER");
    }
    let other = "019f84b2-0000-7000-8000-000000000001";
    rollout("2026/12/17", thread, other, "MISLEADING_NAME_MARKER");

    let Ok(reply) = request(&root, "cas-sup-1", "mine", "current", "widget", 0) else {
        panic!("own worker is read in place");
    };
    assert_eq!(reply.status(), "ok");
    assert!(reply.into_text().contains("park the widget task"));
    assert!(matches!(
        request(&root, "cas-sup-1", "mine", "cas-wrk-1", "widget", 0),
        Err(Refused::Forbidden(_))
    ));
    assert!(request(&root, "cas-sup-1", "theirs", "current", "widget", 0).is_err());
    // Without the pairing its hook records, the same-cwd thread is never read.
    assert!(request(&root, "cas-sup-1", "codex", "current", "MARKER", 0).is_err());

    env.set("CAS_HOOK_HARNESS", "codex");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_SESSION_ID", codex);
    env.set("CODEX_HOME", &named_home);
    let payload = serde_json::json!({"session_id": thread, "hook_event_name": "SessionStart"});
    crate::cli::hook::record_codex_thread("SessionStart", &payload.to_string(), Some(&root));
    let Ok(reply) = request(&root, "cas-sup-1", "codex", "current", "MARKER", 0) else {
        panic!("the recorded Codex thread is read in its named home");
    };
    let text = reply.into_text();
    assert!(text.contains("OWN_THREAD_MARKER"), "{text}");
    assert!(!text.contains("OTHER_SESSION_MARKER"), "{text}");
    assert!(!text.contains("MISLEADING_NAME_MARKER"), "{text}");
}
