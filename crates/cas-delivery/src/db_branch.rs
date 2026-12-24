//! Supervisor-provisioned disposable database branches per task (cas-0033,
//! GH #1005 item 3).
//!
//! A worker that needs a database to reproduce a bug could not get one, so the
//! supervisor relayed branch creation and connection strings by hand. Here the
//! supervisor's `cas serve`, which holds the Neon credential, creates `cas-<task-id>-<n>` from a
//! non-production parent, writes the connection string into the worker's
//! worktree as `.env.cas-db` (mode 600, git-excluded), and records the branch in
//! a per-task ledger. Closing or cancelling the task deletes it.
//!
//! The ledger lives at `<cas_root>/db-branches/<task-id>.json`, not in the
//! task row: fleet binaries of different ages share one task store, and an
//! older binary that rewrites a task would silently drop a field it does not
//! know. Each change is also recorded as a task note (never the connection
//! string).
//!
//! This module holds the provider-independent logic, generic over
//! [`NeonBranchApi`] so tests drive it with a stub; [`NeonCli`] is the live
//! client. The MCP surface is in `mcp::tools::service::db_branch_ops`.

use std::path::{Path, PathBuf};

use crate::account_registry::RootAccountHost;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// The env file written into the worker's worktree.
pub const ENV_FILE: &str = ".env.cas-db";
/// At most this many live branches per task.
pub const MAX_LIVE_PER_TASK: usize = 3;
/// A branch is flagged by `gc_report` once it outlives this.
pub const TTL_HOURS: i64 = 72;
/// Compute ceiling for a disposable branch (Neon compute units).
pub const MAX_CU: f64 = 1.0;
/// Skip a failed deletion for this long before the next automatic retry.
pub const RETRY_AFTER_SECS: i64 = 300;

/// Neon branch operations the supervisor's credential allows.
#[allow(async_fn_in_trait)]
pub trait NeonBranchApi {
    async fn list_branches(&self, project_id: &str) -> Result<Vec<NeonBranchInfo>, String>;
    async fn create_branch(
        &self,
        project_id: &str,
        name: &str,
        parent_id: &str,
    ) -> Result<NeonBranchInfo, String>;
    async fn connection_string(&self, project_id: &str, branch_id: &str) -> Result<String, String>;
    async fn delete_branch(&self, project_id: &str, branch_id: &str) -> Result<(), String>;
    /// Run `sql` as one transaction on the database `connection` names.
    async fn run_sql(&self, connection: &str, sql: &str) -> Result<(), String>;
}

/// One branch as Neon reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeonBranchInfo {
    pub id: String,
    pub name: String,
    /// Neon's default (primary) branch: the one a call without a branch id
    /// uses, which is production.
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbBranchState {
    Live,
    /// Its task ended but the deletion has not succeeded yet.
    PendingDelete,
    Deleted,
}

/// A branch this task owns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbBranchRecord {
    pub task_id: String,
    pub name: String,
    pub branch_id: String,
    pub project_id: String,
    pub parent_id: String,
    pub parent_name: String,
    pub worktree: PathBuf,
    pub env_file: PathBuf,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub state: DbBranchState,
    #[serde(default)]
    pub deleted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_attempt_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// SHA-256 of the env file as written, so the worker guard can trust an
    /// unedited copy and refuse an edited one (cas-1d65).
    #[serde(default)]
    pub env_sha256: Option<String>,
}

impl DbBranchRecord {
    pub fn is_open(&self) -> bool {
        self.state != DbBranchState::Deleted
    }

    /// The env file's body when it is still exactly what provisioning wrote.
    pub fn verified_env(&self) -> Option<String> {
        let body = std::fs::read(&self.env_file).ok()?;
        if self.env_sha256.as_deref() != Some(env_digest(&body).as_str()) {
            return None;
        }
        String::from_utf8(body).ok()
    }
}

/// The digest [`DbBranchRecord::env_sha256`] records.
pub fn env_digest(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(body))
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

fn name_prefix(task_id: &str) -> String {
    format!("cas-{task_id}-")
}

/// `cas-<task-id>-<n>`.
pub fn branch_name(task_id: &str, index: u32) -> String {
    format!("{}{index}", name_prefix(task_id))
}

/// Whether `name` is one of this task's branch names: the task prefix
/// followed by digits only, so `cas-cas-1-2` never matches task `cas-1-2`'s
/// sibling `cas-1`.
pub fn owns_branch_name(task_id: &str, name: &str) -> bool {
    name.strip_prefix(&name_prefix(task_id))
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// The next free index for this task, above every existing name it owns.
pub fn next_index<'a>(task_id: &str, existing: impl IntoIterator<Item = &'a str>) -> u32 {
    existing
        .into_iter()
        .filter(|name| owns_branch_name(task_id, name))
        .filter_map(|name| name[name_prefix(task_id).len()..].parse::<u32>().ok())
        .max()
        .map_or(1, |max| max + 1)
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

pub fn ledger_dir(cas_root: &Path) -> PathBuf {
    cas_root.join("db-branches")
}

fn safe_task_id(task_id: &str) -> Result<&str, String> {
    if !task_id.is_empty()
        && task_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Ok(task_id)
    } else {
        Err(format!("invalid task id {task_id:?}"))
    }
}

pub fn ledger_path(cas_root: &Path, task_id: &str) -> Result<PathBuf, String> {
    Ok(ledger_dir(cas_root).join(format!("{}.json", safe_task_id(task_id)?)))
}

