//! Doctor command - diagnostics and repair

use clap::Args;
use semver::Version;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::bounded_process::{Command, Deadline, run_command};
use crate::builtins::{project_contains_js_ts, project_contains_typescript};
use crate::claude_lsp::binary_on_path;
use crate::cli::Cli;
use crate::config::Config;
use crate::hybrid_search::SearchIndex;
use crate::migration::{check_migrations, detector::get_schema_summary, run_migrations};
use crate::store::{
    StoreType, detect_store_type, open_agent_store, open_rule_store, open_store, open_task_store,
};
use crate::types::RuleStatus;

use cloud_sync::{
    cloud_pull_freshness_check, cloud_queue_check, cloud_team_only_check, memory_fold_conflict_check,
    pull_id_collision_check, sync_warning_checks, unauthored_pull_check,
};
use config_repair::config_repair_fix;
use dependencies::{dangling_dependency_autofix, dependency_endpoint_health, task_health_check};
use factory_checks::{
    delivery_retries_check, factory_supervisor_checks, prompt_hook_check, session_start_budget_check,
    supervisor_relay_check,
};
use foreign_rows::{
    foreign_rows_check, foreign_rows_check_with_classifier_error, output_foreign_rows_detail,
    run_cloud_row_quarantine,
};
use github::{
    github_origin_check, issue_repositories_check, lesson_recurrence_check, shipped_issues_check,
};
use host::{host_autofix, host_checks, host_summary};
use indexes::{
    code_index_autofix, code_index_copies_autofix, embedding_drain_check,
    gather_code_index_copies_check, gather_embedding_drain_state, gather_history_index_state,
    gather_symbol_index_state, history_index_check, legacy_index_autofix, legacy_search_index_check,
    legacy_versioned_search_index_check, search_index_autofix, symbol_index_check,
};
use integrations::{
    integration_checks, violet_channel_check, violet_claim_check, violet_consumer_check,
    violet_wake_check,
};
use managed_project::{
    managed_commits_check, managed_file_drift_check, root_projection_autofix, root_projection_check,
};
use mcp_checks::check_claude_code_mcp;
#[cfg(feature = "mcp-proxy")]
use mcp_checks::{proxy_stdio_commands_check, proxy_upstream_reachability_check};
use project_identity::{
    canonical_alias_checks, canonical_alias_fix, canonical_id_checks, cloud_identity_metadata_checks,
    registered_project_root_checks,
};
use report::{PhaseRecorder, output_checks, output_checks_timed};
use store_checks::{memory_decay_check, schema_check, schema_tables_check};
use user_skills::stale_user_skills_autofix;

mod accounts;
mod backlog_hygiene;
mod cloud_sync;
mod communication;
mod config_repair;
mod dependencies;
mod factory_checks;
mod foreign_rows;
mod git_hooks;
mod github;
mod host;
mod idle_sync;
mod indexes;
mod integrations;
mod journeys;
mod language_servers;
mod managed_project;
mod mcp_checks;
mod memory_secrets;
mod project_identity;
#[cfg(feature = "mcp-proxy")]
mod provisioned_mcp;
mod removed_mcp;
mod report;
#[cfg(feature = "mcp-proxy")]
mod retired_tools;
mod slack_transport;
mod store_checks;
mod user_skills;
mod worker_names;

pub(crate) use git_hooks::verify_git_hooks_path;

#[derive(Args, Debug, Clone)]
pub struct DoctorArgs {
    /// Apply safe fixes and run consent-fix dry runs (config repair, cloud
    /// purge/quarantine, index repair). Destructive fixes require `--yes` in
    /// non-interactive mode; plain `--fix` previews them. In a terminal,
    /// doctor may offer safe automatic repairs once; consent and human-review
    /// findings remain unchanged unless explicitly confirmed.
    #[arg(long)]
    pub fix: bool,

    /// Show host-scoped checks only.
    #[arg(long)]
    pub host: bool,

    /// Report cross-project ("foreign") task rows in this project's database
    /// in full detail, instead of running the other diagnostics (cas-fc6fa /
    /// GH #133). Read-only: every database is opened read-only and nothing is
    /// deleted. Rows are matched on `(id, title)` — never on id alone, because
    /// 4-hex task ids collide across projects.
    #[arg(long)]
    pub foreign_rows: bool,

    /// Quarantine this project's unattributed task rows (cas-4342 / GH #701):
    /// rows replicated here by the `cas-ed15` pull leak whose home project
    /// cannot be established from any database on this host. Quarantine is
    /// local and reversible — the row is hidden from the board and never
    /// pushed, but is left byte-for-byte intact and stays readable by id.
    ///
    /// Reports the plan and changes nothing unless `--yes` is also passed.
    #[arg(long)]
    pub fix_cloud_rows: bool,

    /// Release every locally quarantined row (the reverse of
    /// `--fix-cloud-rows`). Reports the plan; applies only with `--yes`.
    #[arg(long)]
    pub release_cloud_rows: bool,

    /// Apply the reported consent-fix plan instead of only printing it. In a
    /// TTY, doctor asks once when this is omitted.
    #[arg(long)]
    pub yes: bool,
}

struct Check {
    name: String,
    status: CheckStatus,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckGroup {
    Host,
    Store,
    Indexes,
    Cloud,
    Config,
    Integrations,
}

impl CheckGroup {
    fn label(self) -> &'static str {
        match self {
            Self::Host => "Host",
            Self::Store => "Store",
            Self::Indexes => "Indexes",
            Self::Cloud => "Cloud",
            Self::Config => "Config",
            Self::Integrations => "Integrations",
        }
    }

