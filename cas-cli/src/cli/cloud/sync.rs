//! Cloud push and sync orchestration, including team registration and push.

use std::io;
use std::path::Path;

use anyhow::Context;

use crate::cli::Cli;
use crate::cloud::{
    BackfillOutcome, CloudConfig, CloudSyncer, CloudSyncerConfig, FetchTeamsOutcome, SyncQueue,
    fetch_and_cache_teams, maybe_apply_team_backfill, maybe_mark_personal_scope_notice,
    teams_cache_stale, user_level_cloud_json_path,
};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::knowledge::sync_project_knowledge_with_output;
use super::summary::{
    SkippedTeamBacklog, SyncSummary, SyncSummaryKind, push_result_counts, render_sync_summary,
};
use super::team::{print_personal_scope_notice, print_team_scope_adoption};
use super::{
    CloudPullArgs, CloudPushArgs, CloudSyncArgs, execute_pull_with_output,
    execute_team_only_pull_with_output,
};

/// Rehome guard for `cas cloud push` (AC6 — defect D).
///
/// Verifies that the `project_canonical_id` used for the next push matches the
/// one recorded from the last successful push. A changed slug would cause the
/// cloud server to re-home ALL existing entities into the new project bucket —
/// a surprising and difficult-to-reverse side effect of a normal push.
///
/// Returns `Ok(())` when the push is safe to proceed:
/// - No prior push recorded (first push for this project).
/// - The slug is unchanged since the last push.
/// - `rehome` is `true` (user explicitly confirmed the re-home with `--rehome`).
///
/// Returns `Err(message)` with a user-facing explanation when a slug change is
/// detected and `rehome` is `false`.
///
/// `pub` + `#[doc(hidden)]` so integration tests in `cas-cli/tests/` can
/// exercise the guard without a live HTTP server — same convention as
/// `execute_team_push` / `execute_team_pull`.
#[doc(hidden)]
pub fn check_canonical_id_rehome(
    queue: &SyncQueue,
    project_id: &str,
    rehome: bool,
) -> Result<(), String> {
    // Fail-open: if the metadata read errors (malformed DB, etc.) we let the
    // push proceed. The guard will re-run on the next invocation once the DB
    // is healthy. The metadata is only authoritative when it exists.
    let stored = queue.get_metadata("last_push_canonical_id").unwrap_or(None);
    match stored {
        None => Ok(()), // First push — no prior slug on record
        Some(ref stored_id)
            if crate::cloud::canonical_project_id(stored_id)
                == crate::cloud::canonical_project_id(project_id) =>
        {
            Ok(()) // Case/protocol drift only — unchanged, safe.
        }
        Some(stored_id) => {
            if rehome {
                Ok(()) // User explicitly confirmed the re-home with --rehome
            } else {
                Err(format!(
                    "push refused: project slug changed from `{stored_id}` to `{project_id}`.\n\
                     Pushing with a different slug would re-home all existing cloud entities\n\
                     into the new project bucket — a potentially large, hard-to-reverse operation.\n\
                     \n\
                     To confirm the re-home, pass --rehome:\n\
                       cas cloud push --rehome\n\
                     \n\
                     To restore the previous slug (no re-home):\n\
                       cas cloud project set {stored_id}"
                ))
            }
        }
    }
}

/// Personal `cloud push` deliberately does not send the team endpoint. Make
/// that boundary visible whenever the active team's queue has rows, so a
/// successful personal push cannot falsely imply that the whole queue moved.
pub(super) fn active_team_backlog(
    queue: &SyncQueue,
    config: &CloudConfig,
) -> anyhow::Result<Option<SkippedTeamBacklog>> {
    let Some(team_id) = config.active_team_id() else {
        return Ok(None);
    };
    let pending =
        queue.pending_count_for_team(&team_id, CloudSyncerConfig::default().max_retries)?;
    let failed = queue.failed_count_for_team(&team_id, CloudSyncerConfig::default().max_retries)?;
    if pending == 0 && failed == 0 {
        return Ok(None);
    }
    Ok(Some(SkippedTeamBacklog {
        team_id,
        pending,
        failed,
        command: "cas cloud sync",
    }))
}

