//! `crates/cas-factory-runtime/src/factory/daemon/runtime/commander_mirror/tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::commander_mirror::scan_supervisor_replies;
use crate::ui::factory::daemon::runtime::commander_mirror::tests::*;
use crate::ui::factory::daemon::runtime::commander_mirror::*;
use cas_store::{AgentStore, OperatorStamp, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use serde_json::Value;
use std::time::Instant;

#[test]
fn completed_factory_turns_write_quality_events_without_commander_mirroring() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        for role in [AgentRole::Supervisor, AgentRole::Worker] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(".cas");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("config.toml"), "[factory]\ncommander_mirror_enabled = false\n").unwrap();
            let queue = SqlitePromptQueueStore::open(&root).unwrap();
            queue.init().unwrap();
            let mut agent = Agent::new_with_role("turn-agent".into(), "turn-worker".into(), role);
            // Factory Codex registrations precede the native rollout UUID.
            agent.cc_session_id = Some(if cli == cas_mux::SupervisorCli::Codex {
                "codex-turn-agent".into()
            } else { "native-ledger-session".into() });
            let cwd = if cli == cas_mux::SupervisorCli::Codex && role == AgentRole::Worker {
                root.join("worktrees/turn-worker")
            } else { temp.path().to_path_buf() };
            std::fs::create_dir_all(&cwd).unwrap();
            if role == AgentRole::Worker {
                agent.metadata.insert("clone_path".into(), cwd.to_string_lossy().into_owned());
            }
            agent.factory_session = Some("factory-1".into());
            let account = temp.path().join("account");
            let prefix = if role == AgentRole::Supervisor { "supervisor" } else { "worker" };
            agent.metadata.insert(format!("{prefix}_cli"), cli.backend().name().into());
            agent.metadata.insert(format!("{prefix}_account_dir"), account.to_string_lossy().into_owned());
            agent.metadata.insert(format!("{prefix}_effort"), "high".into());
            if role == AgentRole::Worker {
                // A lane spawn: the lane rides the real launch env into agent metadata.
                let launch = cas_mux::Mux::new(24, 80).build_add_worker_config(
                    &agent.name, cwd.clone(), None, "supervisor", None,
                    Some(cas_mux::WorkerSpec { cli, lane: Some("heavy".into()), ..Default::default() }));
                let lane = launch.env.iter().find(|(key, _)| key == "CAS_FACTORY_WORKER_LANE").map(|(_, lane)| lane.clone());
                env.set("CAS_FACTORY_WORKER_LANE", lane.expect("a lane spawn exports its lane"));
                subdir_hooks().apply_factory_worker_metadata(&mut agent, None);
                env.remove("CAS_FACTORY_WORKER_LANE");
                let tasks = crate::store::open_task_store_local(&root).unwrap();
                let mut task = cas_types::Task::new("cas-held".into(), "held".into());
                task.status = cas_types::TaskStatus::InProgress;
                task.assignee = Some(agent.name.clone());
                tasks.add(&task).unwrap();
            }
            let id = queue.enqueue_urgent_with_outcome(
                "director", &agent.name, "Review the task", Some("factory-1"),
                None, None, false, Some(&cas_store::QueueOrigin::Daemon),
            ).unwrap().id();
            // Typed daemon notice, independent of its rendered body.
            let legacy_lifecycle = cli == cas_mux::SupervisorCli::Claude && role == AgentRole::Supervisor;
            let notice_kind = if legacy_lifecycle { "task_lifecycle" }
                else if role == AgentRole::Supervisor { "merge_ready" } else { "ci_completed" };
            let stored_kind = if role == AgentRole::Supervisor {
                "merge_ready:[\"supervisor-id\",\"cas-task\",\"anchor\"]"
            } else { "ci_completed" };
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
                "UPDATE prompt_queue SET kind = ?1 WHERE id = ?2", rusqlite::params![stored_kind, id]).unwrap();
            if legacy_lifecycle {
                use cas_store::SupervisorQueueStore;
                let notices = cas_store::SqliteSupervisorQueueStore::open(&root).unwrap();
                notices.init().unwrap();
                let event = notices.notify(&agent.id, "task_lifecycle", "{}", cas_store::NotificationPriority::Normal).unwrap();
                rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
                    "UPDATE prompt_queue SET kind = NULL, source = ?1 WHERE id = ?2",
                    rusqlite::params![format!("lifecycle-wake:{event}"), id]).unwrap();
            }
            let prompt = if cli == cas_mux::SupervisorCli::Claude {
                if role == AgentRole::Supervisor {
                    format!("<teammate-message teammate_id=\"director\">\n[cas #{id} agent-authored 0s first]\nReview the task\n</teammate-message>")
                } else { format!("CAS wake: message {id} from director is in your inbox") }
            } else { format!("Message from director: [cas #{id} agent-authored 0s first]\nReview the task") };
            let at = |second| format!("2026-11-02T12:00:{second:02}Z");
            let call = serde_json::json!({"action":"update", "id":"cas-turn-test", "notes":"recorded decision"});
            let mut lines = if cli == cas_mux::SupervisorCli::Claude {
                vec![
                    serde_json::json!({"type":"user","uuid":"turn-1","timestamp":at(0),"message":{"content":prompt}}),
                    serde_json::json!({"type":"assistant","timestamp":at(1),"message":{"id":"msg-1","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":20,"cache_read_input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","id":"call-1","name":"mcp__cs__task","input":call}]}}),
                    serde_json::json!({"type":"user","timestamp":at(2),"message":{"content":[{"type":"tool_result","tool_use_id":"call-1","is_error":false,"content":"updated"}]}}),
                    serde_json::json!({"type":"assistant","timestamp":at(3),"message":{"id":"msg-1","role":"assistant","model":"claude-opus-5-5","usage":{"input_tokens":20,"cache_read_input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"Updated."}],"stop_reason":"end_turn"}}),
                    serde_json::json!({"type":"system","timestamp":at(3),"subtype":"turn_duration"}),
                ]
            } else {
                vec![
                    serde_json::json!({"type":"session_meta","payload":{"id":"native-ledger-session","cwd":cwd,"source":"cli"}}),
                    serde_json::json!({"type":"event_msg","timestamp":at(0),"payload":{"type":"task_started","turn_id":"turn-1"}}),
                    serde_json::json!({"type":"turn_context","timestamp":at(0),"payload":{"turn_id":"turn-1","model":"gpt-6.1-sol","effort":"xhigh"}}),
                    serde_json::json!({"type":"response_item","timestamp":at(0),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}}),
                    serde_json::json!({"type":"response_item","timestamp":at(1),"payload":{"type":"function_call","call_id":"call-1","name":"mcp__cs__task","arguments":call.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at(2),"payload":{"type":"function_call_output","call_id":"call-1","output":"updated"}}),
                    serde_json::json!({"type":"event_msg","timestamp":at(3),"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":30,"cached_input_tokens":10,"output_tokens":5}}}}),
                    serde_json::json!({"type":"event_msg","timestamp":at(3),"payload":{"type":"task_complete","turn_id":"turn-1"}}),
                ]
            };
            if cli == cas_mux::SupervisorCli::Codex {
                for prompt in ["<environment_context>\n<shell>bash</shell>\n</environment_context>", "# AGENTS.md instructions for /repo\n<INSTRUCTIONS>rules</INSTRUCTIONS>"] {
                    lines.insert(2, serde_json::json!({"type":"response_item","timestamp":at(0),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}}));
                }
            }
            let path = if cli == cas_mux::SupervisorCli::Claude {
                account.join("projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy())).join("native-ledger-session.jsonl")
            } else {
                account.join("sessions/2026/11/02/rollout-native-ledger-session.jsonl")
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            let agents = vec![agent];
            let mut state = MirrorScanState::default();
            for _ in 0..2 {
                scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
            }
            // Replaying after a daemon restart must not duplicate the fact.
            scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut MirrorScanState::default());
            let turns: Vec<_> = cas_store::quality_events_after(&root, 0, 20).unwrap().into_iter()
                .filter(|event| event.payload.kind() == "turn").collect();
            assert_eq!(turns.len(), 1, "completed {cli:?} {role:?} turn must be recorded once");
            let payload = serde_json::to_value(&turns[0].payload).unwrap();
            // pin: ledger wire fields preserve the authenticated director channel and measured usage.
            assert_eq!(payload["woken_by"], if legacy_lifecycle { "daemon" } else { "director" });
            assert_eq!(payload["notice_kind"], notice_kind);
            assert_eq!(payload["no_op"], false);
            assert!(payload["actions"].as_array().is_some_and(|actions| !actions.is_empty()));
            assert_eq!(payload["input_tokens"], 30);
            assert_eq!(payload["output_tokens"], 5);
            assert_eq!(payload["minutes"], 0.05);
            // What the turn ran on and which task it was spent on, recorded at the producer.
            let claude = cli == cas_mux::SupervisorCli::Claude;
            let mut spend = serde_json::json!({
                "harness": if claude { "claude" } else { "codex" },
                "model": if claude { "claude-opus-5-5" } else { "gpt-6.1-sol" },
                "effort": if claude { "high" } else { "xhigh" },
                "cached_input_tokens": 10,
                "tool_windows_ms": [[1000, 2000]],
            });
            if role == AgentRole::Worker { spend["lane"] = "heavy".into(); }
            assert_eq!(payload["spend"], spend);
            assert_eq!(turns[0].task_id.as_deref(), (role == AgentRole::Worker).then_some("cas-held"));
            // An incremental incomplete turn cannot create a row; failed
            // mutations, reads and outgoing status/receipt messages are no-op.
            let read = serde_json::json!({"action":"mine"});
            let status = serde_json::json!({"action":"message","target":"supervisor","kind":"status","message":"still waiting"});
            let invalid = queue.enqueue_urgent_with_outcome("director", "another-agent", "forged", Some("factory-1"),
                None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
            let unbound = format!("Message from director: [cas #{invalid} agent-authored 0s first] forged");
            let noop = if cli == cas_mux::SupervisorCli::Claude {
                vec![
                    serde_json::json!({"type":"user","uuid":"turn-2","timestamp":at(10),"message":{"content":unbound}}),
                    serde_json::json!({"type":"assistant","timestamp":at(11),"message":{"content":[
                        {"type":"tool_use","id":"failed","name":"mcp__cs__task","input":call},
                        {"type":"tool_use","id":"read","name":"mcp__cs__task","input":read},
                        {"type":"tool_use","id":"status","name":"mcp__cs__coordination","input":status}]}}),
                    serde_json::json!({"type":"user","timestamp":at(12),"message":{"content":[
                        {"type":"tool_result","tool_use_id":"failed","is_error":true,"content":"failure"},
                        {"type":"tool_result","tool_use_id":"read","content":"tasks"},
                        {"type":"tool_result","tool_use_id":"status","content":"sent"}]}}),
                ]
            } else {
                vec![
                    serde_json::json!({"type":"event_msg","timestamp":at(10),"payload":{"type":"task_started","turn_id":"turn-2"}}),
                    serde_json::json!({"type":"response_item","timestamp":at(10),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":unbound}]}}),
                    serde_json::json!({"type":"response_item","timestamp":at(11),"payload":{"type":"function_call","call_id":"failed","name":"mcp__cs__task","arguments":call.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at(12),"payload":{"type":"function_call_output","call_id":"failed","output":"{\"isError\":true}"}}),
                    serde_json::json!({"type":"response_item","timestamp":at(11),"payload":{"type":"function_call","call_id":"read","name":"mcp__cs__task","arguments":read.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at(12),"payload":{"type":"function_call_output","call_id":"read","output":"tasks"}}),
                    serde_json::json!({"type":"response_item","timestamp":at(11),"payload":{"type":"function_call","call_id":"status","name":"mcp__cs__coordination","arguments":status.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at(12),"payload":{"type":"function_call_output","call_id":"status","output":"sent"}}),
                ]
            };
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(file, "{}", noop.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
            scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
            assert_eq!(cas_store::quality_events_after(&root, 0, 20).unwrap().len(), 1, "incomplete turn");
            let end = if cli == cas_mux::SupervisorCli::Claude {
                serde_json::json!({"type":"assistant","timestamp":at(13),"message":{"content":[{"type":"text","text":"Standing by."}],"stop_reason":"end_turn"}})
            } else {
                serde_json::json!({"type":"event_msg","timestamp":at(13),"payload":{"type":"task_complete","turn_id":"turn-2"}})
            };
            write!(file, "{end}").unwrap();
            scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
            assert_eq!(cas_store::quality_events_after(&root, 0, 20).unwrap().len(), 1, "partial JSONL must wait");
            writeln!(file).unwrap();
            scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
            let rows = cas_store::quality_events_after(&root, 0, 20).unwrap();
            assert_eq!(rows.len(), 2);
            let noop = serde_json::to_value(&rows[1].payload).unwrap();
            assert_eq!(noop["no_op"], true);
            assert_eq!(noop["actions"], serde_json::json!([]));
            assert_eq!(noop["spend"]["tool_windows_ms"], serde_json::json!([[1000, 2000]]));
            assert_eq!(noop["woken_by"], "terminal", "a wrong-recipient envelope is untrusted pane input");
            assert!(noop["input_tokens"].is_null(), "missing usage must stay unknown");
            // Truncation replays with the same natural keys, never duplicates.
            std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
            assert_eq!(cas_store::quality_events_after(&root, 0, 20).unwrap().len(), 2);
        }
    }
}

#[test]
fn a_codex_terminal_model_switch_reaches_the_recorded_identity_cas_b6bb() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut f = TurnFixture::new(cas_mux::SupervisorCli::Codex);
    let account = f.temp.path().join("account").to_string_lossy().into_owned();
    let agent = &mut f.agents[0];
    agent.role = AgentRole::Supervisor;
    agent.cc_session_id = Some("codex-turn-agent".into());
    for (key, value) in [("supervisor_cli", "codex"), ("supervisor_account_dir", account.as_str()),
        ("supervisor_model", "gpt-6.1-sol"), ("supervisor_effort", "high")] {
        agent.metadata.insert(key.into(), value.into());
    }
    let now = chrono::Utc::now();
    agent.registered_at = now - chrono::Duration::hours(1);
    agent.last_heartbeat = now - chrono::Duration::hours(1);
    let mut answering_earlier_registration = agent.clone();
    answering_earlier_registration.id = "turn-agent-earlier".into();
    answering_earlier_registration.registered_at = now - chrono::Duration::hours(2);
    answering_earlier_registration.last_heartbeat = now;
    f.agents.push(answering_earlier_registration);
    let store = crate::store::open_agent_store(&f.root).unwrap();
    for agent in &f.agents { store.register(agent).unwrap(); }
    let session = crate::ui::factory::SessionInfo {
        name: "factory-1".into(),
        metadata: crate::ui::factory::create_metadata("factory-1", std::process::id(), "turn-worker", &[], None, f.temp.path().to_str(), None),
        is_running: true,
        socket_exists: true,
    };
    let recorded = || {
        let shown = subdir_hooks().session_agent_models(&session);
        assert_eq!(shown.iter().map(|agent| agent.id.as_str()).collect::<Vec<_>>(), ["turn-agent-earlier"]);
        (shown[0].model.clone(), shown[0].effort.clone())
    };
    let wake = f.queue.enqueue_urgent_with_outcome("director", "turn-worker", "Review the task", Some("factory-1"),
        None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
    let applied = |thread: &str, model: &str, effort: &str| serde_json::json!({"type":"event_msg","timestamp":"2026-11-02T12:00:02Z",
        "payload":{"type":"thread_settings_applied","thread_id":thread,"thread_settings":{"model":model,"reasoning_effort":effort}}});
    f.append(&[serde_json::json!({"type":"session_meta","payload":{"id":"native-ledger-session","cwd":f.temp.path(),"source":"cli"}}),
        applied("native-ledger-session", "gpt-6.1-sol", "high")]);
    f.append(&f.input("turn-1", &format!("Message from director: [cas #{wake} agent-authored 0s first]\nReview the task"), 0));
    f.append(&f.end("turn-1", "Done.", 1));
    f.append(&[applied("native-ledger-session", "gpt-6.3-astra", "high"), applied("another-thread", "gpt-6-luna", "low")]);
    f.scan();
    assert_eq!(recorded(), (Some("gpt-6.3-astra".into()), Some("high".into())));
    f.state = MirrorScanState::default();
    f.scan();
    assert_eq!(recorded().0.as_deref(), Some("gpt-6.3-astra"));
    for retired in &mut f.agents {
        *retired = store.get(&retired.id).unwrap();
        retired.status = cas_types::AgentStatus::Shutdown;
        store.update(retired).unwrap();
    }
    f.append(&[applied("native-ledger-session", "gpt-6-luna", "low")]);
    f.scan();
    assert_eq!(recorded().0.as_deref(), Some("gpt-6.3-astra"));
}

/// cas-d511: 15 of 27 daemon "no-op" turns in one release merged, spawned, ran a
/// verifier or launched a check through Codex code mode.
/// cas-be9355a1: 45 worker turns in one day launched a detached check whose
/// output went to a log, and were marked idle.
#[test]
fn merges_subagents_and_code_mode_checks_are_turn_actions_cas_d511() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let mut f = TurnFixture::new(cli);
        f.agents[0].machine_id = Some(Agent::get_or_generate_machine_id());
        f.agents[0].metadata.insert("clone_path".into(), f.temp.path().to_string_lossy().into_owned());
        crate::store::open_agent_store(&f.root).unwrap().register(&f.agents[0]).unwrap();
        crate::store::open_task_store_local(&f.root).unwrap();
        let log = f.temp.path().join("a.log");
        std::fs::write(&log, "").unwrap();
        let launch = "cd /w; tail -4 b.log\ncas factory worker-check --cas-root .cas --detach -- nextest run -p cas --lib -E 'test(x)' > a.log 2>&1; echo rc=$?\ngit fetch -q";
        let mention = "rg -n 'cas factory worker-check .* --detach' docs; cas factory worker-check --help; cat a.log";
        let shell = |command: &str| if cli == cas_mux::SupervisorCli::Claude {
            ("Bash", serde_json::json!({"command": command}))
        } else {
            ("exec", Value::String(format!("text(await tools.exec_command({{cmd:{}}}));", Value::from(command))))
        };
        let merge = serde_json::json!({"action": "worktree_merge", "id": "w", "task_id": "cas-1"});
        let read = serde_json::json!({"action": "worker_status"});
        let mut calls: Vec<(&str, &str, Value, bool)> = if cli == cas_mux::SupervisorCli::Claude {
            vec![("merge", "mcp__cas__factory", merge, false), ("read", "mcp__cas__factory", read, true),
                ("verifier", "Agent", serde_json::json!({"subagent_type": "task-verifier", "prompt": "verify"}), false)]
        } else {
            vec![("merge", "mcp__cs__factory", merge, false), ("read", "mcp__cs__factory", read, true),
                ("check", "exec", Value::String("text(await tools.exec_command({cmd:\"tail -4 a.log\"}));\ntext(await tools.exec_command({cmd:\"cargo nextest run -p cas --lib -E 'test(x)' > a.log 2>&1 &\"}));".into()), false),
                ("patch", "exec", Value::String("text(await tools.apply_patch(\"*** Begin Patch\\n*** End Patch\"));".into()), false)]
        };
        for (id, command, no_op) in [("launched", launch, false), ("refused", launch, true), ("mentioned", mention, true)] {
            let (name, input) = shell(command);
            calls.push((id, name, input, no_op));
        }
        for (index, (id, name, input, no_op)) in calls.into_iter().enumerate() {
            let second = index as u32 * 5;
            let at = format!("2026-11-02T12:00:{:02}Z", second + 1);
            let started = DateTime::parse_from_rfc3339(&at).unwrap().with_timezone(&Utc);
            let output = match id {
                "launched" => {
                    crate::factory_worker_runs::record_launch(&f.root, "turn-agent", started).unwrap();
                    "rc=0"
                }
                // A refused foreground check and a failed spawn both leave a run record.
                "refused" => {
                    crate::factory_worker_runs::attend(&f.root, f.temp.path(), None, std::process::id(), started).unwrap().unwrap();
                    crate::factory_worker_runs::register(&f.root, f.temp.path(), &log, started).unwrap().unwrap();
                    "rc=1"
                }
                "mentioned" => "worker-check: detached pid 41 in its own session; this log receives its output and receipt",
                _ => "ok",
            };
            f.append(&f.input(id, "Detached job exited", second));
            f.append(&if cli == cas_mux::SupervisorCli::Claude {
                vec![serde_json::json!({"type":"assistant","timestamp":at,"message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}),
                    serde_json::json!({"type":"user","timestamp":at,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":output}]}})]
            } else if name == "exec" {
                vec![serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"custom_tool_call","call_id":id,"name":name,"input":input}}),
                    serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"custom_tool_call_output","call_id":id,"output":[{"type":"input_text","text":"Script completed"},{"type":"input_text","text":output}]}})]
            } else {
                vec![serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"function_call","call_id":id,"name":name,"arguments":input.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"function_call_output","call_id":id,"output":"ok"}})]
            });
            f.append(&f.end(id, "Done.", second + 2));
            f.scan();
            assert_eq!(f.rows().last().unwrap()["no_op"], no_op, "{cli:?} {id}");
            if id == "launched" {
                assert_eq!(f.rows().last().unwrap()["actions"], serde_json::json!(["check"]), "{cli:?}");
            }
        }
    }
}

