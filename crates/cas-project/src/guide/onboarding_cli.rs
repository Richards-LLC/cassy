//! The process boundary for onboarding: fixed `hitchhiker project` and `sync` calls with a cleared environment.
//! Only an approved apply's read-only vault check gets a 1Password token, and only the project's own.
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use cas_runtime::bounded_process::{Command, Deadline, run_command, run_command_with_stdin};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{GuideError, onboarding::VaultStatus};
use crate::store::known_repos::local_git_probe;

pub(super) const AUTH: GuideError = GuideError::Unsafe { reason: "Hitchhiker requires authorized noninteractive access. Check host authentication and preview again" };
pub(super) const UNVERIFIED: GuideError = GuideError::Io { reason: "could not be verified after apply. Preview again before retrying" };
const CREDENTIAL_URL: GuideError = GuideError::Unsafe { reason: "a Git remote URL holds a sign-in or query that may be a credential. Use a plain HTTPS or SSH address with a Git credential helper, and try again" };
const BAD_PLAN: GuideError = GuideError::Io { reason: "could not be previewed. Check Hitchhiker and the configured hub" };
const CONFLICT: GuideError = GuideError::Conflict { reason: "sharing was refused. Check the Guide branch, upstream and pending changes, then preview again" };

pub(super) struct Plan {
    pub revision: Option<String>,
    pub changed: Vec<String>,
    pub vaults: Vec<VaultStatus>,
}

pub(super) struct Applied {
    pub revision: String,
    pub pushed: bool,
}

/// Only serialized into the private approval digest. Never print remote URLs.
#[derive(PartialEq, Serialize)]
pub(super) struct Destination {
    branch: String,
    fetch: Vec<String>,
    push: Vec<String>,
}

fn git(hub: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let cap = Duration::from_secs(5);
    let output = run_command(local_git_probe(hub).args(args), Deadline::after(cap), cap).ok()?;
    output.status.success().then_some(output.stdout)
}

impl Destination {
    /// The hub's branch and effective origin. Local Git only, so a credential in any remote's URL is refused before
    /// Hitchhiker or the network sees it. Every remote counts, because a plain `git fetch` may contact any of them.
    pub fn read(hub: &Path) -> Result<Option<Self>, GuideError> {
        if !hub.join(".git").exists() {
            return Ok(None);
        }
        let Some(remotes) = git(hub, &["remote", "-v"]) else { return Ok(None) };
        let (mut fetch, mut push) = (Vec::new(), Vec::new());
        for line in String::from_utf8_lossy(&remotes).lines() {
            let (name, url) = line.split_once('\t').unwrap_or(("", line));
            let (url, kind) = url.rsplit_once(" (").unwrap_or((url, ""));
            if has_credential(url) {
                return Err(CREDENTIAL_URL);
            }
            if name == "origin" {
                if kind.starts_with("fetch") { &mut fetch } else { &mut push }.push(url.to_owned());
            }
        }
        let branch = git(hub, &["symbolic-ref", "--quiet", "HEAD"])
            .and_then(|head| Some(std::str::from_utf8(&head).ok()?.trim_end().strip_prefix("refs/heads/")?.to_owned()));
        let Some(branch) = branch else { return Ok(None) };
        // Hitchhiker's status fetches the branch's upstream, which can be a bare URL that `git remote` never lists.
        let upstream = git(hub, &["config", "--get", &format!("branch.{branch}.remote")]);
        let origin = upstream.is_some_and(|name| name.trim_ascii_end() == b"origin");
        Ok(origin.then_some(Self { branch, fetch, push }))
    }

    fn unchanged(&self, hub: &Path) -> bool {
        Self::read(hub).is_ok_and(|now| now.as_ref() == Some(self))
    }
}

/// Only a plain address passes. An SSH login name such as `git@` is not a credential, but over any other transport a
/// user name can itself be the token. A query, a fragment or a `helper::` address can carry one under any name.
pub(super) fn has_credential(url: &str) -> bool {
    if super::is_credential(url) {
        return true;
    }
    let helper = url.split_once("::").is_some_and(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)));
    let (scheme, rest) = url.split_once("://").unwrap_or(("ssh", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let local = scheme.eq_ignore_ascii_case("file") || !url.contains("://") && !authority.contains(':');
    let ssh = ["ssh", "git+ssh", "ssh+git"].iter().any(|name| scheme.eq_ignore_ascii_case(name));
    let login = authority.rsplit_once('@').map(|(login, _)| login);
    helper || !local && (rest.contains(['?', '#']) || login.is_some_and(|login| !ssh || login.contains([':', '%'])))
}

pub(super) struct Hitchhiker<'a> {
    executable: PathBuf,
    hub: &'a Path,
    pub destination: Option<Destination>,
}