/// Queue-driven personal push, rooted explicitly at `cas_root`.
#[doc(hidden)]
pub fn execute_push(
    args: &CloudPushArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<SyncSummary> {
    execute_push_with_output(args, cli, cas_root, true)
}

pub(super) fn execute_push_with_output(
    args: &CloudPushArgs,
    cli: &Cli,
    cas_root: &Path,
    emit_output: bool,
) -> anyhow::Result<SyncSummary> {
    use std::sync::Arc;

    use crate::cloud::{CloudSyncer, PushScope, resolve_canonical_id_for_sync};

    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    config.validate_team_only().map_err(anyhow::Error::msg)?;
    if config.token.is_none() {
        anyhow::bail!("Not logged in. Run 'cas login' first");
    }
    let project_id = resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let scope = if args.entries_only {
        PushScope::EntriesOnly
    } else if args.tasks_only {
        PushScope::TasksOnly
    } else {
        PushScope::All
    };

    let queue = Arc::new(SyncQueue::open(cas_root)?);
    queue.init()?;
    if config.team_only {
        if args.entries_only || args.tasks_only {
            anyhow::bail!(
                "cloud.team_only routes project rows to the team; scoped personal push flags are unavailable. Run `cas cloud sync`."
            );
        }
        let mut summary = team_only_push_summary();
        if !args.dry_run {
            ensure_team_project_registration_with_output(
                &config,
                cas_root,
                cli,
                false,
                emit_output,
            )?;
            if let Some(team_summary) =
                execute_team_push_with_output(&config, cas_root, cli, emit_output && cli.json)?
            {
                summary.merge_team_summary(&team_summary);
            }
        }
        if emit_output && !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
            render_sync_summary(&mut fmt, &summary, cli.verbose)?;
        }
        return Ok(summary);
    }
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        config.clone(),
        CloudSyncerConfig::default(),
        project_id.clone(),
        cas_root,
    );
    let plan = syncer.plan_push(scope)?;
    let team_backlog = active_team_backlog(&queue, &config)?;

    if args.dry_run {
        if emit_output && cli.json {
            let mut output = serde_json::json!({
                    "dry_run": true,
                    "root": cas_root,
                    "project_canonical_id": project_id,
                    "plan": plan,
                    "max_batches": args.max_batches,
            });
            if let Some(backlog) = &team_backlog {
                output["team_backlog_skipped"] = serde_json::to_value(backlog)?;
            }
            println!("{output}");
        } else if emit_output {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
            fmt.write_accent("  \u{2192} ")?;
            fmt.write_raw("Dry run - would drain all matching queued push batches:")?;
            fmt.newline()?;
            fmt.write_raw(&format!("    root: {}", cas_root.display()))?;
            fmt.newline()?;
            fmt.write_raw(&format!("    project: {project_id}"))?;
            fmt.newline()?;
            fmt.write_raw(&format!("    scope: {}", scope.label()))?;
            fmt.newline()?;
            fmt.write_raw(&format!(
                "    matching backlog: {} row(s)",
                plan.total_matching
            ))?;
            fmt.newline()?;
            fmt.write_raw(&format!(
                "    batch limit: {} row(s) per request",
                plan.batch_limit
            ))?;
            fmt.newline()?;
            if let Some(max_batches) = args.max_batches {
                fmt.write_raw(&format!("    max batches: {max_batches}"))?;
                fmt.newline()?;
            }
            for (key, count) in &plan.counts {
                fmt.write_raw(&format!("    next batch: {count} {key}"))?;
                fmt.newline()?;
            }
            if let Some(backlog) = &team_backlog {
                fmt.write_raw(&format!(
                    "    team backlog skipped: {} row(s); run `cas cloud sync`",
                    backlog.total()
                ))?;
                fmt.newline()?;
            }
        }
        return Ok(SyncSummary::push(
            &crate::cloud::SyncResult::default(),
            scope,
            team_backlog,
        ));
    }

    if let Err(msg) = check_canonical_id_rehome(&queue, &project_id, args.rehome) {
        if emit_output && cli.json {
            println!("{}", serde_json::json!({"status": "error", "message": msg}));
        } else if emit_output {
            let mut err = io::stderr();
            let mut fmt = Formatter::stderr(&mut err, ActiveTheme::default());
            let error_color = fmt.theme().palette.status_error;
            fmt.write_colored("  \u{2717} ", error_color)?;
            fmt.write_raw(&msg)?;
            fmt.newline()?;
        }
        return Ok(SyncSummary::push(
            &crate::cloud::SyncResult::default(),
            scope,
            team_backlog,
        ));
    }

    let result = match args.max_batches {
        Some(max_batches) => syncer.push_scoped_with_max_batches(scope, max_batches)?,
        None => syncer.push_scoped(scope)?,
    };
    if result.errors.is_empty() {
        if let Err(error) = queue.set_metadata("last_push_canonical_id", &project_id) {
            tracing::warn!(%error, %project_id, "failed to record last push project scope");
        }
    }
    let counts = push_result_counts(&result, scope);
    let summary = SyncSummary::push(&result, scope, team_backlog.clone());

    if emit_output && cli.json {
        let mut output = serde_json::json!({
                "status": if summary.push_complete() { "ok" } else { "partial" },
                "source": "sync_queue",
                "root": cas_root,
                "project_canonical_id": project_id,
                "scope": scope,
                "pushed": counts,
                "total_pushed": result.total_pushed(),
                "batches_run": result.batches_run,
                "remaining_backlog": result.remaining_backlog,
                "conflicts_resolved": result.conflicts_resolved,
                "conflicts_resolved_local": result.conflicts_resolved_local,
                "conflicts_resolved_remote": result.conflicts_resolved_remote,
                "healed_task_dependencies_to_cloud": result.healed_task_dependencies_to_cloud,
                "healed_task_dependencies_from_cloud": result.healed_task_dependencies_from_cloud,
                "deleted_task_dependencies": result.deleted_task_dependencies,
                "skipped_task_dependencies_by_tombstone":
                    result.skipped_task_dependencies_by_tombstone,
                "errors": result.concise_errors(),
        });
        if let Some(backlog) = &team_backlog {
            output["team_backlog_skipped"] = serde_json::to_value(backlog)?;
        }
        println!("{output}");
    } else if emit_output {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
        render_sync_summary(&mut fmt, &summary, cli.verbose)?;
    }

    Ok(summary)
}

