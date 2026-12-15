use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cmcp_core::config::{VIOLET_DEFAULT_BYPASS_ENV, canonical_violet_credential_name};

use super::{EnvLookup, ProcessEnv, ifs};

/// The three machine-scoped files this command owns.
#[derive(Debug, Clone)]
pub struct MachinePaths {
    /// User-level proxy registration, merged beneath any project `.cas/proxy.toml`.
    pub user_proxy: PathBuf,
    /// `<CLAUDE_CONFIG_DIR|$HOME>/.claude.json`.
    pub claude_json: Option<PathBuf>,
    /// Other Claude account profiles on this machine (`$HOME/.claude.json`,
    /// `$HOME/.claude*/.claude.json`), excluding `claude_json`. GH #1164: a
    /// profile this command never looked at kept a stale `violet` entry.
    pub claude_profiles: Vec<PathBuf>,
    /// First selected/registered Codex config, or its known shared-base target.
    pub codex_config: Option<PathBuf>,
    /// Remaining registered Codex configurations; empty with explicit CODEX_HOME.
    pub codex_profiles: Vec<PathBuf>,
    /// Account config paths before known shared-base links are resolved for writes.
    pub codex_account_configs: Vec<PathBuf>,
    /// The only file allowed to contain the two plaintext onboarding values.
    pub credentials_file: PathBuf,
    /// The login-shell profile that must source the credentials file.
    pub login_profile: Option<PathBuf>,
}

/// Every Claude profile `.claude.json` under `home` other than `selected`:
/// `home/.claude.json` and `home/.claude*/.claude.json`, sorted. Only regular
/// files are returned.
pub fn discover_claude_profiles(home: &Path, selected: Option<&Path>) -> Vec<PathBuf> {
    let mut found = vec![home.join(".claude.json")];
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(".claude")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                found.push(entry.path().join(".claude.json"));
            }
        }
    }
    found.retain(|path| ifs::is_regular_file(path) && Some(path.as_path()) != selected);
    found.sort();
    found.dedup();
    found
}

impl MachinePaths {
    /// Resolve from the environment, honouring the per-account overrides the
    /// factory already sets (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`) so a spawned
    /// worker registers into the account it is actually running as.
    pub fn from_env(env: &dyn EnvLookup) -> Result<Self> {
        let user_proxy = cmcp_core::config::Scope::User
            .config_path()
            .context("could not determine the user MCP configuration path")?;
        let home = env.get("HOME").map(PathBuf::from);
        let home_for_credentials = home
            .clone()
            .context("could not determine HOME for Violet credentials")?;
        let claude_dir = env
            .get("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| home.clone());
        let selected_codex = env.get("CODEX_HOME").map(PathBuf::from);
        let shared_codex_config = crate::accounts::Provider::Codex
            .base_dir(&home_for_credentials)
            .join("config.toml");
        let codex_account_configs =
            crate::accounts::codex_homes(&home_for_credentials, selected_codex.as_deref())
                .context("could not inspect registered Codex homes")?
                .into_iter()
                .map(|dir| dir.join("config.toml"))
                .collect::<Vec<_>>();
        let mut codex_configs = codex_account_configs.iter().cloned().map(|config| {
            // Only follow the exact config link installed by accounts link.
            // The regular-file guards still refuse a symlinked base file
            // or any other account-config symlink.
            if fs::read_link(&config).is_ok_and(|target| target == shared_codex_config) {
                shared_codex_config.clone()
            } else {
                config
            }
        });
        let codex_config = codex_configs.next();
        let codex_profiles = codex_configs.collect();
        let credentials_file = env
            .get("CAS_CREDENTIALS_FILE")
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env.get("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .filter(|path| !path.as_os_str().is_empty())
                    .map(|path| path.join("cas").join("credentials.env"))
            })
            .unwrap_or_else(|| {
                home_for_credentials
                    .join(".config")
                    .join("cas")
                    .join("credentials.env")
            });
        let login_profile = Some(profile_write_path(&login_profile_path(
            &home_for_credentials,
            env.get("SHELL").as_deref(),
        ))?);
        let claude_json = claude_dir.map(|d| d.join(".claude.json"));
        let claude_profiles = env
            .get("HOME")
            .map(PathBuf::from)
            .map(|home| discover_claude_profiles(&home, claude_json.as_deref()))
            .unwrap_or_default();
        Ok(Self {
            user_proxy,
            claude_json,
            claude_profiles,
            codex_config,
            codex_profiles,
            codex_account_configs,
            credentials_file,
            login_profile,
        })
    }
}

