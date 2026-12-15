//! cas-5f67: the automatic supervisor handoff and clear, through the daemon's
//! real turn scanner.
use super::test_mcp_hooks::test_hooks;
use std::io::Write;
use std::path::{Path, PathBuf};

use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore};
use cas_types::{Agent, AgentRole, Task, TaskStatus};
use serde_json::json;

use super::commander_mirror::{MirrorScanState, scan_supervisor_replies};
use crate::supervisor_auto_clear::SOURCE;

const SESSION: &str = "factory-5f67";
const APPROVAL: &str = "[2026-11-07 18:17] ✅ DECISION OPERATOR APPROVED: cut v9.99.1 unattended once green";

struct Lane {
    _temp: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    transcript: PathBuf,
    queue: SqlitePromptQueueStore,
    agents: Vec<Agent>,
    state: MirrorScanState,
    turn: u32,
}

impl Lane {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().to_path_buf();
        let root = project.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory]\ncommander_mirror_enabled = false\nsupervisor_wake_input_budget = 1000000\n",
        )
        .unwrap();
        let queue = SqlitePromptQueueStore::open(&root).unwrap();
        queue.init().unwrap();
        let account = project.join("account");
        let mut supervisor = Agent::new_with_role("sup-5f67".into(), "calm-koala".into(), AgentRole::Supervisor);
        supervisor.cc_session_id = Some("native-5f67".into());
        supervisor.factory_session = Some(SESSION.into());
        supervisor.metadata.insert("supervisor_cli".into(), "claude".into());
        supervisor.metadata.insert("supervisor_account_dir".into(), account.to_string_lossy().into_owned());
        let store = SqliteAgentStore::open(&root).unwrap();
        store.init().unwrap();
        store.register(&supervisor).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut epic = Task::new("cas-train".into(), "Release train v9.99.1".into());
        epic.epic_verification_owner = Some(supervisor.id.clone());
        epic.status = TaskStatus::InProgress;
        tasks.add(&epic).unwrap();
        tasks.append_note("cas-train", APPROVAL).unwrap();
        let transcript = account
            .join("projects")
            .join(crate::factory_context_reset::claude_project_slug(&project.to_string_lossy()))
            .join("native-5f67.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "").unwrap();
        Self { _temp: temp, root, project, transcript, queue, agents: vec![supervisor], state: MirrorScanState::default(), turn: 0 }
    }

    /// Append one supervisor turn; `end=false` leaves it running.
    fn turn(&mut self, input_tokens: u64, end: bool) {
        self.turn += 1;
        let at = (chrono::Utc::now() + chrono::Duration::seconds(i64::from(self.turn))).to_rfc3339();
        let id = format!("turn-{}", self.turn);
        let mut lines = vec![json!({"type":"user","uuid":id,"timestamp":at,"message":{"content":"status?"}})];
        if end {
            lines.push(json!({"type":"assistant","timestamp":at,"message":{"id":format!("msg-{id}"),"role":"assistant",
                "usage":{"input_tokens":input_tokens,"output_tokens":5},"content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn"}}));
        }
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.transcript).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    fn scan(&mut self) {
        scan_supervisor_replies(&self.root, &self.project, SESSION, &self.queue, &self.agents, &mut self.state);
    }

    fn restart_path(&self) -> PathBuf {
        crate::factory_daemon_health::supervisor_restart_path(&self.root, SESSION)
    }

    fn handoffs(&self) -> Vec<cas_types::Entry> {
        crate::store::open_store(&self.root)
            .unwrap()
            .list()
            .unwrap()
            .into_iter()
            .filter(cas_core::memory::handoff::is_handoff)
            .collect()
    }

    fn current_handoff(&self) -> cas_types::Entry {
        let handoffs = self.handoffs();
        cas_core::memory::handoff::current_handoff(&handoffs, "supervisor", Some(&cas_core::memory::handoff::HandoffLineage::for_agent(&self.agents[0]))).unwrap().clone()
    }

}

