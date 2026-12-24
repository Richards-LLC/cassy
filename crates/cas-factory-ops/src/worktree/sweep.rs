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
    let has_origin = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(repo_root)
        .output()
        .is_ok_and(|out| out.status.success());
    if has_origin {
        match Command::new("git")
            .args(["fetch", "--quiet", "origin"])
            .current_dir(repo_root)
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
    let commit = Command::new("git")
        .args(["rev-parse", "--verify", &format!("{parent}^{{commit}}")])
        .current_dir(repo_root)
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
            None => sweep_one_worktree(repo_root, &path, opts, &commit),
        };
        report.worktrees.push(rec);
    }

    // Always `git worktree prune` at the end — reaps /tmp/cas-*-wt style
    // prunables and stale entries even when we removed nothing ourselves.
    if any_worktrees && !opts.dry_run {
        match Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(repo_root)
            .output()
        {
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

    if let Err(e) = ensure_worktree_owned_by_repo(repo_root, worktree_path) {
        rec.disposition = Disposition::Error {
            reason: e.to_string(),
        };
        return rec;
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
    let out = Command::new("git")
        .args(["status", "--porcelain=v1"])
        .current_dir(worktree_path)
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
    let out = Command::new("git")
        .args(["rev-list", "--count", &format!("{parent}..HEAD")])
        .current_dir(worktree_path)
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
    if let Ok(out) = Command::new("git")
        .args(["symbolic-ref", "refs/remotes/origin/HEAD"])
        .current_dir(repo_root)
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
    if Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(repo_root)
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
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", reference])
        .current_dir(repo_root)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Verify that `worktree_path` is a linked git worktree owned by `repo_root`.
///
/// Refuses symlinks, the primary checkout itself, standalone repositories,
/// plain directories, and linked worktrees belonging to another repository so
/// a foreign checkout can never be classified under the wrong repo or reach
/// recursive deletion after `git worktree remove` refuses ownership.
pub(crate) fn ensure_worktree_owned_by_repo(
    repo_root: &Path,
    worktree_path: &Path,
) -> std::io::Result<()> {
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
        return Ok(());
    }

    // Stale/pruned linked worktree: git could not open its admin entry, so
    // accept it only when its `.git` file explicitly points at a direct child
    // `<repo_common>/worktrees/<name>` belonging to `repo_root`.
    if linked_gitdir_belongs_to_repo(&marker, &canonical_wt, &repo_common) {
        return Ok(());
    }

    Err(std::io::Error::other(format!(
        "refusing foreign or unowned worktree {} (does not belong to {})",
        worktree_path.display(),
        repo_root.display()
    )))
}

fn git_common_dir(dir: &Path) -> std::io::Result<PathBuf> {
    let out = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(dir)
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

fn git_toplevel(dir: &Path) -> std::io::Result<PathBuf> {
    let out = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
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

fn linked_gitdir_belongs_to_repo(
    marker: &Path,
    canonical_wt: &Path,
    repo_common: &Path,
) -> bool {
    let Ok(content) = std::fs::read_to_string(marker) else {
        return false;
    };
    let Some(raw) = content
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let raw_path = Path::new(raw);
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canonical_wt.join(raw_path)
    };
    let Some(normalized) = normalize_lexical(&joined) else {
        return false;
    };
    let Some(leaf) = normalized.file_name() else {
        return false;
    };
    if leaf.is_empty() {
        return false;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&normalized) {
        if meta.file_type().is_symlink() {
            return false;
        }
    }
    let Some(worktrees_dir) = normalized.parent() else {
        return false;
    };
    if worktrees_dir.file_name() != Some(std::ffi::OsStr::new("worktrees")) {
        return false;
    }
    let Some(git_dir) = worktrees_dir.parent() else {
        return false;
    };
    if std::fs::canonicalize(git_dir).ok().as_deref() != Some(repo_common) {
        return false;
    }
    if let Ok(meta) = std::fs::symlink_metadata(worktrees_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return false;
        }
        if std::fs::canonicalize(worktrees_dir).ok().as_deref()
            != Some(repo_common.join("worktrees").as_path())
        {
            return false;
        }
    }
    true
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
    let out = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args([
            "worktree",
            "remove",
            "--force",
            worktree_path
                .to_str()
                .ok_or_else(|| std::io::Error::other("non-utf8 path"))?,
        ])
        .current_dir(repo_root)
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let git_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // Never fall back to recursive deletion unless `worktree_path` is proven
    // to be a linked worktree owned by `repo_root`. When Git refuses a
    // foreign checkout ("is not a working tree"), we must fail closed.
    ensure_worktree_owned_by_repo(repo_root, worktree_path).map_err(|ownership_err| {
        std::io::Error::other(format!(
            "git worktree remove failed ({git_stderr}); refusing fallback remove_dir_all: {ownership_err}"
        ))
    })?;
    // Fall back to plain directory removal only for repo-owned worktrees
    // where git refused (e.g. stale/pruned registration). Propagate the
    // fallback error — silent swallow would hide permanent leaks where both
    // git and fs::remove_dir_all fail.
    std::fs::remove_dir_all(worktree_path).map_err(|e| {
        std::io::Error::other(format!(
            "git worktree remove failed ({git_stderr}) and fallback remove_dir_all also failed: {e}"
        ))
    })?;
    Ok(())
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
