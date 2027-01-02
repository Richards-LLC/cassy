//! Cloud queue inspection, recovery, and conflict resolution.

use std::io;
use std::path::Path;

use anyhow::Context;

use crate::cli::Cli;
use crate::cloud::sync_queue::QueueRebuildStatus;
use crate::cloud::{CloudConfig, SyncQueue};
use crate::store::{open_agent_store, open_task_store_local};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::{CloudConflictsArgs, CloudQueueArgs, CloudQueueCommand, TaskSyncIntentCommand};

/// Read-only fetch of the team's current task and dependency rows. Inherited
/// user credentials are used in memory only: unlike the purge, a migration
/// preview must not rewrite `cloud.json`. `None` when the team is unreachable.
fn fetch_team_rows_for_migration(cas_root: &Path, team: &str, project: &str) -> Option<(Vec<serde_json::Value>, Vec<serde_json::Value>)> {
    let mut config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    if let Ok(user) = CloudConfig::load_user() { config.inherit_credentials_from(&user); }
    let syncer = crate::cloud::CloudSyncer::new_for_project(
        std::sync::Arc::new(SyncQueue::open_read_only(cas_root).ok()?),
        config,
        crate::cloud::CloudSyncerConfig::default(),
        project.to_string(),
        cas_root,
    );
    Some((syncer.fetch_task_snapshot(Some(team), project).ok()?, syncer.fetch_dependency_snapshot(Some(team), project).ok()?))
}

pub(super) fn execute_queue_migrate_to_team(cas_root: &Path, json: bool, apply: bool, team_rows: Option<(&[serde_json::Value], &[serde_json::Value])>, out: &mut dyn io::Write) -> anyhow::Result<()> {
    // Deliberately avoid the inheriting loader: its credential cache writes.
    let config = CloudConfig::load_from_cas_dir(cas_root)?;
    let team = config.active_team_id().ok_or_else(|| anyhow::anyhow!("Link this project first with `cas cloud team set <team>`"))?;
    let project = crate::cloud::resolve_canonical_id_for_sync(cas_root)?;
    anyhow::ensure!(!apply || config.team_only,
        "Apply requires an operator-declared team-only project: `cas config set cloud.team_only true`; preview with `cas cloud queue migrate-to-team`");
    let queue = if apply { SyncQueue::open(cas_root)? } else { SyncQueue::open_read_only(cas_root)? };
    let rows = queue.migrate_personal_to_team_checked(&team, &project, apply, team_rows)?;
    let eligible = rows.iter().filter(|row| row.eligible).count();
    let echoes = rows.iter().filter(|row| row.reason == "already_on_team_purge_pull_echoes").count();
    let purge = "cas cloud queue --purge-pull-echoes --dry-run";
    if json {
        serde_json::to_writer(&mut *out, &serde_json::json!({
            "operation":"migrate_to_team", "dry_run":!apply, "team_id":team,
            "project_id":project,"team_only":config.team_only,"eligible":eligible,
            "enqueued":if apply {eligible} else {0}, "personal_retired":0,
            "already_on_team":echoes, "team_rows_checked":team_rows.is_some(),
            "purge_pull_echoes": if echoes > 0 { Some(purge) } else { None },
            "rows":rows, "next":SyncQueue::personal_backlog_remedy(config.team_only),
        }))?;
        writeln!(out)?;
    } else {
        writeln!(out, "{}: {eligible} eligible; {} retained", if apply {"Enqueued"} else {"Preview"}, rows.len()-eligible)?;
        writeln!(out, "Personal copies remain until itemized team delivery is acknowledged.")?;
        if echoes > 0 {
            writeln!(out, "{echoes} already on team, not enqueued; purge with:")?;
            writeln!(out, "  {purge}")?;
        }
        if team_rows.is_none() { writeln!(out, "Team rows not checked; echoes may show as eligible.")?; }
        for row in &rows {
            // Full identifiers are available in JSON; fixed vocabulary is ASCII.
            let id: String = row.entity_id.chars().take(24).collect();
            writeln!(out, "{} {} {}", row.id, row.entity_type, if row.eligible {"enqueue"} else {"retain"})?;
            writeln!(out, "  {id}")?;
            writeln!(out, "  {}", row.reason)?;
        }
        writeln!(out, "Full identifiers: cas --json cloud queue migrate-to-team")?;
        if !config.team_only { writeln!(out, "Declare team-only: cas config set cloud.team_only true")?; }
        writeln!(out, "Apply: cas cloud queue migrate-to-team --apply")?;
        writeln!(out, "Then: cas cloud sync")?;
    }
    Ok(())
}

