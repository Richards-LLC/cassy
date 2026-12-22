//! Worker liveness observation rows and their rendering.

use super::*;

/// `stall_secs` is the worker's own window: callers scale the base setting with
/// [`cas_factory::agent_stall_threshold_secs`] first.
pub fn worker_liveness_for_agent(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    now: chrono::DateTime<chrono::Utc>,
    stall_secs: i64,
) -> super::super::worker_liveness::Observation {
    let cli = worker_cli_from_agent(agent);
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => path,
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => candidate,
    };
    let session = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
    let path = worker_status_path_from_resolution(
        worker_status_cached_transcript_resolution_for_account(
            clone_path.to_str(),
            session,
            cli,
            agent.metadata.get("worker_account_dir").map(String::as_str),
        )
        .resolution,
        cli,
    );
    let mut process = super::super::worker_liveness::process_evidence(agent);
    let owned_child_advanced = super::super::worker_liveness::child_progress(agent, now)
        .is_some_and(|at| (now - at).num_seconds() < stall_secs.max(0));
    if owned_child_advanced {
        process.cpu_busy = Some(true);
        process.detail.push_str("; owned child CPU/output advanced within the stall window");
    }
    if cli == cas_mux::SupervisorCli::OpenCode {
        if let Some(mapped) = super::super::opencode_liveness::observe(
            cas_root,
            session,
            now.timestamp_millis().max(0) as u64,
            process.alive == Some(true),
        ) {
            use super::super::worker_liveness::{Liveness, Observation};
            use cas_mux::{OpenCodeLiveness, OpenCodeLivenessVerdict};
            let state = if process.alive == Some(false) {
                Liveness::Dead
            } else {
                match mapped.verdict {
                    OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Busy) => Liveness::Executing,
                    OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle) => {
                        Liveness::WaitingForInput
                    }
                    _ => Liveness::Stalled,
                }
            };
            return Observation {
                state,
                evidence: format!("mapped OpenCode {:?}; {}", mapped.verdict, process.detail),
            };
        }
    }
    let mut observation = super::super::worker_liveness::observe(cli, path.as_deref(), process, now, stall_secs);
    if owned_child_advanced && observation.state == super::super::worker_liveness::Liveness::WaitingForInput {
        observation.state = super::super::worker_liveness::Liveness::Executing;
    }
    // A recycled harness can perform authenticated work before its new
    // transcript resolves or the first CPU delta is available. Use its own
    // local activity, never heartbeat or another worker's progress, in that
    // observation gap. Concrete turn/terminal and process-death evidence wins.
    if observation.state == super::super::worker_liveness::Liveness::Stalled
        && path.as_deref().is_none_or(|path| !path.exists())
    {
        let recent_age = |at: chrono::DateTime<chrono::Utc>| {
            let age = (now - at).num_seconds();
            (0..=stall_secs).contains(&age).then_some(age)
        };
        let activity = crate::store::open_event_store(cas_root).ok()
            .and_then(|events| events.latest_worker_activity(&agent.id, &agent.name).ok().flatten())
            .and_then(|event| recent_age(event.created_at))
            .map(|age| ("worker activity", age))
            .or_else(|| {
                let targets: std::collections::BTreeSet<String> = crate::store::open_agent_store(cas_root).ok()
                    .and_then(|agents| agents.list(None).ok()).unwrap_or_default().into_iter()
                    .filter(|other| other.visible_to_factory_session(agent.factory_session.as_deref())
                        && matches!(other.role, cas_types::AgentRole::Supervisor | cas_types::AgentRole::Director))
                    .flat_map(|other| [other.name, other.id])
                    .chain(["supervisor".to_string(), "director".to_string()]).collect();
                let targets: Vec<_> = targets.iter().map(String::as_str).collect();
                crate::store::open_prompt_queue_store(cas_root).ok()
                    .and_then(|queue| queue.latest_created_at_for_targets_from_sources(
                        &[&agent.name, &agent.id], &targets, agent.factory_session.as_deref(),
                    ).ok())
                    .and_then(|timestamps| timestamps.into_values().max())
                    .and_then(recent_age)
                    .map(|age| ("outbound message", age))
            });
        if let Some((source, age)) = activity {
            observation.state = super::super::worker_liveness::Liveness::Executing;
            observation.evidence = format!("recent {source} {age}s ago; {}", observation.evidence);
        }
    }
    // A provider error ended the turn, so its CI result does not explain the
    // silence. Any other quiet worker waiting for its own push is healthy.
    // Its turn may still be open, and `WaitingForInput` lets the wake gate type
    // into the pane, so report it as busy.
    if observation.state == super::super::worker_liveness::Liveness::Stalled
        && !observation.evidence.contains("fatal provider error")
        && let Some(wait) = own_tip_wait(cas_root, agent, &clone_path)
    {
        observation.state = super::super::worker_liveness::Liveness::Executing;
        observation.evidence = format!("{wait}; {}", observation.evidence);
    }
    observation
}