pub(super) fn login_profile_path(home: &Path, shell: Option<&str>) -> PathBuf {
    let shell_name = shell
        .and_then(|value| Path::new(value).file_name())
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if shell_name == "zsh" {
        return home.join(".zprofile");
    }
    if shell_name == "bash" && home.join(".bash_profile").exists() {
        return home.join(".bash_profile");
    }
    home.join(".profile")
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_'
                || (byte.is_ascii_alphanumeric() && (index > 0 || byte.is_ascii_alphabetic()))
        })
}

fn assignment_name(line: &str) -> Option<&str> {
    let mut value = line.trim_start();
    if let Some(rest) = value.strip_prefix("export") {
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        value = rest.trim_start();
    }
    let (name, _) = value.split_once('=')?;
    let name = name.trim();
    valid_env_name(name).then_some(name)
}

fn assignment_value(line: &str) -> Option<(String, String)> {
    cas_pty::violet_env::literal_assignment(line)
}

fn shell_quote(value: &str) -> String {
    value.replace('\'', "'\\''")
}

fn write_private_file(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("credentials path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("creating credentials directory {}", parent.display()))?;
    if let Ok(metadata) = fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        anyhow::bail!(
            "{} is a symlink; refusing to write credentials",
            path.display()
        );
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("credentials file name is not UTF-8")?;
    let temp_path = parent.join(format!(
        ".{file_name}.cas-credentials.{}.tmp",
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp_path)
        .with_context(|| format!("creating {}", path.display()))?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Upsert exactly the two owned exports, preserving unrelated credentials.
/// Plaintext values are accepted only in this writer and never appear in a
/// report or error string.
pub(super) fn write_credentials(
    path: &Path,
    token_name: &str,
    token: &str,
    bypass_name: &str,
    bypass: &str,
) -> Result<bool> {
    write_credential_exports(path, &[(token_name, token), (bypass_name, bypass)])
}

fn write_credential_exports(path: &Path, exports: &[(&str, &str)]) -> Result<bool> {
    for (name, value) in exports {
        anyhow::ensure!(
            valid_env_name(name),
            "invalid credential environment variable name"
        );
        anyhow::ensure!(
            !value.contains(['\r', '\n']),
            "credential values cannot contain newlines"
        );
    }
    let existing = if ifs::is_regular_file(path) {
        ifs::read_capped(path)?
    } else if path.exists() {
        anyhow::bail!("{} is not a regular file", path.display());
    } else {
        String::new()
    };
    let mut lines: Vec<&str> = existing
        .lines()
        .filter(|line| {
            !matches!(
                assignment_name(line),
                Some(name) if exports.iter().any(|(export, _)| *export == name)
            )
        })
        .collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    lines.push("");
    let mut rendered = lines.join("\n");
    for (name, value) in exports {
        rendered.push_str(&format!("export {name}='{}'\n", shell_quote(value)));
    }
    let changed = rendered != existing;
    if changed {
        write_private_file(path, &rendered)?;
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(changed)
}

/// Rename installed-machine keys in the credentials file to their canonical
/// `VIOLET_*` names, keeping each line's value text and position. A legacy
/// line whose canonical name already holds a value is dropped; an empty
/// canonical line yields to the legacy value it would otherwise have fallen
/// back to. Returns the canonical names that changed. Idempotent; values never
/// leave this function.
pub(super) fn rename_legacy_credentials(path: &Path, dry_run: bool) -> Result<Vec<String>> {
    if !ifs::is_regular_file(path) {
        return Ok(Vec::new());
    }
    let existing = ifs::read_capped(path)?;
    let renames: std::collections::BTreeMap<&str, String> = existing
        .lines()
        .filter_map(assignment_name)
        .filter_map(|name| {
            let canonical = canonical_violet_credential_name(name);
            (canonical != name).then_some((name, canonical))
        })
        .collect();
    if renames.is_empty() {
        return Ok(Vec::new());
    }
    let canonical_with_value: std::collections::BTreeSet<String> = existing
        .lines()
        .filter_map(assignment_value)
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(name, _)| name)
        .collect();
    let mut renamed = std::collections::BTreeSet::new();
    let mut lines = Vec::new();
    for line in existing.lines() {
        match assignment_name(line) {
            Some(name) if renames.contains_key(name) => {
                let canonical = &renames[name];
                renamed.insert(canonical.clone());
                if canonical_with_value.contains(canonical) {
                    continue;
                }
                let at = line.find(name).expect("assignment name occurs in its line");
                lines.push(format!(
                    "{}{canonical}{}",
                    &line[..at],
                    &line[at + name.len()..]
                ));
            }
            Some(name)
                if renames.values().any(|canonical| canonical == name)
                    && !canonical_with_value.contains(name) =>
            {
                // An empty canonical assignment would shadow the renamed value.
            }
            _ => lines.push(line.to_string()),
        }
    }
    let mut rendered = lines.join("\n");
    if existing.ends_with('\n') {
        rendered.push('\n');
    }
    if !dry_run && rendered != existing {
        write_private_file(path, &rendered)?;
    }
    Ok(renamed.into_iter().collect())
}

/// Upgrade-owned credential migration. Keep secrets in memory for verification,
/// rather than mutating a multithreaded updater's process environment. Empty
/// inherited exports must not shadow a usable private-file value.
pub(in crate::cli::integrate) fn update_machine_credentials()
-> Result<std::collections::BTreeMap<String, String>> {
    let paths = MachinePaths::from_env(&ProcessEnv)?;
    rename_legacy_credentials(&paths.credentials_file, false)
        .with_context(|| format!("renaming keys in {}", paths.credentials_file.display()))?;
    let mut source = std::collections::BTreeMap::new();
    if let Some(profile) = paths.login_profile.as_deref() {
        load_shell_assignments(profile, &mut source, &mut Default::default(), 0);
    }
    let current = cas_pty::violet_env::resolved_environment(&[], &[]);
    let imports: Vec<_> = source
        .into_iter()
        .filter_map(|(name, value)| {
            let canonical = canonical_violet_credential_name(&name);
            (cas_pty::violet_env::canonical_credential(&canonical)
                && !value.trim().is_empty()
                && !value.contains(['$', '`'])
                && !std::env::var(&name)
                    .ok()
                    .is_some_and(|v| !v.trim().is_empty())
                && !current
                    .get(&canonical)
                    .is_some_and(|v| !v.trim().is_empty()))
            .then_some((canonical, value))
        })
        .collect();
    if !imports.is_empty() {
        let exports: Vec<_> = imports
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        write_credential_exports(&paths.credentials_file, &exports)?;
    }
    // Exactly the resolver used at the real Claude/Codex and PTY launch seams.
    Ok(cas_pty::violet_env::resolved_environment(&[], &[]))
}

pub(super) fn profile_source_line(credentials: &Path) -> String {
    let path = shell_quote(&credentials.to_string_lossy());
    format!("[ -f '{path}' ] && . '{path}'")
}

/// Resolve a symlinked login profile before using atomic replacement. Renaming
/// a temporary file onto the link itself would replace the link and leave the
/// real profile untouched; resolving first preserves the operator's link while
/// making the actual target that changed visible in the report.
pub(super) fn profile_write_path(profile: &Path) -> Result<PathBuf> {
    let metadata = match fs::symlink_metadata(profile) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(profile.to_path_buf());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", profile.display()));
        }
    };
    if metadata.file_type().is_symlink() {
        let target = fs::canonicalize(profile)
            .with_context(|| format!("resolving symlinked login profile {}", profile.display()))?;
        anyhow::ensure!(
            ifs::is_regular_file(&target),
            "symlinked login profile {} resolves to a non-regular file {}",
            profile.display(),
            target.display()
        );
        return Ok(target);
    }
    if metadata.file_type().is_file() {
        return Ok(profile.to_path_buf());
    }
    anyhow::bail!("{} is not a regular file", profile.display());
}

pub(super) fn ensure_profile_line(profile: &Path, credentials: &Path) -> Result<bool> {
    let line = profile_source_line(credentials);
    let profile = profile_write_path(profile)?;
    let existing = if ifs::is_regular_file(&profile) {
        ifs::read_capped(&profile)?
    } else {
        String::new()
    };
    if existing.lines().any(|candidate| candidate.trim() == line) {
        return Ok(false);
    }
    let separator = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    ifs::atomic_write_create_dirs(&profile, &format!("{existing}{separator}{line}\n"))?;
    Ok(true)
}

fn sourced_profile_path(line: &str) -> Option<PathBuf> {
    let value = line
        .split_once("&& . ")
        .map(|(_, value)| value.trim())
        .or_else(|| line.trim().strip_prefix(". ").map(str::trim))
        .or_else(|| line.trim().strip_prefix("source ").map(str::trim))?;
    let value = value.split_whitespace().next()?;
    let value = if value.starts_with('\'') && value.ends_with('\'') {
        value[1..value.len() - 1].replace("'\\''", "'")
    } else if value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1].replace("\\\"", "\"")
    } else {
        value.to_string()
    };
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn load_shell_assignments(
    path: &Path,
    values: &mut std::collections::BTreeMap<String, String>,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let identity = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(identity) {
        return;
    }
    let Ok(contents) = fs::read_to_string(path) else {
        return;
    };
    for line in contents.lines() {
        if let Some((name, value)) = assignment_value(line) {
            values.insert(name, value);
        }
        if let Some(source) = sourced_profile_path(line) {
            load_shell_assignments(&source, values, visited, depth + 1);
        }
    }
}

