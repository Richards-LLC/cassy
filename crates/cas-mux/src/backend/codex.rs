use std::path::Path;

use super::{
    Backend, SupervisorLaunchConfig, WorkerLaunchConfig, finish_supervisor_config,
    finish_worker_config, push_plain_factory_session, sanitize_toml_arg,
};
use crate::error::Error;
use crate::harness::{CapabilityState, HarnessCapabilities};
use crate::pty::PtyConfig;
use crate::{Effort, Result};

pub(crate) static CODEX: Codex = Codex;

pub(crate) struct Codex;

impl Backend for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            supports_hooks: CapabilityState::Unknown,
            supports_subagents: CapabilityState::Unknown,
            supports_textbox_submit: false,
            requires_bracketed_paste_injection: true,
            tool_prefix: "mcp__cs__",
        }
    }

    fn runtime_capability_evidence(&self, config: &PtyConfig) -> Option<cas_pty::CodexCapabilityEvidence> {
        Some(cas_pty::detect_codex_capabilities(config))
    }

    fn effort_arg(&self, effort: Effort) -> &'static str {
        effort.as_str()
    }

    fn build_worker_config(&self, launch: WorkerLaunchConfig<'_>) -> PtyConfig {
        let mut config = PtyConfig::codex(
            launch.name,
            "worker",
            launch.cwd,
            launch.cas_root,
            Some(launch.supervisor_name),
            None,
            launch.model,
            launch.effort,
            launch.teams,
        );
        // cas-9cc3: pin this worker to the requested ChatGPT account. Omitted
        // config_dir keeps plain inheritance, exactly as before.
        config.apply_codex_home(launch.config_dir, launch.config_dir_source);
        finish_worker_config(
            &mut config,
            launch.supervisor_cli,
            launch.active_workers,
            launch.config_dir,
            launch.cas_root,
        );
        config.args.push("-c".to_string());
        config.args.push(format!(
            "mcp_servers.cs.env.CAS_FACTORY_SUPERVISOR_CLI=\"{}\"",
            launch.supervisor_cli.backend().name()
        ));
        // cas-8ec53 (GH #985): Codex starts its MCP servers with a restricted
        // environment, so the account dir finish_worker_config put in the pane
        // env never reached `cas serve`. Registration then recorded no
        // worker_account_dir, and worker_status printed "default/inherited"
        // for a worker pinned to another account. Forward the same value
        // explicitly, as for the other factory identity fields. A JSON string
        // literal is a valid TOML basic string for any path.
        if let Some(config_dir) = launch
            .config_dir
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            let value =
                serde_json::to_string(config_dir).expect("serializing a string cannot fail");
            config.args.push("-c".to_string());
            config.args.push(format!(
                "mcp_servers.cs.env.CAS_FACTORY_WORKER_ACCOUNT_DIR={value}"
            ));
        }
        disable_shadow_cas_servers(&mut config);
        for setting in [
            "skills.include_instructions=false",
            "features.apps=false",
            "features.plugins=false",
            "features.memories=false",
        ] {
            config.args.extend(["-c".to_string(), setting.to_string()]);
        }
        crate::gateway::apply(&mut config, launch.cas_root, launch.name);
        config
    }

    fn build_supervisor_config(&self, launch: SupervisorLaunchConfig<'_>) -> PtyConfig {
        let mut config = PtyConfig::codex(
            launch.name,
            "supervisor",
            launch.cwd,
            launch.cas_root,
            None,
            Some(launch.worker_cli.backend().name()),
            launch.model,
            launch.effort,
            launch.teams,
        );
        finish_supervisor_config(&mut config, self.name(), launch.worker_names);
        disable_shadow_cas_servers(&mut config);
        list_each_skill_once(&mut config);
        config
    }

    fn prepare_workdir(&self, cwd: &Path, config_dir: Option<&str>) -> Result<()> {
        // A per-worker CODEX_HOME is only installed in the child environment
        // below. Trust must therefore target that explicit home here, before
        // the CLI starts; consulting the daemon's own home leaves alternate
        // accounts at Codex's interactive hooks-review prompt. Resolve `~` as
        // the child's CODEX_HOME does, never against the daemon's cwd (cas-10af).
        let account_home = config_dir
            .filter(|dir| !dir.trim().is_empty())
            .map(|dir| std::path::PathBuf::from(cas_pty::expand_codex_home(dir)));
        // cas-9c16: Codex's trust hash follows the version of the `codex` this
        // worker will run, found on its own PATH. One lazily probed identity
        // serves both trust registration and readiness; a version that cannot
        // be read refuses the launch instead of guessing the legacy hash.
        let identity = cas_pty::CodexHookIdentity::for_worker();
        let trust = match account_home.as_deref() {
            Some(home) => {
                let config = home.join("config.toml");
                match cas_pty::ensure_project_trusted_in(&config, cwd)? {
                    cas_pty::CodexTrustOutcome::Added(_)
                    | cas_pty::CodexTrustOutcome::AlreadyPresent => {
                        cas_pty::ensure_cas_hooks_trusted_in(
                            &config,
                            &home.join("hooks.json"),
                            &identity,
                        )?;
                        Ok(())
                    }
                    cas_pty::CodexTrustOutcome::Skipped(reason) => Err(Error::pty(format!(
                        "refusing to launch Codex before its project trust is verified: {reason}"
                    ))),
                }
            }
            None => match cas_pty::ensure_project_trusted(cwd)? {
                cas_pty::CodexTrustOutcome::Added(_)
                | cas_pty::CodexTrustOutcome::AlreadyPresent => Ok(()),
                cas_pty::CodexTrustOutcome::Skipped(reason) => Err(Error::pty(format!(
                    "refusing to launch Codex before its project trust is verified: {reason}"
                ))),
            },
        };
        trust?;
        if let Some(home) = account_home.or_else(cas_pty::codex_home) {
            let config = home.join("config.toml");
            cas_pty::prepare_cas_user_hooks_in(&config, &home.join("hooks.json"), &identity)?;
            // Codex 0.162 loads a linked worktree's hooks from its main
            // checkout; trust every file a supported version may load.
            cas_pty::prepare_codex_project_hooks_in(&config, cwd, &identity)?;
            // cas-d0fe: verify, read-only, that Codex will start without
            // parking on its "Hooks need review" prompt. Only the directory and
            // CAS's own handlers are launch requirements; any other hook is
            // reported for operator review and never trusted here.
            let readiness = cas_pty::codex_launch_readiness(&config, &home, cwd, &identity)?;
            for hook in readiness.foreign_needing_review() {
                tracing::warn!(
                    key = %hook.key,
                    trust = ?hook.trust,
                    "Codex hook not owned by CAS needs operator review in /hooks"
                );
            }
            let blocking = readiness.blocking();
            if !blocking.is_empty() {
                return Err(Error::pty(format!(
                    "refusing to launch Codex: its trust is not ready and it would park on \
                     \"Hooks need review\": {}",
                    blocking.join("; ")
                )));
            }
        }
        Ok(())
    }

    fn push_factory_session(&self, config: &mut PtyConfig, session: &str) {
        push_plain_factory_session(config, session);
        let session = sanitize_toml_arg(session);
        config.args.push("-c".to_string());
        config.args.push(format!(
            "mcp_servers.cs.env.CAS_FACTORY_SESSION=\"{session}\""
        ));
    }

    fn turn_cancel_bytes(&self) -> &'static [u8] {
        &[0x1b]
    }
}

