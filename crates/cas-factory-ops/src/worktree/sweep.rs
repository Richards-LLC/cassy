//! Cross-repo worktree sweep.
//!
//! Given a single repo root, enumerate every factory/agent worktree directory
//! underneath (`<repo>/.cas/worktrees/*`), classify each by merge-status and
//! dirty-status, and remove only the ones that are clean, merged and not owned
//! by a live agent.
//!
//! The module exposes a `sweep_one_repo` entry point so the CLI (`cas
//! worktree sweep` / `cas sweep-all`) and Unit 3's opportunistic trigger can
//! share exactly the same per-repo logic. A cross-repo driver lives on top:
//! `sweep_all_known` loops over [`crate::worktree::discovery`] and returns a
//! [`SweepAllReport`].

use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use anyhow::Result;
use cas_types::Agent;
use tracing::{debug, warn};

use crate::store::known_repos::privacy_protected;
use crate::worktree::{ExternalSymlink, scan_project_node_modules_symlinks_into};

use super::integration;

pub mod opportunistic;

/// Options controlling what the sweep is allowed to do.
#[derive(Debug, Clone, Copy, Default)]
pub struct SweepOptions {
    /// Report only — do not remove any worktree, do not write any patch.
    pub dry_run: bool,
}

/// What the sweep decided to do with a single worktree.
#[derive(Debug, Clone)]
pub enum Disposition {
    /// A live agent owns this worktree → skipped, whatever its git state.
    SkippedLive { worker: String },
    /// Locked in Git (`git worktree lock`) → skipped.
    SkippedLocked { reason: Option<String> },
    /// Clean + merged → removed.
    Removed,
    /// Dirty → skipped on disk.
    SkippedDirty {
        modified_files: usize,
    },
    /// Branch has commits not merged to the parent branch → skipped.
    SkippedUnmerged {
        unmerged_commits: usize,
    },
    /// Dirty AND unmerged → skipped (reports both).
    SkippedDirtyUnmerged {
        modified_files: usize,
        unmerged_commits: usize,
    },
    /// A live symlink outside the worktree resolves into it. Removing the
    /// worktree would convert a repairable package-manager mislink into a
    /// broken checkout, so the operator must repair/reinstall first.
    SkippedExternalSymlinks {
        links: Vec<ExternalSymlink>,
    },
    /// Dry-run preview of a removal.
    WouldRemove,
    /// Worktree path vanished or is otherwise unreadable (reaped by another
    /// process mid-scan, permission error, etc.).
    Error {
        reason: String,
    },
}

impl Disposition {
    pub fn is_skip(&self) -> bool {
        matches!(
            self,
            Disposition::SkippedLive { .. }
                | Disposition::SkippedLocked { .. }
                | Disposition::SkippedDirty { .. }
                | Disposition::SkippedUnmerged { .. }
                | Disposition::SkippedDirtyUnmerged { .. }
                | Disposition::SkippedExternalSymlinks { .. }
        )
    }

    pub fn is_removed(&self) -> bool {
        matches!(self, Disposition::Removed)
    }
}

/// Per-worktree sweep record.
#[derive(Debug, Clone)]
pub struct WorktreeSweepRecord {
    pub worktree_path: PathBuf,
    pub disposition: Disposition,
    /// Size reclaimed from disk, in bytes. Populated only for `Removed`
    /// in non-dry-run mode.
    pub bytes_reclaimed: u64,
}

/// Aggregate report for one repo.
#[derive(Debug, Clone, Default)]
pub struct RepoSweepReport {
    pub repo_root: PathBuf,
    pub worktrees: Vec<WorktreeSweepRecord>,
    pub prune_ran: bool,
    /// Fetched parent reference and immutable commit used for every decision.
    pub comparison: Option<(String, String)>,
    /// Fatal errors at repo level (e.g. `.cas/worktrees` unreadable).
    pub repo_error: Option<String>,
}