/// The registered CI or merge reminder that will wake `agent` about the tip it
/// pushed, as one status line. A push is proven by a remote-tracking ref at the
/// clone's HEAD, so a reminder for another commit never excuses silence.
pub(super) fn own_tip_wait(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    clone: &std::path::Path,
) -> Option<String> {
    let reminders = crate::store::open_reminder_store(cas_root).ok()?.list_all_pending().ok()?;
    let mut waits = reminders
        .into_iter()
        .filter(|reminder| reminder.target_id == agent.id || reminder.target_id == agent.name)
        .filter_map(|reminder| {
            let (key, event) = match reminder.trigger_event.as_deref()? {
                "ci_completed" => ("sha", "CI"),
                "branch_contained_in" => ("commit", "merge"),
                _ => return None,
            };
            let sha = reminder.trigger_filter.as_ref()?.get(key)?.as_str()?.to_string();
            Some((reminder.id, event, sha))
        })
        .peekable();
    waits.peek()?;
    let pushed = run_git(
        clone,
        &["for-each-ref", "--points-at", "HEAD", "--format=%(objectname)", "refs/remotes"],
    )
    .ok()?;
    let tip = pushed.lines().next()?;
    waits
        .find(|(_, _, sha)| sha.eq_ignore_ascii_case(tip))
        .map(|(id, event, sha)| {
            format!("waiting on reminder #{id} for {event} on its pushed tip {}; do not interrupt", &sha[..12])
        })
}

/// cas-9bf6: the execution evidence `worker_status` reports for `worker`,
/// reused by the director's stall classifier so the two surfaces agree.
/// `executing` is the shared worker_status verdict: turn/process evidence,
/// or recent local work while the transcript is unresolved. `worktree_activity_age` is the
/// freshest scoped dirty-file or HEAD commit age, using the same probe as
/// is-wedged. Only this registered worker's checkout is read.
/// `None` when the worker is unknown.
pub fn worker_stall_evidence(
    cas_root: &std::path::Path,
    worker: &str,
    now: chrono::DateTime<chrono::Utc>,
    stall_secs: i64,
) -> Option<WorkerStallEvidence> {
    let store = crate::store::open_agent_store(cas_root).ok()?;
    let agents = store.list(None).ok()?;
    let agent = agents
        .iter()
        .filter(|agent| agent.name == worker)
        .max_by_key(|agent| agent.registered_at)?;
    let observation = worker_liveness_for_agent(cas_root, agent, now, stall_secs);
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => Some(path),
        WorkerClonePathResolve::NotOnDisk { .. } => None,
    };
    let worktree_activity_age = clone_path.as_deref()
        .and_then(worktree_recent_edit_age);
    Some(WorkerStallEvidence {
        executing: observation.state == super::super::worker_liveness::Liveness::Executing,
        detail: observation.detail(),
        worktree_activity_age,
    })
}

/// See [`worker_stall_evidence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStallEvidence {
    pub executing: bool,
    pub detail: String,
    pub worktree_activity_age: Option<std::time::Duration>,
}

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

