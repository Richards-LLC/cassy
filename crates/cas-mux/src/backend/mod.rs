//! Interactive CLI backend adapters.

mod agy;
mod claude;
mod codex;
mod grok;
mod opencode;
mod skill_catalog;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::harness::{HarnessCapabilities, SupervisorCli};
use crate::pty::{PROTECTED_OPERATOR_ENV, PtyConfig, TeamsSpawnConfig};
use crate::{Effort, Result};

pub(crate) use agy::AGY;
pub(crate) use claude::CLAUDE;
pub(crate) use codex::CODEX;
pub(crate) use grok::GROK;
pub(crate) use opencode::OPENCODE;

/// Inputs needed to build one worker CLI process.
pub struct WorkerLaunchConfig<'a> {
    pub name: &'a str,
    pub cwd: PathBuf,
    pub cas_root: Option<&'a PathBuf>,
    pub supervisor_name: &'a str,
    pub supervisor_cli: SupervisorCli,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub config_dir: Option<&'a str>,
    pub config_dir_source: Option<&'a str>,
    /// Independent requester secure-storage selector. The outer `Option`
    /// distinguishes legacy derivation from a captured selector; the inner
    /// `Option` preserves unset versus an explicitly empty value.
    pub secure_storage_dir: Option<Option<&'a str>>,
    pub teams: Option<&'a TeamsSpawnConfig>,
    pub active_workers: Option<usize>,
}

/// Inputs needed to build one supervisor CLI process.
pub struct SupervisorLaunchConfig<'a> {
    pub name: &'a str,
    pub cwd: PathBuf,
    pub cas_root: Option<&'a PathBuf>,
    pub worker_cli: SupervisorCli,
    pub worker_names: &'a [String],
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub teams: Option<&'a TeamsSpawnConfig>,
}

/// Long enough that a TUI reads a lone Esc as a key, not as the start of a sequence.
pub(crate) const TURN_CANCEL_GAP: std::time::Duration = std::time::Duration::from_millis(50);

/// All behavior that varies between interactive CLI backends.
///
/// To add a fourth backend, add `backend/<name>.rs` with one [`Backend`]
/// implementation, register its module/static and `SupervisorCli` selector arm
/// in `backend/mod.rs`, then add the enum variant plus its parse arm in
/// `harness.rs`. Shared spawn, injection, and interrupt code needs no new
/// backend-specific branches.
pub trait Backend: Sync {
    /// Stable CLI name used in argv, environment metadata, and serialization.
    fn name(&self) -> &'static str;

    fn capabilities(&self) -> HarnessCapabilities;

    /// Contextual optional-feature evidence, collected only on a real launch.
    fn runtime_capability_evidence(&self, _config: &PtyConfig) -> Option<cas_pty::CodexCapabilityEvidence> {
        None
    }

    /// Map a shared effort level to this CLI's accepted value spelling.
    fn effort_arg(&self, effort: Effort) -> &'static str;

    fn build_worker_config(&self, launch: WorkerLaunchConfig<'_>) -> PtyConfig;

    fn build_supervisor_config(&self, launch: SupervisorLaunchConfig<'_>) -> PtyConfig;

    /// Complete any backend-specific launch precondition before spawning.
    fn prepare_workdir(&self, _cwd: &Path, _config_dir: Option<&str>) -> Result<()> {
        Ok(())
    }

    /// Check a finished launch against the installed CLI, and settle whatever
    /// only that CLI can answer. An error refuses the launch.
    fn settle_launch(&self, _config: &mut PtyConfig) -> Result<()> {
        Ok(())
    }

    /// Prepare any on-disk half of a worker's role-scoped skill listing.
    fn prepare_worker_catalog(&self, _cwd: &Path) {}

    /// Inject a factory-session identifier into the CLI and its MCP child.
    fn push_factory_session(&self, config: &mut PtyConfig, session: &str) {
        push_plain_factory_session(config, session);
    }

    /// Bytes that cancel the current in-flight turn for this CLI.
    fn turn_cancel_bytes(&self) -> &'static [u8];

    /// Submit a verified operator message while the harness has an active tool.
    fn submit_during_tool(&self) -> &'static [u8] { b"\r" }

    /// Keys that finish the cancel, each sent [`TURN_CANCEL_GAP`] after the last.
    fn turn_cancel_follow_up(&self) -> &'static [&'static [u8]] {
        &[]
    }

    /// Keys that empty the composer, sent ahead of every injected prompt.
    fn composer_clear_bytes(&self) -> &'static [u8] {
        &[]
    }