/// cas-bfe3: a /mcp reconnect re-registers the supervisor from its launch
/// session id. An answer written after a /clear rebind must still reach
/// Commander once, threaded under the verified question it answers.
#[test]
fn mcp_reconnect_after_clear_keeps_answers_mirrored_cas_bfe3() {
    // GH #1829: the old MCP's end can delete the row before the new one registers.
    for old_mcp_ended in [false, true] {
        reconnect_after_clear_mirrors_the_answer(old_mcp_ended);
    }
}

fn reconnect_after_clear_mirrors_the_answer(old_mcp_ended: bool) {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (temp, root, queue) = terminal_session(vec![]);
    let account = temp.path().join("account");
    for (key, value) in [
        ("CAS_AGENT_ROLE", "supervisor"),
        ("CAS_FACTORY_SESSION", "factory-1"),
        ("CAS_FACTORY_SUPERVISOR_CLI", "claude"),
    ] {
        env.set(key, value);
    }
    env.set("CLAUDE_CONFIG_DIR", &account);
    let agents = SqliteAgentStore::open(&root).unwrap();
    let mut supervisor = agents.get("supervisor-id").unwrap();
    supervisor.cc_session_id = Some("after-clear".into());
    agents.update(&supervisor).unwrap();
    if old_mcp_ended {
        {
            use cas_store::EventStore as _;
            cas_store::SqliteEventStore::open(&root).unwrap().init().unwrap();
        }
        agents.unregister("supervisor-id").unwrap();
    }
    subdir_hooks().register_agent(&root, "supervisor-id", "supervisor");
    // A later registration of the same pane under its new session id
    // shares the transcript; it must not post every answer a second time.
    let mut duplicate = agents.get("supervisor-id").unwrap();
    duplicate.id = "after-clear".into();
    duplicate.registered_at = Utc::now() + chrono::Duration::seconds(1);
    agents.register(&duplicate).unwrap();

    let message = queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", "overall status please", Some("factory-1"),
        None, None, false, None,
        &OperatorStamp {
            operator: "Alice".into(), device_id: "phone".into(), device_label: "phone".into(),
            scopes: vec!["message:send".into()], verified: true,
        },
    ).unwrap();
    let now = Utc::now() + chrono::Duration::seconds(1);
    let at = |offset| (now + chrono::Duration::seconds(offset)).to_rfc3339();
    let directory = account.join("projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
    std::fs::create_dir_all(&directory).unwrap();
    let prompt = format!("[cas #{} operator Alice@phone verified 0s first]\noverall status please", message.id());
    let values = [
        serde_json::json!({"timestamp":at(0),"type":"user","uuid":"question","origin":{"kind":"human"},"message":{"content":prompt}}),
        serde_json::json!({"timestamp":at(1),"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Train is green."}],"stop_reason":"end_turn"}}),
    ];
    std::fs::write(directory.join("after-clear.jsonl"), values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();

    scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents.list(None).unwrap(), &mut MirrorScanState::default());
    let replies = operator_replies(&queue);
    assert_eq!(replies.iter().filter(|reply| reply.message == "Train is green.").count(), 1);
    let answer = replies.iter().find(|reply| reply.message == "Train is green.")
        .expect("the answer after a reconnect must reach Commander");
    assert_eq!(answer.reply_to, Some(message.id()));
    assert_eq!(answer.device_id, "phone");
}

