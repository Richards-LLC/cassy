//! Self-update command for Cassy CLI
//!
//! Downloads and installs the latest version from GitHub releases,
//! and runs schema migrations for the local database.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
#[cfg(unix)]
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use clap::Args;
use serde::{Deserialize, Serialize};

use self::binary::{
    BinaryUpdateOutcome, PendingPostSwap, UpdateCancelled, binary_notes, check_for_updates,
    execute_post_swap, finish_post_swap, perform_update, update_interactivity,
};
#[cfg(target_os = "macos")]
pub use self::binary::sign_installed_macos;
#[cfg(all(test, target_os = "macos"))]
use self::binary::{post_swap_first_launch_ms, remove_quarantine_if_present};
#[cfg(all(test, unix))]
use self::binary::{PostSwapRefreshFailure, run_post_swap_refresh};
#[cfg(test)]
use self::binary::{
    CheckView, UpdateInteractivity, build_post_swap_command, build_post_swap_command_with_receipt,
    configure_updater, install_error, is_newer, parse_reported_version, read_refresh_receipt,
    render_check_report, running_factory_update_notice, skipped_refresh_receipt,
    verify_refresh_binary_version,
};
use self::builtin_sync::{
    linked_sync_checkout, sync_claude_files, sync_claude_files_into, sync_user_builtins,
};
#[cfg(test)]
use self::builtin_sync::{
    report_builtin_sync, sync_user_builtins_with_discovery, sync_user_builtins_with_violet,
};
use self::preview::{build_update_transaction, show_enhanced_dry_run};
use self::project_refresh::{
    RefreshResults, canonical_path, check_managed_commit, finish_project_refresh,
    refresh_all_projects, register_project, run_project_worker, user_level_store_root,
};
#[cfg(test)]
use self::project_refresh::{
    MAX_SCAN_DEPTH, discover_local_projects, is_store_lock_error, name_store_lock_holders,
    refresh_all_projects_with_user_refresh, refresh_project_files, refresh_project_membership,
    refresh_user_level_store, refresh_user_level_store_with_builtins, register_in_host_registry,
    registration_receipt, scan_for_projects, store_lock_remedy, store_schema_gate, sync_project_cloud,
};
#[cfg(test)]
use crate::builtins::{SyncResult, sync_all_builtins_for_harness};
use crate::cli::Cli;
use crate::cli::cloud::SyncSummary;
use crate::migration::{check_migrations, run_migrations};
use crate::ui::components::table::Column as TableColumn;
use crate::ui::components::{Border, Formatter, OutputMode, Renderable, Table, Verdict, Width};
use crate::ui::theme::{ActiveTheme, Icons};

mod binary;
mod bindings;
mod builtin_sync;
mod discovery_probe;
pub(crate) mod findings;
mod fixture;
mod live;
#[cfg(target_os = "macos")]
mod macos_signing;
mod pool;
mod preview;
mod project_refresh;

struct UserVioletWarnings {
    verbose: bool,
    warnings: Vec<String>,
}

std::thread_local! {
    // Migration emits from nested profile/credential handlers. Scope its
    // presentation and raw receipt to this synchronous user-update call.
    static USER_VIOLET_WARNINGS: std::cell::RefCell<Option<UserVioletWarnings>> = const { std::cell::RefCell::new(None) };
}

struct RestoreUserVioletWarnings(Option<UserVioletWarnings>);

impl Drop for RestoreUserVioletWarnings {
    fn drop(&mut self) {
        USER_VIOLET_WARNINGS.with(|slot| { slot.replace(self.0.take()); });
    }
}

fn capture_user_violet_warnings(cli: &Cli, violet: impl FnOnce() -> anyhow::Result<()>) -> Vec<String> {
    let previous = USER_VIOLET_WARNINGS.with(|slot| slot.replace(Some(UserVioletWarnings {
        verbose: cli.verbose,
        warnings: Vec::new(),
    })));
    let _restore = RestoreUserVioletWarnings(previous);
    if let Err(error) = violet() {
        report_update_warning(
            &format!("Violet update advisory: {error}; continuing builtin sync"),
            "Retry: cas update --user",
        );
    }
    USER_VIOLET_WARNINGS.with(|slot| std::mem::take(&mut slot.borrow_mut().as_mut().unwrap().warnings))
}

/// Keep path tokens intact. A compact token preserves its first segment and
/// leaf; the raw message remains in JSON and the verbose rendering.
fn wrap_violet_warning(message: &str, width: usize, compact: bool) -> (Vec<String>, bool) {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut shortened = false;
    for word in message.split_whitespace() {
        let word = if compact && word.chars().count() > width {
            shortened = true;
            let mark = if crate::ui::components::locale_is_utf8() { "…" } else { "..." };
            let keep = width.saturating_sub(mark.chars().count());
            let first = if let Some(rest) = word.strip_prefix('/') {
                format!("/{}/", rest.split('/').next().unwrap_or_default())
            } else if word.starts_with("~/") {
                "~/".to_string()
            } else {
                word.chars().take(keep / 2).collect()
            };
            let first: String = first.chars().take(keep / 2).collect();
            let tail: String = word.chars().rev().take(keep - first.chars().count()).collect::<Vec<_>>().into_iter().rev().collect();
            let tail = if word.starts_with('/') || word.starts_with("~/") {
                tail.find('/').map(|at| &tail[at..]).unwrap_or(&tail)
            } else {
                &tail
            };
            format!("{first}{mark}{tail}")
        } else {
            word.to_string()
        };
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() { line.push(' '); }
        line.push_str(&word);
    }
    if !line.is_empty() { lines.push(line); }
    (lines, shortened)
}

pub(super) fn report_update_warning(message: &str, remedy: &str) {
    let verbose = USER_VIOLET_WARNINGS.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_mut() {
            Some(context) => {
                context.warnings.push(format!("{message}\n{remedy}"));
                context.verbose
            }
            // Other callers retain their complete diagnostics.
            None => true,
        }
    });
    let message = if !verbose {
        match dirs::home_dir() {
            Some(home) => message.replace(&format!("{}/", home.display()), "~/"),
            None => message.to_string(),
        }
    } else {
        message.to_string()
    };
    // `warning: ` occupies nine cells; the outer update phase adds two.
    let width = usize::from(crate::ui::components::terminal_width()).saturating_sub(11);
    let (lines, shortened) = wrap_violet_warning(&message, width, !verbose);
    for (index, line) in lines.iter().enumerate() {
        if index == 0 { eprintln!("warning: {line}"); }
        else { eprintln!("         {line}"); }
    }
    for line in wrap_violet_warning(remedy, width, !verbose).0 {
        eprintln!("  {line}");
    }
    if shortened {
        for line in wrap_violet_warning("Full paths: cas update --user --verbose", width, false).0 {
            eprintln!("  {line}");
        }
    }
}

#[derive(Args)]
pub struct UpdateArgs {
    /// Only check for updates without installing
    #[arg(long)]
    pub check: bool,

    /// Update to a specific version (e.g., "0.2.1")
    #[arg(long)]
    pub version: Option<String>,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Only run schema migrations (skip binary update)
    #[arg(long)]
    pub schema_only: bool,

    /// Only sync .claude/.codex files (agents, skills, rules, settings)
    #[arg(long)]
    pub sync: bool,

    /// Distribute embedded built-in skills/agents/commands to ~/.claude
    /// (and ~/.codex if present). Does not touch project-scoped config
    /// (settings.json, CLAUDE.md, hooks, db-backed rules/skills).
    #[arg(long)]
    pub user: bool,

    /// Show what migrations would be applied without running them
    #[arg(long)]
    pub dry_run: bool,

    /// Keep backup files after successful update
    #[arg(long)]
    pub keep_backup: bool,

    /// Refresh every discovered local Cassy project after updating.
    ///
    /// Performs schema migration, generated-file/builtin sync, cloud team
    /// membership refresh, legacy search-index repair, and cloud sync for
    /// every cloud-linked project.
    #[arg(long)]
    pub all_projects: bool,

    /// Register an existing project in the host registry so every later
    /// `cas update` refreshes it without relying on the filesystem scan.
    #[arg(long, value_name = "PATH")]
    pub register: Option<PathBuf>,

    /// Run the post-swap hook from a freshly installed binary.
    #[arg(long = "post-swap", hide = true)]
    pub post_swap: bool,

    /// Version replaced by the post-swap invocation.
    #[arg(long = "from", hide = true, requires = "post_swap")]
    pub from: Option<String>,

    /// File where a post-swap refresh writes its machine-readable receipt.
    #[arg(long = "refresh-receipt", hide = true, requires = "post_swap")]
    pub refresh_receipt: Option<PathBuf>,

    /// Replay a recorded update fixture through the human renderer, for
    /// terminal review captures. Reads no store and changes nothing.
    #[arg(long = "render-fixture", hide = true, value_name = "JSON")]
    pub render_fixture: Option<PathBuf>,

    /// Refresh exactly one project, as a worker of the host-wide sweep, and
    /// write its receipt. The sweep runs one worker per concurrent project.
    #[arg(
        long = "refresh-project",
        hide = true,
        value_name = "PATH",
        requires = "project_receipt"
    )]
    pub refresh_project: Option<PathBuf>,

    /// File where that worker writes its machine-readable receipt.
    #[arg(
        long = "project-receipt",
        hide = true,
        value_name = "FILE",
        requires = "refresh_project"
    )]
    pub project_receipt: Option<PathBuf>,
}

/// cas-49c0: which `cas update` mode a run asked for, for the worker scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateMode {
    Sync,
    AllProjects,
    Register,
    User,
    PostSwap,
    SchemaOnly,
    Check,
    Full,
    Refresh,
}

