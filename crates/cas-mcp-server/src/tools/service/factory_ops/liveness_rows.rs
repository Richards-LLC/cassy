//! Worker liveness observation rows and their rendering.

use super::*;
pub use cas_observe::worker_liveness::{
    WorkerStallEvidence, own_tip_wait, render_worker_liveness_summary, worker_liveness_for_agent, worker_stall_evidence,
};

pub fn worker_liveness_rows(
    cas_root: &std::path::Path,
    store: &dyn cas_store::AgentStore,
    session: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(String, super::super::worker_liveness::Observation)>, String> {
    let agents = store
        .list(None)
        .map_err(|e| format!("Cannot read worker roster: {e}"))?
        .into_iter()
        .filter(|a| a.role == cas_types::AgentRole::Worker && a.visible_to_factory_session(session))
        .collect();
    let (agents, _) = dedupe_authoritative_agents(agents);
    let stall_secs = crate::config::Config::load(cas_root)
        .unwrap_or_default()
        .factory()
        .stall_threshold_secs as i64;
    Ok(worker_liveness_rows_for_agents(cas_root, &agents, now, stall_secs))
}

pub(super) fn worker_liveness_rows_for_agents(
    cas_root: &std::path::Path,
    agents: &[cas_types::Agent],
    now: chrono::DateTime<chrono::Utc>,
    stall_secs: i64,
) -> Vec<(String, super::super::worker_liveness::Observation)> {
    let mut rows: Vec<_> = agents
        .iter()
        .map(|agent| {
            (
                agent.name.clone(),
                worker_liveness_for_agent(
                    cas_root,
                    agent,
                    now,
                    cas_factory::agent_stall_threshold_secs(agent, stall_secs),
                ),
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

pub(super) fn worker_status_scope_workers(
    store: &dyn cas_store::AgentStore,
    session: Option<&str>,
    visible: impl Fn(&cas_types::Agent) -> bool,
) -> Result<(Vec<cas_types::Agent>, usize), String> {
    let workers: Vec<cas_types::Agent> = store
        .list(None)
        .map_err(|e| format!("Cannot read worker roster for session scope: {e}"))?
        .into_iter()
        .filter(|agent| agent.role == cas_types::AgentRole::Worker)
        .filter(visible)
        .collect();
    // Partition before deduping so the count follows worker_liveness_rows:
    // same-name registrations in different sessions must not let a fresher
    // foreign row hide the caller's older but still rendered row.
    let scoped = workers
        .iter()
        .filter(|agent| agent.visible_to_factory_session(session))
        .cloned()
        .collect();
    let outside_scope = workers
        .into_iter()
        .filter(|agent| !agent.visible_to_factory_session(session))
        .collect();
    let (scoped, _) = dedupe_authoritative_agents(scoped);
    let (outside_scope, _) = dedupe_authoritative_agents(outside_scope);
    Ok((scoped, outside_scope.len()))
}

pub(super) fn render_worker_status_scope(
    session: Option<&str>,
    scoped_worker_count: usize,
    outside_scope_worker_count: usize,
) -> String {
    match session {
        Some(session) => format!(
            "Factory session: {session} | registered worker rows in scope: {scoped_worker_count}; registered rows outside this session on clone: {outside_scope_worker_count}"
        ),
        None => format!(
            "Factory session: none (unscoped) | registered worker rows visible: {scoped_worker_count}"
        ),
    }
}

pub(super) fn render_worker_liveness_summary_scoped(
    rows: &[(String, super::super::worker_liveness::Observation)],
    agents: &[cas_types::Agent],
    session: Option<&str>,
    scoped_worker_count: usize,
    outside_scope_worker_count: usize,
) -> String {
    let scope =
        render_worker_status_scope(session, scoped_worker_count, outside_scope_worker_count);
    let workers = rows
        .iter()
        .map(|(name, observation)| {
            let rehome = agents
                .iter()
                .find(|agent| &agent.name == name)
                .map(factory_rehome_label)
                .unwrap_or_default();
            format!("{}{rehome}", observation.summary(name))
        })
        .collect::<Vec<_>>()
        .join("\n");
    if workers.is_empty() {
        match session {
            Some(_) => format!("{scope}\nNo registered workers in this factory session."),
            None => format!("{scope}\nNo registered workers; no factory session context."),
        }
    } else {
        format!("{scope}\n{workers}")
    }
}

/// Render the transcript block for `worker_status` output. Always surfaces
/// the raw `session_id` so a supervisor who doesn't trust our resolution
/// can grep the projects tree themselves (cas-900b AC).
///
/// `clone_path == None` is handled by the same resolver with a clearly
/// labelled fallback — no duplicated glob+match dispatch (maintainability
/// cas-900b P2). `cli` picks the harness-appropriate base dir (cas-058f).
pub(super) fn format_transcript_block(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> String {
    let roots = default_transcript_roots(cli);
    let resolution = resolve_transcript_in_roots(&roots, clone_path, session_id, cli);
    render_transcript_block(&resolution, session_id, !roots.is_empty())
}

/// Pure string-rendering half of `format_transcript_block`, split out so
/// tests can drive it against a `TranscriptResolution` built via the
/// injectable resolver without touching `dirs::home_dir()`.
pub(super) fn render_transcript_block(
    resolution: &TranscriptResolution,
    session_id: &str,
    home_resolved: bool,
) -> String {
    match resolution {
        TranscriptResolution::Resolved(path) => format!(
            "\n    Transcript: {}\n    Session: {session_id}",
            path.display()
        ),
        TranscriptResolution::Synthesized(path) => {
            // Distinguish home-dir-unresolvable from "glob returned 0
            // matches" so a supervisor triaging the output knows which
            // failure mode to chase (adversarial cas-900b P3).
            if home_resolved {
                format!("\n    Likely transcript: {path}\n    Session: {session_id}")
            } else {
                format!(
                    "\n    Likely transcript: {path}\n    (home dir unresolvable — glob skipped)\n    Session: {session_id}"
                )
            }
        }
        TranscriptResolution::Ambiguous {
            matches,
            synthesized,
            truncated,
        } => {
            let mut s = format!("\n    Transcript candidates (session {session_id}):");
            for m in matches {
                s.push_str(&format!("\n      - {}", m.display()));
            }
            if *truncated {
                s.push_str(&format!(
                    "\n      … (truncated at {MAX_TRANSCRIPT_CANDIDATES}; grep ~/.claude/projects for session)"
                ));
            }
            s.push_str(&format!("\n    Likely synthesized: {synthesized}"));
            s
        }
    }
}
