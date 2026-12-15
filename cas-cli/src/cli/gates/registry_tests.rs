use cas_store::{EventStore, SqliteEventStore};
use chrono::Utc;

use crate::gates::{Family, REGISTRY, UNCODED, codes_in, facts, override_tag, tag};

/// cas-9293: `cas gates audit` is the fast check over the same scan. An uncoded
/// authority refusal fails it at its file:line; the same source with its code passes.
#[test]
fn gates_audit_refuses_an_uncoded_refusal_and_accepts_a_coded_one() {
    // clap's command builder outgrows the 2 MB test-thread stack in debug builds.
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        use clap::Parser;
        let fixture = tempfile::tempdir().unwrap();
        let source_dir = fixture.path().join("cas-cli/src/cli");
        std::fs::create_dir_all(&source_dir).unwrap();
        let audit = |refusal: &str| {
            let source = format!("// gate[G-01 close]: Fixture policy\nfn other() {{ tag(\"G-01\", \"x\"); }}\nfn probe() {{\n    let role = std::env::var(\"CAS_AGENT_ROLE\");\n    if role == Worker {{ return {refusal}; }}\n}}\n");
            std::fs::write(source_dir.join("gates_cmd.rs"), source).unwrap();
            let root = fixture.path().to_str().unwrap();
            let cli = crate::cli::Cli::try_parse_from(["cas", "gates", "audit", "--root", root]).unwrap();
            let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("not a gates command"); };
            crate::cli::gates_cmd::execute(command, &cli, None)
        };
        let error = format!("{:#}", audit(r#"Err("denied")"#).unwrap_err());
        assert!(error.contains("cas-cli/src/cli/gates_cmd.rs:5"), "{error}");
        audit(r#"Err(tag("G-01", "denied"))"#).unwrap();
    }).unwrap().join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

/// A refusal, its override and a declared false positive are counted under
/// the refused code; a refusal with no code is counted as uncoded.
#[test]
fn refusals_overrides_and_false_positives_are_counted_per_code() {
    // In debug builds the body's async frame plus clap's command builder, one
    // frame per `Cli` subcommand, outgrow the 2 MB test-thread stack.
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
            .block_on(refusals_overrides_and_false_positives_body())
    }).unwrap().join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

