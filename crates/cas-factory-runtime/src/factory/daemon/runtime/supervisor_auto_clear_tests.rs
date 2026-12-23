//! cas-5f67: the automatic supervisor handoff and clear, through the daemon's
//! real turn scanner.
use std::io::Write;
use std::path::{Path, PathBuf};

use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore};
use cas_types::{Agent, AgentRole, Task, TaskStatus};
use serde_json::json;

use super::commander_mirror::{MirrorScanState, scan_supervisor_replies};
use crate::supervisor_auto_clear::{MAX_OPERATOR_ASK_DEFERRAL_SECS, SOURCE};
use crate::supervisor_continuity::MAX_HANDOFF_RECEIPT_BYTES;

pub const SESSION: &str = "factory-5f67";
pub const NATIVE: &str = "019f84af-3121-7950-ba14-b01db2daa152";
pub const APPROVAL: &str = "[2026-11-07 18:17] ✅ DECISION OPERATOR APPROVED: cut v9.99.1 unattended once green";

pub struct Lane {
    pub _temp: tempfile::TempDir,
    pub root: PathBuf,
    pub project: PathBuf,
    pub transcript: PathBuf,
    pub queue: SqlitePromptQueueStore,
    pub agents: Vec<Agent>,
    pub state: MirrorScanState,
    pub turn: u32,
}

impl Lane {
    /// A Codex supervisor: Claude clears only on a hard limit.
    pub fn new() -> Self {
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
        supervisor.cc_session_id = Some(NATIVE.into());
        supervisor.factory_session = Some(SESSION.into());
        supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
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
        let transcript = account.join("sessions").join(format!("rollout-{NATIVE}.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, format!("{}\n", json!({"type":"session_meta","payload":{"id":NATIVE,"cwd":project}}))).unwrap();
        Self { _temp: temp, root, project, transcript, queue, agents: vec![supervisor], state: MirrorScanState::default(), turn: 0 }
    }

    pub fn append(&self, rows: &[serde_json::Value]) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.transcript).unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    }

    /// Append one supervisor turn; `end=false` leaves it running.
    pub fn turn(&mut self, input_tokens: u64, end: bool) {
        self.turn += 1;
        self.append(&[json!({"timestamp":self.at(),"type":"event_msg","payload":{"type":"task_started","turn_id":format!("turn-{}", self.turn)}})]);
        if end {
            self.end_turn(input_tokens, None);
        }
    }

    pub fn at(&self) -> String {
        (chrono::Utc::now() + chrono::Duration::seconds(i64::from(self.turn))).to_rfc3339()
    }

    /// End the running turn; the total grows as billing does, far past the latest call.
    pub fn end_turn(&self, input_tokens: u64, window: Option<u64>) {
        let at = self.at();
        self.append(&[
            json!({"timestamp":at,"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":input_tokens},
                "total_token_usage":{"input_tokens":input_tokens * 65 * u64::from(self.turn),"output_tokens":5 * self.turn},"model_context_window":window}}}),
            json!({"timestamp":at,"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done."}]}}),
            json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_complete","turn_id":format!("turn-{}", self.turn)}}),
        ]);
    }

    pub fn scan(&mut self) {
        scan_supervisor_replies(&self.root, &self.project, SESSION, &self.queue, &self.agents, &mut self.state);
    }

    pub fn restart_path(&self) -> PathBuf {
        crate::factory_daemon_health::supervisor_restart_path(&self.root, SESSION)
    }

    pub fn handoffs(&self) -> Vec<cas_types::Entry> {
        crate::store::open_store(&self.root)
            .unwrap()
            .list()
            .unwrap()
            .into_iter()
            .filter(cas_core::memory::handoff::is_handoff)
            .collect()
    }

    pub fn current_handoff(&self) -> cas_types::Entry {
        let handoffs = self.handoffs();
        cas_core::memory::handoff::current_handoff(&handoffs, "supervisor", Some(&cas_core::memory::handoff::HandoffLineage::for_agent(&self.agents[0]))).unwrap().clone()
    }

}

/// GH #1665: repeated cache reads measure billing, not live context pressure.
/// State saved from a cumulative total never clears a 116,844-token session.
#[test]
pub fn legacy_cumulative_trigger_does_not_clear_a_small_context() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut lane = Lane::new();
    let legacy_dir = lane.root.join(SOURCE);
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join(format!("{}.json", lane.agents[0].id)), json!({
        "agent_id":lane.agents[0].id, "harness_session":NATIVE, "trigger_tokens":7_627_334,
        "budget":1_000_000, "triggered_at":lane.at(), "phase":{"phase":"deferred"}
    }).to_string()).unwrap();
    lane.turn(116_844, true);
    lane.scan();
    assert!(lane.handoffs().is_empty());
    assert!(!lane.restart_path().exists());
}
