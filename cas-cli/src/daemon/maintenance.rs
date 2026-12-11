use chrono::Utc;

use crate::daemon::decay::{
    auto_prune, run_consolidation, run_entity_summary_update,
};
use crate::daemon::indexing::generate_bm25_index;
use crate::daemon::observation::process_observations;
use crate::daemon::{DaemonConfig, DaemonRunResult};
use crate::error::CasError;

/// Most delete batches one telemetry-retention run commits (cas-e193): with
/// [`cas_store::EVENT_PRUNE_MAX_BATCH`] rows each, a run removes at most
/// 500,000 rows, and a larger backlog drains on the following runs.
pub(crate) const EVENT_RETENTION_MAX_BATCHES: usize = 500;

/// Pause between retention batches, with the connection lock released, so
/// agents' event and task writes interleave with a backlog drain (cas-e193).
pub(crate) const EVENT_RETENTION_BATCH_PAUSE: std::time::Duration =
    std::time::Duration::from_millis(20);

/// Delete telemetry events older than `factory.event_telemetry_retention_days`
/// in bounded batches (cas-e193). Shared by the maintenance cycle and the
/// canonical daemon's ungated retention tick; the window is re-read from
/// config on every run, and 0 disables it.
pub(crate) fn run_event_telemetry_retention(
    cas_root: &std::path::Path,
) -> Result<cas_store::EventPruneReport, String> {
    let days = crate::config::Config::load(cas_root)
        .map(|cas_config| cas_config.factory().event_telemetry_retention_days)
        .unwrap_or_else(|_| crate::config::default_event_telemetry_retention_days());
    if days == 0 {
        return Ok(cas_store::EventPruneReport {
            complete: true,
            ..Default::default()
        });
    }
    let store = crate::store::open_event_store(cas_root).map_err(|error| error.to_string())?;
    cas_store::prune_telemetry_events(
        store.as_ref(),
        i64::from(days),
        cas_store::EVENT_PRUNE_MAX_BATCH,
        EVENT_RETENTION_MAX_BATCHES,
        EVENT_RETENTION_BATCH_PAUSE,
    )
    .map_err(|error| error.to_string())
}

/// Most batches one prompt-table retention run commits per table (cas-f207).
pub(crate) const PROMPT_RETENTION_MAX_BATCHES: usize = 200;

/// Per-table outcome of one prompt-table retention run (cas-f207).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PromptTableRetentionReport {
    /// `prompts.messages_json` trimmed (`factory.prompt_transcript_retention_days`).
    pub transcripts: cas_store::retention::RetentionReport,
    /// Terminal `prompt_queue` rows deleted (`factory.prompt_retention_days`).
    pub prompt_queue: cas_store::retention::RetentionReport,
    /// Finished `supervisor_queue` rows deleted
    /// (`factory.supervisor_queue_retention_days`).
    pub supervisor_queue: cas_store::retention::RetentionReport,
    /// Settled `operator_delivery_outbox` snapshots deleted
    /// (`factory.prompt_retention_days`, cas-3ade).
    pub operator_turns: cas_store::retention::RetentionReport,
    /// Superseded `agent_session_ends` rows deleted
    /// (`factory.supervisor_queue_retention_days`, cas-3ade).
    pub session_ends: cas_store::retention::RetentionReport,
}

