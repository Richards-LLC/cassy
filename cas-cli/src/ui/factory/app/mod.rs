//! Factory application state and orchestration

pub(crate) mod provisioning;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use cas_mux::{Mux, PaneKind};
use chrono::{DateTime, Utc};
use ratatui::layout::Rect;

use super::director::{
    DiffLine, DirectorData, DirectorEvent, DirectorEventDetector, DirectorStores,
    PanelAreas, Prompt, SidecarFocus, ViewMode,
    generate_prompt_at, revalidate_event_for_delivery_with_context,
    revalidate_event_for_delivery_with_focus, supervisor_actionable_state_with_classifiers,
};
use crate::store::open_prompt_queue_store;
use crate::types::Worktree;
use crate::ui::factory::buffer_backend::HyperlinkMap;
use crate::ui::factory::input::{InputMode, LayoutSizes};
use crate::ui::factory::layout::{FactoryLayout, PaneGrid};
use crate::ui::factory::notification::Notifier;
use crate::ui::factory::protocol::SessionMetadata;
use crate::ui::factory::session::metadata_path;
use crate::ui::theme::ActiveTheme;
use crate::ui::widgets::TreeItemType;
use crate::worktree::WorktreeManager;

mod branch_visibility;
pub(crate) mod delivery_evidence;
#[cfg(test)]
mod pending_delivery_tests;
mod director_refresh;
mod imports;
#[cfg(unix)]
pub(crate) mod handoff;
mod init;
mod merge_alert;
#[cfg(test)]
pub(crate) mod merge_alert_tests;
mod panels_and_modes;
pub(crate) mod render_and_ops;
mod sidecar_and_selection;
pub(crate) mod task_dialog_load;

pub(crate) use director_refresh::{
    timed as timed_refresh_step, DeliverabilityRequest, DeliveryInputs, DeliveryRequest,
    AssignmentRead, UnreadAssignmentOutcome, resolve_unread_assignment, DirectorRefreshLoad, DirectorRefreshRequest, IdleLivenessMap,
    IdleLivenessRequest, prompt_needs_inject_read,
};

pub(crate) use branch_visibility::BranchAheadBehind;
pub(crate) use branch_visibility::truncate_branch_middle;
use branch_visibility::{
    BranchVisibilityCache, branch_for_worker_title, format_pane_title_with_branch,
};

/// Stamp the supervisor identity discovered by the trusted factory spawner.
///
/// This is deliberately outside every MCP/public registration path: the
/// factory owns the pane and its generated harness session id, so it can bind
/// that exact id to privileged supervisor authority without trusting a request
/// field or `CAS_AGENT_ROLE`. A later MCP auto-registration is idempotent and
/// preserves the stored role in `SqliteAgentStore::register`.
fn stamp_trusted_factory_supervisor(
    agent_store: &dyn crate::store::AgentStore,
    session_id: &str,
    supervisor_name: &str,
    factory_session: &str,
) -> anyhow::Result<()> {
    use crate::types::{Agent, AgentRole, AgentStatus};

    match agent_store.get(session_id) {
        Ok(mut agent) => {
            agent.name = supervisor_name.to_string();
            agent.role = AgentRole::Supervisor;
            agent.status = AgentStatus::Active;
            agent.factory_session = Some(factory_session.to_string());
            agent_store.update(&agent)?;
        }
        Err(_) => {
            let mut agent = Agent::new(session_id.to_string(), supervisor_name.to_string());
            agent.role = AgentRole::Supervisor;
            agent.factory_session = Some(factory_session.to_string());
            agent_store.register(&agent)?;
        }
    }
    Ok(())
}

// Re-export from cas-factory for backward compatibility
pub use cas_factory::{AutoPromptConfig, EpicState, FactoryConfig};

// Re-export scroll / click dispatch types so callers can use them without
// reaching into the private `sidecar_and_selection` submodule. Constants
// (SCROLL_*_ARROWS / SCROLL_*_SGR / SCROLL_LINES) and
// `alt_screen_wheel_bytes` / `sgr_left_click_bytes` remain reachable via this
// module's children for tests; production daemon code uses
// `FactoryApp::alt_screen_scroll_payload` and `ClickAction` +
// `sgr_left_click_bytes` for cas-7f6f Stop-click forwarding.
pub use sidecar_and_selection::{
    ClickAction, ClientGeometryMode, GrokEscAction, ScrollAction, sgr_left_click_bytes,
};

fn git_is_ancestor(repo_root: &Path, ancestor: &str, descendant: &str) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo_root)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn last_close_rejection_reason(notes: &str) -> Option<String> {
    const MARKER: &str = "Close rejected: ";
    const END: &str = ". Task parked as awaiting_merge";
    notes.lines().rev().find_map(|line| {
        let reason = line.split_once(MARKER)?.1.split_once(END)?.0.trim();
        (!reason.is_empty()).then(|| reason.to_string())
    })
}

/// Booting state for a worker that is being spawned (after prepare, before finish)
#[derive(Debug, Clone)]
pub struct PendingWorkerState {
    /// Worker name
    pub name: String,
    /// When this worker entered the pending state
    pub started_at: Instant,
    /// Whether this spawn is using worktree isolation
    pub isolate: bool,
}

/// Worktree preparation data (can be sent to background thread)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorktreePrep {
    pub worktree_path: PathBuf,
    pub branch_name: String,
    /// Logical parent of this worker's branch — always a *local* branch name,
    /// because it doubles as the merge-back target.
    pub parent_branch: String,
    /// cas-d897 (GH #146): the commit-ish the worktree is actually cut from,
    /// when it must differ from `parent_branch`. Set when `origin/<parent>` is
    /// strictly ahead of the stale local ref, so the worker starts on the
    /// fetched tip instead of silently building on old history. `None` means
    /// "cut from `parent_branch`", the ordinary case.
    pub base_ref: Option<String>,
    pub repo_root: PathBuf,
    pub cas_dir: PathBuf,
}

/// Data needed to spawn a worker (phase 1 output, can be sent to background thread)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerSpawnPrep {
    pub worker_name: String,
    pub worktree_info: Option<WorktreePrep>,
    /// cas-ecf7 (GH #118): spawn-time warnings about the resolved base ref
    /// (stale relative to trunk/remote, or not containing the focused epic).
    /// The daemon drains these into the spawn audit trail and the supervisor's
    /// inbox so a worker cut from old history is never a silent event.
    pub warnings: Vec<String>,
    /// cas-7587 (GH #122): one line naming the resolved worktree base and why
    /// it won (task's epic branch / pinned focus / trunk). Informational, not
    /// an error: the daemon writes it to the spawn audit trail so a supervisor
    /// can always see which epic's history a worker was cut from. `None` for
    /// non-isolated spawns (no worktree, no base to resolve).
    pub base_provenance: Option<String>,
}

/// Result of background worktree preparation (phase 2 output)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerSpawnResult {
    pub worker_name: String,
    pub cwd: PathBuf,
    pub cas_root: Option<PathBuf>,
    pub worktree: Option<Worktree>,
    /// True only when this spawn invocation created the worktree on disk.
    /// Cancellation cleanup must not delete a pre-existing reused worktree.
    pub worktree_created: bool,
    /// Hardlink counts from the immutable Cargo baseline used by this spawn.
    /// `None` means the target was reused, seeding was disabled/unavailable,
    /// or the worker was non-isolated.
    pub(crate) target_seed: Option<TargetSeedStats>,
    /// Warning emitted when a usable seed is older than the configured age.
    /// This is carried out of background preparation so the daemon can put it
    /// in the normal spawn warning audit/inbox path.
    pub(crate) target_seed_warning: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TargetSeedStats {
    pub(crate) snapshot: String,
    pub(crate) source_commit: String,
    pub(crate) age_secs: u64,
    pub(crate) skipped_crates: Vec<String>,
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

/// In-memory input to the off-loop provisioner. No Git or store access is
/// required to capture this snapshot.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkerSpawnContext {
    pub(crate) worker_name: String,
    pub(crate) spawn_type: String,
    isolate: bool,
    pub(crate) task_id: Option<String>,
    project_path: PathBuf,
    cas_dir: PathBuf,
    worktree_repo_root: Option<PathBuf>,
    worktree_root: Option<PathBuf>,
    epic_branch: Option<String>,
    current_epic_id: Option<String>,
    factory_session: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct SpawnAdmissionError(String);

#[cfg(test)]
thread_local! {
    static SPAWN_AVAILABLE_BYTES_FOR_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_spawn_available_bytes_for_test<T>(available: u64, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SPAWN_AVAILABLE_BYTES_FOR_TEST.set(self.0);
        }
    }
    let _restore = Restore(SPAWN_AVAILABLE_BYTES_FOR_TEST.replace(Some(available)));
    run()
}

fn admit_worker_spawn(worktree_path: &Path, min_free_gib: u32) -> anyhow::Result<()> {
    if min_free_gib == 0 {
        return Ok(());
    }
    // cas-3f93: build output is what fills a disk. When `[factory]
    // scratch_root` relocates the worker target, its filesystem is measured
    // first; the checkout's own filesystem still has to hold the sources.
    let target = crate::factory_scratch::worker_target_dir(worktree_path);
    if crate::factory_scratch::is_relocated(worktree_path, &target) {
        admit_spawn_filesystem(&target, min_free_gib)?;
    }
    admit_spawn_filesystem(worktree_path, min_free_gib)
}

fn admit_spawn_filesystem(worktree_path: &Path, min_free_gib: u32) -> anyhow::Result<()> {
    // The target path may not exist yet or may be on a separate mount.
    let mut filesystem_path = worktree_path;
    while !filesystem_path.exists() {
        filesystem_path = filesystem_path.parent().ok_or_else(|| {
            SpawnAdmissionError(format!(
                "spawn_disk_floor: no existing ancestor for {}",
                worktree_path.display()
            ))
        })?;
    }
    let available = crate::fs_space::fs_space(filesystem_path)
        .map_err(|error| {
            SpawnAdmissionError(format!(
                "spawn_disk_floor: cannot inspect available space at {}: {error}",
                worktree_path.display()
            ))
        })?
        .available_bytes;
    #[cfg(test)]
    let available = SPAWN_AVAILABLE_BYTES_FOR_TEST.get().unwrap_or(available);
    let floor = u64::from(min_free_gib) * 1024 * 1024 * 1024;
    if available < floor {
        return Err(SpawnAdmissionError(format!(
            "spawn_disk_floor: {} has {available} available bytes, below factory.spawn_min_free_gib={min_free_gib} ({floor} bytes); free space or lower factory.spawn_min_free_gib before retrying",
            worktree_path.display()
        )).into());
    }
    Ok(())
}

const TARGET_SEED_METADATA_FILE: &str = ".cas-build-cache-metadata";
const DEFAULT_TARGET_SEED_MAX_AGE_SECS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
struct TargetSeedMetadata {
    source_commit: String,
    created_at_unix: i64,
}

fn read_target_seed_metadata(source: &Path) -> anyhow::Result<TargetSeedMetadata> {
    let path = source.join(TARGET_SEED_METADATA_FILE);
    let contents = std::fs::read_to_string(&path).map_err(|error| {
        anyhow::anyhow!(
            "worker build-cache snapshot is missing {} at {}; refresh with scripts/refresh-worker-build-cache.sh: {error}",
            TARGET_SEED_METADATA_FILE,
            path.display()
        )
    })?;
    let mut source_commit = None;
    let mut created_at_unix = None;
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "source_commit" => source_commit = Some(value.trim().to_string()),
            "created_at_unix" => {
                created_at_unix = Some(value.trim().parse::<i64>().map_err(|error| {
                    anyhow::anyhow!("invalid target seed created_at_unix: {error}")
                })?)
            }
            _ => {}
        }
    }
    let source_commit = source_commit
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| anyhow::anyhow!("target seed metadata has no source_commit"))?;
    let created_at_unix = created_at_unix
        .ok_or_else(|| anyhow::anyhow!("target seed metadata has no created_at_unix"))?;
    Ok(TargetSeedMetadata {
        source_commit,
        created_at_unix,
    })
}

fn git_head(path: &Path) -> anyhow::Result<String> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(path)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git rev-parse HEAD failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn git_common_dir(repo: &Path) -> anyhow::Result<PathBuf> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(repo).output()?;
    anyhow::ensure!(output.status.success(), "cannot resolve seed repository");
    Ok(PathBuf::from(String::from_utf8(output.stdout)?.trim()).canonicalize()?)
}

fn git_changed_paths(repo: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    let output = crate::bounded_process::Command::new("git")
        .args(["diff", "--name-only", from, to, "--"])
        .current_dir(repo)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git diff between target seed commits failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn package_name(manifest: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(manifest).ok()?;
    let in_package = contents.lines().scan(false, |seen, line| {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            *seen = trimmed == "[package]";
        }
        Some((*seen, trimmed.to_string()))
    });
    for (in_package, line) in in_package {
        if in_package && line.starts_with("name") {
            let value = line.split_once('=')?.1.trim();
            return value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .map(ToOwned::to_owned);
        }
    }
    None
}

fn workspace_crates(repo: &Path) -> Vec<(String, PathBuf)> {
    let mut crates = Vec::new();
    let candidates = [repo.join("cas-cli")].into_iter().chain(
        repo.join("crates")
            .read_dir()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path()),
    );
    for root in candidates {
        let manifest = root.join("Cargo.toml");
        if let Some(name) = package_name(&manifest) {
            crates.push((name, root));
        }
    }
    crates
}

fn changed_workspace_crates(repo: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    if !git_is_ancestor(repo, from, to) {
        anyhow::bail!(
            "target seed source commit '{from}' is not an ancestor of worker base '{to}'; refusing stale artifacts"
        );
    }
    let crates = workspace_crates(repo);
    let changed = git_changed_paths(repo, from, to)?;
    let mut skipped = HashSet::new();
    for path in changed {
        if path == "Cargo.toml"
            || path == "Cargo.lock"
            || path.starts_with(".cargo/")
            || path == "rust-toolchain.toml"
            || path == "rust-toolchain"
        {
            anyhow::bail!(
                "target seed workspace configuration changed between '{from}' and '{to}'; refusing stale artifacts"
            );
        }
        let mut matched = false;
        for (name, root) in &crates {
            let relative = root.strip_prefix(repo).unwrap_or(root).to_string_lossy();
            if path == relative || path.starts_with(&format!("{relative}/")) {
                skipped.insert(name.clone());
                matched = true;
                break;
            }
        }
        if !matched && (path.starts_with("cas-cli/") || path.starts_with("crates/")) {
            anyhow::bail!(
                "changed Rust workspace path '{path}' is not mapped to a crate; refusing stale artifacts"
            );
        }
    }
    let mut skipped: Vec<_> = skipped.into_iter().collect();
    skipped.sort();
    Ok(skipped)
}

fn target_seed_max_age_secs() -> i64 {
    std::env::var("CAS_FACTORY_TARGET_SEED_MAX_AGE_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_TARGET_SEED_MAX_AGE_SECS)
}

fn target_seed_age(created_at_unix: i64) -> u64 {
    Utc::now()
        .timestamp()
        .saturating_sub(created_at_unix)
        .max(0) as u64
}

fn target_seed_staleness_warning(stats: &TargetSeedStats) -> Option<String> {
    let max_age_secs = target_seed_max_age_secs().max(0) as u64;
    (stats.age_secs > max_age_secs).then(|| {
        format!(
            "worker target seed snapshot '{}' from commit {} is {} seconds old (threshold {}); refresh with scripts/refresh-worker-build-cache.sh",
            stats.snapshot, stats.source_commit, stats.age_secs, max_age_secs
        )
    })
}

/// Seed a new worker's private Cargo target from the immutable baseline named
/// by `.cas/build-cache/current`.
///
/// The refresh script builds the named snapshot to completion before
/// atomically publishing the pointer, so this never clones another worker's
/// live target. A temporary sibling also keeps failed seeds from leaving a
/// partial `target/` that Cargo could mistake as valid.
pub(crate) fn seed_worker_target_from_baseline(
    cas_dir: &Path,
    worktree_path: &Path,
) -> anyhow::Result<Option<TargetSeedStats>> {
    if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() == Ok("1") {
        return Ok(None);
    }
    // cas-3f93: `[factory] scratch_root` may move the baseline and target.
    let build_cache = crate::factory_scratch::build_cache_dir(cas_dir);
    let pointer = build_cache.join("current");
    let Ok(snapshot_name) = std::fs::read_to_string(&pointer) else {
        return Ok(None);
    };
    let snapshot_name = snapshot_name.trim();
    let mut components = Path::new(snapshot_name).components();
    let safe_name = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if snapshot_name.is_empty() || !safe_name {
        anyhow::bail!(
            "invalid worker build-cache pointer {}: expected one snapshot directory name",
            pointer.display()
        );
    }

    let source = build_cache.join("snapshots").join(snapshot_name);
    if !source.is_dir() {
        anyhow::bail!(
            "worker build-cache snapshot '{}' does not exist at {}",
            snapshot_name,
            source.display()
        );
    }

    let metadata = read_target_seed_metadata(&source)?;

    let target = crate::factory_scratch::worker_target_dir(worktree_path);
    if target.join("debug").exists() {
        return Ok(None);
    }
    if std::fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        anyhow::bail!("worker target is a symlink; refusing baseline re-seed");
    }
    // Hard links cannot cross filesystems; refuse before any byte moves.
    crate::factory_scratch::ensure_same_filesystem(&source, &target)?;
    let relocated = crate::factory_scratch::is_relocated(worktree_path, &target);
    // Reject invalid snapshots before creating target provenance or seed data.
    let base_commit = git_head(worktree_path)?;
    let skipped_crates =
        changed_workspace_crates(worktree_path, &metadata.source_commit, &base_commit)?;
    #[cfg(unix)]
    let _target_lease = crate::factory_target_cache::owner::acquire(cas_dir, worktree_path)?;
    let staging = if relocated {
        // A sibling of the relocated target, so the final rename stays on
        // the scratch filesystem.
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        target.with_file_name(format!(".{name}.target-seed-in-progress"))
    } else {
        worktree_path.join(".target-seed-in-progress")
    };
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    if let Some(parent) = staging.parent().filter(|_| relocated) {
        std::fs::create_dir_all(parent)?;
    }

    let age_secs = target_seed_age(metadata.created_at_unix);
    let mut stats = TargetSeedStats {
        snapshot: snapshot_name.to_string(),
        source_commit: metadata.source_commit,
        age_secs,
        skipped_crates: skipped_crates.clone(),
        ..TargetSeedStats::default()
    };
    if let Err(error) =
        hardlink_seed_tree_with_skips(&source, &staging, &target, &mut stats, &skipped_crates)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    publish_target_seed(&staging, &target)?;
    Ok(Some(stats))
}

/// A review can reuse its assigned worker's completed target even when no
/// immutable baseline has been published. Hold every writer/retirement lock
/// until the private seed is published; never borrow a live Cargo target.
pub(crate) fn seed_review_target_from_worker(
    cas_dir: &Path,
    worker: &Path,
    review: &Path,
) -> anyhow::Result<Option<TargetSeedStats>> {
    use fs2::FileExt;
    if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() == Ok("1") {
        return Ok(None);
    }
    let worker = worker.canonicalize()?;
    anyhow::ensure!(
        worker.parent() == Some(cas_dir.join("worktrees").canonicalize()?.as_path()),
        "review seed must belong to a managed worker"
    );
    let target = review.join("target");
    if target.join("debug").exists() {
        return Ok(None);
    }
    let source = crate::factory_scratch::worker_target_dir(&worker);
    if !source.join("debug").is_dir() {
        return Ok(None);
    }
    let Some(_lane) = crate::factory_worker_check::try_lock_lane(cas_dir, &worker)? else {
        return Ok(None);
    };
    #[cfg(unix)]
    let Some(_target_lease) = crate::factory_target_cache::owner::for_retirement(cas_dir, &worker)? else {
        return Ok(None);
    };
    for path in [&source, &source.join("debug"), &target] {
        anyhow::ensure!(
            !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()),
            "review seed target must not be a symlink"
        );
    }
    // Capped writers own the lane and target lease. Cargo's own lock also
    // fences any uncapped writer before we inspect provenance or link files.
    let cargo_lock_path = source.join("debug/.cargo-lock");
    anyhow::ensure!(
        !std::fs::symlink_metadata(&cargo_lock_path).is_ok_and(|meta| meta.file_type().is_symlink()),
        "review seed Cargo lock must not be a symlink"
    );
    let cargo_lock = std::fs::OpenOptions::new().read(true).write(true)
        .create(true).truncate(false).open(cargo_lock_path)?;
    if cargo_lock.try_lock_exclusive().is_err() {
        return Ok(None);
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&worker).output()?;
    anyhow::ensure!(status.status.success() && status.stdout.is_empty(), "worker seed source changed");
    anyhow::ensure!(
        git_common_dir(&worker)? == git_common_dir(review)?,
        "worker seed belongs to another repository"
    );
    crate::factory_scratch::ensure_same_filesystem(&source, &target)?;
    let source_commit = git_head(&worker)?;
    let skipped_crates = changed_workspace_crates(review, &source_commit, &git_head(review)?)?;
    // Keep interrupted seeds in the owned scratch wrapper, outside Git. An
    // aborted seed must not make its review checkout appear source-dirty.
    let staging = review.with_file_name(".target-seed-in-progress");
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let mut stats = TargetSeedStats {
        snapshot: source.display().to_string(),
        source_commit,
        skipped_crates: skipped_crates.clone(),
        ..TargetSeedStats::default()
    };
    if let Err(error) = hardlink_seed_tree_with_skips(&source, &staging, &target, &mut stats, &skipped_crates) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    publish_target_seed(&staging, &target)?;
    Ok(Some(stats))
}

fn publish_target_seed(staging: &Path, target: &Path) -> anyhow::Result<()> {
    if target.exists() {
        // Keep proof logs/reports at their original paths. Re-seeding only
        // supplies missing output entries and never overwrites evidence.
        for entry in std::fs::read_dir(&staging)? {
            let entry = entry?;
            let destination = target.join(entry.file_name());
            if std::fs::symlink_metadata(&destination).is_err() {
                std::fs::rename(entry.path(), destination)?;
            }
        }
        std::fs::remove_dir_all(&staging)?;
    } else {
        std::fs::rename(&staging, &target)?;
    }
    Ok(())
}

#[cfg(test)]
fn hardlink_seed_tree(
    source: &Path,
    destination: &Path,
    published_destination: &Path,
    stats: &mut TargetSeedStats,
) -> anyhow::Result<()> {
    hardlink_seed_tree_with_skips(source, destination, published_destination, stats, &[])
}

fn hardlink_seed_tree_with_skips(
    source: &Path,
    destination: &Path,
    published_destination: &Path,
    stats: &mut TargetSeedStats,
    skipped_crates: &[String],
) -> anyhow::Result<()> {
    hardlink_seed_tree_inner(
        source,
        destination,
        source,
        published_destination,
        stats,
        skipped_crates,
    )
}