    /// What the screen shows once `kind`'s prompt would run under its own role.
    /// `None` when any output will do.
    fn ready_marker(&self, _kind: &crate::PaneKind) -> Option<&'static str> {
        None
    }

    /// Whether this backend exposes the `events.jsonl` turn-completion stream.
    fn has_turn_event_stream(&self) -> bool {
        false
    }
}

impl SupervisorCli {
    /// Resolve this serialized selector to its backend implementation.
    pub fn backend(self) -> &'static dyn Backend {
        match self {
            Self::Claude => &CLAUDE,
            Self::Codex => &CODEX,
            Self::Grok => &GROK,
            Self::OpenCode => &OPENCODE,
            Self::Agy => &AGY,
        }
    }
}

fn worker_scratch_target(cwd: &Path) -> Option<PathBuf> {
    let cas_dir = cas_types::factory_scratch::managed_worktree_store(cwd)?;
    let root = std::fs::read_to_string(cas_dir.join("config.toml")).ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|document| cas_types::factory_scratch::parse_scratch_root(
            document.get("factory")?.get("scratch_root")?.as_str()));
    let target = cas_types::factory_scratch::worker_target_dir(root.as_deref(), cwd);
    (target != cwd.join("target")).then_some(target)
}

fn push_worker_target_env(config: &mut PtyConfig) {
    if let Some(target) = config.cwd.as_deref().and_then(worker_scratch_target) {
        config.env.retain(|(name, _)| name != "CARGO_TARGET_DIR");
        config
            .env
            .push(("CARGO_TARGET_DIR".to_string(), target.to_string_lossy().into_owned()));
    }
}

/// Export the worker's port range (cas-1163). A claim failure leaves the worker
/// without a range; it still spawns, and `server_start` stays advisory for it.
fn push_worker_port_env(config: &mut PtyConfig, cas_root: Option<&PathBuf>) {
    let Some(cas_root) = cas_root else { return };
    let Some(worker) = config.env.iter().rev().find_map(|(key, value)| (key == "CAS_AGENT_NAME").then_some(value.clone())) else {
        return;
    };
    match crate::port_slots::claim(cas_root, &worker, config.cwd.as_deref()) {
        Ok(slot) => config.env.extend([
            (crate::port_slots::BASE_ENV.to_string(), slot.base().to_string()),
            (crate::port_slots::COUNT_ENV.to_string(), crate::port_slots::RANGE_SIZE.to_string()),
        ]),
        Err(error) => tracing::warn!(worker, %error, "worker port range not assigned"),
    }
}