/// Bound the prompt, prompt-queue and supervisor-queue tables (cas-f207), plus
/// operator-turn snapshots and session ends (cas-3ade), in
/// transactions of at most [`cas_store::retention::RETENTION_MAX_BATCH`] rows,
/// with the lock released between batches. Shared by the canonical daemon's
/// retention tick; each window is re-read from config and 0 disables it.
pub(crate) fn run_prompt_table_retention(
    cas_root: &std::path::Path,
) -> Result<PromptTableRetentionReport, String> {
    let factory = crate::config::Config::load(cas_root)
        .map(|cas_config| cas_config.factory())
        .unwrap_or_default();
    let window = |days: u32| i64::from(days) * 24 * 60 * 60;
    let run = |days: u32, step: &dyn Fn(i64, usize) -> cas_store::Result<usize>| {
        if days == 0 {
            return Ok(Default::default());
        }
        cas_store::retention::run_retention_batches(
            cas_store::retention::RETENTION_MAX_BATCH,
            PROMPT_RETENTION_MAX_BATCHES,
            EVENT_RETENTION_BATCH_PAUSE,
            |batch| step(window(days), batch),
        )
        .map_err(|error| error.to_string())
    };
    let mut report = PromptTableRetentionReport::default();
    if factory.prompt_transcript_retention_days > 0 {
        let prompts =
            crate::store::open_prompt_store(cas_root).map_err(|error| error.to_string())?;
        report.transcripts = run(factory.prompt_transcript_retention_days, &|secs, batch| {
            prompts.trim_transcripts_batch(secs, batch)
        })?;
    }
    if factory.prompt_retention_days > 0 {
        let queue =
            crate::store::open_prompt_queue_store(cas_root).map_err(|error| error.to_string())?;
        // Settled operator snapshots first: each one otherwise pins its
        // processed prompt against the prompt-queue pass below (cas-3ade).
        let turns = cas_store::SqlitePromptQueueStore::open(cas_root)
            .map_err(|error| error.to_string())?;
        report.operator_turns = run(factory.prompt_retention_days, &|secs, batch| {
            turns.prune_settled_operator_turns_batch(secs, batch)
        })?;
        report.prompt_queue = run(factory.prompt_retention_days, &|secs, batch| {
            queue.prune_terminal_batch(secs, batch)
        })?;
    }
    if factory.supervisor_queue_retention_days > 0 {
        let supervisor = crate::store::open_supervisor_queue_store(cas_root)
            .map_err(|error| error.to_string())?;
        report.supervisor_queue = run(factory.supervisor_queue_retention_days, &|secs, batch| {
            supervisor.prune_finished_batch(secs, batch)
        })?;
        let agents =
            cas_store::SqliteAgentStore::open(cas_root).map_err(|error| error.to_string())?;
        report.session_ends = run(factory.supervisor_queue_retention_days, &|secs, batch| {
            agents.prune_superseded_session_ends_batch(secs, batch)
        })?;
    }
    Ok(report)
}

/// A stale heartbeat is not enough to kill a factory worker.  Codex has no
/// lifecycle hooks, so a worker may remain busy while its heartbeat path is
/// unavailable; a process that identifies itself by argv or `CAS_AGENT_NAME`
/// is independent liveness evidence and wins over the stale timestamp.
/// macOS cannot perform the /proc identity scan. A tracked PID that still
/// exists has unknown identity and must be kept; ESRCH proves that PID exited.
///
/// Non-worker agents retain the historical heartbeat-only cleanup policy.
pub(crate) fn heartbeat_stale_agent_should_be_reaped(
    agent: &crate::types::Agent,
    find_live_worker_pid: impl FnOnce(&str) -> Option<u32>,
) -> bool {
    if agent.role != crate::types::AgentRole::Worker {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        find_live_worker_pid(&agent.name).is_none()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // RealProcessTable has no identity scan without /proc. A missing
        // match is unknown while the tracked PID exists; ESRCH is evidence
        // that it exited. EPERM counts as existing in pid_alive.
        let _ = find_live_worker_pid;
        agent
            .pid
            .is_some_and(|pid| !crate::mcp::daemon::pid_alive(pid))
    }
}

/// Resolve duplicate registry rows to the newest row for one logical agent.
///
/// A context reset can briefly expose both the pre-reset and post-reset rows.
/// Reaping the older row would revoke leases that belong to the still-live
/// worker, so every liveness consumer must make this choice before acting.
pub(crate) fn newest_agent_for_identity(
    store: &dyn crate::store::AgentStore,
    agent: &crate::types::Agent,
) -> Option<crate::types::Agent> {
    store
        .list(None)
        .ok()?
        .into_iter()
        .filter(|candidate| {
            candidate.role == agent.role
                && candidate.name == agent.name
                && candidate.factory_session == agent.factory_session
        })
        .max_by_key(|candidate| (candidate.last_heartbeat, candidate.registered_at))
}

