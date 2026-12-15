//! Cloud sync commands for Cassy
//!
//! Enables syncing Cassy data with Cassy Cloud service.

use std::io;
use std::io::IsTerminal;
use std::path::Path;

use clap::{Args, Parser, Subcommand};

use crate::cli::Cli;
use crate::cloud::CloudConfig;
use crate::store::{
    open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
    open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
    open_task_store_local,
};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

mod knowledge;
pub(crate) mod pull_hooks;
mod purge;
mod queue;
mod status;
mod summary;
mod sync;
mod team;
mod unlink;

use purge::{execute_adopt_unknown, execute_purge_foreign};
use queue::{execute_conflicts, execute_queue};
use status::execute_status;
use summary::task_transition_summary;
use team::{execute_project_adopt_aliases, execute_projects, execute_team_memories};
use unlink::execute_unlink;

pub use purge::{
    PURGE_STALE_THRESHOLD_DAYS, PurgeDeleteSet, PurgeEntity, PurgeEvidence, PurgeForeignAnalysis,
    PurgeRefusal, PurgeRetainedTask, purge_analysis_for_report,
};
pub(crate) use purge::{doctor_purge_foreign, pending_content_pushes, remote_task_delete_command};
#[cfg(test)]
pub(crate) use queue::resolve_parked_retarget_conflict;
pub(crate) use status::{
    team_only_held_personal_rows, team_only_mismatch_line, unlinked_personal_backlog,
};
pub use summary::{SyncSummary, SyncSummaryKind};
pub(crate) use summary::render_sync_summary;
#[doc(hidden)]
pub use sync::{
    check_canonical_id_rehome, ensure_team_project_registration, execute_push, execute_sync,
    execute_team_push, execute_team_push_with_config,
};
#[cfg(test)]
pub(crate) use sync::execute_sync_with_output;
pub(crate) use sync::{execute_sync_with_summaries, print_backfill_notice};
#[doc(hidden)]
pub use team::{
    SlugResolution, execute_project, execute_team, execute_team_default_for_test,
    execute_team_show_for_test,
};
pub(crate) use team::{
    LoginTeamSelection, print_login_team_selection, select_cached_team_after_login,
};
use crate::cloud::CloudSyncerExt;

#[cfg(test)]
mod purge_foreign_safety_tests;
#[cfg(test)]
mod syncer_integration_tests;
#[cfg(test)]
mod team_cmd_tests;

#[derive(Subcommand)]
pub enum CloudCommands {
    /// Show cloud sync status
    Status,
    /// Show sync queue (pending changes)
    Queue(CloudQueueArgs),
    /// Inspect retained Cloud pull conflicts and resolve parked retargets
    Conflicts(CloudConflictsArgs),
    /// Push local data to cloud
    Push(CloudPushArgs),
    /// Pull data from cloud
    Pull(CloudPullArgs),
    /// Full sync (push then pull)
    Sync(CloudSyncArgs),
    /// Configure the active team for team-scoped sync operations
    #[command(subcommand)]
    Team(CloudTeamCommands),
    /// Configure the project canonical slug (overrides auto-derivation)
    Project(CloudProjectArgs),
    /// List team projects in cloud
    Projects(CloudProjectsArgs),
    /// Pull team memories for the current project
    TeamMemories(CloudTeamMemoriesArgs),
    /// Remove this project's local cloud link, optionally purging owned cloud rows
    Unlink(CloudUnlinkArgs),
    /// Remove foreign-project entities from local DB and re-pull
    PurgeForeign(CloudPurgeForeignArgs),
    /// Claim rows with unknown provenance as authored by this project
    AdoptUnknown(CloudAdoptUnknownArgs),
}

/// Subcommands for `cas cloud team`
#[derive(Subcommand)]
pub enum CloudTeamCommands {
    /// Set the user-level default team (resolves slug or UUID against cached memberships)
    ///
    /// Writes `default_team_id` to `~/.cas/cloud.json`. All projects without an
    /// explicit per-project team override (`cas cloud team set`) will use this
    /// default for team-scoped sync.
    ///
    /// Use `--personal` to revert to personal scope (clears the default).
    ///
    /// Requires cached team memberships — run `cas login` first if you see
    /// "team not found" errors.
    Default(CloudTeamDefaultArgs),
    /// Set the per-project team override by slug or UUID
    ///
    /// Writes `team_id` to `<project>/.cas/cloud.json`. Slugs are resolved
    /// against cached memberships from `~/.cas/cloud.json`.
    Set(CloudTeamSetArgs),
    /// Configure whether this project inherits the user-level team default
    #[command(subcommand)]
    Auto(CloudTeamAutoCommands),
    /// Show the currently configured team
    Show,
    /// Clear the configured team (no more team-scoped sync)
    Clear,
}

