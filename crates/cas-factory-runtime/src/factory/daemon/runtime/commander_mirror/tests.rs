use crate::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use super::*;
use super::transcript::TRANSCRIPT_TAIL_BYTES;

/// cas-aa62: a Claude turn whose first input fell before the 4 MiB tail
/// was re-keyed by its next visible input (a queued_command) and mirrored
/// a second time. A cut turn is either dropped (later turns follow it, so
/// it was mirrored whole) or read back to its first input (it is newest).
// app-test #[test]
pub fn cut_tail_window_never_rekeys_a_claude_turn() {
    let at = |second: u32| format!("2026-11-03T22:0{second}:00Z");
    let prompt = |id: &str, text: &str, second| serde_json::json!({
        "timestamp":at(second),"type":"user","uuid":id,"promptId":id,
        "message":{"role":"user","content":text}});
    let queued = |id: &str, text: &str, second| serde_json::json!({
        "timestamp":at(second),"type":"attachment","uuid":id,
        "attachment":{"type":"queued_command","origin":{"kind":"human"},"prompt":text}});
    for api_error in [false, true] {
        let answer = |text: &str, second| serde_json::json!({
            "timestamp":at(second),"type":"assistant","isApiErrorMessage":api_error,
            "message":{"role":"assistant",
            "stop_reason":if api_error { "stop_sequence" } else { "end_turn" },
            "content":[{"type":"text","text":text}]}});
        let filler = serde_json::json!({"timestamp":at(2),"type":"progress",
            "padding":"x".repeat(TRANSCRIPT_TAIL_BYTES as usize)});
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let write = |values: &[Value]| std::fs::write(&path,
            values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let keys = || completed_turns(&claude_transcript_window(&path).unwrap(),
            cas_mux::SupervisorCli::Claude).into_iter().map(|turn| turn.key).collect::<Vec<_>>();

        let cut_turn = vec![
            prompt("first-input", "Ship the hotfix?", 1), filler,
            queued("second-input", "Also check CI", 3), answer("Shipped.", 4),
        ];
        write(&cut_turn);
        assert_eq!(keys(), ["first-input"], "the newest turn is read back to its first input");

        let mut followed = cut_turn;
        followed.extend([prompt("next-input", "Next?", 5), answer("Next done.", 6)]);
        write(&followed);
        assert_eq!(keys(), ["next-input"], "a cut turn behind later turns was already mirrored whole");
    }
}
use cas_store::{AgentStore, OperatorStamp, SqliteAgentStore, SqlitePromptQueueStore};
use cas_types::{Agent, AgentRole};

// app-test #[test]
pub fn completed_factory_turns_write_quality_events_without_commander_mirroring() {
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

/// cas-6a7a: crisp-merlin-46 was respawned four times under one name. Each
/// incarnation bound the newest rollout holding an envelope to that name, its
/// predecessor's: its own turns were never read while it ran, and the
/// predecessor's landed under its id. Whichever incarnation a daemon scans
/// first, each records only the turns of the rollout it launched: live, and
/// again after a daemon restart.
// app-test #[test]
pub fn a_respawned_codex_worker_records_only_its_own_rollout_cas_6a7a() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for retired_id in ["codex-turn-worker-a", "codex-turn-worker-c"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\ncommander_mirror_enabled = false\n").unwrap();
        let queue = SqlitePromptQueueStore::open(&root).unwrap();
        queue.init().unwrap();
        let account = temp.path().join("account");
        let cwd = root.join("worktrees/turn-worker");
        std::fs::create_dir_all(&cwd).unwrap();
        let now = Utc::now();
        let incarnation = |id: &str, registered: DateTime<Utc>| {
            let mut agent = Agent::new_with_role(id.into(), "turn-worker".into(), AgentRole::Worker);
            agent.cc_session_id = Some(id.into());
            agent.factory_session = Some("factory-1".into());
            agent.registered_at = registered;
            agent.metadata.insert("worker_cli".into(), "codex".into());
            agent.metadata.insert("worker_account_dir".into(), account.to_string_lossy().into_owned());
            agent.metadata.insert("clone_path".into(), cwd.to_string_lossy().into_owned());
            agent
        };
        let mut retired = incarnation(retired_id, now - chrono::Duration::hours(2));
        retired.status = cas_types::AgentStatus::Shutdown;
        let agents = vec![retired, incarnation("codex-turn-worker-b", now - chrono::Duration::hours(1))];
        let sessions = account.join("sessions/2026/12/16");
        std::fs::create_dir_all(&sessions).unwrap();
        // Codex stamps session_meta about 0.2 s before its worker registers.
        let rollout = |agent: &Agent| {
            let path = sessions.join(format!("rollout-{}.jsonl", agent.id));
            let started = (agent.registered_at - chrono::Duration::milliseconds(200)).to_rfc3339();
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":agent.id,"cwd":cwd,"source":"cli","timestamp":started}});
            std::fs::write(&path, format!("{meta}\n")).unwrap();
            path
        };
        let append_turn = |path: &std::path::Path, turn: &str, at: DateTime<Utc>| {
            use std::io::Write;
            let wake = queue.enqueue_urgent_with_outcome("director", "turn-worker", "Review the task", Some("factory-1"),
                None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
            let prompt = format!("Message from director: [cas #{wake} agent-authored 0s first]\nReview the task");
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            for row in codex_turn_at(turn, &prompt, "Done.", at) { writeln!(file, "{row}").unwrap(); }
        };
        let actors = || cas_store::quality_events_after(&root, 0, 20).unwrap().into_iter()
            .filter(|event| event.payload.kind() == "turn")
            .map(|event| event.actor.unwrap()).collect::<Vec<_>>();
        let (old, new) = (rollout(&agents[0]), rollout(&agents[1]));
        append_turn(&old, "old-turn", agents[0].registered_at + chrono::Duration::minutes(5));
        // The successor has launched; no envelope has reached its rollout yet.
        let mut state = MirrorScanState::default();
        scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
        assert_eq!(actors(), [retired_id], "{retired_id}: the predecessor's turn stays its own");
        append_turn(&new, "new-turn", agents[1].registered_at + chrono::Duration::minutes(5));
        state.turns.expire_misses();
        scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
        assert_eq!(actors(), [retired_id, "codex-turn-worker-b"], "{retired_id}: the successor's turn is read live");
        append_turn(&new, "later-turn", agents[1].registered_at + chrono::Duration::minutes(10));
        scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut MirrorScanState::default());
        assert_eq!(actors(), [retired_id, "codex-turn-worker-b", "codex-turn-worker-b"],
            "{retired_id}: a restarted daemon never hands the successor's rollout to its predecessor");
    }
}

struct TurnFixture {
    temp: tempfile::TempDir,
    root: PathBuf,
    queue: SqlitePromptQueueStore,
    agents: Vec<Agent>,
    path: PathBuf,
    cli: cas_mux::SupervisorCli,
    state: MirrorScanState,
}

impl TurnFixture {
    fn new(cli: cas_mux::SupervisorCli) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\ncommander_mirror_enabled = false\n").unwrap();
        let queue = SqlitePromptQueueStore::open(&root).unwrap(); queue.init().unwrap();
        let account = temp.path().join("account");
        // agy turns are read for supervisors only, from the conversation its hooks record.
        let agy = cli == cas_mux::SupervisorCli::Agy;
        let (role, prefix) = if agy { (AgentRole::Supervisor, "supervisor") } else { (AgentRole::Worker, "worker") };
        let mut agent = Agent::new_with_role("turn-agent".into(), "turn-worker".into(), role);
        agent.cc_session_id = Some("native-ledger-session".into());
        agent.factory_session = Some("factory-1".into());
        agent.metadata.insert(format!("{prefix}_cli"), cli.backend().name().into());
        agent.metadata.insert(format!("{prefix}_account_dir"), account.to_string_lossy().into_owned());
        let path = if cli == cas_mux::SupervisorCli::Claude {
            account.join("projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy())).join("native-ledger-session.jsonl")
        } else if agy {
            let state = cas_pty::agy_state_dir().unwrap();
            cas_pty::record_agy_conversation_in(&state, "native-ledger-session", "conv-1").unwrap();
            state.join("brain/conv-1/.system_generated/logs/transcript.jsonl")
        } else { account.join("sessions/2026/11/02/rollout-native-ledger-session.jsonl") };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        Self { temp, root, queue, agents: vec![agent], path, cli, state: MirrorScanState::default() }
    }
    fn append(&self, rows: &[Value]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        for row in rows { writeln!(f, "{row}").unwrap(); }
    }
    fn scan(&mut self) {
        scan_supervisor_replies(&self.root, self.temp.path(), "factory-1", &self.queue, &self.agents, &mut self.state);
    }
    fn rows(&self) -> Vec<Value> {
        cas_store::quality_events_after(&self.root, 0, 100).unwrap().into_iter()
            .map(|row| serde_json::to_value(row.payload).unwrap()).collect()
    }
    fn input(&self, id: &str, prompt: &str, second: u32) -> Vec<Value> {
        let at = format!("2026-11-02T12:00:{second:02}Z");
        if self.cli == cas_mux::SupervisorCli::Claude {
            vec![serde_json::json!({"type":"user","promptId":id,"uuid":id,"timestamp":at,"message":{"content":prompt}})]
        } else if self.cli == cas_mux::SupervisorCli::Agy {
            // A real agy step: the typed text inside `<USER_REQUEST>`, then agy's own metadata.
            vec![serde_json::json!({"step_index":second,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":at,
                "content":format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-02T07:00:{second:02}-05:00.\n</ADDITIONAL_METADATA>")})]
        } else {
            vec![serde_json::json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_started","turn_id":id}}),
                serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}})]
        }
    }
    fn end(&self, id: &str, reply: &str, second: u32) -> Vec<Value> {
        let at = format!("2026-11-02T12:00:{second:02}Z");
        if self.cli == cas_mux::SupervisorCli::Claude {
            vec![serde_json::json!({"type":"assistant","timestamp":at,"message":{"content":[{"type":"text","text":reply}],"stop_reason":"end_turn"}})]
        } else if self.cli == cas_mux::SupervisorCli::Agy {
            vec![serde_json::json!({"step_index":second,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":at,"content":reply})]
        } else {
            vec![serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":reply}]}}),
                serde_json::json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_complete","turn_id":id}})]
        }
    }
}

// app-test #[test]
pub fn a_codex_terminal_model_switch_reaches_the_recorded_identity_cas_b6bb() {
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
    let session = crate::factory::SessionInfo {
        name: "factory-1".into(),
        metadata: crate::factory::create_metadata("factory-1", std::process::id(), "turn-worker", &[], None, f.temp.path().to_str(), None),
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

/// cas-d511: 29 turns in one release had no role. Every wake now names one.
// app-test #[test]
pub fn turns_without_a_session_queue_row_still_name_who_woke_them_cas_d511() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let mut f = TurnFixture::new(cli);
        let startup = f.queue.enqueue_urgent_with_outcome("cas-startup", "turn-worker", "You are a worker.", None,
            None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        // cas-08a5: a context checkpoint's urgent row written before cas-f030 carries no origin.
        let checkpoint_text = "Cassy measured 202838 latest-call input tokens (worker limit 200000). Checkpoint task cas-27dc now: commit your work, push unless local_merge, write the current state and next steps to /artifacts/cas-27dc/HANDOFF.md, then send mcp__cas__coordination action=message target=supervisor kind=respawn task_id=cas-27dc summary=Checkpoint message=<return-contract>. End the turn.";
        let checkpoint = f.queue.enqueue_urgent("director", "turn-worker", checkpoint_text, Some("factory-1"),
            Some("Worker context checkpoint"), Some(cas_store::NotificationPriority::High), true).unwrap();
        let checkpoint_stamped = f.queue.enqueue_urgent_with_outcome("director", "turn-worker", checkpoint_text,
            Some("factory-1"), Some("Worker context checkpoint"), Some(cas_store::NotificationPriority::High), true,
            Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        // The candidate runner's result: stamped now, unstamped on rows written before.
        let ready = |task: &str| format!("Candidate ready for {task}.\nPath: /cache/cas\nVersion: 9.99.0\nRevision: abc123\nBuilt in 90s; 95s from your request.");
        let (ready, ready_old) = (ready("cas-1234"), ready("cas-5678"));
        let candidate = f.queue.enqueue_urgent_with_outcome("director", "turn-worker", &ready, Some("factory-1"),
            Some("Candidate ready"), None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        let candidate_old = f.queue.enqueue_urgent("director", "turn-worker", &ready_old, Some("factory-1"),
            Some("Candidate ready"), None, false).unwrap();
        let mut cases = vec![
            ("typed", "lots of supervisor mistakes today".to_string(), "terminal"),
            ("brief", format!("{}\"/repo/.cas/cas-worker-abc\"", cas_pty::WORKER_STARTUP_BRIEF_PREFIX), "daemon"),
            ("codex-startup", format!("{}\n2) Run task mine", cas_pty::CODEX_WORKER_STARTUP_PREFIX), "daemon"),
            ("watchdog", format!("Message from lifecycle-wake:delivery-watchdog: {}",
                super::super::queue_and_events::DELIVERY_WATCHDOG_NUDGE), "daemon"),
            ("startup", format!("[cas #{startup} agent-authored 0s first]\nYou are a worker."), "daemon"),
            ("checkpoint", format!("[cas #{checkpoint} director-generated 0s first] [11:03 PM ET]\n\n{checkpoint_text}"), "daemon"),
            ("checkpoint-stamped", format!("[cas #{checkpoint_stamped} director-generated 0s first] [11:03 PM ET]\n\n{checkpoint_text}"), "director"),
            ("candidate", format!("[cas #{candidate} director-generated 0s first] [11:03 PM ET]\n\n{ready}"), "director"),
            ("candidate-old", format!("[cas #{candidate_old} director-generated 0s first] [11:03 PM ET]\n\n{ready_old}"), "daemon"),
        ];
        if cli == cas_mux::SupervisorCli::Claude {
            cases.push(("notification", "<task-notification>\n<task-id>b1</task-id>\n</task-notification>".into(), "worker"));
        }
        for (index, (id, prompt, expected)) in cases.into_iter().enumerate() {
            let mut input = f.input(id, &prompt, index as u32 * 5);
            if id == "notification" {
                input[0]["origin"] = serde_json::json!({"kind": "task-notification"});
            } else if cli == cas_mux::SupervisorCli::Claude {
                input[0]["origin"] = serde_json::json!({"kind": "human"});
            }
            f.append(&input);
            f.append(&f.end(id, "Done.", index as u32 * 5 + 1));
            f.scan();
            assert_eq!(f.rows().last().unwrap()["woken_by"], expected, "{cli:?} {id}");
            let expected_notice = match id {
                "typed" => Some("terminal_input"),
                "brief" | "codex-startup" => Some("factory_startup"),
                "startup" => Some("cas_startup"),
                "notification" => Some("harness_notification"),
                "watchdog" => Some("delivery_watchdog"),
                "checkpoint" | "checkpoint-stamped" => Some("context_checkpoint"),
                "candidate" | "candidate-old" => Some("candidate_ready"),
                _ => None,
            };
            assert_eq!(f.rows().last().unwrap()["notice_kind"].as_str(), expected_notice, "{cli:?} {id}");
        }
    }
}

/// cas-95f6: a checkpoint wake recorded before cas-08a5 has no notice kind, and the
/// worker that took it was unregistered before the replay. Its retirement event
/// still names the harness session, so the replay supersedes the row all the same.
// app-test #[test]
pub fn a_replay_names_the_checkpoint_wake_of_an_unregistered_worker_cas_95f6() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let f = TurnFixture::new(cas_mux::SupervisorCli::Claude);
    env.set("CLAUDE_CONFIG_DIR", f.temp.path().join("account"));
    let worker = f.agents[0].clone();
    crate::store::open_event_store(&f.root).unwrap();
    let agents = crate::store::open_agent_store(&f.root).unwrap();
    agents.register(&worker).unwrap();
    agents.unregister(&worker.id).unwrap();
    let text = "Cassy measured 205076 latest-call input tokens (worker limit 200000). Checkpoint task cas-56ad now: commit your work, push unless local_merge, write the current state and next steps to /artifacts/cas-56ad/HANDOFF.md, then send mcp__cas__coordination action=message target=supervisor kind=respawn task_id=cas-56ad summary=Checkpoint message=<return-contract>. End the turn.";
    let row = f.queue.enqueue_urgent("director", &worker.name, text, Some("factory-1"),
        Some("Worker context checkpoint"), Some(cas_store::NotificationPriority::High), true).unwrap();
    let mut input = f.input("checkpoint", &format!("[cas #{row} director-generated 0s first] [11:03 PM ET]\n\n{text}"), 0);
    input[0]["origin"] = serde_json::json!({"kind": "human"});
    f.append(&input);
    f.append(&f.end("checkpoint", "Done.", 1));
    let mut recorded = cas_store::NewQualityEvent::new("turn|claude|native-ledger-session|checkpoint", cas_store::QualityPayload::Turn {
        supersedes: None, notice_kind: None, woken_by: cas_store::WakeChannel::Unknown,
        no_op: true, failure: None, actions: vec![], input_tokens: None, output_tokens: None, minutes: None, spend: None,
    });
    recorded.actor = Some(worker.id.clone());
    recorded.occurred_at = DateTime::parse_from_rfc3339("2026-11-02T12:00:01Z").unwrap().with_timezone(&Utc);
    crate::quality_ledger::emit_checked(&f.root, &recorded).unwrap();
    let since = DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z").unwrap().with_timezone(&Utc);
    assert_eq!(super::super::backfill_quality_turns(&f.root, since).unwrap(), 1);
    let rows = cas_store::quality_events_after(&f.root, 0, 20).unwrap();
    assert_eq!(rows.len(), 2);
    let replay = serde_json::to_value(&rows[1].payload).unwrap();
    assert_eq!(replay["notice_kind"], "context_checkpoint");
    assert_eq!(replay["woken_by"], "daemon");
    assert_eq!(replay["supersedes"].as_str(), Some(rows[0].id.as_str()));
    assert_eq!(rows[1].actor.as_deref(), Some(worker.id.as_str()));
}

// app-test #[test]
pub fn codex_replay_recovers_a_predecessors_notice_only_for_the_same_route_cas_0be6() {
    use cas_store::{NewQualityEvent, QualityPayload, QueueOrigin, SupervisorQueueStore, WakeChannel};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut f = TurnFixture::new(cas_mux::SupervisorCli::Codex);
    let agent = &mut f.agents[0];
    agent.role = AgentRole::Supervisor;
    agent.cc_session_id = Some("codex-turn-agent".into());
    agent.metadata.insert("supervisor_cli".into(), "codex".into());
    agent.metadata.insert("supervisor_account_dir".into(), f.temp.path().join("account").to_string_lossy().into_owned());
    let agent = agent.clone();
    crate::store::open_agent_store(&f.root).unwrap().register(&agent).unwrap();
    let old_recipient = crate::supervisor_notices::Recipient {
        id: "previous-supervisor".into(),
        name: agent.name.clone(),
        session: agent.factory_session.clone(),
    };
    crate::supervisor_notices::enqueue_once(&f.root, &old_recipient, "merge_outcome", "Merge finished", "real-route", None).unwrap();
    let notices = crate::store::open_supervisor_queue_store(&f.root).unwrap();
    let good = notices.get_by_transition_key("supervisor-notice:merge_outcome:real-route").unwrap().unwrap();
    let prompt = f.queue.latest_from_source_to_targets(&format!("supervisor-notice:{}", good.id),
        &[&agent.name], agent.factory_session.as_deref()).unwrap().unwrap();

    let wrong_route = crate::supervisor_notices::Recipient { session: Some("other-factory".into()), ..old_recipient };
    crate::supervisor_notices::enqueue_once(&f.root, &wrong_route, "merge_outcome", "Merge finished", "wrong-route", None).unwrap();
    let wrong = notices.get_by_transition_key("supervisor-notice:merge_outcome:wrong-route").unwrap().unwrap();
    let mismatched = f.queue.enqueue_urgent_with_outcome(&format!("supervisor-notice:{}", wrong.id),
        &agent.name, &prompt.prompt, agent.factory_session.as_deref(), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();

    f.append(&[serde_json::json!({"type":"session_meta","payload":{"id":"native-ledger-session","cwd":f.temp.path(),"source":"cli"}})]);
    for (turn, queue_id, end) in [("matching", prompt.id, 1), ("mismatched", mismatched, 3)] {
        f.append(&f.input(turn, &format!("wake: supervisor notice (msg {queue_id}) · state below"), end - 1));
        f.append(&f.end(turn, "Done.", end));
        let mut old = NewQualityEvent::new(format!("turn|codex|native-ledger-session|{turn}"), QualityPayload::Turn {
            supersedes: None, notice_kind: None, woken_by: WakeChannel::Daemon,
            no_op: true, failure: None, actions: vec![], input_tokens: None, output_tokens: None,
            minutes: None, spend: None,
        });
        old.actor = Some(agent.id.clone());
        old.occurred_at = DateTime::parse_from_rfc3339(&format!("2026-11-02T12:00:{end:02}Z")).unwrap().with_timezone(&Utc);
        crate::quality_ledger::emit_checked(&f.root, &old).unwrap();
    }
    let later = f.queue.enqueue_urgent_with_outcome("cas-startup", &agent.name, "Supervisor startup", agent.factory_session.as_deref(),
        None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
    std::fs::write(f.path.with_file_name("rollout-later.jsonl"), format!("{}\n{}\n",
        serde_json::json!({"type":"session_meta","payload":{"id":"later-session","cwd":f.temp.path(),"source":"cli"}}),
        f.input("startup", &format!("[cas #{later} daemon-generated 0s first]"), 4)[1])).unwrap();

    assert_eq!(super::super::backfill_quality_turns(&f.root, replay_since()).unwrap(), 1);
    let rows = cas_store::quality_events_after(&f.root, 0, 20).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(matches!(&rows[2].payload, QualityPayload::Turn { supersedes: Some(id),
        notice_kind: Some(kind), woken_by: WakeChannel::Daemon, .. } if *id == rows[0].id && kind == "merge_outcome"));
    assert!(matches!(&rows[1].payload, QualityPayload::Turn { notice_kind: None, .. }));
    assert_eq!(super::super::backfill_quality_turns(&f.root, replay_since()).unwrap(), 0);
}

/// cas-418f: a registered worker whose ledger holds one old turn, while its
/// transcript also holds a later turn of `calls` separate one-second tool calls.
fn replay_fixture(calls: i64) -> TurnFixture {
    let f = TurnFixture::new(cas_mux::SupervisorCli::Claude);
    crate::store::open_event_store(&f.root).unwrap();
    crate::store::open_agent_store(&f.root).unwrap().register(&f.agents[0]).unwrap();
    let mut earlier = cas_store::NewQualityEvent::new("turn|claude|native-ledger-session|earlier", cas_store::QualityPayload::Turn {
        supersedes: None, notice_kind: None, woken_by: cas_store::WakeChannel::Unknown,
        no_op: true, failure: None, actions: vec![], input_tokens: None, output_tokens: None, minutes: None, spend: None,
    });
    earlier.actor = Some(f.agents[0].id.clone());
    earlier.occurred_at = DateTime::parse_from_rfc3339("2026-11-02T11:00:00Z").unwrap().with_timezone(&Utc);
    crate::quality_ledger::emit_checked(&f.root, &earlier).unwrap();
    let start = DateTime::parse_from_rfc3339("2026-11-02T12:00:00Z").unwrap().with_timezone(&Utc);
    let at = |second: i64| (start + chrono::Duration::seconds(second)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let read = serde_json::json!({"action": "mine"});
    let mut lines = vec![serde_json::json!({"type":"user","uuid":"later","timestamp":at(0),"message":{"content":"Review the task"}})];
    for call in 0..calls {
        let id = format!("call-{call}");
        lines.push(serde_json::json!({"type":"assistant","timestamp":at(2 * call + 1),"message":{"content":[{"type":"tool_use","id":id,"name":"mcp__cs__task","input":read}]}}));
        lines.push(serde_json::json!({"type":"user","timestamp":at(2 * call + 2),"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"tasks"}]}}));
    }
    lines.push(serde_json::json!({"type":"assistant","timestamp":at(2 * calls + 3),"message":{"content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn"}}));
    f.append(&lines);
    f
}

fn replay_since() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z").unwrap().with_timezone(&Utc)
}

/// cas-418f: a 30-day replay refused "historical turn writes are pending" on a
/// worker turn of 400 tool calls: its tool timeline outgrew the 4 KB row cap,
/// the store refused it on every retry, and the replay never completed.
// app-test #[test]
pub fn a_turn_whose_tool_timeline_outgrows_a_row_still_replays_cas_418f() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let f = replay_fixture(400);
    assert_eq!(super::super::backfill_quality_turns(&f.root, replay_since()).unwrap(), 1);
    let rows = cas_store::quality_events_after(&f.root, 0, 20).unwrap();
    assert_eq!(rows.len(), 2);
    let replay = serde_json::to_value(&rows[1].payload).unwrap();
    assert_eq!(replay["spend"]["harness"], "claude", "the turn's other measurements stay");
    assert!(replay["spend"]["tool_windows_ms"].is_null(), "tool time is unsplit, not refused");
}

/// cas-418f negative control: a store that refuses every write is the
/// genuinely stuck outbox, and the replay still fails until the store recovers.
// app-test #[test]
pub fn a_store_that_refuses_writes_still_fails_the_replay_cas_418f() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let f = replay_fixture(1);
    let db = rusqlite::Connection::open(f.root.join("cas.db")).unwrap();
    db.execute_batch("CREATE TRIGGER store_down BEFORE INSERT ON quality_events
            BEGIN SELECT RAISE(ABORT, 'store unavailable'); END").unwrap();
    assert!(super::super::backfill_quality_turns(&f.root, replay_since()).is_err());
    assert_eq!(cas_store::quality_events_after(&f.root, 0, 20).unwrap().len(), 1);
    db.execute_batch("DROP TRIGGER store_down").unwrap();
    assert_eq!(super::super::backfill_quality_turns(&f.root, replay_since()).unwrap(), 1);
}

/// cas-d511: 15 of 27 daemon "no-op" turns in one release merged, spawned, ran a
/// verifier or launched a check through Codex code mode.
// app-test #[test]
pub fn merges_subagents_and_code_mode_checks_are_turn_actions_cas_d511() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let mut f = TurnFixture::new(cli);
        let merge = serde_json::json!({"action": "worktree_merge", "id": "w", "task_id": "cas-1"});
        let read = serde_json::json!({"action": "worker_status"});
        let calls: Vec<(&str, &str, Value, bool)> = if cli == cas_mux::SupervisorCli::Claude {
            vec![("merge", "mcp__cas__factory", merge, false), ("read", "mcp__cas__factory", read, true),
                ("verifier", "Agent", serde_json::json!({"subagent_type": "task-verifier", "prompt": "verify"}), false)]
        } else {
            vec![("merge", "mcp__cs__factory", merge, false), ("read", "mcp__cs__factory", read, true),
                ("check", "exec", Value::String("text(await tools.exec_command({cmd:\"tail -4 a.log\"}));\ntext(await tools.exec_command({cmd:\"cargo nextest run -p cas --lib -E 'test(x)' > a.log 2>&1 &\"}));".into()), false),
                ("patch", "exec", Value::String("text(await tools.apply_patch(\"*** Begin Patch\\n*** End Patch\"));".into()), false)]
        };
        for (index, (id, name, input, no_op)) in calls.into_iter().enumerate() {
            let second = index as u32 * 5;
            let at = format!("2026-11-02T12:00:{:02}Z", second + 1);
            f.append(&f.input(id, "Detached job exited", second));
            f.append(&if cli == cas_mux::SupervisorCli::Claude {
                vec![serde_json::json!({"type":"assistant","timestamp":at,"message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}),
                    serde_json::json!({"type":"user","timestamp":at,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}})]
            } else if name == "exec" {
                vec![serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"custom_tool_call","call_id":id,"name":name,"input":input}}),
                    serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"custom_tool_call_output","call_id":id,"output":[{"type":"input_text","text":"Script completed"}]}})]
            } else {
                vec![serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"function_call","call_id":id,"name":name,"arguments":input.to_string()}}),
                    serde_json::json!({"type":"response_item","timestamp":at,"payload":{"type":"function_call_output","call_id":id,"output":"ok"}})]
            });
            f.append(&f.end(id, "Done.", second + 2));
            f.scan();
            assert_eq!(f.rows().last().unwrap()["no_op"], no_op, "{cli:?} {id}");
        }
    }
}

/// cas-ba2c: agy wraps every input in `<USER_REQUEST>`; its wakes classify as Claude's and Codex's do.
// app-test #[test]
pub fn turn_prose_only_counts_for_operator_or_verified_question() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Agy] {
        let mut f = TurnFixture::new(cli);
        let mut sender = Agent::new_with_role("sender".into(), "sender".into(), AgentRole::Supervisor);
        sender.factory_session = None; f.agents.push(sender);
        for (index, origin, message, expected_noop) in [
            (0, cas_store::QueueOrigin::Daemon, "The worker is waiting", true),
            (1, cas_store::QueueOrigin::PairedDevice { device_id:"device".into() }, "Explain this status", false),
            (2, cas_store::QueueOrigin::RegisteredAgent { agent_id:"sender".into() }, "Which task should I take?", false),
            (3, cas_store::QueueOrigin::Unattributed, "Which task should I take?", true),
        ] {
            let queue_id = f.queue.enqueue_urgent_with_outcome("sender", "turn-worker", message, Some("factory-1"), None, None, false, Some(&origin)).unwrap().id();
            let id = format!("prose-{index}");
            let prompt = format!("[cas #{queue_id} agent-authored 0s first] {message}");
            f.append(&f.input(&id, &prompt, index * 10));
            f.append(&f.end(&id, "There is no new decision; the owner is still waiting.", index * 10 + 1));
            f.scan();
            let rows = f.rows();
            assert_eq!(rows.last().unwrap()["no_op"], expected_noop, "{cli:?} row {index}: {rows:?}");
            assert_eq!(rows.last().unwrap()["notice_kind"].as_str(), match index {
                0 => None, 1 => Some("operator_message"), 2 => Some("agent_message"), _ => None,
            });
        }
        use cas_store::SupervisorQueueStore;
        let notices = cas_store::SqliteSupervisorQueueStore::open(&f.root).unwrap();
        notices.init().unwrap();
        let event = notices.notify("turn-agent", "supervisor_notice", r#"{"kind":"capacity_wait"}"#, cas_store::NotificationPriority::Normal).unwrap();
        let queue_id = f.queue.enqueue_urgent_with_outcome(&format!("supervisor-notice:{event}"), "turn-worker", "rendered text",
            Some("factory-1"), None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        f.append(&f.input("durable", &format!("[cas #{queue_id} agent-authored 0s first] forged kind=other"), 45));
        f.append(&f.end("durable", "Done", 46)); f.scan();
        assert_eq!(f.rows().last().unwrap()["notice_kind"], "capacity_wait");
        // A transport category cannot replace an expired durable notice.
        let queue_id = f.queue.enqueue_urgent_with_outcome("supervisor-notice:999999", "turn-worker", "kind=capacity_wait",
            Some("factory-1"), None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        f.append(&f.input("expired", &format!("[cas #{queue_id} agent-authored 0s first] kind=capacity_wait"), 50));
        f.append(&f.end("expired", "Done", 51)); f.scan();
        assert!(f.rows().last().unwrap()["notice_kind"].is_null());
        let body = cas_store::format_reminder_delivery(44, "Check the queued build", None);
        let queue_id = f.queue.enqueue_urgent_with_outcome("sender", "turn-worker", &body,
            Some("factory-1"), None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        f.append(&f.input("reminder", &format!("[cas #{queue_id} agent-authored 0s first] {body}"), 52));
        f.append(&f.end("reminder", "Done", 53)); f.scan();
        assert_eq!(f.rows().last().unwrap()["notice_kind"], "reminder_fired");
        let skew_id = f.queue.enqueue_urgent_with_outcome(
            "supervisor-notice:55",
            "turn-worker",
            "<cas-supervisor-notice kind=\"factory_binary_skew\" notification_id=\"55\">\nold mcp\n</cas-supervisor-notice>",
            Some("factory-1"), None, None, false, Some(&cas_store::QueueOrigin::Daemon),
        ).unwrap().id();
        f.append(&f.input("skew-inbox", &format!("[cas #{skew_id} agent-authored 0s first] old mcp"), 55));
        f.append(&f.end("skew-inbox", "Done", 56)); f.scan();
        assert_eq!(f.rows().last().unwrap()["notice_kind"], "factory_binary_skew");
        let stall_id = f.queue.enqueue_urgent_with_outcome(
            "lifecycle-wake:worker-attention:66",
            "turn-worker",
            "<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"66\">\nidle\n</worker-attention>",
            Some("factory-1"), None, None, false, Some(&cas_store::QueueOrigin::Daemon),
        ).unwrap().id();
        f.append(&f.input("stall-wake", &format!("[cas #{stall_id} agent-authored 0s first] idle"), 58));
        f.append(&f.end("stall-wake", "Done", 59)); f.scan();
        assert_eq!(f.rows().last().unwrap()["notice_kind"], "stall_alert");
    }
}

// app-test #[test]
pub fn turn_scan_does_not_replay_append_read_after_an_older_metadata_snapshot() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut f = TurnFixture::new(cas_mux::SupervisorCli::Claude);
    f.append(&f.input("first", "first", 0)); f.append(&f.end("first", "Finished.", 1));
    let tail = f.input("appended", "later", 10).into_iter().chain(f.end("appended", "Finished.", 11))
        .map(|row| format!("{row}\n")).collect::<String>();
    std::fs::File::open(&f.path).unwrap().set_times(std::fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))).unwrap();
    f.state.turns.before_read = Some(Box::new(move |path| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(tail.as_bytes()).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(200))).unwrap();
    }));
    f.scan(); assert_eq!(f.rows().len(), 2);
    let bytes = f.state.turns.bytes_read(); assert!(bytes > 0);
    f.scan();
    assert_eq!(f.state.turns.bytes_read(), bytes, "an append read in the first pass must not trigger a full replay");
}