impl<'a> Hitchhiker<'a> {
    pub fn discover(hub: &'a Path, root: &Path, destination: Option<Destination>) -> Result<Option<Self>, GuideError> {
        let trusted = |path: &Path| {
            if !path.is_absolute() {
                return None;
            }
            let path = path.canonicalize().ok()?;
            if !path.is_file() || path.starts_with(root) || path.starts_with(hub) {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = path.metadata().ok()?.permissions().mode();
                if mode & 0o111 == 0 || mode & 0o022 != 0 {
                    return None;
                }
            }
            Some(path)
        };
        if let Some(path) = std::env::var_os("HITCHHIKER_BIN").filter(|path| !path.is_empty()) {
            let executable = trusted(Path::new(&path)).ok_or(GuideError::Unsafe {
                reason: "HITCHHIKER_BIN must name a trusted absolute executable outside both checkouts",
            })?;
            return Ok(Some(Self { executable, hub, destination }));
        }
        let home = dirs::home_dir();
        let local = [".local/bin", ".cargo/bin"].into_iter().filter_map(|dir| Some(home.as_ref()?.join(dir)));
        let system = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from);
        let executable = local.chain(system).find_map(|dir| trusted(&dir.join("hitchhiker")));
        Ok(executable.map(|executable| Self { executable, hub, destination }))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.executable);
        command.current_dir(self.hub).env_clear()
            .env("HITCHHIKER_HUB", self.hub)
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .arg("--non-interactive")
            .args(args);
        if let Some(home) = dirs::home_dir() {
            command.env("HOME", home);
        }
        // Hitchhiker needs scratch space, and a sandboxed session may only write to this folder.
        if let Some(dir) = std::env::var_os("TMPDIR") {
            command.env("TMPDIR", dir);
        }
        command
    }

    // Only the explicit publishing action and its remote readback may use host SSH.
    fn allow_host_ssh(command: &mut Command) {
        if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
            command.env("SSH_AUTH_SOCK", socket);
        }
    }

    fn run(&self, command: &mut Command, input: Option<&[u8]>) -> Option<Output> {
        let stdin = match input {
            Some(bytes) => {
                let mut file = tempfile::tempfile().ok()?;
                file.write_all(bytes).ok()?;
                file.rewind().ok()?;
                Stdio::from(file)
            }
            None => Stdio::null(),
        };
        let cap = Duration::from_secs(30);
        run_command_with_stdin(command, Deadline::after(cap), cap, stdin).ok()
    }

    pub fn supported(&self) -> bool {
        let Some(output) = self.run(&mut self.command(&["capabilities", "--json"]), None) else { return false };
        let Ok(info) = serde_json::from_slice::<Value>(&output.stdout) else { return false };
        output.status.success() && info["schema_version"] == 1 && info["hub_env"] == "HITCHHIKER_HUB"
            && info["features"].as_array().is_some_and(|features| {
                ["opaque_project_revision", "create_only", "noninteractive_secrets_guard", "scoped_sync_push"].iter()
                    .all(|feature| features.iter().any(|f| f == feature))
            })
    }

    fn project(&self, action: &str, slug: &str, root: &Path) -> Command {
        let mut command = self.command(&["project", action, slug, "--json", "--hub"]);
        command.arg(self.hub).arg("--checkout").arg(root).args(["--input-json", "-"]);
        command
    }

    /// With the project's own 1Password token, also asks whether its vaults exist. Without one they stay unverified.
    pub fn plan(&self, slug: &str, root: &Path, input: &[u8], create: bool, token: Option<&str>) -> Result<Plan, GuideError> {
        let mut command = self.project("plan", slug, root);
        if create {
            command.arg("--create-only");
        }
        if let Some(token) = token {
            command.arg("--check-vaults").env("OP_SERVICE_ACCOUNT_TOKEN", token);
        }
        let result = self.run(&mut command, Some(input)).ok_or(BAD_PLAN)?;
        if !result.status.success() {
            return Err(refusal(&result, BAD_PLAN));
        }
        let plan: Value = serde_json::from_slice(&result.stdout).map_err(|_| BAD_PLAN)?;
        if plan["schema_version"] != 1 || plan["slug"] != slug || plan["valid"] != true {
            return Err(BAD_PLAN);
        }
        if plan["exists"] != !create || plan["would_create"] != create {
            return Err(GuideError::Stale);
        }
        let revision = match plan.get("revision") {
            Some(Value::Null) if create => None,
            Some(Value::String(token)) if !create && valid_revision(token) => Some(token.clone()),
            _ => return Err(BAD_PLAN),
        };
        let changed = plan["changed_fields"].as_array().ok_or(BAD_PLAN)?.iter().map(|value| {
            value.as_str().filter(|name| !super::is_credential(name) && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.[]".contains(&c)))
                .map(str::to_owned).ok_or(BAD_PLAN)
        }).collect::<Result<_, _>>()?;
        let mut vaults = Vec::new();
        for role in ["dev", "prod"] {
            let vault = &plan["vaults"][role];
            let name = format!("ps-{slug}-{role}");
            if vault["name"] != name {
                return Err(BAD_PLAN);
            }
            let state = match vault["state"].as_str() {
                Some("unchecked") => "unverified",
                Some(state @ ("already_exists" | "no_access" | "missing")) => state,
                _ => return Err(BAD_PLAN),
            };
            vaults.push(VaultStatus { name, state: state.into() });
        }
        Ok(Plan { revision, changed, vaults })
    }

    pub fn apply(&self, slug: &str, root: &Path, input: &[u8], plan: &Plan, infra: bool, sync: bool) -> Result<Applied, GuideError> {
        let retry = sync && !infra && plan.changed.is_empty() && plan.revision.is_some();
        // Only the scoped operations can check staging and the rest of the registry
        // atomically with the write. Never substitute a broad sync push or pull.
        let mut command = if retry {
            let mut cmd = self.command(&["project", "apply", slug, "--sync-only", "--json", "--hub"]);
            cmd.arg(self.hub);
            cmd
        } else {
            let mut cmd = self.project("apply", slug, root);
            if infra { cmd.arg("--save-infra"); }
            if sync { cmd.arg("--sync-push"); }
            cmd
        };
        if let Some(expected) = &plan.revision {
            command.args(["--expected-revision", expected]);
        } else {
            command.arg("--create-only");
        }
        if sync {
            self.status().ok_or(CONFLICT)?;
            Self::allow_host_ssh(&mut command);
        }
        let result = self.run(&mut command, (!retry).then_some(input)).ok_or(UNVERIFIED)?;
        let success = result.status.success();
        let body = if success {
            serde_json::from_slice::<Value>(&result.stdout).map_err(|_| UNVERIFIED)?
        } else {
            // Git may write diagnostics before HHG prints its final one-line refusal.
            let refusal_line = result.stderr.rsplit(|&b| b == b'\n').find(|line| !line.trim_ascii().is_empty());
            let error = refusal_line.and_then(|line| serde_json::from_slice::<Value>(line).ok()).unwrap_or_default();
            if !sync || result.status.code() != Some(6) || error["code"] != "sync_conflict" || error["saved_locally"] != true || error["synced"] != false {
                return Err(refusal(&result, UNVERIFIED));
            }
            error
        };
        let expected_sync = if sync { "synced" } else { "skipped" };
        if body.get("revision_before") != Some(&serde_json::json!(plan.revision))
            || retry && body["revision_before"] != body["revision_after"]
            || success && (body["schema_version"] != 1 || body["slug"] != slug
                || body["infra_snapshot_saved"] != infra || body["sync"] != expected_sync
                || body["changed_fields"] != serde_json::json!(plan.changed)) {
            return Err(UNVERIFIED);
        }
        let revision = body["revision_after"].as_str().filter(|s| valid_revision(s)).ok_or(UNVERIFIED)?.to_owned();
        Ok(Applied { revision, pushed: sync && success })
    }

    pub fn inspect(&self, root: &Path) -> Result<Value, GuideError> {
        // Without --save, HHG identifies this local report by the checkout folder.
        let mut command = self.command(&["infra"]);
        command.arg(root).arg("--json");
        let output = self.run(&mut command, None).ok_or(BAD_PLAN)?;
        let report: Value = serde_json::from_slice(&output.stdout).map_err(|_| BAD_PLAN)?;
        if !output.status.success() || report["slug"].as_str() != root.file_name().and_then(|name| name.to_str()) {
            return Err(BAD_PLAN);
        }
        Ok(report)
    }

    pub fn validate(&self) -> bool {
        self.run(self.command(&["validate"]).arg(self.hub.join("projects.yaml")), None)
            .is_some_and(|result| result.status.success())
    }

    /// Both the initial publish and a sync-only retry must target the origin we read back.
    fn status(&self) -> Option<Status> {
        let target = self.destination.as_ref()?;
        if target.fetch.len() != 1 || target.fetch != target.push {
            return None;
        }
        let mut command = self.command(&["sync", "status", "--json", "--hub"]);
        Self::allow_host_ssh(&mut command);
        let output = self.run(command.arg(self.hub), None).filter(|result| result.status.success())?;
        let status: Status = serde_json::from_slice(&output.stdout).ok()?;
        if !status.is_git_repo || status.branch != target.branch || status.upstream != format!("origin/{}", status.branch)
            || status.last_synced_at.is_empty() {
            return None;
        }
        target.unchanged(self.hub).then_some(status)
    }

    // A non-pruning fetch leaves tracking refs behind for deleted remote branches.
    fn advertised_commit(&self) -> Option<String> {
        let status = self.status().filter(Status::clean)?;
        let reference = format!("refs/heads/{}", status.branch);
        let mut command = local_git_probe(self.hub);
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .args(["-c", "credential.interactive=false", "ls-remote", "--exit-code", "--refs", "origin", &reference]);
        Self::allow_host_ssh(&mut command);
        let output = self.run(&mut command, None).filter(|result| result.status.success())?;
        let (oid, name) = std::str::from_utf8(&output.stdout).ok()?.trim_end().split_once('\t')?;
        (name == reference && matches!(oid.len(), 40 | 64) && oid.bytes().all(|c| c.is_ascii_hexdigit())
            && self.destination.as_ref()?.unchanged(self.hub)).then(|| oid.to_owned())
    }

    pub fn synced(&self, slug: &str) -> bool {
        let Some(commit) = self.advertised_commit() else { return false };
        [super::FILE, &format!("guide/infra/{slug}.json")].iter().all(|path| {
            let blob = format!("{commit}:{path}");
            git(self.hub, &["cat-file", "blob", &blob])
                .is_some_and(|bytes| std::fs::read(self.hub.join(path)).is_ok_and(|local| local == bytes))
        })
    }
}

