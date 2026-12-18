//! `cas codex` — launch the Cassy factory with a Codex supervisor on an
//! explicitly selected ChatGPT account profile.
//!
//! The Claude sibling of this launcher is `cas claude` (cas-cli/src/cli/claude.rs);
//! this module keeps the same shape so the two providers behave identically from
//! the operator's side. What differs is the underlying convention, which was
//! verified against codex-cli 0.147.0 rather than assumed (cas-9cc3):
//!
//! * `CODEX_HOME` scopes *everything*: `codex doctor` under a fresh
//!   `CODEX_HOME` reports its own `config.toml`, its own `auth.json`, and its own
//!   sqlite/session root. Logging in under one `CODEX_HOME` leaves every other
//!   home logged out.
//! * Login state has no JSON surface. `codex login status` prints
//!   `Not logged in` / `Logged in using …` and exits 1 / 0, so the probe reads
//!   both and degrades to `Unknown` rather than guessing.
//! * Shared configuration can be symlinked into a profile home: a symlinked
//!   `config.toml` parses normally (verified: `configured servers 7` resolved
//!   through the link) and survives a codex run untouched. `auth.json` is never
//!   linked — it stays a real per-profile file.
//!
//! Profile convention: `main` → `~/.codex`, any other name → `~/.codex-<name>`,
//! matching `~/.claude-<name>`. Named selection exports `CODEX_HOME` before the
//! factory starts; panes inherit it (`cas-pty` never calls `env_clear`), so the
//! supervisor and its codex workers land on the chosen account.

use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use anyhow::{Context, Result};
use clap::{Args, FromArgMatches, Subcommand};

use super::Cli;
use super::account_picker::{
    LoginState, Profile, ProfileLayout, Selection, report_seeding, scan_profiles_with,
    seed_profile_dir, should_prompt_for_profile,
};
use super::factory::FactoryArgs;

/// `main` → `~/.codex`, any other name → `~/.codex-<name>`, matching the
/// `~/.claude-<name>` convention.
const LAYOUT: ProfileLayout = ProfileLayout {
    main_dir: ".codex",
    named_prefix: ".codex-",
    main_name: "main",
};

/// Configuration entries a new codex profile inherits from `~/.codex` by
/// symlink, so a freshly logged-in account is immediately fully equipped.
///
/// Everything absent from this list stays private to the profile. In particular
/// `auth.json` is never linked or copied: credentials are the one thing that
/// must not be shared between accounts. Session history, per-home sqlite
/// databases (`*_N.sqlite`), caches, locks, `installation_id` and `log/` are
/// also deliberately private — they are per-account runtime state, not
/// configuration.
pub(crate) const SHARED_PROFILE_ENTRIES: &[&str] = &[
    "config.toml",
    "AGENTS.md",
    "agents",
    "skills",
    "plugins",
    "hooks.json",
];

/// Entries that must stay private to a codex profile, asserted against the
/// shared list so credentials can never be seeded into another account.
pub(crate) const PRIVATE_PROFILE_ENTRIES: &[&str] = &[
    "auth.json",
    "history.jsonl",
    "sessions",
    "log",
    "installation_id",
    "cache",
    "tmp",
    "shell_snapshots",
    "models_cache.json",
];

/// Arguments for `cas codex [profile] [factory-args...]`.
#[derive(Args, Clone, Debug)]
#[command(subcommand_precedence_over_arg = true)]
pub struct CodexArgs {
    #[command(subcommand)]
    pub command: Option<CodexCommand>,

    /// List detected account profiles with login state and exit.
    #[arg(long = "list-profiles")]
    pub list_profiles: bool,

    /// Launch plain Codex on this profile instead of the Cassy factory.
    #[arg(long = "bare")]
    pub bare: bool,

    /// `[PROFILE]` followed by `cas factory` flags (or Codex flags with `--bare`).
    ///
    /// `main` maps to ~/.codex; any other name maps to ~/.codex-<name>. Omit the
    /// profile to be asked (interactive, >1 account) or to keep whichever account
    /// the environment already selects.
    ///
    /// Deliberately one list rather than a `profile` positional plus a trailing
    /// list: a dedicated positional makes clap reject a leading factory flag, and
    /// `cas codex --workers 3` has always worked. Splitting here keeps both
    /// spellings valid.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,
}

impl CodexArgs {
    /// The account profile, if the first argument names one.
    ///
    /// A leading token that starts with `-` is a factory/Codex flag, not a
    /// profile.
    pub(crate) fn profile(&self) -> Option<&str> {
        let first = self.args.first()?.to_str()?;
        (!first.starts_with('-')).then_some(first)
    }