/// Print the T6 first-run backfill notice to stderr.
///
/// Extracted as a shared helper so both `execute_sync` and the auth login paths
/// can emit the same notice without forking the display logic.
///
/// `pub(crate)` so `cli/auth.rs` can call it without going through the public
/// API surface.
pub(crate) fn print_backfill_notice(cli: &Cli, outcome: &BackfillOutcome) {
    if let BackfillOutcome::AppliedSetDefault {
        team_id,
        team_slug,
        team_name,
    } = outcome
    {
        if !cli.json {
            eprintln!();
            eprintln!("  ✓ Team membership detected — syncing to team scope");
            eprintln!("    Team: {} ({})", team_name, team_slug);
            eprintln!("    UUID: {}", team_id);
            eprintln!();
            eprintln!("  Existing personal entries are NOT automatically promoted.");
            eprintln!("  To promote them retroactively, run:");
            eprintln!("    cas memory share --all");
            eprintln!();
            eprintln!("  To revert to personal scope:");
            eprintln!("    cas cloud team default --personal");
            eprintln!();
        } else {
            // JSON callers get a structured event they can grep for.
            eprintln!(
                "{}",
                serde_json::json!({
                    "event": "team_backfill_applied",
                    "team_id": team_id,
                    "team_slug": team_slug,
                    "team_name": team_name,
                })
            );
        }
    }
}

/// Orchestrates `cas cloud sync` — refresh protected memory, then push and
/// pull entities.
///
/// A team-linked project (an active team: `team_id` set, or
/// `team_auto_promote` adopted) syncs in team scope only (cas-421e, GH #865,
/// operator direction from #870). It skips the personal push and the personal
/// pull, and makes no `/api/sync/push` or personal `/api/sync/pull` request.
/// The server keys a team project's rows by team, so personal-scope copies
/// were refused (409 `project_registration_conflict`, 404) or left as
/// squatters. Personal queue rows stay queued and untouched: they push again
/// only if the project goes back to personal scope.
///
/// `pub` so `cas-cli/tests/team_pull_wiring_test.rs` can exercise the
/// end-to-end wire-up against a wiremock server. Production callers go
/// through the CLI dispatcher; this is not intended for external public-API
/// use. Mirrors the same `pub` + `#[doc(hidden)]` pattern as
/// `execute_team_push` / `execute_team_pull`.
#[doc(hidden)]
pub fn execute_sync(args: &CloudSyncArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let summaries = execute_sync_with_output(args, cli, cas_root, Some(&mut io::stdout()))?;
    let complete = summaries
        .iter()
        .filter(|summary| summary.is_pull())
        .try_for_each(super::require_complete_pull);
    if args.background
        && let Err(error) = &complete
    {
        eprintln!("Error: {error}");
        std::process::exit(crate::cloud::sync_lease::SYNC_INCOMPLETE_EXIT);
    }
    complete
}