fn valid_revision(revision: &str) -> bool {
    revision.strip_prefix("sha256:").is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn refusal(result: &Output, fallback: GuideError) -> GuideError {
    match result.status.code() {
        Some(2) => GuideError::invalid("project", "was refused by Hitchhiker. Check the proposed fields and preview again"),
        Some(3 | 4) => GuideError::Stale,
        Some(5) => AUTH,
        Some(6) => CONFLICT,
        _ => fallback,
    }
}

#[derive(Deserialize)]
struct Status {
    is_git_repo: bool,
    state: String,
    branch: String,
    upstream: String,
    ahead: u64,
    behind: u64,
    dirty_hub_files: Vec<String>,
    last_synced_at: String,
}

impl Status {
    fn clean(&self) -> bool {
        matches!(self.state.as_str(), "synced" | "non_hub_changes")
            && self.ahead == 0 && self.behind == 0 && self.dirty_hub_files.is_empty()
    }
}

/// A Guide inventory is a saved per-project report, independent of deployment platforms.
pub(super) fn inventory(hub: &Path, slug: &str) -> Result<Option<Value>, GuideError> {
    let invalid = GuideError::Unsafe { reason: "the Guide infrastructure snapshot path or project is invalid" };
    let mut path = hub.to_owned();
    for part in ["guide", "infra", &format!("{slug}.json")] {
        path.push(part);
        match path.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if !meta.is_symlink() => {}
            _ => return Err(invalid),
        }
    }
    let snapshot: Value = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).ok_or_else(|| invalid.clone())?;
    if snapshot["schema_version"] != 1 || snapshot["slug"] != slug || snapshot["report"]["slug"] != slug {
        return Err(invalid);
    }
    Ok(Some(snapshot))
}
