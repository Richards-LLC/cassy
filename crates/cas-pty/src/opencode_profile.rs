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
            || self.auth_file(home).is_file()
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
        let mut remove = vec![ACCOUNT_ROOT_ENV.to_string(), CONFIG_DIR_ENV.to_string()];
        if let Some(root) = selected_root() {
            remove.extend(
                ["XDG_DATA_HOME", "XDG_STATE_HOME"]
                    .into_iter()
                    .filter(|key| std::env::var_os(key).is_some_and(|value| Path::new(&value).starts_with(&root)))
                    .map(String::from),
            );
        }
        remove
    }

    /// Make `config` run this profile whatever this process has selected.
    pub(crate) fn select(&self, config: &mut PtyConfig) {
        if let Some(selected) = selected_root() {
            let ours = root_env(&selected);
            config.env.retain(|entry| !ours.contains(entry));
        }
        match &self.root {
            Some(root) => config.env.extend(root_env(root)),
            None => config.env_remove.extend(Self::main_env_remove()),
        }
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

    /// A mixed factory's daemon carries one variable; only OpenCode acts on it.
    #[test]
    fn the_chosen_profile_reaches_every_opencode_agent_and_no_other_harness() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set(ACCOUNT_ROOT_ENV, "/home/u/.opencode-work");
        let value = |config: &PtyConfig, key: &str| config.env.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value.clone());
        let launch = |name: &str, role: &str| PtyConfig::opencode(name, role, "/tmp".into(), None, None, None, None, None, None);
        for (name, role) in [("lead", "supervisor"), ("one", "worker")] {
            let config = launch(name, role);
            assert_eq!(value(&config, CONFIG_DIR_ENV).as_deref(), Some("/home/u/.opencode-work/config/opencode"));
            assert_eq!(value(&config, "XDG_DATA_HOME").as_deref(), Some("/home/u/.opencode-work/data"));
            for own in ["OPENCODE_DB", "XDG_STATE_HOME"] {
                assert!(value(&config, own).unwrap().contains(&format!("agents/{name}/")), "{role} {own}");
            }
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
    }
}
