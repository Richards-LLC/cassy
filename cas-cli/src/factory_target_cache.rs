//! Guarded Cargo target-cache pressure reporting and reclamation.
//!
//! Factory worktrees intentionally keep independent Cargo target directories:
//! sharing one target directory across concurrently-mutating branches is not a
//! correctness boundary Cassy can currently prove. This module therefore
//! reclaims only regenerable targets with proven factory ownership, including
//! durable output from removed checkouts, after liveness, recency, containment, and
//! filesystem-watermark checks.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::config::FactoryConfig;

mod lane;
mod named;
mod unknown;
pub(crate) mod legacy;
#[cfg(unix)]
pub(crate) mod owner;
pub(crate) mod parked;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod process_probe;
pub(crate) mod retirement;
pub(crate) mod scratch;
pub use lane::LanePreviewRecord;

const QUARANTINE_PREFIX: &str = ".cas-target-gc-";
const MANAGED_BRANCH_PREFIXES: [&str; 2] = ["epic/", "release/"];
const MANAGED_WORKTREE_PREFIXES: [&str; 2] = ["epic-", "release-"];
pub(crate) const TERMINAL_RECLAIM_COMMAND: &str = "cas factory gc deep-reclaim --target <absolute-path>";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetCachePolicy {
    pub high_watermark_percent: u8,
    pub low_watermark_percent: u8,
    pub min_idle_secs: u64,
    pub retention_count: usize,
}

impl From<&FactoryConfig> for TargetCachePolicy {
    fn from(config: &FactoryConfig) -> Self {
        let high = config.target_cache_high_watermark_percent.clamp(1, 100);
        let low = config
            .target_cache_low_watermark_percent
            .min(high.saturating_sub(1));
        Self {
            high_watermark_percent: high,
            low_watermark_percent: low,
            min_idle_secs: config.target_cache_min_idle_secs,
            retention_count: config.target_cache_retention_count,
        }
    }
}

impl From<FactoryConfig> for TargetCachePolicy {
    fn from(config: FactoryConfig) -> Self {
        Self::from(&config)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheDisposition {
    LiveProcess,
    Indeterminate,
    RecentWrite,
    Retained,
    Eligible,
    Selected,
    OwnershipUncertain,
    OwnershipChanged,
    UnsafePath,
    Reclaimed,
    CleanupError,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetCacheRecord {
    pub path: PathBuf,
    pub worktree: PathBuf,
    pub bytes: u64,
    #[serde(default)]
    pub scan_elapsed_ms: u64,
    pub newest_write_unix_secs: Option<u64>,
    pub disposition: CacheDisposition,
    pub reason: String,
    pub interrupted_cleanup: bool,
    #[serde(skip)]
    ownership: CacheOwnership,
    #[serde(skip)]
    release_warm_on_pressure: bool,
    #[serde(skip)]
    git_admin_dir: Option<PathBuf>,
    #[serde(skip)]
    git_branch: Option<String>,
    #[serde(skip)]
    git_commit: Option<String>,
    /// Bound only by a fresh exact-path inspection; never restored from JSON.
    #[serde(skip)]
    named_identity: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilesystemCapacity {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_percent: u8,
    pub high_watermark_percent: u8,
    pub low_watermark_percent: u8,
    pub pressure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetCacheReport {
    pub schema_version: u32,
    pub filesystem: FilesystemCapacity,
    #[serde(default)]
    pub filesystem_path: PathBuf,
    #[serde(default)]
    pub reserved_builders: usize,
    pub candidate_bytes: u64,
    /// False when the read-only inventory exhausted its scan budget. Bytes
    /// then describe completed scans only, never an exact full-tree total.
    #[serde(default)]
    pub inventory_complete: bool,
    pub selected_bytes: u64,
    pub reclaimed_bytes: u64,
    /// Verifier output atomically queued for deletion, still occupying disk.
    #[serde(default)]
    pub pending_reclaim_bytes: u64,
    pub dry_run: bool,
    pub remediation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_reclaim_command: Option<String>,
    pub caches: Vec<TargetCacheRecord>,
    #[serde(default)]
    pub lane_previews: Vec<LanePreviewRecord>,
}

impl TargetCacheReport {
    pub fn machine_json(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|error| format!(r#"{{"schema_version":1,"error":{error:?}}}"#))
    }
}

#[derive(Debug, Clone)]
struct ScannedCache {
    path: PathBuf,
    worktree: PathBuf,
    bytes: u64,
    scan_elapsed_ms: u64,
    snapshot: Option<legacy::Snapshot>,
    newest_write: Option<SystemTime>,
    interrupted_cleanup: bool,
    unsafe_reason: Option<String>,
    ownership: CacheOwnership,
    git_admin_dir: Option<PathBuf>,
    git_branch: Option<String>,
    git_commit: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CacheOwnership {
    #[default]
    Unknown,
    Durable,
    GitConventionOnly,
}

#[derive(Debug, Clone)]
struct GitWorktreeCandidate {
    path: PathBuf,
    branch: Option<String>,
    commit: Option<String>,
    git_admin_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct GitWorktreeIdentity {
    branch: Option<String>,
    commit: Option<String>,
    git_admin_dir: Option<PathBuf>,
}

/// Fast filesystem-only pressure probe used before a factory starts workers.
pub fn capacity_status(
    repo_root: &Path,
    policy: TargetCachePolicy,
) -> io::Result<FilesystemCapacity> {
    capacity_status_with(repo_root, policy, crate::fs_space::fs_space)
}

pub(crate) fn capacity_status_with(
    root: &Path,
    policy: TargetCachePolicy,
    probe: impl FnOnce(&Path) -> io::Result<crate::fs_space::FsSpace>,
) -> io::Result<FilesystemCapacity> {
    let (total_bytes, available_bytes) = filesystem_capacity_from_space(probe(root)?);
    Ok(capacity_from_bytes(total_bytes, available_bytes, policy))
}

/// Inspect every root/factory-worktree Cargo cache without mutating it.
pub fn inspect(
    cas_root: &Path,
    policy: TargetCachePolicy,
    known_worktree_roots: &[PathBuf],
    live_worktree_roots: &[PathBuf],
    dry_run: bool,
) -> io::Result<TargetCacheReport> {
    inspect_with_probe(
        cas_root,
        policy,
        known_worktree_roots,
        live_worktree_roots,
        dry_run,
        capacity_status,
    )
}

fn inspect_with_probe(
    cas_root: &Path,
    policy: TargetCachePolicy,
    known_worktree_roots: &[PathBuf],
    live_worktree_roots: &[PathBuf],
    dry_run: bool,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
) -> io::Result<TargetCacheReport> {
    inspect_scoped_with_probe(
        cas_root, policy, known_worktree_roots, live_worktree_roots, dry_run, false, probe, None, None,
    )
}

pub(crate) fn inspect_until(cas_root: &Path, policy: TargetCachePolicy,
    known: &[PathBuf], live: &[PathBuf], deadline: Instant) -> io::Result<TargetCacheReport> {
    inspect_scoped_with_probe(cas_root, policy, known, live, true, false, capacity_status, Some(deadline), None)
}

/// Inspect one explicitly named retired worker target.
pub(crate) fn inspect_named(
    cas_root: &Path,
    policy: TargetCachePolicy,
    path: &Path,
    live: &[PathBuf],
    dry_run: bool,
) -> io::Result<TargetCacheReport> {
    named::inspect(cas_root, policy, path, live, dry_run)
}

/// Admission reclaims verified relocated worker and resolved review targets. Keep full factory
/// GC (previews, in-tree caches, traces and artifacts) an explicit operation.
pub(crate) fn reclaim_scratch_for_admission(
    cas_root: &Path,
    policy: TargetCachePolicy,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
) -> io::Result<TargetCacheReport> {
    let review_bytes = crate::factory_review_scratch::reclaim_targets(cas_root, None);
    let mut report = inspect_scoped_with_probe(cas_root, policy, &[], &[], false, true, &probe, None, None)?;
    // Apparent file sizes may include hard-linked seed data. Keep the idle
    // fallback candidates available and stop on measured free space instead.
    for cache in &mut report.caches {
        if report.filesystem.pressure && cache.disposition == CacheDisposition::Eligible {
            cache.disposition = CacheDisposition::Selected;
        }
    }
    report.selected_bytes = report
        .caches
        .iter()
        .filter(|cache| cache.disposition == CacheDisposition::Selected)
        .map(|cache| cache.bytes)
        .sum();
    cleanup_selected_with_capacity(
        cas_root,
        &mut report,
        policy,
        &[],
        None,
        Path::new("/proc"),
        Some(&probe),
    )?;
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(review_bytes);
    Ok(report)
}

/// cas-49163: a worker target unbuilt this long is idle for [`reclaim_idle`],
/// even when the configured pressure-time window is longer.
const IDLE_RECLAIM_SECS: u64 = 30 * 60;

/// cas-49163: reclaim idle relocated worker targets and resolved review walks
/// without waiting for the admission watermark. Runs after every park and on
/// the canonical daemon's retention tick. Selection ignores disk pressure and
/// does not stop at the low watermark; the newest `retention_count` idle
/// caches stay warm, and every ownership, lock and process guard of
/// [`cleanup_selected`] still applies.
pub(crate) fn reclaim_idle(cas_root: &Path) -> io::Result<TargetCacheReport> {
    reclaim_idle_at(cas_root, Path::new("/proc"))
}

pub(crate) fn reclaim_idle_at(cas_root: &Path, proc_root: &Path) -> io::Result<TargetCacheReport> {
    let config = crate::config::Config::load(cas_root)
        .map_err(io::Error::other)?
        .factory();
    let mut policy = TargetCachePolicy::from(&config);
    policy.min_idle_secs = policy.min_idle_secs.min(IDLE_RECLAIM_SECS);
    let review_bytes = crate::factory_review_scratch::reclaim_targets(cas_root, None);
    let mut report =
        inspect_scoped_with_probe(cas_root, policy, &[], &[], false, true, capacity_status, None, None)?;
    for cache in &mut report.caches {
        if cache.disposition == CacheDisposition::Eligible {
            cache.disposition = CacheDisposition::Selected;
            cache.reason = "idle beyond the reclaim window; selected without disk pressure".into();
        }
    }
    report.selected_bytes = report
        .caches
        .iter()
        .filter(|cache| cache.disposition == CacheDisposition::Selected)
        .map(|cache| cache.bytes)
        .sum();
    cleanup_selected_with_capacity(cas_root, &mut report, policy, &[], None, proc_root, None)?;
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(review_bytes);
    if report.reclaimed_bytes > 0 {
        tracing::info!(
            gb_freed = format!("{:.1}", report.reclaimed_bytes as f64 / f64::from(1u32 << 30)),
            review_bytes,
            "idle target caches reclaimed"
        );
    }
    Ok(report)
}

fn inspect_scoped_with_probe(
    cas_root: &Path,
    policy: TargetCachePolicy,
    known_worktree_roots: &[PathBuf],
    live_worktree_roots: &[PathBuf],
    dry_run: bool,
    scratch_only: bool,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
    deadline: Option<Instant>,
    named: Option<&Path>,
) -> io::Result<TargetCacheReport> {
    let repo_root = cas_root.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Cassy root has no repository parent",
        )
    })?;
    let config = crate::config::Config::load(cas_root)
        .map_err(io::Error::other)?
        .factory();
    let filesystem_path = crate::factory_scratch::build_filesystem(cas_root, &config);
    let mut capacity = probe(&filesystem_path, policy)?;
    let reserved_builders = config.max_concurrent_builders;
    capacity.pressure = crate::factory_build_guard::disk_pressure(&capacity, reserved_builders);
    let now = SystemTime::now();
    let deadline = deadline.or_else(|| dry_run.then(|| Instant::now() + Duration::from_secs(8)));
    let mut scanned = discover_caches_scoped(
        repo_root,
        cas_root,
        known_worktree_roots,
        scratch_only,
        deadline,
        named,
    );
    let mut inventory_complete = scanned.iter().all(|cache| cache.snapshot.is_some());
    let canonical_live_roots: HashSet<PathBuf> = live_worktree_roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let report_probe: CacheProcessProbe = if cfg!(target_os = "macos") && named.is_some() {
        |_, _, _, _, _| None
    } else {
        process_block_at
    };

    let mut records = Vec::with_capacity(scanned.len());
    for cache in scanned.drain(..) {
        let newest_write_unix_secs = cache
            .newest_write
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|age| age.as_secs());
        let (disposition, reason) = if let Some(reason) = cache.unsafe_reason {
            (CacheDisposition::UnsafePath, reason)
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            inventory_complete = false;
            (
                CacheDisposition::Indeterminate,
                "report inventory budget exhausted; retained".into(),
            )
        } else if cache.ownership == CacheOwnership::Unknown {
            (
                CacheDisposition::OwnershipUncertain,
                if relocated_target(&cache.worktree, &cache.path) {
                    "scratch target has no verifiable checkout owner; review-only, no automatic adoption or named reclaim".into()
                } else {
                    "unknown owner; review-only. Remediation: manual review, then gc_cleanup reclaim_unknown_target=<exact absolute cache path> force=true dry_run=false; positive quiet window and native/build guards remain mandatory; no ownership adoption".into()
                },
            )
        } else if let Err((disposition, reason)) = cache_admission_at(
            cas_root,
            &cache.worktree,
            &cache.path,
            &canonical_live_roots,
            cache.snapshot.as_ref(),
            false,
            Path::new("/proc"),
            false,
            report_probe,
        ) {
            (disposition, reason)
        } else if cache.newest_write.is_some_and(|modified| {
            now.duration_since(modified).unwrap_or_default()
                < Duration::from_secs(policy.min_idle_secs)
        }) {
            (
                CacheDisposition::RecentWrite,
                format!("newest write is younger than {}s", policy.min_idle_secs),
            )
        } else if cache.ownership == CacheOwnership::GitConventionOnly {
            (
                CacheDisposition::OwnershipUncertain,
                "Git convention proves repository membership but not Cassy ownership; durable provenance is required for cleanup".to_string(),
            )
        } else {
            (
                CacheDisposition::Eligible,
                if legacy::lane_target(cas_root, &cache.worktree, &cache.path) {
                    "stale regenerable Cargo target cache; cleanup will revalidate lane/Cargo/lifetime locks".to_string()
                } else {
                    "stale regenerable Cargo target cache".to_string()
                },
            )
        };
        let release_warm_on_pressure = capacity.pressure
            && disposition == CacheDisposition::Eligible
            && (crate::factory_scratch::removed_worker(cas_root, &cache.worktree)
                && relocated_target(&cache.worktree, &cache.path)
                || legacy::lane_target(cas_root, &cache.worktree, &cache.path)
                    && !relocated_target(&cache.worktree, &cache.path)
                    && legacy::terminal_dead_owner(cas_root, &cache.worktree));
        let named_identity = named.and_then(|_| cache.snapshot.as_ref()?.root_identity());
        records.push(TargetCacheRecord {
            path: cache.path,
            worktree: cache.worktree,
            bytes: cache.bytes,
            scan_elapsed_ms: cache.scan_elapsed_ms,
            newest_write_unix_secs,
            disposition,
            reason,
            interrupted_cleanup: cache.interrupted_cleanup,
            release_warm_on_pressure,
            ownership: cache.ownership,
            git_admin_dir: cache.git_admin_dir,
            git_branch: cache.git_branch,
            git_commit: cache.git_commit,
            named_identity,
        });
    }

    // Never credit deletion on /home against pressure on a scratch mount.
    // Each device gets its own watermark and warm-cache retention decision.
    let main_device = crate::factory_scratch::filesystem_id(&filesystem_path)?;
    let mut devices: HashMap<u64, Vec<TargetCacheRecord>> = HashMap::new();
    for mut record in records {
        match crate::factory_scratch::filesystem_id(&record.path) {
            Ok(device) => devices.entry(device).or_default().push(record),
            Err(error) => {
                record.disposition = CacheDisposition::Indeterminate;
                record.reason = format!("filesystem identity unavailable: {error}");
                devices.entry(main_device).or_default().push(record);
            }
        }
    }
    let mut records = Vec::new();
    for (device, mut group) in devices {
        let status = if device == main_device {
            Ok(capacity.clone())
        } else {
            probe(&group[0].path, policy)
        };
        match status {
            Ok(status) => plan_records(&mut group, &status, policy),
            Err(error) => {
                for record in &mut group {
                    record.disposition = CacheDisposition::Indeterminate;
                    record.reason = format!("filesystem capacity unavailable: {error}");
                }
            }
        }
        records.extend(group);
    }
    records.sort_by(|a, b| a.path.cmp(&b.path));
    let candidate_bytes = records.iter().map(|record| record.bytes).sum();
    let lane_previews =
        if named.is_some() || scratch_only || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Vec::new()
        } else {
            lane::inspect(cas_root, policy, live_worktree_roots)
        };
    let selected_bytes = records
        .iter()
        .filter(|record| record.disposition == CacheDisposition::Selected)
        .map(|record| record.bytes)
        .sum::<u64>()
        .saturating_add(
            lane_previews
                .iter()
                .filter(|preview| preview.disposition == CacheDisposition::Selected)
                .map(|preview| preview.bytes)
                .sum::<u64>(),
        );
    let pending_reclaim_bytes = if named.is_some() { Some(0) } else {
        crate::factory_review_scratch::pending_reclaim_bytes_until(cas_root, deadline)
    };
    inventory_complete &= pending_reclaim_bytes.is_some();
    Ok(TargetCacheReport {
        schema_version: 1,
        filesystem: capacity,
        filesystem_path,
        reserved_builders,
        candidate_bytes,
        inventory_complete,
        selected_bytes,
        reclaimed_bytes: 0,
        pending_reclaim_bytes: pending_reclaim_bytes.unwrap_or(0),
        dry_run,
        remediation: "Review gc_report, then run gc_cleanup force=true dry_run=false; Cassy revalidates ownership, liveness, recency, and path containment immediately before each rename.".to_string(),
        terminal_reclaim_command: None,
        caches: records,
        lane_previews,
    })
}

/// Reclaim the report's selected caches. Each normal `target/` is first
/// atomically renamed to a sibling quarantine directory. An interrupted
/// recursive delete therefore cannot expose a half-deleted target tree to a
/// later Cargo invocation, and the next report rediscovers the quarantine.
pub fn cleanup_selected(
    cas_root: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    live_worktree_roots: &[PathBuf],
) -> io::Result<()> {
    cleanup_selected_with_opt_in(cas_root, report, policy, live_worktree_roots, None)
}

/// An exact path is an explicit reclaim authorization, never ownership proof.
/// Unknown-owner caches otherwise remain review-only.
pub fn cleanup_selected_with_opt_in(
    cas_root: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    live_worktree_roots: &[PathBuf],
    reclaim_unknown_target: Option<&Path>,
) -> io::Result<()> {
    // Real MCP-route tests supply a /proc filesystem fixture at the OS
    // boundary. Production has no request, environment or global override.
    #[cfg(all(test, target_os = "linux"))]
    let fixture_proc = named::fixture_process_root(cas_root);
    #[cfg(all(test, target_os = "linux"))]
    let proc_root = fixture_proc.as_deref().unwrap_or(Path::new("/proc"));
    #[cfg(not(all(test, target_os = "linux")))]
    let proc_root = Path::new("/proc");
    cleanup_selected_using(cas_root, report, policy, live_worktree_roots,
        reclaim_unknown_target, proc_root)
}

#[cfg(target_os = "macos")]
pub(crate) fn deep_reclaim_target(cas_root: &Path, target: &Path) -> io::Result<TargetCacheReport> {
    let config = crate::config::Config::load(cas_root).map_err(io::Error::other)?;
    let policy = TargetCachePolicy::from(config.factory());
    let agents = crate::store::open_agent_store(cas_root).map_err(io::Error::other)?;
    let live = crate::mcp::tools::service::factory_ops::live_target_cache_worktrees(agents.as_ref(), cas_root);
    let mut report = inspect_named(cas_root, policy, target, &live, false)?;
    cleanup_selected_with_opt_in(cas_root, &mut report, policy, &live, Some(target))?;
    Ok(report)
}

fn cleanup_selected_using(
    cas_root: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    live_worktree_roots: &[PathBuf],
    reclaim_unknown_target: Option<&Path>,
    proc_root: &Path,
) -> io::Result<()> {
    cleanup_selected_with_capacity(
        cas_root,
        report,
        policy,
        live_worktree_roots,
        reclaim_unknown_target,
        proc_root,
        None,
    )
}

fn cleanup_selected_with_capacity(
    cas_root: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    live_worktree_roots: &[PathBuf],
    reclaim_unknown_target: Option<&Path>,
    proc_root: &Path,
    capacity_probe: Option<&dyn Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>>,
) -> io::Result<()> {
    let process_probe: CacheProcessProbe = process_block_at;
    #[cfg(target_os = "macos")]
    let process_probe: CacheProcessProbe = if reclaim_unknown_target.is_some() && !report.dry_run {
        |worktree, cache, descriptors, _, _| {
            macos_deep_process_uses(worktree, cache, descriptors).then_some(CacheDisposition::Indeterminate)
        }
    } else {
        process_probe
    };
    let deadline = reclaim_unknown_target.map(|_| Instant::now() + Duration::from_secs(8));
    if let Some(path) = reclaim_unknown_target {
        // Named reclaim never widens into ordinary cache, preview or artifact GC.
        for record in &mut report.caches {
            if record.disposition == CacheDisposition::Selected {
                record.disposition = CacheDisposition::Eligible;
                record.reason = "not named by this exact-path reclaim".into();
            }
        }
        report.selected_bytes = 0;
        let named = report.caches.iter_mut().find(|record| record.path.as_os_str() == path.as_os_str());
        let Some(record) = named else {
            report.remediation = format!("Refused {}: opt-in must name one exact inventoried cache; no paths reclaimed", path.display());
            return Ok(());
        };
        if let Err((disposition, reason)) = named::validate_opt_in(cas_root, record, path, policy, deadline) {
            record.disposition = disposition;
            record.reason = reason;
            return Ok(());
        }
        if report.dry_run {
            record.reason = "review-only: named reclaim requires force=true AND explicit dry_run=false; quiet/build guards are not waived".into();
            return Ok(());
        }
        record.disposition = CacheDisposition::Selected;
        record.reason = "explicit consent for this exact cache; destructive guards pending".into();
        report.selected_bytes = record.bytes;
    } else if report.dry_run {
        return Ok(());
    }
    let lock_path = cas_root.join("target-cache-gc.lock");
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.try_lock_exclusive().map_err(|error| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("another target-cache cleanup owns the GC lock: {error}"),
        )
    })?;

    let canonical_live_roots: HashSet<PathBuf> = live_worktree_roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(policy.min_idle_secs))
        .unwrap_or(UNIX_EPOCH);
    let mut ordinal = 0u64;
    report
        .caches
        .sort_by_key(|record| record.newest_write_unix_secs);
    let low_available = report
        .filesystem
        .total_bytes
        .saturating_mul(u64::from(100 - policy.low_watermark_percent))
        / 100;

