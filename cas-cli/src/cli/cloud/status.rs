//! Cloud status, pull watermarks, and held personal queue rows.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use crate::cli::Cli;
use crate::cloud::{CloudConfig, SyncQueue};
use crate::store::open_agent_store;
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::knowledge::local_knowledge_counts;
use super::summary::render_memory_fold_warning;

/// The pull watermark(s) `cas cloud status` reports (cas-25c1). A
/// team-linked checkout pulls in team scope only, so its personal
/// `last_pull_at` freezes at the last personal pull; reporting that alone
/// made every later team pull look like it never happened.
pub(crate) fn status_pull_watermarks(
    queue: &SyncQueue,
    team_id: Option<&str>,
    project_id: Option<&str>,
) -> anyhow::Result<Vec<(String, String)>> {
    let personal = queue
        .get_metadata("last_pull_at")?
        .unwrap_or_else(|| "never".to_string());
    let Some(team_id) = team_id else {
        return Ok(vec![("Last successful pull".to_string(), personal)]);
    };
    let team = match project_id {
        Some(project_id) => {
            queue.get_metadata(&pull_watermark_key(Some(team_id), project_id))?
        }
        None => None,
    }
    .unwrap_or_else(|| "never".to_string());
    Ok(vec![
        ("Last successful pull (team)".to_string(), team),
        (
            "Personal pull watermark".to_string(),
            format!("{personal} (team-linked: personal scope is not pulled)"),
        ),
    ])
}

/// The content pull scope used by sync, status and destructive purge safety.
/// A team-linked project's personal watermark is historical, not a fallback.
pub(super) fn pull_watermark_key(team_id: Option<&str>, project_id: &str) -> String {
    match team_id {
        Some(team) => format!("last_team_pull_at_{team}_{project_id}"),
        None => "last_pull_at".to_string(),
    }
}

/// [`status_pull_watermarks`] for this checkout's configured scope.
fn status_pull_watermarks_for(
    queue: &SyncQueue,
    config: &CloudConfig,
    cas_root: &Path,
) -> anyhow::Result<Vec<(String, String)>> {
    let team_id = config.active_team_id();
    let project_id = team_id
        .as_ref()
        .and_then(|_| crate::cloud::resolve_canonical_id_for_sync(cas_root).ok());
    status_pull_watermarks(queue, team_id.as_deref(), project_id.as_deref())
}

/// The team-only mismatch warning (cas-25c1): the cloud rejected personal
/// rows as `team_owned_project` while this checkout still has
/// `cloud.team_only` off, so it keeps queueing rows the cloud will refuse.
pub(crate) fn team_only_mismatch_line(queue: &SyncQueue, team_only: bool) -> Option<String> {
    if team_only {
        return None;
    }
    let rejected = queue.team_owned_personal_rejection_count().ok()?;
    (rejected > 0).then(|| {
        format!(
            "Team-only mismatch: cloud.team_only is off but {rejected} personal row(s) were rejected as team_owned_project; {}",
            crate::cloud::push_reason_hint("team_owned_project")
        )
    })
}

pub(crate) fn team_only_held_personal_rows(cas_root: &Path) -> Option<usize> {
    let config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    let team = config.active_team_id()?;
    let project = crate::cloud::resolve_canonical_id_for_sync(cas_root).ok()?;
    let queue = SyncQueue::open_read_only(cas_root).ok()?;
    queue.migratable_personal_row_count(&team, &project).ok()
}

/// Local queue facts, independent of credentials and migration eligibility.
/// An inherited team is not an explicit project link; inspection never links it.
#[derive(serde::Serialize)]
pub(crate) struct UnlinkedPersonalBacklog {
    pub count: usize,
    pub oldest_created_at: Option<String>,
    pub oldest_age_secs: Option<i64>,
    pub next_step: &'static str,
}

impl UnlinkedPersonalBacklog {
    pub(crate) fn notice(&self) -> String {
        let age = self.oldest_age_secs.map_or_else(
            || "unknown".to_string(),
            |secs| format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        );
        format!(
            "{} row(s) in personal backlog awaiting team link; oldest age {age}. {}",
            self.count, self.next_step
        )
    }
}