async fn refusals_overrides_and_false_positives_body() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set("CAS_ROOT", dir.path());
    let store = SqliteEventStore::open(dir.path()).unwrap();
    store.init().unwrap();
    let before = Utc::now() - chrono::Duration::seconds(1);
    let code = REGISTRY.iter().find(|row| row.family() == Family::Gate).unwrap().code;

    facts::record_refusal(&store, Some("cas-1"), &tag(code, "REFUSED")).unwrap();
    facts::record_refusal(&store, Some("cas-1"), "a refusal without a code").unwrap();
    facts::record_refusal(&store, Some("cas-1"), &tag(code, "REFUSED again")).unwrap();
    assert_eq!(facts::record_override(&store, "cas-1", "reviewed-drop: abc").unwrap(), vec![code]);
    facts::record_false_positive(&store, code, Some("cas-1"), "fixture was right").unwrap();
    assert!(facts::record_false_positive(&store, "G-999", None, "x").is_err());

    let counts = facts::summarize(&store, before).unwrap();
    assert_eq!(counts[code], facts::Counts { refused: 2, overridden: 1, false_positive: 1, shadowed: 0 });
    assert_eq!(counts[UNCODED].refused, 1);

    // Replay the denied CLI command through its parser, handler and existing
    // shared refusal observer; the authority refusal must count exactly once.
    use clap::Parser;
    env.set("CAS_AGENT_ROLE", "worker");
    let cli = crate::cli::Cli::try_parse_from([
        "cas", "gates", "false-positive", code, "--reason", "fixture",
    ]).unwrap();
    let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("not a gates command"); };
    let error = crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap_err();
    facts::observe_refusal(dir.path(), None, &format!("{error:#}"));
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-153"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Exercise the real MCP transport/router with a non-task tool, so a
    // per-task observer cannot make the boundary test pass.
    use rmcp::ServiceExt;
    let core = crate::mcp::CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    use cas_store::{AgentStore, TaskStore};
    use cas_types::{Agent, AgentRole, Task, TaskStatus, Priority};
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    std::fs::write(dir.path().join("config.toml"), "[verification]\nenabled=true\n[qa]\nmode='per_task'\n").unwrap();
    crate::store::open_store(dir.path()).unwrap().init().unwrap();
    crate::store::open_rule_store(dir.path()).unwrap().init().unwrap();
    crate::store::open_skill_store(dir.path()).unwrap().init().unwrap();
    let agents = crate::store::open_agent_store(dir.path()).unwrap();
    agents.init().unwrap();
    let mut actor = Agent::new_with_role("gate-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    actor.metadata.insert("supervisor_cli".into(), "codex".into());
    agents.register(&actor).unwrap();
    core.set_agent_id_for_testing("gate-supervisor".into());
    assert!(core.load_config().verification_enabled());
    crate::store::open_verification_store(dir.path()).unwrap();
    let tasks = crate::store::open_task_store(dir.path()).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-override".into(), "External repair measured".into());
    task.priority = Priority(0);
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/proof".into());
    tasks.add(&task).unwrap();
    let service = crate::mcp::tools::service::CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let work = service.tool_work.clone();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        service.serve(server_io).await.unwrap().waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "name":"verification", "arguments":{"action":"batch_receipt"},
    })).unwrap();
    let response = client.call_tool(request).await;
    assert!(response.is_err());
    assert!(codes_in(&format!("{response:?}")).contains(&"G-116"));
    let request = serde_json::from_value(serde_json::json!({
        "name":"task", "arguments":{"action":"show", "id":"cas-does-not-exist"},
    })).unwrap();
    let response = client.call_tool(request).await;
    assert!(response.as_ref().map_or(true, |answer| answer.is_error == Some(true)));
    work.wait_idle().await;
    let uncoded = store.list_by_type(cas_types::EventType::GateRefused, 100).unwrap().into_iter()
        .find(|event| event.entity_id == UNCODED && event.metadata.as_ref().is_some_and(|m| m["task_id"] == "cas-does-not-exist"))
        .expect("uncoded MCP refusal must be retained");
    let refusal_id = uncoded.id.to_string();
    let metadata = uncoded.metadata.unwrap();
    assert_eq!(metadata["actor"], "gate-supervisor");
    assert_eq!(metadata["role"], "supervisor");
    assert_eq!(metadata["harness"], "codex");
    assert_eq!(metadata["tool"], "task");
    assert_eq!(metadata["action"], "show");
    let retry_args = serde_json::json!({"action":"close","id":task.id});
    facts::observe_tool_result_as(dir.path(), retry_args.as_object(),
        &Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(tag("G-68","fixture"))])),
        Some(&crate::agent_model::AgentModel::from_agent(&actor)), Some("task"));
    let retry_refusal = store.list_by_type(cas_types::EventType::GateRefused, 100).unwrap().into_iter()
        .find(|event| event.entity_id == "G-68" && event.metadata.as_ref().is_some_and(|m| m["task_id"] == task.id)).unwrap().id.to_string();

    // The real task-close producer must identify the verification gate it
    // waived, and the common MCP observer must persist exactly one fact.
    let request = serde_json::from_value(serde_json::json!({
        "name":"task", "arguments":{"action":"close", "id":task.id,
            "supervisor_override":true, "reason":"External repair measured"},
    })).unwrap();
    let response = client.call_tool(request).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
    // COMMITTED can precede the final router result. Await the production
    // handler-drain signal, including its observer, rather than polling facts.
    work.wait_idle().await;
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-68"),
        Some(&facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 }), "{response:?}; {:?}", tasks.get(&task.id).unwrap().notes);
    let db = rusqlite::Connection::open(dir.path().join("cas.db")).unwrap();
    let recovered = |id: &str| db.query_row("SELECT count(*) FROM efficiency_observations WHERE kind='refusal_recovered' AND observation_key=?1",
        [id], |row| row.get::<_,i64>(0)).unwrap();
    assert_eq!(recovered(&retry_refusal),1);
    assert_eq!(recovered(&refusal_id),0);
    client.cancel().await.unwrap();
    server.await.unwrap();
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-116"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Invalid native input returns H-01 before the inner handle_hook route.
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok("{".into()), true).unwrap();
    assert!(facts::hook_denial(&output).is_some_and(|reason| codes_in(reason).contains(&"H-01")));
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-01"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Drive an allowed stored publication override through the real outer
    // hook path; no Violet operation executes in this fixture.
    let mut epic = Task::new("cas-publication".into(), "Publication fixture".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.pending_verification = true;
    epic.notes = format!("[{}] DECISION: PUBLICATION OVERRIDE: fixture approval", Utc::now().format("%Y-%m-%d %H:%M"));
    tasks.add(&epic).unwrap();
    let input = serde_json::json!({"session_id":"gate-fixture", "cwd":dir.path(), "tool_name":"violet_post",
        "tool_input":{"kind":"file", "deliverable":true, "epic_id":epic.id}}).to_string();
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok(input.clone()), false).unwrap();
    assert!(facts::hook_denial(&output).is_none());
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-07"),
        Some(&facts::Counts { refused: 0, overridden: 1, false_positive: 0, shadowed: 0 }));
    // Task notes are append-preserving; use a fresh epic with no approval.
    epic.id = "cas-publication-held".into();
    epic.notes.clear();
    tasks.add(&epic).unwrap();
    let mut input: serde_json::Value = serde_json::from_str(&input).unwrap();
    input["tool_input"]["epic_id"] = serde_json::json!(epic.id);
    // H-07 is demoted: the call proceeds and its refusal is still one counted fact.
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok(input.to_string()), false).unwrap();
    assert!(facts::hook_denial(&output).is_none());
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-07"),
        Some(&facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 }));

    // The shared observer distinguishes a tagged accepted override from a
    // successful read quoting the same code.
    let override_reply = Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(tag("G-108", "accepted"))]));
    facts::observe_tool_result(dir.path(), None, &override_reply);
    assert!(!facts::summarize(&store, before).unwrap().contains_key("G-108"));
    let arguments = serde_json::json!({"supervisor_override":true,"task_id":"cas-ci","reason":"reviewed"});
    facts::observe_tool_result(dir.path(), arguments.as_object(), &override_reply);
    assert!(!facts::summarize(&store, before).unwrap().contains_key("G-108"));
    let override_reply = Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
        override_tag("G-108", override_tag("G-108", tag("G-108", "accepted"))))]));
    facts::observe_tool_result(dir.path(), None, &override_reply);
    assert_eq!(facts::summarize(&store, before).unwrap()["G-108"],
        facts::Counts { refused: 0, overridden: 1, false_positive: 0, shadowed: 0 });

    // Replay CAS_SKIP_FAST_ROWS through the real hook. Capture only the
    // executable boundary, then dispatch its exact argv through the real CLI
    // parser/handler, so the test needs no separately built cas binary.
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use crate::bounded_process::Command;
        use std::process::Stdio;
        use clap::Parser;

        assert!(Command::new("git").args(["init", "-q"]).arg(dir.path()).status().unwrap().success());
        let fake_cas = dir.path().join("fixture-cas");
        let argv = dir.path().join("argv");
        std::fs::write(&fake_cas, "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$FACT_ARGS\"\n").unwrap();
        std::fs::set_permissions(&fake_cas, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = dir.path().join("fast-rows-pre-push.sh");
        std::fs::write(&script, include_str!("../../../../scripts/fast-rows-pre-push.sh")).unwrap();
        std::fs::write(dir.path().join("worker-run.sh"), include_str!("../../../../scripts/worker-run.sh")).unwrap();
        for accepts_fact in [true, false] {
            if !accepts_fact {
                std::fs::write(&fake_cas, "#!/bin/sh\nexit 1\n").unwrap();
            }
            let mut hook = Command::new("bash").arg(&script).current_dir(dir.path())
                .env("CAS_BIN", &fake_cas).env("FACT_ARGS", &argv).env_remove("CAS_ROOT")
                .env("CAS_SKIP_FAST_ROWS", "fixture hotfix")
                .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            writeln!(hook.stdin.take().unwrap(), "refs/heads/factory/fixture {} refs/heads/factory/fixture {}", "1".repeat(40), "0".repeat(40)).unwrap();
            let result = hook.wait_with_output().unwrap();
            assert_eq!(result.status.success(), accepts_fact, "{}", String::from_utf8_lossy(&result.stderr));
            if accepts_fact {
                let captured = std::fs::read(&argv).unwrap();
                let args = std::iter::once("cas".to_string()).chain(captured.split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8(arg.to_vec()).unwrap()));
                let cli = crate::cli::Cli::try_parse_from(args).unwrap();
                let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("hook did not invoke gates"); };
                crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap();
            } else {
                assert!(codes_in(&String::from_utf8_lossy(&result.stderr)).contains(&"H-38"));
            }
        }
        // Refusal reporters must call the fact CLI, but neither a missing
        // executable nor a failed recording may replace the original exit.
        std::fs::write(&fake_cas, "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$FACT_ARGS\"\n").unwrap();
        let release = dir.path().join("release.sh");
        std::fs::write(&release, include_str!("../../../../scripts/release.sh")).unwrap();
        assert!(Command::new("git").current_dir(dir.path())
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-qm", "fixture"])
            .status().unwrap().success());
        assert!(Command::new("git").current_dir(dir.path()).args(["checkout", "--detach", "-q"]).status().unwrap().success());
        for (reporter, code) in [(&release, "C-34"), (&script, "H-38")] {
            std::fs::remove_file(&argv).ok();
            let mut child = Command::new("bash").arg(reporter).current_dir(dir.path())
                .env("CAS_BIN", &fake_cas).env("FACT_ARGS", &argv).env_remove("CAS_SKIP_FAST_ROWS")
                .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            if reporter == &script {
                writeln!(child.stdin.take().unwrap(), "factory/f {} refs/heads/factory/f {}", "1".repeat(40), "0".repeat(40)).unwrap();
            }
            let result = child.wait_with_output().unwrap();
            assert_eq!(result.status.code(), Some(1));
            assert!(codes_in(&String::from_utf8_lossy(&result.stderr)).contains(&code));
            let captured = std::fs::read(&argv).expect("refusal reporter did not invoke the fact CLI");
            let args = std::iter::once("cas".to_string()).chain(captured.split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8(arg.to_vec()).unwrap()));
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("reporter did not invoke gates"); };
            crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap();
            assert_eq!(facts::summarize(&store, before).unwrap()[code].refused, 1);

            let failed = dir.path().join("failed-cas");
            std::fs::write(&failed, "#!/bin/sh\nexit 7\n").unwrap();
            std::fs::set_permissions(&failed, std::fs::Permissions::from_mode(0o755)).unwrap();
            for bin in [failed, dir.path().join("missing-cas")] {
                let mut child = Command::new("bash").arg(reporter).current_dir(dir.path())
                    .env("CAS_BIN", bin).env_remove("CAS_SKIP_FAST_ROWS")
                    .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
                if reporter == &script {
                    writeln!(child.stdin.take().unwrap(), "factory/f {} refs/heads/factory/f {}", "1".repeat(40), "0".repeat(40)).unwrap();
                }
                assert_eq!(child.wait_with_output().unwrap().status.code(), Some(1));
            }
        }
        let counts = facts::summarize(&store, before).unwrap();
        assert_eq!(counts["H-38"], facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 });
    }
    assert!(facts::summarize(&store, Utc::now() + chrono::Duration::seconds(5)).unwrap().is_empty());
}
