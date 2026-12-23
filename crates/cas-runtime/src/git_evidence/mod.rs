//! Shared Git evidence probes (cas-269ab, from the cas-c6ef review).
//!
//! Ref resolution, ancestry, merge-base, unmerged counts, tree blobs and the
//! bounded target fetch were private to the task close gate, so the Director
//! and worktree code reached into MCP lifecycle internals for them. They live
//! here now; `close_ops` re-exports them unchanged. Every probe that ran under
//! the epic-measurement deadline still does, through [`measurement`].

pub mod measurement;

use measurement::CommandExt as _;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::bounded_process::{BoundedCommandError, Command, Deadline, run_command};
use crate::git_memo::{self, Probe};

pub const MANAGED_SYNC_PREFIX: &str = "chore(cas): sync managed files to v";
pub const MANAGED_SYNC_SUBJECT: &str = {
    const LEN: usize = MANAGED_SYNC_PREFIX.len() + cas_types::CAS_VERSION.len();
    const BYTES: [u8; LEN] = {
        let mut bytes = [0; LEN];
        let (prefix, version) = bytes.split_at_mut(MANAGED_SYNC_PREFIX.len());
        prefix.copy_from_slice(MANAGED_SYNC_PREFIX.as_bytes());
        version.copy_from_slice(cas_types::CAS_VERSION.as_bytes());
        bytes
    };
    match std::str::from_utf8(&BYTES) {
        Ok(subject) => subject,
        Err(_) => panic!("managed sync subject must be valid UTF-8"),
    }
};
pub const MANAGED_RECONCILE_SUBJECT: &str = "chore(cassy): reconcile managed project files";

pub fn is_managed_sync_commit(author: &str, email: &str, subject: &str) -> bool {
    author == "Cassy"
        && email == "cassy@localhost"
        && subject
            .strip_prefix(MANAGED_SYNC_PREFIX)
            .is_some_and(|version| semver::Version::parse(version).is_ok())
}

/// Detect the repository root, remembering successful and negative Git answers.
pub fn detect_repo_root(project: &Path) -> anyhow::Result<PathBuf> {
    const TIMEOUT: Duration = Duration::from_secs(10);
    const NOT_A_REPO: &str = "Not in a git repository";

    if let Some(known) = git_memo::get(Probe::Toplevel, project) {
        return known
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!(NOT_A_REPO));
    }

    let mut git = Command::new("git");
    // Preserve a failed chdir as a spawn error so it is never memoized.
    git.current_dir(project)
        .arg("-C")
        .arg(std::path::absolute(project)?)
        .args(["rev-parse", "--show-toplevel"]);
    let output = run_command(&mut git, Deadline::after(TIMEOUT), TIMEOUT).map_err(
        |error| match error {
            BoundedCommandError::TimedOut => anyhow::anyhow!(
                "git rev-parse --show-toplevel in {} timed out after {}s",
                project.display(),
                TIMEOUT.as_secs()
            ),
            BoundedCommandError::Io => anyhow::anyhow!("could not run git rev-parse"),
        },
    )?;
    if !output.status.success() {
        git_memo::put(Probe::Toplevel, project, None);
        anyhow::bail!(NOT_A_REPO);
    }

    let top = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    git_memo::put(Probe::Toplevel, project, Some(top.clone()));
    Ok(PathBuf::from(top))
}

/// Read the configured `origin` URL, whether or not it is one of the
/// host/owner/repository forms Cassy can use as a cloud identity. A hook
/// process asks this once per project; long-lived services refresh it
/// periodically ([`crate::git_memo`]).
pub fn git_origin_url(cas_root: &Path) -> Option<String> {
    // Git searches parent directories. A nested folder must not borrow its
    // parent's origin when it has no repository of its own.
    let project = if cas_root.file_name().is_some_and(|name| name == ".cas") {
        cas_root.parent()?
    } else {
        cas_root
    };
    if let Some(known) = git_memo::get(Probe::OriginUrl, project) {
        return known;
    }
    let found = read_git_origin_url(cas_root, project);
    git_memo::put(Probe::OriginUrl, project, found.clone());
    found
}

