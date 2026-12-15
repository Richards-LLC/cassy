//! `cas integrate doctor` (cas-b538): a read-only check that the project's
//! instruction files and factory config agree with what Cassy itself states
//! about tools. Each finding names its source; any finding exits non-zero.

use std::path::Path;

use cas_types::tool_contract::WORKER_TEST_RULE;

/// What a finding contradicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContradictionKind {
    /// A line recommends the Grep tool, which agents here do not have.
    GrepTool,
    /// CLAUDE.md carries a ToolSearch bootstrap list Cassy no longer generates.
    ToolSearchLists,
    /// A line gives workers a test rule other than [`WORKER_TEST_RULE`].
    WorkerTestRule,
    /// The user and project config layers deny workers different tools.
    DenyListDrift,
    /// A Neon project is recorded but workers are not denied Neon.
    NeonNotDenied,
    /// An MCP server on the removed list ([`super::removed_mcp::REMOVED`]) is registered with a harness.
    ForbiddenMcpRegistered,
    /// A proxy server's command is not something that can run (a URL scheme or a flag).
    MalformedProxyServer,
}

#[derive(Debug, Clone)]
pub struct Contradiction {
    pub kind: ContradictionKind,
    /// `file:line`, a file, or a config key.
    pub source: String,
    pub detail: String,
}

/// Check `project_root`'s CLAUDE.md, AGENTS.md and `.cas/config.toml`, and
/// the user layer at `user_cas_dir` when given.
pub fn check(project_root: &Path, user_cas_dir: Option<&Path>) -> Vec<Contradiction> {
    let mut found = Vec::new();
    let grep_tool = regex::Regex::new(r"\bGrep\b").expect("valid regex");
    let tool_search = regex::Regex::new(r#"ToolSearch\(query="([^"]*)""#).expect("valid regex");
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let Ok(text) = std::fs::read_to_string(project_root.join(name)) else { continue };
        for (index, line) in text.lines().enumerate() {
            let source = format!("{name}:{}", index + 1);
            if grep_tool.is_match(line) {
                found.push(Contradiction {
                    kind: ContradictionKind::GrepTool,
                    source: source.clone(),
                    detail: "recommends the Grep tool; say `grep`/`rg` through the Bash tool".into(),
                });
            }
            let lower = line.to_lowercase();
            if lower.contains("worker")
                && ["cargo nextest", "nextest run", "cargo check", "no branch ci"].iter().any(|shape| lower.contains(shape))
                && !line.contains(WORKER_TEST_RULE)
            {
                found.push(Contradiction {
                    kind: ContradictionKind::WorkerTestRule,
                    source,
                    detail: format!("gives workers another test rule; the rule is: {WORKER_TEST_RULE}"),
                });
            }
        }
        if name == "CLAUDE.md" {
            let stated: Vec<String> = tool_search.captures_iter(&text).map(|captures| captures[1].to_string()).collect();
            if !stated.is_empty() {
                found.push(Contradiction {
                    kind: ContradictionKind::ToolSearchLists,
                    source: name.into(),
                    detail: format!("ToolSearch lists {stated:?} are a bootstrap Cassy no longer generates; run `cas update`"),
                });
            }
        }
    }
    found.extend(check_factory(project_root, user_cas_dir));
    found
}

/// The factory-config findings alone: the user and project deny lists drift
/// apart, or a recorded Neon project is not denied to workers.
pub fn check_factory(project_root: &Path, user_cas_dir: Option<&Path>) -> Vec<Contradiction> {
    let mut found = Vec::new();
    let project = stored_factory(project_root.join(".cas").as_path());
    if let (Some(project), Some(user)) = (&project, user_cas_dir.filter(|dir| dir.join("config.toml").exists()).and_then(stored_factory)) {
        for (key, user_list, project_list) in [
            ("factory.worker_denied_clis", &user.worker_denied_clis, &project.worker_denied_clis),
            ("factory.worker_denied_mcp_tools", &user.worker_denied_mcp_tools, &project.worker_denied_mcp_tools),
        ] {
            if user_list != project_list {
                found.push(Contradiction {
                    kind: ContradictionKind::DenyListDrift,
                    source: key.into(),
                    detail: format!("user layer {user_list:?} vs project layer {project_list:?}"),
                });
            }
        }
    }
    if let Ok(binding) = crate::db_branch::project_binding(project_root) {
        let factory = project.unwrap_or_default();
        let denies_cli = factory.worker_denied_clis.iter().any(|cli| cli.trim().eq_ignore_ascii_case("neonctl"));
        let denies_mcp = factory.worker_denied_mcp_tools.iter().any(|pattern| pattern.to_lowercase().contains("neon"));
        if !(denies_cli && denies_mcp) {
            found.push(Contradiction {
                kind: ContradictionKind::NeonNotDenied,
                source: "factory.worker_denied_clis/worker_denied_mcp_tools".into(),
                detail: format!("Neon project {} is recorded but workers are not denied neonctl and Neon MCP tools", binding.project_id),
            });
        }
    }
    found
}

