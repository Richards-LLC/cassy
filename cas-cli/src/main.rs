//! Cassy - Coding Agent System
//!
//! A CLI tool for AI agents to build persistent memory across sessions.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use std::process::ExitCode;

// Use the library crate
use cas::{cli, config, duplicate_check, error, logging, sentry, store};

fn main() -> ExitCode {
    cas::install_factory_ops_host();
    cas::install_workflow_host();
    cas::ensure_delivery_host_installed();
    cas::ensure_hooks_host_installed();
    cas::ensure_hub_and_mcp_hosts_installed();
    cas::init_process_accounting();
    cas::cloud::set_client_build(option_env!("CAS_GIT_HASH").unwrap_or("unknown"));
    #[cfg(target_os = "macos")]
    if std::env::args_os().skip(1).eq(["--internal-sign-installed"]) {
        return match cli::sign_installed_macos() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        };
    }

    // Preflight has no configuration, telemetry or store side effects.
    let preflight_args: Vec<_> = std::env::args_os().collect();
    if preflight_args.len() == 5 && preflight_args[1] == "factory"
        && preflight_args[2] == "handoff-check" && preflight_args[3] == "--schema" {
        return match preflight_args[4].to_str().and_then(|value| value.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("Invalid handoff schema"))
            .and_then(cas::ui::factory::daemon_handoff_check) {
                Ok(reply) => { println!("{reply}"); ExitCode::SUCCESS }
                Err(error) => { eprintln!("{error:#}"); ExitCode::FAILURE }
            };
    }

    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--internal-factory-build-id"))
    {
        println!("{}", option_env!("CAS_GIT_HASH").unwrap_or("unknown"));
        return ExitCode::SUCCESS;
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--internal-gh-shim")) {
        return cas::run_gh_shim(std::env::args_os().skip(2).collect());
    }
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--internal-factory-provisioner"))
    {
        let mut args = std::env::args_os().skip(2);
        let (Some(input), Some(output), None) = (args.next(), args.next(), args.next()) else {
            eprintln!("factory provisioner requires input and output paths");
            return ExitCode::FAILURE;
        };
        return match cas::ui::factory::run_internal_provisioner(
            std::path::Path::new(&input),
            std::path::Path::new(&output),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("factory provisioner failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--internal-light-lane-worker"))
    {
        let mut args = std::env::args_os().skip(2);
        let (Some(lock), Some(cwd), Some(prompt), None) =
            (args.next(), args.next(), args.next(), args.next())
        else {
            eprintln!("light-lane worker requires lock, cwd, and prompt");
            return ExitCode::FAILURE;
        };
        let outcome = cas::run_detached_worker(
            std::path::Path::new(&lock),
            std::path::Path::new(&cwd),
            &prompt.to_string_lossy(),
        );
        cas_store::shared_db::close_idle_connections();
        return match outcome {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("light-lane worker failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--internal-task-ownership-probe"))
    {
        let mut args = std::env::args_os().skip(2);
        let (Some(phase), Some(db), Some(output), None) =
            (args.next(), args.next(), args.next(), args.next())
        else {
            eprintln!("ownership probe requires phase, database and response paths");
            return ExitCode::FAILURE;
        };
        return match phase
            .to_str()
            .ok_or("invalid ownership probe phase".to_owned())
            .and_then(|phase| {
                cas::task_ownership::run_internal_ownership_probe(
                    phase,
                    std::path::Path::new(&db),
                    std::path::Path::new(&output),
                )
            }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ownership probe failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    // Native Codex Cargo admission must not wait for Sentry, logging,
    // telemetry or development-tracer databases before selecting its route.
    if cli::is_native_codex_pre_tool(&std::env::args().collect::<Vec<_>>()) {
        return match cli::execute_native_pre_tool_use() {
            Ok(()) => ExitCode::SUCCESS,
            // Read/validation failures are converted to the observed H-01
            // denial by the shared hook entry; only output serialization can fail here.
            Err(_) => ExitCode::FAILURE
        };
    }

    // Reset SIGPIPE to default behavior so broken pipes cause a clean exit
    // instead of panicking with "failed printing to stderr: Broken pipe"
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    // Install rustls' default CryptoProvider before anything touches TLS.
    // tokio-tungstenite 0.24 + rustls 0.23 otherwise panic inside the daemon's
    // cloud-client worker with "Could not automatically determine the
    // process-level CryptoProvider from Rustls crate features", which crashes
    // the factory daemon after it has already bound its unix socket — leaving
    // clients with a confusing "Connection refused" error.
    let _ = rustls::crypto::ring::default_provider().install_default();

    if let Ok(fd) = std::env::var("CAS_DAEMON_HANDOFF_FD") {
        let fallback = std::env::var("CAS_DAEMON_HANDOFF_FALLBACK").ok().as_deref() == Some("1");
        let rollback = std::env::var_os("CAS_DAEMON_ROLLBACK_BINARY").map(std::path::PathBuf::from);
        // SAFETY: main has not started threads. Remove process-only markers
        // here, before the shared adoption code creates runtime workers.
        unsafe {
            std::env::remove_var("CAS_DAEMON_HANDOFF_FD");
            std::env::remove_var("CAS_DAEMON_HANDOFF_FALLBACK");
            std::env::remove_var("CAS_DAEMON_ROLLBACK_BINARY");
        }
        return cas::ui::factory::resume_inherited_daemon(fd, fallback, rollback);
    }

    let raw_args: Vec<String> = std::env::args().collect();
    let parse_args = maybe_rewrite_factory_args(raw_args);

    // Warn if multiple `cas` binaries on PATH have diverging mtimes. Best-effort,
    // gated to interactive terminals + non-silent subcommands. Runs AFTER the
    // factory-alias rewrite so `cas --new -w4` (which is rewritten to
    // `cas factory --new -w4`) is recognized as the factory subcommand and
    // stays silent. See `duplicate_check::should_run`.
    duplicate_check::check_and_warn(&parse_args);

    // Use try_parse to capture argument errors for tracing
    let cli = match cli::try_parse_from_with_wordmark(parse_args) {
        Ok(cli) => cli,
        Err(e) => {
            // Preserve crash reporting for parse/usage errors, including the
            // existing telemetry policy, before clap renders and exits.
            let _sentry_guard = sentry::init(sentry::is_sentry_enabled());
            record_arg_error(&e);

            // Clap repeats the rejected argument, which here may be a mistyped secret.
            if let [.., group, last] = loggable_args().as_slice()
                && last == HIDDEN_ARGS
                && e.use_stderr()
            {
                eprintln!("error: the `cas guide {group}` arguments are not valid; see `cas guide {group} --help`");
                return ExitCode::from(2);
            }

            // Let clap handle the error display (includes help text)
            e.exit();
        }
    };

    // Preview must leave no logging, telemetry or command-trace writes, even on failure.
    if matches!(cli.command.as_ref(), Some(cli::Commands::Release(cli::ReleaseCommands::Preview(_)))) {
        return match cli::run(cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => { eprintln!("{error:#}"); ExitCode::FAILURE }
        };
    }

    cli::memoize_git_probes_for_command(&cli.command);

    cli::silence_notice_for_explicit_store(&cli.command);

    // The updater owns retired-setting guidance through its maintenance
    // receipts. Establish that scope before the earliest config read.
    let startup = cli::validate_process_startup(&cli);
    let config_notices = startup.is_ok().then(|| cli::startup_config_notices(&cli));
    let _sentry_guard = startup.is_ok().then(|| sentry::init(sentry::is_sentry_enabled()));

    if startup.is_ok() {
        // A refused daemon must leave no startup log or telemetry state.
        init_logging(&cli);
        let args = loggable_args();
        sentry::add_command_breadcrumb(&args.join(" "));
    }

    // Config, hub and report refusals use the shared error path. Keep
    // those failures machine-readable on stdout when their caller requested
    // JSON; stderr keeps the human diagnostic either way.
    let json_refusal = cli.json
        && (startup.is_err()
            || matches!(
                cli.command.as_ref(),
                Some(
                    cas::cli::Commands::Config(_)
                        | cas::cli::Commands::Hub(_)
                        | cas::cli::Commands::ReleaseReport(_)
                        | cas::cli::Commands::Release(cas::cli::ReleaseCommands::Report(_))
                        | cas::cli::Commands::Deliverable(_)
                        | cas::cli::Commands::Guide(_)
                )
            ));
    let init_command = matches!(cli.command.as_ref(), Some(cli::Commands::Init(_)));
    let outcome = startup.and_then(|()| cli::run(cli));
    if let Err(error) = &outcome
        && !cas::gates::codes_in(&format!("{error:#}")).is_empty()
        && let Ok(root) = store::find_cas_root()
    { cas::gates::facts::observe_refusal(&root, None, &format!("{error:#}")); }
    // Unresolved/failed paths replay before the final exit-reason line.
    drop(config_notices);
    // The shared SQLite pool owns every close; checkpoint and close its idle
    // connections before exiting rather than leave the WAL behind.
    cas_store::shared_db::close_idle_connections();
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // A command that already printed its JSON report keeps stdout to
            // that one document; its failure still reaches stderr below.
            let (e, already_reported) = match e.downcast::<cli::JsonReportedFailure>() {
                Ok(reported) => (reported.0, true),
                Err(e) => (e, false),
            };
            if json_refusal && !already_reported {
                let message = cli::json_error_message(&e);
                println!("{}", serde_json::json!({"status": "error", "message": message}));
            }
            {
                use cas::ui::components::Formatter;
                use cas::ui::theme::ActiveTheme;

                let mut err_out = std::io::stderr();
                let theme = ActiveTheme::default();
                let mut fmt = Formatter::stderr(&mut err_out, theme);

                let message = if init_command {
                    cli::human_init_error_message(&e)
                } else if let Some(err) = e.downcast_ref::<error::CasError>() {
                    err.to_string()
                } else {
                    cli::human_error_message(&e)
                };
                let _ = fmt.error(&message);

                if let Some(err) = e.downcast_ref::<error::CasError>() {
                    if let Some(suggestion) = err.suggestion() {
                        let _ = fmt.newline();
                        let _ = fmt.warning("Suggestion:");
                        let _ = fmt.indent_block(suggestion);
                    }
                }
            }

            // Preserve specific exit codes for different error types.
            if let Some(err) = e.downcast_ref::<error::CasError>() {
                match err {
                    error::CasError::NotFound(_)
                    | error::CasError::EntryNotFound(_)
                    | error::CasError::RuleNotFound(_)
                    | error::CasError::TaskNotFound(_)
                    | error::CasError::SkillNotFound(_) => ExitCode::from(2),
                    error::CasError::NotInitialized => ExitCode::from(3),
                    error::CasError::Parse(_)
                    | error::CasError::InvalidEntryType(_)
                    | error::CasError::InvalidRuleStatus(_)
                    | error::CasError::InvalidTaskStatus(_) => ExitCode::from(4),
                    _ => ExitCode::FAILURE,
                }
            } else {
                if e.downcast_ref::<cas::qa_impact::ReadError>().is_some() {
                    ExitCode::from(3)
                } else if e.downcast_ref::<cas::qa_impact::UsageError>().is_some()
                    || e.downcast_ref::<cas::deliverable::UsageError>().is_some()
                {
                    ExitCode::from(2)
                } else {
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn maybe_rewrite_factory_args(args: Vec<String>) -> Vec<String> {
    if args.len() <= 1 {
        return args;
    }

    // Respect explicit subcommands; only infer "factory" for option-only invocations.
    if has_explicit_subcommand(&args[1..]) {
        return args;
    }
    if !contains_factory_launch_flag(&args[1..]) {
        return args;
    }

    let mut rewritten = Vec::with_capacity(args.len() + 1);
    rewritten.push(args[0].clone());
    rewritten.push("factory".to_string());
    rewritten.extend(args.iter().skip(1).cloned());
    rewritten
}

fn has_explicit_subcommand(tokens: &[String]) -> bool {
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if token == "--" {
            return i + 1 < tokens.len();
        }

        if let Some(consumes_next) = flag_consumes_value(token) {
            if consumes_next {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if token.starts_with('-') {
            i += 1;
            continue;
        }

        return true;
    }
    false
}

/// Returns Some(true) if this flag consumes the next token as a value,
/// Some(false) for known no-value flags, or None if unknown.
fn flag_consumes_value(token: &str) -> Option<bool> {
    // Global flags (no values)
    if matches!(
        token,
        "--json" | "--full" | "--verbose" | "-v" | "--help" | "-h" | "--version" | "-V"
    ) {
        return Some(false);
    }

    // Factory flags that consume a value.
    if matches!(
        token,
        "--workers"
            | "-w"
            | "--name"
            | "-n"
            | "--worktree-root"
            | "--supervisor-cli"
            | "--worker-cli"
    ) {
        return Some(true);
    }
    if token.starts_with("--workers=")
        || token.starts_with("--name=")
        || token.starts_with("--worktree-root=")
        || token.starts_with("--supervisor-cli=")
        || token.starts_with("--worker-cli=")
    {
        return Some(false);
    }
    if token.starts_with("-w") || token.starts_with("-n") {
        // Short form with inline value, e.g. -w2 or -nmy-session
        return Some(false);
    }

    // Known no-value factory flags
    if matches!(
        token,
        "--new"
            | "--no-worktrees"
            | "--cleanup"
            | "--dry-run"
            | "--force"
            | "-f"
            | "--notify"
            | "--bell"
            | "--tabbed"
            | "--record"
            | "--legacy"
    ) {
        return Some(false);
    }

    None
}

fn contains_factory_launch_flag(tokens: &[String]) -> bool {
    tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "--new"
                | "--workers"
                | "-w"
                | "--name"
                | "-n"
                | "--no-worktrees"
                | "--worktree-root"
                | "--cleanup"
                | "--dry-run"
                | "--force"
                | "-f"
                | "--notify"
                | "--bell"
                | "--tabbed"
                | "--record"
                | "--supervisor-cli"
                | "--worker-cli"
                | "--legacy"
        ) || token.starts_with("--workers=")
            || token.starts_with("--name=")
            || token.starts_with("--worktree-root=")
            || token.starts_with("--supervisor-cli=")
            || token.starts_with("--worker-cli=")
            || (token.starts_with("-w") && token.len() > 2)
            || (token.starts_with("-n") && token.len() > 2)
    })
}

/// Initialize the logging system
fn init_logging(cli: &cli::Cli) {
    if let Some(hub_root) = cli::host_tracing_root(cli) {
        let logging_config = hub_root
            .parent()
            .and_then(|cas_home| config::Config::load(cas_home).ok())
            .and_then(|c| c.logging)
            .unwrap_or_default();
        if let Err(e) = logging::init(Some(&hub_root), cli.verbose, &logging_config) {
            if cli.verbose {
                eprintln!("Warning: Failed to initialize logging: {e}");
            }
        }
        let log_dir = hub_root.join(&logging_config.log_dir);
        if log_dir.exists() {
            let _ = logging::cleanup_old_logs(&log_dir, logging_config.retention_days);
        }
        return;
    }

    // Try to find Cassy root and load config
    let cas_root = store::find_cas_root().ok();
    let logging_config = cas_root
        .as_ref()
        .and_then(|root| config::Config::load(root).ok())
        .and_then(|c| c.logging)
        .unwrap_or_default();

    if let Err(e) = logging::init(cas_root.as_deref(), cli.verbose, &logging_config) {
        // Don't fail the command, just warn if verbose
        if cli.verbose {
            logging::write_diagnostic(std::io::stderr(), format_args!("Warning: Failed to initialize logging: {e}"));
        }
    }

    // Clean up old logs on startup (best-effort)
    if let Some(root) = &cas_root {
        let log_dir = root.join(&logging_config.log_dir);
        if log_dir.exists() {
            let _ = logging::cleanup_old_logs(&log_dir, logging_config.retention_days);
        }
    }
}

const HIDDEN_ARGS: &str = "<arguments hidden>";

/// This process's arguments for logs and telemetry, without those of `cas guide env` and `cas guide secret`, which may be a mistyped secret.
fn loggable_args() -> Vec<String> {
    let mut args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    if let Some(guide) = args.iter().position(|arg| arg == "guide")
        && let Some(group) = args[guide..].iter().position(|arg| arg == "env" || arg == "secret")
    {
        args.truncate(guide + group + 1);
        args.push(HIDDEN_ARGS.into());
    }
    args
}

/// Record argument parsing errors for tracing bad Cassy usage
fn record_arg_error(err: &clap::Error) {
    use cas::tracing::{DevTracer, TraceTimer};

    // Skip tracing for --help and --version (these are not actual errors)
    if matches!(
        err.kind(),
        clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
    ) {
        return;
    }

    // Try to initialize tracer (may fail if not in a Cassy project)
    if let Ok(cas_root) = store::find_cas_root() {
        if DevTracer::init_global(&cas_root).unwrap_or(false) {
            if let Some(tracer) = DevTracer::get() {
                // Only trace if command tracing is enabled
                if tracer.should_trace_commands() {
                    let timer = TraceTimer::new();

                    // Extract the raw args that were passed
                    let args = loggable_args();
                    let hidden = args.last().is_some_and(|arg| arg == HIDDEN_ARGS);

                    // Determine error kind for categorization
                    let error_kind = match err.kind() {
                        clap::error::ErrorKind::InvalidValue => "invalid_value",
                        clap::error::ErrorKind::UnknownArgument => "unknown_argument",
                        clap::error::ErrorKind::InvalidSubcommand => "invalid_subcommand",
                        clap::error::ErrorKind::MissingRequiredArgument => "missing_required",
                        clap::error::ErrorKind::MissingSubcommand => "missing_subcommand",
                        clap::error::ErrorKind::WrongNumberOfValues => "wrong_value_count",
                        clap::error::ErrorKind::ValueValidation => "value_validation",
                        _ => "other",
                    };

                    let _ = tracer.record_command(
                        &format!("parse_error:{error_kind}"),
                        &args,
                        timer.elapsed_ms(),
                        false,
                        Some(&if hidden { error_kind.to_owned() } else { err.to_string() }),
                    );
                }
            }
        }
    }
}