pub fn render_worker_liveness_summary(
    rows: &[(String, super::super::worker_liveness::Observation)],
) -> String {
    rows.iter()
        .map(|(name, observation)| observation.summary(name))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn worker_status_cached_transcript_resolution_for_account(
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
) -> WorkerStatusTranscriptResolution {
    // cas-9e81: same multi-root search as `resolve_worker_transcript_path`, so
    // `worker_status` and the daemon's wake gate cannot disagree about whether
    // a worker has a readable transcript.
    let roots = transcript_roots_for_worker(cli, account_dir);
    WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in_roots(
            &roots, clone_path, session_id, cli,
        ),
        base_dir_resolved: !roots.is_empty(),
    }
}

pub(super) fn worker_status_path_from_resolution(
    resolution: TranscriptResolution,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    match cli {
        // Codex worker_status accepts only a resolved real rollout.
        // Synthesized paths are not evidence (cas-de95), and any residual
        // Ambiguous result remains unresolved rather than inventing an age.
        cas_mux::SupervisorCli::Codex => worker_status_codex_path_from_resolution(resolution),
        // Keep Grok aligned with is-wedged's historical ambiguity selection.
        cas_mux::SupervisorCli::Grok => transcript_path_from_resolution(resolution),
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Agy => {
            transcript_path_from_resolution(resolution)
        }
        // cas-7296 owns OpenCode transcript evidence.
        cas_mux::SupervisorCli::OpenCode => None,
    }
}

#[cfg(test)]
pub(super) fn worker_status_codex_transcript_path_in(
    sessions_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    worker_status_codex_path_from_resolution(worker_status_cached_transcript_resolution_in(
        sessions_dir,
        clone_path,
        session_id,
        cas_mux::SupervisorCli::Codex,
    ))
}

/// Bounded-TTL transcript resolution shared by worker_status and
/// worker_activity for scan-based harnesses. Cache the rich resolution rather
/// than only its concrete path so hard-dead status can surface Synthesized and
/// Ambiguous salvage information without repeating the directory walk.
#[cfg(test)]
pub(super) fn worker_status_cached_transcript_resolution_in(
    base_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    let roots: Vec<std::path::PathBuf> = base_dir
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .collect();
    worker_status_cached_transcript_resolution_in_roots(&roots, clone_path, session_id, cli)
}

/// Multi-root form of [`worker_status_cached_transcript_resolution_in`]
/// (cas-9e81). The cache key covers the whole root set, so a single-root and a
/// multi-root lookup for the same session can never alias.
pub(super) fn worker_status_cached_transcript_resolution_in_roots(
    roots: &[std::path::PathBuf],
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> TranscriptResolution {
    let key = WorkerTranscriptCacheKey {
        cli: cli.backend().name(),
        base_dirs: roots.to_vec(),
        clone_path: clone_path.map(str::to_owned),
        session_id: session_id.to_owned(),
    };
    if let Ok(cache) = worker_transcript_cache().lock()
        && let Some(entry) = cache.get(&key)
        && entry.resolved_at.elapsed() < WORKER_TRANSCRIPT_CACHE_TTL
    {
        return entry.resolution.clone();
    }

    let resolution = resolve_transcript_in_roots(roots, clone_path, session_id, cli);
    if let Ok(mut cache) = worker_transcript_cache().lock() {
        cache.retain(|_, entry| entry.resolved_at.elapsed() < WORKER_TRANSCRIPT_CACHE_TTL);
        if cache.len() >= MAX_WORKER_TRANSCRIPT_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(
            key,
            WorkerTranscriptCacheEntry {
                resolved_at: std::time::Instant::now(),
                resolution: resolution.clone(),
            },
        );
    }
    resolution
}

/// Injectable half of [`resolve_worker_transcript_path`] for deterministic
/// path-resolution and latency tests.
#[cfg(test)]
pub(super) fn resolve_worker_transcript_path_in(
    base_dir: Option<&std::path::Path>,
    clone_path: Option<&str>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
) -> Option<std::path::PathBuf> {
    transcript_path_from_resolution(resolve_transcript(base_dir, clone_path, session_id, cli))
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