// gate-audit[forward]: H-43/H-45 Projects denied credential policy into worker launch state; spawn preflight owns the coded refusal.
pub(super) fn finish_worker_config(
    config: &mut PtyConfig,
    supervisor_cli: SupervisorCli,
    active_workers: Option<usize>,
    account_dir: Option<&str>,
    cas_root: Option<&PathBuf>,
) {
    config.apply_worker_build_concurrency(active_workers);
    push_worker_target_env(config);
    push_worker_port_env(config, cas_root);
    config.env.push((
        "CAS_FACTORY_SUPERVISOR_CLI".to_string(),
        supervisor_cli.backend().name().to_string(),
    ));
    if let Some(account_dir) = account_dir {
        config.env.push((
            "CAS_FACTORY_WORKER_ACCOUNT_DIR".to_string(),
            account_dir.to_string(),
        ));
    }
    let policy = match crate::worker_resources::load_worker_policy(cas_root.map(PathBuf::as_path)) {
        Ok(policy) => policy,
        Err(_) => {
            config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(), "Worker resource policy could not be loaded; fix [factory] supervisor_only_mcp/supervisor_only_env before spawning".into()));
            config.apply_worker_credential_policy();
            return;
        }
    };
    let project_grants = project_proxy_credential_names(cas_root, &policy);
    let proxy_environment = proxy_credential_environment(cas_root, &policy, config);
    config
        .env
        .extend(proxy_environment.into_iter().filter(|(name, _)| {
            !PROTECTED_OPERATOR_ENV.contains(&name.as_str()) || project_grants.contains(name)
        }));
    for name in &project_grants {
        if !cas_pty::violet_env::canonical_credential(name) || !policy.denies_server("violet") {
            config.grant_worker_credential(name);
        }
    }
    grant_worker_github_read_token(config, &project_grants);
    config.apply_worker_credential_policy();
    config.env.retain(|(name, _)| !policy.denies_env(name));
    for name in &policy.supervisor_only_env {
        if !config.env_remove.contains(name) { config.env_remove.push(name.clone()); }
    }
    let mut missing = BTreeSet::new();
    let mut conflicts = BTreeSet::new();
    let mut reserved = BTreeSet::new();
    for name in &policy.worker_credential_env {
        if policy.denies_env(name) {
            conflicts.insert(name.as_str());
        } else if !grantable_worker_credential(name) {
            reserved.insert(name.as_str());
        } else if !config.env.iter().any(|(key, value)| key == name && !value.trim().is_empty()) {
            missing.insert(name.as_str());
        }
    }
    let warning = [
        ("missing", missing),
        ("supervisor_only", conflicts),
        ("reserved", reserved),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(reason, names)| {
        format!(
            "{reason}={}",
            names.into_iter().collect::<Vec<_>>().join(",")
        )
    })
    .collect::<Vec<_>>()
    .join("; ");
    if !warning.is_empty() {
        config.env.push((cas_pty::WORKER_CREDENTIAL_WARNING_ENV.into(), warning));
    }
    let claude = config.effective_command() == "claude";
    if claude {
        let options = match crate::worker_resources::load_claude_config(cas_root.map(PathBuf::as_path)) {
            Ok(options) => options,
            Err(error) => {
                config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(), error.to_string()));
                return;
            }
        };
        if options.worker_mcp == cas_types::factory_claude::WorkerMcp::Inherit {
            if !policy.is_empty() {
                config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(),
                    "Claude worker_mcp=inherit conflicts with the denial policy; use cas_only, or clear the denial policy".into()));
            }
            return;
        }
    }
    if claude && (!cas_pty::claude_supports_flag("--mcp-config") || !cas_pty::claude_supports_flag("--strict-mcp-config")) {
        config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(), "Claude worker isolation requires --mcp-config and --strict-mcp-config; upgrade the installed Claude CLI before spawning".into()));
        return;
    }
    if claude || !policy.is_empty() {
        // Grok discovers original project/user MCP configuration and has no
        // supported per-launch isolation override. Other unsupported native
        // harnesses must also refuse, before Pty::spawn can start discovery.
        if !matches!(config.effective_command(), "claude" | "codex") {
            config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(),
                "This worker harness cannot enforce supervisor-only MCP/environment policy; use an unrestricted policy or route the task to the supervisor".into()));
            return;
        }
        tracing::info!(supervisor_only_mcp = ?policy.supervisor_only_mcp,
            supervisor_only_env = ?policy.supervisor_only_env,
            "factory worker resource denials; tasks needing these resources route to supervisor");
        let worker = config.env.iter().rev().find_map(|(key, value)| (key == "CAS_AGENT_NAME").then_some(value.clone())).unwrap_or_else(|| "worker".into());
        if let Some(root) = cas_root {
            let scope = if claude { crate::worker_resources::McpScope::CasOnly }
                else { crate::worker_resources::McpScope::AllowedProject };
            // A resolved requester/host account is identity inheritance, not a
            // connector grant. Read only the explicit account's opt-in file.
            let explicit = claude && config.env.iter().rev().find_map(|(key, value)|
                (key == "CAS_FACTORY_CLAUDE_CONFIG_DIR_SOURCE").then_some(value.as_str())) == Some("explicit");
            let connectors = explicit.then(|| config.env.iter().rev().find_map(|(key, value)|
                (key == "CLAUDE_CONFIG_DIR").then_some(value.as_str())))
                .flatten().map(|account| crate::worker_resources::claude_account_connectors(Path::new(account), &policy));
            if let Some(notice) = connectors.as_ref().and_then(|connectors| connectors.notice.as_deref()) {
                tracing::warn!(worker, "{notice}");
            }
            match crate::worker_resources::prepare_worker_mcp(root, &worker, &policy, scope, connectors.as_ref()) {
                Ok(path) => {
                    let cli = config.effective_command();
                    if cli == "claude" {
                        config.args.extend(["--strict-mcp-config".into(), "--mcp-config".into(), path.display().to_string()]);
                    } else if cli == "codex" {
                        let mut disabled = crate::worker_resources::codex_native_env_denials(config, root, &policy);
                        disabled.extend(policy.supervisor_only_mcp.iter().cloned());
                        for name in &disabled {
                            // Codex splits override paths on dots; quoted TOML
                            // keys become literal quote characters, not keys.
                            // Address dotted names through the parent inline
                            // table so the override path cannot split the key.
                            if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
                                let key = toml::Value::String(name.clone());
                                config.args.extend(["-c".into(), format!("mcp_servers={{ {key} = {{ enabled = false }} }}")]);
                                continue;
                            }
                            config.args.extend(["-c".into(), format!("mcp_servers.{name}.enabled=false")]);
                        }
                    }
                }
                Err(error) => config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(), format!("Worker MCP isolation could not be provisioned: {error}; fix the project MCP configuration/policy and private worker-mcp directory before spawning"))),
            }
        } else if claude {
            config.env.push(("CAS_FACTORY_WORKER_LAUNCH_ERROR".into(), "Claude worker isolation requires a Cassy project root; supply cas_root before spawning".into()));
        }
    }
}

