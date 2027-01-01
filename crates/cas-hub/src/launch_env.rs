//! Resolve the service process's CLI launch environment without reading credentials.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cas_mux::SupervisorCli;

/// Environment to apply to the PTY command for a hub-started supervisor.
#[derive(Debug, Clone)]
pub struct LaunchEnvironment {
    pub executable: PathBuf,
    pub set: Vec<(OsString, OsString)>,
    pub remove: Vec<OsString>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum LaunchError {
    #[error("{cli} CLI is not installed or executable")]
    MissingBinary { cli: &'static str },
    #[error("{cli} profile is missing: {path}")]
    ProfileMissing { cli: &'static str, path: PathBuf },
    #[error("{cli} is not logged in for profile {profile}")]
    NotLoggedIn { cli: &'static str, profile: String },
    #[error("{cli} launch environment could not be resolved: {detail}")]
    ProbeFailed { cli: &'static str, detail: String },
    #[error("{detail}")]
    IncompatibleBinary { minimum_version: &'static str, detail: String },
    #[error("{detail}")]
    UnprobeableBinary { detail: String },
}

/// `profile` is the same optional name accepted by `cas claude` / `cas codex`.
/// `None` recommends an eligible account unless a host profile is configured;
/// unavailable usage retains the machine-default fallback.
pub fn resolve(
    cli: SupervisorCli,
    profile: Option<&str>,
) -> Result<LaunchEnvironment, LaunchError> {
    resolve_for_project(cli, profile, None)
}

pub fn resolve_for_project(
    cli: SupervisorCli,
    profile: Option<&str>,
    cas_root: Option<&Path>,
) -> Result<LaunchEnvironment, LaunchError> {
    resolve_for_launch(cli, profile, cas_root, false)
}

/// Mirror the subcommands that take precedence over a folder in `cas opencode`.
/// The default uses XDG and can also be configured by the project alone.
pub(super) fn opencode_profiles() -> Result<Vec<cas_pty::OpenCodeProfile>, LaunchError> {
    let failed = || LaunchError::ProbeFailed { cli: "opencode", detail: "Check access to your OpenCode profiles.".into() };
    let home = dirs::home_dir().ok_or_else(failed)?;
    let mut profiles = cas_pty::opencode_profiles(&home).map_err(|_| failed())?;
    profiles.retain(|profile| profile.root.is_none() || (
        !matches!(profile.name.as_str(),
            "handoff-check" | "reexec" | "design-review-lift" | "hold" | "crown" | "ci-watch-dry-run"
            | "shadow-review" | "recover-branch" | "record-test-receipt" | "worker-check" | "acp-host"
            | "worker-run-begin" | "worker-run-end" | "scratch-checkout" | "verifier-test" | "doctor"
            | "preflight" | "gc" | "daemon" | "check-staleness" | "sync" | "sessions" | "agents"
            | "activity" | "worker-status" | "status" | "targets" | "message" | "parity" | "probe-comm"
            | "is-wedged" | "approve" | "deny" | "debug" | "kill")
        && profile.configured(&home)
    ));
    Ok(profiles)
}

pub(super) fn opencode_profile(name: Option<&str>) -> Result<cas_pty::OpenCodeProfile, LaunchError> {
    let profiles = opencode_profiles()?;
    let name = name.or_else(|| (profiles.len() == 1).then_some(cas_pty::MAIN_PROFILE));
    profiles.into_iter().find(|p| Some(p.name.as_str()) == name)
        .ok_or_else(|| LaunchError::ProbeFailed {
            cli: "opencode", detail: "Choose an available OpenCode profile and model.".into(),
        })
}

fn opencode_environment(profile: &cas_pty::OpenCodeProfile) -> Result<LaunchEnvironment, LaunchError> {
    let mut environment = resolve_gateway_verifier(SupervisorCli::OpenCode)?;
    environment.remove.extend(cas_pty::OpenCodeProfile::main_env_remove().into_iter().map(OsString::from));
    if let Some(root) = &profile.root {
        let key = cas_pty::opencode::ACCOUNT_ROOT_ENV;
        environment.remove.retain(|variable| variable != key);
        environment.set.push((key.into(), root.as_os_str().to_owned()));
    }
    Ok(environment)
}

/// `gateway`: Commander routes this supervisor's model traffic through the
/// project's ready home gateway. Local OAuth logins and local profile folders
/// are never required; the daemon is pinned via [`cas_mux::gateway::ROUTE_ENV`].
pub fn resolve_for_launch(
    cli: SupervisorCli,
    profile: Option<&str>,
    cas_root: Option<&Path>,
    gateway: bool,
) -> Result<LaunchEnvironment, LaunchError> {
    if cli == SupervisorCli::OpenCode {
        return opencode_environment(&opencode_profile(profile)?);
    }
    if gateway {
        let mut environment = resolve_gateway_verifier(cli)?;
        if let Some(explicit) = profile.map(str::trim).filter(|name| !name.is_empty() && *name != "gateway")
            && valid_profile_name(explicit)
            && let Some(home) = dirs::home_dir()
            && let Some(provider) = provider(cli)
            && let Ok(account) = crate::account_registry::resolve_existing(provider, &home, explicit)
            && account.folder.is_dir()
        {
            match cli {
                SupervisorCli::Claude if !(account.name == "main" && account.folder == home.join(".claude")) => {
                    environment.remove.retain(|key| key != "CLAUDE_CONFIG_DIR" && key != "CLAUDE_SECURESTORAGE_CONFIG_DIR");
                    environment.set.push(("CLAUDE_CONFIG_DIR".into(), account.folder.as_os_str().to_owned()));
                    environment.set.push(("CLAUDE_SECURESTORAGE_CONFIG_DIR".into(), account.folder.as_os_str().to_owned()));
                }
                SupervisorCli::Codex if !(account.name == "main" && account.folder == home.join(".codex")) => {
                    environment.remove.retain(|key| key != "CODEX_HOME");
                    environment.set.push(("CODEX_HOME".into(), account.folder.as_os_str().to_owned()));
                }
                _ => {}
            }
        }
        environment.set.push((cas_mux::gateway::ROUTE_ENV.into(), "gateway".into()));
        return Ok(environment);
    }
    let name = match cli {
        SupervisorCli::Claude => "claude",
        SupervisorCli::Codex => "codex",
        SupervisorCli::Grok => "grok",
        SupervisorCli::OpenCode => "opencode",
        SupervisorCli::Agy => "agy",
    };
    let home = dirs::home_dir().ok_or_else(|| LaunchError::ProbeFailed {
        cli: name,
        detail: "home directory is unavailable".into(),
    })?;
    let candidates = launch_path(&home);
    let executable = launch_executable(name, &home, &candidates)?;
    // The factory daemon launches workers and capability probes by bare CLI
    // name. Keep the checked supervisor binary first, then every other
    // installed provider, before the service PATH. All consumers inherit this
    // exact PATH through the PTY command environment.
    let path = provider_path(&executable, &candidates);
    let mut set = vec![
        (
            OsString::from("PATH"),
            std::env::join_paths(&path).map_err(|error| LaunchError::ProbeFailed {
                cli: name,
                detail: format!("invalid launch PATH: {error}"),
            })?,
        ),
        (OsString::from("TERM"), OsString::from("xterm-256color")),
        (
            OsString::from("LANG"),
            std::env::var_os("LANG")
                .filter(|value| {
                    let locale = value.to_string_lossy();
                    locale != "C" && locale != "POSIX" && !locale.is_empty()
                })
                .unwrap_or_else(|| {
                    OsString::from(if cfg!(target_os = "macos") {
                        "en_US.UTF-8"
                    } else {
                        "C.UTF-8"
                    })
                }),
        ),
    ];
    // A machine hub can have been started from another project's factory.
    // The new daemon must resolve its store from --cwd. Also carry this removal
    // to systemd's UnsetEnvironment, since its manager has a separate environment.
    let mut remove = vec![OsString::from("CAS_ROOT")];
    let configured = configured_profile(cli)?;
    let recommended = if profile.is_none() && configured.is_none() {
        recommended_profile(cli, &home, cas_root)
    } else { None };
    let mut profile_name = choose_profile_name(profile, configured.as_deref(), recommended.as_deref()).to_string();
    if !valid_profile_name(&profile_name) {
        return Err(LaunchError::ProbeFailed {
            cli: name,
            detail: "invalid profile name".into(),
        });
    }
    let ambient_dir = if profile.is_none() && configured.is_none() && recommended.is_none() {
        match cli {
            SupervisorCli::Claude => std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from),
            SupervisorCli::Codex => std::env::var_os("CODEX_HOME").map(PathBuf::from),
            _ => None,
        }
    } else {
        None
    };
    let profile_dir = if let Some(dir) = ambient_dir { Some(dir) } else {
        let provider = match cli {
            SupervisorCli::Claude => Some(crate::accounts::Provider::Claude),
            SupervisorCli::Codex => Some(crate::accounts::Provider::Codex),
            _ => None,
        };
        if let Some(provider) = provider {
            // Readiness needs the missing-profile error to offer the first-login
            // remedy. Only the implicit default gets this treatment; explicit
            // unknown selectors still use the registry's refusal policy.
            let main = home.join(format!(".{}", provider.name()));
            if profile.is_none() && configured.is_none() && recommended.is_none() && !main.is_dir() {
                return Err(LaunchError::ProfileMissing { cli: name, path: main });
            }
            let account = crate::account_registry::resolve_existing(provider, &home, &profile_name)
                .map_err(|error| LaunchError::ProbeFailed { cli: name, detail: error.to_string() })?;
            profile_name = account.name;
            Some(account.folder)
        } else { None }
    };
    if let Some(dir) = &profile_dir {
        if !dir.is_dir() {
            return Err(LaunchError::ProfileMissing {
                cli: name,
                path: dir.clone(),
            });
        }
        match cli {
            SupervisorCli::Claude => {
                remove.extend(
                    [
                        "ANTHROPIC_API_KEY",
                        "ANTHROPIC_AUTH_TOKEN",
                        "CLAUDE_CODE_OAUTH_TOKEN",
                        "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
                        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
                    ]
                    .map(OsString::from),
                );
                if profile_name == "main"
                    && profile_dir
                        .as_ref()
                        .is_some_and(|p| p == &home.join(".claude"))
                {
                    remove.extend(
                        ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"]
                            .map(OsString::from),
                    );
                } else {
                    set.push(("CLAUDE_CONFIG_DIR".into(), dir.as_os_str().to_owned()));
                    set.push((
                        "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
                        dir.as_os_str().to_owned(),
                    ));
                }
            }
            SupervisorCli::Codex => {
                remove.extend(
                    ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"].map(OsString::from),
                );
                if profile_name == "main"
                    && profile_dir
                        .as_ref()
                        .is_some_and(|p| p == &home.join(".codex"))
                {
                    remove.push("CODEX_HOME".into());
                } else {
                    set.push(("CODEX_HOME".into(), dir.as_os_str().to_owned()));
                }
            }
            _ => {}
        }
    }
    if matches!(cli, SupervisorCli::Claude | SupervisorCli::Codex) {
        if !probe_login(cli, &executable, &set, &remove)? {
            return Err(LaunchError::NotLoggedIn {
                cli: name,
                profile: profile_dir
                    .as_ref()
                    .map_or_else(|| profile_name.clone(), |p| p.display().to_string()),
            });
        }
    }
    Ok(LaunchEnvironment {
        executable,
        set,
        remove,
    })
}

/// Resolve only the verified executable and launch PATH for a gateway-routed
/// headless verifier, without requiring any local provider profile or OAuth login.
pub fn resolve_gateway_verifier(cli: SupervisorCli) -> Result<LaunchEnvironment, LaunchError> {
    let name = cli_name(cli);
    let home = dirs::home_dir().ok_or_else(|| LaunchError::ProbeFailed {
        cli: name,
        detail: "home directory is unavailable".into(),
    })?;
    let candidates = launch_path(&home);
    let executable = launch_executable(name, &home, &candidates)?;
    let path = provider_path(&executable, &candidates);
    let set = vec![
        (
            OsString::from("PATH"),
            std::env::join_paths(&path).map_err(|error| LaunchError::ProbeFailed {
                cli: name,
                detail: format!("invalid launch PATH: {error}"),
            })?,
        ),
        (OsString::from("TERM"), OsString::from("xterm-256color")),
        (
            OsString::from("LANG"),
            std::env::var_os("LANG")
                .filter(|value| {
                    let locale = value.to_string_lossy();
                    locale != "C" && locale != "POSIX" && !locale.is_empty()
                })
                .unwrap_or_else(|| {
                    OsString::from(if cfg!(target_os = "macos") {
                        "en_US.UTF-8"
                    } else {
                        "C.UTF-8"
                    })
                }),
        ),
    ];
    let mut remove = vec![OsString::from("CAS_ROOT")];
    match cli {
        SupervisorCli::Claude => remove.extend(
            [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
                "CLAUDE_CONFIG_DIR",
                "CLAUDE_SECURESTORAGE_CONFIG_DIR",
            ]
            .map(OsString::from),
        ),
        SupervisorCli::Codex => remove.extend(
            ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "CODEX_HOME"]
                .map(OsString::from),
        ),
        SupervisorCli::Grok => remove.extend(
            ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"].map(OsString::from),
        ),
        _ => {}
    }
    Ok(LaunchEnvironment {
        executable,
        set,
        remove,
    })
}

/// cas-05cee: before Commander starts a Claude or Codex supervisor, link the
/// launched account's empty shared slots. Returns the notices for the launch
/// response; real items and retired folders are reported, never changed.
pub fn ensure_account_links(cli: SupervisorCli, environment: &LaunchEnvironment) -> Vec<String> {
    dirs::home_dir().map_or_else(Vec::new, |home| ensure_account_links_in(cli, environment, &home))
}

fn ensure_account_links_in(cli: SupervisorCli, environment: &LaunchEnvironment, home: &Path) -> Vec<String> {
    let (provider, key) = match cli {
        SupervisorCli::Claude => (crate::accounts::Provider::Claude, "CLAUDE_CONFIG_DIR"),
        SupervisorCli::Codex => (crate::accounts::Provider::Codex, "CODEX_HOME"),
        _ => return Vec::new(),
    };
    // `main` removes the selector and runs on the default folder.
    let Some(folder) = environment
        .set
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| PathBuf::from(value))
        .or_else(|| {
            environment
                .remove
                .iter()
                .any(|name| name == key)
                .then(|| home.join(format!(".{}", provider.name())))
        })
    else {
        return Vec::new();
    };
    match crate::account_links::ensure(provider, home, &folder) {
        Ok(ensured) => crate::account_links::notices(provider, home, &folder, &ensured),
        Err(error) => vec![format!(
            "Warning: could not link shared items in {}: {error:#}",
            crate::account_links::short(home, &folder)
        )],
    }
}

fn probe_login(
    cli: SupervisorCli,
    executable: &Path,
    set: &[(OsString, OsString)],
    remove: &[OsString],
) -> Result<bool, LaunchError> {
    let mut command = Command::new(executable);
    for key in remove {
        command.env_remove(key);
    }
    for (key, value) in set {
        command.env(key, value);
    }
    match cli {
        SupervisorCli::Claude => {
            command.args(["auth", "status", "--json"]);
        }
        SupervisorCli::Codex => {
            command.args(["login", "status"]);
        }
        _ => return Ok(true),
    }
    let output = bounded_output(command, Duration::from_secs(5)).map_err(|detail| {
        LaunchError::ProbeFailed {
            cli: cli_name(cli),
            detail,
        }
    })?;
    Ok(match cli {
        SupervisorCli::Claude => serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .ok()
            .and_then(|json| json.get("loggedIn").and_then(serde_json::Value::as_bool))
            .unwrap_or(false),
        SupervisorCli::Codex => {
            output.status.success()
                && !String::from_utf8_lossy(&output.stdout)
                    .to_ascii_lowercase()
                    .contains("not logged in")
                && !String::from_utf8_lossy(&output.stderr)
                    .to_ascii_lowercase()
                    .contains("not logged in")
        }
        _ => true,
    })
}

fn configured_profile(cli: SupervisorCli) -> Result<Option<String>, LaunchError> {
    let config = crate::config::Config::load(&crate::store::known_repos::host_cas_dir()).map_err(
        |error| LaunchError::ProbeFailed {
            cli: cli_name(cli),
            detail: format!("host config: {error}"),
        },
    )?;
    let profiles = config.hub.and_then(|hub| hub.launch_profiles);
    Ok(match cli {
        SupervisorCli::Claude => profiles.and_then(|profiles| profiles.claude),
        SupervisorCli::Codex => profiles.and_then(|profiles| profiles.codex),
        _ => None,
    })
}

pub fn choose_profile_name<'a>(
    explicit: Option<&'a str>,
    configured: Option<&'a str>,
    ambient: Option<&'a str>,
) -> &'a str {
    explicit.or(configured).or(ambient).unwrap_or("main")
}

fn provider(cli: SupervisorCli) -> Option<crate::accounts::Provider> {
    match cli {
        SupervisorCli::Claude => Some(crate::accounts::Provider::Claude),
        SupervisorCli::Codex => Some(crate::accounts::Provider::Codex),
        _ => None,
    }
}

fn recommended_profile(cli: SupervisorCli, home: &Path, cas_root: Option<&Path>) -> Option<String> {
    let provider = provider(cli)?;
    let accounts = crate::account_registry::collect_for(provider, home, false).ok()?;
    let policy = crate::account_selection::load_policy(cas_root);
    let selection =
        crate::account_selection::recommend(&accounts, provider, chrono::Utc::now(), &policy);
    if selection.recommended.is_none() {
        for (account, reason) in &selection.excluded {
            tracing::info!(account = %account.display_name, %reason, "No eligible account; retaining default profile");
        }
    }
    selection.recommended.map(|r| r.account.name.clone())
}

pub fn default_profile_name(cli: SupervisorCli) -> Result<String, LaunchError> {
    default_profile_name_for_project(cli, None)
}

pub fn default_profile_name_for_project(
    cli: SupervisorCli,
    cas_root: Option<&Path>,
) -> Result<String, LaunchError> {
    if let Some(configured) = configured_profile(cli)? {
        return Ok(configured);
    }
    let home = dirs::home_dir().ok_or_else(|| LaunchError::ProbeFailed {
        cli: cli_name(cli),
        detail: "home directory is unavailable".into(),
    })?;
    if let Some(recommended) = recommended_profile(cli, &home, cas_root) {
        return Ok(recommended);
    }
    let key = match cli {
        SupervisorCli::Claude => "CLAUDE_CONFIG_DIR",
        SupervisorCli::Codex => "CODEX_HOME",
        _ => return Ok("default".into()),
    };
    Ok(std::env::var_os(key)
        .and_then(|dir| profile_name_from_dir(cli, &home, Path::new(&dir)))
        .unwrap_or_else(|| "main".into()))
}

fn cli_name(cli: SupervisorCli) -> &'static str {
    match cli {
        SupervisorCli::Claude => "claude",
        SupervisorCli::Codex => "codex",
        SupervisorCli::Grok => "grok",
        SupervisorCli::OpenCode => "opencode",
        SupervisorCli::Agy => "agy",
    }
}