    for record in report
        .caches
        .iter_mut()
        .filter(|record| record.disposition == CacheDisposition::Selected)
    {
        if capacity_probe.is_some() && report.filesystem.available_bytes >= low_available {
            record.disposition = CacheDisposition::Eligible;
            record.reason = "low watermark reached by measured free space".into();
            continue;
        }
        let explicit_unknown =
            reclaim_unknown_target.is_some() && record.ownership == CacheOwnership::Unknown;
        if (if let Some(path) = reclaim_unknown_target {
            named::validate_opt_in(cas_root, record, path, policy, deadline).is_err()
        } else {
            !ownership_is_current(cas_root, record)
        }) || record.release_warm_on_pressure
            && !relocated_target(&record.worktree, &record.path)
            && !legacy::terminal_dead_owner(cas_root, &record.worktree)
        {
            record.disposition = CacheDisposition::OwnershipChanged;
            record.reason =
                "cache ownership or terminal-task evidence changed after report; refusing destructive cleanup"
                    .to_string();
            continue;
        }
        let rescanned = scan_cache_until(&record.worktree, &record.path, record.interrupted_cleanup, deadline);
        let Ok(rescanned) = rescanned else {
            record.disposition = CacheDisposition::CleanupError;
            record.reason = "cache vanished or became unreadable during cleanup".to_string();
            continue;
        };
        if let Some(reason) = &rescanned.unsafe_reason {
            record.disposition = CacheDisposition::UnsafePath;
            record.reason = reason.clone();
            continue;
        }
        if cfg!(target_os = "macos")
            && explicit_unknown
            && rescanned.newest_write.is_some_and(|modified| modified > cutoff)
        {
            record.disposition = CacheDisposition::RecentWrite;
            record.reason = format!("newest write is younger than {}s", policy.min_idle_secs);
            continue;
        }
        let mut guard = match cache_admission_at(
            cas_root,
            &rescanned.worktree,
            &rescanned.path,
            &canonical_live_roots,
            rescanned.snapshot.as_ref(),
            true,
            proc_root,
            explicit_unknown,
            process_probe,
        ) {
            Ok(guard) => guard,
            Err((disposition, reason)) => {
                record.disposition = disposition;
                record.reason = reason;
                continue;
            }
        };
        // Pressure may revoke a terminal dead lane's warm reservation. Keep
        // the lane, every Cargo lock and any lifetime lease through deletion
        // on macOS too; readable process evidence is still mandatory.
        if (record.release_warm_on_pressure || reclaim_unknown_target.is_some() && !explicit_unknown)
            && guard.is_none() {
            match rescanned
                .snapshot
                .as_ref()
                .ok_or_else(|| io::Error::other("missing cache snapshot"))
                .and_then(|snapshot| {
                    legacy::acquire(cas_root, &record.worktree, &record.path, snapshot)
                }) {
                Ok(held) => guard = Some(held),
                Err(error) => {
                    record.disposition = CacheDisposition::Indeterminate;
                    record.reason = format!("terminal lane pressure guard refused: {error}");
                    continue;
                }
            }
        }
        let under_guard = if explicit_unknown {
            match scan_cache_until(&record.worktree, &record.path, false, deadline) {
                Ok(scan) => Some(scan),
                Err(error) => {
                    record.disposition = CacheDisposition::Indeterminate;
                    record.reason = format!("quiet-window recheck failed under build guards: {error}");
                    continue;
                }
            }
        } else { None };
        let newest = under_guard.as_ref().unwrap_or(&rescanned);
        if newest
            .newest_write
            .is_some_and(|modified| modified > cutoff)
        {
            record.disposition = CacheDisposition::RecentWrite;
            record.reason = "cache received a write during destructive revalidation".to_string();
            continue;
        }

        if record.release_warm_on_pressure
            && !relocated_target(&record.worktree, &record.path)
            && !legacy::terminal_dead_owner(cas_root, &record.worktree)
            || guard
                .as_ref()
                .is_some_and(|guard| !guard.unchanged(&record.path))
            || guard.is_some()
                && ((!explicit_unknown && !legacy::lane_target(cas_root, &record.worktree, &record.path))
                    || !legacy::registry_allows(cas_root, &record.worktree))
        {
            record.disposition = CacheDisposition::Indeterminate;
            record.reason = "legacy lane guards changed before rename".into();
            continue;
        }
        if let Some(path) = reclaim_unknown_target
            && let Err((disposition, reason)) = named::validate_opt_in(cas_root, record, path, policy, deadline) {
                record.disposition = disposition;
                record.reason = reason;
                continue;
        }
        let descriptors = guard
            .as_ref()
            .map_or_else(Vec::new, legacy::Guard::descriptors);
        let probe_root = probe_root(&record.worktree, &record.path);
        if let Some(disposition) = process_probe(
            probe_root,
            &record.path,
            &descriptors,
            guard.is_some() && !explicit_unknown,
            proc_root,
        ) {
            record.disposition = disposition;
            record.reason = "process evidence changed before rename".into();
            continue;
        }
        ordinal += 1;
        let quarantine = if record.interrupted_cleanup {
            record.path.clone()
        } else {
            let path = if relocated_target(&record.worktree, &record.path) {
                let target_name = record.path.file_name().unwrap_or_default().to_string_lossy();
                record.path.with_file_name(format!(
                    "{QUARANTINE_PREFIX}{target_name}--{}",
                    uuid::Uuid::new_v4()
                ))
            } else {
                record.worktree.join(format!(
                    "{QUARANTINE_PREFIX}{}-{ordinal}",
                    std::process::id()
                ))
            };
            if let Err(error) = fs::rename(&record.path, &path) {
                record.disposition = CacheDisposition::CleanupError;
                record.reason = format!("atomic quarantine rename failed: {error}");
                continue;
            }
            path
        };

        // Close the check→rename window once more. Open file descriptors now
        // resolve through the quarantine path, while a Cargo process that
        // started against the worktree root is visible by cwd/cmdline. If a
        // live user appeared, restore the original name when possible and
        // leave the cache intact either way.
        // With unknown ownership, recheck file writes after the atomic rename
        // too: an in-place artifact rewrite need not change a directory mtime.
        if explicit_unknown {
            let quiet = scan_cache(&record.worktree, &quarantine, true).ok().is_some_and(|scan| {
                scan.unsafe_reason.is_none()
                    && scan.snapshot.as_ref().is_some_and(legacy::Snapshot::admissible)
                    && scan.newest_write.is_some_and(|modified| modified <= cutoff)
            });
            if !quiet {
                if !record.path.exists() { let _ = fs::rename(&quarantine, &record.path); }
                record.disposition = CacheDisposition::RecentWrite;
                record.reason = format!("quiet-window or tree evidence changed after quarantine; cache preserved (quarantine {})", quarantine.display());
                continue;
            }
        }
        let process_block =
            process_probe(probe_root, &quarantine, &descriptors, guard.is_some() && !explicit_unknown, proc_root);
        let guard_changed = guard
            .as_ref()
            .is_some_and(|guard| !guard.unchanged(&quarantine));
        if guard_changed || process_block.is_some() {
            tracing::debug!(guard_changed, ?process_block, "target reclaim blocked after quarantine");
            if !record.interrupted_cleanup && !record.path.exists() {
                let _ = fs::rename(&quarantine, &record.path);
            }
            record.disposition = process_block.unwrap_or(CacheDisposition::Indeterminate);
            record.reason = "guards changed after atomic quarantine rename".to_string();
            continue;
        }

        match fs::remove_dir_all(&quarantine) {
            Ok(()) => {
                record.disposition = CacheDisposition::Reclaimed;
                record.reason = "reclaimed regenerable Cargo artifacts".to_string();
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(record.bytes);
                if let Some(probe) = capacity_probe {
                    report.filesystem = probe(&report.filesystem_path, policy)?;
                }
            }
            Err(error) => {
                record.path = quarantine;
                record.interrupted_cleanup = true;
                record.disposition = CacheDisposition::CleanupError;
                record.reason = format!("quarantined; recursive cleanup interrupted: {error}");
            }
        }
    }
    // cas-cef2: File close alone cannot release a flock inherited by a
    // concurrently forked child; make the operation boundary explicit.
    let previously_reclaimed = report
        .lane_previews
        .iter()
        .filter(|preview| preview.disposition == CacheDisposition::Reclaimed)
        .map(|preview| preview.bytes)
        .sum::<u64>();
    if reclaim_unknown_target.is_none() {
        lane::cleanup(cas_root, &mut report.lane_previews, policy, live_worktree_roots);
    }
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(
        report
            .lane_previews
            .iter()
            .filter(|preview| preview.disposition == CacheDisposition::Reclaimed)
            .map(|preview| preview.bytes)
            .sum::<u64>()
            .saturating_sub(previously_reclaimed),
    );
    FileExt::unlock(&lock)?;
    Ok(())
}