pub fn load(cas_root: &Path, task_id: &str) -> Vec<DbBranchRecord> {
    let Ok(path) = ledger_path(cas_root, task_id) else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save(cas_root: &Path, task_id: &str, records: &[DbBranchRecord]) -> Result<(), String> {
    let path = ledger_path(cas_root, task_id)?;
    let dir = ledger_dir(cas_root);
    std::fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    let body = serde_json::to_vec_pretty(records).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|error| format!("write {}: {error}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|error| format!("write {}: {error}", path.display()))
}

/// Every task that has a ledger, with its records.
pub fn load_all(cas_root: &Path) -> Vec<(String, Vec<DbBranchRecord>)> {
    let Ok(entries) = std::fs::read_dir(ledger_dir(cas_root)) else {
        return Vec::new();
    };
    let mut out: Vec<(String, Vec<DbBranchRecord>)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let task_id = name.strip_suffix(".json")?.to_string();
            safe_task_id(&task_id).ok()?;
            let records = load(cas_root, &task_id);
            Some((task_id, records))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// ---------------------------------------------------------------------------
// Neon responses (tolerant: the MCP server has shipped several layouts)
// ---------------------------------------------------------------------------

/// The first JSON value in `text` (tool output may carry a sentence before it).
fn json_in(text: &str) -> Option<serde_json::Value> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim()) {
        return Some(value);
    }
    let start = text.find(['{', '['])?;
    let mut stream =
        serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde_json::Value>();
    stream.next()?.ok()
}

fn collect_branches(value: &serde_json::Value, out: &mut Vec<NeonBranchInfo>) {
    match value {
        serde_json::Value::Object(map) => {
            let id = map.get("id").and_then(|v| v.as_str());
            let name = map.get("name").and_then(|v| v.as_str());
            if let (Some(id), Some(name)) = (id, name)
                && id.starts_with("br-")
            {
                let flag = |key: &str| map.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
                out.push(NeonBranchInfo {
                    id: id.to_string(),
                    name: name.to_string(),
                    is_default: flag("default") || flag("is_default") || flag("primary"),
                });
                return;
            }
            for child in map.values() {
                collect_branches(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_branches(item, out);
            }
        }
        serde_json::Value::String(inner) => {
            // An MCP text envelope nests the payload as a JSON string.
            if let Some(nested) = json_in(inner) {
                collect_branches(&nested, out);
            }
        }
        _ => {}
    }
}

/// Every branch object (`id` starting `br-`, with a `name`) in a tool result.
pub fn parse_branches(text: &str) -> Vec<NeonBranchInfo> {
    let mut out = Vec::new();
    if let Some(value) = json_in(text) {
        collect_branches(&value, &mut out);
    }
    out
}

fn connection_start(text: &str) -> Option<usize> {
    ["postgresql://", "postgres://"]
        .iter()
        .filter_map(|scheme| text.find(scheme))
        .min()
}

fn connection_end(rest: &str) -> usize {
    rest.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '\\' | '<' | '>'))
        .unwrap_or(rest.len())
}

/// The first `postgres(ql)://` URL in a tool result.
pub fn extract_connection_string(text: &str) -> Option<String> {
    let start = connection_start(text)?;
    let rest = &text[start..];
    Some(rest[..connection_end(rest)].to_string())
}

/// `text` with every connection string replaced, so upstream errors can be
/// shown without leaking a password.
pub fn redact_connection_strings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = connection_start(rest) {
        out.push_str(&rest[..start]);
        out.push_str("<connection string redacted>");
        let tail = &rest[start..];
        rest = &tail[connection_end(tail)..];
    }
    out.push_str(rest);
    out
}

/// Machine code that opens the refusal for a missing Neon credential.
pub const NO_NEON_CREDENTIAL: &str = "neon_credential_missing";

/// Where neonctl keeps its stored login: `$XDG_CONFIG_HOME/neonctl`, else
/// `~/.config/neonctl` (neonctl's own `defaultDir`).
fn neonctl_login_path() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let base = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("neonctl").join("credentials.json"))
}

/// cas-b3b4a: [`NeonBranchApi`] over the `neonctl` CLI, so Cassy's own
/// branch work needs no Neon MCP upstream. The key travels in
/// `NEON_API_KEY`, never in argv; without one, neonctl uses its own stored
/// login, and with neither [`NeonCli::run`] refuses before launching it.
pub struct NeonCli {
    pub program: PathBuf,
    pub api_key: Option<String>,
}

