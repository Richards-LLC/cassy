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

pub mod integration;
mod lane;
mod named;
mod unknown;
pub mod legacy;
#[cfg(unix)]
pub mod owner;
pub mod parked;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod process_probe;
pub mod retirement;
pub mod scratch;
pub use integration::{ProcessGroup, TargetCacheHooks};
#[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
pub use named::ProcessFixture;
#[cfg(all(any(test, feature = "test-support"), target_os = "macos"))]
pub use named::LiveSlotsFixture;
pub use lane::LanePreviewRecord;

const INVENTORY_BUDGET: Duration = Duration::from_secs(8);
const QUARANTINE_PREFIX: &str = ".cas-target-gc-";
const MANAGED_BRANCH_PREFIXES: [&str; 2] = ["epic/", "release/"];
const MANAGED_WORKTREE_PREFIXES: [&str; 2] = ["epic-", "release-"];
pub const TERMINAL_RECLAIM_COMMAND: &str = "cas factory gc deep-reclaim --target <absolute-path>";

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

impl cas_factory_ops::factory_scratch::TargetCacheSizes for TargetCacheReport {
    fn measured(&self, path: &std::path::Path) -> Option<(u64, bool)> {
        self.caches
            .iter()
            .find(|record| record.path == path)
            .map(|record| (record.bytes, self.inventory_complete))
    }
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

impl TargetCacheRecord {
    /// How ownership of this cache was established, for tests outside this crate.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ownership(&self) -> CacheOwnership {
        self.ownership
    }
}