/// Execute a cloud sync and return the display-ready summaries for the
/// operations it performed. The regular CLI entry point above intentionally
/// keeps its historical `Result<()>` API; `cas update` uses this seam to put
/// the same cloud result in its project table and detail section.
pub(crate) fn execute_sync_with_summaries(
    args: &CloudSyncArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<Vec<SyncSummary>> {
    crate::cloud::with_sync_project_aliases(cas_root, || {
        execute_sync_with_output(args, cli, cas_root, None)
    })
}

pub(crate) fn execute_sync_with_output(
    args: &CloudSyncArgs,
    cli: &Cli,
    cas_root: &Path,
    output: Option<&mut dyn io::Write>,
) -> anyhow::Result<Vec<SyncSummary>> {
    let emit_output = output.is_some();
    // A busy background sync must do no cloud work, including discovery and
    // registration. Release this lease before optional sidecars below.
    let entity_lease = if args.background {
        let Some(lease) = crate::cloud::sync_lease::SyncLease::try_acquire(cas_root)
            .map_err(|error| {
                anyhow::anyhow!("open the cloud sync lease in {}: {error}", cas_root.display())
            })?
        else {
            eprintln!(
                "cloud sync skipped: another sync holds {}",
                crate::cloud::sync_lease::sync_lease_path(cas_root).display()
            );
            std::process::exit(crate::cloud::sync_lease::SYNC_LEASE_BUSY_EXIT);
        };
        Some(lease)
    } else {
        None
    };

    let mut summaries = Vec::new();
    let initial_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    initial_config
        .validate_team_only()
        .map_err(anyhow::Error::msg)?;
    // T2 lazy refresh: re-fetch /api/me when teams[] is empty or the last
    // fetch is more than 24 h old.  Best-effort — failure is logged but does
    // not abort sync.
    if !args.dry_run {
        let user_cfg = user_level_cloud_json_path().and_then(|p| {
            p.parent()
                .map(|d| CloudConfig::load_from_cas_dir(d).ok())
                .flatten()
        });
        let stale = user_cfg
            .as_ref()
            .map(|cfg| teams_cache_stale(cfg, 86_400))
            .unwrap_or(true);

        if stale {
            // Only refresh when we have a token; load from project config
            // (that's where the token lives after login).
            if let Ok(proj_cfg) =
                CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
            {
                if let Some(token) = proj_cfg.token.as_deref() {
                    match fetch_and_cache_teams(&proj_cfg.endpoint, token) {
                        FetchTeamsOutcome::Updated { team_count } => {
                            tracing::debug!(
                                team_count,
                                "lazy-refreshed team membership from /api/me during sync"
                            );
                        }
                        FetchTeamsOutcome::Empty => {
                            tracing::debug!("lazy /api/me refresh: zero team memberships");
                        }
                        FetchTeamsOutcome::AuthFailed if emit_output => {
                            eprintln!(
                                "warning: could not refresh team membership (/api/me 401). \
                                 Token may be expired — run `cas login` to re-authenticate."
                            );
                        }
                        FetchTeamsOutcome::AuthFailed => {}
                        FetchTeamsOutcome::NetworkError(msg) => {
                            tracing::warn!(
                                error = %msg,
                                "lazy /api/me refresh failed (non-fatal, continuing sync)"
                            );
                        }
                    }
                }
            }
        }
    }

    // T6: first-run backfill notice — runs even when the teams cache is
    // already fresh (cheap JSON read; gated by team_backfill_notified so it
    // is a no-op after the first time). Must run before execute_push so the
    // updated default_team_id is visible to the syncing stores opened inside
    // execute_push via open_store → active_team_id().
    if !args.dry_run {
        let outcome = maybe_apply_team_backfill();
        if emit_output {
            print_backfill_notice(cli, &outcome);
        }

        // cas-c117 (operator directive): the team identity is already known
        // locally by this point — `/api/me` filled `teams[]` and the backfill
        // above set `default_team_id` — so a logged-in user must not have to
        // run `cas cloud team set` / `team auto on` before their project is
        // scoped to their team. Adopt it here, BEFORE the personal-scope
        // notice (which then correctly says nothing) and before execute_push
        // opens the syncing stores that read `active_team_id()`.
        match crate::cloud::maybe_adopt_team_scope(cas_root) {
            Ok(adoption) if emit_output => print_team_scope_adoption(cli, &adoption),
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not adopt the resolvable team scope");
            }
        }

        match maybe_mark_personal_scope_notice(cas_root) {
            Ok(Some(notice)) if emit_output => print_personal_scope_notice(cli, &notice),
            Ok(Some(_)) => {}
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "could not persist personal-scope team availability notice"
                );
            }
        }
    }

    // cas-c117: make the project↔team registration explicit and verified
    // BEFORE anything prints "✓ Push complete". Registration used to be a
    // side effect of a non-empty team push, so a machine with nothing queued
    // synced "successfully" while the server never learned about the project,
    // and `cas cloud team-memories` then told the user to run the sync they
    // had just run. This step either confirms the registration or fails the
    // whole command with the real reason.
    let cloud_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    let team_id = cloud_config.active_team_id();
    let team_linked = team_id.is_some();
    let (memory_pulled, memory_pushed) = if !args.dry_run {
        let registration = ensure_team_project_registration_with_output(
            &cloud_config,
            cas_root,
            cli,
            args.full,
            emit_output && !cli.json,
        );
        // Registration can adopt the canonical project ID. Run the protected
        // cycle after that resolution, even if registration was denied: a
        // revoked team must still lose its cached decisions.
        let transfers = if cas_root.join("cas.db").is_file() {
            let queue = std::sync::Arc::new(SyncQueue::open_read_only(cas_root)?);
            let syncer = CloudSyncer::new(queue, cloud_config.clone(), CloudSyncerConfig::default());
            syncer
                .sync_project_memory(team_id.as_deref())
                .context("Protected memory sync failed")?
                .transfer_counts()
        } else {
            (0, 0)
        };
        registration?;
        transfers
    } else {
        (0, 0)
    };

    let operation_output = emit_output && args.dry_run;
    if team_linked {
        summaries.push(team_only_push_summary());
    } else {
        summaries.push(execute_push_with_output(
            &CloudPushArgs {
                entries_only: false,
                tasks_only: false,
                dry_run: args.dry_run,
                max_batches: None,
                rehome: args.rehome,
            },
            cli,
            cas_root,
            operation_output,
        )?);
    }

    if !args.dry_run {
        // Drain the team queue before pulling — when a team is configured,
        // writes since the last sync were dual-enqueued by T3's syncing
        // wrappers; this is where the team rows reach the server. Team
        // push failure is isolated from the personal drain above (which
        // already succeeded by now) and from the pull below (best-effort).
        if let Some(team_summary) =
            execute_team_push_with_output(&cloud_config, cas_root, cli, false)?
        {
            if let Some(push_summary) = summaries.first_mut() {
                push_summary.merge_team_summary(&team_summary);
            }
        }
        // cas-25c1: a team-linked sync never runs the personal push, so its
        // receipt used to report "0 pending, 0 failed/parked" while the
        // personal queue held thousands of rejected rows. Read the real
        // backlog the queue commands count, after the team push settled.
        if let Some(team_id) = team_id.as_deref()
            && let Some(push_summary) = summaries.first_mut()
            && let Err(error) = refresh_team_linked_backlog(
                push_summary,
                cas_root,
                team_id,
                cloud_config.team_only,
            )
        {
            tracing::warn!(%error, "could not read the held queue backlog for the sync summary");
        }

        // cas-421e: a team-linked project pulls in team scope only.
        let mut pull_summary = if team_linked {
            execute_team_only_pull_with_output(args.full, cli, cas_root, operation_output)?
        } else {
            execute_pull_with_output(
                &CloudPullArgs {
                    entries_only: false,
                    tasks_only: false,
                    full: args.full,
                },
                cli,
                cas_root,
                operation_output,
            )?
        };

        // A stale-base rejection can be reconciled by this very pull, even
        // when the ordinary cursor had already consumed the Cloud revision.
        // Finish only those rebuilt task writes before reporting the round.
        let queue = std::sync::Arc::new(SyncQueue::open(cas_root)?);
        queue.init()?;
        if !queue.reconciled_tasks(team_id.as_deref(), CloudSyncerConfig::default().max_retries)?.is_empty() {
            let syncer = crate::cloud::CloudSyncer::new_for_project(queue, cloud_config.clone(),
                CloudSyncerConfig::default(), crate::cloud::resolve_canonical_id_for_sync(cas_root)?, cas_root);
            let retried = syncer.push_reconciled_tasks().unwrap_or_else(|error| crate::cloud::SyncResult {
                errors: vec![format!("Reconciled task push failed: {error}")], ..Default::default()
            });
            if let Some(summary) = summaries.first_mut() {
                let counts = if team_linked { &mut summary.team_counts } else { &mut summary.counts };
                *counts.entry("tasks".into()).or_default() += retried.pushed_tasks;
                summary.batches += retried.batches_run;
                summary.skipped_lww += retried.skipped_lww_acked;
                summary.requeued_after_upgrade += retried.requeued_after_upgrade;
                summary.errors.extend(retried.errors);
                if let Some(team_id) = team_id.as_deref() {
                    refresh_team_linked_backlog(summary, cas_root, team_id, cloud_config.team_only)?;
                } else {
                    summary.pending = retried.remaining_backlog.pending;
                    summary.failed = retried.remaining_backlog.failed;
                    summary.failures = retried.remaining_backlog.failed_errors;
                    summary.rejected_by_reason = retried.remaining_backlog.rejected_by_reason;
                }
            }
        }

        // Entity queues and pull watermarks are settled. Optional knowledge,
        // embeddings and quality events use their own leases below.
        drop(entity_lease);

        // T5: distilled knowledge rides the same sync. Kept last and
        // non-fatal — entries and tasks have already landed by here, and a
        // cloud without knowledge support must not fail the whole command.
        summaries[0].add_memory_transfers(team_linked, memory_pushed);
        pull_summary.add_memory_transfers(team_linked, memory_pulled);
        let pull_summary = match sync_project_knowledge_with_output(cli, cas_root, operation_output)
        {
            Ok(knowledge) => pull_summary.with_knowledge(knowledge),
            Err(e) => {
                tracing::warn!(error = %e, "knowledge sync failed (non-fatal)");
                pull_summary
            }
        };
        summaries.push(pull_summary);
    }

    if let Some(out) = output && !args.dry_run {
        write_sync_summaries(out, &summaries, cli.json, cli.verbose)?;
    }

    Ok(summaries)
}

