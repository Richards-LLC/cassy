//! `cas opencode` — launch the Cassy factory with an OpenCode supervisor on a
//! chosen profile, and the model such a supervisor runs when none is named.
//!
//! The chosen profile is exported as `CAS_OPENCODE_ACCOUNT_DIR` before the
//! factory starts. The supervisor pane, the worker panes and the checks before
//! them all read that one variable; see `cas_pty::opencode_profiles`.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use cas_pty::opencode::{ACCOUNT_ROOT_ENV, account_root_env};
use cas_pty::{LocalSelection, OpenCodeAt, OpenCodeProfile, PROFILE_OVERRIDES, ServingRoute, opencode_profiles, resolve_opencode_profile};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use super::Cli;
use super::factory::{FactoryArgs, FactoryCommands};
use crate::bounded_process::Command;
use crate::opencode_preflight::{opencode_route_for_selector, preflight_opencode_model};

/// Arguments for `cas opencode [profile] [factory-args...]`.
#[derive(Args, Clone, Debug)]
#[command(subcommand_precedence_over_arg = true)]
pub struct OpenCodeArgs {
    #[command(subcommand)]
    pub command: Option<OpenCodeCommand>,

    /// List OpenCode profiles and their folders, then exit.
    #[arg(long = "list-profiles")]
    pub list_profiles: bool,

    /// Open plain OpenCode on this profile instead of the Cassy factory.
    #[arg(long = "bare")]
    pub bare: bool,

    /// `[PROFILE]`, then `--model PROVIDER/MODEL` and `cas factory` flags (or OpenCode flags with `--bare`).
    ///
    /// `main` is your usual OpenCode setup; any other name is the folder
    /// ~/.opencode-<name>. Without one, a terminal asks when there are several,
    /// and a script keeps the profile its environment selects, else `main`.
    //
    // One list, as in `cas codex`: clap would refuse a leading factory flag
    // beside a positional of its own.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,

    #[arg(skip)]
    launch: Option<Box<LaunchArgs>>,
}

#[derive(Subcommand, Clone, Debug)]
pub enum OpenCodeCommand {
    /// Sign in to a provider on one OpenCode profile, creating the profile if it is new.
    Login {
        /// `main` is your usual OpenCode setup; any other name is ~/.opencode-<name>.
        profile: String,

        /// Remaining arguments passed to `opencode auth login`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },

    /// `cas opencode doctor`, `status` and the rest, as under `cas factory`.
    #[command(flatten)]
    Factory(FactoryCommands),
}

/// Why `name` can't be a profile: `cas opencode <name>` is a command, which wins
/// even over a folder of that name.
fn command_clash(name: &str) -> Option<String> {
    OpenCodeArgs::augment_args(clap::Command::new("cas opencode"))
        .find_subcommand(name)
        .map(|_| format!("`cas opencode {name}` is a command, so {name:?} can't be a profile"))
}

/// The profiles `cas opencode <name>` can open.
pub(crate) fn launchable_profiles(home: &Path) -> Result<Vec<OpenCodeProfile>> {
    let mut profiles = opencode_profiles(home).map_err(anyhow::Error::msg)?;
    profiles.retain(|profile| command_clash(&profile.name).is_none());
    Ok(profiles)
}

fn refuse_command_name(name: &str) -> Result<()> {
    match command_clash(name) {
        Some(clash) => anyhow::bail!("{clash}. Pick another name, and rename ~/.opencode-{name} if you have one"),
        None => Ok(()),
    }
}

/// The profile [`apply_profile_env`] settled on, for [`execute`]. Unset when the
/// operator chose none: the environment alone can't tell that from `main`.
static SELECTED_PROFILE: std::sync::OnceLock<OpenCodeProfile> = std::sync::OnceLock::new();

/// Launch factory with OpenCode as the supervisor (shortcut for `cas factory --supervisor-cli=opencode`)
#[derive(Parser, Clone, Debug)]
#[command(name = "cas opencode")]
struct LaunchArgs {
    /// Model the supervisor runs, as OpenCode names it.
    #[arg(long, value_name = "PROVIDER/MODEL", conflicts_with = "supervisor_spec")]
    model: Option<String>,

    #[command(flatten)]
    factory: FactoryArgs,
}

impl OpenCodeArgs {
    /// The first argument, unless it is a flag.
    fn profile(&self) -> Option<&str> {
        self.args.first()?.to_str().filter(|first| !first.starts_with('-'))
    }

    fn passthrough_args(&self) -> &[OsString] {
        &self.args[usize::from(self.profile().is_some())..]
    }

