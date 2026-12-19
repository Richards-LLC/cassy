//! `cas claude` — launch the Cassy factory with a Claude supervisor on an
//! explicitly selected account profile.
//!
//! `cas claude alt` is the operator-facing spelling for "run Cassy, supervised by
//! Claude, signed in as my alt subscription". It is the Claude sibling of
//! `cas codex` / `cas grok`, with one extra positional: the account profile.
//!
//! Named-account selection exports both `CLAUDE_CONFIG_DIR` and Claude Code's
//! secure storage selector before the factory starts. `main` clears both to use
//! Claude Code's default `~/.claude` behavior. Panes inherit that boundary
//! (`cas-pty` never calls `env_clear`), so the supervisor runs on the chosen
//! account, and `spawn_workers` captures the same config directory as
//! `requester_config_dir` so workers land on that account too.
//!
//! On macOS, Claude Code stores OAuth credentials in Keychain. An unscoped
//! process uses the legacy `Claude Code-credentials` item; a named secure
//! storage directory uses `Claude Code-credentials-<path hash>`. The main
//! profile intentionally retains the legacy item for compatibility, while
//! named profiles receive distinct hashed items. Claude Code falls back to
//! `<secure-storage-dir>/.credentials.json` when Keychain is unavailable.
//!
//! `--bare` keeps the plain "just open Claude Code on this profile" launcher.

use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, FromArgMatches, Subcommand};
use serde::Deserialize;

use super::Cli;
use super::account_picker::{
    LoginState, Profile, ProfileLayout, Selection, report_seeding, scan_profiles_with,
    seed_profile_dir, should_prompt_for_profile,
};
use super::factory::FactoryArgs;

/// `main` → `~/.claude`, any other name → `~/.claude-<name>`.
const LAYOUT: ProfileLayout = ProfileLayout {
    main_dir: ".claude",
    named_prefix: ".claude-",
    main_name: "main",
};

/// A broken or unavailable Claude binary must not hang profile discovery.
const AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Arguments for `cas claude [profile] [factory-args...]`.
#[derive(Args, Clone, Debug)]
#[command(subcommand_precedence_over_arg = true)]
pub struct ClaudeArgs {
    #[command(subcommand)]
    pub command: Option<ClaudeCommand>,

    /// List detected account profiles with login state and exit.
    #[arg(long = "list-profiles")]
    pub list_profiles: bool,

    /// Launch plain Claude Code on this profile instead of the Cassy factory.
    #[arg(long = "bare")]
    pub bare: bool,

    /// `[PROFILE]` followed by `cas factory` flags (or Claude Code flags with `--bare`).
    ///
    /// `main` maps to ~/.claude; any other name maps to ~/.claude-<name>. Omit the
    /// profile to be asked (interactive, >1 account) or to keep whichever account
    /// the environment already selects.
    ///
    /// Deliberately one list rather than a `profile` positional plus a trailing
    /// list: a dedicated positional makes clap reject a leading factory flag, so
    /// `cas claude --workers 3` failed with "unexpected argument '--workers'"
    /// (cas-6dad; the same trap `cas codex` avoided in cas-9cc3).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,
}

impl ClaudeArgs {
    /// The account profile, if the first argument names one.
    ///
    /// A leading token that starts with `-` is a factory/Claude Code flag, not a
    /// profile.
    pub(crate) fn profile(&self) -> Option<&str> {
        let first = self.args.first()?.to_str()?;
        (!first.starts_with('-')).then_some(first)
    }

    /// Everything after the optional profile: `cas factory` or Claude Code flags.
    pub(crate) fn passthrough_args(&self) -> &[OsString] {
        if self.profile().is_some() {
            &self.args[1..]
        } else {
            &self.args
        }
    }
}