pub(super) fn write_sync_summaries(out: &mut dyn io::Write, summaries: &[SyncSummary], json: bool, verbose: bool) -> anyhow::Result<()> {
    if json {
        let has_held_personal = summaries.iter().any(|summary| {
            summary.team_configured
                && summary.held_personal_pending + summary.held_personal_failed > 0
        });
        let mut value = serde_json::json!({
            "operation":"sync_summary",
            "push":summaries.iter().find(|s|s.kind == SyncSummaryKind::Push),
            "pull":summaries.iter().find(|s|s.kind == SyncSummaryKind::Pull),
            "held_personal_reason":has_held_personal.then_some("team_linked_sync_drains_team_queue_only"),
        });
        if has_held_personal {
            value["recovery_command"] = serde_json::json!("cas cloud queue migrate-to-team");
        }
        serde_json::to_writer(&mut *out, &value)?;
        writeln!(out)?;
    } else {
        let mut fmt = Formatter::stdout(out, ActiveTheme::default());
        for summary in summaries { render_sync_summary(&mut fmt, summary, verbose)?; }
    }
    Ok(())
}

/// The push receipt of a team-linked sync before the team drain is merged in
/// (cas-421e): no personal push ran, so it carries no personal counts.
/// Fill a team-linked push summary with the queue's actual backlog
/// (cas-25c1): the team rows still pending or parked, and the personal rows a
/// team-linked sync holds untouched, with the cloud's rejection reasons and
/// the `team_owned_project` mismatch that needs `cloud.team_only`.
pub(crate) fn refresh_team_linked_backlog(
    summary: &mut SyncSummary,
    cas_root: &Path,
    team_id: &str,
    team_only: bool,
) -> anyhow::Result<()> {
    let queue = SyncQueue::open(cas_root)?;
    queue.init()?;
    let max_retries = CloudSyncerConfig::default().max_retries;
    summary.team_backlog_pending = queue.pending_count_for_team(team_id, max_retries)?;
    summary.team_backlog_failed = queue.failed_count_for_team(team_id, max_retries)?;
    summary.intentional_parks=queue.intentional_park_counts(Some(team_id),max_retries)?;
    for (reason,count) in queue.intentional_park_counts(None,max_retries)? {
        *summary.intentional_parks.entry(reason).or_default()+=count;
    }
    summary.held_personal_pending = queue.pending_count_for_entity_type(None, max_retries)?;
    summary.held_personal_failed = queue.failed_count_for_entity_type(None, max_retries)?;
    summary.held_personal_rejected =
        queue.rejected_reason_counts_for_entity_type(None, max_retries)?;
    summary.team_only_mismatch = if team_only {
        0
    } else {
        queue.team_owned_personal_rejection_count()?
    };
    Ok(())
}

pub(super) fn team_only_push_summary() -> SyncSummary {
    let mut summary = SyncSummary::push(
        &crate::cloud::SyncResult::default(),
        crate::cloud::PushScope::All,
        None,
    );
    summary.team_configured = true;
    summary
}