impl NeonCli {
    /// `neonctl` on PATH, else under an nvm Node install.
    pub fn locate() -> Option<PathBuf> {
        let on_path = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|dir| dir.join("neonctl"));
        let nvm = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".nvm/versions/node"))
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|node| node.path().join("bin/neonctl"));
        on_path.chain(nvm).find(|candidate| candidate.is_file())
    }

    /// `neonctl` located on this machine, with this process's `NEON_API_KEY`
    /// when set (else neonctl's own login).
    pub fn from_env() -> Option<Self> {
        let program = Self::locate()?;
        let api_key = std::env::var("NEON_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty());
        Some(Self { program, api_key })
    }

    /// The role to connect as on `branch_id`, from the branch's own role list.
    async fn owner_role(&self, project_id: &str, branch_id: &str) -> Option<String> {
        let text = self
            .run(&["roles", "list", "--project-id", project_id, "--branch", branch_id])
            .await
            .ok()?;
        let roles = json_in(&text)?;
        let names: Vec<&str> = roles
            .as_array()?
            .iter()
            .filter_map(|role| role.get("name")?.as_str())
            .collect();
        pick_owner_role(&names)
    }

    async fn run(&self, args: &[&str]) -> Result<String, String> {
        // cas-6a52: with no key and no stored login neonctl starts browser
        // OAuth, which opens a sign-in page on the operator's desktop and
        // hangs. Refuse before it launches.
        if self.api_key.is_none() {
            let stored = neonctl_login_path();
            if !stored.as_deref().is_some_and(Path::is_file) {
                let looked = stored.map_or_else(
                    || "$XDG_CONFIG_HOME/neonctl".to_string(),
                    |path| path.display().to_string(),
                );
                return Err(format!(
                    "{NO_NEON_CREDENTIAL}: no Neon key in NEON_API_KEY and no neonctl login at {looked}; set NEON_API_KEY in the supervisor's environment or run `neonctl auth` there"
                ));
            }
        }
        let mut command = crate::bounded_process::AsyncCommand::new(&self.program);
        command
            .args(args)
            .args(["--output", "json", "--no-color", "--no-analytics"])
            .env_remove("NEON_API_KEY")
            // Defence in depth: neonctl refuses interactive auth under CI, and
            // a no-op browser opens nothing if it ever tries.
            .env("CI", "1")
            .env("BROWSER", "true")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        if let Some(key) = &self.api_key {
            command.env("NEON_API_KEY", key);
        }
        let label = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
            .await
            .map_err(|_| format!("neonctl {label} timed out after 60s"))?
            .map_err(|error| format!("could not run neonctl: {error}"))?;
        if !output.status.success() {
            let detail: String =
                redact_connection_strings(String::from_utf8_lossy(&output.stderr).trim())
                    .chars()
                    .take(400)
                    .collect();
            return Err(format!("neonctl {label} failed: {detail}"));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl NeonBranchApi for NeonCli {
    async fn list_branches(&self, project_id: &str) -> Result<Vec<NeonBranchInfo>, String> {
        Ok(parse_branches(&self.run(&["branches", "list", "--project-id", project_id]).await?))
    }

    async fn create_branch(
        &self,
        project_id: &str,
        name: &str,
        parent_id: &str,
    ) -> Result<NeonBranchInfo, String> {
        // Cost cap: a small autoscaling ceiling that suspends when idle.
        let cu = format!("0.25-{MAX_CU}");
        let text = self
            .run(&[
                "branches", "create", "--project-id", project_id, "--name", name, "--parent",
                parent_id, "--cu", &cu, "--suspend-timeout", "300",
            ])
            .await?;
        let created = parse_branches(&text);
        created
            .iter()
            .find(|branch| branch.name == name)
            .or_else(|| created.first())
            .cloned()
            .ok_or_else(|| {
                format!("neonctl branches create returned no branch id for {name}; check the Neon console for a stray branch")
            })
    }

    async fn connection_string(&self, project_id: &str, branch_id: &str) -> Result<String, String> {
        let text = match self
            .run(&["connection-string", branch_id, "--project-id", project_id])
            .await
        {
            // cas-878f: the read-only role Cassy made is a second role on the
            // branch, and this neonctl then refuses to choose one. Connect as
            // the branch's owner instead.
            Err(refusal) if refusal.contains("--role-name") => {
                let role = self.owner_role(project_id, branch_id).await.ok_or(refusal)?;
                self.run(&["connection-string", branch_id, "--project-id", project_id, "--role-name", &role])
                    .await?
            }
            other => other?,
        };
        extract_connection_string(&text)
            .ok_or_else(|| format!("neonctl connection-string returned no postgres:// URL for {branch_id}"))
    }

    async fn delete_branch(&self, project_id: &str, branch_id: &str) -> Result<(), String> {
        self.run(&["branches", "delete", branch_id, "--project-id", project_id])
            .await
            .map(|_| ())
    }

    /// cas-f205: `psql` reads the script on stdin and the login from `PG*`
    /// variables, so neither the SQL nor the connection string is in argv.
    async fn run_sql(&self, connection: &str, sql: &str) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let mut command = crate::bounded_process::AsyncCommand::new("psql");
        command
            .args(["--no-psqlrc", "--quiet", "--single-transaction", "--file=-", "-v", "ON_ERROR_STOP=1"])
            .env_remove("NEON_API_KEY")
            .envs(libpq_env(connection)?)
            .env("PGCONNECT_TIMEOUT", "15")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not run psql (install the PostgreSQL client): {error}"))?;
        let mut stdin = child.stdin.take().ok_or("psql has no stdin")?;
        stdin
            .write_all(sql.as_bytes())
            .await
            .map_err(|error| format!("could not write to psql: {error}"))?;
        drop(stdin);
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), child.wait_with_output())
            .await
            .map_err(|_| "psql timed out after 60s".to_string())?
            .map_err(|error| format!("could not run psql: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let detail: String = redact_connection_strings(String::from_utf8_lossy(&output.stderr).trim())
            .chars()
            .take(400)
            .collect();
        Err(format!("psql failed: {detail}"))
    }
}

/// The libpq variables for the login a connection string names.
fn libpq_env(connection: &str) -> Result<Vec<(&'static str, String)>, String> {
    let url = url::Url::parse(connection).map_err(|_| "the connection string is not a URL".to_string())?;
    let decode = |part: &str| {
        urlencoding::decode(part).map_or_else(|_| part.to_string(), |decoded| decoded.into_owned())
    };
    let mut env = vec![
        ("PGHOST", url.host_str().unwrap_or_default().to_string()),
        ("PGUSER", decode(url.username())),
        ("PGDATABASE", decode(url.path().trim_start_matches('/'))),
    ];
    if let Some(port) = url.port() {
        env.push(("PGPORT", port.to_string()));
    }
    if let Some(password) = url.password() {
        env.push(("PGPASSWORD", decode(password)));
    }
    for (key, value) in url.query_pairs() {
        match &*key {
            "sslmode" => env.push(("PGSSLMODE", value.into_owned())),
            "channel_binding" => env.push(("PGCHANNELBINDING", value.into_owned())),
            _ => {}
        }
    }
    Ok(env)
}

// ---------------------------------------------------------------------------
// Project binding and the parent guardrail
// ---------------------------------------------------------------------------

/// The Neon project and labelled branches recorded by `cas integrate neon`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeonProjectBinding {
    pub project_id: String,
    /// `(env label, branch id)`, e.g. `("staging", "br-…")`.
    pub labels: Vec<(String, String)>,
    pub source: PathBuf,
}

/// Read the project binding from the repo's generated Neon skill file.
pub fn project_binding(project_root: &Path) -> Result<NeonProjectBinding, String> {
    for relative in [
        ".claude/skills/neon-database/SKILL.md",
        ".cursor/skills/neon-database/SKILL.md",
    ] {
        let path = project_root.join(relative);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some((project_id, labels)) = RootAccountHost.recorded_branches(&text) {
            return Ok(NeonProjectBinding {
                project_id,
                labels,
                source: path,
            });
        }
    }
    Err(format!(
        "no Neon project is recorded for {}: run `cas integrate neon init` so the supervisor knows the project and its non-production branches",
        project_root.display()
    ))
}

/// Whether a branch is production: Neon's default branch, a branch the skill
/// file labels `production`, or one literally named `main` or `production`
/// (the same rule as the cas-d8fc SQL write guard).
pub fn is_production(binding: &NeonProjectBinding, branch: &NeonBranchInfo) -> bool {
    branch.is_default
        || binding
            .labels
            .iter()
            .any(|(label, id)| label == "production" && id == &branch.id)
        || branch.name.eq_ignore_ascii_case("main")
        || branch.name.eq_ignore_ascii_case("production")
}

/// The parent a new branch copies. With no request, the recorded `dev`
/// branch, else `staging`. A request may be a recorded label, a branch id or a
/// branch name. A production parent is always refused.
pub fn resolve_parent(
    binding: &NeonProjectBinding,
    requested: Option<&str>,
    branches: &[NeonBranchInfo],
) -> Result<NeonBranchInfo, String> {
    let label_id = |label: &str| {
        binding
            .labels
            .iter()
            .find(|(recorded, _)| recorded == label)
            .map(|(_, id)| id.clone())
    };
    let wanted = match requested.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => label_id(value).unwrap_or_else(|| value.to_string()),
        None => label_id("dev").or_else(|| label_id("staging")).ok_or_else(|| {
            format!(
                "{} records no dev or staging branch; pass branch=<a non-production branch> to name the parent",
                binding.source.display()
            )
        })?,
    };
    let parent = branches
        .iter()
        .find(|branch| branch.id == wanted || branch.name == wanted)
        .cloned()
        .ok_or_else(|| {
            format!(
                "parent branch {wanted:?} was not found in Neon project {}",
                binding.project_id
            )
        })?;
    if is_production(binding, &parent) {
        return Err(format!(
            "refused: parent {} ({}) is the production branch; a disposable branch copies dev or staging, never production",
            parent.name, parent.id
        ));
    }
    Ok(parent)
}