fn merge_lock(root: &Path) -> crate::worktree::target_lock::DeliveryTargetLock {
    crate::worktree::target_lock::lock_delivery_target(root, Path::new("/repo/.git"), "main").unwrap()
}

// app-test #[test]
pub fn codex_window_pressure_hands_off_silently_at_first_idle_boundary() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (window, cap, threshold, hard_limit) in [
        (200_000, Some(300_000), 160_000, false),
        // GH #2922: without an explicit cap the 300,000 default no longer truncates.
        (475_000, None, 380_000, false),
        (200_000, None, 160_000, true),
    ] {
        let mut lane = Lane::new();
        let cap = cap.map(|cap| format!("supervisor_wake_input_budget={cap}\n")).unwrap_or_default();
        std::fs::write(lane.root.join("config.toml"), format!("[factory]\ncommander_mirror_enabled=false\n{cap}")).unwrap();
        let native = "019f84af-3121-7950-ba14-b01db2daa152";
        lane.agents[0].cc_session_id = Some(native.into());
        lane.agents[0].metadata.insert("supervisor_cli".into(), "codex".into());
        crate::store::open_agent_store(&lane.root).unwrap().update(&lane.agents[0]).unwrap();
        lane.transcript = PathBuf::from(&lane.agents[0].metadata["supervisor_account_dir"]).join("sessions").join(format!("rollout-{native}.jsonl"));
        std::fs::create_dir_all(lane.transcript.parent().unwrap()).unwrap();
        std::fs::write(&lane.transcript, format!("{}\n", json!({"type":"session_meta","payload":{"id":native,"cwd":lane.project}}))).unwrap();
        let append = |lane: &Lane, n: u64, input: u64, hard_limit: bool| {
            let at = (chrono::Utc::now() + chrono::Duration::seconds(n as i64)).to_rfc3339();
            let mut file = std::fs::OpenOptions::new().append(true).open(&lane.transcript).unwrap();
            let turn_id = format!("turn-{n}");
            writeln!(file, "{}", json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_started","turn_id":turn_id}})).unwrap();
            if !hard_limit {
                writeln!(file, "{}", json!({"timestamp":at,"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":input},"total_token_usage":{"input_tokens":input*n,"output_tokens":n*5},"model_context_window":window}}})).unwrap();
                writeln!(file, "{}", json!({"timestamp":at,"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"status ".repeat(1500)}]}})).unwrap();
            }
            writeln!(file, "{}", json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_complete","turn_id":turn_id,
                "error":hard_limit.then(|| json!({"codex_error_info":"context_window_exceeded"}))}})).unwrap();
        };
        // The clear starts at 90% of the budget: one token under waits, the floor clears.
        let floor = threshold * 9 / 10;
        append(&lane, 1, floor - 1, false);
        lane.scan();
        assert!(lane.handoffs().is_empty());
        append(&lane, 2, if hard_limit { floor - 1 } else { floor }, hard_limit);
        lane.scan();
        assert_eq!(lane.handoffs().len(), 1);
        let request = crate::factory_daemon_health::take_supervisor_restart(&lane.root, SESSION, chrono::Utc::now()).unwrap();
        assert_eq!(request.requester, SOURCE);
        assert!(lane.queue.peek_all(500).unwrap().is_empty());
        assert!(lane.current_handoff().content.contains(APPROVAL));
        lane.scan();
        assert!(!lane.restart_path().exists());
    }
}

// app-test #[test]
pub fn over_budget_wake_at_idle_boundary_hands_off_and_clears_once() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    lane.turn(1_300_000, true);
    lane.scan();
    assert_eq!(lane.handoffs().len(), 1);
    assert!(lane.current_handoff().content.contains(APPROVAL));
    let request = crate::factory_daemon_health::take_supervisor_restart(&lane.root, SESSION, chrono::Utc::now()).unwrap();
    assert_eq!(request.requester, SOURCE);
    assert!(lane.queue.peek_all(500).unwrap().is_empty());
    lane.scan();
    assert!(!lane.restart_path().exists());
}