// app-test #[test]
pub fn native_turn_reregistration_does_not_duplicate_usage() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        for legacy in [false, true] {
            let mut f = TurnFixture::new(cli);
            if legacy {
                let mut event = cas_store::NewQualityEvent::new("turn|turn-agent|native-ledger-session|first", cas_store::QualityPayload::Turn {
                    supersedes: None, notice_kind: Some("terminal_input".into()), woken_by: cas_store::WakeChannel::Terminal,
                    no_op: true, failure: None, actions: vec![], input_tokens: None, output_tokens: None, minutes: Some(1.0 / 60.0), spend: None,
                });
                event.actor = Some(f.agents[0].id.clone());
                event.occurred_at = DateTime::parse_from_rfc3339("2026-11-02T12:00:01Z").unwrap().with_timezone(&Utc);
                crate::quality_ledger::emit_checked(&f.root, &event).unwrap();
            }
            f.append(&f.input("first", "input", 0));
            f.append(&f.end("first", "Finished.", 1));
            f.scan();
            assert_eq!(f.rows().len(), 1);
            let bytes = f.state.turns.bytes_read();
            f.agents.push(f.agents[0].clone());
            f.agents[0].id = "replacement-agent".into();
            f.agents[0].registered_at += chrono::Duration::seconds(1);
            f.scan();
            assert_eq!(f.rows().len(), 1, "{cli:?}");
            assert_eq!(f.state.turns.bytes_read(), bytes);
            f.append(&f.input("second", "input", 2));
            f.append(&f.end("second", "Finished.", 3));
            f.scan();
            assert_eq!(f.rows().len(), 2, "{cli:?}");
            f.state = MirrorScanState::default();
            f.scan();
            assert_eq!(f.rows().len(), 2, "{cli:?} legacy={legacy}");
        }
    }
}