impl UpdateMode {
    fn of(args: &UpdateArgs) -> Self {
        if args.refresh_project.is_some() {
            Self::Refresh
        } else if args.post_swap {
            Self::PostSwap
        } else if args.register.is_some() {
            Self::Register
        } else if args.all_projects {
            Self::AllProjects
        } else if args.user {
            Self::User
        } else if args.sync {
            Self::Sync
        } else if args.schema_only || args.dry_run {
            Self::SchemaOnly
        } else if args.check {
            Self::Check
        } else {
            Self::Full
        }
    }
}

/// cas-49c0: what a `cas update` run may touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkerUpdatePlan {
    /// Not a factory worker: the run behaves as before.
    Unrestricted,
    /// A worker's `--sync`: refresh only the invoking worktree's own root.
    SyncWorktree(PathBuf),
    /// A worker asked for a host-wide refresh; refused with this guidance.
    Refuse(String),
}

/// cas-49c0: a factory worker (`CAS_AGENT_ROLE=worker`) may refresh only its
/// own worktree. Its `--sync` writes the harness files under `clone_path`,
/// never the main checkout that `cas_root.parent()` names, and the modes that
/// walk the host's local project registry or install a binary are refused.
pub(crate) fn worker_update_plan(
    role: Option<&str>,
    clone_path: Option<&Path>,
    mode: UpdateMode,
) -> WorkerUpdatePlan {
    let is_worker = role.is_some_and(|role| role.trim().eq_ignore_ascii_case("worker"));
    if !is_worker {
        return WorkerUpdatePlan::Unrestricted;
    }
    let worktree = clone_path.filter(|path| !path.as_os_str().is_empty());
    match (mode, worktree) {
        (UpdateMode::Check | UpdateMode::PostSwap, _) => WorkerUpdatePlan::Unrestricted,
        (UpdateMode::Sync, Some(worktree)) => WorkerUpdatePlan::SyncWorktree(worktree.to_path_buf()),
        (UpdateMode::Sync, None) => WorkerUpdatePlan::Refuse(
            "cas update --sync refused: this factory worker has no bound worktree (CAS_CLONE_PATH), \
             so the refresh cannot be confined to it. Ask the supervisor to refresh the project."
                .to_string(),
        ),
        (_, worktree) => WorkerUpdatePlan::Refuse(format!(
            "cas update refused for a factory worker: this mode refreshes the host's local \
             projects or installs a binary, which belongs to the supervisor. Run \
             `cas update --sync` to refresh only your worktree ({}).",
            worktree
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "unbound".to_string())
        )),
    }
}

pub fn execute(args: &UpdateArgs, cli: &Cli, cas_root: Option<&Path>) -> anyhow::Result<()> {
    // Note: update command accepts Option<&Path> because it can run without an initialized Cassy
    // (e.g., binary update only, or checking for updates before init)
    let current_version = env!("CARGO_PKG_VERSION");

    // A post-swap invocation is dispatched by the newly installed binary. It
    // must terminate before any path that can download or install another
    // binary, otherwise every update would recursively launch updates.
    if args.post_swap {
        return execute_post_swap(args, cli, current_version);
    }

    // A review replay touches no store, binary or hub, so it runs anywhere.
    if let Some(fixture) = &args.render_fixture {
        return fixture::render(fixture, args, cli);
    }

    // A sync preview must stop before both filesystem writers and Git repair.
    if args.sync && args.dry_run {
        if cli.json {
            println!(
                "{}",
                serde_json::json!({"managed_files": {"outcome":"planned"}})
            );
        } else {
            println!("Managed files: planned; no changes written");
        }
        return Ok(());
    }

    // cas-49c0: a factory worker refreshes only its own worktree. Its
    // `--sync` used to rewrite the supervisor's main checkout, and the
    // host-wide modes walk every registered project.
    let worker_scope = {
        let role = std::env::var("CAS_AGENT_ROLE").ok();
        let clone_path = std::env::var_os("CAS_CLONE_PATH").map(PathBuf::from);
        worker_update_plan(role.as_deref(), clone_path.as_deref(), UpdateMode::of(args))
    };
    match worker_scope {
        WorkerUpdatePlan::Unrestricted => {}
        WorkerUpdatePlan::Refuse(message) => anyhow::bail!(message),
        WorkerUpdatePlan::SyncWorktree(worktree) => {
            return sync_claude_files_into(cli, cas_root, Some(&worktree))
                .and_then(check_managed_commit);
        }
    }

    if let (Some(project), Some(receipt)) = (&args.refresh_project, &args.project_receipt) {
        let token = std::env::var(pool::SWEEP_TOKEN_ENV).ok();
        anyhow::ensure!(
            pool::launched_by_sweep(receipt, token.as_deref()),
            "--refresh-project is the host-wide sweep's own worker; run `cas update --all-projects`"
        );
        return run_project_worker(args, cli, project, receipt);
    }

    if let Some(path) = &args.register {
        return register_project(path, cli);
    }

    // This is also the no-download entry point for a host which already has
    // the desired binary. It deliberately does the same complete sweep that a
    // successful ordinary `cas update` performs below.
    if args.all_projects {
        #[cfg(target_os = "macos")]
        if !args.dry_run {
            sign_installed_macos()?;
        }
        let mut steps = UpdateStepTracker::new(1, !cli.json);
        run_refresh_phase(&mut steps, cli, true, || {
            refresh_all_projects(args, cli, cas_root, None, None, None)
        })?;
        return Ok(());
    }

    // Handle user-level builtin distribution (~/.claude, ~/.codex)
    if args.user {
        if args.dry_run {
            if cli.json {
                println!("{}", serde_json::json!({"user_level": "planned"}));
            } else {
                println!("User-level builtin sync planned (dry run)");
            }
            return Ok(());
        }
        let mut steps = UpdateStepTracker::new(1, !cli.json);
        return steps.run("Distributing built-ins to user-level", || {
            sync_user_builtins(cli)
        });
    }

    // Handle sync-only mode (just sync .claude/.codex files)
    if args.sync {
        if let Some(worktree) = cas_root.and_then(linked_sync_checkout) {
            return sync_claude_files_into(cli, cas_root, Some(&worktree))
                .and_then(check_managed_commit);
        }
        return sync_claude_files(cli, cas_root).and_then(check_managed_commit);
    }

    // Handle schema-only mode
    if args.schema_only || args.dry_run {
        let mut steps = UpdateStepTracker::new(1, !cli.json);
        steps.run("Applying schema updates", || {
            run_schema_migrations(args, cli, cas_root)
        })?;
        // GH #1170: `--schema-only` that found no initialized store migrated
        // nothing. Exiting 0 told scripts the store was current.
        if args.schema_only
            && !args.dry_run
            && !cas_root.is_some_and(crate::store::detect::cas_store_present)
        {
            anyhow::bail!(
                "no initialized Cassy store{}; nothing was migrated. Run `cas init` first.",
                cas_root
                    .map(|root| format!(" at {}", root.display()))
                    .unwrap_or_default()
            );
        }
        return Ok(());
    }

    // Handle check mode (includes schema status)
    if args.check {
        return check_for_updates(current_version, cli, cas_root);
    }

    // Full update: binary + every local project's migration/sync/cloud state.
    run_full_update(
        cli,
        !update_interactivity(args, cli, io::stdin().is_terminal()).no_confirm,
        || perform_update(args, current_version, cli),
        |pending| finish_post_swap(pending, current_version),
        |version| super::hub::restart_stale_hub(version, cli),
        |error, hub| refresh_all_projects(args, cli, cas_root, error, Some(hub), None),
    )
}

/// Called with the parsed command before Sentry/logging read configuration.
/// No writes occur here: the native sweep owns both repair and its receipt.
pub fn startup_config_notices(cli: &Cli) -> impl Drop + use<> {
    struct Scope {
        _notices: Option<crate::config::RetiredNoticeScope>,
    }
    impl Drop for Scope {
        fn drop(&mut self) {}
    }
    let native = matches!(&cli.command, Some(crate::cli::Commands::Update(args))
        if args.refresh_project.is_none()
            && (args.post_swap || (args.render_fixture.is_none() && !(args.sync && args.dry_run)
                && matches!(UpdateMode::of(args), UpdateMode::Full | UpdateMode::AllProjects))));
    Scope {
        _notices: native.then(|| {
            crate::config::RetiredNoticeScope::begin(replay_retired_config_notices, cli.verbose)
        }),
    }
}