// ---------------------------------------------------------------------------
// The worktree env file
// ---------------------------------------------------------------------------

fn git_exclude_path(worktree: &Path) -> Option<PathBuf> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--git-path", "info/exclude"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        worktree.join(path)
    })
}

/// Keep `file` out of git: add it to the repository's `info/exclude`.
pub fn ensure_git_excluded(worktree: &Path, file: &str) -> Result<(), String> {
    let exclude = git_exclude_path(worktree)
        .ok_or_else(|| format!("{} is not a git worktree", worktree.display()))?;
    let pattern = format!("/{file}");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    if current
        .lines()
        .any(|line| line.trim() == pattern || line.trim() == file)
    {
        return Ok(());
    }
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let mut body = current;
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    body.push_str("# cas-0033: database credentials Cassy hands a worker\n");
    body.push_str(&pattern);
    body.push('\n');
    std::fs::write(&exclude, body).map_err(|error| format!("write {}: {error}", exclude.display()))
}

/// POSIX shell quoting also parses as dotenv: keep URL query separators,
/// dollars and apostrophes literal when the worker sources the file.
fn shell_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Write `body` to `path`, readable by its owner only.
fn write_private_file(path: &Path, body: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // An existing file keeps its old mode through open(); tighten it.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("chmod {}: {error}", path.display()))?;
    }
    std::io::Write::write_all(&mut file, body.as_bytes())
        .map_err(|error| format!("write {}: {error}", path.display()))
}

/// Write `.env.cas-db` (owner read/write only) and exclude it from git.
pub fn write_env_file(
    worktree: &Path,
    task_id: &str,
    branch: &NeonBranchInfo,
    connection: &str,
) -> Result<PathBuf, String> {
    ensure_git_excluded(worktree, ENV_FILE)?;
    let path = worktree.join(ENV_FILE);
    let connection = shell_quoted(connection);
    let body = format!(
        "# Disposable Neon branch for {task_id} (cas-0033). It is deleted when the task closes.\n\
         DATABASE_URL={connection}\n\
         DIRECT_URL={connection}\n\
         CAS_DB_BRANCH={}\n\
         CAS_DB_BRANCH_ID={}\n",
        branch.name, branch.id
    );
    write_private_file(&path, &body)?;
    Ok(path)
}

/// Remove the env file if it still names this branch.
pub fn remove_env_file(record: &DbBranchRecord) {
    let Ok(body) = std::fs::read_to_string(&record.env_file) else {
        return;
    };
    if body.contains(&format!("CAS_DB_BRANCH_ID={}\n", record.branch_id)) {
        let _ = std::fs::remove_file(&record.env_file);
    }
}

// ---------------------------------------------------------------------------
// The read-only production login (cas-f205)
// ---------------------------------------------------------------------------

/// Every Cassy root makes its own role on a project's production branch: `cas_readonly_` and an
/// eight-digit hex tag of this machine and root. One shared name let each root's provision
/// re-key the others' password and break their recorded logins (cas-c70f).
pub const READONLY_ROLE_PREFIX: &str = "cas_readonly_";
/// The env file that hands the read-only login to a worker's worktree.
pub const READONLY_ENV_FILE: &str = ".env.cas-prod-ro";
/// The variable that file sets.
pub const READONLY_ENV_VAR: &str = "CAS_PROD_RO_URL";

/// The read-only login for one project's production branch. The owner
/// connection that created it is never stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadonlyRecord {
    pub project_id: String,
    pub branch_id: String,
    pub url: String,
    pub created_at: DateTime<Utc>,
}

/// The role `cas_root` provisions: stable for this machine and root, different for any other.
fn readonly_role(cas_root: &Path) -> String {
    let host = hostname::get().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let root = cas_root.canonicalize().unwrap_or_else(|_| cas_root.to_path_buf());
    let digest = env_digest(format!("{host}\0{}", root.display()).as_bytes());
    format!("{READONLY_ROLE_PREFIX}{}", &digest[..8])
}