    fn json_name(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Store => "store",
            Self::Indexes => "indexes",
            Self::Cloud => "cloud",
            Self::Config => "config",
            Self::Integrations => "integrations",
        }
    }

    fn for_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "host"
            | "user-level store"
            | "known repos"
            | "canonical id collision"
            | "host proxy"
            | "hub service"
            | "hub transport"
            | "hub supervised but not publishable"
            | "registered project roots"
            | "host user skills"
            | "host install parity"
            | "slack transport"
            | "account links"
            | "hub idle sync" => Self::Host,
            "user skills" | "scratchpad policy" => Self::Config,
            "legacy search index"
            | "pre-versioned search index"
            | "search index"
            | "symbol index"
            | "embedding drain"
            | "embeddings"
            | "code index copies"
            | "code history index" => Self::Indexes,
            "canonical id"
            | "cloud identity metadata"
            | "project aliases"
            | "cloud sync queue"
            | "cloud idle sync"
            | "cross-project rows"
            | "foreign knowledge pages"
            | "supervisor relay"
            | "delivery retries"
            | "communication slos" => Self::Cloud,
            "configuration"
            | "config repair"
            | "mcp config"
            | "mcp stdio upstreams"
            | "mcp upstream reachability"
            | "retired mcp references"
            | "removed mcp servers"
            | "sync target"
            | "models"
            | "git hooks path"
            | "fallow"
            | "fallow-type-aware"
            | "rust analysis tools"
            | "sessionstart budget"
            | "managed commits" => Self::Config,
            "issue repositories" | "shipped issues" | "release-tagged issues" | "journey registry" => Self::Config,
            "integrations" | "violet" | "violet wake" | "violet claims"
            | "violet consumers" | "violet channels" | "github origin" => {
                Self::Integrations
            }
            name if name.starts_with("integration") => Self::Integrations,
            name if name.starts_with("language server") => Self::Config,
            name if name.starts_with("provisioned mcp") => Self::Config,
            _ => Self::Store,
        }
    }
}

impl Check {
    fn new(name: impl Into<String>, status: CheckStatus, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            message: message.into(),
        }
    }

    fn group(&self) -> CheckGroup {
        CheckGroup::for_name(&self.name)
    }

    /// Split operator guidance from the short diagnostic while retaining the
    /// original message for verbose output. Existing checks historically
    /// embedded their actionable command in `message`; keeping that source
    /// shape here lets every producer migrate without changing its verdict.
    fn parts(&self) -> (String, Option<String>) {
        const REMEDIATION_MARKERS: &[&str] = &[
            "; Run `",
            ". Run `",
            ". Run:\n",
            ". Review ",
            ". Do not treat ",
            "; repair ",
            "; run `",
            ". run `",
            "— run `",
        ];
        let Some((index, _marker)) = REMEDIATION_MARKERS
            .iter()
            .filter_map(|marker| self.message.find(marker).map(|index| (index, *marker)))
            .min_by_key(|(index, _)| *index)
        else {
            return (self.message.clone(), None);
        };
        let message = self.message[..index].trim_end().to_string();
        let remediation = self.message[index..]
            .trim_start_matches([';', '.', ' ', '—'])
            .to_string();
        (message, (!remediation.is_empty()).then_some(remediation))
    }
}

enum CheckStatus {
    Ok,
    Info,
    Warning,
    Error,
}

fn parse_fallow_version(output: &str) -> Option<Version> {
    let mut words = output.split_whitespace();
    let version = match words.next()? {
        "fallow" => words.next()?,
        version => version,
    };
    Version::parse(version.trim_start_matches('v')).ok()
}

const FALLOW_INSTALL: &str = "npm i -g fallow@latest fallow-type-aware@latest";

fn fallow_check(version: Option<Version>) -> Check {
    let (status, message) = match version {
        Some(version) if version >= Version::new(4, 1, 0) => {
            (CheckStatus::Info, format!("Fallow {version} is available"))
        }
        Some(version) => (
            CheckStatus::Warning,
            format!("Fallow {version} is older than 4.1.0. Run `{FALLOW_INSTALL}`"),
        ),
        None => (
            CheckStatus::Warning,
            format!("Fallow is missing or did not report a version. Run `{FALLOW_INSTALL}`"),
        ),
    };
    Check::new("fallow", status, message)
}