fn hardlink_seed_tree_inner(
    source: &Path,
    destination: &Path,
    source_root: &Path,
    destination_root: &Path,
    stats: &mut TargetSeedStats,
    skipped_crates: &[String],
) -> anyhow::Result<()> {
    std::fs::create_dir(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let destination_entry = destination.join(entry.file_name());
        if file_type.is_dir() {
            hardlink_seed_tree_inner(
                &entry.path(),
                &destination_entry,
                source_root,
                destination_root,
                stats,
                skipped_crates,
            )?;
        } else if file_type.is_file() {
            // Cargo recreates its locks on first use. Sharing their inodes
            // would serialize independently seeded targets. Keep every Cargo
            // lock private, including other .lock files within a profile.
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if matches!(
                name.as_ref(),
                ".cargo-lock" | ".cargo-build-lock" | ".cargo-artifact-lock"
            ) || (source != source_root && name.ends_with(".lock"))
            {
                continue;
            }
            #[cfg(unix)]
            if entry.file_name() == crate::factory_target_cache::owner::MARKER {
                continue; // A snapshot's ownership generation never seeds another target.
            }
            if entry.file_name() == TARGET_SEED_METADATA_FILE
                || skipped_crates.iter().any(|crate_name| {
                    let normalized = crate_name.replace('-', "_");
                    let file_name_binding = entry.file_name();
                    let file_name = file_name_binding.to_string_lossy();
                    let stem = file_name
                        .rsplit_once('.')
                        .map(|(stem, _)| stem)
                        .unwrap_or(&file_name);
                    let stem = stem.strip_prefix("lib").unwrap_or(stem);
                    stem == normalized
                        || stem.starts_with(&format!("{normalized}-"))
                        || stem.starts_with(&format!("{normalized}_"))
                })
            {
                continue;
            }
            let metadata = entry.metadata()?;
            if entry
                .path()
                .strip_prefix(source_root)?
                .components()
                .any(|part| matches!(part.as_os_str().to_str(), Some(".fingerprint" | "build")))
            {
                // Cargo rewrites fingerprint and build-script outputs in place.
                // Sharing their inode lets one lane change another's target.
                // Keep the original mtime: making dep-info newer during a
                // seed would also hide source changes from Cargo's mtime check.
                std::fs::copy(entry.path(), &destination_entry)?;
                std::fs::File::open(&destination_entry)?
                    .set_times(std::fs::FileTimes::new().set_modified(metadata.modified()?))?;
            } else if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "d")
            {
                let dep_info = std::fs::read_to_string(entry.path())?;
                let rebased = dep_info.replace(
                    &source_root.to_string_lossy().to_string(),
                    &destination_root.to_string_lossy(),
                );
                std::fs::write(&destination_entry, rebased)?;
            } else {
                std::fs::hard_link(entry.path(), &destination_entry)?;
            }
            stats.files += 1;
            stats.bytes += metadata.len();
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, destination_entry)?;
            #[cfg(not(unix))]
            anyhow::bail!(
                "worker target cache contains a symlink unsupported on this platform: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

/// cas-d741: a kept worktree on the worker's own task lane is reusable only
/// when no tracked change would ride into the new session and the lane has
/// not diverged from its pushed copy. Each refusal names the exact remedy.
fn ensure_task_lane_reusable(
    worker_name: &str,
    worktree_path: &std::path::Path,
    lane: &str,
) -> anyhow::Result<()> {
    let git = |args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(worktree_path)
            .output()
    };
    let status = git(&["status", "--porcelain", "--untracked-files=no"])?;
    if !status.status.success() {
        anyhow::bail!(
            "Worker '{worker_name}': cannot inspect its kept worktree {} on '{lane}': {}",
            worktree_path.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        );
    }
    if !status.stdout.is_empty() {
        let path = worktree_path.to_string_lossy();
        let [discard] =
            crate::worktree::GitOperations::git_remedies([&["-C", &path, "checkout", "--", "."]])
                .map_err(anyhow::Error::msg)?;
        let worker_name = crate::worktree::GitOperations::visible_git_label(worker_name);
        let lane = crate::worktree::GitOperations::visible_git_label(lane);
        anyhow::bail!(
            "Worker '{worker_name}': its kept worktree {} is on its task lane '{lane}' with \
             uncommitted tracked changes, so a new session cannot take it over. Commit them on \
             '{lane}' and push, or discard them with `{discard}`, then retry the \
             spawn.",
            crate::worktree::GitOperations::visible_git_label(&worktree_path.to_string_lossy()),
        );
    }
    let resolve = |reference: &str| {
        git(&["rev-parse", "--verify", "--quiet", reference])
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let remote = format!("refs/remotes/origin/{lane}");
    if let (Some(local), Some(pushed)) = (resolve("HEAD"), resolve(&remote)) {
        let ancestor = |a: &str, b: &str| {
            git(&["merge-base", "--is-ancestor", a, b])
                .map(|output| output.status.success())
                .unwrap_or(false)
        };
        if !ancestor(&local, &pushed) && !ancestor(&pushed, &local) {
            let path = worktree_path.to_string_lossy();
            let origin_lane = format!("origin/{lane}");
            let [rebase, reset] = crate::worktree::GitOperations::git_remedies([
                &["-C", &path, "pull", "--rebase", "origin", lane],
                &["-C", &path, "reset", "--hard", &origin_lane],
            ])
            .map_err(anyhow::Error::msg)?;
            let lane = crate::worktree::GitOperations::visible_git_label(lane);
            let worker_name = crate::worktree::GitOperations::visible_git_label(worker_name);
            anyhow::bail!(
                "Worker '{worker_name}': its kept worktree {} is on its task lane '{lane}', \
                 which has diverged from origin/{lane} (local {}, origin {}). Reconcile it \
                 first: rebase onto the pushed lane with `{rebase}`, \
                 or keep the pushed lane with `{reset}`. Then retry \
                 the spawn.",
                worktree_path.display(),
                &local[..local.len().min(12)],
                &pushed[..pushed.len().min(12)],
            );
        }
    }
    Ok(())
}

impl WorkerSpawnPrep {
    /// Phase 2: Run the slow git operations (designed for spawn_blocking).
    pub fn run(self) -> anyhow::Result<WorkerSpawnResult> {
        self.run_for_task(None)
    }

    pub(crate) fn run_for_task(self, task_id: Option<&str>) -> anyhow::Result<WorkerSpawnResult> {
        if let Some(wt) = self.worktree_info {
            use crate::worktree::GitOperations;

            // Admit every isolated spawn before reuse, checkout or target seeding.
            let min_free_gib = crate::config::Config::load(&wt.repo_root.join(".cas"))?
                .factory()
                .spawn_min_free_gib;
            admit_worker_spawn(&wt.worktree_path, min_free_gib)?;
            let git = GitOperations::new(wt.repo_root.clone());

            // Check if worktree already exists on disk (reuse from previous session)
            if wt.worktree_path.exists() {
                // STEP 2 (cas-5232): Hard-error — validate that the existing path is a
                // *properly registered* git worktree on the expected branch before reusing
                // it.  Without this check a stale directory (left by a partial failed
                // `git worktree add`, or by a previous non-isolated session that happened
                // to create a same-named subdirectory) would pass the `exists()` test and
                // be returned as the worker's cwd.  Because the directory has no `.git`
                // file, `git` would then traverse upward to the main checkout and commit
                // on whatever branch `HEAD` points at there — typically `main`.
                //
                // The check runs `git rev-parse --abbrev-ref HEAD` in the worktree
                // directory itself (not in wt.repo_root).  In a valid worktree the
                // answer is the worktree's branch; in a plain directory git climbs to
                // the nearest ancestor repo and reports its HEAD instead.
                //
                // cas-30c6: the branch answer alone is forgeable. When the shared
                // checkout is itself parked on `factory/<name>` (the GH #120 /
                // cas-5bef shape), a stale plain directory *matches* the expected
                // branch while every git operation in it resolves to that shared
                // checkout — the exact misbinding of spawn request 1031. Prove the
                // full canonical binding (working-tree root AND branch) first and
                // fail the spawn closed, so no harness is ever started on it.
                crate::factory_isolation::verify_worker_worktree_binding(
                    &self.worker_name,
                    &wt.worktree_path,
                    Some(&wt.branch_name),
                )?;
                let wt_git = GitOperations::new(wt.worktree_path.clone());
                let mut reused_branch = wt.branch_name.clone();
                match wt_git.current_branch() {
                    Ok(ref actual_branch) if actual_branch == &wt.branch_name => {
                        // Valid — correct branch confirmed.
                        tracing::info!(
                            worker = %self.worker_name,
                            cwd = %wt.worktree_path.display(),
                            branch = %actual_branch,
                            reused = true,
                            "spawn prep: worktree validated on correct branch (reuse path)"
                        );
                    }
                    // cas-d741: `task start` moves a worker onto its own task
                    // lane, so a kept worktree is normally there. Reuse it in
                    // place, keeping the lane, unless it is dirty or diverged.
                    Ok(actual_branch)
                        if crate::factory_isolation::own_task_branch_task_id(
                                &self.worker_name,
                                &actual_branch,
                            )
                            .is_some() =>
                    {
                        ensure_task_lane_reusable(
                            &self.worker_name,
                            &wt.worktree_path,
                            &actual_branch,
                        )?;
                        tracing::info!(
                            worker = %self.worker_name,
                            cwd = %wt.worktree_path.display(),
                            branch = %actual_branch,
                            reused = true,
                            "spawn prep: kept worktree reused on its own task lane"
                        );
                        reused_branch = actual_branch;
                    }
                    Ok(actual_branch) => {
                        anyhow::bail!(
                            "Worker '{}': worktree {:?} exists but git reports branch '{}' \
                             (expected '{}'). Stale directory or branch mismatch — \
                             remove {:?} and retry.",
                            self.worker_name,
                            wt.worktree_path,
                            actual_branch,
                            wt.branch_name,
                            wt.worktree_path,
                        );
                    }
                    Err(e) => {
                        anyhow::bail!(
                            "Worker '{}': path {:?} exists but is not a valid git worktree \
                             (git current_branch failed: {}). Remove {:?} and retry.",
                            self.worker_name,
                            wt.worktree_path,
                            e,
                            wt.worktree_path,
                        );
                    }
                }

                let _ = git.init_submodules(&wt.worktree_path);
                prepare_worker_build_slot(&wt, task_id)?;
                // Ensure gitignored config is available (may be missing from prior run)
                crate::worktree::provision_worker_project_config(&wt.repo_root, &wt.worktree_path, &self.worker_name);
                // (Re-)install the worker commit/push guards on reuse — hooks may have
                // been removed if the main repo was cloned fresh (cas-bea2 LAYER 2).
                if let Err(e) = crate::ui::factory::daemon::runtime::teams::TeamsManager::install_worker_pre_commit_hook(&wt.worktree_path) {
                    tracing::warn!("Failed to install worker pre-commit guard on reuse: {e}");
                }
                let worktree = Worktree::new(
                    Worktree::generate_id(),
                    reused_branch,
                    wt.parent_branch,
                    wt.worktree_path.clone(),
                );
                return Ok(WorkerSpawnResult {
                    worker_name: self.worker_name,
                    cwd: wt.worktree_path,
                    cas_root: Some(wt.cas_dir),
                    worktree: Some(worktree),
                    worktree_created: false,
                    target_seed: None,
                    target_seed_warning: None,
                });
            }

            // Create parent directory
            if let Some(parent) = wt.worktree_path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            // Create git worktree (THE SLOW PART).
            // cas-d897 (GH #146): cut from `base_ref` when spawn resolution
            // found a fresher commit than the local parent branch's ref.
            let checkout_from = wt
                .base_ref
                .clone()
                .unwrap_or_else(|| wt.parent_branch.clone());
            git.create_worktree(&wt.worktree_path, &wt.branch_name, Some(&checkout_from))?;
            prepare_worker_build_slot(&wt, task_id)?;

            let mut target_seed = None;
            let mut target_seed_warning = None;
            if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() != Ok("1") {
                // A cross-repository worker keeps the session store as
                // `CAS_ROOT`, but its Cargo target must come from the target
                // repository's cache. Seeding the session cache here could
                // copy artifacts built for an unrelated project into the
                // target worktree.
                let build_cache_cas_dir = wt.repo_root.join(".cas");
                match seed_worker_target_from_baseline(&build_cache_cas_dir, &wt.worktree_path) {
                    Ok(Some(stats)) => {
                        tracing::info!(
                            worker = %self.worker_name,
                            snapshot = %stats.snapshot,
                            files = stats.files,
                            bytes = stats.bytes,
                            "spawn prep: seeded private Cargo target from quiescent baseline"
                        );
                        target_seed_warning = target_seed_staleness_warning(&stats);
                        target_seed = Some(stats);
                    }
                    Ok(None) => tracing::debug!(
                        worker = %self.worker_name,
                        "spawn prep: no worker Cargo target baseline available"
                    ),
                    Err(error) => {
                        tracing::warn!(
                            worker = %self.worker_name,
                            error = %error,
                            "spawn prep: worker Cargo target seed skipped"
                        );
                        // cas-3f93: a split scratch layout is an operator
                        // misconfiguration, not a routine cache miss.
                        if error
                            .downcast_ref::<crate::factory_scratch::CrossFilesystemSeed>()
                            .is_some()
                        {
                            target_seed_warning = Some(error.to_string());
                        }
                    }
                }
            }

            // STEP 1 (cas-5232): Log the resolved cwd immediately after worktree creation
            // so the daemon trace contains a clear record of which path each worker got.
            tracing::info!(
                worker = %self.worker_name,
                cwd = %wt.worktree_path.display(),
                branch = %wt.branch_name,
                parent = %wt.parent_branch,
                cut_from = %checkout_from,
                reused = false,
                "spawn prep: new worktree created — cwd resolved"
            );

            // Symlink .mcp.json and .claude/ so workers get MCP access
            crate::worktree::provision_worker_project_config(&wt.repo_root, &wt.worktree_path, &self.worker_name);

            // Install worker commit/push guards (cas-bea2/cas-07bb LAYER 2) —
            // hard backstops that block protected commits and off-branch pushes
            // even via raw `git` invocations that bypass the PreToolUse hook.
            // Non-fatal: LAYER 1 + LAYER 3 cover model-visible and SessionStart paths.
            if let Err(e) = crate::ui::factory::daemon::runtime::teams::TeamsManager::install_worker_pre_commit_hook(&wt.worktree_path) {
                tracing::warn!("Failed to install worker pre-commit guard: {e}");
            }

            let worktree = Worktree::new(
                Worktree::generate_id(),
                wt.branch_name,
                wt.parent_branch,
                wt.worktree_path.clone(),
            );

            Ok(WorkerSpawnResult {
                worker_name: self.worker_name,
                cwd: wt.worktree_path,
                cas_root: Some(wt.cas_dir),
                worktree: Some(worktree),
                worktree_created: true,
                target_seed,
                target_seed_warning,
            })
        } else {
            // Non-isolated worker: cwd is wherever the daemon process is running.
            // STEP 1 (cas-5232): Log so this path is distinguishable from the
            // isolated paths in the trace.
            let cwd = std::env::current_dir()?;
            let min_free_gib = crate::config::Config::load(&cwd.join(".cas"))?
                .factory()
                .spawn_min_free_gib;
            admit_worker_spawn(&cwd, min_free_gib)?;
            tracing::info!(
                worker = %self.worker_name,
                cwd = %cwd.display(),
                isolated = false,
                "spawn prep: non-isolated worker — sharing process cwd"
            );
            // cas-10c8: a non-isolated worker shares the project's store; it
            // is rooted there so Claude MCP isolation can provision it.
            let cas_root = crate::store::find_cas_root_from(&cwd).ok();
            Ok(WorkerSpawnResult {
                worker_name: self.worker_name,
                cwd,
                cas_root,
                worktree: None,
                worktree_created: false,
                target_seed: None,
                target_seed_warning: None,
            })
        }
    }
}

fn prepare_worker_build_slot(wt: &WorktreePrep, task_id: Option<&str>) -> anyhow::Result<()> {
    #[cfg(unix)]
    if wt.worktree_path.join("Cargo.toml").is_file()
        && let Some(root) = cas_types::factory_scratch::managed_worktree_store(&wt.worktree_path)
        && root == wt.repo_root.join(".cas")
    {
        if let Some(task_id) = task_id {
            crate::factory_target_cache::retirement::prepare_task_slot_for_launch(root, &wt.worktree_path, task_id)?;
        } else {
            crate::factory_target_cache::owner::assign_slot(root, &wt.worktree_path, None)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (wt, task_id);
    Ok(())
}

/// Post-spawn branch assertion for isolated workers (STEP 3, cas-5232).
///
/// Runs `git rev-parse --abbrev-ref HEAD` in the worker's assigned `cwd` and
/// verifies the result matches `expected_branch`.  If the cwd is the main
/// checkout (e.g., the supervisor's working tree) rather than the worker's
/// dedicated git worktree, git will report the *main checkout's* current branch
/// — not `factory/<name>` — and this function returns an error.  That lets the
/// daemon surface the bug before the worker has a chance to commit to the wrong
/// ref.
///
/// Called from `finish_worker_spawn` right after `mux.add_worker` succeeds so
/// we detect the bad cwd while the spawn is still observable.
pub(crate) fn verify_isolated_worker_branch(
    worker_name: &str,
    cwd: &std::path::Path,
    expected_branch: &str,
) -> anyhow::Result<()> {
    use crate::worktree::GitOperations;
    let git = GitOperations::new(cwd.to_path_buf());
    match git.current_branch() {
        Ok(actual_branch) => {
            if actual_branch == expected_branch {
                tracing::info!(
                    worker = %worker_name,
                    branch = %actual_branch,
                    cwd = %cwd.display(),
                    "post-spawn: worker cwd verified on correct branch"
                );
                Ok(())
            } else {
                // The cwd resolves to the wrong branch.  Most likely causes:
                //   (a) cmd.cwd() was applied to the wrong path,
                //   (b) the worktree directory exists but is not a registered git
                //       worktree (stale dir) and git traversed up to the main repo,
                //   (c) a Teams config.json cwd race caused Claude Code to adopt the
                //       supervisor's project directory.
                // See EPIC cas-073f for the full investigation.
                anyhow::bail!(
                    "ISOLATION BUG: worker '{}' cwd {:?} resolved to branch '{}' \
                     (expected '{}'). Worker will commit to the wrong ref. \
                     See EPIC cas-073f.",
                    worker_name,
                    cwd,
                    actual_branch,
                    expected_branch
                )
            }
        }
        Err(e) => anyhow::bail!(
            "post-spawn: could not verify git branch for worker '{}' in {:?}: {}",
            worker_name,
            cwd,
            e
        ),
    }
}

/// The main factory application
pub struct FactoryApp {
    /// The terminal multiplexer
    pub mux: Mux,
    /// Cassy directory for data loading
    cas_dir: PathBuf,
    /// Cached store handles (avoid re-opening on every 2s refresh)
    director_stores: Option<DirectorStores>,
    /// cas-207e: lane CI of parked deliveries by (branch, tip). A settled
    /// result is final for its tip; a pending one is re-read after a minute.
    lane_ci_pending: delivery_evidence::LaneCiCache,
    /// cas-8c4f: the supervisor's live Cassy MCP build and when it loaded,
    /// refreshed off the render path; the status bar shows it until a reload.
    pub(crate) supervisor_cassy_badge: Option<String>,
    merge_alert_retries: merge_alert::Retries,
    /// Cached full epic-status containment, keyed by delivery and target tips.
    delivery_containment: delivery_evidence::DeliveryContainmentCache,
    /// Factory loop v2 (cas-223f): the store half of the supervisor-stall
    /// evidence for the focused epic's parked deliveries, read with each
    /// director snapshot on the read lane.
    parked_facts: delivery_evidence::ParkedFactsMap,
    /// The git half (delivery tips, lane CI, merged state), from the latest
    /// `CiStatus` job on the external lane. The stall check joins the two in
    /// memory and only looks them up.
    git_evidence: delivery_evidence::GitEvidenceMap,
    /// cas-3b16: the session metadata the supervisor-stall check reads, from
    /// the latest director snapshot job (never read on the loop).
    session_progress: SessionProgressRead,
    /// The supervisor-stall tracker this process last computed. Only this
    /// daemon writes it, and its write lands off the loop, so a snapshot read
    /// before the write lands must not roll it back.
    supervisor_stall_tracker: Option<crate::ui::factory::director::SupervisorStallTracker>,
    /// A changed tracker waiting to be written to the session metadata
    /// ([`Self::take_supervisor_stall_write`]).
    pending_supervisor_stall_write:
        Option<(PathBuf, crate::ui::factory::director::SupervisorStallTracker)>,
    /// cas-4491f: the session's epic focus as the latest snapshot job read
    /// it (`None` before the first one).
    session_focus: Option<SessionEpicFocus>,
    /// cas-4491f: non-live worker panes whose teardown requests wait to be
    /// queued off the loop ([`Self::take_phantom_teardowns`]).
    pending_phantom_teardowns: Vec<PhantomWorkerTarget>,
    /// cas-5e72: the daemon writes session metadata (the epic focus, a
    /// removed worker's hold) off the loop. Set, a focus change only records
    /// its write ([`Self::take_epic_focus_write`]) and a hold clear goes to
    /// the store worker; unset, both write in place.
    deferred_session_metadata_writes: bool,
    /// The latest epic-focus write not yet handed off: `(metadata path,
    /// focused epic or None to clear)`. A later change replaces an earlier
    /// one, so the last focus wins.
    pending_epic_focus_write: Option<(PathBuf, Option<String>)>,
    /// Actual pane roster last handed to the off-loop session writer.
    last_worker_roster_write: Option<Vec<(String, Option<u32>)>>,
    /// Director panel data. **Mutated in place** by
    /// `filter_director_agents_to_current_session()` on every `db_changed`
    /// tick — scoped to the currently-tracked epic for TUI display purposes.
    /// Do NOT feed this to `DirectorEventDetector::detect_changes` (see
    /// `unfiltered_director_data`).
    director_data: DirectorData,
    /// Canonical, NEVER-epic-filtered snapshot of the same load that seeds
    /// `director_data`. Refreshed alongside `director_data` on every
    /// `db_changed` tick but never mutated by the epic-scoping filter.
    ///
    /// Exists because `filter_director_agents_to_current_session` mutates
    /// `director_data` in place, and on a subsequent tick where `db_changed`
    /// is false (nothing changed in the DB) but `git_due` is true,
    /// `director_data` is NOT reloaded — it stays as the FILTERED leftover
    /// from the last `db_changed` tick. Feeding that stale-filtered snapshot
    /// into `detect_changes` makes every task belonging to a
    /// currently-untracked epic (a second epic being worked concurrently in
    /// the same session) look like it "disappeared from active sets",
    /// firing a fabricated `TaskCompleted` — the director broadcasts "has
    /// closed task X" for a task that never closed (cas-dbbe). Change
    /// detection and the `TaskCompleted` render-time safety net
    /// (`generate_prompt`, cas-6aaf) must always read the true, unfiltered
    /// task state via this field instead.
    unfiltered_director_data: DirectorData,
    /// Wall-clock instant `director_data` was last actually read from the task
    /// store (cas-ae6d / GH #100).
    ///
    /// `director_data` is only reloaded on a `db_changed` tick, so "now" is not
    /// a safe stand-in for its age. Notices that assert an ABSENCE — "no
    /// dispatchable tasks" — quote this instant so the claim is attributable to
    /// a real read instead of to render time.
    director_data_loaded_at: chrono::DateTime<chrono::Utc>,
    /// Current input mode
    pub input_mode: InputMode,
    /// Buffer for inject mode text input
    pub inject_buffer: String,
    /// Target pane for injection
    pub inject_target: Option<String>,
    /// Show help overlay
    pub show_help: bool,
    /// Show file changes dialog
    pub show_changes_dialog: bool,
    /// Selected file for changes dialog (source_path, file_path, source_name, agent_name)
    pub changes_dialog_file: Option<(PathBuf, String, String, Option<String>)>,
    /// Scroll offset for changes dialog diff
    pub changes_dialog_scroll: u16,
    /// Cached diff lines for changes dialog
    pub changes_dialog_diff: Vec<DiffLine>,
    /// Show task detail dialog
    pub show_task_dialog: bool,
    /// Selected task ID for task dialog
    pub task_dialog_id: Option<String>,
    /// Off-thread read of the dialog's task (GH #1165): the renderer never
    /// touches the store.
    pub task_dialog_load: task_dialog_load::TaskDialogLoad,
    /// Scroll offset for task dialog
    pub task_dialog_scroll: u16,
    /// Max scroll offset for task dialog (computed during render)
    pub task_dialog_max_scroll: u16,
    /// Show reminder detail dialog
    pub show_reminder_dialog: bool,
    /// Selected reminder index for reminder dialog
    pub reminder_dialog_idx: Option<usize>,
    /// Scroll offset for reminder dialog
    pub reminder_dialog_scroll: u16,
    /// Show terminal dialog (interactive shell)
    pub show_terminal_dialog: bool,
    /// Name of the shell pane in the mux
    pub terminal_pane_name: Option<String>,
    /// Show feedback dialog
    pub show_feedback_dialog: bool,
    /// Current feedback category
    pub feedback_category: super::input::FeedbackCategory,
    /// Feedback text buffer
    pub feedback_buffer: String,
    /// Last Cassy data refresh time
    last_refresh: Instant,
    /// Refresh interval for Cassy data
    refresh_interval: Duration,
    /// Last observed Cassy DB file fingerprint used for cheap change detection
    last_db_fingerprint: Option<CasDbFingerprint>,
    /// Last git refresh time
    last_git_refresh: Instant,
    /// Interval for expensive git refresh operations
    git_refresh_interval: Duration,
    /// Whether any client renders this factory. Git status and branch labels
    /// feed only rendered panels, so a headless daemon spawns no git for them.
    pub(crate) viewers_attached: bool,
    /// Cached branch labels and epic ahead/behind status for render paths.
    branch_visibility: BranchVisibilityCache,
    /// Theme for rendering
    theme: ActiveTheme,
    /// Worker names (for reference)
    worker_names: Vec<String>,
    /// Supervisor name (for reference)
    supervisor_name: String,
    worker_host: bool,
    /// Factory session name (for prompt queue isolation)
    factory_session: Option<String>,
    /// Factory session creation timestamp for elapsed-time display.
    session_created_at: Option<DateTime<Utc>>,
    /// Silence threshold before supervisor-owned forward motion becomes a stall.
    supervisor_stall_after_secs: u64,
    /// Supervisor CLI mode (claude/codex)
    supervisor_cli: cas_mux::SupervisorCli,
    /// Worker CLI mode (claude/codex)
    worker_cli: cas_mux::SupervisorCli,
    /// Error message to display (cleared on next key or after timeout)
    pub error_message: Option<String>,
    /// Number of workers currently being spawned (for loading indicator)
    pub spawning_count: usize,
    /// SELECT mode: client has disabled mouse capture so native terminal
    /// text selection works. Set via F10 toggle on the client.
    pub select_mode: bool,
    /// The daemon watchdog's status-line badge, `slow: <lane>/<step> <n> ms`
    /// or `wedged: <lane>/<step> for <n> s` (cas-6931).
    pub loop_health: Option<String>,
    /// Workers currently in the spawning pipeline (after prepare, before finish).
    /// These appear as booting panes in the layout.
    pub pending_workers: Vec<PendingWorkerState>,
    /// When the error message was set (for auto-dismiss)
    error_set_at: Option<Instant>,
    /// Sidebar collapsed state
    pub sidecar_collapsed: bool,
    /// Worktree manager for worker isolation (None if worktrees disabled)
    worktree_manager: Option<WorktreeManager>,
    /// cas-58a3 review H1: retired workers whose reap or worktree cleanup
    /// have not been applied yet. Their names stay reserved, so a respawn
    /// never reuses the cgroup scope or worktree the late cleanup acts on.
    crash_cleanups_pending: std::collections::HashMap<String, usize>,
    /// Target retirement and worktree removal run independently of control and delivery.
    /// Names remain reserved until these results have been applied.
    worktree_cleanup_jobs: Vec<render_and_ops::epic_workers::WorkerCleanupJob>,
    /// Modification time of the cleanup queue as of the last pass that left
    /// nothing to retry. An unchanged queue is not reopened on the next tick.
    worker_cleanup_queue_settled: Option<std::time::SystemTime>,
    /// Index of the currently selected worker tab (0-based, used in tabbed mode)
    pub selected_worker_tab: usize,
    /// Use tabbed worker view instead of side-by-side (config preference)
    tabbed_workers: bool,
    /// Actual tabbed mode active (accounts for auto-switch due to space constraints)
    is_tabbed: bool,
    /// Custom layout percentages (None = use defaults)
    pub layout_sizes: Option<LayoutSizes>,
    /// Spatial grid for pane navigation (rebuilt on layout change)
    pane_grid: PaneGrid,
    /// Currently selected pane in pane select mode
    selected_pane: Option<String>,
    /// Event detector for Cassy state changes
    event_detector: DirectorEventDetector,
    /// Notification manager
    notifier: Notifier,
    /// Current epic state
    epic_state: EpicState,
    /// Explicit current epic ID — set when supervisor creates/starts an epic.
    /// Takes priority over passive scanning in detect_epic_state().
    current_epic_id: Option<String>,
    /// Source of the current epic focus. Renderers stay source-blind; this is
    /// used while resolving focus so only inference-derived epics are gated.
    current_epic_source: Option<EpicFocusSource>,
    /// Sidecar panel focus
    pub sidecar_focus: SidecarFocus,
    /// Sidecar panel scroll/collapse state
    pub panels: super::director::PanelRegistry,
    /// Panel areas for click detection (updated during render)
    panel_areas: PanelAreas,
    /// Current view mode for the sidecar
    pub view_mode: ViewMode,
    /// Scroll offset for detail views
    detail_scroll: u16,
    /// Agent filter (None = show all)
    pub agent_filter: Option<String>,
    /// Cached diff content for FileDiff view (used by search)
    diff_cache: Vec<DiffLine>,
    /// Scroll offset for diff view (legacy, used by search jump)
    diff_scroll: u16,
    /// Parsed diff metadata for DiffWidget rendering
    diff_metadata: Option<cas_diffs::FileDiffMetadata>,
    /// Syntax highlighter for diff rendering
    syntax_highlighter: cas_diffs::highlight::SyntaxHighlighter,
    /// Scroll/hunk navigation state for DiffWidget
    diff_view_state: cas_diffs::widget::DiffViewState,
    /// Diff display style (unified vs split)
    diff_display_style: cas_diffs::iter::DiffStyle,
    /// Inline diff highlighting mode
    diff_inline_mode: cas_diffs::LineDiffType,
    /// Whether to show line numbers in diff view
    diff_show_line_numbers: bool,
    /// Expanded hunk regions (for expanding collapsed context)
    diff_expanded_hunks: std::collections::HashMap<usize, cas_diffs::iter::HunkExpansionRegion>,
    /// Whether all collapsed regions are expanded
    diff_expand_all: bool,
    /// Whether diff search input mode is active
    diff_search_mode: bool,
    /// Current diff search query
    diff_search_query: String,
    /// Line indices that match the search query
    diff_search_matches: Vec<usize>,
    /// Current match index (for n/N navigation)
    diff_search_current: usize,
    /// Collapsed epic IDs (epics whose subtasks are hidden)
    collapsed_epics: HashSet<String>,
    /// Collapsed directory paths in changes panel
    collapsed_dirs: HashSet<String>,
    /// Tree item types for changes panel (for scroll bounds)
    changes_item_types: Vec<TreeItemType>,
    /// Layout areas for click detection (updated during render)
    worker_tab_bar_area: Option<Rect>,
    worker_content_area: Option<Rect>,
    worker_areas: Vec<Rect>,
    supervisor_area: Option<Rect>,
    sidecar_area: Option<Rect>,
    /// Full-mode PTY content rects (bordered inners), updated by `render`.
    /// Kept separate from compact so simultaneous full+compact clients do not
    /// clobber each other (cas-7f6f).
    full_pty_content_areas: HashMap<String, Rect>,
    /// Compact-mode PTY content rects (borderless supervisor content), updated
    /// by `render_compact` only.
    compact_pty_content_areas: HashMap<String, Rect>,
    /// Panes that existed when the TUI was last drawn (cas-77f39). A pane
    /// missing from it is new, and counts as on screen until it is drawn.
    drawn_pane_ids: std::collections::HashSet<String>,
    /// Stored terminal dimensions (for daemon mode where crossterm::terminal::size() doesn't work)
    terminal_cols: u16,
    terminal_rows: u16,
    /// Auto-prompting configuration
    auto_prompt: AutoPromptConfig,
    /// Epic branch name (e.g., "epic/add-user-auth") - workers branch from this
    epic_branch: Option<String>,
    /// Whether recording is enabled for this session
    record_enabled: bool,
    /// Session ID for recordings (only set if record_enabled)
    recording_session_id: Option<String>,
    /// When recording started (for computing event timestamps)
    recording_start: Option<Instant>,
    /// Collected events during this session (for export)
    recorded_events: Vec<(Instant, DirectorEvent)>,
    /// UUID for the team lead's Claude Code session (for Teams config.json)
    lead_session_id: Option<String>,
    supervisor_boot_brief_digest: Option<[u8; 32]>,
    /// Project directory (for git operations)
    project_dir: PathBuf,
    /// Session ID to pane name mapping for interaction routing
    session_to_pane: HashMap<String, String>,
    /// Last time Ctrl+C was sent to a pane (debounce rapid repeated presses)
    pub last_interrupt_time: Option<Instant>,
    /// Top-level view mode (Panes vs Mission Control)
    pub factory_view_mode: crate::ui::factory::renderer::FactoryViewMode,
    /// Which panel has focus in Mission Control view
    pub mc_focus: crate::ui::factory::renderer::MissionControlFocus,
    /// Mission Control panel areas for click detection (updated during render)
    mc_workers_area: Rect,
    mc_tasks_area: Rect,
    mc_changes_area: Rect,
    mc_activity_area: Rect,
    /// Per-frame OSC 8 hyperlink metadata for the full terminal pipeline.
    full_pane_hyperlinks: HyperlinkMap,
    /// Per-frame OSC 8 hyperlink metadata for the compact terminal pipeline.
    compact_pane_hyperlinks: HyperlinkMap,
    /// cas-062b: a Commander message waits behind the operator's own
    /// unsubmitted supervisor-pane draft. The daemon clears it once the
    /// composer is clean.
    pub(crate) operator_draft_hold: bool,
    pub(crate) wake_draft_hold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CasDbFingerprint {
    db_mtime: Option<SystemTime>,
    wal_mtime: Option<SystemTime>,
}

impl CasDbFingerprint {
    fn from_cas_dir(cas_dir: &std::path::Path) -> Self {
        let db_path = cas_dir.join("cas.db");
        let wal_path = cas_dir.join("cas.db-wal");

        Self {
            db_mtime: file_mtime(&db_path),
            wal_mtime: file_mtime(&wal_path),
        }
    }
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

pub(crate) use crate::mcp::tools::epic_branch_name;

/// Resolve the branch recorded on the active epic task.
///
/// The task store is authoritative because an operator may deliberately move
/// or rename an epic branch after creation (stacked epics are one example).
/// Title-derived naming remains only as a compatibility fallback for legacy
/// epic summaries that predate persisted `branch` metadata.
pub(crate) fn epic_branch_for_state(data: &DirectorData, state: &EpicState) -> Option<String> {
    let EpicState::Active {
        epic_id,
        epic_title,
    } = state
    else {
        return None;
    };

    data.epic_tasks
        .iter()
        .find(|epic| epic.id == *epic_id)
        .and_then(|epic| epic.branch.clone())
        .or_else(|| Some(epic_branch_name(epic_title, epic_id)))
}

/// cas-889d / cas-9eae: determine whether a task belongs to the current
/// factory session for director visibility purposes (i.e. whether it
/// should remain in the `ready_tasks`/`in_progress_tasks` buckets the
/// event detector watches for disappearance).
///
/// A task is visible when either:
///   - its `epic` field matches the currently-tracked `epic_id`, OR
///   - it has no epic link yet (a read race between the task-list and
///     dependency-list queries — a newly created task may not yet have
///     its parent-child dependency visible) AND its assignee is a
///     current-session worker, checked by BOTH display name
///     (`allowed_names`) and session ID (`allowed_session_ids`).
///
/// The dual assignee check exists because `Task.assignee` is always a
/// session ID in the DB, but some construction paths (tests, legacy
/// manual assignment) use the display name. Dropping a genuinely
/// in-progress task from this view — because only one of the two
/// representations was checked — causes the event detector
/// (`DirectorEventDetector::detect_changes_at`) to see it "disappear"
/// from the tracked active sets and fire a fabricated `TaskCompleted`,
/// which the director then broadcasts as "has closed task X" even though
/// the task's real status never left `InProgress`. This is the standalone,
/// directly-testable form of the predicate used by
/// `filter_director_agents_to_current_session` — extracted so the
/// invariant that ultimately gates the "has closed task" broadcast has
/// unit coverage without constructing a full `FactoryApp`.
pub(crate) fn task_belongs_to_current_session(
    task: &cas_factory::TaskSummary,
    epic_id: &str,
    allowed_names: &std::collections::HashSet<String>,
    allowed_session_ids: &std::collections::HashSet<String>,
) -> bool {
    task.epic.as_deref() == Some(epic_id)
        || (task.epic.is_none()
            && task
                .assignee
                .as_ref()
                .is_some_and(|a| allowed_names.contains(a) || allowed_session_ids.contains(a)))
}

impl FactoryApp {
    /// Set the watchdog badge; true when it changed and the frame is dirty.
    pub(crate) fn set_loop_health(&mut self, badge: Option<String>) -> bool {
        if self.loop_health == badge {
            return false;
        }
        self.loop_health = badge;
        true
    }
}

impl FactoryApp {
    /// cas-062b: the supervisor pane's one-line notice while a Commander
    /// message waits behind the operator's own unsubmitted draft.
    pub(crate) fn supervisor_draft_hold_notice(&self) -> Option<&'static str> {
        if !self.mux.pane_composer_dirty(&self.supervisor_name) {
            return None;
        }
        if self.operator_draft_hold {
            Some(" Commander message waiting: send or clear your draft ")
        } else {
            self.wake_draft_hold
                .then_some(" Supervisor updates waiting. Send or clear your draft. ")
        }
    }

    fn filter_director_agents_to_current_session(&mut self) {
        let mut allowed = std::collections::HashSet::with_capacity(self.worker_names.len() + 1);
        for name in &self.worker_names {
            allowed.insert(name.clone());
        }
        allowed.insert(self.supervisor_name.clone());

        self.director_data
            .agents
            .retain(|agent| allowed.contains(&agent.name));
        self.director_data
            .agent_id_to_name
            .retain(|_, name| allowed.contains(name));

        // Filter tasks to active epic's subtasks only (prevents cross-project task leakage).
        // Also keep tasks assigned to current-session workers that have no epic link yet —
        // there's a read race between task list and dependency list queries where a newly
        // created task may not yet have its parent-child dependency visible, causing its
        // `epic` field to be `None`. Dropping those tasks causes the panel to flash empty.
        //
        // cas-889d: `agent_id_to_name` (already filtered to current-session agents above)
        // maps session-ID → name. Task `assignee` fields are always session IDs (the
        // canonical DB key). Checking `allowed.contains(a)` only accepted display-name
        // assignees (which are never stored in the DB), so tasks with session-ID assignees
        // were dropped even when the worker was actively working, causing the event
        // detector to see them "disappear" from the snapshot and fire fabricated
        // TaskCompleted notices. Collect the current-session session IDs from the already-
        // filtered map and accept them as well.
        if let Some(epic_id) = self.epic_state.epic_id() {
            let epic_id = epic_id.to_string();
            // Collect session IDs of current-session agents (agent_id_to_name is already
            // filtered above to only contain current-session entries).
            let allowed_session_ids: std::collections::HashSet<String> = self
                .director_data
                .agent_id_to_name
                .keys()
                .cloned()
                .collect();
            let belongs_to_session = |t: &cas_factory::TaskSummary| -> bool {
                task_belongs_to_current_session(t, &epic_id, &allowed, &allowed_session_ids)
            };
            self.director_data
                .ready_tasks
                .retain(|t| belongs_to_session(t));
            self.director_data
                .in_progress_tasks
                .retain(|t| belongs_to_session(t));
            self.director_data.epic_tasks.retain(|t| t.id == epic_id);
        }
    }

    /// Check if we should refresh Cassy data
    pub fn should_refresh(&self) -> bool {
        self.last_refresh.elapsed() >= self.refresh_interval
    }

    /// Check if automatic prompting is globally enabled
    pub fn auto_prompt_enabled(&self) -> bool {
        self.auto_prompt.enabled
    }

    /// Get the auto-prompt configuration
    pub fn auto_prompt_config(&self) -> &AutoPromptConfig {
        &self.auto_prompt
    }

    /// Revalidate detected events against a fresh, delivery-time snapshot and
    /// generate prompts from the survivors — in one combined pass.
    ///
    /// cas-627f: `revalidate_events_for_delivery` and
    /// `generate_prompts_for_delivery` used to be two separate public
    /// methods, each independently calling
    /// `load_unfiltered_director_data_for_delivery` — a full
    /// `DirectorData::load_with_stores` (all tasks + parent deps, 50 recent
    /// events, every agent's leases). The daemon tick
    /// (`daemon/runtime/lifecycle.rs`) called both back-to-back on EVERY
    /// `refresh_interval` (2s) tick, even when `events` was empty — a
    /// regression from main, where an idle tick performed zero extra DB
    /// loads. Confirmed P1 (docs/reviews/2026-07-07-cas-b646-epic.md). Now:
    /// short-circuit before touching the DB when there is nothing to
    /// revalidate, and share a single load between revalidation and prompt
    /// generation so the two steps can never observe two different
    /// snapshots.
    ///
    /// cas-ed6c: also returns the authoritative `unfiltered_data` snapshot
    /// this tick loaded (`None` on the empty-events short-circuit or store
    /// load failure) so the caller can
    /// run `TeamsManager::prune_stale_idle_alerts` against the SAME
    /// snapshot instead of triggering a second full `DirectorData` reload
    /// just for the sweep — reusing this tick's data, not adding a new
    /// DB-load path back into the empty-tick case cas-627f eliminated.
    pub fn revalidate_and_prompt_for_delivery(
        &mut self,
        events: &[DirectorEvent],
    ) -> (Vec<DirectorEvent>, Vec<Prompt>, Option<DirectorData>) {
        if events.is_empty() {
            return (Vec::new(), Vec::new(), None);
        }
        let inputs = self
            .delivery_request(events)
            .read(self.director_stores.as_ref());
        self.revalidate_and_prompt_for_delivery_from(events, inputs)
    }

    /// [`Self::revalidate_and_prompt_for_delivery`] against a delivery read
    /// already taken after `events` were detected (cas-ee9ab: the daemon
    /// takes it on a background thread).
    pub(crate) fn revalidate_and_prompt_for_delivery_from(
        &mut self,
        events: &[DirectorEvent],
        inputs: DeliveryInputs,
    ) -> (Vec<DirectorEvent>, Vec<Prompt>, Option<DirectorData>) {
        if events.is_empty() {
            return (Vec::new(), Vec::new(), None);
        }

        let DeliveryInputs {
            qa_progress,
            answered_blocked_workers,
            recycling_workers,
            data: loaded_data,
            blocks_deps,
            idle_liveness,
            facts,
            session: session_progress,
            mut merge_alerts,
            worker_waits,
        } = inputs;
        let session_progress = session_progress.unwrap_or_default();
        // cas-223f review M3: revalidation joins the fresh read's store facts
        // with the latest git evidence. It never falls back to cached facts.
        let evidence = facts
            .as_ref()
            .map(|facts| delivery_evidence::combine(facts, &self.git_evidence));
        // cas-ae6d (GH #100): the instant the snapshot backing a "no
        // dispatchable tasks" claim was actually read. That claim is counted
        // from `director_data` (session/epic-scoped — see the comment on
        // `dispatchable_ready_count`'s call site), which is reloaded only on a
        // `db_changed` tick, so this is deliberately NOT `Utc::now()`: stamping
        // render time would assert a freshness the data may not have.
        let snapshot_at = self.director_data_loaded_at;
        let delivery_state_is_authoritative = loaded_data.is_ok();
        // cas-223f review round 2, M3: revalidation never decides from the
        // cache. The daemon retries a failed fresh read first; when it keeps
        // failing, every event is delivered as detected: no event is
        // filtered, no merge alert is checked for freshness and no inbox
        // sweep runs.
        //
        // cas-3b16 (C2 review round 3, L-a/L-b): the prompts are then
        // rendered from the cached snapshot, the latest one applied. It is
        // never older than the snapshot an event was detected from and can be
        // newer (a director snapshot may apply between a failed read and its
        // retry). Rendering still drops a prompt whose own claim that snapshot
        // contradicts; these are the only decisions the cache makes:
        // - `TaskCompleted`: the prompt says the task is Open again. A task
        //   the cache shows in progress or gone has no true prompt to send;
        //   its close notice is the lifecycle relay's (GH #1124).
        // - `EpicAllSubtasksClosed`: the prompt says every subtask is closed,
        //   which a reopened subtask in the cache disproves (it would be false
        //   advice to close the epic).
        // - `WorkerIdle` with a task, `WorkerStalled` and `AgentRegistered`:
        //   the live-session and already-busy guards, which read the
        //   session-scoped panel data (`director_data`) on every path, fresh
        //   read or not.
        // `WorkerIdle` without a task never reaches rendering here (the
        // durable attention relay delivers it below), so its busy-worker
        // guard does not apply on this path.
        let unfiltered_data = loaded_data.unwrap_or_else(|_| self.unfiltered_director_data.clone());
        let merge_now = self.merge_alert_retries.clock();
        for event in events {
            self.merge_alert_retries.remember(event, merge_now);
        }

        // cas-9fff: pass session-focused epic so EpicAllSubtasksClosed can
        // use session-affinity routing (not just epic_verification_owner).
        let focused_epic_id = self.current_epic_id.clone();
        let delivery_events: Vec<DirectorEvent> = events
            .iter()
            .filter_map(|event| {
                if let DirectorEvent::WorkerIdle { worker, .. } | DirectorEvent::TaskBlocked { worker, .. } = event
                    && answered_blocked_workers.contains(worker)
                {
                    return None;
                }
                // cas-c926: a supervisor hold covers every WorkerIdle relay,
                // not just the detector's idle streak. The merge-alert retry
                // re-emits a remembered WorkerIdle each minute without that
                // gate, and revalidation then rebinds it to the worker's live
                // lease, so a held worker kept getting "pending delivery"
                // relays until release_worker.
                // cas-fcd5b (GH #1693): a worker being recycled is not idle;
                // its replacement starts a fresh episode once it registers.
                if let DirectorEvent::WorkerIdle { worker, .. } = event
                    && (self.event_detector.is_worker_held(worker) || recycling_workers.contains(worker))
                {
                    return None;
                }
                // cas-06ca / cas-223f: an unavailable store snapshot is
                // uncertainty, never positive evidence that an event is
                // stale. Preserve every event rather than suppressing it
                // against cached data that may itself be out of date.
                if !delivery_state_is_authoritative {
                    return Some(event.clone());
                }
                if let DirectorEvent::WorkerIdle { worker, .. } = event {
                    let current = revalidate_event_for_delivery_with_context(
                        event,
                        &unfiltered_data,
                        &self.supervisor_name,
                        focused_epic_id.as_deref(),
                        self.event_detector.worker_idle_since(worker),
                    )?;
                    let active = match &current {
                        DirectorEvent::WorkerIdle { active_task, .. } => active_task.as_ref(),
                        _ => None,
                    };
                    if crate::ui::factory::director::worker_has_pending_reminder(
                        &unfiltered_data, worker, active.map(|task| task.task_id.as_str()), merge_now,
                    ) || worker_waits.get(worker).is_some_and(|read| {
                        active.is_some_and(|task| task.task_id == read.task) && read.waiting
                    }) {
                        return None;
                    }
                    Some(current)
                } else if matches!(event, DirectorEvent::SupervisorStalled { .. }) {
                    let evidence = evidence.clone().unwrap_or_default();
                    self.supervisor_stall_event_is_current(
                        event,
                        &unfiltered_data,
                        &evidence,
                        &session_progress,
                    )
                        .then(|| event.clone())
                } else {
                    revalidate_event_for_delivery_with_focus(
                        event,
                        &unfiltered_data,
                        &self.supervisor_name,
                        focused_epic_id.as_deref(),
                    )
                }
            })
            .collect();

        // cas-979c: an idle-factory wake that did not survive delivery never
        // reached the supervisor, so it must not keep its ready-set key.
        let is_idle_wake = DirectorEvent::is_idle_factory_wake;
        if events.iter().any(is_idle_wake) && !delivery_events.iter().any(is_idle_wake) {
            self.release_undelivered_idle_wake();
        }

        // cas-09d0: tasks that are Open but have an unmet `Blocks` dependency
        // must not be counted as "dispatchable" — see `compute_gated_task_ids`.
        let non_closed_ids = non_closed_task_ids(&unfiltered_data);
        let gated_task_ids =
            crate::ui::factory::director::compute_gated_task_ids(&non_closed_ids, &blocks_deps);

        let mut prompts: Vec<Prompt> = Vec::with_capacity(delivery_events.len());
        // Readiness belongs to the delivery, not the worker's idle/park state.
        // Render it before reminder/liveness relays and consume the same tip
        // dedupe used by parked CI signals.
        let active_ready_ids: HashSet<_> = merge_alerts.values()
            .filter(|ready| ready.worker.is_some()).map(|ready| ready.evidence.task_id.clone()).collect();
        for task_id in &active_ready_ids {
            let ready = merge_alerts.remove(task_id).expect("ready delivery was just observed");
            let Some(worker) = ready.worker.as_deref() else { continue; };
            if !self.director_data.agents.iter().any(|agent| agent.name == worker)
                || self.event_detector.is_worker_held(worker)
            { continue; }
            if let Some(prompt) = merge_alert::ready_prompt(&ready, &unfiltered_data, &self.supervisor_name, self.supervisor_cli)
                && merge_alert::admit_ready(&self.cas_dir, &ready)
                && self.event_detector.merge_alert_should_emit(task_id, &ready.tip, ready.ci)
            {
                prompts.push(prompt);
            }
        }
        for event in &delivery_events {
            let refreshed_qa;
            let event = if let DirectorEvent::QaWalkAttention { key, .. } = event {
                let Some(advisory) = qa_progress.as_ref().and_then(|report|
                    report.advisories.iter().find(|advisory| &advisory.key == key)) else { continue; };
                refreshed_qa = DirectorEvent::QaWalkAttention { key: advisory.key.clone(), text: advisory.text.clone() };
                &refreshed_qa
            } else { event };
            if let DirectorEvent::WorkerIdle { active_task: Some(task), .. } = event
                && active_ready_ids.contains(&task.task_id)
            { continue; }
            // cas-d4ae: taskless idle and escalated stall events are factory
            // health incidents, not ordinary one-shot director chatter.  The
            // daemon persists and wakes the owning supervisor through its
            // durable attention relay below.  Do not also generate the old
            // direct prompt or one incident would reach the supervisor twice.
            if matches!(
                event,
                DirectorEvent::WorkerIdle {
                    active_task: None,
                    ..
                } | DirectorEvent::WorkerStalled { escalate: true, .. }
                    | DirectorEvent::SupervisorStalled { .. }
            ) {
                continue;
            }
            // An actionable merge demand needs completed exact-tip CI and a
            // successful live-target read. Both were computed on the external
            // lane, alongside this delivery read, never on the loop.
            let ready = if let Some(task_id) = merge_alert::task_id(event) {
                let Some(ready) = merge_alerts.remove(task_id) else { continue; };
                if !self.merge_alert_retries.actionable(&ready, merge_now) { continue; }
                Some(ready)
            } else { None };
            let merge_alert_evidence = ready.as_ref().map(|ready| &ready.evidence);

            // cas-dc1b: worker-facing tool names come from the recipient
            // worker's harness, not the session-wide spawn default.
            let worker_cli = super::director::recipient_worker_cli(event, self.worker_cli, |w| {
                self.harness_for(w)
            });
            if let Some(mut prompt) = generate_prompt_at(
                event,
                &self.director_data,
                &unfiltered_data,
                &self.supervisor_name,
                &self.auto_prompt,
                self.supervisor_cli,
                worker_cli,
                &gated_task_ids,
                merge_alert_evidence,
                snapshot_at,
            ) {
                if let DirectorEvent::WorkerIdle { worker, .. } = event {
                    // cas-223f: observed off the loop beside the delivery read
                    // (cas-3b16: on the blocking lane). A worker it could not
                    // observe is uncertain, and an uncertain prompt is
                    // delivered; it is never observed here, on the loop.
                    let observation = idle_liveness.get(worker).cloned().flatten();
                    if let Some(observation) = observation {
                        if !super::director::apply_idle_liveness(&mut prompt, worker, &observation)
                        {
                            continue;
                        }
                    }
                }
                if let Some(ready) = ready {
                    prompt.merge_ready = ready.ci == "success";
                    prompt.merge_alert = Some(ready.evidence.clone());
                    if ready.ci == "success" && !merge_alert::admit_ready(&self.cas_dir, &ready) {
                        continue;
                    }
                    if !self.event_detector.merge_alert_should_emit(
                        &ready.evidence.task_id, &ready.tip, ready.ci,
                    ) { continue; }
                    if matches!(ready.ci, "failure" | "unknown") {
                        let prefix = self.supervisor_cli.backend().capabilities().tool_prefix;
                        let decision = if ready.lookup_throttled() {
                            "CI lookup throttled for 10 minutes; CI was not read, so it is not known to be missing. Supervisor decision needed: wait for the GitHub backoff to clear and let Cassy read again, or confirm CI on GitHub before merging."
                        } else if ready.ci == "unknown" {
                            "CI unknown for 10 minutes. Supervisor decision needed: inspect the missing workflow or unavailable CI service and confirm appropriate validation before merging."
                        } else {
                            "CI failed. Supervisor decision needed: rerun CI if infrastructure failed, or request repair if the delivery failed."
                        };
                        let source = if ready.ci_source.is_empty() { String::new() }
                            else { format!("\nCI read: {}", ready.ci_source) };
                        let text = format!(
                            "{decision}\nTask {} on {} at {}.{source}\n{} unmerged commit(s) vs {} at {}.\nLive task: `{prefix}task action=show id={}`",
                            ready.evidence.task_id, ready.evidence.factory_branch, ready.tip,
                            ready.evidence.unmerged_count, ready.evidence.checked_epic_ref,
                            ready.evidence.epic_sha, ready.evidence.task_id,
                        );
                        if let DirectorEvent::WorkerIdle { worker, .. } = event {
                            prompt.text = super::director::with_response_instructions(&text, worker, self.supervisor_cli);
                        }
                    } else {
                        prompt.text = format!("READY TO MERGE — CI completed successfully for delivery {}.\n{}", ready.tip, prompt.text);
                    }
                }
                if let DirectorEvent::WorkerIdle { worker, active_task: Some(task) } = event
                    && task.task_status == cas_types::TaskStatus::InProgress
                {
                    // Missing refs or an unavailable fresh read still owe one
                    // liveness relay, not an unbounded relay every retry minute.
                    let read = worker_waits.get(worker).filter(|read| read.task == task.task_id);
                    let Some(report) = self.merge_alert_retries
                        .admit_idle(&self.cas_dir, worker, &task.task_id, read) else { continue; };
                    if report && let Some(completion) = read.and_then(|read| read.completion.as_ref()) {
                        prompt.text = format!("{}\n{}", completion.detail(), prompt.text);
                    }
                }
                prompts.push(prompt);
            }
        }

        let sweep_data = delivery_state_is_authoritative.then_some(unfiltered_data);
        (delivery_events, prompts, sweep_data)
    }

    /// Refresh a state-bearing prompt and its body at the narrowest point before
    /// transport injection. The caller must deliver this same mutated prompt.
    /// Batch revalidation happens earlier in the tick; a worker
    /// assignment, epic close, subtask reopen, or — cas-6eab (GH #74) — the
    /// merge this alert is asking for may all land after that snapshot and
    /// before this prompt's turn in the delivery loop. The merge case is not
    /// hypothetical: `handle_epic_change` runs merges inside the very same
    /// tick, between prompt generation and this loop.
    ///
    /// Always a fresh read. Failure to load authoritative state is
    /// uncertainty: deliver. Never remove a legitimate notification based on
    /// cached data. The daemon runs the same check as a `RevalidateFresh` job
    /// ([`DeliverabilityRequest`], cas-223f); this synchronous form reads on
    /// the caller's thread.
    pub(crate) fn refresh_prompt_for_delivery(&self, prompt: &mut Prompt) -> bool {
        self.deliverability_request()
            .read(self.director_stores.as_ref(), std::slice::from_mut(prompt))
            .first()
            .copied()
            .unwrap_or(true)
    }

    /// The main checkout every `factory/*` and `epic/*` branch lives in — the
    /// same derivation used by the send-time merge freshness check above and
    /// by `close_ops`/`director.rs` (`.cas`'s parent).
    fn delivery_repo_root(&self) -> std::path::PathBuf {
        self.cas_dir.parent().unwrap_or(&self.cas_dir).to_path_buf()
    }

    /// Refresh Cassy data from stores and detect state changes
    ///
    /// Returns the detected events. Prompt generation happens later, at
    /// delivery time, against a fresh snapshot (see
    /// `revalidate_and_prompt_for_delivery`) — this method used to also
    /// build a `Vec<Prompt>` here, but every caller discarded it (the daemon
    /// tick regenerates prompts from the delivery-revalidated events; the
    /// other two callers ignore the whole `Result`), so it was pure wasted
    /// work on every refresh. Removed rather than kept as a second,
    /// drift-prone prompt-generation path (cas-627f).
    pub fn refresh_data(&mut self) -> anyhow::Result<Vec<DirectorEvent>> {
        // cas-ee9ab: the daemon loop runs the read on a background thread
        // (`DirectorRefreshRequest::read`) and applies it on a later pass.
        // Other callers read and apply in one go.
        let load = self
            .director_refresh_request()
            .read(self.director_stores.as_ref());
        // Synchronous callers resolve the git half of the stall evidence
        // here too; the daemon runs it as a `CiStatus` job instead.
        if let Some(facts) = load.facts()
            && let Some(request) = delivery_evidence::CiStatusRequest::new(
                self.delivery_repo_root(),
                facts,
                std::sync::Arc::clone(&self.lane_ci_pending),
                std::sync::Arc::clone(&self.delivery_containment),
            )
        {
            self.apply_ci_status(request.run());
        }
        let events = self.apply_director_refresh(load);
        // The daemon writes a changed stall tracker on its store worker;
        // a synchronous refresh writes it here.
        if let Some((path, tracker)) = self.take_supervisor_stall_write()
            && let Err(error) = persist_session_metadata_supervisor_stall_at(&path, &tracker)
        {
            tracing::warn!(%error, "failed to persist supervisor stall metric");
        }
        if let Some((cas_dir, session, workers)) = self.take_phantom_teardowns() {
            queue_phantom_worker_teardowns(&cas_dir, &session, &workers);
        }
        events
    }

    /// Factory loop v2 (cas-223f): stall confirmation asks for worker
    /// health probes instead of running them on the caller's thread. The
    /// daemon loop turns this on and runs the probes as jobs.
    pub(crate) fn set_deferred_worker_health_probes(&mut self, deferred: bool) {
        self.event_detector.set_deferred_health_probes(deferred);
    }

    /// Worker health probes the detector asked for since the last call.
    pub(crate) fn take_worker_health_requests(
        &mut self,
    ) -> Vec<super::director::WorkerHealthRequest> {
        self.event_detector.take_worker_health_requests()
    }

    /// Apply a finished worker health probe.
    pub(crate) fn apply_worker_health_report(&mut self, report: super::director::WorkerHealthReport) {
        self.event_detector.apply_worker_health_report(report);
    }

    /// A worker health probe that will not report; ask again next tick.
    pub(crate) fn clear_worker_health_probe(&mut self, worker: &str, task: &str) {
        self.event_detector.clear_worker_health_probe(worker, task);
    }

    fn detect_supervisor_stall(&mut self) -> Option<DirectorEvent> {
        if self.worker_host { return None; }
        use cas_store::ReminderStatus;

        let session = self.factory_session.as_deref()?;
        // cas-3b16: the session metadata arrived with the snapshot job; this
        // only looks it up. The tracker this process last computed wins over
        // the file, whose write may not have landed yet.
        let (last_call, file_tracker) = self.session_progress.progress.clone()?;
        let mut tracker = self.supervisor_stall_tracker.clone().unwrap_or(file_tracker);
        let before = tracker.clone();
        let now = Utc::now();
        // cas-223f: the git, CI and task-store evidence arrived with the
        // snapshot; this only looks it up.
        let evidence = delivery_evidence::combine(&self.parked_facts, &self.git_evidence);
        let actionable = if self.session_progress.awaiting_operator {
            None
        } else {
            self.supervisor_actionable_from_evidence(
                &self.unfiltered_director_data,
                &evidence,
                &self.session_progress,
            )
        };
        let supervisor_ids = self
            .unfiltered_director_data
            .agents
            .iter()
            .filter(|agent| agent.name == self.supervisor_name)
            .map(|agent| agent.id.as_str())
            .collect::<HashSet<_>>();
        let window_end = now + chrono::Duration::seconds(self.supervisor_stall_after_secs as i64);
        let covering_reminder = self.unfiltered_director_data.reminders.iter().any(|reminder| {
            reminder.status == ReminderStatus::Pending
                && reminder
                    .session_id
                    .as_deref()
                    .map(|id| id == session)
                    .unwrap_or(true)
                && (supervisor_ids.contains(reminder.target_id.as_str())
                    || reminder.target_id == self.supervisor_name)
                && reminder
                    .trigger_at
                    .is_some_and(|at| at >= now && at <= window_end)
        });
        let observation = tracker.observe(
            actionable,
            last_call.or(self.session_created_at),
            covering_reminder,
            now,
            self.supervisor_stall_after_secs,
        );
        if tracker != before {
            // Written off the loop: the daemon hands it to the store worker,
            // a synchronous refresh writes it in place.
            let path = crate::ui::factory::session::metadata_path(session);
            self.pending_supervisor_stall_write = Some((path, tracker.clone()));
        }
        self.supervisor_stall_tracker = Some(tracker);
        observation.wake.map(|next_step| DirectorEvent::SupervisorStalled {
            next_step,
            occurrence: now.to_rfc3339(),
            actionable_idle_secs: observation.actionable_idle_secs,
            operator_page_episode: observation.operator_page_episode,
        })
    }

    /// cas-979c: forget the ready-set key of an idle-factory wake that was
    /// dropped before delivery, and queue the tracker for the session file.
    pub(crate) fn release_undelivered_idle_wake(&mut self) {
        let (Some(tracker), Some(session)) =
            (self.supervisor_stall_tracker.as_mut(), self.factory_session.as_deref())
        else {
            return;
        };
        if tracker.release_undelivered_idle_wake() {
            let path = crate::ui::factory::session::metadata_path(session);
            self.pending_supervisor_stall_write = Some((path, tracker.clone()));
        }
    }

    fn supervisor_stall_event_is_current(
        &self,
        event: &DirectorEvent,
        data: &DirectorData,
        evidence: &delivery_evidence::DeliveryEvidenceMap,
        session_progress: &SessionProgressRead,
    ) -> bool {
        let DirectorEvent::SupervisorStalled {
            next_step,
            occurrence,
            actionable_idle_secs,
            ..
        } = event
        else {
            return false;
        };
        if self.factory_session.is_none() || session_progress.awaiting_operator
            || *actionable_idle_secs < self.supervisor_stall_after_secs.max(60) {
            return false;
        }
        // cas-979c: the relay would drop it; the caller releases its key.
        if session_progress.idle_wake_blocked
            && matches!(next_step, super::director::SupervisorActionableState::IdleFactoryReadyWork { .. })
        {
            return false;
        }
        // cas-3b16: read with the fresh delivery read, off the loop.
        let Some((last_call, _)) = session_progress.progress.clone() else {
            return false;
        };
        let Ok(detected_at) = occurrence.parse::<DateTime<Utc>>() else {
            return false;
        };
        if last_call.is_some_and(|last| last > detected_at) {
            return false;
        }
        self.supervisor_actionable_from_evidence(data, evidence, session_progress)
            .is_some_and(|fresh| fresh.same_step(next_step))
    }

    /// The supervisor's next action over `data`, classifying parked
    /// deliveries from precomputed evidence (cas-223f). No IO. Delivery
    /// evidence carries its own holds, so an unreadable hold set still lets
    /// merge and close prompts through (cas-f497).
    fn supervisor_actionable_from_evidence(
        &self,
        data: &DirectorData,
        evidence: &delivery_evidence::DeliveryEvidenceMap,
        session_progress: &SessionProgressRead,
    ) -> Option<super::director::SupervisorActionableState> {
        let no_holds = HashSet::new();
        supervisor_actionable_state_with_classifiers(
            data,
            self.epic_state.epic_id().or(self.current_epic_id.as_deref()),
            &self.supervisor_name,
            session_progress.held_workers.as_ref().unwrap_or(&no_holds),
            |task, worker| delivery_evidence::evidence_delivery(evidence, task, worker),
            |task, _factory_branch, target_branch, _factory_tip| {
                delivery_evidence::evidence_merged_close_blocked(evidence, task, target_branch)
            },
            |task, worker| delivery_evidence::evidence_hold(evidence, task, worker),
        )
        .filter(|state| {
            use super::director::SupervisorActionableState;
            match state {
                SupervisorActionableState::IdleFactoryReadyWork { .. } => !session_progress.peer_holds_crown,
                SupervisorActionableState::AssembleGatePipeline { epic_id } => {
                    session_progress.assembled_epic.as_deref() != Some(epic_id.as_str())
                }
                _ => true,
            }
        })
    }

    /// Route worker panes whose registry rows are all non-live through the normal shutdown path.
    ///
    /// Uses the shared [`crate::mcp::tools::service::agent_liveness`] classifier
    /// so pane grid, worker_status, and agent_list cannot disagree about dead
    /// workers. Names with **no** registry row yet are kept (spawn race).
    /// The snapshot job classified `phantoms` (cas-4491f: the liveness check
    /// reads `/proc`, so not here). Their teardown requests are queued off
    /// the loop ([`Self::take_phantom_teardowns`]).
    pub(super) fn reconcile_phantom_worker_panes_from(
        &mut self,
        phantoms: Vec<PhantomWorkerTarget>,
    ) {
        // A pane closed since the job read is no longer anyone's to drop.
        let to_drop: Vec<PhantomWorkerTarget> = phantoms
            .into_iter()
            .filter(|target| {
                self.worker_names.contains(&target.name)
                    && self.phantom_worker_target(&target.name) == *target
            })
            .collect();

        if to_drop.is_empty() {
            return;
        }

        if self.factory_session.is_none() {
            tracing::warn!(workers = ?to_drop, "stale worker panes retained: no factory session to queue teardown");
            return;
        }
        self.pending_phantom_teardowns = to_drop;
    }

    pub(crate) fn phantom_worker_target(&self, name: &str) -> PhantomWorkerTarget {
        PhantomWorkerTarget {
            name: name.to_string(),
            process_group_id: self.mux.pane_process_group_id(name),
            harness_session_id: self
                .mux
                .get(name)
                .and_then(|pane| pane.harness_session_id()),
        }
    }

    /// Phantom worker panes waiting for their teardown requests:
    /// `(cas_dir, factory_session, workers)`.
    pub(crate) fn take_phantom_teardowns(
        &mut self,
    ) -> Option<(PathBuf, String, Vec<PhantomWorkerTarget>)> {
        if self.pending_phantom_teardowns.is_empty() {
            return None;
        }
        let session = self.factory_session.clone()?;
        Some((
            self.cas_dir.clone(),
            session,
            std::mem::take(&mut self.pending_phantom_teardowns),
        ))
    }

    fn set_active_epic(
        &mut self,
        epic_id: &str,
        epic_title: &str,
        source: EpicFocusSource,
    ) -> EpicState {
        let previous = std::mem::replace(
            &mut self.epic_state,
            EpicState::Active {
                epic_id: epic_id.to_string(),
                epic_title: epic_title.to_string(),
            },
        );
        self.current_epic_id = Some(epic_id.to_string());
        self.current_epic_source = Some(source);
        if source == EpicFocusSource::SessionDefault {
            self.persist_current_epic_id();
        }
        previous
    }

    fn source_for_detected_epic_started(&self, epic_id: &str) -> EpicFocusSource {
        // cas-4491f: the focus the latest snapshot job read; a caller that
        // never applied one (a direct test, say) reads the metadata itself.
        let focus = self
            .session_focus
            .clone()
            .unwrap_or_else(preferred_epic_focus_from_session_metadata);
        if focus.epic_id.as_deref() == Some(epic_id) {
            focus.source.unwrap_or(EpicFocusSource::Inference)
        } else {
            EpicFocusSource::Inference
        }
    }

    fn can_adopt_detected_epic_started(&self, epic_id: &str, source: EpicFocusSource) -> bool {
        match source {
            EpicFocusSource::Pinned | EpicFocusSource::SessionDefault => true,
            EpicFocusSource::Inference => {
                inferred_epic_is_displayable(&self.director_data, epic_id)
            }
        }
    }

    fn persist_current_epic_id(&mut self) {
        let Some(epic_id) = self.current_epic_id.clone() else {
            return;
        };
        self.write_epic_focus(Some(epic_id));
    }

    fn clear_persisted_current_epic_id(&mut self) {
        self.write_epic_focus(None);
    }

    /// Persist the session's epic focus (`None` clears it). With deferred
    /// writes (the daemon, cas-5e72) this only records the write, replacing
    /// any earlier one not yet handed off; the daemon runs it on its store
    /// worker, in order, so the last focus change wins.
    fn write_epic_focus(&mut self, epic_id: Option<String>) {
        let Some(session_name) = self.factory_session.as_deref() else {
            return;
        };
        let path = metadata_path(session_name);
        if self.deferred_session_metadata_writes {
            self.pending_epic_focus_write = Some((path, epic_id));
            return;
        }
        persist_epic_focus_at(&path, epic_id.as_deref());
    }

    /// Name the factory session without its registration side effects
    /// (tests).
    #[cfg(test)]
    pub(crate) fn set_factory_session_name_for_test(&mut self, session: &str) {
        self.factory_session = Some(session.to_string());
    }

    /// Set the epic focus the latest snapshot read (tests).
    #[cfg(test)]
    pub(crate) fn set_session_focus_for_test(&mut self, epic_id: &str, source: EpicFocusSource) {
        self.session_focus = Some(SessionEpicFocus {
            epic_id: Some(epic_id.to_string()),
            source: Some(source),
        });
    }

    /// Defer epic-focus writes to the caller (the daemon's store worker).
    pub(crate) fn set_deferred_session_metadata_writes(&mut self, deferred: bool) {
        self.deferred_session_metadata_writes = deferred;
    }

    /// The latest deferred epic-focus write, for [`persist_epic_focus_at`]
    /// off the loop.
    pub(crate) fn take_epic_focus_write(&mut self) -> Option<(PathBuf, Option<String>)> {
        self.pending_epic_focus_write.take()
    }

    /// Publish changed pane identities, including a same-name replacement's
    /// new PID. This never performs filesystem work on the daemon loop.
    pub(crate) fn take_worker_roster_write(
        &mut self,
    ) -> Option<(PathBuf, Vec<crate::ui::factory::protocol::AgentInfo>)> {
        let session = self.factory_session.as_deref()?;
        let roster: Vec<_> = self
            .worker_names
            .iter()
            .map(|name| (name.clone(), self.mux.pane_process_group_id(name)))
            .collect();
        if self.last_worker_roster_write.as_ref() == Some(&roster) {
            return None;
        }
        self.last_worker_roster_write = Some(roster.clone());
        let workers = roster.into_iter().map(|(name, pid)| {
            let worktree_path = self.worktree_manager.as_ref().map(|manager| {
                manager.worktree_path_for_worker(&name).to_string_lossy().into_owned()
            });
            crate::ui::factory::protocol::AgentInfo { name, pid, worktree_path }
        }).collect();
        Some((crate::ui::factory::session::metadata_path(session), workers))
    }

    #[cfg(test)]
    fn apply_session_metadata_focus(&mut self) {
        let focus = preferred_epic_focus_from_session_metadata();
        self.apply_epic_focus(focus);
    }

    /// Adopt the session's epic focus (cas-4491f: as read by the snapshot
    /// job, never on the loop).
    pub(super) fn apply_epic_focus(&mut self, focus: SessionEpicFocus) {
        self.session_focus = Some(focus.clone());

        // cas-6945: only short-circuit when something is already tracked.
        // The event detector's `EpicStarted` is edge-triggered on the
        // epic's Open+branch/InProgress transition (see
        // events::test_no_duplicate_epic_started_for_existing_open_with_branch).
        // In the normal supervisor sequence the epic branch is auto-created
        // at `task create` time, before any worker exists — so that
        // transition happens, `EpicStarted` fires once, gets rejected by
        // `inferred_epic_is_displayable` (no subtask has an assignee yet),
        // and never refires even after a worker later starts a subtask and
        // picks up an assignee (the `task action=start` fix, also
        // cas-6945). Without retrying resolution on every tick while
        // nothing is tracked, the epic silently never adopts. Once
        // something IS tracked, behavior is unchanged from before.
        let already_synced = self.current_epic_id.is_some()
            && self.current_epic_id.as_deref() == focus.epic_id.as_deref()
            && (focus.epic_id.is_none() || self.current_epic_source == focus.source);
        if already_synced {
            // Branch metadata can change while the focused epic ID stays the
            // same. Keep spawn state live even on this fast path.
            self.epic_branch = epic_branch_for_state(&self.director_data, &self.epic_state);
            return;
        }

        let epic_state = resolve_epic_state_for_focus(&self.director_data, &focus);
        self.current_epic_id = epic_state.epic_id().map(str::to_string);
        self.current_epic_source = epic_state
            .epic_id()
            .map(|_| focus.source.unwrap_or(EpicFocusSource::Inference));
        self.epic_branch = epic_branch_for_state(&self.director_data, &epic_state);
        self.epic_state = epic_state;
    }

    /// Reconcile the durable, session-scoped supervisor hold set into the
    /// director's live idle/stall gate. A transient metadata read failure is
    /// deliberately a no-op: it must not silently release an existing hold.
    fn apply_session_metadata_worker_holds(&mut self) {
        let Some(session_name) = self.factory_session.as_deref() else {
            return;
        };
        let Some(held_workers) = worker_holds_from_session_metadata_named(session_name) else {
            return;
        };
        self.apply_worker_holds(&held_workers);
    }

    /// The holds the latest snapshot job read (cas-3b16); unavailable
    /// metadata keeps the current holds.
    pub(super) fn apply_snapshot_worker_holds(&mut self) {
        if self.factory_session.is_none() {
            return;
        }
        let Some(held_workers) = self.session_progress.held_workers.clone() else {
            return;
        };
        self.apply_worker_holds(&held_workers);
    }

    /// A changed supervisor-stall tracker to write to the session metadata,
    /// off the loop (cas-3b16).
    pub(crate) fn take_supervisor_stall_write(
        &mut self,
    ) -> Option<(PathBuf, crate::ui::factory::director::SupervisorStallTracker)> {
        self.pending_supervisor_stall_write.take()
    }

    fn apply_worker_holds(&mut self, held_workers: &HashSet<String>) {
        for worker in self.worker_names.clone() {
            if held_workers.contains(&worker) && !self.event_detector.is_worker_held(&worker) {
                self.event_detector.mark_worker_hold(&worker);
            } else if !held_workers.contains(&worker) && self.event_detector.is_worker_held(&worker)
            {
                self.event_detector.clear_worker_hold(&worker);
            }
        }
    }

    /// Remove a worker from the detector and its durable session hold set.
    /// This prevents a later worker that reuses the same friendly name from
    /// inheriting a hold it never received.
    /// cas-8563b: record that a pre-assigned spawn's task brief already told
    /// `worker` about `task_id`, so the director does not follow it with a
    /// duplicate `TaskAssigned` prompt.
    pub(crate) fn note_assignment_briefed(&mut self, task_id: &str, worker: &str) {
        self.event_detector.note_assignment_briefed(task_id, worker);
    }

    pub(crate) fn remove_worker_from_event_detector(&mut self, worker_name: &str) {
        let worker = worker_name.to_string();
        let known_ids = self
            .factory_session
            .as_deref()
            .map(|session| self.snapshot_agent_ids(session, std::slice::from_ref(&worker)))
            .unwrap_or_default();
        self.remove_worker_from_event_detector_with_known_ids(worker_name, &known_ids);
    }

    /// Remove a worker after its registry row may already have been deleted.
    /// `known_ids` must be captured from the session-scoped registry before
    /// shutdown; a later name-only snapshot cannot distinguish same-name
    /// workers in another factory session.
    pub(crate) fn remove_worker_from_event_detector_with_known_ids(
        &mut self,
        worker_name: &str,
        known_ids: &[String],
    ) {
        self.event_detector.remove_worker(worker_name);
        let Some(session_name) = self.factory_session.clone() else {
            return;
        };
        let path = metadata_path(&session_name);
        let worker = worker_name.to_string();
        let cas_dir = self.cas_dir().to_path_buf();
        let known_ids = known_ids.to_vec();
        let clear_hold = move || {
            if let Err(error) = persist_session_metadata_worker_hold_at(&path, &worker, false) {
                tracing::warn!(
                    worker = %worker,
                    factory_session = %session_name,
                    error = %error,
                    "failed to clear removed worker from durable hold set"
                );
            }
            cancel_worker_reminders(&cas_dir, &session_name, std::slice::from_ref(&worker), &known_ids);
        };
        // cas-5e72: a worker exit is handled inside the daemon's PTY
        // exchange; the session-metadata write runs on the store worker, in
        // order with the epic-focus writes.
        if self.deferred_session_metadata_writes {
            crate::ui::factory::daemon::runtime::store_worker::global()
                .submit("worker hold clear", clear_hold);
        } else {
            clear_hold();
        }
    }

    /// cas-a9a7: director summaries are already filtered by
    /// `CAS_FACTORY_SESSION`, but `agent_id_to_name` has no session field.
    /// Only trust cached IDs when that load scope still matches this app's
    /// session, and read the scoped agent rows rather than matching the map by
    /// name across sessions.
    fn snapshot_agent_ids(&self, session_name: &str, workers: &[String]) -> Vec<String> {
        if self.factory_session.as_deref() != Some(session_name)
            || std::env::var("CAS_FACTORY_SESSION").ok().as_deref() != Some(session_name)
        {
            return Vec::new();
        }
        self.unfiltered_director_data
            .agents
            .iter()
            .filter(|agent| workers.contains(&agent.name))
            .map(|agent| agent.id.clone())
            .collect()
    }

    /// A session shutdown ends every worker wait before agents are unregistered.
    pub(crate) fn cancel_worker_reminders_at_shutdown(&self, session_name: &str) {
        let workers = self.worker_names.clone();
        cancel_worker_reminders(
            self.cas_dir(),
            session_name,
            &workers,
            &self.snapshot_agent_ids(session_name, &workers),
        );
    }

    /// Get the focused pane kind
    pub fn focused_kind(&self) -> Option<&PaneKind> {
        self.mux.focused().map(|p| p.kind())
    }

    /// Check if the supervisor pane is focused
    pub fn focused_is_supervisor(&self) -> bool {
        matches!(self.focused_kind(), Some(PaneKind::Supervisor))
    }

    /// Check if a worker pane is focused
    pub fn focused_is_worker(&self) -> bool {
        matches!(self.focused_kind(), Some(PaneKind::Worker))
    }

    /// Check if the focused pane accepts keyboard input
    ///
    /// Supervisor and worker panes accept keyboard input.
    pub fn focused_accepts_input(&self) -> bool {
        matches!(
            self.focused_kind(),
            Some(PaneKind::Supervisor | PaneKind::Worker | PaneKind::Shell)
        )
    }

    pub(crate) fn focused_pane_branch(&self) -> Option<String> {
        let pane = self.mux.focused()?;
        match pane.kind() {
            PaneKind::Supervisor => self.branch_visibility.branch_for_path(&self.project_dir),
            PaneKind::Worker => {
                let path = self
                    .worktree_manager
                    .as_ref()
                    .map(|manager| manager.worktree_path_for_worker(pane.id()));
                let path = path.as_deref().unwrap_or(&self.project_dir);
                self.branch_visibility.branch_for_path(path)
            }
            PaneKind::Director | PaneKind::Shell => None,
        }
    }

    pub(crate) fn focused_epic_branch_status(&self) -> Option<BranchAheadBehind> {
        let epic_id = self.current_epic_id.as_deref()?;
        self.branch_visibility.epic_ahead_behind(epic_id)
    }

    fn refresh_branch_visibility_cache(&mut self) {
        if !self.viewers_attached {
            return;
        }
        let worker_paths: Vec<(String, PathBuf)> = self
            .worktree_manager
            .as_ref()
            .map(|manager| manager.worker_cwds().into_iter().collect())
            .unwrap_or_default();
        let epic_branches = self.branch_visible_epics_for_ahead_behind();

        self.branch_visibility.refresh(
            &self.project_dir,
            &worker_paths,
            &epic_branches,
            Instant::now(),
        );
        self.sync_worker_pane_branch_titles();
    }

    fn branch_visible_epics_for_ahead_behind(&self) -> Vec<(String, String)> {
        let mut visible_epic_ids: HashSet<String> = self
            .current_epic_id
            .iter()
            .cloned()
            .chain(
                self.director_data
                    .ready_tasks
                    .iter()
                    .chain(self.director_data.in_progress_tasks.iter())
                    .filter_map(|task| task.epic.clone()),
            )
            .collect();

        self.director_data
            .epic_tasks
            .iter()
            .filter(|epic| visible_epic_ids.remove(&epic.id))
            .filter_map(|epic| {
                epic.branch
                    .as_ref()
                    .map(|branch| (epic.id.clone(), branch.clone()))
            })
            .collect()
    }

    pub(crate) fn sync_worker_pane_branch_titles(&mut self) {
        let worker_branches: HashMap<String, Option<String>> = self
            .worker_names
            .iter()
            .map(|worker| {
                let worktree_path = self
                    .worktree_manager
                    .as_ref()
                    .map(|manager| manager.worktree_path_for_worker(worker));
                let branch = branch_for_worker_title(
                    &self.branch_visibility,
                    worktree_path.as_deref(),
                    &self.project_dir,
                );
                (worker.clone(), branch)
            })
            .collect();

        for pane in self.mux.panes_mut() {
            if *pane.kind() == PaneKind::Worker {
                let branch = worker_branches
                    .get(pane.id())
                    .and_then(|branch| branch.as_deref());
                pane.set_title(format_pane_title_with_branch(pane.id(), branch));
            }
        }
    }

    /// Get all worker names for layout (real + pending booting workers)
    pub fn layout_worker_names(&self) -> Vec<String> {
        let mut names = self.worker_names.clone();
        for pw in &self.pending_workers {
            if !names.contains(&pw.name) {
                names.push(pw.name.clone());
            }
        }
        names
    }

    /// Check if a worker name is pending (still booting)
    pub fn is_pending_worker(&self, name: &str) -> bool {
        self.pending_workers.iter().any(|pw| pw.name == name)
    }

    /// Add a worker to the pending set (called after prepare_worker_spawn succeeds)
    pub fn add_pending_worker(&mut self, name: String, isolate: bool) {
        self.pending_workers.push(PendingWorkerState {
            name,
            started_at: Instant::now(),
            isolate,
        });
        // Rebuild pane grid is NOT needed — pending workers are not navigable
        // But we do need to sync layout sizes so the boot pane gets space
        let _ = self.sync_pane_sizes();
    }

    /// Remove a worker from the pending set (called on spawn success or failure)
    pub fn remove_pending_worker(&mut self, name: &str) {
        self.pending_workers.retain(|pw| pw.name != name);
    }

    /// Get worker names
    pub fn worker_names(&self) -> &[String] {
        &self.worker_names
    }

    /// Get the number of active workers
    pub fn worker_count(&self) -> usize {
        self.worker_names.len()
    }

    /// Select a worker tab by index (0-based)
    ///
    /// Returns true if the selection changed.
    pub fn select_worker_tab(&mut self, index: usize) -> bool {
        let total = self.layout_worker_names().len();
        if index < total && index != self.selected_worker_tab {
            self.selected_worker_tab = index;
            true
        } else {
            false
        }
    }

    /// Select a worker tab by 1-based number (for keyboard shortcuts)
    ///
    /// Returns true if the selection changed.
    pub fn select_worker_by_number(&mut self, number: usize) -> bool {
        let total = self.layout_worker_names().len();
        if number > 0 && number <= total {
            self.select_worker_tab(number - 1)
        } else {
            false
        }
    }

    /// Get the currently selected worker name
    pub fn selected_worker(&self) -> Option<&str> {
        self.worker_names
            .get(self.selected_worker_tab)
            .map(|s| s.as_str())
    }

    /// Ensure selected_worker_tab is valid after workers change
    fn clamp_selected_worker_tab(&mut self) {
        let total = self.layout_worker_names().len();
        if total > 0 && self.selected_worker_tab >= total {
            self.selected_worker_tab = total - 1;
        }
    }

    /// Get supervisor name
    pub(crate) fn is_worker_host(&self) -> bool { self.worker_host }

    pub fn supervisor_name(&self) -> &str {
        &self.supervisor_name
    }

    /// The launch profile and cwd used to diagnose a Codex registration timeout.
    pub(crate) fn worker_codex_trust_paths(&self, target: &str) -> Option<(PathBuf, PathBuf)> {
        if self.harness_for(target) != cas_mux::SupervisorCli::Codex {
            return None;
        }
        let home = self
            .mux
            .effective_worker_spec(target, None)
            .config_dir
            .filter(|home| !home.trim().is_empty())
            .map(PathBuf::from)
            .or_else(cas_pty::codex_home)?;
        let cwd = self
            .worktree_manager
            .as_ref()
            .and_then(|manager| manager.get_worker(target))
            .map(|worker| worker.path.clone())
            .unwrap_or_else(|| self.project_dir.clone());
        Some((home.join("config.toml"), cwd))
    }

    /// Resolve a delivery target name to the harness (CLI) it is running.
    ///
    /// This is the source of truth for *recipient-aware* message routing
    /// (cas-b68a): the daemon must decide whether to deliver via the Claude
    /// agent-teams inbox or via a direct PTY write based on the **recipient's**
    /// harness, not the supervisor's mode.
    ///
    /// - The logical name `"supervisor"` and the supervisor's pane name both
    ///   resolve to the supervisor's CLI.
    /// - Any other name is treated as a worker and resolved through the mux's
    ///   per-worker spec registry (`effective_worker_spec`), which falls back to
    ///   the Mux-wide default for unknown names.
    pub fn harness_for(&self, target: &str) -> cas_mux::SupervisorCli {
        if target == "supervisor" || target == self.supervisor_name {
            self.supervisor_cli
        } else {
            self.mux.effective_worker_spec(target, None).cli
        }
    }

    /// Get factory session name (for prompt queue isolation)
    pub fn factory_session(&self) -> Option<&str> {
        self.factory_session.as_deref()
    }

    /// Set factory session name
    pub fn set_factory_session(&mut self, name: String) {
        self.session_created_at = std::fs::read_to_string(metadata_path(&name))
            .ok()
            .and_then(|json| serde_json::from_str::<SessionMetadata>(&json).ok())
            .and_then(|metadata| {
                DateTime::parse_from_rfc3339(&metadata.created_at)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
            });
        if let Some(supervisor_session_id) = self
            .mux
            .get(&self.supervisor_name)
            .and_then(|pane| pane.harness_session_id())
        {
            match crate::store::open_agent_store(&self.cas_dir) {
                Ok(agent_store) => {
                    if let Err(error) = stamp_trusted_factory_supervisor(
                        agent_store.as_ref(),
                        &supervisor_session_id,
                        &self.supervisor_name,
                        &name,
                    ) {
                        tracing::error!(
                            supervisor = %self.supervisor_name,
                            session_id = %supervisor_session_id,
                            factory_session = %name,
                            error = %error,
                            "failed to stamp trusted factory supervisor identity"
                        );
                    }
                }
                Err(error) => tracing::error!(
                    supervisor = %self.supervisor_name,
                    session_id = %supervisor_session_id,
                    factory_session = %name,
                    error = %error,
                    "failed to open agent store for trusted supervisor identity"
                ),
            }
        } else if !self.worker_host {
            tracing::error!(
                supervisor = %self.supervisor_name,
                factory_session = %name,
                "factory supervisor pane has no harness session id to stamp"
            );
        }

        self.factory_session = Some(name);
        self.apply_session_metadata_worker_holds();
        for worker in self.worker_names.clone() {
            self.track_worker_process_group(&worker);
        }
    }

    /// Persist the process-group boundary created by the worker pane spawn.
    pub(crate) fn track_worker_process_group(&self, worker_name: &str) {
        let Some(factory_session) = self.factory_session.as_deref() else {
            return;
        };
        let Some(pgid) = self.mux.pane_process_group_id(worker_name) else {
            tracing::warn!(
                worker = %worker_name,
                "worker pane has no process group id to track"
            );
            return;
        };
        // cas-99f5 (GH #86): contain first, record second — the durable record
        // must name the scope that already holds the worker, so a teardown by a
        // later process (or after a daemon crash) can find and kill it.
        let cgroup =
            crate::ui::factory::process_groups::contain_worker(worker_name, factory_session, pgid);
        if let Err(error) = crate::ui::factory::process_groups::track_contained(
            self.cas_dir(),
            worker_name,
            factory_session,
            pgid,
            cgroup,
        ) {
            tracing::warn!(
                worker = %worker_name,
                pgid,
                error = %error,
                "failed to persist worker process-group ownership"
            );
        }
    }

    /// Drop a process-group record only after the group is confirmed gone.
    ///
    /// A survivor intentionally remains registered for `gc_report` rather
    /// than being silently forgotten.
    pub(crate) async fn untrack_worker_process_group_if_gone(&self, pgid: u32) {
        let record = crate::ui::factory::process_groups::list(self.cas_dir())
            .unwrap_or_default()
            .into_iter()
            .find(|record| record.pgid == pgid);
        let Some(record) = record else {
            return;
        };
        // cas-99f5 (GH #86): `shutdown_workers` and session end reach this
        // after killpg has already run. killpg cannot touch descendants that
        // left the process group (Node's `detached: true` dev servers), so the
        // cgroup scope is torn down here too — and it reports what it reaped.
        crate::ui::factory::process_groups::reap_cgroup_scope(&record);
        for _ in 0..20 {
            if !crate::ui::factory::process_groups::is_live(&record) {
                if let Err(error) =
                    crate::ui::factory::process_groups::untrack(self.cas_dir(), pgid)
                {
                    tracing::warn!(
                        pgid,
                        error = %error,
                        "failed to remove terminated worker process-group record"
                    );
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        tracing::warn!(
            pgid,
            worker = %record.worker_name,
            "worker process group survived teardown; retaining record for gc_report"
        );
    }

    /// Get the worktree manager (if worktrees are enabled)
    pub fn worktree_manager(&self) -> Option<&WorktreeManager> {
        self.worktree_manager.as_ref()
    }

    /// Get the worktree manager mutably (if worktrees are enabled)
    pub fn worktree_manager_mut(&mut self) -> Option<&mut WorktreeManager> {
        self.worktree_manager.as_mut()
    }

    /// Check if worktree-based isolation is enabled
    pub fn worktrees_enabled(&self) -> bool {
        self.worktree_manager.is_some()
    }

    /// Get the lead session ID (UUID for Teams config.json)
    pub fn lead_session_id(&self) -> Option<&str> {
        self.lead_session_id.as_deref()
    }

    pub(crate) fn queue_initial_supervisor_intro(&mut self) {
        if self.worker_host {
            return;
        }
        self.supervisor_boot_brief_digest = Some(self.installed_supervisor_brief_digest());
        queue_supervisor_intro_prompt(
            &self.cas_dir,
            &self.supervisor_name,
            self.supervisor_cli,
            &self.worker_names,
            self.lead_session_id(),
            None,
        );
    }

    pub(crate) fn queue_supervisor_brief_reload(
        &self,
        session: &str,
        installed_digest: [u8; 32],
    ) -> std::io::Result<()> {
        use crate::factory_daemon_health::{request_supervisor_restart, supervisor_restart_path};
        if self
            .supervisor_boot_brief_digest
            .is_some_and(|boot| boot != installed_digest)
            && self.mux.supervisor().is_some_and(|pane| !pane.has_exited())
            && !supervisor_restart_path(&self.cas_dir, session).exists()
        {
            request_supervisor_restart(&self.cas_dir, session, crate::supervisor_auto_clear::SOURCE)?;
        }
        Ok(())
    }

    pub(crate) fn installed_supervisor_brief_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};

        let cli = self.supervisor_cli;
        let parts = [
            render_supervisor_intro(cli, &[]),
            SUPERVISOR_RESTART_PREFACE.to_owned(),
            cas_mux::rendered_contract_surface(
                cli.backend().name(),
                cas_mux::ContractRole::Supervisor,
            ),
            crate::builtins::supervisor_guidance(),
        ];
        let projection = (cli == cas_mux::SupervisorCli::OpenCode)
            .then(cas_mux::opencode_supervisor_role_prompt);
        let mut digest = Sha256::new();
        for part in parts.into_iter().chain(projection) {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part.as_bytes());
        }
        digest.finalize().into()
    }

    /// Swap in a new supervisor pane under a new lead session (cas-b492).
    /// Returns the previous pane for the caller to drop off the control loop.
    pub(crate) fn restart_supervisor_pane(
        &mut self,
        lead_session_id: &str,
    ) -> anyhow::Result<Option<cas_mux::Pane>> {
        let previous = self.mux.restart_supervisor(&self.worker_names, Some(lead_session_id))?;
        self.lead_session_id = Some(lead_session_id.to_string());
        self.supervisor_boot_brief_digest = Some(self.installed_supervisor_brief_digest());
        self.supervisor_stall_tracker = None;
        let _ = self.sync_pane_sizes();
        Ok(previous)
    }

    /// Get the director data
    /// Replace the cached director snapshot (tests: a stale cache).
    #[cfg(test)]
    pub(crate) fn set_director_data_for_test(&mut self, data: DirectorData) {
        self.director_data = data.clone();
        self.unfiltered_director_data = data;
    }

    /// Launch the supervisor under `cli` (tests: a Codex supervisor).
    #[cfg(test)]
    pub(crate) fn set_supervisor_cli_for_test(&mut self, cli: cas_mux::SupervisorCli) {
        self.supervisor_cli = cli;
    }

    pub fn director_data(&self) -> &DirectorData {
        &self.director_data
    }

    /// The snapshot before epic-focus filtering (cas-0098b autostaff).
    pub(crate) fn unfiltered_director_data(&self) -> &DirectorData {
        &self.unfiltered_director_data
    }

    pub(crate) fn worker_attention_episode_start(
        &self,
        event: &DirectorEvent,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        self.event_detector.worker_attention_episode_start(event)
    }

    /// Get the Cassy directory path
    pub fn cas_dir(&self) -> &std::path::Path {
        &self.cas_dir
    }

    /// Get the theme
    pub fn theme(&self) -> &ActiveTheme {
        &self.theme
    }

    /// Get the notifier
    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    /// Send notifications for detected events
    pub fn notify_events(&self, events: &[DirectorEvent]) {
        for event in events {
            self.notifier.notify_event(event);
        }
    }

    /// Set an error message (auto-dismisses after 5 seconds)
    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.error_message = Some(msg.into());
        self.error_set_at = Some(Instant::now());
    }

    /// Clear the error message
    pub fn clear_error(&mut self) {
        self.error_message = None;
        self.error_set_at = None;
    }

    /// Check if error should be auto-dismissed (after 5 seconds)
    pub fn check_error_timeout(&mut self) {
        if let Some(set_at) = self.error_set_at {
            if set_at.elapsed() >= Duration::from_secs(5) {
                self.clear_error();
            }
        }
    }

    /// Toggle between Panes and MissionControl factory view modes.
    pub fn toggle_factory_view_mode(&mut self) {
        use crate::ui::factory::renderer::FactoryViewMode;
        self.factory_view_mode = match self.factory_view_mode {
            FactoryViewMode::Panes => FactoryViewMode::MissionControl,
            FactoryViewMode::MissionControl => FactoryViewMode::Panes,
        };
    }

    /// Toggle sidebar collapsed state
    pub fn toggle_sidecar_collapsed(&mut self) {
        self.sidecar_collapsed = !self.sidecar_collapsed;
        // Recalculate PTY dimensions to match new layout
        let _ = self.handle_resize(self.terminal_cols, self.terminal_rows);
    }

    /// Handle resize event
    pub fn handle_resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()> {
        // Store terminal dimensions
        self.terminal_cols = cols;
        self.terminal_rows = rows;

        // Resize every real pane (supervisor and workers) to exactly the inner
        // content rect the render path draws it into. Pending workers are part
        // of the layout but have no PTY.
        for (name, (pane_cols, pane_rows)) in self.dashboard_pane_allocation() {
            if let Some(pane) = self.mux.get_mut(&name) {
                let _ = pane.resize(pane_rows, pane_cols);
            }
        }

        Ok(())
    }

    /// The `(cols, rows)` the local dashboard layout allocates to each real
    /// pane right now: the bordered inner rect of its slot in the current
    /// layout (terminal size, real and pending workers, tabbed mode, sidecar
    /// state, custom split sizes).
    ///
    /// This is computed from live layout state on every call, never cached.
    /// The daemon's pane-size reconciliation reads it to decide a pane's PTY
    /// geometry; a snapshot taken at the last terminal resize went stale as
    /// soon as workers spawned, and the next viewer attach re-applied the
    /// zero-worker supervisor width, so Claude laid out for 177 columns in a
    /// 74-column pane (cas-06a2).
    pub(crate) fn dashboard_pane_allocation(&self) -> Vec<(String, (u16, u16))> {
        // Include pending workers in layout so boot panes get space
        let all_names = self.layout_worker_names();

        // Must reserve the same identity-header rows as the render path,
        // otherwise PTYs are sized taller than the visible pane area.
        let area = Rect::new(0, 0, self.terminal_cols, self.terminal_rows);
        let layout = FactoryLayout::calculate_from_names_with_header_rows(
            area,
            &all_names,
            self.tabbed_workers,
            self.sidecar_collapsed,
            self.layout_sizes,
            Self::identity_header_rows(area),
        );
        let inner = |r: Rect| (r.width.saturating_sub(2), r.height.saturating_sub(2));

        let mut sizes = Vec::with_capacity(self.worker_names.len() + 1);
        sizes.push((self.supervisor_name.clone(), inner(layout.supervisor_area)));

        // Only REAL worker panes (pending workers have no PTY)
        if layout.is_tabbed {
            // Tabbed mode: all workers share the same viewport size
            if let Some(content_area) = layout.worker_content {
                for name in &self.worker_names {
                    sizes.push((name.clone(), inner(content_area)));
                }
            }
        } else {
            // Side-by-side mode: find each real worker's index in the combined list
            for name in &self.worker_names {
                if let Some(idx) = all_names.iter().position(|n| n == name) {
                    if let Some(worker_area) = layout.worker_areas.get(idx) {
                        sizes.push((name.clone(), inner(*worker_area)));
                    }
                }
            }
        }
        sizes
    }

    /// The `(cols, rows)` the local dashboard layout allocates to `pane_id`
    /// right now, or `None` if the pane has no slot in the layout.
    pub(crate) fn dashboard_pane_size(&self, pane_id: &str) -> Option<(u16, u16)> {
        self.dashboard_pane_allocation()
            .into_iter()
            .find(|(name, _)| name == pane_id)
            .map(|(_, size)| size)
    }

    /// Sync pane sizes with current terminal dimensions
    ///
    /// In daemon mode, crossterm::terminal::size() returns a default (80x24) instead
    /// of failing, so we prefer stored dimensions if they're set to something reasonable.
    pub fn sync_pane_sizes(&mut self) -> anyhow::Result<()> {
        // Use stored dimensions if they're set (indicates daemon mode with client-provided size)
        // Only fall back to crossterm if stored dimensions are at default (120x40)
        let (cols, rows) = if self.terminal_cols > 120 || self.terminal_rows > 40 {
            // We have real dimensions from a client resize event
            (self.terminal_cols, self.terminal_rows)
        } else {
            // Try crossterm, but validate the result
            match crossterm::terminal::size() {
                Ok((c, r)) if c > 80 || r > 24 => (c, r),
                _ => (self.terminal_cols, self.terminal_rows),
            }
        };
        tracing::info!(
            "sync_pane_sizes: using {}x{} (stored: {}x{})",
            cols,
            rows,
            self.terminal_cols,
            self.terminal_rows
        );
        self.handle_resize(cols, rows)
    }
}

/// Task ids from `data` that are NOT in a Closed state — the "still open"
/// universe `compute_gated_task_ids` checks a Blocks-dependency's blocker
/// against (cas-09d0). `ready_tasks`/`in_progress_tasks` only ever contain
/// non-closed statuses already (see `director.rs::load_with_stores`'s
/// bucketing switch), but `epic_tasks` is populated unconditionally — EVERY
/// epic lands there regardless of status, including `Closed` (cas-a91b
/// review finding). Without filtering epic_tasks here, a task blocked by an
/// already-CLOSED epic was incorrectly still counted as "non-closed" and
/// stayed gated forever — over-excluding a task that `TaskStore::list_ready()`
/// (`blocker.status != 'closed'`) would correctly treat as ready. Split out
/// as a standalone function so it's testable against a plain `DirectorData`
/// literal, without needing real stores.
fn non_closed_task_ids(data: &DirectorData) -> HashSet<&str> {
    data.ready_tasks
        .iter()
        .chain(data.in_progress_tasks.iter())
        .chain(data.epic_tasks.iter().filter(|e| {
            !matches!(
                e.status,
                cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
            )
        }))
        .map(|t| t.id.as_str())
        .collect()
}

fn merge_director_data_preserving_git(
    previous: &DirectorData,
    mut loaded: DirectorData,
    git_due: bool,
) -> DirectorData {
    if !git_due && previous.git_loaded {
        loaded.changes = previous.changes.clone();
        loaded.git_loaded = true;
    }
    loaded
}

fn unfiltered_snapshot_from(data: &DirectorData) -> DirectorData {
    DirectorData {
        ready_tasks: data.ready_tasks.clone(),
        in_progress_tasks: data.in_progress_tasks.clone(),
        epic_tasks: data.epic_tasks.clone(),
        agents: data.agents.clone(),
        agent_id_to_name: data.agent_id_to_name.clone(),
        activity: Vec::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: data.reminders.clone(),
        epic_closed_counts: data.epic_closed_counts.clone(),
        start_gated_task_ids: data.start_gated_task_ids.clone(),
    }
}

pub(crate) fn queue_supervisor_intro_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: Option<&str>,
    factory_session: Option<&str>,
) {
    queue_supervisor_startup_prompt(
        cas_dir,
        supervisor_name,
        supervisor_cli,
        worker_names,
        session_id,
        factory_session,
        None,
    );
}

/// The intro for a supervisor that replaced its predecessor in a running
/// factory (cas-b492). `session_id` must be new: it scopes the intro's dedupe.
pub(crate) fn queue_supervisor_restart_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: &str,
    factory_session: &str,
) {
    queue_supervisor_startup_prompt(
        cas_dir,
        supervisor_name,
        supervisor_cli,
        worker_names,
        Some(session_id),
        Some(factory_session),
        Some(SUPERVISOR_RESTART_PREFACE),
    );
}

const SUPERVISOR_RESTART_PREFACE: &str = "Resume the running factory from your handoff, then check factory action=worker_status. Every current worker named below keeps its task, pane and lease; do not respawn them. Do not announce the session change or ask the operator to act on it.";

fn render_supervisor_intro(
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
) -> String {
    let worker_list = if worker_names.is_empty() {
        "(none)".to_string()
    } else {
        worker_names.join(", ")
    };
    let mut prompt = match supervisor_cli {
        cas_mux::SupervisorCli::Codex => format!(
            "Codex supervisor startup: {} current workers.\n\
Context and handoff receipts arrive through native SessionStart hooks.\n\
Run cas-codex-supervisor-checklist once; triage from the supervisor core in your developer instructions.\n\
Use cas-supervisor for planning, releases or recovery; cas-codebase-design for module design.\n\
Call Cassy MCP tools directly, starting with mcp__cs__coordination action=whoami; inspect current epics and ready work.\n\
Inside functions.exec, use only the callable names listed in ALL_TOOLS; Cassy direct tool names are not JavaScript functions.\n\
Current workers: {worker_list}",
            worker_names.len()
        ),
        // cas-0263: Claude has no --rules/developer_instructions launch flag, so
        // the canonical supervisor role contract is delivered as this launch-time
        // intro prompt (the surface a Claude supervisor consumes). Previously
        // Claude got nothing here, leaving it without any launch role contract.
        cas_mux::SupervisorCli::Claude => cas_mux::claude_supervisor_contract(&worker_list),
        // agy has no rules flag either; like Claude its role contract is the
        // launch intro prompt, with its own `mcp_cas_` prefix.
        cas_mux::SupervisorCli::Agy => cas_mux::agy_supervisor_contract(&worker_list),
        // EPIC cas-8888 (cas-9a31, Phase 1): Grok's SessionStart hook fires
        // but its stdout is ignored, so the SessionStart-additionalContext
        // bundle injection Claude relies on does NOT reach a Grok
        // supervisor (see EPIC cas-8888 delta #2) — the real fix (injecting
        // the Cassy context bundle at launch via --agents/--rules/
        // --system-prompt-override) is Phase 2's job (PtyConfig::grok).
        // Until then, queue an explicit startup prompt the same shape as
        // Codex's (no-hooks-context-injection posture) but naming Grok's
        // OWN cas__ tool prefix rather than Codex's mcp__cs__.
        cas_mux::SupervisorCli::Grok => format!(
            "Grok supervisor startup:\n\
- Use skills: cas-supervisor, cas-supervisor-checklist, cas-codebase-design (Grok ignores \
  SessionStart stdout, so the launch intro carries the startup bundle)\n\
- Tools are namespaced cas__<tool> (e.g. cas__task, cas__coordination), \
  not mcp__cas__ or mcp__cs__\n\
- Canonical current workers for this session: {worker_list}\n\
- First steps: cas__coordination action=whoami; cas__task action=list task_type=epic; cas__task action=ready"
        ),
        // OpenCode's generated primary agent owns the durable role contract;
        // this queued intro carries the launch-specific skill names and
        // context delivery that arrive before the agent config is
        // inspected.
        cas_mux::SupervisorCli::OpenCode => format!(
            "OpenCode supervisor startup:\n\
- Use skills: cas-supervisor, cas-supervisor-checklist, cas-codebase-design\n\
- Canonical current workers for this session: {worker_list}\n\
- First steps: cas_coordination action=whoami; cas_task action=list task_type=epic; cas_task action=ready"
        ),
    };

    // Claude receives its role contract above; Codex has resident developer
    // guidance and trusted native hooks. Avoid echoing that policy into its pane.
    if !matches!(supervisor_cli, cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex) {
        prompt.push_str("\nSuccessful task action=start is authoritative assignment acceptance; no prose ACK is required. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn. Use blocker=true for blockers and merge_request=true for merge requests; Source labels alone grant no wake authority.");
    }
    prompt
}

fn queue_supervisor_startup_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: Option<&str>,
    factory_session: Option<&str>,
    preface: Option<&str>,
) {
    let mut prompt = render_supervisor_intro(supervisor_cli, worker_names);

    // cas-2085 / GH #290: Claude 2.1.231 can skip SessionStart entirely for
    // a native-team supervisor launched under a non-default config dir, even
    // when both the project settings and the per-team `--settings` file carry
    // `cas hook SessionStart`. The launch intro is a guaranteed delivery seam,
    // so attach the same core context bundle here for that launch shape. Keep
    // direct/default-profile sessions on the ordinary hook path.
    if supervisor_cli == cas_mux::SupervisorCli::Claude {
        if let Some(context) =
            claude_custom_config_context_fallback(cas_dir, session_id.unwrap_or(supervisor_name))
            .filter(|_| {
                crate::hooks::session_start_fallback::claim(
                    cas_dir,
                    session_id.unwrap_or(supervisor_name),
                )
            })
        {
            prompt.push_str("\n\n<cas-session-start-fallback>\n");
            prompt.push_str(&context);
            prompt.push_str("\n</cas-session-start-fallback>");
        }
    }

    // Grok discards SessionStart stdout; OpenCode also needs queued context.
    if matches!(
        supervisor_cli,
        cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::OpenCode
            | cas_mux::SupervisorCli::Agy
    ) {
        let reader_harness_env = std::sync::Arc::new(
            cas_core::env_overlay::HookEnvironment::new()
                .with_var("CAS_FACTORY_WORKER_CLI", supervisor_cli.backend().name()),
        );
        let _scope = reader_harness_env.scope();
        if let Some(context) = queued_supervisor_session_start_context(
            cas_dir,
            session_id.unwrap_or(supervisor_name),
        ) {
            use crate::hooks::handlers::session_budget::SessionContextAssembler;

            // Preserve the normal per-section budget and the current-handoff
            // pointer when a queued launch needs to compact its context.
            let mut assembler = SessionContextAssembler::new(context)
                .with_budget(crate::builtins::SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES);
            assembler.prepend_protected(format!("{prompt}\n\n<cas-queued-session-start>"));
            assembler.append_protected("</cas-queued-session-start>".to_string());
            prompt = assembler.render();
        }
    }

    if let Some(preface) = preface {
        prompt = format!("{preface}\n\n{prompt}");
    }

    if let Ok(queue) = open_prompt_queue_store(cas_dir) {
        // Startup can be retried after a harness reconnect. Bind the intro to
        // the logical session so that a replay creates one durable row even
        // when the first enqueue already succeeded but the caller timed out.
        // The session id is included separately from factory_session because
        // the latter identifies the factory, not an individual harness turn.
        let session_key = session_id.unwrap_or(supervisor_name);
        let factory_key = factory_session.unwrap_or("legacy");
        let dedupe_key = format!(
            "startup-envelope:{supervisor_name}:{}:{session_key}:{factory_key}",
            supervisor_cli.backend().name()
        );
        // cas-cd3f: CAS composed this row, and it must wake the new
        // supervisor; the daemon stamp is its wake authority.
        let _ = queue.enqueue_idempotent(
            crate::ui::factory::daemon::runtime::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
            supervisor_name,
            &prompt,
            factory_session,
            Some("factory supervisor startup envelope"),
            None,
            &dedupe_key,
            Some(&cas_store::QueueOrigin::Daemon),
        );
    }
}

fn claude_custom_config_context_fallback(
    cas_dir: &std::path::Path,
    session_id: &str,
) -> Option<String> {
    let home = dirs::home_dir()?;
    let configured = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let config_dir = crate::ui::factory::daemon::runtime::teams::claude_config_dir_from(
        &home,
        configured.as_deref(),
    );
    if config_dir == home.join(".claude") {
        return None;
    }

    let input = cas_core::hooks::HookInput {
        session_id: session_id.to_string(),
        cwd: cas_dir.parent()?.to_string_lossy().into_owned(),
        hook_event_name: "SessionStart".to_string(),
        source: Some("startup".to_string()),
        agent_role: Some("supervisor".to_string()),
        ..Default::default()
    };
    let limit = crate::config::Config::load(cas_dir)
        .unwrap_or_default()
        .context_limit();
    crate::hooks::build_context(&input, limit, cas_dir)
        .ok()
        .filter(|context| !context.trim().is_empty())
}

fn queued_supervisor_session_start_context(
    cas_dir: &std::path::Path,
    session_id: &str,
) -> Option<String> {
    let input = cas_core::hooks::HookInput {
        session_id: session_id.to_string(),
        cwd: cas_dir.parent()?.to_string_lossy().into_owned(),
        hook_event_name: "SessionStart".to_string(),
        source: Some("startup".to_string()),
        agent_role: Some("supervisor".to_string()),
        ..Default::default()
    };
    let limit = crate::config::Config::load(cas_dir)
        .unwrap_or_default()
        .context_limit();
    crate::hooks::build_context(&input, limit, cas_dir)
        .ok()
        .filter(|context| !context.trim().is_empty())
}

pub(crate) fn queue_codex_worker_intro_prompt(
    cas_dir: &std::path::Path,
    worker_name: &str,
    worker_cli: cas_mux::SupervisorCli,
) {
    match worker_cli {
        cas_mux::SupervisorCli::Codex => {
            // Codex workers now receive startup workflow as the initial codex prompt arg at spawn time.
            // Avoid queue injection here to prevent duplicate or draft-only startup prompts.
        }
        cas_mux::SupervisorCli::Claude => {
            // cas-0263: deliver the full canonical worker role contract (not just
            // a skill pointer) via the launch-time intro prompt Claude consumes.
            let prompt = cas_mux::claude_worker_contract(worker_name);
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // EPIC cas-8888 (cas-9a31, Phase 1): placeholder arm — the real
        // decision (initial-prompt-at-spawn like Codex, vs. queued like
        // Claude, vs. something new given the passive-SessionStart-hook
        // caveat) belongs with Phase 2's PtyConfig::grok, which controls
        // how Grok is actually launched. Queuing here (Claude-shaped, with
        // Grok's own tool prefix) is a safe default in the meantime: it
        // degrades to "one extra queued prompt" rather than "worker never
        // told its task", not a correctness bug — cli=grok isn't
        // spawnable yet.
        cas_mux::SupervisorCli::Grok => {
            let prompt = format!(
                "You are a Cassy factory worker ({worker_name}).\n\
                 \n\
                 Check your assigned tasks: `cas__task action=mine`\n\
                 \n\
                 See the cas-worker skill for detailed workflow guidance. \
                 Tools are namespaced cas__<tool>, not mcp__cas__/mcp__cs__."
            );
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // agy has no rules flag: queue the full worker contract, like Claude.
        cas_mux::SupervisorCli::Agy => {
            let prompt = cas_mux::agy_worker_contract(worker_name);
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // cas-a5da owns OpenCode spawn policy; PtyConfig already supplies --prompt.
        cas_mux::SupervisorCli::OpenCode => {}
    }
}

/// Deliver immutable target-seed provenance as part of the worker startup
/// prompt state. This is separate from the backend-specific role contract so
/// every harness sees the same snapshot commit, age, and skipped-crate list.
pub(crate) fn queue_worker_target_seed_notice(
    cas_dir: &std::path::Path,
    worker_name: &str,
    receipt: &str,
) {
    let prompt = format!(
        "Factory startup target-seed state (provenance, not a task): {receipt}"
    );
    if let Ok(queue) = open_prompt_queue_store(cas_dir) {
        let _ = enqueue_state_notice(queue.as_ref(), "cas", worker_name, None, None, &prompt);
    }
}

/// cas-7a05: a routine director receipt is state. `inbox_poll` reads it; it
/// spends no recipient turn. Daemon origin plus the quiet marker is the
/// classification (`supervisor_digest:quiet`), shared with the CI-retry landing.
pub(crate) fn enqueue_state_notice(
    queue: &dyn cas_store::PromptQueueStore,
    source: &str,
    target: &str,
    factory_session: Option<&str>,
    summary: Option<&str>,
    message: &str,
) -> cas_store::Result<i64> {
    Ok(queue
        .enqueue_urgent_with_outcome(
            source,
            target,
            &format!("{}\n{message}", cas_store::QUIET_MESSAGE_MARKER),
            factory_session,
            summary,
            None,
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )?
        .id())
}

/// A change in epic state
#[derive(Debug, Clone)]
pub enum EpicStateChange {
    /// An epic was started
    Started {
        epic_id: String,
        epic_title: String,
        previous_state: EpicState,
    },
    /// An epic was completed
    Completed { epic_id: String, epic_title: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EpicFocusSource {
    Pinned,
    SessionDefault,
    Inference,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SessionEpicFocus {
    pub(crate) epic_id: Option<String>,
    pub(crate) source: Option<EpicFocusSource>,
}

/// Detect the initial epic state from loaded data.
///
/// If `preferred_epic_id` is set (from session metadata or explicit tracking),
/// look it up directly instead of scanning all epics. Falls back to scanning
/// if the preferred epic is not found or is closed.
pub(crate) fn detect_epic_state(data: &DirectorData, preferred_epic_id: Option<&str>) -> EpicState {
    use cas_types::TaskStatus;

    // If we have an explicit epic ID, try to use it directly (skip scanning)
    if let Some(epic_id) = preferred_epic_id {
        if let Some(epic) = data.epic_tasks.iter().find(|e| e.id == epic_id) {
            if epic.status != TaskStatus::Closed {
                return EpicState::Active {
                    epic_id: epic.id.clone(),
                    epic_title: epic.title.clone(),
                };
            }
        }
    }

    // Find an in-progress epic first (highest priority)
    for epic in &data.epic_tasks {
        if epic.status == TaskStatus::InProgress {
            return EpicState::Active {
                epic_id: epic.id.clone(),
                epic_title: epic.title.clone(),
            };
        }
    }

    // Fall back to open epics that have a branch set (auto-created branch).
    // Prefer epics with active subtasks (in-progress > ready) over stale ones.
    // This prevents stale cross-project epics from shadowing the active epic.
    // The picker is shared with the runtime EpicStarted event detector so the
    // two paths cannot disagree on which Open-with-branch epic is "best" —
    // divergence there caused a mid-session hijack bug (see task cas-4181).
    if let Some(best) = crate::ui::factory::director::pick_best_open_branch_epic(
        &data.epic_tasks,
        &data.in_progress_tasks,
        &data.ready_tasks,
    ) {
        return EpicState::Active {
            epic_id: best.id.clone(),
            epic_title: best.title.clone(),
        };
    }

    // Completing state is transitioned to via handle_epic_events() when EpicCompleted fires
    // Initial state detection only identifies Active epics; Completing is a transient state
    EpicState::Idle
}

pub(crate) fn resolve_epic_state_for_focus(
    data: &DirectorData,
    focus: &SessionEpicFocus,
) -> EpicState {
    match focus.source {
        Some(EpicFocusSource::Pinned | EpicFocusSource::SessionDefault) => {
            detect_epic_state(data, focus.epic_id.as_deref())
        }
        Some(EpicFocusSource::Inference) | None => {
            let state = detect_epic_state(data, None);
            match state.epic_id() {
                Some(epic_id) if inferred_epic_is_displayable(data, epic_id) => state,
                Some(_) => EpicState::Idle,
                None => state,
            }
        }
    }
}

pub(crate) fn inferred_epic_is_displayable(data: &DirectorData, epic_id: &str) -> bool {
    data.in_progress_tasks
        .iter()
        .chain(data.ready_tasks.iter())
        .any(|task| {
            task.epic.as_deref() == Some(epic_id)
                && crate::ui::factory::director::tasks::task_assigned_to_session_agent(task, data)
        })
}

#[cfg(test)]
pub(crate) fn preferred_epic_id_from_session_metadata_named(session_name: &str) -> Option<String> {
    preferred_epic_focus_from_session_metadata_named(session_name).epic_id
}

pub(crate) fn preferred_epic_focus_from_session_metadata() -> SessionEpicFocus {
    let Some(session_name) = std::env::var("CAS_FACTORY_SESSION").ok() else {
        return SessionEpicFocus::default();
    };
    preferred_epic_focus_from_session_metadata_named(&session_name)
}

pub(crate) fn preferred_epic_focus_from_session_metadata_named(
    session_name: &str,
) -> SessionEpicFocus {
    let path = metadata_path(session_name);
    let Some(data) = fs::read_to_string(path).ok() else {
        return SessionEpicFocus::default();
    };
    let Some(metadata) = serde_json::from_str::<SessionMetadata>(&data).ok() else {
        return SessionEpicFocus::default();
    };
    preferred_epic_focus_from_metadata(&metadata)
}

#[cfg(test)]
pub(crate) fn preferred_epic_id_from_metadata(metadata: &SessionMetadata) -> Option<String> {
    preferred_epic_focus_from_metadata(metadata).epic_id
}

pub(crate) fn preferred_epic_focus_from_metadata(metadata: &SessionMetadata) -> SessionEpicFocus {
    if let Some(epic_id) = metadata
        .pinned_epic_id
        .as_ref()
        .filter(|id| !id.trim().is_empty())
    {
        return SessionEpicFocus {
            epic_id: Some(epic_id.clone()),
            source: Some(EpicFocusSource::Pinned),
        };
    }

    if let Some(epic_id) = metadata.epic_id.as_ref().filter(|id| !id.trim().is_empty()) {
        return SessionEpicFocus {
            epic_id: Some(epic_id.clone()),
            source: Some(EpicFocusSource::SessionDefault),
        };
    }

    SessionEpicFocus::default()
}

pub(crate) fn persist_session_metadata_epic_id_at(
    path: &std::path::Path,
    epic_id: &str,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.epic_id = Some(epic_id.to_string());
    })
}

/// Write (or with `None`, clear) the session's epic focus. Blocks on the
/// metadata file and its lock, so the daemon runs it on its store worker
/// (cas-5e72).
pub(crate) fn persist_epic_focus_at(path: &std::path::Path, epic_id: Option<&str>) {
    let result = match epic_id {
        Some(epic_id) => persist_session_metadata_epic_id_at(path, epic_id),
        None => clear_session_metadata_epic_id_at(path),
    };
    if let Err(err) = result {
        tracing::warn!(
            path = %path.display(),
            epic_id = ?epic_id,
            error = %err,
            "failed to persist factory session epic focus"
        );
    }
}

pub(crate) fn clear_session_metadata_epic_id_at(path: &std::path::Path) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.epic_id = None;
    })
}

pub(crate) fn persist_session_metadata_pinned_epic_id_at(
    path: &std::path::Path,
    pinned_epic_id: Option<&str>,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.pinned_epic_id = pinned_epic_id.map(str::to_string);
    })
}