/// Whether `name` has the exact shape [`readonly_role`] makes.
pub fn is_readonly_role(name: &str) -> bool {
    name.strip_prefix(READONLY_ROLE_PREFIX)
        .is_some_and(|tag| tag.len() == 8 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The role to connect as on a branch with several: `neondb_owner`, else the only role that is
/// neither one of Cassy's read-only logins (the shared `cas_readonly` of cas-f205's first release
/// included) nor a Data API role. The rule current neonctl applies itself.
fn pick_owner_role(names: &[&str]) -> Option<String> {
    let owners: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| {
            *name != "cas_readonly"
                && !is_readonly_role(name)
                && !["authenticator", "anonymous", "authenticated"].contains(name)
        })
        .collect();
    match owners.as_slice() {
        [only] => Some((*only).to_string()),
        _ => owners.contains(&"neondb_owner").then(|| "neondb_owner".to_string()),
    }
}

/// Outside `db-branches/`, so [`load_all`] never reads it as a task ledger.
fn readonly_path(cas_root: &Path) -> PathBuf {
    cas_root.join("db-readonly.json")
}

pub fn load_readonly(cas_root: &Path) -> Option<ReadonlyRecord> {
    serde_json::from_str(&std::fs::read_to_string(readonly_path(cas_root)).ok()?).ok()
}

pub fn save_readonly(cas_root: &Path, record: &ReadonlyRecord) -> Result<(), String> {
    let body = serde_json::to_string_pretty(record).map_err(|error| error.to_string())?;
    write_private_file(&readonly_path(cas_root), &body)
}

/// The branch the skill file labels `production`.
pub fn production_branch_id(binding: &NeonProjectBinding) -> Option<&str> {
    binding
        .labels
        .iter()
        .find(|(label, _)| label == "production")
        .map(|(_, id)| id.as_str())
}

/// Whether `record` is the login for this binding's explicit production branch:
/// a project with no production branch, or another project or branch, has none.
/// A record on any other role is not one either: cas-f205's first release made the
/// shared `cas_readonly`, which [`is_readonly_role`] and the worker hook refuse.
fn login_matches(record: &ReadonlyRecord, binding: &NeonProjectBinding) -> bool {
    record.project_id == binding.project_id
        && production_branch_id(binding) == Some(record.branch_id.as_str())
        && url::Url::parse(&record.url).is_ok_and(|url| is_readonly_role(url.username()))
}

/// Whether the project has a production branch whose read-only login is not
/// recorded yet.
pub fn readonly_due(record: Option<&ReadonlyRecord>, binding: &NeonProjectBinding) -> bool {
    production_branch_id(binding).is_some() && !record.is_some_and(|record| login_matches(record, binding))
}

/// One transaction, run as the production owner: create or re-key the role,
/// grant SELECT and nothing else, then refuse (rolling everything back) if the
/// role could write or create anything. Grants are what keep a session from
/// switching `default_transaction_read_only` off.
fn readonly_role_sql(role: &str, password: &str) -> String {
    format!(
        r"DO $cas$
DECLARE
  ro constant text := '{role}';
  pw constant text := '{password}';
  item record;
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = ro) THEN
    EXECUTE format('ALTER ROLE %I WITH LOGIN PASSWORD %L', ro, pw);
  ELSE
    EXECUTE format('CREATE ROLE %I WITH LOGIN PASSWORD %L', ro, pw);
  END IF;
  EXECUTE format('ALTER ROLE %I SET default_transaction_read_only = on', ro);
  EXECUTE format('GRANT CONNECT ON DATABASE %I TO %I', current_database(), ro);
  FOR item IN
    SELECT nspname FROM pg_namespace
    WHERE nspname NOT LIKE 'pg\_%' AND nspname <> 'information_schema' AND pg_has_role(current_user, nspowner, 'USAGE')
  LOOP
    EXECUTE format('GRANT USAGE ON SCHEMA %I TO %I', item.nspname, ro);
    EXECUTE format('ALTER DEFAULT PRIVILEGES IN SCHEMA %I GRANT SELECT ON TABLES TO %I', item.nspname, ro);
  END LOOP;
  FOR item IN
    SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
      AND pg_has_role(current_user, c.relowner, 'USAGE')
  LOOP
    EXECUTE format('GRANT SELECT ON %I.%I TO %I', item.nspname, item.relname, ro);
  END LOOP;
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = ro AND (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls))
    OR EXISTS (SELECT 1 FROM pg_auth_members WHERE member = (SELECT oid FROM pg_roles WHERE rolname = ro))
    OR EXISTS (
      SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
      WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'
        AND (has_table_privilege(ro, c.oid, 'INSERT') OR has_table_privilege(ro, c.oid, 'UPDATE')
          OR has_table_privilege(ro, c.oid, 'DELETE') OR has_table_privilege(ro, c.oid, 'TRUNCATE')))
    OR EXISTS (SELECT 1 FROM pg_namespace n WHERE has_schema_privilege(ro, n.oid, 'CREATE'))
    OR has_database_privilege(ro, current_database(), 'CREATE')
  THEN
    RAISE EXCEPTION 'the % role could write or create objects; no read-only login was made', ro;
  END IF;
END
$cas$;
",
        password = password.replace('\'', "''"),
    )
}

/// `owner` with the read-only role and its password: same host, database and
/// connection options.
fn readonly_url(owner: &str, role: &str, password: &str) -> Result<String, String> {
    let mut url = url::Url::parse(owner)
        .map_err(|_| "the production connection string is not a URL".to_string())?;
    url.set_username(role)
        .and_then(|()| url.set_password(Some(password)))
        .map_err(|()| "the production connection string cannot carry a login".to_string())?;
    Ok(url.to_string())
}

/// Create or re-key the read-only role on the production branch and record its
/// login. The owner connection is used for this one call and not kept.
pub async fn provision_readonly<A: NeonBranchApi>(
    api: &A,
    cas_root: &Path,
    binding: &NeonProjectBinding,
    now: DateTime<Utc>,
) -> Result<ReadonlyRecord, String> {
    let branch_id = production_branch_id(binding).ok_or_else(|| {
        format!("{} records no production branch", binding.source.display())
    })?;
    let redact = |error: String| redact_connection_strings(&error);
    let owner = api
        .connection_string(&binding.project_id, branch_id)
        .await
        .map_err(redact)?;
    let password = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let role = readonly_role(cas_root);
    api.run_sql(&owner, &readonly_role_sql(&role, &password))
        .await
        .map_err(redact)?;
    let record = ReadonlyRecord {
        project_id: binding.project_id.clone(),
        branch_id: branch_id.to_string(),
        url: readonly_url(&owner, &role, &password)?,
        created_at: now,
    };
    save_readonly(cas_root, &record)?;
    Ok(record)
}

/// Write the read-only env file into `worktree` (owner-only, git-excluded).
fn write_readonly_env(worktree: &Path, record: &ReadonlyRecord) -> Result<PathBuf, String> {
    ensure_git_excluded(worktree, READONLY_ENV_FILE)?;
    let path = worktree.join(READONLY_ENV_FILE);
    let body = format!(
        "# Read-only production login (cas-f205). Postgres refuses writes through it.\n{READONLY_ENV_VAR}={}\n",
        shell_quoted(&record.url)
    );
    write_private_file(&path, &body)?;
    Ok(path)
}

/// The one task-start line for a worker whose project records a production
/// branch. With that branch's read-only login recorded it writes the env file
/// into `worktree` and returns the exact command; before the login exists it
/// says so and how to pick it up. `None` for any other project.
pub fn readonly_start_line(project_root: &Path, cas_root: &Path, worktree: &Path, task_id: &str) -> Option<String> {
    let binding = project_binding(project_root).ok()?;
    production_branch_id(&binding)?;
    let Some(record) = load_readonly(cas_root).filter(|record| login_matches(record, &binding)) else {
        return Some(format!(
            "Production data will be readable, read-only, once the supervisor finishes preparing the login (usually within a minute): run `task action=start id={task_id}` again then, no request needed. If this line is still here after ten minutes, tell the supervisor."
        ));
    };
    Some(match write_readonly_env(worktree, &record) {
        Ok(path) => format!(
            "Production data is readable: run `. {} && psql \"${READONLY_ENV_VAR}\"`. The login is a read-only role, so Postgres refuses writes; owner logins and neonctl credentials stay refused.",
            shell_quoted(&path.display().to_string())
        ),
        Err(error) => format!(
            "The read-only production login is ready but could not be written to your worktree ({error}); tell the supervisor."
        ),
    })
}