/// Map a `cas claude` / `cas codex` selector directory to its account name.
pub fn profile_name_from_dir(cli: SupervisorCli, home: &Path, dir: &Path) -> Option<String> {
    let (main, prefix) = match cli {
        SupervisorCli::Claude => (".claude", ".claude-"),
        SupervisorCli::Codex => (".codex", ".codex-"),
        _ => return None,
    };
    let path = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        home.join(dir)
    };
    if path.parent()? != home {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if name == main {
        return Some("main".into());
    }
    let suffix = name.strip_prefix(prefix)?;
    valid_profile_name(suffix).then(|| suffix.to_string())
}

pub fn captured_profile(
    existing: Option<&str>,
    cli: SupervisorCli,
    home: &Path,
    dir: &Path,
) -> Option<String> {
    existing
        .map(str::to_owned)
        .or_else(|| profile_name_from_dir(cli, home, dir))
}

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

/// Operator-facing readiness for each supported Commander launch CLI.
pub fn readiness() -> Vec<(&'static str, Result<PathBuf, LaunchError>)> {
    [
        ("claude", SupervisorCli::Claude),
        ("codex", SupervisorCli::Codex),
        ("grok", SupervisorCli::Grok),
    ]
    .into_iter()
    .map(|(name, cli)| (name, resolve(cli, None).map(|env| env.executable)))
    .collect()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LaunchProfile {
    pub name: String,
    pub logged_in: bool,
    pub is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    pub windows: Vec<crate::account_registry::UsageWindow>,
    pub usage_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `hub`, `not_on_hub` or `hub_unreachable`; absent when no hub is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_source: Option<&'static str>,
    /// When an unreachable hub last answered this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_last_read_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusion: Option<String>,
}

/// Profiles for Commander account picker; login is checked through
/// the official CLI rather than by opening any credential file.
pub fn profiles(cli: SupervisorCli) -> Result<Vec<LaunchProfile>, LaunchError> {
    profiles_for_project(cli, None)
}

pub fn profiles_for_project(
    cli: SupervisorCli,
    cas_root: Option<&Path>,
) -> Result<Vec<LaunchProfile>, LaunchError> {
    profiles_with_hooks(cli, cas_root, &Default::default())
}

pub(super) fn profiles_with_hooks(
    cli: SupervisorCli,
    cas_root: Option<&Path>,
    hooks: &super::HubRuntimeHooks,
) -> Result<Vec<LaunchProfile>, LaunchError> {
    let Some(provider) = provider(cli) else {
        return Ok(Vec::new());
    };
    let home = dirs::home_dir().ok_or_else(|| LaunchError::ProbeFailed {
        cli: cli_name(cli),
        detail: "home directory is unavailable".into(),
    })?;
    let default = configured_profile(cli)?
        .or_else(|| {
            let key = if cli == SupervisorCli::Claude {
                "CLAUDE_CONFIG_DIR"
            } else {
                "CODEX_HOME"
            };
            std::env::var_os(key).and_then(|dir| profile_name_from_dir(cli, &home, Path::new(&dir)))
        })
        .unwrap_or_else(|| "main".into());
    let scanned = crate::account_registry::discover_with(provider, &home, true, |_, _| {
        crate::account_registry::LoginState::Unknown
    })
    .map_err(|error| LaunchError::ProbeFailed {
        cli: cli_name(cli),
        detail: error.to_string(),
    })?;
    // The login-shell PATH and executable are shared by all status checks.
    let candidates = launch_path(&home);
    let executable = launch_executable(cli_name(cli), &home, &candidates)?;
    let path = std::env::join_paths(provider_path(&executable, &candidates)).map_err(|error| {
        LaunchError::ProbeFailed {
            cli: cli_name(cli),
            detail: format!("invalid launch PATH: {error}"),
        }
    })?;
    let remove: Vec<OsString> = match cli {
        SupervisorCli::Claude => vec![
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        ],
        SupervisorCli::Codex => vec![
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "CODEX_ACCESS_TOKEN",
            "CODEX_HOME",
        ],
        _ => unreachable!(),
    }
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut rows: Vec<LaunchProfile> = std::thread::scope(|scope| {
        let handles: Vec<_> = scanned
            .into_iter()
            .map(|p| {
                let executable = &executable;
                let path = &path;
                let remove = &remove;
                let default = &default;
                scope.spawn(move || {
                    let mut set = vec![(OsString::from("PATH"), path.clone())];
                    if p.name != "main" {
                        let key = match cli {
                            SupervisorCli::Claude => "CLAUDE_CONFIG_DIR",
                            _ => "CODEX_HOME",
                        };
                        set.push((OsString::from(key), p.folder.as_os_str().to_owned()));
                        if cli == SupervisorCli::Claude {
                            set.push((
                                OsString::from("CLAUDE_SECURESTORAGE_CONFIG_DIR"),
                                p.folder.as_os_str().to_owned(),
                            ));
                        }
                    }
                    LaunchProfile {
                        is_default: p.name == default.as_str(),
                        logged_in: probe_login(cli, executable, &set, remove).unwrap_or(false),
                        name: p.name,
                        recommendation: None,
                        usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
                        exclusion: None,
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("profile status thread panicked"))
            .collect()
    });
    if let Ok(mut accounts) = crate::account_registry::collect_for(provider, &home, true) {
        // The service's login-shell binary/path above is authoritative for
        // Codex too; a missing bare CLI on a service PATH is not logout.
        for account in &mut accounts {
            if let Some(row) = rows.iter().find(|row| row.name == account.name) {
                if row.logged_in && !account.flags.stale_login {
                    account.login_state = crate::account_registry::LoginState::LoggedIn;
                }
            }
        }
        mark_recommendation(
            hooks,
            &mut rows,
            &accounts,
            provider,
            chrono::Utc::now(),
            &crate::account_selection::load_policy(cas_root),
        );
    }
    Ok(rows)
}

pub fn mark_recommendation(
    hooks: &super::HubRuntimeHooks,
    rows: &mut [LaunchProfile],
    accounts: &[crate::account_registry::Account],
    provider: crate::accounts::Provider,
    now: chrono::DateTime<chrono::Utc>,
    policy: &crate::config::AccountsConfig,
) {
    let selection = crate::account_selection::recommend(accounts, provider, now, policy);
    for row in rows {
        row.usage = accounts.iter().find(|account| account.name == row.name)
            .and_then(|account| (hooks.summarize_account)(account, now));
        if let Some(account) = accounts.iter().find(|account| account.name == row.name) {
            row.windows = account.windows.clone();
            row.usage_observed_at = account.usage_observed_at;
            row.usage_source = account.usage_source.wire();
            row.usage_last_read_at = account.usage_source.last_read();
        }
        row.recommendation = selection
            .recommended
            .as_ref()
            .filter(|r| r.account.name == row.name && row.logged_in)
            .map(|r| r.reason.clone());
        row.exclusion = selection
            .excluded
            .iter()
            .find(|(a, _)| a.name == row.name)
            .map(|(_, reason)| reason.clone());
    }
}

const LOGIN_PATH_TTL: Duration = Duration::from_secs(300);
const LOGIN_PATH_RETRY: Duration = Duration::from_secs(30);
const LOGIN_PATH_TIMEOUT: Duration = Duration::from_secs(20);

static LOGIN_PATH: LazyLock<LoginPathCache> = LazyLock::new(LoginPathCache::default);

#[derive(Default)]
struct LoginPathState {
    shell: OsString,
    paths: Option<Vec<PathBuf>>,
    attempted: Option<Instant>,
    in_flight: bool,
    settled: bool,
}

#[derive(Default)]
struct LoginPathShared {
    state: Mutex<LoginPathState>,
    settled: Condvar,
}

#[derive(Clone, Default)]
struct LoginPathCache(Arc<LoginPathShared>);

impl LoginPathCache {
    fn start(
        &self,
        shell: &OsStr,
        probe: fn(&OsStr) -> Option<Vec<PathBuf>>,
    ) -> MutexGuard<'_, LoginPathState> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.shell != shell {
            *state = LoginPathState { shell: shell.to_owned(), ..Default::default() };
        }
        let wait = if state.paths.is_some() { LOGIN_PATH_TTL } else { LOGIN_PATH_RETRY };
        if !state.in_flight && state.attempted.is_none_or(|at| at.elapsed() >= wait) {
            state.in_flight = true;
            let cache = self.clone();
            let shell = shell.to_owned();
            let spawned = std::thread::Builder::new().name("hub-login-path".into()).spawn(move || {
                let probed = probe(&shell);
                let mut state = cache.0.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state.shell == shell {
                    state.in_flight = false;
                    state.settled = true;
                    state.attempted = Some(Instant::now());
                    if probed.is_some() {
                        state.paths = probed;
                    }
                    cache.0.settled.notify_all();
                }
            });
            if spawned.is_err() {
                state.in_flight = false;
            }
        }
        state
    }

    fn get(&self, shell: &OsStr, probe: fn(&OsStr) -> Option<Vec<PathBuf>>) -> Vec<PathBuf> {
        let state = self.start(shell, probe);
        let state = self
            .0
            .settled
            .wait_timeout_while(state, LOGIN_PATH_TIMEOUT + Duration::from_secs(5), |state| {
                state.in_flight && !state.settled
            })
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        state.paths.clone().unwrap_or_default()
    }
}

fn login_shell() -> OsString {
    std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into())
}

fn probe_login_shell_path(shell: &OsStr) -> Option<Vec<PathBuf>> {
    let mut command = Command::new(shell);
    command.args([
        "-lc",
        "printf '__CAS_PATH_BEGIN__%s__CAS_PATH_END__' \"$PATH\"",
    ]);
    let output = bounded_output(command, LOGIN_PATH_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    let probed = parse_shell_path(&output.stdout)?;
    Some(std::env::split_paths(&OsString::from(probed)).collect())
}

/// Start the first login-shell probe without waiting for it, so the first
/// launch finds it done.
pub fn warm_login_path() {
    if std::env::var_os("CAS_TEST_HUB_PATH").is_none() {
        drop(LOGIN_PATH.start(&login_shell(), probe_login_shell_path));
    }
}

fn launch_path(home: &Path) -> Vec<PathBuf> {
    // CLI integration fixtures inject their own HOME/PATH. Never let a login
    // shell or a fixed host directory turn a missing/broken fixture into a
    // successful probe of the operator's installed provider.
    if let Some(path) = std::env::var_os("CAS_TEST_HUB_PATH") {
        return std::env::split_paths(&path).filter(|path| path.is_absolute()).collect();
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    // A user service does not inherit the terminal's PATH. Probe a login shell
    // only for its PATH; neither its output nor any credential value is retained.
    paths.extend(LOGIN_PATH.get(&login_shell(), probe_login_shell_path));
    if let Some(ambient) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&ambient));
    }
    for suffix in [
        ".local/bin",
        ".npm-global/bin",
        ".volta/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        ".bun/bin",
    ] {
        paths.push(home.join(suffix));
    }
    for prefix in [
        home.join(".nvm/versions/node"),
        home.join(".local/share/fnm/node-versions"),
    ] {
        if let Ok(entries) = std::fs::read_dir(prefix) {
            for entry in entries.flatten() {
                paths.push(entry.path().join("bin"));
                paths.push(entry.path().join("installation/bin"));
            }
        }
    }
    paths.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    paths.retain(|p| p.is_absolute());
    paths.dedup();
    paths
}

fn parse_shell_path(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let start = text.rfind("__CAS_PATH_BEGIN__")? + "__CAS_PATH_BEGIN__".len();
    let tail = &text[start..];
    let end = tail.find("__CAS_PATH_END__")?;
    Some(tail[..end].to_string())
}

fn provider_path(executable: &Path, candidates: &[PathBuf]) -> Vec<PathBuf> {
    let mut path = Vec::new();
    if let Some(parent) = executable.parent() {
        path.push(parent.to_path_buf());
    }
    for provider in ["claude", "codex", "grok", "opencode", "agy"] {
        if let Some(binary) = find_executable(provider, candidates) {
            if let Some(parent) = binary.parent() {
                if !path.iter().any(|existing| existing == parent) {
                    path.push(parent.to_path_buf());
                }
            }
        }
    }
    if let Some(ambient) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&ambient) {
            if directory.is_absolute() && !path.contains(&directory) {
                path.push(directory);
            }
        }
    }
    for directory in candidates {
        if !path.contains(directory) {
            path.push(directory.clone());
        }
    }
    path
}