    /// The trailing positional captures even global flags after a profile.
    /// Let clap parse them with the factory options before logging starts.
    pub(super) fn parse_launch(&mut self, root: &clap::Command) -> Result<Option<clap::ArgMatches>, clap::Error> {
        if self.bare || self.list_profiles || self.command.is_some() {
            return Ok(None);
        }
        let globals = root.get_arguments().filter(|arg| arg.is_global_set()).cloned();
        let name = OsString::from("cas opencode");
        let mut matches = LaunchArgs::command()
            .args(globals)
            .try_get_matches_from(std::iter::once(&name).chain(self.passthrough_args()))?;
        self.launch = Some(Box::new(LaunchArgs::from_arg_matches_mut(&mut matches)?));
        Ok(Some(matches))
    }

    /// The factory launch these arguments ask for.
    pub(crate) fn factory_args(&self) -> FactoryArgs {
        let LaunchArgs { model, factory: mut args } = self.launch.as_deref().cloned().unwrap_or_else(|| {
            let name = OsString::from("cas opencode");
            LaunchArgs::parse_from(std::iter::once(&name).chain(self.passthrough_args()))
        });
        if let Some(OpenCodeCommand::Factory(command)) = &self.command {
            args.command = Some(command.clone());
        }
        args.supervisor_cli = Some("opencode".to_string());
        args.supervisor_cli_explicit = true;
        if let Some(model) = model {
            args.supervisor_spec = Some(serde_json::json!({"cli": "opencode", "model": model}).to_string());
        }
        args
    }
}

fn home() -> Result<std::path::PathBuf> {
    dirs::home_dir().context("cannot determine the home directory for OpenCode profiles")
}

/// Export the chosen profile before anything starts a thread or a pane:
/// `set_var` in a multi-threaded process is undefined behaviour.
pub fn apply_profile_env(args: &OpenCodeArgs) -> Result<()> {
    if args.command.is_some() || args.list_profiles {
        return Ok(());
    }
    // Help and flag errors come before any question about a profile, and a
    // factory command such as `status` has none to ask.
    if !args.bare && args.factory_args().command.is_some() && args.profile().is_none() {
        return Ok(());
    }
    let home = home()?;
    let profile = match args.profile() {
        Some(name) => {
            refuse_command_name(name)?;
            resolve_opencode_profile(&home, name).map_err(|reason| {
                // The reason lists every folder, these too.
                let clashes: Vec<_> = opencode_profiles(&home).unwrap_or_default().iter()
                    .filter_map(|profile| command_clash(&profile.name))
                    .map(|clash| format!(". {clash}"))
                    .collect();
                anyhow::anyhow!("{reason}{}", clashes.concat())
            })?
        }
        None => {
            let profiles = launchable_profiles(&home)?;
            if profiles.len() > 1 && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                choose_profile(&home, profiles)?
            } else {
                if let Some(root) = std::env::var_os(ACCOUNT_ROOT_ENV).filter(|root| !root.is_empty()) {
                    let root = std::path::PathBuf::from(root);
                    eprintln!("OpenCode profile (from {ACCOUNT_ROOT_ENV}): {}", root.display());
                    let _ = SELECTED_PROFILE.set(OpenCodeProfile { name: root.display().to_string(), root: Some(root) });
                }
                return Ok(());
            }
        }
    };
    eprintln!("Using OpenCode profile: {} ({})", profile.name, profile.config_dir(&home).display());
    // SAFETY: the caller runs before telemetry creates background threads.
    unsafe {
        match &profile.root {
            Some(root) => std::env::set_var(ACCOUNT_ROOT_ENV, root),
            None => OpenCodeProfile::main_env_remove().iter().for_each(|key| std::env::remove_var(key)),
        }
    }
    let _ = SELECTED_PROFILE.set(profile);
    Ok(())
}

fn choose_profile(home: &Path, profiles: Vec<OpenCodeProfile>) -> Result<OpenCodeProfile> {
    use super::interactive::{PickerItem, PickerTag, pick};
    let items: Vec<_> = profiles.iter()
        .map(|profile| PickerItem {
            label: profile.name.clone(),
            tags: vec![PickerTag { text: profile.config_dir(home).display().to_string() }],
        })
        .collect();
    let chosen = pick("Choose OpenCode profile", &items)?.context("OpenCode profile selection cancelled")?;
    Ok(profiles.into_iter().nth(chosen).expect("the picker returns one of its rows"))
}

/// Run `cas opencode`. [`apply_profile_env`] has already settled the profile.
pub fn execute(args: &OpenCodeArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    if let Some(OpenCodeCommand::Login { profile, args }) = &args.command {
        return login(&home()?, profile, args);
    }
    anyhow::ensure!(
        !args.bare || args.command.is_none(),
        "--bare opens plain OpenCode, so it takes a profile, not a factory command"
    );
    if args.list_profiles {
        print!("{}", profile_listing(&home()?)?);
        return Ok(());
    }
    if args.bare {
        return open_plain(SELECTED_PROFILE.get(), args.passthrough_args());
    }
    super::factory::execute(&args.factory_args(), cli, cas_root)
}