/// Operator-provisioned, read-only GitHub token for factory workers
/// (cas-ea9c item 1, GH #1005).
///
/// Workers never inherit the operator's `GH_TOKEN`/`GITHUB_TOKEN`. When the
/// launching process holds this variable (a fine-grained token limited to
/// read access on issues, pull requests, checks and actions), every worker
/// gets it as its own `GH_TOKEN`. `gh issue view`, `gh pr checks` and
/// `gh run view` then work, and the token's own scope keeps the worker
/// read-only. The variable itself is not passed on, and `GITHUB_TOKEN` stays
/// stripped. A project `.cas/proxy.toml` that already grants `GH_TOKEN` wins.
pub const WORKER_GITHUB_READ_TOKEN_ENV: &str = "CAS_WORKER_GITHUB_READ_TOKEN";

fn grant_worker_github_read_token(config: &mut PtyConfig, project_grants: &BTreeSet<String>) {
    let token = std::env::var(WORKER_GITHUB_READ_TOKEN_ENV)
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    if !config
        .env_remove
        .iter()
        .any(|key| key == WORKER_GITHUB_READ_TOKEN_ENV)
    {
        config
            .env_remove
            .push(WORKER_GITHUB_READ_TOKEN_ENV.to_string());
    }
    // A project proxy that already grants GH_TOKEN is a deliberate,
    // auditable decision; the read-only token never downgrades it.
    let Some(token) = token.filter(|_| !project_grants.contains("GH_TOKEN")) else {
        return;
    };
    config.env.retain(|(key, _)| key != "GH_TOKEN");
    config.env.push(("GH_TOKEN".to_string(), token));
    config.grant_worker_credential("GH_TOKEN");
}