#[derive(Subcommand, Clone, Debug)]
pub enum ClaudeCommand {
    /// Sign in to exactly one Claude account profile.
    Login {
        /// Account profile: `main` maps to ~/.claude; any other name maps to ~/.claude-<name>.
        profile: String,

        /// Remaining arguments passed to `claude auth login`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

#[derive(Deserialize)]
struct ClaudeAuthStatus {
    #[serde(rename = "loggedIn")]
    logged_in: bool,
}

/// Resolve a convention-based profile name under `home`.
pub(crate) fn resolve_profile_dir(home: &Path, profile: &str) -> PathBuf {
    LAYOUT.profile_dir(home, profile)
}

fn scan_profiles(home: &Path, active_dir: Option<&Path>) -> io::Result<Vec<Profile>> {
    scan_profiles_with(LAYOUT, home, active_dir, probe_login_state)
}

/// Ask Claude Code itself whether the exact profile credential is usable.
///
/// File existence is not sufficient: macOS normally uses Keychain, and a
/// stale `.credentials.json` may contain an expired or revoked credential.
pub(crate) fn probe_login_state(profile: &str, profile_dir: &Path) -> LoginState {
    // Substitute only the external provider in unit fixtures, without changing
    // process-global PATH or invoking the operator's installed client.
    #[cfg(test)]
    let binary = std::env::var_os("CAS_TEST_CLAUDE_BIN").unwrap_or_else(|| "claude".into());
    #[cfg(not(test))]
    let binary = "claude";
    let mut command = Command::new(binary);
    // Discovery may inspect a supplied home (including disposable profiles).
    // Default auth uses the legacy store, so its HOME must match that profile.
    if let Some(home) = profile_dir.parent() {
        command.env("HOME", home);
    }
    configure_profile_command(&mut command, profile, profile_dir);
    command.args(["auth", "status", "--json"]);
    command.stdout(Stdio::piped());

    probe_login_state_command(command, AUTH_PROBE_TIMEOUT)
}

/// Run an auth probe with a hard upper bound, killing and reaping a wedged
/// provider process before returning `Unknown`.
fn probe_login_state_command(command: Command, timeout: Duration) -> LoginState {
    let Some(output) = super::account_picker::probe_output(command, timeout) else {
        return LoginState::Unknown;
    };
    let Ok(status) = serde_json::from_slice::<ClaudeAuthStatus>(&output.stdout) else {
        return LoginState::Unknown;
    };
    if status.logged_in {
        LoginState::LoggedIn
    } else {
        LoginState::LoggedOut
    }
}

fn profile_listing(home: &Path, active_dir: Option<&Path>, full: bool) -> Result<String> {
    let profiles = scan_profiles(home, active_dir)
        .with_context(|| format!("could not inspect Claude profiles under {}", home.display()))?;
    let mut output = String::from(
        "Usage: cas claude <profile> [factory-args...]\n\nDetected Claude profiles:\n",
    );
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
        output.push_str("Full profile names and folders: cas claude --list-profiles --full\n");
    }
    output.push_str(&crate::cloud::presence::wrap_line(
        "Hit a usage limit? Switch in one step: cas claude <profile>. Resume the last session here: cas claude --bare <profile> --continue.",
    ));

    Ok(output)
}

/// Live usage per logged-in account, fetched in parallel for at most four
/// seconds, so the picker can mark an account whose limit is used up
/// (cas-e1f4).
fn with_usage(home: &Path, profiles: Vec<Profile>) -> Vec<Profile> {
    super::account_picker::with_usage(crate::accounts::Provider::Claude, home, profiles)
}

/// `<dir> (<email>)` for the launch line, or just the directory.
fn account_line(home: &Path, profile_dir: &Path) -> String {
    match crate::accounts::Provider::Claude.login_email(home, profile_dir) {
        Some(email) => format!("{} ({email})", profile_dir.display()),
        None => profile_dir.display().to_string(),
    }
}

/// Bind a Claude subprocess to one profile's config and credential store.
fn configure_profile_command(command: &mut Command, profile: &str, profile_dir: &Path) {
    if profile == "main" {
        // Claude's default, unscoped process owns ~/.claude and the legacy
        // Keychain item. Removing both selectors also prevents an ambient alt
        // profile from leaking into an explicit `main` selection.
        command
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR");
    } else {
        command
            .env("CLAUDE_CONFIG_DIR", profile_dir)
            .env("CLAUDE_SECURESTORAGE_CONFIG_DIR", profile_dir);
    }
    scrub_claude_credentials(command);
    command.configure_violet("claude");
}

/// Explicit and inherited-account launches must not accidentally authenticate
/// through API/OAuth overrides left in the parent environment.
fn scrub_claude_credentials(command: &mut Command) {
    command
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_REFRESH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR");
}

/// Prompt for an account. Returns the chosen profile name.
///
/// The picker itself is shared with `cas codex`; only the login flow that
/// follows "new login" is Claude-specific.
fn prompt_for_profile(home: &Path, profiles: &[Profile]) -> Result<String> {
    match super::account_picker::prompt_for_selection("Claude", LAYOUT, profiles)? {
        Selection::Existing(name) => Ok(name),
        Selection::NewLogin(name) => create_and_log_in_new_profile(home, &name),
    }
}

/// Create the profile, seed shared config, and run the Claude login flow.
///
/// The email prompt and its validation now live in the shared picker; this owns
/// only what is Claude-specific. The login runs as a child process rather than
/// replacing this one, so a successful login lands the operator straight into
/// the account they just created instead of making them re-run the command.
fn create_and_log_in_new_profile(home: &Path, profile: &str) -> Result<String> {
    login_profile(home, profile, &[])
}

/// Equip a newly created account: link it to the shared base when one exists
/// (cas-e1f4), otherwise seed it from `~/.claude` as the picker always has.
/// Both the picker and `cas claude login` use this, so neither path can leave
/// a new account without the shared command surface.
fn link_or_seed_new_profile(home: &Path, profile_dir: &Path) -> Result<()> {
    if crate::accounts::Provider::Claude.base_dir(home).is_dir() {
        let linked = crate::accounts::link_new_account(
            crate::accounts::Provider::Claude,
            home,
            profile_dir,
        )?;
        if !linked.is_empty() {
            eprintln!(
                "Linked shared config from ~/.cas/claude-base: {}",
                linked.join(", ")
            );
            eprintln!("Credentials and account identity remain private to this profile.");
        }
    } else {
        let seeding = seed_profile_dir(
            &home.join(".claude"),
            profile_dir,
            &SHARED_PROFILE_ENTRIES,
            &PRIVATE_PROFILE_ENTRIES,
        )?;
        report_seeding(&seeding, "~/.claude");
    }
    crate::builtins::sync_finish_builtins(cas_mux::SupervisorCli::Claude, profile_dir)?;
    Ok(())
}

/// `cas claude login <profile>`: create the profile directory and, for a new
/// named account, equip it like a picker-created one (cas-f4ea). An existing
/// account is left as it is, except that it still links to a shared base when
/// one exists (cas-e1f4 QA F07); `main` is `~/.claude` itself.
fn prepare_login_profile(
    home: &Path,
    profile: &str,
) -> Result<(PathBuf, Option<crate::account_lifecycle::NewLogin>)> {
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
            crate::accounts::Provider::Claude,
            profile,
        )?)
    } else {
        None
    };
    let profile_dir = pending
        .as_ref()
        .map(|login| login.path().to_path_buf())
        .unwrap_or(named);
    std::fs::create_dir_all(&profile_dir).with_context(|| {
        format!(
            "could not create Claude profile directory {}",
            profile_dir.display()
        )
    })?;
    let display_path = profile_dir
        .strip_prefix(home)
        .map(|relative| format!("~/{}", relative.display()))
        .unwrap_or_else(|_| profile_dir.display().to_string());
    eprintln!("Logging in Claude account config: {display_path}");
    if profile != "main" && (created || crate::accounts::Provider::Claude.base_dir(home).is_dir()) {
        link_or_seed_new_profile(home, &profile_dir)?;
    }
    Ok((profile_dir, pending))
}

