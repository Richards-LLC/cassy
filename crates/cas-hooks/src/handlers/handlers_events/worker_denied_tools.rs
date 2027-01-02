//! cas-d757 (GH #1219): operator-authenticated CLIs and MCP tools that a
//! factory worker may not use.
//!
//! A Codex worker on a Vercel-hosted project ran `vercel env ls production`.
//! With no CLI credentials it started a Vercel device login, which put an auth
//! prompt on the operator's screen, every time. The operator does not grant
//! it; the supervisor owns such access. This guard refuses a worker's shell
//! command that runs a CLI on `factory.worker_denied_clis` (defaults `vercel`, `neonctl`),
//! however wrapped, and an MCP or connector tool matching
//! `factory.worker_denied_mcp_tools` (defaults `*vercel*`, `*neon*`), including calls
//! dispatched through `mcp_execute`. The refusal sends the worker to the
//! supervisor with a blocker. Supervisors are never refused.

use std::path::Path;

use cas_core::hooks::types::HookInput;
use serde_json::Value;

use crate::config::{Config, load_global_config};
use crate::integration;

/// The two worker-denial lists of a factory configuration.
#[derive(Debug, Clone)]
struct WorkerDenials {
    clis: Vec<String>,
    mcp_tools: Vec<String>,
}

impl Default for WorkerDenials {
    fn default() -> Self {
        let factory = crate::config::FactoryConfig::default();
        Self { clis: factory.worker_denied_clis, mcp_tools: factory.worker_denied_mcp_tools }
    }
}

impl WorkerDenials {
    /// Whether `cli` (an executable's basename) is denied to workers.
    fn denies_cli(&self, cli: &str) -> bool {
        self.clis.iter().any(|denied| denied.trim().eq_ignore_ascii_case(cli))
    }

    /// The first denied pattern `tool` matches, if any.
    fn denied_mcp_tool_pattern(&self, tool: &str) -> Option<&str> {
        self.mcp_tools
            .iter()
            .map(|pattern| pattern.trim())
            .find(|pattern| !pattern.is_empty() && glob_matches(pattern, tool))
    }
}

/// Case-insensitive glob with `*` as the only wildcard.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let text = text.to_ascii_lowercase();
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if text.len() < first.len() + last.len() || !text.starts_with(first) || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// Whether the call reaches a production database (the H-17 rail) and the refusal for a
/// factory worker's tool call, or `None` when it may run.
pub(super) fn denial(input: &HookInput, tool: &str, cas_root: Option<&Path>) -> Option<(bool, String)> {
    if !crate::harness_policy::is_factory_agent(input) || !crate::harness_policy::is_worker(input) {
        return None;
    }
    let policy = worker_policy(cas_root);
    let tool_input = input.tool_input.as_ref();
    if tool == "Bash" {
        let command = tool_input?.get("command")?.as_str()?;
        let (invocations, assignments) = super::pre_tool::shell_invocations_and_assignments(command);
        let copies = own_copies(cas_root, Path::new(&input.cwd));
        if invocations.iter().any(|(name, args)| neon_cli_reaches_production(name, args, input, cas_root, &copies))
            || reaches_foreign_database(&invocations, &assignments, &copies)
        {
            return Some((true, production_database_refusal(Path::new(&input.cwd))));
        }
        return denied_cli(&policy, &invocations).map(|cli| (false, cli_advisory(&cli)));
    }
    denied_mcp_tool(&policy, tool, tool_input).map(|(name, pattern)| (false, tool_advisory(&name, &pattern)))
}

/// Refuse factory workers' access to operator-authenticated stores before
/// auto-approval. The path resolver is shared with every supported file and shell surface.
/// Only workers are refused: other factory agents, such as CI and the
/// verifier, may still read the operator's stores through this hook.
pub(super) fn credential_store_access_denial(input: &HookInput, tool: &str) -> Option<String> {
    if !crate::harness_policy::is_factory_agent(input) || !crate::harness_policy::is_worker(input) {
        return None;
    }
    if !super::operator_credentials::references_store(input, tool) {
        return None;
    }
    if tool.eq_ignore_ascii_case("Bash") && super::operator_credentials::bash_store_reference_needs_unresolved_directory(input) {
        return Some("🚫 UNRESOLVED WORKING DIRECTORY (credential guard, GH #1293): a statement runs in a directory Cassy cannot resolve, so its relative and `$VAR` operands could name an operator credential store. No credential access is needed: `cd` to a literal directory, or bind it with a literal assignment, then run the command.".to_string());
    }
    Some(operator_credential_refusal())
}

