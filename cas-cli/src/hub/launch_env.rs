//! Resolve the service process's CLI launch environment without reading credentials.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
    let name = match cli {
        SupervisorCli::Claude => "claude",
        SupervisorCli::Codex => "codex",
        SupervisorCli::Grok => "grok",
        SupervisorCli::OpenCode => "opencode",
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

fn choose_profile_name<'a>(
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
    let (main_dir, prefix) = match cli {
        SupervisorCli::Claude => (".claude", ".claude-"),
        SupervisorCli::Codex => (".codex", ".codex-"),
        _ => return Ok(Vec::new()),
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
    let layout = crate::cli::account_picker::ProfileLayout {
        main_dir,
        named_prefix: prefix,
        main_name: "main",
    };
    let scanned = crate::cli::account_picker::scan_profiles_with(layout, &home, None, |_, _| {
        crate::cli::account_picker::LoginState::Unknown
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
                        set.push((OsString::from(key), p.directory.as_os_str().to_owned()));
                        if cli == SupervisorCli::Claude {
                            set.push((
                                OsString::from("CLAUDE_SECURESTORAGE_CONFIG_DIR"),
                                p.directory.as_os_str().to_owned(),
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
    if let Some(provider) = provider(cli) {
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
                &mut rows,
                &accounts,
                provider,
                chrono::Utc::now(),
                &crate::account_selection::load_policy(cas_root),
            );
        }
    }
    Ok(rows)
}

fn mark_recommendation(
    rows: &mut [LaunchProfile],
    accounts: &[crate::account_registry::Account],
    provider: crate::accounts::Provider,
    now: chrono::DateTime<chrono::Utc>,
    policy: &crate::config::AccountsConfig,
) {
    let selection = crate::account_selection::recommend(accounts, provider, now, policy);
    for row in rows {
        row.usage = accounts.iter().find(|account| account.name == row.name)
            .and_then(|account| crate::cli::limits::summarize_account_at(account, now));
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

    /// Waits only for the first probe, so an installed provider is never
    /// reported missing before the login-shell PATH is known. Every later call
    /// returns the cached PATH at once and refreshes it in the background.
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
    for provider in ["claude", "codex", "grok", "opencode"] {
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
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let h = home.as_path();
        let client = h.join("claude");
        crate::test_paths::warm_stub(&client, "#!/bin/sh\nprintf '%s' '{\"loggedIn\":false}'\n");
        env.set("CAS_TEST_CLAUDE_BIN", &client);
        // The retired-main premise needs confirmed logout even on macOS.
        assert_eq!(
            crate::cli::claude::probe_login_state("main", &h.join(".claude")),
            crate::account_registry::LoginState::LoggedOut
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

    #[cfg(unix)]
    #[test]
    fn missing_implicit_main_is_actionable_but_explicit_names_still_refuse() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        env.set("CAS_TEST_HUB_PATH", &bin);
        env.remove("CLAUDE_CONFIG_DIR");
        env.remove("CODEX_HOME");
        for (provider, cli) in [("claude", SupervisorCli::Claude), ("codex", SupervisorCli::Codex)] {
            let executable = bin.join(provider);
            std::fs::write(&executable, "#!/bin/sh\n[ \"$1\" != --version ] || echo '2.1.316 (Claude Code)'\nexit 0\n").unwrap();
            std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(resolve(cli, None), Err(LaunchError::ProfileMissing { path, .. }) if path == home.join(format!(".{provider}"))));
            for selector in ["main", "typo"] {
                assert!(matches!(resolve(cli, Some(selector)), Err(LaunchError::ProbeFailed { detail, .. }) if detail.contains("unknown") && detail.contains(&format!("cas {provider} login {selector}"))));
            }
            assert!(!home.join(format!(".{provider}")).exists());
            assert!(!home.join(format!(".{provider}-typo")).exists());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launch_catalog_recommends_without_opening_provider_credentials() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
        use crate::accounts::Provider;
        if std::env::var_os("CAS_TEST_CATALOG_AUDIT_CHILD").is_some() {
            let home = dirs::home_dir().unwrap();
            for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
                let rows = profiles_for_project(cli, None).unwrap();
                let chosen = rows.iter().find(|row| row.name == "chosen").unwrap();
                assert!(chosen.logged_in && chosen.recommendation.is_some(), "{cli:?}: {rows:?}");
                assert!(resolve(cli, Some("chosen")).is_ok());
            }
            let accounts = crate::account_registry::collect_for(Provider::Codex, &home, false).unwrap();
            let account = accounts.iter().find(|account| account.name == "chosen").unwrap();
            assert_eq!(account.plan.as_deref(), Some("pro"), "retain native rollout plan metadata");
            assert!(account.email.is_none() && account.identity.is_none(), "secret-only identity stays unknown");
            let catalog = serde_json::to_value(crate::hub::accounts::catalog(&home).unwrap()).unwrap();
            let displayed = catalog["accounts"].as_array().unwrap().iter().find(|row| row["key"] == "codex:chosen").unwrap();
            assert_eq!(displayed["display_name"], "chosen", "Accounts must retain the alias when credential-free Codex identity is unknown");
            assert_eq!(displayed["location"], format!("~/{}chosen", Provider::Codex.prefix()), "Accounts say where a profile lives, home-relative only");
            return;
        }
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().to_owned();
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let shell = bin.join("private-shell");
        std::fs::write(&shell, "#!/bin/sh\nprintf '__CAS_PATH_BEGIN__%s__CAS_PATH_END__' \"$PATH\"\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (name, args, output) in [
            ("claude", "auth status --json", r#"{"loggedIn":true}"#),
            ("codex", "login status", "Logged in using ChatGPT"),
        ] {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.316 (Claude Code)'; exit 0; fi\n[ \"$*\" = '{args}' ] || exit 71\nprintf '%s' '{output}'\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let now = chrono::Utc::now();
        let reset = now + chrono::Duration::days(2);
        let mut forbidden = Vec::new();
        for provider in Provider::ALL {
            let folder = home.join(format!("{}chosen", provider.prefix()));
            std::fs::create_dir_all(&folder).unwrap();
            let credential = folder.join(provider.credentials());
            std::fs::write(&credential, r#"{"tokens":{"account_id":"secret-only-id","id_token":"fixture.not-a-real-token.signature"}}"#).unwrap();
            forbidden.push(credential);
            if provider == Provider::Claude {
                std::fs::write(folder.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"public@example.test","accountUuid":"public-id","organizationUuid":"public-org"}}"#).unwrap();
                let identity = crate::account_registry::AccountIdentity {
                    account_id: Some("public-id".into()), workspace_id: Some("public-org".into()), email: None,
                };
                std::fs::write(folder.join(".cas-claude-usage.json"), serde_json::json!({
                    "identity": serde_json::to_string(&identity).unwrap(), "observed_at": now,
                    "windows": [{"name":"weekly", "used_percent":20.0,"reset_at":reset.to_rfc3339(),"spend_dollars":null}],
                }).to_string()).unwrap();
            } else {
                std::fs::create_dir(folder.join("sessions")).unwrap();
                std::fs::write(folder.join("sessions/usage.jsonl"), serde_json::json!({
                    "timestamp": now, "payload":{"rate_limits":{"plan_type":"pro",
                        "primary":{"used_percent":20.0,"window_minutes":10080,"resets_at":reset.timestamp()}}},
                }).to_string()).unwrap();
            }
        }
        // Watch actual file opens, not a mock of registry metadata. The private
        // official-CLI doubles above never inspect any credential path.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        let mut watch = unsafe { std::fs::File::from_raw_fd(fd) };
        for path in &forbidden {
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            assert!(unsafe { libc::inotify_add_watch(watch.as_raw_fd(), path.as_ptr(), libc::IN_OPEN) } >= 0);
        }
        // Run the real entry path in a child with a private PATH; lib tests
        // never mutate process-global PATH even through an environment guard.
        let module = module_path!().split_once("::").unwrap().1;
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::launch_catalog_recommends_without_opening_provider_credentials"), "--nocapture"])
            .current_dir(&home).env("HOME", &home).env("XDG_CONFIG_HOME", home.join(".config"))
            .env("SHELL", &shell).env("PATH", &path).env("CAS_TEST_CATALOG_AUDIT_CHILD", "1")
            .env("CAS_TEST_HUB_PATH", &path)
            .env_remove("CAS_ROOT").env_remove("CLAUDE_CONFIG_DIR").env_remove("CODEX_HOME")
            .output().unwrap();
        let mut events = [0u8; 4096];
        let opened = match watch.read(&mut events) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => 0,
            Err(error) => panic!("cannot audit credential opens: {error}"),
        };
        assert_eq!(opened, 0, "catalog/readiness must not open provider credential files");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn configured_profile_beats_ambient_and_main() {
        assert_eq!(
            choose_profile_name(None, Some("daniel@petrastella.io"), Some("other")),
            "daniel@petrastella.io"
        );
        assert_eq!(choose_profile_name(None, None, Some("other")), "other");
        assert_eq!(choose_profile_name(None, None, None), "main");
        // This case pins the soonest-reset policy's exclusion reasons.
        let soonest = crate::config::AccountsConfig { selection: crate::config::AccountSelection::SoonestReset, ..Default::default() };
        for (provider, cli) in [(crate::accounts::Provider::Claude, SupervisorCli::Claude), (crate::accounts::Provider::Codex, SupervisorCli::Codex)] {
            let mut accounts = vec![crate::account_selection::tests::row(provider, "chosen", 6, 59.0, 20.0)];
            accounts[0].usage_observed_at = Some("2026-10-27T09:00:00Z".parse().unwrap());
            if provider == crate::accounts::Provider::Claude { accounts[0].windows.push(crate::account_registry::UsageWindow { name: "extra usage".into(), used_percent: None, resets_at: None }); }
            let mut rows = vec![LaunchProfile { name: "chosen".into(), logged_in: true, is_default: false, recommendation: None, usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None, exclusion: None }];
            mark_recommendation(&mut rows, &accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
            assert_eq!(rows[0].recommendation.as_deref(), Some(format!("{}, 41% left", crate::cli::limits::format_reset(Some("2026-10-27T18:00:00Z".parse().unwrap()), "2026-10-27T12:00:00Z".parse().unwrap())).as_str()), "{cli:?}");
            assert_eq!(rows[0].windows, accounts[0].windows);
            assert_eq!(rows[0].usage_observed_at, accounts[0].usage_observed_at);
            for name in ["5h", "weekly"] {
                assert!(rows[0].usage.as_ref().unwrap().contains(name));
            }
            assert_eq!(rows[0].usage.as_ref().unwrap().matches("(in ").count(), 2);
            assert!(!rows[0].usage.as_ref().unwrap().contains("extra usage"));
            if provider == crate::accounts::Provider::Claude {
                assert!(rows[0].usage.as_ref().unwrap().contains("as of 5:00 AM ET"), "{:?}", rows[0].usage);
            } else {
                assert!(!rows[0].usage.as_ref().unwrap().contains("as of"));
            }
            let mut idle_accounts = accounts.clone();
            idle_accounts[0].windows.remove(0);
            idle_accounts[0].windows[0].used_percent = Some(10.0);
            let later = crate::account_selection::tests::row(provider, "later", 60, 0.0, 0.0);
            let mut duplicate = idle_accounts[0].clone();
            duplicate.name = "duplicate".into();
            duplicate.folder = "/fixture/duplicate".into();
            duplicate.flags.duplicate_of = Some(idle_accounts[0].folder.clone());
            idle_accounts.extend([later, duplicate]);
            rows.extend(["later", "duplicate"].map(|name| LaunchProfile { name: name.into(), logged_in: true, is_default: false, recommendation: None, usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None, exclusion: None }));
            mark_recommendation(&mut rows, &idle_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
            assert_eq!(rows[0].recommendation.as_deref(), Some(format!("{}, 90% left", crate::cli::limits::format_reset(Some("2026-10-27T18:00:00Z".parse().unwrap()), "2026-10-27T12:00:00Z".parse().unwrap())).as_str()));
            assert_eq!(rows[1].exclusion.as_deref(), Some(format!("resets later than chosen; {}", crate::cli::limits::format_reset(Some("2026-10-30T00:00:00Z".parse().unwrap()), "2026-10-27T12:00:00Z".parse().unwrap())).as_str()));
            assert_eq!(rows[2].exclusion.as_deref(), Some("duplicate of chosen"));
            assert!(rows[1].logged_in && rows[2].logged_in, "exclusions stay manually selectable");
            let mut unknown_reset_accounts = accounts.clone();
            unknown_reset_accounts[0].windows[1].resets_at = None;
            unknown_reset_accounts.push(crate::account_selection::tests::row(provider, "later", 60, 70.0, 20.0));
            mark_recommendation(&mut rows, &unknown_reset_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
            assert_eq!(rows[0].exclusion.as_deref(), Some("weekly reset unknown; known resets first"));
            unknown_reset_accounts[1].flags.disabled = true;
            mark_recommendation(&mut rows, &unknown_reset_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
            assert_eq!(rows[0].recommendation.as_deref(), Some("weekly reset unknown, 41% left"));

            assert_eq!(choose_profile_name(Some("other"), None, Some("chosen")), "other");
            // Commander uses the selected project's threshold, not only the global one.
            let project = tempfile::tempdir().unwrap();
            std::fs::write(
                project.path().join("config.toml"),
                "[accounts]\nthreshold = 10\n",
            )
            .unwrap();
            mark_recommendation(
                &mut rows,
                &accounts,
                provider,
                "2026-10-27T12:00:00Z".parse().unwrap(),
                &crate::account_selection::load_policy(Some(project.path())),
            );
            assert!(rows[0].recommendation.is_none());
            assert!(
                rows[0]
                    .exclusion
                    .as_deref()
                    .unwrap()
                    .contains("threshold 10%")
            );
        }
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
        let mut env = crate::test_support::TestEnvGuard::temp_home();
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