fn login_profile(home: &Path, profile: &str, args: &[OsString]) -> Result<String> {
    crate::account_lifecycle::sweep_stale_logins(home);
    let (profile_dir, pending) = prepare_login_profile(home, profile)?;
    let login_args = [OsString::from("auth"), OsString::from("login")]
        .into_iter()
        .chain(args.iter().cloned())
        .collect::<Vec<_>>();
    let mut command = build_claude_command(profile, &profile_dir, &login_args);
    let status = match &pending {
        Some(login) => login.run(&mut command),
        None => command.status().map_err(Into::into),
    }
    .context("failed to run `claude auth login`")?;
    anyhow::ensure!(
        status.success(),
        "Claude login cancelled or failed; account not added"
    );
    match pending {
        Some(login) => login.finish(profile),
        None => Ok(profile.to_owned()),
    }
}

/// Shared configuration surface symlinked into a freshly created profile.
///
/// These are the files an account needs to be *equipped* — the same set whose
/// absence produced the "alt profiles lack hooks/skills" reports (cas-5b96),
/// plus the team directory that has to live under CLAUDE_CONFIG_DIR (cas-3585).
const SHARED_PROFILE_ENTRIES: [&str; 8] = [
    "agents",
    "skills",
    "commands",
    "hooks",
    "workflows",
    "output-styles",
    "settings.json",
    "CLAUDE.md",
];