/// Arguments for `cas cloud team default`.
#[derive(Parser)]
pub struct CloudTeamDefaultArgs {
    /// Team slug or UUID to set as the user-level default.
    ///
    /// Resolved against the cached team memberships in `~/.cas/cloud.json`.
    /// Omit when using `--personal`.
    #[arg(required_unless_present = "personal")]
    pub slug_or_uuid: Option<String>,

    /// Clear the default team and revert to personal scope.
    #[arg(long, conflicts_with = "slug_or_uuid")]
    pub personal: bool,
}

#[derive(Parser)]
pub struct CloudTeamSetArgs {
    /// Team slug or UUID (e.g., petra-stella or 550e8400-e29b-41d4-a716-446655440000)
    pub id: Option<String>,

    /// cas-e1c7: which store to write when CAS_ROOT and this directory differ.
    #[command(flatten)]
    pub store: crate::cli::store_choice::StoreChoiceArgs,
}

/// Subcommands for `cas cloud team auto`.
#[derive(Subcommand)]
pub enum CloudTeamAutoCommands {
    /// Inherit the user-level default team for this project
    On,
    /// Disable team scope for this project, even if a team_id is configured
    Off,
    /// Clear the auto-promotion override
    Clear,
}

/// Subcommands for `cas cloud project` (cas-1ced).
///
/// Manual override for the project canonical slug used to scope cloud-sync
/// pushes/pulls. Normally `cas cloud team set` auto-derives the slug from
/// `.cas/config.toml` then from the git remote — use this subcommand when
/// auto-derivation fails (monorepo, custom layout, non-git checkout).
#[derive(Subcommand)]
pub enum CloudProjectCommands {
    /// Set the project canonical id (writes `.cas/config.toml [project] canonical_id`)
    Set(CloudProjectSetArgs),
    /// Rewrite local task origins that are aliases of this project's identity
    /// and enqueue canonical upserts for the next cloud sync.
    AdoptAliases,
}

/// Arguments for `cas cloud project`.
///
/// The alias-repair action is deliberately a flag so doctor can print one
/// copy/pasteable command that does not require a positional project id.
#[derive(Args)]
pub struct CloudProjectArgs {
    /// Rewrite local task origins that are aliases of this project's identity
    /// and enqueue canonical upserts for the next cloud sync.
    #[arg(long)]
    pub adopt_aliases: bool,

    /// Optional project subcommand (`set` or the legacy `adopt-aliases` form).
    #[command(subcommand)]
    pub command: Option<CloudProjectCommands>,
}

#[derive(Parser)]
pub struct CloudProjectSetArgs {
    /// Canonical project slug (e.g., `github.com/foo/bar`)
    pub canonical_id: String,

    /// cas-e1c7: which store to write when CAS_ROOT and this directory differ.
    #[command(flatten)]
    pub store: crate::cli::store_choice::StoreChoiceArgs,
}

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("expected a positive integer, got {value:?}"))?;
    if parsed == 0 {
        return Err("expected a positive integer, got 0".to_string());
    }
    Ok(parsed)
}

#[derive(Parser)]
pub struct CloudPushArgs {
    /// Push only entries
    #[arg(long, conflicts_with = "tasks_only")]
    pub entries_only: bool,

    /// Push only tasks
    #[arg(long, conflicts_with = "entries_only")]
    pub tasks_only: bool,

    /// Dry run (don't actually push)
    #[arg(long)]
    pub dry_run: bool,

    /// Stop after this many queue batches instead of draining the full backlog.
    #[arg(long, value_parser = parse_positive_usize)]
    pub max_batches: Option<usize>,

    /// Allow re-homing existing cloud entities to the current project slug.
    ///
    /// By default, `cas cloud push` refuses when the `project_canonical_id` has
    /// changed since the last push — a changed slug would silently move all
    /// existing cloud entities into the new bucket (defect D from the ozer
    /// cloud-sync bug report). Pass `--rehome` to explicitly confirm the
    /// operation. Only needed when you intentionally changed the project slug
    /// via `cas cloud project set`.
    #[arg(long)]
    pub rehome: bool,
}

#[derive(Parser)]
pub struct CloudPullArgs {
    /// Pull only entries
    #[arg(long)]
    pub entries_only: bool,