fn replay_retired_config_notices(notices: Vec<crate::config::RetiredConfigNotice>, verbose: bool) {
    let findings = notices
        .iter()
        .map(|notice| findings::Finding {
            verdict: Verdict::Warning,
            who: vec![notice.path.display().to_string()],
            phase: "config",
            // This is an unresolved read, not a maintenance inventory.
            // Only the retirement receipt can count all supported entries.
            cause: "retired config settings remain ignored".into(),
            remedy: Some("check the config.toml above; rerun `cas update`".into()),
        })
        .collect();
    let sweep = findings::SweepFindings {
        findings,
        healthy: Vec::new(),
        unlinked: 0,
        user_level_current: false,
        project_count: 0,
        config: findings::ConfigCleanup::default(),
    };
    let mut stderr = io::stderr();
    let mut fmt = Formatter::stderr(&mut stderr, ActiveTheme::default());
    if let Ok(shortened) = findings::print(&mut fmt, &sweep) {
        if verbose {
            for notice in notices {
                let _ = fmt.write_raw(&format!(
                    "  config: {}\n  retired: {}\n",
                    notice.path.display(),
                    notice.keys.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        } else if shortened {
            let _ = fmt.receipt("cas update --verbose shows full config paths");
        }
    }
}

/// The full update after its seams: the binary phase, the post-swap child,
/// the hub and the project refresh. `--render-fixture` replays recorded data
/// through the same path, so a review capture shows what an operator sees.
fn run_full_update(
    cli: &Cli,
    interactive: bool,
    binary: impl FnOnce() -> anyhow::Result<BinaryUpdateOutcome>,
    post_swap: impl FnOnce(&PendingPostSwap) -> anyhow::Result<()>,
    hub: impl Fn(&str) -> anyhow::Result<super::hub::HubRestartOutcome>,
    refresh: impl FnOnce(Option<&str>, &super::hub::HubRestartOutcome) -> anyhow::Result<RefreshReport>,
) -> anyhow::Result<()> {
    let mut steps = UpdateStepTracker::new(2, !cli.json);
    // A confirmation prompt needs the terminal, so only a run that cannot
    // prompt holds the phase's output behind its line.
    let (outcome, hub_restart) = steps.phase(
        "Cassy binary",
        "checking for a newer release",
        !interactive,
        || {
            let outcome = binary()?;
            // After a swap the hub follows the installed binary's refresh,
            // as it always has (cas-91ba). A phase that could not hold its
            // output (it may prompt) still holds the hub's, which its
            // findings already say (cas-70a8).
            let (hub_restart, hub_output) = match outcome.pending_post_swap {
                Some(_) => (None, String::new()),
                None => {
                    let (restart, output) =
                        capture_phase(interactive && !cli.json, || hub(&outcome.version));
                    (Some(restart?), output)
                }
            };
            Ok((outcome, hub_restart, hub_output))
        },
        |result| match result {
            Ok((outcome, _, _)) if outcome.updated => live::PhaseResult {
                verdict: Verdict::Ok,
                text: format!("updated to {}", outcome.version),
            },
            Ok((outcome, _, _)) => live::PhaseResult {
                verdict: Verdict::Ok,
                text: format!("{} is current", outcome.version),
            },
            Err(error) => match error.downcast_ref::<UpdateCancelled>() {
                Some(UpdateCancelled(current)) => live::PhaseResult {
                    verdict: Verdict::Warning,
                    text: format!("cancelled · {current} unchanged"),
                },
                None => live::PhaseResult {
                    verdict: Verdict::Error,
                    text: "update failed".to_owned(),
                },
            },
        },
        |result, output| match result {
            Ok((outcome, hub_restart, hub_output)) => {
                let mut kept = outcome
                    .notes
                    .iter()
                    .map(|note| format!("{note}\n"))
                    .collect::<String>();
                kept.push_str(&binary_phase_remainder(
                    &format!("{output}{hub_output}"),
                    &outcome.version,
                    hub_restart.as_ref(),
                ));
                kept
            }
            Err(_) => output.to_owned(),
        },
    )
    .map(|(outcome, hub_restart, _)| (outcome, hub_restart))?;

    // cas-91ba: after a swap the installed binary runs the remaining phases
    // itself, on this terminal, as phase 2 of this run.
    if let Some(pending) = &outcome.pending_post_swap {
        post_swap(pending)?;
        let (restart, output) = capture_phase(!cli.json, || hub(&outcome.version));
        let restart = restart?;
        print_indented(&binary_phase_remainder(&output, &outcome.version, Some(&restart)))?;
        return Ok(());
    }
    let hub_restart = hub_restart.unwrap_or_default();

    // cas-91ba: after a swap the installed binary has already run the
    // post-install phases. Re-running them here would replay the pre-update
    // image's behaviour and overwrite an accurate receipt with a stale one.
    if let Some(refresh) = outcome.post_install_refresh {
        if cli.json {
            println!(
                "{}",
                combined_update_receipt(
                    &outcome.version,
                    outcome.updated,
                    Some(&refresh),
                    hub_restart.transport_error.as_deref(),
                    Some(&hub_restart),
                )
            );
        }
        return Ok(());
    }

    let hub_proof = hub_restart.clone();
    let transport_error = hub_restart.transport_error.clone();
    let refreshed = refresh_after_hub_restart(hub_restart, |error| {
        run_refresh_phase(&mut steps, cli, false, || refresh(error, &hub_proof))
    });
    // cas-be05: one document. The binary's receipt carries the refresh it
    // led to, as the post-swap path above already does (cas-91ba).
    if cli.json {
        let refresh = match &refreshed {
            Ok((report, _)) => report.json_receipt.as_ref(),
            Err(error) => error
                .downcast_ref::<RefreshFailed>()
                .and_then(|failed| failed.0.json_receipt.as_ref()),
        };
        println!(
            "{}",
            combined_update_receipt(
                &outcome.version,
                outcome.updated,
                refresh,
                transport_error.as_deref(),
                Some(&hub_proof),
            )
        );
    }
    if let Err(error) = refreshed {
        // Name the binary's state beside the refresh failure, so a current
        // binary never reads as a failed update.
        return Err(match error.downcast_ref::<RefreshFailed>() {
            Some(failed) => anyhow::anyhow!(binary_exit_reason(failed, &outcome.version, outcome.updated)),
            None => error,
        });
    }

    if hub_proof.action == "failed" {
        anyhow::bail!(
            "hub recovery failed after one retry: {}; {}",
            hub_proof.failure.as_deref().unwrap_or("unknown verification error"),
            hub_proof.remedy.as_deref().unwrap_or("Run `cas hub restart --force`."),
        );
    }

    Ok(())
}

/// What the binary phase printed that its result line and the findings do
/// not already say: the version verdict and the hub's verification and
/// Serve warning are drawn from data, so their printed copies are dropped.
fn binary_phase_remainder(
    output: &str,
    version: &str,
    hub: Option<&super::hub::HubRestartOutcome>,
) -> String {
    let said = |line: &str| {
        let line = line.trim();
        let bare = line
            .trim_start_matches("[OK]")
            .trim_start_matches(Icons::CHECK)
            .trim_start();
        bare == format!("Already up to date ({version})")
            || bare == format!("Successfully updated to {version}")
            || line.starts_with("cas update: hub was ")
            // The "hub not running" finding already carries its remedy.
            || (hub.is_some_and(|hub| hub.prior_state == "none")
                && line.starts_with("cas update: hub not running"))
            || hub.is_some_and(|hub| {
                [hub.transport_warning.as_deref(), hub.remedy.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|text| line == format!("cas update: {text}"))
            })
    };
    output
        .lines()
        .filter(|line| !said(line))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// One receipt for the whole `cas update` run (cas-91ba).
///
/// The binary phase and the refresh phase used to print two separate JSON
/// documents, and after the swap the refresh document came from the pre-update
/// image. Merging the installed binary's refresh receipt into the binary
/// receipt keeps a single document whose `refresh_binary_version` states which
/// image actually ran the phases.
fn combined_update_receipt(
    version: &str,
    updated: bool,
    refresh: Option<&serde_json::Value>,
    hub_transport_error: Option<&str>,
    hub_restart: Option<&super::hub::HubRestartOutcome>,
) -> serde_json::Value {
    let mut receipt = serde_json::json!({
        "binary_updated": updated,
        "version": version,
    });
    if let (Some(target), Some(refresh)) = (receipt.as_object_mut(), refresh.and_then(|r| r.as_object())) {
        for (key, value) in refresh {
            target.insert(key.clone(), value.clone());
        }
    }
    if let Some(error) = hub_transport_error {
        receipt["hub_transport"] = serde_json::json!({
            "status": "error",
            "message": error,
        });
    }
    if let Some(hub_restart) = hub_restart {
        receipt["hub_restart"] = hub_restart_receipt(hub_restart);
    }
    receipt
}

fn hub_restart_receipt(outcome: &super::hub::HubRestartOutcome) -> serde_json::Value {
    serde_json::json!({
        "from_version": outcome.previous_version,
        "to_version": outcome.current_version,
        "via": if outcome.service_managed { "service" } else { "detached" },
        "prior_state": outcome.prior_state,
        "action": outcome.action,
        "verified": outcome.verified,
        "loopback_verified": outcome.loopback_verified,
        "transport_verified": outcome.transport_verified,
        "transport_warning": outcome.transport_warning,
        "recovery_attempted": outcome.recovery_attempted,
        "public_url": outcome.public_url,
        "failure": outcome.failure,
        "remedy": outcome.remedy,
    })
}

fn refresh_after_hub_restart<T>(
    hub_restart: super::hub::HubRestartOutcome,
    refresh: impl FnOnce(Option<&str>) -> anyhow::Result<T>,
) -> anyhow::Result<(T, Option<String>)> {
    let transport_error = hub_restart.transport_error;
    let refreshed = refresh(transport_error.as_deref())?;
    Ok((refreshed, transport_error))
}

/// Outcome printed in the final all-projects receipt. Phase failures are kept
/// as data so one bad checkout never prevents the remaining projects from
/// becoming current.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum ProjectPhase {
    Ok(String),
    Skipped(String),
    Planned(String),
    Warning(String),
    Failed(String),
}

impl ProjectPhase {
    fn summary(&self) -> String {
        match self {
            Self::Ok(detail) => format!("ok: {detail}"),
            Self::Skipped(detail) => format!("skipped: {detail}"),
            Self::Planned(detail) => format!("dry-run: {detail}"),
            Self::Warning(detail) => format!("warning: {detail}"),
            Self::Failed(detail) => format!("FAILED: {detail}"),
        }
    }

    fn failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    fn glyph(&self) -> &'static str {
        match self {
            Self::Ok(_) => "✓",
            Self::Warning(_) => "⚠",
            Self::Failed(_) => "✗",
            Self::Skipped(_) | Self::Planned(_) => "–",
        }
    }

    fn detail(&self) -> &str {
        match self {
            Self::Ok(detail)
            | Self::Skipped(detail)
            | Self::Planned(detail)
            | Self::Warning(detail)
            | Self::Failed(detail) => detail,
        }
    }

    fn severity(&self) -> u8 {
        match self {
            Self::Failed(_) => 3,
            Self::Warning(_) => 2,
            Self::Skipped(_) | Self::Planned(_) => 1,
            Self::Ok(_) => 0,
        }
    }

    fn status_label(&self) -> &'static str {
        match self {
            Self::Ok(_) => "[OK]",
            Self::Skipped(_) => "[SKIP]",
            Self::Planned(_) => "[DRY]",
            Self::Warning(_) => "[WARN]",
            Self::Failed(_) => "[ERROR]",
        }
    }
}

/// How long each phase of one project's refresh took (cas-c738), so a slow
/// sweep names its slow phase. A phase that did not run took no time.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct PhaseTimings {
    migration: Duration,
    search_index: Duration,
    skills: Duration,
    membership: Duration,
    cloud: Duration,
}