fn profile_listing(home: &Path) -> Result<String> {
    let active = std::env::var_os(ACCOUNT_ROOT_ENV).filter(|root| !root.is_empty()).map(std::path::PathBuf::from);
    let mut output = String::from("Usage: cas opencode <profile> [factory-args...]\n\nOpenCode profiles:\n");
    for profile in opencode_profiles(home).map_err(anyhow::Error::msg)? {
        let mut notes = String::new();
        if profile.root == active {
            notes.push_str("  (active)");
        }
        if !profile.configured(home) {
            notes.push_str("  (no settings or agent login yet)");
        }
        if let Some(clash) = command_clash(&profile.name) {
            notes.push_str(&format!("  ({clash}; rename the folder)"));
        }
        output.push_str(&format!("  {}{notes}\n    {}\n", profile.name, profile.config_dir(home).display()));
    }
    output.push_str("\nAdd one: cas opencode login <profile>\n");
    Ok(output)
}

/// `opencode` on the chosen profile, or exactly as typed when none was chosen.
/// A chosen one, `main` too, gets a private server: OpenCode's shared one holds
/// one port for the whole machine, and answers for the profile that started it.
fn opencode_command(profile: Option<&OpenCodeProfile>, args: &[OsString]) -> Result<Command> {
    let mut command = Command::new("opencode");
    let Some(profile) = profile else {
        command.args(args);
        return Ok(command);
    };
    // What follows `--` is a prompt or a path, never a flag.
    let (flags, rest) = args.split_at(args.iter().position(|arg| arg == "--").unwrap_or(args.len()));
    command.args(flags);
    if uses_shared_server(flags) {
        command.arg("--standalone");
    }
    command.args(rest);
    match &profile.root {
        Some(root) => {
            command.envs(account_root_env(&root.to_string_lossy(), None, None).map_err(anyhow::Error::msg)?);
            PROFILE_OVERRIDES.iter().for_each(|key| { command.env_remove(key); });
        }
        None => OpenCodeProfile::main_env_remove().iter().for_each(|key| { command.env_remove(key); }),
    }
    Ok(command)
}

/// Whether OpenCode would go to its shared server for `args`. Measured on
/// 2.7.0: the commands named here refuse `--standalone`. They read only the
/// profile's folders, run a server of their own, or manage the shared one. Any
/// other command gets the flag, so one this list misses stops with an error
/// instead of answering for another profile.
fn uses_shared_server(args: &[OsString]) -> bool {
    let text: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    if text.iter().any(|arg| arg == "--standalone" || arg == "--server" || arg.starts_with("--server=")) {
        return false;
    }
    let word = |index: usize| text.get(index).map_or("", |word| word.as_ref());
    !matches!(
        (word(0), word(1)),
        ("upgrade" | "update" | "uninstall" | "acp" | "service" | "pair" | "serve", _)
            | ("debug", "paths" | "heap-dump")
            | ("mcp", "add")
            | ("plugin", "add" | "check" | "update" | "remove")
    )
}

fn open_plain(profile: Option<&OpenCodeProfile>, args: &[OsString]) -> Result<()> {
    if let Some(root) = profile.and_then(|profile| profile.root.as_deref()).filter(|root| !root.is_dir()) {
        anyhow::bail!("the OpenCode profile folder {} does not exist", root.display());
    }
    let mut command = opencode_command(profile, args)?;
    #[cfg(unix)]
    {
        Err(command.exec()).context("could not run `opencode`")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("could not run `opencode`")?;
        anyhow::ensure!(status.success(), "`opencode` exited with {status}");
        Ok(())
    }
}

fn login(home: &Path, name: &str, args: &[OsString]) -> Result<()> {
    refuse_command_name(name)?;
    let profile = match resolve_opencode_profile(home, name) {
        Ok(profile) => profile,
        Err(_) if cas_pty::is_profile_name(name) => OpenCodeProfile::named(home, name),
        Err(reason) => anyhow::bail!(reason),
    };
    let login_args: Vec<_> = ["auth", "login"].into_iter().map(OsString::from).chain(args.iter().cloned()).collect();
    let mut command = opencode_command(Some(&profile), &login_args)?;
    if let Some(root) = &profile.root {
        create_private_dir(root)?;
        create_private_dir(&profile.config_dir(home))?;
    }
    let status = command.status().context("could not run `opencode auth login`")?;
    // Nothing is removed on a cancel: the folder may hold settings or an older login.
    anyhow::ensure!(status.success(), "OpenCode login on profile {name} was cancelled or failed");
    eprintln!("Signed in on profile {name}. Its settings are in {}", profile.config_dir(home).display());
    eprintln!(
        "Plain OpenCode (`cas opencode --bare {name}`) uses this login. Factory agents don't see it: each has its own database, and takes logins only from {}",
        profile.auth_file(home).display()
    );
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).with_context(|| format!("could not create {}", path.display()))
}