/// Never linked or copied: credentials and per-account identity/history state.
///
/// Sharing any of these across profiles would defeat the point of separate
/// accounts. `.credentials.json` and the securestorage scoping are the account
/// identity itself; `.claude.json`, history, sessions and projects are that
/// account's own record. `settings.local.json` is deliberately private too --
/// the `.local` convention means machine/account-specific overrides.
const PRIVATE_PROFILE_ENTRIES: [&str; 12] = [
    ".credentials.json",
    ".claude.json",
    "settings.local.json",
    "history.jsonl",
    "sessions",
    "projects",
    "session-env",
    "shell-snapshots",
    "statsig",
    "telemetry",
    "stats-cache.json",
    "backups",
];

/// Build the command used for a `--bare` profile launch or account login
/// without executing it. Login is an auth subcommand, not a Claude session.
pub(crate) fn build_claude_command(
    profile: &str,
    profile_dir: &Path,
    args: &[OsString],
) -> Command {
    let mut command = Command::new("claude");
    configure_profile_command(&mut command, profile, profile_dir);
    command.args(args);
    if !args.first().is_some_and(|arg| arg == "auth") {
        enable_chrome_if_supported(&mut command);
    }
    command
}

/// Build a plain Claude launch while preserving the caller's account
/// selectors. This is used when profile probing cannot safely establish an
/// account and the request is non-interactive; defaulting to `main` would be a
/// silent credential switch.
pub(crate) fn build_inherited_claude_command(args: &[OsString]) -> Command {
    let mut command = Command::new("claude");
    scrub_claude_credentials(&mut command);
    command.configure_violet("claude");
    command.args(args);
    enable_chrome_if_supported(&mut command);
    command
}

fn enable_chrome_if_supported(command: &mut Command) {
    // An explicit --chrome or --no-chrome from the caller wins.
    if command
        .get_args()
        .any(|arg| arg == "--chrome" || arg == "--no-chrome")
    {
        return;
    }
    enable_chrome(command, cas_pty::claude_supports_chrome_flag());
}

fn enable_chrome(command: &mut Command, supported: bool) {
    if supported {
        command.arg("--chrome");
    } else {
        tracing::warn!("Skipping --chrome: installed claude CLI does not support Claude in Chrome");
    }
}

/// Warn about a profile directory that Claude will have to bootstrap or log in.
fn warn_about_profile_state(profile: &str, profile_dir: &Path) {
    if !profile_dir.is_dir() {
        eprintln!(
            "Note: {} does not exist yet; Claude will create it.",
            profile_dir.display()
        );
    }
    if probe_login_state(profile, profile_dir) == LoginState::LoggedOut {
        eprintln!(
            "Note: {} is not logged in yet; run `cas claude login {profile}`.",
            profile_dir.display()
        );
    }
}