impl RepoSweepReport {
    pub fn removed_count(&self) -> usize {
        self.worktrees
            .iter()
            .filter(|w| w.disposition.is_removed())
            .count()
    }
    pub fn skipped_count(&self) -> usize {
        self.worktrees
            .iter()
            .filter(|w| w.disposition.is_skip())
            .count()
    }
    pub fn bytes_reclaimed(&self) -> u64 {
        self.worktrees.iter().map(|w| w.bytes_reclaimed).sum()
    }
}

/// Aggregate report across every repo processed in a cross-repo sweep.
#[derive(Debug, Clone, Default)]
pub struct SweepAllReport {
    pub repos: Vec<RepoSweepReport>,
}

impl SweepAllReport {
    pub fn total_removed(&self) -> usize {
        self.repos.iter().map(|r| r.removed_count()).sum()
    }
    pub fn total_skipped(&self) -> usize {
        self.repos.iter().map(|r| r.skipped_count()).sum()
    }
    pub fn total_bytes_reclaimed(&self) -> u64 {
        self.repos.iter().map(|r| r.bytes_reclaimed()).sum()
    }
}

/// Sweep every factory-style worktree under a single repo root.
///
/// `repo_root` must be the repo's working-copy root (the directory holding
/// `.cas/` and `.git/`), not the `.cas/` dir itself.
pub fn sweep_one_repo(repo_root: &Path, opts: SweepOptions) -> RepoSweepReport {
    let mut report = RepoSweepReport {
        repo_root: repo_root.to_path_buf(),
        ..Default::default()
    };

    let cas = repo_root.join(".cas");
    if privacy_protected(&cas)
        || privacy_protected(&cas.join("cas.db"))
        || privacy_protected(&cas.join("config.toml"))
        || privacy_protected(&cas.join("config.yaml"))
    {
        report.repo_error = Some(
            "privacy-protected agent registry or config; no worktrees classified".into(),
        );
        return report;
    }
    let wt_root = crate::config::worktree_root_for_repo(&cas, repo_root);
    if privacy_protected(&wt_root) {
        report.repo_error = Some("privacy-protected worktree root; no worktrees classified".into());
        return report;
    }
    if !wt_root.exists() {
        // Nothing to do — not an error, just a repo with no factory worktrees.
        return report;
    }

    let agents = match registered_agents(repo_root) {
        Ok(agents) => agents,
        Err(error) => {
            report.repo_error = Some(format!(
                "agent registry unreadable; no worktrees classified: {error}"
            ));
            return report;
        }
    };

    // An origin fetch failure must not turn stale tracking refs into a verdict.
    let has_origin = git_in(repo_root)
        .args(["remote", "get-url", "origin"])
        .output()
        .is_ok_and(|out| out.status.success());
    if has_origin {
        match git_in(repo_root)
            .args(["fetch", "--quiet", "origin"])
            .output()
        {
            Ok(out) if out.status.success() => {}
            result => {
                report.repo_error = Some(match result {
                    Ok(out) => format!(
                        "origin fetch failed; no worktrees classified: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                    Err(error) => format!("origin fetch failed; no worktrees classified: {error}"),
                });
                return report;
            }
        }
    }
    let Some(parent) = resolve_parent_branch(repo_root) else {
        report.repo_error = Some("cannot resolve comparison ref; no worktrees classified".into());
        return report;
    };
    let commit = git_in(repo_root)
        .args(["rev-parse", "--verify", &format!("{parent}^{{commit}}")])
        .output();
    let commit = match commit {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => {
            report.repo_error = Some(format!(
                "cannot resolve {parent} commit; no worktrees classified"
            ));
            return report;
        }
    };
    report.comparison = Some((parent, commit.clone()));

    let registered = match list_registered_worktrees(repo_root) {
        Ok(entries) => entries,
        Err(error) => {
            report.repo_error = Some(format!(
                "git worktree list failed; no worktrees classified: {error}"
            ));
            return report;
        }
    };

    let entries = match std::fs::read_dir(&wt_root) {
        Ok(e) => e,
        Err(e) => {
            report.repo_error = Some(format!("cannot read {}: {e}", wt_root.display()));
            return report;
        }
    };

    let mut any_worktrees = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if privacy_protected(&path) || !path.is_dir() {
            continue;
        }
        // Skip non-worktree directories (no .git marker).
        let git_marker = path.join(".git");
        if privacy_protected(&git_marker) || !git_marker.exists() {
            continue;
        }
        any_worktrees = true;

        let rec = match live_owner(&agents, &path) {
            Some(worker) => WorktreeSweepRecord {
                worktree_path: path,
                disposition: Disposition::SkippedLive { worker },
                bytes_reclaimed: 0,
            },
            None => sweep_one_worktree(repo_root, &path, opts, &commit, &registered),
        };
        report.worktrees.push(rec);
    }

    // Always `git worktree prune` at the end — reaps /tmp/cas-*-wt style
    // prunables and stale entries even when we removed nothing ourselves.
    if any_worktrees && !opts.dry_run {
        match git_in(repo_root).args(["worktree", "prune"]).output() {
            Ok(out) if out.status.success() => report.prune_ran = true,
            Ok(out) => warn!(
                repo = %repo_root.display(),
                stderr = %String::from_utf8_lossy(&out.stderr),
                "git worktree prune failed",
            ),
            Err(e) => warn!(
                repo = %repo_root.display(),
                error = %e,
                "git worktree prune could not be spawned",
            ),
        }
    }

    report
}

