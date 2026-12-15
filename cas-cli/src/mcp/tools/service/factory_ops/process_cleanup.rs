//! Process, trace, candidate-binary and orphan cleanup used by GC and shutdown.

use super::*;

#[cfg(target_os = "linux")]
pub(super) fn serve_rss_bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(target_os = "macos")]
pub(super) fn serve_rss_bytes(pid: u32) -> Option<u64> {
    let output = crate::bounded_process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "rss="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn serve_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

pub(super) fn process_command_line(pid: u32) -> String {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return "<command unavailable>".to_string();
    };
    let command = bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part))
        .collect::<Vec<_>>()
        .join(" ");
    if command.is_empty() {
        "<command unavailable>".to_string()
    } else {
        command
    }
}

pub(super) fn trace_retention_eligible(task: &cas_types::Task, now: chrono::DateTime<chrono::Utc>) -> bool {
    task.status == cas_types::TaskStatus::Closed
        && task
            .closed_at
            .is_some_and(|closed| closed <= now - chrono::Duration::hours(24))
}

pub(super) fn factory_trace_cleanup(
    root: &std::path::Path,
    tasks: &[cas_types::Task],
    authorized: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> std::io::Result<(usize, u64)> {
    let eligible: std::collections::BTreeSet<String> = tasks
        .iter()
        .filter(|task| trace_retention_eligible(task, now))
        .map(|task| task.id.clone())
        .collect();
    let paths = eligible.into_iter().map(|id: String| root.join(id));
    let mut removed = (0, 0);
    if authorized {
        for path in paths {
            if !path.is_dir() { continue; }
            for entry in walkdir::WalkDir::new(path).follow_links(false) {
                let entry = entry?;
                if entry.file_type().is_file()
                    && (entry.file_name() == "trace.zip"
                        || entry.path().extension().is_some_and(|ext| ext == "webm"))
                {
                    let bytes = entry.metadata()?.len();
                    std::fs::remove_file(entry.path())?;
                    removed.0 += 1;
                    removed.1 += bytes;
                }
            }
        }
    }
    Ok(removed)
}

/// Candidate executables are regenerable; their ledger and identity records
/// retain the proof. This sweep is separate from whole-directory retention.
pub(super) fn factory_candidate_binary_cleanup(
    root: &std::path::Path,
    tasks: &[cas_types::Task],
    authorized: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> std::io::Result<(usize, u64)> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut removed = (0, 0);
    if !authorized {
        return Ok(removed);
    }
    let eligible: std::collections::BTreeSet<String> = tasks.iter().filter(|task| {
        task.status == cas_types::TaskStatus::Closed
            && task.closed_at.is_some_and(|closed| closed <= now - chrono::Duration::hours(48))
    }).map(|task| task.id.clone()).collect();
    let paths = eligible.into_iter().map(|id: String| root.join(id));
    let hash_pattern = regex::Regex::new(r"(?i)\b[0-9a-f]{64}\b").unwrap();
    let version_pattern = regex::Regex::new(r"\bcas [0-9]+\.[0-9]+\.[0-9]+\b").unwrap();
    for path in paths {
        if !path.is_dir() { continue; }
        let mut hashes = std::collections::BTreeSet::new();
        let mut binaries = Vec::new();
        for entry in walkdir::WalkDir::new(path).follow_links(false) {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.file_name() == "LEDGER.md" {
                let ledger = std::fs::read_to_string(entry.path())?;
                if version_pattern.is_match(&ledger) {
                    hashes.extend(hash_pattern.find_iter(&ledger).map(|hash| hash.as_str().to_ascii_lowercase()));
                }
            } else if entry.file_name() == "cas" {
                binaries.push(entry.into_path());
            }
        }
        if hashes.is_empty() {
            continue;
        }
        for binary in binaries {
            let mut file = std::fs::File::open(&binary)?;
            let mut hash = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            let mut bytes = 0;
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 { break; }
                hash.update(&buffer[..count]);
                bytes += count as u64;
            }
            if hashes.contains(&format!("{:x}", hash.finalize())) {
                std::fs::remove_file(&binary)?;
                removed.0 += 1;
                removed.1 += bytes;
            }
        }
    }
    Ok(removed)
}


pub(super) type LiveFactoryWorkers = std::collections::HashSet<(String, Option<String>)>;

pub(super) fn live_factory_workers(agent_store: &dyn cas_store::AgentStore) -> LiveFactoryWorkers {
    live_factory_workers_from_agents(agent_store.list(None).unwrap_or_default())
}

pub(crate) fn live_target_cache_worktrees(agent_store: &dyn cas_store::AgentStore, cas_root: &std::path::Path) -> Vec<std::path::PathBuf> {
    agent_store
        .list(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|agent| {
            let lane = agent.metadata.get("clone_path").is_some_and(|path| {
                let path = std::path::Path::new(path);
                crate::factory_target_cache::legacy::lane_target(cas_root, path, &path.join("target"))
            });
            if lane { crate::factory_target_cache::legacy::registered_live(agent) }
            else { crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent).is_live() }
        })
        .filter_map(|agent| {
            agent
                .metadata
                .get("clone_path")
                .map(std::path::PathBuf::from)
        })
        .collect()
}