fn probe_fallow_version() -> Option<Version> {
    let timeout = Duration::from_secs(2);
    let output = run_command(
        Command::new("fallow").arg("--version"),
        Deadline::after(timeout),
        timeout,
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_fallow_version(&String::from_utf8_lossy(&output.stdout))
}

fn code_analysis_checks(
    project_root: &Path,
    fallow_version: impl FnOnce() -> Option<Version>,
    on_path: impl Fn(&str) -> bool,
) -> Vec<Check> {
    let mut checks = Vec::new();
    let typescript = project_root.join("tsconfig.json").is_file()
        || project_contains_typescript(project_root);
    if typescript
        || project_root.join("package.json").is_file()
        || project_contains_js_ts(project_root)
    {
        checks.push(fallow_check(fallow_version()));
        if typescript && !on_path("fallow-type-aware") {
            checks.push(Check::new(
                "fallow-type-aware",
                CheckStatus::Warning,
                format!("fallow-type-aware was not found on PATH for this TypeScript project. Run `{FALLOW_INSTALL}`"),
            ));
        }
    }
    if project_root.join("Cargo.toml").is_file() {
        let missing: Vec<_> = ["cargo-fallow", "cargo-shear"]
            .into_iter()
            .filter(|tool| !on_path(tool))
            .collect();
        let (status, message) = if missing.is_empty() {
            (CheckStatus::Info, "cargo-fallow and cargo-shear are on PATH".to_string())
        } else {
            (
                CheckStatus::Warning,
                format!(
                    "Missing from PATH: {}. Run `cargo install cargo-fallow cargo-shear`",
                    missing.join(", ")
                ),
            )
        };
        checks.push(Check::new("Rust analysis tools", status, message));
    }
    checks
}

fn extended_autofixes(root: &Path) -> Vec<Check> { [host_autofix(), code_index_autofix(root), code_index_copies_autofix(root), search_index_autofix(root), root_projection_autofix(root.parent().unwrap_or(root))].into_iter().flatten().collect() }

fn offer_tty_autofix(root: &Path) -> bool {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() { return false; }
    let state = gather_symbol_index_state(root);
    let candidate = matches!(symbol_index_check(state, chrono::Utc::now()).status, CheckStatus::Warning)
        || !crate::hybrid_search::tantivy_index_dir(root).is_dir()
        || matches!(root_projection_check(root.parent().unwrap_or(root)).status, CheckStatus::Warning);
    if !candidate { return false; }
    print!("doctor found safe automatic fixes; apply now? [y/N] ");
    let _ = std::io::stdout().flush();
    let raw = crossterm::terminal::enable_raw_mode().is_ok();
    let yes = if raw {
        let event = crossterm::event::read().ok();
        let _ = crossterm::terminal::disable_raw_mode();
        matches!(event, Some(crossterm::event::Event::Key(key)) if matches!(key.code, crossterm::event::KeyCode::Char('y' | 'Y')))
    } else { let mut b = [0]; std::io::stdin().read_exact(&mut b).is_ok() && matches!(b[0], b'y' | b'Y') };
    println!(); yes
}

fn confirm_doctor_consent(cli: &Cli, yes: bool, summary: &str) -> bool {
    if yes || cli.json || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return yes;
    }
    eprint!("{summary} Apply? [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub fn execute(args: &DoctorArgs, cli: &Cli, cas_root: Option<&Path>) -> anyhow::Result<()> {
    let started = Instant::now();
    let mut checks = Vec::new();
    // GH #700: doctor took 76s across 30 checks with no way to tell which one
    // spent it. Every block below closes with a `mark`, so `--verbose` and
    // `--json` can name the cost instead of leaving the operator to guess.
    let mut recorder = PhaseRecorder::new();
    let mut resolved_cas_root = cas_root.map(Path::to_path_buf);

    if args.host {
        let host_root = crate::store::known_repos::host_cas_dir();
        if args.fix {
            if let Some(check) = host_autofix() {
                checks.push(check);
            }
            if let Some(check) = stale_user_skills_autofix(args, cli) {
                checks.push(check);
            }
            checks.extend(accounts::autofix(args.yes, cli));
        }
        checks.extend(host_checks(None));
        recorder.mark("host checks", &checks);
        return output_checks_timed(&checks, recorder.per_check(), recorder.phases(), cli, started.elapsed(), Some(&host_root));
    }

    if args.fix && cli.json && resolved_cas_root.is_none() {
        anyhow::bail!(
            "`cas doctor --fix --json` is not supported before initialization. Run `cas init --yes` first or omit `--json`."
        );
    }

    if args.fix {
        if resolved_cas_root.is_none() {
            // doctor --fix runs init non-interactively in the background;
            // `no_integrations: true` ensures no platform MCP calls or
            // prompts are issued during a diagnostic run.
            let init_args = crate::cli::init::InitArgs {
                yes: true,
                no_integrations: true,
                ..Default::default()
            };
            match crate::cli::init::execute(&init_args, cli) {
                Ok(()) => {
                    resolved_cas_root = crate::store::find_cas_root().ok();
                    if let Some(path) = &resolved_cas_root {
                        checks.push(Check {
                            name: "auto-fix".to_string(),
                            status: CheckStatus::Ok,
                            message: format!("Initialized Cassy at {}", path.display()),
                        });
                    } else {
                        checks.push(Check {
                            name: "auto-fix".to_string(),
                            status: CheckStatus::Warning,
                            message: "Initialization ran but Cassy root could not be resolved."
                                .to_string(),
                        });
                    }
                }
                Err(e) => {
                    checks.push(Check {
                        name: "auto-fix".to_string(),
                        status: CheckStatus::Error,
                        message: format!("Failed to initialize Cassy: {e}"),
                    });
                    return output_checks(
                        &checks,
                        cli,
                        started.elapsed(),
                        resolved_cas_root.as_deref(),
                    );
                }
            }
        }

        if let Some(path) = &resolved_cas_root {
            match check_migrations(path) {
                Ok(status) if status.has_pending() => match run_migrations(path, false) {
                    Ok(applied) => checks.push(Check {
                        name: "auto-fix".to_string(),
                        status: CheckStatus::Ok,
                        message: format!(
                            "Applied {} pending schema migration(s)",
                            applied.applied_count
                        ),
                    }),
                    Err(e) => checks.push(Check {
                        name: "auto-fix".to_string(),
                        status: CheckStatus::Warning,
                        message: format!("Failed to apply pending migrations: {e}"),
                    }),
                },
                Ok(_) => {}
                Err(e) => checks.push(Check {
                    name: "auto-fix".to_string(),
                    status: CheckStatus::Warning,
                    message: format!("Could not check migrations before fix: {e}"),
                }),
            }

            if let Some(check) = legacy_index_autofix(path) {
                checks.push(check);
            }

            if let Some(check) = dangling_dependency_autofix(path) {
                checks.push(check);
            }
            checks.extend(extended_autofixes(path));
            if let Some(check) = stale_user_skills_autofix(args, cli) {
                checks.push(check);
            }
            if let Some(check) = removed_mcp::autofix(path, args.yes, cli) {
                checks.push(check);
            }
        }
        checks.extend(accounts::autofix(args.yes, cli));
    }

    if !args.fix && !args.foreign_rows && !args.fix_cloud_rows && !args.release_cloud_rows
        && !cli.json && let Some(path) = resolved_cas_root.as_deref() && offer_tty_autofix(path)
    { checks.extend(extended_autofixes(path)); }

    recorder.mark("startup", &checks);
    // Check 1: .cas directory exists
    let cas_root = match resolved_cas_root {
        Some(path) => {
            checks.push(Check {
                name: "cas directory".to_string(),
                status: CheckStatus::Ok,
                message: format!("Found at {}", path.display()),
            });
            path
        }
        None => {
            checks.push(Check {
                name: "cas directory".to_string(),
                status: CheckStatus::Error,
                message: "Not found. Run 'cas init' (or 'cas doctor --fix').".to_string(),
            });

            return output_checks(
                &checks,
                cli,
                started.elapsed(),
                resolved_cas_root.as_deref(),
            );
        }
    };

    recorder.mark("cas directory", &checks);
    let project_root = cas_root.parent().unwrap_or(Path::new("."));
    let host = host_checks(Some(project_root));
    if cli.full { checks.extend(host); } else { checks.push(host_summary(&host)); }
    recorder.mark("host checks", &checks);
    if let Some(check) = github_origin_check(project_root) { checks.push(check); }
    recorder.mark("GitHub origin", &checks);
    checks.extend(git_hooks::checks(project_root));
    recorder.mark("Git hooks path", &checks);
    checks.extend(language_servers::checks(project_root));
    recorder.mark("language servers", &checks);
    checks.extend(code_analysis_checks(project_root, probe_fallow_version, |tool| {
        binary_on_path(tool).is_some()
    }));
    recorder.mark("code analysis tools", &checks);
    let browser = super::integrate::agent_browser::verify(&cas_root);
    let configured = cas_root.join("agent-browser").exists();
    checks.push(Check {
        name: "agent-browser".to_owned(),
        status: match &browser {
            Ok(_) => CheckStatus::Ok,
            Err(_) if configured => CheckStatus::Warning,
            Err(_) => CheckStatus::Info,
        },
        message: match browser {
            Ok(status) => status.summary(),
            Err(error) => format!("{error:#}"),
        },
    });
    recorder.mark("agent-browser", &checks);
    if let Some(check) = managed_commits_check(project_root) { checks.push(check); }
    checks.push(managed_file_drift_check(project_root));
    recorder.mark("managed file drift", &checks);
    checks.push(prompt_hook_check(&cas_root));
    recorder.mark("prompt hook", &checks);
    checks.push(session_start_budget_check());
    recorder.mark("SessionStart budget", &checks);
    // Check 2: Store type and database
    let store_type = detect_store_type(&cas_root);
    match store_type {
        StoreType::Sqlite => {
            let db_path = cas_root.join("cas.db");
            if db_path.exists() {
                checks.push(Check {
                    name: "database".to_string(),
                    status: CheckStatus::Ok,
                    message: "SQLite database found".to_string(),
                });
            } else {
                checks.push(Check {
                    name: "database".to_string(),
                    status: CheckStatus::Error,
                    message: "SQLite database missing".to_string(),
                });
            }
        }
        StoreType::Markdown => {
            checks.push(Check {
                name: "database".to_string(),
                status: CheckStatus::Warning,
                message: "Using legacy markdown storage."
                    .to_string(),
            });
        }
    }

    recorder.mark("store and database", &checks);
    // Check 3: Schema migrations
    checks.push(schema_check(&cas_root));

    recorder.mark("schema migrations", &checks);
    // Check 3a: Undelivered supervisor lifecycle relays (cas-7787, GH #160).
    //
    // A relay that dies without transport is a factory failure that used to
    // leave no trace at all: the durable event looked healthy (stamped
    // `prompt_delivered_at`), the queue row read `suppressed_idle` like any
    // benign dedup, and nothing told anyone the supervisor had not been
    // reached. Surfacing it here — as a WARNING, not an Ok line — is what
    // makes "the relay is silent" distinguishable from "there was nothing to
    // relay".
    checks.push(supervisor_relay_check(&cas_root));

    // Every active factory session needs exactly one live durable supervisor
    // row. Otherwise logical handoffs and verification recovery have nowhere
    // to route even while the supervisor pane itself exists.
    match open_agent_store(&cas_root).and_then(|store| Ok(store.list(None)?)) {
        Ok(agents) => {
            checks.extend(factory_supervisor_checks(&agents));
            // The per-session checks above each pass in isolation while two
            // supervisors quietly share one clone's `.cas/` state, which is
            // exactly the reap-the-other's-workers hazard (GH #699). Cross
            // the sessions and say so.
            if let Some(warning) = crate::factory_supervisor_overlap::shared_clone_warning(
                &agents,
                &cas_root,
                chrono::Utc::now(),
            ) {
                checks.push(Check {
                    name: "factory session overlap".to_string(),
                    status: CheckStatus::Warning,
                    message: warning,
                });
            }
        }
        Err(error) => checks.push(Check {
            name: "factory supervisors".to_string(),
            status: CheckStatus::Warning,
            message: format!("cannot inspect registered factory supervisors: {error}"),
        }),
    }

    recorder.mark("supervisor relays", &checks);
    // Check 3a-ii: messages the factory keeps failing to hand over
    // (cas-94a1, GH #169).
    //
    // The read side that makes `delivery_attempts` worth writing. A row still
    // pending after several spent attempts is the earliest honest signal that
    // a recipient is unreachable — visible here BEFORE the row exhausts its
    // budget and dies, which is the only window in which anyone can act.
    checks.push(delivery_retries_check(&cas_root));
    checks.push(communication::check(&cas_root));
    // cas-e8d1 (GH #1233): open work the record says is done.
    checks.push(backlog_hygiene::check(&cas_root));
    // cas-dc08 (N1): worker names that share a factory/ branch namespace.
    checks.push(worker_names::check(&cas_root));

    recorder.mark("message handoff", &checks);
    // Check 3b: Schema details (tables and columns). An unreadable schema is a
    // warning, not a skipped check: silence here would look exactly like all
    // required tables being present.
    match get_schema_summary(&cas_root) {
        Ok(summary) => checks.push(schema_tables_check(&summary)),
        Err(error) => checks.push(Check {
            name: "tables".to_string(),
            status: CheckStatus::Warning,
            message: format!("cannot check expected tables: {error}"),
        }),
    }

    recorder.mark("schema tables", &checks);
    // Check 4: Store can be opened
    match open_store(&cas_root) {
        Ok(store) => match store.list() {
            Ok(entries) => {
                checks.push(Check {
                    name: "entry store".to_string(),
                    status: CheckStatus::Ok,
                    message: format!("{} entries accessible", entries.len()),
                });
            }
            Err(e) => {
                checks.push(Check {
                    name: "entry store".to_string(),
                    status: CheckStatus::Error,
                    message: format!("Cannot list entries: {e}"),
                });
            }
        },
        Err(e) => {
            checks.push(Check {
                name: "entry store".to_string(),
                status: CheckStatus::Error,
                message: format!("Cannot open store: {e}"),
            });
        }
    }

    checks.push(memory_secrets::check(&cas_root));

    recorder.mark("store open", &checks);
    // Check 4: Search index
    checks.push(legacy_search_index_check(&cas_root));
    if let Some(check) = legacy_versioned_search_index_check(&cas_root) {
        checks.push(check);
    }
    let index_dir = crate::hybrid_search::tantivy_index_dir(&cas_root);
    if index_dir.exists() {
        match SearchIndex::open(&index_dir) {
            Ok(_) => {
                checks.push(Check {
                    name: "search index".to_string(),
                    status: CheckStatus::Ok,
                    message: format!("Tantivy index accessible at {}", index_dir.display()),
                });
            }
            Err(e) => {
                checks.push(Check {
                    name: "search index".to_string(),
                    status: CheckStatus::Warning,
                    message: format!("Index may need rebuild: {e}; Run a search to rebuild it"),
                });
            }
        }
    } else {
        checks.push(Check {
            name: "search index".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "Index not found at {}. Will be created on first search; Run a search to build it",
                index_dir.display()
            ),
        });
    }

    recorder.mark("search index", &checks);
    // Check 4b: symbol index lag (cas-499c).
    //
    // The daemon only indexes code while it is idle (operator ruling: that gate stays), so on a
    // busy machine catch-up can trail by days. Without a line here that lag is invisible and
    // `code_search` returning thin results looks like a bug rather than a queue.
    checks.push(symbol_index_check(
        gather_symbol_index_state(&cas_root),
        chrono::Utc::now(),
    ));

    recorder.mark("symbol index", &checks);
    // Check 4b': one code index per project (cas-8256). Factory worktrees used
    // to index full copies into the shared store and never removed them.
    checks.push(gather_code_index_copies_check(&cas_root));
    recorder.mark("code index copies", &checks);
    // Check 4c: the embedding drain (EPIC cas-6212 / cas-db6e, M7).
    //
    // The drain runs on a daemon tick, so its failures have no command output to
    // appear in. Without this line a drain that has been 400ing for a week looks
    // exactly like one with nothing to do — which is the cas-a924 failure shape,
    // rebuilt for a different corpus.
    checks.push(embedding_drain_check(gather_embedding_drain_state(
        &cas_root,
    )));

    recorder.mark("embedding drain", &checks);
    // Check 4d: the structural git-history index (EPIC cas-6212 / cas-35b8,
    // spec §10.1 — "never silently stale").
    //
    // The index answers queries whether or not it is current, so staleness has
    // no natural symptom: a thin result set from a week-old watermark looks
    // exactly like a repository where nothing happened. This line is where that
    // difference becomes visible, in commits AND seconds, alongside the
    // measured provenance coverage the answers are only as good as.
    checks.push(history_index_check(gather_history_index_state(&cas_root)));

    recorder.mark("history index", &checks);
    // Check 5: Config
    if args.fix {
        let config_path = cas_root.join("config.toml");
        if config_path.is_file() {
            if let Some(check) = config_repair_fix(&config_path, args, cli) {
                checks.push(check);
            }
        }
    }
    match Config::load(&cas_root) {
        Ok(config) => {
            checks.push(Check {
                name: "configuration".to_string(),
                status: CheckStatus::Ok,
                message: format!(
                    "Loaded (sync: {})",
                    if config.sync.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    }
                ),
            });
            checks.push(issue_repositories_check(&config, &cas_root));
            if let Some(check) = journeys::check(project_root, &config.qa()) {
                checks.push(check);
            }
        }
        Err(error) => {
            checks.push(Check {
                name: "configuration".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "{error}; run `cas doctor --fix --yes` to preserve and repair config.toml, or restore a known-good backup"
                ),
            });
            checks.push(issue_repositories_check(&Config::default(), &cas_root));
        }
    }

    checks.push(removed_mcp::check(&cas_root));
    #[cfg(feature = "mcp-proxy")]
    checks.push(proxy_stdio_commands_check(&cas_root));
    #[cfg(feature = "mcp-proxy")]
    checks.push(retired_tools::check(&cas_root));
    #[cfg(feature = "mcp-proxy")]
    checks.push(proxy_upstream_reachability_check(&cas_root));
    #[cfg(feature = "mcp-proxy")]
    checks.extend(provisioned_mcp::checks(&cas_root));

    recorder.mark("config and proxy", &checks);
    // Check 6: Sync target
    let config = Config::load(&cas_root).unwrap_or_default();
    if config.sync.enabled {
        let project_root = cas_root.parent().unwrap_or(Path::new("."));
        let sync_target = project_root.join(&config.sync.target);

        if sync_target.exists() {
            let rule_count = std::fs::read_dir(&sync_target)
                .map(|entries| {
                    entries
                        .filter_map(|e| e.ok())
                        .filter(|e| e.path().extension().map(|ext| ext == "md").unwrap_or(false))
                        .count()
                })
                .unwrap_or(0);

            checks.push(Check {
                name: "sync target".to_string(),
                status: CheckStatus::Ok,
                message: format!("{} rules synced to {}", rule_count, config.sync.target),
            });
        } else {
            checks.push(Check {
                name: "sync target".to_string(),
                status: CheckStatus::Ok,
                message: format!("Will sync to {} (not yet created)", config.sync.target),
            });
        }
    }

    recorder.mark("sync target", &checks);
    // Check 7: Memory statistics by type
    if let Ok(store) = open_store(&cas_root) {
        if let Ok(entries) = store.list() {
            // BTreeMap, not HashMap: doctor output is snapshot-tested (GH #92)
            // and these breakdowns are printed by iteration order.
            let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
            let mut by_tier: BTreeMap<String, usize> = BTreeMap::new();
            let mut compressed_count = 0;
            let mut helpful_count = 0;
            let mut harmful_count = 0;

            for entry in &entries {
                *by_type.entry(entry.entry_type.to_string()).or_insert(0) += 1;
                *by_tier.entry(entry.memory_tier.to_string()).or_insert(0) += 1;
                if entry.compressed {
                    compressed_count += 1;
                }
                if entry.helpful_count > 0 {
                    helpful_count += 1;
                }
                if entry.harmful_count > 0 {
                    harmful_count += 1;
                }
            }

            let type_summary: String = by_type
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");

            let tier_summary: String = by_tier
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");

            checks.push(Check {
                name: "memory stats".to_string(),
                status: CheckStatus::Ok,
                message: format!(
                    "{} total ({}) | tiers: {} | compressed: {} | helpful: {} | harmful: {}",
                    entries.len(),
                    type_summary,
                    tier_summary,
                    compressed_count,
                    helpful_count,
                    harmful_count
                ),
            });

            checks.push(memory_decay_check(&cas_root));
        }
    }
    if let Some(check) = lesson_recurrence_check(&crate::cli::release_report::lesson_recurrences(
        &Config::load(&cas_root).unwrap_or_default(),
    )) {
        checks.push(check);
    }

    recorder.mark("memory statistics", &checks);
    // Check 8: Rule status check
    if let Ok(rule_store) = open_rule_store(&cas_root) {
        if let Ok(rules) = rule_store.list() {
            let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
            let mut stale_count = 0;

            for rule in &rules {
                *by_status.entry(rule.status.to_string()).or_insert(0) += 1;
                if rule.status == RuleStatus::Stale {
                    stale_count += 1;
                }
            }

            let status_summary: String = by_status
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");

            if stale_count > 0 {
                checks.push(Check {
                    name: "rules".to_string(),
                    status: CheckStatus::Warning,
                    message: format!(
                        "{} rules ({}) - {} stale rules need review",
                        rules.len(),
                        status_summary,
                        stale_count
                    ),
                });
            } else {
                checks.push(Check {
                    name: "rules".to_string(),
                    status: CheckStatus::Ok,
                    message: format!("{} rules ({})", rules.len(), status_summary),
                });
            }
        }
    }

    recorder.mark("rule status", &checks);
    // Check 9: Task health check
    if let Ok(task_store) = open_task_store(&cas_root) {
        if let Ok(tasks) = task_store.list(None) {
            use crate::types::TaskStatus;
            let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
            let open_count = tasks
                .iter()
                .filter(|t| matches!(t.status, TaskStatus::Open | TaskStatus::InProgress))
                .count();
            let blocked_count = task_store.list_blocked().map(|b| b.len()).unwrap_or(0);

            for task in &tasks {
                *by_status.entry(task.status.to_string()).or_insert(0) += 1;
            }

            let status_summary: String = by_status
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");

            // Dependency endpoints: a quarantined (hidden but present) endpoint
            // is not an orphan, and only a genuinely absent id warrants a WARN
            // (cas-095c).
            let deps = task_store.list_dependencies(None).unwrap_or_default();
            let health = dependency_endpoint_health(task_store.as_ref(), &tasks, &deps);
            checks.push(task_health_check(
                tasks.len(),
                &status_summary,
                open_count,
                blocked_count,
                &health,
            ));
            // cas-dd56: issues still open although their fixes shipped.
            let repo_root = cas_root.parent().unwrap_or(cas_root.as_path()).to_path_buf();
            checks.push(shipped_issues_check(
                &tasks,
                crate::github_issue_attach::default_repo_for(&cas_root).as_deref(),
                &crate::issue_reconcile::GhIssueStates::new(crate::issue_reconcile::GH_BUDGET),
                &|commit: &str| crate::issue_reconcile::release_tag_containing(&repo_root, commit),
            ));
        }
    }

    recorder.mark("task health", &checks);
    // Check 10: Vector store / embeddings
    let vectors_path = cas_root.join("vectors.hnsw");
    if vectors_path.exists() {
        checks.push(Check {
            name: "embeddings".to_string(),
            status: CheckStatus::Ok,
            message: "Vector store present".to_string(),
        });
    } else {
        checks.push(Check {
            name: "embeddings".to_string(),
            status: CheckStatus::Ok,
            message: "No local vector embeddings (semantic search uses cloud).".to_string(),
        });
    }

    recorder.mark("vector store", &checks);
    // Check 11: Models directory
    let models_path = cas_root.join("models");
    if models_path.exists() {
        let model_count = std::fs::read_dir(&models_path)
            .map(|entries| entries.filter_map(|e| e.ok()).count())
            .unwrap_or(0);

        if model_count > 0 {
            checks.push(Check {
                name: "models".to_string(),
                status: CheckStatus::Ok,
                message: format!("{model_count} cached model(s)"),
            });
        }
    }

    recorder.mark("models directory", &checks);
    // Check 12: Claude Code MCP configuration
    let project_root = cas_root.parent().unwrap_or(Path::new("."));
    let mcp_check = check_claude_code_mcp(project_root);
    checks.push(mcp_check);

    recorder.mark("mcp config", &checks);
    // Check 13: Integration ID staleness (vercel/neon/github)
    // ------------------------------------------------------------------
    // Phase 3 / cas-3efe: surface stale platform IDs without the user
    // having to remember `cas integrate <p> verify`. Severity capped at
    // Warning so an MCP outage doesn't fail `cas doctor` in CI.
    for row in integration_checks(project_root) {
        checks.push(Check {
            name: row.name,
            status: match row.severity {
                crate::cli::integrate::doctor::DoctorSeverity::Ok => CheckStatus::Ok,
                crate::cli::integrate::doctor::DoctorSeverity::Warning => CheckStatus::Warning,
            },
            message: row.message,
        });
    }

    recorder.mark("integrations", &checks);
    // The host summary covers the machine registration. A project proxy can
    // override that endpoint/auth, so it needs its own visible probe row.
    #[cfg(feature = "mcp-proxy")]
    {
        let proxy = cas_root.join("proxy.toml");
        if proxy.is_file()
            && let Some(row) = crate::cli::integrate::violet::doctor_row_from_env(Some(&proxy))
        {
            checks.push(Check::new("violet", match row.severity {
                crate::cli::integrate::violet::DoctorSeverity::Ok => CheckStatus::Ok,
                crate::cli::integrate::violet::DoctorSeverity::Warning => CheckStatus::Warning,
                crate::cli::integrate::violet::DoctorSeverity::Error => CheckStatus::Error,
            }, row.message));
        }
    }
    // cas-a897: Violet push-wake watches and the Cloud relay claim loop.
    checks.extend(violet_wake_check(&cas_root, chrono::Utc::now()));
    checks.extend(violet_claim_check(&cas_root, chrono::Utc::now()));
    checks.extend(violet_consumer_check(&cas_root));
    checks.extend(violet_channel_check(&cas_root));
    recorder.mark("violet hub", &checks);

    // Check 13c: stale user-level skills (cas-332f). `cas update` only prunes
    // `cas-*` directories, so a hand-installed skill without that prefix is
    // never refreshed and never removed — it just keeps giving an agent stale
    // instructions that no test in this repo can reach.
    recorder.mark("user skills", &checks);

    // Project identity stays local; host-wide collisions belong to doctor --host.
    checks.extend(canonical_id_checks(&cas_root));
    if args.fix {
        if let Some(check) = canonical_alias_fix(&cas_root, args, cli) {
            checks.push(check);
        }
    }
    checks.extend(canonical_alias_checks(&cas_root));
    let cloud_identity_start = checks.len();
    checks.extend(cloud_identity_metadata_checks(&cas_root));
    let cloud_identity_end = checks.len();
    if args.fix
        && checks[cloud_identity_start..cloud_identity_end]
            .iter()
            .any(|check| matches!(check.status, CheckStatus::Warning))
    {
        let apply = confirm_doctor_consent(
            cli,
            args.yes,
            "Doctor found foreign cloud scopes; a purge dry-run will run before any apply.",
        );
        match crate::cli::cloud::doctor_purge_foreign(cli, &cas_root, apply) {
            Ok(true) => {
                checks.splice(
                    cloud_identity_start..cloud_identity_end,
                    cloud_identity_metadata_checks(&cas_root),
                );
                checks.push(Check::new(
                    "cloud purge",
                    CheckStatus::Ok,
                    "foreign cloud scopes purged and the current project was synced",
                ));
            }
            Ok(false) => checks.push(Check::new(
                "cloud purge",
                CheckStatus::Info,
                "foreign cloud purge dry-run completed; no changes applied",
            )),
            Err(error) => checks.push(Check::new(
                "cloud purge",
                CheckStatus::Warning,
                format!("foreign cloud purge could not run: {error}"),
            )),
        }
    }
    let current_project_root = cas_root.parent().unwrap_or(Path::new("."));
    checks.extend(registered_project_root_checks(current_project_root));

    recorder.mark("canonical id", &checks);
    // Check 15: residual cross-project contamination from the cas-ed15 pull
    // leak (cas-fc6fa / GH #133). Read-only comparison of this project's task
    // rows against every other known project database on the host, keyed on
    // `(id, title)`.
    if cas_root.join("cas.db").is_file() {
        let (mut report, sync_warnings) =
            crate::cloud::collect_sync_warnings(|| crate::cli::foreign_rows::scan(&cas_root));
        let (mut purge_analysis, mut purge_analysis_error) = match (
            report.as_ref(),
            crate::cloud::resolve_canonical_id(&cas_root),
        ) {
            (Ok(report), Some(current_project)) => {
                match crate::cli::cloud::purge_analysis_for_report(
                    &cas_root,
                    &current_project,
                    report,
                ) {
                    Ok(analysis) => (Some(analysis), None),
                    Err(error) => (None, Some(error.to_string())),
                }
            }
            (Ok(_), None) => (
                None,
                Some("current project canonical id could not be resolved".to_string()),
            ),
            (Err(_), _) => (None, None),
        };
        if args.fix_cloud_rows || args.release_cloud_rows {
            return run_cloud_row_quarantine(&cas_root, report, args, cli);
        }
        if args.fix
            && !args.fix_cloud_rows
            && !args.release_cloud_rows
            && !cli.json
            && report
                .as_ref()
                .is_ok_and(|report| !quarantine_candidates(report).is_empty())
        {
            let mut row_args = args.clone();
            row_args.fix_cloud_rows = true;
            let report_for_quarantine = report
                .as_ref()
                .map(Clone::clone)
                .map_err(|error| anyhow::anyhow!(error.to_string()));
            run_cloud_row_quarantine(&cas_root, report_for_quarantine, &row_args, cli)?;
            (report, _) =
                crate::cloud::collect_sync_warnings(|| crate::cli::foreign_rows::scan(&cas_root));
            (purge_analysis, purge_analysis_error) = match (
                report.as_ref(),
                crate::cloud::resolve_canonical_id(&cas_root),
            ) {
                (Ok(report), Some(current_project)) => {
                    match crate::cli::cloud::purge_analysis_for_report(
                        &cas_root,
                        &current_project,
                        report,
                    ) {
                        Ok(analysis) => (Some(analysis), None),
                        Err(error) => (None, Some(error.to_string())),
                    }
                }
                (Ok(_), None) => (
                    None,
                    Some("current project canonical id could not be resolved".to_string()),
                ),
                (Err(_), _) => (None, None),
            };
        }
        if args.foreign_rows {
            return output_foreign_rows_detail(
                report,
                purge_analysis.as_ref(),
                purge_analysis_error.as_deref(),
                cli,
            );
        }
        checks.extend(idle_sync::project_check(&cas_root));
        checks.push(cloud_queue_check(&cas_root));
        checks.push(cloud_team_only_check(&cas_root));
        checks.extend(cloud_pull_freshness_check(&cas_root));
        checks.extend(sync_warning_checks(&sync_warnings));
        checks.extend(pull_id_collision_check(&cas_root));
        checks.extend(memory_fold_conflict_check(&cas_root));
        checks.extend(unauthored_pull_check(&cas_root));
        // Quarantine is local state, so an unreadable ledger reports zero
        // rather than failing the whole check: the check's job is to describe
        // contamination, not to depend on the remedy's bookkeeping.
        let quarantined_count = crate::cloud::SyncQueue::open(&cas_root)
            .and_then(|queue| queue.quarantined_count(crate::cloud::QUARANTINE_TASK))
            .unwrap_or(0);
        let foreign_check = match purge_analysis_error.as_deref() {
            Some(error) => foreign_rows_check_with_classifier_error(
                report.as_ref(),
                purge_analysis.as_ref(),
                Some(error),
                quarantined_count,
            ),
            None => foreign_rows_check(report.as_ref(), purge_analysis.as_ref(), quarantined_count),
        };
        checks.push(foreign_check);
    } else if args.foreign_rows {
        anyhow::bail!(
            "`cas doctor --foreign-rows` needs a SQLite database at {}; this project uses legacy \
             markdown storage.",
            cas_root.join("cas.db").display()
        );
    }

    recorder.mark("foreign rows and cloud queue", &checks);

    output_checks_timed(
        &checks,
        recorder.per_check(),
        recorder.phases(),
        cli,
        started.elapsed(),
        Some(&cas_root),
    )
}