    /// Pull only tasks
    #[arg(long)]
    pub tasks_only: bool,

    /// Pull all data (ignore last sync time)
    #[arg(long)]
    pub full: bool,
}

#[derive(Parser)]
pub struct CloudSyncArgs {
    /// Dry run (don't actually sync)
    #[arg(long)]
    pub dry_run: bool,

    /// Ignore pull watermarks and re-pull all data.
    #[arg(long)]
    pub full: bool,

    /// Allow re-homing existing cloud entities (passed through to push).
    ///
    /// See `cas cloud push --rehome` for details.
    #[arg(long)]
    pub rehome: bool,

    /// Background sync (the hub's idle-store sweep): take this store's
    /// cloud-sync lease first, and exit 75 without syncing when another
    /// syncer holds it (cas-f1fb).
    #[arg(long, hide = true)]
    pub background: bool,
}

#[derive(Parser)]
pub struct CloudProjectsArgs {
    /// Team UUID override (defaults to the team configured via `cas cloud team set`)
    #[arg(long)]
    pub team: Option<String>,
}

#[derive(Parser)]
pub struct CloudTeamMemoriesArgs {
    /// Show what would be pulled without merging
    #[arg(long)]
    pub dry_run: bool,

    /// Ignore last sync timestamp, pull everything
    #[arg(long)]
    pub full: bool,
}

#[derive(Parser)]
pub struct CloudPurgeForeignArgs {
    /// Preview what would be purged without deleting
    #[arg(long)]
    pub dry_run: bool,

    /// Also delete rows whose origin and session cwd cannot establish an owner.
    #[arg(long)]
    pub include_unknown: bool,

    /// Proceed even when the cloud pull baseline is stale, missing or unreadable.
    /// Classifier hard stops for a task majority or proven rule cannot be
    /// overridden. Destructive — the refusal reason is still printed.
    #[arg(long)]
    pub force: bool,

    /// Allow a purge whose classified foreign tasks are a majority of local
    /// tasks. This lifts only the ratio guard and always requires --yes.
    #[arg(long)]
    pub allow_majority_foreign: bool,

    /// Confirm the explicit majority-foreign override.
    #[arg(long)]
    pub yes: bool,

    /// Age in days beyond which the last successful cloud pull is considered
    /// stale and the purge is refused without --force.
    #[arg(long, default_value_t = PURGE_STALE_THRESHOLD_DAYS)]
    pub stale_days: i64,
}

#[derive(Parser)]
pub struct CloudAdoptUnknownArgs {
    /// Preview rows that would be claimed without changing the database.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Parser)]
pub struct CloudUnlinkArgs {
    /// Also remove this project's entries, tasks, and knowledge rows from cloud.
    ///
    /// The remote purge is deliberately explicit. It uses only the existing
    /// per-owner DELETE endpoints and leaves the local database untouched.
    #[arg(long)]
    pub purge_remote: bool,

    /// Show the scoped remote rows that would be deleted without changing state.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Parser)]
#[command(group(clap::ArgGroup::new("purge").args(["purge_team_owned", "purge_pull_echoes"])))]
#[command(group(clap::ArgGroup::new("selected_action").args(["purge_team_owned", "purge_pull_echoes", "retry"])))]
pub struct CloudQueueArgs {
    #[command(subcommand)]
    pub command: Option<CloudQueueCommand>,
    /// Remove selected rejected personal copies with proven team delivery.
    /// Ownership rejection alone is not proof; unproven transport is retained.
    #[arg(long, conflicts_with_all = ["prune", "clear", "retry"])]
    pub purge_team_owned: bool,
    /// Remove selected personal upserts a pull staged as copies of the team's
    /// own rows (cas-abad). Reads the team snapshot; never changes task data.
    #[arg(long, conflicts_with_all = ["prune", "clear", "retry"])]
    pub purge_pull_echoes: bool,
    /// Preview IDs and eligibility without deleting queue rows.
    #[arg(long, requires = "purge")]
    pub dry_run: bool,
    /// Exact queue IDs to retry, or personal queue IDs to inspect or clean up.
    #[arg(long, value_delimiter = ',', requires = "selected_action")]
    pub ids: Vec<i64>,
    /// Show detailed list of queued items
    #[arg(long, short)]
    pub verbose: bool,

    /// Maximum items to show
    #[arg(long, default_value = "20")]
    pub limit: usize,

    /// Clear failed items older than N days
    #[arg(long)]
    pub prune: Option<i64>,