// gate[G-182 cloud]: Cloud task sync recovery requires a live registered supervisor
fn authenticated_task_sync_supervisor(cas_root: &Path) -> anyhow::Result<String> {
    let session_id = std::env::var("CAS_SESSION_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| crate::agent_id::read_session_for_mcp(cas_root).ok())
        .ok_or_else(|| {
            anyhow::anyhow!(crate::gates::tag("G-182", "Task sync recovery requires a registered supervisor session"))
        })?;
    let agents = open_agent_store(cas_root).context("could not open the registered agent store")?;
    let agent = agents
        .get(&session_id)
        .with_context(|| crate::gates::tag("G-182", "The current Cassy session is not registered"))?;
    if agent.role != crate::types::AgentRole::Supervisor || !agent.is_alive() {
        anyhow::bail!(crate::gates::tag("G-182", "Task sync recovery requires a live supervisor"));
    }
    Ok(agent.id)
}

fn execute_queue_task_intents(
    command: &TaskSyncIntentCommand,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let queue = SyncQueue::open(cas_root)?;
    queue.init()?;
    match command {
        TaskSyncIntentCommand::List => {
            let records = queue.task_sync_recovery_records()?;
            let unresolved = records
                .iter()
                .filter(|record| record.resolved_at.is_none())
                .count();
            let resolved = records.len() - unresolved;
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "unresolved": unresolved,
                        "resolved": resolved,
                        "records": records,
                    })
                );
            } else if records.is_empty() {
                println!("No blocked task-sync intents.");
            } else {
                println!("Task-sync recovery: {unresolved} unresolved, {resolved} resolved");
                for record in records {
                    println!(
                        "{} {} {} (previous revision {})",
                        record.intent_id,
                        record.resolution.as_deref().unwrap_or("blocked"),
                        record.entity_id,
                        record.previous_revision
                    );
                    println!("  {}", record.blocked_reason);
                    if let Some(at) = record.resolved_at {
                        println!(
                            "  resolved at {at} by {}",
                            record.resolved_by.unwrap_or_default()
                        );
                        println!("  reason: {}", record.resolution_reason.unwrap_or_default());
                    }
                }
                println!(
                    "Review evidence before resolving: cas cloud queue task-intents quarantine <intent-id> --reason \"...\""
                );
            }
        }
        TaskSyncIntentCommand::Quarantine { intent_id, reason } => {
            let actor = authenticated_task_sync_supervisor(cas_root)?;
            queue.quarantine_task_sync_intent(*intent_id, &actor, reason)?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "status": "quarantined",
                        "intent_id": intent_id,
                        "actor": actor,
                        "reason": reason,
                    })
                );
            } else {
                println!(
                    "Quarantined ambiguous task-sync intent {intent_id}; original intent and observed evidence are retained."
                );
                println!("Actor: {actor}");
                println!("Reason: {reason}");
                println!("Audit: cas cloud queue task-intents list");
            }
        }
    }
    Ok(())
}