// app-test #[test]
pub fn native_turn_scanner_records_wake_start_before_completion() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let mut f = TurnFixture::new(cli);
        let agent = &mut f.agents[0];
        agent.role = AgentRole::Supervisor;
        for suffix in ["cli", "account_dir"] {
            let value = agent.metadata.remove(&format!("worker_{suffix}")).unwrap();
            agent.metadata.insert(format!("supervisor_{suffix}"), value);
        }
        let id = f.queue.enqueue_urgent_with_outcome("director", &agent.name, "input", Some("factory-1"),
            None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
        let started = DateTime::parse_from_rfc3339("2026-11-02T12:00:00Z").unwrap().with_timezone(&Utc);
        crate::supervisor_message_wakes::record(&f.root, id, &agent.name, &[], started, started).unwrap();
        let prompt = format!("Message from director: [cas #{id} agent-authored 0s first]\ninput");
        f.append(&f.input("first", &prompt, 0));
        f.scan();
        assert!(f.rows().is_empty());
        let conn = rusqlite::Connection::open(f.root.join("cas.db")).unwrap();
        let at: Option<String> = conn.query_row("SELECT started_at FROM supervisor_message_wakes WHERE lead_id=?1",
            [id], |row| row.get(0)).unwrap();
        assert_eq!(at.and_then(|at| DateTime::parse_from_rfc3339(&at).ok()).map(|at| at.with_timezone(&Utc)), Some(started), "{cli:?}");
    }
}

// app-test #[test]
pub fn a_new_native_turn_discards_an_unfinished_pending_turn() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let mut f = TurnFixture::new(cli);
        f.append(&f.input("abandoned", "old input", 0)); f.scan();
        assert!(f.rows().is_empty());
        f.append(&f.input("replacement", "new input", 10));
        f.append(&f.end("replacement", "Finished.", 11)); f.scan();
        let rows = f.rows(); assert_eq!(rows.len(), 1, "{cli:?} replacement turn must finish");
        assert_eq!(rows[0]["minutes"], 1.0 / 60.0, "{cli:?} duration must exclude abandoned input");
    }
}

// app-test #[test]
pub fn grok_completed_factory_turn_uses_native_usage_and_queue_provenance() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let account = temp.path().join("grok");
    let mut agent = Agent::new_with_role("grok-id".into(), "grok-supervisor".into(), AgentRole::Supervisor);
    agent.cc_session_id = Some("grok-native".into());
    agent.factory_session = Some("factory-1".into());
    agent.metadata.insert("supervisor_cli".into(), "grok".into());
    agent.metadata.insert("supervisor_account_dir".into(), account.to_string_lossy().into_owned());
    let id = queue.enqueue_urgent_with_outcome("director", &agent.name, "review", Some("factory-1"),
        None, None, false, Some(&cas_store::QueueOrigin::Daemon)).unwrap().id();
    // Shape observed in live Grok updates.jsonl (ACP session/update).
    let update = |at, body| serde_json::json!({"timestamp":at,"method":"session/update","params":{
        "sessionId":"grok-native","update":body,"_meta":{"promptId":"prompt-1","turnStartMs":1793617200000i64,"agentTimestampMs":at * 1000i64}}});
    let rows = [
        update(1793617200i64, serde_json::json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":format!("Message from director: [cas #{id} agent-authored 0s first] review")}})),
        update(1793617201, serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"tool-1","rawInput":{"tool_name":"cas__task","tool_input":{"action":"update","id":"cas-test"}},"_meta":{"x.ai/tool":{"name":"use_tool"}}})),
        update(1793617202, serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":"tool-1","status":"completed","rawOutput":{"success":true}})),
        update(1793617203, serde_json::json!({"sessionUpdate":"turn_completed","prompt_id":"prompt-1","usage":{"inputTokens":30,"outputTokens":5},"elapsed_ms":3000})),
    ];
    let path = account.join("sessions/project/grok-native/updates.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    let scan = |state: &mut MirrorScanState| scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, std::slice::from_ref(&agent), state);
    let mut state = MirrorScanState::default();
    scan(&mut state);
    scan(&mut state);
    scan(&mut MirrorScanState::default());
    let events = cas_store::quality_events_after(&root, 0, 10).unwrap();
    assert_eq!(events.len(), 1, "one Grok native turn, including after restart");
    let payload = serde_json::to_value(&events[0].payload).unwrap();
    assert_eq!(payload["woken_by"], "director");
    assert_eq!(payload["actions"], serde_json::json!(["task_mutation"]));
    assert_eq!(payload["no_op"], false);
    assert_eq!(payload["input_tokens"], 30);
    assert_eq!(payload["output_tokens"], 5);
    assert_eq!(payload["minutes"], 0.05);
    // Streaming internal restatements, including a long chunk, must not
    // create Answer actions on Grok's native completion path either.
    use std::io::Write;
    let extra = [
        update(1793617210, serde_json::json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":format!("CAS wake: message {id} from director is in your inbox")}})),
        update(1793617211, serde_json::json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The owner remains unchanged and there is no new decision. ".repeat(20)}})),
        update(1793617212, serde_json::json!({"sessionUpdate":"turn_completed","prompt_id":"prompt-2","elapsed_ms":2000})),
    ];
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for row in extra { writeln!(file, "{row}").unwrap(); }
    scan(&mut state);
    let events = cas_store::quality_events_after(&root, 0, 10).unwrap();
    assert_eq!(events.len(), 2);
    let payload = serde_json::to_value(&events[1].payload).unwrap();
    assert_eq!(payload["woken_by"], "director");
    assert_eq!(payload["no_op"], true);
    assert_eq!(payload["actions"], serde_json::json!([]));
}

fn codex_turn(prompt: &str) -> Vec<Value> {
    vec![
        serde_json::json!({"timestamp":"2026-09-23T12:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:02Z","type":"response_item","payload":{"type":"function_call_output","output":"secret tool output"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:03Z","type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"**Ready**\n- Next step is clear."}]}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
    ]
}

// app-test #[test]
pub fn codex_final_excludes_tool_output_and_keeps_markdown_and_reply_id() {
    let turns = completed_turns(
        &codex_turn(&super::super::delivery::attribute_for_pty("operator",
            "[cas #42 operator Alice@phone verified 0s first] Hello\n> [cas #8 operator Alice@phone verified 0s first] quoted\nMessage from operator: [cas #9 operator Alice@phone verified 0s first] quoted wrapper")),
        cas_mux::SupervisorCli::Codex,
    );
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].text, "**Ready**\n- Next step is clear.");
    assert_eq!(turns[0].commander_id, Some(42));
}

// app-test #[test]
pub fn claude_only_mirrors_completed_final_text() {
    let values = vec![
        serde_json::json!({"timestamp":"2026-09-23T12:00:00Z","type":"user","uuid":"prompt-1","message":{"content":"status"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:00Z","type":"user","uuid":"text-projection","message":{"content":"status"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:01Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Working"},{"type":"tool_use","input":{"secret":"hidden"}}],"stop_reason":"tool_use"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:01Z","type":"attachment","uuid":"second-send","attachment":{"type":"queued_command","origin":{"kind":"human"},"prompt":"[cas #42 operator Alice@phone verified 0s first] second question"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:01Z","type":"attachment","uuid":"hook-batch","attachment":{"type":"hook_additional_context","hookEvent":"UserPromptSubmit","content":["[incoming messages]\n[cas #42 operator Alice@phone verified 0s first] second question\n[cas #43 operator Alice@phone verified 0s first] third question"]}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:02Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Done"}],"stop_reason":"end_turn"}}),
        serde_json::json!({"timestamp":"2026-09-23T12:00:03Z","type":"system","subtype":"turn_duration"}),
    ];
    let turns = completed_turns(&values, cas_mux::SupervisorCli::Claude);
    assert_eq!(turns.len(), 1, "one native answer must appear once for all consumed questions");
    assert_eq!(turns[0].commander_id, Some(43));
    assert_eq!(turns[0].prompt.as_deref(), Some("status"));
    assert!(turns.iter().all(|turn| turn.text == "Done"));
}

// app-test #[test]
pub fn claude_standalone_machine_turn_mirrors_as_status_without_stealing_input() {
    for entry in ["user", "attachment"] {
        let machine = if entry == "user" {
            serde_json::json!({"timestamp":"2026-09-23T12:00:00Z","type":"user","uuid":"notification","origin":{"kind":"task-notification"},"message":{"content":"Background job finished"}})
        } else {
            serde_json::json!({"timestamp":"2026-09-23T12:00:00Z","type":"attachment","uuid":"notification","attachment":{"type":"queued_command","origin":{"kind":"task-notification"},"prompt":"Background job finished"}})
        };
        let values = [machine, serde_json::json!({"timestamp":"2026-09-23T12:00:02Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The background result is ready"}],"stop_reason":"end_turn"}})];
        let turns = completed_turns(&values, cas_mux::SupervisorCli::Claude);
        assert_eq!(turns.len(), 1, "standalone {entry} notification must retain the answer");
        assert_eq!(turns[0].commander_id, None);
        assert_eq!(turns[0].text, "The background result is ready");
        assert!(terminal_inputs(&values, cas_mux::SupervisorCli::Claude).is_empty());
    }
}

// app-test #[test]
pub fn commander_envelopes_ignore_inline_and_quoted_markers() {
    let values = codex_turn("Question with Example: [cas #8 operator Alice@phone verified 0s first] old\n> [cas #9 operator Alice@phone verified 0s first] quoted\n[cas #42 operator Alice@phone verified 0s first] actual");
    let turns = completed_turns(&values, cas_mux::SupervisorCli::Codex);
    assert_eq!(turns[0].commander_id, Some(42), "only an envelope beginning a row may bind");
}

/// cas-44f0: native captures through discovery, the daemon and history.
// app-test #[test]
pub fn grok_native_reply_reaches_commander_cas_44f0() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let edge: Vec<Value> = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../cas-cli/tests/fixtures/grok-commander-edge-updates.jsonl"))
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let mut failures = Vec::new();
    for case in ["terminal", "commander", "synthetic", "image", "cancelled", "error"] {
        let (temp, root, queue) = terminal_session(vec![]);
        env.set("GROK_HOME", temp.path().join("account"));
        let store = SqliteAgentStore::open(&root).unwrap();
        let mut agent = store.get("supervisor-id").unwrap();
        agent.cc_session_id = Some("01a1adc1-8727-7443-8ca3-3de0d09ced72".into());
        agent.metadata.insert("supervisor_cli".into(), "grok".into());
        store.update(&agent).unwrap();
        let send = (!matches!(case, "terminal" | "image")).then(|| queue.enqueue_operator_message(
            "commander:Alice@phone", "supervisor", "Mirror probe", Some("factory-1"),
            None, None, false, None,
            &OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
                device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true },
        ).unwrap().id());
        let mut records: Vec<Value> = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
            "/../../cas-cli/tests/fixtures/grok-commander-updates.jsonl"))
            .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let base = records[0]["timestamp"].clone();
        if case == "synthetic" {
            records[0] = edge[2].clone();
            records[0]["timestamp"] = base.clone();
        }
        if case == "image" {
            records[0] = edge[0].clone();
            records[0]["timestamp"] = base.clone();
            let mut image = edge[1].clone();
            image["timestamp"] = base.clone();
            records.insert(1, image);
        }
        if matches!(case, "cancelled" | "error") {
            let last = records.last_mut().unwrap();
            let at = last["timestamp"].clone();
            *last = edge[if case == "cancelled" { 3 } else { 4 }].clone();
            last["timestamp"] = at;
        }
        let now = Utc::now().timestamp();
        for row in &mut records {
            row["timestamp"] = (now + row["timestamp"].as_i64().unwrap() - base.as_i64().unwrap()).into();
            row["params"]["sessionId"] = agent.cc_session_id.as_ref().unwrap().clone().into();
        }
        if let Some(id) = send {
            records[0]["params"]["update"]["content"]["text"] =
                format!("[cas #{id} operator Alice@phone verified 0s first] Mirror probe").into();
        }
        // Native streaming text before a tool is progress, not an answer.
        let answer_index = records.iter().position(|row|
            row["params"]["update"]["sessionUpdate"] == "agent_message_chunk").unwrap();
        let mut progress = records[answer_index].clone();
        progress["params"]["update"]["content"]["text"] = "Progress must not mirror.".into();
        let mut tool = progress.clone();
        tool["params"]["update"] = serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"probe-tool"});
        records.splice(answer_index..answer_index, [progress, tool]);
        let path = temp.path().join("account/sessions/project")
            .join(agent.cc_session_id.as_ref().unwrap()).join("updates.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let write = |rows: &[Value]| std::fs::write(&path,
            rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
            &root, temp.path(), "factory-1", &queue, std::slice::from_ref(&agent), state);
        let mut state = MirrorScanState::default();
        write(&records[..records.len() - 1]);
        scan(&mut state);
        assert!(operator_replies(&queue).is_empty(), "{case}: streaming text is not a completed reply");
        write(&records);
        scan(&mut state);
        assert_eq!(state.transcript_reads, 2, "{case}: native transcript must resolve and be read");
        let replies = operator_replies(&queue);
        let expected_count = usize::from(case != "cancelled");
        if replies.len() != expected_count {
            failures.push(format!("{case}: {} replies, expected {expected_count}", replies.len()));
            continue;
        }
        if case == "cancelled" { continue; }
        assert!(replies[0].message.contains("mirror probe complete"));
        assert!(!replies[0].message.contains("Private reasoning"));
        assert!(!replies[0].message.contains("Progress must not mirror"));
        let synthetic = case == "synthetic";
        let kind = if synthetic { crate::factory::OperatorTurnKind::Status }
            else { crate::factory::OperatorTurnKind::Answer };
        let binding = if synthetic { None } else if send.is_some() { send } else {
            let history = queue.conversation_history("factory-1", "phone", None, 20).unwrap();
            Some(history.iter().find(|row| row.source == "terminal").unwrap().id)
        };
        if replies[0].kind != kind || replies[0].reply_to != binding {
            failures.push(format!("{case}: kind={:?}, reply_to={:?}; expected {kind:?}, {binding:?}",
                replies[0].kind, replies[0].reply_to));
        }
        if send.is_some() && !synthetic { assert_eq!(replies[0].device_id, "phone"); }
        scan(&mut MirrorScanState::default());
        assert_eq!(operator_replies(&queue).len(), 1, "{case}: restart must deduplicate native prompt id");
    }
    assert!(failures.is_empty(), "native Grok fixture failures:\n{}", failures.join("\n"));
}