/// Canonical Codex key for the Cassy MCP server. Spawns inject it and
/// `cas init`/`cas update` write it, so every layer merges into one server
/// whose tools carry the `mcp__cs__` prefix.
const CANONICAL_CAS_SERVER_KEY: &str = "cs";

/// Disable every Cassy MCP server that Codex would load under a key other
/// than `cs` (cas-8a20).
///
/// Codex merges `[mcp_servers.*]` from the effective `CODEX_HOME` config and
/// each project `.codex/config.toml` layer, then adds the spawn-injected `cs`
/// overrides. A user-level `[mcp_servers.cas]` (the historical `cas update`
/// key) or a project `cas` entry therefore started a second `cas serve` per
/// Codex agent, doubling SQLite writers across the fleet.
///
/// The override replaces the whole entry with a complete, disabled stdio
/// definition. Codex 0.162 refuses to boot on `mcp_servers.<k>.enabled=false`
/// when `<k>` is absent from every loaded layer ("invalid transport"), while
/// the complete inline table is valid either way. Scanning every cwd
/// ancestor is therefore safe even when Codex stops at the project root.
fn disable_shadow_cas_servers(config: &mut PtyConfig) {
    for key in shadow_cas_server_keys(&codex_config_layer_paths(config)) {
        config.args.push("-c".to_string());
        config.args.push(disabled_cas_server_override(&key));
    }
}

