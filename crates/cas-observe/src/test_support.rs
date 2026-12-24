//! Fixtures shared by this crate's tests and its callers' tests.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};

use crate::store::{AgentStore, open_agent_store, open_prompt_queue_store, open_supervisor_queue_store};

use super::orphan_recovery::{OrphanRecoverySummary, emit_worker_died_signals};

/// Build `sessions/YYYY/MM/DD/rollout-...jsonl` with a `session_meta`
/// first line carrying `cwd` — matches Codex CLI's on-disk layout.
pub fn fake_codex_sessions_dir(
    rollouts: &[(
        &str, /* relative path under sessions */
        &str, /* cwd */
    )],
) -> (tempfile::TempDir, std::path::PathBuf) {
    let rollouts = rollouts
        .iter()
        .map(|(rel, cwd)| (*rel, *cwd, "codex-tui", "cli"))
        .collect::<Vec<_>>();
    fake_codex_sessions_dir_with_metadata(&rollouts)
}

pub fn fake_codex_sessions_dir_with_metadata(
    rollouts: &[(
        &str, /* relative path under sessions */
        &str, /* cwd */
        &str, /* originator */
        &str, /* source */
    )],
) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sessions = tmp.path().join("sessions");
    for (rel, cwd, originator, source) in rollouts {
        let path = sessions.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let meta = serde_json::json!({
            "timestamp": "2026-07-21T12:00:00.000Z",
            "type": "session_meta",
            "payload": {
                "session_id": "019f84af-3121-7950-ba14-b01db2dad6c7",
                "cwd": cwd,
                "originator": originator,
                "source": source
            }
        });
        std::fs::write(&path, format!("{meta}\n")).unwrap();
    }
    (tmp, sessions)
}

pub fn write_lines(path: &Path, lines: &[&str]) {
    let mut file = std::fs::File::create(path).unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

pub fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .unwrap()
        .with_timezone(&Utc)
}

pub struct Fixture {
    pub _dir: tempfile::TempDir,
    pub cas_root: std::path::PathBuf,
    pub agent_store: Arc<dyn AgentStore>,
    pub supervisor_id: String,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let cas_root = dir.path().to_path_buf();
        let agent_store = open_agent_store(&cas_root).expect("agent store");

        let supervisor_id = Agent::generate_fallback_id();
        let mut supervisor = Agent::new(supervisor_id.clone(), "sup".to_string());
        supervisor.role = AgentRole::Supervisor;
        agent_store.register(&supervisor).expect("register sup");

        Self {
            _dir: dir,
            cas_root,
            agent_store,
            supervisor_id,
        }
    }

    pub fn dead_worker(&self, name: &str, dead_for_secs: i64) -> Agent {
        let mut agent = Agent::new(Agent::generate_fallback_id(), name.to_string());
        agent.role = AgentRole::Worker;
        agent.last_heartbeat = Utc::now() - chrono::Duration::seconds(dead_for_secs);
        self.agent_store.register(&agent).expect("register worker");
        agent
    }

    pub fn emit(&self, agent: &Agent) {
        self.emit_summary(
            agent,
            OrphanRecoverySummary {
                held_task_ids: vec!["cas-held1".to_string()],
                recovered_task_ids: vec!["cas-held1".to_string()],
                ..Default::default()
            },
        );
    }

    pub fn emit_summary(&self, agent: &Agent, summary: OrphanRecoverySummary) {
        emit_worker_died_signals(
            &self.cas_root,
            self.agent_store.as_ref(),
            agent,
            &summary,
            "daemon maintenance: heartbeat stale",
        );
    }

    pub fn prompt_relays(&self) -> Vec<cas_store::QueuedPrompt> {
        open_prompt_queue_store(&self.cas_root)
            .expect("prompt queue")
            .peek_all(200)
            .expect("peek")
            .into_iter()
            .filter(|row| row.prompt.starts_with("<worker-died "))
            .collect()
    }

    pub fn durable_notices(&self) -> usize {
        open_supervisor_queue_store(&self.cas_root)
            .expect("queue")
            .peek(&self.supervisor_id, 500)
            .expect("peek")
            .into_iter()
            .filter(|n| n.event_type == "worker_died")
            .count()
    }
}