fn read_git_origin_url(cas_root: &Path, project: &Path) -> Option<String> {
    let top = detect_repo_root(project).ok()?;
    if top.canonicalize().ok()? != project.canonicalize().ok()? {
        return None;
    }

    let output = Command::new("git")
        .args(["-C"])
        .arg(cas_root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8(output.stdout).ok()?;
    (!raw.trim().is_empty()).then(|| raw.trim().to_string())
}

const GITHUB_SCP_PREFIX: &str = "git@github.com:";
const GITHUB_SSH_URL_PREFIX: &str = "ssh://git@github.com/";
const GITHUB_HTTPS_PREFIXES: &[&str] = &["https://github.com/", "http://github.com/"];

/// `OWNER/REPO` pair for a GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub owner: String,
    pub repo: String,
}

impl RepoRef {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// Parse from an `OWNER/REPO` string (used by the `--repo` flag).
    pub fn from_owner_slash_repo(s: &str) -> Option<Self> {
        let s = s.trim();
        let (owner, repo) = s.split_once('/')?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return None;
        }
        Some(RepoRef {
            owner: owner.to_string(),
            repo: repo.trim_end_matches(".git").to_string(),
        })
    }
}

/// Parse a single remote URL into a `RepoRef` if it points at GitHub.
///
/// Accepts:
/// - `https://github.com/<owner>/<repo>` (with or without trailing `.git`)
/// - `http://github.com/<owner>/<repo>` (rare but tolerated)
/// - `git@github.com:<owner>/<repo>` (with or without trailing `.git`)
/// - `ssh://git@github.com/<owner>/<repo>` (uncommon but valid)
///
/// Returns `None` for non-GitHub hosts (gitlab.com, bitbucket.org, self-hosted
/// gitea, ...) and for malformed URLs.
pub fn parse_origin_url(url: &str) -> Option<RepoRef> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }

    // SCP-like SSH form: git@github.com:owner/repo[.git]
    if let Some(rest) = url.strip_prefix(GITHUB_SCP_PREFIX) {
        return split_owner_repo(rest);
    }

    // ssh://git@github.com/owner/repo[.git]
    if let Some(rest) = url.strip_prefix(GITHUB_SSH_URL_PREFIX) {
        return split_owner_repo(rest);
    }

    // https://github.com/... or http://github.com/...
    for prefix in GITHUB_HTTPS_PREFIXES {
        if let Some(rest) = url.strip_prefix(*prefix) {
            return split_owner_repo(rest);
        }
    }

    None
}

fn split_owner_repo(rest: &str) -> Option<RepoRef> {
    // Strip any query/fragment first ("?...", "#...").
    let rest = rest
        .split_once(['?', '#'])
        .map(|(p, _)| p)
        .unwrap_or(rest);
    // Trim trailing slash to tolerate `.../owner/repo/`.
    let rest = rest.trim_end_matches('/');
    let mut parts = rest.splitn(3, '/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    // Anything after the second segment is unexpected — only allow it if it's
    // empty (e.g. trailing slash already stripped above).
    if let Some(extra) = parts.next() {
        if !extra.is_empty() {
            return None;
        }
    }
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let repo = repo.trim_end_matches(".git");
    if repo.is_empty() {
        return None;
    }
    Some(RepoRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
    })
}

/// A `git` command, reported to the daemon's blocking-call guard when it is
/// built on an io or control lane (factory loop v2 §6.6, cas-6931).
#[track_caller]
fn lane_git() -> crate::bounded_process::Command {
    cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Command, "git");
    crate::bounded_process::Command::new("git")
}

/// cas-cf64 (P3, option-injection hardening): `true` when `name` is safe to
/// pass as a git ref/branch-name argument to a git subcommand.
///
/// None of the git subcommands this module shells out to
/// (`fetch`, `merge-base`, `rev-list`, `rev-parse --verify`) offer a safe
/// `--` end-of-options marker at every position a branch name is passed —
/// `git fetch <remote> <refspec>` in particular has none — so callers
/// validate at the source instead of trying to escape per call site. A
/// name starting with `-` would otherwise be parsed as a command-line
/// option (by git itself, or by ssh/git's transport helpers) rather than a
/// ref name.
pub fn is_safe_git_refname(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
}