impl PhaseTimings {
    /// Phases run one after another, so their sum is the project's own work.
    fn total(&self) -> Duration {
        self.migration + self.search_index + self.skills + self.membership + self.cloud
    }

    fn summary(&self) -> String {
        let secs = |duration: Duration| format!("{:.1}s", duration.as_secs_f64());
        format!(
            "time: migration {} · index {} · skills {} · member {} · cloud {} · total {}",
            secs(self.migration),
            secs(self.search_index),
            secs(self.skills),
            secs(self.membership),
            secs(self.cloud),
            secs(self.total()),
        )
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "migration": self.migration.as_secs_f64(),
            "search_index": self.search_index.as_secs_f64(),
            "skills": self.skills.as_secs_f64(),
            "membership": self.membership.as_secs_f64(),
            "cloud_sync": self.cloud.as_secs_f64(),
            "total": self.total().as_secs_f64(),
        })
    }
}

/// How the project loop of one sweep spent its time (cas-c738).
#[derive(Debug, Clone, Copy, Default)]
struct SweepTiming {
    /// Finding the projects, before any is refreshed.
    discovery: Duration,
    /// Refreshing every project, start to last receipt.
    projects: Duration,
    /// Projects refreshed at once: 1 is the serial sweep.
    jobs: usize,
    /// Projects a worker process refreshed.
    workers: usize,
}

/// A project receipt crosses from a `--refresh-project` worker to the sweep as
/// JSON, so every field is plain data.
#[derive(Serialize, Deserialize)]
struct ProjectRefreshReceipt {
    project: PathBuf,
    /// Found by the filesystem scan rather than the host registry. Refreshed
    /// exactly like any other project, then registered so the next run finds
    /// it without scanning.
    unregistered: bool,
    retired_toml: Option<crate::config::ConfigRetirement>,
    migration: ProjectPhase,
    search_index: ProjectPhase,
    skills: ProjectPhase,
    membership: ProjectPhase,
    cloud: ProjectPhase,
    details: String,
    phase_details: Vec<(bool, String)>,
    /// `--json`: the documents each phase printed, nested into the receipt.
    #[serde(deserialize_with = "known_phase_documents")]
    documents: Vec<(&'static str, Vec<serde_json::Value>)>,
    timings: PhaseTimings,
}

/// The phase names a receipt's documents are filed under.
const DOCUMENT_PHASES: [&str; 7] = [
    "migration",
    "docs_upkeep",
    "search_index",
    "skills",
    "membership",
    "cloud_sync",
    "binding_reconciliation",
];

/// A receipt read back from a worker names only phases this binary files
/// documents under; anything else is a corrupt receipt.
fn known_phase_documents<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(&'static str, Vec<serde_json::Value>)>, D::Error> {
    use serde::de::Error as _;
    Vec::<(String, Vec<serde_json::Value>)>::deserialize(deserializer)?
        .into_iter()
        .map(|(phase, documents)| {
            DOCUMENT_PHASES
                .into_iter()
                .find(|known| *known == phase)
                .map(|known| (known, documents))
                .ok_or_else(|| D::Error::custom(format!("unknown phase {phase}")))
        })
        .collect()
}

impl ProjectRefreshReceipt {
    fn warned(&self) -> bool {
        [
            &self.migration,
            &self.search_index,
            &self.skills,
            &self.membership,
            &self.cloud,
        ]
        .into_iter()
        .any(|phase| matches!(phase, ProjectPhase::Warning(_)))
    }

    fn failed(&self) -> bool {
        [&self.migration, &self.skills, &self.membership, &self.cloud]
            .into_iter()
            .any(ProjectPhase::failed)
    }
}

#[derive(Default)]
struct RefreshReport {
    project_count: usize,
    /// Failed projects plus a failed user-level store: the receipt's count.
    failed_count: usize,
    /// Failed projects only, the numerator of "N of M projects".
    failed_projects: usize,
    /// The user-level store failed; it is host state, never a project.
    user_level_failed: bool,
    /// Projects with a warned phase and none failed.
    warned_count: usize,
    /// Scan or registry roots excluded from refresh. Counted in the banner so
    /// a refresh cannot claim a clean sweep while leaving stores untouched.
    skipped_unregistered: usize,
    elapsed: Duration,
    /// What the sweep found, for the human result; `None` under `--json`.
    sweep: Option<findings::SweepFindings>,
    /// The per-project table and phase output, for `--verbose`.
    verbose_summary: String,
    /// `--json`: the refresh receipt, printed once by the caller (cas-be05).
    json_receipt: Option<serde_json::Value>,
}

impl std::fmt::Debug for RefreshReport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RefreshReport")
            .field("project_count", &self.project_count)
            .field("failed_count", &self.failed_count)
            .field("warned_count", &self.warned_count)
            .field("skipped_unregistered", &self.skipped_unregistered)
            .finish_non_exhaustive()
    }
}

/// A scan candidate which was deliberately excluded from the refresh. Keep
/// the reason beside the path so JSON and human output cannot claim that the
/// directory was refreshed or leave the operator guessing why it was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SkippedProject {
    project: PathBuf,
    reason: String,
}

#[derive(Default)]
struct RepeatedWarning {
    projects: BTreeSet<String>,
    paths: BTreeSet<String>,
}

#[derive(Default)]
struct RepeatedWarningCollector {
    warnings: BTreeMap<String, RepeatedWarning>,
}

impl RepeatedWarningCollector {
    fn record(&mut self, warning: &str, project: &str) {
        self.warnings
            .entry(warning.to_owned())
            .or_default()
            .projects
            .insert(project.to_owned());
    }

    fn record_builtin_paths<I, S>(&mut self, project: &str, paths: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let warning = self
            .warnings
            .entry("Cassy-managed builtin paths already tracked".to_owned())
            .or_default();
        warning.projects.insert(project.to_owned());
        warning.paths.extend(paths.into_iter().map(Into::into));
    }

    fn collect_output(&mut self, project: &str, output: &str) {
        let mut builtin_warning = false;
        for line in output.lines() {
            let raw_line = line;
            let line = raw_line.trim();
            let normalized = line
                .strip_prefix("[WARN] ")
                .or_else(|| line.strip_prefix("[ERROR] "))
                .or_else(|| line.strip_prefix("! "))
                .unwrap_or(line)
                .trim();
            if normalized.contains("Cassy-managed builtin path(s) are already tracked") {
                builtin_warning = true;
                self.record_builtin_paths(project, std::iter::empty::<String>());
            } else if let Some(warning) = normalized.strip_prefix("warning: Violet ") {
                self.record(&format!("Violet {warning}"), project);
            } else if normalized.starts_with("Push incomplete") {
                self.record("Push incomplete; queued rows remain", project);
            } else if let Some(error) = normalized.strip_prefix("remaining error: ") {
                self.record(&format!("remaining error: {error}"), project);
            } else if builtin_warning && let Some(path) = raw_line.trim_start().strip_prefix('!') {
                self.record_builtin_paths(project, [path.trim().to_owned()]);
            } else if builtin_warning
                && (line.starts_with("To make") || line.starts_with("Review each file"))
            {
                continue;
            } else if builtin_warning && !line.is_empty() {
                builtin_warning = false;
            }
        }
    }

    fn render(&self, verbose: bool) -> String {
        if verbose {
            return String::new();
        }
        let mut output = String::new();
        for (message, warning) in &self.warnings {
            let count = warning.projects.len();
            output.push_str(&format!(
                "[WARN] {message} ({count} {})\n",
                if count == 1 { "project" } else { "projects" }
            ));
            let paths = warning.paths.iter();
            let limit = if verbose { usize::MAX } else { 5 };
            for path in paths.take(limit) {
                output.push_str(&format!("  ! {path}\n"));
            }
            if warning.paths.len() > limit {
                output.push_str(&format!(
                    "  … and {} more path(s)\n",
                    warning.paths.len() - limit
                ));
            }
        }
        output
    }
}

fn project_display_name(path: &Path, verbose: bool) -> String {
    if verbose {
        return path.display().to_string();
    }
    let components = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    components
        .get(components.len().saturating_sub(2)..)
        .unwrap_or(&components)
        .join("/")
}

fn project_note(receipt: &ProjectRefreshReceipt) -> String {
    let phases = [
        ("migration", &receipt.migration),
        ("index", &receipt.search_index),
        ("skills", &receipt.skills),
        ("member", &receipt.membership),
        ("cloud", &receipt.cloud),
    ];
    let non_ok =
        phases
            .iter()
            .filter(|(_, phase)| !phase.is_ok())
            .fold(None, |most_severe, candidate| match most_severe {
                None => Some(candidate),
                Some(current) if candidate.1.severity() > current.1.severity() => Some(candidate),
                Some(current) => Some(current),
            });
    if let Some((label, phase)) = non_ok {
        let detail = phase.detail().trim();
        let reason = if detail.is_empty() {
            format!("{label} {}", phase.status_label().trim_matches(['[', ']']))
        } else {
            detail.to_owned()
        };
        return shorten_project_note(&reason);
    }

    let detail = phases
        .iter()
        .find(|(_, phase)| !phase.detail().is_empty())
        .map(|(_, phase)| phase.detail())
        .unwrap_or_default();
    if detail.contains("not cloud-linked") {
        return "not cloud-linked".to_owned();
    }
    if let Some(version) = version_token(detail).or_else(|| version_token(&receipt.details)) {
        return version;
    }
    shorten_project_note(detail)
}

