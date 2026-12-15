//! Language-server plugins for Claude factory workers (cas-c8ed5).
//!
//! Anthropic's `typescript-lsp` and `pyright-lsp` plugins give a Claude session
//! exact go-to-definition and references, and a diagnostic after each edit. A
//! worker's settings file enables the plugin that matches the project's
//! language. Claude loads an enabled plugin only once it is installed (measured:
//! `enabledPlugins` in `--settings` installs nothing), and the plugin does
//! nothing until its server binary is on `PATH`; `cas doctor` reports either
//! gap with the command that closes it. `rust-analyzer-lsp` is deliberately
//! absent: it runs `cargo check`, which workers never run locally.

use std::path::{Path, PathBuf};

/// One language-server plugin and what it needs on the host.
pub(crate) struct LspPlugin {
    /// Key of the plugin in a settings file's `enabledPlugins`.
    pub plugin: &'static str,
    /// Server binary the plugin launches.
    pub binary: &'static str,
    /// The one command that installs the binary.
    pub install: &'static str,
    /// Files that mark a project of this language.
    markers: &'static [&'static str],
}

pub(crate) const TYPESCRIPT: LspPlugin = LspPlugin {
    plugin: "typescript-lsp@claude-plugins-official",
    binary: "typescript-language-server",
    // `typescript@latest` is the native 7.x, which ships no `tsserver.js`; the
    // server cannot initialize against it, so the global copy is pinned to 6.
    install: "npm install -g typescript-language-server typescript@6",
    markers: &["package.json", "tsconfig.json", "jsconfig.json"],
};

pub(crate) const PYTHON: LspPlugin = LspPlugin {
    plugin: "pyright-lsp@claude-plugins-official",
    binary: "pyright-langserver",
    install: "npm install -g pyright",
    markers: &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "Pipfile"],
};

/// Subdirectories never scanned for language markers: dependency and build
/// trees ship `package.json` files of their own.
const SKIPPED_DIRS: [&str; 4] = ["node_modules", "target", "vendor", "dist"];

/// How many directory levels below the project root are scanned: monorepo
/// packages sit under grouping directories such as `apps/frontend`.
const MAX_DEPTH: usize = 3;

/// The plugins whose language the project holds: a marker file in the project
/// root or in a directory up to `MAX_DEPTH` levels below it.
pub(crate) fn plugins_for(project: &Path) -> Vec<&'static LspPlugin> {
    let mut dirs = vec![project.to_path_buf()];
    let mut level = dirs.clone();
    for _ in 0..MAX_DEPTH {
        level = level
            .iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|entries| entries.flatten())
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_str().unwrap_or(".");
                !name.starts_with('.')
                    && !SKIPPED_DIRS.contains(&name)
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
            })
            .map(|entry| entry.path())
            .collect();
        dirs.extend(level.iter().cloned());
    }
    [&TYPESCRIPT, &PYTHON]
        .into_iter()
        .filter(|plugin| dirs.iter().any(|dir| plugin.markers.iter().any(|marker| dir.join(marker).is_file())))
        .collect()
}

/// The `enabledPlugins` settings value for the project, or `None` when its
/// language has no plugin.
pub(crate) fn enabled_plugins(project: &Path) -> Option<serde_json::Value> {
    let plugins = plugins_for(project);
    if plugins.is_empty() {
        return None;
    }
    let enabled: serde_json::Map<String, serde_json::Value> =
        plugins.iter().map(|plugin| (plugin.plugin.to_owned(), serde_json::Value::Bool(true))).collect();
    Some(serde_json::Value::Object(enabled))
}

impl LspPlugin {
    /// Installs the plugin for the user and then disables it there, so only the
    /// worker settings that name it enable it.
    pub(crate) fn plugin_install_command(&self) -> String {
        format!("claude plugin install {0} --scope user && claude plugin disable {0} --scope user", self.plugin)
    }
}

/// Whether Claude's plugin registry in `config_dir` records `plugin` as installed.
pub(crate) fn plugin_installed_in(config_dir: &Path, plugin: &LspPlugin) -> bool {
    let Ok(text) = std::fs::read_to_string(config_dir.join("plugins/installed_plugins.json")) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|registry| registry["plugins"][plugin.plugin].as_array().map(|installs| !installs.is_empty()))
        .unwrap_or(false)
}

/// The server binary on `PATH`, if any.
pub(crate) fn binary_on_path(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(binary)).find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "").expect("write");
        }
        dir
    }

    fn selected(files: &[&str]) -> Vec<&'static str> {
        plugins_for(project(files).path()).iter().map(|plugin| plugin.plugin).collect()
    }

    #[test]
    fn the_project_language_picks_the_matching_plugin() {
        assert_eq!(selected(&["tsconfig.json"]), [TYPESCRIPT.plugin]);
        assert_eq!(selected(&["package.json"]), [TYPESCRIPT.plugin]);
        assert_eq!(selected(&["pyproject.toml"]), [PYTHON.plugin]);
        assert_eq!(selected(&["package.json", "requirements.txt"]), [TYPESCRIPT.plugin, PYTHON.plugin]);
        assert_eq!(selected(&["web/package.json"]), [TYPESCRIPT.plugin]);
        assert_eq!(selected(&["apps/frontend/package.json"]), [TYPESCRIPT.plugin]);
        assert!(selected(&["node_modules/x/package.json", ".venv/pyproject.toml"]).is_empty());
        assert!(selected(&["a/b/c/d/package.json"]).is_empty());
    }

    #[test]
    fn a_plugin_counts_as_installed_only_when_the_registry_records_it() {
        let config = tempfile::tempdir().expect("tempdir");
        assert!(!plugin_installed_in(config.path(), &TYPESCRIPT));
        std::fs::create_dir_all(config.path().join("plugins")).expect("mkdir");
        std::fs::write(
            config.path().join("plugins/installed_plugins.json"),
            serde_json::json!({ "version": 2, "plugins": { (TYPESCRIPT.plugin): [{ "scope": "user" }] } }).to_string(),
        )
        .expect("write registry");
        assert!(plugin_installed_in(config.path(), &TYPESCRIPT));
        assert!(!plugin_installed_in(config.path(), &PYTHON));
    }

    #[test]
    fn a_rust_project_gets_no_plugin() {
        let rust = project(&["Cargo.toml", "src/main.rs"]);
        assert!(plugins_for(rust.path()).is_empty());
        assert_eq!(enabled_plugins(rust.path()), None);
    }

    #[test]
    fn enabled_plugins_names_only_the_selected_plugins() {
        let both = project(&["package.json", "pyproject.toml"]);
        assert_eq!(
            enabled_plugins(both.path()),
            Some(serde_json::json!({ (TYPESCRIPT.plugin): true, (PYTHON.plugin): true }))
        );
    }
}
