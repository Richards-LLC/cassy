//! OpenCode profiles: `main` is the user's own XDG folders, and any other name
//! is the folder `~/.opencode-<name>`, beside `~/.claude-<name>` and
//! `~/.codex-<name>`.
//!
//! The choice travels as [`ACCOUNT_ROOT_ENV`] alone. Only an OpenCode launch
//! turns it into OpenCode's own variables, so git, gh and the other harnesses
//! of a mixed factory keep the user's folders.

use crate::PtyConfig;
use crate::opencode::{ACCOUNT_ROOT_ENV, root_env};
use std::path::{Path, PathBuf};

pub const MAIN_PROFILE: &str = "main";
const NAMED_PREFIX: &str = ".opencode-";

/// Where OpenCode reads its settings. On 2.7.0 it replaces the user's own
/// settings folder rather than adding to it.
pub(crate) const CONFIG_DIR_ENV: &str = "OPENCODE_CONFIG_DIR";

/// Variables OpenCode puts ahead of a profile's own folders. One left in the
/// user's shell would run another profile's settings or open its logins.
pub const PROFILE_OVERRIDES: [&str; 5] = [
    "OPENCODE_DB",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "OPENCODE_CLI_CONFIG_CONTENT",
    "OPENCODE_TEST_HOME",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeProfile {
    pub name: String,
    /// The profile's own folder; `None` for `main`.
    pub root: Option<PathBuf>,
}

/// Every profile under `home`, `main` first. Reads folder names only.
pub fn opencode_profiles(home: &Path) -> Result<Vec<OpenCodeProfile>, String> {
    let unreadable = |error| format!("could not list OpenCode profiles in {}: {error}", home.display());
    let mut named = Vec::new();
    for entry in std::fs::read_dir(home).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().and_then(|name| name.strip_prefix(NAMED_PREFIX)) else { continue };
        if is_profile_name(name) && entry.path().is_dir() {
            named.push(OpenCodeProfile::named(home, name));
        }
    }
    named.sort_by(|a, b| a.name.cmp(&b.name));
    named.insert(0, OpenCodeProfile { name: MAIN_PROFILE.to_string(), root: None });
    Ok(named)
}

/// The profile called `name`. An unknown name is an error, never `main`.
pub fn resolve_opencode_profile(home: &Path, name: &str) -> Result<OpenCodeProfile, String> {
    let profiles = opencode_profiles(home)?;
    if let Some(found) = profiles.iter().find(|profile| profile.name == name) {
        return Ok(found.clone());
    }
    let known: Vec<_> = profiles.iter().map(|profile| profile.name.as_str()).collect();
    let create = if is_profile_name(name) {
        format!(". To add it, run `cas opencode login {name}`")
    } else {
        ". That name can't be a profile".to_string()
    };
    Err(format!("no OpenCode profile is named {name:?}. Profiles here: {}{create}", known.join(", ")))
}

/// Whether `~/.opencode-<name>` can be a profile. Lock files and backups beside
/// a profile are not one, and `cas opencode login` and `help` are commands.
pub fn is_profile_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, MAIN_PROFILE | "login" | "help")
        && !name.starts_with(['-', '.'])
        && !name.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
        && !name.split('.').skip(1).any(|part| matches!(part, "lock" | "tmp" | "bak" | "old" | "backup"))
}

impl OpenCodeProfile {
    /// Recover the launch profile from the directory of an agent's private database.
    pub fn from_agent_subfolder(home: &Path, folder: &str) -> Option<Self> {
        if folder == MAIN_PROFILE {
            return Some(Self { name: MAIN_PROFILE.into(), root: None });
        }
        opencode_profiles(home).ok()?.into_iter()
            .find(|profile| agent_subfolder(profile.root.as_deref()) == folder)
    }

    /// The profile `name` would have, whether or not its folder exists yet.
    pub fn named(home: &Path, name: &str) -> Self {
        Self { name: name.to_string(), root: Some(home.join(format!("{NAMED_PREFIX}{name}"))) }
    }

    /// The folder holding this profile's `opencode.json` or `opencode.jsonc`.
    pub fn config_dir(&self, home: &Path) -> PathBuf {
        self.folder(home, "config", "XDG_CONFIG_HOME", ".config")
    }

    /// The logins a factory agent starts with. OpenCode 2.7.0 saves its own
    /// `auth login` to `opencode.db` beside this file, which agents don't read.
    pub fn auth_file(&self, home: &Path) -> PathBuf {
        self.folder(home, "data", "XDG_DATA_HOME", ".local/share").join("auth.json")
    }

    /// Whether this profile has settings or a login of its own.
    pub fn configured(&self, home: &Path) -> bool {
        let config = self.config_dir(home);
        ["opencode.json", "opencode.jsonc"].iter().any(|file| config.join(file).is_file())
            || self.agent_login_saved(home)
    }

