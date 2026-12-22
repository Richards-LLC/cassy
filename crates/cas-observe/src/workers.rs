//! Finding a worker's registry row, process and transcript by name.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use cas_factory_ops::worker_cli::worker_cli_from_agent;
use cas_runtime::process_liveness::PPID_STARTTIME_KEY;
use cas_runtime::server_signals::PID_STARTTIME_KEY;

use crate::transcripts::resolve_worker_transcript_path_for_account;

/// GH #160: pane names survive harness restarts. Prefer an Active identity
/// over Stale, then the newest registration within that status. Wake input
/// jobs and CLI evidence resolution must select the same transcript owner.
pub fn preferred_worker_registration<'a>(
    agents: &'a [cas_types::Agent],
    worker_name: &str,
) -> Option<&'a cas_types::Agent> {
    use cas_types::AgentStatus;
    let rank = |status| if status == AgentStatus::Active { 0 } else { 1 };
    agents
        .iter()
        .filter(|agent| {
            agent.name == worker_name
                && matches!(agent.status, AgentStatus::Active | AgentStatus::Stale)
        })
        .min_by(|a, b| {
            rank(a.status)
                .cmp(&rank(b.status))
                .then_with(|| b.registered_at.cmp(&a.registered_at))
        })
}

/// Resolve `(pid, clone_path, session_id, transcript_path)` for a worker by
/// name. Reads the active agent row from AgentStore. Returns an error if the
/// worker is unknown or has no registered PID — the verbs treat that as a
/// hard stop rather than making up evidence.
pub fn resolve_worker(cas_root: &Path, worker_name: &str) -> Result<ResolvedWorker> {
    use cas_store::{AgentStore, SqliteAgentStore};
    use cas_types::AgentStatus;
    let store = SqliteAgentStore::open(cas_root).with_context(|| "open agent store")?;
    let matches: Vec<_> = [AgentStatus::Active, AgentStatus::Stale]
        .iter()
        .flat_map(|s| store.list(Some(*s)).unwrap_or_default())
        .filter(|a| a.name == worker_name)
        .collect();
    let agent = preferred_worker_registration(&matches, worker_name)
        .cloned()
        .ok_or_else(|| anyhow!("no worker named `{worker_name}` in agent store"))?;
    let pid = agent.pid;
    let clone_path = agent.metadata.get("clone_path").cloned();
    // factory-mode agents: id IS the CC session UUID (see cas-900b caller
    // comment). cc_session_id is populated in some non-factory registration
    // flows; prefer it when available.
    let session_id = agent
        .cc_session_id
        .clone()
        .unwrap_or_else(|| agent.id.clone());
    // cas-058f / cas-c655 / cas-fa69: use the exact same harness-aware path
    // resolver as worker_status so the human and director stall surfaces
    // cannot disagree about which transcript is evidence.
    let cli = worker_cli_from_agent(&agent);
    let account_dir = agent.metadata.get("worker_account_dir").cloned();
    let transcript_path = resolve_worker_transcript_path_for_account(
        clone_path.as_deref(),
        &session_id,
        cli,
        agent.metadata.get("worker_account_dir").map(String::as_str),
    );
    Ok(ResolvedWorker {
        agent_id: agent.id.clone(),
        name: worker_name.to_string(),
        pid,
        registered_at: agent.registered_at,
        // cas-4513 adversarial P0: thread the pid_starttime fingerprint
        // from the agent row so `execute_kill` can guard against a PID
        // that was recycled after the agent record was written. Falls
        // back to the stringly-typed metadata key for legacy rows
        // predating cas-b157's typed promotion.
        pid_starttime: agent.pid_starttime.or_else(|| {
            agent
                .metadata
                .get(PID_STARTTIME_KEY)
                .and_then(|s| s.parse::<u64>().ok())
        }),
        ppid: agent.ppid,
        ppid_starttime: agent
            .metadata
            .get(PPID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok()),
        clone_path,
        session_id,
        cli,
        transcript_path,
        account_dir,
        factory_session: agent.factory_session.clone(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorker {
    pub agent_id: String,
    pub name: String,
    pub pid: Option<u32>,
    pub registered_at: chrono::DateTime<chrono::Utc>,
    /// `/proc/<pid>/stat` starttime fingerprint, when the registration
    /// path captured one. Used by `execute_kill` to refuse SIGKILL on a
    /// PID whose fingerprint no longer matches (= PID was recycled).
    pub pid_starttime: Option<u64>,
    /// Harness PID and its own start-time fingerprint. Eager MCP
    /// registration records the `cas serve` helper as `pid` and the
    /// harness here (cas-9aa3).
    pub ppid: Option<u32>,
    pub ppid_starttime: Option<u64>,
    pub clone_path: Option<String>,
    pub session_id: String,
    /// The harness this worker runs (cas-058f) — determines transcript
    /// layout and freshness/crash-signature semantics in `classify_worker`.
    pub cli: cas_mux::SupervisorCli,
    pub transcript_path: Option<PathBuf>,
    pub account_dir: Option<String>,
    /// Native Claude Agent Teams session containing the lead inbox. Kept
    /// alongside the worker identity so `is-wedged` can inspect pending
    /// permission state without guessing from the current process env.
    pub factory_session: Option<String>,
}