fn plan_records(
    records: &mut [TargetCacheRecord],
    capacity: &FilesystemCapacity,
    policy: TargetCachePolicy,
) {
    let mut eligible: Vec<usize> = records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            (record.disposition == CacheDisposition::Eligible).then_some(index)
        })
        .collect();
    eligible.sort_by_key(|index| std::cmp::Reverse(records[*index].newest_write_unix_secs));
    let retained: Vec<usize> = eligible
        .iter()
        .filter(|index| {
            !records[**index].interrupted_cleanup && !records[**index].release_warm_on_pressure
        })
        .take(policy.retention_count)
        .copied()
        .collect();
    for index in retained {
        records[index].disposition = CacheDisposition::Retained;
        records[index].reason = "retained as one of the newest warm caches".to_string();
    }
    if !capacity.pressure {
        return;
    }

    let target_available = capacity
        .total_bytes
        .saturating_mul(100u64.saturating_sub(policy.low_watermark_percent as u64))
        / 100;
    let mut bytes_needed = target_available.saturating_sub(capacity.available_bytes);
    eligible.sort_by_key(|index| records[*index].newest_write_unix_secs);
    for index in eligible {
        if bytes_needed == 0 || records[index].disposition != CacheDisposition::Eligible {
            continue;
        }
        records[index].disposition = CacheDisposition::Selected;
        records[index].reason = if records[index].release_warm_on_pressure {
            "selected dead lane under pressure; warm reservation released; cleanup revalidates provenance, owner and locks".into()
        } else {
            "selected oldest-first to reach the low watermark".into()
        };
        bytes_needed = bytes_needed.saturating_sub(records[index].bytes);
    }
}

#[cfg(test)]
fn discover_caches(
    repo_root: &Path,
    cas_root: &Path,
    known_worktree_roots: &[PathBuf],
) -> Vec<ScannedCache> {
    discover_caches_scoped(repo_root, cas_root, known_worktree_roots, false, None, None)
}

fn discover_caches_scoped(
    repo_root: &Path,
    cas_root: &Path,
    known_worktree_roots: &[PathBuf],
    scratch_only: bool,
    deadline: Option<Instant>,
    named: Option<&Path>,
) -> Vec<ScannedCache> {
    if let Some(path) = named {
        return named::discover(cas_root, path, deadline);
    }
    let git_worktrees = list_validated_git_worktrees(repo_root);
    let git_identities: HashMap<PathBuf, GitWorktreeIdentity> = git_worktrees
        .iter()
        .map(|worktree| {
            (
                worktree.path.clone(),
                GitWorktreeIdentity {
                    branch: worktree.branch.clone(),
                    commit: worktree.commit.clone(),
                    git_admin_dir: worktree.git_admin_dir.clone(),
                },
            )
        })
        .collect();
    let mut roots = HashMap::from([(repo_root.to_path_buf(), CacheOwnership::Durable)]);
    if let Ok(entries) = fs::read_dir(cas_root.join("worktrees")) {
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                insert_root(&mut roots, path, CacheOwnership::Durable);
            }
        }
    }
    for path in known_worktree_roots.iter().filter(|path| path.exists()) {
        insert_root(&mut roots, path.clone(), CacheOwnership::Durable);
    }
    for worktree in git_worktrees.into_iter().filter(|worktree| {
        worktree.branch.as_deref().is_some_and(|branch| {
            MANAGED_BRANCH_PREFIXES
                .iter()
                .any(|prefix| branch.starts_with(prefix))
        }) || managed_worktree_path(&worktree.path, cas_root)
            || lane::is_preview_path(cas_root, &worktree.path)
    }) {
        // Lane targets are reportable even without provenance, but their
        // checkout lifecycle belongs to the independently locked preview GC.
        let ownership = if managed_worktree_path(&worktree.path, cas_root) {
            CacheOwnership::Durable
        } else {
            CacheOwnership::GitConventionOnly
        };
        insert_root(&mut roots, worktree.path, ownership);
    }
    // A missing admin directory removes Git's ownership authority, even if
    // a stale registry/config row still lists this checkout. Measure it only.
    for (checkout, _) in missing_gitdir_checkouts(cas_root) {
        roots.insert(checkout, CacheOwnership::Unknown);
    }
    let scratch_owners = roots.clone();
    let mut roots: Vec<_> = roots.into_iter().collect();
    roots.sort_by(|left, right| left.0.cmp(&right.0));
    let mut caches = Vec::new();
    for (root, ownership) in roots {
        if scratch_only {
            continue;
        }
        // Preview ownership, recency and lifetime locks are enforced by lane
        // cleanup. Never select the same bytes through ordinary target GC.
        let ownership = if lane::is_preview_path(cas_root, &root) {
            CacheOwnership::GitConventionOnly
        } else {
            ownership
        };
        let git_identity = git_identities.get(&root);
        let target = root.join("target");
        if fs::symlink_metadata(&target).is_ok() {
            let mut cache = scan_cache_until(&root, &target, false, deadline)
                .unwrap_or_else(|error| scan_error_record(root.clone(), target, false, error));
            cache.ownership = ownership;
            cache.git_admin_dir = git_identity.and_then(|identity| identity.git_admin_dir.clone());
            cache.git_branch = git_identity.and_then(|identity| identity.branch.clone());
            cache.git_commit = git_identity.and_then(|identity| identity.commit.clone());
            caches.push(cache);
        }
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(QUARANTINE_PREFIX)
                {
                    let path = entry.path();
                    let mut cache = scan_cache_until(&root, &path, true, deadline)
                        .unwrap_or_else(|error| scan_error_record(root.clone(), path, true, error));
                    cache.ownership = ownership;
                    cache.git_admin_dir =
                        git_identity.and_then(|identity| identity.git_admin_dir.clone());
                    cache.git_branch = git_identity.and_then(|identity| identity.branch.clone());
                    cache.git_commit = git_identity.and_then(|identity| identity.commit.clone());
                    caches.push(cache);
                }
            }
        }
    }
    if let Some(scratch) = crate::factory_scratch::configured_scratch_root(cas_root) {
        let targets =
            cas_types::factory_scratch::project_scratch_dir(&scratch, cas_root).join("targets");
        for entry in fs::read_dir(&targets).into_iter().flatten().flatten() {
            let path = entry.path();
            #[cfg(unix)]
            if owner::slot_key(&path).is_some() { continue; }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let interrupted = name.starts_with(QUARANTINE_PREFIX);
            let worker = if interrupted {
                let Some((worker, suffix)) = name
                    .strip_prefix(QUARANTINE_PREFIX)
                    .and_then(|name| name.rsplit_once("--"))
                else {
                    continue;
                };
                if uuid::Uuid::parse_str(suffix).is_err() {
                    continue;
                }
                worker
            } else {
                &name
            };
            let worktree = cas_root.join("worktrees").join(worker);
            let mut ownership = scratch_owners
                .get(&worktree)
                .copied()
                .unwrap_or(CacheOwnership::Unknown);
            // Previous factory sessions can remove the checkout while leaving
            // private build output. Only an intact external inode/generation
            // record and an idle lifetime lease can supply the missing owner.
            #[cfg(unix)]
            if ownership == CacheOwnership::Unknown
                && relocated_target(&worktree, &path)
                && crate::factory_scratch::removed_worker(cas_root, &worktree)
                && owner::for_gc(cas_root, &worktree, &path).is_ok_and(|lease| lease.is_some())
            {
                ownership = CacheOwnership::Durable;
            }
            let mut cache = scan_cache_until(&worktree, &path, interrupted, deadline)
                .unwrap_or_else(|error| {
                    scan_error_record(worktree.clone(), path, interrupted, error)
                });
            cache.ownership = ownership;
            if let Some(identity) = git_identities.get(&worktree) {
                cache.git_admin_dir = identity.git_admin_dir.clone();
                cache.git_branch = identity.branch.clone();
                cache.git_commit = identity.commit.clone();
            }
            caches.push(cache);
        }
    }
    #[cfg(unix)]
    for entry in fs::read_dir(owner::slot_directory(cas_root)).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(worktree) = owner::slot_worktree(cas_root, &path) else { continue };
        let interrupted = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(QUARANTINE_PREFIX));
        let cache = scan_cache_until(&worktree, &path, interrupted, deadline)
            .unwrap_or_else(|error| scan_error_record(worktree, path, interrupted, error));
        caches.push(cache);
    }
    let retired = cas_root.join("merge-sweeps/assembly-target");
    if !scratch_only && fs::symlink_metadata(&retired).is_ok() {
        let worktree = cas_root.join("merge-sweeps");
        let mut cache = scan_cache_until(&worktree, &retired, false, deadline)
            .unwrap_or_else(|error| scan_error_record(worktree, retired, false, error));
        cache.ownership = CacheOwnership::Unknown;
        caches.push(cache);
    }
    caches
}

fn insert_root(
    roots: &mut HashMap<PathBuf, CacheOwnership>,
    path: PathBuf,
    ownership: CacheOwnership,
) {
    roots
        .entry(path)
        .and_modify(|current| {
            if *current == CacheOwnership::GitConventionOnly && ownership == CacheOwnership::Durable
            {
                *current = ownership;
            }
        })
        .or_insert(ownership);
}

/// Enumerate linked checkouts that may contain factory target caches. Git is
/// the source of truth for detached release worktrees; branch/path filters
/// identify candidates, while durable provenance decides cleanup eligibility.
fn list_validated_git_worktrees(repo_root: &Path) -> Vec<GitWorktreeCandidate> {
    let Some(common_git_dir) = git_common_dir(repo_root) else {
        return Vec::new();
    };
    let worktrees = crate::worktree::GitOperations::new(repo_root.to_path_buf())
        .list_worktrees()
        .unwrap_or_default();
    worktrees
        .into_iter()
        .filter(|worktree| !worktree.is_bare)
        .filter_map(|worktree| {
            let path = if worktree.path.is_absolute() {
                worktree.path
            } else {
                repo_root.join(worktree.path)
            };
            let symlink = fs::symlink_metadata(&path)
                .ok()
                .is_some_and(|metadata| metadata.file_type().is_symlink());
            let git_admin_dir = linked_worktree_admin_dir(&path, &common_git_dir);
            if git_admin_dir.is_none() && !symlink {
                return None;
            }
            Some(GitWorktreeCandidate {
                path,
                branch: worktree.branch,
                commit: worktree.commit,
                git_admin_dir,
            })
        })
        .collect()
}

/// Older factory checkouts can sit directly under .cas as well as worktrees/.
/// A deleted Git common directory makes them invisible to `git worktree list`.
/// Inventory only: missing Git metadata does not prove the checkout has no WIP.
pub(crate) fn missing_gitdir_checkouts(
    cas_root: &std::path::Path,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    let mut found = Vec::new();
    for root in [cas_root.to_path_buf(), cas_root.join("worktrees")] {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let checkout = entry.path();
            if let Some(target) = missing_gitdir_checkout(cas_root, &checkout) {
                found.push((checkout, target));
            }
        }
    }
    found.sort();
    found
}

/// Validate one supported checkout's missing Git metadata without enumerating siblings.
fn missing_gitdir_checkout(cas_root: &Path, checkout: &Path) -> Option<PathBuf> {
    if checkout.parent() != Some(cas_root)
        && checkout.parent() != Some(cas_root.join("worktrees").as_path()) {
        return None;
    }
    let metadata = fs::symlink_metadata(checkout).ok()?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() { return None; }
    let marker = checkout.join(".git");
    let metadata = fs::symlink_metadata(&marker).ok()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() { return None; }
    let contents = fs::read_to_string(marker).ok()?;
    let target = contents.trim().strip_prefix("gitdir: ")?;
    if target.is_empty() { return None; }
    let target = checkout.join(target);
    matches!(target.try_exists(), Ok(false)).then_some(target)
}

fn git_common_dir(repo_root: &Path) -> Option<PathBuf> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = std::str::from_utf8(&output.stdout).ok()?.trim();
    let path = Path::new(raw);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    };
    path.canonicalize().ok()
}

