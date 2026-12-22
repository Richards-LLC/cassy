//! Discovery, registration, and refresh of local project stores.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;

use super::builtin_sync::{sync_claude_files, sync_user_builtins};
use super::{
    PhaseTimings, ProjectPhase, ProjectRefreshReceipt, RefreshFailed, RefreshReport, SkippedProject,
    SweepTiming, UpdateArgs, bindings, capture_phase_documents, discovery_probe, findings, live,
    pool, project_refresh_receipt_json, render_project_refresh_summary,
    replay_retired_config_notices, run_schema_migrations, sweep_timing_line, with_first_launch_ms,
    write_refresh_receipt,
};
use crate::cli::Cli;
use crate::cli::cloud::{
    CloudSyncArgs, SyncSummary, execute_sync_with_summaries, render_sync_summary,
};
use crate::cli::factory::reexec;
use crate::cli::hub::HubRestartOutcome;
use crate::cloud::{CloudConfig, FetchTeamsOutcome, fetch_and_cache_teams, maybe_adopt_team_scope};
use crate::hybrid_search::{LegacyRepairLimits, LegacyRepairOutcome, repair_legacy_index_bounded};
use crate::migration::check_migrations;
use crate::store::known_repos::Registration;
use crate::store::open_store;
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

/// An automatic update must not hang indefinitely behind a pre-update daemon.
/// The repair primitive itself also bounds lock acquisition, but this outer
/// deadline closes the reader-acquisition race described in legacy_index.rs.
const UPDATE_REPAIR_BUDGET: Duration = Duration::from_secs(20);

/// Add an existing project to the host registry.
///
/// The escape hatch for a project the scan cannot reach — one outside `$HOME`
/// and outside `CAS_PROJECT_ROOTS`, or nested deeper than [`MAX_SCAN_DEPTH`].
/// Registration is what stops the project from depending on the scan at all.
pub(super) fn register_project(path: &Path, cli: &Cli) -> anyhow::Result<()> {
    let project = canonical_path(path);
    let outcome = register_in_host_registry(&project)?;

    if cli.json {
        println!("{}", registration_receipt(&project, &outcome));
    } else {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
        match &outcome {
            Registration::Registered => fmt.success(&format!(
                "Registered {} — future `cas update` runs refresh it",
                project.display()
            ))?,
            Registration::SkippedScratch { root } => fmt.warning(&format!(
                "Not registered: {} is under scratch root {}",
                project.display(),
                root.display()
            ))?,
        }
    }
    Ok(())
}

pub(super) fn register_in_host_registry(project: &Path) -> anyhow::Result<Registration> {
    if !project.join(".cas").is_dir() {
        anyhow::bail!(
            "{} is not a Cassy project (no .cas directory) — run `cas init` there first",
            project.display()
        );
    }
    crate::store::known_repos::ensure_host_schema()
        .context("could not open the host known-repo registry")?;
    crate::store::known_repos::register_repo_strict(project)
        .with_context(|| format!("could not register {}", project.display()))
}

/// `registered` is the project path when a row was written and null when the
/// registry skipped it, in which case `scratch_root` names why.
pub(super) fn registration_receipt(project: &Path, outcome: &Registration) -> serde_json::Value {
    match outcome {
        Registration::Registered => {
            serde_json::json!({ "registered": project, "store": project.join(".cas") })
        }
        Registration::SkippedScratch { root } => serde_json::json!({
            "registered": null,
            "project": project,
            "scratch_root": root,
        }),
    }
}

/// Implement the post-update host sweep natively. The old contrib helper
/// spawned `cas update --schema-only` and `cas update --sync` once per path;
/// doing it in-process avoids source-checkout-only behavior and lets cloud
/// phases operate on explicit project roots rather than the updater's cwd.
pub(super) fn refresh_all_projects(
    args: &UpdateArgs,
    cli: &Cli,
    current_cas_root: Option<&Path>,
    hub_transport_error: Option<&str>,
    hub_restart: Option<&HubRestartOutcome>,
    first_launch_ms: Option<u64>,
) -> anyhow::Result<RefreshReport> {
    refresh_all_projects_with_user_refresh(
        args,
        cli,
        current_cas_root,
        hub_transport_error,
        hub_restart,
        first_launch_ms,
        || refresh_user_level_store(args, cli),
    )
}

/// A project's first refresh steps. A running session's daemon needs only
/// these to re-exec, so they can run ahead of the rest of the sweep.
struct ProjectHead {
    retired_toml: crate::config::ConfigRetirement,
    migration: ProjectPhase,
    output: String,
    docs: Vec<serde_json::Value>,
    upkeep_notes: Vec<String>,
    /// What the head took, whenever it ran: the receipt's migration time.
    elapsed: Duration,
}

fn refresh_project_head(args: &UpdateArgs, cli: &Cli, cas_root: &Path) -> ProjectHead {
    let started = Instant::now();
    // Remove ignored TOML before migrations and managed-file readers load
    // config. Ownership/discovery is unchanged; never initialize a store.
    let retired_toml = crate::config::retire_config(cas_root, args.dry_run);
    let mut upkeep_notes = Vec::new();
    let (migration, output, docs) = capture_phase_documents(cli, || {
        let phase = run_project_phase("migration", args.dry_run, || {
            run_schema_migrations(args, cli, Some(cas_root))
        });
        // The schema phase skips its closure during a dry run. Compute
        // upkeep's preview too, while retaining the schema failure gate.
        let phase = if phase.failed() {
            phase
        } else {
            match crate::config::refresh_upkeep(
                cas_root, env!("CARGO_PKG_VERSION"), false, args.dry_run,
            ) {
                Ok(notes) => {
                    if args.dry_run && !cli.json && !notes.is_empty() {
                        println!("[DRY RUN] migration and docs upkeep:");
                        for note in &notes {
                            for line in findings::wrap(note, 72, false).0 {
                                println!("  {line}");
                            }
                        }
                    }
                    upkeep_notes = notes;
                    phase
                }
                Err(error) => ProjectPhase::Failed(format!("migration: {error:#}")),
            }
        };
        name_store_lock_holders(phase, cas_root)
    });
    ProjectHead { retired_toml, migration, output, docs, upkeep_notes, elapsed: started.elapsed() }
}

