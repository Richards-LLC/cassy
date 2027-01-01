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
use cas_pty::{LocalSelection, MAIN_PROFILE, OpenCodeAt, OpenCodeProfile, ServingRoute, opencode_profiles, resolve_opencode_profile};
use clap::{Args, Parser, Subcommand};

use super::Cli;
use super::factory::FactoryArgs;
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
}

/// Launch factory with OpenCode as the supervisor (shortcut for `cas factory --supervisor-cli=opencode`)
#[derive(Parser)]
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

    /// The factory launch these arguments ask for. Exits on `--help` or a bad flag.
    pub(crate) fn factory_args(&self) -> FactoryArgs {
        let name = OsString::from("cas opencode");
        let LaunchArgs { model, factory: mut args } =
            LaunchArgs::parse_from(std::iter::once(&name).chain(self.passthrough_args()));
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
    if !args.bare {
        // Help and flag errors come before any question about a profile.
        let _ = args.factory_args();
    }
    let home = home()?;
    let profile = match args.profile() {
        Some(name) => resolve_opencode_profile(&home, name).map_err(anyhow::Error::msg)?,
        None => {
            let profiles = opencode_profiles(&home).map_err(anyhow::Error::msg)?;
            if profiles.len() > 1 && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                choose_profile(&home, profiles)?
            } else {
                if let Some(root) = std::env::var_os(ACCOUNT_ROOT_ENV).filter(|root| !root.is_empty()) {
                    eprintln!("OpenCode profile (from {ACCOUNT_ROOT_ENV}): {}", Path::new(&root).display());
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
    if args.list_profiles {
        print!("{}", profile_listing(&home()?)?);
        return Ok(());
    }
    if args.bare {
        return open_plain(args.passthrough_args());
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
            notes.push_str("  (no settings or login yet)");
        }
        output.push_str(&format!("  {}{notes}\n    {}\n", profile.name, profile.config_dir(home).display()));
    }
    output.push_str("\nAdd one: cas opencode login <profile>\n");
    Ok(output)
}

/// `opencode` on the named profile in `root`, or on the user's own setup.
/// A named profile gets a private server: OpenCode's shared one holds one port
/// for the whole machine, and answers for the profile that started it.
fn opencode_command(root: Option<&Path>, args: &[OsString], private: bool) -> Result<Command> {
    let mut command = Command::new("opencode");
    command.args(args);
    if let Some(root) = root {
        let env = account_root_env(&root.to_string_lossy(), None, None).map_err(anyhow::Error::msg)?;
        command.envs(env);
        if private && !args.iter().any(|arg| arg == "--standalone" || arg == "--server") {
            command.arg("--standalone");
        }
    }
    Ok(command)
}

fn open_plain(args: &[OsString]) -> Result<()> {
    let root = std::env::var_os(ACCOUNT_ROOT_ENV).filter(|root| !root.is_empty()).map(std::path::PathBuf::from);
    if let Some(root) = root.as_deref().filter(|root| !root.is_dir()) {
        anyhow::bail!("the OpenCode profile folder {} does not exist", root.display());
    }
    // `opencode debug paths` and a few other commands take no server flag.
    let screen = args.first().is_none_or(|first| first.to_string_lossy().starts_with('-'));
    let mut command = opencode_command(root.as_deref(), args, screen)?;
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
    let profile = match resolve_opencode_profile(home, name) {
        Ok(profile) => profile,
        Err(_) if cas_pty::is_profile_name(name) => OpenCodeProfile::named(home, name),
        Err(reason) => anyhow::bail!(reason),
    };
    let login_args: Vec<_> = ["auth", "login"].into_iter().map(OsString::from).chain(args.iter().cloned()).collect();
    let Some(root) = &profile.root else {
        let mut command = opencode_command(None, &login_args, false)?;
        OpenCodeProfile::main_env_remove().iter().for_each(|key| { command.env_remove(key); });
        let status = command.status().context("could not run `opencode auth login`")?;
        anyhow::ensure!(status.success(), "OpenCode login cancelled or failed");
        return Ok(());
    };
    let created = !root.exists();
    if created {
        create_private_dir(root)?;
    }
    create_private_dir(&profile.config_dir(home))?;
    let status = opencode_command(Some(root), &login_args, true)?.status();
    if !status.as_ref().is_ok_and(|status| status.success()) {
        if created {
            let _ = std::fs::remove_dir_all(root);
        }
        status.context("could not run `opencode auth login`")?;
        anyhow::bail!("OpenCode login cancelled or failed");
    }
    share_keys_with_agents(root, &profile.auth_file(home))?;
    eprintln!("Profile {name} is ready. Its settings go in {}", profile.config_dir(home).join("opencode.jsonc").display());
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).with_context(|| format!("could not create {}", path.display()))
}

/// OpenCode 2.x saves a login to the profile's own database, but each factory
/// agent has a database of its own, filled from `auth.json`. Put the profile's
/// API keys there. An OAuth login stays where it is: its refresh token works
/// once, so a copy would sign the other holder out.
fn share_keys_with_agents(root: &Path, auth_file: &Path) -> Result<()> {
    let args = ["auth", "export"].map(OsString::from);
    let output = opencode_command(Some(root), &args, true)?.output().context("could not run `opencode auth export`")?;
    // Never relay this output: it holds the keys.
    let logins: Vec<serde_json::Value> = output.status.success()
        .then(|| serde_json::from_slice(&output.stdout).ok())
        .flatten()
        .context("OpenCode saved the login but did not list it, so factory agents can't use it yet")?;
    let mut shared: serde_json::Map<String, serde_json::Value> = match std::fs::read(auth_file) {
        Ok(existing) => serde_json::from_slice(&existing).with_context(|| format!("{} is not valid JSON", auth_file.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(error) => return Err(error).with_context(|| format!("could not read {}", auth_file.display())),
    };
    for login in &logins {
        let Some(provider) = login["integrationID"].as_str() else { continue };
        if login["active"] == true && login["value"]["type"] == "key" {
            shared.insert(provider.to_string(), serde_json::json!({"type": "api", "key": login["value"]["key"]}));
        } else if login["value"]["type"] != "key" {
            eprintln!("Note: factory agents can't use the {provider} login. They use API keys only.");
        }
    }
    let folder = auth_file.parent().expect("auth.json is in the data folder");
    // A new file is private to the user, and replaces the old one whole.
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer_pretty(&mut file, &shared)?;
    file.persist(auth_file).with_context(|| format!("could not write {}", auth_file.display()))?;
    Ok(())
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
