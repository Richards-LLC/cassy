//! Own-account transcript queries cross the real coordination/mailbox boundary.
use crate::test_env_guard::TestEnvGuard;
use cas::cloud::{CloudConfig, peer_mailbox::PeerMailboxRuntime};
use cas::mcp::{CasCore, CasService};
use cas::store::{init_cas_dir, open_agent_store, open_prompt_queue_store};
use cas::types::{Agent, AgentRole};
use rmcp::{handler::server::wrapper::Parameters, model::ContentBlock};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn text(result: rmcp::model::CallToolResult) -> String {
    result
        .content
        .into_iter()
        .filter_map(|item| match item {
            ContentBlock::Text(t) => Some(t.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn own_account_peer_transcript_is_bounded_redacted_and_daemon_served_cas_02c5() {
    use clap::Parser;
    let cli = cas::cli::Cli::try_parse_from([
        "cas",
        "peers",
        "--peer",
        "remote-sup@remote",
        "--transcript",
        "/mcp",
        "--session-id",
        "current",
        "--context",
        "2",
    ])
    .unwrap();
    assert!(matches!(cli.command, Some(cas::cli::Commands::Peers(_))));
    let env = TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let a = init_cas_dir(local.path()).unwrap();
    let b = init_cas_dir(remote.path()).unwrap();
    for (root, repo) in [
        (&a, "github.com/acme/local"),
        (&b, "github.com/acme/remote"),
    ] {
        cas::cloud::set_canonical_id_in_config_toml(root, repo).unwrap();
        CloudConfig {
            endpoint: server.uri(),
            token: Some("fixture-token".into()),
            ..Default::default()
        }
        .save_to_cas_dir(root)
        .unwrap();
    }
    for (root, id, name, session) in [
        (&a, "local", "local-sup", "local-factory"),
        (&b, "remote", "remote-sup", "remote-factory"),
    ] {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = AgentRole::Supervisor;
        agent.factory_session = Some(session.into());
        agent.cc_session_id = Some("transcript-session".into());
        open_agent_store(root).unwrap().register(&agent).unwrap();
    }
    let slug = cas::factory_context_reset::claude_project_slug(remote.path().to_str().unwrap());
    let transcript = env
        .home()
        .join(".claude/projects")
        .join(slug)
        .join("transcript-session.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let user = |text: &str| json!({"type":"user", "message":{"role":"user", "content":text}});
    let not_chat = [
        json!({"type":"attachment", "attachment":{"type":"nested_memory",
            "files":[{"path":"memory.md", "content":"NOT-CHAT loaded file /mcp"}]}}),
        json!({"type":"system", "subtype":"informational", "content":"NOT-CHAT system /mcp"}),
        json!({"type":"api-request-shape", "sessionId":"transcript-session", "version":"2.1.339",
            "shape":{"system":[{"type":"text","text":"NOT-CHAT use /mcp to manage servers"}],
                "tools":(0..300).map(|i| json!({"name":format!("mcp__cas__tool_{i}"),
                    "description":"NOT-CHAT /mcp tool","input_schema":{"type":"object"}})).collect::<Vec<_>>()}}),
        json!({"type":"api-request-blob", "sessionId":"transcript-session",
            "message":{"role":"user","content":[{"type":"text","text":"NOT-CHAT blob /mcp"}]}}),
    ]
    .map(|record| record.to_string())
    .join("\n");
    let original = format!(
        "{}\n{}{}\n{}\n{}\n{}\n{}",
        user("OLD-MATCH /mcp"),
        (user("padding").to_string() + "\n").repeat(100_000),
        json!({"type":"user", "password":"fixture-secret"}),
        json!({"type":"user", "message":{"role":"user", "content":[{"type":"tool_result",
            "content":"Authorization: Bearer fixture.token.value"}]}}),
        not_chat,
        json!({"type":"assistant", "message":{"role":"assistant",
            "content":[{"type":"text", "text":"ASSISTANT-MATCH /mcp"}]}}),
        (user("/mcp reload recorded").to_string() + "\n").repeat(10_000)
    );
    std::fs::write(&transcript, &original).unwrap();
    let row = |id: &str, name: &str, owner: &str, repo: &str| {
        json!({
            "id":id, "name":name, "user_id":owner, "agent_type":"primary", "status":"active",
            "last_heartbeat":chrono::Utc::now().to_rfc3339(), "active_tasks":0, "machine_id":id,
            "metadata":{"role":"supervisor", "canonical_id":repo, "hostname":id,
                "factory_session":format!("{id}-factory")}
        })
    };
    Mock::given(method("GET"))
        .and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"agents":[
            row("local","local-sup","owner","github.com/acme/local"),
            row("remote","remote-sup","owner","github.com/acme/remote"),
            row("foreign","foreign-sup","other-owner","github.com/acme/remote")
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id":"query-1","status":"queued"})),
        )
        .mount(&server)
        .await;
    let core = CasCore::with_daemon(a.clone(), None, None);
    core.set_agent_id_for_testing("local".into());
    let service = CasService::new(core, None);
    let request = |peer: &str, session: &str| {
        serde_json::from_value(json!({
        "action":"peer_transcript", "peer":peer, "session_id":session, "message":"/mcp", "limit":2
    })).unwrap()
    };
    assert!(
        service
            .coordination(Parameters(request("foreign-sup@foreign", "current")))
            .await
            .is_err()
    );
    assert!(
        service
            .coordination(Parameters(request("remote-sup@remote", "../../secret")))
            .await
            .is_err()
    );
    let queued = text(
        service
            .coordination(Parameters(request("remote-sup@remote", "current")))
            .await
            .unwrap(),
    );
    assert!(
        queued.contains("query-1") && queued.contains("inbox_poll"),
        "{queued}"
    );
    let sent: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/api/peer-messages")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 1, "foreign/invalid requests must not send");
    assert_eq!(sent[0]["scope"], "user");
    let body = sent[0]["body"].as_str().unwrap();
    assert!(body.starts_with("<cas-peer-intent kind=\"quiet\"/>\n"));
    let incoming = |id: &str, scope: &str| {
        json!({
            "id":id, "project_id":"github.com/acme/local", "recipient_agent_id":"remote",
            "sender_agent_id":"local", "sender_name":"local-sup", "sender_machine_id":"local",
            "body":body, "summary":"transcript query", "created_at":chrono::Utc::now().to_rfc3339(), "scope":scope
        })
    };
    let mut foreign = incoming("team-query", "project");
    foreign["project_id"] = json!("github.com/acme/remote");
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/claim"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"messages":[incoming("query-1","user"),foreign]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages/ack"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":[
            {"id":"query-1","status":200},{"id":"team-query","status":200}
        ]})))
        .mount(&server)
        .await;
    let remote_root = b.clone();
    let report = tokio::task::spawn_blocking(move || {
        PeerMailboxRuntime::start(&remote_root, "remote-factory")
            .unwrap()
            .tick_blocking()
    })
    .await
    .unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!((report.delivered, report.rejected), (1, 1), "{report:?}");
    assert!(
        open_prompt_queue_store(&b)
            .unwrap()
            .peek_all(10)
            .unwrap()
            .is_empty(),
        "daemon must serve without prompting the peer"
    );
    let sent: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/api/peer-messages")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(
        sent.len(),
        2,
        "non-user scope must not receive transcript data"
    );
    assert_eq!(sent[1]["recipient_agent_id"], "local");
    assert_eq!(sent[1]["in_reply_to"], "query-1");
    assert_eq!(sent[1]["scope"], "user");
    let excerpt = sent[1]["body"].as_str().unwrap();
    assert!(excerpt.len() <= 8192, "{} bytes", excerpt.len());
    assert!(
        excerpt.contains("/mcp reload recorded") && excerpt.contains("[REDACTED"),
        "{excerpt}"
    );
    assert!(
        excerpt.contains("scan_truncated=true") && excerpt.contains("output_truncated=true"),
        "{excerpt}"
    );
    assert!(excerpt.contains("ASSISTANT-MATCH"), "{excerpt}");
    for secret in [
        "fixture-secret",
        "fixture.token.value",
        "OLD-MATCH",
        "NOT-CHAT",
    ] {
        assert!(!excerpt.contains(secret), "{secret}");
    }
    assert_eq!(std::fs::read_to_string(transcript).unwrap(), original);
}