pub(super) fn known_target_cache_worktrees(
    cas_root: &std::path::Path,
    config: &crate::config::Config,
    agent_store: &dyn cas_store::AgentStore,
    worktree_store: &dyn cas_store::WorktreeStore,
) -> Vec<std::path::PathBuf> {
    let mut roots = std::collections::HashSet::new();
    roots.extend(
        agent_store
            .list(None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|agent| {
                agent
                    .metadata
                    .get("clone_path")
                    .map(std::path::PathBuf::from)
            }),
    );
    roots.extend(
        worktree_store
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|worktree| worktree.path),
    );
    if let Some(repo_root) = cas_root.parent() {
        let configured_base = config.worktrees().resolve_base_path(repo_root);
        if let Ok(entries) = std::fs::read_dir(configured_base) {
            roots.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    roots.into_iter().collect()
}

pub(super) fn live_factory_workers_from_agents(
    agents: impl IntoIterator<Item = cas_types::Agent>,
) -> LiveFactoryWorkers {
    use cas_types::AgentRole;

    agents
        .into_iter()
        .filter(|agent| agent.role == AgentRole::Worker)
        .filter(crate::mcp::tools::service::agent_liveness::is_live_factory_worker)
        .map(|agent| (agent.name, agent.factory_session))
        .collect()
}

pub(super) fn process_group_has_live_owner(
    record: &crate::ui::factory::process_groups::TrackedProcessGroup,
    live_workers: &LiveFactoryWorkers,
) -> bool {
    live_workers.contains(&(
        record.worker_name.clone(),
        Some(record.factory_session.clone()),
    )) || live_workers.contains(&(record.worker_name.clone(), None))
}

/// Factory sessions currently running, by name.
pub(super) fn live_factory_sessions() -> std::collections::HashSet<String> {
    crate::ui::factory::SessionManager::new()
        .list_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.is_running)
        .map(|session| session.name)
        .collect()
}

/// Scan for orphan processes and stale server registrations (cas-b7dd, GH #88).
///
/// Process groups belonging to live workers are passed in as protected, so a
/// running worker's own descendants are reported as owned rather than as
/// orphans — that distinction is the difference between a GC and an outage.
pub(super) fn scan_orphan_processes(
    cas_root: &std::path::Path,
    live_workers: &LiveFactoryWorkers,
) -> crate::ui::factory::orphan_gc::OrphanReport {
    let protected_pgids: std::collections::HashSet<u32> =
        crate::ui::factory::process_groups::list(cas_root)
            .unwrap_or_default()
            .into_iter()
            .filter(|record| {
                crate::ui::factory::process_groups::is_live(record)
                    || process_group_has_live_owner(record, live_workers)
            })
            .map(|record| record.pgid)
            .collect();
    crate::ui::factory::orphan_gc::scan(
        cas_root,
        &live_factory_sessions(),
        &protected_pgids,
        &deregistered_worker_worktrees(cas_root, live_workers),
    )
}

pub(super) fn deregistered_worker_worktrees(
    cas_root: &std::path::Path,
    live_workers: &LiveFactoryWorkers,
) -> std::collections::HashSet<std::path::PathBuf> {
    let repo_root = cas_root.parent().unwrap_or(cas_root);
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let default_root = config.worktrees().resolve_base_path(repo_root);
    crate::ui::factory::SessionManager::new()
        .list_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.is_running)
        .flat_map(|session| {
            let session_name = session.name;
            let worktree_root = default_root.clone();
            session
                .metadata
                .workers
                .into_iter()
                .filter_map(move |worker| {
                    let live = live_workers
                        .contains(&(worker.name.clone(), Some(session_name.clone())))
                        || live_workers.contains(&(worker.name.clone(), None));
                    (!live).then(|| {
                        worker
                            .worktree_path
                            .map(std::path::PathBuf::from)
                            .unwrap_or_else(|| worktree_root.join(worker.name))
                    })
                })
        })
        .filter(|path| path.is_dir())
        .collect()
}