/// Load private machine credentials for a proxy child whose parent harness
/// does not forward arbitrary environment variables (notably Codex MCP
/// subprocesses). Usable process values win; empty canonical Violet exports
/// are repaired from the private file. Shell code is never
/// executed while reading the credentials/profile files.
#[cfg(feature = "mcp-proxy")]
pub fn load_machine_credentials_into_process_env() -> Result<usize> {
    load_machine_credentials_into_process_env_except(&[])
}

/// Worker resource denials must also apply to machine-file bootstrap, which
/// would otherwise restore variables removed at the PTY boundary.
#[cfg(feature = "mcp-proxy")]
pub fn load_machine_credentials_into_process_env_except(excluded: &[String]) -> Result<usize> {
    load_machine_credentials_with_installer(excluded, |name, value| {
        // SAFETY: this is process initialization, before the async proxy
        // runtime starts and before any threads are spawned.
        unsafe { std::env::set_var(name, value) };
    })
}

/// Share credential parsing and exclusion with tests without calling the
/// startup-only process setter. The test installer records restoration in its
/// TestEnvGuard, including values absent before bootstrap.
#[cfg(feature = "mcp-proxy")]
pub(super) fn load_machine_credentials_with_installer(
    excluded: &[String],
    mut install: impl FnMut(&str, &str),
) -> Result<usize> {
    let values = cas_pty::violet_env::credential_file()
        .map(|path| cas_pty::violet_env::literal_file_values(&path))
        .unwrap_or_default();
    let mut loaded = 0;
    for (name, value) in values {
        let canonical_violet = name == VIOLET_DEFAULT_BYPASS_ENV
            || (name.starts_with("VIOLET_SLACK_TOKEN_") && name != "VIOLET_SLACK_TOKEN_ENV")
            || name == "VIOLET_SLACK_TOKEN";
        let existing = std::env::var_os(&name);
        let preserve_existing = existing
            .as_ref()
            .is_some_and(|value| !canonical_violet || !value.to_string_lossy().trim().is_empty());
        if excluded.contains(&name) || value.trim().is_empty() || preserve_existing {
            continue;
        }
        install(&name, &value);
        loaded += 1;
    }
    Ok(loaded)
}

/// cas-e753: the machine credentials a long-running process may need after
/// startup, returned as values rather than installed into its environment.
/// Usable exports and explicit resource denials are preserved, as at startup.
#[cfg(feature = "mcp-proxy")]
pub(crate) fn machine_credential_values() -> Result<std::collections::BTreeMap<String, String>> {
    let mut values = std::collections::BTreeMap::new();
    load_machine_credentials_with_installer(&[], |name, value| {
        values.insert(name.to_string(), value.to_string());
    })?;
    Ok(values)
}