fn heartbeat_stale_agent_should_be_kept(agent: &crate::types::Agent) -> bool {
    !heartbeat_stale_agent_should_be_reaped(agent, |worker_name| {
        crate::cli::factory::wedged::find_worker_pid(
            &crate::cli::factory::wedged::RealProcessTable,
            worker_name,
        )
        .filter(|pid| crate::mcp::daemon::pid_alive(*pid))
    })
}

/// Run a single maintenance cycle.
pub fn run_maintenance(config: &DaemonConfig) -> Result<DaemonRunResult, CasError> {
    use crate::store::{open_agent_store, open_event_store, open_store};

    // Maintenance unit fixtures need not opt into a host deletion. The
    // retention CLI fixture exercises this same function with an isolated HOME.
    #[cfg(not(test))]
    crate::artifacts::retention::host::automatic(&config.cas_root, true);
    let started_at = Utc::now();
    let mut errors = Vec::new();
    let mut observations_processed = 0;
    let mut consolidations_applied = 0;
    let mut entries_pruned = 0;
    let mut decay_applied = 0;
    let mut curated_entries_protected = 0;
    let mut promoted_on_access = 0;
    let mut entries_indexed = 0;
    let mut indexing_errors = Vec::new();
    let mut agents_cleaned = 0;
    let mut agents_purged = 0;
    let mut prompts_pruned = 0;
    let mut tasks_interrupted = 0;
    let mut worktrees_cleaned = 0;
    let mut events_pruned = 0;
    let mut telemetry_events_pruned = 0;
    let mut lease_history_pruned = 0;
    let mut trace_archives_evicted = 0;

    let store = open_store(&config.cas_root)?;

    if config.process_observations {
        match process_observations(&store, config) {
            Ok(count) => observations_processed = count,
            Err(error) => errors.push(format!("Observation processing failed: {error}")),
        }
    }

    if config.index_bm25 {
        match generate_bm25_index(&store, config) {
            Ok(result) => {
                entries_indexed = result.indexed;
                for (id, error) in result.errors {
                    indexing_errors.push(format!("{id}: {error}"));
                }
            }
            Err(error) => errors.push(format!("BM25 indexing failed: {error}")),
        }
    }

    if config.apply_decay {
        match crate::daemon::decay::apply_memory_decay_with_policy(
            &store,
            config.curated_importance_floor,
            config.promote_on_access,
        ) {
            Ok(result) => {
                decay_applied = result.updated;
                curated_entries_protected = result.curated_protected;
                promoted_on_access = result.promoted_on_access;
                if let Err(error) = crate::daemon::MemoryDecayStatus::write(
                    &config.cas_root,
                    curated_entries_protected,
                    promoted_on_access,
                ) {
                    errors.push(format!("Memory decay status write failed: {error}"));
                }
            }
            Err(error) => errors.push(format!("Memory decay failed: {error}")),
        }
    }

    if config.consolidate_memories {
        match run_consolidation(&store, config) {
            Ok(count) => consolidations_applied = count,
            Err(error) => errors.push(format!("Consolidation failed: {error}")),
        }
    }

    if config.auto_prune {
        match auto_prune(&store) {
            Ok(count) => entries_pruned = count,
            Err(error) => errors.push(format!("Auto-prune failed: {error}")),
        }
    }

    let mut entity_summaries_updated = 0;
    if config.update_entity_summaries {
        match run_entity_summary_update(&store, &config.cas_root) {
            Ok(count) => entity_summaries_updated = count,
            Err(error) => errors.push(format!("Entity summary update failed: {error}")),
        }
    }

    if let Ok(agent_store) = open_agent_store(&config.cas_root) {
        // Detect agents that registered but never confirmed startup (90s grace period).
        // These are agents where the MCP server registered in the DB but the Claude Code
        // process never actually started (worktree setup failure, spawn crash, etc.).
        // Grace period is 90s (not 60s) to accommodate the known first-MCP-call timeout.
        // gate[W-20 watchdog]: Failed-startup agent reap
        if let Ok(failed_startup_agents) = agent_store.list_failed_startup(90) {
            for agent in &failed_startup_agents {
                if newest_agent_for_identity(agent_store.as_ref(), agent)
                    .is_some_and(|newest| newest.id != agent.id)
                {
                    continue;
                }
                if heartbeat_stale_agent_should_be_kept(agent) {
                    tracing::warn!(
                        worker = %agent.name,
                        agent_id = %agent.id,
                        "heartbeat stale but worker death is unverified; skipping reap"
                    );
                    continue;
                }
                let agent_id = agent.id.clone();

                // Re-check: a heartbeat may have arrived between list_failed_startup
                // and now, confirming the agent. Skip if it's no longer unconfirmed.
                if let Ok(fresh) = agent_store.get(&agent_id) {
                    if !fresh.is_alive() {
                        continue; // Already stale/shutdown
                    }
                }

                // Capture leases before mark_stale revokes them (cas-2e81).
                let held_tasks = agent_store.list_agent_leases(&agent_id).unwrap_or_default();
                let held_ids: Vec<String> = held_tasks.iter().map(|l| l.task_id.clone()).collect();
                if agent_store.mark_stale(&agent_id).is_ok() {
                    agents_cleaned += 1;
                    // cas-2e81: park orphaned InProgress + emit worker_died.
                    let summary =
                        crate::mcp::tools::service::orphan_recovery::recover_worker_vanished(
                            &config.cas_root,
                            agent_store.as_ref(),
                            agent,
                            &held_ids,
                            "daemon maintenance: failed startup",
                        );
                    tasks_interrupted += summary.recovered_task_ids.len();
                }
            }
        }

        if let Ok(stale_agents) = agent_store.list_stale(600) {
            for agent in &stale_agents {
                if newest_agent_for_identity(agent_store.as_ref(), agent)
                    .is_some_and(|newest| newest.id != agent.id)
                {
                    tracing::debug!(
                        worker = %agent.name,
                        agent_id = %agent.id,
                        "skipping stale superseded agent row in favor of newest registration"
                    );
                    continue;
                }
                if heartbeat_stale_agent_should_be_kept(agent) {
                    tracing::warn!(
                        worker = %agent.name,
                        agent_id = %agent.id,
                        "heartbeat stale but worker death is unverified; skipping reap"
                    );
                    continue;
                }
                let held_tasks = agent_store.list_agent_leases(&agent.id).unwrap_or_default();
                let held_ids: Vec<String> = held_tasks.iter().map(|l| l.task_id.clone()).collect();
                let agent_id = agent.id.clone();

                if agent_store.mark_stale(&agent_id).is_ok() {
                    agents_cleaned += 1;
                    // cas-2e81: park orphaned InProgress + emit worker_died
                    // (replaces note-only annotation that left status stuck).
                    let summary =
                        crate::mcp::tools::service::orphan_recovery::recover_worker_vanished(
                            &config.cas_root,
                            agent_store.as_ref(),
                            agent,
                            &held_ids,
                            "daemon maintenance: heartbeat stale",
                        );
                    tasks_interrupted += summary.recovered_task_ids.len();
                }
            }
        }

        // Reclaim expired leases; park tasks when holder is already dead.
        let expired: Vec<(String, String)> = agent_store
            .list_active_leases()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| l.is_expired())
            .map(|l| (l.task_id, l.agent_id))
            .collect();
        let _ = agent_store.reclaim_expired_leases();
        if !expired.is_empty() {
            let summaries =
                crate::mcp::tools::service::orphan_recovery::recover_expired_leases_for_dead_holders(
                    &config.cas_root,
                    agent_store.as_ref(),
                    &expired,
                    600,
                );
            for s in summaries {
                tasks_interrupted += s.recovered_task_ids.len();
            }
        }

        if config.agent_purge_age_hours > 0 {
            let purge_cutoff =
                Utc::now() - chrono::Duration::hours(config.agent_purge_age_hours as i64);
            if let Ok(all_agents) = agent_store.list(None) {
                for agent in all_agents {
                    if matches!(
                        agent.status,
                        crate::types::AgentStatus::Stale | crate::types::AgentStatus::Shutdown
                    ) && agent.last_heartbeat < purge_cutoff
                        && agent_store.unregister(&agent.id).is_ok()
                    {
                        agents_purged += 1;
                    }
                }
            }
        }
    }

    // cas-9d8a: terminal prompt-queue rows are retained only for the
    // configured window, on the same schedule as the dead-agent purge above.
    // The store sweep is one IMMEDIATE transaction: concurrent daemon and
    // supervisor readers see the queue before or after it, never between.
    let prompt_retention_days = crate::config::Config::load(&config.cas_root)
        .map(|cas_config| cas_config.factory().prompt_retention_days)
        .unwrap_or_else(|_| crate::config::default_prompt_retention_days());
    if prompt_retention_days > 0 {
        match crate::store::open_prompt_queue_store(&config.cas_root)
            .map_err(|error| error.to_string())
            .and_then(|queue| {
                queue
                    .prune_terminal_older_than(i64::from(prompt_retention_days) * 24 * 60 * 60)
                    .map_err(|error| error.to_string())
            }) {
            Ok(sweep) => prompts_pruned = sweep.pruned,
            Err(error) => errors.push(format!("Prompt queue retention failed: {error}")),
        }
    }

    // Draft probation uses the existing maintenance pass and versioned store.
    let draft_expiry = (|| -> Result<(), CasError> {
        let days = crate::config::Config::load(&config.cas_root)?.rules().draft_ttl_days;
        if days == 0 { return Err(CasError::Other("rules.draft_ttl_days must be positive".into())); }
        let Some(cutoff) = chrono::Duration::try_days(i64::from(days))
            .and_then(|window| started_at.checked_sub_signed(window)) else {
                // A window beyond the supported date range cannot expire a rule.
                return Ok(());
            };
        let rules = crate::store::open_rule_store(&config.cas_root)?;
        let retired = rules.retire_expired_drafts(cutoff,
            &format!("auto-retired: not promoted within {days} days"))?;
        if !retired.is_empty() {
            let tasks = crate::store::open_task_store(&config.cas_root)?;
            for rule in &retired {
                let version = rules.list_versions(&rule.id)?.first().map(|v| v.version).unwrap_or_default();
                crate::rule_refs::file_cleanup(&config.cas_root, tasks.as_ref(), rule,
                    &[crate::rule_refs::RuleChange::Retired], &format!("v{version}"))
                    .map_err(|error| CasError::Other(error.to_string()))?;
            }
        }
        Ok(())
    })();
    if let Err(error) = draft_expiry { errors.push(format!("Draft rule expiry failed: {error}")); }

    // cas-56266: an expired stakeholder review lists the rule's cited sites.
    if let Err(error) = crate::rule_refs::file_expired_review_cleanups(&config.cas_root) {
        errors.push(format!("Rule review cleanup failed: {error:#}"));
    }

    // cas-e193: telemetry retention is not an auto_prune opt-in. Its window
    // is config-driven (0 disables) and only ever removes telemetry types.
    match run_event_telemetry_retention(&config.cas_root) {
        Ok(report) => telemetry_events_pruned = report.deleted,
        Err(error) => errors.push(format!("Telemetry event retention failed: {error}")),
    }

    if let Err(error) = (|| -> Result<(), CasError> {
        let queue = crate::cloud::SyncQueue::open(&config.cas_root)?;
        queue.init()?;
        queue.age_resolved_conflict_bodies(started_at)?;
        Ok(())
    })() {
        errors.push(format!("Sync conflict body retention failed: {error}"));
    }

    // Archive old events (30-day live retention).  The archive is written
    // before the live rows are removed, so a failed archive leaves the rows
    // available for the next maintenance cycle.
    if config.auto_prune {
        if let Ok(event_store) = open_event_store(&config.cas_root) {
            match event_store.archive_old(&config.cas_root.join("archive"), 30) {
                Ok(count) => events_pruned = count,
                Err(error) => errors.push(format!("Event archiving failed: {error}")),
            }
        }
    }

    // Clean up old lease history (30-day retention)
    if config.auto_prune {
        if let Ok(agent_store) = open_agent_store(&config.cas_root) {
            match agent_store.cleanup_lease_history(30) {
                Ok(count) => lease_history_pruned = count,
                Err(error) => errors.push(format!("Lease history cleanup failed: {error}")),
            }
        }
    }

    if config.auto_prune {
        match cas_store::enforce_trace_archive_size(&config.cas_root, config.archive_max_bytes) {
            Ok(eviction) => trace_archives_evicted = eviction.files_evicted,
            Err(error) => errors.push(format!("Trace archive size cap failed: {error}")),
        }
    }

    // WAL checkpoint to prevent unbounded WAL file growth
    {
        let db_path = config.cas_root.join("cas.db");
        if db_path.exists() {
            match cas_store::shared_db::shared_connection(&db_path) {
                Ok(conn) => {
                    if let Ok(conn) = conn.lock() {
                        if let Err(error) =
                            conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
                        {
                            errors.push(format!("WAL checkpoint failed: {error}"));
                        }
                    }
                }
                Err(error) => errors.push(format!("WAL checkpoint connection failed: {error}")),
            }
        }
    }

    match cleanup_orphaned_worktrees(config) {
        Ok(count) => worktrees_cleaned = count,
        Err(error) => errors.push(format!("Worktree cleanup failed: {error}")),
    }

    let ended_at = Utc::now();
    let duration_secs = (ended_at - started_at).num_milliseconds() as f64 / 1000.0;

    Ok(DaemonRunResult {
        started_at,
        ended_at,
        duration_secs,
        observations_processed,
        consolidations_applied,
        entries_pruned,
        decay_applied,
        curated_entries_protected,
        promoted_on_access,
        entries_indexed,
        indexing_errors,
        entity_summaries_updated,
        events_pruned,
        telemetry_events_pruned,
        lease_history_pruned,
        trace_archives_evicted,
        agents_cleaned,
        agents_purged,
        prompts_pruned,
        tasks_interrupted,
        worktrees_cleaned,
        errors,
    })
}