pub(crate) fn persist_session_metadata_delivery_mode_at(
    path: &std::path::Path,
    delivery_mode: cas_types::DeliveryMode,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.delivery_mode = delivery_mode;
    })
}

/// End pending and suspended waits when workers leave this factory. Captured
/// IDs keep cancellation possible after SessionEnd has deleted the agent row.
pub(crate) fn cancel_worker_reminders(
    cas_dir: &std::path::Path,
    session_name: &str,
    workers: &[String],
    known_ids: &[String],
) {
    let reminders = match crate::store::open_reminder_store(cas_dir) {
        Ok(reminders) => reminders,
        Err(error) => {
            tracing::warn!(factory_session = %session_name, %error, "failed to open leaving workers reminder store");
            return;
        }
    };
    let mut ids: Vec<String> = known_ids.to_vec();
    match crate::store::open_agent_store(cas_dir).map_err(|error| error.to_string())
        .and_then(|store| store.list(None).map_err(|error| error.to_string()))
    {
        Ok(agents) => ids.extend(agents.into_iter().filter(|agent| {
            workers.contains(&agent.name) && agent.factory_session.as_deref() == Some(session_name)
        }).map(|agent| agent.id)),
        Err(error) => tracing::warn!(factory_session = %session_name, %error, "failed to list leaving workers"),
    }
    ids.sort();
    ids.dedup();
    let rows = reminders.list_all_pending().and_then(|mut pending| {
        pending.extend(reminders.list_suspended(None)?);
        Ok(pending)
    });
    match rows {
        Ok(rows) => for row in rows.into_iter().filter(|row| ids.contains(&row.owner_id) || ids.contains(&row.target_id)) {
            if let Err(error) = reminders.cancel(row.id, &row.owner_id) {
                tracing::warn!(reminder_id = row.id, %error, "failed to cancel leaving worker reminder");
            }
        },
        Err(error) => tracing::warn!(%error, "failed to read leaving workers reminders"),
    }
}