/// GH #2922: a real agy row names gemini-4-neon-xhigh but no window. Its
/// declared 512K window at the default 80% is a 409,600 budget, so with no
/// explicit cap 368,639 does not clear. A switch to an undeclared model drops
/// that window and clears at the unknown-window 300,000 budget's floor.
// app-test #[test]
pub fn agy_declared_model_context_window_sets_the_budget_until_the_model_changes() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    std::fs::write(lane.root.join("config.toml"), "[factory]\ncommander_mirror_enabled=false\n").unwrap();
    lane.agents[0].metadata.insert("supervisor_cli".into(), "agy".into());
    lane.agents[0].metadata.remove("supervisor_account_dir");
    crate::store::open_agent_store(&lane.root).unwrap().update(&lane.agents[0]).unwrap();
    let logs = cas_pty::agy_state_dir().unwrap().join("brain/native-5f67/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    for (n, model, input) in [(0u64, "gemini-4-neon-xhigh", 368_639u64), (1, "gemini-3-flash", 300_000)] {
        let at = (chrono::Utc::now() + chrono::Duration::seconds(n as i64)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(logs.join("transcript.jsonl")).unwrap();
        writeln!(file, "{}", json!({"step_index":2 * n,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":at,"content":"status?"})).unwrap();
        writeln!(file, "{}", json!({"step_index":2 * n + 1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":at,
            "model":model,"input_tokens":input - 16_768,"cache_read_tokens":16_768,"output_tokens":465,"content":"Done."})).unwrap();
        drop(file);
        lane.scan();
        assert_eq!(lane.handoffs().len(), n as usize, "{model} at {input} input tokens");
    }
    let request = crate::factory_daemon_health::take_supervisor_restart(&lane.root, SESSION, chrono::Utc::now()).unwrap();
    assert_eq!(request.requester, SOURCE);
    lane.scan();
    assert!(!lane.restart_path().exists());
}

// app-test #[test]
pub fn grok_prompt_size_over_the_clear_floor_hands_off_and_clears_once() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    lane.agents[0].metadata.insert("supervisor_cli".into(), "grok".into());
    crate::store::open_agent_store(&lane.root).unwrap().update(&lane.agents[0]).unwrap();
    let account = PathBuf::from(&lane.agents[0].metadata["supervisor_account_dir"]);
    lane.transcript = account.join("sessions/project/native-5f67/updates.jsonl");
    std::fs::create_dir_all(lane.transcript.parent().unwrap()).unwrap();
    std::fs::write(lane.transcript.with_file_name("signals.json"), json!({"contextWindowTokens":256_000}).to_string()).unwrap();
    std::fs::write(&lane.transcript, "").unwrap();
    let append = |lane: &Lane, n: i64, total: u64| {
        let at = chrono::Utc::now().timestamp() + n;
        let meta = json!({"totalTokens":total,"promptId":format!("p{n}"),"turnStartMs":at * 1000});
        let mut file = std::fs::OpenOptions::new().append(true).open(&lane.transcript).unwrap();
        for (update, meta) in [
            (json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"status?"}}), json!({"promptId":format!("p{n}")})),
            (json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done."}}), meta),
            (json!({"sessionUpdate":"turn_completed","prompt_id":format!("p{n}"),"usage":{"inputTokens":total,"outputTokens":5}}), json!({})),
        ] {
            writeln!(file, "{}", json!({"timestamp":at,"method":"session/update","params":{"sessionId":"native-5f67","update":update,"_meta":meta}})).unwrap();
        }
    };
    append(&lane, 1, 184_319);
    lane.scan();
    assert!(lane.handoffs().is_empty());
    append(&lane, 2, 184_320);
    lane.scan();
    assert_eq!(lane.handoffs().len(), 1);
    let request = crate::factory_daemon_health::take_supervisor_restart(&lane.root, SESSION, chrono::Utc::now()).unwrap();
    assert_eq!(request.requester, SOURCE);
    lane.scan();
    assert!(!lane.restart_path().exists());
}