fn disabled_cas_server_override(key: &str) -> String {
    const DISABLED: &str = "{ command = \"cas\", args = [\"serve\"], enabled = false }";
    // Codex splits override paths on dots and keeps quote characters
    // literally, so an unsafe key is addressed through the parent table.
    if !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        format!("mcp_servers.{key}={DISABLED}")
    } else {
        let quoted = toml::Value::String(key.to_string());
        format!("mcp_servers={{ {quoted} = {DISABLED} }}")
    }
}

/// Config files Codex may load for this pane: the effective user config
/// (pane `CODEX_HOME`, else inherited `CODEX_HOME`, else `$HOME/.codex`) and
/// `.codex/config.toml` in the launch cwd and each of its ancestors.
fn codex_config_layer_paths(config: &PtyConfig) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = pane_codex_home(config) {
        paths.push(home.join("config.toml"));
    }
    if let Some(cwd) = config.cwd.as_deref() {
        paths.extend(cwd.ancestors().map(|dir| dir.join(".codex/config.toml")));
    }
    paths
}

/// A path variable as the pane's Codex will see it.
fn pane_env_path(config: &PtyConfig, key: &str) -> Option<std::path::PathBuf> {
    config
        .env
        .iter()
        .rev()
        .find_map(|(name, value)| (name == key).then(|| std::path::PathBuf::from(value)))
        .or_else(|| {
            (!config.env_remove.iter().any(|name| name == key))
                .then(|| std::env::var_os(key).map(std::path::PathBuf::from))
                .flatten()
        })
        .filter(|path| !path.as_os_str().is_empty())
}

fn pane_codex_home(config: &PtyConfig) -> Option<std::path::PathBuf> {
    pane_env_path(config, "CODEX_HOME")
        .or_else(|| pane_env_path(config, "HOME").map(|home| home.join(".codex")))
        .or_else(cas_pty::codex_home)
}

/// Codex 0.176 and later lists skills without descriptions unless told
/// otherwise, and lists every installed copy of a skill. Turn descriptions on
/// and disable the repeats, which would otherwise use up the listing budget
/// and cut every description short.
fn list_each_skill_once(config: &mut PtyConfig) {
    let mut seen = std::collections::BTreeSet::new();
    let mut kept = std::collections::BTreeSet::new();
    let mut repeats = Vec::new();
    for root in codex_skill_roots(config) {
        let mut names = super::skill_catalog::skill_names(&root);
        names.sort();
        for name in names {
            let Ok(file) = root.join(&name).join("SKILL.md").canonicalize() else {
                continue;
            };
            // Two roots can reach one file through a symlink; disabling it
            // would remove the copy being kept.
            if kept.contains(&file) {
                continue;
            }
            if seen.insert(name) {
                kept.insert(file);
            } else if let Some(file) = file.to_str() {
                let path = serde_json::to_string(file).expect("serializing a string cannot fail");
                repeats.push(format!("{{path={path},enabled=false}}"));
            }
        }
    }
    config.args.extend([
        "-c".to_string(),
        "features.omit_skill_descriptions=false".to_string(),
    ]);
    if !repeats.is_empty() {
        config.args.extend([
            "-c".to_string(),
            format!("skills.config=[{}]", repeats.join(",")),
        ]);
    }
}

/// Skill folders Codex loads for this pane, preferred copy first: `.codex`
/// copies are written for Codex, project `.agents` copies for Antigravity.
/// Project folders run from the cwd up to the repository root and no further,
/// so a folder Codex never loads cannot displace one it does.
fn codex_skill_roots(config: &PtyConfig) -> Vec<std::path::PathBuf> {
    let project: Vec<&Path> = config.cwd.as_deref().map_or_else(Vec::new, |cwd| {
        let depth = cwd.ancestors().position(|dir| dir.join(".git").exists());
        cwd.ancestors().take(depth.unwrap_or(0) + 1).collect()
    });
    let mut roots: Vec<_> = project.iter().map(|dir| dir.join(".codex/skills")).collect();
    roots.extend(pane_codex_home(config).map(|home| home.join("skills")));
    roots.extend(pane_env_path(config, "HOME").map(|home| home.join(".agents/skills")));
    roots.extend(project.iter().map(|dir| dir.join(".agents/skills")));
    roots
}