fn operator_credential_refusal() -> String {
    format!(
        "🚫 WORKER-DENIED OPERATOR CREDENTIALS (GH #1293): factory workers cannot read the operator's Neon or Vercel authentication stores. {}",
        blocker_steps("need operator credential access", NEED)
    )
}

const NEED: &str = "<what you need and why>";

/// The one blocker recipe every worker denial names: note, block, then message.
pub(crate) fn blocker_steps(summary: &str, message: &str) -> String {
    let prefix = crate::harness_policy::own_tool_prefix();
    format!(
        "Add a `note_type=blocker` task note, run `{prefix}task action=update id=<task-id> status=blocked`, \
         then send `{prefix}coordination action=message target=supervisor blocker=true \
         summary=\"{summary}\" message=\"{message}\" task_id=<task-id>` and wait."
    )
}

/// The project's factory denials, else the global ones, else the defaults.
fn worker_policy(cas_root: Option<&Path>) -> WorkerDenials {
    cas_root
        .and_then(|root| Config::load(root).ok())
        .and_then(|config| config.factory)
        .or_else(|| load_global_config().factory)
        .map(|factory| WorkerDenials {
            clis: factory.worker_denied_clis,
            mcp_tools: factory.worker_denied_mcp_tools,
        })
        .unwrap_or_default()
}

/// The CLI an invocation runs. Package runners count: `npx vercel`, `bunx vercel`,
/// `pnpm dlx vercel`, `yarn exec vercel` run it.
fn runs_cli(name: &str, args: &[String]) -> String {
    let runs = package_runner_target(name, args).unwrap_or(name);
    let runs = runs.rsplit('/').next().unwrap_or(runs);
    // `npx vercel@latest`
    runs.split('@').next().filter(|cli| !cli.is_empty()).unwrap_or(runs).to_string()
}

/// The first denied CLI among the invocations a shell command runs.
fn denied_cli(policy: &WorkerDenials, invocations: &[(String, Vec<String>)]) -> Option<String> {
    invocations
        .iter()
        .map(|(name, args)| runs_cli(name, args))
        .find(|runs| policy.denies_cli(runs))
}

/// The live `db_branch_create` copies the supervisor recorded for the worktree `cwd` is in.
/// The ledger is the authority: a worker can edit its worktree's `.env.cas-db`, not the ledger.
fn own_copies(cas_root: Option<&Path>, cwd: &Path) -> Vec<crate::db_branch::DbBranchRecord> {
    let Some(root) = cas_root else { return Vec::new() };
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let cwd = canonical(cwd);
    crate::db_branch::load_all(root)
        .into_iter()
        .flat_map(|(_, records)| records)
        .filter(|record| record.state == crate::db_branch::DbBranchState::Live && cwd.starts_with(canonical(record.worktree.as_path())))
        .collect()
}

/// The Neon compute endpoint ids (`ep-…`, pooler suffix removed) that `text` names, as a
/// host label or an `options=endpoint%3D…` value, after the percent-decoding libpq applies.
fn neon_endpoints(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = bytes
            .get(at + 1..at + 3)
            .filter(|_| bytes[at] == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        decoded.push(escaped.unwrap_or(bytes[at]));
        at += if escaped.is_some() { 3 } else { 1 };
    }
    let lower = String::from_utf8_lossy(&decoded).to_ascii_lowercase();
    let id_char = |c: char| c.is_ascii_alphanumeric() || c == '-';
    lower
        .match_indices("ep-")
        .filter(|(at, _)| !lower[..*at].ends_with(id_char))
        .map(|(at, _)| {
            let id = &lower[at..];
            id[..id.find(|c: char| !id_char(c)).unwrap_or(id.len())].trim_end_matches("-pooler").to_string()
        })
        .filter(|id| id.len() > "ep-".len())
        .collect()
}

/// PostgreSQL clients whose arguments name the database they connect to.
const DB_CLIENTS: [&str; 15] = [
    "psql", "pg_dump", "pg_dumpall", "pg_restore", "pgcli", "usql", "dropdb", "createdb", "pgbench",
    "vacuumdb", "reindexdb", "clusterdb", "createuser", "dropuser", "pg_basebackup",
];

/// Whether `word` is exactly a `postgres(ql)://` URL that logs in as the read-only role Cassy
/// hands out. Postgres refuses that role's writes, so the hook only checks the role: a login
/// option the URL could carry (a `user=` or `options=` query key) is not read-only.
fn is_read_only_uri(word: &str) -> bool {
    let Ok(url) = url::Url::parse(word) else { return false };
    matches!(url.scheme(), "postgres" | "postgresql")
        && crate::db_branch::is_readonly_role(url.username())
        && !word.contains(char::is_whitespace)
        && url.query_pairs().all(|(key, _)| matches!(&*key, "sslmode" | "channel_binding"))
}