/// Metadata key recording a confirmed project↔team registration, so the
/// steady-state sync pays no extra round-trip. Scoped by team AND canonical
/// id: re-homing the project or switching teams must re-verify. `v2` retires
/// confirmations cached before a bare pin had to be a server-recorded alias
/// (cas-e3d9); those may name a bucket the cloud does not have.
pub(super) fn team_registration_metadata_key(team_id: &str, canonical_id: &str) -> String {
    format!("team_project_registered_v2_{team_id}_{canonical_id}")
}

/// The pre-v2 key for the same team and project. It is never read again, and
/// purge-foreign keeps it because it names the current project, so the v2
/// write removes it.
fn legacy_team_registration_metadata_key(team_id: &str, canonical_id: &str) -> String {
    format!("team_project_registered_{team_id}_{canonical_id}")
}

/// Ensure this project is registered with the active team before the sync
/// reports success (cas-c117).
///
/// No-op when no team is configured, when the user is not logged in (the
/// personal push that follows reports that far more clearly), or when a
/// previous sync already confirmed the registration — unless `force` (i.e.
/// `cas cloud sync --full`) asks for a fresh verification.
///
/// Contract, and the whole point of the task: this returns `Err` — failing
/// the entire `cas cloud sync` with a non-zero exit — whenever the server
/// does not end up listing the project. A green sync now implies the project
/// is genuinely registered.
///
/// `pub` + `#[doc(hidden)]` so `cas-cli/tests/team_registration_test.rs` can
/// drive it against a wiremock server. Not intended for external use.
#[doc(hidden)]
pub fn ensure_team_project_registration(
    cloud_config: &CloudConfig,
    cas_root: &Path,
    cli: &Cli,
    force: bool,
) -> anyhow::Result<()> {
    ensure_team_project_registration_with_output(cloud_config, cas_root, cli, force, true)
}

// gate-audit[force]: selector Explicitly selects registration replacement; remote registration authority remains enforced.
fn ensure_team_project_registration_with_output(
    cloud_config: &CloudConfig,
    cas_root: &Path,
    cli: &Cli,
    force: bool,
    emit_output: bool,
) -> anyhow::Result<()> {
    let Some(team_id) = cloud_config.active_team_id() else {
        return Ok(());
    };
    let team_id = team_id.to_string();

    let Some(token) = cloud_config.token.as_deref() else {
        // Not logged in: `execute_push` reports this immediately after us with
        // the canonical message. Registering is impossible either way, and
        // duplicating the login error here would only be noise.
        return Ok(());
    };

    // Same resolver the team push uses (`crates/cas-cloud/src/syncer/team_push.rs`), so the
    // bucket we register is exactly the bucket rows are pushed into.
    let canonical_id = crate::cloud::resolve_canonical_id_for_sync(cas_root).map_err(|error| {
        anyhow::anyhow!(
            "Cannot register this project with team {team_id}: {error}. Run `cas cloud sync` to register this project."
        )
    })?;

    // Best-effort cache. A queue that cannot be opened just means we verify
    // over the network every sync — correctness never depends on the cache.
    let queue = SyncQueue::open(cas_root).ok().and_then(|q| {
        // `init()` is idempotent; without it a brand-new root has no
        // sync_metadata table to read.
        if let Err(e) = q.init() {
            tracing::warn!(error = %e, "team registration: sync queue init failed; skipping cache");
            return None;
        }
        Some(q)
    });
    let cache_key = team_registration_metadata_key(&team_id, &canonical_id);
    if !force {
        if let Some(q) = queue.as_ref() {
            if matches!(q.get_metadata(&cache_key), Ok(Some(_))) {
                return Ok(());
            }
        }
    }

    // cas-8ca5 contract §5 — same remote the team push sends, so the server's
    // resolver maps us onto the team's existing bucket rather than forking a
    // new one.
    let git_remote = crate::cloud::normalized_git_remote_for_push(cas_root);

    let pinned_canonical_id = crate::cloud::canonical_id_from_config_toml(cas_root);
    let registration =
        crate::cloud::TeamRegistration::new(&cloud_config.endpoint, token, &team_id, &canonical_id)
            .with_git_remote(git_remote.as_deref())
            .with_pinned_canonical_id(pinned_canonical_id.as_deref());

    match registration.ensure() {
        Ok(outcome) => {
            let effective_id = match outcome.adopted_canonical_id() {
                Some(adopted) => {
                    crate::cloud::set_canonical_id_in_config_toml(cas_root, adopted)?;
                    crate::cloud::invalidate_cached_project_id();
                    tracing::info!(
                        sent_canonical_id = %canonical_id,
                        adopted_canonical_id = %adopted,
                        "adopted server-resolved canonical project id during registration"
                    );
                    adopted.to_string()
                }
                None => canonical_id.clone(),
            };
            if let Some(q) = queue.as_ref() {
                let effective_cache_key = team_registration_metadata_key(&team_id, &effective_id);
                if q
                    .set_metadata(&effective_cache_key, &chrono::Utc::now().to_rfc3339())
                    .is_ok()
                {
                    let _ = q.delete_metadata(&legacy_team_registration_metadata_key(
                        &team_id,
                        &effective_id,
                    ));
                }
            }
            if emit_output {
                report_team_registration(cli, &team_id, &effective_id, &outcome)?;
            }
            Ok(())
        }
        Err(failure) => {
            let diagnostic = failure.to_string();
            if failure.reason.contains("project_registration_conflict") {
                if let Some(q) = queue.as_ref() {
                    match q.park_team_rows_for_registration_conflict(
                        &team_id,
                        &diagnostic,
                        CloudSyncerConfig::default().max_retries,
                    ) {
                        Ok(count) => tracing::info!(
                            team_id = %team_id,
                            parked_rows = count,
                            "parked pending team rows behind project registration conflict"
                        ),
                        Err(error) => tracing::warn!(
                            team_id = %team_id,
                            error = %error,
                            "could not annotate team rows behind project registration conflict"
                        ),
                    }
                }
            }
            tracing::error!(
                team_id = %team_id,
                canonical_id = %canonical_id,
                interaction = %failure.interaction,
                "project could not be registered with the team; failing the sync"
            );
            if emit_output && cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "team_registration": {
                            "team_id": team_id,
                            "canonical_id": canonical_id,
                            "registered": false,
                            "reason": failure.reason,
                            "interaction": failure.interaction,
                        }
                    })
                );
            }
            Err(anyhow::anyhow!(
                "Sync aborted: this project is not registered with your team, so team \
                 memories and team pushes would silently do nothing.\n  {diagnostic}"
            ))
        }
    }
}