/// Keys of enabled Cassy servers (`command` basename `cas`, first arg
/// `serve`) other than the canonical `cs`, across the given config files.
/// Missing, unreadable or invalid files contribute nothing; Codex itself
/// reports an invalid config at launch.
fn shadow_cas_server_keys(paths: &[std::path::PathBuf]) -> std::collections::BTreeSet<String> {
    let mut keys = std::collections::BTreeSet::new();
    for path in paths {
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(document) = toml::from_str::<toml::Value>(&contents) else {
            continue;
        };
        let Some(servers) = document.get("mcp_servers").and_then(toml::Value::as_table) else {
            continue;
        };
        for (key, entry) in servers {
            if key != CANONICAL_CAS_SERVER_KEY && is_enabled_cas_server(entry) {
                keys.insert(key.clone());
            }
        }
    }
    keys
}

fn is_enabled_cas_server(entry: &toml::Value) -> bool {
    let is_cas_command = entry
        .get("command")
        .and_then(toml::Value::as_str)
        .and_then(|command| Path::new(command).file_name())
        .is_some_and(|name| name == "cas" || name == "cas.exe");
    let serves = entry
        .get("args")
        .and_then(toml::Value::as_array)
        .and_then(|args| args.first())
        .and_then(toml::Value::as_str)
        == Some("serve");
    let enabled = entry.get("enabled").and_then(toml::Value::as_bool) != Some(false);
    is_cas_command && serves && enabled
}

#[cfg(test)]
mod tests {
    use super::{Backend, CODEX};

    fn launch(config_dir: Option<&str>) -> crate::pty::PtyConfig {
        CODEX.build_worker_config(super::WorkerLaunchConfig {
            name: "codex-alt-worker",
            cwd: std::env::temp_dir(),
            cas_root: None,
            supervisor_name: "supervisor",
            supervisor_cli: crate::harness::SupervisorCli::Claude,
            model: None,
            effort: None,
            config_dir,
            config_dir_source: config_dir.map(|_| "explicit"),
            secure_storage_dir: None,
            teams: None,
            active_workers: None,
        })
    }

