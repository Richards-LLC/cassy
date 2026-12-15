//! `cas tools init`: seed `.cas/tools.toml` from the configs agents already
//! read, and report where those configs contradict each other.
//!
//! Sources: `.mcp.json`, the project and user Codex config, the proxy config,
//! the `[factory]` worker deny lists and the files `cas integrate` writes.
//! The seed describes what those sources allow today; it never grants more.
//! A role no source says anything about (the verifier) starts at none, and
//! the operator raises access by hand. The manifest is the only file it seeds,
//! and only tools it does not already list are added; the one other write is
//! the proxy registration of the servers Cassy provisions for every project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;

use super::integrate::contradictions::{self, Contradiction, ContradictionKind};
use super::integrate::removed_mcp;
use crate::hooks::handlers::handlers_events::glob_matches;
use crate::tools_manifest::{Access, Level, MANIFEST_FILE, RoleAccess, Tool, ToolsManifest};

#[cfg(feature = "mcp-proxy")]
pub(crate) mod provisioned;

/// Cassy's own MCP server keys (Claude Code `cas`, Codex `cs`); the shared
/// tool contract governs those, not the manifest.
const CASSY_SERVERS: [&str; 2] = ["cas", "cs"];

const NEON_COPY_VIA: &str = "factory action=db_branch_create";

const HEADER: &str = "# Tools agents use here. `cas tools init` only adds tools this file lacks;\n# edit access by hand.\n\n";

#[derive(Subcommand, Debug, Clone)]
pub enum ToolsCommands {
    /// Seed .cas/tools.toml from .mcp.json, the Codex config, proxy.toml, the
    /// factory deny lists and `cas integrate` outputs, and print every place
    /// they contradict each other. Existing entries are left as written.
    /// Also registers the servers Cassy provisions for every project
    /// (chrome-devtools, headless and isolated) with the proxy.
    Init,
}

pub struct Seed {
    pub tools: BTreeMap<String, Tool>,
    pub contradictions: Vec<Contradiction>,
}

pub struct InitReport {
    pub added: Vec<String>,
    pub kept: usize,
    pub contradictions: Vec<Contradiction>,
}

#[derive(Default)]
struct ProxyFacts {
    /// Server name to its source file and, for a stdio server, its command.
    servers: BTreeMap<String, (String, Option<String>)>,
    read_only: BTreeSet<String>,
    supervisor_only: BTreeSet<String>,
}

#[cfg(feature = "mcp-proxy")]
fn proxy_facts(project_root: &Path, user_config: Option<&Path>) -> ProxyFacts {
    use cmcp_core::config::{Config, ServerConfig, WorkerAccess};
    let project = project_root.join(".cas").join("proxy.toml");
    let Ok((config, sources)) = Config::load_merged_with_sources_from(user_config, Some(project.as_path())) else {
        return ProxyFacts::default();
    };
    let mut facts = ProxyFacts::default();
    for (name, server) in &config.servers {
        let source = sources
            .get(name)
            .map(|path| path.strip_prefix(project_root).unwrap_or(path).display().to_string())
            .unwrap_or_default();
        let command = match server {
            ServerConfig::Stdio { command, .. } => Some(command.clone()),
            _ => None,
        };
        facts.servers.insert(name.clone(), (source, command));
        if matches!(config.worker_access.get(name), Some(WorkerAccess::ReadOnly)) {
            facts.read_only.insert(name.clone());
        }
        let routes: Vec<_> = config.allowlist.iter().filter(|route| route.server == *name || route.server == "*").collect();
        if !routes.is_empty() && routes.iter().all(|route| route.supervisor_only) {
            facts.supervisor_only.insert(name.clone());
        }
    }
    facts
}

#[cfg(not(feature = "mcp-proxy"))]
fn proxy_facts(_project_root: &Path, _user_config: Option<&Path>) -> ProxyFacts {
    ProxyFacts::default()
}

/// A command a proxy can start: not empty, not a flag, not a URL scheme.
fn runnable(command: &str) -> bool {
    let command = command.trim();
    !command.is_empty() && !command.starts_with('-') && !command.contains("://") && !matches!(command, "http" | "https")
}

