//! OpenCode launch check and account-root layout helpers.
//!
//! A named profile keeps its settings, logins and state under one account root.
//! These helpers only resolve and render environment entries; they do not
//! create directories or copy credentials.

use crate::PtyConfig;
use crate::codex_hook_warning::{ProbeOutput, executable_in, probe_in};
use crate::opencode_profile::OpenCodeProfile;
use crate::opencode_local::{LocalModel, LocalSelection, LocalTarget, SERVER_TIMEOUT, Settings, check_local_server, hosted_route};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Environment variable naming an agent's own OpenCode database file.
pub(crate) const DATABASE_ENV: &str = "OPENCODE_DB";

/// Under a project's `.cas`: one folder per agent, holding its database. OpenCode
/// copies the user's logins into every database it creates.
pub const AGENTS_DIRECTORY: &str = "opencode/agents";

/// Every parent of one-folder-per-agent state that ends with its agent.
pub const AGENT_FOLDERS: [&str; 2] = [AGENTS_DIRECTORY, crate::AGY_AGENTS_DIRECTORY];

/// Let only the user into the folders that hold agents' databases.
pub fn close_agent_folders(agents: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(agents, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Remove a retired agent's folder: its database, `-wal` and `-shm` files and state.
pub fn remove_agent_folder(cas_root: &Path, name: &str) -> std::io::Result<()> {
    if Path::new(name).file_name() != Some(name.as_ref()) {
        return Err(std::io::Error::other("invalid OpenCode agent name"));
    }
    for agents in AGENT_FOLDERS {
        match std::fs::remove_dir_all(cas_root.join(agents).join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The one hosted model a worker reaches through OpenCode's own login.
pub const DEEPSEEK_MODEL: &str = "deepseek/deepseek-flash";
pub const DEEPSEEK_ENDPOINT: &str = "https://api.deepseek.com";

/// The provider entry for [`DEEPSEEK_MODEL`]. The operator's login goes with
/// the request, so no project settings may choose the address. OpenCode reads
/// it from the provider, the model and the effort variant.
pub(crate) fn login_provider_config(model: &str) -> Option<serde_json::Value> {
    let (provider, id) = model.split_once('/').filter(|_| model == DEEPSEEK_MODEL)?;
    let address = serde_json::json!({"baseURL": DEEPSEEK_ENDPOINT});
    let variants = ["none", "low", "high", "max"].map(|id| serde_json::json!({"id": id, "settings": address}));
    Some(serde_json::json!({
        provider: {
            "settings": address,
            "models": {id: {"settings": address, "variants": variants}},
        }
    }))
}

/// A flag no OpenCode has. OpenCode names every flag it does not know before it
/// starts anything, so adding this one tests the real launch arguments without
/// opening a session.
const FLAG_CHECK: &str = "--cassy-flag-check";

/// 2.6.7 answers the flag check in 0.05 s and lists models in 1.6 s.
const PROBE_BUDGET: Duration = Duration::from_secs(15);

/// Run the launch's own OpenCode, with `args` in place of the launch arguments.
fn probe(config: &PtyConfig, args: Option<&[&str]>, budget: Duration) -> Result<ProbeOutput, String> {
    // OpenCode would create a missing folder and run on empty settings.
    if let Some(root) = profile_root(config).filter(|root| !Path::new(root).is_dir()) {
        return Err(format!("the chosen OpenCode profile's folder {root} does not exist. `cas opencode --list-profiles` lists the ones that do"));
    }
    let command = config.effective_command();
    // A worker may run under `nice`; keep that wrapper.
    let wrapper = config.args.iter().position(|arg| config.command != command && arg == command);
    let mut full = config.args.clone();
    if let Some(args) = args {
        full.truncate(wrapper.map_or(0, |index| index + 1));
        full.extend(args.iter().map(|arg| arg.to_string()));
    } else {
        full.push(FLAG_CHECK.to_string());
    }
    executable_in(config)
        .ok_or_else(|| "the `opencode` command was not found".to_string())
        .and_then(|executable| {
            probe_in(&executable, config, &full, budget)
                .ok_or_else(|| format!("`opencode` did not answer within {} ms", budget.as_millis()))
        })
}

/// The folder of the named profile `config` runs on.
fn profile_root(config: &PtyConfig) -> Option<&str> {
    config.env.iter().rev().find_map(|(key, value)| (key == ACCOUNT_ROOT_ENV).then_some(value.as_str()))
}

/// Check that the installed OpenCode accepts every flag this launch passes.
fn check_opencode_flags(config: &PtyConfig) -> Result<(), String> {
    let output = probe(config, None, PROBE_BUDGET)?;
    let refused: Vec<&str> = output
        .stderr
        .lines()
        .filter_map(|line| line.split_once("Unrecognized flag: ")?.1.split_whitespace().next())
        .collect();
    if refused == [FLAG_CHECK] {
        return Ok(());
    }
    let version = probe(config, Some(&["--version"]), PROBE_BUDGET).map_or_else(
        |_| "of unknown version".to_string(),
        |output| {
            let version = output.stdout.trim().trim_start_matches("opencode ").trim_start_matches('v');
            let numbered = version.split('.').count() == 3 && version.split('.').all(|part| part.parse::<u32>().is_ok());
            if numbered { version.to_string() } else { "of unknown version".to_string() }
        },
    );
    let refused: Vec<&str> = refused.into_iter().filter(|flag| config.args.iter().any(|arg| arg == flag)).collect();
    let problem = if refused.is_empty() {
        "does not check its launch flags the way OpenCode 2.x does".to_string()
    } else {
        format!("refuses {}, which Cassy starts it with", refused.join(", "))
    };
    Err(format!(
        "the installed OpenCode {version} {problem}. Install a version Cassy supports (checked on 2.6.7)"
    ))
}

/// Where a caller with nothing to launch yet asks OpenCode from: the folder of
/// the launch it has in mind, and that launch's `PATH` and profile when they
/// aren't its own.
pub struct OpenCodeAt {
    pub folder: PathBuf,
    pub path: Option<String>,
    /// `None` is the profile this process runs under.
    pub profile: Option<OpenCodeProfile>,
}

impl OpenCodeAt {
    pub fn here() -> Result<Self, String> {
        let folder = std::env::current_dir().map_err(|error| error.to_string())?;
        Ok(Self { folder, path: None, profile: None })
    }

    // Every probe runs `with_fresh_database`, so nothing is kept at these paths.
    fn config(&self, name: &str, model: Option<&str>) -> Result<PtyConfig, String> {
        let home = dirs::home_dir().ok_or("home directory is unavailable")?;
        let mut config = PtyConfig::opencode(name, "worker", self.folder.clone(), Some(&home.join(".cas")), None, None, model, None, None);
        config.env.extend(self.path.clone().map(|path| ("PATH".to_string(), path)));
        if let Some(profile) = &self.profile {
            profile.select(&mut config);
        }
        Ok(config)
    }

    /// The flag check on a bare worker launch.
    pub fn check_install(&self) -> Result<(), String> {
        with_fresh_database(&self.config("flag-check", None)?, |config, _| check_opencode_flags(config))
    }

    /// Where a launch from here sends requests for a local `model`. Refuses one
    /// whose requests could leave this machine. An `opencode` wrapper may first
    /// start the server of the model named here, so a caller that can wait for
    /// that passes a longer `budget`.
    pub fn local_target(&self, model: &str, budget: Option<Duration>) -> Result<LocalTarget, String> {
        let budget = budget.unwrap_or(PROBE_BUDGET);
        with_fresh_database(&self.config("settings", Some(model))?, |config, _| settings_in_force(config, budget)?.target(model, None))
    }

    /// The models of the servers on this machine, asked now.
    pub fn local_models(&self) -> Result<Vec<LocalModel>, String> {
        Ok(self.local_selection(None)?.models)
    }

    /// The same models beside the user's own default, from one settings listing.
    ///
    /// This names no model to OpenCode: an `opencode` wrapper may refuse a
    /// provider it does not know, or start a server for one it does.
    pub fn local_selection(&self, budget: Option<Duration>) -> Result<LocalSelection, String> {
        let deadline = budget.map(|budget| Instant::now() + budget);
        let budget = budget.unwrap_or(PROBE_BUDGET);
        let settings = with_fresh_database(&self.config("settings", None)?, |config, _| settings_in_force(config, budget))?;
        Ok(settings.local_selection(deadline))
    }

    /// The local models a supervisor launched from here could name, each with
    /// what would stop it, beside the `known` and configured ones OpenCode lists.
    pub fn launch_models(&self, mut known: BTreeSet<String>) -> Result<(Vec<LocalModel>, BTreeSet<String>), String> {
        let settings = with_fresh_database(&self.config("settings", None)?, |config, _| settings_in_force(config, PROBE_BUDGET))?;
        known.extend(settings.defined_models());
        let offered = self.offered(known)?;
        let mut models = settings.local_selection(None).models;
        for model in &mut models {
            let Some((provider, id)) = model.selector.split_once('/') else { continue };
            if let (_, Some(selected)) = settings.variants(provider, id) {
                let target = settings.target(&model.selector, Some(selected));
                if target != settings.target(&model.selector, None) {
                    model.local = target.is_ok();
                    model.problem = target.and_then(|target| check_local_server(&target, SERVER_TIMEOUT)).err();
                }
            }
            if model.problem.is_none() && settings.defines(provider, id) && !offered.contains(&model.selector) {
                model.problem = Some(not_offered(&model.selector));
            }
        }
        Ok((models, offered))
    }

    /// Whether [`settle_opencode_launch`] would accept the local `model` now. A
    /// supervisor starts at the effort the settings select for it. One that the
    /// settings don't define is added at launch, so OpenCode need not list it.
    pub fn check_local_launch(&self, model: &str, supervisor: bool) -> Result<(), String> {
        let settings = with_fresh_database(&self.config("settings", Some(model))?, |config, _| settings_in_force(config, PROBE_BUDGET))?;
        let (provider, id) = model.split_once('/').unwrap_or((model, ""));
        let variant = settings.variants(provider, id).1.filter(|_| supervisor);
        check_local_server(&settings.target(model, variant)?, SERVER_TIMEOUT)?;
        if settings.defines(provider, id) && self.offered([model.to_string()].into())?.is_empty() {
            return Err(not_offered(model));
        }
        Ok(())
    }

    /// Which of the `known` models a launch from here could name. OpenCode's
    /// listing is free text that can carry diagnostics, so it only confirms a
    /// name that is already known.
    pub fn offered(&self, known: BTreeSet<String>) -> Result<BTreeSet<String>, String> {
        let listed = with_fresh_database(&self.config("model-list", None)?, |config, _| listed_models(config))?;
        Ok(known.into_iter().filter(|model| listed.contains(model)).collect())
    }

    /// Check the DeepSeek API login that OpenCode imports for a new worker.
    pub fn check_deepseek_login(&self) -> Result<(), String> {
        check_deepseek_login(&self.config("login-check", None)?)
    }
}

/// OpenCode imports the user's logins when it creates a database. Keep that
/// copy in a private directory and remove it even if the probe fails.
fn with_fresh_database<T>(
    config: &PtyConfig,
    run: impl FnOnce(&mut PtyConfig, &Path) -> Result<T, String>,
) -> Result<T, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("cassy-opencode-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let state = builder
        .tempdir()
        .map_err(|error| format!("could not create private OpenCode probe directory: {error}"))?;
    let mut probe_config = config.clone();
    for (key, file) in [(DATABASE_ENV, "opencode.db"), ("XDG_STATE_HOME", "state")] {
        probe_config.env.push((key.to_string(), state.path().join(file).display().to_string()));
    }
    let result = run(&mut probe_config, state.path());
    state.close().map_err(|error| format!("could not remove private OpenCode probe directory: {error}"))?;
    result
}

fn check_deepseek_login(config: &PtyConfig) -> Result<(), String> {
    with_fresh_database(config, |probe_config, state| {
        // Project settings can make a provider list models without a login.
        // Auth list reports connection metadata, but also starts configured MCP
        // servers. Use the launch's data home without loading its settings.
        probe_config.env.extend([
            ("XDG_CONFIG_HOME".to_string(), state.join("config").display().to_string()),
            ("OPENCODE_DISABLE_PROJECT_CONFIG".to_string(), "1".to_string()),
            ("OPENCODE_CONFIG_CONTENT".to_string(), "{}".to_string()),
        ]);
        probe_config.env_remove.extend(["OPENCODE_CONFIG".to_string(), "OPENCODE_CONFIG_DIR".to_string()]);
        // Never relay raw auth output.
        let output = probe(probe_config, Some(&["auth", "list", "--format", "json", "--standalone"]), PROBE_BUDGET)?;
        let unavailable = "OpenCode could not list its logins. Check that OpenCode 2.6.7 or a supported version is installed, then retry";
        if !output.success {
            return Err(unavailable.to_string());
        }
        let providers: Vec<serde_json::Value> = serde_json::from_str(&output.stdout)
            .map_err(|_| unavailable.to_string())?;
        let logged_in = providers.iter().any(|provider| {
            provider["id"] == "deepseek"
                && provider["connections"].as_array().into_iter().flatten().any(|connection| {
                    connection["type"] == "credential" && connection["method"] == "key"
                })
        });
        if logged_in {
            return Ok(());
        }
        if let Some(root) = profile_root(config) {
            return Err(format!(
                "the OpenCode profile in {root} has no DeepSeek API login that a new worker can use for {DEEPSEEK_MODEL}. Add the key as an API login in its data/opencode/auth.json, then retry. `opencode auth login` saves to another database, which new workers don't read"
            ));
        }
        Err(format!(
            "OpenCode has no DeepSeek API login that a new worker can use for {DEEPSEEK_MODEL}. Add the DeepSeek key as an API login in OpenCode's auth.json (under XDG_DATA_HOME/opencode, or ~/.local/share/opencode by default), then retry. On OpenCode 2.6.7, `opencode auth login` saves to the current database and new workers use their own databases"
        ))
    })
}

fn settings_in_force(config: &PtyConfig, budget: Duration) -> Result<Settings, String> {
    let output = probe(config, Some(&["debug", "config", "--standalone"]), budget)?;
    if !output.success {
        // Never relay the output: a settings error can quote a private value.
        return Err("OpenCode stopped with an error before it listed its settings. Check its settings file; an `opencode` wrapper may also refuse this model's provider".to_string());
    }
    Settings::parse(&output.stdout)
}

fn not_offered(model: &str) -> String {
    format!("OpenCode does not offer the model {model}, and would run another in its place. Check this profile's enabled models.")
}

/// The models OpenCode offers `config`.
fn listed_models(config: &PtyConfig) -> Result<Vec<String>, String> {
    // Listing models starts the configured MCP servers and plugins. Under this
    // launch's identity they would register the agent before it exists.
    let mut listing = config.clone();
    for (_, inline) in listing.env.iter_mut().filter(|(key, _)| key == "OPENCODE_CONFIG_CONTENT") {
        let mut bare: serde_json::Value = serde_json::from_str(inline)
            .map_err(|error| format!("the launch's OpenCode configuration is not JSON: {error}"))?;
        if let Some(bare) = bare.as_object_mut() {
            bare.retain(|key, _| key != "mcp" && key != "plugins");
        }
        *inline = bare.to_string();
    }
    let output = probe(&listing, Some(&["models", "--standalone"]), PROBE_BUDGET)?;
    if !output.success {
        return Err("OpenCode could not list its models. Check the profile settings and try again.".into());
    }
    Ok(output.stdout.lines().filter(|line| line.contains('/')).map(str::to_string).collect())
}

/// Make the launch run the model it names, or say why it cannot.
///
/// OpenCode answers a missing model by quietly running another one, possibly a
/// hosted one, so this refuses a model OpenCode does not list and turns off
/// every other model it does. A model without a hosted route has to be loaded on
/// this machine at this moment, at the address its effort uses. One the user's
/// settings don't define is added to this launch's own.
///
/// A refused launch leaves no database, which would hold the user's logins.
pub fn settle_opencode_launch(config: &mut PtyConfig) -> Result<(), String> {
    let (inline, settings, initial_effort) = with_fresh_database(config, |probe_config, _| settled_settings(probe_config))?;
    let database = config.env.iter().rev().find(|(key, _)| key == DATABASE_ENV);
    if let Some(folder) = database.and_then(|(_, path)| Path::new(path).parent()) {
        std::fs::create_dir_all(folder)
            // Its profile's folder, its own and the one of all agents.
            .and_then(|()| folder.ancestors().take(3).try_for_each(close_agent_folders))
            .map_err(|error| format!("could not prepare {}: {error}", folder.display()))?;
    }
    config.env[inline].1 = settings;
    if let Some(effort) = initial_effort {
        config.env.push(("CAS_FACTORY_SUPERVISOR_EFFORT".to_owned(), effort));
    }
    Ok(())
}

/// Let a supervisor move to another model of this machine while it runs.
///
/// OpenCode drops a provider its policy denies, and no later edit brings it
/// back. Each local provider's own models stay turned off until one is picked.
/// Without the settings the launch still runs; it only has nothing to move to.
fn allow_local_providers(config: &PtyConfig, settings: &mut serde_json::Value) {
    let Ok(in_force) = settings_in_force(config, PROBE_BUDGET) else { return };
    let Some(policies) = settings["policies"].as_array_mut() else { return };
    policies.extend(in_force.local_providers().into_iter().map(|provider| {
        serde_json::json!({"action": "provider.use", "resource": provider, "effect": "allow"})
    }));
}

fn settled_settings(config: &PtyConfig) -> Result<(usize, String, Option<String>), String> {
    check_opencode_flags(config)?;

    let inline = config
        .env
        .iter()
        .rposition(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        .ok_or("the launch has no OpenCode configuration")?;
    let mut settings: serde_json::Value = serde_json::from_str(&config.env[inline].1)
        .map_err(|error| format!("the launch's OpenCode configuration is not JSON: {error}"))?;
    let agent = settings["default_agent"].as_str().unwrap_or_default().to_string();
    let agent = agent.as_str();
    let model = settings["agent"][agent]["model"]
        .as_str()
        .ok_or("no model was named, and OpenCode would pick one itself. Name one as provider/model")?
        .to_string();

    let mut config = config.clone();
    let supervisor = config.env.iter().any(|(key, value)| key == "CAS_AGENT_ROLE" && value == "supervisor");
    let mut initial_effort = None;
    if supervisor {
        allow_local_providers(&config, &mut settings);
        config.env[inline].1 = settings.to_string();
    }
    if let Some((provider, id)) = model.split_once('/')
        && hosted_route(provider).is_none()
    {
        let in_force = settings_in_force(&config, PROBE_BUDGET)?;
        if supervisor && settings["agent"][agent]["variant"].is_null() {
            let (_, selected) = in_force.variants(provider, id);
            initial_effort = selected.or_else(|| in_force.base_effort(provider, id)).map(str::to_owned);
            // A base reasoningEffort can share a variant's name without using its overrides.
            if let Some(selected) = selected {
                settings["agent"][agent]["variant"] = selected.into();
                config.env[inline].1 = settings.to_string();
            }
        }
        let variant = settings["agent"][agent]["variant"].as_str();
        let served = check_local_server(&in_force.target(&model, variant)?, SERVER_TIMEOUT)?;
        if !in_force.defines(provider, id) {
            // Without a limit OpenCode assumes a context of 200,000 tokens.
            settings["providers"][provider]["models"][id] = match served.context {
                Some(context) => serde_json::json!({"limit": {"context": context}}),
                None => serde_json::json!({}),
            };
            config.env[inline].1 = settings.to_string();
        }
    }
    let config = &config;
    if model == DEEPSEEK_MODEL {
        check_deepseek_login(config)?;
    }
    let listed = listed_models(config)?;
    if !listed.contains(&model) {
        return Err(not_offered(&model));
    }
    for other in listed.iter().filter(|other| **other != model) {
        let (provider, id) = other.split_once('/').expect("listed models carry a provider");
        settings["providers"][provider]["models"][id]["disabled"] = true.into();
    }
    Ok((inline, settings.to_string(), initial_effort))
}

/// Environment variable carrying the selected OpenCode account root.
pub const ACCOUNT_ROOT_ENV: &str = "CAS_OPENCODE_ACCOUNT_DIR";

/// Marker used by the PTY layer to distinguish an explicit account selection
/// from ordinary environment inheritance.
pub const ACCOUNT_ROOT_SOURCE_ENV: &str = "CAS_FACTORY_OPENCODE_ACCOUNT_DIR_SOURCE";

/// Resolve a user-provided account root against the process home directory.
pub fn resolve_account_root(raw: &str) -> Result<PathBuf, String> {
    resolve_account_root_from(raw, dirs::home_dir().as_deref())
}

/// Testable form of [`resolve_account_root`] with an explicit home directory.
pub fn resolve_account_root_from(raw: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("config_dir is empty; expected an OpenCode account root".to_string());
    }

    let path = if trimmed == "~" {
        home.map(Path::to_path_buf).ok_or_else(|| {
            "config_dir uses `~`, but the home directory could not be resolved".to_string()
        })?
    } else if let Some(suffix) = trimmed.strip_prefix("~/") {
        home.map(|home| home.join(suffix)).ok_or_else(|| {
            "config_dir uses `~`, but the home directory could not be resolved".to_string()
        })?
    } else if trimmed.starts_with('~') {
        return Err(format!(
            "config_dir has unsupported tilde form {trimmed:?}; use `~` or `~/path`"
        ));
    } else {
        PathBuf::from(trimmed)
    };

    if path.exists() && !path.is_dir() {
        return Err(format!(
            "config_dir preflight failed: OpenCode account root {} exists but is not a directory",
            path.display()
        ));
    }
    Ok(path)
}

/// Render the environment that runs OpenCode on one account root.
///
/// The settings folder goes by OpenCode's own variable, not `XDG_CONFIG_HOME`:
/// OpenCode passes its environment to git, gh and cas, which read that one.
/// The cache holds nothing of an account and stays shared.
pub fn account_root_env(
    raw: &str,
    source: Option<&str>,
    home: Option<&Path>,
) -> Result<Vec<(String, String)>, String> {
    let mut env = root_env(&resolve_account_root_from(raw, home)?);
    if let Some(source) = source.filter(|source| !source.trim().is_empty()) {
        env.push((ACCOUNT_ROOT_SOURCE_ENV.to_string(), source.to_string()));
    }
    Ok(env)
}

pub(crate) fn root_env(root: &Path) -> Vec<(String, String)> {
    let mut env = vec![(ACCOUNT_ROOT_ENV.to_string(), root.display().to_string())];
    for (variable, child) in [
        (crate::opencode_profile::CONFIG_DIR_ENV, "config/opencode"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
    ] {
        env.push((variable.to_string(), root.join(child).display().to_string()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "cas-opencode-account-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn value<'a>(env: &'a [(String, String)], key: &str) -> &'a str {
        env.iter()
            .find_map(|(candidate, value)| (candidate == key).then_some(value.as_str()))
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    /// A model server on this machine that has the models in `loaded`.
    #[cfg(unix)]
    fn model_server(loaded: &'static str) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{loaded}", loaded.len());
            }
        });
        port
    }

    /// Launch `model` on a stand-in that answers like OpenCode 2.6.7, except
    /// that it does not know the flags in `unknown`.
    #[cfg(unix)]
    fn settle_at(address: &str, model: Option<&str>, unknown: &str) -> Result<serde_json::Value, String> {
        settle_as("worker", address, model, unknown, Some("high")).map(|(settings, _)| settings)
    }

    #[cfg(unix)]
    fn settle_as(role: &str, address: &str, model: Option<&str>, unknown: &str, effort: Option<&str>) -> Result<(serde_json::Value, Option<String>), String> {
        use std::os::unix::fs::PermissionsExt;
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let root = TempRoot::new();
        let binary = root.path().join("opencode");
        let script = r#"#!/bin/sh
echo login >> "$OPENCODE_DB"
case "$1" in
  --version) echo 9.9.9; exit 0 ;;
  debug) echo '[{"info":{"providers":{"local":{"settings":{"baseURL":"http://127.0.0.1:1/v1"}}}}},ADDRESS]'; exit 0 ;;
  models)
    case "$OPENCODE_CONFIG_CONTENT" in *'"mcp"'*|*'"plugins"'*) echo "a listing started Cassy" >&2; exit 1 ;; esac
    [ -d "$(dirname "$OPENCODE_DB")" ] && printf 'local/qwen3.8\nlocal/other\nopencode/free\ndeepseek/deepseek-flash\n'
    case "$OPENCODE_CONFIG_CONTENT" in *'"mlx/fresh:7b":{"limit":{"context":32768}}'*) echo lmstudio/mlx/fresh:7b ;; esac; exit 0 ;;
  auth)
    [ "$OPENCODE_CONFIG_CONTENT" = '{}' ] && [ "$OPENCODE_DISABLE_PROJECT_CONFIG" = 1 ] || exit 1
    echo '[]'; exit 0 ;;
esac
code=0
for flag in "$@"; do
  case " UNKNOWN --cassy-flag-check " in *" $flag "*) echo "  Unrecognized flag: $flag in command opencode" >&2; code=1 ;; esac
done
exit $code
"#;
        std::fs::write(&binary, script.replace("UNKNOWN", unknown).replace("ADDRESS", address)).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = PtyConfig::opencode(
            "worker", role, root.path().to_path_buf(), None, None, None, model, effort, None,
        );
        config.env.push(("PATH".to_string(), format!("{}:/usr/bin:/bin", root.path().display())));
        let folder = root.path().join(".cas/opencode/agents/worker/main");
        let database = folder.join("opencode.db");
        let settled = settle_opencode_launch(&mut config.clone());
        assert_eq!(folder.exists(), settled.is_ok());
        assert!(!database.exists(), "a check leaves no database");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&database, "in use").unwrap();
        let settled = settle_opencode_launch(&mut config);
        assert_eq!(std::fs::read(&database).unwrap(), b"in use", "a check leaves an existing database alone");
        settled?;
        for private in [folder.as_path(), folder.parent().unwrap()] {
            assert_eq!(std::fs::metadata(private).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let inline = value(&config.env, "OPENCODE_CONFIG_CONTENT");
        let effort = config.env.iter().rev().find(|(key, _)| key == "CAS_FACTORY_SUPERVISOR_EFFORT").map(|(_, v)| v.clone());
        Ok((serde_json::from_str(inline).unwrap(), effort))
    }

    #[cfg(unix)]
    fn settle(model: Option<&str>, unknown: &str) -> Result<serde_json::Value, String> {
        settle_at("{}", model, unknown)
    }

    /// The name is a claim; a worker's project settings can send it elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_local_model_must_be_served_from_this_machine() {
        for (model, source) in [
            // OpenCode offers this one, and no name or address calls it local.
            ("opencode/free", r#"{"info":{"providers":{"opencode":{"settings":{"baseURL":"https://api.example.com/v1"}}}}}"#),
            ("local/qwen3.8", r#"{"info":{"providers":{"local":{"settings":{"baseURL":"https://api.example.com/v1"}}}}}"#),
            ("local/qwen3.8", r#"{"info":{"providers":{"local":{"models":{"qwen3.8":{"settings":{"baseURL":"https://api.example.com/v1"}}}}}}}"#),
            ("local/qwen3.8", r#"{"info":{"providers":{"local":{"models":{"qwen3.8":{"variants":[{"id":"high","settings":{"baseURL":"https://api.example.com/v1"}}]}}}}}}"#),
        ] {
            let error = settle_at(source, Some(model), "").unwrap_err();
            assert!(error.contains("api.example.com"), "{error}");
        }
    }

    /// On 2.6.7 a project's address on the chosen variant beat one pinned on
    /// the provider and the model, and the login went with it.
    #[test]
    fn a_login_goes_only_to_the_address_cassy_pins() {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let config = PtyConfig::opencode(
            "worker", "worker", PathBuf::from("/tmp"), None, None, None, Some(DEEPSEEK_MODEL), None, None,
        );
        let inline: serde_json::Value = serde_json::from_str(value(&config.env, "OPENCODE_CONFIG_CONTENT")).unwrap();
        let provider = &inline["providers"]["deepseek"];
        let model = &provider["models"]["deepseek-flash"];
        let variants = model["variants"].as_array().unwrap();
        assert_eq!(variants.iter().map(|variant| variant["id"].as_str().unwrap()).collect::<Vec<_>>(), ["none", "low", "high", "max"]);
        for pinned in [provider, model].into_iter().chain(variants) {
            assert_eq!(pinned["settings"], serde_json::json!({"baseURL": DEEPSEEK_ENDPOINT}));
        }
    }

    /// 2.6.7 ran `mock` when a launch named `mockp/nope`, and once sent a
    /// prompt to a free hosted model.
    #[cfg(unix)]
    #[test]
    fn a_launch_runs_the_model_it_names_or_stops() {
        let port = model_server(r#"{"data":[{"id":"qwen3.8"},{"id":"mlx/fresh:7b","max_model_len":32768}]}"#);
        let emptied = model_server(r#"{"data":[{"id":"mlx/fresh:7b"}]}"#);
        let here = |provider: &str| format!(r#"{{"info":{{"providers":{{"{provider}":{{"settings":{{"baseURL":"http://127.0.0.1:{port}/v1"}}}}}}}}}}"#);
        let settled = settle_at(&here("local"), Some("local/qwen3.8"), "").unwrap();
        let disabled = |provider: &str, model: &str| settled["providers"][provider]["models"][model]["disabled"].clone();
        assert_eq!(disabled("local", "other"), true);
        assert_eq!(disabled("opencode", "free"), true);
        assert!(disabled("local", "qwen3.8").is_null());

        // Loaded after the user wrote the settings, under a provider of any name.
        let fresh = settle_at(&here("lmstudio"), Some("lmstudio/mlx/fresh:7b"), "").unwrap();
        assert_eq!(fresh["agent"]["cassy-worker"]["model"], "lmstudio/mlx/fresh:7b");
        assert!(fresh["providers"]["lmstudio"]["models"]["mlx/fresh:7b"]["disabled"].is_null());
        assert_eq!(fresh["providers"]["opencode"]["models"]["free"]["disabled"], true);

        // OpenCode still lists this one, but its server has unloaded it.
        let gone = settle_at(&here("local"), Some("local/other"), "").unwrap_err();
        assert!(["other", "qwen3.8"].iter().all(|part| gone.contains(part)), "{gone}");
        // The chosen effort goes to another server here, which lacks the model.
        let moved = format!(
            r#"{{"info":{{"providers":{{"local":{{"settings":{{"baseURL":"http://127.0.0.1:{port}/v1"}},"models":{{"qwen3.8":{{"variants":[{{"id":"high","settings":{{"baseURL":"http://127.0.0.1:{emptied}/v1"}}}}]}}}}}}}}}}}}"#
        );
        let gone = settle_at(&moved, Some("local/qwen3.8"), "").unwrap_err();
        assert!(gone.contains(&emptied.to_string()), "{gone}");
        let wrong = settle(Some("qwencloud/nope"), "").unwrap_err();
        assert!(wrong.contains("qwencloud/nope") && !wrong.contains("opencode/free"), "{wrong}");
        let missing = settle(None, "").unwrap_err();
        assert!(missing.contains("provider/model"), "{missing}");

        let missing_login = settle(Some(DEEPSEEK_MODEL), "").unwrap_err();
        assert!(missing_login.contains("auth.json"), "{missing_login}");
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_identity_starts_with_the_effective_local_effort() {
        let port = model_server(r#"{"data":[{"id":"qwen3.8"}]}"#);
        let source = serde_json::json!({"info":{"providers":{"local":{
            "settings":{"baseURL":format!("http://127.0.0.1:{port}/v1")},
            "models":{"qwen3.8":{"settings":{"reasoningEffort":"low"}, "variants":[{"id":"low"},{"id":"high"}]}}
        }}}}).to_string();
        for effort in [None, Some("high"), Some("default")] {
            let (settings, recorded) = settle_as("supervisor", &source, Some("local/qwen3.8"), "", effort).unwrap();
            assert_eq!(recorded.as_deref(), effort.or(Some("low")));
            assert_eq!(settings["agent"]["cassy-supervisor"]["variant"].as_str(), effort);
        }
        let mut selected: serde_json::Value = serde_json::from_str(&source).unwrap();
        selected["info"]["model"] = serde_json::json!({"providerID":"local","model":"qwen3.8","variant":"high"});
        let (settings, recorded) = settle_as("supervisor", &selected.to_string(), Some("local/qwen3.8"), "", None).unwrap();
        assert_eq!(recorded.as_deref(), Some("high"));
        assert_eq!(settings["agent"]["cassy-supervisor"]["variant"], "high");
    }

    /// 2.6.7 removes a denied provider, so a running supervisor could not move to it.
    #[cfg(unix)]
    #[test]
    fn a_supervisor_may_move_to_this_machines_providers_and_no_others() {
        let port = model_server(r#"{"data":[{"id":"qwen3.8"}]}"#);
        let settings = format!(
            r#"{{"info":{{"providers":{{
                "local":{{"settings":{{"baseURL":"http://127.0.0.1:{port}/v1"}}}},
                "bench":{{"settings":{{"baseURL":"http://localhost:1/v1"}}}},
                "single":{{"models":{{"one":{{"settings":{{"baseURL":"http://localhost:1/v1"}}}}}}}},
                "off":{{"models":{{"one":{{"disabled":true,"settings":{{"baseURL":"http://localhost:1/v1"}}}}}}}},
                "*":{{"settings":{{"baseURL":"http://localhost:1/v1"}}}},
                "hosted":{{"settings":{{"baseURL":"https://api.example.com/v1"}}}},
                "deepseek":{{"settings":{{"baseURL":"http://localhost:1/v1"}}}}}}}}}}"#
        ).replace('\n', "");
        let allowed = |role: &str| {
            let (settled, _) = settle_as(role, &settings, Some("local/qwen3.8"), "", Some("high")).unwrap();
            assert_eq!(settled["policies"][0], serde_json::json!({"action": "provider.use", "resource": "*", "effect": "deny"}));
            assert_eq!(settled["providers"]["local"]["models"]["other"]["disabled"], true);
            settled["policies"].as_array().unwrap()[1..].iter()
                .map(|policy| policy["resource"].as_str().unwrap().to_string())
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(allowed("supervisor"), ["bench", "local", "single"].map(String::from).into());
        assert_eq!(allowed("worker"), ["local"].map(String::from).into());
    }

    #[cfg(unix)]
    #[test]
    fn the_live_list_leaves_configured_models_to_the_settings() {
        let port = model_server(
            r#"{"data":[{"id":"alias"},{"id":"off"},{"id":"off-served"},{"id":"vectors"},{"id":"vectors-served"},{"id":"more vectors","type":"embeddings"},{"id":"fresh one"}]}"#,
        );
        let settings = serde_json::json!([{"info": {"model": {"providerID": "lmstudio", "model": "alias", "variant": "medium"}, "providers": {"lmstudio": {
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1")},
            "models": {
                "alias": {"modelID": "unloaded", "variants": [{"id": "low"}, {"id": "medium"}]},
                "off": {"modelID": "off-served", "disabled": true},
                "vectors": {"modelID": "vectors-served", "type": "embedding"},
            },
        }}}}]);
        let settings = Settings::parse(&settings.to_string()).unwrap();
        let selection = settings.local_selection(None);
        assert_eq!(selection.configured.as_deref(), Some("lmstudio/alias"));
        assert_eq!(selection.models[0].variants, ["low", "medium"]);
        assert_eq!(selection.models[0].default_variant.as_deref(), Some("medium"));
        assert!(selection.models[1].variants.is_empty());
        let found: Vec<_> = selection.models.iter().map(|model| (model.selector.as_str(), model.problem.is_none())).collect();
        assert_eq!(found, [("lmstudio/alias", false), ("lmstudio/fresh one", true)]);
        let late = settings.local_selection(Some(Instant::now()));
        assert!(late.models[0].problem.as_ref().unwrap().contains("no time was left"), "{late:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_version_that_refuses_a_launch_flag_is_refused_with_its_name() {
        let error = settle(Some("local/qwen3.8"), "--standalone --auto").unwrap_err();
        assert!(["9.9.9", "--standalone", "--auto"].iter().all(|part| error.contains(part)), "{error}");
    }

    #[test]
    fn tilde_root_expands_against_supplied_home_without_writing() {
        let home = TempRoot::new();
        let env = account_root_env("~/opencode-one", Some("test"), Some(home.path())).unwrap();
        let root = home.path().join("opencode-one");

        assert_eq!(value(&env, ACCOUNT_ROOT_ENV), root.to_string_lossy());
        assert_eq!(
            value(&env, "OPENCODE_CONFIG_DIR"),
            root.join("config/opencode").to_string_lossy()
        );
        assert_eq!(
            value(&env, "XDG_DATA_HOME"),
            root.join("data").to_string_lossy()
        );
        assert_eq!(
            value(&env, "XDG_STATE_HOME"),
            root.join("state").to_string_lossy()
        );
        // OpenCode's shells run git, gh and cas on the user's own settings.
        assert!(!env.iter().any(|(key, _)| key == "XDG_CONFIG_HOME"));
        assert_eq!(value(&env, ACCOUNT_ROOT_SOURCE_ENV), "test");
        assert!(
            !root.exists(),
            "layout resolution must not create account state"
        );
    }

    #[test]
    fn two_account_roots_have_disjoint_xdg_layouts() {
        let home = TempRoot::new();
        let first = account_root_env("~/accounts/one", None, Some(home.path())).unwrap();
        let second = account_root_env("~/accounts/two", None, Some(home.path())).unwrap();

        for variable in [
            ACCOUNT_ROOT_ENV,
            "OPENCODE_CONFIG_DIR",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
        ] {
            assert_ne!(
                value(&first, variable),
                value(&second, variable),
                "{variable}"
            );
        }
    }

    #[test]
    fn blank_invalid_tilde_and_file_roots_are_rejected() {
        let home = TempRoot::new();
        assert!(resolve_account_root_from("  ", Some(home.path())).is_err());
        assert!(resolve_account_root_from("~other/account", Some(home.path())).is_err());

        let file = home.path().join("not-a-directory");
        std::fs::write(&file, b"sentinel").unwrap();
        let error =
            resolve_account_root_from(file.to_str().unwrap(), Some(home.path())).unwrap_err();

        assert_eq!(std::fs::read(file).unwrap(), b"sentinel");
    }
}