fn shorten_project_note(detail: &str) -> String {
    if detail.chars().count() > 28 {
        let short = detail.chars().take(28).collect::<String>();
        format!("{short}…")
    } else {
        detail.to_owned()
    }
}

fn version_token(text: &str) -> Option<String> {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .find(|word| {
            word.starts_with('v')
                && word.len() > 1
                && word[1..]
                    .chars()
                    .all(|character| character.is_ascii_digit())
        })
        .map(str::to_owned)
}

fn project_table(receipts: &[ProjectRefreshReceipt], verbose: bool) -> Table {
    let rows = receipts
        .iter()
        .map(|receipt| {
            vec![
                project_display_name(&receipt.project, verbose),
                receipt.migration.glyph().to_owned(),
                receipt.search_index.glyph().to_owned(),
                receipt.skills.glyph().to_owned(),
                receipt.membership.glyph().to_owned(),
                receipt.cloud.glyph().to_owned(),
                project_note(receipt),
            ]
        })
        .collect::<Vec<_>>();
    Table::new()
        .columns_detailed(vec![
            TableColumn::new("project"),
            TableColumn::new("migr").width(Width::Min(4)),
            TableColumn::new("index").width(Width::Min(5)),
            TableColumn::new("skills").width(Width::Min(6)),
            TableColumn::new("member").width(Width::Min(6)),
            TableColumn::new("cloud").width(Width::Min(5)),
            TableColumn::new("note"),
        ])
        .rows(rows)
        .border(Border::None)
        .indent(2)
}

fn render_project_table_at_width(
    receipts: &[ProjectRefreshReceipt],
    verbose: bool,
    mode: OutputMode,
    width: u16,
) -> String {
    let table = project_table(receipts, verbose);
    let mut bytes = Vec::new();
    {
        let mut fmt = Formatter::new(&mut bytes, mode, ActiveTheme::default(), width);
        table.render(&mut fmt).expect("project table cannot fail");
    }
    String::from_utf8(bytes).expect("project table is UTF-8")
}

fn render_project_table_plain(receipts: &[ProjectRefreshReceipt], verbose: bool) -> String {
    render_project_table_at_width(receipts, verbose, OutputMode::Plain, 80)
}

fn strip_repeated_warning_lines(
    output: &str,
    warnings: &mut RepeatedWarningCollector,
    project: &str,
    verbose: bool,
    preserve_phase_summaries: bool,
) -> String {
    warnings.collect_output(project, output);
    if verbose {
        return output.to_owned();
    }
    let mut kept = String::new();
    let mut builtin_warning = false;
    for line in output.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("[Cassy sync] Conflict resolved:")
            || trimmed.starts_with("[Cassy sync] Starting team pull:")
            || trimmed.starts_with("healed ")
        {
            continue;
        }
        let normalized = line
            .trim_start()
            .strip_prefix("[WARN] ")
            .unwrap_or(line.trim());
        if normalized.contains("Cassy-managed builtin path(s) are already tracked")
            || normalized.starts_with("Push incomplete")
            || normalized.starts_with("remaining error: ")
            || normalized.starts_with("warning: Violet ")
        {
            builtin_warning = normalized.contains("Cassy-managed builtin");
            if preserve_phase_summaries
                && (normalized.starts_with("Push incomplete")
                    || normalized.starts_with("remaining error: "))
            {
                kept.push_str(line);
                kept.push('\n');
            }
            continue;
        }
        if builtin_warning && (line.trim_start().starts_with('!') || line.trim().is_empty()) {
            continue;
        }
        if builtin_warning && line.trim_start().starts_with("To make") {
            builtin_warning = false;
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

fn render_project_phase_details(
    receipt: &ProjectRefreshReceipt,
    verbose: bool,
    warnings: &mut RepeatedWarningCollector,
    project: &str,
) -> String {
    let phases = [
        ("migration", &receipt.migration),
        ("index", &receipt.search_index),
        ("skills", &receipt.skills),
        ("member", &receipt.membership),
        ("cloud", &receipt.cloud),
    ];
    let mut selected = String::new();
    for (index, (label, phase)) in phases.into_iter().enumerate() {
        let (captured_ok, output) = receipt
            .phase_details
            .get(index)
            .map(|(is_ok, output)| (*is_ok, output.as_str()))
            .unwrap_or((phase.is_ok(), ""));
        if verbose || !captured_ok {
            if output.trim().is_empty() && !phase.is_ok() {
                selected.push_str(&format!(
                    "{} {label}: {}\n",
                    phase.status_label(),
                    phase.detail()
                ));
            } else {
                selected.push_str(output);
                // cas-91a3: a failed phase's own words (the cause, who holds
                // the store, what to do) are not always in what it printed.
                if phase.failed() && !output.contains(phase.detail()) {
                    if !output.ends_with('\n') {
                        selected.push('\n');
                    }
                    selected.push_str(&format!(
                        "{} {label}: {}\n",
                        phase.status_label(),
                        phase.detail()
                    ));
                }
            }
        }
    }
    strip_repeated_warning_lines(&selected, warnings, project, verbose, true)
}

/// The human receipt. "N failed" counts projects, as "N projects refreshed"
/// does; the user-level store is host state and is named on its own
/// (cas-06b0). `--json` keeps its own counts.
fn update_banner_text(report: &RefreshReport) -> String {
    let user = if report.user_level_failed {
        " · user-level store failed"
    } else {
        ""
    };
    let skipped = if report.skipped_unregistered > 0 {
        format!(" · {} skipped", report.skipped_unregistered)
    } else {
        String::new()
    };
    let warned = if report.warned_count > 0 {
        format!(" · {} with warnings", report.warned_count)
    } else {
        String::new()
    };
    format!(
        "Cassy {} · {} projects refreshed · {} failed{user}{warned}{skipped} · {}",
        env!("CARGO_PKG_VERSION"),
        report.project_count.saturating_sub(report.warned_count),
        report.failed_projects,
        format_elapsed(report.elapsed)
    )
}

/// The receipt laid out for `width` cells (cas-70a8). The count grammar
/// scripts grep (`Cassy X · N projects refreshed · F failed`) always stays on
/// one line. The elapsed time is never left alone on a line: when the full
/// receipt does not fit, it goes beside the counts if there is room and is
/// otherwise dropped, because the phase line above already shows it. The
/// user-level store and skipped counts follow on their own line.
fn receipt_lines(report: &RefreshReport, width: usize) -> Vec<String> {
    let full = update_banner_text(report);
    if full.chars().count() <= width {
        return vec![full];
    }
    let core = format!(
        "Cassy {} · {} projects refreshed · {} failed",
        env!("CARGO_PKG_VERSION"),
        report.project_count.saturating_sub(report.warned_count),
        report.failed_projects
    );
    let mut extras = Vec::new();
    if report.user_level_failed {
        extras.push("user-level store failed".to_owned());
    }
    if report.warned_count > 0 {
        extras.push(format!("{} with warnings", report.warned_count));
    }
    if report.skipped_unregistered > 0 {
        extras.push(format!("{} skipped", report.skipped_unregistered));
    }
    let elapsed = format_elapsed(report.elapsed);
    let joined = std::iter::once(core.clone()).chain(extras.iter().cloned()).collect::<Vec<_>>();
    if joined.join(" · ").chars().count() <= width {
        return vec![joined.join(" · ")];
    }
    let with_time = format!("{core} · {elapsed}");
    let first = if with_time.chars().count() <= width { with_time } else { core };
    std::iter::once(first)
        .chain((!extras.is_empty()).then(|| extras.join(" · ")))
        .collect()
}

/// One exit reason from its clauses: on one line when it fits beside the
/// error mark in 80 columns, otherwise one clause per line under the first
/// (cas-06b0), so a terminal never wraps it mid-clause.
fn exit_reason(clauses: &[String]) -> String {
    // `[ERROR] ` is the widest mark the error renderer puts before it.
    const LINE: usize = 80 - "[ERROR] ".len();
    let joined = clauses.join("; ");
    if joined.chars().count() <= LINE {
        joined
    } else {
        clauses.join("\n  ")
    }
}

fn capture_phase<T>(enabled: bool, operation: impl FnOnce() -> T) -> (T, String) {
    if !enabled {
        return (operation(), String::new());
    }

    #[cfg(unix)]
    {
        if let Ok(mut capture) = OutputCapture::new() {
            let value = operation();
            let output = capture.finish();
            return (value, output);
        }
    }

    (operation(), String::new())
}

/// One phase's output, split for `--json` (cas-be05): every captured line
/// that is a JSON object is a document the phase printed, nested into the
/// one final receipt; every other line is a diagnostic and goes to stderr,
/// so none is lost and none reaches stdout. Human mode keeps the text.
fn capture_phase_documents<T: UncapturedPhase>(
    cli: &Cli,
    operation: impl FnOnce() -> T,
) -> (T, String, Vec<serde_json::Value>) {
    capture_phase_documents_with(cli, PhaseCapture::new, operation)
}

/// [`capture_phase_documents`] with the capture's constructor as a seam.
///
/// Human output stays best effort: without a capture the phase still runs
/// and prints directly, as it always has. `--json` is strict: a phase whose
/// output cannot be captured is never run, because its documents would
/// reach stdout beside the one receipt. It reports itself failed instead.
fn capture_phase_documents_with<T: UncapturedPhase>(
    cli: &Cli,
    open: impl FnOnce() -> io::Result<PhaseCapture>,
    operation: impl FnOnce() -> T,
) -> (T, String, Vec<serde_json::Value>) {
    if !cli.json {
        let (value, output) = capture_phase(true, operation);
        return (value, output, Vec::new());
    }
    let mut capture = match open() {
        Ok(capture) => capture,
        Err(error) => {
            return (
                T::uncaptured(format!(
                    "not run: --json could not capture this phase's output ({error})"
                )),
                String::new(),
                Vec::new(),
            );
        }
    };
    let value = operation();
    let output = capture.finish();
    drop(capture);
    let (documents, diagnostics) = split_phase_documents(&output);
    if !diagnostics.is_empty() {
        let mut err = io::stderr();
        let _ = err.write_all(diagnostics.as_bytes());
        let _ = err.flush();
    }
    (value, String::new(), documents)
}

/// A phase result standing for a phase `--json` refused to run uncaptured.
trait UncapturedPhase {
    fn uncaptured(reason: String) -> Self;
}

impl UncapturedPhase for ProjectPhase {
    fn uncaptured(reason: String) -> Self {
        ProjectPhase::Failed(reason)
    }
}

impl UncapturedPhase for Option<ProjectPhase> {
    fn uncaptured(reason: String) -> Self {
        Some(ProjectPhase::Failed(reason))
    }
}

impl UncapturedPhase for (ProjectPhase, Vec<SyncSummary>) {
    fn uncaptured(reason: String) -> Self {
        (ProjectPhase::Failed(reason), Vec::new())
    }
}

/// The stdout/stderr capture a `--json` phase runs inside.
#[cfg(unix)]
type PhaseCapture = OutputCapture;

/// No fd capture off unix: `--json` phases report themselves not run.
#[cfg(not(unix))]
struct PhaseCapture;

#[cfg(not(unix))]
impl PhaseCapture {
    fn new() -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "stdout capture needs unix"))
    }

    fn finish(&mut self) -> String {
        String::new()
    }
}

