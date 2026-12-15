//! MCP servers Cassy registers for every project: one row per server.
//!
//! `cas tools init` writes a row's server into the proxy file that governs the
//! project (the project's `.cas/proxy.toml` when it has one, else the machine
//! file every project inherits), replacing a registration that cannot run or
//! that breaks the row's launch rules. `cas doctor` reads the same rules.
//!
//! chrome-devtools: flags per
//! <https://github.com/ChromeDevTools/chrome-devtools-mcp/blob/HEAD/docs/configuration.md>
//! and <https://developer.chrome.com/docs/devtools/agents/get-started/configuration>.
//! `--headless` never opens a window; `--isolated` gives every run a temporary
//! profile that is deleted afterwards, so nothing shares the operator's
//! sessions or another run's profile lock; `--autoConnect` would attach to the
//! operator's own Chrome. The server's two opt-outs keep usage statistics and
//! the URLs of traced pages (client and staging hosts included) from going to
//! Google.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cmcp_core::config::{Config, ExternalToolConfig, ServerConfig};

use crate::tools_manifest::{Access, Tool};

pub(crate) struct Provisioned {
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    /// Flags every registration must resolve to on.
    pub required: &'static [&'static str],
    /// Flags no registration may carry.
    pub forbidden: &'static [&'static str],
    pub purpose: &'static str,
    /// How far workers and verifiers may use the server.
    pub agents: Access,
}

pub(crate) const PROVISIONED: [Provisioned; 1] = [Provisioned {
    name: "chrome-devtools",
    command: "npx",
    args: &["-y", "chrome-devtools-mcp@latest", "--headless", "--isolated", "--no-usage-statistics", "--no-performance-crux"],
    required: &["--headless", "--isolated"],
    forbidden: &["--autoConnect", "--auto-connect", "--userDataDir", "--user-data-dir"],
    purpose: "Performance traces, Core Web Vitals, network and console inspection in an isolated headless Chrome",
    agents: Access::Read,
}];

/// Why a registration cannot serve as the row's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Problem {
    NotStdio,
    Unrunnable,
    Missing(&'static str),
    Forbidden(&'static str),
}

/// Whether `flag` is on and nothing turns it off. The server keeps the last
/// argument naming a boolean flag and reads only a literal `true` as on:
/// `--no-flag`, `--flag=false`, `--flag false` and any other value turn it off.
/// A disabling form anywhere is refused, even when a later argument turns the
/// flag back on, so no registration depends on that ordering (checked against
/// chrome-devtools-mcp 1.15).
fn enabled(args: &[String], flag: &str) -> bool {
    let negated = flag.replacen("--", "--no-", 1);
    let mut states = Vec::new();
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        if arg == flag {
            states.push(rest.next_if(|value| matches!(value.as_str(), "true" | "false")).is_none_or(|value| value == "true"));
        } else if let Some(value) = arg.strip_prefix(flag).and_then(|tail| tail.strip_prefix('=')) {
            states.push(value == "true");
        } else if arg.strip_prefix(negated.as_str()).is_some_and(|tail| tail.is_empty() || tail.starts_with('=')) {
            states.push(false);
        }
    }
    !states.is_empty() && states.iter().all(|on| *on)
}

fn names(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag || arg.strip_prefix(flag).is_some_and(|rest| rest.starts_with('=') && rest != "=false"))
}

impl Provisioned {
    fn server(&self) -> ServerConfig {
        ServerConfig::Stdio { command: self.command.into(), args: self.args.iter().map(|arg| arg.to_string()).collect(), env: Default::default() }
    }

    /// Every way `server` falls short of the row; empty when it is sound.
    pub(crate) fn problems(&self, server: &ServerConfig) -> Vec<Problem> {
        let ServerConfig::Stdio { command, args, .. } = server else { return vec![Problem::NotStdio] };
        let mut found = Vec::new();
        if !super::runnable(command) {
            found.push(Problem::Unrunnable);
        }
        found.extend(self.required.iter().filter(|flag| !enabled(args, flag)).map(|flag| Problem::Missing(*flag)));
        found.extend(self.forbidden.iter().filter(|flag| names(args, flag)).map(|flag| Problem::Forbidden(*flag)));
        found
    }
}