/// Return the validated Git admin directory for a linked checkout.
/// A path replaced by a symlink is left for `scan_cache` to report as unsafe,
/// while a regular path without Git's linked-worktree marker is omitted.
fn linked_worktree_admin_dir(path: &Path, common_git_dir: &Path) -> Option<PathBuf> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return None;
    };
    if metadata.file_type().is_symlink() {
        return None;
    }
    if !metadata.is_dir() {
        return None;
    }
    let git_file = path.join(".git");
    let Ok(git_metadata) = fs::symlink_metadata(&git_file) else {
        return None;
    };
    if git_metadata.file_type().is_symlink() || !git_metadata.is_file() {
        return None;
    }
    let Ok(contents) = fs::read_to_string(git_file) else {
        return None;
    };
    let Some(raw_git_dir) = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
    else {
        return None;
    };
    let git_dir = Path::new(raw_git_dir);
    let git_dir = if git_dir.is_absolute() {
        git_dir.to_path_buf()
    } else {
        path.join(git_dir)
    };
    let Ok(git_dir) = git_dir.canonicalize() else {
        return None;
    };
    let Ok(worktrees_dir) = common_git_dir.join("worktrees").canonicalize() else {
        return None;
    };
    if git_dir.parent() != Some(worktrees_dir.as_path()) {
        return None;
    }
    let Ok(admin_gitdir) = fs::read_to_string(git_dir.join("gitdir")) else {
        return None;
    };
    let admin_gitdir = admin_gitdir.trim();
    let admin_gitdir = Path::new(admin_gitdir);
    let admin_gitdir = if admin_gitdir.is_absolute() {
        admin_gitdir.to_path_buf()
    } else {
        git_dir.join(admin_gitdir)
    };
    let Ok(admin_gitdir) = admin_gitdir.canonicalize() else {
        return None;
    };
    let Ok(checkout_gitdir) = path.join(".git").canonicalize() else {
        return None;
    };
    (admin_gitdir == checkout_gitdir).then_some(git_dir)
}

fn managed_worktree_path(path: &Path, cas_root: &Path) -> bool {
    let Some(parent) = path.parent().and_then(|parent| parent.canonicalize().ok()) else {
        return false;
    };
    let Ok(cas_root) = cas_root.canonicalize() else {
        return false;
    };
    parent == cas_root
        && path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            MANAGED_WORKTREE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
}

fn ownership_is_current(cas_root: &Path, record: &TargetCacheRecord) -> bool {
    if matches!(
        record.ownership,
        CacheOwnership::Unknown | CacheOwnership::GitConventionOnly
    ) {
        return false;
    }
    let Some(expected_git_admin_dir) = record.git_admin_dir.as_ref() else {
        return true;
    };
    let Some(repo_root) = cas_root.parent() else {
        return false;
    };
    let Ok(expected_worktree) = record.worktree.canonicalize() else {
        return false;
    };
    list_validated_git_worktrees(repo_root)
        .into_iter()
        .any(|worktree| {
            let Some(git_admin_dir) = worktree.git_admin_dir else {
                return false;
            };
            let Ok(path) = worktree.path.canonicalize() else {
                return false;
            };
            path == expected_worktree
                && git_admin_dir == *expected_git_admin_dir
                && worktree.branch.as_ref() == record.git_branch.as_ref()
                && worktree.commit.as_ref() == record.git_commit.as_ref()
        })
}

fn scan_error_record(
    worktree: PathBuf,
    path: PathBuf,
    interrupted_cleanup: bool,
    error: io::Error,
) -> ScannedCache {
    ScannedCache {
        path,
        worktree,
        bytes: 0,
        scan_elapsed_ms: 0,
        snapshot: None,
        newest_write: None,
        interrupted_cleanup,
        unsafe_reason: Some(format!("scan failed closed: {error}")),
        ownership: CacheOwnership::Durable,
        git_admin_dir: None,
        git_branch: None,
        git_commit: None,
    }
}

/// Only the configured project namespace and exact worker name are managed.
/// Quarantines encode their worker and a UUID and stay beside the target.
fn relocated_target(worktree: &Path, path: &Path) -> bool {
    let Some(root) = cas_types::factory_scratch::managed_worktree_store(worktree) else {
        return false;
    };
    #[cfg(unix)]
    if owner::slot_key(path).is_some() {
        return owner::slot_worktree(root, path).as_deref() == Some(worktree);
    }
    #[cfg(not(unix))]
    let _ = root;
    let target = crate::factory_scratch::worker_target_dir(worktree);
    if target == worktree.join("target") || path.parent() != target.parent() {
        return false;
    }
    if path == target {
        return true;
    }
    let Some(worker) = worktree.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(&format!("{QUARANTINE_PREFIX}{worker}--")))
        .is_some_and(|suffix| uuid::Uuid::parse_str(suffix).is_ok())
}

fn scan_cache(worktree: &Path, path: &Path, interrupted_cleanup: bool) -> io::Result<ScannedCache> {
    scan_cache_until(worktree, path, interrupted_cleanup, None)
}

fn scan_cache_until(
    worktree: &Path,
    path: &Path,
    interrupted_cleanup: bool,
    deadline: Option<Instant>,
) -> io::Result<ScannedCache> {
    let started = Instant::now();
    let relocated = relocated_target(worktree, path);
    let worktree_metadata = fs::symlink_metadata(worktree);
    let missing_scratch_owner = relocated
        && worktree_metadata
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    if !missing_scratch_owner && worktree_metadata.as_ref().is_err() {
        return Err(worktree_metadata.unwrap_err());
    }
    if worktree_metadata
        .as_ref()
        .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_dir())
    {
        return Ok(ScannedCache {
            path: path.to_path_buf(),
            worktree: worktree.to_path_buf(),
            bytes: 0,
            scan_elapsed_ms: 0,
            snapshot: None,
            newest_write: None,
            interrupted_cleanup,
            unsafe_reason: Some("worktree root is a symlink or not a directory".to_string()),
            ownership: CacheOwnership::Durable,
            git_admin_dir: None,
            git_branch: None,
            git_commit: None,
        });
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(ScannedCache {
            path: path.to_path_buf(),
            worktree: worktree.to_path_buf(),
            bytes: 0,
            scan_elapsed_ms: 0,
            snapshot: None,
            newest_write: None,
            interrupted_cleanup,
            unsafe_reason: Some("cache root is a symlink or not a directory".to_string()),
            ownership: CacheOwnership::Durable,
            git_admin_dir: None,
            git_branch: None,
            git_commit: None,
        });
    }
    let canonical_worktree = if missing_scratch_owner {
        worktree.to_path_buf()
    } else {
        worktree.canonicalize()?
    };
    let canonical_path = path.canonicalize()?;
    let allowed_name = path.file_name().is_some_and(|name| {
        name == "target" || name == "assembly-target" || name.to_string_lossy().starts_with(QUARANTINE_PREFIX)
    });
    if !(relocated && canonical_path == path)
        && (!allowed_name || canonical_path.parent() != Some(canonical_worktree.as_path()))
    {
        return Ok(ScannedCache {
            path: path.to_path_buf(),
            worktree: canonical_worktree,
            bytes: 0,
            scan_elapsed_ms: 0,
            snapshot: None,
            newest_write: None,
            interrupted_cleanup,
            unsafe_reason: Some("cache path escaped its exact worktree parent".to_string()),
            ownership: CacheOwnership::Durable,
            git_admin_dir: None,
            git_branch: None,
            git_commit: None,
        });
    }

    if relocated && canonical_path != path {
        return Err(io::Error::other("scratch target has a symlinked ancestor"));
    }
    let mut snapshot = legacy::Snapshot::new();
    let mut bytes = 0u64;
    let mut newest_write = metadata.modified().ok();
    for entry in WalkDir::new(&canonical_path).follow_links(false) {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "report inventory budget exhausted; size and idle evidence incomplete",
            ));
        }
        let entry = entry.map_err(io::Error::other)?;
        let metadata = entry.metadata().map_err(io::Error::other)?;
        snapshot.record(&canonical_path, &entry, &metadata)?;
        if metadata.is_file() {
            bytes = bytes.saturating_add(metadata.len());
        }
        if let Ok(modified) = metadata.modified() {
            newest_write = Some(newest_write.map_or(modified, |current| current.max(modified)));
        }
    }
    Ok(ScannedCache {
        path: canonical_path,
        worktree: canonical_worktree,
        bytes,
        scan_elapsed_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        snapshot: Some(snapshot),
        newest_write,
        interrupted_cleanup,
        unsafe_reason: None,
        ownership: CacheOwnership::Durable,
        git_admin_dir: None,
        git_branch: None,
        git_commit: None,
    })
}

type CacheProcessProbe = fn(&Path, &Path, &[i32], bool, &Path) -> Option<CacheDisposition>;