/// Strip at most one origin or branch ref prefix before building a refspec.
pub fn normalize_external_target_branch(target: &str) -> &str {
    let target = target.trim();
    ["refs/remotes/origin/", "refs/heads/", "origin/"]
        .iter()
        .find_map(|prefix| target.strip_prefix(prefix))
        .unwrap_or(target)
}

/// Return `true` if `refname` resolves to an existing commit object in the
/// git repository at `repo_path`.
///
/// `rev-parse --verify` alone accepts a syntactically valid full object ID even
/// when that object is absent. Every caller feeds the result to a commit-history
/// operation, so verify both object existence and commit shape with
/// `git cat-file -e <refname>^{commit}`.
pub fn git_ref_exists(repo_path: &std::path::Path, refname: &str) -> bool {
    lane_git()
        .args(["cat-file", "-e", "--", &format!("{refname}^{{commit}}")])
        .current_dir(repo_path)
        .measurement_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Resolve `refname` to its full commit sha in the git repository at
/// `repo_path` (equivalent to `git rev-parse --verify <refname>`, returning
/// the trimmed stdout instead of just a boolean). Returns `None` on any
/// failure — used by the cas-4b3f factory-branch-anchor snapshot, where an
/// unresolvable ref simply means "nothing to anchor yet", not an error.
pub fn resolve_branch_sha(repo_path: &std::path::Path, refname: &str) -> Option<String> {
    let out = lane_git()
        .args(["rev-parse", "--verify", refname])
        .current_dir(repo_path)
        .measurement_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}

/// Immutable commit ID currently named by `reference`, or `None` when the ref
/// is unsafe, missing, or does not resolve to a commit.
///
/// Director merge-alert classification resolves all movable refs through this
/// helper once, then performs every merge-base/count operation against these
/// immutable IDs so concurrent ref updates cannot produce a mixed snapshot.
pub fn resolve_ref_commit_sha(
    repo_path: &std::path::Path,
    reference: &str,
) -> Option<String> {
    if !is_safe_git_refname(reference) {
        return None;
    }

    let commit = format!("{reference}^{{commit}}");
    let out = lane_git()
        .args(["rev-parse", "--verify", &commit])
        .current_dir(repo_path)
        .measurement_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}

pub fn git_merge_base(
    repo_path: &std::path::Path,
    left: &str,
    right: &str,
) -> Option<String> {
    let out = lane_git()
        .args(["merge-base", left, right])
        .current_dir(repo_path)
        .measurement_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(sha)
    } else {
        None
    }
}

pub fn git_commit_is_ancestor(
    repo_path: &std::path::Path,
    commit: &str,
    descendant: &str,
) -> bool {
    // Probe the ids the question names, not the names: a ref that moves after
    // resolution would otherwise keep another pair's answer under this one.
    let answer = match ancestry_pair(repo_path, commit, descendant) {
        Some((commit, descendant)) => {
            asked_once(repo_path, &["merge-base", "--is-ancestor", &commit, &descendant], || {
                probe_ancestry(repo_path, &commit, &descendant).map(|answer| answer.to_string()).ok_or(())
            })
            .ok()
            .map(|answer| answer == "true")
        }
        None => probe_ancestry(repo_path, commit, descendant),
    };
    answer.unwrap_or(false)
}

/// Where `commit` has landed: the ref of `target` that contains it (the fetched
/// remote first, then the local branch) and that ref's tip. This is the one
/// answer to "is this delivery on its target". `None` on any Git error.
pub fn landed(repo_path: &std::path::Path, commit: &str, target: &str) -> Option<(String, String)> {
    if commit.is_empty() || commit.starts_with('-') || !is_safe_git_refname(target) {
        return None;
    }
    [format!("origin/{target}"), target.to_string()].into_iter().find_map(|reference| {
        let tip = resolve_ref_commit_sha(repo_path, &reference)?;
        git_commit_is_ancestor(repo_path, commit, &tip).then_some((reference, tip))
    })
}