/// The config a `.cas` directory holds, read the way `Config::load` resolves
/// it (TOML, YAML-only keys merged in, else YAML, else defaults) but without
/// its YAML migration, merged save or rename: the doctor writes nothing.
/// `None` when the stored config does not parse.
fn stored_config(cas_dir: &Path) -> Option<crate::config::Config> {
    use crate::config::Config;
    let read = |name: &str| std::fs::read_to_string(cas_dir.join(name)).ok();
    Some(match (read("config.toml"), read("config.yaml")) {
        (Some(toml_text), yaml_text) => {
            let mut config: Config = toml::from_str(&toml_text).ok()?;
            if let Some(yaml) = yaml_text.and_then(|text| serde_yaml::from_str::<Config>(&text).ok()) {
                config.merge_missing(&yaml);
            }
            config
        }
        (None, Some(yaml_text)) => serde_yaml::from_str(&yaml_text).ok()?,
        (None, None) => Config::default(),
    })
}

fn stored_factory(cas_dir: &Path) -> Option<crate::config::FactoryConfig> {
    stored_config(cas_dir).map(|config| config.factory())
}

/// The CLI and MCP-tool deny lists the worker hook applies: the project's
/// `[factory]` section, else the user layer's, else the defaults.
pub(crate) fn effective_worker_denials(project_cas_dir: &Path, user_cas_dir: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let factory = stored_config(project_cas_dir)
        .and_then(|config| config.factory)
        .or_else(|| user_cas_dir.and_then(stored_config).and_then(|config| config.factory))
        .unwrap_or_default();
    (factory.worker_denied_clis, factory.worker_denied_mcp_tools)
}

/// CLI entry: print each contradiction; fail when there is any.
pub fn execute() -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    let project_root = crate::store::find_cas_root()
        .ok()
        .and_then(|root| root.parent().map(Path::to_path_buf))
        .unwrap_or(cwd);
    let user = dirs::home_dir().map(|home| home.join(".cas"));
    let found = check(&project_root, user.as_deref());
    if found.is_empty() {
        println!("No tool contradictions in {}.", project_root.display());
        return Ok(());
    }
    for contradiction in &found {
        println!("{}: {}", contradiction.source, contradiction.detail);
    }
    anyhow::bail!("{} tool contradiction(s) in {}", found.len(), project_root.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(found: &[Contradiction]) -> Vec<(ContradictionKind, String)> {
        found.iter().map(|c| (c.kind, c.source.clone())).collect()
    }

    /// Every file under `dir` with its bytes, so a run can be shown to write nothing.
    fn snapshot(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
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
    fn doctor_flags_planted_contradictions_and_passes_cassy_own_files() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let stale_query = r#"ToolSearch(query="select:mcp__cas__task,mcp__cas__memory,mcp__cas__search")"#;
        std::fs::write(root.join("CLAUDE.md"), format!("@AGENTS.md\n\nLoad with {stale_query}; use Grep for exact strings.\n")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "# Rules\n\n- Workers run `cargo nextest run -p <crate> --lib` before park.\n").unwrap();
        let user = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.join(".cas")).unwrap();
        std::fs::write(root.join(".cas/config.toml"), "[factory]\nworker_denied_clis = [\"gh\"]\nworker_denied_mcp_tools = [\"*vercel*\", \"mcp__github__*\"]\n").unwrap();
        std::fs::write(user.path().join("config.toml"), "[factory]\n").unwrap();
        // A stale YAML beside TOML is what `Config::load` merges, saves and renames.
        for cas_dir in [root.join(".cas"), user.path().to_path_buf()] {
            std::fs::write(cas_dir.join("config.yaml"), "theme:\n  variant: minions\n").unwrap();
        }
        std::fs::create_dir_all(root.join(".claude/skills/neon-database")).unwrap();
        std::fs::write(
            root.join(".claude/skills/neon-database/SKILL.md"),
            "# Neon\n\n<!-- keep neon-ids -->\n| | Value |\n|--|--|\n| **org_id** | `org-1` |\n| **projectId** | `proj-1` |\n| **databaseName** | `neondb` |\n| **production branchId** | `br-prod` (name: `main`) |\n<!-- /keep neon-ids -->\n",
        )
        .unwrap();

        let before = (snapshot(root), snapshot(user.path()));
        let found = check(root, Some(user.path()));
        assert_eq!((snapshot(root), snapshot(user.path())), before, "the doctor wrote to a config directory");
        assert_eq!(
            kinds(&found),
            [
                (ContradictionKind::GrepTool, "CLAUDE.md:3".to_string()),
                (ContradictionKind::ToolSearchLists, "CLAUDE.md".to_string()),
                (ContradictionKind::WorkerTestRule, "AGENTS.md:3".to_string()),
                (ContradictionKind::DenyListDrift, "factory.worker_denied_clis".to_string()),
                (ContradictionKind::DenyListDrift, "factory.worker_denied_mcp_tools".to_string()),
                (ContradictionKind::NeonNotDenied, "factory.worker_denied_clis/worker_denied_mcp_tools".to_string()),
            ],
            "{found:#?}"
        );

        // The files Cassy generates and this repository's own instructions agree.
        let fresh = tempfile::tempdir().unwrap();
        std::fs::write(fresh.path().join("CLAUDE.md"), crate::cli::init::build_cas_section()).unwrap();
        std::fs::write(fresh.path().join("AGENTS.md"), crate::cli::init::build_agents_section()).unwrap();
        assert!(check(fresh.path(), None).is_empty());
        let own = tempfile::tempdir().unwrap();
        std::fs::write(own.path().join("CLAUDE.md"), include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../CLAUDE.md"))).unwrap();
        std::fs::write(own.path().join("AGENTS.md"), include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../AGENTS.md"))).unwrap();
        let own = check(own.path(), None);
        assert!(own.is_empty(), "{own:#?}");
    }
}