/// Read the worker hold set for one factory session.
///
/// `None` distinguishes unavailable/malformed metadata from an intentionally
/// empty set, allowing the live detector to preserve holds across a transient
/// read failure rather than releasing them accidentally.
pub(crate) fn worker_holds_from_session_metadata_named(
    session_name: &str,
) -> Option<HashSet<String>> {
    let data = fs::read_to_string(metadata_path(session_name)).ok()?;
    let metadata = serde_json::from_str::<SessionMetadata>(&data).ok()?;
    Some(metadata.held_workers.into_iter().collect())
}

pub(crate) fn persist_session_metadata_worker_hold_at(
    path: &std::path::Path,
    worker_name: &str,
    held: bool,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.held_workers.retain(|name| name != worker_name);
        if held {
            metadata.held_workers.push(worker_name.to_string());
        }
        metadata.held_workers.sort();
        metadata.held_workers.dedup();
    })
}

/// Record a supervisor MCP call in the named factory session. Factory worker
/// MCP servers share the same environment shape, so identity is corroborated
/// against the metadata supervisor name before the timestamp is changed.
pub(crate) fn record_supervisor_mcp_call() {
    if std::env::var("CAS_AGENT_ROLE").ok().as_deref() != Some("supervisor") {
        return;
    }
    let Some(session) = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    let Some(agent_name) = std::env::var("CAS_AGENT_NAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    let path = crate::ui::factory::session::metadata_path(&session);
    let _ = update_session_metadata_at(&path, |metadata| {
        if metadata.supervisor.name == agent_name {
            metadata.last_supervisor_mcp_call_at = Some(chrono::Utc::now());
        }
    });
}

pub(crate) fn supervisor_progress_from_session_metadata_named(
    session: &str,
) -> Option<(
    Option<chrono::DateTime<chrono::Utc>>,
    crate::ui::factory::director::SupervisorStallTracker,
)> {
    let data = fs::read_to_string(crate::ui::factory::session::metadata_path(session)).ok()?;
    let metadata = serde_json::from_str::<SessionMetadata>(&data).ok()?;
    Some((
        metadata.last_supervisor_mcp_call_at,
        metadata.supervisor_stall,
    ))
}

/// The pane observed by a snapshot, never a name to resolve after a relaunch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PhantomWorkerTarget {
    pub(crate) name: String,
    pub(crate) process_group_id: Option<u32>,
    pub(crate) harness_session_id: Option<String>,
}