    /// Whether `auth.json` holds a login OpenCode would load. It is never tried,
    /// so this doesn't say that the provider accepts it.
    pub fn agent_login_saved(&self, home: &Path) -> bool {
        std::fs::read(self.auth_file(home))
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|logins| Some(logins.as_object()?.values().any(is_login)))
            .unwrap_or(false)
    }

    fn folder(&self, home: &Path, child: &str, variable: &str, default: &str) -> PathBuf {
        let base = match &self.root {
            Some(root) => root.join(child),
            None => std::env::var_os(variable)
                .map(PathBuf::from)
                // Inside a named profile's agent this is that profile's folder.
                .filter(|path| !path.as_os_str().is_empty() && !selected_root().is_some_and(|root| path.starts_with(root)))
                .unwrap_or_else(|| home.join(default)),
        };
        base.join("opencode")
    }

    /// Variables to unset in a process that is to run `main`.
    pub fn main_env_remove() -> Vec<String> {
        let root = selected_root();
        // Cassy's own value for a named profile or for one agent, not the user's.
        let cassys = |key: &&str| {
            std::env::var_os(key).map(PathBuf::from).is_some_and(|path| {
                root.as_ref().is_some_and(|root| path.starts_with(root))
                    || path.to_string_lossy().contains(&format!("/{}/", crate::opencode::AGENTS_DIRECTORY))
            })
        };
        [ACCOUNT_ROOT_ENV, CONFIG_DIR_ENV].into_iter()
            .chain(PROFILE_OVERRIDES)
            .chain(["XDG_DATA_HOME", "XDG_STATE_HOME"].into_iter().filter(cassys))
            .map(String::from)
            .collect()
    }

    /// Make `config` run this profile whatever this process has selected.
    pub(crate) fn select(&self, config: &mut PtyConfig) {
        if let Some(selected) = selected_root() {
            let ours = root_env(&selected);
            config.env.retain(|entry| !ours.contains(entry));
        }
        let remove = match &self.root {
            Some(root) => {
                config.env.extend(root_env(root));
                PROFILE_OVERRIDES.map(String::from).to_vec()
            }
            None => Self::main_env_remove(),
        };
        remove_ambient(config, remove);
    }
}

/// Unset `keys` for `config`, except those the launch sets itself: removal wins
/// over a value.
pub(crate) fn remove_ambient(config: &mut PtyConfig, keys: impl IntoIterator<Item = String>) {
    for key in keys {
        if !config.env.iter().any(|(set, _)| *set == key) {
            config.env_remove.push(key);
        }
    }
}