    /// Requeue all terminally failed items, preserving their last error.
    /// Combine with --ids to select items and --retry-reason to restrict
    /// diagnostics to a repaired server reason.
    #[arg(long, conflicts_with_all = ["prune", "clear"])]
    pub retry: bool,

    /// Requeue only terminal items whose diagnostic contains this reason.
    #[arg(long, alias = "reason", requires = "retry")]
    pub retry_reason: Option<String>,

    /// Clear all items from the queue
    #[arg(long)]
    pub clear: bool,
}

#[derive(Subcommand)]
pub enum CloudQueueCommand {
    /// Preview owned legacy personal rows eligible for team transport.
    /// No HTTP calls. Personal copies stay until itemized team delivery is proven.
    MigrateToTeam {
        /// Enqueue the previewed snapshots; requires cloud.team_only=true.
        #[arg(long)]
        apply: bool,
    },
    /// Inspect or quarantine task-sync intents whose revision evidence is ambiguous.
    TaskIntents {
        #[command(subcommand)]
        command: TaskSyncIntentCommand,
    },
}

#[derive(Subcommand)]
pub enum TaskSyncIntentCommand {
    /// List blocked intent evidence and prior resolution decisions.
    List,
    /// Stop replay of one still-ambiguous intent while retaining its evidence.
    Quarantine {
        /// Intent ID from `cas cloud queue task-intents list`.
        intent_id: i64,
        /// Why this intent is being quarantined for later manual reconciliation.
        #[arg(long)]
        reason: String,
    },
}

#[derive(Parser)]
pub struct CloudConflictsArgs {
    /// Maximum conflict rows to show
    #[arg(long, default_value = "20")]
    pub limit: usize,

    /// Delete retained rows older than N days
    #[arg(long)]
    pub prune: Option<i64>,

    /// Restore the peer park for an unchanged retargeted delivery by conflict ID
    #[arg(long, conflicts_with_all = ["prune", "keep_local"])]
    pub accept_peer: Option<i64>,