// ---------------------------------------------------------------------------
// Provision and teardown
// ---------------------------------------------------------------------------

/// Create one branch for `task_id`, write its env file, and record it.
pub async fn provision<A: NeonBranchApi>(
    api: &A,
    cas_root: &Path,
    binding: &NeonProjectBinding,
    task_id: &str,
    worktree: &Path,
    requested_parent: Option<&str>,
    now: DateTime<Utc>,
) -> Result<DbBranchRecord, String> {
    safe_task_id(task_id)?;
    if !worktree.is_dir() {
        return Err(format!(
            "the worktree {} does not exist, so there is nowhere to write {ENV_FILE}",
            worktree.display()
        ));
    }
    let mut records = load(cas_root, task_id);
    let live = records.iter().filter(|record| record.is_open()).count();
    if live >= MAX_LIVE_PER_TASK {
        return Err(format!(
            "{task_id} already has {live} branches (the cap is {MAX_LIVE_PER_TASK}); delete one with db_branch_delete first"
        ));
    }
    let branches = api.list_branches(&binding.project_id).await?;
    let parent = resolve_parent(binding, requested_parent, &branches)?;
    let index = next_index(
        task_id,
        branches
            .iter()
            .map(|branch| branch.name.as_str())
            .chain(records.iter().map(|record| record.name.as_str())),
    );
    let name = branch_name(task_id, index);
    let created = api
        .create_branch(&binding.project_id, &name, &parent.id)
        .await?;
    let finish = async {
        let connection = api
            .connection_string(&binding.project_id, &created.id)
            .await?;
        write_env_file(worktree, task_id, &created, &connection)
    };
    let env_file = match finish.await {
        Ok(path) => path,
        Err(error) => {
            // Never leave a branch nobody recorded.
            let cleanup = match api.delete_branch(&binding.project_id, &created.id).await {
                Ok(()) => "the new branch was deleted again".to_string(),
                Err(delete_error) => format!(
                    "deleting the new branch {} also failed ({}); delete it by hand",
                    created.id,
                    redact_connection_strings(&delete_error)
                ),
            };
            return Err(format!("{}; {cleanup}", redact_connection_strings(&error)));
        }
    };
    let env_sha256 = std::fs::read(&env_file).ok().map(|body| env_digest(&body));
    let record = DbBranchRecord {
        task_id: task_id.to_string(),
        name: created.name.clone(),
        branch_id: created.id.clone(),
        project_id: binding.project_id.clone(),
        parent_id: parent.id.clone(),
        parent_name: parent.name.clone(),
        worktree: worktree.to_path_buf(),
        env_file,
        created_at: now,
        expires_at: now + Duration::hours(TTL_HOURS),
        state: DbBranchState::Live,
        deleted_at: None,
        last_attempt_at: None,
        last_error: None,
        env_sha256,
    };
    records.push(record.clone());
    save(cas_root, task_id, &records)?;
    Ok(record)
}

/// What a teardown did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TeardownReport {
    pub deleted: Vec<DbBranchRecord>,
    pub failed: Vec<(DbBranchRecord, String)>,
}

/// Delete this task's open branches that `select` picks. Only names this task
/// owns are ever deleted.
pub async fn teardown<A: NeonBranchApi>(
    api: &A,
    cas_root: &Path,
    task_id: &str,
    select: impl Fn(&DbBranchRecord) -> bool,
    now: DateTime<Utc>,
) -> Result<TeardownReport, String> {
    let mut records = load(cas_root, task_id);
    let mut report = TeardownReport::default();
    for record in records.iter_mut() {
        if !record.is_open() || !select(record) || !owns_branch_name(task_id, &record.name) {
            continue;
        }
        record.last_attempt_at = Some(now);
        match api
            .delete_branch(&record.project_id, &record.branch_id)
            .await
        {
            Ok(()) => {
                record.state = DbBranchState::Deleted;
                record.deleted_at = Some(now);
                record.last_error = None;
                remove_env_file(record);
                report.deleted.push(record.clone());
            }
            Err(error) => {
                let error = redact_connection_strings(&error);
                record.state = DbBranchState::PendingDelete;
                record.last_error = Some(error.clone());
                report.failed.push((record.clone(), error));
            }
        }
    }
    if !report.deleted.is_empty() || !report.failed.is_empty() {
        save(cas_root, task_id, &records)?;
    }
    Ok(report)
}

/// Queue this task's open branches for the supervisor to delete, for a caller
/// that cannot reach Neon itself (a worker closing its own task).
pub fn mark_pending_delete(cas_root: &Path, task_id: &str) -> Result<Vec<DbBranchRecord>, String> {
    let mut records = load(cas_root, task_id);
    let mut marked = Vec::new();
    for record in records.iter_mut() {
        if record.state == DbBranchState::Live {
            record.state = DbBranchState::PendingDelete;
            marked.push(record.clone());
        }
    }
    if !marked.is_empty() {
        save(cas_root, task_id, &records)?;
    }
    Ok(marked)
}

/// Whether an automatic sweep should try to delete this record now: it is
/// queued, its task ended, or its worktree is gone; and a recent failure is
/// given time before the next try.
pub fn due_for_sweep(record: &DbBranchRecord, task_ended: bool, now: DateTime<Utc>) -> bool {
    if !record.is_open() {
        return false;
    }
    let wanted =
        record.state == DbBranchState::PendingDelete || task_ended || !record.worktree.exists();
    let resting = record
        .last_attempt_at
        .is_some_and(|at| now - at < Duration::seconds(RETRY_AFTER_SECS));
    wanted && !resting
}

