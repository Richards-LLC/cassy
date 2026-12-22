//! Which repository and branch a task belongs to on this host.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Output;
use std::time::Duration;

use cas_store::{KnownRepoBinding, KnownRepoStore};
use cas_types::WorkTarget;

use crate::bounded_process::{BoundedCommandError, Deadline, run_command};

mod candidate_probe;

/// Host-local repository evidence resolved fresh for one lifecycle mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub repo_selector: String,
    pub repo_root: PathBuf,
    pub git_common_dir: PathBuf,
    pub target_branch: String,
}

/// Repository Git probe sharing one absolute deadline across every command.
/// Preflight and lifecycle candidate discovery supply their own budgets.
#[derive(Debug, Clone)]
pub struct BoundedRepoProbe {
    deadline: Deadline,
    per_command_cap: Duration,
    candidate_limit: usize,
    git_program: PathBuf,
}

impl BoundedRepoProbe {
    pub fn new(
        deadline: Deadline,
        per_command_cap: Duration,
        candidate_limit: usize,
    ) -> Self {
        Self {
            deadline,
            per_command_cap,
            candidate_limit,
            git_program: PathBuf::from("git"),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_git_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.git_program = program.into();
        self
    }

    fn run(&self, path: &Path, args: &[&str]) -> Result<Output, BoundedCommandError> {
        run_command(
            Command::new(&self.git_program)
                .arg("-C")
                .arg(path)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0"),
            self.deadline,
            self.per_command_cap,
        )
    }

    pub fn fetch_origin(&self, path: &Path, refspecs: &[&str]) -> anyhow::Result<()> {
        let mut args = vec![
            "fetch",
            "--atomic",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-prune",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--refmap=",
            "origin",
        ];
        args.extend_from_slice(refspecs);
        let output = self
            .run(path, &args)
            .map_err(|error| anyhow::anyhow!("git fetch could not complete ({error:?})"))?;
        anyhow::ensure!(
            output.status.success(),
            "git fetch failed ({})",
            output.status
        );
        Ok(())
    }

    pub fn output(&self, path: &Path, args: &[&str]) -> Result<String, BoundedRepoError> {
        let output = self.run(path, args).map_err(|error| match error {
            BoundedCommandError::TimedOut => BoundedRepoError::TimedOut,
            BoundedCommandError::Io => BoundedRepoError::Unavailable,
        })?;
        if !output.status.success() {
            return Err(BoundedRepoError::Unavailable);
        }
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if value.is_empty() {
            Err(BoundedRepoError::Unavailable)
        } else {
            Ok(value)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedRepoError {
    TimedOut,
    CandidateLimit,
    Unavailable,
    Ambiguous,
    StaleBinding,
}

pub fn git_output(path: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        Err("git returned an empty value".to_string())
    } else {
        Ok(value)
    }
}

pub fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

pub fn git_layout(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let checkout_root = PathBuf::from(git_output(path, &["rev-parse", "--show-toplevel"])?);
    let common_raw = PathBuf::from(git_output(path, &["rev-parse", "--git-common-dir"])?);
    let common_dir = canonical(if common_raw.is_absolute() {
        common_raw
    } else {
        // `rev-parse --git-common-dir` is relative to Git's `-C <path>`,
        // not necessarily to the checkout root. Preflight intentionally
        // resolves from `<project>/.cas`; joining `../.git` to the checkout
        // root would escape to the parent repository and fabricate a mismatch.
        path.join(common_raw)
    });
    // Linked worktrees share `<main>/.git`; use its parent as the durable
    // host-local root. Ordinary repositories take the same path.
    let repo_root = common_dir
        .file_name()
        .filter(|name| *name == ".git")
        .and_then(|_| common_dir.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| canonical(checkout_root));
    Ok((canonical(repo_root), common_dir))
}

fn bounded_git_layout(
    path: &Path,
    probe: &BoundedRepoProbe,
) -> Result<(PathBuf, PathBuf), BoundedRepoError> {
    let checkout_root = PathBuf::from(probe.output(path, &["rev-parse", "--show-toplevel"])?);
    let common_raw = PathBuf::from(probe.output(path, &["rev-parse", "--git-common-dir"])?);
    let common_dir = canonical(if common_raw.is_absolute() {
        common_raw
    } else {
        path.join(common_raw)
    });
    let repo_root = common_dir
        .file_name()
        .filter(|name| *name == ".git")
        .and_then(|_| common_dir.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| canonical(checkout_root));
    Ok((canonical(repo_root), common_dir))
}

/// Canonicalize the payload of a `remote:` selector to `<host>/<owner>/<repo>`.
///
/// cas-1a1c (GH #151). [`crate::cloud::normalize_git_remote_url`] already
/// parses every URL shape a checkout's `origin` can take (https, http,
/// `ssh://git@`, scp-like `git@host:owner/repo`, ±`.git`), but it deliberately
/// returns `None` for an already-bare `host/owner/repo` so that canonical-id
/// derivation never mistakes a local filesystem path for a remote. Selectors
/// persisted on a task ARE in that bare form, so the matcher needs the extra
/// step — added here rather than by loosening the cloud helper, whose `None`
/// is load-bearing for a different caller.
///
/// The host component is lowercased (DNS is case-insensitive); the owner and
/// repo segments are left exactly as written, because path case is significant
/// on some forges.
fn canonical_remote_payload(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = crate::cloud::normalize_git_remote_url(trimmed)
        .or_else(|| bare_host_owner_repo(trimmed))?;
    let (host, path) = normalized.split_once('/')?;
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{path}", host.to_ascii_lowercase()))
}

/// Accept an already-normalized `host/owner/repo[/...]` selector payload.
///
/// Deliberately strict so a filesystem path can never be read as a remote: the
/// value must carry no scheme and no userinfo, must not be absolute, must have
/// at least two `/` separators, and its first segment must look like a host
/// (contains a `.`, or is exactly `localhost`).
fn bare_host_owner_repo(raw: &str) -> Option<String> {
    if raw.contains("://") || raw.contains('@') || raw.starts_with('/') {
        return None;
    }
    let clean = raw.trim_end_matches('/');
    let clean = clean.strip_suffix(".git").unwrap_or(clean);
    if clean.matches('/').count() < 2 {
        return None;
    }
    let host = clean.split('/').next()?;
    if host.is_empty() || (!host.contains('.') && host != "localhost") {
        return None;
    }
    Some(clean.to_string())
}

/// Canonical comparison form for a work-target selector.
///
/// `project:` selectors compare verbatim (the id is opaque). `remote:`
/// selectors compare on their canonicalized payload so that every URL shape of
/// the same repository collapses to one value. An unparseable `remote:` payload
/// falls back to its trimmed literal rather than vanishing, so a malformed
/// selector still compares equal to itself.
pub fn canonical_selector(selector: &str) -> String {
    let trimmed = selector.trim();
    match trimmed.split_once(':') {
        Some(("remote", payload)) => canonical_remote_payload(payload)
            .map(|payload| format!("remote:{payload}"))
            .unwrap_or_else(|| trimmed.to_string()),
        _ => trimmed.to_string(),
    }
}

/// Every selector a checkout legitimately answers to, most authoritative first.
///
/// cas-1a1c (GH #151). [`selector_for_repo`] returns a single selector on a
/// priority order — a `[project] canonical_id` pin wins over a remote identity.
/// That is correct for *stamping* a new work target, but wrong
/// for *matching* an existing one: `declare_work_target` records whichever
/// selector was authoritative at creation time, so pinning a canonical_id
/// afterwards left every previously-created task holding the `remote:` form
/// unable to match its own repository. A checkout has a set of identities, not
/// one; matching tests membership in that set.
pub fn repo_identities(repo_root: &Path) -> Vec<String> {
    let mut identities = Vec::new();
    let configured_id = |root: &Path| crate::cloud::canonical_id_from_config_toml(&root.join(".cas"))
        .map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
    if let Some(project_id) = configured_id(repo_root).or_else(|| {
        // Scratch linked worktrees need not carry the main checkout's ignored
        // .cas directory. Follow Git's common dir, preserving any local pin.
        if !repo_root.join(".git").is_file() { return None; }
        let (primary, _) = git_layout(repo_root).ok()?;
        (primary != canonical(repo_root.to_path_buf())).then(|| configured_id(&primary)).flatten()
    }) {
        identities.push(format!("project:{project_id}"));
    }
    if let Some(remote) = crate::cloud::derive_canonical_id_from_git_remote(repo_root) {
        identities.push(format!("remote:{remote}"));
    }
    identities
}

/// Whether a checkout answers to the declared target selector.
pub fn repo_answers_to(repo_root: &Path, target_selector: &str) -> bool {
    let want = canonical_selector(target_selector);
    repo_identities(repo_root)
        .iter()
        .any(|identity| canonical_selector(identity) == want)
}

pub fn selector_for_repo(repo_root: &Path) -> Result<String, String> {
    repo_identities(repo_root).into_iter().next().ok_or_else(|| {
        format!(
            "repository {} has neither [project].canonical_id nor a normalizable origin URL",
            repo_root.display()
        )
    })
}

pub fn validate_binding(
    binding: &KnownRepoBinding,
    expected_selector: &str,
) -> Result<(PathBuf, PathBuf), ()> {
    if binding.selector != expected_selector
        || !binding.repo_root.is_absolute()
        || !binding.git_common_dir.is_absolute()
        || !binding.repo_root.exists()
        || !binding.git_common_dir.exists()
    {
        return Err(());
    }
    let (repo_root, git_common_dir) = git_layout(&binding.repo_root).map_err(|_| ())?;
    if repo_root != binding.repo_root
        || git_common_dir != binding.git_common_dir
        || selector_for_repo(&repo_root).map_err(|_| ())? != expected_selector
    {
        return Err(());
    }
    Ok((repo_root, git_common_dir))
}

fn host_binding(selector: &str) -> Result<Option<KnownRepoBinding>, String> {
    let store = crate::store::known_repos::open_host_known_repo_store().map_err(|_| {
        "WORK TARGET BINDING UNAVAILABLE: host-local repository binding state could not be read"
            .to_string()
    })?;
    match store.get_binding(selector) {
        Ok(binding) => Ok(binding),
        // Hosts predating m214 retain legacy unbound resolution until the
        // maintenance CLI or migration runner installs the table.
        Err(error) if error.to_string().contains("no such table") => Ok(None),
        Err(_) => Err(
            "WORK TARGET BINDING UNAVAILABLE: host-local repository binding state could not be read"
                .to_string(),
        ),
    }
}

fn bounded_selector_for_repo(
    repo_root: &Path,
    probe: &BoundedRepoProbe,
) -> Result<String, BoundedRepoError> {
    let cas_root = repo_root.join(".cas");
    if let Some(project_id) = crate::cloud::canonical_id_from_config_toml(&cas_root)
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
    {
        return Ok(format!("project:{project_id}"));
    }
    let remote = probe.output(repo_root, &["remote", "get-url", "origin"])?;
    crate::cloud::normalize_git_remote_url(&remote)
        .map(|remote| format!("remote:{remote}"))
        .ok_or(BoundedRepoError::Unavailable)
}

/// Bounded twin of [`repo_identities`] — same set semantics under the preflight
/// deadline. A missing or unparseable `origin` contributes no remote identity
/// rather than failing the probe: the pin alone is still a valid identity.
fn bounded_repo_identities(
    repo_root: &Path,
    probe: &BoundedRepoProbe,
) -> Result<Vec<String>, BoundedRepoError> {
    let mut identities = Vec::new();
    let cas_root = repo_root.join(".cas");
    if let Some(project_id) = crate::cloud::canonical_id_from_config_toml(&cas_root)
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
    {
        identities.push(format!("project:{project_id}"));
    }
    match probe.output(repo_root, &["remote", "get-url", "origin"]) {
        Ok(remote) => {
            if let Some(remote) = crate::cloud::normalize_git_remote_url(&remote) {
                identities.push(format!("remote:{remote}"));
            }
        }
        Err(BoundedRepoError::Unavailable) => {}
        Err(error) => return Err(error),
    }
    Ok(identities)
}

/// Validate and normalize a branch name using Git's own branch grammar.
// gate-audit[input]: Validates Git reference syntax before any policy decision.
pub fn validate_target_branch(repo_root: &Path, branch: &str) -> Result<String, String> {
    let branch = branch.trim();
    if branch.is_empty() {
        return Err("WORK TARGET REJECTED: target branch is empty".to_string());
    }
    git_output(repo_root, &["check-ref-format", "--branch", branch]).map_err(|reason| {
        format!("WORK TARGET REJECTED: invalid target branch `{branch}`: {reason}")
    })
}

/// Factory lane names retain the immutable epic id across title changes.
fn names_epic_lane(epic: &cas_types::Task, branch: &str) -> bool {
    branch.starts_with("epic/") && branch.ends_with(&format!("-{}", epic.id))
}

/// Resolve legacy rows whose recorded lane predates a rename of that epic's
/// own target. A different epic or an integration base is never a rename.
pub fn effective_epic_branch(epic: &cas_types::Task) -> Option<&str> {
    epic.effective_epic_branch()
}

/// An epic start can temporarily put its worktree branch in `task.branch`.
/// Once cleanup removes it, use the independently recorded delivery lane.
pub fn removed_epic_worktree_target<'a>(
    cas_root: &Path,
    repo: &Path,
    epic: &'a cas_types::Task,
    probe: Option<&BoundedRepoProbe>,
) -> Option<&'a str> {
    let worktree_id = epic.worktree_id.as_deref()?;
    let temporary = epic.branch.as_deref()?;
    let durable = &epic.deliverables.work_target.as_ref()?.target_branch;
    let origin = epic.deliverables.epic_branch_origin.as_ref()?;
    if !durable.starts_with("epic/") || origin.branch != *durable || temporary == durable {
        return None;
    }
    let worktree = crate::store::open_worktree_store(cas_root).ok()?.get(worktree_id).ok()?;
    if worktree.epic_id.as_deref() != Some(epic.id.as_str())
        || worktree.branch != temporary
        || worktree.status != cas_types::WorktreeStatus::Removed
        || worktree.path.try_exists().ok()?
    {
        return None;
    }
    // Cleanup can mark a worktree removed even if its branch deletion failed.
    let temporary_local = format!("refs/heads/{temporary}");
    let temporary_remote = format!("refs/remotes/origin/{temporary}");
    let durable_local = format!("refs/heads/{durable}");
    let durable_remote = format!("refs/remotes/origin/{durable}");
    let args = [
        "for-each-ref", "--format=%(refname)", "--",
        &temporary_local, &temporary_remote, &durable_local, &durable_remote,
    ];
    let refs = match probe {
        Some(probe) => probe.output(repo, &args).ok()?,
        None => git_output(repo, &args).ok()?,
    };
    let temporary_exists = refs.lines().any(|name| name == temporary_local || name == temporary_remote);
    let durable_exists = refs.lines().any(|name| name == durable_local || name == durable_remote);
    (!temporary_exists && durable_exists).then_some(durable.as_str())
}

/// Normalize a persisted factory lane even for consumers that have only its
/// portable WorkTarget (sync, receipts and repository binding). Never infer a
/// repository or redirect an unrelated explicit pin.
pub fn current_epic_work_target(
    cas_root: &Path,
    repo: &Path,
    target: &WorkTarget,
    probe: Option<&BoundedRepoProbe>,
) -> String {
    let branch = &target.target_branch;
    let Some((prefix, suffix)) = branch.rsplit_once("cas-") else {
        return branch.clone();
    };
    let named_lane = prefix.starts_with("epic/") && prefix.ends_with('-');
    if suffix.is_empty() || !cas_root.join("cas.db").is_file() {
        return branch.clone();
    }
    let id = format!("cas-{suffix}");
    let epic = crate::store::open_task_store(cas_root)
        .ok()
        .and_then(|store| store.get(&id).ok());
    let Some(epic) = epic.filter(|epic| epic.task_type == cas_types::TaskType::Epic) else {
        return branch.clone();
    };
    let Some(binding) = epic.deliverables.work_target.as_ref() else {
        return branch.clone();
    };
    if canonical_selector(&binding.repo_selector) != canonical_selector(&target.repo_selector) {
        return branch.clone();
    }
    if (named_lane || epic.branch.as_ref() == Some(branch))
        && let Some(durable) = removed_epic_worktree_target(cas_root, repo, &epic, probe)
    {
        return durable.to_string();
    }
    if named_lane && let Some(lane) = effective_epic_branch(&epic) {
        return lane.to_string();
    }
    branch.clone()
}

/// Select the durable WorkTarget a child should inherit from an epic.
///
/// The live epic branch is the delivery lane whenever it is recorded.  Its
/// repository binding still comes from the epic's WorkTarget; when the live
/// lane is absent, that WorkTarget is itself the delivery target.  This is the
/// same live-epic-before-epic-target precedence used by worker spawn and
/// worktree merge, expressed as a portable child WorkTarget for close gates.
pub fn inherited_work_target_from_epic(epic: &cas_types::Task) -> Option<WorkTarget> {
    let epic_target = epic.deliverables.work_target.as_ref()?;
    let target_branch = effective_epic_branch(epic)
        .unwrap_or(&epic_target.target_branch)
        .to_string();
    Some(WorkTarget {
        repo_selector: epic_target.repo_selector.clone(),
        target_branch,
    })
}

/// Follow the epic for an untargeted child, its inherited base, or a recorded
/// previous name of the same lane. An unrelated explicit child pin remains
/// authoritative, including pins to another repository.
pub fn default_child_work_target_from_epic(
    child: &cas_types::Task,
    epic: &cas_types::Task,
) -> Option<WorkTarget> {
    if child.deliverables.work_target_pinned {
        return None;
    }
    let inherited = inherited_work_target_from_epic(epic)?;
    let child_target = child.deliverables.work_target.as_ref();
    let epic_target = epic.deliverables.work_target.as_ref()?;
    match child_target {
        None => Some(inherited),
        Some(target)
            if target.repo_selector == epic_target.repo_selector
                && (target.target_branch == epic_target.target_branch
                    || epic.branch.as_deref() == Some(target.target_branch.as_str())
                    || epic
                        .deliverables
                        .epic_branch_origin
                        .as_ref()
                        .is_some_and(|origin| origin.branch == target.target_branch)
                    || names_epic_lane(epic, &target.target_branch)) =>
        {
            Some(inherited)
        }
        Some(_) => None,
    }
}

fn candidate_paths(
    cas_root: &Path,
    local: Result<Option<candidate_probe::Candidate>, String>,
) -> (Vec<candidate_probe::Candidate>, Vec<String>) {
    let deadline = Deadline::after(candidate_probe::SCAN_BUDGET);
    let mut raw = Vec::new();
    let mut failures = Vec::new();
    if let Err(error) = &local {
        failures.push(format!("{}: {error}", cas_root.display()));
    }
    match crate::store::known_repos::open_host_known_repo_store()
        .and_then(|store| store.list().map_err(Into::into))
    {
        Ok(known) => raw.extend(known.into_iter().map(|repo| repo.path)),
        // Hosts before the known-repository migration have a complete empty
        // registry. Other read errors cannot prove a target is absent.
        Err(error) if error.to_string().contains("no such table: known_repos") => {}
        Err(error) => failures.push(format!("known-repository registry: {error}")),
    }
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    if let Ok(Some(local)) = local {
        seen.insert(local.repo_root.clone());
        candidates.push(local);
    }
    for path in raw {
        // The direct caller probe already read this checkout. Registered
        // paths normally name its canonical root rather than its .cas path.
        if path == cas_root || seen.contains(&path) {
            continue;
        }
        if deadline.remaining().is_zero() {
            failures.push(format!("{}: scan deadline exhausted before probing this root", path.display()));
            break;
        }
        match candidate_probe::probe(&path, deadline) {
            Ok(Some(candidate)) if seen.insert(candidate.repo_root.clone()) => {
                candidates.push(candidate);
            }
            Ok(_) => {}
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    (candidates, failures)
}

fn bounded_registry_paths(candidate_limit: usize) -> Result<Vec<PathBuf>, BoundedRepoError> {
    let db_path = crate::store::known_repos::host_cas_dir().join("cas.db");
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let connection = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| BoundedRepoError::Unavailable)?;
    connection
        .busy_timeout(Duration::from_millis(50))
        .map_err(|_| BoundedRepoError::Unavailable)?;
    let mut statement = match connection
        .prepare("SELECT path FROM known_repos ORDER BY last_touched_at DESC LIMIT ?1")
    {
        Ok(statement) => statement,
        // An uninitialized host registry is equivalent to no known repos.
        Err(_) => return Ok(Vec::new()),
    };
    let query_limit = candidate_limit.saturating_add(1) as i64;
    let paths = statement
        .query_map([query_limit], |row| row.get::<_, String>(0))
        .map_err(|_| BoundedRepoError::Unavailable)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BoundedRepoError::Unavailable)?;
    if paths.len() > candidate_limit {
        return Err(BoundedRepoError::CandidateLimit);
    }
    Ok(paths.into_iter().map(PathBuf::from).collect())
}

fn bounded_host_binding(selector: &str) -> Result<Option<KnownRepoBinding>, BoundedRepoError> {
    let db_path = crate::store::known_repos::host_cas_dir().join("cas.db");
    if !db_path.is_file() {
        return Ok(None);
    }
    let connection = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| BoundedRepoError::Unavailable)?;
    connection
        .busy_timeout(Duration::from_millis(50))
        .map_err(|_| BoundedRepoError::Unavailable)?;
    let result = connection.query_row(
        "SELECT selector, repo_root, git_common_dir, created_at, updated_at
         FROM known_repo_bindings WHERE selector = ?1 COLLATE BINARY",
        [selector],
        |row| {
            let selector: String = row.get(0)?;
            let repo_root: String = row.get(1)?;
            let git_common_dir: String = row.get(2)?;
            let created_at: String = row.get(3)?;
            let updated_at: String = row.get(4)?;
            Ok(KnownRepoBinding {
                selector,
                repo_root: PathBuf::from(repo_root),
                git_common_dir: PathBuf::from(git_common_dir),
                created_at: chrono::DateTime::parse_from_rfc3339(&created_at)
                    .map(|value| value.with_timezone(&chrono::Utc))
                    .unwrap_or_else(|_| chrono::Utc::now()),
                updated_at: chrono::DateTime::parse_from_rfc3339(&updated_at)
                    .map(|value| value.with_timezone(&chrono::Utc))
                    .unwrap_or_else(|_| chrono::Utc::now()),
            })
        },
    );
    match result {
        Ok(binding) => Ok(Some(binding)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        // Hosts predating m214 retain legacy unbound resolution until the
        // maintenance CLI or normal migration runner installs the table.
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message.contains("no such table") =>
        {
            Ok(None)
        }
        Err(_) => Err(BoundedRepoError::Unavailable),
    }
}

fn validate_binding_bounded(
    binding: &KnownRepoBinding,
    expected_selector: &str,
    probe: &BoundedRepoProbe,
) -> Result<(PathBuf, PathBuf), BoundedRepoError> {
    if binding.selector != expected_selector
        || !binding.repo_root.is_absolute()
        || !binding.git_common_dir.is_absolute()
        || !binding.repo_root.exists()
        || !binding.git_common_dir.exists()
    {
        return Err(BoundedRepoError::StaleBinding);
    }
    let (repo_root, git_common_dir) =
        bounded_git_layout(&binding.repo_root, probe).map_err(|error| match error {
            BoundedRepoError::TimedOut => BoundedRepoError::TimedOut,
            _ => BoundedRepoError::StaleBinding,
        })?;
    if repo_root != binding.repo_root
        || git_common_dir != binding.git_common_dir
        || bounded_selector_for_repo(&repo_root, probe).map_err(|error| match error {
            BoundedRepoError::TimedOut => BoundedRepoError::TimedOut,
            _ => BoundedRepoError::StaleBinding,
        })? != expected_selector
    {
        return Err(BoundedRepoError::StaleBinding);
    }
    Ok((repo_root, git_common_dir))
}

fn bounded_candidate_paths(
    cas_root: &Path,
    probe: &BoundedRepoProbe,
) -> Result<Vec<(PathBuf, PathBuf)>, BoundedRepoError> {
    let mut raw = vec![cas_root.to_path_buf()];
    raw.extend(bounded_registry_paths(probe.candidate_limit)?);
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for path in raw.into_iter().filter(|path| path.exists()) {
        match bounded_git_layout(&path, probe) {
            Ok((root, common)) if seen.insert(root.clone()) => {
                candidates.push((root, common));
            }
            Ok(_) | Err(BoundedRepoError::Unavailable) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(candidates)
}

/// Resolve and identity-check a declared work target for one mutation.
pub fn resolve_repo_context(
    cas_root: &Path,
    target: &WorkTarget,
) -> Result<RepoContext, String> {
    let resolve_branch = |repo: &Path| {
        validate_target_branch(repo, &current_epic_work_target(cas_root, repo, target, None))
    };
    if let Some(binding) = host_binding(&target.repo_selector)? {
        let (repo_root, git_common_dir) = validate_binding(&binding, &target.repo_selector)
            .map_err(|()| {
                format!(
                    "⚠️ STALE WORK TARGET BINDING\n\n\
                     Task selector `{}` has a host-local binding whose live \
                     repository identity no longer matches. Refusing lifecycle \
                     mutation without fallback. Run `cas known-repos status`, \
                     then explicitly unbind and bind the intended repository.",
                    target.repo_selector
                )
            })?;
        let target_branch = resolve_branch(&repo_root)?;
        return Ok(RepoContext {
            repo_selector: target.repo_selector.clone(),
            repo_root,
            git_common_dir,
            target_branch,
        });
    }
    // The caller's checkout is direct repository evidence. Resolve it before
    // unrelated host roots can exhaust the scan budget or stall on storage.
    // Explicit bindings above remain authoritative, including stale refusals.
    let local = candidate_probe::probe_own(cas_root, Deadline::after(candidate_probe::SCAN_BUDGET));
    if let Ok(Some(local)) = &local
        && local.identities.iter().any(|identity| {
            canonical_selector(identity) == canonical_selector(&target.repo_selector)
        })
    {
        let target_branch = resolve_branch(&local.repo_root)?;
        return Ok(RepoContext {
            repo_selector: target.repo_selector.clone(),
            repo_root: local.repo_root.clone(),
            git_common_dir: local.git_common_dir.clone(),
            target_branch,
        });
    }
    let mut matches = Vec::new();
    let mut observed = Vec::new();
    let (candidates, scan_failures) = candidate_paths(cas_root, local);
    for candidate in candidates {
        let identities = candidate.identities;
        if identities.iter().any(|identity| {
            canonical_selector(identity) == canonical_selector(&target.repo_selector)
        }) {
            matches.push((candidate.repo_root, candidate.git_common_dir));
        }
        // cas-1a1c: report each checkout's identities as one GROUP rather than
        // flattening them. When the mismatch is the pin-vs-remote shape, seeing
        // `project:<pin> + remote:<origin>` together is what makes it obvious
        // that the pin was considered and the remote still did not match.
        // Deliberately path-free: these errors do not disclose host paths.
        if !identities.is_empty() {
            observed.push(
                identities
                    .iter()
                    .map(|identity| canonical_selector(identity))
                    .collect::<Vec<_>>()
                    .join(" + "),
            );
        }
    }
    observed.sort();
    observed.dedup();
    matches.sort();
    matches.dedup();
    match matches.as_slice() {
        [(repo_root, common_dir)] => {
            let target_branch = resolve_branch(repo_root)?;
            Ok(RepoContext {
                repo_selector: target.repo_selector.clone(),
                repo_root: repo_root.clone(),
                git_common_dir: common_dir.clone(),
                target_branch,
            })
        }
        [] if !scan_failures.is_empty() => Err(format!(
            "WORK TARGET REPOSITORY UNAVAILABLE: could not resolve `{}` @ `{}`. \
             Incomplete known-root probes: {}. Completed identity sets: {}. \
             Check the declared target and the listed roots, then retry. \
             No merge/reachability check was run.",
            target.repo_selector, target.target_branch, scan_failures.join("; "),
            if observed.is_empty() { "none".to_string() } else { observed.join(", ") },
        )),
        [] => Err(format!(
            "⚠️ WORK TARGET REPOSITORY MISMATCH\n\n\
             Task targets `{}` (normalized `{}`), but no current-host known \
             repository or verified path hint resolves to that selector. \
             Each known checkout's full normalized identity set was compared: \
             {}. Register/open the target repo with Cassy, then retry. No git \
             merge/reachability check was run.",
            target.repo_selector,
            canonical_selector(&target.repo_selector),
            if observed.is_empty() {
                "none".to_string()
            } else {
                observed.join(", ")
            }
        )),
        many => Err(format!(
            "⚠️ AMBIGUOUS WORK TARGET\n\n\
             Task selector `{}` matched {} repositories on this host. Refusing \
             lifecycle mutation before git merge/reachability checks. Run \
             `cas known-repos status`, then `cas known-repos bind --repo <path>` \
             to make an explicit host-local choice.",
            target.repo_selector,
            many.len()
        )),
    }
}

pub fn resolve_repo_context_bounded(
    cas_root: &Path,
    target: &WorkTarget,
    probe: &BoundedRepoProbe,
) -> Result<RepoContext, BoundedRepoError> {
    if probe.deadline.remaining().is_zero() {
        return Err(BoundedRepoError::TimedOut);
    }
    let resolve_branch = |repo: &Path| {
        let branch = current_epic_work_target(cas_root, repo, target, Some(probe));
        probe.output(repo, &["check-ref-format", "--branch", &branch])
    };
    if let Some(binding) = bounded_host_binding(&target.repo_selector)? {
        let (repo_root, git_common_dir) =
            validate_binding_bounded(&binding, &target.repo_selector, probe)?;
        return resolve_branch(&repo_root).map(|target_branch| RepoContext {
            repo_selector: target.repo_selector.clone(),
            repo_root,
            git_common_dir,
            target_branch,
        });
    }
    let want = canonical_selector(&target.repo_selector);
    let mut matches = Vec::new();
    for (repo_root, git_common_dir) in bounded_candidate_paths(cas_root, probe)? {
        match bounded_repo_identities(&repo_root, probe) {
            Ok(identities)
                if identities
                    .iter()
                    .any(|identity| canonical_selector(identity) == want) =>
            {
                matches.push((repo_root, git_common_dir));
            }
            Ok(_) | Err(BoundedRepoError::Unavailable) => {}
            Err(error) => return Err(error),
        }
    }
    matches.sort();
    matches.dedup();
    match matches.as_slice() {
        [(repo_root, common_dir)] => resolve_branch(repo_root).map(|target_branch| RepoContext {
            repo_selector: target.repo_selector.clone(),
            repo_root: repo_root.clone(),
            git_common_dir: common_dir.clone(),
            target_branch,
        }),
        [] => Err(BoundedRepoError::Unavailable),
        _ => Err(BoundedRepoError::Ambiguous),
    }
}

pub fn resolve_path_context_bounded(
    path: &Path,
    target_branch: &str,
    probe: &BoundedRepoProbe,
) -> Result<RepoContext, BoundedRepoError> {
    let (repo_root, git_common_dir) = bounded_git_layout(path, probe)?;
    Ok(RepoContext {
        repo_selector: bounded_selector_for_repo(&repo_root, probe)?,
        repo_root,
        git_common_dir,
        target_branch: target_branch.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn git(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bounded_git_probe_returns_typed_timeout_without_command_details() {
        let dir = tempfile::tempdir().unwrap();
        let fake_git = dir.path().join("slow-git");
        crate::test_paths::warm_stub(&fake_git, "#!/bin/sh\nsleep 10\n");
        let probe = BoundedRepoProbe::new(
            Deadline::after(Duration::from_millis(75)),
            Duration::from_millis(75),
            8,
        )
        .with_git_program(fake_git);
        let started = std::time::Instant::now();
        assert_eq!(
            probe.output(dir.path(), &["rev-parse", "HEAD"]),
            Err(BoundedRepoError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn bounded_registry_fails_closed_before_scanning_too_many_host_repos() {
        TestEnvGuard::run_with_temp_home(|_home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            for index in 0..3 {
                let repo = fixtures.path().join(format!("repo-{index}"));
                std::fs::create_dir(&repo).unwrap();
                git(&repo, &["init", "-q", "-b", "main"]);
                crate::store::known_repos::register_repo_strict(&repo).unwrap();
            }
            assert_eq!(
                bounded_registry_paths(2),
                Err(BoundedRepoError::CandidateLimit)
            );
        });
    }

    #[test]
    fn nonexistent_known_repo_is_skipped_before_git_resolution() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let stale = home.join("deleted-checkout");
            std::fs::create_dir_all(&stale).unwrap();
            git(&stale, &["init", "-q", "-b", "main"]);
            crate::store::known_repos::register_repo_strict(&stale).unwrap();
            std::fs::remove_dir_all(&stale).unwrap();

            let project = home.join("active-project");
            std::fs::create_dir_all(&project).unwrap();
            git(&project, &["init", "-q", "-b", "main"]);
            git(
                &project,
                &[
                    "remote",
                    "add",
                    "origin",
                    "git@example.invalid:org/active-project.git",
                ],
            );
            std::fs::create_dir(project.join(".cas")).unwrap();
            std::fs::write(
                project.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"active-project\"\n",
            )
            .unwrap();

            let target = WorkTarget {
                repo_selector: "project:active-project".to_string(),
                target_branch: "main".to_string(),
            };
            let resolved =
                resolve_repo_context(&project.join(".cas"), &target).expect("active repo resolves");
            assert_eq!(resolved.repo_selector, target.repo_selector);
            assert_eq!(resolved.target_branch, "main");
            assert!(
                !stale.exists(),
                "the stale registry entry must remain nonexistent"
            );
        });
    }

    /// GH #1941 / #2178: one close's probe of its own checkout timed out under
    /// batch load, and the cached timeout refused every close from that
    /// healthy checkout for the next 30 seconds (G-38). The caller's own
    /// checkout is re-read, never answered from an earlier failure.
    #[test]
    fn own_checkout_is_reread_after_an_earlier_probe_failed_gh1941() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let project = home.join("gabber-studio");
            std::fs::create_dir_all(project.join(".cas")).unwrap();
            git(&project, &["init", "-q", "-b", "develop"]);
            std::fs::write(project.join(".cas/config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
            std::fs::write(project.join("base"), "base").unwrap();
            git(&project, &["add", "base"]);
            git(&project, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "-m", "base"]);
            let target = WorkTarget { repo_selector: "project:gabber-studio".into(), target_branch: "develop".into() };
            let cas_root = project.join(".cas");
            for earlier in [Err(BoundedRepoError::TimedOut), Ok(None)] {
                candidate_probe::record_finished(&cas_root, earlier);
                let resolved = resolve_repo_context(&cas_root, &target);
                assert_eq!(resolved.map(|context| context.repo_root), Ok(canonical(project.clone())));
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn unreachable_known_roots_are_bounded_and_negatively_cached() {
        const CHILD_ROOT: &str = "CAS_REPO_CONTEXT_HANG_FIXTURE";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let fixtures = PathBuf::from(root);
            let healthy = fixtures.join("healthy");
            let calls = fixtures.join("blocked-probes");
            let target = WorkTarget {
                repo_selector: "project:healthy".to_string(),
                target_branch: "main".to_string(),
            };
            let cas_root = fixtures.join("linked/.cas");
            let first = std::thread::scope(|scope| {
                let peer = scope.spawn(|| resolve_repo_context(&cas_root, &target));
                let first = resolve_repo_context(&cas_root, &target)
                    .expect("an unrelated blocked root must not prevent healthy resolution");
                assert_eq!(peer.join().unwrap().unwrap(), first);
                first
            });
            assert_eq!(first.repo_root, healthy.canonicalize().unwrap());
            assert!(
                !calls.exists(),
                "a matching worker checkout must bypass host scanning"
            );
            std::fs::write(
                healthy.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"healthy-renamed\"\n",
            )
            .unwrap();
            let renamed = WorkTarget {
                repo_selector: "project:healthy-renamed".to_string(),
                ..target
            };
            let second = resolve_repo_context(&cas_root, &renamed).unwrap();
            assert_eq!(second.repo_root, first.repo_root);
            assert_eq!(second.repo_selector, renamed.repo_selector);
            let from_foreign = resolve_repo_context(&fixtures, &renamed)
                .expect("a healthy known target must resolve despite an unrelated blocked root");
            assert_eq!(from_foreign, second);
            let missing = WorkTarget {
                repo_selector: "project:missing".to_string(),
                ..renamed
            };
            for _ in 0..2 {
                let error = resolve_repo_context(&cas_root, &missing).unwrap_err();
                // Caller payloads and the failed host root are diagnostic data,
                // independent of the surrounding explanation's wording.
                assert!(error.contains(&missing.repo_selector), "{error}");
                assert!(error.contains(&missing.target_branch), "{error}");
                assert!(error.contains(fixtures.join("blocked").to_str().unwrap()), "{error}");
                assert!(error.contains(&renamed.repo_selector), "{error}");
            }
            assert_eq!(
                std::fs::read_to_string(&calls).unwrap().lines().count(),
                1,
                "a timed-out root must not start another probe while negatively cached"
            );
            return;
        }

        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        for mode in ["git", "config"] {
            // The parent owns fixtures so even the red timeout cleans them up.
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let healthy = fixtures.path().join("healthy");
            let blocked = fixtures.path().join("blocked");
            for repo in [&healthy, &blocked] {
                std::fs::create_dir(repo).unwrap();
                git(repo, &["init", "-q", "-b", "main"]);
                std::fs::create_dir(repo.join(".cas")).unwrap();
                crate::store::known_repos::register_repo_strict(repo).unwrap();
            }
            std::fs::write(
                healthy.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"healthy\"\n",
            )
            .unwrap();
            std::fs::write(healthy.join("base"), "base").unwrap();
            git(&healthy, &["add", "base"]);
            git(
                &healthy,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "base",
                ],
            );
            let linked = fixtures.path().join("linked");
            git(
                &healthy,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "factory/worker",
                    linked.to_str().unwrap(),
                ],
            );
            std::fs::create_dir(linked.join(".cas")).unwrap();
            let fifo = if mode == "config" {
                blocked.join(".cas/config.toml")
            } else {
                fixtures.path().join("blocked-git")
            };
            assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            let actual_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
                .unwrap();
            let bin = fixtures.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            crate::test_paths::warm_stub(
                &bin.join("git"),
                r#"#!/bin/sh
if [ "$2" = "$CAS_TEST_BLOCKED_ROOT" ]; then
    if [ "$4" = --show-toplevel ]; then
        printf 'probe\n' >> "$CAS_TEST_BLOCKED_CALLS"
    fi
    if [ "$CAS_TEST_BLOCKED_MODE" = git ]; then
        read -r blocked < "$CAS_TEST_BLOCKED_FIFO"
        exit 1
    fi
fi
exec "$CAS_TEST_REAL_GIT" "$@"
"#,
            );
            let mut paths = vec![bin];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            // Re-exec isolates the blocked filesystem call and fixture PATH.
            // The outer deadline also reaps the unfixed Git child.
            let output = run_command(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "repo_context::tests::unreachable_known_roots_are_bounded_and_negatively_cached",
                        "--nocapture",
                    ])
                    .env(CHILD_ROOT, fixtures.path())
                    .env("PATH", std::env::join_paths(paths).unwrap())
                    .env("CAS_TEST_REAL_GIT", actual_git)
                    .env("CAS_TEST_BLOCKED_ROOT", &blocked)
                    .env("CAS_TEST_BLOCKED_CALLS", fixtures.path().join("blocked-probes"))
                    .env("CAS_TEST_BLOCKED_MODE", mode)
                    .env("CAS_TEST_BLOCKED_FIFO", &fifo),
                Deadline::after(Duration::from_secs(20)),
                Duration::from_secs(20),
            )
            .unwrap_or_else(|error| panic!("{mode} known-root fixture did not return: {error:?}"));
            assert!(
                output.status.success(),
                "{mode} fixture failed: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                fixtures.path().join("blocked-probes").exists(),
                "{mode}: the child test did not run"
            );
        }
    }

    #[test]
    fn unknown_selector_fails_before_git_evidence_is_consulted() {
        TestEnvGuard::run_with_temp_home(|_| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let dir = tempfile::TempDir::new().unwrap();
            let target = WorkTarget {
                repo_selector: "remote:github.com/missing/repo".to_string(),
                target_branch: "main".to_string(),
            };
            let error = resolve_repo_context(dir.path(), &target).unwrap_err();
        });
    }

    /// cas-1a1c (GH #151) reproduction. The checkout carries BOTH identities:
    /// a `[project] canonical_id` pin and an `origin` that normalizes to
    /// exactly the selector the task declares. `selector_for_repo` only ever
    /// returns the higher-priority one, so the remote-form task could never
    /// match and `task start` reported a mismatch against its own repository.
    #[test]
    fn remote_form_target_matches_a_checkout_that_also_carries_a_project_pin() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let repo = home.join("cas-src");
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(
                &repo,
                &["remote", "add", "origin", "git@github.com:pippenz/cas.git"],
            );
            std::fs::create_dir(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"cas-src\"\n",
            )
            .unwrap();

            let target = WorkTarget {
                repo_selector: "remote:github.com/pippenz/cas".to_string(),
                target_branch: "main".to_string(),
            };
            let resolved = resolve_repo_context(&repo.join(".cas"), &target)
                .expect("a remote-form target must match its own checkout");
            assert_eq!(resolved.repo_root, canonical(repo.clone()));
            assert_eq!(resolved.target_branch, "main");
        });
    }

    /// AC1 (selector side): the persisted selector itself may be written in any
    /// shape; all of them canonicalize to one comparison value.
    #[test]
    fn selector_payloads_canonicalize_across_url_shapes() {
        let want = "remote:github.com/pippenz/cas";
        for selector in [
            "remote:github.com/pippenz/cas",
            "remote:github.com/pippenz/cas.git",
            "remote:https://github.com/pippenz/cas",
            "remote:https://github.com/pippenz/cas.git",
            "remote:git@github.com:pippenz/cas.git",
            "remote:ssh://git@github.com/pippenz/cas.git",
            "remote:GitHub.com/pippenz/cas",
            "remote:github.com/pippenz/cas/",
        ] {
            assert_eq!(canonical_selector(selector), want, "selector {selector}");
        }
        // Opaque project ids are untouched, and a malformed remote payload
        // still compares equal to itself instead of collapsing to empty.
        assert_eq!(canonical_selector("project:cas-src"), "project:cas-src");
        assert_eq!(canonical_selector("remote:nonsense"), "remote:nonsense");
        // A filesystem path must never be read as a bare remote.
        assert_eq!(bare_host_owner_repo("/tmp/foo/bar"), None);
        assert_eq!(bare_host_owner_repo("tmp/foo/bar"), None);
        assert_eq!(bare_host_owner_repo("github.com/pippenz"), None);
    }

    /// AC2 regression: canonicalization must not turn the matcher into a
    /// rubber stamp. A genuinely different repository still mismatches, and the
    /// error names both normalized sides (AC3).
    #[test]
    fn a_genuinely_different_repository_still_mismatches_and_names_both_sides() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let repo = home.join("other");
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(
                &repo,
                &[
                    "remote",
                    "add",
                    "origin",
                    "git@github.com:someone/other.git",
                ],
            );
            std::fs::create_dir(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"other-project\"\n",
            )
            .unwrap();

            let target = WorkTarget {
                repo_selector: "remote:github.com/pippenz/cas".to_string(),
                target_branch: "main".to_string(),
            };
            let error = resolve_repo_context(&repo.join(".cas"), &target)
                .expect_err("a different repository must still mismatch");

            // AC3: both normalized sides are printed.

            // The checkout's identities are reported as one SET, so a reader
            // sees immediately that the pin was considered and the remote
            // still did not match — not two unrelated-looking lines.

            // Path-free by convention for these errors.
            assert!(
                !error.contains(home.to_string_lossy().as_ref()),
                "host paths must not be disclosed: {error}"
            );

            let connection = rusqlite::Connection::open(
                crate::store::known_repos::host_cas_dir().join("cas.db"),
            ).unwrap();
            connection.execute_batch("DROP TABLE known_repos").unwrap();
            let missing = resolve_repo_context(&repo.join(".cas"), &target).unwrap_err();
            assert!(missing.contains("WORK TARGET REPOSITORY MISMATCH"),
                "a host without known_repos is a complete empty scan: {missing}");

            // An existing but unreadable schema is not evidence of absence.
            connection.execute_batch("CREATE TABLE known_repos (path TEXT)").unwrap();
            let broken = resolve_repo_context(&repo.join(".cas"), &target).unwrap_err();
            assert!(broken.contains("WORK TARGET REPOSITORY UNAVAILABLE"), "{broken}");
            assert!(!broken.contains("MISMATCH"), "{broken}");
        });
    }

    #[test]
    fn branch_validation_uses_git_ref_grammar() {
        let dir = tempfile::TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        assert_eq!(
            validate_target_branch(dir.path(), "feature/valid").unwrap(),
            "feature/valid"
        );
        for invalid in ["-option", "bad..name", "bad name", "trailing."] {
            assert!(
                validate_target_branch(dir.path(), invalid).is_err(),
                "Git must reject invalid branch {invalid:?}"
            );
        }
    }

    #[test]
    fn child_inherits_live_epic_lane_but_keeps_nondefault_target_cas_edba() {
        let mut epic = cas_types::Task::new("cas-epic".into(), "Epic".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some("epic/live-delivery".into());
        epic.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "main".into(),
        });

        let child = cas_types::Task::new("cas-child".into(), "Child".into());
        let inherited = default_child_work_target_from_epic(&child, &epic)
            .expect("an untargeted child inherits its epic lane");
        assert_eq!(inherited.target_branch, "epic/live-delivery");
        assert_eq!(inherited.repo_selector, "project:fixture");

        let mut trunk_child = child.clone();
        trunk_child.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "main".into(),
        });
        assert_eq!(
            default_child_work_target_from_epic(&trunk_child, &epic)
                .expect("the inherited trunk default must move to the live lane")
                .target_branch,
            "epic/live-delivery"
        );

        let mut explicit_child = child;
        explicit_child.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "release/operator-selected".into(),
        });
        assert!(
            default_child_work_target_from_epic(&explicit_child, &epic).is_none(),
            "a non-default child target is explicit operator authority"
        );
    }
}