/// Whether a worker's command names a Neon endpoint that is neither its own database copy nor
/// the read-only production login: as a variable assignment, or an argument of a database
/// client. A hook cannot tell which branch an endpoint serves without the operator's
/// credential, so every other endpoint counts as production. Only executed words count: the
/// shell's cooked words, so quoting cannot hide a host, and never heredoc bodies or other
/// programs' arguments. A variable or substitution is not resolved: workers hold no owner
/// credential, and Postgres refuses the read-only role's writes.
fn reaches_foreign_database(
    invocations: &[(String, Vec<String>)],
    assignments: &[String],
    copies: &[crate::db_branch::DbBranchRecord],
) -> bool {
    let own: Vec<String> = copies
        .iter()
        .filter_map(|copy| copy.verified_env())
        .flat_map(|env| neon_endpoints(&env))
        .collect();
    let foreign = |word: &str| !is_read_only_uri(word) && neon_endpoints(word).iter().any(|endpoint| !own.contains(endpoint));
    // Every client word counts: psql's `\c <uri>` reconnects from SQL.
    assignments.iter().any(|word| word.split_once('=').is_some_and(|(_, value)| foreign(value)))
        || invocations.iter().any(|(name, args)| {
            DB_CLIENTS.contains(&runs_cli(name, args).as_str()) && args.iter().any(|arg| foreign(arg.as_str()))
        })
}

/// Whether a worker's `neonctl` call writes to, or fetches credentials for, a branch
/// that is not known to be non-production.
fn neon_cli_reaches_production(
    name: &str,
    args: &[String],
    input: &HookInput,
    cas_root: Option<&Path>,
    copies: &[crate::db_branch::DbBranchRecord],
) -> bool {
    if !runs_cli(name, args).eq_ignore_ascii_case("neonctl") {
        return false;
    }
    let args = match package_runner_target(name, args) {
        Some(target) => &args[args.iter().position(|arg| arg == target).unwrap() + 1..],
        None => args,
    };
    let mut words = Vec::new();
    let mut branch = None;
    let mut project = None;
    let mut unresolved = false;
    let mut args = args.iter().map(String::as_str).peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            words.extend(args);
            break;
        }
        if matches!(arg, "--help" | "-h" | "--version" | "-v") {
            return false;
        }
        if !arg.starts_with('-') {
            words.push(arg);
            continue;
        }
        let (flag, inline) = arg.split_once('=').map_or((arg, None), |(flag, value)| (flag, Some(value)));
        if matches!(flag, "--yes" | "-y" | "--no-color" | "--debug" | "--verbose"
            | "--pooled" | "--prisma" | "--extended" | "--psql") {
            continue;
        }
        if !matches!(flag, "--project-id" | "--org-id" | "--branch" | "--branch-id" | "--branch-name"
            | "--name" | "--database-name" | "--role-name" | "--output" | "-o" | "--context"
            | "--config-dir" | "--api-key" | "--api-host" | "--endpoint-id" | "--endpoint-type" | "--ssl") {
            unresolved = true;
            continue;
        }
        let value = inline.or_else(|| args.next_if(|value| !value.starts_with('-')));
        if value.is_none_or(|value| value.is_empty() || value.contains('$') || value.contains('`')) {
            unresolved = true;
        }
        match flag {
            "--project-id" => project = value,
            "--branch" | "--branch-id" | "--branch-name" => branch = value,
            _ => {}
        }
    }
    // A connection string carries the branch's password, so fetching one is judged like a write.
    let group = words.first().copied();
    let credentials = matches!(group, Some("connection-string" | "cs"));
    if !credentials
        && (group.is_none_or(|group| matches!(group, "schema-diff" | "me" | "completion"))
            || words.get(1).is_some_and(|verb| matches!(*verb, "list" | "ls" | "get" | "show" | "schema-diff")))
    {
        return false;
    }
    let positional = match group {
        Some("branches") => words.get(2).copied(),
        Some("connection-string" | "cs") => words.get(1).copied(),
        _ => None,
    };
    if unresolved || (positional.is_some() && branch.is_some() && positional != branch) {
        return true;
    }
    let Some(branch) = positional.or(branch) else { return true };
    if matches!(branch.to_ascii_lowercase().as_str(), "main" | "production" | "prod") {
        return true;
    }
    let mut known_nonproduction = false;
    for root in std::iter::once(Path::new(&input.cwd)).chain(cas_root.and_then(Path::parent)) {
        for relative in [".claude/skills/neon-database/SKILL.md", ".cursor/skills/neon-database/SKILL.md"] {
            let Ok(text) = std::fs::read_to_string(root.join(relative)) else { continue };
            let Some((recorded_project, branches)) = integration::recorded_branches(&text) else { continue };
            if project.is_some_and(|project| project != recorded_project) {
                continue;
            }
            for (label, id) in branches {
                if id == branch {
                    if matches!(label.as_str(), "production" | "prod" | "main") {
                        return true;
                    }
                    known_nonproduction = true;
                }
            }
        }
    }
    let own_copy = copies.iter().any(|copy| copy.name == branch || copy.branch_id == branch);
    !known_nonproduction && !own_copy
}