pub(super) fn refresh_all_projects_with_user_refresh(
    args: &UpdateArgs,
    cli: &Cli,
    current_cas_root: Option<&Path>,
    hub_transport_error: Option<&str>,
    hub_restart: Option<&HubRestartOutcome>,
    first_launch_ms: Option<u64>,
    user_refresh: impl FnOnce() -> ProjectPhase,
) -> anyhow::Result<RefreshReport> {
    let _notices =
        crate::config::RetiredNoticeScope::begin(replay_retired_config_notices, cli.verbose);
    let started_at = Instant::now();

    // Account registrations must converge before project proxies choose their
    // bearer. Keep this phase advisory and run it once for the whole update.
    live::set_activity("user-level store");
    let mut user_retired_toml = Vec::new();
    let mut user_roots = BTreeSet::new();
    for root in [user_level_store_root(), crate::config::global_cas_dir()]
        .into_iter()
        .flatten()
    {
        let root = root.canonicalize().unwrap_or(root);
        if user_roots.insert(root.clone()) {
            user_retired_toml.push(crate::config::retire_config(&root, args.dry_run));
        }
    }
    let (mut user_level, user_details, user_documents) =
        capture_phase_documents(cli, user_refresh);
    for maintenance in &user_retired_toml {
        let label = dirs::home_dir()
            .and_then(|home| {
                maintenance
                    .path
                    .strip_prefix(home)
                    .ok()
                    .map(|path| format!("~/{}", path.display()))
            })
            .unwrap_or_else(|| maintenance.path.display().to_string());
        user_level = with_config_retirement(user_level, maintenance, &label);
        // Failure is represented too: its cause/remedy is now in the phase.
        if let Some(root) = maintenance.path.parent() {
            crate::config::represented_retired_config(root);
        }
    }

    // cas-bacf: a running session's daemon needs only its own store migrated to
    // re-exec. Do that before the host-wide discovery and the project loop,
    // which on prowl took minutes; the loop reuses each result.
    let mut live_daemons = (hub_restart.is_some() && !args.dry_run && args.render_fixture.is_none())
        .then(reexec::LiveDaemonUpdate::new);
    let mut early: BTreeMap<PathBuf, ProjectHead> = BTreeMap::new();
    if args.post_swap && let Some(daemons) = &mut live_daemons {
        live::set_activity("running sessions");
        daemons.before_project_discovery(|store| {
            if !store.is_dir() {
                return false;
            }
            let key = store.canonicalize().unwrap_or_else(|_| store.to_path_buf());
            let head = early
                .entry(key)
                .or_insert_with(|| refresh_project_head(args, cli, store));
            !head.migration.failed()
        });
        crate::timings::update_mark("daemon_reload");
    }

    live::set_activity("finding projects");
    let discovery_started = Instant::now();
    let mut discovery = discover_local_projects(current_cas_root);
    for project in std::mem::take(&mut discovery.projects) {
        if discovery.git_projects.contains(&project) {
            discovery.projects.push(project);
        } else {
            discovery.skipped_unregistered.push(SkippedProject {
                project,
                reason: "not a Git project root".into(),
            });
        }
    }
    let discovery_time = discovery_started.elapsed();

    // One lifecycle pass and runtime/socket inventory for this whole invocation,
    // including every project and every channel. Dry-run never reaps records.
    let runtime_inventory = crate::coordination::binding_repair::RuntimeSnapshot::capture(!args.dry_run);
    let names = findings::display_names(discovery.projects.iter().map(PathBuf::as_path));
    let total = discovery.projects.len();
    let projects_started = Instant::now();

    // cas-c738: refresh several projects at once, each in a worker process of
    // its own, because a phase captures the whole process's output. A project
    // whose head already ran ahead of the sweep (a running session's daemon is
    // waiting on it) is refreshed here, first, and so is every project when
    // the host runs one at a time.
    let store_key = |project: &Path| {
        let cas_root = project.join(".cas");
        cas_root.canonicalize().unwrap_or(cas_root)
    };
    let jobs = refresh_jobs(args);
    let workers = (jobs > 1).then(|| pool::Workers::start(args, cli)).flatten();
    let (pooled, local): (Vec<usize>, Vec<usize>) = (0..total).partition(|&index| {
        workers.is_some() && !early.contains_key(&store_key(&discovery.projects[index]))
    });
    let (pooled, local) = if pooled.len() > 1 {
        (pooled, local)
    } else {
        (Vec::new(), (0..total).collect())
    };

    let mut slots: Vec<Option<ProjectRefreshReceipt>> = (0..total).map(|_| None).collect();
    let mut finish = |index: usize, mut receipt: ProjectRefreshReceipt| {
        let project = &discovery.projects[index];
        let cas_root = project.join(".cas");
        crate::config::represented_retired_config(&cas_root);

        // Registration is what makes discovery converge: a project the scan had
        // to find this time is in the registry for every later run, and for
        // every other Cassy entry point that reads it.
        receipt.unregistered = discovery.unregistered.contains(project);
        if receipt.unregistered && !args.dry_run && !receipt.migration.failed() {
            crate::store::known_repos::register_repo(project);
        }

        // The post-swap child runs the new binary. Old MCP processes cannot
        // notify on their own; emit one durable notice after migration.
        if args.post_swap && !args.dry_run && !receipt.migration.failed() {
            if let Err(error) = crate::factory_binary_skew::notify_after_install(
                &cas_root, env!("CARGO_PKG_VERSION"),
            ) {
                tracing::warn!(project = %project.display(), %error, "factory binary skew notice unavailable");
            }
        }

        if let Some(live) = &mut live_daemons
            && !receipt.failed()
        {
            live.after_project(&cas_root);
        }
        slots[index] = Some(receipt);
    };

    for &index in &local {
        live::set_activity(format!("{} of {total} · {}", index + 1, names[index]));
        let project = discovery.projects[index].clone();
        let head = early.remove(&store_key(&project));
        let name = names[index].clone();
        let busy = move || live::set_database_busy(&name);
        finish(index, refresh_project_phases(args, cli, project, head, &runtime_inventory, busy));
    }

    let mut worker_runs = 0;
    if let Some(workers) = &workers
        && !pooled.is_empty()
    {
        let fell_back = pool::run_with_fallback(
            pooled.len(),
            jobs,
            |job| {
                let index = pooled[job];
                live::set_activity(format!("{} of {total} · {}", index + 1, names[index]));
                workers.refresh(index, &discovery.projects[index], || {
                    live::set_database_busy(&names[index]);
                })
            },
            |job, why| {
                let index = pooled[job];
                tracing::warn!(
                    project = %discovery.projects[index].display(),
                    %why,
                    "refresh worker failed; refreshing the project in this process"
                );
                let project = discovery.projects[index].clone();
                let name = names[index].clone();
                let busy = move || live::set_database_busy(&name);
                (
                    refresh_project_phases(args, cli, project, None, &runtime_inventory, busy),
                    Vec::new(),
                )
            },
            |job, (receipt, diagnostics)| {
                if cli.json {
                    let _ = io::stderr().write_all(&diagnostics);
                }
                finish(pooled[job], receipt);
            },
        );
        worker_runs = pooled.len() - fell_back;
    }

    let receipts: Vec<ProjectRefreshReceipt> = slots.into_iter().flatten().collect();
    let sweep_timing = SweepTiming {
        discovery: discovery_time,
        projects: projects_started.elapsed(),
        jobs: if pooled.is_empty() { 1 } else { jobs.min(pooled.len()) },
        workers: worker_runs,
    };

    finish_project_refresh(
        args,
        cli,
        RefreshResults {
            receipts,
            user_level,
            user_details,
            user_documents,
            user_retired_toml,
            skipped_unregistered: discovery.skipped_unregistered,
            daemon_outcomes: live_daemons.map(|live| live.finish()).unwrap_or_default(),
            sweep_timing,
        },
        hub_transport_error,
        hub_restart,
        first_launch_ms,
        started_at,
    )
}