/// Sweep every known repo in the host registry, in `last_touched` order.
/// Repos with a missing `.cas/` dir (moved or deleted) are recorded with
/// `repo_error = Some(...)` and do not abort the loop.
pub fn sweep_all_known(opts: SweepOptions) -> Result<SweepAllReport> {
    let mut report = SweepAllReport::default();
    for repo in crate::worktree::discovery::list_tracked_repos()? {
        if !repo.healthy {
            let mut r = RepoSweepReport {
                repo_root: repo.path.clone(),
                ..Default::default()
            };
            r.repo_error = Some(format!(
                ".cas/ missing at {} — repo moved or deleted; skipping",
                repo.path.display()
            ));
            report.repos.push(r);
            continue;
        }
        report.repos.push(sweep_one_repo(&repo.path, opts));
    }
    Ok(report)
}

pub fn registered_agents(repo_root: &Path) -> Result<Vec<Agent>> {
    Ok(crate::store::open_agent_store(&repo_root.join(".cas"))?.list(None)?)
}

/// Name of the live agent that owns `worktree_path`, by worker name or
/// recorded `clone_path`. Liveness is `worker_status`'s authority.
pub fn live_owner(agents: &[Agent], worktree_path: &Path) -> Option<String> {
    let name = worktree_path.file_name().and_then(|n| n.to_str());
    agents
        .iter()
        .find(|agent| {
            let owns = Some(agent.name.as_str()) == name
                || agent
                    .metadata
                    .get("clone_path")
                    .is_some_and(|recorded| same_dir(Path::new(recorded), worktree_path));
            owns && integration::supervision_is_live(agent)
        })
        .map(|agent| agent.name.clone())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

// ---------- internals ----------

fn sweep_one_worktree(
    repo_root: &Path,
    worktree_path: &Path,
    opts: SweepOptions,
    parent: &str,
    registered: &[RegisteredWorktree],
) -> WorktreeSweepRecord {
    let mut rec = WorktreeSweepRecord {
        worktree_path: worktree_path.to_path_buf(),
        disposition: Disposition::Removed, // overwritten below
        bytes_reclaimed: 0,
    };

    // Symlink guard: a symlink under `.cas/worktrees/` is ambiguous —
    // someone (race, bug, or intent) placed a link pointing at a directory
    // that probably isn't a real factory worktree. Do not follow it into
    // any destructive path; refuse and let the operator investigate.
    if let Ok(md) = std::fs::symlink_metadata(worktree_path) {
        if md.file_type().is_symlink() {
            rec.disposition = Disposition::Error {
                reason: format!(
                    "refusing to process symlink at {} — resolve manually",
                    worktree_path.display()
                ),
            };
            return rec;
        }
    }

    let ownership = match inspect_worktree_ownership(repo_root, worktree_path, registered) {
        Ok(ownership) => ownership,
        Err(e) => {
            rec.disposition = Disposition::Error {
                reason: e.to_string(),
            };
            return rec;
        }
    };

    match check_worktree_lock(worktree_path, &ownership, registered) {
        Ok(WorktreeLockState::Locked { reason }) => {
            rec.disposition = Disposition::SkippedLocked { reason };
            return rec;
        }
        Err(e) => {
            rec.disposition = Disposition::Error {
                reason: e.to_string(),
            };
            return rec;
        }
        Ok(WorktreeLockState::Unlocked) => {}
    }

    // Classify state.
    let modified_files = match uncommitted_count(worktree_path) {
        Ok(n) => n,
        Err(e) => {
            rec.disposition = Disposition::Error {
                reason: format!("git status failed: {e}"),
            };
            return rec;
        }
    };
    let unmerged = match unmerged_count(worktree_path, parent) {
        Ok(n) => n,
        Err(e) => {
            rec.disposition = Disposition::Error {
                reason: format!("unmerged check failed vs '{parent}': {e}"),
            };
            return rec;
        }
    };

    match (modified_files > 0, unmerged > 0) {
        (true, true) => {
            rec.disposition = Disposition::SkippedDirtyUnmerged {
                modified_files,
                unmerged_commits: unmerged,
            };
            return rec;
        }
        (false, true) => {
            rec.disposition = Disposition::SkippedUnmerged {
                unmerged_commits: unmerged,
            };
            return rec;
        }
        (true, false) => {
            rec.disposition = Disposition::SkippedDirty { modified_files };
            return rec;
        }
        (false, false) => {
            let links = scan_project_node_modules_symlinks_into(worktree_path, repo_root);
            if !links.is_empty() {
                rec.disposition = Disposition::SkippedExternalSymlinks { links };
                return rec;
            }
            if opts.dry_run {
                rec.disposition = Disposition::WouldRemove;
                return rec;
            }
            let size = dir_size(worktree_path);
            if let Err(e) = remove_worktree_forced(repo_root, worktree_path) {
                rec.disposition = Disposition::Error {
                    reason: format!("remove failed: {e}"),
                };
                return rec;
            }
            rec.bytes_reclaimed = size;
            rec.disposition = Disposition::Removed;
        }
    }
    rec
}

fn uncommitted_count(worktree_path: &Path) -> std::io::Result<usize> {
    let out = git_in(worktree_path)
        .args(["status", "--porcelain=v1"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .count())
}

/// Count commits on HEAD that are not yet on `parent`.
///
/// Returns `Err` when the parent ref cannot be resolved so the caller treats
/// "unknown" as "unsafe to classify" rather than "zero unmerged commits" —
/// otherwise a repo where our parent fallback ("main") doesn't exist as a
/// local ref would cause committed-but-unmerged worktrees to be silently
/// classified as mergeable and deleted.
pub fn unmerged_count(worktree_path: &Path, parent: &str) -> std::io::Result<usize> {
    let out = git_in(worktree_path)
        .args(["rev-list", "--count", &format!("{parent}..HEAD")])
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        debug!(
            parent = parent,
            stderr = %stderr,
            "unmerged_count: git rev-list exited non-zero",
        );
        return Err(std::io::Error::other(format!(
            "git rev-list {parent}..HEAD failed — parent ref likely unknown: {}",
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0))
}

/// Resolve a parent branch that actually exists as a ref in `repo_root`.
/// Returns `None` when no local candidate can be verified; the caller
/// treats this as "cannot classify merge state" and skips the worktree
/// rather than falling back to a branch that may not exist.
pub fn resolve_parent_branch(repo_root: &Path) -> Option<String> {
    // 1. origin/HEAD symref.
    if let Ok(out) = git_in(repo_root)
        .args(["symbolic-ref", "refs/remotes/origin/HEAD"])
        .output()
    {
        if out.status.success() {
            let r = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if let Some(b) = r.strip_prefix("refs/remotes/origin/") {
                if !b.is_empty() && branch_exists(repo_root, &format!("origin/{b}")) {
                    return Some(format!("origin/{b}"));
                }
            }
        }
    }
    // Remote candidates win even when origin/HEAD has not been initialized.
    for candidate in [
        "origin/main",
        "origin/master",
        "origin/develop",
        "origin/trunk",
    ] {
        if branch_exists(repo_root, candidate) {
            return Some(candidate.to_string());
        }
    }
    // Repos without an origin can still sweep locally. An origin with no
    // recognized parent must fail closed rather than judging against local main.
    if git_in(repo_root)
        .args(["remote", "get-url", "origin"])
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return None;
    }
    // 2. Local candidates, verified.
    for candidate in ["main", "master", "develop", "trunk"] {
        if branch_exists(repo_root, candidate) {
            return Some(candidate.to_string());
        }
    }
    None
}

fn branch_exists(repo_root: &Path, reference: &str) -> bool {
    git_in(repo_root)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub(crate) fn git_in(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .current_dir(dir);
    cmd
}

#[derive(Debug, Clone)]
pub(crate) struct RegisteredWorktree {
    pub(crate) path: PathBuf,
    pub(crate) canonical_path: Option<PathBuf>,
    pub(crate) is_bare: bool,
    pub(crate) locked: bool,
    pub(crate) lock_reason: Option<String>,
}

/// Authoritative Git worktree inventory for `dir`, parsed from
/// `git worktree list --porcelain -z`.
pub(crate) fn list_registered_worktrees(dir: &Path) -> std::io::Result<Vec<RegisteredWorktree>> {
    let out = git_in(dir)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git worktree list --porcelain -z failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let stdout = std::str::from_utf8(&out.stdout).map_err(|e| {
        std::io::Error::other(format!(
            "git worktree list returned non-UTF-8 output in {}: {e}",
            dir.display()
        ))
    })?;
    let mut entries = Vec::new();
    let mut current: Option<RegisteredWorktree> = None;
    for field in stdout.split('\0') {
        if field.is_empty() {
            if let Some(wt) = current.take() {
                entries.push(wt);
            }
            continue;
        }
        if let Some(path) = field.strip_prefix("worktree ") {
            if let Some(wt) = current.take() {
                entries.push(wt);
            }
            let path = PathBuf::from(path);
            let canonical_path = std::fs::canonicalize(&path).ok();
            current = Some(RegisteredWorktree {
                path,
                canonical_path,
                is_bare: false,
                locked: false,
                lock_reason: None,
            });
        } else if let Some(wt) = current.as_mut() {
            if field == "bare" {
                wt.is_bare = true;
            } else if field == "locked" {
                wt.locked = true;
            } else if let Some(reason) = field.strip_prefix("locked ") {
                wt.locked = true;
                let trimmed = reason.trim();
                if !trimmed.is_empty() {
                    wt.lock_reason = Some(trimmed.to_string());
                }
            }
        }
    }
    if let Some(wt) = current {
        entries.push(wt);
    }
    Ok(entries)
}

/// Resolve the primary (non-bare) Git repository root containing `dir`.
///
/// Works from the primary checkout, any subdirectory, or any valid linked
/// worktree (including worktrees beneath a custom `worktrees.base_path`),
/// while stripping `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_COMMON_DIR`.
pub fn git_primary_repo_root(dir: &Path) -> std::io::Result<PathBuf> {
    let _toplevel = git_toplevel(dir)?;
    let worktrees = list_registered_worktrees(dir)?;
    let main = worktrees.first().ok_or_else(|| {
        std::io::Error::other(format!(
            "git worktree list returned no primary repository for {}",
            dir.display()
        ))
    })?;
    if main.is_bare {
        return Err(std::io::Error::other(format!(
            "bare repository {} cannot be swept as a single working copy",
            main.path.display()
        )));
    }
    Ok(main
        .canonical_path
        .clone()
        .unwrap_or_else(|| main.path.clone()))
}

#[derive(Debug, Clone)]
pub(crate) enum WorktreeOwnership {
    /// Active linked worktree whose Git administrative directory exists in `repo_root`.
    Registered {
        canonical_path: PathBuf,
        admin_dir: PathBuf,
    },
    /// Stale/pruned linked worktree whose `.git` file explicitly points to a
    /// direct child `<repo_common>/worktrees/<leaf>` that is positively
    /// `NotFound` on disk and absent from `git worktree list`.
    StaleMissingAdmin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeLockState {
    Unlocked,
    Locked { reason: Option<String> },
}

fn find_registered_entry<'a>(
    worktree_path: &Path,
    canonical_wt: &Path,
    registered: &'a [RegisteredWorktree],
) -> Option<&'a RegisteredWorktree> {
    registered.iter().find(|entry| {
        entry.canonical_path.as_deref() == Some(canonical_wt)
            || entry.path == worktree_path
            || entry.path == canonical_wt
    })
}

/// Verify that `worktree_path` is a linked git worktree owned by `repo_root`,
/// distinguishing active registrations from positively missing stale admin metadata.
///
/// Refuses symlinks, the primary checkout itself, standalone repositories,
/// plain directories, linked worktrees belonging to another repository, and
/// unreadable/corrupt administrative entries whose directory still exists.
pub(crate) fn inspect_worktree_ownership(
    repo_root: &Path,
    worktree_path: &Path,
    registered: &[RegisteredWorktree],
) -> std::io::Result<WorktreeOwnership> {
    let wt_meta = std::fs::symlink_metadata(worktree_path)?;
    if wt_meta.file_type().is_symlink() {
        return Err(std::io::Error::other(format!(
            "refusing to operate on symlink at {}",
            worktree_path.display()
        )));
    }
    if !wt_meta.is_dir() {
        return Err(std::io::Error::other(format!(
            "refusing non-directory worktree path {}",
            worktree_path.display()
        )));
    }

    let canonical_repo = std::fs::canonicalize(repo_root)?;
    let canonical_wt = std::fs::canonicalize(worktree_path)?;
    if canonical_wt == canonical_repo {
        return Err(std::io::Error::other(format!(
            "refusing to treat repository root {} as a worktree",
            worktree_path.display()
        )));
    }

    // Linked worktrees always have a regular `.git` file (`gitdir: ...`),
    // never a `.git/` directory (standalone repo) or symlink.
    let marker = worktree_path.join(".git");
    let marker_meta = std::fs::symlink_metadata(&marker).map_err(|e| {
        std::io::Error::other(format!(
            "refusing unowned checkout {} without linked worktree .git file: {e}",
            worktree_path.display()
        ))
    })?;
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return Err(std::io::Error::other(format!(
            "refusing non-linked-worktree checkout {} (.git is not a regular file)",
            worktree_path.display()
        )));
    }

    let repo_common = git_common_dir(repo_root)?;
    if let Ok(wt_common) = git_common_dir(worktree_path) {
        if wt_common != repo_common {
            return Err(std::io::Error::other(format!(
                "refusing foreign worktree {} (owned by {}, not {})",
                worktree_path.display(),
                wt_common.display(),
                repo_common.display()
            )));
        }
        let wt_toplevel = git_toplevel(worktree_path)?;
        if wt_toplevel != canonical_wt {
            return Err(std::io::Error::other(format!(
                "refusing path {} whose git toplevel is {}",
                worktree_path.display(),
                wt_toplevel.display()
            )));
        }
        let admin_dir = git_dir(worktree_path)?;
        if admin_dir == repo_common {
            return Err(std::io::Error::other(format!(
                "refusing primary checkout git dir at {}",
                worktree_path.display()
            )));
        }
        return Ok(WorktreeOwnership::Registered {
            canonical_path: canonical_wt,
            admin_dir,
        });
    }

    // Stale/pruned linked worktree: accept ONLY when `.git` explicitly points
    // to a direct child `<repo_common>/worktrees/<leaf>`, that admin directory
    // is positively `NotFound` on disk, and the path is absent from
    // `git worktree list`.
    let Some(admin_dir) = parse_owned_worktree_admin_dir(&marker, &canonical_wt, &repo_common)
    else {
        return Err(std::io::Error::other(format!(
            "refusing foreign or unowned worktree {} (does not belong to {})",
            worktree_path.display(),
            repo_root.display()
        )));
    };

    match std::fs::symlink_metadata(&admin_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if find_registered_entry(worktree_path, &canonical_wt, registered).is_some() {
                return Err(std::io::Error::other(format!(
                    "refusing worktree {} still listed in git worktree list despite missing {}",
                    worktree_path.display(),
                    admin_dir.display()
                )));
            }
            Ok(WorktreeOwnership::StaleMissingAdmin)
        }
        Ok(_) => Err(std::io::Error::other(format!(
            "refusing worktree {} whose Git administrative directory {} still exists but could not be opened",
            worktree_path.display(),
            admin_dir.display()
        ))),
        Err(e) => Err(std::io::Error::other(format!(
            "cannot verify whether Git administrative directory {} is missing: {e}",
            admin_dir.display()
        ))),
    }
}