fn launch_executable(name: &'static str, home: &Path, paths: &[PathBuf]) -> Result<PathBuf, LaunchError> {
    if name == "claude" {
        return cas_pty::resolve_claude_binary(home, paths).map_err(|error| match error {
            cas_pty::ClaudeBinaryError::Missing => LaunchError::MissingBinary { cli: name },
            cas_pty::ClaudeBinaryError::Incompatible { detail } => LaunchError::IncompatibleBinary {
                minimum_version: cas_pty::MIN_CLAUDE_VERSION,
                detail,
            },
            cas_pty::ClaudeBinaryError::Unprobeable { detail } => LaunchError::UnprobeableBinary { detail },
        });
    }
    find_executable(name, paths).ok_or(LaunchError::MissingBinary { cli: name })
}

fn find_executable(name: &str, paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().map(|dir| dir.join(name)).find(|path| {
        path.is_file() && {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                path.metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
    })
}

fn bounded_output(mut command: Command, timeout: Duration) -> Result<std::process::Output, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|error| error.to_string()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("CLI status probe timed out".into());
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commander_launch_links_the_launched_account_before_start() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let h = home.as_path();
        let client = h.join("claude");
        crate::test_paths::warm_stub(&client, "#!/bin/sh\nprintf '%s' '{\"loggedIn\":false}'\n");
        env.set("CAS_TEST_CLAUDE_BIN", &client);
        // The retired-main premise needs confirmed logout even on macOS.
        assert!(
            !probe_login(SupervisorCli::Claude, &client, &[], &["CLAUDE_CONFIG_DIR".into()])
                .unwrap()
        );
        for (provider, cli, key) in [
            (crate::accounts::Provider::Claude, SupervisorCli::Claude, "CLAUDE_CONFIG_DIR"),
            (crate::accounts::Provider::Codex, SupervisorCli::Codex, "CODEX_HOME"),
        ] {
            std::fs::create_dir_all(provider.base_dir(h).join("skills")).unwrap();
            let account = h.join(format!("{}w@x.com", provider.prefix()));
            std::fs::create_dir_all(&account).unwrap();
            std::fs::write(account.join(provider.credentials()), "{}").unwrap();
            let environment = LaunchEnvironment {
                executable: PathBuf::from("/bin/true"),
                set: vec![(key.into(), account.clone().into_os_string())],
                remove: Vec::new(),
            };
            assert_eq!(ensure_account_links_in(cli, &environment, h).len(), 1);
            assert_eq!(std::fs::read_link(account.join("skills")).unwrap(), provider.base_dir(h).join("skills"));
            // `main` runs on the default folder; a recreated one without a login is named, not linked.
            let main = h.join(format!(".{}", provider.name()));
            std::fs::create_dir_all(&main).unwrap();
            let environment = LaunchEnvironment { set: Vec::new(), remove: vec![key.into()], ..environment };
            let notices = ensure_account_links_in(cli, &environment, h);
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(!main.join("skills").exists());
        }
    }

    #[test]
    fn profile_names_cannot_escape_the_provider_home() {
        for value in ["../other", "a/b", "a\\b", "", ".", ".."] {
            assert!(!valid_profile_name(value), "{value:?}");
        }
        assert!(valid_profile_name("daniel@petrastella.io"));
    }

    #[test]
    fn install_profile_capture_maps_paths_and_preserves_explicit_value() {
        let home = Path::new("/home/operator");
        assert_eq!(
            captured_profile(
                None,
                SupervisorCli::Claude,
                home,
                Path::new("/home/operator/.claude-x")
            ),
            Some("x".into())
        );
        assert_eq!(
            captured_profile(
                None,
                SupervisorCli::Claude,
                home,
                Path::new("/home/operator/.claude")
            ),
            Some("main".into())
        );
        assert_eq!(
            captured_profile(
                Some("chosen"),
                SupervisorCli::Claude,
                home,
                Path::new("/home/operator/.claude-x")
            ),
            Some("chosen".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_provider_only_on_the_login_shell_path_resolves_from_one_probe() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        env.remove("CAS_TEST_HUB_PATH");
        let custom = home.join("custom-bin");
        std::fs::create_dir_all(&custom).unwrap();
        let codex = custom.join("codex");
        std::fs::write(&codex, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let count = home.join("probes");
        let shell = home.join("counting-shell");
        crate::test_paths::warm_stub(&shell, &format!(
            "#!/bin/sh\necho x >> '{}'\nprintf '__CAS_PATH_BEGIN__{}__CAS_PATH_END__'\n",
            count.display(), custom.display(),
        ));
        env.set("SHELL", &shell);

        for _ in 0..6 {
            assert_eq!(launch_executable("codex", &home, &launch_path(&home)).unwrap(), codex);
        }
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);
    }

    #[test]
    fn shell_path_sentinels_ignore_banner_noise() {
        assert_eq!(
            parse_shell_path(b"welcome\n__CAS_PATH_BEGIN__/a:/b__CAS_PATH_END__\nbye"),
            Some("/a:/b".into())
        );
        assert_eq!(parse_shell_path(b"welcome\n/a:/b"), None);
    }
}