fn cache_admission_at(
    cas_root: &Path,
    worktree: &Path,
    cache: &Path,
    live: &HashSet<PathBuf>,
    snapshot: Option<&legacy::Snapshot>,
    lock: bool,
    proc_root: &Path,
    explicit_unknown: bool,
    process_probe: CacheProcessProbe,
) -> Result<Option<legacy::Guard>, (CacheDisposition, String)> {
    if live.contains(worktree) {
        return Err((
            CacheDisposition::LiveProcess,
            "fresh registered owner with matching live PID".into(),
        ));
    }
    if explicit_unknown {
        let snapshot = snapshot
            .filter(|snapshot| snapshot.admissible())
            .ok_or_else(|| {
                (
                    CacheDisposition::UnsafePath,
                    "unsafe unknown-cache snapshot".into(),
                )
            })?;
        if let Some(disposition) = process_probe(worktree, cache, &[], false, proc_root) {
            return Err((
                disposition,
                "native process/handle evidence does not prove the unknown cache idle".into(),
            ));
        }
        if !lock {
            return Ok(None);
        }
        let guard =
            legacy::acquire_explicit(cas_root, worktree, cache, snapshot).map_err(|error| {
                (
                    CacheDisposition::Indeterminate,
                    format!("unknown-cache build guard refused: {error}"),
                )
            })?;
        if let Some(disposition) =
            process_probe(worktree, cache, &guard.descriptors(), false, proc_root)
        {
            return Err((
                disposition,
                "process evidence changed under unknown-cache build guard".into(),
            ));
        }
        return Ok(Some(guard));
    }
    // Relocated output uses the same lane/Cargo guards on every Unix host.
    // A marked target must also prove its durable generation/lifetime lease.
    #[cfg(unix)]
    if relocated_target(worktree, cache) {
        legacy::owner_gate(cas_root, worktree)?;
        let snapshot = snapshot
            .filter(|snapshot| snapshot.admissible())
            .ok_or_else(|| {
                (
                    CacheDisposition::UnsafePath,
                    "unsafe scratch target snapshot".into(),
                )
            })?;
        if !lock && (owner::slot_key(cache).is_some() || cache.join(owner::MARKER).exists()) {
            let _lease = owner::for_gc(cas_root, worktree, cache)
                .and_then(|lease| {
                    lease.ok_or_else(|| io::Error::other("missing scratch target provenance"))
                })
                .map_err(|error| {
                    (
                        if error.kind() == io::ErrorKind::WouldBlock {
                            CacheDisposition::LiveProcess
                        } else {
                            CacheDisposition::Indeterminate
                        },
                        error.to_string(),
                    )
                })?;
        }
        // cas-49163: a relocated target is in use only by a process using the
        // target itself (cargo's lock, rustc output, a test binary). A worker's
        // MCP server or shell working in the checkout does not keep it warm.
        if let Some(disposition) =
            process_probe(cache, cache, &[], cfg!(target_os = "linux"), proc_root)
        {
            return Err((
                disposition,
                "scratch target process evidence does not establish idle".into(),
            ));
        }
        if !lock {
            return Ok(None);
        }
        let guard = legacy::acquire(cas_root, worktree, cache, snapshot).map_err(|error| {
            (
                CacheDisposition::Indeterminate,
                format!("scratch target build guard refused: {error}"),
            )
        })?;
        if let Some(disposition) = process_probe(
            cache,
            cache,
            &guard.descriptors(),
            cfg!(target_os = "linux"),
            proc_root,
        ) {
            return Err((
                disposition,
                "process evidence changed under scratch target build guards".into(),
            ));
        }
        return Ok(Some(guard));
    }
    #[cfg(target_os = "linux")]
    {
        linux_cache_admission_scanned(cas_root, worktree, cache, proc_root, snapshot, lock)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cas_root, snapshot, lock);
        if let Some(disposition) = process_probe(worktree, cache, &[], false, proc_root) {
            Err((
                disposition,
                "process evidence does not establish idle".into(),
            ))
        } else {
            Ok(None)
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
fn linux_cache_admission(
    cas_root: &Path,
    worktree: &Path,
    cache: &Path,
    proc_root: &Path,
) -> Result<Option<legacy::Guard>, (CacheDisposition, String)> {
    let scanned = scan_cache(worktree, cache, false)
        .map_err(|error| (CacheDisposition::Indeterminate, error.to_string()))?;
    linux_cache_admission_scanned(
        cas_root,
        worktree,
        cache,
        proc_root,
        scanned.snapshot.as_ref(),
        true,
    )
}

#[cfg(target_os = "linux")]
fn linux_cache_admission_scanned(
    cas_root: &Path,
    worktree: &Path,
    cache: &Path,
    proc_root: &Path,
    snapshot: Option<&legacy::Snapshot>,
    lock: bool,
) -> Result<Option<legacy::Guard>, (CacheDisposition, String)> {
    use process_probe::Evidence;
    let evidence = process_probe::linux_evidence_many(proc_root, worktree, cache, &[]);
    if let Evidence::Live { pid, field } = evidence {
        return Err((
            CacheDisposition::LiveProcess,
            format!("positive process evidence: pid={pid:?} field={field}"),
        ));
    }
    if legacy::lane_target(cas_root, worktree, cache) {
        legacy::owner_gate(cas_root, worktree)?;
        let snapshot = snapshot
            .filter(|snapshot| snapshot.admissible())
            .ok_or_else(|| {
                (
                    CacheDisposition::Indeterminate,
                    "unsafe or missing cache snapshot".into(),
                )
            })?;
        if !lock {
            if matches!(evidence, Evidence::Opaque { pid: None }) {
                return Err((
                    CacheDisposition::Indeterminate,
                    "process table unavailable".into(),
                ));
            }
            return Ok(None); // Preview never creates or acquires build locks.
        }
        let guard = legacy::acquire(cas_root, worktree, cache, snapshot).map_err(|error| {
            (
                CacheDisposition::Indeterminate,
                format!("legacy lane guard refused: {error}"),
            )
        })?;
        if let Some(disposition) =
            linux_process_block(proc_root, worktree, cache, &guard.descriptors(), true)
        {
            return Err((
                disposition,
                "process evidence changed under legacy lane guard".into(),
            ));
        }
        return Ok(Some(guard));
    }
    if matches!(evidence, Evidence::Opaque { .. }) {
        return Err((
            CacheDisposition::Indeterminate,
            "opaque process evidence; target is outside guarded worker-lane policy".into(),
        ));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn linux_process_block(
    proc_root: &Path,
    worktree: &Path,
    cache: &Path,
    descriptors: &[i32],
    guarded: bool,
) -> Option<CacheDisposition> {
    match process_probe::linux_evidence_many(proc_root, worktree, cache, descriptors) {
        process_probe::Evidence::Idle => None,
        process_probe::Evidence::Live { .. } => Some(CacheDisposition::LiveProcess),
        process_probe::Evidence::Opaque { pid: Some(_) } if guarded => None,
        process_probe::Evidence::Opaque { .. } => Some(CacheDisposition::Indeterminate),
    }
}

/// Process-evidence prefix for `cache`: the cache itself for a relocated
/// target (it shares nothing with the checkout), else the owning checkout.
/// After a quarantine rename the original path stays a probed prefix.
fn probe_root<'a>(worktree: &'a Path, cache: &'a Path) -> &'a Path {
    if relocated_target(worktree, cache) { cache } else { worktree }
}

fn process_block_at(
    worktree: &Path,
    cache: &Path,
    descriptors: &[i32],
    guarded: bool,
    proc_root: &Path,
) -> Option<CacheDisposition> {
    #[cfg(target_os = "linux")]
    {
        linux_process_block(proc_root, worktree, cache, descriptors, guarded)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (guarded, proc_root);
        process_uses_many(worktree, cache, descriptors).then_some(CacheDisposition::Indeterminate)
    }
}

/// Private review directories use the same native process probe as retired
/// worker output. Positive evidence and unavailable process inventory retain it.
pub(crate) fn review_output_in_use(path: &Path, lease: &fs::File) -> bool {
    #[cfg(unix)]
    let descriptors = {
        use std::os::fd::AsRawFd;
        vec![lease.as_raw_fd()]
    };
    #[cfg(not(unix))]
    let descriptors = {
        let _ = lease;
        Vec::new()
    };
    #[cfg(target_os = "linux")]
    {
        process_probe::linux_uses_many_owned(Path::new("/proc"), path, path, &descriptors, true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        process_uses_many(path, path, &descriptors)
    }
}

/// A retention sweep shares one deadline across all native process probes.
/// Unavailable or truncated evidence keeps the directory.
pub(crate) fn review_output_in_use_until(path: &Path, lease: &fs::File, deadline: std::time::Instant) -> bool {
    std::time::Instant::now() >= deadline || review_output_in_use(path, lease)
}

fn live_process_uses(worktree: &Path, cache: &Path) -> bool {
    process_uses(worktree, cache, None)
}

fn process_uses(worktree: &Path, cache: &Path, own_lock_fd: Option<i32>) -> bool {
    let descriptors: Vec<_> = own_lock_fd.into_iter().collect();
    process_uses_many(worktree, cache, &descriptors)
}

#[cfg(target_os = "macos")]
fn macos_deep_process_uses(worktree: &Path, cache: &Path, own_lock_fds: &[i32]) -> bool {
    #[cfg(test)]
    assert!(std::env::var_os(NO_LSOF_TEST_CHILD).is_none(), "deep inventory entered from a non-interactive route");
    // Unknown/inaccessible evidence must preserve the cache. Include fd fields
    // to exempt precisely the eviction lock, while keeping this process's
    // executable, mappings and every other output handle visible.
    let Ok(output) = crate::bounded_process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-F0pfn"])
        .output()
    else {
        tracing::debug!("cannot launch deep process inventory");
        return true;
    };
    if !output.status.success() || !output.stderr.is_empty() {
        tracing::debug!(status = %output.status, stderr_bytes = output.stderr.len(), "deep process inventory unavailable");
        return true;
    }
    if lsof_uses_many(&output.stdout, worktree, cache, own_lock_fds) {
        tracing::debug!("deep process inventory found live output or incomplete evidence");
        return true;
    }
    macos_process_arguments_use(worktree, cache)
}

#[cfg(all(test, target_os = "macos"))]
const NO_LSOF_TEST_CHILD: &str = "CAS_A46C_NO_LSOF_TEST_CHILD";

#[cfg(all(test, target_os = "macos"))]
fn run_test_in_lsof_denied_child() -> bool {
    if std::env::var_os(NO_LSOF_TEST_CHILD).is_some() {
        return false;
    }
    let test = std::thread::current();
    let output = crate::bounded_process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)(deny process-exec (literal \"/usr/sbin/lsof\"))"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test.name().unwrap(), "--nocapture"])
        .env(NO_LSOF_TEST_CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_process_ids() -> io::Result<Vec<libc::pid_t>> {
    let mut pids = vec![0 as libc::pid_t; 1024];
    loop {
        // SAFETY: the PID buffer is valid for the supplied byte length.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                std::mem::size_of_val(pids.as_slice()) as libc::c_int,
            )
        };
        if count <= 0 {
            tracing::warn!(error = %io::Error::last_os_error(), "cannot list macOS processes");
            return Err(io::Error::last_os_error());
        }
        if (count as usize) < pids.len() {
            pids.truncate(count as usize);
            break;
        }
        if pids.len() >= 65_536 {
            tracing::warn!(count, "macOS process inventory may be truncated");
            return Err(io::Error::other("macOS process inventory may be truncated"));
        }
        pids.resize(pids.len() * 2, 0);
    }
    Ok(pids)
}

#[cfg(target_os = "macos")]
fn macos_process_arguments_use(worktree: &Path, cache: &Path) -> bool {
    let Ok(pids) = macos_process_ids() else {
        return true;
    };
    let own_pid = std::process::id() as libc::pid_t;
    if !pids.contains(&own_pid) || pids.iter().any(|&pid| pid < 0) {
        tracing::warn!("macOS process inventory is incomplete");
        return true;
    }
    let uid = unsafe { libc::geteuid() };
    macos_argv_evidence_blocks(
        pids.into_iter().filter(|&pid| pid != 0 && pid != own_pid),
        worktree,
        cache,
        |pid| crate::cli::factory::wedged::process_commandline(pid as u32),
        |pid| macos_unreadable_process_is_irrelevant(pid, uid),
    )
}

#[cfg(target_os = "macos")]
fn macos_argv_evidence_blocks(
    pids: impl IntoIterator<Item = libc::pid_t>,
    worktree: &Path,
    cache: &Path,
    read_argv: impl Fn(libc::pid_t) -> Option<Vec<u8>>,
    irrelevant: impl Fn(libc::pid_t) -> bool,
) -> bool {
    let references_output = |pid, argv: &[u8]| {
        let found = process_arguments_use(argv, worktree, cache);
        if found {
            tracing::warn!(pid, "macOS process arguments reference a fenced cache path");
        }
        found
    };
    let mut deferred = Vec::new();
    for pid in pids {
        match read_argv(pid) {
            Some(argv) if references_output(pid, &argv) => return true,
            Some(_) => {}
            None if irrelevant(pid) => {}
            None => deferred.push(pid),
        }
    }
    deferred.into_iter().any(|pid| {
        match read_argv(pid) {
            Some(argv) => references_output(pid, &argv),
            None if irrelevant(pid) => false,
            None => {
                tracing::warn!(pid, "cannot establish macOS process argument evidence");
                true
            }
        }
    })
}

#[cfg(target_os = "macos")]
fn macos_unreadable_process_is_irrelevant(pid: libc::pid_t, uid: libc::uid_t) -> bool {
    #[repr(C)]
    struct ProcBsdShortInfo {
        _ids: [u32; 3],
        status: u32,
        _comm: [libc::c_char; libc::MAXCOMLEN],
        _flags: u32,
        uid: libc::uid_t,
        _remaining_ids_and_reserved: [u32; 6],
    }

    const PROC_PIDT_SHORTBSDINFO: libc::c_int = 13;
    let mut info = std::mem::MaybeUninit::<ProcBsdShortInfo>::uninit();
    let size = std::mem::size_of::<ProcBsdShortInfo>() as libc::c_int;
    let read = unsafe {
        // arg=1 includes cached BSD records after the live process/task has
        // disappeared (cas-da95: caffeinate, argv EINVAL, live lookup ESRCH).
        // Only a live process can keep using output.
        libc::proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, info.as_mut_ptr().cast(), size)
    };
    if read == size {
        let info = unsafe { info.assume_init() };
        if info.status == libc::SZOMB || info.uid != uid {
            return true;
        }
    } else {
        let error = io::Error::last_os_error();
        if read == 0 && error.raw_os_error() == Some(libc::ESRCH) {
            return true;
        }
        tracing::warn!(pid, read, expected = size, %error,
            "macOS live process identity evidence is unreadable");
    }
    let probe = unsafe { libc::kill(pid, 0) };
    probe == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(all(unix, any(target_os = "macos", test)))]
fn process_arguments_use(argv: &[u8], worktree: &Path, cache: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let matches_path = |bytes: &[u8]| {
        let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
        path.is_absolute() && (path.starts_with(worktree) || path.starts_with(cache))
    };
    argv.split(|byte| *byte == 0).any(|arg| {
        if arg.starts_with(b"/") {
            matches_path(arg)
        } else {
            matches_path(arg.strip_prefix(b"@").unwrap_or_default())
                || arg.split(|byte| *byte == b'=').skip(1).any(matches_path)
        }
    })
}

#[cfg(all(test, unix))]
fn lsof_uses(output: &[u8], worktree: &Path, cache: &Path, own_lock_fd: Option<i32>) -> bool {
    let descriptors: Vec<_> = own_lock_fd.into_iter().collect();
    lsof_uses_many(output, worktree, cache, &descriptors)
}

#[cfg(all(unix, any(target_os = "macos", test)))]
fn lsof_uses_many(output: &[u8], worktree: &Path, cache: &Path, own_lock_fds: &[i32]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut pid = None;
    let mut fd = None;
    for field in output.split(|byte| *byte == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        match field.first() {
            Some(b'p') => {
                pid = std::str::from_utf8(&field[1..])
                    .ok()
                    .and_then(|value| value.parse::<u32>().ok());
                fd = None;
                if pid.is_none() {
                    return true;
                }
            }
            Some(b'f') => {
                fd = std::str::from_utf8(&field[1..])
                    .ok()
                    .and_then(|value| value.parse::<i32>().ok());
            }
            Some(b'n') => {
                if pid.is_none() {
                    return true;
                }
                if pid == Some(std::process::id())
                    && fd.is_some_and(|fd| own_lock_fds.contains(&fd))
                {
                    continue;
                }
                let path = Path::new(std::ffi::OsStr::from_bytes(&field[1..]));
                if path.starts_with(worktree) || path.starts_with(cache) {
                    return true;
                }
            }
            _ => {}
        }
    }
    pid.is_none()
}

#[cfg(target_os = "linux")]
fn process_uses_many(worktree: &Path, cache: &Path, own_lock_fds: &[i32]) -> bool {
    process_probe::linux_uses_many(Path::new("/proc"), worktree, cache, own_lock_fds)
}

#[cfg(not(target_os = "linux"))]
fn process_uses_many(_worktree: &Path, _cache: &Path, _own_lock_fds: &[i32]) -> bool {
    true
}

fn capacity_from_bytes(
    total_bytes: u64,
    available_bytes: u64,
    policy: TargetCachePolicy,
) -> FilesystemCapacity {
    let used = total_bytes.saturating_sub(available_bytes);
    let used_percent = if total_bytes == 0 {
        100
    } else {
        (((used as u128) * 100 + total_bytes as u128 - 1) / total_bytes as u128).min(100) as u8
    };
    FilesystemCapacity {
        total_bytes,
        available_bytes,
        used_percent,
        high_watermark_percent: policy.high_watermark_percent,
        low_watermark_percent: policy.low_watermark_percent,
        pressure: used_percent >= policy.high_watermark_percent,
    }
}

#[cfg(all(test, unix))]
fn filesystem_capacity(path: &Path) -> io::Result<(u64, u64)> {
    crate::fs_space::fs_space(path).map(filesystem_capacity_from_space)
}

fn filesystem_capacity_from_space(space: crate::fs_space::FsSpace) -> (u64, u64) {
    (space.total_bytes, space.available_bytes)
}

#[cfg(all(test, not(unix)))]
fn filesystem_capacity(_path: &Path) -> io::Result<(u64, u64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "target-cache capacity reporting requires statvfs",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn reclamation_available() -> bool {
        // No process can reference this fresh, nonexistent output path. A live
        // result means the native process table cannot establish idle safely.
        let probe = tempfile::tempdir().unwrap();
        let path = probe.path().join("nonexistent-output");
        let available = !live_process_uses(&path, &path);
        if !available {
            eprintln!(
                "RECLAIM PROOF UNAVAILABLE: native process evidence is unreadable; asserting preservation only"
            );
        }
        available
    }

    pub(super) fn git(repo: &Path, args: &[&str]) {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git must be available for worktree discovery coverage");
        assert!(
            output.status.success(),
            "git command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn policy() -> TargetCachePolicy {
        TargetCachePolicy {
            high_watermark_percent: 80,
            low_watermark_percent: 60,
            min_idle_secs: 60,
            retention_count: 1,
        }
    }

    fn record(name: &str, bytes: u64, newest: u64) -> TargetCacheRecord {
        TargetCacheRecord {
            path: PathBuf::from(format!("/repo/.cas/worktrees/{name}/target")),
            worktree: PathBuf::from(format!("/repo/.cas/worktrees/{name}")),
            bytes,
            scan_elapsed_ms: 0,
            newest_write_unix_secs: Some(newest),
            disposition: CacheDisposition::Eligible,
            reason: String::new(),
            interrupted_cleanup: false,
            ownership: CacheOwnership::Durable,
            release_warm_on_pressure: false,
            git_admin_dir: None,
            git_branch: None,
            git_commit: None,
            named_identity: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scratch_root_gc_inventories_and_reclaims_dead_targets_cas_9725() {
        let env = crate::test_support::TestEnvGuard::temp_home();
        let repo = env.home().join("repo");
        let cas = repo.join(".cas");
        let scratch = env.home().join("separate-scratch");
        fs::create_dir_all(cas.join("worktrees")).unwrap();
        fs::write(
            cas.join("config.toml"),
            format!(
                "[factory]\nmax_concurrent_builders = 4\nscratch_root = {:?}\n",
                scratch.display().to_string()
            ),
        )
        .unwrap();
        let mut targets = Vec::new();
        for (name, age) in [("old", 300), ("warm", 200), ("live", 100)] {
            let worker = cas.join("worktrees").join(name);
            fs::create_dir_all(&worker).unwrap();
            fs::write(worker.join("source.txt"), "keep source").unwrap();
            drop(owner::acquire(&cas, &worker).unwrap().unwrap());
            let target = crate::factory_scratch::worker_target_dir(&worker);
            fs::create_dir_all(target.join("debug")).unwrap();
            fs::write(target.join("debug/.cargo-lock"), "").unwrap();
            fs::write(target.join("debug/output"), vec![0u8; 32]).unwrap();
            let time = filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(age));
            for entry in WalkDir::new(&target).contents_first(true) {
                filetime::set_file_mtime(entry.unwrap().path(), time).unwrap();
            }
            targets.push((worker, target));
        }
        // A held lifetime lease protects output even without a registry row.
        let _live_lease = owner::acquire(&cas, &targets[2].0).unwrap().unwrap();
        let live = Vec::new();
        let orphan = targets[0].1.parent().unwrap().join("missing-checkout");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("output"), vec![0u8; 32]).unwrap();
        let unmanaged = scratch.join("verify-leftover");
        fs::create_dir_all(&unmanaged).unwrap();
        fs::write(unmanaged.join("evidence"), "review only").unwrap();
        let policy = TargetCachePolicy {
            high_watermark_percent: 85,
            low_watermark_percent: 75,
            min_idle_secs: 60,
            retention_count: 1,
        };
        // Below the watermark, but four builders cannot reserve 40 GiB.
        let probe = |path: &Path, policy| {
            assert_eq!(path, scratch, "GC must probe the admission filesystem");
            Ok(capacity_from_bytes(
                100 * 1024u64.pow(3),
                16 * 1024u64.pow(3),
                policy,
            ))
        };
        let mut report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
        assert_eq!(report.filesystem_path, scratch);
        assert_eq!(report.filesystem.used_percent, 84);
        assert!(
            report.filesystem.pressure,
            "projected admission pressure must trigger GC"
        );
        let dispositions: Vec<_> = targets
            .iter()
            .map(|(_, path)| {
                report
                    .caches
                    .iter()
                    .find(|record| record.path == *path)
                    .unwrap_or_else(|| {
                        panic!("scratch target missing from inventory: {}", path.display())
                    })
                    .disposition
            })
            .collect();
        assert_eq!(
            dispositions,
            [
                CacheDisposition::Selected,
                CacheDisposition::Retained,
                CacheDisposition::LiveProcess
            ]
        );
        assert!(report.caches.iter().all(|record| record.bytes >= 32));
        assert_eq!(report.caches.iter().find(|record| record.path == orphan).unwrap().disposition,
            CacheDisposition::OwnershipUncertain);
        let cargo = OpenOptions::new().read(true).write(true).open(targets[0].1.join("debug/.cargo-lock")).unwrap();
        cargo.lock_exclusive().unwrap();
        cleanup_selected(&cas, &mut report, policy, &live).unwrap();
        assert!(targets[0].1.exists(), "contended Cargo output must survive");
        drop(cargo);
        report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
        cleanup_selected(&cas, &mut report, policy, &live).unwrap();
        assert!(!targets[0].1.exists(), "dead scratch target must be reclaimed");
        assert!(report.reclaimed_bytes >= 32);
        assert!(targets[1].1.exists(), "warm cache retained");
        assert!(targets[2].1.exists(), "live cache retained");
        assert_eq!(fs::read_to_string(targets[0].0.join("source.txt")).unwrap(), "keep source");
        assert_eq!(fs::read_to_string(unmanaged.join("evidence")).unwrap(), "review only");
        assert!(orphan.exists(), "unknown checkout must remain review-only");
        // A live owner's lifetime lease survives its checkout disappearing.
        fs::remove_dir_all(&targets[2].0).unwrap();
        let mut live_missing = inspect_with_probe(&cas, policy, &[], &[], false, probe).unwrap();
        cleanup_selected(&cas, &mut live_missing, policy, &[]).unwrap();
        assert!(
            targets[2].1.exists(),
            "live output must survive a missing checkout"
        );
        // Idle workers may release their build lease while their registered
        // process remains alive. Session age never removes that protection.
        drop(_live_lease);
        let mut registered = cas_types::Agent::new("live-id".into(), "live".into());
        registered.pid = Some(std::process::id());
        registered.pid_starttime = crate::mcp::daemon::read_pid_starttime(std::process::id());
        registered.metadata.insert("clone_path".into(), targets[2].0.display().to_string());
        registered.metadata.insert("factory_session".into(), "previous-session".into());
        crate::store::open_agent_store(&cas).unwrap().register(&registered).unwrap();
        let mut live_missing = inspect_with_probe(&cas, policy, &[], &[], false, probe).unwrap();
        cleanup_selected(&cas, &mut live_missing, policy, &[]).unwrap();
        assert!(targets[2].1.exists(), "a registered live owner must retain its unleased target");
        // An expired inventory budget retains every unmeasured cache.
        let partial = discover_caches_scoped(&repo, &cas, &[], false, Some(Instant::now()), None);
        assert!(!partial.is_empty());
        assert!(
            partial
                .iter()
                .all(|cache| cache.snapshot.is_none() && cache.bytes == 0)
        );
        // Resume an interrupted scratch quarantine without crossing devices.
        let quarantine = targets[1].1.with_file_name(format!("{QUARANTINE_PREFIX}warm--{}", uuid::Uuid::new_v4()));
        fs::rename(&targets[1].1, &quarantine).unwrap();
        report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
        assert_eq!(report.caches.iter().find(|record| record.path == quarantine).unwrap().disposition,
            CacheDisposition::Selected);
        cleanup_selected(&cas, &mut report, policy, &live).unwrap();
        assert!(!quarantine.exists(), "interrupted scratch quarantine must be reclaimed");
        let rendered = crate::factory_scratch::render_relocated(&cas);
        assert!(rendered.contains(&unmanaged.display().to_string()), "unmanaged scratch review item absent: {rendered}");
    }

    /// cas-49163: without disk pressure, an idle worker target is reclaimed
    /// past 30 minutes even though the configured window is 2 hours, despite an
    /// unreadable process and an MCP server working in its checkout. A test
    /// binary running from a target, a recent build and the newest idle cache
    /// are kept.
    #[cfg(target_os = "linux")]
    #[test]
    fn idle_reclaim_frees_quiet_targets_without_pressure_cas_49163() {
        use std::os::unix::fs::symlink;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let cas = env.home().join("repo/.cas");
        let scratch = env.home().join("scratch");
        fs::create_dir_all(cas.join("worktrees")).unwrap();
        fs::write(
            cas.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
        )
        .unwrap();
        let mut targets = Vec::new();
        for (name, minutes) in [("recent", 10), ("warm", 35), ("idle", 45), ("busy", 60)] {
            let worker = cas.join("worktrees").join(name);
            fs::create_dir_all(&worker).unwrap();
            drop(owner::acquire(&cas, &worker).unwrap().unwrap());
            let target = crate::factory_scratch::worker_target_dir(&worker);
            fs::create_dir_all(target.join("debug/deps")).unwrap();
            fs::write(target.join("debug/.cargo-lock"), "").unwrap();
            fs::write(target.join("debug/deps/integration-1"), vec![0u8; 32]).unwrap();
            let time = filetime::FileTime::from_system_time(
                SystemTime::now() - Duration::from_secs(minutes * 60),
            );
            for entry in WalkDir::new(&target).contents_first(true) {
                filetime::set_file_mtime(entry.unwrap().path(), time).unwrap();
            }
            targets.push((worker, target));
        }
        // Fake process table: an unreadable (other user's) process, an MCP
        // server working in the idle checkout, and a test binary of `busy`.
        let proc_root = env.home().join("proc");
        let busy_binary = targets[3].1.join("debug/deps/integration-1");
        for (pid, cwd, exe) in [
            (4_000_001, None, None),
            (4_000_002, Some(targets[2].0.clone()), Some(PathBuf::from("/usr/bin/cas"))),
            (4_000_003, Some(PathBuf::from("/")), Some(busy_binary)),
        ] {
            let process = proc_root.join(pid.to_string());
            fs::create_dir_all(process.join("fd")).unwrap();
            fs::write(process.join("stat"), format!("{pid} (fixture) S 0 0 0 0 0 0")).unwrap();
            fs::write(process.join("cmdline"), b"fixture\0").unwrap();
            fs::write(process.join("maps"), b"").unwrap();
            for (link, path) in [("cwd", cwd), ("exe", exe)] {
                match path {
                    Some(path) => symlink(path, process.join(link)).unwrap(),
                    None => fs::create_dir(process.join(link)).unwrap(),
                }
            }
        }

        let report = reclaim_idle_at(&cas, &proc_root).unwrap();

        let disposition = |target: &Path| {
            report.caches.iter().find(|record| record.path == target).unwrap().disposition
        };
        assert_eq!(
            targets.iter().map(|(_, target)| disposition(target)).collect::<Vec<_>>(),
            [
                CacheDisposition::RecentWrite,
                CacheDisposition::Retained,
                CacheDisposition::Reclaimed,
                CacheDisposition::LiveProcess,
            ]
        );
        assert!(!targets[2].1.exists(), "idle target must be deleted");
        assert!(report.reclaimed_bytes >= 32);
        for index in [0, 1, 3] {
            assert!(targets[index].1.join("debug/deps/integration-1").exists());
        }
        assert!(targets[2].0.exists(), "the checkout itself is never touched");
    }

    #[cfg(unix)]
    #[test]
    fn lsof_output_handles_paths_process_identity_and_unknown_evidence_cas_29b0() {
        let cache = Path::new("/repo with spaces/target/debug");
        let other = std::process::id() + 1;
        let artifact = format!("p{other}\0\nf18\0n/repo with spaces/target/debug/output\0");
        assert!(lsof_uses(artifact.as_bytes(), cache, cache, Some(17)));
        assert!(!lsof_uses(
            b"p42\0\nf18\0n/repo with spaces/target/debugger/unrelated\0",
            cache,
            cache,
            None
        ));
        let own_lock = format!(
            "p{}\0\nf17\0n/repo with spaces/target/debug/.cargo-lock\0",
            std::process::id()
        );
        assert!(!lsof_uses(own_lock.as_bytes(), cache, cache, Some(17)));
        assert!(lsof_uses(own_lock.as_bytes(), cache, cache, None));
        let own_output = format!("{own_lock}\nf18\0n/repo with spaces/target/debug/output\0");
        assert!(lsof_uses(own_output.as_bytes(), cache, cache, Some(17)));
        let own_exe = format!("{own_lock}\nftxt\0n/repo with spaces/target/debug/binary\0");
        assert!(lsof_uses(own_exe.as_bytes(), cache, cache, Some(17)));
        assert!(lsof_uses(b"", cache, cache, Some(17)));
        assert!(lsof_uses(b"pinvalid\0", cache, cache, Some(17)));
        assert!(process_arguments_use(b"cargo\0--target-dir\0/repo with spaces/target/debug/output\0", cache, cache));
        assert!(process_arguments_use(b"cargo\0--target-dir=/repo with spaces/target/debug\0", cache, cache));
        assert!(!process_arguments_use(b"cargo\0--target-dir=/repo with spaces/target/debugger\0/nested/repo with spaces/target/debug\0", cache, cache));
        assert!(!process_arguments_use(b"sleep\0--quiet\0", cache, cache));

        #[cfg(target_os = "macos")]
        {
            let gone = std::cell::Cell::new(false);
            assert!(!macos_argv_evidence_blocks(
                [42, 43], cache, cache,
                |pid| (pid == 43).then(|| { gone.set(true); b"sleep\0".to_vec() }),
                |_| gone.get(),
            ));
            assert!(macos_argv_evidence_blocks([42], cache, cache, |_| None, |_| false));
        }
    }

    #[test]
    fn watermark_and_retention_select_oldest_until_low_watermark() {
        let capacity = capacity_from_bytes(1_000, 100, policy());
        let mut records = vec![record("old", 250, 10), record("new", 300, 20)];
        plan_records(&mut records, &capacity, policy());
        assert_eq!(records[0].disposition, CacheDisposition::Selected);
        assert_eq!(records[1].disposition, CacheDisposition::Retained);
    }

    #[test]
    fn no_pressure_never_selects_an_eligible_cache() {
        let capacity = capacity_from_bytes(1_000, 500, policy());
        let mut records = vec![record("old", 400, 10)];
        plan_records(
            &mut records,
            &capacity,
            TargetCachePolicy {
                retention_count: 0,
                ..policy()
            },
        );
        assert_eq!(records[0].disposition, CacheDisposition::Eligible);
    }

    // Native process/registry and destructive-lock checks have their own
    // fixtures in legacy::tests. This policy test must not depend on a busy
    // host completing a /proc inventory inside the report's time budget.
    #[test]
    fn terminal_dead_worker_loses_warm_reservation_only_under_pressure_cas_04a9() {
        for (available, release_warm, expected) in [
            (100, false, CacheDisposition::Retained),
            (100, true, CacheDisposition::Selected),
            (500, false, CacheDisposition::Retained),
            (500, true, CacheDisposition::Eligible),
        ] {
            let mut records = vec![record("worker", 400, 10)];
            records[0].release_warm_on_pressure = release_warm;
            let capacity = capacity_from_bytes(1_000, available, policy());
            plan_records(&mut records, &capacity, policy());
            assert_eq!(records[0].disposition, expected);
        }
    }

    #[test]
    fn capacity_probe_crosses_high_watermark_before_enospc() {
        let threshold_policy = TargetCachePolicy {
            high_watermark_percent: 85,
            ..policy()
        };
        let below = capacity_from_bytes(1_000, 160, threshold_policy);
        assert!(!below.pressure);
        let at_watermark = capacity_from_bytes(1_000, 150, threshold_policy);
        assert!(at_watermark.pressure);
        assert_eq!(at_watermark.used_percent, 85);
        assert!(at_watermark.available_bytes > 0);
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_capacity_reports_total_and_unprivileged_available_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let (total_bytes, available_bytes) = filesystem_capacity(temp_root.as_path())
            .expect("statvfs should inspect a temp directory");

        assert!(total_bytes > 0);
        assert!(
            available_bytes <= total_bytes,
            "f_bavail-derived capacity cannot exceed total capacity"
        );
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_capacity_rejects_nul_path_as_invalid_input() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"/tmp/bad\0path"));
        let error = filesystem_capacity(path).expect_err("NUL path must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn filesystem_capacity_uses_bavail_not_bfree() {
        let capacity = filesystem_capacity_from_space(crate::fs_space::FsSpace {
            total_bytes: 1_000,
            available_bytes: 200,
            free_bytes: 300,
        });

        assert_eq!(capacity, (1_000, 200));
        assert_ne!(
            capacity.1, 300,
            "factory pressure must use unprivileged-available bytes, not all free bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    // pin: Read the sentinel fixture to prove cleanup never removed or rewrote source outside the target cache.
    fn symlink_target_escape_is_reported_and_never_removed() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let worktree = temp_root.as_path().join("worker");
        let outside = temp_root.as_path().join("source");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.rs"), "source").unwrap();
        symlink(&outside, worktree.join("target")).unwrap();

        let scanned = scan_cache(&worktree, &worktree.join("target"), false).unwrap();
        assert!(scanned.unsafe_reason.is_some());
        assert_eq!(
            fs::read_to_string(outside.join("keep.rs")).unwrap(),
            "source"
        );

        let linked_worktree = temp_root.as_path().join("linked-worker");
        fs::create_dir_all(outside.join("target")).unwrap();
        symlink(&outside, &linked_worktree).unwrap();
        let linked = scan_cache(&linked_worktree, &linked_worktree.join("target"), false).unwrap();
        assert!(linked.unsafe_reason.is_some());
        assert!(outside.join("target").exists());
    }

    #[test]
    fn interrupted_quarantine_is_discovered_without_touching_source() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let cas_root = temp_root.as_path().join(".cas");
        let worker = cas_root.join("worktrees/dead-worker");
        let quarantine = worker.join(format!("{QUARANTINE_PREFIX}123-1"));
        fs::create_dir_all(&quarantine).unwrap();
        fs::write(quarantine.join("artifact.rlib"), b"artifact").unwrap();
        fs::write(worker.join("source.rs"), b"source").unwrap();

        let caches = discover_caches(temp_root.as_path(), &cas_root, &[]);
        assert_eq!(caches.len(), 1);
        assert!(caches[0].interrupted_cleanup);
        assert_eq!(fs::read(worker.join("source.rs")).unwrap(), b"source");
    }

    #[test]
    fn configured_or_store_known_worktree_outside_default_root_is_discovered() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let cas_root = temp_root.as_path().join("repo/.cas");
        let custom = temp_root.as_path().join("scratch-worktrees/custom-worker");
        fs::create_dir_all(&cas_root).unwrap();
        fs::create_dir_all(custom.join("target")).unwrap();
        fs::write(custom.join("target/artifact"), b"artifact").unwrap();

        let report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: 0,
                retention_count: 0,
            },
            std::slice::from_ref(&custom),
            &[],
            true,
        )
        .unwrap();

        assert_eq!(report.caches.len(), 1);
        assert_eq!(report.caches[0].worktree, custom.canonicalize().unwrap());
        assert_eq!(report.caches[0].bytes, 8);
    }

    #[test]
    fn git_managed_epic_and_release_worktree_targets_are_discovered_but_unrelated_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let repo = temp_root.as_path().join("repo");
        let cas_root = repo.join(".cas");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "user.email", "cassy@example.invalid"]);
        git(&repo, &["config", "user.name", "Cassy"]);
        fs::write(repo.join("README"), b"fixture").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "--quiet", "-m", "fixture"]);
        fs::create_dir_all(&cas_root).unwrap();

        let epic = temp_root.as_path().join("external-epic");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "epic/cas-868-gc",
                epic.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(epic.join("target")).unwrap();
        fs::write(epic.join("target/epic-artifact"), b"epic").unwrap();

        let release = cas_root.join("release-v3.25.5");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                release.to_str().unwrap(),
                "HEAD",
            ],
        );
        fs::create_dir_all(release.join("target")).unwrap();
        fs::write(release.join("target/release-artifact"), b"release").unwrap();

        let user_release = temp_root.as_path().join("external-release");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "release/user-owned",
                user_release.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(user_release.join("target")).unwrap();
        fs::write(user_release.join("target/user-artifact"), b"user").unwrap();

        let unrelated = temp_root.as_path().join("feature-worktree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "feature/unrelated",
                unrelated.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(unrelated.join("target")).unwrap();
        fs::write(unrelated.join("target/unrelated-artifact"), b"noise").unwrap();

        let caches = discover_caches(&repo, &cas_root, &[]);
        let worktrees: HashSet<_> = caches.iter().map(|cache| cache.worktree.clone()).collect();
        assert!(worktrees.contains(&epic.canonicalize().unwrap()));
        assert!(worktrees.contains(&release.canonicalize().unwrap()));
        assert!(worktrees.contains(&user_release.canonicalize().unwrap()));
        assert!(!worktrees.contains(&unrelated.canonicalize().unwrap()));
        assert_eq!(caches.len(), 3);

        let report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: 0,
                retention_count: 0,
            },
            &[],
            &[],
            true,
        )
        .unwrap();
        assert_eq!(report.caches.len(), 3);
        assert_eq!(report.candidate_bytes, 15);
        if reclamation_available() {
            assert!(report.caches.iter().any(|cache| {
                cache.worktree == epic.canonicalize().unwrap()
                    && cache.disposition == CacheDisposition::OwnershipUncertain
            }));
            assert!(report.caches.iter().any(|cache| {
                cache.worktree == user_release.canonicalize().unwrap()
                    && cache.disposition == CacheDisposition::OwnershipUncertain
            }));
            assert!(report.caches.iter().any(|cache| {
                cache.worktree == release.canonicalize().unwrap()
                    && cache.disposition == CacheDisposition::Selected
            }));
            assert_eq!(report.selected_bytes, 7);
        } else {
            // Without process liveness evidence, GC stays report-only.
            assert!(
                report
                    .caches
                    .iter()
                    .all(|cache| cache.disposition == CacheDisposition::Indeterminate)
            );
            assert_eq!(report.selected_bytes, 0);
        }
        for (path, artifact, expected) in [
            (&epic, "epic-artifact", b"epic".as_slice()),
            (&release, "release-artifact", b"release".as_slice()),
            (&user_release, "user-artifact", b"user".as_slice()),
        ] {
            assert_eq!(
                fs::read(path.join("target").join(artifact)).unwrap(),
                expected
            );
            assert_eq!(fs::read(path.join("README")).unwrap(), b"fixture");
        }
    }

    #[test]
    fn stale_git_worktree_path_reuse_is_not_treated_as_owned() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let repo = temp_root.as_path().join("repo");
        let cas_root = repo.join(".cas");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "user.email", "cassy@example.invalid"]);
        git(&repo, &["config", "user.name", "Cassy"]);
        fs::write(repo.join("README"), b"fixture").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "--quiet", "-m", "fixture"]);
        fs::create_dir_all(&cas_root).unwrap();

        let reused = temp_root.as_path().join("reused-epic");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "epic/cas-868-reused",
                reused.to_str().unwrap(),
            ],
        );
        fs::remove_dir_all(&reused).unwrap();
        fs::create_dir_all(reused.join("target")).unwrap();
        fs::write(reused.join("target/unrelated-artifact"), b"keep").unwrap();

        let report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: 0,
                retention_count: 0,
            },
            &[],
            &[],
            true,
        )
        .unwrap();
        assert!(report.caches.is_empty());
        assert!(reused.join("target/unrelated-artifact").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cleanup_rechecks_git_ownership_after_report_and_deserialization_before_rename() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let repo = temp_root.as_path().join("repo");
        let cas_root = repo.join(".cas");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "user.email", "cassy@example.invalid"]);
        git(&repo, &["config", "user.name", "Cassy"]);
        fs::write(repo.join("README"), b"fixture").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "--quiet", "-m", "fixture"]);
        fs::create_dir_all(&cas_root).unwrap();

        let owned = temp_root.as_path().join("owned-epic");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "epic/cas-868-owned",
                owned.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(owned.join("target")).unwrap();
        fs::write(owned.join("target/before-replacement"), b"old").unwrap();

        let policy = TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        };
        let mut report =
            inspect(&cas_root, policy, std::slice::from_ref(&owned), &[], false).unwrap();
        assert_eq!(report.caches.len(), 1);
        assert_eq!(report.caches[0].bytes, 3);
        // Model a selected report predating ownership replacement even when
        // this host cannot establish idle; ownership is checked before probes.
        report.caches[0].disposition = CacheDisposition::Selected;
        let serialized = serde_json::to_string(&report).unwrap();
        let mut deserialized: TargetCacheReport = serde_json::from_str(&serialized).unwrap();
        let mut trusted_report = report;
        git(
            &repo,
            &["worktree", "remove", "--force", owned.to_str().unwrap()],
        );
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                owned.to_str().unwrap(),
                "HEAD",
            ],
        );
        fs::create_dir_all(owned.join("target")).unwrap();
        fs::write(owned.join("target/after-replacement"), b"keep").unwrap();

        cleanup_selected(&cas_root, &mut trusted_report, policy, &[]).unwrap();
        assert_eq!(
            trusted_report.caches[0].disposition,
            CacheDisposition::OwnershipChanged
        );
        cleanup_selected(&cas_root, &mut deserialized, policy, &[]).unwrap();
        assert_eq!(
            deserialized.caches[0].disposition,
            CacheDisposition::OwnershipChanged
        );
        assert_eq!(
            fs::read(owned.join("target/after-replacement")).unwrap(),
            b"keep"
        );
        assert_eq!(trusted_report.reclaimed_bytes, 0);
        assert_eq!(deserialized.reclaimed_bytes, 0);
    }

    // Git-linked worktrees are task-owned fixtures. The explicit live root
    // models an active worker; the detached release checkout is stale and is
    // safe to reclaim after normal liveness/recency revalidation.
    #[cfg(target_os = "linux")]
    #[test]
    fn git_discovered_stale_release_target_is_reclaimed_while_active_epic_is_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let reclaim = reclamation_available();
        let repo = temp_root.as_path().join("repo");
        let cas_root = repo.join(".cas");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "user.email", "cassy@example.invalid"]);
        git(&repo, &["config", "user.name", "Cassy"]);
        fs::write(repo.join("README"), b"fixture").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "--quiet", "-m", "fixture"]);
        fs::create_dir_all(&cas_root).unwrap();

        let epic = temp_root.as_path().join("external-epic");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "epic/cas-868-active",
                epic.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(epic.join("target")).unwrap();
        fs::write(epic.join("target/active-artifact"), b"keep").unwrap();

        let release = cas_root.join("release-v3.25.5");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                release.to_str().unwrap(),
                "HEAD",
            ],
        );
        fs::create_dir_all(release.join("target")).unwrap();
        fs::write(release.join("target/stale-artifact"), b"drop").unwrap();
        let stale_bytes = fs::read(release.join("target/stale-artifact")).unwrap();
        let sources: Vec<_> = [&epic, &release]
            .into_iter()
            .map(|path| (path.clone(), fs::read(path.join("README")).unwrap()))
            .collect();

        let policy = TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        };
        let mut report =
            inspect(&cas_root, policy, &[], std::slice::from_ref(&epic), false).unwrap();
        assert_eq!(report.caches.len(), 2);
        assert!(report.caches.iter().any(|cache| {
            cache.worktree == epic.canonicalize().unwrap()
                && cache.disposition == CacheDisposition::LiveProcess
        }));
        assert!(report.caches.iter().any(|cache| {
            cache.worktree == release.canonicalize().unwrap()
                && cache.disposition
                    == if reclaim {
                        CacheDisposition::Selected
                    } else {
                        CacheDisposition::Indeterminate
                    }
        }));
        assert_eq!(report.candidate_bytes, 8);
        assert_eq!(report.selected_bytes, if reclaim { 4 } else { 0 });

        cleanup_selected(&cas_root, &mut report, policy, std::slice::from_ref(&epic)).unwrap();
        assert_eq!(
            fs::read(epic.join("target/active-artifact")).unwrap(),
            b"keep"
        );
        assert_eq!(release.join("target").exists(), !reclaim);
        assert_eq!(report.reclaimed_bytes, if reclaim { 4 } else { 0 });
        if !reclaim {
            assert_eq!(
                fs::read(release.join("target/stale-artifact")).unwrap(),
                stale_bytes
            );
        }
        for (path, before) in sources {
            assert_eq!(fs::read(path.join("README")).unwrap(), before);
        }
    }

    // Unreadable Linux process evidence takes precedence over recency.
    #[cfg(target_os = "linux")]
    #[test]
    fn live_and_recent_caches_are_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let cas_root = temp_root.as_path().join(".cas");
        let worker = cas_root.join("worktrees/live-worker");
        fs::create_dir_all(worker.join("target")).unwrap();
        fs::write(worker.join("target/artifact"), b"artifact").unwrap();

        let live_report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: 0,
                retention_count: 0,
            },
            &[],
            std::slice::from_ref(&worker),
            true,
        )
        .unwrap();
        assert_eq!(
            live_report.caches[0].disposition,
            CacheDisposition::LiveProcess
        );

        let recent_report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: u64::MAX,
                retention_count: 0,
            },
            &[],
            &[],
            true,
        )
        .unwrap();
        assert_eq!(
            recent_report.caches[0].disposition,
            CacheDisposition::RecentWrite
        );
        assert_eq!(recent_report.caches.len(), 1);
        assert_eq!(recent_report.candidate_bytes, 8);
        assert_eq!(recent_report.selected_bytes, 0);
        assert_eq!(
            fs::read(worker.join("target/artifact")).unwrap(),
            b"artifact"
        );
    }

    // The implementation discovers process cwd through Linux `/proc`.
    #[cfg(target_os = "linux")]
    #[test]
    fn os_process_cwd_marks_cache_live_without_registry_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let cas_root = temp_root.as_path().join(".cas");
        let worker = cas_root.join("worktrees/process-worker");
        fs::create_dir_all(worker.join("target")).unwrap();
        fs::write(worker.join("target/artifact"), b"artifact").unwrap();
        let mut child = crate::bounded_process::Command::new("sleep")
            .arg("30")
            .current_dir(&worker)
            .spawn()
            .unwrap();

        let report = inspect(
            &cas_root,
            TargetCachePolicy {
                high_watermark_percent: 1,
                low_watermark_percent: 0,
                min_idle_secs: 0,
                retention_count: 0,
            },
            &[],
            &[],
            true,
        )
        .unwrap();
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(report.caches[0].disposition, CacheDisposition::LiveProcess);
        assert!(worker.join("target/artifact").exists());
    }

    // Destructive cleanup requires readable native process evidence.
    #[cfg(target_os = "linux")]
    #[test]
    fn cleanup_removes_only_target_and_resumes_interrupted_quarantine() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let reclaim = reclamation_available();
        let cas_root = temp_root.as_path().join(".cas");
        let worker = cas_root.join("worktrees/dead-worker");
        fs::create_dir_all(worker.join("target/deps")).unwrap();
        fs::write(worker.join("target/deps/artifact.rlib"), vec![0u8; 32]).unwrap();
        fs::write(worker.join("source.rs"), b"source").unwrap();
        let source = fs::read(worker.join("source.rs")).unwrap();

        let policy = TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        };
        let mut report = inspect(&cas_root, policy, &[], &[], false).unwrap();
        assert_eq!(report.caches[0].bytes, 32);
        assert_eq!(report.caches[0].disposition, CacheDisposition::Selected);
        cleanup_selected(&cas_root, &mut report, policy, &[]).unwrap();
        assert_eq!(report.caches[0].disposition, CacheDisposition::Reclaimed);
        assert!(!worker.join("target").exists());
        assert_eq!(report.reclaimed_bytes, 32);
        assert_eq!(fs::read(worker.join("source.rs")).unwrap(), source);

        let quarantine = worker.join(format!("{QUARANTINE_PREFIX}interrupted"));
        fs::create_dir_all(&quarantine).unwrap();
        fs::write(quarantine.join("partial"), b"partial").unwrap();
        let resume_policy = TargetCachePolicy {
            retention_count: 1,
            ..policy
        };
        let mut resumed = inspect(&cas_root, resume_policy, &[], &[], false).unwrap();
        let interrupted = resumed
            .caches
            .iter()
            .position(|cache| cache.interrupted_cleanup)
            .unwrap();
        assert_eq!(resumed.caches[interrupted].bytes, 7);
        assert_eq!(resumed.candidate_bytes, 7);
        assert_eq!(
            resumed.caches[interrupted].disposition,
            if reclaim {
                CacheDisposition::Selected
            } else {
                CacheDisposition::Indeterminate
            }
        );
        cleanup_selected(&cas_root, &mut resumed, resume_policy, &[]).unwrap();
        assert_eq!(quarantine.exists(), !reclaim);
        assert_eq!(resumed.reclaimed_bytes, if reclaim { 7 } else { 0 });
        if !reclaim {
            assert_eq!(fs::read(quarantine.join("partial")).unwrap(), b"partial");
            assert!(
                resumed
                    .caches
                    .iter()
                    .all(|cache| cache.disposition == CacheDisposition::Indeterminate)
            );
        }
        assert_eq!(fs::read(worker.join("source.rs")).unwrap(), source);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn unknown_cache_fixture() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
        TargetCachePolicy,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cas = crate::store::init_cas_dir(&root).unwrap();
        let checkout = cas.join("epic-missing-gitdir");
        let target = checkout.join("target");
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(
            checkout.join(".git"),
            "gitdir: /nonexistent-cas-49b9/git-admin\n",
        )
        .unwrap();
        fs::write(checkout.join("source.rs"), b"uncommitted WIP").unwrap();
        fs::write(target.join("debug/output.rlib"), b"regenerable").unwrap();
        fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
        fs::create_dir_all(cas.join("artifacts/cas-proof")).unwrap();
        fs::write(
            cas.join("artifacts/cas-proof/LEDGER.md"),
            b"durable evidence",
        )
        .unwrap();
        let retired = cas.join("merge-sweeps/assembly-target");
        fs::create_dir_all(&retired).unwrap();
        fs::write(retired.join("output.rlib"), b"scratch").unwrap();
        fs::write(
            retired.parent().unwrap().join("source.rs"),
            b"keep assembly source",
        )
        .unwrap();
        let old = SystemTime::now() - Duration::from_secs(4 * 3600);
        for cache in [&target, &retired] {
            for entry in WalkDir::new(cache).contents_first(true) {
                let path = entry.unwrap().into_path();
                fs::File::open(path)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(old))
                    .unwrap();
            }
        }
        let proc = root.join("proc");
        #[cfg(target_os = "linux")]
        fs::create_dir_all(&proc).unwrap();
        let policy = TargetCachePolicy {
            min_idle_secs: 2 * 3600,
            retention_count: 0,
            ..policy()
        };
        (temp, cas, target, proc, policy)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn cleanup_unknown_fixture(
        cas: &Path,
        report: &mut TargetCacheReport,
        policy: TargetCachePolicy,
        opt_in: Option<&Path>,
        proc: &Path,
    ) {
        #[cfg(target_os = "linux")]
        cleanup_selected_using(cas, report, policy, &[], opt_in, proc).unwrap();
        #[cfg(target_os = "macos")]
        {
            let _ = proc;
            cleanup_selected_with_opt_in(cas, report, policy, &[], opt_in).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    struct NativeHandleChild(std::process::Child);

    #[cfg(target_os = "macos")]
    impl NativeHandleChild {
        fn holding(path: &Path) -> Self {
            use std::io::BufRead;
            use crate::bounded_process::Command;
            use std::process::Stdio;
            // FD 2 holds the artifact without putting its path in argv. The
            // readiness pipe proves the shell is running; stdin keeps it live.
            let child = Command::new("/bin/sh")
                .args(["-c", "test -f /dev/fd/2 || exit 2; printf 'ready\\n'; read release"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(fs::File::open(path).unwrap())
                .spawn()
                .unwrap();
            let mut child = Self(child);
            let mut ready = String::new();
            std::io::BufReader::new(child.0.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            assert_eq!(ready, "ready\n");
            child
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for NativeHandleChild {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cas_49b9_unknown_target_refuses_without_exact_opt_in_or_with_live_handle() {
        #[cfg(target_os = "macos")]
        if std::env::var_os("CAS_C334_DENY_LSOF").is_some() {
            // Real OS denial, scoped to this disposable subprocess. Neither
            // parser bytes nor the production command paths are substituted.
            let error = crate::bounded_process::Command::new("/usr/sbin/lsof")
                .args(["-nP", "-F0pfn"])
                .output()
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            let (_temp, cas, target, proc, policy) = unknown_cache_fixture();
            let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
            cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
            let row = report.caches.iter().find(|row| row.path == target).unwrap();
            assert_eq!(
                row.disposition,
                CacheDisposition::Indeterminate,
                "{}",
                row.reason
            );

            assert_eq!(report.reclaimed_bytes, 0);
            assert_eq!(
                fs::read(target.join("debug/output.rlib")).unwrap(),
                b"regenerable"
            );
            assert_eq!(
                fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
                b"uncommitted WIP"
            );
            assert_eq!(
                fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
                b"durable evidence"
            );
            return;
        }
        let (_temp, cas, target, proc, policy) = unknown_cache_fixture();
        for opt_in in [None, Some(target.parent().unwrap())] {
            let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
            cleanup_unknown_fixture(&cas, &mut report, policy, opt_in, &proc);
            assert!(target.join("debug/output.rlib").is_file());
            assert_eq!(
                report.reclaimed_bytes, 0,
                "absent/ancestor opt-in is review only"
            );
        }
        // A child or build retaining a target handle vetoes explicit consent.
        #[cfg(target_os = "linux")]
        {
            let pid = proc.join("123");
            fs::create_dir_all(pid.join("fd")).unwrap();
            fs::write(pid.join("stat"), "123 (child) S 1 1 1 0 0 0 0 0 0").unwrap();
            std::os::unix::fs::symlink("/unrelated", pid.join("cwd")).unwrap();
            std::os::unix::fs::symlink("/bin/cat", pid.join("exe")).unwrap();
            fs::write(pid.join("cmdline"), b"cat\0").unwrap();
            fs::write(pid.join("maps"), b"").unwrap();
            std::os::unix::fs::symlink(target.join("debug/output.rlib"), pid.join("fd/7")).unwrap();
        }
        #[cfg(target_os = "macos")]
        let child = NativeHandleChild::holding(&target.join("debug/output.rlib"));
        let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
        cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
        let row = report.caches.iter().find(|row| row.path == target).unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(
            row.disposition,
            CacheDisposition::LiveProcess,
            "explicit consent cannot waive a live target handle: {}",
            row.reason
        );
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                row.disposition,
                CacheDisposition::Indeterminate,
                "native open handle must refuse: {}",
                row.reason
            );

            drop(child);
        }
        assert!(target.exists());
        for scenario in [
            "preview",
            "recent",
            "zero-window",
            "opaque",
            "cargo-lock",
            "assembly-lock",
            "evidence",
            "symlink",
        ] {
            #[cfg(target_os = "macos")]
            if scenario == "opaque" {
                // This case depends on deprecated macOS sandbox-exec; the
                // required command below fails loudly if the tool disappears.
                let output = crate::bounded_process::Command::new("/usr/bin/sandbox-exec")
                    .args(["-p", "(version 1)(allow default)(deny process-exec (literal \"/usr/sbin/lsof\"))"])
                    .arg(std::env::current_exe().unwrap())
                    .args(["--exact", "factory_target_cache::tests::cas_49b9_unknown_target_refuses_without_exact_opt_in_or_with_live_handle", "--nocapture"])
                    .env("CAS_C334_DENY_LSOF", "1")
                    .output().unwrap();
                assert!(
                    output.status.success(),
                    "opaque native child: {}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
                continue;
            }
            let (_temp, cas, target, proc, mut policy) = unknown_cache_fixture();
            let target = if scenario == "assembly-lock" {
                cas.join("merge-sweeps/assembly-target")
            } else {
                target
            };
            let lock_path = if scenario == "assembly-lock" {
                target.with_file_name("assembly-target.lock")
            } else {
                target.join("debug/.cargo-lock")
            };
            let held = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(lock_path)
                .unwrap();
            match scenario {
                "zero-window" => policy.min_idle_secs = 0,
                "recent" => fs::write(target.join("debug/output.rlib"), b"just written").unwrap(),
                "opaque" => fs::remove_dir(&proc).unwrap(),
                "cargo-lock" | "assembly-lock" => {
                    held.lock_exclusive().unwrap();
                    let scan = scan_cache(target.parent().unwrap(), &target, false).unwrap();
                    let error = legacy::acquire_explicit(
                        &cas,
                        target.parent().unwrap(),
                        &target,
                        scan.snapshot.as_ref().unwrap(),
                    )
                    .err()
                    .expect("held lock must refuse admission");
                    let expected = if scenario == "assembly-lock" {
                        "assembly target lease"
                    } else {
                        "Cargo lock"
                    };
                    assert!(error.to_string().contains(expected), "{scenario}: {error}");
                }
                "evidence" => {
                    let alias = cas.join("artifact-alias");
                    std::os::unix::fs::symlink(&target, &alias).unwrap();
                    fs::write(
                        cas.join("config.toml"),
                        format!(
                            "[factory]\nartifacts_root = {:?}\n",
                            alias.join("proof").to_str().unwrap()
                        ),
                    )
                    .unwrap();
                }
                "symlink" => std::os::unix::fs::symlink(
                    target.parent().unwrap().join("source.rs"),
                    target.join("source-link"),
                )
                .unwrap(),
                _ => {}
            }
            // An open, unlocked fixture descriptor is itself live native
            // evidence. Keep a descriptor only for the two lock scenarios.
            let _held = if matches!(scenario, "cargo-lock" | "assembly-lock") {
                Some(held)
            } else {
                drop(held);
                None
            };
            let mut report = inspect(&cas, policy, &[], &[], scenario == "preview").unwrap();
            cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
            let row = report.caches.iter().find(|row| row.path == target).unwrap();
            let expected = match scenario {
                "preview" => CacheDisposition::OwnershipUncertain,
                "recent" | "zero-window" => CacheDisposition::RecentWrite,
                "opaque" | "cargo-lock" | "assembly-lock" => CacheDisposition::Indeterminate,
                _ => CacheDisposition::UnsafePath,
            };
            assert_eq!(row.disposition, expected, "{scenario}: {}", row.reason);
            assert!(target.exists(), "{scenario}: refusal must preserve target");
            assert_eq!(report.reclaimed_bytes, 0);
            let (artifact, bytes): (_, &[u8]) = match scenario {
                "recent" => (target.join("debug/output.rlib"), b"just written"),
                "assembly-lock" => (target.join("output.rlib"), b"scratch"),
                _ => (target.join("debug/output.rlib"), b"regenerable"),
            };
            assert_eq!(
                fs::read(artifact).unwrap(),
                bytes,
                "{scenario}: artifact bytes changed"
            );
            let source: &[u8] = if scenario == "assembly-lock" {
                b"keep assembly source"
            } else {
                b"uncommitted WIP"
            };
            assert_eq!(
                fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
                source
            );
            assert_eq!(
                fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
                b"durable evidence"
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cas_49b9_exact_unknown_target_opt_in_reclaims_only_quiet_regenerable_subtree() {
        #[cfg(target_os = "macos")]
        let _trace = tracing::subscriber::set_default(
            tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).finish(),
        );
        let (_temp, cas, target, _proc, policy) = unknown_cache_fixture();
        let retired = cas.join("merge-sweeps/assembly-target");
        for (cache, expected_bytes) in [(&target, 11), (&retired, 7)] {
            let report = inspect(&cas, policy, &[], &[], false).unwrap();
            let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
            assert_eq!(row.disposition, CacheDisposition::OwnershipUncertain);
            #[cfg(target_os = "linux")]
            let report = {
                let mut report = report;
                cleanup_unknown_fixture(&cas, &mut report, policy, Some(cache), &_proc);
                report
            };
            #[cfg(target_os = "macos")]
            let report = deep_reclaim_target(&cas, cache).unwrap();
            let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
            assert!(
                !cache.exists(),
                "exact opt-in plus proven quietness must reclaim {}: {:?} {}",
                cache.display(),
                row.disposition,
                row.reason
            );
            assert_eq!(row.disposition, CacheDisposition::Reclaimed);
            assert_eq!(report.reclaimed_bytes, expected_bytes);
            assert_eq!(
                report
                    .caches
                    .iter()
                    .filter(|row| row.disposition == CacheDisposition::Reclaimed)
                    .count(),
                1
            );
            if cache == &target {
                assert_eq!(
                    fs::read(retired.join("output.rlib")).unwrap(),
                    b"scratch",
                    "consent names only one cache"
                );
            }
        }
        assert_eq!(
            fs::read(retired.parent().unwrap().join("source.rs")).unwrap(),
            b"keep assembly source"
        );
        assert_eq!(
            fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
            b"uncommitted WIP"
        );
        assert_eq!(
            fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
            b"durable evidence"
        );
    }
}
