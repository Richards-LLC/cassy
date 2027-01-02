//! `cas cloud pull --dry-run`: compare local rows with Cloud, and write nothing.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::{CloudPullArgs, pull_config};
use crate::cli::Cli;
use crate::cloud::{
    CloudConfig, CloudSyncer, PullPreview, PullPreviewCopy, SyncQueue,
    resolve_canonical_id_for_sync,
};
use crate::store::open_read_only_stores;

pub(super) fn execute_pull_preview(
    args: &CloudPullArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let previews = preview_pull(args, cas_root)?;
    let errors: usize = previews.iter().map(|preview| preview.errors.len()).sum();
    if cli.json {
        println!("{}", report(args, &previews));
    } else {
        print!("{}", render(&previews));
    }
    anyhow::ensure!(errors == 0, "Pull preview incomplete: {errors} error(s)");
    Ok(())
}

pub(super) fn report(args: &CloudPullArgs, previews: &[PullPreview]) -> serde_json::Value {
    let complete = previews.iter().all(|preview| preview.errors.is_empty());
    serde_json::json!({
        "status": if complete { "ok" } else { "partial" },
        "dry_run": true,
        "full": args.full,
        "only": args.only(),
        "independent_snapshots": previews.len() > 1,
        "scopes": previews,
    })
}

/// One preview per request that the pull makes: personal, team, or both. Each
/// is compared with the rows here now, while a pull of both scopes compares the
/// team's rows with what the personal ones left.
pub(super) fn preview_pull(args: &CloudPullArgs, cas_root: &Path) -> anyhow::Result<Vec<PullPreview>> {
    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    config.validate_team_only().map_err(anyhow::Error::msg)?;
    if config.token.is_none() {
        anyhow::bail!("Not logged in. Run 'cas login' first");
    }
    let project_id = resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let team_id = config.active_team_id();
    let mut scopes = Vec::new();
    if !config.team_only {
        scopes.push(None);
    }
    scopes.extend(team_id.as_deref().map(Some));

    let stores = open_read_only_stores(cas_root)?;
    let mut syncer_config = pull_config(args);
    syncer_config.pull_full = args.full;
    let syncer = CloudSyncer::new_for_project(
        Arc::new(SyncQueue::open_for_preview(cas_root)?),
        config.clone(),
        syncer_config,
        project_id,
        cas_root,
    );
    scopes
        .into_iter()
        .map(|team_id| Ok(syncer.preview_pull(team_id, &stores)?))
        .collect()
}

pub(super) fn render(previews: &[PullPreview]) -> String {
    let mut out = String::new();
    if previews.len() > 1 {
        out.push_str(
            "Each scope below is an independent snapshot, compared with the rows here now.\n\
             A pull applies the personal rows first, so a row in both can end differently.\n",
        );
    }
    out.extend(previews.iter().map(render_scope));
    out
}

fn render_scope(preview: &PullPreview) -> String {
    use std::fmt::Write;

    let side = |copy: &PullPreviewCopy| {
        let mut parts = Vec::new();
        parts.extend(copy.status.clone());
        parts.extend(copy.updated_at.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
        parts.extend(copy.revision.map(|revision| format!("revision {revision}")));
        parts.join(", ")
    };
    let scope = match &preview.team_id {
        Some(team) => format!("team {team}"),
        None => "personal".to_owned(),
    };
    let range = match &preview.since {
        Some(since) => format!("changes since {since}"),
        None => "all rows".to_owned(),
    };
    let mut out = format!("Dry run, nothing was changed: {scope} pull, {range}\n");
    let mut totals = BTreeMap::new();
    for row in &preview.rows {
        *totals.entry(row.outcome).or_insert(0usize) += 1;
        let local = row.local.as_ref().map_or("none".to_owned(), side);
        let cloud = row.remote.as_ref().map_or("no such row returned".to_owned(), side);
        let _ = writeln!(out, "  {} {}: {} ({})", row.entity_type, row.entity_id, row.outcome.as_str(), row.reason);
        let _ = writeln!(out, "      local: {local}");
        let _ = writeln!(out, "      cloud: {cloud}");
        if !row.changed_fields.is_empty() {
            let _ = writeln!(out, "      differs: {}", row.changed_fields.join(", "));
        }
        if row.queued_edit {
            let _ = writeln!(out, "      a local change is waiting to be uploaded");
        }
        if row.notes_merged {
            let _ = writeln!(out, "      the notes of both sides are kept");
        }
    }
    let totals: Vec<String> =
        totals.iter().map(|(outcome, count)| format!("{count} {}", outcome.as_str())).collect();
    let totals = if totals.is_empty() { "no differences".to_owned() } else { totals.join(", ") };
    let _ = writeln!(out, "  Total: {totals}; {} unchanged", preview.unchanged);
    for error in &preview.errors {
        let _ = writeln!(out, "  Error: {error}");
    }
    out
}