// app-test #[test]
pub fn over_budget_wake_waits_for_idle_and_never_clears_mid_turn() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    let lock = merge_lock(&lane.root);
    lane.turn(1_300_000, true);
    lane.scan();
    assert!(lane.handoffs().is_empty());
    assert!(!lane.restart_path().exists());
    drop(lock);

    lane.turn(0, false);
    lane.scan();
    assert!(lane.handoffs().is_empty());
    assert!(!lane.restart_path().exists());
    let mut file = std::fs::OpenOptions::new().append(true).open(&lane.transcript).unwrap();
    writeln!(file, "{}", json!({"type":"assistant","timestamp":chrono::Utc::now().to_rfc3339(),"message":{"id":"msg-late","role":"assistant",
        "usage":{"input_tokens":20_000,"output_tokens":5},"content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn"}})).unwrap();
    lane.scan();
    assert_eq!(lane.handoffs().len(), 1);
    assert!(lane.restart_path().is_file());
}

/// GH #1665: repeated cache reads measure billing, not live context pressure.
// app-test #[test]
pub fn cached_wake_replay_uses_latest_call_and_reported_window() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    lane.turn(0, false);
    let at = chrono::Utc::now().to_rfc3339();
    let mut file = std::fs::OpenOptions::new().append(true).open(&lane.transcript).unwrap();
    // 78 calls, first 62,490, peak 116,844, cumulative 7,627,334.
    for call in 0..78 {
        let input = match call { 0 => 62_490, 77 => 116_844, _ => 98_000 };
        writeln!(file, "{}", json!({"type":"assistant","timestamp":at,"message":{
            "id":format!("cached-{call}"),"role":"assistant",
            "usage":{"input_tokens":100,"cache_read_input_tokens":input - 200,
                "cache_creation_input_tokens":100,"output_tokens":5},
            "content":[{"type":"text","text":"ok"}],
            "stop_reason":if call == 77 { "end_turn" } else { "tool_use" }
        }})).unwrap();
    }
    let legacy_dir = lane.root.join(SOURCE);
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join(format!("{}.json", lane.agents[0].id)), json!({
        "agent_id":lane.agents[0].id, "harness_session":"native-5f67", "trigger_tokens":7_627_334,
        "budget":1_000_000, "triggered_at":at, "phase":{"phase":"deferred"}
    }).to_string()).unwrap();
    lane.scan();
    assert!(lane.handoffs().is_empty());
    assert!(!lane.restart_path().exists());
    lane.scan();
    let skipped: Vec<_> = lane.queue.peek_all(500).unwrap().into_iter()
        .filter(|row| row.source == "supervisor-auto-clear:latest-call-below-threshold")
        .collect();
    assert!(skipped.is_empty());

    // A prompt at 85% of a harness-reported 200K window triggers even
    // though the absolute cap is 1M. Reuse the daemon scanner, not a helper.
    lane.turn(0, false);
    writeln!(file, "{}", json!({"type":"assistant","timestamp":at,"model_context_window":200_000,
        "message":{"id":"near-window","role":"assistant",
            "usage":{"input_tokens":100,"cache_read_input_tokens":169_800,
                "cache_creation_input_tokens":100,"output_tokens":5},
            "content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}
    })).unwrap();
    lane.scan();
    assert_eq!(lane.handoffs().len(), 1);

}

/// cas-27e3: Claude compacted a 1M-window supervisor at ~967k while Cassy
/// waited for its 1,000,000 cap; Claude transcripts carry no window. With the
/// window from Claude's statusline input, the budget is 80% of it and the
/// handoff starts at 90% of that budget, below Claude's own compaction point
/// (about the window less 33k) at either size. cas-9fc7: a supervisor that
/// stopped at 596K of a 600K budget slept there for 11 hours.
// app-test #[test]
pub fn claude_statusline_window_starts_handoff_near_budget_before_compaction() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (window, below, above) in [(200_000, 143_999, 144_000), (1_000_000, 719_999, 720_000)] {
        let mut lane = Lane::new();
        let input = json!({"session_id":"native-5f67","context_window":{"context_window_size":window}});
        let info = test_hooks().parse_claude_code_input(&input.to_string()).unwrap();
        crate::supervisor_auto_clear::record_harness_window(
            &lane.root, info.session_id.as_deref().unwrap(), info.context_window_size.unwrap(),
        );
        lane.turn(below, true);
        lane.scan();
        assert!(lane.handoffs().is_empty(), "{window}: {below} is under the floor");
        lane.turn(above, true);
        lane.scan();
        assert_eq!(lane.handoffs().len(), 1, "{window}: {above} is at the floor");
        assert!(lane.restart_path().is_file(), "{window}: restart queued");
    }
}