    /// Everything after the optional profile: `cas factory` or Codex flags.
    pub(crate) fn passthrough_args(&self) -> &[OsString] {
        if self.profile().is_some() {
            &self.args[1..]
        } else {
            &self.args
        }
    }
}

#[derive(Subcommand, Clone, Debug)]
pub enum CodexCommand {
    /// Sign in to exactly one Codex account profile.
    Login {
        /// Account profile: `main` maps to ~/.codex; any other name maps to ~/.codex-<name>.
        profile: String,

        /// Remaining arguments passed to `codex login`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Run `codex exec` routed through the Home Gateway when enabled (direct when off).
    Exec {
        /// Arguments forwarded to `codex exec`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

/// Resolve a convention-based profile name under `home`.
/// Detect codex accounts, probing each with the codex CLI.
fn scan_profiles(home: &Path, active_dir: Option<&Path>) -> io::Result<Vec<Profile>> {
    scan_profiles_with(LAYOUT, home, active_dir, probe_login_state)
}

pub(crate) fn resolve_profile_dir(home: &Path, profile: &str) -> PathBuf {
    LAYOUT.profile_dir(home, profile)
}

/// Classify `codex login status` output for one profile home.
///
/// Codex has no `--json` login surface, so this reads what it does publish:
/// exit 0 with a `Logged in …` line, exit 1 with `Not logged in`. Anything else
/// — a missing binary, a timeout, an output shape change — is `Unknown`, which
/// stays visible in the picker instead of silently dropping the account.
fn classify_login_output(success: bool, stdout: &str, stderr: &str) -> LoginState {
    let combined = format!("{stdout}\n{stderr}").to_lowercase();
    if combined.contains("not logged in") {
        return LoginState::LoggedOut;
    }
    if combined.contains("logged in") {
        return LoginState::LoggedIn;
    }
    if success {
        LoginState::LoggedIn
    } else {
        LoginState::Unknown
    }
}

/// Ask the codex CLI itself whether this profile's credential is usable.
pub(crate) fn probe_login_state(profile: &str, profile_dir: &Path) -> LoginState {
    if !profile_dir.is_dir() {
        return LoginState::LoggedOut;
    }
    let mut command = Command::new("codex");
    configure_profile_command(&mut command, profile, profile_dir);
    command.args(["login", "status"]);

    let Some(output) =
        super::account_picker::probe_output(command, std::time::Duration::from_secs(2))
    else {
        return LoginState::Unknown;
    };
    classify_login_output(
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn profile_listing(home: &Path, active_dir: Option<&Path>, full: bool) -> Result<String> {
    let profiles = scan_profiles(home, active_dir)
        .with_context(|| format!("could not inspect Codex profiles under {}", home.display()))?;
    let mut output =
        String::from("Usage: cas codex <profile> [factory-args...]\n\nDetected Codex profiles:\n");
    let mut truncated = false;

    for profile in with_usage(home, profiles) {
        let (row, shortened) = super::account_picker::profile_listing_row(home, &profile, full);
        output.push_str(&row);
        truncated |= shortened;
        if let Some(usage) = &profile.usage {
            for line in usage.split("; ") {
                output.push_str(&format!("    {}\n", line.trim_start()));
            }
        }
    }
    output.push('\n');
    if truncated {
        output.push_str("Full profile names and folders: cas codex --list-profiles --full\n");
    }
    output.push_str(&crate::cloud::presence::wrap_line(
        "Hit a usage limit? Switch in one step: cas codex <profile>.",
    ));

    Ok(output)
}

/// Usage per logged-in Codex home from its latest rollout, for the picker
/// (cas-e1f4).
fn with_usage(
    home: &Path,
    profiles: Vec<super::account_picker::Profile>,
) -> Vec<super::account_picker::Profile> {
    super::account_picker::with_usage(crate::accounts::Provider::Codex, home, profiles)
}

/// `<home> (<email>)` for the launch line, or just the home.
fn account_line(home: &Path, profile_dir: &Path) -> String {
    match crate::accounts::Provider::Codex.login_email(home, profile_dir) {
        Some(email) => format!("{} ({email})", profile_dir.display()),
        None => profile_dir.display().to_string(),
    }
}

/// Bind a codex subprocess to one profile's home.
///
/// The API-key scrub mirrors the `ANTHROPIC_API_KEY` scrub on the Claude side:
/// an explicitly chosen account must win over an inherited key, or the operator
/// picks account A and silently talks to whatever the ambient key belongs to.
/// `OPENAI_API_KEY` and `CODEX_ACCESS_TOKEN` are the two the CLI documents
/// reading (`codex login --with-api-key` / `--with-access-token`);
/// `CODEX_API_KEY` is scrubbed defensively alongside them.
pub(crate) fn configure_profile_command(command: &mut Command, profile: &str, profile_dir: &Path) {
    if profile == "main" {
        // Codex's own default is ~/.codex. Removing the selector also prevents
        // an ambient CODEX_HOME from leaking into an explicit `main` choice.
        command.env_remove("CODEX_HOME");
    } else {
        command.env("CODEX_HOME", profile_dir);
    }
    command
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN");
    command.configure_violet("codex");
}

/// Resolve the picker to a profile name, running a new login when asked.
///
/// The prompt itself (rows, labels, cursor, page size, the new-login row and
/// its validated email entry) is shared with `cas claude`; only what happens
/// after "new login" is codex-specific.
fn prompt_for_profile(home: &Path, profiles: &[Profile]) -> Result<String> {
    match super::account_picker::prompt_for_selection("Codex", LAYOUT, profiles)? {
        Selection::Existing(name) => Ok(name),
        Selection::NewLogin(name) => new_login(home, &name),
    }
}

/// cas-e1f4: a new Codex home links to the shared base once one exists;
/// before that, it is seeded from ~/.codex as it always was.
fn seed_new_codex_profile(home: &Path, profile_dir: &Path) -> Result<()> {
    use crate::accounts::Provider;
    if Provider::Codex.base_dir(home).is_dir() {
        let linked = crate::accounts::link_new_account(Provider::Codex, home, profile_dir)?;
        eprintln!(
            "Linked shared config from ~/.cas/codex-base: {}",
            linked.join(", ")
        );
        eprintln!("Credentials and account identity remain private to this profile.");
        return Ok(());
    }
    let report = seed_profile_dir(
        &home.join(".codex"),
        profile_dir,
        SHARED_PROFILE_ENTRIES,
        PRIVATE_PROFILE_ENTRIES,
    )?;
    report_seeding(&report, "~/.codex");
    Ok(())
}

/// Create, seed and sign in a brand new codex account, then return its profile
/// name so the caller can launch on it immediately.
fn new_login(home: &Path, profile: &str) -> Result<String> {
    login_profile(home, profile, &[])
}

fn login_profile(home: &Path, profile: &str, args: &[OsString]) -> Result<String> {
    crate::account_lifecycle::sweep_stale_logins(home);
    let named = resolve_profile_dir(home, profile);
    let created = profile != "main"
        && match std::fs::symlink_metadata(&named) {
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
    let pending = if created {
        Some(crate::account_lifecycle::NewLogin::begin(
            home,
            crate::accounts::Provider::Codex,
            profile,
        )?)
    } else {
        None
    };
    let profile_dir = pending.as_ref().map(|login| login.path()).unwrap_or(&named);
    std::fs::create_dir_all(profile_dir)?;
    if profile != "main" {
        seed_new_codex_profile(home, profile_dir)?;
    }
    eprintln!("Signing in Codex account home: {}", profile_dir.display());
    let login_args = std::iter::once(OsString::from("login"))
        .chain(args.iter().cloned())
        .collect::<Vec<_>>();
    let mut command = build_codex_command(profile, profile_dir, &login_args);
    let status = match &pending {
        Some(login) => login.run(&mut command),
        None => command.status().map_err(Into::into),
    }
    .context("could not run `codex login`")?;
    anyhow::ensure!(
        status.success(),
        "Codex login cancelled or failed; account not added"
    );
    match pending {
        Some(login) => login.finish(profile),
        None => Ok(profile.to_owned()),
    }
}

/// Build the command used for a `--bare` profile launch without executing it.
pub(crate) fn build_codex_command(profile: &str, profile_dir: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new("codex");
    configure_profile_command(&mut command, profile, profile_dir);
    command.args(args);
    command
}

/// Warn about a profile directory codex will have to bootstrap or log in.
fn warn_about_profile_state(profile: &str, profile_dir: &Path, login_state: LoginState) {
    if !profile_dir.is_dir() {
        eprintln!(
            "Note: {} does not exist yet; codex will create it.",
            profile_dir.display()
        );
        return;
    }
    if login_state == LoginState::LoggedOut {
        eprintln!(
            "Note: {} is not logged in yet; run `cas codex login {profile}`.",
            profile_dir.display()
        );
    }
}

/// Whether an explicitly named profile needs an interactive login offer.
///
/// A named profile is an affirmative account choice, so sending its factory to
/// a missing or logged-out home is never useful. Unknown deliberately remains
/// launchable: an unavailable `codex login status` probe must not turn a CLI
/// outage into an account-selection failure. Pipe/script launches also retain
/// the old warn-and-proceed behavior so they cannot block on a prompt.
fn should_offer_login_for_explicit_profile(
    profile_dir: &Path,
    login_state: LoginState,
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
) -> bool {
    stdin_is_terminal
        && stdout_is_terminal
        && (!profile_dir.is_dir() || login_state == LoginState::LoggedOut)
}

fn prompt_for_explicit_profile_login(
    home: &Path,
    profile: &str,
    profile_dir: &Path,
) -> Result<String> {
    let state = if profile_dir.is_dir() {
        "is not logged in"
    } else {
        "does not exist yet"
    };
    if super::interactive::confirm(
        &format!(
            "Codex account home {} {state}. Run `codex login` now?",
            profile_dir.display()
        ),
        false,
    )? {
        return new_login(home, profile);
    }

    anyhow::bail!(
        "Launch aborted: Codex account home {} needs login before starting a factory.",
        profile_dir.display()
    )
}

fn set_profile_env(profile: &str, profile_dir: &Path) {
    // SAFETY: every caller runs before telemetry creates background threads.
    unsafe {
        if profile == "main" {
            std::env::remove_var("CODEX_HOME");
        } else {
            std::env::set_var("CODEX_HOME", profile_dir);
        }
        std::env::remove_var("OPENAI_API_KEY");
        std::env::remove_var("CODEX_API_KEY");
        std::env::remove_var("CODEX_ACCESS_TOKEN");
    }
}

fn resolve_profile_env(
    args: &CodexArgs,
    cas_root: Option<&Path>,
) -> Result<Option<(String, PathBuf)>> {
    if args.command.is_some() || args.list_profiles {
        return Ok(None);
    }

    // Factory help and argument errors belong to its parser, before account
    // lookup, login probes or shared-link repair. Bare mode forwards Codex's
    // own flags instead; login and profile listing were handled above.
    if !args.bare {
        let _ = parse_factory_args(args.passthrough_args());
        if cas_mux::gateway::routes_supervisor_client(cas_root, "codex") {
            eprintln!("Home Gateway active: routing Codex supervisor through gateway.");
            return Ok(None);
        }
    }

    let home = dirs::home_dir().context("cannot determine home directory for Codex profiles")?;

    let mut profile = match args.profile() {
        // An explicitly named account is the no-prompt fast path.
        Some(profile) => {
            crate::account_registry::resolve_existing(
                crate::accounts::Provider::Codex,
                &home,
                profile,
            )?
            .name
        }
        None => {
            let active_dir = std::env::var_os("CODEX_HOME").map(PathBuf::from);
            let profiles = scan_profiles(&home, active_dir.as_deref()).with_context(|| {
                format!("could not inspect Codex profiles under {}", home.display())
            })?;
            if should_prompt_for_profile(
                None,
                &profiles,
                io::stdin().is_terminal(),
                io::stdout().is_terminal(),
            ) {
                let profiles = with_usage(&home, profiles);
                prompt_for_profile(&home, &profiles)?
            } else {
                // Non-interactive, or only one account exists: leave the
                // ambient environment exactly as the caller set it, but say
                // which account that is (cas-e1f4).
                let ambient = active_dir.clone().unwrap_or_else(|| home.join(".codex"));
                eprintln!("Codex account (ambient): {}", account_line(&home, &ambient));
                crate::account_links::prelaunch(
                    crate::accounts::Provider::Codex,
                    &home,
                    &ambient,
                    io::stdin().is_terminal() && io::stderr().is_terminal(),
                );
                return Ok(None);
            }
        }
    };

    let mut profile_dir = resolve_profile_dir(&home, &profile);
    let login_state = probe_login_state(&profile, &profile_dir);
    eprintln!(
        "Using Codex account home: {}",
        account_line(&home, &profile_dir)
    );

    if args.profile().is_some()
        && should_offer_login_for_explicit_profile(
            &profile_dir,
            login_state,
            io::stdin().is_terminal(),
            io::stdout().is_terminal(),
        )
    {
        profile = prompt_for_explicit_profile_login(&home, &profile, &profile_dir)?;
        profile_dir = resolve_profile_dir(&home, &profile);
    } else {
        warn_about_profile_state(&profile, &profile_dir, login_state);
    }

    // cas-05cee: a session on a folder without its shared links has no
    // skills, agents, hooks or settings. Link empty slots before launch.
    // The repair never moves the folder; launch what it re-read.
    let profile_dir = crate::account_links::prelaunch(
        crate::accounts::Provider::Codex,
        &home,
        &profile_dir,
        io::stdin().is_terminal() && io::stderr().is_terminal(),
    );
    Ok(Some((profile, profile_dir)))
}

/// Export the selected account into this process before anything spawns a
/// thread or a pane.
///
/// This MUST run before `initialize_telemetry` — `std::env::set_var` in a
/// multi-threaded process is UB, and telemetry spawns a background thread. The
/// factory supervisor pane and every codex worker then inherit `CODEX_HOME`
/// through ordinary process environment inheritance.
pub fn apply_profile_env(args: &CodexArgs, cas_root: Option<&Path>) -> Result<()> {
    if let Some((profile, profile_dir)) = resolve_profile_env(args, cas_root)? {
        set_profile_env(&profile, &profile_dir);
        // `execute`/`execute_bare` run later in the same process; record the choice
        // so the operator is asked once, not once per launch path.
        let _ = SELECTED_PROFILE.set(profile);
    }
    Ok(())
}

/// The account chosen during `apply_profile_env`, for later launch paths.
static SELECTED_PROFILE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Run `cas codex`: factory with a Codex supervisor by default, plain codex
/// under `--bare`, profile listing under `--list-profiles`.
pub fn execute(args: &CodexArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    if let Some(command) = &args.command {
        return execute_command(command, cli, cas_root);
    }

    if args.list_profiles {
        let home =
            dirs::home_dir().context("cannot determine home directory for Codex profiles")?;
        let active_dir = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        print!(
            "{}",
            profile_listing(&home, active_dir.as_deref(), cli.full || cli.json)?
        );
        return Ok(());
    }

    if args.bare {
        return execute_bare(args);
    }

    // Account selection already happened in `apply_profile_env`, deliberately:
    // it runs before `initialize_telemetry` spawns a thread, and `set_var` in a
    // multi-threaded process is UB. Prompting here would also ask twice
    // (cas-898d lesson).
    let profile = if cas_mux::gateway::routes_supervisor_client(cas_root, "codex") {
        None
    } else {
        factory_profile(args.profile(), SELECTED_PROFILE.get().map(String::as_str))
    };
    let home = profile
        .map(|_| dirs::home_dir().context("cannot determine home directory for Codex profiles"))
        .transpose()?;
    let factory_args = build_factory_args(args.passthrough_args(), profile, home.as_deref());
    super::factory::execute(&factory_args, cli, cas_root)
}

fn factory_profile<'a>(explicit: Option<&'a str>, picked: Option<&'a str>) -> Option<&'a str> {
    picked.or(explicit)
}

/// Build the factory handoff after account selection. Both an explicitly named
/// profile and a picker result use this same path so the resolver can validate
/// Codex against the account home inherited by the supervisor pane.
fn build_factory_args(
    args: &[OsString],
    profile: Option<&str>,
    home: Option<&Path>,
) -> FactoryArgs {
    let mut factory_args = parse_factory_args(args);
    factory_args.supervisor_cli = Some("codex".to_string());
    factory_args.supervisor_cli_explicit = true;
    factory_args.supervisor_config_dir = profile
        .zip(home)
        .map(|(profile, home)| resolve_profile_dir(home, profile));
    factory_args
}

/// Parse the trailing arguments as `cas factory` flags.
///
/// Kept separate from `CodexArgs` because `FactoryArgs` carries a subcommand,
/// which clap cannot disambiguate from the leading `profile` positional.
fn parse_factory_args(args: &[OsString]) -> FactoryArgs {
    let command = FactoryArgs::augment_args(clap::Command::new("cas codex"));
    let matches = match command.try_get_matches_from(
        std::iter::once(OsString::from("cas codex")).chain(args.iter().cloned()),
    ) {
        Ok(matches) => matches,
        Err(err) => err.exit(),
    };
    match FactoryArgs::from_arg_matches(&matches) {
        Ok(parsed) => parsed,
        Err(err) => err.exit(),
    }
}

/// Plain codex launch. On Unix this replaces the Cassy process with codex.
fn execute_bare(args: &CodexArgs) -> Result<()> {
    let home = dirs::home_dir().context("cannot determine home directory for Codex profiles")?;
    let profile = factory_profile(args.profile(), SELECTED_PROFILE.get().map(String::as_str))
        .unwrap_or("main")
        .to_owned();
    let profile_dir = resolve_profile_dir(&home, &profile);

    // `apply_profile_env` announces whatever it selected. Announcing again here
    // printed the account line twice for every explicit-profile launch
    // (cas-898d lesson 3), so only speak up for the fallback it left alone.
    if SELECTED_PROFILE.get().is_none() && args.profile().is_none() {
        warn_about_profile_state(
            &profile,
            &profile_dir,
            probe_login_state(&profile, &profile_dir),
        );
        eprintln!("Using Codex account home: {}", profile_dir.display());
    }

    let mut command = build_codex_command(&profile, &profile_dir, args.passthrough_args());
    exec_codex(&mut command)
}

fn execute_command(command: &CodexCommand, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    match command {
        CodexCommand::Login { profile, args } => {
            let home =
                dirs::home_dir().context("cannot determine home directory for Codex profiles")?;
            login_profile(&home, profile, args)?;
            Ok(())
        }
        CodexCommand::Exec { args } => {
            let mut forwarded = Vec::with_capacity(args.len() + usize::from(cli.json));
            if cli.json && !args.iter().any(|arg| arg == "--json") {
                forwarded.push(OsString::from("--json"));
            }
            forwarded.extend(args.iter().cloned());
            let mut command = build_codex_exec_command(&forwarded, cas_root)?;
            run_codex_exec(&mut command)
        }
    }
}

#[cfg(unix)]
fn run_codex_exec(command: &mut Command) -> Result<()> {
    exec_codex(command)
}

#[cfg(not(unix))]
fn run_codex_exec(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                anyhow::anyhow!("could not find `codex` on PATH; install the Codex CLI or add it to PATH")
            } else {
                anyhow::Error::new(error).context("failed to launch `codex`")
            }
        })?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("`codex exec` exited with {status}")
    }
}

/// Extract `-C <dir>` / `--cd <dir>` from `codex exec` arguments so gateway
/// config resolves from the target project before falling back to cwd.
fn codex_exec_cd_arg(args: &[OsString]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "-C" || arg == "--cd" {
            return iter.next().map(PathBuf::from);
        }
        if let Some(text) = arg.to_str() {
            if let Some(dir) = text.strip_prefix("--cd=").filter(|dir| !dir.is_empty()) {
                return Some(PathBuf::from(dir));
            }
            if let Some(dir) = text.strip_prefix("-C").filter(|dir| !dir.is_empty()) {
                return Some(PathBuf::from(dir));
            }
        }
    }
    None
}

fn find_cas_root_from(dir: &Path) -> Option<PathBuf> {
    let resolved = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(dir)
    };
    resolved
        .ancestors()
        .map(|ancestor| ancestor.join(".cas"))
        .find(|candidate| candidate.is_dir())
}