/// Seed the manifest entries of provisioned servers a project registers.
pub(crate) fn describe(tools: &mut std::collections::BTreeMap<String, Tool>) {
    for row in &PROVISIONED {
        let Some(tool) = tools.get_mut(row.name) else { continue };
        let granted = if tool.deny_mcp.is_empty() { row.agents } else { Access::None };
        tool.purpose = row.purpose.into();
        tool.access.worker = granted;
        tool.access.verifier = granted;
    }
}

pub(crate) struct Registered {
    pub name: &'static str,
    pub file: PathBuf,
}

/// Register each row's server for `project_root`: write it where the project's
/// proxy config is authoritative, and route its tools unless the allowlist
/// there already names the server. Changes nothing when both already hold.
pub(crate) fn provision(project_root: &Path, user_config: Option<&Path>) -> Result<Vec<Registered>> {
    let project = project_root.join(".cas").join("proxy.toml");
    let has_project = project.is_file();
    let Some(target) = has_project.then(|| project.clone()).or_else(|| user_config.map(Path::to_path_buf)) else { return Ok(Vec::new()) };
    let (merged, _) = Config::load_merged_with_sources_from(user_config, has_project.then_some(project.as_path()))?;
    let mut file = Config::load_from(&target)?;
    let mut registered = Vec::new();
    for row in &PROVISIONED {
        let mut changed = merged.servers.get(row.name).is_none_or(|server| !row.problems(server).is_empty());
        if changed {
            file.add_server(row.name.into(), row.server());
        }
        if !file.allowlist.iter().any(|route| route.server == row.name || route.server == "*") {
            file.allowlist.push(ExternalToolConfig { server: row.name.into(), tool: "*".into(), supervisor_only: false });
            changed = true;
        }
        if changed {
            registered.push(Registered { name: row.name, file: target.clone() });
        }
    }
    if !registered.is_empty() {
        file.save_to(&target).with_context(|| format!("registering servers in {}", target.display()))?;
    }
    Ok(registered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn registered(path: &Path) -> Config {
        Config::load_from(path).unwrap()
    }

    #[test]
    fn provision_registers_safely_repairs_a_broken_entry_and_is_idempotent() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let machine = home.path().join("config.toml");
        let row = &PROVISIONED[0];

        // No project proxy file: the machine file every project inherits gets the server and its route.
        let done = provision(project.path(), Some(&machine)).unwrap();
        assert_eq!(done.iter().map(|r| (r.name, r.file.clone())).collect::<Vec<_>>(), [(row.name, machine.clone())]);
        let config = registered(&machine);
        assert!(row.problems(&config.servers[row.name]).is_empty());
        assert_eq!(config.allowlist.iter().map(|r| (r.server.as_str(), r.tool.as_str())).collect::<Vec<_>>(), [(row.name, "*")]);
        let ServerConfig::Stdio { args, .. } = &config.servers[row.name] else { panic!("stdio") };
        assert!(enabled(args, "--headless") && enabled(args, "--isolated") && !names(args, "--autoConnect"));
        let before = std::fs::read(&machine).unwrap();
        assert!(provision(project.path(), Some(&machine)).unwrap().is_empty(), "second run registers nothing");
        assert_eq!(std::fs::read(&machine).unwrap(), before);

        // A project proxy file is authoritative: an entry that names both safety flags yet
        // ends with `--no-headless` is replaced in place and its own allowlist keeps the routes
        // it already had.
        let proxy = project.path().join(".cas/proxy.toml");
        write(
            &proxy,
            "allowlist = [\"violet.violet_read\"]\n\n[servers.chrome-devtools]\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"-y\", \"chrome-devtools-mcp@latest\", \"--headless\", \"--isolated\", \"--no-headless\"]\n",
        );
        let done = provision(project.path(), Some(&machine)).unwrap();
        assert_eq!(done.iter().map(|r| r.file.clone()).collect::<Vec<_>>(), [proxy.clone()]);
        let config = registered(&proxy);
        assert!(row.problems(&config.servers[row.name]).is_empty());
        let routes: Vec<_> = config.allowlist.iter().map(|r| (r.server.as_str(), r.tool.as_str())).collect();
        assert_eq!(routes, [("violet", "violet_read"), (row.name, "*")]);
        assert!(provision(project.path(), Some(&machine)).unwrap().is_empty());
    }

    #[test]
    fn a_sound_registration_with_curated_routes_is_left_as_written() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let proxy = project.path().join(".cas/proxy.toml");
        let sound = "allowlist = [\"chrome-devtools.take_snapshot\"]\n\n[servers.chrome-devtools]\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"chrome-devtools-mcp@latest\", \"--headless=true\", \"--isolated=true\", \"--channel=canary\"]\n";
        write(&proxy, sound);
        assert!(provision(project.path(), None).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&proxy).unwrap(), sound);
    }

    #[test]
    fn init_seeds_the_row_for_workers_and_verifiers_unless_a_deny_list_refuses_it() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join(".cas/config.toml"), "[factory]\n");
        let row = &PROVISIONED[0];
        for (denied, expected) in [("", Access::Read), ("worker_denied_mcp_tools = [\"mcp__chrome-devtools__*\"]\n", Access::None)] {
            let project = tempfile::tempdir().unwrap();
            write(&project.path().join(".cas/proxy.toml"), "");
            write(&project.path().join(".cas/config.toml"), &format!("[factory]\n{denied}"));
            provision(project.path(), None).unwrap();
            super::super::init(project.path(), Some(home.path()), None).unwrap();
            let manifest = crate::tools_manifest::ToolsManifest::load(&project.path().join(".cas")).unwrap().unwrap();
            let tool = &manifest.tools[row.name];
            assert_eq!(tool.purpose, row.purpose);
            assert_eq!((tool.access.supervisor, tool.access.worker, tool.access.verifier), (Access::Write, expected, expected));
        }
    }

    #[test]
    fn launch_rules_name_each_way_a_registration_breaks_them() {
        let stdio = |command: &str, args: &[&str]| ServerConfig::Stdio { command: command.into(), args: args.iter().map(|a| a.to_string()).collect(), env: Default::default() };
        let row = &PROVISIONED[0];
        assert!(row.problems(&stdio("npx", &["-y", "chrome-devtools-mcp@latest", "--headless", "--isolated"])).is_empty());
        assert_eq!(row.problems(&stdio("npx", &["chrome-devtools-mcp@latest"])), [Problem::Missing("--headless"), Problem::Missing("--isolated")]);
        assert_eq!(row.problems(&stdio("npx", &["--headless=false", "--isolated"])), [Problem::Missing("--headless")]);
        // The server reads only a literal `true` as on and honors the last argument naming a flag;
        // any disabling form is refused, even when a later argument turns the flag back on.
        let disabled: [(&[&str], &str); 8] = [
            (&["--headless", "--isolated", "--no-headless"], "--headless"),
            (&["--headless", "--isolated", "--no-isolated"], "--isolated"),
            (&["--headless", "--isolated", "--headless=false"], "--headless"),
            (&["--headless", "--isolated", "--isolated", "false"], "--isolated"),
            (&["--headless=TRUE", "--isolated"], "--headless"),
            (&["--headless", "--isolated=1"], "--isolated"),
            (&["--no-headless", "--headless", "--isolated"], "--headless"),
            (&["--headless", "--isolated=false", "--isolated"], "--isolated"),
        ];
        for (args, missing) in disabled {
            assert_eq!(row.problems(&stdio("npx", args)), [Problem::Missing(missing)], "{args:?}");
        }
        assert!(row.problems(&stdio("npx", &["--headless", "true", "--isolated=true"])).is_empty());
        assert_eq!(
            row.problems(&stdio("npx", &["--headless", "--isolated", "--autoConnect", "--user-data-dir=/home/me/profile"])),
            [Problem::Forbidden("--autoConnect"), Problem::Forbidden("--user-data-dir")]
        );
        assert!(row.problems(&stdio("npx", &["--headless", "--isolated", "--autoConnect=false"])).is_empty());
        assert_eq!(row.problems(&stdio("--help", &["--headless", "--isolated"])), [Problem::Unrunnable]);
        assert_eq!(row.problems(&ServerConfig::Http { url: "https://x.invalid/mcp".into(), auth: None, headers: Default::default(), oauth: false }), [Problem::NotStdio]);
    }
}