/// JSON-object lines, in order, and everything else.
fn split_phase_documents(output: &str) -> (Vec<serde_json::Value>, String) {
    let mut documents = Vec::new();
    let mut rest = String::new();
    for line in output.lines() {
        match serde_json::from_str::<serde_json::Value>(line.trim()) {
            Ok(value @ serde_json::Value::Object(_)) => documents.push(value),
            _ if line.trim().is_empty() => {}
            _ => {
                rest.push_str(line);
                rest.push('\n');
            }
        }
    }
    (documents, rest)
}

#[cfg(unix)]
struct OutputCapture {
    stdout_backup: RawFd,
    stderr_backup: RawFd,
    file: std::fs::File,
}

#[cfg(unix)]
impl OutputCapture {
    fn new() -> io::Result<Self> {
        let file = tempfile::tempfile()?;
        let stdout_backup = unsafe { libc::dup(libc::STDOUT_FILENO) };
        if stdout_backup < 0 {
            return Err(io::Error::last_os_error());
        }
        let stderr_backup = unsafe { libc::dup(libc::STDERR_FILENO) };
        if stderr_backup < 0 {
            unsafe { libc::close(stdout_backup) };
            return Err(io::Error::last_os_error());
        }
        let fd = file.as_raw_fd();
        if unsafe { libc::dup2(fd, libc::STDOUT_FILENO) } < 0
            || unsafe { libc::dup2(fd, libc::STDERR_FILENO) } < 0
        {
            unsafe {
                libc::dup2(stdout_backup, libc::STDOUT_FILENO);
                libc::dup2(stderr_backup, libc::STDERR_FILENO);
                libc::close(stdout_backup);
                libc::close(stderr_backup);
            }
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            stdout_backup,
            stderr_backup,
            file,
        })
    }

    fn finish(&mut self) -> String {
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        let mut output = String::new();
        let _ = self.file.seek(SeekFrom::Start(0));
        let _ = self.file.read_to_string(&mut output);
        output
    }
}

#[cfg(unix)]
impl Drop for OutputCapture {
    fn drop(&mut self) {
        unsafe {
            libc::dup2(self.stdout_backup, libc::STDOUT_FILENO);
            libc::dup2(self.stderr_backup, libc::STDERR_FILENO);
            libc::close(self.stdout_backup);
            libc::close(self.stderr_backup);
        }
    }
}

/// A sweep that left projects behind. It carries the whole report, so the
/// phase line and findings can still be drawn before the command fails.
#[derive(Debug)]
struct RefreshFailed(RefreshReport);

impl std::fmt::Display for RefreshFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let report = &self.0;
        write!(formatter, "{}", exit_reason(&self.clauses()))
    }
}

impl RefreshFailed {
    /// What was left behind, one clause each: projects, then the host store.
    fn clauses(&self) -> Vec<String> {
        let report = &self.0;
        let projects = (report.failed_projects > 0).then(|| {
            format!(
                "{} of {} projects not fully refreshed",
                report.failed_projects, report.project_count
            )
        });
        let user = report
            .user_level_failed
            .then(|| "the user-level store was not refreshed".to_owned());
        projects.into_iter().chain(user).collect()
    }
}

impl std::error::Error for RefreshFailed {}

/// A failed refresh's exit reason, ending with the binary's own state.
fn binary_exit_reason(failed: &RefreshFailed, version: &str, updated: bool) -> String {
    let mut clauses = failed.clauses();
    clauses.push(format!(
        "Cassy {version} is {}",
        if updated { "installed" } else { "current" }
    ));
    exit_reason(&clauses)
}

/// The report behind a refresh result, whether or not it failed.
fn refresh_report(result: &anyhow::Result<RefreshReport>) -> Option<&RefreshReport> {
    match result {
        Ok(report) => Some(report),
        Err(error) => error.downcast_ref::<RefreshFailed>().map(|failed| &failed.0),
    }
}

/// The phase line's result for a sweep: how many projects converged.
fn refresh_phase_result(result: &anyhow::Result<RefreshReport>) -> live::PhaseResult {
    let Some(report) = refresh_report(result) else {
        return live::PhaseResult {
            verdict: Verdict::Error,
            text: "did not finish".to_owned(),
        };
    };
    let total = report.project_count;
    let mut text = if report.failed_projects > 0 {
        format!("{} of {total} failed", report.failed_projects)
    } else if report.user_level_failed {
        "user-level store failed".to_owned()
    } else if report.warned_count > 0 {
        format!("{total} checked")
    } else if total == 1 {
        "1 project refreshed".to_owned()
    } else {
        format!("all {total} refreshed")
    };
    if report.failed_projects > 0 && report.user_level_failed {
        text.push_str(" · user-level store failed");
    }
    if report.warned_count > 0 {
        text.push_str(&format!(
            " · {} {}",
            report.warned_count,
            if report.warned_count == 1 { "warning" } else { "warnings" }
        ));
    }
    if report.skipped_unregistered > 0 {
        text.push_str(&format!(" · {} skipped", report.skipped_unregistered));
    }
    let verdict = if report.failed_count > 0 {
        Verdict::Error
    } else if report.warned_count > 0 || report.skipped_unregistered > 0 {
        Verdict::Warning
    } else {
        Verdict::Ok
    };
    live::PhaseResult { verdict, text }
}

/// Run the sweep as one phase line, then draw what it found.
fn run_refresh_phase(
    steps: &mut UpdateStepTracker,
    cli: &Cli,
    print_json: bool,
    refresh: impl FnOnce() -> anyhow::Result<RefreshReport>,
) -> anyhow::Result<RefreshReport> {
    let result = steps.phase(
        "Projects",
        "finding projects",
        true,
        refresh,
        refresh_phase_result,
        |_, output| output.to_owned(),
    );
    if let Some(report) = refresh_report(&result) {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
            print_sweep(&mut fmt, report, cli.verbose)?;
        } else if print_json && let Some(receipt) = &report.json_receipt {
            // cas-be05: the one document `--json` prints, failed or not.
            println!("{receipt}");
        }
    }
    result
}

/// The findings, then one muted receipt with the count grammar scripts grep.
fn print_sweep(fmt: &mut Formatter<'_>, report: &RefreshReport, verbose: bool) -> io::Result<()> {
    fmt.newline()?;
    if !report.verbose_summary.is_empty() {
        fmt.write_raw(&report.verbose_summary)?;
        fmt.newline()?;
    }
    let shortened = match &report.sweep {
        Some(sweep) => findings::print(fmt, sweep)?,
        None => false,
    };
    for line in receipt_lines(report, usize::from(fmt.width()).clamp(40, 100) - 2) {
        fmt.write_raw("  ")?;
        fmt.receipt(&line)?;
    }
    if !verbose
        && (shortened || report.sweep.as_ref().is_some_and(|sweep| !sweep.findings.is_empty()))
    {
        fmt.write_raw("  ")?;
        fmt.receipt("cas update --verbose shows every project and phase output")?;
    }
    Ok(())
}