/// Build the `codex exec` command, routing through Home Gateway when enabled
/// and failing closed if the hub is unreachable or misconfigured. When gateway
/// mode is off, passes through to plain `codex exec` unchanged.
pub(crate) fn build_codex_exec_command(
    args: &[OsString],
    cas_root: Option<&Path>,
) -> Result<Command> {
    let target_root = codex_exec_cd_arg(args).and_then(|dir| find_cas_root_from(&dir));
    let effective_root = target_root.as_deref().or(cas_root);
    let gateway = cas_mux::gateway::resolve_for_oneshot(effective_root, "codex")
        .map_err(|reason| anyhow::anyhow!("refusing to run `codex exec`: {reason}"))?;
    Ok(build_codex_exec_command_with(
        args,
        gateway.as_ref(),
        dirs::home_dir().as_deref(),
        std::env::var_os("CODEX_HOME").is_some(),
    ))
}

pub(crate) fn build_codex_exec_command_with(
    args: &[OsString],
    gateway: Option<&cas_mux::gateway::VerifierTransport>,
    home: Option<&Path>,
    codex_home_set: bool,
) -> Command {
    let mut command = Command::new("codex");
    command.arg("exec");
    if let Some(transport) = gateway {
        command.args(transport.codex_provider_args());
        command
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("CODEX_ACCESS_TOKEN");
        command.env(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV, transport.key());
        command.env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "cassy/codex-exec");
        if !codex_home_set
            && let Some(base) = home
                .map(|home| crate::accounts::Provider::Codex.base_dir(home))
                .filter(|dir| dir.is_dir())
        {
            command.env("CODEX_HOME", base);
        }
    }
    command.args(args);
    command
}