fn mcp_json_servers(project_root: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(project_root.join(".mcp.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|document| document.get("mcpServers").and_then(serde_json::Value::as_object).map(|servers| servers.keys().cloned().collect()))
        .unwrap_or_default()
}

fn codex_servers(codex_dir: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(codex_dir.join("config.toml"))
        .ok()
        .and_then(|raw| toml::from_str::<toml::Table>(&raw).ok())
        .and_then(|document| document.get("mcp_servers").and_then(toml::Value::as_table).map(|servers| servers.keys().cloned().collect()))
        .unwrap_or_default()
}

/// The contradiction for a registered server on the removed list; such a server is never seeded.
fn removed_server(name: &str, source: String) -> Option<Contradiction> {
    removed_mcp::find(name).map(|removed| Contradiction { kind: ContradictionKind::ForbiddenMcpRegistered, source, detail: removed.detail() })
}

/// Build the manifest the sources describe and every contradiction among them.
/// `home` holds the user's `.cas` and `.codex`; `user_proxy_config` is the
/// user-level proxy file.
pub fn seed(project_root: &Path, home: Option<&Path>, user_proxy_config: Option<&Path>) -> Seed {
    let user_cas_dir = home.map(|home| home.join(".cas"));
    let mut contradictions = contradictions::check_factory(project_root, user_cas_dir.as_deref());
    let mut tools: BTreeMap<String, Tool> = BTreeMap::new();

    if let Ok(binding) = crate::db_branch::project_binding(project_root) {
        let neon = tools.entry("neon".into()).or_default();
        neon.purpose = format!("Postgres for this app: Neon project {}", binding.project_id);
        neon.paved = Some(format!("neonctl --project-id {} --output json", binding.project_id));
        neon.skill = Some("neon-database".into());
        neon.copy_via = Some(NEON_COPY_VIA.into());
    }
    if project_root.join(super::integrate::vercel::REL_CLAUDE_SKILL).exists() {
        let vercel = tools.entry("vercel".into()).or_default();
        vercel.purpose = "Deployments and environment for this app".into();
        vercel.skill = Some("vercel-deployments".into());
    }
    if project_root.join(super::integrate::github::CLAUDE_SKILL_REL).exists() {
        let github = tools.entry("github".into()).or_default();
        github.purpose = "Issues, pull requests and CI for this repository".into();
        github.paved = Some("gh".into());
        github.skill = Some("github-repo".into());
    }

    let mut registrations = vec![
        (".mcp.json#mcpServers".to_string(), mcp_json_servers(project_root)),
        (".codex/config.toml#mcp_servers".to_string(), codex_servers(&project_root.join(".codex"))),
    ];
    if let Some(home) = home {
        registrations.push((format!("{}#mcp_servers", home.join(".codex/config.toml").display()), codex_servers(&home.join(".codex"))));
    }
    for (label, names) in &registrations {
        for name in names.iter().filter(|name| !CASSY_SERVERS.contains(&name.as_str())) {
            if let Some(found) = removed_server(name, format!("{label}.{name}")) {
                contradictions.push(found);
                continue;
            }
            let tool = tools.entry(name.clone()).or_default();
            tool.surface = tool.surface.max(Level::Registered);
            if tool.purpose.is_empty() {
                tool.purpose = format!("MCP server `{name}` registered in {}", label.split('#').next().unwrap_or(label));
            }
        }
    }

    let proxy = proxy_facts(project_root, user_proxy_config);
    for (name, (source, command)) in &proxy.servers {
        if let Some(found) = removed_server(name, format!("{source}#servers.{name}")) {
            contradictions.push(found);
            continue;
        }
        let tool = tools.entry(name.clone()).or_default();
        tool.surface = tool.surface.max(Level::Proxied);
        if tool.purpose.is_empty() {
            tool.purpose = format!("MCP server `{name}` behind the Cassy proxy");
        }
        if let Some(command) = command.as_deref().filter(|command| !runnable(command)) {
            contradictions.push(Contradiction {
                kind: ContradictionKind::MalformedProxyServer,
                source: format!("{source}#servers.{name}"),
                detail: format!("command {command:?} cannot run; give the server's real command or URL"),
            });
        }
    }

    let (denied_clis, denied_mcp) = contradictions::effective_worker_denials(&project_root.join(".cas"), user_cas_dir.as_deref());
    for cli in denied_clis.iter().map(|cli| cli.trim()).filter(|cli| !cli.is_empty()) {
        let lower = cli.to_ascii_lowercase();
        let owner = tools.keys().find(|name| !name.is_empty() && lower.starts_with(&name.to_ascii_lowercase())).cloned().unwrap_or(lower);
        let tool = tools.entry(owner).or_default();
        if tool.purpose.is_empty() {
            tool.purpose = format!("`{cli}` CLI, denied to workers");
        }
        tool.deny_cli.push(cli.to_string());
    }
    for (name, tool) in tools.iter_mut() {
        let probe = format!("mcp__{name}__tool");
        tool.deny_mcp = denied_mcp
            .iter()
            .map(|pattern| pattern.trim())
            .filter(|pattern| !pattern.is_empty() && glob_matches(pattern, &probe))
            .map(str::to_string)
            .collect();
        let cli_open = (tool.paved.is_some() || tool.skill.is_some()) && tool.deny_cli.is_empty();
        let mcp_open = tool.surface >= Level::Proxied && tool.deny_mcp.is_empty() && !proxy.supervisor_only.contains(name);
        let mut worker = match (cli_open || mcp_open, proxy.read_only.contains(name)) {
            (false, _) => Access::None,
            (true, true) => Access::Read,
            (true, false) => Access::Write,
        };
        if worker == Access::None && tool.copy_via.is_some() {
            worker = Access::Copy;
        }
        tool.access = RoleAccess { supervisor: Access::Write, worker, verifier: Access::None, interactive: Access::Write };
    }
    #[cfg(feature = "mcp-proxy")]
    provisioned::describe(&mut tools);

    Seed { tools, contradictions }
}

/// Add the seeded tools `.cas/tools.toml` lacks and leave everything else in
/// it as written, so a second run changes nothing.
pub fn init(project_root: &Path, home: Option<&Path>, user_proxy_config: Option<&Path>) -> Result<InitReport> {
    let cas_dir = project_root.join(".cas");
    let present = ToolsManifest::load(&cas_dir)?;
    let Seed { tools, contradictions } = seed(project_root, home, user_proxy_config);
    let (kept, fresh): (BTreeMap<_, _>, BTreeMap<_, _>) = tools.into_iter().partition(|(name, _)| present.as_ref().is_some_and(|manifest| manifest.tools.contains_key(name)));
    let added: Vec<String> = fresh.keys().cloned().collect();
    if !fresh.is_empty() {
        let path = cas_dir.join(MANIFEST_FILE);
        let mut text = if present.is_some() {
            let mut existing = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            if !existing.ends_with('\n') {
                existing.push('\n');
            }
            existing.push('\n');
            existing
        } else {
            HEADER.to_string()
        };
        text.push_str(&toml::to_string(&ToolsManifest { tools: fresh }).context("rendering tools.toml")?);
        toml::from_str::<ToolsManifest>(&text).with_context(|| format!("{} cannot take new tables; add the missing tools by hand", path.display()))?;
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(InitReport { added, kept: kept.len(), contradictions })
}

/// The user-level proxy config path, when the proxy is built in.
pub(super) fn user_proxy_config() -> Option<PathBuf> {
    #[cfg(feature = "mcp-proxy")]
    {
        cmcp_core::config::Scope::User.config_path().ok()
    }
    #[cfg(not(feature = "mcp-proxy"))]
    {
        None
    }
}

pub fn execute(cmd: &ToolsCommands, cas_root: &Path) -> Result<()> {
    match cmd {
        ToolsCommands::Init => {
            let project_root = cas_root.parent().context("the Cassy store has no project directory")?;
            #[cfg(feature = "mcp-proxy")]
            for done in provisioned::provision(project_root, user_proxy_config().as_deref())? {
                println!("Registered {} in {}.", done.name, done.file.display());
            }
            let report = init(project_root, dirs::home_dir().as_deref(), user_proxy_config().as_deref())?;
            let file = format!(".cas/{MANIFEST_FILE}");
            if report.added.is_empty() {
                println!("{file} already lists all {} tools the sources describe.", report.kept);
            } else {
                println!("Added {} to {file} ({} already listed, left as written).", report.added.join(", "), report.kept);
            }
            if report.contradictions.is_empty() {
                println!("No contradictions between the tool sources.");
            } else {
                println!("{} contradiction(s):", report.contradictions.len());
                for contradiction in &report.contradictions {
                    println!("{}: {}", contradiction.source, contradiction.detail);
                }
            }
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "mcp-proxy"))]
mod tests {
    use super::*;

    const NEON_SKILL: &str = "# Neon\n\n<!-- keep neon-ids -->\n| | Value |\n|--|--|\n| **org_id** | `org-1` |\n| **projectId** | `proj-1` |\n| **databaseName** | `neondb` |\n| **production branchId** | `br-prod` (name: `main`) |\n<!-- /keep neon-ids -->\n";

    const PROXY: &str = r#"allowlist = ["exa.search", "sentry.list_issues", "supervisor:admin.reset"]

[servers.exa]
transport = "stdio"
command = "exa-mcp"

[servers.sentry]
transport = "http"
url = "https://mcp.sentry.dev/mcp"
worker_access = "read-only"

[servers.admin]
transport = "http"
url = "https://admin.example/mcp"
"#;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(&next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        files
    }

    #[test]
    fn init_seeds_every_source_once_and_writes_only_the_manifest() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = project.path();
        write(root, ".mcp.json", r#"{"mcpServers":{"cas":{"command":"cas"},"figma":{"command":"npx"}}}"#);
        write(
            root,
            ".codex/config.toml",
            "[mcp_servers.cs]\ncommand = \"cas\"\n\n[mcp_servers.figma]\ncommand = \"npx\"\n\n[mcp_servers.playwright]\ncommand = \"npx\"\n",
        );
        write(root, ".cas/proxy.toml", PROXY);
        write(root, ".claude/skills/neon-database/SKILL.md", NEON_SKILL);
        write(root, ".claude/skills/vercel-deployments/SKILL.md", "# Vercel\n");
        write(root, ".claude/skills/github-repo/SKILL.md", "# GitHub\n");

        let before = (snapshot(root), snapshot(home.path()));
        let report = init(root, Some(home.path()), None).unwrap();
        let mut after = snapshot(root);
        let manifest_path = root.join(".cas").join(MANIFEST_FILE);
        let text = String::from_utf8(after.remove(&manifest_path).expect("init wrote the manifest")).unwrap();
        assert_eq!((after, snapshot(home.path())), before, "init wrote a file other than the manifest");

        assert!(report.contradictions.is_empty(), "{:?}", report.contradictions.iter().map(|c| &c.source).collect::<Vec<_>>());
        let manifest = ToolsManifest::load(&root.join(".cas")).unwrap().unwrap();
        let seeded: Vec<_> = manifest.tools.iter().map(|(name, tool)| (name.as_str(), tool.surface, tool.access.worker)).collect();
        assert_eq!(
            seeded,
            [
                ("admin", Level::Proxied, Access::None),
                ("exa", Level::Proxied, Access::Write),
                ("figma", Level::Registered, Access::Write),
                ("github", Level::Cli, Access::Write),
                ("neon", Level::Cli, Access::Copy),
                ("playwright", Level::Registered, Access::Write),
                ("sentry", Level::Proxied, Access::Read),
                ("vercel", Level::Cli, Access::None),
            ]
        );
        assert_eq!(report.added, manifest.tools.keys().cloned().collect::<Vec<_>>());
        assert!(manifest.tools.values().all(|tool| tool.access.supervisor == Access::Write && tool.access.verifier == Access::None));
        assert_eq!(manifest.tools["github"].paved.as_deref(), Some("gh"));
        assert_eq!(manifest.tools["neon"].deny_cli, ["neonctl"]);
        assert_eq!(manifest.tools["neon"].copy_via.as_deref(), Some(NEON_COPY_VIA));

        // A hand edit stays as written, and a second run adds nothing.
        let edited = format!("{}# hand note\n", text.replace("worker = \"read\"", "worker = \"none\""));
        assert_ne!(edited, text);
        std::fs::write(&manifest_path, &edited).unwrap();
        let again = init(root, Some(home.path()), None).unwrap();
        assert!(again.added.is_empty());
        assert_eq!(again.kept, 8);
        assert_eq!(std::fs::read_to_string(&manifest_path).unwrap(), edited);
    }

    #[test]
    fn init_reports_every_planted_contradiction_by_kind_and_source() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = project.path();
        write(root, ".cas/config.toml", "[factory]\nworker_denied_clis = [\"gh\"]\nworker_denied_mcp_tools = [\"*vercel*\", \"mcp__github__*\"]\n");
        write(home.path(), ".cas/config.toml", "[factory]\n");
        write(root, ".mcp.json", r#"{"mcpServers":{"context7":{"command":"npx"},"neon":{"command":"npx"}}}"#);
        write(
            root,
            ".cas/proxy.toml",
            "[servers.canva]\ntransport = \"stdio\"\ncommand = \"https\"\n\n[servers.context7]\ntransport = \"http\"\nurl = \"https://mcp.context7.com/mcp\"\n",
        );
        write(root, ".claude/skills/neon-database/SKILL.md", NEON_SKILL);

        let report = init(root, Some(home.path()), None).unwrap();
        let found: Vec<_> = report.contradictions.iter().map(|c| (c.kind, c.source.as_str())).collect();
        assert_eq!(
            found,
            [
                (ContradictionKind::DenyListDrift, "factory.worker_denied_clis"),
                (ContradictionKind::DenyListDrift, "factory.worker_denied_mcp_tools"),
                (ContradictionKind::NeonNotDenied, "factory.worker_denied_clis/worker_denied_mcp_tools"),
                (ContradictionKind::ForbiddenMcpRegistered, ".mcp.json#mcpServers.context7"),
                (ContradictionKind::ForbiddenMcpRegistered, ".mcp.json#mcpServers.neon"),
                (ContradictionKind::MalformedProxyServer, ".cas/proxy.toml#servers.canva"),
                (ContradictionKind::ForbiddenMcpRegistered, ".cas/proxy.toml#servers.context7"),
            ]
        );
        let manifest = ToolsManifest::load(&root.join(".cas")).unwrap().unwrap();
        assert!(!manifest.tools.contains_key("context7"));
    }
}