fn report_team_registration(
    cli: &Cli,
    team_id: &str,
    canonical_id: &str,
    outcome: &crate::cloud::RegistrationOutcome,
) -> anyhow::Result<()> {
    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "team_registration": {
                    "team_id": team_id,
                    "canonical_id": canonical_id,
                    "registered": true,
                    "newly_registered": outcome.newly_registered(),
                    "adopted_canonical_id": outcome.adopted_canonical_id(),
                    "project_uuid": outcome.project_uuid(),
                }
            })
        );
        return Ok(());
    }

    // Only the state change is worth a line; a project that was already
    // registered stays quiet so routine syncs keep their current output.
    if outcome.newly_registered() {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let success_color = fmt.theme().palette.status_success;
        fmt.write_colored("  \u{2713} ", success_color)?;
        fmt.write_raw(&format!(
            "Registered project {canonical_id} with team {team_id}"
        ))?;
        fmt.newline()?;
    } else if outcome.adopted_canonical_id().is_some() {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let success_color = fmt.theme().palette.status_success;
        fmt.write_colored("  ✓ ", success_color)?;
        fmt.write_raw(&format!(
            "Adopted team project id {canonical_id} (server-resolved existing bucket)"
        ))?;
        fmt.newline()?;
    }
    Ok(())
}

/// Drain the team queue into `POST /api/teams/{uuid}/sync/push` when a
/// team is configured. No-op when no active team.
///
/// Contract: always returns `Ok(())` — team-push failures are reported
/// via `report_team_push_*` and isolated from the surrounding sync so
/// the personal drain already done stays, and the pull that follows
/// still runs. Items that fail to push remain in the team queue
/// (re-enqueued by `push_team` itself) for the next sync cycle.
///
/// `pub` so `cas-cli/tests/team_sync_test.rs` can exercise the helper
/// directly with a wiremock server. Not intended for external use.
#[doc(hidden)]
pub fn execute_team_push(
    cloud_config: &CloudConfig,
    cas_root: &Path,
    cli: &Cli,
) -> anyhow::Result<()> {
    execute_team_push_with_config(
        cloud_config,
        crate::cloud::CloudSyncerConfig::default(),
        cas_root,
        cli,
    )
}

/// [`execute_team_push`] with an explicit syncer config, so tests can drive
/// the retry path without the production backoff. Internal; no stable API.
#[doc(hidden)]
pub fn execute_team_push_with_config(
    cloud_config: &CloudConfig,
    syncer_config: crate::cloud::CloudSyncerConfig,
    cas_root: &Path,
    cli: &Cli,
) -> anyhow::Result<()> {
    execute_team_push_inner(cloud_config, syncer_config, cas_root, cli, true).map(|_| ())
}

fn execute_team_push_with_output(
    cloud_config: &CloudConfig,
    cas_root: &Path,
    cli: &Cli,
    emit_output: bool,
) -> anyhow::Result<Option<SyncSummary>> {
    execute_team_push_inner(
        cloud_config,
        crate::cloud::CloudSyncerConfig::default(),
        cas_root,
        cli,
        emit_output,
    )
}