#[cfg(unix)]
fn exec_codex(command: &mut Command) -> Result<()> {

    let error = command.exec();
    if error.kind() == io::ErrorKind::NotFound {
        anyhow::bail!("could not find `codex` on PATH; install the Codex CLI or add it to PATH")
    }
    Err(error).context("failed to launch `codex`")
}

#[cfg(not(unix))]
fn exec_codex(_command: &mut Command) -> Result<()> {
    anyhow::bail!("`cas codex --bare` is supported on Unix only")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use tempfile::TempDir;

    #[test]
    fn resolves_main_and_named_profiles_through_the_shared_layout() {
        let home = Path::new("/tmp/test-home");

        assert_eq!(resolve_profile_dir(home, "main"), home.join(".codex"));
        assert_eq!(resolve_profile_dir(home, "alt"), home.join(".codex-alt"));
        assert_eq!(
            resolve_profile_dir(home, "daniel@petrastella.io"),
            home.join(".codex-daniel@petrastella.io")
        );
    }

    #[test]
    fn login_state_is_read_from_the_cli_output_shape_and_falls_back_to_unknown() {
        // Verified against codex-cli 0.147.0 on 2026-08-18.
        assert_eq!(
            classify_login_output(false, "Not logged in\n", ""),
            LoginState::LoggedOut
        );
        assert_eq!(
            classify_login_output(true, "Logged in using an API key - sk-pro***0\n", ""),
            LoginState::LoggedIn
        );
        assert_eq!(
            classify_login_output(true, "Logged in using ChatGPT\n", ""),
            LoginState::LoggedIn
        );
        // An unrecognised failure must not be reported as either state.
        assert_eq!(
            classify_login_output(false, "", "error: something new\n"),
            LoginState::Unknown
        );
    }

    #[test]
    fn a_missing_profile_directory_is_logged_out_not_unknown() {
        let home = TempDir::new().unwrap();
        assert_eq!(
            probe_login_state("ghost", &home.path().join(".codex-ghost")),
            LoginState::LoggedOut
        );
    }

    #[test]
    fn explicit_missing_or_logged_out_profiles_offer_login_only_on_a_terminal() {
        let home = TempDir::new().unwrap();
        let missing = home.path().join(".codex-missing");
        let logged_out = home.path().join(".codex-logged-out");
        std::fs::create_dir(&logged_out).unwrap();

        assert!(should_offer_login_for_explicit_profile(
            &missing,
            LoginState::LoggedOut,
            true,
            true,
        ));
        assert!(should_offer_login_for_explicit_profile(
            &logged_out,
            LoginState::LoggedOut,
            true,
            true,
        ));
        assert!(!should_offer_login_for_explicit_profile(
            &logged_out,
            LoginState::LoggedOut,
            false,
            false,
        ));
        assert!(!should_offer_login_for_explicit_profile(
            &logged_out,
            LoginState::Unknown,
            true,
            true,
        ));
    }

    #[test]
    fn named_profile_scopes_codex_home_and_scrubs_inherited_keys() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let args = vec![OsString::from("--search")];
        let command = build_codex_command("alt", Path::new("/tmp/.codex-alt"), &args);

        assert_eq!(command.get_program(), OsStr::new("codex"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            args.iter().collect::<Vec<_>>()
        );
        let envs = command.get_envs().collect::<Vec<_>>();
        assert!(envs.contains(&(
            OsStr::new("CODEX_HOME"),
            Some(OsStr::new("/tmp/.codex-alt"))
        )));
        assert!(envs.contains(&(OsStr::new("OPENAI_API_KEY"), None)));
        assert!(envs.contains(&(OsStr::new("CODEX_API_KEY"), None)));
        assert!(envs.contains(&(OsStr::new("CODEX_ACCESS_TOKEN"), None)));
    }

    #[test]
    fn main_profile_clears_the_selector_so_codex_uses_its_own_default_home() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let command = build_codex_command("main", Path::new("/tmp/.codex"), &[]);
        let envs = command.get_envs().collect::<Vec<_>>();

        assert!(envs.contains(&(OsStr::new("CODEX_HOME"), None)));
        assert!(envs.contains(&(OsStr::new("OPENAI_API_KEY"), None)));
    }

    #[test]
    fn shared_seed_entries_never_include_credentials_or_runtime_state() {
        // The shared helper asserts this too; keeping it here pins the codex
        // lists themselves, which are the provider-specific half of the split.
        for entry in SHARED_PROFILE_ENTRIES {
            assert!(
                !PRIVATE_PROFILE_ENTRIES.contains(entry),
                "{entry} appears in both the shared and private codex lists"
            );
        }
        for forbidden in [
            "auth.json",
            "history.jsonl",
            "sessions",
            "log",
            "installation_id",
        ] {
            assert!(
                PRIVATE_PROFILE_ENTRIES.contains(&forbidden),
                "{forbidden} must be declared private for codex profiles"
            );
        }
        assert!(SHARED_PROFILE_ENTRIES.contains(&"config.toml"));
        assert!(SHARED_PROFILE_ENTRIES.contains(&"skills"));
    }

    #[test]
    fn trailing_args_parse_as_factory_flags() {
        let parsed = parse_factory_args(&[
            OsString::from("--workers"),
            OsString::from("3"),
            OsString::from("--new"),
        ]);

        assert_eq!(parsed.workers, 3);
        assert!(parsed.start_new);
    }

    #[test]
    fn no_trailing_args_yields_factory_defaults() {
        let parsed = parse_factory_args(&[]);

        assert_eq!(parsed.workers, 0);
        assert!(!parsed.start_new);
        assert!(!parsed.set_default);
    }

    #[test]
    fn picker_and_explicit_profiles_build_identical_factory_contexts() {
        let home = Path::new("/tmp/test-home");
        let args = [
            OsString::from("--workers"),
            OsString::from("3"),
            OsString::from("--new"),
            OsString::from("--no-worktrees"),
        ];

        let explicit_profile = factory_profile(Some("alt"), None);
        let picked_profile = factory_profile(None, Some("alt"));
        let explicit = build_factory_args(&args, explicit_profile, Some(home));
        let picked = build_factory_args(&args, picked_profile, Some(home));

        assert_eq!(explicit, picked);
        assert_eq!(explicit.supervisor_cli.as_deref(), Some("codex"));
        assert!(explicit.supervisor_cli_explicit);
        assert_eq!(
            explicit.supervisor_config_dir,
            Some(home.join(".codex-alt"))
        );
        assert_eq!(explicit.workers, 3);
        assert!(explicit.start_new);
        assert!(explicit.no_worktrees);
    }

    #[cfg(unix)]
    #[test]
    fn codex_exec_routes_through_gateway_fails_closed_and_keeps_direct_mode() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove("CODEX_HOME");
        env.remove(cas_mux::gateway::ROUTE_ENV);
        let project = TempDir::new().unwrap();
        let cas_root = project.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let codex_base = env.home().join(".cas/codex-base");
        std::fs::create_dir_all(&codex_base).unwrap();

        let key = env.home().join("gw.key");
        std::fs::write(&key, "codex-exec-gw-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let body = r#"{"data":[{"id":"gpt-6.2-sol"}]}"#;
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let ok = String::from_utf8_lossy(&buf[..n]).contains("Bearer codex-exec-gw-key");
                let status = if ok { "200 OK" } else { "401 Unauthorized" };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
                );
            }
        });

        let write_gw = |enabled: bool, url: &str| {
            std::fs::write(
                cas_root.join("config.toml"),
                format!("[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\n", key.display()),
            )
            .unwrap();
        };

        // CLI parse keeps --json and forwards read-only exec flags cleanly.
        let parsed = crate::cli::try_parse_from_with_wordmark([
            "cas", "codex", "exec", "--json", "-s", "read-only", "-C", project.path().to_str().unwrap(), "inspect",
        ])
        .unwrap();
        assert!(parsed.json);
        let Some(crate::cli::Commands::Codex(codex_args)) = parsed.command else {
            panic!("expected Codex command");
        };
        let Some(CodexCommand::Exec { args: parsed_args }) = codex_args.command else {
            panic!("expected CodexCommand::Exec");
        };

        // Gateway enabled + healthy: routes through cas_gateway with zero local auth.json.
        write_gw(true, &endpoint);
        let cmd = build_codex_exec_command(&parsed_args, None).unwrap();
        assert_eq!(cmd.get_program(), OsStr::new("codex"));
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "exec");
        assert!(args.iter().any(|a| a == r#"model_provider="cas_gateway""#), "{args:?}");
        assert!(args.iter().any(|a| a.starts_with("model_providers.cas_gateway=") && a.contains(&format!("{endpoint}/v1"))), "{args:?}");
        assert!(args.windows(2).any(|pair| pair == ["-s", "read-only"]), "{args:?}");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV), Some(OsStr::new("codex-exec-gw-key")))));
        assert!(envs.contains(&(OsStr::new("CODEX_INTERNAL_ORIGINATOR_OVERRIDE"), Some(OsStr::new("cassy/codex-exec")))));
        assert!(envs.contains(&(OsStr::new("CODEX_HOME"), Some(codex_base.as_os_str()))));
        assert!(envs.contains(&(OsStr::new("OPENAI_API_KEY"), None)));

        // Gateway enabled + unreachable: fails closed.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        write_gw(true, &format!("http://{closed}"));
        assert!(build_codex_exec_command(&parsed_args, None).is_err());

        // Negative control: gateway disabled runs direct `codex exec` untouched.
        write_gw(false, &endpoint);
        let direct = build_codex_exec_command(&parsed_args, None).unwrap();
        let direct_args: Vec<String> = direct.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(direct_args[0], "exec");
        assert!(!direct_args.iter().any(|a| a.contains("cas_gateway")), "{direct_args:?}");
        assert!(!direct.get_envs().any(|(k, _)| k == OsStr::new(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV)));
    }

    #[test]
    fn gateway_enabled_skips_local_profile_resolution_and_login_prompt_cas_1d28() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove(cas_mux::gateway::ROUTE_ENV);
        let host_cas = env.home().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::write(host_cas.join("config.toml"), "[factory.gateway]\nenabled = true\n").unwrap();

        let args = CodexArgs {
            command: None,
            list_profiles: false,
            bare: false,
            args: vec![OsString::from("nonexistent-local-profile")],
        };
        assert_eq!(resolve_profile_env(&args, None).unwrap(), None);

        std::fs::write(host_cas.join("config.toml"), "[factory.gateway]\nenabled = false\n").unwrap();
        assert!(resolve_profile_env(&args, None).is_err());
    }
}