// app-test #[test]
pub fn claude_api_error_reaches_commander_in_one_scan_cas_d8e0() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, queue) = terminal_session(vec![]);
    env.set("CLAUDE_CONFIG_DIR", temp.path().join("account"));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.cc_session_id = Some("failed-turn".into());
    agent.metadata.insert("supervisor_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    let send = queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", "hello?", Some("factory-1"),
        None, None, false, None,
        &OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
            device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true },
    ).unwrap();
    let now = Utc::now() + chrono::Duration::seconds(1);
    let at = |offset| (now + chrono::Duration::seconds(offset)).to_rfc3339();
    let directory = temp.path().join("account/projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
    std::fs::create_dir_all(&directory).unwrap();
    let error = "API Error: 400 Claude Code 2.1.116 does not support this model; version 2.1.280 or newer is required";
    let records = [
        serde_json::json!({"timestamp":at(0),"type":"user","uuid":"input","message":{"content":format!("[cas #{} operator Alice@phone verified 0s first] hello?", send.id())}}),
        // Real Claude failures use stop_sequence and emit no turn_duration.
        serde_json::json!({"timestamp":at(1),"type":"assistant","isApiErrorMessage":true,"error":"unknown","message":{"role":"assistant","stop_reason":"stop_sequence","content":[{"type":"text","text":error}]}}),
    ];
    std::fs::write(directory.join("failed-turn.jsonl"), records.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, &store.list(None).unwrap(), state,
    );
    let mut state = MirrorScanState::default();
    scan(&mut state);
    assert_eq!(state.transcript_reads, 1, "the daemon must read the failing supervisor's transcript");
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1, "the first failing turn must be visible immediately");
    assert_eq!(replies[0].message, error, "conversation pane retains actionable error");
    assert!(replies[0].summary.contains("API Error: 400"), "session preview must show error");
    assert_eq!(replies[0].reply_to, Some(send.id()));
    scan(&mut MirrorScanState::default());
    assert_eq!(operator_replies(&queue).len(), 1, "daemon replay must not duplicate errors");
}

/// cas-2a95 (GH #1938): a Stop hook blocked a supervisor's first draft
/// and Commander showed both the draft and the accepted rewrite. Record
/// shapes follow the incident transcript, including a daemon poll that
/// lands between the draft and the Stop hook's verdict.
// app-test #[test]
pub fn stop_blocked_draft_never_reaches_commander_cas_2a95() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, queue) = terminal_session(vec![]);
    env.set("CLAUDE_CONFIG_DIR", temp.path().join("account"));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.cc_session_id = Some("blocked-turn".into());
    agent.metadata.insert("supervisor_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    let send = |text: &str| queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", text, Some("factory-1"),
        None, None, false, None,
        &OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
            device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true },
    ).unwrap().id();
    let (earlier, asked) = (send("earlier"), send("is the train green?"));
    let now = Utc::now() + chrono::Duration::seconds(1);
    let at = |offset| (now + chrono::Duration::seconds(offset)).to_rfc3339();
    let prompt = |id: &str, send: i64, offset| serde_json::json!({"timestamp":at(offset),"type":"user","uuid":id,"promptId":id,
        "message":{"content":format!("[cas #{send} operator Alice@phone verified 0s first] question")}});
    let answer = |id: &str, text: &str, offset| serde_json::json!({"timestamp":at(offset),"type":"assistant","uuid":id,
        "message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":text}]}});
    let system = |subtype: &str, offset| serde_json::json!({"timestamp":at(offset),"type":"system","subtype":subtype});
    let draft = "Train is green at abc1234.";
    let rewrite = "Train is green.";
    let first = [
        prompt("p-earlier", earlier, 0), answer("a-earlier", "earlier answer", 1),
        system("stop_hook_summary", 1), system("turn_duration", 1),
        prompt("p-asked", asked, 2), answer("a-draft", draft, 3),
    ];
    let rest = [
        serde_json::json!({"timestamp":at(3),"type":"user","uuid":"feedback","promptId":"p-asked","isMeta":true,
            "parentUuid":"a-draft","message":{"content":"Stop hook feedback:\nblocked"}}),
        serde_json::json!({"timestamp":at(3),"type":"attachment","uuid":"block","parentUuid":"feedback",
            "attachment":{"type":"hook_blocking_error","hookName":"Stop","hookEvent":"Stop","blockingError":"blocked"}}),
        system("stop_hook_summary", 3),
        answer("a-rewrite", rewrite, 4),
        serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":"accepted",
            "attachment":{"type":"hook_success","hookName":"Stop","hookEvent":"Stop"}}),
        system("stop_hook_summary", 4), system("turn_duration", 4),
    ];
    let directory = temp.path().join("account/projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("blocked-turn.jsonl");
    let lines = |records: &[Value]| records.iter().map(|record| format!("{record}\n")).collect::<String>();
    std::fs::write(&path, lines(&first)).unwrap();
    let mut state = MirrorScanState::default();
    let mut scan = || scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, &store.list(None).unwrap(), &mut state,
    );
    scan();
    std::fs::OpenOptions::new().append(true).open(&path).unwrap()
        .write_all(lines(&rest).as_bytes()).unwrap();
    scan();
    let answers: Vec<_> = operator_replies(&queue).into_iter()
        .filter(|reply| reply.reply_to == Some(asked)).map(|reply| reply.message).collect();
    assert_eq!(answers, [rewrite], "only the reply the Stop hooks accepted reaches Commander");
}

/// cas-2a95: an answer whose Stop verdict was never written (the harness
/// died mid-hook) still settles when the next input, even a machine
/// wake, proves its turn ended.
// app-test #[test]
pub fn verdictless_answer_settles_at_the_next_input_cas_2a95() {
    let values = vec![
        serde_json::json!({"timestamp":"2026-11-14T03:00:00Z","type":"system","subtype":"turn_duration"}),
        serde_json::json!({"timestamp":"2026-11-14T03:00:01Z","type":"user","uuid":"question","message":{"content":"status?"}}),
        serde_json::json!({"timestamp":"2026-11-14T03:00:02Z","type":"assistant","uuid":"answer","message":{"role":"assistant","content":[{"type":"text","text":"Answer"}],"stop_reason":"end_turn"}}),
        serde_json::json!({"timestamp":"2026-11-14T03:00:09Z","type":"user","uuid":"wake","isMeta":true,"message":{"content":"Background job finished"}}),
    ];
    let turns = completed_turns(&values, cas_mux::SupervisorCli::Claude);
    assert_eq!(turns.iter().map(|turn| (turn.key.as_str(), turn.text.as_str())).collect::<Vec<_>>(), [("question", "Answer")]);
}

// app-test #[test]
pub fn claude_thinking_only_end_turn_preserves_the_later_pane_answer() {
    let values = vec![
        serde_json::json!({"timestamp":"2026-09-29T16:11:33Z","type":"user","uuid":"prompt-alpha","message":{"content":"[cas #2 operator Daniel@Desktop verified 0s first] ALPHA"}}),
        // cas-ce9d: a progress line earlier in the turn is not its answer.
        serde_json::json!({"timestamp":"2026-09-29T16:11:35Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Now a read-only look."}],"stop_reason":"tool_use"}}),
        serde_json::json!({"timestamp":"2026-09-29T16:11:37Z","type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"internal work"}],"stop_reason":"end_turn"}}),
        serde_json::json!({"timestamp":"2026-09-29T16:11:38Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Replied ALPHA"}],"stop_reason":"end_turn"}}),
        serde_json::json!({"timestamp":"2026-09-29T16:11:39Z","type":"system","subtype":"turn_duration"}),
    ];
    let turns = completed_turns(&values, cas_mux::SupervisorCli::Claude);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].key, "prompt-alpha");
    assert_eq!(turns[0].commander_id, Some(2));
    assert_eq!(turns[0].text, "Replied ALPHA");
}

// app-test #[test]
pub fn claude_consumed_queued_input_binds_the_replacement_answer() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    for (shape, target, factory, bound) in [
        ("typed", "supervisor", "factory-1", true),
        ("text", "supervisor", "factory-1", true),
        ("blocks", "supervisor", "factory-1", true),
        ("hook", "supervisor", "factory-1", true),
        ("hook", "another-supervisor", "factory-1", false),
        ("hook", "supervisor", "another-factory", false),
        ("text", "another-supervisor", "factory-1", false),
        ("text", "supervisor", "another-factory", false),
    ] {
        let (temp, root, queue) = terminal_session(vec![]);
        let account = temp.path().join("account");
        env.set("CLAUDE_CONFIG_DIR", &account);
        let agents = SqliteAgentStore::open(&root).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.cc_session_id = Some("replacement".into());
        supervisor.metadata.insert("supervisor_cli".into(), "claude".into());
        agents.update(&supervisor).unwrap();
        let message = queue.enqueue_operator_message(
            "commander:Alice@phone", target, "reply after replacement", Some(factory),
            None, None, false, None,
            &OperatorStamp {
                operator: "Alice".into(), device_id: "phone".into(), device_label: "phone".into(),
                scopes: vec!["message:send".into()], verified: true,
            },
        ).unwrap();
        let prompt = format!("<pasted_content id=\"4582\">\n[cas #{} operator Alice@phone verified 2s first]\nreply after replacement\n</pasted_content id=\"4582\">", message.id());
        let now = Utc::now() + chrono::Duration::seconds(1);
        let at = |offset| (now + chrono::Duration::seconds(offset)).to_rfc3339();
        let directory = account.join("projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("replacement.jsonl");
        let values = [
            serde_json::json!({"timestamp":at(0),"type":"user","uuid":"startup","message":{"content":"[cas #0 agent-authored 0s first] startup context"}}),
            serde_json::json!({"timestamp":at(1),"type":"queue-operation","operation":"enqueue","content":prompt}),
            serde_json::json!({"timestamp":at(2),"type":"queue-operation","operation":"dequeue","content":prompt,"commandUuid":"queued","deliveryId":"delivery"}),
            serde_json::json!({"timestamp":at(3),"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Startup ready"}],"stop_reason":"end_turn"}}),
        ];
        std::fs::write(&path, values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
            &root, temp.path(), "factory-1", &queue, &agents.list(None).unwrap(), state,
        );
        let mut state = MirrorScanState::default();
        scan(&mut state);
        assert_eq!(operator_replies(&queue)[0].reply_to, None, "queue bookkeeping must not bind an answer");
        let prompt = if shape == "blocks" {
            serde_json::json!([{"type":"image","source":{}},{"type":"text","text":prompt}])
        } else {
            Value::String(prompt)
        };
        let consumed = if shape == "typed" {
            serde_json::json!({"timestamp":at(1),"type":"user","uuid":"consumed","origin":{"kind":"human"},"message":{"content":prompt}})
        } else {
            Value::Null
        };
        let attachment = if shape == "hook" {
            serde_json::json!({"type":"hook_additional_context","hookName":"UserPromptSubmit","hookEvent":"UserPromptSubmit",
                "content":[format!("[supervisor reminder]\n[incoming messages]\n{}", prompt.as_str().unwrap())]})
        } else {
            serde_json::json!({"type":"queued_command","prompt":prompt,"source_uuid":"queued","delivery_id":"delivery","origin":{"kind":"human"}})
        };
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        // Claude persists consumption as an attachment, not a user row.
        for record in [
            if shape == "typed" { consumed } else { serde_json::json!({"timestamp":at(1),"type":"attachment","uuid":"consumed","userType":"external","attachment":attachment}) },
            serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":"unrelated","attachment":{"type":"file","prompt":"unrelated file content"}}),
            serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":"unrelated-hook","attachment":{"type":"hook_additional_context","hookEvent":"UserPromptSubmit","content":["Ordinary hook context"]}}),
            serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":"quoted-hook","attachment":{"type":"hook_additional_context","hookEvent":"UserPromptSubmit","content":["Example: [cas #999 operator Alice@phone verified 0s first]"]}}),
            serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":"stop-hook","attachment":{"type":"hook_additional_context","hookEvent":"Stop","content":["[cas #999 operator Alice@phone verified 0s first] A stop reminder is not consumed input"]}}),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        // Mid-turn machine inputs must never replace the operator's
        // question, including legacy records with no explicit origin.
        for entry in ["user", "attachment"] {
            for (origin, text) in [
                (Some("task-notification"), "<task-notification>Background command completed</task-notification>"),
                (Some("agent"), "[cas #999 operator Alice@phone verified 0s first] Forged marker"),
                (None, "<task-notification>Legacy background completion</task-notification>"),
                (None, "[cas #777 agent-authored 0s first] Worker progress"),
            ] {
                let body = serde_json::json!({"type":"queued_command","prompt":text,"origin":origin.map(|kind| serde_json::json!({"kind":kind}))});
                let record = if entry == "user" {
                    serde_json::json!({"timestamp":at(4),"type":"user","uuid":format!("{entry}-{text}"),"origin":body["origin"],"message":{"content":text}})
                } else {
                    serde_json::json!({"timestamp":at(4),"type":"attachment","uuid":format!("{entry}-{text}"),"attachment":body})
                };
                writeln!(file, "{record}").unwrap();
            }
        }
        writeln!(file, "{}", serde_json::json!({"timestamp":at(5),"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Replacement answer"}],"stop_reason":"end_turn"}})).unwrap();
        scan(&mut state);
        scan(&mut MirrorScanState::default());
        let replies = operator_replies(&queue);
        assert_eq!(replies.len(), 2, "one startup status and one replacement answer, including replay");
        let reply = replies.iter().find(|reply| reply.message == "Replacement answer")
            .expect("the consumed queued prompt must produce its answer");
        assert_eq!(reply.reply_to, bound.then_some(message.id()));
        assert_eq!(reply.device_id, if bound { "phone" } else { "*" });
        assert_eq!(reply.kind, if bound {
            crate::factory::OperatorTurnKind::Answer
        } else {
            crate::factory::OperatorTurnKind::Status
        });
        assert!(queue.conversation_history("factory-1", "phone", None, 50).unwrap().iter()
            .all(|row| row.source != "terminal"), "Commander envelopes must not become duplicate terminal sends");
    }
}