/// Return protected credential names authorized by the project proxy config.
///
/// User-level proxy definitions and shell/profile values remain useful for
/// the supervisor, but they are machine-global state rather than a grant to a
/// worker in this project. The project `.cas/proxy.toml` and explicit factory
/// credential allowlist are the auditable worker grant sources.
fn project_proxy_credential_names(cas_root: Option<&PathBuf>, policy: &cas_types::factory_worker_policy::FactoryWorkerPolicy) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = policy.worker_credential_env.iter()
        .filter(|name| grantable_worker_credential(name) && !policy.denies_env(name))
        .cloned().collect();
    let Some(cas_root) = cas_root else {
        return names;
    };
    let path = cas_root.join("proxy.toml");
    let Ok(contents) = std::fs::read_to_string(path) else {
        return names;
    };
    let Ok(mut document) = toml::from_str::<toml::Value>(&contents) else {
        return names;
    };
    crate::worker_resources::filter_proxy_document(&mut document, policy);
    collect_env_references(&document, &mut names);
    // cas-ff74 (GH #1005 item 2): a server the project marks
    // `worker_access = "read-only"` may be defined only in the operator's
    // user config (the usual home of VERCEL_TOKEN or NEON_API_KEY). The
    // project file naming it is the auditable grant, so that server's
    // credential references are granted too. The worker's proxy then
    // forwards only its read routes.
    let read_only = project_read_only_servers(&document);
    if !read_only.is_empty()
        && let Some(user) = user_proxy_config_document()
        && let Some(servers) = user.get("servers").and_then(toml::Value::as_table)
    {
        for name in &read_only {
            if let Some(server) = servers.get(name) {
                collect_env_references(server, &mut names);
            }
        }
    }
    names.retain(|name| !policy.denies_env(name));
    names
}

/// Server names the project proxy config gives `worker_access = "read-only"`,
/// written per server or as a top-level `[worker_access]` table (cas-ff74).
fn project_read_only_servers(document: &toml::Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let read_only = |value: &toml::Value| value.as_str() == Some("read-only");
    if let Some(table) = document
        .get("worker_access")
        .and_then(toml::Value::as_table)
    {
        names.extend(
            table
                .iter()
                .filter(|(_, access)| read_only(*access))
                .map(|(name, _)| name.clone()),
        );
    }
    if let Some(servers) = document.get("servers").and_then(toml::Value::as_table) {
        names.extend(
            servers
                .iter()
                .filter(|(_, server)| server.get("worker_access").is_some_and(read_only))
                .map(|(name, _)| name.clone()),
        );
    }
    names
}

/// The operator's user-level proxy config (`code-mode-mcp/config.toml`), as
/// the proxy itself resolves it.
fn user_proxy_config_document() -> Option<toml::Value> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let contents =
        std::fs::read_to_string(config_home.join("code-mode-mcp").join("config.toml")).ok()?;
    toml::from_str::<toml::Value>(&contents).ok()
}