/// Clean up orphaned worktrees.
fn cleanup_orphaned_worktrees(config: &DaemonConfig) -> Result<usize, CasError> {
    use crate::config::Config;
    use crate::store::{open_agent_store, open_task_store, open_worktree_store};
    use crate::types::{AgentStatus, TaskStatus};
    use crate::worktree::{WorktreeConfig, WorktreeManager};

    let cas_config = Config::load(&config.cas_root)?;
    let wt_config = cas_config.worktrees();

    if !wt_config.enabled {
        return Ok(0);
    }

    let worktree_store = open_worktree_store(&config.cas_root)?;
    let task_store = open_task_store(&config.cas_root)?;
    let agent_store = open_agent_store(&config.cas_root)?;

    let active_worktrees = worktree_store.list_active()?;
    let mut cleaned = 0;

    for mut worktree in active_worktrees {
        let mut is_orphan = !worktree.path.exists();

        if !is_orphan {
            if let Some(epic_id) = &worktree.epic_id {
                if let Ok(epic) = task_store.get(epic_id) {
                    if matches!(epic.status, TaskStatus::Closed) {
                        is_orphan = true;
                    }
                }
            }
        }

        if !is_orphan {
            if let Some(agent_id) = &worktree.created_by_agent {
                if let Ok(agent) = agent_store.get(agent_id) {
                    if matches!(agent.status, AgentStatus::Stale | AgentStatus::Shutdown) {
                        is_orphan = true;
                    }
                }
            }
        }

        if !is_orphan {
            continue;
        }

        if worktree.path.exists() {
            let manager_config = WorktreeConfig {
                enabled: wt_config.enabled,
                base_path: wt_config.base_path.clone(),
                branch_prefix: wt_config.branch_prefix.clone(),
                auto_merge: wt_config.auto_merge,
                cleanup_on_close: wt_config.cleanup_on_close,
                promote_entries_on_merge: wt_config.promote_entries_on_merge,
            };

            if let Ok(cwd) = std::env::current_dir() {
                if let Ok(manager) = WorktreeManager::new(&cwd, manager_config) {
                    if manager.abandon(&mut worktree, true).is_ok() {
                        worktree.mark_abandoned();
                        worktree.mark_removed();
                        let _ = worktree_store.update(&worktree);
                        cleaned += 1;
                        continue;
                    }
                }
            }
        }

        worktree.mark_abandoned();
        worktree.mark_removed();
        let _ = worktree_store.update(&worktree);
        cleaned += 1;
    }

    Ok(cleaned)
}