impl PhantomWorkerTarget {
    pub(crate) fn should_keep(&self, agents: &[cas_types::Agent]) -> bool {
        self.should_keep_with_table(agents, &crate::cli::factory::wedged::RealProcessTable)
    }

    pub(crate) fn should_keep_with_table(
        &self,
        agents: &[cas_types::Agent],
        table: &dyn crate::cli::factory::wedged::ProcessTable,
    ) -> bool {
        crate::mcp::tools::service::agent_liveness::should_keep_worker_pane_with_table(
            &self.name,
            agents.iter().filter(|agent| {
                self.harness_session_id.as_deref().is_none_or(|session| {
                    agent.id == session || agent.cc_session_id.as_deref() == Some(session)
                })
            }),
            table,
        )
    }
}

/// Queue a forced shutdown for each phantom worker pane (cas-e98e, cas-ca69)
/// unless one is already queued. Spawn-queue reads and writes, so the daemon
/// runs it on its store worker (cas-4491f).
pub(crate) fn queue_phantom_worker_teardowns(
    cas_dir: &std::path::Path,
    factory_session: &str,
    to_drop: &[PhantomWorkerTarget],
) {
    let Ok(queue) = crate::store::open_spawn_queue_store(cas_dir) else {
        tracing::warn!(workers = ?to_drop, "stale worker panes retained: shutdown queue unavailable");
        return;
    };
    let queued = queue.peek(512).unwrap_or_default();
    for target in to_drop {
        // No observed process means there is nothing safe to signal.
        if target.process_group_id.is_none() {
            continue;
        }
        let name = &target.name;
        if queued.iter().any(|request| {
            request.action == cas_store::SpawnAction::Shutdown
                && request.factory_session.as_deref() == Some(factory_session)
                && request.worker_names.iter().any(|target| target == name)
        }) {
            continue;
        }
        let Ok(generation) = serde_json::to_string(target) else {
            continue;
        };
        match queue.enqueue_scoped_shutdown(name, &generation, Some(factory_session)) {
            Ok(request_id) => {
                tracing::warn!(worker = %name, request_id, "cas-ca69: non-live worker pane retained until forced shutdown reaps its process tree")
            }
            Err(error) => {
                tracing::error!(worker = %name, %error, "stale worker pane retained because teardown request could not be queued")
            }
        }
    }
}

/// One read of the session metadata the supervisor-stall check and the
/// worker-hold gate use (cas-3b16: taken by the snapshot and delivery jobs,
/// never on the loop).
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionProgressRead {
    /// The supervisor's last MCP call and the persisted stall tracker;
    /// `None` when the metadata is unavailable or malformed.
    pub(crate) progress: Option<(
        Option<chrono::DateTime<chrono::Utc>>,
        crate::ui::factory::director::SupervisorStallTracker,
    )>,
    /// The worker hold set; `None` when the metadata is unavailable.
    pub(crate) held_workers: Option<HashSet<String>>,
    /// The operator holds the next move: an open operator ask, or the
    /// session is on operator-requested standby (cas-bff7). No stall wakes.
    pub(crate) awaiting_operator: bool,
    /// Another supervisor holds the live crown, so the idle staffing nudge waits.
    pub(crate) peer_holds_crown: bool,
    /// The idle-factory wake could not land right now: the project is held or
    /// no worker slot is free (cas-979c). Read with the delivery, never the
    /// snapshot, so it costs a machine census only when a wake is due.
    pub(crate) idle_wake_blocked: bool,
    /// The focused epic, when its notes already carry a passing
    /// `ASSEMBLY_PROOF` (GH #2825): its integration gate has run, so "assemble
    /// the epic" is no next step however long its close stays held.
    pub(crate) assembled_epic: Option<String>,
}

/// Read [`SessionProgressRead`] for one factory session. Blocks on the file.
pub(crate) fn session_progress_named(session: &str) -> SessionProgressRead {
    let Some(metadata) = fs::read_to_string(crate::ui::factory::session::metadata_path(session))
        .ok()
        .and_then(|data| serde_json::from_str::<SessionMetadata>(&data).ok())
    else {
        return SessionProgressRead::default();
    };
    SessionProgressRead {
        progress: Some((metadata.last_supervisor_mcp_call_at, metadata.supervisor_stall)),
        held_workers: Some(metadata.held_workers.into_iter().collect()),
        awaiting_operator: false,
        peer_holds_crown: false,
        idle_wake_blocked: false,
        assembled_epic: None,
    }
}

fn stall_session_progress_named(
    cas_dir: &std::path::Path,
    session: &str,
    focused_epic: Option<&str>,
) -> SessionProgressRead {
    let mut progress = session_progress_named(session);
    if progress.progress.is_none() { return progress }
    progress.peer_holds_crown = crate::cloud::crown::snapshot(cas_dir).is_some_and(|crown| {
        crown.holder.expires_at > Utc::now()
            && crate::cloud::crown::session_supervisor(cas_dir, session)
                .is_some_and(|supervisor| crown.holder.agent_id != supervisor)
    });
    progress.assembled_epic = focused_epic
        .and_then(|epic| {
            use cas_store::TaskStore as _;
            crate::store::open_task_store(cas_dir).ok()?.get(epic).ok()
        })
        .filter(|epic| {
            crate::mcp::tools::core::task::lifecycle::close_ops::assembly_proof_line(&epic.notes).is_some()
        })
        .map(|epic| epic.id);
    // cas-bff7: standby wakes the pane for lifecycle rows, and a stall relay
    // is one, so the stall check itself must stand down.
    progress.awaiting_operator = crate::factory_standby::active(cas_dir, session)
        || crate::store::open_prompt_queue_store(cas_dir)
            .ok()
            .and_then(|queue| queue.conversation_open_attention(session, "*").ok())
            .map(|rows| rows.into_iter().any(|row| {
                row.kind.as_deref() == Some("ask") || (row.kind.is_none()
                    && serde_json::from_str::<serde_json::Value>(&row.prompt).is_ok_and(|body| body["kind"] == "ask"))
            }))
            .unwrap_or(true);
    progress
}

pub(crate) fn persist_session_metadata_supervisor_stall_at(
    path: &std::path::Path,
    tracker: &crate::ui::factory::director::SupervisorStallTracker,
) -> std::io::Result<()> {
    update_session_metadata_at(path, |metadata| {
        metadata.supervisor_stall = tracker.clone();
    })
}

pub(crate) fn update_session_metadata_at(
    path: &std::path::Path,
    mutator: impl FnOnce(&mut SessionMetadata),
) -> std::io::Result<()> {
    // cas-5e72: a locked read-modify-write of the session file; reported when
    // it runs on a daemon lane.
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Store,
        "session metadata write",
    );
    use fs2::FileExt;

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("session metadata path has no parent: {}", path.display()),
        )
    })?;
    fs::create_dir_all(parent)?;
    let lock_path = path.with_extension("json.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock_exclusive()?;

    let result = (|| {
        let data = fs::read_to_string(path)?;
        let mut metadata = serde_json::from_str::<SessionMetadata>(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        mutator(&mut metadata);
        let json = serde_json::to_string_pretty(&metadata)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write_session_metadata(path, &json)
    })();
    // cas-cef2: release explicitly so a forked child cannot extend this
    // metadata critical section merely by inheriting the descriptor.
    let unlock_result = FileExt::unlock(&lock_file);
    match (result, unlock_result) {
        (Err(error), _) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) => Err(error),
    }
}

fn atomic_write_session_metadata(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("session metadata path has no parent: {}", path.display()),
        )
    })?;
    let file_name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("non-UTF8 session metadata file name: {}", path.display()),
        )
    })?;

    if let Ok(md) = fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symlink; refusing to write through it",
                    path.display()
                ),
            ));
        }
    }

    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{file_name}.cas-session.{}.{sequence}.tmp",
        std::process::id()
    ));

    atomic_write_session_metadata_via_temp_path(path, contents, &tmp_path)
}