/// `gc_report` lines for branches that outlived their task, worktree or TTL.
pub fn gc_flags(
    all: &[(String, Vec<DbBranchRecord>)],
    task_ended: impl Fn(&str) -> bool,
    now: DateTime<Utc>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (task_id, records) in all {
        for record in records.iter().filter(|record| record.is_open()) {
            let mut reasons = Vec::new();
            if record.state == DbBranchState::PendingDelete {
                reasons.push(match &record.last_error {
                    Some(error) => format!("deletion pending (last error: {error})"),
                    None => "deletion pending".to_string(),
                });
            }
            if task_ended(task_id) && record.state == DbBranchState::Live {
                reasons.push(format!("{task_id} has ended"));
            }
            if !record.worktree.exists() {
                reasons.push(format!("worktree {} is gone", record.worktree.display()));
            }
            if now > record.expires_at {
                reasons.push(format!("past its {TTL_HOURS}h TTL"));
            }
            if !reasons.is_empty() {
                out.push(format!(
                    "{} ({}) for {task_id}: {}",
                    record.name,
                    record.branch_id,
                    reasons.join("; ")
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Automatic branch at task start (cas-1163)
// ---------------------------------------------------------------------------

/// Whether a task has ended (closed, cancelled, or no longer exists).
pub fn task_ended(
    tasks: Option<&std::sync::Arc<dyn cas_store::TaskStore>>,
    task_id: &str,
) -> bool {
    match tasks.map(|store| store.get(task_id)) {
        Some(Ok(task)) => matches!(
            task.status,
            cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
        ),
        Some(Err(_)) => true,
        None => false,
    }
}

pub fn note_line(text: &str) -> String {
    format!("[{}] 🗄️ DB BRANCH {text}", Utc::now().format("%Y-%m-%d %H:%M"))
}

/// A worker's checkout: its agent record's `clone_path`, else
/// `<cas_root>/worktrees/<name>`. `worker` is an agent id or name.
pub fn worker_worktree(cas_root: &Path, worker: &str) -> Result<PathBuf, String> {
    let agent = crate::store::open_agent_store(cas_root).ok().and_then(|store| {
        store
            .get(worker)
            .ok()
            .or_else(|| store.list(None).ok()?.into_iter().find(|agent| agent.name == worker))
    });
    let name = agent.as_ref().map_or(worker.to_string(), |agent| agent.name.clone());
    let default = crate::config::worktree_root_for_cas_root(cas_root).join(&name);
    [
        agent
            .as_ref()
            .and_then(|agent| agent.metadata.get("clone_path"))
            .map(PathBuf::from),
        Some(default.clone()),
    ]
    .into_iter()
    .flatten()
    .find(|path| path.is_dir())
    .ok_or_else(|| {
        format!(
            "no worktree on disk for worker {name} (looked for clone_path metadata and {}); spawn it with isolate=true or pass target=<worker name>",
            default.display()
        )
    })
}

/// A worker has no neonctl or key; asking for its branch is one empty file per
/// task, which the supervisor's daemon turns into a branch.
pub fn requests_dir(cas_root: &Path) -> PathBuf {
    cas_root.join("db-branch-requests")
}

/// A recorded non-production parent (`dev`, else `staging`) is the condition
/// for creating a branch without being asked.
fn has_branch_parent(binding: &NeonProjectBinding) -> bool {
    binding.labels.iter().any(|(label, _)| label == "dev" || label == "staging")
}

/// The worker's task-start line about its database branch. A project with a
/// recorded `dev` or `staging` branch gets one branch per task, created by the
/// supervisor: the first start files the request, a repeat start files nothing,
/// and a task whose branch was already deleted is not given another. `None` for
/// any other project.
pub fn auto_start_line(project_root: &Path, cas_root: &Path, task_id: &str) -> Option<String> {
    if !has_branch_parent(&project_binding(project_root).ok()?) {
        return None;
    }
    let records = load(cas_root, task_id);
    if let Some(open) = records.iter().find(|record| record.is_open()) {
        return Some(format!(
            "A disposable database branch is ready: `{}` holds DATABASE_URL (git-excluded). It is deleted when this task closes.",
            open.env_file.display()
        ));
    }
    if !records.is_empty() {
        return None;
    }
    let dir = requests_dir(cas_root);
    let path = dir.join(safe_task_id(task_id).ok()?);
    std::fs::create_dir_all(&dir).ok()?;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    Some(format!(
        "A disposable database branch for this task is being created: `{ENV_FILE}` appears in your worktree within about a minute, then it is deleted when the task closes. No request to the supervisor is needed."
    ))
}

/// Supervisor side of [`auto_start_line`]: provision one branch for every
/// requested task that is still running and has none. Each request is removed
/// once handled, whatever the outcome; a failed one is asked for again by the
/// worker's next task start.
pub async fn fulfil<A: NeonBranchApi>(
    api: &A,
    cas_root: &Path,
    task_ended: impl Fn(&str) -> bool,
    worktree_of: impl Fn(&str) -> Result<PathBuf, String>,
    now: DateTime<Utc>,
) -> Vec<(String, Result<DbBranchRecord, String>)> {
    let requested: Vec<String> = std::fs::read_dir(requests_dir(cas_root))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|task_id| safe_task_id(task_id).is_ok())
        .collect();
    let mut results = Vec::new();
    for task_id in requested {
        let outcome = if task_ended(task_id.as_str()) || !load(cas_root, &task_id).is_empty() {
            None
        } else {
            Some(match cas_root.parent().map(project_binding) {
                Some(Ok(binding)) => match worktree_of(&task_id) {
                    Ok(worktree) => {
                        provision(api, cas_root, &binding, &task_id, &worktree, None, now).await
                    }
                    Err(error) => Err(error),
                },
                Some(Err(error)) => Err(error),
                None => Err("the Cassy root has no project directory".to_string()),
            })
        };
        let _ = std::fs::remove_file(requests_dir(cas_root).join(&task_id));
        if let Some(outcome) = outcome {
            results.push((task_id, outcome));
        }
    }
    results
}

/// The supervisor daemon's periodic call: no-op unless this is the supervisor,
/// a request is waiting and `neonctl` is installed (requests stay queued when
/// it is not). One run at a time per process, so a slow Neon call is not
/// repeated by the next tick.
pub async fn fulfil_pending(cas_root: &Path) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::Release);
        }
    }
    let waiting = std::fs::read_dir(requests_dir(cas_root)).is_ok_and(|mut entries| entries.next().is_some());
    if !waiting || !crate::harness_policy::is_supervisor_from_env() {
        return;
    }
    let Some(api) = NeonCli::from_env() else { return };
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _running = Running;
    let tasks = crate::store::open_task_store(cas_root).ok();
    let results = fulfil(
        &api,
        cas_root,
        |task_id| task_ended(tasks.as_ref(), task_id),
        |task_id| {
            let assignee = tasks
                .as_ref()
                .and_then(|store| store.get(task_id).ok())
                .and_then(|task| task.assignee)
                .ok_or_else(|| format!("{task_id} has no assignee, so there is no worktree for {ENV_FILE}"))?;
            worker_worktree(cas_root, &assignee)
        },
        Utc::now(),
    )
    .await;
    for (task_id, outcome) in results {
        let text = match outcome {
            Ok(record) => format!(
                "created {} ({}) from {} for this task at start; {} holds DATABASE_URL (mode 600, git-excluded). It is deleted when {task_id} closes.",
                record.name, record.branch_id, record.parent_name, record.env_file.display()
            ),
            Err(error) => format!(
                "automatic branch for {task_id} not created: {}; the worker's next task start asks again.",
                redact_connection_strings(&error)
            ),
        };
        if let Some(store) = &tasks
            && let Err(error) = store.append_note(&task_id, &note_line(&text))
        {
            tracing::warn!(%task_id, %error, "cas-1163: automatic db branch note not recorded");
        }
    }
}

/// One `db_branch_show` line. Never includes the connection string.
pub fn render_record(record: &DbBranchRecord) -> String {
    let state = match record.state {
        DbBranchState::Live => "live".to_string(),
        DbBranchState::PendingDelete => match &record.last_error {
            Some(error) => format!("deletion pending (last error: {error})"),
            None => "deletion pending".to_string(),
        },
        DbBranchState::Deleted => format!(
            "deleted {}",
            record
                .deleted_at
                .map(|at| at.to_rfc3339())
                .unwrap_or_default()
        ),
    };
    format!(
        "  {} ({}) from {} ({}) in project {}: {state}; env file {}; created {}, expires {}",
        record.name,
        record.branch_id,
        record.parent_name,
        record.parent_id,
        record.project_id,
        record.env_file.display(),
        record.created_at.to_rfc3339(),
        record.expires_at.to_rfc3339(),
    )
}

/// Only the supervisor holds the Neon credential. A worker asks for a branch
/// with a blocker message instead.
// gate-audit[is_supervisor]: input Derived authenticated role used to enforce H-45; never an optional override.
pub fn role_gate(is_supervisor: bool, action: &str) -> Result<(), String> {
    if is_supervisor {
        Ok(())
    } else {
        Err(crate::gates::tag("H-45", format!(
            "coordination {action} rejected: only the supervisor provisions or deletes database branches, and connection strings never reach a worker through MCP. Ask for one with `coordination action=message target=supervisor blocker=true summary=\"db branch for <task-id>\" message=\"db branch for <task-id>: <why>\"`; the supervisor's db_branch_create writes {ENV_FILE} into your worktree."
        )))
    }
}

/// Neon fixtures shared with the `cas` application's tests
/// (`cas-cli/src/delivery_app_tests/db_branch.rs`): a stubbed Neon API,
/// a project binding and a cas root with a git worktree. Never built into
/// a release.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::{NeonBranchApi, NeonBranchInfo, NeonCli, NeonProjectBinding};

    /// A stubbed Neon: a branch list, and a log of every mutation.
    #[derive(Default)]
    pub struct StubNeon {
        pub branches: Mutex<Vec<NeonBranchInfo>>,
        pub created: Mutex<Vec<(String, String)>>,
        pub deleted: Mutex<Vec<String>>,
        pub connection: Option<String>,
        pub fail_connection: bool,
        pub fail_delete: bool,
        /// Every script `run_sql` was handed, with the connection it ran on.
        pub sql: Mutex<Vec<(String, String)>>,
        /// When set, the owner connection comes from this (fake) neonctl.
        pub via_neonctl: Option<NeonCli>,
    }

    pub const CONNECTION: &str = "postgresql://owner:s3cret@ep-x.neon.tech/neondb?sslmode=require";

    impl StubNeon {
        pub fn with(branches: &[(&str, &str, bool)]) -> Self {
            Self {
                branches: Mutex::new(
                    branches
                        .iter()
                        .map(|(id, name, is_default)| NeonBranchInfo {
                            id: id.to_string(),
                            name: name.to_string(),
                            is_default: *is_default,
                        })
                        .collect(),
                ),
                ..Self::default()
            }
        }
    }

    impl NeonBranchApi for StubNeon {
        async fn list_branches(&self, _project_id: &str) -> Result<Vec<NeonBranchInfo>, String> {
            Ok(self.branches.lock().unwrap().clone())
        }
        async fn create_branch(
            &self,
            _project_id: &str,
            name: &str,
            parent_id: &str,
        ) -> Result<NeonBranchInfo, String> {
            let branch = NeonBranchInfo {
                id: format!("br-new-{}", self.created.lock().unwrap().len() + 1),
                name: name.to_string(),
                is_default: false,
            };
            self.created
                .lock()
                .unwrap()
                .push((name.to_string(), parent_id.to_string()));
            self.branches.lock().unwrap().push(branch.clone());
            Ok(branch)
        }
        async fn connection_string(
            &self,
            project_id: &str,
            branch_id: &str,
        ) -> Result<String, String> {
            if let Some(cli) = &self.via_neonctl {
                return cli.connection_string(project_id, branch_id).await;
            }
            if self.fail_connection {
                Err(format!("upstream said no for {CONNECTION}"))
            } else {
                Ok(self.connection.clone().unwrap_or_else(|| CONNECTION.to_string()))
            }
        }
        async fn run_sql(&self, connection: &str, sql: &str) -> Result<(), String> {
            self.sql.lock().unwrap().push((connection.to_string(), sql.to_string()));
            Ok(())
        }
        async fn delete_branch(&self, _project_id: &str, branch_id: &str) -> Result<(), String> {
            if self.fail_delete {
                return Err("neon is down".to_string());
            }
            self.deleted.lock().unwrap().push(branch_id.to_string());
            self.branches
                .lock()
                .unwrap()
                .retain(|branch| branch.id != branch_id);
            Ok(())
        }
    }

    pub fn binding() -> NeonProjectBinding {
        NeonProjectBinding {
            project_id: "proj-1".to_string(),
            labels: vec![
                ("production".to_string(), "br-prod".to_string()),
                ("staging".to_string(), "br-staging".to_string()),
                ("dev".to_string(), "br-dev".to_string()),
            ],
            source: PathBuf::from(".claude/skills/neon-database/SKILL.md"),
        }
    }

    pub fn neon() -> StubNeon {
        StubNeon::with(&[
            ("br-prod", "main", true),
            ("br-staging", "staging", false),
            ("br-dev", "dev", false),
        ])
    }

    /// A cas root and a real git worktree for the env file.
    pub fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let cas_root = tmp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let status = crate::bounded_process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&worktree)
            .status()
            .unwrap();
        assert!(status.success());
        (tmp, cas_root, worktree)
    }
}

#[cfg(test)]
#[path = "db_branch_tests.rs"]
mod tests;