impl TargetCacheReport {
    pub fn machine_json(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|error| format!(r#"{{"schema_version":1,"error":{error:?}}}"#))
    }
}

#[derive(Debug, Clone, Default)]
struct ScannedCache {
    path: PathBuf,
    worktree: PathBuf,
    bytes: u64,
    scan_elapsed_ms: u64,
    snapshot: Option<legacy::Snapshot>,
    newest_write: Option<SystemTime>,
    interrupted_cleanup: bool,
    unsafe_reason: Option<String>,
    blocked: Option<(CacheDisposition, String)>,
    ownership: CacheOwnership,
    git_admin_dir: Option<PathBuf>,
    git_branch: Option<String>,
    git_commit: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheOwnership {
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

pub fn capacity_status_with(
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

pub fn inspect_until(cas_root: &Path, policy: TargetCachePolicy,
    known: &[PathBuf], live: &[PathBuf], deadline: Instant) -> io::Result<TargetCacheReport> {
    inspect_scoped_with_probe(cas_root, policy, known, live, true, false, capacity_status, Some(deadline), None)
}

/// Inspect one explicitly named retired worker target.
pub fn inspect_named(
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
pub fn reclaim_scratch_for_admission(
    cas_root: &Path,
    policy: TargetCachePolicy,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
) -> io::Result<TargetCacheReport> {
    let review_bytes = crate::factory_review_scratch::reclaim_targets(cas_root, None);
    let mut report = reclaim_worker_targets(cas_root, policy, probe, false)?;
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(review_bytes);
    Ok(report)
}

/// The worker-target half of [`reclaim_scratch_for_admission`]; `slots_only`
/// leaves every target outside the project's build slots alone.
fn reclaim_worker_targets(
    cas_root: &Path,
    policy: TargetCachePolicy,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
    slots_only: bool,
) -> io::Result<TargetCacheReport> {
    let mut report = inspect_scoped_with_probe(cas_root, policy, &[], &[], false, true, &probe, None, None)?;
    if slots_only {
        report.caches.retain(|cache| slot_path(&cache.path));
    }
    cleanup_selected_with_capacity(
        cas_root,
        &mut report,
        policy,
        &[],
        None,
        Path::new("/proc"),
        Some(&probe),
    )?;
    Ok(report)
}

/// Reclaim other registered projects' retired slots on the filesystem that
/// refuses this project's admission, until `relieved`. The requester's lower
/// watermarks apply; each owner's idle window, retention, locks, process and
/// task guards still decide what may go. Their review scratch is not touched.
pub fn reclaim_sibling_slots(
    cas_root: &Path,
    filesystem: &Path,
    policy: TargetCachePolicy,
    probe: impl Fn(&Path, TargetCachePolicy) -> io::Result<FilesystemCapacity>,
    relieved: impl Fn() -> bool,
) -> Vec<(PathBuf, TargetCacheReport)> {
    let mut reports = Vec::new();
    for sibling in sibling_slot_roots(cas_root, filesystem) {
        if relieved() { break; }
        let attempt = crate::config::Config::load(&sibling).map_err(io::Error::other).and_then(|config| {
            let mut owner = TargetCachePolicy::from(config.factory());
            owner.high_watermark_percent = owner.high_watermark_percent.min(policy.high_watermark_percent);
            owner.low_watermark_percent = owner.low_watermark_percent.min(policy.low_watermark_percent);
            reclaim_worker_targets(&sibling, owner, |path, owner| {
                crate::factory_scratch::ensure_same_filesystem(path, filesystem).map_err(io::Error::other)?;
                // The requester is already refused, whatever this owner reserves.
                Ok(FilesystemCapacity { pressure: true, ..probe(path, owner)? })
            }, true)
        });
        match attempt {
            Ok(report) => reports.push((sibling, report)),
            Err(error) => tracing::warn!(%error, project = %sibling.display(), "sibling slot reclaim deferred"),
        }
    }
    reports
}

/// Registered stores, other than `cas_root`, with build slots on `filesystem`.
/// An unregistered requester, such as a scratch or test store, has none.
fn sibling_slot_roots(cas_root: &Path, filesystem: &Path) -> Vec<PathBuf> {
    use crate::store::known_repos::{host_cas_dir, open_host_known_repo_store, privacy_protected};
    use cas_store::KnownRepoStore;
    let Ok(own) = cas_root.canonicalize() else { return Vec::new() };
    if !host_cas_dir().join("cas.db").is_file() { return Vec::new(); }
    let roots: std::collections::BTreeSet<PathBuf> = open_host_known_repo_store().ok()
        .and_then(|store| store.list().ok())
        .into_iter().flatten()
        .map(|repo| repo.path.join(".cas"))
        .filter(|root| *root == own || !privacy_protected(&root.join("config.toml")))
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    if !roots.contains(&own) { return Vec::new(); }
    #[cfg(unix)]
    return roots.into_iter().filter(|root| {
        let slots = owner::slot_directory(root);
        *root != own && !privacy_protected(&slots) && slots.is_dir()
            && crate::factory_scratch::ensure_same_filesystem(&slots, filesystem).is_ok()
    }).collect();
    #[cfg(not(unix))]
    { let _ = filesystem; Vec::new() }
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
pub fn reclaim_idle(cas_root: &Path) -> io::Result<TargetCacheReport> {
    reclaim_idle_at(cas_root, Path::new("/proc"))
}

pub fn reclaim_idle_at(cas_root: &Path, proc_root: &Path) -> io::Result<TargetCacheReport> {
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
    let deadline = (dry_run || named.is_some())
        .then(|| deadline.unwrap_or_else(|| Instant::now() + INVENTORY_BUDGET));
    let mut scanned = discover_caches_scoped(
        repo_root,
        cas_root,
        known_worktree_roots,
        scratch_only,
        deadline,
        named,
    );
    let canonical_live_roots: HashSet<PathBuf> = live_worktree_roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    if named.is_none() {
        #[cfg(unix)]
        preflight_slots(cas_root, &mut scanned, &canonical_live_roots, policy, now, deadline);
        scanned.sort_by_key(|cache| cache.blocked.is_some());
        let first_busy = scanned.partition_point(|cache| cache.blocked.is_none());
        let (idle, busy) = scanned.split_at_mut(first_busy);
        for group in [idle, busy] {
            measure_inventory(group, || deadline.is_some_and(|end| Instant::now() >= end));
        }
    }
    let mut inventory_complete = scanned.iter().all(|cache| cache.snapshot.is_some());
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
        } else if let Some((state, mut reason)) = cache.blocked {
            if cache.snapshot.is_none() {
                reason.push_str(", size unmeasured");
            }
            (state, reason)
        } else if cache.snapshot.is_none() {
            (CacheDisposition::Indeterminate, "inventory budget exhausted, size unmeasured, cache retained".into())
        } else if cache.ownership == CacheOwnership::Unknown {
            (
                CacheDisposition::OwnershipUncertain,
                if relocated_target(&cache.worktree, &cache.path) {
                    "scratch target has no verifiable checkout owner; review-only, no automatic adoption or named reclaim".into()
                } else {
                    "unknown owner; review-only. Remediation: manual review, then gc_cleanup reclaim_unknown_target=<exact absolute cache path> force=true dry_run=false; positive quiet window and native/build guards remain mandatory; no ownership adoption".into()
                },
            )
        } else if slot_path(&cache.path) && named.is_none() {
            if !cache.snapshot.as_ref().is_some_and(legacy::Snapshot::admissible) {
                (CacheDisposition::UnsafePath, "unsafe scratch target snapshot".into())
            } else if cache.newest_write.is_some_and(|time| recent(now, time, policy)) {
                (CacheDisposition::RecentWrite, format!("newest write is younger than {}s", policy.min_idle_secs))
            } else {
                (CacheDisposition::Eligible, "idle released build slot".into())
            }
        } else if deadline.is_some_and(|end| Instant::now() >= end) {
            inventory_complete = false;
            (CacheDisposition::Indeterminate, "inventory budget exhausted before process check".into())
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
        } else if cache.newest_write.is_some_and(|modified| recent(now, modified, policy)) {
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
            && if relocated_target(&cache.worktree, &cache.path) {
                crate::factory_scratch::removed_worker(cas_root, &cache.worktree)
            } else {
                legacy::lane_target(cas_root, &cache.worktree, &cache.path)
                    && legacy::terminal_dead_owner(cas_root, &cache.worktree)
            };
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
        remediation: if named.is_some() {
            "To reclaim only this cache after review, repeat this reclaim_unknown_target with force=true dry_run=false; every guard is rechecked first."
        } else {
            "Review gc_report, then run gc_cleanup force=true dry_run=false; Cassy revalidates ownership, liveness, recency, and path containment immediately before each rename."
        }.to_string(),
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
    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    let fixture_proc = named::fixture_process_root(cas_root);
    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    let proc_root = fixture_proc.as_deref().unwrap_or(Path::new("/proc"));
    #[cfg(not(all(any(test, feature = "test-support"), target_os = "linux")))]
    let proc_root = Path::new("/proc");
    cleanup_selected_using(cas_root, report, policy, live_worktree_roots,
        reclaim_unknown_target, proc_root)
}

#[cfg(target_os = "macos")]
pub fn deep_reclaim_target(cas_root: &Path, target: &Path) -> io::Result<TargetCacheReport> {
    let config = crate::config::Config::load(cas_root).map_err(io::Error::other)?;
    let policy = TargetCachePolicy::from(config.factory());
    let agents = crate::store::open_agent_store(cas_root).map_err(io::Error::other)?;
    let live =
        crate::factory_build_routing::Application.live_target_cache_worktrees(agents.as_ref(), cas_root);
    let mut report = inspect_named(cas_root, policy, target, &live, false)?;
    cleanup_selected_with_opt_in(cas_root, &mut report, policy, &live, Some(target))?;
    Ok(report)
}

#[cfg(any(test, feature = "test-support"))]
pub fn cleanup_with_proc_for_tests(
    cas_root: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    opt_in: Option<&Path>,
    proc_root: &Path,
) -> io::Result<()> {
    cleanup_selected_using(cas_root, report, policy, &[], opt_in, proc_root)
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
        if reclaim_unknown_target.is_none() { Some(&capacity_status) } else { None },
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
    #[cfg(unix)]
    if reclaim_unknown_target.is_none() {
        for (path, outcome) in retirement::retire_abandoned_slots(cas_root) {
            let Some(record) = report.caches.iter_mut().find(|record| record.path == path) else { continue };
            match outcome {
                Ok(()) => {
                    record.disposition = CacheDisposition::Retained;
                    record.reason = "abandoned build slot retired: evidence preserved and slot released; ordinary idle and pressure reclaim now apply".into();
                }
                Err(reason) => record.reason = format!("build slot is assigned: {reason}"),
            }
        }
    }

    let canonical_live_roots: HashSet<PathBuf> = live_worktree_roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(policy.min_idle_secs))
        .unwrap_or(UNIX_EPOCH);
    let mut ordinal = 0u64;
    report.caches.sort_by_key(reclaim_order);
    let mut pressure = HashMap::new();
    let main_device = crate::factory_scratch::filesystem_id(&report.filesystem_path)?;
    if let Some(probe) = capacity_probe {
        for record in &report.caches {
            if record.disposition == CacheDisposition::Selected {
                let device = crate::factory_scratch::filesystem_id(&record.path)?;
                if let std::collections::hash_map::Entry::Vacant(entry) = pressure.entry(device) {
                    entry.insert(if device == main_device {
                        report.filesystem.clone()
                    } else {
                        probe(&record.path, policy)?
                    });
                }
            }
        }
    }
    for record in &mut report.caches {
        let mut device = None;
        if capacity_probe.is_some() && matches!(record.disposition, CacheDisposition::Selected | CacheDisposition::Eligible) {
            let Ok(id) = crate::factory_scratch::filesystem_id(&record.path) else {
                record.disposition = CacheDisposition::Indeterminate;
                record.reason = "filesystem identity unavailable before cleanup".into();
                continue;
            };
            let Some(status) = pressure.get(&id) else { continue };
            if status.available_bytes >= low_available(status, policy) {
                record.disposition = CacheDisposition::Eligible;
                record.reason = "low watermark reached by measured free space".into();
                continue;
            }
            if record.disposition == CacheDisposition::Eligible {
                record.disposition = CacheDisposition::Selected;
                report.selected_bytes = report.selected_bytes.saturating_add(record.bytes);
            }
            device = Some(id);
        }
        if record.disposition != CacheDisposition::Selected {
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
        #[cfg(unix)]
        let process_probe: CacheProcessProbe = if reclaim_unknown_target.is_none()
            && slot_path(&record.path) && relocated_target(&record.worktree, &record.path)
        {
            slot_process_probe
        } else {
            process_probe
        };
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
        if retirement::released_slot_owner_terminal(cas_root, &record.path) == Some(false) {
            record.disposition = CacheDisposition::Indeterminate;
            record.reason = "retired build slot's recorded task is open or unknown".into();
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
                if let (Some(probe), Some(id)) = (capacity_probe, device) {
                    let status = if id == main_device {
                        report.filesystem = probe(&report.filesystem_path, policy)?;
                        report.filesystem.pressure = crate::factory_build_guard::disk_pressure(
                            &report.filesystem, report.reserved_builders,
                        );
                        report.filesystem.clone()
                    } else {
                        probe(record.path.parent().unwrap(), policy)?
                    };
                    pressure.insert(id, status);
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

fn low_available(capacity: &FilesystemCapacity, policy: TargetCachePolicy) -> u64 {
    capacity.total_bytes.saturating_mul(100u64.saturating_sub(policy.low_watermark_percent as u64)) / 100
}

fn reclaim_order(record: &TargetCacheRecord) -> (std::cmp::Reverse<u64>, Option<u64>) {
    (std::cmp::Reverse(record.bytes), record.newest_write_unix_secs)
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

    let mut bytes_needed = low_available(capacity, policy).saturating_sub(capacity.available_bytes);
    eligible.sort_by_key(|index| reclaim_order(&records[*index]));
    for index in eligible {
        if bytes_needed == 0 || records[index].disposition != CacheDisposition::Eligible {
            continue;
        }
        records[index].disposition = CacheDisposition::Selected;
        records[index].reason = if records[index].release_warm_on_pressure {
            "selected dead lane under pressure; warm reservation released; cleanup revalidates provenance, owner and locks".into()
        } else {
            "selected largest-first to reach the low watermark".into()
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
    let mut caches = discover_caches_scoped(repo_root, cas_root, known_worktree_roots, false, None, None);
    measure_inventory(&mut caches, || false);
    caches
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
    let worktrees_root = crate::config::worktree_root_for_cas_root(cas_root);
    if let Ok(entries) = fs::read_dir(&worktrees_root) {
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
            let mut cache = scan_root(&root, &target, false)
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
                    let mut cache = scan_root(&root, &path, true)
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
            let worktree = worktrees_root.join(worker);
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
            let mut cache = scan_root(&worktree, &path, interrupted)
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
        let cache = scan_root(&worktree, &path, interrupted)
            .unwrap_or_else(|error| scan_error_record(worktree, path, interrupted, error));
        caches.push(cache);
    }
    let retired = cas_root.join("merge-sweeps/assembly-target");
    if !scratch_only && fs::symlink_metadata(&retired).is_ok() {
        let worktree = cas_root.join("merge-sweeps");
        let mut cache = scan_root(&worktree, &retired, false)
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
pub fn missing_gitdir_checkouts(
    cas_root: &std::path::Path,
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    let mut found = Vec::new();
    let worktrees_root = crate::config::worktree_root_for_cas_root(cas_root);
    for root in [cas_root.to_path_buf(), worktrees_root] {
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
    let worktrees_root = crate::config::worktree_root_for_cas_root(cas_root);
    if checkout.parent() != Some(cas_root)
        && checkout.parent() != Some(worktrees_root.as_path()) {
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
        interrupted_cleanup,
        unsafe_reason: Some(format!("scan failed closed: {error}")),
        ownership: CacheOwnership::Durable,
        ..ScannedCache::default()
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
    let mut cache = scan_root(worktree, path, interrupted_cleanup)?;
    if cache.unsafe_reason.is_none() {
        measure_inventory(std::slice::from_mut(&mut cache), || deadline.is_some_and(|end| Instant::now() >= end));
        if let Some(reason) = cache.unsafe_reason {
            return Err(io::Error::other(reason));
        }
        if cache.snapshot.is_none() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "inventory budget exhausted"));
        }
    }
    Ok(cache)
}

fn scan_root(worktree: &Path, path: &Path, interrupted_cleanup: bool) -> io::Result<ScannedCache> {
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
            interrupted_cleanup,
            unsafe_reason: Some("worktree root is a symlink or not a directory".to_string()),
            ownership: CacheOwnership::Durable,
            ..ScannedCache::default()
        });
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(ScannedCache {
            path: path.to_path_buf(),
            worktree: worktree.to_path_buf(),
            interrupted_cleanup,
            unsafe_reason: Some("cache root is a symlink or not a directory".to_string()),
            ownership: CacheOwnership::Durable,
            ..ScannedCache::default()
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
            interrupted_cleanup,
            unsafe_reason: Some("cache path escaped its exact worktree parent".to_string()),
            ownership: CacheOwnership::Durable,
            ..ScannedCache::default()
        });
    }

    if relocated && canonical_path != path {
        return Err(io::Error::other("scratch target has a symlinked ancestor"));
    }
    Ok(ScannedCache {
        path: canonical_path,
        worktree: canonical_worktree,
        newest_write: metadata.modified().ok(),
        interrupted_cleanup,
        ownership: CacheOwnership::Durable,
        ..ScannedCache::default()
    })
}

fn measure_inventory(caches: &mut [ScannedCache], mut expired: impl FnMut() -> bool) {
    let mut pending = std::collections::VecDeque::new();
    for cache in caches.iter_mut().filter(|cache| cache.unsafe_reason.is_none()) {
        let walk = WalkDir::new(&cache.path).follow_links(false).max_open(1).into_iter();
        pending.push_back((cache, walk, legacy::Snapshot::new(), 0u64, Duration::ZERO));
    }
    while let Some((cache, mut walk, mut snapshot, mut bytes, mut elapsed)) = pending.pop_front() {
        let started = Instant::now();
        let result = (|| -> io::Result<bool> {
            for _ in 0..256 {
                if expired() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let Some(entry) = walk.next() else { return Ok(true) };
                let entry = entry.map_err(io::Error::other)?;
                let metadata = entry.metadata().map_err(io::Error::other)?;
                snapshot.record(&cache.path, &entry, &metadata)?;
                if metadata.is_file() {
                    bytes = bytes.saturating_add(metadata.len());
                }
                let modified = metadata.modified()?;
                cache.newest_write = Some(cache.newest_write.map_or(modified, |time| time.max(modified)));
            }
            Ok(false)
        })();
        elapsed += started.elapsed();
        cache.scan_elapsed_ms = elapsed.as_millis() as u64;
        match result {
            Ok(true) => {
                cache.bytes = bytes;
                cache.snapshot = Some(snapshot);
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => break,
            Ok(false) => pending.push_back((cache, walk, snapshot, bytes, elapsed)),
            Err(error) => cache.unsafe_reason = Some(format!("scan failed closed: {error}")),
        }
    }
}

fn recent(now: SystemTime, modified: SystemTime, policy: TargetCachePolicy) -> bool {
    now.duration_since(modified).unwrap_or_default() < Duration::from_secs(policy.min_idle_secs)
}

fn slot_path(path: &Path) -> bool {
    #[cfg(unix)]
    return owner::slot_key(path).is_some();
    #[cfg(not(unix))]
    { let _ = path; false }
}

#[cfg(unix)]
fn preflight_slots(
    cas_root: &Path,
    caches: &mut [ScannedCache],
    live: &HashSet<PathBuf>,
    policy: TargetCachePolicy,
    now: SystemTime,
    deadline: Option<Instant>,
) {
    let slots = owner::slot_directory(cas_root);
    let mut candidates = Vec::new();
    for cache in caches.iter_mut().filter(|cache| slot_path(&cache.path) && cache.unsafe_reason.is_none()) {
        cache.blocked = if live.contains(&cache.worktree) {
            Some((CacheDisposition::LiveProcess, "registered live slot owner".into()))
        } else if deadline.is_some_and(|end| Instant::now() >= end) {
            Some((CacheDisposition::Indeterminate, "slot lease unverified within inventory budget".into()))
        } else if let Err(block) = slot_lease(cas_root, &cache.worktree, &cache.path) {
            Some(block)
        } else if cache.newest_write.is_some_and(|time| recent(now, time, policy)) {
            Some((CacheDisposition::RecentWrite, "recent write to slot root".into()))
        } else {
            None
        };
        if cache.blocked.is_none() {
            candidates.push(cache);
        }
    }
    if candidates.is_empty() {
        return;
    }
    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    let fixture = named::fixture_process_root(cas_root);
    let proc_root = Path::new("/proc");
    #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
    let proc_root = fixture.as_deref().unwrap_or(proc_root);
    let registered = crate::store::open_agent_store(cas_root).ok()
        .and_then(|store| store.list(None).ok())
        .map(|agents| agents.iter().filter_map(|agent| {
            let path = Path::new(agent.metadata.get("clone_path")?);
            Some(path.canonicalize().unwrap_or_else(|_| path.to_owned()))
        }).collect::<HashSet<_>>());
    let busy = live_slots(proc_root, &slots, &[], deadline);
    for cache in candidates {
        cache.blocked = if let Some(state) = slot_process_block(busy.as_ref(), &cache.path, &cache.path) {
            Some((state, "process evidence does not establish an idle slot".into()))
        } else if let Some(owners) = &registered {
            if owners.contains(&cache.worktree) {
                legacy::owner_gate(cas_root, &cache.worktree).err()
            } else {
                None
            }
        } else {
            Some((CacheDisposition::Indeterminate, "slot owner registry unavailable".into()))
        };
    }
}

#[cfg(unix)]
fn slot_lease(cas_root: &Path, worktree: &Path, cache: &Path) -> Result<(), (CacheDisposition, String)> {
    match owner::for_gc(cas_root, worktree, cache) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err((CacheDisposition::Indeterminate, "missing scratch target provenance".into())),
        Err(error) => Err((
            if error.kind() == io::ErrorKind::WouldBlock {
                CacheDisposition::LiveProcess
            } else {
                CacheDisposition::Indeterminate
            },
            error.to_string(),
        )),
    }
}

#[cfg(unix)]
fn slot_process_block(
    live: Option<&HashSet<PathBuf>>, original: &Path, current: &Path,
) -> Option<CacheDisposition> {
    match live {
        None => Some(CacheDisposition::Indeterminate),
        Some(paths) if paths.contains(original) || paths.contains(current) => Some(CacheDisposition::LiveProcess),
        Some(_) => None,
    }
}

#[cfg(unix)]
fn slot_process_probe(
    original: &Path, current: &Path, descriptors: &[i32], _: bool, proc_root: &Path,
) -> Option<CacheDisposition> {
    let Some(slots) = current.parent() else { return Some(CacheDisposition::Indeterminate) };
    let live = live_slots(proc_root, slots, descriptors, None);
    slot_process_block(live.as_ref(), original, current)
}

#[cfg(target_os = "linux")]
use process_probe::live_slots;

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn live_slots(_: &Path, _: &Path, _: &[i32], _: Option<Instant>) -> Option<HashSet<PathBuf>> {
    None
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn mark_slot_path(live: &mut HashSet<PathBuf>, slots: &Path, path: &Path) {
    if let Ok(relative) = path.strip_prefix(slots)
        && let Some(name) = relative.iter().next()
    {
        live.insert(slots.join(name));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn mark_slot_arguments(live: &mut HashSet<PathBuf>, slots: &Path, bytes: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    let prefix = slots.as_os_str().as_bytes();
    for arg in bytes.split(|byte| *byte == 0) {
        for (offset, _) in arg.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
            if arg[offset..].starts_with(prefix) {
                mark_slot_path(live, slots, Path::new(std::ffi::OsStr::from_bytes(&arg[offset..])));
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
fn visit_cargo_targets(
    bytes: &[u8],
    cwd: Option<&Path>,
    mut visit: impl FnMut(&Path),
) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let mut args = bytes.split(|byte| *byte == 0);
    while let Some(arg) = args.next() {
        let value = if arg == b"--target-dir" {
            args.next()
        } else {
            arg.strip_prefix(b"--target-dir=").or_else(|| arg.strip_prefix(b"CARGO_TARGET_DIR="))
        };
        let Some(value) = value.filter(|value| !value.is_empty()) else { continue };
        let path = Path::new(std::ffi::OsStr::from_bytes(value));
        let resolved = if path.is_absolute() {
            path.to_owned()
        } else {
            cwd.ok_or_else(|| io::Error::other("relative Cargo target without process cwd"))?.join(path)
        };
        visit(&resolved);
        if let Ok(canonical) = resolved.canonicalize() {
            visit(&canonical);
        }
    }
    Ok(())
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
            slot_lease(cas_root, worktree, cache)?;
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
pub fn review_output_in_use(path: &Path, lease: &fs::File) -> bool {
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
pub fn review_output_in_use_until(path: &Path, lease: &fs::File, deadline: std::time::Instant) -> bool {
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
fn live_slots(
    _: &Path, slots: &Path, descriptors: &[i32], deadline: Option<Instant>,
) -> Option<HashSet<PathBuf>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(verdict) = named::LiveSlotsFixture::verdict() {
        return verdict;
    }
    let pids = macos_process_ids().ok()?;
    let own = std::process::id() as libc::pid_t;
    if !pids.contains(&own) || pids.iter().any(|pid| *pid < 0) {
        return None;
    }
    // SAFETY: these calls query process constants and take no pointers.
    let uid = unsafe { libc::geteuid() };
    let mut args = vec![0u8; usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).ok()?];
    let mut live = HashSet::new();
    for pid in pids.into_iter().filter(|pid| *pid != 0) {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return None;
        }
        let exempt = if pid == own { descriptors } else { &[] };
        if macos_slot_paths(pid, slots, exempt, &mut args, &mut live, deadline).is_none()
            && !macos_unreadable_process_is_irrelevant(pid, uid)
        {
            tracing::warn!(pid, "macOS process evidence is incomplete; idle build slots are kept");
            return None;
        }
    }
    Some(live)
}

#[cfg(target_os = "macos")]
fn macos_slot_paths(
    pid: libc::pid_t, slots: &Path, exempt: &[i32], args: &mut [u8],
    live: &mut HashSet<PathBuf>, deadline: Option<Instant>,
) -> Option<()> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = args.len();
    // SAFETY: the MIB and writable buffer live through this bounded call.
    if unsafe {
        libc::sysctl(mib.as_mut_ptr(), mib.len() as u32, args.as_mut_ptr().cast(),
            &mut size, std::ptr::null_mut(), 0)
    } != 0 || size <= 4 {
        return None;
    }
    let args = args.get(4..size)?;
    mark_slot_arguments(live, slots, args);
    fn vnode_path(info: &libc::vnode_info_path) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let bytes = info.vip_path.as_flattened();
        let end = bytes.iter().position(|c| *c == 0)?;
        if end == 0 || end + 1 == bytes.len() { return None; }
        let path = bytes[..end].iter().map(|c| *c as u8).collect::<Vec<_>>();
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&path));
        path.is_absolute().then_some(path)
    }
    // SAFETY: the native structs contain integers only. Each buffer has
    // the size passed to libproc and is read only after an exact fill.
    let mut cwd: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&cwd) as i32;
    if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut cwd).cast(), size) } != size {
        return None;
    }
    let cwd = vnode_path(&cwd.pvi_cdir)?;
    mark_slot_path(live, slots, &cwd);
    visit_cargo_targets(args, Some(&cwd), |path| mark_slot_path(live, slots, path)).ok()?;

    // SAFETY: null/zero requests a size. Keep headroom for newly opened fds
    // and refuse an apparently full (possibly truncated) result.
    let needed = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 { return None; }
    let row = libc::PROC_PIDLISTFD_SIZE;
    let mut fds = vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; (needed / row + 32) as usize];
    let capacity = i32::try_from(std::mem::size_of_val(fds.as_slice())).ok()?;
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), capacity) };
    if filled <= 0 || filled >= capacity || filled % row != 0 { return None; }
    // SAFETY: mirrors Darwin sys/proc_info.h vnode_fdinfowithpath, including proc_fileinfo.
    #[repr(C)]
    struct VnodeFd {
        flags: [u32; 2],
        offset: i64,
        kind_and_guard: [u32; 2],
        path: libc::vnode_info_path,
    }
    const PROC_PIDFDVNODEPATHINFO: i32 = 2;
    for fd in &fds[..(filled / row) as usize] {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 || exempt.contains(&fd.proc_fd) {
            continue;
        }
        // SAFETY: integer fields, exact-sized writable result as above.
        let mut info: VnodeFd = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let read = unsafe {
            libc::proc_pidfdinfo(pid, fd.proc_fd, PROC_PIDFDVNODEPATHINFO, (&raw mut info).cast(), size)
        };
        if read != size {
            if read == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EBADF) {
                continue; // Descriptor closed between list and lookup.
            }
            return None;
        }
        mark_slot_path(live, slots, &vnode_path(&info.path)?);
    }

    // SAFETY: Darwin sys/proc_info.h proc_regionwithpathinfo starts with
    // proc_regioninfo (80 bytes before pri_address and pri_size).
    #[repr(C)]
    struct RegionWithPath {
        attributes: [u64; 10],
        address: u64,
        size: u64,
        vnode: libc::vnode_info_path,
    }
    const PROC_PIDREGIONPATHINFO: i32 = 8;
    mark_mapped_slots(live, slots, |address| {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut region = std::mem::MaybeUninit::<RegionWithPath>::uninit();
        let size = std::mem::size_of::<RegionWithPath>() as i32;
        // SAFETY: libproc receives an aligned writable result of the indicated size.
        let read = unsafe {
            libc::proc_pidinfo(pid, PROC_PIDREGIONPATHINFO, address, region.as_mut_ptr().cast(), size)
        };
        if read == 0 { return Err(io::Error::last_os_error()); }
        if read != size { return Err(io::ErrorKind::UnexpectedEof.into()); }
        // SAFETY: exact fill of an integer-only result.
        let region = unsafe { region.assume_init() };
        let path = if region.vnode.vip_vi.vi_type == 0 {
            None
        } else {
            Some(vnode_path(&region.vnode).ok_or(io::ErrorKind::InvalidData)?)
        };
        Ok((region.address, region.size, path))
    })
}

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn mark_mapped_slots(
    live: &mut HashSet<PathBuf>,
    slots: &Path,
    mut region: impl FnMut(u64) -> io::Result<(u64, u64, Option<PathBuf>)>,
) -> Option<()> {
    let mut cursor = 0;
    let mut saw_file = false;
    loop {
        let (address, size, path) = match region(cursor) {
            Ok(row) => row,
            Err(error) if saw_file && error.raw_os_error() == Some(libc::EINVAL) => return Some(()),
            Err(_) => return None,
        };
        // macOS reports an unmapped gap as an empty region at its far end; the
        // next query starts there. An answer that does not advance is unknown.
        let next = address.checked_add(size)?;
        if address < cursor || next <= cursor { return None; }
        cursor = next;
        if let Some(path) = path {
            saw_file = true;
            mark_slot_path(live, slots, &path);
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_deep_process_uses(worktree: &Path, cache: &Path, own_lock_fds: &[i32]) -> bool {
    #[cfg(any(test, feature = "test-support"))]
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

#[cfg(all(any(test, feature = "test-support"), target_os = "macos"))]
pub const NO_LSOF_TEST_CHILD: &str = "CAS_A46C_NO_LSOF_TEST_CHILD";

/// Rerun the current test in a child that may not execute `lsof`; true in the parent.
#[cfg(all(any(test, feature = "test-support"), target_os = "macos"))]
pub fn run_test_in_lsof_denied_child() -> bool {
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
pub fn macos_process_ids() -> io::Result<Vec<libc::pid_t>> {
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
        |pid| cas_runtime::process_liveness::process_commandline(pid as u32),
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
mod tests;