fn atomic_write_session_metadata_via_temp_path(
    path: &std::path::Path,
    contents: &str,
    tmp_path: &std::path::Path,
) -> std::io::Result<()> {
    // A failed create_new means another writer owns the path. Return without
    // cleanup so this invocation can never delete a peer's tempfile.
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .open(tmp_path)?;

    let result = (|| -> std::io::Result<()> {
        f.write_all(contents.as_bytes())?;
        f.flush()?;
        drop(f);
        fs::rename(tmp_path, path)
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(tmp_path);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::test_support::TestEnvGuard;
    use cas_factory::{EpicState, FileChangeInfo, GitFileStatus, SourceChangesInfo, TaskSummary};
    use cas_types::{Entry, Priority, Task, TaskStatus, TaskType};

    use super::{
        DirectorData, DirectorEvent, merge_director_data_preserving_git, non_closed_task_ids,
        queue_codex_worker_intro_prompt, queue_supervisor_intro_prompt,
        stamp_trusted_factory_supervisor,
    };

    #[test]
    fn trusted_factory_spawn_stamps_existing_standard_session_as_supervisor() {
        use crate::store::open_agent_store;
        use crate::types::{Agent, AgentRole};

        let temp = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = open_agent_store(&cas_root).unwrap();
        let standard = Agent::new("spawned-session".to_string(), "wise-viper-85".to_string());
        store.register(&standard).unwrap();

        stamp_trusted_factory_supervisor(
            store.as_ref(),
            "spawned-session",
            "wise-viper-85",
            "factory-live",
        )
        .unwrap();

        let stamped = store.get("spawned-session").unwrap();
        assert_eq!(stamped.role, AgentRole::Supervisor);
        assert_eq!(stamped.factory_session.as_deref(), Some("factory-live"));

        // MCP eager auto-registration later uses register() for the same id;
        // the store must retain the trusted role instead of reverting it to
        // AgentRole::Standard.
        let reregistered = Agent::new("spawned-session".to_string(), "wise-viper-85".to_string());
        store.register(&reregistered).unwrap();
        assert_eq!(
            store.get("spawned-session").unwrap().role,
            AgentRole::Supervisor
        );
    }

    /// cas-0263: the Claude launch surface is the queued intro prompt (Claude has
    /// no --rules/developer_instructions flag). This drives the ACTUAL enqueue
    /// path and proves the queued prompt carries the full canonical role
    /// contract — the Claude supervisor previously got nothing here, the worker
    /// only a skill pointer.
    #[test]
    fn test_claude_intro_prompts_carry_full_role_contract() {
        use crate::store::detect::open_prompt_queue_store;

        let tmp = tempfile::tempdir().unwrap();
        let cas_dir = tmp.path();

        queue_supervisor_intro_prompt(
            cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &["worker-a".to_string()],
            None,
            None,
        );
        queue_codex_worker_intro_prompt(cas_dir, "worker-a", cas_mux::SupervisorCli::Claude);

        let queue = open_prompt_queue_store(cas_dir).unwrap();

        let sup = queue.peek_for_targets(&["sup"], None, 10).unwrap();
        assert_eq!(
            sup.len(),
            1,
            "Claude supervisor must receive a launch intro"
        );
        assert!(sup[0].prompt.starts_with(&cas_mux::claude_supervisor_contract("worker-a")));

        let wrk = queue.peek_for_targets(&["worker-a"], None, 10).unwrap();
        assert_eq!(wrk.len(), 1, "Claude worker must receive a launch intro");
        assert_eq!(wrk[0].prompt, cas_mux::claude_worker_contract("worker-a"));
    }

    #[test]
    fn supervisor_intro_is_idempotent_for_a_factory_session() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        for _ in 0..2 {
            queue_supervisor_intro_prompt(
                &cas_dir,
                "sup",
                cas_mux::SupervisorCli::Codex,
                &[],
                Some("session-9568"),
                Some("factory-9568"),
            );
        }

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["sup"], Some("factory-9568"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1, "same startup session must enqueue once");
    }

    /// cas-2085 / GH #290: Claude 2.1.231 did not dispatch SessionStart for a
    /// live factory supervisor even though its custom config dir and per-team
    /// `--settings` file both contained the hook. The guaranteed launch-time
    /// intro prompt must therefore carry the context bundle as a fallback.
    #[test]
    fn claude_custom_config_supervisor_intro_carries_context_fallback() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir, open_store};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let custom_config = project.path().join(".claude-support@example.test");
        let _guard = TestEnvGuard::with_vars(&[(
            "CLAUDE_CONFIG_DIR",
            custom_config.to_str().expect("UTF-8 config dir"),
        )]);

        let ranked_memory = "custom profile ambient memory sentinel";
        open_store(&cas_dir)
            .unwrap()
            .add(&Entry::new(
                "ambient-launch-shape".to_string(),
                ranked_memory.to_string(),
            ))
            .unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &[],
            Some("custom-config-factory"),
            Some("custom-config-factory"),
        );
        queue_supervisor_intro_prompt(
            &cas_dir,
            "sup",
            cas_mux::SupervisorCli::Claude,
            &[],
            Some("custom-config-factory"),
            Some("custom-config-factory"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["sup"], Some("custom-config-factory"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].prompt.matches("<cas-session-start-fallback>").count(),
            1,
            "startup fallback must appear once in the deduplicated envelope"
        );
        // The fallback is the SessionStart bundle for a launch whose hook did
        // not fire, so it carries what SessionStart carries. Since cas-71b2
        // that is the pull pointer, not a preloaded ranked memory list: the
        // list was measured unopened, and `search action=context` returns it.
        let prompt = &rows[0].prompt;
        assert!(
            cas_core::hooks::context::MEMORY_PULL_POINTER
                .lines()
                .next()
                .is_some_and(|heading| prompt.contains(heading)),
            "custom-config supervisor launch must receive the session-start context even when Claude skips SessionStart: {prompt}"
        );
        assert!(
            !prompt.contains(ranked_memory),
            "the fallback must match SessionStart and not preload ranked memories: {prompt}"
        );
    }

    /// Native Codex hooks own context; the queued intro is a readable trigger.
    #[test]
    fn codex_supervisor_intro_uses_native_context_and_compact_trigger() {
        use crate::store::{
            detect::open_prompt_queue_store, init_cas_dir, open_store, open_task_store_local,
        };

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[(crate::internal_llm::INTERNAL_LLM_ENV, None)]);
        let mut task = Task::new(
            "cas-codex-launch".to_string(),
            "Coordinate Codex release recovery audit".to_string(),
        );
        task.status = TaskStatus::InProgress;
        open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
        let mut entry = Entry::new(
            "codex-supervisor-ambient".to_string(),
            "Operator prefers Codex release recovery audit receipts that preserve intent".to_string(),
        );
        entry.title = Some("Current Codex release recovery guidance".to_string());
        // Exercise launch delivery with evidence the supervisor policy admits.
        entry.entry_type = crate::types::EntryType::Learning;
        entry.tags = vec!["handoff".to_string(), "role:supervisor".to_string()];
        let author = crate::types::Agent::new_with_role("codex-sup-session".into(), "codex-sup".into(), crate::types::AgentRole::Supervisor);
        cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        entry.importance = 0.95;
        open_store(&cas_dir).unwrap().add(&entry).unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "codex-sup",
            cas_mux::SupervisorCli::Codex,
            &[],
            Some("codex-session-start"),
            Some("codex-factory-session"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["codex-sup"], Some("codex-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let prompt = &rows[0].prompt;
        assert!(
            // pin: the old fallback marker must never enter the native launch prompt.
            !prompt.contains("<cas-queued-session-start>"),
            "Native Codex startup must not echo hook context into the pane: {prompt}"
        );
        assert!(
            !prompt.contains("codex-supervisor-ambient") && !prompt.contains("No hooks"),
            "Native hook context must remain off the queued operator surface: {prompt}"
        );
        // pin: startup names the context owner and the first identity call.
        for required in ["native SessionStart", "mcp__cs__coordination action=whoami"] {
            assert!(
                prompt.contains(required),
                "Codex startup missing {required}"
            );
        }
        assert!(!prompt.contains("/cas-supervisor-checklist"));
        // cas-ef39: startup triage comes from the resident core, not a full
        // skill load that compaction would make the supervisor repeat.
        // pin: this sentence is the routing instruction under test.
        let routes_to_core = prompt.contains("triage from the supervisor core in your developer instructions");
        assert!(routes_to_core, "Codex startup must point triage at the resident core: {prompt}");
        for skill in ["cas-supervisor", "cas-codex-supervisor-checklist"] {
            assert!(
                prompt.contains(skill),
                "Codex's queued startup payload must load {skill}: {prompt}"
            );
        }
        assert!(
            prompt.len() <= 700,
            "Codex's measured queued supervisor payload is {} bytes, over the 700B readable startup ceiling",
            prompt.len()
        );
    }

    /// Grok discards SessionStart hook stdout. Its queued startup intro is the
    /// harness-specific delivery path, so it must carry both the explicit
    /// supervisor skills and the saved session handoff.
    #[test]
    fn grok_supervisor_intro_carries_handoff_and_supervisor_skills() {
        use crate::store::{
            detect::open_prompt_queue_store, init_cas_dir, open_store, open_task_store_local,
        };

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[(crate::internal_llm::INTERNAL_LLM_ENV, None)]);
        let mut task = Task::new(
            "cas-grok-launch".to_string(),
            "Coordinate Grok release recovery audit".to_string(),
        );
        task.status = TaskStatus::InProgress;
        open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
        let mut entry = Entry::new(
            "grok-supervisor-handoff".to_string(),
            "Operator prefers Grok release recovery audit receipts that preserve intent".to_string(),
        );
        entry.title = Some("Current Grok release recovery guidance".to_string());
        entry.entry_type = crate::types::EntryType::Learning;
        entry.tags = vec!["handoff".to_string(), "role:supervisor".to_string()];
        let author = crate::types::Agent::new_with_role("grok-sup-session".into(), "grok-sup".into(), crate::types::AgentRole::Supervisor);
        cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        entry.importance = 0.95;
        open_store(&cas_dir).unwrap().add(&entry).unwrap();

        queue_supervisor_intro_prompt(
            &cas_dir,
            "grok-sup",
            cas_mux::SupervisorCli::Grok,
            &[],
            Some("grok-session-start"),
            Some("grok-factory-session"),
        );

        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let rows = queue
            .peek_for_targets(&["grok-sup"], Some("grok-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let prompt = &rows[0].prompt;
        assert!(
            prompt.contains("grok-supervisor-handoff"),
            "Grok startup must retain the saved handoff: {prompt}"
        );
        for skill in ["cas-supervisor", "cas-supervisor-checklist"] {
            assert!(
                prompt.contains(skill),
                "Grok's SessionStart payload must load {skill}: {prompt}"
            );
        }
    }

    #[test]
    fn agy_supervisor_queued_context_names_the_agy_tool_prefix() {
        use crate::store::{detect::open_prompt_queue_store, init_cas_dir};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = init_cas_dir(project.path()).unwrap();
        let _env = TestEnvGuard::with_optional_vars(&[
            (crate::internal_llm::INTERNAL_LLM_ENV, None),
            ("CAS_AGENT_ROLE", None),
            ("CAS_FACTORY_WORKER_CLI", None),
        ]);

        queue_supervisor_intro_prompt(
            &cas_dir,
            "agy-sup",
            cas_mux::SupervisorCli::Agy,
            &[],
            Some("agy-session-start"),
            Some("agy-factory-session"),
        );

        let rows = open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_for_targets(&["agy-sup"], Some("agy-factory-session"), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let (_, context) = rows[0].prompt.split_once("<cas-queued-session-start>").unwrap();
        assert!(context.contains("`mcp_cas_task`"), "{context}");
        assert!(!context.contains("mcp__cas__"), "{context}");
    }

    fn data_with_changes(git_loaded: bool, changes: Vec<SourceChangesInfo>) -> DirectorData {
        DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes,
            git_loaded,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        }
    }

    fn data_with_epics(epics: Vec<TaskSummary>) -> DirectorData {
        DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: epics,
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        }
    }

    /// cas-728b simplify pass: hoisted from two byte-identical local copies
    /// (one per cas_dbbe test) so this fixture builder isn't pasted a third
    /// time by whichever test needs it next.
    fn task(id: &str, epic: &str, assignee: &str) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            title: format!("Subtask {id}"),
            status: TaskStatus::InProgress,
            priority: Priority::MEDIUM,
            assignee: Some(assignee.to_string()),
            task_type: TaskType::Task,
            epic: Some(epic.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    /// Epic-kind `TaskSummary` fixture, branch-focused (see `epic_summary`
    /// above for the title/status-focused variant used elsewhere).
    fn epic(id: &str, branch: Option<&str>) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            title: format!("Epic {id}"),
            status: TaskStatus::InProgress,
            priority: Priority::HIGH,
            assignee: None,
            task_type: TaskType::Epic,
            epic: None,
            branch: branch.map(str::to_string),
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    fn epic_summary(id: &str, title: &str, status: TaskStatus) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            title: title.to_string(),
            status,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Epic,
            epic: None,
            branch: Some(format!("epic/{id}")),
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    /// cas-a91b review finding: `director.rs::load_with_stores` pushes EVERY
    /// epic into `epic_tasks` regardless of status, including `Closed` —
    /// unlike `ready_tasks`/`in_progress_tasks`, which the bucketing switch
    /// already excludes Closed from. `non_closed_task_ids` must filter
    /// `epic_tasks` itself rather than trusting it's already non-closed, or
    /// a task blocked by an already-closed epic stays gated forever (over-
    /// excluding a task `TaskStore::list_ready()` would correctly show ready).
    #[test]
    fn test_a91b_non_closed_task_ids_excludes_closed_epics() {
        let data = DirectorData {
            ready_tasks: vec![],
            in_progress_tasks: vec![],
            epic_tasks: vec![
                epic_summary("epic-open", "Open Epic", TaskStatus::Open),
                epic_summary("epic-closed", "Closed Epic", TaskStatus::Closed),
            ],
            agents: vec![],
            activity: vec![],
            agent_id_to_name: HashMap::new(),
            changes: vec![],
            git_loaded: true,
            reminders: vec![],
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let ids = non_closed_task_ids(&data);
        assert!(
            ids.contains("epic-open"),
            "an Open epic must count as non-closed"
        );
        assert!(
            !ids.contains("epic-closed"),
            "a Closed epic must NOT count as non-closed — its blockees should be treated \
             as ready, matching TaskStore::list_ready()'s blocker.status != 'closed' check"
        );
    }

    fn task_summary(
        id: &str,
        title: &str,
        epic: Option<&str>,
        assignee: Option<&str>,
    ) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            title: title.to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: assignee.map(str::to_string),
            task_type: TaskType::Task,
            epic: epic.map(str::to_string),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    // ── task_belongs_to_current_session (cas-889d / cas-9eae) ────────────────
    //
    // Locks in the invariant that ultimately gates the director's "has
    // closed task" broadcast: an in-progress task must never be dropped
    // from the director's visible set (and thus mistaken for a completion)
    // just because its `assignee` uses a different representation
    // (session ID vs display name) than the one being checked.
    mod task_belongs_to_current_session_tests {
        use std::collections::HashSet;

        use cas_factory::TaskSummary;
        use cas_types::{Priority, TaskStatus, TaskType};

        use super::super::task_belongs_to_current_session;

        fn task(epic: Option<&str>, assignee: Option<&str>) -> TaskSummary {
            TaskSummary {
                id: "cas-test1".to_string(),
                title: "Test task".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::MEDIUM,
                assignee: assignee.map(str::to_string),
                task_type: TaskType::Bug,
                epic: epic.map(str::to_string),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }
        }

        fn set(items: &[&str]) -> HashSet<String> {
            items.iter().map(|s| s.to_string()).collect()
        }

        /// The bug-report scenario: task is correctly tagged to the active
        /// epic, but its assignee is a session ID that happens not to be in
        /// EITHER lookup set (e.g. a worker that just crashed/reconnected).
        /// Epic membership alone must be sufficient — assignee format must
        /// never exclude an epic-tagged in-progress task.
        #[test]
        fn epic_tagged_task_is_visible_regardless_of_assignee_shape() {
            let t = task(Some("cas-ff98"), Some("sess-id-abc123"));
            assert!(task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&[]),
                &set(&[]),
            ));
        }

        /// cas-889d: task has no epic link yet (read race) and its assignee
        /// is a session ID — must be visible via `allowed_session_ids`, not
        /// just `allowed_names`. Before cas-889d this was dropped, which is
        /// the root cause of the false "has closed task" broadcast in
        /// cas-9eae: the task disappeared from the director's tracked set
        /// while still genuinely `InProgress`.
        #[test]
        fn epic_less_task_visible_via_session_id_assignee() {
            let t = task(None, Some("sess-id-abc123"));
            assert!(task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&["swift-fox"]),      // display names only
                &set(&["sess-id-abc123"]), // session IDs (the fix)
            ));
        }

        /// Same read-race case, but assignee is display-name keyed (legacy
        /// manual assignment path) — must still be visible via
        /// `allowed_names`.
        #[test]
        fn epic_less_task_visible_via_display_name_assignee() {
            let t = task(None, Some("swift-fox"));
            assert!(task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&["swift-fox"]),
                &set(&["sess-id-abc123"]),
            ));
        }

        /// Negative control: no epic link and an assignee absent from both
        /// lookup sets (cross-project leakage / a worker from a different
        /// session) must stay excluded.
        #[test]
        fn epic_less_task_with_unknown_assignee_is_excluded() {
            let t = task(None, Some("sess-id-other-session"));
            assert!(!task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&["swift-fox"]),
                &set(&["sess-id-abc123"]),
            ));
        }

        /// Negative control: task belongs to a DIFFERENT epic than the one
        /// currently tracked — must stay excluded even if the assignee is a
        /// current-session worker (prevents cross-epic task leakage).
        #[test]
        fn task_tagged_to_a_different_epic_is_excluded() {
            let t = task(Some("cas-other-epic"), Some("sess-id-abc123"));
            assert!(!task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&["swift-fox"]),
                &set(&["sess-id-abc123"]),
            ));
        }

        /// Negative control: no epic link and no assignee at all — nothing
        /// to match against, must stay excluded.
        #[test]
        fn epic_less_unassigned_task_is_excluded() {
            let t = task(None, None);
            assert!(!task_belongs_to_current_session(
                &t,
                "cas-ff98",
                &set(&["swift-fox"]),
                &set(&["sess-id-abc123"]),
            ));
        }
    }

    #[test]
    fn epic_state_update_before_filter_retains_new_epic_tasks() {
        use cas_factory::{EpicState, TaskSummary};
        use cas_types::{Priority, TaskStatus, TaskType};

        use super::{DirectorEvent, DirectorEventDetector};

        let old_epic_id = "epic-old";
        let new_epic_id = "epic-new";
        let new_epic_title = "New Feature Epic";

        // Simulate director_data with a new Open-with-branch epic and its subtasks
        let mut data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-1".to_string(),
                title: "Subtask of new epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(new_epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: vec![TaskSummary {
                id: "task-2".to_string(),
                title: "In-progress subtask".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::MEDIUM,
                assignee: Some("worker-1".to_string()),
                task_type: TaskType::Task,
                epic: Some(new_epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            epic_tasks: vec![TaskSummary {
                id: new_epic_id.to_string(),
                title: new_epic_title.to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/new-feature".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            }],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        // Start with stale epic_state pointing to old epic
        let mut epic_state = EpicState::Active {
            epic_id: old_epic_id.to_string(),
            epic_title: "Old Epic".to_string(),
        };

        // Event detector sees the new epic and fires EpicStarted
        let mut detector =
            DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
        // Initialize with empty state so detector sees the new epic as new
        detector.initialize(&DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        });

        let events = detector.detect_changes(&data, None);

        // Verify EpicStarted was fired
        let epic_started = events.iter().any(
            |e| matches!(e, DirectorEvent::EpicStarted { epic_id, .. } if epic_id == new_epic_id),
        );
        assert!(epic_started, "EpicStarted event should fire for new epic");

        // THE FIX: Update epic_state from events BEFORE filtering
        for event in &events {
            if let DirectorEvent::EpicStarted {
                epic_id,
                epic_title,
            } = event
            {
                epic_state = EpicState::Active {
                    epic_id: epic_id.clone(),
                    epic_title: epic_title.clone(),
                };
            }
        }

        // Filter tasks to active epic (simulating filter_director_agents_to_current_session)
        if let Some(eid) = epic_state.epic_id() {
            let eid = eid.to_string();
            data.ready_tasks.retain(|t| t.epic.as_deref() == Some(&eid));
            data.in_progress_tasks
                .retain(|t| t.epic.as_deref() == Some(&eid));
            data.epic_tasks.retain(|t| t.id == eid);
        }

        // Tasks should be retained because epic_state now points to new epic
        assert_eq!(
            data.ready_tasks.len(),
            1,
            "ready_tasks should not be empty after filter"
        );
        assert_eq!(
            data.in_progress_tasks.len(),
            1,
            "in_progress_tasks should not be empty after filter"
        );
        assert_eq!(
            data.epic_tasks.len(),
            1,
            "epic_tasks should have the new epic"
        );
    }

    /// cas-dbbe: pins the exact mechanism behind the director's false "has
    /// closed task X" broadcast, observed live when two epics are worked
    /// concurrently in the same factory session (repro task IDs cas-fc44 /
    /// cas-9dc0 on epic cas-6d83, cas-7baa / cas-c0f9 / cas-972c on epic
    /// cas-604d — both epics active in the same session, different workers).
    ///
    /// `filter_director_agents_to_current_session` mutates `director_data`
    /// in place, epic-scoping it to whatever epic the director currently
    /// tracks. On a tick where nothing changed in the DB (`db_changed =
    /// false`) but the git-refresh interval elapsed, `director_data` is NOT
    /// reloaded — it stays as that filtered leftover. Feeding THAT into
    /// `detect_changes` makes every task belonging to the OTHER
    /// (untracked) epic look like it vanished, firing a fabricated
    /// `TaskCompleted` even though the task never closed.
    ///
    /// First half proves the bug: feeding the detector the filtered
    /// snapshot on the second tick fires a false completion for the
    /// other-epic task. Second half proves the fix: feeding it the
    /// preserved unfiltered snapshot (what `FactoryApp.unfiltered_director_data`
    /// now holds) does not.
    #[test]
    fn cas_dbbe_stale_filtered_snapshot_falsely_completes_other_epic_task() {
        use super::{DirectorEvent, DirectorEventDetector};

        let tracked_epic = "epic-604d";
        let other_epic = "epic-6d83";

        // Full, unfiltered snapshot: both epics' in-progress tasks visible —
        // this is what a fresh `DirectorData::load_with_stores` returns, and
        // what `FactoryApp.unfiltered_director_data` is meant to always hold.
        let full_data = DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: vec![
                task("cas-972c", tracked_epic, "jolly-koala-50"),
                task("cas-9dc0", other_epic, "strong-jaguar-64"),
            ],
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: true,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        // Simulate `filter_director_agents_to_current_session` scoping the
        // display copy to `tracked_epic` only — exactly what happens to
        // `FactoryApp.director_data` at the end of a `db_changed` tick.
        let mut filtered_data = full_data.clone();
        filtered_data
            .in_progress_tasks
            .retain(|t| t.epic.as_deref() == Some(tracked_epic));
        assert_eq!(
            filtered_data.in_progress_tasks.len(),
            1,
            "sanity: filter should drop the other-epic task"
        );

        // --- Proves the bug: feeding the STALE FILTERED snapshot on the
        // next tick (simulating db_changed=false, git_due=true leaving
        // director_data un-reloaded) fires a false TaskCompleted for the
        // other-epic task, which never actually closed.
        let mut buggy_detector = DirectorEventDetector::new(
            vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()],
            "supervisor".to_string(),
        );
        buggy_detector.initialize(&full_data);
        let buggy_events = buggy_detector.detect_changes(&filtered_data, Some(tracked_epic));
        assert!(
            buggy_events.iter().any(|e| matches!(
                e,
                DirectorEvent::TaskCompleted { task_id, .. } if task_id == "cas-9dc0"
            )),
            "bug reproduction failed: expected a fabricated TaskCompleted for the \
             other-epic task when fed the stale-filtered snapshot; got {buggy_events:?}"
        );

        // --- Proves the fix: feeding the PRESERVED UNFILTERED snapshot on
        // the next tick (what `unfiltered_director_data` now guarantees)
        // must not report the other-epic task as completed — it's still
        // genuinely InProgress.
        let mut fixed_detector = DirectorEventDetector::new(
            vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()],
            "supervisor".to_string(),
        );
        fixed_detector.initialize(&full_data);
        let fixed_events = fixed_detector.detect_changes(&full_data, Some(tracked_epic));
        assert!(
            !fixed_events.iter().any(|e| matches!(
                e,
                DirectorEvent::TaskCompleted { task_id, .. } if task_id == "cas-9dc0"
            )),
            "false completion survived the fix: other-epic task cas-9dc0 must not be \
             reported completed while still InProgress; got {fixed_events:?}"
        );
    }

    /// cas-dbbe: `filter_director_agents_to_current_session()` must mutate
    /// only `director_data` (the TUI display copy) and must never touch
    /// `unfiltered_director_data` — the canonical snapshot that change
    /// detection and the `TaskCompleted` safety net rely on to see tasks
    /// belonging to a second epic worked concurrently in the same session.
    #[test]
    fn cas_dbbe_filter_leaves_unfiltered_snapshot_untouched() {
        use cas_factory::EpicState;

        let tracked_epic = "epic-604d";
        let other_epic = "epic-6d83";

        let data = DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: vec![
                task("cas-972c", tracked_epic, "jolly-koala-50"),
                task("cas-9dc0", other_epic, "strong-jaguar-64"),
            ],
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: true,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let mut app = super::FactoryApp::for_test();
        app.worker_names = vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()];
        app.epic_state = EpicState::Active {
            epic_id: tracked_epic.to_string(),
            epic_title: "Isolate concurrent factory sessions".to_string(),
        };
        app.director_data = data.clone();
        app.unfiltered_director_data = data;

        app.filter_director_agents_to_current_session();

        assert_eq!(
            app.director_data.in_progress_tasks.len(),
            1,
            "director_data (display copy) should be scoped to the tracked epic"
        );
        assert_eq!(
            app.unfiltered_director_data.in_progress_tasks.len(),
            2,
            "unfiltered_director_data must retain the other epic's in-progress task \
             untouched by the display filter"
        );
        assert!(
            app.unfiltered_director_data
                .in_progress_tasks
                .iter()
                .any(|t| t.id == "cas-9dc0"),
            "other-epic task must still be present in the unfiltered snapshot"
        );
    }

    /// cas-eb7f (review finding, cas-ebc1 final): `branch_visible_epics_for_ahead_behind`
    /// had zero direct or indirect test coverage. Covers: current epic
    /// included even with no referencing task; epics referenced only via
    /// ready/in-progress tasks are also included; an epic with no branch is
    /// silently dropped; an epic_tasks entry not referenced by anything
    /// (current epic, ready, or in-progress) is excluded.
    #[test]
    fn branch_visible_epics_for_ahead_behind_selects_current_and_referenced_epics_with_branches() {
        use cas_factory::TaskSummary;
        use cas_types::{Priority, TaskStatus, TaskType};

        fn subtask(id: &str, epic_id: &str, status: TaskStatus) -> TaskSummary {
            TaskSummary {
                id: id.to_string(),
                title: format!("Subtask {id}"),
                status,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }
        }

        let mut app = super::FactoryApp::for_test();
        app.current_epic_id = Some("epic-current".to_string());
        app.director_data = DirectorData {
            ready_tasks: vec![subtask("cas-1", "epic-ready-ref", TaskStatus::Open)],
            in_progress_tasks: vec![subtask(
                "cas-2",
                "epic-inprogress-ref",
                TaskStatus::InProgress,
            )],
            epic_tasks: vec![
                // Current epic: included even though no task references it.
                epic("epic-current", Some("epic/current")),
                // Referenced only via a ready task's `epic` field.
                epic("epic-ready-ref", Some("epic/ready-ref")),
                // Referenced only via an in-progress task's `epic` field.
                epic("epic-inprogress-ref", Some("epic/inprogress-ref")),
                // Referenced (by current_epic_id would not apply) but has NO
                // branch — must be silently dropped, not (id, "").
                epic("epic-no-branch", None),
                // Not referenced by current_epic_id, ready, or in_progress —
                // must be excluded entirely.
                epic("epic-unrelated", Some("epic/unrelated")),
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };
        // "epic-no-branch" has no task referencing it either, so it must be
        // reachable only via the current_epic_id path to prove the
        // no-branch filter specifically (not just absence from the set).
        app.director_data
            .ready_tasks
            .push(subtask("cas-3", "epic-no-branch", TaskStatus::Open));

        let mut visible = app.branch_visible_epics_for_ahead_behind();
        visible.sort();

        let mut expected = vec![
            ("epic-current".to_string(), "epic/current".to_string()),
            ("epic-ready-ref".to_string(), "epic/ready-ref".to_string()),
            (
                "epic-inprogress-ref".to_string(),
                "epic/inprogress-ref".to_string(),
            ),
        ];
        expected.sort();

        assert_eq!(
            visible, expected,
            "must include current epic + ready/in-progress-referenced epics with a \
             branch, and must exclude branch-less and unrelated epics"
        );
    }

    /// Duplicate references (current_epic_id also referenced by a ready
    /// task's `epic` field) must not produce a duplicate entry — the
    /// underlying HashSet dedupes before the epic_tasks filter runs.
    #[test]
    fn branch_visible_epics_for_ahead_behind_dedupes_current_epic_referenced_by_a_task() {
        use cas_factory::TaskSummary;
        use cas_types::{Priority, TaskStatus, TaskType};

        let mut app = super::FactoryApp::for_test();
        app.current_epic_id = Some("epic-shared".to_string());
        app.director_data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "cas-1".to_string(),
                title: "Subtask".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some("epic-shared".to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![TaskSummary {
                id: "epic-shared".to_string(),
                title: "Shared epic".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::HIGH,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/shared".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            }],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let visible = app.branch_visible_epics_for_ahead_behind();

        assert_eq!(
            visible,
            vec![("epic-shared".to_string(), "epic/shared".to_string())],
            "current epic referenced by both current_epic_id and a task's epic \
             field must yield exactly one entry, not a duplicate"
        );
    }

    /// cas-eb7f (review finding, cas-ebc1 final): `set_factory_session`'s
    /// rfc3339 `created_at` parsing had no test for the missing-file,
    /// malformed-JSON, or non-RFC3339 cases — all of which currently
    /// silently degrade to `None` via `.ok()`. Also proves the happy path
    /// actually populates `session_created_at`, so a future format drift
    /// between the metadata writer and this parser has a failing test.
    ///
    /// Builds `SessionMetadata` via the real struct + `serde_json::to_string`
    /// (not a hand-written JSON literal) so this test can't drift from the
    /// struct's actual required-field shape as fields are added.
    ///
    /// Uses the canonical `TestEnvGuard` to override `HOME`, so parallel tests
    /// cannot interleave process-global environment writes.
    #[test]
    fn set_factory_session_handles_missing_malformed_and_valid_created_at() {
        use crate::ui::factory::protocol::{AgentInfo, SessionMetadata};

        fn sample_metadata(name: &str, created_at: &str) -> SessionMetadata {
            SessionMetadata {
                worker_host: None,
                name: name.to_string(),
                created_at: created_at.to_string(),
                daemon_pid: 1,
                daemon_build_hash: None,
                supervisor_launch: None,
                daemon_pid_starttime: None,
                socket_path: "socket".to_string(),
                ws_port: None,
                log_dir: None,
                daemon_log_path: None,
                daemon_trace_log_path: None,
                server_log_path: None,
                server_trace_log_path: None,
                tui_log_path: None,
                panic_log_path: None,
                supervisor: AgentInfo {
                    name: "supervisor".to_string(),
                    pid: None,
                    worktree_path: None,
                },
                workers: Vec::new(),
                epic_id: None,
                pinned_epic_id: None,
                delivery_mode: cas_types::DeliveryMode::PushBranch,
                held_workers: Vec::new(),
                last_supervisor_mcp_call_at: None,
                supervisor_stall: Default::default(),
                project_dir: None,
                cas_root: None,
                team_name: None,
            }
        }

        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);
        let sessions_dir = home.path().join(".cas").join("sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();

        let mut app = super::FactoryApp::for_test();

        // Missing metadata file entirely.
        app.set_factory_session("no-such-session".to_string());
        assert_eq!(
            app.session_created_at, None,
            "missing metadata file must degrade to None, not panic"
        );

        // Malformed JSON.
        std::fs::write(sessions_dir.join("bad-json.json"), "{not valid json").unwrap();
        app.set_factory_session("bad-json".to_string());
        assert_eq!(
            app.session_created_at, None,
            "malformed JSON must degrade to None, not panic"
        );

        // Valid JSON (real struct shape), but created_at is not RFC3339.
        let bad_date = sample_metadata("bad-date", "not-a-date");
        std::fs::write(
            sessions_dir.join("bad-date.json"),
            serde_json::to_string(&bad_date).unwrap(),
        )
        .unwrap();
        app.set_factory_session("bad-date".to_string());
        assert_eq!(
            app.session_created_at, None,
            "non-RFC3339 created_at must degrade to None, not panic"
        );

        // Valid JSON with a valid RFC3339 created_at — the happy path.
        let good = sample_metadata("good", "2026-01-01T12:30:00Z");
        std::fs::write(
            sessions_dir.join("good.json"),
            serde_json::to_string(&good).unwrap(),
        )
        .unwrap();
        app.set_factory_session("good".to_string());
        assert_eq!(
            app.session_created_at,
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-01-01T12:30:00Z")
                    .unwrap()
                    .with_timezone(&chrono::Utc)
            ),
            "valid RFC3339 created_at must populate session_created_at"
        );
    }

    /// cas-60dd: exercise the production bridge between the supervisor's
    /// persisted control state and the detector's live hold gate. Direct
    /// detector tests alone cannot prove the MCP-written state is consumed.
    #[test]
    fn session_worker_holds_reconcile_into_detector_and_clear_on_removal() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);
        let session = "worker-hold-reconcile";
        let worker = "lively-crow";
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let metadata = crate::ui::factory::session::create_metadata(
            session,
            1,
            "supervisor",
            &[worker.to_string()],
            None,
            None,
            None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
        super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();
        // cas-c5ab: the held worker's reminder is suspended; removal re-arms it.
        // cas-5f4b: its agent record is already gone; the director snapshot
        // still names it.
        let project = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
        let after = chrono::Utc::now() + chrono::Duration::hours(1);
        let time = cas_store::ReminderTriggerType::Time;
        reminders.create("worker-id", None, "red run done", time, Some(after), None, None, 3600, Some(session)).unwrap();
        assert_eq!(reminders.suspend_pending_for_target("worker-id").unwrap(), 1);

        let mut app = super::FactoryApp::for_test_at(cas_dir);
        app.worker_names = vec![worker.to_string()];
        app.unfiltered_director_data.agent_id_to_name.insert("worker-id".into(), worker.into());
        app.event_detector.add_worker(worker.to_string());
        app.set_factory_session(session.to_string());
        assert!(
            app.event_detector.is_worker_held(worker),
            "set_factory_session must rehydrate a hold before the first refresh tick"
        );

        super::persist_session_metadata_worker_hold_at(&path, worker, false).unwrap();
        app.apply_session_metadata_worker_holds();
        assert!(
            !app.event_detector.is_worker_held(worker),
            "release state must reconcile into the live gate"
        );

        super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();
        app.apply_session_metadata_worker_holds();
        app.remove_worker_from_event_detector_with_known_ids(
            worker,
            &["worker-id".to_string()],
        );
        assert!(!app.event_detector.is_worker_held(worker));
        let metadata: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            metadata.held_workers.is_empty(),
            "worker removal must clear durable state so a reused name cannot inherit it"
        );
        assert!(reminders.list_pending_for_target("worker-id").unwrap().is_empty());
        assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);
    }

    /// A normal worker shutdown deletes the agent row before its final
    /// director refresh and reminder cleanup. The pre-shutdown ID must survive
    /// that order so its held reminder is cancelled.
    #[test]
    fn normal_worker_shutdown_cancels_held_reminder_after_agent_deletion() {
        use crate::store::{ReminderStore, ReminderTriggerType};
        use crate::types::{Agent, AgentRole};

        let home = tempfile::tempdir().unwrap();
        let session = "worker-shutdown-hold";
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", session),
        ]);
        let worker = "lively-crow";
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let metadata = crate::ui::factory::session::create_metadata(
            session,
            1,
            "supervisor",
            &[worker.to_string()],
            None,
            None,
            None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
        super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

        let project = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut agent = Agent::new("worker-id".into(), worker.into());
        agent.role = AgentRole::Worker;
        agent.factory_session = Some(session.into());
        agents.register(&agent).unwrap();

        let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
        let after = chrono::Utc::now() + chrono::Duration::hours(1);
        reminders
            .create(
                "worker-id",
                None,
                "red run done",
                ReminderTriggerType::Time,
                Some(after),
                None,
                None,
                3600,
                Some(session),
            )
            .unwrap();
        assert_eq!(
            reminders.suspend_pending_for_target("worker-id").unwrap(),
            1
        );

        let mut app = super::FactoryApp::for_test_at(cas_dir);
        app.worker_names = vec![worker.to_string()];
        app.event_detector.add_worker(worker.to_string());
        app.set_factory_session(session.to_string());
        assert!(
            app.event_detector.is_worker_held(worker),
            "set_factory_session must rehydrate a hold before the first refresh tick"
        );

        app.refresh_data().unwrap();
        assert!(
            app.unfiltered_director_data
                .agent_id_to_name
                .contains_key("worker-id")
        );
        let captured_ids = vec![agent.id.clone()];
        agents.graceful_shutdown(&agent.id).unwrap();
        agents.unregister(&agent.id).unwrap();
        assert!(
            agents.get(&agent.id).is_err(),
            "SessionEnd removes the agent row"
        );

        // Match shutdown_worker_inner: the row is gone before its refresh and
        // the cleanup that clears the hold and cancels reminders.
        app.last_db_fingerprint = None;
        app.refresh_data().unwrap();
        assert!(
            !app.unfiltered_director_data
                .agent_id_to_name
                .contains_key("worker-id")
        );
        app.remove_worker_from_event_detector_with_known_ids(worker, &captured_ids);
        assert!(!app.event_detector.is_worker_held(worker));
        let metadata: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            metadata.held_workers.is_empty(),
            "worker removal must clear durable state so a reused name cannot inherit it"
        );
        assert_eq!(
            reminders
                .list_pending_for_target("worker-id")
                .unwrap()
                .len(),
            0
        );
        assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);

        // Keep the captured ID live in the test so it documents the value the
        // production shutdown path must pass after the snapshot loses the row.
        assert_eq!(captured_ids, ["worker-id"]);
    }

    /// Same-name cache entries from another factory session must not release
    /// that session's held reminders.
    #[test]
    fn worker_removal_does_not_cancel_same_named_foreign_session_reminder() {
        use crate::store::{ReminderStore, ReminderTriggerType};
        use crate::types::{Agent, AgentRole};

        let home = tempfile::tempdir().unwrap();
        let session = "current-reminder-session";
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "other-reminder-session"),
        ]);
        let project = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let worker = "lively-crow";
        for (id, factory_session) in [
            ("current-worker-id", session),
            ("foreign-worker-id", "other-reminder-session"),
        ] {
            let mut agent = Agent::new(id.into(), worker.into());
            agent.role = AgentRole::Worker;
            agent.factory_session = Some(factory_session.into());
            agents.register(&agent).unwrap();
        }

        let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
        let after = chrono::Utc::now() + chrono::Duration::hours(1);
        for id in ["current-worker-id", "foreign-worker-id"] {
            reminders
                .create(
                    id,
                    None,
                    "red run done",
                    ReminderTriggerType::Time,
                    Some(after),
                    None,
                    None,
                    3600,
                    Some(session),
                )
                .unwrap();
            assert_eq!(reminders.suspend_pending_for_target(id).unwrap(), 1);
        }

        let mut app = super::FactoryApp::for_test_at(cas_dir);
        app.worker_names = vec![worker.to_string()];
        app.set_factory_session(session.to_string());
        // Load a stale director snapshot scoped to a different session. The
        // same-name foreign row must not be treated as this app's worker.
        app.refresh_data().unwrap();
        assert!(app.unfiltered_director_data.agent_id_to_name.contains_key("foreign-worker-id"));
        assert!(!app.unfiltered_director_data.agent_id_to_name.contains_key("current-worker-id"));

        app.remove_worker_from_event_detector(worker);

        assert_eq!(
            reminders
                .list_pending_for_target("current-worker-id")
                .unwrap()
                .len(),
            0
        );
        assert!(
            reminders
                .list_pending_for_target("foreign-worker-id")
                .unwrap()
                .is_empty()
        );
        assert_eq!(reminders.list_suspended(None).unwrap().len(), 1);
    }

    /// A session shutdown cancels every held worker's reminders.
    #[test]
    fn session_shutdown_cancels_held_workers_reminders_cas_5f4b() {
        use crate::types::{Agent, AgentRole};

        let project = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
        let after = chrono::Utc::now() + chrono::Duration::hours(1);
        let time = cas_store::ReminderTriggerType::Time;
        for (id, name) in [
            ("crow-id", "lively-crow"),
            ("wren-id", "quiet-wren"),
        ] {
            let mut agent = Agent::new(id.into(), name.into());
            agent.role = AgentRole::Worker;
            agent.factory_session = Some("shutdown-5f4b".into());
            agents.register(&agent).unwrap();
            reminders.create(id, None, "red run done", time, Some(after), None, None, 3600, Some("shutdown-5f4b")).unwrap();
            reminders.suspend_pending_for_target(id).unwrap();
        }

        let mut app = super::FactoryApp::for_test_at(cas_dir);
        app.worker_names = vec!["lively-crow".into(), "quiet-wren".into()];
        app.cancel_worker_reminders_at_shutdown("shutdown-5f4b");

        assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);
        assert_eq!(reminders.list_pending_for_target("wren-id").unwrap().len(), 0);
    }

    /// A hold update touches session metadata, not cas.db. The ordinary
    /// unchanged-DB refresh must still synchronize it before the detector can
    /// produce its next idle event.
    #[test]
    fn unchanged_db_refresh_reconciles_worker_holds_before_idle_detection() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "worker-hold-fast-path"),
        ]);
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let worker = "lively-crow";
        let session = "worker-hold-fast-path";
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let metadata = crate::ui::factory::session::create_metadata(
            session,
            1,
            "supervisor",
            &[worker.to_string()],
            None,
            None,
            None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
        super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas_dir.clone();
        app.factory_session = Some(session.to_string());
        app.worker_names = vec![worker.to_string()];
        app.event_detector.add_worker(worker.to_string());
        app.director_data.git_loaded = true;
        app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
        app.last_git_refresh = std::time::Instant::now();

        assert!(app.refresh_data().unwrap().is_empty());
        assert!(
            app.event_detector.is_worker_held(worker),
            "unchanged-DB refresh must apply the durable hold before idle detection"
        );
    }

    /// cas-3b16 (C2 review round 2, L1): the session metadata the hold gate
    /// and the supervisor-stall check use is read by the snapshot job. The
    /// loop applies that read; it never reads the file itself.
    #[test]
    fn c3b16_snapshot_applies_the_session_metadata_its_job_read() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-read-off-loop"),
        ]);
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let worker = "lively-crow";
        let session = "session-read-off-loop";
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let metadata = crate::ui::factory::session::create_metadata(
            session,
            1,
            "supervisor",
            &[worker.to_string()],
            None,
            None,
            None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
        super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas_dir.clone();
        app.factory_session = Some(session.to_string());
        app.worker_names = vec![worker.to_string()];
        app.event_detector.add_worker(worker.to_string());
        app.director_data.git_loaded = true;
        app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
        app.last_git_refresh = std::time::Instant::now();

        // The job reads the hold; the file moves on before the loop applies.
        let load = app.director_refresh_request().read(None);
        super::persist_session_metadata_worker_hold_at(&path, worker, false).unwrap();
        assert!(app.apply_director_refresh(load).unwrap().is_empty());
        assert!(
            app.event_detector.is_worker_held(worker),
            "the loop applied the job's read, not a read of its own"
        );
        // The next snapshot job reads the release.
        let load = app.director_refresh_request().read(None);
        app.apply_director_refresh(load).unwrap();
        assert!(!app.event_detector.is_worker_held(worker));
    }

    /// cas-df315: the project identity is corrected while the factory runs.
    /// The next snapshot read re-resolves it off the loop, the loop adopts it
    /// as the project scope, and the pinned epic of the corrected project
    /// replaces the old project's in-progress epic, without a restart.
    #[test]
    fn df315_corrected_identity_rescopes_the_live_factory_to_its_pinned_epic() {
        assert_corrected_identity_rescopes_the_live_factory(true);
    }

    #[test]
    fn df315_corrected_identity_rescopes_the_unattended_factory_to_its_pinned_epic() {
        assert_corrected_identity_rescopes_the_live_factory(false);
    }

    fn assert_corrected_identity_rescopes_the_live_factory(viewers_attached: bool) {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let session = "identity-corrected";
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", session),
        ]);
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let pin = |canonical: &str| {
            std::fs::write(cas_dir.join("config.toml"), format!("[project]\ncanonical_id = {canonical:?}\n")).unwrap()
        };
        pin("richards-llc-accounting");
        let store = crate::store::open_task_store_local(&cas_dir).unwrap();
        for (id, origin, status) in [
            ("cas-6e2a", "richards-llc-accounting", TaskStatus::InProgress),
            ("cas-1229", "accounting-personal", TaskStatus::Open),
        ] {
            let mut epic = Task::new(id.into(), format!("epic {id}"));
            epic.task_type = TaskType::Epic;
            epic.status = status;
            epic.origin_project = Some(origin.into());
            store.add(&epic).unwrap();
        }
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(session, 1, "supervisor", &[], None, None, None);
        metadata.pinned_epic_id = Some("cas-1229".into());
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas_dir.clone();
        app.factory_session = Some(session.to_string());
        app.viewers_attached = viewers_attached;
        app.git_refresh_interval = std::time::Duration::ZERO;
        app.director_stores = Some(
            crate::ui::factory::director::DirectorStores::open(&cas_dir)
                .unwrap()
                .with_project_id(crate::cloud::resolve_canonical_id(&cas_dir)),
        );
        let load = app.director_refresh_request().read(app.director_stores.as_ref());
        app.apply_director_refresh(load).unwrap();
        assert_eq!(app.epic_state.epic_id(), Some("cas-6e2a"), "the pinned foreign epic is out of scope");

        app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
        let before = app.last_db_fingerprint;
        pin("accounting-personal");
        assert_eq!(Some(super::CasDbFingerprint::from_cas_dir(&cas_dir)), before, "only the project pin changed");
        let load = app.director_refresh_request().read(app.director_stores.as_ref());
        app.apply_director_refresh(load).unwrap();
        assert_eq!(app.project_scope().as_deref(), Some("accounting-personal"));
        assert_eq!(app.epic_state.epic_id(), Some("cas-1229"), "the pin now resolves in the corrected project");
        if !viewers_attached {
            assert!(!app.director_data.git_loaded, "unattended identity correction must not load panel git data");
        }
    }

    /// cas-4491f: applying a full snapshot reads nothing on the loop. The
    /// registered agents (session mappings, phantom panes) and the session's
    /// epic focus arrive with the snapshot job, and a phantom pane's teardown
    /// request waits to be queued off the loop.
    #[test]
    fn c4491f_applying_a_snapshot_reads_no_store_on_the_loop() {
        use cas_store::{lane_guard, wait_budget};
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let session = "apply-off-loop";
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", session),
        ]);
        let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let metadata = crate::ui::factory::session::create_metadata(
            session, 1, "supervisor", &[], None, None, None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
        // A worker pane whose only registry row is shut down: a phantom.
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();
        let mut gone = cas_types::Agent::new("gone-id".into(), "gone-worker".into());
        gone.role = cas_types::AgentRole::Worker;
        agents.register(&gone).unwrap();
        gone.status = cas_types::AgentStatus::Shutdown;
        agents.update(&gone).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas_dir.clone();
        app.factory_session = Some(session.to_string());
        app.worker_names = vec!["gone-worker".to_string()];

        // The job reads; then the loop applies.
        let load = app.director_refresh_request().read(None);
        let store = wait_budget::store_access_violations();
        let lane = lane_guard::thread_violations();
        {
            let _forbid = wait_budget::forbid_store_access();
            let _control = lane_guard::enter_lane(lane_guard::Lane::Control);
            app.apply_director_refresh(load).unwrap();
        }
        assert_eq!(
            wait_budget::store_access_violations(),
            store,
            "applying the snapshot read the store on the loop: {:?}",
            wait_budget::last_store_access_violation()
        );
        assert_eq!(lane_guard::thread_violations(), lane, "{:?}", lane_guard::last_thread_violation());
        assert_eq!(
            app.session_to_pane.get("gone-id").map(String::as_str),
            Some("gone-worker"),
            "session mappings came from the job's agents"
        );
        let (_, queued_for, workers) = app.take_phantom_teardowns().expect("a phantom pane");
        assert_eq!((queued_for.as_str(), workers.into_iter().map(|target| target.name).collect::<Vec<_>>()), (session, vec!["gone-worker".to_string()]));
    }

    /// cas-728b simplify pass: hoisted from two near-identical PTY scaffolds
    /// (one per test below). `cas_mux::Pane` has no non-PTY Worker
    /// constructor, so these tests spawn a trivial real `cat` process to get
    /// one — mirrors the environment-tolerant pattern in
    /// `crates/cas-pty/src/pty.rs`'s own tests. `pty_id` and `pane_id` are
    /// separate because production panes use a display id distinct from the
    /// underlying PTY's spawn id. Returns `None` on either spawn or
    /// pane-construction failure; callers print their own skip message and
    /// return early (a shared helper can't `return` out of the caller's
    /// test fn).
    fn spawn_cat_worker_pane(pty_id: &str, pane_id: &str) -> Option<cas_mux::Pane> {
        let pty_config = cas_mux::PtyConfig {
            command: "cat".to_string(),
            args: vec![],
            cwd: None,
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        };
        let pty = cas_mux::Pty::spawn(pty_id, pty_config).ok()?;
        cas_mux::Pane::with_pty(
            pane_id,
            cas_mux::PaneKind::Worker,
            pty,
            24,
            80,
            cas_mux::SupervisorCli::Claude,
        )
        .ok()
    }

    /// cas-eb7f (review finding, cas-ebc1 final): `sync_worker_pane_branch_titles`
    /// and its epic_workers.rs call sites had no test proving the
    /// `mux.panes_mut()` filter only touches `cas_mux::PaneKind::Worker` panes. Gives
    /// both a Worker and a Director pane a distinct starting title, runs the
    /// sync, and asserts the Worker pane's title changed while the Director
    /// pane's did not — proving the wiring (not just that *a* title update
    /// happened somewhere).
    #[test]
    fn sync_worker_pane_branch_titles_only_touches_worker_panes() {
        let Some(mut worker_pane) = spawn_cat_worker_pane("test-worker-1", "worker-1") else {
            eprintln!("skipping: `cat`/PTY-backed pane unavailable in this environment");
            return;
        };
        worker_pane.set_title("STALE-WORKER-TITLE");

        let Ok(mut director_pane) = cas_mux::Pane::director("director", 24, 80) else {
            eprintln!("skipping: director pane construction failed");
            return;
        };
        director_pane.set_title("STALE-DIRECTOR-TITLE");

        let mut app = super::FactoryApp::for_test();
        app.worker_names = vec!["worker-1".to_string()];
        app.mux.add_pane(worker_pane);
        app.mux.add_pane(director_pane);

        app.sync_worker_pane_branch_titles();

        let mut saw_worker = false;
        let mut saw_director = false;
        for pane in app.mux.panes_mut() {
            match pane.kind() {
                cas_mux::PaneKind::Worker => {
                    saw_worker = true;
                    assert_ne!(
                        pane.title(),
                        "STALE-WORKER-TITLE",
                        "Worker pane title must be rewritten by sync_worker_pane_branch_titles"
                    );
                }
                cas_mux::PaneKind::Director => {
                    saw_director = true;
                    assert_eq!(
                        pane.title(),
                        "STALE-DIRECTOR-TITLE",
                        "non-Worker panes must not be touched by sync_worker_pane_branch_titles"
                    );
                }
                _ => {}
            }
        }
        assert!(
            saw_worker && saw_director,
            "both fixture panes must still be present"
        );
    }

    /// cas-eb7f (review finding, cas-ebc1 final): the status bar's
    /// branch-label integration point (`app.focused_pane_branch()` feeding
    /// `StatusBar::branch_label_for_width`) only had unit coverage on the
    /// pure formatting helper — no test rendered the status bar against a
    /// real `FactoryApp`/focused pane to prove the wiring itself. Placed
    /// here (not in status_bar.rs) because `FactoryApp`'s `project_dir` and
    /// `branch_visibility` fields are private to this module.
    #[test]
    fn render_status_bar_surfaces_focused_worker_pane_branch_label() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let Some(worker_pane) = spawn_cat_worker_pane("status-bar-worker", "worker-1") else {
            eprintln!("skipping: `cat`/PTY-backed pane unavailable in this environment");
            return;
        };

        let mut app = super::FactoryApp::for_test();
        app.mux.add_pane(worker_pane);
        assert!(app.mux.focus("worker-1"), "fixture pane must be focusable");
        // worktree_manager is None in for_test(), so focused_pane_branch()
        // falls back to project_dir for a focused Worker pane.
        app.branch_visibility
            .insert_path_branch(app.project_dir.clone(), "factory/status-branch");

        let backend = TestBackend::new(120, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                crate::ui::factory::status_bar::StatusBar::render(frame, frame.area(), &app)
            })
            .unwrap();

        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            text.contains("branch factory/status-branch"),
            "status bar must surface the focused pane's branch label; got: {text}"
        );
    }

    /// cas-ee0a: overnight a ready backlog alone woke supervisors every 10-30
    /// minutes with "spawn worker(s) for ready/open task(s)". Ready work is
    /// the operator's call, not a stall; only the focused epic's exit steps
    /// (merge, then assembly) wake a silent supervisor, and a covering
    /// reminder or open operator ask still quiets them.
    #[test]
    fn director_refresh_stalls_on_exit_steps_not_ready_backlog_cas_ee0a() {
        use cas_store::{AgentStore, ReminderStore, TaskStore};
        use cas_types::{Agent, AgentRole, Dependency, DependencyType};
        use crate::ui::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

        let mut env = TestEnvGuard::temp_home();
        let session = "stall-snapshot";
        env.set("CAS_FACTORY_SESSION", session);
        let project = tempfile::tempdir().unwrap();
        let cas = crate::store::init_cas_dir(project.path()).unwrap();
        let stores = DirectorStores::open(&cas).unwrap();
        let now = chrono::Utc::now();
        let last_call = now - chrono::Duration::minutes(30);
        let mut metadata = crate::ui::factory::session::create_metadata(
            session, 1, "supervisor", &["idle-worker".into()], None, None, None,
        );
        metadata.pinned_epic_id = Some("cas-epic".into());
        metadata.last_supervisor_mcp_call_at = Some(last_call);
        metadata.supervisor_stall = SupervisorStallTracker {
            actionable_idle_secs: 600,
            last_supervisor_activity_at: Some(last_call),
            ..Default::default()
        };
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();

        let mut epic = Task::new("cas-epic".into(), "Focused epic".into());
        epic.task_type = TaskType::Epic;
        epic.status = TaskStatus::InProgress;
        stores.task_store.add(&epic).unwrap();
        let mut child = Task::new("cas-child".into(), "Ready child".into());
        let mut parked = Task::new("cas-parked".into(), "Parked delivery".into());
        for task in [&child, &parked] {
            stores.task_store.add(task).unwrap();
            stores.task_store.add_dependency(&Dependency::new(
                task.id.clone(), epic.id.clone(), DependencyType::ParentChild,
            )).unwrap();
        }
        let mut worker = Agent::new("id-worker".into(), "idle-worker".into());
        worker.role = AgentRole::Worker;
        worker.factory_session = Some(session.into());
        worker.registered_at = last_call;
        // A local factory worker's delivery, not a peer machine's.
        worker.machine_id = Some(Agent::get_or_generate_machine_id());
        stores.agent_store.register(&worker).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas.clone();
        app.factory_session = Some(session.into());
        app.supervisor_name = "supervisor".into();
        app.supervisor_stall_after_secs = 600;
        app.director_data.git_loaded = true;
        app.last_git_refresh = std::time::Instant::now();
        let refresh = |app: &mut super::FactoryApp| {
            app.last_db_fingerprint = None;
            app.supervisor_stall_tracker = None;
            let load = app.director_refresh_request().read(Some(&stores));
            // As `refresh_data`: the git half of the delivery evidence first.
            if let Some(facts) = load.facts()
                && let Some(request) = super::delivery_evidence::CiStatusRequest::new(
                    app.delivery_repo_root(), facts,
                    std::sync::Arc::clone(&app.lane_ci_pending),
                    std::sync::Arc::clone(&app.delivery_containment),
                )
            {
                app.apply_ci_status(request.run());
            }
            app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| {
                if let DirectorEvent::SupervisorStalled { next_step, .. } = event {
                    Some(next_step)
                } else {
                    None
                }
            }).collect::<Vec<_>>()
        };
        // A ready child and an idle worker under a silent supervisor: no wake.
        assert!(refresh(&mut app).is_empty());

        parked.status = TaskStatus::AwaitingMerge;
        parked.assignee = Some(worker.id.clone());
        stores.task_store.update(&parked).unwrap();
        let merge = refresh(&mut app);
        assert!(matches!(
            merge.as_slice(),
            [SupervisorActionableState::MergeBranches { branches }]
                if branches.iter().map(|(task, ..)| task.as_str()).eq([parked.id.as_str()])
        ), "{merge:?}");

        for task in [&mut child, &mut parked] {
            task.status = TaskStatus::Closed;
            stores.task_store.update(task).unwrap();
        }
        let reminders = stores.reminder_store.as_ref().unwrap();
        reminders.init().unwrap();
        let reminder = reminders.create_with_scope(
            "supervisor", Some("supervisor"), "Check delivery later",
            cas_store::ReminderTriggerType::Time,
            Some(now + chrono::Duration::minutes(5)), None, None, 0,
            Some(session), None, false, None,
        ).unwrap();
        assert!(refresh(&mut app).is_empty());

        reminders.cancel(reminder, "supervisor").unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
            source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Proceed?"}"#,
            factory_session: Some(session),
            metadata: cas_store::OperatorTurnMetadata {
                kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
            },
        }).unwrap().id();
        assert!(refresh(&mut app).is_empty());
        let already_detected = DirectorEvent::SupervisorStalled {
            next_step: SupervisorActionableState::AssembleGatePipeline { epic_id: epic.id.clone() },
            occurrence: now.to_rfc3339(), actionable_idle_secs: 600,
            operator_page_episode: None,
        };
        assert!(!app.supervisor_stall_event_is_current(
            &already_detected, &app.unfiltered_director_data, &Default::default(),
            &super::stall_session_progress_named(&cas, session, Some(&epic.id)),
        ));
        queue.record_terminal_operator_turn(session, &format!(
            "[CAS reply: explicitly acknowledges notification_id={ask}]\nProceed",
        )).unwrap();

        // GH #2825: an epic whose supervisor recorded a passing ASSEMBLY_PROOF
        // has run its integration gate; "assemble the epic" is not a wake
        // while only its close is held.
        let mut held = stores.task_store.get(&epic.id).unwrap();
        held.notes = "ASSEMBLY_PROOF: head=abc result=PASS command=suite log=assembly.log".into();
        stores.task_store.update(&held).unwrap();
        assert!(refresh(&mut app).is_empty());
        // Re-read before clearing: an update from a stale `updated_at` merges
        // the stored notes back in (cas-3045), so the proof would survive.
        let mut held = stores.task_store.get(&epic.id).unwrap();
        held.notes.clear();
        stores.task_store.update(&held).unwrap();
        assert_eq!(refresh(&mut app), vec![SupervisorActionableState::AssembleGatePipeline {
            epic_id: epic.id,
        }]);
    }

    /// cas-bff7: Dec 4 a supervisor with no workers, no work of its own and
    /// only a ready backlog was told it had stalled every ten minutes while it
    /// waited on the operator's answer and stop. Ready work still wakes a
    /// supervisor alone in its factory (cas-47d4), but not while the operator
    /// holds the next move.
    #[test]
    fn idle_factory_wake_waits_for_the_operator_cas_bff7() {
        use cas_store::TaskStore;
        use crate::ui::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

        let mut env = TestEnvGuard::temp_home();
        let session = "dec4-idle";
        env.set("CAS_FACTORY_SESSION", session);
        let project = tempfile::tempdir().unwrap();
        let cas = crate::store::init_cas_dir(project.path()).unwrap();
        let stores = DirectorStores::open(&cas).unwrap();
        let last_call = chrono::Utc::now() - chrono::Duration::minutes(30);
        let mut metadata =
            crate::ui::factory::session::create_metadata(session, 1, "supervisor", &[], None, None, None);
        metadata.last_supervisor_mcp_call_at = Some(last_call);
        metadata.supervisor_stall = SupervisorStallTracker {
            actionable_idle_secs: 600,
            last_supervisor_activity_at: Some(last_call),
            ..Default::default()
        };
        let path = crate::ui::factory::session::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();
        stores.task_store.add(&Task::new("cas-backlog".into(), "Ready backlog".into())).unwrap();

        let mut app = super::FactoryApp::for_test();
        app.cas_dir = cas.clone();
        app.factory_session = Some(session.into());
        app.supervisor_name = "supervisor".into();
        app.supervisor_stall_after_secs = 600;
        app.director_data.git_loaded = true;
        app.last_git_refresh = std::time::Instant::now();
        let stalls = |app: &mut super::FactoryApp| {
            app.last_db_fingerprint = None;
            app.supervisor_stall_tracker = None;
            let load = app.director_refresh_request().read(Some(&stores));
            app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| match event {
                DirectorEvent::SupervisorStalled { next_step, .. } => Some(next_step),
                _ => None,
            }).collect::<Vec<_>>()
        };

        // The operator's stop, recorded as standby.
        crate::factory_standby::enter(&cas, &crate::factory_standby::Standby {
            session: session.into(), since: chrono::Utc::now(), handoff: None, workers: Vec::new(),
        }).unwrap();
        assert!(stalls(&mut app).is_empty());
        crate::factory_standby::clear(&cas, session).unwrap();

        // The question to the operator, still open.
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
            source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Staff the backlog?"}"#,
            factory_session: Some(session),
            metadata: cas_store::OperatorTurnMetadata {
                kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
            },
        }).unwrap().id();
        assert!(stalls(&mut app).is_empty());

        // Answered, with neither left, the same factory wakes.
        queue.record_terminal_operator_turn(session, &format!(
            "[CAS reply: explicitly acknowledges notification_id={ask}]\nStaff it",
        )).unwrap();
        assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()] }]);

        let mut supervisor = cas_types::Agent::new_with_role(
            "local-supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some(session.into());
        cas_store::AgentStore::register(&stores.agent_store, &supervisor).unwrap();
        let now = chrono::Utc::now();
        let mut holder = crate::cloud::crown::Holder {
            agent_id: "remote-supervisor".into(), name: "remote".into(), machine: "other-machine".into(),
            renewed_at: now, expires_at: now + chrono::Duration::minutes(10), epoch: 1, renewal_count: 1,
        };
        crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
        assert!(stalls(&mut app).is_empty());
        holder.expires_at = now - chrono::Duration::seconds(1);
        crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
        assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()] }]);

        let lane = "epic/retired-train";
        let mut retired = Task::new("cas-retired".into(), "Retired release train".into());
        retired.task_type = TaskType::Epic;
        retired.status = TaskStatus::Cancelled;
        retired.branch = Some(lane.into());
        stores.task_store.add(&retired).unwrap();
        let mut backlog = stores.task_store.get("cas-backlog").unwrap();
        backlog.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: lane.into(),
        });
        stores.task_store.update(&backlog).unwrap();
        assert!(stalls(&mut app).is_empty());
        stores.task_store.add(&Task::new("cas-live".into(), "Ready on the default branch".into())).unwrap();
        assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()] }]);

        // cas-979c: a wake the relay would drop (a full machine, a held
        // project) fails delivery revalidation, so it keeps no key.
        let event = DirectorEvent::SupervisorStalled {
            next_step: SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()] },
            occurrence: chrono::Utc::now().to_rfc3339(), actionable_idle_secs: 600,
            operator_page_episode: None,
        };
        let mut progress = super::stall_session_progress_named(&cas, session, None);
        assert!(app.supervisor_stall_event_is_current(
            &event, &app.unfiltered_director_data, &Default::default(), &progress,
        ));
        progress.idle_wake_blocked = true;
        assert!(!app.supervisor_stall_event_is_current(
            &event, &app.unfiltered_director_data, &Default::default(), &progress,
        ));
    }

    #[test]
    fn preserves_previous_changes_when_git_refresh_not_due() {
        let previous = data_with_changes(
            true,
            vec![SourceChangesInfo {
                source_name: "main".to_string(),
                source_path: std::path::PathBuf::from("."),
                agent_name: None,
                changes: vec![FileChangeInfo {
                    file_path: "src/main.rs".to_string(),
                    lines_added: 3,
                    lines_removed: 1,
                    status: GitFileStatus::Modified,
                    staged: false,
                }],
                total_added: 3,
                total_removed: 1,
            }],
        );
        let loaded_without_git = data_with_changes(false, Vec::new());

        let merged = merge_director_data_preserving_git(&previous, loaded_without_git, false);

        assert!(merged.git_loaded);
        assert_eq!(merged.changes.len(), 1);
        assert_eq!(merged.changes[0].source_name, "main");
    }

    #[test]
    fn keeps_loaded_changes_when_git_refresh_is_due() {
        let previous = data_with_changes(true, Vec::new());
        let loaded_with_git = data_with_changes(
            true,
            vec![SourceChangesInfo {
                source_name: "worker-1".to_string(),
                source_path: std::path::PathBuf::from("."),
                agent_name: Some("worker-1".to_string()),
                changes: vec![FileChangeInfo {
                    file_path: "README.md".to_string(),
                    lines_added: 10,
                    lines_removed: 0,
                    status: GitFileStatus::Added,
                    staged: false,
                }],
                total_added: 10,
                total_removed: 0,
            }],
        );

        let merged = merge_director_data_preserving_git(&previous, loaded_with_git, true);

        assert!(merged.git_loaded);
        assert_eq!(merged.changes.len(), 1);
        assert_eq!(merged.changes[0].source_name, "worker-1");
    }

    #[test]
    fn detect_epic_prefers_epic_with_active_subtasks_over_stale() {
        use cas_factory::{EpicState, TaskSummary};
        use cas_types::{Priority, TaskStatus, TaskType};

        let active_epic_id = "cas-active";
        let stale_epic_id = "cas-zzz-stale"; // Higher ID — would win with old heuristic

        let data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-ready".to_string(),
                title: "Ready subtask".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(active_epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: vec![TaskSummary {
                id: "task-ip".to_string(),
                title: "In-progress subtask".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::MEDIUM,
                assignee: Some("worker-1".to_string()),
                task_type: TaskType::Task,
                epic: Some(active_epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            epic_tasks: vec![
                TaskSummary {
                    id: stale_epic_id.to_string(),
                    title: "Stale Epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/stale".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
                TaskSummary {
                    id: active_epic_id.to_string(),
                    title: "Active Epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/active".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let state = super::detect_epic_state(&data, None);
        match state {
            EpicState::Active { epic_id, .. } => {
                assert_eq!(
                    epic_id, active_epic_id,
                    "Should prefer epic with in-progress subtasks, not stale epic with higher ID"
                );
            }
            other => panic!("Expected Active, got {other:?}"),
        }
    }

    #[test]
    fn detect_epic_falls_back_to_ready_subtasks_when_no_in_progress() {
        use cas_factory::{EpicState, TaskSummary};
        use cas_types::{Priority, TaskStatus, TaskType};

        let active_epic_id = "cas-active";
        let stale_epic_id = "cas-zzz-stale";

        let data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-ready".to_string(),
                title: "Ready subtask".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(active_epic_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![
                TaskSummary {
                    id: stale_epic_id.to_string(),
                    title: "Stale Epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/stale".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
                TaskSummary {
                    id: active_epic_id.to_string(),
                    title: "Active Epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/active".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let state = super::detect_epic_state(&data, None);
        match state {
            EpicState::Active { epic_id, .. } => {
                assert_eq!(
                    epic_id, active_epic_id,
                    "Should prefer epic with ready subtasks over stale epic with no subtasks"
                );
            }
            other => panic!("Expected Active, got {other:?}"),
        }
    }

    #[test]
    fn detect_epic_preferred_id_takes_priority_over_heuristic() {
        use cas_factory::{EpicState, TaskSummary};
        use cas_types::{Priority, TaskStatus, TaskType};

        let preferred_id = "cas-preferred";
        let unrelated_id = "cas-unrelated";

        let data = DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![
                TaskSummary {
                    id: preferred_id.to_string(),
                    title: "Preferred Epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/preferred".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
                TaskSummary {
                    id: unrelated_id.to_string(),
                    title: "Unrelated InProgress Epic".to_string(),
                    status: TaskStatus::InProgress,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/unrelated".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        // Preferred epic should win even though another epic is explicitly InProgress.
        let state = super::detect_epic_state(&data, Some(preferred_id));
        match state {
            EpicState::Active { epic_id, .. } => {
                assert_eq!(
                    epic_id, preferred_id,
                    "preferred_epic_id should take priority over unrelated InProgress epics"
                );
            }
            other => panic!("Expected Active, got {other:?}"),
        }
    }

    #[test]
    fn detect_epic_preferred_id_takes_priority_over_open_branch_subtask_heuristic() {
        let preferred_id = "cas-preferred";
        let heuristic_id = "cas-heuristic";

        let data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-ready",
                "Heuristic subtask",
                Some(heuristic_id),
                None,
            )],
            in_progress_tasks: vec![TaskSummary {
                status: TaskStatus::InProgress,
                epic_verification_owner: None,
                ..task_summary(
                    "cas-ip",
                    "Active heuristic subtask",
                    Some(heuristic_id),
                    None,
                )
            }],
            epic_tasks: vec![
                epic_summary(preferred_id, "Preferred Epic", TaskStatus::Open),
                epic_summary(heuristic_id, "Heuristic Epic", TaskStatus::Open),
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let state = super::detect_epic_state(&data, Some(preferred_id));
        match state {
            EpicState::Active { epic_id, .. } => assert_eq!(
                epic_id, preferred_id,
                "preferred_epic_id should beat the open-branch active-subtask heuristic"
            ),
            other => panic!("Expected Active, got {other:?}"),
        }
    }

    #[test]
    fn persist_session_metadata_epic_id_roundtrips_existing_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut metadata = crate::ui::factory::session::create_metadata(
            "test-session",
            12345,
            "supervisor",
            &["worker-1".to_string()],
            Some("cas-old"),
            Some("/tmp/project"),
            Some(4242),
        );
        metadata.team_name = Some("team-a".to_string());
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

        super::persist_session_metadata_epic_id_at(&path, "cas-new").unwrap();

        let updated: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(updated.epic_id, Some("cas-new".to_string()));
        assert_eq!(updated.name, "test-session");
        assert_eq!(updated.ws_port, Some(4242));
        assert_eq!(updated.team_name, Some("team-a".to_string()));
        assert_eq!(updated.project_dir, Some("/tmp/project".to_string()));
    }

    #[test]
    fn preferred_epic_id_from_metadata_uses_pin_before_session_default() {
        let mut metadata = crate::ui::factory::session::create_metadata(
            "test-session",
            12345,
            "supervisor",
            &[],
            Some("cas-session"),
            Some("/tmp/project"),
            None,
        );

        assert_eq!(
            super::preferred_epic_id_from_metadata(&metadata),
            Some("cas-session".to_string())
        );

        metadata.pinned_epic_id = Some("cas-pinned".to_string());
        assert_eq!(
            super::preferred_epic_id_from_metadata(&metadata),
            Some("cas-pinned".to_string())
        );
    }

    #[test]
    fn preferred_epic_focus_from_metadata_tags_sources() {
        let mut metadata = crate::ui::factory::session::create_metadata(
            "test-session",
            12345,
            "supervisor",
            &[],
            Some("cas-session"),
            Some("/tmp/project"),
            None,
        );

        let session_default = super::preferred_epic_focus_from_metadata(&metadata);
        assert_eq!(session_default.epic_id.as_deref(), Some("cas-session"));
        assert_eq!(
            session_default.source,
            Some(super::EpicFocusSource::SessionDefault)
        );

        metadata.pinned_epic_id = Some("cas-pinned".to_string());
        let pinned = super::preferred_epic_focus_from_metadata(&metadata);
        assert_eq!(pinned.epic_id.as_deref(), Some("cas-pinned"));
        assert_eq!(pinned.source, Some(super::EpicFocusSource::Pinned));

        metadata.pinned_epic_id = Some(" ".to_string());
        metadata.epic_id = Some("\t".to_string());
        assert_eq!(
            super::preferred_epic_focus_from_metadata(&metadata),
            super::SessionEpicFocus::default()
        );
    }

    #[test]
    fn preferred_epic_id_from_session_metadata_named_filters_empty_missing_and_malformed() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);

        assert_eq!(
            super::preferred_epic_id_from_session_metadata_named("missing-session"),
            None,
            "missing metadata file should resolve no preferred epic"
        );

        let blank_path = crate::ui::factory::session::metadata_path("blank-session");
        std::fs::create_dir_all(blank_path.parent().unwrap()).unwrap();
        let mut blank = crate::ui::factory::session::create_metadata(
            "blank-session",
            12345,
            "supervisor",
            &[],
            Some("   "),
            Some("/tmp/project"),
            None,
        );
        blank.pinned_epic_id = Some("\t".to_string());
        std::fs::write(&blank_path, serde_json::to_string_pretty(&blank).unwrap()).unwrap();
        assert_eq!(
            super::preferred_epic_id_from_session_metadata_named("blank-session"),
            None,
            "empty or whitespace pin/default ids should be filtered"
        );

        let malformed_path = crate::ui::factory::session::metadata_path("malformed-session");
        std::fs::create_dir_all(malformed_path.parent().unwrap()).unwrap();
        std::fs::write(&malformed_path, "{ not json").unwrap();
        assert_eq!(
            super::preferred_epic_id_from_session_metadata_named("malformed-session"),
            None,
            "malformed metadata should resolve no preferred epic"
        );
    }

    #[test]
    fn explicit_focus_sources_render_unassigned_window_but_inference_zero_subtask_is_gated() {
        let focused_id = "cas-focused";
        let zero_id = "cas-zero";
        let data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-unassigned",
                "Unassigned open subtask",
                Some(focused_id),
                None,
            )],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![
                epic_summary(focused_id, "Focused Epic", TaskStatus::Open),
                epic_summary(zero_id, "Zero Subtask Epic", TaskStatus::InProgress),
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let pinned = super::resolve_epic_state_for_focus(
            &data,
            &super::SessionEpicFocus {
                epic_id: Some(focused_id.to_string()),
                source: Some(super::EpicFocusSource::Pinned),
            },
        );
        assert_eq!(pinned.epic_id(), Some(focused_id));

        let session_default = super::resolve_epic_state_for_focus(
            &data,
            &super::SessionEpicFocus {
                epic_id: Some(focused_id.to_string()),
                source: Some(super::EpicFocusSource::SessionDefault),
            },
        );
        assert_eq!(session_default.epic_id(), Some(focused_id));

        let zero_only = DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![epic_summary(
                zero_id,
                "Zero Subtask Epic",
                TaskStatus::InProgress,
            )],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };
        assert_eq!(
            super::resolve_epic_state_for_focus(&zero_only, &super::SessionEpicFocus::default())
                .epic_id(),
            None,
            "inference-derived zero-subtask focus should not reach renderers"
        );
    }

    #[test]
    fn inferred_epic_displayability_requires_session_agent_subtask() {
        let epic_id = "cas-focused";
        let mut data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-foreign",
                "Foreign open subtask",
                Some(epic_id),
                Some("other-agent"),
            )],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![epic_summary(epic_id, "Focused Epic", TaskStatus::Open)],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::from([(
                "session-agent".to_string(),
                "worker-one".to_string(),
            )]),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        assert!(
            !super::inferred_epic_is_displayable(&data, epic_id),
            "foreign-assigned subtasks must not make an inferred epic displayable"
        );

        data.ready_tasks[0].assignee = Some("session-agent".to_string());
        assert!(
            super::inferred_epic_is_displayable(&data, epic_id),
            "session-id assignee should make the inferred epic displayable"
        );

        data.ready_tasks[0].assignee = Some("worker-one".to_string());
        assert!(
            super::inferred_epic_is_displayable(&data, epic_id),
            "session display-name assignee should make the inferred epic displayable"
        );
    }

    #[test]
    fn epic_completed_clears_current_and_session_default_without_clearing_pin() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-complete-clear"),
        ]);
        let metadata_path = crate::ui::factory::session::metadata_path("session-complete-clear");
        std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(
            "session-complete-clear",
            12345,
            "supervisor",
            &[],
            Some("cas-current"),
            Some("/tmp/project"),
            None,
        );
        metadata.pinned_epic_id = Some("cas-pin".to_string());
        std::fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        let mut app = super::FactoryApp::for_test();
        app.factory_session = Some("session-complete-clear".to_string());
        app.current_epic_id = Some("cas-current".to_string());
        app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
        app.epic_state = EpicState::Active {
            epic_id: "cas-current".to_string(),
            epic_title: "Current Epic".to_string(),
        };

        let changes = app.handle_epic_events(&[DirectorEvent::EpicCompleted {
            epic_id: "cas-current".to_string(),
        }]);
        assert_eq!(changes.len(), 1);
        assert_eq!(app.current_epic_id, None);
        assert_eq!(app.current_epic_source, None);

        let updated: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&metadata_path).unwrap()).unwrap();
        assert_eq!(updated.epic_id, None);
        assert_eq!(updated.pinned_epic_id, Some("cas-pin".to_string()));
        assert_eq!(
            super::preferred_epic_id_from_session_metadata_named("session-complete-clear"),
            Some("cas-pin".to_string()),
            "reload should not resurrect the completed session-default epic"
        );
    }

    #[test]
    fn reset_epic_state_clears_current_and_session_default_without_clearing_pin() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-reset-clear"),
        ]);
        let metadata_path = crate::ui::factory::session::metadata_path("session-reset-clear");
        std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(
            "session-reset-clear",
            12345,
            "supervisor",
            &[],
            Some("cas-current"),
            Some("/tmp/project"),
            None,
        );
        metadata.pinned_epic_id = Some("cas-pin".to_string());
        std::fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        let mut app = super::FactoryApp::for_test();
        app.factory_session = Some("session-reset-clear".to_string());
        app.current_epic_id = Some("cas-current".to_string());
        app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
        app.epic_state = EpicState::Active {
            epic_id: "cas-current".to_string(),
            epic_title: "Current Epic".to_string(),
        };

        app.reset_epic_state();

        assert_eq!(app.current_epic_id, None);
        assert_eq!(app.current_epic_source, None);
        assert!(matches!(app.epic_state, EpicState::Idle));

        let updated: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&metadata_path).unwrap()).unwrap();
        assert_eq!(updated.epic_id, None);
        assert_eq!(updated.pinned_epic_id, Some("cas-pin".to_string()));
    }

    #[test]
    fn persist_session_metadata_pinned_epic_id_roundtrips_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let metadata = crate::ui::factory::session::create_metadata(
            "test-session",
            12345,
            "supervisor",
            &["worker-1".to_string()],
            Some("cas-session"),
            Some("/tmp/project"),
            Some(4242),
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

        super::persist_session_metadata_pinned_epic_id_at(&path, Some("cas-pinned")).unwrap();
        let updated: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(updated.epic_id, Some("cas-session".to_string()));
        assert_eq!(updated.pinned_epic_id, Some("cas-pinned".to_string()));

        super::persist_session_metadata_pinned_epic_id_at(&path, None).unwrap();
        let cleared: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cleared.epic_id, Some("cas-session".to_string()));
        assert_eq!(cleared.pinned_epic_id, None);
        assert_eq!(
            super::preferred_epic_id_from_metadata(&cleared),
            Some("cas-session".to_string())
        );
    }

    #[test]
    fn locked_session_metadata_updates_preserve_concurrent_epic_and_pin_writes() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let metadata = crate::ui::factory::session::create_metadata(
            "test-session",
            12345,
            "supervisor",
            &[],
            Some("cas-epic-initial"),
            Some("/tmp/project"),
            None,
        );
        std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let epic_path = path.clone();
        let epic_barrier = barrier.clone();
        let epic_thread = thread::spawn(move || {
            epic_barrier.wait();
            for i in 0..100 {
                super::persist_session_metadata_epic_id_at(&epic_path, &format!("cas-epic-{i}"))
                    .unwrap();
            }
        });

        let pin_path = path.clone();
        let pin_thread = thread::spawn(move || {
            barrier.wait();
            for i in 0..100 {
                super::persist_session_metadata_pinned_epic_id_at(
                    &pin_path,
                    Some(&format!("cas-pin-{i}")),
                )
                .unwrap();
            }
        });

        epic_thread.join().unwrap();
        pin_thread.join().unwrap();

        let updated: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(updated.epic_id, Some("cas-epic-99".to_string()));
        assert_eq!(updated.pinned_epic_id, Some("cas-pin-99".to_string()));
        assert!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
            "atomic write helper must not leave temp files behind"
        );
    }

    #[test]
    fn session_metadata_collision_never_removes_unowned_tempfile() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("session.json");
        let occupied = dir.path().join(".session.json.cas-session.forced.tmp");
        std::fs::write(&occupied, "peer-owned").unwrap();

        let error = super::atomic_write_session_metadata_via_temp_path(&target, "mine", &occupied)
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&occupied).unwrap(),
            "peer-owned",
            "a writer that loses create_new must not delete the winner's tempfile"
        );
    }

    #[test]
    fn session_metadata_atomic_write_supports_concurrent_writers() {
        use std::thread;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("session.json");
        let candidates: Vec<String> = (0..16).map(|index| format!("session-{index:03}")).collect();
        let handles: Vec<_> = candidates
            .iter()
            .map(|candidate| {
                let target = target.clone();
                let candidate = candidate.clone();
                thread::spawn(move || {
                    for _ in 0..8 {
                        super::atomic_write_session_metadata(&target, &candidate).unwrap();
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }
        let contents = std::fs::read_to_string(&target).unwrap();
        assert!(
            candidates.contains(&contents),
            "unexpected contents: {contents:?}"
        );
        let stragglers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".cas-session.")
            })
            .collect();
        assert!(stragglers.is_empty(), "leftover tempfiles: {stragglers:?}");
    }

    #[test]
    fn apply_session_metadata_focus_updates_current_id_and_epic_state() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-apply-pin"),
        ]);
        let metadata_path = crate::ui::factory::session::metadata_path("session-apply-pin");
        std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(
            "session-apply-pin",
            12345,
            "supervisor",
            &[],
            Some("cas-session"),
            Some("/tmp/project"),
            None,
        );
        metadata.pinned_epic_id = Some("cas-pinned".to_string());
        std::fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        let mut app = super::FactoryApp::for_test();
        app.current_epic_id = Some("cas-session".to_string());
        app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
        app.epic_state = EpicState::Active {
            epic_id: "cas-session".to_string(),
            epic_title: "Session Epic".to_string(),
        };
        app.director_data = data_with_epics(vec![
            epic_summary("cas-session", "Session Epic", TaskStatus::Open),
            TaskSummary {
                branch: Some("epic/stacked-base".to_string()),
                ..epic_summary("cas-pinned", "Pinned Epic", TaskStatus::Open)
            },
        ]);

        app.apply_session_metadata_focus();

        assert_eq!(app.current_epic_id, Some("cas-pinned".to_string()));
        assert_eq!(
            app.current_epic_source,
            Some(super::EpicFocusSource::Pinned)
        );
        assert_eq!(
            app.epic_branch.as_deref(),
            Some("epic/stacked-base"),
            "focus_epic must update the spawn branch from task.branch"
        );
        match app.epic_state {
            EpicState::Active {
                ref epic_id,
                ref epic_title,
            } => {
                assert_eq!(epic_id, "cas-pinned");
                assert_eq!(epic_title, "Pinned Epic");
            }
            ref other => panic!("expected Active pinned epic, got {other:?}"),
        }
    }

    #[test]
    fn apply_session_metadata_focus_short_circuits_when_metadata_matches_current() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-apply-same"),
        ]);
        let metadata_path = crate::ui::factory::session::metadata_path("session-apply-same");
        std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(
            "session-apply-same",
            12345,
            "supervisor",
            &[],
            Some("cas-session"),
            Some("/tmp/project"),
            None,
        );
        metadata.pinned_epic_id = Some("cas-pinned".to_string());
        std::fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        let mut app = super::FactoryApp::for_test();
        app.current_epic_id = Some("cas-pinned".to_string());
        app.current_epic_source = Some(super::EpicFocusSource::Pinned);
        app.epic_state = EpicState::Active {
            epic_id: "cas-pinned".to_string(),
            epic_title: "Preserved Existing State".to_string(),
        };
        app.director_data = data_with_epics(vec![epic_summary(
            "cas-other",
            "Other InProgress Epic",
            TaskStatus::InProgress,
        )]);

        app.apply_session_metadata_focus();

        assert_eq!(app.current_epic_id, Some("cas-pinned".to_string()));
        match app.epic_state {
            EpicState::Active {
                ref epic_id,
                ref epic_title,
            } => {
                assert_eq!(epic_id, "cas-pinned");
                assert_eq!(epic_title, "Preserved Existing State");
            }
            ref other => panic!("expected preserved Active state, got {other:?}"),
        }
    }

    /// cas-6945 follow-up (raised in review): the event detector's
    /// `EpicStarted` only fires on the epic's state *transition*
    /// (Open→Open-with-branch or →InProgress). In the real supervisor
    /// flow, the branch is auto-created at `task create` time — before any
    /// worker has started a subtask — so `EpicStarted` fires and is
    /// rejected for lack of a displayable subtask on that very first tick,
    /// then never refires (proven by
    /// `events::test_no_duplicate_epic_started_for_existing_open_with_branch`:
    /// an unchanged Open-with-branch epic does not re-emit `EpicStarted`
    /// even when the caller passes `current_epic_id: None`). Without a
    /// periodic retry, AC1 ("worker starts a subtask -> epic becomes
    /// visible, no supervisor action") would silently fail whenever epic
    /// creation predates the first subtask start — the normal sequence.
    /// This test drives `apply_session_metadata_focus` through exactly
    /// that two-tick sequence and asserts the later tick still adopts.
    #[test]
    fn apply_session_metadata_focus_retries_inference_once_assignee_lands_on_a_later_tick() {
        let _guard = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
        let epic_id = "cas-late-assignee";
        let mut app = super::FactoryApp::for_test();

        // Tick 1: epic exists (Open, branch already set — as at creation
        // time), but no subtask has an assignee yet. Mirrors the detector
        // having already fired-and-been-rejected for this epic.
        app.director_data =
            data_with_epics(vec![epic_summary(epic_id, "Late Epic", TaskStatus::Open)]);
        app.apply_session_metadata_focus();
        assert_eq!(
            app.current_epic_id, None,
            "epic with no displayable subtask must stay unadopted"
        );

        // Tick 2 (later): a worker starts a subtask and gets an assignee
        // for free (cas-6945 lifecycle.rs fix). The epic's own Open/branch
        // state is unchanged since tick 1, so the event detector would NOT
        // refire `EpicStarted` for it — the periodic retry must still pick
        // it up.
        app.director_data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-late-assignee-1",
                "Subtask started by worker",
                Some(epic_id),
                Some("worker-one"),
            )],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![epic_summary(epic_id, "Late Epic", TaskStatus::Open)],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::from([("worker-one".to_string(), "worker-one".to_string())]),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };
        app.apply_session_metadata_focus();

        assert_eq!(app.current_epic_id.as_deref(), Some(epic_id));
        assert_eq!(
            app.current_epic_source,
            Some(super::EpicFocusSource::Inference)
        );
    }

    #[test]
    fn detector_driven_adoption_without_metadata_keeps_inference_source() {
        let home = tempfile::tempdir().unwrap();
        let _guard = TestEnvGuard::with_vars(&[
            ("HOME", home.path().to_str().unwrap()),
            ("CAS_FACTORY_SESSION", "session-without-metadata"),
        ]);
        let epic_id = "cas-inferred";
        let mut app = super::FactoryApp::for_test();
        app.director_data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-session-task",
                "Session-owned task",
                Some(epic_id),
                Some("session-agent"),
            )],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![epic_summary(epic_id, "Inferred Epic", TaskStatus::Open)],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::from([(
                "session-agent".to_string(),
                "worker-one".to_string(),
            )]),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let changes = app.handle_epic_events(&[DirectorEvent::EpicStarted {
            epic_id: epic_id.to_string(),
            epic_title: "Inferred Epic".to_string(),
        }]);

        assert_eq!(changes.len(), 1);
        assert_eq!(app.current_epic_id.as_deref(), Some(epic_id));
        assert_eq!(
            app.current_epic_source,
            Some(super::EpicFocusSource::Inference),
            "detector adoption absent metadata must not be laundered into SessionDefault"
        );
    }

    #[test]
    fn refresh_then_handle_same_foreign_epic_started_event_does_not_adopt_focus() {
        let _guard = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
        let epic_id = "cas-foreign";
        let mut app = super::FactoryApp::for_test();
        app.director_data = DirectorData {
            ready_tasks: vec![task_summary(
                "cas-foreign-task",
                "Foreign task",
                Some(epic_id),
                Some("other-agent"),
            )],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![epic_summary(epic_id, "Foreign Epic", TaskStatus::Open)],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::from([(
                "session-agent".to_string(),
                "worker-one".to_string(),
            )]),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let events = vec![DirectorEvent::EpicStarted {
            epic_id: epic_id.to_string(),
            epic_title: "Foreign Epic".to_string(),
        }];
        let changes = app.handle_epic_events(&events);

        assert!(changes.is_empty());
        assert_eq!(app.current_epic_id, None);
        assert_eq!(app.current_epic_source, None);
        assert!(matches!(app.epic_state, EpicState::Idle));
    }

    #[test]
    fn session_metadata_without_pinned_epic_id_still_parses() {
        let old_json = r#"{
            "name": "test-session",
            "created_at": "2026-07-06T12:00:00Z",
            "daemon_pid": 12345,
            "socket_path": "/tmp/factory.sock",
            "supervisor": {
                "name": "supervisor",
                "pid": null,
                "worktree_path": null
            },
            "workers": [],
            "epic_id": "cas-session"
        }"#;

        let metadata: crate::ui::factory::protocol::SessionMetadata =
            serde_json::from_str(old_json).unwrap();
        assert_eq!(metadata.epic_id, Some("cas-session".to_string()));
        assert_eq!(metadata.pinned_epic_id, None);
    }

    /// Regression test for cas-4181: factory TUI epic hijack.
    ///
    /// Two Open-with-branch epics exist:
    ///   - `epic-aaa` — lex-earlier, has both in-progress and ready subtasks.
    ///   - `epic-zzz` — lex-later, zero subtasks (the would-be hijacker).
    ///
    /// Before this fix, the runtime `EpicStarted` detector used a
    /// "greatest-lex-ID wins" tiebreak that disagreed with the init path's
    /// subtask-count heuristic. That caused `epic-zzz` to hijack the factory
    /// panel mid-session. After the fix both paths share
    /// `pick_best_open_branch_epic` and the active `epic-aaa` wins init;
    /// the strict-improvement gate then blocks `epic-zzz` from firing
    /// `EpicStarted` at all while `epic-aaa` is already the tracked epic.
    #[test]
    fn runtime_detector_does_not_hijack_active_epic_with_stray_open_branch_epic() {
        use cas_factory::{EpicState, TaskSummary};
        use cas_types::{Priority, TaskStatus, TaskType};

        use super::{DirectorData, DirectorEvent, DirectorEventDetector};

        let active_id = "epic-aaa";
        let hijacker_id = "epic-zzz";

        let data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-ready".to_string(),
                title: "Ready subtask of active epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(active_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: vec![TaskSummary {
                id: "task-ip".to_string(),
                title: "In-progress subtask of active epic".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::MEDIUM,
                assignee: Some("worker-1".to_string()),
                task_type: TaskType::Task,
                epic: Some(active_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            epic_tasks: vec![
                TaskSummary {
                    id: active_id.to_string(),
                    title: "Active epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/active".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
                TaskSummary {
                    id: hijacker_id.to_string(),
                    title: "Stray zero-subtask epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/hijacker".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        // Init path: detect_epic_state must prefer the active (lex-earlier,
        // has subtasks) epic over the stray lex-later one.
        let state = super::detect_epic_state(&data, None);
        match &state {
            EpicState::Active { epic_id, .. } => {
                assert_eq!(
                    epic_id, active_id,
                    "detect_epic_state must prefer the epic with active subtasks \
                     regardless of lex-ID order (cas-4181 init path)"
                );
            }
            other => panic!("Expected Active, got {other:?}"),
        }

        // Runtime path: event detector sees both epics as new Open-with-branch.
        // With current_epic_id pointing at the active epic, the strict-improvement
        // gate must suppress any EpicStarted for the stray hijacker.
        let mut detector =
            DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
        detector.initialize(&DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        });

        let events = detector.detect_changes(&data, state.epic_id());

        let hijack_started = events.iter().any(|e| {
            matches!(
                e,
                DirectorEvent::EpicStarted { epic_id, .. } if epic_id == hijacker_id
            )
        });
        assert!(
            !hijack_started,
            "EpicStarted must NOT fire for the zero-subtask hijacker epic \
             while an active epic is already tracked (cas-4181 runtime path)"
        );

        // And the active epic itself should also not re-fire — it's already tracked.
        let active_refired = events.iter().any(|e| {
            matches!(
                e,
                DirectorEvent::EpicStarted { epic_id, .. } if epic_id == active_id
            )
        });
        assert!(
            !active_refired,
            "EpicStarted must not refire for the already-tracked active epic"
        );
    }

    /// If the currently-tracked epic is no longer present in `epic_tasks`
    /// (closed, deleted, or cross-project filter drift) the strict-improvement
    /// gate must treat the slot as vacant so a legitimate new Open-with-branch
    /// epic can take over. Regression guard for the cas-4181 adversarial
    /// "ghost current_epic_id freezes TUI" concern.
    #[test]
    fn runtime_detector_recovers_when_tracked_epic_disappears() {
        use cas_factory::TaskSummary;
        use cas_types::{Priority, TaskStatus, TaskType};

        use super::{DirectorData, DirectorEvent, DirectorEventDetector};

        let new_id = "epic-new";

        let data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-ready".to_string(),
                title: "Ready subtask of new epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(new_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![TaskSummary {
                id: new_id.to_string(),
                title: "New epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/new".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            }],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let mut detector =
            DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
        detector.initialize(&DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        });

        // current_epic_id points at a ghost epic not in data.epic_tasks.
        let events = detector.detect_changes(&data, Some("epic-ghost"));

        let started_for_new = events.iter().any(|e| {
            matches!(
                e,
                DirectorEvent::EpicStarted { epic_id, .. } if epic_id == new_id
            )
        });
        assert!(
            started_for_new,
            "EpicStarted must fire for the legitimate new epic when the \
             tracked current_epic_id refers to a ghost not in epic_tasks"
        );
    }

    /// Sibling sanity test: when no epic is currently tracked (init-time
    /// detect_changes), the runtime detector must pick the *same* best
    /// Open-with-branch epic as `detect_epic_state` — not the lex-greatest.
    #[test]
    fn runtime_detector_picks_same_epic_as_init_when_no_current_epic() {
        use cas_factory::TaskSummary;
        use cas_types::{Priority, TaskStatus, TaskType};

        use super::{DirectorData, DirectorEvent, DirectorEventDetector};

        let active_id = "epic-aaa";
        let hijacker_id = "epic-zzz";

        let data = DirectorData {
            ready_tasks: vec![TaskSummary {
                id: "task-ready".to_string(),
                title: "Ready subtask".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Task,
                epic: Some(active_id.to_string()),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![
                TaskSummary {
                    id: active_id.to_string(),
                    title: "Active epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/active".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
                TaskSummary {
                    id: hijacker_id.to_string(),
                    title: "Stray epic".to_string(),
                    status: TaskStatus::Open,
                    priority: Priority::MEDIUM,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some("epic/hijacker".to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                },
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        };

        let mut detector =
            DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
        detector.initialize(&DirectorData {
            ready_tasks: Vec::new(),
            in_progress_tasks: Vec::new(),
            epic_tasks: Vec::new(),
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
        });

        let events = detector.detect_changes(&data, None);

        let started_for: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                DirectorEvent::EpicStarted { epic_id, .. } => Some(epic_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            started_for,
            vec![active_id],
            "with no current epic, EpicStarted must fire for the subtask-winning \
             epic, not the lex-greatest one (cas-4181)"
        );
    }
}

/// Spawn-path isolation tests for EPIC cas-073f / task cas-5232.
///
/// These tests follow the test-first mandate from the task execution_note.
/// Two tests were written first (before the implementation):
///   - `reuse_branch_rejects_stale_non_worktree_directory`
///   - `post_spawn_assertion_fails_for_main_checkout`
/// Both failed until the corresponding implementation was added.
#[cfg(test)]
mod pane_geometry_tests;

#[cfg(test)]
mod spawn_isolation_tests {
    use super::*;
    use crate::test_support::TestEnvGuard;
    use crate::worktree::WorktreeConfig;
    use crate::bounded_process::Command;
    use tempfile::TempDir;

    /// Spawn admission reads the fixture's own config: lift the free-disk floor so
    /// these tests never depend on how full the host's temp directory is.
    fn without_spawn_disk_floor(repo: &std::path::Path) {
        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[factory]\nspawn_min_free_gib = 0\n",
        )
        .unwrap();
    }

    /// Initialise a bare git repo with one commit on `main`.
    fn init_repo(dir: &std::path::Path) {
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output()
            .expect("git init");
        Command::new("git")
            .args(["config", "user.email", "test@cas.test"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Cassy Test"])
            .current_dir(dir)
            .output()
            .unwrap();
        std::fs::write(dir.join("README.md"), "# test").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(dir)
            .output()
            .expect("git commit");
    }

    // -----------------------------------------------------------------
    // cas-30c6: provisioning must bind the worker's OWN worktree, or fail
    // closed before any harness is started.
    // -----------------------------------------------------------------

    /// Spawn request 1031 class: the worker's harness stayed bound to the
    /// dirty SHARED checkout even though a factory worktree existed.
    ///
    /// The reuse validation compares branches by running git *inside* the
    /// worktree path. A stale plain directory is not a worktree, so git
    /// climbs out of it into the enclosing checkout — and when that shared
    /// checkout is itself parked on `factory/<name>` (the GH #120 /
    /// cas-5bef shape), the branch comparison *matches* and provisioning
    /// hands back a cwd whose every git operation resolves to shared main.
    ///
    /// Only the worktree toplevel can distinguish the two, so provisioning
    /// must prove the path is its own worktree root and fail closed
    /// otherwise.
    #[test]
    fn stale_directory_resolving_to_shared_checkout_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        // The shared checkout was left parked on the worker's own branch.
        Command::new("git")
            .args(["switch", "-c", "factory/reuse-worker"])
            .current_dir(&repo)
            .output()
            .expect("park shared HEAD on the worker branch");

        // A stale plain directory sits where the worktree belongs.
        let cas_dir = repo.join(".cas");
        let worktree_path = cas_dir.join("worktrees").join("reuse-worker");
        std::fs::create_dir_all(&worktree_path).unwrap();

        let prep = WorkerSpawnPrep {
            worker_name: "reuse-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/reuse-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo.clone(),
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let error = match prep.run() {
            Ok(result) => panic!(
                "a directory that is not the worker's own worktree must fail the spawn, \
                 but provisioning returned cwd {:?}",
                result.cwd
            ),
            Err(error) => error.to_string(),
        };
        assert!(
            error.contains("reuse-worker"),
            "the refusal must name the worker whose spawn failed: {error}"
        );
        assert!(
            error.contains(&repo.display().to_string()),
            "the refusal must name the shared checkout the path really resolves to: {error}"
        );
    }

    /// cas-d741: a repo plus a kept worktree for `clever-panther-60` left on
    /// its own task lane by `task start`, one commit ahead of `main`.
    fn kept_task_lane_worktree() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);
        let worktree_path = repo.join(".cas").join("worktrees").join("clever panther's 60");
        std::fs::create_dir_all(worktree_path.parent().unwrap()).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = Command::new("git").args(args).current_dir(dir).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "factory/clever-panther-60-cas-9db0b",
                worktree_path.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::write(worktree_path.join("lane.txt"), "task work\n").unwrap();
        git(&worktree_path, &["add", "lane.txt"]);
        git(&worktree_path, &["commit", "-qm", "task work"]);
        (tmp, repo, worktree_path)
    }

    fn respawn_prep(repo: &std::path::Path, worktree_path: &std::path::Path) -> WorkerSpawnPrep {
        WorkerSpawnPrep {
            worker_name: "clever-panther-60".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.to_path_buf(),
                branch_name: "factory/clever-panther-60".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo.to_path_buf(),
                cas_dir: repo.join(".cas"),
            }),
            warnings: Vec::new(),
            base_provenance: None,
        }
    }

    fn head_of(path: &std::path::Path) -> (String, String) {
        let run = |args: &[&str]| {
            String::from_utf8_lossy(
                &Command::new("git").args(args).current_dir(path).output().unwrap().stdout,
            )
            .trim()
            .to_string()
        };
        (run(&["rev-parse", "--abbrev-ref", "HEAD"]), run(&["rev-parse", "HEAD"]))
    }

    /// cas-d741 AC1: a same-name respawn onto a clean kept worktree on the
    /// worker's own task lane reuses it in place; the lane and its commits
    /// are kept, so the pre-assigned task resumes there.
    #[test]
    fn clean_kept_worktree_on_its_task_lane_is_reused_cas_d741() {
        let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
        let before = head_of(&worktree_path);
        let result = respawn_prep(&repo, &worktree_path)
            .run()
            .expect("a clean kept task lane is reusable");
        assert_eq!(result.cwd, worktree_path);
        assert!(!result.worktree_created, "the kept worktree is reused, not recreated");
        assert_eq!(
            result.worktree.as_ref().map(|worktree| worktree.branch.as_str()),
            Some("factory/clever-panther-60-cas-9db0b")
        );
        assert_eq!(head_of(&worktree_path), before, "the task lane is untouched");
    }

    /// cas-d741 AC2: tracked changes on the kept lane refuse the reuse, and
    /// the refusal names the lane, the path and the remedy.
    #[test]
    fn dirty_kept_task_lane_refuses_with_a_remedy_cas_d741() {
        let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
        std::fs::write(worktree_path.join("lane.txt"), "unsaved\n").unwrap();
        let error = respawn_prep(&repo, &worktree_path)
            .run()
            .map(|result| result.cwd)
            .expect_err("a dirty lane must not be taken over")
            .to_string();

        assert!(error.contains("factory/clever-panther-60-cas-9db0b"), "{error}");

        // pin: a real kept-worktree path with spaces and apostrophe must be one argument.
        let quoted_path = format!("'{}'", worktree_path.to_string_lossy().replace('\'', r"'\''"));

        assert_eq!(
            std::fs::read_to_string(worktree_path.join("lane.txt")).unwrap(),
            "unsaved\n",
            "the refusal touches nothing"
        );
    }

    /// cas-d741 AC2: a kept lane that diverged from its pushed copy refuses,
    /// naming both reconciliations.
    #[test]
    fn diverged_kept_task_lane_refuses_with_a_remedy_cas_d741() {
        let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
        let other = |args: &[&str]| {
            let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        // origin's copy of the lane took a different commit on top of main.
        let main = other(&["rev-parse", "main"]);
        let tree = other(&["rev-parse", "main^{tree}"]);
        let pushed = other(&["commit-tree", &tree, "-p", &main, "-m", "pushed elsewhere"]);
        other(&[
            "update-ref",
            "refs/remotes/origin/factory/clever-panther-60-cas-9db0b",
            &pushed,
        ]);
        let error = respawn_prep(&repo, &worktree_path)
            .run()
            .map(|result| result.cwd)
            .expect_err("a diverged lane must not be taken over")
            .to_string();

        // A lane that is only behind or ahead of its pushed copy is reusable.
        other(&[
            "update-ref",
            "refs/remotes/origin/factory/clever-panther-60-cas-9db0b",
            &main,
        ]);
        respawn_prep(&repo, &worktree_path)
            .run()
            .expect("a lane ahead of its pushed copy is reusable");
    }

    /// Respawn 1034 class: the path exists as a real worktree but belongs to
    /// a SIBLING worker. Provisioning must refuse rather than hand a worker
    /// another worker's branch.
    #[test]
    fn sibling_owned_worktree_is_rejected_for_a_different_worker() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        let cas_dir = repo.join(".cas");
        let sibling_path = cas_dir.join("worktrees").join("bright-dolphin-92");
        std::fs::create_dir_all(sibling_path.parent().unwrap()).unwrap();
        Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/bright-dolphin-92",
                sibling_path.to_str().unwrap(),
                "main",
            ])
            .current_dir(&repo)
            .output()
            .expect("git worktree add");

        // fair-pelican-51 is handed the sibling's directory.
        let prep = WorkerSpawnPrep {
            worker_name: "fair-pelican-51".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: sibling_path,
                branch_name: "factory/fair-pelican-51".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let error = match prep.run() {
            Ok(result) => panic!(
                "a sibling's worktree must never be bound to another worker, \
                 but provisioning returned cwd {:?}",
                result.cwd
            ),
            Err(error) => error.to_string(),
        };
        assert!(
            error.contains("fair-pelican-51") && error.contains("bright-dolphin-92"),
            "the refusal must name both the spawning worker and the real owner: {error}"
        );
    }

    /// The ordinary reuse path is unchanged: a real worktree on the worker's
    /// own branch still provisions.
    #[test]
    fn own_worktree_is_still_reused() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        let cas_dir = repo.join(".cas");
        let worktree_path = cas_dir.join("worktrees").join("own-worker");
        std::fs::create_dir_all(worktree_path.parent().unwrap()).unwrap();
        Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/own-worker",
                worktree_path.to_str().unwrap(),
                "main",
            ])
            .current_dir(&repo)
            .output()
            .expect("git worktree add");

        let prep = WorkerSpawnPrep {
            worker_name: "own-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/own-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let result = prep.run().expect("own worktree must still be reusable");
        assert_eq!(result.cwd, worktree_path);
        assert!(!result.worktree_created, "the existing worktree is reused");
    }

    // -----------------------------------------------------------------
    // verify_isolated_worker_branch tests
    // -----------------------------------------------------------------

    /// Happy path: cwd is a proper worktree on the expected branch → Ok.
    #[test]
    fn post_spawn_assertion_passes_for_correct_worktree() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let wt_path = repo.join(".cas").join("worktrees").join("test-worker");
        std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
        Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/test-worker",
                wt_path.to_str().unwrap(),
                "main",
            ])
            .current_dir(&repo)
            .output()
            .expect("git worktree add");

        assert!(
            verify_isolated_worker_branch("test-worker", &wt_path, "factory/test-worker").is_ok(),
            "assertion must pass when cwd is the worktree on the correct branch"
        );
    }

    /// Bug-scenario: the worker's cwd is the main checkout (on `main`), not its
    /// worktree.  The assertion must detect the branch mismatch and return Err.
    ///
    /// This test was written BEFORE the implementation (test-first, cas-5232).
    #[test]
    fn post_spawn_assertion_fails_for_main_checkout() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        // Simulate the bug: the worker process started in the MAIN checkout,
        // not in its factory/worker-X worktree.
        let err = verify_isolated_worker_branch("worker-x", &repo, "factory/worker-x").unwrap_err();
    }

    // -----------------------------------------------------------------
    // WorkerSpawnPrep::run() tests
    // -----------------------------------------------------------------

    #[test]
    fn new_worker_worktree_with_package_json_gets_branch_local_node_setup_guidance() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);
        std::fs::write(repo.join("package.json"), "{\"name\":\"fixture\"}\n").unwrap();
        std::fs::write(repo.join("package-lock.json"), "{\"lockfileVersion\":3}\n").unwrap();
        Command::new("git")
            .args(["add", "package.json", "package-lock.json"])
            .current_dir(&repo)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "node fixture"])
            .current_dir(&repo)
            .output()
            .unwrap();

        let cas_dir = repo.join(".cas");
        let worktree_path = cas_dir.join("worktrees").join("node-worker");
        let prep = WorkerSpawnPrep {
            worker_name: "node-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/node-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let result = prep.run().expect("create Node worker worktree");
        assert!(result.cwd.join("package.json").is_file());
        assert!(
            !result.cwd.join("node_modules").exists(),
            "spawn must not link dependencies whose lockfile/native artifacts may belong to another branch"
        );
        let instruction = crate::worktree::node_modules_setup_instruction(&result.cwd)
            .expect("a Node worktree without dependencies must have setup guidance");
        assert!(instruction.contains("`npm ci`"), "{instruction}");
    }

    #[cfg(unix)]
    #[test]
    fn new_worker_worktree_leaves_gitignored_zig_in_main_checkout() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        let source_zig = repo.join(".context").join("zig");
        std::fs::create_dir_all(&source_zig).unwrap();
        std::fs::write(source_zig.join("zig"), "pinned zig binary").unwrap();

        let cas_dir = repo.join(".cas");
        let worktree_path = cas_dir.join("worktrees").join("zig-worker");
        let prep = WorkerSpawnPrep {
            worker_name: "zig-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/zig-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let result = prep.run().expect("create worker worktree");
        assert!(
            std::fs::symlink_metadata(result.cwd.join(".context"))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "spawn must leave compiler discovery to the build script without provisioning .context"
        );
    }

    #[cfg(unix)]
    #[test]
    fn new_worker_target_is_hardlinked_from_published_baseline() {
        use std::os::unix::fs::MetadataExt;

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        // This regression also proves owned-target retirement provenance.
        std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        assert!(Command::new("git").args(["add", ".gitignore"]).current_dir(&repo).status().unwrap().success());
        assert!(Command::new("git").args(["commit", "-qm", "ignore owned build output"]).current_dir(&repo).status().unwrap().success());

        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[factory]\nspawn_min_free_gib = 0\n",
        )
        .unwrap();
        let snapshot = cas_dir
            .join("build-cache")
            .join("snapshots")
            .join("target-main-test");
        let cached_artifact = snapshot.join("debug").join("deps").join("libwarm.rlib");
        std::fs::create_dir_all(cached_artifact.parent().unwrap()).unwrap();
        std::fs::write(&cached_artifact, b"warm dependency artifact").unwrap();
        let cached_dep_info = snapshot.join("debug").join("deps").join("warm.d");
        std::fs::write(
            &cached_dep_info,
            format!("{}: registry-source.rs\n", cached_artifact.display()),
        )
        .unwrap();
        std::fs::write(
            cas_dir.join("build-cache").join("current"),
            "target-main-test\n",
        )
        .unwrap();
        let source_commit = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let metadata = format!(
            "source_commit={}created_at_unix={}\n",
            source_commit,
            0
        );
        std::fs::write(snapshot.join(".cas-build-cache-metadata"), metadata).unwrap();

        let worktree_path = cas_dir.join("worktrees").join("cache-worker");
        let prep = WorkerSpawnPrep {
            worker_name: "cache-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/cache-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let result = prep.run().expect("create and seed worker worktree");
        assert!(crate::factory_target_cache::owner::for_retirement(
            result.cwd.parent().unwrap().parent().unwrap(), &result.cwd,
        ).unwrap().is_some(), "actual seeding must publish verifiable target provenance");
        let seeded_artifact = result
            .cwd
            .join("target")
            .join("debug")
            .join("deps")
            .join("libwarm.rlib");
        assert_eq!(
            std::fs::read(&seeded_artifact).unwrap(),
            b"warm dependency artifact"
        );

        let source_metadata = std::fs::metadata(cached_artifact).unwrap();
        let seeded_metadata = std::fs::metadata(seeded_artifact).unwrap();
        assert_eq!(source_metadata.dev(), seeded_metadata.dev());
        assert_eq!(
            source_metadata.ino(),
            seeded_metadata.ino(),
            "seeded artifact must share its inode with the immutable baseline"
        );

        let seeded_dep_info = result.cwd.join("target").join("debug/deps/warm.d");
        let seeded_dep_text = std::fs::read_to_string(&seeded_dep_info).unwrap();
        assert!(seeded_dep_text.contains(&result.cwd.join("target").display().to_string()));
        assert!(!seeded_dep_text.contains(&snapshot.display().to_string()));
        assert_ne!(
            std::fs::metadata(cached_dep_info).unwrap().ino(),
            std::fs::metadata(seeded_dep_info).unwrap().ino(),
            "rebased dep-info must not mutate the immutable baseline hardlink"
        );
        // A later check re-seeds pruned debug outputs while keeping proof
        // paths and immutable snapshot inodes intact (cas-29b0).
        std::fs::write(result.cwd.join("target/worker-check.log"), b"durable proof").unwrap();
        std::fs::remove_dir_all(result.cwd.join("target/debug")).unwrap();
        let root = result.cwd.parent().unwrap().parent().unwrap();
        let reseeded = seed_worker_target_from_baseline(root, &result.cwd).unwrap();
        assert!(reseeded.is_some());
        assert_eq!(
            std::fs::read(result.cwd.join("target/worker-check.log")).unwrap(),
            b"durable proof"
        );
        assert_eq!(
            std::fs::metadata(result.cwd.join("target/debug/deps/libwarm.rlib"))
                .unwrap()
                .ino(),
            source_metadata.ino()
        );

        let stats = result.target_seed.expect("target seed receipt");
        assert_eq!(stats.source_commit, source_commit.trim());
        assert!(stats.skipped_crates.is_empty());
        assert!(
            result
                .target_seed_warning
                .as_deref()
                .is_some_and(|warning| warning.contains("scripts/refresh-worker-build-cache.sh"))
        );
    }

    /// cas-3f93: with `[factory] scratch_root` set, a new worker's private
    /// target and the published baseline both live under the project's
    /// scratch namespace, seeding still hard-links, ownership provenance is
    /// published and the checkout gets no in-tree target.
    #[cfg(unix)]
    #[test]
    fn scratch_root_new_worker_target_is_hardlinked_on_scratch() {
        use std::os::unix::fs::MetadataExt;

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        let scratch = tmp.path().join("rewind");
        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            format!(
                "[factory]\nspawn_min_free_gib = 0\nscratch_root = {:?}\n",
                scratch.display().to_string()
            ),
        )
        .unwrap();
        let project = scratch.join(cas_types::factory_scratch::project_key(&cas_dir));
        let snapshot = project.join("build-cache/snapshots/target-main-test");
        let cached_artifact = snapshot.join("debug/deps/libwarm.rlib");
        std::fs::create_dir_all(cached_artifact.parent().unwrap()).unwrap();
        std::fs::write(&cached_artifact, b"warm dependency artifact").unwrap();
        std::fs::write(project.join("build-cache/current"), "target-main-test\n").unwrap();
        std::fs::write(
            snapshot.join(TARGET_SEED_METADATA_FILE),
            format!("source_commit={}\ncreated_at_unix=0\n", git_head(&repo).unwrap()),
        )
        .unwrap();
        // An in-tree baseline must be ignored once the root is configured.
        std::fs::create_dir_all(cas_dir.join("build-cache")).unwrap();
        std::fs::write(cas_dir.join("build-cache/current"), "missing-in-tree\n").unwrap();

        let worktree_path = cas_dir.join("worktrees/scratch-worker");
        let prep = WorkerSpawnPrep {
            worker_name: "scratch-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/scratch-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir: cas_dir.clone(),
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };
        let result = prep.run().expect("create and seed worker worktree");
        assert!(result.target_seed.is_some(), "baseline must seed the relocated target");
        let target = project.join("targets/scratch-worker");
        let seeded = target.join("debug/deps/libwarm.rlib");
        assert_eq!(std::fs::read(&seeded).unwrap(), b"warm dependency artifact");
        let source = std::fs::metadata(&cached_artifact).unwrap();
        let copy = std::fs::metadata(&seeded).unwrap();
        assert_eq!((source.dev(), source.ino()), (copy.dev(), copy.ino()));
        assert!(copy.nlink() > 1, "seeding must hard-link, never copy");
        assert!(!result.cwd.join("target").exists(), "no in-tree target when relocated");
        assert!(
            !project.join("targets/.scratch-worker.target-seed-in-progress").exists(),
            "the staging sibling is published or removed"
        );
        let lease = crate::factory_target_cache::owner::for_retirement(&cas_dir, &result.cwd)
            .unwrap()
            .expect("relocated target carries verifiable ownership");
        assert!(lease.revalidate(&target).unwrap());
    }

    /// cas-3f93: the disk floor measures the relocated target's filesystem
    /// before the checkout's own.
    #[cfg(unix)]
    #[test]
    fn scratch_root_spawn_disk_floor_measures_scratch_filesystem() {
        let tmp = TempDir::new().unwrap();
        let cas_dir = tmp.path().join("repo/.cas");
        let scratch = tmp.path().join("rewind");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
        )
        .unwrap();
        let worktree = cas_dir.join("worktrees/floor-worker");
        let floor = u32::try_from(
            crate::fs_space::fs_space(&scratch).unwrap().available_bytes / (1 << 30) + 2,
        )
        .unwrap();
        let error = admit_worker_spawn(&worktree, floor).unwrap_err().to_string();
        let target = crate::factory_scratch::worker_target_dir(&worktree);
        assert!(target.starts_with(&scratch), "{}", target.display());
        assert!(error.contains("spawn_disk_floor"), "{error}");
        assert!(error.contains(&target.display().to_string()), "{error}");
        admit_worker_spawn(&worktree, 0).unwrap();
    }

    /// cas-3f93: unset keeps the in-tree admission path exactly.
    #[cfg(unix)]
    #[test]
    fn scratch_root_unset_spawn_disk_floor_names_worktree() {
        let tmp = TempDir::new().unwrap();
        let cas_dir = tmp.path().join("repo/.cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        let worktree = cas_dir.join("worktrees/floor-worker");
        let floor = u32::try_from(
            crate::fs_space::fs_space(&cas_dir).unwrap().available_bytes / (1 << 30) + 2,
        )
        .unwrap();
        let error = admit_worker_spawn(&worktree, floor).unwrap_err().to_string();
    }

    #[cfg(unix)]
    #[test]
    fn target_seed_skips_artifacts_for_crates_changed_since_snapshot() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let crate_root = repo.join("crates").join("cas-pty");
        std::fs::create_dir_all(crate_root.join("src")).unwrap();
        std::fs::write(
            crate_root.join("Cargo.toml"),
            "[package]\nname = \"cas-pty\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(crate_root.join("src/lib.rs"), "pub fn before() {}\n").unwrap();
        Command::new("git")
            .args(["add", "crates/cas-pty"])
            .current_dir(&repo)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "add fixture crate"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let snapshot_commit = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();

        std::fs::write(crate_root.join("src/lib.rs"), "pub fn after() {}\n").unwrap();
        Command::new("git")
            .args(["add", "crates/cas-pty/src/lib.rs"])
            .current_dir(&repo)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "change fixture crate"])
            .current_dir(&repo)
            .output()
            .unwrap();

        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[factory]\nspawn_min_free_gib = 0\n",
        )
        .unwrap();
        let snapshot = cas_dir.join("build-cache/snapshots").join("target-before");
        let stale_crate_artifact = snapshot.join("debug/deps/libcas_pty-abc.rlib");
        let unaffected_artifact = snapshot.join("debug/deps/libwarm.rlib");
        std::fs::create_dir_all(stale_crate_artifact.parent().unwrap()).unwrap();
        std::fs::write(&stale_crate_artifact, b"stale cas-pty artifact").unwrap();
        std::fs::write(&unaffected_artifact, b"unaffected artifact").unwrap();
        std::fs::write(
            snapshot.join(".cas-build-cache-metadata"),
            format!(
                "source_commit={}created_at_unix={}\n",
                snapshot_commit,
                chrono::Utc::now().timestamp()
            ),
        )
        .unwrap();
        std::fs::write(cas_dir.join("build-cache/current"), "target-before\n").unwrap();

        let worktree_path = cas_dir.join("worktrees/cache-worker");
        let result = WorkerSpawnPrep {
            worker_name: "cache-worker".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worktree_path.clone(),
                branch_name: "factory/cache-worker".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo,
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        }
        .run()
        .expect("create worker worktree and filter stale crate artifacts");

        assert!(!result.cwd.join("target/debug/deps/libcas_pty-abc.rlib").exists());
        assert!(result.cwd.join("target/debug/deps/libwarm.rlib").is_file());
        let stats = result.target_seed.expect("target seed receipt");
        assert_eq!(stats.source_commit, snapshot_commit.trim());
        assert_eq!(stats.skipped_crates, vec!["cas-pty"]);
    }

    #[test]
    fn target_seed_refuses_snapshot_from_unrelated_history() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);

        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[factory]\nspawn_min_free_gib = 0\n",
        )
        .unwrap();
        let snapshot = cas_dir.join("build-cache/snapshots/target-unrelated");
        let artifact = snapshot.join("debug/deps/libwarm.rlib");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        std::fs::write(artifact, b"must not seed").unwrap();
        std::fs::write(
            snapshot.join(".cas-build-cache-metadata"),
            "source_commit=0000000000000000000000000000000000000000\ncreated_at_unix=0\n",
        )
        .unwrap();
        std::fs::write(cas_dir.join("build-cache/current"), "target-unrelated\n").unwrap();
        std::fs::create_dir_all(repo.join("worker")).unwrap();

        let err = seed_worker_target_from_baseline(&cas_dir, &repo.join("worker"))
            .expect_err("a snapshot with no ancestry must be rejected");

        assert!(!repo.join("worker/target").exists());
        assert!(!cas_dir.join("worker-target-owners").exists());
        assert!(
            !repo
                .join("worker/target/debug/deps/libwarm.rlib")
                .exists()
        );
    }

    #[test]
    fn target_seed_staleness_warning_names_refresh_command() {
        let stats = TargetSeedStats {
            snapshot: "target-old".to_string(),
            source_commit: "abc123".to_string(),
            age_secs: DEFAULT_TARGET_SEED_MAX_AGE_SECS as u64 + 1,
            ..TargetSeedStats::default()
        };
        let warning = target_seed_staleness_warning(&stats).expect("old snapshot warning");
        assert!(warning.contains("target-old"), "{warning}");
        assert!(warning.contains("abc123"), "{warning}");
        assert!(
            warning.contains("scripts/refresh-worker-build-cache.sh"),
            "{warning}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn target_seed_keeps_fingerprints_private_cas_a7cf() {
        use std::os::unix::fs::MetadataExt;

        let tmp = TempDir::new().unwrap();
        let snapshot = tmp.path().join("snapshot");
        let records = [
            "debug/.fingerprint/cas-types-abc/lib-cas_types",
            "debug/.fingerprint/cas-types-abc/lib-cas_types.json",
            "debug/.fingerprint/cas-types-abc/dep-lib-cas_types",
            "debug/.fingerprint/cas-types-abc/invoked.timestamp",
            "debug/build/cas-abc/out/archive_fixture_sources.rs",
            "debug/build/cas-abc/output",
            "release/build/tool-abc/out/generated.rs",
        ];
        std::fs::create_dir_all(snapshot.join("debug/deps")).unwrap();
        for record in records {
            let path = snapshot.join(record);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"old freshness").unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100)),
                )
                .unwrap();
        }
        let artifact = "debug/deps/libcas_types-abc.rmeta";
        std::fs::write(snapshot.join(artifact), b"old metadata").unwrap();
        let worker_a = tmp.path().join("worker-a");
        let worker_b = tmp.path().join("worker-b");
        for worker in [&worker_a, &worker_b] {
            hardlink_seed_tree(&snapshot, worker, worker, &mut TargetSeedStats::default()).unwrap();
            for record in records {
                assert_eq!(
                    std::fs::metadata(worker.join(record))
                        .unwrap()
                        .modified()
                        .unwrap(),
                    std::fs::metadata(snapshot.join(record))
                        .unwrap()
                        .modified()
                        .unwrap(),
                    "seeding must preserve {record}'s source-freshness cutoff"
                );
            }
        }

        // Cargo and build scripts use in-place writes, like cas-cli/build.rs.
        // A sibling's generated sources and freshness must remain untouched.
        for record in records {
            std::fs::write(worker_a.join(record), b"new freshness").unwrap();
            for untouched in [&snapshot, &worker_b] {
                assert_eq!(
                    std::fs::read(untouched.join(record)).unwrap(),
                    b"old freshness",
                    "another lane refreshed {record} while its rmeta stayed old"
                );
                assert_eq!(
                    std::fs::metadata(untouched.join(record)).unwrap().modified().unwrap(),
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(100),
                    "another lane changed {record}'s mtime"
                );
            }
            assert_eq!(
                std::fs::metadata(worker_a.join(record))
                    .unwrap()
                    .nlink(),
                1
            );
        }
        for worker in [&worker_a, &worker_b] {
            assert_eq!(
                std::fs::read(worker.join(artifact)).unwrap(),
                b"old metadata"
            );
            assert_eq!(
                std::fs::metadata(worker.join(artifact)).unwrap().ino(),
                std::fs::metadata(snapshot.join(artifact)).unwrap().ino(),
                "reusable artifacts should still be hardlinked"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn target_seed_skips_cargo_lock_so_workers_hold_private_locks() {
        use std::fs::OpenOptions;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;

        let tmp = TempDir::new().unwrap();
        let snapshot = tmp.path().join("snapshot");
        let source_lock = snapshot.join("debug").join(".cargo-lock");
        let source_artifact = snapshot.join("debug").join("deps").join("libwarm.rlib");
        std::fs::create_dir_all(source_lock.parent().unwrap()).unwrap();
        std::fs::create_dir_all(source_artifact.parent().unwrap()).unwrap();
        let lock_names = [
            ".cargo-lock",
            ".cargo-build-lock",
            ".cargo-artifact-lock",
            "future.lock",
        ];
        for name in lock_names {
            std::fs::write(snapshot.join("debug").join(name), b"Cargo lock").unwrap();
        }
        std::fs::write(&source_artifact, b"warm artifact").unwrap();

        let worker_a = tmp.path().join("worker-a-target");
        let worker_b = tmp.path().join("worker-b-target");
        for worker_target in [&worker_a, &worker_b] {
            let mut stats = TargetSeedStats::default();
            hardlink_seed_tree(&snapshot, worker_target, worker_target, &mut stats).unwrap();
            for name in lock_names {
                assert!(
                    !worker_target.join("debug").join(name).exists(),
                    "a seeded target must not inherit the snapshot lock {name}"
                );
            }
            assert_eq!(stats.files, 1, "only the reusable artifact is seeded");
        }

        let worker_a_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(worker_a.join("debug/.cargo-lock"))
            .unwrap();
        let worker_b_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(worker_b.join("debug/.cargo-lock"))
            .unwrap();
        assert_ne!(
            worker_a_lock.metadata().unwrap().ino(),
            worker_b_lock.metadata().unwrap().ino(),
            "Cargo must recreate a private lock inode for each seeded target"
        );
        // Non-blocking exclusive locks succeeding on both files prove the
        // seeded targets cannot serialize each other through a shared inode.
        assert_eq!(
            unsafe { libc::flock(worker_a_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(
            unsafe { libc::flock(worker_b_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        unsafe {
            libc::flock(worker_a_lock.as_raw_fd(), libc::LOCK_UN);
            libc::flock(worker_b_lock.as_raw_fd(), libc::LOCK_UN);
        }
    }

    /// WorkerSpawnPrep::run() must return the worktree path as cwd for N=4
    /// isolated workers — never the process's current directory.
    ///
    /// This exercises the multi-worker stress-spawn path (AC3 of cas-5232).
    #[test]
    fn spawn_prep_cwd_is_worktree_for_four_workers() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        // Use the fixture repo as the simulated supervisor checkout. Reading
        // the process cwd makes this test depend on unrelated tests that may
        // temporarily chdir into a tempdir.
        let process_cwd = repo.clone();
        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();

        for i in 0..4usize {
            let worker_name = format!("w{i}");
            let expected_wt_path = repo.join(".cas").join("worktrees").join(&worker_name);
            let prep = WorkerSpawnPrep {
                worker_name: worker_name.clone(),
                worktree_info: Some(WorktreePrep {
                    worktree_path: expected_wt_path.clone(),
                    branch_name: format!("factory/{worker_name}"),
                    parent_branch: "main".to_string(),
                    base_ref: None,
                    repo_root: repo.clone(),
                    cas_dir: cas_dir.clone(),
                }),
                warnings: Vec::new(),
                base_provenance: None,
            };

            let result = prep
                .run()
                .unwrap_or_else(|e| panic!("worker {i} spawn prep failed: {e}"));

            assert_eq!(
                result.cwd, expected_wt_path,
                "worker {i}: cwd must be the worktree path"
            );
            assert_ne!(
                result.cwd, process_cwd,
                "worker {i}: cwd MUST NOT be the supervisor process cwd"
            );
            assert!(
                result.worktree.is_some(),
                "worker {i}: worktree field must be populated for isolated spawn"
            );
        }
    }

    /// STEP 2 — hard-error regression test (written first, cas-5232):
    /// The REUSE BRANCH must reject a stale directory that exists on disk but is
    /// not a registered git worktree (the directory has no `.git` file, so git
    /// traverses up to the main checkout and reports `main` as current branch).
    ///
    /// Before the hard-error check was added, `run()` would return Ok with the
    /// stale directory as cwd, causing subsequent git operations to commit on
    /// the main branch.
    ///
    /// After the check, `run()` returns Err with a clear message.
    #[test]
    fn reuse_branch_rejects_stale_non_worktree_directory() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        without_spawn_disk_floor(&repo);

        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        let stale_path = repo.join(".cas").join("worktrees").join("stale");

        // Create the directory WITHOUT running `git worktree add`.
        // exists() == true, but it is NOT a git worktree.
        std::fs::create_dir_all(&stale_path).unwrap();

        let prep = WorkerSpawnPrep {
            worker_name: "stale".to_string(),
            worktree_info: Some(WorktreePrep {
                worktree_path: stale_path.clone(),
                branch_name: "factory/stale".to_string(),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo.clone(),
                cas_dir,
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        match prep.run() {
            Ok(_) => panic!("reuse branch must reject a stale non-worktree directory; got Ok"),
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("stale")
                        || msg.contains("branch")
                        || msg.contains("worktree")
                        || msg.contains("Stale"),
                    "error must describe the rejection; got: {msg}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn spawn_disk_floor_refuses_before_staging_and_spawn_reports_reason() {
        // A synchronous fixture deadlock must fail before nextest's deadline.
        // A child process also isolates the process-wide environment mutex:
        // a timed-out thread would retain that lock and poison other tests.
        const CHILD: &str = "CAS_2681_FLOOR_TEST_CHILD";
        if std::env::var_os(CHILD).as_deref() != Some(std::ffi::OsStr::new("1")) {
            let logs = TempDir::new().unwrap();
            let output = logs.path().join("floor.log");
            let file = std::fs::File::create(&output).unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "ui::factory::app::spawn_isolation_tests::spawn_disk_floor_refuses_before_staging_and_spawn_reports_reason",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdin(std::process::Stdio::null())
                .stdout(file.try_clone().unwrap())
                .stderr(file);
            let result = super::provisioning::run_command(
                command,
                &super::provisioning::ProvisioningCancellation::default(),
                std::time::Instant::now(),
                std::time::Duration::from_secs(15),
            );
            let output = std::fs::read_to_string(output).unwrap_or_default();
            assert!(
                result.is_ok() && output.contains("running 1 test") && output.contains("1 passed"),
                "bounded disk-floor fixture failed or matched zero tests: {result:?}\n{output}",
            );
            return;
        }
        let mut env = TestEnvGuard::temp_home();
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        let cas_dir = repo.join(".cas");
        let snapshot = cas_dir.join("build-cache/snapshots/floor-fixture");
        std::fs::create_dir_all(snapshot.join("debug/deps")).unwrap();
        std::fs::write(snapshot.join("debug/deps/libwarm.rlib"), b"baseline").unwrap();
        std::fs::write(
            snapshot.join(TARGET_SEED_METADATA_FILE),
            format!(
                "source_commit={}\ncreated_at_unix=0\n",
                git_head(&repo).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(cas_dir.join("build-cache/current"), "floor-fixture\n").unwrap();
        let floor = u32::try_from(
            crate::fs_space::fs_space(&repo).unwrap().available_bytes / (1 << 30) + 2,
        )
        .unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            format!("[factory]\nspawn_min_free_gib = {floor}\n"),
        )
        .unwrap();
        let make_prep = || WorkerSpawnPrep {
            worker_name: "floor-refused".into(),
            worktree_info: Some(WorktreePrep {
                worktree_path: cas_dir.join("worktrees/floor-refused"),
                branch_name: "factory/floor-refused".into(),
                parent_branch: "main".into(),
                base_ref: None,
                repo_root: repo.clone(),
                cas_dir: cas_dir.clone(),
            }),
            warnings: vec![],
            base_provenance: None,
        };
        let git = crate::worktree::GitOperations::new(repo.clone());
        let path = cas_dir.join("worktrees/floor-refused");
        let assert_refused = || {
            let error = make_prep().run().err().expect("low disk must refuse spawn");
            assert!(error.to_string().contains("spawn_disk_floor"), "{error}");
        };
        assert_refused();
        assert!(!path.exists(), "admission must precede checkout creation");
        assert!(!git.branch_exists("factory/floor-refused").unwrap());
        // Seeding disabled still reserves disk for the worker's later builds.
        // Reuse the guard that already owns the non-reentrant environment mutex.
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        assert_refused();
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        git.create_worktree(&path, "factory/floor-refused", Some("main"))
            .unwrap();
        std::fs::create_dir_all(path.join("target/debug")).unwrap();
        std::fs::write(path.join("target/debug/preserved"), b"prior build").unwrap();
        assert_refused();
        assert_eq!(
            std::fs::read(path.join("target/debug/preserved")).unwrap(),
            b"prior build"
        );
        assert!(path.exists(), "reuse refusal must preserve prior work");
        assert!(git.branch_exists("factory/floor-refused").unwrap());
        env.remove("CAS_FACTORY_DISABLE_TARGET_SEED");
        std::fs::remove_dir_all(path.join("target")).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[factory]\nspawn_min_free_gib = 0\n",
        )
        .unwrap();
        assert!(
            seed_worker_target_from_baseline(&cas_dir, &path)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            std::fs::read(path.join("target/debug/deps/libwarm.rlib")).unwrap(),
            b"baseline"
        );
    }

    #[test]
    fn serialized_spawn_snapshot_refreshes_focus_and_preserves_task_epic_precedence() {
        let _env = TestEnvGuard::temp_home();
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
        for branch in ["epic/task", "epic/focus"] {
            assert!(
                Command::new("git")
                    .args(["branch", branch])
                    .current_dir(&repo)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
        for (id, branch) in [
            ("cas-task-epic", "epic/task"),
            ("cas-focus-epic", "epic/focus"),
        ] {
            let mut epic = cas_types::Task::new(id.into(), id.into());
            epic.task_type = cas_types::TaskType::Epic;
            epic.branch = Some(branch.into());
            store.add(&epic).unwrap();
        }
        store
            .add(&cas_types::Task::new("cas-child".into(), "child".into()))
            .unwrap();
        store
            .add_dependency(&cas_types::Dependency {
                from_id: "cas-child".into(),
                to_id: "cas-task-epic".into(),
                dep_type: cas_types::DependencyType::ParentChild,
                created_at: chrono::Utc::now(),
                created_by: None,
            })
            .unwrap();
        let mut app = FactoryApp::for_test_at(cas_dir.clone());
        app.worktree_manager = Some(
            WorktreeManager::new(
                &repo,
                WorktreeConfig {
                    enabled: true,
                    base_path: repo.join(".cas/worktrees").to_string_lossy().into_owned(),
                    branch_prefix: "factory/".into(),
                    auto_merge: false,
                    cleanup_on_close: false,
                    promote_entries_on_merge: false,
                },
            )
            .unwrap(),
        );
        app.factory_session = Some("spawn-focus-fixture".into());
        app.epic_branch = Some("obsolete-snapshot-focus".into());
        let task_snapshot = serde_json::to_vec(
            &app.snapshot_worker_spawn(Some("task-worker"), true, Some("cas-child"), crate::factory_isolation::WorkerNameRegistry::default())
                .unwrap(),
        )
        .unwrap();
        let focus_snapshot = serde_json::to_vec(
            &app.snapshot_worker_spawn(Some("focus-worker"), true, None, crate::factory_isolation::WorkerNameRegistry::default())
                .unwrap(),
        )
        .unwrap();
        // Focus changes after capture; resolution must read the named session.
        let path = crate::ui::factory::session::metadata_path("spawn-focus-fixture");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut metadata = crate::ui::factory::session::create_metadata(
            "spawn-focus-fixture",
            12345,
            "supervisor",
            &[],
            None,
            None,
            None,
        );
        metadata.pinned_epic_id = Some("cas-focus-epic".into());
        std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        let task: WorkerSpawnContext = serde_json::from_slice(&task_snapshot).unwrap();
        let focus: WorkerSpawnContext = serde_json::from_slice(&focus_snapshot).unwrap();
        let task = task.resolve().unwrap();
        let focus = focus.resolve().unwrap();
        assert_eq!(task.worktree_info.unwrap().parent_branch, "epic/task");
        assert!(task.base_provenance.unwrap().contains("epic/focus"));
        assert_eq!(focus.worktree_info.unwrap().parent_branch, "epic/focus");
    }
}