/// Run daemon once (for testing or one-shot mode).
pub fn run_once(config: &DaemonConfig) -> Result<DaemonRunResult, CasError> {
    run_maintenance(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_retires_unpromoted_drafts_and_keeps_history() {
        use crate::store::{RuleStore, open_rule_store};
        use cas_types::{Rule, RuleStatus};
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let store = open_rule_store(&root).unwrap();
        for (id, age, status) in [("expired", 31, RuleStatus::Draft), ("fresh", 29, RuleStatus::Draft), ("proven", 60, RuleStatus::Proven)] {
            let mut rule = Rule::new(id.into(), format!("Fixture policy {id}"));
            rule.created = Utc::now() - chrono::Duration::days(age);
            rule.status = status;
            rule.helpful_count = if status == RuleStatus::Proven { 2 } else { 0 };
            store.add(&rule).unwrap();
        }
        let proven = serde_json::to_value(store.get("proven").unwrap()).unwrap();
        let config = DaemonConfig { cas_root: root.clone(), process_observations: false,
            consolidate_memories: false, auto_prune: false, apply_decay: false,
            update_entity_summaries: false, index_code: false, index_bm25: false,
            agent_purge_age_hours: 0, ..DaemonConfig::default() };
        let pass = run_maintenance(&config).unwrap();
        assert!(!pass.errors.iter().any(|e| e.starts_with("Draft rule expiry failed")), "{:?}", pass.errors);
        assert_eq!(store.get("expired").unwrap().status, RuleStatus::Retired);
        assert_eq!(store.get("fresh").unwrap().status, RuleStatus::Draft);
        assert_eq!(serde_json::to_value(store.get("proven").unwrap()).unwrap(), proven);
        let history = cas_store::SqliteRuleStore::open(&root).unwrap();
        let versions = history.list_versions("expired").unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].change_note, "auto-retired: not promoted within 30 days");
        assert_eq!(versions[1].status, RuleStatus::Draft);
        // The existing pass reads the configured window anew, rather than a cached default.
        let mut settings = crate::config::Config::load(&root).unwrap();
        settings.set("rules.draft_ttl_days", "7").unwrap();
        settings.save(&root).unwrap();
        let pass = run_maintenance(&config).unwrap();
        assert!(!pass.errors.iter().any(|e| e.starts_with("Draft rule expiry failed")), "{:?}", pass.errors);
        assert_eq!(store.get("fresh").unwrap().status, RuleStatus::Retired);
        assert_eq!(serde_json::to_value(store.get("proven").unwrap()).unwrap(), proven);
        assert_eq!(history.list_versions("expired").unwrap().len(), 2);
    }

    #[test]
    fn stale_named_codex_worker_with_live_process_is_not_reaped() {
        let mut worker = crate::types::Agent::new(
            "codex-kind-owl-71-session".to_string(),
            "kind-owl-71".to_string(),
        );
        worker.role = crate::types::AgentRole::Worker;
        worker
            .metadata
            .insert("worker_cli".to_string(), "codex".to_string());
        worker.metadata.insert(
            "worker_account_dir".to_string(),
            "/home/operator/.codex-support@example.test".to_string(),
        );

        assert!(
            !heartbeat_stale_agent_should_be_reaped(&worker, |name| {
                (name == "kind-owl-71").then_some(4242)
            }),
            "a stale heartbeat alone must not park a named-account Codex worker while its argv/env-identifiable process is live"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn stale_worker_without_live_process_is_reaped() {
        let mut worker = crate::types::Agent::new("dead-worker".to_string(), "dead-owl".to_string());
        worker.role = crate::types::AgentRole::Worker;
        assert!(heartbeat_stale_agent_should_be_reaped(&worker, |_| None));
    }

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn stale_worker_without_process_table_identity_is_kept() {
        let mut worker = crate::types::Agent::new(
            "unknown-worker".to_string(),
            "unknown-owl".to_string(),
        );
        worker.role = crate::types::AgentRole::Worker;
        assert!(!heartbeat_stale_agent_should_be_reaped(&worker, |_| None));
        worker.pid = Some(std::process::id());
        assert!(!heartbeat_stale_agent_should_be_reaped(&worker, |_| None));
        worker.role = crate::types::AgentRole::Supervisor;
        assert!(heartbeat_stale_agent_should_be_reaped(&worker, |_| None));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn stale_worker_with_exited_tracked_pid_is_reaped() {
        let mut child = crate::bounded_process::Command::new("sleep")
            .arg("0")
            .spawn()
            .expect("spawn short-lived process");
        let pid = child.id();
        child.wait().expect("reap short-lived process");
        let mut worker = crate::types::Agent::new("dead-worker".into(), "dead-owl".into());
        worker.role = crate::types::AgentRole::Worker;
        worker.pid = Some(pid);
        assert!(heartbeat_stale_agent_should_be_reaped(&worker, |_| None));
    }

    /// Incident-shaped cas-66fd regression: a Codex worker on a named account
    /// can go 10+ minutes without a heartbeat because Codex has no hooks, but
    /// its live process still carries `CAS_AGENT_NAME`. Maintenance must not
    /// revoke its lease or park its task on heartbeat staleness alone.
    #[cfg(unix)]
    #[test]
    fn maintenance_keeps_named_account_codex_worker_with_live_env_identity() {
        use crate::store::{init_cas_dir, open_agent_store};
        use crate::bounded_process::Command;

        let temp = tempfile::tempdir().expect("temp CAS root");
        let cas_root = init_cas_dir(temp.path()).expect("initialize CAS root");
        let worker_name = format!("cas-66fd-live-{}", std::process::id());
        let mut child = Command::new("sleep")
            .arg("60")
            .env("CAS_AGENT_NAME", &worker_name)
            .spawn()
            .expect("spawn identifiable worker process");

        let store = open_agent_store(&cas_root).expect("open agent store");
        let mut worker = crate::types::Agent::new(
            "cas-66fd-live-session".to_string(),
            worker_name.clone(),
        );
        worker.role = crate::types::AgentRole::Worker;
        worker.pid = Some(child.id());
        worker.last_heartbeat = Utc::now() - chrono::Duration::seconds(601);
        worker.metadata.insert("worker_cli".to_string(), "codex".to_string());
        worker.metadata.insert(
            "worker_account_dir".to_string(),
            "/home/operator/.codex-support@example.test".to_string(),
        );
        store.register(&worker).expect("register stale worker");

        let config = DaemonConfig {
            cas_root: cas_root.clone(),
            process_observations: false,
            consolidate_memories: false,
            auto_prune: false,
            apply_decay: false,
            update_entity_summaries: false,
            index_code: false,
            index_bm25: false,
            agent_purge_age_hours: 0,
            ..DaemonConfig::default()
        };
        let result = run_maintenance(&config).expect("maintenance succeeds");

        assert_eq!(result.agents_cleaned, 0);
        assert_eq!(
            store.get(&worker.id).expect("read worker after maintenance").status,
            crate::types::AgentStatus::Active,
            "a live env-identified Codex worker must not be reaped solely for heartbeat age"
        );
        child.kill().expect("stop fixture worker");
        child.wait().expect("reap fixture worker");
        let dead_result = run_maintenance(&config).expect("maintenance handles dead worker");
        assert_eq!(dead_result.agents_cleaned, 1);
        assert_eq!(
            store.get(&worker.id).expect("read worker after cleanup").status,
            crate::types::AgentStatus::Stale,
            "ESRCH on a tracked PID must allow cleanup"
        );
    }
}