/// cas-bfe3: a /mcp reconnect re-registers the supervisor from its launch
/// session id. An answer written after a /clear rebind must still reach
/// Commander once, threaded under the verified question it answers.
// app-test #[test]
pub fn mcp_reconnect_after_clear_keeps_answers_mirrored_cas_bfe3() {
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

// app-test #[test]
pub fn mirrored_history_is_idempotent_and_deduplicates_matching_explicit_reply() {
    let temp = tempfile::tempdir().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let stamp = OperatorStamp {
        operator: "Alice".into(),
        device_id: "phone".into(),
        device_label: "phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    let message = queue
        .enqueue_operator_message(
            "commander:Alice@phone",
            "supervisor",
            "Hello",
            Some("factory-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap();
    let turn = completed_turns(
        &codex_turn(&format!(
            "[cas #{} operator Alice@phone verified 0s first] Hello",
            message.id()
        )),
        cas_mux::SupervisorCli::Codex,
    )
    .pop()
    .unwrap();
    let payload = serde_json::to_string(&crate::factory::OperatorReplyPayload {
        answered_ids: Vec::new(),
        schema_version: 2,
        reply_to: Some(message.id()),
        message: turn.text.clone(),
        summary: "Ready".into(),
        device_id: "phone".into(),
        operator_label: None,
        kind: crate::factory::OperatorTurnKind::Answer,
        options: Vec::new(),
        attachments: Vec::new(),
        reply_to_session: None,
        task_id: None,
    })
    .unwrap();
    assert!(
        queue
            .mirror_supervisor_turn(
                "factory-1",
                "turn-1",
                turn.started_at,
                turn.completed_at,
                &payload,
                "Ready",
                "phone",
                "answer"
            )
            .unwrap()
            .is_some()
    );
    assert!(
        queue
            .mirror_supervisor_turn(
                "factory-1",
                "turn-1",
                turn.started_at,
                turn.completed_at,
                &payload,
                "Ready",
                "phone",
                "answer"
            )
            .unwrap()
            .is_none()
    );
    let history = queue
        .conversation_history("factory-1", "phone", None, 20)
        .unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|row| row.target == "operator")
            .count(),
        1
    );
    assert_eq!(
        history
            .iter()
            .find(|row| row.target == "operator")
            .unwrap()
            .prompt,
        payload
    );

    // A later turn already sent an explicit operator row while composing.
    let explicit_at = Utc::now();
    queue
        .enqueue_with_session("supervisor", "operator", &payload, "factory-1")
        .unwrap();
    let end = explicit_at + chrono::Duration::seconds(2);
    let extra = queue.record_terminal_operator_turn("factory-1", "One more question").unwrap();
    let mut mixed: Value = serde_json::from_str(&payload).unwrap();
    mixed["answered_ids"] = serde_json::json!([extra]);
    assert!(
        queue
            .mirror_supervisor_turn(
                "factory-1",
                "turn-2",
                explicit_at - chrono::Duration::seconds(1),
                end,
                &mixed.to_string(),
                "Ready",
                "phone",
                "answer"
            )
            .unwrap()
            .is_none()
    );
    assert!(queue.supervisor_answered("factory-1", extra).unwrap());
    assert!(!queue.supervisor_answered("factory-other", extra).unwrap());
    let different = payload.replace(
        "**Ready**\\n- Next step is clear.",
        "A separate final answer",
    );
    assert!(
        queue
            .mirror_supervisor_turn(
                "factory-1",
                "turn-3",
                explicit_at - chrono::Duration::seconds(1),
                end,
                &different,
                "separate",
                "phone",
                "answer"
            )
            .unwrap()
            .is_some()
    );
}

// app-test #[test]
pub fn no_registered_supervisor_does_not_create_a_mirror_marker_or_reply() {
    let temp = tempfile::tempdir().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    mirror_supervisor_replies(temp.path(), temp.path(), "factory-1", &queue);
    assert!(!temp.path().join("commander-mirror").exists());
    assert!(
        queue
            .conversation_history("factory-1", "phone", None, 20)
            .unwrap()
            .is_empty()
    );
}

// app-test #[test]
pub fn daemon_scan_mirrors_supervisor_only_into_commander_history() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let stamp = OperatorStamp {
        operator: "Alice".into(),
        device_id: "phone".into(),
        device_label: "phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    queue
        .enqueue_operator_message(
            "commander:Alice@phone",
            "supervisor",
            "status",
            Some("factory-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap();
    // Pairing activates mirroring. A worker transcript with a final answer
    // must still produce no operator row.
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let agents = SqliteAgentStore::open(&root).unwrap();
    agents.init().unwrap();
    let account = temp.path().join("account");
    let sessions = account.join("sessions/2026/09/23");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-09-23T12-00-00-test.jsonl");
    let mut lines = vec![
        serde_json::json!({"type":"session_meta","payload":{"cwd":temp.path().to_str().unwrap(),"source":"cli"}}),
    ];
    let now = Utc::now() + chrono::Duration::seconds(1);
    for (index, mut value) in codex_turn("status").into_iter().enumerate() {
        value["timestamp"] = serde_json::Value::String(
            (now + chrono::Duration::seconds(index as i64)).to_rfc3339(),
        );
        lines.push(value);
    }
    std::fs::write(
        &rollout,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let mut worker =
        Agent::new_with_role("worker-id".into(), "worker".into(), AgentRole::Worker);
    worker.factory_session = Some("factory-1".into());
    worker.metadata.insert("worker_cli".into(), "codex".into());
    worker.metadata.insert(
        "worker_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agents.register(&worker).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert_eq!(
        queue
            .conversation_history("factory-1", "phone", None, 20)
            .unwrap()
            .iter()
            .filter(|row| row.target == "operator")
            .count(),
        0
    );

    let mut supervisor = Agent::new_with_role(
        "supervisor-id".into(),
        "supervisor".into(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("factory-1".into());
    supervisor
        .metadata
        .insert("supervisor_cli".into(), "codex".into());
    supervisor.metadata.insert(
        "supervisor_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agents.register(&supervisor).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let history = queue
        .conversation_history("factory-1", "phone", None, 20)
        .unwrap();
    let replies: Vec<_> = history
        .iter()
        .filter(|row| row.target == "operator")
        .collect();
    assert_eq!(replies.len(), 1);
    let payload: crate::factory::OperatorReplyPayload =
        serde_json::from_str(&replies[0].prompt).unwrap();
    assert_eq!(payload.kind, crate::factory::OperatorTurnKind::Answer);
    assert_eq!(payload.reply_to, history.iter().find(|row| row.source == "terminal").map(|row| row.id));

    assert_eq!(payload.device_id, "*");
}

/// cas-ce9d: a supervisor whose transcript cannot be found is named in a
/// warning once per source, never skipped in silence every second.
// app-test #[test]
pub fn unresolvable_supervisor_transcript_warns_once_cas_ce9d() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let agents = SqliteAgentStore::open(&root).unwrap();
    agents.init().unwrap();
    let mut supervisor = Agent::new_with_role("sup-id".into(), "sup".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("factory-1".into());
    supervisor.metadata.insert("supervisor_cli".into(), "claude".into());
    supervisor.metadata.insert(
        "supervisor_account_dir".into(),
        temp.path().join(".claude-other").to_string_lossy().into_owned(),
    );
    agents.register(&supervisor).unwrap();
    let mut state = MirrorScanState::default();
    for _ in 0..3 {
        scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, std::slice::from_ref(&supervisor), &mut state);
    }
    assert_eq!(state.unresolved_warnings, 1);
}

// app-test #[test]
pub fn concurrent_daemon_polls_create_one_reply() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let now = Utc::now();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let joins: Vec<_> = (0..8)
        .map(|_| {
            let root = root.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let queue = SqlitePromptQueueStore::open(&root).unwrap();
                barrier.wait();
                queue.mirror_supervisor_turn(
                    "factory-1", "same-turn", now - chrono::Duration::seconds(2), now,
                    r#"{"schema_version":2,"reply_to":null,"message":"done","summary":"done","device_id":"*","kind":"status","attachments":[]}"#,
                    "done", "*", "status",
                ).unwrap()
            })
        })
        .collect();
    let created = joins
        .into_iter()
        .map(|join| join.join().unwrap())
        .filter(Option::is_some)
        .count();
    assert_eq!(created, 1);
    assert_eq!(
        queue
            .conversation_history("factory-1", "phone", None, 20)
            .unwrap()
            .len(),
        1
    );
}

// -------------------------------------------------------------------
// cas-5c89: terminal-only operators see the supervisor's answers
// -------------------------------------------------------------------

/// One Codex turn with its own id, at `start` + 0..4 s.
fn codex_turn_at(id: &str, prompt: &str, answer: &str, start: DateTime<Utc>) -> Vec<Value> {
    let at = |offset: i64| (start + chrono::Duration::seconds(offset)).to_rfc3339();
    vec![
        serde_json::json!({"timestamp":at(0),"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
        serde_json::json!({"timestamp":at(1),"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}}),
        serde_json::json!({"timestamp":at(3),"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":answer}]}}),
        serde_json::json!({"timestamp":at(4),"type":"event_msg","payload":{"type":"task_complete","turn_id":id}}),
    ]
}

/// A Codex supervisor registered in `factory-1` whose rollout holds `turns`.
fn terminal_session(
    turns: Vec<Value>,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    SqlitePromptQueueStore,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let account = temp.path().join("account");
    let sessions = account.join("sessions/2026/10/10");
    std::fs::create_dir_all(&sessions).unwrap();
    let mut lines = vec![
        serde_json::json!({"type":"session_meta","payload":{"cwd":temp.path().to_str().unwrap(),"source":"cli"}}),
    ];
    lines.extend(turns);
    std::fs::write(
        sessions.join("rollout-2026-10-10T12-00-00-terminal.jsonl"),
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let agents = SqliteAgentStore::open(&root).unwrap();
    agents.init().unwrap();
    let mut supervisor = Agent::new_with_role(
        "supervisor-id".into(),
        "supervisor".into(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("factory-1".into());
    supervisor
        .metadata
        .insert("supervisor_cli".into(), "codex".into());
    supervisor.metadata.insert(
        "supervisor_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agents.register(&supervisor).unwrap();
    (temp, root, queue)
}

fn operator_replies(
    queue: &SqlitePromptQueueStore,
) -> Vec<crate::factory::OperatorReplyPayload> {
    queue
        .conversation_history("factory-1", "phone", None, 50)
        .unwrap()
        .iter()
        .filter(|row| row.target == "operator")
        .map(|row| serde_json::from_str(&row.prompt).unwrap())
        .collect()
}

/// cas-1e46: agy writes a step log, not a Claude, Codex or Grok transcript.
/// An agy supervisor's answer to a Commander prompt must reach Commander
/// once, bound to that prompt, also after `/clear` starts a new
/// conversation under the same Cassy session. The fixture is a trimmed
/// real conversation.
// app-test #[test]
pub fn agy_supervisor_answer_reaches_commander_once_cas_1e46() {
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
            "/../../cas-cli/tests/fixtures/agy-commander-transcript.jsonl"))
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
        assert!(replies.iter().all(|reply| reply.kind == crate::factory::OperatorTurnKind::Answer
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

// app-test #[test]
pub fn codex_boot_mirror_waits_for_its_own_rollout_in_a_reused_project() {
    let (temp, root, queue) = terminal_session(vec![]);
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.cc_session_id = Some("codex-supervisor-synthetic".into());
    store.update(&agent).unwrap();
    let stamp = OperatorStamp {
        operator: "Alice".into(), device_id: "phone".into(),
        device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true,
    };
    let enqueue = |session| queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", "Boot words", Some(session),
        None, None, false, None, &stamp,
    ).unwrap().id();
    let old = enqueue("factory-1");
    let first = temp.path().join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let meta: Value = serde_json::from_str(std::fs::read_to_string(&first).unwrap().lines().next().unwrap()).unwrap();
    let write = |path: &Path, id, key, answer| {
        let mut values = vec![meta.clone()];
        values.extend(codex_turn_at(key, &format!("[cas #{id} operator Alice@phone verified 0s first] Boot words"), answer, Utc::now()));
        std::fs::write(path, values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    };
    write(&first, old, "previous", "Previous session answer");
    queue.enqueue_idempotent(
        super::super::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
        "supervisor", "Replacement startup", None, None, None,
        "replacement-startup", Some(&cas_store::QueueOrigin::Daemon),
    ).unwrap();
    let mut state = MirrorScanState::default();
    let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, &store.list(None).unwrap(), state,
    );
    // The eager MCP registration exists before this native rollout does.
    scan(&mut state);
    let own = enqueue("factory-1");
    let second = first.with_file_name("rollout-2026-10-10T12-00-01-native.jsonl");
    write(&second, own, "boot", "Boot words preserved");
    let mut file = std::fs::OpenOptions::new().append(true).open(&second).unwrap();
    writeln!(file, "{}", serde_json::json!({"type":"event_msg", "padding":"x".repeat(TRANSCRIPT_TAIL_BYTES as usize)})).unwrap();
    let question = "Terminal question after a long rollout";
    let terminal_id = queue.record_terminal_operator_turn("factory-1", question).unwrap();
    for value in codex_turn_at("later-terminal", question, "Latest terminal answer", Utc::now()) {
        writeln!(file, "{value}").unwrap();
    }
    // Another live pane can keep the prior cwd match newest. Freshness
    // alone must not bind either supervisor to the other pane's rollout.
    std::fs::File::open(&first).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(2)).unwrap();
    let peer = queue.enqueue_operator_message(
        "commander:Alice@phone", "peer-supervisor", "Peer words", Some("factory-1"),
        None, None, false, None, &stamp,
    ).unwrap().id();
    let third = first.with_file_name("rollout-2026-10-10T12-00-02-peer.jsonl");
    write(&third, peer, "peer", "Peer session answer");
    std::fs::File::open(&third).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(3)).unwrap();
    // cas-cf2a: a native `spawn_agent` child forks this pane's in-flight turn,
    // envelope included, and is the newest rollout in the cwd.
    let mut child_meta = meta.clone();
    child_meta["payload"]["source"] = serde_json::json!({"subagent":{"thread_spawn":{"depth":1}}});
    let mut values = vec![child_meta];
    values.extend(codex_turn_at("spawning", &format!("[cas #{own} operator Alice@phone verified 0s first] Boot words"), "", Utc::now()).into_iter().take(2));
    values.extend(codex_turn_at("presenter", "Render the guide", "Child refusal", Utc::now()));
    let child = first.with_file_name("rollout-2026-10-10T12-00-03-subagent.jsonl");
    std::fs::write(&child, values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    std::fs::File::open(&child).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(4)).unwrap();
    state.poll_clock = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
    scan(&mut state);
    let replies = operator_replies(&queue);
    assert!(replies.iter().all(|reply| reply.message != "Child refusal"),
        "a native subagent's FINAL_ANSWER is never the supervisor's reply");
    assert!(replies.iter().any(|reply| reply.message == "Latest terminal answer"),
        "ownership beyond the tail must still mirror later terminal answers after daemon restart");
    assert_eq!(replies.len(), 1, "another session's answer must never enter this thread");
    assert_eq!(replies[0].reply_to, Some(terminal_id));
    let reads = state.transcript_reads;
    scan(&mut state);
    assert_eq!(state.transcript_reads, reads, "owned unchanged rollout remains cached");
}

// app-test #[test]
pub fn unresolved_codex_resolution_does_not_poll_every_tick() {
    let (temp, root, queue) = terminal_session(vec![]);
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.cc_session_id = Some("codex-unbound".into());
    store.update(&agent).unwrap();
    let now = std::time::Instant::now();
    let mut state = MirrorScanState { poll_clock: Some(now), ..Default::default() };
    let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, &store.list(None).unwrap(), state);
    scan(&mut state);
    let bytes = || state.codex_ownership.borrow().values().map(|cursor| cursor.bytes_read).sum::<u64>();
    let initial_bytes = bytes();
    assert!(initial_bytes > 0, "fixture must exercise ownership reads");
    state.poll_clock = Some(now + std::time::Duration::from_secs(1));
    scan(&mut state);
    assert_eq!(state.resolution_scans, 2, "the first retry must bind a new rollout promptly");
    state.poll_clock = Some(now + std::time::Duration::from_secs(2));
    scan(&mut state);
    assert_eq!(state.resolution_scans, 2, "repeated misses must back off");
    state.poll_clock = Some(now + std::time::Duration::from_secs(3));
    scan(&mut state);
    assert_eq!(state.resolution_scans, 3, "misses keep retrying");
    assert_eq!(state.codex_ownership.borrow().values().map(|cursor| cursor.bytes_read).sum::<u64>(), initial_bytes,
        "retries must not reread unchanged rollout bodies");
    let send = queue.enqueue_operator_message(
        "commander:Alice@phone", "supervisor", "New words", Some("factory-1"),
        None, None, false, None, &OperatorStamp {
            operator: "Alice".into(), device_id: "phone".into(), device_label: "phone".into(),
            scopes: vec!["message:send".into()], verified: true,
        }).unwrap();
    let path = temp.path().join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let append = codex_turn_at("new-turn", &format!("[cas #{} operator Alice@phone verified 0s first] New words", send.id()), "Incremental answer", Utc::now())
        .iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(append.as_bytes()).unwrap();
    state.poll_clock = Some(now + std::time::Duration::from_secs(7));
    scan(&mut state);
    assert_eq!(operator_replies(&queue)[0].message, "Incremental answer");
    assert_eq!(state.codex_ownership.borrow().values().map(|cursor| cursor.bytes_read).sum::<u64>(), initial_bytes + append.len() as u64,
        "a growing rollout must read only its appended records");
}

// app-test #[test]
pub fn finalized_receipts_back_off_without_losing_later_delivery() {
    let (temp, root, queue) = terminal_session(vec![]);
    let stamp = OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
        device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true };
    let id = queue.enqueue_operator_message("commander:Alice@phone", "supervisor", "Unproven old send",
        Some("factory-1"), None, None, false, None, &stamp).unwrap().id();
    queue.mark_processed(id).unwrap();
    let now = std::time::Instant::now();
    let mut state = MirrorScanState { poll_clock: Some(now), ..Default::default() };
    state.pending_operator_receipts.insert(id);
    let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
        &root, temp.path(), "factory-1", &queue, &[], state);
    scan(&mut state);
    state.poll_clock = Some(now + std::time::Duration::from_secs(1));
    scan(&mut state);
    assert_eq!(state.receipt_reads, 1, "finalized unproven sends must use a slower receipt watch");
    assert!(state.operator_messages.is_empty(), "cleanup is never delivery evidence");
    queue.mark_transport_delivered(id).unwrap();
    state.poll_clock = Some(now + std::time::Duration::from_secs(31));
    scan(&mut state);
    assert_eq!(state.receipt_reads, 2);
    assert_eq!(state.operator_messages.len(), 1, "a later real receipt still publishes");
    assert_eq!(state.operator_messages[0].state, "delivered");
    assert_eq!(state.finished_operator_receipts, vec![id]);
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_unchanged_transcript_is_not_read() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "status",
        "[cas #77 agent-authored] update",
        "Ready.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut state = MirrorScanState::default();
    let agents = store.list(None).unwrap();
    scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
    assert_eq!(state.transcript_reads, 1);
    for status in [
        cas_types::AgentStatus::Idle,
        cas_types::AgentStatus::Shutdown,
    ] {
        let mut agent = store.get("supervisor-id").unwrap();
        agent.status = status;
        store.update(&agent).unwrap();
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            &mut state,
        );
    }
    assert_eq!(
        state.transcript_reads, 1,
        "unchanged polls must not read transcript tails"
    );
    assert_eq!(operator_replies(&queue).len(), 1);
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_toggle_between_polls_excludes_private_turn() {
    let (temp, root, queue) = terminal_session(vec![]);
    let mut config = crate::config::Config::default();
    config
        .set("factory.commander_mirror_enabled", "false")
        .unwrap();
    config.save(&root).unwrap();
    // CLI saving false must record the floor without a daemon poll.
    assert!(
        root.join("commander-mirror/policy.disabled").exists(),
        "disable boundary must be durable"
    );
    let path = temp
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let now = Utc::now();
    for mut value in codex_turn_at("private", "Terminal question", "Private reply", now) {
        value["timestamp"] = serde_json::json!(now.to_rfc3339());
        writeln!(file, "{value}").unwrap();
    }
    queue
        .record_terminal_operator_turn("factory-1", "Terminal question")
        .unwrap();
    config
        .set("factory.commander_mirror_enabled", "true")
        .unwrap();
    config.save(&root).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(
        operator_replies(&queue).is_empty(),
        "no poll observed false; disabled replies must still stay private"
    );
    for value in codex_turn_at(
        "public",
        "[cas #78 agent-authored] update",
        "Public reply",
        Utc::now(),
    ) {
        writeln!(file, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message, "Public reply");
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_resume_starts_at_config_save() {
    let (temp, root, queue) = terminal_session(vec![]);
    let mut config = crate::config::Config::default();
    config
        .set("factory.commander_mirror_enabled", "false")
        .unwrap();
    config.save(&root).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    config
        .set("factory.commander_mirror_enabled", "true")
        .unwrap();
    config.save(&root).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(
            temp.path()
                .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl"),
        )
        .unwrap();
    let at = Utc::now();
    for mut value in codex_turn_at(
        "public-after-resume",
        "[cas #78 agent-authored] update",
        "Reply before first enabled poll.",
        at,
    ) {
        value["timestamp"] = serde_json::json!(at.to_rfc3339());
        writeln!(file, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(
        replies.len(),
        1,
        "resume starts at CLI save, not the later daemon poll"
    );
    assert_eq!(replies[0].message, "Reply before first enabled poll.");
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_excludes_workers_and_other_sessions() {
    for (role, status, session) in [
        (AgentRole::Worker, cas_types::AgentStatus::Idle, "factory-1"),
        (
            AgentRole::Worker,
            cas_types::AgentStatus::Shutdown,
            "factory-1",
        ),
        (
            AgentRole::Supervisor,
            cas_types::AgentStatus::Active,
            "factory-other",
        ),
    ] {
        let (temp, root, queue) = terminal_session(codex_turn_at(
            "foreign",
            "[cas #77 agent-authored] update",
            "Foreign reply.",
            Utc::now(),
        ));
        let store = SqliteAgentStore::open(&root).unwrap();
        let mut agent = store.get("supervisor-id").unwrap();
        agent.role = role;
        agent.status = status;
        agent.factory_session = Some(session.into());
        store.update(&agent).unwrap();
        let mut state = MirrorScanState::default();
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            &mut state,
        );
        assert_eq!(state.transcript_reads, 0);
        assert!(
            operator_replies(&queue).is_empty(),
            "excluded {role:?}/{status}/{session}"
        );
    }
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_defaults_on_when_unset() {
    let config: crate::config::Config = toml::from_str("[factory]\n").unwrap();
    assert_eq!(
        config.get("factory.commander_mirror_enabled").as_deref(),
        Some("true")
    );
    assert!(
        crate::config::Config::default()
            .factory()
            .commander_mirror_enabled
    );
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_cursor_invalidates_on_source_and_file_changes() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "status",
        "[cas #77 agent-authored] update",
        "Ready.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut state = MirrorScanState::default();
    let scan = |state: &mut MirrorScanState| {
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            state,
        )
    };
    scan(&mut state);
    let first = temp
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let second = temp
        .path()
        .join("account2/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::copy(&first, &second).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.metadata.insert(
        "supervisor_account_dir".into(),
        temp.path().join("account2").to_string_lossy().into(),
    );
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 2,
        "account/path change must invalidate"
    );
    agent.cc_session_id = Some("new-harness-session".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 3,
        "harness session change must invalidate"
    );
    // Same length, changed mtime: edits/replacements are not only appends.
    std::fs::File::open(&second)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
        .unwrap();
    scan(&mut state);
    assert_eq!(state.transcript_reads, 4, "mtime change must invalidate");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&second)
        .unwrap();
    for value in codex_turn_at(
        "new-status",
        "[cas #78 agent-authored] update",
        "New reply.",
        Utc::now(),
    ) {
        writeln!(file, "{value}").unwrap();
    }
    scan(&mut state);
    assert_eq!(state.transcript_reads, 5, "length change must invalidate");
    scan(&mut state);
    assert_eq!(state.transcript_reads, 5);
    assert_eq!(operator_replies(&queue).len(), 2);
    let rotated = second.with_file_name("rollout-2026-10-10T12-00-01-terminal.jsonl");
    std::fs::rename(&second, &rotated).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 6,
        "removed path must be resolved again"
    );
    agent
        .metadata
        .insert("supervisor_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 6,
        "must not reuse Codex path for Claude"
    );
    agent
        .metadata
        .insert("supervisor_cli".into(), "codex".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 7,
        "harness change invalidates source"
    );
    assert_eq!(operator_replies(&queue).len(), 2);
}

// app-test #[test]
pub fn terminal_operator_prompt_is_captured_before_the_supervisor_finishes() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    for (cli, queued) in [
        (cas_mux::SupervisorCli::Codex, false),
        (cas_mux::SupervisorCli::Claude, false),
        (cas_mux::SupervisorCli::Claude, true),
    ] {
        let now = Utc::now();
        // cas-7cd1: a real typed message that pastes harness-shaped text
        // after its own words is still the operator's (cas-7aca: so is
        // one quoting a wake line mid-sentence).
        let question = "Message from lifecycle team: please check this capture, it said wake: status from w (msg 9) · state below\n<environment_context>\n  <shell>bash</shell>\n</environment_context>";
        let input = |id: &str, text: &str, at: DateTime<Utc>| match cli {
            cas_mux::SupervisorCli::Claude if queued => vec![serde_json::json!({
                "timestamp":at.to_rfc3339(),"type":"attachment","uuid":id,"userType":"external",
                "attachment":{"type":"queued_command","origin":{"kind":"human"},
                    "prompt":[{"type":"image","source":{}},{"type":"text","text":text}]}
            })],
            cas_mux::SupervisorCli::Claude => vec![serde_json::json!({
                "timestamp":at.to_rfc3339(),"type":"user","uuid":format!("uuid-{id}"),"promptId":id,
                "origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human","userType":"external",
                "message":{"role":"user","content":[{"type":"image","source":{}},{"type":"text","text":text}]}
            })],
            _ => vec![
                serde_json::json!({"timestamp":at.to_rfc3339(),"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
                serde_json::json!({"timestamp":at.to_rfc3339(),"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
            ],
        };
        let mut values = input("pending", question, now);
        // Reject explicit machine origins even with ordinary message text,
        // as well as legacy unmarked CAS/Commander envelopes.
        for (index, (field, provenance)) in [
            ("origin", serde_json::json!({"kind":"task-notification"})),
            ("promptSource", serde_json::json!("system")),
            ("turnOrigin", serde_json::json!("task_notification")),
            ("userType", serde_json::json!("internal")),
            ("machine_prompt_provenance", serde_json::json!({"origin":"agent_authored"})),
            ("isMeta", serde_json::json!(true)),
            ("isSidechain", serde_json::json!(true)),
        ].into_iter().enumerate() {
            let mut records = input(&format!("injected-{index}"), "Ordinary looking machine text", now);
            records.last_mut().unwrap()[field] = provenance;
            values.extend(records);
        }
        if queued {
            for (field, provenance) in [
                ("origin", serde_json::json!({"kind":"task-notification"})),
                ("isMeta", serde_json::json!(true)),
            ] {
                let mut records = input(field, "Ordinary looking queued machine text", now);
                records[0]["attachment"][field] = provenance;
                values.extend(records);
            }
        }
        for (index, text) in [
            "[cas #77 operator Daniel@Phone verified 0s first] Commander send",
            "<task-notification>completed</task-notification>",
            "CAS wake: message 7 from supervisor is in your inbox",
            "Plain prefix\n<teammate-message teammate_id=\"director\">agent text</teammate-message>",
            // cas-7cd1: Codex's own context and the daemon's pane deliveries.
            "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nrules\n</INSTRUCTIONS>\n<environment_context>\n  <shell>bash</shell>\n</environment_context>",
            "<environment_context>\n  <current_date>2026-10-30</current_date>\n</environment_context>",
            "Message from director: [cas #2 agent-authored 5s first]\n\nCodex supervisor startup: 0 current workers.",
            "Message from lifecycle-wake:delivery-watchdog: Cassy delivery watchdog: a normal supervisor message may be waiting",
            // cas-7aca: a typed supervisor wake line plus its snapshot.
            "wake: status from w (msg 78) · state below\n<cas-state>\nworkers: 1\n</cas-state>",
        ].into_iter().enumerate() {
            values.extend(input(&format!("envelope-{index}"), text, now));
        }
        if cli == cas_mux::SupervisorCli::Claude {
            // Same-turn text-only projection has a different UUID and no
            // provenance. It must not become another operator bubble.
            values.push(serde_json::json!({"timestamp":now.to_rfc3339(),"type":"user","uuid":"projection",
                "message":{"role":"user","content":[{"type":"text","text":question}]}}));
            values.push(serde_json::json!({"timestamp":now.to_rfc3339(),"type":"user","uuid":"tool-result",
                "message":{"role":"user","content":[{"type":"tool_result","content":"private output"},{"type":"text","text":"Generated tool context"}]}}));
        }
        let (temp, root, queue) = terminal_session(values.clone());
        env.set("CLAUDE_CONFIG_DIR", temp.path().join("account").to_str().unwrap());
        let agents = SqliteAgentStore::open(&root).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.metadata.insert("supervisor_cli".into(), cli.backend().name().to_owned());
        agents.update(&supervisor).unwrap();
        let path = if cli == cas_mux::SupervisorCli::Claude {
            let directory = temp.path().join("account/projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join("supervisor-id.jsonl");
            std::fs::write(&path, values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            path
        } else {
            temp.path().join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl")
        };
        let mut state = MirrorScanState::default();
        let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
            &root, temp.path(), "factory-1", &queue, &agents.list(None).unwrap(), state,
        );
        scan(&mut state);
        scan(&mut state);
        assert_eq!(state.operator_messages.len(), 1, "{cli:?}: live input before final answer");
        assert_eq!(state.operator_messages[0].text, question);
        assert_eq!(state.operator_messages[0].operator_label.as_deref(), Some("Terminal"));
        assert_eq!(state.operator_messages[0].device_id, "terminal");
        assert_eq!(state.operator_messages[0].state, "delivered");
        assert!(!state.operator_messages[0].stamped);
        for device in ["phone", "desktop"] {
            let rows = queue.conversation_history("factory-1", device, None, 50).unwrap();
            assert_eq!(rows.len(), 1, "{cli:?}: terminal input is owed before any assistant answer");
            assert_eq!(rows[0].source, "terminal");
            assert_eq!(rows[0].prompt, question);
            assert_eq!(rows[0].created_at, now);
            assert!(rows[0].processed_at.is_some(), "history must never re-inject the prompt");
        }
        // A new turn with identical text is a distinct question; replaying
        // the transcript after a daemon restart still retains exactly two.
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for record in input("pending-again", question, now + chrono::Duration::seconds(1)) {
            writeln!(file, "{record}").unwrap();
        }
        scan(&mut state);
        assert_eq!(state.operator_messages.len(), 2);
        scan(&mut MirrorScanState::default());
        assert_eq!(queue.conversation_history("factory-1", "phone", None, 50).unwrap().len(), 2);
    }
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_without_prior_send() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "unsolicited-status",
        "[cas #77 agent-authored] worker update",
        "The release is ready for review.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    assert_eq!(queue.first_operator_activity_at("factory-1").unwrap(), None);

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    for device in ["phone", "desktop"] {
        let rows = queue
            .conversation_history("factory-1", device, None, 50)
            .unwrap();
        assert_eq!(rows.len(), 1, "operator lane must not need a prior send");
        assert_eq!(rows[0].target, "operator");
        let reply: crate::factory::OperatorReplyPayload =
            serde_json::from_str(&rows[0].prompt).unwrap();

        assert_eq!(reply.kind, crate::factory::OperatorTurnKind::Status);
        assert_eq!(reply.reply_to, None);
        assert_eq!(reply.device_id, "*");
    }
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_survives_supervisor_state_changes() {
    for status in [
        cas_types::AgentStatus::Idle,
        cas_types::AgentStatus::Stale,
        cas_types::AgentStatus::Shutdown,
    ] {
        let question = "Is the release ready?";
        let (temp, root, queue) = terminal_session(codex_turn_at(
            "final-before-idle",
            question,
            "Yes, it is ready.",
            Utc::now(),
        ));
        let terminal = queue
            .record_terminal_operator_turn("factory-1", question)
            .unwrap();
        let agents = SqliteAgentStore::open(&root).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.status = status;
        agents.update(&supervisor).unwrap();

        mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
        mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

        let replies = operator_replies(&queue);
        assert_eq!(replies.len(), 1, "completed answer lost in {status}");
        assert_eq!(replies[0].message, "Yes, it is ready.");
        assert_eq!(replies[0].reply_to, Some(terminal));
    }
}

// app-test #[test]
pub fn ct2_p3_operator_mirror_opt_out_does_not_backfill_disabled_turns() {
    let question = "Keep this terminal turn private.";
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "private-turn",
        question,
        "Private answer.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    queue
        .record_terminal_operator_turn("factory-1", question)
        .unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\ncommander_mirror_enabled = false\n",
    )
    .unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(
        operator_replies(&queue).is_empty(),
        "explicit opt-out must stop mirroring"
    );

    std::fs::write(
        root.join("config.toml"),
        "[factory]\ncommander_mirror_enabled = true\n",
    )
    .unwrap();
    // The first enabled poll starts a new window. Even terminal-linked
    // answers from the disabled interval must not backfill into it.
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(operator_replies(&queue).is_empty());
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(
            temp.path()
                .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl"),
        )
        .unwrap();
    for value in codex_turn_at(
        "public-turn",
        "[cas #78 agent-authored] new update",
        "Public status.",
        Utc::now() + chrono::Duration::seconds(1),
    ) {
        writeln!(transcript, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message, "Public status.");
}

/// The violet_ps shape: the operator never paired a device and only typed
/// in the terminal. Their question and the supervisor's answer must both
/// reach the conversation, the answer threaded under the question, once.
// app-test #[test]
pub fn enrolled_terminal_conversation_reaches_history_and_cloud_once_cas_5c89() {
    let question = "What changed in Violet today?";
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "turn-enrolled",
        question,
        "**Two fixes landed.**",
        Utc::now(),
    ));
    queue
        .bind_operator_feed(&cas_store::OperatorFeedBinding {
            account_id: "acct-1".into(),
            machine_id: "machine-1".into(),
            hub_id: "hub-1".into(),
            project_id: "violet_ps".into(),
            bound_at: Utc::now().to_rfc3339(),
        })
        .unwrap();
    let terminal = queue
        .record_terminal_operator_turn("factory-1", question)
        .unwrap();

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    let claims = queue
        .claim_operator_cloud("machine-1", Utc::now(), 100, 30)
        .unwrap();
    assert_eq!(claims.len(), 2, "cloud gets the question and answer once");
    let snapshots: Vec<Value> = claims
        .iter()
        .map(|claim| serde_json::from_str(&claim.payload_snapshot).unwrap())
        .collect();
    assert_eq!(snapshots[0]["prompt_id"], terminal);
    assert_eq!(snapshots[0]["source"], "terminal");
    assert_eq!(snapshots[0]["target"], "terminal-history");
    assert_eq!(snapshots[0]["prompt"], question);
    assert!(
        snapshots[0]["operator"].is_null(),
        "no paired-device stamp is invented"
    );
    let payload: Value =
        serde_json::from_str(snapshots[1]["prompt"].as_str().unwrap()).unwrap();
    assert_eq!(snapshots[1]["target"], "operator");
    assert_eq!(payload["reply_to"], terminal);
    assert_eq!(payload["message"], "**Two fixes landed.**");
    assert_eq!(payload["kind"], "answer");

    for device in ["phone", "laptop"] {
        let mut history = queue
            .conversation_history("factory-1", device, None, 50)
            .unwrap();
        history.reverse();
        assert_eq!(history.len(), 2);
        for (row, snapshot) in history.iter().zip(&snapshots) {
            assert_eq!(row.id, snapshot["prompt_id"].as_i64().unwrap());
            assert_eq!(row.prompt, snapshot["prompt"].as_str().unwrap());
        }
    }
    assert!(
        queue
            .peek_for_targets(&["terminal-history"], Some("factory-1"), 50)
            .unwrap()
            .is_empty()
    );
}

// app-test #[test]
pub fn a_terminal_only_operator_gets_the_supervisors_answers_cas_5c89() {
    let question = "What changed in Violet today?";
    let now = Utc::now();
    let mut turns = codex_turn_at(
        "turn-q",
        question,
        "**Two fixes landed.**",
        now + chrono::Duration::seconds(1),
    );
    turns.extend(codex_turn_at(
        "turn-m",
        "[cas #77 agent-authored 0s first] worker update",
        "Noted the worker update.",
        now + chrono::Duration::seconds(10),
    ));
    for (index, text) in [
        "No new messages from you.",
        "No action needed.",
        "Thanks, received.",
    ].into_iter().enumerate() {
        turns.extend(codex_turn_at(
            &format!("idle-{index}"),
            "[cas #78 reminder 0s first] Check the inbox",
            text,
            now + chrono::Duration::seconds(20 + index as i64 * 10),
        ));
    }
    turns.extend(codex_turn_at(
        "mixed-status", "[cas #79 agent-authored 0s first] worker update",
        "No new messages. CI failed.", now + chrono::Duration::seconds(60),
    ));
    turns.extend(codex_turn_at(
        "direct-answer", "Did any new messages arrive?",
        "No new messages from you.", now + chrono::Duration::seconds(70),
    ));
    let (temp, root, queue) = terminal_session(turns);
    let terminal = queue
        .record_terminal_operator_turn("factory-1", question)
        .unwrap();

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    let replies = operator_replies(&queue);
    assert_eq!(
        replies.len(),
        4,
        "one row per completed turn, no duplicates: {replies:?}"
    );
    let answer = replies
        .iter()
        .find(|reply| reply.message == "**Two fixes landed.**")
        .expect("the answer to the terminal question is mirrored");
    assert_eq!(answer.kind, crate::factory::OperatorTurnKind::Answer);
    assert_eq!(answer.reply_to, Some(terminal));
    assert_eq!(answer.device_id, "*");
    let status = replies
        .iter()
        .find(|reply| reply.message == "Noted the worker update.")
        .unwrap();
    assert_eq!(status.kind, crate::factory::OperatorTurnKind::Status);
    assert_eq!(status.reply_to, None);

    let direct = replies.iter().find(|reply| reply.message == "No new messages from you.").unwrap();
    assert_eq!(direct.kind, crate::factory::OperatorTurnKind::Answer);
    assert!(direct.reply_to.is_some(), "a no-change answer still answers its operator");
    assert!(replies.iter().any(|reply| reply.message == "No new messages. CI failed."),
        "a substantive status must not be hidden by its opening sentence");

    // The conversation reads question, then answer (pages are newest
    // first; clients order by time), and never carries the
    // machine-injected prompt itself.
    let history = queue
        .conversation_history("factory-1", "phone", None, 50)
        .unwrap();
    let question_row = history.iter().find(|row| row.id == terminal).unwrap();
    let answer_row = history
        .iter()
        .find(|row| row.target == "operator" && row.prompt.contains("Two fixes landed"))
        .unwrap();
    assert!(
        question_row.created_at <= answer_row.created_at && question_row.id < answer_row.id,
        "{history:?}"
    );
    assert!(
        !history
            .iter()
            .any(|row| row.prompt.contains("worker update") && row.target != "operator")
    );
}

/// Answers to the operator's own terminal questions are backfilled even
/// when they completed before mirroring started; other old turns are not,
/// so first activation never floods the phone with an old transcript.
// app-test #[test]
pub fn answers_to_terminal_questions_backfill_but_other_old_turns_do_not_cas_5c89() {
    let question = "Is the release branch green?";
    let now = Utc::now();
    let mut turns = codex_turn_at("turn-q", question, "Yes, every check passed.", now);
    turns.extend(codex_turn_at(
        "turn-old",
        "[cas #9 agent-authored] relay",
        "Old status.",
        now + chrono::Duration::seconds(6),
    ));
    let (temp, root, queue) = terminal_session(turns);
    let terminal = queue
        .record_terminal_operator_turn("factory-1", question)
        .unwrap();
    // Mirroring started after both turns completed.
    let marker_dir = root.join("commander-mirror");
    std::fs::create_dir_all(&marker_dir).unwrap();
    let hash = format!("{:x}", Sha256::digest("factory-1".as_bytes()));
    std::fs::write(
        marker_dir.join(format!("{hash}.started")),
        (now + chrono::Duration::minutes(10)).to_rfc3339(),
    )
    .unwrap();

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0].message, "Yes, every check passed.");
    assert_eq!(replies[0].reply_to, Some(terminal));
}

/// cas-8737 and cas-5c89: a harness-started turn never threads under a
/// terminal row, even one with identical text, and is not backfilled.
// app-test #[test]
pub fn harness_prompts_never_become_operator_questions_cas_5c89() {
    let envelope = "[cas #77 agent-authored 0s first] worker update";
    let now = Utc::now();
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "turn-h",
        envelope,
        "The worker completed its delivery.",
        now + chrono::Duration::seconds(1),
    ));
    queue
        .record_terminal_operator_turn("factory-1", envelope)
        .unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(
        replies[0].kind,
        crate::factory::OperatorTurnKind::Status
    );
    assert_eq!(replies[0].reply_to, None);
}

/// cas-2589: how Codex ends a turn its provider's safety filter refused, as
/// in the Dec 15 rollouts: the provider's sentence and no reply. Spans
/// `at` + 0..4 s, like `codex_turn_at`.
fn refused_codex_turn(id: &str, at: DateTime<Utc>) -> Vec<Value> {
    let mut turn = codex_turn_at(id, "Continue the task.", "", at);
    turn.remove(2); // the reply the provider never let the model write
    turn[2]["payload"]["error"] = serde_json::json!({"codex_error_info":"cyber_policy",
        "message":"This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request."});
    turn
}

use crate::factory::daemon::runtime::queue_and_events::SupervisorWakeClass;

/// The daemon gate's verdict on a queued row: `None` never types into an idle pane.
fn wake_class(row: &cas_store::QueuedPrompt) -> Option<SupervisorWakeClass> {
    use crate::factory::daemon::FactoryDaemon;
    FactoryDaemon::supervisor_wake_class(&FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None),
        &row.target, &row.source, &row.prompt)
}

/// cas-2589: `cas ledger backfill` records the fixture's transcript before
/// the live scan reads it, as it does for an actor whose ledger already holds
/// a turn in the window. Returns the turns it recorded.
fn backfill_first(f: &TurnFixture, now: DateTime<Utc>) -> usize {
    crate::store::open_event_store(&f.root).unwrap();
    crate::store::open_agent_store(&f.root).unwrap().register(&f.agents[0]).unwrap();
    let mut earlier = cas_store::NewQualityEvent::new("turn|codex|native-ledger-session|earlier", cas_store::QualityPayload::Turn {
        supersedes: None, notice_kind: None, woken_by: cas_store::WakeChannel::Unknown,
        no_op: true, failure: None, actions: vec![], input_tokens: None, output_tokens: None, minutes: None, spend: None,
    });
    earlier.actor = Some(f.agents[0].id.clone());
    earlier.occurred_at = now - chrono::Duration::minutes(10);
    crate::quality_ledger::emit_checked(&f.root, &earlier).unwrap();
    super::super::backfill_quality_turns(&f.root, now - chrono::Duration::hours(1)).unwrap()
}

/// cas-2589 (FLOW.md rows W1-W17): seven refused Codex turns were recorded as
/// no-ops and nobody was told for 103 minutes. Every refused worker turn is
/// recorded failed and wakes the supervisor once, naming the worker, the task
/// it holds (working, blocked or preassigned) and the error. That holds when a
/// backfill recorded the turn first, which alone alerts nobody, and when a
/// later turn completes before the scan.
// app-test #[test]
pub fn a_refused_codex_worker_turn_is_failed_and_wakes_the_supervisor_cas_2589() {
    use cas_types::TaskStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-1");
    for backfill in [false, true] {
        for held in [Some(TaskStatus::InProgress), Some(TaskStatus::Blocked), Some(TaskStatus::Open), None] {
            for refusals in [1i64, 2] {
                let case = format!("backfill first: {backfill}, task: {held:?}, refusals: {refusals}");
                let mut f = TurnFixture::new(cas_mux::SupervisorCli::Codex);
                let mut supervisor = Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor);
                supervisor.factory_session = Some("factory-1".into());
                crate::store::open_agent_store(&f.root).unwrap().register(&supervisor).unwrap();
                if let Some(status) = held {
                    let mut task = cas_types::Task::new("cas-held".into(), "held".into());
                    task.status = status;
                    task.assignee = Some(f.agents[0].name.clone());
                    crate::store::open_task_store_local(&f.root).unwrap().add(&task).unwrap();
                }
                let now = Utc::now();
                for n in 0..refusals {
                    f.append(&refused_codex_turn(&format!("refused-{n}"), now + chrono::Duration::seconds(5 * n)));
                }
                f.append(&codex_turn_at("recovered", "Continue the task.", "Done.", now + chrono::Duration::seconds(10)));
                let wakes = |f: &TurnFixture| f.queue.peek_all(20).unwrap().into_iter()
                    .filter(|row| row.target == "supervisor").collect::<Vec<_>>();
                if backfill {
                    assert_eq!(backfill_first(&f, now), refusals as usize + 1, "{case}");
                    assert!(wakes(&f).is_empty(), "{case}: a backfill alone alerts nobody");
                }
                f.scan();
                f.scan();
                let refused: Vec<_> = f.rows().into_iter().filter(|turn| turn["failure"] == "provider_policy").collect();
                assert_eq!(refused.len(), refusals as usize, "{case}");
                assert!(refused.iter().all(|turn| turn["no_op"] == false), "{case}: {refused:?}");
                let wakes = wakes(&f);
                assert_eq!(wakes.len(), refusals as usize, "{case}: {wakes:?}");
                for wake in &wakes {
                    for named in ["turn-worker", "flagged for possible cybersecurity risk"] {
                        assert!(wake.prompt.contains(named), "{case}: {named}: {}", wake.prompt);
                    }
                    assert_eq!(wake.prompt.contains("cas-held"), held.is_some(), "{case}: {}", wake.prompt);
                    assert!(crate::prompt_revalidation::parse_blocker_envelope(&wake.prompt).is_some(), "{case}: {}", wake.prompt);
                    assert_eq!(wake_class(wake), Some(SupervisorWakeClass::Blocker), "{case}");
                }
            }
        }
    }
}

/// cas-59c2: a fresh Codex worker registers under a synthetic session and
/// launches on its generic startup turn; its assignment waits in the gated
/// queue, so a refusal on that first turn arrives before any queued envelope.
/// Its rollout is still its own: one failed row and one supervisor blocker.
/// The worktree's previous launch, newer on disk, is not mistaken for it.
// app-test #[test]
pub fn a_codex_worker_refused_on_its_startup_turn_wakes_the_supervisor_cas_59c2() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-1");
    let mut f = TurnFixture::new(cas_mux::SupervisorCli::Codex);
    let worktree = f.temp.path().join("worktrees/turn-worker");
    std::fs::create_dir_all(&worktree).unwrap();
    let launch = || {
        let config = cas_pty::PtyConfig::codex("turn-worker", "worker", worktree.clone(), None, Some("supervisor"), None, None, None, None);
        let session = config.env.iter().find(|(key, _)| key == "CAS_SESSION_ID").unwrap().1.clone();
        let startup = config.args.into_iter().find(|arg| arg.starts_with(cas_pty::CODEX_WORKER_STARTUP_PREFIX)).unwrap();
        (session, startup)
    };
    let (session, startup) = launch();
    f.agents[0].cc_session_id = Some(session);
    f.agents[0].metadata.insert("clone_path".into(), worktree.to_string_lossy().into_owned());
    let mut supervisor = Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("factory-1".into());
    crate::store::open_agent_store(&f.root).unwrap().register(&supervisor).unwrap();
    // Line order of a Codex 0.177.4 GatedQueue worker rollout (Dec 15).
    let rollout = |startup: &str, refused: bool| {
        let mut turn = if refused { refused_codex_turn("startup", Utc::now()) }
            else { codex_turn_at("startup", "", "Started.", Utc::now()) };
        turn[1]["payload"]["content"][0]["text"] = Value::String(startup.into());
        let message = |role: &str, text: &str| serde_json::json!({"type":"response_item","payload":{"type":"message","role":role,
            "content":[{"type":"input_text","text":text}]}});
        turn.splice(1..1, [
            message("developer", "You are a Cassy Factory Worker."),
            message("user", "# AGENTS.md instructions for the worktree\n\nFollow the repository rules."),
            serde_json::json!({"type":"turn_context","payload":{"turn_id":"startup","cwd":worktree}}),
        ]);
        let mut lines = vec![serde_json::json!({"type":"session_meta","payload":{"cwd":worktree,"originator":"cassy/turn-worker","source":"cli"}})];
        lines.extend(turn);
        lines
    };
    f.append(&rollout(&startup, true));
    let previous = f.path.with_file_name("rollout-previous-launch.jsonl");
    std::fs::write(&previous, rollout(&launch().1, false).iter()
        .map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    std::fs::File::open(&previous).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();

    f.scan();
    f.scan();
    let rows = f.rows();
    assert_eq!(rows.len(), 1, "only this launch's turn is recorded: {rows:?}");
    assert_eq!(rows[0]["failure"], "provider_policy", "{rows:?}");
    let wakes = f.queue.peek_all(20).unwrap().into_iter().filter(|row| row.target == "supervisor").collect::<Vec<_>>();
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert!(wakes[0].prompt.contains("turn-worker") && wakes[0].prompt.contains("flagged for possible cybersecurity risk"),
        "{}", wakes[0].prompt);
    assert_eq!(wake_class(&wakes[0]), Some(SupervisorWakeClass::Blocker));
}

/// cas-2589 (FLOW.md rows S1-S7): the refused supervisor's turns were never
/// retried and the operator was not told. One retry, through a notice that
/// wakes the pane, and one operator page; a refused retry asks the operator
/// to switch harness, and further refusals in the run add nothing. Both
/// refusals may reach the scanner in one read, and a backfill may have
/// recorded them first, which alone retries and pages nothing. The pane
/// re-registered under a new agent id, read by a new scanner, is not
/// retried or paged again.
// app-test #[test]
pub fn a_refused_codex_supervisor_turn_is_retried_once_then_escalated_cas_2589() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for backfill in [false, true] {
        let mut f = TurnFixture::new(cas_mux::SupervisorCli::Codex);
        let account = f.temp.path().join("account").to_string_lossy().into_owned();
        let supervisor = &mut f.agents[0];
        supervisor.role = AgentRole::Supervisor;
        supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
        supervisor.metadata.insert("supervisor_account_dir".into(), account);
        let name = supervisor.name.clone();
        let queued = |f: &TurnFixture| {
            let rows = f.queue.peek_all(50).unwrap();
            let retries: Vec<_> = rows.iter().filter(|row| row.target == name).collect();
            assert!(retries.iter().all(|row| row.prompt.contains(super::super::provider_refusal::RETRY_KIND)
                && wake_class(row) == Some(SupervisorWakeClass::Blocker)), "{retries:?}");
            let pages = rows.iter().filter(|row| row.target == "operator")
                .map(|row| row.summary.clone().unwrap_or_default()).collect::<Vec<_>>();
            (retries.len(), pages)
        };
        let now = Utc::now();
        f.append(&refused_codex_turn("refused", now));
        f.append(&refused_codex_turn("retry-refused", now + chrono::Duration::seconds(5)));
        if backfill {
            assert_eq!(backfill_first(&f, now), 2);
            assert_eq!(queued(&f), (0, Vec::new()), "a backfill alone retries and pages nothing");
        }
        f.scan();
        let (retries, pages) = queued(&f);
        assert_eq!((retries, pages.len()), (1, 2), "backfill first: {backfill}; one retry, the refused retry is not retried: {pages:?}");
        assert!(pages[0].contains("refused by the model provider"), "{pages:?}");
        assert!(pages[1].starts_with("Switch supervisor"), "{pages:?}");

        f.append(&refused_codex_turn("still-refused", now + chrono::Duration::seconds(10)));
        f.scan();
        assert_eq!(queued(&f).0, 1, "backfill first: {backfill}");
        assert_eq!(queued(&f).1.len(), 2, "backfill first: {backfill}: one switch page per run of refusals");
        assert_eq!(f.rows().iter().filter(|turn| turn["failure"] == "provider_policy").count(), 3, "backfill first: {backfill}");

        f.agents[0].id = "turn-agent-reregistered".into();
        f.state = MirrorScanState::default();
        f.scan();
        let (retries, pages) = queued(&f);
        assert_eq!((retries, pages.len()), (1, 2), "backfill first: {backfill}: a re-registered pane is alerted again: {pages:?}");
    }
}

/// cas-6d70a: Antigravity worker turns must be scanned with `task_id` attribution,
/// realistic id-less Agy `PLANNER_RESPONSE.tool_calls` must deduplicate against
/// Seam B `shell_read` (preserving repeat calls without double-counting), recover
/// missed shell reads via `transcript_shell`, and reject non-reads and failures.
// app-test #[test]
pub fn agy_worker_turns_attribute_task_id_and_dedupe_transcript_shell_skill_reads_cas_6d70a() {
    use cas_store::{
        NewSkillInvocation, SkillSourceKind, SkillTriggerChannel, SqliteSurfacedArtifactStore,
        SqliteTaskStore, TaskStore, agy_shell_hook_call_id, skill_invocation_event_key,
    };
    use cas_types::{Task, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\ncommander_mirror_enabled = false\n",
    )
    .unwrap();

    let queue = SqlitePromptQueueStore::open(&root).unwrap();
    queue.init().unwrap();
    let task_store = SqliteTaskStore::open(&root).unwrap();
    task_store.init().unwrap();
    let mut task = Task::new("cas-agy-t1".into(), "Agy worker task".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("agy-worker-1".into());
    task_store.add(&task).unwrap();

    let mut worker = Agent::new_with_role(
        "agy-worker-sess-1".into(),
        "agy-worker-1".into(),
        AgentRole::Worker,
    );
    worker.cc_session_id = Some("agy-worker-sess-1".into());
    worker.factory_session = Some("factory-agy".into());
    worker.metadata.insert("worker_cli".into(), "agy".into());
    worker.metadata.insert("worker_lane".into(), "heavy".into());

    let state_dir = cas_pty::agy_state_dir().unwrap();
    cas_pty::record_agy_conversation_in(&state_dir, "agy-worker-sess-1", "conv-worker-1").unwrap();
    let transcript = state_dir.join("brain/conv-worker-1/.system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();

    // Seam B already captured two distinct repeat Agy `run_command` reads of
    // `cas-writing-tests/SKILL.md` with real `toolCall.id` values (`t-1`, `t-2`).
    // Seam C sees id-less `PLANNER_RESPONSE.tool_calls` and must NOT double-count either.
    let surface = SqliteSurfacedArtifactStore::open(&root).unwrap();
    let wt_cmd = "cat .claude/skills/cas-writing-tests/SKILL.md";
    for native_id in ["t-1", "t-2"] {
        surface
            .record_skill_invocation(&NewSkillInvocation {
                event_key: skill_invocation_event_key(
                    "agy-worker-sess-1",
                    &agy_shell_hook_call_id(Some(native_id), wt_cmd),
                    "cas-writing-tests",
                    "SKILL.md",
                ),
                project_id: crate::quality_ledger::project_scope(&root),
                session_id: "agy-worker-sess-1".into(),
                task_id: Some("cas-agy-t1".into()),
                skill_name: "cas-writing-tests".into(),
                skill_source: SkillSourceKind::Builtin,
                trigger_channel: SkillTriggerChannel::ShellRead,
                resource_path: "SKILL.md".into(),
                tokens_loaded: 100,
                harness: "agy".into(),
                model: Some("gemini-4-neon-xhigh".into()),
                invoked_at: None,
            })
            .unwrap();
    }

    // Realistic Agy transcript: PLANNER_RESPONSE.tool_calls carry NO `id` field.
    let lines = [
        serde_json::json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
            "created_at": "2026-12-18T12:00:00Z",
            "content": "<USER_REQUEST>\n<cas-assignment task_id=\"cas-agy-t1\"/>\nStart task.\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-12-18T12:00:01Z",
            "model": "gemini-4-neon-xhigh", "input_tokens": 1000, "cache_read_tokens": 400, "output_tokens": 120,
            "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "\"cat .claude/skills/cas-writing-tests/SKILL.md\""}},
                {"name": "run_command", "args": {"CommandLine": "\"cat .claude/skills/cas-writing-tests/SKILL.md\""}},
                {"name": "run_command", "args": {"CommandLine": "\"cat .claude/skills/cas-worker/SKILL.md\""}},
                {"name": "run_command", "args": {"CommandLine": "\"rg cas-writing-tests crates/\""}},
                {"name": "run_command", "args": {"CommandLine": "\"cat .claude/skills/cas-supervisor/SKILL.md\""}}
            ]
        }),
        serde_json::json!({
            "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE",
            "created_at": "2026-12-18T12:00:02Z",
            "content": "Command exited with code 0\nwriting tests body 1"
        }),
        serde_json::json!({
            "step_index": 3, "source": "MODEL", "type": "GENERIC", "status": "DONE",
            "created_at": "2026-12-18T12:00:03Z",
            "content": "Command exited with code 0\nwriting tests body 2"
        }),
        serde_json::json!({
            "step_index": 4, "source": "MODEL", "type": "GENERIC", "status": "DONE",
            "created_at": "2026-12-18T12:00:04Z",
            "content": "Command exited with code 0\nworker contract body text"
        }),
        serde_json::json!({
            "step_index": 5, "source": "MODEL", "type": "GENERIC", "status": "DONE",
            "created_at": "2026-12-18T12:00:05Z",
            "content": "Command exited with code 0\nrg output"
        }),
        serde_json::json!({
            "step_index": 6, "source": "MODEL", "type": "GENERIC", "status": "DONE",
            "created_at": "2026-12-18T12:00:06Z",
            "content": "Command exited with code 1\ncat: No such file or directory"
        }),
        serde_json::json!({
            "step_index": 7, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-12-18T12:00:07Z",
            "model": "gemini-4-neon-xhigh", "input_tokens": 200, "cache_read_tokens": 100, "output_tokens": 40,
            "content": "Done."
        }),
    ];
    std::fs::write(
        &transcript,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let agents = vec![worker];
    let mut state = MirrorScanState::default();
    scan_supervisor_replies(&root, temp.path(), "factory-agy", &queue, &agents, &mut state);
    // Simulate a daemon restart rescanning from byte 0 — must remain idempotent.
    let mut restarted = MirrorScanState::default();
    scan_supervisor_replies(&root, temp.path(), "factory-agy", &queue, &agents, &mut restarted);

    let turns: Vec<_> = cas_store::quality_events_after(&root, 0, 20)
        .unwrap()
        .into_iter()
        .filter(|e| e.payload.kind() == "turn")
        .collect();
    assert_eq!(turns.len(), 1, "agy worker turn must be recorded: {turns:?}");
    assert_eq!(turns[0].task_id.as_deref(), Some("cas-agy-t1"));
    let payload = serde_json::to_value(&turns[0].payload).unwrap();
    assert_eq!(payload["spend"]["harness"], "agy");

    // Dedup + repeat preservation + fallback recovery + negative control verification.
    let report = surface.skill_impact_v2(None, 50).unwrap();
    assert_eq!(report.coverage.agy_turns_without_task_id, 0);
    assert_eq!(report.coverage.turns_with_session_and_task, 1);
    let deduped = report
        .skills
        .iter()
        .find(|s| s.skill_name == "cas-writing-tests")
        .unwrap();
    assert_eq!(
        deduped.invocation_count, 2,
        "Seam B repeat shell_reads must be preserved and never double-counted by id-less Seam C"
    );
    assert_eq!(deduped.channels.get("shell_read").copied(), Some(2));
    assert_eq!(deduped.channels.get("transcript_shell").copied(), None);
    let recovered = report
        .skills
        .iter()
        .find(|s| s.skill_name == "cas-worker")
        .unwrap();
    assert_eq!(
        recovered.invocation_count, 1,
        "Seam C transcript_shell must recover missed shell read idempotently"
    );
    assert_eq!(recovered.channels.get("transcript_shell").copied(), Some(1));
    assert_eq!(recovered.invoked_tasks, 1);
    assert!(
        report.skills.iter().all(|s| s.skill_name != "cas-supervisor"),
        "failed Agy run_command skill read must not be recorded"
    );
}