pub(super) fn orphan_process_groups(
    cas_root: &std::path::Path,
    stale_after_secs: i64,
    live_workers: &LiveFactoryWorkers,
) -> (
    Vec<crate::ui::factory::process_groups::TrackedProcessGroup>,
    Vec<crate::ui::factory::process_groups::TrackedProcessGroup>,
    usize,
    Vec<crate::ui::factory::process_groups::TrackedProcessGroup>,
) {
    let live_sessions: std::collections::HashSet<String> =
        crate::ui::factory::SessionManager::new()
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|session| session.is_running)
            .map(|session| session.name)
            .collect();
    let records = crate::ui::factory::process_groups::list(cas_root).unwrap_or_default();
    let stale_records = records
        .iter()
        .filter(|record| {
            matches!(
                crate::ui::factory::process_groups::status(record),
                crate::ui::factory::process_groups::ProcessGroupStatus::Gone
                    | crate::ui::factory::process_groups::ProcessGroupStatus::FingerprintMismatch
            )
        })
        .count();
    let unverifiable_records: Vec<_> = records
        .iter()
        .filter(|record| {
            crate::ui::factory::process_groups::status(record)
                == crate::ui::factory::process_groups::ProcessGroupStatus::Unverifiable
        })
        .cloned()
        .collect();
    let minimum_age = std::time::Duration::from_secs(stale_after_secs.max(0) as u64);
    let candidates: Vec<_> = records
        .into_iter()
        .filter(crate::ui::factory::process_groups::is_live)
        .filter(|record| crate::ui::factory::process_groups::age(record) >= minimum_age)
        .filter(|record| {
            !live_sessions.contains(&record.factory_session)
                || !process_group_has_live_owner(record, live_workers)
        })
        .collect();
    let (mut live_owned, mut orphans): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|record| process_group_has_live_owner(record, live_workers));
    orphans.sort_by_key(|record| record.pgid);
    live_owned.sort_by_key(|record| record.pgid);
    (orphans, live_owned, stale_records, unverifiable_records)
}

pub(super) fn cleanup_stale_skill_markers(cas_root: &std::path::Path, max_age: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(cas_root) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("session_skills_seen_"))
        })
        .filter(|entry| {
            let invalid_empty_suffix = entry.file_name() == "session_skills_seen_";
            let stale = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > max_age);
            (invalid_empty_suffix || stale) && std::fs::remove_file(entry.path()).is_ok()
        })
        .count()
}

/// Retire registered dead workers without requiring a live pane. Returns
/// None for an unknown or still-live identity; no worktree or process is
/// removed. The daemon also uses this when a queued shutdown reaches a worker
/// whose pane was already removed by crash/recycle handling.
pub(crate) fn retire_dead_worker_for_shutdown(
    cas_root: &std::path::Path,
    name: &str,
    factory_session: Option<&str>,
) -> crate::Result<Option<usize>> {
    let agents = crate::store::open_agent_store(cas_root)?;
    let matching: Vec<_> = agents
        .list(None)?
        .into_iter()
        .filter(|agent| {
            agent.role == cas_types::AgentRole::Worker
                && agent.name == name
                && agent.visible_to_factory_session(factory_session)
        })
        .collect();
    if matching.is_empty() || super::super::agent_liveness::has_live_agent_named(&matching, name) {
        return Ok(None);
    }
    cas_mux::port_slots::release(cas_root, name);
    // The MCP call can precede the daemon's queued shutdown. Stage the original
    // task facts once per registration before either path releases bindings;
    // the later daemon call must not replace them with an empty snapshot.
    crate::factory_isolation::stage_dead_worker_cleanup(cas_root, &matching)?;
    let queue = crate::store::open_prompt_queue_store(cas_root)?;
    let detail =
        format!("Cancelled: shutdown requested for dead worker {name}; its recipient is retired");
    let mut recipients = std::collections::BTreeSet::from([name.to_string()]);
    let mut retired = Vec::new();
    for agent in &matching {
        let held_task_ids = agents.graceful_shutdown(&agent.id)?;
        if agent.status != cas_types::AgentStatus::Shutdown {
            // cas-b06f: requested, so reported by the shutdown receipt.
            super::super::orphan_recovery::recover_worker_retired_on_request(
                cas_root,
                agents.as_ref(),
                agent,
                &held_task_ids,
                "dead worker retired by shutdown request",
            );
        }
        recipients.insert(agent.id.clone());
        if let Some(session_id) = &agent.cc_session_id {
            recipients.insert(session_id.clone());
        }
        if !held_task_ids.is_empty() {
            retired.push((agent.id.clone(), held_task_ids));
        }
    }
    let mut cancelled = 0;
    for recipient in recipients {
        cancelled += queue.cancel_unread_for_shutdown(&recipient, factory_session, &detail)?;
    }
    crate::cloud::peer_claims::release_retired_worker_claims(cas_root, &retired);
    Ok(Some(cancelled))
}

/// Returns the set of worker names this supervisor owns, derived from the `CAS_FACTORY_WORKER_NAMES`
/// environment variable. Returns `None` when not running as a supervisor or when the variable is
/// absent, meaning no scoping should be applied.
pub(super) fn supervisor_owned_workers() -> Option<std::collections::HashSet<String>> {
    let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
    if !role.eq_ignore_ascii_case("supervisor") {
        return None;
    }
    let csv = std::env::var("CAS_FACTORY_WORKER_NAMES").ok()?;
    if csv.trim().is_empty() {
        return None;
    }
    Some(
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
    )
}