/// Pass configured proxy credentials to each worker.
///
/// The MCP proxy configuration stores only `env:VARIABLE` or `${VARIABLE}`
/// references. Workers run in panes whose environment is assembled
/// explicitly, so the supervisor must resolve those references before
/// spawning them. Both the user config and the project-scoped `.cas/proxy.toml`
/// are read because project definitions override user definitions at runtime.
///
/// A factory daemon is often started by a desktop launcher or a non-login
/// service, so its environment is not guaranteed to contain credentials that
/// the supervisor's login shell had sourced. Resolve the same private
/// credentials file and shell profile used by `cas integrate violet` as a
/// fallback, while keeping an explicitly exported value authoritative.
fn proxy_credential_environment(
    cas_root: Option<&PathBuf>,
    policy: &cas_types::factory_worker_policy::FactoryWorkerPolicy,
    config: &mut PtyConfig,
) -> Vec<(String, String)> {
    let mut names: BTreeSet<String> = policy
        .worker_credential_env
        .iter()
        .filter(|name| grantable_worker_credential(name) && !policy.denies_env(name))
        .cloned().collect();
    let mut values = BTreeMap::new();
    let mut paths = Vec::new();
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    {
        paths.push(config_home.join("code-mode-mcp").join("config.toml"));
    }
    if let Some(cas_root) = cas_root {
        paths.push(cas_root.join("proxy.toml"));
    }
    for path in paths {
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(mut document) = toml::from_str::<toml::Value>(&contents) else {
            continue;
        };
        crate::worker_resources::filter_proxy_document(&mut document, policy);
        collect_env_references(&document, &mut names);
    }
    names.retain(|name| !policy.denies_env(name));
    for path in credential_source_paths() {
        load_shell_environment(&path, &mut values, &mut BTreeSet::new(), 0);
    }
    // Canonical Violet values must match the direct harness/probe resolver;
    // a later shell-profile assignment must not replace the private-file value.
    let violet = cas_pty::violet_env::resolved_environment(&config.env, &config.env_remove);
    if matches!(config.effective_command(), "claude" | "codex") {
        let registered = if policy.denies_server("violet") {
            BTreeSet::new()
        } else {
            cas_pty::violet_env::registration_references(config.effective_command(), &violet).1
        };
        // The existing role policy authorizes the union of native refs and
        // proxy/config grants; unrelated private-file accounts stay excluded.
        names.extend(registered);
        names.retain(|name| !cas_pty::violet_env::canonical_credential(name) || !policy.denies_server("violet"));
        names.retain(|name| !policy.denies_env(name));
        for name in &names {
            if !cas_pty::violet_env::canonical_credential(name) { continue; }
            // Authorization does not depend on whether today's file has a value.
            config.grant_worker_credential(name);
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            if cas_pty::violet_env::canonical_credential(&name) {
                return violet.get(&name).filter(|v| !v.trim().is_empty())
                    .cloned().map(|value| (name, value));
            }
            std::env::var(&name)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    values
                        .remove(&name)
                        .filter(|value| !value.trim().is_empty())
                })
                .map(|value| (name, value))
        })
        .collect()
}

/// Return the credentials file and login profile locations that a normal
/// `cas integrate violet` invocation uses. The explicit override wins,
/// then XDG, then the HOME default; the profile is included so a profile can
/// source an operator-selected credentials file outside those defaults.
fn credential_source_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);

    if let Some(path) = std::env::var_os("CAS_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        paths.push(path);
    } else if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        paths.push(config_home.join("cas").join("credentials.env"));
    } else if let Some(home) = &home {
        paths.push(home.join(".config").join("cas").join("credentials.env"));
    }

    if let Some(home) = home {
        let shell = std::env::var_os("SHELL");
        paths.push(login_profile_path(&home, shell.as_deref()));
    }
    paths
}

fn login_profile_path(home: &Path, shell: Option<&std::ffi::OsStr>) -> PathBuf {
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

fn valid_environment_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_'
                || (byte.is_ascii_alphanumeric() && (index > 0 || byte.is_ascii_alphabetic()))
        })
}

fn grantable_worker_credential(name: &str) -> bool {
    valid_environment_name(name)
        && (!name.starts_with("CAS_") || PROTECTED_OPERATOR_ENV.contains(&name))
}