/// Where an agent on the profile in `root` keeps its database and state, under
/// its own folder. The same agent name on another profile must not open them:
/// the database holds the logins it was created with. One directly in the
/// agent's folder is from before profiles and could be anyone's, so none opens it.
pub(crate) fn agent_subfolder(root: Option<&Path>) -> String {
    use sha2::{Digest, Sha256};
    let Some(root) = root else { return MAIN_PROFILE.to_string() };
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    format!("profile-{}", digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

/// The records OpenCode 2.7.0 loads from `auth.json`; it drops any other. An
/// empty key or refresh token loads too, but signs in to nothing.
fn is_login(record: &serde_json::Value) -> bool {
    let text = |field: &str| record[field].as_str();
    let filled = |field: &str| text(field).is_some_and(|value| !value.trim().is_empty());
    match text("type") {
        Some("api") => filled("key"),
        Some("oauth") => filled("refresh") && text("access").is_some() && record["expires"].is_number(),
        Some("wellknown") => filled("key") && filled("token"),
        _ => false,
    }
}

/// The named profile this process runs under.
pub(crate) fn selected_root() -> Option<PathBuf> {
    std::env::var_os(ACCOUNT_ROOT_ENV).filter(|root| !root.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_found_by_folder_and_an_unknown_name_is_refused() {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let home = tempfile::tempdir().unwrap();
        for folder in [".opencode", ".opencode-login", ".opencode-work", ".opencode-alt@example.com", ".opencode-work.bak"] {
            std::fs::create_dir(home.path().join(folder)).unwrap();
        }
        std::fs::write(home.path().join(".opencode-file"), "").unwrap();

        let names: Vec<_> = opencode_profiles(home.path()).unwrap().into_iter().map(|profile| profile.name).collect();
        assert_eq!(names, ["main", "alt@example.com", "work"]);
        let work = resolve_opencode_profile(home.path(), "work").unwrap();
        assert_eq!(work.config_dir(home.path()), home.path().join(".opencode-work/config/opencode"));
        assert!(!work.configured(home.path()));
        let error = resolve_opencode_profile(home.path(), "wrok").unwrap_err();
        assert!(["wrok", "main, alt@example.com, work", "cas opencode login wrok"].iter().all(|part| error.contains(part)), "{error}");
    }

    #[test]
    fn only_a_record_opencode_would_load_counts_as_a_saved_login() {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let home = tempfile::tempdir().unwrap();
        let profile = OpenCodeProfile::named(home.path(), "work");
        let file = profile.auth_file(home.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for (saved, auth) in [
            (false, ""),
            (false, "{}"),
            (false, r#"{"deepseek":{}}"#),
            (false, r#"{"deepseek":{"type":"api"}}"#),
            (false, r#"{"deepseek":{"type":"api","key":""}}"#),
            (false, r#"{"deepseek":{"key":"k"}}"#),
            (false, r#"{"openai":{"type":"oauth","refresh":"r"}}"#),
            (false, r#"{"corp":{"type":"wellknown","key":"k"}}"#),
            (true, r#"{"openai":{},"deepseek":{"type":"api","key":"k"}}"#),
            (true, r#"{"openai":{"type":"oauth","refresh":"r","access":"a","expires":1}}"#),
            (true, r#"{"corp":{"type":"wellknown","key":"k","token":"t"}}"#),
        ] {
            std::fs::write(&file, auth).unwrap();
            assert_eq!(profile.agent_login_saved(home.path()), saved, "{auth}");
            assert_eq!(profile.configured(home.path()), saved, "{auth}");
        }
    }

    /// A mixed factory's daemon carries one variable; only OpenCode acts on it.
    #[test]
    fn the_chosen_profile_reaches_every_opencode_agent_and_no_other_harness() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set(ACCOUNT_ROOT_ENV, "/home/u/.opencode-work");
        env.set("OPENCODE_CONFIG", "/home/u/other.json");
        let value = |config: &PtyConfig, key: &str| config.env.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value.clone());
        let launch = |name: &str, role: &str| PtyConfig::opencode(name, role, "/tmp".into(), None, None, None, None, None, None);
        for (name, role) in [("lead", "supervisor"), ("one", "worker")] {
            let config = launch(name, role);
            assert_eq!(value(&config, CONFIG_DIR_ENV).as_deref(), Some("/home/u/.opencode-work/config/opencode"));
            assert_eq!(value(&config, "XDG_DATA_HOME").as_deref(), Some("/home/u/.opencode-work/data"));
            for own in ["OPENCODE_DB", "XDG_STATE_HOME"] {
                assert!(value(&config, own).unwrap().contains(&format!("agents/{name}/")), "{role} {own}");
            }
            assert!(config.env_remove.iter().any(|key| key == "OPENCODE_CONFIG"));
            assert!(!config.env_remove.iter().any(|key| key == "OPENCODE_DB" || key == "OPENCODE_CONFIG_CONTENT"));
        }
        let claude = PtyConfig::claude("two", "worker", "/tmp".into(), None, None, None, None, None, None);
        let codex = PtyConfig::codex("three", "worker", "/tmp".into(), None, None, None, None, None, None);
        for other in [claude, codex] {
            assert!([CONFIG_DIR_ENV, "XDG_DATA_HOME", "XDG_STATE_HOME"].iter().all(|key| value(&other, key).is_none()));
        }

        // A probe for another profile leaves this process's own choice behind.
        let mut main = launch("probe", "worker");
        OpenCodeProfile { name: MAIN_PROFILE.into(), root: None }.select(&mut main);
        assert_eq!(value(&main, CONFIG_DIR_ENV), None);
        assert!(main.env_remove.iter().any(|key| key == ACCOUNT_ROOT_ENV));
        assert!(!main.env_remove.iter().any(|key| key == "XDG_STATE_HOME" || key == "OPENCODE_DB"));
    }

    #[test]
    fn one_agent_name_on_two_profiles_never_shares_a_database_or_state() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let mut seen = std::collections::BTreeSet::new();
        for root in [None, Some("/home/u/.opencode-work"), Some("/home/u/.opencode-play"), Some("/home/u/.opencode-work")] {
            match root {
                Some(root) => env.set(ACCOUNT_ROOT_ENV, root),
                None => env.remove(ACCOUNT_ROOT_ENV),
            }
            let config = PtyConfig::opencode("gru", "supervisor", "/tmp/p".into(), None, None, None, None, None, None);
            for key in ["OPENCODE_DB", "XDG_STATE_HOME"] {
                let (_, path) = config.env.iter().rev().find(|(name, _)| name == key).unwrap();
                // Retiring an agent removes this one folder.
                assert!(path.starts_with("/tmp/p/.cas/opencode/agents/gru/"), "{path}");
                assert_ne!(path, "/tmp/p/.cas/opencode/agents/gru/opencode.db");
                seen.insert(path.clone());
            }
        }
        assert_eq!(seen.len(), 6, "main, work and play, and work again on its own: {seen:?}");
    }
}