pub(super) fn execute_queue(args: &CloudQueueArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    use crate::cloud::SyncQueue;

    if let Some(CloudQueueCommand::TaskIntents { command }) = &args.command {
        anyhow::ensure!(
            !args.purge_team_owned
                && !args.purge_pull_echoes
                && !args.rebuild
                && !args.dry_run
                && args.ids.is_empty()
                && !args.verbose
                && args.limit == 20
                && !args.clear
                && !args.retry
                && args.retry_reason.is_none()
                && args.prune.is_none(),
            "task-intents cannot be combined with queue maintenance flags"
        );
        return execute_queue_task_intents(command, cli, cas_root);
    }

    if let Some(CloudQueueCommand::MigrateToTeam { apply }) = args.command {
        anyhow::ensure!(!args.purge_team_owned && !args.rebuild && !args.clear && !args.retry && args.prune.is_none(),
            "migrate-to-team cannot be combined with queue maintenance flags");
        let team_rows = (|| {
            let team = CloudConfig::load_from_cas_dir(cas_root).ok()?.active_team_id()?;
            let project = crate::cloud::resolve_canonical_id_for_sync(cas_root).ok()?;
            fetch_team_rows_for_migration(cas_root, &team, &project)
        })();
        return execute_queue_migrate_to_team(cas_root, cli.json, apply, team_rows.as_ref().map(|(t, d)| (t.as_slice(), d.as_slice())), &mut io::stdout());
    }
    let queue = if args.dry_run {
        SyncQueue::open_read_only(cas_root)?
    } else {
        let queue = SyncQueue::open(cas_root)?;
        queue.init()?;
        queue
    };

    if args.purge_team_owned || args.purge_pull_echoes {
        let config = if args.dry_run {
            let mut config = CloudConfig::load_from_cas_dir(cas_root)?;
            if let Ok(user) = CloudConfig::load_user() { config.inherit_credentials_from(&user); }
            config
        } else {
            CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?
        };
        let team_id = config.active_team_id().unwrap_or_default();
        let project_id = crate::cloud::resolve_canonical_id_for_sync(cas_root).unwrap_or_default();
        let (flag, reason) = if args.purge_pull_echoes {
            ("--purge-pull-echoes", "pull_echo")
        } else {
            ("--purge-team-owned", "team_owned_project")
        };
        let rows = if args.purge_pull_echoes {
            if team_id.is_empty() || project_id.is_empty() {
                anyhow::bail!("--purge-pull-echoes compares against this project's team rows; no active team/project");
            }
            // Read-only: the team's current rows for this project.
            let syncer = crate::cloud::CloudSyncer::new_for_project(
                std::sync::Arc::new(if args.dry_run { SyncQueue::open_read_only(cas_root)? } else { SyncQueue::open(cas_root)? }),
                config.clone(),
                crate::cloud::CloudSyncerConfig::default(),
                project_id.clone(),
                cas_root,
            );
            let tasks = syncer.fetch_task_snapshot(Some(&team_id), &project_id)?;
            let dependencies = syncer.fetch_dependency_snapshot(Some(&team_id), &project_id)?;
            queue.purge_personal_pull_echoes(&tasks, &dependencies, &args.ids, args.dry_run)?
        } else {
            queue.purge_team_owned_personal_rejections(
                &team_id,
                &project_id,
                &args.ids,
                args.dry_run,
            )?
        };
        let eligible = rows.iter().filter(|row| row.eligible).count();
        let purged = if args.dry_run { 0 } else { eligible };
        if cli.json {
            println!(
                "{}",
                serde_json::json!({
                    "status": "ok", "purged": purged, "scope": "personal",
                    "reason": reason, "dry_run": args.dry_run,
                    "rows": rows,
                })
            );
        } else {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
            // ASCII and default foreground keep the verdict legible in pipes,
            // C locales and every terminal palette.
            fmt.write_raw(&format!(
                "{}: {eligible} eligible, {} retained\n",
                if args.dry_run { "Preview" } else { "Cleanup" },
                rows.len() - eligible
            ))?;
            fmt.write_raw(if args.purge_pull_echoes {
                "Only rows equal to the team's current row are eligible; local edits are retained.\n"
            } else {
                "Ownership rejection alone does not prove team delivery.\n"
            })?;
            for row in rows.iter().take(args.limit) {
                fmt.write_raw(&format!(
                    "{} {}: {}\n",
                    row.id,
                    if row.eligible { "eligible" } else { "retained" },
                    row.reason
                ))?;
            }
            if rows.len() > args.limit {
                fmt.write_raw(&format!("{} more rows; use --json for all IDs.\n", rows.len() - args.limit))?;
            }
            if args.dry_run && eligible > 0 {
                let first_id = rows.iter().find(|row| row.eligible).unwrap().id;
                fmt.write_raw(&format!("cas cloud queue {flag} --ids {first_id}\n"))?;
            }
        }
        return Ok(());
    }

    if args.rebuild {
        return execute_queue_rebuild(&queue, args, cli.json, &mut io::stdout());
    }

    // Handle clear operation
    if args.clear {
        queue.clear()?;
        if cli.json {
            println!(r#"{{"status":"ok","message":"Queue cleared"}}"#);
        } else {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.success("Queue cleared")?;
        }
        return Ok(());
    }

    // Handle prune operation
    if let Some(days) = args.prune {
        let max_retries = 5; // Default max retries
        let pruned = queue.prune_failed(days, max_retries)?;
        if cli.json {
            println!(r#"{{"status":"ok","pruned":{pruned}}}"#);
        } else {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.success(&format!(
                "Pruned {} failed items older than {} days",
                pruned, days
            ))?;
        }
        return Ok(());
    }

    // Reset only terminal failures. Their diagnostics remain on the rows so
    // operators retain the server evidence while a repaired cloud endpoint
    // gets another chance to accept them.
    if args.retry {
        let max_retries = 5;
        let retried = if !args.ids.is_empty() {
            queue.retry_failed_items(&args.ids, args.retry_reason.as_deref(), max_retries)?
        } else {
            match args.retry_reason.as_deref() {
                Some(reason) => queue.retry_failed_for_reason(reason, max_retries)?,
                None => queue.retry_failed(max_retries)?,
            }
        };
        if cli.json {
            let mut output = serde_json::json!({
                "status": "ok",
                "retried": retried,
            });
            if let Some(reason) = &args.retry_reason {
                output["reason"] = serde_json::Value::String(reason.clone());
            }
            if !args.ids.is_empty() {
                output["ids"] = serde_json::json!(args.ids);
            }
            println!("{output}");
        } else {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let message = match &args.retry_reason {
                Some(reason) => {
                    format!("Requeued {retried} failed item(s) matching reason {reason:?}")
                }
                None => format!("Requeued {retried} failed item(s)"),
            };
            fmt.success(&message)?;
        }
        return Ok(());
    }

    let max_retries = 5;
    let stats = queue.stats(max_retries)?;

    if cli.json {
        if args.verbose {
            let items = queue.list_all(args.limit)?;
            println!(
                "{}",
                serde_json::json!({
                    "stats": stats,
                    "items": items
                })
            );
        } else {
            println!("{}", serde_json::to_string(&stats)?);
        }
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);

        if stats.total == 0 {
            fmt.write_raw(if fmt.unicode() { "  \u{25CF} " } else { "  * " })?;
            fmt.write_raw("Sync queue is empty")?;
            fmt.newline()?;
            return Ok(());
        }

        if !stats.parked_by_reason.is_empty() {
            fmt.write_raw(&format!("Retained intentionally: {}",stats.parked_by_reason.iter().map(|(reason,count)|format!("{reason} ×{count}")).collect::<Vec<_>>().join(", ")))?;
            fmt.newline()?;
        }
        let error_color = fmt.theme().palette.status_error;
        let warning_color = fmt.theme().palette.status_warning;

        fmt.newline()?;
        fmt.write_raw(if fmt.unicode() { "  \u{25CF} " } else { "  * " })?;
        fmt.write_raw("Sync Queue")?;
        fmt.newline()?;
        fmt.newline()?;
        fmt.write_muted("  Total:   ")?;
        fmt.write_raw(&stats.total.to_string())?;
        fmt.newline()?;
        fmt.write_muted("  Pending: ")?;
        fmt.write_raw(&stats.pending.to_string())?;
        fmt.newline()?;
        fmt.write_muted("  Failed:  ")?;
        fmt.write_raw(&stats.failed.to_string())?;
        fmt.newline()?;

        if !stats.by_type.is_empty() {
            fmt.newline()?;
            fmt.write_muted("  By type:")?;
            fmt.newline()?;
            for (entity_type, count) in &stats.by_type {
                fmt.write_raw(&format!("    {entity_type}: {count}"))?;
                fmt.newline()?;
            }
        }

        if let Some(oldest) = &stats.oldest_item {
            fmt.newline()?;
            fmt.write_muted("  Oldest: ")?;
            fmt.write_raw(oldest)?;
            fmt.newline()?;
        }

        if args.verbose {
            let items = queue.list_all(args.limit)?;
            if !items.is_empty() {
                fmt.newline()?;
                fmt.write_muted("  Queued items:")?;
                fmt.newline()?;
                let unicode = fmt.unicode();
                for item in items {
                    fmt.write_raw("    ")?;
                    if item.retry_count >= max_retries {
                        fmt.write_colored(if unicode { "\u{2717}" } else { "!" }, error_color)?;
                    } else if item.retry_count > 0 {
                        fmt.write_colored(if unicode { "\u{21BB}" } else { "~" }, warning_color)?;
                    } else {
                        fmt.write_muted(if unicode { "\u{25CB}" } else { "-" })?;
                    }
                    fmt.write_raw(&format!(
                        " #{} {} {} ({}) team={} project={}",
                        item.id,
                        item.operation.as_str(),
                        item.entity_id,
                        item.entity_type.as_str(),
                        item.team_id.as_deref().filter(|team| !team.is_empty()).unwrap_or("personal"),
                        item.project_id.as_deref().unwrap_or("current")
                    ))?;
                    fmt.newline()?;

                    if item.retry_count > 0 {
                        fmt.write_muted("      ")?;
                        fmt.write_raw(&format!(" retries: {}", item.retry_count))?;
                        fmt.newline()?;
                    }
                    if item.last_outcome.as_deref() == Some("parked") {
                        fmt.write_muted("      ")?;
                        fmt.write_raw(" parked-with-reason: ")?;
                        fmt.write_raw(item.last_reason.as_deref().unwrap_or("unspecified"))?;
                        fmt.newline()?;
                    }
                    if let Some(err) = &item.last_error {
                        fmt.write_muted("      ")?;
                        fmt.write_raw(&format!(" error: {}", err))?;
                        fmt.newline()?;
                    }
                    if item.retry_count >= max_retries {
                        if let Some(reason) = &item.last_reason {
                            fmt.write_raw(&format!("      {}\n", crate::cloud::syncer::push_reason_hint(reason)))?;
                        }
                    }
                    if item.last_reason.as_deref() == Some("revision_conflict")
                        || item.last_outcome.as_deref() == Some("reconciliation_required")
                    {
                        fmt.write_raw("      Recover, do not retry first: cas cloud pull --full; then inspect cas cloud queue --verbose and cas cloud conflicts --json; then cas cloud sync\n")?;
                    } else if item.retry_count >= max_retries {
                        fmt.write_raw(&format!("      After repair: cas cloud queue --retry --ids {}; cas cloud pull; cas cloud push\n", item.id))?;
                    }
                }
            }
        }
        fmt.newline()?;
    }

    Ok(())
}

pub(super) fn execute_queue_rebuild(queue: &SyncQueue, args: &CloudQueueArgs, json: bool, out: &mut dyn io::Write) -> anyhow::Result<()> {
    let rows = queue.rebuild_payloads(&args.ids, args.dry_run)?;
    let count = |status| rows.iter().filter(|row| row.status == status).count();
    let stale = count(QueueRebuildStatus::Stale);
    let refreshed = count(QueueRebuildStatus::Refreshed);
    let current = count(QueueRebuildStatus::Current);
    let skipped = count(QueueRebuildStatus::Skipped);
    let unmatched: Vec<i64> = args.ids.iter().copied().filter(|id| rows.iter().all(|row| row.id != *id)).collect();
    if json {
        writeln!(out, "{}", serde_json::json!({
            "status": "ok", "operation": "rebuild", "dry_run": args.dry_run,
            "stale": stale, "refreshed": refreshed, "current": current, "skipped": skipped,
            "unmatched_ids": unmatched, "rows": rows,
        }))?;
        return Ok(());
    }
    if args.dry_run {
        writeln!(out, "Preview: {stale} stale, {current} current, {skipped} skipped")?;
    } else {
        writeln!(out, "Rebuilt: {refreshed} refreshed, {current} current, {skipped} skipped")?;
    }
    let mut shown: Vec<_> = rows.iter().collect();
    shown.sort_by_key(|row| row.status == QueueRebuildStatus::Current);
    for row in shown.iter().take(args.limit) {
        let status = match row.status {
            QueueRebuildStatus::Current => "current",
            QueueRebuildStatus::Stale => "stale",
            QueueRebuildStatus::Refreshed => "refreshed",
            QueueRebuildStatus::Skipped => "skipped",
        };
        let reason = row.reason.as_deref().map(|reason| format!(" ({reason})")).unwrap_or_default();
        writeln!(out, "{} {status}: {} {}{reason}", row.id, row.entity_type, row.entity_id)?;
    }
    if shown.len() > args.limit {
        writeln!(out, "{} more rows; use --json for all IDs.", shown.len() - args.limit)?;
    }
    for id in &unmatched {
        writeln!(out, "{id} not found: no queued task, memory, rule or skill upload has this ID")?;
    }
    if !args.dry_run && refreshed > 0 {
        writeln!(out, "Retry counts and revision conflicts are unchanged.")?;
    }
    Ok(())
}

pub(super) fn execute_conflicts(args: &CloudConflictsArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let queue = SyncQueue::open(cas_root)?;
    queue.init()?;
    if let Some(id) = args.accept_peer.or(args.keep_local) {
        resolve_parked_retarget_conflict(cas_root, &queue, id, args.accept_peer.is_some())?;
        let decision = if args.accept_peer.is_some() { "accepted_peer" } else { "kept_local" };
        if cli.json {
            println!("{}", serde_json::json!({"id": id, "decision": decision}));
        } else {
            println!("Conflict {id} {decision}");
        }
        return Ok(());
    }
    if let Some(days) = args.prune {
        let pruned = queue.prune_conflicts(days)?;
        if cli.json {
            println!("{}", serde_json::json!({"status": "ok", "pruned": pruned}));
        } else {
            println!("Pruned {pruned} retained conflicts older than {days} days");
        }
        return Ok(());
    }

    let conflicts = queue.list_conflicts(args.limit)?;
    let count = queue.unreviewed_conflict_count()?;
    if cli.json {
        println!(
            "{}",
            serde_json::json!({"count": count, "conflicts": conflicts})
        );
    } else if conflicts.is_empty() {
        println!("No retained cloud sync conflicts.");
    } else {
        println!("{count} retained cloud sync conflict(s):");
        for conflict in conflicts {
            println!(
                "#{} {} {} — winner: {}, strategy: {}, resolved: {}",
                conflict.id,
                conflict.entity_type,
                conflict.entity_id,
                conflict.winner_side,
                conflict.strategy,
                conflict.resolved_at
            );
            if conflict.strategy == "task_lifecycle_guard"
                && queue.task_lifecycle_conflict(conflict.id)?.is_some()
                && let Ok(row) = serde_json::from_str::<crate::cloud::syncer::pull::TaskLifecycleConflict>(
                    &conflict.discarded_row_json,
                )
                && row.local.status == cas_types::TaskStatus::Open
            {
                use crate::cloud::syncer::pull::{parked_retarget_projection, peer_park_projection};
                if parked_retarget_projection(&row.local, &row.rejected_remote).is_some() {
                    println!("  Run cas cloud conflicts --accept-peer {} or cas cloud conflicts --keep-local {} as supervisor.",
                        conflict.id, conflict.id);
                } else if peer_park_projection(&row.local, &row.rejected_remote).is_some() {
                    println!("  Run cas cloud conflicts --accept-peer {} as supervisor.", conflict.id);
                }
            }
        }
    }
    Ok(())
}

// gate-audit[accept_peer]: selector Chooses the conflict outcome after supervisor authentication; the peer write still checks the source and the store guard.
pub(crate) fn resolve_parked_retarget_conflict(
    cas_root: &Path, queue: &SyncQueue, id: i64, accept_peer: bool,
) -> anyhow::Result<()> {
    use super::pull_hooks::verify_live_parked_source;
    use crate::cloud::syncer::pull::{
        TaskLifecycleConflict, parked_retarget_projection, peer_park_projection,
    };

    authenticated_task_sync_supervisor(cas_root)?;
    let payload = queue.task_lifecycle_conflict(id)?
        .with_context(|| format!("No current task lifecycle conflict #{id}"))?;
    let row: TaskLifecycleConflict = serde_json::from_str(&payload)?;
    let store = open_task_store_local(cas_root)?;
    let current = store.get(&row.local.id)?;
    anyhow::ensure!(current.id == row.rejected_remote.id
        && current.origin_project == row.rejected_remote.origin_project
        && current.origin_project == row.local.origin_project
        && current.status == cas_types::TaskStatus::Open
        && current.lifecycle_matches(&row.local),
        "Conflict #{id} no longer matches the local retargeted task");
    let projected = if accept_peer {
        peer_park_projection(&current, &row.rejected_remote)
    } else {
        parked_retarget_projection(&current, &row.rejected_remote)
    }
    .context("This conflict has no matching peer park for the retargeted delivery")?;
    let (winner, decision) = if accept_peer {
        verify_live_parked_source(cas_root, &projected)?;
        anyhow::ensure!(store.update_from_sync(&projected, &current)?.is_some(),
            "Local task changed or a delivery transaction still owns it. Sync and inspect the conflict again.");
        let _ = crate::store::publish_direct_task_write(cas_root, &current.id);
        ("remote", "parked_retarget_accept_peer")
    } else {
        ("local", "parked_retarget_keep_local")
    };
    queue.record_conflict("task", &current.id, &payload, winner, decision, None, None)?;
    Ok(())
}