    /// Keep the local retargeted row by conflict ID
    #[arg(long, conflicts_with = "prune")]
    pub keep_local: Option<i64>,
}

fn project_ids_match(candidate: &str, current: &str) -> bool {
    crate::cloud::project_ids_match(candidate, current)
}

pub fn execute(cmd: &CloudCommands, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    match cmd {
        CloudCommands::Status => execute_status(cli, cas_root),
        CloudCommands::Queue(args) => execute_queue(args, cli, cas_root),
        CloudCommands::Conflicts(args) => execute_conflicts(args, cli, cas_root),
        CloudCommands::Push(args) => execute_push(args, cli, cas_root).map(|_| ()),
        CloudCommands::Pull(args) => require_complete_pull(&execute_pull(args, cli, cas_root)?),
        CloudCommands::Sync(args) => execute_sync(args, cli, cas_root),
        CloudCommands::Team(cmd) => execute_team(cmd, cli, cas_root),
        CloudCommands::Project(args) => {
            if args.adopt_aliases {
                execute_project_adopt_aliases(cli, cas_root)
            } else if let Some(cmd) = args.command.as_ref() {
                execute_project(cmd, cli, cas_root)
            } else {
                anyhow::bail!("`cas cloud project` requires a subcommand or --adopt-aliases")
            }
        }
        CloudCommands::Projects(args) => execute_projects(args, cli, cas_root),
        CloudCommands::TeamMemories(args) => execute_team_memories(args, cli, cas_root),
        CloudCommands::Unlink(args) => execute_unlink(args, cli, cas_root),
        CloudCommands::PurgeForeign(args) => execute_purge_foreign(args, cli, cas_root),
        CloudCommands::AdoptUnknown(args) => execute_adopt_unknown(args, cli, cas_root),
    }
}

fn execute_pull(args: &CloudPullArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<SyncSummary> {
    // The delegated implementation clears the `last_team_pull_at_` watermark
    // for `--full` and invokes `execute_team_pull` for standalone pulls too.
    execute_pull_with_output(args, cli, cas_root, true)
}

/// A pull that printed "Pull incomplete" must not exit 0: callers read the
/// exit code as "caught up" (cas-581f).
fn require_complete_pull(summary: &SyncSummary) -> anyhow::Result<()> {
    let errors = summary.errors.len() + summary.team_errors.len();
    anyhow::ensure!(errors == 0, "Pull incomplete: {errors} error(s)");
    Ok(())
}

fn print_pull_summary(summary: &SyncSummary, verbose: bool) -> io::Result<()> {
    if summary.errors.is_empty() && summary.team_errors.is_empty() {
        let mut out = io::stdout();
        render_sync_summary(&mut Formatter::stdout(&mut out, ActiveTheme::default()), summary, verbose)
    } else {
        let mut err = io::stderr();
        render_sync_summary(&mut Formatter::stderr(&mut err, ActiveTheme::default()), summary, verbose)
    }
}

fn execute_pull_with_output(
    args: &CloudPullArgs,
    cli: &Cli,
    cas_root: &Path,
    emit_output: bool,
) -> anyhow::Result<SyncSummary> {
    use std::sync::Arc;

    use crate::cloud::{CloudSyncer, CloudSyncerConfig, SyncQueue};

    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    config.validate_team_only().map_err(anyhow::Error::msg)?;
    if config.token.is_none() {
        anyhow::bail!("Not logged in. Run 'cas login' first");
    }
    if config.team_only {
        return execute_team_only_pull_with_output(args.full, cli, cas_root, emit_output);
    }

    // Stores synced by CloudSyncer::pull. cas-ed15 collapsed the unscoped
    // inline path through the scoped syncer for entries/tasks/rules/skills;
    // cas-bba4 re-adds the remaining 5 entity kinds (specs/events/prompts/
    // file_changes/commit_links) — also scoped — so `cas cloud pull` once
    // again imports the full set without re-introducing the leak.
    //
    // cas-7fbb: use *_local openers so pull apply does not re-enqueue into
    // SyncQueue (open_store wraps Syncing* when logged in → push↔pull loop).
    let store = open_store_local(cas_root)?;
    let task_store = open_task_store_local(cas_root)?;
    let rule_store = open_rule_store_local(cas_root)?;
    let skill_store = open_skill_store_local(cas_root)?;
    let spec_store = open_spec_store(cas_root)?;
    let event_store = open_event_store(cas_root)?;
    let prompt_store = open_prompt_store(cas_root)?;
    let file_change_store = open_file_change_store(cas_root)?;
    let commit_link_store = open_commit_link_store(cas_root)?;

    {
        use crate::ui::components::{Spinner, clear_inline, render_inline_view};

        let theme = ActiveTheme::default();
        let prev_lines = if emit_output && !cli.json && io::stdout().is_terminal() {
            let spinner = Spinner::new("Pulling from cloud...");
            render_inline_view(&spinner, &theme)?
        } else {
            0u16
        };

        // Construct the scoped syncer. Same pattern as `execute_sync` /
        // `execute_purge_foreign` (cli/cloud.rs:2106). `CloudSyncer::pull`
        // hard-fails when the supplied root has no canonical identity and always
        // appends `?project_id=<urlencoded>` to `/api/sync/pull`.
        let queue = SyncQueue::open(cas_root)?;
        queue.init()?;

        // --full: clear the watermark so the syncer issues a full (no `since=`)
        // pull. This preserves the prior `--full` semantics under the new path.
        //
        // When a team is also configured, clear the team-pull watermark too
        // for the CURRENT (team_id, project_id) scope (key format
        // `last_team_pull_at_{team_id}_{project_id}`, written by
        // `CloudSyncer::pull_team` after cas-53d5). Scope-isolation is
        // intentional: clearing only the active scope leaves watermarks for
        // other projects the user has worked on with this team intact, so
        // `cas cloud pull --full` in project P1 does NOT force a full
        // backfill on the next pull from project P2. Without project scope,
        // `--full` would either be half-broken (personal cleared, team
        // kept its old watermark) or over-broad (nukes every project's
        // team-pull watermark).
        let project_id = crate::cloud::resolve_canonical_id_for_sync(cas_root)
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        if args.full {
            queue.delete_metadata("last_pull_at")?;
            queue.delete_metadata("last_knowledge_pull_at")?;
            queue.delete_metadata("knowledge_empty_pull_streak")?;
            if let Some(team_id) = config.active_team_id() {
                queue.delete_metadata(&format!("last_team_pull_at_{team_id}_{project_id}"))?;
            }
        }

        let syncer = CloudSyncer::new_for_project(
            Arc::new(queue),
            // Clone: the outer `config` is reused after this scope to call
            // `execute_team_pull` (cas-6ec7 wire-up).
            config.clone(),
            CloudSyncerConfig::default(),
            project_id,
            cas_root,
        );

        let pull_result = syncer.pull(
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
            spec_store.as_ref(),
            event_store.as_ref(),
            prompt_store.as_ref(),
            file_change_store.as_ref(),
            commit_link_store.as_ref(),
        )?;

        // The `--entries-only` / `--tasks-only` flags previously gated the
        // client-side imports of those two kinds. CloudSyncer::pull does not
        // take filter arguments; preserving these as no-ops keeps the CLI
        // contract stable for callers that pass them. The flags will become
        // semantically meaningful again if syncer-level filtering is added.
        let _ = (args.entries_only, args.tasks_only);

        let entries_count = pull_result.pulled_entries;
        let tasks_count = pull_result.pulled_tasks;
        let rules_count = pull_result.pulled_rules;
        let skills_count = pull_result.pulled_skills;
        let specs_count = pull_result.pulled_specs;
        let events_count = pull_result.pulled_events;
        let prompts_count = pull_result.pulled_prompts;
        let file_changes_count = pull_result.pulled_file_changes;
        let commit_links_count = pull_result.pulled_commit_links;
        let mut summary = SyncSummary::pull(&pull_result, config.active_team_id().is_some());

        if prev_lines > 0 {
            clear_inline(prev_lines)?;
        }

        // Fold the team pull into the personal result before rendering so a
        // normal pull has one receipt rather than one personal and one team
        // line. JSON keeps its historical separate wrapper below.
        let team_output = emit_output && cli.json;
        if let Some(team_summary) =
            execute_team_pull_with_output(&config, cas_root, cli, team_output)?
        {
            summary.merge_team_summary(&team_summary);
        }

        if emit_output && cli.json {
            let mut output = serde_json::json!({
                    "status": "ok",
                    "entries": entries_count,
                    "tasks": tasks_count,
                    "rules": rules_count,
                    "skills": skills_count,
                    "specs": specs_count,
                    "events": events_count,
                    "prompts": prompts_count,
                    "file_changes": file_changes_count,
                    "commit_links": commit_links_count,
                    "conflicts_resolved": pull_result.conflicts_resolved,
                    "conflicts_resolved_local": pull_result.conflicts_resolved_local,
                    "conflicts_resolved_remote": pull_result.conflicts_resolved_remote,
                    "healed_task_dependencies_to_cloud":
                        pull_result.healed_task_dependencies_to_cloud,
                    "healed_task_dependencies_from_cloud":
                        pull_result.healed_task_dependencies_from_cloud,
                    "deleted_task_dependencies": pull_result.deleted_task_dependencies,
                    "skipped_task_dependencies_by_tombstone":
                        pull_result.skipped_task_dependencies_by_tombstone,
                    "errors": &pull_result.errors,
                    "memory_fold_conflicts": &pull_result.memory_fold_conflicts,
            });
            if !pull_result.task_status_transitions.is_empty() {
                output["task_status_transitions"] =
                    serde_json::to_value(&pull_result.task_status_transitions)?;
            }
            println!("{output}");
        } else if emit_output {
            print_pull_summary(&summary, cli.verbose)?;
        }

        // Return the display-ready result so callers such as `cas update` can
        // render the cloud column without scraping command output.
        return Ok(summary);
    }
}

/// The pull half of a team-linked sync (cas-421e): the team pull alone, with
/// no personal `/api/sync/pull` request. `--full` clears the same team and
/// knowledge watermarks [`execute_pull_with_output`] clears; the personal
/// `last_pull_at` is left alone because no personal pull runs.
fn execute_team_only_pull_with_output(
    full: bool,
    cli: &Cli,
    cas_root: &Path,
    emit_output: bool,
) -> anyhow::Result<SyncSummary> {
    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    if config.token.is_none() {
        anyhow::bail!("Not logged in. Run 'cas login' first");
    }
    if full {
        let queue = crate::cloud::SyncQueue::open(cas_root)?;
        queue.init()?;
        queue.delete_metadata("last_knowledge_pull_at")?;
        queue.delete_metadata("knowledge_empty_pull_streak")?;
        if let Some(team_id) = config.active_team_id() {
            let project_id = crate::cloud::resolve_canonical_id_for_sync(cas_root)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            queue.delete_metadata(&format!("last_team_pull_at_{team_id}_{project_id}"))?;
        }
    }

    let mut summary = SyncSummary::pull(&crate::cloud::SyncResult::default(), true);
    if let Some(team_summary) =
        execute_team_pull_with_output(&config, cas_root, cli, emit_output && cli.json)?
    {
        summary.merge_team_summary(&team_summary);
    }
    if emit_output && !cli.json {
        print_pull_summary(&summary, cli.verbose)?;
    }
    Ok(summary)
}

/// Pull team data into the local stores from `GET /api/teams/{uuid}/sync/pull`
/// when a team is configured. No-op when no active team.
///
/// Contract: always returns `Ok(())` — team-pull failures are reported via
/// `report_team_pull_*` and isolated from the surrounding sync so the
/// personal pull that ran just before stays, and any caller chained after
/// (e.g. `execute_sync` exit) still completes cleanly. Mirrors the isolation
/// contract of [`execute_team_push`].
///
/// Signature note: `pull_team` currently takes 4 stores (entries / tasks /
/// rules / skills) — NOT the full 9-store set that personal `pull` takes.
/// Per task cas-6ec7 spec, this helper preserves that parity. Extending
/// `pull_team` to specs / events / prompts / file_changes / commit_links is
/// a separate scope expansion.
///
/// `pub` so `cas-cli/tests/team_pull_wiring_test.rs` can exercise the helper
/// directly with a wiremock server, matching the precedent set by
/// `execute_team_push` for `team_sync_test.rs`. Not intended for external
/// (public-API) use.
#[doc(hidden)]
pub fn execute_team_pull(
    cloud_config: &CloudConfig,
    cas_root: &Path,
    cli: &Cli,
) -> anyhow::Result<()> {
    execute_team_pull_with_output(cloud_config, cas_root, cli, true).map(|_| ())
}

fn execute_team_pull_with_output(
    cloud_config: &CloudConfig,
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
                    "team sync queue init failed; team pull aborted",
                );
                // Isolation contract: reporter errors must not escape.
                if emit_output {
                    let _ =
                        report_team_pull_error(cli, &format!("Team sync queue init failed: {e}"));
                }
                return Ok(Some(SyncSummary::pull(
                    &crate::cloud::SyncResult {
                        errors: vec![format!("Team sync queue init failed: {e}")],
                        ..Default::default()
                    },
                    true,
                )));
            }
            q
        }
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Could not open sync queue: {e}"));
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open sync queue: {e}")],
                    ..Default::default()
                },
                true,
            )));
        }
    };

    // Stores synced by `pull_team`: entries / tasks / rules / skills (only).
    // Per cas-6ec7 spec, this is intentional parity with the current
    // `pull_team` signature — adding the remaining 5 entity kinds is a
    // separate scope expansion.
    //
    // cas-7fbb: *_local openers — pull must not re-enqueue pulled rows.
    let store = match open_store_local(cas_root) {
        Ok(s) => s,
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Could not open entry store: {e}"));
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open entry store: {e}")],
                    ..Default::default()
                },
                true,
            )));
        }
    };
    let task_store = match open_task_store_local(cas_root) {
        Ok(s) => s,
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Could not open task store: {e}"));
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open task store: {e}")],
                    ..Default::default()
                },
                true,
            )));
        }
    };
    let rule_store = match open_rule_store_local(cas_root) {
        Ok(s) => s,
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Could not open rule store: {e}"));
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open rule store: {e}")],
                    ..Default::default()
                },
                true,
            )));
        }
    };
    let skill_store = match open_skill_store_local(cas_root) {
        Ok(s) => s,
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Could not open skill store: {e}"));
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Could not open skill store: {e}")],
                    ..Default::default()
                },
                true,
            )));
        }
    };

    // cas-53d5: `pull_team` now takes the canonical project_id explicitly
    // so its watermark is scoped per (team_id, project_id). Resolve here at
    // the caller and bail with the same isolation contract if we can't —
    // pull_team would otherwise have failed at its old internal resolve.
    let project_id = match crate::cloud::resolve_canonical_id_for_sync(cas_root) {
        Ok(id) => id,
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &e.to_string());
            }
            return Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![e.to_string()],
                    ..Default::default()
                },
                true,
            )));
        }
    };
    let syncer = crate::cloud::CloudSyncer::new_for_project(
        std::sync::Arc::new(queue),
        cloud_config.clone(),
        crate::cloud::CloudSyncerConfig::default(),
        project_id.clone(),
        cas_root,
    );

    // `let _ =` on reporter calls: a formatter/IO error from the display
    // path must not propagate out and block subsequent caller steps.
    match syncer.pull_team(
        &team_id,
        &project_id,
        store.as_ref(),
        task_store.as_ref(),
        rule_store.as_ref(),
        skill_store.as_ref(),
    ) {
        Ok(result) => {
            let summary = SyncSummary::pull(&result, true);
            if emit_output {
                if result.errors.is_empty() {
                    let _ = report_team_pull_result(cli, &team_id, &result);
                } else {
                    let _ = report_team_pull_partial(cli, &team_id, &result);
                }
            }
            Ok(Some(summary))
        }
        Err(e) => {
            if emit_output {
                let _ = report_team_pull_error(cli, &format!("Team pull failed: {e}"));
            }
            Ok(Some(SyncSummary::pull(
                &crate::cloud::SyncResult {
                    errors: vec![format!("Team pull failed: {e}")],
                    ..Default::default()
                },
                true,
            )))
        }
    }
}