fn set_profile_env(profile: &str, profile_dir: &Path) {
    // Use the same environment delta as bare launches and login probes. Only
    // this production bootstrap applies it to the process; tests apply the
    // command's delta through TestEnvGuard so every change is restored.
    let mut command = Command::new("claude");
    configure_profile_command(&mut command, profile, profile_dir);
    // SAFETY: every caller runs before telemetry creates background threads.
    for (key, value) in command.get_envs() {
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn resolve_profile_env(
    args: &ClaudeArgs,
    cas_root: Option<&Path>,
) -> Result<Option<(String, PathBuf)>> {
    if args.command.is_some() || args.list_profiles {
        return Ok(None);
    }

    // Factory help and argument errors belong to its parser, before account
    // lookup, login probes or shared-link repair. Bare mode forwards Claude's
    // own flags instead; login and profile listing were handled above.
    if !args.bare {
        let _ = parse_factory_args(args.passthrough_args());
        if cas_mux::gateway::routes_supervisor_client(cas_root, "claude") {
            eprintln!("Home Gateway active: routing Claude supervisor through gateway.");
            return Ok(None);
        }
    }

    let home = dirs::home_dir().context("cannot determine home directory for Claude profiles")?;

    let profile = match args.profile() {
        // An explicitly named account is the no-prompt fast path.
        Some(profile) => {
            crate::account_registry::resolve_existing(
                crate::accounts::Provider::Claude,
                &home,
                profile,
            )?
            .name
        }
        None => {
            let active_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
            let profiles = scan_profiles(&home, active_dir.as_deref()).with_context(|| {
                format!("could not inspect Claude profiles under {}", home.display())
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
                let ambient = active_dir.clone().unwrap_or_else(|| home.join(".claude"));
                eprintln!(
                    "Claude account (ambient): {}",
                    account_line(&home, &ambient)
                );
                crate::account_links::prelaunch(
                    crate::accounts::Provider::Claude,
                    &home,
                    &ambient,
                    io::stdin().is_terminal() && io::stderr().is_terminal(),
                );
                return Ok(None);
            }
        }
    };

    let profile_dir = resolve_profile_dir(&home, &profile);
    warn_about_profile_state(&profile, &profile_dir);
    eprintln!(
        "Using Claude account config: {}",
        account_line(&home, &profile_dir)
    );

    // cas-05cee: a session on a folder without its shared links has no
    // skills, agents, hooks or settings. Link empty slots before launch.
    // The repair never moves the folder; launch what it re-read.
    let profile_dir = crate::account_links::prelaunch(
        crate::accounts::Provider::Claude,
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
/// factory supervisor pane and every `spawn_workers` request then inherit the
/// value through ordinary process environment inheritance.
pub fn apply_profile_env(args: &ClaudeArgs, cas_root: Option<&Path>) -> Result<()> {
    if let Some((profile, profile_dir)) = resolve_profile_env(args, cas_root)? {
        set_profile_env(&profile, &profile_dir);
        // `execute_bare` runs later in the same process; record the choice so the
        // operator is asked once, not once per launch path.
        let _ = SELECTED_PROFILE.set(profile);
    }
    Ok(())
}

/// The account chosen during `apply_profile_env`, for later launch paths.
static SELECTED_PROFILE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Run `cas claude`: factory with a Claude supervisor by default, plain Claude
/// Code under `--bare`, profile listing under `--list-profiles`.
pub fn execute(args: &ClaudeArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    if let Some(command) = &args.command {
        return execute_command(command);
    }

    if args.list_profiles {
        let home =
            dirs::home_dir().context("cannot determine home directory for Claude profiles")?;
        let active_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        print!(
            "{}",
            profile_listing(&home, active_dir.as_deref(), cli.full || cli.json)?
        );
        return Ok(());
    }

    if args.bare {
        return execute_bare(args);
    }

    // `apply_profile_env` already exported CLAUDE_CONFIG_DIR for this process.
    let profile = if cas_mux::gateway::routes_supervisor_client(cas_root, "claude") {
        None
    } else {
        factory_profile(args.profile(), SELECTED_PROFILE.get().map(String::as_str))
    };
    let home = profile
        .map(|_| dirs::home_dir().context("cannot determine home directory for Claude profiles"))
        .transpose()?;
    let factory_args = build_factory_args(args.passthrough_args(), profile, home.as_deref());
    super::factory::execute(&factory_args, cli, cas_root)
}

fn factory_profile<'a>(explicit: Option<&'a str>, picked: Option<&'a str>) -> Option<&'a str> {
    picked.or(explicit)
}

/// Build the factory handoff after account selection. Both an explicitly named
/// profile and a picker result use this same path so the resolver can validate
/// the supervisor against the account config inherited by its pane.
fn build_factory_args(
    args: &[OsString],
    profile: Option<&str>,
    home: Option<&Path>,
) -> FactoryArgs {
    let mut factory_args = parse_factory_args(args);
    factory_args.supervisor_cli = Some("claude".to_string());
    factory_args.supervisor_cli_explicit = true;
    factory_args.supervisor_config_dir = profile
        .zip(home)
        .map(|(profile, home)| resolve_profile_dir(home, profile));
    factory_args
}

/// Parse the trailing arguments as `cas factory` flags.
///
/// Kept separate from `ClaudeArgs` because `FactoryArgs` carries a subcommand,
/// which clap cannot disambiguate from the leading `profile` positional.
fn parse_factory_args(args: &[OsString]) -> FactoryArgs {
    let command = FactoryArgs::augment_args(clap::Command::new("cas claude"));
    let matches = match command.try_get_matches_from(
        std::iter::once(OsString::from("cas claude")).chain(args.iter().cloned()),
    ) {
        Ok(matches) => matches,
        Err(err) => err.exit(),
    };
    match FactoryArgs::from_arg_matches(&matches) {
        Ok(parsed) => parsed,
        Err(err) => err.exit(),
    }
}

/// Plain Claude Code launch. On Unix this replaces the Cassy process with Claude.
fn execute_bare(args: &ClaudeArgs) -> Result<()> {
    // `apply_profile_env` already ran the picker for this process; reuse its
    // answer rather than asking a second time on the way to the same launch.
    // `apply_profile_env` already resolved and announced the account for both
    // the explicit and the picked case. Only the silent fallback below — no
    // explicit profile and no prompt (non-TTY, or a single account) — still
    // needs its own announcement, which is what it printed before this change.
    let profile = SELECTED_PROFILE
        .get()
        .cloned()
        .or_else(|| args.profile().map(str::to_string));
    let Some(profile) = profile else {
        eprintln!(
            "No Claude account override applied; preserving the current environment's account selectors."
        );
        let mut command = build_inherited_claude_command(args.passthrough_args());
        return exec_claude(&mut command);
    };
    let home = dirs::home_dir().context("cannot determine home directory for Claude profiles")?;
    let profile_dir = resolve_profile_dir(&home, &profile);

    let mut command = build_claude_command(&profile, &profile_dir, args.passthrough_args());
    exec_claude(&mut command)
}

fn execute_command(command: &ClaudeCommand) -> Result<()> {
    match command {
        ClaudeCommand::Login { profile, args } => {
            let home =
                dirs::home_dir().context("cannot determine home directory for Claude profiles")?;
            login_profile(&home, profile, args)?;
            Ok(())
        }
    }
}

#[cfg(unix)]
fn exec_claude(command: &mut Command) -> Result<()> {

    let error = command.exec();
    if error.kind() == io::ErrorKind::NotFound {
        anyhow::bail!("could not find `claude` on PATH; install Claude Code or add it to PATH")
    }
    Err(error).context("failed to launch `claude`")
}

#[cfg(not(unix))]
fn exec_claude(_command: &mut Command) -> Result<()> {
    anyhow::bail!("`cas claude --bare` is supported on Unix only")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::time::Instant;

    #[test]
    fn resolves_main_and_named_profiles_under_home() {
        let home = Path::new("/tmp/test-home");

        assert_eq!(resolve_profile_dir(home, "main"), home.join(".claude"));
        assert_eq!(resolve_profile_dir(home, "alt"), home.join(".claude-alt"));
        assert_eq!(resolve_profile_dir(home, "work"), home.join(".claude-work"));
    }

    #[test]
    fn bare_launch_command_sets_profile_scrubs_api_key_and_forwards_args() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let args = vec![OsString::from("--continue"), OsString::from("--verbose")];
        let command = build_claude_command("alt", Path::new("/tmp/.claude-alt"), &args);

        assert_eq!(command.get_program(), OsStr::new("claude"));
        let mut expected = args.clone();
        if cas_pty::claude_supports_chrome_flag() {
            expected.push(OsString::from("--chrome"));
        }
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        let envs = command.get_envs().collect::<Vec<_>>();
        assert!(envs.contains(&(
            OsStr::new("CLAUDE_CONFIG_DIR"),
            Some(OsStr::new("/tmp/.claude-alt"))
        )));
        assert!(envs.contains(&(
            OsStr::new("CLAUDE_SECURESTORAGE_CONFIG_DIR"),
            Some(OsStr::new("/tmp/.claude-alt"))
        )));
        assert!(envs.contains(&(OsStr::new("ANTHROPIC_API_KEY"), None)));
        assert!(envs.contains(&(OsStr::new("ANTHROPIC_AUTH_TOKEN"), None)));
        assert!(envs.contains(&(OsStr::new("CLAUDE_CODE_OAUTH_TOKEN"), None)));
        assert!(envs.contains(&(OsStr::new("CLAUDE_CODE_OAUTH_REFRESH_TOKEN"), None)));
        assert!(envs.contains(&(OsStr::new("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"), None)));
    }

    #[test]
    fn bare_chrome_guard_covers_both_launch_builders_and_skips_auth() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let mut supported = Command::new("claude");
        enable_chrome(&mut supported, true);
        assert_eq!(
            supported.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--chrome")]
        );

        let mut unsupported = Command::new("claude");
        enable_chrome(&mut unsupported, false);
        assert!(unsupported.get_args().next().is_none());

        let login = build_claude_command(
            "alt",
            Path::new("/tmp/.claude-alt"),
            &[OsString::from("auth"), OsString::from("login")],
        );
        assert_eq!(
            login.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("auth"), OsStr::new("login")]
        );
        let opted_out = build_inherited_claude_command(&[OsString::from("--no-chrome")]);
        assert_eq!(
            opted_out.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--no-chrome")]
        );
        let inherited = build_inherited_claude_command(&[OsString::from("--continue")]);
        assert_eq!(
            inherited.get_args().any(|arg| arg == "--chrome"),
            cas_pty::claude_supports_chrome_flag()
        );
    }

    #[cfg(unix)]
    #[test]
    fn auth_probe_failures_return_unknown_cas_fa64() {
        let missing = Command::new("/missing/cas-fa64/claude");
        assert_eq!(
            probe_login_state_command(missing, Duration::from_secs(1)),
            LoginState::Unknown
        );
        let mut invalid = Command::new("sh");
        invalid
            .args(["-c", "printf 'not-json'"])
            .stdout(Stdio::piped());
        assert_eq!(
            probe_login_state_command(invalid, Duration::from_secs(1)),
            LoginState::Unknown
        );
    }

    #[test]
    fn set_profile_env_subprocess_isolates_both_selectors_and_overrides_cas_fa64() {
        const KEYS: [&str; 5] = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ];
        if let Ok(profile) = std::env::var("FA64_PROFILE_PROBE") {
            let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
            for key in KEYS {
                env.set(key, "fixture-override");
            }
            env.set("CLAUDE_CONFIG_DIR", "/tmp/ambient-config");
            env.set("CLAUDE_SECURESTORAGE_CONFIG_DIR", "/tmp/ambient-secure");
            let dir = Path::new("/tmp/.claude-alt");
            let mut command = Command::new("claude");
            configure_profile_command(&mut command, &profile, dir);
            for (key, value) in command.get_envs() {
                match value {
                    Some(value) => env.set(key, value),
                    None => env.remove(key),
                }
            }
            for key in ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"] {
                assert_eq!(
                    std::env::var_os(key),
                    (profile != "main").then(|| dir.as_os_str().to_os_string()),
                    "{key}"
                );
            }
            for key in KEYS {
                assert!(std::env::var_os(key).is_none(), "{key} was not scrubbed");
            }
            return;
        }
        for profile in ["main", "alt"] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "cli::claude::tests::set_profile_env_subprocess_isolates_both_selectors_and_overrides_cas_fa64", "--nocapture"])
                .env("FA64_PROFILE_PROBE", profile)
                .output().unwrap();
            crate::test_child::assert_passed(
                &String::from_utf8_lossy(&output.stdout),
                "cli::claude::tests::set_profile_env_subprocess_isolates_both_selectors_and_overrides_cas_fa64",
            );
            assert!(
                output.status.success(),
                "{profile}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_worker_sources_scrub_all_inherited_overrides_in_pty_child_cas_fa64() {
        use cas_pty::{Pty, PtyConfig, PtyEvent};
        let keys = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ];
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        for key in keys {
            env.set(key, "fixture-override");
        }
        for source in ["explicit", "supervisor"] {
            let mut script = keys
                .iter()
                .map(|key| format!("printf '{key}=%s\\n' \"${{{key}+set}}\""))
                .collect::<Vec<_>>()
                .join("; ");
            script.push_str("; printf 'CLAUDE_CONFIG_DIR=%s\\n' \"$CLAUDE_CONFIG_DIR\"; printf 'CLAUDE_SECURESTORAGE_CONFIG_DIR=%s\\n' \"$CLAUDE_SECURESTORAGE_CONFIG_DIR\"");
            let mut config = PtyConfig {
                command: "sh".into(),
                args: vec!["-c".into(), script],
                ..PtyConfig::default()
            };
            config.apply_claude_config_dir(Some("/tmp/.claude-alt"), Some(source));
            let mut pty = Pty::spawn(format!("claude-{source}-probe"), config).unwrap();
            let mut bytes = Vec::new();
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match pty.recv().await {
                        Some(PtyEvent::Output(output)) => bytes.extend(output),
                        Some(PtyEvent::Exited(code)) => return code,
                        other => panic!("worker probe: {other:?}"),
                    }
                }
            })
            .await;
            pty.kill_tree_force();
            assert_eq!(result.unwrap(), Some(0));
            let output = String::from_utf8_lossy(&bytes).replace('\r', "");
            for key in keys {
                assert!(
                    output.lines().any(|line| line == format!("{key}=")),
                    "{source}: {key} was not scrubbed: {output}"
                );
            }
            for key in ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"] {
                assert!(
                    output
                        .lines()
                        .any(|line| line == format!("{key}=/tmp/.claude-alt")),
                    "{source}: selected {key} missing: {output}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn auth_probe_timeout_returns_unknown_for_a_hung_provider() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 5"]);

        assert_eq!(
            probe_login_state_command(command, Duration::from_millis(40)),
            LoginState::Unknown
        );
    }

    #[test]
    fn inherited_launch_preserves_account_selectors_and_scrubs_credentials() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let args = vec![OsString::from("--continue")];
        let command = build_inherited_claude_command(&args);
        let envs = command.get_envs().collect::<Vec<_>>();

        assert!(!envs.iter().any(|(key, _)| {
            *key == OsStr::new("CLAUDE_CONFIG_DIR")
                || *key == OsStr::new("CLAUDE_SECURESTORAGE_CONFIG_DIR")
        }));
        assert!(envs.contains(&(OsStr::new("ANTHROPIC_API_KEY"), None)));
        assert!(envs.contains(&(OsStr::new("CLAUDE_CODE_OAUTH_TOKEN"), None)));
    }

    #[test]
    fn main_profile_clears_profile_selectors_for_the_legacy_default_store() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let command = build_claude_command("main", Path::new("/tmp/.claude"), &[]);
        let envs = command.get_envs().collect::<Vec<_>>();

        assert!(envs.contains(&(OsStr::new("CLAUDE_CONFIG_DIR"), None)));
        assert!(envs.contains(&(OsStr::new("CLAUDE_SECURESTORAGE_CONFIG_DIR"), None)));
    }

    #[test]
    fn a_leading_factory_flag_is_not_mistaken_for_a_profile() {
        let leading = ClaudeArgs {
            command: None,
            list_profiles: false,
            bare: false,
            args: vec![OsString::from("--workers"), OsString::from("3")],
        };
        assert_eq!(leading.profile(), None);
        assert_eq!(leading.passthrough_args(), leading.args.as_slice());

        let named = ClaudeArgs {
            command: None,
            list_profiles: false,
            bare: false,
            args: vec![
                OsString::from("alt"),
                OsString::from("--workers"),
                OsString::from("3"),
            ],
        };
        assert_eq!(named.profile(), Some("alt"));
        assert_eq!(
            named.passthrough_args(),
            &[OsString::from("--workers"), OsString::from("3")]
        );

        let bare = ClaudeArgs {
            command: None,
            list_profiles: false,
            bare: false,
            args: vec![],
        };
        assert_eq!(bare.profile(), None);
        assert!(bare.passthrough_args().is_empty());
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
        assert_eq!(explicit.supervisor_cli.as_deref(), Some("claude"));
        assert!(explicit.supervisor_cli_explicit);
        assert_eq!(
            explicit.supervisor_config_dir,
            Some(home.join(".claude-alt"))
        );
        assert_eq!(explicit.workers, 3);
        assert!(explicit.start_new);
        assert!(explicit.no_worktrees);
    }

    /// cas-f4ea: `cas claude login` used to create a bare account dir, so a new
    /// account had no shared skills or `/finish`. The builtin equips a new
    /// account without a personal HOME seed and keeps existing commands.
    #[cfg(unix)]
    #[test]
    fn login_equips_new_accounts_and_keeps_existing_commands_cas_f4ea() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let write = |path: &Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(&home.join(".claude/skills/s/SKILL.md"), "shared skill");
        write(&home.join(".claude-old@x.com/commands/finish.md"), "MINE");

        let (fresh, pending) = prepare_login_profile(&home, "fresh@x.com").unwrap();
        assert!(pending.is_some());
        let final_alias = home.join(".claude-fresh@x.com");
        if cfg!(target_os = "macos") {
            // Claude's Keychain service is bound to this final path on macOS.
            assert_eq!(fresh, final_alias);
        } else {
            assert!(!final_alias.exists());
        }
        assert_eq!(
            std::fs::read_link(fresh.join("skills")).unwrap(),
            home.join(".claude/skills")
        );
        assert_eq!(
            std::fs::read_to_string(fresh.join("skills/finish/SKILL.md")).unwrap(),
            crate::builtins::BUILTIN_SKILLS
                .iter()
                .find(|file| file.path == "skills/finish/SKILL.md")
                .unwrap()
                .content
        );

        let (old, pending_old) = prepare_login_profile(&home, "old@x.com").unwrap();
        assert!(pending_old.is_none());
        assert_eq!(
            std::fs::read_to_string(old.join("commands/finish.md")).unwrap(),
            "MINE"
        );
        assert!(
            std::fs::symlink_metadata(old.join("skills")).is_err(),
            "an existing account is not reseeded"
        );
    }

    #[test]
    fn gateway_enabled_skips_local_profile_resolution_and_login_prompt_cas_1d28() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove(cas_mux::gateway::ROUTE_ENV);
        let host_cas = env.home().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::write(host_cas.join("config.toml"), "[factory.gateway]\nenabled = true\n").unwrap();

        let args = ClaudeArgs {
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