/// `git merge-base --is-ancestor`: `Some` only when git answered (exit 0 or 1).
pub fn probe_ancestry(repo_path: &std::path::Path, commit: &str, descendant: &str) -> Option<bool> {
    #[cfg(any(test, feature = "test-support"))]
    {
        ANCESTRY_PROBES.set(ANCESTRY_PROBES.get() + 1);
        if let Some(hook) = BEFORE_PROBE.take() {
            hook();
        }
    }
    let status = lane_git()
        .arg("-C")
        .arg(repo_path)
        .args(["merge-base", "--is-ancestor", commit, descendant])
        .measurement_status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

thread_local! {
    static READS: RefCell<Option<ReadMemo>> = const { RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static ANCESTRY_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Runs once as the next probe starts, so a test can move a ref after resolution.
    static BEFORE_PROBE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// Ancestry probes spawned on this thread, for tests that bound them.
#[cfg(any(test, feature = "test-support"))]
pub fn ancestry_probes() -> usize {
    ANCESTRY_PROBES.get()
}

/// Git answers kept for one task close or one delivery check.
///
/// Every gate that walks a batch delivery re-asks the same commit pairs: one
/// close spawned 780 probes for 65 distinct pairs, 38 s of its 53 s budget
/// (cas-9184). A delivery of 345 files repeated 88 of its 137 s of Git work
/// across the threads that measure its paths, so clones share one set of
/// answers (cas-96c27d31).
/// Between full commit ids an answer cannot change. A name is resolved to its
/// id on every call, so a moved ref never reads a stale answer, and a git
/// failure is never kept. The answers are read on a thread only while
/// [`ReadMemo::enter`] is held there, so hold it for one poll, never across
/// an await.
#[derive(Clone, Default)]
pub struct ReadMemo(Arc<Mutex<HashMap<(PathBuf, String), Arc<Mutex<Option<String>>>>>>);

pub struct ReadScope(Option<ReadMemo>);

impl ReadMemo {
    /// The memo entered on this thread, to enter on the threads it starts.
    pub fn current() -> Option<Self> {
        READS.with_borrow(Clone::clone)
    }

    pub fn enter(&self) -> ReadScope {
        ReadScope(READS.replace(Some(self.clone())))
    }
}

impl Drop for ReadScope {
    fn drop(&mut self) {
        READS.set(self.0.take());
    }
}

/// `read`'s answer to `question`, asked once per entered [`ReadMemo`]; threads
/// asking the same question wait for the first. Every revision in `question`
/// must be a full commit id. An error is returned and asked again next time.
pub fn asked_once<E>(
    repo_path: &std::path::Path,
    question: &[&str],
    read: impl FnOnce() -> Result<String, E>,
) -> Result<String, E> {
    let Some(ReadMemo(answers)) = ReadMemo::current() else {
        return read();
    };
    let key = (repo_path.to_path_buf(), question.join("\0"));
    let slot = answers.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default().clone();
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(answer) = slot.as_ref() {
        return Ok(answer.clone());
    }
    let answer = read()?;
    *slot = Some(answer.clone());
    Ok(answer)
}

/// The full ids of the pair, or `None` outside a memo or when a name does not
/// resolve.
fn ancestry_pair(repo_path: &std::path::Path, commit: &str, descendant: &str) -> Option<(String, String)> {
    ReadMemo::current()?;
    Some((commit_id(repo_path, commit)?, commit_id(repo_path, descendant)?))
}

fn commit_id(repo_path: &std::path::Path, name: &str) -> Option<String> {
    if matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(name.to_ascii_lowercase());
    }
    resolve_ref_commit_sha(repo_path, name)
}

/// Number of parents of `commit`, or 0 when git cannot answer.
pub fn git_commit_parent_count(repo_path: &std::path::Path, commit: &str) -> usize {
    let out = match lane_git()
        .arg("-C")
        .arg(repo_path)
        .args(["rev-list", "--parents", "-n", "1", commit])
        .output()
    {
        Ok(out) if out.status.success() => out,
        _ => return 0,
    };
    // Output is "<commit> <parent1> <parent2> ..."
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .count()
        .saturating_sub(1)
}

/// The blob a commit's tree holds at `path`: `Some(None)` when the path is
/// absent, `None` when Git cannot answer (which never proves anything).
pub fn tree_path_blob(repo_path: &std::path::Path, commit: &str, path: &str) -> Option<Option<String>> {
    let output = lane_git()
        .args(["ls-tree", "-z", commit, "--", path])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let listing = String::from_utf8(output.stdout).ok()?;
    let Some(entry) = listing.split('\0').find(|entry| !entry.is_empty()) else {
        return Some(None);
    };
    let (meta, listed) = entry.split_once('\t')?;
    let blob = meta.split_whitespace().nth(2)?;
    (listed == path).then(|| Some(blob.to_string()))
}

/// cas-38e2 / cas-cf64 (P3, bounded + validated): best-effort
/// `git fetch origin <parent_branch>` inside `repo_path`, refreshing the
/// `origin/<parent_branch>` remote-tracking ref before
/// [`run_factory_branch_merge_gate`] consults it as a fallback.
///
/// Deliberately fire-and-forget:
/// - No `origin` remote configured (common for local-only dev repos, or the
///   `epic/<slug>` local-only-branch convention) → the command fails fast
///   and is ignored; the caller falls back to whatever `origin/<parent_branch>`
///   already resolves to (nothing, if it never existed).
/// - Offline / unreachable remote → same graceful ignore.
/// - `GIT_TERMINAL_PROMPT=0` prevents a credential prompt from hanging the
///   close call indefinitely on a private remote with no cached credentials.
///
/// cas-cf64 (P3) hardening on top of the original cas-38e2 version:
/// - **Bounded**: this fires on the reject path on EVERY retry (there is no
///   fetch-once-per-park cache), so a worker looping `close` on a parked
///   task against a slow/blackholed `origin` would otherwise re-hang the
///   synchronous MCP handler each attempt. The child process is killed if
///   it hasn't finished within [`FETCH_TIMEOUT`], bounding worst-case
///   added latency per close attempt regardless of transport (SSH/HTTP/
///   filesystem) or how the remote fails.
/// - **Validated**: `parent_branch` is checked with [`is_safe_git_refname`]
///   before ever reaching the shell-out. `git fetch <remote> <refspec>` has
///   no safe `--` end-of-options marker, so a `parent_branch` value
///   starting with `-` would otherwise be parsed as a git option instead of
///   a ref name.
pub const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub fn fetch_parent_branch_best_effort(
    repo_path: &std::path::Path,
    parent_branch: &str,
) -> bool {
    !matches!(fetch_parent_branch_result(repo_path, parent_branch), BoundedFetch::NotStarted(_))
}

/// Success-bearing variant for callers that must not describe cached refs as live.
pub fn fetch_parent_branch_result(
    repo_path: &std::path::Path,
    parent_branch: &str,
) -> BoundedFetch {
    if !is_safe_git_refname(parent_branch) {
        return BoundedFetch::NotStarted("unsafe branch".into());
    }

    // A release close passes an immutable local object, not a remote branch.
    if parent_branch.len() == 40 && parent_branch.bytes().all(|b| b.is_ascii_hexdigit())
        && resolve_branch_sha(repo_path, &format!("{parent_branch}^{{commit}}")).as_deref() == Some(parent_branch)
    {
        return BoundedFetch::NotStarted("immutable commit already present".into());
    }

    // Force-update the exact remote-tracking ref. The leading `+` is
    // intentional: a remote epic may have been rebased/force-pushed, and the
    // caller needs the authoritative remote state rather than a fetch rejected
    // as non-fast-forward.
    let refspec = format!("+refs/heads/{parent_branch}:refs/remotes/origin/{parent_branch}");
    run_bounded_git_fetch(repo_path, &["fetch", "--quiet", "origin", &refspec])
}

/// How one bounded `git fetch` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedFetch {
    Succeeded,
    Failed,
    TimedOut,
    NotStarted(String),
}

/// Run one `git fetch` with no prompt, no output and a hard deadline of
/// [`FETCH_TIMEOUT`]; the shared runner for every close-time fetch.
pub fn run_bounded_git_fetch(repo_path: &std::path::Path, args: &[&str]) -> BoundedFetch {
    use std::process::Stdio;
    use std::time::Instant;

    if let Some(deadline) = measurement::deadline() {
        let mut command = lane_git();
        command
            .args(args)
            .current_dir(repo_path)
            .env("GIT_TERMINAL_PROMPT", "0");
        return match crate::bounded_process::run_command(&mut command, deadline, FETCH_TIMEOUT) {
            Ok(output) if output.status.success() => BoundedFetch::Succeeded,
            Ok(_) => BoundedFetch::Failed,
            Err(crate::bounded_process::BoundedCommandError::TimedOut) => BoundedFetch::TimedOut,
            Err(crate::bounded_process::BoundedCommandError::Io) => {
                BoundedFetch::NotStarted("Git probe failed".into())
            }
        };
    }

    let mut child = match lane_git()
        .args(args)
        .current_dir(repo_path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return BoundedFetch::NotStarted(error.to_string()),
    };

    let deadline = Instant::now() + FETCH_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return BoundedFetch::Succeeded,
            Ok(Some(_)) | Err(_) => return BoundedFetch::Failed,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return BoundedFetch::TimedOut;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// Success-bearing unmerged-count for close-integrity **acceptance** paths
/// (cas-2938 live-ref convergence / cas-5485 pre-rebase SHA refresh).
///
/// Unlike [`count_unmerged_factory_commits`], which deliberately fail-opens
/// to `0` when Git history is unknowable (legacy Proceed-friendly posture
/// for the primary ancestry path), this tri-state never maps unknown state
/// to zero. Callers that authorize close must match on [`KnownZero`] only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownUnmergedCount {
    /// Refs resolved, merge-base computed, rev-list succeeded with count 0.
    KnownZero,
    /// Refs resolved and rev-list reported a positive stranded count.
    KnownPositive(u32),
    /// Missing ref, failed merge-base, failed/unparseable rev-list, or
    /// unsafe refname — Git state is not evidence of convergence.
    Unknown,
}

/// Explicit success-bearing counterpart to [`count_unmerged_factory_commits`].
///
/// Returns:
/// - [`KnownUnmergedCount::KnownZero`] only when both refs resolve, merge-base
///   succeeds, and `rev-list --count` parses as `0`.
/// - [`KnownUnmergedCount::KnownPositive`] when the count is a known `> 0`
///   (or the cas-cf64 unsafe-refname fail-closed `u32::MAX` case).
/// - [`KnownUnmergedCount::Unknown`] on any resolution/computation failure —
///   never treats "couldn't tell" as "zero ahead".
pub fn known_unmerged_factory_commits(
    repo_path: &std::path::Path,
    factory_branch: &str,
    parent_branch: &str,
) -> KnownUnmergedCount {

    if !is_safe_git_refname(factory_branch) || !is_safe_git_refname(parent_branch) {
        // Corrupted/injection input: not KnownZero. Surface as positive so
        // any caller that only checks `== KnownZero` still refuses, and
        // callers that inspect magnitude still see "stranded".
        return KnownUnmergedCount::KnownPositive(u32::MAX);
    }

    // Both tips must resolve — missing factory or parent is Unknown, not zero.
    if !git_ref_exists(repo_path, factory_branch) || !git_ref_exists(repo_path, parent_branch) {
        return KnownUnmergedCount::Unknown;
    }

    let merge_base_out = lane_git()
        .args(["merge-base", parent_branch, factory_branch])
        .current_dir(repo_path)
        .measurement_output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                return KnownUnmergedCount::Unknown;
            }
            s
        }
        _ => return KnownUnmergedCount::Unknown,
    };

    let count_out = lane_git()
        .args([
            "rev-list",
            "--count",
            &format!("{merge_base}..{factory_branch}"),
        ])
        .current_dir(repo_path)
        .measurement_output();
    match count_out {
        Ok(o) if o.status.success() => {
            match String::from_utf8_lossy(&o.stdout).trim().parse::<u32>() {
                Ok(0) => KnownUnmergedCount::KnownZero,
                Ok(n) => KnownUnmergedCount::KnownPositive(n),
                // Unparseable count is not evidence of zero.
                Err(_) => KnownUnmergedCount::Unknown,
            }
        }
        _ => KnownUnmergedCount::Unknown,
    }
}