/// cas-1e46: agy writes a step log, not a Claude, Codex or Grok transcript.
/// An agy supervisor's answer to a Commander prompt must reach Commander
/// once, bound to that prompt, also after `/clear` starts a new
/// conversation under the same Cassy session. The fixture is a trimmed
/// real conversation.
#[test]
fn agy_supervisor_answer_reaches_commander_once_cas_1e46() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, queue) = terminal_session(vec![]);
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.cc_session_id = Some("agy-supervisor-1".into());
    agent.metadata.remove("supervisor_cli");
    store.update(&agent).unwrap();
    let send = |body: &str| queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", body, Some("factory-1"),
        None, None, false, None,
        &OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
            device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true },
    ).unwrap().id();
    // agy mints its own conversation id; its hooks record which one this
    // Cassy session runs. The fixture's operator prompt is `#6274`; its
    // step is moved to just after now.
    let state_dir = env.home().join(".gemini/antigravity-cli");
    let now = Utc::now() + chrono::Duration::seconds(1);
    let converse = |conversation: &str, prompt_id: i64| {
        let rows: Vec<Value> = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
            "/../cas-cli/tests/fixtures/agy-commander-transcript.jsonl"))
            .replace("#6274 ", &format!("#{prompt_id} "))
            .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let created = |row: &Value| DateTime::parse_from_rfc3339(row["created_at"].as_str().unwrap()).unwrap();
        let prompt_at = created(rows.iter().find(|row| row["step_index"] == 47).unwrap());
        let transcript = rows.iter().map(|row| {
            let mut row = row.clone();
            row["created_at"] = (now + (created(&row) - prompt_at))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true).into();
            row.to_string() + "\n"
        }).collect::<String>();
        let logs = state_dir.join("brain").join(conversation).join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript.jsonl"), transcript).unwrap();
        cas_pty::record_agy_conversation_in(&state_dir, "agy-supervisor-1", conversation).unwrap();
    };
    let scan = |agent: &Agent, state: &mut MirrorScanState| scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, std::slice::from_ref(agent), state);
    let attached = || crate::factory_daemon_health::CommanderMirror::attached(
        &root, "factory-1", "supervisor");
    let bound = || {
        let replies = operator_replies(&queue);
        assert!(replies.iter().all(|reply| reply.kind == crate::ui::factory::OperatorTurnKind::Answer
            && reply.device_id == "phone"), "only answers mirror; boot and tool steps do not");
        let mut ids: Vec<_> = replies.iter().map(|reply| reply.reply_to).collect();
        ids.sort();
        ids
    };

    let first = send("hello");
    let mut state = MirrorScanState::default();
    scan(&agent, &mut state);
    assert!(!attached());
    assert!(bound().is_empty());
    converse("conv-1", first);
    scan(&agent, &mut state);
    assert!(attached(), "the launch id selects agy before MCP metadata arrives");
    assert_eq!(bound(), [Some(first)]);
    agent.metadata.insert("supervisor_cli".into(), "agy".into());
    store.update(&agent).unwrap();
    state = MirrorScanState::default();
    scan(&agent, &mut state);
    assert_eq!(bound(), [Some(first)], "a daemon restart must not mirror it again");

    // cas-461f: each agy turn is one turn row: its planner responses' usage,
    // model and settled tool calls. A failed call is no action.
    let turns = || cas_store::quality_events_after(&root, 0, 20).unwrap().into_iter()
        .map(|row| serde_json::to_value(row.payload).unwrap()).collect::<Vec<_>>();
    let recorded = turns();
    assert_eq!(recorded.len(), 2, "boot and operator turns, once across a restart: {recorded:#?}");
    let (boot, answer) = (&recorded[0], &recorded[1]);
    assert_eq!(boot["spend"]["harness"], "agy");
    assert_eq!(boot["spend"]["model"], "gemini-4-neon-xhigh");
    assert_eq!((boot["input_tokens"].as_u64(), boot["output_tokens"].as_u64()),
        (Some(8_612 + 10_537 + 14_559 + 2_591 + 155_867), Some(664 + 322 + 151)));
    assert_eq!(boot["spend"]["cached_input_tokens"], 14_559 + 155_867);
    assert_eq!(boot["actions"], serde_json::json!(["task_mutation"]));
    assert_eq!(boot["minutes"], 90.0 / 60.0);
    assert_eq!((answer["woken_by"].as_str(), answer["no_op"].as_bool()), (Some("operator"), Some(false)));
    assert_eq!((answer["input_tokens"].as_u64(), answer["output_tokens"].as_u64()), (Some(3_345 + 152_524), Some(1_076)));

    // `/clear`: a new conversation under the same Cassy session, with the
    // same step indexes and stamps: its answer is still its own turn.
    let second = send("after clear");
    cas_pty::record_agy_conversation_in(&state_dir, "agy-supervisor-1", "conv-2").unwrap();
    assert!(!attached(), "the hook drains mail before the next scan");
    scan(&agent, &mut state);
    assert!(!attached(), "the old log still exists but no longer belongs to this pane");
    converse("conv-2", second);
    scan(&agent, &mut state);
    assert!(attached());
    assert_eq!(bound(), [Some(first), Some(second)]);
    assert_eq!(turns().len(), 4, "the new conversation's turns are their own rows");

    // A typed prompt may pick up Commander mail from PreInvocation or
    // inbox_poll. Neither body appears in the original USER_INPUT.
    let mut expected = vec![Some(first), Some(second)];
    for channel in ["hook", "poll"] {
        let logs = state_dir.join("brain").join(channel).join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");
        let prompt = format!("Check the build via {channel}");
        let terminal = queue.record_terminal_operator_turn("factory-1", &prompt).unwrap();
        let input = serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":1,
            "created_at":Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "content":format!("<USER_REQUEST>{prompt}</USER_REQUEST>")});
        std::fs::write(&path, format!("{input}\n")).unwrap();
        cas_pty::record_agy_conversation_in(&state_dir, "agy-supervisor-1", channel).unwrap();
        scan(&agent, &mut state);
        assert!(attached());
        let earlier = send(&format!("first via {channel}"));
        let question = send(&format!("second via {channel}"));
        let delivered = if channel == "hook" {
            queue.surface_unseen_for_recipient("supervisor", Some("factory-1"), 20)
        } else {
            queue.poll_unseen_for_recipient("supervisor", Some("factory-1"), 20)
        }.unwrap();
        for id in [earlier, earlier, question] {
            queue.record_supervisor_body(delivered.iter().find(|row| row.id == id).unwrap()).unwrap();
        }
        // An exact resend after inbox_poll would reuse the unacked question.
        let transport = send(&format!("transport only via {channel}"));
        assert_ne!(transport, question);
        queue.record_recipient_transport_delivered(transport, "supervisor").unwrap();
        let tool = serde_json::json!({"type":"GENERIC","source":"MODEL","step_index":2,
            "created_at":Utc::now(), "content":format!("[cas #{transport} operator Alice@phone verified]")});
        let answer = serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":3,
            "status":"DONE","created_at":Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "content":format!("Answered via {channel}")});
        std::fs::write(&path, format!("{input}\n{tool}\n{answer}\n")).unwrap();
        scan(&agent, &mut state);
        state = MirrorScanState::default();
        scan(&agent, &mut state);
        expected.push(Some(question));
        assert_eq!(bound(), expected, "{channel} must thread once to the surfaced body");
        let replies = operator_replies(&queue);
        let reply = replies.iter().find(|r| r.reply_to == Some(question)).unwrap();
        assert!(reply.answered_ids.windows(2).all(|ids| ids[0] < ids[1]));
        for id in [terminal, earlier] {
            assert!(reply.answered_ids.contains(&id), "{channel}: {reply:?}");
            assert!(queue.supervisor_answered("factory-1", id).unwrap());
        }
        assert!(!reply.answered_ids.contains(&question));
        assert!(!queue.supervisor_answered("factory-1", transport).unwrap());
    }

    // An explicit reply already reached the phone. One input is on slow
    // polling and the other watch retired at delivery.
    let slow = send("Check tests");
    let retired = send("Check build");
    queue.mark_processed(slow).unwrap();
    queue.mark_transport_delivered(retired).unwrap();
    let mut state = MirrorScanState { poll_clock: Some(Instant::now()), ..Default::default() };
    state.pending_operator_receipts.extend([slow, retired]);
    scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &[], &mut state);
    assert!(state.receipt_next_poll.contains_key(&slow));
    assert_eq!(state.finished_operator_receipts.pop(), Some(retired));
    state.operator_messages.clear();

    let input = serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":1,
        "created_at":Utc::now(), "content":format!("[cas #{slow} operator Alice@phone verified] Check tests\n[cas #{retired} operator Alice@phone verified] Check build")});
    let payload = serde_json::json!({"schema_version":2, "message":"Both passed", "summary":"Passed",
        "device_id":"phone", "reply_to":retired});
    queue.enqueue_with_session("supervisor", "operator", &payload.to_string(), "factory-1").unwrap();
    let answer = serde_json::json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":2,
        "status":"DONE","created_at":Utc::now(), "content":"Both passed"});
    let logs = state_dir.join("brain/explicit/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("transcript.jsonl"), format!("{input}\n{answer}\n")).unwrap();
    cas_pty::record_agy_conversation_in(&state_dir, "agy-supervisor-1", "explicit").unwrap();
    scan(&agent, &mut state);
    let mut updates = state.operator_messages.drain(..)
        .map(|m| (m.notification_id, m.state)).collect::<Vec<_>>();
    updates.sort();
    assert_eq!(updates, [(slow, "replied".into()), (retired, "replied".into())]);
    assert_eq!(operator_replies(&queue).len(), expected.len() + 1);

    // Lose only the answer lookup. Delivery evidence alone must not end
    // a refresh when the turn key has already been published.
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    db.execute_batch("ALTER TABLE commander_explicit_answers RENAME TO unavailable").unwrap();
    state.pending_operator_receipts.insert(retired);
    state.finished_operator_receipts.clear();
    scan(&agent, &mut state);
    assert!(state.pending_operator_receipts.contains(&retired));
    assert!(state.operator_messages.is_empty() && state.finished_operator_receipts.is_empty());
    db.execute_batch("ALTER TABLE unavailable RENAME TO commander_explicit_answers").unwrap();
    scan(&agent, &mut state);
    assert_eq!(state.finished_operator_receipts, [retired]);
    assert_eq!(state.operator_messages[0].state, "replied");
}