#[tokio::test]
async fn worker_reads_only_its_own_supervisors_transcript_cas_0fec() {
    use rmcp::model::ErrorCode;
    let env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = init_cas_dir(dir.path()).unwrap();
    for (id, name, role, factory) in [
        ("sup", "sup-1", AgentRole::Supervisor, "fs-1"),
        ("other", "sup-2", AgentRole::Supervisor, "fs-2"),
        ("worker", "wrk-1", AgentRole::Worker, "fs-1"),
        ("std", "std-1", AgentRole::Standard, "fs-1"),
    ] {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = role;
        agent.factory_session = Some(factory.into());
        agent.cc_session_id = Some(format!("{id}-session"));
        open_agent_store(&root).unwrap().register(&agent).unwrap();
    }
    // A registered Codex or Grok supervisor writes `supervisor_cli`, never
    // `worker_cli`. `bare` is a Codex supervisor not yet bound to its rollout.
    for (id, cli, session) in [
        ("cx", "codex", "0198a000-cx"),
        ("gk", "grok", "0198b000-gk"),
        ("bare", "codex", "codex-bare"),
    ] {
        let mut supervisor = Agent::new(id.into(), format!("{id}-sup"));
        supervisor.role = AgentRole::Supervisor;
        supervisor.cc_session_id = Some(session.into());
        supervisor
            .metadata
            .insert("supervisor_cli".into(), cli.into());
        let mut worker = Agent::new(format!("{id}-w"), format!("{id}-wrk"));
        worker.role = AgentRole::Worker;
        for agent in [&mut supervisor, &mut worker] {
            agent.factory_session = Some(format!("fs-{id}"));
            open_agent_store(&root).unwrap().register(agent).unwrap();
        }
    }
    let user = |text: String| json!({"type":"user", "message":{"role":"user", "content":text}});
    let mut records = vec![
        user("OWN-MATCH /mcp".into()),
        json!({"type":"user", "password":"fixture-secret", "message":{"role":"user", "content":"/mcp"}}),
    ];
    records.extend((0..400).map(|i| user(format!("/mcp filler {i} {}", "x".repeat(60)))));
    let slug = cas::factory_context_reset::claude_project_slug(dir.path().to_str().unwrap());
    let transcript = env
        .home()
        .join(".claude/projects")
        .join(slug)
        .join("sup-session.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let records: Vec<_> = records.iter().map(Value::to_string).collect();
    std::fs::write(transcript, records.join("\n") + "\n").unwrap();
    // Native layouts: Codex rollouts are named by the thread id and open with
    // that thread's id and the cwd; Grok keeps one directory per session id
    // under the cwd.
    let meta = |thread: &str| {
        json!({"type":"session_meta", "payload":{"id":thread, "cwd":dir.path()}}).to_string()
    };
    let body = records.join("\n") + "\n";
    let rollouts = env.home().join(".codex/sessions/2026/12/07");
    std::fs::create_dir_all(&rollouts).unwrap();
    std::fs::write(
        rollouts.join("rollout-2026-12-07T00-00-00-0198a000-cx.jsonl"),
        format!("{}\n{body}", meta("0198a000-cx")),
    )
    .unwrap();
    // Same cwd, other session: a cwd match alone must not disclose this one.
    std::fs::write(
        rollouts.join("rollout-2026-12-07T00-00-01-0198c000-other.jsonl"),
        format!("{}\n{body}", meta("0198c000-other")),
    )
    .unwrap();
    let grok = env
        .home()
        .join(".grok/sessions")
        .join(dir.path().to_str().unwrap().replace('/', "%2F"))
        .join("0198b000-gk");
    std::fs::create_dir_all(&grok).unwrap();
    std::fs::write(grok.join("updates.jsonl"), &body).unwrap();

    let dispatch = |caller: &str, args: Value| {
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing(caller.into());
        let service = CasService::new(core, None);
        let request = serde_json::from_value(args).unwrap();
        async move { service.coordination(Parameters(request)).await }
    };
    for missing in ["peer", "message"] {
        let mut args = json!({"action":"peer_transcript", "peer":"supervisor", "message":"/mcp"});
        args.as_object_mut().unwrap().remove(missing);
        let error = dispatch("worker", args).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let example = serde_json::from_str(error.message.lines().last().unwrap()).unwrap();
        let reply = text(dispatch("worker", example).await.unwrap());
        assert!(reply.contains("OWN-MATCH"), "{reply}");
    }

    let call = |caller: &str, peer: &str, session: &str| {
        dispatch(caller, json!({
            "action":"peer_transcript", "peer":peer, "session_id":session, "message":"/mcp", "limit":0
        }))
    };
    for (caller, peer) in [
        ("worker", "sup-1"),
        ("worker", "supervisor"),
        ("cx-w", "supervisor"),
        ("gk-w", "supervisor"),
    ] {
        let reply = text(call(caller, peer, "current").await.unwrap());
        assert!(reply.contains("OWN-MATCH"), "{reply}");
        assert!(!reply.contains("fixture-secret"), "{reply}");
        assert!(reply.contains("output_truncated=true"), "{reply}");
        assert!(reply.len() <= 8192, "{} bytes", reply.len());
    }
    for (caller, peer, session) in [
        ("worker", "sup-2", "current"),
        ("worker", "sup-1", "sup-session"),
        ("worker", "wrk-1", "current"),
        ("std", "sup-1", "current"),
    ] {
        let error = call(caller, peer, session).await.unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::INVALID_REQUEST,
            "{caller} {peer} {session}"
        );
    }
    // Registered and on this machine, but no rollout is named for its session:
    // the other Codex rollout sharing its cwd stays unreadable.
    let error = call("bare-w", "supervisor", "current").await.unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
}