/// `cas doctor --foreign-rows`: the full read-only contamination listing.
/// Rows this project would quarantine: unattributed and not already closed.
///
/// A closed unattributed row is not lying to anyone — it is not in a ready
/// queue and nobody is going to pick it up — so quarantining it would be churn
/// with no operator benefit. Collisions are deliberately absent: a collision
/// means two rows share an id while their titles *differ*, so the peer row is
/// no evidence about the local one, and hiding a row that may be this
/// project's real work is exactly the harm GH #133 documented. Those need an
/// id rekey, which is a separate, non-destructive piece of work.
pub(crate) fn quarantine_candidates(
    report: &crate::cli::foreign_rows::ForeignRowReport,
) -> Vec<&crate::cli::foreign_rows::UnattributedRow> {
    report
        .unattributed
        .iter()
        .filter(|row| !row.closed)
        .collect()
}

/// One sentence of remediation state for the `cross-project rows` check:
/// how many rows are unattributed, how many are already quarantined, and why
/// collisions are excluded.
pub(crate) fn cloud_row_remediation_summary(
    report: &crate::cli::foreign_rows::ForeignRowReport,
    quarantined: usize,
) -> Option<String> {
    if report.unattributed.is_empty() && report.collisions.is_empty() && quarantined == 0 {
        return None;
    }
    let mut message = String::new();
    if !report.unattributed.is_empty() || quarantined > 0 {
        message.push_str(&format!(
            ". unattributed: {} row(s) ({} open), {quarantined} quarantined locally — quarantined rows are hidden from the board and never pushed, and the row itself is untouched",
            report.unattributed.len(),
            report.unattributed_open(),
        ));
        if report.unattributed_open() > quarantined {
            message.push_str("; run `cas doctor --fix --yes` to quarantine remaining open rows (the focused form is `cas doctor --fix-cloud-rows --yes`, and reverse it with `cas doctor --release-cloud-rows --yes`)");
        } else {
            message.push_str("; the quarantine count already meets the open-row count, so `cas doctor --fix --yes` may have no work; review the remaining rows with `cas doctor --foreign-rows`");
            if quarantined > 0 {
                message.push_str("; reverse the quarantine with `cas doctor --release-cloud-rows --yes` if those rows belong on this board");
            }
        }
        message.push_str("; use `cas cloud purge-foreign --dry-run` only to inspect foreign cloud rows");
    }
    if !report.collisions.is_empty() {
        message.push_str(&format!(
            ". id collisions: {} — two rows sharing an id whose titles differ, so a peer row is not evidence about the local row; these are neither deletable nor quarantinable and need an id rekey (GH #133)",
            report.collisions.len()
        ));
    }
    Some(message)
}