// app-test #[test]
pub fn handoff_receipt_and_injection_keep_only_live_work_and_readable_pending_rows() {
    use cas_store::{SqliteSupervisorQueueStore, SupervisorQueueStore};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    let tasks = crate::store::open_task_store(&lane.root).unwrap();
    for index in 0..150 {
        let mut task = Task::new(format!("cas-stale-{index}"), "old task".into());
        task.assignee = Some(lane.agents[0].id.clone());
        task.notes = "old history ".repeat(1000);
        tasks.add(&task).unwrap();
    }
    let mut parked = Task::new("cas-parked".into(), "delivery".into());
    parked.assignee = Some(lane.agents[0].id.clone());
    parked.status = TaskStatus::AwaitingMerge;
    tasks.add(&parked).unwrap();
    let pending = SqliteSupervisorQueueStore::open(&lane.root).unwrap();
    pending.init().unwrap();
    // cas-c7ed: 120 day-old idle/lifecycle notices queued before the live asks.
    for index in 0..120 {
        let kind = if index % 2 == 0 { "task_lifecycle" } else { "worker_idle" };
        pending.notify(&lane.agents[0].id, kind, &json!({"actor":"stale-otter-1", "task_id":"cas-parked"}).to_string(),
            cas_store::NotificationPriority::Normal).unwrap();
    }
    let day_ago = (chrono::Utc::now() - chrono::Duration::minutes(1505)).to_rfc3339();
    rusqlite::Connection::open(lane.root.join("cas.db")).unwrap()
        .execute("UPDATE supervisor_queue SET created_at=?1 WHERE event_type IN ('task_lifecycle','worker_idle')", [&day_ago]).unwrap();
    for _ in 0..89 {
        pending.notify(&lane.agents[0].id, "task_blocked", &json!({
            "actor":"nimble-badger-37", "task_id":"cas-parked",
            "message":"unneeded payload ".repeat(100)
        }).to_string(), cas_store::NotificationPriority::Normal).unwrap();
    }
    lane.turn(1_300_000, true);
    lane.scan();
    let receipt_path = std::fs::read_dir(lane.root.join("supervisor-handoffs")).unwrap()
        .next().unwrap().unwrap().path();
    let bytes = std::fs::read(receipt_path).unwrap();
    let snapshot: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["tasks"].as_array().unwrap().len(), 2);
    assert!(bytes.len() < 30_000, "receipt bytes: {}", bytes.len());
    let content = lane.current_handoff().content;
    assert!(content.len() < 8_000, "injection bytes: {}", content.len());
    assert!(!content.contains("cas-stale-"));
    let row = content.lines().find(|line| line.contains("nimble-badger-37")).unwrap();
    for data in ["task_blocked", "cas-parked"] { assert!(row.contains(data)); }
    assert!(!row.contains('{'));
    assert!(snapshot["pending"][0]["age_minutes"].as_u64().is_some());
    assert!(content.contains(APPROVAL));
    let fresh = snapshot["pending"].as_array().unwrap().iter().filter(|row| row["kind"] == "task_blocked").count();
    assert_eq!(fresh, 89, "receipt keeps every live ask ahead of stale notices");
    assert!(!content.lines().any(|line| line.contains("stale-otter-1")), "stale notices are not listed one per line: {content}");
    let counted = content.lines().filter(|line| line.contains("120") && line.contains("worker_idle")).count();
    assert_eq!(counted, 1, "one count line for the stale notices: {content}");
}