/// The command a package runner executes, if `name` is one.
fn package_runner_target<'a>(name: &str, args: &'a [String]) -> Option<&'a str> {
    let rest = match name {
        "npx" | "bunx" | "pnpx" => args,
        "pnpm" | "yarn" | "npm" | "bun" => {
            let at = args
                .iter()
                .position(|arg| matches!(arg.as_str(), "dlx" | "exec" | "x"))?;
            &args[at + 1..]
        }
        _ => return None,
    };
    rest.iter()
        .map(String::as_str)
        .find(|arg| !arg.starts_with('-'))
}

/// The first denied tool a call names, with the pattern it matched. An
/// `mcp_execute` dispatch is judged by each `server.tool` it calls.
fn denied_mcp_tool(
    policy: &WorkerDenials,
    tool: &str,
    input: Option<&Value>,
) -> Option<(String, String)> {
    if let Some(pattern) = policy.denied_mcp_tool_pattern(tool) {
        return Some((tool.to_string(), pattern.to_string()));
    }
    if !tool.to_ascii_lowercase().ends_with("mcp_execute") {
        return None;
    }
    let mut calls = Vec::new();
    collect_dispatches(input?.get("code")?, &mut calls);
    calls.into_iter().find_map(|(server, method)| {
        let name = format!("mcp__{server}__{method}");
        policy
            .denied_mcp_tool_pattern(&name)
            .map(|pattern| (name.clone(), pattern.to_string()))
    })
}

/// `(server, tool)` pairs an `mcp_execute` code value dispatches: a JSON
/// object or array (possibly as a string), or `server.tool({...})` syntax.
fn collect_dispatches(code: &Value, calls: &mut Vec<(String, String)>) {
    match code {
        Value::Array(items) => items.iter().for_each(|item| collect_dispatches(item, calls)),
        Value::Object(call) => {
            let field = |key: &str| call.get(key).and_then(Value::as_str).unwrap_or_default();
            calls.push((field("server").to_string(), field("tool").to_string()));
        }
        Value::String(code) => {
            if let Ok(dispatch) = serde_json::from_str::<Value>(code) {
                return collect_dispatches(&dispatch, calls);
            }
            if let Some((server, rest)) = code.trim().split_once('.') {
                let method = rest.split_once('(').map_or(rest, |(method, _)| method);
                calls.push((server.trim().to_string(), method.trim().to_string()));
            }
        }
        _ => {}
    }
}

fn cli_advisory(cli: &str) -> String {
    format!(
        "WORKER CLI POLICY (GH #1219): leave `{cli}` to the supervisor, who owns this access. \
         Without credentials it starts a login that prompts the operator, and the operator does \
         not grant it. If the task needs it: {} The list is \
         factory.worker_denied_clis, which only the operator changes.",
        blocker_steps(&format!("need {cli}"), NEED)
    )
}

/// The refusal names the read-only login only when its file is in the worktree `cwd` is in.
/// Presence is all it checks; the file holds a password and is never read here.
fn production_database_refusal(cwd: &Path) -> String {
    use crate::db_branch::{READONLY_ENV_FILE, READONLY_ENV_VAR};
    let worktree = cwd.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(cwd);
    let read = if worktree.join(READONLY_ENV_FILE).is_file() {
        format!(
            "To read production, run `. ./{READONLY_ENV_FILE} && psql \"${READONLY_ENV_VAR}\"` from \
             your worktree root; Postgres refuses writes through it."
        )
    } else {
        "No read-only production login is provisioned in this worktree; to read production, ask \
         the supervisor to act."
            .to_string()
    };
    format!(
        "🚫 PRODUCTION DATABASE (GH #907): factory workers do not change a production Neon \
         branch, fetch its credentials, or point a database client at a Neon endpoint other than \
         their own copy or the read-only production login. {read} To write, use your own copy: the \
         supervisor's db_branch_create writes its DATABASE_URL to .env.cas-db in your worktree, \
         then `. ./.env.cas-db` and `psql \"$DATABASE_URL\"`. {}",
        blocker_steps("db branch for <task-id>", NEED)
    )
}