/// Trimmed stdout of `git <args>` in `repo`, or `None` when Git fails.
pub fn git_text(repo: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = lane_git()
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Budget for classifying one delivery with [`docs_only_diff`].
pub const CI_CLASS_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether `base..head` changes only documentation, by the classifier CI runs
/// (`scripts/classify-ci-diff.sh`). An empty diff counts. The scripts are
/// embedded so every project gets the same answer without a Cassy checkout.
/// An error is an unknown diff: callers must not read it as documentation.
pub fn docs_only_diff(repo: &Path, base: &str, head: &str, deadline: Deadline) -> Result<bool, String> {
    let failed = |cause: &dyn std::fmt::Display| format!("CI diff classifier failed for {base}..{head}: {cause}");
    let scripts = tempfile::tempdir().map_err(|error| failed(&error))?;
    let classifier = scripts.path().join("classify-ci-diff.sh");
    for (path, content) in [
        (classifier.clone(), include_str!("../../../../scripts/classify-ci-diff.sh")),
        (scripts.path().join("ci_rust_inputs.py"), include_str!("../../../../scripts/ci_rust_inputs.py")),
    ] {
        std::fs::write(path, content).map_err(|error| failed(&error))?;
    }
    let mut command = Command::new("bash");
    command.current_dir(repo).arg(&classifier).args([base, head]);
    let output = run_command(&mut command, deadline, CI_CLASS_TIMEOUT).map_err(|error| failed(&match error {
        BoundedCommandError::TimedOut => "timed out",
        BoundedCommandError::Io => "could not start or complete",
    }))?;
    if !output.status.success() {
        return Err(failed(&String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(matches!(String::from_utf8_lossy(&output.stdout).trim(), "docs-only" | "empty"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "CAS Test")
            .env("GIT_AUTHOR_EMAIL", "cas@example.test")
            .env("GIT_COMMITTER_NAME", "CAS Test")
            .env("GIT_COMMITTER_EMAIL", "cas@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// cas-9184: a close re-asked git for the same pair hundreds of times.
    /// Inside a memo each pair costs one probe, a moved ref is read afresh and
    /// a question git cannot answer is asked again, never remembered.
    #[test]
    fn ancestry_memo_keeps_commit_pair_answers_not_moved_refs_or_failures_cas_9184() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "tip"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["switch", "-q", "-c", "side", &base]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["switch", "-q", "main"]);
        let missing = "0".repeat(40);
        let ask = |commit: &str, descendant: &str| git_commit_is_ancestor(repo, commit, descendant);
        let probes_during = |work: &dyn Fn()| {
            let before = ancestry_probes();
            work();
            ancestry_probes() - before
        };

        // Control: with no memo every call spawns git.
        assert_eq!(
            probes_during(&|| assert!(ask(&base, &tip) && ask(&base, &tip))),
            2
        );

        let memo = ReadMemo::default();
        {
            let _scope = memo.enter();
            // Yes and no are both kept: four calls, two probes.
            let kept = probes_during(&|| {
                assert!(ask(&base, &tip) && ask(&base, &tip));
                assert!(!ask(&side, &tip) && !ask(&side, &tip));
            });
            assert_eq!(kept, 2);
            // A name is not a key: `main` moves, the answer follows it.
            assert!(!ask(&side, "main"));
            git(
                repo,
                &["merge", "-q", "--no-ff", "side", "-m", "merge side"],
            );
            assert!(ask(&side, "main"));
            // Git failing to answer is not an answer.
            assert_eq!(
                probes_during(&|| assert!(!ask(&missing, &tip) && !ask(&missing, &tip))),
                2
            );
        }
        // Leaving the scope stops the memo from answering...
        assert_eq!(probes_during(&|| assert!(ask(&base, &tip))), 1);
        // ...and entering it again (the next poll of the same close) restores the answers.
        let _scope = memo.enter();
        assert_eq!(
            probes_during(&|| assert!(ask(&base, &tip) && !ask(&side, &tip))),
            0
        );
    }

    /// cas-9184 review: the key names the commit ids a ref resolved to, so the
    /// probe must ask about those ids. A ref moving between resolution and the
    /// probe must not file the new pair's answer under the old pair's key.
    #[test]
    fn ancestry_probe_asks_the_resolved_ids_when_a_ref_moves_after_resolution_cas_9184() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "tip"]);
        let tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "-q", "-c", "side", &base]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "-q", "main"]);

        let memo = ReadMemo::default();
        let _scope = memo.enter();
        let mover = repo.clone();
        BEFORE_PROBE.set(Some(Box::new(move || {
            git(
                &mover,
                &["merge", "-q", "--no-ff", "side", "-m", "merge side"],
            );
        })));
        // `main` resolved to `tip` (which lacks `side`) before it moved.
        assert!(!git_commit_is_ancestor(&repo, &side, "main"));
        // The answer is kept for (side, tip), not for the merge `main` now names.
        let before = ancestry_probes();
        assert!(!git_commit_is_ancestor(&repo, &side, &tip));
        assert_eq!(ancestry_probes(), before);
        assert!(git_commit_is_ancestor(&repo, &side, "main"));
    }

    // --- URL parsing -------------------------------------------------------

    #[test]
    fn parse_https_with_dot_git() {
        let r = parse_origin_url("https://github.com/Richards-LLC/gabber-studio.git").unwrap();
        assert_eq!(r.owner, "Richards-LLC");
        assert_eq!(r.repo, "gabber-studio");
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_https_without_dot_git() {
        let r = parse_origin_url("https://github.com/Richards-LLC/gabber-studio").unwrap();
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_https_trailing_slash() {
        let r = parse_origin_url("https://github.com/Richards-LLC/gabber-studio/").unwrap();
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_ssh_scp_form() {
        let r = parse_origin_url("git@github.com:Richards-LLC/gabber-studio.git").unwrap();
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_ssh_scp_form_no_dot_git() {
        let r = parse_origin_url("git@github.com:Richards-LLC/gabber-studio").unwrap();
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_ssh_url_form() {
        let r = parse_origin_url("ssh://git@github.com/Richards-LLC/gabber-studio.git").unwrap();
        assert_eq!(r.full_name(), "Richards-LLC/gabber-studio");
    }

    #[test]
    fn parse_rejects_gitlab() {
        assert!(parse_origin_url("https://gitlab.com/foo/bar.git").is_none());
    }

    #[test]
    fn parse_rejects_bitbucket() {
        assert!(parse_origin_url("git@bitbucket.org:foo/bar.git").is_none());
    }

    #[test]
    fn parse_rejects_self_hosted_gitea() {
        assert!(parse_origin_url("https://git.example.com/foo/bar.git").is_none());
    }

    #[test]
    fn parse_rejects_empty() {
        assert!(parse_origin_url("").is_none());
        assert!(parse_origin_url("   ").is_none());
    }

    #[test]
    fn parse_rejects_missing_repo() {
        assert!(parse_origin_url("https://github.com/Richards-LLC").is_none());
        assert!(parse_origin_url("https://github.com/Richards-LLC/").is_none());
        assert!(parse_origin_url("git@github.com:Richards-LLC").is_none());
    }

    #[test]
    fn parse_rejects_extra_path_segments() {
        // GitHub URLs with /tree/main, /pull/1, etc. shouldn't be accepted as
        // "OWNER/REPO" — they're not clone URLs.
        assert!(
            parse_origin_url("https://github.com/Richards-LLC/gabber-studio/tree/main").is_none()
        );
    }

    // --- RepoRef::from_owner_slash_repo ------------------------------------

    #[test]
    fn from_flag_simple() {
        let r = RepoRef::from_owner_slash_repo("foo/bar").unwrap();
        assert_eq!(r.owner, "foo");
        assert_eq!(r.repo, "bar");
    }

    #[test]
    fn from_flag_strips_dot_git() {
        let r = RepoRef::from_owner_slash_repo("foo/bar.git").unwrap();
        assert_eq!(r.repo, "bar");
    }

    #[test]
    fn from_flag_rejects_bare_name() {
        assert!(RepoRef::from_owner_slash_repo("just-a-name").is_none());
    }

    #[test]
    fn from_flag_rejects_three_segments() {
        assert!(RepoRef::from_owner_slash_repo("a/b/c").is_none());
    }

    #[test]
    fn from_flag_rejects_empty_halves() {
        assert!(RepoRef::from_owner_slash_repo("/bar").is_none());
        assert!(RepoRef::from_owner_slash_repo("foo/").is_none());
    }
}