fn truncate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallow_advises_on_old_or_unrecognized_versions() {
        for (output, expected, upgrade) in [
            ("fallow 4.1.0\n", Some(Version::new(4, 1, 0)), false),
            ("4.10.0", Some(Version::new(4, 10, 0)), false),
            ("fallow 2.57.0", Some(Version::new(2, 57, 0)), true),
            ("", None, true),
        ] {
            let version = parse_fallow_version(output);
            assert_eq!(version, expected);
            let check = fallow_check(version);
            if upgrade {
                assert!(matches!(check.status, CheckStatus::Warning));
                assert_eq!(
                    check.parts().1.as_deref(),
                    Some("Run `npm i -g fallow@latest fallow-type-aware@latest`"),
                );
            } else {
                assert!(matches!(check.status, CheckStatus::Info));
                assert!(check.parts().1.is_none());
            }
        }
    }

    #[test]
    fn missing_analysis_tools_report_advisories_without_failing_doctor_output() {
        let project = tempfile::tempdir().unwrap();
        let missing_tools = || code_analysis_checks(project.path(), || None, |_| false);
        assert!(missing_tools().is_empty());
        std::fs::write(project.path().join("index.ts"), "").unwrap();
        std::fs::write(project.path().join("Cargo.toml"), "[workspace]\n").unwrap();

        let checks = missing_tools();
        let report = report::serialize_checks(&checks, &[]);
        assert_eq!(report.len(), 3);
        for (row, (name, command)) in report.iter().zip([
            ("fallow", "npm i -g fallow@latest fallow-type-aware@latest"),
            (
                "fallow-type-aware",
                "npm i -g fallow@latest fallow-type-aware@latest",
            ),
            ("Rust analysis tools", "cargo install cargo-fallow cargo-shear"),
        ]) {
            assert_eq!(row["name"], name);
            assert_eq!(row["status"], "warning");
            assert_eq!(row["remediation"], format!("Run `{command}`"));
        }
        let cli = Cli {
            json: true,
            full: false,
            verbose: false,
            command: None,
        };
        assert!(output_checks(&checks, &cli, Duration::ZERO, None).is_ok());
    }

    #[test]
    fn cas_f1fb_idle_sync_rows_preserve_host_and_cloud_groups() {
        for (name, expected) in [
            ("registered project roots", CheckGroup::Host),
            ("host", CheckGroup::Host),
            (idle_sync::HOST_CHECK, CheckGroup::Host),
            ("canonical id", CheckGroup::Cloud),
            ("cloud sync queue", CheckGroup::Cloud),
            (idle_sync::PROJECT_CHECK, CheckGroup::Cloud),
        ] {
            let check = Check::new(name, CheckStatus::Ok, "healthy");
            assert_eq!(check.group(), expected, "doctor row {name}");
        }
    }
}