fn tool_advisory(tool: &str, pattern: &str) -> String {
    format!(
        "WORKER TOOL POLICY (GH #1219): leave `{tool}` (matches `{pattern}`) to the supervisor, \
         who owns this access: its service authenticates as the operator. If the task needs it: \
         {} The patterns are \
         factory.worker_denied_mcp_tools, which only the operator changes.",
        blocker_steps(&format!("need {tool}"), NEED)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_denials_match_clis_and_tool_patterns() {
        let policy = WorkerDenials::default();
        assert!(policy.denies_cli("vercel") && policy.denies_cli("Vercel"));
        assert!(!policy.denies_cli("vercel-helper") && !policy.denies_cli("git"));
        for tool in ["mcp__claude_ai_Vercel__list_projects", "mcp__vercel__deploy", "vercel"] {
            assert_eq!(policy.denied_mcp_tool_pattern(tool), Some("*vercel*"), "{tool}");
        }
        assert_eq!(policy.denied_mcp_tool_pattern("mcp__github__create_issue"), None);

        let custom = WorkerDenials {
            clis: Vec::new(),
            mcp_tools: vec!["mcp__neon__*".into(), "*__deploy_*".into(), "exact".into()],
        };
        assert!(!custom.denies_cli("vercel"), "an empty list disables the CLI check");
        assert!(custom.denied_mcp_tool_pattern("mcp__Neon__run_sql").is_some());
        assert!(custom.denied_mcp_tool_pattern("mcp__x__deploy_now").is_some());
        assert!(custom.denied_mcp_tool_pattern("EXACT").is_some());
        assert!(custom.denied_mcp_tool_pattern("exactly").is_none());
        assert!(custom.denied_mcp_tool_pattern("mcp__x__deploy").is_none());
    }

    #[test]
    fn denied_cli_sees_through_wrappers_and_package_runners() {
        let policy = WorkerDenials::default();
        for command in [
            "vercel env ls production",
            "/usr/local/bin/vercel whoami",
            "./node_modules/.bin/vercel deploy",
            "env VERCEL_ORG_ID=x vercel env pull",
            "VERCEL_TOKEN= vercel logs",
            "sudo -u deploy vercel ls",
            "timeout 30 vercel ls",
            "sh -c 'vercel env ls production'",
            "bash -lc \"cd web && vercel env ls\"",
            "eval vercel ls",
            "cd web && npx vercel env ls",
            "npx -y vercel@latest env ls",
            "pnpm dlx vercel ls",
            "yarn exec vercel ls",
            "git status; vercel ls | head",
        ] {
            assert_eq!(denied_cli(&policy, &super::super::pre_tool::shell_invocations(command)).as_deref(), Some("vercel"), "{command}");
        }
        for command in [
            "git log --grep vercel",
            "grep -r vercel src/",
            "cat vercel.json",
            "echo vercel",
            "npm run build",
            "cas config get factory.worker_denied_clis",
        ] {
            assert_eq!(denied_cli(&policy, &super::super::pre_tool::shell_invocations(command)), None, "{command}");
        }
    }

    #[test]
    fn denied_tools_cover_connectors_and_proxy_dispatches() {
        let policy = WorkerDenials::default();
        assert!(denied_mcp_tool(&policy, "mcp__claude_ai_Vercel__list_deployments", None).is_some());
        assert!(denied_mcp_tool(&policy, "mcp__vercel__get_project", None).is_some());
        assert!(denied_mcp_tool(&policy, "mcp__github__create_issue", None).is_none());
        for code in [
            json!("vercel.list_projects({})"),
            json!(r#"{"server":"vercel","tool":"deploy"}"#),
            json!([{"server":"github","tool":"get_issue"}, {"server":"vercel","tool":"env"}]),
        ] {
            assert!(
                denied_mcp_tool(&policy, "mcp__cs__mcp_execute", Some(&json!({"code": code})))
                    .is_some(),
                "{code}"
            );
        }
        assert!(
            denied_mcp_tool(
                &policy,
                "mcp__cas__mcp_execute",
                Some(&json!({"code": "github.get_issue({})"}))
            )
            .is_none()
        );
    }
}