fn execute_team_push_inner(
    cloud_config: &CloudConfig,
    syncer_config: crate::cloud::CloudSyncerConfig,
    cas_root: &Path,
    cli: &Cli,
    emit_output: bool,
) -> anyhow::Result<Option<SyncSummary>> {
    let Some(team_id) = cloud_config.active_team_id() else {
        return Ok(None);
    };
    let team_id = team_id.to_string();

    let queue = match crate::cloud::SyncQueue::open(cas_root) {
        Ok(q) => {
            if let Err(e) = q.init() {
                tracing::warn!(
                    target: "cas::sync",
                    error = %e,
                    "team sync queue init failed; draining aborted",
                );
                // Isolation contract: reporter errors must not escape.
                if emit_output {
                    let _ =
                        report_team_push_error(cli, &format!("Team sync queue init failed: {e}"));
                }
                return Ok(Some(SyncSummary::push(
                    &crate::cloud::SyncResult {
                        errors: vec![format!("Team sync queue init failed: {e}")],
                        ..Default::default()
                    },
                    crate::cloud::PushScope::All,
                    None,
                )));
            }
            q
        }
        Err(e) => {
            if emit_output {
                let _ = report_team_push_error(cli, &format!("Could not open sync queue: {e}"));
            }
            return Ok(Some(SyncSummary::push(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open sync queue: {e}")],
                    ..Default::default()
                },
                crate::cloud::PushScope::All,
                None,
            )));
        }
    };

    let project_id = match crate::cloud::resolve_canonical_id_for_sync(cas_root) {
        Ok(id) => id,
        Err(e) => {
            if emit_output {
                let _ = report_team_push_error(cli, &e.to_string());
            }
            return Ok(Some(SyncSummary::push(
                &crate::cloud::SyncResult {
                    errors: vec![e.to_string()],
                    ..Default::default()
                },
                crate::cloud::PushScope::All,
                None,
            )));
        }
    };
    let syncer = crate::cloud::CloudSyncer::new_for_project(
        std::sync::Arc::new(queue),
        cloud_config.clone(),
        syncer_config,
        project_id,
        cas_root,
    );

    // `let _ =` on reporter calls: a formatter/IO error from the display
    // path must not propagate out and block the caller's pull step.
    match syncer.push_team(&team_id) {
        Ok(result) => {
            let summary = SyncSummary::push(&result, crate::cloud::PushScope::All, None);
            if emit_output {
                if result.errors.is_empty() {
                    let _ = report_team_push_result(cli, &team_id, &result);
                } else {
                    let _ = report_team_push_partial(cli, &team_id, &result);
                }
            }
            Ok(Some(summary))
        }
        Err(e) => {
            if emit_output {
                let _ = report_team_push_error(cli, &format!("Team push failed: {e}"));
            }
            Ok(Some(SyncSummary::push(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Team push failed: {e}")],
                    ..Default::default()
                },
                crate::cloud::PushScope::All,
                None,
            )))
        }
    }
}

fn report_team_push_result(
    cli: &Cli,
    team_id: &str,
    result: &crate::cloud::SyncResult,
) -> anyhow::Result<()> {
    if cli.json {
        println!("{}", team_push_json(team_id, result, &[]));
    } else {
        // `total_pushed()` sums all entity types — not just the four most
        // common kinds — so an otherwise quiet team push stays quiet unless
        // it actually moved data.
        if result.total_pushed() > 0 {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let summary = SyncSummary::push(result, crate::cloud::PushScope::All, None);
            render_sync_summary(&mut fmt, &summary, cli.verbose)?;
        }
    }
    Ok(())
}

/// Shared JSON shape for `report_team_push_{result,partial}` — consumers
/// see a consistent `{team_push: {...}}` object whether the push fully
/// succeeded or partially failed. `errors` is always present (empty for
/// full success), and every `pushed_*` count is always present.
fn team_push_json(
    team_id: &str,
    result: &crate::cloud::SyncResult,
    extra_errors: &[String],
) -> serde_json::Value {
    let mut errors = result.concise_errors();
    errors.extend(extra_errors.iter().cloned());
    serde_json::json!({
        "team_push": {
            "team_id": team_id,
            "pushed_entries": result.pushed_entries,
            "pushed_tasks": result.pushed_tasks,
            "pushed_rules": result.pushed_rules,
            "pushed_skills": result.pushed_skills,
            "pushed_sessions": result.pushed_sessions,
            "pushed_verifications": result.pushed_verifications,
            "pushed_events": result.pushed_events,
            "pushed_prompts": result.pushed_prompts,
            "pushed_file_changes": result.pushed_file_changes,
            "pushed_commit_links": result.pushed_commit_links,
            "pushed_agents": result.pushed_agents,
            "pushed_worktrees": result.pushed_worktrees,
            "conflicts_resolved": result.conflicts_resolved,
            "conflicts_resolved_local": result.conflicts_resolved_local,
            "conflicts_resolved_remote": result.conflicts_resolved_remote,
            "healed_task_dependencies_to_cloud": result.healed_task_dependencies_to_cloud,
            "healed_task_dependencies_from_cloud": result.healed_task_dependencies_from_cloud,
            "deleted_task_dependencies": result.deleted_task_dependencies,
            "skipped_task_dependencies_by_tombstone":
                result.skipped_task_dependencies_by_tombstone,
            "total_pushed": result.total_pushed(),
            "duration_ms": result.duration_ms,
            "errors": errors,
        }
    })
}

fn report_team_push_partial(
    cli: &Cli,
    team_id: &str,
    result: &crate::cloud::SyncResult,
) -> anyhow::Result<()> {
    if cli.json {
        // Same shape as the full-success path so JSON consumers can
        // always read pushed counts regardless of outcome.
        println!("{}", team_push_json(team_id, result, &[]));
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let summary = SyncSummary::push(result, crate::cloud::PushScope::All, None);
        render_sync_summary(&mut fmt, &summary, cli.verbose)?;
    }
    Ok(())
}

fn report_team_push_error(cli: &Cli, msg: &str) -> anyhow::Result<()> {
    if cli.json {
        // Empty SyncResult + the single fatal error as a string — keeps
        // shape consistent with success/partial paths.
        let empty = crate::cloud::SyncResult::default();
        println!(
            "{}",
            team_push_json("", &empty, std::slice::from_ref(&msg.to_string()))
        );
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let warning_color = fmt.theme().palette.status_warning;
        fmt.write_colored("  \u{26A0} ", warning_color)?;
        fmt.write_raw(msg)?;
        fmt.newline()?;
    }
    Ok(())
}