/// The machine-readable refresh receipt.
///
/// Split out of the printer so the shape is testable, and so the post-swap
/// child and the in-process path emit exactly the same document (cas-91ba).
fn project_refresh_receipt_json(
    receipts: &[ProjectRefreshReceipt],
    user_level: &ProjectPhase,
    skipped_unregistered: &[SkippedProject],
    hub_transport_error: Option<&str>,
    hub_restart: Option<&super::hub::HubRestartOutcome>,
) -> serde_json::Value {
    let projects = receipts
        .iter()
        .map(|receipt| {
            let mut value = serde_json::json!({
                "project": receipt.project,
                "store": receipt.project.join(".cas"),
                "registered": !receipt.unregistered,
                "migration": receipt.migration.summary(),
                "search_index": receipt.search_index.summary(),
                "skills": receipt.skills.summary(),
                "membership": receipt.membership.summary(),
                "cloud_sync": receipt.cloud.summary(),
            });
            if let Some(maintenance) = &receipt.retired_toml {
                value["retired_toml"] = serde_json::json!(maintenance);
            }
            if !receipt.timings.total().is_zero() {
                value["phase_seconds"] = receipt.timings.json();
            }
            value
        })
        .zip(receipts)
        .map(|(mut project, receipt)| {
            // cas-be05: under --json, what each phase printed, by phase.
            if receipt.documents.iter().any(|(_, documents)| !documents.is_empty()) {
                project["phase_documents"] = receipt
                    .documents
                    .iter()
                    .map(|(phase, documents)| ((*phase).to_owned(), serde_json::json!(documents)))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            project
        })
        .collect::<Vec<_>>();
    let mut receipt = serde_json::json!({
        // cas-91ba: name the binary that actually performed this refresh. A
        // receipt from the pre-update image is what made an operator's first
        // `cas update` look converged when it was not.
        "refresh_binary_version": env!("CARGO_PKG_VERSION"),
        "refresh_status": if hub_restart.is_some_and(|hub| hub.action == "failed")
            || receipts.iter().any(|receipt| receipt.failed())
            || user_level.failed()
        {
            "refresh_failed"
        } else if receipts.iter().any(ProjectRefreshReceipt::warned) {
            "partial"
        } else {
            "complete"
        },
        "projects": projects,
        "user_level_store": {
            "store": user_level_store_root(),
            "status": user_level.summary(),
        },
        // Retained for compatibility with readers of the pre-cas-9d5c
        // receipt, which only ever reported the builtin distribution.
        "user_builtins": user_level.summary(),
        "skipped_unregistered": skipped_unregistered
            .iter()
            .map(|skip| serde_json::json!({
                "project": skip.project,
                "reason": skip.reason,
            }))
            .collect::<Vec<_>>(),
    });
    if let Some(error) = hub_transport_error {
        receipt["hub_transport"] = serde_json::json!({
            "status": "error",
            "message": error,
        });
    }
    if let Some(hub_restart) = hub_restart {
        receipt["hub_restart"] = hub_restart_receipt(hub_restart);
    }
    receipt
}

fn write_refresh_receipt(path: &Path, receipt: &serde_json::Value) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(receipt).context("could not encode refresh receipt")?;
    std::fs::write(path, bytes)
        .with_context(|| format!("could not write refresh receipt {}", path.display()))?;
    Ok(())
}

/// Where a sweep's time went, for `--verbose`: discovery, the project loop, how
/// many ran at once, and what they would have taken one after another.
fn sweep_timing_line(timing: &SweepTiming, receipts: &[ProjectRefreshReceipt]) -> String {
    if timing.jobs == 0 {
        return String::new();
    }
    let serial: Duration = receipts.iter().map(|receipt| receipt.timings.total()).sum();
    let workers = if timing.workers > 0 {
        format!(" ({} in worker processes)", timing.workers)
    } else {
        String::new()
    };
    format!(
        "  time: finding projects {:.1}s · {} projects in {:.1}s, {} at a time{workers} · one after another {:.1}s\n",
        timing.discovery.as_secs_f64(),
        receipts.len(),
        timing.projects.as_secs_f64(),
        timing.jobs,
        serial.as_secs_f64(),
    )
}

/// The compact (non-JSON) refresh summary: the project table, a details
/// block under each project with a warned, failed or dry-run planned phase
/// (every project with `verbose`), the user-level line and skipped projects
/// (cas-8030, cas-937a).
fn render_project_refresh_summary(
    receipts: &[ProjectRefreshReceipt],
    user_level: &ProjectPhase,
    user_details: &str,
    skipped_unregistered: &[SkippedProject],
    verbose: bool,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut warnings = RepeatedWarningCollector::default();
    let mut details = Vec::with_capacity(receipts.len());
    for receipt in receipts {
        let project = project_display_name(&receipt.project, verbose);
        // Collect warnings from every phase, including successful phases whose
        // output is intentionally omitted from the compact transcript.
        warnings.collect_output(&project, &receipt.details);
        let detail = render_project_phase_details(receipt, verbose, &mut warnings, &project);
        let show_detail = verbose
            || [
                &receipt.migration,
                &receipt.search_index,
                &receipt.skills,
                &receipt.membership,
                &receipt.cloud,
            ]
            .into_iter()
            // cas-8030: a skipped phase ("not cloud-linked") is already
            // explained by the table's note, so it earns no details block.
            // A dry run's planned phases do (cas-937a): their block is the
            // only place the compact view says "DRY RUN" and what would run.
            .any(|phase| {
                matches!(
                    phase,
                    ProjectPhase::Warning(_) | ProjectPhase::Failed(_) | ProjectPhase::Planned(_)
                )
            });
        details.push((project, show_detail.then_some(detail)));
    }
    if !user_details.is_empty() {
        let project = "user-level";
        let detail =
            strip_repeated_warning_lines(user_details, &mut warnings, project, verbose, false);
        if verbose && !detail.trim().is_empty() {
            details.push((project.to_owned(), Some(detail)));
        }
    }

    let table_lines = render_project_table_plain(receipts, verbose);
    let mut table_lines = table_lines.lines();
    if let Some(header) = table_lines.next() {
        let _ = writeln!(out, "{header}");
    }
    for ((receipt, row), (project, detail)) in receipts.iter().zip(table_lines).zip(details) {
        let _ = writeln!(out, "{row}");
        if verbose && !receipt.timings.total().is_zero() {
            let _ = writeln!(out, "    {}", receipt.timings.summary());
        }
        if let Some(detail) = detail
            && !detail.trim().is_empty()
        {
            let _ = writeln!(out, "  {project} details:");
            for line in detail.lines().filter(|line| !line.trim().is_empty()) {
                let _ = writeln!(out, "    {line}");
            }
        }
    }

    // The user-level store is host state, so it gets a named line of its own
    // rather than a project row it would otherwise be miscounted in.
    let _ = writeln!(
            out,
        "  [{}] user-level store: {}",
        user_level.status_label().trim_matches(['[', ']']),
        user_level.detail()
    );

    if !skipped_unregistered.is_empty() {
        let _ = writeln!(
            out,
            "  not refreshed (skipped_unregistered): {} — use `cas known-repos forget <path>` for stale registry rows; intentional projects can be registered explicitly",
            skipped_unregistered.len()
        );
        for skip in skipped_unregistered.iter().take(5) {
            let _ = writeln!(out, "    ! {} — {}", skip.project.display(), skip.reason);
        }
        if skipped_unregistered.len() > 5 {
            let _ = writeln!(out, "    … and {} more", skipped_unregistered.len() - 5);
        }
    }
    out.push_str(&warnings.render(verbose));
    out
}

fn with_first_launch_ms(
    mut receipt: serde_json::Value,
    first_launch_ms: Option<u64>,
) -> serde_json::Value {
    if let Some(first_launch_ms) = first_launch_ms {
        receipt["binary_first_launch_ms"] = serde_json::json!(first_launch_ms);
    }
    receipt
}