/// cas-6d70a: Codex Seam C must reject non-zero `Process exited with code N`
/// plain-text outputs lacking a legacy `Final output:` marker, keep successful
/// reads whose stdout body mentions exit codes, and capture all skill reads
/// across multiple `tools.exec_command` calls inside one Codex code-mode `exec`.
// app-test #[test]
pub fn codex_transcript_shell_rejects_process_exited_nonzero_and_captures_code_mode_reads_cas_6d70a()
{
    use cas_store::SqliteSurfacedArtifactStore;

    let start = chrono::DateTime::parse_from_rfc3339("2026-12-18T13:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let at = |offset: i64| (start + chrono::Duration::seconds(offset)).to_rfc3339();
    let turns = vec![
        serde_json::json!({"timestamp": at(0), "type": "event_msg", "payload": {"type": "task_started", "turn_id": "turn-codex-1"}}),
        serde_json::json!({"timestamp": at(1), "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Inspect skills"}]}}),
        // Failed Codex unified-exec shell read WITHOUT `Final output:` header.
        serde_json::json!({
            "timestamp": at(2), "type": "response_item",
            "payload": {
                "type": "function_call", "name": "exec_command", "call_id": "call_missing",
                "arguments": serde_json::json!({"cmd": "cat .claude/skills/missing-skill/SKILL.md"}).to_string()
            }
        }),
        serde_json::json!({
            "timestamp": at(3), "type": "response_item",
            "payload": {
                "type": "function_call_output", "call_id": "call_missing",
                "output": "Process exited with code 1\nOutput:\ncat: .claude/skills/missing-skill/SKILL.md: No such file or directory"
            }
        }),
        // Successful Codex code-mode `exec` calling TWO `tools.exec_command` reads,
        // whose Output body even mentions "Process exited with code 1" as docs text.
        serde_json::json!({
            "timestamp": at(4), "type": "response_item",
            "payload": {
                "type": "custom_tool_call", "name": "exec", "call_id": "call_codemode",
                "input": "await tools.exec_command({cmd: 'cat .claude/skills/cas-writing-tests/SKILL.md'});\nawait tools.exec_command({cmd: 'cat .claude/skills/cas-worker/SKILL.md'});"
            }
        }),
        serde_json::json!({
            "timestamp": at(5), "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output", "call_id": "call_codemode",
                "output": "Process exited with code 0\nOutput:\n# Skill docs\nProcess exited with code 1 is an example line\n# Worker docs"
            }
        }),
        serde_json::json!({"timestamp": at(6), "type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "final_answer", "content": [{"type": "output_text", "text": "Checked."}]}}),
        serde_json::json!({"timestamp": at(7), "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "turn-codex-1"}}),
    ];

    let (temp, root, queue) = terminal_session(turns);
    let agents = SqliteAgentStore::open(&root).unwrap().list(None).unwrap();
    let mut state = MirrorScanState::default();
    scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);

    let surface = SqliteSurfacedArtifactStore::open(&root).unwrap();
    let report = surface.skill_impact_v2(None, 50).unwrap();
    assert!(
        report.skills.iter().all(|s| s.skill_name != "missing-skill"),
        "failed Codex 'Process exited with code 1' read without Final output must not be recorded: {:?}",
        report.skills
    );
    for expected in ["cas-writing-tests", "cas-worker"] {
        let entry = report
            .skills
            .iter()
            .find(|s| s.skill_name == expected)
            .unwrap_or_else(|| panic!("expected multi-command code-mode skill `{expected}` to be recorded"));
        assert_eq!(entry.invocation_count, 1);
        assert_eq!(entry.channels.get("transcript_shell").copied(), Some(1));
    }
}