/// Parse the simple `export NAME='value'` form emitted by the integration
/// writer. The unquoted/double-quoted forms cover hand-maintained profiles as
/// well; arbitrary shell is intentionally not executed while resolving
/// credentials.
fn shell_assignment(line: &str) -> Option<(String, String)> {
    let mut line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    if let Some(rest) = line.strip_prefix("export") {
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        line = rest.trim_start();
    }
    let (name, raw_value) = line.split_once('=')?;
    let name = name.trim();
    if !valid_environment_name(name) {
        return None;
    }
    let raw_value = raw_value.trim();
    if raw_value.contains(['$', '`']) {
        return None;
    }
    let value = if raw_value.starts_with('\'') && raw_value.ends_with('\'') {
        raw_value[1..raw_value.len() - 1].replace("'\\''", "'")
    } else if raw_value.starts_with('"') && raw_value.ends_with('"') {
        raw_value[1..raw_value.len() - 1].replace("\\\"", "\"")
    } else {
        raw_value.to_string()
    };
    Some((name.to_string(), value))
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

/// Read profile assignments without executing operator shell code. Follow
/// sourced files only through explicit path tokens and cap recursion to avoid
/// cycles in mutually-sourced profiles.
fn load_shell_environment(
    path: &Path,
    values: &mut BTreeMap<String, String>,
    visited: &mut BTreeSet<PathBuf>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let identity = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(identity) {
        return;
    }
    let Ok(contents) = std::fs::read_to_string(path) else {
        return;
    };
    for line in contents.lines() {
        if let Some((name, value)) = shell_assignment(line) {
            values.insert(name, value);
        }
        if let Some(source) = sourced_profile_path(line) {
            load_shell_environment(&source, values, visited, depth + 1);
        }
    }
}

fn collect_env_references(value: &toml::Value, names: &mut BTreeSet<String>) {
    match value {
        toml::Value::String(value) => {
            let name = value
                .strip_prefix("env:")
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    value
                        .strip_prefix("${")
                        .and_then(|value| value.strip_suffix('}'))
                        .filter(|name| !name.is_empty())
                });
            if let Some(name) = name {
                names.insert(name.to_string());
                names.extend(cas_types::violet_compatibility::violet_credential_names(
                    name,
                ));
            }
        }
        toml::Value::Array(values) => {
            for value in values {
                collect_env_references(value, names);
            }
        }
        toml::Value::Table(values) => {
            for value in values.values() {
                collect_env_references(value, names);
            }
        }
        toml::Value::Boolean(_)
        | toml::Value::Datetime(_)
        | toml::Value::Integer(_)
        | toml::Value::Float(_) => {}
    }
}

pub(super) fn finish_supervisor_config(
    config: &mut PtyConfig,
    backend_name: &str,
    worker_names: &[String],
) {
    config.env.push((
        "CAS_FACTORY_SUPERVISOR_CLI".to_string(),
        backend_name.to_string(),
    ));
    if !worker_names.is_empty() {
        config.env.push((
            "CAS_FACTORY_WORKER_NAMES".to_string(),
            worker_names.join(","),
        ));
    }
}

pub(super) fn push_plain_factory_session(config: &mut PtyConfig, session: &str) {
    config
        .env
        .push(("CAS_FACTORY_SESSION".to_string(), session.to_string()));
}

pub(super) fn sanitize_toml_arg(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod scratch_root_tests {
    use super::*;

    fn worker_config(cwd: PathBuf) -> PtyConfig {
        PtyConfig {
            command: "true".into(),
            args: vec![],
            cwd: Some(cwd),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }

    fn target_env(config: &PtyConfig) -> Vec<&str> {
        config
            .env
            .iter()
            .filter(|(name, _)| name == "CARGO_TARGET_DIR")
            .map(|(_, value)| value.as_str())
            .collect()
    }

    #[test]
    fn scratch_root_worker_spawn_exports_relocated_cargo_target() {
        let dir = tempfile::tempdir().unwrap();
        let cas = dir.path().join(".cas");
        let worktree = cas.join("worktrees/worker-1");
        std::fs::create_dir_all(&worktree).unwrap();
        let scratch = dir.path().join("rewind");

        // Unset: no CARGO_TARGET_DIR, so Cargo keeps <worktree>/target.
        let mut config = worker_config(worktree.clone());
        push_worker_target_env(&mut config);
        assert!(target_env(&config).is_empty());

        std::fs::write(
            cas.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
        )
        .unwrap();
        let mut config = worker_config(worktree.clone());
        push_worker_target_env(&mut config);
        let expected = scratch
            .join(cas_types::factory_scratch::project_key(&cas))
            .join("targets/worker-1");
        assert_eq!(target_env(&config), [expected.to_str().unwrap()]);

        // The main checkout is not a managed worker checkout.
        let mut config = worker_config(dir.path().to_path_buf());
        push_worker_target_env(&mut config);
        assert!(target_env(&config).is_empty());
    }
}