/// How many projects the sweep refreshes at once: `CAS_UPDATE_JOBS`, else up
/// to four. A unit-test binary cannot launch itself as `cas`, and a dry run
/// writes nothing worth overlapping, so both stay serial.
fn refresh_jobs(args: &UpdateArgs) -> usize {
    if cfg!(test) || args.dry_run {
        return 1;
    }
    pool::pool_width(
        std::env::var("CAS_UPDATE_JOBS").ok().as_deref(),
        std::thread::available_parallelism().map_or(1, usize::from),
    )
}

/// Time elapsed since `since`, which restarts for the next phase.
fn lap(since: &mut Instant) -> Duration {
    let took = since.elapsed();
    *since = Instant::now();
    took
}

/// One project's refresh: every phase in order, each independent of the
/// others' failure. The sweep runs it in its own process, or inside a
/// `--refresh-project` worker, and both build the same receipt. What follows a
/// project (registration, notices, a running session's re-exec) is the
/// sweep's, so `unregistered` is left for it to set. `database_busy` runs once
/// if the cloud pull waits for another process's write.
fn refresh_project_phases(
    args: &UpdateArgs,
    cli: &Cli,
    project: PathBuf,
    head: Option<ProjectHead>,
    runtime_inventory: &crate::coordination::binding_repair::RuntimeSnapshot,
    database_busy: impl FnOnce() + 'static,
) -> ProjectRefreshReceipt {
    let cas_root = project.join(".cas");
    let mut details = String::new();
    let mut documents: Vec<(&'static str, Vec<serde_json::Value>)> = Vec::new();
    let mut timings = PhaseTimings::default();
    // Run each phase independently. A malformed database must be visible
    // in the receipt, but must not leave another project stale.
    let ProjectHead { retired_toml, migration, output, docs, upkeep_notes, elapsed } =
        head.unwrap_or_else(|| refresh_project_head(args, cli, &cas_root));
    timings.migration = elapsed;
    details.push_str(&output);
    documents.push(("migration", docs));
    if !upkeep_notes.is_empty() {
        documents.push(("docs_upkeep", vec![serde_json::json!({"changes": upkeep_notes})]));
    }
    let mut phase_details = vec![(migration.is_ok(), output)];

    // cas-91a3 / cas-3af4: every later phase reads this project's store
    // with the current schema (rules.origin_project, operator_authority,
    // ...). A store the migration phase could not bring current fails
    // those reads with "no such column", which buried the one actionable
    // cause. Skip them, each naming the same reason.
    let schema_gate = (!args.dry_run)
        .then(|| store_schema_gate(&cas_root, &migration))
        .flatten();
    let (search_index, skills, membership, cloud) = if let Some(reason) = &schema_gate {
        let skipped = || ProjectPhase::Skipped(reason.clone());
        // One message, not four: a failed migration already says why
        // (and who holds the store); otherwise the first skipped phase
        // carries the reason and the rest stay quiet in the details.
        for index in 0..4 {
            phase_details.push((migration.failed() || index > 0, String::new()));
        }
        (skipped(), skipped(), skipped(), skipped())
    } else {
        let mut since = Instant::now();
        let (search_index, output, docs) = capture_phase_documents(cli, || {
            repair_project_search_index(&cas_root, args.dry_run, cli)
        });
        timings.search_index = lap(&mut since);
        details.push_str(&output);
        documents.push(("search_index", docs));
        phase_details.push((search_index.is_ok(), output));
        let (skills, output, docs) = capture_phase_documents(cli, || {
            refresh_project_files(cli, &cas_root, args.dry_run)
        });
        timings.skills = lap(&mut since);
        details.push_str(&output);
        documents.push(("skills", docs));
        phase_details.push((skills.is_ok(), output));
        let (membership, output, docs) = capture_phase_documents(cli, || {
            refresh_project_membership(&cas_root, args.dry_run)
        });
        timings.membership = lap(&mut since);
        details.push_str(&output);
        documents.push(("membership", docs));
        phase_details.push((membership.is_ok(), output));
        let ((cloud, _summaries), output, docs) = capture_phase_documents(cli, || {
            let _notice = cas_store::wait_budget::on_long_wait(database_busy);
            sync_project_cloud(&cas_root, args.dry_run, cli)
        });
        details.push_str(&output);
        documents.push(("cloud_sync", docs));
        // cas-9021: Slack channel bindings ride the cloud row; a project
        // with nothing to reconcile keeps today's receipt shape.
        let (bindings, binding_output, binding_docs) = capture_phase_documents(cli, || {
            bindings::reconcile_project_bindings(&cas_root, args.dry_run, cli.json, runtime_inventory)
        });
        timings.cloud = lap(&mut since);
        let mut output = output;
        let cloud = match bindings {
            Some(bindings) => {
                details.push_str(&binding_output);
                output.push_str(&binding_output);
                documents.push(("binding_reconciliation", binding_docs));
                with_binding_reconciliation(cloud, bindings)
            }
            None => cloud,
        };
        phase_details.push((cloud.is_ok(), output));
        (search_index, skills, membership, cloud)
    };
    let skills = with_config_retirement(skills, &retired_toml, ".cas/config.toml");

    ProjectRefreshReceipt {
        project,
        unregistered: false,
        retired_toml: Some(retired_toml),
        migration,
        search_index,
        skills,
        membership,
        cloud,
        details,
        phase_details,
        documents,
        timings,
    }
}

/// `cas update --refresh-project`: refresh the one project a host-wide sweep
/// handed this process, and leave its receipt where the sweep reads it. The
/// sweep owns everything shared: the runtime scan's lifecycle pass, the
/// registry and any running session.
pub(super) fn run_project_worker(
    args: &UpdateArgs,
    cli: &Cli,
    project: &Path,
    receipt_file: &Path,
) -> anyhow::Result<()> {
    let _notices = crate::config::RetiredNoticeScope::begin(|_, _| {}, false);
    let inventory = crate::coordination::binding_repair::RuntimeSnapshot::capture(false);
    let busy_file = super::pool::busy_file(receipt_file);
    let busy = move || {
        let _ = std::fs::write(busy_file, "");
    };
    let receipt = refresh_project_phases(args, cli, project.to_path_buf(), None, &inventory, busy);
    crate::config::represented_retired_config(&project.join(".cas"));
    let bytes = serde_json::to_vec(&receipt).context("could not encode the project receipt")?;
    std::fs::write(receipt_file, bytes)
        .with_context(|| format!("could not write project receipt {}", receipt_file.display()))
}

/// cas-9021: the cloud row carries binding reconciliation. A cloud problem
/// keeps its own cause; otherwise a binding warning becomes the row's cause.
fn with_binding_reconciliation(cloud: ProjectPhase, bindings: ProjectPhase) -> ProjectPhase {
    match (cloud, bindings) {
        (ProjectPhase::Ok(cloud), ProjectPhase::Ok(bindings)) => {
            ProjectPhase::Ok(format!("{cloud}; {bindings}"))
        }
        (
            ProjectPhase::Ok(_) | ProjectPhase::Planned(_),
            bindings @ (ProjectPhase::Warning(_) | ProjectPhase::Failed(_)),
        ) => bindings,
        (ProjectPhase::Planned(cloud), ProjectPhase::Planned(bindings)) => {
            ProjectPhase::Planned(format!("{cloud}; {bindings}"))
        }
        (cloud, _) => cloud,
    }
}

/// Keep an existing phase failure and its remedy when maintenance also fails.
/// Successful repair counts belong to the aggregate receipt, not another
/// file's failure prose. Keep unrelated failures and their remedies.
fn with_config_retirement(
    phase: ProjectPhase,
    maintenance: &crate::config::ConfigRetirement,
    label: &str,
) -> ProjectPhase {
    let detail = match maintenance.status {
        "planned" if !phase.failed() => format!(
            "{} retired TOML entries would be removed",
            maintenance.removed.len()
        ),
        "failed" => format!(
            "{label}: {}; check `{label}` and rerun `cas update`",
            maintenance.error.as_deref().unwrap_or("cleanup failed"),
        ),
        _ => return phase,
    };
    let detail = if maintenance.status == "failed" && phase.is_ok() {
        detail
    } else {
        format!("{}; {detail}", phase.detail())
    };
    if phase.failed() || maintenance.status == "failed" {
        ProjectPhase::Failed(detail)
    } else {
        match phase {
            ProjectPhase::Warning(_) => ProjectPhase::Warning(detail),
            ProjectPhase::Skipped(_) => ProjectPhase::Skipped(detail),
            ProjectPhase::Planned(_) => ProjectPhase::Planned(detail),
            _ => ProjectPhase::Ok(detail),
        }
    }
}

/// Everything one sweep learned, before any of it is printed.
pub(super) struct RefreshResults {
    pub(super) receipts: Vec<ProjectRefreshReceipt>,
    pub(super) user_level: ProjectPhase,
    pub(super) user_details: String,
    /// `--json`: what the user-level phase printed, nested into the receipt.
    pub(super) user_documents: Vec<serde_json::Value>,
    pub(super) user_retired_toml: Vec<crate::config::ConfigRetirement>,
    pub(super) skipped_unregistered: Vec<SkippedProject>,
    /// Factory session re-execs, one per running session (cas-e1e9).
    pub(super) daemon_outcomes: Vec<reexec::UpdateOutcome>,
    pub(super) sweep_timing: SweepTiming,
}

/// Report a finished sweep: the summary (or the JSON receipt), the receipt
/// file, and the exit verdict. Shared by the real sweep and the review replay.
pub(super) fn finish_project_refresh(
    args: &UpdateArgs,
    cli: &Cli,
    results: RefreshResults,
    hub_transport_error: Option<&str>,
    hub_restart: Option<&HubRestartOutcome>,
    first_launch_ms: Option<u64>,
    started_at: Instant,
) -> anyhow::Result<RefreshReport> {
    let RefreshResults {
        receipts,
        user_level,
        user_details,
        user_documents,
        user_retired_toml,
        skipped_unregistered,
        daemon_outcomes,
        sweep_timing,
    } = results;

    if !cli.json {
        for outcome in &daemon_outcomes {
            println!("Factory {}: {}{}", outcome.session, outcome.status,
                outcome.error.as_ref().map(|error| format!(" — {error}")).unwrap_or_default());
        }
    }

    let mut config_cleanup = findings::ConfigCleanup::default();
    for maintenance in receipts
        .iter()
        .filter_map(|r| r.retired_toml.as_ref())
        .chain(&user_retired_toml)
    {
        config_cleanup.include(maintenance);
    }

    let failed_count = receipts.iter().filter(|receipt| receipt.failed()).count()
        + usize::from(user_level.failed());
    let mut receipt = with_first_launch_ms(
        project_refresh_receipt_json(
            &receipts,
            &user_level,
            &skipped_unregistered,
            hub_transport_error,
            hub_restart,
        ),
        first_launch_ms,
    );
    if sweep_timing.jobs > 0 {
        receipt["timing"] = serde_json::json!({
            "discovery_seconds": sweep_timing.discovery.as_secs_f64(),
            "projects_seconds": sweep_timing.projects.as_secs_f64(),
            "serial_equivalent_seconds": receipts
                .iter()
                .map(|receipt| receipt.timings.total())
                .sum::<Duration>()
                .as_secs_f64(),
            "jobs": sweep_timing.jobs,
            "worker_projects": sweep_timing.workers,
        });
    }
    receipt["daemon_reexec"] = serde_json::to_value(&daemon_outcomes)?;
    receipt["daemon_reexec_status"] = serde_json::json!(if daemon_outcomes.iter().any(|outcome| outcome.error.is_some()) { "partial" } else { "complete" });
    // cas-be05: what the user-level phase printed, by kind.
    if !user_documents.is_empty() {
        let (migration, builtins): (Vec<_>, Vec<_>) = user_documents
            .into_iter()
            .partition(|document| document.get("schema_status").is_some());
        receipt["user_level_store"]["phase_documents"] =
            serde_json::json!({ "migration": migration, "builtins": builtins });
    }
    if !user_retired_toml.is_empty() {
        receipt["user_level_store"]["retired_toml"] = serde_json::to_value(&user_retired_toml)?;
    }
    if receipts.iter().any(|r| r.retired_toml.is_some()) || !user_retired_toml.is_empty() {
        receipt["config_maintenance"] = serde_json::to_value(&config_cleanup)?;
    }
    if let Some(path) = &args.refresh_receipt {
        write_refresh_receipt(path, &receipt)?;
    }
    // The human result is drawn after the phase line, so it is kept as data.
    let (sweep, verbose_summary) = if cli.json {
        (None, String::new())
    } else {
        (
            Some({
                let mut sweep = findings::collect(
                    &receipts,
                    &user_level,
                    &skipped_unregistered,
                    hub_restart,
                    hub_transport_error,
                );
                sweep.config = config_cleanup;
                sweep
            }),
            // A dry run's plan is its result, so it keeps its table.
            if cli.verbose || args.dry_run {
                let mut summary = render_project_refresh_summary(
                    &receipts,
                    &user_level,
                    &user_details,
                    &skipped_unregistered,
                    cli.verbose,
                );
                if cli.verbose {
                    summary.push_str(&sweep_timing_line(&sweep_timing, &receipts));
                }
                summary
            } else {
                String::new()
            },
        )
    };
    let report = RefreshReport {
        json_receipt: cli.json.then(|| receipt.clone()),
        project_count: receipts.len(),
        failed_count,
        failed_projects: receipts.iter().filter(|receipt| receipt.failed()).count(),
        user_level_failed: user_level.failed(),
        warned_count: receipts
            .iter()
            .filter(|receipt| !receipt.failed() && receipt.warned())
            .count(),
        skipped_unregistered: skipped_unregistered.len(),
        elapsed: started_at.elapsed(),
        sweep,
        verbose_summary,
    };
    if failed_count > 0 {
        return Err(RefreshFailed(report).into());
    }
    Ok(report)
}

/// Refresh the user-level store (`~/.cas`) as its own phase.
///
/// Before cas-9d5c the all-projects sweep distributed user-level builtins but
/// never ran migrations on `~/.cas`, so the host store drifted behind every
/// project on the machine while the receipt reported a clean run. It is
/// deliberately not a project: it is never counted in the project totals and
/// never appears in the project table.
pub(super) fn refresh_user_level_store(args: &UpdateArgs, cli: &Cli) -> ProjectPhase {
    refresh_user_level_store_with_builtins(args, cli, || sync_user_builtins(cli))
}

pub(super) fn refresh_user_level_store_with_builtins(
    args: &UpdateArgs,
    cli: &Cli,
    builtins: impl FnOnce() -> anyhow::Result<()>,
) -> ProjectPhase {
    let Some(cas_root) = user_level_store_root() else {
        return ProjectPhase::Skipped("no home directory".to_string());
    };
    if args.dry_run {
        return ProjectPhase::Planned(format!("migrate {} and sync builtins", cas_root.display()));
    }

    if !cas_root.join("cas.db").is_file() {
        return match builtins() {
            Ok(()) => ProjectPhase::Ok(format!(
                "builtins only — no store at {}",
                cas_root.display()
            )),
            Err(error) => ProjectPhase::Failed(error.to_string()),
        };
    }
    let migration = run_project_phase("user-level migration", false, || {
        run_schema_migrations(args, cli, Some(&cas_root))
    });
    if migration.failed() {
        return migration;
    }
    match builtins() {
        Ok(()) => ProjectPhase::Ok(format!(
            "migrated {} and synced builtins",
            cas_root.display()
        )),
        Err(error) => ProjectPhase::Failed(error.to_string()),
    }
}

/// Repair the pre-cas-bc42 Tantivy root as part of the native update walk.
///
/// Search repair is deliberately advisory: a held lock, malformed legacy
/// index, or unavailable project store must be visible to the operator but
/// must not prevent the remaining update phases or other projects from being
/// refreshed. The cheap metadata check avoids opening a project store on the
/// common no-stray-root path.
fn repair_project_search_index(cas_root: &Path, dry_run: bool, cli: &Cli) -> ProjectPhase {
    let legacy_dir = cas_root.join("index");
    let has_legacy_root = legacy_dir.join("meta.json").is_file();
    let has_resumable_sweep = legacy_dir.join(".managed.json").is_file();

    let phase = if dry_run {
        ProjectPhase::Planned("legacy-root repair".to_string())
    } else if !has_legacy_root && !has_resumable_sweep {
        ProjectPhase::Ok("no stray root".to_string())
    } else {
        match open_store(cas_root) {
            Err(error) => {
                ProjectPhase::Warning(format!("could not open project store for repair: {error}"))
            }
            Ok(store) => match repair_legacy_index_bounded(
                cas_root,
                store,
                LegacyRepairLimits::default(),
                UPDATE_REPAIR_BUDGET,
            ) {
                Ok(LegacyRepairOutcome::NoLegacyRoot) => {
                    ProjectPhase::Ok("no stray root".to_string())
                }
                Ok(LegacyRepairOutcome::Busy { reason }) => ProjectPhase::Warning(format!(
                    "busy, will retry in the daemon cycle ({reason})"
                )),
                Ok(LegacyRepairOutcome::Repaired(repair)) => {
                    let mut detail = format!(
                        "repaired {} stranded memories ({} re-queued)",
                        repair.legacy_documents, repair.requeued_entries
                    );
                    if !repair.errors.is_empty() {
                        detail.push_str(&format!(
                            "; {} memory(s) remain queued for retry",
                            repair.errors.len()
                        ));
                    }
                    if !repair.unswept_files.is_empty() {
                        detail.push_str(&format!(
                            "; {} legacy file(s) remain for the next sweep",
                            repair.unswept_files.len()
                        ));
                    }
                    if !repair.retired_non_entry_documents.is_empty() {
                        detail.push_str(&format!(
                            "; retired non-memory documents: {}",
                            repair
                                .retired_non_entry_documents
                                .iter()
                                .map(|(kind, count)| format!("{count} {kind}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    if repair.errors.is_empty()
                        && repair.unswept_files.is_empty()
                        && repair.retired_non_entry_documents.is_empty()
                    {
                        ProjectPhase::Ok(detail)
                    } else {
                        ProjectPhase::Warning(detail)
                    }
                }
                Err(error) => ProjectPhase::Warning(format!("repair failed: {error}")),
            },
        }
    };

    if !cli.json {
        let (status, detail) = match &phase {
            ProjectPhase::Ok(detail) => ("OK", detail),
            ProjectPhase::Planned(detail) => ("DRY RUN", detail),
            ProjectPhase::Warning(detail) => ("WARN", detail),
            ProjectPhase::Skipped(detail) => ("SKIP", detail),
            ProjectPhase::Failed(detail) => ("FAIL", detail),
        };
        println!("    [{status}] search index: {detail}");
    }

    phase
}

/// Why a project's later refresh phases must not read its store, or `None`
/// when the store's schema is current (cas-91a3, cas-3af4).
pub(super) fn store_schema_gate(cas_root: &Path, migration: &ProjectPhase) -> Option<String> {
    if migration.failed() {
        return Some("schema not current: the migration phase failed (see migr)".to_string());
    }
    if !cas_root.join("cas.db").exists() {
        return None;
    }
    match check_migrations(cas_root) {
        Ok(status) if status.pending.is_empty() => None,
        Ok(status) => Some(format!(
            "schema not current: v{} of v{}, {} migration(s) pending; rerun `cas update` in {}",
            status.current_version,
            status.latest_version,
            status.pending.len(),
            cas_root.parent().unwrap_or(cas_root).display()
        )),
        Err(error) => Some(format!("schema not readable: {error}")),
    }
}

/// A migration refused by SQLite's write lock names the processes holding the
/// store open and what to do, as the hub machine-lock message does (cas-91a3).
pub(super) fn name_store_lock_holders(phase: ProjectPhase, cas_root: &Path) -> ProjectPhase {
    let ProjectPhase::Failed(detail) = phase else {
        return phase;
    };
    if !is_store_lock_error(&detail) {
        return ProjectPhase::Failed(detail);
    }
    ProjectPhase::Failed(format!(
        "{detail}; {}",
        store_lock_remedy(cas_root, &store_lock_holders(cas_root))
    ))
}

pub(super) fn is_store_lock_error(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    detail.contains("database is locked") || detail.contains("database table is locked")
}

fn store_lock_holders(cas_root: &Path) -> Vec<crate::hub::HubLockHolder> {
    let mut holders = Vec::new();
    for name in ["cas.db", "cas.db-wal", "cas.db-shm"] {
        let path = cas_root.join(name);
        let path = path.canonicalize().unwrap_or(path);
        holders.extend(crate::hub::processes_holding_file(&path));
    }
    holders.sort_by_key(|holder| holder.pid);
    holders.dedup_by_key(|holder| holder.pid);
    holders
}

pub(super) fn store_lock_remedy(cas_root: &Path, holders: &[crate::hub::HubLockHolder]) -> String {
    let project = cas_root.parent().unwrap_or(cas_root).display();
    let named = holders
        .iter()
        .map(|holder| match holder.command.as_deref() {
            Some(command) => format!("pid {} ({command})", holder.pid),
            None => format!("pid {}", holder.pid),
        })
        .collect::<Vec<_>>();
    if named.is_empty() {
        format!(
            "another process holds its write lock; stop the Cassy sessions in {project} and rerun `cas update`"
        )
    } else {
        format!(
            "store held open by {}; stop the Cassy sessions in {project} and rerun `cas update`",
            named.join(", ")
        )
    }
}

fn run_project_phase(
    name: &str,
    dry_run: bool,
    operation: impl FnOnce() -> anyhow::Result<()>,
) -> ProjectPhase {
    if dry_run {
        return ProjectPhase::Planned(name.to_string());
    }
    match operation() {
        Ok(()) => ProjectPhase::Ok(name.to_string()),
        Err(error) => ProjectPhase::Failed(format!("{name}: {error:#}")),
    }
}

// Deliberate staging remains inspectable; an attempted commit failure is an error.
pub(super) fn check_managed_commit(report: crate::cli::project_files::Report) -> anyhow::Result<()> {
    if let Some(error) = report.commit_error {
        // Main owns the one final error. Leave room for its widest mark;
        // preserve full Git stderr and hook paths in the JSON report.
        let (lines, shortened) = findings::wrap(&error, 80 - "[ERROR] ".len(), false);
        let mut message = lines.join("\n  ");
        if shortened {
            message.push_str("\n  Full details: cas update --sync --json");
        }
        anyhow::bail!(message);
    }
    Ok(())
}

// Preserve the managed-file verdict through the compact sweep. In particular,
// a skipped writer must never become an OK skills phase with its warning hidden.
pub(super) fn refresh_project_files(cli: &Cli, cas_root: &Path, dry_run: bool) -> ProjectPhase {
    if dry_run {
        return ProjectPhase::Planned("skills".into());
    }
    match sync_claude_files(cli, Some(cas_root)) {
        Err(error) => ProjectPhase::Failed(format!("skills: {error:#}")),
        Ok(report) if report.commit_error.is_some() => {
            ProjectPhase::Failed(report.commit_error.unwrap())
        }
        Ok(report) if !report.conflicts.is_empty() => ProjectPhase::Warning(format!(
            "skills synced; {} conflicting managed file(s) preserved ({}); run `cas update --sync --json`",
            report.conflicts.len(),
            report.conflicts.join(", ")
        )),
        Ok(report) if report.commit_warning.is_some() => {
            let warning = report.commit_warning.unwrap();
            ProjectPhase::Warning(if report.outcome == "deferred" {
                format!("managed files deferred; {warning}")
            } else {
                warning
            })
        }
        Ok(report) if report.outcome == "staged" => {
            ProjectPhase::Warning("managed changes staged; commit pending".into())
        }
        Ok(report) if report.outcome == "committed" => ProjectPhase::Warning(
            "managed commit is local-only; push to origin and open a PR".into()
        ),
        Ok(report) => ProjectPhase::Ok(format!("skills; managed files {}", report.outcome)),
    }
}

/// Refresh the user-level membership cache and resolve the project scope
/// without changing an explicit project team selection or canonical project
/// pin. `maybe_adopt_team_scope` already carries that precedence contract.
pub(super) fn refresh_project_membership(cas_root: &Path, dry_run: bool) -> ProjectPhase {
    if !cas_root.join("cloud.json").exists() {
        return ProjectPhase::Skipped("not cloud-linked".to_string());
    }

    let user = match CloudConfig::load_user() {
        Ok(config) => config,
        Err(error) => return ProjectPhase::Failed(format!("could not read login: {error}")),
    };
    let project = match CloudConfig::load_from_cas_dir(cas_root) {
        Ok(config) => config,
        Err(error) => {
            return ProjectPhase::Failed(format!("could not read project cloud config: {error}"));
        }
    };
    let token = user.token.as_deref().or(project.token.as_deref());
    let Some(token) = token else {
        return ProjectPhase::Skipped("not logged in — run cas login".to_string());
    };

    if dry_run {
        return ProjectPhase::Planned("refresh memberships and validate selected team".to_string());
    }

    match fetch_and_cache_teams(&project.endpoint, token) {
        FetchTeamsOutcome::Updated { team_count } => match maybe_adopt_team_scope(cas_root) {
            Ok(adoption) => ProjectPhase::Ok(format!(
                "refreshed {team_count} membership(s); {}",
                adoption_summary(&adoption)
            )),
            Err(error) => ProjectPhase::Failed(format!(
                "memberships refreshed but project scope could not be validated: {error}"
            )),
        },
        FetchTeamsOutcome::Empty => ProjectPhase::Ok(
            "no team selected — run cas cloud team set if this project should use team scope"
                .to_string(),
        ),
        FetchTeamsOutcome::AuthFailed => {
            ProjectPhase::Failed("credentials rejected — run cas login".to_string())
        }
        FetchTeamsOutcome::NetworkError(error) => {
            ProjectPhase::Failed(format!("membership refresh failed: {error}"))
        }
    }
}

fn adoption_summary(adoption: &crate::cloud::TeamScopeAdoption) -> &'static str {
    match adoption {
        crate::cloud::TeamScopeAdoption::Adopted(_) => "adopted team scope",
        crate::cloud::TeamScopeAdoption::AlreadyScoped { .. } => "already scoped",
        crate::cloud::TeamScopeAdoption::OptedOut => "opted out",
        crate::cloud::TeamScopeAdoption::NotLoggedIn => "not logged in",
        crate::cloud::TeamScopeAdoption::NoResolvableTeam { .. } => "no resolvable team",
    }
}

pub(super) fn sync_project_cloud(
    cas_root: &Path,
    dry_run: bool,
    cli: &Cli,
) -> (ProjectPhase, Vec<SyncSummary>) {
    if !cas_root.join("cloud.json").exists() {
        return (
            ProjectPhase::Skipped("not cloud-linked".to_string()),
            Vec::new(),
        );
    }
    let config = match CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root) {
        Ok(config) => config,
        Err(error) => {
            return (
                ProjectPhase::Failed(format!("could not read cloud config: {error}")),
                Vec::new(),
            );
        }
    };
    if !config.is_logged_in() {
        return (
            ProjectPhase::Skipped("not logged in — run cas login".to_string()),
            Vec::new(),
        );
    }
    if dry_run {
        return (ProjectPhase::Planned("cloud sync".to_string()), Vec::new());
    }
    match execute_sync_with_summaries(
        &CloudSyncArgs {
            dry_run: false,
            full: false,
            rehome: false,
            background: false,
        },
        cli,
        cas_root,
    ) {
        Ok(summaries) => {
            let phase = cloud_phase_from_summaries(&summaries);
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
            if let Err(error) = summaries
                .iter()
                .try_for_each(|summary| render_sync_summary(&mut fmt, summary, cli.verbose))
            {
                return (
                    ProjectPhase::Failed(format!("could not render cloud summary: {error}")),
                    summaries,
                );
            }
            (phase, summaries)
        }
        Err(error) => (
            ProjectPhase::Failed(format!("cloud sync: {error:#}")),
            Vec::new(),
        ),
    }
}

fn cloud_phase_from_summaries(summaries: &[SyncSummary]) -> ProjectPhase {
    // A pulled row that was not saved fails the refresh, as it fails
    // `cas cloud sync`. Unsent local rows stay queued, so they only warn.
    for summary in summaries.iter().filter(|summary| summary.is_pull()) {
        if let Err(error) = crate::cli::cloud::require_complete_pull(summary) {
            let first = summary.errors.iter().chain(&summary.team_errors).next();
            return ProjectPhase::Failed(format!(
                "cloud sync: {error}; first: {}",
                first.map_or("", String::as_str)
            ));
        }
    }
    let failed = summaries.iter().any(|summary| {
        !summary.errors.is_empty()
            || summary.failed > 0
            || summary.pending > 0
            || summary.team_backlog_pending > 0
            || summary.team_backlog_failed > 0
    });
    let mut parts = Vec::new();
    for summary in summaries {
        if summary.is_push() {
            let pushed = summary.counts.values().sum::<usize>();
            if pushed > 0 {
                parts.push(format!("{pushed} pushed"));
            }
            let queued = summary.pending
                + summary.failed
                + summary.team_backlog_pending
                + summary.team_backlog_failed;
            if queued > 0 {
                parts.push(format!("{queued} queued"));
            }
        } else if summary.is_pull() {
            let pulled = summary.counts.values().sum::<usize>();
            if pulled > 0 {
                parts.push(format!("{pulled} pulled"));
            }
        }
        if summary.knowledge_pushed > 0
            || summary.knowledge_pulled > 0
            || summary.knowledge_embedded > 0
        {
            parts.push(format!(
                "knowledge {} pushed, {} pulled, {} embedded",
                summary.knowledge_pushed, summary.knowledge_pulled, summary.knowledge_embedded
            ));
        }
    }
    if parts.is_empty() {
        parts.push("up to date".to_string());
    }
    let detail = parts.join("; ");
    if failed {
        ProjectPhase::Warning(detail)
    } else {
        ProjectPhase::Ok(detail)
    }
}

/// How far below each scan root discovery will walk. Deep enough for the
/// `~/Workspace/group/project` shapes real hosts use, shallow enough that a
/// whole-home walk stays bounded on a machine with a large source tree.
pub(super) const MAX_SCAN_DEPTH: usize = 8;

/// What one discovery pass found, split by what the refresh can actually do
/// with each entry.
#[derive(Debug, Default)]
pub(super) struct ProjectDiscovery {
    /// Every project the refresh will process: the host registry plus every
    /// scan-discovered directory that actually holds a store.
    pub(super) projects: Vec<PathBuf>,
    /// Git ownership observed under the same per-root deadline.
    git_projects: BTreeSet<PathBuf>,
    /// The subset of `projects` that the filesystem scan found but the host
    /// registry does not know about. These are refreshed and then registered,
    /// so discovery converges without the operator doing anything.
    pub(super) unregistered: BTreeSet<PathBuf>,
    /// Scan-discovered or registered directories which are not safe project
    /// roots. There is nothing to migrate or sync, so they are reported rather
    /// than refreshed — previously they were silently absent from the receipt
    /// entirely.
    pub(super) skipped_unregistered: Vec<SkippedProject>,
}

/// The host's user-level store (`~/.cas`). It is never a project — it gets its
/// own refresh phase — but it must be named, because before cas-9d5c it was
/// neither refreshed nor mentioned.
pub(super) fn user_level_store_root() -> Option<PathBuf> {
    dirs::home_dir().map(|home| canonical_path(&home.join(".cas")))
}

/// Discovery is the union of the host's known-repo registry and a bounded
/// filesystem scan. The scan is not a fallback for binary-only machines: the
/// registry only holds repos some Cassy entry point happened to touch, so a
/// project cloned and initialized by hand is invisible to it forever.
///
/// The scan must keep descending after it records a project. `~/.cas` exists on
/// every host that has ever run Cassy, and the previous early return meant the
/// walk recorded `$HOME`, stopped, and then dropped `$HOME` as host state — a
/// scan that structurally could not discover anything (cas-9d5c). The same
/// early return also hid every project nested under a parent that is itself a
/// project, which is the normal monorepo-of-repos layout.
pub(super) fn discover_local_projects(current_cas_root: Option<&Path>) -> ProjectDiscovery {
    use crate::store::KnownRepoStore;
    use crate::store::known_repos::{open_host_known_repo_store, registry_skip_for_observed_roots};

    // Do not call list_tracked_repos here: its synchronous health checks touch
    // each root before the bounded observer can protect the refresh.
    let known = open_host_known_repo_store()
        .and_then(|store| store.list().map_err(Into::into))
        .unwrap_or_default();
    let mut inspector = discovery_probe::Inspector::default();
    let mut observations = Vec::new();
    let mut known_artifacts = Vec::new();
    let mut skipped_by_path = BTreeMap::new();
    for repo in known {
        match inspector.observe(&repo.path) {
            Some(root) if root.ready => {
                known_artifacts.push((root.root.clone(), root.artifacts.clone()));
                observations.push(root);
            }
            Some(_) => {}
            None => {
                // Even an unreadable registered parent still owns its literal
                // artifact subtree; do not turn its copies into live projects.
                known_artifacts.push((repo.path.clone(), vec![repo.path.join(".cas/artifacts")]));
                skipped_by_path.insert(repo.path, discovery_probe::TIMEOUT.to_string());
            }
        }
    }
    let classify = |root: &discovery_probe::Observation| {
        registry_skip_for_observed_roots(
            root.skip.clone(),
            std::slice::from_ref(&root.root),
            &known_artifacts,
        )
    };
    let mut registered = BTreeSet::new();
    for root in observations {
        if let Some(skip) = classify(&root) {
            skipped_by_path.insert(root.root, skip.reason());
        } else {
            registered.insert(root.root);
        }
    }
    let roots = std::env::var_os("CAS_PROJECT_ROOTS")
        .map(|raw| {
            raw.to_string_lossy()
                .split(',')
                .filter(|root| !root.trim().is_empty())
                .map(|root| PathBuf::from(root.trim()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| dirs::home_dir().into_iter().collect());
    let mut scanned = BTreeSet::new();
    for root in roots {
        scan_observed_projects(
            &root,
            MAX_SCAN_DEPTH,
            &mut scanned,
            &mut inspector,
            &mut skipped_by_path,
        );
    }
    let home = dirs::home_dir().map(|home| {
        inspector
            .observe(&home)
            .map(|root| root.root)
            .unwrap_or(home)
    });
    let mut projects = registered.clone();
    let mut unregistered = BTreeSet::new();
    for candidate in scanned {
        if home.as_ref() == Some(&candidate) || registered.contains(&candidate) {
            continue;
        }
        let Some(root) = inspector.observe(&candidate) else {
            continue;
        };
        if root.has_store {
            if let Some(skip) = classify(&root) {
                skipped_by_path.insert(candidate, skip.reason());
            } else {
                projects.insert(candidate.clone());
                unregistered.insert(candidate);
            }
        } else {
            skipped_by_path.insert(candidate, "no .cas/cas.db store".to_string());
        }
    }
    // Explicit current roots have exactly the same ownership checks as the
    // registry and scan, and share an already timed-out observation.
    if let Some(project) = current_cas_root.and_then(Path::parent) {
        match inspector.observe(project) {
            Some(root) if home.as_ref() != Some(&root.root) => {
                if !root.has_store {
                    skipped_by_path.insert(root.root, "no .cas/cas.db store".into());
                } else if let Some(skip) = classify(&root) {
                    skipped_by_path.insert(root.root, skip.reason());
                } else {
                    projects.insert(root.root);
                }
            }
            Some(_) => {}
            None => {
                skipped_by_path.insert(project.to_path_buf(), discovery_probe::TIMEOUT.into());
            }
        }
    }
    if let Some(home) = home {
        projects.remove(&home);
        unregistered.remove(&home);
    }
    let mut seen_inodes = std::collections::HashSet::new();
    let mut preferred = projects.into_iter().collect::<Vec<_>>();
    preferred.sort_by_key(|path| (!registered.contains(path), path.clone()));
    let mut projects = BTreeSet::new();
    let mut git_projects = BTreeSet::new();
    for project in preferred {
        let Some(root) = inspector.observe(&project) else {
            continue;
        };
        if root.inode.is_some_and(|inode| !seen_inodes.insert(inode)) {
            unregistered.remove(&project);
            skipped_by_path.insert(project, "duplicate project directory".to_string());
        } else {
            if root.git_root {
                git_projects.insert(project.clone());
            }
            projects.insert(project);
        }
    }
    ProjectDiscovery {
        projects: projects.into_iter().collect(),
        git_projects,
        unregistered,
        skipped_unregistered: skipped_by_path
            .into_iter()
            .map(|(project, reason)| SkippedProject { project, reason })
            .collect(),
    }
}

pub(super) fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Record `root` when it carries a `.cas/`, then keep walking its children.
///
/// Never descends into a `.cas/` directory itself: factory worktrees
/// (`.cas/worktrees/<lane>`) and migration backups (`.cas/backup/<stamp>`) both
/// contain a `cas.db` and are emphatically not separate projects. Hidden
/// directories are skipped for the same reason plus cost — `~/.cargo`,
/// `~/.rustup`, and `~/.claude` are large and hold no projects, and anything
/// genuinely living under one is reachable through the host registry.
#[cfg(test)]
pub(super) fn scan_for_projects(root: &Path, depth: usize, projects: &mut BTreeSet<PathBuf>) {
    scan_observed_projects(
        root,
        depth,
        projects,
        &mut discovery_probe::Inspector::default(),
        &mut BTreeMap::new(),
    );
}

fn scan_observed_projects(
    root: &Path,
    depth: usize,
    projects: &mut BTreeSet<PathBuf>,
    inspector: &mut discovery_probe::Inspector,
    skipped: &mut BTreeMap<PathBuf, String>,
) {
    let Some(observation) = inspector.observe(root) else {
        skipped.insert(root.to_path_buf(), discovery_probe::TIMEOUT.into());
        return;
    };
    scan_observation(observation, depth, projects, inspector, skipped);
}

/// A named scan root is walked even when it is a network mount: the operator
/// asked for it. A mount reached from a parent directory is never walked.
fn scan_observation(
    observation: discovery_probe::Observation,
    depth: usize,
    projects: &mut BTreeSet<PathBuf>,
    inspector: &mut discovery_probe::Inspector,
    skipped: &mut BTreeMap<PathBuf, String>,
) {
    if observation.project_root {
        projects.insert(observation.root);
    }
    if depth == 0 {
        return;
    }
    for child in observation.children {
        match inspector.observe(&child) {
            Some(observation) if observation.virtual_mount => {}
            Some(observation) => {
                scan_observation(observation, depth - 1, projects, inspector, skipped)
            }
            None => {
                skipped.insert(child, discovery_probe::TIMEOUT.into());
            }
        }
    }
}