/// The model an OpenCode supervisor started from `at` runs when neither the
/// launch nor Cassy's settings name one.
pub(crate) fn supervisor_model(at: &OpenCodeAt) -> Result<String> {
    at.local_selection(None)
        .and_then(choose)
        .map_err(|reason| anyhow::anyhow!("Cannot choose a model for the OpenCode supervisor: {reason}"))
}

/// An `opencode` wrapper may start the model's server when a launch names it,
/// and hold its answer until the model is loaded. Prowl's waits up to 180 s.
const COLD_START: Duration = Duration::from_secs(190);

/// Refuse a supervisor whose model cannot run now, before any session changes.
pub(crate) fn check_supervisor_model(model: &str, at: &OpenCodeAt) -> Result<()> {
    let check = || {
        if opencode_route_for_selector(model)? == ServingRoute::Local {
            println!("Checking {model}. If its server is starting, this can take up to 3 minutes.");
            at.local_target(model, Some(COLD_START))?;
        }
        preflight_opencode_model(model, at)
    };
    check().map_err(|reason: String| anyhow::anyhow!("supervisor launch refused: {reason}"))
}

/// OpenCode's own choice when it stays on this machine, else the only model
/// loaded here. The choice may name a server that is still cold: the launch
/// check starts from the model's name and has the last word.
fn choose(found: LocalSelection) -> Result<String, String> {
    const NAME_ONE: &str = "Name one with `cas opencode --model provider/model`";
    if let Some(model) = found.configured {
        let provider = model.split_once('/').map_or(model.as_str(), |(provider, _)| provider);
        if cas_pty::hosted_route(provider).is_some() {
            return Err(format!(
                "OpenCode is set to {model}, which does not run on this machine. {NAME_ONE}, or use `--model {model}` to run that one"
            ));
        }
        return Ok(model);
    }
    let (ready, down): (Vec<_>, Vec<_>) =
        found.models.into_iter().partition(|model| model.local && model.problem.is_none());
    match ready.as_slice() {
        [only] => Ok(only.selector.clone()),
        [] => {
            let why: String = down.iter()
                .filter_map(|model| Some(format!("\n  {}: {}", model.selector, model.problem.as_ref()?)))
                .chain(found.server_problems.iter().map(|problem| format!("\n  {problem}")))
                .collect();
            Err(format!(
                "OpenCode's settings choose no model and none is loaded on this machine. Load one, or set `model` in OpenCode's settings{why}"
            ))
        }
        several => {
            let names: Vec<_> = several.iter().map(|model| model.selector.as_str()).collect();
            Err(format!("{} models are loaded on this machine: {}. {NAME_ONE}", names.len(), names.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_pty::LocalModel;

    #[test]
    fn a_supervisor_without_a_named_model_stays_on_this_machine() {
        let model = |selector: &str, problem: Option<&str>| LocalModel {
            selector: selector.into(),
            local: true,
            variants: vec![],
            default_variant: None,
            problem: problem.map(String::from),
        };
        let pick = |configured: Option<&str>, models: &[LocalModel]| {
            choose(LocalSelection { configured: configured.map(String::from), models: models.to_vec(), server_problems: vec![] })
        };
        let (one, two) = (model("lab/one", None), model("lab/two", None));
        let cold = model("lab/cold", Some("connection refused"));

        // A cold configured model is kept, never swapped for a loaded one.
        assert_eq!(pick(Some("lab/cold"), &[one.clone(), cold.clone()]).unwrap(), "lab/cold");
        assert_eq!(pick(None, &[cold.clone(), one.clone()]).unwrap(), "lab/one");

        let hosted = pick(Some("deepseek/deepseek-flash"), &[one.clone()]).unwrap_err();
        assert!(hosted.contains("--model deepseek/deepseek-flash"), "{hosted}");
        let several = pick(None, &[one, two]).unwrap_err();
        assert!(["lab/one", "lab/two", "--model"].iter().all(|part| several.contains(part)), "{several}");
        let none = pick(None, &[cold]).unwrap_err();
        assert!(["lab/cold", "connection refused"].iter().all(|part| none.contains(part)), "{none}");
        let remote = LocalModel { local: false, ..model("lab/away", Some("not on this machine")) };
        let away = pick(None, &[remote]).unwrap_err();
        assert!(away.contains("lab/away: not on this machine"), "{away}");
        // Settings that give only a server's address list no model while it is down.
        let offline = choose(LocalSelection {
            configured: None,
            models: vec![],
            server_problems: vec!["no answer at 127.0.0.1:1".into()],
        }).unwrap_err();
        assert!(offline.contains("no answer at 127.0.0.1:1"), "{offline}");
    }
}