/// Shared JSON shape for `report_team_pull_{result,partial,error}` —
/// consumers see a consistent `{team_pull: {...}}` object regardless of
/// outcome. Mirrors `team_push_json`'s shape so JSON consumers can branch
/// on the wrapper key.
fn team_pull_json(
    team_id: &str,
    result: &crate::cloud::SyncResult,
    extra_errors: &[String],
) -> serde_json::Value {
    let mut errors = result.errors.clone();
    errors.extend(extra_errors.iter().cloned());
    let mut output = serde_json::json!({
        "team_pull": {
            "team_id": team_id,
            "pulled_entries": result.pulled_entries,
            "pulled_tasks": result.pulled_tasks,
            "pulled_rules": result.pulled_rules,
            "pulled_skills": result.pulled_skills,
            "memory_fold_conflicts": &result.memory_fold_conflicts,
            "conflicts_resolved": result.conflicts_resolved,
            "conflicts_resolved_local": result.conflicts_resolved_local,
            "conflicts_resolved_remote": result.conflicts_resolved_remote,
            "healed_task_dependencies_to_cloud": result.healed_task_dependencies_to_cloud,
            "healed_task_dependencies_from_cloud": result.healed_task_dependencies_from_cloud,
            "deleted_task_dependencies": result.deleted_task_dependencies,
            "skipped_task_dependencies_by_tombstone":
                result.skipped_task_dependencies_by_tombstone,
            "duration_ms": result.duration_ms,
            "errors": errors,
        }
    });
    if !result.task_status_transitions.is_empty() {
        output["team_pull"]["task_status_transitions"] =
            serde_json::to_value(&result.task_status_transitions).unwrap_or_default();
    }
    output
}