    /// cas-8ec53 (GH #985): a Codex worker spawned with `config_dir` must
    /// carry that account into its `cs` MCP server, which does not inherit
    /// the pane env, so registration records it and worker_status shows it.
    #[test]
    fn codex_worker_forwards_its_account_dir_to_the_cas_mcp_server_cas_8ec53() {
        let config = launch(Some("~/.codex-alt"));
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_WORKER_ACCOUNT_DIR=\"~/.codex-alt\""),
            "{all_args}"
        );
        assert!(
            config
                .env
                .iter()
                .any(|(key, value)| key == "CAS_FACTORY_WORKER_ACCOUNT_DIR"
                    && value == "~/.codex-alt"),
            "the pane env keeps the same value: {:?}",
            config.env
        );

        let inherited = launch(None).args.join(" ");
        assert!(
            !inherited.contains("CAS_FACTORY_WORKER_ACCOUNT_DIR"),
            "an inherited account stays unset: {inherited}"
        );
    }

    fn launch_in(cwd: std::path::PathBuf, config_dir: &str) -> crate::pty::PtyConfig {
        CODEX.build_worker_config(super::WorkerLaunchConfig {
            name: "codex-dedupe-worker",
            cwd,
            cas_root: None,
            supervisor_name: "supervisor",
            supervisor_cli: crate::harness::SupervisorCli::Claude,
            model: None,
            effort: None,
            config_dir: Some(config_dir),
            config_dir_source: Some("explicit"),
            secure_storage_dir: None,
            teams: None,
            active_workers: None,
        })
    }

    fn disable_arg(key: &str) -> String {
        format!("mcp_servers.{key}={{ command = \"cas\", args = [\"serve\"], enabled = false }}")
    }

    /// cas-8a20: a Codex worker loads every `[mcp_servers.*]` layer plus the
    /// spawn-injected `cs` server. A user-level `[mcp_servers.cas]` (the
    /// historical `cas update` key) or any other Cassy entry under a key other
    /// than `cs` started a second `cas serve` per worker, doubling SQLite
    /// write contention. The launch must disable every shadow Cassy server so
    /// exactly one (`cs`) runs, while leaving non-Cassy servers untouched.
    #[test]
    fn codex_worker_disables_shadow_cas_servers_cas_8a20() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex-home");
        let worktree = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(worktree.join(".codex")).unwrap();
        std::fs::create_dir_all(worktree.join(".git")).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[mcp_servers.cas]\ncommand = \"cas\"\nargs = [\"serve\"]\n\n\
             [mcp_servers.cas.env]\nCAS_CODEX_FALLBACK_SESSION = \"1\"\n\n\
             [mcp_servers.context7]\nurl = \"https://mcp.context7.com/mcp\"\n\n\
             [mcp_servers.already_off]\ncommand = \"cas\"\nargs = [\"serve\"]\nenabled = false\n",
        )
        .unwrap();
        std::fs::write(
            worktree.join(".codex/config.toml"),
            "[mcp_servers.cs]\ncommand = \"cas\"\nargs = [\"serve\"]\n\n\
             [mcp_servers.legacy]\ncommand = \"/usr/local/bin/cas\"\nargs = [\"serve\"]\n\n\
             [mcp_servers.\"dotted.cas\"]\ncommand = \"cas\"\nargs = [\"serve\"]\n\n\
             [mcp_servers.neon]\ncommand = \"npx\"\nargs = [\"-y\", \"neon\"]\n",
        )
        .unwrap();

        let config = launch_in(worktree.clone(), home.to_str().unwrap());
        let args = &config.args;

        for key in ["cas", "legacy"] {
            let expected = disable_arg(key);
            assert!(
                args.windows(2).any(|pair| pair[0] == "-c" && pair[1] == expected),
                "shadow Cassy server `{key}` must be disabled with `{expected}`: {args:?}"
            );
        }
        let dotted = "mcp_servers={ \"dotted.cas\" = { command = \"cas\", args = [\"serve\"], enabled = false } }";
        assert!(
            args.windows(2).any(|pair| pair[0] == "-c" && pair[1] == dotted),
            "a dotted shadow key is addressed through the parent table: {args:?}"
        );
        for key in ["cs", "context7", "neon", "already_off"] {
            assert!(
                !args.iter().any(|arg| arg.starts_with(&format!("mcp_servers.{key}="))
                    || arg.starts_with(&format!("mcp_servers.{key}.enabled"))),
                "`{key}` must not be disabled: {args:?}"
            );
        }
        assert!(
            args.iter().any(|arg| arg == "mcp_servers.cs.command=\"cas\""),
            "the single canonical `cs` server stays injected: {args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg.starts_with("skills.config=")
                || arg.starts_with("features.omit_skill_descriptions=")),
            "a worker gets no skill list: {args:?}"
        );

        // A supervisor keeps one copy of each skill, with its description.
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CODEX_HOME", &home);
        let root = root.path().canonicalize().unwrap();
        for skill in [
            "project/.codex/skills/shared",
            "codex-home/skills/shared",
            "codex-home/skills/personal",
            "project/.agents/skills/shared",
            "project/.agents/skills/agents-only",
        ] {
            std::fs::create_dir_all(root.join(skill)).unwrap();
            std::fs::write(root.join(skill).join("SKILL.md"), "x").unwrap();
        }
        let supervisor = CODEX.build_supervisor_config(super::SupervisorLaunchConfig {
            name: "supervisor",
            cwd: worktree.join("nested"),
            cas_root: None,
            worker_cli: crate::harness::SupervisorCli::Codex,
            worker_names: &[],
            model: None,
            effort: None,
            teams: None,
        });
        let off = |skill: &str| format!("{{path={:?},enabled=false}}", root.join(skill).join("SKILL.md"));
        let repeats = format!(
            "skills.config=[{},{}]",
            off("codex-home/skills/shared"),
            off("project/.agents/skills/shared")
        );
        for setting in ["features.omit_skill_descriptions=false", repeats.as_str()] {
            assert!(
                supervisor.args.windows(2).any(|pair| pair == ["-c", setting]),
                "missing `{setting}`: {:?}",
                supervisor.args
            );
        }
    }

    /// cas-8a20: a project with no `.codex/config.toml` and a user config
    /// without any Cassy entry still gets the injected `cs` server and no
    /// disable overrides at all.
    #[test]
    fn codex_worker_without_project_config_keeps_injected_cs_cas_8a20() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex-home");
        let worktree = root.path().join("bare-project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(worktree.join(".git")).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[mcp_servers.context7]\nurl = \"https://mcp.context7.com/mcp\"\n",
        )
        .unwrap();

        let config = launch_in(worktree, home.to_str().unwrap());
        let all_args = config.args.join(" ");
        assert!(all_args.contains("mcp_servers.cs.command=\"cas\""), "{all_args}");
        assert!(all_args.contains("mcp_servers.cs.args=[\"serve\"]"), "{all_args}");
        assert!(!all_args.contains("enabled = false"), "{all_args}");
    }

    #[test]
    fn alternate_codex_home_trusts_project_and_home_hook_paths() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = std::env::temp_dir().join(format!(
            "cas-mux-alt-codex-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let worktree = root.join("worktree");
        let home = root.join("alt-home");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("hooks.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"CAS_HOOK_HARNESS=codex cas hook PreToolUse","timeout":3}]}],"PostToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"cas hook PostToolUse"}]}],"UserPromptSubmit":[{"hooks":[{"type":"command","command":"operator audit","timeout":5}]}]}}"#,
        )
        .unwrap();

        std::fs::create_dir_all(worktree.join(".codex")).unwrap();
        std::fs::copy(home.join("hooks.json"), worktree.join(".codex/hooks.json")).unwrap();

        CODEX
            .prepare_workdir(&worktree, Some(home.to_str().unwrap()))
            .unwrap();

        let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(config.contains("trust_level = \"trusted\""));
        let hooks = home.join("hooks.json").to_string_lossy().to_string();
        assert!(config.contains(&hooks));
        assert!(config.contains(":pre_tool_use:0:0"));
        assert!(config.contains(":post_tool_use:0:0"));
        let user_hooks: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join("hooks.json")).unwrap()
        ).unwrap();
        assert_eq!(user_hooks["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "operator audit");
        assert_eq!(user_hooks["hooks"]["UserPromptSubmit"][1]["hooks"][0]["command"], "CAS_HOOK_HARNESS=codex cas hook UserPromptSubmit");
        assert!(config.contains(":user_prompt_submit:1:0"));
        assert!(!config.contains(":user_prompt_submit:0:0"), "never approve an operator hook");
        let identity = cas_pty::CodexHookIdentity::known(cas_pty::CodexHookHashing::Legacy);
        let readiness = cas_pty::codex_launch_readiness(&home.join("config.toml"), &home, &worktree, &identity).unwrap();
        assert!(readiness.hooks.iter().filter(|hook| hook.cas_owned).all(|hook| hook.trust == cas_pty::CodexHookTrust::Trusted));
        assert_eq!(readiness.foreign_needing_review().len(), 2);
        let project_hooks: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(worktree.join(".codex/hooks.json")).unwrap()
        ).unwrap();
        assert_eq!(project_hooks["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1, "project hooks must not acquire another lifecycle handler");
        let hooks_before = std::fs::read(home.join("hooks.json")).unwrap();
        env.set("CODEX_HOME", &home);
        CODEX.prepare_workdir(&worktree, None).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("config.toml")).unwrap(), config);
        assert_eq!(std::fs::read(home.join("hooks.json")).unwrap(), hooks_before);
        for hooks in [home.join("hooks.json"), worktree.join(".codex/hooks.json")] {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(hooks).unwrap()).unwrap();
            assert_eq!(
                value["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"],
                cas_pty::CODEX_PRE_TOOL_TIMEOUT_SECS
            );
        }
        assert!(
            config.contains(
                &worktree
                    .join(".codex/hooks.json")
                    .to_string_lossy()
                    .to_string()
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tilde_account_home_is_prepared_under_home_never_cwd_cas_10af() {
        // cas-10af: config_dir "~/.codex-…" was joined unexpanded, so trust
        // landed in `<daemon cwd>/~/…` and the absent hooks.json there failed
        // the launch with a bare JSON EOF.
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let account = home.join(".codex-alt");
        let worktree = home.join("worktree");
        let daemon_cwd = home.join("daemon-cwd");
        for dir in [&account, &worktree.join(".codex"), &daemon_cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let hooks = r#"{"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"CAS_HOOK_HARNESS=codex cas hook PreToolUse","timeout":3}]}],"PostToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"cas hook PostToolUse"}]}]}}"#;
        std::fs::write(account.join("hooks.json"), hooks).unwrap();
        std::fs::write(worktree.join(".codex/hooks.json"), hooks).unwrap();
        env.set_current_dir(&daemon_cwd);

        CODEX
            .prepare_workdir(&worktree, Some("~/.codex-alt"))
            .unwrap();

        let config = std::fs::read_to_string(account.join("config.toml")).unwrap();
        assert!(config.contains(&worktree.display().to_string()), "{config}");
        assert!(!daemon_cwd.join("~").exists());
    }
}