/// Prefix every `schema_status` receipt with the store it actually migrated.
///
/// Without this a `CAS_ROOT` override, a user-level phase, and a project phase
/// all emit byte-identical lines, so an operator reading the receipt cannot
/// tell which store moved — the exact ambiguity behind the "says applied but
/// didn't" report in cas-9d5c.
fn schema_status_json(store: Option<&Path>, body: &str) -> String {
    let store = match store {
        Some(path) => serde_json::Value::String(path.display().to_string()),
        None => serde_json::Value::Null,
    };
    format!(r#"{{"store":{store},{body}}}"#)
}

/// Run schema migrations only
fn run_schema_migrations(
    args: &UpdateArgs,
    cli: &Cli,
    cas_root_param: Option<&Path>,
) -> anyhow::Result<()> {
    // cas_root is optional - if not provided, Cassy is not initialized
    let cas_root = match cas_root_param {
        Some(path) => path.to_path_buf(),
        None => {
            if cli.json {
                println!(
                    "{}",
                    schema_status_json(
                        None,
                        r#""schema_status":"not_initialized","migrations_applied":0"#
                    )
                );
            } else {
                let mut out = io::stdout();
                let theme = ActiveTheme::default();
                let mut fmt = Formatter::stdout(&mut out, theme);
                fmt.warning("Cassy not initialized in this directory")?;
                fmt.write_raw("  Run ")?;
                fmt.write_accent("cas init")?;
                fmt.write_raw(" to initialize")?;
                fmt.newline()?;
            }
            return Ok(());
        }
    };

    let project_root = cas_root.parent().unwrap_or(&cas_root);

    // Verify the database is initialized before attempting migrations
    let db_path = cas_root.join("cas.db");
    if db_path.exists() {
        let conn = rusqlite::Connection::open(&db_path)?;
        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('entries', 'rules', 'tasks')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        // cas-3af4: a legacy store (rules/entries from before the task store
        // and the migration ledger) is still ours. Install the missing base
        // tables so the migration chain can bring it current, instead of
        // calling it uninitialized, reporting the phase ok, and leaving the
        // skills phase to fail on a column a migration adds.
        let legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('entries', 'rules')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let table_count = if table_count < 3 && legacy > 0 && !args.dry_run {
            crate::migration::ensure_base_schemas(&conn)
                .context("install the base tables of a legacy store")?;
            3
        } else {
            table_count
        };
        drop(conn);
        if table_count < 3 {
            if cli.json {
                println!(
                    "{}",
                    schema_status_json(
                        Some(&cas_root),
                        r#""schema_status":"not_initialized","migrations_applied":0"#
                    )
                );
            } else {
                let mut out = io::stdout();
                let theme = ActiveTheme::default();
                let mut fmt = Formatter::stdout(&mut out, theme);
                fmt.warning("Cassy database not initialized")?;
                fmt.write_raw("  Run ")?;
                fmt.write_accent("cas init")?;
                fmt.write_raw(" to initialize")?;
                fmt.newline()?;
            }
            return Ok(());
        }
    }

    let status = check_migrations(&cas_root)?;

    // Build transaction with all pending changes
    let tx = build_update_transaction(project_root, &cas_root, &status, args.keep_backup);

    if args.dry_run {
        let claude_dir = project_root.join(".claude");
        let codex_dir = project_root.join(".codex");
        return show_enhanced_dry_run(&tx, &status, &claude_dir, &codex_dir, cli);
    }

    if !tx.has_changes() {
        if cli.json {
            println!(
                "{}",
                schema_status_json(
                    Some(&cas_root),
                    &format!(
                        r#""schema_status":"up_to_date","current_version":{},"migrations_applied":0"#,
                        status.current_version
                    )
                )
            );
        } else {
            let mut out = io::stdout();
            let theme = ActiveTheme::default();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.success(&format!(
                "Schema up to date (v{}) — {}",
                status.current_version,
                cas_root.display()
            ))?;
        }
        return Ok(());
    }

    // Create backup before making changes
    let mut tx = tx;
    if !cli.json {
        let mut out = io::stdout();
        let theme = ActiveTheme::default();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.write_accent("\u{2192} ")?;
        fmt.write_raw("Creating backup...")?;
        fmt.newline()?;
    }
    tx.backup()?;
    if let Some(backup_dir) = tx.backup_dir() {
        if !cli.json {
            let mut out = io::stdout();
            let theme = ActiveTheme::default();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.write_raw("  ")?;
            fmt.success(&format!("Backup created at {}", backup_dir.display()))?;
        }
    }

    if !cli.json && tx.migration_count() > 0 {
        let mut out = io::stdout();
        let theme = ActiveTheme::default();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.write_accent("\u{2192} ")?;
        fmt.write_raw(&format!(
            "Running {} schema migration(s)...",
            tx.migration_count()
        ))?;
        fmt.newline()?;
    }

    // Run migrations
    let result = run_migrations(&cas_root, false)?;

    // Check if migrations succeeded
    if !result.errors.is_empty() {
        // Migrations failed - rollback
        if !cli.json {
            let mut out = io::stdout();
            let theme = ActiveTheme::default();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.warning("Migration errors detected, rolling back...")?;
            for (name, error) in &result.errors {
                fmt.write_raw("  ")?;
                fmt.error(&format!("{name} - {error}"))?;
            }
        }
        tx.rollback()?;
        if !cli.json {
            let mut out = io::stdout();
            let theme = ActiveTheme::default();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.success("Rolled back to backup")?;
        }
        anyhow::bail!("Migration failed, changes rolled back");
    }

    // Apply file changes
    if tx.file_change_count() > 0 {
        if !cli.json {
            let mut out = io::stdout();
            let theme = ActiveTheme::default();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.write_accent("\u{2192} ")?;
            fmt.write_raw(&format!(
                "Applying {} file change(s)...",
                tx.file_change_count()
            ))?;
            fmt.newline()?;
        }
        if let Err(e) = tx.apply_file_changes() {
            // File changes failed - rollback
            if !cli.json {
                let mut out = io::stdout();
                let theme = ActiveTheme::default();
                let mut fmt = Formatter::stdout(&mut out, theme);
                fmt.error(&format!("File update failed: {e}"))?;
                fmt.write_accent("\u{2192} ")?;
                fmt.write_raw("Rolling back...")?;
                fmt.newline()?;
            }
            tx.rollback()?;
            if !cli.json {
                let mut out = io::stdout();
                let theme = ActiveTheme::default();
                let mut fmt = Formatter::stdout(&mut out, theme);
                fmt.success("Rolled back to backup")?;
            }
            anyhow::bail!("File update failed, changes rolled back: {e}");
        }
    }

    // Success - commit transaction
    tx.commit()?;
    let final_status = check_migrations(&cas_root)?;

    if cli.json {
        let applied_json: Vec<String> = result
            .applied_names
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect();

        println!(
            "{}",
            schema_status_json(
                Some(&cas_root),
                &format!(
                    r#""schema_status":"updated","current_version":{},"migrations_applied":{},"applied":[{}],"files_updated":{}"#,
                    final_status.current_version,
                    result.applied_count,
                    applied_json.join(","),
                    tx.file_change_count()
                )
            )
        );
    } else {
        let mut out = io::stdout();
        let theme = ActiveTheme::default();
        let mut fmt = Formatter::stdout(&mut out, theme);

        for name in &result.applied_names {
            fmt.write_raw("  ")?;
            fmt.success(name)?;
        }

        fmt.newline()?;
        fmt.success(&format!(
            "Schema updated to v{} — {}",
            final_status.current_version,
            cas_root.display()
        ))?;

        if args.keep_backup {
            if let Some(backup_dir) = tx.backup_dir() {
                fmt.write_raw("  ")?;
                fmt.info(&format!("Backup kept at {}", backup_dir.display()))?;
            }
        }
    }

    Ok(())
}

pub(super) fn strip_deleted_suffix(path: std::path::PathBuf) -> std::path::PathBuf {
    let Some(path_str) = path.to_str() else {
        return path;
    };
    path_str
        .strip_suffix(" (deleted)")
        .map(std::path::PathBuf::from)
        .unwrap_or(path)
}

/// Numbered phases of one `cas update` run, each drawn as one phase line
/// (cas-0aa5; see `update/live.rs`).
struct UpdateStepTracker {
    total: usize,
    current: usize,
    enabled: bool,
}

impl UpdateStepTracker {
    fn new(total: usize, enabled: bool) -> Self {
        Self {
            total,
            current: 0,
            enabled,
        }
    }

    /// Continue a run another process started: the post-swap child is the
    /// second phase of its parent's update.
    fn resuming(done: usize, total: usize, enabled: bool) -> Self {
        Self {
            total,
            current: done,
            enabled,
        }
    }

    /// A phase whose result is simply "done": its own output follows its line.
    fn run<T, F>(&mut self, label: &str, f: F) -> anyhow::Result<T>
    where
        F: FnOnce() -> anyhow::Result<T>,
    {
        self.phase(
            label,
            "working",
            true,
            f,
            |result| live::PhaseResult {
                verdict: if result.is_ok() { Verdict::Ok } else { Verdict::Error },
                text: if result.is_ok() { "done" } else { "failed" }.to_owned(),
            },
            |_, output| output.to_owned(),
        )
    }

    /// Run one phase on its line. With `capture`, everything the phase prints
    /// is held until its result is drawn, then `keep` chooses what still adds
    /// to that result. Without it (an interactive prompt needs the terminal)
    /// the phase prints freely between its start and result lines.
    fn phase<T>(
        &mut self,
        label: &str,
        doing: &str,
        capture: bool,
        f: impl FnOnce() -> anyhow::Result<T>,
        result: impl FnOnce(&anyhow::Result<T>) -> live::PhaseResult,
        keep: impl FnOnce(&anyhow::Result<T>, &str) -> String,
    ) -> anyhow::Result<T> {
        self.current += 1;
        if !self.enabled {
            return f();
        }
        let counter = format!("[{}/{}]", self.current, self.total);
        let started_at = Instant::now();
        let mode = OutputMode::detect();
        let animate = capture && live::can_animate();
        if !animate {
            print_phase_line(None, &counter, label, doing, None)?;
        }
        let (value, output) = if capture {
            let live_line = animate
                .then(terminal_handle)
                .flatten()
                .map(|terminal| {
                    live::LiveLine::start(
                        terminal,
                        mode,
                        counter.clone(),
                        label.to_owned(),
                        doing.to_owned(),
                    )
                });
            let (value, output) = capture_phase(true, f);
            if let Some(line) = live_line {
                line.finish();
            }
            (value, output)
        } else {
            live::set_open_phase(Some((mode, counter.clone(), label.to_owned())));
            let value = f();
            live::set_open_phase(None);
            (value, String::new())
        };
        let shown = result(&value);
        print_phase_line(
            Some(shown.verdict),
            &counter,
            label,
            &shown.text,
            Some(started_at.elapsed()),
        )?;
        let kept = keep(&value, &output);
        print_indented(&kept)?;
        value
    }
}

/// The real terminal, held open while the phase's own stdout is captured.
pub(super) fn terminal_handle() -> Option<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        let fd = unsafe { libc::dup(libc::STDOUT_FILENO) };
        (fd >= 0).then(|| unsafe { std::fs::File::from_raw_fd(fd) })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn print_phase_line(
    mark: Option<Verdict>,
    counter: &str,
    label: &str,
    text: &str,
    elapsed: Option<Duration>,
) -> io::Result<()> {
    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
    live::render_line(&mut fmt, mark, None, counter, label, text, elapsed)?;
    fmt.newline()?;
    fmt.flush()
}

/// Output a phase printed that its result line does not already say.
fn print_indented(output: &str) -> io::Result<()> {
    let mut out = io::stdout();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        writeln!(out, "  {}", line.trim_end())?;
    }
    out.flush()
}

fn format_elapsed(duration: Duration) -> String {
    if duration.as_secs() >= 60 {
        let mins = duration.as_secs() / 60;
        let secs = duration.as_secs() % 60;
        format!("{mins}m {secs}s")
    } else if duration.as_millis() >= 1000 {
        format!("{:.1}s", duration.as_secs_f64())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

#[cfg(test)]
#[path = "update_tests/tests.rs"]
mod tests;