fn report_team_pull_result(
    cli: &Cli,
    team_id: &str,
    result: &crate::cloud::SyncResult,
) -> anyhow::Result<()> {
    if cli.json {
        println!("{}", team_pull_json(team_id, result, &[]));
    } else {
        // Suppress no-op output when nothing was pulled — keeps the human
        // sync log uncluttered for the steady-state case (matches the
        // `total_pushed() > 0` guard in `report_team_push_result`).
        let total = result.pulled_entries
            + result.pulled_tasks
            + result.pulled_rules
            + result.pulled_skills;
        if total > 0 {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let success_color = fmt.theme().palette.status_success;
            fmt.write_colored("  \u{2713} ", success_color)?;
            fmt.write_raw(&format!(
                "Team pull: {} entries, {} tasks, {} rules, {} skills ({} total)",
                result.pulled_entries,
                result.pulled_tasks,
                result.pulled_rules,
                result.pulled_skills,
                total,
            ))?;
            fmt.newline()?;
        }
        if let Some(summary) = task_transition_summary(result) {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.write_raw(&summary)?;
            fmt.newline()?;
        }
    }
    Ok(())
}

fn report_team_pull_partial(
    cli: &Cli,
    team_id: &str,
    result: &crate::cloud::SyncResult,
) -> anyhow::Result<()> {
    if cli.json {
        // Same shape as the full-success path so JSON consumers can always
        // read pulled counts regardless of outcome.
        println!("{}", team_pull_json(team_id, result, &[]));
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let warning_color = fmt.theme().palette.status_warning;
        fmt.write_colored("  \u{26A0} ", warning_color)?;
        fmt.write_raw(&format!(
            "Team pull encountered {} error(s); partial results applied",
            result.errors.len()
        ))?;
        fmt.newline()?;
        for err in &result.errors {
            fmt.write_muted("    - ")?;
            fmt.write_raw(err)?;
            fmt.newline()?;
        }
    }
    Ok(())
}

fn report_team_pull_error(cli: &Cli, msg: &str) -> anyhow::Result<()> {
    if cli.json {
        // Empty SyncResult + the single fatal error as a string — keeps
        // shape consistent with success/partial paths.
        let empty = crate::cloud::SyncResult::default();
        println!(
            "{}",
            team_pull_json("", &empty, std::slice::from_ref(&msg.to_string()))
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