/// Check whether a repo-owned linked worktree is locked in Git or missing from
/// `git worktree list`.
///
/// Consults both `git worktree list --porcelain -z` and `<admin_dir>/locked`,
/// failing closed whenever lock state or registration is uncertain.
pub(crate) fn check_worktree_lock(
    worktree_path: &Path,
    ownership: &WorktreeOwnership,
    registered: &[RegisteredWorktree],
) -> std::io::Result<WorktreeLockState> {
    let WorktreeOwnership::Registered {
        canonical_path,
        admin_dir,
    } = ownership
    else {
        return Ok(WorktreeLockState::Unlocked);
    };

    let entry = find_registered_entry(worktree_path, canonical_path, registered);
    if let Some(registered_entry) = entry {
        if registered_entry.locked {
            return Ok(WorktreeLockState::Locked {
                reason: registered_entry.lock_reason.clone(),
            });
        }
    }

    let lock_file = admin_dir.join("locked");
    match std::fs::symlink_metadata(&lock_file) {
        Ok(_) => {
            let reason = std::fs::read_to_string(&lock_file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Ok(WorktreeLockState::Locked { reason });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(std::io::Error::other(format!(
                "cannot inspect Git lock file {}: {e}",
                lock_file.display()
            )));
        }
    }

    if entry.is_none() {
        return Err(std::io::Error::other(format!(
            "worktree {} is not listed in git worktree list; preserving checkout",
            worktree_path.display()
        )));
    }

    Ok(WorktreeLockState::Unlocked)
}

fn git_common_dir(dir: &Path) -> std::io::Result<PathBuf> {
    let out = git_in(dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git rev-parse --git-common-dir failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let raw = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let resolved = if raw.is_absolute() {
        raw
    } else {
        dir.join(raw)
    };
    std::fs::canonicalize(resolved)
}

fn git_dir(dir: &Path) -> std::io::Result<PathBuf> {
    let out = git_in(dir).args(["rev-parse", "--git-dir"]).output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git rev-parse --git-dir failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let raw = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let resolved = if raw.is_absolute() {
        raw
    } else {
        dir.join(raw)
    };
    std::fs::canonicalize(resolved)
}

fn git_toplevel(dir: &Path) -> std::io::Result<PathBuf> {
    let out = git_in(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git rev-parse --show-toplevel failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    std::fs::canonicalize(String::from_utf8_lossy(&out.stdout).trim())
}

fn parse_owned_worktree_admin_dir(
    marker: &Path,
    canonical_wt: &Path,
    repo_common: &Path,
) -> Option<PathBuf> {
    let content = std::fs::read_to_string(marker).ok()?;
    let raw = content
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let raw_path = Path::new(raw);
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canonical_wt.join(raw_path)
    };
    let normalized = normalize_lexical(&joined)?;
    let leaf = normalized.file_name()?;
    if leaf.is_empty() {
        return None;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&normalized) {
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let worktrees_dir = normalized.parent()?;
    if worktrees_dir.file_name() != Some(std::ffi::OsStr::new("worktrees")) {
        return None;
    }
    let git_dir = worktrees_dir.parent()?;
    if std::fs::canonicalize(git_dir).ok().as_deref() != Some(repo_common) {
        return None;
    }
    match std::fs::symlink_metadata(worktrees_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            if std::fs::canonicalize(worktrees_dir).ok().as_deref()
                != Some(repo_common.join("worktrees").as_path())
            {
                return None;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(repo_common.join("worktrees").join(leaf))
}

fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Some(out)
}

fn remove_worktree_forced(repo_root: &Path, worktree_path: &Path) -> std::io::Result<()> {
    remove_worktree_dir(repo_root, worktree_path)?;
    integration::after_worktree_removed(repo_root, worktree_path);
    Ok(())
}

pub(crate) fn remove_worktree_dir(repo_root: &Path, worktree_path: &Path) -> std::io::Result<()> {
    // Symlink guard: `remove_dir_all` follows symlinks on some platforms,
    // so a worktree path that was replaced by a symlink (race, accidental
    // `ln -s`) could delete the target instead. Refuse to touch symlinks
    // outright — the caller can inspect the disposition and decide.
    if let Ok(md) = std::fs::symlink_metadata(worktree_path) {
        if md.file_type().is_symlink() {
            return Err(std::io::Error::other(format!(
                "refusing to remove symlink at {}",
                worktree_path.display()
            )));
        }
    }
    // Never pass `--force` twice (`-f -f`); a single `--force` removes clean
    // unlocked checkouts while honoring Git's refusal on locked worktrees.
    let out = git_in(repo_root)
        .args([
            "worktree",
            "remove",
            "--force",
            worktree_path
                .to_str()
                .ok_or_else(|| std::io::Error::other("non-utf8 path"))?,
        ])
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let git_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // Honor Git's refusal for every existing registration (including locked
    // worktrees, foreign checkouts, and any uncertain state). Only fall back
    // to `remove_dir_all` when `worktree_path` is positively proven to be a
    // stale linked worktree of `repo_root` whose Git administrative directory
    // is missing (`NotFound`) and absent from `git worktree list`.
    let registered = list_registered_worktrees(repo_root).map_err(|list_err| {
        std::io::Error::other(format!(
            "git worktree remove failed ({git_stderr}); cannot verify worktree registration ({list_err}); refusing fallback remove_dir_all"
        ))
    })?;
    match inspect_worktree_ownership(repo_root, worktree_path, &registered) {
        Ok(WorktreeOwnership::StaleMissingAdmin) => {
            std::fs::remove_dir_all(worktree_path).map_err(|e| {
                std::io::Error::other(format!(
                    "git worktree remove failed ({git_stderr}) and stale-worktree fallback remove_dir_all also failed: {e}"
                ))
            })?;
            Ok(())
        }
        Ok(WorktreeOwnership::Registered { admin_dir, .. }) => Err(std::io::Error::other(format!(
            "git worktree remove refused registered worktree {} (admin dir {} exists): {git_stderr}",
            worktree_path.display(),
            admin_dir.display(),
        ))),
        Err(ownership_err) => Err(std::io::Error::other(format!(
            "git worktree remove failed ({git_stderr}); refusing fallback remove_dir_all: {ownership_err}"
        ))),
    }
}

fn dir_size(path: &Path) -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(md) = std::fs::symlink_metadata(p) else {
            return 0;
        };
        if md.is_symlink() {
            return md.len();
        }
        if md.is_dir() {
            let mut total: u64 = 0;
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    total = total.saturating_add(walk(&e.path()));
                }
            }
            total
        } else {
            md.len()
        }
    }
    walk(path)
}

#[cfg(test)]
mod tests;