pub(crate) fn unlinked_personal_backlog(cas_root: &Path) -> Option<UnlinkedPersonalBacklog> {
    let config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    if config.team_id.is_some() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        cas_root.join("cas.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ).ok()?;
    let (count, oldest_created_at): (i64, Option<String>) = conn.query_row(
        "SELECT COUNT(*), MIN(created_at) FROM sync_queue WHERE team_id = ''",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()?;
    if count == 0 {
        return None;
    }
    let oldest_age_secs = oldest_created_at.as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|created| (chrono::Utc::now() - created.with_timezone(&chrono::Utc)).num_seconds().max(0));
    Some(UnlinkedPersonalBacklog {
        count: count as usize,
        oldest_created_at,
        oldest_age_secs,
        next_step: "For team delivery, run `cas cloud team set <team>`, then review `cas cloud queue migrate-to-team`. Apply only after explicitly declaring the project team-only with `cas config set cloud.team_only true`: `cas cloud queue migrate-to-team --apply`, then `cas cloud sync`.",
    })
}

pub(super) fn execute_status(cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    let personal_backlog = unlinked_personal_backlog(cas_root);
    let held = config
        .team_only
        .then(|| team_only_held_personal_rows(cas_root))
        .flatten();
    let unauthored_skipped = crate::cloud::SyncQueue::open(cas_root)
        .ok()
        .and_then(|queue| queue.unauthored_skipped_count().ok())
        .unwrap_or(0);

    let memory_fold_conflicts = SyncQueue::open_read_only(cas_root)
        .and_then(|queue| queue.memory_fold_conflict_ids())
        .unwrap_or_default();

    if config.token.is_none() {
        if cli.json {
            println!(
                "{}",
                serde_json::json!({
                    "status": "not_logged_in", "team_only": config.team_only,
                    "personal_rows_held_team_only": held,
                    "personal_backlog_awaiting_team_link": personal_backlog,
                    "unauthored_skipped": unauthored_skipped,
                    "memory_fold_conflicts": memory_fold_conflicts
                })
            );
        } else {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let warning_color = fmt.theme().palette.status_warning;
            fmt.write_colored("  \u{25CF} ", warning_color)?;
            fmt.write_raw("Not logged in to Cassy Cloud")?;
            fmt.newline()?;
            if let Some(count) = held {
                fmt.write_raw(&format!("  {count} migratable personal rows held (team_only)"))?;
                fmt.newline()?;
            }
            if let Some(backlog) = &personal_backlog {
                fmt.write_raw(&format!("  {}", backlog.notice()))?;
                fmt.newline()?;
            }
            fmt.write_raw("  Run ")?;
            fmt.write_accent("cas login")?;
            fmt.write_raw(" to authenticate")?;
            fmt.newline()?;
            fmt.write_raw(&format!(
                "  Team-only: {}",
                if config.team_only { "on" } else { "off" }
            ))?;
            fmt.newline()?;
            fmt.write_raw(&format!(
                "  Local rows skipped (not authored here): {unauthored_skipped}"
            ))?;
            fmt.newline()?;
            if !memory_fold_conflicts.is_empty() {
                render_memory_fold_warning(&mut fmt, memory_fold_conflicts.len())?;
            }
        }
        return Ok(());
    }

    {
        let status_url = format!("{}/api/sync/status", config.endpoint);
        let token = config.token.as_ref().unwrap();

        match ureq::get(&status_url)
            .set("Authorization", &format!("Bearer {token}"))
            .call()
        {
            Ok(resp) => {
                let body: serde_json::Value = resp.into_json()?;

                if cli.json {
                    let mut body = body.clone();
                    body["team_only"] = serde_json::json!(config.team_only);
                    body["personal_backlog_awaiting_team_link"] = serde_json::json!(personal_backlog);
                    body["unauthored_skipped"] = serde_json::json!(unauthored_skipped);
                    body["memory_fold_conflicts"] = serde_json::json!(memory_fold_conflicts);
                    if let Some(count) = held {
                        body["personal_rows_held_team_only"] = serde_json::json!(count);
                    }
                    if let Ok(queue) = SyncQueue::open_read_only(cas_root) {
                        if !config.team_only
                            && let Ok(rejected) = queue.team_owned_personal_rejection_count()
                        {
                            body["team_owned_rejections_team_only_off"] =
                                serde_json::json!(rejected);
                        }
                        if let Ok(watermarks) =
                            status_pull_watermarks_for(&queue, &config, cas_root)
                        {
                            body["pull_watermarks"] = serde_json::json!(
                                watermarks.into_iter().collect::<BTreeMap<_, _>>()
                            );
                        }
                    }
                    if let (Some(obj), Some(counts)) =
                        (body.as_object_mut(), local_knowledge_counts(cas_root))
                    {
                        obj.insert(
                            "local_knowledge_pages".to_string(),
                            serde_json::json!(counts.pages),
                        );
                        obj.insert(
                            "local_knowledge_pages_pending_embedding".to_string(),
                            serde_json::json!(counts.pending_embedding),
                        );
                    }
                    println!("{}", serde_json::to_string(&body)?);
                } else {
                    let theme = ActiveTheme::default();
                    let mut out = io::stdout();
                    let mut fmt = Formatter::stdout(&mut out, theme);
                    let success_color = fmt.theme().palette.status_success;
                    let warning_color = fmt.theme().palette.status_warning;

                    fmt.newline()?;
                    fmt.write_colored("  \u{25CF} ", success_color)?;
                    fmt.write_raw("Cassy Cloud")?;
                    fmt.newline()?;
                    fmt.newline()?;

                    if let Some(email) = &config.email {
                        fmt.write_muted("  Email:  ")?;
                        fmt.write_raw(email)?;
                        fmt.newline()?;
                    }
                    fmt.write_muted("  Server: ")?;
                    fmt.write_raw(&config.endpoint)?;
                    fmt.newline()?;
                    fmt.write_muted("  Team-only: ")?;
                    fmt.write_raw(if config.team_only { "on" } else { "off" })?;
                    fmt.newline()?;
                    fmt.write_raw(&format!(
                        "  Local rows skipped (not authored here): {unauthored_skipped}"
                    ))?;
                    fmt.newline()?;
                    if let Some(count) = held {
                        fmt.write_raw(&format!("  {count} migratable personal rows held (team_only)"))?;
                        fmt.newline()?;
                    }
                    if let Some(backlog) = &personal_backlog {
                        fmt.write_raw(&format!("  {}", backlog.notice()))?;
                        fmt.newline()?;
                    }

                    if !memory_fold_conflicts.is_empty() {
                        render_memory_fold_warning(&mut fmt, memory_fold_conflicts.len())?;
                    }

                    let active_team = config.active_team_id();
                    fmt.write_muted("  Team:   ")?;
                    if let Some(team_id) = active_team.as_deref() {
                        let slug = config
                            .teams
                            .iter()
                            .find(|team| team.id == team_id)
                            .map(|team| team.slug.as_str())
                            .or(config.team_slug.as_deref())
                            .unwrap_or("configured-team");
                        fmt.write_raw(&format!("{slug} ({team_id})"))?;
                    } else {
                        fmt.write_raw("personal only (no team configured)")?;
                    }
                    fmt.newline()?;
                    let daemon_live = open_agent_store(cas_root)
                        .ok()
                        .and_then(|store| store.is_daemon_active(60).ok())
                        .unwrap_or(false);
                    fmt.write_muted("  Embedded daemon/cas serve: ")?;
                    fmt.write_raw(if daemon_live {
                        "running"
                    } else {
                        "not running"
                    })?;
                    fmt.newline()?;

                    if let Some(state) = body.get("sync_state") {
                        fmt.newline()?;
                        fmt.write_muted("  Entries: ")?;
                        fmt.write_raw(
                            &state
                                .get("entry_count")
                                .unwrap_or(&serde_json::json!(0))
                                .to_string(),
                        )?;
                        fmt.newline()?;
                        fmt.write_muted("  Tasks:  ")?;
                        fmt.write_raw(
                            &state
                                .get("task_count")
                                .unwrap_or(&serde_json::json!(0))
                                .to_string(),
                        )?;
                        fmt.newline()?;
                    }

                    // Local distilled knowledge (T5). Counted locally on
                    // purpose: the local store is the source of truth for
                    // project knowledge, so this line stays truthful even
                    // when the server has never seen a page.
                    if let Some(counts) = local_knowledge_counts(cas_root) {
                        fmt.write_muted("  Knowledge: ")?;
                        fmt.write_raw(&format!("{} pages", counts.pages))?;
                        if counts.pending_embedding > 0 {
                            fmt.write_muted(&format!(
                                " ({} awaiting embedding)",
                                counts.pending_embedding
                            ))?;
                        }
                        fmt.newline()?;
                    }

                    // Show local queue stats
                    if let Ok(queue) = crate::cloud::SyncQueue::open(cas_root) {
                        if queue.init().is_ok() {
                            if let Ok(stats) = queue.stats(5) {
                                fmt.write_muted("  Queue (all scopes):  ")?;
                                fmt.write_raw(&format!(
                                    "{} pending, {} failed",
                                    stats.pending, stats.failed
                                ))?;
                                fmt.newline()?;
                                for (label, value) in
                                    status_pull_watermarks_for(&queue, &config, cas_root)?
                                {
                                    fmt.write_muted(&format!("  {label}: "))?;
                                    fmt.write_raw(&value)?;
                                    fmt.newline()?;
                                }
                                if let Some(line) =
                                    team_only_mismatch_line(&queue, config.team_only)
                                {
                                    fmt.write_colored("  \u{25CF} ", warning_color)?;
                                    fmt.write_raw(&line)?;
                                    fmt.newline()?;
                                }
                                if stats.total > 0 {
                                    fmt.newline()?;
                                    fmt.write_colored("  \u{25CF} ", warning_color)?;
                                    fmt.write_raw("Sync Queue (all scopes)")?;
                                    fmt.newline()?;
                                    fmt.write_raw(&format!(
                                        "    {} pending, {} failed",
                                        stats.pending, stats.failed
                                    ))?;
                                    fmt.newline()?;
                                    fmt.write_raw("    Run ")?;
                                    fmt.write_accent("cas cloud queue")?;
                                    fmt.write_raw(" for details")?;
                                    fmt.newline()?;
                                }
                            }
                        }
                    }
                    fmt.newline()?;
                }
            }
            Err(ureq::Error::Status(401, _)) => {
                if cli.json {
                    println!("{}", serde_json::json!({
                        "status": "error", "message": "Invalid token",
                        "personal_backlog_awaiting_team_link": personal_backlog,
                    }));
                } else {
                    let theme = ActiveTheme::default();
                    let mut err = io::stderr();
                    let mut fmt = Formatter::stderr(&mut err, theme);
                    let error_color = fmt.theme().palette.status_error;
                    fmt.write_colored("  \u{2717} ", error_color)?;
                    fmt.write_raw("Session expired")?;
                    fmt.newline()?;
                    fmt.write_raw("  Run ")?;
                    fmt.write_accent("cas login")?;
                    fmt.write_raw(" to re-authenticate")?;
                    fmt.newline()?;
                    if let Some(backlog) = &personal_backlog {
                        fmt.write_raw(&format!("  {}", backlog.notice()))?;
                        fmt.newline()?;
                    }
                }
            }
            Err(e) => {
                let notice = personal_backlog.as_ref()
                    .map(|backlog| format!("\n{}", backlog.notice()))
                    .unwrap_or_default();
                anyhow::bail!("Failed to connect: {e}{notice}");
            }
        }
    }

    Ok(())
}
